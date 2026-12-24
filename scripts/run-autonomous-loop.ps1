# Autonomous "Resolve -> Verify -> Fix" Proven-Transformation Loop Orchestrator for RTXPT v2.
#
# Modes:
#   -Mode offline : Fast zero-GPU verification (Rust unit tests, own_labels, anti-cheat guards,
#                   8-oracle synthetic self-test, DXIL size gates).
#   -Mode inner   : Inner loop (~10s): anti-cheat guard -> fast DXR 1.2 shader hot-reload ->
#                   synchronous control IPC (`ctrl.txt` -> `ctrl.ack.json`) -> `verify-oracles.py`.
#   -Mode gate    : Full release gate: both DXR 1.1 + DXR 1.2 shader builds -> Rust tests + clippy ->
#                   anti-cheat guard -> full 8-oracle verification + monotonic ledger check.
[CmdletBinding()]
param(
    [ValidateSet("offline", "inner", "gate")]
    [string]$Mode = "offline",
    [string]$Scene = "ch1-sarc0000",
    [string]$ControlFile = "",
    [string]$WorkDir = "",
    [string[]]$ShaderFilter = @(),
    [string]$Profile = "neeat",
    [int]$SettleFrames = 15,
    [int]$AckTimeoutSec = 60,
    [switch]$UpdateBaseline
)

$ErrorActionPreference = "Stop"

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$dxilDir12 = Join-Path $repoRoot "target\rtxpt-v2-shaders-dxr12"
$dxilDir11 = Join-Path $repoRoot "target\rtxpt-v2-shaders"
$guardPs  = Join-Path $PSScriptRoot "check-rtxpt-guards.ps1"
$oraclePs = Join-Path $PSScriptRoot "verify-oracles.ps1"
$buildSh  = Join-Path $PSScriptRoot "build-rtxpt-v2-shaders.ps1"

function Invoke-Step {
    param([string]$Label, [scriptblock]$Action)
    Write-Host "`n==> [$Label]" -ForegroundColor Cyan
    & $Action
    if ($LASTEXITCODE -ne 0) {
        throw "Step '$Label' failed with exit code $LASTEXITCODE"
    }
}

function Send-ControlBatchAndWait {
    param(
        [string]$CtrlPath,
        [int]$Seq,
        [string[]]$Lines,
        [int]$TimeoutSec
    )
    $stem = [System.IO.Path]::GetFileNameWithoutExtension($CtrlPath)
    $dir = Split-Path -Parent $CtrlPath
    if ($dir -and -not (Test-Path $dir)) { New-Item -ItemType Directory -Force -Path $dir | Out-Null }
    $ackPath = Join-Path $dir "$stem.ack.json"

    $body = (@("seq $Seq") + $Lines) -join "`n"
    $tmpPath = "$CtrlPath.tmp"
    [System.IO.File]::WriteAllText($tmpPath, $body + "`n")
    Move-Item -Force -Path $tmpPath -Destination $CtrlPath

    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    while ($sw.Elapsed.TotalSeconds -lt $TimeoutSec) {
        if (Test-Path $ackPath) {
            try {
                $ack = Get-Content -Raw $ackPath | ConvertFrom-Json
                if ([int]$ack.seq -eq $Seq) {
                    Write-Host "  IPC ack received (seq=$($ack.seq), frame=$($ack.frame), profile=$($ack.profile), fps=$($ack.fps), hot_reloads=$($ack.hot_reloads), elapsed=$($ack.elapsed_ms)ms)"
                    return $ack
                }
            } catch {}
        }
        Start-Sleep -Milliseconds 150
    }
    throw "Timed out waiting for IPC ack seq=$Seq at $ackPath"
}

if ($Mode -eq "offline") {
    Invoke-Step "Anti-cheat guards" { & $guardPs }
    Invoke-Step "8-Oracle synthetic self-test" { & $oraclePs -SelfTest }
    Invoke-Step "Rust own_labels & rtxpt_v2 unit tests" {
        Push-Location $repoRoot
        try {
            cargo test --locked -p darner-gpu -- own_labels
            if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
            cargo test --locked -p darner-gpu --lib rtxpt_v2
            if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
            cargo test --locked -p darner
        } finally {
            Pop-Location
        }
    }
    if (Test-Path $dxilDir12) {
        Invoke-Step "Oracle #8 DXIL size gate (DXR 1.2)" {
            & $oraclePs -Scene $Scene -DxilDir $dxilDir12
        }
    }
    Write-Host "`n[run-autonomous-loop] OFFLINE VERIFICATION PASSED!" -ForegroundColor Green
    exit 0
}

if ($Mode -eq "inner") {
    if ([string]::IsNullOrWhiteSpace($ControlFile)) {
        throw "Inner mode requires -ControlFile <path> pointing to the live game's DARNER_RTXPT_V2_CONTROL_FILE."
    }
    if ([string]::IsNullOrWhiteSpace($WorkDir)) {
        $WorkDir = Join-Path (Split-Path -Parent $ControlFile) "inner_$Scene"
    }
    New-Item -ItemType Directory -Force -Path $WorkDir | Out-Null

    Invoke-Step "Anti-cheat guards" { & $guardPs }
    Invoke-Step "Fast DXR 1.2 shader hot-reload build" {
        if ($ShaderFilter.Count -gt 0) {
            & $buildSh -Dxr12 -Filter $ShaderFilter
        } else {
            & $buildSh -Dxr12 -FastSubset
        }
    }

    $seq = [int]([DateTimeOffset]::UtcNow.ToUnixTimeSeconds() % 100000000)
    $dumpDir = Join-Path $WorkDir "dump_$Profile"
    $auditJson = Join-Path $WorkDir "audit_$Profile.json"
    $shotPng = Join-Path $WorkDir "shot_$Profile.png"
    $reportJson = Join-Path $WorkDir "oracle_report.json"

    Invoke-Step "Synchronous live IPC capture ($Profile)" {
        $null = Send-ControlBatchAndWait -CtrlPath $ControlFile -Seq $seq -TimeoutSec $AckTimeoutSec -Lines @(
            "profile $Profile",
            "wait $SettleFrames",
            "audit $auditJson",
            "dump $dumpDir",
            "shot $shotPng"
        )
    }

    Invoke-Step "Verify inner-loop oracles" {
        $vParams = @{
            Scene = $Scene
            Audit = $auditJson
            DumpPt = $dumpDir
            DxilDir = $dxilDir12
            OutPath = $reportJson
        }
        $stockDump = Join-Path $WorkDir "dump_stock"
        if (Test-Path $stockDump) { $vParams["DumpStock"] = $stockDump }
        $refDump = Join-Path $WorkDir "dump_reference"
        if (Test-Path $refDump) { $vParams["DumpRef"] = $refDump }
        if ($UpdateBaseline) { $vParams["UpdateBaseline"] = $true }
        & $oraclePs @vParams
    }
    Write-Host "`n[run-autonomous-loop] INNER LOOP PASSED!" -ForegroundColor Green
    exit 0
}

if ($Mode -eq "gate") {
    Invoke-Step "Anti-cheat guards" { & $guardPs }
    Invoke-Step "Build all 62 DXR 1.1 shaders" { & $buildSh }
    Invoke-Step "Build all 62 DXR 1.2 shaders" { & $buildSh -Dxr12 }
    Invoke-Step "Rust release build, unit tests & clippy" {
        Push-Location $repoRoot
        try {
            cargo build --release --locked -p darner
            if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
            cargo test --locked -p darner-gpu -- own_labels
            if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
            cargo test --locked -p darner-gpu --lib rtxpt_v2
            if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
            cargo test --locked -p darner
            if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
            cargo clippy -p darner-gpu --all-targets --locked
        } finally {
            Pop-Location
        }
    }
    Invoke-Step "8-Oracle synthetic self-test + DXIL size gates" {
        & $oraclePs -SelfTest
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
        & $oraclePs -Scene $Scene -DxilDir $dxilDir12
    }
    Write-Host "`n[run-autonomous-loop] FULL GATE PASSED!" -ForegroundColor Green
    exit 0
}

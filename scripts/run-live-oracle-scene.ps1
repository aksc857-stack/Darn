# Launches an isolated Darner RTXPT v2 instance with synchronous Control IPC (`ctrl.txt` -> `ctrl.ack.json`),
# captures Stock, NEE-AT (pre & post switch), Reference, Material Audit, and FPS telemetry on a single
# canonical scene, runs all 8 automated Oracles (`verify-oracles.ps1`), and cleanly exits.
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][string]$Scene,
    [string]$Tag = "arch2a",
    [int]$WarmupFrames = 260,
    [int]$RefBurstSpp = 16,
    [int]$FlickerFrames = 0,
    [string[]]$ExtraEnv = @(),
    [int]$TimeoutSec = 240,
    [switch]$UpdateBaseline
)

$ErrorActionPreference = "Stop"

$wsRoot    = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
$repoRoot  = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$gameRoot  = Join-Path $wsRoot "Game"
$darnerExe = Join-Path $repoRoot "target\release\darner.exe"
$gameExe   = Join-Path $gameRoot "game_scarlett_master.exe"
$dxilDir12 = Join-Path $repoRoot "target\rtxpt-v2-shaders-dxr12"
$oraclePs  = Join-Path $PSScriptRoot "verify-oracles.ps1"

$outBase   = Join-Path $gameRoot ".tmp\rtxpt-oracle-$Tag"
$workDir   = Join-Path $outBase $Scene
$tmpData   = Join-Path $outBase ("data-" + $Scene)
$testHome  = Join-Path $gameRoot ".tmp\rtxpt-test-home"
$cacheDir  = Join-Path $env:LOCALAPPDATA "darner\cache-next"
if (-not (Test-Path $cacheDir)) { $cacheDir = Join-Path $env:LOCALAPPDATA "darner\cache" }
$dlssDir   = Join-Path $env:LOCALAPPDATA "darner\nvidia-sdk\Streamline\bin\x64"
if (-not (Test-Path $dlssDir)) { $dlssDir = Join-Path $gameRoot "nvidia-rt\Streamline\bin\x64" }
$profSrc   = Join-Path $gameRoot ".tmp\rtxpt-clean-saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SettingsProfileSettings~0b4e25fca06268d0"
$ch1Saves  = Join-Path $wsRoot "Chapter 1 Missions 1-19\saves"
$ch2Saves  = Join-Path $wsRoot "Chapter 2 - Can control both characters\saves"

if (Test-Path $workDir) { Remove-Item -Recurse -Force $workDir }
New-Item -ItemType Directory -Force -Path $workDir | Out-Null
if (Test-Path $tmpData) { Remove-Item -Recurse -Force $tmpData }

$inputScript = Join-Path $workDir "auto-iis.txt"
@"
10s press A 200
14s press A 200
18s press A 200
22s press A 200
"@ | Set-Content -Path $inputScript -Encoding ASCII

if ($Scene -in @("car-palms", "water-deck", "bridge-water")) {
    Copy-Item -Recurse -Force (Join-Path $gameRoot ("rr-fixtures\" + $Scene)) $tmpData
} else {
    $dstSave = Join-Path $tmpData "7952987A\saves"
    New-Item -ItemType Directory -Force -Path (Split-Path $dstSave) | Out-Null
    $saveSrc = if ($Scene -eq "night-deck") { Join-Path $gameRoot ".tmp\rtxpt-clean-saves" }
               elseif ($Scene -like "ch1-*") { $ch1Saves }
               else { $ch2Saves }
    $onlyPat = if ($Scene -eq "night-deck") {
        "^SARC0015"
    } elseif ($Scene -match 'sarc(\d{4})$') {
        "^SARC$($matches[1])"
    } else {
        "^SARC0001"
    }
    Copy-Item -Recurse -Force $saveSrc $dstSave
    Get-ChildItem -Recurse -Directory $tmpData | Where-Object { $_.Name -match '^SARC\d+' -and $_.Name -notmatch $onlyPat } | Remove-Item -Recurse -Force
    $profDst = Join-Path $tmpData "7952987A\saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SettingsProfileSettings~0b4e25fca06268d0"
    if ((Test-Path $profSrc) -and -not (Test-Path $profDst)) {
        Copy-Item -Recurse -Force $profSrc $profDst
    }
}

# Leave `reflection_quality` at GTA VI's native console default (`low`) so Stock FPS comparisons
# are 100% unbiased and apples-to-apples (NEVER force `reflection_quality = ultra` on Stock!).
$settingsDir = Join-Path $tmpData "7952987A"
New-Item -ItemType Directory -Force -Path $settingsDir | Out-Null

$ctrlPath = Join-Path $workDir "ctrl.txt"
$ackPath  = Join-Path $workDir "ctrl.ack.json"
$logPath  = Join-Path $workDir "$Scene.log"
$errPath  = Join-Path $workDir "$Scene.err.log"

$psi = New-Object System.Diagnostics.ProcessStartInfo
$psi.FileName = $darnerExe
$psi.Arguments = "run --execute `"$gameExe`""
$psi.WorkingDirectory = $gameRoot
$psi.UseShellExecute = $false
$psi.CreateNoWindow = $false
$psi.RedirectStandardOutput = $true
$psi.RedirectStandardError = $true

$psi.EnvironmentVariables["DARNER_HOME"] = $testHome
$psi.EnvironmentVariables["DARNER_DATA_DIR"] = $tmpData
if (Test-Path $cacheDir) { $psi.EnvironmentVariables["DARNER_CACHE_DIR"] = $cacheDir }
$psi.EnvironmentVariables["DARNER_FIRST_START_PRELOAD"] = "0"
$psi.EnvironmentVariables["DARNER_WARM_SHARED"] = "0"
$psi.EnvironmentVariables.Remove("DARNER_GPU_UPLOAD")
$psi.EnvironmentVariables["DARNER_FRAME_RATE"] = "unlimited"
$psi.EnvironmentVariables["DARNER_POSTFX_GRID"] = "1"
$psi.EnvironmentVariables["DARNER_RR"] = "1"
$psi.EnvironmentVariables["DARNER_UPSCALER"] = "dlss"
$psi.EnvironmentVariables["DARNER_UPSCALER_SCALE"] = "performance"
if (Test-Path $dlssDir) {
    $psi.EnvironmentVariables["DARNER_DLSS_PATH"] = $dlssDir
    $psi.EnvironmentVariables["DARNER_STREAMLINE_DIR"] = $dlssDir
}
$psi.EnvironmentVariables["DARNER_SKIP_BINK"] = "1"
$psi.EnvironmentVariables["DARNER_SKIP_TO_IIS"] = "1"
$psi.EnvironmentVariables["DARNER_INPUT_SCRIPT"] = $inputScript
$psi.EnvironmentVariables["DARNER_RTXPT_V2"] = "ultra"
$psi.EnvironmentVariables["DARNER_RTXPT_V2_PROFILE"] = "neeat"
$psi.EnvironmentVariables["DARNER_RTXPT_V2_LIVE"] = "1"
$psi.EnvironmentVariables["DARNER_RTXPT_V2_CONTROL_FILE"] = $ctrlPath
$psi.EnvironmentVariables["DARNER_RTXPT_V2_REF_BURST_SPP"] = "$RefBurstSpp"
$psi.EnvironmentVariables["DARNER_RTXPT_V2_SHADERS"] = $dxilDir12
$psi.EnvironmentVariables.Remove("DARNER_RTXPT_V2_SUITE")
$psi.EnvironmentVariables.Remove("DARNER_RTXPT_V2_FREEZE")
foreach ($kv in $ExtraEnv) {
    $idx = $kv.IndexOf('=')
    if ($idx -gt 0) {
        $psi.EnvironmentVariables[$kv.Substring(0, $idx)] = $kv.Substring($idx + 1)
    }
}

function Send-BatchAndWait {
    param([System.Diagnostics.Process]$Proc, [int]$Seq, [string[]]$Lines, [int]$Sec)
    $body = (@("seq $Seq") + $Lines) -join "`n"
    $tmp = "$ctrlPath.tmp"
    [System.IO.File]::WriteAllText($tmp, $body + "`n")
    Move-Item -Force -Path $tmp -Destination $ctrlPath
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    while ($sw.Elapsed.TotalSeconds -lt $Sec) {
        if ($Proc.HasExited) {
            throw "darner.exe exited prematurely with code $($Proc.ExitCode) while waiting for IPC seq=$Seq"
        }
        if (Test-Path $ackPath) {
            try {
                $ack = Get-Content -Raw $ackPath | ConvertFrom-Json
                if ([int]$ack.seq -eq $Seq) {
                    Write-Host ("  [IPC seq={0}] frame={1} profile={2} fps={3:N1} elapsed={4}ms" -f $ack.seq, $ack.frame, $ack.profile, $ack.fps, $ack.elapsed_ms)
                    return $ack
                }
            } catch {}
        }
        Start-Sleep -Milliseconds 150
    }
    throw "Timed out after ${Sec}s waiting for IPC ack seq=$Seq"
}

Write-Host "[run-live-oracle-scene] Launching $Scene -> $workDir"
$proc = New-Object System.Diagnostics.Process
$proc.StartInfo = $psi
$outSb = New-Object System.Text.StringBuilder
$errSb = New-Object System.Text.StringBuilder
$outEv = Register-ObjectEvent -InputObject $proc -EventName OutputDataReceived -Action {
    if ($null -ne $EventArgs.Data) { [void]$Event.MessageData.AppendLine($EventArgs.Data) }
} -MessageData $outSb
$errEv = Register-ObjectEvent -InputObject $proc -EventName ErrorDataReceived -Action {
    if ($null -ne $EventArgs.Data) { [void]$Event.MessageData.AppendLine($EventArgs.Data) }
} -MessageData $errSb

$null = $proc.Start()
$proc.BeginOutputReadLine()
$proc.BeginErrorReadLine()

$ackPt = $null
$ackStock = $null
$ackPost = $null
$ackRef = $null

try {
    $dumpPt    = Join-Path $workDir "dump_neeat"
    $dumpStock = Join-Path $workDir "dump_stock"
    $dumpPost  = Join-Path $workDir "dump_neeat_post"
    $dumpRef   = Join-Path $workDir "dump_reference"
    $auditJson = Join-Path $workDir "audit_neeat.json"
    $shotLive  = Join-Path $workDir "shot_neeat_live.png"
    $shotPt    = Join-Path $workDir "shot_neeat.png"
    $shotStock = Join-Path $workDir "shot_stock.png"
    $shotPost  = Join-Path $workDir "shot_neeat_post.png"
    $shotRef   = Join-Path $workDir "shot_reference.png"

    # 1. Live NEE-AT warmup + live material audit + live screenshot.
    $ackPt = Send-BatchAndWait -Proc $proc -Seq 1 -Sec $TimeoutSec -Lines @(
        "profile neeat",
        "wait $WarmupFrames",
        "audit $auditJson",
        "shot $shotLive"
    )
    # 2a. Untimed Stock warmup so one-time lazy RAGE RT/RR-guide PSO compiles (~900 ms) never
    #     pollute Stock's steady-state FPS window!
    $null = Send-BatchAndWait -Proc $proc -Seq 20 -Sec 90 -Lines @(
        "profile stock",
        "wait 30"
    )
    # 2b. Live Stock steady-state FPS benchmark (unfrozen, post-warmup).
    $ackStock = Send-BatchAndWait -Proc $proc -Seq 2 -Sec 90 -Lines @(
        "wait 60"
    )
    # 3a. Untimed NEE-AT switch warmup.
    $null = Send-BatchAndWait -Proc $proc -Seq 30 -Sec 90 -Lines @(
        "profile neeat",
        "wait 20"
    )
    # 3b. Live NEE-AT post-switch steady-state FPS benchmark (unfrozen, post-warmup).
    $ackPost = Send-BatchAndWait -Proc $proc -Seq 3 -Sec 90 -Lines @(
        "wait 60"
    )
    # 4-7. Engine time-freeze (SET_TIME_SCALE=0) so NEE-AT, Stock, post-switch NEE-AT, and
    #      Reference compare the EXACT same character pose, ocean wave, and clouds with zero drift!
    $null = Send-BatchAndWait -Proc $proc -Seq 4 -Sec 90 -Lines @(
        "freeze on",
        "wait 12",
        "dump $dumpPt",
        "shot $shotPt"
    )
    $null = Send-BatchAndWait -Proc $proc -Seq 5 -Sec 90 -Lines @(
        "profile stock",
        "wait 24",
        "dump $dumpStock",
        "shot $shotStock"
    )
    $null = Send-BatchAndWait -Proc $proc -Seq 6 -Sec 90 -Lines @(
        "profile neeat",
        "wait 36",
        "dump $dumpPost",
        "shot $shotPost"
    )
    $ackRef = Send-BatchAndWait -Proc $proc -Seq 7 -Sec 120 -Lines @(
        "profile reference",
        "wait 8",
        "dump $dumpRef",
        "shot $shotRef",
        "freeze off"
    )
    if ($FlickerFrames -gt 0) {
        $null = Send-BatchAndWait -Proc $proc -Seq 8 -Sec 90 -Lines @(
            "profile neeat",
            "freeze on",
            "wait 24"
        )
        for ($fi = 1; $fi -le $FlickerFrames; $fi++) {
            $fShot = Join-Path $workDir ("flicker-f{0:D2}.png" -f $fi)
            $null = Send-BatchAndWait -Proc $proc -Seq (8 + $fi) -Sec 30 -Lines @(
                "wait 1",
                "shot $fShot"
            )
        }
        $null = Send-BatchAndWait -Proc $proc -Seq (9 + $FlickerFrames) -Sec 30 -Lines @("freeze off")
    }
} finally {
    if (-not $proc.HasExited) {
        try { $proc.CloseMainWindow() | Out-Null } catch {}
        if (-not $proc.WaitForExit(3000)) {
            try { $proc.Kill() } catch {}
            $proc.WaitForExit(5000) | Out-Null
        }
    }
    Unregister-Event -SourceIdentifier $outEv.Name -ErrorAction SilentlyContinue
    Unregister-Event -SourceIdentifier $errEv.Name -ErrorAction SilentlyContinue
    [System.IO.File]::WriteAllText($logPath, $outSb.ToString())
    [System.IO.File]::WriteAllText($errPath, $errSb.ToString())
}

Write-Host "`n[run-live-oracle-scene] Checking key Arch 2A / DLSS-RR / error log lines:"
$logText = Get-Content -Raw $logPath
foreach ($pat in @("Arch 2A", "DLSS Ray Reconstruction", "first frame executed", "DRED", "DEVICE_REMOVED", "panic")) {
    $m = [regex]::Matches($logText, "(?im)^.*$pat.*$")
    if ($m.Count -gt 0) {
        Write-Host ("  [{0}] ({1} matches) -> {2}" -f $pat, $m.Count, $m[0].Value.Trim())
    }
}

$reportJson = Join-Path $workDir "oracle_report.json"
$vParams = @{
    Scene      = $Scene
    Audit      = (Join-Path $workDir "audit_neeat.json")
    DumpPt     = (Join-Path $workDir "dump_neeat")
    DumpStock  = (Join-Path $workDir "dump_stock")
    DumpRef    = (Join-Path $workDir "dump_reference")
    ShotPtPre  = (Join-Path $workDir "shot_neeat.png")
    ShotPtPost = (Join-Path $workDir "shot_neeat_post.png")
    ShotStock  = (Join-Path $workDir "shot_stock.png")
    FpsPt      = [double]$ackPost.fps
    FpsStock   = [double]$ackStock.fps
    LogPath    = $logPath
    DxilDir    = $dxilDir12
    OutPath    = $reportJson
}
if ($UpdateBaseline) { $vParams["UpdateBaseline"] = $true }
& $oraclePs @vParams
$rc = $LASTEXITCODE
if ($FlickerFrames -ge 2) {
    Write-Host "`n[run-live-oracle-scene] Running Oracle #4 consecutive-frame temporal flicker check ($FlickerFrames frames):"
    $flickerPs = Join-Path $PSScriptRoot "verify-flicker.ps1"
    & $flickerPs -ShotDir $workDir -Pattern "flicker-f*.png" -MaxMeanDelta 2.5 -MaxP95Delta 12.0
}
exit $rc

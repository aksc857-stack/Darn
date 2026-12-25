# Deterministic 1-Session Reproduction for Outdoor Walking + 360° Spin + Puddles/Exposure/Foliage
# Requires ch2-sarc0006 save (motel exterior / walkway / puddles / street).
# Verifies:
#   1. Outdoor static baseline + 8-frame flicker (NEE-AT vs Stock vs Reference)
#   2. Outdoor walking forward (`walk`) + full 360-degree camera sweep (`spin 360 12`) in NEE-AT & Stock
#   3. Exposure stability (no asphalt/foliage blowout), puddle Specular MVs, and distant shadow seam check
param(
    [string]$Tag = "v8",
    [int]$IntroSettleFrames = 480
)
$ErrorActionPreference = "Stop"

$wsRoot    = "C:\Users\paale\Downloads\GTA.6.Recomp-InsaneRamZes"
$repoRoot  = Join-Path $wsRoot "Darner-rtxpt-v2"
$gameRoot  = Join-Path $wsRoot "Game"
$darnerExe = Join-Path $repoRoot "target\release\darner.exe"
$gameExe   = Join-Path $gameRoot "game_scarlett_master.exe"
$dxilDir12 = Join-Path $repoRoot "target\rtxpt-v2-shaders-dxr12"
$workDir   = Join-Path $gameRoot (".tmp\rtxpt-repro-outdoor-" + $Tag)
$tmpData   = Join-Path $workDir "data"
$testHome  = Join-Path $gameRoot ".tmp\rtxpt-test-home"
$cacheDir  = Join-Path $env:LOCALAPPDATA "darner\cache-next"
if (-not (Test-Path $cacheDir)) { $cacheDir = Join-Path $env:LOCALAPPDATA "darner\cache" }
$dlssDir   = Join-Path $env:LOCALAPPDATA "darner\nvidia-sdk\Streamline\bin\x64"
if (-not (Test-Path $dlssDir)) { $dlssDir = Join-Path $gameRoot "nvidia-rt\Streamline\bin\x64" }
$profSrc   = Join-Path $gameRoot ".tmp\rtxpt-clean-saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SettingsProfileSettings~0b4e25fca06268d0"
$ch2Saves  = Join-Path $wsRoot "Chapter 2 - Can control both characters\saves"

if (Test-Path $workDir) { Remove-Item -Recurse -Force $workDir }
New-Item -ItemType Directory -Force -Path $workDir | Out-Null

$dstSave = Join-Path $tmpData "7952987A\saves"
New-Item -ItemType Directory -Force -Path (Split-Path $dstSave) | Out-Null
Copy-Item -Recurse -Force $ch2Saves $dstSave
Get-ChildItem -Recurse -Directory $tmpData | Where-Object { $_.Name -match '^SARC\d+' -and $_.Name -notmatch '^SARC0006' } | Remove-Item -Recurse -Force
$profDst = Join-Path $tmpData "7952987A\saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SettingsProfileSettings~0b4e25fca06268d0"
if ((Test-Path $profSrc) -and -not (Test-Path $profDst)) {
    Copy-Item -Recurse -Force $profSrc $profDst
}

$inputScript = Join-Path $workDir "boot-only.txt"
@"
10s press A 200
14s press A 200
18s press A 200
22s press A 200
"@ | Set-Content -Path $inputScript -Encoding ASCII

$ctrlPath = Join-Path $workDir "ctrl.txt"
$ackPath  = Join-Path $workDir "ctrl.ack.json"
$logPath  = Join-Path $workDir "repro.log"
$errPath  = Join-Path $workDir "repro.err.log"

$psi = New-Object System.Diagnostics.ProcessStartInfo
$psi.FileName = $darnerExe
$psi.Arguments = "run --execute `"$gameExe`""
$psi.WorkingDirectory = $gameRoot
$psi.UseShellExecute = $false
$psi.CreateNoWindow = $false
$psi.RedirectStandardOutput = $true
$psi.RedirectStandardError = $true

$psi.EnvironmentVariables["DARNER_ENGINE"] = "classic"
$psi.EnvironmentVariables["DARNER_HOME"] = $testHome
$psi.EnvironmentVariables["DARNER_DATA_DIR"] = $tmpData
if (Test-Path $cacheDir) { $psi.EnvironmentVariables["DARNER_CACHE_DIR"] = $cacheDir }
$psi.EnvironmentVariables["DARNER_FIRST_START_PRELOAD"] = "0"
$psi.EnvironmentVariables["DARNER_WARM_SHARED"] = "0"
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
$psi.EnvironmentVariables["DARNER_RTXPT_V2_SHADERS"] = $dxilDir12

function Send-Batch {
    param([System.Diagnostics.Process]$Proc, [int]$Seq, [string[]]$Lines, [int]$Sec = 180)
    $body = (@("seq $Seq") + $Lines) -join "`n"
    $tmp = "$ctrlPath.tmp"
    [System.IO.File]::WriteAllText($tmp, $body + "`n")
    Move-Item -Force -Path $tmp -Destination $ctrlPath
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    while ($sw.Elapsed.TotalSeconds -lt $Sec) {
        if ($Proc.HasExited) { throw "darner.exe exited with code $($Proc.ExitCode) waiting seq=$Seq" }
        if (Test-Path $ackPath) {
            try {
                $ack = Get-Content -Raw $ackPath | ConvertFrom-Json
                if ([int]$ack.seq -eq $Seq) {
                    Write-Host ("  [seq={0,2}] frame={1,4} profile={2,-12} fps={3,5:N1} spinErr={4,5:F2} elapsed={5:N0}ms" -f $ack.seq, $ack.frame, $ack.profile, $ack.fps, $ack.spin_err_deg, $ack.elapsed_ms)
                    return $ack
                }
            } catch {}
        }
        Start-Sleep -Milliseconds 50
    }
    throw "Timed out waiting for seq=$Seq"
}

Write-Host "[verify-outdoor-walk-repro] Launching ch2-sarc0006 -> $workDir"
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

try {
    $seq = 1
    $null = Send-Batch -Proc $proc -Seq $seq -Sec 240 -Lines @(
        "profile neeat",
        "wait $IntroSettleFrames",
        "shot $(Join-Path $workDir 'out_start_neeat.png')",
        "flicker 8 $(Join-Path $workDir 'out_static_neeat')"
    )
    $seq++

    $null = Send-Batch -Proc $proc -Seq $seq -Lines @(
        "profile stock",
        "wait 40",
        "shot $(Join-Path $workDir 'out_start_stock.png')",
        "flicker 8 $(Join-Path $workDir 'out_static_stock')"
    )
    $seq++

    # Walk outdoors and capture 360-degree sweep in NEE-AT, Balanced, UltraPerf, and Stock
    $null = Send-Batch -Proc $proc -Seq $seq -Lines @(
        "profile neeat",
        "wait 20",
        "walk 0.0 0.85 110 6 $(Join-Path $workDir 'out_walk_neeat')",
        "wait 20",
        "spin 360 12 $(Join-Path $workDir 'out_360_neeat') 0.75",
        "wait 10",
        "flicker 8 $(Join-Path $workDir 'out_postwalk_neeat')"
    )
    $seq++

    $null = Send-Batch -Proc $proc -Seq $seq -Lines @(
        "profile balanced",
        "wait 30",
        "spin 360 12 $(Join-Path $workDir 'out_360_balanced') 0.75"
    )
    $seq++

    $null = Send-Batch -Proc $proc -Seq $seq -Lines @(
        "profile stock",
        "wait 40",
        "spin 360 12 $(Join-Path $workDir 'out_360_stock') 0.75",
        "wait 10",
        "flicker 8 $(Join-Path $workDir 'out_postwalk_stock')",
        "wait 4"
    )
    Write-Host "[verify-outdoor-walk-repro] COMPLETE -> $workDir"
} finally {
    if (-not $proc.HasExited) { try { $proc.Kill() } catch {} }
    try { Unregister-Event -SubscriptionId $outEv.Id -ErrorAction SilentlyContinue } catch {}
    try { Unregister-Event -SubscriptionId $errEv.Id -ErrorAction SilentlyContinue } catch {}
    [System.IO.File]::WriteAllText($logPath, $outSb.ToString())
    [System.IO.File]::WriteAllText($errPath, $errSb.ToString())
}

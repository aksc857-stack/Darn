# Deterministic 1-Session Reproduction for Motel Bed-Walk + 360° + Temporal Lamp & Microwave Flicker
# Requires ch2-sarc0001 save (Chapter 2 motel interior).
# Verifies:
#   1. Kitchen static + 8-frame microwave/lamp flicker (NEE-AT vs Stock)
#   2. Subtle pan across microwave glass & rim (NEE-AT vs Stock)
#   3. Walking from kitchen to bed (`walk`) + full 360-degree turn at the bed (`spin 360 12`)
#      + 8-frame temporal stability burst looking back at the kitchen (NEE-AT vs Stock)
#   4. Walking back toward kitchen to verify zero wrong-spot baked kitchen lamp or ghost duplication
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
$workDir   = Join-Path $gameRoot (".tmp\rtxpt-repro-bed360-" + $Tag)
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
Get-ChildItem -Recurse -Directory $tmpData | Where-Object { $_.Name -match '^SARC\d+' -and $_.Name -notmatch '^SARC0001' } | Remove-Item -Recurse -Force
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
$psi.EnvironmentVariables["DARNER_RTXPT_V2_LOG_LIGHTS"] = "1"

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

Write-Host "[verify-bed360-repro] Launching ch2-sarc0001 -> $workDir"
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
    # 1. Boot & face kitchen/microwave (+120 deg)
    $null = Send-Batch -Proc $proc -Seq $seq -Sec 420 -Lines @(
        "profile neeat",
        "wait $IntroSettleFrames",
        "spin 120 0 - 0.85",
        "wait 35"
    )
    $seq++

    # 2. Microwave & kitchen lamp baseline flicker (NEE-AT vs Stock)
    $null = Send-Batch -Proc $proc -Seq $seq -Lines @(
        "profile neeat",
        "wait 20",
        "flicker 8 $(Join-Path $workDir 'mw_static_neeat')",
        "spin 25 8 $(Join-Path $workDir 'mw_pan_neeat') 0.60",
        "spin -25 0 - 0.85",
        "wait 15"
    )
    $seq++

    $null = Send-Batch -Proc $proc -Seq $seq -Lines @(
        "profile stock",
        "wait 35",
        "flicker 8 $(Join-Path $workDir 'mw_static_stock')",
        "spin 25 8 $(Join-Path $workDir 'mw_pan_stock') 0.60",
        "spin -25 0 - 0.85",
        "wait 15"
    )
    $seq++

    # 3. Walk across motel room toward bed, spin exact 360 deg in NEE-AT & Stock, check flicker looking back at kitchen
    $null = Send-Batch -Proc $proc -Seq $seq -Lines @(
        "profile neeat",
        "wait 20",
        "walk 0.0 -0.85 95 5 $(Join-Path $workDir 'walk_to_bed')",
        "wait 20",
        "spin 360 12 $(Join-Path $workDir 'bed360_neeat') 0.75",
        "wait 10",
        "flicker 8 $(Join-Path $workDir 'bed_kitchen_neeat')"
    )
    $seq++

    $null = Send-Batch -Proc $proc -Seq $seq -Lines @(
        "profile stock",
        "wait 35",
        "spin 360 12 $(Join-Path $workDir 'bed360_stock') 0.75",
        "wait 10",
        "flicker 8 $(Join-Path $workDir 'bed_kitchen_stock')"
    )
    $seq++

    # 4. Walk back to kitchen and verify lamp position & stability (zero wrong-spot ghost lamp)
    $null = Send-Batch -Proc $proc -Seq $seq -Lines @(
        "profile neeat",
        "wait 20",
        "walk 0.0 0.85 95 4 $(Join-Path $workDir 'walk_back_kitchen')",
        "wait 20",
        "shot $(Join-Path $workDir 'kitchen_after_bed_neeat.png')",
        "flicker 8 $(Join-Path $workDir 'kitchen_after_bed_flk_neeat')"
    )
    $seq++

    $null = Send-Batch -Proc $proc -Seq $seq -Lines @(
        "profile stock",
        "wait 35",
        "shot $(Join-Path $workDir 'kitchen_after_bed_stock.png')",
        "wait 4"
    )
    Write-Host "[verify-bed360-repro] COMPLETE -> $workDir"
} finally {
    if (-not $proc.HasExited) { try { $proc.Kill() } catch {} }
    try { Unregister-Event -SubscriptionId $outEv.Id -ErrorAction SilentlyContinue } catch {}
    try { Unregister-Event -SubscriptionId $errEv.Id -ErrorAction SilentlyContinue } catch {}
    [System.IO.File]::WriteAllText($logPath, $outSb.ToString())
    [System.IO.File]::WriteAllText($errPath, $errSb.ToString())
}

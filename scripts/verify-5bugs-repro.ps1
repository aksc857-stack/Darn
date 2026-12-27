# Deterministic 1-Session Reproduction & Numerical Scorecard for ALL 5 Reported ch2-sarc0001 Bugs:
#   Bug 1: Frosted kitchen window temporal boiling (`flicker 8` ROI meanAbsD/maxD vs Stock)
#   Bug 2: Bright white outline around microwave glass door (`kitchen_neeat/ref` vs `kitchen_stock`)
#   Bug 3: Toaster + microwave glass boiling during camera movement (`spin 30 10` close-up pan)
#   Bug 4: Kitchen under-cabinet lamp shape + sink specular hotspot (`dump_neeat/stock` HDR profile)
#   Bug 5: Plain interior wall pitch-down -> pitch-up flickering (`pitch -80` -> `pitch 80` -> `pitch 0`)
param(
    [string]$Tag = "before",
    [int]$IntroSettleFrames = 480,
    [int]$RefBurstSpp = 64
)
$ErrorActionPreference = "Stop"

$wsRoot    = "C:\Users\paale\Downloads\GTA.6.Recomp-InsaneRamZes"
$repoRoot  = Join-Path $wsRoot "Darner-rtxpt-v2"
$gameRoot  = Join-Path $wsRoot "Game"
$darnerExe = Join-Path $gameRoot "native\darner.exe"
$nativeDir = Join-Path $gameRoot "native"
$dxilDir12 = Join-Path $repoRoot "target\rtxpt-v2-shaders-dxr12"
$workDir   = Join-Path $gameRoot (".tmp\rtxpt-repro-5bugs-" + $Tag)
$tmpData   = Join-Path $workDir "data"
$testHome  = Join-Path $gameRoot ".tmp\rtxpt-test-home"
$cacheDir  = Join-Path $env:LOCALAPPDATA "darner\cache-next"
if (-not (Test-Path $cacheDir)) { $cacheDir = Join-Path $env:LOCALAPPDATA "darner\cache" }
$rrDebugDir = Join-Path $gameRoot ".tmp\dlss-rr-debug"
$dlssDir   = if (Test-Path (Join-Path $rrDebugDir "nvngx_dlssd.dll")) {
    $rrDebugDir
} else {
    $d = Join-Path $env:LOCALAPPDATA "darner\nvidia-sdk\Streamline\bin\x64"
    if (-not (Test-Path $d)) { $d = Join-Path $gameRoot "nvidia-rt\Streamline\bin\x64" }
    $d
}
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
$psi.Arguments = ""
$psi.WorkingDirectory = $nativeDir
$psi.UseShellExecute = $false
$psi.CreateNoWindow = $false
$psi.RedirectStandardOutput = $true
$psi.RedirectStandardError = $true

$psi.EnvironmentVariables.Remove("DARNER_ENGINE")
$psi.EnvironmentVariables["DARNER_GAME_DIR"] = $gameRoot
$psi.EnvironmentVariables["DARNER_HOME"] = $testHome
$psi.EnvironmentVariables["DARNER_DATA_DIR"] = $tmpData
if (Test-Path $cacheDir) { $psi.EnvironmentVariables["DARNER_CACHE_DIR"] = $cacheDir }
$psi.EnvironmentVariables["DARNER_FIRST_START_PRELOAD"] = "0"
$psi.EnvironmentVariables["DARNER_WARM_SHARED"] = "0"
$psi.EnvironmentVariables.Remove("DARNER_GPU_UPLOAD")
$psi.EnvironmentVariables["DARNER_FRAME_RATE"] = "1000"
$psi.EnvironmentVariables["DARNER_SKIP_START"] = "1"
$psi.EnvironmentVariables["DARNER_SKIP_INTRO"] = "2"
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
$psi.EnvironmentVariables["DARNER_RTXPT_V2_LOG_LIGHTS"] = "1"
$psi.EnvironmentVariables.Remove("DARNER_RTXPT_V2_SUITE")
$psi.EnvironmentVariables.Remove("DARNER_RTXPT_V2_FREEZE")

function Send-Batch {
    param([System.Diagnostics.Process]$Proc, [int]$Seq, [string[]]$Lines, [int]$Sec = 120)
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
                    Write-Host ("  [seq={0,2}] frame={1,4} profile={2,-12} fps={3,5:N1} spinErr={4,5:F2} pitch={5,6:F1} elapsed={6:N0}ms" -f $ack.seq, $ack.frame, $ack.profile, $ack.fps, $ack.spin_err_deg, $ack.pitch_deg, $ack.elapsed_ms)
                    return $ack
                }
            } catch {}
        }
        Start-Sleep -Milliseconds 50
    }
    throw "Timed out waiting for seq=$Seq"
}

Write-Host "[verify-5bugs-repro] Launching ch2-sarc0001 -> $workDir"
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
    # 1. Boot & settle into ch2-sarc0001, then spin to exact kitchen view (+120 deg)
    $null = Send-Batch -Proc $proc -Seq $seq -Sec 240 -Lines @(
        "profile neeat",
        "wait $IntroSettleFrames",
        "spin 120 0 - 0.85",
        "wait 35"
    )
    $seq++

    # 2. BUG 1 (frosted window boiling), BUG 2 (microwave white outline), BUG 4 (kitchen lamp shape):
    #    Keep LIVE (unfrozen) at kitchen view for real temporal boiling + NEE-AT / Stock / Reference + 8-frame flicker!
    $null = Send-Batch -Proc $proc -Seq $seq -Sec 120 -Lines @(
        "profile neeat",
        "wait 35",
        "shot $(Join-Path $workDir 'kitchen_neeat.png')",
        "flicker 8 $(Join-Path $workDir 'flicker_neeat')"
    )
    $seq++

    $null = Send-Batch -Proc $proc -Seq $seq -Sec 120 -Lines @(
        "profile stock",
        "wait 45",
        "shot $(Join-Path $workDir 'kitchen_stock.png')",
        "flicker 8 $(Join-Path $workDir 'flicker_stock')"
    )
    $seq++

    $null = Send-Batch -Proc $proc -Seq $seq -Sec 180 -Lines @(
        "profile reference",
        "wait 18",
        "shot $(Join-Path $workDir 'kitchen_ref.png')"
    )
    $seq++

    # 3. BUG 3 (Toaster + microwave glass boiling during camera movement):
    #    Spin +60 deg (to 180 deg close-up on toaster + microwave), sweep +30 deg across toaster/microwave/lamp
    $null = Send-Batch -Proc $proc -Seq $seq -Sec 120 -Lines @(
        "profile neeat",
        "wait 20",
        "spin 60 0 - 0.85",
        "wait 25",
        "spin 30 10 $(Join-Path $workDir 'pan_neeat') 0.65",
        "wait 10",
        "spin -30 0 - 0.85",
        "wait 15"
    )
    $seq++

    $null = Send-Batch -Proc $proc -Seq $seq -Sec 120 -Lines @(
        "profile stock",
        "wait 35",
        "spin 30 10 $(Join-Path $workDir 'pan_stock') 0.65",
        "wait 10",
        "spin -30 0 - 0.85",
        "wait 15"
    )
    $seq++

    # 4. BUG 5 (Plain interior wall pitch-down -> pitch-up flickering):
    #    Spin -110 deg (to ~70 deg facing plain interior wall + fire sign), sweep pitch down -> up -> level
    $null = Send-Batch -Proc $proc -Seq $seq -Sec 120 -Lines @(
        "profile neeat",
        "spin -110 0 - 0.85",
        "wait 30",
        "pitch -80 8 $(Join-Path $workDir 'wall_down_neeat') 0.85",
        "wait 8",
        "pitch 80 12 $(Join-Path $workDir 'wall_up_neeat') 0.85",
        "wait 8",
        "pitch 0 6 $(Join-Path $workDir 'wall_lvl_neeat') 0.85"
    )
    $seq++

    $null = Send-Batch -Proc $proc -Seq $seq -Sec 120 -Lines @(
        "profile stock",
        "wait 40",
        "pitch -80 8 $(Join-Path $workDir 'wall_down_stock') 0.85",
        "wait 8",
        "pitch 80 12 $(Join-Path $workDir 'wall_up_stock') 0.85",
        "wait 8",
        "pitch 0 6 $(Join-Path $workDir 'wall_lvl_stock') 0.85"
    )
    $seq++

    Write-Host "[verify-5bugs-repro] All 5 bug captures completed!"
}
finally {
    try { if (-not $proc.HasExited) { $proc.Kill() } } catch {}
    try { $proc.WaitForExit(3000) } catch {}
    Unregister-Event -SourceIdentifier $outEv.Name -ErrorAction SilentlyContinue
    Unregister-Event -SourceIdentifier $errEv.Name -ErrorAction SilentlyContinue
    [System.IO.File]::WriteAllText($logPath, $outSb.ToString())
    [System.IO.File]::WriteAllText($errPath, $errSb.ToString())
}

# Automated 5-bug numerical scorecard via PowerShell/.NET
& (Join-Path $repoRoot "scripts\score-5bugs.ps1") -Dir $workDir

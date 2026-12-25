# Runs Oracle #5 (Moving-Vehicle / Headlight Road-Trail & Stage 6D GPU Frame-N Patch verification)
# in an isolated Darner instance with `DARNER_INPUT_SCRIPT`.
[CmdletBinding()]
param(
    [string]$Scene = "car-palms",
    [string]$Tag = "oracle5",
    [string]$InputFile = "",
    [int]$WarmupFrames = 260,
    [int]$BurstFrames = 12,
    [int]$TimeoutSec = 240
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

$combinedScript = Join-Path $workDir "motion-input.txt"
$scriptBody = @"
10s press A 200
14s press A 200
18s press A 200
22s press A 200
"@
if ([string]::IsNullOrWhiteSpace($InputFile)) {
    # Time-based driving sweep that starts AFTER loading finishes (~25s):
    # enter vehicle, accelerate straight, sweep 45 deg right, brake to stop.
    $scriptBody += @"

29s press Y 250
36s trigger r 0.70
39s stick l 0.85 0.0
41s stick l 0.0 0.0
41s trigger r 0.0
41s trigger l 1.0
43s trigger l 0.0
"@
} elseif (Test-Path $InputFile) {
    $scriptBody += "`n" + (Get-Content -Raw $InputFile)
}
[System.IO.File]::WriteAllText($combinedScript, $scriptBody + "`n")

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

$settingsDir = Join-Path $tmpData "7952987A"
New-Item -ItemType Directory -Force -Path $settingsDir | Out-Null
# Do NOT distort Stock with `reflection_quality = ultra` in A/B comparisons!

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

$psi.EnvironmentVariables["DARNER_ENGINE"] = "classic"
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
$psi.EnvironmentVariables["DARNER_INPUT_SCRIPT"] = $combinedScript
$psi.EnvironmentVariables["DARNER_RTXPT_V2"] = "ultra"
$psi.EnvironmentVariables["DARNER_RTXPT_V2_PROFILE"] = "neeat"
$psi.EnvironmentVariables["DARNER_RTXPT_V2_LIVE"] = "1"
$psi.EnvironmentVariables["DARNER_RTXPT_V2_CONTROL_FILE"] = $ctrlPath
$psi.EnvironmentVariables["DARNER_RTXPT_V2_SHADERS"] = $dxilDir12
$psi.EnvironmentVariables.Remove("DARNER_RTXPT_V2_SUITE")
$psi.EnvironmentVariables.Remove("DARNER_RTXPT_V2_FREEZE")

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
        Start-Sleep -Milliseconds 120
    }
    throw "Timed out after ${Sec}s waiting for IPC ack seq=$Seq"
}

Write-Host "[run-night-drive-oracle5] Launching $Scene -> $workDir"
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

$motionDir = Join-Path $workDir "motion"
New-Item -ItemType Directory -Force -Path $motionDir | Out-Null
$afterPaths = @()
$prevPath = Join-Path $workDir "headlight_prev.png"
$stockPath = Join-Path $workDir "headlight_stock.png"

try {
    # Wait through loading + vehicle entry + acceleration (after 36s), capture pre-sweep frame (`headlight_prev.png`)
    $ack1 = Send-BatchAndWait -Proc $proc -Seq 1 -Sec $TimeoutSec -Lines @(
        "profile neeat",
        "wait $WarmupFrames",
        "shot $prevPath"
    )
    # Capture burst during steering sweep / motion (`f+0..f+BurstFrames-1`)
    for ($i = 0; $i -lt ($BurstFrames - 1); $i++) {
        $p = Join-Path $motionDir ("move-f{0:D2}.png" -f $i)
        $afterPaths += $p
        $null = Send-BatchAndWait -Proc $proc -Seq (2 + $i) -Sec 30 -Lines @(
            "wait 3",
            "shot $p"
        )
    }
    # Freeze on the final sweep frame so NEE-AT final frame & Stock reference compare the EXACT same vehicle pose!
    $pLast = Join-Path $motionDir ("move-f{0:D2}.png" -f ($BurstFrames - 1))
    $afterPaths += $pLast
    $null = Send-BatchAndWait -Proc $proc -Seq (1 + $BurstFrames) -Sec 60 -Lines @(
        "freeze on",
        "wait 6",
        "shot $pLast"
    )
    $null = Send-BatchAndWait -Proc $proc -Seq (2 + $BurstFrames) -Sec 90 -Lines @(
        "profile stock",
        "wait 20",
        "shot $stockPath",
        "freeze off"
    )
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

$outJson = Join-Path $workDir "oracle5_report.json"
& $oraclePs `
    -Scene $Scene `
    -MotionDir $motionDir `
    -HeadlightPrev $prevPath `
    -HeadlightAfter $afterPaths `
    -HeadlightStock $stockPath `
    -DxilDir $dxilDir12 `
    -LogPath $logPath `
    -OutPath $outJson
exit $LASTEXITCODE

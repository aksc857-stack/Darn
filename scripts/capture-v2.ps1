param(
    [Parameter(Mandatory=$true)][ValidateSet("car-palms", "ch2-sarc0001", "water-deck", "bridge-water")][string]$Scene,
    [ValidateSet("ultra", "reference")][string]$Mode = "ultra",
    [string]$Tag = "m1",
    [switch]$Dump,
    [string]$Probe = "",
    [string]$CustomFrames = "",
    [string]$CustomDumpFrame = "",
    [string]$ShaderDir = "",
    [string[]]$ExtraEnv = @(),
    [int]$TimeoutSec = 130
)

$ErrorActionPreference = "Stop"

$wsRoot    = "C:\Users\paale\Downloads\GTA.6.Recomp-InsaneRamZes"
$repoRoot  = Join-Path $wsRoot "Darner-rtxpt-v2"
$gameRoot  = Join-Path $wsRoot "Game"
$darnerExe = Join-Path $repoRoot "target\release\darner.exe"
$gameExe   = Join-Path $gameRoot "game_scarlett_master.exe"
$outBase   = Join-Path $gameRoot ".tmp\rtxpt-v2-$Tag-$Mode"
$testHome  = Join-Path $gameRoot ".tmp\rtxpt-test-home"
$cacheDir  = Join-Path $env:LOCALAPPDATA "darner\cache-next"
if (-not (Test-Path $cacheDir)) { $cacheDir = Join-Path $env:LOCALAPPDATA "darner\cache" }
$dlssDir   = Join-Path $env:LOCALAPPDATA "darner\nvidia-sdk\Streamline\bin\x64"
if (-not (Test-Path $dlssDir)) { $dlssDir = Join-Path $gameRoot "nvidia-rt\Streamline\bin\x64" }
$profSrc   = Join-Path $gameRoot ".tmp\rtxpt-clean-saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SettingsProfileSettings~0b4e25fca06268d0"
$ch2Saves  = Join-Path $wsRoot "Chapter 2 - Can control both characters\saves"

New-Item -ItemType Directory -Force -Path $testHome, $outBase | Out-Null

$inputScript = Join-Path $outBase "auto-iis.txt"
@"
10s press A 200
14s press A 200
18s press A 200
22s press A 200
"@ | Set-Content -Path $inputScript -Encoding ASCII

$shotDir = Join-Path $outBase $Scene
if (Test-Path $shotDir) { Remove-Item -Recurse -Force $shotDir }
New-Item -ItemType Directory -Force -Path $shotDir | Out-Null

$tmpData = Join-Path $outBase ("data-" + $Scene)
if (Test-Path $tmpData) { Remove-Item -Recurse -Force $tmpData }

if ($Scene -in @("car-palms", "water-deck", "bridge-water")) {
    Copy-Item -Recurse -Force (Join-Path $gameRoot ("rr-fixtures\" + $Scene)) $tmpData
    $frames = "258-265"
    $lastFrame = 265
    $dumpFrame = "260"
} else {
    $dstSave = Join-Path $tmpData "7952987A\saves"
    New-Item -ItemType Directory -Force -Path (Split-Path $dstSave) | Out-Null
    Copy-Item -Recurse -Force $ch2Saves $dstSave
    Get-ChildItem -Recurse -Directory $tmpData | Where-Object { $_.Name -match '^SARC\d+' -and $_.Name -notmatch '^SARC0001' } | Remove-Item -Recurse -Force
    $profDst = Join-Path $tmpData "7952987A\saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SettingsProfileSettings~0b4e25fca06268d0"
    if ((Test-Path $profSrc) -and -not (Test-Path $profDst)) {
        Copy-Item -Recurse -Force $profSrc $profDst
    }
    $frames = "398-405"
    $lastFrame = 405
    $dumpFrame = "400"
}

if (-not [string]::IsNullOrWhiteSpace($CustomFrames)) {
    $frames = $CustomFrames
    $lastFrame = [int](($CustomFrames -split '[,-]' | ForEach-Object { [int]$_.Trim() } | Measure-Object -Maximum).Maximum)
}

if (-not [string]::IsNullOrWhiteSpace($CustomDumpFrame)) {
    $dumpFrame = $CustomDumpFrame
}

$lastFile = Join-Path $shotDir ("rr-f{0:D4}.png" -f $lastFrame)
$logFile  = Join-Path $outBase "$Scene.log"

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
$psi.EnvironmentVariables.Remove("DARNER_GPU_UPLOAD") # ReBAR ON by default (matches Darner default)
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
$psi.EnvironmentVariables["DARNER_RR_SHOT_DIR"] = $shotDir
$psi.EnvironmentVariables["DARNER_RR_SHOT_FRAMES"] = $frames
$psi.EnvironmentVariables["DARNER_RTXPT_V2"] = $Mode
if (-not [string]::IsNullOrWhiteSpace($ShaderDir)) {
    $psi.EnvironmentVariables["DARNER_RTXPT_V2_SHADERS"] = $ShaderDir
} else {
    $psi.EnvironmentVariables.Remove("DARNER_RTXPT_V2_SHADERS")
}
foreach ($kv in $ExtraEnv) {
    $idx = $kv.IndexOf('=')
    if ($idx -gt 0) {
        $psi.EnvironmentVariables[$kv.Substring(0, $idx)] = $kv.Substring($idx + 1)
    }
}
if ($Dump) {
    $dumpDir = Join-Path $outBase "dump-$Scene"
    if (Test-Path $dumpDir) { Remove-Item -Recurse -Force $dumpDir }
    $psi.EnvironmentVariables["DARNER_RTXPT_V2_DUMP"] = $dumpDir
    $psi.EnvironmentVariables["DARNER_RTXPT_V2_DUMP_FRAME"] = $dumpFrame
}
if (-not [string]::IsNullOrWhiteSpace($Probe)) {
    $psi.EnvironmentVariables["DARNER_RTXPT_V2_PROBE"] = $Probe
}

Write-Host ("Launching RTXPT v2 [{0}/{1}] frames={2} dump={3}..." -f $Mode, $Scene, $frames, $Dump.IsPresent)
$proc = [System.Diagnostics.Process]::Start($psi)
$outTask = $proc.StandardOutput.ReadToEndAsync()
$errTask = $proc.StandardError.ReadToEndAsync()
$sw = [System.Diagnostics.Stopwatch]::StartNew()
while (-not $proc.HasExited -and $sw.Elapsed.TotalSeconds -lt $TimeoutSec) {
    if (Test-Path $lastFile) {
        Start-Sleep -Milliseconds 1200
        break
    }
    Start-Sleep -Milliseconds 500
}
if (-not $proc.HasExited) {
    try { $proc.Kill() } catch {}
}
$proc.WaitForExit(5000) | Out-Null
$stdout = $outTask.Result
$stderr = $errTask.Result
($stdout + "`n" + $stderr) | Set-Content -Path $logFile -Encoding UTF8

Write-Host ("Finished in {0:F1}s | exit={1} | lastFile={2}" -f $sw.Elapsed.TotalSeconds, $proc.ExitCode, (Test-Path $lastFile))
Write-Host "Log:   $logFile"
Write-Host "Shots: $shotDir"
if ($Dump) { Write-Host "Dump:  $dumpDir" }
if (Test-Path $lastFile) {
    $flickerScript = Join-Path $repoRoot "scripts\verify-flicker.ps1"
    if (Test-Path $flickerScript) {
        & powershell -ExecutionPolicy Bypass -File $flickerScript -ShotDir $shotDir
    }
}

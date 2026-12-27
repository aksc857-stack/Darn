# Deterministic Specular Motion Vector & In-Motion Reflection Stability Repro.
# Runs ONE single darner.exe session across NEE-AT, Balanced, and unbiased Stock:
#   - Captures a 6-shot active-motion pan + immediate inertia-motion binary GPU dump
#     (`rtxpt_spec_hitt.bin`, `rtxpt_spec_mv.bin`, `motion.bin`, `rtxpt_normals_rough.bin`,
#     `rtxpt_depth.bin`, `depth.bin`), then completes the exact 360-deg wrap!
#   - Captures 8-frame static flicker + per-pass GPU timestamps (`DARNER_PROFILE_PASSES=1`).
#   - Automatically scores `hitT` coverage, SpecularMvec spatial jitter, and PSR depth mismatch.
param(
    [ValidateSet("night-interior", "ch2-sarc0000", "ch2-sarc0001", "ch1-sarc0000", "ch2-sarc0006", "car-palms")]
    [string]$Scene = "night-interior",
    [string]$Tag = "specmv-before",
    [int]$IntroSettleFrames = 320
)
$ErrorActionPreference = "Stop"

$wsRoot    = "C:\Users\paale\Downloads\GTA.6.Recomp-InsaneRamZes"
$repoRoot  = Join-Path $wsRoot "Darner-rtxpt-v2"
$gameRoot  = Join-Path $wsRoot "Game"
$darnerExe = Join-Path $gameRoot "native\darner.exe"
$nativeDir = Join-Path $gameRoot "native"
$dxilDir12 = Join-Path $repoRoot "target\rtxpt-v2-shaders-dxr12"
$workDir   = Join-Path $gameRoot (".tmp\rtxpt-specmv-" + $Tag)
$tmpData   = Join-Path $workDir "data"
$testHome  = Join-Path $gameRoot ".tmp\rtxpt-test-home"
$cacheDir  = Join-Path $env:LOCALAPPDATA "darner\cache-next"
if (-not (Test-Path $cacheDir)) { $cacheDir = Join-Path $env:LOCALAPPDATA "darner\cache" }
$dlssDir   = Join-Path $env:LOCALAPPDATA "darner\nvidia-sdk\Streamline\bin\x64"
if (-not (Test-Path $dlssDir)) { $dlssDir = Join-Path $gameRoot "nvidia-rt\Streamline\bin\x64" }
$profSrc   = Join-Path $gameRoot ".tmp\rtxpt-clean-saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SettingsProfileSettings~0b4e25fca06268d0"

if (Test-Path $workDir) { Remove-Item -Recurse -Force $workDir }
New-Item -ItemType Directory -Force -Path $workDir | Out-Null

if ($Scene -eq "night-interior") {
    $srcDir = Join-Path $gameRoot ".tmp\rtxpt-night-interior-save"
    Copy-Item -Recurse -Force $srcDir $tmpData
} elseif ($Scene -in @("car-palms", "water-deck", "bridge-water")) {
    $srcDir = Join-Path $gameRoot ("rr-fixtures\" + $Scene)
    Copy-Item -Recurse -Force $srcDir $tmpData
} else {
    $dstSave = Join-Path $tmpData "7952987A\saves"
    New-Item -ItemType Directory -Force -Path (Split-Path $dstSave) | Out-Null
    $saveSrc = if ($Scene -like "ch1-*") { Join-Path $wsRoot "Chapter 1 Missions 1-19\saves" }
               else { Join-Path $wsRoot "Chapter 2 - Can control both characters\saves" }
    $onlyPat = if ($Scene -match 'sarc(\d{4})$') { "^SARC$($matches[1])" } else { "^SARC0001" }
    Copy-Item -Recurse -Force $saveSrc $dstSave
    Get-ChildItem -Recurse -Directory $tmpData | Where-Object { $_.Name -match '^SARC\d+' -and $_.Name -notmatch $onlyPat } | Remove-Item -Recurse -Force
    $profDst = Join-Path $tmpData "7952987A\saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SettingsProfileSettings~0b4e25fca06268d0"
    if ((Test-Path $profSrc) -and -not (Test-Path $profDst)) {
        Copy-Item -Recurse -Force $profSrc $profDst
    }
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
$psi.EnvironmentVariables["DARNER_PROFILE_PASSES"] = "1"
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
                    Write-Host ("  [seq={0,2}] frame={1,4} profile={2,-12} fps={3,5:N1} spinErr={4,5:F2}deg elapsed={5:N0}ms" -f $ack.seq, $ack.frame, $ack.profile, $ack.fps, $ack.spin_err_deg, $ack.elapsed_ms)
                    return $ack
                }
            } catch {}
        }
        Start-Sleep -Milliseconds 50
    }
    throw "Timed out waiting for seq=$Seq"
}

Write-Host "=== Specular MV Motion Repro ($Scene, tag=$Tag) ==="
$proc = [System.Diagnostics.Process]::Start($psi)
$outTask = $proc.StandardOutput.ReadToEndAsync()
$errTask = $proc.StandardError.ReadToEndAsync()

try {
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    # Wait for scene boot + OMM settle
    $null = Send-Batch $proc 1 @("profile neeat", "wait $IntroSettleFrames") 180

    # 1. NEE-AT: active 30-deg pan WITH mid-spin GPU dump at peak angular velocity + 330-deg wrap + flicker + profile
    $null = Send-Batch $proc 2 @(
        "spin 30 6 $workDir\move_neeat 0.70 $workDir\dump_neeat_motion",
        "wait 6",
        "spin 330 6 $workDir\spin_neeat 0.85",
        "wait 15",
        "flicker 8 $workDir\flk_neeat",
        "gpuprofile 30 $workDir\prof_neeat.json"
    ) 180

    # 2. Balanced: active 30-deg pan WITH mid-spin GPU dump + 330-deg wrap + profile
    $null = Send-Batch $proc 3 @(
        "profile balanced",
        "wait 25",
        "spin 30 6 $workDir\move_bal 0.70 $workDir\dump_bal_motion",
        "wait 6",
        "spin 330 0 - 0.85",
        "wait 15",
        "gpuprofile 30 $workDir\prof_bal.json"
    ) 180

    # 3. Stock (unbiased): active 30-deg pan + 330-deg wrap + flicker + profile
    $null = Send-Batch $proc 4 @(
        "profile stock",
        "wait 25",
        "spin 30 6 $workDir\move_stock 0.70",
        "spin 330 0 - 0.85",
        "wait 15",
        "flicker 8 $workDir\flk_stock",
        "gpuprofile 30 $workDir\prof_stock.json"
    ) 180

    $null = Send-Batch $proc 5 @("quit") 30
    $null = $proc.WaitForExit(15000)
    Write-Host ("Total session time: {0:N1}s" -f $sw.Elapsed.TotalSeconds)
} finally {
    if (-not $proc.HasExited) { $proc.Kill() }
    [System.IO.File]::WriteAllText($logPath, $outTask.GetAwaiter().GetResult())
    [System.IO.File]::WriteAllText($errPath, $errTask.GetAwaiter().GetResult())
}

$dred = Select-String -Path $logPath,$errPath -Pattern "DRED|DEVICE_REMOVED|0x887A" -ErrorAction SilentlyContinue
Write-Host ("DRED/DeviceRemoved hits: {0}" -f @($dred).Count)

# Run binary dump Specular MV & HitT forensic analyzer
& (Join-Path $repoRoot "scripts\analyze-specmv-dump.ps1") -WorkDir $workDir

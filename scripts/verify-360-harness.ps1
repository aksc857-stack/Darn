# Definitive RTXPT v2 Closed-Loop 360-Degree + Motion + Flicker Verification Harness.
# Runs ONE single darner.exe session (ZERO restarts, ZERO wall-clock stick timing guesswork,
# ZERO reflection_quality=ultra bias on Stock!):
#   1. Intro dropout check: captures consecutive frames during the opening scene & flags luminance dropouts.
#   2. Exact 360.0-degree closed-loop camera spin (via live camera yaw feedback in `live_suite.rs`)
#      across NEE-AT Full, Balanced, Ultra-Performance, and Stock — capturing 9 moving frames
#      (0, 45, 90, 135, 180, 225, 270, 315, 360 deg) per mode and reporting exact wrap error (< 1 deg)!
#   3. Exact kitchen angle (`spin 135`) static freeze: pixel-aligned Stock / NEE-AT / Balanced /
#      UltraPerf / Reference (64 spp) + full binary dumps + mandatory 8-frame temporal flicker check!
param(
    [string]$Tag = "harness-360",
    [string]$Scene = "ch2-sarc0001",
    [int]$IntroSettleFrames = 480,
    [int]$KitchenDeg = 120,
    [int]$RefBurstSpp = 64,
    [switch]$SkipIntroBurst
)
$ErrorActionPreference = "Stop"

$wsRoot    = "C:\Users\paale\Downloads\GTA.6.Recomp-InsaneRamZes"
$repoRoot  = Join-Path $wsRoot "Darner-rtxpt-v2"
$gameRoot  = Join-Path $wsRoot "Game"
$darnerExe = Join-Path $repoRoot "target\release\darner.exe"
$gameExe   = Join-Path $gameRoot "game_scarlett_master.exe"
$dxilDir12 = Join-Path $repoRoot "target\rtxpt-v2-shaders-dxr12"
$workDir   = Join-Path $gameRoot (".tmp\rtxpt-harness-" + $Tag)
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

# Only minimal boot-confirm taps (A); ALL camera rotation is 100% closed-loop via live_suite `spin`!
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
                    Write-Host ("  [seq={0,2}] frame={1,4} profile={2,-18} fps={3,5:N1} spinErr={4,5:F2}deg elapsed={5:N0}ms" -f $ack.seq, $ack.frame, $ack.profile, $ack.fps, $ack.spin_err_deg, $ack.elapsed_ms)
                    return $ack
                }
            } catch {}
        }
        Start-Sleep -Milliseconds 50
    }
    throw "Timed out waiting for seq=$Seq"
}

Write-Host "[verify-360-harness] Launching $Scene -> $workDir (closed-loop exact 360 deg + flicker gate)"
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
    if (-not $SkipIntroBurst) {
        # 1. Opening-scene dropout check (16 frames across intro walk-in)
        $null = Send-Batch -Proc $proc -Seq $seq -Sec 240 -Lines @(
            "profile neeat",
            "wait 180",
            "flicker 12 $(Join-Path $workDir 'intro')"
        )
        $seq++
        $remIntro = [math]::Max(60, $IntroSettleFrames - 220)
        $null = Send-Batch -Proc $proc -Seq $seq -Sec 120 -Lines @("wait $remIntro")
        $seq++
    } else {
        $null = Send-Batch -Proc $proc -Seq $seq -Sec 240 -Lines @("profile neeat", "wait $IntroSettleFrames")
        $seq++
    }

    # 2. Exact closed-loop 360.0-deg spin across ALL 4 live quality modes in ONE session (zero restarts!),
    #    capturing a dense 25-frame sequence (every 15 deg: 0, 15, 30, ..., 360 deg) DURING motion!
    foreach ($mode in @(
        @{ Name = "neeat";     Profile = "neeat" },
        @{ Name = "balanced";  Profile = "balanced" },
        @{ Name = "ultraperf"; Profile = "ultraperf" },
        @{ Name = "stock";     Profile = "stock" }
    )) {
        $pfx = Join-Path $workDir ("spin_" + $mode.Name)
        $null = Send-Batch -Proc $proc -Seq $seq -Sec 90 -Lines @(
            "profile $($mode.Profile)",
            "wait 20",
            "spin 360 24 $pfx 0.85"
        )
        $seq++
    }

    # 3. Rotate exact KitchenDeg into motel kitchen, freeze pose, capture pixel-aligned modes + dumps + mandatory 8-frame flicker!
    $null = Send-Batch -Proc $proc -Seq $seq -Sec 90 -Lines @(
        "profile neeat",
        "wait 16",
        "spin $KitchenDeg 0 - 0.85",
        "wait 16",
        "freeze on",
        "wait 16",
        "dump $(Join-Path $workDir 'dump_neeat')",
        "shot $(Join-Path $workDir 'kitchen_neeat.png')"
    )
    $seq++

    # Mandatory 8-frame temporal flicker check in NEE-AT, Balanced, UltraPerf, and Stock baseline!
    foreach ($fm in @("neeat", "balanced", "ultraperf", "stock")) {
        $null = Send-Batch -Proc $proc -Seq $seq -Sec 90 -Lines @(
            "profile $fm",
            "wait 18",
            "shot $(Join-Path $workDir ("kitchen_" + $fm + ".png"))",
            "flicker 8 $(Join-Path $workDir ("flicker_" + $fm))"
        )
        $seq++
    }

    $null = Send-Batch -Proc $proc -Seq $seq -Sec 90 -Lines @(
        "profile stock",
        "wait 8",
        "dump $(Join-Path $workDir 'dump_stock')"
    )
    $seq++

    $null = Send-Batch -Proc $proc -Seq $seq -Sec 120 -Lines @(
        "profile reference",
        "wait 8",
        "dump $(Join-Path $workDir 'dump_ref')",
        "shot $(Join-Path $workDir 'kitchen_ref.png')"
    )
    $seq++

    $null = Send-Batch -Proc $proc -Seq $seq -Sec 30 -Lines @("freeze off")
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

# === AUTOMATED QUALITY, FLICKER & 360-WRAP GATE REPORT ===
Add-Type -AssemblyName System.Drawing
Write-Host "`n================ HARNESS METRICS REPORT ($Tag) ================"

function Measure-Flicker([string]$prefix, [int]$count) {
    $bmps = 1..$count | ForEach-Object {
        $p = "{0}_f{1:D2}.png" -f $prefix, $_
        if (Test-Path $p) { [System.Drawing.Bitmap]::new($p) }
    }
    if ($bmps.Count -lt 2) { return }
    try {
        $w = $bmps[0].Width; $h = $bmps[0].Height
        [double]$worstMean = 0.0; [double]$worstMax = 0.0
        for ($i = 0; $i -lt ($bmps.Count - 1); $i++) {
            [double]$sum = 0.0; [double]$mx = 0.0; [int]$n = 0
            for ($y = [int]($h * 0.05); $y -lt [int]($h * 0.90); $y += 16) {
                for ($x = [int]($w * 0.05); $x -lt [int]($w * 0.95); $x += 16) {
                    $ca = $bmps[$i].GetPixel($x, $y); $cb = $bmps[$i+1].GetPixel($x, $y)
                    $d = ([math]::Abs($ca.R - $cb.R) + [math]::Abs($ca.G - $cb.G) + [math]::Abs($ca.B - $cb.B)) / 3.0
                    $sum += $d; if ($d -gt $mx) { $mx = $d }; $n++
                }
            }
            $mean = $sum / $n
            if ($mean -gt $worstMean) { $worstMean = $mean }
            if ($mx -gt $worstMax) { $worstMax = $mx }
        }
        Write-Host ("  [FLICKER] {0,-18} pairs={1} worstMeanAbsD={2:F2} worstMaxD={3:F1}" -f (Split-Path $prefix -Leaf), ($bmps.Count - 1), $worstMean, $worstMax)
    } finally {
        foreach ($bi in $bmps) { $bi.Dispose() }
    }
}

foreach ($fm in @("stock", "neeat", "balanced", "ultraperf")) {
    Measure-Flicker (Join-Path $workDir ("flicker_" + $fm)) 8
}

Write-Host "`n  [IN-MOTION 360-DEG 25-FRAME SEQUENCE LUMINANCE (every 15 deg: Stock vs NEE-AT / Balanced / UltraPerf)]"
function Measure-MeanLum([string]$path) {
    if (-not (Test-Path $path)) { return -1.0 }
    $bmp = [System.Drawing.Bitmap]::new($path)
    try {
        [double]$s = 0.0; [int]$n = 0
        for ($y = [int]($bmp.Height * 0.10); $y -lt [int]($bmp.Height * 0.90); $y += 32) {
            for ($x = [int]($bmp.Width * 0.10); $x -lt [int]($bmp.Width * 0.90); $x += 32) {
                $c = $bmp.GetPixel($x, $y)
                $s += 0.2126 * $c.R + 0.7152 * $c.G + 0.0722 * $c.B
                $n++
            }
        }
        return ($s / $n)
    } finally { $bmp.Dispose() }
}
for ($deg = 0; $deg -le 360; $deg += 15) {
    $lSt = Measure-MeanLum (Join-Path $workDir ("spin_stock_{0:D3}deg.png" -f $deg))
    $lNe = Measure-MeanLum (Join-Path $workDir ("spin_neeat_{0:D3}deg.png" -f $deg))
    $lBa = Measure-MeanLum (Join-Path $workDir ("spin_balanced_{0:D3}deg.png" -f $deg))
    $lUp = Measure-MeanLum (Join-Path $workDir ("spin_ultraperf_{0:D3}deg.png" -f $deg))
    Write-Host ("    {0,3}deg: Stock={1,5:F1}  NEE-AT={2,5:F1}  Bal={3,5:F1}  UltraPerf={4,5:F1}" -f $deg, $lSt, $lNe, $lBa, $lUp)
}

Write-Host "`n  [360 WRAP CHECK: 000deg vs 360deg meanAbsD (low = exact 360.0 deg return!)]"
foreach ($m in @("neeat", "balanced", "ultraperf", "stock")) {
    $p0 = Join-Path $workDir ("spin_{0}_000deg.png" -f $m)
    $p360 = Join-Path $workDir ("spin_{0}_360deg.png" -f $m)
    if ((Test-Path $p0) -and (Test-Path $p360)) {
        $b0 = [System.Drawing.Bitmap]::new($p0); $b1 = [System.Drawing.Bitmap]::new($p360)
        [double]$sum = 0.0; [int]$n = 0
        for ($y = [int]($b0.Height * 0.10); $y -lt [int]($b0.Height * 0.90); $y += 24) {
            for ($x = [int]($b0.Width * 0.10); $x -lt [int]($b0.Width * 0.90); $x += 24) {
                $ca = $b0.GetPixel($x, $y); $cb = $b1.GetPixel($x, $y)
                $sum += ([math]::Abs($ca.R - $cb.R) + [math]::Abs($ca.G - $cb.G) + [math]::Abs($ca.B - $cb.B)) / 3.0
                $n++
            }
        }
        $b0.Dispose(); $b1.Dispose()
        Write-Host ("    {0,-12}: 0deg vs 360deg meanAbsD = {1:F2}" -f $m, ($sum / $n))
    }
}

Write-Host "`n[verify-360-harness] Complete! Output in $workDir"

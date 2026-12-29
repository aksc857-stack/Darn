# Single-launch live Stock-to-Reference capture & verification suite for RTXPT v2.
# Launches ONE save ONCE (with ReBAR ON by default), switches live through every requested
# rendering path on the exact same live world state, captures consecutive 4K PNGs per mode,
# runs single-frame frozen-world 64-spp Reference (zero ocean/cloud/character motion blur),
# verifies DLSS-RR + ReBAR, generates automatic per-mode Flicker / ΔReference / ΔStock heatmaps,
# writes summary.json, and refreshes the clean RTXPT v2 Web UI.
param(
    [Parameter(Mandatory=$true)][string]$Scene,
    [string]$SaveDir = "",
    [string]$Tag = "v2",
    [string]$Suite = "stock:90:5,ultra-performance:30:5,balanced:30:5,neeat:35:6,restir-both:35:6,restir-pt:35:6,reference:12:1",
    [int]$RefBurstSpp = 64,
    [switch]$FreezeFrame,
    [int]$StartFrame = 0,
    [string]$ShaderDir = "",
    [string[]]$ExtraEnv = @(),
    [int]$TimeoutSec = 180,
    [switch]$SkipViewerRebuild
)

$ErrorActionPreference = "Stop"

$wsRoot    = "C:\Users\paale\Downloads\GTA.6.Recomp-InsaneRamZes"
$repoRoot  = Join-Path $wsRoot "Darner-rtxpt-v2"
$gameRoot  = Join-Path $wsRoot "Game"
$darnerExe = Join-Path $gameRoot "native\darner.exe"
$nativeDir = Join-Path $gameRoot "native"
$outBase   = Join-Path $gameRoot ".tmp\rtxpt-v2-suite-$Tag"
$testHome  = Join-Path $gameRoot ".tmp\rtxpt-test-home"
$cacheDir  = Join-Path $env:LOCALAPPDATA "darner\cache-next"
if (-not (Test-Path $cacheDir)) { $cacheDir = Join-Path $env:LOCALAPPDATA "darner\cache" }
$dlssDir   = Join-Path $env:LOCALAPPDATA "darner\nvidia-sdk\Streamline\bin\x64"
if (-not (Test-Path $dlssDir)) { $dlssDir = Join-Path $gameRoot "nvidia-rt\Streamline\bin\x64" }
$profSrc   = Join-Path $gameRoot ".tmp\rtxpt-clean-saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SettingsProfileSettings~0b4e25fca06268d0"
$ch1Saves  = Join-Path $wsRoot "Chapter 1 Missions 1-19\saves"
$ch2Saves  = Join-Path $wsRoot "Chapter 2 - Can control both characters\saves"
$ch3Boobie = Join-Path $wsRoot "gta6saves\Chapter 3\01 - Boobie Time - 31.21 pct\saves"

New-Item -ItemType Directory -Force -Path $outBase | Out-Null
$shotDir = Join-Path $outBase $Scene
if (Test-Path $shotDir) { Remove-Item -Recurse -Force $shotDir }
New-Item -ItemType Directory -Force -Path $shotDir | Out-Null

$tmpData = Join-Path $outBase ("data-" + $Scene)
if (Test-Path $tmpData) { Remove-Item -Recurse -Force $tmpData }

$inputScript = Join-Path $outBase "auto-iis.txt"
@"
10s press A 200
14s press A 200
18s press A 200
22s press A 200
"@ | Set-Content -Path $inputScript -Encoding ASCII

if (-not [string]::IsNullOrWhiteSpace($SaveDir)) {
    if (-not (Test-Path $SaveDir)) { throw "SaveDir does not exist: $SaveDir" }
    $dstSave = Join-Path $tmpData "7952987A\saves"
    New-Item -ItemType Directory -Force -Path (Split-Path $dstSave) | Out-Null
    Copy-Item -Recurse -Force $SaveDir $dstSave
    $profDst = Join-Path $tmpData "7952987A\saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SettingsProfileSettings~0b4e25fca06268d0"
    if ((Test-Path $profSrc) -and -not (Test-Path $profDst)) {
        Copy-Item -Recurse -Force $profSrc $profDst
    }
    if ($StartFrame -le 0) { $StartFrame = 420 }
} elseif ($Scene -in @("car-palms", "water-deck", "bridge-water")) {
    Copy-Item -Recurse -Force (Join-Path $gameRoot ("rr-fixtures\" + $Scene)) $tmpData
    if ($StartFrame -le 0) { $StartFrame = if ($Scene -eq "car-palms") { 450 } elseif ($Scene -eq "bridge-water") { 400 } else { 250 } }
} else {
    $dstSave = Join-Path $tmpData "7952987A\saves"
    New-Item -ItemType Directory -Force -Path (Split-Path $dstSave) | Out-Null
    $saveSrc = if ($Scene -eq "night-deck") { Join-Path $gameRoot ".tmp\rtxpt-clean-saves" }
               elseif ($Scene -eq "ch3-boobie") { $ch3Boobie }
               elseif ($Scene -like "ch1-*") { $ch1Saves }
               else { $ch2Saves }
    $onlyPat = if ($Scene -eq "night-deck") {
        "^SARC0015"
    } elseif ($Scene -eq "ch3-boobie") {
        "^SARC"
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
    if ($StartFrame -le 0) {
        $StartFrame = if ($Scene -in @("ch2-sarc0000", "ch2-sarc0002", "ch2-sarc0006", "ch1-sarc0010", "ch1-sarc0012", "ch3-boobie")) { 450 }
                      elseif ($Scene -eq "ch2-sarc0001") { 360 }
                      else { 250 }
    }
}

$doneFile = Join-Path $shotDir "suite-done.json"
$logFile  = Join-Path $outBase "$Scene.log"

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
# ReBAR ON by default (matches Darner default `DARNER_GPU_UPLOAD=1` / unset)
$psi.EnvironmentVariables.Remove("DARNER_GPU_UPLOAD")
# Uncap GTA VI's 30 FPS console frame-rate limiter so FPS & GPU frame times reflect true performance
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
$psi.EnvironmentVariables["DARNER_RTXPT_V2_SUITE"] = $Suite
$psi.EnvironmentVariables["DARNER_RTXPT_V2_SUITE_START"] = "$StartFrame"
$psi.EnvironmentVariables["DARNER_RTXPT_V2_SUITE_DIR"] = $shotDir
if ($RefBurstSpp -gt 1) {
    $psi.EnvironmentVariables["DARNER_RTXPT_V2_REF_BURST_SPP"] = "$RefBurstSpp"
} else {
    $psi.EnvironmentVariables.Remove("DARNER_RTXPT_V2_REF_BURST_SPP")
}
if ($FreezeFrame) {
    $psi.EnvironmentVariables["DARNER_RTXPT_V2_FREEZE"] = "1"
} else {
    $psi.EnvironmentVariables.Remove("DARNER_RTXPT_V2_FREEZE")
}
if (-not [string]::IsNullOrWhiteSpace($ShaderDir)) {
    $psi.EnvironmentVariables["DARNER_RTXPT_V2_SHADERS"] = $ShaderDir
} else {
    $defaultShaderDir = Join-Path $repoRoot "target\rtxpt-v2-shaders-dxr12"
    if (Test-Path $defaultShaderDir) {
        $psi.EnvironmentVariables["DARNER_RTXPT_V2_SHADERS"] = $defaultShaderDir
    } else {
        $psi.EnvironmentVariables.Remove("DARNER_RTXPT_V2_SHADERS")
    }
}
foreach ($kv in $ExtraEnv) {
    $idx = $kv.IndexOf('=')
    if ($idx -gt 0) {
        $psi.EnvironmentVariables[$kv.Substring(0, $idx)] = $kv.Substring($idx + 1)
    }
}

Write-Host ("Launching 1-launch RTXPT v2 live suite [{0}] startFrame={1} refBurstSpp={2} freeze={3} (ReBAR=ON)" -f $Scene, $StartFrame, $RefBurstSpp, [bool]$FreezeFrame)
Write-Host ("Suite: {0}" -f $Suite)
$proc = [System.Diagnostics.Process]::Start($psi)
$outTask = $proc.StandardOutput.ReadToEndAsync()
$errTask = $proc.StandardError.ReadToEndAsync()
$sw = [System.Diagnostics.Stopwatch]::StartNew()
while (-not $proc.HasExited -and $sw.Elapsed.TotalSeconds -lt $TimeoutSec) {
    if (Test-Path $doneFile) {
        Start-Sleep -Milliseconds 600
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

Write-Host ("Finished in {0:F1}s | exit={1} | suiteDone={2}" -f $sw.Elapsed.TotalSeconds, $proc.ExitCode, (Test-Path $doneFile))
Write-Host "Log:   $logFile"
Write-Host "Shots: $shotDir"

$rrOk = (Select-String -Path $logFile -Pattern "DLSS Ray Reconstruction: first upscaling recorded" -SimpleMatch -Quiet) `
    -or (Select-String -Path $logFile -Pattern "Ray Reconstruction: to be had" -SimpleMatch -Quiet)
$rebarOk = $false
$rebarWay = "off"
foreach ($m in (Select-String -Path $logFile -Pattern "card memory the CPU maps")) {
    $line = $m.Line -replace "\x1b\[[0-9;]*m", ""
    if ($line -match 'supported=true') {
        $rebarOk = $true
        if ($line -match 'way="?([A-Za-z0-9_]+)"?') { $rebarWay = $Matches[1] }
        break
    }
}
if (-not $rebarOk) {
    if (Select-String -Path $logFile -Pattern "rebar_gpu_upload=true" -SimpleMatch -Quiet) {
        $rebarOk = $true
        $rebarWay = "gpu_upload"
    } elseif (Select-String -Path $logFile -Pattern "in_place: true" -SimpleMatch -Quiet) {
        $rebarOk = $true
        $rebarWay = "in_place"
    }
}
$frozenOk = (Select-String -Path $logFile -Pattern "frozen-frame snapshot captured" -SimpleMatch -Quiet) -or (Select-String -Path $logFile -Pattern "engine time-freeze engaged" -SimpleMatch -Quiet)
Write-Host ("DLSS-RR upscaling recorded: {0} | ReBAR active: {1} ({2}) | FrozenFrame: {3}" -f $rrOk, $rebarOk, $rebarWay, $frozenOk)

if (-not (Test-Path $doneFile)) {
    throw "Suite did not finish before timeout ($TimeoutSec s). Inspect $logFile."
}

$manifest = Get-Content -Raw -Path $doneFile | ConvertFrom-Json

Add-Type -AssemblyName System.Drawing
$csCode = @"
using System;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;

public static class V2SuiteAnalyzerV2 {
    public static byte[] LoadRgb(string path, out int w, out int h) {
        using (var bmp = new Bitmap(path)) {
            w = bmp.Width;
            h = bmp.Height;
            var rect = new Rectangle(0, 0, w, h);
            var data = bmp.LockBits(rect, ImageLockMode.ReadOnly, PixelFormat.Format24bppRgb);
            int stride = Math.Abs(data.Stride);
            byte[] buf = new byte[stride * h];
            Marshal.Copy(data.Scan0, buf, 0, buf.Length);
            bmp.UnlockBits(data);
            return buf;
        }
    }

    public static double MeanLuma(byte[] rgb, int w, int h) {
        int stride = rgb.Length / h;
        double sum = 0;
        long count = 0;
        for (int y = 0; y < h; y += 2) {
            int row = y * stride;
            for (int x = 0; x < w; x += 2) {
                int i = row + x * 3;
                sum += 0.2126 * rgb[i + 2] + 0.7152 * rgb[i + 1] + 0.0722 * rgb[i];
                count++;
            }
        }
        return count > 0 ? sum / count : 0.0;
    }

    public static double[] PairDiff(byte[] a, byte[] b, int w, int h) {
        int stride = a.Length / h;
        int[] hist = new int[256];
        double sumAbs = 0;
        double sumSq = 0;
        long n = 0;
        long over15 = 0;
        for (int y = 0; y < h; y += 2) {
            int row = y * stride;
            for (int x = 0; x < w; x += 2) {
                int i = row + x * 3;
                double la = 0.2126 * a[i + 2] + 0.7152 * a[i + 1] + 0.0722 * a[i];
                double lb = 0.2126 * b[i + 2] + 0.7152 * b[i + 1] + 0.0722 * b[i];
                double d = Math.Abs(la - lb);
                int di = (int)Math.Min(255, Math.Round(d));
                hist[di]++;
                sumAbs += d;
                sumSq += d * d;
                if (d >= 15.0) over15++;
                n++;
            }
        }
        long target95 = (long)(n * 0.95);
        long acc = 0;
        int p95 = 0;
        for (int k = 0; k < 256; k++) {
            acc += hist[k];
            if (acc >= target95) { p95 = k; break; }
        }
        return new double[] { sumAbs / n, Math.Sqrt(sumSq / n), p95, (100.0 * over15) / n };
    }

    private static void InfernoColor(double t, out byte r, out byte g, out byte b) {
        t = Math.Max(0.0, Math.Min(1.0, t));
        double rr, gg, bb;
        if (t < 0.25) {
            double u = t / 0.25;
            rr = 8 + u * 80;
            gg = 6 + u * 12;
            bb = 20 + u * 96;
        } else if (t < 0.5) {
            double u = (t - 0.25) / 0.25;
            rr = 88 + u * 116;
            gg = 18 + u * 44;
            bb = 116 - u * 34;
        } else if (t < 0.75) {
            double u = (t - 0.5) / 0.25;
            rr = 204 + u * 46;
            gg = 62 + u * 108;
            bb = 82 - u * 62;
        } else {
            double u = (t - 0.75) / 0.25;
            rr = 250 + u * 5;
            gg = 170 + u * 84;
            bb = 20 + u * 185;
        }
        r = (byte)Math.Max(0, Math.Min(255, (int)Math.Round(rr)));
        g = (byte)Math.Max(0, Math.Min(255, (int)Math.Round(gg)));
        b = (byte)Math.Max(0, Math.Min(255, (int)Math.Round(bb)));
    }

    private static void SaveHeatmap(double[] map, int mw, int mh, double maxScale, string outPath) {
        using (var bmp = new Bitmap(mw, mh, PixelFormat.Format24bppRgb)) {
            var rect = new Rectangle(0, 0, mw, mh);
            var data = bmp.LockBits(rect, ImageLockMode.WriteOnly, PixelFormat.Format24bppRgb);
            int stride = Math.Abs(data.Stride);
            byte[] dst = new byte[stride * mh];
            double invScale = maxScale > 1e-6 ? (1.0 / maxScale) : 1.0;
            for (int y = 0; y < mh; y++) {
                int row = y * stride;
                int mrow = y * mw;
                for (int x = 0; x < mw; x++) {
                    double v = Math.Pow(Math.Max(0.0, Math.Min(1.0, map[mrow + x] * invScale)), 0.78);
                    byte r, g, b;
                    InfernoColor(v, out r, out g, out b);
                    int i = row + x * 3;
                    dst[i] = b;
                    dst[i + 1] = g;
                    dst[i + 2] = r;
                }
            }
            Marshal.Copy(dst, 0, data.Scan0, dst.Length);
            bmp.UnlockBits(data);
            bmp.Save(outPath, ImageFormat.Png);
        }
    }

    public static void WriteFlickerHeatmap(byte[][] frames, int w, int h, double maxScale, string outPath) {
        int mw = w / 2;
        int mh = h / 2;
        int stride = frames[0].Length / h;
        double[] map = new double[mw * mh];
        for (int f = 1; f < frames.Length; f++) {
            byte[] a = frames[f - 1];
            byte[] b = frames[f];
            for (int y = 0; y < mh; y++) {
                int row = (y * 2) * stride;
                int mrow = y * mw;
                for (int x = 0; x < mw; x++) {
                    int i = row + (x * 2) * 3;
                    double la = 0.2126 * a[i + 2] + 0.7152 * a[i + 1] + 0.0722 * a[i];
                    double lb = 0.2126 * b[i + 2] + 0.7152 * b[i + 1] + 0.0722 * b[i];
                    double d = Math.Abs(la - lb);
                    if (d > map[mrow + x]) map[mrow + x] = d;
                }
            }
        }
        SaveHeatmap(map, mw, mh, maxScale, outPath);
    }

    public static void WriteDiffHeatmap(byte[] a, byte[] b, int w, int h, double maxScale, string outPath) {
        int mw = w / 2;
        int mh = h / 2;
        int stride = a.Length / h;
        double[] map = new double[mw * mh];
        for (int y = 0; y < mh; y++) {
            int row = (y * 2) * stride;
            int mrow = y * mw;
            for (int x = 0; x < mw; x++) {
                int i = row + (x * 2) * 3;
                double la = 0.2126 * a[i + 2] + 0.7152 * a[i + 1] + 0.0722 * a[i];
                double lb = 0.2126 * b[i + 2] + 0.7152 * b[i + 1] + 0.0722 * b[i];
                map[mrow + x] = Math.Abs(la - lb);
            }
        }
        SaveHeatmap(map, mw, mh, maxScale, outPath);
    }
}
"@
if (-not ("V2SuiteAnalyzerV2" -as [type])) {
    Add-Type -TypeDefinition $csCode -ReferencedAssemblies System.Drawing
}

$refStage = $manifest.stages | Where-Object { $_.profile -eq "reference" } | Select-Object -Last 1
$refRgb = $null; $refW = 0; $refH = 0; $refLuma = 0.0
if ($refStage -and $refStage.files.Count -gt 0) {
    $refPath = Join-Path $shotDir $refStage.files[-1]
    if (Test-Path $refPath) {
        $refRgb = [V2SuiteAnalyzerV2]::LoadRgb($refPath, [ref]$refW, [ref]$refH)
        $refLuma = [V2SuiteAnalyzerV2]::MeanLuma($refRgb, $refW, $refH)
    }
}

$stockStage = $manifest.stages | Where-Object { $_.profile -eq "stock" } | Select-Object -Last 1
$stockRgb = $null; $stockW = 0; $stockH = 0
if ($stockStage -and $stockStage.files.Count -gt 0) {
    $stockPath = Join-Path $shotDir $stockStage.files[-1]
    if (Test-Path $stockPath) {
        $stockRgb = [V2SuiteAnalyzerV2]::LoadRgb($stockPath, [ref]$stockW, [ref]$stockH)
    }
}

$rows = @()
Write-Host ""
Write-Host ("=== RTXPT v2 1-Launch Live Suite Summary [{0}] ({1}x{2} -> {3}x{4}) ===" -f $Scene, $manifest.render[0], $manifest.render[1], $manifest.upscale[0], $manifest.upscale[1])
Write-Host ("{0,-17} {1,6} {2,6} {3,7} {4,7} {5,7} {6,7} {7,7} {8,5} {9,7}" -f "Profile", "FPS", "ms", "Luma", "MAE_Stk", "MAE_Ref", "RMSE_Rf", "FlkAbsD", "p95", "px>=15")
Write-Host ("-" * 92)

foreach ($st in $manifest.stages) {
    $paths = @()
    foreach ($f in $st.files) {
        $fp = Join-Path $shotDir $f
        if (Test-Path $fp) { $paths += $fp }
    }
    if ($paths.Count -eq 0) { continue }

    $loaded = New-Object System.Collections.Generic.List[byte[]]
    $w = 0; $h = 0
    foreach ($p in $paths) {
        $loaded.Add([V2SuiteAnalyzerV2]::LoadRgb($p, [ref]$w, [ref]$h))
    }
    $lastRgb = $loaded[$loaded.Count - 1]
    $luma = [V2SuiteAnalyzerV2]::MeanLuma($lastRgb, $w, $h)

    $worstAbs = 0.0; $worstP95 = 0.0; $worst15 = 0.0
    for ($i = 1; $i -lt $loaded.Count; $i++) {
        $d = [V2SuiteAnalyzerV2]::PairDiff($loaded[$i - 1], $loaded[$i], $w, $h)
        if ($d[0] -gt $worstAbs) { $worstAbs = $d[0] }
        if ($d[2] -gt $worstP95) { $worstP95 = $d[2] }
        if ($d[3] -gt $worst15)  { $worst15  = $d[3] }
    }

    $flkPng = ""
    if ($loaded.Count -ge 2) {
        $flkName = "debug-flicker-$($st.profile).png"
        [V2SuiteAnalyzerV2]::WriteFlickerHeatmap($loaded.ToArray(), $w, $h, 24.0, (Join-Path $shotDir $flkName))
        $flkPng = $flkName
    }

    $dRefLum = 0.0; $maeRef = 0.0; $rmseRef = 0.0
    $diffRefPng = ""
    if ($refRgb -and $w -eq $refW -and $h -eq $refH) {
        $dRefLum = $luma - $refLuma
        $dr = [V2SuiteAnalyzerV2]::PairDiff($lastRgb, $refRgb, $w, $h)
        $maeRef = $dr[0]
        $rmseRef = $dr[1]
        if ($st.profile -ne "reference") {
            $diffRefName = "debug-diff-ref-$($st.profile).png"
            [V2SuiteAnalyzerV2]::WriteDiffHeatmap($lastRgb, $refRgb, $w, $h, 40.0, (Join-Path $shotDir $diffRefName))
            $diffRefPng = $diffRefName
        }
    }

    $maeStock = 0.0; $rmseStock = 0.0
    $diffStockPng = ""
    if ($stockRgb -and $w -eq $stockW -and $h -eq $stockH -and $st.profile -ne "stock") {
        $ds = [V2SuiteAnalyzerV2]::PairDiff($lastRgb, $stockRgb, $w, $h)
        $maeStock = $ds[0]
        $rmseStock = $ds[1]
        $diffStockName = "debug-diff-stock-$($st.profile).png"
        [V2SuiteAnalyzerV2]::WriteDiffHeatmap($lastRgb, $stockRgb, $w, $h, 40.0, (Join-Path $shotDir $diffStockName))
        $diffStockPng = $diffStockName
    }

    Write-Host ("{0,-17} {1,6:F1} {2,6:F1} {3,7:F1} {4,7:F2} {5,7:F2} {6,7:F2} {7,7:F2} {8,5:F0} {9,6:F2}%" -f `
        $st.profile, $st.fps, $st.avg_frame_ms, $luma, $maeStock, $maeRef, $rmseRef, $worstAbs, $worstP95, $worst15)

    $rowObj = [PSCustomObject]@{
        profile = $st.profile
        fps = [Math]::Round($st.fps, 2)
        avg_frame_ms = [Math]::Round($st.avg_frame_ms, 2)
        mean_luma = [Math]::Round($luma, 2)
        delta_luma_vs_ref = [Math]::Round($dRefLum, 2)
        mae_vs_stock = [Math]::Round($maeStock, 2)
        rmse_vs_stock = [Math]::Round($rmseStock, 2)
        mae_vs_ref = [Math]::Round($maeRef, 2)
        rmse_vs_ref = [Math]::Round($rmseRef, 2)
        flicker_worst_abs_d = [Math]::Round($worstAbs, 2)
        flicker_p95 = [int]$worstP95
        flicker_pct_ge15 = [Math]::Round($worst15, 3)
        last_shot = Split-Path -Leaf $paths[-1]
        flicker_heatmap = $flkPng
        diff_ref_heatmap = $diffRefPng
        diff_stock_heatmap = $diffStockPng
        gpu_profile = $st.gpu_profile
    }
    $rows += $rowObj
    if ($st.gpu_profile -and $st.gpu_profile.passes) {
        Write-Host ("  [GPU Profile] {0}: gfx={1:F2}ms (p95={2:F2}ms) cmp={3:F2}ms ({4}f)" -f `
            $st.profile, $st.gpu_profile.gpu_graphics_mean_ms, $st.gpu_profile.gpu_graphics_p95_ms, `
            $st.gpu_profile.gpu_compute_mean_ms, $st.gpu_profile.frames)
        foreach ($gp in ($st.gpu_profile.passes | Select-Object -First 8)) {
            Write-Host ("    {0,-24} [{1,-8}] mean={2,6:F3}ms  p50={3,6:F3}ms  p95={4,6:F3}ms  max={5,6:F3}ms" -f `
                $gp.name, $gp.queue, $gp.mean_ms, $gp.p50_ms, $gp.p95_ms, $gp.max_ms)
        }
    }
}

$summaryObj = [PSCustomObject]@{
    scene = $Scene
    tag = $Tag
    captured_at = (Get-Date).ToString("yyyy-MM-ddTHH:mm:ssK")
    render = $manifest.render
    upscale = $manifest.upscale
    ref_burst_spp = $RefBurstSpp
    frozen_frame = $frozenOk
    dlss_rr_recorded = $rrOk
    rebar_active = $rebarOk
    rebar_way = $rebarWay
    stages = $rows
}
$summaryPath = Join-Path $shotDir "summary.json"
$summaryObj | ConvertTo-Json -Depth 6 | Set-Content -Path $summaryPath -Encoding UTF8

# Run persistent automated numerical regression gates on EVERY captured scene!
$evalScript = Join-Path $repoRoot "scripts\eval-rtxpt-regression.ps1"
if (Test-Path $evalScript -PathType Leaf) {
    & $evalScript -SceneDir $shotDir
}

Write-Host ""
Write-Host "Summary JSON: $summaryPath"

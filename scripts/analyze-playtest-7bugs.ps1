# Deterministic Fast C# Numerical Scorecard & Regression Gate Evaluator for Playtest Bugs BUG-10..BUG-16.
# Usage:
#   powershell -ExecutionPolicy Bypass -File .\Darner-rtxpt-v2\scripts\analyze-playtest-7bugs.ps1 -Tag "before5"
param(
    [string]$Tag = "before5",
    [string]$SpecMvTag = "before"
)
$ErrorActionPreference = "Stop"

Add-Type -AssemblyName System.Drawing
Add-Type -ReferencedAssemblies @("System.Drawing.dll") -TypeDefinition @"
using System;
using System.Collections.Generic;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;

public static class Playtest7Eval {
    static double SrgbToLin(byte v) {
        double c = v / 255.0;
        return (c <= 0.04045) ? (c / 12.92) : Math.Pow((c + 0.055) / 1.055, 2.4);
    }
    static byte[] LoadRgb(string path, out int w, out int h, out int stride) {
        using (var bmp = new Bitmap(path)) {
            w = bmp.Width; h = bmp.Height;
            var bd = bmp.LockBits(new Rectangle(0, 0, w, h), ImageLockMode.ReadOnly, PixelFormat.Format24bppRgb);
            stride = bd.Stride;
            byte[] buf = new byte[stride * h];
            Marshal.Copy(bd.Scan0, buf, 0, buf.Length);
            bmp.UnlockBits(bd);
            return buf;
        }
    }
    public static double[] RoiStats(string path, double x0, double y0, double x1, double y1, int step) {
        int w, h, st; byte[] d = LoadRgb(path, out w, out h, out st);
        int ix0 = (int)(w * x0), ix1 = (int)(w * x1), iy0 = (int)(h * y0), iy1 = (int)(h * y1);
        double sumL = 0, sumLin = 0, maxL = 0; int gt200 = 0, n = 0;
        for (int y = iy0; y < iy1; y += step) {
            int row = y * st;
            for (int x = ix0; x < ix1; x += step) {
                int o = row + x * 3;
                byte b = d[o], g = d[o + 1], r = d[o + 2];
                double l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                double lin = 0.2126 * SrgbToLin(r) + 0.7152 * SrgbToLin(g) + 0.0722 * SrgbToLin(b);
                sumL += l; sumLin += lin;
                if (l > maxL) maxL = l;
                if (l > 200.0) gt200++;
                n++;
            }
        }
        if (n == 0) n = 1;
        return new double[] { sumL / n, sumLin / n, maxL, 100.0 * gt200 / n, n };
    }
    public static double[] RoiDiff(string pathA, string pathB, double x0, double y0, double x1, double y1, int step) {
        int wa, ha, sta, wb, hb, stb;
        byte[] da = LoadRgb(pathA, out wa, out ha, out sta);
        byte[] db = LoadRgb(pathB, out wb, out hb, out stb);
        int w = Math.Min(wa, wb), h = Math.Min(ha, hb);
        int ix0 = (int)(w * x0), ix1 = (int)(w * x1), iy0 = (int)(h * y0), iy1 = (int)(h * y1);
        double sumAbs = 0, sumSigned = 0, maxPos = -999; int n = 0;
        for (int y = iy0; y < iy1; y += step) {
            int ra = y * sta, rb = y * stb;
            for (int x = ix0; x < ix1; x += step) {
                int oa = ra + x * 3, ob = rb + x * 3;
                double la = 0.2126 * da[oa + 2] + 0.7152 * da[oa + 1] + 0.0722 * da[oa];
                double lb = 0.2126 * db[ob + 2] + 0.7152 * db[ob + 1] + 0.0722 * db[ob];
                double diff = la - lb;
                sumAbs += Math.Abs(diff); sumSigned += diff;
                if (diff > maxPos) maxPos = diff;
                n++;
            }
        }
        if (n == 0) n = 1;
        return new double[] { sumAbs / n, sumSigned / n, maxPos };
    }
    // Detects isolated bright firefly blobs in dark/DOF-blurred regions (8px radius at 4K = 2px internal DLSS-Performance!)
    public static double[] DarkSpeckles(string path, double x0, double y0, double x1, double y1) {
        int w, h, st; byte[] d = LoadRgb(path, out w, out h, out st);
        int rad = Math.Max(4, w / 480); // 4px at 1080p, 8px at 4K
        int ix0 = Math.Max(rad + 2, (int)(w * x0)), ix1 = Math.Min(w - rad - 3, (int)(w * x1));
        int iy0 = Math.Max(rad + 2, (int)(h * y0)), iy1 = Math.Min(h - rad - 3, (int)(h * y1));
        int speckles = 0, darkPx = 0, n = 0;
        double vGrad = 0, hGrad = 0;
        for (int y = iy0; y < iy1; y += 3) {
            int r0 = y * st, ru = (y - rad) * st, rd = (y + rad) * st;
            for (int x = ix0; x < ix1; x += 3) {
                int c = r0 + x * 3;
                double lc = 0.2126 * d[c + 2] + 0.7152 * d[c + 1] + 0.0722 * d[c];
                int ou = ru + x * 3, od = rd + x * 3, ol = r0 + (x - rad) * 3, orr = r0 + (x + rad) * 3;
                double lu = 0.2126 * d[ou + 2] + 0.7152 * d[ou + 1] + 0.0722 * d[ou];
                double ld = 0.2126 * d[od + 2] + 0.7152 * d[od + 1] + 0.0722 * d[od];
                double ll = 0.2126 * d[ol + 2] + 0.7152 * d[ol + 1] + 0.0722 * d[ol];
                double lr = 0.2126 * d[orr + 2] + 0.7152 * d[orr + 1] + 0.0722 * d[orr];
                double mx = Math.Max(Math.Max(lu, ld), Math.Max(ll, lr));
                double avgN = 0.25 * (lu + ld + ll + lr);
                if (avgN < 45.0) {
                    darkPx++;
                    if (lc > mx + 12.0 && lc > 1.7 * Math.Max(4.0, avgN)) speckles++;
                }
                vGrad += Math.Abs(lc - lu);
                hGrad += Math.Abs(lc - ll);
                n++;
            }
        }
        double rate = (darkPx > 0) ? (10000.0 * speckles / darkPx) : 0.0;
        return new double[] { speckles, darkPx, rate, (n > 0 ? vGrad / n : 0), (n > 0 ? hGrad / n : 0) };
    }
    // Detects glowing neon yellow-green leaves vs adjacent shaded concrete.
    public static double[] YellowLeafGlow(string path, double x0, double y0, double x1, double y1, int step) {
        int w, h, st; byte[] d = LoadRgb(path, out w, out h, out st);
        int ix0 = (int)(w * x0), ix1 = (int)(w * x1), iy0 = (int)(h * y0), iy1 = (int)(h * y1);
        var leafLins = new List<double>();
        double concSum = 0; int concN = 0;
        for (int y = iy0; y < iy1; y += step) {
            int row = y * st;
            for (int x = ix0; x < ix1; x += step) {
                int o = row + x * 3;
                byte b = d[o], g = d[o + 1], r = d[o + 2];
                double lin = 0.2126 * SrgbToLin(r) + 0.7152 * SrgbToLin(g) + 0.0722 * SrgbToLin(b);
                double rg = 0.5 * (r + g);
                // Glowing neon yellow-green leaves in shade: bright R & G (>130) with strong yellow chroma over B (>50)
                if (r > 130 && g > 125 && (rg - b) > 50 && Math.Abs(r - g) < 40) {
                    leafLins.Add(lin);
                } else if (Math.Abs(r - g) < 16 && Math.Abs(g - b) < 22 && g > 20 && g < 130) {
                    concSum += lin; concN++;
                }
            }
        }
        double concMean = (concN > 0) ? (concSum / concN) : 0.04;
        if (leafLins.Count == 0) return new double[] { 0, 0, concMean, 0 };
        leafLins.Sort();
        double p95 = leafLins[(int)(0.95 * (leafLins.Count - 1))];
        return new double[] { leafLins.Count, p95, concMean, p95 / Math.Max(1e-4, concMean) };
    }
}
"@

$wsRoot   = "C:\Users\paale\Downloads\GTA.6.Recomp-InsaneRamZes"
$repoRoot = Join-Path $wsRoot "Darner-rtxpt-v2"
$gameRoot = Join-Path $wsRoot "Game"
$workRoot = Join-Path $gameRoot (".tmp\rtxpt-playtest7-" + $Tag)

function Analyze-WalkoutStability([string]$JsonlPath) {
    if (-not (Test-Path $JsonlPath)) { return $null }
    $rows = @()
    foreach ($line in (Get-Content $JsonlPath)) {
        if ($line.Trim().StartsWith('{')) {
            try {
                $obj = $line | ConvertFrom-Json
                if ($obj.active3d -eq $true) { $rows += $obj }
            } catch {}
        }
    }
    if ($rows.Count -lt 50) { return $null }
    # Restrict valley detection to the walkout window (from first frame crossing luma > 55 to +140 frames, avoiding post-walkout spin/profile switches!)
    $wStart = -1
    for ($i = 200; $i -lt $rows.Count; $i++) { if ([double]$rows[$i].luma -gt 55.0) { $wStart = [Math]::Max(12, $i - 10); break } }
    if ($wStart -lt 0) { return @{ Frames = $rows.Count; Max1FrDrop = 0.0; DropFrame = -1; MaxValley = 0.0; ValleyFrame = -1; ValleyDur = 0; MaxFlk = 0.0 } }
    $wEnd = [Math]::Min($rows.Count - 20, $wStart + 110)
    $lumas = @($rows | ForEach-Object { [double]$_.luma })
    $maxDrop = 0.0; $dropFrame = -1; $maxValley = 0.0; $valleyFrame = -1; $valleyDur = 0; $maxFlk = 0.0
    for ($i = $wStart; $i -le $wEnd; $i++) {
        $d = $lumas[$i - 1] - $lumas[$i]
        if ($d -gt $maxDrop) { $maxDrop = $d; $dropFrame = [int]$rows[$i].frame }
        if ([double]$rows[$i].flicker -gt $maxFlk) { $maxFlk = [double]$rows[$i].flicker }
        $preMax = 0.0
        for ($k = $i - 8; $k -lt $i; $k++) { if ($lumas[$k] -gt $preMax) { $preMax = $lumas[$k] } }
        $postMax = 0.0; $postIdx = $i + 1
        for ($k = $i + 1; $k -le ($i + 18); $k++) {
            if ($lumas[$k] -gt $postMax) { $postMax = $lumas[$k]; $postIdx = $k }
        }
        $shoulder = [Math]::Min($preMax, $postMax)
        $dip = $shoulder - $lumas[$i]
        if ($dip -gt $maxValley) {
            $maxValley = $dip; $valleyFrame = [int]$rows[$i].frame; $valleyDur = $postIdx - $i
        }
    }
    return @{
        Frames = $rows.Count; Max1FrDrop = $maxDrop; DropFrame = $dropFrame
        MaxValley = $maxValley; ValleyFrame = $valleyFrame; ValleyDur = $valleyDur; MaxFlk = $maxFlk
    }
}

Write-Host "================================================================================"
Write-Host ("  RTXPT v2 Playtest 7-Bug Numerical Scorecard  (Tag={0}, SpecMvTag={1})" -f $Tag, $SpecMvTag)
Write-Host "================================================================================"

# --- BUG-10: Over-broad indoor OMM baking (non-foliage BLASes) & blue motel door sky-hole ---
$stabNPath = Join-Path $workRoot "bug14_sun_flash\stab_neeat\stability.jsonl"
$maxBaked = 0
if (Test-Path $stabNPath) {
    foreach ($line in (Get-Content $stabNPath)) {
        if ($line -match '"omm":(\d+)') {
            $v = [int]$matches[1]; if ($v -gt $maxBaked) { $maxBaked = $v }
        }
    }
}
if ($maxBaked -eq 0) {
    $b10Log = Join-Path $workRoot "bug14_neeat\run.err.log"
    if (Test-Path $b10Log) {
        $clean = (Get-Content -Raw $b10Log) -replace '\x1b\[[0-9;]*m', ''
        foreach ($m in [regex]::Matches($clean, 'baked_blases=(\d+)')) {
            $v = [int]$m.Groups[1].Value; if ($v -gt $maxBaked) { $maxBaked = $v }
        }
    }
}
$st10 = if ($maxBaked -le 80) { "PASS" } else { "FAIL (RED - over-broad non-foliage OMM baking)" }
$b10DoorN = Join-Path $workRoot "bug10_door\door_neeat_early.png"
$b10DoorS = Join-Path $workRoot "bug10_door\door_stock.png"
if ((Test-Path $b10DoorN) -and (Test-Path $b10DoorS)) {
    # Exact upper-left closed blue door panel ROI (excluding Lucia's silhouette on the right!)
    $d10N = [Playtest7Eval]::RoiStats($b10DoorN, 0.285, 0.27, 0.355, 0.50, 2)
    $d10S = [Playtest7Eval]::RoiStats($b10DoorS, 0.285, 0.27, 0.355, 0.50, 2)
    $df10 = [Playtest7Eval]::RoiDiff($b10DoorN, $b10DoorS, 0.285, 0.27, 0.355, 0.50, 2)
    $doorOk = ($df10[0] -le 14.0 -and ($d10N[0] - $d10S[0]) -le 15.0)
    if (-not $doorOk) { $st10 = "FAIL (RED - sky/sun leak on closed blue door!)" }
    Write-Host ("[BUG-10 Door/OMM]  baked_blases={0} (<=80) | DoorPanel N={1:F1} vs S={2:F1} MAE={3:F2} maxOver=+{4:F1} => {5}" -f $maxBaked, $d10N[0], $d10S[0], $df10[0], $df10[2], $st10)
} else {
    Write-Host ("[BUG-10 Door/OMM]  ch2-sarc0001 max baked_blases={0} (threshold <= 80 foliage-only) => {1}" -f $maxBaked, $st10)
}

# --- BUG-11: Close-up Lucia face/hair DOF smear + white speckles ---
$b11N = Join-Path $workRoot "bug11_15_motel\bug11_hair_neeat.png"
$b11S = Join-Path $workRoot "bug11_15_motel\bug11_hair_stock.png"
if ((Test-Path $b11N) -and (Test-Path $b11S)) {
    # Measure Lucia's actual hair/face ROI (0.20..0.46, 0.10..0.60) + DOF-blurred room bg (0.65..0.99, 0.30..0.70, avoiding ceiling floating dust particles!)
    $spHairN = [Playtest7Eval]::DarkSpeckles($b11N, 0.20, 0.10, 0.46, 0.60)
    $spHairS = [Playtest7Eval]::DarkSpeckles($b11S, 0.20, 0.10, 0.46, 0.60)
    $spN = [Playtest7Eval]::DarkSpeckles($b11N, 0.65, 0.30, 0.99, 0.70)
    $spS = [Playtest7Eval]::DarkSpeckles($b11S, 0.65, 0.30, 0.99, 0.70)
    $st11 = if ($spHairN[2] -le ([Math]::Max(1.5, $spHairS[2] * 1.5)) -and $spN[2] -le ([Math]::Max(2.0, $spS[2] * 1.5))) { "PASS" } else { "FAIL (RED)" }
    Write-Host ("[BUG-11 Hair/DOF]  Hair speckles={0:F0} ({1:F2}/10k vs Stock {2:F0}/{3:F2}) | DOF-bg={4:F0} ({5:F2}/10k vs Stock {6:F0}/{7:F2}) => {8}" -f $spHairN[0], $spHairN[2], $spHairS[0], $spHairS[2], $spN[0], $spN[2], $spS[0], $spS[2], $st11)
}
# Also score extreme close-up Lucia face/hair DOF (before/bath_scout_neeat_330deg.png if present)
$b11Face = Join-Path $gameRoot ".tmp\rtxpt-playtest7-before\bug11_15_motel\bath_scout_neeat_330deg.png"
if (Test-Path $b11Face) {
    $spF = [Playtest7Eval]::DarkSpeckles($b11Face, 0.05, 0.05, 0.55, 0.95)
    Write-Host ("  [BUG-11 FaceCloseUp] bath_scout_330deg speckles={0:F0} (rate={1:F2}/10k, vG={2:F2}, hG={3:F2})" -f $spF[0], $spF[2], $spF[3], $spF[4])
}

# --- BUG-15: Motel bathroom sharp rectangular light cutoff ---
$b15N = Join-Path $workRoot "bug11_15_motel\bug15_bath_neeat.png"
$b15S = Join-Path $workRoot "bug11_15_motel\bug15_bath_stock.png"
if ((Test-Path $b15N) -and (Test-Path $b15S)) {
    $df15 = [Playtest7Eval]::RoiDiff($b15N, $b15S, 0.45, 0.05, 0.82, 0.70, 2)
    $dfTile = [Playtest7Eval]::RoiDiff($b15N, $b15S, 0.64, 0.15, 0.79, 0.65, 2)
    $tileN = [Playtest7Eval]::RoiStats($b15N, 0.64, 0.15, 0.79, 0.65, 2)
    $tileS = [Playtest7Eval]::RoiStats($b15S, 0.64, 0.15, 0.79, 0.65, 2)
    $st15 = if ($dfTile[0] -le 12.0 -and $df15[0] -le 16.0) { "PASS" } else { "FAIL (RED)" }
    Write-Host ("[BUG-15 Bathroom]  ShowerTile MAE={0:F2} (WholeBath={1:F2}), TileMean N={2:F1} vs S={3:F1} => {4}" -f $dfTile[0], $df15[0], $tileN[0], $tileS[0], $st15)
}

# --- BUG-12 & BUG-13: Shaded Room 06 Porch (glowing yellow curb leaves + flat washed-out porch GI/AO) ---
$b12N = Join-Path $workRoot "bug14_neeat\shaded_porch_neeat.png"
$b12S = Join-Path $workRoot "bug14_neeat\shaded_porch_stock.png"
$b12R = Join-Path $workRoot "bug14_neeat\shaded_porch_ref.png"
if ((Test-Path $b12N) -and (Test-Path $b12S)) {
    # Curb + Room 06 wall-base ROI (exclude Lucia's yellow tank top at x=0.34..0.44 and right chair edge x>0.96!)
    $lfN1 = [Playtest7Eval]::YellowLeafGlow($b12N, 0.46, 0.50, 0.95, 0.90, 2)
    $lfS1 = [Playtest7Eval]::YellowLeafGlow($b12S, 0.46, 0.50, 0.95, 0.90, 2)
    $st12 = if ($lfN1[3] -le ([Math]::Max(2.2, $lfS1[3] * 1.4)) -and $lfN1[0] -le ([Math]::Max(200, $lfS1[0] * 2.5))) { "PASS" } else { "FAIL (RED)" }
    Write-Host ("[BUG-12 Leaves]    Room06 Curb NEE-AT yellowPx={0:F0} p95Lin/conc={1:F2}x (p95Lin={2:F3}) | Stock yellowPx={3:F0} p95Lin/conc={4:F2}x (p95Lin={5:F3}) => {6}" -f $lfN1[0], $lfN1[3], $lfN1[1], $lfS1[0], $lfS1[3], $lfS1[1], $st12)

    # Shaded Room 06 & Room 07 recessed porch stucco wall / ceiling / doorway ROI (x=0.48..0.96, y=0.05..0.68)
    $pR06N = [Playtest7Eval]::RoiStats($b12N, 0.48, 0.05, 0.96, 0.68, 2)
    $pR06S = [Playtest7Eval]::RoiStats($b12S, 0.48, 0.05, 0.96, 0.68, 2)
    $pR06D = [Playtest7Eval]::RoiDiff($b12N, $b12S, 0.48, 0.05, 0.96, 0.68, 2)
    $linR06 = $pR06N[1] / [Math]::Max(1e-4, $pR06S[1])
    if (Test-Path $b12R) {
        $pR06R = [Playtest7Eval]::RoiStats($b12R, 0.48, 0.05, 0.96, 0.68, 2)
        $pR06NR = [Playtest7Eval]::RoiDiff($b12N, $b12R, 0.48, 0.05, 0.96, 0.68, 2)
        $linNR = $pR06N[1] / [Math]::Max(1e-4, $pR06R[1])
        $st13a = if ($pR06NR[0] -le 6.5 -and $linNR -ge 0.85 -and $linNR -le 1.15 -and $pR06D[0] -le 13.5) { "PASS" } else { "FAIL (RED)" }
        Write-Host ("[BUG-13 Room06]    Shaded Porch vsRef MAE={0:F2} (lin={1:F2}x, N={2:F1} vs R={3:F1}) | vsStock MAE={4:F2} (lin={5:F2}x, S={6:F1}) => {7}" -f $pR06NR[0], $linNR, $pR06N[0], $pR06R[0], $pR06D[0], $linR06, $pR06S[0], $st13a)
    } else {
        $st13a = if ($linR06 -le 1.45 -and $pR06D[0] -le 12.0) { "PASS" } else { "FAIL (RED)" }
        Write-Host ("[BUG-13 Room06]    Shaded Porch linRatio={0:F2}x (N={1:F1} vs S={2:F1} luma), MAE={3:F2}, signed=+{4:F1} => {5}" -f $linR06, $pR06N[0], $pR06S[0], $pR06D[0], $pR06D[1], $st13a)
    }
}

# Also check ch2-sarc0006 porch GI/AO (static porch wall/door/chair/concrete ROI x=0.05..0.53 excluding Lucia's idle animation!)
$p6Dir = Join-Path $workRoot "bug12_13_porch"
if ((Test-Path (Join-Path $p6Dir "porch_curb_neeat.png")) -and (Test-Path (Join-Path $p6Dir "porch_curb_stock.png"))) {
    $p6N = Join-Path $p6Dir "porch_curb_neeat.png"
    $p6S = Join-Path $p6Dir "porch_curb_stock.png"
    $p6R = Join-Path $p6Dir "porch_curb_ref.png"
    $mN = [Playtest7Eval]::RoiStats($p6N, 0.05, 0.05, 0.53, 0.85, 2)
    $mS = [Playtest7Eval]::RoiStats($p6S, 0.05, 0.05, 0.53, 0.85, 2)
    $dfP = [Playtest7Eval]::RoiDiff($p6N, $p6S, 0.05, 0.05, 0.53, 0.85, 2)
    $linRatio = $mN[1] / [Math]::Max(1e-4, $mS[1])
    if (Test-Path $p6R) {
        $mR = [Playtest7Eval]::RoiStats($p6R, 0.05, 0.05, 0.53, 0.85, 2)
        $dfNR = [Playtest7Eval]::RoiDiff($p6N, $p6R, 0.05, 0.05, 0.53, 0.85, 2)
        $linNR6 = $mN[1] / [Math]::Max(1e-4, $mR[1])
        $st13b = if ($dfNR[0] -le 12.0 -and $linRatio -ge 0.80 -and $linRatio -le 1.25) { "PASS" } else { "FAIL (RED)" }
        Write-Host ("[BUG-13 sarc0006]  Porch GI vsRef MAE={0:F2} (lin={1:F2}x, N={2:F1} vs R={3:F1}) | vsStock lin={4:F2}x (S={5:F1}, MAE={6:F2}) => {7}" -f $dfNR[0], $linNR6, $mN[0], $mR[0], $linRatio, $mS[0], $dfP[0], $st13b)
    } else {
        $st13b = if ($linRatio -le 1.45 -and $dfP[0] -le 14.0) { "PASS" } else { "FAIL (RED)" }
        Write-Host ("[BUG-13 sarc0006]  Porch GI linRatio={0:F2}x (N={1:F1} vs S={2:F1} luma), MAE={3:F2}, signed=+{4:F1} => {5}" -f $linRatio, $mN[0], $mS[0], $dfP[0], $dfP[1], $st13b)
    }
}

# --- BUG-14: Walk inside -> outside doorway sun-off flash ---
$st14N = Analyze-WalkoutStability (Join-Path $workRoot "bug14_sun_flash\stab_neeat\stability.jsonl")
$st14S = Analyze-WalkoutStability (Join-Path $workRoot "bug14_sun_flash\stab_stock\stability.jsonl")
if ($null -ne $st14N -and $null -ne $st14S) {
    $ok14 = ($st14N.MaxValley -le ([Math]::Max(8.0, $st14S.MaxValley * 1.5)))
    $res14 = if ($ok14) { "PASS" } else { "FAIL (RED)" }
    Write-Host ("[BUG-14 SunFlash]  NEE-AT maxValley=-{0:F2} luma (frame={1}, dur={2}f, 1frDrop=-{3:F2}) | Stock maxValley=-{4:F2} (frame={5}, dur={6}f) => {7}" -f $st14N.MaxValley, $st14N.ValleyFrame, $st14N.ValleyDur, $st14N.Max1FrDrop, $st14S.MaxValley, $st14S.ValleyFrame, $st14S.ValleyDur, $res14)
} else {
    Write-Host "[BUG-14 SunFlash]  (no stability.jsonl in this tag — check walkout_neeat_w*.png luma series)"
    $wn = Get-ChildItem (Join-Path $workRoot "bug14_neeat") -Filter "walkout_neeat_w*.png" -ErrorAction SilentlyContinue | Sort-Object Name
    $ws = Get-ChildItem (Join-Path $workRoot "bug14_stock") -Filter "walkout_stock_w*.png" -ErrorAction SilentlyContinue | Sort-Object Name
    if ($wn.Count -gt 0 -and $ws.Count -gt 0) {
        $nL = @($wn | ForEach-Object { [Playtest7Eval]::RoiStats($_.FullName, 0.1, 0.1, 0.9, 0.9, 8)[0] })
        $sL = @($ws | ForEach-Object { [Playtest7Eval]::RoiStats($_.FullName, 0.1, 0.1, 0.9, 0.9, 8)[0] })
        Write-Host ("  walkout NEE-AT luma[w18..w26]: " + (($nL[17..($nL.Count-1)] | ForEach-Object { "{0:F1}" -f $_ }) -join ", "))
        Write-Host ("  walkout Stock  luma[w18..w26]: " + (($sL[17..($sL.Count-1)] | ForEach-Object { "{0:F1}" -f $_ }) -join ", "))
    }
}

# --- BUG-16: SpecularMvec sync error on ch2-sarc0000 & car-palms ---
$specScript = Join-Path $repoRoot "scripts\analyze-specmv-dump.ps1"
foreach ($sc in @("sarc0000", "carpalms")) {
    $dDir = Join-Path $gameRoot (".tmp\rtxpt-specmv-bug16-" + $sc + "-" + $SpecMvTag)
    if (Test-Path (Join-Path $dDir "dump_neeat_motion")) {
        Write-Host ("[BUG-16 SpecMV {0}]" -f $sc)
        & $specScript -WorkDir $dDir
    }
}

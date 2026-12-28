# Persistent Automated Numerical Regression Gate Engine (`eval-rtxpt-regression.ps1`).
# Automatically evaluates every known visual, lighting, material, reflection, temporal, and
# performance invariant for a captured scene directory (containing `summary.json` + 4K PNGs),
# writes `checks[]` directly back into `summary.json` for upload to https://rtxpt.deployyy.app,
# and prints a strict PASS/FAIL regression scorecard.
param(
    [Parameter(Mandatory = $true)]
    [string]$SceneDir,
    [switch]$FailOnRegression
)

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing

$SceneDir = (Resolve-Path $SceneDir).Path
$summaryPath = Join-Path $SceneDir "summary.json"
if (-not (Test-Path $summaryPath -PathType Leaf)) {
    throw "summary.json not found in $SceneDir"
}

$summary = Get-Content -Raw -Path $summaryPath | ConvertFrom-Json
$scene = [string]$summary.scene

function Find-Stage($prof) {
    return $summary.stages | Where-Object { $_.profile -eq $prof } | Select-Object -First 1
}

function Load-StageBitmap($st) {
    if ($null -eq $st -or -not $st.last_shot) { return $null }
    $p = Join-Path $SceneDir (Split-Path -Leaf $st.last_shot)
    if (-not (Test-Path $p -PathType Leaf)) { return $null }
    return [System.Drawing.Bitmap]::new($p)
}

function Get-BoxMetrics($bmp, [double]$nx, [double]$ny, [double]$nw, [double]$nh) {
    $x0 = [Math]::Max([int]0, [Math]::Min([int]($bmp.Width - 1), [int][Math]::Floor($nx * $bmp.Width)))
    $y0 = [Math]::Max([int]0, [Math]::Min([int]($bmp.Height - 1), [int][Math]::Floor($ny * $bmp.Height)))
    $x1 = [Math]::Max([int]($x0 + 1), [Math]::Min([int]$bmp.Width, [int][Math]::Ceiling(($nx + $nw) * $bmp.Width)))
    $y1 = [Math]::Max([int]($y0 + 1), [Math]::Min([int]$bmp.Height, [int][Math]::Ceiling(($ny + $nh) * $bmp.Height)))
    $area = ($x1 - $x0) * ($y1 - $y0)
    $step = if ($area -gt 80000) { 3 } elseif ($area -gt 20000) { 2 } else { 1 }
    $sr = 0.0; $sg = 0.0; $sb = 0.0; $sl = 0.0; $sat = 0; $dark25 = 0; $maxR = 0; $minL = 255.0; $maxL = 0.0; $cnt = 0
    $vGradSum = 0.0; $vGradCnt = 0; $hGradSum = 0.0; $hGradCnt = 0
    for ($y = $y0; $y -lt $y1; $y += $step) {
        for ($x = $x0; $x -lt $x1; $x += $step) {
            $c = $bmp.GetPixel($x, $y)
            $l = 0.2126 * $c.R + 0.7152 * $c.G + 0.0722 * $c.B
            $sr += $c.R; $sg += $c.G; $sb += $c.B; $sl += $l
            if ($c.R -gt $maxR) { $maxR = $c.R }
            if ($l -lt $minL) { $minL = $l }
            if ($l -gt $maxL) { $maxL = $l }
            if ($c.R -ge 250 -or $c.G -ge 250 -or $c.B -ge 250) { $sat++ }
            if ($l -lt 25.0) { $dark25++ }
            if ($y + 2 -lt $y1) {
                $c2 = $bmp.GetPixel($x, $y + 2)
                $l2 = 0.2126 * $c2.R + 0.7152 * $c2.G + 0.0722 * $c2.B
                $vGradSum += [Math]::Abs($l2 - $l)
                $vGradCnt++
            }
            if ($x + 2 -lt $x1) {
                $c3 = $bmp.GetPixel($x + 2, $y)
                $l3 = 0.2126 * $c3.R + 0.7152 * $c3.G + 0.0722 * $c3.B
                $hGradSum += [Math]::Abs($l3 - $l)
                $hGradCnt++
            }
            $cnt++
        }
    }
    $n = [Math]::Max(1, $cnt)
    return [PSCustomObject]@{
        R = $sr / $n; G = $sg / $n; B = $sb / $n; Luma = $sl / $n
        MaxR = $maxR; Contrast = ($maxL - $minL)
        PctSat250 = 100.0 * $sat / $n
        PctDark25 = 100.0 * $dark25 / $n
        VGrad = $vGradSum / [Math]::Max(1, $vGradCnt)
        HGrad = $hGradSum / [Math]::Max(1, $hGradCnt)
    }
}

function Get-BoxMae($a, $b, [double]$nx, [double]$ny, [double]$nw, [double]$nh) {
    if ($null -eq $a -or $null -eq $b) { return $null }
    $x0 = [Math]::Max([int]0, [Math]::Min([int]($a.Width - 1), [int][Math]::Floor($nx * $a.Width)))
    $y0 = [Math]::Max([int]0, [Math]::Min([int]($a.Height - 1), [int][Math]::Floor($ny * $a.Height)))
    $x1 = [Math]::Max([int]($x0 + 1), [Math]::Min([int]$a.Width, [int][Math]::Ceiling(($nx + $nw) * $a.Width)))
    $y1 = [Math]::Max([int]($y0 + 1), [Math]::Min([int]$a.Height, [int][Math]::Ceiling(($ny + $nh) * $a.Height)))
    $area = ($x1 - $x0) * ($y1 - $y0)
    $step = if ($area -gt 80000) { 3 } elseif ($area -gt 20000) { 2 } else { 1 }
    $sum = 0.0; $cnt = 0
    for ($y = $y0; $y -lt $y1; $y += $step) {
        for ($x = $x0; $x -lt $x1; $x += $step) {
            $ca = $a.GetPixel($x, $y); $cb = $b.GetPixel($x, $y)
            $sum += ([Math]::Abs($ca.R - $cb.R) + [Math]::Abs($ca.G - $cb.G) + [Math]::Abs($ca.B - $cb.B)) / 3.0
            $cnt++
        }
    }
    return [Math]::Round($sum / [Math]::Max(1, $cnt), 2)
}

function Get-BoxDarkDropPct($a, $b, [double]$nx, [double]$ny, [double]$nw, [double]$nh) {
    if ($null -eq $a -or $null -eq $b) { return $null }
    $x0 = [Math]::Max([int]0, [Math]::Min([int]($a.Width - 1), [int][Math]::Floor($nx * $a.Width)))
    $y0 = [Math]::Max([int]0, [Math]::Min([int]($a.Height - 1), [int][Math]::Floor($ny * $a.Height)))
    $x1 = [Math]::Max([int]($x0 + 1), [Math]::Min([int]$a.Width, [int][Math]::Ceiling(($nx + $nw) * $a.Width)))
    $y1 = [Math]::Max([int]($y0 + 1), [Math]::Min([int]$a.Height, [int][Math]::Ceiling(($ny + $nh) * $a.Height)))
    $area = ($x1 - $x0) * ($y1 - $y0)
    $step = if ($area -gt 80000) { 3 } elseif ($area -gt 20000) { 2 } else { 1 }
    $drop = 0; $cnt = 0
    for ($y = $y0; $y -lt $y1; $y += $step) {
        for ($x = $x0; $x -lt $x1; $x += $step) {
            $ca = $a.GetPixel($x, $y); $cb = $b.GetPixel($x, $y)
            $la = 0.2126 * $ca.R + 0.7152 * $ca.G + 0.0722 * $ca.B
            $lb = 0.2126 * $cb.R + 0.7152 * $cb.G + 0.0722 * $cb.B
            if ($lb -gt 80.0 -and ($lb - $la) -gt 45.0) { $drop++ }
            $cnt++
        }
    }
    return [Math]::Round(100.0 * $drop / [Math]::Max(1, $cnt), 2)
}

function Get-GridMaxHotspot($a, $b) {
    if ($null -eq $a -or $null -eq $b) { return $null }
    $gx = 16; $gy = 9
    $cw = [int]($a.Width / $gx); $ch = [int]($a.Height / $gy)
    $worstDelta = -999.0; $worstCell = ""; $wA = 0.0; $wB = 0.0
    for ($cy = 0; $cy -lt $gy; $cy++) {
        for ($cx = 0; $cx -lt $gx; $cx++) {
            # Skip top-left HUD bar area (cx<=2, cy==0) and bottom-right prompt area (cx>=13, cy==8)
            if (($cx -le 2 -and $cy -eq 0) -or ($cx -ge 13 -and $cy -eq 8)) { continue }
            $sa = 0.0; $sb = 0.0; $n = 0
            for ($y = $cy * $ch; $y -lt ($cy + 1) * $ch; $y += 12) {
                for ($x = $cx * $cw; $x -lt ($cx + 1) * $cw; $x += 12) {
                    $ca = $a.GetPixel($x, $y); $cb = $b.GetPixel($x, $y)
                    $sa += 0.2126 * $ca.R + 0.7152 * $ca.G + 0.0722 * $ca.B
                    $sb += 0.2126 * $cb.R + 0.7152 * $cb.G + 0.0722 * $cb.B
                    $n++
                }
            }
            $ma = $sa / [Math]::Max(1, $n); $mb = $sb / [Math]::Max(1, $n)
            if (($ma - $mb) -gt $worstDelta) {
                $worstDelta = $ma - $mb; $worstCell = "$cx,$cy"; $wA = $ma; $wB = $mb
            }
        }
    }
    return [PSCustomObject]@{ Cell = $worstCell; Delta = [Math]::Round($worstDelta, 2); TestLuma = [Math]::Round($wA, 1); StockLuma = [Math]::Round($wB, 1) }
}

$checks = New-Object System.Collections.Generic.List[object]
function Add-Check {
    param(
        [string]$Id, [string]$Name, [string]$Category, [bool]$Pass,
        $Actual, [string]$Expected, [string]$Unit = "",
        $StockVal = $null, $RefVal = $null, $NeeatVal = $null, [string]$Detail = ""
    )
    $checks.Add([PSCustomObject]@{
        id        = $Id
        name      = $Name
        category  = $Category
        pass      = $Pass
        actual    = if ($null -ne $Actual) { [Math]::Round([double]$Actual, 3) } else { $null }
        expected  = $Expected
        unit      = $Unit
        stock_val = if ($null -ne $StockVal) { [Math]::Round([double]$StockVal, 2) } else { $null }
        ref_val   = if ($null -ne $RefVal) { [Math]::Round([double]$RefVal, 2) } else { $null }
        neeat_val = if ($null -ne $NeeatVal) { [Math]::Round([double]$NeeatVal, 2) } else { $null }
        detail    = $Detail
    })
}

$stStock = Find-Stage "stock"
$stNeeat = Find-Stage "neeat"
$stUltra = Find-Stage "ultra-performance"
$stRef   = Find-Stage "reference"

$bmpStock = Load-StageBitmap $stStock
$bmpNeeat = Load-StageBitmap $stNeeat
$bmpRef   = Load-StageBitmap $stRef

try {
    # === 1. GLOBAL PERSISTENT CHECKS (EVERY SCENE) ===
    if ($stNeeat -and $stRef -and $null -ne $stNeeat.mean_luma -and $null -ne $stRef.mean_luma) {
        $dExp = [Math]::Abs([double]$stNeeat.mean_luma - [double]$stRef.mean_luma)
        Add-Check -Id "global_ref_exposure_parity" -Name "Reference vs NEE-AT Exposure Parity" -Category "lighting" `
            -Pass ($dExp -le 10.0) -Actual $dExp -Expected "<= 10.0 luma" -Unit "luma" `
            -StockVal $stStock.mean_luma -RefVal $stRef.mean_luma -NeeatVal $stNeeat.mean_luma `
            -Detail "Catches Mode::Reference auto-exposure drift (+1.45x overexposure)"
    }
    if ($stNeeat -and $null -ne $stNeeat.mae_vs_ref) {
        $maeLim = if ($scene -eq "ch1-sarc0000") { 7.5 } elseif ($scene -eq "night-deck") { 6.0 } else { 14.0 }
        Add-Check -Id "global_neeat_mae_ref" -Name "NEE-AT vs Reference Convergence (MAE)" -Category "lighting" `
            -Pass ([double]$stNeeat.mae_vs_ref -le $maeLim) -Actual $stNeeat.mae_vs_ref -Expected "<= $maeLim" -Unit "MAE" `
            -NeeatVal $stNeeat.mae_vs_ref -RefVal 0.0
    }
    if ($stNeeat -and $stStock -and $null -ne $stNeeat.flicker_worst_abs_d -and $null -ne $stStock.flicker_worst_abs_d) {
        $limD = [Math]::Max([double]$stStock.flicker_worst_abs_d + 0.5, 2.2)
        Add-Check -Id "global_static_flicker" -Name "Static Temporal Flicker vs Stock" -Category "temporal" `
            -Pass ([double]$stNeeat.flicker_worst_abs_d -le $limD) -Actual $stNeeat.flicker_worst_abs_d `
            -Expected ("<= {0:F2}" -f $limD) -Unit "absD" `
            -StockVal $stStock.flicker_worst_abs_d -NeeatVal $stNeeat.flicker_worst_abs_d `
            -Detail ("pct>=15: NEE-AT={0}% vs Stock={1}%" -f $stNeeat.flicker_pct_ge15, $stStock.flicker_pct_ge15)
    }
    if ($bmpNeeat -and $bmpStock) {
        $hs = Get-GridMaxHotspot $bmpNeeat $bmpStock
        Add-Check -Id "global_hotspot_grid" -Name "16x9 Grid Teleported/Nuclear Light Detector" -Category "lighting" `
            -Pass ($hs.Delta -le 45.0) -Actual $hs.Delta -Expected "<= +45.0 vs Stock" -Unit "luma" `
            -StockVal $hs.StockLuma -NeeatVal $hs.TestLuma `
            -Detail "Worst cell ($($hs.Cell)): NEE-AT=$($hs.TestLuma) vs Stock=$($hs.StockLuma)"
    }
    if ($stUltra -and $stStock -and $stUltra.fps -and $stStock.fps -and [double]$stStock.fps -gt 1.0) {
        $ratio = [double]$stUltra.fps / [double]$stStock.fps
        Add-Check -Id "global_perf_ratio" -Name "UltraPerf FPS vs Fair Stock Ratio" -Category "perf" `
            -Pass ($ratio -ge 0.85) -Actual $ratio -Expected ">= 0.85x Stock" -Unit "x" `
            -StockVal $stStock.fps -NeeatVal $stUltra.fps
    }

    # === 2. SCENE-SPECIFIC PERSISTENT LANDMARK & REGRESSION GATES ===
    if ($scene -eq "ch2-sarc0001" -and $bmpStock -and $bmpNeeat) {
        # Wastebasket raster & bag liner (Pin #1: x=0.6222, y=0.5505, w=0.0157, h=0.0462)
        $mBinS = Get-BoxMetrics $bmpStock 0.618 0.548 0.024 0.050
        $mBinN = Get-BoxMetrics $bmpNeeat 0.618 0.548 0.024 0.050
        $mBinR = if ($bmpRef) { Get-BoxMetrics $bmpRef 0.618 0.548 0.024 0.050 } else { $null }
        $binMae = Get-BoxMae $bmpNeeat $bmpStock 0.618 0.548 0.024 0.050
        Add-Check -Id "sarc0001_wastebasket_liner" -Name "Wastebasket Liner & No-Raster Parity" -Category "material" `
            -Pass ($binMae -le 12.0) -Actual $binMae -Expected "<= 12.0 MAE vs Stock" -Unit "MAE" `
            -StockVal $mBinS.Luma -NeeatVal $mBinN.Luma -RefVal $(if ($mBinR) { $mBinR.Luma } else { $null })

        # Nightstand white cup blowout & ridges (spawn view cup around x=0.594, y=0.450, w=0.014, h=0.028)
        $mCupS = Get-BoxMetrics $bmpStock 0.592 0.448 0.018 0.032
        $mCupN = Get-BoxMetrics $bmpNeeat 0.592 0.448 0.018 0.032
        $mCupR = if ($bmpRef) { Get-BoxMetrics $bmpRef 0.592 0.448 0.018 0.032 } else { $null }
        Add-Check -Id "sarc0001_cup_no_blowout" -Name "Nightstand White Cup No-Blowout" -Category "lighting" `
            -Pass ($mCupN.PctSat250 -le 5.0 -and [Math]::Abs($mCupN.Luma - $mCupS.Luma) -le 22.0) `
            -Actual $mCupN.Luma -Expected ("Stock {0:F1} ± 22, sat<=5%" -f $mCupS.Luma) -Unit "luma" `
            -StockVal $mCupS.Luma -NeeatVal $mCupN.Luma -RefVal $(if ($mCupR) { $mCupR.Luma } else { $null }) `
            -Detail ("sat250={0:F1}%, vGrad NEE-AT={1:F2} vs Stock={2:F2}" -f $mCupN.PctSat250, $mCupN.VGrad, $mCupS.VGrad)

        # Nightstand glass tabletop reflection directly under cup/bottle (Pin #2/#3: x=0.572..0.605, y=0.479..0.502)
        $glMae = Get-BoxMae $bmpNeeat $bmpStock 0.572 0.479 0.034 0.023
        $mGlS = Get-BoxMetrics $bmpStock 0.572 0.479 0.034 0.023
        $mGlN = Get-BoxMetrics $bmpNeeat 0.572 0.479 0.034 0.023
        $mGlR = if ($bmpRef) { Get-BoxMetrics $bmpRef 0.572 0.479 0.034 0.023 } else { $null }
        Add-Check -Id "sarc0001_nightstand_glass" -Name "Nightstand Glass Tabletop Reflections" -Category "reflection" `
            -Pass ($glMae -le 14.0) -Actual $glMae -Expected "<= 14.0 MAE vs Stock" -Unit "MAE" `
            -StockVal $mGlS.Luma -NeeatVal $mGlN.Luma -RefVal $(if ($mGlR) { $mGlR.Luma } else { $null })

        # Green motel curtains (spawn view right side x=0.77..0.88, y=0.28..0.52)
        $mCurS = Get-BoxMetrics $bmpStock 0.775 0.280 0.105 0.230
        $mCurN = Get-BoxMetrics $bmpNeeat 0.775 0.280 0.105 0.230
        $mCurR = if ($bmpRef) { Get-BoxMetrics $bmpRef 0.775 0.280 0.105 0.230 } else { $null }
        $curRatio = $mCurN.G / [Math]::Max([double]1.0, [double]$mCurS.G)
        $refCurStr = if ($mCurR) { "{0:F1}" -f $mCurR.G } else { "-" }
        Add-Check -Id "sarc0001_curtain_green_glow" -Name "Motel Green Curtains Translucent Glow" -Category "material" `
            -Pass ($curRatio -ge 0.75 -and $curRatio -le 1.35) -Actual $curRatio -Expected "0.75x - 1.35x Stock Green" -Unit "x" `
            -StockVal $mCurS.G -NeeatVal $mCurN.G -RefVal $(if ($mCurR) { $mCurR.G } else { $null }) `
            -Detail ("Stock G={0:F1}, NEE-AT G={1:F1}, Ref G={2}" -f $mCurS.G, $mCurN.G, $refCurStr)
    }

    if ($scene -eq "ch2-sarc0006" -and $bmpStock -and $bmpNeeat) {
        # Storm drain grate 8 holes (Pin #1: x=0.1724, y=0.817, w=0.0812, h=0.0818)
        $mGrS = Get-BoxMetrics $bmpStock 0.1724 0.817 0.0812 0.0818
        $mGrN = Get-BoxMetrics $bmpNeeat 0.1724 0.817 0.0812 0.0818
        $mGrR = if ($bmpRef) { Get-BoxMetrics $bmpRef 0.1724 0.817 0.0812 0.0818 } else { $null }
        $grMae = Get-BoxMae $bmpNeeat $bmpStock 0.1724 0.817 0.0812 0.0818
        $grMaeRef = if ($bmpRef) { Get-BoxMae $bmpNeeat $bmpRef 0.1724 0.817 0.0812 0.0818 } else { $null }
        $gradRatio = $mGrN.VGrad / [Math]::Max(0.5, $mGrS.VGrad)
        $maeOk = if ($null -ne $grMaeRef) { $grMaeRef -le 10.0 } else { $grMae -le 26.0 }
        Add-Check -Id "sarc0006_drain_grate_holes" -Name "Storm Drain Grate POM Holes & Contrast" -Category "material" `
            -Pass ($maeOk -and $gradRatio -ge 0.65) -Actual $gradRatio -Expected ">= 0.65x Stock vGrad, MAE vs Ref <= 10" -Unit "x" `
            -StockVal $mGrS.VGrad -NeeatVal $mGrN.VGrad -RefVal $(if ($mGrR) { $mGrR.VGrad } else { $null }) `
            -Detail ("Grate MAE vs Ref={0}, vs Stock={1:F2}" -f $(if ($null -ne $grMaeRef) { "{0:F2}" -f $grMaeRef } else { "-" }), $grMae)
    }

    if ($scene -eq "night-deck" -and $bmpStock -and $bmpNeeat) {
        # Golden blimp reflection column in harbor water (Pin #1: x=0.4208, y=0.4146, w=0.1301, h=0.153)
        $mBlS = Get-BoxMetrics $bmpStock 0.4208 0.4146 0.1301 0.153
        $mBlN = Get-BoxMetrics $bmpNeeat 0.4208 0.4146 0.1301 0.153
        $mBlR = if ($bmpRef) { Get-BoxMetrics $bmpRef 0.4208 0.4146 0.1301 0.153 } else { $null }
        $blRatio = $mBlN.MaxR / [Math]::Max(1.0, $mBlS.MaxR)
        Add-Check -Id "nightdeck_blimp_water_refl" -Name "Golden Blimp Water Reflection Column" -Category "reflection" `
            -Pass ($blRatio -ge 0.65) -Actual $blRatio -Expected ">= 0.65x Stock Peak R" -Unit "x" `
            -StockVal $mBlS.MaxR -NeeatVal $mBlN.MaxR -RefVal $(if ($mBlR) { $mBlR.MaxR } else { $null })
    }

    if ($scene -eq "ch1-sarc0001" -and $bmpStock -and $bmpNeeat) {
        # Red duffel bag reflection (Pin #4: x=0.2196, y=0.7113, w=0.0869, h=0.1042)
        $mBagS = Get-BoxMetrics $bmpStock 0.2196 0.7113 0.0869 0.1042
        $mBagN = Get-BoxMetrics $bmpNeeat 0.2196 0.7113 0.0869 0.1042
        $rbRatio = $mBagN.R / [Math]::Max(1.0, $mBagN.B)
        Add-Check -Id "sarc0001_duffel_red_chroma" -Name "Red Duffel Bag Floor Reflection Chroma" -Category "reflection" `
            -Pass ($rbRatio -ge 1.35) -Actual $rbRatio -Expected ">= 1.35 R/B (not white)" -Unit "R/B" `
            -StockVal ($mBagS.R / [Math]::Max(1.0, $mBagS.B)) -NeeatVal $rbRatio

        # Lighter contact shadow (Pin #2: x=0.4641, y=0.8487, w=0.0425, h=0.0373)
        $ltMae = Get-BoxMae $bmpNeeat $bmpStock 0.4641 0.8487 0.0425 0.0373
        Add-Check -Id "sarc0001_lighter_shadow" -Name "Tabletop Lighter Grounding Shadow" -Category "lighting" `
            -Pass ($ltMae -le 18.0) -Actual $ltMae -Expected "<= 18.0 MAE vs Stock" -Unit "MAE"

        # TV emissive bounce on coffee table (Pin #1: x=0.5273, y=0.7956, w=0.1153, h=0.141)
        $tvMae = Get-BoxMae $bmpNeeat $bmpStock 0.5273 0.7956 0.1153 0.141
        Add-Check -Id "sarc0001_tv_bounce" -Name "Live Bink TV Table Reflection & Bounce" -Category "lighting" `
            -Pass ($tvMae -le 20.0) -Actual $tvMae -Expected "<= 20.0 MAE vs Stock" -Unit "MAE"
    }

    if ($scene -eq "car-palms" -and $bmpStock -and $bmpRef) {
        # User's pin: in-texture shadow in Reference (x=0.7659, y=0.7458, w=0.0475, h=0.0401)
        $carMae = Get-BoxMae $bmpRef $bmpStock 0.7659 0.7458 0.0475 0.0401
        Add-Check -Id "carpalms_texture_shadow" -Name "Car-Palms Pin In-Texture Shadow Parity" -Category "material" `
            -Pass ($carMae -le 14.0) -Actual $carMae -Expected "<= 14.0 MAE Ref vs Stock" -Unit "MAE"

        if ($bmpNeeat) {
            # BUG-17(b): Chrome rocker panel under Jason's legs must not freeze 1-spp dropouts into jagged black patches
            $mChrBlkS = Get-BoxMetrics $bmpStock 0.630 0.768 0.035 0.022
            $mChrBlkN = Get-BoxMetrics $bmpNeeat 0.630 0.768 0.035 0.022
            $mChrBlkR = Get-BoxMetrics $bmpRef   0.630 0.768 0.035 0.022
            Add-Check -Id "carpalms_chrome_no_black_blocks" -Name "Chrome Rocker Panel Zero Black Blocks" -Category "reflection" `
                -Pass ($mChrBlkN.PctDark25 -le 16.0) -Actual $mChrBlkN.PctDark25 -Expected "<= 16.0% Dark(<25) Pixels" -Unit "%" `
                -StockVal $mChrBlkS.PctDark25 -NeeatVal $mChrBlkN.PctDark25 -RefVal $mChrBlkR.PctDark25 `
                -Detail ("Dark<25: NEE-AT={0:F1}%, Ref={1:F1}%, Stock={2:F1}%" -f $mChrBlkN.PctDark25, $mChrBlkR.PctDark25, $mChrBlkS.PctDark25)

            # BUG-17(a): Right chrome rocker strip asphalt reflection detail (not featureless flat grey)
            $mChrDetS = Get-BoxMetrics $bmpStock 0.680 0.785 0.120 0.017
            $mChrDetN = Get-BoxMetrics $bmpNeeat 0.680 0.785 0.120 0.017
            $mChrDetR = Get-BoxMetrics $bmpRef   0.680 0.785 0.120 0.017
            $chrDetRatio = $mChrDetN.HGrad / [Math]::Max(0.5, $mChrDetS.HGrad)
            Add-Check -Id "carpalms_chrome_asphalt_detail" -Name "Chrome Rocker Panel Asphalt Texture Detail" -Category "reflection" `
                -Pass ($chrDetRatio -ge 0.55) -Actual $chrDetRatio -Expected ">= 0.55x Stock hGrad" -Unit "x" `
                -StockVal $mChrDetS.HGrad -NeeatVal $mChrDetN.HGrad -RefVal $mChrDetR.HGrad `
                -Detail ("hGrad: NEE-AT={0:F2}, Ref={1:F2}, Stock={2:F2}" -f $mChrDetN.HGrad, $mChrDetR.HGrad, $mChrDetS.HGrad)
        }
    }

    if ($scene -eq "bridge-water" -and $bmpStock -and $bmpNeeat) {
        # BUG-18: Tree-shaded lawn & under-deck must not ignore 0x10 3D trees for Direct Sun
        $mGrsS = Get-BoxMetrics $bmpStock 0.050 0.680 0.900 0.280
        $mGrsN = Get-BoxMetrics $bmpNeeat 0.050 0.680 0.900 0.280
        $mGrsR = if ($bmpRef) { Get-BoxMetrics $bmpRef 0.050 0.680 0.900 0.280 } else { $null }
        $grsDelta = $mGrsN.Luma - $mGrsS.Luma
        Add-Check -Id "bridgewater_tree_shaded_grass" -Name "Tree-Shaded Lawn & Under-Deck Sun Shadows" -Category "lighting" `
            -Pass ([Math]::Abs($grsDelta) -le 9.0) -Actual $grsDelta -Expected "within +-9.0 luma of Stock" -Unit "luma" `
            -StockVal $mGrsS.Luma -NeeatVal $mGrsN.Luma -RefVal $(if ($mGrsR) { $mGrsR.Luma } else { $null }) `
            -Detail ("Grass Luma: NEE-AT={0:F1}, Ref={1}, Stock={2:F1}" -f $mGrsN.Luma, $(if ($mGrsR) { "{0:F1}" -f $mGrsR.Luma } else { "-" }), $mGrsS.Luma)
    }

    if ($scene -eq "ch1-sarc0010" -and $bmpStock -and $bmpNeeat) {
        # Auto-detect kitchen spawn (bright window at right edge) vs bathroom oval mirror spawn (BUG-20 vs BUG-21)
        $mWinProbe = Get-BoxMetrics $bmpStock 0.940 0.420 0.055 0.140
        if ($mWinProbe.Luma -gt 140.0) {
            # BUG-20: Kitchen culled-backwall blue sky leak (purple windowsill cup + bright ClockWallBot)
            $mCup10S = Get-BoxMetrics $bmpStock 0.900 0.500 0.040 0.130
            $mCup10N = Get-BoxMetrics $bmpNeeat 0.900 0.500 0.040 0.130
            $mCup10R = if ($bmpRef) { Get-BoxMetrics $bmpRef 0.900 0.500 0.040 0.130 } else { $null }
            $cupBgN = $mCup10N.B / [Math]::Max(1.0, $mCup10N.G)
            $cupBgS = $mCup10S.B / [Math]::Max(1.0, $mCup10S.G)
            $mClkS = Get-BoxMetrics $bmpStock 0.770 0.500 0.060 0.150
            $mClkN = Get-BoxMetrics $bmpNeeat 0.770 0.500 0.060 0.150
            $clkDelta = $mClkN.Luma - $mClkS.Luma
            Add-Check -Id "sarc0010_kitchen_no_blue_sky_leak" -Name "Kitchen Zero Culled-Backwall Blue Sky Leak" -Category "lighting" `
                -Pass ($cupBgN -le 0.98 -and $clkDelta -le 22.0) -Actual $cupBgN -Expected "Cup B/G <= 0.98 & ClockWall <= +22" -Unit "B/G" `
                -StockVal $cupBgS -NeeatVal $cupBgN -RefVal $(if ($mCup10R) { $mCup10R.B / [Math]::Max(1.0, $mCup10R.G) } else { $null }) `
                -Detail ("Cup B/G N={0:F3} vs S={1:F3} | ClockWallBot N={2:F1} vs S={3:F1} (d=+{4:F1})" -f $cupBgN, $cupBgS, $mClkN.Luma, $mClkS.Luma, $clkDelta)
        } elseif ($bmpRef) {
            # BUG-21: Bathroom oval mirror (x=0.74..0.89, y=0.11..0.38): Reference must never blow out to white sky/ocean,
            # and NEE-AT mirror must show crisp contrast (not flat blurry grey)!
            $mMirS = Get-BoxMetrics $bmpStock 0.740 0.110 0.150 0.270
            $mMirN = Get-BoxMetrics $bmpNeeat 0.740 0.110 0.150 0.270
            $mMirR = Get-BoxMetrics $bmpRef   0.740 0.110 0.150 0.270
            $refDelta = [Math]::Abs($mMirR.Luma - $mMirN.Luma)
            Add-Check -Id "sarc0010_bathroom_mirror_no_sky_leak" -Name "Bathroom Oval Mirror Zero Sky Leak (Ref/NEE-AT)" -Category "reflection" `
                -Pass ($mMirR.Luma -le 130.0 -and $mMirR.PctSat250 -le 1.0 -and $refDelta -le 25.0) `
                -Actual $mMirR.Luma -Expected "Ref<=130, sat<=1%, |Ref-N|<=25" -Unit "luma" `
                -StockVal $mMirS.Luma -NeeatVal $mMirN.Luma -RefVal $mMirR.Luma `
                -Detail ("MirrorTop Luma: Ref={0:F1} (sat={1:F1}%), NEE-AT={2:F1}, Stock={3:F1}" -f $mMirR.Luma, $mMirR.PctSat250, $mMirN.Luma, $mMirS.Luma)
        }
    }

    if (($scene -eq "ch1-sarc0000" -or $scene -eq "ch2-sarc0003") -and $bmpStock -and $bmpNeeat) {
        # 1. Sliding glass door reflections (horizon/island trees on right pane + shoreline on left pane)
        $glHzMae  = Get-BoxMae $bmpNeeat $bmpStock 0.085 0.420 0.200 0.220
        $glLftMae = Get-BoxMae $bmpNeeat $bmpStock 0.000 0.350 0.045 0.300
        $glRefMae = if ($bmpRef) { Get-BoxMae $bmpRef $bmpStock 0.085 0.420 0.200 0.220 } else { $null }
        $worstGlMae = [Math]::Max($glHzMae, $glLftMae)
        $glRefOk = if ($null -ne $glRefMae) { $glRefMae -le 18.0 } else { $true }
        Add-Check -Id "deck_sliding_door_reflection" -Name "Sliding Glass Door Reflections Parity" -Category "reflection" `
            -Pass ($worstGlMae -le 16.0 -and $glRefOk) -Actual $worstGlMae -Expected "<= 16.0 MAE vs Stock (Ref <= 18)" -Unit "MAE" `
            -NeeatVal $glHzMae -RefVal $glRefMae `
            -Detail ("GlassHoriz MAE={0:F2} (Ref={1}), GlassLeft MAE={2:F2}" -f $glHzMae, $(if ($null -ne $glRefMae) { "{0:F2}" -f $glRefMae } else { "-" }), $glLftMae)

        # 2. Regular ocean water wave detail & anti-smear sharpness (open ocean x=0.80..0.99, y=0.56..0.72)
        $mWatS = Get-BoxMetrics $bmpStock 0.800 0.560 0.190 0.160
        $mWatN = Get-BoxMetrics $bmpNeeat 0.800 0.560 0.190 0.160
        $mWatR = if ($bmpRef) { Get-BoxMetrics $bmpRef 0.800 0.560 0.190 0.160 } else { $null }
        $watGradRatio = $mWatN.VGrad / [Math]::Max(0.5, $mWatS.VGrad)
        Add-Check -Id "deck_ocean_water_sharpness" -Name "Ocean Water Wave Detail & Anti-Smear" -Category "reflection" `
            -Pass ($watGradRatio -ge 0.85) -Actual $watGradRatio -Expected ">= 0.85x Stock Wave vGrad" -Unit "x" `
            -StockVal $mWatS.VGrad -NeeatVal $mWatN.VGrad -RefVal $(if ($mWatR) { $mWatR.VGrad } else { $null }) `
            -Detail ("OpenWater vGrad NEE-AT={0:F2} vs Stock={1:F2}, Luma={2:F1}/{3:F1}" -f $mWatN.VGrad, $mWatS.VGrad, $mWatN.Luma, $mWatS.Luma)

        # 3. Ocean water stairs/island boundary zero dark-blue halo (pure water + shoreline edge x=0.89..0.99, y=0.54..0.70,
        # excluding the waving blue Leonida flag which actually spans x=0.838..0.885, y=0.49..0.56!)
        $dropN = Get-BoxDarkDropPct $bmpNeeat $bmpStock 0.890 0.540 0.100 0.160
        $dropR = if ($bmpRef) { Get-BoxDarkDropPct $bmpRef $bmpStock 0.890 0.540 0.100 0.160 } else { $null }
        $dropRefOk = if ($null -ne $dropR) { $dropR -le 6.5 } else { $true }
        Add-Check -Id "deck_water_edge_no_halo" -Name "Ocean Water Stairs/Island Zero Dark Halo" -Category "reflection" `
            -Pass ($dropN -le 5.0 -and $dropRefOk) -Actual $dropN -Expected "<= 5.0% Dark-Drop Pixels vs Stock" -Unit "%" `
            -NeeatVal $dropN -RefVal $dropR `
            -Detail ("DarkDrop(>45 luma, flag excluded) NEE-AT={0:F2}%, Ref={1}" -f $dropN, $(if ($null -ne $dropR) { "{0:F2}%" -f $dropR } else { "-" }))
    }
}
finally {
    if ($bmpStock) { $bmpStock.Dispose() }
    if ($bmpNeeat) { $bmpNeeat.Dispose() }
    if ($bmpRef)   { $bmpRef.Dispose() }
}

$checksArr = $checks.ToArray()
$summary | Add-Member -NotePropertyName "checks" -NotePropertyValue $checksArr -Force
$summary | ConvertTo-Json -Depth 8 | Set-Content -Path $summaryPath -Encoding UTF8

$passed = @($checks | Where-Object { $_.pass }).Count
$failed = @($checks | Where-Object { -not $_.pass }).Count
Write-Host ""
Write-Host ("=== REGRESSION GATES [{0}] : {1}/{2} PASSED ({3} FAILED) ===" -f $scene, $passed, $checks.Count, $failed)
foreach ($c in $checks) {
    $tag = if ($c.pass) { "PASS" } else { "FAIL" }
    Write-Host ("  [{0}] {1,-42} actual={2,-8} target={3}" -f $tag, $c.name, $c.actual, $c.expected)
}

if ($FailOnRegression -and $failed -gt 0) {
    exit 1
}

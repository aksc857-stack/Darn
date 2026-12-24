param([Parameter(Mandatory=$true)][string]$Dir)
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing

function Get-BoxStats([string]$path, [int]$x0, [int]$y0, [int]$x1, [int]$y1) {
    $bmp = [System.Drawing.Bitmap]::new((Resolve-Path $path).Path)
    try {
        if ($x1 -le 0) { $x1 = $bmp.Width; $y1 = $bmp.Height }
        $step = if (($x1 - $x0) -gt 600) { 12 } else { 2 }
        $sum = 0.0; $maxv = 0.0; $cnt = 0
        for ($y = $y0; $y -lt $y1; $y += $step) {
            for ($x = $x0; $x -lt $x1; $x += $step) {
                $c = $bmp.GetPixel($x, $y)
                $l = 0.2126*$c.R + 0.7152*$c.G + 0.0722*$c.B
                $sum += $l; if ($l -gt $maxv) { $maxv = $l }; $cnt++
            }
        }
        return [PSCustomObject]@{ Mean = ($sum / [math]::Max($cnt,1)); Max = $maxv }
    } finally { $bmp.Dispose() }
}

function Get-Flicker([string]$pat, [int]$x0, [int]$y0, [int]$x1, [int]$y1, [int]$step) {
    $files = Get-ChildItem (Join-Path $Dir $pat) -ErrorAction SilentlyContinue | Sort-Object Name
    if ($files.Count -lt 2) { return [PSCustomObject]@{ N=$files.Count; MeanD=0.0; MaxD=0.0 } }
    $arrs = @()
    foreach ($f in $files) {
        $bmp = [System.Drawing.Bitmap]::new($f.FullName)
        $w = if ($x1 -le 0) { $bmp.Width } else { $x1 }
        $h = if ($y1 -le 0) { $bmp.Height } else { $y1 }
        $vals = New-Object System.Collections.Generic.List[double]
        for ($y = $y0; $y -lt $h; $y += $step) {
            for ($x = $x0; $x -lt $w; $x += $step) {
                $c = $bmp.GetPixel($x, $y)
                $vals.Add((0.2126*$c.R + 0.7152*$c.G + 0.0722*$c.B))
            }
        }
        $bmp.Dispose()
        $arrs += ,$vals.ToArray()
    }
    $sumD = 0.0; $cntD = 0; $maxD = 0.0
    for ($i = 0; $i -lt $arrs.Count - 1; $i++) {
        $a = $arrs[$i]; $b = $arrs[$i+1]
        for ($j = 0; $j -lt $a.Length; $j++) {
            $dd = [math]::Abs($b[$j] - $a[$j])
            $sumD += $dd; $cntD++; if ($dd -gt $maxD) { $maxD = $dd }
        }
    }
    return [PSCustomObject]@{ N=$files.Count; MeanD=($sumD/[math]::Max($cntD,1)); MaxD=$maxD }
}

function Get-SeqJitter([string]$pat) {
    $files = Get-ChildItem (Join-Path $Dir $pat) -ErrorAction SilentlyContinue | Sort-Object Name
    $lumas = @()
    foreach ($f in $files) { $lumas += [math]::Round((Get-BoxStats $f.FullName 0 0 0 0).Mean, 2) }
    $d2 = @()
    for ($i = 0; $i -lt $lumas.Count - 2; $i++) {
        $d2 += [math]::Abs(($lumas[$i+2] - $lumas[$i+1]) - ($lumas[$i+1] - $lumas[$i]))
    }
    $m2 = if ($d2.Count -gt 0) { ($d2 | Measure-Object -Average).Average } else { 0.0 }
    $mx2 = if ($d2.Count -gt 0) { ($d2 | Measure-Object -Maximum).Maximum } else { 0.0 }
    return [PSCustomObject]@{ N=$files.Count; D2Mean=[math]::Round($m2,2); D2Max=[math]::Round($mx2,2); Lumas=($lumas -join ', ') }
}

Write-Host "=== 5-BUG NUMERICAL SCORECARD: $Dir ==="
$b1n = Get-Flicker 'flicker_neeat_f*.png' 720 180 1000 320 4
$b1s = Get-Flicker 'flicker_stock_f*.png' 720 180 1000 320 4
Write-Host ("BUG 1 Frosted Window Flicker | NEE-AT meanAbsD={0:F2} maxD={1:F1} | Stock meanAbsD={2:F2} maxD={3:F1}" -f $b1n.MeanD, $b1n.MaxD, $b1s.MeanD, $b1s.MaxD)

$b1bn = Get-BoxStats (Join-Path $Dir 'kitchen_neeat.png') 720 180 1000 320
$b1bs = Get-BoxStats (Join-Path $Dir 'kitchen_stock.png') 720 180 1000 320
$b1br = Get-BoxStats (Join-Path $Dir 'kitchen_ref.png') 720 180 1000 320
Write-Host ("      Frosted Window Luma    | NEE-AT mean={0:F1} max={1:F0} | REF mean={2:F1} | Stock mean={3:F1} max={4:F0}" -f $b1bn.Mean, $b1bn.Max, $b1br.Mean, $b1bs.Mean, $b1bs.Max)

$b1allN = Get-Flicker 'flicker_neeat_f*.png' 0 0 0 0 16
$b1allS = Get-Flicker 'flicker_stock_f*.png' 0 0 0 0 16
Write-Host ("      Full Kitchen Flicker   | NEE-AT meanAbsD={0:F2} maxD={1:F1} | Stock meanAbsD={2:F2} maxD={3:F1}" -f $b1allN.MeanD, $b1allN.MaxD, $b1allS.MeanD, $b1allS.MaxD)

$b2n = Get-BoxStats (Join-Path $Dir 'kitchen_neeat.png') 1120 366 1360 378
$b2s = Get-BoxStats (Join-Path $Dir 'kitchen_stock.png') 1120 366 1360 378
$b2r = Get-BoxStats (Join-Path $Dir 'kitchen_ref.png') 1120 366 1360 378
Write-Host ("BUG 2 Microwave Top Rim      | NEE-AT mean={0:F1} max={1:F0} | REF mean={2:F1} max={3:F0} | Stock mean={4:F1} max={5:F0}" -f $b2n.Mean, $b2n.Max, $b2r.Mean, $b2r.Max, $b2s.Mean, $b2s.Max)

$b4n = Get-BoxStats (Join-Path $Dir 'kitchen_neeat.png') 100 836 240 852
$b4s = Get-BoxStats (Join-Path $Dir 'kitchen_stock.png') 100 836 240 852
$b4r = Get-BoxStats (Join-Path $Dir 'kitchen_ref.png') 100 836 240 852
Write-Host ("BUG 4 Kitchen Lamp Bar(y840) | NEE-AT mean={0:F1} max={1:F0} | REF mean={2:F1} max={3:F0} | Stock mean={4:F1} max={5:F0}" -f $b4n.Mean, $b4n.Max, $b4r.Mean, $b4r.Max, $b4s.Mean, $b4s.Max)

$b4dn = Get-BoxStats (Join-Path $Dir 'kitchen_neeat.png') 100 872 240 888
$b4ds = Get-BoxStats (Join-Path $Dir 'kitchen_stock.png') 100 872 240 888
Write-Host ("      Kitchen Lamp Drop(y876)| NEE-AT mean={0:F1} | Stock mean={1:F1}" -f $b4dn.Mean, $b4ds.Mean)

$b4sn = Get-BoxStats (Join-Path $Dir 'kitchen_neeat.png') 240 1240 540 1300
$b4ss = Get-BoxStats (Join-Path $Dir 'kitchen_stock.png') 240 1240 540 1300
Write-Host ("      Sink Specular (y1270)  | NEE-AT mean={0:F1} max={1:F0} | Stock mean={2:F1} max={3:F0}" -f $b4sn.Mean, $b4sn.Max, $b4ss.Mean, $b4ss.Max)

$b6n = Get-BoxStats (Join-Path $Dir 'kitchen_neeat.png') 200 1320 440 1440
$b6s = Get-BoxStats (Join-Path $Dir 'kitchen_stock.png') 200 1320 440 1440
$b6r = Get-BoxStats (Join-Path $Dir 'kitchen_ref.png') 200 1320 440 1440
Write-Host ("BUG 6 Sink Basin (y1320..1440)| NEE-AT mean={0:F1} max={1:F0} | REF mean={2:F1} | Stock mean={3:F1} max={4:F0}" -f $b6n.Mean, $b6n.Max, $b6r.Mean, $b6s.Mean, $b6s.Max)

foreach ($p in @('pan_neeat_*deg.png','pan_stock_*deg.png','wall_down_neeat_f*.png','wall_down_stock_f*.png','wall_up_neeat_f*.png','wall_up_stock_f*.png')) {
    $r = Get-SeqJitter $p
    Write-Host ("SEQ {0,-24} | N={1,2} d2Mean={2,5:F2} d2Max={3,5:F2} | lumas=[{4}]" -f $p, $r.N, $r.D2Mean, $r.D2Max, $r.Lumas)
}

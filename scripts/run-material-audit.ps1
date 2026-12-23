# Proactive Material Coverage Audit Runner across GTA VI saves.
# Runs `DARNER_RTXPT_V2_MAT_AUDIT=heatmap` (22-frame fast pass per scene), collects
# `material_audit.json` + false-color coverage heatmap PNGs, and outputs a unified
# cross-scene coverage matrix (`primary matIds`, `secondary BVH classes`, `forward draws`).
param(
    [string[]]$Scenes = @("car-palms", "ch2-sarc0006", "ch2-sarc0003", "ch2-sarc0001", "water-deck", "bridge-water", "ch2-sarc0000"),
    [string]$Tag = "v2-mat-audit"
)

$ErrorActionPreference = "Stop"
$wsRoot  = "C:\Users\paale\Downloads\GTA.6.Recomp-InsaneRamZes"
$script  = Join-Path $wsRoot "Darner-rtxpt-v2\scripts\capture-v2-suite.ps1"
$outBase = Join-Path $wsRoot "Game\.tmp\rtxpt-v2-suite-$Tag"

foreach ($sc in $Scenes) {
    Write-Host "`n=== Auditing scene: $sc ===" -ForegroundColor Cyan
    & powershell -NoProfile -ExecutionPolicy Bypass -File $script `
        -Scene $sc -Tag $Tag -Suite "neeat:22:2" -FreezeFrame -SkipViewerRebuild `
        -ExtraEnv @("DARNER_RTXPT_V2_MAT_AUDIT=heatmap")
}

# Aggregate all material_audit.json files into one ranked master coverage table.
$primAgg = @{}
$secAgg  = @{}
$fwdAgg  = @{}

foreach ($sc in $Scenes) {
    $jp = Join-Path (Join-Path $outBase $sc) "material_audit.json"
    if (-not (Test-Path $jp)) {
        Write-Warning "Missing $jp"
        continue
    }
    $j = Get-Content $jp -Raw | ConvertFrom-Json
    foreach ($p in $j.primary_materials) {
        $id = [int]$p.mat_id
        if (-not $primAgg.ContainsKey($id)) {
            $primAgg[$id] = [ordered]@{
                mat_id = $id; status = $p.status; mat_flags = $p.mat_flags;
                unhandled_bits = $p.unhandled_bits; pixels = [int64]0;
                aux_mask = 0; scenes = [System.Collections.Generic.List[string]]::new()
            }
        }
        $primAgg[$id].pixels += [int64]$p.pixels
        $primAgg[$id].aux_mask = $primAgg[$id].aux_mask -bor [Convert]::ToInt32($p.aux_mask, 16)
        $primAgg[$id].scenes.Add($sc)
    }
    foreach ($s in $j.secondary_materials) {
        $k = "$($s.word0)_$($s.route_flags)"
        if (-not $secAgg.ContainsKey($k)) {
            $secAgg[$k] = [ordered]@{
                word0 = $s.word0; route_flags = $s.route_flags;
                hits = [int64]0; fallback_grey = [int64]0; reject_mask = 0;
                sample_tail = $s.raw_tail_48_112_attr24; sample_scene = $sc;
                sample_route = $s.sample_route; scenes = [System.Collections.Generic.List[string]]::new()
            }
        }
        $secAgg[$k].hits += [int64]$s.hits
        $secAgg[$k].fallback_grey += [int64]$s.fallback_grey
        $secAgg[$k].reject_mask = $secAgg[$k].reject_mask -bor [Convert]::ToInt32($s.reject_mask, 16)
        if (-not $secAgg[$k].scenes.Contains($sc)) { $secAgg[$k].scenes.Add($sc) }
    }
    foreach ($f in $j.forward_draws) {
        $k = "$($f.ps)_$($f.main_hdr)_$($f.depth_write)"
        if (-not $fwdAgg.ContainsKey($k)) {
            $fwdAgg[$k] = [ordered]@{
                ps = $f.ps; vs = $f.vs; main_hdr = $f.main_hdr; depth_write = $f.depth_write;
                rr_pass = $f.rr_pass; draws = [int64]0;
                scenes = [System.Collections.Generic.List[string]]::new()
            }
        }
        $fwdAgg[$k].draws += [int64]$f.draws
        if (-not $fwdAgg[$k].scenes.Contains($sc)) { $fwdAgg[$k].scenes.Add($sc) }
    }
}

Write-Host "`n================ PRIMARY G-BUFFER MAT_ID MATRIX ================" -ForegroundColor Green
$primAgg.Values | Sort-Object pixels -Descending | ForEach-Object {
    Write-Host ("  matId={0,2} status={1,-9} pixels={2,10} flags={3} unh={4} aux=0x{5:X4} scenes=[{6}]" -f `
        $_.mat_id, $_.status, $_.pixels, $_.mat_flags, $_.unhandled_bits, $_.aux_mask, ($_.scenes -join ','))
}

Write-Host "`n================ TOP 25 SECONDARY BVH CLASSES ================" -ForegroundColor Yellow
$secAgg.Values | Sort-Object hits -Descending | Select-Object -First 25 | ForEach-Object {
    $fb = if ($_.hits -gt 0) { [math]::Round($_.fallback_grey * 100.0 / $_.hits, 1) } else { 0 }
    Write-Host ("  w0={0} rf={1} hits={2,9} fb={3,5}% rej=0x{4:X2} scenes={5} sample={6}:r{7}" -f `
        $_.word0, $_.route_flags, $_.hits, $fb, $_.reject_mask, $_.scenes.Count, $_.sample_scene, $_.sample_route)
}

Write-Host "`n================ TOP 25 FORWARD TRANSPARENT SHADERS ================" -ForegroundColor Magenta
$fwdAgg.Values | Sort-Object main_hdr, draws -Descending | Select-Object -First 25 | ForEach-Object {
    Write-Host ("  ps={0} vs={1} hdr={2,-5} dw={3,-5} draws={4,6} rr={5,-12} scenes=[{6}]" -f `
        $_.ps, $_.vs, $_.main_hdr, $_.depth_write, $_.draws, $_.rr_pass, ($_.scenes -join ','))
}

$summaryOut = Join-Path $outBase "material_audit_matrix.json"
[ordered]@{
    scenes = $Scenes
    primary = @($primAgg.Values | Sort-Object pixels -Descending)
    secondary_top50 = @($secAgg.Values | Sort-Object hits -Descending | Select-Object -First 50)
    forward_top50 = @($fwdAgg.Values | Sort-Object main_hdr, draws -Descending | Select-Object -First 50)
} | ConvertTo-Json -Depth 5 | Set-Content $summaryOut
Write-Host "`nWrote master matrix: $summaryOut" -ForegroundColor Green

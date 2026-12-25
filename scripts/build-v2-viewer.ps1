# Clean RTXPT v2 Comparison & Feedback Web UI generator.
# Scans ONLY fresh RTXPT v2 suite runs (zero legacy runs, zero legacy issues, zero old feedback),
# writes `Game\.tmp\rtxpt-viewer\v2-runs-data.js` and `Game\.tmp\rtxpt-viewer\index.html`.
param(
    [string]$TmpRoot = "C:\Users\paale\Downloads\GTA.6.Recomp-InsaneRamZes\Game\.tmp",
    [string]$OutDir = "C:\Users\paale\Downloads\GTA.6.Recomp-InsaneRamZes\Game\.tmp\rtxpt-viewer",
    [string]$RunTag = "",
    [switch]$ResetFeedback
)

$ErrorActionPreference = "Stop"
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

# Remove legacy viewer artifacts unconditionally
foreach ($legacy in @("runs-data.js", "regression-report.json")) {
    $lp = Join-Path $OutDir $legacy
    if (Test-Path $lp) { Remove-Item -Force $lp }
}
$feedbackPath = Join-Path $OutDir "feedback.json"
$feedbackMd   = Join-Path $OutDir "feedback.md"
if ($ResetFeedback -or -not (Test-Path $feedbackPath)) {
    '{"version":2,"updatedAt":"","notes":{}}' | Set-Content -Path $feedbackPath -Encoding UTF8
    if (Test-Path $feedbackMd) { Remove-Item -Force $feedbackMd }
}

# Collect fresh v2 suite runs (`rtxpt-v2-suite-*`) AND oracle runs (`rtxpt-oracle-*`)
$suiteDirs = @()
if (-not [string]::IsNullOrWhiteSpace($RunTag)) {
    foreach ($prefix in @("rtxpt-v2-suite-", "rtxpt-oracle-")) {
        $d = Join-Path $TmpRoot ($prefix + $RunTag)
        if (Test-Path $d) { $suiteDirs += Get-Item $d }
    }
} else {
    $suiteDirs = @(
        Get-ChildItem -Path $TmpRoot -Directory | Where-Object {
            $_.Name -like "rtxpt-v2-suite-*" -or $_.Name -like "rtxpt-oracle-*"
        } | Sort-Object LastWriteTime -Descending
    )
}

$runs = @()
foreach ($dir in $suiteDirs) {
    $isOracle = $dir.Name -like "rtxpt-oracle-*"
    $tag = $dir.Name -replace '^rtxpt-(v2-suite|oracle)-', ''
    if ($isOracle) { $tag = "oracle-$tag" }
    $sceneSummaries = @(Get-ChildItem -Path $dir.FullName -Directory | Where-Object { $_.Name -notlike "data-*" } | ForEach-Object {
        $sp = Join-Path $_.FullName "summary.json"
        $op = Join-Path $_.FullName "oracle_report.json"
        if (Test-Path $sp) {
            try {
                $s = Get-Content -Raw -Path $sp | ConvertFrom-Json
                # Filter out legacy pre-v2-viewer runs unless explicitly selected by -RunTag
                if ([string]::IsNullOrWhiteSpace($RunTag) -and -not ($s.PSObject.Properties.Name -contains "rebar_active")) {
                    return $null
                }
                $relPrefix = "/$($dir.Name)/$($_.Name)/"
                $stages = @()
                foreach ($st in $s.stages) {
                    $shotLeaf = if ($st.last_shot) { Split-Path -Leaf $st.last_shot } else { "" }
                    $stages += [PSCustomObject]@{
                        profile = $st.profile
                        fps = $st.fps
                        avg_frame_ms = $st.avg_frame_ms
                        mean_luma = $st.mean_luma
                        delta_luma_vs_ref = $st.delta_luma_vs_ref
                        mae_vs_ref = $st.mae_vs_ref
                        rmse_vs_ref = $st.rmse_vs_ref
                        flicker_worst_abs_d = $st.flicker_worst_abs_d
                        flicker_p95 = $st.flicker_p95
                        flicker_pct_ge15 = $st.flicker_pct_ge15
                        final_url = if ($shotLeaf) { $relPrefix + $shotLeaf } else { "" }
                        flicker_url = if ($st.flicker_heatmap) { $relPrefix + $st.flicker_heatmap } else { "" }
                        diff_ref_url = if ($st.diff_ref_heatmap) { $relPrefix + $st.diff_ref_heatmap } else { "" }
                        diff_stock_url = if ($st.diff_stock_heatmap) { $relPrefix + $st.diff_stock_heatmap } else { "" }
                    }
                }
                [PSCustomObject]@{
                    scene = $s.scene
                    captured_at = if ($s.captured_at) { $s.captured_at } else { $dir.LastWriteTime.ToString("yyyy-MM-ddTHH:mm:ssK") }
                    render = $s.render
                    upscale = $s.upscale
                    ref_burst_spp = if ($s.ref_burst_spp) { $s.ref_burst_spp } else { 64 }
                    frozen_frame = [bool]$s.frozen_frame
                    dlss_rr_recorded = [bool]$s.dlss_rr_recorded
                    rebar_active = [bool]$s.rebar_active
                    rebar_way = if ($s.rebar_way) { $s.rebar_way } else { "unknown" }
                    stages = $stages
                }
            } catch { $null }
        } elseif ((Test-Path (Join-Path $_.FullName "shot_neeat.png")) -or (Test-Path (Join-Path $_.FullName "shot_stock.png"))) {
            try {
                $relPrefix = "/$($dir.Name)/$($_.Name)/"
                $stockFps = 0.0; $neeatFps = 0.0; $maeRef = $null; $flkAbs = $null; $flkP95 = $null; $dlssRr = $true
                if (Test-Path $op) {
                    $rep = Get-Content -Raw -Path $op | ConvertFrom-Json
                    foreach ($o in $rep.oracles) {
                        if ($o.oracle -eq "oracle8_perf_and_dxil") {
                            $stockFps = [double]$o.metrics.stock_fps
                            $neeatFps = [double]$o.metrics.neeat_fps
                            $dlssRr = [bool]$o.metrics.dlss_rr_active
                        } elseif ($o.oracle -eq "oracle2_per_matid") {
                            $maeRef = [double]$o.metrics.worst_mae_pt_vs_ref
                        } elseif ($o.oracle -eq "oracle4_flicker") {
                            $flkAbs = [double]$o.metrics.worst_mean_abs_d
                            $flkP95 = [double]$o.metrics.worst_p95
                        }
                    }
                }
                $stages = @()
                foreach ($pair in @(
                    @{ p = "stock";     f = "shot_stock.png";     fps = $stockFps; mae = $null;   fa = $null;   fp = $null },
                    @{ p = "neeat";     f = "shot_neeat.png";     fps = $neeatFps; mae = $maeRef; fa = $flkAbs; fp = $flkP95 },
                    @{ p = "reference"; f = "shot_reference.png"; fps = 0.0;       mae = 0.0;     fa = $null;   fp = $null }
                )) {
                    if (Test-Path (Join-Path $_.FullName $pair.f)) {
                        $avgMs = if ($pair.fps -gt 0.1) { [math]::Round(1000.0 / $pair.fps, 2) } else { $null }
                        $stages += [PSCustomObject]@{
                            profile = $pair.p
                            fps = if ($pair.fps -gt 0.1) { [math]::Round($pair.fps, 2) } else { $null }
                            avg_frame_ms = $avgMs
                            mean_luma = $null
                            delta_luma_vs_ref = $null
                            mae_vs_ref = $pair.mae
                            rmse_vs_ref = $null
                            flicker_worst_abs_d = $pair.fa
                            flicker_p95 = $pair.fp
                            flicker_pct_ge15 = $null
                            final_url = $relPrefix + $pair.f
                            flicker_url = ""
                            diff_ref_url = ""
                            diff_stock_url = ""
                        }
                    }
                }
                if ($stages.Count -eq 0) { return $null }
                [PSCustomObject]@{
                    scene = $_.Name
                    captured_at = $_.LastWriteTime.ToString("yyyy-MM-ddTHH:mm:ssK")
                    render = "1920x1088"
                    upscale = "3840x2160"
                    ref_burst_spp = 64
                    frozen_frame = $false
                    dlss_rr_recorded = $dlssRr
                    rebar_active = $true
                    rebar_way = "oracle"
                    stages = $stages
                }
            } catch { $null }
        }
    } | Where-Object { $_ -ne $null } | Sort-Object scene)

    if ($sceneSummaries.Count -gt 0) {
        $runs += [PSCustomObject]@{
            tag = $tag
            folder = $dir.Name
            updated = $dir.LastWriteTime.ToString("yyyy-MM-dd HH:mm")
            scenes = $sceneSummaries
        }
    }
}

$payload = [PSCustomObject]@{
    generated_at = (Get-Date).ToString("yyyy-MM-dd HH:mm:ss")
    runs = $runs
}
$jsonText = $payload | ConvertTo-Json -Depth 10
$dataJs = "window.RTXPT_V2_DATA = $jsonText;"
[System.IO.File]::WriteAllText((Join-Path $OutDir "v2-runs-data.js"), $dataJs, (New-Object System.Text.UTF8Encoding($false)))

$html = @'
<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width, initial-scale=1" />
<title>RTXPT v2 — Live Stock-to-Reference Comparison</title>
<style>
  :root {
    --bg: #0c0f14;
    --panel: #141923;
    --panel-hi: #1b2230;
    --border: #263042;
    --text: #e6ecf5;
    --muted: #8b98ae;
    --accent: #4cc2ff;
    --accent-dim: rgba(76,194,255,0.16);
    --good: #3dd68c;
    --warn: #f5b942;
    --bad: #ff6470;
    --mono: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace;
    --sans: system-ui, -apple-system, Segoe UI, Roboto, sans-serif;
  }
  * { box-sizing: border-box; }
  html, body { margin: 0; padding: 0; background: var(--bg); color: var(--text); font-family: var(--sans); height: 100%; overflow: hidden; }
  .app { display: grid; grid-template-rows: auto auto 1fr; height: 100vh; }

  /* Top Header */
  header {
    display: flex; align-items: center; justify-content: space-between; gap: 14px;
    padding: 10px 16px; background: var(--panel); border-bottom: 1px solid var(--border);
  }
  .brand { display: flex; align-items: center; gap: 10px; font-weight: 700; letter-spacing: 0.2px; }
  .brand .pill { font-size: 11px; padding: 2px 8px; border-radius: 999px; background: var(--accent-dim); color: var(--accent); border: 1px solid rgba(76,194,255,0.35); font-weight: 600; }
  .header-controls { display: flex; align-items: center; gap: 10px; flex-wrap: wrap; }
  select, button {
    background: var(--panel-hi); color: var(--text); border: 1px solid var(--border);
    border-radius: 7px; padding: 6px 11px; font-size: 12.5px; cursor: pointer; font-family: var(--sans);
  }
  button:hover, select:hover { border-color: var(--accent); }
  button.active { background: var(--accent-dim); border-color: var(--accent); color: #fff; font-weight: 600; }
  .badges { display: flex; gap: 6px; align-items: center; }
  .badge { font-size: 11px; padding: 3px 8px; border-radius: 6px; font-family: var(--mono); border: 1px solid var(--border); }
  .badge.ok { color: var(--good); border-color: rgba(61,214,140,0.4); background: rgba(61,214,140,0.08); }
  .badge.warn { color: var(--warn); border-color: rgba(245,185,66,0.4); background: rgba(245,185,66,0.08); }

  /* Toolbar: Mode Toggles + View + Debug Layers */
  .toolbar {
    display: flex; align-items: center; justify-content: space-between; gap: 10px; flex-wrap: wrap;
    padding: 8px 16px; background: #10151e; border-bottom: 1px solid var(--border);
  }
  .group { display: flex; align-items: center; gap: 5px; flex-wrap: wrap; }
  .group-label { font-size: 11px; color: var(--muted); text-transform: uppercase; letter-spacing: 0.6px; margin-right: 4px; }
  .kbd { font-size: 10px; font-family: var(--mono); color: var(--muted); background: rgba(255,255,255,0.07); padding: 1px 4px; border-radius: 3px; margin-left: 4px; }

  /* Main Split */
  .main { display: grid; grid-template-columns: 1fr 370px; min-height: 0; }
  .main.collapsed { grid-template-columns: 1fr 0px; }

  /* Viewport */
  .viewport-wrap { display: flex; flex-direction: column; min-width: 0; min-height: 0; background: #07090d; position: relative; }
  .canvas-area {
    flex: 1; position: relative; overflow: hidden; display: flex; align-items: center; justify-content: center;
    user-select: none; cursor: grab;
  }
  .canvas-area.panning { cursor: grabbing; }
  .canvas-area.pinning { cursor: crosshair; }
  .stage-box { position: relative; transform-origin: center center; will-change: transform; }
  .stage-box img { display: block; max-width: none; pointer-events: none; }
  .img-b-clip { position: absolute; inset: 0; overflow: hidden; }
  .swipe-line {
    position: absolute; top: 0; bottom: 0; width: 2px; background: var(--accent);
    box-shadow: 0 0 12px rgba(76,194,255,0.9); cursor: ew-resize; z-index: 20;
  }
  .swipe-knob {
    position: absolute; top: 50%; left: 50%; transform: translate(-50%, -50%);
    width: 30px; height: 30px; border-radius: 50%; background: var(--panel); border: 2px solid var(--accent);
    color: var(--accent); display: flex; align-items: center; justify-content: center; font-size: 12px; font-weight: 700;
  }
  .corner-tag {
    position: absolute; top: 12px; padding: 5px 10px; border-radius: 6px; font-size: 12px; font-weight: 600;
    background: rgba(12,15,20,0.82); border: 1px solid var(--border); backdrop-filter: blur(6px); z-index: 15; pointer-events: none;
  }
  .corner-tag.left { left: 12px; }
  .corner-tag.right { right: 12px; }

  /* Side-by-Side & Grid Views */
  .sbs-grid {
    display: grid; grid-template-columns: 1fr 1fr; gap: 6px; width: 100%; height: 100%; padding: 8px;
  }
  .all-grid {
    display: grid; grid-template-columns: repeat(3, 1fr); grid-auto-rows: 1fr;
    gap: 8px; width: 100%; height: 100%; padding: 10px;
  }
  .all-grid.cols-1 { grid-template-columns: 1fr; }
  .all-grid.cols-2 { grid-template-columns: repeat(2, 1fr); }
  .all-grid.cols-3 { grid-template-columns: repeat(3, 1fr); }
  .all-grid.cols-4 { grid-template-columns: repeat(4, 1fr); }
  .tile {
    position: relative; background: #0c0f14; border: 1px solid var(--border); border-radius: 8px;
    overflow: hidden; cursor: grab; display: flex; align-items: center; justify-content: center;
  }
  .tile.panning { cursor: grabbing; }
  .tile.pinning { cursor: crosshair; }
  .tile:hover { border-color: var(--accent); }
  .tile.selected { border-color: var(--accent); box-shadow: 0 0 0 2px var(--accent-dim); }
  .tile .tile-stage { position: relative; transform-origin: center center; will-change: transform; pointer-events: none; }
  .tile .tile-stage img { display: block; max-width: none; pointer-events: none; }
  .tile .tile-cap {
    position: absolute; left: 8px; bottom: 8px; right: 8px; display: flex; justify-content: space-between;
    background: rgba(12,15,20,0.86); padding: 4px 8px; border-radius: 5px; font-size: 11px; font-family: var(--mono);
    z-index: 5; pointer-events: auto; cursor: pointer;
  }
  .tile .tile-cap:hover { border: 1px solid var(--accent); }

  /* Heatmap Legend */
  .legend {
    position: absolute; bottom: 12px; left: 12px; z-index: 18;
    background: rgba(12,15,20,0.88); border: 1px solid var(--border); border-radius: 7px;
    padding: 6px 10px; font-size: 11px; font-family: var(--mono); display: none; align-items: center; gap: 8px;
  }
  .legend.show { display: flex; }
  .legend-bar {
    width: 150px; height: 10px; border-radius: 3px;
    background: linear-gradient(90deg, #080614 0%, #581274 25%, #cc3e52 50%, #faaa14 75%, #fffecc 100%);
  }

  /* Pin boxes (rendered in native 1:1 screen pixels inside viewport container — crisp at every zoom!) */
  .pin-overlay { position: absolute; inset: 0; pointer-events: none; z-index: 16; overflow: hidden; }
  .pin-box {
    position: absolute;
    pointer-events: auto;
    cursor: move;
    border: 2px solid var(--warn);
    background: transparent;
    border-radius: 3px;
  }
  .pin-box:hover {
    background: transparent;
    box-shadow: 0 0 0 1px rgba(255,255,255,0.45);
  }
  .pinning .pin-box, .pin-box.draft-box { pointer-events: none; }
  .pin-box .pin-label {
    position: absolute; bottom: 100%; left: -2px; margin-bottom: 3px;
    background: var(--warn); color: #111; cursor: pointer;
    font-size: 11px; font-weight: 700; line-height: 1.3; padding: 2px 6px; border-radius: 3px;
    white-space: nowrap; max-width: 260px; overflow: hidden; text-overflow: ellipsis;
  }
  .pin-box .pin-handle {
    position: absolute;
    width: 10px;
    height: 10px;
    background: var(--warn);
    border: 1.5px solid #0b0e14;
    border-radius: 2px;
    opacity: 0.72;
    transition: opacity 0.1s ease;
    z-index: 2;
  }
  .pin-box:hover .pin-handle, .pin-box.dragging .pin-handle { opacity: 1; }
  .pin-box .pin-handle.nw { left: -5px; top: -5px; cursor: nwse-resize; }
  .pin-box .pin-handle.ne { right: -5px; top: -5px; cursor: nesw-resize; }
  .pin-box .pin-handle.sw { left: -5px; bottom: -5px; cursor: nesw-resize; }
  .pin-box .pin-handle.se { right: -5px; bottom: -5px; cursor: nwse-resize; }
  .pin-box.other-run {
    border-style: dashed; border-color: var(--accent); background: transparent;
  }
  .pin-box.other-run:hover { background: transparent; }
  .pin-box.other-run .pin-label, .pin-box.other-run .pin-handle {
    background: var(--accent); color: #07131a;
  }
  .pin-box.other-mode {
    border-style: dashed; border-color: #c084fc; background: transparent;
  }
  .pin-box.other-mode:hover { background: transparent; }
  .pin-box.other-mode .pin-label, .pin-box.other-mode .pin-handle {
    background: #c084fc; color: #12061c;
  }
  .pin-note-text { cursor: text; padding: 3px 4px; border-radius: 4px; white-space: pre-wrap; word-break: break-word; }
  .pin-note-text:hover { background: rgba(255,255,255,0.05); }
  .pin-note-textarea {
    width: 100%; min-height: 64px; resize: vertical; background: #090c11; color: var(--text);
    border: 1px solid var(--accent); border-radius: 5px; padding: 6px 8px;
    font-family: var(--sans); font-size: 12px; line-height: 1.4; outline: none;
  }
  .pin-edit-actions { display: flex; gap: 6px; justify-content: flex-end; margin-top: 5px; }
  .pin-popover {
    position: fixed; z-index: 100; width: 290px; background: var(--panel);
    border: 1px solid var(--accent); border-radius: 8px; padding: 8px;
    box-shadow: 0 10px 28px rgba(0,0,0,0.65);
  }
  .pin-popover-head { font-size: 11px; color: var(--muted); font-family: var(--mono); margin-bottom: 6px; }
  .pin-actions-bar { display: flex; gap: 6px; align-items: center; }
  .pin-actions-bar button { padding: 4px 9px; font-size: 11.5px; }

  /* Right Sidebar */
  aside {
    background: var(--panel); border-left: 1px solid var(--border); display: flex; flex-direction: column;
    min-height: 0; overflow: hidden;
  }
  .side-section { padding: 12px 14px; border-bottom: 1px solid var(--border); }
  .side-title { font-size: 11.5px; text-transform: uppercase; letter-spacing: 0.7px; color: var(--muted); margin: 0 0 8px 0; display: flex; justify-content: space-between; align-items: center; }

  table.metrics { width: 100%; border-collapse: collapse; font-size: 11.5px; font-family: var(--mono); }
  table.metrics th { text-align: right; color: var(--muted); font-weight: 500; padding: 4px 4px; border-bottom: 1px solid var(--border); }
  table.metrics th:first-child, table.metrics td:first-child { text-align: left; }
  table.metrics td { text-align: right; padding: 5px 4px; border-bottom: 1px solid rgba(255,255,255,0.04); }
  table.metrics tr { cursor: pointer; }
  table.metrics tbody tr:hover { background: rgba(255,255,255,0.04); }
  table.metrics tbody tr.active-row { background: var(--accent-dim); }
  table.metrics tbody tr.grid-off { opacity: 0.45; }
  table.metrics .chk-col { width: 22px; text-align: center; padding-right: 4px; }
  table.metrics input[type="checkbox"] { accent-color: var(--accent); cursor: pointer; margin: 0; vertical-align: middle; }
  .delta-good { color: var(--good); }
  .delta-warn { color: var(--warn); }
  .delta-bad { color: var(--bad); }

  .feedback-wrap { flex: 1; overflow-y: auto; padding: 12px 14px; display: flex; flex-direction: column; gap: 10px; }
  textarea {
    width: 100%; min-height: 92px; resize: vertical; background: #0d1118; color: var(--text);
    border: 1px solid var(--border); border-radius: 7px; padding: 8px 10px; font-family: var(--sans); font-size: 12.5px;
  }
  textarea:focus { outline: none; border-color: var(--accent); }
  .pin-list { display: flex; flex-direction: column; gap: 6px; }
  .pin-item {
    background: #0d1118; border: 1px solid var(--border); border-radius: 6px; padding: 7px 9px; font-size: 12px;
  }
  .pin-item-head { display: flex; justify-content: space-between; color: var(--warn); font-family: var(--mono); font-size: 11px; margin-bottom: 4px; }
  .pin-item button { padding: 2px 6px; font-size: 10.5px; }
  .save-status { font-size: 11px; color: var(--good); font-family: var(--mono); }
  .empty-msg { padding: 36px; text-align: center; color: var(--muted); }
</style>
</head>
<body>
<div class="app">
  <header>
    <div class="brand">
      <span>RTXPT v2 Visual Compare</span>
      <span class="pill" id="runTagPill">—</span>
    </div>
    <div class="header-controls">
      <select id="runSelect" title="Select run"></select>
      <div class="group" id="sceneButtons"></div>
    </div>
  </header>

  <div class="toolbar">
    <div class="group" id="modeButtons">
      <span class="group-label">Mode</span>
    </div>

    <div class="group" id="layerButtons">
      <span class="group-label">Layer</span>
      <button data-layer="final" class="active">Final 4K</button>
      <button data-layer="flicker">Flicker Heatmap</button>
      <button data-layer="diff_ref">&Delta; vs Ref</button>
      <button data-layer="diff_stock">&Delta; vs Stock</button>
    </div>

    <div class="group" id="viewButtons">
      <span class="group-label">View</span>
      <button data-view="single" class="active">Toggle</button>
      <button data-view="swipe">A/B Swipe</button>
      <button data-view="sbs">Side-by-Side</button>
      <button data-view="grid">All Grid</button>
      <select id="compareSelect" title="Compare against (Mode B)" style="display:none"></select>
    </div>
  </div>

  <div class="main" id="mainGrid">
    <div class="viewport-wrap">
      <div class="canvas-area" id="canvasArea"></div>
      <div class="legend" id="heatmapLegend">
        <span id="legendMin">0</span>
        <div class="legend-bar"></div>
        <span id="legendMax">24 luma &Delta;</span>
      </div>
    </div>

    <aside>
      <div class="side-section">
        <div class="side-title">
          <span>Metrics (1-Launch Live Suite)</span>
          <span id="resLabel" style="font-family:var(--mono);color:var(--text)">—</span>
        </div>
        <table class="metrics">
          <thead>
            <tr>
              <th class="chk-col" id="gridChkHead" style="display:none" title="Show/hide mode in All Grid"><input type="checkbox" id="gridToggleAll" checked /></th>
              <th>Mode</th><th>FPS</th><th>Luma</th><th>&Delta;Ref</th><th>MAE</th><th>Flk</th>
            </tr>
          </thead>
          <tbody id="metricsBody"></tbody>
        </table>
      </div>

      <div class="feedback-wrap">
        <div class="side-title">
          <span>Feedback (<span id="fbKeyLabel">—</span>)</span>
          <span class="save-status" id="saveStatus"></span>
        </div>
        <textarea id="fbComment" placeholder="Add notes for this scene &amp; mode (auto-saves to feedback.json &amp; feedback.md)..."></textarea>
        <div class="side-title" style="margin-top:4px">
          <span>Issues / Pins</span>
          <div class="pin-actions-bar">
            <button id="hidePinsBtn" title="Show/hide pinned issue boxes (H)">Hide Issues</button>
            <button id="pinToggleBtn" title="Click and drag on image to pin feedback (P)">+ Pin Area</button>
          </div>
        </div>
        <div class="pin-list" id="pinList"></div>
      </div>
    </aside>
  </div>
</div>

<script src="v2-runs-data.js"></script>
<script>
(() => {
  const DATA = window.RTXPT_V2_DATA || { runs: [] };
  const MODE_LABELS = {
    'stock': 'Stock',
    'ultra-performance': 'NEE-AT Low',
    'performance': 'NEE-AT Perf',
    'balanced': 'NEE-AT Balanced',
    'quality': 'NEE-AT Quality',
    'ultra-quality': 'NEE-AT Ultra Q',
    'neeat': 'NEE-AT Full',
    'uniform': 'Uniform NEE',
    'power': 'Power NEE',
    'restir-di': 'ReSTIR DI',
    'restir-gi': 'ReSTIR GI',
    'restir-both': 'ReSTIR DI+GI',
    'restir-pt': 'ReSTIR PT',
    'reference': 'Reference'
  };

  let state = {
    runIdx: 0,
    sceneIdx: 0,
    mode: 'restir-pt',
    compareMode: 'reference',
    layer: 'final',
    view: 'single',
    zoomScale: 1.0,  // 1.0 = Fit in container; synchronized across ALL views & tiles
    panU: 0.0,       // Normalized horizontal pan (fraction of fitted width), synced across ALL views
    panV: 0.0,       // Normalized vertical pan (fraction of fitted height), synced across ALL views
    swipePct: 50,
    pinning: false,
    hidePins: false,
    gridHidden: new Set(),
    feedback: { version: 2, updatedAt: '', notes: {} }
  };

  let activeSyncViewports = []; // [{ container, stageBox, img, clipDiv }]
  const imgCache = new Map();   // url -> HTMLImageElement (keeps decoded 4K bitmaps hot in RAM)

  function preloadUrl(url) {
    if (!url || imgCache.has(url)) return;
    const im = new Image();
    im.decoding = 'async';
    im.src = url;
    if (im.decode) im.decode().catch(() => {});
    imgCache.set(url, im);
  }

  function preloadSceneLayer(scene, layer) {
    if (!scene || !scene.stages) return;
    scene.stages.forEach(st => preloadUrl(stageUrl(st, layer)));
  }

  const els = {
    runSelect: document.getElementById('runSelect'),
    runTagPill: document.getElementById('runTagPill'),
    sceneButtons: document.getElementById('sceneButtons'),
    statusBadges: document.getElementById('statusBadges'),
    modeButtons: document.getElementById('modeButtons'),
    layerButtons: document.getElementById('layerButtons'),
    viewButtons: document.getElementById('viewButtons'),
    compareSelect: document.getElementById('compareSelect'),
    canvasArea: document.getElementById('canvasArea'),
    heatmapLegend: document.getElementById('heatmapLegend'),
    legendMax: document.getElementById('legendMax'),
    resLabel: document.getElementById('resLabel'),
    metricsBody: document.getElementById('metricsBody'),
    fbKeyLabel: document.getElementById('fbKeyLabel'),
    fbComment: document.getElementById('fbComment'),
    pinList: document.getElementById('pinList'),
    saveStatus: document.getElementById('saveStatus'),
    pinToggleBtn: document.getElementById('pinToggleBtn'),
    hidePinsBtn: document.getElementById('hidePinsBtn'),
    gridChkHead: document.getElementById('gridChkHead'),
    gridToggleAll: document.getElementById('gridToggleAll')
  };

  function currentRun() { return DATA.runs[state.runIdx] || null; }
  function currentScene() {
    const r = currentRun();
    return r ? (r.scenes[state.sceneIdx] || r.scenes[0] || null) : null;
  }
  function getStage(scene, profile) {
    if (!scene) return null;
    return scene.stages.find(s => s.profile === profile) || scene.stages[0] || null;
  }
  function stageUrl(stage, layer) {
    if (!stage) return '';
    if (layer === 'flicker') return stage.flicker_url || stage.final_url;
    if (layer === 'diff_ref') return stage.diff_ref_url || stage.final_url;
    if (layer === 'diff_stock') return stage.diff_stock_url || stage.final_url;
    return stage.final_url;
  }
  function fbKey(modeOverride) {
    const r = currentRun(), s = currentScene();
    if (!r || !s) return '';
    return `${r.tag}/${s.scene}/${modeOverride || state.mode}`;
  }

  function switchRunKeepingSelection(newIdx) {
    if (newIdx < 0 || newIdx >= DATA.runs.length) return false;
    const prevScene = currentScene();
    const wantScene = prevScene ? prevScene.scene : null;
    const wantMode = state.mode;
    const wantCompare = state.compareMode;
    state.runIdx = newIdx;
    const nextRun = DATA.runs[newIdx];
    if (wantScene && nextRun && nextRun.scenes) {
      const sIdx = nextRun.scenes.findIndex(sc => sc.scene === wantScene);
      state.sceneIdx = sIdx >= 0 ? sIdx : 0;
    } else {
      state.sceneIdx = 0;
    }
    const nextScene = currentScene();
    if (nextScene && nextScene.stages) {
      if (nextScene.stages.some(st => st.profile === wantMode)) state.mode = wantMode;
      if (nextScene.stages.some(st => st.profile === wantCompare)) state.compareMode = wantCompare;
    }
    renderAll();
    return true;
  }

  function stepRun(delta) {
    const n = DATA.runs.length;
    if (n <= 1) return;
    const curScene = currentScene();
    const wantScene = curScene ? curScene.scene : null;
    const wantMode = state.mode;

    // First pass: find next run in `delta` direction that has BOTH the current scene AND current mode.
    for (let step = 1; step < n; step++) {
      const idx = state.runIdx + delta * step;
      if (idx < 0 || idx >= n) break;
      const run = DATA.runs[idx];
      const sc = wantScene ? run.scenes.find(s => s.scene === wantScene) : run.scenes[0];
      if (sc && sc.stages.some(st => st.profile === wantMode)) {
        switchRunKeepingSelection(idx);
        return;
      }
    }
    // Second pass: if no other run in that direction has the exact mode, skip only runs missing the scene.
    for (let step = 1; step < n; step++) {
      const idx = state.runIdx + delta * step;
      if (idx < 0 || idx >= n) break;
      const run = DATA.runs[idx];
      const sc = wantScene ? run.scenes.find(s => s.scene === wantScene) : run.scenes[0];
      if (sc) {
        switchRunKeepingSelection(idx);
        return;
      }
    }
  }

  function collectScenePins(sceneName, activeRunTag, targetMode) {
    const out = [];
    if (!sceneName || !state.feedback || !state.feedback.notes) return out;
    const notes = state.feedback.notes;
    for (const key of Object.keys(notes)) {
      const parts = key.split('/');
      if (parts.length < 3) continue;
      const [runTag, scName, modeName] = parts;
      if (scName !== sceneName) continue;
      const entry = notes[key];
      if (!entry || !Array.isArray(entry.boxes)) continue;
      entry.boxes.forEach((b, idx) => {
        out.push({
          key,
          runTag,
          sceneName: scName,
          modeName,
          boxIdx: idx,
          box: b,
          isCurrent: runTag === activeRunTag && modeName === targetMode,
          isSameMode: modeName === targetMode
        });
      });
    }
    return out;
  }

  async function loadFeedback() {
    try {
      const res = await fetch('/api/feedback', { cache: 'no-store' });
      if (res.ok) {
        const j = await res.json();
        if (j && typeof j === 'object') {
          state.feedback = { version: 2, updatedAt: j.updatedAt || '', notes: j.notes || {} };
        }
      }
    } catch (_) {}
    renderCanvas();
    renderFeedback();
  }

  let saveTimer = null;
  function scheduleSave() {
    els.saveStatus.textContent = 'saving...';
    clearTimeout(saveTimer);
    saveTimer = setTimeout(async () => {
      state.feedback.updatedAt = new Date().toISOString();
      try {
        const res = await fetch('/api/feedback', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(state.feedback, null, 2)
        });
        els.saveStatus.textContent = res.ok ? 'saved' : 'save err';
      } catch (_) {
        els.saveStatus.textContent = 'offline';
      }
    }, 250);
  }

  function renderHeader() {
    els.runSelect.innerHTML = '';
    DATA.runs.forEach((r, idx) => {
      const o = document.createElement('option');
      o.value = idx;
      o.textContent = `${r.tag} (${r.scenes.length} scenes, ${r.updated})`;
      if (idx === state.runIdx) o.selected = true;
      els.runSelect.appendChild(o);
    });
    const r = currentRun(), s = currentScene();
    els.runTagPill.textContent = r ? r.tag : 'no runs';
    els.sceneButtons.innerHTML = '';
    if (r) {
      r.scenes.forEach((sc, idx) => {
        const b = document.createElement('button');
        b.textContent = sc.scene;
        if (idx === state.sceneIdx) b.classList.add('active');
        b.onclick = () => { state.sceneIdx = idx; renderAll(); };
        b.onmouseenter = () => preloadSceneLayer(sc, state.layer);
        els.sceneButtons.appendChild(b);
      });
    }
    if (s && els.resLabel) {
      els.resLabel.textContent = `${s.render[0]}x${s.render[1]} -> ${s.upscale[0]}x${s.upscale[1]}`;
    }
  }

  function renderToolbar() {
    const s = currentScene();
    els.modeButtons.innerHTML = '<span class="group-label">Mode</span>';
    els.compareSelect.innerHTML = '';
    if (s) {
      if (!s.stages.some(st => st.profile === state.mode)) state.mode = s.stages[0].profile;
      if (!s.stages.some(st => st.profile === state.compareMode)) state.compareMode = s.stages[s.stages.length - 1].profile;

      s.stages.forEach((st, i) => {
        const b = document.createElement('button');
        b.innerHTML = `${MODE_LABELS[st.profile] || st.profile}<span class="kbd">${i + 1}</span>`;
        if (st.profile === state.mode) b.classList.add('active');
        b.onclick = () => { state.mode = st.profile; renderAll(); };
        b.onmouseenter = () => preloadUrl(stageUrl(st, state.layer));
        els.modeButtons.appendChild(b);

        const o = document.createElement('option');
        o.value = st.profile;
        o.textContent = `vs ${MODE_LABELS[st.profile] || st.profile}`;
        if (st.profile === state.compareMode) o.selected = true;
        els.compareSelect.appendChild(o);
      });
    }
    els.compareSelect.style.display = (state.view === 'swipe' || state.view === 'sbs') ? 'inline-block' : 'none';

    els.layerButtons.querySelectorAll('button').forEach(b => {
      b.classList.toggle('active', b.dataset.layer === state.layer);
    });
    els.viewButtons.querySelectorAll('button').forEach(b => {
      b.classList.toggle('active', b.dataset.view === state.view);
    });
    els.pinToggleBtn.classList.toggle('active', state.pinning);
    if (els.hidePinsBtn) {
      els.hidePinsBtn.classList.toggle('active', state.hidePins);
      els.hidePinsBtn.textContent = state.hidePins ? 'Show Issues' : 'Hide Issues';
    }

    if (state.layer === 'flicker') {
      els.heatmapLegend.classList.add('show');
      els.legendMax.textContent = '24 luma max temporal Δ';
    } else if (state.layer === 'diff_ref' || state.layer === 'diff_stock') {
      els.heatmapLegend.classList.add('show');
      els.legendMax.textContent = '40 luma abs Δ';
    } else {
      els.heatmapLegend.classList.remove('show');
    }
  }

  function renderMetrics() {
    const s = currentScene();
    const isGrid = state.view === 'grid';
    if (els.gridChkHead) els.gridChkHead.style.display = isGrid ? '' : 'none';
    if (els.gridToggleAll && s) {
      const visibleCount = s.stages.filter(st => !state.gridHidden.has(st.profile)).length;
      els.gridToggleAll.checked = visibleCount === s.stages.length;
      els.gridToggleAll.indeterminate = visibleCount > 0 && visibleCount < s.stages.length;
    }
    els.metricsBody.innerHTML = '';
    if (!s) return;
    s.stages.forEach(st => {
      const tr = document.createElement('tr');
      const hidden = isGrid && state.gridHidden.has(st.profile);
      if (st.profile === state.mode) tr.classList.add('active-row');
      if (hidden) tr.classList.add('grid-off');
      const d = Number(st.delta_luma_vs_ref || 0);
      const dCls = st.profile === 'reference' ? '' : (Math.abs(d) <= 5 ? 'delta-good' : (Math.abs(d) <= 12 ? 'delta-warn' : 'delta-bad'));
      const dTxt = st.profile === 'reference' ? '0.0' : ((d >= 0 ? '+' : '') + d.toFixed(1));
      const chkTd = isGrid
        ? `<td class="chk-col"><input type="checkbox" ${hidden ? '' : 'checked'} title="Show ${MODE_LABELS[st.profile] || st.profile} in Grid" /></td>`
        : '';
      tr.innerHTML = `${chkTd}
        <td>${MODE_LABELS[st.profile] || st.profile}</td>
        <td>${Number(st.fps).toFixed(1)}</td>
        <td>${Number(st.mean_luma).toFixed(1)}</td>
        <td class="${dCls}">${dTxt}</td>
        <td>${Number(st.mae_vs_ref).toFixed(1)}</td>
        <td>${Number(st.flicker_worst_abs_d).toFixed(2)}</td>
      `;
      if (isGrid) {
        const cb = tr.querySelector('input[type="checkbox"]');
        if (cb) {
          cb.onclick = (ev) => {
            ev.stopPropagation();
            if (cb.checked) state.gridHidden.delete(st.profile);
            else state.gridHidden.add(st.profile);
            renderMetrics();
            renderCanvas();
          };
        }
      }
      tr.onclick = () => { state.mode = st.profile; renderAll(); };
      tr.onmouseenter = () => preloadUrl(stageUrl(st, state.layer));
      els.metricsBody.appendChild(tr);
    });
  }

  function clampPan() {
    const maxP = Math.max(0, (state.zoomScale - 1.0) * 0.52);
    state.panU = Math.max(-maxP, Math.min(maxP, state.panU));
    state.panV = Math.max(-maxP, Math.min(maxP, state.panV));
  }

  function positionViewportPins(vp) {
    if (!vp.pinOverlay || !vp.imgRect) return;
    const { left, top, width, height } = vp.imgRect;
    vp.pinOverlay.style.display = state.hidePins ? 'none' : '';
    vp.pinOverlay.querySelectorAll('.pin-box[data-pin-id]').forEach(el => {
      const bx = Number(el.dataset.bx), by = Number(el.dataset.by), bw = Number(el.dataset.bw), bh = Number(el.dataset.bh);
      el.style.left = (left + bx * width) + 'px';
      el.style.top = (top + by * height) + 'px';
      el.style.width = (bw * width) + 'px';
      el.style.height = (bh * height) + 'px';
    });
  }

  function applyAllSyncedTransforms() {
    clampPan();
    activeSyncViewports.forEach(vp => {
      const rect = vp.container.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) return;
      const iw = vp.img.naturalWidth || 3840;
      const ih = vp.img.naturalHeight || 2160;
      vp.stageBox.style.width = iw + 'px';
      vp.stageBox.style.height = ih + 'px';
      vp.img.style.width = iw + 'px';
      vp.img.style.height = ih + 'px';
      if (vp.clipImg) {
        vp.clipImg.style.width = iw + 'px';
        vp.clipImg.style.height = ih + 'px';
      }
      const fitScale = Math.min(rect.width / iw, rect.height / ih);
      const scale = fitScale * state.zoomScale;
      const fitW = iw * fitScale;
      const fitH = ih * fitScale;
      const tx = state.panU * fitW;
      const ty = state.panV * fitH;
      vp.stageBox.style.transform = `translate(${tx}px, ${ty}px) scale(${scale})`;
      const imgW = iw * scale;
      const imgH = ih * scale;
      vp.imgRect = {
        left: (rect.width - imgW) * 0.5 + tx,
        top: (rect.height - imgH) * 0.5 + ty,
        width: imgW,
        height: imgH
      };
      positionViewportPins(vp);
    });
  }

  function bindSyncWheelAndPan(vp, enablePinning, targetMode) {
    // Synchronized mouse-wheel zoom around cursor across ALL views & tiles!
    vp.container.addEventListener('wheel', (ev) => {
      ev.preventDefault();
      const rect = vp.container.getBoundingClientRect();
      const iw = vp.img.naturalWidth || 3840;
      const ih = vp.img.naturalHeight || 2160;
      const fitScale = Math.min(rect.width / iw, rect.height / ih);
      const fitW = Math.max(1, iw * fitScale);
      const fitH = Math.max(1, ih * fitScale);

      // Cursor offset from viewport center in fitted-image fractions
      const cx = (ev.clientX - (rect.left + rect.width * 0.5)) / fitW;
      const cy = (ev.clientY - (rect.top + rect.height * 0.5)) / fitH;

      const oldZ = state.zoomScale;
      const factor = ev.deltaY < 0 ? 1.18 : (1 / 1.18);
      const newZ = Math.max(1.0, Math.min(12.0, oldZ * factor));
      if (Math.abs(newZ - oldZ) < 1e-4) return;

      // Keep image point under cursor anchored across every synced viewport!
      const ratio = newZ / oldZ;
      state.panU = cx - (cx - state.panU) * ratio;
      state.panV = cy - (cy - state.panV) * ratio;
      state.zoomScale = newZ;
      if (state.zoomScale <= 1.005) {
        state.zoomScale = 1.0;
        state.panU = 0;
        state.panV = 0;
      }
      applyAllSyncedTransforms();
    }, { passive: false });

    // Double-click resets zoom & pan cleanly across all views
    vp.container.addEventListener('dblclick', (ev) => {
      if (state.pinning) return;
      ev.preventDefault();
      state.zoomScale = 1.0;
      state.panU = 0;
      state.panV = 0;
      applyAllSyncedTransforms();
    });

    vp.container.addEventListener('mousedown', (ev) => {
      if (ev.button !== 0) return;
      if (enablePinning && state.pinning) {
        ev.preventDefault();
        ev.stopPropagation();
        const r = vp.stageBox.getBoundingClientRect();
        const cr = vp.container.getBoundingClientRect();
        const x0 = Math.max(0, Math.min(1, (ev.clientX - r.left) / r.width));
        const y0 = Math.max(0, Math.min(1, (ev.clientY - r.top) / r.height));
        const pinMode = (typeof targetMode === 'function' ? targetMode(x0) : targetMode) || state.mode;
        const draft = document.createElement('div');
        draft.className = 'pin-box draft-box';
        draft.style.zIndex = '25';
        vp.container.appendChild(draft);
        let x1 = x0, y1 = y0;
        const move = (m) => {
          x1 = Math.max(0, Math.min(1, (m.clientX - r.left) / r.width));
          y1 = Math.max(0, Math.min(1, (m.clientY - r.top) / r.height));
          const leftPx = (r.left - cr.left) + Math.min(x0, x1) * r.width;
          const topPx = (r.top - cr.top) + Math.min(y0, y1) * r.height;
          draft.style.left = leftPx + 'px';
          draft.style.top = topPx + 'px';
          draft.style.width = (Math.abs(x1 - x0) * r.width) + 'px';
          draft.style.height = (Math.abs(y1 - y0) * r.height) + 'px';
        };
        const up = (u) => {
          window.removeEventListener('mousemove', move);
          window.removeEventListener('mouseup', up);
          draft.remove();
          const w = Math.abs(x1 - x0), h = Math.abs(y1 - y0);
          if (w > 0.008 && h > 0.008) {
            state.mode = pinMode;
            state.hidePins = false;
            const k = fbKey(pinMode);
            if (!state.feedback.notes[k]) state.feedback.notes[k] = { status: '', comment: '', boxes: [] };
            const newBox = {
              mode: pinMode,
              layer: state.layer,
              x: Number(Math.min(x0, x1).toFixed(4)),
              y: Number(Math.min(y0, y1).toFixed(4)),
              w: Number(w.toFixed(4)),
              h: Number(h.toFixed(4)),
              note: ''
            };
            state.feedback.notes[k].boxes.push(newBox);
            const newIdx = state.feedback.notes[k].boxes.length - 1;
            state.pinning = false;
            scheduleSave();
            renderAll();
            const rr = currentRun();
            openPinNotePopover({ key: k, runTag: rr ? rr.tag : '', modeName: pinMode, boxIdx: newIdx, box: newBox }, u.clientX, u.clientY);
          }
        };
        window.addEventListener('mousemove', move);
        window.addEventListener('mouseup', up);
        return;
      }

      if (state.zoomScale <= 1.001) return;
      const rect = vp.container.getBoundingClientRect();
      const iw = vp.img.naturalWidth || 3840;
      const ih = vp.img.naturalHeight || 2160;
      const fitScale = Math.min(rect.width / iw, rect.height / ih);
      const fitW = Math.max(1, iw * fitScale);
      const fitH = Math.max(1, ih * fitScale);
      const startX = ev.clientX, startY = ev.clientY;
      const startU = state.panU, startV = state.panV;
      vp.container.classList.add('panning');
      const move = (m) => {
        state.panU = startU + (m.clientX - startX) / fitW;
        state.panV = startV + (m.clientY - startY) / fitH;
        applyAllSyncedTransforms();
      };
      const up = () => {
        vp.container.classList.remove('panning');
        window.removeEventListener('mousemove', move);
        window.removeEventListener('mouseup', up);
      };
      window.addEventListener('mousemove', move);
      window.addEventListener('mouseup', up);
    });
  }

  function syncPinDom(pinId, b) {
    document.querySelectorAll(`.pin-box[data-pin-id="${CSS.escape(pinId)}"]`).forEach(el => {
      el.dataset.bx = String(b.x);
      el.dataset.by = String(b.y);
      el.dataset.bw = String(b.w);
      el.dataset.bh = String(b.h);
    });
    activeSyncViewports.forEach(vp => positionViewportPins(vp));
  }

  let activePopover = null;
  function closePinPopover() {
    if (activePopover) {
      activePopover.remove();
      activePopover = null;
    }
  }

  function openPinNotePopover(p, clientX, clientY) {
    closePinPopover();
    const pop = document.createElement('div');
    pop.className = 'pin-popover';
    const px = Math.max(12, Math.min(window.innerWidth - 310, (clientX || 200) + 8));
    const py = Math.max(12, Math.min(window.innerHeight - 160, (clientY || 200) + 8));
    pop.style.left = px + 'px';
    pop.style.top = py + 'px';
    pop.innerHTML = `<div class="pin-popover-head">Edit note (${p.runTag} · ${MODE_LABELS[p.modeName] || p.modeName})</div>`;
    const ta = document.createElement('textarea');
    ta.className = 'pin-note-textarea';
    ta.value = p.box.note || '';
    ta.placeholder = 'Enter note... (Ctrl+Enter to save)';
    const act = document.createElement('div');
    act.className = 'pin-edit-actions';
    const cancelBtn = document.createElement('button');
    cancelBtn.textContent = 'Cancel';
    const saveBtn = document.createElement('button');
    saveBtn.textContent = 'Save';
    saveBtn.className = 'active';
    const commit = () => {
      p.box.note = ta.value;
      closePinPopover();
      scheduleSave();
      renderAll();
    };
    saveBtn.onclick = commit;
    cancelBtn.onclick = () => closePinPopover();
    ta.onkeydown = (ev) => {
      ev.stopPropagation();
      if (ev.key === 'Escape') { ev.preventDefault(); closePinPopover(); }
      else if (ev.key === 'Enter' && (ev.ctrlKey || ev.metaKey)) { ev.preventDefault(); commit(); }
    };
    pop.addEventListener('mousedown', (ev) => ev.stopPropagation());
    act.appendChild(cancelBtn);
    act.appendChild(saveBtn);
    pop.appendChild(ta);
    pop.appendChild(act);
    document.body.appendChild(pop);
    activePopover = pop;
    ta.focus();
    ta.setSelectionRange(ta.value.length, ta.value.length);
  }

  function renderPins(vp, targetMode) {
    const r = currentRun(), s = currentScene();
    if (!r || !s) return null;
    const modeName = targetMode || state.mode;
    const allPins = collectScenePins(s.scene, r.tag, modeName);
    if (allPins.length === 0) return null;
    const ov = document.createElement('div');
    ov.className = 'pin-overlay';
    if (state.hidePins) ov.style.display = 'none';
    allPins.forEach((p) => {
      const b = p.box;
      const pinId = `${p.key}#${p.boxIdx}`;
      const d = document.createElement('div');
      d.className = 'pin-box' + (p.isCurrent ? '' : (p.isSameMode ? ' other-run' : ' other-mode'));
      d.dataset.pinId = pinId;
      d.dataset.bx = String(b.x);
      d.dataset.by = String(b.y);
      d.dataset.bw = String(b.w);
      d.dataset.bh = String(b.h);
      d.title = 'Drag to move · Drag corners to resize · Double-click or click label to edit';

      const lbl = document.createElement('div');
      lbl.className = 'pin-label';
      const prefix = p.isCurrent
        ? `#${p.boxIdx + 1}`
        : (p.isSameMode ? `[${p.runTag}]` : `[${p.runTag} · ${MODE_LABELS[p.modeName] || p.modeName}]`);
      const firstLine = (b.note || '').split(/\r?\n/)[0];
      lbl.textContent = `${prefix} ${firstLine ? firstLine.slice(0, 34) : ''}`.trim();
      lbl.title = 'Click to edit note';
      lbl.addEventListener('mousedown', (ev) => {
        if (state.pinning) return;
        ev.stopPropagation();
      });
      lbl.addEventListener('click', (ev) => {
        if (state.pinning) return;
        ev.stopPropagation();
        openPinNotePopover(p, ev.clientX, ev.clientY);
      });
      d.appendChild(lbl);

      // Drag box to move
      d.addEventListener('mousedown', (ev) => {
        if (state.pinning || ev.button !== 0) return;
        if (ev.target.classList.contains('pin-handle') || ev.target.classList.contains('pin-label')) return;
        ev.preventDefault();
        ev.stopPropagation();
        const rect = vp.stageBox.getBoundingClientRect();
        if (rect.width <= 0 || rect.height <= 0) return;
        const startClientX = ev.clientX, startClientY = ev.clientY;
        const origX = b.x, origY = b.y;
        let moved = false;
        d.classList.add('dragging');
        const move = (m) => {
          const dx = (m.clientX - startClientX) / rect.width;
          const dy = (m.clientY - startClientY) / rect.height;
          if (Math.abs(dx) > 0.0005 || Math.abs(dy) > 0.0005) moved = true;
          b.x = Number(Math.max(0, Math.min(1 - b.w, origX + dx)).toFixed(4));
          b.y = Number(Math.max(0, Math.min(1 - b.h, origY + dy)).toFixed(4));
          syncPinDom(pinId, b);
        };
        const up = () => {
          d.classList.remove('dragging');
          window.removeEventListener('mousemove', move);
          window.removeEventListener('mouseup', up);
          if (moved) {
            scheduleSave();
            renderFeedback();
          }
        };
        window.addEventListener('mousemove', move);
        window.addEventListener('mouseup', up);
      });

      d.addEventListener('dblclick', (ev) => {
        if (state.pinning) return;
        ev.preventDefault();
        ev.stopPropagation();
        openPinNotePopover(p, ev.clientX, ev.clientY);
      });

      // 4 corner resize handles
      ['nw', 'ne', 'sw', 'se'].forEach(corner => {
        const h = document.createElement('div');
        h.className = 'pin-handle ' + corner;
        h.addEventListener('mousedown', (ev) => {
          if (state.pinning || ev.button !== 0) return;
          ev.preventDefault();
          ev.stopPropagation();
          const rect = vp.stageBox.getBoundingClientRect();
          if (rect.width <= 0 || rect.height <= 0) return;
          const startClientX = ev.clientX, startClientY = ev.clientY;
          const origX = b.x, origY = b.y, origW = b.w, origH = b.h;
          const minSize = 0.008;
          let changed = false;
          d.classList.add('dragging');
          const move = (m) => {
            const dx = (m.clientX - startClientX) / rect.width;
            const dy = (m.clientY - startClientY) / rect.height;
            let nx = origX, ny = origY, nw = origW, nh = origH;
            if (corner.includes('w')) {
              const clamped = Math.max(-origX, Math.min(origW - minSize, dx));
              nx = origX + clamped;
              nw = origW - clamped;
            }
            if (corner.includes('e')) {
              nw = Math.max(minSize, Math.min(1 - origX, origW + dx));
            }
            if (corner.includes('n')) {
              const clamped = Math.max(-origY, Math.min(origH - minSize, dy));
              ny = origY + clamped;
              nh = origH - clamped;
            }
            if (corner.includes('s')) {
              nh = Math.max(minSize, Math.min(1 - origY, origH + dy));
            }
            changed = true;
            b.x = Number(nx.toFixed(4));
            b.y = Number(ny.toFixed(4));
            b.w = Number(nw.toFixed(4));
            b.h = Number(nh.toFixed(4));
            syncPinDom(pinId, b);
          };
          const up = () => {
            d.classList.remove('dragging');
            window.removeEventListener('mousemove', move);
            window.removeEventListener('mouseup', up);
            if (changed) {
              scheduleSave();
              renderFeedback();
            }
          };
          window.addEventListener('mousemove', move);
          window.addEventListener('mouseup', up);
        });
        d.appendChild(h);
      });

      ov.appendChild(d);
    });
    vp.container.appendChild(ov);
    vp.pinOverlay = ov;
    return ov;
  }

  function buildSyncedTile(st, showClickToFocus) {
    const tile = document.createElement('div');
    tile.className = 'tile' + (st.profile === state.mode ? ' selected' : '') + (state.pinning ? ' pinning' : '');
    const stageBox = document.createElement('div');
    stageBox.className = 'tile-stage';
    const img = document.createElement('img');
    img.src = stageUrl(st, state.layer);
    stageBox.appendChild(img);
    tile.appendChild(stageBox);

    const cap = document.createElement('div');
    cap.className = 'tile-cap';
    const d = Number(st.delta_luma_vs_ref || 0);
    cap.innerHTML = `<span>${MODE_LABELS[st.profile] || st.profile}</span><span>${Number(st.fps).toFixed(1)} fps | ΔRef ${d >= 0 ? '+' : ''}${d.toFixed(1)}</span>`;
    if (showClickToFocus) {
      cap.title = 'Click caption to open in Toggle view';
      cap.onmousedown = (e) => e.stopPropagation();
      cap.onclick = (e) => { e.stopPropagation(); state.mode = st.profile; state.view = 'single'; renderAll(); };
    }
    tile.appendChild(cap);

    const vp = { container: tile, stageBox, img, clipImg: null, pinOverlay: null, imgRect: null };
    renderPins(vp, st.profile);
    activeSyncViewports.push(vp);
    img.onload = () => applyAllSyncedTransforms();
    bindSyncWheelAndPan(vp, true, st.profile);
    return tile;
  }

  function renderCanvas() {
    const s = currentScene();
    activeSyncViewports = [];
    // Clone canvasArea to clear old wheel/mouse listeners cleanly
    const freshCanvas = els.canvasArea.cloneNode(false);
    els.canvasArea.parentNode.replaceChild(freshCanvas, els.canvasArea);
    els.canvasArea = freshCanvas;
    els.canvasArea.classList.toggle('pinning', state.pinning);

    if (!s) {
      els.canvasArea.innerHTML = '<div class="empty-msg">No RTXPT v2 suite runs found yet. Run capture-v2-suite.ps1 to populate.</div>';
      return;
    }

    if (state.view === 'grid') {
      const visible = s.stages.filter(st => !state.gridHidden.has(st.profile));
      if (visible.length === 0) {
        els.canvasArea.innerHTML = '<div class="empty-msg">All modes unchecked — tick one or more modes in the right-hand table to show them in the grid.</div>';
        return;
      }
      const cols = visible.length === 1 ? 1 : (visible.length <= 4 ? 2 : (visible.length <= 6 ? 3 : 4));
      const grid = document.createElement('div');
      grid.className = `all-grid cols-${cols}`;
      visible.forEach(st => grid.appendChild(buildSyncedTile(st, true)));
      els.canvasArea.appendChild(grid);
      requestAnimationFrame(() => applyAllSyncedTransforms());
      return;
    }

    const stA = getStage(s, state.mode);
    const stB = getStage(s, state.compareMode);

    if (state.view === 'sbs') {
      const grid = document.createElement('div');
      grid.className = 'sbs-grid';
      [stA, stB].filter(Boolean).forEach(st => grid.appendChild(buildSyncedTile(st, false)));
      els.canvasArea.appendChild(grid);
      requestAnimationFrame(() => applyAllSyncedTransforms());
      return;
    }

    // Single or A/B Swipe
    const box = document.createElement('div');
    box.className = 'stage-box';
    const imgA = document.createElement('img');
    imgA.src = stageUrl(stA, state.layer);
    box.appendChild(imgA);

    let clipDiv = null, clipImg = null, swipeLine = null;
    if (state.view === 'swipe' && stB) {
      clipDiv = document.createElement('div');
      clipDiv.className = 'img-b-clip';
      clipDiv.style.clipPath = `inset(0 0 0 ${state.swipePct}%)`;
      clipImg = document.createElement('img');
      clipImg.src = stageUrl(stB, state.layer);
      clipDiv.appendChild(clipImg);
      box.appendChild(clipDiv);

      swipeLine = document.createElement('div');
      swipeLine.className = 'swipe-line';
      swipeLine.style.left = state.swipePct + '%';
      swipeLine.innerHTML = '<div class="swipe-knob">&harr;</div>';
      box.appendChild(swipeLine);

      swipeLine.onmousedown = (ev) => {
        ev.stopPropagation();
        const move = (m) => {
          const r = box.getBoundingClientRect();
          state.swipePct = Math.max(0, Math.min(100, ((m.clientX - r.left) / r.width) * 100));
          clipDiv.style.clipPath = `inset(0 0 0 ${state.swipePct}%)`;
          swipeLine.style.left = state.swipePct + '%';
        };
        const up = () => { window.removeEventListener('mousemove', move); window.removeEventListener('mouseup', up); };
        window.addEventListener('mousemove', move);
        window.addEventListener('mouseup', up);
      };
    }

    els.canvasArea.appendChild(box);

    const vp = { container: els.canvasArea, stageBox: box, img: imgA, clipImg, pinOverlay: null, imgRect: null };
    renderPins(vp, stA ? stA.profile : state.mode);
    activeSyncViewports.push(vp);
    imgA.onload = () => applyAllSyncedTransforms();
    if (imgA.complete) requestAnimationFrame(() => applyAllSyncedTransforms());
    bindSyncWheelAndPan(vp, true, (x0) => {
      if (state.view === 'swipe' && stB && x0 * 100 >= state.swipePct) return stB.profile;
      return stA ? stA.profile : state.mode;
    });

    const tagL = document.createElement('div');
    tagL.className = 'corner-tag left';
    tagL.textContent = `${MODE_LABELS[stA.profile] || stA.profile} · ${state.layer} · ${Number(stA.fps).toFixed(1)} fps`;
    els.canvasArea.appendChild(tagL);

    if (state.view === 'swipe' && stB) {
      const tagR = document.createElement('div');
      tagR.className = 'corner-tag right';
      tagR.textContent = `${MODE_LABELS[stB.profile] || stB.profile} · ${state.layer} · ${Number(stB.fps).toFixed(1)} fps`;
      els.canvasArea.appendChild(tagR);
    }
  }

  function renderFeedback() {
    const k = fbKey();
    const r = currentRun(), s = currentScene();
    els.fbKeyLabel.textContent = k || '—';
    const entry = state.feedback.notes[k] || { status: '', comment: '', boxes: [] };
    els.fbComment.value = entry.comment || '';
    els.pinList.innerHTML = '';
    const allPins = (r && s) ? collectScenePins(s.scene, r.tag, state.mode) : [];
    // Show current version/mode pins first, then inherited pins from other versions/modes on this scene.
    allPins.sort((a, b) => (b.isCurrent - a.isCurrent) || (b.isSameMode - a.isSameMode));
    allPins.forEach((p) => {
      const b = p.box;
      const it = document.createElement('div');
      it.className = 'pin-item';
      const color = p.isCurrent ? 'var(--warn)' : (p.isSameMode ? 'var(--accent)' : '#c084fc');
      const badge = p.isCurrent
        ? `#${p.boxIdx + 1} ${b.layer}`
        : `[${p.runTag} · ${MODE_LABELS[p.modeName] || p.modeName}]`;
      it.innerHTML = `
        <div class="pin-item-head" style="color:${color}">
          <span>${badge} (${b.x}, ${b.y})</span>
          <span style="display:flex;gap:4px">
            ${p.isCurrent ? '' : '<button data-jump="1" title="Jump to this version &amp; mode">Go</button>'}
            <button data-edit="1" title="Edit note text">Edit</button>
            <button data-del="1">Remove</button>
          </span>
        </div>
        <div class="pin-note-text" data-note="1" title="Click to edit note">${(b.note || '(no note)').replace(/</g, '&lt;')}</div>
      `;
      const startInlineEdit = () => {
        const noteEl = it.querySelector('[data-note]');
        if (!noteEl || noteEl.querySelector('textarea')) return;
        const ta = document.createElement('textarea');
        ta.className = 'pin-note-textarea';
        ta.value = b.note || '';
        ta.placeholder = 'Enter note... (Ctrl+Enter to save, Esc to cancel)';
        const act = document.createElement('div');
        act.className = 'pin-edit-actions';
        const cancelBtn = document.createElement('button');
        cancelBtn.textContent = 'Cancel';
        const saveBtn = document.createElement('button');
        saveBtn.textContent = 'Save';
        saveBtn.className = 'active';
        let committed = false;
        const commit = () => {
          if (committed) return;
          committed = true;
          b.note = ta.value;
          scheduleSave();
          renderAll();
        };
        const cancel = () => {
          if (committed) return;
          committed = true;
          renderFeedback();
        };
        saveBtn.onmousedown = (ev) => { ev.preventDefault(); commit(); };
        cancelBtn.onmousedown = (ev) => { ev.preventDefault(); cancel(); };
        ta.onkeydown = (ev) => {
          ev.stopPropagation();
          if (ev.key === 'Escape') { ev.preventDefault(); cancel(); }
          else if (ev.key === 'Enter' && (ev.ctrlKey || ev.metaKey)) { ev.preventDefault(); commit(); }
        };
        ta.onblur = commit;
        act.appendChild(cancelBtn);
        act.appendChild(saveBtn);
        noteEl.innerHTML = '';
        noteEl.appendChild(ta);
        noteEl.appendChild(act);
        ta.focus();
        ta.setSelectionRange(ta.value.length, ta.value.length);
      };
      it.querySelector('[data-edit]').onclick = startInlineEdit;
      it.querySelector('[data-note]').onclick = startInlineEdit;
      const jumpBtn = it.querySelector('[data-jump]');
      if (jumpBtn) {
        jumpBtn.onclick = () => {
          const rIdx = DATA.runs.findIndex(rn => rn.tag === p.runTag);
          if (rIdx >= 0) {
            state.mode = p.modeName;
            switchRunKeepingSelection(rIdx);
          }
        };
      }
      it.querySelector('[data-del]').onclick = () => {
        const targetEntry = state.feedback.notes[p.key];
        if (targetEntry && Array.isArray(targetEntry.boxes)) {
          targetEntry.boxes.splice(p.boxIdx, 1);
          scheduleSave();
          renderAll();
        }
      };
      els.pinList.appendChild(it);
    });
  }

  function renderAll() {
    renderHeader();
    renderToolbar();
    renderMetrics();
    renderCanvas();
    renderFeedback();
    preloadSceneLayer(currentScene(), state.layer);
  }

  // Event bindings
  if (els.gridToggleAll) {
    els.gridToggleAll.onchange = () => {
      const s = currentScene();
      if (!s) return;
      if (els.gridToggleAll.checked) state.gridHidden.clear();
      else s.stages.forEach(st => state.gridHidden.add(st.profile));
      renderMetrics();
      renderCanvas();
    };
  }
  els.runSelect.onchange = () => {
    switchRunKeepingSelection(Number(els.runSelect.value));
    els.runSelect.blur();
  };
  els.compareSelect.onchange = () => {
    state.compareMode = els.compareSelect.value;
    els.compareSelect.blur();
    renderAll();
  };
  els.layerButtons.querySelectorAll('button').forEach(b => {
    b.onclick = () => { state.layer = b.dataset.layer; renderAll(); };
    b.onmouseenter = () => preloadSceneLayer(currentScene(), b.dataset.layer);
  });
  els.viewButtons.querySelectorAll('button').forEach(b => {
    b.onclick = () => { state.view = b.dataset.view; renderAll(); };
  });
  els.pinToggleBtn.onclick = () => {
    state.pinning = !state.pinning;
    if (state.pinning) state.hidePins = false;
    renderToolbar();
    renderCanvas();
  };
  if (els.hidePinsBtn) {
    els.hidePinsBtn.onclick = () => {
      state.hidePins = !state.hidePins;
      if (state.hidePins) state.pinning = false;
      closePinPopover();
      renderToolbar();
      activeSyncViewports.forEach(vp => positionViewportPins(vp));
    };
  }
  window.addEventListener('mousedown', () => closePinPopover());

  els.fbComment.oninput = () => {
    const k = fbKey(); if (!k) return;
    if (!state.feedback.notes[k]) state.feedback.notes[k] = { status: '', comment: '', boxes: [] };
    state.feedback.notes[k].comment = els.fbComment.value;
    scheduleSave();
  };

  window.addEventListener('keydown', (ev) => {
    if (ev.target.tagName === 'TEXTAREA' || ev.target.tagName === 'INPUT') return;
    const s = currentScene();
    if (!s) return;
    if (ev.key === 'ArrowUp' || ev.key === 'ArrowDown') {
      ev.preventDefault();
      if (ev.target && ev.target.tagName === 'SELECT') ev.target.blur();
      stepRun(ev.key === 'ArrowUp' ? -1 : 1);
    } else if (ev.key >= '1' && ev.key <= '9') {
      const idx = Number(ev.key) - 1;
      if (s.stages[idx]) { state.mode = s.stages[idx].profile; renderAll(); }
    } else if (ev.key === 'ArrowLeft' || ev.key === 'ArrowRight') {
      ev.preventDefault();
      const delta = ev.key === 'ArrowRight' ? 1 : -1;
      const len = s.stages.length;
      if (len > 0) {
        if (ev.shiftKey) {
          const cur = Math.max(0, s.stages.findIndex(st => st.profile === state.compareMode));
          state.compareMode = s.stages[(cur + delta + len) % len].profile;
        } else {
          const cur = Math.max(0, s.stages.findIndex(st => st.profile === state.mode));
          state.mode = s.stages[(cur + delta + len) % len].profile;
        }
        renderAll();
      }
    } else if (ev.key === 'p' || ev.key === 'P') {
      state.pinning = !state.pinning;
      if (state.pinning) state.hidePins = false;
      renderToolbar();
      renderCanvas();
    } else if (ev.key === 'h' || ev.key === 'H') {
      state.hidePins = !state.hidePins;
      if (state.hidePins) state.pinning = false;
      closePinPopover();
      renderToolbar();
      activeSyncViewports.forEach(vp => positionViewportPins(vp));
    } else if (ev.key === '0') {
      state.zoomScale = 1.0; state.panU = 0; state.panV = 0;
      applyAllSyncedTransforms();
    } else if (ev.key === ' ') {
      ev.preventDefault();
      const tmp = state.mode;
      state.mode = state.compareMode;
      state.compareMode = tmp;
      renderAll();
    }
  });
  window.addEventListener('resize', () => applyAllSyncedTransforms());

  renderAll();
  loadFeedback();
})();
</script>
</body>
</html>
'@

[System.IO.File]::WriteAllText((Join-Path $OutDir "index.html"), $html, (New-Object System.Text.UTF8Encoding($false)))
Write-Host ("Built clean RTXPT v2 viewer: {0} ({1} run(s))" -f (Join-Path $OutDir "index.html"), $runs.Count)

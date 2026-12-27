# Upload RTXPT v2 suite / oracle runs (and optional legacy feedback.json) to the hosted Next.js S3 Viewer.
param(
    [string]$ViewerUrl = "https://rtxpt.deployyy.app",

    [string]$ApiToken = $env:RTXPT_VIEWER_TOKEN,

    [string]$TmpRoot = "C:\Users\paale\Downloads\GTA.6.Recomp-InsaneRamZes\Game\.tmp",

    [string]$RunDir = "",

    [string]$RunTag = "",

    [string]$TagOverride = "",

    [int]$MaxRuns = 0,

    [switch]$ImportFeedback,

    [string]$FeedbackPath = "C:\Users\paale\Downloads\GTA.6.Recomp-InsaneRamZes\Game\.tmp\rtxpt-viewer\feedback.json",

    [string]$FeedbackAuthor = "Reviewer",

    [switch]$FailOnRegression,

    [switch]$RawPng,

    [switch]$NoLocalAvif,

    [switch]$Force
)

$ErrorActionPreference = "Stop"
$baseUrl = $ViewerUrl.TrimEnd('/')

$headers = @{}
if (-not [string]::IsNullOrWhiteSpace($ApiToken)) {
    $headers["Authorization"] = "Bearer $ApiToken"
}

$nodeExe = if (Test-Path "C:\Users\paale\.local\node\node.exe") {
    "C:\Users\paale\.local\node\node.exe"
} elseif (Get-Command node -ErrorAction SilentlyContinue) {
    (Get-Command node).Source
} else { "" }
$avifHelper = "C:\Users\paale\Downloads\GTA.6.Recomp-InsaneRamZes\rtxpt-viewer\scripts\to-avif.mjs"
$canLocalAvif = (-not $RawPng) -and (-not $NoLocalAvif) -and $nodeExe -and (Test-Path $avifHelper -PathType Leaf)

function Upload-AssetFile {
    param(
        [string]$Tag,
        [string]$Scene,
        [string]$FilePath
    )
    if (-not (Test-Path $FilePath -PathType Leaf)) { return "" }
    $leaf = Split-Path -Leaf $FilePath
    $ext = [System.IO.Path]::GetExtension($leaf).ToLowerInvariant()
    $uploadPath = $FilePath
    $uploadLeaf = $leaf
    $tempAvif = ""
    $rawQuery = if ($RawPng) { "&raw=1" } else { "" }

    if ($canLocalAvif -and $ext -in @(".png", ".jpg", ".jpeg", ".webp")) {
        $uploadLeaf = [System.IO.Path]::ChangeExtension($leaf, ".avif")
        $tempAvif = Join-Path $env:TEMP ("rtxpt_" + [Guid]::NewGuid().ToString("N") + ".avif")
        try {
            & $nodeExe $avifHelper $FilePath $tempAvif | Out-Null
            if ($LASTEXITCODE -eq 0 -and (Test-Path $tempAvif -PathType Leaf)) {
                $uploadPath = $tempAvif
                $ext = ".avif"
            } else {
                $uploadLeaf = $leaf
            }
        } catch {
            $uploadLeaf = $leaf
        }
    }

    $ct = switch ($ext) {
        ".avif" { "image/avif" }
        ".png"  { "image/png" }
        ".jpg"  { "image/jpeg" }
        ".jpeg" { "image/jpeg" }
        ".webp" { "image/webp" }
        default { "application/octet-stream" }
    }

    try {
        $skipFlag = if ($Force) { "0" } else { "1" }
        $uri = "$baseUrl/api/versions/$([Uri]::EscapeDataString($Tag))/assets?scene=$([Uri]::EscapeDataString($Scene))&file=$([Uri]::EscapeDataString($uploadLeaf))&skipIfExists=$skipFlag$rawQuery"
        $res = $null
        for ($attempt = 1; $attempt -le 3; $attempt++) {
            try {
                $res = Invoke-RestMethod -Method Put -Uri $uri -Headers $headers -InFile $uploadPath -ContentType $ct
                break
            } catch {
                if ($attempt -eq 3) { throw }
                Start-Sleep -Seconds (2 * $attempt)
            }
        }
        $status = if ($res.skipped) { "cached" } else { "uploaded" }
        $sizeInfo = if ($res.size) { " ($([math]::Round($res.size / 1024.0)) KB)" } else { "" }
        Write-Host ("  [{0}] {1}{2}" -f $status, $res.key, $sizeInfo)
        return [string]$res.key
    } finally {
        if ($tempAvif -and (Test-Path $tempAvif)) {
            Remove-Item -Force $tempAvif -ErrorAction SilentlyContinue
        }
    }
}

# Collect runs from explicit -RunDir or matching rtxpt-v2-suite-* / rtxpt-oracle-* under -TmpRoot
$suiteDirs = @()
if (-not [string]::IsNullOrWhiteSpace($RunDir)) {
    if (-not (Test-Path $RunDir -PathType Container)) {
        throw "RunDir not found: $RunDir"
    }
    $suiteDirs += Get-Item $RunDir
} elseif (-not [string]::IsNullOrWhiteSpace($RunTag)) {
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
    if ($MaxRuns -gt 0 -and $suiteDirs.Count -gt $MaxRuns) {
        $suiteDirs = $suiteDirs | Select-Object -First $MaxRuns
    }
}

Write-Host ("Found {0} run directory(ies) to upload to {1}" -f $suiteDirs.Count, $baseUrl)

foreach ($dir in $suiteDirs) {
    $isOracle = $dir.Name -like "rtxpt-oracle-*"
    $tag = if (-not [string]::IsNullOrWhiteSpace($TagOverride)) {
        $TagOverride
    } else {
        $t = $dir.Name -replace '^rtxpt-(v2-suite|oracle)-', ''
        if ($isOracle) { "oracle-$t" } else { $t }
    }
    $tag = $tag -replace '[^a-zA-Z0-9._-]', '-'

    Write-Host ("`n==> Processing run: {0} ({1})" -f $tag, $dir.Name)
    $scenes = @()

    $sceneDirs = Get-ChildItem -Path $dir.FullName -Directory | Where-Object { $_.Name -notlike "data-*" } | Sort-Object Name
    foreach ($scDir in $sceneDirs) {
        $sp = Join-Path $scDir.FullName "summary.json"
        $op = Join-Path $scDir.FullName "oracle_report.json"

        if (Test-Path $sp) {
            try {
                $s = Get-Content -Raw -Path $sp | ConvertFrom-Json
                if ([string]::IsNullOrWhiteSpace($RunTag) -and [string]::IsNullOrWhiteSpace($RunDir) -and -not ($s.PSObject.Properties.Name -contains "rebar_active")) {
                    continue
                }
                $stages = @()
                foreach ($st in $s.stages) {
                    $shotLeaf = if ($st.last_shot) { Split-Path -Leaf $st.last_shot } else { "" }
                    $finalKey = if ($shotLeaf) { Upload-AssetFile -Tag $tag -Scene $s.scene -FilePath (Join-Path $scDir.FullName $shotLeaf) } else { "" }
                    $flickerKey = if ($st.flicker_heatmap) { Upload-AssetFile -Tag $tag -Scene $s.scene -FilePath (Join-Path $scDir.FullName $st.flicker_heatmap) } else { "" }
                    $diffRefKey = if ($st.diff_ref_heatmap) { Upload-AssetFile -Tag $tag -Scene $s.scene -FilePath (Join-Path $scDir.FullName $st.diff_ref_heatmap) } else { "" }
                    $diffStockKey = if ($st.diff_stock_heatmap) { Upload-AssetFile -Tag $tag -Scene $s.scene -FilePath (Join-Path $scDir.FullName $st.diff_stock_heatmap) } else { "" }

                    $stages += [PSCustomObject]@{
                        profile = [string]$st.profile
                        fps = if ($null -ne $st.fps) { [double]$st.fps } else { $null }
                        avg_frame_ms = if ($null -ne $st.avg_frame_ms) { [double]$st.avg_frame_ms } else { $null }
                        mean_luma = if ($null -ne $st.mean_luma) { [double]$st.mean_luma } else { $null }
                        delta_luma_vs_ref = if ($null -ne $st.delta_luma_vs_ref) { [double]$st.delta_luma_vs_ref } else { $null }
                        mae_vs_ref = if ($null -ne $st.mae_vs_ref) { [double]$st.mae_vs_ref } else { $null }
                        rmse_vs_ref = if ($null -ne $st.rmse_vs_ref) { [double]$st.rmse_vs_ref } else { $null }
                        flicker_worst_abs_d = if ($null -ne $st.flicker_worst_abs_d) { [double]$st.flicker_worst_abs_d } else { $null }
                        flicker_p95 = if ($null -ne $st.flicker_p95) { [double]$st.flicker_p95 } else { $null }
                        flicker_pct_ge15 = if ($null -ne $st.flicker_pct_ge15) { [double]$st.flicker_pct_ge15 } else { $null }
                        final_key = $finalKey
                        flicker_key = $flickerKey
                        diff_ref_key = $diffRefKey
                        diff_stock_key = $diffStockKey
                    }
                }
                if ($stages.Count -eq 0) { continue }
                $renderStr = if ($s.render -is [Array]) { "$($s.render[0])x$($s.render[1])" } else { [string]$s.render }
                $upscaleStr = if ($s.upscale -is [Array]) { "$($s.upscale[0])x$($s.upscale[1])" } else { [string]$s.upscale }
                $sceneChecks = if ($s.PSObject.Properties.Name -contains "checks" -and $null -ne $s.checks) {
                    @($s.checks)
                } else {
                    @()
                }
                $scenes += [PSCustomObject]@{
                    scene = [string]$s.scene
                    captured_at = if ($s.captured_at) { [string]$s.captured_at } else { $dir.LastWriteTime.ToUniversalTime().ToString("o") }
                    render = $renderStr
                    upscale = $upscaleStr
                    ref_burst_spp = if ($s.ref_burst_spp) { [int]$s.ref_burst_spp } else { 64 }
                    frozen_frame = [bool]$s.frozen_frame
                    dlss_rr_recorded = [bool]$s.dlss_rr_recorded
                    rebar_active = [bool]$s.rebar_active
                    rebar_way = if ($s.rebar_way) { [string]$s.rebar_way } else { "unknown" }
                    stages = $stages
                    checks = $sceneChecks
                }
            } catch {
                Write-Warning "Skipping $($scDir.FullName): $_"
            }
        } elseif ((Test-Path (Join-Path $scDir.FullName "shot_neeat.png")) -or (Test-Path (Join-Path $scDir.FullName "shot_stock.png"))) {
            try {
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
                    $fp = Join-Path $scDir.FullName $pair.f
                    if (Test-Path $fp) {
                        $key = Upload-AssetFile -Tag $tag -Scene $scDir.Name -FilePath $fp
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
                            final_key = $key
                            flicker_key = ""
                            diff_ref_key = ""
                            diff_stock_key = ""
                        }
                    }
                }
                if ($stages.Count -eq 0) { continue }
                $scenes += [PSCustomObject]@{
                    scene = $scDir.Name
                    captured_at = $scDir.LastWriteTime.ToUniversalTime().ToString("o")
                    render = "1920x1088"
                    upscale = "3840x2160"
                    ref_burst_spp = 64
                    frozen_frame = $false
                    dlss_rr_recorded = $dlssRr
                    rebar_active = $true
                    rebar_way = "oracle"
                    stages = $stages
                }
            } catch {
                Write-Warning "Skipping $($scDir.FullName): $_"
            }
        }
    }

    if ($scenes.Count -gt 0) {
        $manifest = [PSCustomObject]@{
            tag = $tag
            folder = $dir.Name
            title = $tag
            createdAt = $dir.CreationTimeUtc.ToString("o")
            updatedAt = $dir.LastWriteTimeUtc.ToString("o")
            scenes = $scenes
        }
        $json = $manifest | ConvertTo-Json -Depth 10
        $pubRes = Invoke-RestMethod -Method Post -Uri "$baseUrl/api/versions" -Headers $headers -Body ([System.Text.Encoding]::UTF8.GetBytes($json)) -ContentType "application/json; charset=utf-8"
        Write-Host ("  Published manifest for {0} ({1} scene(s), evaluated {2} pin(s))" -f $pubRes.run.tag, $scenes.Count, $pubRes.evaluatedPins)
        if ($pubRes.diffReport) {
            $dr = $pubRes.diffReport
            $prevLbl = if ($dr.prevTag) { $dr.prevTag } else { "(none)" }
            Write-Host ("  === UPLOAD DIFF REPORT vs {0} (overall pass={1}, regressedPins={2}, improvedPins={3}, failedChecks={4}) ===" -f $prevLbl, $dr.overall.pass, $dr.overall.totalRegressedPins, $dr.overall.totalImprovedPins, $dr.overall.totalFailedChecks)
            foreach ($dsc in $dr.scenes) {
                Write-Host ("  [Scene: {0} vs {1}] Checks: {2} PASS / {3} FAIL" -f $dsc.scene, $(if ($dsc.prevTag) { $dsc.prevTag } else { "none" }), $dsc.checks.passed, $dsc.checks.failed)
                if ($dsc.checks.newlyFailed.Count -gt 0) {
                    Write-Host ("    !! NEWLY FAILED CHECKS: {0}" -f ($dsc.checks.newlyFailed -join ", "))
                }
                if ($dsc.checks.newlyPassed.Count -gt 0) {
                    Write-Host ("    ++ NEWLY PASSED CHECKS: {0}" -f ($dsc.checks.newlyPassed -join ", "))
                }
                foreach ($sd in $dsc.stageDeltas) {
                    if ($sd.profile -in @("stock", "ultra-performance", "neeat", "reference")) {
                        $fD = if ($null -ne $sd.fpsDelta) { "{0:+#0.0;-#0.0;0.0}" -f $sd.fpsDelta } else { "—" }
                        $mD = if ($null -ne $sd.maeRefDelta) { "{0:+#0.0;-#0.0;0.0}" -f $sd.maeRefDelta } else { "—" }
                        $lD = if ($null -ne $sd.lumaDelta) { "{0:+#0.0;-#0.0;0.0}" -f $sd.lumaDelta } else { "—" }
                        Write-Host ("    stage {0,-18} fps={1} ({2}) maeRef={3} ({4}) luma={5} ({6})" -f $sd.profile, $sd.fps, $fD, $sd.maeRef, $mD, $sd.luma, $lD)
                    }
                }
                foreach ($pd in $dsc.pins) {
                    $pD = if ($null -ne $pd.deltaMaeStock) { "{0:+#0.0;-#0.0;0.0}" -f $pd.deltaMaeStock } else { "—" }
                    Write-Host ("    pin [{0,-9}] {1,-36} dStock={2} ({3}) dRef={4} vsApp={5}" -f $pd.verdict, $pd.label, $pd.maeStock, $pD, $pd.maeRef, $pd.maeApproved)
                }
            }
            if ($FailOnRegression -and (-not $dr.overall.pass)) {
                throw "Regression detected on upload $($pubRes.run.tag): regressedPins=$($dr.overall.totalRegressedPins), failedChecks=$($dr.overall.totalFailedChecks)"
            }
        }
    }
}

if ($ImportFeedback -and (Test-Path $FeedbackPath -PathType Leaf)) {
    Write-Host "`n==> Importing legacy feedback from $FeedbackPath..."
    $fbObj = Get-Content -Raw -Path $FeedbackPath | ConvertFrom-Json
    $fbObj | Add-Member -NotePropertyName "author" -NotePropertyValue $FeedbackAuthor -Force
    $fbJson = $fbObj | ConvertTo-Json -Depth 10
    $impRes = Invoke-RestMethod -Method Post -Uri "$baseUrl/api/feedback/import" -Headers $headers -Body ([System.Text.Encoding]::UTF8.GetBytes($fbJson)) -ContentType "application/json; charset=utf-8"
    Write-Host ("  Imported {0} pin(s) and {1} comment(s)" -f $impRes.importedPins, $impRes.importedComments)
}

Write-Host "`nDone! Open $baseUrl"

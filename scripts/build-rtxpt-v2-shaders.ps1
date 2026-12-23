# Compiles 100% unmodified upstream NVIDIA RTXPT v1.9.0 (`RTXPT-v2/`) shaders against our
# minimal RTXPT v2 HLSL bridge (`crates/darner-gpu/shaders/rtxpt-v2/`).
# Zero edits to `RTXPT-v2/`. Output DXIL containers land in `target/rtxpt-v2-shaders/`.
[CmdletBinding()]
param(
    [string]$RtxptDir = "",
    [string]$OutDir = "",
    [switch]$Dxr12
)

$ErrorActionPreference = "Stop"

$repoRoot  = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$bridgeDir = Join-Path $repoRoot "crates\darner-gpu\shaders\rtxpt-v2"

if ([string]::IsNullOrWhiteSpace($RtxptDir)) {
    if ($env:DARNER_RTXPT_V2_DIR -and (Test-Path $env:DARNER_RTXPT_V2_DIR)) {
        $RtxptDir = (Resolve-Path $env:DARNER_RTXPT_V2_DIR).Path
    } elseif (Test-Path (Join-Path $repoRoot "..\RTXPT-v2")) {
        $RtxptDir = (Resolve-Path (Join-Path $repoRoot "..\RTXPT-v2")).Path
    } else {
        throw "RTXPT-v2 directory not found. Place unmodified RTXPT-v2 next to Darner-rtxpt-v2."
    }
}

if ([string]::IsNullOrWhiteSpace($OutDir)) {
    $OutDir = Join-Path $repoRoot $(if ($Dxr12) { "target\rtxpt-v2-shaders-dxr12" } else { "target\rtxpt-v2-shaders" })
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

# Locate Windows SDK x64 dxc.exe
$dxc = $null
if ($env:DXC -and (Test-Path $env:DXC)) {
    $dxc = $env:DXC
} else {
    $kitRoot = "C:\Program Files (x86)\Windows Kits\10\bin"
    if (Test-Path $kitRoot) {
        $found = Get-ChildItem -Path $kitRoot -Directory | Sort-Object Name -Descending | ForEach-Object {
            Join-Path $_.FullName "x64\dxc.exe"
        } | Where-Object { Test-Path $_ } | Select-Object -First 1
        if ($found) { $dxc = $found }
    }
}
if (-not $dxc) {
    $cmd = Get-Command dxc.exe -ErrorAction SilentlyContinue
    if ($cmd) { $dxc = $cmd.Source }
}
if (-not $dxc) { throw "dxc.exe not found." }

Write-Host "DXC:    $dxc"
Write-Host "RTXPT:  $RtxptDir"
Write-Host "Bridge: $bridgeDir"
Write-Host "OutDir: $OutDir"

$includes = @(
    "-I", $bridgeDir,
    "-I", (Join-Path $RtxptDir "Rtxpt\Shaders"),
    "-I", (Join-Path $RtxptDir "Rtxpt"),
    "-I", (Join-Path $RtxptDir "External\SHARC\include")
)

$commonFlags = @(
    "-HV", "2021",
    "-Zpr",
    "-enable-16bit-types",
    "-all_resources_bound",
    "-O3",
    "-Qstrip_reflect",
    "-Qstrip_debug",
    "-Wno-macro-redefined",
    "-DTARGET_D3D12=1",
    "-DENABLE_DEBUG_VIZUALISATIONS=0",
    "-DRTXPT_SHADER_DEBUG=0",
    "-DPT_NEE_ENABLED=1",
    "-DRTXPT_NEE_FULL_SAMPLE_COUNT=1",
    "-DRTXPT_FIREFLY_FILTER=1",
    "-DRTXPT_ENABLE_LOW_DISCREPANCY_SAMPLER_FOR_BSDF=1",
    "-DRTXPT_LP_TYPES_USE_16BIT_PRECISION=1",
    "-DPT_USE_RESTIR_DI=0",
    "-DPT_USE_RESTIR_GI=0",
    "-DRTXPT_NESTED_DIELECTRICS_QUALITY=1",
    "-DRTXPT_USE_APPROXIMATE_MIS=0",
    "-DActiveBSDF=StandardBSDF",
    "-DRTXPT_PIPELINE_PERMUTATION_NAME=DarnerV2",
    "-DRTXPT_MATERIAL_PERMUTATION_NAME=Standard"
)

$libProfile = if ($Dxr12) { "lib_6_9" } else { "lib_6_6" }
[string[]]$libExtra = if ($Dxr12) {
    @("-enable-payload-qualifiers", "-DUSE_DX_HIT_OBJECT_EXTENSION=1", "-DUSE_DX_MAYBE_REORDER_THREADS=1", "-DDARNER_DXR12_OMM=1")
} else {
    @("-enable-payload-qualifiers")
}

function Invoke-DxcBuild {
    param(
        [string]$Name,
        [string]$Source,
        [string]$Profile,
        [string]$Entry,
        [string[]]$ExtraDefines,
        [string[]]$OverrideIncludes = @()
    )
    $outPath = Join-Path $OutDir "$Name.dxil"
    $tmpPath = Join-Path $OutDir "$Name.dxil.tmp"
    $args = @()
    if ($OverrideIncludes.Count -gt 0) { $args += $OverrideIncludes } else { $args += $includes }
    $args += $commonFlags
    $args += @("-T", $Profile)
    if ($Entry) { $args += @("-E", $Entry) }
    $args += $ExtraDefines
    $args += @("-Fo", $tmpPath, $Source)

    Write-Host -NoNewline "  Building $Name ($Profile)... "
    $sw = [System.Diagnostics.Stopwatch]::StartNew()
    $prevPref = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    $output = & $dxc @args 2>&1
    $exitCode = $LASTEXITCODE
    $ErrorActionPreference = $prevPref
    $sw.Stop()
    if ($exitCode -ne 0) {
        if (Test-Path $tmpPath) { Remove-Item -Force $tmpPath -ErrorAction SilentlyContinue }
        Write-Host "FAILED ($($sw.ElapsedMilliseconds) ms)"
        $output | ForEach-Object { Write-Host $_ }
        throw "DXC failed on $Name"
    }
    Move-Item -Force -Path $tmpPath -Destination $outPath
    $size = (Get-Item $outPath).Length
    Write-Host "OK ($size bytes, $($sw.ElapsedMilliseconds) ms)"
}

$raygenSrc = Join-Path $bridgeDir "V2RayGen.hlsl"
$hitSrc    = Join-Path $bridgeDir "V2ClosestHit.hlsl"
$sharcRes  = Join-Path $RtxptDir "Rtxpt\Shaders\Libraries\SHaRC\SharcResolve.hlsl"
$envImpSrc = Join-Path $RtxptDir "Rtxpt\Lighting\Distant\EnvMapImportanceSamplingBaker.hlsl"
$dgbSrc    = Join-Path $bridgeDir "V2GuidesBaker.hlsl"
$skySrc    = Join-Path $bridgeDir "V2SkyHandoff.hlsl"
$sssSrc    = Join-Path $bridgeDir "V2SkinSss.hlsl"
$waterSrc  = Join-Path $bridgeDir "V2WaterRefl.hlsl"
$refAccSrc = Join-Path $bridgeDir "V2RefAccum.hlsl"
$ommSrc    = Join-Path $bridgeDir "V2BakeOmm.hlsl"
$envMipSrc = Join-Path $bridgeDir "V2EnvMipDownsample.hlsl"
$subCmpSrc = Join-Path $bridgeDir "V2SubSamplingCompaction.hlsl"
$rtxdiSrc  = Join-Path $bridgeDir "V2RtxdiPass.hlsl"
$ptSrc     = Join-Path $bridgeDir "V2RestirPtPass.hlsl"
$lbSrc     = Join-Path $RtxptDir "Rtxpt\Shaders\Libraries\LightsBaker\LightsBaker.hlsl"
$lbWrapSrc = Join-Path $bridgeDir "V2LightsBaker.hlsl"
$rtxptV1Dir = Join-Path (Split-Path $RtxptDir -Parent) "RTXPT"
$rtxdiIncludes = @(
    "-I", (Join-Path $rtxptV1Dir "Rtxpt"),
    "-I", (Join-Path $rtxptV1Dir "External\Rtxdi\Include"),
    "-I", (Join-Path $rtxptV1Dir "External\donut\include")
)

# 1. Reference Path Tracer (unbiased oracle)
Invoke-DxcBuild -Name "rtxpt_reference_rgs" -Source $raygenSrc -Profile $libProfile -Entry "" -ExtraDefines (
    $libExtra + @("-DPATH_TRACER_MODE=0", "-DPT_ENABLE_RUSSIAN_ROULETTE=1", "-DRTXPT_SHARC_TRAIN=0", "-DRTXPT_SHARC_CONSUME=0")
)
Invoke-DxcBuild -Name "rtxpt_reference_chs" -Source $hitSrc -Profile $libProfile -Entry "" -ExtraDefines (
    $libExtra + @("-DPATH_TRACER_MODE=0", "-DPT_ENABLE_RUSSIAN_ROULETTE=1", "-DRTXPT_SHARC_TRAIN=0", "-DRTXPT_SHARC_CONSUME=0")
)

# 2. Denoising Layers Build (primary/PSR V-buffer + 3-layer decomposition)
Invoke-DxcBuild -Name "rtxpt_build_layers_rgs" -Source $raygenSrc -Profile $libProfile -Entry "" -ExtraDefines (
    $libExtra + @("-DPATH_TRACER_MODE=1", "-DRTXPT_SHARC_TRAIN=0", "-DRTXPT_SHARC_CONSUME=0")
)
Invoke-DxcBuild -Name "rtxpt_build_layers_chs" -Source $hitSrc -Profile $libProfile -Entry "" -ExtraDefines (
    $libExtra + @("-DPATH_TRACER_MODE=1", "-DRTXPT_SHARC_TRAIN=0", "-DRTXPT_SHARC_CONSUME=0")
)

# 3. Denoising Layers Fill (1 spp full + official SobolBlock 3/4, 1/2, 1/4 + StochasticCompacted, SHaRC consuming)
# Official NVIDIA real-time setting (`RTXPT_USE_APPROXIMATE_MIS=1` per `SampleUI.cpp` Perf/Balanced/Quality):
# avoids 1024x1024 `t_EnvLookupMap` quadtree lookup + proxy-counter read on every BSDF miss & hit while keeping
# Reference (`PATH_TRACER_MODE=0`) at exact `RTXPT_USE_APPROXIMATE_MIS=0`.
Invoke-DxcBuild -Name "rtxpt_fill_rgs" -Source $raygenSrc -Profile $libProfile -Entry "" -ExtraDefines (
    $libExtra + @("-DPATH_TRACER_MODE=2", "-DPT_ENABLE_RUSSIAN_ROULETTE=1", "-DRTXPT_SHARC_TRAIN=0", "-DRTXPT_SHARC_CONSUME=1", "-DRTXPT_USE_APPROXIMATE_MIS=1")
)
Invoke-DxcBuild -Name "rtxpt_fill_3q_rgs" -Source $raygenSrc -Profile $libProfile -Entry "" -ExtraDefines (
    $libExtra + @("-DPATH_TRACER_MODE=2", "-DPT_ENABLE_RUSSIAN_ROULETTE=1", "-DRTXPT_SHARC_TRAIN=0", "-DRTXPT_SHARC_CONSUME=1", "-DRTXPT_USE_APPROXIMATE_MIS=1", "-DRTXPT_SUB_SAMPLING_SCALE_X=2", "-DRTXPT_SUB_SAMPLING_SCALE_Y=2", "-DRTXPT_SUB_SAMPLING_RATE_NUM=3", "-DRTXPT_SUB_SAMPLING_PATTERN=3", "-DRTXPT_SUB_SAMPLING_BLOCK_SIZE=8")
)
Invoke-DxcBuild -Name "rtxpt_fill_half_rgs" -Source $raygenSrc -Profile $libProfile -Entry "" -ExtraDefines (
    $libExtra + @("-DPATH_TRACER_MODE=2", "-DPT_ENABLE_RUSSIAN_ROULETTE=1", "-DRTXPT_SHARC_TRAIN=0", "-DRTXPT_SHARC_CONSUME=1", "-DRTXPT_USE_APPROXIMATE_MIS=1", "-DRTXPT_SUB_SAMPLING_SCALE_X=2", "-DRTXPT_SUB_SAMPLING_SCALE_Y=1", "-DRTXPT_SUB_SAMPLING_RATE_NUM=1", "-DRTXPT_SUB_SAMPLING_PATTERN=3", "-DRTXPT_SUB_SAMPLING_BLOCK_SIZE=8")
)
Invoke-DxcBuild -Name "rtxpt_fill_quarter_rgs" -Source $raygenSrc -Profile $libProfile -Entry "" -ExtraDefines (
    $libExtra + @("-DPATH_TRACER_MODE=2", "-DPT_ENABLE_RUSSIAN_ROULETTE=1", "-DRTXPT_SHARC_TRAIN=0", "-DRTXPT_SHARC_CONSUME=1", "-DRTXPT_USE_APPROXIMATE_MIS=1", "-DRTXPT_SUB_SAMPLING_SCALE_X=2", "-DRTXPT_SUB_SAMPLING_SCALE_Y=2", "-DRTXPT_SUB_SAMPLING_RATE_NUM=1", "-DRTXPT_SUB_SAMPLING_PATTERN=3", "-DRTXPT_SUB_SAMPLING_BLOCK_SIZE=8")
)
Invoke-DxcBuild -Name "rtxpt_fill_chs" -Source $hitSrc -Profile $libProfile -Entry "" -ExtraDefines (
    $libExtra + @("-DPATH_TRACER_MODE=2", "-DPT_ENABLE_RUSSIAN_ROULETTE=1", "-DRTXPT_SHARC_TRAIN=0", "-DRTXPT_SHARC_CONSUME=1", "-DRTXPT_USE_APPROXIMATE_MIS=1")
)
Invoke-DxcBuild -Name "rtxpt_subsampling_compact" -Source $subCmpSrc -Profile "cs_6_6" -Entry "main" -ExtraDefines @("-DPATH_TRACER_MODE=2")

# 3b. Denoising Layers Fill variants with official upstream RTXDI ReSTIR DI / GI
Invoke-DxcBuild -Name "rtxpt_fill_restir_di_rgs" -Source $raygenSrc -Profile $libProfile -Entry "" -ExtraDefines (
    $libExtra + @("-DPATH_TRACER_MODE=2", "-DPT_ENABLE_RUSSIAN_ROULETTE=1", "-DRTXPT_SHARC_TRAIN=0", "-DRTXPT_SHARC_CONSUME=1", "-DRTXPT_USE_APPROXIMATE_MIS=1", "-DPT_USE_RESTIR_DI=1", "-DPT_USE_RESTIR_GI=0")
)
Invoke-DxcBuild -Name "rtxpt_fill_restir_di_chs" -Source $hitSrc -Profile $libProfile -Entry "" -ExtraDefines (
    $libExtra + @("-DPATH_TRACER_MODE=2", "-DPT_ENABLE_RUSSIAN_ROULETTE=1", "-DRTXPT_SHARC_TRAIN=0", "-DRTXPT_SHARC_CONSUME=1", "-DRTXPT_USE_APPROXIMATE_MIS=1", "-DPT_USE_RESTIR_DI=1", "-DPT_USE_RESTIR_GI=0")
)
Invoke-DxcBuild -Name "rtxpt_fill_restir_gi_rgs" -Source $raygenSrc -Profile $libProfile -Entry "" -ExtraDefines (
    $libExtra + @("-DPATH_TRACER_MODE=2", "-DPT_ENABLE_RUSSIAN_ROULETTE=1", "-DRTXPT_SHARC_TRAIN=0", "-DRTXPT_SHARC_CONSUME=1", "-DRTXPT_USE_APPROXIMATE_MIS=1", "-DPT_USE_RESTIR_DI=0", "-DPT_USE_RESTIR_GI=1")
)
Invoke-DxcBuild -Name "rtxpt_fill_restir_gi_chs" -Source $hitSrc -Profile $libProfile -Entry "" -ExtraDefines (
    $libExtra + @("-DPATH_TRACER_MODE=2", "-DPT_ENABLE_RUSSIAN_ROULETTE=1", "-DRTXPT_SHARC_TRAIN=0", "-DRTXPT_SHARC_CONSUME=1", "-DRTXPT_USE_APPROXIMATE_MIS=1", "-DPT_USE_RESTIR_DI=0", "-DPT_USE_RESTIR_GI=1")
)
Invoke-DxcBuild -Name "rtxpt_fill_restir_digi_rgs" -Source $raygenSrc -Profile $libProfile -Entry "" -ExtraDefines (
    $libExtra + @("-DPATH_TRACER_MODE=2", "-DPT_ENABLE_RUSSIAN_ROULETTE=1", "-DRTXPT_SHARC_TRAIN=0", "-DRTXPT_SHARC_CONSUME=1", "-DRTXPT_USE_APPROXIMATE_MIS=1", "-DPT_USE_RESTIR_DI=1", "-DPT_USE_RESTIR_GI=1")
)
Invoke-DxcBuild -Name "rtxpt_fill_restir_digi_chs" -Source $hitSrc -Profile $libProfile -Entry "" -ExtraDefines (
    $libExtra + @("-DPATH_TRACER_MODE=2", "-DPT_ENABLE_RUSSIAN_ROULETTE=1", "-DRTXPT_SHARC_TRAIN=0", "-DRTXPT_SHARC_CONSUME=1", "-DRTXPT_USE_APPROXIMATE_MIS=1", "-DPT_USE_RESTIR_DI=1", "-DPT_USE_RESTIR_GI=1")
)

# 4. SHaRC Update (sub-sampled radiance cache training, 6x6 grid + Approx MIS) + Resolve
Invoke-DxcBuild -Name "rtxpt_sharc_train_rgs" -Source $raygenSrc -Profile $libProfile -Entry "" -ExtraDefines (
    $libExtra + @("-DPATH_TRACER_MODE=0", "-DPT_ENABLE_RUSSIAN_ROULETTE=0", "-DRTXPT_SHARC_TRAIN=1", "-DRTXPT_SHARC_CONSUME=0", "-DRTXPT_USE_APPROXIMATE_MIS=1", "-DRTXPT_SKIP_STANDARD_OUTPUTS=1", "-DRTXPT_SKIP_NEEAT_FEEDBACK=1", "-DRTXPT_SUB_SAMPLING_SCALE_X=6", "-DRTXPT_SUB_SAMPLING_SCALE_Y=6", "-DRTXPT_SUB_SAMPLING_RATE_NUM=1")
)
Invoke-DxcBuild -Name "rtxpt_sharc_train_chs" -Source $hitSrc -Profile $libProfile -Entry "" -ExtraDefines (
    $libExtra + @("-DPATH_TRACER_MODE=0", "-DPT_ENABLE_RUSSIAN_ROULETTE=0", "-DRTXPT_SHARC_TRAIN=1", "-DRTXPT_SHARC_CONSUME=0", "-DRTXPT_USE_APPROXIMATE_MIS=1", "-DRTXPT_SKIP_STANDARD_OUTPUTS=1", "-DRTXPT_SKIP_NEEAT_FEEDBACK=1")
)
Invoke-DxcBuild -Name "rtxpt_sharc_resolve" -Source $sharcRes -Profile "cs_6_6" -Entry "main" -ExtraDefines @()

# 5. Environment Map Importance Map Baker + Mip Pyramid Downsample
Invoke-DxcBuild -Name "rtxpt_envmap_importance" -Source $envImpSrc -Profile "cs_6_6" -Entry "BuildMIPDescentImportanceMapCS" -ExtraDefines @()
Invoke-DxcBuild -Name "rtxpt_v2_env_mip_downsample" -Source $envMipSrc -Profile "cs_6_6" -Entry "main" -ExtraDefines @()

# 6. Official NVIDIA DLSS-RR Guide Preparation (`DenoiseSpecHitT` + `PrepareDLSSRRGuides`)
Invoke-DxcBuild -Name "rtxpt_denoise_spechitt" -Source $dgbSrc -Profile "cs_6_6" -Entry "DenoiseSpecHitT" -ExtraDefines @("-DPATH_TRACER_MODE=2")
Invoke-DxcBuild -Name "rtxpt_prepare_rr_guides" -Source $dgbSrc -Profile "cs_6_6" -Entry "PrepareDLSSRRGuides" -ExtraDefines @("-DPATH_TRACER_MODE=2")

# 7. Clean Sky / Distant Horizon / Water Handoff + Native HDR Exposure Sync + Path-Traced Water Reflections
$waterProfile = if ($Dxr12) { "cs_6_9" } else { "cs_6_6" }
[string[]]$waterExtra = if ($Dxr12) {
    @("-DPATH_TRACER_MODE=2", "-DDARNER_DXR12_OMM=1")
} else {
    @("-DPATH_TRACER_MODE=2", "-DDARNER_DXR12_OMM=0")
}
Invoke-DxcBuild -Name "rtxpt_v2_sky_handoff" -Source $skySrc -Profile $waterProfile -Entry "V2SkyHandoffCS" -ExtraDefines $waterExtra
Invoke-DxcBuild -Name "rtxpt_v2_skin_sss_prefilter" -Source $sssSrc -Profile "cs_6_6" -Entry "V2SkinSssPrefilterCS" -ExtraDefines @("-DPATH_TRACER_MODE=2")
Invoke-DxcBuild -Name "rtxpt_v2_skin_sss_resolve" -Source $sssSrc -Profile "cs_6_6" -Entry "V2SkinSssResolveCS" -ExtraDefines @("-DPATH_TRACER_MODE=2")
Invoke-DxcBuild -Name "rtxpt_v2_sync_hdr" -Source $skySrc -Profile "cs_6_6" -Entry "V2SyncNativeHdrCS" -ExtraDefines @("-DPATH_TRACER_MODE=2")
Invoke-DxcBuild -Name "rtxpt_v2_water_refl" -Source $waterSrc -Profile $waterProfile -Entry "V2WaterReflCS" -ExtraDefines $waterExtra
Invoke-DxcBuild -Name "rtxpt_v2_ref_accum" -Source $refAccSrc -Profile "cs_6_6" -Entry "main" -ExtraDefines @()

# 8. DXR 1.2 Hardware Opacity Micromap (OMM) GPU Baker
Invoke-DxcBuild -Name "rtxpt_v2_bake_omm" -Source $ommSrc -Profile "cs_6_6" -Entry "main" -ExtraDefines @()

# 9. Official Upstream NVIDIA NEE-AT LightsBaker (20 compute passes from unmodified RTXPT-v2 LightsBaker.hlsl)
$lbPasses = @(
    @("lb_reset_proxy_counters",     "ResetLightProxyCounters"),
    @("lb_reset_past_to_current",    "ResetPastToCurrentHistory"),
    @("lb_env_subdivide_base",       "EnvLightsSubdivideBase"),
    @("lb_env_backup_past",          "EnvLightsBackupPast"),
    @("lb_env_subdivide_boost",      "EnvLightsSubdivideBoost"),
    @("lb_env_fill_lookup",          "EnvLightsFillLookupMap"),
    @("lb_env_map_past_to_current",  "EnvLightsMapPastToCurrent"),
    @("lb_compute_weights",          "ComputeWeights"),
    @("lb_prefilter_a",              "ProcessFeedbackHistoryPreFilterA"),
    @("lb_prefilter_b",              "ProcessFeedbackHistoryPreFilterB"),
    @("lb_feedback_p0",              "ProcessFeedbackHistoryP0"),
    @("lb_compute_proxy_counts",     "ComputeProxyCounts"),
    @("lb_compute_proxy_offsets",    "ComputeProxyBaselineOffsets"),
    @("lb_create_proxy_jobs",        "CreateProxyJobs"),
    @("lb_execute_proxy_jobs",       "ExecuteProxyJobs"),
    @("lb_feedback_p1a",             "ProcessFeedbackHistoryP1a"),
    @("lb_feedback_p1b",             "ProcessFeedbackHistoryP1b"),
    @("lb_feedback_p2",              "ProcessFeedbackHistoryP2"),
    @("lb_feedback_p3",              "ProcessFeedbackHistoryP3"),
    @("lb_clear_feedback",           "ClearFeedbackHistory")
)
foreach ($p in $lbPasses) {
    $srcFile = if ($p[0] -eq "lb_compute_weights") { $lbWrapSrc } else { $lbSrc }
    Invoke-DxcBuild -Name $p[0] -Source $srcFile -Profile "cs_6_6" -Entry $p[1] -ExtraDefines @("-DNEEAT_QUALITY_PRESET=0")
}

# 10. Official Upstream NVIDIA RTXDI (ReSTIR DI + ReSTIR GI + FusedDIGIFinalShading)
$rtxdiOverrideInc = @(
    "-I", $bridgeDir,
    "-I", (Join-Path $RtxptDir "Rtxpt\Shaders"),
    "-I", (Join-Path $rtxptV1Dir "Rtxpt"),
    "-I", (Join-Path $rtxptV1Dir "External\Rtxdi\Include"),
    "-I", (Join-Path $rtxptV1Dir "External\donut\include"),
    "-I", (Join-Path $RtxptDir "External\SHARC\include")
)
$rtxdiProfile = if ($Dxr12) { "cs_6_9" } else { "cs_6_6" }
[string[]]$rtxdiExtra = if ($Dxr12) {
    @("-Wno-macro-redefined", "-DPATH_TRACER_MODE=2", "-DPT_USE_RESTIR_DI=1", "-DPT_USE_RESTIR_GI=1", "-DDARNER_DXR12_OMM=1")
} else {
    @("-Wno-macro-redefined", "-DPATH_TRACER_MODE=2", "-DPT_USE_RESTIR_DI=1", "-DPT_USE_RESTIR_GI=1", "-DRAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS=0")
}
$rtxdiPasses = @(
    @("rtxdi_presample_lights",  "0"),
    @("rtxdi_presample_env",     "1"),
    @("rtxdi_di_initial",        "2"),
    @("rtxdi_di_temporal",       "3"),
    @("rtxdi_di_spatial",        "4"),
    @("rtxdi_di_final",          "5"),
    @("rtxdi_gi_temporal",       "6"),
    @("rtxdi_gi_spatial",        "7"),
    @("rtxdi_gi_final",          "8"),
    @("rtxdi_fused_digi_final",  "9")
)
foreach ($p in $rtxdiPasses) {
    Invoke-DxcBuild -Name $p[0] -Source $rtxdiSrc -Profile $rtxdiProfile -Entry "main" -OverrideIncludes $rtxdiOverrideInc -ExtraDefines ($rtxdiExtra + @("-DDARNER_RTXDI_STAGE=$($p[1])"))
}

# 11. Official Upstream NVIDIA RTXDI ReSTIR PT Enhanced (Footprint Reconnection + Duplication History Reduction + Hybrid Shift)
$ptPasses = @(
    @("rtxdi_pt_initial",     "0"),
    @("rtxdi_pt_duplication", "1"),
    @("rtxdi_pt_temporal",    "2"),
    @("rtxdi_pt_spatial",     "3"),
    @("rtxdi_pt_final",       "4")
)
foreach ($p in $ptPasses) {
    Invoke-DxcBuild -Name $p[0] -Source $ptSrc -Profile $rtxdiProfile -Entry "main" -OverrideIncludes $rtxdiOverrideInc -ExtraDefines ($rtxdiExtra + @("-DDARNER_PT_STAGE=$($p[1])"))
}

$stampPath = Join-Path $OutDir "reload.stamp"
[System.IO.File]::WriteAllText($stampPath, [DateTime]::UtcNow.ToString("O"))
Write-Host "All 62 RTXPT v2 shaders built cleanly into $OutDir (hot-reload stamp updated)"

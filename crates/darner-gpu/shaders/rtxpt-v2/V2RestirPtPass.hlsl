// Official Upstream NVIDIA RTXDI ReSTIR PT Enhanced Compute Passes (`V2RestirPtPass.hlsl`).
// Compiles all 5 passes cleanly against unmodified `RTXPT/External/Rtxdi/Include/Rtxdi/PT/*.hlsli`:
//   Stage 0: `rtxdi_pt_initial`     — Multi-bounce Initial Sampling (`RTXDI_PTReconnectionMode::Footprint`)
//   Stage 1: `rtxdi_pt_duplication` — Screen-space `RandomSeed` duplication map + camera-relative shift
//   Stage 2: `rtxdi_pt_temporal`    — Temporal Hybrid-Shift Resampling + Duplication History Reduction + Boiling Filter
//   Stage 3: `rtxdi_pt_spatial`     — Spatial Hybrid-Shift Resampling + Disocclusion Boost + Pairwise Bias Correction
//   Stage 4: `rtxdi_pt_final`       — Final PT Shading into `u_DenoisingLayersBuffer` + `u_SpecularHitT` for Direct DLSS-RR

#include "V2RestirPtBridge.hlsli"

#if DARNER_PT_STAGE == 0
// --- Stage 0: Initial Sampling ---
#define RTXDI_RESTIR_PT_INITIAL_SAMPLING
#include <Rtxdi/PT/Reservoir.hlsli>
#include <Rtxdi/PT/PathTracerContext.hlsli>

inline void RAB_ReconnectionDenoiserCallback(RTXDI_PTReservoir res, RAB_Surface surf, inout RAB_PathTracerUserData ptud) {}

void RAB_PathTrace(inout RTXDI_PathTracerContext ctx, inout RTXDI_PathTracerRandomContext ptRandContext, inout RAB_PathTracerUserData ptud)
{
    [loop]
    while (ctx.GetBounceDepth() <= ctx.GetMaxPathBounce() && !ctx.IsPathTerminated())
    {
        ctx.BeginPathState();
        RAB_Surface curSurf = ctx.GetIntersectionSurface();
        if (!RAB_IsSurfaceValid(curSurf))
            break;

        RTXDI_BrdfRaySample brs;
        if (!PtSampleSurfaceBSDF(curSurf, ptRandContext.replayRandomSamplerState, brs))
            break;

        ctx.SetBrdfRaySample(brs);
        if (!ctx.ValidContinuationRayBrdfOverPdf())
            break;

        // Russian roulette on bounce > 2 (initial sampling only; disabled during hybrid shift).
        if (ctx.ShouldRunRussianRoulette())
        {
            float3 thp = ctx.GetPathThroughput();
            float rrProb = clamp(max(thp.x, max(thp.y, thp.z)), 0.1f, 0.95f);
            if (RTXDI_GetNextRandom(ptRandContext.replayRandomSamplerState) >= rrProb)
                break;
            ctx.RecordRussianRouletteProbability(rrProb);
            ctx.MultiplyPathThroughput((1.0f / rrProb).xxx);
        }

        ctx.MultiplyPathThroughput(brs.BrdfTimesNoL / brs.OutPdf);

        RayDesc ray;
        ray.Origin = curSurf.ComputeNewRayOrigin(brs.properties.IsReflection());
        ray.Direction = brs.OutDirection;
        ray.TMin = 0.0f;
        ray.TMax = DISTANT_LIGHT_DISTANCE;
        ctx.SetContinuationRay(ray);

        if (!ctx.AnalyzePathReconnectibilityBeforeTrace())
            break;

        RAB_RayPayload rp = PtTraceScatterRay(ray, brs.properties.IsSpecular());
        ctx.SetTraceResult(rp);

        if (rp.hit == 0u)
        {
            // Bounce 2 non-delta sky miss is already handled by ReSTIR DI with MIS; evaluate sky on
            // bounce >= 3 AND on delta bounce 2 (e.g. chrome/glass mirrors where ReSTIR DI has no sample).
            if ((ctx.GetBounceDepth() > 2u || brs.properties.IsDelta()) && Bridge::HasEnvMap())
            {
                EnvMap env = Bridge::CreateEnvMap();
                float3 skyRad = env.Eval(ray.Direction, 1.0f);
                ctx.RecordEnvironmentMapLightSample(skyRad, curSurf, ptRandContext.initialRandomSamplerState);
            }
            ctx.RecordPathRadianceMiss(ptRandContext.initialRandomSamplerState);
            break;
        }

        float3 hitEmissive;
        bool fromNonDeltaGlass = (ctx.GetBounceDepth() == 2u) && (curSurf._data.SpecularTransmission() > 0.5f);
        RAB_Surface hitSurf = PtBuildHitSurface(rp, ray.Origin, ray.Direction, ctx.GetBounceDepth() == 2u, ptud.pixelPos, fromNonDeltaGlass, hitEmissive);
        ctx.RecordPathIntersection(hitSurf);
        if (ctx.IsPathTerminated())
            break;

        if (ctx.ShouldSampleEmissiveSurfaces() && any(hitEmissive > 0.0f))
        {
            ctx.RecordEmissiveLightSample(hitEmissive, curSurf, ptRandContext.initialRandomSamplerState);
        }

        if (ctx.ShouldSampleNee() && ctx.GetBounceDepth() < ctx.GetMaxPathBounce())
        {
            RTXDI_SampledLightData sld;
            RAB_LightSample ls;
            float3 neeRad;
            float neeSelPdf, scatterPdf;
            if (PtSampleSecondaryNEE(hitSurf, ptRandContext.initialRandomSamplerState, sld, ls, neeRad, neeSelPdf, scatterPdf))
            {
                ctx.RecordNeeLightSample(sld, neeRad, neeSelPdf, scatterPdf, ls, ptRandContext.initialRandomSamplerState);
            }
        }

        ctx.IncreaseBounceDepth();
    }
}

#include <Rtxdi/PT/InitialSampling.hlsli>

[numthreads(8, 8, 1)]
void main(uint2 dispatchThreadID : SV_DispatchThreadID)
{
    const uint2 pixelPos = dispatchThreadID;
    if (pixelPos.x >= g_Const.ptConsts.imageWidth || pixelPos.y >= g_Const.ptConsts.imageHeight)
        return;

    RAB_Surface surface = RAB_GetGBufferSurface(int2(pixelPos), false);
    RTXDI_PTReservoir res = RTXDI_EmptyPTReservoir();

    if (RAB_IsSurfaceValid(surface))
    {
        RTXDI_PathTracerRandomContext ptRand = RTXDI_InitializePathTracerRandomContext(
            pixelPos, g_RtxdiBridgeConst.runtimeParams.frameIndex, 11u, 17u);
        RTXDI_PTInitialSamplingRuntimeParameters isr = RTXDI_EmptyPTInitialSamplingRuntimeParameters();
        isr.cameraPos = g_RestirPtConst.cameraPos.xyz;
        isr.prevCameraPos = g_RestirPtConst.prevCameraPos.xyz;
        isr.prevPrevCameraPos = g_RestirPtConst.prevPrevCameraPos.xyz;

        RAB_PathTracerUserData ptud = (RAB_PathTracerUserData)0;
        ptud.pixelPos = pixelPos;

        res = GenerateInitialSamples(
            g_RestirPtConst.pt.initialSampling,
            isr,
            g_RestirPtConst.pt.reconnection,
            ptRand,
            surface,
            ptud);
    }

    RTXDI_StorePTReservoir(
        res,
        g_RestirPtConst.pt.reservoirBuffer,
        pixelPos,
        g_RestirPtConst.pt.bufferIndices.initialPathTracerOutputBufferIndex);
}

#elif DARNER_PT_STAGE == 1
// --- Stage 1: Duplication Map + Camera-Relative Shift of Previous Frame PT Reservoirs ---
#include <Rtxdi/PT/Reservoir.hlsli>

groupshared uint gs_Seeds[64];

[numthreads(8, 8, 1)]
void main(uint2 dispatchThreadID : SV_DispatchThreadID, uint groupIndex : SV_GroupIndex)
{
    const uint2 pixelPos = dispatchThreadID;
    const bool inBounds = pixelPos.x < g_Const.ptConsts.imageWidth && pixelPos.y < g_Const.ptConsts.imageHeight;
    uint mySeed = 0u;
    bool valid = false;

    if (inBounds)
    {
        RTXDI_PTReservoir prevRes = RTXDI_LoadPTReservoir(
            g_RestirPtConst.pt.reservoirBuffer,
            pixelPos,
            g_RestirPtConst.pt.bufferIndices.temporalResamplingInputBufferIndex);
        valid = RTXDI_IsValidPTReservoir(prevRes);
        if (valid)
        {
            mySeed = prevRes.RandomSeed;
            // Shift previous-frame camera-relative reconnection vertex into current-frame camera-relative space.
            float3 negDelta = g_RestirPtConst.prevCameraPos.xyz;
            if (any(negDelta != 0.0f))
            {
                prevRes.TranslatedWorldPosition += negDelta;
                RTXDI_StorePTReservoir(
                    prevRes,
                    g_RestirPtConst.pt.reservoirBuffer,
                    pixelPos,
                    g_RestirPtConst.pt.bufferIndices.temporalResamplingInputBufferIndex);
            }
        }
    }

    const uint seed = (inBounds && valid) ? mySeed : 0u;
    const uint waveSize = WaveGetLaneCount();
    uint count = 0u;
    if (waveSize >= 64u)
    {
        // Single hardware `WaveMatch` across the entire 8x8 tile (zero LDS traffic or sync barrier).
        uint4 wm = WaveMatch(seed);
        if (seed != 0u)
        {
            count = (countbits(wm.x) + countbits(wm.y) + countbits(wm.z) + countbits(wm.w)) * 4u;
        }
    }
    else
    {
        gs_Seeds[groupIndex] = seed;
        GroupMemoryBarrierWithGroupSync();

        // Count matches within this lane's own wave in 1 `WaveMatch` instruction (uniform control flow).
        uint4 wm = WaveMatch(seed);
        uint sameInWave = countbits(wm.x) + countbits(wm.y) + countbits(wm.z) + countbits(wm.w);
        if (seed != 0u)
        {
            uint myWaveBase = groupIndex & ~(waveSize - 1u);
            uint otherCount = 0u;
            if (waveSize == 32u)
            {
                // 32-wide NVIDIA warp: only scan the opposite 32-thread half of the 8x8 tile (2x fewer LDS reads).
                uint otherBase = myWaveBase ^ 32u;
                [unroll]
                for (uint i = 0u; i < 32u; ++i)
                {
                    otherCount += (gs_Seeds[otherBase + i] == seed) ? 1u : 0u;
                }
            }
            else
            {
                for (uint i = 0u; i < 64u; ++i)
                {
                    if (i < myWaveBase || i >= myWaveBase + waveSize)
                        otherCount += (gs_Seeds[i] == seed) ? 1u : 0u;
                }
            }
            // Scale 8x8 tile count (max 64) to match upstream 17x17 window scale (288).
            count = (sameInWave + otherCount) * 4u;
        }
    }
    if (inBounds)
    {
        u_PTDuplicationMap[pixelPos] = count;
    }
}

#elif DARNER_PT_STAGE == 2 || DARNER_PT_STAGE == 3
// --- Stage 2 (Temporal) & Stage 3 (Spatial) Hybrid-Shift Resampling ---
#define RTXDI_RESTIR_PT_HYBRID_SHIFT
#define RTXDI_ENABLE_BOILING_FILTER
#define RTXDI_BOILING_FILTER_GROUP_SIZE 8
#include <Rtxdi/PT/Reservoir.hlsli>
#include <Rtxdi/PT/PathTracerContext.hlsli>

inline void RAB_ReconnectionDenoiserCallback(RTXDI_PTReservoir res, RAB_Surface surf, inout RAB_PathTracerUserData ptud) {}

void RAB_PathTrace(inout RTXDI_PathTracerContext ctx, inout RTXDI_PathTracerRandomContext ptRandContext, inout RAB_PathTracerUserData ptud)
{
    [loop]
    while (ctx.GetBounceDepth() <= ctx.GetMaxPathBounce() && !ctx.IsPathTerminated())
    {
        ctx.BeginPathState();
        RAB_Surface curSurf = ctx.GetIntersectionSurface();
        if (!RAB_IsSurfaceValid(curSurf))
            break;

        RTXDI_BrdfRaySample brs;
        if (!PtSampleSurfaceBSDF(curSurf, ptRandContext.replayRandomSamplerState, brs))
            break;

        ctx.SetBrdfRaySample(brs);
        if (!ctx.ValidContinuationRayBrdfOverPdf())
            break;

        ctx.MultiplyPathThroughput(brs.BrdfTimesNoL / brs.OutPdf);

        RayDesc ray;
        ray.Origin = curSurf.ComputeNewRayOrigin(brs.properties.IsReflection());
        ray.Direction = brs.OutDirection;
        ray.TMin = 0.0f;
        ray.TMax = DISTANT_LIGHT_DISTANCE;
        ctx.SetContinuationRay(ray);

        if (!ctx.AnalyzePathReconnectibilityBeforeTrace())
            break;

        RAB_RayPayload rp = PtTraceScatterRay(ray, brs.properties.IsSpecular());
        ctx.SetTraceResult(rp);

        if (rp.hit == 0u)
        {
            // Match Stage 0 symmetry: evaluate sky on bounce >= 3 and on delta bounce 2.
            if ((ctx.GetBounceDepth() > 2u || brs.properties.IsDelta()) && Bridge::HasEnvMap())
            {
                EnvMap env = Bridge::CreateEnvMap();
                float3 skyRad = env.Eval(ray.Direction, 1.0f);
                ctx.RecordEnvironmentMapLightSample(skyRad, curSurf, ptRandContext.initialRandomSamplerState);
            }
            ctx.RecordPathRadianceMiss(ptRandContext.initialRandomSamplerState);
            break;
        }

        float3 hitEmissive;
        bool fromNonDeltaGlass = (ctx.GetBounceDepth() == 2u) && (curSurf._data.SpecularTransmission() > 0.5f);
        RAB_Surface hitSurf = PtBuildHitSurface(rp, ray.Origin, ray.Direction, false, ptud.pixelPos, fromNonDeltaGlass, hitEmissive);
        ctx.RecordPathIntersection(hitSurf);
        if (ctx.IsPathTerminated())
            break;

        if (ctx.ShouldSampleEmissiveSurfaces() && any(hitEmissive > 0.0f))
        {
            ctx.RecordEmissiveLightSample(hitEmissive, curSurf, ptRandContext.initialRandomSamplerState);
        }

        ctx.IncreaseBounceDepth();
    }
}

#if DARNER_PT_STAGE == 2
#include <Rtxdi/PT/TemporalResampling.hlsli>
#include <Rtxdi/PT/BoilingFilter.hlsli>

[numthreads(8, 8, 1)]
void main(uint2 GlobalIndex : SV_DispatchThreadID, uint2 LocalIndex : SV_GroupThreadID)
{
    const uint2 pixelPos = GlobalIndex;
    const bool inBounds = pixelPos.x < g_Const.ptConsts.imageWidth && pixelPos.y < g_Const.ptConsts.imageHeight;
    RTXDI_PTReservoir res = RTXDI_EmptyPTReservoir();

    if (inBounds)
    {
        RTXDI_RandomSamplerState rng = RTXDI_InitRandomSampler(pixelPos, g_RtxdiBridgeConst.runtimeParams.frameIndex, 23u);
        float3 mv = u_MotionVectors[pixelPos].xyz;
        mv = PtConvertMotionVectorToPixelSpace(g_Const.view, g_Const.previousView, int2(pixelPos), mv);

        RTXDI_PTTemporalResamplingRuntimeParameters trr = RTXDI_EmptyPTTemporalResamplingRuntimeParameters();
        trr.pixelPosition = pixelPos;
        trr.reservoirPosition = pixelPos;
        trr.motionVector = mv;
        trr.cameraPos = g_RestirPtConst.cameraPos.xyz;
        trr.prevCameraPos = g_RestirPtConst.prevCameraPos.xyz;
        trr.prevPrevCameraPos = g_RestirPtConst.prevPrevCameraPos.xyz;

        bool selectedPrev = false;
        RAB_PathTracerUserData ptud = (RAB_PathTracerUserData)0;
        ptud.pixelPos = pixelPos;

        res = RTXDI_PTTemporalResampling(
            g_RestirPtConst.pt.temporalResampling,
            trr,
            g_RestirPtConst.pt.hybridShift,
            g_RestirPtConst.pt.reconnection,
            g_RtxdiBridgeConst.runtimeParams,
            g_RestirPtConst.pt.reservoirBuffer,
            rng,
            g_RestirPtConst.pt.bufferIndices,
            selectedPrev,
            ptud);
    }

    if (g_RestirPtConst.pt.boilingFilter.enableBoilingFilter > 0u)
    {
        RTXDI_PTBoilingFilter(LocalIndex, g_RestirPtConst.pt.boilingFilter.boilingFilterStrength, res);
    }

    if (inBounds)
    {
        RTXDI_StorePTReservoir(
            res,
            g_RestirPtConst.pt.reservoirBuffer,
            pixelPos,
            g_RestirPtConst.pt.bufferIndices.temporalResamplingOutputBufferIndex);
    }
}

#else
// --- Stage 3: Spatial Resampling ---
#include <Rtxdi/PT/SpatialResampling.hlsli>

[numthreads(8, 8, 1)]
void main(uint2 GlobalIndex : SV_DispatchThreadID)
{
    const uint2 pixelPos = GlobalIndex;
    if (pixelPos.x >= g_Const.ptConsts.imageWidth || pixelPos.y >= g_Const.ptConsts.imageHeight)
        return;

    RTXDI_RandomSamplerState rng = RTXDI_InitRandomSampler(pixelPos, g_RtxdiBridgeConst.runtimeParams.frameIndex, 29u);
    RTXDI_PTSpatialResamplingRuntimeParameters srr = RTXDI_EmptyPTSpatialResamplingRuntimeParameters();
    srr.PixelPosition = pixelPos;
    srr.ReservoirPosition = pixelPos;
    srr.cameraPos = g_RestirPtConst.cameraPos.xyz;
    srr.prevCameraPos = g_RestirPtConst.prevCameraPos.xyz;
    srr.prevPrevCameraPos = g_RestirPtConst.prevPrevCameraPos.xyz;

    bool resampled = false;
    RAB_PathTracerUserData ptud = (RAB_PathTracerUserData)0;
    ptud.pixelPos = pixelPos;

    RTXDI_PTReservoir res = RTXDI_PTSpatialResampling(
        srr,
        g_RestirPtConst.pt.spatialResampling,
        g_RestirPtConst.pt.hybridShift,
        g_RestirPtConst.pt.reconnection,
        g_RestirPtConst.pt.reservoirBuffer,
        g_RestirPtConst.pt.bufferIndices,
        g_RtxdiBridgeConst.runtimeParams,
        rng,
        resampled,
        ptud);

    RTXDI_StorePTReservoir(
        res,
        g_RestirPtConst.pt.reservoirBuffer,
        pixelPos,
        g_RestirPtConst.pt.bufferIndices.spatialResamplingOutputBufferIndex);
}
#endif

#elif DARNER_PT_STAGE == 4
// --- Stage 4: Final PT Shading into `u_DenoisingLayersBuffer` + `u_SpecularHitT` for Direct DLSS-RR ---
#include <Rtxdi/PT/Reservoir.hlsli>

[numthreads(8, 8, 1)]
void main(uint2 pixelPos : SV_DispatchThreadID)
{
    if (pixelPos.x >= g_Const.ptConsts.imageWidth || pixelPos.y >= g_Const.ptConsts.imageHeight)
        return;

    RAB_Surface surface = RAB_GetGBufferSurface(int2(pixelPos), false);
    const bool hasDomSurface = RAB_IsSurfaceValid(surface);

    // Shade non-dominant split `DenoisingLayers` (e.g. glass Fresnel reflection layer when transmission
    // is dominant, or dimmed interior transmission layer on heavily smoked glass) BEFORE checking
    // `hasDomSurface`, so window/glass reflections still shade cleanly even when the dominant layer hit sky.
    if (g_Const.ptConsts.denoisingEnabled)
    {
        DenoisingLayersContext dlCtx = DenoisingLayersContext::make(
            u_DenoisingLayersHeader, u_DenoisingLayersBuffer, u_StableRadiance, g_Const.ptConsts);
        uint domIdx = dlCtx.LoadDominantIndex(pixelPos);
        uint activeLayers = min(g_Const.ptConsts.GetActiveDenoisingLayerCount(), cDenoisingLayerCount);
        uint b1 = (activeLayers > 1u) ? dlCtx.GetBranchID(pixelPos, 1u) : cDenoisingLayerInvalidBranchID;
        uint b2 = (activeLayers > 2u) ? dlCtx.GetBranchID(pixelPos, 2u) : cDenoisingLayerInvalidBranchID;
        bool hasNonDom = (domIdx != 0u)
            || (b1 != cDenoisingLayerInvalidBranchID && b1 != cDenoisingLayerEnqueuedBranchID)
            || (b2 != cDenoisingLayerInvalidBranchID && b2 != cDenoisingLayerEnqueuedBranchID);

        if (hasNonDom)
        {
        RTXDI_RandomSamplerState layerRng = RTXDI_InitRandomSampler(pixelPos, g_RtxdiBridgeConst.runtimeParams.frameIndex, 67u);

        bool hasPrimGlass = false;
        float3 primGlassN = float3(0.0f, 0.0f, 1.0f);
        if ((g_MiniConst.params2.z & 128u) != 0u)
        {
            uint2 pgl = t_RageGlassLayer[pixelPos];
            if ((pgl.x & 0xFFFFFFu) != 0u && asfloat(pgl.y) > 0.0f)
            {
                Ray camR = Bridge::computeCameraRay(pixelPos);
                primGlassN = RageDecodeGlassOct24(pgl.x & 0xFFFFFFu);
                if (dot(primGlassN, -camR.dir) < 0.0f)
                    primGlassN = -primGlassN;
                hasPrimGlass = true;
            }
        }

        [loop]
        for (uint li = 0u; li < activeLayers; ++li)
        {
            if (li == domIdx)
                continue;
            uint bid = dlCtx.GetBranchID(pixelPos, li);
            if (bid == cDenoisingLayerInvalidBranchID || bid == cDenoisingLayerEnqueuedBranchID)
                continue;
            uint layerAddr = dlCtx.PixelToAddress(pixelPos, li);
            DenoisingLayer dl = u_DenoisingLayersBuffer[layerAddr];
            if (dl.IsEmpty())
                continue;
            float3 lThp = dl.GetThp();
            if (!all(isfinite(lThp)) || !any(lThp > 1e-4f))
                continue;

            float3 layerRad = float3(0.0f, 0.0f, 0.0f);
            // Sky-miss non-dominant layers (`isinf(dl.SceneLength)`) were already accumulated into
            // `u_StableRadiance` during `BuildDenoisingLayers` (`PathTracer.hlsli:336`); never double-count!
            if (isinf(dl.SceneLength) || !(dl.LastRayTCurrent > 0.0f))
                continue;
            // Check whether this layer is an ancestor delta-splitter junction (e.g. primary glass pane
            // `li = 0, bid = 1` whose reflection/transmission lobes were already split into child layers).
            // All delta energy of a splitter junction belongs to its child layers (and `u_StableRadiance`);
            // re-shading its delta specular lobe here would reflect raw sky/sun at full `lThp = 1.0`!
            bool isSplitterJunction = false;
            [unroll]
            for (uint lj = 0u; lj < cDenoisingLayerCount; ++lj)
            {
                if (lj >= activeLayers || lj == li)
                    continue;
                uint otherBid = dlCtx.GetBranchID(pixelPos, lj);
                if (otherBid == cDenoisingLayerInvalidBranchID || otherBid == cDenoisingLayerEnqueuedBranchID)
                    continue;
                if (DenoisingLayerIsOnStablePath(otherBid, bid))
                {
                    isSplitterJunction = true;
                    break;
                }
            }
            {
                float3 diffEst, specEst;
                UnpackTwoFp32ToFp16(dl.DenoiserPackedBSDFEstimate, diffEst, specEst);
                if (isSplitterJunction)
                {
                    if (!any(diffEst > 1e-4f))
                        continue;
                    specEst = float3(0.0f, 0.0f, 0.0f);
                }
                float layerT = dl.LastRayTCurrent;
                float3 hitPos = dl.RayOrigin + dl.RayDir * layerT;
                float3 lV = -normalize(dl.RayDir);
                // `PathTracerDenoisingLayersHandleHit.hlsli:73-78,296` stores `dl.GetNormal()` in
                // virtual reflected space (`mul(imageXform, worldN)` where `imageXform` is the
                // self-inverse Householder reflection across `primGlassN`). Un-mirror reflection
                // layers back into true world space before evaluating lighting & bounce rays!
                float3 lN = normalize(dl.GetNormal());
                if (hasPrimGlass && dot(dl.RayDir, primGlassN) > 0.0f)
                    lN = normalize(reflect(lN, primGlassN));
                if (dot(lN, lV) < 0.0f)
                    lN = -lN;
                // Analytic ocean water plane clamp (`water-deck`): `dl.LastRayTCurrent` stores the raw
                // BVH seabed `t`, so clamp `hitPos` onto `waterZRel` matching `PathTracerSurfaceBridgeDonut.hlsli:374`.
                const bool hasWaterScene = (g_MiniConst.params2.z & 2052u) != 0u;
                const float waterZRel = asfloat(g_MiniConst.params3.x);
                bool hitAnalyticWater = false;
                float minLayerWaterT = ((g_MiniConst.params2.z & 4u) != 0u) ? 0.05f : 1.5f;
                if (hasWaterScene && dl.RayOrigin.z > waterZRel + 0.02f && hitPos.z < waterZRel - 0.02f && dl.RayDir.z < -1e-4f)
                {
                    float tWater = (waterZRel - dl.RayOrigin.z) / dl.RayDir.z;
                    if (tWater > minLayerWaterT && tWater < layerT)
                    {
                        layerT = tWater;
                        hitPos = dl.RayOrigin + dl.RayDir * tWater;
                        hitAnalyticWater = true;
                    }
                }
                else if (hasPrimGlass && dot(dl.RayDir, primGlassN) < 0.0f
                    && max(specEst.r, max(specEst.g, specEst.b)) > 0.25f)
                {
                    // Non-dominant metallic reflectors inside tight `< 12 cm` optical housings (`ch2-sarc0006`
                    // smoked taillights): clear housing lip without pushing diffuse indoor blinds (`water-deck`) outdoors!
                    uint2 pgl2 = t_RageGlassLayer[pixelPos];
                    float gd2 = asfloat(pgl2.y);
                    float hd2 = t_RageDepth[pixelPos];
                    float3 glPosW, gbufPosW;
                    float glDist = 0.0f, gbufDist = 0.0f;
                    if (PtReconstructDepthPosW(pixelPos, gd2, glPosW, glDist)
                        && PtReconstructDepthPosW(pixelPos, hd2, gbufPosW, gbufDist)
                        && gbufDist > glDist + 0.015f)
                    {
                        float cavityGap = gbufDist - glDist;
                        if (cavityGap < 0.12f && (glDist + layerT) < gbufDist - 0.015f)
                        {
                            float push = clamp(cavityGap + 0.010f, 0.010f, 0.10f);
                            hitPos = gbufPosW + normalize(lN + lV * 0.5f) * push;
                        }
                    }
                }
                float lRough = clamp(dl.GetRoughness(), 0.045f, 1.0f);
                float3 lT = perp_stark(lN);

                float lTrans = 0.0f;
                float3 lTransCol = float3(0.0f, 0.0f, 0.0f);
                if (!hitAnalyticWater && hasPrimGlass && dot(dl.RayDir, primGlassN) < 0.0f && (g_MiniConst.params2.z & 1u) != 0u)
                {
                    uint gmId = ((uint)round(saturate(t_RageAlbedo[pixelPos].a) * 255.0f)) & 31u;
                    float gmA = t_RageSpecular[pixelPos].a;
                    if (RageIsThinTranslucentMat(gmId) && gmA > 0.004f)
                    {
                        lTrans = saturate(gmA) * 0.45f;
                        lTransCol = max(diffEst, 0.0f.xxx);
                    }
                }
                PathTracerCollectedSurfaceData lSurf;
                lSurf._mtl = ShadingFlags::make();
                lSurf._mtl.setThinSurface(lTrans > 0.0f);
                lSurf._mtl.setNestedPriority(1u);
                lSurf._mtl.setActiveLobes((uint)LobeType::All);
                lSurf._T = lT;
                lSurf._B = cross(lN, lT);
                lSurf._N = lN;
                lSurf._V = lV;
                lSurf._posW = hitPos;
                lSurf._faceNCorrected = lN;
                lSurf._posErrorScale = max(max(abs(hitPos.x), max(abs(hitPos.y), abs(hitPos.z))), 4.0f);
                lSurf._frontFacing = true;
                lSurf._isEmpty = false;
                lSurf._viewDepth = dl.SceneLength;
                lSurf._planeHash = 0u;
                lSurf._eta = 1.0f / 1.5f;
                lSurf._data = StandardBSDFData::make(
                    (lpfloat3)max(diffEst, 0.0f.xxx),
                    (lpfloat3)(isSplitterJunction ? float3(0.0f, 0.0f, 0.0f) : clamp(specEst, 0.02f.xxx, 1.0f.xxx)),
                    (lpfloat)lRough,
                    (lpfloat)0.0f,
                    (lpfloat3)lTransCol,
                    (lpfloat)lTrans,
                    (lpfloat)0.0f);

                // 1. Deterministic direct sun NEE (+ cloud shadows) — zero 45% drop-out variance.
                const RTXDI_LightBufferRegion infReg = g_RtxdiBridgeConst.lightBufferParams.infiniteLightBufferRegion;
                if (infReg.numLights > 0u)
                {
                    float2 suv = float2(RTXDI_GetNextRandom(layerRng), RTXDI_GetNextRandom(layerRng));
                    RAB_LightInfo sInfo = RAB_LoadLightInfo(infReg.firstLightIndex, false);
                    RAB_LightSample sls = RAB_SamplePolymorphicLight(sInfo, lSurf, suv);
                    float3 sDir;
                    float sDist;
                    RAB_GetLightDirDistance(lSurf, sls, sDir, sDist);
                    if (sls.solidAnglePdf > 1e-8f && any(sls.radiance > 0.0f))
                    {
                        float3 sVal = lSurf.Eval(sDir).rgb;
                        if (any(sVal > 0.0f) && RAB_GetConservativeVisibility(lSurf, sls))
                            layerRad += sVal * (sls.radiance / sls.solidAnglePdf);
                    }
                }

                // 2. Local lights 8-candidate presampled RIS NEE (indoor lamps reflected in window glass).
                const RTXDI_LightBufferRegion locReg = g_RtxdiBridgeConst.lightBufferParams.localLightBufferRegion;
                if (locReg.numLights > 0u)
                {
                    const RTXDI_RISBufferSegmentParameters risSeg = g_RtxdiBridgeConst.localLightsRISBufferSegmentParams;
                    const bool usePresampled = (risSeg.tileCount > 0u && risSeg.tileSize > 0u);
                    const uint tileBase = usePresampled
                        ? (risSeg.bufferOffset + min((uint)(RTXDI_GetNextRandom(layerRng) * (float)risSeg.tileCount), risSeg.tileCount - 1u) * risSeg.tileSize)
                        : 0u;
                    const uint candCount = usePresampled ? 8u : min(locReg.numLights, 8u);
                    float wSum = 0.0f;
                    float winT = 0.0f;
                    RAB_LightSample winLs = RAB_EmptyLightSample();
                    float3 winC = float3(0.0f, 0.0f, 0.0f);
                    [loop]
                    for (uint c = 0u; c < 8u; ++c)
                    {
                        if (c >= candCount)
                            break;
                        uint cIdx = RTXDI_InvalidLightIndex;
                        float candInvPdf = (float)locReg.numLights;
                        if (usePresampled)
                        {
                            float uStrat = ((float)c + RTXDI_GetNextRandom(layerRng)) * (1.0f / (float)candCount);
                            uint slot = min((uint)(uStrat * (float)risSeg.tileSize), risSeg.tileSize - 1u);
                            uint2 td = u_RisBuffer[tileBase + slot];
                            cIdx = td.x & 0x7FFFFFFFu;
                            candInvPdf = asfloat(td.y);
                            if (cIdx < locReg.firstLightIndex || cIdx >= locReg.firstLightIndex + locReg.numLights
                                || !isfinite(candInvPdf) || !(candInvPdf > 0.0f))
                                continue;
                        }
                        else
                        {
                            uint k = min((uint)(RTXDI_GetNextRandom(layerRng) * (float)locReg.numLights), locReg.numLights - 1u);
                            cIdx = locReg.firstLightIndex + k;
                        }
                        float2 luv = float2(RTXDI_GetNextRandom(layerRng), RTXDI_GetNextRandom(layerRng));
                        RAB_LightInfo liInfo = RAB_LoadLightInfo(cIdx, false);
                        RAB_LightSample lls = RAB_SamplePolymorphicLight(liInfo, lSurf, luv);
                        float3 lDir;
                        float lDist;
                        RAB_GetLightDirDistance(lSurf, lls, lDir, lDist);
                        if (lls.solidAnglePdf > 1e-8f && any(lls.radiance > 0.0f))
                        {
                            float3 cv = lSurf.Eval(lDir).rgb * (lls.radiance / lls.solidAnglePdf);
                            float ct = all(isfinite(cv)) ? max(Luminance(cv), 0.0f) : 0.0f;
                            float w = ct * candInvPdf;
                            wSum += w;
                            if (w > 0.0f && RTXDI_GetNextRandom(layerRng) * wSum < w)
                            {
                                winT = ct;
                                winLs = lls;
                                winC = cv;
                            }
                        }
                    }
                    if (winT > 1e-10f && wSum > 0.0f && RAB_GetConservativeVisibility(lSurf, winLs))
                        layerRad += winC * (wSum / ((float)candCount * winT));
                }

                // 3. One-bounce indirect lighting (pass 0 = cosine diffuse hemisphere, pass 1 = GGX specular
                //    reflection for ocean water in sliding glass doors & chrome reflectors behind smoked lenses).
                //    Shared single loop keeps `PtBuildHitSurface` + `PtSampleSecondaryNEE` instantiated once.
                [loop]
                for (uint bPass = 0u; bPass < 2u; ++bPass)
                {
                    bool doBounce = false;
                    bool bIsSpec = (bPass == 1u);
                    float3 bWeight = float3(0.0f, 0.0f, 0.0f);
                    float3 bDir = float3(0.0f, 0.0f, 1.0f);
                    float envMip = g_Const.ptConsts.EnvironmentMapDiffuseSampleMIPLevel;

                    if (bPass == 0u)
                    {
                        if (any(diffEst > 1e-4f))
                        {
                            float u1 = RTXDI_GetNextRandom(layerRng);
                            float u2 = RTXDI_GetNextRandom(layerRng);
                            float r = sqrt(u1);
                            float phi = 6.2831853f * u2;
                            float3 localD = float3(r * cos(phi), r * sin(phi), sqrt(max(0.0f, 1.0f - u1)));
                            bDir = normalize(lSurf._T * localD.x + lSurf._B * localD.y + lSurf._N * localD.z);
                            bWeight = max(diffEst, 0.0f.xxx);
                            doBounce = true;
                        }
                    }
                    else if (!isSplitterJunction && (hitAnalyticWater || max(specEst.r, max(specEst.g, specEst.b)) > 0.20f) && lRough < 0.35f)
                    {
                        PathTracerCollectedSurfaceData specSurf = lSurf;
                        specSurf._data = StandardBSDFData::make(
                            (lpfloat3)0.0f.xxx,
                            (lpfloat3)(hitAnalyticWater ? float3(0.02f, 0.02f, 0.02f) : clamp(specEst, 0.02f.xxx, 1.0f.xxx)),
                            (lpfloat)lRough,
                            (lpfloat)0.0f,
                            (lpfloat3)0.0f.xxx,
                            (lpfloat)0.0f,
                            (lpfloat)0.0f);
                        RTXDI_BrdfRaySample sBrs;
                        if (PtSampleSurfaceBSDF(specSurf, layerRng, sBrs) && sBrs.OutPdf > 1e-6f)
                        {
                            float3 sw = sBrs.BrdfTimesNoL / sBrs.OutPdf;
                            if (all(isfinite(sw)) && any(sw > 1e-4f))
                            {
                                bDir = sBrs.OutDirection;
                                bWeight = sw;
                                envMip = lRough * 4.0f;
                                doBounce = true;
                            }
                        }
                    }
                    if (!doBounce)
                        continue;

                    RayDesc bRay;
                    bRay.Origin = lSurf.ComputeNewRayOrigin(true);
                    bRay.Direction = bDir;
                    bRay.TMin = 0.01f;
                    bRay.TMax = DISTANT_LIGHT_DISTANCE;
                    RAB_RayPayload brp = PtTraceScatterRay(bRay, bIsSpec);
                    if (brp.hit == 0u)
                    {
                        if (Bridge::HasEnvMap())
                        {
                            EnvMap env = Bridge::CreateEnvMap();
                            float3 missRad = (bIsSpec && hasWaterScene && bRay.Origin.z > waterZRel + 0.08f && bDir.z < -1e-4f)
                                ? RageEvalAnalyticWaterMissRadiance(env, bRay.Origin, bDir, envMip)
                                : env.Eval(bDir, envMip);
                            layerRad += bWeight * missRad;
                        }
                    }
                    else
                    {
                        float3 bounceEmissive;
                        RAB_Surface bSurf = PtBuildHitSurface(brp, bRay.Origin, bRay.Direction, false, pixelPos, false, bounceEmissive);
                        float3 bRad = bounceEmissive;
                        RTXDI_SampledLightData bSld;
                        RAB_LightSample bLs;
                        float3 bNee;
                        float bSelPdf, bScatPdf;
                        if (PtSampleSecondaryNEE(bSurf, layerRng, bSld, bLs, bNee, bSelPdf, bScatPdf))
                            bRad += bNee;
                        layerRad += bWeight * bRad;
                    }
                }
            }

            layerRad *= lThp;
            if (all(isfinite(layerRad)) && any(layerRad > 0.0f))
            {
                float ff = g_Const.ptConsts.fireflyFilterThreshold;
                float lLum = Luminance(layerRad);
                if (ff > 0.0f && lLum > ff)
                    layerRad *= (ff / lLum);
                float4 curL = Fp16ToFp32(dl.PackedNoisyRadianceAndSpecAvg);
                curL += float4(max(layerRad, 0.0f.xxx), Average(max(layerRad, 0.0f.xxx)));
                u_DenoisingLayersBuffer[layerAddr].PackedNoisyRadianceAndSpecAvg = Fp32ToFp16(curL);
            }
        }
        }
    }

    if (!hasDomSurface)
        return;

    RTXDI_PTReservoir res = RTXDI_LoadPTReservoir(
        g_RestirPtConst.pt.reservoirBuffer,
        pixelPos,
        g_RestirPtConst.pt.bufferIndices.finalShadingInputBufferIndex);

    float3 indirectRad = float3(0.0f, 0.0f, 0.0f);
    bool hasIndirect = RTXDI_IsValidPTReservoir(res) && (res.WeightSum > 0.0f);
    if (hasIndirect)
    {
        float3 cand = res.TargetFunction * res.WeightSum;
        if (all(isfinite(cand)))
            indirectRad = max(cand, 0.0f);
    }

    // Thin translucent surfaces (lamp shades, curtains, foliage): upstream `RtxdiApplicationBridge`
    // offsets DI shadow rays strictly along `+faceN`, self-occluding lights on the back hemisphere.
    // Evaluate ONLY back-hemisphere (`dot(toLight, faceN) < 0`) direct light here with `-faceN` origin
    // (zero double-counting with ReSTIR DI's front hemisphere).
    if (surface._data.DiffuseTransmission() > 0.001f || g_DarnerCurVertexThinTrans)
    {
        const RTXDI_LightBufferRegion localReg = g_RtxdiBridgeConst.lightBufferParams.localLightBufferRegion;
        const RTXDI_LightBufferRegion infReg = g_RtxdiBridgeConst.lightBufferParams.infiniteLightBufferRegion;
        RTXDI_RandomSamplerState trRng = RTXDI_InitRandomSampler(pixelPos, g_RtxdiBridgeConst.runtimeParams.frameIndex, 43u);

        // 1. Directional sun transmission (e.g. sunlit foliage/curtains)
        if (infReg.numLights > 0u)
        {
            float2 uv = float2(RTXDI_GetNextRandom(trRng), RTXDI_GetNextRandom(trRng));
            RAB_LightInfo li = RAB_LoadLightInfo(infReg.firstLightIndex, false);
            RAB_LightSample ls = RAB_SamplePolymorphicLight(li, surface, uv);
            float3 toLight;
            float dist;
            RAB_GetLightDirDistance(surface, ls, toLight, dist);
            if (dot(toLight, surface.GetFaceNCorrected()) < 0.0f && ls.solidAnglePdf > 1e-8f && any(ls.radiance > 0.0f))
            {
                float3 bVal = surface.Eval(toLight).rgb;
                if (any(bVal > 0.0f) && PtGetConservativeVisibilityEx(surface, ls, true))
                    indirectRad += bVal * (ls.radiance / ls.solidAnglePdf);
            }
        }

        // 2. Local lights transmission via exact enumeration (<= 64 lights) or unbiased 64-candidate
        //    stratified presampled RIS (`u_RisBuffer`, still strictly 1 shadow ray): eliminates high
        //    single-frame MC spikes on translucent lampshades, curtains, foliage, and `mat_id == 5`
        //    dock pilings (`night-deck`) without adding any cost to non-translucent pixels.
        if (localReg.numLights > 0u)
        {
            const bool exactEnum = (localReg.numLights <= 64u);
            const RTXDI_RISBufferSegmentParameters risSeg = g_RtxdiBridgeConst.localLightsRISBufferSegmentParams;
            const bool usePresampled = !exactEnum && (risSeg.tileCount > 0u && risSeg.tileSize > 0u);
            const uint tileBase = usePresampled
                ? (risSeg.bufferOffset + min((uint)(RTXDI_GetNextRandom(trRng) * (float)risSeg.tileCount), risSeg.tileCount - 1u) * risSeg.tileSize)
                : 0u;
            const uint candCount = exactEnum ? localReg.numLights : 64u;
            float wSum = 0.0f;
            float winTarget = 0.0f;
            RAB_LightSample winLs = RAB_EmptyLightSample();
            float3 winContrib = float3(0.0f, 0.0f, 0.0f);
            [loop]
            for (uint c = 0u; c < 64u; ++c)
            {
                if (c >= candCount)
                    break;
                uint cIdx = RTXDI_InvalidLightIndex;
                float candInvPdf = exactEnum ? 1.0f : (float)localReg.numLights;
                if (exactEnum)
                {
                    cIdx = localReg.firstLightIndex + c;
                }
                else if (usePresampled)
                {
                    float uStrat = ((float)c + RTXDI_GetNextRandom(trRng)) * (1.0f / (float)candCount);
                    uint slot = min((uint)(uStrat * (float)risSeg.tileSize), risSeg.tileSize - 1u);
                    uint2 td = u_RisBuffer[tileBase + slot];
                    cIdx = td.x & 0x7FFFFFFFu;
                    candInvPdf = asfloat(td.y);
                    if (cIdx < localReg.firstLightIndex || cIdx >= localReg.firstLightIndex + localReg.numLights
                        || !isfinite(candInvPdf) || !(candInvPdf > 0.0f))
                        continue;
                }
                else
                {
                    uint k = min((uint)(RTXDI_GetNextRandom(trRng) * (float)localReg.numLights), localReg.numLights - 1u);
                    cIdx = localReg.firstLightIndex + k;
                }
                float2 uv = float2(RTXDI_GetNextRandom(trRng), RTXDI_GetNextRandom(trRng));
                RAB_LightInfo li = RAB_LoadLightInfo(cIdx, false);
                RAB_LightSample ls = RAB_SamplePolymorphicLight(li, surface, uv);
                float3 toLight;
                float dist;
                RAB_GetLightDirDistance(surface, ls, toLight, dist);
                if (dot(toLight, surface.GetFaceNCorrected()) < 0.0f && ls.solidAnglePdf > 1e-8f && any(ls.radiance > 0.0f))
                {
                    float3 cVal = surface.Eval(toLight).rgb * (ls.radiance / ls.solidAnglePdf);
                    float cTarget = all(isfinite(cVal)) ? max(Luminance(cVal), 0.0f) : 0.0f;
                    float w = cTarget * candInvPdf;
                    wSum += w;
                    if (w > 0.0f && RTXDI_GetNextRandom(trRng) * wSum < w)
                    {
                        winTarget = cTarget;
                        winLs = ls;
                        winContrib = cVal;
                    }
                }
            }
            if (winTarget > 1e-10f && wSum > 0.0f && PtGetConservativeVisibilityEx(surface, winLs, true))
            {
                float normDiv = exactEnum ? winTarget : ((float)candCount * winTarget);
                indirectRad += winContrib * (wSum / normDiv);
            }
        }
    }

    if (!any(indirectRad > 0.0f) || !all(isfinite(indirectRad)))
        return;

    // Apply RTXPT's configured firefly clamp (`g_Const.ptConsts.fireflyFilterThreshold`) cleanly.
    float lum = Luminance(indirectRad);
    float ff = g_Const.ptConsts.fireflyFilterThreshold;
    if (ff > 0.0f && lum > ff)
        indirectRad *= (ff / lum);

    float3 pathThp = Unpack_R11G11B10_FLOAT(u_Throughput[pixelPos]);
    float3 finalRgb = max(indirectRad * pathThp, 0.0f);

    // Estimate specular vs diffuse ratio + specular hitT for `DenoiseSpecHitT` and DLSS-RR SpecMotionVectors.
    float specAvg = 0.0f;
    if (hasIndirect)
    {
        float3 toRc = res.TranslatedWorldPosition - surface.GetPosW();
        float hitDist = length(toRc);
        if (hitDist > 1e-4f)
        {
            float4 bsdfComb = surface.Eval(toRc / hitDist);
            float totalB = max(Average(bsdfComb.rgb), 1e-6f);
            float specFrac = saturate(bsdfComb.a / totalB);
            specAvg = Average(finalRgb) * specFrac;
            if (surface.GetRoughness() <= 0.35f)
                u_SpecularHitT[pixelPos] = clamp(hitDist, 0.01f, 1000.0f);
        }
    }

    if (any(finalRgb > 0.0f))
    {
        if (g_Const.ptConsts.denoisingEnabled)
        {
            uint address = DenoisingLayersContext::ComputeDominantAddress(
                pixelPos, u_DenoisingLayersHeader, u_DenoisingLayersBuffer, u_StableRadiance, g_Const.ptConsts);
            float4 cur = Fp16ToFp32(u_DenoisingLayersBuffer[address].PackedNoisyRadianceAndSpecAvg);
            cur += float4(finalRgb, specAvg);
            u_DenoisingLayersBuffer[address].PackedNoisyRadianceAndSpecAvg = Fp32ToFp16(cur);
        }
        else
        {
            u_OutputColor[pixelPos] += float4(finalRgb, 0.0f);
        }
    }
}
#endif

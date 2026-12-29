// Clean D3D12 wrapper activating our bridge + GTA VI light clip-plane / barn-door shaping
// before unmodified `RTXPT-v2/Rtxpt/Shaders/PathTracerSample.hlsl` (ZERO upstream edits).
#include "PathTracer/Config.h"
#undef ENABLE_DEBUG_VIZUALISATIONS
#define ENABLE_DEBUG_VIZUALISATIONS 0
#include "PathTracer/PathTracerTypes.hlsli"
#include "Bindings/ShaderResourceBindings.hlsli"
#include "PathTracerBridgeDonut.hlsli"
#include "PathTracer/Lighting/PolymorphicLightPTConfig.h"
#include "PathTracer/Lighting/PolymorphicLight.hlsli"

struct DarnerPolymorphicLight
{
    static PolymorphicLightType DecodeType(const PolymorphicLightInfo info)
    {
        return PolymorphicLight::DecodeType(info);
    }
    static PolymorphicLightType DecodeType(const PolymorphicLightInfoFull info)
    {
        return PolymorphicLight::DecodeType(info);
    }
    static float3 UnpackColor(const PolymorphicLightInfo info)
    {
        return PolymorphicLight::UnpackColor(info);
    }
    static float UnpackRadiance(uint logRad)
    {
        return PolymorphicLight::UnpackRadiance(logRad);
    }
    static float GetPower(const PolymorphicLightInfoFull info)
    {
        return PolymorphicLight::GetPower(info);
    }
    static float GetWeightForVolume(const PolymorphicLightInfoFull info, float3 c, float r)
    {
        return PolymorphicLight::GetWeightForVolume(info, c, r);
    }
    static PolymorphicLightSample CalcSample(const PolymorphicLightInfoFull info, const float2 uv, const float3 surfacePos)
    {
        PolymorphicLightSample pls = PolymorphicLight::CalcSample(info, uv, surfacePos);
        PolymorphicLightType lt = PolymorphicLight::DecodeType(info);
        // Analytic GTA VI `kind == 3` Rect lights (`kTriangle` with `IesProfileIndex != 0`) are NOT
        // emissive meshes in `SceneBVH`: disable bogus BSDF-vs-NEE MIS, while real emissive-mesh
        // `kTriangle` lights (`IesProfileIndex == 0`) keep `LightSampleableByBSDF = true` for exact MIS!
        if (lt == PolymorphicLightType::kTriangle && info.Extended.IesProfileIndex != 0u)
            pls.LightSampleableByBSDF = false;
        float3 toLight = pls.Position - surfacePos;
        float dist2 = dot(toLight, toLight);
        if (lt == PolymorphicLightType::kDirectional
            || (lt == PolymorphicLightType::kSphere && dist2 > 62500.0f))
        {
            g_DarnerVisLightClipIdx = 0u;
            RageSetHairNeeParams(true, 1.0f, 0u, 600.0f);
            pls.Radiance *= RageEvalCloudShadowCached(surfacePos);
            if (g_DarnerPathInMloRoom && any(pls.Radiance > 0.0f) && dist2 > 1e-6f
                && RageIsInteriorSunBlockedCached(surfacePos, toLight * rsqrt(dist2)))
            {
                pls.Radiance = float3(0.0f, 0.0f, 0.0f);
            }
        }
        else if (lt == PolymorphicLightType::kEnvironmentQuad)
        {
            g_DarnerVisLightClipIdx = 0u;
            RageSetHairNeeParams(false, 0.0f, 0u, 1e5f);
            float bakedScale = asfloat(g_Const.envMapImportanceSamplingParams.padding0);
            float expScaleRatio = (bakedScale > 1e-6f)
                ? clamp(g_Const.envMapSceneParams.ColorMultiplier.x / bakedScale, 0.05f, 20.0f)
                : 1.0f;
            float3 skyMod = RageEvalSkyModifiers(surfacePos, g_DarnerPathInteriorWeight);
            pls.Radiance *= expScaleRatio * skyMod;
            if (any(pls.Radiance > 0.0f) && dist2 > 1e-6f)
            {
                float3 skyDir = toLight * rsqrt(dist2);
                if (g_DarnerPathInMloRoom && RageIsInteriorDistantLightBlocked(surfacePos, skyDir, true))
                {
                    pls.Radiance = float3(0.0f, 0.0f, 0.0f);
                }
                else
                {
                    float3 zenRad = t_EnvironmentMap.SampleLevel(s_EnvironmentMapSampler, float3(0.0f, 0.0f, 1.0f), 4.0f).rgb
                        * (g_Const.envMapSceneParams.ColorMultiplier.rgb * skyMod);
                    pls.Radiance = RageSanitizeSkyRadiance(pls.Radiance, skyDir, zenRad);
                }
            }
        }
        else
        {
            if (lt == PolymorphicLightType::kSphere && info.Extended.IesProfileIndex != 0u)
            {
                // Exact retail `d45b2b89:@003778..@003B84` non-RT-shadowed Capsule (`kind == 2`): lazy field loads only!
                const uint ci = info.Extended.IesProfileIndex - 1u;
                const uint4 capMeta = t_RageLightClips[ci].meta;
                if ((capMeta.z & 3u) == 2u
                    && (capMeta.w & 4u) != 0u
                    && (t_RageLightClips[ci].ownerKeysBias.w & (1u << 20u)) == 0u)
                {
                    float3 capCenter = t_RageLightClips[ci].lightPosInvRmaxSq.xyz;
                    float capHalfLen = t_RageLightClips[ci].barnDoors.x;
                    float3 capDir = t_RageLightClips[ci].dirFade.xyz;
                    float tSeg = clamp(dot(surfacePos - capCenter, capDir), -capHalfLen, capHalfLen);
                    float3 pClosest = capCenter + capDir * tSeg;
                    float3 toClosest = pClosest - surfacePos;
                    float d2Closest = max(dot(toClosest, toClosest), 1e-4f);
                    float rBulbSq = asfloat(capMeta.y);
                    float rBulb2 = (isfinite(rBulbSq) && rBulbSq > 0.0f) ? rBulbSq : 2.5e-5f;
                    float rProxy = max(f16tof32(info.Base.Scalars), 1e-4f);
                    pls.Position = pClosest;
                    pls.Normal = toClosest * (-rsqrt(d2Closest));
                    // Exact retail `2561af95:@004b18..@004b3c` Capsule inverse-square `1 / (r_bulb^2 + d2Closest)`.
                    pls.Radiance *= (3.14159265f * rProxy * rProxy * pls.SolidAnglePdf) / max(rBulb2 + d2Closest, 1e-4f);
                    toLight = toClosest;
                    dist2 = d2Closest;
                }
            }
            float dist = sqrt(max(dist2, 1e-8f));
            RageRecordSampledLightClip(pls.Position, info.Extended.IesProfileIndex);
            RageSetHairNeeParams(true, 0.0f, info.Extended.IesProfileIndex, dist);
            if (info.Extended.IesProfileIndex != 0u)
            {
                pls.Radiance *= RageEvalLightClipAtten(
                    info.Extended.IesProfileIndex,
                    surfacePos,
                    info.Extended.CosConeAngleAndSoftness,
                    pls.Position,
                    lt == PolymorphicLightType::kTriangle);
                if (g_DarnerPathInMloRoom && any(pls.Radiance > 0.0f) && dist2 > 0.25f)
                {
                    if (RageIsInteriorLocalLightBlocked(surfacePos, toLight / dist, dist, info.Extended.IesProfileIndex))
                        pls.Radiance = float3(0.0f, 0.0f, 0.0f);
                }
            }
        }
        return pls;
    }
};
#define PolymorphicLight DarnerPolymorphicLight
#include "V2SharcWorldAnchor.hlsli"

// Intercepts secondary specular/glass misses aimed below the horizon (`localDir.z < 0`) over
// open ocean beyond the 256 m seabed TLAS without modifying upstream `RTXPT-v2/PathTracer.hlsli`.
struct DarnerMissEnvMap
{
    EnvMap Base;
    static DarnerMissEnvMap make(EnvMap base)
    {
        DarnerMissEnvMap m;
        m.Base = base;
        return m;
    }
    float3 ToWorld(float3 dir) { return Base.ToWorld(dir); }
    float3 ToLocal(float3 dir) { return Base.ToLocal(dir); }
    float3 EvalLocal(float3 localDir, float lod = 0.0f)
    {
        float3 worldDir = Base.ToWorld(localDir);
#if !RTXPT_SHARC_TRAIN
        if (g_DarnerLastScatterOceanMiss && localDir.z < -1e-4f)
            return RageEvalAnalyticWaterMissRadiance(Base, g_DarnerLastScatterOrigin, worldDir, lod);
#endif
        float3 rad = Base.EvalLocal(localDir, lod);
        float3 zenRad = Base.Eval(float3(0.0f, 0.0f, 1.0f), 4.0f);
        return RageSanitizeSkyRadiance(rad, worldDir, zenRad);
    }
    float3 Eval(float3 worldDir, float lod = 0.0f)
    {
        return EvalLocal(ToLocal(worldDir), lod);
    }
};
namespace Bridge
{
    DarnerMissEnvMap CreateEnvMapWrapped()
    {
        return DarnerMissEnvMap::make(
            EnvMap::make(t_EnvironmentMap, s_EnvironmentMapSampler, RageEffectiveEnvMapParams()));
    }
}
#define EnvMap DarnerMissEnvMap
#define CreateEnvMap() CreateEnvMapWrapped()

#if (PATH_TRACER_MODE==PT_DENOISING_LAYERS_FILL || PATH_TRACER_MODE==PT_REFERENCE) && !RTXPT_SHARC_TRAIN
// Deterministic split-glass layer tracing for `PT_DENOISING_LAYERS_FILL` (`NEE-AT` & `ReSTIR DI/GI`,
// zero edits to `RTXPT-v2/`): when `BuildDenoisingLayers` split a pure delta glass pane (`plane 0`,
// zero non-delta diffuse/specular energy) into `plane 1` (transmission) and `plane 2` (Fresnel
// reflection), starting `Fill` at `plane 0` with 1 spp only picks low-Fresnel (`F ~ 0.04`) glass
// reflections ~4% of frames — starving sunlit beaches and ocean wave reflections behind sliding
// glass doors. Tracing `plane 1` (`thp = T_glass`) and `plane 2` (`thp = F_glass`) deterministically
// is 100% unbiased (`T * L_trans + F * L_refl`), eliminates 25x-70x MC variance spikes, and adds
// zero work on the ~98% of non-split pixels.
// For `PT_REFERENCE`, wrapping `RayGen_DarnerV2` flags opaque primary BVH misses (e.g. wind-swayed
// foliage where `t_RageDepth > 0` but `u_Depth <= 0`) with `alpha = 0` so `V2RefAccum` never
// contaminates the surface mean with raw `HandleMiss` cubemap sky.
#undef RAYGEN_ENTRY
#define RAYGEN_ENTRY DarnerOrigRayGen
#endif

#include "PathTracerSample.hlsl"

#if PATH_TRACER_MODE==PT_REFERENCE && !RTXPT_SHARC_TRAIN
[shader("raygeneration")]
void RayGen_DarnerV2()
{
    uint2 pixelPos = DispatchRaysIndex().xy;
    PathState path = PathTracer::EmptyPathInitialize(pixelPos, g_Const.ptConsts.camera.PixelConeSpreadAngle);
    PathTracer::SetupPathPrimaryRay(path, Bridge::computeCameraRay(pixelPos));

    PathTracer::WorkingContext workingContext = Bridge::GetWorkingContext();
    PathTracer::StartPixel(path, workingContext);

    float2 tMinMax = float2(0.0f, kMaxRayTravel);
    while (path.isActive())
    {
        nextHit(path, tMinMax, workingContext);
        postProcessHit(path, workingContext);
    }

    PathTracer::CommitPixel(path, workingContext);

    // Flag opaque primary BVH misses (e.g. wind-swayed foreground palm blades) with alpha=0
    // so `V2RefAccum.hlsl` skips raw `HandleMiss` sky instead of blending cyan sky into the leaf.
    // BUG-34/37: Flag animated moving pixels (`|t_RageMotion| > 0.25 px` on skinned peds/swaying
    // cloth) with `alpha = 2.0f` so `V2RefAccum.hlsl` resets history on moving objects (keeping
    // 64 spp sharp without smearing Jason's face/shorts across 12 live frames while stationary
    // world surfaces still accumulate the full 768 spp!).
    if (u_Depth[pixelPos] <= 0.0f && abs(t_RageDepth[pixelPos]) > 0.0f)
    {
        u_OutputColor[pixelPos] = float4(0.0f, 0.0f, 0.0f, 0.0f);
    }
    else
    {
        float2 mvPx = t_RageMotion[pixelPos];
        if (all(isfinite(mvPx)) && dot(mvPx, mvPx) > 0.16f)
        {
            float4 c = u_OutputColor[pixelPos];
            u_OutputColor[pixelPos] = float4(c.rgb, 2.0f);
        }
    }
}
#endif

#if PATH_TRACER_MODE==PT_DENOISING_LAYERS_FILL && !RTXPT_SHARC_TRAIN
[shader("raygeneration")]
void RayGen_DarnerV2()
{
    uint2 pixelPos = DispatchRaysIndex().xy;
#if ( (defined(RTXPT_SUB_SAMPLING_SCALE_X) && defined(RTXPT_SUB_SAMPLING_SCALE_Y)) && ( (RTXPT_SUB_SAMPLING_SCALE_X > 1) || (RTXPT_SUB_SAMPLING_SCALE_Y > 1) ) )
#if defined(RTXPT_SUB_SAMPLING_PATTERN)
    const uint subSamplingPattern = RTXPT_SUB_SAMPLING_PATTERN;
    const uint subSamplingBlockSize = RTXPT_SUB_SAMPLING_BLOCK_SIZE;
#else
    const uint subSamplingPattern = RTXPT_SUB_SAMPLING_PATTERN_BLOCK_JITTER;
    const uint subSamplingBlockSize = 0;
#endif
    if (!SubSampling_ThreadToPixel(pixelPos, uint2(RTXPT_SUB_SAMPLING_SCALE_X, RTXPT_SUB_SAMPLING_SCALE_Y), RTXPT_SUB_SAMPLING_RATE_NUM, subSamplingPattern, subSamplingBlockSize,
                                   SubSampling_FrameSeed(), g_Const.ptConsts.camera.ViewportSize, pixelPos))
        return;
#endif

    PathState path = PathTracer::EmptyPathInitialize(pixelPos, g_Const.ptConsts.camera.PixelConeSpreadAngle);
    const Ray camRay = Bridge::computeCameraRay(pixelPos);
    // `PT_DENOISING_LAYERS_FILL` restores Vertex 1 from `DenoisingLayer[0]` without calling
    // `Bridge::loadSurface(vertex 1)`, so initialize `g_DarnerPathInteriorWeight` and thin-sheet
    // translucent flags from the primary G-buffer here for Vertex-1 NEE sky/sun visibility!
    g_DarnerPathInteriorWeight = RageReadPrimaryInteriorWeight(pixelPos);
    g_DarnerCurVertexThinTrans = false;
    g_DarnerCurVertexN = float3(0.0f, 0.0f, 1.0f);
    if ((g_MiniConst.params2.z & 1u) != 0u
        && pixelPos.x < g_Const.ptConsts.imageWidth && pixelPos.y < g_Const.ptConsts.imageHeight)
    {
        uint pMatId = (uint)round(saturate(t_RageAlbedo[pixelPos].a) * 255.0f) & 31u;
        if (RageIsThinTranslucentMat(pMatId) && t_RageSpecular[pixelPos].a > 0.004f)
        {
            g_DarnerCurVertexThinTrans = true;
            float3 pn = RageDecodeGbufOct24Local(t_RageNormals[pixelPos].gba);
            if (dot(pn, -camRay.dir) < 0.0f)
                pn = -pn;
            g_DarnerCurVertexN = pn;
        }
    }
    bool hasOriginW = false;
    {
        float pHwD = abs(t_RageDepth[pixelPos]);
        float3 pW = float3(0.0f, 0.0f, 0.0f);
        if (pHwD > 0.0f && isfinite(pHwD))
        {
            float2 jit = g_Const.ptConsts.camera.Jitter;
            float2 uv = (float2(pixelPos) + 0.5f.xx + float2(-jit.x, jit.y)) * g_Const.view.viewportSizeInv;
            float4 clip = float4(uv.x * 2.0f - 1.0f, 1.0f - uv.y * 2.0f, pHwD, 1.0f);
            float4 world = mul(clip, g_Const.view.matClipToWorldNoOffset);
            if (abs(world.w) > 1e-6f && all(isfinite(world.xyz)))
            {
                pW = world.xyz / world.w;
                hasOriginW = true;
            }
        }
        g_DarnerPathOriginW = pW;
    }
    g_DarnerPathInMloRoom = RageReadPrimaryInMloRoom(pixelPos, g_DarnerPathInteriorWeight, g_DarnerPathOriginW, hasOriginW);
    if (g_DarnerPathInMloRoom)
        g_DarnerPathInteriorWeight = max(g_DarnerPathInteriorWeight, 1.0f);
    PathTracer::SetupPathPrimaryRay(path, camRay);

    PathTracer::WorkingContext workingContext = Bridge::GetWorkingContext();
    PathTracer::StartPixel(path, workingContext);

    bool splitDeltaGlass = false;
    if (g_Const.ptConsts.GetActiveDenoisingLayerCount() >= 3u)
    {
        uint b0 = workingContext.DenoisingLayers.GetBranchID(pixelPos, 0u);
        uint b1 = workingContext.DenoisingLayers.GetBranchID(pixelPos, 1u);
        uint b2 = workingContext.DenoisingLayers.GetBranchID(pixelPos, 2u);
        if (b0 != cDenoisingLayerInvalidBranchID && b0 != cDenoisingLayerEnqueuedBranchID
            && b1 != cDenoisingLayerInvalidBranchID && b1 != cDenoisingLayerEnqueuedBranchID
            && b2 != cDenoisingLayerInvalidBranchID && b2 != cDenoisingLayerEnqueuedBranchID
            && DenoisingLayerIsOnStablePath(b1, b0)
            && DenoisingLayerIsOnStablePath(b2, b0))
        {
            DenoisingLayer sp0 = workingContext.DenoisingLayers.LoadDenoisingLayer(pixelPos, 0u);
            float3 d0, s0;
            UnpackTwoFp32ToFp16(sp0.DenoiserPackedBSDFEstimate, d0, s0);
            if (!any(d0 > 1e-4f))
                splitDeltaGlass = true;
        }
    }

    // Single unified path-tracing loop (eliminates 3x code duplication & cuts Fill RGS DXIL by ~60%).
    // Note: `g_DarnerV1BentConeDiffVis` is computed inside `rtxpt_fill_chs` (`Bridge::loadSurface`)
    // because `FirstHitFromVBuffer` invokes ClosestHit for Vertex 1 (static globals don't cross SER).
    // BUG-70a: On smooth colored primary clearcoat (`matId 1/13..17`, `coatW > 0.25`, `coatRough < 0.12`,
    // `Luminance(g0.rgb) > 0.015`, `< 3%` of pixels on car scenes, `0%` indoors), split Vertex 1 into
    // 2 deterministic unbiased branches (Coat + V1 NEE, then Base under-coat with V1 NEE skipped) so
    // colored car doors get 100% spatial mirror-clearcoat pixel coverage for DLSS-RR (`E[B1+B2] == E[Ref]`)!
    bool splitClearcoat = false;
    if (!splitDeltaGlass && (g_MiniConst.params2.z & 1u) != 0u
        && pixelPos.x < g_Const.ptConsts.imageWidth && pixelPos.y < g_Const.ptConsts.imageHeight)
    {
        float4 ccG0 = t_RageAlbedo[pixelPos];
        uint ccMat = (uint)round(saturate(ccG0.a) * 255.0f) & 31u;
        if ((ccMat == 1u || (ccMat >= 13u && ccMat <= 17u))
            && dot(ccG0.rgb, float3(0.2126f, 0.7152f, 0.0722f)) > 0.015f)
        {
            uint ccG2a = (uint)round(saturate(t_RageSpecular[pixelPos].a) * 255.0f);
            bool cc44 = (ccMat == 15u || ccMat == 16u);
            float ccW = saturate((cc44 ? ((float)(ccG2a & 0x0Fu) * (1.0f / 15.0f)) : ((float)(ccG2a & 0x7Fu) * (1.0f / 127.0f)))
                * (1.0f - saturate(t_RageExtra3[pixelPos].y)));
            float4 ccE4 = t_RageExtra4[pixelPos];
            float ccR = cc44
                ? ((float)((ccG2a >> 4u) & 0x0Fu) * (1.0f / 15.0f))
                : ((ccMat == 1u) ? saturate(ccE4.r) : ((ccMat == 14u) ? saturate(ccE4.a) : saturate(ccE4.g)));
            if (ccW > 0.25f && ccR < 0.12f)
                splitClearcoat = true;
        }
    }

    const uint startLi = splitDeltaGlass ? 1u : 0u;
    const uint endLi   = splitDeltaGlass ? 2u : 0u;
    g_DarnerV1BentConeDiffVis = 1.0f;
    if (splitClearcoat)
    {
        float2 tMinMax1 = FirstHitFromVBuffer(path, 0u, workingContext);
        path.packedCounters = (path.packedCounters & 0x00FFFFFFu) | (1u << 24u);
        while (path.isActive())
            nextHit(path, tMinMax1, workingContext);
        float4 coatL = path.GetL();

        PathState path2 = PathTracer::EmptyPathInitialize(pixelPos, g_Const.ptConsts.camera.PixelConeSpreadAngle);
        PathTracer::SetupPathPrimaryRay(path2, camRay);
        float2 tMinMax2 = FirstHitFromVBuffer(path2, 0u, workingContext);
        path2.packedCounters = (path2.packedCounters & 0x00FFFFFFu) | (2u << 24u);
        while (path2.isActive())
            nextHit(path2, tMinMax2, workingContext);
        path.SetL(coatL + path2.GetL());
        PathTracer::CommitPixel(path, workingContext);
    }
    else
    {
        [loop]
        for (uint li = startLi; li <= endLi; ++li)
        {
            if (li > startLi)
            {
                path = PathTracer::EmptyPathInitialize(pixelPos, g_Const.ptConsts.camera.PixelConeSpreadAngle);
                PathTracer::SetupPathPrimaryRay(path, camRay);
            }
            float2 tMinMax = FirstHitFromVBuffer(path, li, workingContext);
            while (path.isActive())
            {
                nextHit(path, tMinMax, workingContext);
            }
            PathTracer::CommitPixel(path, workingContext);
        }
    }
}
#endif

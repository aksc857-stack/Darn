// Clean D3D12 wrapper compiling unmodified upstream NVIDIA RTXDI passes against RTXPT-v2 v1.9.0 headers
// and our clean GTA VI `PathTracerBridgeDonut.hlsli` (ZERO edits to `RTXPT-v2/` or `RTXPT/`!).
#pragma pack_matrix(row_major)
#define DARNER_RTXDI_PASS 1
#define NON_PATH_TRACING_PASS 1
#define USE_RAY_QUERY 1
#define RTXDI_ENABLE_PRESAMPLING 1
#define RTXDI_REGIR_MODE 0

// Match `RtxdiApplicationBridge.hlsli:36-44` before pre-including `PolymorphicLight.hlsli`.
#define POLYLIGHT_OVERRIDE_CONFIG
#define POLYLIGHT_SPHERE_ENABLE         1
#define POLYLIGHT_POINT_ENABLE          1
#define POLYLIGHT_TRIANGLE_ENABLE       1
#define POLYLIGHT_DIRECTIONAL_ENABLE    1
#define POLYLIGHT_ENV_ENABLE            1
#define POLYLIGHT_QT_ENV_ENABLE         0
#define POLYLIGHT_LIGHT_CLUSTER         0
#define POLYLIGHT_CONFIGURED

// Pre-include RTXPT-v2 v1.9.0 headers so RTXDI resolves against v1.9.0 `DenoisingLayers` & `StandardBSDF`.
#include <donut/shaders/utils.hlsli>
#include "Bindings/ShaderResourceBindings.hlsli"
#include "Bindings/ReSTIRBindings.hlsli"
#include "Misc/GBufferHelpers.hlsli"
#include "PathTracerBridgeDonut.hlsli"

// Non-invasive cloud-shadow & light-clip wrapper around upstream `PolymorphicLight` (zero edits to
// `RTXPT/` or `RTXPT-v2/`):
// - At `STAGE == 0` (`PresampleLights`): packs GTA VI's 16-bit `clip_idx` (`IesProfileIndex`) into
//   the unused upper 16 bits of `data2.w` (`LogRadiance >> 16`) for all non-spot lights (point,
//   capsule, rect, non-spot LOD), so ~90% of lights stay in the L1-coherent 32B `u_RisLightDataBuffer`
//   instead of busting cache with random `t_LightDataBuffer` gathers while preserving exact `R_max`,
//   clip planes, barn doors, and fixture `owner_key`! Only true spotlights fall back to 48B loads.
// - At `STAGE >= 2`: modulates directional sun by live volumetric cloud shadows and local/LOD
//   lights by exact `RageEvalLightClipAtten`.
struct DarnerPolymorphicLight
{
    static PolymorphicLightType DecodeType(const PolymorphicLightInfoFull info)
    {
        return PolymorphicLight::DecodeType(info);
    }
    static bool PackCompactInfo(const PolymorphicLightInfoFull info, out uint4 data1, out uint4 data2)
    {
        // Real spotlights need `Extended.PrimaryAxis` + `CosConeAngleAndSoftness` and cannot fit in 32B.
        // Non-spot lights that only set `kPolymorphicLightShapingEnableBit` for `attach_clip_index`
        // carry a sentinel all-pass cone (`cosConeAngle == -2.0f < -1.1f`) and pack cleanly!
        bool isRealSpot = info.Base.HasLightShaping()
            && (f16tof32(info.Extended.CosConeAngleAndSoftness) >= -1.1f);
        if (isRealSpot || info.Extended.IesProfileIndex > 0xFFFFu)
        {
            data1 = 0u;
            data2 = 0u;
            return false;
        }
        data1.xyz = asuint(info.Base.Center.xyz);
        data1.w = info.Base.ColorTypeAndFlags & ~kPolymorphicLightShapingEnableBit;
        data2.x = info.Base.Direction1;
        data2.y = info.Base.Direction2;
        data2.z = info.Base.Scalars;
        data2.w = (info.Base.LogRadiance & 0xFFFFu) | ((info.Extended.IesProfileIndex & 0xFFFFu) << 16u);
        return true;
    }
    static PolymorphicLightInfoFull UnpackCompactInfo(const uint4 data1, const uint4 data2)
    {
        PolymorphicLightInfoFull info = PolymorphicLight::UnpackCompactInfo(data1, data2);
        info.Extended.IesProfileIndex = data2.w >> 16u;
        info.Base.LogRadiance = data2.w & 0xFFFFu;
        return info;
    }
    static float GetWeightForVolume(const PolymorphicLightInfoFull info, float3 volumeCenter, float volumeRadius)
    {
        return PolymorphicLight::GetWeightForVolume(info, volumeCenter, volumeRadius);
    }
    static float GetPower(const PolymorphicLightInfoFull info)
    {
        return PolymorphicLight::GetPower(info);
    }
    static PolymorphicLightSample CalcSample(const PolymorphicLightInfoFull info, const float2 uv, const float3 surfacePos)
    {
        PolymorphicLightSample pls = PolymorphicLight::CalcSample(info, uv, surfacePos);
        PolymorphicLightType lt = PolymorphicLight::DecodeType(info);
        if (lt == PolymorphicLightType::kTriangle && info.Extended.IesProfileIndex != 0u)
            pls.LightSampleableByBSDF = false;
        if (lt == PolymorphicLightType::kDirectional)
        {
            g_DarnerVisLightClipIdx = 0u;
            RageSetHairNeeParams(true, 1.0f, 0u, 600.0f);
            pls.Radiance *= RageEvalCloudShadow(surfacePos);
        }
        else if (lt == PolymorphicLightType::kEnvironmentQuad)
        {
            g_DarnerVisLightClipIdx = 0u;
            RageSetHairNeeParams(false, 0.0f, 0u, 1e5f);
        }
        else
        {
            if (lt == PolymorphicLightType::kSphere && info.Extended.IesProfileIndex != 0u)
            {
                RageLightClipData capCd = t_RageLightClips[info.Extended.IesProfileIndex - 1u];
                if ((capCd.meta.z & 3u) == 2u
                    && (capCd.meta.w & 4u) != 0u
                    && (capCd.ownerKeysBias.w & (1u << 20u)) == 0u)
                {
                    float3 capCenter = capCd.lightPosInvRmaxSq.xyz;
                    float capHalfLen = capCd.barnDoors.x;
                    float tSeg = clamp(dot(surfacePos - capCenter, capCd.dirFade.xyz), -capHalfLen, capHalfLen);
                    float3 pClosest = capCenter + capCd.dirFade.xyz * tSeg;
                    float3 toClosest = pClosest - surfacePos;
                    float d2Closest = max(dot(toClosest, toClosest), 1e-4f);
                    float rBulbSq = asfloat(capCd.meta.y);
                    float rBulb2 = (isfinite(rBulbSq) && rBulbSq > 0.0f) ? rBulbSq : 2.5e-5f;
                    float rProxy = max(f16tof32(info.Base.Scalars), 1e-4f);
                    pls.Position = pClosest;
                    pls.Normal = toClosest * (-rsqrt(d2Closest));
                    pls.Radiance *= (3.14159265f * rProxy * rProxy * pls.SolidAnglePdf) / max(rBulb2 + d2Closest, 1e-4f);
                }
            }
            RageRecordSampledLightClip(pls.Position, info.Extended.IesProfileIndex);
            float distToL = length(pls.Position - surfacePos);
            RageSetHairNeeParams(true, 0.0f, info.Extended.IesProfileIndex, distToL);
            if (info.Extended.IesProfileIndex != 0u)
            {
                pls.Radiance *= RageEvalLightClipAtten(
                    info.Extended.IesProfileIndex,
                    surfacePos,
                    info.Extended.CosConeAngleAndSoftness,
                    pls.Position,
                    lt == PolymorphicLightType::kTriangle);
            }
        }
        return pls;
    }
};
#define PolymorphicLight DarnerPolymorphicLight

#if DARNER_RTXDI_STAGE >= 2
// Continues an RTXDI visibility ray (`GetConservativeVisibility` / `GetFinalVisibility`) across
// up to 3 transparent-glass (`RageGlassShadowTransmittance`) or bit-13 back-face layers so
// ReSTIR DI, ReSTIR GI, and ReSTIR PT match `NEE-AT` and `Reference` 1:1 (zero edits to `RTXPT-v2/`).
inline bool DarnerRtxdiGlassContinuationOccluded(
    RaytracingAccelerationStructure accelStruct,
    RayDesc ray,
    uint instId,
    uint instContrib,
    uint geomIdx,
    uint primIdx,
    float2 bary,
    float hitT,
    bool frontFace)
{
    bool isSun = (ray.TMax > 250.0f);
    uint activeClipIdx = isSun ? 0u : RageResolveVisLightClip(ray);
    float nearBias = isSun ? 0.0f : RageLightShadowNearBias(activeClipIdx);
    if (nearBias > 0.0f)
    {
        ray.TMax = max(ray.TMin + 1e-4f, ray.TMax - nearBias);
        if (hitT >= ray.TMax)
            return false;
    }
    uint hitRoute = RageRouteIndex(instContrib, geomIdx);
    bool skipOwner = !isSun && RageIsLightOwnerFixtureHit(activeClipIdx, instId, instContrib);
    bool skipBit13 = !frontFace && hitT < 0.40f
        && RageHasBackfaceSkipBit13(instContrib, geomIdx);
    bool skipLocBack = !isSun && !frontFace && (hitT < 0.04f || (ray.TMax - hitT) < 0.12f);
    float glassT = RageGlassShadowTransmittance(hitRoute, primIdx, bary);
    bool skipGlass = (glassT > 0.0f)
        && (RageShadowStochasticRand(ray.Origin, isSun ? 0x51A7E29Du : 0x62B8F3AEu) < glassT);
    if (!skipOwner && !skipBit13 && !skipLocBack && !skipGlass)
        return true;

    bool isHairReceiver = RageIsPrimaryHairOrigin(ray.Origin);
    uint mask = RageVisRayMask(ray, isHairReceiver);
    RayDesc curRay = ray;
    curRay.TMin = hitT + 0.002f;
    if (curRay.TMin >= curRay.TMax)
        return false;

#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> cq;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH> cq;
#endif
    uint rflags = RAY_FLAG_NONE;
    [loop]
    for (uint attempt = 1u; attempt < 8u; ++attempt)
    {
        cq.TraceRayInline(accelStruct, rflags, mask, curRay);
        while (cq.Proceed())
        {
            if (cq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
            {
                bool commit;
                if (isSun)
                {
                    float3 hp = curRay.Origin + curRay.Direction * cq.CandidateTriangleRayT();
                    commit = RageAlphaTestShadow(
                        cq.CandidateInstanceID(),
                        cq.CandidateInstanceContributionToHitGroupIndex(),
                        cq.CandidateGeometryIndex(),
                        cq.CandidatePrimitiveIndex(),
                        cq.CandidateTriangleBarycentrics(),
                        0.25f,
                        hp);
                }
                else
                {
                    commit = RageAlphaTest(
                        cq.CandidateInstanceID(),
                        cq.CandidateInstanceContributionToHitGroupIndex(),
                        cq.CandidateGeometryIndex(),
                        cq.CandidatePrimitiveIndex(),
                        cq.CandidateTriangleBarycentrics(),
                        0.25f,
                        true);
                }
                if (commit)
                    cq.CommitNonOpaqueTriangleHit();
            }
        }
        if (cq.CommittedStatus() != COMMITTED_TRIANGLE_HIT)
            return false;
        float cHitT = cq.CommittedRayT();
        bool cBack = !cq.CommittedTriangleFrontFace();
        uint cRoute = RageRouteIndex(cq.CommittedInstanceContributionToHitGroupIndex(), cq.CommittedGeometryIndex());
        bool cOwner = !isSun && RageIsLightOwnerFixtureHit(
            activeClipIdx,
            cq.CommittedInstanceID(),
            cq.CommittedInstanceContributionToHitGroupIndex());
        bool cBit13 = cBack && cHitT < 0.40f
            && RageHasBackfaceSkipBit13(cq.CommittedInstanceContributionToHitGroupIndex(), cq.CommittedGeometryIndex());
        bool cLocBack = !isSun && cBack && (cHitT < 0.04f || (ray.TMax - cHitT) < 0.12f);
        float cGlassT = RageGlassShadowTransmittance(cRoute, cq.CommittedPrimitiveIndex(), cq.CommittedTriangleBarycentrics());
        bool cSkip = (cGlassT > 0.0f)
            && (RageShadowStochasticRand(ray.Origin, (isSun ? 0x51A7E29Du : 0x62B8F3AEu) ^ attempt) < cGlassT);
        if (cOwner || cBit13 || cLocBack || cSkip)
        {
            curRay.TMin = cHitT + 0.002f;
            if (curRay.TMin >= curRay.TMax)
                return false;
            continue;
        }
        return true;
    }
    return false;
}
// Match GTA VI `Bridge::traceVisibilityRay` cleanly with zero upstream edits to `RTXPT/`:
// - Distant/sun rays (`TMax > 250 m`): `0xF5` (`0xE5 | 0x10`) with exact `site0_commits` 3x4 shadow-card projection.
// - Local-light rays (`TMax <= 250 m`): double-sided `0xD5` + targeted back-face continuation (`< 4 cm` self / `< 12 cm` fixture).
#define TraceRayInline(as, flags, mask, rayDesc) \
    TraceRayInline(as, (flags), ((mask) & RageVisRayMask(rayDesc, RageIsPrimaryHairOrigin((rayDesc).Origin))), RageAdjustPrimaryVisTMin(rayDesc))
#define CANDIDATE_NON_OPAQUE_TRIANGLE \
    CANDIDATE_NON_OPAQUE_TRIANGLE && ((g_DarnerShadowHitPos = (ray).Origin + (ray).Direction * rayQuery.CandidateTriangleRayT(), g_DarnerHasShadowHitPos = true))
#define COMMITTED_TRIANGLE_HIT \
    COMMITTED_TRIANGLE_HIT && DarnerRtxdiGlassContinuationOccluded(SceneBVH, ray, rayQuery.CommittedInstanceID(), rayQuery.CommittedInstanceContributionToHitGroupIndex(), rayQuery.CommittedGeometryIndex(), rayQuery.CommittedPrimitiveIndex(), rayQuery.CommittedTriangleBarycentrics(), rayQuery.CommittedRayT(), rayQuery.CommittedTriangleFrontFace())
#endif

#if DARNER_RTXDI_STAGE == 0
#include "RTXDI/PresampleLights.hlsl"
#elif DARNER_RTXDI_STAGE == 1
#include "RTXDI/PresampleEnvironmentMap.hlsl"
#elif DARNER_RTXDI_STAGE == 2
#include "RTXDI/GenerateInitialSamples.hlsl"
#elif DARNER_RTXDI_STAGE == 3
#include "RTXDI/TemporalResampling.hlsl"
#elif DARNER_RTXDI_STAGE == 4
#include "RTXDI/SpatialResampling.hlsl"
#elif DARNER_RTXDI_STAGE == 5
#include "RTXDI/DIFinalShading.hlsl"
#elif DARNER_RTXDI_STAGE == 6
#include "RTXDI/GITemporalResampling.hlsl"
#elif DARNER_RTXDI_STAGE == 7
#include "RTXDI/GISpatialResampling.hlsl"
#elif DARNER_RTXDI_STAGE == 8
#include "RTXDI/GIFinalShading.hlsl"
#elif DARNER_RTXDI_STAGE == 9
#include "RTXDI/FusedDIGIFinalShading.hlsl"
#endif

STATIC_ASSERT(sizeof(RtxdiBridgeConstants) == 1936);


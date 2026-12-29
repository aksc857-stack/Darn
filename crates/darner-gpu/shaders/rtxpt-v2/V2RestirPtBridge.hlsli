// Official Upstream NVIDIA RTXDI ReSTIR PT Enhanced Bridge (`V2RestirPtBridge.hlsli`).
// Implements the complete `RAB_*` callback contract for unmodified `RTXPT/External/Rtxdi/Include/Rtxdi/PT/*.hlsli`
// directly on GTA VI's `SceneBVH`, `RageGeometry.hlsli`, `StandardBSDF`, DXR 1.2 Hardware OMM, and
// `ResourceDescriptorHeap` bindless textures — ZERO edits to `RTXPT-v2/` or `RTXPT/`.

#ifndef __V2_RESTIR_PT_BRIDGE_HLSLI__
#define __V2_RESTIR_PT_BRIDGE_HLSLI__

#pragma pack_matrix(row_major)
#define DARNER_RTXDI_PASS 1
#define NON_PATH_TRACING_PASS 1
#define USE_RAY_QUERY 1
#define RTXDI_ENABLE_PRESAMPLING 1
#define RTXDI_REGIR_MODE 0

// PolymorphicLight config matching `RtxdiApplicationBridge.hlsli`.
#define POLYLIGHT_OVERRIDE_CONFIG
#define POLYLIGHT_SPHERE_ENABLE         1
#define POLYLIGHT_POINT_ENABLE          1
#define POLYLIGHT_TRIANGLE_ENABLE       1
#define POLYLIGHT_DIRECTIONAL_ENABLE    1
#define POLYLIGHT_ENV_ENABLE            1
#define POLYLIGHT_QT_ENV_ENABLE         0
#define POLYLIGHT_LIGHT_CLUSTER         0
#define POLYLIGHT_CONFIGURED

// Pre-include RTXPT-v2 v1.9.0 headers (`DenoisingLayers`, `StandardBSDF`, `GBufferHelpers`, `PathTracerBridgeDonut`).
#include <donut/shaders/utils.hlsli>
#include <donut/shaders/bindless.h>
#include <donut/shaders/binding_helpers.hlsli>
#include "Bindings/ShaderResourceBindings.hlsli"
#include "Bindings/ReSTIRBindings.hlsli"
#include "Misc/GBufferHelpers.hlsli"
#include "PathTracerBridgeDonut.hlsli"
#include "RageMaterial.hlsli"

// Upstream RTXDI DI/PT parameters + native `RTXDI_RandomSamplerState` (seed + index).
#include "RTXDI/ShaderParameters.h"
#include <Rtxdi/PT/ReSTIRPTParameters.h>
#include <Rtxdi/Utils/RandomSamplerState.hlsli>
#include <Rtxdi/Utils/BrdfRaySample.hlsli>
#include <Rtxdi/Utils/SampledLightData.hlsli>

// Dedicated 256-byte constant buffer (`b6`) for ReSTIR PT Enhanced.
struct RestirPtConstants
{
    RTXDI_PTParameters pt;
    float4 cameraPos;         // (0,0,0,0) in camera-relative space
    float4 prevCameraPos;     // (-deltaCam, duplicationEnabled)
    float4 prevPrevCameraPos; // (-deltaCamPrev, 0)
};
STATIC_ASSERT(sizeof(RestirPtConstants) == 256);

// Shared RTXDI SRVs (`t21..t26`, table 4) + UAVs (`u13..u18`, table 7) + CBVs (`b5`, `b6`).
StructuredBuffer<PolymorphicLightInfoFull> t_LightDataBuffer    : register(t21);
Buffer<float2> t_NeighborOffsets                                : register(t22);
Buffer<uint> t_LightIndexMappingBuffer                          : register(t23);
Texture2D t_LocalLightPdfTexture                                : register(t25);
StructuredBuffer<uint> t_GeometryInstanceToLight                : register(t26);

RWStructuredBuffer<RTXDI_PackedDIReservoir> u_LightReservoirs   : register(u13);
RWStructuredBuffer<RTXDI_PackedGIReservoir> u_GIReservoirs      : register(u14);
RWBuffer<uint2> u_RisBuffer                                     : register(u15);
RWBuffer<uint4> u_RisLightDataBuffer                            : register(u16);
RWStructuredBuffer<RTXDI_PackedPTReservoir> u_PTReservoirs      : register(u17);
RWTexture2D<uint> u_PTDuplicationMap                            : register(u18);

ConstantBuffer<RtxdiBridgeConstants> g_RtxdiBridgeConst         : register(b5);
ConstantBuffer<RestirPtConstants> g_RestirPtConst               : register(b6);

#define RTXDI_RIS_BUFFER u_RisBuffer
#define RTXDI_LIGHT_RESERVOIR_BUFFER u_LightReservoirs
#define RTXDI_NEIGHBOR_OFFSETS_BUFFER t_NeighborOffsets
#define RTXDI_GI_RESERVOIR_BUFFER u_GIReservoirs
#define RTXDI_PT_RESERVOIR_BUFFER u_PTReservoirs
#define RTXDI_ENVIRONMENT_MAP t_EnvironmentMap
#define IES_SAMPLER s_EnvironmentMapSampler
#define RAB_DISTANT_LIGHT_DISTANCE DISTANT_LIGHT_DISTANCE

// Upstream `PolymorphicLightRTXDI.hlsli` for `PolymorphicLight::CalcSample` + `EnvironmentLight::CalcSample`.
#include "RTXDI/PolymorphicLightRTXDI.hlsli"

// --- Core RAB types for RTXDI ReSTIR PT ---
typedef PathTracerCollectedSurfaceData RAB_Surface;
typedef PolymorphicLightInfoFull RAB_LightInfo;
typedef RTXDI_RandomSamplerState RAB_RandomSamplerState;

struct RAB_LightSample
{
    float3 position;
    float3 normal;
    float3 radiance;
    float solidAnglePdf;
    PolymorphicLightType lightType;
};

struct RAB_RayPayload
{
    float committedRayT;
    uint hit;
    uint instanceID;
    uint instanceIndex;
    uint instanceContrib;
    uint geometryIndex;
    uint primitiveIndex;
    uint frontFace;
    float2 barycentrics;
    float3x4 objToWorld;
};

struct RAB_PathTracerUserData
{
    uint16_t pathType;
    uint2 pixelPos;
    float firstHitT;
};

inline void RAB_PathTracerUserDataSetPathType(inout RAB_PathTracerUserData ptud, uint16_t pathType)
{
    ptud.pathType = pathType;
}

inline float RAB_RayPayloadGetCommittedHitT(RAB_RayPayload rp)
{
    return rp.committedRayT;
}

inline RAB_Surface RAB_EmptySurface() { return PathTracerCollectedSurfaceData::makeEmpty(); }
inline RAB_LightInfo RAB_EmptyLightInfo() { return (RAB_LightInfo)0; }
inline RAB_LightSample RAB_EmptyLightSample() { return (RAB_LightSample)0; }
inline bool RAB_IsSurfaceValid(RAB_Surface s) { return !s.isEmpty(); }
inline float3 RAB_GetSurfaceWorldPos(RAB_Surface s) { return s.GetPosW(); }
inline float3 RAB_GetSurfaceNormal(RAB_Surface s) { return s.GetNormal(); }
inline float3 RAB_GetSurfaceViewDir(RAB_Surface s) { return s.GetView(); }
inline float RAB_GetSurfaceRoughness(RAB_Surface s) { return s.GetRoughness(); }
inline float RAB_GetSurfaceLinearDepth(RAB_Surface s) { return s.GetViewDepth(); }
inline RAB_Surface RAB_GetMaterial(RAB_Surface s) { return s; }

inline void RAB_SetSurfaceWorldPos(inout RAB_Surface s, float3 p) { s._posW = p; }
inline void RAB_SetSurfaceNormal(inout RAB_Surface s, float3 n) { s._N = n; }

inline float3 RAB_LightSamplePosition(RAB_LightSample ls) { return ls.position; }
inline float3 RAB_LightSampleRadiance(RAB_LightSample ls) { return ls.radiance; }
inline float RAB_LightSampleSolidAnglePdf(RAB_LightSample ls) { return ls.solidAnglePdf; }

inline int2 RAB_ClampSamplePositionIntoView(int2 pixelPosition, bool previousFrame)
{
    return clamp(pixelPosition, int2(0, 0), int2(g_Const.ptConsts.imageWidth, g_Const.ptConsts.imageHeight) - 1);
}

inline RAB_Surface RAB_GetGBufferSurface(int2 pixelPosition, bool previousFrame)
{
    if (any(pixelPosition < 0) || pixelPosition.x >= (int)g_Const.ptConsts.imageWidth || pixelPosition.y >= (int)g_Const.ptConsts.imageHeight)
        return PathTracerCollectedSurfaceData::makeEmpty();
    const uint idxPingPong = (g_Const.ptConsts.frameIndex % 2u) == (uint)previousFrame ? 1u : 0u;
    const uint idx = GenericTSPixelToAddress(uint2(pixelPosition), idxPingPong, g_Const.ptConsts.genericTSLineStride, g_Const.ptConsts.genericTSPlaneStride);
    RAB_Surface s = RunDecompress(u_SurfaceData[idx]);
    // Shift previous-frame camera-relative surface into current-frame camera-relative coordinates.
    if (previousFrame && !s.isEmpty())
    {
        s._posW += g_RestirPtConst.prevCameraPos.xyz; // prevCameraPos.xyz = -deltaCam
    }
    else if (!previousFrame && !s.isEmpty())
    {
        uint2 upx = uint2(pixelPosition);
        float iw = RageReadPrimaryInteriorWeight(upx);
        g_DarnerPathOriginW = s.GetPosW();
        bool inMlo = RageReadPrimaryInMloRoom(upx, iw, g_DarnerPathOriginW, true);
        g_DarnerPathInMloRoom = inMlo;
        g_DarnerPathInteriorWeight = inMlo ? max(iw, 1.0f) : iw;
        g_DarnerScatterBlockedInteriorSky = false;
        g_DarnerCurVertexThinTrans = (s._data.DiffuseTransmission() > 0.004f);
        g_DarnerCurVertexN = s.GetFaceNCorrected();
        // `RunCompress`/`RunDecompress` strips custom `DARNER_BSDF_CLASS_SHEEN` metadata on
        // `matId == 5` translucent lampshades/curtains (`trans = 0`, `darnerAux = mat5Trans`).
        // Restore the exact retail backlit BSDF from live primary G-buffer so ReSTIR PT lights
        // lampshades & curtains identically to `NEE-AT` and `Reference`!
        if ((g_MiniConst.params2.z & 1u) != 0u)
        {
            float4 pG0 = t_RageAlbedo[upx];
            uint pMatId = (uint)round(saturate(pG0.a) * 255.0f) & 31u;
            if (pMatId == 5u && t_RageSpecular[upx].a > 0.004f)
            {
                RageDecodedMaterial pm = RageDecodeGBufferMaterial(
                    pG0,
                    t_RageNormals[upx],
                    t_RageSpecular[upx],
                    t_RageExtra3[upx],
                    t_RageExtra4[upx],
                    s.GetView(),
                    t_RageWetness[upx]);
                if (pm.darnerMatClass == DARNER_BSDF_CLASS_SHEEN && pm.darnerAux > 0.004f)
                {
                    // `PathTracerCollectedSurfaceData::Eval()` & `FalcorBSDF::sample()` in ReSTIR PT
                    // read `diffTrans` & `transmissionColor`: map exact retail `a9a0b814` Burley
                    // backlit transmission `burleyT * 1.5` so curtains & lampshades match NEE-AT/Ref!
                    float t5 = pm.darnerAux;
                    float t52 = saturate(2.0f * t5);
                    float u5 = exp2((0.09137069f * t52 * t52 - 0.09617967f) / max(1e-4f, 0.2f * t5));
                    float burley5 = 0.25f * u5 * (u5 * u5 + 3.0f);
                    pm.darnerMatClass = DARNER_BSDF_CLASS_STANDARD;
                    pm.translucency = saturate(burley5 * 1.5f);
                    pm.transmissionColor = pm.diffuse;
                }
                s._data = RageMakeStandardBSDF(pm);
                s._mtl.packedData = DarnerPackShadingClass(s._mtl.packedData, pm.darnerMatClass, pm.darnerAux, pm.darnerParam6);
                g_DarnerCurVertexThinTrans = true;
            }
        }
    }
    return s;
}

inline RAB_LightInfo RAB_LoadLightInfo(uint index, bool previousFrame)
{
    return t_LightDataBuffer[index];
}

inline int RAB_TranslateLightIndex(uint lightIndex, bool currentToPrevious)
{
    uint mappedPlusOne = t_LightIndexMappingBuffer[lightIndex];
    return int(mappedPlusOne) - 1;
}

inline void RAB_GetLightDirDistance(RAB_Surface surface, RAB_LightSample lightSample, out float3 o_lightDir, out float o_lightDistance)
{
    if (lightSample.lightType == PolymorphicLightType::kEnvironment)
    {
        o_lightDir = -lightSample.normal;
        o_lightDistance = DISTANT_LIGHT_DISTANCE;
    }
    else if (lightSample.lightType == PolymorphicLightType::kDirectional)
    {
        o_lightDir = normalize(lightSample.position);
        o_lightDistance = DISTANT_LIGHT_DISTANCE;
    }
    else
    {
        float3 toLight = lightSample.position - surface.GetPosW();
        o_lightDistance = length(toLight);
        o_lightDir = o_lightDistance > 1e-6f ? (toLight / o_lightDistance) : float3(0.0f, 0.0f, 1.0f);
    }
}

inline RAB_LightSample RAB_SamplePolymorphicLight(RAB_LightInfo lightInfo, RAB_Surface surface, float2 uv)
{
    PolymorphicLightSample pls = PolymorphicLight::CalcSample(lightInfo, uv, surface.GetPosW());
    RAB_LightSample ls;
    ls.lightType = PolymorphicLight::DecodeType(lightInfo);
    if (ls.lightType == PolymorphicLightType::kDirectional)
    {
        g_DarnerVisLightClipIdx = 0u;
        RageSetHairNeeParams(true, 1.0f, 0u, 600.0f);
        float3 toLight = normalize(pls.Position);
        ls.position = surface.GetPosW() + toLight * DISTANT_LIGHT_DISTANCE;
        ls.normal = -toLight;
        pls.Radiance *= RageEvalCloudShadow(surface.GetPosW());
        if (g_DarnerPathInMloRoom && any(pls.Radiance > 0.0f)
            && RageIsInteriorDistantLightBlocked(surface.GetPosW(), toLight, false))
        {
            pls.Radiance = float3(0.0f, 0.0f, 0.0f);
        }
    }
    else if (ls.lightType == PolymorphicLightType::kEnvironmentQuad || ls.lightType == PolymorphicLightType::kEnvironment)
    {
        g_DarnerVisLightClipIdx = 0u;
        RageSetHairNeeParams(false, 0.0f, 0u, 1e5f);
        ls.position = pls.Position;
        ls.normal = pls.Normal;
        pls.Radiance *= RageEvalSkyModifiers(surface.GetPosW(), g_DarnerPathInteriorWeight);
        float3 skyDir = (ls.lightType == PolymorphicLightType::kEnvironment) ? (-pls.Normal) : normalize(pls.Position - surface.GetPosW());
        if (g_DarnerPathInMloRoom && any(pls.Radiance > 0.0f)
            && RageIsInteriorDistantLightBlocked(surface.GetPosW(), skyDir, true))
        {
            pls.Radiance = float3(0.0f, 0.0f, 0.0f);
        }
    }
    else
    {
        if (ls.lightType == PolymorphicLightType::kSphere && lightInfo.Extended.IesProfileIndex != 0u)
        {
            const uint ci = lightInfo.Extended.IesProfileIndex - 1u;
            const uint4 capMeta = t_RageLightClips[ci].meta;
            if ((capMeta.z & 3u) == 2u
                && (capMeta.w & 4u) != 0u
                && (t_RageLightClips[ci].ownerKeysBias.w & (1u << 20u)) == 0u)
            {
                float3 surfacePos = surface.GetPosW();
                float3 capCenter = t_RageLightClips[ci].lightPosInvRmaxSq.xyz;
                float capHalfLen = t_RageLightClips[ci].barnDoors.x;
                float3 capDir = t_RageLightClips[ci].dirFade.xyz;
                float tSeg = clamp(dot(surfacePos - capCenter, capDir), -capHalfLen, capHalfLen);
                float3 pClosest = capCenter + capDir * tSeg;
                float3 toClosest = pClosest - surfacePos;
                float d2Closest = max(dot(toClosest, toClosest), 1e-4f);
                float rBulbSq = asfloat(capMeta.y);
                float rBulb2 = (isfinite(rBulbSq) && rBulbSq > 0.0f) ? rBulbSq : 2.5e-5f;
                float rProxy = max(f16tof32(lightInfo.Base.Scalars), 1e-4f);
                pls.Position = pClosest;
                pls.Normal = toClosest * (-rsqrt(d2Closest));
                pls.Radiance *= (3.14159265f * rProxy * rProxy * pls.SolidAnglePdf) / max(rBulb2 + d2Closest, 1e-4f);
            }
        }
        RageRecordSampledLightClip(pls.Position, lightInfo.Extended.IesProfileIndex);
        float distToL = length(pls.Position - surface.GetPosW());
        RageSetHairNeeParams(true, 0.0f, lightInfo.Extended.IesProfileIndex, distToL);
        if (lightInfo.Extended.IesProfileIndex != 0u)
        {
            pls.Radiance *= RageEvalLightClipAtten(
                lightInfo.Extended.IesProfileIndex,
                surface.GetPosW(),
                lightInfo.Extended.CosConeAngleAndSoftness,
                pls.Position,
                ls.lightType == PolymorphicLightType::kTriangle);
        }
        ls.position = pls.Position;
        ls.normal = pls.Normal;
    }
    ls.radiance = pls.Radiance;
    ls.solidAnglePdf = pls.SolidAnglePdf;
    return ls;
}

// Conservative visibility matching `PathTracerBridgeDonut.hlsli::Bridge::traceVisibilityRay`:
// - Distant/sun (`isSunDirectional` or `TMax > 250 m`): double-sided `0xD5` + DXR 1.2 OMM + `RageAlphaTest`.
// - Local lights (`TMax <= 250 m`): `RAY_FLAG_CULL_BACK_FACING_TRIANGLES` + `0xD5` + `0x3C000`/`0x3DA00` retry loop.
// (Cloud shadows for `kDirectional` sun are applied continuously in `RAB_SamplePolymorphicLight`.)
inline bool PtTraceVisibilityRay(RayDesc ray, bool isSunDirectional, bool isPrimarySurface)
{
    bool isHairReceiver = false;
    bool isVegReceiver = false;
    if (isPrimarySurface)
    {
        ray = RageAdjustPrimaryVisRayEx(ray, isHairReceiver, isVegReceiver);
    }
    ray.TMin = max(ray.TMin, 0.0f);
    if (ray.TMin >= ray.TMax)
        return true;

    if (isSunDirectional || ray.TMax > 250.0f)
    {
        if (isSunDirectional)
        {
            if (RageEvalCloudShadow(ray.Origin) <= 0.001f)
                return false;
        }

#if DARNER_DXR12_OMM
        RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> rq;
#else
        RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH> rq;
#endif
        uint sunMask = RageVisRayMask(ray, isHairReceiver);
        RayDesc curRay = ray;
        [loop]
        for (uint attempt = 0u; attempt < 4u; ++attempt)
        {
            rq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, sunMask, curRay);
            while (rq.Proceed())
            {
                if (rq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
                {
                    float3 hitPos = curRay.Origin + curRay.Direction * rq.CandidateTriangleRayT();
                    [branch] if (RageAlphaTestShadow(
                        rq.CandidateInstanceID(),
                        rq.CandidateInstanceContributionToHitGroupIndex(),
                        rq.CandidateGeometryIndex(),
                        rq.CandidatePrimitiveIndex(),
                        rq.CandidateTriangleBarycentrics(),
                        0.25f,
                        hitPos))
                    {
                        rq.CommitNonOpaqueTriangleHit();
                    }
                }
            }
            if (rq.CommittedStatus() != COMMITTED_TRIANGLE_HIT)
                return true;

            uint hitRoute = RageRouteIndex(rq.CommittedInstanceContributionToHitGroupIndex(), rq.CommittedGeometryIndex());
            bool skipBit13 = !rq.CommittedTriangleFrontFace()
                && rq.CommittedRayT() < 0.40f
                && RageHasBackfaceSkipBit13(rq.CommittedInstanceContributionToHitGroupIndex(), rq.CommittedGeometryIndex());
            bool skipThinBacklit = g_DarnerCurVertexThinTrans
                && dot(ray.Direction, g_DarnerCurVertexN) < -0.02f
                && rq.CommittedRayT() < 0.16f;
            float glassT = RageGlassShadowTransmittance(hitRoute, rq.CommittedPrimitiveIndex(), rq.CommittedTriangleBarycentrics());
            bool skipGlass = (glassT > 0.0f)
                && (RageShadowStochasticRand(ray.Origin, 0x51A7E29Du ^ attempt) < glassT);
            if (skipBit13 || skipThinBacklit || skipGlass)
            {
                curRay.TMin = rq.CommittedRayT() + 0.002f;
                if (curRay.TMin >= curRay.TMax)
                    return true;
                continue;
            }
            return false;
        }
        return true;
    }

    // Local light shadow trace: double-sided (`RAY_FLAG_NONE`) with targeted back-face continuation
    // (`< 4 cm` receiver self / bit-13 `< 40 cm` / `< 12 cm` emitter fixture exit), unified 1:1 with
    // `Bridge::traceVisibilityRay` & `V2RtxdiPass.hlsl`.
#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> lq;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH> lq;
#endif
    uint locMask = RageVisRayMask(ray, isHairReceiver);
    uint activeClipIdx = RageResolveVisLightClip(ray);
    float nearBias = RageLightShadowNearBias(activeClipIdx);
    RayDesc curLoc = ray;
    if (nearBias > 0.0f)
    {
        curLoc.TMax = max(curLoc.TMin + 1e-4f, curLoc.TMax - nearBias);
    }
    [loop]
    for (uint lAttempt = 0u; lAttempt < 8u; ++lAttempt)
    {
        lq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, locMask, curLoc);
        while (lq.Proceed())
        {
            if (lq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
            {
                [branch] if (RageAlphaTest(
                    lq.CandidateInstanceID(),
                    lq.CandidateInstanceContributionToHitGroupIndex(),
                    lq.CandidateGeometryIndex(),
                    lq.CandidatePrimitiveIndex(),
                    lq.CandidateTriangleBarycentrics(),
                    0.25f,
                    true))
                {
                    lq.CommitNonOpaqueTriangleHit();
                }
            }
        }
        if (lq.CommittedStatus() != COMMITTED_TRIANGLE_HIT)
            return true;
        float lHitT = lq.CommittedRayT();
        bool lBack = !lq.CommittedTriangleFrontFace();
        bool lSkipOwner = RageIsLightOwnerFixtureHit(
            activeClipIdx,
            lq.CommittedInstanceID(),
            lq.CommittedInstanceContributionToHitGroupIndex());
        bool lSkipBackSelf = lBack && (lHitT < 0.04f
            || (lHitT < 0.40f && RageHasBackfaceSkipBit13(lq.CommittedInstanceContributionToHitGroupIndex(), lq.CommittedGeometryIndex())));
        bool lSkipBackFixture = lBack && ((curLoc.TMax - lHitT) < 0.12f);
        bool lSkipThinBacklit = g_DarnerCurVertexThinTrans
            && dot(ray.Direction, g_DarnerCurVertexN) < -0.02f
            && lHitT < 0.28f;
        uint lRoute = RageRouteIndex(lq.CommittedInstanceContributionToHitGroupIndex(), lq.CommittedGeometryIndex());
        float lGlassT = RageGlassShadowTransmittance(lRoute, lq.CommittedPrimitiveIndex(), lq.CommittedTriangleBarycentrics());
        bool lSkipGlass = (lGlassT > 0.0f) && (RageShadowStochasticRand(ray.Origin, 0x62B8F3AEu ^ lAttempt) < lGlassT);
        if (lSkipOwner || lSkipBackSelf || lSkipBackFixture || lSkipThinBacklit || lSkipGlass)
        {
            curLoc.TMin = lHitT + 0.002f;
            if (curLoc.TMin >= curLoc.TMax)
                return true;
            continue;
        }
        return false;
    }
    return true;
}

inline bool PtGetConservativeVisibilityEx(RAB_Surface surface, RAB_LightSample lightSample, bool isPrimarySurface)
{
    float3 toLight;
    float dist;
    RAB_GetLightDirDistance(surface, lightSample, toLight, dist);
    bool isLightFront = dot(toLight, surface.GetFaceNCorrected()) > 0.0f;
    RayDesc ray;
    ray.Origin = surface.ComputeNewRayOrigin(isLightFront);
    ray.Direction = toLight;
    ray.TMin = (!isLightFront && surface._data.DiffuseTransmission() > 0.004f) ? 0.045f : 0.0f;
    ray.TMax = max(1e-4f, dist - 0.005f);
    return PtTraceVisibilityRay(ray, lightSample.lightType == PolymorphicLightType::kDirectional, isPrimarySurface);
}

inline bool RAB_GetConservativeVisibility(RAB_Surface surface, RAB_LightSample lightSample)
{
    return PtGetConservativeVisibilityEx(surface, lightSample, false);
}

// Fast DXR any-hit visibility ray (`RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH`) for surface-to-surface
// GI reconnection checks in `PT Temporal` and `PT Spatial` (stops at the very first opaque occluder
// instead of traversing the entire BVH like closest-hit local-lamp fixture rays).
inline bool PtTraceReconnectionVisibilityRay(RayDesc ray)
{
    ray.TMin = max(ray.TMin, 4e-3f);
    if (ray.TMin >= ray.TMax)
        return true;

#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> rq;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH> rq;
#endif
    // Double-sided (`RAY_FLAG_NONE`) matching `PtTraceScatterRay` so temporal/spatial GI reconnections
    // never cross single-sided interior walls or furniture tops (`ch2-sarc0001`); on primary `matId == 6`
    // dithered hair, advance `TMin` by 2.5 cm and stochastically skip `0x01` hair cards (`50%`).
    uint reconMask = 0xD5u;
    if (RageIsPrimaryHairOrigin(ray.Origin))
    {
        ray.TMin = max(ray.TMin, 0.025f);
        if (RageShadowStochasticRand(ray.Origin, 0x71E5C2A9u) < 0.50f)
            reconMask &= ~1u;
    }
    rq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, reconMask, ray);
    while (rq.Proceed())
    {
        if (rq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
        {
            [branch] if (RageAlphaTest(
                rq.CandidateInstanceID(),
                rq.CandidateInstanceContributionToHitGroupIndex(),
                rq.CandidateGeometryIndex(),
                rq.CandidatePrimitiveIndex(),
                rq.CandidateTriangleBarycentrics(),
                0.25f,
                true))
            {
                rq.CommitNonOpaqueTriangleHit();
            }
        }
    }
    return rq.CommittedStatus() != COMMITTED_TRIANGLE_HIT;
}

inline bool RAB_GetConservativeVisibility(RAB_Surface surface, float3 samplePosition)
{
    float3 toSample = samplePosition - surface.GetPosW();
    float dist = length(toSample);
    if (dist < 1e-4f)
        return false;
    float3 dir = toSample / dist;
    bool isFront = dot(dir, surface.GetFaceNCorrected()) > 0.0f;
    float3 origin = surface.ComputeNewRayOrigin(isFront);
    toSample = samplePosition - origin;
    dist = length(toSample);
    if (dist < 4e-3f)
        return true;
    RayDesc ray;
    ray.Origin = origin;
    ray.Direction = toSample / dist;
    ray.TMin = 4e-3f;
    ray.TMax = max(4e-3f, dist - 0.005f);
    return PtTraceReconnectionVisibilityRay(ray);
}

inline float RAB_SurfaceEvaluateBrdfPdf(RAB_Surface surface, float3 dir)
{
    return surface.EvalPdf(dir, true);
}

inline float3 RAB_GetReflectedBsdfRadianceForSurface(float3 samplePosition, float3 sampleRadiance, RAB_Surface surface)
{
    float3 L = samplePosition - surface.GetPosW();
    float dist2 = dot(L, L);
    if (dist2 < 1e-10f)
        return float3(0.0f, 0.0f, 0.0f);
    L *= rsqrt(dist2);
    float3 brdf = surface.Eval(L).rgb;
    float3 res = brdf * sampleRadiance;
    return all(isfinite(res)) ? max(res, 0.0f) : float3(0.0f, 0.0f, 0.0f);
}

inline float3 RAB_GetPTSampleTargetPdfForSurface(float3 samplePosition, float3 sampleRadiance, RAB_Surface surface)
{
    return RAB_GetReflectedBsdfRadianceForSurface(samplePosition, sampleRadiance, surface);
}

inline float RAB_GetMISWeightForNEE(uint lightIndex, RAB_LightSample lightSample, float3 lightDir, float lightSolidAnglePdf, float scatterPdf)
{
    // Analytic sun & local lights are not BSDF-hit emissive geometry in GTA VI's TLAS, so NEE MIS weight is 1.0.
    // For environment light, balance against BSDF PDF cleanly.
    if (lightSample.lightType == PolymorphicLightType::kEnvironment && scatterPdf > 0.0f && lightSolidAnglePdf > 0.0f)
    {
        return lightSolidAnglePdf / (lightSolidAnglePdf + scatterPdf);
    }
    return 1.0f;
}

inline uint RAB_GetDuplicationMapCount(int2 prevPos)
{
    int2 clamped = clamp(prevPos, int2(0, 0), int2(g_Const.ptConsts.imageWidth, g_Const.ptConsts.imageHeight) - 1);
    return u_PTDuplicationMap[uint2(clamped)];
}

inline bool RAB_AreMaterialsSimilar(RAB_Surface a, RAB_Surface b)
{
    if (a.GetPlaneHash() != b.GetPlaneHash())
        return false;
    if (abs(a.GetRoughness() - b.GetRoughness()) > 0.35f)
        return false;
    if (abs(Luminance(a.GetDiffuse()) - Luminance(b.GetDiffuse())) > 0.30f)
        return false;
    if (abs(Luminance(a.GetSpecular()) - Luminance(b.GetSpecular())) > 0.30f)
        return false;
    return true;
}

inline float3 PtConvertMotionVectorToPixelSpace(SimpleViewConstants view, SimpleViewConstants viewPrev, int2 pixelPosition, float3 motionVector)
{
    float2 currentPixelCenter = float2(pixelPosition) + 0.5f;
    float2 previousPosition = currentPixelCenter + motionVector.xy;
    previousPosition *= viewPrev.viewportSize * view.viewportSizeInv;
    motionVector.xy = previousPosition - currentPixelCenter;
    return motionVector;
}

// Denoiser callbacks (no-ops during resampling; specular hitT written cleanly in PTFinalShading).
inline void RAB_LastBounceDenoiserCallback(float3 lightPos, RAB_Surface surf, inout RAB_PathTracerUserData ptud) {}

// Reconstruct camera-relative world position from reverse-Z hardware depth (`t_RageDepth` / `t_RageGlassLayer`).
inline bool PtReconstructDepthPosW(uint2 pixelPos, float hwDepth, out float3 outPosW, out float outDist)
{
    outPosW = float3(0.0f, 0.0f, 0.0f);
    outDist = 0.0f;
    if (!(hwDepth > 0.0f) || !isfinite(hwDepth))
        return false;
    float2 jit = g_Const.ptConsts.camera.Jitter;
    float2 uv = (float2(pixelPos) + 0.5f.xx + float2(-jit.x, jit.y)) * g_Const.view.viewportSizeInv;
    float4 clip = float4(uv.x * 2.0f - 1.0f, 1.0f - uv.y * 2.0f, hwDepth, 1.0f);
    float4 world = mul(clip, g_Const.view.matClipToWorldNoOffset);
    if (abs(world.w) < 1e-6f)
        return false;
    outPosW = world.xyz / world.w;
    outDist = length(outPosW - g_Const.ptConsts.camera.PosW);
    return all(isfinite(outPosW)) && isfinite(outDist) && outDist > 1e-3f;
}

// --- Secondary hit surface decoder on GTA VI `t_RageRouting` + `t_RageMaterialSidecar` + `t_StudioPedMat` ---
// When `isBounce2` is true on a non-delta primary glass pixel (e.g. fluted taillight lenses in `ch2-sarc0006`),
// transmitted rays decode GTA VI's LOD0 G-buffer + `t_RageExtra4` emissive + `< 12 cm` housing clearance
// matching `PathTracerSurfaceBridgeDonut.hlsli:222-299` 1:1.
inline RAB_Surface PtBuildHitSurface(RAB_RayPayload rp, float3 rayOrigin, float3 rayDir, bool wantDetail, uint2 pixelPos, bool isBounce2, out float3 outEmissive)
{
    outEmissive = float3(0.0f, 0.0f, 0.0f);
    const float3 V = -rayDir;
    float3 posW = rayOrigin + rayDir * rp.committedRayT;
    const uint routeIdx = RageRouteIndex(rp.instanceContrib, rp.geometryIndex);

    float3 faceN = V;
    RageDecodedMaterial mat = (RageDecodedMaterial)0;
    mat.matId = 0u;
    mat.matFlags = 0u;
    mat.diffuse = float3(0.32f, 0.31f, 0.29f);
    mat.specularF0 = float3(0.04f, 0.04f, 0.04f);
    mat.roughness = 0.55f;
    mat.metallic = 0.0f;
    mat.normalW = faceN;
    mat.translucency = 0.0f;
    mat.transmissionColor = mat.diffuse;
    mat.emissive = float3(0.0f, 0.0f, 0.0f);

    bool usedGlassGBuffer = false;
    if (isBounce2 && ((g_MiniConst.params2.z & 129u) == 129u)
        && pixelPos.x < g_Const.ptConsts.imageWidth && pixelPos.y < g_Const.ptConsts.imageHeight)
    {
        uint2 gl2 = t_RageGlassLayer[pixelPos];
        float gd2 = asfloat(gl2.y);
        float hd2 = t_RageDepth[pixelPos];
        if ((gl2.x & 0xFFFFFFu) != 0u && gd2 > 0.0f && isfinite(gd2)
            && hd2 > 0.0f && isfinite(hd2) && gd2 >= hd2 * 0.995f)
        {
            Ray camR = Bridge::computeCameraRay(pixelPos);
            float3 glassN2 = RageDecodeGlassOct24(gl2.x & 0xFFFFFFu);
            if (dot(glassN2, -camR.dir) < 0.0f)
                glassN2 = -glassN2;
            if (dot(rayDir, glassN2) < 0.0f)
            {
                float3 glPosW, gbufPosW;
                float glassFrontDist = 0.0f, gbufDist = 0.0f;
                if (PtReconstructDepthPosW(pixelPos, gd2, glPosW, glassFrontDist)
                    && PtReconstructDepthPosW(pixelPos, hd2, gbufPosW, gbufDist))
                {
                    // Lightweight LOD0 G-buffer decode for surfaces behind non-delta glass (fluted taillights):
                    // avoids inlining the full hair/cloth/clearcoat/skin decoder into all 4 ReSTIR PT stages.
                    float4 g0 = t_RageAlbedo[pixelPos];
                    float4 g1 = t_RageNormals[pixelPos];
                    float4 g2 = t_RageSpecular[pixelPos];
                    float4 e4 = t_RageExtra4[pixelPos];
                    uint mId = ((uint)round(saturate(g0.a) * 255.0f)) & 31u;
                    uint mFlags = RageDecodeMatFlags(mId);
                    float3 gn = RageDecodeOct24(g1.gba);
                    if (dot(gn, V) < 0.0f)
                        gn = -gn;
                    float3 x2 = saturate(g2.rgb) * saturate(g2.rgb);
                    float3 gf0 = saturate(x2 * (2.0f - x2));
                    float gf0Max = max(gf0.r, max(gf0.g, gf0.b));
                    float gMetal = saturate((gf0Max - 0.16f) / 0.64f);
                    bool gEmissive = ((mFlags & RAGE_MAT_EMISSIVE) != 0u) && ((mFlags & RAGE_MAT_CLEARCOAT) == 0u);
                    mat.matId = mId;
                    mat.matFlags = mFlags;
                    mat.diffuse = saturate(g0.rgb);
                    mat.specularF0 = gf0;
                    mat.metallic = gMetal;
                    mat.roughness = clamp(1.0f - saturate(g1.r), (gMetal > 0.80f) ? 0.0f : 0.045f, 1.0f);
                    mat.normalW = gn;
                    bool gIsThinCloth = RageIsThinTranslucentMat(mId);
                    mat.translucency = (gIsThinCloth && g2.a > 0.004f)
                        ? ((mId == 5u) ? saturate(g2.a) : (saturate(g2.a) * 0.45f))
                        : 0.0f;
                    mat.transmissionColor = mat.diffuse;
                    mat.emissive = gEmissive ? min(RageDecodeRgb9e5(e4), 65000.0f.xxx) : float3(0.0f, 0.0f, 0.0f);
                    const bool hasAnalyticOcean2 = (g_MiniConst.params2.z & 2052u) != 0u;
                    const float waterZRel2 = asfloat(g_MiniConst.params3.x);
                    bool waterBehindThisGlass = hasAnalyticOcean2
                        && rayOrigin.z > waterZRel2 + 0.02f
                        && gbufPosW.z < waterZRel2 - 0.02f
                        && rayDir.z < -1e-4f;
                    if (!waterBehindThisGlass)
                    {
                        usedGlassGBuffer = true;
                        bool glassOverwroteDepth = (gbufDist <= glassFrontDist + 0.015f);
                        if (!glassOverwroteDepth)
                        {
                            float snapPush = clamp(gbufDist * 0.0006f, 0.004f, 0.05f);
                            float3 pushDir = V;
                            float cavityGap = max(0.0f, gbufDist - glassFrontDist);
                            if (cavityGap < 0.12f && (glassFrontDist + rp.committedRayT) < gbufDist - 0.015f)
                            {
                                snapPush = clamp(cavityGap + 0.010f, 0.010f, 0.10f);
                                pushDir = V;
                            }
                            posW = gbufPosW + pushDir * snapPush;
                            faceN = mat.normalW;
                        }
                        else
                        {
                            posW = posW + V * 0.004f;
                            faceN = mat.normalW;
                        }
                    }
                }
            }
        }
    }

    const bool hasWaterScene = (g_MiniConst.params2.z & 2052u) != 0u;
    const float waterZRel = asfloat(g_MiniConst.params3.x);
    bool hitAnalyticWater = false;
    float minPtWaterT = ((g_MiniConst.params2.z & 4u) != 0u) ? 0.05f : 1.5f;
    if (!usedGlassGBuffer && hasWaterScene && rayOrigin.z > waterZRel + 0.02f && posW.z < waterZRel - 0.02f && rayDir.z < -1e-4f)
    {
        float tWater = (waterZRel - rayOrigin.z) / rayDir.z;
        if (tWater > minPtWaterT && tWater < rp.committedRayT)
        {
            posW = rayOrigin + rayDir * tWater;
            float2 wxy = posW.xy + asfloat(g_MiniConst.params3.yz);
            float distFade = saturate(1.0f - tWater * 0.00035f);
            float3 waveN = RageEvalAnalyticWaterNormal(wxy, asfloat(g_MiniConst.params3.w), distFade);
            faceN = float3(0.0f, 0.0f, 1.0f);
            mat.normalW = waveN;
            mat.diffuse = float3(0.015f, 0.058f, 0.072f);
            mat.transmissionColor = mat.diffuse;
            mat.specularF0 = float3(0.02f, 0.02f, 0.02f);
            mat.roughness = 0.055f;
            mat.metallic = 0.0f;
            mat.translucency = 0.0f;
            mat.emissive = float3(0.0f, 0.0f, 0.0f);
            hitAnalyticWater = true;
        }
    }
    if (!usedGlassGBuffer && !hitAnalyticWater)
    {
        float3 triW0 = posW, triW1 = posW, triW2 = posW;
        bool hasTriVerts = RageLoadTriangleVerticesW(rp.instanceIndex, rp.geometryIndex, rp.primitiveIndex, rp.objToWorld, triW0, triW1, triW2, faceN);
        if (hasTriVerts)
        {
            if (dot(faceN, V) < 0.0f)
                faceN = -faceN;
        }

        bool sampledTex = false;
        uint rejectMask = 0u;
        RageDecodeSecondarySurface(
            rp.instanceIndex,
            rp.geometryIndex,
            rp.primitiveIndex,
            rp.barycentrics,
            rp.objToWorld,
            rayDir,
            hasTriVerts,
            triW0,
            triW1,
            triW2,
            faceN,
            routeIdx,
            wantDetail ? 2.0f : 3.0f,
            wantDetail,
            mat,
            sampledTex,
            rejectMask,
            rp.frontFace == 0u,
            rp.instanceID);
    }
    outEmissive = mat.emissive;

    ShadingData sd = ShadingData::make();
    sd.posW = posW;
    sd.toPrevPosW = float3(0.0f, 0.0f, 0.0f);
    sd.V = V;
    sd.frontFacing = rp.frontFace != 0u;
    sd.faceNCorrected = faceN;
    sd.N = mat.normalW;
    float termK = (mat.translucency > 0.0f || mat.matId == 6u) ? 0.0f : ((mat.matId == 29u) ? 0.10f : 0.03f);
    sd.SetGeometryNormalAndShadowTerminatorK(
        (mat.darnerMatClass == DARNER_BSDF_CLASS_WETCOAT || mat.darnerMatClass == DARNER_BSDF_CLASS_CLEARCOAT)
            ? mat.hairHeadNormalW : faceN,
        termK);
    float3 surfTangent = perp_stark(sd.N);
    bool hasCustomTangent = (mat.darnerMatClass == DARNER_BSDF_CLASS_HAIR) || (abs(mat.anisotropy) > 0.01f);
    if (hasCustomTangent)
    {
        float3 tProj = mat.hairTangentW - sd.N * dot(mat.hairTangentW, sd.N);
        float tLen2 = dot(tProj, tProj);
        if (tLen2 > 1e-6f)
            surfTangent = tProj * rsqrt(tLen2);
    }
    sd.SetTangentW(float4(surfTangent, 1.0f));
    sd.AdjustShadingNormalAndComputeTangentSpace(true, !hasCustomTangent);
    sd.SetMaterialIDAndPosErrorScale(routeIdx & 0xFFFFu, max(max(abs(posW.x), max(abs(posW.y), abs(posW.z))), 4.0f));
    sd.shadingFlags = ShadingFlags::make();
    sd.shadingFlags.setThinSurface(mat.translucency > 0.0f);
    sd.shadingFlags.setNestedPriority(1u);
    sd.shadingFlags.setActiveLobes((uint)LobeType::All);
    if (abs(mat.anisotropy) > 0.01f)
    {
        // BUG-34 + BUG-60: Always store signed Heitz anisotropy in `interiorIoR` (`ior.y = 4.0 + aniso`)
        // so `HandleNestedDielectrics::SetExteriorIoR` never wipes front-facing anisotropy!
        float encEta = 4.0f + clamp(mat.anisotropy, -0.95f, 0.95f);
        sd.SetIoR(1.0f, (lpfloat)encEta);
    }
    else
    {
        sd.SetIoR(1.0f, (lpfloat)1.5f);
    }

    StandardBSDFData bsdfData = RageMakeStandardBSDF(mat);

    PathTracerCollectedSurfaceData surf;
    float4 tanW = sd.GetTangentW();
    surf._mtl = sd.shadingFlags;
    surf._T = tanW.xyz;
    surf._B = cross(sd.N, tanW.xyz) * tanW.w;
    surf._N = sd.N;
    surf._V = sd.V;
    surf._posW = sd.posW;
    surf._faceNCorrected = sd.faceNCorrected;
    surf._posErrorScale = sd.PosErrorScale();
    surf._frontFacing = sd.frontFacing;
    surf._isEmpty = false;
    surf._viewDepth = length(posW);
    surf._planeHash = 0u;
    surf._eta = sd.GetEta();
    surf._data = bsdfData;
    return surf;
}

// Inline DXR 1.2 + Hardware OMM scatter ray trace for both Initial Sampling and Hybrid Shift Random Replay.
// Primary delta glass shell skipping already runs in `BuildDenoisingLayers` (`PathTracerBridgeDonut.hlsli`);
// keeping `PtTraceScatterRay` single-pass avoids heavy sidecar/UV-decode register pressure across all 4 PT stages.
inline RAB_RayPayload PtTraceScatterRay(RayDesc ray, bool isSpecular)
{
    RAB_RayPayload rp = (RAB_RayPayload)0;
    // Double-sided (`RAY_FLAG_NONE`) traversal keeps single-sided GTA VI interior walls watertight
    // against outdoor sky leakage while skipping coarse `0x20` 2D billboard tree shadow cards,
    // and excludes `0x01` hair cards when leaving a primary `matId == 6` dithered hair pixel.
    uint mask = isSpecular ? 0xDFu : 0xDAu;
    if (g_DarnerPathInMloRoom)
        mask |= 0x0Au;
    if (RageIsPrimaryHairOrigin(ray.Origin))
    {
        ray.TMin = max(ray.TMin, 0.005f);
        if (RageShadowStochasticRand(ray.Origin, 0x71E5C2A9u) < 0.15f)
            mask &= ~1u;
    }
#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> rq;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> rq;
#endif
    float lastPortalT = -1.0f;
    rq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, mask, ray);
    while (rq.Proceed())
    {
        if (rq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
        {
            uint cRoute = RageRouteIndex(
                rq.CandidateInstanceContributionToHitGroupIndex(),
                rq.CandidateGeometryIndex());
            uint cW0 = t_RageRouting.Load(cRoute * 116u);
            if ((cW0 & 0x1000u) != 0u)
            {
                lastPortalT = max(lastPortalT, rq.CandidateTriangleRayT());
            }
            else
            {
                [branch] if (RageAlphaTest(
                    rq.CandidateInstanceID(),
                    rq.CandidateInstanceContributionToHitGroupIndex(),
                    rq.CandidateGeometryIndex(),
                    rq.CandidatePrimitiveIndex(),
                    rq.CandidateTriangleBarycentrics(),
                    0.25f,
                    false))
                {
                    rq.CommitNonOpaqueTriangleHit();
                }
            }
        }
    }
    bool exitedExterior = (g_DarnerPathInMloRoom && lastPortalT >= 0.0f)
        ? RagePortalExitsExterior(ray.Origin, ray.Direction, lastPortalT)
        : (lastPortalT >= 0.0f);
    if (rq.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
    {
        rp.hit = 1u;
        rp.committedRayT = rq.CommittedRayT();
        rp.instanceID = rq.CommittedInstanceID();
        rp.instanceIndex = rq.CommittedInstanceIndex();
        rp.instanceContrib = rq.CommittedInstanceContributionToHitGroupIndex();
        rp.geometryIndex = rq.CommittedGeometryIndex();
        rp.primitiveIndex = rq.CommittedPrimitiveIndex();
        rp.frontFace = rq.CommittedTriangleFrontFace() ? 1u : 0u;
        rp.barycentrics = rq.CommittedTriangleBarycentrics();
        rp.objToWorld = rq.CommittedObjectToWorld3x4();
        g_DarnerScatterBlockedInteriorSky = false;
        g_DarnerPathOriginW = ray.Origin + ray.Direction * rp.committedRayT;
        uint hitRoom = RageReadSecondaryRoomIdFromInstId(rp.instanceID);
        if (exitedExterior)
        {
            g_DarnerPathInMloRoom = (hitRoom != 0u);
            g_DarnerPathInteriorWeight = (hitRoom != 0u) ? 1.0f : 0.0f;
        }
        else if (hitRoom != 0u)
        {
            g_DarnerPathInMloRoom = true;
            g_DarnerPathInteriorWeight = 1.0f;
        }
    }
    else
    {
        g_DarnerScatterBlockedInteriorSky = g_DarnerPathInMloRoom
            && (!exitedExterior || RageFarTlasOccludesRay(ray.Origin, ray.Direction, 100.0f, 10000.0f));
    }
    return rp;
}

// Sample BSDF using `RTXDI_RandomSamplerState` (deterministic for Hybrid Shift random replay!).
inline bool PtSampleSurfaceBSDF(RAB_Surface surf, inout RTXDI_RandomSamplerState rng, out RTXDI_BrdfRaySample brs)
{
    brs = RTXDI_EmptyBrdfRaySample();
    float3 wiLocal = surf._ToLocal(surf._V);
    float3 woLocal = float3(0.0f, 0.0f, 0.0f);
    float pdf = 0.0f;
    float3 weight = float3(0.0f, 0.0f, 0.0f);
    uint lobe = 0u;
    float lobeP = 0.0f;
    float3 rnd3 = float3(
        RTXDI_GetNextRandom(rng),
        RTXDI_GetNextRandom(rng),
        RTXDI_GetNextRandom(rng));

    FalcorBSDF bsdf = FalcorBSDF::make(surf._mtl, surf._N, surf._V, surf._data, surf._eta);
    bool valid = bsdf.sample(wiLocal, woLocal, pdf, weight, lobe, lobeP, rnd3);
    bool isDeltaLobe = (lobe & (uint)LobeType::Delta) != 0u;
    if (!valid || !all(isfinite(weight)) || (!isDeltaLobe && !(pdf > 1e-6f)))
        return false;

    brs.OutDirection = normalize(surf._FromLocal(woLocal));
    if (isDeltaLobe)
    {
        float dp = max(lobeP, 1e-4f);
        brs.OutPdf = dp;
        brs.BrdfTimesNoL = weight * dp;
        brs.properties.SetDelta();
    }
    else
    {
        brs.OutPdf = pdf;
        brs.BrdfTimesNoL = weight * pdf;
        brs.properties.SetContinuous();
    }
    if ((lobe & ((uint)LobeType::SpecularReflection | (uint)LobeType::SpecularTransmission)) != 0u && surf.GetRoughness() < 0.35f)
        brs.properties.SetSpecular();
    else
        brs.properties.SetDiffuse();
    if ((lobe & (uint)LobeType::Transmission) != 0u)
        brs.properties.SetTransmission();
    else
        brs.properties.SetReflection();
    return true;
}

// Secondary-vertex NEE light sampling across infinite sun, local lights, and importance-sampled sky envmap.
inline bool PtSampleSecondaryNEE(
    RAB_Surface surf,
    inout RTXDI_RandomSamplerState rng,
    out RTXDI_SampledLightData outLightData,
    out RAB_LightSample outLightSample,
    out float3 outRadiance,
    out float outNeeSelectionPdf,
    out float outScatterPdf)
{
    outLightData = RTXDI_SampledLightData_CreateInvalidData();
    outLightSample = RAB_EmptyLightSample();
    outRadiance = float3(0.0f, 0.0f, 0.0f);
    outNeeSelectionPdf = 0.0f;
    outScatterPdf = 0.0f;

    const RTXDI_LightBufferRegion localReg = g_RtxdiBridgeConst.lightBufferParams.localLightBufferRegion;
    const RTXDI_LightBufferRegion infReg = g_RtxdiBridgeConst.lightBufferParams.infiniteLightBufferRegion;
    const RTXDI_EnvironmentLightBufferParameters envReg = g_RtxdiBridgeConst.lightBufferParams.environmentLightParams;

    // Adapt unbiased NEE light-class mixture to day vs night: when the directional light is dim
    // night moonlight (`peak * solidAngle < 0.25`) and local lamps exist, shift sampling budget
    // from moonlight (45% -> 6%) onto local lamps (35% -> 84%) while keeping exact `selPdf`.
    bool dimDirectional = false;
    if (infReg.numLights > 0u && localReg.numLights > 0u)
    {
        RAB_LightInfo infInfo = RAB_LoadLightInfo(infReg.firstLightIndex, false);
        RAB_LightSample infProbe = RAB_SamplePolymorphicLight(infInfo, surf, float2(0.5f, 0.5f));
        float infIrr = (infProbe.solidAnglePdf > 1e-8f)
            ? Luminance(infProbe.radiance / infProbe.solidAnglePdf)
            : 0.0f;
        dimDirectional = (infIrr < 0.25f);
    }
    float wInf = infReg.numLights > 0u ? (dimDirectional ? 0.06f : 0.45f) : 0.0f;
    float wLoc = localReg.numLights > 0u
        ? ((infReg.numLights > 0u) ? (dimDirectional ? 0.84f : 0.35f) : 0.78f)
        : 0.0f;
    float wEnv = envReg.lightPresent != 0u ? (dimDirectional ? 0.10f : 0.20f) : 0.0f;
    float wSum = wInf + wLoc + wEnv;
    if (wSum <= 0.0f)
        return false;

    float pInf = wInf / wSum;
    float pLoc = wLoc / wSum;
    float pEnv = wEnv / wSum;
    float pick = RTXDI_GetNextRandom(rng);

    uint lightIdx = RTXDI_InvalidLightIndex;
    float2 lightUV = float2(RTXDI_GetNextRandom(rng), RTXDI_GetNextRandom(rng));
    float selPdf = 0.0f;

    if (pick < pInf && infReg.numLights > 0u)
    {
        uint k = min((uint)(RTXDI_GetNextRandom(rng) * (float)infReg.numLights), infReg.numLights - 1u);
        lightIdx = infReg.firstLightIndex + k;
        selPdf = pInf / (float)infReg.numLights;
    }
    else if (pick < pInf + pLoc && localReg.numLights > 0u)
    {
        // Unbiased 8-candidate RIS over power-weighted presampled RTXDI local light tiles (`u_RisBuffer`),
        // falling back to uniform sampling if presampling is inactive. Eliminates night/indoor secondary
        // firefly speckles (`night-deck`) with 0 extra shadow rays.
        const RTXDI_RISBufferSegmentParameters risSeg = g_RtxdiBridgeConst.localLightsRISBufferSegmentParams;
        const bool usePresampled = (risSeg.tileCount > 0u && risSeg.tileSize > 0u);
        const uint tileBase = usePresampled
            ? (risSeg.bufferOffset + min((uint)(RTXDI_GetNextRandom(rng) * (float)risSeg.tileCount), risSeg.tileCount - 1u) * risSeg.tileSize)
            : 0u;
        const uint candCount = usePresampled ? 8u : min(localReg.numLights, 8u);
        float risWsum = 0.0f;
        float risWinTarget = 0.0f;
        uint winIdx = RTXDI_InvalidLightIndex;
        float2 winUV = lightUV;
        [loop]
        for (uint c = 0u; c < 8u; ++c)
        {
            if (c >= candCount)
                break;
            uint cIdx = RTXDI_InvalidLightIndex;
            float candInvPdf = (float)localReg.numLights;
            if (usePresampled)
            {
                float uStrat = ((float)c + RTXDI_GetNextRandom(rng)) * (1.0f / (float)candCount);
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
                uint k = min((uint)(RTXDI_GetNextRandom(rng) * (float)localReg.numLights), localReg.numLights - 1u);
                cIdx = localReg.firstLightIndex + k;
            }
            float2 cUV = float2(RTXDI_GetNextRandom(rng), RTXDI_GetNextRandom(rng));
            RAB_LightInfo cInfo = RAB_LoadLightInfo(cIdx, false);
            RAB_LightSample cLs = RAB_SamplePolymorphicLight(cInfo, surf, cUV);
            float3 cDir;
            float cDist;
            RAB_GetLightDirDistance(surf, cLs, cDir, cDist);
            float cTarget = 0.0f;
            if (cLs.solidAnglePdf > 1e-8f && any(cLs.radiance > 0.0f))
            {
                float3 cVal = surf.Eval(cDir).rgb * (cLs.radiance / cLs.solidAnglePdf);
                cTarget = all(isfinite(cVal)) ? max(Luminance(cVal), 0.0f) : 0.0f;
            }
            float w = cTarget * candInvPdf;
            risWsum += w;
            if (w > 0.0f && RTXDI_GetNextRandom(rng) * risWsum < w)
            {
                winIdx = cIdx;
                winUV = cUV;
                risWinTarget = cTarget;
            }
        }
        if (winIdx == RTXDI_InvalidLightIndex || !(risWinTarget > 1e-10f) || !(risWsum > 0.0f))
            return false;
        lightIdx = winIdx;
        lightUV = winUV;
        // Effective selection pdf = pLoc * (candCount * risWinTarget / risWsum)
        selPdf = pLoc * ((float)candCount * risWinTarget / risWsum);
    }
    else if (envReg.lightPresent != 0u)
    {
        lightIdx = envReg.lightIndex;
        EnvMapSampler envSampler = Bridge::CreateEnvMapImportanceSampler();
        DistantLightSample dls = envSampler.MIPDescentSample(lightUV);
        lightUV = Encode_Oct(dls.Dir);
        selPdf = pEnv;
    }
    else
    {
        return false;
    }

    RAB_LightInfo lightInfo = RAB_LoadLightInfo(lightIdx, false);
    RAB_LightSample ls = RAB_SamplePolymorphicLight(lightInfo, surf, lightUV);
    if (!(ls.solidAnglePdf > 1e-8f) || !any(ls.radiance > 0.0f))
        return false;

    float3 toLight;
    float dist;
    RAB_GetLightDirDistance(surf, ls, toLight, dist);
    float3 bsdfVal = surf.Eval(toLight).rgb;
    if (!any(bsdfVal > 0.0f))
        return false;

    if (!RAB_GetConservativeVisibility(surf, ls))
        return false;

    float scatterPdf = surf.EvalPdf(toLight, true);
    float effLightPdf = (ls.lightType == PolymorphicLightType::kEnvironment)
        ? (selPdf * ls.solidAnglePdf)
        : ls.solidAnglePdf;
    float misW = RAB_GetMISWeightForNEE(lightIdx, ls, toLight, effLightPdf, scatterPdf);
    float3 contrib = bsdfVal * (ls.radiance / ls.solidAnglePdf) * (misW / max(selPdf, 1e-8f));
    if (!all(isfinite(contrib)) || !any(contrib > 0.0f))
        return false;

    RTXDI_SampledLightData_SetLightData(outLightData, lightIdx);
    RTXDI_SampledLightData_SetUVData(outLightData, lightUV);
    outLightSample = ls;
    outRadiance = contrib;
    outNeeSelectionPdf = selPdf;
    outScatterPdf = scatterPdf;
    return true;
}

#endif // __V2_RESTIR_PT_BRIDGE_HLSLI__

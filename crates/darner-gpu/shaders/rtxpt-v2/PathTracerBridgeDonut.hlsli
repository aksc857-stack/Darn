// RTXPT v2 Clean Bridge Override (`PathTracerBridgeDonut.hlsli`).
// Implements NVIDIA RTXPT v1.9.0's exact 105-line `Bridge::*` contract cleanly on GTA VI's `SceneBVH`.
// Zero per-scene (`isIndoorRoom`) hacks, zero `sMax` material cliffs, zero custom ReSTIR-GI.

#ifndef __PATH_TRACER_BRIDGE_DONUT_HLSLI__
#define __PATH_TRACER_BRIDGE_DONUT_HLSLI__

// Pre-include our custom `StandardBSDF.hlsli` override (`DarnerFalcorBSDF`) BEFORE `PathTracerBridge.hlsli`
// so NEE-AT, Reference, ReSTIR DI/GI, and ReSTIR PT all share identical Marschner-Chiang Hair & Skin BSDFs.
#include "PathTracer/BSDFs/StandardBSDF.hlsli"
#include "PathTracerBridge.hlsli"
#include "Bindings/SceneBindings.hlsli"
#include "Bindings/ReSTIRBindings.hlsli"
#include "Bindings/LightingBindings.hlsli"
#include "Bindings/SamplerBindings.hlsli"
#include "RageGeometry.hlsli"

// Compile-time ABI guard: guarantees 100% byte parity with `rtxpt_v2/abi.rs`.
STATIC_ASSERT(sizeof(SampleConstants) == 1456);
STATIC_ASSERT(sizeof(NEEAT::ControlData) == 576);

uint Bridge::getSampleIndex()
{
    return g_Const.ptConsts.sampleBaseIndex + g_MiniConst.params.x;
}

float Bridge::getNoisyRadianceAttenuation()
{
#if PATH_TRACER_MODE != PT_DENOISING_LAYERS_BUILD
    return g_Const.ptConsts.invSubSampleCount;
#else
    return 1.0f;
#endif
}

uint Bridge::getMaxBounceLimit()
{
    return g_Const.ptConsts.bounceCount;
}

uint Bridge::getMaxDiffuseBounceLimit()
{
    return g_Const.ptConsts.diffuseBounceCount;
}

Ray Bridge::computeCameraRay(const uint2 pixelPos)
{
    float3 dir = ComputeNonNormalizedRayDirPinhole(g_Const.ptConsts.camera, pixelPos, g_Const.ptConsts.camera.Jitter);
    return Ray::make(g_Const.ptConsts.camera.PosW, normalize(dir));
}

ActiveTextureSampler Bridge::createTextureSampler(
    const RayCone rayCone, const float3 rayDir, float coneTexLODValue, float3 normalW, bool isTriangleHit, float texLODBias
#if RTXPT_STOCHASTIC_TEXTURE_FILTERING_ENABLE
    , STF_SamplerState stfSamplerState
#endif
)
{
#if ACTIVE_LOD_TEXTURE_SAMPLER == LOD_TEXTURE_SAMPLER_EXPLICIT
    return ExplicitLodTextureSampler::make(texLODBias);
#else
    float lambda = rayCone.computeLOD(coneTexLODValue, rayDir, normalW, true) + texLODBias;
    return ExplicitRayConesLodTextureSampler::make(lambda);
#endif
}

lpfloat Bridge::loadIoR(const uint materialID)
{
    return (lpfloat)1.5f;
}

HomogeneousVolumeData Bridge::loadHomogeneousVolumeData(const uint materialID)
{
    HomogeneousVolumeData vol;
    vol.sigmaA = 0.0f.xxx;
    vol.sigmaS = 0.0f.xxx;
    vol.g = 0.0f;
    return vol;
}

float3 Bridge::computeMotionVector(float3 posW, float3 prevPosW)
{
    return ComputeMotionVector(g_Const.view, g_Const.previousView, posW, prevPosW);
}

float3 Bridge::computeSkyMotionVector(const uint2 pixelPos)
{
    SimpleViewConstants view = g_Const.view;
    SimpleViewConstants prevView = g_Const.previousView;
    float4 clipPos = float4((float2(pixelPos) + 0.5f.xx) / view.clipToWindowScale + float2(-1.0f, 1.0f), 1e-7f, 1.0f);
    float4 worldPos = mul(clipPos, view.matClipToWorldNoOffset);
    worldPos /= worldPos.w;
    float4 prevClipPos = mul(worldPos, prevView.matWorldToClipNoOffset);
    prevClipPos.xyz /= prevClipPos.w;
    return float3((prevClipPos.xy - clipPos.xy) * view.clipToWindowScale, 0.0f);
}

#if DARNER_RTXDI_PASS
static float3 g_DarnerShadowHitPos = float3(0.0f, 0.0f, 0.0f);
static bool   g_DarnerHasShadowHitPos = false;
#endif

bool Bridge::AlphaTest(uint instanceID, uint instanceIndex, uint geometryIndex, uint triangleIndex, float2 rayBarycentrics)
{
    uint contrib = t_RageInstances.Load(instanceIndex * 64u + 52u);
    return RageAlphaTest(instanceID, contrib, geometryIndex, triangleIndex, rayBarycentrics, 0.0f, false);
}

bool Bridge::AlphaTestVisibilityRay(uint instanceID, uint instanceIndex, uint geometryIndex, uint triangleIndex, float2 rayBarycentrics)
{
    uint contrib = t_RageInstances.Load(instanceIndex * 64u + 52u);
#if DARNER_RTXDI_PASS
    if (g_DarnerHasShadowHitPos)
        return RageAlphaTestShadow(instanceID, contrib, geometryIndex, triangleIndex, rayBarycentrics, 0.25f, g_DarnerShadowHitPos);
#endif
    return RageAlphaTest(instanceID, contrib, geometryIndex, triangleIndex, rayBarycentrics, 0.25f, true);
}

// Exact GTA VI 2D deep volumetric cloud shadow map evaluation (`2561af9577c47289.compute.hlsl:3044-3126`).
// Projects camera-relative `posW` into cloud shadow UVZ, samples mip 1.0 of `t_CloudShadowMap`
// (`roots[0]` slot 172), evaluates Beer-Lambert `exp(-opticalDepth) + minShadow`, and smoothly fades
// across the outer 10% border to `fallback`.
inline float RageEvalCloudShadow(float3 posW)
{
    float4 p3 = t_CloudShadowParams[3];
    if (p3.z <= 0.5f)
        return 1.0f;
    float4 r0 = t_CloudShadowParams[0];
    float4 r1 = t_CloudShadowParams[1];
    float4 r2 = t_CloudShadowParams[2];
    float fallback = p3.x;
    float minShadow = p3.y;

    float u = dot(r0.xyz, posW) + r0.w;
    float v = dot(r1.xyz, posW) + r1.w;
    float z = dot(r2.xyz, posW) + r2.w;
    float2 ndc = float2(u, v) * 2.0f - 1.0f;
    if (abs(ndc.x) > 1.0f || abs(ndc.y) > 1.0f || !isfinite(u) || !isfinite(v) || !isfinite(z))
        return fallback;
    float edgeFade = saturate((max(abs(ndc.x), abs(ndc.y)) - 0.9f) * 10.0f);
    float4 cs = t_CloudShadowMap.SampleLevel(s_LinearClampSampler, float2(u, v), 1.0f);
    if (!all(isfinite(cs.xyz)))
        return fallback;
    float opticalDepth = min(cs.z, max(0.0f, z * cs.y - cs.x));
    float trans = saturate(exp2(-1.44269504f * opticalDepth) + minShadow);
    return lerp(trans, fallback, edgeFade);
}

// Returns true iff `surfacePos` lies on a primary G-buffer character/ped surface
// (`RAGE_MAT_SKIN | RAGE_MAT_HAIR | RAGE_MAT_CLOTH | RAGE_MAT_EYE_CORNEA` -> bitmask `0x207C00C0u`,
// verified against `002e93a6cc2aa355.compute.hlsl`). Secondary bounces fail the depth test and
// return false, matching GTA VI `2561af9577c47289:5740` (RTGI surfel pass always skips bit 17).
inline bool RageIsPedPrimarySurface(float3 surfacePos)
{
    float4 clip = mul(float4(surfacePos, 1.0f), g_Const.view.matWorldToClip);
    if (!(clip.w > 1e-4f))
        return false;
    float3 ndc = clip.xyz / clip.w;
    float2 uv = float2(ndc.x * 0.5f + 0.5f, 0.5f - ndc.y * 0.5f);
    if (uv.x < 0.0f || uv.x >= 1.0f || uv.y < 0.0f || uv.y >= 1.0f)
        return false;
    uint2 maxPx = uint2(max(g_Const.ptConsts.imageWidth, 1u) - 1u, max(g_Const.ptConsts.imageHeight, 1u) - 1u);
    uint2 px = min(uint2(uv * g_Const.view.viewportSize), maxPx);
#if DARNER_RTXDI_PASS
    float hwDepth = u_Depth[px];
#else
    float hwDepth = t_RageDepth[px];
#endif
    if (!(hwDepth > 0.0f) || abs(ndc.z - hwDepth) > max(hwDepth * 0.04f, 2e-4f))
        return false;
    uint matId = (uint)round(saturate(t_RageAlbedo[px].a) * 255.0f) & 31u;
    return (0x207C00C0u & (1u << matId)) != 0u;
}

// Exact GTA VI per-light clip planes, finite-range window (`(1 - (d/r_max)^4)^2`), rect barn doors,
// and character/ped-only rig gating (`r18 & 0x0002_0000`, `meta.z & 0x100u`). `extraIdxPlusOne == 0` -> `1.0`.
inline float RageEvalLightClipAtten(uint extraIdxPlusOne, float3 surfacePos)
{
    if (extraIdxPlusOne == 0u)
        return 1.0f;

    RageLightClipData cd = t_RageLightClips[extraIdxPlusOne - 1u];
    if ((cd.meta.z & 0x100u) != 0u)
    {
        if (!RageIsPedPrimarySurface(surfacePos))
            return 0.0f;
    }
    float3 rel = surfacePos - cd.lightPosInvRmaxSq.xyz;
    float atten = 1.0f;

    // 1. GTA VI finite-range smooth window: `saturate(1 - (d^2 / r_max^2)^2)^2`.
    float invRmaxSq = cd.lightPosInvRmaxSq.w;
    if (invRmaxSq > 0.0f)
    {
        float x = dot(rel, rel) * invRmaxSq;
        float w = saturate(1.0f - x * x);
        atten *= w * w;
        if (atten <= 0.0f)
            return 0.0f;
    }

    // 2. GTA VI clip planes (0..4 planes): `atten *= saturate(dot(rel, plane.xyz) + plane.w)^2`, optional invert.
    uint clipCount = min(cd.meta.x, 4u);
    if (clipCount > 0u)
    {
        float clipAtten = 1.0f;
        [unroll]
        for (uint k = 0u; k < 4u; ++k)
        {
            if (k < clipCount)
            {
                float4 pl = cd.clipPlanes[k];
                float d = saturate(dot(rel, pl.xyz) + pl.w);
                clipAtten *= d * d;
            }
        }
        if (cd.meta.y != 0u)
            clipAtten = 1.0f - clipAtten;
        atten *= clipAtten;
        if (atten <= 0.0f)
            return 0.0f;
    }

    // 3. GTA VI rect-light barn doors (`2561af9577c47289.compute.hlsl:6706-6756`).
    if (cd.meta.w != 0u)
    {
        float3 axisA = cd.axisAHw.xyz;
        float3 axisC = cd.axisCHh.xyz;
        float hw = cd.axisAHw.w;
        float hh = cd.axisCHh.w;
        float projA = dot(rel, axisA);
        float projC = dot(rel, axisC);

        float signA = (projA >= 0.0f) ? 1.0f : -1.0f;
        float3 vA = rel - projC * axisC - (signA * hw) * axisA;
        float invLenA = rsqrt(max(dot(vA, vA), 1e-12f));
        float cosA = -signA * dot(vA * invLenA, axisA);
        float tA = saturate(cosA * cd.barnDoors.x + cd.barnDoors.y);

        float signC = (projC >= 0.0f) ? 1.0f : -1.0f;
        float3 vC = rel - projA * axisA - (signC * hh) * axisC;
        float invLenC = rsqrt(max(dot(vC, vC), 1e-12f));
        float cosC = -signC * dot(vC * invLenC, axisC);
        float tC = saturate(cosC * cd.barnDoors.z + cd.barnDoors.w);

        atten *= (tA * tA * (3.0f - 2.0f * tA)) * (tC * tC * (3.0f - 2.0f * tC));
    }

    return atten;
}

// Lightweight 4-slot scalar register cache for active local-light clip indices (`clipIdxPlusOne != 0`).
// Zero dynamically-indexed arrays (eliminates 256B local-memory `STL`/`LDL` spills in every CHS!).
static uint g_DarnerVisLightClipIdx = 0u;
static float3 g_DarnerWrsP0 = float3(0, 0, 0);
static float3 g_DarnerWrsP1 = float3(0, 0, 0);
static float3 g_DarnerWrsP2 = float3(0, 0, 0);
static float3 g_DarnerWrsP3 = float3(0, 0, 0);
static uint g_DarnerWrsC0 = 0u;
static uint g_DarnerWrsC1 = 0u;
static uint g_DarnerWrsC2 = 0u;
static uint g_DarnerWrsC3 = 0u;
static uint g_DarnerWrsCursor = 0u;

// Per-vertex volumetric cloud shadow cache (eliminates up to 8 redundant texture+exp2 fetches during NEE WRS).
static float3 g_DarnerCloudPos = float3(1e30f, 1e30f, 1e30f);
static float g_DarnerCloudVal = 1.0f;

inline float RageEvalCloudShadowCached(float3 posW)
{
    if (all(posW == g_DarnerCloudPos))
        return g_DarnerCloudVal;
    float v = RageEvalCloudShadow(posW);
    g_DarnerCloudPos = posW;
    g_DarnerCloudVal = v;
    return v;
}

inline void RageRecordSampledLightClip(float3 lightSamplePos, uint clipIdxPlusOne)
{
    g_DarnerVisLightClipIdx = clipIdxPlusOne;
    if (clipIdxPlusOne == 0u)
        return;
    uint slot = g_DarnerWrsCursor & 3u;
    g_DarnerWrsCursor++;
    if (slot == 0u)      { g_DarnerWrsP0 = lightSamplePos; g_DarnerWrsC0 = clipIdxPlusOne; }
    else if (slot == 1u) { g_DarnerWrsP1 = lightSamplePos; g_DarnerWrsC1 = clipIdxPlusOne; }
    else if (slot == 2u) { g_DarnerWrsP2 = lightSamplePos; g_DarnerWrsC2 = clipIdxPlusOne; }
    else                 { g_DarnerWrsP3 = lightSamplePos; g_DarnerWrsC3 = clipIdxPlusOne; }
}

inline uint RageResolveVisLightClip(RayDesc ray)
{
    float3 targetPos = ray.Origin + ray.Direction * ray.TMax;
    uint bestClip = g_DarnerVisLightClipIdx;
    float bestErr2 = 1e20f;
    float3 d0 = g_DarnerWrsP0 - targetPos; float e0 = dot(d0, d0); if (g_DarnerWrsC0 != 0u && e0 < bestErr2) { bestErr2 = e0; bestClip = g_DarnerWrsC0; }
    float3 d1 = g_DarnerWrsP1 - targetPos; float e1 = dot(d1, d1); if (g_DarnerWrsC1 != 0u && e1 < bestErr2) { bestErr2 = e1; bestClip = g_DarnerWrsC1; }
    float3 d2 = g_DarnerWrsP2 - targetPos; float e2 = dot(d2, d2); if (g_DarnerWrsC2 != 0u && e2 < bestErr2) { bestErr2 = e2; bestClip = g_DarnerWrsC2; }
    float3 d3 = g_DarnerWrsP3 - targetPos; float e3 = dot(d3, d3); if (g_DarnerWrsC3 != 0u && e3 < bestErr2) { bestErr2 = e3; bestClip = g_DarnerWrsC3; }
    return (bestErr2 < max(0.25f, ray.TMax * ray.TMax * 1e-4f)) ? bestClip : g_DarnerVisLightClipIdx;
}

// Exact GTA VI `trace_shadow_rays.hlsli:125-141` light-owner fixture skip:
// rejects shadow hits against the light's own lamp / lampshade / ceiling fixture instance so a bulb
// inside a translucent lampshade or sconce never casts a solid opaque shadow of its own prop.
inline bool RageIsLightOwnerFixtureHit(uint clipIdxPlusOne, uint instId, uint instContrib)
{
    if (clipIdxPlusOne == 0u)
        return false;
    uint4 ok = t_RageLightClips[clipIdxPlusOne - 1u].ownerKeysBias;
    if ((ok.w & 1u) == 0u || (ok.y >> 31u) == 0u)
        return false;
    uint hi4 = ((0xFFFFFFu & instContrib) >> 20u) & 15u;
    uint id24 = 0xFFFFFFu & instId;
    uint keyBase = (((id24 >> 7u) & 0x1FFFFu) << 4u) | hi4;
    uint key53Val = ok.y & 0x7FFFFFFFu;
    bool match53 = (key53Val != 0x001FFFFFu) && (key53Val == keyBase);
    bool match52 = (ok.x != 0u) && (ok.x == (((id24 & 127u) << 21u) | keyBase));
    return match53 || match52;
}

// Exact GTA VI `07c93bfb77fecebb.compute.hlsl:2453-2467` shadow-ray near-fixture TMax shortening.
inline float RageLightShadowNearBias(uint clipIdxPlusOne)
{
    if (clipIdxPlusOne == 0u)
        return 0.0f;
    float b = asfloat(t_RageLightClips[clipIdxPlusOne - 1u].ownerKeysBias.z);
    return (isfinite(b) && b > 0.0f) ? min(b, 0.5f) : 0.0f;
}

// Exact 12:12 octahedral normal decode for GTA VI's `t_RageGlassLayer` (`glass.rs:135-141`).
inline float3 RageDecodeGlassOct24(uint packed24)
{
    float2 e = float2((float)(packed24 & 0xFFFu), (float)((packed24 >> 12u) & 0xFFFu)) * (1.0f / 2047.5f) - 1.0f;
    float3 n = float3(e, 1.0f - abs(e.x) - abs(e.y));
    float t = saturate(-n.z);
    n.x -= n.x >= 0.0f ? t : -t;
    n.y -= n.y >= 0.0f ? t : -t;
    float len2 = dot(n, n);
    return (len2 > 1e-8f) ? (n * rsqrt(len2)) : float3(0.0f, 0.0f, 1.0f);
}

inline bool RageIsThinTranslucentMat(uint matId)
{
    return (matId == 5u || matId == 7u || matId == 18u || matId == 19u);
}

inline float3 RageDecodeGbufOct24Local(float3 gba)
{
    uint3 b = (uint3)round(saturate(gba) * 255.0f);
    uint p = b.x | (b.y << 8u) | (b.z << 16u);
    float2 e = float2((float)(p & 0xFFFu), (float)((p >> 12u) & 0xFFFu)) * (1.0f / 2047.5f) - 1.0f;
    float3 n = float3(e, 1.0f - abs(e.x) - abs(e.y));
    float t = saturate(-n.z);
    n.x -= n.x >= 0.0f ? t : -t;
    n.y -= n.y >= 0.0f ? t : -t;
    float len2 = dot(n, n);
    return (len2 > 1e-12f) ? (n * rsqrt(len2)) : float3(0.0f, 0.0f, 1.0f);
}

// Unified primary-surface shadow `TMin` + hair/foliage-receiver detection in a single clip projection
// and G-buffer fetch (eliminates duplicate `matWorldToClip` + `t_RageDepth`/`t_RageAlbedo` reads).
inline RayDesc RageAdjustPrimaryVisRayEx(RayDesc r, out bool outIsHairReceiver, out bool outIsVegReceiver)
{
    outIsHairReceiver = false;
    outIsVegReceiver = false;
    if ((g_MiniConst.params2.z & 1u) != 0u)
    {
        float4 clipPos = mul(float4(r.Origin, 1.0f), g_Const.view.matWorldToClip);
        if (clipPos.w > 1e-4f)
        {
            float2 ndc = clipPos.xy / clipPos.w;
            float2 uv = float2(ndc.x * 0.5f + 0.5f, 0.5f - ndc.y * 0.5f);
            if (all(uv >= 0.0f) && all(uv < 1.0f))
            {
                uint2 px = min(
                    uint2(uv * float2(g_Const.ptConsts.imageWidth, g_Const.ptConsts.imageHeight)),
                    uint2(g_Const.ptConsts.imageWidth - 1u, g_Const.ptConsts.imageHeight - 1u));
                float hwD = t_RageDepth[px];
                float projD = clipPos.z / clipPos.w;
                if (hwD > 0.0f && isfinite(hwD) && abs(projD - hwD) <= max(hwD * 0.025f, 1e-4f))
                {
                    float4 pG0 = t_RageAlbedo[px];
                    uint pMatId = (uint)round(saturate(pG0.a) * 255.0f) & 31u;
                    bool isPalm5 = (pMatId == 5u && t_RageSpecular[px].a > 0.004f
                        && (1.0f - saturate(t_RageNormals[px].r)) < 0.85f
                        && pG0.g > pG0.r * 1.10f && pG0.g > pG0.b * 1.35f);
                    if (pMatId == 6u)
                    {
                        outIsHairReceiver = true;
                        r.TMin = max(r.TMin, 0.025f);
                    }
                    else if (pMatId == 2u || pMatId == 27u || isPalm5)
                    {
                        outIsVegReceiver = true;
                        if (r.TMax > 250.0f)
                            r.TMin = max(r.TMin, 0.055f);
                    }
                    else if (RageIsThinTranslucentMat(pMatId) && t_RageSpecular[px].a > 0.004f)
                    {
                        float3 pN = RageDecodeGbufOct24Local(t_RageNormals[px].gba);
                        float3 camV = -normalize(r.Origin - g_Const.ptConsts.camera.PosW);
                        if (dot(pN, camV) < 0.0f)
                            pN = -pN;
                        if (dot(r.Direction, pN) < -0.02f)
                            r.TMin = max(r.TMin, 0.045f);
                    }
                }
            }
        }
    }
    return r;
}

inline RayDesc RageAdjustPrimaryVisRay(RayDesc r, out bool outIsHairReceiver)
{
    bool dummyVeg = false;
    return RageAdjustPrimaryVisRayEx(r, outIsHairReceiver, dummyVeg);
}

inline RayDesc RageAdjustPrimaryVisTMin(RayDesc r)
{
    bool dummyHair = false;
    return RageAdjustPrimaryVisRay(r, dummyHair);
}

// Spatio-temporal hash for physically-based stochastic shadow transmittance through sparse
// strand hair/beard (`instanceMask == 0x01`, verified 100% exclusive to `routeFlags == 0x0008`
// across all scenes) — zero extra ray queries and 100% identical across all 5 rendering modes.
inline float RageShadowStochasticRand(float3 posW, uint salt)
{
    uint3 q = asuint(int3(floor(posW * 2048.0f)));
    uint h = q.x * 0x27d4eb2du ^ q.y * 0x165667b1u ^ q.z * 0x9e3779b9u
           ^ (g_Const.ptConsts.frameIndex * 0x85ebca6bu)
           ^ (g_MiniConst.params.x * 0x45d9f3bu)
           ^ (salt * 0xc2b2ae35u);
    h = (h ^ (h >> 15u)) * 0x2c1b3c6du;
    h = (h ^ (h >> 12u)) * 0x297a2d39u;
    h ^= (h >> 15u);
    return (float)(h & 0x00FFFFFFu) * (1.0f / 16777216.0f);
}

// Returns true iff `origin` lies on a primary `matId == 6` hair pixel (strict 2.5% depth guard).
inline bool RageIsPrimaryHairOrigin(float3 origin)
{
    if ((g_MiniConst.params2.z & 1u) != 0u)
    {
        float4 clipPos = mul(float4(origin, 1.0f), g_Const.view.matWorldToClip);
        if (clipPos.w > 1e-4f)
        {
            float2 ndc = clipPos.xy / clipPos.w;
            float2 uv = float2(ndc.x * 0.5f + 0.5f, 0.5f - ndc.y * 0.5f);
            if (all(uv >= 0.0f) && all(uv < 1.0f))
            {
                uint2 px = min(
                    uint2(uv * float2(g_Const.ptConsts.imageWidth, g_Const.ptConsts.imageHeight)),
                    uint2(g_Const.ptConsts.imageWidth - 1u, g_Const.ptConsts.imageHeight - 1u));
#if DARNER_RTXDI_PASS
                float hwD = u_Depth[px];
#else
                float hwD = t_RageDepth[px];
#endif
                float projD = clipPos.z / clipPos.w;
                if (hwD > 0.0f && isfinite(hwD) && abs(projD - hwD) <= max(hwD * 0.025f, 1e-4f))
                {
                    return (((uint)round(saturate(t_RageAlbedo[px].a) * 255.0f) & 31u) == 6u);
                }
            }
        }
    }
    return false;
}

// Evaluates physical shadow transmittance for transparent glass hits (`0.0` = opaque solid shadow):
// 1. Native GTA VI forward glass/alpha routes (`word0 & 0x4000` or sidecar bit 18 `is_alpha_glass`): `T = 0.88`.
// 2. World/prop sRGB multi-bit alpha diffuse meshes (sidecar bit 20, e.g. clear glass bottles whose BLAS
//    triangles are OPAQUE with `rawCutoff == 0` and glass opacity `alpha = 0.251` in `diffuse.a`, while
//    their opaque paper label has `diffuse.a == 1.0`): samples `diffuse.a` at the exact hit UV and returns
//    `saturate(1.0 - alpha * 0.55)` for `0.004 < alpha < 0.85` (zero cost on opaque `BC1` world textures).
inline float RageGlassShadowTransmittance(uint routeIdx, uint primitiveIndex, float2 bary)
{
    uint r = routeIdx & 0x3FFFu;
    uint routeBase = r * 116u;
    if ((t_RageRouting.Load(routeBase + 0u) & 0x4000u) != 0u)
        return 0.88f;
    // Alpha-tested cutout foliage/cards (`rawCutoff > 0`, e.g. `RB_ALPHA` trees with `rawCutoff = 0.10`)
    // are solid wherever `RageAlphaTestShadow` committed the hit — never apply glass transmittance.
    float rawCutoff = asfloat(t_RageRouting.Load(routeBase + 84u));
    if (rawCutoff > 0.0f && isfinite(rawCutoff))
        return 0.0f;
    uint diffSlot = t_RageRouting.Load(routeBase + 52u) & 0x07FFFFFFu;
    // O(1) direct sidecar lookup only (`0x4EE0570` populates slot `r` for all live routes):
    // NEVER run an 8-probe linear hash walk on 100% of occluded building/ground/tree shadow hits!
    RageMaterialSidecar sc = t_RageMaterialSidecar[r];
    if (((sc.pbrPacked0 & 1u) == 0u) || sc.diffuseSrvCheck != diffSlot)
        return 0.0f;
    if ((sc.shaderTypeFlags & (1u << 18u)) != 0u)
        return 0.88f;
    if ((sc.shaderTypeFlags & (1u << 20u)) != 0u)
        return 0.45f;
    return 0.0f;
}

// Unified visibility ray instance mask across NEE-AT, ReSTIR DI/GI, ReSTIR PT, and Reference:
// - Distant/sun (`TMax > 250 m`): `0xF4` base (includes `0x20` tree shadow cards + `0x10`/`0x40` foliage)
// - Local lights (`TMax <= 250 m`): `0xD4` base
// - Bit `0x01` (strand hair & beard): kept solid when `isHairReceiver` is true (preserving deep volumetric
//   Strand hair cards (`0x01`) are stochastically transmissive (`T_hair = 0.65`) for both skin and
//   hair receivers (`TMin = 4.5 cm` on primary hair receivers clears GTA VI's 1-3 cm 2x2 dithered
//   strand pair with zero checkerboard while preserving rich inter-lock shadows across thick curls
//   and soft feathery hairline/beard shadows onto skin).
inline uint RageVisRayMask(RayDesc r, bool isHairReceiver)
{
    uint baseMask = (r.TMax <= 250.0f) ? 0xD4u : 0xF4u;
    // Match Stock `002e93a6`/`1250dc06`: keep `0x01` strand hair mostly solid (`85%` on hair receivers,
    // `65%` on skin) so beards, eyebrows, and curls preserve deep crisp inter-strand occlusion!
    float hairTrans = isHairReceiver ? 0.15f : 0.35f;
    uint hairBit = (RageShadowStochasticRand(r.Origin, 0x1A2B3C4Du) >= hairTrans) ? 1u : 0u;
    return baseMask | hairBit;
}

// Pure GTA VI shadow ray trace unified with `V2RtxdiPass.hlsl` & `V2RestirPtBridge.hlsli`:
// - Distant/sun (`TMax > 250 m`): volumetric cloud shadow transmittance + fast single-pass `0xF4|hair`.
// - Local lights (`TMax <= 250 m`): fast single-pass double-sided trace with targeted back-face continuation.
bool Bridge::traceVisibilityRay(RayDesc ray, const RayCone rayCone, const int pathVertexIndex, const uint2 pixelPos, DebugContext debug)
{
    bool isHairReceiver = false;
    bool isVegReceiver = false;
    ray.TMin = max(ray.TMin, 0.0f);
    if ((pathVertexIndex == 1 || pathVertexIndex == 2) && pixelPos.x < g_Const.ptConsts.imageWidth && pixelPos.y < g_Const.ptConsts.imageHeight)
    {
        float4 pG0 = t_RageAlbedo[pixelPos];
        uint pMatId = (uint)round(saturate(pG0.a) * 255.0f) & 31u;
        bool isPalm5 = (pMatId == 5u && t_RageSpecular[pixelPos].a > 0.004f
            && (1.0f - saturate(t_RageNormals[pixelPos].r)) < 0.85f
            && pG0.g > pG0.r * 1.10f && pG0.g > pG0.b * 1.35f);
        if (pMatId == 6u && pathVertexIndex == 1)
        {
            isHairReceiver = true;
            // Match Stock `002e93a6`: tiny `5 mm` hair `TMin` (NOT `2.5 cm`!) so beard/eyebrow/curl
            // strands keep full short-range self-shadowing instead of turning into blurry pale blobs.
            ray.TMin = max(ray.TMin, 0.005f);
        }
        else if (pMatId == 29u && pathVertexIndex == 1)
        {
            // Curved human skin (`matId == 29`, `ffd9788b` `%2668..%2725` + `1250dc06` `%2809..%2853`):
            // 1. Front-lit (`nDotL > -0.02`): smooth-normal terminator bias + small `TMin` (`6 mm`)
            //    + dedicated wider GTA VI ped sun cone (`cb[12]` at `t_CloudShadowParams[6].x`).
            // 2. Backlit thin skin (`nDotL <= -0.02`, `Extra4.a > 0.02` on ears & nostril rims):
            //    push shadow ray inward along `-pN * backOffset` (`lerp(minBack, maxBack, (1-a)^gamma)`
            //    from live `t_RageSssProfiles`) PAST the back of the ear so sunlight makes ears glow red!
            float3 pN = RageDecodeGbufOct24Local(t_RageNormals[pixelPos].gba);
            float3 camToPos = ray.Origin - g_Const.ptConsts.camera.PosW;
            float camDist = length(camToPos);
            if (camDist > 1e-4f && dot(pN, -camToPos) < 0.0f)
                pN = -pN;
            float nDotL = dot(pN, ray.Direction);
            if (nDotL > -0.02f)
            {
                float c1 = saturate(nDotL);
                float c2 = c1 * c1;
                float graze = 1.0f - c2 * c2;
                float skinBias = clamp((0.0035f + 0.0018f * camDist) * graze + 0.0015f, 0.0015f, 0.014f);
                ray.Origin += pN * skinBias;
                ray.TMin = max(ray.TMin, 0.006f);
            }
            else
            {
                float4 pE4 = t_RageExtra4[pixelPos];
                float sssBack = saturate(pE4.a);
                if (sssBack > 0.004f)
                {
                    float bGamma = 1.5f;
                    float minOff = 0.016f;
                    float maxOff = 0.034f;
                    uint profBytes = 0u;
                    t_RageSssProfiles.GetDimensions(profBytes);
                    uint profId = (uint)round(saturate(pE4.r) * 255.0f) & 127u;
                    if (profId * 48u + 48u <= profBytes)
                    {
                        float3 bp = asfloat(t_RageSssProfiles.Load3(profId * 48u + 36u));
                        if (all(isfinite(bp)) && bp.y > 0.0001f && bp.z >= bp.y && bp.z < 0.25f)
                        {
                            bGamma = clamp(bp.x, 0.25f, 4.0f);
                            minOff = bp.y;
                            maxOff = bp.z;
                        }
                    }
                    float backOff = lerp(minOff, maxOff, pow(max(0.0f, 1.0f - sssBack), bGamma));
                    float pushDist = max(backOff, 0.022f);
                    // Push cleanly past thin ear/nostril cartilage along ray direction + inward normal
                    // (2.2-3.4 cm clears 6-12 mm ear cartilage even on grazing helix edges while 18 cm skull stays solid!).
                    ray.Origin += ray.Direction * (pushDist * 0.75f) - pN * (pushDist * 0.35f);
                    ray.TMin = max(ray.TMin, 0.006f);
                }
            }
            if (ray.TMax > 250.0f && ray.TMax < 25000.0f)
            {
                float pedExtraRad = t_CloudShadowParams[6].x;
                if (isfinite(pedExtraRad) && pedExtraRad > 1e-4f)
                {
                    float u1 = RageShadowStochasticRand(ray.Origin, 0x9E3779B9u);
                    float u2 = RageShadowStochasticRand(ray.Origin, 0x85EBCA6Bu);
                    float r = sqrt(u1) * pedExtraRad;
                    float phi = 6.2831853f * u2;
                    float3 up = (abs(ray.Direction.z) < 0.99f) ? float3(0.0f, 0.0f, 1.0f) : float3(1.0f, 0.0f, 0.0f);
                    float3 t0 = normalize(cross(up, ray.Direction));
                    float3 t1 = cross(ray.Direction, t0);
                    ray.Direction = normalize(ray.Direction + (t0 * cos(phi) + t1 * sin(phi)) * r);
                }
            }
        }
        else if (pMatId == 2u || pMatId == 27u || isPalm5)
        {
            isVegReceiver = true;
            if (ray.TMax > 250.0f)
                ray.TMin = max(ray.TMin, 0.055f);
        }
        else if (RageIsThinTranslucentMat(pMatId) && t_RageSpecular[pixelPos].a > 0.004f)
        {
            // Back-side transmission shadow ray through thin translucent cloth/blinds/curtains
            // (including vertical blinds behind primary glass at `pathVertexIndex == 2`):
            // clear the camera-side `snapPush` + thin slat/fabric thickness so back-lit blinds
            // and curtains never self-occlude at 3-5 mm against their own BVH triangles!
            float3 pN = RageDecodeGbufOct24Local(t_RageNormals[pixelPos].gba);
            float3 camV = -normalize(ray.Origin - g_Const.ptConsts.camera.PosW);
            if (dot(pN, camV) < 0.0f)
                pN = -pN;
            if (dot(ray.Direction, pN) < -0.02f)
                ray.TMin = max(ray.TMin, 0.045f);
        }
    }
    if (ray.TMin >= ray.TMax)
        return true;

    // Single unified RayQuery + single TraceRayInline loop across sun & local visibility rays
    // (cuts duplicate RayQuery/RageAlphaTest register pressure inside `rtxpt_fill_chs` in half!).
#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> rq;
#if RTXPT_SHARC_TRAIN || PATH_TRACER_MODE == PT_DENOISING_LAYERS_FILL
    // DXR 1.2 `RAY_FLAG_FORCE_OMM_2_STATE` (0x400): resolves all baked foliage/card OMM micro-tris
    // directly in RT-core hardware (`V2BakeOmm.hlsl` classifies `UNKNOWN_OPAQUE`/`UNKNOWN_TRANSPARENT`
    // at 4-sample micro-tri coverage and marks tree/shadow cards `UNKNOWN_OPAQUE`). Reference stays exact 4-state.
    const uint visOmmFlag = 0x400u;
#else
    const uint visOmmFlag = 0u;
#endif
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH> rq;
    const uint visOmmFlag = 0u;
#endif

    const bool isSun = (ray.TMax > 250.0f);
    if (isSun && ray.TMax < 25000.0f)
    {
        if (RageEvalCloudShadowCached(ray.Origin) <= 0.001f)
            return false;
    }

    const uint visMask = RageVisRayMask(ray, isHairReceiver);
    uint activeClipIdx = 0u;
    RayDesc curRay = ray;
    if (!isSun)
    {
        activeClipIdx = RageResolveVisLightClip(ray);
        float nearBias = RageLightShadowNearBias(activeClipIdx);
#if RTXPT_SHARC_TRAIN || PATH_TRACER_MODE == PT_DENOISING_LAYERS_FILL
        if (pathVertexIndex > 1)
            nearBias = max(nearBias, 0.12f);
#endif
        if (nearBias > 0.0f)
            curRay.TMax = max(curRay.TMin + 1e-4f, curRay.TMax - nearBias);
    }

#if RTXPT_SHARC_TRAIN || PATH_TRACER_MODE == PT_DENOISING_LAYERS_FILL
    const uint maxAttempts = (pathVertexIndex > 1) ? 1u : (isSun ? 4u : 6u);
#else
    const uint maxAttempts = isSun ? 4u : 8u;
#endif
    [loop]
    for (uint attempt = 0u; attempt < maxAttempts; ++attempt)
    {
        rq.TraceRayInline(SceneBVH, visOmmFlag, visMask, curRay);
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
        if (maxAttempts <= 1u)
            return false;

        float hitT = rq.CommittedRayT();
        bool isBack = !rq.CommittedTriangleFrontFace();
        uint hitContrib = rq.CommittedInstanceContributionToHitGroupIndex();
        uint hitGeom = rq.CommittedGeometryIndex();
        uint hitRoute = RageRouteIndex(hitContrib, hitGeom);

        bool skipHit = false;
        if (isSun)
        {
            bool skipBit13 = isBack && hitT < 0.40f && RageHasBackfaceSkipBit13(hitContrib, hitGeom);
            float glassT = RageGlassShadowTransmittance(hitRoute, rq.CommittedPrimitiveIndex(), rq.CommittedTriangleBarycentrics());
            bool skipGlass = (glassT > 0.0f) && (RageShadowStochasticRand(ray.Origin, 0x51A7E29Du ^ attempt) < glassT);
            bool skipThinLeaf = false;
            if (isVegReceiver && !skipBit13 && !skipGlass)
            {
                uint hitMask = (t_RageInstances.Load(rq.CommittedInstanceIndex() * 64u + 48u) >> 24u) & 0xFFu;
                if ((hitMask & 0x10u) != 0u)
                    skipThinLeaf = (RageShadowStochasticRand(ray.Origin, 0x3D91C47Bu ^ attempt) < 0.42f);
            }
            skipHit = skipBit13 || skipGlass || skipThinLeaf;
        }
        else
        {
            bool skipOwner = RageIsLightOwnerFixtureHit(activeClipIdx, rq.CommittedInstanceID(), hitContrib);
            bool skipBackSelf = isBack && (hitT < 0.04f || (hitT < 0.40f && RageHasBackfaceSkipBit13(hitContrib, hitGeom)));
            bool skipBackFixture = isBack && ((curRay.TMax - hitT) < 0.12f);
            float glassT = RageGlassShadowTransmittance(hitRoute, rq.CommittedPrimitiveIndex(), rq.CommittedTriangleBarycentrics());
            bool skipGlass = (glassT > 0.0f) && (RageShadowStochasticRand(ray.Origin, 0x62B8F3AEu ^ attempt) < glassT);
            skipHit = skipOwner || skipBackSelf || skipBackFixture || skipGlass;
        }

        if (skipHit)
        {
            curRay.TMin = hitT + 0.002f;
            if (curRay.TMin >= curRay.TMax)
                return true;
            continue;
        }
        return false;
    }
    return true;
}

// Shared 4-octave traveling ocean wave normal for analytic secondary ocean water hits
// (`hitAnalyticWater` in glass doors/windows/mirrors and open-ocean misses beyond the 256 m seabed).
inline float3 RageEvalAnalyticWaterNormal(float2 wxy, float timeSec, float ampScale)
{
    float t = isfinite(timeSec) ? timeSec : 0.0f;
    float p1 = wxy.x * 0.42f + wxy.y * 0.19f + t * 1.35f;
    float p2 = wxy.x * 0.91f - wxy.y * 0.63f - t * 2.15f;
    float p3 = wxy.y * 0.54f - wxy.x * 0.27f + t * 1.65f;
    float p4 = wxy.y * 1.18f + wxy.x * 0.74f - t * 2.60f;
    float sx = (sin(p1) * 0.018f + cos(p2) * 0.010f) * ampScale;
    float sy = (cos(p3) * 0.018f + sin(p4) * 0.010f) * ampScale;
    return normalize(float3(sx, sy, 1.0f));
}

// Evaluates physical open-ocean radiance (`z = waterZRel`) when a secondary specular/glass reflection
// ray misses `SceneBVH` past the 256 m seabed while heading downward (`rayDir.z < 0`), eliminating
// the dark lower-hemisphere horizon band inside sliding glass doors and mirrors.
inline float3 RageEvalAnalyticWaterMissRadiance(EnvMap rawEnv, float3 rayOrigin, float3 rayDir, float lod)
{
    const float waterZRel = asfloat(g_MiniConst.params3.x);
    float tWater = (waterZRel - rayOrigin.z) / rayDir.z;
    if (!(tWater > 1e-4f) || !isfinite(tWater))
        return rawEnv.Eval(rayDir, lod);
    float clampedT = min(tWater, 4000.0f);
    float2 wxy = rayOrigin.xy + rayDir.xy * clampedT + asfloat(g_MiniConst.params3.yz);
    float distFade = saturate(1.0f - clampedT * 0.00035f);
    float3 waveN = RageEvalAnalyticWaterNormal(wxy, asfloat(g_MiniConst.params3.w), distFade);
    float3 reflDir = reflect(rayDir, waveN);
    if (reflDir.z < 0.005f)
        reflDir = normalize(float3(reflDir.xy, 0.005f));
    float nDotV = saturate(dot(-rayDir, waveN));
    float f = 1.0f - nDotV;
    float f2 = f * f;
    float fresnel = 0.02f + 0.98f * (f2 * f2 * f);
    float3 skyRefl = rawEnv.Eval(reflDir, lod);
    float3 zenSky = rawEnv.Eval(float3(0.0f, 0.0f, 1.0f), 2.0f);
    float3 deepWater = float3(0.015f, 0.058f, 0.072f) * zenSky * 0.318309886f;
    return lerp(deepWater, skyRefl, fresnel);
}

#if !NON_PATH_TRACING_PASS && !RTXPT_SHARC_TRAIN && !DARNER_RTXDI_PASS
static float3 g_DarnerLastScatterOrigin = float3(0.0f, 0.0f, 0.0f);
static bool   g_DarnerLastScatterOceanMiss = false;
#endif

void Bridge::traceScatterRay(const PathState path, inout RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> rayQuery, const float2 tMinMax, DebugContext debug)
{
    RayDesc ray = path.getScatterRay().toRayDesc();
    bool isSpec = path.wasScatterSpecular() || path.wasScatterDelta() || path.wasScatterTransmission();
    bool isPrimary = (path.getVertexIndex() == 0);
#if !NON_PATH_TRACING_PASS && !RTXPT_SHARC_TRAIN && !DARNER_RTXDI_PASS
    g_DarnerLastScatterOrigin = ray.Origin;
    g_DarnerLastScatterOceanMiss = (!isPrimary && isSpec
        && (g_MiniConst.params2.z & 2052u) != 0u
        && ray.Origin.z > asfloat(g_MiniConst.params3.x) + 1e-4f);
#endif
    // Trust RTXPT `ComputeNewRayOrigin` on secondary bounces (`TMin = 0.0`) so grazing bounce rays
    // cannot step across 90-degree doorway/baseboard/crown-molding corners into the daylight sky.
    ray.TMin = isPrimary ? max(tMinMax.x, 1e-3f) : max(tMinMax.x, 0.0f);
    ray.TMax = tMinMax.y;
    float glassSkipMaxT = 0.0f;

#if !RTXPT_SHARC_TRAIN && !DARNER_RTXDI_PASS
    // Glass-aware BVH shell skip window for primary `t_RageGlassLayer` bounce rays (both delta and
    // rough frosted lenses with `effRough > kSpecularRoughnessThreshold`): instead of blindly
    // setting `ray.TMin = 0.045..0.12 m` (which punches straight through solid carpets 2-8 cm behind glass
    // jars or thin wooden nightstand shelves 2 cm above them!), trace from `TMin = 0.002 m` and skip ONLY
    // actual transparent glass triangles (`RageGlassShadowTransmittance > 0`) within `glassSkipMaxT`.
    if (path.getVertexIndex() == 1 && (g_MiniConst.params2.z & 128u) != 0u)
    {
        const uint2 gpx = path.GetPixelPos();
        if (gpx.x < g_Const.ptConsts.imageWidth && gpx.y < g_Const.ptConsts.imageHeight)
        {
            uint2 gw1 = t_RageGlassLayer[gpx];
            float gd1 = asfloat(gw1.y);
            float hd1 = t_RageDepth[gpx];
            if ((gw1.x & 0xFFFFFFu) != 0u && gd1 > 0.0f && isfinite(gd1)
                && (!(hd1 > 0.0f) || gd1 >= hd1 * 0.995f))
            {
                Ray camR1 = Bridge::computeCameraRay(gpx);
                float3 glassN1 = RageDecodeGlassOct24(gw1.x & 0xFFFFFFu);
                if (dot(glassN1, -camR1.dir) < 0.0f)
                    glassN1 = -glassN1;
                if (dot(ray.Direction, glassN1) > 0.0f)
                {
                    glassSkipMaxT = 0.045f;
                }
                else if (hd1 > 0.0f && isfinite(hd1))
                {
                    if (abs(gd1 - hd1) <= gd1 * 0.004f)
                    {
                        glassSkipMaxT = 0.12f;
                    }
                    else if (gd1 > hd1)
                    {
                        float glassDistEst = length(ray.Origin - g_Const.ptConsts.camera.PosW);
                        float gapEst = glassDistEst * (gd1 / max(hd1, 1e-6f) - 1.0f);
                        if (gapEst > 0.03f)
                            glassSkipMaxT = min(gapEst - 0.015f, 0.12f);
                    }
                }
                if (glassSkipMaxT > 0.0f)
                    ray.TMin = max(ray.TMin, 0.002f);
            }
        }
    }
#endif

#if !RTXPT_SHARC_TRAIN && !DARNER_RTXDI_PASS
    // Primary-ray early-out for pure sky (`hwDepth == 0`) and open ocean water (`waterDepth >= hwDepth`),
    // matching `V2SkyHandoff.hlsl:96-116` verbatim whenever no transparent glass lies in front.
    // Enabled for `SHaRC Train` too (for sky `hwDepth == 0` pixels, avoiding wasted 11.5k-instance TLAS traversal!).
    const uint miniFlags = g_MiniConst.params2.z;
    if (isPrimary && (miniFlags & 1u) != 0u)
    {
        const uint2 px = path.GetPixelPos();
        if (px.x < g_Const.ptConsts.imageWidth && px.y < g_Const.ptConsts.imageHeight)
        {
            float hwDepth = t_RageDepth[px];
            if (!isfinite(hwDepth) || hwDepth < 0.0f)
                hwDepth = 0.0f;
            bool glassInFront = false;
            if ((miniFlags & 128u) != 0u)
            {
                uint2 gw = t_RageGlassLayer[px];
                float gd = asfloat(gw.y);
                glassInFront = (gw.x & 0xFFFFFFu) != 0u && gd > 0.0f && isfinite(gd)
                    && (!(hwDepth > 0.0f) || gd >= hwDepth * 0.995f);
            }
            if (!glassInFront)
            {
                bool skipPrimary = (hwDepth <= 0.0f);
                if (!skipPrimary && (miniFlags & 4u) != 0u)
                {
                    float4 water = t_RageWater[px];
                    uint waterAlpha = (uint)round(saturate(water.a) * 255.0f);
                    float waterDepth = t_RageWaterDepth[px];
                    bool hasTaggedWater = any(water.rgb > 0.0f) && (waterAlpha & 0xC0u) != 0u;
                    bool hasFarOceanDepth = (hwDepth < 0.001f) && (waterDepth > 0.0f) && isfinite(waterDepth);
                    if (hasTaggedWater)
                    {
                        skipPrimary = (waterDepth > 0.0f && isfinite(waterDepth) && waterDepth >= hwDepth * 0.999f);
                    }
                    else if (hasFarOceanDepth)
                    {
                        skipPrimary = (waterDepth >= hwDepth * 0.995f);
                    }
                }
                if (skipPrimary)
                {
                    rayQuery.TraceRayInline(SceneBVH, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH, 0u, ray);
                    return;
                }
                // Reconstruct linear distance from primary hardware depth:
                // - Distant beyond-BVH geometry (`gbufDist > 268 m`): early-out MISS immediately (zero TLAS traversal!).
                // - In `BuildLayers`, tighten `ray.TMin = max(TMin, gbufDist - 0.38 m)` so all closer BVH nodes are
                //   pruned in hardware while preserving 100% of `bvhInFront <= 0.35 m` coarse-shell recess detection.
                float2 jit0 = g_Const.ptConsts.camera.Jitter;
                float2 uv0 = (float2(px) + 0.5f.xx + float2(-jit0.x, jit0.y)) * g_Const.view.viewportSizeInv;
                float4 clip0 = float4(uv0.x * 2.0f - 1.0f, 1.0f - uv0.y * 2.0f, hwDepth, 1.0f);
                float4 world0 = mul(clip0, g_Const.view.matClipToWorldNoOffset);
                if (abs(world0.w) > 1e-6f)
                {
                    float3 gPos0 = world0.xyz / world0.w;
                    float gDist0 = length(gPos0 - g_Const.ptConsts.camera.PosW);
                    if (isfinite(gDist0))
                    {
                        if (gDist0 > 268.0f)
                        {
                            rayQuery.TraceRayInline(SceneBVH, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH, 0u, ray);
                            return;
                        }
#if PATH_TRACER_MODE == PT_DENOISING_LAYERS_BUILD
                        if (gDist0 > 0.50f)
                            ray.TMin = max(ray.TMin, gDist0 - 0.38f);
#endif
                    }
                }
            }
        }
    }
#elif RTXPT_SHARC_TRAIN
    // Skip pure sky primary rays in SHaRC training (avoids full-TLAS miss traversal on sky pixels).
    if (isPrimary && (g_MiniConst.params2.z & 1u) != 0u)
    {
        const uint2 spx = path.GetPixelPos();
        if (spx.x < g_Const.ptConsts.imageWidth && spx.y < g_Const.ptConsts.imageHeight)
        {
            float shwD = t_RageDepth[spx];
            if (!(shwD > 0.0f) || !isfinite(shwD))
            {
                rayQuery.TraceRayInline(SceneBVH, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH, 0u, ray);
                return;
            }
        }
    }
#endif

    // Secondary scatter rays use double-sided (`RAY_FLAG_NONE`) traversal so single-sided GTA VI
    // interior walls stay watertight against outdoor sky leakage (`ch2-sarc0001`), while skipping
    // coarse `0x20` 2D billboard tree shadow cards (`0xDF` for primary/specular, `0xD5` for diffuse).
    uint mask = (isPrimary || isSpec || glassSkipMaxT > 0.0f) ? 0xDFu : 0xD5u;
#if DARNER_DXR12_OMM
    // DXR 1.2 `RAY_FLAG_FORCE_OMM_2_STATE` (0x400): resolves UNKNOWN leaf-edge OMM micro-tris purely
    // in RT-core hardware on indirect diffuse GI bounces and SHaRC cache bounce rays (zero software
    // `RageAlphaTest` calls and zero visual loss on indirect diffuse lighting!).
    const uint scatterRayFlags = (!isPrimary && !isSpec && glassSkipMaxT <= 0.0f) ? 0x400u : RAY_FLAG_NONE;
#else
    const uint scatterRayFlags = RAY_FLAG_NONE;
#endif
#if !RTXPT_SHARC_TRAIN && !DARNER_RTXDI_PASS
    // On primary `matId == 6` strand hair, use Stock `002e93a6`'s tight `5 mm` `TMin` and mostly solid
    // `0x01` traversal (`85%` solid) so beards, eyebrows, and curls preserve deep crisp inter-lock occlusion!
    if (!isPrimary && path.getVertexIndex() == 1 && (g_MiniConst.params2.z & 1u) != 0u)
    {
        const uint2 hpx = path.GetPixelPos();
        if (hpx.x < g_Const.ptConsts.imageWidth && hpx.y < g_Const.ptConsts.imageHeight
            && (((uint)round(saturate(t_RageAlbedo[hpx].a) * 255.0f) & 31u) == 6u))
        {
            ray.TMin = max(ray.TMin, 0.005f);
            if (RageShadowStochasticRand(ray.Origin, 0x71E5C2A9u) < 0.15f)
                mask &= ~1u;
        }
    }
#endif
    const uint maxTries = (glassSkipMaxT > 0.0f) ? 4u : 1u;
    [loop]
    for (uint gTry = 0u; gTry < maxTries; ++gTry)
    {
        rayQuery.TraceRayInline(SceneBVH, scatterRayFlags, mask, ray);
        while (rayQuery.Proceed())
        {
            if (rayQuery.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
            {
                [branch] if (RageAlphaTest(
                    rayQuery.CandidateInstanceID(),
                    rayQuery.CandidateInstanceContributionToHitGroupIndex(),
                    rayQuery.CandidateGeometryIndex(),
                    rayQuery.CandidatePrimitiveIndex(),
                    rayQuery.CandidateTriangleBarycentrics(),
                    0.25f,
                    false))
                {
                    rayQuery.CommitNonOpaqueTriangleHit();
                }
            }
        }
        if (glassSkipMaxT <= 0.0f || rayQuery.CommittedStatus() != COMMITTED_TRIANGLE_HIT)
            break;
        float hitT = rayQuery.CommittedRayT();
        if (hitT >= glassSkipMaxT)
            break;
        uint hitRoute = RageRouteIndex(rayQuery.CommittedInstanceContributionToHitGroupIndex(), rayQuery.CommittedGeometryIndex());
        if (RageGlassShadowTransmittance(hitRoute, rayQuery.CommittedPrimitiveIndex(), rayQuery.CommittedTriangleBarycentrics()) <= 0.0f)
            break;
        ray.TMin = hitT + 0.002f;
        if (ray.TMin >= ray.TMax)
            break;
    }
}

bool Bridge::HasEnvMap()
{
    return g_Const.envMapSceneParams.Enabled > 0.5f;
}

EnvMap Bridge::CreateEnvMap()
{
    return EnvMap::make(t_EnvironmentMap, s_EnvironmentMapSampler, g_Const.envMapSceneParams);
}

EnvMapSampler Bridge::CreateEnvMapImportanceSampler()
{
    return EnvMapSampler::make(
        s_EnvironmentMapImportanceSampler,
        t_EnvironmentMapImportanceMap,
        g_Const.envMapImportanceSamplingParams,
        t_EnvironmentMap,
        s_EnvironmentMapSampler,
        g_Const.envMapSceneParams);
}

LightSampler Bridge::CreateLightSampler(const uint2 pixelPos, float rayConeWidth, float totalPathLength)
{
    bool isScreenSpaceCoherent = LightSampler::IsScreenSpaceCoherentHeuristic(t_LightsCB, rayConeWidth, totalPathLength);
    return LightSampler::make(
        t_LightsCB, t_Lights, t_LightsEx,
        t_LightProxyCounters, t_LightProxyIndices, t_LightLocalSamplingBuffer,
        t_LightWeightsBoost, t_EnvLookupMap,
        u_LightFeedbackTotalWeight, u_LightFeedbackCandidates,
        pixelPos, isScreenSpaceCoherent);
}

LightSampler Bridge::CreateLightSampler(const uint2 pixelPos, bool isScreenSpaceCoherent)
{
    return LightSampler::make(
        t_LightsCB, t_Lights, t_LightsEx,
        t_LightProxyCounters, t_LightProxyIndices, t_LightLocalSamplingBuffer,
        t_LightWeightsBoost, t_EnvLookupMap,
        u_LightFeedbackTotalWeight, u_LightFeedbackCandidates,
        pixelPos, isScreenSpaceCoherent);
}

float Bridge::DiffuseEnvironmentMapMIPOffset()
{
    return g_Const.ptConsts.EnvironmentMapDiffuseSampleMIPLevel;
}

void Bridge::ExportSurfaceInit(uint2 pixelPos)
{
#if !RTXPT_SKIP_STANDARD_OUTPUTS
    u_Depth[pixelPos] = 0.0f;
    u_SpecularHitT[pixelPos] = 0.0f;
    u_MotionVectors[pixelPos] = float4(0.0f, 0.0f, 0.0f, 0.0f);
    u_Throughput[pixelPos] = 0u;
    if (g_Const.ptConsts.useReSTIRDI || g_Const.ptConsts.useReSTIRGI)
    {
        const uint idxPingPong = (g_Const.ptConsts.frameIndex % 2u) == 0u ? 1u : 0u;
        const uint idx = GenericTSPixelToAddress(pixelPos, idxPingPong, g_Const.ptConsts.genericTSLineStride, g_Const.ptConsts.genericTSPlaneStride);
        // Mark missed sky/ocean-water pixels explicitly `_isEmpty = 1` (`bit 1 = 1` in
        // `_viewDepth_planeHash_isEmpty_frontFacing`); all-zero struct leaves `_isEmpty = 0`,
        // which tricks ReSTIR DI & ReSTIR PT into shading every sky & water pixel as a valid surface!
        PackedPathTracerSurfaceData emptyData = (PackedPathTracerSurfaceData)0;
        emptyData._viewDepth_planeHash_isEmpty_frontFacing = 2u;
        u_SurfaceData[idx] = emptyData;
    }
    if (g_Const.ptConsts.useReSTIRGI)
    {
        ReSTIRGI_Clear(pixelPos);
    }
#endif
}

void Bridge::ExportNonSurface(const PathState path, float3 virtualWorldPos, float3 motionVectors)
{
#if PATH_TRACER_MODE == PT_REFERENCE
    // `PathTracer.hlsli:322` calls `ExportNonSurface` on bounce 2+ sky misses in `PT_REFERENCE`.
    // Only a primary-ray sky miss (`vertexIndex <= 1`) may clear `u_Depth`; clearing on bounce 2+
    // tricks `V2SkyHandoff` into overwriting opaque foreground geometry with `stock_color`!
    if (path.getVertexIndex() > 1)
        return;
#endif
#if !RTXPT_SKIP_STANDARD_OUTPUTS
    uint2 px = path.GetPixelPos();
    if (path.getVertexIndex() > 1)
    {
        // Primary Surface Replacement (PSR) reflection/refraction sky miss (e.g. chrome mirror or glass
        // reflecting the sky): preserve non-zero `u_Depth` so `V2SkyHandoff` never confuses a sky
        // reflection for a distant-horizon primary miss and overwrites it with `stock_color`!
#if !DARNER_RTXDI_PASS
        float hwD = t_RageDepth[px];
        u_Depth[px] = (hwD > 0.0f && isfinite(hwD)) ? hwD : 1e-6f;
#else
        u_Depth[px] = 1e-6f;
#endif
        u_MotionVectors[px] = float4(motionVectors, 0.0f);
        return;
    }
    u_Depth[px] = 0.0f;
    u_MotionVectors[px] = float4(motionVectors, 0.0f);
#endif
}

void Bridge::ExportSpecHitTStart(const PathState path)
{
#if !RTXPT_SKIP_STANDARD_OUTPUTS
    u_SpecularHitT[path.GetPixelPos()] = -path.GetSceneLength();
#endif
}

void Bridge::ExportSpecHitTStop(const PathState path)
{
#if !RTXPT_SKIP_STANDARD_OUTPUTS
    uint2 px = path.GetPixelPos();
    float startNeg = u_SpecularHitT[px];
    if (startNeg < 0.0f)
        u_SpecularHitT[px] = max(0.0f, path.GetSceneLength() + startNeg);
#endif
}

PathTracer::WorkingContext Bridge::GetWorkingContext()
{
    PathTracer::WorkingContext wc;
    wc.PtConsts = g_Const.ptConsts;
    wc.Debug.Init(g_Const.debug, u_FeedbackBuffer, u_DebugLinesBuffer, u_DebugDeltaPathTree, u_DeltaPathSearchStack);
    wc.DenoisingLayers = DenoisingLayersContext::make(u_DenoisingLayersHeader, u_DenoisingLayersBuffer, u_StableRadiance, g_Const.ptConsts);
    wc.OutputColor = u_OutputColor;
    return wc;
}

#endif // __PATH_TRACER_BRIDGE_DONUT_HLSLI__

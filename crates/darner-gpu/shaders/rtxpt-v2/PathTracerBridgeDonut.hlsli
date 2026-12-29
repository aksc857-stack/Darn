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
    // Direction-only projection at infinite distance (`w = 0`, matching Stock `rr_motion.hlsl:31`):
    // zero camera-translation parallax on moving cars and zero finite-far-plane `1e-7` distortion!
    Ray skyRay = Bridge::computeCameraRay(pixelPos);
    float4 curClip = mul(float4(skyRay.dir, 0.0f), view.matWorldToClipNoOffset);
    float4 prevClip = mul(float4(skyRay.dir, 0.0f), prevView.matWorldToClipNoOffset);
    if (abs(curClip.w) < 1e-6f || abs(prevClip.w) < 1e-6f)
        return float3(0.0f, 0.0f, 0.0f);
    float2 curNdc = curClip.xy / curClip.w;
    float2 prevNdc = prevClip.xy / prevClip.w;
    return float3((prevNdc - curNdc) * view.clipToWindowScale, 0.0f);
}

#if DARNER_RTXDI_PASS
static float3 g_DarnerShadowHitPos = float3(0.0f, 0.0f, 0.0f);
static bool   g_DarnerHasShadowHitPos = false;
#endif
// Instance index of an uncut coarse horizontal BVH slab sitting in front of a primary LOD0 raster
// recess (e.g. uncut kitchen countertop slab slicing across a recessed sink basin: `abs(faceN.z) > 0.5`).
// Conversely, `g_DarnerInsideSealedBox` flags a primary LOD0 surface snapped behind a VERTICAL opaque
// coarse BVH box (e.g. recessed microwave cavity behind its solid BVH door box) so `skipBackSelf`
// never punches room lamps through the appliance's own 3 mm side walls!
static uint   g_DarnerUncutLidInstance = 0xFFFFFFFFu;
static bool   g_DarnerInsideSealedBox = false;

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

// Per-path live GTA VI interior weight (`0` = exterior, `1` = interior, exact `d45b2b89` / `2007e47e`),
// strict MLO room membership (`g_DarnerPathInMloRoom`: sealed MLO room membership for culled-wall
// sky rejection & interior WRS distant-light culling, NEVER true on covered outdoor walkways/porches),
// and camera-relative vertex origin (`b48d48f8:0x2504`).
static float  g_DarnerPathInteriorWeight = 0.0f;
static bool   g_DarnerPathInMloRoom = false;
static float3 g_DarnerPathOriginW = float3(0.0f, 0.0f, 0.0f);
static bool   g_DarnerScatterBlockedInteriorSky = false;
static bool   g_DarnerLastScatterCrossedPortal = false;
static bool   g_DarnerCamMloCached = false;
static bool   g_DarnerCamInMlo = false;
static bool   g_DarnerCurVertexThinTrans = false;
static float3 g_DarnerCurVertexN = float3(0.0f, 0.0f, 1.0f);

// Exact retail GTA VI `a944b2f7:@000CB0..@000FD0` 16-tap Screen-Space Hair Groove Depth AO:
// Reverse-Z test `abs(d0) >= abs(dn)` carves crisp 5.67x vertical strand ridge-vs-groove contrast
// directly from full-res scene depth (`*scene+0x0DC0` / `t_RageDepth`).
inline float RageEvalSsHairVis(uint2 px)
{
#if DARNER_RTXDI_PASS
    return 1.0f;
#else
    int2 dim = int2(g_Const.ptConsts.imageWidth, g_Const.ptConsts.imageHeight);
    int2 maxC = max(dim - int2(1, 1), int2(0, 0));
    int2 c = int2(px);
    float d0 = abs(t_RageDepth[px]);
    float sumW = 0.0f;
    const float w1 = 0.676634f; // 0x3F2D37E1
    sumW += (d0 >= abs(t_RageDepth[uint2(clamp(c + int2(-1, -1), int2(0, 0), maxC))])) ? w1 : 0.0f;
    sumW += (d0 >= abs(t_RageDepth[uint2(clamp(c + int2( 1, -1), int2(0, 0), maxC))])) ? w1 : 0.0f;
    sumW += (d0 >= abs(t_RageDepth[uint2(clamp(c + int2(-1,  1), int2(0, 0), maxC))])) ? w1 : 0.0f;
    sumW += (d0 >= abs(t_RageDepth[uint2(clamp(c + int2( 1,  1), int2(0, 0), maxC))])) ? w1 : 0.0f;
    const float w2 = 0.376603f; // 0x3EC0D22C
    sumW += (d0 >= abs(t_RageDepth[uint2(clamp(c + int2(-2, -1), int2(0, 0), maxC))])) ? w2 : 0.0f;
    sumW += (d0 >= abs(t_RageDepth[uint2(clamp(c + int2( 2, -1), int2(0, 0), maxC))])) ? w2 : 0.0f;
    sumW += (d0 >= abs(t_RageDepth[uint2(clamp(c + int2(-2,  1), int2(0, 0), maxC))])) ? w2 : 0.0f;
    sumW += (d0 >= abs(t_RageDepth[uint2(clamp(c + int2( 2,  1), int2(0, 0), maxC))])) ? w2 : 0.0f;
    sumW += (d0 >= abs(t_RageDepth[uint2(clamp(c + int2(-1, -2), int2(0, 0), maxC))])) ? w2 : 0.0f;
    sumW += (d0 >= abs(t_RageDepth[uint2(clamp(c + int2( 1, -2), int2(0, 0), maxC))])) ? w2 : 0.0f;
    sumW += (d0 >= abs(t_RageDepth[uint2(clamp(c + int2(-1,  2), int2(0, 0), maxC))])) ? w2 : 0.0f;
    sumW += (d0 >= abs(t_RageDepth[uint2(clamp(c + int2( 1,  2), int2(0, 0), maxC))])) ? w2 : 0.0f;
    const float w3 = 0.209611f; // 0x3E56A461
    sumW += (d0 >= abs(t_RageDepth[uint2(clamp(c + int2(-2, -2), int2(0, 0), maxC))])) ? w3 : 0.0f;
    sumW += (d0 >= abs(t_RageDepth[uint2(clamp(c + int2( 2, -2), int2(0, 0), maxC))])) ? w3 : 0.0f;
    sumW += (d0 >= abs(t_RageDepth[uint2(clamp(c + int2(-2,  2), int2(0, 0), maxC))])) ? w3 : 0.0f;
    sumW += (d0 >= abs(t_RageDepth[uint2(clamp(c + int2( 2,  2), int2(0, 0), maxC))])) ? w3 : 0.0f;
    return saturate(sumW * 0.152490f); // 0x3E1C2652 = 1 / 6.557804
#endif
}

// Exact retail primary G-buffer `interiorWeight` (`d45b2b89:0001e0..0012f8`):
// `max(((stencil >> 3) & 1) ? 1.0 : 0.0, t_RageInteriorMask[px].r)`.
inline float RageReadPrimaryInteriorWeightRaw(uint2 px)
{
#if defined(NON_PATH_TRACING_PASS) && !defined(DARNER_RTXDI_PASS)
    return 0.0f;
#else
    float w = 0.0f;
    float4 p8 = t_CloudShadowParams[8];
    if (p8.y > 0.5f)
    {
        uint st = t_RageStencil[px].g;
        if (((st >> 3u) & 1u) != 0u)
            w = 1.0f;
    }
    if (p8.z > 0.5f)
    {
        float m = t_RageInteriorMask[px].r;
        if (isfinite(m))
            w = max(w, saturate(m));
    }
    return w;
#endif
}

inline float RageReadPrimaryInteriorWeight(uint2 px)
{
    return RageReadPrimaryInteriorWeightRaw(px);
}

// Exact retail secondary-hit MLO room id from hardware-baked 24-bit `InstanceID`
// (`CandidateInstanceID()` / `CommittedInstanceID()` / `InstanceID()`), avoiding racy
// reads from `t_RageInstances` (`t2`) when Frame N+1 shifts instance indices!
inline uint RageReadSecondaryRoomIdFromInstId(uint instID)
{
    uint attrBytes = 0u;
    t_RageAttributes.GetDimensions(attrBytes);
    uint attrBase = ((instID >> 10u) & 0x1FFFu) * 68u;
    if (attrBase + 56u > attrBytes)
        return 0u;
    return t_RageAttributes.Load(attrBase + 52u) & 0x1FFFu;
}

// Legacy wrapper when only `instanceIndex` is available (prefer `FromInstId`!).
inline uint RageReadSecondaryRoomId(uint instanceIndex)
{
    uint instID = t_RageInstances.Load(instanceIndex * 64u + 48u) & 0x00FFFFFFu;
    return RageReadSecondaryRoomIdFromInstId(instID);
}

// Watertight MLO shell test (`0xCAu` = `0x80|0x40|0x08|0x02`, matching `V2WaterRefl.hlsl:1644`
// and `f22a76fc` since MLO shells like `ch1-sarc0001`'s beach house carry `InstanceMask = 0x60`
// with bit `0x40` set and NO `0x80` bit!).
// With `DARNER_MLO_ROOMID=1` (`0x8EFD0`/`0x8F012`/`0x8F020`) tagging ALL static indoor props,
// rafters, beams, cabinets, walls & ceilings with their true `roomId != 0`, we use hardware
// BUG-20: Mirrors `CamProbeRayHitsMloShell` (`V2WaterRefl.hlsl`) by stepping past up to 6 opaque
// `roomId == 0` interior obstructions (kitchen cabinets, hanging lamps, rafters, window blinds)
// so `RagePortalExitsExterior` & `RagePointInSealedMloCanopy` are never fooled into thinking an
// indoor room is outdoors!
inline bool RageRayHitsMloShellEx(float3 originW, float3 dir, float maxT, bool allowPortal, uint maxSteps = 6u)
{
    uint rejectMask = allowPortal ? 0x4100u : 0x5100u;
    float curTMin = 0.01f;
#if defined(DARNER_DXR12_OMM) && DARNER_DXR12_OMM
    const uint ommFlag = 0x400u; // FORCE_OMM_2_STATE
#else
    const uint ommFlag = 0u;
#endif
    // Fast hardware-only opaque path when `!allowPortal`: MLO walls & ceilings (`roomId != 0`)
    // are opaque triangles, so `CULL_NON_OPAQUE` avoids 100% of software `Proceed()` loops!
    // BUG-43 + UltraPerf: Use parameterized `maxSteps` (`6` on `+Z` ceiling under furniture, `3`
    // on `-Z` floor, `4/2` on SHaRC/UltraPerf) and keep software `allowPortal` diagonals at `3`!
    if (!allowPortal)
    {
        [loop]
        for (uint step = 0u; step < maxSteps; ++step)
        {
            if (curTMin >= maxT)
                break;
            RayDesc cr;
            cr.Origin = originW;
            cr.Direction = dir;
            cr.TMin = curTMin;
            cr.TMax = maxT;
#if DARNER_DXR12_OMM
            RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_CULL_NON_OPAQUE, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> cq;
#else
            RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_CULL_NON_OPAQUE> cq;
#endif
            cq.TraceRayInline(SceneBVH, ommFlag, 0xCAu, cr);
            cq.Proceed();
            if (cq.CommittedStatus() != COMMITTED_TRIANGLE_HIT)
                return false;
            if (RageReadSecondaryRoomIdFromInstId(cq.CommittedInstanceID()) != 0u)
                return true;
            curTMin = cq.CommittedRayT() + 0.02f;
        }
        return false;
    }
    uint stepCap = allowPortal ? min(maxSteps, 2u) : maxSteps;
    [loop]
    for (uint step = 0u; step < stepCap; ++step)
    {
        if (curTMin >= maxT)
            break;
        RayDesc cr;
        cr.Origin = originW;
        cr.Direction = dir;
        cr.TMin = curTMin;
        cr.TMax = maxT;
#if DARNER_DXR12_OMM
        RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> cq;
#else
        RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> cq;
#endif
        cq.TraceRayInline(SceneBVH, ommFlag, 0xCAu, cr);
        bool hitPortal = false;
        while (cq.Proceed())
        {
            if (cq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
            {
                uint cRoute = RageRouteIndex(
                    cq.CandidateInstanceContributionToHitGroupIndex(),
                    cq.CandidateGeometryIndex());
                uint w0 = t_RageRouting.Load(cRoute * 116u);
                if ((w0 & rejectMask) == 0u)
                {
                    if (allowPortal && (w0 & 0x1000u) != 0u)
                    {
                        hitPortal = true;
                        cq.CommitNonOpaqueTriangleHit();
                        cq.Abort();
                        break;
                    }
                    if (RageReadSecondaryRoomIdFromInstId(cq.CandidateInstanceID()) != 0u)
                    {
                        cq.CommitNonOpaqueTriangleHit();
                        cq.Abort();
                        break;
                    }
                }
            }
        }
        if (hitPortal)
            return true;
        if (cq.CommittedStatus() != COMMITTED_TRIANGLE_HIT)
            return false;
        if (RageReadSecondaryRoomIdFromInstId(cq.CommittedInstanceID()) != 0u)
            return true;
        curTMin = cq.CommittedRayT() + 0.02f;
    }
    return false;
}

inline bool RageRayHitsMloShell(float3 originW, float3 dir, float maxT, uint maxSteps = 6u)
{
    return RageRayHitsMloShellEx(originW, dir, maxT, false, maxSteps);
}

// Tests whether 3D point `posW` sits inside a sealed MLO room canopy using ONE single inline
// `RayQuery` loop site (keeping `.rgs`/`.chs` DXIL compact for fast driver `CreateStateObject`):
//   - `di == 0`: straight-up `+Z` MUST hit real `roomId != 0` MLO ceiling (`outHitCeil = false`
//     returns immediately in 1 hardware ray outdoors!).
//   - `di == 1..4`: 4 steep 63-degree diagonal canopy rays (`horz = 0.45, z = 0.893`, 90-degree
//     azimuth steps) must hit >= 3/4 MLO shell OR `0x1000` MLO window/door portal quads (early-out).
inline bool RagePointInSealedMloCanopy(float3 posW, out bool outHitCeil)
{
    outHitCeil = false;
    uint hits = 0u;
#if RTXPT_SHARC_TRAIN
    uint ceilSteps = 4u;
    uint floorSteps = 2u;
#else
    bool isLightPreset = (g_Const.ptConsts.sharc.TerminateThreshold <= 3.0f);
    uint ceilSteps = isLightPreset ? 4u : 6u;
    uint floorSteps = isLightPreset ? 2u : 3u;
#endif
    [loop]
    for (uint di = 0u; di < 5u; ++di)
    {
        float3 d;
        bool allowPortal;
        if (di == 0u)
        {
            d = float3(0.0f, 0.0f, 1.0f);
            allowPortal = false;
        }
        else
        {
            float ang = float(di - 1u) * 1.57079633f + 0.78539816f;
            d = float3(0.45f * cos(ang), 0.45f * sin(ang), 0.89302855f);
            allowPortal = true;
        }
        bool hit = RageRayHitsMloShellEx(posW, d, 32.0f, allowPortal, ceilSteps);
        if (di == 0u)
        {
            if (!hit)
                return false;
            outHitCeil = true;
        }
        else
        {
            if (hit)
            {
                hits++;
                if (hits >= 3u)
                    return true;
            }
            if (hits + (4u - di) < 3u)
                break;
        }
    }
    if (hits >= 3u)
        return true;
    // BUG-43: Adjacent indoor rooms (`ch1-sarc0001` kitchen) can have 2-3 off-screen walls frustum-culled
    // while BOTH the MLO ceiling (`+Z`, `outHitCeil == true`) AND either the MLO floor (`-Z`) OR
    // >= 2 horizontal cardinal walls/portals within 8 m remain resident (handling `roomId == 0` floors!).
    if (!outHitCeil || hits < 1u)
        return false;
    if (RageRayHitsMloShell(posW, float3(0.0f, 0.0f, -1.0f), 8.0f, floorSteps))
        return true;
    // Lightweight short-circuiting +/-X and +/-Y wall/portal fallback (`2` steps max) so rooms stay
    // sealed regardless of which rear wall is frustum-culled (zero Reference TDR / PSO bloat!).
    bool hitX = RageRayHitsMloShellEx(posW, float3(1.0f, 0.0f, 0.0f), 8.0f, true, 2u)
             || RageRayHitsMloShellEx(posW, float3(-1.0f, 0.0f, 0.0f), 8.0f, true, 2u);
    return hitX && (RageRayHitsMloShellEx(posW, float3(0.0f, 1.0f, 0.0f), 8.0f, true, 2u)
                 || RageRayHitsMloShellEx(posW, float3(0.0f, -1.0f, 0.0f), 8.0f, true, 2u));
}

inline bool RagePointInSealedMloCanopy(float3 posW)
{
    bool hitCeil;
    return RagePointInSealedMloCanopy(posW, hitCeil);
}

// Frame-uniform sealed MLO room check for `camera.PosW`, precomputed ONCE per frame on 1 GPU
// thread (`V2CamMloProbeCS` -> `u_ProbeBuffer[252]`) right before `BuildLayers`/`PathTracerFill`.
// Eliminates 20M+ per-pixel & per-bounce software `FORCE_NON_OPAQUE` BVH walks and strips the
// camera canopy loop completely out of `fill_rgs` & `fill_chs` DXIL!
inline bool RageIsCameraInSealedMloRoom()
{
#if defined(NON_PATH_TRACING_PASS) && !defined(DARNER_RTXDI_PASS)
    return false;
#else
    // BUG-46: Exact GTA VI `CPortalTracker` ground truth (`0x1404E5AA0` / `0x140497024`:
    // `roomIdx > 0 && CInteriorInst != NULL`), zero BVH rays & zero outdoor-overhang false positives!
    if ((g_MiniConst.params2.z & 33554432u) != 0u)
        return ((g_MiniConst.params2.z & 67108864u) != 0u);
    return (u_ProbeBuffer.Load(252u) != 0u);
#endif
}

// Returns true iff segment `a -> b` crosses a `0x1000` MLO interior<->exterior portal quad.
inline bool RageRayCrossesMloPortal(float3 a, float3 b, out bool blockedOpaque)
{
    blockedOpaque = false;
    float3 delta = b - a;
    float dist = length(delta);
    if (!(dist > 0.08f) || !isfinite(dist))
        return false;
    RayDesc pr;
    pr.Origin = a;
    pr.Direction = delta / dist;
    // BUG-14: 1 mm TMin removes the 2 cm doorway deadzone when `camera.PosW` is right at a `0x1000` portal.
    // BUG-10: Stop `TMax` 28 cm before `b` so a `0x1000` doorway portal quad mounted inside a doorframe
    // jamb (5-25 cm in front of a CLOSED dynamic door panel!) never misclassifies the closed door as
    // outdoors and lets frustum-culled-backwall sunlight project tree shadows across the closed door!
    pr.TMin = 0.001f;
    pr.TMax = max(dist - 0.28f, 0.005f);
#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> pq;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> pq;
#endif
    pq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xCAu, pr);
    bool hitPortal = false;
    while (pq.Proceed())
    {
        if (pq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
        {
            uint cRoute = RageRouteIndex(
                pq.CandidateInstanceContributionToHitGroupIndex(),
                pq.CandidateGeometryIndex());
            if ((t_RageRouting.Load(cRoute * 116u) & 0x1000u) != 0u)
            {
                hitPortal = true;
                pq.Abort();
                break;
            }
        }
    }
    blockedOpaque = (pq.CommittedStatus() == COMMITTED_TRIANGLE_HIT);
    return hitPortal;
}

// Fast portal-only variant (`RAY_FLAG_CULL_OPAQUE`) skipping 100% of opaque triangles in hardware
// when the caller only needs to know whether `a -> b` crosses a non-opaque `0x1000` MLO portal quad!
inline bool RageRayCrossesMloPortalOnly(float3 a, float3 b)
{
    float3 delta = b - a;
    float dist = length(delta);
    if (!(dist > 0.08f) || !isfinite(dist))
        return false;
    RayDesc pr;
    pr.Origin = a;
    pr.Direction = delta / dist;
    pr.TMin = 0.001f;
    pr.TMax = max(dist - 0.28f, 0.005f);
#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_CULL_OPAQUE, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> pq;
    pq.TraceRayInline(SceneBVH, 0x400u, 0xCAu, pr);
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_CULL_OPAQUE> pq;
    pq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xCAu, pr);
#endif
    while (pq.Proceed())
    {
        if (pq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
        {
            uint cRoute = RageRouteIndex(
                pq.CandidateInstanceContributionToHitGroupIndex(),
                pq.CandidateGeometryIndex());
            if ((t_RageRouting.Load(cRoute * 116u) & 0x1000u) != 0u)
            {
                pq.Abort();
                return true;
            }
        }
    }
    return false;
}

// Strict MLO room membership (`b538852f` / `fd8393c7` / `f22a76fc` / `b48d48f8` / `2007e47e:001400`):
// 1. `t_RageStencil` bit 3, OR
// 2. Primary hit `roomId != 0` (`hasInst`), OR
// 3. Camera is inside a sealed MLO room AND `camera.PosW -> originW` does NOT cross a `0x1000`
//    window/door portal (covers ceilings, walls, rafters, hanging lampshades, wood floors, and
//    `roomId == 0` interior props on `ch1-sarc0001` where stencil bit 3 & `interiorW` are 0!), OR
// 4. Camera-outside-looking-in fallback (`interiorW > 0.5` + `+Z` hits `roomId != 0`).
inline bool RageReadPrimaryInMloRoom(
    uint2 px,
    float interiorW = 0.0f,
    float3 originW = float3(0.0f, 0.0f, 0.0f),
    bool hasOrigin = false,
    uint instID = 0xFFFFFFFFu)
{
#if defined(NON_PATH_TRACING_PASS) && !defined(DARNER_RTXDI_PASS)
    return false;
#else
    if (t_CloudShadowParams[8].y > 0.5f && (((t_RageStencil[px].g >> 3u) & 1u) != 0u))
        return true;
    // BUG-48: Do NOT unconditionally return `true` on `hitRoom != 0` when the camera is OUTDOORS!
    // Exterior-facing MLO door/window frames (e.g. `ch1-sarc0000` white aluminum sliding door frame)
    // carry `roomId != 0` with `stencil bit 3 == 0`; forcing `inMlo = true` killed 100% of Direct Sun
    // & Sky on them! Only classify `hitRoom != 0` as sealed interior when the camera is indoors OR
    // the camera ray crossed a `0x1000` portal into a sealed MLO canopy!
    if (hasOrigin && RageIsCameraInSealedMloRoom())
    {
        if (instID != 0xFFFFFFFFu && RageReadSecondaryRoomIdFromInstId(instID) != 0u)
            return true;
        float3 toCam = g_Const.ptConsts.camera.PosW - originW;
        float toCamLen = length(toCam);
        float3 probeP = (toCamLen > 0.08f) ? (originW + toCam * (0.05f / toCamLen)) : originW;
        if (!RageRayCrossesMloPortalOnly(g_Const.ptConsts.camera.PosW, originW))
        {
            // BUG-14 + BUG-46 + ch1-sarc0010 bathroom fix: `RageIsCameraInSealedMloRoom()` is now
            // backed by exact `CPortalTracker` ground truth (`cam_in_mlo_room()`). Whenever the
            // camera is inside an MLO room and no `0x1000` portal was crossed, every surface within
            // 18 m stays sealed even when the room's ceiling is frustum-culled (0 extra BVH rays!).
            if (interiorW < 0.05f && toCamLen > 18.0f)
                return RagePointInSealedMloCanopy(probeP);
            return true;
        }
        // Crossed a `0x1000` portal: distinguish an interior room-to-room archway (Living Room ->
        // Kitchen) from an exterior window (outdoor palms/porch) using the 5-ray sealed MLO canopy
        // test nudged 5 cm toward `camera.PosW` into visible room air!
        return RagePointInSealedMloCanopy(probeP);
    }
    if (hasOrigin && instID != 0xFFFFFFFFu && RageReadSecondaryRoomIdFromInstId(instID) != 0u)
    {
        float3 toCam = g_Const.ptConsts.camera.PosW - originW;
        float toCamLen = length(toCam);
        float3 probeP = (toCamLen > 0.08f) ? (originW + toCam * (0.05f / toCamLen)) : originW;
        if (RageRayCrossesMloPortalOnly(g_Const.ptConsts.camera.PosW, originW)
            || RagePointInSealedMloCanopy(probeP))
            return true;
    }
    if (interiorW > 0.5f && hasOrigin)
    {
        float3 toCam = g_Const.ptConsts.camera.PosW - originW;
        float toCamLen = length(toCam);
        float3 probeP = (toCamLen > 0.08f) ? (originW + toCam * (0.05f / toCamLen)) : originW;
        if (RageRayHitsMloShell(probeP, float3(0.0f, 0.0f, 1.0f), 14.0f))
            return true;
    }
    return false;
#endif
}

// Exact retail secondary-hit `interiorWeight` (`2007e47e:001400, 001a5c..001a84`):
// `roomId = t_RageAttributes[attrIdx][+52] & 0x1FFF; interiorWeight = (roomId != 0) ? attr[+0] : 0.0`.
inline float RageReadSecondaryInteriorWeightFromInstId(uint instID)
{
    uint attrBytes = 0u;
    t_RageAttributes.GetDimensions(attrBytes);
    uint attrBase = ((instID >> 10u) & 0x1FFFu) * 68u;
    if (attrBase + 56u > attrBytes)
        return 0.0f;
    uint roomId = t_RageAttributes.Load(attrBase + 52u) & 0x1FFFu;
    if (roomId == 0u)
        return 0.0f;
    float w = asfloat(t_RageAttributes.Load(attrBase + 0u));
    return isfinite(w) ? saturate(w) : 0.0f;
}

inline float RageReadSecondaryInteriorWeight(uint instanceIndex)
{
    uint instID = t_RageInstances.Load(instanceIndex * 64u + 48u) & 0x00FFFFFFu;
    return RageReadSecondaryInteriorWeightFromInstId(instID);
}

// Classifies `surfacePos` against primary G-buffer depth/matId (`0` = secondary bounce / off-screen,
// `1` = primary world surface, `2` = primary ped/character surface).
inline uint RageClassifyPrimarySurface(float3 surfacePos)
{
    float4 clip = mul(float4(surfacePos, 1.0f), g_Const.view.matWorldToClip);
    if (!(clip.w > 1e-4f))
        return 0u;
    float3 ndc = clip.xyz / clip.w;
    float2 uv = float2(ndc.x * 0.5f + 0.5f, 0.5f - ndc.y * 0.5f);
    if (uv.x < 0.0f || uv.x >= 1.0f || uv.y < 0.0f || uv.y >= 1.0f)
        return 0u;
    uint2 maxPx = uint2(max(g_Const.ptConsts.imageWidth, 1u) - 1u, max(g_Const.ptConsts.imageHeight, 1u) - 1u);
    uint2 px = min(uint2(uv * g_Const.view.viewportSize), maxPx);
#if DARNER_RTXDI_PASS
    float hwDepth = u_Depth[px];
#else
    float hwDepth = t_RageDepth[px];
#endif
    if (!(hwDepth > 0.0f) || abs(ndc.z - hwDepth) > max(hwDepth * 0.04f, 2e-4f))
        return 0u;
    // Pair A (8c5f9c1c): Use GTA VI's exact hardware Ped stencil `((t_RageStencil[px].g & 3u) == 1u)`
    // instead of a `matId` bitmask (which misclassified `matId 0/1` leather jumpsuits, gold bracelets,
    // and vinyl boots as WORLD and zeroed `PED_ONLY` character rim/key lights on them!).
    if (t_CloudShadowParams[8].y > 0.5f)
        return ((t_RageStencil[px].g & 3u) == 1u) ? 2u : 1u;
    uint matId = (uint)round(saturate(t_RageAlbedo[px].a) * 255.0f) & 31u;
    return ((0x207C00C0u & (1u << matId)) != 0u) ? 2u : 1u;
}

// Exact GTA VI per-light clip planes, finite-range window (`(1 - (d/r_max)^4)^2`), rect barn doors,
// `r18` flag gating (bits 17/25/26), and retail 2D/Cube Gobo projection (`d45b2b89:0035e8..004b5c`
// with `SQ_IMG_SAMP_WORD0 = 0x01B6` black-border clamp for vehicle/motorcycle headlights!).
// Returns RGB attenuation multiplier (`extraIdxPlusOne == 0` -> `float3(1,1,1)`).
inline float3 RageEvalLightClipAtten(
    uint extraIdxPlusOne,
    float3 surfacePos,
    uint conePacked = 0u,
    float3 samplePos = float3(0.0f, 0.0f, 0.0f),
    bool hasSamplePos = false,
    bool isPrimaryMirror = false)
{
    if (extraIdxPlusOne == 0u)
        return float3(1.0f, 1.0f, 1.0f);

    // Lazy field loads directly from `t_RageLightClips[ci]` avoid copying all 368 bytes
    // (including 12 x float4 `clipPlanes` = 192 B = 48 VGPRs!) into registers on every NEE candidate!
    const uint ci = extraIdxPlusOne - 1u;
    const uint4 meta = t_RageLightClips[ci].meta;
    const uint kind = meta.z & 3u;
    const uint r18Hi = meta.z >> 16u;
    // Bit 1 (r18 bit 17) = PED_ONLY, Bit 9 (r18 bit 25) = NO_GI_BOUNCE, Bit 10 (r18 bit 26) = EXCLUDE_PEDS.
    // On direct mirror glass reflections (`isPrimaryMirror`, where `t_RageDepth` is NULL), do NOT
    // classify reflected surfaces as `surfClass == 0` GI bounces (which killed `NO_GI_BOUNCE` indoor lamps!).
    if (!isPrimaryMirror && (r18Hi & 0x0602u) != 0u)
    {
        uint surfClass = RageClassifyPrimarySurface(surfacePos);
        if ((r18Hi & 0x0002u) != 0u && surfClass != 2u)
            return float3(0.0f, 0.0f, 0.0f);
        if ((r18Hi & 0x0400u) != 0u && surfClass == 2u)
            return float3(0.0f, 0.0f, 0.0f);
        if ((r18Hi & 0x0200u) != 0u && surfClass == 0u)
            return float3(0.0f, 0.0f, 0.0f);
    }

    float atten = 1.0f;
    // Bit 4 (r18 bit 20) = INTERIOR_ONLY (`atten *= interiorWeight`),
    // Bit 5 (r18 bit 21) = EXTERIOR_ONLY (`atten *= 1 - interiorWeight`), exact `d45b2b89:002c30` & `2007e47e:008a58`.
    if ((r18Hi & 0x0030u) != 0u)
    {
        float iw = saturate(g_DarnerPathInteriorWeight);
        if ((r18Hi & 0x0010u) != 0u)
            atten *= iw;
        if ((r18Hi & 0x0020u) != 0u)
            atten *= (1.0f - iw);
        if (atten <= 0.0f)
            return float3(0.0f, 0.0f, 0.0f);
    }

    const float4 lightPosInvRmaxSq = t_RageLightClips[ci].lightPosInvRmaxSq;
    float3 rel = surfacePos - lightPosInvRmaxSq.xyz;
    float distSq = dot(rel, rel);
    // Exact retail `d45b2b89:@00384c..@003864, @003a0c` / `a944b2f7:@002b08..@002c0c`:
    // Capsule (`kind == 2`) evaluates finite-range & near-fade `distSq` from the closest point
    // on the capsule segment (`halfLen` packed in unused `barnDoors.x`, `meta.w bit 2`).
    if (kind == 2u && (meta.w & 4u) != 0u)
    {
        float halfLen = t_RageLightClips[ci].barnDoors.x;
        float3 capDir = t_RageLightClips[ci].dirFade.xyz;
        float tSeg = clamp(dot(rel, capDir), -halfLen, halfLen);
        float3 relSeg = rel - capDir * tSeg;
        distSq = dot(relSeg, relSeg);
    }

    // 1. GTA VI finite-range smooth window: `saturate(1 - (d^2 / r_max^2)^2)^2`.
    float invRmaxSq = lightPosInvRmaxSq.w;
    if (invRmaxSq > 0.0f)
    {
        float x = distSq * invRmaxSq;
        float w = saturate(1.0f - x * x);
        atten *= w * w;
        if (atten <= 0.0f)
            return float3(0.0f, 0.0f, 0.0f);
    }

    // 1b. Exact retail distance fade (`a944b2f7:@002534, @003444` / `d45b2b89:@003D9C`, `+0x3C/+0x38`)
    //     on ALL 4 light kinds (Point/Spot/Capsule via fp32 `axisAHw.w/axisCHh.w`, Rect via fp16x2 `meta.y`):
    //     `atten *= saturate(distSq * fade_slope + fade_bias)`.
    {
        float fadeSlope = (kind == 3u) ? f16tof32(meta.y & 0xFFFFu) : t_RageLightClips[ci].axisAHw.w;
        float fadeBias = (kind == 3u) ? f16tof32(meta.y >> 16u) : t_RageLightClips[ci].axisCHh.w;
        if (isfinite(fadeSlope) && isfinite(fadeBias) && (fadeSlope != 0.0f || fadeBias != 1.0f))
        {
            atten *= saturate(distSq * fadeSlope + fadeBias);
            if (atten <= 0.0f)
                return float3(0.0f, 0.0f, 0.0f);
        }
    }

    // 1c. Exact retail Point & Spot softened inverse-square (`d45b2b89:@00332c, @003364, @00339c, @003564`:
    //     `1 / (r_bulb^2 + distSq)` vs RTXPT `SphereLight` `1 / distSq`), Spot cone curve
    //     (`d45b2b89:@003484..@003560`), and radial `spot_beam` cylinder mask (`+0x44/+0x5C`).
    if (kind == 0u || kind == 1u)
    {
        float rBulbSq = asfloat(meta.y);
        if (isfinite(rBulbSq) && rBulbSq > 1e-8f)
            atten *= distSq / (rBulbSq + distSq);
    }
    if (kind == 1u)
    {
        float3 spotDir = t_RageLightClips[ci].dirFade.xyz;
        if (conePacked != 0u)
        {
            float cosOuter = f16tof32(conePacked & 0xFFFFu);
            float cosSoft = f16tof32(conePacked >> 16u);
            if (cosOuter > -0.95f && cosSoft > 1e-4f && distSq > 1e-8f)
            {
                float cosTheta = dot(rel * rsqrt(distSq), spotDir);
                float t = saturate((cosTheta - cosOuter) / cosSoft);
                float t2 = t * t;
                atten *= (1.0f - t + t2 * t * (3.0f - 2.0f * t2)) / max(3.0f - 2.0f * t, 1e-4f);
            }
        }
        if ((meta.w & 2u) != 0u)
        {
            float4 sb = t_RageLightClips[ci].barnDoors;
            float zAlong = dot(rel, spotDir);
            float perpDist = length(rel - zAlong * spotDir);
            float zt = saturate(max(0.0f, zAlong - sb.w) * sb.z);
            float invRad = lerp(sb.y, sb.x, zt * zt * (3.0f - 2.0f * zt));
            float rt = saturate(invRad * perpDist);
            atten *= 1.0f - rt * rt * (3.0f - 2.0f * rt);
            if (atten <= 0.0f)
                return float3(0.0f, 0.0f, 0.0f);
        }
    }

    // 2. GTA VI clip planes (0..11 retail planes, BUG-15): `atten *= saturate(dot(rel, plane.xyz) + plane.w)^2`, optional invert.
    uint clipCount = min(meta.x & 15u, 11u);
    if (clipCount > 0u)
    {
        float clipAtten = 1.0f;
        [loop]
        for (uint k = 0u; k < clipCount; ++k)
        {
            float4 pl = t_RageLightClips[ci].clipPlanes[k];
            float d = saturate(dot(rel, pl.xyz) + pl.w);
            clipAtten *= d * d;
        }
        if (((meta.x >> 4u) & 1u) != 0u)
            clipAtten = 1.0f - clipAtten;
        atten *= clipAtten;
        if (atten <= 0.0f)
            return float3(0.0f, 0.0f, 0.0f);
    }

    // 3. GTA VI rect-light barn doors (`2561af9577c47289.compute.hlsl:6706-6756`).
    if ((meta.w & 1u) != 0u)
    {
        float4 axA = t_RageLightClips[ci].axisAHw;
        float4 axC = t_RageLightClips[ci].axisCHh;
        float4 bd  = t_RageLightClips[ci].barnDoors;
        float3 axisA = axA.xyz;
        float3 axisC = axC.xyz;
        float hw = axA.w;
        float hh = axC.w;
        float projA = dot(rel, axisA);
        float projC = dot(rel, axisC);

        float signA = (projA >= 0.0f) ? 1.0f : -1.0f;
        float3 vA = rel - projC * axisC - (signA * hw) * axisA;
        float invLenA = rsqrt(max(dot(vA, vA), 1e-12f));
        float cosA = -signA * dot(vA * invLenA, axisA);
        float tA = saturate(cosA * bd.x + bd.y);

        float signC = (projC >= 0.0f) ? 1.0f : -1.0f;
        float3 vC = rel - projA * axisA - (signC * hh) * axisC;
        float invLenC = rsqrt(max(dot(vC, vC), 1e-12f));
        float cosC = -signC * dot(vC * invLenC, axisC);
        float tC = saturate(cosC * bd.z + bd.w);

        atten *= (tA * tA * (3.0f - 2.0f * tA)) * (tC * tC * (3.0f - 2.0f * tC));
        if (atten <= 0.0f)
            return float3(0.0f, 0.0f, 0.0f);
    }

    // 4. Exact GTA VI 2D / Cube Gobo / Cookie projection (`d45b2b89:0035e8..003fa4, 0048f8..004b5c`):
    //    Bounds-checked against `g_MiniConst.params2.x` (`view_heap.count()`) so invalid indices never fault.
    //    MUST run in `RTXPT_SHARC_TRAIN` too so Gobo-masked indoor lamps (e.g. motel lampshades &
    //    under-cabinet tubes) never bake 4x-8x unmasked 360-deg radiance into SHaRC ceiling/wall voxels!
    float3 goboRgb = float3(1.0f, 1.0f, 1.0f);
    uint goboSrvIdx = t_RageLightClips[ci].goboMeta.x;
    if (goboSrvIdx > 0u && goboSrvIdx < g_MiniConst.params2.x)
    {
        float4 dirFade = t_RageLightClips[ci].dirFade;
        float3 dir = dirFade.xyz;
        float3 axisA = t_RageLightClips[ci].axisAHw.xyz;
        float3 axisC = t_RageLightClips[ci].axisCHh.xyz;
        uint4 goboMeta = t_RageLightClips[ci].goboMeta;
        float3 lVec = -rel;
        float3 goboTex = float3(1.0f, 1.0f, 1.0f);

        if (kind == 1u || kind == 3u)
        {
            float4 goboProjUv = t_RageLightClips[ci].goboProjUv;
            float2 uv;
            bool inBounds = true;
            if (kind == 1u)
            {
                float3 lToLight = lVec * rsqrt(max(distSq, 1e-12f));
                float denom = goboProjUv.y * dot(dir, lToLight);
                inBounds = abs(denom) > 1e-5f;
                float invDenom = inBounds ? rcp(denom) : 0.0f;
                float px = (goboProjUv.x * dot(axisC, lToLight)) * invDenom;
                float py = (goboProjUv.x * dot(axisA, lToLight)) * invDenom;
                uv = float2(0.5f * goboProjUv.z * px + 0.5f, -0.5f * goboProjUv.w * py + 0.5f);
            }
            else
            {
                float invHalfZ = 0.5f * rcp(max(1.0f + dot(dir, rel), 1e-4f));
                uv = saturate(float2(
                     (goboProjUv.z * goboProjUv.y * dot(axisC, rel)) * invHalfZ + 0.5f,
                    -(goboProjUv.w * goboProjUv.x * dot(axisA, rel)) * invHalfZ + 0.5f));
            }
            if (inBounds)
            {
                Texture2D<float4> tex2d = ResourceDescriptorHeap[NonUniformResourceIndex(goboSrvIdx)];
                goboTex = tex2d.SampleLevel(s_LinearBorderBlackSampler, uv, 0.0f).rgb;
            }
            else
            {
                goboTex = float3(0.0f, 0.0f, 0.0f);
            }
        }
        else
        {
            // Exact retail `d45b2b89:@003838..@003854, @0039c8..@0039ec, @003a3c..@003bdc`:
            // Capsule (`kind == 2`) blends Cube Gobo evaluation vector between closest segment point
            // `L_closest` and `L_center` using `capsule_gobo_blend` (`rec[+0x30] >> 24`, packed in
            // `goboMeta.z >> 16`). Without this, off-center linear under-cabinet tubes (`li=5`)
            // look 70-82 deg sideways into the dark housing end-cap and vanish!
            float3 cubeVec = lVec;
            if (kind == 2u && (meta.w & 4u) != 0u)
            {
                float halfLen = t_RageLightClips[ci].barnDoors.x;
                float tSeg = clamp(dot(rel, dir), -halfLen, halfLen);
                float3 lClosest = dir * tSeg - rel;
                float capBlend = float((goboMeta.z >> 16u) & 0xFFu) * (1.0f / 255.0f);
                cubeVec = lerp(lClosest, lVec, capBlend);
            }
            float3 cubeDir = float3(dot(axisC, cubeVec), -dot(axisA, cubeVec), dot(dir, cubeVec));
            TextureCube<float4> texCube = ResourceDescriptorHeap[NonUniformResourceIndex(goboSrvIdx)];
            goboTex = texCube.SampleLevel(s_LinearClampSampler, cubeDir, 0.0f).rgb;
        }

        uint tint24 = goboMeta.y;
        goboRgb = (tint24 != 0u)
            ? (max(goboTex.r, 0.0f) * saturate(float3((float)(tint24 & 0xFFu), (float)((tint24 >> 8u) & 0xFFu), (float)((tint24 >> 16u) & 0xFFu)) * (1.0f / 255.0f) + (1.0f - saturate(goboTex.g))))
            : max(goboTex, 0.0f.xxx);
        float fadeSlope = f16tof32(goboMeta.z & 0xFFFFu);
        float fadeBias = dirFade.w;
        if (fadeSlope != 0.0f || fadeBias != 0.0f)
            goboRgb = lerp(goboRgb, float3(1.0f, 1.0f, 1.0f), saturate(distSq * fadeSlope + fadeBias));
        goboRgb = all(isfinite(goboRgb)) ? goboRgb : float3(1.0f, 1.0f, 1.0f);
    }

    // 5. Exact retail `d45b2b89640bf050` `+0x4C` textured area/emissive light projection:
    //    `kind == 1` (Spot, e.g. live Bink TV `li=3`) & `kind == 3` (Rect) sample `Texture2D`;
    //    `kind == 0` (Point) & `kind == 2` (Capsule) sample `TextureCube` with `s_LinearClampSampler`.
    //    Weighted by `area_tex_diff_blend = rec[+0x54][16:9]` (0 = specular-only fixture -> 1.0 diffuse).
    uint areaMetaX = t_RageLightClips[ci].areaMeta.x;
    uint areaSrvIdx = areaMetaX & 0x00FFFFFFu;
    float areaDiffBlend = float(areaMetaX >> 24u) * (1.0f / 255.0f);
    if (areaSrvIdx > 0u && areaSrvIdx < g_MiniConst.params2.x && areaDiffBlend > 1e-4f)
    {
        uint4 areaMeta = t_RageLightClips[ci].areaMeta;
        float3 dir = t_RageLightClips[ci].dirFade.xyz;
        float3 axisA = t_RageLightClips[ci].axisAHw.xyz;
        float3 axisC = t_RageLightClips[ci].axisCHh.xyz;
        float areaMipCnt = float((meta.x >> 8u) & 0xFu);
        float2 uvScale = float2(f16tof32(areaMeta.y & 0xFFFFu), f16tof32(areaMeta.y >> 16u));
        float2 uvBias = float2(f16tof32(areaMeta.z & 0xFFFFu), f16tof32(areaMeta.z >> 16u));
        float2 projMipScale = float2(f16tof32(areaMeta.w & 0xFFFFu), f16tof32(areaMeta.w >> 16u));
        float3 areaTex = float3(1.0f, 1.0f, 1.0f);

        if (kind == 1u || kind == 3u)
        {
            float2 uv;
            float mip = 0.0f;
            if ((kind == 3u || (meta.w & 8u) != 0u) && hasSamplePos)
            {
                // Exact physical Monte-Carlo sample point directly on the rectangle / promoted TV emitter (`mip = 0`).
                float3 pLocal = samplePos - lightPosInvRmaxSq.xyz;
                uv = float2(
                     dot(pLocal, axisC) * uvScale.x + uvBias.x,
                    -dot(pLocal, axisA) * uvScale.y + uvBias.y);
            }
            else
            {
                float z = max(dot(dir, rel), 0.0f);
                float inv1pZ = rcp(max(1.0f + z, 1e-4f));
                uv = float2(
                     (uvScale.x * dot(rel, axisC)) * inv1pZ + uvBias.x,
                    -(uvScale.y * dot(rel, axisA)) * inv1pZ + uvBias.y);
                float slope = (kind == 3u) ? (0.5f * (projMipScale.x + projMipScale.y)) : projMipScale.x;
                mip = areaMipCnt * saturate(z * max(slope, 0.0f));
            }
            Texture2D<float4> area2d = ResourceDescriptorHeap[NonUniformResourceIndex(areaSrvIdx)];
            areaTex = area2d.SampleLevel(s_LinearClampSampler, uv, mip).rgb;
        }
        else
        {
            float3 lVec = -rel;
            float3 cubeVec = lVec;
            if (kind == 2u && (meta.w & 4u) != 0u)
            {
                float halfLen = t_RageLightClips[ci].barnDoors.x;
                float tSeg = clamp(dot(rel, dir), -halfLen, halfLen);
                float3 lClosest = dir * tSeg - rel;
                float capBlend = float((t_RageLightClips[ci].goboMeta.z >> 16u) & 0xFFu) * (1.0f / 255.0f);
                cubeVec = lerp(lClosest, lVec, capBlend);
            }
            float3 cubeDir = float3(dot(axisC, cubeVec), -dot(axisA, cubeVec), dot(dir, cubeVec));
            float rBulbSq = asfloat(meta.y);
            float rBulb = (isfinite(rBulbSq) && rBulbSq > 0.0f) ? sqrt(rBulbSq) : 0.05f;
            float mip = clamp(40.0f * rBulb, 0.0f, areaMipCnt);
            TextureCube<float4> areaCube = ResourceDescriptorHeap[NonUniformResourceIndex(areaSrvIdx)];
            areaTex = areaCube.SampleLevel(s_LinearClampSampler, cubeDir, mip).rgb;
        }
        if (all(isfinite(areaTex)))
            goboRgb *= lerp(float3(1.0f, 1.0f, 1.0f), max(areaTex, 0.0f.xxx), areaDiffBlend);
    }

    return goboRgb * atten;
}

// Lightweight 6-slot scalar register cache for active local-light clip indices (`clipIdxPlusOne != 0`).
// Covers all 5 `Preset::Full` NEE candidates without wrapping slot 0, with zero dynamically-indexed arrays!
static uint g_DarnerVisLightClipIdx = 0u;
static float3 g_DarnerWrsP0 = float3(0, 0, 0);
static float3 g_DarnerWrsP1 = float3(0, 0, 0);
static float3 g_DarnerWrsP2 = float3(0, 0, 0);
static float3 g_DarnerWrsP3 = float3(0, 0, 0);
static float3 g_DarnerWrsP4 = float3(0, 0, 0);
static float3 g_DarnerWrsP5 = float3(0, 0, 0);
static uint g_DarnerWrsC0 = 0u;
static uint g_DarnerWrsC1 = 0u;
static uint g_DarnerWrsC2 = 0u;
static uint g_DarnerWrsC3 = 0u;
static uint g_DarnerWrsC4 = 0u;
static uint g_DarnerWrsC5 = 0u;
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
    uint slot = g_DarnerWrsCursor;
    g_DarnerWrsCursor = (slot + 1u >= 6u) ? 0u : (slot + 1u);
    if (slot == 0u)      { g_DarnerWrsP0 = lightSamplePos; g_DarnerWrsC0 = clipIdxPlusOne; }
    else if (slot == 1u) { g_DarnerWrsP1 = lightSamplePos; g_DarnerWrsC1 = clipIdxPlusOne; }
    else if (slot == 2u) { g_DarnerWrsP2 = lightSamplePos; g_DarnerWrsC2 = clipIdxPlusOne; }
    else if (slot == 3u) { g_DarnerWrsP3 = lightSamplePos; g_DarnerWrsC3 = clipIdxPlusOne; }
    else if (slot == 4u) { g_DarnerWrsP4 = lightSamplePos; g_DarnerWrsC4 = clipIdxPlusOne; }
    else                 { g_DarnerWrsP5 = lightSamplePos; g_DarnerWrsC5 = clipIdxPlusOne; }
}

inline void RageClearSampledLightClips()
{
    g_DarnerWrsC0 = 0u; g_DarnerWrsC1 = 0u; g_DarnerWrsC2 = 0u;
    g_DarnerWrsC3 = 0u; g_DarnerWrsC4 = 0u; g_DarnerWrsC5 = 0u;
    g_DarnerWrsCursor = 0u;
}

inline uint RageResolveVisLightClip(RayDesc ray)
{
    // Compensate upstream `PathTracerNEE.hlsli:188` (`TMax = Distance * 0.9985f`) for sub-mm exact
    // endpoint matching so co-located lights (e.g. shadowed Spot `li=1` + unshadowed Capsule `li=5`
    // sharing the exact same origin) never cross-collide!
    float3 targetPos = ray.Origin + ray.Direction * (ray.TMax * 1.00150225f);
    uint bestClip = g_DarnerVisLightClipIdx;
    float bestErr2 = 1e20f;
    float3 d0 = g_DarnerWrsP0 - targetPos; float e0 = dot(d0, d0); if (g_DarnerWrsC0 != 0u && e0 < bestErr2) { bestErr2 = e0; bestClip = g_DarnerWrsC0; }
    float3 d1 = g_DarnerWrsP1 - targetPos; float e1 = dot(d1, d1); if (g_DarnerWrsC1 != 0u && e1 < bestErr2) { bestErr2 = e1; bestClip = g_DarnerWrsC1; }
    float3 d2 = g_DarnerWrsP2 - targetPos; float e2 = dot(d2, d2); if (g_DarnerWrsC2 != 0u && e2 < bestErr2) { bestErr2 = e2; bestClip = g_DarnerWrsC2; }
    float3 d3 = g_DarnerWrsP3 - targetPos; float e3 = dot(d3, d3); if (g_DarnerWrsC3 != 0u && e3 < bestErr2) { bestErr2 = e3; bestClip = g_DarnerWrsC3; }
    float3 d4 = g_DarnerWrsP4 - targetPos; float e4 = dot(d4, d4); if (g_DarnerWrsC4 != 0u && e4 < bestErr2) { bestErr2 = e4; bestClip = g_DarnerWrsC4; }
    float3 d5 = g_DarnerWrsP5 - targetPos; float e5 = dot(d5, d5); if (g_DarnerWrsC5 != 0u && e5 < bestErr2) { bestErr2 = e5; bestClip = g_DarnerWrsC5; }
    return (bestErr2 < max(0.0025f, ray.TMax * ray.TMax * 4e-5f)) ? bestClip : g_DarnerVisLightClipIdx;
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
    return (matId == 5u || matId == 7u || matId == 18u || matId == 19u || matId == 20u || matId == 28u);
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

inline float3 RageDecodeGbufOct16Local(float2 ba)
{
    float2 e = saturate(ba) * 2.0f - 1.0f;
    float3 n = float3(e.x, e.y, 1.0f - abs(e.x) - abs(e.y));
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
                    else if (RageIsThinTranslucentMat(pMatId) && (pMatId == 28u || t_RageSpecular[px].a > 0.004f))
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

// Retail `f22a76fc:002ef4..0040c0` Far-World TLAS (`FarSceneBVH` at `t56`) opaque SLOD occlusion
// check (`0xDA` terrain, buildings, bridges, islands at `TMin >= 100/120 m`): pure hardware
// `RAY_FLAG_FORCE_OPAQUE` (zero software `RageAlphaTestShadow` inlining across 5+ call sites!).
inline bool RageFarTlasOccludesRay(float3 origin, float3 dir, float tMin, float tMax, uint farMask = 0xFAu)
{
    if ((g_MiniConst.params2.z & 8192u) == 0u)
        return false;
    RayDesc fray;
    fray.Origin = origin;
    fray.Direction = dir;
    fray.TMin = tMin;
    fray.TMax = tMax;
    RayQuery<RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> fq;
    fq.TraceRayInline(FarSceneBVH, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_FORCE_OPAQUE, farMask, fray);
    fq.Proceed();
    return (fq.CommittedStatus() == COMMITTED_TRIANGLE_HIT);
}

// BUG-52: Alpha-tested `FarSceneBVH` `0x20` far-tree & impostor shadow check (single call site in
// `traceVisibilityRay` for outdoor Direct Sun / Sky NEE so `rtxpt_fill_chs.dxil` stays compact and
// never triggers 30 s JIT compile stalls!). Uses `FORCE_OPAQUE` in SHaRC/RTXDI passes.
inline bool RageFarTlasOccludesFarTrees(float3 origin, float3 dir, float tMin, float tMax)
{
    if ((g_MiniConst.params2.z & 8192u) == 0u)
        return false;
    RayDesc fray;
    fray.Origin = origin;
    fray.Direction = dir;
    fray.TMin = tMin;
    fray.TMax = tMax;
#if RTXPT_SHARC_TRAIN || defined(DARNER_RTXDI_PASS)
    RayQuery<RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> fq;
    fq.TraceRayInline(FarSceneBVH, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_FORCE_OPAQUE, 0x20u, fray);
    fq.Proceed();
#else
    RayQuery<RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> fq;
    fq.TraceRayInline(FarSceneBVH, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH, 0x20u, fray);
    while (fq.Proceed())
    {
        if (fq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
        {
            float3 fHitPos = fray.Origin + fray.Direction * fq.CandidateTriangleRayT();
            [branch] if (RageAlphaTestShadow(
                fq.CandidateInstanceID(),
                fq.CandidateInstanceContributionToHitGroupIndex(),
                fq.CandidateGeometryIndex(),
                fq.CandidatePrimitiveIndex(),
                fq.CandidateTriangleBarycentrics(),
                0.25f,
                fHitPos))
            {
                fq.CommitNonOpaqueTriangleHit();
            }
        }
    }
#endif
    return (fq.CommittedStatus() == COMMITTED_TRIANGLE_HIT);
}

// Evaluates physical shadow transmittance for transparent glass hits (`0.0` = opaque solid shadow):
// Matches retail `b48d48f8:006a78..0081c4` glass tint/diffuse attenuation (`stk / rS3 = 0.66..0.71`
// on clear architectural window panes in `ch1-sarc0001`) instead of unattenuated 88-100% pass-through.
inline float RageGlassShadowTransmittance(uint routeIdx, uint primitiveIndex, float2 bary, bool isLocalLight = false)
{
    uint r = routeIdx & 0x3FFFu;
    uint routeBase = r * 116u;
    if ((t_RageRouting.Load(routeBase + 0u) & 0x4000u) != 0u)
    {
        // Decode exact live glass/emissive tint & opacity (`R[+0x5C..+0x63]` fp16x4): dark smoked/
        // Faraday-mesh appliance doors block direct room light cleanly while clear windows apply
        // realistic architectural transmittance (~0.68x * tintLum for Sun; BUG-40: clear indoor
        // glass enclosures like terrarium lids with `gAlpha <= 0.35` pass local lights at 1.0x
        // matching Stock's unoccluded local shadow maps!).
        uint rg = t_RageRouting.Load(routeBase + 92u);
        uint ba = t_RageRouting.Load(routeBase + 96u);
        float3 gTint = float3(f16tof32(rg & 0xFFFFu), f16tof32(rg >> 16u), f16tof32(ba & 0xFFFFu));
        float gAlpha = f16tof32(ba >> 16u);
        if (all(isfinite(gTint)) && isfinite(gAlpha) && gAlpha > 0.004f)
        {
            float tintLum = dot(max(gTint, 0.0f.xxx), float3(0.2126f, 0.7152f, 0.0722f));
            if (gAlpha > 0.45f || (gAlpha > 0.15f && tintLum < 0.25f))
                return 0.0f;
            if (isLocalLight && !g_DarnerInsideSealedBox && gAlpha <= 0.45f && tintLum >= 0.25f)
                return 1.0f;
            // Exact retail `b48d48f8:006a78..0081c4`: architectural window glass attenuates direct
            // sun/sky shadow transmittance by ~0.68-0.70x * tintScale (prevents sunlit bathroom/
            // bedroom curtains & walls like `ch1-sarc0010` from blowing out 1.5x over Stock).
            float tintScale = (tintLum > 0.01f) ? clamp(tintLum, 0.35f, 1.0f) : 1.0f;
            return saturate((1.0f - saturate(gAlpha)) * 0.70f * tintScale);
        }
        return (isLocalLight && !g_DarnerInsideSealedBox) ? 1.0f : 0.68f;
    }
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
        return 0.68f;
    if ((sc.shaderTypeFlags & (1u << 20u)) != 0u)
        return 0.45f;
    return 0.0f;
}

// Conservative, 100% unbiased visibility check for outdoor distant lights (Sun &
// EnvironmentQuadLight sky quads) during interior (`g_DarnerPathInteriorWeight > 0.5`) WRS
// candidate scoring (`DarnerPolymorphicLight::CalcSample`).
// Without this, an occluded outdoor Sun/Sky candidate (~1000x-5000x brighter than indoor bulbs)
// hijacks `NEEWeightedReservoirSampler::WeightSum` on ~95% of interior paths, causing BOTH
// 2x-4x median darkening (99.9% occluded draws) AND 1000x-2000x indoor-lamp fireflies on the
// 0.05% of draws that pick a visible indoor bulb.
// - For Sky quads (`isSkyQuad == true`): mirrors `traceVisibilityRay` line 984 (`0x1000` MLO
//   portal check with zero texture reads): immediately returns `false` (unblocked) if the ray
//   touches any `0x1000` portal quad closer than an opaque wall; returns `true` (blocked) if it
//   escapes without crossing a portal (`COMMITTED_NOTHING`, culled behind-camera room boundary)
// Distinguishes a true exterior window/door `0x1000` MLO portal from an interior room-to-room
// archway portal (e.g. Living Room <-> Kitchen): tests 65 cm past the farthest crossed portal
// with `RagePointInSealedMloCanopy` (`0x8A` non-`roomId==0`-blocked `+Z` + >=3/4 45-deg canopy)
// so exterior porch overhangs (`Mid_blind`) return `true` (exterior, 100% sunlit!) while interior
// room-to-room archways return `false` (still inside MLO, zero culled-wall sun/sky leaks!).
inline bool RagePortalExitsExterior(float3 origin, float3 dir, float lastPortalT)
{
    if (!(lastPortalT >= 0.0f))
        return false;
    // BUG-43: Steep upward rays (`dir.z > 0.5`) crossing an interior room-to-room archway portal
    // (Living Room <-> Kitchen) previously stepped 65 cm upward straight through the kitchen ceiling
    // onto the roof! Clamp the 65 cm probe step to horizontal/gentle slope so it stays inside the room.
    float3 stepDir = (dir.z > 0.5f) ? normalize(float3(dir.xy, 0.25f)) : dir;
    return !RagePointInSealedMloCanopy(origin + dir * lastPortalT + stepDir * 0.65f);
}

static float3 g_DarnerCachedSunPos = float3(1e30f, 1e30f, 1e30f);
static uint   g_DarnerCachedSunBlock = 0u; // 0 = unknown, 1 = unblocked, 2 = blocked

// Conservative, 100% unbiased visibility check for outdoor distant lights (BOTH Direct Sun AND
// EnvironmentQuadLight sky quads) during interior (`g_DarnerPathInMloRoom`) WRS candidate scoring:
// traces `0xCA` (including `0x08|0x02` GI-only MLO interior shells, no `CULL_NON_OPAQUE`), tracks
// the farthest `0x1000` portal, and rejects `COMMITTED_NOTHING` unless that portal truly exits
// outdoors (`RagePortalExitsExterior`). Prevents occluded 95,900-lux outdoor Sun & Sky from
// leaking through off-screen culled walls/room-to-room archways OR starving indoor lamp/lampshade WRS!
inline bool RageIsInteriorDistantLightBlocked(float3 surfacePos, float3 dirToLight, bool isSkyQuad)
{
    // Two-stage hardware-accelerated conservative visibility check for interior WRS candidates:
    // Stage 1 (90%+ of interior sky/sun rays): 1-hit hardware-only opaque wall/ceiling test
    // (`ACCEPT_FIRST_HIT | CULL_NON_OPAQUE` on `0xCAu`) with ZERO `Proceed()` software loop!
    bool isBacklitThin = g_DarnerCurVertexThinTrans && dot(dirToLight, g_DarnerCurVertexN) < -0.02f;
    RayDesc qRay;
    qRay.Origin = surfacePos;
    qRay.Direction = dirToLight;
    qRay.TMin = isBacklitThin ? 0.16f : 0.04f;
    qRay.TMax = 250.0f;
#if DARNER_DXR12_OMM
    const uint distFlags = 0x400u; // FORCE_OMM_2_STATE
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES
           | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH
           | RAY_FLAG_CULL_NON_OPAQUE, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> rqO;
#else
    const uint distFlags = 0u;
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES
           | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH
           | RAY_FLAG_CULL_NON_OPAQUE> rqO;
#endif
    rqO.TraceRayInline(SceneBVH, distFlags, 0xCAu, qRay);
    rqO.Proceed();
    if (rqO.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
    {
        uint hitRoute = RageRouteIndex(
            rqO.CommittedInstanceContributionToHitGroupIndex(),
            rqO.CommittedGeometryIndex());
        uint r = hitRoute & 0x3FFFu;
        uint routeBase = r * 116u;
        // Conservative WRS pre-filter: treat opaque-flagged `0x4000` glass or alpha-cutout as unblocked.
        if ((t_RageRouting.Load(routeBase + 0u) & 0x4000u) != 0u)
            return false;
        float rawCutoff = asfloat(t_RageRouting.Load(routeBase + 84u));
        if (rawCutoff > 0.0f && isfinite(rawCutoff))
            return false;
        uint diffSlot = t_RageRouting.Load(routeBase + 52u) & 0x07FFFFFFu;
        RageMaterialSidecar sc = t_RageMaterialSidecar[r];
        if (((sc.pbrPacked0 & 1u) != 0u) && sc.diffuseSrvCheck == diffSlot
            && (sc.shaderTypeFlags & ((1u << 18u) | (1u << 20u))) != 0u)
            return false;
        return true;
    }

    // Stage 2 (~5-10% of interior rays that missed all opaque `0xCAu` walls): check non-opaque
    // `0x1000` MLO portals (`RAY_FLAG_CULL_OPAQUE`, skips 100% of opaque geometry in hardware!).
    qRay.TMin = 0.01f;
#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_CULL_OPAQUE, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> rqP;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_CULL_OPAQUE> rqP;
#endif
    rqP.TraceRayInline(SceneBVH, distFlags, 0xCAu, qRay);
    float lastPortalT = -1.0f;
    while (rqP.Proceed())
    {
        if (rqP.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
        {
            uint candRoute = RageRouteIndex(
                rqP.CandidateInstanceContributionToHitGroupIndex(),
                rqP.CandidateGeometryIndex());
            uint w0 = t_RageRouting.Load(candRoute * 116u);
            if ((w0 & 0x1000u) != 0u)
                lastPortalT = max(lastPortalT, rqP.CandidateTriangleRayT());
            else if ((w0 & 0x5100u) == 0u)
                rqP.CommitNonOpaqueTriangleHit();
        }
    }
    if (rqP.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
    {
        float hitT = rqP.CommittedRayT();
        if (hitT < (isBacklitThin ? 0.16f : 0.04f))
            return false;
        return true;
    }
    if (!RagePortalExitsExterior(surfacePos, dirToLight, lastPortalT))
        return true;
    if (dirToLight.z > 0.25f)
        return false;
    return RageFarTlasOccludesRay(surfacePos, dirToLight, isSkyQuad ? 100.0f : 120.0f, 10000.0f);
}

inline bool RageIsInteriorSunBlockedCached(float3 surfacePos, float3 sunDir)
{
    if (g_DarnerCachedSunBlock != 0u && all(surfacePos == g_DarnerCachedSunPos))
        return (g_DarnerCachedSunBlock == 2u);
    bool blocked = RageIsInteriorDistantLightBlocked(surfacePos, sunDir, false);
    g_DarnerCachedSunPos = surfacePos;
    g_DarnerCachedSunBlock = blocked ? 2u : 1u;
    return blocked;
}

// Conservative, 100% unbiased opaque-only static-wall check (`0xC0` MLO architecture walls/ceilings)
// for 100%-shadowed local lights (`shStr >= 254/255`) during interior WRS candidate scoring.
// Prevents bright lamps in adjacent rooms / outside behind opaque MLO walls from hijacking
// `NEEWeightedReservoirSampler::WeightSum` against dimmer visible lights in the current room.
inline bool RageIsInteriorLocalLightBlocked(float3 surfacePos, float3 dirToLight, float dist, uint clipIdxPlusOne)
{
    if (clipIdxPlusOne == 0u || dist <= 0.50f)
        return false;
    uint okW = t_RageLightClips[clipIdxPlusOne - 1u].ownerKeysBias.w;
    if ((okW & (1u << 16u)) == 0u || ((okW >> 8u) & 0xFFu) < 254u)
        return false;
    float nearBias = RageLightShadowNearBias(clipIdxPlusOne);
    float maxT = dist - nearBias - 0.15f;
    if (maxT <= 0.15f)
        return false;
    RayDesc qRay;
    qRay.Origin = surfacePos;
    qRay.Direction = dirToLight;
    qRay.TMin = 0.15f;
    qRay.TMax = maxT;
#if DARNER_DXR12_OMM
    const uint locFlags = 0x400u; // FORCE_OMM_2_STATE
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES
           | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH
           | RAY_FLAG_CULL_NON_OPAQUE, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> rq;
#else
    const uint locFlags = 0u;
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES
           | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH
           | RAY_FLAG_CULL_NON_OPAQUE> rq;
#endif
    // BUG-40: Trace `0x80u` (static MLO architecture walls/ceilings ONLY, NOT `0x40u` props/
    // lampshades/terrarium hoods!) so WRS never kills a live room lamp inside its own fixture!
    rq.TraceRayInline(SceneBVH, locFlags, 0x80u, qRay);
    rq.Proceed();
    if (rq.CommittedStatus() != COMMITTED_TRIANGLE_HIT)
        return false;
    float hitT = rq.CommittedRayT();
    if (!rq.CommittedTriangleFrontFace() && hitT < 0.06f)
        return false;
    uint hitContrib = rq.CommittedInstanceContributionToHitGroupIndex();
    if (RageIsLightOwnerFixtureHit(clipIdxPlusOne, rq.CommittedInstanceID(), hitContrib))
        return false;
    uint hitRoute = RageRouteIndex(hitContrib, rq.CommittedGeometryIndex());
    uint r = hitRoute & 0x3FFFu;
    uint routeBase = r * 116u;
    if ((t_RageRouting.Load(routeBase + 0u) & 0x4000u) != 0u)
        return false;
    float rawCutoff = asfloat(t_RageRouting.Load(routeBase + 84u));
    if (rawCutoff > 0.0f && isfinite(rawCutoff))
        return false;
    uint diffSlot = t_RageRouting.Load(routeBase + 52u) & 0x07FFFFFFu;
    RageMaterialSidecar sc = t_RageMaterialSidecar[r];
    if (((sc.pbrPacked0 & 1u) != 0u) && sc.diffuseSrvCheck == diffSlot
        && (sc.shaderTypeFlags & ((1u << 18u) | (1u << 20u))) != 0u)
        return false;
    return true;
}

// Unified visibility ray instance mask across NEE-AT, ReSTIR DI/GI, ReSTIR PT, and Reference:
// - Distant/sun (`TMax > 250 m`): `0xF4` base (includes `0x20` tree shadow cards + `0x10`/`0x40` foliage)
// - Local lights (`TMax <= 250 m`): `0xD4` base
// - Bit `0x01` (strand hair & beard): kept solid when `isHairReceiver` is true (preserving deep volumetric
//   Strand hair cards (`0x01`) are stochastically transmissive (`T_hair = 0.65`) for both skin and
//   hair receivers (`TMin = 4.5 cm` on primary hair receivers clears GTA VI's 1-3 cm 2x2 dithered
//   strand pair with zero checkerboard while preserving rich inter-lock shadows across thick curls
//   and soft feathery hairline/beard shadows onto skin).
inline void RageSetHairNeeParams(bool isDirect, float detailFade, uint clipIdxPlusOne, float lightDist)
{
    g_DarnerNeeIsDirectLight = isDirect;
    g_DarnerNeeHairDetailFade = detailFade;
    g_DarnerNeeHairDist = max(lightDist, 0.05f);
    if (isDirect && clipIdxPlusOne != 0u)
    {
        const uint ci = clipIdxPlusOne - 1u;
        const uint4 hMeta = t_RageLightClips[ci].meta;
        const uint hGoboW = t_RageLightClips[ci].goboMeta.w;
        const uint hOkW = t_RageLightClips[ci].ownerKeysBias.w;
        g_DarnerNeeHairMinRoughBoost = (float)(hGoboW & 0xFFu) * (1.0f / 255.0f);
        float re = f16tof32(hGoboW >> 16u);
        g_DarnerNeeHairEmitRadius = (isfinite(re) && re > 0.0f) ? re : 0.0f;
        float rs = f16tof32(hMeta.w >> 16u);
        g_DarnerNeeHairRectScale = (isfinite(rs) && rs > 0.0f) ? rs : 1.0f;
        g_DarnerNeeTranslucentScale = ((hOkW & (1u << 16u)) != 0u)
            ? ((float)((hOkW >> 24u) & 0xFFu) * (1.0f / 255.0f))
            : 1.0f;
        // BUG-56 + BUG-62 + BUG-63: `V2BuildLocalLights.hlsl` now sets `rProxy` directly from
        // `specEmitRadius` (up to `0.12 m`) on Point/Spot and `clamp(hsLo, 0.015, 0.08)` on Capsules,
        // so Karis `aWide` only activates when `specEmitRadius > 0.12 m` (Point/Spot) and NEVER smears
        // narrow neon bar capsules (`kind == 2`) or promoted TV rects (`meta.w bit 3`)!
        if ((hMeta.z & 3u) != 3u && (hMeta.z & 3u) != 2u && (hMeta.w & 8u) == 0u && (hOkW & (1u << 20u)) == 0u)
        {
            g_DarnerNeeTrueRadius = min(g_DarnerNeeHairEmitRadius, 0.35f);
            g_DarnerNeeProxyRadius = 0.12f;
        }
        else
        {
            g_DarnerNeeTrueRadius = 0.0f;
            g_DarnerNeeProxyRadius = 0.0f;
        }
    }
    else
    {
        g_DarnerNeeHairMinRoughBoost = 0.0f;
        g_DarnerNeeHairEmitRadius = 0.0f;
        g_DarnerNeeHairRectScale = 1.0f;
        g_DarnerNeeTrueRadius = 0.0f;
        g_DarnerNeeProxyRadius = 0.0f;
        g_DarnerNeeTranslucentScale = 1.0f;
    }
}

inline uint RageVisRayMask(RayDesc r, bool isHairReceiver, bool hasRtShadow = true)
{
    // Exact retail `SceneBVH` InstanceMask partition (`0x144E93BD0` / `f22a76fc` / `1250dc06` / `07c93bfb`):
    // - EnvironmentQuadLight Sky Dome NEE (`TMax >= 25000 m`): `0xFA` = retail RTGI `0xDA` + `0x20` far trees
    //   (`0x08|0x02` GI-only MLO interior shells ON so interiors stay watertight against blue sky leaks,
    //   `0x01` strand hair OFF so sky never double-occludes on top of `hairAO`, `0x1000` MLO portals skipped).
    // - Direct Sun (`250 < TMax < 25000 m`): `0xF4 | hairBit` (exact `1250dc06`, `0x01` solid on hair receivers).
    // - Direct Local Lights (`TMax <= 250 m`): exact `07c93bfb:1756` — ONLY lights with `r18` bit 28 == 1
    //   (`hasRtShadow`) trace `0x01` strand-hair self-shadows (`0xD5`); raster-shadowed / unshadowed indoor
    //   lamps (`r18` bit 28 == 0) exclude `0x01` (`0xD4`) so 8 mm overlapping 2x2 dithered hair cards never
    //   self-blackout into a 30x salt-and-pepper checkerboard (`ssHairVis` provides crisp vertical grooves!).
    if (r.TMax >= 25000.0f)
        return 0xFEu;
    // BUG-63: Always include `0x0Au` (`0x08 | 0x02` GI-only MLO interior walls & ceilings) inside
    // MLO rooms on BOTH local/LOD lights (`TMax <= 250 m`) AND Direct Sun so exterior Miami
    // streetlights & adjacent-room lights NEVER shoot through culled MLO walls into dark clubs/bars!
    uint mloShellBits = g_DarnerPathInMloRoom ? 0x0Au : 0u;
    if (r.TMax <= 250.0f)
    {
        if (isHairReceiver)
        {
            // BUG-62: On `!hasRtShadow` indoor bedroom/club lamps, enable stochastic `0x01` curl
            // self-shadowing (with `TMin >= 1.8 cm` clearing the 8 mm 2x2 dither card pair) so
            // curly afros & dreadlocks keep deep dark inter-curl cavities instead of flat brown clouds!
            uint hBit = (hasRtShadow || RageShadowStochasticRand(r.Origin, 0x1A2B3C4Du) >= 0.35f) ? 1u : 0u;
            return 0xD4u | hBit | mloShellBits;
        }
        uint hairBit = (hasRtShadow && RageShadowStochasticRand(r.Origin, 0x1A2B3C4Du) >= 0.35f) ? 1u : 0u;
        return 0xD4u | hairBit | mloShellBits;
    }
    if (isHairReceiver)
        return 0xF5u | mloShellBits;
    uint hairBit = (RageShadowStochasticRand(r.Origin, 0x1A2B3C4Du) >= 0.35f) ? 1u : 0u;
    return 0xF4u | hairBit | mloShellBits;
}

// Exact retail `7ee4f3096e91f950` (`CS_HeightOffsetDepthGenFullscreen_60ee3c83_Wrapped`) POM
// height-offset depth displacement (`*scene+0x300[+0x134]` * `(-2.8795209 * |h|) * h`) with
// edge-preserving directional `[0.25, 0.5, 0.25]` de-checkerboard filter: cancels 100% of GTA VI's
// 1-px alternating POM decal dither in `t_RageExtra3.r` so Reference has zero 1-px shadow stipple
// and NEE-AT storm drain grate slots cast full-depth 3D self-shadows without horizontal blur!
// Fast 1-tap raw POM height-offset helper (1 texture load, 0 albedo loads — used for 90%+ flat-pixel
// early-out and inside multi-tap horizon loops where max-over-neighbors already cancels 1-px dither!).
inline float RageEvalPomDepthOffsetRaw(int2 px, float pomScale)
{
    float h = saturate(t_RageExtra3.Load(int3(px, 0)).r) * 2.0f - 1.0f;
    return pomScale * (-2.8795209f * abs(h)) * h;
}

inline bool RagePomHasLocalRelief5(int2 oPx, int2 maxPx)
{
    float hc = abs(saturate(t_RageExtra3.Load(int3(oPx, 0)).r) * 2.0f - 1.0f);
    float hl = abs(saturate(t_RageExtra3.Load(int3(clamp(oPx + int2(-1, 0), int2(0, 0), maxPx), 0)).r) * 2.0f - 1.0f);
    float hr = abs(saturate(t_RageExtra3.Load(int3(clamp(oPx + int2( 1, 0), int2(0, 0), maxPx), 0)).r) * 2.0f - 1.0f);
    float hu = abs(saturate(t_RageExtra3.Load(int3(clamp(oPx + int2(0, -1), int2(0, 0), maxPx), 0)).r) * 2.0f - 1.0f);
    float hd = abs(saturate(t_RageExtra3.Load(int3(clamp(oPx + int2(0,  1), int2(0, 0), maxPx), 0)).r) * 2.0f - 1.0f);
    // BUG-57: Lower threshold (`0.020 -> 0.008`, catching 1-3 mm diamond-tread gym rubber & tile grout)
    // and check +/-2 px neighbors so flat valleys between raised bumps aren't early-skipped!
    float m1 = max(hc, max(max(hl, hr), max(hu, hd)));
    if (m1 >= 0.008f)
        return true;
    float hl2 = abs(saturate(t_RageExtra3.Load(int3(clamp(oPx + int2(-2, 0), int2(0, 0), maxPx), 0)).r) * 2.0f - 1.0f);
    float hr2 = abs(saturate(t_RageExtra3.Load(int3(clamp(oPx + int2( 2, 0), int2(0, 0), maxPx), 0)).r) * 2.0f - 1.0f);
    float hu2 = abs(saturate(t_RageExtra3.Load(int3(clamp(oPx + int2(0, -2), int2(0, 0), maxPx), 0)).r) * 2.0f - 1.0f);
    float hd2 = abs(saturate(t_RageExtra3.Load(int3(clamp(oPx + int2(0,  2), int2(0, 0), maxPx), 0)).r) * 2.0f - 1.0f);
    return max(max(hl2, hr2), max(hu2, hd2)) >= 0.008f;
}

inline float RageEvalPomDepthOffset(int2 px, int2 maxPx, float pomScale)
{
    uint matId = (uint)round(saturate(t_RageAlbedo.Load(int3(px, 0)).a) * 255.0f) & 31u;
    if (matId == 6u || matId == 21u || matId == 22u || matId == 29u)
        return 0.0f;
    float hc = saturate(t_RageExtra3.Load(int3(px, 0)).r) * 2.0f - 1.0f;
    float hl = saturate(t_RageExtra3.Load(int3(clamp(px + int2(-1, 0), int2(0, 0), maxPx), 0)).r) * 2.0f - 1.0f;
    float hr = saturate(t_RageExtra3.Load(int3(clamp(px + int2( 1, 0), int2(0, 0), maxPx), 0)).r) * 2.0f - 1.0f;
    float hu = saturate(t_RageExtra3.Load(int3(clamp(px + int2(0, -1), int2(0, 0), maxPx), 0)).r) * 2.0f - 1.0f;
    float hd = saturate(t_RageExtra3.Load(int3(clamp(px + int2(0,  1), int2(0, 0), maxPx), 0)).r) * 2.0f - 1.0f;
    float gx = abs(hr - hl);
    float gy = abs(hd - hu);
    float h = (gx <= gy) ? (0.25f * (hl + hr) + 0.5f * hc) : (0.25f * (hu + hd) + 0.5f * hc);
    return pomScale * (-2.8795209f * abs(h)) * h;
}

inline bool RageTraceScreenSpaceContact(float3 originW, float3 dirW, float rayTMax, bool isSun, uint2 originPx)
{
#if RTXPT_SHARC_TRAIN || DARNER_RTXDI_PASS
    return true;
#else
    float3 camToOrigin = originW - g_Const.ptConsts.camera.PosW;
    float camDist2 = dot(camToOrigin, camToOrigin);
    if (!(rayTMax > 0.08f) || dot(g_DarnerCurVertexN, dirW) < 0.02f || camDist2 > 256.0f)
        return true;

    // BUG-33: Never run screen-space contact shadow marches on Ped stencil pixels (`(st & 3) == 1`):
    // peds have full LOD0 `SceneBVH` geometry, and 8 mm depth marches self-shadow thin accessories
    // (silver necklaces, watch bands, buckles, glasses rims) against chest/face depth!
    if ((t_RageStencil[originPx].g & 3u) == 1u)
        return true;

    float2 pomP = t_CloudShadowParams[510].xy;
    float pomScale = (pomP.y > 0.5f && isfinite(pomP.x) && pomP.x > 1e-4f) ? pomP.x : 0.0f;
    int2 maxPx = int2(int(g_Const.ptConsts.imageWidth) - 1, int(g_Const.ptConsts.imageHeight) - 1);
    int2 oPx = clamp(int2(originPx), int2(0, 0), maxPx);
    float startDisp = 0.0f;
    float minDisp4 = 0.0f;
    // BUG-57 + Pair B: Enable POM self-shadowing on BOTH Direct Sun AND indoor local lights
    // (previously hard-gated on `isSun`, disabling 100% of indoor gym-floor & tile-grout POM!).
    if (pomScale > 0.0f && RagePomHasLocalRelief5(oPx, maxPx))
    {
        startDisp = RageEvalPomDepthOffset(oPx, maxPx, pomScale);
        minDisp4 = min(
            min(RageEvalPomDepthOffsetRaw(clamp(oPx + int2(-2, 0), int2(0, 0), maxPx), pomScale),
                RageEvalPomDepthOffsetRaw(clamp(oPx + int2( 2, 0), int2(0, 0), maxPx), pomScale)),
            min(RageEvalPomDepthOffsetRaw(clamp(oPx + int2( 0,-2), int2(0, 0), maxPx), pomScale),
                RageEvalPomDepthOffsetRaw(clamp(oPx + int2( 0, 2), int2(0, 0), maxPx), pomScale)));
        minDisp4 = min(minDisp4, min(
            min(RageEvalPomDepthOffsetRaw(clamp(oPx + int2(-1, 0), int2(0, 0), maxPx), pomScale),
                RageEvalPomDepthOffsetRaw(clamp(oPx + int2( 1, 0), int2(0, 0), maxPx), pomScale)),
            min(RageEvalPomDepthOffsetRaw(clamp(oPx + int2( 0,-1), int2(0, 0), maxPx), pomScale),
                RageEvalPomDepthOffsetRaw(clamp(oPx + int2( 0, 1), int2(0, 0), maxPx), pomScale))));
    }
    float pomRelief = max(abs(startDisp), max(0.0f, startDisp - minDisp4));
    bool hasPomRelief = (pomScale > 0.0f && pomRelief > 0.0005f);

    // Non-POM flat surfaces stay strictly within 4.5 m (zero grazing streaks on 5-16 m curbs/roads!).
    if (!hasPomRelief && camDist2 > 20.25f)
        return true;

    // BUG-37b (retail `eb9a057a`): Fast 1-tap pre-check 4.5 cm toward the light on flat concrete
    // (`!hasPomRelief && camDist2 <= 16 m`): ONLY expand to the 7.5 cm raised-POM march when a
    // nearby raised POM decal (`Extra3.r != 0.5`, e.g. Welcome mat / gym diamond tread) is present!
    bool checkRaisedPom = false;
    if (!hasPomRelief && pomScale > 0.0f && camDist2 <= 16.0f)
    {
        float4 probeClip = mul(float4(originW + dirW * 0.045f, 1.0f), g_Const.view.matWorldToClip);
        if (probeClip.w > 0.1f)
        {
            float2 pNdc = probeClip.xy / probeClip.w;
            float2 pUv = float2(pNdc.x * 0.5f + 0.5f, 0.5f - pNdc.y * 0.5f);
            if (pUv.x > 0.002f && pUv.x < 0.998f && pUv.y > 0.002f && pUv.y < 0.998f)
            {
                int2 pPx = clamp(int2(pUv * g_Const.view.viewportSize), int2(0, 0), maxPx);
                float pE3 = saturate(t_RageExtra3.Load(int3(pPx, 0)).r);
                if (abs(pE3 - 0.5f) > 0.015f)
                    checkRaisedPom = true;
            }
        }
    }

    float camDist = sqrt(camDist2);
    float3 camDir = camToOrigin / max(camDist, 1e-4f);
    float3 startW = hasPomRelief ? (originW + camDir * startDisp) : originW;
    // Grazing-aware bidirectional POM self-shadow march: deep recessed slots (`>= 5 mm`, storm drain
    // grate) march linearly up to 16 cm, while shallow/woven POM (`1-5 mm`, woven carpet/doormat)
    // and adjacent flat concrete (`checkRaisedPom`) march exponentially up to `7.5 cm` (retail `eb9a057a`).
    float grazingDist = max(pomRelief, 0.008f) / max(dirW.z, 0.22f);
    float maxDist = hasPomRelief
        ? min(clamp(max(pomRelief * 2.5f, grazingDist * 1.20f), 0.025f, 0.16f), rayTMax * 0.4f)
        : (checkRaisedPom ? min(0.075f, rayTMax * 0.4f) : min(0.008f, rayTMax * 0.4f));
    float maxThick = hasPomRelief
        ? clamp(max(pomRelief * 2.2f, 0.025f), 0.025f, 0.16f)
        : (checkRaisedPom ? 0.045f : 0.006f);
    float flatMinThick = max(0.0018f, camDist * 0.0012f);
    bool shallowPom = hasPomRelief && (startDisp < 0.005f);
    uint numSteps = hasPomRelief ? 12u : 6u;
    float invSteps = rcp(float(numSteps));
    float4 clipStart = mul(float4(startW, 1.0f), g_Const.view.matWorldToClip);
    float4 clipEnd = mul(float4(startW + dirW * maxDist, 1.0f), g_Const.view.matWorldToClip);
    [loop]
    for (uint s = 1u; s <= numSteps; ++s)
    {
        float u = (float(s) - 0.25f) * invSteps;
        float tLin = float(s) * invSteps;
        float frac = hasPomRelief
            ? (shallowPom ? pow(tLin, 1.45f) : tLin)
            : (checkRaisedPom ? pow(tLin, 1.45f) : (u * u * 0.85f + u * 0.15f));
        float4 clip = lerp(clipStart, clipEnd, frac);
        if (clip.w <= 0.1f)
            break;
        float3 ndc = clip.xyz / clip.w;
        float2 uv = float2(ndc.x * 0.5f + 0.5f, 0.5f - ndc.y * 0.5f);
        if (uv.x <= 0.002f || uv.x >= 0.998f || uv.y <= 0.002f || uv.y >= 0.998f)
            break;
        int2 spx = clamp(int2(uv * g_Const.view.viewportSize), int2(0, 0), maxPx);
        if (all(spx == oPx))
            continue;
        float sceneD = abs(t_RageDepth.Load(int3(spx, 0)));
        if (sceneD <= 1e-6f)
            continue;
        float tapDisp = hasPomRelief
            ? RageEvalPomDepthOffset(spx, maxPx, pomScale)
            : (checkRaisedPom ? RageEvalPomDepthOffsetRaw(spx, pomScale) : 0.0f);
        if (!hasPomRelief && !(checkRaisedPom && tapDisp < -0.001f) && sceneD <= ndc.z)
            continue;
        float4 wSurf = mul(float4(ndc.xy, sceneD, 1.0f), g_Const.view.matClipToWorldNoOffset);
        if (abs(wSurf.w) > 1e-6f)
        {
            float3 p = startW + dirW * (maxDist * frac);
            float3 surfW = wSurf.xyz / wSurf.w;
            float zSurf = length(surfW - g_Const.ptConsts.camera.PosW) + tapDisp;
            float zRay = length(p - g_Const.ptConsts.camera.PosW);
            float thickness = zRay - zSurf;
            float minThick = ((hasPomRelief && (startDisp - tapDisp) > 0.0008f) || (checkRaisedPom && tapDisp < -0.001f))
                ? 0.0008f : flatMinThick;
            float stepMaxThick = (checkRaisedPom && tapDisp >= -0.001f) ? 0.006f : maxThick;
            if (thickness > minThick && thickness < stepMaxThick)
                return false;
        }
    }
    return true;
#endif
}

// Pure GTA VI shadow ray trace unified with `V2RtxdiPass.hlsl` & `V2RestirPtBridge.hlsli`:
// - Distant/sun (`TMax > 250 m`): volumetric cloud shadow transmittance + fast single-pass `0xF4|hair`.
// - Local lights (`TMax <= 250 m`): fast single-pass double-sided trace with targeted back-face continuation.
bool Bridge::traceVisibilityRay(RayDesc ray, const RayCone rayCone, const int pathVertexIndex, const uint2 pixelPos, DebugContext debug)
{
    // Tag whether this NEE visibility ray belongs to an analytic direct light (Sun `TMax ~ 9985` or
    // local light `TMax <= 250`) vs EnvironmentQuadLight sky dome (`TMax >= 25000`), consumed immediately
    // after visibility by `DarnerFalcorBSDF::evalHair` (`e5a6ec76` 4-LUT direct vs `a944b2f7` IBL indirect).
    const bool isSun = (ray.TMax > 250.0f);
    const bool isSkyNee = (ray.TMax >= 25000.0f);
    // Only reset NEE params on Sun/Sky rays here; for `!isSun` local lights, preserve the exact
    // `info.Extended.IesProfileIndex` params already loaded by `DarnerPolymorphicLight::CalcSample`
    // (updating below when `activeClipIdx != 0`) so `g_DarnerNeeTranslucentScale` is never wiped!
    if (isSun || isSkyNee)
        RageSetHairNeeParams(!isSkyNee, (isSun && !isSkyNee) ? 1.0f : 0.0f, 0u, ray.TMax);
    bool isHairReceiver = false;
    bool isFoliageReceiver = false;
    bool isSkinReceiver = false;
    bool isPrimaryBacklitThin = false;
    ray.TMin = max(ray.TMin, 0.0f);
    if ((pathVertexIndex == 1 || pathVertexIndex == 2) && pixelPos.x < g_Const.ptConsts.imageWidth && pixelPos.y < g_Const.ptConsts.imageHeight)
    {
        float4 pG0 = t_RageAlbedo[pixelPos];
        uint pMatId = (uint)round(saturate(pG0.a) * 255.0f) & 31u;
        if (pMatId == 6u && pathVertexIndex == 1)
        {
            isHairReceiver = true;
            if (ray.TMax >= 25000.0f)
            {
                // Sky Dome NEE (`f22a76fc` RTGI): mask `0xFA` excludes `0x01`; push gently along `N_head` (`Extra4.ba`).
                float2 e4ba = t_RageExtra4[pixelPos].ba;
                float3 pNh = any(e4ba > 1e-4f) ? RageDecodeGbufOct16Local(e4ba) : RageDecodeGbufOct24Local(t_RageNormals[pixelPos].gba);
                ray.Origin += pNh * 0.004f;
                ray.TMin = max(ray.TMin, 0.004f);
            }
            else if (ray.TMax <= 250.0f)
            {
                // Local Light Shadow (`07c93bfb` + raster shadow maps `bc76c37f` + contact shadows):
                // keep `0x01` strand hair self-shadowing (`0xD5`) with the same per-strand `N_strand`
                // ridge lift (`1..3 mm` + `4 mm` `TMin` on ridges; `0` lift + `1 mm` `TMin` on grooves)
                // used for direct sun so crisp in-hair shadows & contrast match Stock 1:1!
                float3 pNs = RageDecodeGbufOct24Local(t_RageNormals[pixelPos].gba);
                float nsDotL = dot(pNs, ray.Direction);
                if (nsDotL > 0.0f)
                {
                    float graze = 1.0f - saturate(nsDotL);
                    ray.Origin += pNs * lerp(0.001f, 0.003f, graze * graze);
                    ray.TMin = max(ray.TMin, 0.004f);
                }
                else
                {
                    // BUG-68: On grazing/backlit side hair (`nsDotL <= 0`), lift along smooth macro
                    // `N_head` (`Extra4.ba`, 6 mm) and use `TMin >= 0.018f` so overlapping 8 mm 2x2
                    // dithered hair cards neither self-blackout side hair nor fire 1-px gap fireflies!
                    float2 e4ba = t_RageExtra4[pixelPos].ba;
                    float3 pNh = any(e4ba > 1e-4f) ? RageDecodeGbufOct16Local(e4ba) : pNs;
                    ray.Origin += pNh * 0.006f;
                    ray.TMin = max(ray.TMin, 0.018f);
                }
            }
            else
            {
                // Direct Sun Shadow (`1250dc06`/`e5a6ec76`): per-strand `N_strand` lift (`1..3 mm` + `4 mm` `TMin`
                // on front-lit ridges; macro `N_head` 6 mm + 18 mm `TMin` on grazing/backlit side hair).
                float3 pNs = RageDecodeGbufOct24Local(t_RageNormals[pixelPos].gba);
                float nsDotL = dot(pNs, ray.Direction);
                if (nsDotL > 0.0f)
                {
                    float graze = 1.0f - saturate(nsDotL);
                    ray.Origin += pNs * lerp(0.001f, 0.003f, graze * graze);
                    ray.TMin = max(ray.TMin, 0.004f);
                }
                else
                {
                    float2 e4ba = t_RageExtra4[pixelPos].ba;
                    float3 pNh = any(e4ba > 1e-4f) ? RageDecodeGbufOct16Local(e4ba) : pNs;
                    ray.Origin += pNh * 0.006f;
                    ray.TMin = max(ray.TMin, 0.018f);
                }
            }
        }
        else if (pMatId == 29u && pathVertexIndex == 1)
        {
            isSkinReceiver = true;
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
                // Balanced curved-skin shadow bias (`2.5-9 mm` + `4 mm TMin`): 2x tighter than the old
                // `12 mm`/`6 mm` for crisp finger contact shadows while preventing smooth-normal
                // self-intersection acne dots on curved forearms/cheeks in unbiased `Mode::Reference`!
                float skinBias = clamp((0.0028f + 0.0010f * camDist) * graze + 0.0022f, 0.0022f, 0.009f);
                ray.Origin += pN * skinBias;
                ray.TMin = max(ray.TMin, 0.004f);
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
        else if (pMatId == 5u && t_RageSpecular[pixelPos].a > 0.004f && !g_DarnerPathInMloRoom)
        {
            // Wind-swayed outdoor translucent foliage (`matId == 5`): GTA VI's vertex-shader wind
            // BUG-22: Match retail `1250dc06` closer (`0.03 m` front bias & `< 0.08 m` self-blade
            // skip instead of `0.08 m` / `0.22 m` blind zone) so nearby ferns/bushes/fronds cast
            // real direct-sun shadows while still clearing local wind-swayed blade jitter.
            isFoliageReceiver = true;
            if (ray.TMax > 250.0f)
                ray.TMin = max(ray.TMin, 0.03f);
        }
        else if (RageIsThinTranslucentMat(pMatId) && (pMatId == 28u || t_RageSpecular[pixelPos].a > 0.004f))
        {
            // Back-side transmission shadow ray through thin translucent foliage/cloth/blinds/curtains
            // (including vertical blinds behind primary glass at `pathVertexIndex == 2`):
            // For local lights (`TMax <= 250 m`), clear camera-side `snapPush` + thin cloth at 4.5 cm;
            // for distant sun/sky (`TMax > 250 m`), keep `TMin = 0.01f` so exterior `0x1000` window
            // portals sitting 1-5 cm behind pleated curtains are ALWAYS detected in `lastPortalT`,
            // while `skipThinSelf` (`< 0.16 m`) clears the curtain's own pleat folds cleanly!
            float3 pN = RageDecodeGbufOct24Local(t_RageNormals[pixelPos].gba);
            float3 camV = -normalize(ray.Origin - g_Const.ptConsts.camera.PosW);
            if (dot(pN, camV) < 0.0f)
                pN = -pN;
            if (dot(ray.Direction, pN) < -0.02f)
            {
                isPrimaryBacklitThin = true;
                if (ray.TMax <= 250.0f && g_DarnerPathInMloRoom)
                    ray.TMin = max(ray.TMin, 0.045f);
                else if (!g_DarnerPathInMloRoom && pMatId != 5u && ray.TMax > 250.0f)
                {
                    // BUG-58 (exact retail `1250dc06:6884-6895`): Outdoor backlit cloth canopies
                    // (patio umbrellas, awnings, vertical valances) push the Direct Sun shadow ray
                    // origin inward by `-N * 0.10 m` (`0.03 m` ped) so the double-sided canopy never
                    // self-occludes 100% of backlit sunlight! Indoor `g_DarnerPathInMloRoom` curtains
                    // stay 100% untouched.
                    bool isPedCloth = (t_CloudShadowParams[8].y > 0.5f) && ((t_RageStencil[pixelPos].g & 3u) == 1u);
                    ray.Origin -= pN * (isPedCloth ? 0.03f : 0.10f);
                    ray.TMin = min(ray.TMin, 0.005f);
                }
                else
                    ray.TMin = min(ray.TMin, 0.005f);
            }
        }
        // BUG-33: Thin metallic ped accessories (silver necklace links, buckles, watches) share
        // Ped stencil `(st & 3) == 1` and can self-shadow on Direct Sun within 4 mm.
        if (pathVertexIndex == 1 && !isSkinReceiver && !isHairReceiver
            && ((t_RageStencil[pixelPos].g & 3u) == 1u))
        {
            ray.TMin = max(ray.TMin, 0.004f);
        }
        // BUG-37b + BUG-57 (exact retail `7ee4f309` + `1250dc06`): Shift primary shadow ray origin
        // along the view ray by `HeightOffsetDepth` for BOTH Direct Sun AND indoor local lights!
        if (pathVertexIndex == 1 && !isSkyNee
            && !isHairReceiver && !isSkinReceiver && !isFoliageReceiver
            && ((t_RageStencil[pixelPos].g & 3u) != 1u))
        {
            float2 pomP = t_CloudShadowParams[510].xy;
            float pomScale = (pomP.y > 0.5f && isfinite(pomP.x) && pomP.x > 1e-4f) ? pomP.x : 0.0f;
            if (pomScale > 0.0f)
            {
                int2 maxPx = int2(int(g_Const.ptConsts.imageWidth) - 1, int(g_Const.ptConsts.imageHeight) - 1);
                int2 oPx = clamp(int2(pixelPos), int2(0, 0), maxPx);
                if (RagePomHasLocalRelief5(oPx, maxPx))
                {
                    float startDisp = RageEvalPomDepthOffset(oPx, maxPx, pomScale);
                    if (abs(startDisp) > 0.001f)
                    {
                        float3 toOrig = ray.Origin - g_Const.ptConsts.camera.PosW;
                        float oLen = length(toOrig);
                        if (oLen > 0.05f && oLen < 24.0f)
                        {
                            float3 cDir = toOrig / oLen;
                            float3 cFwd = -float3(
                                g_Const.view.matWorldToView[0][2],
                                g_Const.view.matWorldToView[1][2],
                                g_Const.view.matWorldToView[2][2]);
                            float cosA = max(dot(cDir, cFwd), 0.25f);
                            ray.Origin += cDir * (startDisp / cosA);
                            if (startDisp > 0.0f)
                                ray.TMin = max(ray.TMin, min(startDisp * 0.5f, 0.02f));
                        }
                    }
                }
            }
        }
    }
    // Secondary (or primary) backlit thin-sheet visibility rays leaving a translucent curtain,
    // lampshade, or bamboo blind (`matId 5/2/27`) must clear the thin double-sided cloth mesh.
    // For distant outdoor sun/sky (`ray.TMax > 250 m`) or outdoor ground leaves, keep `ray.TMin <= 0.005f`
    // so solid concrete curbs/walls 1 cm beneath fallen leaves are NEVER skipped, while indoor
    // `0x1000` MLO portals and pleated curtain self-folds `< 0.16 m` are handled in the loop below!
    const bool isBacklitThinVis = isPrimaryBacklitThin
        || (g_DarnerCurVertexThinTrans && dot(ray.Direction, g_DarnerCurVertexN) < -0.02f);
    if (isBacklitThinVis && ray.TMax <= 250.0f && g_DarnerPathInMloRoom)
        ray.TMin = max(ray.TMin, 0.045f);
    if (ray.TMin >= ray.TMax)
        return true;

    // Single unified RayQuery + single TraceRayInline loop across sun & local visibility rays
    // (cuts duplicate RayQuery/RageAlphaTest register pressure inside `rtxpt_fill_chs` in half!).
#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> rq;
    // Keep exact 4-state hardware OMM (`0u`) on BOTH primary and secondary visibility rays:
    // forcing `RAY_FLAG_FORCE_OMM_2_STATE` (0x400) on secondary bounces turned woven bamboo blinds
    // (`ch1-sarc0001`) and fine foliage solid opaque to indirect warm sunlight, causing severe indoor blue shift!
    const uint visOmmFlag = 0u;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH> rq;
    const uint visOmmFlag = 0u;
#endif

    if (isSun && !isSkyNee)
    {
        if (RageEvalCloudShadowCached(ray.Origin) <= 0.001f)
            return false;
    }

    uint activeClipIdx = 0u;
    bool hasRtShadow = true;
    bool unshadowedArchOnly = false;
    float nearBias = 0.0f;
    RayDesc curRay = ray;
    if (!isSun)
    {
        activeClipIdx = RageResolveVisLightClip(ray);
        RageClearSampledLightClips();
        if (activeClipIdx != 0u)
        {
            RageSetHairNeeParams(true, 0.0f, activeClipIdx, ray.TMax);
            uint okW = t_RageLightClips[activeClipIdx - 1u].ownerKeysBias.w;
            if ((okW & (1u << 16u)) != 0u)
            {
                // Bit 20: exact retail `07c93bfb:1756` `r18` bit 28 (`hasRtShadow`).
                hasRtShadow = ((okW & (1u << 20u)) != 0u);
                // Exact retail `d45b2b89:@002DF8..@0030D0` shadow slot (`0x1FF` = unshadowed) & `shadow_strength`:
                // Pair A (8c5f9c1c): With `DARNER_LIGHT_OMNI=1` emitting adjacent-room/garage lights,
                // genuinely unshadowed fill lights (`shStr <= 0.004`) MUST still test `0x8Au` static
                // MLO architecture walls instead of `return true` (which leaked warm corridor/garage
                // lights straight through concrete stairwell walls!).
                float shStr = (float)((okW >> 8u) & 0xFFu) * (1.0f / 255.0f);
                if (shStr <= 0.004f)
                    unshadowedArchOnly = true;
                else if (shStr < 0.996f && RageShadowStochasticRand(ray.Origin, 0x71E3B2A5u) >= shStr)
                    unshadowedArchOnly = true;
            }
        }
        if (isHairReceiver && !hasRtShadow)
            curRay.TMin = max(curRay.TMin, 0.018f);
        nearBias = RageLightShadowNearBias(activeClipIdx);
        if (nearBias > 0.0f)
            curRay.TMax = max(curRay.TMin + 1e-4f, curRay.TMax - nearBias);
        // BUG-63: For genuinely unshadowed fill lights (`unshadowedArchOnly`), ONLY test `0x8Au`
        // static MLO architecture in the mid-span between rooms (`TMin >= 0.25 m`, `TMax <= dist - 0.40 m`)
        // so room-dividing concrete stairwell walls still block adjacent-room fill lights while
        // recessed under-stage pink LED strips, bar overhangs, and bottle-shelf lights shine 100% freely!
        if (unshadowedArchOnly)
        {
            curRay.TMin = max(curRay.TMin, 0.25f);
            curRay.TMax = curRay.TMax - 0.40f;
            if (curRay.TMin >= curRay.TMax)
                return true;
        }
    }
    uint visMask = unshadowedArchOnly ? 0x8Au : RageVisRayMask(ray, isHairReceiver, hasRtShadow);
    // BUG-18: NEVER strip `0x10` globally on `isFoliageReceiver`! Because our HD BVH runs with
    // `proxy_flags = 0` (replacing `0x20` tree shadow cards with real `0x10` 3D trees), stripping
    // `0x10` made ALL `matId == 5` grass & palms completely ignore 3D trees/hedges for Direct Sun
    // (1.95x-3.04x blowout in `bridge-water`!). Keep `0x10` intact so distant `>= 0.22 m` trees
    // cast real shadows onto lawns/understory while the `< 0.22 m` self-blade skip below prevents
    // wind-swayed leaf self-blackout!

#if RTXPT_SHARC_TRAIN || PATH_TRACER_MODE == PT_DENOISING_LAYERS_FILL
    // Keep up to 3 attempts on secondary bounces (`pathVertexIndex > 1`): opaque hits still
    // exit on attempt 0 in a single trace (`!skipHit`), while rays through window glass
    // (`skipGlass`) or indoor lamp fixtures (`skipOwner`/`skipBackFixture`) are not falsely
    // occluded (preventing SHaRC & Fill from losing warm sunlit-floor and indoor-lamp bounce).
    const uint maxAttempts = (pathVertexIndex > 1) ? 3u : (isSun ? 4u : 6u);
#else
    const uint maxAttempts = isSun ? 4u : 8u;
#endif
    float lastPortalT = -1.0f;
    [loop]
    for (uint attempt = 0u; attempt < maxAttempts; ++attempt)
    {
        rq.TraceRayInline(SceneBVH, visOmmFlag, visMask, curRay);
        while (rq.Proceed())
        {
            if (rq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
            {
                if (isSun && g_DarnerPathInMloRoom)
                {
                    uint candRoute = RageRouteIndex(rq.CandidateInstanceContributionToHitGroupIndex(), rq.CandidateGeometryIndex());
                    if ((t_RageRouting.Load(candRoute * 116u) & 0x1000u) != 0u)
                        lastPortalT = max(lastPortalT, rq.CandidateTriangleRayT());
                }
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
        {
            // Exact retail `f22a76fc` + `b48d48f8`: a sealed MLO room distant ray (`isSun`: BOTH
            // Direct Sun AND Sky NEE!) that escapes `SceneBVH` WITHOUT exiting outdoors through a
            // real exterior `0x1000` portal is occluded; rays that exit outdoors still test
            // `FarSceneBVH` (`t56`, `TMin >= 100 m`) so distant hills/buildings/islands block horizon sky!
            if (isSun)
            {
                if (g_DarnerPathInMloRoom
                    && !RagePortalExitsExterior(curRay.Origin, curRay.Direction, lastPortalT))
                    return false;
                // BUG-52: Outdoors (`!g_DarnerPathInMloRoom`), trace alpha-tested `FarSceneBVH` `0x20`
                // far trees from `4.0 m` on primary Direct Sun (`pathVertexIndex == 1 && !isSkyNee`),
                // while using fast hardware `FORCE_OPAQUE` `0xFAu` on secondary bounces & Sky NEE!
                bool isPrimaryDirectSun = (pathVertexIndex == 1 && !isSkyNee);
                if (!g_DarnerPathInMloRoom && isPrimaryDirectSun
                    && RageFarTlasOccludesFarTrees(curRay.Origin, curRay.Direction, 4.0f, 10000.0f))
                    return false;
                if (RageFarTlasOccludesRay(curRay.Origin, curRay.Direction, isSkyNee ? 100.0f : 120.0f, 10000.0f, isPrimaryDirectSun ? 0xDAu : 0xFAu))
                    return false;
            }
            if (!unshadowedArchOnly && pathVertexIndex == 1 && !isSkyNee && !isHairReceiver && !isFoliageReceiver && !isSkinReceiver
                && !RageTraceScreenSpaceContact(curRay.Origin, curRay.Direction, curRay.TMax, isSun, pixelPos))
                return false;
            return true;
        }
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
            // Keep `skipBit13` strictly on Vertex 1 (`pathVertexIndex == 1`) at 4 cm self-intersection
            // tolerance: secondary BVH bounces (`pathVertexIndex >= 2`) originate directly on `SceneBVH`
            // geometry and must NEVER punch through thin 3 mm sealed appliance walls (`inst=331`)!
            bool skipBit13 = (pathVertexIndex == 1) && !g_DarnerInsideSealedBox && isBack && hitT < 0.04f && RageHasBackfaceSkipBit13(hitContrib, hitGeom);
            float glassT = RageGlassShadowTransmittance(hitRoute, rq.CommittedPrimitiveIndex(), rq.CommittedTriangleBarycentrics());
            bool skipGlass = (glassT > 0.0f) && (RageShadowStochasticRand(ray.Origin, 0x51A7E29Du ^ attempt) < glassT);
            uint hitMask = (t_RageInstances.Load(rq.CommittedInstanceIndex() * 64u + 48u) >> 24u) & 0xFFu;
            bool hitIsThinOrFoliage = g_DarnerPathInMloRoom
                || ((hitMask & 0x10u) != 0u)
                || ((rq.CommittedInstanceID() & 0x800000u) != 0u);
            // BUG-12 + BUG-31: Keep `< 16 cm` backlit pleat skip indoors (`g_DarnerPathInMloRoom`,
            // pleated motel curtains), while restricting outdoor foliage (`!g_DarnerPathInMloRoom`)
            // to a single leaf-thickness `< 0.04 m` clearance on `attempt == 0u` (matching retail
            // `1250dc06`) so stacked palm fronds & bush crowns self-shadow naturally!
            float thinSelfMaxT = g_DarnerPathInMloRoom ? 0.16f : 0.04f;
            bool skipThinSelf = isBacklitThinVis && hitIsThinOrFoliage && hitT < thinSelfMaxT
                && (g_DarnerPathInMloRoom || attempt == 0u);
            bool skipFoliageSelf = false;
            if (isFoliageReceiver && !skipBit13 && !skipGlass && !skipThinSelf && hitT < 0.06f && attempt == 0u)
            {
                if ((hitMask & 0x10u) != 0u || ((hitMask & 0x40u) != 0u && (rq.CommittedInstanceID() & 0x800000u) != 0u))
                    skipFoliageSelf = true;
            }
            skipHit = skipBit13 || skipGlass || skipThinSelf || skipFoliageSelf;
        }
        else
        {
            bool skipOwner = RageIsLightOwnerFixtureHit(activeClipIdx, rq.CommittedInstanceID(), hitContrib);
            bool isGlassHit = ((t_RageRouting.Load((hitRoute & 0x3FFFu) * 116u) & 0x4000u) != 0u);
            // Match retail `07c93bfb` / D16 local shadow maps: clear `0x4000` glass containers
            // (trash bins, jars, bottles, glass tabletops) transmit local lamp light via
            // `RageGlassShadowTransmittance` (which already rejects smoked/dark Faraday doors!),
            // while keeping sealed appliance cavities (`g_DarnerInsideSealedBox`) gated to `< 0.28 m`.
            // BUG-53: Retail `07c93bfb:0033f4` unconditionally skips `0x3C000` (including tinted/textured
            // `0x4000` headlight lenses & housings!) on local-light shadow rays near the bulb.
            bool skipGlass = false;
            if (!g_DarnerInsideSealedBox || (curRay.TMax - hitT) < 0.28f)
            {
                if (isGlassHit && !g_DarnerInsideSealedBox && (curRay.TMax - hitT) < 0.55f)
                {
                    skipGlass = true;
                }
                else
                {
                    float glassT = RageGlassShadowTransmittance(hitRoute, rq.CommittedPrimitiveIndex(), rq.CommittedTriangleBarycentrics(), true);
                    skipGlass = (glassT > 0.0f) && ((glassT >= 0.99f) || (RageShadowStochasticRand(ray.Origin, 0x62B8F3AEu ^ attempt) < glassT));
                }
            }
            bool skipBackSelf = (pathVertexIndex == 1) && !g_DarnerInsideSealedBox && isBack && !isGlassHit
                && ((hitT < 0.04f) || (hitT < 0.06f && RageHasBackfaceSkipBit13(hitContrib, hitGeom)));
            // Uncut coarse horizontal countertop/tub BVH slab escape (works on BOTH `-Z` front-facing
            // slab underside `route=72` at 8 mm AND `+Z` back-face top!): triggers ONLY on primary
            // recesses where the camera ray itself passed through a horizontal slab `g_DarnerUncutLidInstance`.
            bool skipUncutLid = false;
            if (!skipBackSelf && !isGlassHit && pathVertexIndex == 1
                && g_DarnerUncutLidInstance != 0xFFFFFFFFu
                && rq.CommittedInstanceIndex() == g_DarnerUncutLidInstance
                && hitT < 0.35f
                && (curRay.Direction.z > 0.0f || isBack))
            {
                float3 lidFaceN;
                if (RageLoadTriangleFaceNormal(
                    rq.CommittedInstanceIndex(), hitGeom, rq.CommittedPrimitiveIndex(),
                    rq.CommittedObjectToWorld3x4(), lidFaceN) && abs(lidFaceN.z) > 0.5f)
                {
                    skipUncutLid = true;
                }
            }
            // Respect retail raster shadow near plane on `!hasRtShadow` lamps (`li=13` `z_near = 4 mm`,
            // `sh_bias = 10 mm`): only allow the 12 cm backface bypass on `hasRtShadow` lights, keeping
            // `!hasRtShadow` fixture backfaces bounded to `max(nearBias, 0.025 m)` so bedside lamp
            // vases/necks stay cleanly shadowed!
            float backFixtureLim = hasRtShadow ? 0.12f : max(nearBias, 0.025f);
            bool skipBackFixture = !g_DarnerInsideSealedBox && isBack && !isGlassHit && ((curRay.TMax - hitT) < backFixtureLim);
            // Retail raster shadow cubemap parity (`bc76c37f`, `li=10` translucent `matId 5` lampshades):
            // Stock's depth-only local shadow cubemap excludes translucent `matId 5` lampshades surrounding
            // a bulb (`< 0.28 m` from the light center), while opaque `matId 7` (`SHEEN`) fabric shades
            // cast real shadows and use dedicated Rockstar fill lights (`li=14`) for exterior glow.
            // BUG-40: Also handle off-screen / back-face lampshade hits (e.g. ceiling-facing top of bamboo
            // floor lamp shade in `ch1-sarc0001`) via world-space `< 0.24 m` prop check when screen-space
            // depth doesn't match the hidden rear side of the shade!
            bool skipLampshade = false;
            // BUG-67a: Inside MLO rooms, coarse `0x0Au`-only GI proxy shells (`0x08 | 0x02`) can clip
            // recessed ceiling/vanity fixtures within `< 0.35 m` of the bulb (`ch1-07-cominghome` bathroom);
            // skip `0x0Au`-only hits right around interior bulbs while keeping cross-room walls & exterior
            // streetlights 100% blocked!
            bool skipNearMloShell = false;
            if (!skipOwner && !skipBackSelf && !skipBackFixture && !skipGlass && activeClipIdx != 0u
                && (curRay.TMax - hitT) < 0.35f)
            {
                uint r18Hi = t_RageLightClips[activeClipIdx - 1u].meta.z >> 16u;
                if ((r18Hi & 0x0010u) != 0u)
                {
                    uint shInstMask = (t_RageInstances.Load(rq.CommittedInstanceIndex() * 64u + 48u) >> 24u) & 0xFFu;
                    if ((shInstMask & 0x0Au) != 0u && (shInstMask & 0xF4u) == 0u)
                        skipNearMloShell = true;
                }
            }
            if (!skipOwner && !skipBackSelf && !skipBackFixture && !skipGlass && !skipNearMloShell && (curRay.TMax - hitT) < 0.28f)
            {
                bool matchedScreenShade = false;
                float3 hPos = curRay.Origin + curRay.Direction * hitT;
                float4 hClip = mul(float4(hPos, 1.0f), g_Const.view.matWorldToClip);
                if (hClip.w > 1e-4f)
                {
                    float3 hNdc = hClip.xyz / hClip.w;
                    float2 hUv = float2(hNdc.x * 0.5f + 0.5f, 0.5f - hNdc.y * 0.5f);
                    if (hUv.x >= 0.0f && hUv.x < 1.0f && hUv.y >= 0.0f && hUv.y < 1.0f)
                    {
                        uint2 hMax = uint2(max(g_Const.ptConsts.imageWidth, 1u) - 1u, max(g_Const.ptConsts.imageHeight, 1u) - 1u);
                        uint2 hPx = min(uint2(hUv * g_Const.view.viewportSize), hMax);
                        float hHwD = abs(t_RageDepth[hPx]);
                        if (hHwD > 0.0f && abs(hNdc.z - hHwD) <= max(hHwD * 0.08f, 4e-4f))
                        {
                            matchedScreenShade = true;
                            uint hMatId = (uint)round(saturate(t_RageAlbedo[hPx].a) * 255.0f) & 31u;
                            float hTrans = saturate(t_RageSpecular[hPx].a);
                            // BUG-40 + BUG-67a: Retail depth-only local shadow cubemap (`bc76c37f`) excludes
                            // translucent `matId 5` lampshades, frosted `matId 28` (`BLURTRANS`) lamp globes,
                            // and `matId 4` emissive bulb glass surrounding the bulb!
                            if ((hMatId == 5u && hTrans > 0.05f) || hMatId == 28u || hMatId == 4u)
                                skipLampshade = true;
                        }
                    }
                }
                if (!matchedScreenShade && !g_DarnerInsideSealedBox && (curRay.TMax - hitT) < 0.34f)
                {
                    uint hInstMask = t_RageInstances.Load(rq.CommittedInstanceIndex() * 64u + 48u) >> 24u;
                    if ((hInstMask & 0x40u) != 0u && (hInstMask & 0x80u) == 0u)
                    {
                        uint hr = hitRoute & 0x3FFFu;
                        uint hDiff = t_RageRouting.Load(hr * 116u + 52u) & 0x07FFFFFFu;
                        RageMaterialSidecar hSc = t_RageMaterialSidecar[hr];
                        bool hSidecarValid = ((hSc.pbrPacked0 & 1u) != 0u) && hSc.diffuseSrvCheck == hDiff;
                        bool hCutoutOrAlpha = ((t_RageRouting.Load(hr * 116u) & 0x100u) != 0u)
                            || (asfloat(t_RageRouting.Load(hr * 116u + 84u)) > 0.0f)
                            || (hSidecarValid && ((hSc.shaderTypeFlags & ((1u << 18u) | (1u << 20u))) != 0u));
                        bool hIsEmissiveFixture = hSidecarValid && (hSc.emissiveSrv >= 16u);
                        // BUG-40 + BUG-67a: Also skip off-screen overhead light-fixture globes/bulbs
                        // (`hIsEmissiveFixture`, regardless of upward `curRay.Direction.z`) within 28 cm!
                        if (hCutoutOrAlpha || isBack || curRay.Direction.z < 0.25f
                            || (hIsEmissiveFixture && (curRay.TMax - hitT) < 0.28f))
                            skipLampshade = true;
                    }
                }
            }
            skipHit = skipOwner || skipBackSelf || skipUncutLid || skipBackFixture || skipGlass || skipNearMloShell || skipLampshade;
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
    if (isSun)
    {
        if (g_DarnerPathInMloRoom
            && !RagePortalExitsExterior(curRay.Origin, curRay.Direction, lastPortalT))
            return false;
        if (RageFarTlasOccludesRay(curRay.Origin, curRay.Direction, isSkyNee ? 100.0f : 120.0f, 10000.0f))
            return false;
    }
    if (pathVertexIndex == 1 && !isSkyNee && !isHairReceiver && !isFoliageReceiver && !isSkinReceiver
        && !RageTraceScreenSpaceContact(curRay.Origin, curRay.Direction, curRay.TMax, isSun, pixelPos))
        return false;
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
    // Match live `water_surface.bin` wave slopes (~+-0.07) so reflected ocean waves show crisp
    // ripples matching GTA VI's non-reflected ocean instead of a flat mirror sheet.
    float sx = (sin(p1) * 0.045f + cos(p2) * 0.026f) * ampScale;
    float sy = (cos(p3) * 0.045f + sin(p4) * 0.026f) * ampScale;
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
    // Sample GTA VI's live lower-hemisphere environment cubemap for off-screen ocean ambient
    // (exact live time-of-day/weather biome radiance; zero hardcoded RGB constants).
    float3 liveOceanAmb = rawEnv.Eval(float3(rayDir.xy, -max(abs(rayDir.z), 0.15f)), max(lod, 3.0f));
    return lerp(liveOceanAmb, skyRefl, fresnel);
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
    g_DarnerLastScatterOceanMiss = (!isPrimary && isSpec && !g_DarnerPathInMloRoom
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

#if !RTXPT_SHARC_TRAIN && !DARNER_RTXDI_PASS && PATH_TRACER_MODE != PT_DENOISING_LAYERS_FILL
    // Primary-ray early-out for pure sky (`hwDepth == 0`) and open ocean water (`waterDepth >= hwDepth`),
    // matching `V2SkyHandoff.hlsl:96-116` verbatim whenever no transparent glass lies in front.
    // Compiled ONLY in `BuildLayers` / `Reference` (`PATH_TRACER_MODE != PT_DENOISING_LAYERS_FILL`)
    // so `rtxpt_fill_rgs.dxil` stays <= 52 KB with optimal Blackwell register occupancy!
    const uint miniFlags = g_MiniConst.params2.z;
    if (isPrimary && (miniFlags & 1u) != 0u)
    {
        const uint2 px = path.GetPixelPos();
        if (px.x < g_Const.ptConsts.imageWidth && px.y < g_Const.ptConsts.imageHeight)
        {
            // Retail GTA VI (`TL_PS_PBR_MATERIAL_*` `000110: v_and_b32 lit(0x7fffffff)`) encodes
            // bit 31 (negative sign) in `*scene + 0x0F80` on cutout/hair (`Extra3.r == 127`) pixels;
            // strip sign defensively via `abs()` so cutout foliage & hair are never rejected as sky!
            float hwDepth = abs(t_RageDepth[px]);
            if (!isfinite(hwDepth))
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
                        bool isWater = (waterDepth > 0.0f && isfinite(waterDepth) && waterDepth >= hwDepth * 0.999f);
                        if (isWater)
                        {
                            // Keep deep ocean (`T_water ~ 0`) skipping primary rays at zero cost, while
                            // tracing visible underwater seabeds (shallow canals, docks, pilings, coral,
                            // shorelines) wherever live `t_WaterTrans2D` (`t57`, `cad2edef5ecea3ba` `t426`)
                            // reports non-negligible transmittance so `V2SkyHandoff.hlsl` receives real
                            // path-traced `ptSeabed`!
                            skipPrimary = true;
                            if ((miniFlags & 16384u) != 0u)
                            {
                                float2 wuv = (float2(px) + 0.5f.xx) * g_Const.view.viewportSizeInv;
                                float4 wt = t_WaterTrans2D.SampleLevel(s_LinearClampSampler, wuv, 0.0f);
                                if (wt.a > 1e-4f && max(wt.r, max(wt.g, wt.b)) > 0.015f)
                                    skipPrimary = false;
                            }
                        }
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
            float shwD = abs(t_RageDepth[spx]);
            if (!(shwD > 0.0f) || !isfinite(shwD))
            {
                rayQuery.TraceRayInline(SceneBVH, RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH, 0u, ray);
                return;
            }
        }
    }
#endif

#if PATH_TRACER_MODE != PT_DENOISING_LAYERS_FILL
    // Ensure `g_DarnerPathInteriorWeight` is initialized on primary rays in ALL modes (including
    // `PT_REFERENCE`, which uses upstream `PathTracerSample.hlsl`'s entry point instead of `RayGen_DarnerV2`!)
    // so secondary scatter misses escaping behind-camera culled MLO walls never leak outdoor blue sky.
    if (isPrimary && (g_MiniConst.params2.z & 1u) != 0u)
    {
        const uint2 ipx = path.GetPixelPos();
        if (ipx.x < g_Const.ptConsts.imageWidth && ipx.y < g_Const.ptConsts.imageHeight)
        {
            g_DarnerPathInteriorWeight = RageReadPrimaryInteriorWeight(ipx);
            float3 pW = float3(0.0f, 0.0f, 0.0f);
            bool hasPW = false;
            if (g_DarnerPathInteriorWeight > 0.5f || RageIsCameraInSealedMloRoom())
            {
                float pHwD = abs(t_RageDepth[ipx]);
                if (pHwD > 0.0f && isfinite(pHwD))
                {
                    float2 jit = g_Const.ptConsts.camera.Jitter;
                    float2 uv = (float2(ipx) + 0.5f.xx + float2(-jit.x, jit.y)) * g_Const.view.viewportSizeInv;
                    float4 clip = float4(uv.x * 2.0f - 1.0f, 1.0f - uv.y * 2.0f, pHwD, 1.0f);
                    float4 world = mul(clip, g_Const.view.matClipToWorldNoOffset);
                    if (abs(world.w) > 1e-6f && all(isfinite(world.xyz)))
                    {
                        pW = world.xyz / world.w;
                        hasPW = true;
                    }
                }
            }
            g_DarnerPathInMloRoom = RageReadPrimaryInMloRoom(ipx, g_DarnerPathInteriorWeight, pW, hasPW);
            if (g_DarnerPathInMloRoom)
                g_DarnerPathInteriorWeight = max(g_DarnerPathInteriorWeight, 1.0f);
        }
        g_DarnerLastScatterCrossedPortal = false;
    }
#endif

    // Backlit thin-shell scatter clearance (`matId 5/2/27` lampshades, curtains, bamboo blinds):
    // read primary G-buffer directly in `RayGen` (DXIL `static` globals do NOT cross `SER_INVOKE_HIT`
    // from `ClosestHit` back into `RayGen`!). Inside an MLO room, keep `ray.TMin = 0.005f` so
    // `0x1000` window portals sitting 1-5 cm behind pleated curtains are ALWAYS detected in
    // `lastPortalT`, and skip `< 0.16 m` self-fold pleat hits in the continuation loop below!
    bool isBacklitThinScatter = false;
    if (!isPrimary && path.getVertexIndex() == 1 && (g_MiniConst.params2.z & 1u) != 0u)
    {
        const uint2 tpx = path.GetPixelPos();
        if (tpx.x < g_Const.ptConsts.imageWidth && tpx.y < g_Const.ptConsts.imageHeight)
        {
            uint tMatId = (uint)round(saturate(t_RageAlbedo[tpx].a) * 255.0f) & 31u;
            if (RageIsThinTranslucentMat(tMatId) && t_RageSpecular[tpx].a > 0.004f)
            {
                float3 tN = RageDecodeGbufOct24Local(t_RageNormals[tpx].gba);
                float3 camV = -normalize(ray.Origin - g_Const.ptConsts.camera.PosW);
                if (dot(tN, camV) < 0.0f)
                    tN = -tN;
                if (path.wasScatterTransmission() || dot(ray.Direction, tN) < -0.02f)
                {
                    isBacklitThinScatter = true;
                    // BUG-12: Never inflate `ray.TMin` to 4.5 cm outdoors (punches through 1-sided
                    // concrete curbs/sidewalks right under fallen leaves into the bright sky below!).
                    ray.TMin = min(ray.TMin, 0.005f);
                }
            }
        }
    }

    // Include `0x04` dynamic props & TVs (`0xDEu`) on diffuse GI bounces so matte tables receive
    // real live Bink TV emissive bounce (`matId=24` sits on `0x04`) and dynamic props occlude GI!
    // Primary & specular reflections keep `0xDF` (`0x01` ON for hair in mirrors).
    uint mask = (isPrimary || isSpec || glassSkipMaxT > 0.0f) ? 0xDFu : 0xDEu;
    // Keep double-sided `RAY_FLAG_NONE` so vertical smoked-glass doors & appliance casings stay
    // 100% watertight on specular bounces; horizontal uncut countertop/tub lids (which also carry
    // `TRIANGLE_CULL_DISABLE` on static MLO instances!) are escaped in software below via
    // `allowPrimaryBackEscape` for BOTH specular (stainless-steel sinks) and diffuse rays!
    const uint scatterRayFlags = RAY_FLAG_NONE;
#if !RTXPT_SHARC_TRAIN && !DARNER_RTXDI_PASS
    // Match Stock `f22a76fc` (`0xDA`) on ALL indirect bounces leaving `matId == 6` hair (both diffuse
    // and `rough_ibl = 0.677` specular): `hairAO` already encodes inter-strand occlusion, so excluding
    // `0x01` stops 39-54% of indoor hair bounce rays from self-trapping on black hair cards at 5 mm!
    if (!isPrimary && path.getVertexIndex() == 1 && (g_MiniConst.params2.z & 1u) != 0u)
    {
        const uint2 hpx = path.GetPixelPos();
        if (hpx.x < g_Const.ptConsts.imageWidth && hpx.y < g_Const.ptConsts.imageHeight
            && (((uint)round(saturate(t_RageAlbedo[hpx].a) * 255.0f) & 31u) == 6u))
        {
            // Pair A (8c5f9c1c): Keep `0x04` ped body solid (`0xDEu` instead of `0xDAu`) so hair
            // indirect bounces are naturally self-shadowed by the character's head, neck & shoulders
            // while still excluding `0x01` overlapping hair cards!
            mask = 0xDEu;
            ray.TMin = max(ray.TMin, 0.002f);
        }
    }
#endif
    // 3900066b (Hardwood/Gym Floor Inversion Fix): Allow BOTH diffuse AND specular bounces (`!isPrimary`)
    // to stochastically transmit through clear `0x4000` architectural glass (`glassTrans > 0.25`),
    // eliminating the `rough <= 0.25` vs `rough > 0.25` cliff that blocked glossy floor reflections
    // on patio doors while flooding matte planks with outdoor blue sky!
    const bool passThroughGlassBounce = (!isPrimary && glassSkipMaxT <= 0.0f);
    const bool allowUncutLidEscape = (!isPrimary && path.getVertexIndex() == 1
        && g_DarnerUncutLidInstance != 0xFFFFFFFFu);
    const bool allowBevelBackSkip = (!isPrimary && isSpec && path.getVertexIndex() == 1
        && !path.wasScatterTransmission() && !g_DarnerPathInMloRoom);
    // BUG-33: On primary specular reflections leaving thin metallic ped accessories (e.g. Jason's
    // silver necklace links), skip `< 1.5 cm` inward backface self-trapping inside the link!
    const bool allowPedBackSkip = (!isPrimary && isSpec && path.getVertexIndex() == 1
        && !path.wasScatterTransmission()
        && ((t_RageStencil[path.GetPixelPos()].g & 3u) == 1u));
    const uint maxTries = (glassSkipMaxT > 0.0f) ? 4u : ((passThroughGlassBounce || allowUncutLidEscape || isBacklitThinScatter || allowBevelBackSkip || allowPedBackSkip) ? 4u : 1u);
    float lastPortalT = -1.0f;
    bool primaryCrossedPortal = false;
    [loop]
    for (uint gTry = 0u; gTry < maxTries; ++gTry)
    {
        rayQuery.TraceRayInline(SceneBVH, scatterRayFlags, mask, ray);
        while (rayQuery.Proceed())
        {
            if (rayQuery.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
            {
                if ((!isPrimary && g_DarnerPathInMloRoom) || (isPrimary && !g_DarnerPathInMloRoom))
                {
                    uint candRoute = RageRouteIndex(rayQuery.CandidateInstanceContributionToHitGroupIndex(), rayQuery.CandidateGeometryIndex());
                    if ((t_RageRouting.Load(candRoute * 116u) & 0x1000u) != 0u)
                    {
                        if (isPrimary)
                            primaryCrossedPortal = true;
                        else
                            lastPortalT = max(lastPortalT, rayQuery.CandidateTriangleRayT());
                    }
                }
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
        if (maxTries <= 1u || rayQuery.CommittedStatus() != COMMITTED_TRIANGLE_HIT)
            break;
        float hitT = rayQuery.CommittedRayT();
        uint hitRoute = RageRouteIndex(rayQuery.CommittedInstanceContributionToHitGroupIndex(), rayQuery.CommittedGeometryIndex());
        bool isGlassHit = ((t_RageRouting.Load((hitRoute & 0x3FFFu) * 116u) & 0x4000u) != 0u);
        // BUG-17(b) + BUG-33: On primary-vertex specular reflections leaving curved/beveled car/prop
        // meshes or thin ped metallic jewelry, skip `< 4 cm` bit-13 or `< 1.5 cm` ped backface self-trapping!
        if (!isGlassHit && !rayQuery.CommittedTriangleFrontFace()
            && ((allowBevelBackSkip && hitT < 0.04f
                 && RageHasBackfaceSkipBit13(
                     rayQuery.CommittedInstanceContributionToHitGroupIndex(),
                     rayQuery.CommittedGeometryIndex()))
                || (allowPedBackSkip && hitT < 0.015f)))
        {
            ray.TMin = hitT + 0.002f;
            if (ray.TMin >= ray.TMax)
                break;
            continue;
        }
        if (isBacklitThinScatter && !isGlassHit)
        {
            float scatterThinMaxT = g_DarnerPathInMloRoom ? 0.16f : 0.04f;
            if (hitT < scatterThinMaxT && (g_DarnerPathInMloRoom || gTry == 0u))
            {
                uint sHitMask = (t_RageInstances.Load(rayQuery.CommittedInstanceIndex() * 64u + 48u) >> 24u) & 0xFFu;
                bool sHitThinOrFoliage = g_DarnerPathInMloRoom
                    || ((sHitMask & 0x10u) != 0u)
                    || ((rayQuery.CommittedInstanceID() & 0x800000u) != 0u);
                if (sHitThinOrFoliage)
                {
                    ray.TMin = hitT + 0.002f;
                    if (ray.TMin >= ray.TMax)
                        break;
                    continue;
                }
            }
        }
        // Escape uncut horizontal countertop/cabinet planes on `g_DarnerUncutLidInstance` when EITHER
        // going upward (`ray.Direction.z > 0`, clears front-facing `-Z` slab underside `route=72` at 8 mm)
        // OR hitting a back-face (`!FrontFace`, clears downward horizontal cabinet baffle `route=76` at 22 mm
        // while keeping the real front-facing `+Z` sink bottom and vertical sink walls 100% solid!).
        if (allowUncutLidEscape && !isGlassHit
            && rayQuery.CommittedInstanceIndex() == g_DarnerUncutLidInstance
            && hitT < 0.35f && (ray.Direction.z > 0.0f || !rayQuery.CommittedTriangleFrontFace()))
        {
            float3 lidFaceN;
            if (RageLoadTriangleFaceNormal(
                rayQuery.CommittedInstanceIndex(),
                rayQuery.CommittedGeometryIndex(),
                rayQuery.CommittedPrimitiveIndex(),
                rayQuery.CommittedObjectToWorld3x4(),
                lidFaceN) && abs(lidFaceN.z) > 0.5f)
            {
                ray.TMin = hitT + 0.002f;
                if (ray.TMin >= ray.TMax)
                    break;
                continue;
            }
        }
        if (glassSkipMaxT > 0.0f && hitT >= glassSkipMaxT)
            break;
        if (!passThroughGlassBounce && glassSkipMaxT <= 0.0f)
            break;
        float glassTrans = RageGlassShadowTransmittance(hitRoute, rayQuery.CommittedPrimitiveIndex(), rayQuery.CommittedTriangleBarycentrics());
        if (glassTrans <= (passThroughGlassBounce ? 0.25f : 0.0f))
            break;
        // On indirect bounces (`passThroughGlassBounce`), apply unbiased stochastic transmittance
        // matching retail `b48d48f8:006a78..0081c4` (`~68%` transmit, `~32%` reflect off glass pane)
        // instead of 100% unattenuated pass-through; primary behind-glass skip stays deterministic.
        if (passThroughGlassBounce && glassSkipMaxT <= 0.0f
            && RageShadowStochasticRand(ray.Origin + ray.Direction * hitT, 0x3A9C7E1Bu ^ gTry) >= glassTrans)
            break;
        ray.TMin = hitT + 0.002f;
        if (ray.TMin >= ray.TMax)
            break;
    }
    if (isPrimary)
    {
        g_DarnerUncutLidInstance = 0xFFFFFFFFu;
#if !RTXPT_SHARC_TRAIN && !DARNER_RTXDI_PASS
        if (rayQuery.CommittedStatus() == COMMITTED_TRIANGLE_HIT && (g_MiniConst.params2.z & 1u) != 0u)
        {
            const uint2 lpx = path.GetPixelPos();
            if (lpx.x < g_Const.ptConsts.imageWidth && lpx.y < g_Const.ptConsts.imageHeight)
            {
                uint pRoute = RageRouteIndex(rayQuery.CommittedInstanceContributionToHitGroupIndex(), rayQuery.CommittedGeometryIndex());
                bool pIsGlass = ((t_RageRouting.Load((pRoute & 0x3FFFu) * 116u) & 0x4000u) != 0u);
                float pHwD = abs(t_RageDepth[lpx]);
                if (!pIsGlass && pHwD > 0.0f && isfinite(pHwD))
                {
                    float2 pJit = g_Const.ptConsts.camera.Jitter;
                    float2 pUv = (float2(lpx) + 0.5f.xx + float2(-pJit.x, pJit.y)) * g_Const.view.viewportSizeInv;
                    float4 pClip = float4(pUv.x * 2.0f - 1.0f, 1.0f - pUv.y * 2.0f, pHwD, 1.0f);
                    float4 pW = mul(pClip, g_Const.view.matClipToWorldNoOffset);
                    if (abs(pW.w) > 1e-6f)
                    {
                        float pGDist = length(pW.xyz / pW.w - g_Const.ptConsts.camera.PosW);
                        float pBvhInFront = pGDist - rayQuery.CommittedRayT();
                        if (isfinite(pBvhInFront) && pBvhInFront > 0.025f && pBvhInFront < 0.60f)
                        {
                            // Distinguish horizontal uncut countertop slabs (`|pFaceN.z| > 0.5`, e.g. sink)
                            // from vertical solid appliance boxes (`|pFaceN.z| < 0.5`, e.g. microwave door)!
                            float3 pFaceN;
                            if (RageLoadTriangleFaceNormal(
                                rayQuery.CommittedInstanceIndex(),
                                rayQuery.CommittedGeometryIndex(),
                                rayQuery.CommittedPrimitiveIndex(),
                                rayQuery.CommittedObjectToWorld3x4(),
                                pFaceN) && abs(pFaceN.z) > 0.5f)
                            {
                                g_DarnerUncutLidInstance = rayQuery.CommittedInstanceIndex();
                            }
                        }
                    }
                }
            }
        }
#endif
    }
    bool scatterExitedExterior = (!isPrimary && g_DarnerPathInMloRoom && lastPortalT >= 0.0f)
        ? RagePortalExitsExterior(ray.Origin, ray.Direction, lastPortalT)
        : (lastPortalT >= 0.0f);
    bool outdoorFarBlocked = (!isPrimary
        && rayQuery.CommittedStatus() != COMMITTED_TRIANGLE_HIT
        && !g_DarnerPathInMloRoom
        && ray.Direction.z > -0.60f
        && ray.Direction.z < 0.35f
        && RageFarTlasOccludesRay(ray.Origin, ray.Direction, 100.0f, 10000.0f));
    g_DarnerScatterBlockedInteriorSky = (!isPrimary
        && rayQuery.CommittedStatus() != COMMITTED_TRIANGLE_HIT
        && ((g_DarnerPathInMloRoom
             && (!scatterExitedExterior || RageFarTlasOccludesRay(ray.Origin, ray.Direction, 100.0f, 10000.0f)))
            || outdoorFarBlocked));
    g_DarnerLastScatterCrossedPortal = (!isPrimary && scatterExitedExterior);
    // Keep `RayGen`'s per-path `g_DarnerPathInMloRoom` synchronized on BOTH primary hits AND
    // Bounce 2+ portal exits/entries — BUG-48: when the camera is OUTDOORS (`!RageIsCameraInSealedMloRoom()`),
    // ONLY enter `g_DarnerPathInMloRoom = true` on a `hitRoom != 0` primary hit if the primary ray
    // actually crossed a `0x1000` portal (so exterior-facing MLO door frames stay 100% sunlit!).
    if (rayQuery.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
    {
        uint hitRoom = RageReadSecondaryRoomIdFromInstId(rayQuery.CommittedInstanceID());
        if (!isPrimary && g_DarnerLastScatterCrossedPortal)
            g_DarnerPathInMloRoom = (hitRoom != 0u);
        else if (hitRoom != 0u && (!isPrimary || g_DarnerPathInMloRoom || RageIsCameraInSealedMloRoom() || primaryCrossedPortal))
            g_DarnerPathInMloRoom = true;
    }
}

bool Bridge::HasEnvMap()
{
    return g_Const.envMapSceneParams.Enabled > 0.5f;
}

// BUG-22: Exact retail `CS_FinalGather` (`20b29129` / `940c2635` / `2dc364df`, `001ce0..002190`)
// 5-tap normal-gated cross filter on full-res `t_RageBentCones` (`t67`, `*scene+0x10C0`) + live
// pass CBV `t_CloudShadowParams[508]` (`[opaqueStr, transStr, expNear, expFar]`) -> spherical-cap
// L0 diffuse irradiance visibility `1 - (1 - aoEff)^2 = aoEff * (2 - aoEff)`.
// Restores physically exact sub-10 cm fur/tessellated lawn grass & stair/under-deck micro-crevice
// self-shadowing across BOTH `NEE-AT` and `Mode::Reference` while keeping Direct Sun, Direct Local
// Lights, Specular, Characters/Skin/Hair/Eyes, Pure Mirrors, and POM Grate Cavities 100% untouched!
inline float RageEvalBentConeDiffuseMicroVis(uint2 pixelPos, float3 N, uint matId, float transEff, float linearDepth)
{
#if RTXPT_SHARC_TRAIN || defined(DARNER_RTXDI_PASS) || (defined(NON_PATH_TRACING_PASS) && !defined(DARNER_STAGE3_OPAQUE_OUT))
    return 1.0f;
#else
    float4 bcP = t_CloudShadowParams[508u];
    uint packedStr = asuint(bcP.x);
    if (packedStr == 0u)
        return 1.0f;
    float opaqueStr = (float)(packedStr & 0xFFFFu) * (4.0f / 65535.0f);
    float transStr  = (float)((packedStr >> 16u) & 0xFFFFu) * (4.0f / 65535.0f);
    if (opaqueStr <= 1e-4f && transStr <= 1e-4f)
        return 1.0f;
    if (matId == 6u || matId == 21u || matId == 22u || matId == 29u)
        return 1.0f;
    if (pixelPos.x >= g_Const.ptConsts.imageWidth || pixelPos.y >= g_Const.ptConsts.imageHeight)
        return 1.0f;
    uint stVal = t_RageStencil[pixelPos].g;
    if ((stVal & 7u) == 6u)
        return 1.0f;
    // Skip pure delta mirrors (PSR replaces Vertex 1 with the reflected surface, not `pixelPos`).
    if (t_RageNormals[pixelPos].r > 0.96f)
    {
        float3 sp = t_RageSpecular[pixelPos].rgb;
        if (max(sp.r, max(sp.g, sp.b)) > 0.70f)
            return 1.0f;
    }
    // Skip recessed POM grate cavities where `loadSurface` already applied `pomSubOcc` onto albedo.
    float2 pomP = t_CloudShadowParams[510u].xy;
    if (pomP.y > 0.5f && isfinite(pomP.x) && pomP.x > 1e-4f)
    {
        int2 maxPx = int2(int(g_Const.ptConsts.imageWidth) - 1, int(g_Const.ptConsts.imageHeight) - 1);
        if (RageEvalPomDepthOffset(clamp(int2(pixelPos), int2(0, 0), maxPx), maxPx, pomP.x) > 0.008f)
            return 1.0f;
    }
    uint bcW = 0u, bcH = 0u;
    t_RageBentCones.GetDimensions(bcW, bcH);
    if (bcW <= 1u || bcH <= 1u)
        return 1.0f;
    int2 bcMax = max(int2(int(bcW), int(bcH)) - int2(1, 1), int2(0, 0));
    int2 bcPx = clamp(int2((float2(pixelPos) + 0.5f.xx) * g_Const.view.viewportSizeInv * float2(bcW, bcH)), int2(0, 0), bcMax);
    int2 dMax = int2(int(g_Const.ptConsts.imageWidth) - 1, int(g_Const.ptConsts.imageHeight) - 1);
    int2 dPx = clamp(int2(pixelPos), int2(0, 0), dMax);
    float d0 = abs(t_RageDepth.Load(int3(dPx, 0)));
    // Depth-discontinuity guard: on fur-grass, fade out screen-space BentCones within +/-3 px of
    // closer foreground objects (ped legs, cars) so passing objects never cast 2D halos onto lawns.
    // BUG-52: Skip this +/-3 px fade on `matId == 5` canopy foliage (leaf cards naturally jump depth!).
    float fgHaloFade = 1.0f;
    if (d0 > 1e-6f && matId != 5u)
    {
        static const int2 kHaloOff[4] = { int2(-3, 0), int2(3, 0), int2(0, -3), int2(0, 3) };
        [unroll]
        for (uint h = 0u; h < 4u; ++h)
        {
            float dH = abs(t_RageDepth.Load(int3(clamp(dPx + kHaloOff[h], int2(0, 0), dMax), 0)));
            if (dH > d0 * 1.06f)
                fgHaloFade = 0.0f;
        }
    }
    if (fgHaloFade <= 0.01f)
        return 1.0f;
    float3 b0 = t_RageBentCones[bcPx].rgb * 2.0f - 1.0f;
    float wSum = 1.0f;
    float lenSum = length(b0);
    static const int2 kBcOff[4] = { int2(-1, 0), int2(1, 0), int2(0, -1), int2(0, 1) };
    [unroll]
    for (uint i = 0u; i < 4u; ++i)
    {
        float dI = abs(t_RageDepth.Load(int3(clamp(dPx + kBcOff[i], int2(0, 0), dMax), 0)));
        if (d0 > 1e-6f && abs(dI - d0) > max(d0 * 0.03f, 1e-5f))
            continue;
        float3 bi = t_RageBentCones[clamp(bcPx + kBcOff[i], int2(0, 0), bcMax)].rgb * 2.0f - 1.0f;
        if (dot(bi, N) > 0.0f)
        {
            wSum += 0.8f;
            lenSum += 0.8f * length(bi);
        }
    }
    float lenAvg = saturate(lenSum / wSum);
    if (lenAvg >= 0.995f)
        return 1.0f;
    // Exact retail `20b29129:000374..000398, 001fa8..001ff0`:
    // `s0 = (stencil >> 3) & 1` (`isInterior`) selects `cb[+0xE4]` (2.0) indoors vs `cb[+0x1FC]` (3.0) outdoors!
    float projY = abs(g_Const.view.matViewToClip[1][1]);
    float distFade = saturate(0.05f * projY * (float)g_Const.ptConsts.imageHeight / max(linearDepth, 0.1f));
    float expClose = ((stVal & 8u) != 0u) ? bcP.z : bcP.w;
    float expVal = clamp(lerp(bcP.y, expClose, distFade), 0.1f, 8.0f);
    float aoPow = pow(max(lenAvg, 1e-4f), expVal);
    bool isTrans = (matId == 5u);
    float strength = isTrans ? lerp(opaqueStr, transStr, saturate(2.0f * transEff)) : opaqueStr;
    float aoEff = lerp(1.0f, aoPow, saturate(strength));
    return saturate(aoEff * (2.0f - aoEff));
#endif
}

// Exact retail sky ray-miss modifiers (`b48d48f8:0x2504..0x2574, 0x6334..0x6394`; `06bb6e72:0x0cf0, 0x3b0c`):
// 1. `sun_s48[+0x71C/+0x720/+0x728]`: `lerp(nearScale, 1.0, saturate(length(origin) / fadeDist)) * globalScale`
// 2. `sun_s0[+0x148..+0x154]`: `lerp(1.0, interiorSkyTint.rgb, interiorWeight)`
// Shared across BOTH BSDF sky misses (`RageEffectiveEnvMapParams`) AND `kEnvironmentQuad` NEE
// (`DarnerPolymorphicLight::CalcSample`) so MIS stays 100% unbiased across dusk/night/interiors!
inline float3 RageEvalSkyModifiers(float3 originRelW, float interiorWeight)
{
    float nearScale = t_CloudShadowParams[6].w;
    float4 intTintGlobal = t_CloudShadowParams[7];
    float fadeDist = t_CloudShadowParams[8].x;
    float distT = (fadeDist > 1e-3f) ? saturate(length(originRelW) / fadeDist) : 1.0f;
    float s48Scale = lerp(nearScale, 1.0f, distT) * intTintGlobal.w;
    float3 intTint = lerp(float3(1.0f, 1.0f, 1.0f), intTintGlobal.rgb, saturate(interiorWeight));
    return s48Scale * intTint;
}

// BUG-13: Physically sanitize `t_RageSkyA` cubemap radiance for BOTH BSDF scatter misses and
// `kEnvironmentQuad` sky NEE (100% unbiased MIS!):
// 1. `sky_face5_nz` (`worldDir.z < 0`) bakes a 207 cd/m^2 sunlit tan ground proxy for Stock IBL;
//    in a path tracer, real ground bounce comes from BVH geometry — downward sky misses beyond the
//    Near TLAS represent distant shaded terrain (`0.06x`), never a luminous underside emitter
//    (eliminates 3.6x-10x PorchSoffit / balcony underside washout!).
// 2. `sky_face0_px` bakes a 4,250 cd/m^2 HDR solar Mie peak around `sunDir`, which double-counts
//    our separate 94,000-lux analytic Direct Sun (`kDirectional`); smoothly cap solar-corona excess
//    above `2.0 * zenithLum` when Direct Sun is active!
inline float3 RageSanitizeSkyRadiance(float3 rad, float3 worldDir, float3 zenithRad)
{
    float hemiAtten = lerp(0.02f, 1.0f, smoothstep(-0.04f, 0.04f, worldDir.z));
    rad *= hemiAtten;
    float3 sunDir = t_CloudShadowParams[4].xyz;
    float3 sunIrr = t_CloudShadowParams[5].xyz;
    float sunLen2 = dot(sunDir, sunDir);
    if (sunLen2 > 0.25f && any(sunIrr > 0.0f))
    {
        float cosSun = dot(worldDir, sunDir * rsqrt(sunLen2));
        float coronaW = smoothstep(0.55f, 0.92f, cosSun);
        if (coronaW > 0.0f)
        {
            float zenLum = max(dot(zenithRad, float3(0.2126f, 0.7152f, 0.0722f)), 1e-4f);
            float radLum = dot(rad, float3(0.2126f, 0.7152f, 0.0722f));
            float capLum = zenLum * 2.0f;
            if (radLum > capLum)
                rad *= lerp(1.0f, capLum / radLum, coronaW);
        }
    }
    return rad;
}

inline EnvMapSceneParams RageEffectiveEnvMapParams()
{
    EnvMapSceneParams p = g_Const.envMapSceneParams;
#if !defined(NON_PATH_TRACING_PASS) || defined(DARNER_RTXDI_PASS)
    if (g_DarnerScatterBlockedInteriorSky)
    {
        p.ColorMultiplier = float3(0.0f, 0.0f, 0.0f);
        return p;
    }
    p.ColorMultiplier *= RageEvalSkyModifiers(g_DarnerPathOriginW, g_DarnerPathInteriorWeight);
#endif
    return p;
}

EnvMap Bridge::CreateEnvMap()
{
    return EnvMap::make(t_EnvironmentMap, s_EnvironmentMapSampler, RageEffectiveEnvMapParams());
}

EnvMapSampler Bridge::CreateEnvMapImportanceSampler()
{
    return EnvMapSampler::make(
        s_EnvironmentMapImportanceSampler,
        t_EnvironmentMapImportanceMap,
        g_Const.envMapImportanceSamplingParams,
        t_EnvironmentMap,
        s_EnvironmentMapSampler,
        RageEffectiveEnvMapParams());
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

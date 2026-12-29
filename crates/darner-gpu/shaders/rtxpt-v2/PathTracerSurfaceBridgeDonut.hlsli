// RTXPT v2 Clean Surface Bridge Override (`PathTracerSurfaceBridgeDonut.hlsli`).
// Implements `Bridge::loadSurface` and `Bridge::ExportSurface` for unmodified `RTXPT-v2`.
// - Primary vertex (`pathVertexIndex == 1`, when `useGBufferPrimary` is set and depth agrees):
//   reads GTA VI's high-resolution G-buffer via `RageMaterial.hlsli` (Single Source of Truth).
// - Secondary bounces & BVH-only hits: decodes GTA VI `t_RageRouting` diffuse texture + geometric
//   normal from `t_RtPositionsPool` cleanly with zero per-scene or per-material clamping hacks.
// - Optional 1-pixel GPU forensic probe (`u_ProbeBuffer`) when `flags & 2` is set.

#ifndef __PATH_TRACER_SURFACE_BRIDGE_DONUT_HLSLI__
#define __PATH_TRACER_SURFACE_BRIDGE_DONUT_HLSLI__

#include "PathTracer/Config.h"
#include "PathTracerSurfaceBridge.hlsli"
#include "PathTracerBridgeDonut.hlsli"
#include "Misc/GBufferHelpers.hlsli"
#include "RageMaterial.hlsli"

// Reconstruct world-space position from an arbitrary reverse-Z hardware depth at `pixelPos`.
inline bool RageReconstructDepthPosW(uint2 pixelPos, float hwDepth, out float3 outPosW, out float outDist)
{
    outPosW = float3(0.0f, 0.0f, 0.0f);
    outDist = 0.0f;
    if (!(hwDepth > 0.0f) || !isfinite(hwDepth))
        return false;
    // Match `ComputeNonNormalizedRayDirPinhole` (`PathTracerHelpers.hlsli:78`): GTA VI rasterized
    // depth buffers with the jittered projection, so apply `(-Jitter.x, +Jitter.y)` before
    // unprojecting with `matClipToWorldNoOffset`.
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

// Reconstruct world-space position from GTA VI reverse-Z primary hardware depth at `pixelPos`.
inline bool RageReconstructGBufferPosW(uint2 pixelPos, out float3 outPosW, out float outDist)
{
    return RageReconstructDepthPosW(pixelPos, abs(t_RageDepth[pixelPos]), outPosW, outDist);
}

PathTracer::Surface Bridge::loadSurface(
    const uint instanceIndex,
    const uint geometryIndex,
    const uint triangleIndex,
    const float2 barycentrics,
    const float3 rayDir,
    const RayCone rayCone,
    const int pathVertexIndex,
    const uint2 pixelPos,
    DebugContext debug)
{
    const float3 V = -rayDir;
    const float hitT = RayTCurrent();
    float3 posW = WorldRayOrigin() + rayDir * hitT;
    const bool frontFacing = (HitKind() == HIT_KIND_TRIANGLE_FRONT_FACE);

    const uint instContrib = t_RageInstances.Load(instanceIndex * 64u + 52u);
    const uint routeIdx = RageRouteIndex(instContrib, geometryIndex);
    const uint routeBase = routeIdx * 116u;
    const uint flags = g_MiniConst.params2.z;
    const bool useGBufferPrimary = (flags & 1u) != 0u;
    const bool enableProbe = (flags & 2u) != 0u;
    const bool enableMatAudit = (flags & 32u) != 0u;
    const bool hasGlassLayer = (flags & 128u) != 0u;
    const bool hasGlassTrans = (flags & 256u) != 0u;
    // Always reset Vertex-1 BentCones diffuse micro-visibility, vertex index, hair indirect state, Glints & Sun WRS cache.
    g_DarnerV1BentConeDiffVis = 1.0f;
    g_DarnerCurVertexIndex = (uint)pathVertexIndex;
    g_DarnerCurHairSsVis = 1.0f;
    g_DarnerCurHairWetCoat = 0.0f;
    g_DarnerCachedSunBlock = 0u;
#if !RTXPT_SHARC_TRAIN && !defined(DARNER_RTXDI_PASS) && !defined(NON_PATH_TRACING_PASS)
    g_DarnerGlintActive = false;
#endif

    // Under Arch 2A (`PT_DENOISING_LAYERS_FILL`), forward glass & water run natively in Stages 5-6
    // (`hasGlassLayer` bit 7 is never set on Stage-3 opaque). Keep primary G-buffer decode 100% intact
    // (because `FirstHitFromVBuffer` invokes `rtxpt_fill_chs` for Vertex 1!), while stripping dead
    // Arch-1 primary glass slab + `isGlassTransmitted` + Arch-1 analytic sea plane from `fill_chs`.
#if PATH_TRACER_MODE != PT_DENOISING_LAYERS_FILL
    // Native Transparent Glass Tracing in unmodified RTXPT:
    // GTA VI renders forward RT-reflective glass (car windshields, side windows, sliding glass doors,
    // red/amber taillight lenses, side reflectors) after the opaque G-buffer into `t_RageGlassLayer`
    // (24-bit Oct24 normal + 5-bit roughness + reverse-Z glass depth) and dual-source `t_RageGlassTrans`
    // (exact Beer-Lambert spectral transmittance `mrt1.rgb`). Presenting a thin-surface dielectric
    // `StandardBSDF` directly at `glassPosW` lets unmodified RTXPT's 3-layer `DenoisingLayers` split
    // Layer 1 (3D Fresnel mirror/GGX reflection) + Layer 2 (Beer-Lambert spectral transmission into
    // the 3D car interior / room / taillight reflector) natively with zero screen-space hacks!
    if (pathVertexIndex == 1 && useGBufferPrimary && hasGlassLayer
        && pixelPos.x < g_Const.ptConsts.imageWidth && pixelPos.y < g_Const.ptConsts.imageHeight)
    {
        uint2 gl = t_RageGlassLayer[pixelPos];
        float glassDepth = asfloat(gl.y);
        float hwDepth = t_RageDepth[pixelPos];
        if ((gl.x & 0xFFFFFFu) != 0u && glassDepth > 0.0f && isfinite(glassDepth)
            && (!(hwDepth > 0.0f) || glassDepth >= hwDepth * 0.995f))
        {
            // BUG-21: Never replace a coplanar opaque pure metallic mirror (e.g. `ch1-sarc0010`
            // oval bathroom mirror!) with 96%-transmissive thin glass on Arch-1 fallback!
            bool coplanarPureMirror = false;
            if (hwDepth > 0.0f && abs(glassDepth - hwDepth) <= hwDepth * 0.004f)
            {
                float4 mg1 = t_RageNormals[pixelPos];
                float4 mg2 = t_RageSpecular[pixelPos];
                coplanarPureMirror = (mg1.r >= 0.985f && mg2.r > 0.85f && mg2.g > 0.85f && mg2.b > 0.85f);
            }
            float3 glassPosW;
            float glassDist;
            if (!coplanarPureMirror && RageReconstructDepthPosW(pixelPos, glassDepth, glassPosW, glassDist))
            {
                float3 glassN = RageDecodeGlassOct24(gl.x & 0xFFFFFFu);
                if (dot(glassN, V) < 0.0f)
                    glassN = -glassN;
                float gRough = float((gl.x >> 24u) & 31u) * (1.0f / 31.0f);
                float3 glassTrans = float3(0.88f, 0.91f, 0.90f);
                if (hasGlassTrans)
                {
                    float4 gt4 = t_RageGlassTrans[pixelPos];
                    if (gt4.a > 0.5f && all(isfinite(gt4.rgb)))
                        glassTrans = clamp(gt4.rgb, 0.015f.xxx, 0.98f.xxx);
                }
                float maxT = max(glassTrans.r, max(glassTrans.g, glassTrans.b));
                float minT = min(glassTrans.r, min(glassTrans.g, glassTrans.b));
                float satT = maxT - minT;
                // Smooth architectural/automotive glass (`gRough < 0.10`) AND achromatic clear thin-walled
                // glassware/bottles (`maxT > 0.45 && satT < 0.12 && gRough < 0.42`, sharp background visibility
                // in Stock) use thin-surface delta transmission (`effRough = 0.0`).
                // Colored/frosted rough lenses (red/amber vehicle taillights & side-markers, frosted jars)
                // preserve their true outer GGX roughness sheen (`effRough = clamp(gRough, 0.06, 0.65)`).
                // ALL `t_RageGlassLayer` surfaces are thin front-face shells over opaque interiors (no exit
                // glass->air interface), so `isThinSurface` is always `true` (avoiding unmatched `1/n^2 = 0.444x`
                // solid-volume refraction loss and TIR dark traps).
                bool isClearGlassware = (maxT > 0.45f) && (satT < 0.12f);
                bool isDeltaGlass = (gRough < 0.10f) || (isClearGlassware && gRough < 0.42f);
                bool isThinGlass = true;
                float effRough = isDeltaGlass ? 0.0f : clamp(gRough, 0.06f, 0.65f);

                // Unmodified `BxDF.hlsli:1012` sets `F = 0` on `isThinSurface` delta transmission while
                // evaluating true `eta = 1/1.5` Fresnel `F` on delta reflection; attenuate delta `transAlbedo`
                // by `(1 - F)` for exact `R + T <= 1` energy conservation. Non-delta `!isThinSurface` glass
                // already applies exact `IOR = 1.5` dielectric `(1 - F)` inside `BxDF.hlsli:437,517`.
                float nDotV = max(dot(glassN, V), 0.001f);
                float fGlass = 0.04f + 0.96f * pow(saturate(1.0f - nDotV), 5.0f);

                // When the background behind this glass pane is GTA VI's live ocean/water surface,
                // pure 4K volumetric-cloud sky (`hwDepth == 0`), or distant beyond-Near-TLAS geometry
                // (`bgDist > 220 m`, e.g. far islands/bridges), do NOT trace a transmitted ray into
                // Near-only `SceneBVH` (which misses far islands and replaces water/clouds with a fake
                // mirror or low-res cubemap). Instead set `transAlbedo = 0` so unmodified RTXPT traces
                // ONLY the 3D Fresnel interior/world glass reflection (`F_glass * L_refl`) cleanly into
                // `u_OutputColor[px]`, and `V2SkyHandoff.hlsl` composites the exact unified water /
                // 4K-cloud / distant-island (`t_AerialTrans2D`) radiance behind the glass!
                bool glassOverExternalBg = false;
                if (!(hwDepth > 0.0f) || !isfinite(hwDepth))
                {
                    glassOverExternalBg = true;
                }
                else
                {
                    if ((flags & 4u) != 0u)
                    {
                        float4 wSamp = t_RageWater[pixelPos];
                        float wD = t_RageWaterDepth[pixelPos];
                        uint wA = (uint)round(saturate(wSamp.a) * 255.0f);
                        if (any(wSamp.rgb > 0.0f) && (wA & 0xC0u) != 0u
                            && wD > 0.0f && isfinite(wD)
                            && wD >= hwDepth * 0.999f
                            && glassDepth >= wD * 0.999f)
                        {
                            glassOverExternalBg = true;
                        }
                    }
                    if (!glassOverExternalBg)
                    {
                        float3 bgPosW;
                        float bgDist;
                        if (RageReconstructDepthPosW(pixelPos, hwDepth, bgPosW, bgDist) && bgDist > 220.0f)
                        {
                            glassOverExternalBg = true;
                        }
                    }
                }
                float3 transAlbedo = glassOverExternalBg
                    ? float3(0.0f, 0.0f, 0.0f)
                    : (isDeltaGlass ? (glassTrans * saturate(1.0f - fGlass)) : glassTrans);

                ShadingData gsd = ShadingData::make();
                // Push primary glass surface slightly along `V` (toward the camera, guaranteed in open air)
                // rather than `glassN` so curved glass resting on floors (`glassN.z < 0`, e.g. nightstand jar)
                // never pushes below the carpet plane into outdoor daylight sky!
                float glassOutPush = clamp(glassDist * 0.001f, 0.002f, 0.006f);
                gsd.posW = glassPosW + V * glassOutPush;
                gsd.toPrevPosW = float3(0.0f, 0.0f, 0.0f);
                gsd.V = V;
                gsd.frontFacing = true;
                gsd.faceNCorrected = glassN;
                gsd.N = glassN;
                gsd.SetGeometryNormalAndShadowTerminatorK(glassN, 0.0f);
                gsd.SetTangentW(float4(perp_stark(glassN), 1.0f));
                gsd.AdjustShadingNormalAndComputeTangentSpace(true, true);

                float posErr = max(max(abs(glassPosW.x), max(abs(glassPosW.y), abs(glassPosW.z))), 4.0f);
                gsd.SetMaterialIDAndPosErrorScale(routeIdx & 0xFFFFu, posErr);
                gsd.shadingFlags = ShadingFlags::make();
                gsd.shadingFlags.setThinSurface(isThinGlass);
                gsd.shadingFlags.setNestedPriority(1u);
                gsd.shadingFlags.setActiveLobes((uint)LobeType::All);
                // `deltaLobes[0] = deltaTransmission` (`P1 = 1`), `deltaLobes[1] = deltaReflection` (`P1 = 2`).
                // Heavily smoked automotive glass (`max(T) < 0.22`) favors the crisp reflection layer as
                // dominant; clear/tinted glass & taillight lenses favor transmission through to the 3D interior.
                gsd.shadingFlags.setPSDDominantDeltaLobeP1((glassOverExternalBg || maxT < 0.22f) ? 2u : 1u);
                gsd.SetIoR(1.0f, (lpfloat)1.5f);

                StandardBSDFData gdata = StandardBSDFData::make(
                    (lpfloat3)float3(0.0f, 0.0f, 0.0f),
                    (lpfloat3)float3(0.04f, 0.04f, 0.04f),
                    (lpfloat)effRough,
                    (lpfloat)0.0f,
                    (lpfloat3)transAlbedo,
                    (lpfloat)0.0f,
                    (lpfloat)1.0f);
#ifndef DARNER_ENABLE_FORENSIC_PROBE
#define DARNER_ENABLE_FORENSIC_PROBE 0
#endif

                StandardBSDF gbsdf = StandardBSDF::make(gdata);
#if DARNER_ENABLE_FORENSIC_PROBE
                if (enableProbe && pixelPos.x == g_MiniConst.params1.z && pixelPos.y == g_MiniConst.params1.w)
                {
                    float reflHitT = -1.0f;
                    uint reflRoute = 0u, reflWord0 = 0u, reflRflags = 0u, reflInstId = 0u, reflMisc = 0u;
                    RayDesc rray;
                    rray.Origin = gsd.posW;
                    rray.Direction = reflect(rayDir, glassN);
                    rray.TMin = 0.045f;
                    rray.TMax = 200.0f;
#if DARNER_DXR12_OMM
                    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> rq2;
#else
                    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> rq2;
#endif
                    rq2.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xDFu, rray);
                    while (rq2.Proceed())
                    {
                        if (rq2.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
                        {
                            if (RageAlphaTest(rq2.CandidateInstanceID(), rq2.CandidateInstanceContributionToHitGroupIndex(), rq2.CandidateGeometryIndex(), rq2.CandidatePrimitiveIndex(), rq2.CandidateTriangleBarycentrics(), 0.25f, false))
                                rq2.CommitNonOpaqueTriangleHit();
                        }
                    }
                    if (rq2.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
                    {
                        reflHitT = rq2.CommittedRayT();
                        reflInstId = rq2.CommittedInstanceID();
                        reflRoute = RageRouteIndex(rq2.CommittedInstanceContributionToHitGroupIndex(), rq2.CommittedGeometryIndex());
                        reflWord0 = t_RageRouting.Load(reflRoute * 116u + 0u);
                        reflRflags = t_RageRouting.Load(reflRoute * 116u + 4u);
                        uint rInst = rq2.CommittedInstanceIndex();
                        uint rMask = (t_RageInstances.Load(rInst * 64u + 48u) >> 24u) & 0xFFu;
                        reflMisc = (rq2.CommittedTriangleFrontFace() ? 1u : 0u) | (rMask << 16u);
                    }
                    u_ProbeBuffer.Store4(0u,   asuint(float4(gsd.posW, hitT)));
                    u_ProbeBuffer.Store4(16u,  asuint(float4(glassTrans, effRough)));
                    u_ProbeBuffer.Store4(32u,  asuint(float4(transAlbedo, fGlass)));
                    u_ProbeBuffer.Store4(48u,  asuint(float4(glassN, glassDist)));
                    u_ProbeBuffer.Store4(64u,  asuint(float4(rray.Direction, gRough)));
                    u_ProbeBuffer.Store4(80u,  asuint(float4(0.0f, 0.0f, reflHitT, 2.0f)));
                    u_ProbeBuffer.Store4(96u,  uint4(99u, routeIdx, t_RageRouting.Load(routeBase + 0u), instanceIndex));
                    u_ProbeBuffer.Store4(112u, uint4((t_RageInstances.Load(instanceIndex * 64u + 48u) >> 24u) & 0xFFu, HitKind(), asuint(glassDepth), asuint(hwDepth)));
                    u_ProbeBuffer.Store4(128u, uint4(asuint(reflHitT), reflInstId, reflRoute, reflRflags));
                    u_ProbeBuffer.Store4(144u, uint4(reflWord0, reflMisc, 0u, 0u));
                }
#endif
                return PathTracer::Surface::make(gsd, gbsdf, NEEAT_INVALID_LIGHT_INDEX, NEEAT_INVALID_LIGHT_INDEX);
            }
        }
    }
#endif // PATH_TRACER_MODE != PT_DENOISING_LAYERS_FILL

    // Deferred triangle vertex/normal fetch: skipped completely on `hasGlassLayer` early returns
    // AND on depth-snapped primary G-buffer hits (which overwrite `posW` & `faceN` directly).
    float3 triW0 = posW, triW1 = posW, triW2 = posW;
    float3 faceN = V;
    g_DarnerUncutLidInstance = 0xFFFFFFFFu;
    g_DarnerInsideSealedBox = false;
    bool hasTriVerts = false;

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

    bool usedGBuffer = false;
    float gbufDist = 0.0f;
    bool isGlassTransmitted = false;
    float glassFrontDist = 0.0f;
    bool hitAnalyticWater = false;
    const bool hasWaterTex = (flags & 4u) != 0u;
    const bool hasAnalyticOcean = (flags & 2052u) != 0u; // bit 2 (live water tex) or bit 11 (above sea level)
    const float waterZRel = asfloat(g_MiniConst.params3.x);
    const float3 rayOrigW = WorldRayOrigin();

#if PATH_TRACER_MODE != PT_DENOISING_LAYERS_FILL
    if (pathVertexIndex == 2 && useGBufferPrimary && hasGlassLayer
        && pixelPos.x < g_Const.ptConsts.imageWidth && pixelPos.y < g_Const.ptConsts.imageHeight)
    {
        uint2 gl2 = t_RageGlassLayer[pixelPos];
        float gd2 = asfloat(gl2.y);
        float hd2 = t_RageDepth[pixelPos];
        if ((gl2.x & 0xFFFFFFu) != 0u && gd2 > 0.0f && isfinite(gd2)
            && hd2 > 0.0f && isfinite(hd2) && gd2 >= hd2 * 0.995f)
        {
            // Exact glass transmission hemisphere test (`dot(rayDir, glassN) < 0.0`): only rays passing
            // THROUGH the glass resolve the LOD0 raster G-buffer at `hwDepth`, never grazing reflections!
            Ray camR = Bridge::computeCameraRay(pixelPos);
            float3 glassN2 = RageDecodeGlassOct24(gl2.x & 0xFFFFFFu);
            if (dot(glassN2, -camR.dir) < 0.0f)
                glassN2 = -glassN2;
            if (dot(rayDir, glassN2) < 0.0f)
            {
                float3 glPosW;
                if (RageReconstructDepthPosW(pixelPos, gd2, glPosW, glassFrontDist))
                    isGlassTransmitted = true;
            }
        }
    }

    // Fallback analytic sea plane ONLY when GTA VI culled `t_RageWater` indoors (no live water
    // surface behind glass) and a primary/transmitted ray dives below sea level onto dry seabed.
    // Live water behind glass is handled natively via `glassOverExternalBg` -> `V2SkyHandoff.hlsl`
    // (100% exact native GTA VI water SSS/transmission/caustics + `V2WaterReflCS`, zero fake mirror!).
    // Under Arch 2A Stage 3 (`(miniFlags & 131072u) != 0`), water has not been drawn yet so
    // `hasWaterTex == false`; NEVER replace underwater seabed with an analytic sky mirror at Stage 3
    // because Stage 5+ `cad2edef5ecea3ba` reads our path-traced seabed from `primary_color` (`t424`)!
    const bool isStage3Opaque = (g_MiniConst.params2.z & 131072u) != 0u;
    if (!isStage3Opaque && (pathVertexIndex == 1 || isGlassTransmitted) && useGBufferPrimary && hasAnalyticOcean
        && pixelPos.x < g_Const.ptConsts.imageWidth && pixelPos.y < g_Const.ptConsts.imageHeight)
    {
        if (!hasWaterTex && rayOrigW.z > waterZRel + 0.02f && rayDir.z < -1e-4f)
        {
            float3 gTestPos;
            float gTestDist;
            bool gBelowSea = RageReconstructGBufferPosW(pixelPos, gTestPos, gTestDist)
                && (gTestPos.z < waterZRel - (isGlassTransmitted ? 0.02f : 0.15f));
            if (gBelowSea)
            {
                float tWater = (waterZRel - rayOrigW.z) / rayDir.z;
                float minT = isGlassTransmitted ? 0.05f : 3.0f;
                if (tWater > minT && (!isGlassTransmitted ? (tWater < gTestDist) : (glassFrontDist + tWater < gTestDist)))
                {
                    posW = rayOrigW + rayDir * tWater;
                    float2 wxy = posW.xy + asfloat(g_MiniConst.params3.yz);
                    float distFade = saturate(1.0f - tWater * 0.00035f);
                    float3 waveN = RageEvalAnalyticWaterNormal(wxy, asfloat(g_MiniConst.params3.w), distFade);
                    float nDotVw = saturate(dot(V, waveN));
                    float fw = 1.0f - nDotVw;
                    float fw2 = fw * fw;
                    float fWater = 0.02f + 0.98f * (fw2 * fw2 * fw);
                    float3 liveOceanAmb = Bridge::HasEnvMap()
                        ? Bridge::CreateEnvMap().Eval(float3(rayDir.xy, -max(abs(rayDir.z), 0.15f)), 3.0f)
                        : float3(0.0f, 0.0f, 0.0f);
                    faceN = float3(0.0f, 0.0f, 1.0f);
                    mat.normalW = waveN;
                    mat.diffuse = float3(0.0f, 0.0f, 0.0f);
                    mat.transmissionColor = float3(0.0f, 0.0f, 0.0f);
                    mat.specularF0 = float3(0.02f, 0.02f, 0.02f);
                    mat.roughness = 0.0f;
                    mat.metallic = 0.0f;
                    mat.translucency = 0.0f;
                    mat.emissive = liveOceanAmb * (1.0f - fWater);
                    hitAnalyticWater = true;
                    usedGBuffer = true;
                }
            }
        }
    }
#endif // PATH_TRACER_MODE != PT_DENOISING_LAYERS_FILL

    if (!hitAnalyticWater && (pathVertexIndex == 1 || isGlassTransmitted) && useGBufferPrimary
        && pixelPos.x < g_Const.ptConsts.imageWidth && pixelPos.y < g_Const.ptConsts.imageHeight)
    {
        float3 gbufPosW;
        if (RageReconstructGBufferPosW(pixelPos, gbufPosW, gbufDist))
        {
            mat = RageDecodeGBufferMaterial(
                t_RageAlbedo[pixelPos],
                t_RageNormals[pixelPos],
                t_RageSpecular[pixelPos],
                t_RageExtra3[pixelPos],
                t_RageExtra4[pixelPos],
                V,
                t_RageWetness[pixelPos]);
            if (mat.darnerMatClass == DARNER_BSDF_CLASS_HAIR)
            {
                // BUG-68 + BUG-62 (exact retail `a944b2f7:@000CB0..@000FD0` & `8be3f98f`):
                // Keep RAW `hairAO` in `mat.darnerAux` for `evalHairDirect4Lut` (`scatterDensity`),
                // while passing 16-tap `ssHairVis` & `GBuffer5` `wetCoat` into `evalHairIndirect`!
                g_DarnerCurHairSsVis = RageEvalSsHairVis(pixelPos);
                float4 hw5 = t_RageWetness[pixelPos];
                bool hasHw = any(hw5.rgb > 1e-4f) || (hw5.a > 1e-4f && hw5.a < 0.998f);
                g_DarnerCurHairWetCoat = hasHw ? saturate((1.0f - saturate(hw5.a)) * (255.0f / 128.5f)) : 0.0f;
            }
            usedGBuffer = true;
            // Snap handling between LOD0 raster G-buffer (`gbufDist`) and `SceneBVH` (`hitT`):
            // - When `SceneBVH` is BEHIND the LOD0 surface (`hitT > gbufDist + tol`), or much closer
            //   (`gbufDist - hitT > 0.35 m`, e.g. different object), or behind thin glass:
            //   snap cleanly to `gbufPosW` outside the BVH.
            // - CRITICAL: When a detailed LOD0 recess/fold (bedspread fold, nostril, cloth crease, or
            //   inner dithered hair strand) sits slightly BEHIND its own coarser BVH proxy (`tol < gbufDist - hitT <= 0.35 m`),
            //   NEVER push `posW` backward into the interior of the coarse BVH shell (which traps every GI & shadow
            //   ray against the shell's own back-faces!). Keep `posW` on the outer BVH hit while using
            //   the exact LOD0 G-buffer material and shading normal (`mat`).
            float tol = max(0.015f, 0.004f * gbufDist);
            float bvhInFront = gbufDist - hitT;
            bool glassOverwroteDepth = isGlassTransmitted && (gbufDist <= glassFrontDist + 0.015f);
            bool recessedInsideCoarseBvh = false;
            bool bvhHitIsGlass = ((t_RageRouting.Load((routeIdx & 0x3FFFu) * 116u) & 0x4000u) != 0u);
            // Tighten coarse-BVH micro-fold containment to true 2.5 cm cloth/quilt folds (`<= 0.025 m`)
            // and NEVER trigger behind transparent glass (`word0 & 0x4000`): deeper recessed sinks/tubs
            // and microwave cavities stay at their true 3D depth and escape uncut lids via back-face cull!
            if (!isGlassTransmitted && !bvhHitIsGlass && (bvhInFront > tol) && (bvhInFront <= 0.025f) && frontFacing)
            {
                // Exact multi-layer containment test (handles nested/overlapping bed quilts, sheets,
                // and mattresses with zero magic distance thresholds):
                // Trace a short ray BACKWARD from `gbufPosW + V * 4 mm` toward the camera (`+V`)
                // stopping at `hitPos` (`TMax = bvhInFront - 8 mm`) with NO face culling:
                // - If the nearest hit faces `gbufPosW` (`CommittedTriangleFrontFace() == true`),
                //   `gbufPosW` lies in OPEN AIR behind a foreground silhouette/overhang (e.g.
                //   recessed footboard behind mattress, railing, doorframe) -> snap to `gbufPosW`.
                // - If the nearest hit is an INSIDE back-face (`CommittedTriangleFrontFace() == false`)
                //   or no triangle lies between `gbufPosW` and the front-face `hitT`, then `gbufPosW`
                //   is geometrically sealed INSIDE the coarse BVH volume -> stay outside on `hitPos`.
                bool inOpenAir = false;
                if (bvhInFront > 0.014f)
                {
                    RayDesc backRay;
                    backRay.Origin = gbufPosW + V * 0.004f;
                    backRay.Direction = V;
                    backRay.TMin = 0.0f;
                    backRay.TMax = bvhInFront - 0.008f;
                    // Solid coarse-shell containment test (`FORCE_OPAQUE` eliminates a redundant inlined
                    // `RageAlphaTest` + VB/IB/texture-decode copy from `rtxpt_fill_chs` & `rtxpt_build_layers_chs`).
#if DARNER_DXR12_OMM
                    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_FORCE_OPAQUE, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> backQ;
#else
                    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_FORCE_OPAQUE> backQ;
#endif
                    backQ.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xDFu, backRay);
                    backQ.Proceed();
                    inOpenAir = (backQ.CommittedStatus() == COMMITTED_TRIANGLE_HIT) && backQ.CommittedTriangleFrontFace();
                }
                if (!inOpenAir)
                {
                    recessedInsideCoarseBvh = true;
                    hasTriVerts = RageLoadTriangleVerticesW(instanceIndex, geometryIndex, triangleIndex, ObjectToWorld3x4(), triW0, triW1, triW2, faceN);
                    if (hasTriVerts && dot(faceN, V) < 0.0f)
                        faceN = -faceN;
                }
            }
            bool depthSnapped = (isGlassTransmitted && !glassOverwroteDepth) || (!isGlassTransmitted && ((hitT - gbufDist) > tol || (bvhInFront > tol && !recessedInsideCoarseBvh)));
            if (pathVertexIndex == 1 && !isGlassTransmitted && !bvhHitIsGlass && depthSnapped
                && bvhInFront > 0.025f && bvhInFront < 0.60f)
            {
                float3 pHitFaceN;
                if (RageLoadTriangleFaceNormal(instanceIndex, geometryIndex, triangleIndex, ObjectToWorld3x4(), pHitFaceN))
                {
                    if (abs(pHitFaceN.z) > 0.5f)
                        g_DarnerUncutLidInstance = instanceIndex;
                    else
                        g_DarnerInsideSealedBox = true;
                }
            }
            if (depthSnapped)
            {
                // Push snapped primary G-buffer surfaces slightly toward the camera (`V`, guaranteed in open
                // air on the visible side of floors/walls) rather than along `mat.normalW`, so thin props
                // resting on carpets/floors with downward-pointing undersides (`normal.z < -0.5`, e.g. power
                // cords, flip-flops, jar bases) never push down through the floor into outdoor daylight!
                float snapPush = (dot(mat.normalW, V) < 0.25f)
                    ? clamp(gbufDist * 0.0015f, 0.008f, 0.025f)
                    : clamp(gbufDist * 0.0006f, 0.004f, 0.05f);
                float3 pushDir = V;
                if (isGlassTransmitted)
                {
                    // Thin sealed optical housings (car taillights, caged glass lamps: `< 12 cm` behind lens
                    // whose transmitted ray stopped inside the housing rather than reaching the far wall):
                    // clear the outer BVH shell lip so direct sun & sky illuminate the internal reflector.
                    float cavityGap = max(0.0f, gbufDist - glassFrontDist);
                    if (cavityGap < 0.12f && (glassFrontDist + hitT) < gbufDist - 0.015f)
                    {
                        snapPush = clamp(cavityGap + 0.010f, 0.010f, 0.10f);
                        pushDir = V;
                    }
                }
                posW = gbufPosW + pushDir * snapPush;
                // Never point `sd.faceNCorrected` steeply downward into a supporting floor (`n.z < -0.5`,
                // e.g. resting glass jar base), or `sd.ComputeNewRayOrigin(true)` shifts the ray origin
                // beneath the floor mesh into the outdoor sky cubemap!
                // On hair (`matId == 6`), ALWAYS use GTA VI's smooth macro `hairHeadNormalW` (`Extra4.ba`)
                // as `faceN` so 2x2 dithered hair strands share one consistent ray-origin bias & hemisphere.
                float3 snapN = (mat.matId == 6u) ? mat.hairHeadNormalW : mat.normalW;
                faceN = (snapN.z < -0.5f) ? normalize(lerp(snapN, V, 0.85f)) : snapN;
            }
            else if (glassOverwroteDepth)
            {
                // Forward `depth_write: true` glass (e.g. clear glass bottles) overwrote `t_RageDepth` with
                // the glass's own front depth while `t_RageAlbedo` still holds the opaque wall behind it;
                // keep the true ray-traced `posW` on the wall behind the glass instead of snapping back onto the bottle!
                posW = posW + V * 0.004f;
                faceN = (mat.matId == 6u) ? mat.hairHeadNormalW : mat.normalW;
            }
            else if (recessedInsideCoarseBvh)
            {
                // Keep `posW` strictly OUTSIDE the coarse BVH shell on the camera side (never pushing
                // downward along a grazing underside face!) so visibility/bounce rays never trap inside
                // the coarse proxy box or punch through supporting floors, while setting `faceN = mat.normalW`
                // so unmodified RTXPT's BSDF/NEE hemisphere check does not hard-cull valid light across
                // curved LOD0 quilt/pillow folds!
                float3 outDir = (hasTriVerts && dot(faceN, V) > 0.08f && faceN.z > -0.5f) ? normalize(faceN + V * 0.35f) : V;
                float recessPush = clamp(gbufDist * 0.0018f, 0.008f, 0.028f);
                posW = posW + outDir * recessPush;
                faceN = (mat.matId == 6u) ? mat.hairHeadNormalW : mat.normalW;
                depthSnapped = true;
            }
            else
            {
                hasTriVerts = RageLoadTriangleVerticesW(instanceIndex, geometryIndex, triangleIndex, ObjectToWorld3x4(), triW0, triW1, triW2, faceN);
                if (hasTriVerts && dot(faceN, V) < 0.0f)
                    faceN = -faceN;
                // Continuous curved-surface normal-mismatch lift (matches GTA VI `07c93bfb77fecebb:1816-1855`):
                // Zero lift on flat walls/floors (`nAgree >= 0.98`), smoothly ramping up to `~1-2.5 cm` on
                // curved LOD0 geometry (bedspread quilts, pillows, character arms/shoulders/cheeks) whose smooth
                // G-buffer normal diverges from the coarser faceted BVH triangle — eliminating sharp polygon-edge
                // self-shadowing with zero binary cliff!
                bool isCurvedSkin = (mat.matId == 29u);
                bool isStrandHair = (mat.matId == 6u);
                float3 smoothRefN = isStrandHair ? mat.hairHeadNormalW : mat.normalW;
                float mismatch = hasTriVerts ? (1.0f - saturate(dot(smoothRefN, faceN))) : 0.0f;
                // BUG-28 + BUG-33: Keep hard-surface close furniture/prop lifts compact (`2.5-12 mm`
                // within 6 m) so slatted wooden chairs & small architectural crevices aren't pushed out
                // of 1.5 cm gaps, while excluding Ped stencil (`(st & 3) == 1`, e.g. silver necklaces/
                // watches/buckles) and curved skin (`matId == 29`) so thin ped accessories don't self-hit chest!
                bool isPedStencil = ((t_RageStencil[pixelPos].g & 3u) == 1u);
                bool isPedMetallicAcc = isPedStencil && !isCurvedSkin && !isStrandHair && (mat.metallic > 0.5f);
                bool closeHardProp = !isCurvedSkin && !isStrandHair && !isPedStencil && (gbufDist < 6.0f);
                float minViewMargin = (min(dot(smoothRefN, V), hasTriVerts ? dot(faceN, V) : 1.0f) < 0.25f)
                    ? (closeHardProp
                        ? clamp(gbufDist * 0.0008f, 0.0025f, 0.012f)
                        : (isCurvedSkin ? clamp(gbufDist * 0.0012f, 0.004f, 0.014f) : clamp(gbufDist * 0.0015f, 0.008f, 0.022f)))
                    : (isPedMetallicAcc ? clamp(gbufDist * 0.0012f, 0.003f, 0.0055f) : 0.0f);
                float mismatchThresh = isCurvedSkin ? 0.008f : 0.02f;
                if (isStrandHair)
                {
                    // Exact GTA VI `002e93a6` hair origin handling: tiny 2-4 mm lift along smooth macro `N_head`
                    // (NOT a 2.8 cm blind-zone lift that destroys beard/eyebrow/curl self-occlusion!).
                    float hairLift = clamp(gbufDist * 0.0012f, 0.002f, 0.0045f);
                    float3 outerBase = (hitT < gbufDist) ? posW : gbufPosW;
                    posW = outerBase + smoothRefN * hairLift;
                    faceN = smoothRefN;
                    depthSnapped = true;
                }
                else if (mismatch > mismatchThresh || minViewMargin > 0.0f)
                {
                    float liftWeight = smoothstep(mismatchThresh, isCurvedSkin ? 0.26f : 0.40f, mismatch);
                    float maxLift = closeHardProp
                        ? clamp(gbufDist * 0.0012f, 0.0025f, 0.014f)
                        : (isCurvedSkin ? clamp(gbufDist * 0.0016f, 0.004f, 0.016f) : clamp(gbufDist * 0.0022f, 0.006f, 0.028f));
                    float foldPush = max(maxLift * liftWeight, minViewMargin);
                    float3 outerBase = (hitT < gbufDist) ? posW : gbufPosW;
                    float3 liftDir = normalize(V + (isCurvedSkin ? smoothRefN : faceN) * saturate(dot(faceN, V)));
                    posW = outerBase + liftDir * foldPush;
                    if (isCurvedSkin || mismatch > 0.15f)
                    {
                        faceN = smoothRefN;
                        depthSnapped = true;
                    }
                }
            }
#if (PATH_TRACER_MODE == PT_DENOISING_LAYERS_BUILD || PATH_TRACER_MODE == PT_REFERENCE)
            if (enableMatAudit && !isGlassTransmitted && (mat.matId != 0u || ((pixelPos.x & 3u) == 0u && (pixelPos.y & 3u) == 0u)))
            {
                float4 g0 = t_RageAlbedo[pixelPos];
                float4 g1 = t_RageNormals[pixelPos];
                float4 g2 = t_RageSpecular[pixelPos];
                float4 e3 = t_RageExtra3[pixelPos];
                float4 e4 = t_RageExtra4[pixelPos];
                uint base = 256u + (mat.matId & 31u) * 64u;
                uint prevCnt = 0u;
                u_ProbeBuffer.InterlockedAdd(base + 0u, 1u, prevCnt);
                uint auxMask = 0u;
                if (e3.r > 0.004f) auxMask |= 1u << 0u;
                if (e3.g > 0.004f) auxMask |= 1u << 1u;
                if (e3.b > 0.004f) auxMask |= 1u << 2u;
                if (e3.a > 0.004f) auxMask |= 1u << 3u;
                if (e4.r > 0.004f) auxMask |= 1u << 4u;
                if (e4.g > 0.004f) auxMask |= 1u << 5u;
                if (e4.b > 0.004f) auxMask |= 1u << 6u;
                if (e4.a > 0.004f) auxMask |= 1u << 7u;
                if (g2.a > 0.004f) auxMask |= 1u << 8u;
                if (abs(g2.r - g2.g) > 0.02f || abs(g2.g - g2.b) > 0.02f) auxMask |= 1u << 9u;
                if (mat.translucency > 0.004f) auxMask |= 1u << 10u;
                if (any(mat.emissive > 0.001f)) auxMask |= 1u << 11u;
                uint cov = RageMatCoverageStatus(mat.matId, mat.matFlags);
                if (cov == 2u) auxMask |= 1u << 12u;
                if (cov == 1u) auxMask |= 1u << 13u;
                if (depthSnapped) auxMask |= 1u << 14u;
                u_ProbeBuffer.InterlockedOr(base + 4u, auxMask);
                if (prevCnt == 0u)
                {
                    uint pMask = (t_RageInstances.Load(instanceIndex * 64u + 48u) >> 24u) & 0xFFu;
                    u_ProbeBuffer.Store(base + 8u, (pixelPos.x & 0xFFFFu) | ((pixelPos.y & 0xFFFFu) << 16u));
                    u_ProbeBuffer.Store4(base + 12u, uint4(RagePackRgba8(g0), RagePackRgba8(g1), RagePackRgba8(g2), RagePackRgba8(e3)));
                    u_ProbeBuffer.Store4(base + 28u, uint4(RagePackRgba8(e4), routeIdx, t_RageRouting.Load(routeBase + 0u), t_RageRouting.Load(routeBase + 4u)));
                    u_ProbeBuffer.Store(base + 44u, pMask);
                }
            }
#endif
        }
    }

    if (!usedGBuffer)
    {
        // Analytic ocean water plane for secondary rays (`hasAnalyticOcean` = live water or above sea level):
        // GTA VI's ocean surface is not in `SceneBVH`, so secondary reflection/bounce rays aimed at
        // the sea pass through `Z_world = 0` (`waterZRel = -eye_world.z`) and hit the dry seabed.
        // Presenting a pure dielectric Fresnel delta mirror (`F0 = 0.02`, `roughness = 0.0`, animated
        // world-locked wave normal, and deep-turquoise volume scatter in `emissive`) lets `V2Build`
        // (`max_denoising_layer_vertex_depth >= 3`) trace `Glass -> Water -> Sky/Island` cleanly into
        // `StableRadiance` / `Plane 2` with ZERO 40x Russian-Roulette/sub-sampling grain in Low & Balanced!
        // BUG-21: Never intersect an analytic ocean plane inside a sealed MLO room!
        float minSecWaterT = hasWaterTex ? 1e-4f : 1.5f;
        if (hasAnalyticOcean && !g_DarnerPathInMloRoom && rayOrigW.z > waterZRel + 1e-4f && posW.z < waterZRel - 1e-4f && rayDir.z < -1e-4f)
        {
            float tWater = (waterZRel - rayOrigW.z) / rayDir.z;
            if (tWater > minSecWaterT && tWater < hitT)
            {
                posW = rayOrigW + rayDir * tWater;
                float2 wxy = posW.xy + asfloat(g_MiniConst.params3.yz);
                float distFade = saturate(1.0f - tWater * 0.00035f);
                float3 waveN = RageEvalAnalyticWaterNormal(wxy, asfloat(g_MiniConst.params3.w), distFade);
                float nDotVw = saturate(dot(V, waveN));
                float fw = 1.0f - nDotVw;
                float fw2 = fw * fw;
                float fWater = 0.02f + 0.98f * (fw2 * fw2 * fw);
                float3 liveOceanAmb = Bridge::HasEnvMap()
                    ? Bridge::CreateEnvMap().Eval(float3(rayDir.xy, -max(abs(rayDir.z), 0.15f)), 3.0f)
                    : float3(0.0f, 0.0f, 0.0f);
                faceN = float3(0.0f, 0.0f, 1.0f);
                mat.normalW = waveN;
                mat.diffuse = float3(0.0f, 0.0f, 0.0f);
                mat.transmissionColor = float3(0.0f, 0.0f, 0.0f);
                mat.specularF0 = float3(0.02f, 0.02f, 0.02f);
                mat.roughness = 0.0f;
                mat.metallic = 0.0f;
                mat.translucency = 0.0f;
                mat.emissive = liveOceanAmb * (1.0f - fWater);
                hitAnalyticWater = true;
            }
        }
        if (!hitAnalyticWater)
        {
        hasTriVerts = RageLoadTriangleVerticesW(instanceIndex, geometryIndex, triangleIndex, ObjectToWorld3x4(), triW0, triW1, triW2, faceN);
        if (hasTriVerts && dot(faceN, V) < 0.0f)
            faceN = -faceN;
        mat.normalW = faceN;
        // Secondary bounce (or BVH-primary mode): unified full PBR + Sidecar + StudioPed + Tint + Tree Impostor decoder.
        float secMip = clamp(log2(max(rayCone.getWidth() * 64.0f, 1.0f)), 0.0f, 6.0f);
        bool wantDetail = (pathVertexIndex <= 2) && (rayCone.getSpreadAngle() < 0.35f);
        bool sampledTex = false;
        uint rejectMask = 0u;
        RageDecodeSecondarySurface(
            instanceIndex,
            geometryIndex,
            triangleIndex,
            barycentrics,
            ObjectToWorld3x4(),
            rayDir,
            hasTriVerts,
            triW0,
            triW1,
            triW2,
            faceN,
            routeIdx,
            secMip,
#if RTXPT_SHARC_TRAIN
            false,
#else
            wantDetail,
#endif
            mat,
            sampledTex,
            rejectMask,
            !frontFacing,
            InstanceID());
#if DARNER_ENABLE_FORENSIC_PROBE
        if (enableMatAudit)
        {
            uint dummy = 0u;
            u_ProbeBuffer.InterlockedAdd(26880u + 4u, 1u, dummy);
            if (!sampledTex)
                u_ProbeBuffer.InterlockedAdd(26880u + 8u, 1u, dummy);
            uint sWord0 = t_RageRouting.Load(routeBase + 0u);
            uint sRflags = t_RageRouting.Load(routeBase + 4u);
            // Hash key: combine full `word0` + `routeFlags` (bit 0 forced 1 so key != 0).
            uint key = ((sWord0 ^ (sRflags * 0x9E3779B1u)) | 1u);
            uint slot = (key * 0x85EBCA6Bu) & 255u;
            bool stored = false;
            [loop]
            for (uint probe = 0u; probe < 16u; ++probe)
            {
                uint curSlot = (slot + probe) & 255u;
                uint sb = 2304u + curSlot * 96u;
                uint origKey = 0u;
                u_ProbeBuffer.InterlockedCompareExchange(sb + 0u, 0u, key, origKey);
                if (origKey == 0u || origKey == key)
                {
                    uint prevHit = 0u;
                    u_ProbeBuffer.InterlockedAdd(sb + 4u, 1u, prevHit);
                    if (!sampledTex)
                        u_ProbeBuffer.InterlockedAdd(sb + 8u, 1u, dummy);
                    u_ProbeBuffer.InterlockedOr(sb + 12u, rejectMask);
                    if (origKey == 0u)
                    {
                        uint instW48 = t_RageInstances.Load(instanceIndex * 64u + 48u);
                        uint instId = instW48 & 0x00FFFFFFu;
                        uint iMask = (instW48 >> 24u) & 0xFFu;
                        uint attrIdx = (instId >> 10u) & 0x1FFFu;
                        uint attrBytes = 0u;
                        t_RageAttributes.GetDimensions(attrBytes);
                        uint attr24 = (attrIdx * 68u + 28u <= attrBytes) ? t_RageAttributes.Load(attrIdx * 68u + 24u) : 0u;
                        u_ProbeBuffer.Store4(sb + 16u, uint4(sWord0, sRflags, routeIdx, instId));
                        u_ProbeBuffer.Store2(sb + 32u, uint2(iMask, (pixelPos.x & 0xFFFFu) | ((pixelPos.y & 0xFFFFu) << 16u)));
                        u_ProbeBuffer.Store4(sb + 40u, uint4(
                            t_RageRouting.Load(routeBase + 48u),
                            t_RageRouting.Load(routeBase + 52u),
                            t_RageRouting.Load(routeBase + 56u),
                            t_RageRouting.Load(routeBase + 60u)));
                        u_ProbeBuffer.Store4(sb + 56u, uint4(
                            t_RageRouting.Load(routeBase + 64u),
                            t_RageRouting.Load(routeBase + 84u),
                            t_RageRouting.Load(routeBase + 88u),
                            t_RageRouting.Load(routeBase + 92u)));
                        u_ProbeBuffer.Store4(sb + 72u, uint4(
                            t_RageRouting.Load(routeBase + 96u),
                            t_RageRouting.Load(routeBase + 100u),
                            t_RageRouting.Load(routeBase + 104u),
                            t_RageRouting.Load(routeBase + 108u)));
                        u_ProbeBuffer.Store2(sb + 88u, uint2(t_RageRouting.Load(routeBase + 112u), attr24));
                    }
                    stored = true;
                    break;
                }
            }
            if (!stored)
                u_ProbeBuffer.InterlockedAdd(26880u + 12u, 1u, dummy);
        }
#endif
        }
    }

    // Update per-path GTA VI interior weight, strict MLO room membership, and origin for
    // `Bridge::CreateEnvMap()` (`s0[+0x148]` interior sky tint & `s48[+0x71C..+0x728]` sky scale),
    // `flags_r18` bits 20/21 light gating, and culled-MLO-wall sky rejection.
    // NOTE: DXIL `static` globals reset on every `[shader("closesthit")]` entry across
    // `SER_INVOKE_HIT`, so Bounce 2+ (`!usedGBuffer`) MUST resolve `secInMlo` directly from
    // `SceneBVH` instead of relying on stale `static` carry-over from `RayGen`!
#if PATH_TRACER_MODE != PT_DENOISING_LAYERS_BUILD
    if (usedGBuffer && pixelPos.x < g_Const.ptConsts.imageWidth && pixelPos.y < g_Const.ptConsts.imageHeight)
    {
        g_DarnerPathInteriorWeight = RageReadPrimaryInteriorWeight(pixelPos);
        g_DarnerPathInMloRoom = RageReadPrimaryInMloRoom(pixelPos, g_DarnerPathInteriorWeight, posW, true, InstanceID());
        if (g_DarnerPathInMloRoom)
            g_DarnerPathInteriorWeight = max(g_DarnerPathInteriorWeight, 1.0f);
    }
    else if (!hitAnalyticWater)
    {
        const uint hitInstID = InstanceID();
        float secIw = RageReadSecondaryInteriorWeightFromInstId(hitInstID);
        bool secInMlo = (RageReadSecondaryRoomIdFromInstId(hitInstID) != 0u);
        if (!secInMlo && RageIsCameraInSealedMloRoom())
        {
            // Camera is inside a sealed MLO room:
            // - `!crossedP && !blockedWall`: directly visible same-room prop -> `true` (1 ray).
            // - `!crossedP && blockedWall`: behind an interior partition/furniture -> 1 hardware
            //   opaque `+Z` ceiling ray (`RageRayHitsMloShell`, 0 non-opaque loops!) instead of 15-ray canopy!
            // - `crossedP`: crossed a `0x1000` portal -> full canopy check distinguishes interior archway vs window.
            float3 probeP = posW - rayDir * min(hitT * 0.5f, 0.05f);
            bool blockedWall = false;
            bool crossedP = RageRayCrossesMloPortal(g_Const.ptConsts.camera.PosW, probeP, blockedWall);
            if (!crossedP && !blockedWall)
                secInMlo = true;
            else if (!crossedP)
                secInMlo = RageRayHitsMloShell(probeP, float3(0.0f, 0.0f, 1.0f), 14.0f);
            else if (RagePointInSealedMloCanopy(probeP))
                secInMlo = true;
        }
        g_DarnerPathInMloRoom = secInMlo;
        g_DarnerPathInteriorWeight = secInMlo ? max(secIw, 1.0f) : secIw;
    }
    else
    {
        g_DarnerPathInteriorWeight = 0.0f;
        g_DarnerPathInMloRoom = false;
    }
#endif // PATH_TRACER_MODE != PT_DENOISING_LAYERS_BUILD
    g_DarnerPathOriginW = posW;
    g_DarnerScatterBlockedInteriorSky = false;

    // On secondary bounce hits that land on an on-screen `RAGE_MAT_EMISSIVE` primary surface
    // (e.g. live playing Bink TV screen `matId == 24`, monitors, lit bulbs written into `Extra4`
    // RGB9E5 by `TL_PS_PBR_MATERIAL_EMISSIVE`), inject the exact live frame-N HDR self-emissive
    // radiance whenever 3D depth matches tightly (zero bleed onto occluded surfaces behind the TV!).
    if (!usedGBuffer && !hitAnalyticWater)
    {
        float4 emClip = mul(float4(posW, 1.0f), g_Const.view.matWorldToClip);
        if (emClip.w > 1e-4f)
        {
            float3 emNdc = emClip.xyz / emClip.w;
            float2 emUv = float2(emNdc.x * 0.5f + 0.5f, 0.5f - emNdc.y * 0.5f);
            if (emUv.x >= 0.0f && emUv.x < 1.0f && emUv.y >= 0.0f && emUv.y < 1.0f)
            {
                uint2 emMaxPx = uint2(max(g_Const.ptConsts.imageWidth, 1u) - 1u, max(g_Const.ptConsts.imageHeight, 1u) - 1u);
                uint2 emPx = min(uint2(emUv * g_Const.view.viewportSize), emMaxPx);
                float emHwD = abs(t_RageDepth[emPx]);
                if (emHwD > 0.0f && abs(emNdc.z - emHwD) <= max(emHwD * 0.04f, 2e-4f))
                {
                    uint emMatId = (uint)round(saturate(t_RageAlbedo[emPx].a) * 255.0f) & 31u;
                    uint emFlags = RageDecodeMatFlags(emMatId);
                    if (((emFlags & RAGE_MAT_EMISSIVE) != 0u) && ((emFlags & RAGE_MAT_CLEARCOAT) == 0u))
                    {
                        float3 primEm = RageDecodeRgb9e5(t_RageExtra4[emPx]);
                        if (any(primEm > 1e-4f))
                            mat.emissive = max(mat.emissive, min(primEm, 65000.0f.xxx));
                    }
                    else if (RageIsThinTranslucentMat(emMatId))
                    {
                        // Secondary bounce rays hitting an on-screen translucent curtain, lampshade,
                        // bamboo blind, or foliage (`matId 5/2/27`) inherit live G-buffer thin-sheet
                        // translucency & albedo so sunlit green curtains bounce green transmitted light
                        // and backlit lampshades bounce warm golden light into the room!
                        float emTrans = saturate(t_RageSpecular[emPx].a);
                        if (emTrans > 0.004f)
                        {
                            mat.diffuse = t_RageAlbedo[emPx].rgb;
                            if (emMatId == 5u)
                            {
                                mat.darnerMatClass = DARNER_BSDF_CLASS_SHEEN;
                                mat.darnerAux = emTrans;
                                mat.darnerParam6 = 0u;
                                mat.transmissionColor = float3(0.0f, 0.0f, 0.0f);
                            }
                            else
                            {
                                mat.translucency = max(mat.translucency, saturate(2.0f * emTrans));
                            }
                        }
                    }
                }
            }
        }
    }

#if !RTXPT_SHARC_TRAIN
    // Exact retail `7ee4f3096e91f950` + `fd6bee808eca9976` + `05a8a301c0003780` POM 3D cavity
    // occlusion applied strictly to the SUBMERGED substrate (`mat.diffuse` / `mat.specularF0`) on
    // primary G-buffer recessed POM cavities (`disp0 > 0.005 m`, e.g. `ch2-sarc0006` storm drain
    // grate slots). Applying it BEFORE lighting & `PrepareDLSSRRGuides`:
    //   1. Leaves the top flat puddle water-film specular coat (`F0 = 0.02`, `r_wet`, `N_wet`)
    //      100% UNOCCLUDED (bright sky reflection sits cleanly on top of deep dark 3D grate slots!).
    //   2. Feeds razor-sharp 2-px dark cavity holes directly into DLSS-RR `u_RRDiffuseAlbedo` so
    //      DLSS-RR demodulates lighting cleanly and preserves 4K 3D grate relief instead of blurring!
    //   3. Uses true 3D parallax-displaced positions `pPom = posW + camDir * disp0` & `nPom` along
    //      8 horizon directions (cardinal + 4 diagonals, `r = 1..5`) so grazing bar overhangs block
    //      the exact 3D solid angle inside recessed slots in BOTH `NEE-AT` and `Mode::Reference`!
    if (usedGBuffer && pathVertexIndex == 1 && !hitAnalyticWater
        && mat.matId != 6u && mat.matId != 21u && mat.matId != 22u && mat.matId != 29u
        && pixelPos.x < g_Const.ptConsts.imageWidth && pixelPos.y < g_Const.ptConsts.imageHeight)
    {
        float2 pomP = t_CloudShadowParams[510].xy;
        if (pomP.y > 0.5f && isfinite(pomP.x) && pomP.x > 1e-4f)
        {
            int2 maxPx = int2(int(g_Const.ptConsts.imageWidth) - 1, int(g_Const.ptConsts.imageHeight) - 1);
            int2 oPx = clamp(int2(pixelPos), int2(0, 0), maxPx);
            // BUG-37 + UltraPerf: Fast 5-raw-tap early-out skips 90%+ of flat non-POM pixels before
            // running bidirectional HeightOffsetDepth (`relDepth > 1.5 mm` Full/Balanced, `> 4 mm` UltraPerf).
            if (RagePomHasLocalRelief5(oPx, maxPx))
            {
            float disp0 = RageEvalPomDepthOffset(oPx, maxPx, pomP.x);
            float dispMin4 = min(
                min(RageEvalPomDepthOffsetRaw(clamp(oPx + int2(-1, 0), int2(0, 0), maxPx), pomP.x),
                    RageEvalPomDepthOffsetRaw(clamp(oPx + int2( 1, 0), int2(0, 0), maxPx), pomP.x)),
                min(RageEvalPomDepthOffsetRaw(clamp(oPx + int2( 0,-1), int2(0, 0), maxPx), pomP.x),
                    RageEvalPomDepthOffsetRaw(clamp(oPx + int2( 0, 1), int2(0, 0), maxPx), pomP.x)));
            float relDepth = max(disp0, max(0.0f, disp0 - dispMin4));
            float minRelThresh = (g_Const.ptConsts.sharc.TerminateThreshold <= 3.0f) ? 0.004f : 0.0015f;
            if (relDepth > minRelThresh)
            {
                float pomW = saturate((relDepth - 0.0015f) / 0.0085f);
                float bcAo = 1.0f;
                uint bcW = 0u, bcH = 0u;
                t_RageBentCones.GetDimensions(bcW, bcH);
                uint stVal = t_RageStencil[pixelPos].g;
                if (bcW > 1u && bcH > 1u && (stVal & 7u) != 6u)
                {
                    int2 bcMax = max(int2(int(bcW), int(bcH)) - int2(1, 1), int2(0, 0));
                    int2 bcPx = clamp(int2((float2(pixelPos) + 0.5f.xx) * g_Const.view.viewportSizeInv * float2(bcW, bcH)), int2(0, 0), bcMax);
                    float3 bcC = t_RageBentCones[bcPx].rgb * 2.0f - 1.0f;
                    float3 bcL = t_RageBentCones[clamp(bcPx + int2(-1, 0), int2(0, 0), bcMax)].rgb * 2.0f - 1.0f;
                    float3 bcR = t_RageBentCones[clamp(bcPx + int2( 1, 0), int2(0, 0), bcMax)].rgb * 2.0f - 1.0f;
                    float3 bcU = t_RageBentCones[clamp(bcPx + int2(0, -1), int2(0, 0), bcMax)].rgb * 2.0f - 1.0f;
                    float3 bcD = t_RageBentCones[clamp(bcPx + int2(0,  1), int2(0, 0), bcMax)].rgb * 2.0f - 1.0f;
                    float gX = abs(length(bcR) - length(bcL));
                    float gY = abs(length(bcD) - length(bcU));
                    float3 B = (gX <= gY) ? (0.25f * (bcL + bcR) + 0.5f * bcC) : (0.25f * (bcU + bcD) + 0.5f * bcC);
                    float lenSq = dot(B, B);
                    if (lenSq > 1e-6f && lenSq < 0.999f)
                        bcAo = saturate(sqrt(lenSq));
                }
                float pomSubOcc = lerp(1.0f, bcAo * bcAo, pomW);
                float3 camPos = g_Const.ptConsts.camera.PosW;
                float3 camToP = posW - camPos;
                float pDist = length(camToP);
                if (pDist > 1e-3f && pDist < 16.0f)
                {
                    float3 pPom = posW + (camToP / pDist) * disp0;
                    float3 surfUpN = (mat.darnerMatClass == DARNER_BSDF_CLASS_WETCOAT) ? mat.hairHeadNormalW : faceN;
                    float upLen2 = dot(surfUpN, surfUpN);
                    surfUpN = (upLen2 > 1e-6f) ? (surfUpN * rsqrt(upLen2)) : float3(0.0f, 0.0f, 1.0f);
                    float visSum = 0.0f;
                    static const int2 kPomDirs[8] = {
                        int2( 1,  0), int2(-1,  0), int2( 0,  1), int2( 0, -1),
                        int2( 1,  1), int2(-1,  1), int2( 1, -1), int2(-1, -1)
                    };
                    [loop]
                    for (uint d = 0u; d < 8u; ++d)
                    {
                        float maxSinH2 = 0.0f;
                        [loop]
                        for (int r = 1; r <= 5; ++r)
                        {
                            int2 nPx = clamp(oPx + kPomDirs[d] * r, int2(0, 0), maxPx);
                            float nD = abs(t_RageDepth[nPx]);
                            float3 nPosW;
                            float nDist;
                            if (nD > 0.0f && RageReconstructDepthPosW(uint2(nPx), nD, nPosW, nDist))
                            {
                                float dispN = RageEvalPomDepthOffsetRaw(nPx, pomP.x);
                                float dz = disp0 - dispN;
                                if (dz > 0.0008f)
                                {
                                    float3 nPom = nPosW + ((nPosW - camPos) / max(nDist, 1e-3f)) * dispN;
                                    float3 dv = nPom - pPom;
                                    float dv2 = dot(dv, dv);
                                    float up = dot(dv, surfUpN);
                                    if (up > 0.0f && dv2 > 1e-6f && dv2 < 0.09f)
                                    {
                                        float sinH2 = (up * up) / dv2;
                                        maxSinH2 = max(maxSinH2, sinH2);
                                    }
                                }
                            }
                        }
                        visSum += (1.0f - maxSinH2);
                    }
                    float pomCavVis = clamp(visSum * 0.125f, 0.08f, 1.0f);
                    pomSubOcc = min(pomSubOcc, lerp(1.0f, pomCavVis, pomW));
                }
                mat.diffuse *= pomSubOcc;
                mat.specularF0 *= lerp(1.0f, pomSubOcc, 0.75f);
            }
            }
        }
    }
#endif

    ShadingData sd = ShadingData::make();
    sd.posW = posW;
    sd.toPrevPosW = float3(0.0f, 0.0f, 0.0f);
    sd.V = V;
    sd.frontFacing = hitAnalyticWater ? true : frontFacing;
    sd.faceNCorrected = faceN;
    sd.N = mat.normalW;
    // Upstream `RTXPT-v2/Rtxpt/Shaders/PathTracerSurfaceBridgeDonut.hlsli:363` + `PathTracerHelpers.hlsli:44`
    // require the SMOOTH interpolated normal (`mat.normalW` on primary G-buffer surfaces, never the coarse
    // faceted BVH triangle `faceN`!) with a small grazing fade (`0.03`) on OPAQUE surfaces.
    // CRITICAL (`PathTracerNEE.hlsli:215-216`): `ComputeLowGrazingAngleFalloff(L, geoN, k, 2k)` returns `0.0`
    // for all back-hemisphere directions (`dot(L, geoN) <= k`), so thin translucent surfaces (`mat.translucency > 0`
    // OR `DARNER_BSDF_CLASS_SHEEN` with `darnerAux > 0.004`, e.g. backlit palm fronds, bamboo blinds, lampshades,
    // curtains) MUST pass `0.0f` or 100% of direct sun & local-bulb backlit NEE is zeroed out!
    bool isThinTrans = (mat.translucency > 0.0f)
        || (mat.darnerMatClass == DARNER_BSDF_CLASS_SHEEN && mat.darnerAux > 0.004f);
    g_DarnerCurVertexThinTrans = isThinTrans;
    g_DarnerCurVertexN = mat.normalW;
    float termK = (isThinTrans || hitAnalyticWater || mat.matId == 6u)
        ? 0.0f
        : ((mat.matId == 29u) ? 0.10f : 0.03f);
    float3 geoN = usedGBuffer
        ? ((mat.matId == 6u || mat.darnerMatClass == DARNER_BSDF_CLASS_WETCOAT || mat.darnerMatClass == DARNER_BSDF_CLASS_CLEARCOAT)
            ? mat.hairHeadNormalW
            : mat.normalW)
        : faceN;
    sd.SetGeometryNormalAndShadowTerminatorK(geoN, termK);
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
    // CRITICAL (`HAIR_MENTAL_MODEL.md` §4 & BUG-34): preserve `mat.hairTangentW` on hair (`matId 6`)
    // AND anisotropic fabrics/metals (`matId 2/13/18/19`) instead of overwriting with `perp_stark(N)`!
    sd.AdjustShadingNormalAndComputeTangentSpace(true, !hasCustomTangent);

    float posErrorScale = max(max(abs(posW.x), max(abs(posW.y), abs(posW.z))), 4.0f);
    sd.SetMaterialIDAndPosErrorScale(routeIdx & 0xFFFFu, posErrorScale);
    sd.shadingFlags = ShadingFlags::make();
    sd.shadingFlags.setThinSurface(isThinTrans);
    sd.shadingFlags.setNestedPriority(1u);
    sd.shadingFlags.setActiveLobes((uint)LobeType::All);
    if (hitAnalyticWater)
        sd.shadingFlags.setPSDDominantDeltaLobeP1(2u);
    if (mat.darnerMatClass != DARNER_BSDF_CLASS_STANDARD)
    {
        sd.shadingFlags.packedData = DarnerPackShadingClass(sd.shadingFlags.packedData, mat.darnerMatClass, mat.darnerAux, mat.darnerParam6);
    }
    if (!hitAnalyticWater && abs(mat.anisotropy) > 0.01f)
    {
        // BUG-34 + BUG-60: Always store signed Heitz (2014) anisotropy in `interiorIoR` (`ior.y = 4.0 + aniso`
        // in [3.05, 4.95]). Upstream `HandleNestedDielectrics::SetExteriorIoR` overwrites ONLY `ior.x`, so
        // `ior.y` survives on 100% of front-facing AND back-facing triangles across all anisotropic materials
        // (`matId 2, 13, 18, 19`), and `GetEta()` (`1/encEta` or `encEta`) stays disjoint from 1/1.5 & 1.5!
        float encEta = 4.0f + clamp(mat.anisotropy, -0.95f, 0.95f);
        sd.SetIoR(1.0f, (lpfloat)encEta);
    }
    else
    {
        sd.SetIoR(1.0f, hitAnalyticWater ? (lpfloat)1.333f : (lpfloat)1.5f);
    }

    if (any(mat.emissive > 0.0f))
        sd.SetEmission(ToLpRadiance(mat.emissive));

#if !RTXPT_SHARC_TRAIN && !defined(DARNER_RTXDI_PASS)
    if (usedGBuffer && pathVertexIndex == 1 && !hitAnalyticWater
        && pixelPos.x < g_Const.ptConsts.imageWidth && pixelPos.y < g_Const.ptConsts.imageHeight)
    {
        // BUG-22 + BUG-36 + BUG-52 + BUG-57: Keep pure 3D BVH objects 100% pure Path-Traced GI
        // (zero 2D screen-space halos!), while applying retail `CS_FinalGather` `t_RageBentCones`
        // micro-occlusion STRICTLY to sub-BVH micro-geometry that cannot exist in `SceneBVH`:
        //   1. `matId == 5` canopy foliage (all distances & normals, restoring mid/far tree self-shadowing)
        //   2. POM-active surfaces (`abs(Extra3.r - 0.5) > 0.012`, both indoor gym/terracotta & outdoor)
        //   3. Non-BVH outdoor fur-ground / grass terrain (`matId == 27` or `shaderTypeFlags bit 24`)
        bool isFoliageBc = (mat.matId == 5u);
        bool isPomActiveBc = (mat.matId != 6u && mat.matId != 21u && mat.matId != 22u && mat.matId != 29u)
            && (abs(saturate(t_RageExtra3[pixelPos].r) - 0.5f) > 0.012f);
        bool isNonBvhFurGrass = false;
        if (!isFoliageBc && !isPomActiveBc && !g_DarnerPathInMloRoom && gbufDist < 48.0f && mat.normalW.z > 0.25f)
        {
            isNonBvhFurGrass = (mat.matId == 27u);
            if (!isNonBvhFurGrass)
            {
                uint v1DiffSlot = t_RageRouting.Load(routeBase + 52u) & 0x07FFFFFFu;
                RageMaterialSidecar v1Sidecar;
                bool hasV1Sidecar = (v1DiffSlot < RageViewHeapLimit())
                    && RageLookupMaterialSidecar(routeIdx, v1DiffSlot, v1Sidecar);
                isNonBvhFurGrass = hasV1Sidecar && ((v1Sidecar.shaderTypeFlags & (1u << 24u)) != 0u);
            }
        }
        if (isFoliageBc || isPomActiveBc || isNonBvhFurGrass)
        {
            float transEff = saturate(t_RageSpecular[pixelPos].a * (1.0f - saturate(t_RageExtra3[pixelPos].g)));
            g_DarnerV1BentConeDiffVis = RageEvalBentConeDiffuseMicroVis(pixelPos, mat.normalW, mat.matId, transEff, gbufDist);
        }

        // BUG-64: Precompute Vertex-1 Deliot-Heitz (2019) metallic flake glint simplex cells (`b2b24814`
        // `matId 17`, `a4d6fe2c` `matId 8`, `60aa3af5` `matId 26`, `a36c8b66` `matId 27`) from live
        // `*scene+0x16A0` profiles (`t_CloudShadowParams[450..497]`) + `*scene+0x2C0/+0x300` (`[498..500]`).
        if ((mat.matId == 17u || mat.matId == 8u || mat.matId == 26u || mat.matId == 27u) && gbufDist < 60.0f)
        {
            uint csCount = 0u, csStride = 0u;
            t_CloudShadowParams.GetDimensions(csCount, csStride);
            if (csCount >= 512u)
            {
                float4 gt0 = t_CloudShadowParams[498u]; // (g_GlintScale, wetT0, wetT1, minFade)
                float4 gt1 = t_CloudShadowParams[499u]; // (nearStart, nearWidth, farEnd, farWidth)
                float4 gm  = t_CloudShadowParams[500u]; // (hasProfiles, hasTuning, retroTilt, 0)
                float logDensity = 0.0f;
                float flakeRough = 0.06f;
                float invPiScale = K_1_PI;
                bool hasValidGlint = false;
                if (mat.matId == 8u)
                {
                    float drynessG = 1.0f - saturate(t_RageExtra3[pixelPos].g);
                    float4 e4G = t_RageExtra4[pixelPos];
                    logDensity = 32.0f * lerp(1.0f, saturate(e4G.r), drynessG);
                    flakeRough = clamp(saturate(e4G.g), 0.01f, 0.5f);
                    invPiScale = K_1_PI;
                    hasValidGlint = (logDensity > 0.1f && flakeRough > 0.005f);
                }
                else if (gm.x > 0.5f)
                {
                    uint glintId = (mat.matId == 17u)
                        ? (uint)round(saturate(t_RageExtra4[pixelPos].r) * 255.0f)
                        : ((mat.matId == 26u)
                            ? (uint)round(saturate(t_RageSpecular[pixelPos].a) * 255.0f)
                            : ((uint)round(saturate(t_RageSpecular[pixelPos].a) * 255.0f) & 15u));
                    if (glintId >= 1u && glintId < 16u)
                    {
                        uint pBase = 450u + glintId * 3u;
                        float4 s0 = t_CloudShadowParams[pBase + 0u];
                        float4 s1 = t_CloudShadowParams[pBase + 1u];
                        float4 s2 = t_CloudShadowParams[pBase + 2u];
                        uint glintMode = asuint(s2.y);
                        float wetRaw = saturate(1.0f - t_RageWetness[pixelPos].a);
                        bool modeOk = (glintMode == 0u)
                            || (glintMode == 1u && wetRaw <= 0.3f)
                            || (glintMode == 2u && (!(gm.y > 0.5f) || wetRaw >= gt0.y));
                        if (modeOk)
                        {
                            float lumaG = saturate(dot(mat.diffuse, float3(0.2125f, 0.7154f, 0.0721f)));
                            float rForG = saturate(mat.roughness);
                            // Exact retail `b2b24814:001060` (`0x42000000 = 32.0f`): `*scene+0x16A0` `s0` is
                            // normalized `[0..1]` (`0.20..0.82`) and scaled by `32.0f` before `exp(logN)`!
                            logDensity = 32.0f * lerp(lerp(s0.x, s0.y, lumaG), lerp(s0.z, s0.w, lumaG), rForG);
                            flakeRough = clamp(lerp(lerp(s1.x, s1.y, lumaG), lerp(s1.z, s1.w, lumaG), rForG), 0.01f, 0.5f);
                            invPiScale = K_1_PI * max(1.0f, s2.x);
                            hasValidGlint = isfinite(logDensity) && logDensity > 0.1f && isfinite(flakeRough);
                        }
                    }
                }
                if (hasValidGlint)
                {
                    float3 posRx = posW, posRy = posW;
                    float dRx = 0.0f, dRy = 0.0f;
                    uint2 pxR = uint2(min(pixelPos.x + 1u, g_Const.ptConsts.imageWidth - 1u), pixelPos.y);
                    uint2 pxD = uint2(pixelPos.x, min(pixelPos.y + 1u, g_Const.ptConsts.imageHeight - 1u));
                    bool okX = RageReconstructGBufferPosW(pxR, posRx, dRx) && abs(dRx - gbufDist) < max(0.08f * gbufDist, 0.15f);
                    bool okY = RageReconstructGBufferPosW(pxD, posRy, dRy) && abs(dRy - gbufDist) < max(0.08f * gbufDist, 0.15f);
                    float pxStep = max(gbufDist * g_Const.view.viewportSizeInv.y * 1.2f, 1e-4f);
                    float3 dPdx = okX ? (posRx - posW) : (perp_stark(mat.normalW) * pxStep);
                    float3 dPdy = okY ? (posRy - posW) : (cross(mat.normalW, perp_stark(mat.normalW)) * pxStep);

                    // World-anchored triplanar projection (`P_world - sharc_origin`) so metallic flakes
                    // stay 100% locked to the car body under camera motion!
                    float3 wPos = posW + g_Const.ptConsts.sharc.CameraPosition.xyz;
                    float3 aN = abs(mat.normalW);
                    float2 uvP, duvX, duvY;
                    if (aN.z >= aN.x && aN.z >= aN.y)
                    {
                        uvP = wPos.xy; duvX = dPdx.xy; duvY = dPdy.xy;
                    }
                    else if (aN.x >= aN.y)
                    {
                        uvP = wPos.yz; duvX = dPdx.yz; duvY = dPdy.yz;
                    }
                    else
                    {
                        uvP = wPos.xz; duvX = dPdx.xz; duvY = dPdy.xz;
                    }
                    float gScale = (gm.y > 0.5f && isfinite(gt0.x) && gt0.x > 1e-3f) ? gt0.x : 1.0f;
                    float a11 = dot(duvX, duvX), a22 = dot(duvY, duvY), a12 = dot(duvX, duvY);
                    float tr = a11 + a22;
                    float disc = sqrt(max(0.0f, (a11 - a22) * (a11 - a22) + 4.0f * a12 * a12));
                    float lamMax = max(0.5f * (tr + disc), 1e-8f);
                    float lamMin = max(0.5f * (tr - disc), 1e-8f);
                    // Exact retail `b2b24814:0037f0..0038b4`: `*scene+0x300[+0x668..+0x674]` (`nearStart=0.0001`,
                    // `nearWidth=0.0005`, `farEnd=0.02`, `farWidth=0.01`) are world-space pixel footprint widths
                    // (`sqrt(lamMax)` in meters/pixel!), NOT camera distances in meters!
                    float pxFoot = sqrt(lamMax);
                    float minFade = (gm.y > 0.5f) ? saturate(gt0.w) : 0.0f;
                    float nearFade = (gm.y > 0.5f && gt1.y > 1e-6f) ? saturate(((gt1.x + gt1.y) - pxFoot) / gt1.y) : 0.0f;
                    float farFade = (gm.y > 0.5f && gt1.w > 1e-6f) ? saturate((pxFoot - (gt1.z - gt1.w)) / gt1.w) : saturate((gbufDist - 18.0f) / 14.0f);
                    float distFade = saturate(max(minFade, max(nearFade, farFade)));
                    if (distFade < 0.995f)
                    {
                        float anisoR = clamp(sqrt(lamMax / lamMin), 1.0f, 32.0f);
                        float lodF = log2(max(1e-4f, gScale * 0.5f * rsqrt(lamMax)));
                        float gridScale = exp2(floor(clamp(lodF, -6.0f, 12.0f)));
                        float2 st = uvP * gridScale;

                        // Deliot-Heitz simplex grid (`-1/sqrt(3)`, `2/sqrt(3)`) + 3-vertex barycentric blend
                        float2 skew = float2(st.x - 0.57735027f * st.y, 1.15470054f * st.y);
                        int2 iBase = (int2)floor(skew);
                        float2 fSkew = frac(skew);
                        float w0, w1, w2;
                        int2 c0 = iBase, c1, c2;
                        if (fSkew.x > fSkew.y)
                        {
                            c1 = iBase + int2(1, 0);
                            c2 = iBase + int2(1, 1);
                            w0 = 1.0f - fSkew.x;
                            w1 = fSkew.x - fSkew.y;
                            w2 = fSkew.y;
                        }
                        else
                        {
                            c1 = iBase + int2(0, 1);
                            c2 = iBase + int2(1, 1);
                            w0 = 1.0f - fSkew.y;
                            w1 = fSkew.y - fSkew.x;
                            w2 = fSkew.x;
                        }
                        float cellArea = rcp(max(gridScale * gridScale, 1e-6f));
                        int2 cArr[3] = { c0, c1, c2 };
                        float nArr[3];
                        float2 oArr[3];
                        [unroll]
                        for (uint ck = 0u; ck < 3u; ++ck)
                        {
                            uint hN = RageGlintHash24((uint)cArr[ck].x, (uint)cArr[ck].y, 0x2468ACu);
                            uint hOx = RageGlintHash24((uint)cArr[ck].x, (uint)cArr[ck].y, 0x55AA33u);
                            uint hOy = RageGlintHash24((uint)cArr[ck].x, (uint)cArr[ck].y, 0x99CC11u);
                            float uN = (float)hN * (1.0f / 16777216.0f);
                            float logN = clamp(logDensity + RageGlintInvNormalCdf(uN) * 0.65f, 0.0f, 50.0f);
                            nArr[ck] = max(exp(logN) * cellArea, 1e-4f);
                            oArr[ck] = float2((float)hOx, (float)hOy) * (1.0f / 16777216.0f);
                        }
                        g_DarnerGlintActive = true;
                        g_DarnerGlintFlakeRough = flakeRough;
                        g_DarnerGlintInvPiScale = invPiScale;
                        g_DarnerGlintDistFade = distFade;
                        g_DarnerGlintAnisoAlpha = clamp(anisoR * 0.25f, 0.5f, 2.0f);
                        g_DarnerGlintCell0 = c0;
                        g_DarnerGlintCell1 = c1;
                        g_DarnerGlintCell2 = c2;
                        g_DarnerGlintW = float3(w0, w1, w2);
                        g_DarnerGlintN = float3(nArr[0], nArr[1], nArr[2]);
                        g_DarnerGlintOff0 = oArr[0];
                        g_DarnerGlintOff1 = oArr[1];
                        g_DarnerGlintOff2 = oArr[2];
                    }
                }
            }
        }
    }
#endif

    StandardBSDF bsdf = StandardBSDF::make(RageMakeStandardBSDF(mat));

#if DARNER_ENABLE_FORENSIC_PROBE
    // Optional 1-pixel GPU forensic probe (written on primary surface or surface behind primary glass).
    if (enableProbe && (pathVertexIndex == 1 || isGlassTransmitted) && pixelPos.x == g_MiniConst.params1.z && pixelPos.y == g_MiniConst.params1.w)
    {
        uint instMask = (t_RageInstances.Load(instanceIndex * 64u + 48u) >> 24u) & 0xFFu;
        float cloudT = RageEvalCloudShadow(posW);
        float hwD = t_RageDepth[pixelPos];
        // Diagnostic probe ray along +sd.N to detect self-intersection / inside-mesh traps.
        float diagNHitT = -1.0f;
        {
            RayDesc dray;
            dray.Origin = sd.ComputeNewRayOrigin(true);
            dray.Direction = sd.N;
            dray.TMin = 4e-3f;
            dray.TMax = 50.0f;
#if DARNER_DXR12_OMM
            RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> dq;
#else
            RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> dq;
#endif
            dq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xD5u, dray);
            while (dq.Proceed())
            {
                if (dq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
                {
                    [branch] if (RageAlphaTest(
                        dq.CandidateInstanceID(),
                        dq.CandidateInstanceContributionToHitGroupIndex(),
                        dq.CandidateGeometryIndex(),
                        dq.CandidatePrimitiveIndex(),
                        dq.CandidateTriangleBarycentrics(),
                        0.25f,
                        true))
                    {
                        dq.CommitNonOpaqueTriangleHit();
                    }
                }
            }
            if (dq.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
                diagNHitT = dq.CommittedRayT() * (dq.CommittedTriangleFrontFace() ? 1.0f : -1.0f);
        }
        u_ProbeBuffer.Store4(0u,   asuint(float4(posW, hitT)));
        u_ProbeBuffer.Store4(16u,  asuint(float4(mat.diffuse, mat.roughness)));
        u_ProbeBuffer.Store4(32u,  asuint(float4(mat.specularF0, mat.metallic)));
        u_ProbeBuffer.Store4(48u,  asuint(float4(sd.N, gbufDist)));
        u_ProbeBuffer.Store4(64u,  asuint(float4(faceN, mat.translucency)));
        u_ProbeBuffer.Store4(80u,  asuint(float4(mat.emissive.xy, diagNHitT, (float)usedGBuffer)));
        u_ProbeBuffer.Store4(96u,  uint4(mat.matId, routeIdx, t_RageRouting.Load(routeBase + 0u), instanceIndex));
        u_ProbeBuffer.Store4(112u, uint4(instMask, HitKind(), asuint(cloudT), asuint(hwD)));

        // Sun shadow-card forensic ray (writes bytes 128..255 ONLY when DARNER_RTXPT_V2_PROBE is active).
        {
            float3 sunDir = t_CloudShadowParams[4].xyz;
            float sl = length(sunDir);
            sunDir = (sl > 1e-4f) ? (sunDir / sl) : float3(0.0f, 0.0f, 1.0f);
            RayDesc sray;
            sray.Origin = sd.ComputeNewRayOrigin(true);
            sray.Direction = sunDir;
            sray.TMin = 1e-3f;
            sray.TMax = 4096.0f;
#if DARNER_DXR12_OMM
            RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> sq;
#else
            RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> sq;
#endif
            sq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xF5u, sray);
            uint candCount = 0u;
            uint lastCardRouteFlags = 0u;
            uint lastCardFlags = 0u;
            float4 cardUvAlphaCut = float4(-99.0f, -99.0f, -1.0f, -1.0f);
            uint4 cardMeta = uint4(0u, 0u, 0u, 0u);
            while (sq.Proceed())
            {
                if (sq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
                {
                    candCount++;
                    float ct = sq.CandidateTriangleRayT();
                    uint cid = sq.CandidateInstanceID();
                    uint ccontrib = sq.CandidateInstanceContributionToHitGroupIndex();
                    uint cgeom = sq.CandidateGeometryIndex();
                    uint croute = RageRouteIndex(ccontrib, cgeom);
                    uint crflags = t_RageRouting.Load(croute * 116u + 4u);
                    float3 cpos = sray.Origin + sray.Direction * ct;
                    bool commit = RageAlphaTestShadow(cid, ccontrib, cgeom, sq.CandidatePrimitiveIndex(), sq.CandidateTriangleBarycentrics(), 0.25f, cpos);
                    if ((crflags & 0x20u) != 0u || commit)
                    {
                        lastCardRouteFlags = crflags;
                        lastCardFlags = (sq.CandidateTriangleFrontFace() ? 1u : 0u) | (commit ? 2u : 0u) | ((sq.CandidateInstanceIndex() & 0xFFFFu) << 8u);
                        uint aIdx = (cid >> 10u) & 0x1FFFu;
                        uint aBase = aIdx * 68u;
                        uint cTex = t_RageAttributes.Load(aBase + 48u) & 0x07FFFFFFu;
                        uint cIdx = (t_RageAttributes.Load(aBase + 60u) >> 16u) + (cid & 0x3FFu);
                        float4 rU = asfloat(t_RageShadowCards.Load4(cIdx * 32u + 0u));
                        float4 rV = asfloat(t_RageShadowCards.Load4(cIdx * 32u + 16u));
                        float cu = dot(rU.xyz, cpos) + rU.w;
                        float cv = dot(rV.xyz, cpos) + rV.w;
                        float rawC = asfloat(t_RageRouting.Load(croute * 116u + 84u));
                        float4 samp = float4(-1.0f, -1.0f, -1.0f, -1.0f);
                        if (cTex >= 16u && cTex < RageViewHeapLimit())
                        {
                            Texture2D<float4> ptTex = ResourceDescriptorHeap[NonUniformResourceIndex(cTex)];
                            samp = ptTex.SampleLevel(s_LinearClampSampler, float2(cu, cv), 0.0f);
                        }
                        cardUvAlphaCut = float4(cu, cv, samp.y, rawC);
                        cardMeta = uint4(cTex, cIdx, asuint(samp.x), asuint(ct));
                    }
                    if (commit)
                        sq.CommitNonOpaqueTriangleHit();
                }
            }
            float hitSunT = -1.0f;
            uint hitInstId = 0u;
            uint hitRoute = 0u;
            uint hitRflags = 0u;
            uint hitWord0 = 0u;
            uint hitMisc = candCount << 8u;
            if (sq.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
            {
                hitSunT = sq.CommittedRayT();
                hitInstId = sq.CommittedInstanceID();
                hitRoute = RageRouteIndex(sq.CommittedInstanceContributionToHitGroupIndex(), sq.CommittedGeometryIndex());
                hitWord0 = t_RageRouting.Load(hitRoute * 116u + 0u);
                hitRflags = t_RageRouting.Load(hitRoute * 116u + 4u);
                uint hInst = sq.CommittedInstanceIndex();
                uint hMask = (t_RageInstances.Load(hInst * 64u + 48u) >> 24u) & 0xFFu;
                hitMisc = (sq.CommittedTriangleFrontFace() ? 1u : 0u) | (candCount << 8u) | (hMask << 16u);
            }
            u_ProbeBuffer.Store4(128u, uint4(asuint(hitSunT), hitInstId, hitRoute, hitRflags));
            u_ProbeBuffer.Store4(144u, uint4(hitWord0, hitMisc, lastCardRouteFlags, lastCardFlags));
            u_ProbeBuffer.Store4(160u, asuint(cardUvAlphaCut));
            u_ProbeBuffer.Store4(176u, cardMeta);
        }
    }
#endif

    uint neeTriIdx = NEEAT_INVALID_LIGHT_INDEX;
    if (!usedGBuffer && any(mat.emissive > 0.0f))
    {
        uint key = (instanceIndex << 10u) | (geometryIndex & 0x3FFu);
        uint slot = (key * 2654435761u) & 2047u;
        [unroll]
        for (uint p = 0u; p < 8u; ++p)
        {
            EmissiveGeomHashEntry e = t_EmissiveGeomHash[(slot + p) & 2047u];
            if (e.instAndGeom == 0xFFFFFFFFu)
                break;
            if (e.instAndGeom == key)
            {
                if (triangleIndex < e.triCount)
                    neeTriIdx = e.baseLightIndex + triangleIndex;
                break;
            }
        }
    }

    return PathTracer::Surface::make(sd, bsdf, neeTriIdx, NEEAT_INVALID_LIGHT_INDEX);
}

void Bridge::ExportSurface(const PathState path, PathTracer::Surface surface, float sceneLength, float3 motionVectors)
{
#if PATH_TRACER_MODE == PT_REFERENCE
    // `PathTracerHandleHit.hlsli:403` calls `ExportSurface` on every bounce in `PT_REFERENCE`.
    // Only export primary surface depth (`vertexIndex == 1`) so bounce 2+ never overwrites
    // `u_Depth` with <= 0 and falsely triggers `V2SkyHandoff`'s distant-horizon stock fallback.
    if (path.getVertexIndex() > 1)
        return;
#endif
    uint2 pixelPos = path.GetPixelPos();
#if !RTXPT_SKIP_STANDARD_OUTPUTS
    const bool useGBufferPrimary = (g_MiniConst.params2.z & 1u) != 0u;
    float depthOut = 0.0f;
    float3 mvOut = motionVectors;

    if (useGBufferPrimary && path.getVertexIndex() == 1
        && pixelPos.x < g_Const.ptConsts.imageWidth && pixelPos.y < g_Const.ptConsts.imageHeight)
    {
        float hwDepth = abs(t_RageDepth[pixelPos]);
        if (hwDepth > 0.0f && isfinite(hwDepth))
        {
            depthOut = hwDepth;
            // Only overwrite BuildLayers' exact pixel-space `motionVectors` when `t_RageMotion` is
            // actually bound (bit 21 = 2097152u); never clobber `u_MotionVectors` with `(0, 0)`!
            if ((g_MiniConst.params2.z & 2097152u) != 0u)
            {
                float2 mvScale = asfloat(g_MiniConst.params1.xy);
                mvOut = float3(t_RageMotion[pixelPos] * mvScale, 0.0f);
            }
        }
    }
    if (depthOut == 0.0f)
    {
        const Ray cameraRay = Bridge::computeCameraRay(pixelPos);
        float3 virtualWorldPos = cameraRay.origin + cameraRay.dir * sceneLength;
        float4 clipPos = mul(float4(virtualWorldPos, 1.0f), g_Const.view.matWorldToClip);
        depthOut = clipPos.z / max(abs(clipPos.w), 1e-6f);
        if (!(depthOut > 0.0f) || !isfinite(depthOut))
            depthOut = 1e-7f;
    }

    u_Depth[pixelPos] = depthOut;
    u_MotionVectors[pixelPos] = float4(mvOut, 0.0f);
    u_Throughput[pixelPos] = Pack_R11G11B10_FLOAT(saturate(path.GetThp()));
    if (g_Const.ptConsts.useReSTIRDI || g_Const.ptConsts.useReSTIRGI)
    {
        const Ray cameraRay = Bridge::computeCameraRay(pixelPos);
        const uint idxPingPong = (g_Const.ptConsts.frameIndex % 2u) == 0u ? 1u : 0u;
        const uint idx = GenericTSPixelToAddress(pixelPos, idxPingPong, g_Const.ptConsts.genericTSLineStride, g_Const.ptConsts.genericTSPlaneStride);
        PathTracerCollectedSurfaceData collected = CollectGBufferSurface(path, surface, cameraRay);
        // Terminal opaque delta mirrors/chrome reflectors (e.g. behind taillight lenses when `BuildDenoisingLayers`
        // stops exploring delta bounces) have `NonDeltaReflection == 0` so `CollectGBufferSurface` would
        // export `makeEmpty()`, causing ReSTIR DI & ReSTIR PT to leave them black. Clamp exported roughness
        // to `0.045` ONLY on non-transmissive delta mirrors (`SpecularTransmission < 0.1`), never glass panes!
        if (collected._isEmpty && surface.bsdf.data.SpecularTransmission() < (lpfloat)0.1f)
        {
            PathTracer::Surface exportSurf = surface;
            exportSurf.bsdf.data.SetRoughness(max(exportSurf.bsdf.data.Roughness(), (lpfloat)0.045f));
            collected = CollectGBufferSurface(path, exportSurf, cameraRay);
        }
        u_SurfaceData[idx] = RunCompress(collected);
    }
#endif
}

#endif // __PATH_TRACER_SURFACE_BRIDGE_DONUT_HLSLI__

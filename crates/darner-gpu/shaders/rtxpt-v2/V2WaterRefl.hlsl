// RTXPT v2 Native Path-Traced Ocean Water Reflection Pass (`V2WaterRefl.hlsl`).
// Runs directly in place of GTA VI's retired RAGE water reflection pipeline (`049459e0c78e0d50`,
// `11276d0c8bbe180a`, `6d7fe7745ab9c6d8`, `441c0b3940ddfa2d`), writing unweighted GGX VNDF
// path-traced reflection radiance `L_i(R)` in GTA VI's exact `R32_UINT` RGB9E5 format straight
// into `441c0b3940ddfa2d`'s reflection output (`u_WaterReflRgb9e5`) plus hit distance into
// `u_WaterHitTOut` for DLSS-RR specular motion vectors.
//
// GTA VI's own native water composite pixel shader then composites `u_WaterReflRgb9e5` with its
// exact dielectric Fresnel, multi-scattering grazing fade, foam masking, aerial perspective /
// horizon fog, underwater refraction, caustics, and transparent boats/glass over water.

#define NON_PATH_TRACING_PASS 1
#include "Bindings/ShaderResourceBindings.hlsli"
#include "Bindings/SharcBindings.hlsli"
#include "PathTracerBridgeDonut.hlsli"
#include "RageMaterial.hlsli"

// BUG-51: Per-pixel Near `SceneBVH` TLAS instance index (`0..32766`, `0xFFFF` = none/far/sky)
// bound at `u3` (`RP_UAV_OUT`) when bit 27 (`1u << 27u`) is set.
RWTexture2D<uint> u_ReflHitInst : register(u3);

inline float WaterHash01(uint2 px, uint salt)
{
    uint h = px.x * 1973u + px.y * 9277u + salt * 26699u;
    h = (h ^ (h >> 16u)) * 0x45d9f3bu;
    h = (h ^ (h >> 16u)) * 0x45d9f3bu;
    h = h ^ (h >> 16u);
    return (float)(h & 0x00FFFFFFu) * (1.0f / 16777216.0f);
}

// Reconstruct unjittered center-of-pixel ray direction & surface position for temporal history
// reprojection against unjittered `previousView.matWorldToClipNoOffset` (eliminating +/-0.5 px
// recursive bilinear diffusion on static water & glass reflections!).
inline bool ReconstructUnjitteredRayAndPos(uint2 px, float hwDepth, out float3 outDir, out float3 outPosW)
{
    outDir = float3(0.0f, 1.0f, 0.0f);
    outPosW = float3(0.0f, 0.0f, 0.0f);
    float2 uv = (float2(px) + 0.5f.xx) * g_Const.view.viewportSizeInv;
    float4 clip = float4(uv.x * 2.0f - 1.0f, 1.0f - uv.y * 2.0f, hwDepth, 1.0f);
    float4 world = mul(clip, g_Const.view.matClipToWorldNoOffset);
    if (abs(world.w) < 1e-6f)
        return false;
    outPosW = world.xyz / world.w;
    float3 d = outPosW - g_Const.ptConsts.camera.PosW;
    float len2 = dot(d, d);
    if (!(len2 > 1e-8f) || !all(isfinite(outPosW)))
        return false;
    outDir = d * rsqrt(len2);
    return true;
}

// Reconstruct camera-relative 3D water surface position from reverse-Z `t_RageWaterDepth`.
inline bool ReconstructWaterPosW(uint2 px, float waterDepth, out float3 outPosW, out float outDist)
{
    outPosW = float3(0.0f, 0.0f, 0.0f);
    outDist = 0.0f;
    if (!(waterDepth > 0.0f) || !isfinite(waterDepth))
        return false;
    float2 jit = g_Const.ptConsts.camera.Jitter;
    float2 uv = (float2(px) + 0.5f.xx + float2(-jit.x, jit.y)) * g_Const.view.viewportSizeInv;
    float4 clip = float4(uv.x * 2.0f - 1.0f, 1.0f - uv.y * 2.0f, waterDepth, 1.0f);
    float4 world = mul(clip, g_Const.view.matClipToWorldNoOffset);
    if (abs(world.w) < 1e-6f)
        return false;
    outPosW = world.xyz / world.w;
    outDist = length(outPosW - g_Const.ptConsts.camera.PosW);
    return all(isfinite(outPosW)) && isfinite(outDist) && outDist > 1e-3f;
}

// Exact GTA VI `CS_RayPrePass_Water` (`049459e0c78e0d50`, lines 472-750) isotropic Beckmann NDF
// half-vector sampling (`tan^2(theta) = -alpha^2 * ln(1 - u1 * (1 - lobeBias))`), symmetric around
// `waveN` with up to 4 retries when `dot(R, waveN) <= 0`.
// Unlike Heitz GGX VNDF — which strongly tilts visible microfacets toward the camera at grazing
// ocean angles (pushing `R.z` from 0.05 up to 0.25+ into the deep blue zenith and flying over
// low coastal islands) — GTA VI's water composite (`EnvBRDFApprox2`) expects unweighted radiance
// sampled symmetrically around `waveN` so grazing reflections stay anchored on the horizon,
// clouds, and coastal geometry.
inline float3 SampleRageWaterBeckmann(float3 waveN, float3 T, float3 B, float alpha, float2 u)
{
    const float lobeBias = 0.10f; // Matches GTA VI `CS_RayPrePass_Water` lobe trim (`1 - bias = 0.90`)
    float a2 = max(alpha * alpha, 1e-6f);
    float oneMinusU = max(1.0f - saturate(u.x) * (1.0f - lobeBias), 1e-5f);
    float cos2Theta = saturate(1.0f / (1.0f - a2 * log(oneMinusU)));
    float cosTheta = sqrt(cos2Theta);
    float sinTheta = sqrt(max(0.0f, 1.0f - cos2Theta));
    float phi = 6.28318530718f * u.y;
    return normalize(T * (sinTheta * cos(phi)) + B * (sinTheta * sin(phi)) + waveN * cosTheta);
}

// Bit-exact GTA VI RGB9E5 encoder matching `darner-shader/src/emit/lower/reflection_color.rs`.
inline uint EncodeRageRgb9e5(float3 rgb)
{
    if (!all(isfinite(rgb)))
        return 0u;
    rgb = clamp(rgb, 0.0f.xxx, 65408.0f.xxx);
    float top = max(rgb.r, max(rgb.g, rgb.b));
    if (top <= 0.0f)
        return 0u;
    uint expBits = asuint(top) >> 23u;
    int e = (expBits < 111u) ? 0 : (int)(expBits - 111u);
    float scale = asfloat((uint)(151 - e) << 23u);
    if (top * scale >= 511.5f)
    {
        e = min(e + 1, 31);
        scale = asfloat((uint)(151 - e) << 23u);
    }
    uint3 m = min((uint3)(rgb * scale + 0.5f.xxx), uint3(511u, 511u, 511u));
    return m.r | (m.g << 9u) | (m.b << 18u) | ((uint)e << 27u);
}

inline float WaterEnvBRDFApprox2(float f0, float alpha, float nDotV)
{
    nDotV = abs(nDotV);
    float4 X = float4(1.0f, nDotV, nDotV * nDotV, nDotV * nDotV * nDotV);
    float4 Y = float4(1.0f, alpha, alpha * alpha, alpha * alpha * alpha);
    float2x2 M1 = float2x2(0.99044f, -1.28514f, 1.29678f, -0.755907f);
    float3x3 M2 = float3x3(1.0f, 2.92338f, 59.4188f, 20.3225f, -27.0302f, 222.592f, 121.563f, 626.13f, 316.627f);
    float2x2 M3 = float2x2(0.0365463f, 3.32707f, 9.0632f, -9.04756f);
    float3x3 M4 = float3x3(1.0f, 3.59685f, -1.36772f, 9.04401f, -16.3174f, 9.22949f, 5.56589f, 19.7886f, -20.2123f);
    float bias = dot(mul(M1, X.xy), Y.xy) * rcp(dot(mul(M2, X.xyw), Y.xyw));
    float scale = dot(mul(M3, X.xy), Y.xy) * rcp(dot(mul(M4, X.xzw), Y.xyw));
    return saturate(bias + scale * f0);
}

// Exact retail `5dc3b25986622949` (`water_trans.asm:0009fc..001040`) live world-space ocean optical
// `sigma_s` / `sigma_t` / `g_rgb` evaluator for `V2GlassReflCS` (`t20`=near_s, `t31`=far_s,
// `t42`=near_t, `t57`=far_t; `t41`=live GPU-owned `cb14`, `cb16` bounds at `t_CloudShadowParams[optBase..+1]`).
inline void EvalLiveWaterOptics(
    float2 worldXY,
    uint optBase,
    out float3 outSigmaS,
    out float3 outSigmaT,
    out float3 outGRgb)
{
    float4 farB  = t_CloudShadowParams[optBase + 0u]; // [minX, minY, sizeX, sizeY]
    float4 nearB = t_CloudShadowParams[optBase + 1u]; // [minX, minY, sizeX, sizeY]
    float4 scSF  = t_CloudShadowParams[optBase + 2u]; // [scaleS.xyz, asfloat(flags)]
    float4 scTB  = t_CloudShadowParams[optBase + 3u]; // [scaleT.xyz, ovrBlend]
    float4 ovSG  = t_CloudShadowParams[optBase + 4u]; // [ovrS.xyz, g.x]
    float4 ovTG  = t_CloudShadowParams[optBase + 5u]; // [ovrT.xyz, g.y]
    float4 gTail = t_CloudShadowParams[optBase + 6u]; // [g.z, hasMaps, cb14ShiftBytes, hasCb14Gpu]

    float3 scaleS = scSF.xyz;
    uint flags = asuint(scSF.w);
    float3 scaleT = scTB.xyz;
    float ovrBlend = scTB.w;
    float3 ovrS = ovSG.xyz;
    float3 ovrT = ovTG.xyz;
    float3 gRgb = float3(ovSG.w, ovTG.w, gTail.x);
    if ((asuint(gTail.w) & 1u) != 0u)
    {
        uint cbOff = asuint(gTail.z);
        uint cbBytes = 0u;
        t_RageSssProfiles.GetDimensions(cbBytes);
        if (cbOff + 0x75Cu <= cbBytes)
        {
            float4 c700 = asfloat(t_RageSssProfiles.Load4(cbOff + 0x700u));
            float3 c710 = asfloat(t_RageSssProfiles.Load3(cbOff + 0x710u));
            uint4  u730 = t_RageSssProfiles.Load4(cbOff + 0x730u);
            float3 c740 = asfloat(t_RageSssProfiles.Load3(cbOff + 0x740u));
            float3 c750 = asfloat(t_RageSssProfiles.Load3(cbOff + 0x750u));
            float3 gScS = asfloat(u730.xyz);
            if (u730.w <= 0xFFFFu
                && all(isfinite(gScS)) && all(isfinite(c740)) && all(isfinite(c750))
                && all(isfinite(c700)) && all(isfinite(c710)))
            {
                ovrS = c700.xyz;
                ovrBlend = c700.w;
                ovrT = c710;
                scaleS = gScS;
                flags = u730.w;
                scaleT = c740;
                gRgb = c750;
            }
        }
    }

    bool useMaps = ((flags & 8u) != 0u) && (gTail.y > 0.5f)
        && abs(farB.z) > 1e-3f && abs(farB.w) > 1e-3f
        && abs(nearB.z) > 1e-3f && abs(nearB.w) > 1e-3f;

    float3 sigmaS = max(scaleS, 0.0f.xxx);
    float3 sigmaT = max(scaleT, 0.0f.xxx);
    if (useMaps)
    {
        float2 uvFar = float2((worldXY.x - farB.x) / farB.z, 1.0f - (worldXY.y - farB.y) / farB.w);
        float2 uvNear = float2((worldXY.x - nearB.x) / nearB.z, 1.0f - (worldXY.y - nearB.y) / nearB.w);
        float bx = abs(worldXY.x - (nearB.x + 0.5f * nearB.z)) / max(abs(0.5f * nearB.z), 1e-3f);
        float by = abs(worldXY.y - (nearB.y + 0.5f * nearB.w)) / max(abs(0.5f * nearB.w), 1e-3f);
        float bt = saturate((max(bx, by) - 0.8f) * 5.0f);
        float b = bt * bt * (3.0f - 2.0f * bt);
        float4 nearS = t_RageAlbedo.SampleLevel(s_LinearClampSampler, saturate(uvNear), 0.0f);
        float4 farS  = t_RageWater.SampleLevel(s_LinearClampSampler, saturate(uvFar), 0.0f);
        float4 nearT = t_AerialTrans2D.SampleLevel(s_LinearClampSampler, saturate(uvNear), 0.0f);
        float4 farT  = t_WaterTrans2D.SampleLevel(s_LinearClampSampler, saturate(uvFar), 0.0f);
        float4 rawS = lerp(nearS, farS, b);
        float4 rawT = lerp(nearT, farT, b);
        sigmaS = max(rawS.rgb * rawS.a, 0.0f.xxx);
        sigmaT = max(rawT.rgb * rawT.a, 0.0f.xxx);
        if ((flags & 40u) == 40u)
        {
            sigmaS *= max(scaleS, 0.0f.xxx);
            sigmaT *= max(scaleT, 0.0f.xxx);
        }
    }
    if ((flags & 16u) != 0u)
    {
        float ob = saturate(ovrBlend);
        sigmaS = lerp(sigmaS, max(ovrS, 0.0f.xxx), ob);
        sigmaT = lerp(sigmaT, max(ovrT, 0.0f.xxx), ob);
    }
    sigmaT = max(sigmaT, sigmaS);
    outSigmaS = all(isfinite(sigmaS)) ? sigmaS : float3(0.0f, 0.0f, 0.0f);
    outSigmaT = all(isfinite(sigmaT)) ? max(sigmaT, 1e-4f.xxx) : float3(0.1f, 0.1f, 0.1f);
    outGRgb = clamp(gRgb, -0.92f.xxx, 0.92f.xxx);
}

// Exact retail `5dc3b25986622949` (`water_trans.asm:001274..0015d8`) 3-octave HG water scattering phase.
inline float3 EvalWaterPhaseHG3(float cosTheta, float3 gRgb)
{
    float3 g1 = gRgb;
    float3 g2 = g1 * 0.5f;
    float3 g3 = g1 * 0.25f;
    float3 d1 = max(1.0f + g1 * g1 - 2.0f * g1 * cosTheta, 1e-4f.xxx);
    float3 d2 = max(1.0f + g2 * g2 - 2.0f * g2 * cosTheta, 1e-4f.xxx);
    float3 d3 = max(1.0f + g3 * g3 - 2.0f * g3 * cosTheta, 1e-4f.xxx);
    float3 p1 = (1.0f - g1 * g1) / (d1 * sqrt(d1));
    float3 p2 = (1.0f - g2 * g2) / (d2 * sqrt(d2));
    float3 p3 = (1.0f - g3 * g3) / (d3 * sqrt(d3));
    return p1 * 0.07957747f + p2 * 0.03978874f + p3 * 0.01989437f;
}

// Fast short-range local sky-visibility occlusion ray for reflected porch/dock/interior hits.
// When `requirePortal` is true (indoor MLO reflection hits), mirrors `Bridge::traceVisibilityRay`
// by requiring a `0x1000` MLO interior portal quad before accepting open outdoor sky — preventing
// behind-camera culled room walls from strobing +15,000 cd/m^2 blue daylight into indoor glass!
inline float WaterTraceSkyOcclusion(float3 origin, float3 dir, bool requirePortal = false)
{
    RayDesc oray;
    oray.Origin = origin;
    oray.Direction = dir;
    oray.TMin = 0.04f;
    oray.TMax = 18.0f;
#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> oq;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> oq;
#endif
    bool crossedPortal = false;
    oq.TraceRayInline(SceneBVH, requirePortal ? RAY_FLAG_NONE : RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH, 0xDFu, oray);
    while (oq.Proceed())
    {
        if (oq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
        {
            if (requirePortal)
            {
                uint candRoute = RageRouteIndex(oq.CandidateInstanceContributionToHitGroupIndex(), oq.CandidateGeometryIndex());
                if ((t_RageRouting.Load(candRoute * 116u) & 0x1000u) != 0u)
                    crossedPortal = true;
            }
            [branch] if (RageAlphaTest(
                oq.CandidateInstanceID(),
                oq.CandidateInstanceContributionToHitGroupIndex(),
                oq.CandidateGeometryIndex(),
                oq.CandidatePrimitiveIndex(),
                oq.CandidateTriangleBarycentrics(),
                0.25f,
                false))
            {
                oq.CommitNonOpaqueTriangleHit();
            }
        }
    }
    if (oq.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
        return 0.24f;
    if (requirePortal && !crossedPortal)
        return 0.0f;
    return 1.0f;
}

// Fast local-light shadow ray (`0xDF` on glass incl. `0x08|0x02` GI-only MLO interior shells,
// `0xD5` on water) so adjacent-room / exterior lamps never bleed through walls into microwave,
// terrarium, or window glass reflections on SHaRC cache miss.
inline bool WaterTraceLocalLightVisibility(float3 origin, float3 dir, float dist, bool clampHorizon, uint clipIdx = 0u)
{
    if (dist <= 0.08f)
        return true;
    bool hasRtShadow = true;
    float nearBias = 0.03f;
    if (clipIdx != 0u)
    {
        uint okW = t_RageLightClips[clipIdx - 1u].ownerKeysBias.w;
        if ((okW & (1u << 16u)) != 0u)
            hasRtShadow = ((okW & (1u << 20u)) != 0u);
        nearBias = max(RageLightShadowNearBias(clipIdx), 0.03f);
    }
    float backLim = hasRtShadow ? 0.25f : nearBias;
    RayDesc lray;
    lray.Origin = origin;
    lray.Direction = dir;
    lray.TMin = 0.03f;
    lray.TMax = max(0.04f, dist - nearBias);
#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> lq;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> lq;
#endif
    lq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, clampHorizon ? 0xD5u : 0xDFu, lray);
    while (lq.Proceed())
    {
        if (lq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
        {
            float ct = lq.CandidateTriangleRayT();
            uint cContrib = lq.CandidateInstanceContributionToHitGroupIndex();
            uint cGeom = lq.CandidateGeometryIndex();
            uint cRoute = RageRouteIndex(cContrib, cGeom);
            // Skip owner fixture (`has_rt_shadow`), clear `0x4000` glass containers/enclosures,
            // and bulb-exit back-faces within `backLim`.
            if (clipIdx != 0u && RageIsLightOwnerFixtureHit(clipIdx, lq.CandidateInstanceID(), cContrib))
                continue;
            if (!lq.CandidateTriangleFrontFace() && (dist - ct) < backLim)
                continue;
            if (RageGlassShadowTransmittance(cRoute, lq.CandidatePrimitiveIndex(), lq.CandidateTriangleBarycentrics(), true) > 0.25f)
                continue;
            float3 cHitPos = lray.Origin + lray.Direction * ct;
            [branch] if (RageAlphaTestShadow(
                lq.CandidateInstanceID(),
                cContrib,
                cGeom,
                lq.CandidatePrimitiveIndex(),
                lq.CandidateTriangleBarycentrics(),
                0.25f,
                cHitPos))
            {
                lq.CommitNonOpaqueTriangleHit();
            }
        }
    }
    if (lq.CommittedStatus() != COMMITTED_TRIANGLE_HIT)
        return true;
    float hitT = lq.CommittedRayT();
    uint hContrib = lq.CommittedInstanceContributionToHitGroupIndex();
    uint hGeom = lq.CommittedGeometryIndex();
    uint hRoute = RageRouteIndex(hContrib, hGeom);
    if (clipIdx != 0u && RageIsLightOwnerFixtureHit(clipIdx, lq.CommittedInstanceID(), hContrib))
        return true;
    if (!lq.CommittedTriangleFrontFace() && (dist - hitT) < backLim)
        return true;
    if (RageGlassShadowTransmittance(hRoute, lq.CommittedPrimitiveIndex(), lq.CommittedTriangleBarycentrics(), true) > 0.25f)
        return true;
    return false;
}

// Fast exact GTA VI sun shadow visibility ray (`0xF5` = `0xE5 | 0x10` outdoors; `0xFF` + required
// `0x1000` exterior portal crossing for `isIndoorHit` sealed MLO reflections so 93,900-lux outdoor
// sun never leaks through culled behind-camera MLO walls into indoor glass/tabletop reflections!).
inline bool WaterTraceSunVisibility(float3 origin, float3 sunDir, bool hasFarTlas, float nearTMin = 0.02f, bool isIndoorHit = false)
{
    RayDesc sray;
    sray.Origin = origin;
    sray.Direction = sunDir;
    sray.TMin = nearTMin;
    sray.TMax = 5000.0f;
#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> sq;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> sq;
#endif
    bool crossedPortal = false;
    sq.TraceRayInline(
        SceneBVH,
        isIndoorHit ? RAY_FLAG_NONE : RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH,
        isIndoorHit ? 0xFFu : 0xF5u,
        sray);
    while (sq.Proceed())
    {
        if (sq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
        {
            if (isIndoorHit)
            {
                uint cRoute = RageRouteIndex(
                    sq.CandidateInstanceContributionToHitGroupIndex(),
                    sq.CandidateGeometryIndex());
                if ((t_RageRouting.Load(cRoute * 116u) & 0x1000u) != 0u)
                    crossedPortal = true;
            }
            float3 hitPos = sray.Origin + sray.Direction * sq.CandidateTriangleRayT();
            [branch] if (RageAlphaTestShadow(
                sq.CandidateInstanceID(),
                sq.CandidateInstanceContributionToHitGroupIndex(),
                sq.CandidateGeometryIndex(),
                sq.CandidatePrimitiveIndex(),
                sq.CandidateTriangleBarycentrics(),
                0.25f,
                hitPos))
            {
                sq.CommitNonOpaqueTriangleHit();
            }
        }
    }
    if (sq.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
        return false;
    if (isIndoorHit && !crossedPortal)
        return false;
    if (hasFarTlas)
    {
        // Near `SceneBVH` already covers 0..150 m with full HD geometry; start `FarSceneBVH` at
        // 120 m so coarse SLOD building boxes never shadow nearby reflected trees/porches!
        sray.TMin = 120.0f;
        sray.TMax = 4096.0f;
        sq.TraceRayInline(FarSceneBVH, RAY_FLAG_NONE, 0xF5u, sray);
        while (sq.Proceed())
        {
            if (sq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
            {
                float3 hitPos = sray.Origin + sray.Direction * sq.CandidateTriangleRayT();
                [branch] if (RageAlphaTestShadow(
                    sq.CandidateInstanceID(),
                    sq.CandidateInstanceContributionToHitGroupIndex(),
                    sq.CandidateGeometryIndex(),
                    sq.CandidatePrimitiveIndex(),
                    sq.CandidateTriangleBarycentrics(),
                    0.5f,
                    hitPos))
                {
                    sq.CommitNonOpaqueTriangleHit();
                }
            }
        }
        if (sq.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
            return false;
    }
    return true;
}

// Decode far-world TLAS (`FarSceneBVH` / `scene0`) hit using ONLY shared `t_RageRouting[routeIdx]`
// + bindless `ibSlot`/`vbSlot`/`diffuseSrv` (never indexing Near-TLAS `t_RageInstances`/`t_RtInstanceOffsets`).
inline void ShadeFarTlasHit(
    uint instContrib,
    uint geomIdx,
    uint primIdx,
    float2 bary,
    float3x4 objToW,
    float3 R,
    float hitT,
    float3 hitPos,
    EnvMap env,
    float3 sunDir,
    float3 sunIrradPreExp,
    bool sunValid,
    bool hasFarTlas,
    out float3 outRad)
{
    uint routeIdx = RageRouteIndex(instContrib, geomIdx);
    uint routeBase = routeIdx * 116u;
    uint word0 = t_RageRouting.Load(routeBase);
    uint heapLim = RageViewHeapLimit();
    float3 albedo = float3(0.08f, 0.09f, 0.06f);
    float3 emissive = float3(0.0f, 0.0f, 0.0f);
    float3 shadeN = normalize(float3(-R.xy, 0.35f));
    uint vbSlot = 0u, vbShift = 0u, v0 = 0u, v1 = 0u, v2 = 0u;
    if (RageDecodeTriIndices(routeBase, primIdx, vbSlot, vbShift, v0, v1, v2))
    {
        float3 smoothN;
        if (RageComputeSmoothNormalFromIndices(vbSlot, vbShift, v0, v1, v2, bary, objToW, smoothN))
        {
            if (dot(smoothN, -R) < 0.0f)
                smoothN = -smoothN;
            shadeN = smoothN;
        }
        float2 uv;
        uint diffSlot = t_RageRouting.Load(routeBase + 52u) & 0x07FFFFFFu;
        bool hasUv = RageComputeUV(routeBase, vbSlot, vbShift, v0, v1, v2, bary, uv);
        float mip = clamp(log2(max(hitT * 0.12f, 1.0f)), 0.5f, 6.0f);
        if (diffSlot >= 16u && diffSlot < heapLim && hasUv)
        {
            Texture2D<float4> diffTex = ResourceDescriptorHeap[NonUniformResourceIndex(diffSlot)];
            float3 s = diffTex.SampleLevel(s_MaterialSampler, uv, mip).rgb;
            if (all(isfinite(s)))
                albedo = saturate(s);
            float3 tintRgb;
            if (RageEvaluate1DVertexPaletteTintFromIndices(routeBase, vbSlot, vbShift, v0, v1, v2, bary, tintRgb))
                albedo *= tintRgb;
        }
        // Decode emissives on distant FarSceneBVH meshes (skyline windows, harbor beacons, lit signs).
        if ((word0 & 0x4000u) != 0u)
        {
            uint rgWord = t_RageRouting.Load(routeBase + 92u);
            uint baWord = t_RageRouting.Load(routeBase + 96u);
            float3 gTint = float3(f16tof32(rgWord & 0xFFFFu), f16tof32(rgWord >> 16u), f16tof32(baWord & 0xFFFFu));
            float gInt = f16tof32(t_RageRouting.Load(routeBase + 64u) & 0xFFFFu);
            if (all(isfinite(gTint)) && isfinite(gInt) && gInt > 1e-4f)
            {
                float3 emTex = albedo;
                uint emSlot = ((word0 & 0x10000u) == 0u) ? (t_RageRouting.Load(routeBase + 108u) & 0x07FFFFFFu) : 0u;
                if (emSlot >= 16u && emSlot < heapLim && hasUv)
                {
                    Texture2D<float4> eTex = ResourceDescriptorHeap[NonUniformResourceIndex(emSlot)];
                    float3 es = eTex.SampleLevel(s_MaterialSampler, uv, mip).rgb;
                    if (all(isfinite(es)))
                        emTex = max(es, 0.0f.xxx);
                }
                emissive = max(emTex * max(gTint, 0.0f.xxx) * min(gInt, 16.0f), 0.0f.xxx);
            }
        }
        else if (routeIdx < 81920u && hasUv)
        {
            RageMaterialSidecar sc = t_RageMaterialSidecar[routeIdx];
            if ((sc.pbrPacked0 & 9u) == 9u && sc.diffuseSrvCheck == diffSlot)
            {
                uint emSlot = sc.emissiveSrv & 0x07FFFFFFu;
                if (emSlot >= 16u && emSlot < heapLim)
                {
                    Texture2D<float4> eTex = ResourceDescriptorHeap[NonUniformResourceIndex(emSlot)];
                    float3 es = eTex.SampleLevel(s_MaterialSampler, uv, mip).rgb;
                    if (all(isfinite(es)))
                        emissive = max(es, 0.0f.xxx);
                }
            }
        }
    }
    float3 lit = emissive;
    float3 horizonSky = float3(0.0f, 0.0f, 0.0f);
    if (Bridge::HasEnvMap())
    {
        float3 zenSky = env.Eval(float3(0.0f, 0.0f, 1.0f), 2.0f);
        float3 dirSky = env.Eval(normalize(shadeN + float3(0.0f, 0.0f, 0.75f)), 2.0f);
        float zenL = max(dot(zenSky, float3(0.2126f, 0.7152f, 0.0722f)), 0.01f);
        float dirL = dot(dirSky, float3(0.2126f, 0.7152f, 0.0722f));
        if (dirL > zenL * 2.5f)
            dirSky *= (zenL * 2.5f) / dirL;
        float hemiVis = saturate(0.5f + 0.5f * shadeN.z);
        lit += albedo * lerp(zenSky, dirSky, 0.25f) * (hemiVis * 0.35f);
        // Soft atmospheric horizon haze ONLY (clamped to <= 1.8x zenith luminance so the blazing
        // +50 HDR sunset sun disk never leaks into the haze in front of backlit mangrove islands!).
        horizonSky = env.Eval(normalize(float3(R.xy, max(R.z, 0.08f))), 4.0f);
        float horL = dot(horizonSky, float3(0.2126f, 0.7152f, 0.0722f));
        if (horL > zenL * 1.8f)
            horizonSky *= (zenL * 1.8f) / horL;
    }
    if (sunValid)
    {
        float sunNoL = saturate(dot(shadeN, sunDir));
        if (sunNoL > 0.0f)
        {
            float cloudTrans = RageEvalCloudShadow(hitPos);
            float lowSun = smoothstep(0.35f, 0.05f, sunDir.z);
            float backlit = saturate(dot(R, sunDir));
            float backlitOcc = lerp(1.0f, 0.08f, backlit * lowSun);
            if (cloudTrans > 0.001f && WaterTraceSunVisibility(hitPos + shadeN * 0.15f, sunDir, hasFarTlas))
            {
                lit += (albedo * 0.318309886f) * (sunNoL * cloudTrans * backlitOcc * 0.45f) * sunIrradPreExp;
            }
        }
    }
    float airTrans = exp(-max(hitT - 200.0f, 0.0f) * 0.00022f);
    outRad = lerp(horizonSky, lit, airTrans);
}

bool CamProbePointInSealedMloCanopy(float3 posW, out bool outHitCeil);

inline void TraceWaterRadianceSample(
    float3 waterPosW,
    float waterDepth,
    float waterDist,
    float3 waveN,
    float3 V,
    float rough,
    float2 u2,
    float3 sunDir,
    float3 sunIrradPreExp,
    bool sunValid,
    bool hasFarTlas,
    bool clampHorizon,
    float glassIntW,
    bool glassInMlo,
    bool isRefMode,
    out float3 outRadiance,
    out float outHitT,
    out uint outHitInst)
{
    outHitInst = 0xFFFFu;
    float alpha = max(rough * rough, 0.001f);
    // Keep moderate grazing tightening on ocean water (`0.45..1.0` with a `0.022` floor when
    // `alpha >= 0.022`): preserves tight vertical harbor/blimp reflection columns without crushing
    // near-horizon `y=508..516` rays flat into the dark 2.5 km shoreline in `FarSceneBVH`!
    float grazing = clampHorizon ? saturate(dot(waveN, V) * 4.0f) : 1.0f;
    float effAlpha = clampHorizon
        ? max(alpha * lerp(0.45f, 1.0f, grazing), min(alpha, 0.022f))
        : alpha;

    float3 upRef = (abs(waveN.z) < 0.99f) ? float3(0.0f, 0.0f, 1.0f) : float3(1.0f, 0.0f, 0.0f);
    float3 T = normalize(cross(upRef, waveN));
    float3 B = cross(waveN, T);

    // Match `CS_RayPrePass_Water` (`049459e0c78e0d50:673-750`): up to 4 retries if reflected ray dips
    // below the macroscopic wave surface (`dot(R, waveN) <= 0`), falling back to mirror reflection.
    float3 R = reflect(-V, waveN);
    if (effAlpha > 0.002f)
    {
        [unroll]
        for (uint attempt = 0u; attempt < 4u; ++attempt)
        {
            float2 ui = frac(u2 + float2(float(attempt) * 0.75487766f, float(attempt) * 0.56984029f));
            float3 H = SampleRageWaterBeckmann(waveN, T, B, effAlpha, ui);
            float3 candR = reflect(-V, H);
            if (dot(candR, waveN) > 0.0f)
            {
                R = candR;
                break;
            }
        }
    }

    // Clamp grazing reflected rays to stay just above the horizon (`R.z >= 0.005`) ONLY on ocean water;
    // vertical glass panes (sliding doors, windshields, storefronts) must reflect downward surfaces freely!
    const float waveVis = 1.0f;
    if (clampHorizon && R.z < 0.005f)
    {
        R = normalize(float3(R.xy, 0.005f));
    }

    RayDesc ray;
    // Keep water (`clampHorizon`) at 2-3 cm wave clearance, while flat glass panes (`!clampHorizon`)
    // use a tight 3.5 mm total clearance (1.5 mm + 2 mm TMin) so tabletop props (cups, bottles,
    // lamp bases sitting directly on glass tabletops) reflect cleanly all the way to their contact base!
    ray.Origin = clampHorizon
        ? (waterPosW + float3(0.0f, 0.0f, 0.03f) + waveN * 0.02f)
        : (waterPosW + waveN * 0.0015f);
    ray.Direction = R;
    ray.TMin = clampHorizon ? 0.05f : 0.002f;
    ray.TMax = 1000.0f;

#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> rq;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> rq;
#endif
    // Include `0x20` mid-range coastal rocks/impostors/cards (`0xFFu`) on BOTH water and glass:
    // retail `6d7fe7745ab9c6d8` never rejects `routeFlags & 0x110` 3D tree/shrub impostor crowns,
    // while `RageAlphaTestGlass` keeps `< 40 m` close-range shadow-only cards excluded!
    // Also mirror `6d7fe7745ab9c6d8:1126-1145`: record nearest live BVH water surface (`word0 & 0x0200`)
    // without stopping the ray so `rq` continues through water to commit underwater sand & rocks!
    // Height-correlated Smith GGX + diffuse BRDF for reflected hits (so pure metallic brass/gold
    // lamp bases, chrome, and glossy tabletops reflect real specular highlights instead of black!).
    float bvhWaterT = 65504.0f;
    bool reflCrossedPortal = false;
    // BUG-47 (retail `08e50a38`/`6d7fe774`): sideband-track the nearest non-emissive `0x4000`
    // architectural/vehicle glass pane crossed by a reflection ray (`!clampHorizon`) without
    // committing it, so the ray continues to shade the car interior AND composites a crisp
    // 2nd-bounce Fresnel reflection off the car window!
    float bestGlassT = 65504.0f;
    uint bestGlassInstIdx = 0u;
    uint bestGlassInstContrib = 0u;
    uint bestGlassGeomIdx = 0u;
    uint bestGlassPrimIdx = 0u;
    float2 bestGlassBary = float2(0.0f, 0.0f);
    float3x4 bestGlassObjToW = (float3x4)0;
    bool bestGlassFrontFace = true;
    uint bestGlassRoute = 0u;
    rq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xFFu, ray);
    while (rq.Proceed())
    {
        if (rq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
        {
            float candT = rq.CandidateTriangleRayT();
            float3 cHitPos = ray.Origin + R * candT;
            if (!clampHorizon)
            {
                uint cRoute = RageRouteIndex(
                    rq.CandidateInstanceContributionToHitGroupIndex(),
                    rq.CandidateGeometryIndex());
                uint cWord0 = t_RageRouting.Load(cRoute * 116u);
                if ((cWord0 & 0x1000u) != 0u)
                    reflCrossedPortal = true;
                if ((cWord0 & 0x0200u) != 0u)
                {
                    if (candT > 0.05f && candT < bvhWaterT)
                        bvhWaterT = candT;
                    continue;
                }
                if ((cWord0 & 0x4000u) != 0u && (cWord0 & 0x20000u) == 0u)
                {
                    if (candT > 0.05f && candT < bestGlassT && candT < 250.0f)
                    {
                        bestGlassT = candT;
                        bestGlassInstIdx = rq.CandidateInstanceIndex();
                        bestGlassInstContrib = rq.CandidateInstanceContributionToHitGroupIndex();
                        bestGlassGeomIdx = rq.CandidateGeometryIndex();
                        bestGlassPrimIdx = rq.CandidatePrimitiveIndex();
                        bestGlassBary = rq.CandidateTriangleBarycentrics();
                        bestGlassObjToW = rq.CandidateObjectToWorld3x4();
                        bestGlassFrontFace = rq.CandidateTriangleFrontFace();
                        bestGlassRoute = cRoute;
                    }
                    continue;
                }
            }
            bool passAlpha = clampHorizon
                ? RageAlphaTestShadow(
                    rq.CandidateInstanceID(),
                    rq.CandidateInstanceContributionToHitGroupIndex(),
                    rq.CandidateGeometryIndex(),
                    rq.CandidatePrimitiveIndex(),
                    rq.CandidateTriangleBarycentrics(),
                    0.25f,
                    cHitPos)
                : RageAlphaTestGlass(
                    rq.CandidateInstanceID(),
                    rq.CandidateInstanceContributionToHitGroupIndex(),
                    rq.CandidateGeometryIndex(),
                    rq.CandidatePrimitiveIndex(),
                    rq.CandidateTriangleBarycentrics(),
                    0.25f,
                    cHitPos,
                    candT);
            [branch] if (passAlpha)
            {
                rq.CommitNonOpaqueTriangleHit();
            }
        }
    }

    EnvMap env = Bridge::CreateEnvMap();
    float3 reflRad = float3(0.0f, 0.0f, 0.0f);

    // For vertical glass reflections (`!clampHorizon`), prefer GTA VI's live BVH water-surface hit
    // (`word0 & 0x0200`, accurately covering coastal shelves at Z = +0.14..+0.34 m!) and fall back
    // to the analytic open-ocean plane (`waterZRel = -eye_world.z`) beyond the Near-TLAS water mesh.
    // Never intersect the infinite outdoor analytic ocean plane from inside a sealed MLO interior
    // room (`!glassInMlo`), preventing motel/house glass props (e.g. floor water pitcher, nightstand
    // glass) from reflecting a fake sunlit blue ocean right through indoor floors!
    const bool hasAnalyticOcean = !clampHorizon && !glassInMlo && ((g_MiniConst.params2.z & 1024u) != 0u);
    const float waterZRel = asfloat(g_MiniConst.params3.x);
    bool hitAnalyticOcean = false;
    float tOcean = 65504.0f;
    if (hasAnalyticOcean)
    {
        float candWaterT = 65504.0f;
        if (bvhWaterT < 4000.0f)
        {
            candWaterT = bvhWaterT;
        }
        else if (ray.Origin.z > waterZRel + 0.02f && R.z < -1e-4f)
        {
            float tw = (waterZRel - ray.Origin.z) / R.z;
            if (tw > 0.05f && tw < 4000.0f)
                candWaterT = tw;
        }
        bool beforeNearHit = (rq.CommittedStatus() != COMMITTED_TRIANGLE_HIT) || (candWaterT < rq.CommittedRayT());
        if (candWaterT < 4000.0f && beforeNearHit)
        {
            hitAnalyticOcean = true;
            tOcean = candWaterT;
        }
    }

    if (hitAnalyticOcean)
    {
        outHitT = tOcean;
        float3 oceanPos = ray.Origin + R * tOcean;
        float2 wxy = oceanPos.xy + asfloat(g_MiniConst.params3.yz);
        float distFade = saturate(1.0f - tOcean * 0.00035f);
        float3 oWaveN = RageEvalAnalyticWaterNormal(wxy, asfloat(g_MiniConst.params3.w), distFade);
        float3 oV = -R;
        float oNoV = max(dot(oV, oWaveN), 0.01f);
        // Match GTA VI's non-reflected ocean (`PS_ResolveDeferred_0`, `water_surface.bin` rough 0.13..0.33):
        // rough `WaterEnvBRDFApprox2` keeps grazing Fresnel ~0.35..0.55 instead of mirror Schlick 0.85..0.95,
        // letting shallow underwater sunlit sand, rocks & vivid emerald-turquoise Leonida water shine through!
        float oRough = lerp(0.14f, 0.28f, saturate(tOcean * 0.002f));
        float fWater = WaterEnvBRDFApprox2(0.02f, oRough * oRough, oNoV);
        float3 oReflDir = reflect(R, oWaveN);
        if (oReflDir.z < 0.005f)
            oReflDir = normalize(float3(oReflDir.xy, 0.005f));

        // 1. Capture underwater seabed / sunlit sand / submerged coastal rocks using exact Snell
        //    refraction (`eta = 1/1.333`, bending grazing reflection rays steeply downward into the
        //    actual submerged bottom beneath `oceanPos` instead of marching 15x too far at -0.04 slope!).
        //    Fall back to the already-committed unrefracted `rq` hit (with Snell-corrected optical
        //    path length) when the seabed sits beyond short-range `TMax = 24 m` or near-grazing edge.
        bool prevHasSeabed = (rq.CommittedStatus() == COMMITTED_TRIANGLE_HIT) && (rq.CommittedRayT() > tOcean);
        float prevSbT = prevHasSeabed ? rq.CommittedRayT() : 0.0f;
        uint prevSbInst = prevHasSeabed ? rq.CommittedInstanceIndex() : 0u;
        uint prevSbContrib = prevHasSeabed ? rq.CommittedInstanceContributionToHitGroupIndex() : 0u;
        uint prevSbGeom = prevHasSeabed ? rq.CommittedGeometryIndex() : 0u;
        uint prevSbPrim = prevHasSeabed ? rq.CommittedPrimitiveIndex() : 0u;
        float2 prevSbBary = prevHasSeabed ? rq.CommittedTriangleBarycentrics() : float2(0.0f, 0.0f);
        float3x4 prevSbObjToW = prevHasSeabed ? rq.CommittedObjectToWorld3x4() : (float3x4)0;

        bool hasWaterOptics = ((g_MiniConst.params2.z & 2097152u) != 0u);
        bool hasSeabed = false;
        float waterPathLen = 80.0f;
        float seabedDepth = 12.0f;
        float3 seabedLit = float3(0.0f, 0.0f, 0.0f);
        if (hasWaterOptics)
        {
            float3 refrN = (dot(oWaveN, -R) > 0.05f && oWaveN.z > 0.5f) ? oWaveN : float3(0.0f, 0.0f, 1.0f);
            float3 rRefr = refract(R, refrN, 0.75f);
            if (!all(isfinite(rRefr)) || rRefr.z > -0.25f)
                rRefr = refract(R, float3(0.0f, 0.0f, 1.0f), 0.75f);
            if (!all(isfinite(rRefr)) || rRefr.z > -0.25f)
                rRefr = normalize(float3(R.xy * 0.75f, -0.6614f));

            RayDesc sbr;
            sbr.Origin = oceanPos - float3(0.0f, 0.0f, 0.02f);
            sbr.Direction = rRefr;
            sbr.TMin = 0.02f;
            sbr.TMax = 24.0f;
            rq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xFFu, sbr);
            while (rq.Proceed())
            {
                if (rq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
                {
                    uint sbCandRoute = RageRouteIndex(
                        rq.CandidateInstanceContributionToHitGroupIndex(),
                        rq.CandidateGeometryIndex());
                    uint sbCandW0 = t_RageRouting.Load(sbCandRoute * 116u);
                    if ((sbCandW0 & 0x0200u) != 0u)
                        continue;
                    float sbCandT = rq.CandidateTriangleRayT();
                    [branch] if (RageAlphaTestGlass(
                        rq.CandidateInstanceID(),
                        rq.CandidateInstanceContributionToHitGroupIndex(),
                        rq.CandidateGeometryIndex(),
                        rq.CandidatePrimitiveIndex(),
                        rq.CandidateTriangleBarycentrics(),
                        0.25f,
                        sbr.Origin + rRefr * sbCandT,
                        tOcean + sbCandT))
                    {
                        rq.CommitNonOpaqueTriangleHit();
                    }
                }
            }

            float3 sbPos = oceanPos;
            float3 sbRayDir = rRefr;
            uint sbInst = 0u, sbContrib = 0u, sbGeom = 0u, sbPrim = 0u;
            float2 sbBary = float2(0.0f, 0.0f);
            float3x4 sbObjToW = (float3x4)0;
            float sbFullDist = tOcean;
            if (rq.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
            {
                hasSeabed = true;
                float refrT = rq.CommittedRayT();
                sbPos = sbr.Origin + rRefr * refrT;
                waterPathLen = max(refrT, 0.05f);
                seabedDepth = max(oceanPos.z - sbPos.z, 0.03f);
                sbInst = rq.CommittedInstanceIndex();
                sbContrib = rq.CommittedInstanceContributionToHitGroupIndex();
                sbGeom = rq.CommittedGeometryIndex();
                sbPrim = rq.CommittedPrimitiveIndex();
                sbBary = rq.CommittedTriangleBarycentrics();
                sbObjToW = rq.CommittedObjectToWorld3x4();
                sbFullDist = tOcean + refrT;
            }
            else if (prevHasSeabed)
            {
                hasSeabed = true;
                sbPos = ray.Origin + R * prevSbT;
                seabedDepth = max(oceanPos.z - sbPos.z, 0.05f);
                // Snell-corrected optical path length (air->water max refraction angle 48.6 deg -> cos >= 0.6614).
                waterPathLen = max(seabedDepth / max(-rRefr.z, 0.6614f), 0.05f);
                sbRayDir = R;
                sbInst = prevSbInst;
                sbContrib = prevSbContrib;
                sbGeom = prevSbGeom;
                sbPrim = prevSbPrim;
                sbBary = prevSbBary;
                sbObjToW = prevSbObjToW;
                sbFullDist = prevSbT;
            }

            if (hasSeabed)
            {
                float3 sbt0 = sbPos, sbt1 = sbPos, sbt2 = sbPos;
                float3 sbFaceN = float3(0.0f, 0.0f, 1.0f);
                bool sbHasV = RageLoadTriangleVerticesW(sbInst, sbGeom, sbPrim, sbObjToW, sbt0, sbt1, sbt2, sbFaceN);
                if (sbHasV && dot(sbFaceN, -sbRayDir) < 0.0f)
                    sbFaceN = -sbFaceN;

                uint sbRoute = RageRouteIndex(sbContrib, sbGeom);
                float sbMip = clamp(log2(max(sbFullDist * 0.25f, 1.0f)), 1.0f, 6.0f);
                RageDecodedMaterial sbMat;
                bool sbSampled = false;
                uint sbRej = 0u;
                RageDecodeSecondarySurface(
                    sbInst, sbGeom, sbPrim, sbBary, sbObjToW, sbRayDir,
                    sbHasV, sbt0, sbt1, sbt2, sbFaceN, sbRoute, sbMip, false,
                    sbMat, sbSampled, sbRej);

                seabedLit = sbMat.emissive;
                if (Bridge::HasEnvMap())
                {
                    float3 sbSky = env.Eval(float3(0.0f, 0.0f, 1.0f), 3.0f);
                    float sbHemi = saturate(0.5f + 0.5f * sbMat.normalW.z);
                    seabedLit += sbMat.diffuse * sbSky * (sbHemi * 0.65f);
                }
                if (sunValid)
                {
                    float sbNoL = saturate(dot(sbMat.normalW, sunDir));
                    if (sbNoL > 0.0f)
                    {
                        float sbCloud = RageEvalCloudShadow(sbPos);
                        if (sbCloud > 0.001f && WaterTraceSunVisibility(sbPos + sbFaceN * 0.04f, sunDir, hasFarTlas))
                            seabedLit += (sbMat.diffuse * 0.318309886f) * (sbNoL * sbCloud) * sunIrradPreExp;
                    }
                }
            }
        }

        // 2. Evaluate exact retail `5dc3b25986622949` Beer-Lambert transmittance + Frostbite/Hillaire
        //    underwater single-scatter integral from GTA VI's live `cb14`/`cb27` + 4 biome maps!
        float3 waterTransCol = float3(0.0f, 0.0f, 0.0f);
        if (hasWaterOptics)
        {
            uint optLightStride = (!clampHorizon && ((g_MiniConst.params2.z & 4194304u) != 0u)) ? 4u : 3u;
            uint optBase = 7u + min(asuint(t_CloudShadowParams[6].x), 128u) * optLightStride;
            float3 sigmaS, sigmaT, gRgb;
            EvalLiveWaterOptics(wxy, optBase, sigmaS, sigmaT, gRgb);
            float3 T = exp(-sigmaT * waterPathLen);
            float avgDepth = hasSeabed ? (0.5f * seabedDepth) : 3.5f;
            float avgSunPath = avgDepth / max(sunDir.z, 0.20f);
            float3 sunDown = float3(0.0f, 0.0f, 0.0f);
            if (sunValid)
            {
                float wCloud = RageEvalCloudShadow(oceanPos);
                float3 phaseHG3 = EvalWaterPhaseHG3(dot(R, sunDir), gRgb);
                sunDown = sunIrradPreExp * (wCloud * phaseHG3) * exp(-sigmaT * avgSunPath);
            }
            float3 skyDown = Bridge::HasEnvMap()
                ? (env.Eval(float3(0.0f, 0.0f, 1.0f), 3.0f) * 0.318309886f * exp(-sigmaT * avgDepth))
                : float3(0.0f, 0.0f, 0.0f);
            float3 lInscatter = sigmaS * (sunDown + skyDown) * (1.0f - T) / max(sigmaT, 1e-4f.xxx);
            if (hasSeabed)
            {
                // Attenuate sunlight reaching the seabed through the vertical water column too.
                float sbSunPath = seabedDepth / max(sunDir.z, 0.20f);
                float3 sbT = exp(-sigmaT * (waterPathLen + sbSunPath));
                waterTransCol = seabedLit * sbT + lInscatter;
            }
            else
            {
                waterTransCol = lInscatter;
            }
        }
        else if (Bridge::HasEnvMap())
        {
            waterTransCol = env.Eval(float3(R.xy, -max(abs(R.z), 0.15f)), 3.0f);
        }

        // 3. True 2nd-bounce path-traced reflection IN the reflected ocean (`glass -> water -> world`):
        //    traces `oReflDir` against Near `SceneBVH` (boats, coastal trees, docks, shorelines) and
        //    `FarSceneBVH` (distant mangrove islands & skyline) before falling back to sky+clouds!
        float3 waterReflCol = Bridge::HasEnvMap() ? env.Eval(oReflDir, 1.0f) : float3(0.0f, 0.0f, 0.0f);
        RayDesc wr;
        wr.Origin = oceanPos + float3(0.0f, 0.0f, 0.05f);
        wr.Direction = oReflDir;
        wr.TMin = 0.05f;
        wr.TMax = 1000.0f;
        rq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xFFu, wr);
        while (rq.Proceed())
        {
            if (rq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
            {
                float3 wCandPos = wr.Origin + oReflDir * rq.CandidateTriangleRayT();
                [branch] if (RageAlphaTestShadow(
                    rq.CandidateInstanceID(),
                    rq.CandidateInstanceContributionToHitGroupIndex(),
                    rq.CandidateGeometryIndex(),
                    rq.CandidatePrimitiveIndex(),
                    rq.CandidateTriangleBarycentrics(),
                    0.25f,
                    wCandPos))
                {
                    rq.CommitNonOpaqueTriangleHit();
                }
            }
        }
        if (rq.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
        {
            float wHitT = rq.CommittedRayT();
            float3 wHitPos = wr.Origin + oReflDir * wHitT;
            uint wInstIdx = rq.CommittedInstanceIndex();
            uint wInstContrib = rq.CommittedInstanceContributionToHitGroupIndex();
            uint wGeomIdx = rq.CommittedGeometryIndex();
            uint wPrimIdx = rq.CommittedPrimitiveIndex();
            float2 wBary = rq.CommittedTriangleBarycentrics();
            float3x4 wObjToW = rq.CommittedObjectToWorld3x4();

            float3 wt0 = wHitPos, wt1 = wHitPos, wt2 = wHitPos;
            float3 wFaceN = -oReflDir;
            bool wHasVerts = RageLoadTriangleVerticesW(wInstIdx, wGeomIdx, wPrimIdx, wObjToW, wt0, wt1, wt2, wFaceN);
            if (wHasVerts && dot(wFaceN, -oReflDir) < 0.0f)
                wFaceN = -wFaceN;

            uint wRouteIdx = RageRouteIndex(wInstContrib, wGeomIdx);
            bool wIsBackFace = !rq.CommittedTriangleFrontFace();
            bool wIsImpostor = (t_RageRouting.Load(wRouteIdx * 116u + 4u) & 0x110u) != 0u;
            float wMip = clamp(log2(max((tOcean + wHitT) * 0.12f, 1.0f)), 0.5f, 5.5f);
            RageDecodedMaterial wMat;
            bool wSampled = false;
            uint wReject = 0u;
            RageDecodeSecondarySurface(
                wInstIdx, wGeomIdx, wPrimIdx, wBary, wObjToW, oReflDir,
                wHasVerts, wt0, wt1, wt2, wFaceN, wRouteIdx, wMip, true,
                wMat, wSampled, wReject, wIsBackFace, rq.CommittedInstanceID());

            float3 wLit = wMat.emissive;
            if (Bridge::HasEnvMap())
            {
                float3 wHemiDir = normalize(wMat.normalW + float3(0.0f, 0.0f, 0.75f));
                float3 wZen = env.Eval(float3(0.0f, 0.0f, 1.0f), 2.0f);
                float3 wDir = env.Eval(wHemiDir, 2.0f);
                float wZenL = max(dot(wZen, float3(0.2126f, 0.7152f, 0.0722f)), 0.01f);
                float wDirL = dot(wDir, float3(0.2126f, 0.7152f, 0.0722f));
                if (wDirL > wZenL * 2.5f)
                    wDir *= (wZenL * 2.5f) / wDirL;
                float wHemiVis = saturate(0.5f + 0.5f * wMat.normalW.z);
                float wCanopyAo = wIsImpostor ? lerp(0.35f, 1.0f, saturate(wMat.darnerAux)) : ((wMat.translucency > 0.05f) ? 0.42f : 0.70f);
                wLit += wMat.diffuse * lerp(wZen, wDir, 0.25f) * (wHemiVis * wCanopyAo);
            }
            if (sunValid)
            {
                float wSunNoL = saturate(dot(wMat.normalW, sunDir));
                float wBackNoL = wIsImpostor ? (saturate(dot(-wMat.normalW, sunDir)) * wMat.translucency * 0.5f) : 0.0f;
                if (wSunNoL > 0.0f || wBackNoL > 0.0f)
                {
                    float wCloud = RageEvalCloudShadow(wHitPos);
                    if (wCloud > 0.001f && WaterTraceSunVisibility(wHitPos + wFaceN * 0.04f, sunDir, hasFarTlas, wIsImpostor ? 2.0f : 0.02f))
                        wLit += (wMat.diffuse * 0.318309886f) * ((wSunNoL + wBackNoL) * wCloud) * sunIrradPreExp;
                }
            }
            float wAir = exp(-max(wHitT - 150.0f, 0.0f) * 0.00035f);
            waterReflCol = lerp(waterReflCol, wLit, wAir);
        }
        else if (hasFarTlas)
        {
            RayDesc wfr = wr;
            wfr.TMin = (tOcean < 80.0f) ? max(100.0f - tOcean, 10.0f) : 0.5f;
            wfr.TMax = 10000.0f;
            rq.TraceRayInline(FarSceneBVH, RAY_FLAG_NONE, 0xFFu, wfr);
            while (rq.Proceed())
            {
                if (rq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
                {
                    float3 wCandPos = wfr.Origin + oReflDir * rq.CandidateTriangleRayT();
                    [branch] if (RageAlphaTestShadow(
                        rq.CandidateInstanceID(),
                        rq.CandidateInstanceContributionToHitGroupIndex(),
                        rq.CandidateGeometryIndex(),
                        rq.CandidatePrimitiveIndex(),
                        rq.CandidateTriangleBarycentrics(),
                        1.0f,
                        wCandPos))
                    {
                        rq.CommitNonOpaqueTriangleHit();
                    }
                }
            }
            if (rq.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
            {
                float wfHitT = rq.CommittedRayT();
                float3 wfHitPos = wfr.Origin + oReflDir * wfHitT;
                float3 farHitRad;
                ShadeFarTlasHit(
                    rq.CommittedInstanceContributionToHitGroupIndex(),
                    rq.CommittedGeometryIndex(),
                    rq.CommittedPrimitiveIndex(),
                    rq.CommittedTriangleBarycentrics(),
                    rq.CommittedObjectToWorld3x4(),
                    oReflDir,
                    tOcean + wfHitT,
                    wfHitPos,
                    env,
                    sunDir,
                    sunIrradPreExp,
                    sunValid,
                    hasFarTlas,
                    farHitRad);
                // Smooth horizon haze so distant (> 400 m) 2nd-bounce SLOD islands don't form a dark band.
                float wfAir = exp(-max(tOcean + wfHitT - 300.0f, 0.0f) * 0.00055f);
                waterReflCol = lerp(waterReflCol, farHitRad, wfAir);
            }
        }

        // 4. Shadowed Beckmann direct sun specular glint on reflected ocean ripples (matching `V2WaterReflCS`).
        float3 sunGlint = float3(0.0f, 0.0f, 0.0f);
        if (sunValid && sunDir.z > 0.01f)
        {
            float wNoL = dot(oWaveN, sunDir);
            if (wNoL > 0.0f)
            {
                float3 H = normalize(sunDir + oV);
                float nDotH = saturate(dot(oWaveN, H));
                float vDotH = saturate(dot(oV, H));
                float a = max(oRough * oRough, 0.004f);
                float a2 = a * a;
                float nDotH2 = max(nDotH * nDotH, 1e-4f);
                float D = exp((nDotH2 - 1.0f) / (a2 * nDotH2)) / (3.14159265f * a2 * nDotH2 * nDotH2);
                if (D > 1e-4f)
                {
                    float gV = oNoV / max(oNoV * (1.0f - a * 0.5f) + a * 0.5f, 1e-3f);
                    float gL = wNoL / max(wNoL * (1.0f - a * 0.5f) + a * 0.5f, 1e-3f);
                    float fh = 1.0f - vDotH;
                    float fh2 = fh * fh;
                    float F = 0.02f + 0.98f * (fh2 * fh2 * fh);
                    float wCloud = RageEvalCloudShadow(oceanPos);
                    if (wCloud > 0.001f && WaterTraceSunVisibility(oceanPos + float3(0.0f, 0.0f, 0.05f), sunDir, hasFarTlas))
                    {
                        sunGlint = sunIrradPreExp * (wCloud * F * D * gV * gL / max(4.0f * oNoV, 1e-3f));
                        float maxG = max(sunGlint.r, max(sunGlint.g, sunGlint.b));
                        if (maxG > 80.0f)
                            sunGlint *= 80.0f / maxG;
                    }
                }
            }
        }

        reflRad = waterReflCol * fWater + waterTransCol * (1.0f - fWater) + sunGlint;
        if (Bridge::HasEnvMap() && tOcean > 200.0f)
        {
            float3 horSky = env.Eval(normalize(float3(R.xy, max(abs(R.z), 0.04f))), 3.0f);
            float oAir = exp(-max(tOcean - 200.0f, 0.0f) * 0.00045f);
            reflRad = lerp(horSky, reflRad, oAir);
        }
    }
    else if (rq.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
    {
        outHitT = rq.CommittedRayT();
        float3 hitPos = ray.Origin + R * outHitT;
        uint instIdx = rq.CommittedInstanceIndex();
        outHitInst = instIdx;
        uint instContrib = rq.CommittedInstanceContributionToHitGroupIndex();
        uint geomIdx = rq.CommittedGeometryIndex();
        uint primIdx = rq.CommittedPrimitiveIndex();
        float2 bary = rq.CommittedTriangleBarycentrics();
        float3x4 objToW = rq.CommittedObjectToWorld3x4();

        float3 triW0 = hitPos, triW1 = hitPos, triW2 = hitPos;
        float3 faceN = -R;
        bool hasTriVerts = RageLoadTriangleVerticesW(instIdx, geomIdx, primIdx, objToW, triW0, triW1, triW2, faceN);
        if (hasTriVerts)
        {
            if (dot(faceN, -R) < 0.0f)
                faceN = -faceN;
        }

        uint routeIdx = RageRouteIndex(instContrib, geomIdx);
        bool isBackFace = !rq.CommittedTriangleFrontFace();
        bool isImpostorHit = (t_RageRouting.Load(routeIdx * 116u + 4u) & 0x110u) != 0u;
        // BUG-47: True ray-cone mip calculation instead of hard 1.0 floor (Mip 0.0-0.5 on sharp windows!).
        float glassSpread = max(g_Const.ptConsts.camera.PixelConeSpreadAngle, 0.0005f);
        float waterMip = clamp(
            log2(max((waterDist + outHitT) * (glassSpread + rough * 0.35f) * 64.0f, 1.0f)),
            0.0f,
            5.0f);
        RageDecodedMaterial secMat;
        bool sampledTex = false;
        uint rejectMask = 0u;
        RageDecodeSecondarySurface(
            instIdx,
            geomIdx,
            primIdx,
            bary,
            objToW,
            R,
            hasTriVerts,
            triW0,
            triW1,
            triW2,
            faceN,
            routeIdx,
            waterMip,
            true,
            secMat,
            sampledTex,
            rejectMask,
            isBackFace,
            rq.CommittedInstanceID());
        float3 albedo = secMat.diffuse;
        float3 shadeN = secMat.normalW;
        // BUG-47: Raise SHaRC cache blend threshold (`0.45..0.70`) so smooth/lightly-dusty motel &
        // car windows preserve crisp high-res BVH textures instead of coarse SHaRC voxels!
        float sharcBlend = (!clampHorizon && ((g_MiniConst.params2.z & 524288u) != 0u) && g_Const.ptConsts.sharc.EntriesNum > 0)
            ? smoothstep(0.45f, 0.70f, rough) : 0.0f;
        float3 sharcCacheRad = float3(0.0f, 0.0f, 0.0f);
        bool hasSharc = false;
        if (sharcBlend > 1e-3f)
        {
            SharcParameters sp = GetSharcParameters(g_Const.ptConsts.sharc);
            float toCache = (isfinite(g_Const.ptConsts.sharc.CameraPosition.w) && g_Const.ptConsts.sharc.CameraPosition.w > 1e-4f)
                ? g_Const.ptConsts.sharc.CameraPosition.w : 1.0f;
            float fromCache = (isfinite(g_Const.ptConsts.sharc.CameraPositionPrev.w) && g_Const.ptConsts.sharc.CameraPositionPrev.w > 1e-4f)
                ? g_Const.ptConsts.sharc.CameraPositionPrev.w : 1.0f;
            float3 specFAvg = secMat.specularF0 + (1.0f - secMat.specularF0) * 0.047619f;
            float specFAvgLum = dot(specFAvg, float3(0.2126f, 0.7152f, 0.0722f));
            SharcHitData shd;
            shd.positionWorld = hitPos + sp.hashGridParameters.cameraPosition;
            shd.normalWorld = faceN;
            shd.materialDemodulation = max(albedo, 0.05f.xxx) + max(secMat.specularF0, 0.02f.xxx) * specFAvgLum;
            shd.emissive = secMat.emissive * toCache;
            float3 sharcRad = float3(0.0f, 0.0f, 0.0f);
            if (SharcGetCachedRadiance(sp, shd, sharcRad, false) && all(isfinite(sharcRad)) && any(sharcRad > 1e-5f))
            {
                sharcCacheRad = max(sharcRad * fromCache, 0.0f.xxx);
                hasSharc = true;
            }
        }
        bool usedSharc = hasSharc && (sharcBlend >= 0.999f);
        if (usedSharc)
            reflRad = sharcCacheRad;

        if (!usedSharc)
        {
        reflRad += secMat.emissive;

        // Shade reflected geometry with portal-aware sky-visibility-occluded hemisphere ambient,
        // shadowed direct sun, and active persisted local + distant LOD lights using full diffuse +
        // GGX metallic/specular BRDF (so pure metallic brass/gold fixtures reflect real highlights!).
        // Keep `isIndoorHit = true` when a glass pane inside a sealed MLO room reflects a `roomId == 0`
        // interior prop without exiting an exterior `0x1000` portal (prevents outdoor sky/sun leaks!),
        // while outdoor trees seen through an exterior glass door (`reflCrossedPortal`) stay lit!
        uint hitInstId = rq.CommittedInstanceID();
        uint hitRoomId = !clampHorizon ? RageReadSecondaryRoomIdFromInstId(hitInstId) : 0u;
        bool isIndoorHit = !clampHorizon && ((hitRoomId != 0u) || (glassInMlo && !reflCrossedPortal));
        if (!clampHorizon && !isIndoorHit && glassInMlo && reflCrossedPortal)
        {
            // Reflection ray crossed an interior-to-interior `0x1000` MLO portal (e.g. bedroom <->
            // kitchenette archway in `ch2-sarc0001`): distinguish hitting a `roomId == 0` prop in
            // an adjacent sealed indoor room (`isIndoorHit = true`) from exiting an exterior window
            // onto sunlit outdoor trees/cars (`isIndoorHit = false`)!
            bool hitCeil = false;
            float3 hitProbeP = hitPos - R * min(outHitT * 0.5f, 0.05f);
            isIndoorHit = CamProbePointInSealedMloCanopy(hitProbeP, hitCeil);
        }
        float hitIntW = !clampHorizon
            ? max(RageReadSecondaryInteriorWeightFromInstId(hitInstId), isIndoorHit ? max(glassIntW, 1.0f) : 0.0f)
            : 0.0f;
        float3 hitDiffAlb = albedo * (1.0f - secMat.metallic);
        float3 hitSpecF0 = lerp(secMat.specularF0, albedo, secMat.metallic);
        float hitRough = clamp(secMat.roughness, 0.08f, 1.0f);
        float hitAlpha = hitRough * hitRough;
        float hitAlpha2 = max(hitAlpha * hitAlpha, 1e-4f);
        float3 hitV = -R;
        float hitNoV = max(dot(shadeN, hitV), 1e-3f);
        if (Bridge::HasEnvMap())
        {
            float3 hemiDir = normalize(shadeN + float3(0.0f, 0.0f, 0.75f));
            // 3D tree impostors (`0x10`/`0x110`) carry baked crown self-occlusion in `tex48.g` (`secMat.darnerAux`):
            // tracing `WaterTraceSkyOcclusion` from one crossed card immediately hits the sibling perpendicular
            // card and collapses canopy ambient to pitch-black pockets!
            float skyVis = isImpostorHit ? 1.0f : WaterTraceSkyOcclusion(hitPos + faceN * 0.03f, hemiDir, isIndoorHit);
            if (!isImpostorHit && isIndoorHit && skyVis > 0.5f)
                skyVis = min(skyVis, WaterTraceSkyOcclusion(hitPos + faceN * 0.03f, float3(0.0f, 0.0f, 1.0f), true));
            bool indoorOccluded = (isIndoorHit && skyVis < 0.5f);
            if (!indoorOccluded)
            {
                float3 zenSky = env.Eval(float3(0.0f, 0.0f, 1.0f), 0.0f);
                float3 dirSky = env.Eval(hemiDir, 0.0f);
                float zenL = max(dot(zenSky, float3(0.2126f, 0.7152f, 0.0722f)), 0.01f);
                float dirL = dot(dirSky, float3(0.2126f, 0.7152f, 0.0722f));
                if (dirL > zenL * 2.5f)
                    dirSky *= (zenL * 2.5f) / dirL;
                float hemiVis = saturate(0.5f + 0.5f * shadeN.z);
                float canopyAo = isImpostorHit
                    ? lerp(0.35f, 1.0f, saturate(secMat.darnerAux))
                    : ((secMat.translucency > 0.05f) ? 0.42f : 0.70f);
                float3 intTint = float3(1.0f, 1.0f, 1.0f);
                if (!clampHorizon && hitIntW > 0.01f)
                {
                    float3 gt = t_CloudShadowParams[6].yzw;
                    if (any(gt > 1e-4f))
                        intTint = lerp(float3(1.0f, 1.0f, 1.0f), gt, hitIntW);
                }
                float3 envCol = lerp(zenSky, dirSky, 0.25f) * intTint * (hemiVis * canopyAo * skyVis);
                reflRad += hitDiffAlb * envCol;
                // BUG-47: Directional glossy/metallic sky IBL on reflected car bodies & chrome trim.
                if (any(hitSpecF0 > 1e-4f))
                {
                    float3 r2Dir = reflect(R, shadeN);
                    float3 specEnv = (hitRough < 0.45f)
                        ? (env.Eval(r2Dir, hitRough * 4.0f) * intTint * skyVis)
                        : envCol;
                    float omV = 1.0f - hitNoV;
                    float omV2 = omV * omV;
                    float3 fEnv = hitSpecF0 + (max(1.0f - hitRough, hitSpecF0) - hitSpecF0) * (omV2 * omV2 * omV);
                    reflRad += fEnv * specEnv * lerp(0.85f, 0.35f, hitRough);
                }
            }
        }
        if (sunValid)
        {
            float sunNoL = saturate(dot(shadeN, sunDir));
            float backNoL = isImpostorHit ? (saturate(dot(-shadeN, sunDir)) * secMat.translucency * 0.5f) : 0.0f;
            if (sunNoL > 0.0f || backNoL > 0.0f)
            {
                float cloudTrans = RageEvalCloudShadow(hitPos);
                if (cloudTrans > 0.001f && WaterTraceSunVisibility(hitPos + faceN * 0.02f, sunDir, hasFarTlas, isImpostorHit ? 2.0f : 0.02f, isIndoorHit))
                {
                    float3 sunBrdf = hitDiffAlb * 0.318309886f;
                    if (sunNoL > 0.0f && any(hitSpecF0 > 1e-4f))
                    {
                        float3 H = normalize(sunDir + hitV);
                        float NoH = saturate(dot(shadeN, H));
                        float VoH = saturate(dot(hitV, H));
                        float den = NoH * NoH * (hitAlpha2 - 1.0f) + 1.0f;
                        float D = hitAlpha2 / max(3.14159265f * den * den, 1e-5f);
                        float vV = sunNoL * sqrt(hitNoV * hitNoV * (1.0f - hitAlpha2) + hitAlpha2);
                        float vL = hitNoV * sqrt(sunNoL * sunNoL * (1.0f - hitAlpha2) + hitAlpha2);
                        float Vis = 0.5f / max(vV + vL, 1e-4f);
                        float om = 1.0f - VoH;
                        float om2 = om * om;
                        float3 F = hitSpecF0 + (1.0f - hitSpecF0) * (om2 * om2 * om);
                        sunBrdf = hitDiffAlb * (1.0f - F) * 0.318309886f + F * min(D * Vis, 25.0f);
                    }
                    reflRad += (sunBrdf * sunNoL + hitDiffAlb * (0.318309886f * backNoL)) * cloudTrans * sunIrradPreExp;
                }
            }
        }
        // Active local (512B, 100% GPU-built Frame-N in `t_LiveReflLights` at `t66`) + distant LOD (92B)
        // lights packed in `t_CloudShadowParams[7..]`.
        bool hasGlassClips = !clampHorizon && ((g_MiniConst.params2.z & 4194304u) != 0u);
        uint lightStride = hasGlassClips ? 4u : 3u;
        uint paramLightCount = min(asuint(t_CloudShadowParams[6].x), 128u);
        uint gpuLocalCount = !clampHorizon
            ? min(asuint(t_LiveReflLights[0].x), 128u)
            : min(asuint(t_LiveReflLights[0].y), 128u);
        bool useGpuGlass = !clampHorizon && (paramLightCount == 0u) && (gpuLocalCount > 0u);
        uint waterLightCount = !clampHorizon
            ? (useGpuGlass ? gpuLocalCount : paramLightCount)
            : (gpuLocalCount + paramLightCount);
        g_DarnerPathInteriorWeight = hitIntW;
        [loop]
        for (uint li = 0u; li < waterLightCount; ++li)
        {
            float4 lw0, lw1, lw2;
            uint clipIdx = 0u;
            if (useGpuGlass)
            {
                uint base = 513u + li * 4u;
                lw0 = t_LiveReflLights[base + 0u];
                lw1 = t_LiveReflLights[base + 1u];
                lw2 = t_LiveReflLights[base + 2u];
                clipIdx = hasGlassClips ? asuint(t_LiveReflLights[base + 3u].x) : 0u;
            }
            else if (clampHorizon && li < gpuLocalCount)
            {
                uint base = 1025u + li * 3u;
                lw0 = t_LiveReflLights[base + 0u];
                lw1 = t_LiveReflLights[base + 1u];
                lw2 = t_LiveReflLights[base + 2u];
            }
            else
            {
                uint pIdx = clampHorizon ? (li - gpuLocalCount) : li;
                uint base = 7u + pIdx * lightStride;
                lw0 = t_CloudShadowParams[base + 0u]; // xyz = posRel, w = invRmaxSq
                lw1 = t_CloudShadowParams[base + 1u]; // rgb = colorIntPreExp, w = cosOuter + 10*(r18Gate | noShadow<<2 | isCapsule<<3)
                lw2 = t_CloudShadowParams[base + 2u]; // xyz = dir (or capsule axis), w = invConeDelta (or capsule halfLen)
                clipIdx = hasGlassClips ? asuint(t_CloudShadowParams[base + 3u].x) : 0u;
            }
            float gateF = floor((lw1.w + 2.0f) * 0.1f);
            uint packedGate = (gateF > 0.5f) ? (uint)gateF : 0u;
            uint r18Gate = packedGate & 3u;
            bool skipShadow = (packedGate & 4u) != 0u;
            bool isCapsule = (packedGate & 8u) != 0u;
            float cosOuter = lw1.w - float(packedGate) * 10.0f;
            float3 lightPos = lw0.xyz;
            if (isCapsule && lw2.w > 1e-4f)
            {
                float tSeg = clamp(dot(hitPos - lw0.xyz, lw2.xyz), -lw2.w, lw2.w);
                lightPos = lw0.xyz + lw2.xyz * tSeg;
            }
            float3 toL = lightPos - hitPos;
            float dist2 = dot(toL, toL);
            float x = dist2 * lw0.w;
            if (x >= 1.0f || !(dist2 > 1e-4f))
                continue;
            float invDist = rsqrt(dist2);
            float3 L = toL * invDist;
            float NoL = saturate(dot(shadeN, L));
            float backNoL = (secMat.translucency > 0.05f) ? (saturate(dot(-shadeN, L)) * secMat.translucency * 0.45f) : 0.0f;
            if (NoL <= 0.0f && backNoL <= 0.0f)
                continue;
            float intGate = 1.0f;
            if (!clampHorizon && r18Gate != 0u)
            {
                if ((r18Gate & 1u) != 0u) intGate *= hitIntW;
                if ((r18Gate & 2u) != 0u) intGate *= (1.0f - hitIntW);
                if (intGate <= 0.0f)
                    continue;
            }
            float3 clipAtten = float3(1.0f, 1.0f, 1.0f);
            if (clipIdx != 0u)
            {
                clipAtten = RageEvalLightClipAtten(clipIdx, hitPos, 0u, float3(0.0f, 0.0f, 0.0f), false, !clampHorizon);
                if (!any(clipAtten > 1e-5f))
                    continue;
            }
            float coneAtten = 1.0f;
            if (!isCapsule && any(lw2.xyz != 0.0f))
            {
                float cosTheta = dot(-L, lw2.xyz);
                float tCone = saturate((cosTheta - cosOuter) * lw2.w);
                coneAtten = tCone * tCone * (3.0f - 2.0f * tCone);
                if (coneAtten <= 0.0f)
                    continue;
            }
            if (!clampHorizon && !skipShadow && !WaterTraceLocalLightVisibility(hitPos + faceN * 0.02f, L, dist2 * invDist, clampHorizon, clipIdx))
                continue;
            // When `clipIdx != 0`, `RageEvalLightClipAtten` ALREADY applies `w * w`, `intGate`,
            // and `distSq / (rBulbSq + distSq)`! Do NOT double-multiply `w * w` or `intGate` and
            // do NOT floor `dist2` at `0.04` (which crushed `< 20 cm` nightstand props 4x-8x!).
            float atten;
            float specAtten;
            if (clipIdx != 0u)
            {
                atten = coneAtten / max(dist2, 1e-4f);
                // BUG-29b: Prevent near-bulb GGX specular singularity (`1 / 1e-4 = 10,000x`) on
                // glossy rims/hoods centimeters from indoor terrarium/lamp bulbs.
                specAtten = coneAtten / max(dist2, 0.01f);
            }
            else
            {
                float w = 1.0f - x * x;
                atten = (w * w * coneAtten * intGate) / max(dist2, 0.04f);
                specAtten = atten;
            }
            // Full diffuse + GGX specular BRDF on reflected hits (restores golden brass lamp reflections!).
            float3 H = normalize(L + hitV);
            float NoH = saturate(dot(shadeN, H));
            float VoH = saturate(dot(hitV, H));
            float den = NoH * NoH * (hitAlpha2 - 1.0f) + 1.0f;
            float D = hitAlpha2 / max(3.14159265f * den * den, 1e-5f);
            float vV = NoL * sqrt(hitNoV * hitNoV * (1.0f - hitAlpha2) + hitAlpha2);
            float vL = hitNoV * sqrt(NoL * NoL * (1.0f - hitAlpha2) + hitAlpha2);
            float Vis = 0.5f / max(vV + vL, 1e-4f);
            float om = 1.0f - VoH;
            float om2 = om * om;
            float3 F = hitSpecF0 + (1.0f - hitSpecF0) * (om2 * om2 * om);
            float3 diffTerm = (hitDiffAlb * (1.0f - F) * (0.318309886f * NoL) + hitDiffAlb * (0.318309886f * backNoL)) * atten;
            float3 specTerm = F * (min(D * Vis, 25.0f) * NoL * specAtten);
            float3 lContrib = (diffTerm + specTerm) * lw1.rgb * clipAtten;
            if (!isRefMode && !clampHorizon)
            {
                float lCap = max(g_Const.ptConsts.preExposedGrayLuminance * 8.0f, 4.0f);
                float lLum = dot(lContrib, float3(0.2126f, 0.7152f, 0.0722f));
                if (lLum > lCap)
                    lContrib *= lCap / lLum;
            }
            reflRad += lContrib;
        }
        // Smooth indoor mirror glass 2nd-bounce diffuse indirect GI (cosine-weighted hemisphere):
        // - In `NEE-AT`/`Balanced`/`UltraPerf`: queries Stage-3 SHaRC at Bounce 2 (`b2Pos`), giving
        //   smooth noise-free multi-bounce indoor GI on reflected cups/bottles/vases with ZERO
        //   Lego-block voxels on Bounce 1!
        // - In `Mode::Reference`: evaluates direct Bounce-2 emissive + local lights across 8 stratified
        //   samples instead of wasting 8 identical 0-GI mirror rays!
        bool hasSharcActive = ((g_MiniConst.params2.z & 524288u) != 0u) && (g_Const.ptConsts.sharc.EntriesNum > 0);
        bool doSmoothGlassGi = !clampHorizon && isIndoorHit && (sharcBlend < 0.5f)
            && any(hitDiffAlb > 1e-3f) && (isRefMode || hasSharcActive);
        if (doSmoothGlassGi)
        {
            float2 giU = frac(u2 + float2(0.38196601f, 0.61803399f));
            float giPhi = 6.283185307f * giU.x;
            float giCosT = sqrt(saturate(1.0f - giU.y));
            float giSinT = sqrt(saturate(giU.y));
            float3 giUp = (abs(shadeN.z) < 0.99f) ? float3(0.0f, 0.0f, 1.0f) : float3(1.0f, 0.0f, 0.0f);
            float3 giT = normalize(cross(giUp, shadeN));
            float3 giB = cross(shadeN, giT);
            float3 giDir = normalize(giT * (giSinT * cos(giPhi)) + giB * (giSinT * sin(giPhi)) + shadeN * giCosT);

            RayDesc giRay;
            giRay.Origin = hitPos + faceN * 0.02f;
            giRay.Direction = giDir;
            giRay.TMin = 0.02f;
            giRay.TMax = 35.0f;
            bool giCrossedPortal = false;
            rq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xFFu, giRay);
            while (rq.Proceed())
            {
                if (rq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
                {
                    float gct = rq.CandidateTriangleRayT();
                    uint gcRoute = RageRouteIndex(
                        rq.CandidateInstanceContributionToHitGroupIndex(),
                        rq.CandidateGeometryIndex());
                    uint gcW0 = t_RageRouting.Load(gcRoute * 116u);
                    if ((gcW0 & 0x1000u) != 0u)
                        giCrossedPortal = true;
                    float3 gcPos = giRay.Origin + giDir * gct;
                    [branch] if (RageAlphaTestCore(
                        rq.CandidateInstanceID(),
                        rq.CandidateInstanceContributionToHitGroupIndex(),
                        rq.CandidateGeometryIndex(),
                        rq.CandidatePrimitiveIndex(),
                        rq.CandidateTriangleBarycentrics(),
                        1.0f, false, true, gcPos, true, gct >= 40.0f, false))
                    {
                        rq.CommitNonOpaqueTriangleHit();
                    }
                }
            }
            float3 giRad = float3(0.0f, 0.0f, 0.0f);
            if (rq.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
            {
                float b2T = rq.CommittedRayT();
                float3 b2Pos = giRay.Origin + giDir * b2T;
                uint b2Inst = rq.CommittedInstanceIndex();
                uint b2Contrib = rq.CommittedInstanceContributionToHitGroupIndex();
                uint b2Geom = rq.CommittedGeometryIndex();
                uint b2Prim = rq.CommittedPrimitiveIndex();
                float2 b2Bary = rq.CommittedTriangleBarycentrics();
                float3x4 b2O2W = rq.CommittedObjectToWorld3x4();
                float3 b2W0 = b2Pos, b2W1 = b2Pos, b2W2 = b2Pos, b2FaceN = -giDir;
                bool b2HasV = RageLoadTriangleVerticesW(b2Inst, b2Geom, b2Prim, b2O2W, b2W0, b2W1, b2W2, b2FaceN);
                if (b2HasV && dot(b2FaceN, -giDir) < 0.0f)
                    b2FaceN = -b2FaceN;
                uint b2Route = RageRouteIndex(b2Contrib, b2Geom);
                RageDecodedMaterial b2Mat;
                bool b2Tex = false;
                uint b2Rej = 0u;
                RageDecodeSecondarySurface(
                    b2Inst, b2Geom, b2Prim, b2Bary, b2O2W, giDir,
                    b2HasV, b2W0, b2W1, b2W2, b2FaceN, b2Route, 3.0f, false,
                    b2Mat, b2Tex, b2Rej, !rq.CommittedTriangleFrontFace(), rq.CommittedInstanceID());
                bool gotB2Sharc = false;
                if (!isRefMode && hasSharcActive)
                {
                    SharcParameters sp2 = GetSharcParameters(g_Const.ptConsts.sharc);
                    float toC2 = (isfinite(g_Const.ptConsts.sharc.CameraPosition.w) && g_Const.ptConsts.sharc.CameraPosition.w > 1e-4f)
                        ? g_Const.ptConsts.sharc.CameraPosition.w : 1.0f;
                    float fromC2 = (isfinite(g_Const.ptConsts.sharc.CameraPositionPrev.w) && g_Const.ptConsts.sharc.CameraPositionPrev.w > 1e-4f)
                        ? g_Const.ptConsts.sharc.CameraPositionPrev.w : 1.0f;
                    SharcHitData shd2;
                    shd2.positionWorld = b2Pos + sp2.hashGridParameters.cameraPosition;
                    shd2.normalWorld = b2FaceN;
                    shd2.materialDemodulation = max(b2Mat.diffuse, 0.05f.xxx) + max(b2Mat.specularF0, 0.02f.xxx) * 0.2f;
                    shd2.emissive = b2Mat.emissive * toC2;
                    float3 sRad2 = float3(0.0f, 0.0f, 0.0f);
                    if (SharcGetCachedRadiance(sp2, shd2, sRad2, false) && all(isfinite(sRad2)) && any(sRad2 > 1e-5f))
                    {
                        giRad = max(sRad2 * fromC2, 0.0f.xxx);
                        gotB2Sharc = true;
                    }
                }
                if (!gotB2Sharc)
                {
                    giRad = b2Mat.emissive;
                    float3 b2Diff = b2Mat.diffuse * (1.0f - b2Mat.metallic) * 0.318309886f;
                    uint b2Lights = min(waterLightCount, 24u);
                    [loop]
                    for (uint li2 = 0u; li2 < b2Lights; ++li2)
                    {
                        float4 lw0, lw1, lw2;
                        uint cIdx2 = 0u;
                        if (useGpuGlass)
                        {
                            uint base2 = 513u + li2 * 4u;
                            lw0 = t_LiveReflLights[base2 + 0u];
                            lw1 = t_LiveReflLights[base2 + 1u];
                            lw2 = t_LiveReflLights[base2 + 2u];
                            cIdx2 = hasGlassClips ? asuint(t_LiveReflLights[base2 + 3u].x) : 0u;
                        }
                        else if (clampHorizon && li2 < gpuLocalCount)
                        {
                            uint base2 = 1025u + li2 * 3u;
                            lw0 = t_LiveReflLights[base2 + 0u];
                            lw1 = t_LiveReflLights[base2 + 1u];
                            lw2 = t_LiveReflLights[base2 + 2u];
                        }
                        else
                        {
                            uint pIdx2 = clampHorizon ? (li2 - gpuLocalCount) : li2;
                            uint base2 = 7u + pIdx2 * lightStride;
                            lw0 = t_CloudShadowParams[base2 + 0u];
                            lw1 = t_CloudShadowParams[base2 + 1u];
                            lw2 = t_CloudShadowParams[base2 + 2u];
                            cIdx2 = hasGlassClips ? asuint(t_CloudShadowParams[base2 + 3u].x) : 0u;
                        }
                        float gF2 = floor((lw1.w + 2.0f) * 0.1f);
                        uint pG2 = (gF2 > 0.5f) ? (uint)gF2 : 0u;
                        bool skipS2 = (pG2 & 4u) != 0u;
                        bool isCap2 = (pG2 & 8u) != 0u;
                        float cosO2 = lw1.w - float(pG2) * 10.0f;
                        float3 lPos2 = lw0.xyz;
                        if (isCap2 && lw2.w > 1e-4f)
                        {
                            float tS2 = clamp(dot(b2Pos - lw0.xyz, lw2.xyz), -lw2.w, lw2.w);
                            lPos2 = lw0.xyz + lw2.xyz * tS2;
                        }
                        float3 toL2 = lPos2 - b2Pos;
                        float d2 = dot(toL2, toL2);
                        float x2 = d2 * lw0.w;
                        if (x2 >= 1.0f || !(d2 > 1e-4f))
                            continue;
                        float invD2 = rsqrt(d2);
                        float3 L2 = toL2 * invD2;
                        float NoL2 = saturate(dot(b2Mat.normalW, L2));
                        if (NoL2 <= 0.0f)
                            continue;
                        float3 cAtt2 = (cIdx2 != 0u)
                            ? RageEvalLightClipAtten(cIdx2, b2Pos, 0u, float3(0.0f, 0.0f, 0.0f), false, true)
                            : float3(1.0f, 1.0f, 1.0f);
                        if (!any(cAtt2 > 1e-5f))
                            continue;
                        float cone2 = 1.0f;
                        if (!isCap2 && any(lw2.xyz != 0.0f))
                        {
                            float tC2 = saturate((dot(-L2, lw2.xyz) - cosO2) * lw2.w);
                            cone2 = tC2 * tC2 * (3.0f - 2.0f * tC2);
                            if (cone2 <= 0.0f)
                                continue;
                        }
                        if (!skipS2 && !WaterTraceLocalLightVisibility(b2Pos + b2FaceN * 0.02f, L2, d2 * invD2, false, cIdx2))
                            continue;
                        // BUG-29b: Floor Bounce-2 random cosine-ray light distance at `0.04` (20 cm)
                        // instead of `1e-4` (1 cm = 10,000x spike!) so terrarium hood bulbs never inject
                        // blinding white/orange confetti speckles into smooth glass reflections!
                        float att2 = (cIdx2 != 0u) ? (cone2 / max(d2, 0.04f)) : (((1.0f - x2 * x2) * (1.0f - x2 * x2) * cone2) / max(d2, 0.04f));
                        giRad += b2Diff * (NoL2 * att2) * lw1.rgb * cAtt2;
                    }
                }
            }
            else if (giCrossedPortal && Bridge::HasEnvMap())
            {
                float3 gt = t_CloudShadowParams[6].yzw;
                giRad = env.Eval(giDir, 3.0f) * (any(gt > 1e-4f) ? gt : float3(1.0f, 1.0f, 1.0f));
            }
            // BUG-29b: Exposure-relative ceiling across ALL Bounce-2 GI paths (SHaRC, emissive,
            // local-light fallback, and window-portal sky escape) so dark indoor horizontal glass
            // (terrarium top under blue box) never receives 50x-150x white/orange/cyan dots!
            float giLumCap = max(
                g_Const.ptConsts.preExposedGrayLuminance * (isRefMode ? 8.0f : 2.5f),
                isRefMode ? 1.0f : 0.25f);
            float giLum = dot(giRad, float3(0.2126f, 0.7152f, 0.0722f));
            if (giLum > giLumCap)
                giRad *= giLumCap / giLum;
            reflRad += hitDiffAlb * giRad * (1.0f - sharcBlend);
        }
        if (hasSharc)
            reflRad = lerp(reflRad, sharcCacheRad, sharcBlend);
        }
    }
    else
    {
        // Retail `6d7fe7745ab9c6d8` Stage-2 Far-TLAS (`FarSceneBVH` / `scene0`, up to 10 km) continuation:
        // Use mask `0xFFu` (`0xA0 = 0x80 | 0x20` far trees/impostors!) + double-sided `RAY_FLAG_NONE`
        // + `RageAlphaTestShadow` (evaluates `0x20` projected tree cards & accepts `0x110` 3D tree
        // impostors!) so distant mangrove islands reflect cleanly in true 3D even right in front of the sun!
        bool hitFarTlas = false;
        if (hasFarTlas && (!glassInMlo || reflCrossedPortal))
        {
            RayDesc fray = ray;
            // On vertical glass (`!clampHorizon`), the pane's own building has a coarse SLOD box
            // in `FarSceneBVH` (~11 cm outside the HD glass door on `ch1-sarc0000`!). Near `SceneBVH`
            // already covers 0..150 m in full HD, so start glass `FarSceneBVH` continuation at 100 m!
            fray.TMin = clampHorizon ? 0.05f : 100.0f;
            fray.TMax = 10000.0f;
            rq.TraceRayInline(FarSceneBVH, RAY_FLAG_NONE, 0xFFu, fray);
            while (rq.Proceed())
            {
                if (rq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
                {
                    float3 cHitPos = fray.Origin + R * rq.CandidateTriangleRayT();
                    [branch] if (RageAlphaTestShadow(
                        rq.CandidateInstanceID(),
                        rq.CandidateInstanceContributionToHitGroupIndex(),
                        rq.CandidateGeometryIndex(),
                        rq.CandidatePrimitiveIndex(),
                        rq.CandidateTriangleBarycentrics(),
                        1.0f,
                        cHitPos))
                    {
                        rq.CommitNonOpaqueTriangleHit();
                    }
                }
            }
            if (rq.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
            {
                hitFarTlas = true;
                outHitT = rq.CommittedRayT();
                float3 farHitPos = fray.Origin + R * outHitT;
                ShadeFarTlasHit(
                    rq.CommittedInstanceContributionToHitGroupIndex(),
                    rq.CommittedGeometryIndex(),
                    rq.CommittedPrimitiveIndex(),
                    rq.CommittedTriangleBarycentrics(),
                    rq.CommittedObjectToWorld3x4(),
                    R,
                    outHitT,
                    farHitPos,
                    env,
                    sunDir,
                    sunIrradPreExp,
                    sunValid,
                    hasFarTlas,
                    reflRad);
                // Night harbor beacons, lit blimp halos, and skyline coronas on/near distant
                // FarSceneBVH islands are Stage-4+ forward emissives absent from FarSceneBVH.
                // Project distant (> 150 m) Far-TLAS hits into Frame N-1 post-Stage-9 HDR
                // (`t_RageStockColor`) and preserve bright screen-space emissives/coronas cleanly!
                bool hasFarSsrOverlay = clampHorizon && (t_CloudShadowParams[6].y > 0.5f) && (t_CloudShadowParams[6].z > 0.5f);
                if (hasFarSsrOverlay && outHitT > 40.0f && (waterDist + outHitT) > 200.0f)
                {
                    float farExpRatio = t_CloudShadowParams[6].w;
                    if (!isfinite(farExpRatio) || farExpRatio <= 0.0f)
                        farExpRatio = 1.0f;
                    const int2 maxPx = int2(int(g_Const.ptConsts.imageWidth) - 1, int(g_Const.ptConsts.imageHeight) - 1);
                    float4 curClip = mul(float4(farHitPos, 1.0f), g_Const.view.matWorldToClip);
                    if (curClip.w > 1e-4f)
                    {
                        float3 curNdc = curClip.xyz / curClip.w;
                        float2 curUv = float2(curNdc.x * 0.5f + 0.5f, 0.5f - curNdc.y * 0.5f);
                        if (curUv.x > 0.002f && curUv.x < 0.998f && curUv.y > 0.002f && curUv.y < 0.998f && curNdc.z > 0.0f)
                        {
                            int2 cpx = clamp(int2(curUv * g_Const.view.viewportSize), int2(0, 0), maxPx);
                            float sceneD = t_RageDepth.Load(int3(cpx, 0));
                            float wd = t_RageWaterDepth.Load(int3(cpx, 0));
                            bool isWaterPx = (wd > 1e-7f && wd >= sceneD * 0.999f);
                            bool allowFarCorona = isWaterPx && (wd < waterDepth * 0.92f) && (wd < 0.00025f);
                            float dRatio = (sceneD > 1e-7f) ? (curNdc.z / sceneD) : 0.0f;
                            if ((!isWaterPx || allowFarCorona) && ((sceneD > 1e-7f && dRatio >= 0.45f && dRatio <= 2.2f) || sceneD < 0.00025f))
                            {
                                bool hasPrevW = (g_MiniConst.params2.z & 32768u) != 0u;
                                float2 sUv = curUv;
                                bool sOk = true;
                                if (hasPrevW)
                                {
                                    float4 pClip = mul(float4(farHitPos, 1.0f), g_Const.previousView.matWorldToClip);
                                    if (pClip.w > 1e-4f)
                                    {
                                        float2 pNdc = pClip.xy / pClip.w;
                                        sUv = float2(pNdc.x * 0.5f + 0.5f, 0.5f - pNdc.y * 0.5f);
                                        sOk = all(sUv > 0.001f) && all(sUv < 0.999f);
                                    }
                                    else
                                        sOk = false;
                                }
                                if (sOk)
                                {
                                    float3 sc = max(t_RageStockColor.SampleLevel(s_LinearClampSampler, sUv, 0.0f).rgb * farExpRatio, 0.0f.xxx);
                                    if (all(isfinite(sc)))
                                    {
                                        float edgeW = saturate(min(sUv.x, 1.0f - sUv.x) * 16.0f) * saturate(min(sUv.y, 1.0f - sUv.y) * 16.0f);
                                        // BUG-19(b): Blend Far-SSR cleanly without bright-bias `max(reflRad, sc)` pulling
                                        // sky into dark island shorelines, while keeping bright nighttime beacons/coronas!
                                        float scL = dot(sc, float3(0.2126f, 0.7152f, 0.0722f));
                                        float rL = dot(reflRad, float3(0.2126f, 0.7152f, 0.0722f));
                                        bool isNightBeacon = allowFarCorona && (scL > rL * 2.0f);
                                        reflRad = isNightBeacon
                                            ? lerp(reflRad, max(reflRad, sc), edgeW)
                                            : lerp(reflRad, sc, edgeW * 0.55f);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        if (!hitFarTlas)
        {
        outHitT = 65504.0f;
        float3 skyRad = float3(0.0f, 0.0f, 0.0f);
        if (Bridge::HasEnvMap())
        {
            float envMip = clamp(rough * 2.5f, 0.0f, 3.0f);
            skyRad = env.Eval(R, envMip);
            if (!clampHorizon)
            {
                // Exact retail `06bb6e72:0x3b0c` + `f22a76fc`: ONLY on sealed MLO room glass (`glassInMlo`,
                // stencil bit 3), reject reflection rays escaping culled room walls without crossing a
                // `0x1000` MLO portal; covered outdoor walkways/porches (`!glassInMlo`) keep sky!
                if (glassInMlo)
                {
                    float skyVisUp = WaterTraceSkyOcclusion(waterPosW + float3(0.0f, 0.0f, 0.05f), R, true);
                    if (skyVisUp < 0.5f)
                        skyRad = float3(0.0f, 0.0f, 0.0f);
                    else
                    {
                        float3 gt = t_CloudShadowParams[6].yzw;
                        if (any(gt > 1e-4f))
                            skyRad *= gt;
                    }
                }
                else if (glassIntW > 0.01f)
                {
                    float3 gt = t_CloudShadowParams[6].yzw;
                    if (any(gt > 1e-4f))
                        skyRad *= lerp(float3(1.0f, 1.0f, 1.0f), gt, glassIntW);
                }
            }
        }
        reflRad = skyRad;

        // Clean far-world miss fallback (> 256 m Near TLAS): catches distant landmarks beyond
        // SceneBVH (e.g. the 3.2 km illuminated blimp + volumetric cloud halo in `night-deck`,
        // distant coastal islands, skyline lights, and 4K volumetric clouds) using the previous
        // frame's post-volumetric HDR radiance (`t_RageStockColor`, rescaled by `farExpRatio`) +
        // current reverse-Z depth (`t_RageDepth`), with strict reverse-Z depth-ratio validation
        // and water-pixel rejection so foreground rails and water never self-reflect.
        // CRITICAL: `t_CloudShadowParams[6].yzw` carries `glass_int_tint` (`[1,1,1]`) in `V2GlassReflCS`
        // (`!clampHorizon`), where `t_RageDepth`/`t_RageStockColor` are NULL! Gate Far-SSR strictly on
        // `clampHorizon` so glass sky misses are NEVER lerped to black `(0,0,0)`!
        bool hasFarSsr = clampHorizon && (t_CloudShadowParams[6].y > 0.5f) && (t_CloudShadowParams[6].z > 0.5f);
        float farExpRatio = t_CloudShadowParams[6].w;
        if (!isfinite(farExpRatio) || farExpRatio <= 0.0f)
            farExpRatio = 1.0f;
        if (hasFarSsr)
        {
            const uint kSteps = 64u;
            float prevT = 1.5f;
            bool foundFar = false;
            float2 hitUv = float2(0.0f, 0.0f);
            float hitT = 65504.0f;
            const int2 maxPx = int2(int(g_Const.ptConsts.imageWidth) - 1, int(g_Const.ptConsts.imageHeight) - 1);
            // Only accept reflected geometry strictly at/beyond the water pixel depth (with a tiny
            // lateral shoreline margin), rejecting foreground decks/railings/characters closer than
            // the water without creating a blind zone in front of distant island shorelines.
            const float maxAllowedSceneD = waterDepth * 1.10f;
            const float4 clipOrigin = mul(float4(ray.Origin, 1.0f), g_Const.view.matWorldToClip);
            const float4 clipDir = mul(float4(R, 0.0f), g_Const.view.matWorldToClip);
            // Steep skyward misses (`R.z > 0.45`, > ~27 deg elevation) climb far above the horizon.
            if (R.z <= 0.45f)
            {
                // Fine geometric progression from 2.0 m out to ~5.8 km (`2.0 * 1.135^63 = 5840 m`):
                // catches low 3-6 m mangrove islands right in front of a low sunset sun without stepping over them.
                float curT = 2.0f;
                const float kStepMul = 1.135f;
                [loop]
                for (uint si = 0u; si < kSteps; ++si)
                {
                    float4 clip = clipOrigin + clipDir * curT;
                    if (clip.w <= 1e-4f)
                        break;
                    float3 ndc = clip.xyz / clip.w;
                    float2 uv = float2(ndc.x * 0.5f + 0.5f, 0.5f - ndc.y * 0.5f);
                    if (uv.x < 0.0f || uv.x > 1.0f || uv.y < 0.0f || uv.y > 1.0f)
                        break;
                    float rayD = ndc.z;
                    if (rayD <= 0.0f)
                        break;
                    int2 suv = clamp(int2(uv * g_Const.view.viewportSize), int2(0, 0), maxPx);
                    float sceneD = t_RageDepth.Load(int3(suv, 0));
                    if (sceneD > 1e-7f && rayD <= sceneD)
                    {
                        // Reverse-Z ratio `rayD / sceneD == sceneZ / rayZ`: reject close foreground
                        // occluders (e.g. 6 m deck railing when marching at 150 m -> ratio 0.04 << 0.55)
                        // and anything closer to the camera than the water surface itself.
                        float distRatio = rayD / sceneD;
                        if (distRatio >= 0.55f && sceneD <= maxAllowedSceneD)
                        {
                            float wd = t_RageWaterDepth.Load(int3(suv, 0));
                            bool isWaterPx = (wd > 0.0f && wd >= sceneD * 0.999f);
                            bool allowFarCorona = isWaterPx && (wd < waterDepth * 0.92f) && (wd < 0.00025f);
                            if (!isWaterPx || allowFarCorona)
                            {
                                // 4-step binary refinement between prevT and curT.
                                float loT = prevT;
                                float hiT = curT;
                                float2 bestUv = uv;
                                [unroll]
                                for (uint bi = 0u; bi < 4u; ++bi)
                                {
                                    float midT = 0.5f * (loT + hiT);
                                    float4 mc = clipOrigin + clipDir * midT;
                                    if (mc.w > 1e-4f)
                                    {
                                        float3 mndc = mc.xyz / mc.w;
                                        float2 muv = float2(mndc.x * 0.5f + 0.5f, 0.5f - mndc.y * 0.5f);
                                        int2 mpx = clamp(int2(muv * g_Const.view.viewportSize), int2(0, 0), maxPx);
                                        float md = t_RageDepth.Load(int3(mpx, 0));
                                        if (md > 1e-7f && mndc.z <= md && (mndc.z / md) >= 0.55f && md <= maxAllowedSceneD)
                                        {
                                            hiT = midT;
                                            bestUv = muv;
                                        }
                                        else
                                        {
                                            loT = midT;
                                        }
                                    }
                                }
                                hitUv = bestUv;
                                hitT = hiT;
                                foundFar = true;
                                break;
                            }
                        }
                    }
                    prevT = curT;
                    curT *= kStepMul;
                }
            }
            const float kFarSkyDepthMax = 0.00025f; // > 200 m at zNear=0.05 (strictly beyond Near TLAS)
            float2 farUv = float2(0.0f, 0.0f);
            float farDepthCap = maxAllowedSceneD;
            float farUvYMax = 0.995f;
            float farFadeScale = 16.0f;
            bool hasFarHit = false;
            float farSampleDist = 8000.0f;
            if (foundFar)
            {
                farUv = hitUv;
                farDepthCap = maxAllowedSceneD;
                farUvYMax = 0.995f;
                farFadeScale = 16.0f;
                hasFarHit = true;
                farSampleDist = hitT;
                outHitT = hitT;
            }
            else if (R.z > 0.0f && R.z <= 0.45f)
            {
                // Far-horizon sky, volumetric cloud, and distant skyline/beacon reflection (> 200 m,
                // strictly beyond the Near TLAS): probe the ~3.2 km horizon/cloud shell FIRST
                // (`tShell = clamp(3200 - waterDist, 500, 3500)`) so `d == 0` glowing volumetric
                // cloud halos around the blimp land dead-center instead of overshooting +15 px into
                // empty zenith sky at 8000 m, falling back to 8000 m if occluded!
                float tShell = clamp(3200.0f - waterDist, 500.0f, 3500.0f);
                [unroll]
                for (uint probePass = 0u; probePass < 2u; ++probePass)
                {
                    if (hasFarHit)
                        break;
                    float tTry = (probePass == 0u) ? tShell : 8000.0f;
                    float4 skyClip = clipOrigin + clipDir * tTry;
                    if (skyClip.w > 1e-4f)
                    {
                        float2 skyNdc = skyClip.xy / skyClip.w;
                        float2 skyUv = float2(skyNdc.x * 0.5f + 0.5f, 0.5f - skyNdc.y * 0.5f);
                        if (skyUv.x > 0.0f && skyUv.x < 1.0f && skyUv.y > 0.0f && skyUv.y < 0.99f)
                        {
                            int2 sp = clamp(int2(skyUv * g_Const.view.viewportSize), int2(0, 0), maxPx);
                            float d0 = t_RageDepth.Load(int3(sp, 0));
                            float wd = t_RageWaterDepth.Load(int3(sp, 0));
                            bool isWaterCenter = (wd > 1e-7f && wd >= d0 * 0.999f);
                            bool allowDistantOverWater = isWaterCenter && (wd < waterDepth * 0.92f) && (wd < kFarSkyDepthMax);
                            if (d0 < kFarSkyDepthMax && (!isWaterCenter || allowDistantOverWater))
                            {
                                farUv = skyUv;
                                farDepthCap = kFarSkyDepthMax;
                                farUvYMax = 0.995f;
                                farFadeScale = 12.0f;
                                farSampleDist = tTry;
                                hasFarHit = true;
                            }
                        }
                    }
                }
            }
            if (hasFarHit)
            {
                // Reproject the current-frame Far-SSR hit point into frame N-1 clip space when
                // sampling frame N-1 `fr.output_color` (`t_RageStockColor`, signaled via bit 15
                // `32768u` of `g_MiniConst.params2.z`) so camera rotation/translation never offsets
                // or smears distant island, blimp, or 4K volumetric-cloud reflections.
                bool hasPrevWaterView = (g_MiniConst.params2.z & 32768u) != 0u;
                float2 sampleUv = farUv;
                bool sampleValid = true;
                if (hasPrevWaterView)
                {
                    float3 farWorldPos = ray.Origin + R * farSampleDist;
                    float4 prevClip = mul(float4(farWorldPos, 1.0f), g_Const.previousView.matWorldToClip);
                    if (prevClip.w > 1e-4f)
                    {
                        float2 prevNdc = prevClip.xy / prevClip.w;
                        float2 prevUv = float2(prevNdc.x * 0.5f + 0.5f, 0.5f - prevNdc.y * 0.5f);
                        if (prevUv.x > 0.001f && prevUv.x < 0.999f && prevUv.y > 0.001f && prevUv.y < farUvYMax - 0.001f)
                            sampleUv = prevUv;
                        else
                            sampleValid = false;
                    }
                    else
                    {
                        sampleValid = false;
                    }
                }
                if (sampleValid)
                {
                    // Single crisp bilinear tap (NO wide +/-6..10 px 5-tap box blur which diluted
                    // 1-3 px distant boat lights 5x and golden blimp 2x even in 16-spp Reference!
                    // `SampleRageWaterBeckmann` + native `PS_ResolveDeferred_0` already provide exact roughness blur).
                    float3 farCol = max(t_RageStockColor.SampleLevel(s_LinearClampSampler, sampleUv, 0.0f).rgb * farExpRatio, 0.0f.xxx);
                    if (all(isfinite(farCol)))
                    {
                        float edgeX = saturate(min(sampleUv.x, 1.0f - sampleUv.x) * farFadeScale);
                        float edgeY = saturate(min(sampleUv.y, farUvYMax - sampleUv.y) * farFadeScale);
                        reflRad = lerp(skyRad, farCol, edgeX * edgeY);
                    }
                }
            }
        }
        }
    }

    // BUG-47 (retail `08e50a38` / `6d7fe774`): Composite physical 2nd-bounce Fresnel reflection &
    // glass tint/emissive for the nearest sideband-tracked `0x4000` car/building glass pane crossed
    // BEFORE `outHitT` (e.g. parked sedan windows reflected inside the Starlite Motel window!).
    if (!clampHorizon && bestGlassT < outHitT && bestGlassT < 250.0f)
    {
        float3 gHitPos = ray.Origin + R * bestGlassT;
        float3 gt0 = gHitPos, gt1 = gHitPos, gt2 = gHitPos;
        float3 gFaceN = -R;
        bool gHasVerts = RageLoadTriangleVerticesW(
            bestGlassInstIdx, bestGlassGeomIdx, bestGlassPrimIdx, bestGlassObjToW, gt0, gt1, gt2, gFaceN);
        float3 gN = gFaceN;
        uint gRouteBase = bestGlassRoute * 116u;
        uint gVbSlot = 0u, gVbShift = 0u, gv0 = 0u, gv1 = 0u, gv2 = 0u;
        if (RageDecodeTriIndices(gRouteBase, bestGlassPrimIdx, gVbSlot, gVbShift, gv0, gv1, gv2))
        {
            float3 gSmoothN;
            if (RageComputeSmoothNormalFromIndices(gVbSlot, gVbShift, gv0, gv1, gv2, bestGlassBary, bestGlassObjToW, gSmoothN))
                gN = gSmoothN;
        }
        if (dot(gN, -R) < 0.0f)
            gN = -gN;
        float gNoV = saturate(dot(gN, -R));
        float gOm = 1.0f - gNoV;
        float gOm2 = gOm * gOm;
        float gFresnel = 0.04f + 0.96f * (gOm2 * gOm2 * gOm);

        // Decode live glass tint & opacity (`R[+0x5C..+0x63]` fp16x4) + optional emissive (`R[+0x40]`).
        uint gRg = t_RageRouting.Load(gRouteBase + 92u);
        uint gBa = t_RageRouting.Load(gRouteBase + 96u);
        float3 gTint = float3(f16tof32(gRg & 0xFFFFu), f16tof32(gRg >> 16u), f16tof32(gBa & 0xFFFFu));
        float gAlpha = f16tof32(gBa >> 16u);
        float3 tintTrans = float3(0.68f, 0.68f, 0.68f);
        if (all(isfinite(gTint)) && isfinite(gAlpha))
        {
            float3 gtClamped = any(gTint > 1e-4f) ? clamp(gTint, 0.15f.xxx, 1.0f.xxx) : float3(0.85f, 0.85f, 0.85f);
            tintTrans = saturate((1.0f - saturate(gAlpha) * 0.75f) * gtClamped);
        }
        float3 gEmissive = float3(0.0f, 0.0f, 0.0f);
        uint gR40 = t_RageRouting.Load(gRouteBase + 64u);
        float gInt = f16tof32(gR40 & 0xFFFFu);
        // BUG-61: Require bit 16 (`0x10000`) before treating `R[+0x40]` lo16 as self-emissive!
        if (((gR40 & 0x10000u) != 0u) && isfinite(gInt) && gInt > 0.01f && all(isfinite(gTint)))
            gEmissive = max(gTint, 0.0f.xxx) * min(gInt, 8.0f);

        // 2nd-bounce reflection off the car window (`R2 = reflect(R, gN)`): fast Near-BVH hit +
        // crisp sky cubemap + shadowed direct sun glint!
        float3 R2 = reflect(R, gN);
        float3 gRefl = Bridge::HasEnvMap() ? env.Eval(R2, 0.0f) : float3(0.0f, 0.0f, 0.0f);
        if (glassInMlo)
            gRefl *= 0.25f;
        RayDesc g2Ray;
        g2Ray.Origin = gHitPos + gN * 0.01f;
        g2Ray.Direction = R2;
        g2Ray.TMin = 0.02f;
        g2Ray.TMax = 150.0f;
#if DARNER_DXR12_OMM
        RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> gq;
#else
        RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> gq;
#endif
        gq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xDFu, g2Ray);
        while (gq.Proceed())
        {
            if (gq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
            {
                float c2T = gq.CandidateTriangleRayT();
                float3 c2Pos = g2Ray.Origin + R2 * c2T;
                if (RageAlphaTestGlass(
                    gq.CandidateInstanceID(),
                    gq.CandidateInstanceContributionToHitGroupIndex(),
                    gq.CandidateGeometryIndex(),
                    gq.CandidatePrimitiveIndex(),
                    gq.CandidateTriangleBarycentrics(),
                    0.25f,
                    c2Pos,
                    c2T))
                {
                    gq.CommitNonOpaqueTriangleHit();
                }
            }
        }
        if (gq.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
        {
            float g2HitT = gq.CommittedRayT();
            float3 g2HitPos = g2Ray.Origin + R2 * g2HitT;
            uint g2InstContrib = gq.CommittedInstanceContributionToHitGroupIndex();
            uint g2GeomIdx = gq.CommittedGeometryIndex();
            uint g2PrimIdx = gq.CommittedPrimitiveIndex();
            float2 g2Bary = gq.CommittedTriangleBarycentrics();
            uint g2Route = RageRouteIndex(g2InstContrib, g2GeomIdx);
            uint g2RouteBase = g2Route * 116u;
            float3 g2Alb = float3(0.25f, 0.25f, 0.25f);
            float3 g2ShadeN = normalize(float3(-R2.xy, 0.45f));
            uint g2Vb = 0u, g2Shift = 0u, g2v0 = 0u, g2v1 = 0u, g2v2 = 0u;
            if (RageDecodeTriIndices(g2RouteBase, g2PrimIdx, g2Vb, g2Shift, g2v0, g2v1, g2v2))
            {
                float3x4 g2ObjToW = gq.CommittedObjectToWorld3x4();
                float3 g2SmN;
                if (RageComputeSmoothNormalFromIndices(g2Vb, g2Shift, g2v0, g2v1, g2v2, g2Bary, g2ObjToW, g2SmN))
                {
                    if (dot(g2SmN, -R2) < 0.0f)
                        g2SmN = -g2SmN;
                    g2ShadeN = g2SmN;
                }
                float2 g2Uv;
                uint g2DiffSlot = t_RageRouting.Load(g2RouteBase + 52u) & 0x07FFFFFFu;
                uint g2HeapLim = g_MiniConst.params2.x;
                if (g2DiffSlot >= 16u && g2DiffSlot < g2HeapLim
                    && RageComputeUV(g2RouteBase, g2Vb, g2Shift, g2v0, g2v1, g2v2, g2Bary, g2Uv))
                {
                    float g2Mip = clamp(log2(max((waterDist + bestGlassT + g2HitT) * 0.08f, 1.0f)), 0.5f, 5.0f);
                    Texture2D<float4> g2Tex = ResourceDescriptorHeap[NonUniformResourceIndex(g2DiffSlot)];
                    float3 g2S = g2Tex.SampleLevel(s_MaterialSampler, g2Uv, g2Mip).rgb;
                    if (all(isfinite(g2S)))
                        g2Alb = saturate(g2S);
                }
            }
            float3 g2Lit = float3(0.0f, 0.0f, 0.0f);
            if (Bridge::HasEnvMap())
            {
                float3 g2Zen = env.Eval(float3(0.0f, 0.0f, 1.0f), 2.0f);
                float g2Hemi = saturate(0.5f + 0.5f * g2ShadeN.z);
                g2Lit += g2Alb * g2Zen * (g2Hemi * 0.60f);
            }
            if (sunValid)
            {
                float g2NoL = saturate(dot(g2ShadeN, sunDir));
                if (g2NoL > 0.0f)
                {
                    float g2Cloud = RageEvalCloudShadow(g2HitPos);
                    if (g2Cloud > 0.001f && WaterTraceSunVisibility(g2HitPos + g2ShadeN * 0.03f, sunDir, hasFarTlas, 0.02f))
                        g2Lit += (g2Alb * 0.318309886f) * (g2NoL * g2Cloud) * sunIrradPreExp;
                }
            }
            gRefl = g2Lit;
        }
        else if (sunValid && sunDir.z > 0.01f)
        {
            float gSunAlign = saturate(dot(R2, sunDir));
            if (gSunAlign > 0.996f)
            {
                float gCloud = RageEvalCloudShadow(gHitPos);
                if (gCloud > 0.001f && WaterTraceSunVisibility(gHitPos + gN * 0.03f, sunDir, hasFarTlas, 0.02f))
                    gRefl += min(sunIrradPreExp * (gCloud * pow(gSunAlign, 512.0f) * 2.0f), 40.0f.xxx);
            }
        }

        reflRad = reflRad * ((1.0f - gFresnel) * tintTrans) + gRefl * gFresnel + gEmissive;
    }

    // Retail `4be59685cba35bdf` (`CS_ResolveScreenSpace_GBufferSSR`) short-range tabletop/contact
    // reflection pass on smooth glass (`!clampHorizon && hasGlassSsr`, `t23` = opaque depth,
    // `t35` = forward glass layer depth, `t22` = Frame N-1 post-Stage-9 HDR * `ssrExpRatio`):
    // captures forward-rendered glass props (e.g. glass soap pump bottle, NOT in `SceneBVH`!) and
    // `< 10 cm` clutter / ribbed translucent cups resting directly on glass tabletops (`0.01..0.55 m`)
    // whenever the screen-space contact hit is closer than the BVH RT hit (`ssrHitT < outHitT`)!
    // Gate short-range tabletop contact SSR strictly on upward-facing flat glass tabletops (`waveN.z > 0.85`,
    // `R.z > 0.02`) so tabletops reflect soap bottles & cups sitting on them while curved vertical
    // glass pitchers/bottles (`ch2-sarc0001`) NEVER self-reflect `prev_post_stage9_hdr` in an infinite feedback loop!
    if (!clampHorizon && rough < 0.25f && waveN.z > 0.85f && R.z > 0.02f && ((g_MiniConst.params2.z & 8388608u) != 0u))
    {
        // Allow marching 8 cm PAST `outHitT` so screen-space contact rays can cross a BVH prop's
        // front surface by `>= 2 mm` (`thick > 0.002`) instead of stopping right at `outHitT`!
        float ssrMaxDist = min(0.55f, outHitT + 0.08f);
        if (ssrMaxDist > 0.015f)
        {
            float ssrExpRatio = asfloat(g_MiniConst.params1.y);
            if (!isfinite(ssrExpRatio) || ssrExpRatio <= 0.05f || ssrExpRatio > 20.0f)
                ssrExpRatio = 1.0f;
            int2 maxPx = int2(int(g_Const.ptConsts.imageWidth) - 1, int(g_Const.ptConsts.imageHeight) - 1);
            float4 ssrStartClip = mul(float4(ray.Origin, 1.0f), g_Const.view.matWorldToClip);
            float4 ssrEndClip = mul(float4(ray.Origin + R * ssrMaxDist, 1.0f), g_Const.view.matWorldToClip);
            int2 originSpx = int2(-1, -1);
            if (ssrStartClip.w > 1e-4f)
            {
                float2 oNdc = ssrStartClip.xy / ssrStartClip.w;
                originSpx = clamp(int2(float2(oNdc.x * 0.5f + 0.5f, 0.5f - oNdc.y * 0.5f) * g_Const.view.viewportSize), int2(0, 0), maxPx);
            }
            const uint kSsrSteps = 16u;
            float prevFracT = 0.0f;
            float2 invVp = rcp(max(g_Const.view.viewportSize, float2(1.0f, 1.0f)));
            float ssrLumCap = max(g_Const.ptConsts.preExposedGrayLuminance * 4.0f, 1.0f);
            [loop]
            for (uint ss = 1u; ss <= kSsrSteps; ++ss)
            {
                float u = float(ss) * (1.0f / float(kSsrSteps));
                float fracT = u * u * 0.65f + u * 0.35f;
                float curT = ssrMaxDist * fracT;
                float4 c = lerp(ssrStartClip, ssrEndClip, fracT);
                if (c.w <= 0.05f)
                    break;
                float3 ndc = c.xyz / c.w;
                float2 uv = float2(ndc.x * 0.5f + 0.5f, 0.5f - ndc.y * 0.5f);
                if (uv.x <= 0.002f || uv.x >= 0.998f || uv.y <= 0.002f || uv.y >= 0.998f)
                    break;
                int2 spx = clamp(int2(uv * g_Const.view.viewportSize), int2(0, 0), maxPx);
                if (all(spx == originSpx))
                {
                    prevFracT = fracT;
                    continue;
                }
                float opD = abs(t_RageDepth.Load(int3(spx, 0)));
                uint2 glW = t_RageGlassLayer.Load(int3(spx, 0));
                float glD = 0.0f;
                uint glP = glW.x & 0xFFFFFFu;
                // BUG-29b: Reject coplanar horizontal glass (`abs(dot(spxGlassN, waveN)) >= 0.70`) so a
                // horizontal terrarium lid NEVER self-reflects its own previous-frame glass sparkles,
                // while vertical glass bottles/cups sitting ON a tabletop still reflect cleanly!
                if (glP != 0u)
                {
                    float rawGlD = asfloat(glW.y);
                    if (isfinite(rawGlD) && rawGlD > opD)
                    {
                        float2 geS = float2((float)(glP & 0xFFFu), (float)((glP >> 12u) & 0xFFFu)) * (1.0f / 2047.5f) - 1.0f;
                        float3 gnS = float3(geS, 1.0f - abs(geS.x) - abs(geS.y));
                        float gtS = saturate(-gnS.z);
                        gnS.x -= gnS.x >= 0.0f ? gtS : -gtS;
                        gnS.y -= gnS.y >= 0.0f ? gtS : -gtS;
                        float gl2S = dot(gnS, gnS);
                        if (gl2S > 1e-8f && abs(dot(gnS * rsqrt(gl2S), waveN)) < 0.70f)
                            glD = rawGlD;
                    }
                }
                float sceneD = max(opD, glD);
                if (sceneD > ndc.z && sceneD > 1e-6f)
                {
                    // BUG-29b: 3-step binary refinement between `prevFracT` and `fracT` to prevent
                    // discrete-step salt-and-pepper confetti on thin tabletop props!
                    float loF = prevFracT;
                    float hiF = fracT;
                    float3 bestNdc = ndc;
                    float bestSceneD = sceneD;
                    float bestFrac = fracT;
                    [unroll]
                    for (uint bi = 0u; bi < 3u; ++bi)
                    {
                        float midF = 0.5f * (loF + hiF);
                        float4 mc = lerp(ssrStartClip, ssrEndClip, midF);
                        if (mc.w <= 0.05f)
                            break;
                        float3 mNdc = mc.xyz / mc.w;
                        float2 mUv = float2(mNdc.x * 0.5f + 0.5f, 0.5f - mNdc.y * 0.5f);
                        if (mUv.x <= 0.002f || mUv.x >= 0.998f || mUv.y <= 0.002f || mUv.y >= 0.998f)
                            break;
                        int2 mPx = clamp(int2(mUv * g_Const.view.viewportSize), int2(0, 0), maxPx);
                        float mOpD = abs(t_RageDepth.Load(int3(mPx, 0)));
                        uint2 mGlW = t_RageGlassLayer.Load(int3(mPx, 0));
                        float mGlD = 0.0f;
                        uint mGlP = mGlW.x & 0xFFFFFFu;
                        if (mGlP != 0u)
                        {
                            float mRawD = asfloat(mGlW.y);
                            if (isfinite(mRawD) && mRawD > mOpD)
                            {
                                float2 me = float2((float)(mGlP & 0xFFFu), (float)((mGlP >> 12u) & 0xFFFu)) * (1.0f / 2047.5f) - 1.0f;
                                float3 mn = float3(me, 1.0f - abs(me.x) - abs(me.y));
                                float mt = saturate(-mn.z);
                                mn.x -= mn.x >= 0.0f ? mt : -mt;
                                mn.y -= mn.y >= 0.0f ? mt : -mt;
                                float ml2 = dot(mn, mn);
                                if (ml2 > 1e-8f && abs(dot(mn * rsqrt(ml2), waveN)) < 0.70f)
                                    mGlD = mRawD;
                            }
                        }
                        float mSceneD = max(mOpD, mGlD);
                        if (mSceneD > mNdc.z && mSceneD > 1e-6f)
                        {
                            hiF = midF;
                            bestNdc = mNdc;
                            bestSceneD = mSceneD;
                            bestFrac = midF;
                        }
                        else
                        {
                            loF = midF;
                        }
                    }
                    curT = ssrMaxDist * bestFrac;
                    float4 wSurf = mul(float4(bestNdc.xy, bestSceneD, 1.0f), g_Const.view.matClipToWorldNoOffset);
                    if (abs(wSurf.w) > 1e-6f)
                    {
                        float3 surfW = wSurf.xyz / wSurf.w;
                        float3 rayP = ray.Origin + R * curT;
                        float zSurf = length(surfW - g_Const.ptConsts.camera.PosW);
                        float zRay = length(rayP - g_Const.ptConsts.camera.PosW);
                        float thick = zRay - zSurf;
                        if (thick > 0.002f && thick < 0.12f)
                        {
                            // Reproject matched 3D contact point into Frame N-1 HDR (`t_RageSpecular`)
                            // using 4-tap +/-0.5 px clamped gather so raw pre-DLSS-RR 1-spp HDR
                            // fireflies never transfer as bright confetti dots onto tabletop glass!
                            float4 pClip = mul(float4(surfW, 1.0f), g_Const.previousView.matWorldToClip);
                            if (pClip.w > 1e-4f)
                            {
                                float2 pNdc = pClip.xy / pClip.w;
                                float2 pUv = float2(pNdc.x * 0.5f + 0.5f, 0.5f - pNdc.y * 0.5f);
                                if (all(pUv > 0.002f) && all(pUv < 0.998f))
                                {
                                    float2 hOff = invVp * 0.5f;
                                    float3 s0 = max(t_RageSpecular.SampleLevel(s_LinearClampSampler, pUv + float2(-hOff.x, -hOff.y), 0.0f).rgb * ssrExpRatio, 0.0f.xxx);
                                    float3 s1 = max(t_RageSpecular.SampleLevel(s_LinearClampSampler, pUv + float2( hOff.x, -hOff.y), 0.0f).rgb * ssrExpRatio, 0.0f.xxx);
                                    float3 s2 = max(t_RageSpecular.SampleLevel(s_LinearClampSampler, pUv + float2(-hOff.x,  hOff.y), 0.0f).rgb * ssrExpRatio, 0.0f.xxx);
                                    float3 s3 = max(t_RageSpecular.SampleLevel(s_LinearClampSampler, pUv + float2( hOff.x,  hOff.y), 0.0f).rgb * ssrExpRatio, 0.0f.xxx);
                                    float l0 = dot(s0, float3(0.2126f, 0.7152f, 0.0722f));
                                    float l1 = dot(s1, float3(0.2126f, 0.7152f, 0.0722f));
                                    float l2 = dot(s2, float3(0.2126f, 0.7152f, 0.0722f));
                                    float l3 = dot(s3, float3(0.2126f, 0.7152f, 0.0722f));
                                    if (l0 > ssrLumCap) s0 *= ssrLumCap / l0;
                                    if (l1 > ssrLumCap) s1 *= ssrLumCap / l1;
                                    if (l2 > ssrLumCap) s2 *= ssrLumCap / l2;
                                    if (l3 > ssrLumCap) s3 *= ssrLumCap / l3;
                                    float3 ssrCol = 0.25f * (s0 + s1 + s2 + s3);
                                    if (all(isfinite(ssrCol)))
                                    {
                                        float edgeW = saturate(min(pUv.x, 1.0f - pUv.x) * 16.0f) * saturate(min(pUv.y, 1.0f - pUv.y) * 16.0f);
                                        float roughFade = saturate((0.25f - rough) * 6.0f);
                                        reflRad = lerp(reflRad, ssrCol, edgeW * roughFade);
                                        if (abs(curT - outHitT) <= 0.35f)
                                            outHitT = min(curT, outHitT);
                                    }
                                }
                            }
                            break;
                        }
                    }
                }
                prevFracT = fracT;
            }
        }
    }

    outRadiance = max(reflRad * waveVis, 0.0f.xxx);
}

[numthreads(8, 8, 1)]
void V2WaterReflCS(uint3 dispatchThreadID : SV_DispatchThreadID)
{
    uint2 px = dispatchThreadID.xy;
    if (px.x >= g_Const.ptConsts.imageWidth || px.y >= g_Const.ptConsts.imageHeight)
        return;

    float4 water = t_RageWater[px];
    float waterDepth = t_RageWaterDepth[px];
    uint waterAlpha = (uint)round(saturate(water.a) * 255.0f);
    uint waterMask = waterAlpha & 63u;
    bool writeHitInst = (g_MiniConst.params2.z & (1u << 27u)) != 0u;
    if (!any(water.rgb > 0.0f) || (waterAlpha & 0xC0u) == 0u || !(waterDepth > 0.0f) || !isfinite(waterDepth))
    {
        u_WaterReflRgb9e5[px] = 0u;
        u_WaterHitTOut[px] = 65504.0f;
        if (writeHitInst) u_ReflHitInst[px] = 0xFFFFu;
        u_SecondarySurfacePositionNormal[px] = float4(0.0f, 0.0f, 0.0f, 65504.0f);
        u_GlassDepthHistOut[px] = 0.0f;
        return;
    }

    float3 waterPosW;
    float waterDist;
    if (!ReconstructWaterPosW(px, waterDepth, waterPosW, waterDist))
    {
        u_WaterReflRgb9e5[px] = 0u;
        u_WaterHitTOut[px] = 65504.0f;
        if (writeHitInst) u_ReflHitInst[px] = 0xFFFFu;
        u_SecondarySurfacePositionNormal[px] = float4(0.0f, 0.0f, 0.0f, 65504.0f);
        u_GlassDepthHistOut[px] = 0.0f;
        return;
    }

    uint flags = g_MiniConst.params2.z;
    float3 waveN = RageDecodeWaterOct24(water.rgb);
    // Exact retail `frame_buf[0x264]` water roughness bias (bound at `t41` when bit 21 is set).
    float roughBias = ((flags & 2097152u) != 0u)
        ? asfloat(t_RageSssProfiles.Load(0x264u))
        : asfloat(g_MiniConst.params2.w);
    if (!isfinite(roughBias))
        roughBias = 0.0f;
    // BUG-19(a): Match Stock `rr_water.hlsl:63` 1:1 (no 0.045 roughness floor!).
    float rough = saturate(float(waterMask) * (1.0f / 63.0f) + roughBias);

    Ray camRay = Bridge::computeCameraRay(px);
    float3 V = -camRay.dir;
    float nDotV = dot(waveN, V);
    if (nDotV < 0.02f)
    {
        waveN = normalize(waveN - V * (nDotV - 0.02f));
    }

    float4 sunDirParam = t_CloudShadowParams[4];
    float4 sunIrradParam = t_CloudShadowParams[5];
    float3 sunDir = sunDirParam.xyz;
    float3 sunIrradPreExp = sunIrradParam.rgb;
    bool sunValid = sunIrradParam.w > 0.5f;

    bool isRefMode = (flags & 16u) != 0u;
    bool hasFarTlas = (flags & 8192u) != 0u;
    bool arch2aDirectSunSpec = (flags & 65536u) != 0u;
    bool hasWaterHist = !isRefMode && ((flags & 1048576u) != 0u);

    // Lightweight unjittered surface disocclusion check BEFORE tracing so newly uncovered water
    // traces 2 spp; using unjittered center-of-pixel position eliminates +/-0.5 px recursive
    // bilinear blur & false `surfMoving` triggers when projecting with `matWorldToClipNoOffset`!
    float3 unjitWaterDir = camRay.dir;
    float3 unjitWaterPosW = waterPosW;
    ReconstructUnjitteredRayAndPos(px, waterDepth, unjitWaterDir, unjitWaterPosW);
    bool surfHistValid = false;
    bool surfMoving = false;
    if (hasWaterHist)
    {
        float4 surfPrevClip = mul(float4(unjitWaterPosW, 1.0f), g_Const.previousView.matWorldToClipNoOffset);
        if (surfPrevClip.w > 1e-4f)
        {
            float3 sNdc = surfPrevClip.xyz / surfPrevClip.w;
            float2 sUv = float2(sNdc.x * 0.5f + 0.5f, 0.5f - sNdc.y * 0.5f);
            if (all(sUv >= 0.0f) && all(sUv < 1.0f))
            {
                uint2 maxPx = uint2(max(g_Const.ptConsts.imageWidth, 1u) - 1u, max(g_Const.ptConsts.imageHeight, 1u) - 1u);
                uint2 sPx = min(uint2(sUv * g_Const.view.viewportSize), maxPx);
                float prevD = t_WaterHitT[sPx];
                if (prevD > 0.0f && isfinite(prevD) && abs(prevD - sNdc.z) <= max(prevD * 0.05f, 1e-5f))
                {
                    surfHistValid = true;
                    float2 pxMove = abs(sUv * g_Const.view.viewportSize - (float2(px) + 0.5f.xx));
                    surfMoving = (pxMove.x + pxMove.y) > 0.35f;
                }
            }
        }
    }

    uint spp = isRefMode ? 16u : ((!surfHistValid || rough > 0.15f) ? 2u : 1u);
    uint frameIdx = g_Const.ptConsts.frameIndex;
    float baseU1 = frac(WaterHash01(px, 97532u) + float(frameIdx & 63u) * 0.754877666f);
    float baseU2 = frac(WaterHash01(px, 97533u) + float(frameIdx & 63u) * 0.569840291f);

    float3 reflSum = float3(0.0f, 0.0f, 0.0f);
    float minHitT = 65504.0f;
    uint minHitInst = 0xFFFFu;

    [loop]
    for (uint s = 0u; s < spp; ++s)
    {
        float u1 = frac(baseU1 + (float(s) + 0.5f) / float(spp));
        float u2 = frac(baseU2 + float(s) * 0.61803399f);
        float3 sampleRad;
        float sampleHitT;
        uint sampleHitInst;
        TraceWaterRadianceSample(
            waterPosW, waterDepth, waterDist, waveN, V, rough, float2(u1, u2),
            sunDir, sunIrradPreExp, sunValid, hasFarTlas, true, 0.0f, false, isRefMode,
            sampleRad, sampleHitT, sampleHitInst);
        reflSum += sampleRad;
        if (sampleHitT < minHitT)
        {
            minHitT = sampleHitT;
            minHitInst = sampleHitInst;
        }
    }

    float3 avgRad = reflSum * (1.0f / float(spp));
    float ffCap = max(g_Const.ptConsts.fireflyFilterThreshold, 300.0f);
    float maxC = max(avgRad.r, max(avgRad.g, avgRad.b));
    if (maxC > ffCap)
        avgRad *= ffCap / maxC;

    // Virtual-point reprojected temporal EMA for water reflections along unjittered center ray
    // (`unjitWaterDir`), matching DLSS-RR `SpecularMvec` parallax with ZERO static +/-0.5 px blur!
    // BUG-51: Use direction-only `w = 0` reprojection on sky hits instead of finite `50000 m`.
    if (hasWaterHist && surfHistValid)
    {
        float4 prevClip = (minHitT > 0.0f && minHitT < 65000.0f)
            ? mul(float4(camRay.origin + unjitWaterDir * (waterDist + minHitT), 1.0f), g_Const.previousView.matWorldToClipNoOffset)
            : mul(float4(unjitWaterDir, 0.0f), g_Const.previousView.matWorldToClipNoOffset);
        if (prevClip.w > 1e-4f)
        {
            float3 prevNdc = prevClip.xyz / prevClip.w;
            float2 prevUv = float2(prevNdc.x * 0.5f + 0.5f, 0.5f - prevNdc.y * 0.5f);
            if (all(prevUv >= 0.0f) && all(prevUv < 1.0f))
            {
                uint2 maxPx = uint2(max(g_Const.ptConsts.imageWidth, 1u) - 1u, max(g_Const.ptConsts.imageHeight, 1u) - 1u);
                uint2 prevPx = min(uint2(prevUv * g_Const.view.viewportSize), maxPx);
                float prevWaterD = t_WaterHitT[prevPx];
                float4 prevHist = t_RageAlbedo.SampleLevel(s_LinearClampSampler, prevUv, 0.0f);
                float histExpRatio = asfloat(g_MiniConst.params1.x);
                if (!isfinite(histExpRatio) || histExpRatio <= 1e-4f || histExpRatio > 1e4f)
                    histExpRatio = 1.0f;
                if (prevWaterD > 0.0f && isfinite(prevWaterD) && all(isfinite(prevHist)))
                {
                    float3 prevRad = max(prevHist.rgb * histExpRatio, 0.0f.xxx);
                    float prevHitT = prevHist.a;
                    float curL = dot(avgRad, float3(0.2126f, 0.7152f, 0.0722f));
                    float prevL = dot(prevRad, float3(0.2126f, 0.7152f, 0.0722f));
                    float relDiff = abs(curL - prevL) / max(max(curL, prevL), 0.05f);
                    float hitTJump = (prevHitT > 0.0f && minHitT > 0.0f && prevHitT < 65000.0f && minHitT < 65000.0f)
                        ? saturate(abs(minHitT - prevHitT) / max(max(minHitT, prevHitT), 2.0f))
                        : (((prevHitT < 65000.0f) != (minHitT < 65000.0f)) ? 1.0f : 0.0f);
                    // BUG-19(a): Match Stock `rr_own.hlsl` — daytime ocean waves (`rough = 0.13..0.33`) move
                    // every frame and DLSS-RR is already our primary temporal denoiser! Previously `smoothWave`
                    // collapsed to `0` at `rough >= 0.22`, locking `baseAlpha = 0.25` (75% stale wave history!)
                    // and smearing ocean ripples by 17% vs Reference/Stock. Keep high alpha (0.85..0.98) on
                    // animating ocean waves so ripples stay razor-sharp while dark/rough harbor reflections
                    // retain temporal stability!
                    float smoothWave = 1.0f - smoothstep(0.22f, 0.50f, rough);
                    float baseAlpha = surfMoving
                        ? lerp(0.75f, 0.96f, smoothWave)
                        : lerp(0.55f, 0.90f, smoothWave);
                    float crestReact = saturate(max(smoothstep(0.12f, 0.40f, relDiff), hitTJump));
                    float alpha = lerp(baseAlpha, 0.98f, crestReact);
                    avgRad = lerp(prevRad, avgRad, alpha);
                    if (prevHitT > 0.0f && prevHitT < 65000.0f)
                    {
                        if (minHitT > 0.0f && minHitT < 65000.0f)
                            minHitT = lerp(prevHitT, minHitT, max(alpha, 0.85f));
                        else if (!surfMoving && hitTJump < 0.25f)
                            minHitT = prevHitT;
                    }
                }
            }
        }
    }

    u_SecondarySurfacePositionNormal[px] = float4(avgRad, minHitT);
    u_GlassDepthHistOut[px] = waterDepth;

    // Arch 2A: GTA VI's native `PS_ResolveDeferred_0` (`2de553a08b3f5873`) composites `blur(t77) * F_water`
    // onto water (with coarse CSM `t81` direct-sun specular zeroed so Near+Far TLAS shadows govern sun
    // glitter). Inject exact Near+Far TLAS Beckmann sun specular divided by rough `EnvBRDFApprox2(0.02, rough^2, wNoV)`
    // (after `ffCap` on diffuse/env bounce so bright sun glints are never truncated!).
    if (arch2aDirectSunSpec && sunValid && sunDir.z > 0.01f)
    {
        float cloudTrans = RageEvalCloudShadow(waterPosW);
        if (cloudTrans > 0.001f)
        {
            bool sunVis = (waterDist >= 4000.0f)
                ? true
                : WaterTraceSunVisibility(waterPosW + float3(0.0f, 0.0f, 0.06f), sunDir, hasFarTlas);
            if (sunVis)
            {
                float3 Rspec = reflect(-V, waveN);
                float sinR = sin(clamp(sunDirParam.w, 0.00465f, 0.06f));
                float cosR = cos(clamp(sunDirParam.w, 0.00465f, 0.06f));
                float rDotS = dot(Rspec, sunDir);
                float3 Lrep = sunDir;
                if (rDotS >= cosR)
                {
                    Lrep = Rspec;
                }
                else
                {
                    float3 perp = Rspec - sunDir * rDotS;
                    float perpLen2 = dot(perp, perp);
                    if (perpLen2 > 1e-8f)
                        Lrep = normalize(sunDir * cosR + perp * (sinR * rsqrt(perpLen2)));
                }
                float wNoV = max(dot(waveN, V), 1e-3f);
                float wNoL = saturate(dot(waveN, Lrep));
                if (wNoL > 1e-4f)
                {
                    float3 H = normalize(Lrep + V);
                    float nDotH = saturate(dot(waveN, H));
                    float vDotH = saturate(dot(V, H));
                    float a = max(rough * rough, 0.01f);
                    float a2 = max(a * a, 1e-4f);
                    float nDotH2 = max(nDotH * nDotH, 1e-4f);
                    float D = exp(-(1.0f - nDotH2) / (a2 * nDotH2)) / max(3.14159265f * a2 * nDotH2 * nDotH2, 1e-6f);
                    float cV2 = max(wNoV * wNoV, 1e-4f);
                    float cL2 = max(wNoL * wNoL, 1e-4f);
                    float vV = 1.0f / max(a * (sqrt(max(1.0f - cV2, 0.0f)) / max(wNoV, 1e-3f)), 1e-4f);
                    float vL = 1.0f / max(a * (sqrt(max(1.0f - cL2, 0.0f)) / max(wNoL, 1e-3f)), 1e-4f);
                    float lamV = (vV >= 1.6f) ? 0.0f : (1.0f - 1.259f * vV + 0.396f * vV * vV) / max(3.535f * vV + 2.181f * vV * vV, 1e-4f);
                    float lamL = (vL >= 1.6f) ? 0.0f : (1.0f - 1.259f * vL + 0.396f * vL * vL) / max(3.535f * vL + 2.181f * vL * vL, 1e-4f);
                    float G = 1.0f / (1.0f + lamV + lamL);
                    float omVoH = 1.0f - vDotH;
                    float f5 = omVoH * omVoH;
                    f5 = f5 * f5 * omVoH;
                    float F = 0.02f + 0.97f * f5;
                    float normDisk = (a2 * (vDotH + 0.001f)) / max(a2 * (vDotH + 0.001f) + 0.25f * sinR * (sinR + 3.0f * a), 1e-6f);
                    float reflSunVis = (minHitT > 0.0f && minHitT < 65000.0f)
                        ? (1.0f - smoothstep(0.75f, 0.92f, dot(Rspec, sunDir)))
                        : 1.0f;
                    // Match `PS_ResolveDeferred_0`'s rough `EnvBRDFApprox2(0.02, rough^2, wNoV)` (`t84`).
                    float fEnv = max(WaterEnvBRDFApprox2(0.02f, rough * rough, wNoV), 0.02f);
                    float brdf = (F / fEnv) * (D * G / max(4.0f * wNoV, 1e-3f)) * normDisk;
                    float3 sunSpec = sunIrradPreExp * (cloudTrans * brdf * reflSunVis);
                    float maxS = max(sunSpec.r, max(sunSpec.g, sunSpec.b));
                    if (maxS > 600.0f)
                        sunSpec *= 600.0f / maxS;
                    avgRad += sunSpec;
                }
            }
        }
    }

    u_WaterReflRgb9e5[px] = EncodeRageRgb9e5(avgRad);
    u_WaterHitTOut[px] = minHitT;
    if (writeHitInst) u_ReflHitInst[px] = minHitInst;
}

// Populates GTA VI's native half-res `t81` (`960x544 R8G8_UNORM`, bound at `u65` = `u_NativeHdrSync`)
// with exact Near+Far TLAS ray-traced sun visibility & cloud shadow:
//   t81.r = geoSunVis * cloudTrans   (`v12` in `2de553a08b3f5873` `PS_ResolveDeferred_0`)
//   t81.g = cloudTrans               (`v13` in `PS_ResolveDeferred_0`)
// Letting `PS_ResolveDeferred_0` evaluate its native analytical per-pixel Beckmann sun specular +
// cloud-scatter SH tint AFTER the 1-4-tap `t77` blur completely eliminates pre-blur 600.0 sun-glint
// grain and `R9G9B9E5` shared-exponent quantization!
[numthreads(8, 8, 1)]
void V2WaterSunShadowCS(uint3 dispatchThreadID : SV_DispatchThreadID)
{
    uint2 hpx = dispatchThreadID.xy;
    uint halfW = g_MiniConst.params1.x;
    uint halfH = g_MiniConst.params1.y;
    if (hpx.x >= halfW || hpx.y >= halfH)
        return;

    float4 sunDirParam = t_CloudShadowParams[4];
    float4 sunIrradParam = t_CloudShadowParams[5];
    float3 sunDir = sunDirParam.xyz;
    bool sunValid = (sunIrradParam.w > 0.5f) && (sunDir.z > 0.01f);
    if (!sunValid)
    {
        u_NativeHdrSync[hpx] = float4(0.0f, 0.0f, 0.0f, 0.0f);
        return;
    }

    uint2 maxPx = uint2(max(g_Const.ptConsts.imageWidth, 1u) - 1u, max(g_Const.ptConsts.imageHeight, 1u) - 1u);
    uint2 basePx = hpx * 2u;
    bool hasFarTlas = (g_MiniConst.params2.z & 8192u) != 0u;

    // Sample up to 2 diagonal full-res water pixels inside the 2x2 half-res footprint (2x MSAA
    // shadow edges along bridges/piers/seawalls); fall back to the other diagonal if needed.
    static const uint2 kSub[4] = { uint2(0, 0), uint2(1, 1), uint2(1, 0), uint2(0, 1) };
    float sumSunCloud = 0.0f;
    float sumCloud = 0.0f;
    float cnt = 0.0f;
    [unroll]
    for (uint i = 0u; i < 4u; ++i)
    {
        if (cnt >= 2.0f)
            break;
        uint2 px = min(basePx + kSub[i], maxPx);
        float4 water = t_RageWater[px];
        float waterDepth = t_RageWaterDepth[px];
        uint waterAlpha = (uint)round(saturate(water.a) * 255.0f);
        if (!any(water.rgb > 0.0f) || (waterAlpha & 0xC0u) == 0u || !(waterDepth > 0.0f) || !isfinite(waterDepth))
            continue;
        float3 waterPosW;
        float waterDist;
        if (!ReconstructWaterPosW(px, waterDepth, waterPosW, waterDist))
            continue;
        float cloudTrans = saturate(RageEvalCloudShadow(waterPosW));
        float geoVis = 0.0f;
        if (cloudTrans > 0.001f)
        {
            geoVis = (waterDist >= 4000.0f)
                ? 1.0f
                : (WaterTraceSunVisibility(waterPosW + float3(0.0f, 0.0f, 0.06f), sunDir, hasFarTlas) ? 1.0f : 0.0f);
        }
        sumSunCloud += geoVis * cloudTrans;
        sumCloud += cloudTrans;
        cnt += 1.0f;
    }

    if (cnt > 0.0f)
    {
        float invC = 1.0f / cnt;
        u_NativeHdrSync[hpx] = float4(saturate(sumSunCloud * invC), saturate(sumCloud * invC), 0.0f, 1.0f);
    }
    else
    {
        u_NativeHdrSync[hpx] = float4(0.0f, 0.0f, 0.0f, 0.0f);
    }
}

// Unified hardware `RAY_FLAG_NONE` sealed-MLO shell probe shared by `V2CamMloProbeCS`
// and `V2GlassReflCS`: opaque `roomId != 0` MLO shells commit directly via `CommittedInstanceID()`,
// stepping past at most `maxSteps - 1` `roomId == 0` small props (lamps, beams, pitchers), while
// STOPPING immediately on solid static exterior architecture (`(hitMask & 0x80) != 0 && roomId == 0`)
// so outdoor porch soffits & stucco walls NEVER punch through into adjacent/upstairs MLO rooms (BUG-46)!
inline bool CamProbeRayHitsMloShellEx(float3 originW, float3 dir, float maxT, bool allowPortal, uint maxSteps)
{
    uint rejectMask = allowPortal ? 0x4100u : 0x5100u;
    float tMin = 0.01f;
    [loop]
    for (uint step = 0u; step < maxSteps; ++step)
    {
        if (tMin >= maxT)
            return false;
        RayDesc cr;
        cr.Origin = originW;
        cr.Direction = dir;
        cr.TMin = tMin;
        cr.TMax = maxT;
#if DARNER_DXR12_OMM
        RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> cq;
#else
        RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> cq;
#endif
        cq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xCAu, cr);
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
        // BUG-46: Stop immediately on solid static exterior building architecture (`0x80` OR `0x40`/`0x60`
        // overhangs/walls when `roomId == 0`) — never step through motel walkway overhangs or stucco walls!
        uint hitMask = (t_RageInstances.Load(cq.CommittedInstanceIndex() * 64u + 48u) >> 24u) & 0xFFu;
        if ((hitMask & 0xC0u) != 0u)
            return false;
        tMin = cq.CommittedRayT() + 0.01f;
    }
    return false;
}

inline bool CamProbeRayHitsMloShell(float3 originW, float3 dir, float maxT, bool allowPortal)
{
    return CamProbeRayHitsMloShellEx(originW, dir, maxT, allowPortal, 4u);
}

// BUG-27 + BUG-46: True 3D MLO room enclosure check. Walking outdoors under a stilt house wooden
// deck (`bridge-water`) or L-shaped 2-story motel walkway overhang (`ch2-sarc0006`) has `roomId == 0`
// ground below and open air on at least two sides, whereas every genuine MLO interior room has an
// MLO floor directly below (`-Z`, `roomId != 0`) OR camera-aligned forward + >= 3/4 horizontal
// MLO walls/portals surrounding the camera!
inline bool CamProbeHasMloEnclosure(float3 posW, float3 fwdN, float3 rightN)
{
    // 1. Direct downward floor check (max 1 step past a small rug/prop, never punching through decks):
    if (CamProbeRayHitsMloShellEx(posW, float3(0.0f, 0.0f, -1.0f), 6.0f, false, 2u))
        return true;
    // 2. Camera-aligned horizontal wall/portal enclosure: inside an MLO room, forward MUST hit an
    //    MLO wall/portal and at least 3 of 4 horizontal directions (`fwd, +right, -right, -fwd`)
    //    must hit MLO walls/portals (even if 1 behind-camera wall is frustum-culled!).
    float3 hDirs[4] = {
        normalize(float3(fwdN.xy, 0.05f)),
        normalize(float3(rightN.xy, 0.05f)),
        normalize(float3(-rightN.xy, 0.05f)),
        normalize(float3(-fwdN.xy, 0.05f))
    };
    if (!CamProbeRayHitsMloShellEx(posW, hDirs[0], 20.0f, true, 2u))
        return false;
    uint hHits = 1u;
    [loop]
    for (uint hi = 1u; hi < 4u; ++hi)
    {
        if (CamProbeRayHitsMloShellEx(posW, hDirs[hi], 20.0f, true, 2u))
        {
            hHits++;
            if (hHits >= 3u)
                return true;
        }
    }
    return false;
}

inline bool CamProbePointInSealedMloCanopy(float3 posW, out bool outHitCeil, float3 fwdN, float3 rightN)
{
    outHitCeil = false;
    uint hits = 0u;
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
        bool hit = CamProbeRayHitsMloShell(posW, d, 16.0f, allowPortal);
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
                    return CamProbeHasMloEnclosure(posW, fwdN, rightN);
            }
            if (hits + (4u - di) < 3u)
                return false;
        }
    }
    return (hits >= 3u) && CamProbeHasMloEnclosure(posW, fwdN, rightN);
}

inline bool CamProbePointInSealedMloCanopy(float3 posW, out bool outHitCeil)
{
    float3 right = float3(
        g_Const.view.matWorldToView[0][0],
        g_Const.view.matWorldToView[1][0],
        g_Const.view.matWorldToView[2][0]);
    float rl = length(right);
    float3 rightN = (rl > 1e-4f) ? (right / rl) : float3(1.0f, 0.0f, 0.0f);
    float3 fwd = -float3(
        g_Const.view.matWorldToView[0][2],
        g_Const.view.matWorldToView[1][2],
        g_Const.view.matWorldToView[2][2]);
    float fl = length(fwd);
    float3 fwdN = (fl > 1e-4f) ? (fwd / fl) : float3(0.0f, 1.0f, 0.0f);
    return CamProbePointInSealedMloCanopy(posW, outHitCeil, fwdN, rightN);
}

inline bool CamOffsetCrossesMloPortal(float3 a, float3 b)
{
    float3 delta = b - a;
    float dist = length(delta);
    if (!(dist > 1e-4f) || !isfinite(dist))
        return false;
    RayDesc pr;
    pr.Origin = a;
    pr.Direction = delta / dist;
    pr.TMin = 0.0005f;
    pr.TMax = dist + 0.002f;
#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> pq;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> pq;
#endif
    // BUG-46: Widen mask `0xCAu -> 0xCEu` to also block stepping through dynamic exterior doors (`0x04`).
    pq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xCEu, pr);
    while (pq.Proceed())
    {
        if (pq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
        {
            uint cRoute = RageRouteIndex(
                pq.CandidateInstanceContributionToHitGroupIndex(),
                pq.CandidateGeometryIndex());
            uint w0 = t_RageRouting.Load(cRoute * 116u);
            if ((w0 & 0x1000u) != 0u)
            {
                pq.Abort();
                return true;
            }
            if ((w0 & 0x5100u) == 0u)
                pq.CommitNonOpaqueTriangleHit();
        }
    }
    // BUG-27: Never allow offset probes (`fwdN * 0.60..1.60 m`) to teleport through solid opaque
    // exterior walls or wooden stilt-house decks into an adjacent/upstairs MLO room!
    return (pq.CommittedStatus() == COMMITTED_TRIANGLE_HIT);
}

inline bool CamProbeRayEscapesOpenSky(float3 originW, float3 dir)
{
    RayDesc sr;
    sr.Origin = originW;
    sr.Direction = dir;
    sr.TMin = 0.02f;
    sr.TMax = 40.0f;
#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> sq;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> sq;
#endif
    sq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xCAu, sr);
    bool hitPortal = false;
    while (sq.Proceed())
    {
        if (sq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
        {
            uint cRoute = RageRouteIndex(
                sq.CandidateInstanceContributionToHitGroupIndex(),
                sq.CandidateGeometryIndex());
            uint w0 = t_RageRouting.Load(cRoute * 116u);
            if ((w0 & 0x1000u) != 0u)
            {
                hitPortal = true;
                sq.Abort();
                break;
            }
            if ((w0 & 0x5100u) == 0u && RageReadSecondaryRoomIdFromInstId(sq.CandidateInstanceID()) != 0u)
            {
                sq.CommitNonOpaqueTriangleHit();
                sq.Abort();
                break;
            }
        }
    }
    return !hitPortal && (sq.CommittedStatus() == COMMITTED_NOTHING);
}

inline bool CamIsInSealedMloRoom()
{
    float3 camP = g_Const.ptConsts.camera.PosW;
    float3 right = float3(
        g_Const.view.matWorldToView[0][0],
        g_Const.view.matWorldToView[1][0],
        g_Const.view.matWorldToView[2][0]);
    float rl = length(right);
    float3 rightN = (rl > 1e-4f) ? (right / rl) : float3(1.0f, 0.0f, 0.0f);
    float3 fwd = -float3(
        g_Const.view.matWorldToView[0][2],
        g_Const.view.matWorldToView[1][2],
        g_Const.view.matWorldToView[2][2]);
    float fl = length(fwd);
    float3 fwdN = (fl > 1e-4f) ? (fwd / fl) : float3(0.0f, 1.0f, 0.0f);

    // BUG-46: Topological in-frustum open-sky early-out: if the camera is NOT standing over an MLO
    // floor (`-Z`) AND >= 2/3 forward-upward in-frustum sightlines escape cleanly to open sky with
    // zero MLO hits & zero `0x1000` portals, the camera is provably OUTDOORS (e.g. orbiting under
    // the 2-story Starlite Motel walkway overhang in `ch2-sarc0006`!) -> immediately return false!
    if (!CamProbeRayHitsMloShellEx(camP, float3(0.0f, 0.0f, -1.0f), 6.0f, false, 2u))
    {
        uint openCnt = 0u;
        float3 skyDirs[3] = {
            normalize(fwdN + float3(0.0f, 0.0f, 0.15f)),
            normalize(fwdN + rightN * 0.35f + float3(0.0f, 0.0f, 0.15f)),
            normalize(fwdN - rightN * 0.35f + float3(0.0f, 0.0f, 0.15f))
        };
        [unroll]
        for (uint si = 0u; si < 3u; ++si)
        {
            if (CamProbeRayEscapesOpenSky(camP, skyDirs[si]))
                openCnt++;
        }
        if (openCnt >= 2u)
            return false;
    }

    // BUG-20 + BUG-46: Probe forward along the camera's unobstructed sightline (`0.60 / 1.10 / 1.60 m`)
    // even when the ceiling directly above `camera.PosW` is frustum-culled behind the near plane
    // (e.g. `ch1-sarc0010` kitchen corner!). Dropped backward `-fwdN * 0.25f` probe that backed into
    // exterior motel walls during 360-degree camera orbits!
    float3 offsets[7] = {
        float3(0.0f, 0.0f, 0.0f),
        rightN * 0.25f,
        -rightN * 0.25f,
        fwdN * 0.25f,
        fwdN * 0.60f,
        fwdN * 1.10f,
        fwdN * 1.60f
    };
    [loop]
    for (uint attempt = 0u; attempt < 7u; ++attempt)
    {
        if (attempt >= 4u && fl <= 1e-4f)
            break;
        float3 probeP = camP + offsets[attempt];
        if (attempt > 0u && CamOffsetCrossesMloPortal(camP, probeP))
            continue;
        bool hitCeil = false;
        if (CamProbePointInSealedMloCanopy(probeP, hitCeil, fwdN, rightN))
            return true;
    }
    return false;
}

inline bool GlassFrontSideIsInsideMlo(float3 glassPosW, float3 V, bool camInMlo)
{
    if (!camInMlo)
        return false;
    // Camera is inside a sealed MLO room: check if `camera.PosW -> glassPosW` crosses a `0x1000`
    // MLO portal. If NOT, the glass sits in the same sealed room -> fast-path `true`.
    // If it DOES cross a `0x1000` portal, distinguish an interior-to-interior doorway (e.g. motel
    // kitchenette -> bedroom in `ch2-sarc0001`) from an interior-to-exterior doorway looking out
    // at an outdoor car windshield by testing the MLO canopy 5 cm on the camera-facing air side
    // (`glassPosW + V * 0.05`, never along curved prop normals that can punch through floors!).
    float3 camPos = g_Const.ptConsts.camera.PosW;
    float3 toGlass = glassPosW - camPos;
    float dist = length(toGlass);
    if (dist <= 0.05f)
        return true;
    RayDesc pray;
    pray.Origin = camPos;
    pray.Direction = toGlass / dist;
    pray.TMin = 0.01f;
    pray.TMax = max(dist - 0.04f, 0.02f);
#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> pq;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> pq;
#endif
    pq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xCAu, pray);
    bool crossedPortal = false;
    while (pq.Proceed())
    {
        if (pq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
        {
            uint candRoute = RageRouteIndex(
                pq.CandidateInstanceContributionToHitGroupIndex(),
                pq.CandidateGeometryIndex());
            if ((t_RageRouting.Load(candRoute * 116u) & 0x1000u) != 0u)
            {
                crossedPortal = true;
                pq.Abort();
                break;
            }
        }
    }
    if (!crossedPortal)
        return true;
    bool hitCeil = false;
    return CamProbePointInSealedMloCanopy(glassPosW + V * 0.05f, hitCeil);
}

// RTXPT v2 Native Path-Traced Forward Glass Reflection Pass (`V2GlassReflCS`).
// Replaces GTA VI's retired `1069ceb574bc92ca` (`sr_denoising:CS_TemporalResolveAlpha`) under
// Arch 2A, tracing DXR 1.2 OMM path-traced reflections (`SceneBVH` + `FarSceneBVH` + local lights +
// sky) directly into GTA VI's `R32_UINT` RGB9E5 alpha reflection UAV (`u31`), so GTA VI's native
// forward glass pixel shaders composite crisp 3D reflections + refraction + tint + smudges 1:1!
groupshared uint gs_GlassTileHasGlass;
groupshared uint gs_GlassTileCamInMlo;
groupshared float4 gs_GlassRadDepth[64];

[numthreads(8, 8, 1)]
void V2GlassReflCS(uint3 dispatchThreadID : SV_DispatchThreadID, uint3 groupThreadID : SV_GroupThreadID, uint groupIndex : SV_GroupIndex)
{
    uint2 px = dispatchThreadID.xy;
    bool inBounds = (px.x < g_Const.ptConsts.imageWidth && px.y < g_Const.ptConsts.imageHeight);
    uint2 gw = inBounds ? t_RageGlassLayer[px] : uint2(0u, 0u);
    float glassDepth = asfloat(gw.y);
    uint gp = gw.x & 0xFFFFFFu;
    bool hasGlassPx = inBounds && (gp != 0u) && (glassDepth > 0.0f) && isfinite(glassDepth);

    // Evaluate frame-uniform `CamIsInSealedMloRoom()` ONCE per 8x8 tile containing glass
    // (0 rays on empty tiles, 64x fewer rays on glass tiles, 100% identical to `V2CamMloProbeCS`!).
    if (groupIndex == 0u)
    {
        gs_GlassTileHasGlass = 0u;
        gs_GlassTileCamInMlo = 0u;
    }
    GroupMemoryBarrierWithGroupSync();
    if (hasGlassPx)
        InterlockedOr(gs_GlassTileHasGlass, 1u);
    GroupMemoryBarrierWithGroupSync();
    bool writeHitInst = (g_MiniConst.params2.z & (1u << 27u)) != 0u;
    if (gs_GlassTileHasGlass == 0u)
    {
        if (inBounds)
        {
            u_WaterReflRgb9e5[px] = 0u;
            u_WaterHitTOut[px] = 0.0f;
            if (writeHitInst) u_ReflHitInst[px] = 0xFFFFu;
            u_SecondarySurfacePositionNormal[px] = float4(0.0f, 0.0f, 0.0f, 0.0f);
            u_GlassDepthHistOut[px] = 0.0f;
        }
        return;
    }
    if (groupIndex == 0u)
    {
        if ((g_MiniConst.params2.z & 33554432u) != 0u)
        {
            gs_GlassTileCamInMlo = ((g_MiniConst.params2.z & 67108864u) != 0u) ? 1u : 0u;
        }
        else
        {
            bool hasStage3CamMlo = (g_MiniConst.params2.z & 16777216u) != 0u;
            gs_GlassTileCamInMlo = hasStage3CamMlo
                ? ((u_ProbeBuffer.Load(252u) != 0u) ? 1u : 0u)
                : (CamIsInSealedMloRoom() ? 1u : 0u);
        }
    }
    GroupMemoryBarrierWithGroupSync();

    float3 glassPosW = float3(0.0f, 0.0f, 0.0f);
    float glassDist = 0.0f;
    bool validGlass = hasGlassPx && ReconstructWaterPosW(px, glassDepth, glassPosW, glassDist);

    uint flags = g_MiniConst.params2.z;
    bool isRefMode = (flags & 16u) != 0u;
    bool hasFarTlas = (flags & 8192u) != 0u;
    bool hasGlassHist = !isRefMode && ((flags & 1048576u) != 0u);
    uint2 maxPx = uint2(max(g_Const.ptConsts.imageWidth, 1u) - 1u, max(g_Const.ptConsts.imageHeight, 1u) - 1u);

    Ray camRay = (Ray)0;
    float glassRough = 0.04f;
    bool isCurvedLens = false;
    float3 sampleRad = float3(0.0f, 0.0f, 0.0f);
    float curHitT = 65504.0f;
    uint curHitInst = 0xFFFFu;

    if (validGlass)
    {
        float2 ge = float2((float)(gp & 0xFFFu), (float)((gp >> 12u) & 0xFFFu)) * (1.0f / 2047.5f) - 1.0f;
        float3 gn = float3(ge, 1.0f - abs(ge.x) - abs(ge.y));
        float gt = saturate(-gn.z);
        gn.x -= gn.x >= 0.0f ? gt : -gt;
        gn.y -= gn.y >= 0.0f ? gt : -gt;
        float gl2 = dot(gn, gn);
        float3 glassN = (gl2 > 1e-8f) ? (gn * rsqrt(gl2)) : float3(0.0f, 0.0f, 1.0f);
        glassRough = clamp(float((gw.x >> 24u) & 31u) * (1.0f / 31.0f), 0.02f, 1.0f);

        camRay = Bridge::computeCameraRay(px);
        float3 V = -camRay.dir;
        if (dot(glassN, V) < 0.0f)
            glassN = -glassN;
        float nDotV = dot(glassN, V);
        if (nDotV < 0.02f)
            glassN = normalize(glassN - V * (nDotV - 0.02f));

        float4 sunDirParam = t_CloudShadowParams[4];
        float4 sunIrradParam = t_CloudShadowParams[5];
        float3 sunDir = sunDirParam.xyz;
        float3 sunIrradPreExp = sunIrradParam.rgb;
        bool sunValid = sunIrradParam.w > 0.5f;

        // NEVER read behind-glass opaque `t_RageStencil[px]` / `t_RageInteriorMask[px]` to classify
        // exterior-facing MLO windows (on `ch1-sarc0000` the indoor room behind the sliding glass door
        // has stencil bit 3 = 1, and an exterior roof eave hangs right above the door frame!).
        bool glassInMlo = GlassFrontSideIsInsideMlo(glassPosW, V, gs_GlassTileCamInMlo != 0u);
        float glassIntW = glassInMlo ? 1.0f : 0.0f;
        // BUG-45: Measure local glass normal curvature so curved car taillight/headlight lenses use
        // multi-spp + stable surface-pane reprojection + 2x2 depth-gated gather (eliminating boiling!).
        float glassCurv = 0.0f;
        {
            uint2 gwR = t_RageGlassLayer[min(px + uint2(1u, 0u), maxPx)];
            uint2 gwD = t_RageGlassLayer[min(px + uint2(0u, 1u), maxPx)];
            uint pR = gwR.x & 0xFFFFFFu;
            if (pR != 0u && abs(asfloat(gwR.y) - glassDepth) <= max(glassDepth * 0.03f, 1e-4f))
            {
                float2 eR = float2((float)(pR & 0xFFFu), (float)((pR >> 12u) & 0xFFFu)) * (1.0f / 2047.5f) - 1.0f;
                float3 nR = float3(eR, 1.0f - abs(eR.x) - abs(eR.y));
                float tR = saturate(-nR.z);
                nR.x -= nR.x >= 0.0f ? tR : -tR;
                nR.y -= nR.y >= 0.0f ? tR : -tR;
                float lR = dot(nR, nR);
                if (lR > 1e-8f)
                    glassCurv = max(glassCurv, 1.0f - abs(dot(glassN, nR * rsqrt(lR))));
            }
            uint pD = gwD.x & 0xFFFFFFu;
            if (pD != 0u && abs(asfloat(gwD.y) - glassDepth) <= max(glassDepth * 0.03f, 1e-4f))
            {
                float2 eD = float2((float)(pD & 0xFFFu), (float)((pD >> 12u) & 0xFFFu)) * (1.0f / 2047.5f) - 1.0f;
                float3 nD = float3(eD, 1.0f - abs(eD.x) - abs(eD.y));
                float tD = saturate(-nD.z);
                nD.x -= nD.x >= 0.0f ? tD : -tD;
                nD.y -= nD.y >= 0.0f ? tD : -tD;
                float lD = dot(nD, nD);
                if (lD > 1e-8f)
                    glassCurv = max(glassCurv, 1.0f - abs(dot(glassN, nD * rsqrt(lD))));
            }
        }
        isCurvedLens = (glassCurv > 0.015f);

        // BUG-29 + BUG-45: Use 4 stratified R2 samples on rough/indoor glass and 2 spp on curved car
        // lenses (taillights/headlights) so tiny lens reflections converge smoothly with zero boiling!
        uint spp = isRefMode ? 16u : ((glassRough > 0.06f || glassInMlo) ? 4u : (isCurvedLens ? 2u : 1u));
        uint frameIdx = g_Const.ptConsts.frameIndex;
        float baseU1 = frac(WaterHash01(px, 97532u) + float(frameIdx & 31u) * 0.754877666f);
        float baseU2 = frac(WaterHash01(px, 97533u) + float(frameIdx & 31u) * 0.569840291f);

        float3 reflSum = float3(0.0f, 0.0f, 0.0f);
        float hitTSum = 0.0f;
        float hitTCnt = 0.0f;
        float bestNearT = 65504.0f;
        [loop]
        for (uint s = 0u; s < spp; ++s)
        {
            float u1 = frac(baseU1 + (float(s) + 0.5f) / float(spp));
            float u2 = frac(baseU2 + float(s) * 0.61803399f);
            float3 sRad;
            float sHitT;
            uint sHitInst;
            TraceWaterRadianceSample(
                glassPosW, glassDepth, glassDist, glassN, V, glassRough, float2(u1, u2),
                sunDir, sunIrradPreExp, sunValid, hasFarTlas, false, glassIntW, glassInMlo, isRefMode,
                sRad, sHitT, sHitInst);
            reflSum += sRad;
            if (isfinite(sHitT) && sHitT > 1e-3f && sHitT < 65000.0f)
            {
                hitTSum += sHitT;
                hitTCnt += 1.0f;
                if (sHitInst != 0xFFFFu && sHitT < bestNearT)
                {
                    bestNearT = sHitT;
                    curHitInst = sHitInst;
                }
            }
        }
        sampleRad = reflSum * (1.0f / float(spp));

        float ffCap = max(g_Const.ptConsts.fireflyFilterThreshold, 10.0f);
        if (!isRefMode && glassInMlo)
            ffCap = min(ffCap, max(g_Const.ptConsts.preExposedGrayLuminance * 12.0f, 8.0f));
        float maxC = max(sampleRad.r, max(sampleRad.g, sampleRad.b));
        if (maxC > ffCap)
            sampleRad *= ffCap / maxC;

        curHitT = (hitTCnt > 0.0f) ? (hitTSum / hitTCnt) : 65504.0f;
    }

    // BUG-29b: Uniform 8x8 groupshared 3x3 depth-matched spatial firefly rejection BEFORE temporal
    // EMA so isolated 1-px white/cyan/orange glass sparks are never baked into history!
    gs_GlassRadDepth[groupIndex] = validGlass ? float4(sampleRad, glassDepth) : float4(0.0f, 0.0f, 0.0f, 0.0f);
    GroupMemoryBarrierWithGroupSync();

    if (!validGlass)
    {
        if (inBounds)
        {
            u_WaterReflRgb9e5[px] = 0u;
            u_WaterHitTOut[px] = 0.0f;
            if (writeHitInst) u_ReflHitInst[px] = 0xFFFFu;
            u_SecondarySurfacePositionNormal[px] = float4(0.0f, 0.0f, 0.0f, 0.0f);
            u_GlassDepthHistOut[px] = 0.0f;
        }
        return;
    }

    if (!isRefMode)
    {
        int2 lt = int2(groupThreadID.xy);
        float dTol = max(glassDepth * 0.05f, 1e-4f);
        float top1Lum = 0.0f;
        float top2Lum = 0.0f;
        uint validNbrs = 0u;
        [unroll]
        for (int dy = -1; dy <= 1; ++dy)
        {
            int ny = lt.y + dy;
            if (ny < 0 || ny > 7) continue;
            [unroll]
            for (int dx = -1; dx <= 1; ++dx)
            {
                if (dx == 0 && dy == 0) continue;
                int nx = lt.x + dx;
                if (nx < 0 || nx > 7) continue;
                float4 nr = gs_GlassRadDepth[uint(ny * 8 + nx)];
                if (nr.a > 0.0f && abs(nr.a - glassDepth) <= dTol)
                {
                    float nl = dot(nr.rgb, float3(0.2126f, 0.7152f, 0.0722f));
                    if (nl > top1Lum) { top2Lum = top1Lum; top1Lum = nl; }
                    else if (nl > top2Lum) { top2Lum = nl; }
                    validNbrs++;
                }
            }
        }
        if (validNbrs >= 3u)
        {
            float cLum = dot(sampleRad, float3(0.2126f, 0.7152f, 0.0722f));
            float spatialCap = max(top2Lum * 2.2f + g_Const.ptConsts.preExposedGrayLuminance * 0.25f, 0.10f);
            if (cLum > spatialCap)
                sampleRad *= spatialCap / max(cLum, 1e-5f);
        }
    }

    // Virtual-point reprojected temporal EMA along unjittered center ray (`unjitGlassDir`),
    // matching DLSS-RR `SpecularMvec` parallax with ZERO static +/-0.5 px recursive bilinear blur!
    // BUG-51: Use direction-only `w = 0` sky reprojection AND ramp `alpha -> 1.0` smoothly on
    // moving glass (`pxMove >= 1.5 px`, matching Stock `rr_own.hlsl`) so DLSS-RR is the sole
    // temporal denoiser on moving car windows & panning building windows (zero double-EMA lag!),
    // while preserving speckle-free temporal stability on static indoor glass (terrarium/tables)!
    if (hasGlassHist)
    {
        float3 unjitGlassDir = camRay.dir;
        float3 unjitGlassPosW = glassPosW;
        ReconstructUnjitteredRayAndPos(px, glassDepth, unjitGlassDir, unjitGlassPosW);
        float4 prevClip = (!isCurvedLens && curHitT >= 65000.0f)
            ? mul(float4(unjitGlassDir, 0.0f), g_Const.previousView.matWorldToClipNoOffset)
            : mul(float4(isCurvedLens ? unjitGlassPosW : (camRay.origin + unjitGlassDir * (glassDist + curHitT)), 1.0f),
                g_Const.previousView.matWorldToClipNoOffset);
        if (prevClip.w > 1e-4f)
        {
            float3 prevNdc = prevClip.xyz / prevClip.w;
            float2 prevUv = float2(prevNdc.x * 0.5f + 0.5f, 0.5f - prevNdc.y * 0.5f);
            if (all(prevUv >= 0.0f) && all(prevUv < 1.0f))
            {
                float2 pxMove = abs(prevUv * g_Const.view.viewportSize - (float2(px) + 0.5f.xx));
                float moveRamp = smoothstep(0.35f, 1.50f, pxMove.x + pxMove.y);
                if (moveRamp < 0.999f)
                {
                    float2 fCoord = prevUv * g_Const.view.viewportSize - 0.5f.xx;
                    int2 baseI = int2(floor(fCoord));
                    float2 fracC = saturate(fCoord - float2(baseI));
                    float w00 = (1.0f - fracC.x) * (1.0f - fracC.y);
                    float w10 = fracC.x * (1.0f - fracC.y);
                    float w01 = (1.0f - fracC.x) * fracC.y;
                    float w11 = fracC.x * fracC.y;
                    int2 maxI = int2(maxPx);
                    float depthTol = max(glassDepth * 0.12f, 1e-4f);
                    float3 histSum = float3(0.0f, 0.0f, 0.0f);
                    float histW = 0.0f;
                    [unroll]
                    for (int cy = 0; cy <= 1; ++cy)
                    {
                        [unroll]
                        for (int cx = 0; cx <= 1; ++cx)
                        {
                            int2 cp = clamp(baseI + int2(cx, cy), int2(0, 0), maxI);
                            float cD = t_RageWaterDepth.Load(int3(cp, 0));
                            if (cD > 0.0f && isfinite(cD) && abs(cD - glassDepth) <= depthTol)
                            {
                                float4 cH = t_RageStockColor.Load(int3(cp, 0));
                                if (all(isfinite(cH)) && abs(cH.a - glassRough) < 0.15f)
                                {
                                    float cw = (cy == 0) ? ((cx == 0) ? w00 : w10) : ((cx == 0) ? w01 : w11);
                                    histSum += max(cH.rgb, 0.0f.xxx) * cw;
                                    histW += cw;
                                }
                            }
                        }
                    }
                    if (histW > 0.05f)
                    {
                        float expRatio = asfloat(g_MiniConst.params1.x);
                        if (!isfinite(expRatio) || expRatio <= 1e-4f || expRatio > 1e4f)
                            expRatio = 1.0f;
                        uint glassHistAge = g_MiniConst.params1.z;
                        float3 prevRad = max((histSum / histW) * expRatio, 0.0f.xxx);
                        float prevLum = dot(prevRad, float3(0.2126f, 0.7152f, 0.0722f));
                        float curLum = dot(sampleRad, float3(0.2126f, 0.7152f, 0.0722f));
                        // BUG-29b: Exposure-relative EMA clamp active from `glassHistAge >= 2u` (prevents
                        // initial frames from baking 40+ spikes into history on dark indoor terrarium glass!).
                        if (glassHistAge >= 2u)
                        {
                            float softCap = max(prevLum * 2.5f + g_Const.ptConsts.preExposedGrayLuminance * 0.5f, 0.12f);
                            if (curLum > softCap)
                                sampleRad *= softCap / max(curLum, 1e-5f);
                        }
                        float baseStaticAlpha = (glassRough > 0.06f) ? 0.12f : 0.16f;
                        float ageAlpha = rcp(float(min(glassHistAge, 16u)) + 1.0f);
                        float alpha = lerp(max(baseStaticAlpha, ageAlpha), 1.0f, moveRamp);
                        sampleRad = lerp(prevRad, sampleRad, alpha);
                    }
                }
            }
        }
    }

    u_SecondarySurfacePositionNormal[px] = float4(sampleRad, glassRough);
    u_GlassDepthHistOut[px] = glassDepth;
    u_WaterReflRgb9e5[px] = EncodeRageRgb9e5(sampleRad);
    u_WaterHitTOut[px] = curHitT;
    if (writeHitInst) u_ReflHitInst[px] = curHitInst;
}

// 1-thread per-frame camera sealed-MLO canopy probe (`u_ProbeBuffer[252]` = 0 or 1):
// Dispatched ONCE right before `BuildLayers`/`PathTracerFill` (`Dispatch(1,1,1)` = ~2 us),
// eliminating 20M+ per-pixel & per-bounce `FORCE_NON_OPAQUE` BVH walks and stripping the
// camera canopy loop completely out of `fill_rgs` & `fill_chs` DXIL!
[numthreads(1, 1, 1)]
void V2CamMloProbeCS(uint3 dtid : SV_DispatchThreadID)
{
    // BUG-46: Use GTA VI's exact `CPortalTracker` ground truth (`roomIdx > 0 && CInteriorInst != NULL`)
    // when available (bit 25 = valid, bit 26 = in MLO room; 0 BVH rays, 0% false positives under
    // outdoor motel overhangs & stilt decks!), falling back to `CamIsInSealedMloRoom()` otherwise.
    bool inMlo = ((g_MiniConst.params2.z & 33554432u) != 0u)
        ? ((g_MiniConst.params2.z & 67108864u) != 0u)
        : CamIsInSealedMloRoom();
    u_ProbeBuffer.Store(252u, inMlo ? 1u : 0u);
}

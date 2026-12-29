// Shared reflection & visibility helpers for `V2WaterSunShadow.hlsl`, `V2WaterRefl.hlsl`,
// and `V2GlassRefl.hlsl`. Unifies portal-exterior validation (`RagePortalExitsExterior`),
// multi-attempt local-light continuation + Pair A `0x8Au` unshadowed MLO wall checks,
// hardware-fast `FarSceneBVH` sun occlusion (`RageFarTlasOccludesRay`), and Far-TLAS shading
// (3D tree impostors, BUG-61 glass emissive bit-16 + pre-exposure, live `t_EntityEmissive`,
// sky sanitization, and live `rt_sun_bounce_scale`) across water and glass passes.

#ifndef __RAGE_REFL_COMMON_HLSLI__
#define __RAGE_REFL_COMMON_HLSLI__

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

// Reconstruct camera-relative 3D water/glass surface position from reverse-Z depth.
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

// Fast 1-ray exterior-portal validator for reflection shaders: after a ray crosses its farthest
// `0x1000` MLO portal at `lastPortalT`, stepping 65 cm past the portal and checking straight-up
// `+Z` for a `roomId != 0` MLO ceiling distinguishes an interior room-to-room archway (ceiling
// directly overhead -> still indoors!) from an exterior window/doorway (open sky -> outdoors!)
// in 1-2 BVH rays instead of 60 rays (preventing 2s TDR in 8-16 spp `Mode::Reference`!).
inline bool RageReflPortalExitsExterior(float3 origin, float3 dir, float lastPortalT)
{
    if (!(lastPortalT >= 0.0f))
        return false;
    float3 stepDir = (dir.z > 0.5f) ? normalize(float3(dir.xy, 0.25f)) : dir;
    return !RageRayHitsMloShellEx(origin + dir * lastPortalT + stepDir * 0.65f, float3(0.0f, 0.0f, 1.0f), 16.0f, false, 2u);
}

// Fast short-range local sky-visibility occlusion ray for reflected porch/dock/interior hits.
// When `requirePortal` is true (indoor MLO reflection hits), tracks `lastPortalT` and validates
// `RageReflPortalExitsExterior` so interior room-to-room archways never masquerade as open
// outdoor windows and leak daylight into indoor glass!
inline float RageReflTraceSkyOcclusion(float3 origin, float3 dir, bool requirePortal = false)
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
    float lastPortalT = -1.0f;
    oq.TraceRayInline(SceneBVH, requirePortal ? RAY_FLAG_NONE : RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH, 0xDFu, oray);
    while (oq.Proceed())
    {
        if (oq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
        {
            if (requirePortal)
            {
                uint candRoute = RageRouteIndex(oq.CandidateInstanceContributionToHitGroupIndex(), oq.CandidateGeometryIndex());
                if ((t_RageRouting.Load(candRoute * 116u) & 0x1000u) != 0u)
                    lastPortalT = max(lastPortalT, oq.CandidateTriangleRayT());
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
    if (requirePortal && !RageReflPortalExitsExterior(origin, dir, lastPortalT))
        return 0.0f;
    return 1.0f;
}

// Unified local-light shadow ray (`0xDF` on glass incl. `0x08|0x02` GI-only MLO interior shells,
// `0xD5` on water; Pair A `0x8Au` static MLO architecture mid-span check on unshadowed fill lights)
// with bounded continuation (`maxAttempts = 2` on Bounce 1, `1` on Bounce 2) so skipping owner
// fixtures, clear `0x4000` glass, or bulb-exit backfaces tests walls behind without TDR spikes!
inline bool RageReflTraceLocalLightVisibility(float3 origin, float3 dir, float dist, bool clampHorizon, uint clipIdx = 0u, uint maxContAttempts = 2u)
{
    if (dist <= 0.08f)
        return true;
    bool hasRtShadow = true;
    bool unshadowedArchOnly = false;
    float nearBias = 0.03f;
    if (clipIdx != 0u)
    {
        uint okW = t_RageLightClips[clipIdx - 1u].ownerKeysBias.w;
        if ((okW & (1u << 16u)) != 0u)
        {
            hasRtShadow = ((okW & (1u << 20u)) != 0u);
            // Pair A + BUG-63: Genuinely unshadowed fill lights (`shStr <= 0.004`) still test
            // `0x8Au` static MLO walls in the mid-span so adjacent-room lights never bleed through
            // concrete walls into reflections while recessed strips/overhangs shine freely!
            float shStr = (float)((okW >> 8u) & 0xFFu) * (1.0f / 255.0f);
            if (shStr <= 0.004f)
                unshadowedArchOnly = true;
        }
        nearBias = max(RageLightShadowNearBias(clipIdx), 0.03f);
    }
    float backLim = hasRtShadow ? 0.25f : nearBias;
    RayDesc lray;
    lray.Origin = origin;
    lray.Direction = dir;
    lray.TMin = 0.03f;
    lray.TMax = max(0.04f, dist - nearBias);
    if (unshadowedArchOnly)
    {
        lray.TMin = max(lray.TMin, 0.25f);
        lray.TMax = dist - 0.40f;
        if (lray.TMin >= lray.TMax)
            return true;
    }
    uint visMask = unshadowedArchOnly ? 0x8Au : (clampHorizon ? 0xD5u : 0xDFu);
#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> lq;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> lq;
#endif
    const uint maxAttempts = unshadowedArchOnly ? 1u : max(maxContAttempts, 1u);
    [loop]
    for (uint attempt = 0u; attempt < maxAttempts; ++attempt)
    {
        lq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, visMask, lray);
        while (lq.Proceed())
        {
            if (lq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
            {
                float ct = lq.CandidateTriangleRayT();
                uint cContrib = lq.CandidateInstanceContributionToHitGroupIndex();
                uint cGeom = lq.CandidateGeometryIndex();
                uint cRoute = RageRouteIndex(cContrib, cGeom);
                if (!unshadowedArchOnly)
                {
                    if (clipIdx != 0u && RageIsLightOwnerFixtureHit(clipIdx, lq.CandidateInstanceID(), cContrib))
                        continue;
                    if (!lq.CandidateTriangleFrontFace() && (dist - ct) < backLim)
                        continue;
                    if (RageGlassShadowTransmittance(cRoute, lq.CandidatePrimitiveIndex(), lq.CandidateTriangleBarycentrics(), true) > 0.25f)
                        continue;
                }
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
        if (unshadowedArchOnly)
            return false;
        float hitT = lq.CommittedRayT();
        uint hContrib = lq.CommittedInstanceContributionToHitGroupIndex();
        uint hGeom = lq.CommittedGeometryIndex();
        uint hRoute = RageRouteIndex(hContrib, hGeom);
        bool skipHit = (clipIdx != 0u && RageIsLightOwnerFixtureHit(clipIdx, lq.CommittedInstanceID(), hContrib))
            || (!lq.CommittedTriangleFrontFace() && (dist - hitT) < backLim)
            || (RageGlassShadowTransmittance(hRoute, lq.CommittedPrimitiveIndex(), lq.CommittedTriangleBarycentrics(), true) > 0.25f);
        if (!skipHit)
            return false;
        lray.TMin = hitT + 0.002f;
        if (lray.TMin >= lray.TMax)
            return true;
    }
    return true;
}

// Unified GTA VI sun shadow visibility ray (`0xF5` = `0xE5 | 0x10` outdoors; `0xFF` + verified
// `RagePortalExitsExterior` for `isIndoorHit` sealed MLO reflections; fast hardware `FORCE_OPAQUE`
// `RageFarTlasOccludesRay` `0xFAu` on `FarSceneBVH` continuation >= 120 m).
inline bool RageReflTraceSunVisibility(float3 origin, float3 sunDir, bool hasFarTlas, float nearTMin = 0.02f, bool isIndoorHit = false)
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
    float lastPortalT = -1.0f;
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
                    lastPortalT = max(lastPortalT, sq.CandidateTriangleRayT());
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
    if (isIndoorHit && !RageReflPortalExitsExterior(origin, sunDir, lastPortalT))
        return false;
    if (hasFarTlas && RageFarTlasOccludesRay(origin, sunDir, 120.0f, 4096.0f, 0xFAu))
        return false;
    return true;
}

// Decode far-world TLAS (`FarSceneBVH` / `scene0`) hit using ONLY shared `t_RageRouting[routeIdx]`,
// hardware-baked `instId`, and unified global `t_RageAttributes`/`t_EntityEmissive` (NEVER indexing
// Near-TLAS `t_RageInstances` or `t_RtInstanceOffsets`!).
inline void RageReflShadeFarTlasHit(
    uint instIdx,
    uint instId,
    uint instContrib,
    uint geomIdx,
    uint primIdx,
    float2 bary,
    float3x4 objToW,
    bool isBackFace,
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
    uint routeFlags = t_RageRouting.Load(routeBase + 4u);
    uint heapLim = RageViewHeapLimit();
    float3 albedo = float3(0.08f, 0.09f, 0.06f);
    float3 emissive = float3(0.0f, 0.0f, 0.0f);
    float3 shadeN = normalize(float3(-R.xy, 0.35f));
    float impTrans = 0.0f;
    bool isFarImpostor = false;
    float mip = clamp(log2(max(hitT * 0.12f, 1.0f)), 0.5f, 6.0f);

    if ((routeFlags & 0x130u) != 0u)
    {
        float3 treeAlb, treeNormalW;
        bool hasTreeN = false;
        float treeRough, treeTrans, treeAo;
        if (RageSampleTreeImpostorSurface(
            instIdx, geomIdx, primIdx, bary, objToW, R, isBackFace,
            routeBase, min(mip, 3.0f), false,
            treeAlb, treeNormalW, hasTreeN, treeRough, treeTrans, treeAo,
            instId))
        {
            albedo = treeAlb * lerp(0.35f, 1.0f, saturate(treeAo));
            impTrans = treeTrans;
            if (hasTreeN)
                shadeN = treeNormalW;
            isFarImpostor = true;
        }
    }

    uint vbSlot = 0u, vbShift = 0u, v0 = 0u, v1 = 0u, v2 = 0u;
    if (!isFarImpostor && RageDecodeTriIndices(routeBase, primIdx, vbSlot, vbShift, v0, v1, v2))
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
        float glassPreExp = max(g_Const.envMapSceneParams.ColorMultiplier.x * 0.125f, 1e-4f);
        // Decode emissives on distant FarSceneBVH meshes (skyline windows, harbor beacons, lit signs).
        // BUG-61: Require `(r40 & 0x10000u) != 0u` before treating `R[+0x40]` lo16 as self-emissive,
        // and convert from SI to pre-exposed HDR via `glassPreExp`!
        if ((word0 & 0x4000u) != 0u)
        {
            uint r40 = t_RageRouting.Load(routeBase + 64u);
            if ((r40 & 0x10000u) != 0u)
            {
                uint rgWord = t_RageRouting.Load(routeBase + 92u);
                uint baWord = t_RageRouting.Load(routeBase + 96u);
                float3 gTint = float3(f16tof32(rgWord & 0xFFFFu), f16tof32(rgWord >> 16u), f16tof32(baWord & 0xFFFFu));
                float gInt = f16tof32(r40 & 0xFFFFu);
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
                    emissive = min(max(emTex * max(gTint, 0.0f.xxx) * min(gInt, 16.0f) * glassPreExp, 0.0f.xxx), 65000.0f.xxx);
                }
            }
        }
        else if (hasUv && diffSlot < heapLim)
        {
            RageMaterialSidecar sc;
            if (RageLookupMaterialSidecar(routeIdx, diffSlot, sc)
                && ((sc.shaderTypeFlags >> 16u) & 3u) == 0u
                && sc.emissiveSrv >= 16u && sc.emissiveSrv < heapLim)
            {
                uint emWord = g_MiniConst.params.w & 0xFFFFu;
                uint emStride = emWord & 0x3FFFu;
                uint emShift = ((emWord >> 14u) & 3u) * 4u;
                if (emStride >= 24u)
                {
                    uint attrBytes = 0u, entTintBytes = 0u, emBytes = 0u;
                    t_RageAttributes.GetDimensions(attrBytes);
                    t_EntityTintTable.GetDimensions(entTintBytes);
                    t_EntityEmissive.GetDimensions(emBytes);
                    uint attrBase = ((instId >> 10u) & 0x1FFFu) * 68u;
                    if (attrBase + 24u <= attrBytes)
                    {
                        uint entOff = t_RageAttributes.Load(attrBase + 20u) * 48u;
                        if (entOff + 20u <= entTintBytes)
                        {
                            uint emSlot = t_EntityTintTable.Load(entOff + 16u) >> 16u;
                            uint emOff = emShift + emSlot * emStride;
                            if (emSlot > 0u && emOff + 24u <= emBytes)
                            {
                                float instMult = asfloat(t_EntityEmissive.Load(emOff + 0u));
                                if (isfinite(instMult) && instMult > 1e-3f && instMult < 1e5f)
                                {
                                    uint cWord = t_EntityEmissive.Load(emOff + 4u);
                                    float3 emTintSi = float3(
                                        (float)(cWord & 255u),
                                        (float)((cWord >> 8u) & 255u),
                                        (float)((cWord >> 16u) & 255u)) * (instMult * (1.0f / 255.0f));
                                    Texture2D<float4> eTex = ResourceDescriptorHeap[NonUniformResourceIndex(sc.emissiveSrv)];
                                    float3 es = eTex.SampleLevel(s_MaterialSampler, uv, mip).rgb;
                                    if (all(isfinite(es)) && any(es > 1e-4f))
                                        emissive = min(max(es, 0.0f.xxx) * emTintSi * glassPreExp, 65000.0f.xxx);
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    float3 lit = emissive;
    float3 horizonSky = float3(0.0f, 0.0f, 0.0f);
    if (Bridge::HasEnvMap())
    {
        float3 zenSky = env.Eval(float3(0.0f, 0.0f, 1.0f), 2.0f);
        float3 hemiDir = normalize(shadeN + float3(0.0f, 0.0f, 0.75f));
        float3 dirSky = RageSanitizeSkyRadiance(env.Eval(hemiDir, 2.0f), hemiDir, zenSky);
        float zenL = max(dot(zenSky, float3(0.2126f, 0.7152f, 0.0722f)), 0.01f);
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
        float backNoL = isFarImpostor ? (saturate(dot(-shadeN, sunDir)) * impTrans * 0.5f) : 0.0f;
        if (sunNoL > 0.0f || backNoL > 0.0f)
        {
            float cloudTrans = RageEvalCloudShadow(hitPos);
            float lowSun = smoothstep(0.35f, 0.05f, sunDir.z);
            float backlit = saturate(dot(R, sunDir));
            float backlitOcc = lerp(1.0f, 0.08f, backlit * lowSun);
            float rtSunBounce = g_Const.ptConsts.camera._padding1;
            float sunBounceMult = (rtSunBounce > 0.01f && rtSunBounce <= 4.0f) ? (rtSunBounce * (0.45f / 0.81f)) : 0.45f;
            if (cloudTrans > 0.001f && RageReflTraceSunVisibility(hitPos + shadeN * 0.15f, sunDir, hasFarTlas, isFarImpostor ? 2.0f : 0.02f))
            {
                lit += (albedo * 0.318309886f) * ((sunNoL + backNoL) * cloudTrans * backlitOcc * sunBounceMult) * sunIrradPreExp;
            }
        }
    }
    float airTrans = exp(-max(hitT - 200.0f, 0.0f) * 0.00022f);
    outRad = lerp(horizonSky, lit, airTrans);
}

#endif // __RAGE_REFL_COMMON_HLSLI__

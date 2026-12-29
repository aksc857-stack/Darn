// Shared single-source-of-truth reflection raytracer for `V2WaterRefl.hlsl` (`#define REFL_MODE_WATER 1`)
// and `V2GlassRefl.hlsl` (`#define REFL_MODE_GLASS 1`).
// Compile-time specialization eliminates dead glass-only paths (analytic ocean, 2nd-bounce window,
// SHaRC/Bounce-2 indoor GI, tabletop SSR, MLO canopy probes) from `V2WaterRefl.hlsl`, and eliminates
// dead water-only paths (Far-SSR raymarch, grazing horizon clamp) from `V2GlassRefl.hlsl` — while
// keeping register-aliased SRVs (`t20/t22/t23/t28/t31/t32/t41/t42/t57`) strictly isolated!

#ifndef __RAGE_REFL_TRACE_HLSLI__
#define __RAGE_REFL_TRACE_HLSLI__

#ifdef REFL_MODE_GLASS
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
#endif // REFL_MODE_GLASS

inline void TraceReflRadianceSample(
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
    float glassIntW,
    bool glassInMlo,
    bool isRefMode,
    out float3 outRadiance,
    out float outHitT,
    out uint outHitInst)
{
    outHitInst = 0xFFFFu;
    float alpha = max(rough * rough, 0.001f);
#ifdef REFL_MODE_WATER
    // Keep moderate grazing tightening on ocean water (`0.45..1.0` with a `0.022` floor when
    // `alpha >= 0.022`): preserves tight vertical harbor/blimp reflection columns without crushing
    // near-horizon rays flat into the dark 2.5 km shoreline in `FarSceneBVH`!
    float grazing = saturate(dot(waveN, V) * 4.0f);
    float effAlpha = max(alpha * lerp(0.45f, 1.0f, grazing), min(alpha, 0.022f));
#else
    float effAlpha = alpha;
#endif

    float3 upRef = (abs(waveN.z) < 0.99f) ? float3(0.0f, 0.0f, 1.0f) : float3(1.0f, 0.0f, 0.0f);
    float3 T = normalize(cross(upRef, waveN));
    float3 B = cross(waveN, T);

    // Match `CS_RayPrePass_Water` (`049459e0c78e0d50:673-750`): up to 4 retries if reflected ray dips
    // below the macroscopic surface (`dot(R, waveN) <= 0`), falling back to mirror reflection.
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

#ifdef REFL_MODE_WATER
    // Clamp grazing reflected rays to stay just above the horizon (`R.z >= 0.005`) ONLY on ocean water.
    if (R.z < 0.005f)
        R = normalize(float3(R.xy, 0.005f));
#endif

    RayDesc ray;
#ifdef REFL_MODE_WATER
    ray.Origin = waterPosW + float3(0.0f, 0.0f, 0.03f) + waveN * 0.02f;
    ray.TMin = 0.05f;
#else
    // Flat glass panes use a tight 3.5 mm total clearance (1.5 mm + 2 mm TMin) so tabletop props
    // (cups, bottles, lamp bases sitting directly on glass tabletops) reflect cleanly to their base!
    ray.Origin = waterPosW + waveN * 0.0015f;
    ray.TMin = 0.002f;
#endif
    ray.Direction = R;
    ray.TMax = 1000.0f;

#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> rq;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> rq;
#endif

#ifdef REFL_MODE_GLASS
    float bvhWaterT = 65504.0f;
    bool reflCrossedPortal = false;
    // BUG-47 (retail `08e50a38`/`6d7fe774`): sideband-track the nearest non-emissive `0x4000`
    // architectural/vehicle glass pane crossed by a glass reflection ray without committing it.
    float bestGlassT = 65504.0f;
    uint bestGlassInstIdx = 0u;
    uint bestGlassInstContrib = 0u;
    uint bestGlassGeomIdx = 0u;
    uint bestGlassPrimIdx = 0u;
    float2 bestGlassBary = float2(0.0f, 0.0f);
    float3x4 bestGlassObjToW = (float3x4)0;
    uint bestGlassRoute = 0u;
#endif

    // Both water and glass use `RageAlphaTestGlass(..., candT)` on Near `SceneBVH`:
    // keeps `0x110` 3D tree/shrub impostor crowns & far cards while rejecting `< 40 m` invisible
    // `0x20` shadow-only cards cleanly on BOTH water AND glass!
    rq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xFFu, ray);
    while (rq.Proceed())
    {
        if (rq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
        {
            float candT = rq.CandidateTriangleRayT();
            float3 cHitPos = ray.Origin + R * candT;
#ifdef REFL_MODE_GLASS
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
                    bestGlassRoute = cRoute;
                }
                continue;
            }
#endif
            [branch] if (RageAlphaTestGlass(
                rq.CandidateInstanceID(),
                rq.CandidateInstanceContributionToHitGroupIndex(),
                rq.CandidateGeometryIndex(),
                rq.CandidatePrimitiveIndex(),
                rq.CandidateTriangleBarycentrics(),
                0.25f,
                cHitPos,
                candT))
            {
                rq.CommitNonOpaqueTriangleHit();
            }
        }
    }

    EnvMap env = Bridge::CreateEnvMap();
    float3 reflRad = float3(0.0f, 0.0f, 0.0f);

#ifdef REFL_MODE_GLASS
    // Prefer GTA VI's live BVH water-surface hit (`word0 & 0x0200`) and fall back to the analytic
    // open-ocean plane (`waterZRel = -eye_world.z`) beyond the Near-TLAS water mesh (never inside MLO).
    const bool hasAnalyticOcean = !glassInMlo && ((g_MiniConst.params2.z & 1024u) != 0u);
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
        float oRough = lerp(0.14f, 0.28f, saturate(tOcean * 0.002f));
        float fWater = WaterEnvBRDFApprox2(0.02f, oRough * oRough, oNoV);
        float3 oReflDir = reflect(R, oWaveN);
        if (oReflDir.z < 0.005f)
            oReflDir = normalize(float3(oReflDir.xy, 0.005f));

        // 1. Snell-refracted underwater seabed / sunlit sand / submerged coastal rocks.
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
                RageDecodeFastDiffuseSurface(
                    sbInst, sbGeom, sbPrim, sbBary, sbObjToW, sbRayDir,
                    sbFaceN, sbRoute, sbMip, false, 0u, sbMat);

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
                        if (sbCloud > 0.001f && RageReflTraceSunVisibility(sbPos + sbFaceN * 0.04f, sunDir, hasFarTlas))
                            seabedLit += (sbMat.diffuse * 0.318309886f) * (sbNoL * sbCloud) * sunIrradPreExp;
                    }
                }
            }
        }

        // 2. Exact retail `5dc3b25986622949` Beer-Lambert transmittance + single-scatter integral.
        float3 waterTransCol = float3(0.0f, 0.0f, 0.0f);
        if (hasWaterOptics)
        {
            uint optLightStride = ((g_MiniConst.params2.z & 4194304u) != 0u) ? 4u : 3u;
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

        // 3. True 2nd-bounce reflection IN the reflected ocean (`glass -> water -> world`).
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
                float wCandT = rq.CandidateTriangleRayT();
                float3 wCandPos = wr.Origin + oReflDir * wCandT;
                [branch] if (RageAlphaTestGlass(
                    rq.CandidateInstanceID(),
                    rq.CandidateInstanceContributionToHitGroupIndex(),
                    rq.CandidateGeometryIndex(),
                    rq.CandidatePrimitiveIndex(),
                    rq.CandidateTriangleBarycentrics(),
                    0.25f,
                    wCandPos,
                    tOcean + wCandT))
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
            RageDecodeFastDiffuseSurface(
                wInstIdx, wGeomIdx, wPrimIdx, wBary, wObjToW, oReflDir,
                wFaceN, wRouteIdx, wMip, wIsBackFace, rq.CommittedInstanceID(), wMat);

            float3 wLit = wMat.emissive;
            if (Bridge::HasEnvMap())
            {
                float3 wHemiDir = normalize(wMat.normalW + float3(0.0f, 0.0f, 0.75f));
                float3 wZen = env.Eval(float3(0.0f, 0.0f, 1.0f), 2.0f);
                float3 wDir = RageSanitizeSkyRadiance(env.Eval(wHemiDir, 2.0f), wHemiDir, wZen);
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
                    if (wCloud > 0.001f && RageReflTraceSunVisibility(wHitPos + wFaceN * 0.04f, sunDir, hasFarTlas, wIsImpostor ? 2.0f : 0.02f))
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
                RageReflShadeFarTlasHit(
                    rq.CommittedInstanceIndex(),
                    rq.CommittedInstanceID(),
                    rq.CommittedInstanceContributionToHitGroupIndex(),
                    rq.CommittedGeometryIndex(),
                    rq.CommittedPrimitiveIndex(),
                    rq.CommittedTriangleBarycentrics(),
                    rq.CommittedObjectToWorld3x4(),
                    !rq.CommittedTriangleFrontFace(),
                    oReflDir,
                    tOcean + wfHitT,
                    wfHitPos,
                    env,
                    sunDir,
                    sunIrradPreExp,
                    sunValid,
                    hasFarTlas,
                    farHitRad);
                float wfAir = exp(-max(tOcean + wfHitT - 300.0f, 0.0f) * 0.00055f);
                waterReflCol = lerp(waterReflCol, farHitRad, wfAir);
            }
        }

        // 4. Shadowed Beckmann direct sun specular glint on reflected ocean ripples.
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
                    if (wCloud > 0.001f && RageReflTraceSunVisibility(oceanPos + float3(0.0f, 0.0f, 0.05f), sunDir, hasFarTlas))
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
    else
#endif // REFL_MODE_GLASS
    if (rq.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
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
        if (hasTriVerts && dot(faceN, -R) < 0.0f)
            faceN = -faceN;

        uint routeIdx = RageRouteIndex(instContrib, geomIdx);
        bool isBackFace = !rq.CommittedTriangleFrontFace();
        bool isImpostorHit = (t_RageRouting.Load(routeIdx * 116u + 4u) & 0x110u) != 0u;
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

#ifdef REFL_MODE_GLASS
        float sharcBlend = (((g_MiniConst.params2.z & 524288u) != 0u) && g_Const.ptConsts.sharc.EntriesNum > 0)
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
#endif
        {
            reflRad += secMat.emissive;

#ifdef REFL_MODE_GLASS
            uint hitInstId = rq.CommittedInstanceID();
            uint hitRoomId = RageReadSecondaryRoomIdFromInstId(hitInstId);
            bool isIndoorHit = (hitRoomId != 0u) || (glassInMlo && !reflCrossedPortal);
            if (!isIndoorHit && glassInMlo && reflCrossedPortal)
            {
                bool hitCeil = false;
                float3 hitProbeP = hitPos - R * min(outHitT * 0.5f, 0.05f);
                isIndoorHit = CamProbePointInSealedMloCanopy(hitProbeP, hitCeil);
            }
            float hitIntW = max(RageReadSecondaryInteriorWeightFromInstId(hitInstId), isIndoorHit ? max(glassIntW, 1.0f) : 0.0f);
#else
            const bool isIndoorHit = false;
            const float hitIntW = 0.0f;
#endif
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
                float skyVis = isImpostorHit ? 1.0f : RageReflTraceSkyOcclusion(hitPos + faceN * 0.03f, hemiDir, isIndoorHit);
#ifdef REFL_MODE_GLASS
                if (!isImpostorHit && isIndoorHit && skyVis > 0.5f)
                    skyVis = min(skyVis, RageReflTraceSkyOcclusion(hitPos + faceN * 0.03f, float3(0.0f, 0.0f, 1.0f), true));
#endif
                bool indoorOccluded = (isIndoorHit && skyVis < 0.5f);
                if (!indoorOccluded)
                {
                    float3 zenSky = env.Eval(float3(0.0f, 0.0f, 1.0f), 0.0f);
                    float3 dirSky = RageSanitizeSkyRadiance(env.Eval(hemiDir, 0.0f), hemiDir, zenSky);
                    float hemiVis = saturate(0.5f + 0.5f * shadeN.z);
                    float canopyAo = isImpostorHit
                        ? lerp(0.35f, 1.0f, saturate(secMat.darnerAux))
                        : ((secMat.translucency > 0.05f) ? 0.42f : 0.70f);
                    float3 intTint = float3(1.0f, 1.0f, 1.0f);
#ifdef REFL_MODE_GLASS
                    if (hitIntW > 0.01f)
                    {
                        float3 gt = t_CloudShadowParams[6].yzw;
                        if (any(gt > 1e-4f))
                            intTint = lerp(float3(1.0f, 1.0f, 1.0f), gt, hitIntW);
                    }
#endif
                    float3 envCol = lerp(zenSky, dirSky, 0.25f) * intTint * (hemiVis * canopyAo * skyVis);
                    reflRad += hitDiffAlb * envCol;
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
                    if (cloudTrans > 0.001f && RageReflTraceSunVisibility(hitPos + faceN * 0.02f, sunDir, hasFarTlas, isImpostorHit ? 2.0f : 0.02f, isIndoorHit))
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
            // Active local (512B, GPU-built Frame-N in `t_LiveReflLights` at `t66`) + distant LOD (92B) lights.
#ifdef REFL_MODE_GLASS
            bool hasGlassClips = (g_MiniConst.params2.z & 4194304u) != 0u;
            uint lightStride = hasGlassClips ? 4u : 3u;
            uint paramLightCount = min(asuint(t_CloudShadowParams[6].x), 128u);
            uint gpuLocalCount = min(asuint(t_LiveReflLights[0].x), 128u);
            bool useGpuGlass = (paramLightCount == 0u) && (gpuLocalCount > 0u);
            uint waterLightCount = useGpuGlass ? gpuLocalCount : paramLightCount;
#else
            const bool hasGlassClips = false;
            const uint lightStride = 3u;
            uint paramLightCount = min(asuint(t_CloudShadowParams[6].x), 128u);
            uint gpuLocalCount = min(asuint(t_LiveReflLights[0].y), 128u);
            uint waterLightCount = gpuLocalCount + paramLightCount;
#endif
            g_DarnerPathInteriorWeight = hitIntW;
            [loop]
            for (uint li = 0u; li < waterLightCount; ++li)
            {
                float4 lw0, lw1, lw2;
                uint clipIdx = 0u;
#ifdef REFL_MODE_GLASS
                if (useGpuGlass)
                {
                    uint base = 513u + li * 4u;
                    lw0 = t_LiveReflLights[base + 0u];
                    lw1 = t_LiveReflLights[base + 1u];
                    lw2 = t_LiveReflLights[base + 2u];
                    clipIdx = hasGlassClips ? asuint(t_LiveReflLights[base + 3u].x) : 0u;
                }
                else
                {
                    uint base = 7u + li * lightStride;
                    lw0 = t_CloudShadowParams[base + 0u];
                    lw1 = t_CloudShadowParams[base + 1u];
                    lw2 = t_CloudShadowParams[base + 2u];
                    clipIdx = hasGlassClips ? asuint(t_CloudShadowParams[base + 3u].x) : 0u;
                }
#else
                if (li < gpuLocalCount)
                {
                    uint base = 1025u + li * 3u;
                    lw0 = t_LiveReflLights[base + 0u];
                    lw1 = t_LiveReflLights[base + 1u];
                    lw2 = t_LiveReflLights[base + 2u];
                }
                else
                {
                    uint pIdx = li - gpuLocalCount;
                    uint base = 7u + pIdx * lightStride;
                    lw0 = t_CloudShadowParams[base + 0u];
                    lw1 = t_CloudShadowParams[base + 1u];
                    lw2 = t_CloudShadowParams[base + 2u];
                }
#endif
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
#ifdef REFL_MODE_GLASS
                if (r18Gate != 0u)
                {
                    if ((r18Gate & 1u) != 0u) intGate *= hitIntW;
                    if ((r18Gate & 2u) != 0u) intGate *= (1.0f - hitIntW);
                    if (intGate <= 0.0f)
                        continue;
                }
#endif
                float3 clipAtten = float3(1.0f, 1.0f, 1.0f);
#ifdef REFL_MODE_GLASS
                if (clipIdx != 0u)
                {
                    clipAtten = RageEvalLightClipAtten(clipIdx, hitPos, 0u, float3(0.0f, 0.0f, 0.0f), false, true);
                    if (!any(clipAtten > 1e-5f))
                        continue;
                }
#endif
                float coneAtten = 1.0f;
                if (!isCapsule && any(lw2.xyz != 0.0f))
                {
                    float cosTheta = dot(-L, lw2.xyz);
                    float tCone = saturate((cosTheta - cosOuter) * lw2.w);
                    coneAtten = tCone * tCone * (3.0f - 2.0f * tCone);
                    if (coneAtten <= 0.0f)
                        continue;
                }
#ifdef REFL_MODE_GLASS
                if (!skipShadow && !RageReflTraceLocalLightVisibility(hitPos + faceN * 0.02f, L, dist2 * invDist, false, clipIdx))
                    continue;
#endif
                float atten;
                float specAtten;
                if (clipIdx != 0u)
                {
                    atten = coneAtten / max(dist2, 1e-4f);
                    specAtten = coneAtten / max(dist2, 0.01f);
                }
                else
                {
                    float w = 1.0f - x * x;
                    atten = (w * w * coneAtten * intGate) / max(dist2, 0.04f);
                    specAtten = atten;
                }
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
#ifdef REFL_MODE_GLASS
                if (!isRefMode)
                {
                    float lCap = max(g_Const.ptConsts.preExposedGrayLuminance * 8.0f, 4.0f);
                    float lLum = dot(lContrib, float3(0.2126f, 0.7152f, 0.0722f));
                    if (lLum > lCap)
                        lContrib *= lCap / lLum;
                }
#endif
                reflRad += lContrib;
            }

#ifdef REFL_MODE_GLASS
            // Smooth indoor mirror glass 2nd-bounce diffuse indirect GI (SHaRC in realtime, direct in Reference).
            bool hasSharcActive = ((g_MiniConst.params2.z & 524288u) != 0u) && (g_Const.ptConsts.sharc.EntriesNum > 0);
            bool doSmoothGlassGi = isIndoorHit && (sharcBlend < 0.5f)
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
                float giLastPortalT = -1.0f;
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
                            giLastPortalT = max(giLastPortalT, gct);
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
                    RageDecodeFastDiffuseSurface(
                        b2Inst, b2Geom, b2Prim, b2Bary, b2O2W, giDir,
                        b2FaceN, b2Route, 3.0f, !rq.CommittedTriangleFrontFace(), rq.CommittedInstanceID(), b2Mat);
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
                            else
                            {
                                uint base2 = 7u + li2 * lightStride;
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
                            if (!skipS2 && !RageReflTraceLocalLightVisibility(b2Pos + b2FaceN * 0.02f, L2, d2 * invD2, false, cIdx2, 1u))
                                continue;
                            float att2 = (cIdx2 != 0u) ? (cone2 / max(d2, 0.04f)) : (((1.0f - x2 * x2) * (1.0f - x2 * x2) * cone2) / max(d2, 0.04f));
                            giRad += b2Diff * (NoL2 * att2) * lw1.rgb * cAtt2;
                        }
                    }
                }
                else if (RageReflPortalExitsExterior(giRay.Origin, giDir, giLastPortalT) && Bridge::HasEnvMap())
                {
                    float3 gt = t_CloudShadowParams[6].yzw;
                    giRad = env.Eval(giDir, 3.0f) * (any(gt > 1e-4f) ? gt : float3(1.0f, 1.0f, 1.0f));
                }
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
#endif // REFL_MODE_GLASS
        }
    }
    else
    {
        // Retail `6d7fe7745ab9c6d8` Stage-2 Far-TLAS (`FarSceneBVH` / `scene0`, up to 10 km) continuation.
        bool hitFarTlas = false;
#ifdef REFL_MODE_GLASS
        bool allowFar = hasFarTlas && (!glassInMlo || reflCrossedPortal);
#else
        bool allowFar = hasFarTlas;
#endif
        if (allowFar)
        {
            RayDesc fray = ray;
#ifdef REFL_MODE_WATER
            fray.TMin = 0.05f;
#else
            // Near `SceneBVH` already covers 0..150 m in full HD; start glass `FarSceneBVH` at 100 m
            // so a pane's own coarse SLOD box never self-hits at 11 cm!
            fray.TMin = 100.0f;
#endif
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
                RageReflShadeFarTlasHit(
                    rq.CommittedInstanceIndex(),
                    rq.CommittedInstanceID(),
                    rq.CommittedInstanceContributionToHitGroupIndex(),
                    rq.CommittedGeometryIndex(),
                    rq.CommittedPrimitiveIndex(),
                    rq.CommittedTriangleBarycentrics(),
                    rq.CommittedObjectToWorld3x4(),
                    !rq.CommittedTriangleFrontFace(),
                    R,
                    outHitT,
                    farHitPos,
                    env,
                    sunDir,
                    sunIrradPreExp,
                    sunValid,
                    hasFarTlas,
                    reflRad);
#ifdef REFL_MODE_WATER
                // Night harbor beacons, lit blimp halos, and skyline coronas on distant FarSceneBVH islands.
                bool hasFarSsrOverlay = (t_CloudShadowParams[6].y > 0.5f) && (t_CloudShadowParams[6].z > 0.5f);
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
#endif // REFL_MODE_WATER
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
#ifdef REFL_MODE_GLASS
                if (glassInMlo)
                {
                    float skyVisUp = RageReflTraceSkyOcclusion(waterPosW + float3(0.0f, 0.0f, 0.05f), R, true);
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
#endif
            }
            reflRad = skyRad;

#ifdef REFL_MODE_WATER
            // Clean far-world miss fallback (> 256 m Near TLAS): catches distant landmarks beyond
            // SceneBVH (e.g. 3.2 km illuminated blimp + volumetric cloud halo, distant skyline/clouds).
            bool hasFarSsr = (t_CloudShadowParams[6].y > 0.5f) && (t_CloudShadowParams[6].z > 0.5f);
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
                const float maxAllowedSceneD = waterDepth * 1.10f;
                const float4 clipOrigin = mul(float4(ray.Origin, 1.0f), g_Const.view.matWorldToClip);
                const float4 clipDir = mul(float4(R, 0.0f), g_Const.view.matWorldToClip);
                if (R.z <= 0.45f)
                {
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
                            float distRatio = rayD / sceneD;
                            if (distRatio >= 0.55f && sceneD <= maxAllowedSceneD)
                            {
                                float wd = t_RageWaterDepth.Load(int3(suv, 0));
                                bool isWaterPx = (wd > 0.0f && wd >= sceneD * 0.999f);
                                bool allowFarCorona = isWaterPx && (wd < waterDepth * 0.92f) && (wd < 0.00025f);
                                if (!isWaterPx || allowFarCorona)
                                {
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
                const float kFarSkyDepthMax = 0.00025f;
                float2 farUv = float2(0.0f, 0.0f);
                float farUvYMax = 0.995f;
                float farFadeScale = 16.0f;
                bool hasFarHit = false;
                float farSampleDist = 8000.0f;
                if (foundFar)
                {
                    farUv = hitUv;
                    farUvYMax = 0.995f;
                    farFadeScale = 16.0f;
                    hasFarHit = true;
                    farSampleDist = hitT;
                    outHitT = hitT;
                }
                else if (R.z > 0.0f && R.z <= 0.45f)
                {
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
#endif // REFL_MODE_WATER
        }
    }

#ifdef REFL_MODE_GLASS
    // BUG-47 (retail `08e50a38` / `6d7fe774`): Composite physical 2nd-bounce Fresnel reflection &
    // glass tint/emissive for the nearest sideband-tracked `0x4000` car/building glass pane crossed
    // BEFORE `outHitT`.
    if (bestGlassT < outHitT && bestGlassT < 250.0f)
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
        {
            float gPreExp = max(g_Const.envMapSceneParams.ColorMultiplier.x * 0.125f, 1e-4f);
            gEmissive = min(max(gTint, 0.0f.xxx) * min(gInt, 8.0f) * gPreExp, 65000.0f.xxx);
        }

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
                    if (g2Cloud > 0.001f && RageReflTraceSunVisibility(g2HitPos + g2ShadeN * 0.03f, sunDir, hasFarTlas, 0.02f))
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
                if (gCloud > 0.001f && RageReflTraceSunVisibility(gHitPos + gN * 0.03f, sunDir, hasFarTlas, 0.02f))
                    gRefl += min(sunIrradPreExp * (gCloud * pow(gSunAlign, 512.0f) * 2.0f), 40.0f.xxx);
            }
        }

        reflRad = reflRad * ((1.0f - gFresnel) * tintTrans) + gRefl * gFresnel + gEmissive;
    }

    // Retail `4be59685cba35bdf` short-range tabletop contact SSR strictly on upward flat tabletops.
    if (rough < 0.25f && waveN.z > 0.85f && R.z > 0.02f && ((g_MiniConst.params2.z & 8388608u) != 0u))
    {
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
#endif // REFL_MODE_GLASS

    outRadiance = max(reflRad, 0.0f.xxx);
}

#endif // __RAGE_REFL_TRACE_HLSLI__

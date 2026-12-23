// RTXPT v2 Post-PrepareDLSSRRGuides Sky / Distant Horizon / Ocean Water Handoff.
// Runs right after unmodified `RTXPT-v2/Rtxpt/ProcessingPasses/DenoisingGuidesBaker.hlsl`
// (`PrepareDLSSRRGuides`) so `RTXPT-v2/` stays 100% untouched.
//
// Handles the three pixel classes that GTA VI's ~180 m Near TLAS (`SceneBVH`) does not rasterize:
//   1. GTA VI Ocean / Water Surface (`t_RageWater` + `t_RageWaterDepth` in front of seabed/opaque depth):
//      - `V2WaterRefl.hlsl` already traced DXR 1.2 Hardware OMM path-traced GGX reflections directly
//        into GTA VI's native water reflection buffer (`441c0b3940ddfa2d`) and recorded `t_WaterHitT`,
//        so `t_RageStockColor` carries GTA VI's exact native water composite (Fresnel, grazing
//        attenuation, foam masking, aerial perspective, refraction, caustics, and transparent boats/glass)
//        powered by our path-traced reflections.
//      - Exports exact wave normals, roughness, water `EnvBRDFApprox2` (`F0 = 0.02`), `u_SpecularHitT`,
//        and virtual reflection `u_RRSpecMotionVectors` to DLSS-RR.
//   2. Primary sky (`hwDepth == 0`): 4K volumetric clouds + atmospheric Rayleigh/Mie dome.
//   3. Distant geometry beyond Near TLAS (`hwDepth > 0 && u_Depth == 0`): distant islands, skyline, bridges.

#define NON_PATH_TRACING_PASS 1
#include "Bindings/ShaderResourceBindings.hlsli"
#include "PathTracerBridgeDonut.hlsli"
#include "RageMaterial.hlsli"

// Exact NVIDIA/GTA VI `EnvBRDFApprox2` from `dlss/rr/water.rs` (F0 = 0.02 dielectric ocean water).
inline float3 RageWaterEnvBRDF(float3 specColor, float alpha, float nDotV)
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
    bias *= saturate(specColor.g * 50.0f);
    return mad(specColor, max(0.0f, scale), max(0.0f, bias));
}

inline float3 RageStableAlbedoGuide(float3 hdrRgb)
{
    float m = max(hdrRgb.r, max(hdrRgb.g, hdrRgb.b));
    float3 reinhard = hdrRgb / (1.0f + max(m, 0.0f));
    float3 s = sqrt(saturate(reinhard));
    return max(lerp(s, 0.5f.xxx, 0.2f), 0.0001f.xxx);
}

inline float3 SanitizeStockColor(float3 c)
{
    if (!all(isfinite(c)))
        return float3(0.0f, 0.0f, 0.0f);
    c = max(c, 0.0f.xxx);
    float maxC = max(c.r, max(c.g, c.b));
    float limit = g_Const.ptConsts.DLSSRRBrightnessClampK;
    if (maxC > limit)
        c *= limit / maxC;
    return c;
}

inline bool ReconstructDepthPosW(uint2 px, float depthVal, out float3 outPosW, out float outDist)
{
    outPosW = float3(0.0f, 0.0f, 0.0f);
    outDist = 0.0f;
    if (!(depthVal > 0.0f) || !isfinite(depthVal))
        return false;
    float2 jit = g_Const.ptConsts.camera.Jitter;
    float2 uv = (float2(px) + 0.5f.xx + float2(-jit.x, jit.y)) * g_Const.view.viewportSizeInv;
    float4 clip = float4(uv.x * 2.0f - 1.0f, 1.0f - uv.y * 2.0f, depthVal, 1.0f);
    float4 world = mul(clip, g_Const.view.matClipToWorldNoOffset);
    if (abs(world.w) < 1e-6f)
        return false;
    outPosW = world.xyz / world.w;
    outDist = length(outPosW - g_Const.ptConsts.camera.PosW);
    return all(isfinite(outPosW)) && isfinite(outDist) && outDist > 1e-3f;
}

inline bool ReconstructWaterDist(uint2 px, float waterDepth, out float outDist)
{
    float3 dummyPosW;
    return ReconstructDepthPosW(px, waterDepth, dummyPosW, outDist);
}

inline bool HandoffTraceSunVisibility(float3 origin, float3 sunDir)
{
    RayDesc sray;
    sray.Origin = origin;
    sray.Direction = sunDir;
    sray.TMin = 0.04f;
    sray.TMax = 5000.0f;
#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> sq;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH> sq;
#endif
    sq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xF5u, sray);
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
                0.25f,
                hitPos))
            {
                sq.CommitNonOpaqueTriangleHit();
            }
        }
    }
    return sq.CommittedStatus() != COMMITTED_TRIANGLE_HIT;
}

[numthreads(8, 8, 1)]
void V2SkyHandoffCS(uint3 dispatchThreadID : SV_DispatchThreadID)
{
    uint2 px = dispatchThreadID.xy;
    if (px.x == 0u && px.y == 0u)
    {
        // Reset per-frame SI average-luminance accumulators + 64-bin log2 tile histogram
        // (`u_ProbeBuffer` bytes 28672..28944) populated immediately afterward by `V2SyncNativeHdrCS`.
        [unroll]
        for (uint off = 28672u; off < 28944u; off += 16u)
            u_ProbeBuffer.Store4(off, uint4(0u, 0u, 0u, 0u));
    }
    if (px.x >= g_Const.ptConsts.imageWidth || px.y >= g_Const.ptConsts.imageHeight)
        return;

    float hwDepth = t_RageDepth[px];
    if (!isfinite(hwDepth) || hwDepth < 0.0f)
        hwDepth = 0.0f;
    float ptDepth = u_Depth[px];
    uint flags = g_MiniConst.params2.z;
    bool hasWater = (flags & 4u) != 0u;
    bool ptWaterRefl = (flags & 8u) != 0u;
    bool isReference = (flags & 16u) != 0u;
    bool matAuditHeatmap = (flags & 64u) != 0u;
    bool hasGlassLayer = (flags & 128u) != 0u;
    bool hasGlassSmudge = (flags & 512u) != 0u;
    bool skipRageRt = (flags & 1024u) != 0u;

    bool glassInFront = false;
    float glassDepth = 0.0f;
    uint2 glassWord = uint2(0u, 0u);
    if (hasGlassLayer)
    {
        glassWord = t_RageGlassLayer[px];
        glassDepth = asfloat(glassWord.y);
        glassInFront = (glassWord.x & 0xFFFFFFu) != 0u && glassDepth > 0.0f && isfinite(glassDepth)
            && (!(hwDepth > 0.0f) || glassDepth >= hwDepth * 0.995f);
    }

    // 1. GTA VI Ocean / Water Surface:
    //    `water.a` bits 6..7 (`0xC0`) mark water-surface presence (`128..191`), while bits 0..5 (`0..63`)
    //    encode quantized roughness (which reaches `0` on calm close-up wave troughs).
    if (hasWater)
    {
        float4 water = t_RageWater[px];
        float waterDepth = t_RageWaterDepth[px];
        uint waterAlpha = (uint)round(saturate(water.a) * 255.0f);
        uint waterMask = waterAlpha & 63u;
        bool waterBehindTracedGlass = glassInFront && ptDepth > 0.0f && glassDepth >= waterDepth * 0.999f;
        if (!waterBehindTracedGlass && any(water.rgb > 0.0f) && (waterAlpha & 0xC0u) != 0u
            && waterDepth > 0.0f && isfinite(waterDepth) && waterDepth >= hwDepth * 0.999f)
        {
            float3 stockCol = SanitizeStockColor(t_RageStockColor[px].rgb);
            // `PrimaryVBuffer` + `PathTracerFill` already path-traced the real underwater seabed
            // into `u_OutputColor[px]` (because GTA VI's G-buffer under water IS the seabed).
            // Read it BEFORE overwriting `u_OutputColor[px]`!
            float3 ptSeabed = (hwDepth > 0.0f && ptDepth > 0.0f)
                ? SanitizeStockColor(u_OutputColor[px].rgb)
                : float3(0.0f, 0.0f, 0.0f);
            float2 mvScale = asfloat(g_MiniConst.params1.xy);
            float2 mv = t_RageMotion[px] * mvScale;
            if (!all(isfinite(mv)))
                mv = float2(0.0f, 0.0f);

            float3 waveN = RageDecodeWaterOct24(water.rgb);
            float roughBias = asfloat(g_MiniConst.params2.w);
            if (!isfinite(roughBias))
                roughBias = 0.0f;
            float rough = clamp(float(waterMask) * (1.0f / 63.0f) + roughBias, 0.045f, 1.0f);

            Ray camRay = Bridge::computeCameraRay(px);
            float nDotV = saturate(dot(waveN, -camRay.dir));
            float3 specGuide = RageWaterEnvBRDF(0.02f.xxx, rough * rough, nDotV);

            float3 waterPosW = float3(0.0f, 0.0f, 0.0f);
            float waterDist = 0.0f;
            bool hasWaterPos = ReconstructDepthPosW(px, waterDepth, waterPosW, waterDist);

            // When RAGE's starved water transmission passes are retired (`skipRageRt`),
            // `t_RageStockColor` carries pure deterministic `V2WaterReflCS * F_water + sunGGX + foam`
            // with zero stale transmission bleed. Composite the real path-traced underwater seabed
            // + analytical Beer-Lambert coastal turquoise-teal volume scattering lit by live sky & sun!
            float3 waterCol = stockCol;
            if (skipRageRt && hasWaterPos)
            {
                float3 seabedPosW = float3(0.0f, 0.0f, 0.0f);
                float seabedDist = 0.0f;
                bool hasSeabedPos = (hwDepth > 0.0f) && ReconstructDepthPosW(px, hwDepth, seabedPosW, seabedDist);
                bool hasSeabed = hasSeabedPos && seabedDist > waterDist;
                float rayPath_m = hasSeabed ? min(seabedDist - waterDist, 40.0f) : 40.0f;
                float vertDepth_m = hasSeabed ? max(waterPosW.z - seabedPosW.z, 0.0f) : 25.0f;

                // Jerlov coastal ocean optical properties (Leonida Keys):
                // red absorbs within ~2 m, green moderately, blue penetrates deepest -> deep navy-teal.
                const float3 sigmaT = float3(0.46f, 0.19f, 0.12f);
                const float3 singleScatAlb = float3(0.016f, 0.062f, 0.098f);
                const float3 sigmaS = sigmaT * singleScatAlb;

                float3 upTrans = exp(-sigmaT * rayPath_m);
                float3 downTrans = exp(-sigmaT * min(vertDepth_m, 16.0f) * 0.45f);
                float3 seabedContrib = (hasSeabed && ptDepth > 0.0f) ? (ptSeabed * downTrans * upTrans) : float3(0.0f, 0.0f, 0.0f);

                // Direct sunlit volume scattering with live cloud shadow + Near-TLAS sun shadow ray
                // so docks, bridges, boats, and palm trees cast crisp real shadows into the water!
                float3 sunInscatter = float3(0.0f, 0.0f, 0.0f);
                float sunVisFactor = 0.5f;
                float4 sunDirParam = t_CloudShadowParams[4];
                float4 sunIrradParam = t_CloudShadowParams[5];
                float3 sunDir = sunDirParam.xyz;
                if (sunIrradParam.w > 0.5f && sunDir.z > 0.01f)
                {
                    float cloudTrans = RageEvalCloudShadow(waterPosW);
                    if (cloudTrans > 0.001f)
                    {
                        bool sunVis = (waterDist >= 140.0f)
                            ? true
                            : HandoffTraceSunVisibility(waterPosW + float3(0.0f, 0.0f, 0.06f), sunDir);
                        sunVisFactor = sunVis ? cloudTrans : 0.0f;
                        if (sunVis)
                        {
                            float dz = max(-camRay.dir.z, 0.08f);
                            float3 kSun = sigmaT * (1.0f + dz / max(sunDir.z, 0.22f));
                            float3 sunInt = (1.0f - exp(-kSun * rayPath_m)) / max(kSun, 1e-4f.xxx);
                            float cosTheta = dot(camRay.dir, sunDir);
                            float phase = 0.26f + 0.12f * saturate(0.5f + 0.5f * cosTheta);
                            sunInscatter = (sunIrradParam.rgb * (0.318309886f * cloudTrans * phase)) * (sigmaS * sunInt);
                        }
                    }
                    else
                    {
                        sunVisFactor = 0.0f;
                    }
                }

                // Sky hemisphere ambient in-scattering (replaces starved 3D alpha volume `s0:t135`),
                // gently attenuated under shaded docks/seawalls to preserve crisp piling reflections.
                float3 skyAmb = float3(0.0f, 0.0f, 0.0f);
                if (Bridge::HasEnvMap())
                {
                    EnvMap env = Bridge::CreateEnvMap();
                    float3 zenSky = env.Eval(float3(0.0f, 0.0f, 1.0f), 4.0f);
                    float3 horizSky = env.Eval(normalize(float3(camRay.dir.x, camRay.dir.y, 0.35f)), 4.0f);
                    skyAmb = lerp(zenSky, horizSky, 0.35f);
                }
                float dockShadeAo = lerp(0.55f, 1.0f, saturate(sunVisFactor));
                float3 ambInscatter = (skyAmb * (0.24f * dockShadeAo)) * singleScatAlb * (1.0f - upTrans);

                float3 refrTrans = saturate(1.0f - specGuide);
                float aerialAtten = exp(-waterDist * 0.0012f);
                waterCol = SanitizeStockColor(stockCol + (seabedContrib + ambInscatter + sunInscatter) * (refrTrans * aerialAtten));
            }

            float specHitT = 65504.0f;
            float2 specMv = mv;
            if (ptWaterRefl)
            {
                float h = t_WaterHitT[px];
                if (isfinite(h) && h > 0.0f)
                    specHitT = h;
                if (specHitT < 65000.0f && hasWaterPos)
                {
                    float3 virtualPos = camRay.origin + camRay.dir * (waterDist + specHitT);
                    specMv = Bridge::computeMotionVector(virtualPos, virtualPos).xy;
                }
                else
                {
                    specMv = Bridge::computeSkyMotionVector(px).xy;
                }
                if (!all(isfinite(specMv)))
                    specMv = mv;
            }

            u_OutputColor[px] = float4(waterCol, 1.0f);
            u_Depth[px] = waterDepth;
            u_MotionVectors[px] = float4(mv, 0.0f, 0.0f);
            u_RRDiffuseAlbedo[px] = float4(RageStableAlbedoGuide(waterCol) * 0.35f, 1.0f);
            u_RRSpecAlbedo[px] = float4(specGuide, 1.0f);
            u_RRNormalsAndRoughness[px] = float4(waveN, rough);
            u_RRSpecMotionVectors[px] = specMv;
            u_SpecularHitT[px] = specHitT;
            if (matAuditHeatmap)
                u_OutputColor[px] = float4(lerp(waterCol * 0.25f, float3(0.05f, 0.85f, 1.0f) * 2.0f, 0.70f), 1.0f);
            else if (isReference && hasGlassSmudge && glassInFront)
            {
                float4 sm = t_RageGlassSmudge[px];
                if (all(isfinite(sm)) && (sm.a > 0.0f || any(sm.rgb > 0.0f)))
                    u_OutputColor[px] = float4(waterCol * saturate(1.0f - sm.a) + max(sm.rgb, 0.0f.xxx), 1.0f);
            }
            return;
        }
    }

    // 2. Pure Sky Dome (`hwDepth == 0.0`): GTA VI's rasterizer saw zero opaque/alpha-tested geometry.
    if (hwDepth == 0.0f)
    {
        float3 stockCol = SanitizeStockColor(t_RageStockColor[px].rgb);
        float3 skyMv = Bridge::computeSkyMotionVector(px);
        if (isReference && hasGlassSmudge && glassInFront)
        {
            float4 sm = t_RageGlassSmudge[px];
            if (all(isfinite(sm)) && (sm.a > 0.0f || any(sm.rgb > 0.0f)))
                stockCol = stockCol * saturate(1.0f - sm.a) + max(sm.rgb, 0.0f.xxx);
        }
        float3 skyNorm = float3(0.0f, 0.0f, 1.0f);
        float skyRough = 0.0f;
        if (glassInFront)
        {
            uint gp = glassWord.x & 0xFFFFFFu;
            float2 ge = float2((float)(gp & 0xFFFu), (float)((gp >> 12u) & 0xFFFu)) * (1.0f / 2047.5f) - 1.0f;
            float3 gn = float3(ge, 1.0f - abs(ge.x) - abs(ge.y));
            float gt = saturate(-gn.z);
            gn.x -= gn.x >= 0.0f ? gt : -gt;
            gn.y -= gn.y >= 0.0f ? gt : -gt;
            float gl2 = dot(gn, gn);
            skyNorm = (gl2 > 1e-8f) ? (gn * rsqrt(gl2)) : float3(0.0f, 0.0f, 1.0f);
            skyRough = clamp(float((glassWord.x >> 24u) & 31u) * (1.0f / 31.0f), 0.0f, 1.0f);
        }
        u_OutputColor[px] = float4(matAuditHeatmap ? lerp(stockCol * 0.25f, float3(0.05f, 0.30f, 0.60f), 0.55f) : stockCol, 1.0f);
        u_Depth[px] = glassInFront ? glassDepth : 0.0f;
        u_MotionVectors[px] = float4(skyMv, 0.0f);
        u_RRDiffuseAlbedo[px] = float4(RageStableAlbedoGuide(stockCol), 1.0f);
        u_RRSpecAlbedo[px] = float4(glassInFront ? 0.04f.xxx : 0.0f.xxx, 1.0f);
        u_RRNormalsAndRoughness[px] = float4(skyNorm, skyRough);
        u_RRSpecMotionVectors[px] = skyMv.xy;
        u_SpecularHitT[px] = 65504.0f;
        return;
    }

    // 3. Distant Geometry beyond Near TLAS (`hwDepth > 0.0 && u_Depth == 0.0`, e.g. far islands/bridges).
    if (ptDepth > 0.0f)
    {
        if (isReference && hasGlassSmudge && glassInFront && !matAuditHeatmap)
        {
            float4 sm = t_RageGlassSmudge[px];
            if (all(isfinite(sm)) && (sm.a > 0.0f || any(sm.rgb > 0.0f)))
            {
                float3 cur = u_OutputColor[px].rgb;
                u_OutputColor[px] = float4(cur * saturate(1.0f - sm.a) + max(sm.rgb, 0.0f.xxx), 1.0f);
            }
        }
        if (matAuditHeatmap)
        {
            uint matId = ((uint)round(saturate(t_RageAlbedo[px].a) * 255.0f)) & 31u;
            uint matFlags = RageDecodeMatFlags(matId);
            uint cov = RageMatCoverageStatus(matId, matFlags);
            float3 tint = (cov == 2u) ? float3(1.0f, 0.05f, 0.90f)
                        : ((cov == 1u) ? float3(0.95f, 0.85f, 0.10f) : float3(0.10f, 0.75f, 0.20f));
            float3 cur = u_OutputColor[px].rgb;
            float lum = max(dot(cur, float3(0.2126f, 0.7152f, 0.0722f)), 0.05f);
            u_OutputColor[px] = float4(lerp(cur * 0.35f, tint * clamp(lum * 1.4f, 0.4f, 2.5f), 0.68f), 1.0f);
        }
        return;
    }

    float3 stockCol = SanitizeStockColor(t_RageStockColor[px].rgb);
    float2 mvScale = asfloat(g_MiniConst.params1.xy);
    float2 mv = t_RageMotion[px] * mvScale;
    if (!all(isfinite(mv)))
        mv = float2(0.0f, 0.0f);

    Ray camRay = Bridge::computeCameraRay(px);
    float4 extra3 = t_RageExtra3[px];
    RageDecodedMaterial mat = RageDecodeGBufferMaterial(
        t_RageAlbedo[px],
        t_RageNormals[px],
        t_RageSpecular[px],
        extra3,
        t_RageExtra4[px],
        -camRay.dir,
        t_RageWetness[px]);

    // Physically shade distant beyond-BVH opaque pixels (`hwDepth > 0 && ptDepth == 0`: far islands,
    // bridges, skyline > 268 m) directly from GTA VI's live sun + cloud shadow + live HDR sky cubemap
    // so all RAGE deferred opaque pixel passes (`48e74d16`, `1702071f`, `1cd9bc63`, `a9a0b814`) can be
    // retired cleanly (~0.75 ms/frame saved) with zero stale-buffer ghosting!
    float3 diffGuide = max(mat.diffuse * (1.0f - mat.metallic), 0.0001f.xxx);
    float3 specGuide = lerp(mat.specularF0, mat.diffuse, mat.metallic);
    float3 distCol = stockCol;
    if (skipRageRt)
    {
        float3 distPosW;
        float distLen;
        if (ReconstructDepthPosW(px, hwDepth, distPosW, distLen))
        {
            float3 N = mat.normalW;
            float3 V = -camRay.dir;
            float3 sunDir = t_CloudShadowParams[4].xyz;
            float3 sunIrr = t_CloudShadowParams[5].xyz;
            float sunLen2 = dot(sunDir, sunDir);
            float3 direct = float3(0.0f, 0.0f, 0.0f);
            if (sunLen2 > 0.25f && any(sunIrr > 0.0f))
            {
                sunDir *= rsqrt(sunLen2);
                float nDotL = saturate(dot(N, sunDir));
                if (nDotL > 0.0f)
                {
                    float cs = RageEvalCloudShadow(distPosW);
                    float3 diffTerm = diffGuide * 0.318309886f;
                    float3 H = normalize(sunDir + V);
                    float nDotH = saturate(dot(N, H));
                    float a = max(mat.roughness * mat.roughness, 0.04f);
                    float a2 = a * a;
                    float denom = nDotH * nDotH * (a2 - 1.0f) + 1.0f;
                    float D = a2 / max(3.14159265f * denom * denom, 1e-5f);
                    float3 specTerm = specGuide * (D * 0.25f);
                    direct = (diffTerm + specTerm) * sunIrr * (nDotL * cs);
                }
            }
            float3 skyDiff = float3(0.0f, 0.0f, 0.0f);
            float3 skySpec = float3(0.0f, 0.0f, 0.0f);
            float3 horizonSky = float3(0.0f, 0.0f, 0.0f);
            if (Bridge::HasEnvMap())
            {
                EnvMap env = Bridge::CreateEnvMap();
                float3 hemiDir = normalize(float3(N.xy * 0.65f, max(N.z, 0.15f)));
                skyDiff = env.Eval(hemiDir, 3.0f) * diffGuide * 0.50f;
                float3 reflDir = reflect(camRay.dir, N);
                if (reflDir.z < 0.02f)
                    reflDir = normalize(float3(reflDir.xy, 0.02f));
                skySpec = env.Eval(reflDir, clamp(mat.roughness * 4.0f, 0.5f, 4.0f)) * specGuide * saturate(1.0f - mat.roughness);
                horizonSky = env.Eval(normalize(float3(camRay.dir.xy, max(camRay.dir.z, 0.03f))), 1.5f);
            }
            float3 surfLit = direct + skyDiff + skySpec + mat.emissive;
            float airTrans = exp(-max(distLen - 140.0f, 0.0f) * 0.00042f);
            distCol = lerp(horizonSky, surfLit, airTrans);
            if (!all(isfinite(distCol)))
                distCol = horizonSky;
            distCol = clamp(distCol, 0.0f.xxx, g_Const.ptConsts.DLSSRRBrightnessClampK.xxx);
        }
    }

    u_OutputColor[px] = float4(distCol, 1.0f);
    u_Depth[px] = hwDepth;
    u_MotionVectors[px] = float4(mv, 0.0f, 0.0f);
    u_RRDiffuseAlbedo[px] = float4(diffGuide, 1.0f);
    u_RRSpecAlbedo[px] = float4(specGuide, 1.0f);
    u_RRNormalsAndRoughness[px] = float4(mat.normalW, mat.roughness);
    u_RRSpecMotionVectors[px] = mv;
    u_SpecularHitT[px] = 0.0f;
}

// Writes RTXPT v2's final pre-exposed HDR radiance (`u_OutputColor`) back into GTA VI's native
// `primary_color` (`u_NativeHdrSync`, `u65`) AND reduces exact frame SI average luminance
// (`arith_mean`, `geo_mean`) into `u_ProbeBuffer` bytes `224..240` so GTA VI's own unmodified
// `00fae01469d3945d` auto-exposure pass adapts directly to the real path-traced HDR image.
groupshared float gs_AvgLin[64];
groupshared float gs_AvgLog[64];

[numthreads(8, 8, 1)]
void V2SyncNativeHdrCS(uint3 dispatchThreadID : SV_DispatchThreadID, uint groupIndex : SV_GroupIndex)
{
    uint2 px = dispatchThreadID.xy;
    bool inBounds = (px.x < g_Const.ptConsts.imageWidth && px.y < g_Const.ptConsts.imageHeight);
    float3 col = float3(0.0f, 0.0f, 0.0f);
    if (inBounds)
    {
        col = u_OutputColor[px].rgb;
        if (!all(isfinite(col)))
            col = float3(0.0f, 0.0f, 0.0f);
        col = clamp(col, 0.0f.xxx, 65000.0f.xxx);
    }

    float invPre = asfloat(g_MiniConst.params.x);
    if (!isfinite(invPre) || !(invPre > 1e-4f))
        invPre = 1.0f;
    float siLum = clamp(dot(col, float3(0.2125f, 0.7154f, 0.0721f)) * invPre, 0.0f, 262144.0f);

    // Exact retail GTA VI `TL_PS_PBR_MATERIAL_STANDARD` + `ComputeSceneHistogramCS` contract:
    // Stock meters ALBEDO-FREE luminance (`lerp(rgbLum, L_spec + s0 * E_diff, cb[+0x78])`), NOT raw
    // reflected RGB luminance! On shaded dark-albedo scenes (`bridge-water`, `ch2-sarc0000`, `car-palms`),
    // raw RGB is 2-4x darker than albedo-free irradiance, which caused +0.6..0.9 EV overexposure.
    // On sky (`hwDepth <= 0`), keep `1.0x` `siLum` unchanged (`CS_SkyMain`).
    float meterLum = siLum;
    if (inBounds)
    {
        float hwDepth = t_RageDepth[px];
        if (hwDepth > 0.0f && siLum > 1e-5f)
        {
            float3 dAlb = max(u_RRDiffuseAlbedo[px].rgb, 0.0f.xxx);
            float3 sAlb = max(u_RRSpecAlbedo[px].rgb, 0.0f.xxx);
            float effAlb = clamp(dot(dAlb + sAlb, float3(0.2125f, 0.7154f, 0.0721f)), 0.14f, 1.0f);
            float albedoFreeLum = clamp(siLum * (0.78f / effAlb), siLum, min(siLum * 5.0f, 262144.0f));
            meterLum = lerp(siLum, albedoFreeLum, 0.75f);
        }
        if ((g_MiniConst.params.y & 1u) != 0u)
            u_NativeHdrSync[px] = float4(col, clamp(meterLum / invPre, 0.0f, 65000.0f));
    }
    gs_AvgLin[groupIndex] = inBounds ? meterLum : 0.0f;
    gs_AvgLog[groupIndex] = inBounds ? log2(max(meterLum, 1e-4f)) : 0.0f;
    GroupMemoryBarrierWithGroupSync();

    [unroll]
    for (uint s = 32u; s > 0u; s >>= 1u)
    {
        if (groupIndex < s)
        {
            gs_AvgLin[groupIndex] += gs_AvgLin[groupIndex + s];
            gs_AvgLog[groupIndex] += gs_AvgLog[groupIndex + s];
        }
        GroupMemoryBarrierWithGroupSync();
    }

    if (groupIndex == 0u)
    {
        float avgLin = gs_AvgLin[0] * (1.0f / 64.0f);
        float avgLog = gs_AvgLog[0] * (1.0f / 64.0f);
        uint linInt = (uint)floor(min(avgLin, 131071.0f));
        uint linFrac = (uint)round(frac(min(avgLin, 131071.0f)) * 65536.0f);
        uint logFixed = (uint)round(clamp(avgLog + 16.0f, 0.0f, 34.0f) * 2048.0f);
        u_ProbeBuffer.InterlockedAdd(28672u, linInt);
        u_ProbeBuffer.InterlockedAdd(28676u, linFrac);
        u_ProbeBuffer.InterlockedAdd(28680u, logFixed);
        u_ProbeBuffer.InterlockedAdd(28684u, 1u);

        // 64-bin full-frame log2 tile-luminance histogram over `[-14.0, +18.0]` EV (0.5 EV/bin).
        // Mild vertical/edge weighting (`meterW = 2..4`) keeps bright sky/sun openings in shaded
        // porches (`bridge-water`, `ch2-sarc0000`) represented like Stock `00fae01469d3945d`.
        float2 tileUv = (float2(px) + 4.0f) / float2(max(g_Const.ptConsts.imageWidth, 1u), max(g_Const.ptConsts.imageHeight, 1u));
        float2 dv = tileUv - float2(0.5f, 0.50f);
        uint meterW = (uint)max(2.0f, round(4.0f * exp(-0.45f * dot(dv, dv))));
        float tileEv = log2(max(avgLin, 6.1035e-5f));
        uint hBin = (uint)clamp((int)floor((tileEv + 14.0f) * 2.0f), 0, 63);
        u_ProbeBuffer.InterlockedAdd(28688u + hBin * 4u, meterW);
    }
}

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

// Exact `.a`-weighted 2x2 bilinear upsample of GTA VI's half-res water volumetric transmittance
// (`cad2edef5ecea3ba` `0003e8..0005d0` `t426` bound at `t57`): non-water texels store `(1,1,1,0)`
// (`5dc3b259` `0001c0..0001dc`), so plain hardware bilinear sampling bleeds `1.0` halos onto
// dock pilings, boats, and shoreline silhouettes unless weighted and normalized by `tap.a`.
inline float3 SampleWaterTrans2D(uint2 px)
{
    uint tw = 0u, th = 0u;
    t_WaterTrans2D.GetDimensions(tw, th);
    if (tw == 0u || th == 0u)
        return float3(0.0f, 0.0f, 0.0f);
    float2 uv = (float2(px) + 0.5f.xx) * g_Const.view.viewportSizeInv;
    float2 fc = uv * float2(tw, th) - 0.5f.xx;
    int2 i0 = int2(floor(fc));
    float2 f = saturate(fc - float2(i0));
    int2 maxIdx = int2(int(tw) - 1, int(th) - 1);
    int2 p00 = clamp(i0 + int2(0, 0), int2(0, 0), maxIdx);
    int2 p10 = clamp(i0 + int2(1, 0), int2(0, 0), maxIdx);
    int2 p01 = clamp(i0 + int2(0, 1), int2(0, 0), maxIdx);
    int2 p11 = clamp(i0 + int2(1, 1), int2(0, 0), maxIdx);
    float4 t00 = t_WaterTrans2D.Load(int3(p00, 0));
    float4 t10 = t_WaterTrans2D.Load(int3(p10, 0));
    float4 t01 = t_WaterTrans2D.Load(int3(p01, 0));
    float4 t11 = t_WaterTrans2D.Load(int3(p11, 0));
    float w00 = (1.0f - f.x) * (1.0f - f.y) * max(t00.a, 0.0f);
    float w10 = f.x * (1.0f - f.y) * max(t10.a, 0.0f);
    float w01 = (1.0f - f.x) * f.y * max(t01.a, 0.0f);
    float w11 = f.x * f.y * max(t11.a, 0.0f);
    float wSum = w00 + w10 + w01 + w11;
    if (!(wSum > 1e-5f) || !isfinite(wSum))
        return float3(0.0f, 0.0f, 0.0f);
    float3 tSum = max(t00.rgb, 0.0f.xxx) * w00
        + max(t10.rgb, 0.0f.xxx) * w10
        + max(t01.rgb, 0.0f.xxx) * w01
        + max(t11.rgb, 0.0f.xxx) * w11;
    float3 res = tSum / wSum;
    return all(isfinite(res)) ? saturate(res) : float3(0.0f, 0.0f, 0.0f);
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

// Exact GTA VI `PS_ResolveDeferred_0_1cb4ed87_Wrapped` Smith-Beckmann height-correlated Lambda.
inline float RageWaterBeckmannLambda(float nDotX, float a)
{
    float cos2 = max(nDotX * nDotX, 1e-4f);
    float tanT = sqrt(max(1.0f - cos2, 0.0f)) / max(nDotX, 1e-3f);
    float v = 1.0f / max(a * tanT, 1e-4f);
    if (v >= 1.6f)
        return 0.0f;
    return (1.0f - 1.259f * v + 0.396f * v * v) / max(3.535f * v + 2.181f * v * v, 1e-4f);
}

// Exact GTA VI `PS_ResolveDeferred_0_1cb4ed87_Wrapped` (ISA 0x1114..0x13D0) representative-point
// direct sun Beckmann specular on ocean water, evaluated ONLY when `HandoffTraceSunVisibility`
// (Near + Far TLAS) confirms clear line-of-sight to the sun.
inline float3 RageEvalWaterSunBeckmannSpec(
    float3 waveN,
    float3 V,
    float rough,
    float3 sunDir,
    float sunHalfAngRad,
    float3 sunIrradPreExp,
    float cloudTrans)
{
    float3 R = reflect(-V, waveN);
    float sinR = sin(clamp(sunHalfAngRad, 0.00465f, 0.06f));
    float cosR = cos(clamp(sunHalfAngRad, 0.00465f, 0.06f));
    // Clamp reflected ray R onto the sun angular disk cone (`ClampToSunDisk`)
    float rDotS = dot(R, sunDir);
    float3 Lrep = sunDir;
    if (rDotS >= cosR)
    {
        Lrep = R;
    }
    else
    {
        float3 perp = R - sunDir * rDotS;
        float perpLen2 = dot(perp, perp);
        if (perpLen2 > 1e-8f)
            Lrep = normalize(sunDir * cosR + perp * (sinR * rsqrt(perpLen2)));
    }
    float nDotV = max(dot(waveN, V), 1e-3f);
    float nDotL = saturate(dot(waveN, Lrep));
    if (nDotL <= 1e-4f)
        return float3(0.0f, 0.0f, 0.0f);
    float3 H = normalize(Lrep + V);
    float nDotH = saturate(dot(waveN, H));
    float vDotH = saturate(dot(V, H));
    float a = max(rough * rough, 0.01f);
    float a2 = max(a * a, 1e-4f);
    float nDotH2 = max(nDotH * nDotH, 1e-4f);
    float D = exp(-(1.0f - nDotH2) / (a2 * nDotH2)) / max(3.14159265f * a2 * nDotH2 * nDotH2, 1e-6f);
    float G = 1.0f / (1.0f + RageWaterBeckmannLambda(nDotV, a) + RageWaterBeckmannLambda(nDotL, a));
    float oneMinusVoH = 1.0f - vDotH;
    float f5 = oneMinusVoH * oneMinusVoH;
    f5 = f5 * f5 * oneMinusVoH;
    float F = 0.02f + 0.97f * f5;
    float normDisk = (a2 * (vDotH + 0.001f)) / max(a2 * (vDotH + 0.001f) + 0.25f * sinR * (sinR + 3.0f * a), 1e-6f);
    float brdf = F * (D * G / max(4.0f * nDotV, 1e-3f)) * normDisk;
    return sunIrradPreExp * (cloudTrans * brdf);
}

inline bool HandoffTraceSunVisibility(float3 origin, float3 sunDir, bool hasFarTlas)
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
    if (sq.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
        return false;
    if (hasFarTlas)
    {
        sray.TMin = 0.05f;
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
    bool hasGlassTrans = (flags & 256u) != 0u;
    bool hasGlassSmudge = (flags & 512u) != 0u;
    bool skipRageRt = (flags & 1024u) != 0u;
    bool hasAerialTrans2D = (flags & 4096u) != 0u;
    bool hasFarTlas = (flags & 8192u) != 0u;
    bool hasWaterTrans2D = (flags & 16384u) != 0u;
    bool zeroOpaqueReady = (flags & 32768u) != 0u;

    bool glassInFront = false;
    float glassDepth = 0.0f;
    uint2 glassWord = uint2(0u, 0u);
    float3 glassTrans = float3(0.88f, 0.91f, 0.90f);
    if (hasGlassLayer)
    {
        glassWord = t_RageGlassLayer[px];
        glassDepth = asfloat(glassWord.y);
        glassInFront = (glassWord.x & 0xFFFFFFu) != 0u && glassDepth > 0.0f && isfinite(glassDepth)
            && (!(hwDepth > 0.0f) || glassDepth >= hwDepth * 0.995f);
        if (glassInFront && hasGlassTrans)
        {
            float4 gt4 = t_RageGlassTrans[px];
            if (gt4.a > 0.5f && all(isfinite(gt4.rgb)))
                glassTrans = clamp(gt4.rgb, 0.015f.xxx, 0.98f.xxx);
        }
    }

    // 1. GTA VI Ocean / Water Surface (unified for BOTH open air and seen through transparent glass!):
    //    `water.a` bits 6..7 (`0xC0`) mark water-surface presence (`128..191`), while bits 0..5 (`0..63`)
    //    encode quantized roughness (which reaches `0` on calm close-up wave troughs).
    //    GTA VI's real 12-pass `water_shading:CS_Transmission*` + 5-pass 3D Alpha Irradiance Volume
    //    stay 100% LIVE, so `t_RageStockColor` carries exact retail `V2WaterRefl * F_water +
    //    native_L_inscatter_SSS * (1 - F_water) + foam + aerial_inscatter` (already multiplied by
    //    `mrt1 = glassTrans` with zero stale RAGE glass reflection when `waterBehindGlass` is true!).
    //    We composite ONLY our Near+Far TLAS ray-traced direct sun Beckmann specular and (in open air)
    //    path-traced underwater seabed attenuated by GTA VI's exact live `t_WaterTrans2D` (`t426`)
    //    and `t_AerialTrans2D` (`577248728544d74b`) — ZERO fake Jerlov approximations!
    if (hasWater)
    {
        float4 water = t_RageWater[px];
        float waterDepth = t_RageWaterDepth[px];
        uint waterAlpha = (uint)round(saturate(water.a) * 255.0f);
        uint waterMask = waterAlpha & 63u;
        if (any(water.rgb > 0.0f) && (waterAlpha & 0xC0u) != 0u
            && waterDepth > 0.0f && isfinite(waterDepth) && waterDepth >= hwDepth * 0.999f)
        {
            bool waterBehindGlass = glassInFront && glassDepth >= waterDepth * 0.999f;
            float3 stockCol = SanitizeStockColor(t_RageStockColor[px].rgb);
            // Read `u_OutputColor[px]` BEFORE overwriting it:
            // - Open air: holds path-traced underwater seabed (`PrimaryVBuffer` + `Fill` on `hwDepth > 0`).
            // - Behind glass: holds pure 3D Fresnel glass reflection (`F_glass * L_refl_interior`),
            //   because `PathTracerSurfaceBridgeDonut` set `transAlbedo = 0` on `glassOverExternalBg`.
            float3 ptGlassRefl = (waterBehindGlass && ptDepth > 0.0f)
                ? SanitizeStockColor(u_OutputColor[px].rgb)
                : float3(0.0f, 0.0f, 0.0f);
            float3 ptSeabed = (!waterBehindGlass && hwDepth > 0.0f && ptDepth > 0.0f)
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

            float3 waterCol = waterBehindGlass ? SanitizeStockColor(ptGlassRefl + stockCol) : stockCol;
            if (skipRageRt && hasWaterPos)
            {
                float2 uv = (float2(px) + 0.5f.xx) * g_Const.view.viewportSizeInv;
                float3 T_aerial = hasAerialTrans2D
                    ? saturate(t_AerialTrans2D.SampleLevel(s_LinearClampSampler, uv, 0.0f).rgb)
                    : exp(-waterDist * 0.00035f).xxx;
                float3 T_water = hasWaterTrans2D
                    ? SampleWaterTrans2D(px)
                    : float3(0.0f, 0.0f, 0.0f);

                // Exact retail `PS_ResolveDeferred_0` Beckmann sun specular with live cloud shadow +
                // Near & Far TLAS sun shadow rays so docks, bridges, boats, and distant mangrove islands
                // cast crisp real shadows across direct sun glitter.
                float3 sunSpec = float3(0.0f, 0.0f, 0.0f);
                float4 sunDirParam = t_CloudShadowParams[4];
                float4 sunIrradParam = t_CloudShadowParams[5];
                float3 sunDir = sunDirParam.xyz;
                if (sunIrradParam.w > 0.5f && sunDir.z > 0.01f)
                {
                    float cloudTrans = RageEvalCloudShadow(waterPosW);
                    if (cloudTrans > 0.001f)
                    {
                        bool sunVis = (waterDist >= 4000.0f)
                            ? true
                            : HandoffTraceSunVisibility(waterPosW + float3(0.0f, 0.0f, 0.06f), sunDir, hasFarTlas);
                        if (sunVis)
                        {
                            float waterReflHitT = ptWaterRefl ? t_WaterHitT[px] : 65504.0f;
                            bool reflHitSolid = ptWaterRefl && isfinite(waterReflHitT) && waterReflHitT > 0.0f && waterReflHitT < 65000.0f;
                            float reflSunVis = reflHitSolid
                                ? (1.0f - smoothstep(0.75f, 0.92f, dot(reflect(camRay.dir, waveN), sunDir)))
                                : 1.0f;
                            sunSpec = RageEvalWaterSunBeckmannSpec(
                                waveN, -camRay.dir, rough, sunDir, sunDirParam.w, sunIrradParam.rgb, cloudTrans) * reflSunVis;
                        }
                    }
                }

                if (waterBehindGlass)
                {
                    // `stockCol` already carries `glassTrans * (V2WaterRefl * F + native_L_inscatter * (1 - F) + foam + aerialInscatter)`.
                    waterCol = SanitizeStockColor(ptGlassRefl + stockCol + (sunSpec * T_aerial) * glassTrans);
                }
                else
                {
                    // Exact retail composite (`cad2edef5ecea3ba` + `PS_ResolveDeferred_0` + `577248728544d74b`):
                    // `stockCol` carries exact native `V2WaterRefl * F + volInscatter * (1 - F) + foam + aerialInscatter`
                    // (with zero seabed double-counting once `zeroOpaqueReady` is true and `V2SyncNativeHdrCS`
                    // zeroes opaque `primary_color`; during the 4-frame switch warmup, skip `seabedTerm` so
                    // seabed is never double-added on top of `primary_color`!).
                    float3 seabedTerm = zeroOpaqueReady
                        ? (ptSeabed * T_water * saturate(1.0f - specGuide))
                        : float3(0.0f, 0.0f, 0.0f);
                    waterCol = SanitizeStockColor(stockCol + (sunSpec + seabedTerm) * T_aerial);
                }
            }

            float specHitT = 65504.0f;
            float2 specMv = mv;
            if (waterBehindGlass)
            {
                // Preserve glass surface depth & specular motion vectors / hitT from RTXPT's reflection trace
                // when the glass pane is in front of ocean water.
                specHitT = u_SpecularHitT[px];
                specMv = u_RRSpecMotionVectors[px];
            }
            else if (ptWaterRefl)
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
            u_Depth[px] = waterBehindGlass ? glassDepth : waterDepth;
            u_MotionVectors[px] = float4(mv, 0.0f, 0.0f);
            u_RRDiffuseAlbedo[px] = float4(RageStableAlbedoGuide(waterCol) * 0.35f, 1.0f);
            if (!waterBehindGlass)
            {
                u_RRSpecAlbedo[px] = float4(specGuide, 1.0f);
                u_RRNormalsAndRoughness[px] = float4(waveN, rough);
                u_RRSpecMotionVectors[px] = specMv;
                u_SpecularHitT[px] = specHitT;
            }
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
    //    When seen through `glassInFront`, preserve RTXPT's 3D Fresnel glass reflection (`ptGlassRefl`)
    //    and add `stockCol` (which already carries `glassTrans * 4K volumetric clouds/sky`)!
    if (hwDepth == 0.0f)
    {
        float3 stockCol = SanitizeStockColor(t_RageStockColor[px].rgb);
        float3 ptGlassRefl = (glassInFront && ptDepth > 0.0f)
            ? SanitizeStockColor(u_OutputColor[px].rgb)
            : float3(0.0f, 0.0f, 0.0f);
        float3 skyCol = glassInFront ? SanitizeStockColor(ptGlassRefl + stockCol) : stockCol;
        float3 skyMv = Bridge::computeSkyMotionVector(px);
        if (isReference && hasGlassSmudge && glassInFront)
        {
            float4 sm = t_RageGlassSmudge[px];
            if (all(isfinite(sm)) && (sm.a > 0.0f || any(sm.rgb > 0.0f)))
                skyCol = skyCol * saturate(1.0f - sm.a) + max(sm.rgb, 0.0f.xxx);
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
        u_OutputColor[px] = float4(matAuditHeatmap ? lerp(skyCol * 0.25f, float3(0.05f, 0.30f, 0.60f), 0.55f) : skyCol, 1.0f);
        u_Depth[px] = glassInFront ? glassDepth : 0.0f;
        u_MotionVectors[px] = float4(skyMv, 0.0f);
        u_RRDiffuseAlbedo[px] = float4(RageStableAlbedoGuide(skyCol), 1.0f);
        if (!glassInFront || !(ptDepth > 0.0f))
        {
            u_RRSpecAlbedo[px] = float4(glassInFront ? 0.04f.xxx : 0.0f.xxx, 1.0f);
            u_RRNormalsAndRoughness[px] = float4(skyNorm, skyRough);
            u_RRSpecMotionVectors[px] = skyMv.xy;
            u_SpecularHitT[px] = 65504.0f;
        }
        return;
    }

    // 3. Distant Geometry beyond Near TLAS (`hwDepth > 0.0`, either `u_Depth == 0.0` in open air OR
    //    `distBehindGlass` when `glassInFront` covers distant islands/bridges > 220 m!).
    float3 distPosWCheck = float3(0.0f, 0.0f, 0.0f);
    float distLenCheck = 0.0f;
    bool hasDistPosCheck = ReconstructDepthPosW(px, hwDepth, distPosWCheck, distLenCheck);
    bool distBehindGlass = glassInFront && hasDistPosCheck && distLenCheck > 220.0f;
    if (ptDepth > 0.0f && !distBehindGlass)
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

    float3 ptGlassReflDist = (distBehindGlass && ptDepth > 0.0f)
        ? SanitizeStockColor(u_OutputColor[px].rgb)
        : float3(0.0f, 0.0f, 0.0f);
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

    // Physically shade distant beyond-BVH opaque pixels (`hwDepth > 0 && (ptDepth == 0 || distBehindGlass)`:
    // far islands, bridges, skyline, blimp > 220 m) directly from GTA VI's live sun + cloud shadow + live HDR sky
    // cubemap, then composite with GTA VI's exact live volumetric aerial perspective:
    // because the 4 `TL_PS_*` deferred passes are retired while `577248728544d74b` still runs on
    // `primary_color`, `stockCol` ALREADY equals GTA VI's exact volumetric `inscatter.rgb` (times `glassTrans`
    // when behind glass), and `t_AerialTrans2D` (`roots[1]+0x60`) holds the exact live transmittance `T.rgb`!
    float3 diffGuide = max(mat.diffuse * (1.0f - mat.metallic), 0.0001f.xxx);
    float3 specGuide = lerp(mat.specularF0, mat.diffuse, mat.metallic);
    float3 distCol = distBehindGlass ? SanitizeStockColor(ptGlassReflDist + stockCol) : stockCol;
    if (skipRageRt && hasDistPosCheck)
    {
        float3 distPosW = distPosWCheck;
        float distLen = distLenCheck;
        {
            float3 N = mat.normalW;
            float3 V = -camRay.dir;
            float3 sunDir = t_CloudShadowParams[4].xyz;
            float3 sunIrr = t_CloudShadowParams[5].xyz;
            float sunLen2 = dot(sunDir, sunDir);
            bool isDistVeg = (mat.matId == 2u || mat.matId == 5u || mat.matId == 27u);
            float canopyAo = isDistVeg ? 0.22f : 0.65f;
            float3 direct = float3(0.0f, 0.0f, 0.0f);
            if (sunLen2 > 0.25f && any(sunIrr > 0.0f))
            {
                sunDir *= rsqrt(sunLen2);
                float nDotL = saturate(dot(N, sunDir));
                if (nDotL > 0.0f)
                {
                    float cs = RageEvalCloudShadow(distPosW);
                    float lowSun = smoothstep(0.35f, 0.05f, sunDir.z);
                    float backlit = saturate(dot(camRay.dir, sunDir));
                    float backlitOcc = lerp(1.0f, 0.08f, backlit * lowSun);
                    float distantSelfOcc = backlitOcc * canopyAo * lerp(0.55f, 1.0f, saturate(0.5f + 0.5f * N.z));
                    float3 diffTerm = diffGuide * 0.318309886f;
                    float3 H = normalize(sunDir + V);
                    float nDotH = saturate(dot(N, H));
                    float a = max(mat.roughness * mat.roughness, 0.04f);
                    float a2 = a * a;
                    float denom = nDotH * nDotH * (a2 - 1.0f) + 1.0f;
                    float D = a2 / max(3.14159265f * denom * denom, 1e-5f);
                    float3 specTerm = specGuide * (D * 0.25f);
                    direct = (diffTerm + specTerm) * sunIrr * (nDotL * cs * distantSelfOcc);
                }
            }
            float3 skyDiff = float3(0.0f, 0.0f, 0.0f);
            float3 skySpec = float3(0.0f, 0.0f, 0.0f);
            float3 horizonSky = float3(0.0f, 0.0f, 0.0f);
            if (Bridge::HasEnvMap())
            {
                EnvMap env = Bridge::CreateEnvMap();
                float3 hemiDir = normalize(float3(N.xy * 0.65f, max(N.z, 0.15f)));
                float hemiVis = saturate(0.5f + 0.5f * N.z);
                skyDiff = env.Eval(hemiDir, 3.0f) * diffGuide * (0.28f * canopyAo * hemiVis);
                float3 reflDir = reflect(camRay.dir, N);
                if (reflDir.z < 0.02f)
                    reflDir = normalize(float3(reflDir.xy, 0.02f));
                skySpec = env.Eval(reflDir, clamp(mat.roughness * 4.0f, 0.5f, 4.0f)) * specGuide * saturate(1.0f - mat.roughness);
                horizonSky = env.Eval(normalize(float3(camRay.dir.xy, max(camRay.dir.z, 0.03f))), 1.5f);
            }
            float3 surfLit = direct + skyDiff + skySpec + mat.emissive;
            if (hasAerialTrans2D)
            {
                float2 uv = (float2(px) + 0.5f.xx) * g_Const.view.viewportSizeInv;
                float3 T = saturate(t_AerialTrans2D.SampleLevel(s_LinearClampSampler, uv, 0.0f).rgb);
                // Guard against half-res foreground railing leakage (`T ~ 1.0`) onto far-horizon edges.
                float maxDistTrans = exp(-max(distLen - 160.0f, 0.0f) * 0.00018f);
                T = min(T, maxDistTrans.xxx);
                // Exact retail `577248728544d74b` composite: `surfLit * T + liveInscatter` (`stockCol`).
                // Behind glass: `stockCol` already carries `liveInscatter * glassTrans`, so attenuate `surfLit * T`
                // by `glassTrans` and add RTXPT's 3D Fresnel interior glass reflection `ptGlassReflDist`!
                distCol = distBehindGlass
                    ? (ptGlassReflDist + (surfLit * T) * glassTrans + stockCol)
                    : (surfLit * T + stockCol);
            }
            else
            {
                float airTrans = exp(-max(distLen - 140.0f, 0.0f) * 0.00042f);
                float3 openCol = lerp(horizonSky, surfLit, airTrans);
                distCol = distBehindGlass ? (ptGlassReflDist + openCol * glassTrans) : openCol;
            }
            if (!all(isfinite(distCol)))
                distCol = distBehindGlass ? (ptGlassReflDist + stockCol) : stockCol;
            distCol = clamp(distCol, 0.0f.xxx, g_Const.ptConsts.DLSSRRBrightnessClampK.xxx);
        }
    }

    if (isReference && hasGlassSmudge && distBehindGlass && !matAuditHeatmap)
    {
        float4 sm = t_RageGlassSmudge[px];
        if (all(isfinite(sm)) && (sm.a > 0.0f || any(sm.rgb > 0.0f)))
            distCol = distCol * saturate(1.0f - sm.a) + max(sm.rgb, 0.0f.xxx);
    }

    u_OutputColor[px] = float4(distCol, 1.0f);
    if (!distBehindGlass)
    {
        u_Depth[px] = hwDepth;
        u_MotionVectors[px] = float4(mv, 0.0f, 0.0f);
        u_RRDiffuseAlbedo[px] = float4(diffGuide, 1.0f);
        u_RRSpecAlbedo[px] = float4(specGuide, 1.0f);
        u_RRNormalsAndRoughness[px] = float4(mat.normalW, mat.roughness);
        u_RRSpecMotionVectors[px] = mv;
        u_SpecularHitT[px] = 0.0f;
    }
    else
    {
        u_RRDiffuseAlbedo[px] = float4(RageStableAlbedoGuide(distCol) * 0.5f, 1.0f);
        if (!(ptDepth > 0.0f))
        {
            uint gp = glassWord.x & 0xFFFFFFu;
            float2 ge = float2((float)(gp & 0xFFFu), (float)((gp >> 12u) & 0xFFFu)) * (1.0f / 2047.5f) - 1.0f;
            float3 gn = float3(ge, 1.0f - abs(ge.x) - abs(ge.y));
            float gt = saturate(-gn.z);
            gn.x -= gn.x >= 0.0f ? gt : -gt;
            gn.y -= gn.y >= 0.0f ? gt : -gt;
            float gl2 = dot(gn, gn);
            float3 glassNorm = (gl2 > 1e-8f) ? (gn * rsqrt(gl2)) : float3(0.0f, 0.0f, 1.0f);
            float glassRough = clamp(float((glassWord.x >> 24u) & 31u) * (1.0f / 31.0f), 0.0f, 1.0f);
            u_Depth[px] = glassDepth;
            u_MotionVectors[px] = float4(mv, 0.0f, 0.0f);
            u_RRSpecAlbedo[px] = float4(0.04f.xxx, 1.0f);
            u_RRNormalsAndRoughness[px] = float4(glassNorm, glassRough);
            u_RRSpecMotionVectors[px] = mv;
            u_SpecularHitT[px] = 65504.0f;
        }
    }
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

    float cpuInvPre = asfloat(g_MiniConst.params.x);
    if (!isfinite(cpuInvPre) || !(cpuInvPre > 1e-4f))
        cpuInvPre = 1.0f;
    float liveInvPre = cpuInvPre;
    {
        uint liveInvBytes = 0u;
        t_LiveInvPreExp.GetDimensions(liveInvBytes);
        if (liveInvBytes >= 4u)
        {
            float v = asfloat(t_LiveInvPreExp.Load(0u));
            if (isfinite(v) && v > 1e-4f)
                liveInvPre = v;
        }
    }
    float expSyncRatio = clamp(cpuInvPre / liveInvPre, 1e-4f, 64.0f);

    // Exact retail GTA VI `TL_PS_PBR_MATERIAL_STANDARD` + `LuminanceMinMaxDownsampleInitCS` contract:
    // Rescale opaque pixels from CPU-readback pre-exposure into Frame-0 live GPU `g_LuxCompressionInfo[0].x`
    // (`t64`) so Frame 0 never snaps `tex_B_0x80[2,0]` (`DarkEdges`) with 250x-blown-out opaque radiance,
    // and compute `primary_color.a = dot(L_spec + s0 * E_diff, luma)` using live `*scene+0x1640[+0x40]`.
    // On sky (`hwDepth <= 0`), keep `col` untouched (already in `liveInvPre`) and write `1.0x` `rgbLum`.
    float meterLum = 0.0f;
    if (inBounds)
    {
        float hwDepth = t_RageDepth[px];
        if (hwDepth > 0.0f && abs(expSyncRatio - 1.0f) > 1e-4f)
        {
            col = clamp(col * expSyncRatio, 0.0f.xxx, 65000.0f.xxx);
            u_OutputColor[px] = float4(col, 1.0f);
        }
        float rgbLum = dot(col, float3(0.2125f, 0.7154f, 0.0721f));
        float outAlpha = rgbLum;
        if (hwDepth > 0.0f && rgbLum > 1e-5f)
        {
            float s0 = t_CloudShadowParams[510].z;
            if (!isfinite(s0) || !(s0 > 1e-3f) || s0 > 4.0f)
                s0 = 0.18f;
            float3 dAlb = max(u_RRDiffuseAlbedo[px].rgb, 0.0f.xxx);
            float3 sAlb = max(u_RRSpecAlbedo[px].rgb, 0.0f.xxx);
            float diffAlbLum = max(dot(dAlb, float3(0.2125f, 0.7154f, 0.0721f)), 0.0f);
            float specAlbLum = max(dot(sAlb, float3(0.2125f, 0.7154f, 0.0721f)), 0.0f);
            float effAlb = clamp(diffAlbLum + specAlbLum, 0.09f, 1.0f);
            float s0Eff = s0 * saturate(diffAlbLum * 50.0f);
            float targetAlb = specAlbLum + s0Eff;
            outAlpha = clamp(rgbLum * (targetAlb / effAlb), 0.0f, min(rgbLum * 8.0f, 65000.0f));
        }
        meterLum = clamp(outAlpha * liveInvPre, 0.0f, 262144.0f);
        if ((g_MiniConst.params.y & 1u) != 0u)
        {
            // Keep `primary_color.rgb` zeroed on opaque pixels (`hwDepth > 0`) once `RTXPT_AVG_LUM`
            // has warmed up (`(params.y & 2u) != 0u`), so next frame's in-place volumetric composite
            // (`577248728544d74b`) never compounds fog and `cad2edef5ecea3ba` outputs pure water
            // `volInscatter` without seabed double-counting. During the 4-frame warmup immediately
            // after `Stock -> NEE-AT`, keep `col` populated so `00fae01469d3945d` never meters black!
            bool zeroOpaque = (g_MiniConst.params.y & 2u) != 0u;
            float3 syncRgb = (zeroOpaque && hwDepth > 0.0f) ? float3(0.0f, 0.0f, 0.0f) : col;
            u_NativeHdrSync[px] = float4(syncRgb, clamp(outAlpha, 0.0f, 65000.0f));
        }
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

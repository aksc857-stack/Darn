// RTXPT v2 Native Path-Traced Ocean Water Reflection Pass (`V2WaterRefl.hlsl`).
// Runs directly in place of GTA VI's retired RAGE water reflection pipeline (`049459e0c78e0d50`,
// `11276d0c8bbe180a`, `6d7fe7745ab9c6d8`, `441c0b3940ddfa2d`), writing unweighted Beckmann
// path-traced reflection radiance `L_i(R)` in GTA VI's exact `R32_UINT` RGB9E5 format straight
// into `441c0b3940ddfa2d`'s reflection output (`u_WaterReflRgb9e5`) plus hit distance into
// `u_WaterHitTOut` for DLSS-RR specular motion vectors.
//
// Shared reflection tracing lives in `RageReflCommon.hlsli` + `RageReflTrace.hlsli` compiled
// with `REFL_MODE_WATER = 1` (stripping all glass-only paths & keeping `t41` `frame_buf[0x264]`
// isolated to this pass).

#define NON_PATH_TRACING_PASS 1
#define REFL_MODE_WATER 1
#include "Bindings/ShaderResourceBindings.hlsli"
#include "Bindings/SharcBindings.hlsli"
#include "PathTracerBridgeDonut.hlsli"
#include "RageMaterial.hlsli"
#include "RageReflCommon.hlsli"
#include "RageReflTrace.hlsli"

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
        TraceReflRadianceSample(
            waterPosW, waterDepth, waterDist, waveN, V, rough, float2(u1, u2),
            sunDir, sunIrradPreExp, sunValid, hasFarTlas, 0.0f, false, isRefMode,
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

    // Virtual-point reprojected temporal EMA along unjittered center ray (`unjitWaterDir`).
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

    // Arch 2A optional fallback direct sun specular when half-res `t81` is bypassed.
    if (arch2aDirectSunSpec && sunValid && sunDir.z > 0.01f)
    {
        float cloudTrans = RageEvalCloudShadow(waterPosW);
        if (cloudTrans > 0.001f)
        {
            bool sunVis = (waterDist >= 4000.0f)
                ? true
                : RageReflTraceSunVisibility(waterPosW + float3(0.0f, 0.0f, 0.06f), sunDir, hasFarTlas);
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

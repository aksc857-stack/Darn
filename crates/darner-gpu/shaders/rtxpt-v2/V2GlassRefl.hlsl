// RTXPT v2 Native Path-Traced Forward Glass Reflection Pass (`V2GlassRefl.hlsl`).
// Replaces GTA VI's retired `1069ceb574bc92ca` (`sr_denoising:CS_TemporalResolveAlpha`) under
// Arch 2A, tracing DXR 1.2 OMM path-traced reflections (`SceneBVH` + `FarSceneBVH` + local lights +
// sky + 2nd-bounce water/window + SHaRC/Bounce-2 indoor GI + tabletop SSR) directly into GTA VI's
// `R32_UINT` RGB9E5 alpha reflection UAV (`u31`), so GTA VI's native forward glass pixel shaders
// composite crisp 3D reflections + refraction + tint + smudges 1:1.
//
// Shared reflection tracing lives in `RageReflCommon.hlsli` + `RageReflTrace.hlsli` compiled with
// `REFL_MODE_GLASS = 1` (stripping all water-only Far-SSR/horizon-clamp code, and reading
// `CPortalTracker` bits 25-26 / `u_ProbeBuffer[252]` directly without dead `CamIsInSealedMloRoom()`).

#define NON_PATH_TRACING_PASS 1
#define REFL_MODE_GLASS 1
#include "Bindings/ShaderResourceBindings.hlsli"
#include "Bindings/SharcBindings.hlsli"
#include "PathTracerBridgeDonut.hlsli"
#include "RageMaterial.hlsli"
#include "RageMloProbeCommon.hlsli"
#include "RageReflCommon.hlsli"
#include "RageReflTrace.hlsli"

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
        // Always backed by exact `CPortalTracker` bits 25-26 or precomputed `V2CamMloProbeCS`
        // `u_ProbeBuffer[252]` (eliminates dead `CamIsInSealedMloRoom()` loop from glass DXIL!).
        if ((g_MiniConst.params2.z & 33554432u) != 0u)
        {
            gs_GlassTileCamInMlo = ((g_MiniConst.params2.z & 67108864u) != 0u) ? 1u : 0u;
        }
        else if ((g_MiniConst.params2.z & 16777216u) != 0u)
        {
            gs_GlassTileCamInMlo = (u_ProbeBuffer.Load(252u) != 0u) ? 1u : 0u;
        }
        else
        {
            gs_GlassTileCamInMlo = 0u;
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

        bool glassInMlo = GlassFrontSideIsInsideMlo(glassPosW, V, gs_GlassTileCamInMlo != 0u);
        float glassIntW = glassInMlo ? 1.0f : 0.0f;

        // BUG-45: Measure local glass normal curvature so curved car taillight/headlight lenses use
        // multi-spp + stable surface-pane reprojection + 2x2 depth-gated gather.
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

        uint spp = isRefMode ? (glassInMlo ? 8u : 12u) : ((glassRough > 0.08f || isCurvedLens) ? 2u : 1u);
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
            TraceReflRadianceSample(
                glassPosW, glassDepth, glassDist, glassN, V, glassRough, float2(u1, u2),
                sunDir, sunIrradPreExp, sunValid, hasFarTlas, glassIntW, glassInMlo, isRefMode,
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

    // BUG-29b: Uniform 8x8 groupshared 3x3 depth-matched spatial firefly rejection BEFORE temporal EMA.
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

    // Virtual-point reprojected temporal EMA along unjittered center ray (`unjitGlassDir`).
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

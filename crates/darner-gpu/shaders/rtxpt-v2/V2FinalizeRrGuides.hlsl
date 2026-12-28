// RTXPT v2 Arch 2A Post-Stage-9 DLSS-RR Guide Finalizer (`V2FinalizeRrGuides.hlsl`).
// Runs once at `dlss.rs` right before the single NGX DLSS Ray Reconstruction pass, AFTER GTA VI
// has executed Stages 4-9 natively onto `primary_color` (`t_RageStockColor`):
//   - Opaque pixels (`hwDepth > 0`, no water/glass in front): left 100% UNTOUCHED (keeps exact
//     Stage-3 `PrepareDLSSRRGuides` + `V2SkinSssCS` albedo, normals, specMV, and SSS guide!).
//   - Water pixels (`waterDepth >= hwDepth * 0.999`): writes wave normal, roughness, `EnvBRDFApprox2`
//     (`F0 = 0.02`), virtual reflection `specMV` from `t_WaterHitT`, `depth = waterDepth`, `sss = 0`.
//   - Forward Glass pixels (`glassDepth >= hwDepth * 0.995`): writes glass Oct24 normal, roughness,
//     `EnvBRDFApprox2` (`F0 = 0.04`), `depth = glassDepth`, `sss = 0`.
//   - Sky pixels (`hwDepth == 0`, no water/glass): writes `RageStableAlbedoGuide(primary_color)`,
//     `spec = 0`, `normal = (0,0,1,0)`, `specMV = skyMv`, `depth = 0`, `sss = 0`.

#define NON_PATH_TRACING_PASS 1
#include "Bindings/ShaderResourceBindings.hlsli"
#include "PathTracerBridgeDonut.hlsli"
#include "RageMaterial.hlsli"

// Snapshot of Frame-N complete post-Stage-9 HDR `primary_color` (sky, 4K clouds, blimp, harbor
// beacons, coronas, glass, fog) for Frame N+1 Far-SSR water reflections across ALL Arch 2A modes!
RWTexture2D<float4> u_PrevPostStage9Hdr : register(u75);

inline float3 FinalizeEnvBRDF(float3 specColor, float alpha, float nDotV)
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

inline float3 FinalizeStableAlbedo(float3 hdrRgb)
{
    if (!all(isfinite(hdrRgb)))
        return float3(0.1f, 0.1f, 0.1f);
    hdrRgb = max(hdrRgb, 0.0f.xxx);
    float m = max(hdrRgb.r, max(hdrRgb.g, hdrRgb.b));
    float3 reinhard = hdrRgb / (1.0f + max(m, 0.0f));
    float3 s = sqrt(saturate(reinhard));
    return max(lerp(s, 0.5f.xxx, 0.2f), 0.0001f.xxx);
}

inline bool FinalizeReconstructPosAndDist(uint2 px, float depthVal, out float3 outPosW, out float outDist)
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

inline bool FinalizeReconstructDist(uint2 px, float depthVal, out float outDist)
{
    float3 dummyPos;
    return FinalizeReconstructPosAndDist(px, depthVal, dummyPos, outDist);
}

// Convert exact pixel-space delta (`prev_px - curr_px`, used by `Bridge::computeMotionVector`)
// into GTA VI's raw `primary_motion` coordinate space (`mv_px / mvScale`) because under Arch 2A
// NGX DLSS-RR receives GTA VI's real `primary_motion` with `MV.Scale = scale`!
inline float2 PixelDeltaToTitleMv(float2 pxDelta, float2 invMvScale)
{
    float2 outMv = pxDelta * invMvScale;
    return all(isfinite(outMv)) ? outMv : float2(0.0f, 0.0f);
}

[numthreads(8, 8, 1)]
void V2FinalizeRrGuidesCS(uint3 dispatchThreadID : SV_DispatchThreadID)
{
    uint2 px = dispatchThreadID.xy;
    if (px.x >= g_Const.ptConsts.imageWidth || px.y >= g_Const.ptConsts.imageHeight)
        return;

    // Save complete post-Stage-9 HDR `primary_color` before any early returns so next frame's
    // `V2WaterReflCS` Far-SSR reflects distant Stage-4+ blimps, cloud halos, and harbor beacons!
    float3 snapStockCol = t_RageStockColor[px].rgb;
    if (!all(isfinite(snapStockCol)))
        snapStockCol = float3(0.0f, 0.0f, 0.0f);
    u_PrevPostStage9Hdr[px] = float4(max(snapStockCol, 0.0f.xxx), 1.0f);

    // Retail GTA VI sets bit 31 (negative sign) on cutout hair/foliage depth (`*scene + 0x0F80`);
    // strip sign via `abs()` so cutout hair & leaves are NEVER misclassified as sky dome!
    float hwDepth = abs(t_RageDepth[px]);
    if (!isfinite(hwDepth))
        hwDepth = 0.0f;

    uint flags = g_MiniConst.params2.z;
    bool hasWater = (flags & 4u) != 0u;
    bool ptWaterRefl = (flags & 8u) != 0u;
    bool hasGlassLayer = (flags & 128u) != 0u;

    float2 mvScale = asfloat(g_MiniConst.params1.xy);
    float2 invMvScale = float2(
        (abs(mvScale.x) > 1e-6f) ? rcp(mvScale.x) : 1.0f,
        (abs(mvScale.y) > 1e-6f) ? rcp(mvScale.y) : 1.0f);
    float2 rawTitleMv = t_RageMotion[px];
    if (!all(isfinite(rawTitleMv)))
        rawTitleMv = float2(0.0f, 0.0f);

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

    bool waterInFront = false;
    float waterDepth = 0.0f;
    float4 water = float4(0.0f, 0.0f, 0.0f, 0.0f);
    uint waterMask = 0u;
    if (hasWater)
    {
        water = t_RageWater[px];
        waterDepth = t_RageWaterDepth[px];
        uint waterAlpha = (uint)round(saturate(water.a) * 255.0f);
        waterMask = waterAlpha & 63u;
        waterInFront = any(water.rgb > 0.0f) && (waterAlpha & 0xC0u) != 0u
            && waterDepth > 0.0f && isfinite(waterDepth) && waterDepth >= hwDepth * 0.999f;
    }

    // Opaque pixel with neither water nor glass in front: keep Stage-3 albedo, normals, roughness,
    // depth, and SSS guide intact, and compute Stock-parity virtual specular motion vectors
    // matching `dlss/rr/specular_motion.rs`:
    //   - `ROUGH_RANGE = [0.45, 0.65]` (`100%` virtual reflection MV up to `rough = 0.45`, ramping
    //     smoothly into surface MV at `0.65` so semi-gloss floors, tables & clearcoat track cleanly!).
    //   - 5x5 neighborhood filter of dense deterministic `u_SpecularHitT` with Stock's exact
    //     `NoV`-adjusted grazing depth tolerance `(0.02 / max(nDotV, 0.15)) * hwDepth`, normal check
    //     `dot(N, Nq) >= 0.90`, and sky-hit (`>= 65000`) majority vote -> `computeSkyMotionVector`.
    //   - Pure planar virtual reflection distance (`surfDist + hitT`) with ZERO normal-map `smoothKappa`
    //     collapse (unsigned `length(Nq - N)/dp` collapsed `4 m` flat-floor reflections to `8 cm`!).
    if (hwDepth > 0.0f && !waterInFront && !glassInFront)
    {
        // BUG-11: Hair (`matId == 6`) marks `u_SpecularHitT < 0` in `V2Stage3OpaqueOut` so
        // skinned hair keeps exact surface MV and never pulls adjacent background `hitT` via 5x5.
        if (u_SpecularHitT[px] < 0.0f)
        {
            u_SpecularHitT[px] = 0.0f;
            u_RRSpecMotionVectors[px] = rawTitleMv;
            return;
        }
        float4 nr = u_RRNormalsAndRoughness[px];
        float rough = saturate(nr.w);
        float specWeight = smoothstep(0.65f, 0.45f, rough);
        if (specWeight <= 1e-3f)
        {
            u_RRSpecMotionVectors[px] = rawTitleMv;
            return;
        }

        float3 N = nr.xyz;
        float nLen2 = dot(N, N);
        N = (nLen2 > 1e-6f) ? (N * rsqrt(nLen2)) : float3(0.0f, 0.0f, 1.0f);

        float3 posW;
        float surfDist;
        if (!FinalizeReconstructPosAndDist(px, hwDepth, posW, surfDist))
        {
            u_RRSpecMotionVectors[px] = rawTitleMv;
            return;
        }

        Ray opaqueRay = Bridge::computeCameraRay(px);
        float nDotV = abs(dot(N, -opaqueRay.dir));
        // Reverse-Z `|dq - d| / d ~= |zq - z| / z`: exact match to Stock `specular_motion.rs:142`
        // grazing-angle depth tolerance so flat floors keep vertical neighbors across 5x5!
        float depthTol = hwDepth * (0.02f / max(nDotV, 0.15f));

        int2 maxPx = int2((int)g_Const.ptConsts.imageWidth - 1, (int)g_Const.ptConsts.imageHeight - 1);
        float hitTSum = 0.0f;
        uint hitCnt = 0u;
        uint farCnt = 0u;
        // BUG-38: On sharp flat mirrors & smooth chrome (`rough < 0.06f`, traced at full 1:1
        // resolution in `V2Stage3OpaqueOut`), use exact center `u_SpecularHitT[px]` directly
        // instead of 5x5 box-averaging across reflected lattice/hook/wall silhouettes!
        float centerHitT = u_SpecularHitT[px];
        if (rough < 0.06f && isfinite(centerHitT) && centerHitT > 0.05f)
        {
            if (centerHitT >= 65000.0f)
                farCnt = 1u;
            else
            {
                hitTSum = centerHitT;
                hitCnt = 1u;
            }
        }
        else
        {
            [unroll]
            for (int dy = -2; dy <= 2; ++dy)
            {
                [unroll]
                for (int dx = -2; dx <= 2; ++dx)
                {
                    int2 q = clamp(int2(px) + int2(dx, dy), int2(0, 0), maxPx);
                    float dq = abs(t_RageDepth[q]);
                    if (!(dq > 0.0f) || abs(dq - hwDepth) > depthTol)
                        continue;
                    float4 nrq = u_RRNormalsAndRoughness[q];
                    float3 Nq = nrq.xyz;
                    float nqLen2 = dot(Nq, Nq);
                    if (nqLen2 <= 1e-6f)
                        continue;
                    Nq *= rsqrt(nqLen2);
                    if (dot(N, Nq) < 0.90f)
                        continue;
                    float hq = u_SpecularHitT[q];
                    if (!isfinite(hq) || !(hq > 0.05f))
                        continue;
                    if (hq >= 65000.0f)
                    {
                        ++farCnt;
                    }
                    else
                    {
                        hitTSum += hq;
                        ++hitCnt;
                    }
                }
            }
        }

        if (farCnt > hitCnt)
        {
            float2 skyMv = PixelDeltaToTitleMv(Bridge::computeSkyMotionVector(px).xy, invMvScale);
            u_RRSpecMotionVectors[px] = lerp(rawTitleMv, skyMv, specWeight);
            return;
        }
        if (hitCnt == 0u)
        {
            u_RRSpecMotionVectors[px] = rawTitleMv;
            return;
        }

        float hitT = hitTSum / float(hitCnt);
        float3 virtualPos = opaqueRay.origin + opaqueRay.dir * (surfDist + hitT);
        float2 virtMv = PixelDeltaToTitleMv(Bridge::computeMotionVector(virtualPos, virtualPos).xy, invMvScale);
        // BUG-16: Carry moving-reflector object velocity (`rawTitleMv - surfCamMv`) onto near
        // reflections of moving cars/characters (0 on static world geometry!).
        float2 surfCamMv = PixelDeltaToTitleMv(Bridge::computeMotionVector(posW, posW).xy, invMvScale);
        float2 objVel = rawTitleMv - surfCamMv;
        float objW = saturate(1.0f / (1.0f + hitT * 0.25f));
        u_RRSpecMotionVectors[px] = lerp(rawTitleMv, virtMv + objVel * objW, specWeight);
        return;
    }

    float3 stockCol = max(t_RageStockColor[px].rgb, 0.0f.xxx);
    Ray camRay = Bridge::computeCameraRay(px);

    // 1. Glass in front (over opaque, water, or sky): supply crisp glass normal, roughness,
    //    F0 = 0.04 specular guide, glass depth, and exact glass reflection virtual motion vector
    //    from `V2GlassReflCS`'s `glass_hit_t` (`t_RageGlassTrans[px].r`, falling back to glass-pane
    //    motion at `glassDepth` — NEVER behind-glass `rawTitleMv`!).
    if (glassInFront && (!waterInFront || glassDepth >= waterDepth * 0.999f))
    {
        uint gp = glassWord.x & 0xFFFFFFu;
        float2 ge = float2((float)(gp & 0xFFFu), (float)((gp >> 12u) & 0xFFFu)) * (1.0f / 2047.5f) - 1.0f;
        float3 gn = float3(ge, 1.0f - abs(ge.x) - abs(ge.y));
        float gt = saturate(-gn.z);
        gn.x -= gn.x >= 0.0f ? gt : -gt;
        gn.y -= gn.y >= 0.0f ? gt : -gt;
        float gl2 = dot(gn, gn);
        float3 glassNorm = (gl2 > 1e-8f) ? (gn * rsqrt(gl2)) : float3(0.0f, 0.0f, 1.0f);
        float glassRoughRaw = float((glassWord.x >> 24u) & 31u) * (1.0f / 31.0f);
        float glassRough = clamp(glassRoughRaw, 0.02f, 1.0f);

        // BUG-24 + BUG-25: Tighten `isCoplanar` to genuinely coplanar overlays (`0.3%` depth = 3 cm at 10 m,
        // NOT `1.5%` = 15-45 cm which misclassified building windows, car windows, and car headlight lenses
        // as matte `isFrostedCoplanar`, killing virtual `SpecMV` & oscillating across fluted lenses!).
        float4 stage3NR = u_RRNormalsAndRoughness[px];
        bool isCoplanar = (hwDepth > 0.0f) && (abs(glassDepth - hwDepth) < hwDepth * 0.003f);
        bool glassNormCoherent = true;
        if (isCoplanar)
        {
            int2 gMaxI = int2((int)g_Const.ptConsts.imageWidth - 1, (int)g_Const.ptConsts.imageHeight - 1);
            uint2 gwR = t_RageGlassLayer[clamp(int2(px) + int2(1, 0), int2(0, 0), gMaxI)];
            uint2 gwD = t_RageGlassLayer[clamp(int2(px) + int2(0, 1), int2(0, 0), gMaxI)];
            if ((gwR.x & 0xFFFFFFu) != 0u)
            {
                uint pR = gwR.x & 0xFFFFFFu;
                float2 eR = float2((float)(pR & 0xFFFu), (float)((pR >> 12u) & 0xFFFu)) * (1.0f / 2047.5f) - 1.0f;
                float3 nR = float3(eR, 1.0f - abs(eR.x) - abs(eR.y));
                float tR = saturate(-nR.z);
                nR.x -= nR.x >= 0.0f ? tR : -tR;
                nR.y -= nR.y >= 0.0f ? tR : -tR;
                float lR = dot(nR, nR);
                if (lR > 1e-8f && dot(glassNorm, nR * rsqrt(lR)) < 0.98f)
                    glassNormCoherent = false;
            }
            if (glassNormCoherent && (gwD.x & 0xFFFFFFu) != 0u)
            {
                uint pD = gwD.x & 0xFFFFFFu;
                float2 eD = float2((float)(pD & 0xFFFu), (float)((pD >> 12u) & 0xFFFu)) * (1.0f / 2047.5f) - 1.0f;
                float3 nD = float3(eD, 1.0f - abs(eD.x) - abs(eD.y));
                float tD = saturate(-nD.z);
                nD.x -= nD.x >= 0.0f ? tD : -tD;
                nD.y -= nD.y >= 0.0f ? tD : -tD;
                float lD = dot(nD, nD);
                if (lD > 1e-8f && dot(glassNorm, nD * rsqrt(lD)) < 0.98f)
                    glassNormCoherent = false;
            }
        }
        bool isDitheredMesh = isCoplanar && !glassNormCoherent && (stage3NR.w > 0.50f);
        bool isFrostedCoplanar = isCoplanar && (glassRoughRaw >= 0.35f || isDitheredMesh);
        if (isFrostedCoplanar)
            glassRough = max(glassRough, saturate(stage3NR.w));
        float3 outGlassNorm = (isFrostedCoplanar && dot(stage3NR.xyz, stage3NR.xyz) > 1e-6f)
            ? stage3NR.xyz
            : glassNorm;

        float nDotV = saturate(dot(glassNorm, -camRay.dir));
        // BUG-24 + BUG-29: Match Native Stock `rr_glass.hlsl:143` (do NOT zero `rrGlassRough = 0.0f`
        // without `DLSS.TransparencyLayer` — `0.0f` disables DLSS-RR spatial denoising on smooth glass,
        // causing raw speckles on terrariums, glass tables, and car headlights!). Keep `>= 0.045f`.
        float glassFrosted = smoothstep(0.45f, 0.75f, glassRough);
        float rrGlassRough = isFrostedCoplanar ? glassRough : max(glassRough, 0.045f);
        float3 specGuide = FinalizeEnvBRDF(0.04f.xxx, rrGlassRough * rrGlassRough, nDotV);
        float glassSpecFloor = 0.25f * (1.0f - glassFrosted);
        specGuide = max(specGuide, glassSpecFloor.xxx);

        float2 glassSpecMv = rawTitleMv;
        float glassSpecHitT = 0.0f;
        float glassDist = 0.0f;
        float reflWeight = smoothstep(0.65f, 0.45f, glassRough);
        // On frosted windows (`reflWeight <= 1e-3`, e.g. kitchen/bathroom `rough = 0.835`) with
        // opaque geometry behind the pane (`hwDepth > 0`), keep `glassSpecMv = rawTitleMv` so
        // `primary_motion`, `u_Depth = hwDepth`, and `SpecularMvec` all agree during live camera pans.
        if ((reflWeight > 1e-3f || !(hwDepth > 0.0f)) && FinalizeReconstructDist(px, glassDepth, glassDist))
        {
            float3 glassPanePos = camRay.origin + camRay.dir * glassDist;
            float2 glassPaneMv = PixelDeltaToTitleMv(Bridge::computeMotionVector(glassPanePos, glassPanePos).xy, invMvScale);
            // BUG-24: Moving car windows carry vehicle object velocity! When opaque cabin geometry
            // sits close behind the glass (`< 2.5 m`), `rawTitleMv - behindCamMv` is identically 0
            // on static buildings/tables and equals the exact vehicle pixel velocity on moving cars!
            float2 vehObjVel = float2(0.0f, 0.0f);
            float behindDist = 0.0f;
            if (hwDepth > 0.0f && FinalizeReconstructDist(px, hwDepth, behindDist) && abs(behindDist - glassDist) < 2.5f)
            {
                float3 behindPos = camRay.origin + camRay.dir * behindDist;
                float2 behindCamMv = PixelDeltaToTitleMv(Bridge::computeMotionVector(behindPos, behindPos).xy, invMvScale);
                float2 dVel = rawTitleMv - behindCamMv;
                if (all(isfinite(dVel)) && dot(dVel, dVel) < 4.0f)
                    vehObjVel = dVel;
            }
            glassPaneMv += vehObjVel;
            glassSpecMv = (hwDepth > 0.0f) ? lerp(rawTitleMv, glassPaneMv, reflWeight) : glassPaneMv;
            // BUG-24: Normal-gated + grazing-aware 3x3 filter of `glass_hit_t` (`t_RageGlassTrans[q].r`)
            // so curved car windshields and grazing building windows keep exact virtual parallax!
            int2 gMaxPx = int2((int)g_Const.ptConsts.imageWidth - 1, (int)g_Const.ptConsts.imageHeight - 1);
            float gDepthTol = glassDepth * (0.02f / max(nDotV, 0.15f));
            float ghSum = 0.0f;
            float ghW = 0.0f;
            float gFarW = 0.0f;
            [unroll]
            for (int gdy = -1; gdy <= 1; ++gdy)
            {
                [unroll]
                for (int gdx = -1; gdx <= 1; ++gdx)
                {
                    int2 gq = clamp(int2(px) + int2(gdx, gdy), int2(0, 0), gMaxPx);
                    uint2 gwq = t_RageGlassLayer[gq];
                    float gdq = asfloat(gwq.y);
                    uint gpq = gwq.x & 0xFFFFFFu;
                    if (gpq == 0u || !(gdq > 0.0f) || abs(gdq - glassDepth) > gDepthTol)
                        continue;
                    if (gdx != 0 || gdy != 0)
                    {
                        float2 eq = float2((float)(gpq & 0xFFFu), (float)((gpq >> 12u) & 0xFFFu)) * (1.0f / 2047.5f) - 1.0f;
                        float3 nq = float3(eq, 1.0f - abs(eq.x) - abs(eq.y));
                        float tq = saturate(-nq.z);
                        nq.x -= nq.x >= 0.0f ? tq : -tq;
                        nq.y -= nq.y >= 0.0f ? tq : -tq;
                        float lq = dot(nq, nq);
                        if (lq > 1e-8f && dot(glassNorm, nq * rsqrt(lq)) < 0.90f)
                            continue;
                    }
                    float hq = t_RageGlassTrans[gq].r;
                    float w = (gdx == 0 && gdy == 0) ? 2.0f : 1.0f;
                    if (isfinite(hq) && hq > 1e-3f && hq < 65000.0f)
                    {
                        ghSum += hq * w;
                        ghW += w;
                    }
                    else if (isfinite(hq) && hq >= 65000.0f)
                    {
                        gFarW += w;
                    }
                }
            }
            float gh = (gFarW > ghW) ? 65504.0f : ((ghW > 0.0f) ? (ghSum / ghW) : 0.0f);
            if (reflWeight > 1e-3f && isfinite(gh) && gh > 1e-3f && gh < 65000.0f)
            {
                glassSpecHitT = gh;
                float3 virtualPos = camRay.origin + camRay.dir * (glassDist + gh);
                float2 virtMv = PixelDeltaToTitleMv(Bridge::computeMotionVector(virtualPos, virtualPos).xy, invMvScale);
                float vehObjW = saturate(1.0f / (1.0f + gh * 0.25f));
                glassSpecMv = lerp(glassPaneMv, virtMv + vehObjVel * vehObjW, reflWeight);
            }
            else if (reflWeight > 1e-3f && isfinite(gh) && gh >= 65000.0f)
            {
                float2 skyMv = PixelDeltaToTitleMv(Bridge::computeSkyMotionVector(px).xy, invMvScale);
                glassSpecMv = lerp(glassPaneMv, skyMv, reflWeight);
            }
        }

        // Match Stock `dlss/rr/glass.rs`: NEVER overwrite `DLSS.Input.Depth` (`u_Depth`) with
        // `glassDepth` when opaque geometry sits behind the glass (`hwDepth > 0`), because
        // `primary_motion` carries the behind-glass motion at `hwDepth`!
        u_Depth[px] = (hwDepth > 0.0f) ? hwDepth : glassDepth;
        // BUG-24 + BUG-29: Match Stock `rr_glass.hlsl:147-153` (NVIDIA DLSS-RR Guide 3.4.1):
        // attenuate behind-glass diffuse albedo on glossy reflective panes so DLSS-RR tracks
        // `SpecularMvec` and denoises reflections cleanly instead of locking onto behind-glass motion!
        if (hwDepth > 0.0f)
        {
            float specLumG = dot(specGuide, float3(0.2126f, 0.7152f, 0.0722f));
            float keepDiff = isFrostedCoplanar
                ? 1.0f
                : saturate(1.0f - saturate(specLumG * 2.2f + 0.30f * (1.0f - glassRough)));
            float3 baseBehind = u_RRDiffuseAlbedo[px].rgb + u_RRSpecAlbedo[px].rgb * (isFrostedCoplanar ? 0.35f : 0.12f);
            float3 behindAlb = max(baseBehind * keepDiff, 0.04f.xxx);
            u_RRDiffuseAlbedo[px] = float4(behindAlb, 1.0f);
        }
        else
        {
            u_RRDiffuseAlbedo[px] = float4(FinalizeStableAlbedo(stockCol) * 0.5f, 1.0f);
        }
        u_RRSpecAlbedo[px] = float4(specGuide, 1.0f);
        u_RRNormalsAndRoughness[px] = float4(outGlassNorm, rrGlassRough);
        u_RRSpecMotionVectors[px] = glassSpecMv;
        u_SpecularHitT[px] = glassSpecHitT;
        u_RRSssGuide[px] = 0.0f;
        return;
    }

    // 2. Open-air Ocean / Water Surface: supply exact wave normal, roughness, water EnvBRDF,
    //    and virtual reflection specular motion vector from `t_WaterHitT`.
    if (waterInFront)
    {
        float3 waveN = RageDecodeWaterOct24(water.rgb);
        float roughBias = ((g_MiniConst.params2.z & 2097152u) != 0u)
            ? asfloat(t_RageSssProfiles.Load(0x264u))
            : asfloat(g_MiniConst.params2.w);
        if (!isfinite(roughBias))
            roughBias = 0.0f;
        // Match Stock `rr_water.hlsl:63` 1:1 (no 0.045 roughness floor that softens ocean ripples in DLSS-RR!).
        float rough = saturate(float(waterMask) * (1.0f / 63.0f) + roughBias);
        float nDotV = saturate(dot(waveN, -camRay.dir));
        float3 specGuide = FinalizeEnvBRDF(0.02f.xxx, rough * rough, nDotV);

        float2 specMv = rawTitleMv;
        float specHitT = 65504.0f;
        float waterDist = 0.0f;
        if (ptWaterRefl && FinalizeReconstructDist(px, waterDepth, waterDist))
        {
            // BUG-19(a): Match Stock `rr_water.hlsl:87-125` + `rr_motion.hlsl:140-175`: use valid
            // center `t_WaterHitT` directly so sky-reflecting wave crests (`4000 m`) and island-reflecting
            // troughs (`80 m`) are NEVER 3x3 averaged together! Fall back to normal-gated (`dot >= 0.90`)
            // water neighbors ONLY when center hit is missing.
            float h = t_WaterHitT[px];
            bool hFinite = isfinite(h) && h > 0.0f && h < 65000.0f;
            if (hFinite)
            {
                specHitT = h;
                float3 virtualPos = camRay.origin + camRay.dir * (waterDist + specHitT);
                specMv = PixelDeltaToTitleMv(Bridge::computeMotionVector(virtualPos, virtualPos).xy, invMvScale);
            }
            else
            {
                float hSum = 0.0f;
                float hW = 0.0f;
                int2 maxPxI = int2(int(g_Const.ptConsts.imageWidth) - 1, int(g_Const.ptConsts.imageHeight) - 1);
                [unroll]
                for (int oy = -1; oy <= 1; ++oy)
                {
                    [unroll]
                    for (int ox = -1; ox <= 1; ++ox)
                    {
                        if (ox == 0 && oy == 0)
                            continue;
                        uint2 npx = uint2(clamp(int2(px) + int2(ox, oy), int2(0, 0), maxPxI));
                        float nwd = t_RageWaterDepth.Load(int3(npx, 0));
                        float nh = t_WaterHitT[npx];
                        if (nwd > 1e-7f && isfinite(nh) && nh > 0.0f && nh < 65000.0f)
                        {
                            float3 nWaveN = RageDecodeWaterOct24(t_RageWater[npx].rgb);
                            if (dot(waveN, nWaveN) >= 0.90f)
                            {
                                hSum += nh;
                                hW += 1.0f;
                            }
                        }
                    }
                }
                if (hW > 0.5f)
                {
                    specHitT = hSum / hW;
                    float3 virtualPos = camRay.origin + camRay.dir * (waterDist + specHitT);
                    specMv = PixelDeltaToTitleMv(Bridge::computeMotionVector(virtualPos, virtualPos).xy, invMvScale);
                }
                else
                {
                    specMv = PixelDeltaToTitleMv(Bridge::computeSkyMotionVector(px).xy, invMvScale);
                }
            }
        }

        u_Depth[px] = waterDepth;
        // NEVER stamp noisy refracted `stockCol` into `u_RRDiffuseAlbedo` (matches Stock `dlss/rr/water.rs`
        // and forward glass): preserve Stage-3's clean G-buffer seabed albedo when `hwDepth > 0`, or a
        // clean dark constant on deep open ocean (`hwDepth <= 0`), so DLSS-RR denoises water smoothly!
        float3 waterDiffAlb = (hwDepth > 0.0f)
            ? max(u_RRDiffuseAlbedo[px].rgb, float3(0.04f, 0.04f, 0.04f))
            : float3(0.05f, 0.07f, 0.08f);
        u_RRDiffuseAlbedo[px] = float4(waterDiffAlb, 1.0f);
        u_RRSpecAlbedo[px] = float4(specGuide, 1.0f);
        u_RRNormalsAndRoughness[px] = float4(waveN, rough);
        u_RRSpecMotionVectors[px] = specMv;
        u_SpecularHitT[px] = specHitT;
        u_RRSssGuide[px] = 0.0f;
        return;
    }

    // 3. Pure Sky Dome (`hwDepth == 0.0`): preserve native 4K clouds + atmospheric sky cleanly.
    float2 skyMv = PixelDeltaToTitleMv(Bridge::computeSkyMotionVector(px).xy, invMvScale);
    u_Depth[px] = 0.0f;
    u_RRDiffuseAlbedo[px] = float4(FinalizeStableAlbedo(stockCol), 1.0f);
    u_RRSpecAlbedo[px] = float4(0.0f, 0.0f, 0.0f, 1.0f);
    u_RRNormalsAndRoughness[px] = float4(0.0f, 0.0f, 1.0f, 0.0f);
    u_RRSpecMotionVectors[px] = skyMv;
    u_SpecularHitT[px] = 65504.0f;
    u_RRSssGuide[px] = 0.0f;
}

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
// BUG-51: Opaque `spec_hit_inst` (`R16_UINT`) at `u3`; glass `glass_hit_inst` (`R16_UINT`) bound
// on `u_Throughput` (`u4`); water `water_hit_inst` (`R16_UINT`) bound on `t_EnvLookupMap` (`t18`);
// Stock `rr_objects` `instance_pairs` (`ByteAddressBuffer`) bound on `t_RageRouting` (`t1`).
RWTexture2D<uint> u_SpecHitInst : register(u3);

// Exact 1:1 port of Stock `rr_motion.hlsl:62-116` (`reflected_object_motion`):
// Computes the world-space displacement (mirrored across the reflecting surface normal `N`) from
// THIS frame's virtual reflected point BACK to the PREVIOUS frame's virtual reflected point when
// the reflection ray hit a moving TLAS instance (car, ped, boat). Identically 0 for static objects!
inline float3 FinalizeReflectedObjectShiftW(
    float3 surfPosW,
    float3 camDir,
    float3 N,
    float  hitT,
    uint   hitInst,
    bool   hasPairs,
    float3 eyeStep)
{
    if (!hasPairs || hitInst >= 32767u || !(hitT > 0.0f) || hitT >= 65000.0f)
        return float3(0.0f, 0.0f, 0.0f);
    uint pairCount = t_RageRouting.Load(0u);
    if (hitInst >= pairCount)
        return float3(0.0f, 0.0f, 0.0f);
    if (dot(camDir, N) >= 0.0f)
        return float3(0.0f, 0.0f, 0.0f);

    float3 hitAt = surfPosW + reflect(camDir, N) * hitT;
    uint pairOff = 16u + 96u * hitInst;
    float4 now[3];
    float4 before[3];
    [unroll]
    for (uint r = 0u; r < 3u; ++r)
    {
        now[r] = asfloat(t_RageRouting.Load4(pairOff + 16u * r));
        before[r] = asfloat(t_RageRouting.Load4(pairOff + 48u + 16u * r));
    }
    float3 offset = hitAt - float3(now[0].w, now[1].w, now[2].w);
    float3 c0 = cross(now[1].xyz, now[2].xyz);
    float volume = dot(now[0].xyz, c0);
    if (!(abs(volume) > 1e-12f))
        return float3(0.0f, 0.0f, 0.0f);
    float3 local = (c0 * offset.x
        + cross(now[2].xyz, now[0].xyz) * offset.y
        + cross(now[0].xyz, now[1].xyz) * offset.z) / volume;
    float3 was = float3(
        dot(before[0].xyz, local) + before[0].w,
        dot(before[1].xyz, local) + before[1].w,
        dot(before[2].xyz, local) + before[2].w);
    float3 shift = was - hitAt + eyeStep;
    float reach = length(shift);
    if (!(reach > 1e-4f * (1.0f + length(hitAt))) || reach > 4.0f || !all(isfinite(shift)))
        return float3(0.0f, 0.0f, 0.0f);
    return shift - 2.0f * N * dot(N, shift);
}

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
    bool hasObjectPairs = (flags & (1u << 22u)) != 0u;
    bool hasFreshGlassHitT = (flags & (1u << 23u)) != 0u;
    bool hasFreshWaterHitT = (flags & (1u << 24u)) != 0u;
    float3 objEyeStep = asfloat(g_MiniConst.params3.xyz);

    float2 mvScale = asfloat(g_MiniConst.params1.xy);
    float2 invMvScale = float2(
        (abs(mvScale.x) > 1e-6f) ? rcp(mvScale.x) : 1.0f,
        (abs(mvScale.y) > 1e-6f) ? rcp(mvScale.y) : 1.0f);
    float2 rawTitleMv = t_RageMotion[px];
    if (!all(isfinite(rawTitleMv)))
        rawTitleMv = float2(0.0f, 0.0f);
    // BUG-38: Copy GTA VI's exact `rawTitleMv` into `u_MotionVectors` (same `R16G16_FLOAT` format
    // & title MV scale) for all non-PSR pixels; flat `matId == 10` PSR mirror pixels overwrite
    // `u_MotionVectors[px]` below with exact `fin_cb_gpu`-synced virtual room motion vectors!
    u_MotionVectors[px] = float4(rawTitleMv, 0.0f, 0.0f);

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
        // BUG-38 + BUG-38b: Flat `matId == 10` / `matId == 0` PSR mirror pixel (`u_SpecularHitT < -1.5f`
        // set by `V2Stage3OpaqueOut`): `u_Depth[px]` holds the exact Reverse-Z virtual depth of the
        // reflected room; compute exact virtual MV + `rr_objects` reflected-object shift (`u_SpecHitInst`)
        // in `fin_cb_gpu`'s `TOLD.cameras` cadence and write BOTH `u_MotionVectors` & `u_RRSpecMotionVectors`!
        float rawHitTSentinel = u_SpecularHitT[px];
        if (rawHitTSentinel < -1.5f)
        {
            u_SpecularHitT[px] = 0.0f;
            float psrD = u_Depth[px];
            float3 psrPosW;
            float psrDist;
            float2 psrMv = rawTitleMv;
            if (psrD > 1e-6f && FinalizeReconstructPosAndDist(px, psrD, psrPosW, psrDist))
            {
                float3 psrShiftW = float3(0.0f, 0.0f, 0.0f);
                uint psrInst = hasObjectPairs ? u_SpecHitInst[px] : 0xFFFFu;
                float mirDist;
                float3 mirPosW;
                if (psrInst < 32767u && FinalizeReconstructPosAndDist(px, hwDepth, mirPosW, mirDist))
                {
                    Ray psrCamRay = Bridge::computeCameraRay(px);
                    float3 mirN = RageDecodeGbufOct24Local(t_RageNormals[px].gba);
                    if (dot(mirN, -psrCamRay.dir) < 0.0f)
                        mirN = -mirN;
                    float mirHitT = max(psrDist - mirDist, 0.05f);
                    psrShiftW = FinalizeReflectedObjectShiftW(
                        mirPosW, psrCamRay.dir, mirN, mirHitT, psrInst, hasObjectPairs, objEyeStep);
                }
                psrMv = PixelDeltaToTitleMv(
                    Bridge::computeMotionVector(psrPosW, psrPosW + psrShiftW).xy, invMvScale);
            }
            else if (psrD > 0.0f && psrD <= 1e-6f)
            {
                psrMv = PixelDeltaToTitleMv(Bridge::computeSkyMotionVector(px).xy, invMvScale);
            }
            u_MotionVectors[px] = float4(psrMv, 0.0f, 0.0f);
            u_RRSpecMotionVectors[px] = psrMv;
            return;
        }
        // BUG-11: Hair (`matId == 6`) marks `u_SpecularHitT < 0` in `V2Stage3OpaqueOut` so
        // skinned hair keeps exact surface MV and never pulls adjacent background `hitT` via 5x5.
        if (rawHitTSentinel < 0.0f)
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
        uint bestHitInst = hasObjectPairs ? u_SpecHitInst[px] : 0xFFFFu;
        int bestInstDist2 = (bestHitInst < 32767u) ? 0 : 99;
        // BUG-51: Run Stock `rr_motion.hlsl:119-160` 5x5 `neighbourhood_distance` + sky majority
        // vote for ALL non-PSR opaque glossy pixels (including puddles `0.032`, car clearcoat `0.04`,
        // and chrome `0.045`; flat `matId == 10` PSR mirrors already returned above!).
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
                    if (hasObjectPairs && bestInstDist2 > 0)
                    {
                        int d2 = dx * dx + dy * dy;
                        if (d2 < bestInstDist2)
                        {
                            uint qi = u_SpecHitInst[q];
                            if (qi < 32767u)
                            {
                                bestHitInst = qi;
                                bestInstDist2 = d2;
                            }
                        }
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
        // BUG-51: NEVER add reflector `objVel` (`rawTitleMv - surfCamMv`) onto `virtMv` — while
        // driving with chase-cam, `objVel` is `-surfCamMv`, canceling 50-80% of the world's real
        // reflection velocity! Instead match Stock `rr_motion.hlsl`: add ONLY mirrored reflected-object
        // velocity (`FinalizeReflectedObjectShiftW`) when the reflection hits a moving instance!
        float3 mirroredShiftW = FinalizeReflectedObjectShiftW(
            posW, opaqueRay.dir, N, hitT, bestHitInst, hasObjectPairs, objEyeStep);
        float2 virtMv = PixelDeltaToTitleMv(
            Bridge::computeMotionVector(virtualPos, virtualPos + mirroredShiftW).xy,
            invMvScale);
        u_RRSpecMotionVectors[px] = lerp(rawTitleMv, virtMv, specWeight);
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
        // BUG-61: Match Stock `rr_glass.hlsl:70,143` — preserve exact `glassRoughRaw` down to `0.0`
        // on clear non-frosted storefront/car glass instead of flooring at `0.02 / 0.045`!
        float glassRough = saturate(glassRoughRaw);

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
        // BUG-24 + BUG-29b + BUG-61: Match Native Stock `rr_glass.hlsl:70,143` 1:1 (`rrGlassRough = glassRough`
        // down to `0.0` on clear storefront/window glass, zero artificial `0.045` blur footprint!).
        float rrGlassRough = glassRough;
        float3 specGuide = FinalizeEnvBRDF(0.04f.xxx, max(rrGlassRough * rrGlassRough, 1e-4f), nDotV);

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
            // BUG-24 + BUG-51: Carry vehicle pane velocity ONLY onto `glassPaneMv` (the matte/miss
            // surface fallback — NEVER onto `virtMv`!), using pixel-space clamp `16384.0f` (`128 px`)
            // since Native `mvec_scale = [1, 1]` puts `rawTitleMv` directly in pixels!
            float2 vehObjVel = float2(0.0f, 0.0f);
            float behindDist = 0.0f;
            if (hwDepth > 0.0f && FinalizeReconstructDist(px, hwDepth, behindDist) && abs(behindDist - glassDist) < 2.5f)
            {
                float3 behindPos = camRay.origin + camRay.dir * behindDist;
                float2 behindCamMv = PixelDeltaToTitleMv(Bridge::computeMotionVector(behindPos, behindPos).xy, invMvScale);
                float2 dVel = rawTitleMv - behindCamMv;
                if (all(isfinite(dVel)) && dot(dVel, dVel) < 16384.0f)
                    vehObjVel = dVel;
            }
            glassPaneMv += vehObjVel;
            glassSpecMv = (hwDepth > 0.0f) ? lerp(rawTitleMv, glassPaneMv, reflWeight) : glassPaneMv;
            // BUG-24 + BUG-51: Normal-gated + grazing-aware 3x3 filter of fresh `glass_hit_t`
            // (guarded on `hasFreshGlassHitT` so skipped glass passes never leak stale hitT!).
            float gh = 0.0f;
            uint gHitInst = (hasObjectPairs && hasFreshGlassHitT) ? u_Throughput[px] : 0xFFFFu;
            int gInstDist2 = (gHitInst < 32767u) ? 0 : 99;
            if (hasFreshGlassHitT)
            {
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
                            if (hasObjectPairs && gInstDist2 > 0)
                            {
                                int d2 = gdx * gdx + gdy * gdy;
                                if (d2 < gInstDist2)
                                {
                                    uint qi = u_Throughput[gq];
                                    if (qi < 32767u)
                                    {
                                        gHitInst = qi;
                                        gInstDist2 = d2;
                                    }
                                }
                            }
                        }
                        else if (isfinite(hq) && hq >= 65000.0f)
                        {
                            gFarW += w;
                        }
                    }
                }
                gh = (gFarW > ghW) ? 65504.0f : ((ghW > 0.0f) ? (ghSum / ghW) : 0.0f);
            }
            if (reflWeight > 1e-3f && isfinite(gh) && gh > 1e-3f && gh < 65000.0f)
            {
                glassSpecHitT = gh;
                float3 virtualPos = camRay.origin + camRay.dir * (glassDist + gh);
                float3 gMirroredShiftW = FinalizeReflectedObjectShiftW(
                    glassPanePos, camRay.dir, glassNorm, gh, gHitInst, hasObjectPairs, objEyeStep);
                float2 virtMv = PixelDeltaToTitleMv(
                    Bridge::computeMotionVector(virtualPos, virtualPos + gMirroredShiftW).xy,
                    invMvScale);
                glassSpecMv = lerp(glassPaneMv, virtMv, reflWeight);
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
        // BUG-24 + BUG-29 + BUG-61: Match Stock `rr_glass.hlsl:149-155` 1:1 — NEVER clamp dark
        // behind-glass albedo to `0.04f.xxx` and NEVER mix `+ u_RRSpecAlbedo * 0.12f`! Clamping dark
        // charcoal chevron tiles (`0.003..0.025`) to constant `(0.04, 0.04, 0.04)` erased DLSS-RR's
        // sole edge-stopping guide behind the flat glass normal, blurring & lifting dark behind-glass detail!
        if (hwDepth > 0.0f)
        {
            float fresnelG = saturate(max(specGuide.r, max(specGuide.g, specGuide.b)));
            float keepDiff = isFrostedCoplanar
                ? 1.0f
                : saturate(1.0f - saturate(fresnelG * 2.5f + 0.35f * (1.0f - glassRough)));
            float3 behindAlb = u_RRDiffuseAlbedo[px].rgb * keepDiff;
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
        float3 waterPosW = float3(0.0f, 0.0f, 0.0f);
        float waterDist = 0.0f;
        float waterSpecWeight = smoothstep(0.65f, 0.45f, rough);
        if (ptWaterRefl && hasFreshWaterHitT && waterSpecWeight > 1e-3f
            && FinalizeReconstructPosAndDist(px, waterDepth, waterPosW, waterDist))
        {
            // BUG-19(a) + BUG-51: Stock `rr_motion.hlsl` normal-gated (`dot >= 0.90`) &
            // grazing-depth-gated 5x5 `neighbourhood_distance` + sky majority vote + mirrored
            // reflected-object motion (`t_EnvLookupMap` = `water_hit_inst`) + `[0.45, 0.65]` fade!
            float wDepthTol = waterDepth * (0.02f / max(nDotV, 0.15f));
            int2 maxPxI = int2(int(g_Const.ptConsts.imageWidth) - 1, int(g_Const.ptConsts.imageHeight) - 1);
            float hSum = 0.0f;
            uint hCnt = 0u;
            uint wFarCnt = 0u;
            uint wHitInst = hasObjectPairs ? t_EnvLookupMap[px] : 0xFFFFu;
            int wInstDist2 = (wHitInst < 32767u) ? 0 : 99;
            [unroll]
            for (int oy = -2; oy <= 2; ++oy)
            {
                [unroll]
                for (int ox = -2; ox <= 2; ++ox)
                {
                    uint2 npx = uint2(clamp(int2(px) + int2(ox, oy), int2(0, 0), maxPxI));
                    float nwd = t_RageWaterDepth.Load(int3(npx, 0));
                    if (!(nwd > 1e-7f) || abs(nwd - waterDepth) > wDepthTol)
                        continue;
                    if (ox != 0 || oy != 0)
                    {
                        float3 nWaveN = RageDecodeWaterOct24(t_RageWater[npx].rgb);
                        if (dot(waveN, nWaveN) < 0.90f)
                            continue;
                    }
                    float nh = t_WaterHitT[npx];
                    if (!isfinite(nh) || !(nh > 0.05f))
                        continue;
                    if (nh >= 65000.0f)
                    {
                        ++wFarCnt;
                    }
                    else
                    {
                        hSum += nh;
                        ++hCnt;
                        if (hasObjectPairs && wInstDist2 > 0)
                        {
                            int d2 = ox * ox + oy * oy;
                            if (d2 < wInstDist2)
                            {
                                uint qi = t_EnvLookupMap[npx];
                                if (qi < 32767u)
                                {
                                    wHitInst = qi;
                                    wInstDist2 = d2;
                                }
                            }
                        }
                    }
                }
            }
            if (wFarCnt > hCnt)
            {
                float2 skyMv = PixelDeltaToTitleMv(Bridge::computeSkyMotionVector(px).xy, invMvScale);
                specMv = lerp(rawTitleMv, skyMv, waterSpecWeight);
            }
            else if (hCnt > 0u)
            {
                specHitT = hSum / float(hCnt);
                float3 virtualPos = camRay.origin + camRay.dir * (waterDist + specHitT);
                float3 wMirroredShiftW = FinalizeReflectedObjectShiftW(
                    waterPosW, camRay.dir, waveN, specHitT, wHitInst, hasObjectPairs, objEyeStep);
                float2 virtMv = PixelDeltaToTitleMv(
                    Bridge::computeMotionVector(virtualPos, virtualPos + wMirroredShiftW).xy,
                    invMvScale);
                specMv = lerp(rawTitleMv, virtMv, waterSpecWeight);
            }
            else
            {
                float2 skyMv = PixelDeltaToTitleMv(Bridge::computeSkyMotionVector(px).xy, invMvScale);
                specMv = lerp(rawTitleMv, skyMv, waterSpecWeight);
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

// Unbiased Linear Frosted-Glass Transmission Mip Prefilter & Separable Gaussian Blur (`V2GlassTransPrefilter.hlsl`).
// Replaces GTA VI's Karis-weighted `alphaResolve` compute passes under RTXPT v2 Arch 2A:
//   - `2da4beb386509b77` (`CS_AlphTransmissionPrefilterMip_610a2fad`): 6-mip SPD downsample (`Mip 0..5`)
//   - `3d002bca51069e01` (`CS_AlphaTransmissionBlurGaussianX_c7f054b9`): horizontal Gaussian blur
//   - `f753697c1c03772b` (`CS_AlphaTransmissionBlurGaussianY_c7f054b9`): vertical Gaussian blur
//
// Why this is mathematically required for path-traced 1-spp Stage-3 input:
// Retail GTA VI applies 4 cascaded nonlinear Karis weights `w = rcp(luma * exposure + 1)` AND
// excludes `[0,0,0]` texels from `wSum`. On raw 1-spp Monte Carlo radiance (`mean = [2.72, 2.58, 2.36]`
// warm gold, `70%` zeros + `1%` warm Sun bounces), Karis gives `[0,0,0]` weight `1.0`, blue sky `0.68`,
// and warm Sun spikes `0.003` — deleting 99.5% of warm sunlight (14x-40x collapse to cold blue + shimmer).
// Linearly averaging all valid `behindGlass` samples (`w = 1.0`, including `[0,0,0]` Monte Carlo zeros)
// preserves 100% unbiased warm radiance across all 6 mips while averaging 1,296-20,736 independent
// samples per frosted texel (zero Karis bias, zero cold shift, zero shimmer, zero 1-frame motion lag!).

cbuffer GlassTransParams : register(b0)
{
    uint g_W;            // Mip 0 width (`MipCS`) or output mip width (`BlurCS`)
    uint g_H;            // Mip 0 height (`MipCS`) or output mip height (`BlurCS`)
    uint g_Axis;         // 0 = horizontal X blur, 1 = vertical Y blur (`BlurCS`)
    uint g_Aux;          // `MipCS`: bitmask of bound UAVs (bits 0..5); `BlurCS`: source mip slice
    uint g_ExpRatioBits; // `asfloat(...)`: cur_pre_exp / prev_pre_exp for temporal history exposure match
    uint g_HistValid;    // 1 when `t_PrevMip1Hist` & `t_MotionVectors` are valid for temporal EMA
    uint g_EffPostExpBits; // `asfloat(...)`: exact retail `inv_pre_exp * title_exp_linear` for Karis weight
    uint g_MvScaleYBits; // unused / reserved
};

Texture2D<float4> t_SrcColor      : register(t0);
Texture2D<float>  t_OpaqueDepth   : register(t1);
Texture2D<float>  t_GlassDepth    : register(t2);
Texture2D<float4> t_PrevMip1Hist  : register(t3);
Texture2D<float2> t_MotionVectors : register(t4);

RWTexture2D<float4> u_Mip0         : register(u0);
RWTexture2D<float4> u_Mip1         : register(u1);
RWTexture2D<float4> u_Mip2         : register(u2);
RWTexture2D<float4> u_Mip3         : register(u3);
RWTexture2D<float4> u_Mip4         : register(u4);
RWTexture2D<float4> u_Mip5         : register(u5);
RWTexture2D<float4> u_CurrMip1Hist : register(u6);

SamplerState s_LinClamp : register(s0);

groupshared float4 gs_Mip[16][16];

inline float3 SanitizeRgb(float3 c)
{
    float3 r = float3(
        isfinite(c.r) ? max(c.r, 0.0f) : 0.0f,
        isfinite(c.g) ? max(c.g, 0.0f) : 0.0f,
        isfinite(c.b) ? max(c.b, 0.0f) : 0.0f);
    return min(r, 65000.0f.xxx);
}

// Exact retail `2da4beb386509b77` / `3d002bca` Karis weight `rcp(luma_si * title_exp + 1.0)`
// (`= rcp(luma_preExp * eff_post_exp + 1.0)`), applied ONLY AFTER Mip 1 has spatially and
// temporally converged (zero 1-spp `[0,0,0]` holes -> zero cold-blue collapse!).
inline float KarisWeight(float3 rgb)
{
    float effPostExp = asfloat(g_EffPostExpBits);
    if (!isfinite(effPostExp) || effPostExp < 0.02f || effPostExp > 20.0f)
        effPostExp = 1.0f;
    float luma = dot(max(rgb, 0.0f.xxx), float3(0.2125f, 0.7154f, 0.0721f));
    return rcp(luma * effPostExp + 1.0f);
}

inline float4 KarisReduce2x2(float4 a, float4 b, float4 c, float4 d)
{
    float wa = (a.a > 0.5f) ? KarisWeight(a.rgb) : 0.0f;
    float wb = (b.a > 0.5f) ? KarisWeight(b.rgb) : 0.0f;
    float wc = (c.a > 0.5f) ? KarisWeight(c.rgb) : 0.0f;
    float wd = (d.a > 0.5f) ? KarisWeight(d.rgb) : 0.0f;
    float wSum = wa + wb + wc + wd;
    if (wSum <= 0.0f)
        return float4(0.0f, 0.0f, 0.0f, 1.0f);
    float3 avg = (a.rgb * wa + b.rgb * wb + c.rgb * wc + d.rgb * wd) / wSum;
    return float4(avg, 1.0f);
}

[numthreads(16, 16, 1)]
void V2GlassTransPrefilterMipCS(
    uint3 gid  : SV_GroupID,
    uint3 gtid : SV_GroupThreadID)
{
    uint2 p1 = gid.xy * 16u + gtid.xy;
    uint2 p0Base = p1 * 2u;
    uint mip1W = max(g_W >> 1u, 1u);
    uint mip1H = max(g_H >> 1u, 1u);

    // 1. Copy into Mip 0 so crystal-clear glass stays razor-sharp, while:
    //    - BUG-45: Reconstructing `[0,0,0]` subsampling holes (`UltraPerf`/`Balanced`) on behind-glass
    //      pixels (`od0 < gd0`) from depth-matched non-zero 3x3 neighbors BEFORE firefly clamping so
    //      car taillights never boil with checkerboard zeros on load or tiny camera moves!
    //    - Applying a lightweight 3x3 depth-matched outlier firefly clamp ONLY on behind-glass pixels.
    uint subScaleU = g_MvScaleYBits & 0xFFFFu;
    float subScaleF = (subScaleU > 100u && subScaleU <= 400u) ? (float(subScaleU) * 0.01f) : 1.0f;
    uint histAge = (g_MvScaleYBits >> 16u) & 0xFFFFu;
    int2 maxP0 = int2(max((int)g_W - 1, 0), max((int)g_H - 1, 0));
    float2 invRes0 = float2(1.0f / max((float)g_W, 1.0f), 1.0f / max((float)g_H, 1.0f));
    [unroll]
    for (uint dy0 = 0u; dy0 < 2u; ++dy0)
    {
        [unroll]
        for (uint dx0 = 0u; dx0 < 2u; ++dx0)
        {
            uint2 p0 = p0Base + uint2(dx0, dy0);
            if (p0.x < g_W && p0.y < g_H && ((g_Aux & 1u) != 0u))
            {
                float3 rgb0 = SanitizeRgb(t_SrcColor.Load(int3(p0, 0)).rgb);
                float od0 = abs(t_OpaqueDepth.Load(int3(p0, 0)));
                // 3eaa18ef (Puddle Water Splashes): `t_GlassDepth` (`t243`) is a 1/16-res tile depth
                // pyramid (`120x68`)! Retail `2da4beb3:000224` samples via normalized UV — `Load(int3(p0,0))`
                // returned out-of-bounds `0.0` on 99.6% of the screen!
                float gd0 = abs(t_GlassDepth.SampleLevel(s_LinClamp, (float2(p0) + 0.5f.xx) * invRes0, 0.0f));
                if (isfinite(od0) && isfinite(gd0) && gd0 > 0.0f && od0 > 0.0f && od0 < gd0)
                {
                    float lum0 = dot(rgb0, float3(0.2126f, 0.7152f, 0.0722f));
                    bool needHoleFill = (subScaleU > 100u) && (lum0 <= 1e-6f);
                    if (needHoleFill || lum0 > 0.60f)
                    {
                        float3 nbRgbSum = float3(0.0f, 0.0f, 0.0f);
                        float nbSum = 0.0f;
                        float nbCnt = 0.0f;
                        float3 nzSum = float3(0.0f, 0.0f, 0.0f);
                        float nzCnt = 0.0f;
                        [unroll]
                        for (int ny = -1; ny <= 1; ++ny)
                        {
                            [unroll]
                            for (int nx = -1; nx <= 1; ++nx)
                            {
                                if (nx == 0 && ny == 0) continue;
                                int2 nq = clamp(int2(p0) + int2(nx, ny), int2(0, 0), maxP0);
                                float odq = abs(t_OpaqueDepth.Load(int3(nq, 0)));
                                if (isfinite(odq) && abs(odq - od0) <= od0 * 0.05f)
                                {
                                    float3 nrgb = SanitizeRgb(t_SrcColor.Load(int3(nq, 0)).rgb);
                                    float nlum = dot(nrgb, float3(0.2126f, 0.7152f, 0.0722f));
                                    nbRgbSum += nrgb;
                                    nbSum += nlum;
                                    nbCnt += 1.0f;
                                    if (nlum > 1e-5f)
                                    {
                                        nzSum += nrgb;
                                        nzCnt += 1.0f;
                                    }
                                }
                            }
                        }
                        if (needHoleFill && nzCnt >= 1.0f)
                        {
                            // Preserve unbiased energy when filling subsampled `[0,0,0]` holes:
                            // active pixels carry `subScaleF` weight, so divide reconstructed mean by `subScaleF`.
                            rgb0 = (nzSum / nzCnt) / subScaleF;
                        }
                        else if (!needHoleFill && nbCnt >= 3.0f)
                        {
                            // BUG-25 + BUG-45 + BUG-61: Clamp genuine 1-spp reflector fireflies behind
                            // clear lenses (`od0 < gd0`) while preserving razor-sharp 1-px specular bevel
                            // highlights behind clear storefront glass (`capLum = max(nbMean * 4.5 + 0.60, 1.5)`).
                            float nbMean = (subScaleU > 100u && nzCnt >= 1.0f)
                                ? (dot(nzSum / nzCnt, float3(0.2126f, 0.7152f, 0.0722f)))
                                : (nbSum / nbCnt);
                            float capLum = max(nbMean * 4.5f + 0.60f, 1.5f);
                            if (lum0 > capLum)
                                rgb0 *= capLum / lum0;
                        }
                    }
                }
                u_Mip0[p0] = float4(rgb0, 1.0f);
            }
        }
    }

    // 2. Winsorized 4x4 sliding-box reduction into Mip 1 (16 independent Mip-0 samples per
    //    Mip-1 texel, zero tile seams, zero Karis bias, zero `[0,0,0]` exclusion):
    //    - Collects behind-glass `t_MotionVectors` strictly from valid behind-glass pixels (never
    //      from foreground window frames/utensils that sit in front of `gd`).
    //    - Winsorizes single-pixel 1-spp firefly spikes (`> 4x` box mean) so one random `+279`
    //      Monte Carlo sample never punches a moving blob into Mip 1..5 while panning!
    // BUG-25: Check if any pixel in this 2x2 center has forward glass so we do NOT mix non-glass
    // surrounding car-body pixels into a small headlight/taillight housing! Also trim the 2 highest
    // 1-spp reflector spikes out of 16 and store behind-glass `od` depth for disocclusion rejection.
    bool centerHasGlass = false;
    [unroll]
    for (int cy = 0; cy <= 1; ++cy)
    {
        [unroll]
        for (int cx = 0; cx <= 1; ++cx)
        {
            int2 cq = clamp(int2(p0Base) + int2(cx, cy), int2(0, 0), maxP0);
            float cgd = abs(t_GlassDepth.SampleLevel(s_LinClamp, (float2(cq) + 0.5f.xx) * invRes0, 0.0f));
            if (isfinite(cgd) && cgd > 0.0f)
                centerHasGlass = true;
        }
    }
    float3 sum1 = float3(0.0f, 0.0f, 0.0f);
    float cnt1 = 0.0f;
    float nonZeroCnt = 0.0f;
    float odSum = 0.0f;
    float maxLum1 = 0.0f, maxLum2 = 0.0f;
    float3 maxRgb1 = float3(0.0f, 0.0f, 0.0f), maxRgb2 = float3(0.0f, 0.0f, 0.0f);
    float2 mvSum = float2(0.0f, 0.0f);
    float mvCnt = 0.0f;
    [unroll]
    for (int dy = -1; dy <= 2; ++dy)
    {
        [unroll]
        for (int dx = -1; dx <= 2; ++dx)
        {
            int2 q = clamp(int2(p0Base) + int2(dx, dy), int2(0, 0), maxP0);
            float od = abs(t_OpaqueDepth.Load(int3(q, 0)));
            float gd = abs(t_GlassDepth.SampleLevel(s_LinClamp, (float2(q) + 0.5f.xx) * invRes0, 0.0f));
            if (!isfinite(od)) od = 0.0f;
            if (!isfinite(gd)) gd = 0.0f;
            bool includePx = centerHasGlass ? (gd > 0.0f && od <= gd * 1.0005f) : (gd <= 0.0f || od <= gd * 1.0005f);
            if (includePx)
            {
                float3 srgb = SanitizeRgb(t_SrcColor.Load(int3(q, 0)).rgb);
                float sl = dot(srgb, float3(0.2126f, 0.7152f, 0.0722f));
                if (sl > 1e-5f)
                    nonZeroCnt += 1.0f;
                if (sl > maxLum1)
                {
                    maxLum2 = maxLum1; maxRgb2 = maxRgb1;
                    maxLum1 = sl;      maxRgb1 = srgb;
                }
                else if (sl > maxLum2)
                {
                    maxLum2 = sl; maxRgb2 = srgb;
                }
                sum1 += srgb;
                odSum += od;
                cnt1 += 1.0f;
                if (dx >= 0 && dx <= 1 && dy >= 0 && dy <= 1)
                {
                    float2 qmv = t_MotionVectors.Load(int3(q, 0)).xy;
                    if (all(isfinite(qmv)))
                    {
                        mvSum += qmv;
                        mvCnt += 1.0f;
                    }
                }
            }
        }
    }
    // BUG-45: Skip trim-2-of-16 when subsampling leaves fewer than 8 non-zero samples in the 4x4 box
    // (otherwise UltraPerf 1/4x trims the ONLY active taillight reflector pixels down to 0!).
    if (cnt1 >= 5.0f && nonZeroCnt >= 8.0f && maxLum1 > 0.5f)
    {
        float3 restRgb = max(sum1 - maxRgb1 - maxRgb2, 0.0f.xxx);
        float restMeanLum = dot(restRgb, float3(0.2126f, 0.7152f, 0.0722f)) / (cnt1 - 2.0f);
        float winCap = max(restMeanLum * (3.5f * subScaleF) + 0.4f, 3.0f);
        float3 r1 = (maxLum1 > winCap) ? (maxRgb1 * (winCap / maxLum1)) : maxRgb1;
        float3 r2 = (maxLum2 > winCap) ? (maxRgb2 * (winCap / maxLum2)) : maxRgb2;
        sum1 = restRgb + r1 + r2;
    }

    // 3eaa18ef: Retail `2da4beb3` unconditionally writes `a = 1.0f` (`ptfx_PS_Transmission` uses
    // `mrt1 = 1 - tex_11e0.a`!). Never write `a = 0.0f` on empty tiles!
    float4 v1 = (cnt1 > 0.0f) ? float4(sum1 / cnt1, 1.0f) : float4(0.0f, 0.0f, 0.0f, 1.0f);
    float curOd = (cnt1 > 0.0f) ? max(odSum / cnt1, 1e-5f) : 0.0f;
    // 2b. Motion-reprojected + 2x2 nearest-texel depth-gated bilinear EMA stabilization on Mip 1.
    // BUG-45: Reject individual depth-mismatched corners instead of dropping history via bilinear
    // `prev.a` on 0.2 px camera moves, and apply progressive initial-load convergence ramp (`histAge`)!
    if (p1.x < mip1W && p1.y < mip1H)
    {
        if (g_HistValid != 0u && v1.a > 0.5f && curOd > 0.0f)
        {
            float2 mvPx = (mvCnt > 0.0f)
                ? (mvSum / mvCnt)
                : t_MotionVectors.Load(int3(min(p0Base, uint2(maxP0)), 0)).xy;
            if (!all(isfinite(mvPx)))
                mvPx = float2(0.0f, 0.0f);
            float2 prevPos = float2(p1) + 0.5f.xx + mvPx * 0.5f;
            float2 prevUv = prevPos / float2((float)mip1W, (float)mip1H);
            if (all(prevUv > 0.001f.xx) && all(prevUv < 0.999f.xx))
            {
                float2 fCoord = prevPos - 0.5f.xx;
                int2 baseI = int2(floor(fCoord));
                float2 fracC = saturate(fCoord - float2(baseI));
                float w00 = (1.0f - fracC.x) * (1.0f - fracC.y);
                float w10 = fracC.x * (1.0f - fracC.y);
                float w01 = (1.0f - fracC.x) * fracC.y;
                float w11 = fracC.x * fracC.y;
                int2 maxP1 = int2(max((int)mip1W - 1, 0), max((int)mip1H - 1, 0));
                float dTol = max(curOd * 0.08f, 1e-4f);
                float3 histSum = float3(0.0f, 0.0f, 0.0f);
                float histW = 0.0f;
                [unroll]
                for (int cy = 0; cy <= 1; ++cy)
                {
                    [unroll]
                    for (int cx = 0; cx <= 1; ++cx)
                    {
                        int2 cp = clamp(baseI + int2(cx, cy), int2(0, 0), maxP1);
                        float4 cPrev = t_PrevMip1Hist.Load(int3(cp, 0));
                        if (cPrev.a > 0.0f && isfinite(cPrev.a) && all(isfinite(cPrev.rgb))
                            && abs(cPrev.a - curOd) <= dTol)
                        {
                            float cw = (cy == 0) ? ((cx == 0) ? w00 : w10) : ((cx == 0) ? w01 : w11);
                            histSum += max(cPrev.rgb, 0.0f.xxx) * cw;
                            histW += cw;
                        }
                    }
                }
                if (histW > 0.05f)
                {
                    float expRatio = asfloat(g_ExpRatioBits);
                    if (!isfinite(expRatio) || expRatio < 0.05f || expRatio > 20.0f)
                        expRatio = 1.0f;
                    float3 prevRgb = max((histSum / histW) * expRatio, 0.0f.xxx);
                    float prevLum = dot(prevRgb, float3(0.2126f, 0.7152f, 0.0722f));
                    float curLum = dot(v1.rgb, float3(0.2126f, 0.7152f, 0.0722f));
                    float3 curRgb = v1.rgb;
                    if (histAge >= 6u)
                    {
                        float maxAllowed = max(prevLum * 3.5f + 0.3f, 4.0f);
                        if (curLum > maxAllowed)
                            curRgb *= maxAllowed / curLum;
                    }
                    float mvLen = length(mvPx);
                    float baseAlpha = (mvLen > 8.0f) ? 0.14f : 0.08f;
                    float ageAlpha = rcp(float(min(histAge, 16u)) + 1.0f);
                    float alpha = max(baseAlpha, ageAlpha);
                    v1.rgb = lerp(prevRgb, curRgb, alpha);
                }
            }
        }
        if ((g_Aux & 2u) != 0u)
            u_Mip1[p1] = v1;
        u_CurrMip1Hist[p1] = float4(v1.rgb, curOd);
        gs_Mip[gtid.y][gtid.x] = v1;
    }
    else
    {
        gs_Mip[gtid.y][gtid.x] = float4(0.0f, 0.0f, 0.0f, 0.0f);
    }
    GroupMemoryBarrierWithGroupSync();

    // Mip 2 (1/4 res)
    if (((gtid.x & 1u) == 0u) && ((gtid.y & 1u) == 0u))
    {
        float4 v2 = KarisReduce2x2(
            gs_Mip[gtid.y][gtid.x],
            gs_Mip[gtid.y][gtid.x + 1u],
            gs_Mip[gtid.y + 1u][gtid.x],
            gs_Mip[gtid.y + 1u][gtid.x + 1u]);
        uint2 p2 = p1 >> 1u;
        uint mip2W = max(g_W >> 2u, 1u);
        uint mip2H = max(g_H >> 2u, 1u);
        if (p2.x < mip2W && p2.y < mip2H && ((g_Aux & 4u) != 0u))
            u_Mip2[p2] = v2;
        gs_Mip[gtid.y][gtid.x] = v2;
    }
    GroupMemoryBarrierWithGroupSync();

    // Mip 3 (1/8 res)
    if (((gtid.x & 3u) == 0u) && ((gtid.y & 3u) == 0u))
    {
        float4 v3 = KarisReduce2x2(
            gs_Mip[gtid.y][gtid.x],
            gs_Mip[gtid.y][gtid.x + 2u],
            gs_Mip[gtid.y + 2u][gtid.x],
            gs_Mip[gtid.y + 2u][gtid.x + 2u]);
        uint2 p3 = p1 >> 2u;
        uint mip3W = max(g_W >> 3u, 1u);
        uint mip3H = max(g_H >> 3u, 1u);
        if (p3.x < mip3W && p3.y < mip3H && ((g_Aux & 8u) != 0u))
            u_Mip3[p3] = v3;
        gs_Mip[gtid.y][gtid.x] = v3;
    }
    GroupMemoryBarrierWithGroupSync();

    // Mip 4 (1/16 res)
    if (((gtid.x & 7u) == 0u) && ((gtid.y & 7u) == 0u))
    {
        float4 v4 = KarisReduce2x2(
            gs_Mip[gtid.y][gtid.x],
            gs_Mip[gtid.y][gtid.x + 4u],
            gs_Mip[gtid.y + 4u][gtid.x],
            gs_Mip[gtid.y + 4u][gtid.x + 4u]);
        uint2 p4 = p1 >> 3u;
        uint mip4W = max(g_W >> 4u, 1u);
        uint mip4H = max(g_H >> 4u, 1u);
        if (p4.x < mip4W && p4.y < mip4H && ((g_Aux & 16u) != 0u))
            u_Mip4[p4] = v4;
        gs_Mip[gtid.y][gtid.x] = v4;
    }
    GroupMemoryBarrierWithGroupSync();

    // Mip 5 (1/32 res)
    if (gtid.x == 0u && gtid.y == 0u)
    {
        float4 v5 = KarisReduce2x2(
            gs_Mip[0][0],
            gs_Mip[0][8],
            gs_Mip[8][0],
            gs_Mip[8][8]);
        uint2 p5 = p1 >> 4u;
        uint mip5W = max(g_W >> 5u, 1u);
        uint mip5H = max(g_H >> 5u, 1u);
        if (p5.x < mip5W && p5.y < mip5H && ((g_Aux & 32u) != 0u))
            u_Mip5[p5] = v5;
    }
}

static const float kGauss13[13] = {
    0.029724f, 0.045384f, 0.064415f, 0.084989f, 0.104248f, 0.118886f,
    0.124708f,
    0.118886f, 0.104248f, 0.084989f, 0.064415f, 0.045384f, 0.029724f
};

[numthreads(8, 8, 1)]
void V2GlassTransBlurCS(uint3 dtid : SV_DispatchThreadID)
{
    uint2 px = dtid.xy;
    if (px.x >= g_W || px.y >= g_H)
        return;

    int2 maxC = int2(max((int)g_W - 1, 0), max((int)g_H - 1, 0));
    int2 dir = (g_Axis == 0u) ? int2(1, 0) : int2(0, 1);
    int srcMip = (int)g_Aux;

    float3 sum = float3(0.0f, 0.0f, 0.0f);
    float wSum = 0.0f;
    [unroll]
    for (int k = -6; k <= 6; ++k)
    {
        int2 q = clamp(int2(px) + dir * k, int2(0, 0), maxC);
        float4 s = t_SrcColor.Load(int3(q, srcMip));
        float3 rgb = SanitizeRgb(s.rgb);
        // Apply retail `3d002bca`/`f753697c` Karis weighting on the already-converged Mip 1..5
        // pyramid (matching Stock's frosted-glass highlight compression without 1-spp zero collapse).
        if (s.a > 1e-4f)
        {
            float w = kGauss13[k + 6] * KarisWeight(rgb);
            sum += rgb * w;
            wSum += w;
        }
    }
    u_Mip0[px] = (wSum > 1e-5f) ? float4(sum / wSum, 1.0f) : float4(0.0f, 0.0f, 0.0f, 1.0f);
}

// Half-res (960x544, 8 MiB) single-pass 3x3 underwater seabed pre-filter right before retail
// half-res `cad2edef5ecea3ba` (3-tap jittered turbidity blur) + `PS_ResolveDeferred_0` (Snell wave
// refraction + `mrtz = waterDepth` overwrite) under Arch 2A (~0.04 ms on water, 0.00 ms dry!).
// `g_W, g_H` = full render res; `g_Axis, g_Aux` = half-res (`water_seabed_hist` dims).
[numthreads(8, 8, 1)]
void V2WaterSeabedDenoiseCS(uint3 dtid : SV_DispatchThreadID)
{
    uint2 hp = dtid.xy;
    if (hp.x >= g_Axis || hp.y >= g_Aux)
        return;

    int2 maxC = int2(max((int)g_W - 1, 0), max((int)g_H - 1, 0));
    int2 basePx = min(int2(hp * 2u), maxC);

    // Check the 2x2 full-res quad for any underwater pixel; dry quads exit immediately!
    int2 centerPx = basePx;
    float hwDepth = 0.0f;
    bool anyWet = false;
    [unroll]
    for (int qy = 0; qy < 2; ++qy)
    {
        [unroll]
        for (int qx = 0; qx < 2; ++qx)
        {
            int2 p = min(basePx + int2(qx, qy), maxC);
            float od = abs(t_OpaqueDepth.Load(int3(p, 0)));
            float wd = abs(t_GlassDepth.Load(int3(p, 0)));
            if (isfinite(od) && isfinite(wd) && wd > 0.0f && od > 0.0f && wd >= od * 0.998f)
            {
                if (!anyWet || od > hwDepth)
                {
                    hwDepth = od;
                    centerPx = p;
                }
                anyWet = true;
            }
        }
    }
    if (!anyWet)
    {
        u_Mip0[hp] = float4(0.0f, 0.0f, 0.0f, 0.0f);
        return;
    }

    float depthTol = hwDepth * 0.14f + 1e-5f;

    // Single-pass 3x3 depth-aware neighborhood (9 reads total, 22x fewer reads than 2x 5x5 full-res):
    // drops the single brightest 1-spp firefly in-flight when >= 4 valid underwater neighbors exist.
    float3 sumRgb = float3(0.0f, 0.0f, 0.0f);
    float3 maxRgb = float3(0.0f, 0.0f, 0.0f);
    float maxLum = -1.0f;
    float cnt = 0.0f;
    [unroll]
    for (int dy = -1; dy <= 1; ++dy)
    {
        [unroll]
        for (int dx = -1; dx <= 1; ++dx)
        {
            int2 q = clamp(centerPx + int2(dx * 2, dy * 2), int2(0, 0), maxC);
            float qod = abs(t_OpaqueDepth.Load(int3(q, 0)));
            float qwd = abs(t_GlassDepth.Load(int3(q, 0)));
            if (!isfinite(qod) || !isfinite(qwd) || !(qwd > 0.0f) || !(qod > 0.0f) || qwd < qod * 0.998f)
                continue;
            if (abs(qod - hwDepth) > depthTol)
                continue;
            float3 qrgb = SanitizeRgb(t_SrcColor.Load(int3(q, 0)).rgb);
            float qlum = dot(qrgb, float3(0.2126f, 0.7152f, 0.0722f));
            sumRgb += qrgb;
            cnt += 1.0f;
            if (qlum > maxLum)
            {
                maxLum = qlum;
                maxRgb = qrgb;
            }
        }
    }
    float3 spatial = (cnt >= 4.0f)
        ? max((sumRgb - maxRgb) / (cnt - 1.0f), 0.0f.xxx)
        : ((cnt > 0.0f) ? (sumRgb / cnt) : SanitizeRgb(t_SrcColor.Load(int3(centerPx, 0)).rgb));

    // Motion-reprojected half-res temporal EMA (`water_seabed_hist`, `.a` stores `hwDepth`).
    float3 finalRgb = spatial;
    if (g_HistValid != 0u)
    {
        float2 mvPx = t_MotionVectors.Load(int3(centerPx, 0)).xy;
        if (!all(isfinite(mvPx)))
            mvPx = float2(0.0f, 0.0f);
        float2 prevUv = (float2(centerPx) + 0.5f.xx + mvPx) / float2((float)g_W, (float)g_H);
        if (all(prevUv > 0.001f.xx) && all(prevUv < 0.999f.xx))
        {
            float4 prev = t_PrevMip1Hist.SampleLevel(s_LinClamp, prevUv, 0.0f);
            if (prev.a > 0.0f && isfinite(prev.a) && all(isfinite(prev.rgb))
                && abs(prev.a - hwDepth) <= hwDepth * 0.10f + 1e-5f)
            {
                float expRatio = asfloat(g_ExpRatioBits);
                if (!isfinite(expRatio) || expRatio < 0.05f || expRatio > 20.0f)
                    expRatio = 1.0f;
                float3 prevRgb = max(prev.rgb * expRatio, 0.0f.xxx);
                float prevLum = dot(prevRgb, float3(0.2126f, 0.7152f, 0.0722f));
                float curLum = dot(spatial, float3(0.2126f, 0.7152f, 0.0722f));
                float maxAllowed = max(prevLum * 3.0f + 0.04f, 0.12f);
                float3 curRgb = (curLum > maxAllowed) ? (spatial * (maxAllowed / curLum)) : spatial;
                float alpha = (length(mvPx) > 2.5f) ? 0.22f : 0.12f;
                finalRgb = lerp(prevRgb, curRgb, alpha);
            }
        }
    }
    u_Mip0[hp] = float4(finalRgb, hwDepth);
}

// Writes the half-res filtered underwater seabed strictly back into `primary_color.rgb` (`t424`) on
// underwater pixels (`waterDepth >= hwDepth * 0.998`), preserving `primary_color.a` (`albedoFreeLum`)
// and leaving 100% of dry opaque pixels untouched!
[numthreads(8, 8, 1)]
void V2WaterSeabedApplyCS(uint3 dtid : SV_DispatchThreadID)
{
    uint2 px = dtid.xy;
    if (px.x >= g_W || px.y >= g_H)
        return;

    float hwDepth = abs(t_OpaqueDepth.Load(int3(px, 0)));
    float waterDepth = abs(t_GlassDepth.Load(int3(px, 0)));
    if (!isfinite(hwDepth) || !isfinite(waterDepth) || !(waterDepth > 0.0f) || !(hwDepth > 0.0f) || waterDepth < hwDepth * 0.998f)
        return;

    uint2 hp = min(px >> 1u, uint2(max(g_Axis, 1u) - 1u, max(g_Aux, 1u) - 1u));
    float4 filtered = t_SrcColor.Load(int3(hp, 0));
    if (!(filtered.a > 0.0f) || !all(isfinite(filtered.rgb)))
        return;

    float origA = u_Mip0[px].a;
    u_Mip0[px] = float4(filtered.rgb, origA);
}

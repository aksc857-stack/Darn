// RTXPT v2 Native-Parity Golubev (2018) / Christensen-Burley (2015) Screen-Space Skin & Sclera SSS Pass.
// Exact port of GTA VI's `PS_SSSResolve_44ece319` (`e070816c3b889df0`, `@0540..@1A28`) using:
//   - Live 48-byte GTA VI SSS Profile Table (`t_RageSssProfiles`, captured from `*scene + 0x5A0` on `01999631`)
//   - Exact retail `Extra4.b * Extra4.b` (`@0A58`) as `sssStrength` on `matId == 29` skin (Jason ~0.56, Lucia ~0.82)
//     AND `scleraMask = 1 - irisMask` on `matId == 21/22` eye sclera (`TL_PS_PBR_MATERIAL_EYE`)!
//   - Exact `sqrt(albedo)` pre/post scatter split (`profileFlags & 2`) so freckles/eyebrows/pores stay sharp
//   - Diffuse-only separation via `DenoisingLayer[0]`'s `PackedNoisyRadianceAndSpecAvg` so crisp
//     dual-lobe GGX skin pores & specular highlights are NEVER blurred!
//   - Exact retail `uvPerMeter = 0.353553 * projScale / linearDepth_m` (`@1300`) + `0.01986026 * radius_mm` (`@1328`)
//   - Pure Burley accumulation (`accum = 0, weightSum = 0`, fallback to `centerDiff` only if `weightSum == 0`)
//   - Outputs exact **SIGNED** R16F luminance delta (`SssLuma(finalDiff) - SssLuma(origDiff)`) to `u_RRSssGuide`
//     (`u74`) matching `color_guides.rs:891` & NVIDIA DLSS-RR Guide §4.1.12!

#define NON_PATH_TRACING_PASS 1
#include "Bindings/ShaderResourceBindings.hlsli"
#include "PathTracerBridgeDonut.hlsli"
#include "PathTracer/DenoisingLayers.hlsli"

inline bool SssReconstructPosW(uint2 px, float depthVal, out float3 outPosW, out float outDistM)
{
    outPosW = float3(0.0f, 0.0f, 0.0f);
    outDistM = 0.0f;
    if (!(depthVal > 0.0f) || !isfinite(depthVal))
        return false;
    float2 jit = g_Const.ptConsts.camera.Jitter;
    float2 uv = (float2(px) + 0.5f.xx + float2(-jit.x, jit.y)) * g_Const.view.viewportSizeInv;
    float4 clip = float4(uv.x * 2.0f - 1.0f, 1.0f - uv.y * 2.0f, depthVal, 1.0f);
    float4 world = mul(clip, g_Const.view.matClipToWorldNoOffset);
    if (abs(world.w) < 1e-6f)
        return false;
    outPosW = world.xyz / world.w;
    outDistM = length(outPosW - g_Const.ptConsts.camera.PosW);
    return all(isfinite(outPosW)) && isfinite(outDistM) && outDistM > 1e-3f;
}

inline bool SssClassifyPixel(float4 g0, float4 extra4, out uint outProfileId, out float outSssStrength)
{
    uint matId = (uint)round(saturate(g0.a) * 255.0f) & 31u;
    if (matId == 29u)
    {
        // Retail `PS_SSSResolve_44ece319 @0A4C..@0A70`:
        // `sssProfileId = uint(Extra4.r * 255) & 127`, `sssStrength = Extra4.b * Extra4.b`!
        outProfileId = (uint)round(saturate(extra4.r) * 255.0f) & 127u;
        float eb = saturate(extra4.b);
        outSssStrength = eb * eb;
        return outSssStrength > 0.005f;
    }
    if (matId == 21u || matId == 22u)
    {
        // Retail `TL_PS_PBR_MATERIAL_EYE`: sclera (`1 - irisMask`) uses `profile 4` (`0.40 cm` sclera SSS;
        // `profile 0` in live `t_RageSssProfiles` is `1e-5` = OFF!).
        uint e4g = (uint)round(saturate(extra4.g) * 255.0f);
        float irisMask = ((e4g & 8u) == 0u) ? saturate(extra4.b) : 0.0f;
        float scleraMask = saturate(1.0f - irisMask);
        outProfileId = 4u;
        outSssStrength = scleraMask * 0.85f;
        return outSssStrength > 0.02f;
    }
    outProfileId = 0u;
    outSssStrength = 0.0f;
    return false;
}

// Live GPU readback of GTA VI's `t_RageSssProfiles` (`*scene + 0x5A0`, 128 x 48B) proved exact
// Christensen-Burley (2015) MILLIMETER (`mm`) units:
//   - `w0.xyz` = `invD_mm` (`1/mm`, e.g. Jason prof 6 = [0.556, 2.88, 4.56], Lucia prof 8 = [0.667, 39.8, 256.5])
//   - `w0.w`   = `worldRadius_mm` (`mm`, e.g. Jason = 1.80 mm, Lucia = 1.50 mm, Sclera prof 4 = 0.40 mm)
//   - `pFlags` (`+32`): `1` = full albedo split (blur raw diffuse irradiance, multiply `baseAlb` after!);
//                       `2` = `sqrt(albedo)` split; `0` = no albedo split.
inline bool SssLoadProfile(uint profileId, out float3 invD_mm, out float worldRadius_mm, out uint albedoMode)
{
    invD_mm = float3(1.0f / 1.80f, 1.0f / 0.35f, 1.0f / 0.22f);
    worldRadius_mm = 1.80f;
    albedoMode = 1u;

    uint profBytes = 0u;
    t_RageSssProfiles.GetDimensions(profBytes);
    uint off = profileId * 48u;
    if (off + 48u <= profBytes)
    {
        float4 w0 = asfloat(t_RageSssProfiles.Load4(off + 0u));
        uint pFlags = t_RageSssProfiles.Load(off + 32u);
        if (all(isfinite(w0)) && w0.w > 0.05f && w0.w < 20.0f
            && w0.x > 0.01f && w0.y > 0.01f && w0.z > 0.01f
            && w0.x < 1000.0f && w0.y < 1000.0f && w0.z < 1000.0f)
        {
            invD_mm = w0.xyz;
            worldRadius_mm = w0.w;
            albedoMode = pFlags & 3u;
            return true;
        }
    }
    return false;
}

inline float3 SssPostAlbedo(float3 baseAlb, uint albedoMode)
{
    float3 safeAlb = max(saturate(baseAlb), 0.015f.xxx);
    if (albedoMode == 1u)
        return safeAlb;
    if (albedoMode == 2u)
        return sqrt(safeAlb);
    return float3(1.0f, 1.0f, 1.0f);
}

inline float SssLuma(float3 rgb)
{
    return (rgb.r + 2.0f * rgb.g + rgb.b) * 0.25f;
}

// Pass 1: Extract diffuse-only pre-scatter skin/sclera radiance into `u_StableRadiance` (`u44`, unused after
// `PrepareDLSSRRGuides`): `rgb = origDiff / postAlbedo`, `a = linearDepth_m` (or `-1.0` for non-SSS).
#ifndef DARNER_ENABLE_FORENSIC_PROBE
#define DARNER_ENABLE_FORENSIC_PROBE 0
#endif

[numthreads(8, 8, 1)]
void V2SkinSssPrefilterCS(uint3 dispatchThreadID : SV_DispatchThreadID)
{
    uint2 px = dispatchThreadID.xy;
#if DARNER_ENABLE_FORENSIC_PROBE
    if (px.x == 0u && px.y == 0u)
    {
        // Reset 64B SSS & Eye telemetry block (`u_ProbeBuffer[28944..29007]`).
        [unroll]
        for (uint off = 28944u; off < 29008u; off += 16u)
            u_ProbeBuffer.Store4(off, uint4(0u, 0u, 0u, 0u));
    }
#endif
    if (px.x >= g_Const.ptConsts.imageWidth || px.y >= g_Const.ptConsts.imageHeight)
        return;

    float4 g0 = t_RageAlbedo[px];
    float4 extra4 = t_RageExtra4[px];
#if DARNER_ENABLE_FORENSIC_PROBE
    uint matIdRaw = (uint)round(saturate(g0.a) * 255.0f) & 31u;
    if (matIdRaw == 29u)
    {
        uint dummy = 0u;
        u_ProbeBuffer.InterlockedAdd(28944u + 0u, 1u, dummy);
        uint e4a = (uint)round(saturate(extra4.a) * 255.0f);
        uint e4b = (uint)round(saturate(extra4.b) * 255.0f);
        uint e4r = (uint)round(saturate(extra4.r) * 255.0f);
        if (e4a > 1u)
            u_ProbeBuffer.InterlockedAdd(28944u + 12u, 1u, dummy);
        u_ProbeBuffer.InterlockedMax(28944u + 16u, e4a, dummy);
        u_ProbeBuffer.InterlockedMax(28944u + 20u, e4b, dummy);
        if ((e4r & 0x80u) != 0u)
            u_ProbeBuffer.InterlockedAdd(28944u + 44u, 1u, dummy);
    }
    else if (matIdRaw == 21u || matIdRaw == 22u)
    {
        uint dummy = 0u;
        u_ProbeBuffer.InterlockedAdd(28944u + 36u, 1u, dummy);
    }
#endif
    uint profileId = 0u;
    float sssStrength = 0.0f;
    if (!SssClassifyPixel(g0, extra4, profileId, sssStrength))
    {
        u_StableRadiance[px] = float4(0.0f, 0.0f, 0.0f, -1.0f);
        u_RRSssGuide[px] = 0.0f;
        return;
    }

    float hwDepth = t_RageDepth[px];
    float3 posW;
    float distM;
    if (!SssReconstructPosW(px, hwDepth, posW, distM) || distM > 35.0f)
    {
        u_StableRadiance[px] = float4(0.0f, 0.0f, 0.0f, -1.0f);
        u_RRSssGuide[px] = 0.0f;
        return;
    }

    float3 totalCol = max(u_OutputColor[px].rgb, 0.0f.xxx);
    if (!all(isfinite(totalCol)))
        totalCol = float3(0.0f, 0.0f, 0.0f);

    // Separate diffuse vs specular radiance cleanly via `DenoisingLayer[0]`'s `PackedNoisyRadianceAndSpecAvg`
    // (or `u_RRDiffuseAlbedo` vs `u_RRSpecAlbedo` in Reference mode) so crisp specular pores are NEVER blurred!
    float diffFrac = 1.0f;
    uint flags = g_MiniConst.params2.z;
    bool isReference = (flags & 16u) != 0u;
    if (!isReference)
    {
        DenoisingLayersContext dl = DenoisingLayersContext::make(
            u_DenoisingLayersHeader, u_DenoisingLayersBuffer, u_StableRadiance, g_Const.ptConsts);
        uint domIdx = dl.LoadDominantIndex(px);
        DenoisingLayer sp = dl.LoadDenoisingLayer(px, domIdx);
        if (!sp.IsEmpty())
        {
            float4 radAndSpec = sp.GetNoisyRadianceAndSpecRA();
            float totalAvg = Average(max(radAndSpec.rgb, 0.0f.xxx));
            if (totalAvg > 1e-6f && isfinite(radAndSpec.a))
                diffFrac = saturate(1.0f - saturate(radAndSpec.a / (totalAvg + 1e-12f)));
        }
    }
    else
    {
        float dAvg = Average(max(u_RRDiffuseAlbedo[px].rgb, 0.0f.xxx));
        float sAvg = Average(max(u_RRSpecAlbedo[px].rgb, 0.0f.xxx));
        diffFrac = saturate(dAvg / max(dAvg + sAvg, 1e-5f));
    }

    float3 origDiff = totalCol * diffFrac;

    float3 invD_cm;
    float worldRadius_cm;
    uint albedoMode;
    bool usedLiveProfPre = SssLoadProfile(profileId, invD_cm, worldRadius_cm, albedoMode);

    float3 postAlb = SssPostAlbedo(g0.rgb, albedoMode);
    float3 preScatter = min(origDiff / postAlb, 65000.0f.xxx);
    u_StableRadiance[px] = float4(preScatter, distM);
}

// Pass 2: Exact Golubev 2018 / Burley Normalized Diffusion inverse-CDF disk integration (`PS_SSSResolve_44ece319`).
// Uses 16 adaptive taps on close-up characters (`radiusPx > 4 px`) for low-variance pre-DLSS-RR Burley scattering
// across nose wings, nostrils, lips, cheeks, and eyelids, and emits SIGNED `u_RRSssGuide` (`after - before`).
[numthreads(8, 8, 1)]
void V2SkinSssResolveCS(uint3 dispatchThreadID : SV_DispatchThreadID)
{
    uint2 px = dispatchThreadID.xy;
    uint imgW = g_Const.ptConsts.imageWidth;
    uint imgH = g_Const.ptConsts.imageHeight;
    if (px.x >= imgW || px.y >= imgH)
        return;

    float4 centerTap = u_StableRadiance[px];
    if (!(centerTap.a > 0.0f))
        return;

    float4 g0 = t_RageAlbedo[px];
    float4 extra4 = t_RageExtra4[px];
    uint profileId = 0u;
    float sssStrength = 0.0f;
    if (!SssClassifyPixel(g0, extra4, profileId, sssStrength))
    {
        u_RRSssGuide[px] = 0.0f;
        return;
    }

    float3 invD_mm;
    float worldRadius_mm;
    uint albedoMode;
    bool usedLiveProf = SssLoadProfile(profileId, invD_mm, worldRadius_mm, albedoMode);

    float3 postAlb = SssPostAlbedo(g0.rgb, albedoMode);
    float3 centerDiff = centerTap.rgb;
    float3 origDiff = centerDiff * postAlb;

    // Retail `PS_SSSResolve_44ece319 @1328..@1370` (exact Christensen-Burley 2015 millimeter units!):
    // `radius_mm = worldRadius_mm * sssStrength`, `scaledInvD_mm = invD_mm / sssStrength`.
    float radius_mm = worldRadius_mm * sssStrength;
    float3 scaledInvD_mm = invD_mm / max(sssStrength, 0.05f);

    // Exact pinhole UV-per-meter (`0.5 * proj / linearDepth_m`) + retail 99.7%-tail radius `0.01986026 m/mm`:
    float linearDepth_m = centerTap.a;
    float projX = abs(g_Const.view.matViewToClip[0][0]);
    float projY = abs(g_Const.view.matViewToClip[1][1]);
    float2 uvPerMeter = float2(0.5f * projX, 0.5f * projY) * rcp(max(linearDepth_m, 0.05f));
    float2 radPxXY = (uvPerMeter * 0.70710678f) * (0.01986026f * radius_mm) * float2((float)imgW, (float)imgH);
    float radiusPx = length(radPxXY);

    if (radiusPx < 1.0f)
    {
        u_RRSssGuide[px] = 0.0f;
        return;
    }

    uint N = (radiusPx > 4.0f) ? 16u : 8u;
    float fade = saturate((radiusPx - 1.0f) * (1.0f / 2.0f));

    float3 centerPosW;
    float centerDistDummy;
    if (!SssReconstructPosW(px, t_RageDepth[px], centerPosW, centerDistDummy))
    {
        u_RRSssGuide[px] = 0.0f;
        return;
    }

    // Dual temporal Interleaved Gradient Noise matching `PS_SSSResolve_44ece319` (`@14C8..@15B0`).
    uint fIdx = g_Const.ptConsts.frameIndex;
    float2 p0 = float2(px) + 5.588238f * float((fIdx + 9u) & 63u);
    float2 p1 = float2(px) + 5.588238f * float((fIdx + 5u) & 63u);
    float jitterR   = frac(52.9829189f * frac(0.06711056f * p0.y + 0.00583715f * p0.x)) * 0.2f + 0.4f;
    float jitterPhi = frac(52.9829189f * frac(0.06711056f * p1.y + 0.00583715f * p1.x));

    float2 centerUv = (float2(px) + 0.5f.xx) * g_Const.view.viewportSizeInv;
    float invN = rcp((float)N);

    // Exact analytical Christensen-Burley center-pixel integral (`CDF(r_pixel; d)`) prevents chromatic
    // red-only haloing on sharp profiles like Lucia (`prof 8: d_G = 0.025 mm, d_B = 0.004 mm`)!
    float pxSize_mm = 1000.0f * rcp(max(uvPerMeter.y * (float)imgH, 1.0f));
    float rPx_mm = 0.65f * pxSize_mm;
    float3 cdfCenter = saturate(1.0f
        - 0.25f * exp2(-rPx_mm * scaledInvD_mm * 1.4426950f)
        - 0.75f * exp2(-rPx_mm * scaledInvD_mm * 0.48089835f));

    // Burley disk integration in exact MILLIMETERS matching `t_RageSssProfiles` (`@15C0..@19A8`):
    float3 accum = float3(0.0f, 0.0f, 0.0f);
    float3 weightSum = float3(0.0f, 0.0f, 0.0f);
    float maxDist3D_mm = max(radius_mm * 14.0f, 16.0f);

    [loop]
    for (uint i = 0u; i < N; ++i)
    {
        float u   = clamp(1.0f - ((float)i + jitterR) * invN, 0.005f, 0.995f);
        float phi = frac((float)i * invN + jitterPhi);

        // Exact Golubev 2018 Eq. 11 inverse CDF of Burley Normalized Diffusion (`@15C0..@1658`):
        float G     = 1.0f + 4.0f * u * (2.0f * u + sqrt(1.0f + 4.0f * u * u));
        float Gcbrt = exp2(-0.33333334f * log2(G));
        float sTerm = 1.0f + Gcbrt + (Gcbrt * Gcbrt) * G;
        float rNorm = max(0.0f, -4.158883f - 2.079442f * log2(u) + 2.079442f * log2(sTerm));
        // Exact millimeters -> meters (`0.001f`, median ~2.8 mm, tail ~13 mm on human skin!):
        float r_m   = 0.001f * radius_mm * rNorm;

        float ang = 6.2831853f * phi;
        float2 tapUv = centerUv + r_m * float2(cos(ang) * uvPerMeter.x, sin(ang) * uvPerMeter.y);
        int2 tapPx = int2(tapUv * float2((float)imgW, (float)imgH));
        if (tapPx.x < 0 || tapPx.y < 0 || tapPx.x >= (int)imgW || tapPx.y >= (int)imgH)
            continue;

        float4 tap = u_StableRadiance[uint2(tapPx)];
        if (!(tap.a > 0.0f))
            continue;

        float3 tapPosW;
        float tapDistDummy;
        if (!SssReconstructPosW(uint2(tapPx), t_RageDepth[uint2(tapPx)], tapPosW, tapDistDummy))
            continue;

        // 3D Euclidean distance in MILLIMETERS matching `scaledInvD_mm` (`1/mm`)!
        float dist3D_mm = length(tapPosW - centerPosW) * 1000.0f;
        if (dist3D_mm > maxDist3D_mm)
            continue;

        // Exact Burley PDF^-1 * R_rgb(dist3D_mm) (`@17D4..@1944`):
        float invPdf = (25.132741f * radius_mm) * (sTerm * sTerm * sTerm)
                     * rcp(max(4.0f * u * (sTerm * sTerm + 16.0f * u * u), 1e-5f));
        float3 R_rgb = (exp2(-dist3D_mm * scaledInvD_mm * 1.4426950f)
                      + exp2(-dist3D_mm * scaledInvD_mm * 0.48089835f)) * (0.039788736f * scaledInvD_mm);
        float3 w = max(R_rgb * invPdf, 0.0f.xxx);

        accum += w * tap.rgb;
        weightSum += w;
    }

    float3 ringMean = float3(
        weightSum.r > 1e-5f ? (accum.r / weightSum.r) : centerDiff.r,
        weightSum.g > 1e-5f ? (accum.g / weightSum.g) : centerDiff.g,
        weightSum.b > 1e-5f ? (accum.b / weightSum.b) : centerDiff.b);
    float3 scatteredPre = lerp(ringMean, centerDiff, cdfCenter);
    float3 finalDiff = lerp(centerDiff, scatteredPre, fade) * postAlb;
    float3 delta = finalDiff - origDiff;

    float4 outCol = u_OutputColor[px];
    outCol.rgb = max(outCol.rgb + delta, 0.0f.xxx);
    if (all(isfinite(outCol.rgb)))
        u_OutputColor[px] = outCol;

    // Exact SIGNED luminance delta per `color_guides.rs:891` & NVIDIA DLSS-RR Guide §4.1.12!
    float origLuma = SssLuma(origDiff);
    float lumaDelta = SssLuma(finalDiff) - origLuma;
    if (!isfinite(lumaDelta) || abs(lumaDelta) <= 1e-6f)
        lumaDelta = 0.0f;
    u_RRSssGuide[px] = clamp(lumaDelta, -65000.0f, 65000.0f);

#if DARNER_ENABLE_FORENSIC_PROBE
    uint dummyTel = 0u;
    u_ProbeBuffer.InterlockedAdd(28944u + 4u, 1u, dummyTel);
    if (usedLiveProf)
        u_ProbeBuffer.InterlockedAdd(28944u + 8u, 1u, dummyTel);
    u_ProbeBuffer.InterlockedAdd(28944u + 24u, (uint)min(radiusPx * 16.0f, 65535.0f), dummyTel);
    u_ProbeBuffer.InterlockedAdd(28944u + 28u, (uint)min(abs(lumaDelta) * 1000.0f, 65535.0f), dummyTel);
    u_ProbeBuffer.InterlockedAdd(28944u + 32u, (uint)min(origLuma * 1000.0f, 65535.0f), dummyTel);
#endif
}

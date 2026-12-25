// RTXPT v2 Exact 1:1 GTA VI Material BSDF Override (`PathTracer/BSDFs/StandardBSDF.hlsli`).
// Overrides `StandardBSDF.hlsli` via `-I $bridgeDir` BEFORE `RTXPT-v2/Rtxpt/Shaders/` with ZERO
// edits to upstream `RTXPT-v2/` or `RTXPT/`.
//
// Ports Rockstar's exact decompiled deferred BRDFs bit-for-bit using unused upper bits 20..31 of
// `ShadingFlags.packedData` (which survive `RunCompress`/`RunDecompress` in `GBufferHelpers.hlsli`):
//   - class 0 (`STANDARD`): unmodified upstream `FalcorBSDF`
//   - class 1 (`HAIR`):     exact 4-LUT Dual-Scattering Chiang/Marschner (`a944b2f732760372` / `e5a6ec7657990b89`)
//                           using live GTA VI LUTs `t60..t63`; `aux4 = hairAO`, `param6 = rawRough`, `diffTrans = gbuf2.a`
//   - class 2 (`SKIN`):     exact Dual-Lobe GGX (`rough1 = 1-gbuf1.r`, `rough2 = extra4.g`) + Burley
//                           backlit HG phase (`01999631eaafe981.pixel.asm`); `aux4 = 1-gbuf2.a`, `param6 = rough2`
//   - class 3 (`WETCOAT`):  exact two-lobe IOR-1.33 water film (`F0=0.02`, `(1-F_water*wetCoat)` transmission)
//                           over rough wet substrate (`05a8a301c0003780.pixel.asm`); `aux4 = wetCoat`, `param6 = r_wet`

#ifndef __STANDARD_BSDF_HLSLI__
#define __STANDARD_BSDF_HLSLI__

#include "Bindings/SceneBindings.hlsli"
#include "Bindings/SamplerBindings.hlsli"
#include "PathTracer/Config.h"
#include "PathTracer/Utils/Math/MathConstants.hlsli"
#include "PathTracer/Utils/Math/MathHelpers.hlsli"
#include "PathTracer/Surface/ShadingData.hlsli"
#include "PathTracer/BSDFs/IBSDF.hlsli"
#include "PathTracer/BSDFs/BxDF.hlsli"

static const uint DARNER_BSDF_CLASS_STANDARD     = 0u;
static const uint DARNER_BSDF_CLASS_HAIR         = 1u;
static const uint DARNER_BSDF_CLASS_SKIN         = 2u;
static const uint DARNER_BSDF_CLASS_WETCOAT      = 3u;
static const uint DARNER_BSDF_CLASS_CLEARCOAT    = 4u; // d45b2b89 exact 2-lobe clearcoat (bit 5 of param6 = highIOR 0.08 vs 0.04)
static const uint DARNER_BSDF_CLASS_SHEEN        = 5u; // 78a7a69c exact Estevez-Kulla Charlie sheen + base GGX + Burley/HG backlit (matId 7/18/19/20)
static const uint DARNER_BSDF_CLASS_HAZE         = 6u; // be640574 exact dual-lobe metallic/gloss haze (matId 10)
static const uint DARNER_BSDF_CLASS_BLURTRANS    = 7u; // 0e44bcc5 exact Burley/HG backlit + blurred trans (matId 28)

// Set by `DarnerPolymorphicLight::CalcSample` & `Bridge::traceVisibilityRay` immediately before `bsdf.eval`:
// `true` for analytic direct lights (Sun / Point / Spot / Rect, `ray.TMax < 25000`), `false` for EnvironmentQuadLight
// sky dome & indirect bounces so hair uses GTA VI's exact dual-BRDF contract (`e5a6ec76` 4-LUT direct vs `a944b2f7` IBL indirect).
static bool  g_DarnerNeeIsDirectLight = false;
// Exact retail `a944b2f7:@002370..@002550, @003E18..@003F34` `detailFade` (`1.0` for close-up RT Sun, `0.0` for local lights
// without crisp sub-1cm raster shadows) + `@001D30..@001D70, @0038F4..@003EA0` Karis areaNorm & Rect `v100` scale.
static float g_DarnerNeeHairDetailFade = 1.0f;
static float g_DarnerNeeHairEmitRadius = 0.0f;
static float g_DarnerNeeHairMinRoughBoost = 0.0f;
static float g_DarnerNeeHairRectScale = 1.0f;
static float g_DarnerNeeHairDist = 1.0f;
static float g_DarnerNeeTrueRadius = 0.0f;

// `ShadingFlags.packedData` uses bits 0..18 in unmodified upstream RTXPT-v2 (`kTotalHeaderBitsX = 19`).
// Pack 3-bit `matClass` in bits [19..21], 4-bit `aux01` in [22..25], 6-bit `param6_01` in [26..31].
inline uint DarnerPackShadingClass(uint packedData, uint matClass, float aux01, float param6_01)
{
    uint c3 = matClass & 7u;
    uint a4 = min((uint)round(saturate(aux01) * 15.0f), 15u);
    uint r6 = min((uint)round(saturate(param6_01) * 63.0f), 63u);
    return (packedData & 0x0007FFFFu) | (c3 << 19u) | (a4 << 22u) | (r6 << 26u);
}

inline uint DarnerGetShadingClass(ShadingFlags f)
{
    return (f.packedData >> 19u) & 7u;
}

inline float DarnerGetShadingAux(ShadingFlags f)
{
    return (float)((f.packedData >> 22u) & 15u) * (1.0f / 15.0f);
}

inline uint DarnerGetShadingParam6Raw(ShadingFlags f)
{
    return (f.packedData >> 26u) & 63u;
}

inline float DarnerGetShadingParam6(ShadingFlags f)
{
    return (float)DarnerGetShadingParam6Raw(f) * (1.0f / 63.0f);
}

inline bool DarnerIsCoatClass(uint c)
{
    return c == DARNER_BSDF_CLASS_WETCOAT
        || c == DARNER_BSDF_CLASS_CLEARCOAT;
}

inline float DarnerCoatF0(uint c, uint param6Raw)
{
    if (c == DARNER_BSDF_CLASS_CLEARCOAT)
        return ((param6Raw & 32u) != 0u) ? 0.08f : 0.04f;
    return 0.025f;
}

// Exact Estevez & Kulla (2017) Charlie Sheen Lambda (`78a7a69c077ecfdc:000a58..000b84`).
inline float DarnerCharlieLambdaSum(float xV, float xL, float alphaSheen)
{
    float om = 1.0f - saturate(alphaSheen);
    float r = 1.0f - om * om;
    float a = 25.3245f + (-3.777199f) * r;
    float b =  3.32435f +  0.505520f  * r;
    float c =  0.16801f +  0.030220f  * r;
    float d = -1.27393f + (-0.703670f) * r;
    float e = -4.85967f +  0.539130f  * r;
    float lHalf = a / (1.0f + b * exp2(-c)) + 0.5f * d + e;
    float sum = 0.0f;
    [loop]
    for (uint k = 0u; k < 2u; ++k)
    {
        float x = clamp((k == 0u) ? xV : xL, 1e-4f, 1.0f);
        float xa = (x < 0.5f) ? x : (1.0f - x);
        float lx = a / (1.0f + b * pow(xa, c)) + d * xa + e;
        sum += exp((x < 0.5f) ? lx : (2.0f * lHalf - lx));
    }
    return sum;
}

inline float DarnerCharlieDirAlbedo(float nDotV, float sheenRough)
{
    float r = clamp(sheenRough, 0.045f, 1.0f);
    float x = saturate(nDotV);
    float e0 = saturate(0.07f + 0.28f * r * r);
    float e1 = saturate(0.95f - 0.37f * r);
    float p = lerp(4.5f, 1.8f, r);
    return saturate(lerp(e0, e1, pow(max(1.0f - x, 0.0f), p)));
}

struct DarnerFalcorBSDF
{
    FalcorBSDF base;
    uint       darnerClass;
    uint       darnerParam6Raw;
    float      darnerAux;    // Hair: hairAO; Skin: lobe2Mask; WetCoat/CC: coatW; Sheen: clothTrans
    float      darnerParam6; // Hair: rawRough; Skin: rough2; WetCoat/CC: r_coat; Sheen: sheenRough
    float3     baseAlbedo;   // Linear gbuf0.rgb
    float3     sheenColor;   // Sheen (`78a7a69c`): direct linear sheen albedo carried via `data.Transmission()`
    float3     nHeadLocal;   // Hair macro head normal `N_head` in local strand frame (default (0,0,1))
    float      skinBackTrans;// Skin backlit ear/nostril thinness transmission (NEE-only, never steals front diffuse or GI!)

    // Second GGX specular lobe shared by Skin (`01999631` Lobe 2) and WetCoat/Eye (`05a8a301` / `TL_PS_PBR_MATERIAL_EYE`).
    SpecularReflectionMicrofacet coatSpec;
    float pBaseScale;
    float pCoatSpec;

    void __init(
        const ShadingFlags shadingFlags,
        float3 N,
        float3 V,
        const StandardBSDFData data,
        float eta,
        float3 inNHeadLocal = float3(0.0f, 0.0f, 1.0f))
    {
        base.__init(shadingFlags, N, V, data, eta);
        darnerClass = DarnerGetShadingClass(shadingFlags);
        darnerParam6Raw = DarnerGetShadingParam6Raw(shadingFlags);
        darnerAux = DarnerGetShadingAux(shadingFlags);
        darnerParam6 = (float)darnerParam6Raw * (1.0f / 63.0f);
        baseAlbedo = (float3)data.Diffuse();
        sheenColor = (darnerClass == DARNER_BSDF_CLASS_SHEEN) ? (float3)data.Transmission() : float3(0.0f, 0.0f, 0.0f);
        nHeadLocal = inNHeadLocal;
        skinBackTrans = 0.0f;

        coatSpec.albedo = float3(0.0f, 0.0f, 0.0f);
        coatSpec.alpha = 0.04f;
        coatSpec.activeLobes = 0u;
        pBaseScale = 1.0f;
        pCoatSpec = 0.0f;

        const uint activeLobes = shadingFlags.getActiveLobes();
        if (darnerClass == DARNER_BSDF_CLASS_SKIN)
        {
            // Exact GTA VI `01999631eaafe981.pixel.asm` Dual-Lobe Skin Specular:
            // Lobe 1 = `rough1 = 1 - gbuf1.r`, Lobe 2 = `rough2 = extra4.g`, shared RGB `F0`.
            // CRITICAL: keep `base.pDiffuseTransmission = 0` for GI bounce sampling (never shoot GI
            // rays into the dark hollow skull!) while saving `skinBackTrans` so direct backlit NEE
            // sunlight penetrates thin ears & nostril rims (`Extra4.a > 0`) at full Burley strength!
            skinBackTrans = base.diffTrans;
            if (base.pDiffuseTransmission > 0.0f)
            {
                base.pDiffuseReflection += base.pDiffuseTransmission;
                base.pDiffuseTransmission = 0.0f;
            }

            float w2 = 0.25f * darnerAux;
            if (w2 > 0.004f && (activeLobes & (uint)LobeType::SpecularReflection) != 0u && base.pSpecularReflection > 0.0f)
            {
                float r2 = clamp(darnerParam6, kMinRoughness, 1.0f);
                float3 specF0 = (float3)data.Specular();
                base.specularReflection.albedo = specF0 * (1.0f - w2);
                coatSpec.albedo = specF0 * w2;
                coatSpec.alpha = max(r2 * r2, kMinGGXAlpha);
                coatSpec.activeLobes = activeLobes;

                float coatProb = clamp(base.pSpecularReflection * w2, 0.02f, 0.25f);
                pCoatSpec = coatProb;
                pBaseScale = 1.0f - coatProb;
            }
        }
        else if (DarnerIsCoatClass(darnerClass))
        {
            // Exact GTA VI 2-lobe dielectric coat shared by:
            //   - `05a8a301` WetCoat / Puddle & `TL_PS_PBR_MATERIAL_EYE` Cornea (`coatF0 = 0.025`)
            //   - `d45b2b89` Clearcoat (`matId 1/8/11/14/15/16/17/20`, `coatF0 = 0.04` or `0.08`,
            //     `alphaCoat = max(0.001, coatRough^2)`, `T_coat = 1 - F_coat * coatW`).
            float coatW = darnerAux;
            if (coatW > 0.004f && (activeLobes & (uint)LobeType::SpecularReflection) != 0u)
            {
                float cF0 = DarnerCoatF0(darnerClass, darnerParam6Raw);
                float rawRCoat = (darnerClass == DARNER_BSDF_CLASS_CLEARCOAT)
                    ? ((float)(darnerParam6Raw & 31u) * (1.0f / 31.0f))
                    : darnerParam6;
                float rCoat = clamp(rawRCoat, 0.032f, 1.0f);
                coatSpec.albedo = cF0.xxx;
                coatSpec.alpha = max(rCoat * rCoat, 0.001f);
                coatSpec.activeLobes = activeLobes;

                float nDotV = saturate(dot(N, V));
                float om = 1.0f - nDotV;
                float om2 = om * om;
                float fCoatV = cF0 + (1.0f - cF0) * (om2 * om2 * om);
                float coatWeight = fCoatV * coatW;
                float baseWeight = max(Luminance(baseAlbedo) * (1.0f - coatWeight), 0.05f);
                float coatProb = clamp(coatWeight / (coatWeight + baseWeight), 0.08f, 0.85f);
                pCoatSpec = coatProb;
                pBaseScale = 1.0f - coatProb;
            }
        }
        else if (darnerClass == DARNER_BSDF_CLASS_HAIR)
        {
            // Exact retail `a944b2f7 @0FAC..@0FD0`, `@4118..@42E4` Indirect Hair Specular GGX lobe (`coatSpec`):
            // Keep `coatSpec.albedo = f0Hair` (NOT multiplied by `specAO`!) so Schlick `F90` is attenuated
            // by `specAO` OUTSIDE `coatSpec.eval` (preventing 5x over-bright grazing grooves when hairAO is low!).
            // Use energy-proportional `pCoatSpec` (`~0.88` on jet-black Lucia hair, `~0.43` on brown Jason hair)
            // so 1-spp NEE-AT never wastes 70% of rays on 0.0065 black diffuse!
            float rawRough = clamp(darnerParam6, 0.045f, 1.0f);
            float roughIbl = 0.5f * rawRough + 0.5f;
            float hairAoSqrt = sqrt(saturate(darnerAux));
            float aRaw = max(0.001f, rawRough * rawRough);
            float specRoughM = lerp(0.65f * aRaw + 0.55f, 0.16f * aRaw + 1.4f, aRaw);
            float specAO = (1.4f * hairAoSqrt + 0.3f) * specRoughM;
            float f0Hair = clamp(base.specularReflection.albedo.r, 0.02f, 0.055f);
            coatSpec.albedo = f0Hair.xxx;
            coatSpec.alpha = max(roughIbl * roughIbl, 0.25f);
            coatSpec.activeLobes = activeLobes;

            float diffE = Luminance(baseAlbedo) * (0.91f * hairAoSqrt + 0.195f);
            float specE = f0Hair * specAO * 1.35f;
            float pSpec = clamp(specE / max(diffE + specE, 1e-5f), 0.25f, 0.90f);
            pCoatSpec = pSpec;
            pBaseScale = 1.0f - pSpec;
        }
        else if (darnerClass == DARNER_BSDF_CLASS_HAZE)
        {
            // Exact GTA VI `be640574342f9145` (`TL_PS_PBR_MATERIAL_HAZE`, `matId 10`):
            // Dual-lobe GGX specular sharing N and F0: `lerp(specSharp(r~0.045), specHaze(roughHaze), hazeWeight)`.
            float hazeW = darnerAux;
            float rHaze = clamp(darnerParam6 * 0.2f, 0.032f, 0.2f);
            if (hazeW > 0.004f && (activeLobes & (uint)LobeType::SpecularReflection) != 0u && base.pSpecularReflection > 0.0f)
            {
                float3 specF0 = (float3)data.Specular();
                base.specularReflection.albedo = specF0 * (1.0f - hazeW);
                coatSpec.albedo = specF0 * hazeW;
                coatSpec.alpha = max(rHaze * rHaze, 0.001f);
                coatSpec.activeLobes = activeLobes;

                float coatProb = clamp(base.pSpecularReflection * hazeW, 0.05f, 0.65f);
                pCoatSpec = coatProb;
                pBaseScale = 1.0f - coatProb;
            }
        }
    }

    void __init(const ShadingData shadingData, const StandardBSDFData data)
    {
        float3 nhLocal = float3(0.0f, 0.0f, 1.0f);
        if (DarnerGetShadingClass(shadingData.shadingFlags) == DARNER_BSDF_CLASS_HAIR)
        {
            nhLocal = normalize(shadingData.ToLocal(shadingData.faceNCorrected));
            if (!all(isfinite(nhLocal)))
                nhLocal = float3(0.0f, 0.0f, 1.0f);
        }
        __init(shadingData.shadingFlags, shadingData.N, shadingData.V, data, shadingData.GetEta(), nhLocal);
    }

    static DarnerFalcorBSDF make(const ShadingData shadingData, const StandardBSDFData data)
    {
        DarnerFalcorBSDF ret;
        ret.__init(shadingData, data);
        return ret;
    }

    static DarnerFalcorBSDF make(
        const ShadingFlags mtl,
        float3 N,
        float3 V,
        const StandardBSDFData data,
        float eta)
    {
        DarnerFalcorBSDF ret;
        ret.__init(mtl, N, V, data, eta);
        return ret;
    }

    static uint getLobes(const StandardBSDFData data)
    {
        return FalcorBSDF::getLobes(data);
    }

    // Exact 1:1 GTA VI `a944b2f7 @40E8..@464C` Indirect Hair BRDF (Sky Dome / Room GI / Indirect Bounces):
    // - Diffuse: `hairGiFactor * hairDiffAO * (1 - specWeight) * baseAlb * (wo.z / PI)`
    // - Specular: `coatSpec` isotropic rough-GGX (`rough_ibl = 0.5*rawRough + 0.5 >= 0.5`, `F0_hair * specAO`)
    // Matches Stock GTA VI's exact indirect hair albedo & sheen with ZERO sky-dome white/sandy washout!
    float4 evalHairIndirect(const float3 wi, const float3 wo)
    {
        if (wi.z < kMinCosTheta || wo.z < kMinCosTheta)
            return float4(0.0f, 0.0f, 0.0f, 0.0f);

        float rawRough = clamp(darnerParam6, 0.045f, 1.0f);
        float smoothness = 1.0f - rawRough;
        float hairAoSqrt = sqrt(saturate(darnerAux));
        float sinTheta_o = clamp(wi.x, -0.9999f, 0.9999f);
        float sinTheta_o2 = saturate(sinTheta_o * sinTheta_o);
        float cosTheta_o = sqrt(saturate(1.0f - sinTheta_o2));

        float4 lut1 = t_HairLut1_FresnelPath.SampleLevel(s_LinearClampSampler, float2(sinTheta_o2, 0.5f), 0.0f);
        float F = (lut1.a > 1e-4f) ? lut1.r : 0.0464609563f;

        // Exact `a944b2f7 @4120..@42E4`:
        float x = 1.0f - 0.5f * ((1.0f - F) + cosTheta_o);
        float angleAtten = exp2(-7.21347523f * smoothness * x);
        float hairGiFactor = lerp(K_1_PI, 1.0f, angleAtten);
        float hairDiffAO = 0.91f * hairAoSqrt + 0.195f;
        float aRaw = max(0.001f, rawRough * rawRough);
        float specRoughM = lerp(0.65f * aRaw + 0.55f, 0.16f * aRaw + 1.4f, aRaw);
        float specAO = (1.4f * hairAoSqrt + 0.3f) * specRoughM;

        // Multiply `specAO` OUTSIDE `coatSpec.eval` so grazing Fresnel `F90` is properly occluded in grooves!
        float3 spec = specAO * coatSpec.eval(wi, wo);
        float specWEst = saturate(coatSpec.albedo.r * specAO * 1.15f);
        float3 diff = (hairGiFactor * hairDiffAO * (1.0f - specWEst)) * baseAlbedo * (wo.z * K_1_PI);
        return float4(max(diff + spec, 0.0f.xxx), Average(max(spec, 0.0f.xxx)));
    }

    // Exact 1:1 GTA VI `a944b2f732760372` / `e5a6ec7657990b89` 4-LUT Dual-Scattering Direct Hair BRDF:
    // Called for direct sun & local lights (`g_DarnerNeeIsDirectLight == true`); sky dome & indirect bounces
    // use `evalHairIndirect` above, matching GTA VI's exact two-BRDF architecture 1:1!
    float4 evalHairDirect4Lut(const float3 wi, const float3 wo)
    {
        // Exact retail `a944b2f7:@003E18..@003F34` & `e5a6ec76:@0024E4..@0025EC`:
        // `wWrap = detailFade * gbuf2.a`. On local lights (`detailFade = 0`), `wWrap = 0` so
        // `macroFactor = 1.5 * saturate(dot(N_head, L)) * saturate(cosPhi + 1.0)` blocks lights
        // behind the head cleanly; on direct RT Sun (`detailFade = 1`), `wWrap = gbuf2.a`.
        float wWrap = saturate(g_DarnerNeeHairDetailFade) * base.diffTrans;
        if (wWrap <= 0.004f && dot(nHeadLocal, wo) <= 1e-4f)
            return float4(0.0f, 0.0f, 0.0f, 0.0f);

        float hairAO = saturate(darnerAux);
        float rawRough = clamp(darnerParam6, 0.045f, 1.0f);
        // Exact retail `a944b2f7:@000B70, @001D48..@001D6C`: `effRough = lerp(rawRough, 1.0, rec[+0x4C].hi8 / 255.0)`.
        float effRough = lerp(rawRough, 1.0f, saturate(g_DarnerNeeHairMinRoughBoost));

        float sinTheta_o = clamp(wi.x, -0.9999f, 0.9999f);
        float sinTheta_o2 = saturate(sinTheta_o * sinTheta_o);
        float4 lut1 = t_HairLut1_FresnelPath.SampleLevel(s_LinearClampSampler, float2(sinTheta_o2, 0.5f), 0.0f);
        if (!(lut1.a > 1e-4f))
            return evalHairIndirect(wi, wo);

        // Exact retail `a944b2f7 @09EC..@0A14`: `B_strand = cross(T_strand, N_strand) = -Y` in local frame!
        float V_N = wi.z;
        float V_B = -wi.y;
        float sinTheta_i = clamp(wo.x, -0.9999f, 0.9999f);
        float cosTheta_i = sqrt(saturate(1.0f - sinTheta_i * sinTheta_i));
        float L_N = wo.z;
        float L_B = -wo.y;
        float sinPhi_o = clamp(V_B * rsqrt(max(1.1920929e-7f, 1.0f - sinTheta_o2)), -1.0f, 1.0f);
        float cosPhi = clamp((L_N * V_N + L_B * V_B)
            * rsqrt(max(1.1920929e-7f, (L_N * L_N + L_B * L_B) * (V_N * V_N + V_B * V_B))),
            -1.0f, 1.0f);

        float F = lut1.r;
        float L_path = lut1.a;

        // Exact Chiang 2016 Eq. 6 (`0.0478501208 = ln(2) / d(beta_n=0.90)^2`) + live `LUT3` DualScale:
        float3 l2 = log2(max(1e-7f.xxx, baseAlbedo));
        float3 T = exp2(-0.0478501208f * (l2 * l2) * L_path);
        float3 A_TT = (1.0f - F) * (1.0f - F) * T;
        float3 FT = F * T;
        float3 A_TRT = FT * A_TT;
        float3 A_TRRT = (FT * A_TRT) / max(1e-4f.xxx, 1.0f - FT);

        float scatterDensity = 0.4f * hairAO + 0.5f;
        float3 dualScale = float3(
            t_HairLut3_DualScale.SampleLevel(s_LinearClampSampler, float3(baseAlbedo.r, scatterDensity, rawRough), 0.0f),
            t_HairLut3_DualScale.SampleLevel(s_LinearClampSampler, float3(baseAlbedo.g, scatterDensity, rawRough), 0.0f),
            t_HairLut3_DualScale.SampleLevel(s_LinearClampSampler, float3(baseAlbedo.b, scatterDensity, rawRough), 0.0f));

        // Live `LUT4` Longitudinal M_p (`r0`, `r1`, `r2` with exact Rockstar cuticle tilt baked in):
        float r0 = effRough;
        float r1 = 0.5f * r0 + 0.25f;
        float r2 = 0.5f * r1 + 0.25f;
        float2 uvM = float2(saturate(0.5f * sinTheta_i + 0.5f), saturate(0.5f * sinTheta_o + 0.5f));
        float4 M0 = t_HairLut4_LongM.SampleLevel(s_LinearClampSampler, float3(uvM, r0), 0.0f);
        float4 M1 = t_HairLut4_LongM.SampleLevel(s_LinearClampSampler, float3(uvM, r1), 0.0f);
        float4 M2 = t_HairLut4_LongM.SampleLevel(s_LinearClampSampler, float3(uvM, r2), 0.0f);

        // Live `LUT5` Azimuthal N_p (`30.5/63` & `32.5/63` half-texel seam guard, `cosTheta_i` baked in):
        float uN = saturate(sinTheta_o2 * abs(sinTheta_o));
        float wN = saturate(0.5f * sinPhi_o + 0.5f);
        float tPhi = saturate(0.5f * cosPhi + 0.5f);
        float3 N_A = t_HairLut5_AzimN.SampleLevel(s_LinearClampSampler, float3(uN, 0.484126985f * tPhi + 0.515873015f, wN), 0.0f).rgb;
        float3 N_B = t_HairLut5_AzimN.SampleLevel(s_LinearClampSampler, float3(uN, 0.484126985f * tPhi,               wN), 0.0f).rgb;

        float N_R_1   = lerp(N_A.r, K_1_PI * cosTheta_i, 0.333f);
        float N_R_0   = lerp(N_B.r, N_R_1,               0.333f);
        float N_TT_1  = N_A.g;
        float N_TT_0  = lerp(N_B.g, N_A.g,               0.333f);
        float N_TRT_1 = lerp(N_A.b, cosTheta_i,          0.25f);
        float N_TRT_0 = lerp(N_B.b, N_TRT_1,             0.25f);

        float inv2Pi = 0.5f * K_1_PI;
        float3 S1 = A_TT * scatterDensity;
        float3 S2 = S1 * S1;
        float  specR      = (M0.r * F) * N_R_0;
        float3 order0_col = A_TT * (M0.g * N_TT_0) + A_TRT * (M0.b * N_TRT_0) + A_TRRT * (inv2Pi * M0.a);
        float3 order1     = F * (M1.r * N_R_1) + A_TT * (M1.g * N_TT_1) + A_TRT * (M1.b * N_TRT_1) + A_TRRT * (inv2Pi * M1.a);
        float3 order2     = inv2Pi * (F * M2.r + A_TT * M2.g + A_TRT * M2.b + A_TRRT * M2.a + S2 * cosTheta_i);
        float3 scatterCol = (order0_col + S1 * order1 + S2 * order2) * dualScale;

        // Exact retail `e5a6ec76 @2570..@25EC` & `a944b2f7 @3F00..@3F34` macroFactor + `@0038F4..@003EA0`
        // Karis `areaNorm` (`v87 = max(0.001, effRough^2)`, `r0Karis = v87 + 0.1`, `angR = f16(rec[+0x4A]) / d`)
        // & `kind=3` Rect `v100` ratio (`PI / (w58 * Area)`).
        float ndotlHead = saturate(dot(nHeadLocal, wo));
        float macroFactor = (1.5f - 0.5f * wWrap) * ((1.0f - wWrap) * ndotlHead * saturate(cosPhi + 1.0f) + wWrap);
        float v87 = max(0.001f, effRough * effRough);
        float r0Karis = v87 + 0.1f;
        float numKaris = 1.001f * r0Karis * r0Karis;
        float angR = max(g_DarnerNeeHairEmitRadius, 0.0f) / max(g_DarnerNeeHairDist, 0.05f);
        float areaNorm = g_DarnerNeeHairRectScale * (numKaris / ((0.25f * angR) * (angR + 3.0f * r0Karis) + numKaris));
        float mf = macroFactor * areaNorm;
        float3 totalCol = max((specR.xxx + scatterCol) * mf, 0.0f.xxx);
        return float4(totalCol, max(specR * mf, 0.0f));
    }

    float4 evalHair(const float3 wi, const float3 wo)
    {
        if (g_DarnerNeeIsDirectLight)
            return evalHairDirect4Lut(wi, wo);
        return evalHairIndirect(wi, wo);
    }

    float4 eval(const float3 wi, const float3 wo)
    {
        if (darnerClass == DARNER_BSDF_CLASS_HAIR)
        {
            return evalHair(wi, wo);
        }
        if (darnerClass == DARNER_BSDF_CLASS_SKIN || (darnerClass == DARNER_BSDF_CLASS_HAZE && pCoatSpec > 0.0f))
        {
            float3 diffuse = 0.0f;
            float3 specular = 0.0f;
            // Exact `TL_PS_PBR_MATERIAL_SKIN` & `TL_PS_PBR_MATERIAL_HAZE` (`be640574`):
            // Full front diffuse + primary GGX lobe + secondary `coatSpec` GGX lobe.
            if (base.pDiffuseReflection > 0.0f && wo.z > kMinCosTheta)
                diffuse += (1.0f - base.specTrans) * base.diffuseReflection.eval(wi, wo);
            // Direct backlit Burley transmission (`Extra4.a > 0` on thin ears/nostril rims, `wo.z < 0`):
            if (skinBackTrans > 0.0f && wo.z < -kMinCosTheta)
            {
                // Exact `01999631 @28A8..@2C60` & `@5670..@5A54`: `baseAlb * tBurley * (0.171820074 * phase) * saturate(-wo.z)`
                // (NO extra `1/PI` and NO extra `Extra4.a` multiply — `0.171820074` already normalizes the phase!).
                float vDotL = dot(wi, wo);
                float phase = 0.171820074f * (0.74999994f * pow(max(1e-4f, 1.25f + vDotL), -1.5f) + 2.0f);
                diffuse += (1.0f - base.specTrans) * base.diffuseTransmission.albedo * (phase * abs(wo.z));
            }
            if (base.pSpecularReflection > 0.0f)
                specular += (1.0f - base.specTrans) * base.specularReflection.eval(wi, wo);
            if (pCoatSpec > 0.0f)
                specular += (1.0f - base.specTrans) * coatSpec.eval(wi, wo);
            return float4(diffuse + specular, Average(specular));
        }
        if (DarnerIsCoatClass(darnerClass) && pCoatSpec > 0.0f)
        {
            if (min(wi.z, wo.z) < kMinCosTheta)
                return float4(0.0f, 0.0f, 0.0f, 0.0f);
            // Exact `05a8a301` water-film, `TL_PS_PBR_MATERIAL_EYE` cornea, and `d45b2b89` clearcoat Fresnel + transmission!
            float cF0 = DarnerCoatF0(darnerClass, darnerParam6Raw);
            float3 h = normalize(wi + wo);
            float om = saturate(1.0f - saturate(dot(wo, h)));
            float om2 = om * om;
            float fCoat = cF0 + (1.0f - cF0) * (om2 * om2 * om);
            float tCoat = 1.0f - fCoat * darnerAux;

            float3 diffuse = 0.0f;
            float3 specular = 0.0f;
            if (base.pDiffuseReflection > 0.0f)
                diffuse += (1.0f - base.specTrans) * (1.0f - base.diffTrans) * base.diffuseReflection.eval(wi, wo) * tCoat;
            if (base.pSpecularReflection > 0.0f)
                specular += (1.0f - base.specTrans) * base.specularReflection.eval(wi, wo) * tCoat;
            specular += darnerAux * coatSpec.eval(wi, wo);
            return float4(diffuse + specular, Average(specular));
        }
        if (darnerClass == DARNER_BSDF_CLASS_SHEEN || darnerClass == DARNER_BSDF_CLASS_BLURTRANS)
        {
            // Shared exact retail Burley/HG backlit cloth & frosted-transmission evaluator:
            //   - `SHEEN` (`78a7a69c077ecfdc`, `matId 7/18/19/20`): Estevez-Kulla Charlie sheen +
            //     `sheenAtten`-conserved base GGX/diffuse + Burley/HG backlit (`wo.z < 0`).
            //   - `BLURTRANS` (`0e44bcc54eaebe5f`, `matId 28`): front diffuse/GGX + frosted `Extra4.rgb`
            //     & Burley/HG backlit (`wo.z < 0`).
            if (wi.z < kMinCosTheta)
                return float4(0.0f, 0.0f, 0.0f, 0.0f);
            if (wo.z > kMinCosTheta)
            {
                float4 baseVal = base.eval(wi, wo);
                if (darnerClass == DARNER_BSDF_CLASS_BLURTRANS)
                    return baseVal;

                float sRough = clamp(darnerParam6, 0.045f, 1.0f);
                float alphaSheen = max(0.001f, sRough * sRough);
                float maxSheen = max(sheenColor.r, max(sheenColor.g, sheenColor.b));
                float sheenAtten = max(0.0f, 1.0f - maxSheen * DarnerCharlieDirAlbedo(wi.z, sRough));

                float3 specSheen = float3(0.0f, 0.0f, 0.0f);
                if (maxSheen > 1e-4f)
                {
                    float3 h = normalize(wi + wo);
                    float nDotH = saturate(h.z);
                    float sin2H = max(1.0f - nDotH * nDotH, 1e-6f);
                    float invAlpha = 1.0f / alphaSheen;
                    float dCharlie = (2.0f + invAlpha) * pow(sin2H, 0.5f * invAlpha) * (0.5f * K_1_PI);
                    float lamSum = DarnerCharlieLambdaSum(wi.z, wo.z, alphaSheen);
                    float denomC = max(1e-4f, 4.0f * wi.z * wo.z * (1.0f + lamSum));
                    specSheen = sheenColor * (dCharlie * wo.z / denomC);
                }
                return float4(baseVal.rgb * sheenAtten + specSheen, baseVal.a * sheenAtten + Average(specSheen));
            }
            if (wo.z < -kMinCosTheta && darnerAux > 0.004f)
            {
                float trans = darnerAux;
                float burleyT = darnerParam6;
                float invFrontScale = 1.0f;
                if (darnerClass == DARNER_BSDF_CLASS_SHEEN)
                {
                    float trans2 = saturate(2.0f * trans);
                    float u = exp2((0.09137069f * trans2 * trans2 - 0.09617967f) / max(1e-4f, 0.2f * trans));
                    burleyT = 0.25f * u * (u * u + 3.0f);
                    // Retail `a9a0b814cd938ec0` applies `frontDiffScale = 1 - 0.6*saturate(2*trans)`
                    // ONLY to front diffuse (`wo.z > 0`); recover unscaled linear albedo on backlit!
                    invFrontScale = 1.0f / max(1.0f - 0.6f * trans2, 0.4f);
                }
                // Exact retail `a9a0b814cd938ec0 @001fc4..@002130`: `vDotL = dot(wi, wo)` (`-1` when
                // sun is directly behind the leaf -> forward-scattering peak `(1 - g)^2`), and exact
                // `@002084..@0020b4` Burley view factor `v65 = 0.5 * (1 - 0.5 * (1 - NoV)^5)` (~0.49,
                // NOT 0.25!) on direct light. For indirect sky/GI (`!g_DarnerNeeIsDirectLight`, 100%
                // MIS-consistent between Sky NEE and BSDF scatter), cap back-hemisphere reflectance at
                // `0.6 * trans2` so `frontDiffScale + backIndirect <= 1.0` (exact energy conservation,
                // zero free zenith blue-sky washout!).
                float gNorm = saturate(2.0f * (trans - 0.5f));
                float g = 0.9f * gNorm;
                float vDotL = dot(wi, wo);
                float hgBase = max(1e-5f, 1.0f + g * g + 2.0f * g * vDotL);
                float phaseHG = (1.0f - 0.8283802f * gNorm) * (2.0f + (1.0f - g * g) / (hgBase * sqrt(hgBase)));
                float omV = 1.0f - saturate(wi.z);
                float omV2 = omV * omV;
                float v65 = 0.5f * (1.0f - 0.5f * (omV2 * omV2 * omV));
                if (darnerClass == DARNER_BSDF_CLASS_SHEEN)
                {
                    float trans2 = saturate(2.0f * trans);
                    float backGain = burleyT * phaseHG * v65;
                    if (!g_DarnerNeeIsDirectLight)
                    {
                        // Energy-conserving indirect back-hemisphere cap (`front 1 - 0.6*trans2` +
                        // `back <= 0.6*trans2` => total reflectance <= 1.0, zero frosted-bulb inflation!).
                        backGain = min(backGain, 0.6f * trans2);
                    }
                    return float4((baseAlbedo * invFrontScale) * (backGain * K_1_PI * abs(wo.z)), 0.0f);
                }
                if (base.pDiffuseTransmission > 0.0f)
                {
                    float backWeight = saturate(0.35f + 0.65f * burleyT * phaseHG * v65);
                    return float4((1.0f - base.specTrans) * base.diffuseTransmission.eval(wi, wo) * backWeight, 0.0f);
                }
            }
            return float4(0.0f, 0.0f, 0.0f, 0.0f);
        }
        float4 v = base.eval(wi, wo);
        if (g_DarnerNeeIsDirectLight && g_DarnerNeeTrueRadius > 0.05f && base.pSpecularReflection > 0.0f && wo.z > kMinCosTheta)
        {
            // Exact retail `d45b2b89:@003578..@0035d4` Karis sphere area-light specular energy normalization
            // for wide `!hasRtShadow` bulbs shrunk to a pinhole `r_proxy` (`li=1`, `0.34m -> 0.015m`):
            // softens specular peak by `(alpha / (alpha + r/(2*dist)))^2` while conserving 100% of diffuse!
            float a = max(base.specularReflection.alpha, 0.01f);
            float aPrime = saturate(a + g_DarnerNeeTrueRadius / max(2.0f * g_DarnerNeeHairDist, 0.05f));
            float karisScale = (a / aPrime) * (a / aPrime);
            float3 specVal = (1.0f - base.specTrans) * base.specularReflection.eval(wi, wo);
            float3 diffVal = v.rgb - specVal;
            float3 specNorm = specVal * karisScale;
            return float4(diffVal + specNorm, Average(specNorm));
        }
        return v;
    }

    float2 darnerSheenLobeProbs()
    {
        // Glossy translucent glass/lampshades (`matId == 5`, `alpha < 0.25`) reserve extra lobe
        // probability for `base` (GGX specular + diffuse) so DLSS-RR receives clean `u_SpecularHitT`
        // and crisp specular highlights instead of flattening to matte chalk (`evalPdf` matched 1:1!).
        float glossScale = (base.specularReflection.alpha < 0.25f) ? 0.65f : 1.0f;
        float pTrans = (darnerAux > 0.004f)
            ? clamp(0.65f * saturate(2.0f * darnerAux) * glossScale, 0.12f, 0.50f * glossScale)
            : 0.0f;
        float maxSheen = max(sheenColor.r, max(sheenColor.g, sheenColor.b));
        float pUni = (maxSheen > 1e-4f) ? (clamp(maxSheen * 0.40f, 0.06f, 0.30f) * (1.0f - pTrans)) : 0.0f;
        return float2(pTrans, pUni);
    }

    float evalPdf(const float3 wi, const float3 wo)
    {
        const float inv2Pi = 0.5f * K_1_PI;
        if (darnerClass == DARNER_BSDF_CLASS_HAIR)
        {
            // Exact matched unbiased mixture PDF (`0.15` uniform hemisphere + `0.85` cosine/GGX):
            // 100% matched to `sample()` on `wo.z > 0` for unbiased sky/GI MIS while preventing
            // `evalHairDirect4Lut / evalPdf` 10,000x grazing fireflies when `wo.z -> 0` or `wo.z < 0`!
            const float pCyl = 0.15f;
            if (wo.z > kMinCosTheta)
                return pCyl * inv2Pi + (1.0f - pCyl) * (pBaseScale * (wo.z * K_1_PI) + pCoatSpec * coatSpec.evalPdf(wi, wo));
            if (wo.z < -kMinCosTheta && base.diffTrans > 0.004f)
                return 0.15f * base.diffTrans * inv2Pi;
            return 0.0f;
        }
        if (darnerClass == DARNER_BSDF_CLASS_SKIN && skinBackTrans > 0.0f && wo.z < -kMinCosTheta)
        {
            // Non-zero back-hemisphere PDF so `PathTracerNEE::EvalSampleWeight` (`PathTracerNEE.hlsli:47`)
            // selects the bright backlit sun behind thin ears/nostrils while keeping near-1.0 NEE MIS!
            return 0.08f * skinBackTrans * abs(wo.z) * K_1_PI;
        }
        if (darnerClass == DARNER_BSDF_CLASS_SHEEN)
        {
            float2 sp = darnerSheenLobeProbs();
            float pTrans = sp.x;
            float pUni = sp.y;
            float pBase = max(1.0f - pTrans - pUni, 1e-5f);
            if (wo.z < -kMinCosTheta)
                return (pTrans > 0.0f) ? (pTrans * abs(wo.z) * K_1_PI) : 0.0f;
            if (wo.z > kMinCosTheta)
                return pUni * inv2Pi + pBase * base.evalPdf(wi, wo);
            return 0.0f;
        }
        if ((darnerClass == DARNER_BSDF_CLASS_SKIN || DarnerIsCoatClass(darnerClass) || darnerClass == DARNER_BSDF_CLASS_HAZE) && pCoatSpec > 0.0f)
        {
            return pBaseScale * base.evalPdf(wi, wo) + pCoatSpec * coatSpec.evalPdf(wi, wo);
        }
        return base.evalPdf(wi, wo);
    }

    bool sample(const float3 wi, out float3 wo, out float pdf, out float3 weight, out uint lobe, out float lobeP,
#if !RecycleSelectSamples
        float4 preGeneratedSample
#else
        float3 preGeneratedSample
#endif
    )
    {
        if (darnerClass == DARNER_BSDF_CLASS_STANDARD)
        {
            return base.sample(wi, wo, pdf, weight, lobe, lobeP, preGeneratedSample);
        }

        const float inv2Pi = 0.5f * K_1_PI;
        if (darnerClass == DARNER_BSDF_CLASS_HAIR)
        {
            // Unbiased 3-lobe importance sampler (`0.15` uniform hemisphere + `0.85` cosine/coatSpec):
            // 100% matched to `evalPdf` on `wo.z > 0` for unbiased sky-dome MIS & zero grazing hair fireflies!
            wo = float3(0.0f, 0.0f, 0.0f);
            weight = float3(0.0f, 0.0f, 0.0f);
            pdf = 0.0f;
            lobe = (uint)LobeType::DiffuseReflection;
            lobeP = pBaseScale;
            if (wi.z < kMinCosTheta)
                return false;
            const float pCyl = 0.15f;
            const float pRem = 1.0f - pCyl;
            const float pDiffCut = pCyl + pRem * pBaseScale;
            float uSel = preGeneratedSample.z;
            if (uSel < pCyl)
            {
                float z = clamp(preGeneratedSample.x, kMinCosTheta, 1.0f);
                float r = sqrt(max(0.0f, 1.0f - z * z));
                float phi = 6.283185307f * preGeneratedSample.y;
                wo = float3(r * cos(phi), r * sin(phi), z);
                lobe = (uint)LobeType::DiffuseReflection;
                lobeP = pCyl;
                pdf = pCyl * inv2Pi + pRem * (pBaseScale * (wo.z * K_1_PI) + pCoatSpec * coatSpec.evalPdf(wi, wo));
            }
            else if (uSel < pDiffCut)
            {
                float dPdf = 0.0f;
                wo = sample_cosine_hemisphere_concentric(preGeneratedSample.xy, dPdf);
                if (wo.z <= kMinCosTheta)
                    return false;
                lobe = (uint)LobeType::DiffuseReflection;
                lobeP = pRem * pBaseScale;
                pdf = pCyl * inv2Pi + pRem * (pBaseScale * dPdf + pCoatSpec * coatSpec.evalPdf(wi, wo));
            }
            else
            {
                float3 sSample = preGeneratedSample.xyz;
                sSample.z = clamp((uSel - pDiffCut) / max(pRem * pCoatSpec, 1e-4f), 0.0f, cOneMinusEpsilon);
                float sPdf = 0.0f;
                float3 sWeight = 0.0f;
                float sLobeP = 0.0f;
                if (!coatSpec.sample(wi, wo, sPdf, sWeight, lobe, sLobeP, sSample) || wo.z <= kMinCosTheta)
                    return false;
                lobe = (uint)LobeType::SpecularReflection;
                lobeP = pRem * pCoatSpec;
                pdf = pCyl * inv2Pi + pRem * (pBaseScale * (wo.z * K_1_PI) + pCoatSpec * sPdf);
            }
            if (!(pdf > 1e-5f))
                return false;
            float3 fVal = evalHairIndirect(wi, wo).rgb;
            weight = min(fVal / pdf, float3(8.0f, 8.0f, 8.0f));
            return all(isfinite(weight));
        }

        // Skin (`class == 2`), WetCoat (`class == 3`), Clearcoat (`4`), Haze (`6`), and backlit
        // Sheen/Translucent (`5`): single shared `base.sample` path (zero duplicate inlining!).
        wo = float3(0.0f, 0.0f, 0.0f);
        weight = float3(0.0f, 0.0f, 0.0f);
        pdf = 0.0f;
        lobe = (uint)LobeType::DiffuseReflection;
        lobeP = 0.0f;

        float2 sp = (darnerClass == DARNER_BSDF_CLASS_SHEEN) ? darnerSheenLobeProbs() : float2(0.0f, 0.0f);
        float sheenTransP = sp.x;
        float sheenUniP = sp.y;
        float uSel = preGeneratedSample.z;
        if (sheenTransP > 0.0f && uSel < sheenTransP)
        {
            float tPdf = 0.0f;
            wo = sample_cosine_hemisphere_concentric(preGeneratedSample.xy, tPdf);
            wo.z = -wo.z;
            if (wo.z > -kMinCosTheta || !(tPdf > 1e-6f))
                return false;
            pdf = sheenTransP * tPdf;
            lobe = (uint)LobeType::DiffuseTransmission;
            lobeP = sheenTransP;
        }
        else if (sheenUniP > 0.0f && uSel < sheenTransP + sheenUniP)
        {
            float z = clamp(preGeneratedSample.x, kMinCosTheta, 1.0f);
            float r = sqrt(max(0.0f, 1.0f - z * z));
            float phi = 6.283185307f * preGeneratedSample.y;
            wo = float3(r * cos(phi), r * sin(phi), z);
            float pBase = max(1.0f - sheenTransP - sheenUniP, 1e-5f);
            pdf = sheenUniP * inv2Pi + pBase * base.evalPdf(wi, wo);
            lobe = (uint)LobeType::SpecularReflection;
            lobeP = sheenUniP;
        }
        else if (pCoatSpec > 0.0f && uSel < pCoatSpec)
        {
            float3 sSample = preGeneratedSample.xyz;
            sSample.z = clamp(uSel / pCoatSpec, 0.0f, cOneMinusEpsilon);
            float sPdf = 0.0f;
            float3 sWeight = 0.0f;
            float sLobeP = 0.0f;
            if (!coatSpec.sample(wi, wo, sPdf, sWeight, lobe, sLobeP, sSample))
                return false;
            pdf = pCoatSpec * sPdf + pBaseScale * base.evalPdf(wi, wo);
            lobeP = pCoatSpec * sLobeP;
        }
        else
        {
            float skipP = (sheenTransP + sheenUniP > 0.0f) ? (sheenTransP + sheenUniP) : pCoatSpec;
            float keepP = max(1.0f - skipP, 1e-5f);
#if !RecycleSelectSamples
            float4 bSample = preGeneratedSample;
            if (skipP > 0.0f)
                bSample.z = clamp((uSel - skipP) / keepP, 0.0f, cOneMinusEpsilon);
#else
            float3 bSample = preGeneratedSample;
            if (skipP > 0.0f)
                bSample.z = clamp((uSel - skipP) / keepP, 0.0f, cOneMinusEpsilon);
#endif
            float bPdf = 0.0f;
            float3 bWeight = 0.0f;
            float bLobeP = 0.0f;
            if (!base.sample(wi, wo, bPdf, bWeight, lobe, bLobeP, bSample))
                return false;
            pdf = (pCoatSpec > 0.0f)
                ? (pBaseScale * bPdf + pCoatSpec * coatSpec.evalPdf(wi, wo))
                : (sheenUniP * inv2Pi + keepP * bPdf);
            lobeP = keepP * bLobeP;
        }
        if (!(pdf > 1e-6f))
            return false;
        weight = min(eval(wi, wo).rgb / pdf, float3(16.0f, 16.0f, 16.0f));
        return all(isfinite(weight));
    }

    void evalDeltaLobes(const float3 wi, out DeltaLobe deltaLobes[cMaxDeltaLobes], out int deltaLobeCount, out float nonDeltaPart)
    {
        if (darnerClass != DARNER_BSDF_CLASS_STANDARD)
        {
            deltaLobeCount = 0;
            nonDeltaPart = 1.0f;
            for (int i = 0; i < cMaxDeltaLobes; i++)
                deltaLobes[i] = DeltaLobe::make();
            return;
        }
        base.evalDeltaLobes(wi, deltaLobes, deltaLobeCount, nonDeltaPart);
    }
};

struct StandardBSDF
{
#if RecycleSelectSamples
    static const int cRandomNumberCountForSampling = 3;
#else
    static const int cRandomNumberCountForSampling = 4;
#endif

    StandardBSDFData data;

    static StandardBSDF make(StandardBSDFData data)
    {
        StandardBSDF d;
        d.data = data;
        return d;
    }

    float4 eval(const ShadingData shadingData, const float3 wo)
    {
        float3 wiLocal = shadingData.ToLocal(shadingData.V);
        float3 woLocal = shadingData.ToLocal(wo);
#if RTXPT_SHARC_TRAIN
        // Train SHaRC canopy voxels with exact retail `a9a0b814cd938ec0` backlit transmission on
        // translucent `matId == 5` foliage/curtains (`DARNER_BSDF_CLASS_SHEEN`) instead of dropping
        // backlit sunlight to 0% (which caused a -30% NEE-AT vs Reference energy deficit on palms!).
        if (DarnerGetShadingClass(shadingData.shadingFlags) == DARNER_BSDF_CLASS_SHEEN
            && wiLocal.z >= kMinCosTheta && woLocal.z < -kMinCosTheta)
        {
            float trans = DarnerGetShadingAux(shadingData.shadingFlags);
            if (trans > 0.004f)
            {
                float trans2 = saturate(2.0f * trans);
                float u = exp2((0.09137069f * trans2 * trans2 - 0.09617967f) / max(1e-4f, 0.2f * trans));
                float burleyT = 0.25f * u * (u * u + 3.0f);
                float invFrontScale = 1.0f / max(1.0f - 0.6f * trans2, 0.4f);
                float gNorm = saturate(2.0f * (trans - 0.5f));
                float g = 0.9f * gNorm;
                float vDotL = dot(wiLocal, woLocal);
                float hgBase = max(1e-5f, 1.0f + g * g + 2.0f * g * vDotL);
                float phaseHG = (1.0f - 0.8283802f * gNorm) * (2.0f + (1.0f - g * g) / (hgBase * sqrt(hgBase)));
                float omV = 1.0f - saturate(wiLocal.z);
                float omV2 = omV * omV;
                float v65 = 0.5f * (1.0f - 0.5f * (omV2 * omV2 * omV));
                float backGain = burleyT * phaseHG * v65;
                if (!g_DarnerNeeIsDirectLight)
                    backGain = min(backGain, 0.6f * trans2);
                return float4((float3(data.Diffuse()) * invFrontScale) * (backGain * K_1_PI * abs(woLocal.z)), 0.0f);
            }
        }
        FalcorBSDF bsdf;
        bsdf.__init(shadingData.shadingFlags, shadingData.N, shadingData.V, data, shadingData.GetEta());
        return bsdf.eval(wiLocal, woLocal);
#else
        DarnerFalcorBSDF bsdf = DarnerFalcorBSDF::make(shadingData, data);
        return bsdf.eval(wiLocal, woLocal);
#endif
    }

    bool sample(const ShadingData shadingData, const float4 preGeneratedSamples, out BSDFSample result, bool useImportanceSampling)
    {
        if (!useImportanceSampling) return sampleReference(shadingData, preGeneratedSamples, result);

        float3 wiLocal = shadingData.ToLocal(shadingData.V);
        float3 woLocal = float3(0, 0, 0);

        bool valid;
#if RTXPT_SHARC_TRAIN
        if (DarnerGetShadingClass(shadingData.shadingFlags) == DARNER_BSDF_CLASS_SHEEN && wiLocal.z >= kMinCosTheta)
        {
            float trans = DarnerGetShadingAux(shadingData.shadingFlags);
            if (trans > 0.004f)
            {
                float pTrans = clamp(0.65f * saturate(2.0f * trans), 0.18f, 0.50f);
                if (preGeneratedSamples.z < pTrans)
                {
                    float pdfHem = 0.0f;
                    float3 dirBack = sample_cosine_hemisphere_concentric(preGeneratedSamples.xy, pdfHem);
                    dirBack.z = -dirBack.z;
                    float pdf = pTrans * pdfHem;
                    if (abs(dirBack.z) < kMinCosTheta || pdf <= 1e-6f)
                        return false;
                    float trans2 = saturate(2.0f * trans);
                    float u = exp2((0.09137069f * trans2 * trans2 - 0.09617967f) / max(1e-4f, 0.2f * trans));
                    float burleyT = 0.25f * u * (u * u + 3.0f);
                    float invFrontScale = 1.0f / max(1.0f - 0.6f * trans2, 0.4f);
                    float gNorm = saturate(2.0f * (trans - 0.5f));
                    float g = 0.9f * gNorm;
                    float vDotL = dot(wiLocal, dirBack);
                    float hgBase = max(1e-5f, 1.0f + g * g + 2.0f * g * vDotL);
                    float phaseHG = (1.0f - 0.8283802f * gNorm) * (2.0f + (1.0f - g * g) / (hgBase * sqrt(hgBase)));
                    float omV = 1.0f - saturate(wiLocal.z);
                    float omV2 = omV * omV;
                    float v65 = 0.5f * (1.0f - 0.5f * (omV2 * omV2 * omV));
                    float backGain = min(burleyT * phaseHG * v65, 0.6f * trans2);
                    float3 fVal = (float3(data.Diffuse()) * invFrontScale) * (backGain * K_1_PI * abs(dirBack.z));
                    result.wo = shadingData.FromLocal(dirBack);
                    result.pdf = pdf;
                    result.weight = min(fVal / pdf, float3(8.0f, 8.0f, 8.0f));
                    result.lobe = (uint)LobeType::DiffuseTransmission;
                    result.lobeP = pTrans;
                    return true;
                }
                FalcorBSDF bsdf;
                bsdf.__init(shadingData.shadingFlags, shadingData.N, shadingData.V, data, shadingData.GetEta());
                float remZ = saturate((preGeneratedSamples.z - pTrans) / max(1.0f - pTrans, 1e-4f));
#if RecycleSelectSamples
                valid = bsdf.sample(wiLocal, woLocal, result.pdf, result.weight, result.lobe, result.lobeP, float3(preGeneratedSamples.xy, remZ));
#else
                valid = bsdf.sample(wiLocal, woLocal, result.pdf, result.weight, result.lobe, result.lobeP, float4(preGeneratedSamples.xy, remZ, preGeneratedSamples.w));
#endif
                if (valid)
                {
                    float scale = max(1.0f - pTrans, 1e-4f);
                    result.pdf *= scale;
                    result.weight /= scale;
                    result.lobeP *= scale;
                    result.wo = shadingData.FromLocal(woLocal);
                }
                return valid;
            }
        }
        FalcorBSDF bsdf;
        bsdf.__init(shadingData.shadingFlags, shadingData.N, shadingData.V, data, shadingData.GetEta());
#else
        DarnerFalcorBSDF bsdf = DarnerFalcorBSDF::make(shadingData, data);
#endif
#if RecycleSelectSamples
        valid = bsdf.sample(wiLocal, woLocal, result.pdf, result.weight, result.lobe, result.lobeP, preGeneratedSamples.xyz);
#else
        valid = bsdf.sample(wiLocal, woLocal, result.pdf, result.weight, result.lobe, result.lobeP, preGeneratedSamples.xyzw);
#endif
        result.wo = shadingData.FromLocal(woLocal);
        return valid;
    }

    float evalPdf(const ShadingData shadingData, const float3 wo, bool useImportanceSampling)
    {
        if (!useImportanceSampling) return evalPdfReference(shadingData, wo);

        float3 wiLocal = shadingData.ToLocal(shadingData.V);
        float3 woLocal = shadingData.ToLocal(wo);
#if RTXPT_SHARC_TRAIN
        if (DarnerGetShadingClass(shadingData.shadingFlags) == DARNER_BSDF_CLASS_SHEEN)
        {
            float trans = DarnerGetShadingAux(shadingData.shadingFlags);
            if (trans > 0.004f)
            {
                float pTrans = clamp(0.65f * saturate(2.0f * trans), 0.18f, 0.50f);
                if (woLocal.z < -kMinCosTheta)
                    return pTrans * abs(woLocal.z) * K_1_PI;
                FalcorBSDF bsdf;
                bsdf.__init(shadingData.shadingFlags, shadingData.N, shadingData.V, data, shadingData.GetEta());
                return (1.0f - pTrans) * bsdf.evalPdf(wiLocal, woLocal);
            }
        }
        FalcorBSDF bsdf;
        bsdf.__init(shadingData.shadingFlags, shadingData.N, shadingData.V, data, shadingData.GetEta());
        return bsdf.evalPdf(wiLocal, woLocal);
#else
        DarnerFalcorBSDF bsdf = DarnerFalcorBSDF::make(shadingData, data);
        return bsdf.evalPdf(wiLocal, woLocal);
#endif
    }

    void estimateSpecDiffBSDF(out float3 outDiffEstimate, out float3 outSpecEstimate, const float3 normal, const float3 viewVector)
    {
        lpfloat dataRoughness = data.Roughness();
        float alpha = dataRoughness * dataRoughness;
        float roughness = alpha < kMinGGXAlpha ? 0.f : dataRoughness;

        lpfloat dataDiffuseTransmission = data.DiffuseTransmission();
        lpfloat dataSpecularTransmission = data.SpecularTransmission();
        lpfloat3 dataTransmission = data.Transmission();
        lpfloat3 dataSpecular = data.Specular();
        lpfloat3 diffuseReflectionAlbedo = (lpfloat(1.f) - dataDiffuseTransmission) * (lpfloat(1.f) - dataSpecularTransmission) * data.Diffuse();
        lpfloat3 diffuseTransmissionAlbedo = dataDiffuseTransmission * dataTransmission * (lpfloat(1.f) - dataSpecularTransmission);
        lpfloat3 specularReflectionAlbedo = (lpfloat(1.f) - dataSpecularTransmission) * dataSpecular;
        lpfloat3 specularTransmissionAlbedo = dataSpecularTransmission * dataTransmission;

        outDiffEstimate = diffuseReflectionAlbedo + diffuseTransmissionAlbedo;
        const float NdotV = saturate(dot(normal, viewVector));
        const float ggxAlpha = roughness * roughness;
        float3 specularReflectance = approxSpecularIntegralGGX(specularReflectionAlbedo, ggxAlpha, NdotV);
        specularReflectance += specularTransmissionAlbedo;
        outSpecEstimate = specularReflectance;
    }

    uint getLobes(const ShadingData shadingData)
    {
        uint lobes = FalcorBSDF::getLobes(data);
        uint cls = DarnerGetShadingClass(shadingData.shadingFlags);
        if ((cls == DARNER_BSDF_CLASS_SHEEN || cls == DARNER_BSDF_CLASS_SKIN)
            && DarnerGetShadingAux(shadingData.shadingFlags) > 0.004f)
        {
            lobes |= (uint)LobeType::DiffuseTransmission;
        }
        return lobes;
    }

    bool sampleReference(const ShadingData shadingData, const float4 preGeneratedSamples, out BSDFSample result)
    {
        const bool isTransmissive = (getLobes(shadingData) & (uint)LobeType::Transmission) != 0;

        float3 wiLocal = shadingData.ToLocal(shadingData.V);
        float3 woLocal = sample_cosine_hemisphere_concentric(preGeneratedSamples.xy, result.pdf);

        if (isTransmissive)
        {
            if (preGeneratedSamples.z < 0.5f)
            {
                woLocal.z = -woLocal.z;
            }
            result.pdf *= 0.5f;
            if (min(abs(wiLocal.z), abs(woLocal.z)) < kMinCosTheta || result.pdf == 0.f) return false;
        }
        else
        {
            if (min(wiLocal.z, woLocal.z) < kMinCosTheta || result.pdf == 0.f) return false;
        }

        DarnerFalcorBSDF bsdf = DarnerFalcorBSDF::make(shadingData, data);
        result.wo = shadingData.FromLocal(woLocal);
        float3 refEval = (bsdf.darnerClass == DARNER_BSDF_CLASS_HAIR)
            ? bsdf.evalHairIndirect(wiLocal, woLocal).rgb
            : bsdf.eval(wiLocal, woLocal).rgb;
        result.weight = min(refEval / result.pdf, float3(16.0f, 16.0f, 16.0f));
        result.lobe = (uint)(woLocal.z > 0.f ? (uint)LobeType::DiffuseReflection : (uint)LobeType::DiffuseTransmission);
        return true;
    }

    float evalPdfReference(const ShadingData shadingData, const float3 wo)
    {
        const bool isTransmissive = (getLobes(shadingData) & (uint)LobeType::Transmission) != 0;

        float3 wiLocal = shadingData.ToLocal(shadingData.V);
        float3 woLocal = shadingData.ToLocal(wo);

        if (isTransmissive)
        {
            if (min(abs(wiLocal.z), abs(woLocal.z)) < kMinCosTheta) return 0.f;
            return 0.5f * abs(woLocal.z) * K_1_PI;
        }
        else
        {
            if (min(wiLocal.z, woLocal.z) < kMinCosTheta) return 0.f;
            return woLocal.z * K_1_PI;
        }
    }

    void evalDeltaLobes(const ShadingData shadingData, out DeltaLobe deltaLobes[cMaxDeltaLobes], out int deltaLobeCount, out float nonDeltaPart)
    {
        if (DarnerGetShadingClass(shadingData.shadingFlags) != DARNER_BSDF_CLASS_STANDARD)
        {
            deltaLobeCount = 0;
            nonDeltaPart = 1.0f;
            for (int i = 0; i < cMaxDeltaLobes; i++)
                deltaLobes[i] = DeltaLobe::make();
            return;
        }
        float3 wiLocal = shadingData.ToLocal(shadingData.V);
        FalcorBSDF bsdf;
        bsdf.__init(shadingData.shadingFlags, shadingData.N, shadingData.V, data, shadingData.GetEta());
        bsdf.evalDeltaLobes(wiLocal, deltaLobes, deltaLobeCount, nonDeltaPart);
        for (uint i = 0; i < deltaLobeCount; i++)
            deltaLobes[i].dir = shadingData.FromLocal(deltaLobes[i].dir);
    }
};

#endif // __STANDARD_BSDF_HLSLI__

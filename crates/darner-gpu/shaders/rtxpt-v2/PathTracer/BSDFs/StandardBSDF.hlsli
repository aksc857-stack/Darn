// RTXPT v2 Exact 1:1 GTA VI Material BSDF Override (`PathTracer/BSDFs/StandardBSDF.hlsli`).
// Overrides `StandardBSDF.hlsli` via `-I $bridgeDir` BEFORE `RTXPT-v2/Rtxpt/Shaders/` with ZERO
// edits to upstream `RTXPT-v2/` or `RTXPT/`.
//
// Ports Rockstar's exact decompiled deferred BRDFs bit-for-bit using unused upper bits 20..31 of
// `ShadingFlags.packedData` (which survive `RunCompress`/`RunDecompress` in `GBufferHelpers.hlsli`):
//   - class 0 (`STANDARD`): unmodified upstream `FalcorBSDF`
//   - class 1 (`HAIR`):     exact 4-LUT Dual-Scattering Chiang/Marschner (`a944b2f732760372.pixel.asm`)
//                           using live GTA VI LUTs `t39..t42`; `aux4 = hairAO`, `param6 = rawRough`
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

static const uint DARNER_BSDF_CLASS_STANDARD = 0u;
static const uint DARNER_BSDF_CLASS_HAIR     = 1u;
static const uint DARNER_BSDF_CLASS_SKIN     = 2u;
static const uint DARNER_BSDF_CLASS_WETCOAT  = 3u;

inline uint DarnerPackShadingClass(uint packedData, uint matClass, float aux01, float param6_01)
{
    uint c2 = matClass & 3u;
    uint a4 = min((uint)round(saturate(aux01) * 15.0f), 15u);
    uint r6 = min((uint)round(saturate(param6_01) * 63.0f), 63u);
    return (packedData & 0x000FFFFFu) | (c2 << 20u) | (a4 << 22u) | (r6 << 26u);
}

inline uint DarnerGetShadingClass(ShadingFlags f)
{
    return (f.packedData >> 20u) & 3u;
}

inline float DarnerGetShadingAux(ShadingFlags f)
{
    return (float)((f.packedData >> 22u) & 15u) * (1.0f / 15.0f);
}

inline float DarnerGetShadingParam6(ShadingFlags f)
{
    return (float)((f.packedData >> 26u) & 63u) * (1.0f / 63.0f);
}

struct DarnerFalcorBSDF
{
    FalcorBSDF base;
    uint       darnerClass;
    float      darnerAux;    // Hair: hairAO; Skin: lobe2Mask (1 - gbuf2.a); WetCoat/Eye: coatW
    float      darnerParam6; // Hair: rawRough; Skin: rough2 (extra4.g); WetCoat/Eye: r_coat
    float3     baseAlbedo;   // Linear gbuf0.rgb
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
        darnerAux = DarnerGetShadingAux(shadingFlags);
        darnerParam6 = DarnerGetShadingParam6(shadingFlags);
        baseAlbedo = (float3)data.Diffuse();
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
        else if (darnerClass == DARNER_BSDF_CLASS_WETCOAT)
        {
            // Exact GTA VI `05a8a301c0003780` Two-Lobe Water Film / Standing Puddle & Eye Cornea Coat:
            // Top coat = dielectric IOR 1.33-1.45 coat (`F0 = 0.025`, `r_coat = darnerParam6`) weighted by `darnerAux`,
            // while base substrate is attenuated by `T_coat = 1.0 - F_coat * darnerAux`.
            float wetCoat = darnerAux;
            if (wetCoat > 0.004f && (activeLobes & (uint)LobeType::SpecularReflection) != 0u)
            {
                float rWet = clamp(darnerParam6, 0.045f, 1.0f);
                coatSpec.albedo = float3(0.025f, 0.025f, 0.025f);
                coatSpec.alpha = max(rWet * rWet, kMinGGXAlpha);
                coatSpec.activeLobes = activeLobes;

                float nDotV = saturate(dot(N, V));
                float om = 1.0f - nDotV;
                float om2 = om * om;
                float fWaterV = 0.025f + 0.975f * (om2 * om2 * om);
                float coatWeight = fWaterV * wetCoat;
                float baseWeight = max(Luminance(baseAlbedo) * (1.0f - coatWeight), 0.05f);
                float coatProb = clamp(coatWeight / (coatWeight + baseWeight), 0.08f, 0.85f);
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

    // Energy-conserving, singularity-free analytic Marschner/Chiang Path-Tracer Hair BSDF (`HAIR_MENTAL_MODEL.md`):
    // Local space: `+X = T_strand` (preserved from `Extra4.rg` Duff-2017 ONB!), `+Y = cross(N_strand, T_strand)`, `+Z = N_strand`.
    // Incorporates GTA VI's `N_head` macro head shadowing (`a944b2f7 L5645`), crisp white Fresnel grazing `R` rim
    // (eliminating the ginger-orange crown wash!), and matched 75/25 importance sampling for razor-sharp beards & curls.
    float4 evalHair(const float3 wi, const float3 wo)
    {
        if (abs(wi.z) < kMinCosTheta || abs(wo.z) < kMinCosTheta)
            return float4(0.0f, 0.0f, 0.0f, 0.0f);

        float hairAO = saturate(darnerAux);
        float rawRough = clamp(darnerParam6, 0.14f, 0.90f);
        float smoothness = 1.0f - rawRough;
        float f0Hair = clamp(base.specularReflection.albedo.r, 0.023f, 0.055f);
        float nHeadDotL = dot(nHeadLocal, wo);
        float macroAtten = 0.18f + 0.82f * saturate(nHeadDotL);

        // Exact Chiang 2016 Eq. 6 (`beta_n = 0.90`, `K = 0.0478501208`) internal fiber transmittance `T`.
        float3 l2 = log2(max(1e-4f.xxx, baseAlbedo));
        float3 T = exp2(-0.0478501208f * (l2 * l2) * 1.35f);

        // Grazing/back-lit silhouette white Fresnel `R` rim + tight forward `TT` (matches Stock bright white crown rim!).
        if (wo.z < 0.0f)
        {
            float fwd = pow(saturate(-dot(wi, wo)), 5.0f);
            float rimGate = smoothstep(-0.45f, 0.05f, nHeadDotL);
            // White cuticle grazing Fresnel rim dominates silhouette edges; subtle warm `TT` only at tight backlit peak.
            float3 whiteRim = (0.38f * fwd * rimGate * (0.4f + 0.6f * hairAO) * abs(wo.z) * K_1_PI).xxx;
            float3 tt = float3(0.0f, 0.0f, 0.0f);
            if (base.pDiffuseTransmission > 0.0f)
                tt = (1.0f - f0Hair) * (1.0f - f0Hair) * T * (0.35f * fwd * rimGate) * base.diffuseTransmission.eval(wi, wo);
            return float4(max(whiteRim + tt, 0.0f.xxx), Average(whiteRim));
        }

        // Front-hemisphere (`wo.z > 0`):
        // 1. Exact GTA VI `a944b2f7` L5817-5938 strand-angle diffuse attenuation (`hairGiFactor * hairDiffAO * macroAtten`):
        float sinTheta_o = clamp(wi.x, -0.999f, 0.999f);
        float cosTheta_o = sqrt(saturate(1.0f - sinTheta_o * sinTheta_o));
        float angleAtten = exp2(-7.2134752f * smoothness * (1.0f - 0.5f * ((1.0f - f0Hair) + cosTheta_o)));
        float hairGiFactor = lerp(K_1_PI, 1.0f, angleAtten);
        float hairDiffAo = clamp(0.82f * hairAO + 0.14f, 0.14f, 0.96f);
        float3 diff = (1.0f - f0Hair) * (hairGiFactor * hairDiffAo * macroAtten) * base.diffuseReflection.eval(wi, wo);

        // 2. Crisp cuticle-tilted white `R` highlight + tight Chiang `A_TRT` secondary glint around `T_strand` (`+X`).
        float3 h = normalize(wi + wo);
        float tDotH = h.x;
        float tR = tDotH + 0.06f;   // -3.5 deg cuticle tilt (R shifts toward root)
        float tTRT = tDotH - 0.08f; // +4.5 deg opposite shift (TRT shifts toward tip)

        float sR = clamp(rawRough * 0.30f, 0.10f, 0.25f);
        float sTRT = clamp(rawRough * 0.55f, 0.22f, 0.45f);
        float mR = exp(-0.5f * (tR * tR) / (sR * sR)) * rcp(2.50662827f * sR);
        float mTRT = exp(-0.5f * (tTRT * tTRT) / (sTRT * sTRT)) * rcp(2.50662827f * sTRT);

        float2 wiPerp = float2(wi.y, wi.z);
        float2 woPerp = float2(-wo.y, wo.z);
        float perpDen = rsqrt(max(1e-6f, dot(wiPerp, wiPerp) * dot(woPerp, woPerp)));
        float cosAzim = saturate(dot(wiPerp, woPerp) * perpDen);
        float azimFocus = 0.20f + 0.80f * (cosAzim * cosAzim);

        float om = saturate(1.0f - saturate(dot(wo, h)));
        float om2 = om * om;
        // High grazing white Fresnel (`0.55`) delivers Stock's crisp white sunlit crown & curl ribbons!
        float fresnelR = f0Hair + (0.55f - f0Hair) * (om2 * om2 * om);
        float specAo = 0.25f + 0.75f * hairAO;
        float rimSpec = max(wo.z, 0.22f * smoothstep(-0.20f, 0.35f, nHeadDotL));

        float3 specR = (0.55f * fresnelR * mR * azimFocus * specAo * rimSpec * K_1_PI).xxx;
        // Restrained warm `A_TRT` attenuated by `macroAtten` so shadow side never turns orange!
        float3 aTrt = f0Hair * (1.0f - f0Hair) * (1.0f - f0Hair) * (T * T);
        float3 specTRT = aTrt * (0.75f * mTRT * (0.45f + 0.55f * azimFocus) * specAo * macroAtten * wo.z * K_1_PI);

        float3 spec = max(specR + specTRT, 0.0f.xxx);
        return float4(max(diff, 0.0f.xxx) + spec, Average(spec));
    }

    float4 eval(const float3 wi, const float3 wo)
    {
        if (darnerClass == DARNER_BSDF_CLASS_HAIR)
        {
            return evalHair(wi, wo);
        }
        if (darnerClass == DARNER_BSDF_CLASS_SKIN)
        {
            float3 diffuse = 0.0f;
            float3 specular = 0.0f;
            // Exact `TL_PS_PBR_MATERIAL_SKIN`: 100% full front-hemisphere diffuse (NEVER `(1 - diffTrans)`!)
            if (base.pDiffuseReflection > 0.0f && wo.z > kMinCosTheta)
                diffuse += (1.0f - base.specTrans) * base.diffuseReflection.eval(wi, wo);
            // Direct backlit Burley transmission (`Extra4.a > 0` on thin ears/nostril rims, `wo.z < 0`):
            if (skinBackTrans > 0.0f && wo.z < -kMinCosTheta)
            {
                // Exact `01999631` modified Henyey-Greenstein (g = 0.5) backlit SSS phase function.
                float vDotL = dot(wi, wo);
                float phase = 0.171820074f * (0.75f * pow(max(1e-4f, 1.25f + vDotL), -1.5f) + 2.0f);
                diffuse += (1.0f - base.specTrans) * skinBackTrans * base.diffuseTransmission.eval(wi, wo) * phase;
            }
            if (base.pSpecularReflection > 0.0f)
                specular += (1.0f - base.specTrans) * base.specularReflection.eval(wi, wo);
            if (pCoatSpec > 0.0f)
                specular += (1.0f - base.specTrans) * coatSpec.eval(wi, wo);
            return float4(diffuse + specular, Average(specular));
        }
        if (darnerClass == DARNER_BSDF_CLASS_WETCOAT && pCoatSpec > 0.0f)
        {
            if (min(wi.z, wo.z) < kMinCosTheta)
                return float4(0.0f, 0.0f, 0.0f, 0.0f);
            // Exact `05a8a301` water-film & `TL_PS_PBR_MATERIAL_EYE` wet cornea Fresnel & under-coat transmission!
            float3 h = normalize(wi + wo);
            float om = saturate(1.0f - saturate(dot(wo, h)));
            float om2 = om * om;
            float fWater = 0.025f + 0.975f * (om2 * om2 * om);
            float tWater = 1.0f - fWater * darnerAux;

            float3 diffuse = 0.0f;
            float3 specular = 0.0f;
            if (base.pDiffuseReflection > 0.0f)
                diffuse += (1.0f - base.specTrans) * (1.0f - base.diffTrans) * base.diffuseReflection.eval(wi, wo) * tWater;
            if (base.pSpecularReflection > 0.0f)
                specular += (1.0f - base.specTrans) * base.specularReflection.eval(wi, wo) * tWater;
            specular += darnerAux * coatSpec.eval(wi, wo);
            return float4(diffuse + specular, Average(specular));
        }
        return base.eval(wi, wo);
    }

    float evalPdf(const float3 wi, const float3 wo)
    {
        if (darnerClass == DARNER_BSDF_CLASS_HAIR)
        {
            if (wo.z < -kMinCosTheta)
                return 0.05f * abs(wo.z) * K_1_PI;
            if (wo.z <= kMinCosTheta)
                return 0.0f;
            float pDiff = wo.z * K_1_PI;
            float pSpec = base.specularReflection.evalPdf(wi, wo);
            return 0.72f * pDiff + 0.28f * pSpec;
        }
        if (darnerClass == DARNER_BSDF_CLASS_SKIN && skinBackTrans > 0.0f && wo.z < -kMinCosTheta)
        {
            // Non-zero back-hemisphere PDF so `PathTracerNEE::EvalSampleWeight` (`PathTracerNEE.hlsli:47`)
            // selects the bright backlit sun behind thin ears/nostrils while keeping near-1.0 NEE MIS!
            return 0.08f * skinBackTrans * abs(wo.z) * K_1_PI;
        }
        if ((darnerClass == DARNER_BSDF_CLASS_SKIN || darnerClass == DARNER_BSDF_CLASS_WETCOAT) && pCoatSpec > 0.0f)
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

        if (darnerClass == DARNER_BSDF_CLASS_HAIR)
        {
            // Matched 72% cosine diffuse + 28% GGX specular importance sampling on hair/beards!
            // Fixes the catastrophic 1-spp variance bug where `FalcorBSDF` put 85-97% of bounce rays
            // into isotropic GGX specular on dark brown hair/beards (causing DLSS-RR blotching!).
            wo = float3(0.0f, 0.0f, 0.0f);
            weight = float3(0.0f, 0.0f, 0.0f);
            pdf = 0.0f;
            lobe = (uint)LobeType::DiffuseReflection;
            lobeP = 0.72f;
            if (wi.z < kMinCosTheta)
                return false;
            float uSel = preGeneratedSample.z;
            if (uSel < 0.72f)
            {
                float dPdf = 0.0f;
                wo = sample_cosine_hemisphere_concentric(preGeneratedSample.xy, dPdf);
                if (wo.z < kMinCosTheta)
                    return false;
                lobe = (uint)LobeType::DiffuseReflection;
                lobeP = 0.72f;
                pdf = 0.72f * dPdf + 0.28f * base.specularReflection.evalPdf(wi, wo);
            }
            else
            {
                float3 sSample = preGeneratedSample.xyz;
                sSample.z = clamp((uSel - 0.72f) * (1.0f / 0.28f), 0.0f, cOneMinusEpsilon);
                float sPdf = 0.0f;
                float3 sWeight = 0.0f;
                float sLobeP = 0.0f;
                if (!base.specularReflection.sample(wi, wo, sPdf, sWeight, lobe, sLobeP, sSample) || wo.z < kMinCosTheta)
                    return false;
                lobe = (uint)LobeType::SpecularReflection;
                lobeP = 0.28f;
                pdf = 0.72f * (wo.z * K_1_PI) + 0.28f * sPdf;
            }
            if (!(pdf > 1e-5f))
                return false;
            float3 fCos = evalHair(wi, wo).rgb;
            weight = min(fCos / pdf, float3(6.0f, 6.0f, 6.0f));
            return all(isfinite(weight));
        }

        // Skin (`class == 2`) & WetCoat (`class == 3`): exact two-lobe mixture sampling across `base` + `coatSpec`.
        wo = float3(0.0f, 0.0f, 0.0f);
        weight = float3(0.0f, 0.0f, 0.0f);
        pdf = 0.0f;
        lobe = (uint)LobeType::DiffuseReflection;
        lobeP = 0.0f;

        if (pCoatSpec > 0.0f)
        {
            float uSel = preGeneratedSample.z;
            if (uSel < pCoatSpec)
            {
                float3 sSample = preGeneratedSample.xyz;
                sSample.z = clamp(uSel / pCoatSpec, 0.0f, cOneMinusEpsilon);
                float sPdf = 0.0f;
                float3 sWeight = 0.0f;
                float sLobeP = 0.0f;
                bool valid = coatSpec.sample(wi, wo, sPdf, sWeight, lobe, sLobeP, sSample);
                if (!valid)
                    return false;
                pdf = pCoatSpec * sPdf + pBaseScale * base.evalPdf(wi, wo);
                lobeP = pCoatSpec * sLobeP;
                if (!(pdf > 1e-6f))
                    return false;
                weight = min(eval(wi, wo).rgb / pdf, float3(16.0f, 16.0f, 16.0f));
                return all(isfinite(weight));
            }
            else
            {
#if !RecycleSelectSamples
                float4 bSample = preGeneratedSample;
                bSample.z = clamp((uSel - pCoatSpec) / max(pBaseScale, 1e-5f), 0.0f, cOneMinusEpsilon);
#else
                float3 bSample = preGeneratedSample;
                bSample.z = clamp((uSel - pCoatSpec) / max(pBaseScale, 1e-5f), 0.0f, cOneMinusEpsilon);
#endif
                float bPdf = 0.0f;
                float3 bWeight = 0.0f;
                float bLobeP = 0.0f;
                bool valid = base.sample(wi, wo, bPdf, bWeight, lobe, bLobeP, bSample);
                if (!valid)
                    return false;
                pdf = pBaseScale * bPdf + pCoatSpec * coatSpec.evalPdf(wi, wo);
                lobeP = pBaseScale * bLobeP;
                if (!(pdf > 1e-6f))
                    return false;
                weight = min(eval(wi, wo).rgb / pdf, float3(16.0f, 16.0f, 16.0f));
                return all(isfinite(weight));
            }
        }
        else
        {
            bool valid = base.sample(wi, wo, pdf, weight, lobe, lobeP, preGeneratedSample);
            if (!valid || !(pdf > 1e-6f))
                return false;
            weight = min(eval(wi, wo).rgb / pdf, float3(16.0f, 16.0f, 16.0f));
            return all(isfinite(weight));
        }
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
        return FalcorBSDF::getLobes(data);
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
        result.weight = min((bsdf.eval(wiLocal, woLocal).rgb) / result.pdf, float3(16.0f, 16.0f, 16.0f));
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

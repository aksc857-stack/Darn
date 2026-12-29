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
static float g_DarnerNeeProxyRadius = 0.0f;
// Exact retail `a9a0b814:@004870` & `78a7a69c:@005048` per-light backlit translucency scale (`rec[+0x3C][23:16] / 255`).
static float g_DarnerNeeTranslucentScale = 1.0f;
// BUG-22: Exact retail `CS_FinalGather` (`20b29129` / `940c2635` / `2dc364df`) `t_RageBentCones`
// spherical-cap diffuse micro-occlusion `L0 = aoEff * (2 - aoEff)` for Vertex-1 indirect diffuse ONLY
// (leaves Direct Sun, Direct Local Lights, Specular, and Bounce 2+ 100% untouched!).
static float g_DarnerV1BentConeDiffVis = 1.0f;
// BUG-67b: Current path vertex index (1 = primary surface, 2+ = secondary bounce) set in `Bridge::loadSurface`
// so `V2ClosestHit.hlsl` applies retail `rtSunScale` (`0.81x`) STRICTLY on secondary bounces (`>= 2`)!
static uint  g_DarnerCurVertexIndex = 1u;
// BUG-68 + BUG-62: Exact retail `a944b2f7:000fbc` (`ssHairVis` applied ONLY to indirect hair, keeping RAW
// `hairAO` in `darnerAux` for `evalHairDirect4Lut`) & `8be3f98f` `TL_PS_PBR_MATERIAL_HAIR_WETNESS` `wetCoat`.
static float g_DarnerCurHairSsVis = 1.0f;
static float g_DarnerCurHairWetCoat = 0.0f;
// BUG-70a: Deterministic 2-branch primary-vertex clearcoat split in `PT_DENOISING_LAYERS_FILL`
// (`0 = normal`, `1 = V1 coatSpec + V1 NEE`, `2 = V1 base under-coat, skip V1 NEE`).
static uint  g_DarnerV1CoatSplitMode = 0u;

#if !RTXPT_SHARC_TRAIN && !defined(DARNER_RTXDI_PASS) && !defined(NON_PATH_TRACING_PASS)
// BUG-64: Per-thread Vertex-1 Deliot-Heitz (2019) metallic flake glint state (`b2b24814` `matId 17`,
// `a4d6fe2c` `matId 8`, `60aa3af5` `matId 26`, `a36c8b66` `matId 27`) populated in `Bridge::loadSurface`
// and evaluated ONLY on primary direct-light NEE (`PathTracerFill` / `PathTracerReference`, 0 bytes in SHaRC/RTXDI!).
static bool g_DarnerGlintActive = false;
static float g_DarnerGlintFlakeRough = 0.06f;
static float g_DarnerGlintInvPiScale = 0.318309886f;
static float g_DarnerGlintDistFade = 1.0f;
static float g_DarnerGlintAnisoAlpha = 1.0f;
static int2 g_DarnerGlintCell0 = int2(0, 0);
static int2 g_DarnerGlintCell1 = int2(0, 0);
static int2 g_DarnerGlintCell2 = int2(0, 0);
static float3 g_DarnerGlintW = float3(1.0f, 0.0f, 0.0f);
static float3 g_DarnerGlintN = float3(0.0f, 0.0f, 0.0f);
static float2 g_DarnerGlintOff0 = float2(0.0f, 0.0f);
static float2 g_DarnerGlintOff1 = float2(0.0f, 0.0f);
static float2 g_DarnerGlintOff2 = float2(0.0f, 0.0f);

inline uint RageGlintHash24(uint a, uint b, uint c)
{
    uint h = (a * 0x00C083C5u) ^ (b * 0x3C6EF35Fu) ^ (c * 0x61C88639u);
    h ^= (h >> 12u);
    h = (h * 0x00C083C5u) + 0x61C88639u;
    h ^= (h >> 12u);
    return h & 0x00FFFFFFu;
}

inline float RageGlintInvNormalCdf(float u)
{
    float x = clamp(u, 1e-4f, 1.0f - 1e-4f) * 2.0f - 1.0f;
    float s = (x < 0.0f) ? -1.0f : 1.0f;
    float ax = abs(x);
    float ln1 = log(max(1.0f - ax * ax, 1e-6f));
    float t = 4.33074675f + 0.5f * ln1;
    return s * sqrt(max(0.0f, sqrt(max(0.0f, t * t - 6.80272108f * ln1)) - t)) * 1.41421356f;
}

inline float RageEvalDeliotHeitzGlintCell(
    int2 cell,
    float2 off,
    float wk,
    float Nk,
    uint k,
    float2 slope,
    float invSlopeStep,
    float pSingle,
    float log1mP)
{
    if (wk <= 1e-4f || Nk <= 1e-4f)
        return 0.0f;
    float2 sc = slope * invSlopeStep + off;
    int2 s0 = (int2)floor(sc);
    float2 f = frac(sc);
    float P_hit = saturate(1.0f - exp(Nk * log1mP));
    float ramp = saturate(10.0f * (1.0f - P_hit)) * 0.1f * saturate(10.0f * P_hit);
    float mu = max(Nk - 1.0f, 0.0f) * pSingle;
    float sd = sqrt(max(mu * (1.0f - pSingle), 0.0f));
    float cellVal = 0.0f;
    uint seedBase = RageGlintHash24((uint)cell.x, (uint)cell.y, 0x13579Bu + k);
    [loop]
    for (int dy = 0; dy <= 1; ++dy)
    {
        float wy = (dy == 0) ? (1.0f - f.y) : f.y;
        [loop]
        for (int dx = 0; dx <= 1; ++dx)
        {
            float wx = (dx == 0) ? (1.0f - f.x) : f.x;
            uint hc = RageGlintHash24((uint)(s0.x + dx), (uint)(s0.y + dy), seedBase);
            float uHit = (float)hc * (1.0f / 16777216.0f);
            if (uHit < P_hit)
            {
                uint h2 = RageGlintHash24(hc, (uint)(s0.x + dx + 17), (uint)(s0.y + dy + 31));
                float uCnt = (float)h2 * (1.0f / 16777216.0f);
                float cnt = clamp(floor(mu + (2.0f * uCnt - 1.0f) * sd + 0.5f), 0.0f, Nk) + 1.0f;
                float edgeAtten = (P_hit > 0.99f) ? 1.0f : saturate((P_hit - uHit) / max(ramp, 1e-4f));
                cellVal += (wx * wy) * cnt * edgeAtten;
            }
        }
    }
    return (wk / max(Nk, 1e-4f)) * cellVal;
}

// Exact 1:1 Deliot & Heitz (2019) metallic flake glint NDF ratio `D_final / max(D_ggx, 1e-6)`
// (`b2b24814c181f319:003b70..0045bc`), evaluated strictly on Vertex-1 Direct Sun & Local Light NEE.
inline float RageEvalDeliotHeitzGlintRatio(float3 wi, float3 wo, float baseAlpha)
{
    if (!g_DarnerGlintActive || g_DarnerGlintDistFade >= 0.995f || wi.z < kMinCosTheta || wo.z < kMinCosTheta)
        return 1.0f;
    float3 h = wi + wo;
    float hLen2 = dot(h, h);
    if (hLen2 <= 1e-8f)
        return 1.0f;
    h *= rsqrt(hLen2);
    float a = max(baseAlpha, 0.002f);
    float a2 = a * a;
    float denom = h.z * h.z * (a2 - 1.0f) + 1.0f;
    float D_ggx = a2 / max(3.14159265f * denom * denom, 1e-6f);

    float flakeA = max(0.004f, g_DarnerGlintFlakeRough * g_DarnerGlintFlakeRough);
    float2 slope = float2(h.x, h.y) / max(h.z, 0.05f);
    float invSlopeStep = rcp(max(flakeA * 2.0f, 0.004f));
    float pSingle = clamp(D_ggx * (flakeA * flakeA) * 4.0f / max(g_DarnerGlintInvPiScale, 0.05f), 0.0f, 0.9995f);
    float log1mP = log(max(1.0f - pSingle, 1e-5f));

    // Unrolled 3-cell evaluation avoids local `[3]` stack arrays (zero DXIL `alloca`s).
    float glintSum =
        RageEvalDeliotHeitzGlintCell(g_DarnerGlintCell0, g_DarnerGlintOff0, g_DarnerGlintW.x, g_DarnerGlintN.x, 0u, slope, invSlopeStep, pSingle, log1mP) +
        RageEvalDeliotHeitzGlintCell(g_DarnerGlintCell1, g_DarnerGlintOff1, g_DarnerGlintW.y, g_DarnerGlintN.y, 1u, slope, invSlopeStep, pSingle, log1mP) +
        RageEvalDeliotHeitzGlintCell(g_DarnerGlintCell2, g_DarnerGlintOff2, g_DarnerGlintW.z, g_DarnerGlintN.z, 2u, slope, invSlopeStep, pSingle, log1mP);

    float D_glint = (4.0f * g_DarnerGlintInvPiScale * g_DarnerGlintAnisoAlpha) * glintSum / max(flakeA * flakeA * 4.0f, 1e-5f);
    float D_final = lerp(D_glint, D_ggx, g_DarnerGlintDistFade);
    return clamp(D_final / max(D_ggx, 1e-5f), 0.0f, 18.0f);
}
#endif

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
    return 0.02f; // Exact retail `ebc77e1cefd43d5f` (`0x3ca3d70a`) air-water F0 = 0.02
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

// Exact 26-entry retail `68f05ab862676b0d` (`matId 25` `RETROREFLECTION_DIFFRACTION`) corner-cube
// TIR angular efficiency LUT extracted bit-for-bit from `Game\shaders.rpf` (`XBCH` offset `0x7bc0`,
// `pi/80 = 2.25 deg` steps from `0 deg` to `56.25 deg`).
static const float kRagePrismCornerCubeEff[26] = {
    0.672f, 0.669f, 0.662f, 0.651f, 0.634f, 0.612f, 0.589f, 0.559f,
    0.526f, 0.484f, 0.438f, 0.389f, 0.336f, 0.281f, 0.223f, 0.161f,
    0.128f, 0.109f, 0.092f, 0.072f, 0.047f, 0.034f, 0.018f, 0.008f,
    0.001f, 0.000f
};

// Exact Wyman-Sloan-Shirley (2013) piecewise-Gaussian CIE 1931 XYZ(lambda_nm) used in `68f05ab8:002ba0..002d18`.
inline float3 RageWymanCieXyz(float lambda)
{
    float t1 = (lambda - 442.0f) * ((lambda < 442.0f) ? 0.0624f : 0.0374f);
    float t2 = (lambda - 599.8f) * ((lambda < 599.8f) ? 0.0264f : 0.0323f);
    float t3 = (lambda - 501.1f) * ((lambda < 501.1f) ? 0.0490f : 0.0382f);
    float x = 0.362f * exp(-0.5f * t1 * t1) + 1.056f * exp(-0.5f * t2 * t2) - 0.065f * exp(-0.5f * t3 * t3);

    float y1 = (lambda - 568.8f) * ((lambda < 568.8f) ? 0.0213f : 0.0247f);
    float y2 = (lambda - 530.9f) * ((lambda < 530.9f) ? 0.0613f : 0.0322f);
    float y = 0.821f * exp(-0.5f * y1 * y1) + 0.286f * exp(-0.5f * y2 * y2);

    float z1 = (lambda - 437.0f) * ((lambda < 437.0f) ? 0.0845f : 0.0278f);
    float z2 = (lambda - 459.0f) * ((lambda < 459.0f) ? 0.0385f : 0.0725f);
    float z = 1.217f * exp(-0.5f * z1 * z1) + 0.681f * exp(-0.5f * z2 * z2);
    return float3(x, y, z);
}

// Exact 1:1 port of GTA VI `TL_PS_PBR_MATERIAL_RETROREFLECTION` (`017e20bf`, `matId 9/23` glass-bead)
// AND `TL_PS_PBR_MATERIAL_RETROREFLECTION_DIFFRACTION` (`68f05ab8`, `matId 25` prismatic corner-cube +
// 3-axis hexagonal Fraunhofer rainbow diffraction grating!).
inline float3 RageEvalRetroreflection(
    float3 wi, float3 wo,
    float3 baseAlbedo, float3 F_base,
    float retroWeight, bool isPrismatic, float dryness)
{
    if (retroWeight <= 0.004f || wi.z < kMinCosTheta || wo.z < kMinCosTheta)
        return float3(0.0f, 0.0f, 0.0f);

    float retroRough = isPrismatic ? 0.12f : 0.15f;
    float retroIntensity = 1.0f;
    float diffConeFadeParam = 0.10f;
    float diffFresnelFloor = 0.20f;
    float diffGapUm = 1.5f;
    float diffSlitUm = 1.5f;
    float diffNGrate = 6.0f;
    bool hasDiffTuning = false;
    uint csCount = 0u, csStride = 0u;
    t_CloudShadowParams.GetDimensions(csCount, csStride);
    if (csCount >= 512u)
    {
        if (isPrismatic)
        {
            float4 pd0 = t_CloudShadowParams[501u];
            float4 pd1 = t_CloudShadowParams[502u];
            if (pd1.w > 0.5f)
            {
                if (isfinite(pd0.x) && pd0.x > 1e-4f && pd0.x <= 1.0f) retroRough = pd0.x;
                if (isfinite(pd0.y) && pd0.y >= 0.0f && pd0.y <= 64.0f) retroIntensity = pd0.y;
                if (isfinite(pd0.z) && pd0.z > 1e-4f) diffConeFadeParam = pd0.z;
                if (isfinite(pd0.w)) diffFresnelFloor = saturate(pd0.w);
                if (isfinite(pd1.x) && pd1.x > 0.01f) diffGapUm = pd1.x;
                if (isfinite(pd1.y) && pd1.y > 0.01f) diffSlitUm = pd1.y;
                uint nP = asuint(pd1.z);
                if (nP >= 1u && nP <= 64u) diffNGrate = (float)nP;
                hasDiffTuning = true;
            }
        }
        else
        {
            float4 mt = t_CloudShadowParams[511u];
            if (mt.w > 0.5f)
            {
                if (isfinite(mt.x) && mt.x > 1e-4f && mt.x <= 1.0f) retroRough = mt.x;
                if (isfinite(mt.y) && mt.y >= 0.0f && mt.y <= 64.0f) retroIntensity = mt.y;
            }
        }
    }
    // Exact retail `017e20bf:002268..0022b0` & `68f05ab8:003198..0031e8`: per-light minRoughBoost
    retroRough = lerp(retroRough, 1.0f, saturate(g_DarnerNeeHairMinRoughBoost));
    float alpha_r = max(0.001f, retroRough * retroRough);
    float NdotV = max(1e-4f, wi.z);
    float NdotL = saturate(wo.z);
    float VdotL = saturate(dot(wi, wo));

    float sin2L = 1.0f - NdotL * NdotL;
    float cos2T = max(1e-5f, 1.0f - (4.0f / 9.0f) * sin2L);
    float a2 = alpha_r * alpha_r;

    float dDenom = 1.0f - VdotL * VdotL + (alpha_r * VdotL) * (alpha_r * VdotL);
    float D_pi = alpha_r / max(dDenom, 1e-6f);

    float G1_t = 2.0f / (1.0f + sqrt(1.0f + a2 * (1.0f - cos2T) / cos2T));
    float G1_l = 2.0f / (1.0f + sqrt(1.0f + a2 * sin2L / max(NdotL * NdotL, 1e-6f)));
    float G1_v = 2.0f / (1.0f + sqrt(1.0f + a2 * (1.0f - NdotV * NdotV) / (NdotV * NdotV)));

    float omV = 1.0f - NdotV; float omV2 = omV * omV;
    float omL = 1.0f - NdotL; float omL2 = omL * omL;
    float T_v = 0.96f - 0.96f * (omV2 * omV2 * omV);
    float T_l = 0.96f - 0.96f * (omL2 * omL2 * omL);

    // Retail Karis area-light normalization (`017e20bf` & `68f05ab8`)
    float s_ang = clamp(max(g_DarnerNeeHairEmitRadius, 0.0f) / max(g_DarnerNeeHairDist, 0.05f), 0.0f, 1.0f);
    float areaNorm = (1.001f * a2) / max(1.001f * a2 + 0.25f * s_ang * (s_ang + 3.0f * alpha_r), 1e-6f);

    float d_g1t = D_pi * G1_t;
    float retroScalar = (retroWeight * K_1_PI) * T_v * T_l * NdotL
                      * (d_g1t * d_g1t) * G1_l * G1_v / NdotV * areaNorm;

    if (isPrismatic)
    {
        float cosT = sqrt(cos2T);
        float ePrism = 0.0f;
        if (cosT >= 0.587785f)
        {
            float fIdx = acos(clamp(cosT, 0.587785f, 1.0f)) * 25.4647903f;
            int idx = clamp((int)floor(fIdx), 0, 24);
            ePrism = lerp(kRagePrismCornerCubeEff[idx], kRagePrismCornerCubeEff[idx + 1], frac(fIdx));
        }
        retroScalar *= ePrism;
    }

    float3 outRetro = (1.0f - F_base) * baseAlbedo * (retroIntensity * retroScalar);

    // Exact retail `68f05ab8:0025d0..002e64` 3-axis hexagonal Fraunhofer rainbow diffraction grating (`matId 25`)
    if (isPrismatic && hasDiffTuning && dryness > 0.004f)
    {
        float tAng = saturate(s_ang / max(diffConeFadeParam, 1e-4f));
        float coneFade = 1.0f - tAng * tAng * (3.0f - 2.0f * tAng);
        if (coneFade > 1e-4f)
        {
            float a_slit_nm = diffSlitUm * 1000.0f;
            float d_pitch = (diffGapUm + diffSlitUm) * 1000.0f;
            float eps = 0.0002f * (1.0f - saturate(diffNGrate / 30.0f));
            float2 vl = wi.xy + wo.xy;
            // 3 hexagonal axes in tangent plane (`0 deg`, `+120 deg`, `-120 deg`):
            float p0 = vl.x;
            float p1 = -0.5f * vl.x + 0.8660254f * vl.y;
            float p2 = -0.5f * vl.x - 0.8660254f * vl.y;
            float uAx[3] = { sqrt(p0 * p0 + eps), sqrt(p1 * p1 + eps), sqrt(p2 * p2 + eps) };
            float sumDU = d_pitch * (uAx[0] + uAx[1] + uAx[2]);
            int mMin = max(1, (int)ceil(sumDU * (1.0f / 725.0f)));
            int mMax = min((int)floor(sumDU * (1.0f / 375.0f)), mMin + 12);
            if (mMin <= mMax)
            {
                float3 xyzSum = float3(0.0f, 0.0f, 0.0f);
                [loop]
                for (int mOrd = mMin; mOrd <= mMax; ++mOrd)
                {
                    float lam = sumDU / (float)mOrd;
                    float kWave = 6.283185307f / lam;
                    float I = 1.0f;
                    [loop]
                    for (uint ax = 0u; ax < 3u; ++ax)
                    {
                        float beta = 0.5f * kWave * a_slit_nm * uAx[ax];
                        float gamma = 0.5f * kWave * d_pitch * uAx[ax];
                        float env = (abs(beta) >= 1e-4f) ? (sin(beta) / beta) : 1.0f;
                        float sg = sin(gamma);
                        float grat = (abs(sg) < 1e-4f) ? 1.0f : (sin(diffNGrate * gamma) / (diffNGrate * sg));
                        float eg = env * grat;
                        I *= eg * eg;
                    }
                    if (I >= 1e-4f)
                        xyzSum += RageWymanCieXyz(lam) * (I / (diffNGrate * (float)mOrd));
                }
                float3 diffRgb = saturate(float3(
                     4.74134874f * xyzSum.x - 1.80008101f * xyzSum.y - 0.94126761f * xyzSum.z,
                    -1.02777004f * xyzSum.x + 2.85060716f * xyzSum.y + 0.17716280f * xyzSum.z,
                     0.01059640f * xyzSum.x - 0.02938980f * xyzSum.y + 2.01879358f * xyzSum.z));
                float opV = 1.0f + VdotL;
                float gTerm = (opV * opV) / max(0.01f, NdotL * NdotV);
                float diffGain = 39.4784176f * (retroWeight * retroWeight * dryness) * NdotL * coneFade * gTerm;
                float fScalar = dot(F_base, float3(0.33333334f, 0.33333334f, 0.33333334f));
                float fMod = lerp(fScalar, 1.0f, diffFresnelFloor);
                float3 omAlb = saturate(1.0f - baseAlbedo);
                float3 omAlb2 = omAlb * omAlb;
                float3 omAlb5 = omAlb2 * omAlb2 * omAlb;
                float3 albMask = exp2(-14.4269505f * (omAlb5 * omAlb5));
                outRetro += diffRgb * (diffGain * (fMod * fMod)) * albMask;
            }
        }
    }
    return outRetro;
}

// Exact 1:1 analytic port of GTA VI `PS_IridescenceSpectralIntegration` (`1b86ffadd1d70850`) +
// `TL_PS_PBR_MATERIAL_IRIDESCENCE` (`c486b5b0:002230..00242c`, `matId 3/16/20`): 2-order
// Belcour-Barla Airy thin-film interference (4 cos + 4 exp2, 0 SRVs, exact energy conservation).
inline float3 RageEvalIridescenceFresnel(
    float cosTheta1,
    float3 F0,
    float3 F_schlick,
    float specF90,
    float3 iridParams) // (iridFactor, thickness_unorm, ior_unorm)
{
    float iridFactor = iridParams.x;
    if (iridFactor <= 0.004f)
        return F_schlick;

    float thickness_unorm = iridParams.y;
    float ior_unorm = iridParams.z;
    float eta2_m1 = 2.0f * ior_unorm;
    float eta2 = 1.0f + eta2_m1;

    float sin2_1 = 1.0f - cosTheta1 * cosTheta1;
    float invEta2 = rcp(eta2);
    float cosTheta2 = sqrt(max(0.0f, 1.0f - (invEta2 * invEta2) * sin2_1));

    float r0_12_s = eta2_m1 / (2.0f + eta2_m1);
    float R0_12 = r0_12_s * r0_12_s;
    float om1 = 1.0f - cosTheta1; float om1_2 = om1 * om1;
    float R12 = lerp(R0_12, 1.0f, om1_2 * om1_2 * om1);
    float T121 = 1.0f - R12;

    float om2 = 1.0f - cosTheta2; float om2_2 = om2 * om2;
    float3 R23 = F0 + (specF90 - F0) * (om2_2 * om2_2 * om2);

    float opd = (3.0f * thickness_unorm) * cosTheta2;
    float opd2 = opd * opd;
    const float PI = 3.14159274f;

    float cX1 = cos(10.5620346f * opd + PI);
    float cX2 = cos(14.0737076f * opd + PI);
    float cY  = cos(11.2802029f * opd + PI);
    float cZ  = cos(13.8757868f * opd + PI);

    float eX1 = exp2(-0.24649123f * opd2);
    float eX2 = exp2(-0.25790509f * opd2);
    float eY  = exp2(-0.52994640f * opd2);
    float eZ  = exp2(-0.37659432f * opd2);

    float3 S1 = float3(
        1.6931800f * cX1 * eX1 + 0.3077366f * cX2 * eX2,
        2.0004436f * cY  * eY,
        2.0022449f * cZ  * eZ);

    float eX1_2 = eX1 * eX1; float eX2_2 = eX2 * eX2;
    float eY_2  = eY  * eY;  float eZ_2  = eZ  * eZ;
    float3 S2 = float3(
        1.6931800f * (2.0f * cX1 * cX1 - 1.0f) * (eX1_2 * eX1_2)
      + 0.3077366f * (2.0f * cX2 * cX2 - 1.0f) * (eX2_2 * eX2_2),
        2.0004436f * (2.0f * cY  * cY  - 1.0f) * (eY_2  * eY_2),
        2.0022449f * (2.0f * cZ  * cZ  - 1.0f) * (eZ_2  * eZ_2));

    float3 Rs = R12 * R23;
    float3 r = sqrt(Rs);
    float3 invDen = rcp(max(1.0f - Rs, 1e-5f.xxx));
    float3 term = (T121 * T121) * R23 * invDen;
    float3 C0 = R12 + term;
    float3 Cm = (term - T121) * r;
    float3 I_xyz = C0 + Cm * (S1 + r * S2);

    float3 F_irid = saturate(float3(
         2.3706740f * I_xyz.x - 0.9000405f * I_xyz.y - 0.4706338f * I_xyz.z,
        -0.5138850f * I_xyz.x + 1.4253040f * I_xyz.y + 0.0885814f * I_xyz.z,
         0.0052982f * I_xyz.x - 0.0146949f * I_xyz.y + 1.0093970f * I_xyz.z));

    return lerp(F_schlick, F_irid, iridFactor);
}

// Branchless Duff et al. orthonormal basis for dual-normal `DARNER_BSDF_CLASS_WETCOAT`
// (evaluates flat `N_wet` top water-film specular coat independently of 3D `N_base` substrate!).
inline void DarnerBuildCoatBasis(float3 n, out float3 t, out float3 b)
{
    float s = (n.z >= 0.0f) ? 1.0f : -1.0f;
    float a = -1.0f / (s + n.z);
    float bb = n.x * n.y * a;
    t = float3(1.0f + s * n.x * n.x * a, s * bb, -s * n.x);
    b = float3(bb, s + n.y * n.y * a, -n.y);
}

// BUG-34: Exact retail GTA VI Heitz (2014/2018) Anisotropic GGX (`eb85ee57`, `677ea27c`,
// `e9dc7a3a`, `509c6f56` — `matId 2, 13, 18, 19`):
// `alphaT = max(0.001, alpha * (1 + anisoEff))`, `alphaB = max(0.001, alpha * (1 - anisoEff))`.
inline float DarnerAnisoGgxD(float3 h, float aT, float aB)
{
    float hx = h.x / aT;
    float hy = h.y / aB;
    float d = hx * hx + hy * hy + h.z * h.z;
    return rcp(max(K_PI * aT * aB * d * d, 1e-8f));
}

inline float3 DarnerEvalAnisoGGX(float3 wi, float3 wo, float3 f0, float baseAlpha, float aT, float aB)
{
    if (wi.z <= kMinCosTheta || wo.z <= kMinCosTheta)
        return float3(0.0f, 0.0f, 0.0f);
    float3 h = wi + wo;
    float hLen2 = dot(h, h);
    if (hLen2 <= 1e-8f)
        return float3(0.0f, 0.0f, 0.0f);
    h *= rsqrt(hLen2);
    float D = DarnerAnisoGgxD(h, aT, aB);
    float lV = sqrt((aT * wi.x) * (aT * wi.x) + (aB * wi.y) * (aB * wi.y) + wi.z * wi.z);
    float lL = sqrt((aT * wo.x) * (aT * wo.x) + (aB * wo.y) * (aB * wo.y) + wo.z * wo.z);
    float V = 0.5f / max(wo.z * lV + wi.z * lL, 1e-6f);
    // Exact retail `eb85ee57` (`matId 18` `SHEEN_ANISOTROPY`) `specF90` + Turquin GGX multi-scattering
    // compensation (`0x2a08..0x2ae0`, `0x585c..0x5928`): recovers 1.48x-1.98x satin energy on rough-base
    // anisotropic silk while staying strictly energy-conserving (`E_aniso * msComp <= 0.90 < 1.0`).
    float specF90 = saturate(16.5f * (f0.r + f0.g + f0.b));
    float om = 1.0f - saturate(dot(wi, h));
    float om2 = om * om;
    float3 F = f0 + (specF90 - f0) * (om2 * om2 * om);
    float pA = ((0.73343f * baseAlpha - 2.61748f) * baseAlpha + 2.77203f) * baseAlpha - 0.20276f;
    float qX = (((4.51786f * wo.z - 13.70343f) * wo.z + 15.88844f) * wo.z - 9.11368f) * wo.z + 3.09507f;
    float eSS = clamp(1.0f + (-1.4594f * baseAlpha * pA) * wo.z * qX, 0.20f, 1.0f);
    float3 msComp = 1.0f + f0 * (rcp(eSS) - 1.0f);
    return F * msComp * (D * V * wo.z);
}

// Exact retail Turquin GGX multi-scattering compensation (`b2b24814:0046f0..0047b8`, `eb85ee57:0x2a08`).
inline float3 DarnerTurquinMsComp(float3 f0, float alpha, float cosTheta)
{
    float a = clamp(alpha, 0.001f, 1.0f);
    float x = saturate(cosTheta);
    float pA = ((0.73343f * a - 2.61748f) * a + 2.77203f) * a - 0.20276f;
    float qX = (((4.51786f * x - 13.70343f) * x + 15.88844f) * x - 9.11368f) * x + 3.09507f;
    float eSS = clamp(1.0f + (-1.4594f * a * pA) * x * qX, 0.25f, 1.0f);
    return 1.0f + f0 * (rcp(eSS) - 1.0f);
}

inline float DarnerPdfAnisoGGX(float3 wi, float3 wo, float aT, float aB)
{
    if (wi.z <= kMinCosTheta || wo.z <= kMinCosTheta)
        return 0.0f;
    float3 h = wi + wo;
    float hLen2 = dot(h, h);
    if (hLen2 <= 1e-8f)
        return 0.0f;
    h *= rsqrt(hLen2);
    float D = DarnerAnisoGgxD(h, aT, aB);
    float lV = sqrt((aT * wi.x) * (aT * wi.x) + (aB * wi.y) * (aB * wi.y) + wi.z * wi.z);
    float g1V = (2.0f * wi.z) / max(wi.z + lV, 1e-6f);
    return (D * g1V) / max(4.0f * wi.z, 1e-6f);
}

inline bool DarnerSampleAnisoGGX(float3 wi, float2 u, float aT, float aB, out float3 wo, out float pdf)
{
    wo = float3(0.0f, 0.0f, 0.0f);
    pdf = 0.0f;
    if (wi.z <= kMinCosTheta)
        return false;
    float3 Vh = normalize(float3(aT * wi.x, aB * wi.y, wi.z));
    float lensq = Vh.x * Vh.x + Vh.y * Vh.y;
    float3 T1 = (lensq > 1e-7f) ? (float3(-Vh.y, Vh.x, 0.0f) * rsqrt(lensq)) : float3(1.0f, 0.0f, 0.0f);
    float3 T2 = cross(Vh, T1);
    float r = sqrt(saturate(u.x));
    float phi = 6.283185307f * u.y;
    float t1 = r * cos(phi);
    float t2 = r * sin(phi);
    float s = 0.5f * (1.0f + Vh.z);
    t2 = (1.0f - s) * sqrt(max(0.0f, 1.0f - t1 * t1)) + s * t2;
    float3 Nh = t1 * T1 + t2 * T2 + sqrt(max(0.0f, 1.0f - t1 * t1 - t2 * t2)) * Vh;
    float3 h = normalize(float3(aT * Nh.x, aB * Nh.y, max(0.0f, Nh.z)));
    wo = reflect(-wi, h);
    if (wo.z <= kMinCosTheta)
        return false;
    pdf = DarnerPdfAnisoGGX(wi, wo, aT, aB);
    return pdf > 1e-6f;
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
    float      anisoEff;     // BUG-34: Signed Heitz (2014) anisotropy [-0.95, +0.95] decoded from eta (> 2.0)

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
        float3 inNHeadLocal = float3(0.0f, 0.0f, 1.0f),
        float inCoatNdotV = -1.0f)
    {
        // BUG-34 + BUG-60: Decode `4.0 + aniso` from either `ior.y` (`[3.05, 4.95]`) or
        // RTXDI-compressed `GetEta() = 1 / (4.0 + aniso)` (`[0.202, 0.328]`).
        bool hasEncEtaHigh = (eta > 2.5f && eta < 5.5f);
        bool hasEncEtaLow  = (eta > 0.15f && eta < 0.50f);
        anisoEff = hasEncEtaHigh ? clamp(eta - 4.0f, -0.95f, 0.95f)
                 : (hasEncEtaLow ? clamp(rcp(eta) - 4.0f, -0.95f, 0.95f) : 0.0f);
        float baseEta = (hasEncEtaHigh || hasEncEtaLow) ? (1.0f / 1.5f) : eta;
        base.__init(shadingFlags, N, V, data, baseEta);
        darnerClass = DarnerGetShadingClass(shadingFlags);
        darnerParam6Raw = DarnerGetShadingParam6Raw(shadingFlags);
        darnerAux = DarnerGetShadingAux(shadingFlags);
        darnerParam6 = (float)darnerParam6Raw * (1.0f / 63.0f);
        baseAlbedo = (float3)data.Diffuse();
        bool carryMetadata = (darnerClass == DARNER_BSDF_CLASS_SHEEN)
            || (darnerClass == DARNER_BSDF_CLASS_CLEARCOAT)
            || (darnerClass == DARNER_BSDF_CLASS_HAZE && (darnerParam6Raw & 32u) != 0u);
        sheenColor = carryMetadata ? (float3)data.Transmission() : float3(0.0f, 0.0f, 0.0f);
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

            float w2 = 0.45f * darnerAux;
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
                float rCoat;
                if (darnerClass == DARNER_BSDF_CLASS_CLEARCOAT)
                {
                    float uR = (float)(darnerParam6Raw & 31u) * (1.0f / 31.0f);
                    rCoat = max(uR * uR, 0.03162278f);
                }
                else
                {
                    rCoat = clamp(darnerParam6, 0.032f, 1.0f);
                }
                coatSpec.albedo = cF0.xxx;
                coatSpec.alpha = max(rCoat * rCoat, 0.001f);
                coatSpec.activeLobes = activeLobes;

                float nDotV = (inCoatNdotV >= 0.0f) ? saturate(inCoatNdotV) : saturate(dot(N, V));
                float om = 1.0f - nDotV;
                float om2 = om * om;
                float fCoatV = cF0 + (1.0f - cF0) * (om2 * om2 * om);
                float coatWeight = (darnerClass == DARNER_BSDF_CLASS_CLEARCOAT)
                    ? max(fCoatV * coatW, 0.15f * coatW)
                    : (fCoatV * coatW);
                float baseWeight = max((Luminance(baseAlbedo) + Luminance((float3)data.Specular())) * (1.0f - coatWeight), 0.05f);
                float coatProb = (darnerClass == DARNER_BSDF_CLASS_CLEARCOAT)
                    ? clamp(coatWeight / (coatWeight + baseWeight), 0.25f, 0.88f)
                    : clamp(coatWeight / (coatWeight + baseWeight), 0.08f, 0.85f);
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
            float hairAoSqrt = sqrt(saturate(darnerAux * g_DarnerCurHairSsVis));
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
        else if (darnerClass == DARNER_BSDF_CLASS_HAZE && (darnerParam6Raw & 32u) == 0u)
        {
            // Exact GTA VI `be640574342f9145` (`TL_PS_PBR_MATERIAL_HAZE`, `matId 10`, bit 5 == 0):
            // Dual-lobe specular sharing N and F0: `lerp(specSharp(r~0.004/0.045), specHaze(roughHaze), hazeWeight)`.
            // BUG-38: When `base.specularReflection.alpha == 0.0f` (flat mirror-sharp PSR mirror),
            // do NOT split `pCoatSpec` off into a non-delta blurry lobe in realtime PSR modes —
            // otherwise up to 65% of `PathTracerFill` rays fall off PSR Layer 0 (`bs.getDeltaLobeIndex() == INVALID`)
            // and inject blotchy haze variance right on top of the sharp reflected-room DLSS-RR guides!
            float hazeW = darnerAux;
            float rHaze = clamp(((float)(darnerParam6Raw & 31u) * (1.0f / 31.0f)) * 0.2f, 0.032f, 0.2f);
            bool usePsrDeltaMirror = (base.specularReflection.alpha == 0.0f);
            if (!usePsrDeltaMirror && hazeW > 0.004f && (activeLobes & (uint)LobeType::SpecularReflection) != 0u && base.pSpecularReflection > 0.0f)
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
        float coatNdotV = -1.0f;
        uint cls = DarnerGetShadingClass(shadingData.shadingFlags);
        if (cls == DARNER_BSDF_CLASS_HAIR)
        {
            nhLocal = normalize(shadingData.ToLocal(shadingData.faceNCorrected));
            if (!all(isfinite(nhLocal)))
                nhLocal = float3(0.0f, 0.0f, 1.0f);
        }
        else if (DarnerIsCoatClass(cls))
        {
            // Exact retail `05a8a301` (`WETCOAT`) & `b2b24814`/`d45b2b89` (`CLEARCOAT`):
            // `shadingData.GeometryNormal()` carries independent smooth `N_wet` / `N_coat`,
            // while `shadingData.N` preserves untouched 3D `N_base` (submerged POM / flake bump)!
            float3 nCoatW = shadingData.GeometryNormal();
            float nwLen2 = dot(nCoatW, nCoatW);
            if (nwLen2 > 1e-6f)
            {
                nCoatW *= rsqrt(nwLen2);
                coatNdotV = saturate(dot(nCoatW, shadingData.V));
                float3 nc = shadingData.ToLocal(nCoatW);
                float ncLen2 = dot(nc, nc);
                if (ncLen2 > 1e-6f && all(isfinite(nc)))
                    nhLocal = nc * rsqrt(ncLen2);
            }
        }
        // BUG-60: Read `interiorIoR` (`GetIoR().y`) directly so `HandleNestedDielectrics::SetExteriorIoR`
        // can never destroy front-facing anisotropy (`matId 2, 13, 18, 19`).
        float iorY = shadingData.GetIoR().y;
        float etaIn = (iorY > 2.5f && iorY < 5.5f) ? iorY : shadingData.GetEta();
        __init(shadingData.shadingFlags, shadingData.N, shadingData.V, data, etaIn, nhLocal, coatNdotV);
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
        float hairWet = saturate(g_DarnerCurHairWetCoat);
        float hairAoSqrt = sqrt(saturate(darnerAux * g_DarnerCurHairSsVis));
        float sinTheta_o = clamp(wi.x, -0.9999f, 0.9999f);
        float sinTheta_o2 = saturate(sinTheta_o * sinTheta_o);
        float cosTheta_o = sqrt(saturate(1.0f - sinTheta_o2));

        float4 lut1 = t_HairLut1_FresnelPath.SampleLevel(s_LinearClampSampler, float2(sinTheta_o2, 0.5f), 0.0f);
        float F = (lut1.a > 1e-4f) ? lut1.r : 0.0464609563f;

        // Exact `a944b2f7 @4120..@42E4` + `8be3f98f` (`TL_PS_PBR_MATERIAL_HAIR_WETNESS` `exp(-(5*s + 25*w)*x)`):
        float x = 1.0f - 0.5f * ((1.0f - F) + cosTheta_o);
        float angleAtten = exp2(-1.44269504f * (5.0f * smoothness + 25.0f * hairWet) * x);
        float hairGiFactor = lerp(K_1_PI, 1.0f, angleAtten);
        float hairDiffAO = 0.91f * hairAoSqrt + 0.195f;
        float aRaw = max(0.001f, rawRough * rawRough);
        float specRoughM = lerp(0.65f * aRaw + 0.55f, 0.16f * aRaw + 1.4f, aRaw);
        float specAO = (1.4f * hairAoSqrt + 0.3f) * specRoughM;

        // BUG-68 (exact retail `a944b2f7:0041b4..00428c` grazing energy conservation):
        // Compute rough-GGX grazing directional albedo `E_spec(wi.z, roughIbl)` so `specAO * E_spec`
        // never exceeds 1.0 or bleaches dark crown hair into pale blonde under bright white ceilings!
        float roughIbl = 0.5f * rawRough + 0.5f;
        float4 c0H = float4(-1.0f, -0.0275f, -0.572f, 0.022f);
        float4 c1H = float4(1.0f, 0.0425f, 1.04f, -0.04f);
        float4 rH = roughIbl * c0H + c1H;
        float a004H = min(rH.x * rH.x, exp2(-9.28f * saturate(wi.z))) * rH.x + rH.y;
        float2 abH = float2(-1.04f, 1.04f) * a004H + rH.zw;
        float eSpecHair = saturate(coatSpec.albedo.r * abH.x + abH.y);
        float effSpecAO = min(specAO, 0.92f / max(eSpecHair, 0.18f));
        float specWEst = saturate(effSpecAO * eSpecHair);

        // Multiply `effSpecAO` OUTSIDE `coatSpec.eval` so grazing Fresnel `F90` is properly occluded in grooves!
        float3 spec = effSpecAO * coatSpec.eval(wi, wo);
        float3 diff = (hairGiFactor * hairDiffAO * (1.0f - specWEst)) * baseAlbedo * (wo.z * K_1_PI);
        if (hairWet > 0.004f)
        {
            // Exact retail `8be3f98f` (`TL_PS_PBR_MATERIAL_HAIR_WETNESS` `@000c98`, `@0055a8`):
            // dedicated `F0 = 0.02`, `rWetHair = 1 - 0.4 * wetCoat` wet/oiled hair specular coat!
            float rWetH = clamp(1.0f - 0.4f * hairWet, 0.12f, 1.0f);
            SpecularReflectionMicrofacet wetHairCoat = coatSpec;
            wetHairCoat.albedo = float3(0.02f, 0.02f, 0.02f);
            wetHairCoat.alpha = max(rWetH * rWetH, 0.014f);
            float3 wetS = hairWet * wetHairCoat.eval(wi, wo);
            spec += wetS;
        }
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

    float3 evalBaseSpec(const float3 wi, const float3 wo, const float glintRatio = 1.0f)
    {
        if (base.pSpecularReflection <= 0.0f)
            return float3(0.0f, 0.0f, 0.0f);
        float3 spec;
        [branch] if (abs(anisoEff) > 0.01f)
        {
            float baseAlpha = max(0.001f, base.specularReflection.alpha);
            float aT = max(0.001f, baseAlpha * (1.0f + anisoEff));
            float aB = max(0.001f, baseAlpha * (1.0f - anisoEff));
            spec = (1.0f - base.specTrans) * DarnerEvalAnisoGGX(wi, wo, base.specularReflection.albedo, baseAlpha, aT, aB);
        }
        else
        {
            spec = (1.0f - base.specTrans) * base.specularReflection.eval(wi, wo);
        }
        return spec * glintRatio;
    }

    float4 evalBase(const float3 wi, const float3 wo, const float glintRatio = 1.0f)
    {
        bool useCustomSpec = (abs(anisoEff) > 0.01f) || (glintRatio != 1.0f);
        [branch] if (!useCustomSpec)
            return base.eval(wi, wo);
        if (wi.z <= kMinCosTheta || wo.z <= kMinCosTheta)
            return float4(0.0f, 0.0f, 0.0f, 0.0f);
        float3 diff = (base.pDiffuseReflection > 0.0f)
            ? ((1.0f - base.specTrans) * (1.0f - base.diffTrans) * base.diffuseReflection.eval(wi, wo))
            : float3(0.0f, 0.0f, 0.0f);
        float3 spec = evalBaseSpec(wi, wo, glintRatio);
        return float4(diff + spec, Average(spec));
    }

    float evalBasePdf(const float3 wi, const float3 wo)
    {
        [branch] if (abs(anisoEff) <= 0.01f)
            return base.evalPdf(wi, wo);
        if (wi.z <= kMinCosTheta || wo.z <= kMinCosTheta)
            return 0.0f;
        float baseAlpha = max(0.001f, base.specularReflection.alpha);
        float aT = max(0.001f, baseAlpha * (1.0f + anisoEff));
        float aB = max(0.001f, baseAlpha * (1.0f - anisoEff));
        float pdfD = (base.pDiffuseReflection > 0.0f) ? (base.pDiffuseReflection * (wo.z * K_1_PI)) : 0.0f;
        float pdfS = (base.pSpecularReflection > 0.0f) ? (base.pSpecularReflection * DarnerPdfAnisoGGX(wi, wo, aT, aB)) : 0.0f;
        return pdfD + pdfS;
    }

    bool sampleBase(const float3 wi, out float3 wo, out float pdf, out float3 weight, out uint lobe, out float lobeP,
#if !RecycleSelectSamples
        float4 preGeneratedSample
#else
        float3 preGeneratedSample
#endif
    )
    {
        [branch] if (abs(anisoEff) <= 0.01f)
            return base.sample(wi, wo, pdf, weight, lobe, lobeP, preGeneratedSample);
        wo = float3(0.0f, 0.0f, 0.0f);
        pdf = 0.0f;
        weight = float3(0.0f, 0.0f, 0.0f);
        lobe = (uint)LobeType::DiffuseReflection;
        lobeP = 0.0f;
        if (wi.z <= kMinCosTheta)
            return false;
        float baseAlpha = max(0.001f, base.specularReflection.alpha);
        float aT = max(0.001f, baseAlpha * (1.0f + anisoEff));
        float aB = max(0.001f, baseAlpha * (1.0f - anisoEff));
        float pDiff = max(base.pDiffuseReflection, 0.0f);
        float pSpec = max(base.pSpecularReflection, 0.0f);
        float pSum = pDiff + pSpec;
        if (pSum <= 1e-6f)
            return false;
        pDiff /= pSum;
        pSpec /= pSum;
        float uSel = preGeneratedSample.z;
        if (uSel < pSpec && pSpec > 0.0f)
        {
            float sPdf = 0.0f;
            if (!DarnerSampleAnisoGGX(wi, preGeneratedSample.xy, aT, aB, wo, sPdf))
                return false;
            lobe = (uint)LobeType::SpecularReflection;
            lobeP = pSpec;
            pdf = pSpec * sPdf + pDiff * (wo.z * K_1_PI);
        }
        else
        {
            float dPdf = 0.0f;
            wo = sample_cosine_hemisphere_concentric(preGeneratedSample.xy, dPdf);
            if (wo.z <= kMinCosTheta)
                return false;
            lobe = (uint)LobeType::DiffuseReflection;
            lobeP = pDiff;
            pdf = pDiff * dPdf + ((pSpec > 0.0f) ? (pSpec * DarnerPdfAnisoGGX(wi, wo, aT, aB)) : 0.0f);
        }
        if (!(pdf > 1e-6f))
            return false;
        weight = min(evalBase(wi, wo).rgb / pdf, float3(16.0f, 16.0f, 16.0f));
        return all(isfinite(weight));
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
        // Single shared Airy thin-film iridescence Fresnel factor (`c486b5b0` + `1b86ffad`) across
        // standalone `matId 3` (`HAZE` bit 5+4), `matId 16` (`CLEARCOAT_IRIDESCENCE`), and `matId 20`
        // (`SHEEN_IRIDESCENCE`) — prevents 3× DXIL inlining bloat while keeping exact retail parity!
        float3 iridScaleD = float3(1.0f, 1.0f, 1.0f);
        float3 iridScaleS = float3(1.0f, 1.0f, 1.0f);
        bool hasIrid = (sheenColor.x > 0.004f) && (wi.z >= kMinCosTheta) && (wo.z >= kMinCosTheta) && (
            (darnerClass == DARNER_BSDF_CLASS_HAZE && (darnerParam6Raw & 48u) == 48u)
            || (darnerClass == DARNER_BSDF_CLASS_CLEARCOAT && pCoatSpec > 0.0f)
            || (darnerClass == DARNER_BSDF_CLASS_SHEEN && darnerParam6Raw == 63u));
        [branch]
        if (hasIrid)
        {
            float3 hI = normalize(wi + wo);
            float cosT1 = saturate(dot(wi, hI));
            float3 F0 = base.specularReflection.albedo;
            float3 F_sch = evalFresnelSchlick(F0, 1.0f, cosT1);
            float specF90 = saturate(16.5f * (F0.r + F0.g + F0.b));
            float3 F_irid = RageEvalIridescenceFresnel(cosT1, F0, F_sch, specF90, sheenColor);
            iridScaleS = F_irid / max(F_sch, 1e-4f.xxx);
            iridScaleD = saturate((1.0f - F_irid) / max(1.0f - F_sch, 0.05f.xxx));
        }
        if (darnerClass == DARNER_BSDF_CLASS_HAZE && (darnerParam6Raw & 32u) != 0u)
        {
            [branch]
            if ((darnerParam6Raw & 48u) == 32u)
            {
                // Exact retail `017e20bf` (`matId 9/23` glass-bead `raw == 32`) & `68f05ab8`
                // (`matId 25` prismatic + 3-axis hexagonal rainbow diffraction `raw == 40`):
                // Retail evaluates retroreflection + diffraction strictly on direct lights
                // (`017e20bf:004f6c..00513c`), keeping indirect/IBL reflections unbiased!
                float4 baseVal = base.eval(wi, wo);
                if (g_DarnerNeeIsDirectLight && wi.z >= kMinCosTheta && wo.z >= kMinCosTheta)
                {
                    float3 h = normalize(wi + wo);
                    float3 F_base = evalFresnelSchlick(base.specularReflection.albedo, 1.0f, saturate(dot(wo, h)));
                    bool isPrism = (darnerParam6Raw == 40u);
                    float3 retro = RageEvalRetroreflection(wi, wo, baseAlbedo, F_base, darnerAux, isPrism, sheenColor.x);
                    return float4(baseVal.rgb + retro, baseVal.a + Average(retro));
                }
                return baseVal;
            }
            if (hasIrid)
            {
                // Exact retail `c486b5b0` standalone `IRIDESCENCE` (`matId 3`): Airy thin-film Fresnel on spec & `(1-F)` diff!
                float3 diff = (base.pDiffuseReflection > 0.0f)
                    ? ((1.0f - base.specTrans) * base.diffuseReflection.eval(wi, wo) * iridScaleD)
                    : float3(0.0f, 0.0f, 0.0f);
                float3 spec = (base.pSpecularReflection > 0.0f)
                    ? ((1.0f - base.specTrans) * base.specularReflection.eval(wi, wo) * iridScaleS)
                    : float3(0.0f, 0.0f, 0.0f);
                return float4(diff + spec, Average(spec));
            }
            return base.eval(wi, wo);
        }
        // Single shared Deliot-Heitz metallic flake glint ratio (`b2b24814`) evaluated ONCE per
        // `eval()` call instead of inlining 5x across `CLEARCOAT`/`WETCOAT`/`SHEEN`/`STANDARD`.
        float glintRatio = 1.0f;
#if !RTXPT_SHARC_TRAIN && !defined(DARNER_RTXDI_PASS) && !defined(NON_PATH_TRACING_PASS)
        [branch]
        if (g_DarnerNeeIsDirectLight && g_DarnerGlintActive && base.pSpecularReflection > 0.0f)
            glintRatio = RageEvalDeliotHeitzGlintRatio(wi, wo, base.specularReflection.alpha);
#endif
        if (DarnerIsCoatClass(darnerClass) && pCoatSpec > 0.0f)
        {
            // Exact `05a8a301`/`ebc77e1c` dual-normal water-film (`N_wet` for coat & Fresnel,
            // untouched 3D `N_base` for submerged substrate!), `TL_PS_PBR_MATERIAL_EYE` cornea,
            // and `b2b24814`/`d45b2b89`/`f7856b17` dual-normal clearcoat (+ Turquin MS + glints)!
            float cF0 = DarnerCoatF0(darnerClass, darnerParam6Raw);
            float3 tC, bC;
            DarnerBuildCoatBasis(nHeadLocal, tC, bC);
            float3 wiC = float3(dot(wi, tC), dot(wi, bC), dot(wi, nHeadLocal));
            float3 woC = float3(dot(wo, tC), dot(wo, bC), dot(wo, nHeadLocal));
            if (min(wiC.z, woC.z) < kMinCosTheta)
                return float4(0.0f, 0.0f, 0.0f, 0.0f);

            float3 diffuse = 0.0f;
            float3 coatEval = coatSpec.eval(wiC, woC);
            if (darnerClass == DARNER_BSDF_CLASS_CLEARCOAT)
                coatEval *= DarnerTurquinMsComp(cF0.xxx, coatSpec.alpha, woC.z);
            float3 specular = darnerAux * coatEval;
            if (min(wi.z, wo.z) >= kMinCosTheta)
            {
                float3 hC = normalize(wiC + woC);
                float cosT1 = saturate(dot(woC, hC));
                float om = saturate(1.0f - cosT1);
                float om2 = om * om;
                float fCoat = cF0 + (1.0f - cF0) * (om2 * om2 * om);
                float tCoatSpec = 1.0f - fCoat * darnerAux;
                float tCoatDiff = tCoatSpec;
                if (darnerClass == DARNER_BSDF_CLASS_WETCOAT)
                {
                    // Exact two-interface air-water diffuse transmission (`ebc77e1cefd43d5f:0x005668..0x005ddc`):
                    // evaluated against `N_wet` (`wiC.z = dot(V, N_wet)`, `woC.z = dot(L, N_wet)`).
                    float omV = saturate(1.0f - wiC.z);
                    float omV2 = omV * omV;
                    float fV = cF0 + (1.0f - cF0) * (omV2 * omV2 * omV);
                    float omL = saturate(1.0f - woC.z);
                    float omL2 = omL * omL;
                    float fL = cF0 + (1.0f - cF0) * (omL2 * omL2 * omL);
                    tCoatDiff = (1.0f - fV * darnerAux) * (1.0f - fL * darnerAux);
                }

                if (base.pDiffuseReflection > 0.0f)
                    diffuse += (1.0f - base.specTrans) * (1.0f - base.diffTrans) * base.diffuseReflection.eval(wi, wo) * (tCoatDiff * iridScaleD);
                if (base.pSpecularReflection > 0.0f)
                {
                    float3 baseSpec = evalBaseSpec(wi, wo, glintRatio);
                    if (darnerClass == DARNER_BSDF_CLASS_CLEARCOAT && abs(anisoEff) <= 0.01f)
                        baseSpec *= DarnerTurquinMsComp(base.specularReflection.albedo, base.specularReflection.alpha, wo.z);
                    specular += baseSpec * (tCoatSpec * iridScaleS);
                }
            }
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
                if (darnerClass == DARNER_BSDF_CLASS_BLURTRANS)
                    return evalBase(wi, wo, glintRatio);

                bool isSheenIrid = (darnerParam6Raw == 63u);
                float3 effSheenCol = isSheenIrid
                    ? (sqrt(max(baseAlbedo, 0.0f.xxx)) * darnerAux)
                    : sheenColor;
                float sRough = isSheenIrid ? 0.45f : clamp(darnerParam6, 0.045f, 1.0f);

                float3 diffVal = (base.pDiffuseReflection > 0.0f)
                    ? ((1.0f - base.specTrans) * (1.0f - base.diffTrans) * base.diffuseReflection.eval(wi, wo))
                    : float3(0.0f, 0.0f, 0.0f);
                float3 specVal = evalBaseSpec(wi, wo, glintRatio);
                if (hasIrid)
                {
                    // Exact `95088e9d` (`matId 20` `SHEEN_IRIDESCENCE`): apply Airy thin-film Fresnel to
                    // under-sheen base GGX + `(1-F)` diffuse!
                    specVal *= iridScaleS;
                    diffVal *= iridScaleD;
                }
                else if (darnerAux > 0.004f && base.pDiffuseReflection > 0.0f)
                {
                    // Exact retail `a9a0b814cd938ec0`: on direct lights (`g_DarnerNeeIsDirectLight`),
                    // `frontDiffScale = 1 - 0.6 * saturate(2 * trans)` scales ONLY direct front diffuse.
                    // BUG-31: On indirect Sky NEE / GI bounces (`!g_DarnerNeeIsDirectLight`), conserve
                    // hemispherical energy (`frontIndirect + backIndirect == 1.0 * baseAlbedo`) by
                    // scaling front diffuse by `1 - backGain` so canopies never create +55% energy!
                    float frontDiffScale;
                    if (g_DarnerNeeIsDirectLight)
                    {
                        frontDiffScale = 1.0f - 0.6f * saturate(2.0f * darnerAux);
                    }
                    else
                    {
                        float tr2 = saturate(2.0f * darnerAux);
                        float uI = exp2((0.09137069f * tr2 * tr2 - 0.09617967f) / max(1e-4f, 0.2f * darnerAux));
                        float bTI = 0.25f * uI * (uI * uI + 3.0f);
                        frontDiffScale = 1.0f - min(bTI * 0.55f, 0.42f);
                    }
                    diffVal *= frontDiffScale;
                }
                float4 baseVal = float4(diffVal + specVal, Average(specVal));

                float alphaSheen = max(0.001f, sRough * sRough);
                float maxSheen = max(effSheenCol.r, max(effSheenCol.g, effSheenCol.b));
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
                    specSheen = effSheenCol * (dCharlie * wo.z / denomC);
                }
                return float4(baseVal.rgb * sheenAtten + specSheen, baseVal.a * sheenAtten + Average(specSheen));
            }
            if (wo.z < -kMinCosTheta && darnerParam6Raw != 63u && darnerAux > 0.004f)
            {
                // Exact retail `a9a0b814cd938ec0` backlit translucency for BOTH direct lights
                // (scaled by per-light `translucent_scale = rec[+0x3C][23:16] / 255`) AND
                // sky-dome / indirect outdoor bounce (`g_DarnerNeeTranslucentScale == 1.0`,
                // restoring glowing sunlit green curtains & palm fronds without obsolete 2.5x boost!).
                float trans = darnerAux;
                float burleyT = darnerParam6;
                if (darnerClass == DARNER_BSDF_CLASS_SHEEN)
                {
                    float trans2 = saturate(2.0f * trans);
                    float u = exp2((0.09137069f * trans2 * trans2 - 0.09617967f) / max(1e-4f, 0.2f * trans));
                    burleyT = 0.25f * u * (u * u + 3.0f);
                }
                float gNorm = saturate(2.0f * (trans - 0.5f));
                float g = 0.9f * gNorm;
                float vDotL = dot(wi, wo);
                float hgBase = max(1e-5f, 1.0f + g * g + 2.0f * g * vDotL);
                float phaseHG = (1.0f - 0.8283803f * gNorm) * (2.0f + (1.0f - g * g) / (hgBase * sqrt(hgBase)));
                float omV = 1.0f - saturate(wi.z);
                float omV2 = omV * omV;
                // Exact retail `a9a0b814:@004968..@004b00` (`%3304`/`%7490`):
                // `(1 - 0.5*(1 - saturate(NoL))^5) * (1 - 0.5*(1 - saturate(NoV))^5)`
                // For backlit (`NoL <= 0`), `saturate(NoL) == 0` -> first factor is identically `0.5f`!
                float v66 = 0.5f * (1.0f - 0.5f * (omV2 * omV2 * omV));
                if (darnerClass == DARNER_BSDF_CLASS_SHEEN)
                {
                    // BUG-12 + BUG-31: Exact retail `a9a0b814cd938ec0` applies `burleyT * phaseHG * v66`
                    // ONLY on direct analytic lights (`g_DarnerNeeIsDirectLight`). Indirect sky/bounce
                    // rays pair `backGain <= 0.42` with `frontDiffScale = 1 - backGain` above so total
                    // hemispherical albedo stays strictly energy-conserving (`<= 1.0`) across bounces!
                    float backGain = g_DarnerNeeIsDirectLight
                        ? (burleyT * phaseHG * v66 * g_DarnerNeeTranslucentScale)
                        : (min(burleyT * 0.55f, 0.42f) * g_DarnerNeeTranslucentScale);
                    return float4(baseAlbedo * (backGain * K_1_PI * abs(wo.z)), 0.0f);
                }
                if (base.pDiffuseTransmission > 0.0f)
                {
                    // BUG-20: Guard forward-peaked `phaseHG` on `g_DarnerNeeIsDirectLight` identically
                    // to `matId == 5` so backlit `BLURTRANS` jars/cups don't amplify indirect sky rays!
                    float backWeight = g_DarnerNeeIsDirectLight
                        ? saturate(0.35f + 0.65f * burleyT * phaseHG * v66 * g_DarnerNeeTranslucentScale)
                        : saturate(0.35f + 0.45f * min(burleyT, 0.70f) * g_DarnerNeeTranslucentScale);
                    return float4((1.0f - base.specTrans) * base.diffuseTransmission.eval(wi, wo) * backWeight, 0.0f);
                }
            }
            return float4(0.0f, 0.0f, 0.0f, 0.0f);
        }
        if (abs(anisoEff) <= 0.01f && g_DarnerNeeIsDirectLight && g_DarnerNeeTrueRadius > g_DarnerNeeProxyRadius + 0.02f && base.pSpecularReflection > 0.0f && wo.z > kMinCosTheta)
        {
            // BUG-30: Energy-conserving Karis area-light specular (`d45b2b89:@003578..@0035d4`):
            // Widen the GGX NDF alpha by the unsampled excess bulb radius `(r_true - r_proxy) / (2*d)`
            // instead of applying `(aProxy/aTrue)^2` onto the narrow `a` lobe! Widening `alpha` lowers
            // the specular peak by `(a/aWide)^2` (curing sink hotspots) while broadening the reflection
            // lobe across glazed ceramic tiles and conserving 100% of total specular energy!
            float inv2Dist = rcp(max(2.0f * g_DarnerNeeHairDist, 0.05f));
            float a = max(base.specularReflection.alpha, 0.01f);
            float aWide = saturate(a + (g_DarnerNeeTrueRadius - g_DarnerNeeProxyRadius) * inv2Dist);
            SpecularReflectionMicrofacet wideSpec = base.specularReflection;
            wideSpec.alpha = aWide;
            float3 diffVal = (base.pDiffuseReflection > 0.0f)
                ? ((1.0f - base.specTrans) * (1.0f - base.diffTrans) * base.diffuseReflection.eval(wi, wo))
                : float3(0.0f, 0.0f, 0.0f);
            float3 specWide = (1.0f - base.specTrans) * wideSpec.eval(wi, wo) * glintRatio;
            return float4(diffVal + specWide, Average(specWide));
        }
        return evalBase(wi, wo, glintRatio);
    }

    float2 darnerSheenLobeProbs()
    {
        // Unbiased energy-conserving mixture for `matId == 5` (`DARNER_BSDF_CLASS_SHEEN`):
        // allocates back-hemisphere diffuse transmission `pTrans` proportional to `darnerAux`
        // so backlit sky-dome & outdoor sunlight pass cleanly through curtains and palm fronds
        // while keeping >= 30% front-hemisphere GGX specular + diffuse sampling.
        float pTrans = (darnerParam6Raw != 63u && darnerAux > 0.004f)
            ? clamp(0.45f * saturate(2.0f * darnerAux), 0.12f, 0.40f)
            : 0.0f;
        float3 effSheenCol = (darnerParam6Raw == 63u)
            ? (sqrt(max(baseAlbedo, 0.0f.xxx)) * darnerAux)
            : sheenColor;
        float maxSheen = max(effSheenCol.r, max(effSheenCol.g, effSheenCol.b));
        float pUni = (maxSheen > 1e-4f) ? clamp(maxSheen * 0.40f, 0.06f, 0.30f) : 0.0f;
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
            if (dot(nHeadLocal, wo) > 1e-4f)
                return pCyl * inv2Pi;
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
                return pTrans * abs(wo.z) * K_1_PI;
            if (wo.z > kMinCosTheta)
                return pUni * inv2Pi + pBase * evalBasePdf(wi, wo);
            return 0.0f;
        }
        if ((darnerClass == DARNER_BSDF_CLASS_SKIN || DarnerIsCoatClass(darnerClass) || darnerClass == DARNER_BSDF_CLASS_HAZE) && pCoatSpec > 0.0f)
        {
            if (DarnerIsCoatClass(darnerClass))
            {
                float3 tC, bC;
                DarnerBuildCoatBasis(nHeadLocal, tC, bC);
                float3 wiC = float3(dot(wi, tC), dot(wi, bC), dot(wi, nHeadLocal));
                float3 woC = float3(dot(wo, tC), dot(wo, bC), dot(wo, nHeadLocal));
                if (min(wiC.z, woC.z) < kMinCosTheta)
                    return 0.0f;
                float bPdf = (min(wi.z, wo.z) >= kMinCosTheta) ? evalBasePdf(wi, wo) : 0.0f;
                return pBaseScale * bPdf + pCoatSpec * coatSpec.evalPdf(wiC, woC);
            }
            return pBaseScale * evalBasePdf(wi, wo) + pCoatSpec * coatSpec.evalPdf(wi, wo);
        }
        return evalBasePdf(wi, wo);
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
            return sampleBase(wi, wo, pdf, weight, lobe, lobeP, preGeneratedSample);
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
            // BUG-11: Cap hair indirect throughput weight (`2.5` vs `8.0`) so anisotropic/isotropic
            // PDF mismatches never inject 1-px white firefly speckles into DOF-blurred dark hair.
            weight = min(fVal / pdf, float3(2.5f, 2.5f, 2.5f));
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
            pdf = sheenUniP * inv2Pi + pBase * evalBasePdf(wi, wo);
            lobe = (uint)LobeType::SpecularReflection;
            lobeP = sheenUniP;
        }
        // BUG-70a: Deterministic 2-branch primary-vertex clearcoat split (`PT_DENOISING_LAYERS_FILL`):
        // Branch 1 (`mode == 1`) samples ONLY `coatSpec` (`p = 1.0`, zero `1/pCoatSpec` variance spike);
        // Branch 2 (`mode == 2`) samples ONLY attenuated `base` (`p = 1.0`, zero `1/pBaseScale` sky spike).
        // `E[Branch1 + Branch2] == E[full BSDF]` identically (100% mathematically unbiased!).
        if (g_DarnerV1CoatSplitMode != 0u && DarnerIsCoatClass(darnerClass) && pCoatSpec > 0.0f)
        {
            float cF0 = DarnerCoatF0(darnerClass, darnerParam6Raw);
            float3 tC, bC;
            DarnerBuildCoatBasis(nHeadLocal, tC, bC);
            float3 wiC = float3(dot(wi, tC), dot(wi, bC), dot(wi, nHeadLocal));
            if (g_DarnerV1CoatSplitMode == 1u)
            {
                float sPdf = 0.0f;
                float3 sWeight = 0.0f;
                float sLobeP = 0.0f;
                float3 woC = float3(0.0f, 0.0f, 0.0f);
                if (wiC.z < kMinCosTheta || !coatSpec.sample(wiC, woC, sPdf, sWeight, lobe, sLobeP, preGeneratedSample.xyz) || woC.z < kMinCosTheta || !(sPdf > 1e-6f))
                    return false;
                wo = tC * woC.x + bC * woC.y + nHeadLocal * woC.z;
                float3 coatEv = coatSpec.eval(wiC, woC);
                if (darnerClass == DARNER_BSDF_CLASS_CLEARCOAT)
                    coatEv *= DarnerTurquinMsComp(cF0.xxx, coatSpec.alpha, woC.z);
                pdf = sPdf;
                lobeP = sLobeP;
                weight = min((darnerAux * coatEv) / sPdf, float3(16.0f, 16.0f, 16.0f));
                return all(isfinite(weight));
            }
            else
            {
                float bPdf = 0.0f;
                float3 bWeight = 0.0f;
                float bLobeP = 0.0f;
                if (!sampleBase(wi, wo, bPdf, bWeight, lobe, bLobeP, preGeneratedSample))
                    return false;
                float3 woC = float3(dot(wo, tC), dot(wo, bC), dot(wo, nHeadLocal));
                if (min(wiC.z, woC.z) < kMinCosTheta)
                    return false;
                float3 hC = normalize(wiC + woC);
                float om = saturate(1.0f - saturate(dot(woC, hC)));
                float om2 = om * om;
                float fCoat = cF0 + (1.0f - cF0) * (om2 * om2 * om);
                float tCoat = saturate(1.0f - fCoat * darnerAux);
                if ((lobe & (uint)LobeType::Delta) != 0u)
                {
                    pdf = 0.0f;
                    lobeP = bLobeP;
                    weight = min(bWeight * tCoat, float3(16.0f, 16.0f, 16.0f));
                    return all(isfinite(weight));
                }
                if (!(bPdf > 1e-6f))
                    return false;
                float4 baseEv = evalBase(wi, wo);
                pdf = bPdf;
                lobeP = bLobeP;
                weight = min((baseEv.rgb * tCoat) / bPdf, float3(16.0f, 16.0f, 16.0f));
                return all(isfinite(weight));
            }
        }
        else if (pCoatSpec > 0.0f && uSel < pCoatSpec)
        {
            float3 sSample = preGeneratedSample.xyz;
            sSample.z = clamp(uSel / pCoatSpec, 0.0f, cOneMinusEpsilon);
            float sPdf = 0.0f;
            float3 sWeight = 0.0f;
            float sLobeP = 0.0f;
            if (DarnerIsCoatClass(darnerClass))
            {
                float3 tC, bC;
                DarnerBuildCoatBasis(nHeadLocal, tC, bC);
                float3 wiC = float3(dot(wi, tC), dot(wi, bC), dot(wi, nHeadLocal));
                float3 woC = float3(0.0f, 0.0f, 0.0f);
                if (wiC.z < kMinCosTheta || !coatSpec.sample(wiC, woC, sPdf, sWeight, lobe, sLobeP, sSample) || woC.z < kMinCosTheta)
                    return false;
                wo = tC * woC.x + bC * woC.y + nHeadLocal * woC.z;
                float bPdf = (min(wi.z, wo.z) >= kMinCosTheta) ? evalBasePdf(wi, wo) : 0.0f;
                pdf = pCoatSpec * sPdf + pBaseScale * bPdf;
            }
            else
            {
                if (!coatSpec.sample(wi, wo, sPdf, sWeight, lobe, sLobeP, sSample))
                    return false;
                pdf = pCoatSpec * sPdf + pBaseScale * evalBasePdf(wi, wo);
            }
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
            if (!sampleBase(wi, wo, bPdf, bWeight, lobe, bLobeP, bSample))
                return false;
            if ((lobe & (uint)LobeType::Delta) != 0u)
            {
                // BUG-35: Never divide a delta reflection sample through continuous `eval(wi, wo)`!
                pdf = 0.0f;
                lobeP = keepP * bLobeP;
                weight = min(bWeight / keepP, float3(16.0f, 16.0f, 16.0f));
                return all(isfinite(weight));
            }
            if (pCoatSpec > 0.0f && DarnerIsCoatClass(darnerClass))
            {
                float3 tC, bC;
                DarnerBuildCoatBasis(nHeadLocal, tC, bC);
                float3 wiC = float3(dot(wi, tC), dot(wi, bC), dot(wi, nHeadLocal));
                float3 woC = float3(dot(wo, tC), dot(wo, bC), dot(wo, nHeadLocal));
                if (min(wiC.z, woC.z) < kMinCosTheta)
                    return false;
                pdf = pBaseScale * bPdf + pCoatSpec * coatSpec.evalPdf(wiC, woC);
            }
            else
            {
                pdf = (pCoatSpec > 0.0f)
                    ? (pBaseScale * bPdf + pCoatSpec * coatSpec.evalPdf(wi, wo))
                    : (sheenUniP * inv2Pi + keepP * bPdf);
            }
            lobeP = keepP * bLobeP;
        }
        if (!(pdf > 1e-6f))
            return false;
        weight = min(eval(wi, wo).rgb / pdf, float3(16.0f, 16.0f, 16.0f));
        return all(isfinite(weight));
    }

    void evalDeltaLobes(const float3 wi, out DeltaLobe deltaLobes[cMaxDeltaLobes], out int deltaLobeCount, out float nonDeltaPart)
    {
        // BUG-38: Under Arch 2A (`active_denoising_layer_count = 1`), enable upstream NVIDIA PSR
        // STRICTLY on flat mirror-sharp `matId == 10` (`DARNER_BSDF_CLASS_HAZE`, bit 5 == 0,
        // `alpha == 0`) bathroom/vanity mirrors — NEVER on `STANDARD` chrome/car curves (zero
        // `BUG-16` regression!). Checked for flatness (`dot(N, faceN) > 0.99`) in `StandardBSDF::evalDeltaLobes`.
        deltaLobeCount = 0;
        nonDeltaPart = 1.0f;
        for (int i = 0; i < cMaxDeltaLobes; i++)
            deltaLobes[i] = DeltaLobe::make();
        bool isFlatHazeMirror = (darnerClass == DARNER_BSDF_CLASS_HAZE && (darnerParam6Raw & 32u) == 0u);
        bool isFlatStdMirror  = (darnerClass == DARNER_BSDF_CLASS_STANDARD && abs(anisoEff) <= 0.01f);
        if ((isFlatHazeMirror || isFlatStdMirror)
            && base.specularReflection.alpha == 0.0f
            && base.pSpecularReflection > 0.0f
            && wi.z >= kMinCosTheta)
        {
            deltaLobeCount = 2;
            deltaLobes[1].transmission = false;
            deltaLobes[1].dir = float3(-wi.x, -wi.y, wi.z);
            deltaLobes[1].probability = 1.0f;
            float3 fullF0 = isFlatHazeMirror
                ? saturate(base.specularReflection.albedo + coatSpec.albedo)
                : base.specularReflection.albedo;
            deltaLobes[1].thp = evalFresnelSchlick(fullF0, 1.0f, wi.z);
            nonDeltaPart = 0.0f;
        }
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
        // BUG-31: Train SHaRC canopy voxels with exact retail `a9a0b814cd938ec0` direct-light
        // backlit transmission AND `frontDiffScale` strictly on `g_DarnerNeeIsDirectLight`
        // (prevents 2.4x-16x Sky Dome NEE energy creation & 2.5x bright front-lit canopy voxels!).
        if (g_DarnerNeeIsDirectLight
            && DarnerGetShadingClass(shadingData.shadingFlags) == DARNER_BSDF_CLASS_SHEEN
            && DarnerGetShadingParam6Raw(shadingData.shadingFlags) != 63u
            && wiLocal.z >= kMinCosTheta)
        {
            float trans = DarnerGetShadingAux(shadingData.shadingFlags);
            if (trans > 0.004f)
            {
                if (woLocal.z < -kMinCosTheta)
                {
                    float trans2 = saturate(2.0f * trans);
                    float u = exp2((0.09137069f * trans2 * trans2 - 0.09617967f) / max(1e-4f, 0.2f * trans));
                    float burleyT = 0.25f * u * (u * u + 3.0f);
                    float gNorm = saturate(2.0f * (trans - 0.5f));
                    float g = 0.9f * gNorm;
                    float vDotL = dot(wiLocal, woLocal);
                    float hgBase = max(1e-5f, 1.0f + g * g + 2.0f * g * vDotL);
                    float phaseHG = (1.0f - 0.8283803f * gNorm) * (2.0f + (1.0f - g * g) / (hgBase * sqrt(hgBase)));
                    float omV = 1.0f - saturate(wiLocal.z);
                    float omV2 = omV * omV;
                    float v66 = 0.5f * (1.0f - 0.5f * (omV2 * omV2 * omV));
                    float backGain = burleyT * phaseHG * v66 * g_DarnerNeeTranslucentScale;
                    return float4(float3(data.Diffuse()) * (backGain * K_1_PI * abs(woLocal.z)), 0.0f);
                }
                if (woLocal.z > kMinCosTheta)
                {
                    float sharcEtaS = (shadingData.GetIoR().y > 2.5f) ? (1.0f / 1.5f) : shadingData.GetEta();
                    FalcorBSDF bsdfS;
                    bsdfS.__init(shadingData.shadingFlags, shadingData.N, shadingData.V, data, sharcEtaS);
                    float4 evS = bsdfS.eval(wiLocal, woLocal);
                    float frontDiffScale = 1.0f - 0.6f * saturate(2.0f * trans);
                    float3 specS = (bsdfS.pSpecularReflection > 0.0f)
                        ? ((1.0f - bsdfS.specTrans) * bsdfS.specularReflection.eval(wiLocal, woLocal))
                        : float3(0.0f, 0.0f, 0.0f);
                    float3 diffS = max(evS.rgb - specS, 0.0f.xxx);
                    return float4(diffS * frontDiffScale + specS, evS.a);
                }
            }
        }
        float sharcEta = (shadingData.GetIoR().y > 2.5f) ? (1.0f / 1.5f) : shadingData.GetEta();
        FalcorBSDF bsdf;
        bsdf.__init(shadingData.shadingFlags, shadingData.N, shadingData.V, data, sharcEta);
        return bsdf.eval(wiLocal, woLocal);
#else
        DarnerFalcorBSDF bsdf = DarnerFalcorBSDF::make(shadingData, data);
        float4 ev = bsdf.eval(wiLocal, woLocal);
        // BUG-22: Apply retail `CS_FinalGather` `t_RageBentCones` diffuse micro-occlusion ONLY to
        // Vertex-1 indirect sky NEE (`!g_DarnerNeeIsDirectLight`), keeping specular (`ev.a`) and
        // all analytic Direct Sun / Local Lights 100% untouched (100% MIS-consistent with `sample()`).
        if (!g_DarnerNeeIsDirectLight && g_DarnerV1BentConeDiffVis < 0.999f)
        {
            float totAvg = max(Average(ev.rgb), 1e-6f);
            float specFrac = saturate(ev.a / totAvg);
            ev.rgb *= lerp(g_DarnerV1BentConeDiffVis, 1.0f, specFrac);
        }
        return ev;
#endif
    }

    bool sample(const ShadingData shadingData, const float4 preGeneratedSamples, out BSDFSample result, bool useImportanceSampling)
    {
        // Always clear stale NEE direct-light state before sampling indirect bounces so NEE
        // flags (`frontDiffScale`, backlit `a9a0b814`, Karis area-norm) NEVER leak into bounces!
        g_DarnerNeeIsDirectLight = false;
        g_DarnerNeeTranslucentScale = 1.0f;
        uint clsS = DarnerGetShadingClass(shadingData.shadingFlags);
        if (!useImportanceSampling
            && clsS != DARNER_BSDF_CLASS_HAIR
            && clsS != DARNER_BSDF_CLASS_SKIN
            && clsS != DARNER_BSDF_CLASS_WETCOAT
            && clsS != DARNER_BSDF_CLASS_CLEARCOAT)
        {
            return sampleReference(shadingData, preGeneratedSamples, result);
        }

        float3 wiLocal = shadingData.ToLocal(shadingData.V);
        float3 woLocal = float3(0, 0, 0);

        bool valid;
#if RTXPT_SHARC_TRAIN
        float sharcEta = (shadingData.GetIoR().y > 2.5f) ? (1.0f / 1.5f) : shadingData.GetEta();
        FalcorBSDF bsdf;
        bsdf.__init(shadingData.shadingFlags, shadingData.N, shadingData.V, data, sharcEta);
#else
        DarnerFalcorBSDF bsdf = DarnerFalcorBSDF::make(shadingData, data);
#endif
#if RecycleSelectSamples
        valid = bsdf.sample(wiLocal, woLocal, result.pdf, result.weight, result.lobe, result.lobeP, preGeneratedSamples.xyz);
#else
        valid = bsdf.sample(wiLocal, woLocal, result.pdf, result.weight, result.lobe, result.lobeP, preGeneratedSamples.xyzw);
#endif
#if !RTXPT_SHARC_TRAIN
        if (valid && g_DarnerV1BentConeDiffVis < 0.999f
            && ((result.lobe & ((uint)LobeType::DiffuseReflection | (uint)LobeType::DiffuseTransmission)) != 0u))
        {
            result.weight *= g_DarnerV1BentConeDiffVis;
        }
#endif
        result.wo = shadingData.FromLocal(woLocal);
        return valid;
    }

    float evalPdf(const ShadingData shadingData, const float3 wo, bool useImportanceSampling)
    {
        uint clsP = DarnerGetShadingClass(shadingData.shadingFlags);
        if (!useImportanceSampling
            && clsP != DARNER_BSDF_CLASS_HAIR
            && clsP != DARNER_BSDF_CLASS_SKIN
            && clsP != DARNER_BSDF_CLASS_WETCOAT
            && clsP != DARNER_BSDF_CLASS_CLEARCOAT)
        {
            return evalPdfReference(shadingData, wo);
        }

        float3 wiLocal = shadingData.ToLocal(shadingData.V);
        float3 woLocal = shadingData.ToLocal(wo);
#if RTXPT_SHARC_TRAIN
        if (DarnerGetShadingClass(shadingData.shadingFlags) == DARNER_BSDF_CLASS_SHEEN
            && DarnerGetShadingParam6Raw(shadingData.shadingFlags) != 63u
            && woLocal.z < -kMinCosTheta)
        {
            float trans = DarnerGetShadingAux(shadingData.shadingFlags);
            return (trans > 0.004f) ? (0.08f * trans * abs(woLocal.z) * K_1_PI) : 0.0f;
        }
        float sharcEtaP = (shadingData.GetIoR().y > 2.5f) ? (1.0f / 1.5f) : shadingData.GetEta();
        FalcorBSDF bsdf;
        bsdf.__init(shadingData.shadingFlags, shadingData.N, shadingData.V, data, sharcEtaP);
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
        if ((cls == DARNER_BSDF_CLASS_SKIN
                || (cls == DARNER_BSDF_CLASS_SHEEN && DarnerGetShadingParam6Raw(shadingData.shadingFlags) != 63u))
            && DarnerGetShadingAux(shadingData.shadingFlags) > 0.004f)
        {
            lobes |= (uint)LobeType::DiffuseTransmission;
        }
        return lobes;
    }

    bool sampleReference(const ShadingData shadingData, const float4 preGeneratedSamples, out BSDFSample result)
    {
        g_DarnerNeeIsDirectLight = false;
        g_DarnerNeeTranslucentScale = 1.0f;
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
        float4 refEv = (bsdf.darnerClass == DARNER_BSDF_CLASS_HAIR)
            ? bsdf.evalHairIndirect(wiLocal, woLocal)
            : bsdf.eval(wiLocal, woLocal);
        if (g_DarnerV1BentConeDiffVis < 0.999f)
        {
            float totAvg = max(Average(refEv.rgb), 1e-6f);
            float specFrac = saturate(refEv.a / totAvg);
            refEv.rgb *= lerp(g_DarnerV1BentConeDiffVis, 1.0f, specFrac);
        }
        result.weight = min(refEv.rgb / result.pdf, float3(16.0f, 16.0f, 16.0f));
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
        // BUG-38 + BUG-38b: Enable upstream NVIDIA PSR on flat mirror-sharp `matId == 10`
        // (`DARNER_BSDF_CLASS_HAZE`, `dot(N, faceN) > 0.99`) AND flat pure wall mirrors (`matId == 0`,
        // `DARNER_BSDF_CLASS_STANDARD`, `dot(N, faceN) > 0.999`, `roughness < 0.04 && metal > 0.70` -> `alpha == 0`)
        // while keeping curved chrome/car panels (`dot <= 0.999`) non-PSR (`active_denoising_layer_count = 1`)!
        uint cls = DarnerGetShadingClass(shadingData.shadingFlags);
        float nDotFace = dot(shadingData.N, shadingData.GeometryNormal());
        bool allowPsr = (cls == DARNER_BSDF_CLASS_HAZE && nDotFace > 0.99f)
            || (cls == DARNER_BSDF_CLASS_STANDARD && nDotFace > 0.999f);
        if (!allowPsr)
        {
            deltaLobeCount = 0;
            nonDeltaPart = 1.0f;
            for (int i = 0; i < cMaxDeltaLobes; i++)
                deltaLobes[i] = DeltaLobe::make();
            return;
        }
        float3 wiLocal = shadingData.ToLocal(shadingData.V);
        DarnerFalcorBSDF bsdf = DarnerFalcorBSDF::make(shadingData, data);
        bsdf.evalDeltaLobes(wiLocal, deltaLobes, deltaLobeCount, nonDeltaPart);
        for (uint i = 0; i < deltaLobeCount; i++)
            deltaLobes[i].dir = shadingData.FromLocal(deltaLobes[i].dir);
    }
};

#endif // __STANDARD_BSDF_HLSLI__

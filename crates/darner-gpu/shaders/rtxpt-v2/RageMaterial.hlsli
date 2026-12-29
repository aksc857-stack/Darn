// RTXPT v2 Single-Source-of-Truth GTA VI G-Buffer -> StandardBSDF Decoder.
// Matches `rage_decode.rs::decode_rage_gbuffer_pixel` and GTA VI's `d45b2b89` / `002e93a6` 1:1.
// Zero per-scene (`isIndoorRoom`) or per-material clamping/override hacks.

#ifndef __RAGE_MATERIAL_V2_HLSLI__
#define __RAGE_MATERIAL_V2_HLSLI__

#include "PathTracer/BSDFs/StandardBSDF.hlsli"

static const uint RAGE_MAT_CLEARCOAT   = 1u << 0u;
static const uint RAGE_MAT_ANISO_BASE  = 1u << 1u;
static const uint RAGE_MAT_SHEEN_FOL   = 1u << 2u;
static const uint RAGE_MAT_CLOTH       = 1u << 3u;
static const uint RAGE_MAT_TRANSLUCENT = 1u << 4u;
static const uint RAGE_MAT_SSS         = 1u << 5u;
static const uint RAGE_MAT_EMISSIVE    = 1u << 6u;
static const uint RAGE_MAT_HAIR        = 1u << 7u;
static const uint RAGE_MAT_SPECIAL9    = 1u << 9u;
static const uint RAGE_MAT_EYE_CORNEA  = 1u << 10u;
static const uint RAGE_MAT_DUAL_LAYER  = 1u << 12u;
static const uint RAGE_MAT_SKIN        = 1u << 13u;
static const uint RAGE_MAT_HAZE        = 1u << 14u;
static const uint RAGE_MAT_WET_COAT    = 1u << 15u;
static const uint RAGE_MAT_WET_PUDDLE  = 1u << 16u;
static const uint RAGE_MAT_PACKED_A4   = 1u << 17u;
static const uint RAGE_MAT_BLUR_TRANS  = 1u << 18u;

inline uint RageDecodeMatFlags(uint matId)
{
    static const uint kRageMatFlags[32] = {
        0u, 1u, 4u, 2u, 64u, 16u, 128u, 8u,
        4096u, 512u, 16384u, 32768u, 98304u, 5u, 32769u, 98305u,
        3u, 4097u, 12u, 44u, 10u, 1058u, 1570u, 576u,
        32832u, 33280u, 135168u, 135184u, 262144u, 8224u, 0u, 0u
    };
    return kRageMatFlags[matId & 31u];
}

// Decode GTA VI 24-bit octahedral world normal from G-buffer (`GBuffer1.gba` / `Extra4.gba`).
// Verified against `dlss/rr/convert.rs` and `DarnerAuditBlasDiff.hlsl`: X is lower 12 bits, Y is upper 12 bits!
inline float3 RageDecodeOct24(float3 gba)
{
    uint3 b = (uint3)round(saturate(gba) * 255.0f);
    uint p = b.x | (b.y << 8u) | (b.z << 16u);
    float2 e = float2((float)(p & 0xFFFu), (float)((p >> 12u) & 0xFFFu)) / 2047.5f - 1.0f;
    float3 n = float3(e, 1.0f - abs(e.x) - abs(e.y));
    float t = saturate(-n.z);
    n.x -= (n.x >= 0.0f) ? t : -t;
    n.y -= (n.y >= 0.0f) ? t : -t;
    float len2 = dot(n, n);
    return (len2 > 1e-12f) ? (n * rsqrt(len2)) : float3(0.0f, 0.0f, 1.0f);
}

// Decode GTA VI 16-bit octahedral world normal (`Extra4.ba` on `matId == 6` hair,
// `002e93a6cc2aa355.compute.hlsl:1678-1701`, `1846-1860`).
inline float3 RageDecodeOct16(float2 ba)
{
    float2 e = saturate(ba) * 2.0f - 1.0f;
    float3 n = float3(e.x, e.y, 1.0f - abs(e.x) - abs(e.y));
    float t = saturate(-n.z);
    n.x -= (n.x >= 0.0f) ? t : -t;
    n.y -= (n.y >= 0.0f) ? t : -t;
    float len2 = dot(n, n);
    return (len2 > 1e-12f) ? (n * rsqrt(len2)) : float3(0.0f, 0.0f, 1.0f);
}

// Decode GTA VI water surface 24-bit octahedral normal (`t_RageWater.rgb`, verified against
// retail `2de553a08b3f5873_PS_ResolveDeferred_0` `0x0154..0x02d8`: X in lower 12 bits, Y in upper 12 bits!).
inline float3 RageDecodeWaterOct24(float3 rgb)
{
    uint3 b = (uint3)round(saturate(rgb) * 255.0f);
    uint p = b.x | (b.y << 8u) | (b.z << 16u);
    float2 e = float2((float)(p & 0xFFFu), (float)((p >> 12u) & 0xFFFu)) / 2047.5f - 1.0f;
    float3 n = float3(e, 1.0f - abs(e.x) - abs(e.y));
    float t = saturate(-n.z);
    n.x -= (n.x >= 0.0f) ? t : -t;
    n.y -= (n.y >= 0.0f) ? t : -t;
    float len2 = dot(n, n);
    return (len2 > 1e-12f) ? (n * rsqrt(len2)) : float3(0.0f, 0.0f, 1.0f);
}

// Exact GTA VI 16-bit tangent-space coat normal (`Extra4.ba` on matId 13/15/16/17, verified 1:1 in
// `509c6f5687ee4a8a:0530..0688`, `b83c0eb36755cd84:0520..05fc`, `f7856b17a664eb79:0504..0660`, `b2b24814c181f319:0538..0664`).
inline float3 RageDecodeCoatNormalOct16TS(float2 ba, float3 N)
{
    float2 e = saturate(ba) * 2.0f - 1.0f;
    float x = (e.x + e.y) * 0.5f;
    float y = (e.x - e.y) * 0.5f;
    float z = 1.0f - abs(x) - abs(y);
    float3 ts = normalize(float3(x, y, z));
    float sgn = (N.z >= 0.0f) ? 1.0f : -1.0f;
    float a = rcp(sgn + N.z);
    float b = N.x * N.y * a;
    float3 b1 = float3(sgn * N.x * N.x * a - 1.0f, sgn * b, sgn * N.x);
    float3 b2 = float3(b, N.y * N.y * a - sgn, N.y);
    return normalize(ts.x * b1 + ts.y * b2 + ts.z * N);
}

// Exact IEC 61966-2-1 sRGB -> linear curve (`e719b4c6e4da60b5.pixel.asm:754-916`).
inline float3 RageIecSrgbToLinear(float3 c)
{
    float3 s = saturate(c);
    float3 lo = s * (1.0f / 12.92f);
    float3 hi = pow(max((s + 0.055f) * (1.0f / 1.055f), 0.0f.xxx), 2.4f.xxx);
    return float3(
        s.r <= 0.04045f ? lo.r : hi.r,
        s.g <= 0.04045f ? lo.g : hi.g,
        s.b <= 0.04045f ? lo.b : hi.b);
}

// Decode GTA VI RGB9E5 pre-exposed HDR self-emissive (`Extra4`, `1b14318ca02eeada`).
// Rejects zero and sentinel non-emissive clear alpha (`a == 0xFF` / `exp >= 30`).
inline float3 RageDecodeRgb9e5(float4 extra4)
{
    uint4 b = (uint4)round(saturate(extra4) * 255.0f);
    uint raw = b.x | (b.y << 8u) | (b.z << 16u) | (b.w << 24u);
    if (raw == 0u || b.w == 255u || (raw >> 27u) >= 30u)
        return float3(0.0f, 0.0f, 0.0f);
    int exp = (int)((raw >> 27u) & 0x1Fu) - 24;
    float scale = ldexp(1.0f, exp);
    float3 em = float3((float)(raw & 0x1FEu), (float)((raw >> 9u) & 0x1FEu), (float)((raw >> 18u) & 0x1FEu)) * scale;
    return all(isfinite(em)) ? max(em, 0.0f.xxx) : float3(0.0f, 0.0f, 0.0f);
}

struct RageDecodedMaterial
{
    uint   matId;
    uint   matFlags;
    float3 diffuse;
    float3 specularF0;
    float  roughness;
    float  metallic;
    float3 normalW;
    float  translucency;
    float3 transmissionColor;
    float3 emissive;
    float3 hairHeadNormalW;
    float3 hairTangentW;
    float  anisotropy;
    float  darnerAux;
    float  darnerParam6;
    uint   darnerMatClass;
};

// Pure GTA VI G-buffer decode -> physical PBR parameters in pre-exposed working space.
// Handles every verified `kRageMatFlags[32]` class (`d45b2b89640bf050`, `002e93a6cc2aa355`,
// `1b14318ca02eeada`, `a944b2f732760372`, and `05a8a301c0003780` GBuffer5 wetness/puddles).
inline RageDecodedMaterial RageDecodeGBufferMaterial(
    float4 gbuf0,
    float4 gbuf1,
    float4 gbuf2,
    float4 extra3,
    float4 extra4,
    float3 V,
    float4 gbuf5 = float4(0.0f, 0.0f, 0.0f, 1.0f))
{
    RageDecodedMaterial m = (RageDecodedMaterial)0;
    m.matId = ((uint)round(saturate(gbuf0.a) * 255.0f)) & 31u;
    m.matFlags = RageDecodeMatFlags(m.matId);

    bool isSkin      = (m.matFlags & RAGE_MAT_SKIN) != 0u;
    bool isEye       = (m.matFlags & RAGE_MAT_EYE_CORNEA) != 0u;
    bool isHair      = (m.matFlags & RAGE_MAT_HAIR) != 0u;
    bool isCloth     = (m.matFlags & RAGE_MAT_CLOTH) != 0u;
    bool isClothSheen = (m.matFlags & (RAGE_MAT_CLOTH | RAGE_MAT_SHEEN_FOL)) == (RAGE_MAT_CLOTH | RAGE_MAT_SHEEN_FOL);
    bool isClothSss  = isClothSheen && ((m.matFlags & RAGE_MAT_SSS) != 0u);
    bool isClearcoat = (m.matFlags & RAGE_MAT_CLEARCOAT) != 0u;
    bool isHaze      = (m.matFlags & RAGE_MAT_HAZE) != 0u;
    bool isBlurTrans = (m.matFlags & RAGE_MAT_BLUR_TRANS) != 0u;
    bool isEmissive  = ((m.matFlags & RAGE_MAT_EMISSIVE) != 0u) && !isClearcoat;
    bool isRetro     = (m.matId == 9u || m.matId == 23u || m.matId == 25u);
    // Live `*scene + 0x2C0` iridescence thickness fade (`+0x144` at `[511].z`) and
    // cloth sheen/aniso tuning (`+0x13C` `clothBaseRough`, `+0x140` `clothSheenDesat` at `[507].xy`).
    uint csCount = 0u, csStride = 0u;
    t_CloudShadowParams.GetDimensions(csCount, csStride);
    float iridFade = 0.05f;
    float clothBaseRough = 0.88f;
    float clothSheenDesat = 0.5f;
    if (csCount >= 512u)
    {
        float4 mt = t_CloudShadowParams[511u];
        if (mt.w > 0.5f && isfinite(mt.z) && mt.z > 1e-5f && mt.z <= 1.0f)
            iridFade = mt.z;
        float4 ct = t_CloudShadowParams[507u];
        if (ct.z > 0.5f)
        {
            if (isfinite(ct.x) && ct.x >= 0.01f && ct.x <= 1.0f)
                clothBaseRough = ct.x;
            if (isfinite(ct.y) && ct.y >= 0.0f && ct.y <= 1.0f)
                clothSheenDesat = ct.y;
        }
    }
    // Retail `Game\shaders.rpf` audit: `matId 2` is `ANISOTROPY` (brushed metal) and `matId 27` is
    // `TERRAIN_GLINTS_TRANSLUCENCY` — NEVER vegetation! Foliage uses `matId 5` (`TRANSLUCENCY`).
    bool isVeg       = false;

    float3 n;
    float3 nHeadOut = float3(0.0f, 0.0f, 1.0f);
    float3 tStrand = float3(0.0f, 0.0f, 1.0f);
    float hairAO = 1.0f;
    if (isHair)
    {
        // Exact GTA VI `matId == 6` (`RAGE_MAT_HAIR`) G-buffer layout (`a944b2f732760372.pixel.asm:335-414, 702-837`):
        // - `GBuffer1.gba` (Oct24) = per-strand shading normal `N_strand`
        // - `Extra4.ba`    (Oct16) = smooth macro head/limb normal `N_head`
        // - `Extra4.r` + `Extra4.g[4..6]` = 8-octant Duff-2017 ONB angle -> unit strand tangent `T_strand` perp `N_strand`
        // - `Extra4.g[0..3]` = 4-bit hair self-occlusion `hairAO` (`0..15`)
        float3 nStrand = RageDecodeOct24(gbuf1.gba);
        float3 nHead = any(extra4.ba > 1e-4f) ? RageDecodeOct16(extra4.ba) : nStrand;
        if (dot(nHead, V) < 0.04f)
            nHead = normalize(nHead - V * (dot(nHead, V) - 0.04f));
        nHeadOut = nHead;

        uint g8 = (uint)round(saturate(extra4.g) * 255.0f);
        hairAO = (float)(g8 & 15u) * (1.0f / 15.0f);

        float s = 0.70710678f * saturate(extra4.r);
        float c = sqrt(saturate(1.0f - s * s));
        bool swapUV = ((g8 >> 4u) & 1u) != 0u;
        float u = swapUV ? c : s;
        float v = swapUV ? s : c;
        if (((g8 >> 5u) & 1u) != 0u) u = -u;
        if (((g8 >> 6u) & 1u) != 0u) v = -v;

        float sgn = (nStrand.z >= 0.0f) ? 1.0f : -1.0f;
        float invZ = rcp(sgn + nStrand.z);
        float b = nStrand.x * nStrand.y * invZ;
        float3 e1 = float3(sgn * nStrand.x * nStrand.x * invZ - 1.0f, sgn * b, sgn * nStrand.x);
        float3 e2 = float3(b, nStrand.y * nStrand.y * invZ - sgn, nStrand.y);
        tStrand = normalize(u * e1 + v * e2);

        // Preserve GTA VI's crisp per-strand `nStrand` wave normals (`GBuffer1.gba`) so every curl and
        // combed lock keeps razor-sharp 4K specular ribbons in `u_RRNormalsAndRoughness` & `evalHair`,
        // while `PathTracerSurfaceBridgeDonut.hlsli` uses smooth macro `nHead` (`Extra4.ba`) for `faceN`
        // (eliminating the 2x2 dither grid without blurring strands!). Only nudge toward `nHead` when
        // a back-facing strand would dip below the camera horizon.
        float nsDotV = dot(nStrand, V);
        n = (nsDotV < 0.0f && dot(nHead, V) > nsDotV)
            ? normalize(lerp(nStrand, nHead, smoothstep(0.0f, -0.35f, nsDotV)))
            : nStrand;
    }
    else
    {
        n = RageDecodeOct24(gbuf1.gba);
        nHeadOut = n;
    }
    float nDotV = dot(n, V);
    // Retail `a9a0b814cd938ec0` keeps `N` unflipped at `dot(N, V) < 0` (`NoV = max(1e-4, abs(NoV))`);
    // flipping `matId == 5` normals at `0.0f` turned downward-facing grazing leaf undersides into
    // 4.86x-blue upward sky mirrors! Keep `-0.5f` so only severely inverted normals flip.
    if (nDotV < -0.5f)
    {
        n = -n;
        nDotV = -nDotV;
    }
    if (nDotV < 0.04f)
        n = normalize(n - V * (nDotV - 0.04f));

    // BUG-34: Exact retail Duff-2017 ONB tangent & signed anisotropy decode across ALL 4 anisotropic
    // materials (`matId 2` `e9dc7a3a`, `matId 13` `509c6f56`, `matId 18` `eb85ee57`, `matId 19` `677ea27c`).
    if (m.matId == 2u || m.matId == 13u || m.matId == 18u || m.matId == 19u)
    {
        float drynessA = 1.0f - saturate(extra3.g);
        float sA = 0.0f;
        bool swapA = false;
        float anisoRaw = 0.0f;
        if (m.matId == 13u)
        {
            uint e4r8 = (uint)round(saturate(extra4.r) * 255.0f);
            swapA = (e4r8 & 64u) != 0u;
            bool negA = (e4r8 & 128u) != 0u;
            float ang01 = (float)(e4r8 & 63u) * (1.0f / 63.0f);
            sA = 0.70710678f * ang01;
            anisoRaw = negA ? -0.8f : 0.8f;
        }
        else
        {
            float e4gS = saturate(extra4.g);
            uint qA = (uint)floor(e4gS * (255.0f / 128.0f) + (1.0f / 255.0f));
            swapA = (qA & 1u) != 0u;
            float aniso01 = saturate((e4gS - (float)qA * (128.0f / 255.0f)) * (255.0f / 127.0f));
            anisoRaw = clamp(aniso01 * 2.0f - 1.0f, -0.95f, 0.95f);
            sA = 0.70710678f * saturate(extra4.r);
        }
        float anisoEff = clamp(anisoRaw, -0.95f, 0.95f) * drynessA;
        if (abs(anisoEff) > 0.01f)
        {
            float cA = sqrt(saturate(1.0f - sA * sA));
            float uA = swapA ? cA : sA;
            float vA = swapA ? sA : cA;
            float sgnA = (n.z >= 0.0f) ? 1.0f : -1.0f;
            float invZA = rcp(sgnA + n.z);
            float bA = n.x * n.y * invZA;
            float3 e1A = float3(sgnA * n.x * n.x * invZA - 1.0f, sgnA * bA, sgnA * n.x);
            float3 e2A = float3(bA, n.y * n.y * invZA - sgnA, n.y);
            tStrand = normalize(uA * e1A + vA * e2A);
            m.anisotropy = anisoEff;
        }
    }

    float rawRough = 1.0f - saturate(gbuf1.r);

    // Exact GTA VI F0 curve (`d45b2b89`, `5a53c4e2`, `TL_PS_PBR_MATERIAL_SKIN @020C..@02CC`):
    // `x2 = spec^2`, `f0 = x2 * (2 - x2)`. Skin uses full RGB `gbuf2.rgb`; eyes & `matId == 19` use `gbuf2.r`.
    float3 specIn = (isEye || isClothSss) ? gbuf2.rrr : gbuf2.rgb;
    float3 x2 = saturate(specIn) * saturate(specIn);
    float3 f0 = saturate(x2 * (2.0f - x2));
    float f0Max = max(f0.r, max(f0.g, f0.b));
    float rawMetal = saturate((f0Max - 0.16f) / 0.64f);
    float metal = (isSkin || isEye || isHair || isCloth || isVeg) ? 0.0f : rawMetal;

    float3 baseAlb = saturate(gbuf0.rgb);

    // Exact GTA VI translucency decoding across all 30 retail `TL_PS_PBR_MATERIAL_*` shaders:
    // - `matId 27` (`TERRAIN_GLINTS_TRANSLUCENCY`): high 4 bits / 15 = Burley+HG trans, low 4 bits = glint ID.
    // - `matId 5` (`TRANSLUCENCY`): full 8-bit `gbuf2.a` Burley+HG trans across all slat/lampshade orientations.
    // - `matId 2/3/7/11/12/18/19/20` (non-clearcoat/non-retro/non-emissive/non-haze/non-blurTrans): optional `gbuf2.a` trans.
    float trans = 0.0f;
    if ((m.matFlags & RAGE_MAT_PACKED_A4) != 0u)
    {
        uint a8 = (uint)round(saturate(gbuf2.a) * 255.0f);
        if ((m.matFlags & RAGE_MAT_TRANSLUCENT) != 0u)
            trans = (float)((a8 >> 4u) & 15u) * (1.0f / 15.0f);
    }
    else if ((m.matFlags & RAGE_MAT_TRANSLUCENT) != 0u)
    {
        trans = saturate(gbuf2.a);
    }
    else if (m.matId != 0u && !isClearcoat && !isSkin && !isEye && !isHair && !isEmissive && !isHaze && !isBlurTrans
        && (m.matFlags & (RAGE_MAT_SPECIAL9 | RAGE_MAT_DUAL_LAYER)) == 0u && gbuf2.a > 0.004f)
    {
        // BUG-58: Retail `78a7a69c`/`1250dc06` has ZERO `abs(n.z) < 0.65` cloth gate — horizontal
        // patio umbrella canopies (`|N.z| ~ 0.85..0.99`) require full `gbuf2.a` translucency!
        trans = saturate(gbuf2.a);
    }

    // Exact GTA VI GBuffer5 wetness & standing rainwater puddles (`+0x0DA0`, `05a8a301c0003780.pixel.asm`):
    // - `gbuf5.rgb` (Oct24) = wet/puddle surface normal `N_wet` (flat `(0,0,1)` on standing rainwater puddles)
    // - `gbuf5.a` = `1.0` on dry surfaces, `< 1.0` on wet coats & standing puddles
    //   (`wetCoat = saturate((1 - gbuf5.a) / (128.5/255.0))`, `puddleMask = smoothstep(0.99, 1.0, N_wet.z^10 * wetCoat)`).
    // - CRITICAL (`05a8a301` L10616): `05a8a301` NEVER darkens `gbuf0.rgb` (porosity darkening is already baked
    //   into `gbuf0.rgb` during the G-buffer pass!) and keeps TWO separate lobes: rough wet substrate attenuated
    //   by `(1 - F_water * wetCoat)` + smooth dielectric `F0 = 0.02` water coat (`DARNER_BSDF_CLASS_WETCOAT`).
    float wetCoat = 0.0f;
    float puddleFactor = 0.0f;
    float rawWetVal = 0.0f;
    float3 nWet = n;
    if (!isEye && gbuf5.a < 0.996f && (isHair || any(gbuf5.rgb > 1e-4f)))
    {
        rawWetVal = saturate(1.0f - saturate(gbuf5.a));
        wetCoat = saturate(rawWetVal * (255.0f / 128.5f));
        if (!isHair && any(gbuf5.rgb > 1e-4f))
        {
            nWet = RageDecodeOct24(gbuf5.rgb);
            float nwDotV = dot(nWet, V);
            if (nwDotV < -0.5f) { nWet = -nWet; nwDotV = -nwDotV; }
            if (nwDotV < 0.04f) nWet = normalize(nWet - V * (nwDotV - 0.04f));
            float nz2 = saturate(nWet.z) * saturate(nWet.z);
            float nz4 = nz2 * nz2;
            float nz10 = nz4 * nz4 * nz2;
            puddleFactor = smoothstep(0.99f, 1.00f, nz10 * wetCoat);
        }
    }
    // Exact retail `05a8a301c0003780` dual-normal wetness: NEVER overwrite `N_base` (`n`, GBuffer1)
    // with `nWet` (`GBuffer5`)! Submerged 3D POM storm drain grates & rough asphalt keep their full
    // 3D `N_base` for substrate diffuse/specular, while `nWet` is carried separately into
    // `ShadingData::GeometryNormal()` (`m.hairHeadNormalW`) exclusively for the top `F0 = 0.02`
    // water-film specular coat & Fresnel transmission inside `DarnerFalcorBSDF`!

    float effRough = rawRough;
    float3 effF0 = f0;

    // Exact retail GTA VI Clearcoat family (`matId 1/13/14/15/16/17`, verified 1:1 from `Game\shaders.rpf`):
    // - `matId 1`  (`d45b2b89`): `g2a` b7=highIOR, b0..6=coat/127; `E4.r`=coatRough; `E4.gba`=Oct24 world N_coat
    // - `matId 17` (`b2b24814`, metallic car paint!) & `matId 13` (`509c6f56`): `g2a` same; `E4.g`=coatRough; `E4.ba`=Oct16 TS N_coat
    // - `matId 14` (`801757b6`): `g2a` same; `E4.a`=coatRough; shares base N
    // - `matId 15` (`b83c0eb3`) & `matId 16` (`f7856b17`, pearlescent car paint!): `g2a` low4/15=coat, high4/15=coatRough;
    //   `E4.g` b7=highIOR; `E4.ba`=Oct16 TS N_coat!
    if (isClearcoat)
    {
        uint g2a = (uint)round(saturate(gbuf2.a) * 255.0f);
        uint e4g = (uint)round(saturate(extra4.g) * 255.0f);
        bool packed44 = (m.matId == 15u || m.matId == 16u);
        bool highCoatIor = (m.matId == 15u)
            ? (e4g != 0u)
            : (packed44 ? ((e4g & 0x80u) != 0u) : ((g2a & 0x80u) != 0u));
        float coatF0 = highCoatIor ? 0.08f : 0.04f;
        float rawCoat = packed44
            ? ((float)(g2a & 0x0Fu) * (1.0f / 15.0f))
            : ((float)(g2a & 0x7Fu) * (1.0f / 127.0f));
        float coatW = saturate(rawCoat * (1.0f - saturate(extra3.y)));
        float coatRough = packed44
            ? ((float)((g2a >> 4u) & 0x0Fu) * (1.0f / 15.0f))
            : ((m.matId == 1u) ? saturate(extra4.r)
                : ((m.matId == 14u) ? saturate(extra4.a) : saturate(extra4.g)));
        if (coatW > 0.004f)
        {
            // BUG-64: Keep `N_base` (`n`, flake/orange-peel) and `N_coat` (`nHeadOut`, smooth panel)
            // 100% separate matching retail `b2b24814` & `d45b2b89` instead of blending `n` toward `cn`!
            float3 coatN = n;
            if (m.matId == 1u)
            {
                if (any(extra4.gba > 1e-4f))
                {
                    float3 cn = RageDecodeOct24(extra4.gba);
                    float cnDotV = dot(cn, V);
                    if (cnDotV < -0.5f) { cn = -cn; cnDotV = -cnDotV; }
                    if (cnDotV < 0.04f) cn = normalize(cn - V * (cnDotV - 0.04f));
                    if (all(isfinite(cn)) && dot(cn, n) > 0.25f)
                        coatN = cn;
                }
            }
            else if (m.matId != 14u)
            {
                float3 cn = RageDecodeCoatNormalOct16TS(extra4.ba, n);
                float cnDotV = dot(cn, V);
                if (cnDotV < 0.04f) cn = normalize(cn - V * (cnDotV - 0.04f));
                if (all(isfinite(cn)) && dot(cn, n) > 0.25f)
                    coatN = cn;
            }
            nHeadOut = coatN;
            // Exact `d45b2b89:0009e8..000be0`: rough coat blurs under-coat base (`max`, NEVER `min`),
            // and reduces under-coat `F0` across the two-interface air -> coat -> base boundary!
            effRough = lerp(effRough, max(effRough, coatRough), coatW);
            float sqrtCoatF0 = sqrt(coatF0);
            float nCoat = (1.0f + sqrtCoatF0) / max(1.0f - sqrtCoatF0, 1e-4f);
            float3 rBase = sqrt(effF0);
            float3 rUnder = saturate((rBase * (1.0f + nCoat) + (1.0f - nCoat)) / max(rBase * (1.0f - nCoat) + (1.0f + nCoat), 1e-4f));
            effF0 = lerp(effF0, rUnder * rUnder, coatW);
            m.darnerMatClass = DARNER_BSDF_CLASS_CLEARCOAT;
            m.darnerAux = coatW;
            // Pack 1-bit `highCoatIor` (0.08 vs 0.04) in bit 5 and non-linear 5-bit `sqrt(coatRough)` in bits 0..4
            // (sub-0.005 precision across glossy car clearcoat `[0, 0.25]`, matching retail `alphaCoat >= 0.001`!).
            uint r5 = min((uint)round(sqrt(saturate(coatRough)) * 31.0f), 31u);
            m.darnerParam6 = (float)((highCoatIor ? 32u : 0u) | r5) * (1.0f / 63.0f);
            // Exact retail `f7856b17a664eb79` (`matId 16` `CLEARCOAT_IRIDESCENCE`, pearlescent car paint):
            // `Extra4.r = thickness_unorm` (`D_um = 3*E4.r`), `Extra4.g[0..6]/127 = ior_unorm` (`eta2 = 1 + 2*ior`).
            // Carried losslessly via `m.transmissionColor` (`data.Transmission()`, 0 extra bytes!).
            if (m.matId == 16u)
            {
                float drynessI = 1.0f - saturate(extra3.y);
                float thickUnorm = saturate(extra4.r);
                float iorUnorm = (float)(e4g & 0x7Fu) * (1.0f / 127.0f);
                float iridFactor = smoothstep(0.0f, max(iridFade, 1e-5f), thickUnorm) * drynessI;
                if (iridFactor > 0.004f)
                    m.transmissionColor = float3(iridFactor, thickUnorm, iorUnorm);
            }
        }
    }
    else if (isHaze)
    {
        // Exact GTA VI `TL_PS_PBR_MATERIAL_HAZE_42ad1e50` (`be640574342f9145`, `matId 10`):
        // Dual-lobe GGX specular sharing `N` & `F0`: `lerp(sharp(r~0.045), haze(clamp(1-gbuf1.r, 0, 0.2)), (1-extra3.g)*gbuf2.a)`.
        // Packed in bits `[0..4]` (`bit 5 == 0`) so `bit 5 == 1` sub-modes carry `RETROREFLECTION` & `IRIDESCENCE`.
        float roughHaze = clamp(rawRough, 0.0f, 0.2f);
        float hazeWeight = saturate((1.0f - saturate(extra3.g)) * saturate(gbuf2.a));
        // BUG-38: Preserve crisp mirror base lobe (`0.004f`) on metallic/high-F0 `matId 10` dusty
        // AND clean bathroom/vanity mirrors, and ALWAYS classify mirror-sharp `matId 10` as
        // `DARNER_BSDF_CLASS_HAZE` (`bit 5 == 0`) even where `hazeWeight == 0` so 100% of the mirror
        // enters upstream NVIDIA PSR cleanly instead of splitting clean vs dusty pixels!
        bool isMirrorHaze = (metal > 0.70f || f0Max > 0.60f);
        effRough = isMirrorHaze ? 0.004f : 0.045f;
        if (isMirrorHaze || (hazeWeight > 0.004f && roughHaze > 0.001f))
        {
            uint r5 = min((uint)round(saturate(roughHaze * 5.0f) * 31.0f), 31u);
            m.darnerMatClass = DARNER_BSDF_CLASS_HAZE;
            m.darnerAux = isMirrorHaze ? hazeWeight : hazeWeight;
            m.darnerParam6 = (float)r5 * (1.0f / 63.0f); // bit 5 == 0 -> HAZE
        }
    }
    else if (isBlurTrans)
    {
        // Exact GTA VI `TL_PS_PBR_MATERIAL_BLURTRANSMISSION_42ad1e50` (`0e44bcc54eaebe5f`, `matId 28`):
        // - `trans = saturate((1 - extra3.g) * max(gbuf2.a, 0))`
        // - `diffScale = 1 - 0.6 * saturate(2 * trans)` scales front diffuse
        // - `Extra4.rgb` = frosted blurred background transmission albedo/tint
        // - Exact Burley/HG backlit direct phase (`DARNER_BSDF_CLASS_BLURTRANS`).
        float btTrans = saturate((1.0f - saturate(extra3.g)) * saturate(gbuf2.a));
        if (btTrans > 0.004f)
        {
            float trans2 = saturate(2.0f * btTrans);
            float u = exp2((0.09137069f * trans2 * trans2 - 0.09617967f) / max(1e-4f, 0.2f * btTrans));
            float burleyT = saturate(0.25f * u * (u * u + 3.0f));
            baseAlb *= (1.0f - 0.6f * trans2);
            trans = btTrans;
            m.transmissionColor = saturate(extra4.rgb);
            m.darnerMatClass = DARNER_BSDF_CLASS_BLURTRANS;
            m.darnerAux = btTrans;
            m.darnerParam6 = burleyT;
        }
    }

    if (isEye)
    {
        // Exact GTA VI `TL_PS_PBR_MATERIAL_EYE_42ad1e50_Wrapped` (`matId == 21/22`):
        // - `Extra3.r` bit 7 = baked eyelid/socket cavity AO valid; bits `[0..5] / 63.0` = `eyeAO` (`0.32..0.56` under eyelids!)
        // - `Extra4.b` = exact `irisMask` (`0` = sclera, `1` = iris/pupil; forced `0` if `Extra4.g & 8 != 0`)
        // - `GBuffer2.a` = `1 - corneaCoatW` (`0x00` -> `corneaCoatW = 1.0`)
        // - Pupil crush (`saturate((luma - 0.002) * 333.33)`) + iris metallic/caustic diffuse attenuation
        // - Dual-lobe wet cornea coat (`DARNER_BSDF_CLASS_WETCOAT`) over matte sclera (`fUnder = 0`) / deep iris!
        uint e3r = (uint)round(saturate(extra3.r) * 255.0f);
        float eyeAO = ((e3r & 0x80u) != 0u) ? ((float)(e3r & 63u) * (1.0f / 63.0f)) : 1.0f;
        uint e4g = (uint)round(saturate(extra4.g) * 255.0f);
        float irisMask = ((e4g & 8u) == 0u) ? saturate(extra4.b) : 0.0f;
        float corneaCoatW = 1.0f - saturate(gbuf2.a);

        float eyeLuma = dot(baseAlb, float3(0.2125f, 0.7154f, 0.0721f));
        float pupilRamp = saturate((eyeLuma - 0.002f) * 333.33334f);
        // Stock `TL_PS_PBR_MATERIAL_EYE` + multiplicative `ped_standard_eye_cap_decal` + 3D iris caustic:
        // preserve full depth of `eyeAO` (no bright +0.22 washout!), apply soft physical upper-eyelid
        // shadow gradient across the top hemisphere of the eyeball (`n.z > 0`, replacing the skipped
        // forward `ped_standard_eye_cap_decal`), and recess concave iris albedo under the wet cornea.
        float upperLidShadow = lerp(1.0f, 0.50f, smoothstep(-0.08f, 0.42f, n.z));
        float eyeDiffAO = saturate(eyeAO * 0.88f + 0.06f) * upperLidShadow;
        float eyeSpecAO = saturate(pow(max(eyeAO, 0.001f), 1.5f) * 0.85f + 0.15f) * lerp(1.0f, 0.65f, smoothstep(0.05f, 0.45f, n.z));
        float irisDiffuseScale = lerp(0.72f, pupilRamp * 0.56f, irisMask);
        baseAlb = saturate(baseAlb * eyeDiffAO * irisDiffuseScale);

        // Under-coat interface (`@1254..@1382`): sclera has `fUnder = 0` (matte under smooth wet cornea);
        // iris has subtle pigmented under-coat specular (`F0_base * pupilRamp`).
        effF0 = lerp(float3(0.002f, 0.002f, 0.002f), baseAlb * 0.08f * pupilRamp, irisMask) * eyeSpecAO;
        effRough = lerp(0.55f, 0.35f, irisMask);

        float corneaW = saturate(corneaCoatW * eyeSpecAO);
        if (corneaW > 0.01f)
        {
            m.darnerMatClass = DARNER_BSDF_CLASS_WETCOAT;
            m.darnerAux = corneaW;
            m.darnerParam6 = clamp(rawRough * 0.24f, 0.045f, 0.10f);
        }
    }
    else if (isHair)
    {
        // Exact GTA VI `a944b2f732760372` / `e5a6ec7657990b89` Hair G-buffer decode:
        // - Keep untouched linear `baseAlb` (`gbuf0.rgb`) so Chiang Eq. 6 `log2(baseAlb)` & `LUT3` stay exact.
        // - Keep `effRough >= 0.28` for DLSS-RR real skinned motion vectors (raw `rawRough` passed in `darnerParam6`).
        // - Pass exact retail `gbuf2.a` (per-pixel strand backlit/wrap mask `[0..1]`, `e5a6ec76 @2570`) via
        //   `trans` (`data.DiffuseTransmission()`), with `m.transmissionColor = baseAlb` so DLSS-RR albedo stays `baseAlb`.
        // BUG-62 (`8be3f98f` `TL_PS_PBR_MATERIAL_HAIR_WETNESS`): On wet/oiled hair & dreadlocks
        // (`wetCoat > 0.004f`), tighten specular roughness `rawRough * (1 - 0.4 * wetCoat)` and
        // boost Fresnel specular cavity toward oiled sheen (`0.046 -> 0.068`).
        float hairRoughWet = (wetCoat > 0.004f) ? clamp(rawRough * (1.0f - 0.4f * wetCoat), 0.045f, 1.0f) : rawRough;
        float specCavity = max(0.5f, saturate(21.5234489f * f0.r));
        float f0Hair = specCavity * lerp(0.0464609563f, 0.068f, wetCoat);

        m.darnerMatClass = DARNER_BSDF_CLASS_HAIR;
        m.darnerAux = hairAO;
        m.darnerParam6 = hairRoughWet;
        effRough = clamp(rawRough, 0.28f, 0.72f);
        effF0 = f0Hair.xxx;
        trans = saturate(gbuf2.a);
        m.transmissionColor = baseAlb;
    }
    else if (isCloth)
    {
        // Exact GTA VI Sheen / Cloth family (`matId 7` `78a7a69c077ecfdc` `TL_PS_PBR_MATERIAL_SHEEN`,
        // `matId 18` `e719b4c6e4da60b5` `SHEEN_ANISO`, `matId 19` `5a53c4e2b9144bea` `SHEEN_ANISO_SSS`,
        // `matId 20` `SHEEN_IRIDESCENCE`):
        // - `GBuffer1.r` = `1 - sheenRough` (Charlie microfiber lobe roughness, NOT base GGX roughness!)
        // - `Extra3.g` = wetness attenuation -> `dryness = 1 - Extra3.g`
        // - `matId 7` (`!isClothSheen`): `Extra4.rgb` = direct linear 8-bit `sheenColor * dryness`;
        //   `Extra4.a` = `baseRoughDry = max(0.1, Extra4.a)` (`78a7a69c:0007ac..000a50`)!
        // - `matId 18/19` (`isClothSheen`): `Extra4.ba` = RGB555 sRGB->linear `sheenColor * dryness`,
        //   `baseRoughDry = isClothSss ? gbuf2.g : 0.88`.
        // - Exact 2-lobe `DARNER_BSDF_CLASS_SHEEN` (Estevez-Kulla Charlie sheen + `baseRough` GGX/diffuse
        //   attenuated by `1 - max3(sheenColor) * E_sheen` + exact retail Burley/HG backlit cloth!).
        float dryness = 1.0f - saturate(extra3.g);
        float3 sheenColor;
        float baseRoughDry;
        float sheenRoughOut = clamp(rawRough, 0.045f, 1.0f);
        if (m.matId == 20u)
        {
            // Exact retail `95088e9dd85295fd:000510..000b80` (`SHEEN_IRIDESCENCE`):
            // `GBuf1.r` = `1 - baseRough` (NOT sheenRough!), `Extra4.a` = sheenWeight (`sheenColor = sqrt(baseAlb) * E4.a * dryness`).
            sheenColor = sqrt(max(baseAlb, 0.0f.xxx)) * saturate(extra4.a) * dryness;
            baseRoughDry = rawRough;
            sheenRoughOut = 0.45f;
        }
        else if (isClothSheen)
        {
            // BUG-34: Exact retail `eb85ee57dc64978f` (`matId 18`) & `677ea27c05f1a634` (`matId 19`):
            // 1. Decode RGB555 `sheenColor` in `Extra4.ba`, scaled by `dryness`.
            // 2. Boost base GGX `F0` by `25.0 * f0Raw * sheenColor` (`000ef8..000f54`).
            // 3. Bit 15 (`u16 & 0x8000`) desaturates `f0Sheen` (NOT `sheenColor`) on BOTH matId 18 & 19
            //    by live `*scene+0x2C0[+0x140]` (`clothSheenDesat`).
            // 4. Blend `effF0` and conserve diffuse albedo by `(1 - max3(effF0)) / (1 - max3(f0Raw))`.
            // 5. Load `matId 18` `baseRoughDry` live from `*scene+0x2C0[+0x13C]` (`clothBaseRough`).
            uint eb = (uint)round(saturate(extra4.b) * 255.0f);
            uint ea = (uint)round(saturate(extra4.a) * 255.0f);
            uint u16 = (ea << 8u) | eb;
            float3 sheenSrgb = float3((float)(u16 & 31u), (float)((u16 >> 5u) & 31u), (float)((u16 >> 10u) & 31u)) * (1.0f / 31.0f);
            sheenColor = RageIecSrgbToLinear(sheenSrgb) * dryness;
            float3 f0Raw = isClothSss ? f0.rrr : f0;
            float3 f0Sheen = saturate(25.0f * f0Raw * sheenColor);
            if ((u16 & 0x8000u) != 0u)
            {
                float luma = dot(f0Sheen, float3(0.2125f, 0.7154f, 0.0721f));
                f0Sheen = lerp(f0Sheen, luma.xxx, clothSheenDesat);
            }
            if (isClothSss)
            {
                float maxSh = max(sheenColor.r, max(sheenColor.g, sheenColor.b));
                float tW = saturate(33.333336f * maxSh);
                float smoothW = tW * tW * (3.0f - 2.0f * tW);
                effF0 = lerp(f0Raw, f0Sheen, smoothW * dryness);
                float maxEffF0 = max(effF0.r, max(effF0.g, effF0.b));
                float3 albUncons = baseAlb / max(1.0f - f0Raw.x, 1e-4f);
                baseAlb = saturate(lerp(baseAlb, albUncons, smoothW) * saturate(1.0f - maxEffF0));
                baseRoughDry = saturate(gbuf2.g);
            }
            else
            {
                // Pair A / BUG-60: Guard `matId == 18` with `smoothW` (matching `matId == 19`) so
                // dark/zero-sheen coated/leather garments never crush `effF0` to `(0,0,0)`!
                float maxSh = max(sheenColor.r, max(sheenColor.g, sheenColor.b));
                float tW = saturate(33.333336f * maxSh);
                float smoothW = tW * tW * (3.0f - 2.0f * tW);
                effF0 = lerp(f0Raw, f0Sheen, smoothW * dryness);
                float maxEffF0 = max(effF0.r, max(effF0.g, effF0.b));
                float maxRawF0 = max(f0Raw.r, max(f0Raw.g, f0Raw.b));
                baseAlb = saturate(baseAlb * saturate(1.0f - maxEffF0) / max(1.0f - maxRawF0, 1e-4f));
                baseRoughDry = lerp(rawRough, clothBaseRough, smoothW);
            }
        }
        else
        {
            sheenColor = saturate(extra4.rgb) * dryness;
            baseRoughDry = max(0.1f, saturate(extra4.a));
        }

        effRough = clamp(lerp(rawRough, baseRoughDry, dryness), 0.045f, 1.0f);
        float clothTrans = saturate(trans * dryness);
        // BUG-30: Do NOT pre-multiply `frontDiffScale` into `baseAlb` here — `StandardBSDF.hlsli`
        // already applies exact retail `1 - 0.6 * saturate(2 * clothTrans)` once on direct lights
        // only (matching `78a7a69c` / `a9a0b814:004F24`, avoiding 0.35x double darkening!).

        // Carry `sheenColor` via `m.transmissionColor` (`data.Transmission()` R11G11B10) and keep
        // `trans = 0` so `estimateSpecDiffBSDF` reports pure `baseAlb` to DLSS-RR while
        // `DARNER_BSDF_CLASS_SHEEN` evaluates backlit cloth directly via `darnerAux = clothTrans`!
        // For `matId 20` (`SHEEN_IRIDESCENCE`, `95088e9dd85295fd`): when `iridFactor > 0.004 && clothTrans <= 0.004`,
        // encode `darnerParam6Raw = 63` sentinel (`sheenRough = 0.45` constant), `darnerAux = sheenWeight`,
        // and carry `(iridFactor, thickness_unorm, ior_unorm)` in `m.transmissionColor` (0 extra bytes!).
        bool encodedSheenIrid = false;
        if (m.matId == 20u && clothTrans <= 0.004f)
        {
            float thickUnorm = saturate(extra4.g);
            float iorUnorm = saturate(extra4.b);
            float iridFactor = smoothstep(0.0f, max(iridFade, 1e-5f), thickUnorm) * saturate(extra4.r) * dryness;
            if (iridFactor > 0.004f)
            {
                m.darnerMatClass = DARNER_BSDF_CLASS_SHEEN;
                m.darnerAux = saturate(extra4.a) * dryness;
                m.darnerParam6 = 1.0f; // raw 63 sentinel = SHEEN_IRIDESCENCE
                m.transmissionColor = float3(iridFactor, thickUnorm, iorUnorm);
                encodedSheenIrid = true;
            }
        }
        if (!encodedSheenIrid)
        {
            m.darnerMatClass = DARNER_BSDF_CLASS_SHEEN;
            m.darnerAux = clothTrans;
            m.darnerParam6 = min(sheenRoughOut, 62.0f / 63.0f); // reserve 63 strictly for SHEEN_IRIDESCENCE
            m.transmissionColor = sheenColor;
        }
        trans = 0.0f;
    }
    else if (isSkin)
    {
        // Exact GTA VI `TL_PS_PBR_MATERIAL_SKIN_42ad1e50` (`01999631eaafe981`) Human Skin (`matId == 29`):
        // - Lobe 1: `rough1 = 1 - gbuf1.r`, Lobe 2: `rough2 = extra4.g`, masked by `1 - gbuf2.a`, full RGB `F0`
        // - Baked 6-bit cavity/socket/nostril/lip-seam AO (`PS_DeferredPedTexturedNC_e02782fe @826C`,
        //   `TL_PS_PBR_MATERIAL_SKIN @0690/@5D68`): when `(Extra4.r & 0x80) != 0` and `(Extra3.r & 0x80) != 0`,
        //   `bakedAO = (Extra3.r & 63) / 63.0` (`diffuse *= bakedAO`, `spec *= pow(bakedAO, 0.25)`).
        // - Backlit SSS (`@0F60..@102C`): `Extra4.a` is thinness (`0` on thick cheeks/nose, `>0` on thin ears/nostril rim).
        //   Front-hemisphere diffuse is NEVER reduced by `diffTrans` (handled in `StandardBSDF.hlsli`!).
        // - Wet/sweat normal blend from `gbuf5` (`002e93a6` L1533-1565)
        uint e4r = (uint)round(saturate(extra4.r) * 255.0f);
        uint e3r = (uint)round(saturate(extra3.r) * 255.0f);
        float skinAO = (((e4r & 0x80u) != 0u) && ((e3r & 0x80u) != 0u))
            ? ((float)(e3r & 63u) * (1.0f / 63.0f))
            : 1.0f;

        baseAlb *= lerp(0.15f, 1.0f, skinAO);
        effF0 = f0 * pow(max(skinAO, 0.04f), 0.25f);
        effRough = clamp(rawRough, 0.045f, 1.0f);

        if (wetCoat > 0.004f)
        {
            float4 swP = t_CloudShadowParams[503];
            float skinWetDenom = max((128.5f / 255.0f) - swP.w, 0.05f);
            float skinWetCoat = saturate(swP.z * rawWetVal / skinWetDenom);
            // BUG-62 (exact retail `TL_PS_PBR_MATERIAL_SKIN_WETNESS` `2c062bc42807dc97`):
            // Apply air->water IOR 1.33 substrate `F0` transform, blend `N_wet = normalize(lerp(n, nWet, rawWetVal))`
            // into `nHeadOut` (keeping `N_base` intact unless `Extra3.r` bit 6 is set!), and evaluate the
            // dedicated glossy `F0 = 0.02`, `rWet = lerp(rawRough, cb_15C0[+0x1C], saturate((cb_15C0[+0x20]*wetCoat)^2))`
            // water/oil/sweat coat lobe (`DARNER_BSDF_CLASS_WETCOAT`) with `(1 - F_coat * wetCoat)` attenuation
            // driven by live `*scene+0x15C0` (entry 174) & `*scene+0x2C0[+0x1FA]` while `V2SkinSss` still
            // runs full Christensen-Burley SSS on `matId == 29`!
            float3 sqF0 = sqrt(max(effF0, 0.0f.xxx));
            float3 rUnder = saturate((2.33f * sqF0 - 0.33f) / max(2.33f - 0.33f * sqF0, 1e-4f));
            effF0 = lerp(effF0, rUnder * rUnder, skinWetCoat);
            float3 skinNWet = normalize(lerp(n, nWet, rawWetVal));
            if ((e3r & 64u) != 0u)
                n = skinNWet;
            nHeadOut = skinNWet;
            float wetRoughT = saturate((swP.y * skinWetCoat) * (swP.y * skinWetCoat));
            float rWetSkin = clamp(lerp(rawRough, swP.x, wetRoughT), 0.032f, 1.0f);
            m.darnerMatClass = DARNER_BSDF_CLASS_WETCOAT;
            m.darnerAux = skinWetCoat;
            m.darnerParam6 = rWetSkin;
        }
        else
        {
            m.darnerMatClass = DARNER_BSDF_CLASS_SKIN;
            m.darnerAux = 1.0f - saturate(gbuf2.a);
            m.darnerParam6 = saturate(extra4.g);
        }

        float sssBack = saturate(extra4.a);
        if (sssBack > 0.004f)
        {
            // Exact retail `01999631` backlit Burley transmission driven by live `t_RageSssProfiles[profId]`
            // (millimeter `invD_mm` at `+0`, `backOffsetGamma` at `+36`, `min/maxBackOffset` (m) at `+40/+44`).
            // Zero `* 5.0` amplification and zero 6x-inflated fallback `d_rgb` -> deep crimson-red ear rim
            // instead of clipped orange-yellow!
            float3 invD_mm = float3(0.556f, 2.880f, 4.561f); // Jason profile 6 fallback (1/mm)
            float backGamma = 1.30f;
            float minD_mm = 0.5f;
            float maxD_mm = 40.0f;
            uint profId = ((uint)round(saturate(extra4.r) * 255.0f)) & 127u;
            uint profBytes = 0u;
            t_RageSssProfiles.GetDimensions(profBytes);
            uint profOff = profId * 48u;
            if (profId > 0u && profOff + 48u <= profBytes)
            {
                float4 pw0 = asfloat(t_RageSssProfiles.Load4(profOff + 0u));
                float4 pw2 = asfloat(t_RageSssProfiles.Load4(profOff + 32u));
                if (all(isfinite(pw0.xyz)) && all(pw0.xyz > 1e-4f) && all(pw0.xyz < 1000.0f))
                    invD_mm = pw0.xyz;
                if (isfinite(pw2.y) && pw2.y > 0.05f && pw2.y < 10.0f)
                    backGamma = pw2.y;
                if (isfinite(pw2.z) && isfinite(pw2.w) && pw2.w > pw2.z && pw2.w <= 0.25f)
                {
                    minD_mm = max(pw2.z * 1000.0f, 0.5f);
                    maxD_mm = max(pw2.w * 1000.0f, minD_mm + 1.0f);
                }
            }
            float d_mm = lerp(minD_mm, maxD_mm, pow(max(0.0f, 1.0f - sssBack), backGamma));
            float3 uBurley = exp2(-0.48089835f * d_mm * invD_mm);
            float3 tBurley = 0.25f * uBurley * (uBurley * uBurley + 3.0f);
            trans = saturate(sssBack);
            m.transmissionColor = saturate(baseAlb * tBurley);
        }
    }
    else if (wetCoat > 0.004f && !isClearcoat && !isRetro && m.matId != 3u)
    {
        // Exact GTA VI `05a8a301c0003780.pixel.asm` Two-Lobe Water Coat / Standing Puddles:
        // - Transform substrate `F0` from air->water interface (IOR 1.33, lines 1628-1668)
        // - Keep substrate `effRough = rawRough` and untouched `baseAlb` (zero double-darkening!)
        // - Pass `wetCoat` & `r_wet = lerp(rawRough, 0.14 * (1 - puddleFactor), wetCoat^2)` to
        //   `DarnerFalcorBSDF` (`DARNER_BSDF_CLASS_WETCOAT`) for separate `F0 = 0.02` water coat +
        //   `(1 - F_water * wetCoat)` transparent under-coat transmission!
        float3 sqF0 = sqrt(max(effF0, 0.0f.xxx));
        float3 rUnder = saturate((2.33f * sqF0 - 0.33f) / max(2.33f - 0.33f * sqF0, 1e-4f));
        effF0 = lerp(effF0, rUnder * rUnder, wetCoat);
        // Exact retail `ebc77e1cefd43d5f:0x000b34, 0x000c30` water-film roughness (`alpha_wet = max(0.001, r_wet^2)`):
        // `r_wet = wetCoat^2 * 0.14 * (1 - puddleFactor)` (crisp `0.032` mirror puddles and damp sheen!).
        float rWet = (wetCoat * wetCoat) * 0.14f * (1.0f - puddleFactor);
        m.darnerMatClass = DARNER_BSDF_CLASS_WETCOAT;
        m.darnerAux = wetCoat;
        m.darnerParam6 = clamp(rWet, 0.032f, 1.0f);
        nHeadOut = nWet;
    }

    // Exact retail `017e20bf` (`matId 9/23` glass-bead `RETROREFLECTION`), `68f05ab8` (`matId 25`
    // prismatic `RETROREFLECTION_DIFFRACTION` with 54 deg TIR LUT + 3-axis hexagonal rainbow diffraction),
    // & `c486b5b0` (`matId 3` `IRIDESCENCE`):
    // Folded cleanly onto `DARNER_BSDF_CLASS_HAZE` bit 5 (`32` glass-bead, `40` prismatic+diffraction,
    // `48` standalone iridescence) with 0 extra bytes!
    if (isRetro && m.darnerMatClass == DARNER_BSDF_CLASS_STANDARD)
    {
        float drynessR = 1.0f - saturate(extra3.g);
        float retroW = saturate(gbuf2.a) * drynessR;
        if (retroW > 0.004f)
        {
            m.darnerMatClass = DARNER_BSDF_CLASS_HAZE;
            m.darnerAux = retroW;
            m.darnerParam6 = ((m.matId == 25u) ? 40.0f : 32.0f) * (1.0f / 63.0f);
            m.transmissionColor = float3(drynessR, 0.0f, 0.0f);
        }
    }
    else if (m.matId == 3u && trans <= 0.004f && m.darnerMatClass == DARNER_BSDF_CLASS_STANDARD)
    {
        float drynessI = 1.0f - saturate(extra3.g);
        float thickUnorm = saturate(extra4.g);
        float iorUnorm = saturate(extra4.b);
        float iridFactor = (extra4.a > 0.0f)
            ? (smoothstep(0.0f, max(iridFade, 1e-5f), thickUnorm) * saturate(extra4.r) * drynessI)
            : 0.0f;
        if (iridFactor > 0.004f)
        {
            m.darnerMatClass = DARNER_BSDF_CLASS_HAZE;
            m.darnerAux = 0.0f;
            m.darnerParam6 = 48.0f * (1.0f / 63.0f); // bit 5 = 1, bit 4 = 1 -> standalone IRIDESCENCE
            m.transmissionColor = float3(iridFactor, thickUnorm, iorUnorm);
        }
    }

    // Unified exact retail `a9a0b814cd938ec0` (`TL_PS_PBR_MATERIAL_TRANSLUCENCY`) Burley thin-sheet +
    // Henyey-Greenstein backlit BRDF across ALL `matId == 5` surfaces (palm fronds, mangrove islands,
    // bamboo blinds, curtains, frosted glass lampshades) and `matId 27`/`2/3/11/12` trans:
    //   - `0007C8`: applies `trans = saturate(trans * (1 - extra3.g))` unconditionally on `matId == 5` too!
    //   - `004F24`/`005318`: NEVER bakes `frontDiffScale = 1 - 0.6 * trans2` into `baseAlb` or indirect
    //     diffuse/DLSS-RR albedo (`StandardBSDF.hlsli` applies `frontDiffScale` ONLY to direct lights!).
    bool keepMetadataTransCol = isHair || isSkin || isBlurTrans || isCloth
        || (m.darnerMatClass == DARNER_BSDF_CLASS_CLEARCOAT)
        || (m.darnerMatClass == DARNER_BSDF_CLASS_HAZE);
    float3 transCol = keepMetadataTransCol ? m.transmissionColor : baseAlb;
    if ((m.matId == 5u || m.matId == 27u || m.matId == 2u || m.matId == 3u || m.matId == 11u || m.matId == 12u)
        && trans > 0.004f && m.darnerMatClass == DARNER_BSDF_CLASS_STANDARD)
    {
        float drynessT = 1.0f - saturate(extra3.g);
        float mat5Trans = saturate(trans * drynessT * (1.0f - metal));
        if (mat5Trans > 0.004f)
        {
            m.darnerMatClass = DARNER_BSDF_CLASS_SHEEN;
            m.darnerAux = mat5Trans;
            // `matId == 5` (`TL_PS_PBR_MATERIAL_TRANSLUCENCY`) has zero Charlie sheen; store `0.0f`
            // (matching `PathTracerSurfaceBridgeDonut.hlsli:811`) so matte `rawRough == 1.0` (`g1.r <= 2`,
            // 97% of motel curtains & 62% of outdoor cloth/foliage!) NEVER collides with the `63u`
            // `SHEEN_IRIDESCENCE` (`matId == 20`) sentinel!
            m.darnerParam6 = 0.0f;
            transCol = float3(0.0f, 0.0f, 0.0f);
            trans = 0.0f;
        }
    }
    else if (!isHair && !isSkin && !isBlurTrans && trans > 0.004f)
    {
        trans = saturate(trans) * 0.45f;
    }

    // BUG-17(a) + BUG-17(b) + BUG-21 + BUG-35 + BUG-38: Upstream `BxDF.hlsli` has `kMinRoughness = 0.04f`.
    // Preserve true sharp mirror reflections (`0.004f`) on pure `STANDARD` isotropic metals AND
    // `matId == 10` (`DARNER_BSDF_CLASS_HAZE`, bit 5 == 0) dusty bathroom/vanity mirrors whose base
    // mirror lobe was explicitly decoded as `effRough = 0.004f` (with delta-safe `StandardBSDF.hlsli`!).
    bool isSharpMirrorMetal = ((m.darnerMatClass == DARNER_BSDF_CLASS_STANDARD && rawRough < 0.04f && metal > 0.70f)
        || (m.darnerMatClass == DARNER_BSDF_CLASS_HAZE && m.darnerParam6 < (31.5f / 63.0f) && effRough < 0.04f))
        && (abs(m.anisotropy) <= 0.01f);
    float minRough = isSharpMirrorMetal ? 0.004f : 0.045f;
    m.normalW = n;
    m.diffuse = baseAlb;
    m.specularF0 = saturate(effF0);
    m.roughness = clamp(effRough, minRough, 1.0f);
    m.metallic = metal;
    m.translucency = trans;
    m.transmissionColor = transCol;
    // BUG-63: `Extra4` RGB9E5 is in pre-exposed units (`SI * pre_exp`); never crush at `50.0` in dark clubs!
    m.emissive = isEmissive ? min(RageDecodeRgb9e5(extra4), 65000.0f.xxx) : float3(0.0f, 0.0f, 0.0f);
    m.hairHeadNormalW = nHeadOut;
    m.hairTangentW = tStrand;
    return m;
}

inline StandardBSDFData RageMakeStandardBSDF(RageDecodedMaterial m)
{
    lpfloat diffTrans = (lpfloat)saturate(m.translucency);
    // CRITICAL (`StandardBSDF.hlsli:106` & `BxDF.hlsli:845`): unmodified RTXPT-v2 expects `data.Diffuse()`
    // to already be energy-conserved by `(1 - metallic)`! Passing unweighted `m.diffuse` leaked bright
    // diffuse albedo into DLSS-RR `u_RRDiffuseAlbedo` on pure chrome & washed out metallic reflections.
    float invMetal = 1.0f - saturate(m.metallic);
    float3 energyConservedDiffuse = m.diffuse * invMetal;
    // `CLEARCOAT`, `SHEEN`, and `HAZE` carry lossless metadata (`sheenColor` / `iridParams`) in
    // `data.Transmission()` with `diffTrans == 0 && specTrans == 0` — never scale by `(1 - metallic)`!
    bool rawTransCarrier = (m.darnerMatClass == DARNER_BSDF_CLASS_CLEARCOAT)
        || (m.darnerMatClass == DARNER_BSDF_CLASS_SHEEN)
        || (m.darnerMatClass == DARNER_BSDF_CLASS_HAZE);
    float3 energyConservedTrans = rawTransCarrier ? m.transmissionColor : (m.transmissionColor * invMetal);
    return StandardBSDFData::make(
        (lpfloat3)energyConservedDiffuse,
        (lpfloat3)m.specularF0,
        (lpfloat)m.roughness,
        (lpfloat)m.metallic,
        (lpfloat3)energyConservedTrans,
        diffTrans,
        (lpfloat)0.0f);
}

// Proactive Material Coverage Status (`mat_audit.rs` 1:1 mirror):
//   0 = Handled (fully decoded), 1 = Approx (single-lobe multi-layer), 2 = Unhandled (unknown matFlags bits!).
static const uint RAGE_MAT_FULLY_HANDLED_MASK =
    RAGE_MAT_CLEARCOAT | RAGE_MAT_TRANSLUCENT | RAGE_MAT_PACKED_A4 | RAGE_MAT_EMISSIVE | RAGE_MAT_DUAL_LAYER
    | RAGE_MAT_HAZE | RAGE_MAT_WET_COAT | RAGE_MAT_WET_PUDDLE | RAGE_MAT_ANISO_BASE | RAGE_MAT_SHEEN_FOL
    | RAGE_MAT_SPECIAL9 | RAGE_MAT_BLUR_TRANS | RAGE_MAT_CLOTH;
static const uint RAGE_MAT_APPROX_LAYER_MASK =
    RAGE_MAT_HAIR | RAGE_MAT_EYE_CORNEA | RAGE_MAT_SKIN | RAGE_MAT_SSS;
static const uint RAGE_MAT_ACCOUNTED_MASK = RAGE_MAT_FULLY_HANDLED_MASK | RAGE_MAT_APPROX_LAYER_MASK;

inline uint RageMatCoverageStatus(uint matId, uint matFlags)
{
    if ((matFlags & ~RAGE_MAT_ACCOUNTED_MASK) != 0u)
        return 2u; // Unhandled flag bits
    if ((matFlags & RAGE_MAT_APPROX_LAYER_MASK) != 0u)
        return 1u; // Approximated multi-layer / specialized lobe
    return 0u;     // Handled
}

inline uint RagePackRgba8(float4 v)
{
    uint4 b = (uint4)round(saturate(v) * 255.0f);
    return (b.x & 0xFFu) | ((b.y & 0xFFu) << 8u) | ((b.z & 0xFFu) << 16u) | ((b.w & 0xFFu) << 24u);
}

// --- Unified Secondary BVH Material Decoder (shared by PathTracerSurfaceBridgeDonut, V2RestirPtBridge, V2WaterRefl) ---

inline bool RageLookupMaterialSidecar(uint routeIdx, uint diffuseSrv, out RageMaterialSidecar outSidecar)
{
    outSidecar = t_RageMaterialSidecar[routeIdx & 0x3FFFu];
    if (((outSidecar.pbrPacked0 & 1u) != 0u) && outSidecar.diffuseSrvCheck == diffuseSrv)
        return true;
    if (diffuseSrv >= 16u)
    {
        uint base = (diffuseSrv * 2654435761u) & 65535u;
        [unroll]
        for (uint p = 0u; p < 8u; ++p)
        {
            RageMaterialSidecar cand = t_RageMaterialSidecar[16384u + ((base + p) & 65535u)];
            if (cand.diffuseSrvCheck == 0u)
                break;
            if (((cand.pbrPacked0 & 1u) != 0u) && cand.diffuseSrvCheck == diffuseSrv)
            {
                outSidecar = cand;
                return true;
            }
        }
    }
    return false;
}

// Decode RAGE routing record `+88` (`d[22]`) packed RGB9E5-like sign-magnitude flat color (`6d7fe7745ab9c6d8:11460`).
inline bool RageDecodePackedRoutingColor(uint packed, out float3 color)
{
    color = float3(0.0f, 0.0f, 0.0f);
    if (packed == 0u)
        return false;
    uint wB = packed;
    uint wG = packed >> 9u;
    uint wR = packed >> 18u;
    float scale = exp2((float)((int)(packed >> 27u) - 24));
    float r = (((wR & 1u) != 0u) ? -1.0f : 1.0f) * (float)(wR & 510u) * scale;
    float g = (((wG & 1u) != 0u) ? -1.0f : 1.0f) * (float)(wG & 510u) * scale;
    float b = (((wB & 1u) != 0u) ? -1.0f : 1.0f) * (float)(wB & 510u) * scale;
    float3 c = float3(r, g, b);
    if (!all(isfinite(c)) || !any(c > 1e-4f))
        return false;
    color = saturate(c);
    return true;
}

// Exact GTA VI Ped 2D `TintPaletteTex` lookup (`97704fab33fefab6.pixel.asm` @ 0x01B8..0x055C).
inline bool RageEvaluatePed2DPaletteTint(
    float3 diffRgb,
    uint tintSrv,
    uint packedRows,
    uint heapLim,
    out float3 outRgb)
{
    outRgb = diffRgb;
    if (tintSrv < 36u || tintSrv >= heapLim)
        return false;
    uint row0 = packedRows & 0xFFu;
    uint row1 = (packedRows >> 8u) & 0xFFu;
    uint row2 = (packedRows >> 16u) & 0xFFu;
    if (row0 == 0xFFu)
        return false;
    Texture2D<float4> pal2D = ResourceDescriptorHeap[NonUniformResourceIndex(tintSrv)];
    uint w = 0u, h = 0u, levels = 0u;
    pal2D.GetDimensions(0u, w, h, levels);
    if (w == 0u || h == 0u || row0 >= h)
        return false;
    float invH = 1.0f / (float)h;
    float u = saturate(diffRgb.g);
    float3 col = pal2D.SampleLevel(s_LinearClampSampler, float2(u, ((float)row0 + 0.5f) * invH), 0.0f).rgb;
    if (row1 != 0xFFu && row1 != row0 && row1 < h)
    {
        float3 c1 = pal2D.SampleLevel(s_LinearClampSampler, float2(u, ((float)row1 + 0.5f) * invH), 0.0f).rgb;
        col = lerp(col, c1, saturate(diffRgb.r));
    }
    if (row2 != 0xFFu && row2 < h)
    {
        float3 c2 = pal2D.SampleLevel(s_LinearClampSampler, float2(u, ((float)row2 + 0.5f) * invH), 0.0f).rgb;
        col = lerp(col, c2, saturate(diffRgb.b));
    }
    if (!all(isfinite(col)))
        return false;
    outRgb = saturate(col);
    return true;
}

inline float3 RageEvalStudioPedGrad3(uint off, float t, out float alphaOut)
{
    uint3 c = t_StudioPedMat.Load3(off);
    float3 c0 = float3((float)(c.x & 0xFFu), (float)((c.x >> 8u) & 0xFFu), (float)((c.x >> 16u) & 0xFFu)) * (1.0f / 255.0f);
    float3 c1 = float3((float)(c.y & 0xFFu), (float)((c.y >> 8u) & 0xFFu), (float)((c.y >> 16u) & 0xFFu)) * (1.0f / 255.0f);
    float3 c2 = float3((float)(c.z & 0xFFu), (float)((c.z >> 8u) & 0xFFu), (float)((c.z >> 16u) & 0xFFu)) * (1.0f / 255.0f);
    alphaOut = (float)((c.y >> 24u) & 0xFFu) * (1.0f / 255.0f);
    float ct = saturate(t);
    return (ct < 0.5f) ? lerp(c0, c1, ct * 2.0f) : lerp(c1, c2, (ct - 0.5f) * 2.0f);
}

// Exact GTA VI `PS_StudioPedTextured_Eight` (`1144bd85b1f78e34.pixel.asm`) 8-layer clothing/skin decoder.
// `attr0.xy` (`uv0`): layer mask (`studioOff + 0`) & wear base mask (`studioOff + 8`).
// `attr0.zw` (`uv1`): layer texture (`L + 1936`), `rowU/rowV` (`L + 528/656`), `dRowU/dRowV` (`L + 784/912`).
inline bool RageEvaluateStudioPedMaterial(
    uint studioOff,
    float2 uv0,
    float2 uv1,
    float mipLevel,
    uint heapLim,
    bool wantDetail,
    out float3 outAlb,
    out float outRough,
    out float outMetal)
{
    outAlb = float3(0.5f, 0.5f, 0.5f);
    outRough = 0.65f;
    outMetal = 0.0f;
    uint studioBytes = 0u;
    t_StudioPedMat.GetDimensions(studioBytes);
    if (studioBytes < 3840u || studioOff + 3840u > studioBytes || heapLim <= 1024u)
        return false;

    uint layerMaskSrv = t_StudioPedMat.Load(studioOff + 0u) & 0x07FFFFFFu;
    uint layerIdx = 0u;
    if (layerMaskSrv >= 36u && layerMaskSrv < heapLim)
    {
        Texture2D<float4> maskTex = ResourceDescriptorHeap[NonUniformResourceIndex(layerMaskSrv)];
        float maskR = saturate(maskTex.SampleLevel(s_MaterialSampler, uv0, mipLevel).r);
        layerIdx = min(7u, (uint)(maskR * 63.0f));
    }
    uint L = studioOff + (layerIdx << 4u);

    float3 rowU = asfloat(t_StudioPedMat.Load3(L + 528u));
    float3 rowV = asfloat(t_StudioPedMat.Load3(L + 656u));
    float2 uvLayer = (all(isfinite(rowU)) && all(isfinite(rowV)) && (dot(rowU.xy, rowU.xy) > 1e-6f || dot(rowV.xy, rowV.xy) > 1e-6f))
        ? float2(dot(rowU.xy, uv1) + rowU.z, dot(rowV.xy, uv1) + rowV.z)
        : uv1;

    uint layerTexSrv = t_StudioPedMat.Load(L + 1936u) & 0x07FFFFFFu;
    float4 layerTex = float4(0.65f, 0.5f, 1.0f, 1.0f);
    if (layerTexSrv >= 36u && layerTexSrv < heapLim)
    {
        Texture2D<float4> lTex = ResourceDescriptorHeap[NonUniformResourceIndex(layerTexSrv)];
        float4 s = lTex.SampleLevel(s_MaterialSampler, uv1, mipLevel);
        if (all(isfinite(s)))
            layerTex = s;
    }
    float t = saturate(layerTex.g);

    float gradA = 0.0f;
    float3 gradRGB = RageEvalStudioPedGrad3(L + 2320u, t, gradA);
    float albedoScale = asfloat(t_StudioPedMat.Load(L + 152u));
    if (!isfinite(albedoScale) || albedoScale <= 0.0f || albedoScale > 8.0f)
        albedoScale = 1.0f;
    float3 albedo = albedoScale * lerp(t.xxx, gradRGB, gradA);

    // BUG-69 (exact retail `1144bd85b1f78e34` `PS_StudioPedTextured_Eight` @ `0x1360..0x2bb4`):
    // `t_StudioPedMat[studioOff + 0xE10] & 1` is NOT `detailDisable`!
    //   - bit 0 == 0: 4-detail-mask mode (4 separate textures at `L + 2064 + k*4` with per-detail 2x3 affine UVs on `uv1`!)
    //   - bit 0 == 1: Graphic Print / Overlay Pattern Mode (e.g. Lucia's yellow Hawaiian palm-leaf shirt!).
    bool isPrintOverlay = (t_StudioPedMat.Load(studioOff + 0xE10u) & 1u) != 0u;
    float detailMasks[4] = { 0.0f, 0.0f, 0.0f, 0.0f };
    float4 printTex = float4(0.0f, 0.0f, 0.0f, 0.0f);
    float printMask = 0.0f;
    bool printUseGrads = false;
    if (wantDetail && !isPrintOverlay)
    {
        [unroll]
        for (uint k = 0u; k < 4u; ++k)
        {
            uint dSrv = t_StudioPedMat.Load(L + 2064u + k * 4u) & 0x07FFFFFFu;
            float strength = asfloat(t_StudioPedMat.Load(L + 924u + k * 256u));
            if (dSrv >= 36u && dSrv < heapLim && isfinite(strength) && strength > 1e-4f)
            {
                float3 dRowU = asfloat(t_StudioPedMat.Load3(L + 784u + k * 256u));
                float3 dRowV = asfloat(t_StudioPedMat.Load3(L + 912u + k * 256u));
                float2 uvDetK = (all(isfinite(dRowU)) && all(isfinite(dRowV))
                    && (dot(dRowU.xy, dRowU.xy) > 1e-6f || dot(dRowV.xy, dRowV.xy) > 1e-6f))
                    ? float2(dot(dRowU.xy, uv1) + dRowU.z, dot(dRowV.xy, uv1) + dRowV.z)
                    : uv1;
                Texture2D<float4> dTex = ResourceDescriptorHeap[NonUniformResourceIndex(dSrv)];
                float m = saturate(dTex.SampleLevel(s_MaterialSampler, uvDetK, mipLevel).r);
                uint invBit = (t_StudioPedMat.Load(L + 796u + k * 256u) >> 2u) & 1u;
                m = (invBit != 0u) ? (1.0f - m) : m;
                float wm = saturate(m * strength);
                detailMasks[k] = wm;
                float dGradA = 0.0f;
                float3 dGradRGB = RageEvalStudioPedGrad3(L + 2576u + k * 128u, t, dGradA);
                float multK = asfloat(t_StudioPedMat.Load(L + 1808u + k * 4u));
                if (!isfinite(multK) || multK <= 0.0f || multK > 8.0f)
                    multK = 1.0f;
                albedo = lerp(albedo, multK * dGradRGB, wm * dGradA);
            }
        }
    }
    else if (wantDetail && isPrintOverlay)
    {
        uint pSrv = t_StudioPedMat.Load(L + 2064u) & 0x07FFFFFFu;
        float strength0 = asfloat(t_StudioPedMat.Load(L + 924u));
        if (pSrv >= 36u && pSrv < heapLim && isfinite(strength0) && strength0 > 1e-4f)
        {
            float3 dRowU = asfloat(t_StudioPedMat.Load3(L + 784u));
            float3 dRowV = asfloat(t_StudioPedMat.Load3(L + 912u));
            float2 uvDet0 = (all(isfinite(dRowU)) && all(isfinite(dRowV))
                && (dot(dRowU.xy, dRowU.xy) > 1e-6f || dot(dRowV.xy, dRowV.xy) > 1e-6f))
                ? float2(dot(dRowU.xy, uv1) + dRowU.z, dot(dRowV.xy, uv1) + dRowV.z)
                : uv1;
            Texture2D<float4> pTexObj = ResourceDescriptorHeap[NonUniformResourceIndex(pSrv)];
            float4 ps = pTexObj.SampleLevel(s_MaterialSampler, uvDet0, mipLevel);
            if (all(isfinite(ps)))
            {
                printTex = saturate(ps);
                printMask = saturate(strength0 * printTex.a);
                uint3 g0 = t_StudioPedMat.Load3(L + 2576u);
                printUseGrads = ((g0.y >> 24u) != 0u);
                float3 printCol;
                if (printUseGrads)
                {
                    float ov = (t < 0.5f)
                        ? (2.0f * t * printTex.g)
                        : (1.0f - 2.0f * (1.0f - t) * (1.0f - printTex.g));
                    float a0 = 0.0f, a1 = 0.0f, a2 = 0.0f;
                    float3 c0 = RageEvalStudioPedGrad3(L + 2576u, ov, a0);
                    float3 c1 = RageEvalStudioPedGrad3(L + 2704u, ov, a1);
                    float3 c2 = RageEvalStudioPedGrad3(L + 2832u, ov, a2);
                    printCol = lerp(printTex.rgb, c0, a0);
                    printCol = lerp(printCol, c1, saturate(a1 * printTex.r));
                    printCol = lerp(printCol, c2, saturate(a2 * printTex.b));
                }
                else
                {
                    printCol = (t < 0.5f)
                        ? (2.0f * t * printTex.rgb)
                        : (1.0f - 2.0f * (1.0f - t) * (1.0f - printTex.rgb));
                }
                albedo = lerp(albedo, printCol, printMask);
            }
        }
    }

    float wearStrength = wantDetail ? asfloat(t_StudioPedMat.Load(studioOff + 0xE20u)) : 0.0f;
    uint wearGradMid = t_StudioPedMat.Load(L + 2452u);
    if (isfinite(wearStrength) && wearStrength > 1e-4f && wearGradMid != 0u)
    {
        uint baseTexSrv = t_StudioPedMat.Load(studioOff + 8u) & 0x07FFFFFFu;
        float wearMask = 1.0f;
        if (baseTexSrv >= 36u && baseTexSrv < heapLim)
        {
            Texture2D<float4> bTex = ResourceDescriptorHeap[NonUniformResourceIndex(baseTexSrv)];
            wearMask = saturate(bTex.SampleLevel(s_MaterialSampler, uv0, mipLevel).r);
        }
        float wGradA = 0.0f;
        float3 wGradRGB = RageEvalStudioPedGrad3(L + 2448u, t, wGradA);
        float3 wearAlb = albedoScale * lerp(t.xxx, wGradRGB, wGradA);
        if (wantDetail && !isPrintOverlay)
        {
            [unroll]
            for (uint k = 0u; k < 4u; ++k)
            {
                if (detailMasks[k] > 1e-4f)
                {
                    float wdA = 0.0f;
                    float3 wdRGB = RageEvalStudioPedGrad3(L + 3088u + k * 128u, t, wdA);
                    float multK = asfloat(t_StudioPedMat.Load(L + 1808u + k * 4u));
                    if (!isfinite(multK) || multK <= 0.0f || multK > 8.0f)
                        multK = 1.0f;
                    wearAlb = lerp(wearAlb, multK * wdRGB, detailMasks[k] * wdA);
                }
            }
        }
        else if (wantDetail && isPrintOverlay && printMask > 1e-4f)
        {
            float3 wPrintCol;
            if (printUseGrads)
            {
                float ov = (t < 0.5f)
                    ? (2.0f * t * printTex.g)
                    : (1.0f - 2.0f * (1.0f - t) * (1.0f - printTex.g));
                float wa0 = 0.0f, wa1 = 0.0f, wa2 = 0.0f;
                float3 wc0 = RageEvalStudioPedGrad3(L + 3088u, ov, wa0);
                float3 wc1 = RageEvalStudioPedGrad3(L + 3216u, ov, wa1);
                float3 wc2 = RageEvalStudioPedGrad3(L + 3344u, ov, wa2);
                wPrintCol = lerp(printTex.rgb, wc0, wa0);
                wPrintCol = lerp(wPrintCol, wc1, saturate(wa1 * printTex.r));
                wPrintCol = lerp(wPrintCol, wc2, saturate(wa2 * printTex.b));
            }
            else
            {
                wPrintCol = (t < 0.5f)
                    ? (2.0f * t * printTex.rgb)
                    : (1.0f - 2.0f * (1.0f - t) * (1.0f - printTex.rgb));
            }
            wearAlb = lerp(wearAlb, wPrintCol, printMask);
        }
        albedo = lerp(albedo, wearAlb, saturate(wearStrength * wearMask));
    }

    float rScale = asfloat(t_StudioPedMat.Load(L + 144u));
    outRough = (isfinite(rScale) && rScale > 0.0f && rScale <= 4.0f) ? clamp(rScale * layerTex.r, 0.06f, 0.96f) : 0.65f;
    uint layerFlags = t_StudioPedMat.Load(L + 16u);
    if ((layerFlags & 2u) != 0u)
    {
        float mScale = asfloat(t_StudioPedMat.Load(L + 404u));
        float mTex = 1.0f;
        if ((layerFlags & (1u << 19u)) != 0u)
        {
            uint mSrv = t_StudioPedMat.Load(L + 1944u) & 0x07FFFFFFu;
            if (mSrv >= 36u && mSrv < heapLim)
            {
                Texture2D<float4> mt = ResourceDescriptorHeap[NonUniformResourceIndex(mSrv)];
                mTex = saturate(mt.SampleLevel(s_MaterialSampler, uvLayer, mipLevel).r);
            }
        }
        outMetal = isfinite(mScale) ? saturate(mScale * mTex) : 0.0f;
    }

    if (!all(isfinite(albedo)))
        return false;
    outAlb = saturate(albedo);
    return true;
}

inline float3 RageSrgbToLinearExact(float3 c)
{
    c = saturate(c);
    float3 lo = c * (1.0f / 12.92f);
    float3 hi = pow(max((c + 0.055f) * (1.0f / 1.055f), 0.0f.xxx), 2.4f.xxx);
    return float3(
        (c.r > 0.04045f) ? hi.r : lo.r,
        (c.g > 0.04045f) ? hi.g : lo.g,
        (c.b > 0.04045f) ? hi.b : lo.b);
}

inline float4 RageUnpackUnorm8x4(uint p)
{
    return float4(
        (float)(p & 0xFFu),
        (float)((p >> 8u) & 0xFFu),
        (float)((p >> 16u) & 0xFFu),
        (float)((p >> 24u) & 0xFFu)) * (1.0f / 255.0f);
}

// Retail GTA VI `standard_vehicle_2lyr*` live GPU procedural vehicle/boat paint decoder:
// Reads `vcol0.a` (`paintId`) -> `t_RageAttributes[instIdx][+48]` (`paintLutSrv` bindless ByteAddressBuffer) ->
// `paintSlot = baseIdx + localIdx` -> `t_VehPaintFlags[paintSlot]` (`t51`) & `t_VehPaintMat[paintSlot*3 + 0..2]` (`t50`),
// with 2D_ARRAY finish LUT fallback via `t_RageMatHeap[R[+0x40] + 0x20]` (`t49`) and live metallic/roughness/clearcoat!
inline bool RageEvaluateVehiclePaintGpu(
    uint instanceIndex,
    uint routeBase,
    uint vcol0Word,
    float3 N,
    float3 V,
    float2 uv,
    float mipLevel,
    uint heapLim,
    uint fallbackSpecSrv,
    bool wantDetail,
    out float3 outAlb,
    out float outMetal,
    out float outRough)
{
    outAlb = float3(0.5f, 0.5f, 0.5f);
    outMetal = 0.0f;
    outRough = 0.25f;

    uint vpmWord = g_MiniConst.params.y & 0xFFFFu;
    uint vpfWord = (g_MiniConst.params.y >> 16u) & 0xFFFFu;
    uint vpmStride = vpmWord & 0x3FFFu;
    uint vpfStride = vpfWord & 0x3FFFu;
    uint vpmShift = ((vpmWord >> 14u) & 3u) * 4u;
    uint vpfShift = ((vpfWord >> 14u) & 3u) * 4u;
    if (vpmStride < 76u || vpfStride < 92u || heapLim <= 1024u)
        return false;

    uint attrBytes = 0u, vpmBytes = 0u, vpfBytes = 0u;
    t_RageAttributes.GetDimensions(attrBytes);
    t_VehPaintMat.GetDimensions(vpmBytes);
    t_VehPaintFlags.GetDimensions(vpfBytes);
    uint instID = t_RageInstances.Load(instanceIndex * 64u + 48u) & 0x00FFFFFFu;
    uint entitySlot = (instID >> 10u) & 0x1FFFu;
    uint attrBase = entitySlot * 68u;
    if (attrBase + 52u > attrBytes)
        return false;

    uint paintLutSrv = t_RageAttributes.Load(attrBase + 48u) & 0x07FFFFFFu;
    if (paintLutSrv < 16u || paintLutSrv >= heapLim)
        return false;
    uint pShift = t_ViewShifts.Load(paintLutSrv * 4u);
    if ((pShift & 0x80u) != 0u)
        return false;

    uint paintId = (vcol0Word >> 24u) & 0xFFu;
    ByteAddressBuffer paintLut = ResourceDescriptorHeap[NonUniformResourceIndex(paintLutSrv)];
    uint localIdx = paintLut.Load(paintId * 4u + pShift);
    localIdx = (localIdx < 256u) ? localIdx : 0u;
    uint baseIdx = paintLut.Load(256u * 4u + pShift);
    uint paintSlot = baseIdx + (localIdx & 0xFFu);

    uint vpfOff = vpfShift + paintSlot * vpfStride;
    uint pBase = paintSlot * 3u;
    uint pOff0 = vpmShift + pBase * vpmStride;
    uint pOff1 = vpmShift + (pBase + 1u) * vpmStride;
    uint pOff2 = vpmShift + (pBase + 2u) * vpmStride;
    if (vpfOff + 52u > vpfBytes || pOff2 + 64u > vpmBytes)
        return false;

    uint paintFlags = t_VehPaintFlags.Load(vpfOff + 48u);
    float gradT = ((paintFlags & (1u << 6u)) != 0u) ? saturate(dot(N, V)) : 0.5f;

    float3 paintRgbSrgb = RageUnpackUnorm8x4(t_VehPaintMat.Load(pOff0 + 16u)).rgb;
    float3 baseColor = float3(0.0f, 0.0f, 0.0f);
    bool haveColor = false;
    if (any(paintRgbSrgb > 1e-4f))
    {
        baseColor = RageSrgbToLinearExact(paintRgbSrgb);
        haveColor = true;
    }
    else
    {
        uint matHeapBytes = 0u;
        t_RageMatHeap.GetDimensions(matHeapBytes);
        uint matTexOff = t_RageRouting.Load(routeBase + 64u);
        if (matTexOff + 0x24u <= matHeapBytes)
        {
            uint lut2dArrSrv = t_RageMatHeap.Load(matTexOff + 0x20u) & 0x07FFFFFFu;
            if (lut2dArrSrv >= 16u && lut2dArrSrv < heapLim)
            {
                uint lutPacked = t_VehPaintMat.Load(pOff0 + 20u);
                float lutRow = ((float)(lutPacked & 0xFFu) + 0.5f) * (1.0f / 256.0f);
                float lutSlice = (float)((lutPacked >> 8u) & 0xFFu);
                Texture2DArray<float4> lutTex = ResourceDescriptorHeap[NonUniformResourceIndex(lut2dArrSrv)];
                float3 lutRgb = lutTex.SampleLevel(s_LinearClampSampler, float3(gradT, lutRow, lutSlice), 0.0f).rgb;
                if (all(isfinite(lutRgb)))
                {
                    baseColor = saturate(lutRgb);
                    haveColor = true;
                }
            }
        }
    }

    if ((paintFlags & (1u << 28u)) != 0u)
    {
        float w0 = saturate(1.0f - 2.0f * gradT);
        float w1 = saturate(1.0f - abs(gradT - 0.5f) * 2.0f);
        float w2 = saturate((gradT - 0.5f) * 2.0f);
        float3 g0 = RageSrgbToLinearExact(RageUnpackUnorm8x4(t_VehPaintMat.Load(pOff0 + 4u)).rgb);
        float3 g1 = RageSrgbToLinearExact(RageUnpackUnorm8x4(t_VehPaintMat.Load(pOff1 + 4u)).rgb);
        float3 g2 = RageSrgbToLinearExact(RageUnpackUnorm8x4(t_VehPaintMat.Load(pOff2 + 4u)).rgb);
        baseColor = saturate(g0 * w0 + g1 * w1 + g2 * w2);
        haveColor = true;
    }

    if (!haveColor)
        return false;

    // Sample vehicle PRM texture (`R[+0x40] + 0x44` in `t_RageMatHeap`, or fallback `sidecar.specSrv`)
    // on sharp/specular hits only (on diffuse GI bounces, average metallic/roughness is exact).
    float2 specRg = float2(0.5f, 0.5f);
    if (wantDetail)
    {
        uint specSrv = fallbackSpecSrv;
        uint matHeapBytes = 0u;
        t_RageMatHeap.GetDimensions(matHeapBytes);
        uint matTexOff = t_RageRouting.Load(routeBase + 64u);
        if (matTexOff + 0x48u <= matHeapBytes)
        {
            uint heapSpecSrv = t_RageMatHeap.Load(matTexOff + 0x44u) & 0x07FFFFFFu;
            if (heapSpecSrv >= 16u && heapSpecSrv < heapLim)
                specSrv = heapSpecSrv;
        }
        if (specSrv >= 16u && specSrv < heapLim)
        {
            Texture2D<float4> specTex = ResourceDescriptorHeap[NonUniformResourceIndex(specSrv)];
            float2 sr = specTex.SampleLevel(s_MaterialSampler, uv, mipLevel).rg;
            if (all(isfinite(sr)))
                specRg = saturate(sr);
        }
    }

    float4 mr = RageUnpackUnorm8x4(t_VehPaintMat.Load(pOff0 + 24u));
    uint ccPacked = t_VehPaintMat.Load(pOff0 + 60u);
    float rMin = mr.z;
    float rMax = mr.w;
    if (((ccPacked >> 24u) & 1u) != 0u)
    {
        float rOv = (float)((ccPacked >> 16u) & 0xFFu) * (1.0f / 255.0f);
        rMin = rOv;
        rMax = rOv;
    }
    float metallic = lerp(mr.x, mr.y, specRg.x);
    float roughness = lerp(rMin, rMax, specRg.y);
    float ccWeight = (float)(ccPacked & 0xFFu) * (1.0f / 255.0f);
    float ccRough = (float)((ccPacked >> 8u) & 0xFFu) * (1.0f / 255.0f);
    if (ccWeight > 0.0f)
        roughness = lerp(roughness, max(0.015f, ccRough * ccRough), ccWeight);

    outAlb = saturate(baseColor);
    outMetal = saturate(metallic);
    outRough = clamp(roughness, 0.045f, 0.96f);
    return true;
}

// Unified pure-physical secondary BVH surface decoder (`t_RageRouting` 116B + `t_RageMaterialSidecar` +
// `t_StudioPedMat` + `t_RageAttributes[+16]` tree impostors + smooth vertex normals + live Stage-2 GPU tables).
// Shared 1:1 by `PathTracerSurfaceBridgeDonut.hlsli`, `V2RestirPtBridge.hlsli`, and `V2WaterRefl.hlsl`.
inline void RageDecodeSecondarySurface(
    uint instanceIndex,
    uint geometryIndex,
    uint triangleIndex,
    float2 bary,
    float3x4 objToWorld,
    float3 rayDir,
    bool hasTriVerts,
    float3 w0,
    float3 w1,
    float3 w2,
    float3 faceN,
    uint routeIdx,
    float mipLevel,
    bool wantDetail,
    out RageDecodedMaterial mat,
    out bool outSampledTex,
    out uint outRejectMask,
    bool isBackFace = false,
    uint instanceID = 0u)
{
    const float3 V = -rayDir;
    const uint routeBase = routeIdx * 116u;
    const uint heapLim = RageViewHeapLimit();

    mat.matId = 0u;
    mat.matFlags = 0u;
    // BUG-18: Realistic mid-grey linear fallback (~0.14 = sRGB 0.41) instead of 0.31 (sRGB 0.60)
    // so untextured secondary surfaces never bounce 3x-6x excess energy onto shaded overhangs/roads.
    mat.diffuse = float3(0.14f, 0.14f, 0.13f);
    mat.specularF0 = float3(0.04f, 0.04f, 0.04f);
    mat.roughness = 0.55f;
    mat.metallic = 0.0f;
    mat.normalW = faceN;
    mat.translucency = 0.0f;
    mat.transmissionColor = mat.diffuse;
    mat.emissive = float3(0.0f, 0.0f, 0.0f);
    mat.darnerAux = 1.0f;
    outSampledTex = false;
    outRejectMask = 0u;

    uint word0 = t_RageRouting.Load(routeBase + 0u);
    uint routeFlags = t_RageRouting.Load(routeBase + 4u);
    uint diffSlot = t_RageRouting.Load(routeBase + 52u) & 0x07FFFFFFu;
    float rawCutoff = asfloat(t_RageRouting.Load(routeBase + 84u));
    bool hasCutoff = (rawCutoff > 0.0f && isfinite(rawCutoff));
    if (hasCutoff)
        outRejectMask |= 1u << 5u;

    RageMaterialSidecar sidecar;
    bool isStrandHair = (diffSlot == 0u) && ((routeFlags & 0x08u) != 0u);
    // BUG-35: Multi-layer `standard_uber_{2,4,8}lyr*` parking-lot asphalt & roads (`schema_kind == 2`)
    // bind `diffSlot == 0` in `R[+0x34]` and store all layer textures in `t_RageMatHeap[R[+0x40]]`!
    // Allow direct `routeIdx` sidecar lookup for `diffSlot == 0` too (`RageLookupMaterialSidecar`
    // already gates the shared hash-table probe on `diffuseSrv >= 16u`!).
    bool hasSidecar = (diffSlot < heapLim)
        && RageLookupMaterialSidecar(routeIdx, diffSlot, sidecar);
    bool isPedEntity = hasSidecar && ((sidecar.pbrPacked0 & 64u) != 0u);
    uint schemaKind = hasSidecar ? ((sidecar.shaderTypeFlags >> 16u) & 3u) : 0u;
    uint typeId = hasSidecar ? (sidecar.shaderTypeFlags & 0xFFFFu) : 0u;
    bool hasStudioPed = hasSidecar && ((sidecar.pbrPacked0 & 32u) != 0u);
    bool hasPedTint = hasSidecar && !hasStudioPed && ((sidecar.pbrPacked0 & 16u) != 0u) && (sidecar.tintSrv >= 36u && sidecar.tintSrv < heapLim);
    bool hasCbvTint = hasSidecar && ((sidecar.pbrPacked0 & 128u) != 0u);
    bool isPedHair = isStrandHair || (isPedEntity && !hasStudioPed && !hasPedTint && (hasCbvTint || hasCutoff));
    // BUG-32: Never misclassify non-vehicle bushes/shrubs/props binding default white `diffSlot == 31`
    // as metallic chrome vehicles — gate strictly on `schemaKind == 1` or vehicle `typeId == 478`!
    bool isVehShader = (schemaKind == 1u) || (typeId == 478u);
    bool isVehDummyWhite = (typeId == 478u);
    bool diffIsNonAlbedo = hasSidecar && ((sidecar.shaderTypeFlags & (1u << 19u)) != 0u);

    float3 cbvTint = float3(1.0f, 1.0f, 1.0f);
    if (hasCbvTint)
    {
        cbvTint = float3(
            (float)(sidecar.spec2Srv & 1023u),
            (float)((sidecar.spec2Srv >> 10u) & 1023u),
            (float)((sidecar.spec2Srv >> 20u) & 1023u)) * (1.0f / 1023.0f);
    }

    float2 uv = float2(0.0f, 0.0f), uv0 = float2(0.0f, 0.0f), uv1 = float2(0.0f, 0.0f), uv2 = float2(0.0f, 0.0f);
    bool hasUv = false;
    bool hasVtxTint = false;
    float3 vtxTint = float3(1.0f, 1.0f, 1.0f);
    uint vcol0Word = 0u;
    bool hasVcol0 = false;
    float2 uvLayer1 = float2(0.0f, 0.0f);
    bool hasUvLayer1 = false;
    float4 layerBlendRGBA = float4(0.0f, 0.0f, 0.0f, 0.0f);
    float2 layerBlendRG = float2(0.0f, 0.0f);
    uint layeredKind = hasSidecar ? ((sidecar.shaderTypeFlags >> 21u) & 7u) : 0u;

    bool wantSmoothN = wantDetail && hasTriVerts;
    bool wantTex = (heapLim > 1024u && ((diffSlot >= 16u && diffSlot < heapLim) || schemaKind == 2u || layeredKind != 0u)) || hasStudioPed || isVehShader;

    if (wantSmoothN || wantTex)
    {
        uint vbSlot, vbShift, v0, v1, v2;
        if (RageDecodeTriIndices(routeBase, triangleIndex, vbSlot, vbShift, v0, v1, v2))
        {
            if (wantSmoothN)
            {
                float3 smoothN;
                if (RageComputeSmoothNormalFromIndices(vbSlot, vbShift, v0, v1, v2, bary, objToWorld, smoothN))
                {
                    if (dot(smoothN, faceN) < 0.0f)
                        smoothN = -smoothN;
                    if (dot(smoothN, faceN) > 0.20f && dot(smoothN, V) > 0.02f)
                        mat.normalW = smoothN;
                }
            }
            if (isVehShader)
                hasVcol0 = RageLoadVtxColor0Word(vbSlot, vbShift, v0, vcol0Word);
            if (schemaKind == 2u || (layeredKind >= 1u && layeredKind <= 6u) || hasStudioPed)
            {
                hasUvLayer1 = RageComputeUV1(vbSlot, vbShift, v0, v1, v2, bary, uvLayer1);
                if (!hasStudioPed)
                {
                    RageLoadLayerBlendRGBA(vbSlot, vbShift, v0, v1, v2, bary, layerBlendRGBA);
                    layerBlendRG = layerBlendRGBA.rg;
                }
            }
            if (wantTex && RageComputeUVTri(routeBase, vbSlot, vbShift, v0, v1, v2, bary, uv, uv0, uv1, uv2))
            {
                hasUv = true;
                if (!hasStudioPed && !hasPedTint && !isPedHair)
                {
                    uint sidecarPal1DSrv = (hasSidecar && ((sidecar.shaderTypeFlags & (1u << 25u)) != 0u))
                        ? sidecar.tintSrv
                        : 0u;
                    hasVtxTint = RageEvaluate1DVertexPaletteTintFromIndices(
                        routeBase, vbSlot, vbShift, v0, v1, v2, bary, vtxTint, instanceID, sidecarPal1DSrv);
                }
            }
        }
        else if (wantTex)
        {
            outRejectMask |= 1u << 3u;
        }
    }
    else
    {
        outRejectMask |= 1u << 2u;
    }

    bool resolvedStudio = false;
    bool resolvedVehGpu = false;
    if (hasStudioPed && hasUv)
    {
        float3 stAlb;
        float stR, stM;
        float2 stUv1 = hasUvLayer1 ? uvLayer1 : uv;
        if (RageEvaluateStudioPedMaterial(sidecar.tintSrv, uv, stUv1, mipLevel, heapLim, wantDetail, stAlb, stR, stM))
        {
            mat.diffuse = stAlb;
            mat.roughness = stR;
            mat.metallic = stM;
            outSampledTex = true;
            resolvedStudio = true;
        }
    }

    // Retail GPU-driven vehicle/boat paint (`standard_vehicle_2lyr*` via `t_VehPaintMat`/`t_VehPaintFlags` +
    // `vcol0.a` paint channel ID -> `attr[+48]` `paintLutSrv`): handles primary, secondary, trim, matte,
    // metallic, pearlescent, and clearcoat directly from live GPU memory with zero CPU-sidecar misses!
    if (!resolvedStudio && isVehShader && hasVcol0)
    {
        float3 vehAlb;
        float vehM, vehR;
        if (RageEvaluateVehiclePaintGpu(
                instanceIndex,
                routeBase,
                vcol0Word,
                mat.normalW,
                V,
                uv,
                mipLevel,
                heapLim,
                hasSidecar ? sidecar.specSrv : 0u,
                wantDetail,
                vehAlb,
                vehM,
                vehR))
        {
            mat.diffuse = vehAlb;
            mat.metallic = vehM;
            mat.roughness = vehR;
            outSampledTex = true;
            resolvedVehGpu = true;
        }
    }

    if (!resolvedStudio && !resolvedVehGpu && hasUv && diffSlot >= 16u && diffSlot < heapLim && !isVehDummyWhite && !diffIsNonAlbedo)
    {
        Texture2D<float4> diffTex = ResourceDescriptorHeap[NonUniformResourceIndex(diffSlot)];
        float4 tc4 = diffTex.SampleLevel(s_MaterialSampler, uv, mipLevel);
        float3 tc = tc4.rgb;
        if (all(isfinite(tc)) && any(tc > 1e-4f))
        {
            if (hasPedTint)
            {
                float3 palRgb;
                if (RageEvaluatePed2DPaletteTint(saturate(tc), sidecar.tintSrv, sidecar.pbrPacked0 >> 8u, heapLim, palRgb))
                {
                    mat.diffuse = palRgb;
                    outSampledTex = true;
                }
            }
            else if (isPedEntity)
            {
                // Live GPU fallback for non-studio ped 2D palette tinting (`t_PedTint2D` `t55` + `R[+0x3C]` + `R[+0x5C]`).
                uint p2dWord = (g_MiniConst.params.w >> 16u) & 0xFFFFu;
                uint pedTintStride = p2dWord & 0x3FFFu;
                uint p2dShift = ((p2dWord >> 14u) & 3u) * 4u;
                uint palSrv = t_RageRouting.Load(routeBase + 60u) & 0x07FFFFFFu;
                if (pedTintStride >= 12u && palSrv >= 36u && palSrv < heapLim)
                {
                    uint attrBytes = 0u, p2dBytes = 0u;
                    t_RageAttributes.GetDimensions(attrBytes);
                    t_PedTint2D.GetDimensions(p2dBytes);
                    uint instID = t_RageInstances.Load(instanceIndex * 64u + 48u) & 0x00FFFFFFu;
                    uint attrBase = ((instID >> 10u) & 0x1FFFu) * 68u;
                    if (attrBase + 56u <= attrBytes)
                    {
                        uint compIdx = (t_RageRouting.Load(routeBase + 92u) >> 8u) & 0xFFu;
                        uint rowEntry = ((t_RageAttributes.Load(attrBase + 52u) >> 13u) & 0x1FFFu) + compIdx;
                        uint p2dOff = p2dShift + rowEntry * pedTintStride;
                        if (p2dOff + 8u <= p2dBytes)
                        {
                            uint rows = t_PedTint2D.Load(p2dOff + 4u);
                            float3 palRgb;
                            if ((rows & 0xFFu) != 0xFFu
                                && RageEvaluatePed2DPaletteTint(saturate(tc), palSrv, rows, heapLim, palRgb))
                            {
                                mat.diffuse = palRgb;
                                outSampledTex = true;
                            }
                        }
                    }
                }
            }
            if (!outSampledTex)
            {
                float maxRG = max(tc.r, tc.g);
                bool isBlueNormal = (tc.b > 0.80f && abs(tc.r - 0.5f) < 0.16f && abs(tc.g - 0.5f) < 0.16f);
                // NEVER reject verified sRGB `schema_kind == 0` diffuse textures via `tc.b == 0`!
                // Pure-red/crimson/orange/yellow/green fabric & prop diffuse textures (e.g. red duffel bag)
                // routinely quantize `B = 0/255`; `hooks.rs` already flags genuine BC5/R8G8 non-albedo maps
                // via exact DXGI format in `diffIsNonAlbedo`. Keep heuristic fallback only when `!hasSidecar || isVehShader`.
                bool isBc5RgMask  = (!hasSidecar || isVehShader) && (tc.b <= 1e-6f && tc4.a >= 0.999f && maxRG > 0.05f);
                if (isBlueNormal) outRejectMask |= 1u << 0u;
                if (isBc5RgMask)  outRejectMask |= 1u << 1u;

                if (isPedHair && hasCbvTint)
                {
                    float strandMod = clamp(dot(saturate(tc), float3(0.55f, 0.35f, 0.10f)), 0.35f, 1.05f);
                    mat.diffuse = saturate(cbvTint * strandMod * 0.70f);
                    outSampledTex = true;
                }
                else if (!isBlueNormal && !isBc5RgMask)
                {
                    mat.diffuse = saturate(tc);
                    if (hasCbvTint)
                    {
                        if (!isVehShader)
                        {
                            mat.diffuse = saturate(mat.diffuse * cbvTint);
                        }
                        else
                        {
                            // Painted vehicle body panels (`schema_kind == 1`, e.g. `type_id 402`) often bind a
                            // bright neutral grey/white paint grime/livery base texture that is multiplied by the
                            // vehicle's live primary paint RGB, whereas dark tires/interior seats/colored badges
                            // carry their own pigmented albedo.
                            float tcMin = min(tc.r, min(tc.g, tc.b));
                            float tcMax = max(tc.r, max(tc.g, tc.b));
                            if (tcMin > 0.55f && (tcMax - tcMin) < 0.08f)
                                mat.diffuse = saturate(mat.diffuse * cbvTint);
                        }
                    }
                    outSampledTex = true;
                }
            }
        }
        else
        {
            outRejectMask |= 1u << 4u;
        }
    }

    if (outSampledTex && hasVtxTint && !resolvedVehGpu)
        mat.diffuse = saturate(mat.diffuse * vtxTint);

    // BUG-17(a): Exact retail `b01e713adfd1b66a` (`terrain_lod_2lyr_*`, `schema_kind == 2`, `layeredKind == 0`)
    // 2-layer terrain decode via `t_RageMatHeap[R[+0x40] + 0..28]`:
    //   +0=L0 PRM (UV0), +4=L0 Diffuse (UV0), +20=L1 PRM (UV1), +28=L1 Diffuse (UV1)
    // blended by barycentric-interpolated `vb[+48]` (`+0x30`) `.g / 255.0`!
    // NOTE: Must gate on `layeredKind == 0u` AND non-cutout/non-foliage (`!hasCutoff && (word0 & 0x100) == 0
    // && (instanceID & 0x800000) == 0`) so `standard_uber_{2,4,8}lyr*` and `schema_kind == 2` bushes/shrubs
    // (BUG-32) do NOT collide with `terrain_lod_2lyr` hardcoded `+0/+4/+20/+28` offsets!
    if (schemaKind == 2u && layeredKind == 0u && !hasCutoff && (word0 & 0x100u) == 0u && (instanceID & 0x800000u) == 0u && hasUv && heapLim > 1024u)
    {
        uint matHeapBytes = 0u;
        t_RageMatHeap.GetDimensions(matHeapBytes);
        uint matTexOff = t_RageRouting.Load(routeBase + 64u);
        if (matTexOff + 0x20u <= matHeapBytes)
        {
            uint l0Prm  = t_RageMatHeap.Load(matTexOff + 0u)  & 0x07FFFFFFu;
            uint l0Diff = t_RageMatHeap.Load(matTexOff + 4u)  & 0x07FFFFFFu;
            uint l1Prm  = t_RageMatHeap.Load(matTexOff + 20u) & 0x07FFFFFFu;
            uint l1Diff = t_RageMatHeap.Load(matTexOff + 28u) & 0x07FFFFFFu;
            float2 uvL1 = hasUvLayer1 ? uvLayer1 : uv;
            float blendW = layerBlendRG.y;
            if (!outSampledTex && l0Diff >= 16u && l0Diff < heapLim)
            {
                Texture2D<float4> l0Tex = ResourceDescriptorHeap[NonUniformResourceIndex(l0Diff)];
                float3 l0Rgb = l0Tex.SampleLevel(s_MaterialSampler, uv, mipLevel).rgb;
                if (all(isfinite(l0Rgb)))
                {
                    mat.diffuse = saturate(l0Rgb);
                    outSampledTex = true;
                }
            }
            if (outSampledTex && blendW > 0.004f && l1Diff >= 16u && l1Diff < heapLim && l1Diff != l0Diff)
            {
                Texture2D<float4> l1Tex = ResourceDescriptorHeap[NonUniformResourceIndex(l1Diff)];
                float3 l1Rgb = l1Tex.SampleLevel(s_MaterialSampler, uvL1, mipLevel).rgb;
                if (all(isfinite(l1Rgb)))
                    mat.diffuse = lerp(mat.diffuse, saturate(l1Rgb), blendW);
            }
            if (l0Prm >= 16u && l0Prm < heapLim)
            {
                Texture2D<float4> p0Tex = ResourceDescriptorHeap[NonUniformResourceIndex(l0Prm)];
                float3 p0 = p0Tex.SampleLevel(s_MaterialSampler, uv, max(mipLevel, 1.0f)).rgb;
                if (all(isfinite(p0)))
                {
                    float3 prm = saturate(p0);
                    if (blendW > 0.004f && l1Prm >= 16u && l1Prm < heapLim && l1Prm != l0Prm)
                    {
                        Texture2D<float4> p1Tex = ResourceDescriptorHeap[NonUniformResourceIndex(l1Prm)];
                        float3 p1 = p1Tex.SampleLevel(s_MaterialSampler, uvL1, max(mipLevel, 1.0f)).rgb;
                        if (all(isfinite(p1)))
                            prm = lerp(prm, saturate(p1), blendW);
                    }
                    mat.roughness = clamp(prm.g, 0.10f, 0.98f);
                    mat.diffuse *= lerp(0.45f, 1.0f, prm.b);
                }
            }
        }
    }

    // BUG-17(a): Exact retail `standard_{2,3,4}lyr{_pxm,}_ground` (`be87288ad49b521b`, `74f02289c9df5432`,
    // `138715fe4ad3f11a`, `264c19e1f1c9ae60`) multi-layer road/asphalt/wall resolve from live GPU
    // `t_RageMatHeap[R[+0x40]]` (textures) & `t_RageMatHeap[R[+0x60]]` (`cbv0` UV tiling + blend mask)!
    bool resolvedLayeredGround = false;
    if (layeredKind >= 1u && layeredKind <= 4u && hasUv && heapLim > 1024u)
    {
        uint matHeapBytes = 0u;
        t_RageMatHeap.GetDimensions(matHeapBytes);
        uint matTexOff = t_RageRouting.Load(routeBase + 64u);
        uint matCbv0Off = t_RageRouting.Load(routeBase + 96u);
        uint reqTex = (layeredKind <= 2u) ? 0x30u : ((layeredKind == 3u) ? 0x44u : 0x58u);
        uint reqCbv = (layeredKind == 1u) ? 0x104u : ((layeredKind == 2u) ? 0x118u : ((layeredKind == 3u) ? 0x154u : 0x1A4u));
        if (matTexOff + reqTex <= matHeapBytes && matCbv0Off + reqCbv <= matHeapBytes)
        {
            uint loDiffOff = 0x00u, loPrmOff = 0x24u, loBumpOff = 0x18u;
            uint hiDiffOff = 0x10u, hiPrmOff = 0x08u, hiBumpOff = 0x28u;
            uint maskOff = 0x2Cu;
            uint loUvSelOff = 0x14u, hiUvSelOff = 0x48u, hiTileOff = 0x50u;
            uint maskUvSelOff = 0x74u, maskInvOff = 0x78u, maskWOff = 0x80u, sharpOff = 0x90u, biasOff = 0x9Cu;
            uint useAlphaOff = 0x100u;
            float loTileU = 1.0f, loTileV = 1.0f;
            float segW = layerBlendRG.x;

            if (layeredKind == 2u) // standard_2lyr_pxm*
            {
                hiUvSelOff = 0x50u; hiTileOff = 0x54u;
                maskUvSelOff = 0x80u; maskInvOff = 0x84u; maskWOff = 0x90u; sharpOff = 0xA0u; biasOff = 0xACu;
                useAlphaOff = 0x114u;
            }
            else if (layeredKind == 3u) // standard_3lyr*
            {
                useAlphaOff = 0x150u;
                float bias3 = asfloat(t_RageMatHeap.Load(matCbv0Off + 0xECu));
                float w3 = saturate(layerBlendRG.x + (isfinite(bias3) ? bias3 : 0.0f));
                if (w3 <= 0.5f)
                {
                    segW = saturate(w3 * 2.0f);
                    loDiffOff = 0x00u; loPrmOff = 0x34u; loBumpOff = 0x1Cu;
                    hiDiffOff = 0x10u; hiPrmOff = 0x08u; hiBumpOff = 0x38u;
                    maskOff = 0x3Cu;
                    loUvSelOff = 0x14u; hiUvSelOff = 0x48u; hiTileOff = 0x50u;
                    maskUvSelOff = 0x74u; maskInvOff = 0x78u; maskWOff = 0x80u; sharpOff = 0x90u; biasOff = 0x9Cu;
                }
                else
                {
                    segW = saturate((w3 - 0.51f) * 2.04f);
                    float2 t1 = asfloat(t_RageMatHeap.Load2(matCbv0Off + 0x50u));
                    if (all(isfinite(t1)) && abs(t1.x) > 1e-4f && abs(t1.y) > 1e-4f) { loTileU = t1.x; loTileV = t1.y; }
                    loDiffOff = 0x10u; loPrmOff = 0x08u; loBumpOff = 0x38u;
                    hiDiffOff = 0x40u; hiPrmOff = 0x30u; hiBumpOff = 0x20u;
                    maskOff = 0x2Cu;
                    loUvSelOff = 0x48u; hiUvSelOff = 0xA0u; hiTileOff = 0xA4u;
                    maskUvSelOff = 0xC8u; maskInvOff = 0xCCu; maskWOff = 0xD0u; sharpOff = 0xE0u; biasOff = 0xECu;
                }
            }
            else if (layeredKind == 4u) // standard_4lyr*
            {
                useAlphaOff = 0x1A0u;
                float w4 = saturate(layerBlendRG.x) * 3.0f;
                if (w4 <= 1.0f)
                {
                    segW = saturate(w4);
                    loDiffOff = 0x00u; loPrmOff = 0x48u; loBumpOff = 0x2Cu;
                    hiDiffOff = 0x1Cu; hiPrmOff = 0x08u; hiBumpOff = 0x4Cu;
                    maskOff = 0x50u;
                    loUvSelOff = 0x14u; hiUvSelOff = 0x48u; hiTileOff = 0x50u;
                    maskUvSelOff = 0x74u; maskInvOff = 0x78u; maskWOff = 0x80u; sharpOff = 0x90u; biasOff = 0x9Cu;
                }
                else if (w4 <= 2.0f)
                {
                    segW = saturate(w4 - 1.0f);
                    float2 t1 = asfloat(t_RageMatHeap.Load2(matCbv0Off + 0x50u));
                    if (all(isfinite(t1)) && abs(t1.x) > 1e-4f && abs(t1.y) > 1e-4f) { loTileU = t1.x; loTileV = t1.y; }
                    loDiffOff = 0x1Cu; loPrmOff = 0x08u; loBumpOff = 0x4Cu;
                    hiDiffOff = 0x54u; hiPrmOff = 0x40u; hiBumpOff = 0x30u;
                    maskOff = 0x3Cu;
                    loUvSelOff = 0x48u; hiUvSelOff = 0xA0u; hiTileOff = 0xA4u;
                    maskUvSelOff = 0xC8u; maskInvOff = 0xCCu; maskWOff = 0xD0u; sharpOff = 0xE0u; biasOff = 0xECu;
                }
                else
                {
                    segW = saturate(w4 - 2.0f);
                    float2 t2 = asfloat(t_RageMatHeap.Load2(matCbv0Off + 0xA4u));
                    if (all(isfinite(t2)) && abs(t2.x) > 1e-4f && abs(t2.y) > 1e-4f) { loTileU = t2.x; loTileV = t2.y; }
                    loDiffOff = 0x54u; loPrmOff = 0x40u; loBumpOff = 0x30u;
                    hiDiffOff = 0x20u; hiPrmOff = 0x14u; hiBumpOff = 0x44u;
                    maskOff = 0x18u;
                    loUvSelOff = 0xA0u; hiUvSelOff = 0xF0u; hiTileOff = 0xF4u;
                    maskUvSelOff = 0x118u; maskInvOff = 0x11Cu; maskWOff = 0x120u; sharpOff = 0x130u; biasOff = 0x13Cu;
                }
            }

            float2 uv1Or0 = hasUvLayer1 ? uvLayer1 : uv;
            float loSel = asfloat(t_RageMatHeap.Load(matCbv0Off + loUvSelOff));
            float hiSel = asfloat(t_RageMatHeap.Load(matCbv0Off + hiUvSelOff));
            float mkSel = asfloat(t_RageMatHeap.Load(matCbv0Off + maskUvSelOff));
            float2 rawLoUv = (loSel == 1.0f || !hasUvLayer1) ? uv : uv1Or0;
            float2 rawHiUv = (hiSel == 1.0f || !hasUvLayer1) ? uv : uv1Or0;
            float2 uvMask  = (mkSel == 1.0f || !hasUvLayer1) ? uv : uv1Or0;

            float2 uvLo = float2(loTileU * rawLoUv.x, 1.0f - loTileV * (1.0f - rawLoUv.y));
            float2 hiTile = asfloat(t_RageMatHeap.Load2(matCbv0Off + hiTileOff));
            if (!all(isfinite(hiTile)) || abs(hiTile.x) < 1e-4f || abs(hiTile.y) < 1e-4f || abs(hiTile.x) > 256.0f || abs(hiTile.y) > 256.0f)
                hiTile = float2(1.0f, 1.0f);
            float2 uvHi = float2(hiTile.x * rawHiUv.x, 1.0f - hiTile.y * (1.0f - rawHiUv.y));
            float sharpMip = min(mipLevel, wantDetail ? 0.5f : 3.0f);

            uint maskSrv = t_RageMatHeap.Load(matTexOff + maskOff) & 0x07FFFFFFu;
            float maskDot = 0.0f;
            if (maskSrv >= 16u && maskSrv < heapLim)
            {
                Texture2D<float4> mTex = ResourceDescriptorHeap[NonUniformResourceIndex(maskSrv)];
                float4 mS = mTex.SampleLevel(s_MaterialSampler, uvMask, sharpMip);
                float4 mW = asfloat(t_RageMatHeap.Load4(matCbv0Off + maskWOff));
                if (all(isfinite(mS)) && all(isfinite(mW)))
                {
                    maskDot = saturate(dot(mS, mW));
                    float mInv = asfloat(t_RageMatHeap.Load(matCbv0Off + maskInvOff));
                    if (isfinite(mInv) && mInv != 0.0f)
                        maskDot = 1.0f - maskDot;
                }
            }
            float w = saturate(segW + maskDot * segW);
            float sh = asfloat(t_RageMatHeap.Load(matCbv0Off + sharpOff));
            if (isfinite(sh) && sh > 1e-3f && sh < 64.0f)
            {
                float invS = rcp(max(1e-3f, sh * sh));
                w = saturate(w / max(0.04f, lerp(invS, 1.0f, w)));
            }
            float bBias = asfloat(t_RageMatHeap.Load(matCbv0Off + biasOff));
            if (isfinite(bBias) && abs(bBias) <= 1.0f)
                w = saturate(w + bBias);

            uint loDiffSrv = t_RageMatHeap.Load(matTexOff + loDiffOff) & 0x07FFFFFFu;
            uint hiDiffSrv = t_RageMatHeap.Load(matTexOff + hiDiffOff) & 0x07FFFFFFu;
            float3 loRgb = mat.diffuse;
            bool hasLo = false;
            if (w < 0.996f && loDiffSrv >= 16u && loDiffSrv < heapLim)
            {
                Texture2D<float4> tLo = ResourceDescriptorHeap[NonUniformResourceIndex(loDiffSrv)];
                float4 sLo = tLo.SampleLevel(s_MaterialSampler, uvLo, sharpMip);
                if (all(isfinite(sLo.rgb))) { loRgb = saturate(sLo.rgb); hasLo = true; }
            }
            float3 hiRgb = loRgb;
            bool hasHi = false;
            if (w > 0.004f && hiDiffSrv >= 16u && hiDiffSrv < heapLim)
            {
                Texture2D<float4> tHi = ResourceDescriptorHeap[NonUniformResourceIndex(hiDiffSrv)];
                float4 sHi = tHi.SampleLevel(s_MaterialSampler, uvHi, sharpMip);
                if (all(isfinite(sHi)))
                {
                    hiRgb = saturate(sHi.rgb);
                    hasHi = true;
                    float useAFlag = asfloat(t_RageMatHeap.Load(matCbv0Off + useAlphaOff));
                    if (isfinite(useAFlag) && useAFlag == 0.0f)
                        w *= saturate(sHi.a);
                }
            }
            if (hasLo || hasHi)
            {
                mat.diffuse = hasLo ? (hasHi ? lerp(loRgb, hiRgb, w) : loRgb) : hiRgb;
                if (hasVtxTint)
                    mat.diffuse = saturate(mat.diffuse * vtxTint);
                outSampledTex = true;
                resolvedLayeredGround = true;

                // Blend Layer PRM (R=metallic, G=roughness, B=AO)
                uint loPrmSrv = t_RageMatHeap.Load(matTexOff + loPrmOff) & 0x07FFFFFFu;
                uint hiPrmSrv = t_RageMatHeap.Load(matTexOff + hiPrmOff) & 0x07FFFFFFu;
                float3 prmSum = float3(0.0f, 0.55f, 1.0f);
                bool hasPrm = false;
                if (w < 0.996f && loPrmSrv >= 16u && loPrmSrv < heapLim)
                {
                    Texture2D<float4> pLo = ResourceDescriptorHeap[NonUniformResourceIndex(loPrmSrv)];
                    float3 sp = pLo.SampleLevel(s_MaterialSampler, uvLo, max(sharpMip, 1.0f)).rgb;
                    if (all(isfinite(sp))) { prmSum = saturate(sp); hasPrm = true; }
                }
                if (w > 0.004f && hiPrmSrv >= 16u && hiPrmSrv < heapLim)
                {
                    Texture2D<float4> pHi = ResourceDescriptorHeap[NonUniformResourceIndex(hiPrmSrv)];
                    float3 sp = pHi.SampleLevel(s_MaterialSampler, uvHi, max(sharpMip, 1.0f)).rgb;
                    if (all(isfinite(sp))) { prmSum = hasPrm ? lerp(prmSum, saturate(sp), w) : saturate(sp); hasPrm = true; }
                }
                if (hasPrm)
                {
                    mat.metallic = (prmSum.r > 0.5f) ? prmSum.r : 0.0f;
                    mat.roughness = clamp(prmSum.g, 0.12f, 0.98f);
                    mat.diffuse *= lerp(0.45f, 1.0f, prmSum.b);
                }

                // Tiled micro-normal pebble bump on sharp reflection hits (`wantDetail`).
                if (wantDetail && hasTriVerts)
                {
                    uint loBumpSrv = t_RageMatHeap.Load(matTexOff + loBumpOff) & 0x07FFFFFFu;
                    uint hiBumpSrv = t_RageMatHeap.Load(matTexOff + hiBumpOff) & 0x07FFFFFFu;
                    float2 bxy = float2(0.0f, 0.0f);
                    bool hasB = false;
                    if (w < 0.996f && loBumpSrv >= 16u && loBumpSrv < heapLim)
                    {
                        Texture2D<float4> bLo = ResourceDescriptorHeap[NonUniformResourceIndex(loBumpSrv)];
                        float2 bs = bLo.SampleLevel(s_MaterialSampler, uvLo, sharpMip).rg;
                        if (all(isfinite(bs))) { bxy = bs * 2.0f - 1.0f; hasB = true; }
                    }
                    if (w > 0.004f && hiBumpSrv >= 16u && hiBumpSrv < heapLim)
                    {
                        Texture2D<float4> bHi = ResourceDescriptorHeap[NonUniformResourceIndex(hiBumpSrv)];
                        float2 bs = bHi.SampleLevel(s_MaterialSampler, uvHi, sharpMip).rg;
                        if (all(isfinite(bs))) { float2 hxy = bs * 2.0f - 1.0f; bxy = hasB ? lerp(bxy, hxy, w) : hxy; hasB = true; }
                    }
                    if (hasB)
                    {
                        float3 e1 = w1 - w0, e2 = w2 - w0;
                        float2 d1 = uv1 - uv0, d2 = uv2 - uv0;
                        float det = d1.x * d2.y - d1.y * d2.x;
                        if (abs(det) > 1e-8f)
                        {
                            float invDet = rcp(det);
                            float3 T = (e1 * d2.y - e2 * d1.y) * invDet;
                            float3 B = (e2 * d1.x - e1 * d2.x) * invDet;
                            float3 baseN = mat.normalW;
                            T -= baseN * dot(T, baseN);
                            B -= baseN * dot(B, baseN);
                            float tl2 = dot(T, T), bl2 = dot(B, B);
                            if (tl2 > 1e-10f && bl2 > 1e-10f)
                            {
                                T *= rsqrt(tl2); B *= rsqrt(bl2);
                                float bz = sqrt(max(1.0f - saturate(dot(bxy, bxy)), 0.05f));
                                float3 pN = normalize(T * bxy.x + B * bxy.y + baseN * bz);
                                if (all(isfinite(pN)) && dot(pN, faceN) > 0.15f && dot(pN, V) > 0.02f)
                                    mat.normalW = pN;
                            }
                        }
                    }
                }
            }
        }
    }

    // BUG-17(a): Exact retail `standard_uber_{2,4,8}lyr*` (`f140b29a240488c8`, `8b566eecfb71cacc`,
    // `1e05feba773151c1`, `f7a5d494c618be5d`, `1378934c8174f649`, `matId == 26` pebbled parking-lot
    // asphalt!) resolve from live GPU `t_RageMatHeap[R[+0x40]]` (`matTexOff`) & `t_RageMatHeap[R[+0x38]]`
    // (`matCbv1Off`: `uv0ScaleBias`, `uv1ScaleBias`, `layerUvSel`, `splatUvSel`) + Splat/`vc1` blend!
    if ((layeredKind == 5u || layeredKind == 6u) && hasUv && heapLim > 1024u)
    {
        uint matHeapBytes = 0u;
        t_RageMatHeap.GetDimensions(matHeapBytes);
        uint matTexOff = t_RageRouting.Load(routeBase + 64u);
        uint matCbv1Off = t_RageRouting.Load(routeBase + 56u);
        uint reqTex = (layeredKind == 5u) ? 0x2Cu : 0x44u;
        if (matTexOff > 0u && matTexOff + reqTex <= matHeapBytes)
        {
            float4 uv0SB = float4(1.0f, 1.0f, 0.0f, 0.0f);
            float4 uv1SB = float4(1.0f, 1.0f, 0.0f, 0.0f);
            float4 lyrSel = float4(1.0f, 1.0f, 1.0f, 1.0f);
            float splatSel = 1.0f;
            if (matCbv1Off > 0u && matCbv1Off + 0x80u <= matHeapBytes)
            {
                uv0SB = asfloat(t_RageMatHeap.Load4(matCbv1Off + 0x00u));
                uv1SB = asfloat(t_RageMatHeap.Load4(matCbv1Off + 0x10u));
                lyrSel = asfloat(t_RageMatHeap.Load4(matCbv1Off + 0x20u));
                splatSel = asfloat(t_RageMatHeap.Load(matCbv1Off + 0x70u));
            }
            if (!all(isfinite(uv0SB)) || (abs(uv0SB.x) < 1e-4f && abs(uv0SB.y) < 1e-4f) || abs(uv0SB.x) > 512.0f || abs(uv0SB.y) > 512.0f)
                uv0SB = float4(1.0f, 1.0f, 0.0f, 0.0f);
            if (!all(isfinite(uv1SB)) || (abs(uv1SB.x) < 1e-4f && abs(uv1SB.y) < 1e-4f) || abs(uv1SB.x) > 512.0f || abs(uv1SB.y) > 512.0f)
                uv1SB = uv0SB;
            float2 uv1Or0 = hasUvLayer1 ? uvLayer1 : uv;
            float2 uvSet0 = uv * uv0SB.xy + uv0SB.zw;
            float2 uvSet1 = uv1Or0 * uv1SB.xy + uv1SB.zw;
            float2 uvSplat = (splatSel == 1.0f || !hasUvLayer1) ? uv : uv1Or0;
            float sharpMip = min(mipLevel, wantDetail ? 0.0f : 2.5f);

            uint splatSrv = t_RageMatHeap.Load(matTexOff + ((layeredKind == 5u) ? 0x04u : 0x08u)) & 0x07FFFFFFu;
            float4 sMask = float4(1.0f, 0.0f, 0.0f, 0.0f);
            if (splatSrv >= 16u && splatSrv < heapLim)
            {
                Texture2D<float4> sTex = ResourceDescriptorHeap[NonUniformResourceIndex(splatSrv)];
                float3 sRgb = sTex.SampleLevel(s_MaterialSampler, uvSplat, max(sharpMip, 0.5f)).rgb;
                if (all(isfinite(sRgb)))
                {
                    sRgb = saturate(sRgb);
                    sMask = float4(sRgb, saturate(1.0f - sRgb.r - sRgb.g - sRgb.b));
                }
            }
            float vc3 = saturate(1.0f - layerBlendRGBA.r - layerBlendRGBA.g - layerBlendRGBA.b);
            float4 vcW = float4(layerBlendRGBA.rgb, vc3);
            float4 wL = (layeredKind == 5u)
                ? float4(lerp(sMask.r, layerBlendRGBA.r, layerBlendRGBA.a), 0.0f, 0.0f, 0.0f)
                : lerp(sMask, vcW, layerBlendRGBA.a);
            if (layeredKind == 5u)
                wL.y = saturate(1.0f - wL.x);

            uint dOffs[4] = {
                (layeredKind == 5u) ? 0x20u : 0x38u,
                (layeredKind == 5u) ? 0x1Cu : 0x30u,
                0x24u,
                0x34u
            };
            uint pOffs[4] = {
                (layeredKind == 5u) ? 0x0Cu : 0x10u,
                0x00u,
                0x14u,
                0x04u
            };
            float wArr[4] = { wL.x, wL.y, (layeredKind == 6u) ? wL.z : 0.0f, (layeredKind == 6u) ? wL.w : 0.0f };
            float selArr[4] = { lyrSel.x, lyrSel.y, lyrSel.z, lyrSel.w };

            float3 albAcc = float3(0.0f, 0.0f, 0.0f);
            float albW = 0.0f;
            float3 prmAcc = float3(0.0f, 0.0f, 0.0f);
            float prmW = 0.0f;
            [unroll]
            for (uint li = 0u; li < 4u; ++li)
            {
                float wl = wArr[li];
                if (wl > 0.004f)
                {
                    float2 lUv = (selArr[li] == 1.0f) ? uvSet0 : uvSet1;
                    uint dSrv = t_RageMatHeap.Load(matTexOff + dOffs[li]) & 0x07FFFFFFu;
                    if (dSrv >= 16u && dSrv < heapLim)
                    {
                        Texture2D<float4> dTex = ResourceDescriptorHeap[NonUniformResourceIndex(dSrv)];
                        float3 dr = dTex.SampleLevel(s_MaterialSampler, lUv, sharpMip).rgb;
                        if (all(isfinite(dr)))
                        {
                            albAcc += saturate(dr) * wl;
                            albW += wl;
                        }
                    }
                    uint pSrv = t_RageMatHeap.Load(matTexOff + pOffs[li]) & 0x07FFFFFFu;
                    if (pSrv >= 16u && pSrv < heapLim)
                    {
                        Texture2D<float4> pTex = ResourceDescriptorHeap[NonUniformResourceIndex(pSrv)];
                        float3 pr = pTex.SampleLevel(s_MaterialSampler, lUv, max(sharpMip, 0.5f)).rgb;
                        if (all(isfinite(pr)))
                        {
                            prmAcc += saturate(pr) * wl;
                            prmW += wl;
                        }
                    }
                }
            }
            if (albW > 1e-4f)
            {
                mat.diffuse = saturate(albAcc / albW);
                if (hasVtxTint)
                    mat.diffuse = saturate(mat.diffuse * vtxTint);
                outSampledTex = true;
                resolvedLayeredGround = true;
                if (prmW > 1e-4f)
                {
                    float3 prm = saturate(prmAcc / prmW);
                    mat.metallic = (prm.r > 0.5f) ? prm.r : 0.0f;
                    mat.roughness = clamp(prm.g, 0.12f, 0.98f);
                    // Retail `7514cdc54e3c9502`: on `standard_uber_{2,4,8}lyr*`, PRM `.b` is HBB height
                    // (NOT baked AO!) — never multiply diffuse albedo by `prm.b`!
                }
            }
        }
    }

    // Ped strand hair fallback using live CBV hair dye (or dark natural brunette fallback when untextured strand hair).
    if (isPedHair)
    {
        if (!outSampledTex)
        {
            mat.diffuse = hasCbvTint ? saturate(cbvTint * 0.65f) : float3(0.06f, 0.045f, 0.03f);
            outSampledTex = true;
        }
        mat.metallic = 0.0f;
        mat.roughness = 0.42f;
        mat.specularF0 = clamp(float3(0.030f, 0.030f, 0.030f) + mat.diffuse * 0.04f, 0.024f.xxx, 0.050f.xxx);
    }

    // Vehicle body paint / bare metallic chrome (`schema_kind == 1` / dummy white SRV 31 / non-sRGB data slot / BC5 mask).
    bool usedVehPaint = false;
    if (isVehShader && !outSampledTex && (hasCbvTint || diffIsNonAlbedo || ((outRejectMask & 3u) != 0u)))
    {
        mat.diffuse = hasCbvTint ? saturate(cbvTint) : float3(0.84f, 0.84f, 0.84f);
        mat.roughness = 0.22f;
        mat.metallic = 0.25f;
        outSampledTex = true;
        usedVehPaint = true;
    }

    // Exact retail `billboard_nobump` 3D tree impostor surface (`t_RageAttributes[+12/+16/+48]`):
    // YCbCr -> linear RGB albedo, per-texel yaw-rotated normal, smoothness, translucency & AO!
    if (!outSampledTex && (routeFlags & 0x130u) != 0u)
    {
        float3 treeAlb, treeNormalW;
        bool hasTreeN = false;
        float treeRough, treeTrans, treeAo;
        if (RageSampleTreeImpostorSurface(
            instanceIndex, geometryIndex, triangleIndex, bary, objToWorld, rayDir, isBackFace,
            routeBase, min(mipLevel, 3.0f), wantDetail,
            treeAlb, treeNormalW, hasTreeN, treeRough, treeTrans, treeAo))
        {
            // BUG-52: Apply retail `billboard_nobump` `treeAo` onto secondary impostor diffuse!
            mat.diffuse = treeAlb * lerp(0.35f, 1.0f, saturate(treeAo));
            mat.roughness = treeRough;
            mat.translucency = treeTrans;
            mat.darnerAux = treeAo;
            if (hasTreeN)
            {
                mat.normalW = treeNormalW;
            }
            else
            {
                float3 crownN = normalize(float3(-rayDir.x * 0.45f, -rayDir.y * 0.45f, 0.72f));
                float3 blendedN = normalize(lerp(faceN, crownN, 0.75f));
                if (all(isfinite(blendedN)) && dot(blendedN, V) > 0.05f)
                    mat.normalW = blendedN;
            }
            outSampledTex = true;
        }
    }

    // Transparent / emissive glass (`word0 & 0x4000`, `sub_144EE0570` `entry_flags & 0x18000`):
    // `R[+0x5C]` = fp16x2 `(R,G)` tint, `R[+0x60]` = fp16x2 `(B,A)` tint,
    // `R[+0x40]` lo16 = fp16(`param[+0x2C] * 1.5f`) emissive intensity, `R[+0x6C]` = emissive/glass SRV.
    // NOTE: `R[+0x58]` (`+88`) is RGB9E5 rigid-body velocity (`entity+0xF4`), NEVER flat albedo!
    if ((word0 & 0x4000u) != 0u)
    {
        uint gLo = t_RageRouting.Load(routeBase + 92u);
        uint gHi = t_RageRouting.Load(routeBase + 96u);
        float4 glassTint = float4(
            f16tof32(gLo & 0xFFFFu),
            f16tof32(gLo >> 16u),
            f16tof32(gHi & 0xFFFFu),
            f16tof32(gHi >> 16u));
        if (all(isfinite(glassTint.rgb)) && any(glassTint.rgb > 1e-4f))
        {
            float3 gt = saturate(glassTint.rgb);
            if (outSampledTex)
                mat.diffuse = saturate(mat.diffuse * gt);
            else
            {
                mat.diffuse = gt;
                outSampledTex = true;
            }
        }
        uint glassR40 = t_RageRouting.Load(routeBase + 64u);
        float glassInt = f16tof32(glassR40 & 0xFFFFu);
        // BUG-61 + BUG-65: `R[+0x6C]` (`routeBase + 108`) aliases `tintEntIdx` whenever `(word0 & 0x10000) != 0`!
        // ONLY read `glassEmSrv` when `(word0 & 0x10000u) == 0u` AND it carries a real emissive SRV (`>= 16`)
        // with non-zero texels; otherwise keep plain/tinted cups & jars as smooth non-emissive dielectric glass!
        bool emittedGlass = false;
        if (((word0 & 0x10000u) == 0u) && ((glassR40 & 0x10000u) != 0u) && isfinite(glassInt) && glassInt > 0.01f)
        {
            uint glassEmSrv = t_RageRouting.Load(routeBase + 108u) & 0x07FFFFFFu;
            if (hasUv && glassEmSrv >= 16u && glassEmSrv < heapLim)
            {
                Texture2D<float4> emTex = ResourceDescriptorHeap[NonUniformResourceIndex(glassEmSrv)];
                float3 emS = emTex.SampleLevel(s_MaterialSampler, uv, mipLevel).rgb;
                if (all(isfinite(emS)) && any(emS > 1e-4f))
                {
                    float3 emRgb = all(isfinite(glassTint.rgb)) ? max(glassTint.rgb, 0.0f.xxx) : float3(1.0f, 1.0f, 1.0f);
                    float glassPreExp = max(g_Const.envMapSceneParams.ColorMultiplier.x * 0.125f, 1e-4f);
                    mat.emissive = max(mat.emissive, min(emRgb * max(emS, 0.0f.xxx) * min(glassInt, 1024.0f) * glassPreExp, 65000.0f.xxx));
                    emittedGlass = true;
                }
            }
        }
        if (!emittedGlass)
        {
            // BUG-47: Non-emissive `word0 & 0x4000` architectural/vehicle glass hits are smooth
            // dielectric glass (`roughness = 0.04, F0 = 0.04, metallic = 0.0`), not matte `0.55`!
            mat.roughness = 0.04f;
            mat.specularF0 = float3(0.04f, 0.04f, 0.04f);
            mat.metallic = 0.0f;
        }
    }

    // Sidecar PBR detail (`BumpTex`, `SpecularTex` PRM, `EmissiveTex`) on sharp/reflection hits.
    // BUG-32: Include hardware foliage bit 23 (`instanceID & 0x800000u`) so bushes/shrubs with
    // `rawCutoff == 0` still receive soft foliage roughness & translucency instead of plastic defaults.
    bool isFoliage = !isPedEntity && !isPedHair && !hasStudioPed && !hasPedTint && (hasCutoff || ((instanceID & 0x800000u) != 0u));
    if (hasSidecar && hasUv && !resolvedLayeredGround)
    {
        if (wantDetail && hasTriVerts && sidecar.bumpSrv >= 16u && sidecar.bumpSrv < heapLim)
        {
            float3 e1 = w1 - w0;
            float3 e2 = w2 - w0;
            float2 d1 = uv1 - uv0;
            float2 d2 = uv2 - uv0;
            float det = d1.x * d2.y - d1.y * d2.x;
            if (abs(det) > 1e-8f)
            {
                float invDet = rcp(det);
                float3 T = (e1 * d2.y - e2 * d1.y) * invDet;
                float3 B = (e2 * d1.x - e1 * d2.x) * invDet;
                float3 baseN = mat.normalW;
                T = T - baseN * dot(T, baseN);
                B = B - baseN * dot(B, baseN);
                float tLen2 = dot(T, T);
                float bLen2 = dot(B, B);
                if (tLen2 > 1e-10f && bLen2 > 1e-10f)
                {
                    T *= rsqrt(tLen2);
                    B *= rsqrt(bLen2);
                    Texture2D<float4> bumpTex = ResourceDescriptorHeap[NonUniformResourceIndex(sidecar.bumpSrv)];
                    float2 nXY = bumpTex.SampleLevel(s_MaterialSampler, uv, mipLevel).rg * 2.0f - 1.0f;
                    if (all(isfinite(nXY)))
                    {
                        float nZ = sqrt(saturate(1.0f - dot(nXY, nXY)));
                        float3 mappedN = normalize(T * nXY.x + B * nXY.y + baseN * nZ);
                        if (all(isfinite(mappedN)) && dot(mappedN, faceN) > 0.15f && dot(mappedN, V) > 0.02f)
                            mat.normalW = mappedN;
                    }
                }
            }
        }
        if ((wantDetail || usedVehPaint) && !resolvedStudio && !resolvedVehGpu && sidecar.specSrv >= 16u && sidecar.specSrv < heapLim)
        {
            Texture2D<float4> specTex = ResourceDescriptorHeap[NonUniformResourceIndex(sidecar.specSrv)];
            float4 specS = specTex.SampleLevel(s_MaterialSampler, uv, mipLevel);
            if (all(isfinite(specS.rgb)))
            {
                if (isPedHair)
                {
                    mat.metallic = 0.0f;
                    mat.roughness = clamp(saturate(specS.g) * 0.75f, 0.24f, 0.48f);
                }
                else
                {
                    // Exact RAGE 9 SpecularTex PRM layout: `.r` = metallic, `.g` = roughness, `.b` = AO.
                    mat.metallic = saturate(specS.r);
                    mat.roughness = clamp(saturate(specS.g), 0.05f, 0.96f);
                    // BUG-13: Apply RAGE 9 PRM baked AO (`.b`) on secondary architectural diffuse bounces
                    // so recessed concrete/stucco/masonry crevices don't over-bounce flat GI energy!
                    if (!usedVehPaint && specS.b < 0.99f)
                        mat.diffuse *= lerp(0.35f, 1.0f, saturate(specS.b));
                    if (usedVehPaint)
                    {
                        if (typeId == 402u)
                        {
                            // Bare alloy/chrome vehicle wheel rim (`type_id 402`, linear non-sRGB PRM/bump):
                            // never tint with body primary paint; map PRM metallic cleanly from dark recessed
                            // alloy pockets (`specS.r ~ 0`) to bright silver chrome spokes/barrel (`specS.r > 0.5`).
                            mat.diffuse = lerp(float3(0.14f, 0.14f, 0.15f), float3(0.84f, 0.84f, 0.84f), smoothstep(0.15f, 0.55f, specS.r));
                            mat.roughness = clamp(mat.roughness, 0.05f, 0.55f);
                        }
                        else if (typeId != 2u && typeId != 367u && typeId != 478u && specS.r > 0.75f)
                        {
                            // Bare metallic vehicle chrome (bumpers, fender trim, badges — NOT primary
                            // metallic body paint shaders `type_id 2 / 367 / 478` which carry live `cbvTint`
                            // paint color in `spec2Srv`): keep neutral silver chrome when `SpecularTex.r > 0.75`.
                            mat.diffuse = float3(0.84f, 0.84f, 0.84f);
                            mat.roughness = clamp(mat.roughness, 0.05f, 0.45f);
                        }
                        else
                        {
                            mat.metallic = min(mat.metallic, 0.35f);
                            mat.roughness = clamp(mat.roughness, 0.12f, 0.40f);
                        }
                    }
                }
            }
        }
        else if (!resolvedStudio && !resolvedVehGpu && !isPedHair && sidecar.specSrv >= 16u && sidecar.specSrv < heapLim)
        {
            // BUG-13: Diffuse GI bounce rays have wide ray cones (`wantDetail == false`), which previously
            // skipped `specTex` entirely! Sample at a cheap high mip (`max(mipLevel, 2.0)`) so secondary
            // architectural/ground diffuse bounces still apply RAGE 9 PRM baked AO (`.b`) & roughness (`.g`).
            Texture2D<float4> specTex = ResourceDescriptorHeap[NonUniformResourceIndex(sidecar.specSrv)];
            float4 specS = specTex.SampleLevel(s_MaterialSampler, uv, max(mipLevel, 2.0f));
            if (all(isfinite(specS.rgb)))
            {
                mat.metallic = saturate(specS.r);
                mat.roughness = clamp(saturate(specS.g), 0.05f, 0.96f);
                if (specS.b < 0.99f)
                    mat.diffuse *= lerp(0.35f, 1.0f, saturate(specS.b));
            }
        }
        // Live per-entity emissive evaluation (`t_EntityEmissive` `t54` via `t_RageAttributes[+20]` ->
        // `t_EntityTintTable[+16] >> 16`): ONLY emits when the live per-instance multiplier `instMult > 0.01`
        // (lit signs, neon, screens, headlights), keeping switched-off appliances (`instMult == 0`) cleanly dark!
        if (schemaKind == 0u && sidecar.emissiveSrv >= 16u && sidecar.emissiveSrv < heapLim)
        {
            uint emWord = g_MiniConst.params.w & 0xFFFFu;
            uint emStride = emWord & 0x3FFFu;
            uint emShift = ((emWord >> 14u) & 3u) * 4u;
            if (emStride >= 24u)
            {
                uint attrBytes = 0u, entTintBytes = 0u, emBytes = 0u;
                t_RageAttributes.GetDimensions(attrBytes);
                t_EntityTintTable.GetDimensions(entTintBytes);
                t_EntityEmissive.GetDimensions(emBytes);
                uint instID = instanceID & 0x00FFFFFFu;
                uint attrBase = ((instID >> 10u) & 0x1FFFu) * 68u;
                if (attrBase + 24u <= attrBytes)
                {
                    uint entityTintIdx = t_RageAttributes.Load(attrBase + 20u);
                    uint entOff = entityTintIdx * 48u;
                    if (entOff + 20u <= entTintBytes)
                    {
                        uint emSlot = t_EntityTintTable.Load(entOff + 16u) >> 16u;
                        uint emOff = emShift + emSlot * emStride;
                        if (emSlot > 0u && emOff + 24u <= emBytes)
                        {
                            // BUG-65/66 (exact retail `58a085bb:0025ac..0026dc` `standard_emissive_layer`):
                            // +0 is IEEE-754 float32 multiplier, +4 is RGBA8 tint scaled by `1/255`,
                            // and +16/+20 override textures are ONLY valid when `asint(+12) >= 0`!
                            float instMult = asfloat(t_EntityEmissive.Load(emOff + 0u));
                            if (isfinite(instMult) && instMult > 1e-3f && instMult < 1e5f)
                            {
                                uint cWord = t_EntityEmissive.Load(emOff + 4u);
                                float3 emTintSi = float3(
                                    (float)(cWord & 255u),
                                    (float)((cWord >> 8u) & 255u),
                                    (float)((cWord >> 16u) & 255u)) * (instMult * (1.0f / 255.0f));
                                int ovFlag = asint(t_EntityEmissive.Load(emOff + 12u));
                                if (ovFlag >= 0)
                                {
                                    float2 ovUv = float2(
                                        asfloat(t_EntityEmissive.Load(emOff + 8u)),
                                        asfloat(t_EntityEmissive.Load(emOff + 12u)));
                                    if (all(isfinite(ovUv)))
                                    {
                                        uint ovSrv0 = t_EntityEmissive.Load(emOff + 16u) & 0x07FFFFFFu;
                                        uint ovSrv1 = t_EntityEmissive.Load(emOff + 20u) & 0x07FFFFFFu;
                                        if (ovSrv0 >= 16u && ovSrv0 < heapLim)
                                        {
                                            Texture2D<float4> ovT0 = ResourceDescriptorHeap[NonUniformResourceIndex(ovSrv0)];
                                            float3 s0 = ovT0.SampleLevel(s_MaterialSampler, ovUv, 0.0f).rgb;
                                            if (all(isfinite(s0)))
                                                emTintSi *= max(s0, 0.0f.xxx);
                                        }
                                        if (ovSrv1 >= 16u && ovSrv1 < heapLim)
                                        {
                                            Texture2D<float4> ovT1 = ResourceDescriptorHeap[NonUniformResourceIndex(ovSrv1)];
                                            float s1 = ovT1.SampleLevel(s_MaterialSampler, ovUv, 0.0f).r;
                                            if (isfinite(s1))
                                                emTintSi *= max(s1, 0.0f);
                                        }
                                    }
                                }
                                float emPreExp = max(g_Const.envMapSceneParams.ColorMultiplier.x * 0.125f, 1e-4f);
                                Texture2D<float4> emTex = ResourceDescriptorHeap[NonUniformResourceIndex(sidecar.emissiveSrv)];
                                float3 emS = emTex.SampleLevel(s_MaterialSampler, uv, mipLevel).rgb;
                                if (all(isfinite(emS)) && any(emS > 1e-4f))
                                {
                                    mat.emissive = max(mat.emissive, min(max(emS, 0.0f.xxx) * emTintSi * emPreExp, 65000.0f.xxx));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if (isFoliage)
    {
        // BUG-52: Keep real impostor/foliage translucency (floor only 0.12f, NOT 0.35f which over-brightened mid/far trees!).
        mat.translucency = max(mat.translucency, 0.12f);
        mat.roughness = max(mat.roughness, 0.55f);
        // BUG-18: Energy-conserving secondary foliage transmission (never amplify diffuse via pow(0.72)!).
        mat.transmissionColor = saturate(mat.diffuse);
    }
    else
    {
        mat.transmissionColor = mat.diffuse;
    }

    if (!isPedHair)
    {
        mat.specularF0 = lerp(float3(0.04f, 0.04f, 0.04f), mat.diffuse, mat.metallic);
    }
}

// Lightweight diffuse + impostor + live-emissive surface decoder for 2nd-bounce water/glass/seabed
// hits in `V2WaterRefl.hlsl`, avoiding 3x redundant inlining of full `RageDecodeSecondarySurface`.
inline void RageDecodeFastDiffuseSurface(
    uint instanceIndex,
    uint geometryIndex,
    uint triangleIndex,
    float2 bary,
    float3x4 objToWorld,
    float3 rayDir,
    float3 faceN,
    uint routeIdx,
    float mipLevel,
    bool isBackFace,
    uint instanceID,
    out RageDecodedMaterial mat)
{
    const uint routeBase = routeIdx * 116u;
    const uint heapLim = RageViewHeapLimit();
    mat.matId = 0u;
    mat.matFlags = 0u;
    mat.diffuse = float3(0.14f, 0.14f, 0.13f);
    mat.specularF0 = float3(0.04f, 0.04f, 0.04f);
    mat.roughness = 0.60f;
    mat.metallic = 0.0f;
    mat.normalW = faceN;
    mat.translucency = 0.0f;
    mat.transmissionColor = mat.diffuse;
    mat.emissive = float3(0.0f, 0.0f, 0.0f);
    mat.darnerAux = 1.0f;

    uint routeFlags = t_RageRouting.Load(routeBase + 4u);
    uint diffSlot = t_RageRouting.Load(routeBase + 52u) & 0x07FFFFFFu;
    if ((routeFlags & 0x130u) != 0u)
    {
        float3 treeAlb, treeNormalW;
        bool hasTreeN = false;
        float treeRough, treeTrans, treeAo;
        if (RageSampleTreeImpostorSurface(
            instanceIndex, geometryIndex, triangleIndex, bary, objToWorld, rayDir, isBackFace,
            routeBase, min(mipLevel, 3.0f), false,
            treeAlb, treeNormalW, hasTreeN, treeRough, treeTrans, treeAo))
        {
            mat.diffuse = treeAlb * lerp(0.35f, 1.0f, saturate(treeAo));
            mat.roughness = treeRough;
            mat.translucency = treeTrans;
            mat.darnerAux = treeAo;
            if (hasTreeN)
                mat.normalW = treeNormalW;
            return;
        }
    }

    float2 uv = float2(0.0f, 0.0f), uv0 = float2(0.0f, 0.0f), uv1 = float2(0.0f, 0.0f), uv2 = float2(0.0f, 0.0f);
    bool hasUv = false;
    if (heapLim > 1024u && diffSlot >= 16u && diffSlot < heapLim)
    {
        uint vbSlot, vbShift, v0, v1, v2;
        if (RageDecodeTriIndices(routeBase, triangleIndex, vbSlot, vbShift, v0, v1, v2))
            hasUv = RageComputeUVTri(routeBase, vbSlot, vbShift, v0, v1, v2, bary, uv, uv0, uv1, uv2);
    }
    if (hasUv)
    {
        Texture2D<float4> diffTex = ResourceDescriptorHeap[NonUniformResourceIndex(diffSlot)];
        float3 tc = diffTex.SampleLevel(s_MaterialSampler, uv, mipLevel).rgb;
        if (all(isfinite(tc)) && !(tc.b > 0.80f && abs(tc.r - 0.5f) < 0.16f && abs(tc.g - 0.5f) < 0.16f))
            mat.diffuse = saturate(tc);
    }

    // Live per-entity emissives (`t_EntityEmissive` `t54`) for lit signs/neon in 2nd-bounce GI/water.
    RageMaterialSidecar sidecar;
    if (hasUv && diffSlot < heapLim && RageLookupMaterialSidecar(routeIdx, diffSlot, sidecar)
        && ((sidecar.shaderTypeFlags >> 16u) & 3u) == 0u
        && sidecar.emissiveSrv >= 16u && sidecar.emissiveSrv < heapLim)
    {
        uint emWord = g_MiniConst.params.w & 0xFFFFu;
        uint emStride = emWord & 0x3FFFu;
        uint emShift = ((emWord >> 14u) & 3u) * 4u;
        if (emStride >= 24u)
        {
            uint attrBytes = 0u, entTintBytes = 0u, emBytes = 0u;
            t_RageAttributes.GetDimensions(attrBytes);
            t_EntityTintTable.GetDimensions(entTintBytes);
            t_EntityEmissive.GetDimensions(emBytes);
            uint attrBase = ((instanceID >> 10u) & 0x1FFFu) * 68u;
            if (attrBase + 24u <= attrBytes)
            {
                uint entOff = t_RageAttributes.Load(attrBase + 20u) * 48u;
                if (entOff + 20u <= entTintBytes)
                {
                    uint emSlot = t_EntityTintTable.Load(entOff + 16u) >> 16u;
                    uint emOff = emShift + emSlot * emStride;
                    if (emSlot > 0u && emOff + 24u <= emBytes)
                    {
                        float instMult = asfloat(t_EntityEmissive.Load(emOff + 0u));
                        if (isfinite(instMult) && instMult > 1e-3f && instMult < 1e5f)
                        {
                            uint cWord = t_EntityEmissive.Load(emOff + 4u);
                            float3 emTintSi = float3(
                                (float)(cWord & 255u),
                                (float)((cWord >> 8u) & 255u),
                                (float)((cWord >> 16u) & 255u)) * (instMult * (1.0f / 255.0f));
                            float emPreExp = max(g_Const.envMapSceneParams.ColorMultiplier.x * 0.125f, 1e-4f);
                            Texture2D<float4> emTex = ResourceDescriptorHeap[NonUniformResourceIndex(sidecar.emissiveSrv)];
                            float3 emS = emTex.SampleLevel(s_MaterialSampler, uv, mipLevel).rgb;
                            if (all(isfinite(emS)) && any(emS > 1e-4f))
                                mat.emissive = min(max(emS, 0.0f.xxx) * emTintSi * emPreExp, 65000.0f.xxx);
                        }
                    }
                }
            }
        }
    }
}

#endif // __RAGE_MATERIAL_V2_HLSLI__

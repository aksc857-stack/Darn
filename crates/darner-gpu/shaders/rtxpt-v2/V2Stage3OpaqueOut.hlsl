// RTXPT v2 Arch 2A Stage-3 Opaque Output Injection (`V2Stage3OpaqueOut.hlsl`).
// Runs directly at Stage 3 (replacing GTA VI's ~480 `TL_PS_PBR_MATERIAL_*` deferred opaque
// lighting draws) right after `PrepareDLSSRRGuides` + `V2SkinSssCS`.
//
// Contract with GTA VI Stages 4-9 (100% native sky, 4K volumetric clouds, aerial perspective
// `57724872`, 12-pass water transmission/SSS/caustics `cad2edef5ecea3ba`, forward glass +
// smudges + alpha particles + emissive hazes, and native `00fae014` auto-exposure):
//   - Sky (`hwDepth == 0`): return untouched so GTA VI renders native sky + 4K clouds.
//   - Near opaque (`hwDepth > 0 && ptDepth > 0`): write `float4(u_OutputColor.rgb, albedoFreeLum)`
//     into `u_NativeHdrSync` (`primary_color`), matching retail `TL_PS_PBR_MATERIAL_*` RGBA16F.
//   - Distant opaque beyond ~220 m Near TLAS (`hwDepth > 0 && ptDepth == 0`, e.g. far islands,
//     bridges, skyline, blimp): shade UN-FOGGED direct sun + live cloud shadow + live HDR sky
//     IBL + emissive (NO `t_AerialTrans2D` here — Stage 4+ `57724872` applies exact volumetric
//     aerial perspective natively onto `primary_color`!), populate fallback DLSS-RR guides, and
//     write `float4(surfLit, albedoFreeLum)` into `u_NativeHdrSync` (`primary_color`).

#define NON_PATH_TRACING_PASS 1
#define DARNER_STAGE3_OPAQUE_OUT 1
#include "Bindings/ShaderResourceBindings.hlsli"
#include "PathTracerBridgeDonut.hlsli"
#include "RageMaterial.hlsli"

// Exact retail `017e20bf` (`matId 9/23`) + `68f05ab8` (`matId 25`) distant retroreflection &
// 3-axis hexagonal diffraction grating for distant highway/roadside traffic signs (`ptDepth == 0`).
static const float kStage3PrismEff[26] = {
    0.672f, 0.669f, 0.662f, 0.651f, 0.634f, 0.612f, 0.589f, 0.559f,
    0.526f, 0.484f, 0.438f, 0.389f, 0.336f, 0.281f, 0.223f, 0.161f,
    0.128f, 0.109f, 0.092f, 0.072f, 0.047f, 0.034f, 0.018f, 0.008f,
    0.001f, 0.000f
};

inline float3 Stage3EvalRetroAndDiffraction(
    float3 N, float3 V, float3 L,
    float3 baseAlb, float3 F0,
    float retroW, bool isPrismatic, float dryness)
{
    float NdotV = dot(N, V);
    float NdotL = dot(N, L);
    if (retroW <= 0.004f || NdotV <= 1e-4f || NdotL <= 1e-4f)
        return float3(0.0f, 0.0f, 0.0f);
    float retroRough = isPrismatic ? 0.12f : 0.15f;
    float retroInt = 1.0f;
    float diffFresFloor = 0.20f;
    float diffGapUm = 1.5f, diffSlitUm = 1.5f, diffNGrate = 6.0f;
    bool hasDiff = false;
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
                if (isfinite(pd0.y) && pd0.y >= 0.0f && pd0.y <= 64.0f) retroInt = pd0.y;
                if (isfinite(pd0.w)) diffFresFloor = saturate(pd0.w);
                if (isfinite(pd1.x) && pd1.x > 0.01f) diffGapUm = pd1.x;
                if (isfinite(pd1.y) && pd1.y > 0.01f) diffSlitUm = pd1.y;
                uint nP = asuint(pd1.z);
                if (nP >= 1u && nP <= 64u) diffNGrate = (float)nP;
                hasDiff = true;
            }
        }
        else
        {
            float4 mt = t_CloudShadowParams[511u];
            if (mt.w > 0.5f)
            {
                if (isfinite(mt.x) && mt.x > 1e-4f && mt.x <= 1.0f) retroRough = mt.x;
                if (isfinite(mt.y) && mt.y >= 0.0f && mt.y <= 64.0f) retroInt = mt.y;
            }
        }
    }
    float alpha_r = max(0.001f, retroRough * retroRough);
    float a2 = alpha_r * alpha_r;
    float VdotL = saturate(dot(V, L));
    float sin2L = 1.0f - NdotL * NdotL;
    float cos2T = max(1e-5f, 1.0f - (4.0f / 9.0f) * sin2L);
    float dDenom = 1.0f - VdotL * VdotL + (alpha_r * VdotL) * (alpha_r * VdotL);
    float D_pi = alpha_r / max(dDenom, 1e-6f);
    float G1_t = 2.0f / (1.0f + sqrt(1.0f + a2 * (1.0f - cos2T) / cos2T));
    float G1_l = 2.0f / (1.0f + sqrt(1.0f + a2 * sin2L / max(NdotL * NdotL, 1e-6f)));
    float G1_v = 2.0f / (1.0f + sqrt(1.0f + a2 * (1.0f - NdotV * NdotV) / (NdotV * NdotV)));
    float omV = 1.0f - NdotV; float omV2 = omV * omV;
    float omL = 1.0f - NdotL; float omL2 = omL * omL;
    float T_v = 0.96f - 0.96f * (omV2 * omV2 * omV);
    float T_l = 0.96f - 0.96f * (omL2 * omL2 * omL);
    float d_g1t = D_pi * G1_t;
    float rScal = (retroW * 0.318309886f) * T_v * T_l * NdotL * (d_g1t * d_g1t) * G1_l * G1_v / NdotV;
    if (isPrismatic)
    {
        float cosT = sqrt(cos2T);
        float eP = 0.0f;
        if (cosT >= 0.587785f)
        {
            float fi = acos(clamp(cosT, 0.587785f, 1.0f)) * 25.4647903f;
            int idx = clamp((int)floor(fi), 0, 24);
            eP = lerp(kStage3PrismEff[idx], kStage3PrismEff[idx + 1], frac(fi));
        }
        rScal *= eP;
    }
    float3 H = normalize(V + L);
    float omH = 1.0f - saturate(dot(L, H)); float omH2 = omH * omH;
    float3 F_b = F0 + (1.0f - F0) * (omH2 * omH2 * omH);
    float3 res = (1.0f - F_b) * baseAlb * (retroInt * rScal);
    if (isPrismatic && hasDiff && dryness > 0.004f)
    {
        float3 up = (abs(N.z) < 0.99f) ? float3(0.0f, 0.0f, 1.0f) : float3(1.0f, 0.0f, 0.0f);
        float3 T0 = normalize(cross(up, N));
        float3 B0 = cross(N, T0);
        float3 vlW = V + L;
        float vx = dot(T0, vlW), vy = dot(B0, vlW);
        float eps = 0.0002f * (1.0f - saturate(diffNGrate / 30.0f));
        float p0 = vx, p1 = -0.5f * vx + 0.8660254f * vy, p2 = -0.5f * vx - 0.8660254f * vy;
        float uAx[3] = { sqrt(p0 * p0 + eps), sqrt(p1 * p1 + eps), sqrt(p2 * p2 + eps) };
        float a_nm = diffSlitUm * 1000.0f, d_p = (diffGapUm + diffSlitUm) * 1000.0f;
        float sumDU = d_p * (uAx[0] + uAx[1] + uAx[2]);
        int mMin = max(1, (int)ceil(sumDU * (1.0f / 725.0f)));
        int mMax = min((int)floor(sumDU * (1.0f / 375.0f)), mMin + 12);
        if (mMin <= mMax)
        {
            float3 xyz = float3(0.0f, 0.0f, 0.0f);
            [loop]
            for (int mOrd = mMin; mOrd <= mMax; ++mOrd)
            {
                float lam = sumDU / (float)mOrd;
                float kW = 6.283185307f / lam;
                float I = 1.0f;
                [unroll]
                for (uint ax = 0u; ax < 3u; ++ax)
                {
                    float bt = 0.5f * kW * a_nm * uAx[ax];
                    float gm = 0.5f * kW * d_p * uAx[ax];
                    float ev = (abs(bt) >= 1e-4f) ? (sin(bt) / bt) : 1.0f;
                    float sg = sin(gm);
                    float gr = (abs(sg) < 1e-4f) ? 1.0f : (sin(diffNGrate * gm) / (diffNGrate * sg));
                    float eg = ev * gr;
                    I *= eg * eg;
                }
                if (I >= 1e-4f)
                {
                    float t1 = (lam - 442.0f) * ((lam < 442.0f) ? 0.0624f : 0.0374f);
                    float t2 = (lam - 599.8f) * ((lam < 599.8f) ? 0.0264f : 0.0323f);
                    float t3 = (lam - 501.1f) * ((lam < 501.1f) ? 0.0490f : 0.0382f);
                    float cx = 0.362f * exp(-0.5f * t1 * t1) + 1.056f * exp(-0.5f * t2 * t2) - 0.065f * exp(-0.5f * t3 * t3);
                    float y1 = (lam - 568.8f) * ((lam < 568.8f) ? 0.0213f : 0.0247f);
                    float y2 = (lam - 530.9f) * ((lam < 530.9f) ? 0.0613f : 0.0322f);
                    float cy = 0.821f * exp(-0.5f * y1 * y1) + 0.286f * exp(-0.5f * y2 * y2);
                    float z1 = (lam - 437.0f) * ((lam < 437.0f) ? 0.0845f : 0.0278f);
                    float z2 = (lam - 459.0f) * ((lam < 459.0f) ? 0.0385f : 0.0725f);
                    float cz = 1.217f * exp(-0.5f * z1 * z1) + 0.681f * exp(-0.5f * z2 * z2);
                    xyz += float3(cx, cy, cz) * (I / (diffNGrate * (float)mOrd));
                }
            }
            float3 dRgb = saturate(float3(
                 4.74134874f * xyz.x - 1.80008101f * xyz.y - 0.94126761f * xyz.z,
                -1.02777004f * xyz.x + 2.85060716f * xyz.y + 0.17716280f * xyz.z,
                 0.01059640f * xyz.x - 0.02938980f * xyz.y + 2.01879358f * xyz.z));
            float opV = 1.0f + VdotL;
            float gT = (opV * opV) / max(0.01f, NdotL * NdotV);
            float fM = lerp(dot(F_b, 0.33333334f.xxx), 1.0f, diffFresFloor);
            float3 omA = saturate(1.0f - baseAlb); float3 omA2 = omA * omA; float3 omA5 = omA2 * omA2 * omA;
            float3 aM = exp2(-14.4269505f * (omA5 * omA5));
            res += dRgb * (39.4784176f * (retroW * retroW * dryness) * NdotL * gT * (fM * fM)) * aM;
        }
    }
    return res;
}

// BUG-51: Per-pixel Near `SceneBVH` TLAS instance index (`0..32766`, `0xFFFF` = none/far/sky)
// for Stock-parity `rr_objects` mirrored reflected-object specular motion vectors.
RWTexture2D<uint> u_SpecHitInst : register(u3);

inline bool Stage3ReconstructPosW(uint2 px, float depthVal, out float3 outPosW, out float outDist)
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

inline bool Stage3TraceSunVisibility(float3 posW, float3 N, float distLen, float3 sunDir, bool hasFarTlas, float minTMin = 0.04f, bool isFoliage = false)
{
    // BUG-52: Tighten distant foliage origin push & FarSceneBVH TMin so mid/far tree crowns
    // (`ptDepth == 0`) self-shadow properly instead of skipping a 0.40-5.5 m blind zone!
    float3 origin = posW + N * (isFoliage ? clamp(distLen * 0.0003f, 0.03f, 0.45f) : clamp(distLen * 0.0008f, 0.05f, 2.5f));
    RayDesc sray;
    sray.Origin = origin;
    sray.Direction = sunDir;
    sray.TMin = minTMin;
    sray.TMax = 520.0f;
#if defined(DARNER_DXR12_OMM) && DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> sq;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> sq;
#endif
    sq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xF5u, sray);
    while (sq.Proceed())
    {
        if (sq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
        {
            float3 hitPos = sray.Origin + sray.Direction * sq.CandidateTriangleRayT();
            [branch] if (RageAlphaTestShadow(
                sq.CandidateInstanceID(),
                sq.CandidateInstanceContributionToHitGroupIndex(),
                sq.CandidateGeometryIndex(),
                sq.CandidatePrimitiveIndex(),
                sq.CandidateTriangleBarycentrics(),
                0.25f,
                hitPos))
            {
                sq.CommitNonOpaqueTriangleHit();
            }
        }
    }
    if (sq.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
        return false;
    if (hasFarTlas)
    {
        // Distance-scaled TMin avoids SLOD terrain/building self-shadowing while still catching
        // real mountain, bridge, skyscraper, and island shadows across the 4 km FarSceneBVH.
        sray.TMin = isFoliage ? clamp(distLen * 0.0005f, 0.08f, 0.65f) : clamp(distLen * 0.0015f, 0.15f, 3.0f);
        sray.TMax = 4096.0f;
        sq.TraceRayInline(FarSceneBVH, RAY_FLAG_NONE, 0xF5u, sray);
        while (sq.Proceed())
        {
            if (sq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
            {
                float3 hitPos = sray.Origin + sray.Direction * sq.CandidateTriangleRayT();
                [branch] if (RageAlphaTestShadow(
                    sq.CandidateInstanceID(),
                    sq.CandidateInstanceContributionToHitGroupIndex(),
                    sq.CandidateGeometryIndex(),
                    sq.CandidatePrimitiveIndex(),
                    sq.CandidateTriangleBarycentrics(),
                    0.5f,
                    hitPos))
                {
                    sq.CommitNonOpaqueTriangleHit();
                }
            }
        }
        if (sq.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
            return false;
    }
    return true;
}

// Fast coherent hardware RT-core specular reflection distance trace (`rough < 0.65`) for
// 100% dense, deterministic `u_SpecularHitT` across ALL modes (`NEE-AT`, `Balanced`, `UltraPerf`,
// `ReSTIR`), glossy dielectrics, `CLEARCOAT`, `WETCOAT`, and mirrors/chrome — matching Stock's
// dedicated reflection prepass with zero diffuse-lobe starvation or SHaRC negative-hitT wipeouts!
inline float Stage3TraceSpecHitT(
    float3 posW,
    float3 N,
    float distLen,
    float3 rayDir,
    bool hasFarTlas,
    out uint outHitInst)
{
    outHitInst = 0xFFFFu;
    float3 V = -rayDir;
    float nDotV = dot(N, V);
    if (nDotV < 0.02f)
        N = normalize(N + V * (0.02f - nDotV));
    float3 R = reflect(rayDir, N);
    float rDotN = dot(R, N);
    if (rDotN < 0.02f)
        R = normalize(R + N * (0.02f - rDotN));

    RayDesc rray;
    float grazingPush = 0.006f * (1.0f - saturate(nDotV * 3.0f));
    rray.Origin = posW + N * clamp(distLen * 0.0005f, 0.005f, 0.06f) + V * grazingPush;
    rray.Direction = R;
    rray.TMin = 0.015f;
    rray.TMax = 250.0f;
#if defined(DARNER_DXR12_OMM) && DARNER_DXR12_OMM
    const uint rFlags = RAY_FLAG_CULL_BACK_FACING_TRIANGLES | 0x400u; // FORCE_OMM_2_STATE
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> rq;
#else
    const uint rFlags = RAY_FLAG_CULL_BACK_FACING_TRIANGLES;
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> rq;
#endif
    rq.TraceRayInline(SceneBVH, rFlags, 0xFFu, rray);
    while (rq.Proceed())
    {
        if (rq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
        {
            uint cRoute = RageRouteIndex(
                rq.CandidateInstanceContributionToHitGroupIndex(),
                rq.CandidateGeometryIndex());
            uint w0 = t_RageRouting.Load(cRoute * 116u);
            // Skip invisible MLO portals (0x1000) and shadow-only cards (0x0A00), skip clear
            // architectural `0x4000` window glass (`3900066b`: lets glossy floors track outdoor
            // reflection distance instead of locking onto the glass pane!), and alpha-test cutout foliage.
            bool skipClearGlass = ((w0 & 0x4000u) != 0u)
                && (RageGlassShadowTransmittance(cRoute, rq.CandidatePrimitiveIndex(), rq.CandidateTriangleBarycentrics()) > 0.25f);
            if ((w0 & 0x1A00u) == 0u && !skipClearGlass)
            {
                float ct = rq.CandidateTriangleRayT();
                float3 cPos = rray.Origin + R * ct;
                if (RageAlphaTestCore(
                    rq.CandidateInstanceID(),
                    rq.CandidateInstanceContributionToHitGroupIndex(),
                    rq.CandidateGeometryIndex(),
                    rq.CandidatePrimitiveIndex(),
                    rq.CandidateTriangleBarycentrics(),
                    1.0f, false, false, cPos, false, ct >= 40.0f, false))
                {
                    rq.CommitNonOpaqueTriangleHit();
                }
            }
        }
    }
    if (rq.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
    {
        outHitInst = rq.CommittedInstanceIndex();
        return max(rq.CommittedRayT(), 0.05f);
    }
    if (hasFarTlas)
    {
        rray.TMin = 100.0f;
        rray.TMax = 4096.0f;
        rq.TraceRayInline(FarSceneBVH, rFlags, 0xFAu, rray);
        while (rq.Proceed())
        {
            if (rq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
                rq.CommitNonOpaqueTriangleHit();
        }
        if (rq.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
            return max(rq.CommittedRayT(), 100.0f);
    }
    return 65504.0f;
}

inline float3 Stage3EnvBRDFApprox2(float3 f0, float rough, float nDotV)
{
    const float4 c0 = float4(-1.0f, -0.0275f, -0.572f, 0.022f);
    const float4 c1 = float4(1.0f, 0.0425f, 1.04f, -0.04f);
    float4 r = rough * c0 + c1;
    float a004 = min(r.x * r.x, exp2(-9.28f * nDotV)) * r.x + r.y;
    float2 ab = float2(-1.04f, 1.04f) * a004 + r.zw;
    return saturate(f0 * ab.x + ab.y);
}

inline float3 Stage3EvalDirectBRDF(float3 dAlb, float3 sAlb, float rough, float3 N, float3 V, float3 L)
{
    float nDotV = max(dot(N, V), 1e-4f);
    float nDotL = saturate(dot(N, L));
    if (nDotL <= 0.0f)
        return float3(0.0f, 0.0f, 0.0f);
    float3 H = normalize(L + V);
    float nDotH = saturate(dot(N, H));
    float vDotH = saturate(dot(V, H));
    float a = max(rough * rough, 0.002f);
    float a2 = a * a;
    float denom = nDotH * nDotH * (a2 - 1.0f) + 1.0f;
    float D = a2 / max(3.14159265f * denom * denom, 1e-6f);
    float visV = nDotL * sqrt(nDotV * nDotV * (1.0f - a2) + a2);
    float visL = nDotV * sqrt(nDotL * nDotL * (1.0f - a2) + a2);
    float Vis = 0.5f / max(visV + visL, 1e-5f);
    float f = 1.0f - vDotH;
    float f2 = f * f;
    float3 F = sAlb + (1.0f - sAlb) * (f2 * f2 * f);
    float3 diff = dAlb * (1.0f - F) * 0.318309886f;
    float3 spec = F * (D * Vis);
    return diff + spec;
}

// Exact retail GTA VI `1cd9bc634417a981:004a30..004c10` & `d45b2b89640bf050:0055f0..0057d0`
// cone-cone specular occlusion from live `*scene + 0x10C0` (`CS_ScreenSpaceBentCones` `fd6bee808eca9976`
// reading `7ee4f3096e91f950` `HeightOffsetDepth`). Carves embossed chrome badges (`434`), car door
// seams, and submerged POM storm drain grates (`ch2-sarc0006`) 1:1 with Stock without macro diffuse
// double-occlusion!
inline float Stage3EvalBentConeSpecOcc(
    float3 B,
    float  lenSq,
    float  ao,
    float3 N,
    float3 R,
    float  rough,
    float4 bcParams)
{
    float specOccStrength = bcParams.x;
    float roughSlope = bcParams.y;
    float visMin = bcParams.z;
    float visMax = bcParams.w;
    if (!(specOccStrength > 0.0f) || !(visMax > visMin + 1e-4f) || ao >= 1.0f)
        return 1.0f;
    float3 bDir = B * rsqrt(lenSq);
    float3 bEff = normalize(lerp(bDir, N, ao));
    float x = dot(bEff, R) / max(1e-4f, ao);
    float fastAcos = ((-0.698131025f * x * x) - 0.872663975f) * x + 1.57079637f;
    float rEff = max(0.1f, rough);
    float diffAbs = abs(rEff - ao);
    float denom = max(3.14159274f * (rEff + ao) - 3.14159274f * diffAbs, 1e-4f);
    float rawVis = saturate(1.0f - (fastAcos - 3.14159274f * diffAbs) / denom);
    float remapped = saturate((rawVis - visMin) / (visMax - visMin));
    float strength = max(0.0f, specOccStrength - roughSlope * rough);
    return lerp(1.0f, remapped, strength);
}

// Exact `7ee4f3096e91f950` (`CS_HeightOffsetDepthGenFullscreen`) POM depth displacement with
// edge-preserving directional `[0.25, 0.5, 0.25]` de-checkerboard filter: GTA VI's POM G-buffer
// writes `t_RageExtra3.r` with a 1-pixel alternating dither (`m ± d`), which creates a 45-degree
// checkerboard in denoiser-free Reference when sampled raw. Filtering `[0.25, 0.5, 0.25]` along the
// lower-gradient axis (`±X` on horizontal slots, `±Y` on vertical slots) algebraically cancels
// 100% of `±d` checkerboard dither while keeping 100% pixel-sharp cross-slot contrast & full depth!
inline float Stage3SamplePomDisp(int2 c, int2 maxC, float pomScale)
{
    float hc = saturate(t_RageExtra3[clamp(c, int2(0, 0), maxC)].r) * 2.0f - 1.0f;
    float hl = saturate(t_RageExtra3[clamp(c + int2(-1, 0), int2(0, 0), maxC)].r) * 2.0f - 1.0f;
    float hr = saturate(t_RageExtra3[clamp(c + int2( 1, 0), int2(0, 0), maxC)].r) * 2.0f - 1.0f;
    float hu = saturate(t_RageExtra3[clamp(c + int2(0, -1), int2(0, 0), maxC)].r) * 2.0f - 1.0f;
    float hd = saturate(t_RageExtra3[clamp(c + int2(0,  1), int2(0, 0), maxC)].r) * 2.0f - 1.0f;
    float gx = abs(hr - hl);
    float gy = abs(hd - hu);
    float h = (gx <= gy) ? (0.25f * (hl + hr) + 0.5f * hc) : (0.25f * (hu + hd) + 0.5f * hc);
    return pomScale * (-2.8795209f * abs(h)) * h;
}

groupshared float gs_Stage3LumSum[64];
groupshared float gs_Stage3LumCnt[64];

[numthreads(8, 8, 1)]
void V2Stage3OpaqueOutCS(
    uint3 dispatchThreadID : SV_DispatchThreadID,
    uint  groupIndex       : SV_GroupIndex)
{
    uint2 px = dispatchThreadID.xy;
    bool inBounds = (px.x < g_Const.ptConsts.imageWidth && px.y < g_Const.ptConsts.imageHeight);
    float hwDepth = inBounds ? abs(t_RageDepth[px]) : 0.0f;
    bool validOpaque = inBounds && isfinite(hwDepth) && (hwDepth > 0.0f);

    float3 outCol = float3(0.0f, 0.0f, 0.0f);
    float3 dAlb = float3(0.5f, 0.5f, 0.5f);
    float3 sAlb = float3(0.04f, 0.04f, 0.04f);

    if (validOpaque)
    {
    float ptDepth = u_Depth[px];
    uint flags = g_MiniConst.params2.z;
    bool matAuditHeatmap = (flags & 64u) != 0u;
    float clampLimit = g_Const.ptConsts.DLSSRRBrightnessClampK;

    if (ptDepth > 0.0f)
    {
        outCol = u_OutputColor[px].rgb;
        if (!all(isfinite(outCol)))
            outCol = float3(0.0f, 0.0f, 0.0f);
        outCol = clamp(outCol, 0.0f.xxx, clampLimit.xxx);
        float3 bcNormW = float3(0.0f, 0.0f, 1.0f);
        float  bcRough = 1.0f;
        float  bcCoatW = 0.0f;
        if ((flags & 16u) != 0u)
        {
            // In `Mode::Reference`, `PrepareDLSSRRGuides` does not run, so `u_RRDiffuseAlbedo` /
            // `u_RRSpecAlbedo` are stale or zero. Decode primary G-buffer albedo directly so
            // `albedoFreeLum` in `primary_color.a` matches `NEE-AT` auto-exposure 1:1 (zero +1.45x drift!).
            Ray refCamRay = Bridge::computeCameraRay(px);
            RageDecodedMaterial refMat = RageDecodeGBufferMaterial(
                t_RageAlbedo[px],
                t_RageNormals[px],
                t_RageSpecular[px],
                t_RageExtra3[px],
                t_RageExtra4[px],
                -refCamRay.dir,
                t_RageWetness[px]);
            dAlb = max(refMat.diffuse * (1.0f - refMat.metallic), 0.0001f.xxx);
            sAlb = refMat.specularF0;
            bcNormW = refMat.normalW;
            bcRough = refMat.roughness;
            if (refMat.darnerMatClass == DARNER_BSDF_CLASS_CLEARCOAT && refMat.darnerAux > 0.02f)
            {
                uint cp6 = (uint)round(saturate(refMat.darnerParam6) * 63.0f);
                bcCoatW = refMat.darnerAux;
                bcRough = lerp(bcRough, min(bcRough, max((float)(cp6 & 31u) * (1.0f / 31.0f), 0.04f)), bcCoatW);
            }
            // Exact `05a8a301`: BentCones occlude the submerged `N_base`/`r_base` substrate only,
            // NEVER the top flat puddle water-film coat (`r_wet = 0.032`)!
        }
        else
        {
            dAlb = max(u_RRDiffuseAlbedo[px].rgb, 0.0f.xxx);
            sAlb = max(u_RRSpecAlbedo[px].rgb, 0.0f.xxx);
        }
        uint opMatId = ((uint)round(saturate(t_RageAlbedo[px].a) * 255.0f)) & 31u;
        // BUG-38 + BUG-38b: Detect flat `matId == 10` bathroom/vanity mirrors AND flat `matId == 0`
        // gym wall mirrors where upstream NVIDIA PSR replaced Layer 0 with reflected-room guides &
        // virtual Reverse-Z depth (`ptDepth < hwDepth * 0.995f`). Tag `u_SpecularHitT = -2.0f` and
        // trace `u_SpecHitInst` so `V2FinalizeRrGuidesCS` applies exact `rr_objects` reflected-object MVs!
        bool isPsrMirror = ((flags & 16u) == 0u) && (opMatId == 10u || opMatId == 0u) && (ptDepth > 0.0f) && (ptDepth < hwDepth * 0.995f);
        if (isPsrMirror)
        {
            u_SpecularHitT[px] = -2.0f;
            uint mirHitInst = 0xFFFFu;
            float3 mPosW;
            float mDist;
            if (Stage3ReconstructPosW(px, hwDepth, mPosW, mDist))
            {
                Ray mCamRay = Bridge::computeCameraRay(px);
                float3 mN = RageDecodeGbufOct24Local(t_RageNormals[px].gba);
                if (dot(mN, -mCamRay.dir) < 0.0f)
                    mN = -mN;
                Stage3TraceSpecHitT(mPosW, mN, mDist, mCamRay.dir, false, mirHitInst);
            }
            u_SpecHitInst[px] = mirHitInst;
        }
        else if (opMatId == 6u)
        {
            // Negative sentinel tells `V2FinalizeRrGuidesCS` to keep exact skinned hair MV and
            // skip the 5x5 `u_SpecularHitT` filter so hair silhouettes never inherit background hitT.
            u_SpecularHitT[px] = -1.0f;
            u_SpecHitInst[px] = 0xFFFFu;
            u_RRSpecMotionVectors[px] = u_MotionVectors[px].xy;
            uint g8 = (uint)round(saturate(t_RageExtra4[px].g) * 255.0f);
            float hairAO = (float)(g8 & 15u) * (1.0f / 15.0f);
            float ssVis = RageEvalSsHairVis(px);
            float s = sqrt(saturate(hairAO * ssVis));
            float rawR = clamp(1.0f - saturate(t_RageNormals[px].r), 0.045f, 1.0f);
            float aRaw = max(0.001f, rawR * rawR);
            float specRoughM = lerp(0.65f * aRaw + 0.55f, 0.16f * aRaw + 1.4f, aRaw);
            float specAO = (1.40f * s + 0.30f) * specRoughM;
            float diffAO = 0.91f * s + 0.195f;
            // BUG-11 + Pair A (8c5f9c1c): Keep a modest safety floor (`0.008`) instead of `0.035/0.025`
            // (which flattened 100% of dark brunette/curly hair groove contrast into a uniform mask!).
            dAlb = max(saturate(dAlb * diffAO), 0.008f.xxx);
            sAlb = max(saturate(sAlb * specAO), 0.008f.xxx);
            u_RRDiffuseAlbedo[px] = float4(dAlb, 1.0f);
            u_RRSpecAlbedo[px] = float4(sAlb, 1.0f);
        }
        else
        {
            // Preserve glossy coat roughness & specular albedo for DLSS-RR on outdoor standing
            // rainwater puddles (`WETCOAT`, `GBuffer5.a < 1`) and car paint (`CLEARCOAT`, `matId 1/13..17`)
            // so DLSS-RR computes real virtual Specular Motion Vectors instead of smearing wet streets/cars!
            float4 curNR = u_RRNormalsAndRoughness[px];
            float coatRoughOut = curNR.w;
            float coatF0Add = 0.0f;
            float coatWOut = 0.0f;
            float3 specTraceN = curNR.xyz;
            bool isClearcoatMat = (opMatId == 1u || (opMatId >= 13u && opMatId <= 17u));
            float wetCoatRaw = 0.0f;
            float wetPuddleMask = 0.0f;
            float3 wetCoatN = curNR.xyz;
            float3 coatEnvBrdfOut = float3(0.0f, 0.0f, 0.0f);
            if (isClearcoatMat)
            {
                uint g2a = (uint)round(saturate(t_RageSpecular[px].a) * 255.0f);
                bool packed44 = (opMatId == 15u || opMatId == 16u);
                float4 e3 = t_RageExtra3[px];
                float4 e4 = t_RageExtra4[px];
                uint e4gU = (uint)round(saturate(e4.g) * 255.0f);
                float rawCoat = packed44 ? ((float)(g2a & 0x0Fu) * (1.0f / 15.0f)) : ((float)(g2a & 0x7Fu) * (1.0f / 127.0f));
                float cw = saturate(rawCoat * (1.0f - saturate(e3.y)));
                if (cw > 0.02f)
                {
                    float cr = packed44
                        ? ((float)((g2a >> 4u) & 0x0Fu) * (1.0f / 15.0f))
                        : ((opMatId == 1u) ? saturate(e4.r) : ((opMatId == 14u) ? saturate(e4.a) : saturate(e4.g)));
                    bool highIor = (opMatId == 15u)
                        ? (e4gU != 0u)
                        : (packed44 ? ((e4gU & 128u) != 0u) : ((g2a & 128u) != 0u));
                    // BUG-64: Decode independent smooth `N_coat` into `specTraceN` AND compute exact retail
                    // grazing Fresnel `Stage3EnvBRDFApprox2(coatF0, cr, cNoV) * cw` so DLSS-RR demodulates
                    // bright achromatic sky/street clearcoat reflections cleanly instead of blurring them matte!
                    Ray ccCamRay = Bridge::computeCameraRay(px);
                    float3 ccV = -ccCamRay.dir;
                    if (opMatId == 1u && any(e4.gba > 1e-4f))
                    {
                        float3 cn = RageDecodeOct24(e4.gba);
                        if (all(isfinite(cn)) && dot(cn, curNR.xyz) > 0.25f)
                            specTraceN = cn;
                    }
                    else if (opMatId != 14u)
                    {
                        float3 cn = RageDecodeCoatNormalOct16TS(e4.ba, curNR.xyz);
                        if (all(isfinite(cn)) && dot(cn, curNR.xyz) > 0.25f)
                            specTraceN = cn;
                    }
                    float cNoV = max(dot(specTraceN, ccV), 1e-4f);
                    float cF0 = highIor ? 0.08f : 0.04f;
                    coatEnvBrdfOut = Stage3EnvBRDFApprox2(cF0.xxx, max(cr, 0.01f), cNoV) * cw;
                    coatWOut = cw;
                    coatRoughOut = lerp(curNR.w, min(curNR.w, max(cr, 0.015f)), cw);
                    coatF0Add = cF0 * cw;
                }
            }
            else if (opMatId == 7u || opMatId == 18u || opMatId == 19u || opMatId == 20u)
            {
                // BUG-30 + BUG-34: Export exact retail Charlie microfiber sheen AND `matId 18/19`
                // `25 * f0Raw * sheenColor` + Heitz anisotropic minor roughness into DLSS-RR specular guides!
                float drynessS = 1.0f - saturate(t_RageExtra3[px].y);
                float4 e4S = t_RageExtra4[px];
                float3 shCol;
                float anisoMinRough = curNR.w;
                float3 anisoF0Boost = float3(0.0f, 0.0f, 0.0f);
                if (opMatId == 18u || opMatId == 19u)
                {
                    uint ebS = (uint)round(saturate(e4S.b) * 255.0f);
                    uint eaS = (uint)round(saturate(e4S.a) * 255.0f);
                    uint u16S = (eaS << 8u) | ebS;
                    float3 shSrgb = float3((float)(u16S & 31u), (float)((u16S >> 5u) & 31u), (float)((u16S >> 10u) & 31u)) * (1.0f / 31.0f);
                    shCol = RageIecSrgbToLinear(shSrgb) * drynessS;
                    float3 spIn = (opMatId == 19u) ? t_RageSpecular[px].rrr : t_RageSpecular[px].rgb;
                    float3 x2S = saturate(spIn) * saturate(spIn);
                    float3 f0RawS = saturate(x2S * (2.0f - x2S));
                    float3 f0Sh = saturate(25.0f * f0RawS * shCol);
                    if ((u16S & 0x8000u) != 0u)
                    {
                        float desatS = (t_CloudShadowParams[507u].z > 0.5f) ? saturate(t_CloudShadowParams[507u].y) : 0.5f;
                        float lS = dot(f0Sh, float3(0.2125f, 0.7154f, 0.0721f));
                        f0Sh = lerp(f0Sh, lS.xxx, desatS);
                    }
                    float shW = drynessS;
                    if (opMatId == 19u)
                    {
                        float tS = saturate(33.333336f * max(shCol.r, max(shCol.g, shCol.b)));
                        shW *= tS * tS * (3.0f - 2.0f * tS);
                    }
                    anisoF0Boost = lerp(f0RawS, f0Sh, shW);
                    // Effective minor roughness from anisotropic GGX `alpha_minor = alpha * (1 - |aniso|)`
                    float e4gS = saturate(e4S.g);
                    uint qS = (uint)floor(e4gS * (255.0f / 128.0f) + (1.0f / 255.0f));
                    float a01S = saturate((e4gS - (float)qS * (128.0f / 255.0f)) * (255.0f / 127.0f));
                    float anisoAbs = abs(clamp(a01S * 2.0f - 1.0f, -0.95f, 0.95f) * drynessS);
                    float baseR = clamp(curNR.w, 0.045f, 1.0f);
                    anisoMinRough = clamp(sqrt(max(0.001f, baseR * baseR * (1.0f - anisoAbs))), 0.08f, baseR);
                }
                else if (opMatId == 20u)
                {
                    // BUG-60 cleanup (`95088e9d`): `matId 20` (`SHEEN_IRIDESCENCE`) derives sheen
                    // color from `sqrt(baseAlb) * Extra4.a * dryness` (NOT `Extra4.rgb` irid params!).
                    shCol = sqrt(saturate(t_RageAlbedo[px].rgb)) * saturate(e4S.a) * drynessS;
                }
                else
                {
                    shCol = saturate(e4S.rgb) * drynessS;
                }
                float maxSh = max(shCol.r, max(shCol.g, shCol.b));
                if ((maxSh > 0.01f || any(anisoF0Boost > 0.05f)) && (flags & 16u) == 0u)
                {
                    float shRough = clamp(saturate(1.0f - t_RageNormals[px].r), 0.12f, 1.0f);
                    Ray shCamRay = Bridge::computeCameraRay(px);
                    float shNoV = saturate(dot(curNR.xyz, -shCamRay.dir));
                    float shE = saturate(lerp(0.07f + 0.28f * shRough * shRough, 0.95f - 0.37f * shRough,
                        pow(max(1.0f - shNoV, 0.0f), lerp(4.5f, 1.8f, shRough))));
                    float3 shSpecAdd = shCol * shE;
                    float shBlend = saturate(max(maxSh * shE * 0.85f, (opMatId == 18u || opMatId == 19u) ? 0.65f : 0.0f));
                    float targetRough = min(shRough, anisoMinRough);
                    coatRoughOut = lerp(curNR.w, min(curNR.w, targetRough), shBlend);
                    u_RRNormalsAndRoughness[px] = float4(curNR.xyz, coatRoughOut);
                    sAlb = saturate(max(max(sAlb, anisoF0Boost), sAlb + shSpecAdd * (1.0f - sAlb)));
                    u_RRSpecAlbedo[px] = float4(sAlb, 1.0f);
                }
            }
            else
            {
                float4 g5 = t_RageWetness[px];
                float wetCoat = saturate((1.0f - g5.a) * (255.0f / 128.5f));
                if (wetCoat > 0.02f)
                {
                    float3 nWet = any(g5.rgb > 1e-4f) ? RageDecodeOct24(g5.rgb) : curNR.xyz;
                    float puddle = smoothstep(0.99f, 1.0f, pow(saturate(nWet.z), 10.0f) * wetCoat);
                    float rWet = clamp((wetCoat * wetCoat) * 0.14f * (1.0f - puddle), 0.032f, 1.0f);
                    wetCoatRaw = wetCoat;
                    wetPuddleMask = puddle;
                    wetCoatN = nWet;
                    coatWOut = wetCoat;
                    coatRoughOut = lerp(curNR.w, min(curNR.w, rWet), wetCoat);
                    coatF0Add = 0.02f * wetCoat;
                    specTraceN = lerp(curNR.xyz, nWet, wetCoat);
                }
            }
            if ((flags & 16u) == 0u)
            {
                // Exact `05a8a301` (`WETCOAT`) & `b2b24814` (`CLEARCOAT`): BentCones occlude the
                // rough substrate, NEVER the top smooth mirror water-film or car clearcoat!
                bcNormW = curNR.xyz;
                bcRough = curNR.w;
                bcCoatW = 0.0f;
            }
            if (coatWOut > 0.02f && (flags & 16u) == 0u)
            {
                // BUG-16 + BUG-64: Write smooth water/coat normal `specTraceN` + grazing Fresnel
                // `coatEnvBrdfOut` on `CLEARCOAT` (updating BOTH diffuse & specular DLSS-RR guides!).
                u_RRNormalsAndRoughness[px] = float4(specTraceN, coatRoughOut);
                if (isClearcoatMat)
                {
                    dAlb = max(dAlb * (1.0f - coatEnvBrdfOut), 0.0001f.xxx);
                    sAlb = saturate(sAlb * (1.0f - coatEnvBrdfOut) + coatEnvBrdfOut);
                    u_RRDiffuseAlbedo[px] = float4(dAlb, 1.0f);
                    u_RRSpecAlbedo[px] = float4(sAlb, 1.0f);
                }
                else
                {
                    sAlb = saturate(max(sAlb, sAlb * (1.0f - coatF0Add) + coatF0Add.xxx));
                    u_RRSpecAlbedo[px] = float4(sAlb, 1.0f);
                }
            }
            else if ((flags & 16u) == 0u && curNR.w < 0.045f)
            {
                // BUG-17(b) + BUG-21 + BUG-38: Under Arch 2A (`allow_psr = false`), DLSS-RR receives
                // only primary surface guides (no reflected-room PSR). Keeping `u_RRNormalsAndRoughness.w`
                // at `0.004f` disables DLSS-RR spatial denoising on 1-spp indoor mirror reflections
                // (leaving mottled noise inside `ch1-sarc0010` oval bathroom mirror!), while flooring
                // the DLSS-RR guide roughness to `0.045f` lets DLSS-RR denoise cleanly while keeping
                // the path tracer's `bsdf.roughness = 0.004f` mirror ray razor-sharp!
                u_RRNormalsAndRoughness[px] = float4(curNR.xyz, 0.045f);
            }
            // Exact retail GTA VI `CS_ScreenSpaceBentCones` (`fd6bee808eca9976` -> `*scene+0x10C0` `t67`)
            // cone-cone micro-crevice & POM specular/cavity occlusion (`1cd9bc63:004a30` / `d45b2b89:0055f0`):
            // BUG-33 + BUG-64: NEVER run screen-space `Stage3EvalBentConeSpecOcc` on Ped stencil pixels
            // OR `CLEARCOAT` mirror car panels (prevents dimming grazing clearcoat reflections along creases!).
            if (opMatId != 21u && opMatId != 22u && opMatId != 29u && !isClearcoatMat)
            {
                float specMul = 1.0f;
                uint bcW = 0u, bcH = 0u;
                t_RageBentCones.GetDimensions(bcW, bcH);
                uint stVal = t_RageStencil[px].g;
                Ray bcCamRay = Bridge::computeCameraRay(px);
                float dLum = dot(dAlb, float3(0.2125f, 0.7154f, 0.0721f));
                float sLum = dot(sAlb, float3(0.2125f, 0.7154f, 0.0721f));
                if (bcW > 1u && bcH > 1u && (stVal & 7u) != 6u && (stVal & 3u) != 1u)
                {
                    // BUG-33: Depth-gated edge-preserving directional `[0.25, 0.5, 0.25]` filter on
                    // `t_RageBentCones` cancels 2x2 blue-noise dither without bleeding background
                    // crevice vectors across foreground metallic silhouettes!
                    int2 bcDim = int2(int(bcW), int(bcH));
                    int2 bcMax = max(bcDim - int2(1, 1), int2(0, 0));
                    int2 bcPx = clamp(int2((float2(px) + 0.5f.xx) * g_Const.view.viewportSizeInv * float2(bcW, bcH)), int2(0, 0), bcMax);
                    int2 dMax = int2(int(g_Const.ptConsts.imageWidth) - 1, int(g_Const.ptConsts.imageHeight) - 1);
                    int2 ipx = clamp(int2(px), int2(0, 0), dMax);
                    float dTol = max(hwDepth * 0.015f, 1e-5f);
                    float3 bcC = t_RageBentCones[bcPx].rgb * 2.0f - 1.0f;
                    float3 bcL = (abs(abs(t_RageDepth[clamp(ipx + int2(-1, 0), int2(0, 0), dMax)]) - hwDepth) <= dTol)
                        ? (t_RageBentCones[clamp(bcPx + int2(-1, 0), int2(0, 0), bcMax)].rgb * 2.0f - 1.0f) : bcC;
                    float3 bcR = (abs(abs(t_RageDepth[clamp(ipx + int2( 1, 0), int2(0, 0), dMax)]) - hwDepth) <= dTol)
                        ? (t_RageBentCones[clamp(bcPx + int2( 1, 0), int2(0, 0), bcMax)].rgb * 2.0f - 1.0f) : bcC;
                    float3 bcU = (abs(abs(t_RageDepth[clamp(ipx + int2( 0,-1), int2(0, 0), dMax)]) - hwDepth) <= dTol)
                        ? (t_RageBentCones[clamp(bcPx + int2( 0,-1), int2(0, 0), bcMax)].rgb * 2.0f - 1.0f) : bcC;
                    float3 bcD = (abs(abs(t_RageDepth[clamp(ipx + int2( 0, 1), int2(0, 0), dMax)]) - hwDepth) <= dTol)
                        ? (t_RageBentCones[clamp(bcPx + int2( 0, 1), int2(0, 0), bcMax)].rgb * 2.0f - 1.0f) : bcC;
                    float gX = abs(length(bcR) - length(bcL));
                    float gY = abs(length(bcD) - length(bcU));
                    float3 B = (gX <= gY) ? (0.25f * (bcL + bcR) + 0.5f * bcC) : (0.25f * (bcU + bcD) + 0.5f * bcC);
                    float lenSq = dot(B, B);
                    if (lenSq > 1e-6f && lenSq < 0.999f)
                    {
                        float bcAo = saturate(sqrt(lenSq));
                        float bnLen2 = dot(bcNormW, bcNormW);
                        float3 N = (bnLen2 > 1e-6f) ? (bcNormW * rsqrt(bnLen2)) : float3(0.0f, 0.0f, 1.0f);
                        float3 R = reflect(bcCamRay.dir, N);
                        float specOcc = Stage3EvalBentConeSpecOcc(B, lenSq, bcAo, N, R, bcRough, t_CloudShadowParams[509]);

                        // Exact retail `1cd9bc63`/`d45b2b89` contract: `t_RageBentCones` modulates specular only.
                        float specShare = saturate(max(sLum / max(dLum + sLum, 1e-4f), bcCoatW * 0.55f));
                        specMul = lerp(1.0f, specOcc, specShare);
                        if ((flags & 16u) == 0u && specMul < 0.99f && sLum > 0.02f)
                        {
                            sAlb = max(sAlb * lerp(1.0f, specMul, 0.5f), float3(0.02f, 0.02f, 0.02f));
                            u_RRSpecAlbedo[px] = float4(sAlb, 1.0f);
                        }
                    }
                }
                // Note: recessed POM cavity occlusion (`relDepth > 0.0015 m`) is applied physically to
                // the submerged substrate inside `PathTracerSurfaceBridgeDonut.hlsli::loadSurface`,
                // keeping top puddle reflections 100% unoccluded and DLSS-RR albedo guides crisp!
                outCol *= specMul;
            }
            // Populate specular reflection hitT for glossy opaque pixels (`rough < 0.65`, matching
            // Stock `specular_motion.rs` `ROUGH_RANGE = [0.45, 0.65]`). Skipped in `Mode::Reference`.
            // Perf (zero visual change): keep 100% full-res traces on mirror-sharp surfaces
            // (`coatRoughOut < 0.12`, chrome/mirrors/puddles/car paint) and 2x2 quarter-rate traces
            // on medium-rough surfaces (`0.12..0.65`, where `V2FinalizeRrGuidesCS` already averages
            // all valid hits in a 5x5 neighborhood = 4-9 traced taps per pixel!), and skip FarTLAS
            // indoors (`stencil bit 3` set).
            if ((flags & 16u) == 0u)
            {
                // BUG-51: Trace 100% full-res `Stage3TraceSpecHitT` across the entire `r < 0.45f`
                // full-SpecMV band (eliminating 21.2% quarter-res glossy coverage holes on curved
                // cars, chrome, paint & semi-gloss interiors!), using 2x2 only in the `[0.45, 0.65]` fade band.
                bool needSpecHitT = (coatRoughOut < 0.45f)
                    || (coatRoughOut < 0.65f && ((px.x & 1u) == 0u) && ((px.y & 1u) == 0u));
                uint hitInst = 0xFFFFu;
                if (needSpecHitT)
                {
                    float3 sPosW;
                    float sDist;
                    float snLen2 = dot(specTraceN, specTraceN);
                    if (snLen2 > 1e-6f && Stage3ReconstructPosW(px, hwDepth, sPosW, sDist))
                    {
                        Ray sCamRay = Bridge::computeCameraRay(px);
                        bool sIndoorMlo = (t_CloudShadowParams[8].y > 0.5f)
                            && (((t_RageStencil[px].g >> 3u) & 1u) != 0u);
                        bool sHasFarTlas = ((flags & 8192u) != 0u) && !sIndoorMlo;
                        u_SpecularHitT[px] = Stage3TraceSpecHitT(
                            sPosW, specTraceN * rsqrt(snLen2), sDist, sCamRay.dir, sHasFarTlas, hitInst);
                    }
                    else
                    {
                        u_SpecularHitT[px] = 0.0f;
                    }
                }
                else
                {
                    u_SpecularHitT[px] = 0.0f;
                }
                u_SpecHitInst[px] = hitInst;
            }
        }
        if (matAuditHeatmap)
        {
            uint matFlags = RageDecodeMatFlags(opMatId);
            uint cov = RageMatCoverageStatus(opMatId, matFlags);
            float3 tint = (cov == 2u) ? float3(1.0f, 0.05f, 0.90f)
                        : ((cov == 1u) ? float3(0.95f, 0.85f, 0.10f) : float3(0.10f, 0.75f, 0.20f));
            float lum = max(dot(outCol, float3(0.2126f, 0.7152f, 0.0722f)), 0.05f);
            outCol = lerp(outCol * 0.35f, tint * clamp(lum * 1.4f, 0.4f, 2.5f), 0.68f);
        }
    }
    else
    {
        if ((flags & 16u) == 0u)
            u_SpecHitInst[px] = 0xFFFFu;
        // Distant opaque surface beyond ~220 m Near TLAS (`hwDepth > 0 && ptDepth == 0`):
        // shade un-fogged direct sun with real Near+Far TLAS shadow trace (`FarSceneBVH`) +
        // live cloud shadow + 128 distant LOD lights (`t_CloudShadowParams[9..]`) + exact `s48`
        // sky scale + energy-conserving mip-5 HDR sky IBL + clearcoat/wetcoat + emissive.
        // GTA VI Stage 4+ (`57724872`) applies exact live volumetric aerial perspective natively!
        Ray camRay = Bridge::computeCameraRay(px);
        float4 extra3 = t_RageExtra3[px];
        RageDecodedMaterial mat = RageDecodeGBufferMaterial(
            t_RageAlbedo[px],
            t_RageNormals[px],
            t_RageSpecular[px],
            extra3,
            t_RageExtra4[px],
            -camRay.dir,
            t_RageWetness[px]);
        dAlb = max(mat.diffuse * (1.0f - mat.metallic), 0.0001f.xxx);
        sAlb = mat.specularF0;

        float3 distPosW = float3(0.0f, 0.0f, 0.0f);
        float distLen = 0.0f;
        bool hasPos = Stage3ReconstructPosW(px, hwDepth, distPosW, distLen);
        float3 N = mat.normalW;
        float3 V = -camRay.dir;
        float nDotV = max(dot(N, V), 1e-4f);
        bool hasFarTlas = (flags & 8192u) != 0u;

        // Exact retail `s48[+0x71C/+0x720/+0x728]` sky distance & global scale (`NON_PATH_TRACING_PASS`
        // bypasses `RageEffectiveEnvMapParams`, so apply it here for 1:1 parity across the 220 m seam).
        float nearScale = t_CloudShadowParams[6].w;
        float skyGlobalScale = t_CloudShadowParams[7].w;
        float fadeDist = t_CloudShadowParams[8].x;
        float distT = (fadeDist > 1e-3f) ? saturate(distLen / fadeDist) : 1.0f;
        float s48Scale = lerp(nearScale, 1.0f, distT) * max(skyGlobalScale, 0.0f);

        // Optional Clearcoat / Wetcoat parity on distant wet roads, roofs, and cars.
        float coatW = 0.0f;
        float coatRough = mat.roughness;
        float coatF0 = 0.04f;
        float3 coatN = N;
        if (mat.darnerMatClass == DARNER_BSDF_CLASS_CLEARCOAT && mat.darnerAux > 0.02f)
        {
            uint cp6 = (uint)round(saturate(mat.darnerParam6) * 63.0f);
            coatW = mat.darnerAux;
            float uR = (float)(cp6 & 31u) * (1.0f / 31.0f);
            coatRough = max(uR * uR, 0.015f);
            coatF0 = ((cp6 & 32u) != 0u) ? 0.08f : 0.04f;
            coatN = mat.hairHeadNormalW;
        }
        else if (mat.darnerMatClass == DARNER_BSDF_CLASS_WETCOAT && mat.darnerAux > 0.02f)
        {
            coatW = mat.darnerAux;
            coatRough = clamp(mat.darnerParam6, 0.045f, 1.0f);
            coatF0 = 0.02f;
            float4 g5w = t_RageWetness[px];
            coatN = any(g5w.rgb > 1e-4f) ? RageDecodeOct24(g5w.rgb) : N;
        }

        float3 sunDir = t_CloudShadowParams[4].xyz;
        float3 sunIrr = t_CloudShadowParams[5].xyz;
        float sunLen2 = dot(sunDir, sunDir);
        // BUG-10 defense-in-depth: if a near (<40m) MLO interior pixel misses the TLAS
        // (`hwDepth > 0 && ptDepth == 0`), never blast it with unblocked outdoor sun & sky!
        bool nearMloMiss = hasPos && (distLen < 40.0f) && (
            (t_CloudShadowParams[8].y > 0.5f && (((t_RageStencil[px].g >> 3u) & 1u) != 0u)) ||
            (t_CloudShadowParams[8].z > 0.5f && t_RageInteriorMask[px].x > 0.5f));
        float3 direct = float3(0.0f, 0.0f, 0.0f);
        if (hasPos && !nearMloMiss && sunLen2 > 0.25f && any(sunIrr > 0.0f))
        {
            sunDir *= rsqrt(sunLen2);
            float rawNoL = dot(N, sunDir);
            float nDotL = saturate(rawNoL);
            float sunMinT = (distLen < 40.0f && mat.matId == 5u) ? 0.15f : 0.04f;
            bool distIsFol = (mat.matId == 5u);
            if (nDotL > 0.0f)
            {
                float cs = RageEvalCloudShadow(distPosW);
                if (cs > 0.001f && Stage3TraceSunVisibility(distPosW, N, distLen, sunDir, hasFarTlas, sunMinT, distIsFol))
                {
                    // BUG-31: Apply exact retail `a9a0b814cd938ec0` `frontDiffScale` on front-lit
                    // distant `matId == 5` mangrove/palm canopies (previously 2.5x too bright!).
                    float3 distDiffAlb = dAlb;
                    if (mat.darnerMatClass == DARNER_BSDF_CLASS_SHEEN && mat.darnerAux > 0.004f)
                        distDiffAlb *= (1.0f - 0.6f * saturate(2.0f * mat.darnerAux));
                    float3 brdf = Stage3EvalDirectBRDF(distDiffAlb, sAlb, mat.roughness, N, V, sunDir);
                    if (coatW > 0.02f)
                    {
                        float cNoL = saturate(dot(coatN, sunDir));
                        if (cNoL > 0.0f)
                        {
                            float3 cBrdf = Stage3EvalDirectBRDF(0.0f.xxx, coatF0.xxx, coatRough, coatN, V, sunDir);
                            float fc = 1.0f - max(dot(coatN, V), 0.0f);
                            float fc2 = fc * fc;
                            float coatF = coatF0 + (1.0f - coatF0) * (fc2 * fc2 * fc);
                            brdf = brdf * (1.0f - coatF * coatW) + cBrdf * (coatW * (cNoL / max(nDotL, 1e-4f)));
                        }
                    }
                    direct = brdf * sunIrr * (nDotL * cs);
                    // BUG-54: Distant traffic sign retroreflection & `matId 25` rainbow diffraction on Direct Sun!
                    if (mat.darnerMatClass == DARNER_BSDF_CLASS_HAZE && mat.darnerAux > 0.004f)
                    {
                        uint rp6 = (uint)round(saturate(mat.darnerParam6) * 63.0f);
                        if ((rp6 & 48u) == 32u)
                            direct += Stage3EvalRetroAndDiffraction(N, V, sunDir, dAlb, sAlb, mat.darnerAux, rp6 == 40u, mat.transmissionColor.x) * (sunIrr * cs);
                    }
                }
            }
            else if (mat.darnerMatClass == DARNER_BSDF_CLASS_SHEEN && mat.darnerAux > 0.004f)
            {
                // BUG-31: Exact retail `a9a0b814cd938ec0` backlit Burley + Henyey-Greenstein sun
                // transmission on distant `matId == 5` foliage (`dAlb` is unscaled — removed obsolete
                // `2.5x invFrontScale` that blew out distant coastal islands!).
                float cs = RageEvalCloudShadow(distPosW);
                if (cs > 0.001f && Stage3TraceSunVisibility(distPosW, -N, distLen, sunDir, hasFarTlas, sunMinT, distIsFol))
                {
                    float tr = mat.darnerAux;
                    float tr2 = saturate(2.0f * tr);
                    float u = exp2((0.09137069f * tr2 * tr2 - 0.09617967f) / max(1e-4f, 0.2f * tr));
                    float burleyT = 0.25f * u * (u * u + 3.0f);
                    float gNorm = saturate(2.0f * (tr - 0.5f));
                    float g = 0.9f * gNorm;
                    float vDotL = dot(V, sunDir);
                    float hgBase = max(1e-5f, 1.0f + g * g + 2.0f * g * vDotL);
                    float phaseHG = (1.0f - 0.8283802f * gNorm) * (2.0f + (1.0f - g * g) / (hgBase * sqrt(hgBase)));
                    float omV = 1.0f - nDotV;
                    float omV2 = omV * omV;
                    float v65 = 0.5f * (1.0f - 0.5f * (omV2 * omV2 * omV));
                    direct = dAlb * (burleyT * 0.318309886f * phaseHG * v65 * (-rawNoL) * cs) * sunIrr;
                }
            }
        }

        // Distant LOD lights (`t_CloudShadowParams[9..]`, up to 128) + far >100m GPU local lights
        // (`t_LiveReflLights[1409..]`, up to 64, 100% Frame-N zero readback) so night skylines,
        // harbor piers, bridges, and distant highways light up identically across the 220 m boundary!
        if (hasPos)
        {
            uint lodDistCount = min(asuint(t_CloudShadowParams[8].w), 128u);
            uint gpuDistCount = min(asuint(t_LiveReflLights[0].z), 64u);
            uint distLightCount = lodDistCount + gpuDistCount;
            [loop]
            for (uint li = 0u; li < distLightCount; ++li)
            {
                float4 lw0, lw1, lw2;
                if (li < lodDistCount)
                {
                    uint base = 9u + li * 3u;
                    lw0 = t_CloudShadowParams[base + 0u]; // xyz = posRel, w = invRmaxSq
                    lw1 = t_CloudShadowParams[base + 1u]; // rgb = colIntPreExp, w = cosOuter
                    lw2 = t_CloudShadowParams[base + 2u]; // xyz = dir (0=point), w = invConeDelta
                }
                else
                {
                    uint base = 1409u + (li - lodDistCount) * 3u;
                    lw0 = t_LiveReflLights[base + 0u];
                    lw1 = t_LiveReflLights[base + 1u];
                    lw2 = t_LiveReflLights[base + 2u];
                }
                float3 toL = lw0.xyz - distPosW;
                float dist2 = dot(toL, toL);
                float x = dist2 * lw0.w;
                if (x >= 1.0f || !(dist2 > 1e-4f))
                    continue;
                float invDist = rsqrt(dist2);
                float3 L = toL * invDist;
                float nDotL = saturate(dot(N, L));
                if (nDotL <= 0.0f)
                    continue;
                float coneAtten = 1.0f;
                if (any(lw2.xyz != 0.0f))
                {
                    float cosTheta = dot(-L, lw2.xyz);
                    float tCone = saturate((cosTheta - lw1.w) * lw2.w);
                    coneAtten = tCone * tCone * (3.0f - 2.0f * tCone);
                    if (coneAtten <= 0.0f)
                        continue;
                }
                float w = 1.0f - x * x;
                float atten = (w * w * coneAtten) / max(dist2, 0.04f);
                direct += Stage3EvalDirectBRDF(dAlb, sAlb, mat.roughness, N, V, L) * lw1.rgb * (nDotL * atten);
                if (mat.darnerMatClass == DARNER_BSDF_CLASS_HAZE && mat.darnerAux > 0.004f)
                {
                    uint rp6 = (uint)round(saturate(mat.darnerParam6) * 63.0f);
                    if ((rp6 & 48u) == 32u)
                        direct += Stage3EvalRetroAndDiffraction(N, V, L, dAlb, sAlb, mat.darnerAux, rp6 == 40u, mat.transmissionColor.x) * (lw1.rgb * atten);
                }
            }
        }

        float3 skyDiff = float3(0.0f, 0.0f, 0.0f);
        float3 skySpec = float3(0.0f, 0.0f, 0.0f);
        if (Bridge::HasEnvMap())
        {
            EnvMap env = Bridge::CreateEnvMap();
            float3 envBrdf = Stage3EnvBRDFApprox2(sAlb, mat.roughness, nDotV);
            float3 hemiDir = normalize(float3(N.xy * 0.65f, max(N.z, 0.15f)));
            float3 zenSky = env.Eval(float3(0.0f, 0.0f, 1.0f), 5.0f);
            float3 dirSky = env.Eval(hemiDir, 5.0f);
            float zenL = max(dot(zenSky, float3(0.2126f, 0.7152f, 0.0722f)), 0.01f);
            float dirL = dot(dirSky, float3(0.2126f, 0.7152f, 0.0722f));
            if (dirL > zenL * 2.5f)
                dirSky *= (zenL * 2.5f) / dirL;
            float3 hemiSky = lerp(zenSky, dirSky, 0.55f);
            float hemiVis = saturate(0.5f + 0.5f * N.z);
            float distBentVis = hasPos
                ? RageEvalBentConeDiffuseMicroVis(px, N, mat.matId, mat.darnerAux, distLen)
                : 1.0f;
            float mloSkyAtten = nearMloMiss ? 0.04f : 1.0f;
            // BUG-52: Match `StandardBSDF.hlsli` energy conservation (`frontDiffScale`) on distant
            // `matId == 5` foliage sky IBL so far tree crowns match near canopies across the 220 m seam!
            float distSkyFrontScale = 1.0f;
            if (mat.darnerMatClass == DARNER_BSDF_CLASS_SHEEN && mat.darnerAux > 0.004f)
            {
                float tr2 = saturate(2.0f * mat.darnerAux);
                float uI = exp2((0.09137069f * tr2 * tr2 - 0.09617967f) / max(1e-4f, 0.2f * mat.darnerAux));
                float bTI = 0.25f * uI * (uI * uI + 3.0f);
                distSkyFrontScale = 1.0f - min(bTI * 0.55f, 0.42f);
            }
            skyDiff = (1.0f - envBrdf) * hemiSky * dAlb * (hemiVis * distBentVis * distSkyFrontScale * s48Scale * mloSkyAtten);
            float3 reflDir = reflect(camRay.dir, N);
            if (reflDir.z < 0.02f)
                reflDir = normalize(float3(reflDir.xy, 0.02f));
            skySpec = env.Eval(reflDir, clamp(mat.roughness * 5.0f, 0.0f, 5.0f)) * envBrdf * (s48Scale * mloSkyAtten);
            if (coatW > 0.02f)
            {
                float cNoV = max(dot(coatN, V), 1e-4f);
                float3 coatEnvBrdf = Stage3EnvBRDFApprox2(coatF0.xxx, coatRough, cNoV) * coatW;
                float3 cRefl = reflect(camRay.dir, coatN);
                if (cRefl.z < 0.02f)
                    cRefl = normalize(float3(cRefl.xy, 0.02f));
                float3 coatSky = env.Eval(cRefl, clamp(coatRough * 5.0f, 0.0f, 5.0f)) * coatEnvBrdf * s48Scale;
                skyDiff *= (1.0f - coatEnvBrdf);
                skySpec = skySpec * (1.0f - coatEnvBrdf) + coatSky;
            }
        }
        outCol = direct + skyDiff + skySpec + mat.emissive;
        if (!all(isfinite(outCol)))
            outCol = float3(0.0f, 0.0f, 0.0f);
        outCol = clamp(outCol, 0.0f.xxx, clampLimit.xxx);

        // Populate DLSS-RR guides for distant opaque pixels (with clearcoat/wetcoat guide parity).
        float rrRough = (coatW > 0.02f) ? lerp(mat.roughness, min(mat.roughness, coatRough), coatW) : mat.roughness;
        if (coatW > 0.02f)
        {
            float cAdd = coatF0 * coatW;
            sAlb = saturate(max(sAlb, sAlb * (1.0f - cAdd) + cAdd.xxx));
        }
        u_OutputColor[px] = float4(outCol, 1.0f);
        u_Depth[px] = hwDepth;
        u_RRDiffuseAlbedo[px] = float4(dAlb, 1.0f);
        u_RRSpecAlbedo[px] = float4(sAlb, 1.0f);
        u_RRNormalsAndRoughness[px] = float4(mat.normalW, rrRough);
        u_RRSpecMotionVectors[px] = Bridge::computeMotionVector(distPosW, distPosW).xy;
        u_SpecularHitT[px] = 0.0f;
        u_RRSssGuide[px] = 0.0f;
    }
    }

    // Exact 0-frame GPU lockstep with GTA VI's live Frame-N `g_LuxCompressionInfo[0].x` (`t64`):
    // CPU readback `RING_INV_PRE_EXP` lags by 2-3 frames during rapid dark<->bright camera turns,
    // causing `1.46x` positive-feedback exposure overshoots; rescaling by `cpuInvPreExp / liveInvPreExp`
    // matches `ComputeSceneHistogramCS` & tonemapper with 0 frames of lag!
    if (validOpaque)
    {
        float cpuInvPreExp = asfloat(g_MiniConst.params.x);
        if (isfinite(cpuInvPreExp) && cpuInvPreExp > 1e-4f)
        {
            uint liveInvBytes = 0u;
            t_LiveInvPreExp.GetDimensions(liveInvBytes);
            if (liveInvBytes >= 4u)
            {
                float liveInvPreExp = asfloat(t_LiveInvPreExp.Load(0u));
                if (isfinite(liveInvPreExp) && liveInvPreExp > 1e-4f)
                {
                    float expSyncRatio = clamp(cpuInvPreExp / liveInvPreExp, 1e-4f, 64.0f);
                    float clampK = g_Const.ptConsts.DLSSRRBrightnessClampK;
                    outCol = clamp(outCol * expSyncRatio, 0.0f.xxx, clampK.xxx);
                    u_OutputColor[px] = float4(outCol, 1.0f);
                }
            }
        }
    }

    // Retail `TL_PS_PBR_MATERIAL_*` writes pre-exposed HDR radiance in `.rgb` and albedo-free
    // luminance in `.a` so GTA VI's native `ComputeSceneHistogramCS` + `00fae014` auto-exposure
    // meters exact scene irradiance across Stages 3-9!
    // Average `albedoFreeLum` across the 8x8 threadgroup tile (unbiased mean of all opaque pixels)
    // so 25%-50% subsampling holes (`Balanced`/`UltraPerf`) and 1-spp dark-hair Monte Carlo zeros
    // never flood Histogram Bin 0 (`0.0f`) and trigger +5x auto-exposure surges during camera motion!
    float albedoFreeLum = 0.0f;
    if (validOpaque)
    {
        float rgbLum = dot(outCol, float3(0.2125f, 0.7154f, 0.0721f));
        // Exact retail `TL_PS_PBR_MATERIAL_STANDARD` (`1cd9bc634417a981:0x4dbc-0x4ec8`):
        // `primary_color.a = dot(L_spec + s0 * E_diff, luma)` where `s0 = CBV[*scene+0x1640][+0x40]`
        // (`t_CloudShadowParams[510].z`). Replacing `dAlb` with retail reference reflectance `s0`
        // (with NO `rgbLum` floor clamp) keeps opaque vs sky (`1.0x`) contrast identical to Stock
        // across both `ComputeSceneHistogramCS` and `LuminanceMinMaxDownsampleInitCS` (`DarkEdges`).
        float s0 = t_CloudShadowParams[510].z;
        if (!isfinite(s0) || !(s0 > 1e-3f) || s0 > 4.0f)
            s0 = 0.18f;
        float diffAlbLum = max(dot(dAlb, float3(0.2125f, 0.7154f, 0.0721f)), 0.0f);
        float specAlbLum = max(dot(sAlb, float3(0.2125f, 0.7154f, 0.0721f)), 0.0f);
        float effAlb = clamp(diffAlbLum + specAlbLum, 0.09f, 1.0f);
        float s0Eff = s0 * saturate(diffAlbLum * 50.0f);
        float targetAlb = specAlbLum + s0Eff;
        albedoFreeLum = (rgbLum > 1e-5f)
            ? clamp(rgbLum * (targetAlb / effAlb), 0.0f, min(rgbLum * 8.0f, 65000.0f))
            : 0.0f;
    }
    gs_Stage3LumSum[groupIndex] = validOpaque ? clamp(albedoFreeLum, 0.0f, 65000.0f) : 0.0f;
    gs_Stage3LumCnt[groupIndex] = validOpaque ? 1.0f : 0.0f;
    GroupMemoryBarrierWithGroupSync();

    [unroll]
    for (uint stride = 32u; stride > 0u; stride >>= 1u)
    {
        if (groupIndex < stride)
        {
            gs_Stage3LumSum[groupIndex] += gs_Stage3LumSum[groupIndex + stride];
            gs_Stage3LumCnt[groupIndex] += gs_Stage3LumCnt[groupIndex + stride];
        }
        GroupMemoryBarrierWithGroupSync();
    }

    if (validOpaque)
    {
        float tileLum = (gs_Stage3LumCnt[0] > 0.0f)
            ? (gs_Stage3LumSum[0] / gs_Stage3LumCnt[0])
            : albedoFreeLum;
        u_NativeHdrSync[px] = float4(outCol, clamp(tileLum, 0.0f, 65000.0f));
    }
}

// RTXPT v2 Native Path-Traced Ocean Water Reflection Pass (`V2WaterRefl.hlsl`).
// Runs directly in place of GTA VI's retired RAGE water reflection pipeline (`049459e0c78e0d50`,
// `11276d0c8bbe180a`, `6d7fe7745ab9c6d8`, `441c0b3940ddfa2d`), writing unweighted GGX VNDF
// path-traced reflection radiance `L_i(R)` in GTA VI's exact `R32_UINT` RGB9E5 format straight
// into `441c0b3940ddfa2d`'s reflection output (`u_WaterReflRgb9e5`) plus hit distance into
// `u_WaterHitTOut` for DLSS-RR specular motion vectors.
//
// GTA VI's own native water composite pixel shader then composites `u_WaterReflRgb9e5` with its
// exact dielectric Fresnel, multi-scattering grazing fade, foam masking, aerial perspective /
// horizon fog, underwater refraction, caustics, and transparent boats/glass over water.

#define NON_PATH_TRACING_PASS 1
#include "Bindings/ShaderResourceBindings.hlsli"
#include "PathTracerBridgeDonut.hlsli"
#include "RageMaterial.hlsli"

inline float WaterHash01(uint2 px, uint salt)
{
    uint h = px.x * 1973u + px.y * 9277u + salt * 26699u;
    h = (h ^ (h >> 16u)) * 0x45d9f3bu;
    h = (h ^ (h >> 16u)) * 0x45d9f3bu;
    h = h ^ (h >> 16u);
    return (float)(h & 0x00FFFFFFu) * (1.0f / 16777216.0f);
}

// Reconstruct camera-relative 3D water surface position from reverse-Z `t_RageWaterDepth`.
inline bool ReconstructWaterPosW(uint2 px, float waterDepth, out float3 outPosW, out float outDist)
{
    outPosW = float3(0.0f, 0.0f, 0.0f);
    outDist = 0.0f;
    if (!(waterDepth > 0.0f) || !isfinite(waterDepth))
        return false;
    float2 jit = g_Const.ptConsts.camera.Jitter;
    float2 uv = (float2(px) + 0.5f.xx + float2(-jit.x, jit.y)) * g_Const.view.viewportSizeInv;
    float4 clip = float4(uv.x * 2.0f - 1.0f, 1.0f - uv.y * 2.0f, waterDepth, 1.0f);
    float4 world = mul(clip, g_Const.view.matClipToWorldNoOffset);
    if (abs(world.w) < 1e-6f)
        return false;
    outPosW = world.xyz / world.w;
    outDist = length(outPosW - g_Const.ptConsts.camera.PosW);
    return all(isfinite(outPosW)) && isfinite(outDist) && outDist > 1e-3f;
}

// Exact GTA VI `CS_RayPrePass_Water` (`049459e0c78e0d50`, lines 472-750) isotropic Beckmann NDF
// half-vector sampling (`tan^2(theta) = -alpha^2 * ln(1 - u1 * (1 - lobeBias))`), symmetric around
// `waveN` with up to 4 retries when `dot(R, waveN) <= 0`.
// Unlike Heitz GGX VNDF — which strongly tilts visible microfacets toward the camera at grazing
// ocean angles (pushing `R.z` from 0.05 up to 0.25+ into the deep blue zenith and flying over
// low coastal islands) — GTA VI's water composite (`EnvBRDFApprox2`) expects unweighted radiance
// sampled symmetrically around `waveN` so grazing reflections stay anchored on the horizon,
// clouds, and coastal geometry.
inline float3 SampleRageWaterBeckmann(float3 waveN, float3 T, float3 B, float alpha, float2 u)
{
    const float lobeBias = 0.10f; // Matches GTA VI `CS_RayPrePass_Water` lobe trim (`1 - bias = 0.90`)
    float a2 = max(alpha * alpha, 1e-6f);
    float oneMinusU = max(1.0f - saturate(u.x) * (1.0f - lobeBias), 1e-5f);
    float cos2Theta = saturate(1.0f / (1.0f - a2 * log(oneMinusU)));
    float cosTheta = sqrt(cos2Theta);
    float sinTheta = sqrt(max(0.0f, 1.0f - cos2Theta));
    float phi = 6.28318530718f * u.y;
    return normalize(T * (sinTheta * cos(phi)) + B * (sinTheta * sin(phi)) + waveN * cosTheta);
}

// Bit-exact GTA VI RGB9E5 encoder matching `darner-shader/src/emit/lower/reflection_color.rs`.
inline uint EncodeRageRgb9e5(float3 rgb)
{
    if (!all(isfinite(rgb)))
        return 0u;
    rgb = clamp(rgb, 0.0f.xxx, 65408.0f.xxx);
    float top = max(rgb.r, max(rgb.g, rgb.b));
    if (top <= 0.0f)
        return 0u;
    uint expBits = asuint(top) >> 23u;
    int e = (expBits < 111u) ? 0 : (int)(expBits - 111u);
    float scale = asfloat((uint)(151 - e) << 23u);
    if (top * scale >= 511.5f)
    {
        e = min(e + 1, 31);
        scale = asfloat((uint)(151 - e) << 23u);
    }
    uint3 m = min((uint3)(rgb * scale + 0.5f.xxx), uint3(511u, 511u, 511u));
    return m.r | (m.g << 9u) | (m.b << 18u) | ((uint)e << 27u);
}

// Fast exact GTA VI sun shadow visibility ray (`0xF5` = `0xE5 | 0x10`, exact `site0_commits` shadow cards + DXR 1.2 OMM).
inline bool WaterTraceSunVisibility(float3 origin, float3 sunDir)
{
    RayDesc sray;
    sray.Origin = origin;
    sray.Direction = sunDir;
    sray.TMin = 0.02f;
    sray.TMax = 5000.0f;
#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> sq;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH> sq;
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
    return sq.CommittedStatus() != COMMITTED_TRIANGLE_HIT;
}

inline void TraceWaterRadianceSample(
    float3 waterPosW,
    float3 waveN,
    float3 V,
    float rough,
    float2 u2,
    float3 sunDir,
    float3 sunIrradPreExp,
    bool sunValid,
    out float3 outRadiance,
    out float outHitT)
{
    float alpha = max(rough * rough, 0.001f);
    // At grazing ocean angles (`nDotV < 0.25`, distant water looking toward the horizon), isotropic
    // Beckmann scatters a large fraction of rays far above the horizon into empty sky; tighten the
    // grazing microfacet lobe so horizon landmarks (blimp + cloud halo, beacons, islands) reflect
    // cleanly along the animated macroscopic wave normals `waveN`, matching GTA VI's water resolve.
    float grazing = saturate(dot(waveN, V) * 4.0f);
    float effAlpha = alpha * lerp(0.18f, 1.0f, grazing);

    float3 upRef = (abs(waveN.z) < 0.99f) ? float3(0.0f, 0.0f, 1.0f) : float3(1.0f, 0.0f, 0.0f);
    float3 T = normalize(cross(upRef, waveN));
    float3 B = cross(waveN, T);

    // Match `CS_RayPrePass_Water` (`049459e0c78e0d50:673-750`): up to 4 retries if reflected ray dips
    // below the macroscopic wave surface (`dot(R, waveN) <= 0`), falling back to mirror reflection.
    float3 R = reflect(-V, waveN);
    [unroll]
    for (uint attempt = 0u; attempt < 4u; ++attempt)
    {
        float2 ui = frac(u2 + float2(float(attempt) * 0.75487766f, float(attempt) * 0.56984029f));
        float3 H = SampleRageWaterBeckmann(waveN, T, B, effAlpha, ui);
        float3 candR = reflect(-V, H);
        if (dot(candR, waveN) > 0.0f)
        {
            R = candR;
            break;
        }
    }

    // Grazing wave facets tilted away from the viewer gently attenuate instead of shooting below horizon.
    float rawRz = R.z;
    float waveVis = 1.0f;
    if (R.z < 0.005f)
    {
        waveVis = saturate((rawRz + 0.10f) / 0.105f);
        R = normalize(float3(R.xy, 0.005f));
    }

    RayDesc ray;
    ray.Origin = waterPosW + float3(0.0f, 0.0f, 0.03f) + waveN * 0.02f;
    ray.Direction = R;
    ray.TMin = 0.05f;
    ray.TMax = 1000.0f;

#if DARNER_DXR12_OMM
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES, RAYQUERY_FLAG_ALLOW_OPACITY_MICROMAPS> rq;
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> rq;
#endif
    rq.TraceRayInline(SceneBVH, RAY_FLAG_NONE, 0xDFu, ray);
    while (rq.Proceed())
    {
        if (rq.CandidateType() == CANDIDATE_NON_OPAQUE_TRIANGLE)
        {
            [branch] if (RageAlphaTest(
                rq.CandidateInstanceID(),
                rq.CandidateInstanceContributionToHitGroupIndex(),
                rq.CandidateGeometryIndex(),
                rq.CandidatePrimitiveIndex(),
                rq.CandidateTriangleBarycentrics(),
                0.25f,
                false))
            {
                rq.CommitNonOpaqueTriangleHit();
            }
        }
    }

    EnvMap env = Bridge::CreateEnvMap();
    float3 reflRad = float3(0.0f, 0.0f, 0.0f);

    if (rq.CommittedStatus() == COMMITTED_TRIANGLE_HIT)
    {
        outHitT = rq.CommittedRayT();
        float3 hitPos = ray.Origin + R * outHitT;
        uint instIdx = rq.CommittedInstanceIndex();
        uint instContrib = rq.CommittedInstanceContributionToHitGroupIndex();
        uint geomIdx = rq.CommittedGeometryIndex();
        uint primIdx = rq.CommittedPrimitiveIndex();
        float2 bary = rq.CommittedTriangleBarycentrics();
        float3x4 objToW = rq.CommittedObjectToWorld3x4();

        float3 triW0 = hitPos, triW1 = hitPos, triW2 = hitPos;
        float3 faceN = -R;
        bool hasTriVerts = RageLoadTriangleVerticesW(instIdx, geomIdx, primIdx, objToW, triW0, triW1, triW2, faceN);
        if (hasTriVerts)
        {
            if (dot(faceN, -R) < 0.0f)
                faceN = -faceN;
        }

        uint routeIdx = RageRouteIndex(instContrib, geomIdx);
        float waterMip = clamp(log2(max(outHitT * 0.25f, 1.0f)), 1.0f, 6.0f);
        RageDecodedMaterial secMat;
        bool sampledTex = false;
        uint rejectMask = 0u;
        RageDecodeSecondarySurface(
            instIdx,
            geomIdx,
            primIdx,
            bary,
            objToW,
            R,
            hasTriVerts,
            triW0,
            triW1,
            triW2,
            faceN,
            routeIdx,
            waterMip,
            false,
            secMat,
            sampledTex,
            rejectMask);
        float3 albedo = secMat.diffuse;
        float3 shadeN = secMat.normalW;
        reflRad += secMat.emissive;

        // Shade reflected geometry with physically normalized sky hemisphere + canopy AO,
        // shadowed direct sun, and active local + distant LOD lights.
        if (Bridge::HasEnvMap())
        {
            float3 zenSky = env.Eval(float3(0.0f, 0.0f, 1.0f), 0.0f);
            float3 dirSky = env.Eval(normalize(shadeN + float3(0.0f, 0.0f, 0.75f)), 0.0f);
            float zenL = max(dot(zenSky, float3(0.2126f, 0.7152f, 0.0722f)), 0.01f);
            float dirL = dot(dirSky, float3(0.2126f, 0.7152f, 0.0722f));
            if (dirL > zenL * 2.5f)
                dirSky *= (zenL * 2.5f) / dirL;
            float hemiVis = saturate(0.5f + 0.5f * shadeN.z);
            float canopyAo = (secMat.translucency > 0.05f) ? 0.42f : 0.70f;
            reflRad += albedo * lerp(zenSky, dirSky, 0.25f) * (hemiVis * canopyAo);
        }
        if (sunValid)
        {
            float sunNoL = saturate(dot(shadeN, sunDir));
            if (sunNoL > 0.0f)
            {
                float cloudTrans = RageEvalCloudShadow(hitPos);
                if (cloudTrans > 0.001f && WaterTraceSunVisibility(hitPos + faceN * 0.02f, sunDir))
                {
                    reflRad += (albedo * 0.318309886f) * (sunNoL * cloudTrans) * sunIrradPreExp;
                }
            }
        }
        // Active local (512B) + distant LOD (92B) lights packed in `t_CloudShadowParams[7..]` (3 float4/light).
        uint waterLightCount = min(asuint(t_CloudShadowParams[6].x), 128u);
        [loop]
        for (uint li = 0u; li < waterLightCount; ++li)
        {
            uint base = 7u + li * 3u;
            float4 lw0 = t_CloudShadowParams[base + 0u]; // xyz = posRel, w = invRmaxSq
            float3 toL = lw0.xyz - hitPos;
            float dist2 = dot(toL, toL);
            float x = dist2 * lw0.w;
            if (x >= 1.0f || !(dist2 > 1e-4f))
                continue;
            float invDist = rsqrt(dist2);
            float3 L = toL * invDist;
            float NoL = saturate(dot(shadeN, L));
            if (NoL <= 0.0f)
                continue;
            float4 lw1 = t_CloudShadowParams[base + 1u]; // rgb = colorIntPreExp, w = cosOuter
            float4 lw2 = t_CloudShadowParams[base + 2u]; // xyz = dir (0 = point), w = invConeDelta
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
            reflRad += (albedo * 0.318309886f) * (NoL * atten) * lw1.rgb;
        }
    }
    else
    {
        outHitT = 65504.0f;
        float3 skyRad = float3(0.0f, 0.0f, 0.0f);
        if (Bridge::HasEnvMap())
        {
            float envMip = clamp(rough * 2.5f, 0.0f, 3.0f);
            skyRad = env.Eval(R, envMip);
        }
        reflRad = skyRad;

        // Clean far-world miss fallback (> 256 m Near TLAS): catches distant landmarks beyond
        // SceneBVH (e.g. the 3.2 km illuminated blimp + volumetric cloud halo in `night-deck`,
        // distant coastal islands, skyline lights, and 4K volumetric clouds) using the previous
        // frame's post-volumetric HDR radiance (`t_RageStockColor`, rescaled by `farExpRatio`) +
        // current reverse-Z depth (`t_RageDepth`), with strict reverse-Z depth-ratio validation
        // and water-pixel rejection so foreground rails and water never self-reflect.
        bool hasFarSsr = (t_CloudShadowParams[6].y > 0.5f) && (t_CloudShadowParams[6].z > 0.5f);
        float farExpRatio = t_CloudShadowParams[6].w;
        if (!isfinite(farExpRatio) || farExpRatio <= 0.0f)
            farExpRatio = 1.0f;
        if (hasFarSsr)
        {
            const uint kSteps = 28u;
            float prevT = 35.0f;
            bool foundFar = false;
            float2 hitUv = float2(0.0f, 0.0f);
            float hitT = 65504.0f;
            const int2 maxPx = int2(int(g_Const.ptConsts.imageWidth) - 1, int(g_Const.ptConsts.imageHeight) - 1);
            // Pre-project ray origin & direction once into clip space so every SSR step and
            // binary-refinement probe reduces to `clipOrigin + clipDir * t` (eliminating 28+
            // `pow()` SFU ops and 31 full 4x4 matrix multiplies per missed water pixel).
            const float4 clipOrigin = mul(float4(ray.Origin, 1.0f), g_Const.view.matWorldToClip);
            const float4 clipDir = mul(float4(R, 0.0f), g_Const.view.matWorldToClip);
            // Steep skyward misses (`R.z > 0.45`, > ~27 deg elevation) already missed the Near TLAS
            // BVH and climb far above the horizon (> 90 m at 200 m), so skip the 28-step SSR march.
            if (R.z <= 0.45f)
            {
                // Exact geometric progression matching `35.0 * 285^((si + 0.5) / 28)`:
                //   base = 35.0 * 285^(0.5 / 28) = 38.7172547f
                //   mul  = 285^(1.0 / 28)        = 1.22369454f
                float curT = 38.7172547f;
                const float kStepMul = 1.22369454f;
                [loop]
                for (uint si = 0u; si < kSteps; ++si)
                {
                    float4 clip = clipOrigin + clipDir * curT;
                    if (clip.w <= 1e-4f)
                        break;
                    float3 ndc = clip.xyz / clip.w;
                    float2 uv = float2(ndc.x * 0.5f + 0.5f, 0.5f - ndc.y * 0.5f);
                    if (uv.x < 0.0f || uv.x > 1.0f || uv.y < 0.0f || uv.y > 1.0f)
                        break;
                    float rayD = ndc.z;
                    if (rayD <= 0.0f)
                        break;
                    int2 suv = clamp(int2(uv * g_Const.view.viewportSize), int2(0, 0), maxPx);
                    float sceneD = t_RageDepth.Load(int3(suv, 0));
                    if (sceneD > 1e-7f && rayD <= sceneD)
                    {
                        // Reverse-Z ratio `rayD / sceneD == sceneZ / rayZ`: reject close foreground
                        // occluders (e.g. 6 m deck railing when marching at 150 m -> ratio 0.04 << 0.45).
                        float distRatio = rayD / sceneD;
                        if (distRatio >= 0.45f && sceneD < 0.0025f)
                        {
                            float wd = t_RageWaterDepth.Load(int3(suv, 0));
                            bool isWaterPx = (wd > 0.0f && wd >= sceneD * 0.999f);
                            if (!isWaterPx)
                            {
                                // 4-step binary refinement between prevT and curT.
                                float loT = prevT;
                                float hiT = curT;
                                float2 bestUv = uv;
                                [unroll]
                                for (uint bi = 0u; bi < 4u; ++bi)
                                {
                                    float midT = 0.5f * (loT + hiT);
                                    float4 mc = clipOrigin + clipDir * midT;
                                    if (mc.w > 1e-4f)
                                    {
                                        float3 mndc = mc.xyz / mc.w;
                                        float2 muv = float2(mndc.x * 0.5f + 0.5f, 0.5f - mndc.y * 0.5f);
                                        int2 mpx = clamp(int2(muv * g_Const.view.viewportSize), int2(0, 0), maxPx);
                                        float md = t_RageDepth.Load(int3(mpx, 0));
                                        if (md > 1e-7f && mndc.z <= md && (mndc.z / md) >= 0.45f)
                                        {
                                            hiT = midT;
                                            bestUv = muv;
                                        }
                                        else
                                        {
                                            loT = midT;
                                        }
                                    }
                                }
                                hitUv = bestUv;
                                hitT = hiT;
                                foundFar = true;
                                break;
                            }
                        }
                    }
                    prevT = curT;
                    curT *= kStepMul;
                }
            }
            const float kFarSkyDepthMax = 0.00025f; // > 200 m at zNear=0.05 (strictly beyond Near TLAS)
            float2 farUv = float2(0.0f, 0.0f);
            float farDepthCap = 0.0025f;
            float farUvYMax = 0.995f;
            float farFadeScale = 16.0f;
            bool hasFarHit = false;
            if (foundFar)
            {
                farUv = hitUv;
                farDepthCap = 0.0025f;
                farUvYMax = 0.995f;
                farFadeScale = 16.0f;
                hasFarHit = true;
                outHitT = hitT;
            }
            else if (R.z > 0.0f && R.z <= 0.45f)
            {
                // Far-horizon sky, volumetric cloud, and distant skyline/beacon reflection (> 200 m,
                // strictly beyond the Near TLAS): catches pure sky (`d == 0` 4K clouds), the 3.2-6 km
                // illuminated blimp + glowing cloud halo (`d ~ 0.000009..0.000016`), and distant
                // horizon lights (`d < 0.00025`), while strictly rejecting foreground objects < 200 m
                // and water pixels.
                float4 skyClip = clipOrigin + clipDir * 8000.0f;
                if (skyClip.w > 1e-4f)
                {
                    float2 skyNdc = skyClip.xy / skyClip.w;
                    float2 skyUv = float2(skyNdc.x * 0.5f + 0.5f, 0.5f - skyNdc.y * 0.5f);
                    if (skyUv.x > 0.0f && skyUv.x < 1.0f && skyUv.y > 0.0f && skyUv.y < 0.56f)
                    {
                        int2 sp = clamp(int2(skyUv * g_Const.view.viewportSize), int2(0, 0), maxPx);
                        float d0 = t_RageDepth.Load(int3(sp, 0));
                        float d1 = t_RageDepth.Load(int3(clamp(sp + int2(1, 0), int2(0, 0), maxPx), 0));
                        float d2 = t_RageDepth.Load(int3(clamp(sp + int2(-1, 0), int2(0, 0), maxPx), 0));
                        float d3 = t_RageDepth.Load(int3(clamp(sp + int2(0, 1), int2(0, 0), maxPx), 0));
                        float d4 = t_RageDepth.Load(int3(clamp(sp + int2(0, -1), int2(0, 0), maxPx), 0));
                        float wd = t_RageWaterDepth.Load(int3(sp, 0));
                        bool isWaterCenter = (wd > 1e-7f && wd >= d0 * 0.999f);
                        if (d0 < kFarSkyDepthMax && d1 < kFarSkyDepthMax && d2 < kFarSkyDepthMax
                            && d3 < kFarSkyDepthMax && d4 < kFarSkyDepthMax && !isWaterCenter)
                        {
                            farUv = skyUv;
                            farDepthCap = kFarSkyDepthMax;
                            farUvYMax = 0.56f;
                            farFadeScale = 12.0f;
                            hasFarHit = true;
                        }
                    }
                }
            }
            if (hasFarHit)
            {
                // Roughness-matched 5-tap validated cone filter: integrates narrow horizon blimp/
                // cloud/beacon lobes cleanly at 1 SPP without bleeding foreground occluders or water.
                float3 sumCol = max(t_RageStockColor.SampleLevel(s_LinearClampSampler, farUv, 0.0f).rgb * farExpRatio, 0.0f.xxx);
                float wSum = 1.0f;
                if (rough > 0.06f)
                {
                    float2 tapR = float2(0.0055f, 0.0095f) * saturate((rough - 0.05f) * 2.5f);
                    static const float2 kOffs[4] = {
                        float2(-1.0f, -1.0f),
                        float2( 1.0f, -1.0f),
                        float2(-1.0f,  1.0f),
                        float2( 1.0f,  1.0f)
                    };
                    [unroll]
                    for (uint ti = 0u; ti < 4u; ++ti)
                    {
                        float2 tuv = clamp(farUv + kOffs[ti] * tapR, float2(0.001f, 0.001f), float2(0.999f, farUvYMax - 0.002f));
                        int2 tpx = clamp(int2(tuv * g_Const.view.viewportSize), int2(0, 0), maxPx);
                        float td = t_RageDepth.Load(int3(tpx, 0));
                        float twd = t_RageWaterDepth.Load(int3(tpx, 0));
                        bool tisW = (twd > 1e-7f && twd >= td * 0.999f);
                        if (td < farDepthCap && !tisW)
                        {
                            float3 tc = t_RageStockColor.SampleLevel(s_LinearClampSampler, tuv, 0.0f).rgb * farExpRatio;
                            if (all(isfinite(tc)))
                            {
                                sumCol += max(tc, 0.0f.xxx);
                                wSum += 1.0f;
                            }
                        }
                    }
                }
                float3 farCol = sumCol / wSum;
                if (all(isfinite(farCol)))
                {
                    float edgeX = saturate(min(farUv.x, 1.0f - farUv.x) * farFadeScale);
                    float edgeY = saturate(min(farUv.y, farUvYMax - farUv.y) * farFadeScale);
                    reflRad = lerp(skyRad, farCol, edgeX * edgeY);
                }
            }
        }
    }

    outRadiance = max(reflRad * waveVis, 0.0f.xxx);
}

[numthreads(8, 8, 1)]
void V2WaterReflCS(uint3 dispatchThreadID : SV_DispatchThreadID)
{
    uint2 px = dispatchThreadID.xy;
    if (px.x >= g_Const.ptConsts.imageWidth || px.y >= g_Const.ptConsts.imageHeight)
        return;

    float4 water = t_RageWater[px];
    float waterDepth = t_RageWaterDepth[px];
    uint waterAlpha = (uint)round(saturate(water.a) * 255.0f);
    uint waterMask = waterAlpha & 63u;
    if (!any(water.rgb > 0.0f) || (waterAlpha & 0xC0u) == 0u || !(waterDepth > 0.0f) || !isfinite(waterDepth))
    {
        u_WaterReflRgb9e5[px] = 0u;
        u_WaterHitTOut[px] = 65504.0f;
        return;
    }

    float3 waterPosW;
    float waterDist;
    if (!ReconstructWaterPosW(px, waterDepth, waterPosW, waterDist))
    {
        u_WaterReflRgb9e5[px] = 0u;
        u_WaterHitTOut[px] = 65504.0f;
        return;
    }

    float3 waveN = RageDecodeWaterOct24(water.rgb);
    float roughBias = asfloat(g_MiniConst.params2.w);
    if (!isfinite(roughBias))
        roughBias = 0.0f;
    float rough = clamp(float(waterMask) * (1.0f / 63.0f) + roughBias, 0.045f, 1.0f);

    Ray camRay = Bridge::computeCameraRay(px);
    float3 V = -camRay.dir;
    float nDotV = dot(waveN, V);
    if (nDotV < 0.02f)
    {
        waveN = normalize(waveN - V * (nDotV - 0.02f));
    }

    float4 sunDirParam = t_CloudShadowParams[4];
    float4 sunIrradParam = t_CloudShadowParams[5];
    float3 sunDir = sunDirParam.xyz;
    float3 sunIrradPreExp = sunIrradParam.rgb;
    bool sunValid = sunIrradParam.w > 0.5f;

    uint flags = g_MiniConst.params2.z;
    bool isRefMode = (flags & 16u) != 0u;
    uint spp = isRefMode ? 16u : 1u;

    float3 reflSum = float3(0.0f, 0.0f, 0.0f);
    float minHitT = 65504.0f;
    uint frameSeed = g_Const.ptConsts.frameIndex * 1664525u;

    [loop]
    for (uint s = 0u; s < spp; ++s)
    {
        float u1 = frac(WaterHash01(px, frameSeed + s * 2u + 1u) + float(s) / float(spp));
        float u2 = WaterHash01(px, frameSeed + s * 2u + 2u);
        float3 sampleRad;
        float sampleHitT;
        TraceWaterRadianceSample(
            waterPosW, waveN, V, rough, float2(u1, u2),
            sunDir, sunIrradPreExp, sunValid,
            sampleRad, sampleHitT);
        reflSum += sampleRad;
        minHitT = min(minHitT, sampleHitT);
    }

    float3 avgRad = reflSum * (1.0f / float(spp));
    float ffCap = max(g_Const.ptConsts.fireflyFilterThreshold, 30.0f);
    float maxC = max(avgRad.r, max(avgRad.g, avgRad.b));
    if (maxC > ffCap)
        avgRad *= ffCap / maxC;

    u_WaterReflRgb9e5[px] = EncodeRageRgb9e5(avgRad);
    u_WaterHitTOut[px] = minHitT;
}

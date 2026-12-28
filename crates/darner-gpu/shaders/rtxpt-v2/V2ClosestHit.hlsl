// Clean D3D12 closest-hit wrapper activating our bridge + GTA VI light clip-plane / barn-door shaping
// before unmodified `RTXPT-v2/Rtxpt/Shaders/PathTracerMaterialSpecializations.hlsl` (ZERO upstream edits).
#include "PathTracer/Config.h"
#undef ENABLE_DEBUG_VIZUALISATIONS
#define ENABLE_DEBUG_VIZUALISATIONS 0
#include "PathTracer/PathTracerTypes.hlsli"
#include "Bindings/ShaderResourceBindings.hlsli"
#include "PathTracerBridgeDonut.hlsli"
#include "PathTracerSurfaceBridgeDonut.hlsli"
#include "PathTracer/Lighting/PolymorphicLightPTConfig.h"
#include "PathTracer/Lighting/PolymorphicLight.hlsli"

struct DarnerPolymorphicLight
{
    static PolymorphicLightType DecodeType(const PolymorphicLightInfo info)
    {
        return PolymorphicLight::DecodeType(info);
    }
    static PolymorphicLightType DecodeType(const PolymorphicLightInfoFull info)
    {
        return PolymorphicLight::DecodeType(info);
    }
    static float3 UnpackColor(const PolymorphicLightInfo info)
    {
        return PolymorphicLight::UnpackColor(info);
    }
    static float UnpackRadiance(uint logRad)
    {
        return PolymorphicLight::UnpackRadiance(logRad);
    }
    static float GetPower(const PolymorphicLightInfoFull info)
    {
        return PolymorphicLight::GetPower(info);
    }
    static float GetWeightForVolume(const PolymorphicLightInfoFull info, float3 c, float r)
    {
        return PolymorphicLight::GetWeightForVolume(info, c, r);
    }
    static PolymorphicLightSample CalcSample(const PolymorphicLightInfoFull info, const float2 uv, const float3 surfacePos)
    {
        PolymorphicLightSample pls = PolymorphicLight::CalcSample(info, uv, surfacePos);
        PolymorphicLightType lt = PolymorphicLight::DecodeType(info);
        // Analytic GTA VI `kind == 3` Rect lights (`kTriangle` with `IesProfileIndex != 0`) are NOT
        // emissive meshes in `SceneBVH`: disable BSDF-vs-NEE MIS so close-range/glossy rect lights
        // conserve 100% energy, while real GPU-extracted emissive-mesh `kTriangle` lights
        // (`IesProfileIndex == 0`) keep `LightSampleableByBSDF = true` for exact unbiased MIS!
        if (lt == PolymorphicLightType::kTriangle && info.Extended.IesProfileIndex != 0u)
            pls.LightSampleableByBSDF = false;
        float3 toLight = pls.Position - surfacePos;
        float dist2 = dot(toLight, toLight);
        if (lt == PolymorphicLightType::kDirectional
            || (lt == PolymorphicLightType::kSphere && dist2 > 62500.0f))
        {
            g_DarnerVisLightClipIdx = 0u;
            RageSetHairNeeParams(true, 1.0f, 0u, 600.0f);
            // BUG-13: Retail GTA VI (`75aa1158:0034cc..003bc4` / `a6478bc7:00473c..004c38`) scales
            // secondary-bounce (`pathVertexIndex >= 2`) Direct Sun by `s48[+0x710] * (s61[+0xB4]/s61[+0x54]) * 0.81`
            // while keeping primary Direct Sun (`V2RayGen`) at 1.00x!
            float rtSunScale = g_Const.ptConsts.camera._padding1;
            if (!(rtSunScale > 0.01f && rtSunScale <= 4.0f))
                rtSunScale = 1.0f;
            pls.Radiance *= RageEvalCloudShadowCached(surfacePos) * rtSunScale;
            if (g_DarnerPathInMloRoom && any(pls.Radiance > 0.0f) && dist2 > 1e-6f
                && RageIsInteriorDistantLightBlocked(surfacePos, toLight * rsqrt(dist2), false))
            {
                pls.Radiance = float3(0.0f, 0.0f, 0.0f);
            }
        }
        else if (lt == PolymorphicLightType::kEnvironmentQuad)
        {
            g_DarnerVisLightClipIdx = 0u;
            RageSetHairNeeParams(false, 0.0f, 0u, 1e5f);
            float bakedScale = asfloat(g_Const.envMapImportanceSamplingParams.padding0);
            float expScaleRatio = (bakedScale > 1e-6f)
                ? clamp(g_Const.envMapSceneParams.ColorMultiplier.x / bakedScale, 0.05f, 20.0f)
                : 1.0f;
            float3 skyMod = expScaleRatio * RageEvalSkyModifiers(surfacePos, g_DarnerPathInteriorWeight);
            pls.Radiance *= skyMod;
            if (any(pls.Radiance > 0.0f) && dist2 > 1e-6f)
            {
                float3 skyDir = toLight * rsqrt(dist2);
                float3 zenRad = t_EnvironmentMap.SampleLevel(s_EnvironmentMapSampler, float3(0.0f, 0.0f, 1.0f), 4.0f).rgb
                    * (g_Const.envMapSceneParams.ColorMultiplier.rgb * RageEvalSkyModifiers(surfacePos, g_DarnerPathInteriorWeight));
                pls.Radiance = RageSanitizeSkyRadiance(pls.Radiance, skyDir, zenRad);
                if (g_DarnerPathInMloRoom && RageIsInteriorDistantLightBlocked(surfacePos, skyDir, true))
                {
                    pls.Radiance = float3(0.0f, 0.0f, 0.0f);
                }
            }
        }
        else
        {
            if (lt == PolymorphicLightType::kSphere && info.Extended.IesProfileIndex != 0u)
            {
                // Exact retail `d45b2b89:@003778..@003B84` non-RT-shadowed Capsule (`kind == 2`,
                // e.g. unshadowed under-cabinet fluorescent tube `li=5`): evaluate at closest
                // point `pClosest` along segment `[-halfLen, +halfLen]` with exact `1/(r_bulb^2 + d2Closest)`.
                RageLightClipData capCd = t_RageLightClips[info.Extended.IesProfileIndex - 1u];
                if ((capCd.meta.z & 3u) == 2u
                    && (capCd.meta.w & 4u) != 0u
                    && (capCd.ownerKeysBias.w & (1u << 20u)) == 0u)
                {
                    float3 capCenter = capCd.lightPosInvRmaxSq.xyz;
                    float capHalfLen = capCd.barnDoors.x;
                    float tSeg = clamp(dot(surfacePos - capCenter, capCd.dirFade.xyz), -capHalfLen, capHalfLen);
                    float3 pClosest = capCenter + capCd.dirFade.xyz * tSeg;
                    float3 toClosest = pClosest - surfacePos;
                    float d2Closest = max(dot(toClosest, toClosest), 1e-4f);
                    float rBulbSq = asfloat(capCd.meta.y);
                    float rBulb2 = (isfinite(rBulbSq) && rBulbSq > 0.0f) ? rBulbSq : 2.5e-5f;
                    float rProxy = max(f16tof32(info.Base.Scalars), 1e-4f);
                    pls.Position = pClosest;
                    pls.Normal = toClosest * (-rsqrt(d2Closest));
                    // Exact retail `2561af95:@004b18..@004b3c` Capsule inverse-square `1 / (r_bulb^2 + d2Closest)`
                    // (ZERO artificial 15 cm softening floor — with exact `L_blend` Cube Gobo restored,
                    // primary backsplash illumination at `d_wall = 4 cm` matches Stock 1:1!).
                    pls.Radiance *= (3.14159265f * rProxy * rProxy * pls.SolidAnglePdf) / max(rBulb2 + d2Closest, 1e-4f);
                    toLight = toClosest;
                    dist2 = d2Closest;
                }
            }
            float dist = sqrt(max(dist2, 1e-8f));
            RageRecordSampledLightClip(pls.Position, info.Extended.IesProfileIndex);
            RageSetHairNeeParams(true, 0.0f, info.Extended.IesProfileIndex, dist);
            if (info.Extended.IesProfileIndex != 0u)
            {
                pls.Radiance *= RageEvalLightClipAtten(
                    info.Extended.IesProfileIndex,
                    surfacePos,
                    info.Extended.CosConeAngleAndSoftness,
                    pls.Position,
                    lt == PolymorphicLightType::kTriangle);
                if (g_DarnerPathInMloRoom && any(pls.Radiance > 0.0f) && dist2 > 0.25f)
                {
                    if (RageIsInteriorLocalLightBlocked(surfacePos, toLight / dist, dist, info.Extended.IesProfileIndex))
                        pls.Radiance = float3(0.0f, 0.0f, 0.0f);
                }
            }
        }
        return pls;
    }
};
#define PolymorphicLight DarnerPolymorphicLight
#include "V2SharcWorldAnchor.hlsli"

#include "PathTracerMaterialSpecializations.hlsl"

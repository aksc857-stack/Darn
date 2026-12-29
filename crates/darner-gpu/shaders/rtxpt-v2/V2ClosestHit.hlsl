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
        // BUG-70a: Branch 2 of the primary-vertex clearcoat split skips Vertex-1 NEE (already evaluated
        // in Branch 1) so total direct lighting stays 100% unbiased with zero double-counting!
        if (g_DarnerV1CoatSplitMode == 2u && g_DarnerCurVertexIndex == 1u)
        {
            pls.Radiance = float3(0.0f, 0.0f, 0.0f);
            return pls;
        }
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
            // BUG-13 + BUG-67b: Retail GTA VI (`75aa1158:0034cc..003bc4` / `a6478bc7:00473c..004c38`) scales
            // ONLY secondary-bounce (`g_DarnerCurVertexIndex >= 2`) Direct Sun by `0.81x` while keeping
            // primary Vertex-1 Direct Sun (`g_DarnerCurVertexIndex == 1`) at exact retail `1.00x`!
            float rtSunScale = 1.0f;
            if (g_DarnerCurVertexIndex >= 2u)
            {
                float s = g_Const.ptConsts.camera._padding1;
                if (s > 0.01f && s <= 4.0f)
                    rtSunScale = s;
            }
            pls.Radiance *= RageEvalCloudShadowCached(surfacePos) * rtSunScale;
            if (g_DarnerPathInMloRoom && any(pls.Radiance > 0.0f) && dist2 > 1e-6f
                && RageIsInteriorSunBlockedCached(surfacePos, toLight * rsqrt(dist2)))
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
            float3 skyMod = RageEvalSkyModifiers(surfacePos, g_DarnerPathInteriorWeight);
            pls.Radiance *= expScaleRatio * skyMod;
            if (any(pls.Radiance > 0.0f) && dist2 > 1e-6f)
            {
                float3 skyDir = toLight * rsqrt(dist2);
                if (g_DarnerPathInMloRoom && RageIsInteriorDistantLightBlocked(surfacePos, skyDir, true))
                {
                    pls.Radiance = float3(0.0f, 0.0f, 0.0f);
                }
                else
                {
                    float3 zenRad = t_EnvironmentMap.SampleLevel(s_EnvironmentMapSampler, float3(0.0f, 0.0f, 1.0f), 4.0f).rgb
                        * (g_Const.envMapSceneParams.ColorMultiplier.rgb * skyMod);
                    pls.Radiance = RageSanitizeSkyRadiance(pls.Radiance, skyDir, zenRad);
                }
            }
        }
        else
        {
            if (lt == PolymorphicLightType::kSphere && info.Extended.IesProfileIndex != 0u)
            {
                // Exact retail `d45b2b89:@003778..@003B84` non-RT-shadowed Capsule (`kind == 2`,
                // e.g. unshadowed under-cabinet fluorescent tube `li=5`): lazy field loads only!
                const uint ci = info.Extended.IesProfileIndex - 1u;
                const uint4 capMeta = t_RageLightClips[ci].meta;
                if ((capMeta.z & 3u) == 2u
                    && (capMeta.w & 4u) != 0u
                    && (t_RageLightClips[ci].ownerKeysBias.w & (1u << 20u)) == 0u)
                {
                    float3 capCenter = t_RageLightClips[ci].lightPosInvRmaxSq.xyz;
                    float capHalfLen = t_RageLightClips[ci].barnDoors.x;
                    float3 capDir = t_RageLightClips[ci].dirFade.xyz;
                    float tSeg = clamp(dot(surfacePos - capCenter, capDir), -capHalfLen, capHalfLen);
                    float3 pClosest = capCenter + capDir * tSeg;
                    float3 toClosest = pClosest - surfacePos;
                    float d2Closest = max(dot(toClosest, toClosest), 1e-4f);
                    float rBulbSq = asfloat(capMeta.y);
                    float rBulb2 = (isfinite(rBulbSq) && rBulbSq > 0.0f) ? rBulbSq : 2.5e-5f;
                    float rProxy = max(f16tof32(info.Base.Scalars), 1e-4f);
                    pls.Position = pClosest;
                    pls.Normal = toClosest * (-rsqrt(d2Closest));
                    // Exact retail `2561af95:@004b18..@004b3c` Capsule inverse-square `1 / (r_bulb^2 + d2Closest)`.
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

#if PATH_TRACER_MODE==PT_DENOISING_LAYERS_FILL && !RTXPT_SHARC_TRAIN
#if PT_USE_RESTIR_GI
#include "Bindings/ReSTIRBindings.hlsli"
#endif
#include "PathTracer/PathTracer.hlsli"
#include "PathTracer/PathTracerHandleHit.hlsli"

[shader("closesthit")]
void CLOSESTHIT_ENTRY(inout PathPayload payload : SV_RayPayload, in BuiltInTriangleIntersectionAttributes attrib)
{
    PathState path = PathPayload::unpack(payload);
    // BUG-70a: Read the 2-bit clearcoat split mode from unused byte 3 (`bits 24..31`) of
    // `path.packedCounters` STRICTLY at Vertex 1 (`getVertexIndex() == 0` before `UpdatePathTravelled`),
    // then clear it so all Bounce 2+ rays run standard path tracing normally!
    uint coatSplit = (path.packedCounters >> 24u) & 3u;
    g_DarnerV1CoatSplitMode = (path.getVertexIndex() == 0u) ? coatSplit : 0u;
    path.packedCounters &= 0x00FFFFFFu;
    PathTracer::HandleHit(path, WorldRayOrigin(), WorldRayDirection(), RayTCurrent(), attrib.barycentrics, Bridge::GetWorkingContext());
    g_DarnerV1CoatSplitMode = 0u;
    payload = PathPayload::pack(path);
}

[shader("anyhit")]
void ANYHIT_ENTRY(inout PathPayload payload : SV_RayPayload, in BuiltInTriangleIntersectionAttributes attrib)
{
    if (!Bridge::AlphaTest(InstanceID(), InstanceIndex(), GeometryIndex(), PrimitiveIndex(), attrib.barycentrics))
        IgnoreHit();
}
#else
#include "PathTracerMaterialSpecializations.hlsl"
#endif

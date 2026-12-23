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
        float3 toLight = pls.Position - surfacePos;
        if (lt == PolymorphicLightType::kDirectional
            || (lt == PolymorphicLightType::kSphere && dot(toLight, toLight) > 62500.0f))
        {
            g_DarnerVisLightClipIdx = 0u;
            pls.Radiance *= RageEvalCloudShadowCached(surfacePos);
        }
        else
        {
            RageRecordSampledLightClip(pls.Position, info.Extended.IesProfileIndex);
            if (info.Extended.IesProfileIndex != 0u)
            {
                pls.Radiance *= RageEvalLightClipAtten(info.Extended.IesProfileIndex, surfacePos);
            }
        }
        return pls;
    }
};
#define PolymorphicLight DarnerPolymorphicLight
#include "V2SharcWorldAnchor.hlsli"

#include "PathTracerMaterialSpecializations.hlsl"

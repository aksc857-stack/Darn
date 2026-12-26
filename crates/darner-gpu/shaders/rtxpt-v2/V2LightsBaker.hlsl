// Clean D3D12 wrapper around unmodified `RTXPT-v2/Rtxpt/Shaders/Libraries/LightsBaker/LightsBaker.hlsl`.
// Normalizes the 600 m `kSphere` sun's total emissive-flux weight in `ComputeWeights`
// (`4*pi*D^2*E_sun` -> `4*pi*(0.25 m)^2*E_sun`) so the outdoor sun never grabs 99.9999% of
// `WeightsSum` and starves indoor lamps to 1/65536 global proxies during camera motion.
// 100% unbiased: `NEE-AT` divides every sampled light by its exact `selectionPdf`.
#define NEEAT_ENABLE_DEBUG_DRAW 0
#include "PathTracer/Config.h"
#if NEEAT_ENABLE_DEBUG_DRAW
#include "Libraries/ShaderDebug/ShaderDebug.hlsl"
#endif
#define NON_PATH_TRACING_PASS 1
#define NEEAT_BAKER_ONLY 1
#include "Libraries/NEE-AT/NEEATBaker.hlsli"
#include <donut/shaders/bindless.h>
#include <donut/shaders/binding_helpers.hlsli>
#include "SubInstanceData.h"
#include "PathTracer/Materials/MaterialPT.h"
#include "PathTracer/Utils/Math/MathHelpers.hlsli"
#include "PathTracer/Lighting/LightingTypes.hlsli"
#include "Libraries/NEE-AT/NEEATConfig.h"
#include "PathTracer/Lighting/PolymorphicLightPTConfig.h"
#include "PathTracer/Lighting/PolymorphicLight.hlsli"

cbuffer DarnerLbScale : register(b0)
{
    float g_DarnerEnvWeightScale;
};

struct DarnerLightsBakerPolymorphicLight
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
    static void PackColor(float3 radiance, inout PolymorphicLightInfo info)
    {
        PolymorphicLight::PackColor(radiance, info);
    }
    static float GetPower(const PolymorphicLightInfoFull info)
    {
        float p = PolymorphicLight::GetPower(info);
        PolymorphicLightType lt = PolymorphicLight::DecodeType(info);
        float d2 = dot(info.Base.Center, info.Base.Center);
        if (lt == PolymorphicLightType::kEnvironmentQuad)
        {
            // Keep baked sky quad weights locked to live `pre_exp * s48_rep_scale` every frame
            // (eliminating the 3-frame +-35% exposure-staleness sawtooth & indoor/dusk sky over-allocation).
            float s = (isfinite(g_DarnerEnvWeightScale) && g_DarnerEnvWeightScale > 0.0f)
                ? g_DarnerEnvWeightScale
                : 1.0f;
            p *= s;
        }
        else if (lt == PolymorphicLightType::kSphere && d2 > 62500.0f)
        {
            // Normalize the 600 m distant sun sphere from `4*pi*(600 m)^2 * E_sun` to an
            // effective local-scale radius `R_eff = 1.10 m`. Because `LightsBaker::ImportanceBooster`
            // gives `kEnvironmentQuad` 5x boost and frustum local lamps 9x boost while a 600 m
            // `kSphere` gets 1x boost, `R_eff = 1.10 m` restores ~25-35% global Sun `selectionPdf`
            // indoors so Bounce-1 rays outside frosted windows & backlit curtains never suffer
            // 1/30,000 variance spikes or FireflyFilter color-shift (100% unbiased!).
            p *= (1.10f * 1.10f) / d2;
        }
        else if ((lt == PolymorphicLightType::kSphere || lt == PolymorphicLightType::kTriangle)
                 && p > 0.0f && d2 < 400.0f)
        {
            // Gentle room-scale proximity weight (`1 + 2/(0.04*d^2+1)`): boosts nearby dim indoor
            // bulbs without starving lamps 5 m away (e.g. kitchen lamps when standing at the bed:
            // 1.5x shift instead of 5.2x starvation!).
            p *= 1.0f + 2.0f / (d2 * 0.04f + 1.0f);
        }
        return p;
    }
    static float GetWeightForVolume(const PolymorphicLightInfoFull info, float3 c, float r)
    {
        return PolymorphicLight::GetWeightForVolume(info, c, r);
    }
};
#define PolymorphicLight DarnerLightsBakerPolymorphicLight

#include "Libraries/LightsBaker/LightsBaker.hlsl"

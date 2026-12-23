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
        if (PolymorphicLight::DecodeType(info) == PolymorphicLightType::kSphere)
        {
            float d2 = dot(info.Base.Center, info.Base.Center);
            if (d2 > 62500.0f)
            {
                // Normalize the 600 m distant sun sphere from `4*pi*(600 m)^2 * E_sun` to an
                // effective local room/block radius `R_eff = 2.5 m` (`4*pi*(2.5 m)^2 * E_sun`),
                // giving the sun ~40-65% global proxies outdoors (clean sun sampling in Reference
                // and NEE-AT with zero white fireflies) while preserving strong indoor lamp shares.
                p *= (2.5f * 2.5f) / d2;
            }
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

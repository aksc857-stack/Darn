// RTXPT v2 Half-Res Water Sun Shadow Pass (`V2WaterSunShadow.hlsl`).
// Populates GTA VI's native half-res `t81` (`960x544 R8G8_UNORM`, bound at `u65` = `u_NativeHdrSync`)
// with exact Near+Far TLAS ray-traced sun visibility & cloud shadow:
//   t81.r = geoSunVis * cloudTrans   (`v12` in `2de553a08b3f5873` `PS_ResolveDeferred_0`)
//   t81.g = cloudTrans               (`v13` in `PS_ResolveDeferred_0`)
// Letting `PS_ResolveDeferred_0` evaluate its native analytical per-pixel Beckmann sun specular +
// cloud-scatter SH tint AFTER the 1-4-tap `t77` blur eliminates pre-blur 600.0 sun-glint grain
// and `R9G9B9E5` shared-exponent quantization.

#define NON_PATH_TRACING_PASS 1
#include "Bindings/ShaderResourceBindings.hlsli"
#include "PathTracerBridgeDonut.hlsli"
#include "RageMaterial.hlsli"
#include "RageReflCommon.hlsli"

[numthreads(8, 8, 1)]
void V2WaterSunShadowCS(uint3 dispatchThreadID : SV_DispatchThreadID)
{
    uint2 hpx = dispatchThreadID.xy;
    uint halfW = g_MiniConst.params1.x;
    uint halfH = g_MiniConst.params1.y;
    if (hpx.x >= halfW || hpx.y >= halfH)
        return;

    float4 sunDirParam = t_CloudShadowParams[4];
    float4 sunIrradParam = t_CloudShadowParams[5];
    float3 sunDir = sunDirParam.xyz;
    bool sunValid = (sunIrradParam.w > 0.5f) && (sunDir.z > 0.01f);
    if (!sunValid)
    {
        u_NativeHdrSync[hpx] = float4(0.0f, 0.0f, 0.0f, 0.0f);
        return;
    }

    uint2 maxPx = uint2(max(g_Const.ptConsts.imageWidth, 1u) - 1u, max(g_Const.ptConsts.imageHeight, 1u) - 1u);
    uint2 basePx = hpx * 2u;
    bool hasFarTlas = (g_MiniConst.params2.z & 8192u) != 0u;

    // Sample up to 2 diagonal full-res water pixels inside the 2x2 half-res footprint (2x MSAA
    // shadow edges along bridges/piers/seawalls); fall back to the other diagonal if needed.
    static const uint2 kSub[4] = { uint2(0, 0), uint2(1, 1), uint2(1, 0), uint2(0, 1) };
    float sumSunCloud = 0.0f;
    float sumCloud = 0.0f;
    float cnt = 0.0f;
    [unroll]
    for (uint i = 0u; i < 4u; ++i)
    {
        if (cnt >= 2.0f)
            break;
        uint2 px = min(basePx + kSub[i], maxPx);
        float4 water = t_RageWater[px];
        float waterDepth = t_RageWaterDepth[px];
        uint waterAlpha = (uint)round(saturate(water.a) * 255.0f);
        if (!any(water.rgb > 0.0f) || (waterAlpha & 0xC0u) == 0u || !(waterDepth > 0.0f) || !isfinite(waterDepth))
            continue;
        float3 waterPosW;
        float waterDist;
        if (!ReconstructWaterPosW(px, waterDepth, waterPosW, waterDist))
            continue;
        float cloudTrans = saturate(RageEvalCloudShadow(waterPosW));
        float geoVis = 0.0f;
        if (cloudTrans > 0.001f)
        {
            geoVis = (waterDist >= 4000.0f)
                ? 1.0f
                : (RageReflTraceSunVisibility(waterPosW + float3(0.0f, 0.0f, 0.06f), sunDir, hasFarTlas) ? 1.0f : 0.0f);
        }
        sumSunCloud += geoVis * cloudTrans;
        sumCloud += cloudTrans;
        cnt += 1.0f;
    }

    if (cnt > 0.0f)
    {
        float invC = 1.0f / cnt;
        u_NativeHdrSync[hpx] = float4(saturate(sumSunCloud * invC), saturate(sumCloud * invC), 0.0f, 1.0f);
    }
    else
    {
        u_NativeHdrSync[hpx] = float4(0.0f, 0.0f, 0.0f, 0.0f);
    }
}

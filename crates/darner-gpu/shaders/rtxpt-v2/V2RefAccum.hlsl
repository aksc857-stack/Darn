// RTXPT v2 Reference Path Tracer Multi-Frame Welford FP32 Accumulator (`V2RefAccum.hlsl`).
//
// Accumulates unbiased `rtxpt_reference_rgs` HDR frames in FP32 while the camera is stationary
// so `reference` converges cleanly to a noise-free ground-truth oracle in 64-128 frames.

cbuffer RefAccumConsts : register(b0)
{
    uint g_Width;
    uint g_Height;
    uint g_AccumCount; // 0 on first frame (overwrite), >0 running Welford mean
    uint g_Pad0;
};

RWTexture2D<float4> u_OutputColor : register(u0); // R16G16B16A16_FLOAT (in/out)
RWTexture2D<float4> u_RefAccum    : register(u1); // R32G32B32A32_FLOAT (persistent FP32 mean)

[numthreads(8, 8, 1)]
void main(uint3 tid : SV_DispatchThreadID)
{
    if (tid.x >= g_Width || tid.y >= g_Height)
        return;

    uint2 px = tid.xy;
    float3 cur = u_OutputColor[px].rgb;
    if (!all(isfinite(cur)))
        cur = float3(0.0f, 0.0f, 0.0f);
    cur = max(cur, 0.0f.xxx);

    float3 mean;
    if (g_AccumCount == 0u)
    {
        mean = cur;
    }
    else
    {
        float3 prev = u_RefAccum[px].rgb;
        if (!all(isfinite(prev)))
            prev = cur;
        float invN = rcp(float(g_AccumCount + 1u));
        mean = prev + (cur - prev) * invN;
    }

    u_RefAccum[px] = float4(mean, float(g_AccumCount + 1u));
    u_OutputColor[px] = float4(clamp(mean, 0.0f.xxx, 65000.0f.xxx), 1.0f);
}

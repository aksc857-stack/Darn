// RTXPT v2 Reference Path Tracer Multi-Frame Welford FP32 Accumulator (`V2RefAccum.hlsl`).
//
// Accumulates unbiased `rtxpt_reference_rgs` HDR frames in FP32 while the camera is stationary
// so `reference` converges cleanly to a noise-free ground-truth oracle in 64-128 frames.

cbuffer RefAccumConsts : register(b0)
{
    uint g_Width;
    uint g_Height;
    uint g_AccumCount; // 0 on first frame (overwrite), >0 running Welford mean
    uint g_ExpRatioBits; // cur_pre_exp / prev_pre_exp (asuint) to stay immune to auto-exposure drift!
};

RWTexture2D<float4> u_OutputColor : register(u0); // R16G16B16A16_FLOAT (in/out)
RWTexture2D<float4> u_RefAccum    : register(u1); // R32G32B32A32_FLOAT (persistent FP32 mean)

[numthreads(8, 8, 1)]
void main(uint3 tid : SV_DispatchThreadID)
{
    if (tid.x >= g_Width || tid.y >= g_Height)
        return;

    uint2 px = tid.xy;
    float4 cur4 = u_OutputColor[px];
    bool isOpaquePrimaryMiss = (cur4.a < 0.5f);
    bool isMovingPixel = (cur4.a > 1.5f);
    bool isFirstPassOfFrame = (g_AccumCount & 0x80000000u) != 0u;
    uint accumCount = g_AccumCount & 0x7FFFFFFFu;
    float3 cur = cur4.rgb;
    if (!all(isfinite(cur)))
        cur = float3(0.0f, 0.0f, 0.0f);
    cur = max(cur, 0.0f.xxx);

    float4 prev4 = (accumCount == 0u || (isMovingPixel && isFirstPassOfFrame))
        ? float4(0.0f, 0.0f, 0.0f, 0.0f)
        : u_RefAccum[px];
    if (!all(isfinite(prev4)))
        prev4 = float4(0.0f, 0.0f, 0.0f, 0.0f);
    float expRatio = (g_ExpRatioBits != 0u) ? asfloat(g_ExpRatioBits) : 1.0f;
    if (!isfinite(expRatio) || expRatio <= 0.05f || expRatio > 20.0f)
        expRatio = 1.0f;
    prev4.rgb = max(prev4.rgb * expRatio, 0.0f.xxx);
    float prevCnt = max(prev4.a, 0.0f);

    if (isOpaquePrimaryMiss)
    {
        // Skip raw `HandleMiss` sky samples on opaque wind-swayed foreground pixels: keep the
        // clean accumulated surface mean intact (or 0 if no hit has landed yet).
        u_RefAccum[px] = float4(prev4.rgb, prevCnt);
        u_OutputColor[px] = float4(clamp(prev4.rgb, 0.0f.xxx, 65000.0f.xxx), 1.0f);
        return;
    }

    float newCnt = prevCnt + 1.0f;
    float3 mean = (prevCnt < 0.5f) ? cur : (prev4.rgb + (cur - prev4.rgb) * rcp(newCnt));

    u_RefAccum[px] = float4(mean, newCnt);
    u_OutputColor[px] = float4(clamp(mean, 0.0f.xxx, 65000.0f.xxx), 1.0f);
}

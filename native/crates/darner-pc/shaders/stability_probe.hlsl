// Always-on 16x9 GPU Stability Probe + zero-stutter 160x90 thumbnail downsampler.
// Runs directly on the pre-HUD, post-tonemap / post-DLSS-RR present picture in `screen.rs`
// (100% identical in Stock and all RTXPT v2 modes, ~0.04 ms GPU, zero GPU stall).
//
// Pass 0 (`StabilityTilesCS`):  Dispatch(16, 9, 1)  -> 144 x float4(meanR, meanG, meanB, meanLuma) in 0..255
// Pass 1 (`StabilityThumbCS`):  Dispatch(20, 12, 1) -> 160 x 90 packed RGBA8 (14,400 uints = 57.6 KiB)

cbuffer StabilityConsts : register(b0)
{
    uint g_Width;
    uint g_Height;
    uint g_IsLinearHdr; // 1 for R16G16B16A16_FLOAT linear HDR, 0 for UNORM display-referred
    uint g_ThumbEnabled;
};

Texture2D<float4>          t_Picture : register(t0);
RWStructuredBuffer<float4> u_Tiles   : register(u0); // 144 entries (16x9)
RWStructuredBuffer<uint>   u_Thumb   : register(u1); // 160*90 packed RGBA8

inline float3 ToDisplay255(float3 rgb)
{
    rgb = max(rgb, 0.0f.xxx);
    if (g_IsLinearHdr != 0u)
    {
        // Standard sRGB OETF on clamped [0,1] display range.
        rgb = saturate(rgb);
        float3 lo = rgb * 12.92f;
        float3 hi = 1.055f * pow(max(rgb, 1e-6f.xxx), (1.0f / 2.4f).xxx) - 0.055f;
        rgb = select(rgb <= 0.0031308f, lo, hi);
    }
    else
    {
        rgb = saturate(rgb);
    }
    return rgb * 255.0f;
}

groupshared float3 gs_Sum[64];

[numthreads(8, 8, 1)]
void StabilityTilesCS(
    uint3 gid  : SV_GroupID,
    uint3 gtid : SV_GroupThreadID,
    uint  gidx : SV_GroupIndex)
{
    uint gx = gid.x; // 0..15
    uint gy = gid.y; // 0..8
    if (gx >= 16u || gy >= 9u || g_Width == 0u || g_Height == 0u)
        return;

    float tileW = (float)g_Width  * (1.0f / 16.0f);
    float tileH = (float)g_Height * (1.0f / 9.0f);
    float x0 = (float)gx * tileW;
    float y0 = (float)gy * tileH;

    // 2x2 stratified taps per thread -> 256 evenly spaced taps per tile (36,864 across 4K).
    float3 acc = 0.0f.xxx;
    [unroll]
    for (uint sy = 0u; sy < 2u; ++sy)
    {
        [unroll]
        for (uint sx = 0u; sx < 2u; ++sx)
        {
            float fx = x0 + (((float)(gtid.x * 2u + sx) + 0.5f) * (1.0f / 16.0f)) * tileW;
            float fy = y0 + (((float)(gtid.y * 2u + sy) + 0.5f) * (1.0f / 16.0f)) * tileH;
            int2 px = int2(
                min((uint)fx, g_Width - 1u),
                min((uint)fy, g_Height - 1u));
            acc += ToDisplay255(t_Picture.Load(int3(px, 0)).rgb);
        }
    }
    gs_Sum[gidx] = acc * 0.25f;
    GroupMemoryBarrierWithGroupSync();

    [unroll]
    for (uint stride = 32u; stride > 0u; stride >>= 1u)
    {
        if (gidx < stride)
            gs_Sum[gidx] += gs_Sum[gidx + stride];
        GroupMemoryBarrierWithGroupSync();
    }

    if (gidx == 0u)
    {
        float3 meanRgb = gs_Sum[0] * (1.0f / 64.0f);
        float meanLuma = dot(meanRgb, float3(0.2126f, 0.7152f, 0.0722f));
        u_Tiles[gy * 16u + gx] = float4(meanRgb, meanLuma);
    }
}

[numthreads(8, 8, 1)]
void StabilityThumbCS(uint3 tid : SV_DispatchThreadID)
{
    if (g_ThumbEnabled == 0u || tid.x >= 160u || tid.y >= 90u || g_Width == 0u || g_Height == 0u)
        return;

    float cellW = (float)g_Width  * (1.0f / 160.0f);
    float cellH = (float)g_Height * (1.0f / 90.0f);
    float x0 = (float)tid.x * cellW;
    float y0 = (float)tid.y * cellH;

    // 2x2 box average per 160x90 pixel to avoid point-sampling shimmer in the thumbnail itself.
    float3 acc = 0.0f.xxx;
    [unroll]
    for (uint sy = 0u; sy < 2u; ++sy)
    {
        [unroll]
        for (uint sx = 0u; sx < 2u; ++sx)
        {
            float fx = x0 + ((float)sx + 0.5f) * 0.5f * cellW;
            float fy = y0 + ((float)sy + 0.5f) * 0.5f * cellH;
            int2 px = int2(
                min((uint)fx, g_Width - 1u),
                min((uint)fy, g_Height - 1u));
            acc += ToDisplay255(t_Picture.Load(int3(px, 0)).rgb);
        }
    }
    float3 rgb = clamp(round(acc * 0.25f), 0.0f.xxx, 255.0f.xxx);
    uint packed = ((uint)rgb.r) | (((uint)rgb.g) << 8u) | (((uint)rgb.b) << 16u) | 0xFF000000u;
    u_Thumb[tid.y * 160u + tid.x] = packed;
}

// 100% GPU-Native Zero-Readback Local Light Importer & Z-Curve PDF Mip Builder for RTXDI
// (`ReSTIR DI`, `ReSTIR GI`, `ReSTIR PT Enhanced`).
//
// Imports Frame-N local + LOD lights directly from `LightsBaker`'s GPU buffers (`lights_buf`,
// `lights_ex_buf`, `remap_c2p`, `remap_p2c`) into RTXDI's double-buffered `t_LightDataBuffer`,
// `t_LightIndexMappingBuffer`, and 64x64 7-mip Morton Z-curve `t_LocalLightPdfTexture` with
// ZERO GPU->CPU readback and ZERO frame lag.

static const uint RTXDI_INVALID_SRC = 0xFFFFFFFFu;
static const uint LIGHT_TYPE_SPHERE = 0u;
static const uint LIGHT_TYPE_TRIANGLE = 1u;
static const uint LIGHT_TYPE_ENVIRONMENT = 3u;
static const float kPi = 3.14159265359f;
static const float kMinLog2Rad = -8.0f;
static const float kMaxLog2Rad = 40.0f;

struct PolymorphicLightInfo
{
    float3 center;
    uint   colorTypeAndFlags;
    uint   direction1;
    uint   direction2;
    uint   scalars;
    uint   logRadiance;
};

struct PolymorphicLightInfoEx
{
    uint iesProfileIndex;
    uint primaryAxis;
    uint cosConeAngleAndSoftness;
    uint clusterIndexAndCount;
};

struct PolymorphicLightInfoFull
{
    PolymorphicLightInfo   base;
    PolymorphicLightInfoEx extended;
};

cbuffer RtxdiImportConsts : register(b0)
{
    uint g_SrcOffset;       // GPU_LOCAL_LIGHT_OFFSET (2813)
    uint g_LocalCount;      // active local + LOD range (<= MAX_RTXDI_LIGHTS - 2)
    uint g_PrevLocalCount;  // previous frame's local + LOD range
    uint g_CurOffset;       // 0 or MAX_RTXDI_LIGHTS
    uint g_PrevOffset;      // MAX_RTXDI_LIGHTS or 0
    uint g_Flags;           // bit0=hasSun, bit1=hasEnv, bit2=hasPrevHistory, bit3=prevHasSun, bit4=prevHasEnv
    uint g_MaxRtxdiLights;  // 4096
    uint g_PdfTexDim;       // 64
    uint4 g_SunBase0;       // center.xyz, colorTypeAndFlags
    uint4 g_SunBase1;       // direction1, direction2, scalars, logRadiance
    uint4 g_SunEx;          // iesProfileIndex, primaryAxis, cosConeAngleAndSoftness, clusterIndexAndCount
    uint4 g_Pad;
};

StructuredBuffer<PolymorphicLightInfo>   t_SrcLights   : register(t0);
StructuredBuffer<PolymorphicLightInfoEx> t_SrcLightsEx : register(t1);
Buffer<uint>                             t_SrcRemapC2P : register(t2);
Buffer<uint>                             t_SrcRemapP2C : register(t3);

RWStructuredBuffer<PolymorphicLightInfoFull> u_DstLightData : register(u0);
RWBuffer<uint>                               u_DstLightMap  : register(u1);
RWTexture2D<float>                           u_DstPdfMip0   : register(u2);

inline uint2 LinearToZCurve(uint idx)
{
    uint x = 0u;
    uint y = 0u;
    [unroll]
    for (uint b = 0u; b < 8u; ++b)
    {
        x |= ((idx >> (2u * b)) & 1u) << b;
        y |= ((idx >> (2u * b + 1u)) & 1u) << b;
    }
    return uint2(x, y);
}

// Exact match to `rtxdi_pass.rs::polymorphic_light_flux_weight(l)^0.05`, returning 0.0 for empty
// sub-slots (`logRadiance == 0`) so RTXDI `PresampleLights` spends 100% of RIS samples on active lights!
inline float CalcLightPdfWeight(PolymorphicLightInfo li)
{
    uint logU16 = li.logRadiance & 0xFFFFu;
    if (logU16 == 0u)
        return 0.0f;

    float norm = (float)(logU16 - 1u) * (1.0f / 65534.0f);
    float peak = exp2(norm * (kMaxLog2Rad - kMinLog2Rad) + kMinLog2Rad);
    float r = (float)(li.colorTypeAndFlags & 0xFFu) * (1.0f / 255.0f);
    float g = (float)((li.colorTypeAndFlags >> 8u) & 0xFFu) * (1.0f / 255.0f);
    float b = (float)((li.colorTypeAndFlags >> 16u) & 0xFFu) * (1.0f / 255.0f);
    float luma = peak * (0.2126f * r + 0.7152f * g + 0.0722f * b);
    uint lightType = (li.colorTypeAndFlags >> 24u) & 0xFu;

    float area = 1.0f;
    if (lightType == LIGHT_TYPE_SPHERE)
    {
        float rad = clamp(abs(f16tof32(li.scalars & 0xFFFFu)), 0.005f, 100.0f);
        area = 4.0f * kPi * rad * rad;
    }
    else if (lightType == LIGHT_TYPE_TRIANGLE)
    {
        float3 e1 = float3(
            f16tof32(li.direction1 & 0xFFFFu),
            f16tof32(li.direction2 & 0xFFFFu),
            f16tof32(li.scalars & 0xFFFFu));
        float3 e2 = float3(
            f16tof32(li.direction1 >> 16u),
            f16tof32(li.direction2 >> 16u),
            f16tof32(li.scalars >> 16u));
        float3 c = cross(e1, e2);
        area = 0.5f * clamp(length(c), 1e-4f, 1000.0f);
    }

    float flux = luma * area;
    float clamped = isfinite(flux) ? clamp(flux, 1e-3f, 1e6f) : 1e-3f;
    return pow(clamped, 0.05f);
}

// Pass 0: Import LightsBaker GPU local + LOD lights, infinite Sun, kEnvironment, temporal remap,
// and Z-curve PDF mip 0 into RTXDI buffers. Dispatched with `div_ceil(MAX_RTXDI_LIGHTS, 64)` groups.
[numthreads(64, 1, 1)]
void V2RtxdiImportGpuLightsCS(uint i : SV_DispatchThreadID)
{
    if (i >= g_MaxRtxdiLights)
        return;

    bool hasSun      = (g_Flags & 1u) != 0u;
    bool hasEnv      = (g_Flags & 2u) != 0u;
    bool hasPrev     = (g_Flags & 4u) != 0u;
    bool prevHasSun  = (g_Flags & 8u) != 0u;
    bool prevHasEnv  = (g_Flags & 16u) != 0u;
    uint sunCount    = hasSun ? 1u : 0u;
    uint prevSunCnt  = prevHasSun ? 1u : 0u;

    uint2 zPos = LinearToZCurve(i);
    uint curMapVal = 0u;
    uint prevMapVal = 0u;

    if (i < g_LocalCount)
    {
        uint srcIdx = g_SrcOffset + i;
        PolymorphicLightInfoFull full;
        full.base = t_SrcLights[srcIdx];
        full.extended = t_SrcLightsEx[srcIdx];
        u_DstLightData[g_CurOffset + i] = full;
        if (zPos.x < g_PdfTexDim && zPos.y < g_PdfTexDim)
            u_DstPdfMip0[zPos] = CalcLightPdfWeight(full.base);

        if (hasPrev)
        {
            uint pastSrc = t_SrcRemapC2P[srcIdx];
            if (pastSrc != RTXDI_INVALID_SRC && pastSrc >= g_SrcOffset)
            {
                uint pastLocal = pastSrc - g_SrcOffset;
                if (pastLocal < g_PrevLocalCount)
                    curMapVal = (g_PrevOffset + pastLocal) + 1u;
            }
        }
    }
    else
    {
        if (zPos.x < g_PdfTexDim && zPos.y < g_PdfTexDim)
            u_DstPdfMip0[zPos] = 0.0f;

        PolymorphicLightInfoFull full = (PolymorphicLightInfoFull)0;
        if (hasSun && i == g_LocalCount)
        {
            full.base.center = asfloat(g_SunBase0.xyz);
            full.base.colorTypeAndFlags = g_SunBase0.w;
            full.base.direction1 = g_SunBase1.x;
            full.base.direction2 = g_SunBase1.y;
            full.base.scalars = g_SunBase1.z;
            full.base.logRadiance = g_SunBase1.w;
            full.extended.iesProfileIndex = g_SunEx.x;
            full.extended.primaryAxis = g_SunEx.y;
            full.extended.cosConeAngleAndSoftness = g_SunEx.z;
            full.extended.clusterIndexAndCount = g_SunEx.w;
            if (hasPrev && prevHasSun)
                curMapVal = (g_PrevOffset + g_PrevLocalCount) + 1u;
        }
        else if (hasEnv && i == g_LocalCount + sunCount)
        {
            full.base.colorTypeAndFlags = (LIGHT_TYPE_ENVIRONMENT << 24u);
            if (hasPrev && prevHasEnv)
                curMapVal = (g_PrevOffset + g_PrevLocalCount + prevSunCnt) + 1u;
        }
        u_DstLightData[g_CurOffset + i] = full;
    }

    // Exclusively compute `u_DstLightMap[g_PrevOffset + i]` from thread `i` (zero write races!).
    if (hasPrev)
    {
        if (i < g_PrevLocalCount)
        {
            uint curSrc = t_SrcRemapP2C[g_SrcOffset + i];
            if (curSrc != RTXDI_INVALID_SRC && curSrc >= g_SrcOffset)
            {
                uint curLocal = curSrc - g_SrcOffset;
                if (curLocal < g_LocalCount)
                    prevMapVal = (g_CurOffset + curLocal) + 1u;
            }
        }
        else if (prevHasSun && hasSun && i == g_PrevLocalCount)
        {
            prevMapVal = (g_CurOffset + g_LocalCount) + 1u;
        }
        else if (prevHasEnv && hasEnv && i == g_PrevLocalCount + prevSunCnt)
        {
            prevMapVal = (g_CurOffset + g_LocalCount + sunCount) + 1u;
        }
    }

    u_DstLightMap[g_CurOffset + i] = curMapVal;
    u_DstLightMap[g_PrevOffset + i] = prevMapVal;
}

// Pass 1: 2x2 box-average mip downsample for `t_LocalLightPdfTexture` (mips 1..6).
cbuffer RtxdiPdfMipConsts : register(b0)
{
    uint g_DstDim;
    uint g_MipPad0;
    uint g_MipPad1;
    uint g_MipPad2;
};

Texture2D<float>   t_SrcPdfMip : register(t0);
RWTexture2D<float> u_DstPdfMip : register(u0);

[numthreads(8, 8, 1)]
void V2RtxdiPdfMipCS(uint3 tid : SV_DispatchThreadID)
{
    if (tid.x >= g_DstDim || tid.y >= g_DstDim)
        return;

    uint2 s = tid.xy * 2u;
    float sum = t_SrcPdfMip.Load(int3(s + uint2(0u, 0u), 0))
              + t_SrcPdfMip.Load(int3(s + uint2(1u, 0u), 0))
              + t_SrcPdfMip.Load(int3(s + uint2(0u, 1u), 0))
              + t_SrcPdfMip.Load(int3(s + uint2(1u, 1u), 0));
    u_DstPdfMip[tid.xy] = 0.25f * sum;
}

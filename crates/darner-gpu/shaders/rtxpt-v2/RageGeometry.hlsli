// RTXPT v2 Pure RAGE Geometry & Routing Table Decoder (`t_RageRouting` 116B records).
// Derived 1:1 from GTA VI's `trace_shadow_rays.hlsli`, `1250dc0656b3c091.compute.hlsl`,
// `08e50a381bf0a55d.compute.hlsl`, and `6d7fe7745ab9c6d8.compute.hlsl`.

#ifndef __RAGE_GEOMETRY_V2_HLSLI__
#define __RAGE_GEOMETRY_V2_HLSLI__

#include "Bindings/SceneBindings.hlsli"
#include "Bindings/SamplerBindings.hlsli"

inline uint RageViewHeapLimit()
{
    return g_MiniConst.params2.x;
}

inline uint RageRouteIndex(uint instanceContribution, uint geometryIndex)
{
    return ((instanceContribution & 0x3FFFu) + geometryIndex) & 0x3FFFu;
}

// Exact GTA VI routing-record bit 13 (`1250dc0656b3c091:7251`): dynamic LOD0-vs-BLAS backface skip tag.
inline bool RageHasBackfaceSkipBit13(uint instanceContribution, uint geometryIndex)
{
    uint routeBase = RageRouteIndex(instanceContribution, geometryIndex) * 116u;
    return (t_RageRouting.Load(routeBase + 0u) & 0x2000u) != 0u;
}

// Decode GTA VI packed format-53 index buffer (`R[r]+12`) + UV0/Normal VB slot (`R[r]+16`).
inline bool RageDecodeTriIndices(
    uint routeBase,
    uint triangleIndex,
    out uint outVbSlot,
    out uint outVbShift,
    out uint outV0,
    out uint outV1,
    out uint outV2)
{
    outVbSlot = 0u; outVbShift = 0u; outV0 = 0u; outV1 = 0u; outV2 = 0u;
    uint heapLim = RageViewHeapLimit();
    if (heapLim <= 1024u)
        return false;

    uint2 slots = t_RageRouting.Load2(routeBase + 12u);
    uint ibSlot = slots.x & 0x07FFFFFFu;
    uint vbSlot = slots.y & 0x07FFFFFFu;
    if (ibSlot < 16u || ibSlot >= heapLim || vbSlot < 16u || vbSlot >= heapLim)
        return false;

    uint vbShift = t_ViewShifts.Load(vbSlot * 4u);
    if ((vbShift & 0x80u) != 0u)
        return false;

    uint ibShift = t_ViewShifts.Load(ibSlot * 4u);
    uint ibFlags = t_RageRouting.Load(routeBase + 24u);
    uint idx0 = 0u, idx1 = 0u, idx2 = 0u;
    bool decoded = false;
    if ((ibShift & 0x80u) == 0u)
    {
        ByteAddressBuffer ib = ResourceDescriptorHeap[NonUniformResourceIndex(ibSlot)];
        uint2 hdr = ib.Load2(ibShift);
        if (hdr.y > 0u && triangleIndex < hdr.y)
        {
            uint triArrayOff = ((hdr.x << 4u) & 0x1FFFF0u) | 12u;
            uint triWord = ib.Load(triArrayOff + (triangleIndex << 2u) + ibShift);
            uint blkOff = 12u + ((triWord >> 17u) & 0x7FF0u);
            uint2 blk = ib.Load2(blkOff + ibShift);
            uint idxBase = triArrayOff + (hdr.y << 2u) + ((((blk.x << 2u) & 0x10000u) | (blk.y & 0xFFFFu)) << 1u);
            uint off0 = idxBase + ((triWord << 1u) & 0xFEu);
            uint off1 = idxBase + ((triWord >> 6u) & 0xFEu);
            uint off2 = idxBase + ((triWord >> 13u) & 0xFEu);
            uint w0 = ib.Load((off0 & 0x7FFFFFFCu) + ibShift);
            uint w1 = ib.Load((off1 & 0x7FFFFFFCu) + ibShift);
            uint w2 = ib.Load((off2 & 0x7FFFFFFCu) + ibShift);
            idx0 = ((off0 & 2u) != 0u) ? (w0 >> 16u) : (w0 & 0xFFFFu);
            idx1 = ((off1 & 2u) != 0u) ? (w1 >> 16u) : (w1 & 0xFFFFu);
            idx2 = ((off2 & 2u) != 0u) ? (w2 >> 16u) : (w2 & 0xFFFFu);
            decoded = true;
        }
    }
    if (!decoded)
    {
        if ((ibFlags & 0x80000000u) != 0u)
            return false;
        Buffer<uint> ibTyped = ResourceDescriptorHeap[NonUniformResourceIndex(ibSlot)];
        uint baseIdx = (ibFlags & 0x7FFFFFFFu) + triangleIndex * 3u;
        idx0 = ibTyped.Load(baseIdx);
        idx1 = ibTyped.Load(baseIdx + 1u);
        idx2 = ibTyped.Load(baseIdx + 2u);
        if ((idx0 | idx1 | idx2) == 0u)
            return false;
    }

    bool swapWinding = ((t_RageRouting.Load(routeBase + 4u) >> 6u) & 1u) != 0u;
    outVbSlot = vbSlot;
    outVbShift = vbShift;
    outV0 = swapWinding ? idx2 : idx0;
    outV1 = idx1;
    outV2 = swapWinding ? idx0 : idx2;
    return true;
}

inline bool RageComputeUVTri(
    uint routeBase,
    uint vbSlot,
    uint vbShift,
    uint v0,
    uint v1,
    uint v2,
    float2 bary,
    out float2 outUv,
    out float2 outUv0,
    out float2 outUv1,
    out float2 outUv2)
{
    outUv = float2(0.0f, 0.0f);
    outUv0 = float2(0.0f, 0.0f);
    outUv1 = float2(0.0f, 0.0f);
    outUv2 = float2(0.0f, 0.0f);
    ByteAddressBuffer vb = ResourceDescriptorHeap[NonUniformResourceIndex(vbSlot)];
    uint uvHdr = vb.Load(12u + vbShift);
    uint uvFmt = uvHdr & 15u;
    uint uvStride = (uvHdr >> 3u) & 60u;
    uint uvBase = (uvHdr >> 7u) & 0x01FFFFFCu;
    if (uvStride == 0u)
        return false;

    float2 uv0, uv1, uv2;
    uint baseWithShift = uvBase + vbShift;
    if (uvFmt == 2u)
    {
        uv0 = asfloat(vb.Load2(baseWithShift + v0 * uvStride));
        uv1 = asfloat(vb.Load2(baseWithShift + v1 * uvStride));
        uv2 = asfloat(vb.Load2(baseWithShift + v2 * uvStride));
    }
    else
    {
        float uvScale = asfloat(vb.Load(124u + vbShift));
        if (!isfinite(uvScale) || abs(uvScale) > 1e6f)
            return false;
        uint p0 = vb.Load(baseWithShift + v0 * uvStride);
        uint p1 = vb.Load(baseWithShift + v1 * uvStride);
        uint p2 = vb.Load(baseWithShift + v2 * uvStride);
        float k = uvScale * (1.0f / 32767.0f);
        uv0 = float2((float)((int)(p0 << 16u) >> 16), (float)((int)p0 >> 16)) * k;
        uv1 = float2((float)((int)(p1 << 16u) >> 16), (float)((int)p1 >> 16)) * k;
        uv2 = float2((float)((int)(p2 << 16u) >> 16), (float)((int)p2 >> 16)) * k;
    }
    float4 sb = asfloat(t_RageRouting.Load4(routeBase + 68u));
    if (all(isfinite(sb)) && (abs(sb.x) > 1e-6f || abs(sb.y) > 1e-6f))
    {
        uv0 = uv0 * sb.xy + sb.zw;
        uv1 = uv1 * sb.xy + sb.zw;
        uv2 = uv2 * sb.xy + sb.zw;
    }
    float2 uv = uv0 * (1.0f - bary.x - bary.y) + uv1 * bary.x + uv2 * bary.y;
    if (!all(isfinite(uv)))
        return false;
    outUv = uv;
    outUv0 = uv0;
    outUv1 = uv1;
    outUv2 = uv2;
    return true;
}

inline bool RageComputeUV(uint routeBase, uint vbSlot, uint vbShift, uint v0, uint v1, uint v2, float2 bary, out float2 outUv)
{
    float2 u0, u1, u2;
    return RageComputeUVTri(routeBase, vbSlot, vbShift, v0, v1, v2, bary, outUv, u0, u1, u2);
}

// BUG-17(a): Secondary UV1 stream (`vb[+16]`) matching retail `b01e713adfd1b66a:001828..001c78`
// (`terrain_lod_2lyr_*`) & `be87288ad49b521b` (`standard_2lyr_ground`).
inline bool RageComputeUV1(uint vbSlot, uint vbShift, uint v0, uint v1, uint v2, float2 bary, out float2 outUv1)
{
    outUv1 = float2(0.0f, 0.0f);
    ByteAddressBuffer vb = ResourceDescriptorHeap[NonUniformResourceIndex(vbSlot)];
    uint uvHdr = vb.Load(16u + vbShift);
    uint uvFmt = uvHdr & 15u;
    uint uvStride = (uvHdr >> 3u) & 60u;
    uint uvBase = (uvHdr >> 7u) & 0x01FFFFFCu;
    if (uvStride == 0u)
        return false;
    float2 a, b, c;
    uint baseWithShift = uvBase + vbShift;
    if (uvFmt == 2u)
    {
        a = asfloat(vb.Load2(baseWithShift + v0 * uvStride));
        b = asfloat(vb.Load2(baseWithShift + v1 * uvStride));
        c = asfloat(vb.Load2(baseWithShift + v2 * uvStride));
    }
    else
    {
        float uvScale = asfloat(vb.Load(124u + vbShift));
        if (!isfinite(uvScale) || abs(uvScale) > 1e6f)
            return false;
        uint p0 = vb.Load(baseWithShift + v0 * uvStride);
        uint p1 = vb.Load(baseWithShift + v1 * uvStride);
        uint p2 = vb.Load(baseWithShift + v2 * uvStride);
        float k = uvScale * (1.0f / 32767.0f);
        a = float2((float)((int)(p0 << 16u) >> 16), (float)((int)p0 >> 16)) * k;
        b = float2((float)((int)(p1 << 16u) >> 16), (float)((int)p1 >> 16)) * k;
        c = float2((float)((int)(p2 << 16u) >> 16), (float)((int)p2 >> 16)) * k;
    }
    float2 uv = a * (1.0f - bary.x - bary.y) + b * bary.x + c * bary.y;
    if (!all(isfinite(uv)))
        return false;
    outUv1 = uv;
    return true;
}

// BUG-17(a): Barycentric `vb[+48]` (`+0x30`) vertex color `.rgba / 255.0` (falling back to `vb[+4]`):
//   - `standard_{2,3,4}lyr*`: `.r` = primary layer blend weight, `.g` = normal blend offset
//   - `terrain_lod_2lyr_*`:   `.g` = layer-1 blend weight
//   - `standard_uber_{2,4,8}lyr*`: `.rgb` = layer vertex weights, `.a` = splat-vs-vertex blend factor
inline bool RageLoadLayerBlendRGBA(uint vbSlot, uint vbShift, uint v0, uint v1, uint v2, float2 bary, out float4 outRGBA)
{
    outRGBA = float4(0.0f, 0.0f, 0.0f, 0.0f);
    ByteAddressBuffer vb = ResourceDescriptorHeap[NonUniformResourceIndex(vbSlot)];
    uint colHdr = vb.Load(48u + vbShift);
    uint colStride = (colHdr >> 3u) & 60u;
    uint colBase = (colHdr >> 7u) & 0x01FFFFFCu;
    if (colStride == 0u)
    {
        colHdr = vb.Load(4u + vbShift);
        colStride = (colHdr >> 3u) & 60u;
        colBase = (colHdr >> 7u) & 0x01FFFFFCu;
        if (colStride == 0u)
            return false;
    }
    uint bShift = colBase + vbShift;
    uint c0 = vb.Load(bShift + v0 * colStride);
    uint c1 = vb.Load(bShift + v1 * colStride);
    uint c2 = vb.Load(bShift + v2 * colStride);
    float w0 = 1.0f - bary.x - bary.y;
    float r = (float)(c0 & 0xFFu) * w0 + (float)(c1 & 0xFFu) * bary.x + (float)(c2 & 0xFFu) * bary.y;
    float g = (float)((c0 >> 8u) & 0xFFu) * w0 + (float)((c1 >> 8u) & 0xFFu) * bary.x + (float)((c2 >> 8u) & 0xFFu) * bary.y;
    float b = (float)((c0 >> 16u) & 0xFFu) * w0 + (float)((c1 >> 16u) & 0xFFu) * bary.x + (float)((c2 >> 16u) & 0xFFu) * bary.y;
    float a = (float)((c0 >> 24u) & 0xFFu) * w0 + (float)((c1 >> 24u) & 0xFFu) * bary.x + (float)((c2 >> 24u) & 0xFFu) * bary.y;
    outRGBA = saturate(float4(r, g, b, a) * (1.0f / 255.0f));
    return true;
}

inline bool RageLoadLayerBlendRG(uint vbSlot, uint vbShift, uint v0, uint v1, uint v2, float2 bary, out float2 outRG)
{
    float4 rgba;
    bool ok = RageLoadLayerBlendRGBA(vbSlot, vbShift, v0, v1, v2, bary, rgba);
    outRG = rgba.rg;
    return ok;
}

inline bool RageLoadTerrainBlendWeight(uint vbSlot, uint vbShift, uint v0, uint v1, uint v2, float2 bary, out float outW)
{
    float2 rg;
    bool ok = RageLoadLayerBlendRG(vbSlot, vbShift, v0, v1, v2, bary, rg);
    outW = rg.y;
    return ok;
}

// Decode packed GTA VI vertex normal from RAGE VB byte-8 descriptor (`b96880482a17f632:163-190`):
//   fmt == 7: 10:10:10 UNORM mapped to [-1, 1]
//   fmt == 1: int(n) < 0 -> 10:10 octahedral; int(n) >= 0 -> 8:8 octahedral.
inline float3 RageUnpackVbNormal(uint n, uint nrmFmt)
{
    if (nrmFmt == 7u)
    {
        float3 v = float3(
            (float)(n & 0x3FFu),
            (float)((n >> 10u) & 0x3FFu),
            (float)((n >> 20u) & 0x3FFu)) * (2.0f / 1023.0f) - 1.0f;
        float l2 = dot(v, v);
        return (l2 > 1e-8f) ? (v * rsqrt(l2)) : float3(0.0f, 0.0f, 1.0f);
    }
    float2 e = (int(n) < 0)
        ? (float2((float)(n & 0x3FFu), (float)((n >> 10u) & 0x3FFu)) * (2.0f / 1023.0f) - 1.0f)
        : (float2((float)(n & 0xFFu), (float)((n >> 8u) & 0xFFu)) * (2.0f / 255.0f) - 1.0f);
    float3 o = float3(e.x, e.y, 1.0f - abs(e.x) - abs(e.y));
    float t = saturate(-o.z);
    o.x -= (o.x >= 0.0f) ? t : -t;
    o.y -= (o.y >= 0.0f) ? t : -t;
    float l2 = dot(o, o);
    return (l2 > 1e-8f) ? (o * rsqrt(l2)) : float3(0.0f, 0.0f, 1.0f);
}

inline bool RageComputeSmoothNormalFromIndices(
    uint vbSlot,
    uint vbShift,
    uint v0,
    uint v1,
    uint v2,
    float2 bary,
    float3x4 objToWorld,
    out float3 outSmoothN)
{
    outSmoothN = float3(0.0f, 0.0f, 1.0f);
    ByteAddressBuffer vb = ResourceDescriptorHeap[NonUniformResourceIndex(vbSlot)];
    uint nrmHdr = vb.Load(8u + vbShift);
    uint nrmFmt = nrmHdr & 31u;
    uint nrmStride = (nrmHdr >> 3u) & 60u;
    uint nrmBase = (nrmHdr >> 7u) & 0x01FFFFFCu;
    if (nrmStride == 0u || (nrmFmt != 1u && nrmFmt != 7u))
        return false;
    uint baseWithShift = nrmBase + vbShift;
    float3 n0 = RageUnpackVbNormal(vb.Load(baseWithShift + v0 * nrmStride), nrmFmt);
    float3 n1 = RageUnpackVbNormal(vb.Load(baseWithShift + v1 * nrmStride), nrmFmt);
    float3 n2 = RageUnpackVbNormal(vb.Load(baseWithShift + v2 * nrmStride), nrmFmt);
    float w0 = 1.0f - bary.x - bary.y;
    float3 nObj = n0 * w0 + n1 * bary.x + n2 * bary.y;
    float3 nW = mul((float3x3)objToWorld, nObj);
    float l2 = dot(nW, nW);
    if (!all(isfinite(nW)) || l2 <= 1e-10f)
        return false;
    outSmoothN = nW * rsqrt(l2);
    return true;
}

// Exact GTA VI 1D vertex-color palette tint (`3592426e3e9142d8:7870-8154` AND retail Stage-2
// `standard_dirt` `0ee452e79fc5b98c` / `standard` `32738648a576fea0` for cached static props
// built via `0x1452ED350` where `word0 & 0x10000 == 0`!):
// Resolves live per-entity palette row via 2-level indirection (`R[+108]` or `t_RageAttributes[+20]`
// -> `t_EntityTintTable` 48B -> `t_TintRowTable` 8B), falling back to fp16 `R[+112]` (dynamic) or
// `t_RageMatHeap[R[+0x60]+0]` (cached static) ONLY when `liveRow < 0.0f`, and interpolates
// triangle vertex palette colors with exact hit barycentrics.
inline bool RageEvaluate1DVertexPaletteTintFromIndices(
    uint routeBase,
    uint vbSlot,
    uint vbShift,
    uint v0,
    uint v1,
    uint v2,
    float2 bary,
    out float3 outTintRgb,
    uint instanceID = 0u,
    uint sidecarPal1DSrv = 0u)
{
    outTintRgb = float3(1.0f, 1.0f, 1.0f);
    uint heapLim = RageViewHeapLimit();
    if (heapLim <= 1024u)
        return false;
    bool hasRoutingBit16 = (((t_RageRouting.Load(routeBase + 0u) >> 16u) & 1u) != 0u);
    uint palSlot = hasRoutingBit16
        ? (t_RageRouting.Load(routeBase + 60u) & 0x07FFFFFFu)
        : sidecarPal1DSrv;
    if (palSlot < 16u || palSlot >= heapLim)
        return false;
    ByteAddressBuffer vb = ResourceDescriptorHeap[NonUniformResourceIndex(vbSlot)];
    uint colHdr = vb.Load(4u + vbShift);
    uint colStride = (colHdr >> 3u) & 60u;
    uint colBase = (colHdr >> 7u) & 0x01FFFFFCu;
    if (colStride == 0u)
        return false;
    uint b0 = (vb.Load(colBase + v0 * colStride + vbShift) >> 16u) & 0xFFu;
    uint b1 = (vb.Load(colBase + v1 * colStride + vbShift) >> 16u) & 0xFFu;
    uint b2 = (vb.Load(colBase + v2 * colStride + vbShift) >> 16u) & 0xFFu;

    float rowF = -1.0f;
    uint entTintBytes = 0u, rowTblBytes = 0u;
    t_EntityTintTable.GetDimensions(entTintBytes);
    t_TintRowTable.GetDimensions(rowTblBytes);
    if (entTintBytes >= 48u && rowTblBytes >= 8u)
    {
        uint tintEntIdx = 0u;
        bool hasTintEntIdx = false;
        if (hasRoutingBit16)
        {
            tintEntIdx = t_RageRouting.Load(routeBase + 108u);
            hasTintEntIdx = true;
        }
        else
        {
            uint attrBytes = 0u;
            t_RageAttributes.GetDimensions(attrBytes);
            uint entitySlot = (instanceID >> 10u) & 0x1FFFu;
            uint attrOff = entitySlot * 68u;
            if (attrOff + 24u <= attrBytes)
            {
                tintEntIdx = t_RageAttributes.Load(attrOff + 20u);
                hasTintEntIdx = true;
            }
        }
        if (hasTintEntIdx)
        {
            uint entOff = tintEntIdx * 48u;
            if (entOff + 4u <= entTintBytes)
            {
                uint tintSlot = t_EntityTintTable.Load(entOff) & 0xFFFFu;
                uint rowOff = tintSlot * 8u;
                if (rowOff + 4u <= rowTblBytes)
                    rowF = asfloat(t_TintRowTable.Load(rowOff));
            }
        }
    }
    if (!isfinite(rowF) || rowF < 0.0f)
    {
        if (hasRoutingBit16)
        {
            rowF = f16tof32(t_RageRouting.Load(routeBase + 112u) & 0xFFFFu);
        }
        else
        {
            uint matHeapBytes = 0u;
            t_RageMatHeap.GetDimensions(matHeapBytes);
            uint matCbv0Off = t_RageRouting.Load(routeBase + 96u);
            if (matCbv0Off > 0u && matCbv0Off + 4u <= matHeapBytes)
                rowF = asfloat(t_RageMatHeap.Load(matCbv0Off + 0u));
        }
    }
    if (!isfinite(rowF) || rowF < 0.0f || rowF > 256.0f)
        rowF = 0.0f;

    Texture1D<float4> pal1D = ResourceDescriptorHeap[NonUniformResourceIndex(palSlot)];
    uint w = 0u, levels = 0u;
    pal1D.GetDimensions(0u, w, levels);
    if (w == 0u)
        return false;
    // Retail `3592426e:0073f4` / `standard:001cf4` shifts by `BASE_LEVEL` (`d3[15:12]`, always 0 on
    // D3D12 SRVs since `GetDimensions(0u, w, levels)` already returns mip-0 width), NEVER `levels - 1`!
    uint packedW = w;
    uint sub = packedW & 7u;
    uint rowStride = 256u >> sub;
    uint numRows = max(packedW >> ((8u - sub) & 31u), 1u);
    uint rowBase = min((uint)rowF, numRows - 1u) * rowStride;
    float3 c0 = pal1D.Load(int2(min(rowBase + b0, w - 1u), 0)).rgb;
    float3 c1 = pal1D.Load(int2(min(rowBase + b1, w - 1u), 0)).rgb;
    float3 c2 = pal1D.Load(int2(min(rowBase + b2, w - 1u), 0)).rgb;
    float w0 = 1.0f - bary.x - bary.y;
    float3 tinted = c0 * w0 + c1 * bary.x + c2 * bary.y;
    if (!all(isfinite(tinted)))
        return false;
    outTintRgb = saturate(tinted);
    return true;
}

// Loads packed RGBA8 vertex color 0 (`vb[+4]`: R=byte0, G=byte1, B=byte2, A=byte3) for vertex `v0`.
// Used by retail `standard_vehicle_2lyr*` (`vcol0.a` = vehicle paint channel ID `0..255`) and
// `terrain_lod_2lyr` (`vcol0.g` = layer-1 blend weight).
inline bool RageLoadVtxColor0Word(uint vbSlot, uint vbShift, uint v0, out uint outWord)
{
    outWord = 0u;
    ByteAddressBuffer vb = ResourceDescriptorHeap[NonUniformResourceIndex(vbSlot)];
    uint colHdr = vb.Load(4u + vbShift);
    uint colStride = (colHdr >> 3u) & 60u;
    uint colBase = (colHdr >> 7u) & 0x01FFFFFCu;
    if (colStride == 0u)
        return false;
    outWord = vb.Load(colBase + v0 * colStride + vbShift);
    return true;
}

// Exact GTA VI 2D projected tree/foliage shadow-card alpha test (`1250dc0656b3c091.compute.hlsl:194-290`,
// `site0_commits`): projects camera-relative `hitPos` through the card's 32B (2 x float4) world-to-UV
// matrix in `t_RageShadowCards` (`roots[0]+21*32`), samples the 27-bit bindless card texture from
// `t_RageAttributes[attrIdx * 68 + 48]` (`roots[0]+1*32`), and tests `.y >= rawCutoff`.
inline bool RageShadowCardAlphaTest(uint instanceID, float3 hitPos, float rawCutoff)
{
    uint heapLim = RageViewHeapLimit();
    uint attrBytes = 0u;
    uint cardBytes = 0u;
    t_RageAttributes.GetDimensions(attrBytes);
    t_RageShadowCards.GetDimensions(cardBytes);
    uint attrIdx = (instanceID >> 10u) & 0x1FFFu;
    uint attrBase = attrIdx * 68u;
    if (heapLim <= 1024u || attrBase + 64u > attrBytes)
        return false;
    uint cardTexSlot = t_RageAttributes.Load(attrBase + 48u) & 0x07FFFFFFu;
    if (cardTexSlot < 16u || cardTexSlot >= heapLim)
        return false;
    uint cardIdx = (t_RageAttributes.Load(attrBase + 60u) >> 16u) + (instanceID & 0x3FFu);
    uint cardBase = cardIdx * 32u;
    if (cardBase + 32u > cardBytes)
        return false;
    float4 rowU = asfloat(t_RageShadowCards.Load4(cardBase + 0u));
    float4 rowV = asfloat(t_RageShadowCards.Load4(cardBase + 16u));
    float u = dot(rowU.xyz, hitPos) + rowU.w;
    float v = dot(rowV.xyz, hitPos) + rowV.w;
    if (!isfinite(u) || !isfinite(v))
        return false;
    Texture2D<float4> cardTex = ResourceDescriptorHeap[NonUniformResourceIndex(cardTexSlot)];
    float alpha = cardTex.SampleLevel(s_LinearClampSampler, float2(u, v), 0.0f).y;
    return alpha >= rawCutoff;
}

// Exact GTA VI non-opaque alpha test (`trace_shadow_rays.hlsli:148-165`, `1250dc0656b3c091:194-290`,
// `6d7fe7745ab9c6d8:1115-1485`).
inline bool RageAlphaTestCore(
    uint instanceID,
    uint instanceContribution,
    uint geometryIndex,
    uint triangleIndex,
    float2 bary,
    float mipLevel,
    bool isShadow,
    bool hasHitPos,
    float3 hitPos,
    bool allowImpostor = false,
    bool allowFarCard = false,
    bool allowCloseGlass = false)
{
    uint routeBase = RageRouteIndex(instanceContribution, geometryIndex) * 116u;
    uint word0 = t_RageRouting.Load(routeBase + 0u);
    uint routeFlags = t_RageRouting.Load(routeBase + 4u);
    float rawCutoff = asfloat(t_RageRouting.Load(routeBase + 84u));
    uint texSlot = t_RageRouting.Load(routeBase + 52u) & 0x07FFFFFFu;

    // Bit 5 (`0x20`) of `routeFlags` (`R[r]+4`) tags GTA VI's 2D projected tree shadow cards
    // (`1250dc0656b3c091:194`): evaluate exact world-to-UV projection on shadow rays and distant
    // (> 40 m) glass/water reflections, skip on close-range scatter.
    if ((routeFlags & 0x20u) != 0u)
    {
        if ((!isShadow && !allowFarCard) || !hasHitPos)
            return false;
        return RageShadowCardAlphaTest(instanceID, hitPos, rawCutoff);
    }
    if ((routeFlags & 0x110u) != 0u)
        return isShadow || allowImpostor;

    bool hasExplicitCutoff = (rawCutoff > 0.0f && isfinite(rawCutoff));
    // Always skip `0x1000` (MLO interior portal quads) and `0x0800` (`0x0C` synthetic quads)
    // alongside `0x3C000` glass (`f22a76fc @001E20..@002038`, `0x1455751E0`) when `0x08` is enabled.
    uint rejectMask = (isShadow && hasExplicitCutoff) ? 0x3D800u : 0x3DA00u;
    if (allowCloseGlass && (word0 & 0x4000u) != 0u)
    {
        // Close-range (`0.04..1.5 m`) textured or tinted glass props sitting on/next to a glass
        // tabletop (e.g. glass soap pump bottle on nightstand): accept for reflection without
        // turning clear architectural window panes into opaque walls!
        float gAlpha = f16tof32(t_RageRouting.Load(routeBase + 96u) >> 16u);
        if (texSlot >= 16u || (isfinite(gAlpha) && gAlpha > 0.15f))
            rejectMask &= ~0x4000u;
    }
    if ((word0 & rejectMask) != 0u)
        return false;
    if (word0 == 0u && rawCutoff == 0.0f && texSlot == 0u)
        return false;

    float cutoff = hasExplicitCutoff ? rawCutoff : (((instanceID & 0x800000u) != 0u) ? 0.15f : 0.0f);
    if (!(cutoff > 0.0f))
        return true;

    uint heapLim = RageViewHeapLimit();
    if (heapLim <= 1024u || texSlot < 16u || texSlot >= heapLim)
        return false;

    uint vbSlot, vbShift, v0, v1, v2;
    float2 uv;
    if (!RageDecodeTriIndices(routeBase, triangleIndex, vbSlot, vbShift, v0, v1, v2))
        return false;
    if (!RageComputeUV(routeBase, vbSlot, vbShift, v0, v1, v2, bary, uv))
        return false;

    Texture2D<float4> tex = ResourceDescriptorHeap[NonUniformResourceIndex(texSlot)];
    float alpha = tex.SampleLevel(s_MaterialSampler, uv, mipLevel).a;
    if (isShadow && alpha < 0.92f)
    {
        uint routeIdx = RageRouteIndex(instanceContribution, geometryIndex);
        RageMaterialSidecar sc = t_RageMaterialSidecar[routeIdx];
        if (((sc.pbrPacked0 & 65u) == 65u) && sc.diffuseSrvCheck == texSlot)
        {
            // Feathered ped alpha-card hair/beard/eyelashes: stochastic shadow transmittance
            // (`opacity = alpha * 0.50`) instead of a hard binary cutout shadow onto skin.
            float3 pKey = hasHitPos ? hitPos : float3(uv * 8.0f, (float)triangleIndex * 0.01f);
            uint3 q = asuint(int3(floor(pKey * 2048.0f)));
            uint h = q.x * 0x27d4eb2du ^ q.y * 0x165667b1u ^ q.z * 0x9e3779b9u
                   ^ (g_Const.ptConsts.frameIndex * 0x85ebca6bu)
                   ^ (g_MiniConst.params.x * 0x45d9f3bu)
                   ^ (triangleIndex * 0xc2b2ae35u);
            h = (h ^ (h >> 15u)) * 0x2c1b3c6du;
            h = (h ^ (h >> 12u)) * 0x297a2d39u;
            h ^= (h >> 15u);
            float u = (float)(h & 0x00FFFFFFu) * (1.0f / 16777216.0f);
            return u < (alpha * 0.65f);
        }
    }
    return alpha >= cutoff;
}

inline bool RageAlphaTest(
    uint instanceID,
    uint instanceContribution,
    uint geometryIndex,
    uint triangleIndex,
    float2 bary,
    float mipLevel,
    bool isShadow)
{
    return RageAlphaTestCore(instanceID, instanceContribution, geometryIndex, triangleIndex, bary, mipLevel, isShadow, false, float3(0.0f, 0.0f, 0.0f));
}

inline bool RageAlphaTestShadow(
    uint instanceID,
    uint instanceContribution,
    uint geometryIndex,
    uint triangleIndex,
    float2 bary,
    float mipLevel,
    float3 hitPos)
{
    return RageAlphaTestCore(instanceID, instanceContribution, geometryIndex, triangleIndex, bary, mipLevel, true, true, hitPos);
}

// Retail `6d7fe7745ab9c6d8` glass reflection alpha test: accepts `0x110` 3D tree/shrub impostors
// (shaded cleanly by `RageSampleTreeImpostorAlbedo`) and evaluates `0x20` mid-range coastal tree
// cards beyond 40 m while keeping close-range (< 40 m) shadow-only cards excluded.
inline bool RageAlphaTestGlass(
    uint instanceID,
    uint instanceContribution,
    uint geometryIndex,
    uint triangleIndex,
    float2 bary,
    float mipLevel,
    float3 hitPos,
    float rayT)
{
    return RageAlphaTestCore(
        instanceID, instanceContribution, geometryIndex, triangleIndex, bary, mipLevel,
        false, true, hitPos, true, rayT >= 40.0f, rayT >= 0.015f && rayT < 1.5f);
}

// Fetch exact world-space triangle vertices and geometric normal from Darner's `rt.rs` positions pool.
inline bool RageLoadTriangleVerticesW(
    uint instanceIndex,
    uint geometryIndex,
    uint triangleIndex,
    float3x4 objToWorld,
    out float3 outW0,
    out float3 outW1,
    out float3 outW2,
    out float3 outFaceN)
{
    outW0 = float3(0.0f, 0.0f, 0.0f);
    outW1 = float3(0.0f, 0.0f, 0.0f);
    outW2 = float3(0.0f, 0.0f, 0.0f);
    outFaceN = float3(0.0f, 0.0f, 1.0f);
    uint offBytes = 0u;
    t_RtInstanceOffsets.GetDimensions(offBytes);
    uint instLimit = offBytes >> 2u;
    if (instLimit == 0u || instanceIndex >= instLimit)
        return false;
    uint base = t_RtInstanceOffsets.Load(instanceIndex * 4u);
    if (base == 0xFFFFFFFFu)
        return false;
    uint geomCount = t_RtPositionsPool.Load(base);
    if (geometryIndex >= geomCount || geomCount > 65536u)
        return false;
    uint firstTri = t_RtPositionsPool.Load(base + 4u + geometryIndex * 4u);
    uint nextTri = t_RtPositionsPool.Load(base + 8u + geometryIndex * 4u);
    if (nextTri <= firstTri || triangleIndex >= (nextTri - firstTri))
        return false;
    uint triOff = base + (geomCount + 2u) * 4u + (firstTri + triangleIndex) * 36u;
    float3 p0 = asfloat(t_RtPositionsPool.Load3(triOff + 0u));
    float3 p1 = asfloat(t_RtPositionsPool.Load3(triOff + 12u));
    float3 p2 = asfloat(t_RtPositionsPool.Load3(triOff + 24u));
    outW0 = mul(objToWorld, float4(p0, 1.0f));
    outW1 = mul(objToWorld, float4(p1, 1.0f));
    outW2 = mul(objToWorld, float4(p2, 1.0f));
    float3 cr = cross(outW1 - outW0, outW2 - outW0);
    float len2 = dot(cr, cr);
    if (!all(isfinite(cr)) || len2 < 1e-12f)
        return false;
    outFaceN = cr * rsqrt(len2);
    return true;
}

inline bool RageLoadTriangleFaceNormal(
    uint instanceIndex,
    uint geometryIndex,
    uint triangleIndex,
    float3x4 objToWorld,
    out float3 outFaceN)
{
    float3 w0, w1, w2;
    return RageLoadTriangleVerticesW(instanceIndex, geometryIndex, triangleIndex, objToWorld, w0, w1, w2, outFaceN);
}

// Exact retail `billboard_nobump:CS_RaytracingResolve_a56bfb9c_Wrapped` (`7f05ddab771799a9`)
// 3D tree impostor surface decoder (`routeFlags & 0x130`):
//   - `t_RageAttributes[+12]`: 3D normal atlas (`rgb*2 - 1`, yaw-rotated by instance `(m00, m10)`)
//   - `t_RageAttributes[+16]`: `(Cb + 128/255, Cr + 128/255, smoothness, translucency)` (NOT RGB!)
//   - `t_RageAttributes[+48]`: `(depth, AO/opacity, Y_luma)`
//   - Fixed 8x8 atlas (`* 0.125`), exact O(1) 12x12 `triangleIndex % 288` UV for `0x10` cross-cards
//     and quad UV for `0x100` octahedral billboards, decoded via exact linear YCbCr -> RGB!
inline bool RageSampleTreeImpostorSurface(
    uint instanceIndex,
    uint geometryIndex,
    uint triangleIndex,
    float2 bary,
    float3x4 objToWorld,
    float3 rayDir,
    bool isBackFace,
    uint routeBase,
    float mipLevel,
    bool wantDetail,
    out float3 outAlb,
    out float3 outNormalW,
    out bool outHasNormal,
    out float outRoughness,
    out float outTranslucency,
    out float outAo,
    uint instIdOverride = 0xFFFFFFFFu)
{
    outAlb = float3(0.0f, 0.0f, 0.0f);
    outNormalW = float3(0.0f, 0.0f, 1.0f);
    outHasNormal = false;
    outRoughness = 0.65f;
    outTranslucency = 0.25f;
    outAo = 1.0f;

    uint heapLim = RageViewHeapLimit();
    if (heapLim <= 1024u)
        return false;
    uint routeFlags = t_RageRouting.Load(routeBase + 4u);
    if ((routeFlags & 0x130u) == 0u)
        return false;

    uint attrBytes = 0u;
    t_RageAttributes.GetDimensions(attrBytes);
    uint instID = (instIdOverride != 0xFFFFFFFFu)
        ? (instIdOverride & 0x00FFFFFFu)
        : (t_RageInstances.Load(instanceIndex * 64u + 48u) & 0x00FFFFFFu);
    uint entitySlot = (instID >> 10u) & 0x1FFFu;
    uint attrBase = entitySlot * 68u;
    if (attrBase + 52u > attrBytes)
        return false;

    uint normSlot   = t_RageAttributes.Load(attrBase + 12u) & 0x07FFFFFFu;
    uint chromaSlot = t_RageAttributes.Load(attrBase + 16u) & 0x07FFFFFFu;
    uint lumaSlot   = t_RageAttributes.Load(attrBase + 48u) & 0x07FFFFFFu;
    if (chromaSlot < 16u || chromaSlot >= heapLim || lumaSlot < 16u || lumaSlot >= heapLim)
        return false;

    uint r12 = t_RageRouting.Load(routeBase + 12u);
    float2 localUv = float2(0.5f, 0.45f);
    uint cellIdx = 0u;
    float sampleMip = wantDetail ? clamp(mipLevel, 1.0f, 2.0f) : max(mipLevel, 2.5f);

    if ((routeFlags & 0x100u) != 0u)
    {
        // Octahedral billboard quad (`2` triangles): `r12` = cell `0..63`.
        cellIdx = isBackFace ? ((r12 == 63u) ? 0u : 7u) : (r12 & 63u);
        sampleMip = wantDetail ? min(mipLevel, 1.0f) : max(mipLevel, 2.5f);
        if (wantDetail)
        {
            uint offBytes = 0u;
            t_RtInstanceOffsets.GetDimensions(offBytes);
            uint instLimit = offBytes >> 2u;
            if (instLimit > 0u && instanceIndex < instLimit)
            {
                uint base = t_RtInstanceOffsets.Load(instanceIndex * 4u);
                if (base != 0xFFFFFFFFu)
                {
                    uint geomCount = t_RtPositionsPool.Load(base);
                    if (geometryIndex < geomCount && geomCount <= 65536u)
                    {
                        uint firstTri = t_RtPositionsPool.Load(base + 4u + geometryIndex * 4u);
                        uint nextTri  = t_RtPositionsPool.Load(base + 8u + geometryIndex * 4u);
                        uint triCount = (nextTri > firstTri) ? (nextTri - firstTri) : 0u;
                        if (triCount > 0u && triangleIndex < triCount && triCount <= 8u)
                        {
                            uint triOff = base + (geomCount + 2u) * 4u + (firstTri + triangleIndex) * 36u;
                            float3 p0 = asfloat(t_RtPositionsPool.Load3(triOff + 0u));
                            float3 p1 = asfloat(t_RtPositionsPool.Load3(triOff + 12u));
                            float3 p2 = asfloat(t_RtPositionsPool.Load3(triOff + 24u));
                            float3 cr = cross(p1 - p0, p2 - p0);
                            float len2 = dot(cr, cr);
                            if (all(isfinite(cr)) && len2 > 1e-12f)
                            {
                                float3 objN = cr * rsqrt(len2);
                                float3 objT = cross(float3(0.0f, 0.0f, 1.0f), objN);
                                float tLen2 = dot(objT, objT);
                                objT = (tLen2 > 1e-8f) ? (objT * rsqrt(tLen2)) : float3(1.0f, 0.0f, 0.0f);
                                float uMin = min(dot(p0, objT), min(dot(p1, objT), dot(p2, objT)));
                                float uMax = max(dot(p0, objT), max(dot(p1, objT), dot(p2, objT)));
                                float zMin = min(p0.z, min(p1.z, p2.z));
                                float zMax = max(p0.z, max(p1.z, p2.z));
                                uint geomBase = base + (geomCount + 2u) * 4u + firstTri * 36u;
                                for (uint ti = 0u; ti < triCount; ++ti)
                                {
                                    uint o = geomBase + ti * 36u;
                                    float3 q0 = asfloat(t_RtPositionsPool.Load3(o + 0u));
                                    float3 q1 = asfloat(t_RtPositionsPool.Load3(o + 12u));
                                    float3 q2 = asfloat(t_RtPositionsPool.Load3(o + 24u));
                                    float qu0 = dot(q0, objT), qu1 = dot(q1, objT), qu2 = dot(q2, objT);
                                    uMin = min(uMin, min(qu0, min(qu1, qu2)));
                                    uMax = max(uMax, max(qu0, max(qu1, qu2)));
                                    zMin = min(zMin, min(q0.z, min(q1.z, q2.z)));
                                    zMax = max(zMax, max(q0.z, max(q1.z, q2.z)));
                                }
                                float w0 = 1.0f - bary.x - bary.y;
                                float3 p = p0 * w0 + p1 * bary.x + p2 * bary.y;
                                float u = saturate((dot(p, objT) - uMin) / max(uMax - uMin, 1e-4f));
                                if (isBackFace)
                                    u = 1.0f - u;
                                localUv = float2(u, saturate((zMax - p.z) / max(zMax - zMin, 1e-4f)));
                            }
                        }
                    }
                }
            }
        }
    }
    else if ((routeFlags & 0x10u) != 0u)
    {
        // Exact retail `billboard_nobump:000a50..000e68` O(1) 12x12 subdivided cross-card UV (`288` tris):
        cellIdx = (r12 == 0u) ? (isBackFace ? 63u : 0u) : (isBackFace ? 56u : 7u);
        if (wantDetail)
        {
            uint triLocal = triangleIndex % 288u;
            uint quadIdx = triLocal >> 1u;
            uint triInQuad = triLocal & 1u;
            uint row = quadIdx / 12u;
            uint col = quadIdx - row * 12u;
            float r0 = (float)row * (1.0f / 12.0f);
            float r1 = (float)(row + 1u) * (1.0f / 12.0f);
            float c0 = (float)col * (1.0f / 12.0f);
            float c1 = (float)(col + 1u) * (1.0f / 12.0f);
            float u0 = r0;
            float u1 = (triInQuad != 0u) ? r1 : r0;
            float u2 = r1;
            float v0 = 1.0f - ((triInQuad != 0u) ? c1 : c0);
            float v1 = 1.0f - c1;
            float v2 = 1.0f - c0;
            if (isBackFace)
            {
                u0 = 1.0f - u0;
                u1 = 1.0f - u1;
                u2 = 1.0f - u2;
            }
            float w0 = 1.0f - bary.x - bary.y;
            localUv = saturate(float2(
                u0 * w0 + u1 * bary.x + u2 * bary.y,
                v0 * w0 + v1 * bary.x + v2 * bary.y));
        }
    }
    else
    {
        // `0x20` shadow card fallback: octahedral direction cell on fixed 8x8 atlas.
        float3 v = -rayDir;
        v.z = max(v.z, 0.02f);
        v /= max(abs(v.x) + abs(v.y) + v.z, 1e-5f);
        float2 octUv = saturate(float2(v.x + v.y, v.x - v.y) * 0.5f + 0.5f);
        uint cx = min((uint)floor(octUv.x * 7.999f), 7u);
        uint cy = min((uint)floor(octUv.y * 7.999f), 7u);
        cellIdx = (cy << 3u) | cx;
    }

    uint cellX = cellIdx & 7u;
    uint cellY = cellIdx >> 3u;
    float2 atlasUv = (float2((float)cellX, (float)cellY) + localUv) * 0.125f;

    Texture2D<float4> chromaTex = ResourceDescriptorHeap[NonUniformResourceIndex(chromaSlot)];
    Texture2D<float4> lumaTex   = ResourceDescriptorHeap[NonUniformResourceIndex(lumaSlot)];
    float4 tex16 = chromaTex.SampleLevel(s_LinearClampSampler, atlasUv, sampleMip);
    float4 tex48 = lumaTex.SampleLevel(s_LinearClampSampler, atlasUv, sampleMip);
    if (!all(isfinite(tex16)) || !all(isfinite(tex48.rgb)))
        return false;

    // Exact retail YCbCr -> linear RGB (`billboard_nobump:000f48..000fb8` / `001490..001500`):
    float Cb = tex16.r - 0.5019608f; // -128.0 / 255.0
    float Cr = tex16.g - 0.5019608f; // -128.0 / 255.0
    float Y  = tex48.b;
    outAlb = saturate(float3(
        Y + 1.400f * Cr,
        Y - 0.343f * Cb - 0.711f * Cr,
        Y + 1.765f * Cb));
    outRoughness = clamp(1.0f - tex16.b, 0.35f, 0.96f);
    outTranslucency = saturate(tex16.a);
    outAo = saturate(tex48.g);

    if (wantDetail && normSlot >= 16u && normSlot < heapLim)
    {
        Texture2D<float4> normTex = ResourceDescriptorHeap[NonUniformResourceIndex(normSlot)];
        float3 nObj = normTex.SampleLevel(s_LinearClampSampler, atlasUv, sampleMip).rgb * 2.0f - 1.0f;
        if (all(isfinite(nObj)) && (abs(nObj.x) + abs(nObj.y) + abs(nObj.z)) > 1e-3f)
        {
            nObj = normalize(nObj);
            float2 yawVec = float2(objToWorld._m00, objToWorld._m10);
            float yLen2 = dot(yawVec, yawVec);
            float2 cs = (yLen2 > 1e-8f) ? (yawVec * rsqrt(yLen2)) : float2(1.0f, 0.0f);
            float3 nW = float3(nObj.x * cs.x - nObj.y * cs.y, nObj.x * cs.y + nObj.y * cs.x, nObj.z);
            if (all(isfinite(nW)))
            {
                outNormalW = nW;
                outHasNormal = true;
            }
        }
    }
    return true;
}

#endif // __RAGE_GEOMETRY_V2_HLSLI__

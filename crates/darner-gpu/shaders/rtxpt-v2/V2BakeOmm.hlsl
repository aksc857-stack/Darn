// RTXPT v2 DXR 1.2 Hardware Opacity Micromap (OMM) GPU Baker (`V2BakeOmm.hlsl`).
//
// Evaluates GTA VI's exact RAGE bindless alpha-test textures (`RageGeometry.hlsli`) across every
// non-opaque triangle of a static foliage/fence BLAS along the standard DXR 1.2 Bird Curve,
// emitting 4-state `OC1_4_STATE` micro-triangle masks (`Transparent`, `Opaque`, `UnknownTransparent`,
// `UnknownOpaque`) plus per-triangle special-index collapsing (`-1`..`-4`).
// Supports `OmmForce2State` (`g_Flags & 1`) matching upstream RTXPT v1.9.0's `PerformancePreset`.

cbuffer BakeOmmConstants : register(b0)
{
    uint g_TriCount;        // Triangles in this geometry
    uint g_OmmBaseIdx;      // Base index into u_OmmDesc & u_OmmIndex (or header byte offset in copy mode)
    uint g_OmmByteStride;   // Bytes per OMM in u_OmmInput (4 for subdiv=2, 16 for subdiv=3)
    uint g_SubdivLevel;     // 0 = vertex copy mode; 2 = 16 micro-tris; 3 = 64 micro-tris
    uint g_RouteIndex;      // (instanceContribution + geometryIndex) & 0x3FFF
    uint g_InstanceId;      // InstanceID (bit 23 = 0x800000 foliage default cutoff)
    uint g_ViewHeapLimit;   // Bound host descriptor heap limit
    uint g_Flags;           // bit 0: force 2-state resolution (OmmForce2State)
};

ByteAddressBuffer   t_RageRouting   : register(t0);
ByteAddressBuffer   t_ViewShifts    : register(t1);
RWByteAddressBuffer u_OmmInput      : register(u0);
RWByteAddressBuffer u_OmmDesc       : register(u1);
RWByteAddressBuffer u_OmmIndex      : register(u2);
RWByteAddressBuffer u_PositionsPool : register(u3);
RWByteAddressBuffer u_VertexOut     : register(u4);

SamplerState s_MaterialSampler : register(s0);

static const uint OMM_STATE_TRANSPARENT         = 0u;
static const uint OMM_STATE_OPAQUE              = 1u;
static const uint OMM_STATE_UNKNOWN_TRANSPARENT = 2u;
static const uint OMM_STATE_UNKNOWN_OPAQUE      = 3u;

static const uint OMM_SPECIAL_TRANSPARENT       = 0xFFFFFFFFu; // -1
static const uint OMM_SPECIAL_OPAQUE            = 0xFFFFFFFEu; // -2
static const uint OMM_SPECIAL_UNKNOWN_TRANS     = 0xFFFFFFFDu; // -3
static const uint OMM_SPECIAL_UNKNOWN_OPAQUE    = 0xFFFFFFFCu; // -4
static const uint OMM_FORMAT_OC1_4_STATE        = 2u;

// Standard DXR 1.2 / VK_EXT_opacity_micromap Bird Curve barycentric decoder (MIT, NVIDIA OMM SDK).
inline uint OmmExtractEvenBits(uint x)
{
    x &= 0x55555555u;
    x = (x | (x >> 1u)) & 0x33333333u;
    x = (x | (x >> 2u)) & 0x0F0F0F0Fu;
    x = (x | (x >> 4u)) & 0x00FF00FFu;
    x = (x | (x >> 8u)) & 0x0000FFFFu;
    return x;
}

inline uint OmmPrefixEor(uint x)
{
    x ^= x >> 1u;
    x ^= x >> 2u;
    x ^= x >> 4u;
    x ^= x >> 8u;
    return x;
}

inline void OmmIndexToBarycentrics(uint index, uint subdivLevel, out float2 b0, out float2 b1, out float2 b2)
{
    uint bEven = OmmExtractEvenBits(index);
    uint bOdd  = OmmExtractEvenBits(index >> 1u);
    uint fx = OmmPrefixEor(bEven);
    uint fy = OmmPrefixEor(bEven & ~bOdd);
    uint t  = fy ^ bOdd;

    uint mask = (1u << subdivLevel) - 1u;
    uint iu = ((fx & ~t) | (bEven & ~t) | (~bEven & ~fx & t)) & mask;
    uint iv = (fy ^ bEven) & mask;
    uint iw = ((~fx & ~t) | (bEven & ~t) | (~bEven & fx & t)) & mask;

    bool upright = (((iu & 1u) ^ (iv & 1u) ^ (iw & 1u)) != 0u);
    if (!upright)
    {
        iu += 1u;
        iv += 1u;
    }

    float levelScale = asfloat((127u - subdivLevel) << 23u);
    float du = upright ? levelScale : -levelScale;
    float dv = upright ? levelScale : -levelScale;
    float u = (float)iu * levelScale;
    float v = (float)iv * levelScale;

    b0 = float2(u, v);
    b1 = float2(u + du, v);
    b2 = float2(u, v + dv);
}

inline void WriteDesc(uint ommIdx, uint byteOffset, uint subdivLevel)
{
    uint word1 = (subdivLevel & 0xFFFFu) | (OMM_FORMAT_OC1_4_STATE << 16u);
    u_OmmDesc.Store2(ommIdx * 8u, uint2(byteOffset, word1));
}

[numthreads(64, 1, 1)]
void main(uint3 tid : SV_DispatchThreadID)
{
    uint tri = tid.x;
    if (tri >= g_TriCount)
        return;

    // Mode 0 (`g_SubdivLevel == 0`): copy triangle vertices out of `rt::positions_pool` (permanently UAV)
    // into our private `u_VertexOut` scratch buffer so `positions_pool` never transitions across queues.
    if (g_SubdivLevel == 0u)
    {
        uint srcOff = g_OmmBaseIdx + tri * 36u;
        uint dstOff = tri * 36u;
        u_VertexOut.Store3(dstOff, u_PositionsPool.Load3(srcOff));
        u_VertexOut.Store3(dstOff + 12u, u_PositionsPool.Load3(srcOff + 12u));
        u_VertexOut.Store3(dstOff + 24u, u_PositionsPool.Load3(srcOff + 24u));
        return;
    }

    uint ommIdx = g_OmmBaseIdx + tri;
    uint byteOff = ommIdx * g_OmmByteStride;
    WriteDesc(ommIdx, byteOff, g_SubdivLevel);

    // Unpatched or culled submit-time route: never bake against a stale routing slot.
    if (g_RouteIndex == 0xFFFFFFFFu)
    {
        u_OmmIndex.Store(ommIdx * 4u, OMM_SPECIAL_UNKNOWN_OPAQUE);
        return;
    }

    uint routeBase  = (g_RouteIndex & 0x3FFFu) * 116u;
    uint word0      = t_RageRouting.Load(routeBase + 0u);
    uint routeFlags = t_RageRouting.Load(routeBase + 4u);
    float rawCutoff = asfloat(t_RageRouting.Load(routeBase + 84u));
    uint texSlot    = t_RageRouting.Load(routeBase + 52u) & 0x07FFFFFFu;

    // Match `RageGeometry.hlsli:160`: tree impostor cards (`routeFlags & 0x130`) return `isShadow`,
    // so keep them `UNKNOWN_OPAQUE` (0 bytes, hardware AnyHit on scatter rays, opaque on 2-state shadows).
    if ((routeFlags & 0x130u) != 0u)
    {
        u_OmmIndex.Store(ommIdx * 4u, OMM_SPECIAL_UNKNOWN_OPAQUE);
        return;
    }

    bool hasExplicitCutoff = (rawCutoff > 0.0f && isfinite(rawCutoff));
    uint shadowRejectMask  = hasExplicitCutoff ? 0x3C000u : 0x3DA00u;
    if ((word0 & shadowRejectMask) != 0u)
    {
        // Keep glass (`0x4000`), portal/synthetic quads, and tinted props as `UNKNOWN_TRANSPARENT`
        // so 4-state `NEE-AT`/`Reference` still invoke `AnyHit` cleanly while 2-state shadows skip them.
        u_OmmIndex.Store(ommIdx * 4u, OMM_SPECIAL_UNKNOWN_TRANS);
        return;
    }
    if (word0 == 0u && rawCutoff == 0.0f && texSlot == 0u)
    {
        // Unpopulated routing slot: never delete geometry with `OMM_SPECIAL_TRANSPARENT`; fall back to `AnyHit`.
        u_OmmIndex.Store(ommIdx * 4u, OMM_SPECIAL_UNKNOWN_OPAQUE);
        return;
    }

    // Shadow-only cards (`0x1A00`) are rejected by primary/scatter (`0x3DA00`) and accepted by shadows (`0x3C000`).
    // BUG-32: Alpha-tested cutout meshes (`word0 & 0x100`) without an explicit `rawCutoff` or foliage bit 23
    // must NEVER bake to `OMM_SPECIAL_OPAQUE` (which turns cutout bush leaf cards into solid opaque boxes!);
    // keep them `OMM_SPECIAL_UNKNOWN_OPAQUE` so hardware AnyHit evaluates their alpha cutout cleanly.
    bool shadowOnlyCard = hasExplicitCutoff && ((word0 & 0x1A00u) != 0u);
    bool isCutoutBucket = ((word0 & 0x100u) != 0u);
    // BUG-52: Only apply the `0.15` default foliage cutoff when the sub-geometry is actually
    // alpha-cutout (`isCutoutBucket`, `word0 & 0x100`) — never leak `0.15` onto solid tree trunks!
    float cutoff = hasExplicitCutoff
        ? rawCutoff
        : ((isCutoutBucket && (g_InstanceId & 0x800000u) != 0u) ? 0.15f : 0.0f);
    if (!(cutoff > 0.0f))
    {
        u_OmmIndex.Store(ommIdx * 4u, (shadowOnlyCard || isCutoutBucket) ? OMM_SPECIAL_UNKNOWN_OPAQUE : OMM_SPECIAL_OPAQUE);
        return;
    }

    if (g_ViewHeapLimit <= 1024u || texSlot < 16u || texSlot >= g_ViewHeapLimit)
    {
        u_OmmIndex.Store(ommIdx * 4u, OMM_SPECIAL_UNKNOWN_OPAQUE);
        return;
    }

    uint2 slotPair = t_RageRouting.Load2(routeBase + 12u);
    uint ibSlot = slotPair.x & 0x07FFFFFFu;
    uint vbSlot = slotPair.y & 0x07FFFFFFu;
    if (ibSlot < 16u || ibSlot >= g_ViewHeapLimit || vbSlot < 16u || vbSlot >= g_ViewHeapLimit)
    {
        u_OmmIndex.Store(ommIdx * 4u, OMM_SPECIAL_UNKNOWN_OPAQUE);
        return;
    }

    uint vbShift = t_ViewShifts.Load(vbSlot * 4u);
    if ((vbShift & 0x80u) != 0u)
    {
        u_OmmIndex.Store(ommIdx * 4u, OMM_SPECIAL_UNKNOWN_OPAQUE);
        return;
    }

    uint ibShift = t_ViewShifts.Load(ibSlot * 4u);
    uint ibFlags = t_RageRouting.Load(routeBase + 24u);
    uint idx0 = 0u, idx1 = 0u, idx2 = 0u;
    bool decodedPacked = false;
    if ((ibShift & 0x80u) == 0u)
    {
        ByteAddressBuffer ib = ResourceDescriptorHeap[NonUniformResourceIndex(ibSlot)];
        uint2 hdr = ib.Load2(ibShift);
        if (hdr.y > 0u && hdr.y != g_TriCount)
        {
            // Packed IB triangle count disagrees with BLAS geometry: route mismatch -> safe AnyHit fallback.
            u_OmmIndex.Store(ommIdx * 4u, OMM_SPECIAL_UNKNOWN_OPAQUE);
            return;
        }
        if (hdr.y > 0u && tri < hdr.y)
        {
            uint triArrayOff = ((hdr.x << 4u) & 0x1FFFF0u) | 12u;
            uint triWord = ib.Load(triArrayOff + (tri << 2u) + ibShift);
            uint blkOff = 12u + ((triWord >> 17u) & 0x7FF0u);
            uint2 blk = ib.Load2(blkOff + ibShift);
            uint idxBaseByte = triArrayOff + (hdr.y << 2u) + ((((blk.x << 2u) & 0x10000u) | (blk.y & 0xFFFFu)) << 1u);
            uint off0 = idxBaseByte + ((triWord << 1u) & 0xFEu);
            uint off1 = idxBaseByte + ((triWord >> 6u) & 0xFEu);
            uint off2 = idxBaseByte + ((triWord >> 13u) & 0xFEu);
            uint w0r = ib.Load((off0 & 0x7FFFFFFCu) + ibShift);
            uint w1r = ib.Load((off1 & 0x7FFFFFFCu) + ibShift);
            uint w2r = ib.Load((off2 & 0x7FFFFFFCu) + ibShift);
            idx0 = ((off0 & 2u) != 0u) ? (w0r >> 16u) : (w0r & 0xFFFFu);
            idx1 = ((off1 & 2u) != 0u) ? (w1r >> 16u) : (w1r & 0xFFFFu);
            idx2 = ((off2 & 2u) != 0u) ? (w2r >> 16u) : (w2r & 0xFFFFu);
            decodedPacked = true;
        }
    }
    if (!decodedPacked)
    {
        if ((ibFlags & 0x80000000u) != 0u)
        {
            u_OmmIndex.Store(ommIdx * 4u, OMM_SPECIAL_UNKNOWN_OPAQUE);
            return;
        }
        Buffer<uint> ibTyped = ResourceDescriptorHeap[NonUniformResourceIndex(ibSlot)];
        uint baseIdx = (ibFlags & 0x7FFFFFFFu) + tri * 3u;
        idx0 = ibTyped.Load(baseIdx);
        idx1 = ibTyped.Load(baseIdx + 1u);
        idx2 = ibTyped.Load(baseIdx + 2u);
        if ((idx0 | idx1 | idx2) == 0u)
        {
            u_OmmIndex.Store(ommIdx * 4u, OMM_SPECIAL_UNKNOWN_OPAQUE);
            return;
        }
    }

    bool swapWinding = ((routeFlags >> 6u) & 1u) != 0u;
    uint v0 = swapWinding ? idx2 : idx0;
    uint v1 = idx1;
    uint v2 = swapWinding ? idx0 : idx2;

    ByteAddressBuffer vb = ResourceDescriptorHeap[NonUniformResourceIndex(vbSlot)];
    uint uvHdr = vb.Load(12u + vbShift);
    uint uvFmt = uvHdr & 15u;
    uint uvStride = (uvHdr >> 3u) & 60u;
    uint uvBase = (uvHdr >> 7u) & 0x01FFFFFCu;
    if (uvStride == 0u)
    {
        u_OmmIndex.Store(ommIdx * 4u, OMM_SPECIAL_UNKNOWN_OPAQUE);
        return;
    }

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
        {
            u_OmmIndex.Store(ommIdx * 4u, OMM_SPECIAL_UNKNOWN_OPAQUE);
            return;
        }
        uint p0 = vb.Load(baseWithShift + v0 * uvStride);
        uint p1 = vb.Load(baseWithShift + v1 * uvStride);
        uint p2 = vb.Load(baseWithShift + v2 * uvStride);
        float k = uvScale * (1.0f / 32767.0f);
        uv0 = float2((float)(int(p0 << 16u) >> 16), (float)(int(p0) >> 16)) * k;
        uv1 = float2((float)(int(p1 << 16u) >> 16), (float)(int(p1) >> 16)) * k;
        uv2 = float2((float)(int(p2 << 16u) >> 16), (float)(int(p2) >> 16)) * k;
    }

    float4 sb = asfloat(t_RageRouting.Load4(routeBase + 68u));
    if (all(isfinite(sb)) && (abs(sb.x) > 1e-6f || abs(sb.y) > 1e-6f))
    {
        uv0 = uv0 * sb.xy + sb.zw;
        uv1 = uv1 * sb.xy + sb.zw;
        uv2 = uv2 * sb.xy + sb.zw;
    }
    if (!all(isfinite(uv0)) || !all(isfinite(uv1)) || !all(isfinite(uv2)))
    {
        u_OmmIndex.Store(ommIdx * 4u, OMM_SPECIAL_UNKNOWN_OPAQUE);
        return;
    }

    Texture2D<float4> tex = ResourceDescriptorHeap[NonUniformResourceIndex(texSlot)];
    uint texW = 1u, texH = 1u, texMips = 1u;
    tex.GetDimensions(0u, texW, texH, texMips);
    float2 texDims = float2((float)max(texW, 1u), (float)max(texH, 1u));
    float triTexelSpan = max(
        length((uv1 - uv0) * texDims),
        max(length((uv2 - uv1) * texDims), length((uv0 - uv2) * texDims)));
    if (triTexelSpan < 1e-4f && (g_InstanceId & 0x800000u) == 0u)
    {
        // Guard degenerate zero-span UVs on non-foliage props against collapsing solid geometry to transparent.
        u_OmmIndex.Store(ommIdx * 4u, OMM_SPECIAL_UNKNOWN_OPAQUE);
        return;
    }
    float microTexelSpan = triTexelSpan / (float)(1u << g_SubdivLevel);
    float mip = clamp(log2(max(microTexelSpan * 0.5f, 1.0f)), 0.0f, max((float)texMips - 1.0f, 0.0f));

    bool force2State = (g_Flags & 1u) != 0u;
    uint numMicro = 1u << (2u * g_SubdivLevel);
    uint numWords = numMicro >> 4u;
    bool allOpaque = true;
    bool allTransparent = true;

    for (uint wIdx = 0u; wIdx < numWords; ++wIdx)
    {
        uint packed = 0u;
        for (uint slot = 0u; slot < 16u; ++slot)
        {
            uint mIdx = wIdx * 16u + slot;
            float2 b0, b1, b2;
            OmmIndexToBarycentrics(mIdx, g_SubdivLevel, b0, b1, b2);
            float2 bc = (b0 + b1 + b2) * (1.0f / 3.0f);

            float2 t0 = uv0 * (1.0f - b0.x - b0.y) + uv1 * b0.x + uv2 * b0.y;
            float2 t1 = uv0 * (1.0f - b1.x - b1.y) + uv1 * b1.x + uv2 * b1.y;
            float2 t2 = uv0 * (1.0f - b2.x - b2.y) + uv1 * b2.x + uv2 * b2.y;
            float2 tc = uv0 * (1.0f - bc.x - bc.y) + uv1 * bc.x + uv2 * bc.y;

            float a0 = tex.SampleLevel(s_MaterialSampler, t0, 0.0f).a;
            float a1 = tex.SampleLevel(s_MaterialSampler, t1, 0.0f).a;
            float a2 = tex.SampleLevel(s_MaterialSampler, t2, 0.0f).a;
            float ac = tex.SampleLevel(s_MaterialSampler, tc, 0.0f).a;
            float aMacro = (mip > 0.25f) ? tex.SampleLevel(s_MaterialSampler, tc, mip).a : ac;
            float aMin = min(min(a0, a1), min(a2, min(ac, aMacro)));
            float aMax = max(max(a0, a1), max(a2, max(ac, aMacro)));

            // BUG-52: On coarse micro-tris (`microTexelSpan > 8.0`, mid/far static trees at 24-220 m),
            // 4 corner+center mip-0 taps easily miss thin pine needles/palm fronds and punch permanent
            // `OMM_STATE_TRANSPARENT` holes! Only bake hard `OPAQUE`/`TRANSPARENT` when `microTexelSpan <= 8.0f`,
            // and fall back to `UNKNOWN_*` (exact AnyHit) on wider triangles unless `aMacro` agrees strongly.
            uint state;
            if (aMin >= cutoff + 0.08f && microTexelSpan <= 12.0f)
            {
                state = shadowOnlyCard ? OMM_STATE_UNKNOWN_OPAQUE : OMM_STATE_OPAQUE;
                if (shadowOnlyCard)
                    allOpaque = false;
                allTransparent = false;
            }
            else if (aMax < cutoff - 0.08f && microTexelSpan <= 8.0f)
            {
                state = OMM_STATE_TRANSPARENT;
                allOpaque = false;
            }
            else
            {
                uint above = (uint)(a0 >= cutoff) + (uint)(a1 >= cutoff) + (uint)(a2 >= cutoff) + (uint)(ac >= cutoff) + (uint)(aMacro >= cutoff);
                if (force2State && !shadowOnlyCard && microTexelSpan <= 8.0f)
                {
                    state = (above >= 2u) ? OMM_STATE_OPAQUE : OMM_STATE_TRANSPARENT;
                    if (state == OMM_STATE_OPAQUE)
                        allTransparent = false;
                    else
                        allOpaque = false;
                }
                else
                {
                    state = (above >= 2u) ? OMM_STATE_UNKNOWN_OPAQUE : OMM_STATE_UNKNOWN_TRANSPARENT;
                    allOpaque = false;
                    allTransparent = false;
                }
            }
            packed |= (state << (slot * 2u));
        }
        u_OmmInput.Store(byteOff + wIdx * 4u, packed);
    }

    if (allOpaque)
        u_OmmIndex.Store(ommIdx * 4u, OMM_SPECIAL_OPAQUE);
    else if (allTransparent && (g_InstanceId & 0x800000u) != 0u)
        u_OmmIndex.Store(ommIdx * 4u, OMM_SPECIAL_TRANSPARENT);
    else if (allTransparent)
        u_OmmIndex.Store(ommIdx * 4u, OMM_SPECIAL_UNKNOWN_OPAQUE);
    else
        u_OmmIndex.Store(ommIdx * 4u, ommIdx);
}

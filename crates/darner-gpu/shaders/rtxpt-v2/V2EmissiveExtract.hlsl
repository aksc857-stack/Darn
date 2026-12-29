// RTXPT v2 100% GPU Emissive-Mesh Direct NEE-AT Extractor (`V2EmissiveExtract.hlsl`).
// Extracts live emissive SceneBVH triangles (Source A: `t_EntityEmissive` + sidecar `emissiveSrv`,
// Source B: `word0 & 0x4000` emissive glass/neon/taillights) directly into `u_LightsBuf` /
// `u_LightsExBuf` as upstream `kTriangle` lights (`IesProfileIndex == 0` -> `LightSampleableByBSDF = true`
// for exact unbiased MIS) and populates a 32 KiB O(1) lookup hash `u_EmissiveGeomHash` (`t65`)
// plus GPU ping-pong temporal remap (`u_RemapC2P` / `u_RemapP2C`) with zero CPU readback.

#define NON_PATH_TRACING_PASS 1
#include "PathTracer/Config.h"
#include "PathTracer/Utils/Math/MathConstants.hlsli"
#include "PathTracer/Utils/Math/MathHelpers.hlsli"
#include "PathTracer/Lighting/LightingTypes.hlsli"
#include "PathTracer/Lighting/PolymorphicLightPTConfig.h"
#include "PathTracer/Lighting/PolymorphicLight.hlsli"

static const uint EMISSIVE_HASH_SIZE     = 2048u;
static const uint EMISSIVE_HASH_MASK     = 2047u;
static const uint EMISSIVE_MAX_TASKS     = 512u;
static const uint EMISSIVE_MAX_GEOM_TRIS = 512u;
static const uint EMISSIVE_INVALID_IDX   = 0xFFFFFFFFu;

struct RageMaterialSidecar
{
    uint bumpSrv;
    uint specSrv;
    uint emissiveSrv;
    uint spec2Srv;
    uint tintSrv;
    uint shaderTypeFlags;
    uint pbrPacked0;
    uint diffuseSrvCheck;
};

struct EmissiveGeomHashEntry
{
    uint instAndGeom;    // (instanceIndex << 10) | (geometryIndex & 0x3FF), 0xFFFFFFFF = empty
    uint baseLightIndex; // lightIndex of primitiveIndex == 0 in [TriLightOffset .. TotalLights)
    uint triCount;       // contiguous emitted triangles (0..256)
    uint stableGeomHash; // world-space stable hash for temporal c2p/p2c remap
};

struct EmissiveGeomTask
{
    uint   instIdx;
    uint   geomIdx;
    uint   routeIdx;
    uint   triBaseByte;    // byte offset of triangle 0 in `t_RtPositionsPool`
    uint   triCount;       // 1..256
    uint   dstLightBase;   // g_TriLightOffset + dstOff
    uint   emTexSrv;       // live emissive texture SRV (>= 16) or 0 for constant tint
    uint   stableGeomHash; // world-space stable hash
    float3 baseRad;        // linear pre-exposed radiance multiplier
    uint   flags;          // bit 0 = flipWinding, bit 1 = isGlass
};

cbuffer EmissiveExtractConsts : register(b0)
{
    uint  g_InstCount;          // live TLAS instance count (clamped <= 16384)
    uint  g_TriLightOffset;     // ENVMAP_QT_TOTAL_NODES + analyticCount
    uint  g_MaxEmissiveTris;    // 4096
    uint  g_PreExpBits;         // asuint(pre_exp)
    uint  g_EmStride;           // `t_EntityEmissive` stride in bytes
    uint  g_EmShiftBytes;       // 16B-aligned dword shift * 4
    uint  g_ViewHeapLimit;      // live `view_heap.count()`
    uint  g_Flags;              // bit0=hasSidecar, bit1=hasEntityEmissive, bit2=enableExtract, bit3=hasPrevHistory
    float g_CamWorldX;          // world camera eye X (for stable world-space hashing)
    float g_CamWorldY;
    float g_CamWorldZ;
    uint  g_HistoricTotalLights;// previous frame total light count (bounds-check for `u_RemapP2C`)
    uint  g_PrevTriOffset;      // previous frame triangle light start offset (guards analytic `p2c`)
    uint  g_Pad0;
    uint  g_Pad1;
    uint  g_Pad2;
};

// RP 1: direct reuse of the submit-patched `base_slot + OFF_SRV` table (`t0..t42`)
ByteAddressBuffer                      t_RageRouting         : register(t1);
ByteAddressBuffer                      t_RageInstances       : register(t2);
ByteAddressBuffer                      t_RageAttributes      : register(t3);
ByteAddressBuffer                      t_ViewShifts          : register(t4);
ByteAddressBuffer                      t_RtPositionsPool     : register(t5);
ByteAddressBuffer                      t_RtInstanceOffsets   : register(t7);
StructuredBuffer<RageMaterialSidecar>  t_RageMaterialSidecar : register(t8);
ByteAddressBuffer                      t_EntityTintTable     : register(t39);

// RP 2: direct reuse of the submit-patched `base_slot + OFF_MAT_TABLES` table (`t49..t65`)
ByteAddressBuffer                      t_EntityEmissive      : register(t54);

// RP 3: ping-pong previous-frame stable geometry hash (`t70`)
StructuredBuffer<EmissiveGeomHashEntry> t_PrevStableHash     : register(t70);

// RP 4: extractor & LightsBaker output UAVs (`u0..u7`)
RWStructuredBuffer<PolymorphicLightInfo>   u_LightsBuf         : register(u0);
RWStructuredBuffer<PolymorphicLightInfoEx> u_LightsExBuf       : register(u1);
RWBuffer<uint>                             u_RemapC2P          : register(u2);
RWBuffer<uint>                             u_RemapP2C          : register(u3);
RWStructuredBuffer<EmissiveGeomHashEntry>  u_EmissiveGeomHash  : register(u4);
RWStructuredBuffer<EmissiveGeomHashEntry>  u_CurrStableHash    : register(u5);
RWStructuredBuffer<EmissiveGeomTask>       u_EmissiveGeomList  : register(u6);
RWBuffer<uint>                             u_EmissiveCounters  : register(u7);

SamplerState s_MaterialSampler : register(s0);

inline uint ExtractMixHash(uint x)
{
    x ^= x >> 16u;
    x *= 0x7FEB352Du;
    x ^= x >> 15u;
    x *= 0x846CA68Bu;
    x ^= x >> 16u;
    return x;
}

inline bool ExtractLookupSidecar(uint routeIdx, uint diffuseSrv, out RageMaterialSidecar outSc)
{
    outSc = t_RageMaterialSidecar[routeIdx & 0x3FFFu];
    if (((outSc.pbrPacked0 & 1u) != 0u) && outSc.diffuseSrvCheck == diffuseSrv)
        return true;
    if (diffuseSrv >= 16u)
    {
        uint base = (diffuseSrv * 2654435761u) & 65535u;
        [unroll]
        for (uint p = 0u; p < 8u; ++p)
        {
            RageMaterialSidecar cand = t_RageMaterialSidecar[16384u + ((base + p) & 65535u)];
            if (cand.diffuseSrvCheck == 0u)
                break;
            if (((cand.pbrPacked0 & 1u) != 0u) && cand.diffuseSrvCheck == diffuseSrv)
            {
                outSc = cand;
                return true;
            }
        }
    }
    return false;
}

inline bool ExtractDecodeTriUVs(
    uint routeBase,
    uint triangleIndex,
    out float2 outUv0,
    out float2 outUv1,
    out float2 outUv2)
{
    outUv0 = float2(0.0f, 0.0f);
    outUv1 = float2(0.0f, 0.0f);
    outUv2 = float2(0.0f, 0.0f);
    if (g_ViewHeapLimit <= 1024u)
        return false;

    uint2 slots = t_RageRouting.Load2(routeBase + 12u);
    uint ibSlot = slots.x & 0x07FFFFFFu;
    uint vbSlot = slots.y & 0x07FFFFFFu;
    if (ibSlot < 16u || ibSlot >= g_ViewHeapLimit || vbSlot < 16u || vbSlot >= g_ViewHeapLimit)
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

    ByteAddressBuffer vb = ResourceDescriptorHeap[NonUniformResourceIndex(vbSlot)];
    uint uvHdr = vb.Load(12u + vbShift);
    uint uvFmt = uvHdr & 15u;
    uint uvStride = (uvHdr >> 3u) & 60u;
    uint uvBase = (uvHdr >> 7u) & 0x01FFFFFCu;
    if (uvStride == 0u)
        return false;

    uint baseWithShift = uvBase + vbShift;
    float2 uv0, uv1, uv2;
    if (uvFmt == 2u)
    {
        uv0 = asfloat(vb.Load2(baseWithShift + idx0 * uvStride));
        uv1 = asfloat(vb.Load2(baseWithShift + idx1 * uvStride));
        uv2 = asfloat(vb.Load2(baseWithShift + idx2 * uvStride));
    }
    else
    {
        float uvScale = asfloat(vb.Load(124u + vbShift));
        if (!isfinite(uvScale) || abs(uvScale) > 1e6f)
            return false;
        uint p0 = vb.Load(baseWithShift + idx0 * uvStride);
        uint p1 = vb.Load(baseWithShift + idx1 * uvStride);
        uint p2 = vb.Load(baseWithShift + idx2 * uvStride);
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
    if (!all(isfinite(uv0)) || !all(isfinite(uv1)) || !all(isfinite(uv2)))
        return false;
    outUv0 = uv0;
    outUv1 = uv1;
    outUv2 = uv2;
    return true;
}

// Pass 0: Clear hash tables, counters, and zero all reserved emissive-triangle slots.
// Dispatched with `div_ceil(max(g_MaxEmissiveTris, EMISSIVE_HASH_SIZE), 64)` groups.
[numthreads(64, 1, 1)]
void V2ClearEmissiveTrisCS(uint tid : SV_DispatchThreadID)
{
    if (tid < 4u)
        u_EmissiveCounters[tid] = 0u;

    if (tid < EMISSIVE_HASH_SIZE)
    {
        EmissiveGeomHashEntry empty;
        empty.instAndGeom = EMISSIVE_INVALID_IDX;
        empty.baseLightIndex = 0u;
        empty.triCount = 0u;
        empty.stableGeomHash = 0u;
        u_EmissiveGeomHash[tid] = empty;
        u_CurrStableHash[tid] = empty;
    }

    if (tid < g_MaxEmissiveTris)
    {
        uint dstIdx = g_TriLightOffset + tid;
        u_LightsBuf[dstIdx] = (PolymorphicLightInfo)0;
        PolymorphicLightInfoEx ex = (PolymorphicLightInfoEx)0;
        ex.ClusterIndexAndCount = EMISSIVE_INVALID_IDX;
        ex.IesProfileIndex = 0u;
        u_LightsExBuf[dstIdx] = ex;
        u_RemapC2P[dstIdx] = EMISSIVE_INVALID_IDX;
    }
}

// Pass 1: Scan active near-camera TLAS instances for live emissive geometries (Sources A & B).
// Dispatched with `div_ceil(g_InstCount, 64)` groups.
[numthreads(64, 1, 1)]
void V2ScanEmissiveGeomsCS(uint instIdx : SV_DispatchThreadID)
{
    if ((g_Flags & 4u) == 0u || instIdx >= g_InstCount)
        return;

    uint instBytes = 0u, offBytes = 0u, poolBytes = 0u, routeBytes = 0u;
    t_RageInstances.GetDimensions(instBytes);
    t_RtInstanceOffsets.GetDimensions(offBytes);
    t_RtPositionsPool.GetDimensions(poolBytes);
    t_RageRouting.GetDimensions(routeBytes);
    if ((instIdx + 1u) * 64u > instBytes || (instIdx + 1u) * 4u > offBytes || routeBytes < 116u)
        return;

    uint instOff = instIdx * 64u;
    uint4 r0 = t_RageInstances.Load4(instOff + 0u);
    uint4 r1 = t_RageInstances.Load4(instOff + 16u);
    uint4 r2 = t_RageInstances.Load4(instOff + 32u);
    uint2 meta = t_RageInstances.Load2(instOff + 48u);
    uint instIDMask = meta.x;
    uint instContribFlags = meta.y;
    uint instMask = (instIDMask >> 24u) & 0xFFu;
    if (instMask == 0u)
        return;

    float3 instPos = float3(asfloat(r0.w), asfloat(r1.w), asfloat(r2.w));
    if (!all(isfinite(instPos)) || dot(instPos, instPos) > 85.0f * 85.0f)
        return;

    uint base = t_RtInstanceOffsets.Load(instIdx * 4u);
    if (base == EMISSIVE_INVALID_IDX || base + 12u > poolBytes)
        return;
    uint geomCount = t_RtPositionsPool.Load(base);
    if (geomCount == 0u || geomCount > 65536u)
        return;
    // BUG-63: Large MLO club room BLASes routinely have >32 sub-geoms; scan up to 128 so stage neon strips aren't dropped!
    uint scanGeoms = min(geomCount, 128u);
    if (base + (scanGeoms + 2u) * 4u > poolBytes)
        return;

    // Pre-resolve Source A (`t_EntityEmissive`) once per instance.
    bool hasEntEm = false;
    float3 entEmTintPreExp = float3(0.0f, 0.0f, 0.0f);
    float preExp = max(asfloat(g_PreExpBits), 1e-5f);
    if ((g_Flags & 2u) != 0u && g_EmStride >= 24u)
    {
        uint attrBytes = 0u, entTintBytes = 0u, emBytes = 0u;
        t_RageAttributes.GetDimensions(attrBytes);
        t_EntityTintTable.GetDimensions(entTintBytes);
        t_EntityEmissive.GetDimensions(emBytes);
        uint instID = instIDMask & 0x00FFFFFFu;
        uint attrBase = ((instID >> 10u) & 0x1FFFu) * 68u;
        if (attrBase + 24u <= attrBytes)
        {
            uint entityTintIdx = t_RageAttributes.Load(attrBase + 20u);
            uint entOff = entityTintIdx * 48u;
            if (entOff + 20u <= entTintBytes)
            {
                uint emSlot = t_EntityTintTable.Load(entOff + 16u) >> 16u;
                uint emOff = g_EmShiftBytes + emSlot * g_EmStride;
                if (emSlot > 0u && emOff + 24u <= emBytes)
                {
                    // BUG-65/66 (exact retail `58a085bb:0025ac..0026dc` `standard_emissive_layer`):
                    // +0 is IEEE-754 float32 multiplier (NOT uint32!), +4 is RGBA8 tint scaled by
                    // `1/255`, and +16/+20 override textures are ONLY valid when `asint(+12) >= 0`!
                    float instMult = asfloat(t_EntityEmissive.Load(emOff + 0u));
                    if (isfinite(instMult) && instMult > 1e-3f && instMult < 1e5f)
                    {
                        uint cWord = t_EntityEmissive.Load(emOff + 4u);
                        float3 emTintSi = float3(
                            (float)(cWord & 255u),
                            (float)((cWord >> 8u) & 255u),
                            (float)((cWord >> 16u) & 255u)) * (instMult * (1.0f / 255.0f));
                        int ovFlag = asint(t_EntityEmissive.Load(emOff + 12u));
                        if (ovFlag >= 0)
                        {
                            float2 ovUv = float2(
                                asfloat(t_EntityEmissive.Load(emOff + 8u)),
                                asfloat(t_EntityEmissive.Load(emOff + 12u)));
                            if (all(isfinite(ovUv)))
                            {
                                uint ovSrv0 = t_EntityEmissive.Load(emOff + 16u) & 0x07FFFFFFu;
                                uint ovSrv1 = t_EntityEmissive.Load(emOff + 20u) & 0x07FFFFFFu;
                                if (ovSrv0 >= 16u && ovSrv0 < g_ViewHeapLimit)
                                {
                                    Texture2D<float4> ovT0 = ResourceDescriptorHeap[NonUniformResourceIndex(ovSrv0)];
                                    float3 s0 = ovT0.SampleLevel(s_MaterialSampler, ovUv, 0.0f).rgb;
                                    if (all(isfinite(s0)))
                                        emTintSi *= max(s0, 0.0f.xxx);
                                }
                                if (ovSrv1 >= 16u && ovSrv1 < g_ViewHeapLimit)
                                {
                                    Texture2D<float4> ovT1 = ResourceDescriptorHeap[NonUniformResourceIndex(ovSrv1)];
                                    float s1 = ovT1.SampleLevel(s_MaterialSampler, ovUv, 0.0f).r;
                                    if (isfinite(s1))
                                        emTintSi *= max(s1, 0.0f);
                                }
                            }
                        }
                        entEmTintPreExp = emTintSi * preExp;
                        hasEntEm = any(entEmTintPreExp > 1e-4f);
                    }
                }
            }
        }
    }

    float3x3 mat3 = float3x3(
        asfloat(r0.xyz),
        asfloat(r1.xyz),
        asfloat(r2.xyz));
    bool isMirrored = determinant(mat3) < 0.0f;
    bool isCcwFlag = ((instContribFlags >> 24u) & 2u) != 0u;
    bool flipWinding = (isMirrored != isCcwFlag);

    uint triPoolHead = base + (geomCount + 2u) * 4u;
    float3 worldInstPos = instPos + float3(g_CamWorldX, g_CamWorldY, g_CamWorldZ);
    int3 qWorld = int3(floor(worldInstPos * 4.0f)); // 25 cm grid

    for (uint g = 0u; g < scanGeoms; ++g)
    {
        uint routeIdx = ((instContribFlags & 0x3FFFu) + g) & 0x3FFFu;
        uint routeBase = routeIdx * 116u;
        if (routeBase + 116u > routeBytes)
            continue;

        uint w0 = t_RageRouting.Load(routeBase + 0u);
        uint rflags = t_RageRouting.Load(routeBase + 4u);
        // Skip hair (`0x08`), shadow cards (`0x20`), impostors (`0x110`), and MLO portals (`0x1000`).
        if ((rflags & 0x138u) != 0u || (w0 & 0x1000u) != 0u)
            continue;

        uint diffSrv = t_RageRouting.Load(routeBase + 52u) & 0x07FFFFFFu;
        bool foundEm = false;
        bool isGlass = false;
        uint useEmSrv = 0u;
        float3 baseRad = float3(0.0f, 0.0f, 0.0f);

        // Source A: live per-entity emissive material (`t_EntityEmissive` + sidecar `emissiveSrv`).
        if (hasEntEm && (g_Flags & 1u) != 0u)
        {
            RageMaterialSidecar sc;
            if (ExtractLookupSidecar(routeIdx, diffSrv, sc))
            {
                uint schemaKind = (sc.shaderTypeFlags >> 16u) & 3u;
                if (schemaKind == 0u && sc.emissiveSrv >= 16u && sc.emissiveSrv < g_ViewHeapLimit)
                {
                    useEmSrv = sc.emissiveSrv;
                    baseRad = entEmTintPreExp;
                    foundEm = true;
                }
            }
        }

        // NOTE: Do NOT emit `word0 & 0x4000` transparent/tinted glass (`glassEmSrv == 0`) as NEE
        // area lights — on `ch1-sarc0010`, plain purple drinking cups & blender jars carry
        // `(glassR40 & 0x10000) != 0`, which turned non-emissive glass into a nuclear magenta
        // floodlight! Source A (`t_EntityEmissive` + sidecar `emissiveSrv >= 16`) is 100% live-gated!

        if (!foundEm)
            continue;

        uint firstTri = t_RtPositionsPool.Load(base + 4u + g * 4u);
        uint nextTri = t_RtPositionsPool.Load(base + 8u + g * 4u);
        if (nextTri <= firstTri)
            continue;
        uint triCount = nextTri - firstTri;
        uint emitTris = min(triCount, EMISSIVE_MAX_GEOM_TRIS);
        uint triBaseByte = triPoolHead + firstTri * 36u;
        if (triBaseByte + emitTris * 36u > poolBytes)
            continue;

        uint dstOff = 0u;
        InterlockedAdd(u_EmissiveCounters[1], emitTris, dstOff);
        if (dstOff + emitTris > g_MaxEmissiveTris)
            return;

        uint taskIdx = 0u;
        InterlockedAdd(u_EmissiveCounters[0], 1u, taskIdx);
        if (taskIdx >= EMISSIVE_MAX_TASKS)
            return;

        uint dstLightBase = g_TriLightOffset + dstOff;
        uint instAndGeomKey = (instIdx << 10u) | (g & 0x3FFu);
        if (instAndGeomKey == EMISSIVE_INVALID_IDX)
            continue;

        uint stableHash = ExtractMixHash(
            asuint(qWorld.x) * 0x27D4EB2Du
            ^ asuint(qWorld.y) * 0x165667B1u
            ^ asuint(qWorld.z) * 0x9E3779B9u
            ^ (diffSrv * 0x85EBCA6Bu)
            ^ (useEmSrv * 0xC2B2AE35u)
            ^ ((g << 16u) | emitTris));
        if (stableHash == 0u || stableHash == EMISSIVE_INVALID_IDX)
            stableHash = 0x13579BDFu;

        // Insert into current-frame BSDF-hit O(1) lookup hash `u_EmissiveGeomHash` (8-probe linear).
        uint hSlot = (instAndGeomKey * 2654435761u) & EMISSIVE_HASH_MASK;
        bool inserted = false;
        [unroll]
        for (uint p = 0u; p < 8u; ++p)
        {
            uint s = (hSlot + p) & EMISSIVE_HASH_MASK;
            uint prevKey = 0u;
            InterlockedCompareExchange(u_EmissiveGeomHash[s].instAndGeom, EMISSIVE_INVALID_IDX, instAndGeomKey, prevKey);
            if (prevKey == EMISSIVE_INVALID_IDX)
            {
                u_EmissiveGeomHash[s].baseLightIndex = dstLightBase;
                u_EmissiveGeomHash[s].triCount = emitTris;
                u_EmissiveGeomHash[s].stableGeomHash = stableHash;
                inserted = true;
                break;
            }
        }
        if (!inserted)
        {
            uint dummy = 0u;
            InterlockedAdd(u_EmissiveCounters[3], 1u, dummy);
        }

        // Insert into current-frame world-space stable hash `u_CurrStableHash` for next frame's `c2p`/`p2c`.
        uint shSlot = stableHash & EMISSIVE_HASH_MASK;
        [unroll]
        for (uint p2 = 0u; p2 < 8u; ++p2)
        {
            uint s2 = (shSlot + p2) & EMISSIVE_HASH_MASK;
            uint prevKey2 = 0u;
            InterlockedCompareExchange(u_CurrStableHash[s2].instAndGeom, EMISSIVE_INVALID_IDX, stableHash, prevKey2);
            if (prevKey2 == EMISSIVE_INVALID_IDX)
            {
                u_CurrStableHash[s2].baseLightIndex = dstLightBase;
                u_CurrStableHash[s2].triCount = emitTris;
                u_CurrStableHash[s2].stableGeomHash = instAndGeomKey;
                break;
            }
        }

        EmissiveGeomTask task;
        task.instIdx = instIdx;
        task.geomIdx = g;
        task.routeIdx = routeIdx;
        task.triBaseByte = triBaseByte;
        task.triCount = emitTris;
        task.dstLightBase = dstLightBase;
        task.emTexSrv = useEmSrv;
        task.stableGeomHash = stableHash;
        task.baseRad = baseRad;
        task.flags = (flipWinding ? 1u : 0u) | (isGlass ? 2u : 0u);
        u_EmissiveGeomList[taskIdx] = task;
    }
}

groupshared EmissiveGeomTask s_Task;
groupshared float3x4 s_ObjToWorld;
groupshared uint s_PrevBase;
groupshared uint s_Active;

// Pass 2: Bake each active emissive geometry's triangles into `u_LightsBuf`/`u_LightsExBuf`
// and populate GPU temporal feedback remaps `u_RemapC2P` / `u_RemapP2C`.
// Dispatched with `EMISSIVE_MAX_TASKS` (512) groups x 64 threads; idle groups exit immediately.
[numthreads(64, 1, 1)]
void V2BakeEmissiveTrisCS(uint3 groupId : SV_GroupID, uint gtid : SV_GroupThreadID)
{
    uint taskIdx = groupId.x;
    if (gtid == 0u)
    {
        uint totalTasks = min(u_EmissiveCounters[0], EMISSIVE_MAX_TASKS);
        s_Active = (taskIdx < totalTasks) ? 1u : 0u;
        s_PrevBase = EMISSIVE_INVALID_IDX;
        if (s_Active != 0u)
        {
            s_Task = u_EmissiveGeomList[taskIdx];
            uint instOff = s_Task.instIdx * 64u;
            float4 r0 = asfloat(t_RageInstances.Load4(instOff + 0u));
            float4 r1 = asfloat(t_RageInstances.Load4(instOff + 16u));
            float4 r2 = asfloat(t_RageInstances.Load4(instOff + 32u));
            s_ObjToWorld = float3x4(r0, r1, r2);

            if ((g_Flags & 8u) != 0u && s_Task.stableGeomHash != 0u && s_Task.stableGeomHash != EMISSIVE_INVALID_IDX)
            {
                uint shSlot = s_Task.stableGeomHash & EMISSIVE_HASH_MASK;
                [unroll]
                for (uint p = 0u; p < 8u; ++p)
                {
                    EmissiveGeomHashEntry pe = t_PrevStableHash[(shSlot + p) & EMISSIVE_HASH_MASK];
                    if (pe.instAndGeom == EMISSIVE_INVALID_IDX)
                        break;
                    if (pe.instAndGeom == s_Task.stableGeomHash && pe.triCount == s_Task.triCount)
                    {
                        s_PrevBase = pe.baseLightIndex;
                        break;
                    }
                }
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();

    if (s_Active == 0u)
        return;

    bool flipWinding = (s_Task.flags & 1u) != 0u;
    uint routeBase = s_Task.routeIdx * 116u;

    for (uint t = gtid; t < s_Task.triCount; t += 64u)
    {
        uint triOff = s_Task.triBaseByte + t * 36u;
        float3 p0 = asfloat(t_RtPositionsPool.Load3(triOff + 0u));
        float3 p1 = asfloat(t_RtPositionsPool.Load3(triOff + 12u));
        float3 p2 = asfloat(t_RtPositionsPool.Load3(triOff + 24u));
        float3 w0 = mul(s_ObjToWorld, float4(p0, 1.0f));
        float3 w1 = mul(s_ObjToWorld, float4(p1, 1.0f));
        float3 w2 = mul(s_ObjToWorld, float4(p2, 1.0f));

        float3 e1 = flipWinding ? (w2 - w0) : (w1 - w0);
        float3 e2 = flipWinding ? (w1 - w0) : (w2 - w0);
        float3 cr = cross(e1, e2);
        float len2 = dot(cr, cr);
        if (!all(isfinite(cr)) || len2 < 4e-10f) // area < 1e-5 m^2
            continue;

        // Guard fp16 edge packing overflow (`f32tof16` max ~65504, skip giant > 64 m edges).
        if (max(dot(e1, e1), dot(e2, e2)) > 4096.0f)
            continue;

        float3 radiance = s_Task.baseRad;
        if (s_Task.emTexSrv >= 16u && s_Task.emTexSrv < g_ViewHeapLimit)
        {
            float2 uv0, uv1, uv2;
            if (ExtractDecodeTriUVs(routeBase, t, uv0, uv1, uv2))
            {
                // Exact upstream `LightsBaker.hlsl:730-772` anisotropic triangle-inscribed ellipse sampling.
                float2 ed0 = uv1 - uv0;
                float2 ed1 = uv2 - uv1;
                float2 ed2 = uv0 - uv2;
                float l0 = length(ed0);
                float l1 = length(ed1);
                float l2 = length(ed2);
                float2 shortEdge, longEdge1, longEdge2;
                if (l0 < l1 && l0 < l2)
                {
                    shortEdge = ed0; longEdge1 = ed1; longEdge2 = ed2;
                }
                else if (l1 < l2)
                {
                    shortEdge = ed1; longEdge1 = ed2; longEdge2 = ed0;
                }
                else
                {
                    shortEdge = ed2; longEdge1 = ed0; longEdge2 = ed1;
                }
                float2 shortGrad = shortEdge * (2.0f / 3.0f);
                float2 longGrad = (longEdge1 + longEdge2) * (1.0f / 3.0f);
                float2 centerUv = (uv0 + uv1 + uv2) * (1.0f / 3.0f);
                Texture2D<float4> emTex = ResourceDescriptorHeap[NonUniformResourceIndex(s_Task.emTexSrv)];
                float3 emS = emTex.SampleGrad(s_MaterialSampler, centerUv, shortGrad, longGrad).rgb;
                if (all(isfinite(emS)))
                    radiance *= max(emS, 0.0f.xxx);
                else
                    continue;
            }
            else if ((s_Task.flags & 2u) == 0u)
            {
                // Source A requires a valid texture sample (unmapped UVs -> skip to avoid full-panel flood).
                continue;
            }
        }

        // BUG-63: Emissive radiance is in PRE-EXPOSED units (`SI * pre_exp`), which reaches
        // `1,000-200,000` on neon tubes in dark nightclubs (`pre_exp = 20-200`) — clamping at `50.0`
        // crushed neon floor spill & reflections 20x-2,000x! Clamp safely at FP16 max `65000.0`.
        radiance = min(max(radiance, 0.0f.xxx), 65000.0f.xxx);
        if (!all(isfinite(radiance)) || max(radiance.r, max(radiance.g, radiance.b)) < 1e-3f)
            continue;

        TriangleLight triLight;
        triLight.base = w0;
        triLight.edge1 = e1;
        triLight.edge2 = e2;
        triLight.radiance = radiance;
        triLight.normal = cr * rsqrt(len2);
        triLight.surfaceArea = 0.5f * sqrt(len2);

        PolymorphicLightInfoFull lf = triLight.Store();
        lf.Extended.ClusterIndexAndCount = EMISSIVE_INVALID_IDX;
        lf.Extended.IesProfileIndex = 0u; // 0 = real emissive-mesh kTriangle (`LightSampleableByBSDF = true`!)

        uint dstIdx = s_Task.dstLightBase + t;
        u_LightsBuf[dstIdx] = lf.Base;
        u_LightsExBuf[dstIdx] = lf.Extended;

        if (s_PrevBase != EMISSIVE_INVALID_IDX)
        {
            uint prevIdx = s_PrevBase + t;
            if (prevIdx >= g_PrevTriOffset && prevIdx < g_HistoricTotalLights)
            {
                u_RemapC2P[dstIdx] = prevIdx;
                u_RemapP2C[prevIdx] = dstIdx;
            }
        }
    }
}

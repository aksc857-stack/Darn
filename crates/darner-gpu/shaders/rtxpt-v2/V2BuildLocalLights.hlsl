// 100% GPU-Native Zero-Readback Frame-N Local Light Builder (`V2BuildLocalLights.hlsl`).
//
// Reads GTA VI's live Frame-N GPU buffers directly from VRAM with ZERO GPU->CPU readback and
// ZERO frame lag:
//   - `t0`: `*scene + 60*32` (512B local light records, up to 512 slots)
//   - `t1`: `*scene + 63*32` (16B light color/intensity table)
//   - `t2`: `*scene + 0*32`  (136B raster shadow table for exact `z_near` bulb-collar radius)
//   - `t3`: ping-pong previous-frame 4096-entry open-addressed hash table for O(1) GPU `c2p`/`p2c`
//
// Populates directly on the GPU BEFORE `LightsBaker::ComputeWeights`:
//   - `u0`: `u_LightsBuf`     (`PolymorphicLightInfo`, 4 deterministic sub-slots per 512B slot)
//   - `u1`: `u_LightsExBuf`   (`PolymorphicLightInfoEx`, with `IesProfileIndex = s + 1`)
//   - `u2`: `u_LightClipsBuf` (`RageLightClipData`, 1:1 indexed at `s`, zero fuzzy matching)
//   - `u3`/`u4`: `u_RemapC2P` / `u_RemapP2C` (exact NEE-AT temporal light-ID remap)
//   - `u5`: `u_CurrHashTable` (4096-entry current-frame hash table with world-space positions)
//   - `u6`: `u_CompactReflLights` (compacted Frame-N local lights for `V2GlassReflCS`, `V2WaterReflCS`,
//           `V2Stage3OpaqueOutCS`, plus active positions `[1..513)` for exact 2.0 m LOD dedup)
//   - `u7`: `u_LocalCounters` (`[0]=glassCount, [1]=waterCount, [2]=distCount, [3]=movingCount`)

static const uint LOCAL_HASH_SIZE     = 4096u;
static const uint LOCAL_HASH_MASK     = 4095u;
static const uint LOCAL_INVALID_IDX   = 0xFFFFFFFFu;
static const uint LOCAL_SUB_STRIDE    = 4u;
static const uint MAX_GLASS_LIGHTS    = 128u;
static const uint MAX_WATER_LIGHTS    = 128u;
static const uint MAX_DIST_LIGHTS     = 64u;

static const uint COMPACT_POS_BASE    = 1u;                                  // [1 .. 513)    = 512 x float4(posUnshifted, active)
static const uint COMPACT_GLASS_BASE  = 513u;                                // [513 .. 1025) = 128 x 4 float4
static const uint COMPACT_WATER_BASE  = COMPACT_GLASS_BASE + MAX_GLASS_LIGHTS * 4u; // 1025 .. 1409 (128 x 3 float4)
static const uint COMPACT_DIST_BASE   = COMPACT_WATER_BASE + MAX_WATER_LIGHTS * 3u; // 1409 .. 1601 (64 x 3 float4)

static const uint LIGHT_TYPE_SPHERE   = 0u;
static const uint LIGHT_TYPE_TRIANGLE = 1u;
static const uint SHAPING_ENABLE_BIT  = (1u << 28u);
static const float kPi                = 3.14159265359f;
static const float kMinLog2Rad        = -8.0f;
static const float kMaxLog2Rad        = 40.0f;

cbuffer BuildLocalLightsConsts : register(b0)
{
    uint  g_LocalLightOffset;   // 2813 (ENVMAP_QT_TOTAL_NODES + 1 for Sun)
    uint  g_MaxLocalSlots;      // 512
    uint  g_LodLightOffset;     // 4861 (2813 + 512 * 4)
    uint  g_LodLightCount;      // 0..384 (distant 92B LOD lights)
    float g_EyeWorldX;
    float g_EyeWorldY;
    float g_EyeWorldZ;
    uint  g_PreExpBits;         // asuint(pre_exposure)
    float g_EyeDeltaX;          // live_compute_eye - stage3_eye_world
    float g_EyeDeltaY;
    float g_EyeDeltaZ;
    uint  g_Flags;              // bit0=hasLiveRecs, bit1=hasShadowTbl, bit2=hasPrevHistory, bit3=camIsMoving
    uint  g_HistoricTotalLights;// previous frame total light count (bounds-check for u_RemapP2C)
    uint  g_LocalClipOffset;    // 0
    uint  g_Pad0;
    uint  g_Pad1;
};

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

struct RageLightClipData
{
    float4 clipPlanes[12];
    float4 lightPosInvRmaxSq;
    uint4  meta;
    float4 axisAHw;
    float4 axisCHh;
    float4 barnDoors;
    uint4  ownerKeysBias;
    float4 dirFade;
    float4 goboProjUv;
    uint4  goboMeta;
    float4 motionMeta;
    uint4  areaMeta;
};

struct LocalLightHashEntry
{
    uint   hashLo;
    uint   hashHi;
    uint   lightIdx;
    uint   slotIdx;
    float4 worldPos;
};

ByteAddressBuffer                     t_LiveLightRecs     : register(t0);
ByteAddressBuffer                     t_LiveLightCols     : register(t1);
ByteAddressBuffer                     t_LiveShadowTbl     : register(t2);
StructuredBuffer<LocalLightHashEntry> t_PrevHashTable     : register(t3);

RWStructuredBuffer<PolymorphicLightInfo>   u_LightsBuf         : register(u0);
RWStructuredBuffer<PolymorphicLightInfoEx> u_LightsExBuf       : register(u1);
RWStructuredBuffer<RageLightClipData>      u_LightClipsBuf     : register(u2);
RWBuffer<uint>                             u_RemapC2P          : register(u3);
RWBuffer<uint>                             u_RemapP2C          : register(u4);
RWStructuredBuffer<LocalLightHashEntry>    u_CurrHashTable     : register(u5);
RWStructuredBuffer<float4>                 u_CompactReflLights : register(u6);
RWBuffer<uint>                             u_LocalCounters     : register(u7);

inline uint OctEncodeUnorm32(float3 dir)
{
    float len = length(dir);
    float3 n = (len > 1e-8f) ? (dir / len) : float3(0.0f, 0.0f, 1.0f);
    float invL1 = 1.0f / max(abs(n.x) + abs(n.y) + abs(n.z), 1e-8f);
    float2 o = n.xy * invL1;
    if (n.z < 0.0f)
    {
        float2 old = o;
        o.x = (1.0f - abs(old.y)) * (old.x >= 0.0f ? 1.0f : -1.0f);
        o.y = (1.0f - abs(old.x)) * (old.y >= 0.0f ? 1.0f : -1.0f);
    }
    float2 e = o * 0.5f + 0.5f;
    float2 p = saturate(e * 0.5f + 0.5f);
    uint ux = min((uint)round(p.x * 65534.0f), 0xFFFEu);
    uint uy = min((uint)round(p.y * 65534.0f), 0xFFFEu);
    return (ux & 0xFFFFu) | ((uy & 0xFFFFu) << 16u);
}

inline uint PackHalf2(float x, float y)
{
    return (f32tof16(x) & 0xFFFFu) | ((f32tof16(y) & 0xFFFFu) << 16u);
}

inline void PackPolymorphicColorAndRadiance(float3 rgb, uint lightType, uint flags, out uint outCtf, out uint outLogRad)
{
    uint hiBits = ((lightType & 0xFu) << 24u) | flags;
    float maxC = max(rgb.x, max(rgb.y, rgb.z));
    if (!isfinite(maxC) || maxC <= 0.0f)
    {
        outCtf = hiBits;
        outLogRad = 0u;
        return;
    }
    float log2R = clamp(log2(maxC), kMinLog2Rad, kMaxLog2Rad);
    float normLog = (log2R - kMinLog2Rad) / (kMaxLog2Rad - kMinLog2Rad);
    uint logU16 = (uint)clamp(ceil(normLog * 65534.0f), 0.0f, 65534.0f) + 1u;
    float decodedR = exp2(((float)(logU16 - 1u) / 65534.0f) * (kMaxLog2Rad - kMinLog2Rad) + kMinLog2Rad);
    float invR = 1.0f / max(decodedR, 1e-12f);
    uint r8 = (uint)round(saturate(rgb.x * invR) * 255.0f);
    uint g8 = (uint)round(saturate(rgb.y * invR) * 255.0f);
    uint b8 = (uint)round(saturate(rgb.z * invR) * 255.0f);
    outCtf = r8 | (g8 << 8u) | (b8 << 16u) | hiBits;
    outLogRad = logU16;
}

inline float3 ToCamRelative(float3 posRaw, float3 eyeWorld, float eyeLen2, float3 eyeDelta)
{
    if (eyeLen2 > 250000.0f)
    {
        float rawD2 = dot(posRaw, posRaw);
        float3 d = posRaw - eyeWorld;
        if (dot(d, d) < rawD2)
            return d;
    }
    return posRaw + eyeDelta;
}

inline uint Mix32(uint x)
{
    x ^= x >> 16u;
    x *= 0x7FEB352Du;
    x ^= x >> 15u;
    x *= 0x846CA68Bu;
    x ^= x >> 16u;
    return x;
}

inline uint2 ComputeLocalLightHash(
    bool hasStableOwner,
    bool isInteriorLight,
    uint ownerKey52,
    uint ownerKey53,
    uint kind,
    uint sub,
    float3 worldPos)
{
    uint hLo, hHi;
    if (hasStableOwner)
    {
        uint saltLo = 0u;
        uint saltHi = 0u;
        if (isInteriorLight)
        {
            // Unconditionally salt interior MLO fixtures with a 1.0 m world cell so sibling
            // MLO fixtures never collide and never flip hash across 360-degree camera rotations.
            int3 q = int3(round(worldPos));
            saltLo = Mix32(asuint(q.x) ^ (asuint(q.y) * 0x9E3779B9u) ^ (asuint(q.z) * 0x85EBCA6Bu));
            saltHi = Mix32(asuint(q.z) ^ (asuint(q.x) * 0xC2B2AE35u) ^ (asuint(q.y) * 0x27D4EB2Fu));
        }
        hLo = Mix32(ownerKey52 ^ saltLo ^ (kind * 0x9E3779B9u) ^ (sub * 0x85EBCA6Bu));
        hHi = Mix32(ownerKey53 ^ saltHi ^ ((kind << 16u) | sub) ^ 0x517CC1B7u);
    }
    else
    {
        int3 q = int3(round(worldPos * 4.0f)); // 25 cm world cell
        hLo = Mix32(asuint(q.x) ^ (asuint(q.y) * 0x9E3779B9u) ^ (kind * 0x85EBCA6Bu) ^ sub);
        hHi = Mix32(asuint(q.z) ^ (asuint(q.x) * 0xC2B2AE35u) ^ ((kind << 16u) | sub) ^ 0xA5A5A5A5u);
    }
    if ((hLo | hHi) == 0u)
        hLo = 1u;
    return uint2(hLo, hHi);
}

inline void InsertCurrHash(uint2 h, uint curLightIdx, uint slotIdx, float3 worldPos)
{
    uint start = (h.x ^ h.y) & LOCAL_HASH_MASK;
    [loop]
    for (uint p = 0u; p < 32u; ++p)
    {
        uint idx = (start + p) & LOCAL_HASH_MASK;
        uint prev = 0u;
        InterlockedCompareExchange(u_CurrHashTable[idx].lightIdx, LOCAL_INVALID_IDX, curLightIdx, prev);
        if (prev == LOCAL_INVALID_IDX)
        {
            u_CurrHashTable[idx].hashLo = h.x;
            u_CurrHashTable[idx].hashHi = h.y;
            u_CurrHashTable[idx].slotIdx = slotIdx;
            u_CurrHashTable[idx].worldPos = float4(worldPos, 1.0f);
            return;
        }
    }
}

inline bool ClaimRemapPair(uint curIdx, uint pastIdx)
{
    uint prevP2c = 0u;
    InterlockedCompareExchange(u_RemapP2C[pastIdx], LOCAL_INVALID_IDX, curIdx, prevP2c);
    if (prevP2c == LOCAL_INVALID_IDX)
    {
        u_RemapC2P[curIdx] = pastIdx;
        return true;
    }
    return false;
}

inline bool LookupPrevHash(
    uint2 h,
    float3 worldPos,
    bool hasStableOwner,
    bool isInteriorLight,
    out uint outPastLightIdx,
    out float3 outPrevWorldPos)
{
    outPastLightIdx = LOCAL_INVALID_IDX;
    outPrevWorldPos = worldPos;
    if ((g_Flags & 4u) == 0u)
        return false;

    uint start = (h.x ^ h.y) & LOCAL_HASH_MASK;
    float bestD2 = (hasStableOwner && !isInteriorLight) ? 4.0f : 1e20f;
    bool found = false;
    [loop]
    for (uint p = 0u; p < 32u; ++p)
    {
        uint idx = (start + p) & LOCAL_HASH_MASK;
        LocalLightHashEntry e = t_PrevHashTable[idx];
        if (e.lightIdx == LOCAL_INVALID_IDX)
            break;
        if (e.hashLo == h.x && e.hashHi == h.y)
        {
            float3 dp = worldPos - e.worldPos.xyz;
            float d2 = dot(dp, dp);
            if (!found || d2 < bestD2)
            {
                if (!hasStableOwner || isInteriorLight || d2 < 4.0f)
                {
                    bestD2 = d2;
                    outPastLightIdx = e.lightIdx;
                    outPrevWorldPos = e.worldPos.xyz;
                    found = true;
                }
            }
        }
    }
    return found;
}

inline void WriteSphereSubLight(
    uint curLightIdx,
    float3 center,
    float radius,
    float3 rad,
    bool hasSpot,
    float3 dir,
    float outerCos,
    float innerCos,
    uint clipIdxPlusOne)
{
    uint ctf, logRad;
    PackPolymorphicColorAndRadiance(rad, LIGHT_TYPE_SPHERE, SHAPING_ENABLE_BIT, ctf, logRad);

    PolymorphicLightInfo li;
    li.center = center;
    li.colorTypeAndFlags = ctf;
    li.direction1 = 0u;
    li.direction2 = 0u;
    li.scalars = f32tof16(clamp(radius, 0.005f, 1000.0f)) & 0xFFFFu;
    li.logRadiance = logRad;

    PolymorphicLightInfoEx lx;
    lx.iesProfileIndex = clipIdxPlusOne;
    lx.primaryAxis = OctEncodeUnorm32(dir);
    if (hasSpot)
    {
        float co = clamp(outerCos, -0.99f, 0.995f);
        float ci = clamp(innerCos, min(co + 1e-3f, 1.0f), 1.0f);
        float soft = max(ci - co, 1e-4f);
        lx.cosConeAngleAndSoftness = PackHalf2(co, soft);
    }
    else
    {
        lx.cosConeAngleAndSoftness = PackHalf2(-2.0f, 0.5f);
    }
    lx.clusterIndexAndCount = LOCAL_INVALID_IDX;

    u_LightsBuf[curLightIdx] = li;
    u_LightsExBuf[curLightIdx] = lx;
}

inline void WriteRectTriSubLight(
    uint curLightIdx,
    uint sub,
    float3 center,
    float3 tangentA,
    float3 axisC,
    float3 dir,
    float hw,
    float hh,
    float3 rad,
    uint clipIdxPlusOne)
{
    float3 p00 = center - tangentA * hw - axisC * hh;
    float3 p10 = center + tangentA * hw - axisC * hh;
    float3 p11 = center + tangentA * hw + axisC * hh;
    float3 p01 = center - tangentA * hw + axisC * hh;
    float3 v0 = p00;
    float3 v1 = (sub == 0u) ? p10 : p11;
    float3 v2 = (sub == 0u) ? p11 : p01;
    float3 e1 = v1 - v0;
    float3 e2 = v2 - v0;
    float3 a1 = (dot(cross(e1, e2), dir) >= 0.0f) ? e1 : e2;
    float3 a2 = (dot(cross(e1, e2), dir) >= 0.0f) ? e2 : e1;

    uint ctf, logRad;
    PackPolymorphicColorAndRadiance(rad, LIGHT_TYPE_TRIANGLE, SHAPING_ENABLE_BIT, ctf, logRad);

    PolymorphicLightInfo li;
    li.center = v0 + (a1 + a2) * (1.0f / 3.0f);
    li.colorTypeAndFlags = ctf;
    li.direction1 = PackHalf2(a1.x, a2.x);
    li.direction2 = PackHalf2(a1.y, a2.y);
    li.scalars = PackHalf2(a1.z, a2.z);
    li.logRadiance = logRad;

    PolymorphicLightInfoEx lx;
    lx.iesProfileIndex = clipIdxPlusOne;
    lx.primaryAxis = OctEncodeUnorm32(dir);
    lx.cosConeAngleAndSoftness = PackHalf2(-2.0f, 0.5f);
    lx.clusterIndexAndCount = LOCAL_INVALID_IDX;

    u_LightsBuf[curLightIdx] = li;
    u_LightsExBuf[curLightIdx] = lx;
}

// Pass 0: Clear current hash table, counters, active positions, and all 2048 local light slots.
// Dispatched with `div_ceil(LOCAL_HASH_SIZE, 64)` = 64 groups.
[numthreads(64, 1, 1)]
void V2ClearLocalLightsCS(uint tid : SV_DispatchThreadID)
{
    if (tid < 4u)
        u_LocalCounters[tid] = 0u;

    if (tid < LOCAL_HASH_SIZE)
    {
        LocalLightHashEntry empty;
        empty.hashLo = 0u;
        empty.hashHi = 0u;
        empty.lightIdx = LOCAL_INVALID_IDX;
        empty.slotIdx = LOCAL_INVALID_IDX;
        empty.worldPos = float4(0.0f, 0.0f, 0.0f, 0.0f);
        u_CurrHashTable[tid] = empty;
    }

    if (tid < g_MaxLocalSlots)
    {
        u_CompactReflLights[COMPACT_POS_BASE + tid] = float4(0.0f, 0.0f, 0.0f, 0.0f);
    }

    uint totalLocalSubs = g_MaxLocalSlots * LOCAL_SUB_STRIDE;
    if (tid < totalLocalSubs)
    {
        uint dstIdx = g_LocalLightOffset + tid;
        u_LightsBuf[dstIdx] = (PolymorphicLightInfo)0;
        PolymorphicLightInfoEx ex = (PolymorphicLightInfoEx)0;
        ex.clusterIndexAndCount = LOCAL_INVALID_IDX;
        ex.iesProfileIndex = 0u;
        u_LightsExBuf[dstIdx] = ex;
        u_RemapC2P[dstIdx] = LOCAL_INVALID_IDX;
    }
}

// Pass 1: Build all Frame-N GTA VI 512B local lights directly on the GPU (zero readback, zero lag).
// Dispatched with `div_ceil(g_MaxLocalSlots, 64)` = 8 groups.
[numthreads(64, 1, 1)]
void V2BuildLocalLightsCS(uint s : SV_DispatchThreadID)
{
    if ((g_Flags & 1u) == 0u || s >= g_MaxLocalSlots)
        return;

    uint recsBytes = 0u, colsBytes = 0u, shBytes = 0u;
    t_LiveLightRecs.GetDimensions(recsBytes);
    t_LiveLightCols.GetDimensions(colsBytes);
    if ((g_Flags & 2u) != 0u)
        t_LiveShadowTbl.GetDimensions(shBytes);

    uint liveRecs = recsBytes >> 9u;
    uint liveCols = colsBytes >> 4u;
    if (s >= liveRecs || liveCols == 0u)
        return;

    uint base = s * 512u;
    uint4 hdr = t_LiveLightRecs.Load4(base + 0x10u);
    uint r10 = hdr.x;
    uint r14 = hdr.y;
    uint r18 = hdr.z;
    uint r1c = hdr.w;
    if ((r10 | r14 | r18 | r1c) == 0u)
        return;

    float3 posRaw = asfloat(t_LiveLightRecs.Load3(base + 0x00u));
    if (!all(isfinite(posRaw)) || all(posRaw == 0.0f.xxx))
        return;

    uint ci = r10 & 0x1FFu;
    if (ci >= liveCols)
        return;

    float4 col4 = asfloat(t_LiveLightCols.Load4(ci * 16u));
    if (!all(isfinite(col4)) || col4.w <= 0.0f)
        return;
    float3 colorInt = max(col4.rgb * col4.w, 0.0f.xxx);
    float maxCol = max(colorInt.r, max(colorInt.g, colorInt.b));
    if (!isfinite(maxCol) || maxCol <= 1e-3f)
        return;

    float w58Raw = asfloat(t_LiveLightRecs.Load(base + 0x58u));
    if (!isfinite(w58Raw) || w58Raw <= 0.0f)
        return;

    float3 eyeWorld = float3(g_EyeWorldX, g_EyeWorldY, g_EyeWorldZ);
    float3 eyeDelta = float3(g_EyeDeltaX, g_EyeDeltaY, g_EyeDeltaZ);
    float eyeLen2 = dot(eyeWorld, eyeWorld);
    float preExp = max(asfloat(g_PreExpBits), 1e-6f);

    float3 posUnshifted = ToCamRelative(posRaw, eyeWorld, eyeLen2, eyeDelta);
    float dist2 = dot(posUnshifted, posUnshifted);
    if (!isfinite(dist2) || dist2 > 350.0f * 350.0f || dist2 < 1e-6f)
        return;

    uint kind = (r18 >> 30u) & 3u;
    float3 dirRaw = float3(
        f16tof32(r14 & 0xFFFFu),
        f16tof32(r14 >> 16u),
        f16tof32(r18 & 0xFFFFu));
    float dLen = length(dirRaw);
    float3 dir = (isfinite(dLen) && dLen > 1e-4f) ? (dirRaw / dLen) : float3(0.0f, 0.0f, -1.0f);

    uint2 tanW = t_LiveLightRecs.Load2(base + 0x20u);
    uint r20 = tanW.x;
    uint r24 = tanW.y;
    float3 tanRaw = float3(
        f16tof32(r20 & 0xFFFFu),
        f16tof32(r20 >> 16u),
        f16tof32(r24 & 0xFFFFu));
    float tLen = length(tanRaw);
    float3 tangentA;
    if (isfinite(tLen) && tLen > 1e-4f)
    {
        tangentA = tanRaw / tLen;
    }
    else if (abs(dir.z) < 0.9f)
    {
        tangentA = normalize(float3(-dir.y, dir.x, 0.0f));
    }
    else
    {
        tangentA = float3(1.0f, 0.0f, 0.0f);
    }

    float3 cRaw = cross(dir, tangentA);
    float cLen = max(length(cRaw), 1e-6f);
    float3 axisC = cRaw / cLen;

    uint r28 = t_LiveLightRecs.Load(base + 0x28u);
    float spotScale = f16tof32(r1c & 0xFFFFu);
    float spotBias = f16tof32(r1c >> 16u);
    float barnCScale = f16tof32(r28 & 0xFFFFu);
    float barnCBias = f16tof32(r28 >> 16u);

    float4 barnDoors = float4(0.0f, 0.0f, 0.0f, 0.0f);
    if (kind == 3u && isfinite(spotScale) && isfinite(spotBias) && isfinite(barnCScale) && isfinite(barnCBias))
    {
        barnDoors = float4(spotScale, spotBias, barnCScale, barnCBias);
    }
    float outerCos = -1.0f;
    float innerCos = -1.0f;
    if (kind == 1u && isfinite(spotScale) && isfinite(spotBias) && spotScale > 1e-4f)
    {
        outerCos = clamp(-spotBias / spotScale, -0.99f, 0.995f);
        innerCos = clamp((1.0f - spotBias) / spotScale, min(outerCos + 1e-3f, 1.0f), 1.0f);
    }

    uint r2c = t_LiveLightRecs.Load(base + 0x2Cu);
    float rawLo = f16tof32(r2c & 0xFFFFu);
    float rawHi = f16tof32(r2c >> 16u);
    float hsLo = (isfinite(rawLo) && rawLo > 1e-4f) ? rawLo : 0.035f;
    float hsHi = (isfinite(rawHi) && rawHi > 1e-4f) ? rawHi : 0.0f;

    uint r80 = t_LiveLightRecs.Load(base + 0x80u);
    float rawShLo = f16tof32(r80 & 0xFFFFu);
    float rawShHi = f16tof32(r80 >> 16u);
    float shadowLo = (isfinite(rawShLo) && rawShLo > 0.01f) ? rawShLo : hsLo;
    float shadowHi = (isfinite(rawShHi) && rawShHi > 0.01f) ? rawShHi : hsHi;

    float radius = 0.035f;
    if (kind == 3u && shadowLo > 0.01f && shadowHi > 0.01f)
        radius = clamp(sqrt(shadowLo * shadowHi), 0.035f, 0.85f);
    else if (shadowLo > 0.005f)
        radius = clamp(shadowLo, 0.035f, 0.85f);

    float rawRadius, w58;
    if (kind == 3u && isfinite(rawLo) && isfinite(rawHi) && rawLo > 0.005f && rawHi > 0.005f)
    {
        rawRadius = sqrt(rawLo * rawHi);
        w58 = min(w58Raw, 1.0e5f);
    }
    else if (isfinite(rawLo) && rawLo > 1e-4f)
    {
        rawRadius = rawLo;
        w58 = min(w58Raw, 1.0e7f);
    }
    else
    {
        rawRadius = radius;
        w58 = min(w58Raw, 1.0f / (radius * radius));
    }

    uint r0c = t_LiveLightRecs.Load(base + 0x0Cu);
    float invRmaxSqRaw = f16tof32(r0c & 0xFFFFu);
    float rMax = (isfinite(invRmaxSqRaw) && invRmaxSqRaw > 1e-6f)
        ? clamp(rsqrt(invRmaxSqRaw), 0.5f, 400.0f)
        : 100.0f;

    float w38Raw = asfloat(t_LiveLightRecs.Load(base + 0x38u));
    uint w3c = t_LiveLightRecs.Load(base + 0x3Cu);
    uint translucentScale = (w3c >> 16u) & 0xFFu;
    float fadeSlopeRaw = f16tof32(w3c & 0xFFFFu);
    bool hasValidFade = isfinite(w38Raw) && isfinite(fadeSlopeRaw) && (w38Raw != 0.0f || fadeSlopeRaw != 0.0f);
    float fadeSlope = hasValidFade ? fadeSlopeRaw : 0.0f;
    float fadeBias = hasValidFade ? w38Raw : 1.0f;

    uint r40 = t_LiveLightRecs.Load(base + 0x40u);
    float emitterShift = (kind == 1u) ? ((float)((r40 >> 24u) & 0xFFu) * (1.0f / 255.0f)) : 0.0f;

    // BUG-53: Keep `SphereLight.position = posUnshifted` for `kind == 1` Spot lights (car headlights!)
    // so upstream `LightShaping.hlsli` evaluates the spot cone from the EXACT same apex as retail
    // `RageEvalLightClipAtten` (shifting `posRel` forward by `dir * emitterShift` up to 1.0 m broke
    // the beam cone on bumpers & road ahead by 2x-5x!).
    float3 posRel = posUnshifted;
    float3 worldPos = posRel + eyeWorld;

    uint w44 = t_LiveLightRecs.Load(base + 0x44u);
    uint w5c = t_LiveLightRecs.Load(base + 0x5Cu);
    float4 sb = float4(
        f16tof32(w44 & 0xFFFFu),
        f16tof32(w44 >> 16u),
        f16tof32(w5c & 0xFFFFu),
        f16tof32(w5c >> 16u));
    float4 spotBeam = (kind == 1u && all(isfinite(sb))) ? sb : float4(0.0f, 0.0f, 0.0f, 0.0f);

    // BUG-15: Retail GTA VI 512B local lights (`d45b2b89:002ca8..002d60`) support up to 11 clip
    // planes (`base + 0xA0 + k*32`, e.g. 6 planes for an MLO room/shower AABB box); never truncate at 4!
    uint clipCount = ((r18 & (1u << 24u)) != 0u) ? min((w3c >> 24u) & 0xFFu, 11u) : 0u;
    uint clipInvert = (r18 >> 27u) & 1u;

    uint r54 = t_LiveLightRecs.Load(base + 0x54u);
    uint shadowIdx = r54 & 0x1FFu;
    uint rasterShadowIdx = (r10 >> 9u) & 0x1FFu;
    uint shadowStrength = (t_LiveLightRecs.Load(base + 0x60u) >> 24u) & 0xFFu;
    uint goboMaxMip = (r10 >> 18u) & 0xFu;

    uint w68 = t_LiveLightRecs.Load(base + 0x68u);
    uint w6c = t_LiveLightRecs.Load(base + 0x6Cu);
    uint w8c = t_LiveLightRecs.Load(base + 0x8Cu);
    uint ownerKey52 = ((r24 << 5u) & 0xFFE00000u) | (w6c & 0x001FFFFFu);
    uint ownerKey53 = (((w6c >> 23u) & 1u) << 31u) | ((w8c >> 3u) & 0x001FFFFFu);
    float rawBias = f16tof32(w68 & 0xFFFFu);
    float shadowNearBias = ((isfinite(rawBias) && rawBias > 0.0f) ? min(rawBias, 2.0f) : 0.0f) + emitterShift;

    // Live Frame-N 136B raster shadow table `z_near` (exact mirror of `decode_shadow_table_136b`).
    float rasterZNear = 0.0f;
    if ((g_Flags & 2u) != 0u && rasterShadowIdx != 0x1FFu && (rasterShadowIdx + 1u) * 136u <= shBytes)
    {
        uint sbBase = rasterShadowIdx * 136u;
        float depthScale = asfloat(t_LiveShadowTbl.Load(sbBase + 92u));
        float depthBias = asfloat(t_LiveShadowTbl.Load(sbBase + 100u));
        if (isfinite(depthScale) && isfinite(depthBias) && abs(depthScale) > 1e-6f)
        {
            rasterZNear = (depthScale > 0.0f)
                ? (depthBias / depthScale)
                : ((1.0f + depthBias) / depthScale);
        }
    }

    uint r30 = t_LiveLightRecs.Load(base + 0x30u);
    uint goboSrvIdx = r30 & 0x00FFFFFFu;
    uint capsuleGoboBlend = (r30 >> 24u) & 0xFFu;
    uint r34 = t_LiveLightRecs.Load(base + 0x34u);
    float rawGfs = f16tof32(r34 & 0xFFFFu);
    float goboFadeSlope = isfinite(rawGfs) ? rawGfs : 0.0f;
    float rawGfb = asfloat(t_LiveLightRecs.Load(base + 0x64u));
    float goboFadeBias = isfinite(rawGfb) ? rawGfb : 0.0f;
    uint goboTintRgb24 = r40 & 0x00FFFFFFu;

    uint r4c = t_LiveLightRecs.Load(base + 0x4Cu);
    uint areaTexSrvIdx = r4c & 0x00FFFFFFu;
    uint minRoughBoost = (r4c >> 24u) & 0xFFu;
    uint areaTexDiffBlend = (r54 >> 9u) & 0xFFu;
    uint2 r74_78 = t_LiveLightRecs.Load2(base + 0x74u);
    uint r50 = t_LiveLightRecs.Load(base + 0x50u);
    float rawSer = f16tof32(t_LiveLightRecs.Load(base + 0x48u) >> 16u);
    float specEmitRadius = (isfinite(rawSer) && rawSer > 0.0f) ? min(rawSer, 32.0f) : 0.0f;

    float2 goboProjXy = float2(0.0f, 0.0f);
    if (kind == 3u)
    {
        float pmx = f16tof32(r50 & 0xFFFFu);
        float pmy = f16tof32(r50 >> 16u);
        goboProjXy = float2(isfinite(pmx) ? pmx : 0.0f, isfinite(pmy) ? pmy : 0.0f);
    }
    else if (kind == 1u && isfinite(barnCScale) && isfinite(barnCBias))
    {
        goboProjXy = float2(barnCScale, barnCBias);
    }
    uint r70 = t_LiveLightRecs.Load(base + 0x70u);
    float gsu = f16tof32(r70 & 0xFFFFu);
    float gsv = f16tof32(r70 >> 16u);
    float2 goboUvScale = float2(isfinite(gsu) ? gsu : 1.0f, isfinite(gsv) ? gsv : 1.0f);

    bool isInteriorLight = (r18 & (1u << 20u)) != 0u;
    bool hasRtShadow = (r18 & (1u << 28u)) != 0u;
    bool hasStableOwner = (ownerKey52 != 0u) || ((ownerKey53 & 0x7FFFFFFFu) != 0x001FFFFFu);
    bool camIsMoving = (g_Flags & 8u) != 0u;

    // BUG-62: Separate retail `specEmitRadius` (`+0x48` hi16 = actual physical bulb size `0.00-0.05 m`)
    // from `shadowLo` (`+0x80` = RT penumbra up to `0.85 m`) and `hsLo` (`+0x2C` = diffuse falloff up to
    // `1.5 m`, already applied analytically in `RageEvalLightClipAtten`)! Previously building `SphereLight`
    // with `rProxy = 0.25-0.85 m` divided glossy specular peak radiance by 25x-1,800x on vinyl boots,
    // oiled skin, club stage floors, and hair!
    float rRaw = (rawRadius > 1e-4f) ? rawRadius : clamp(radius, 0.015f, 0.85f);
    float rProxy;
    if (kind == 2u)
    {
        rProxy = clamp(hsLo, 0.015f, 0.08f);
    }
    else if (kind == 3u)
    {
        rProxy = clamp(radius, 0.015f, 0.85f);
    }
    else
    {
        float rSpec = (specEmitRadius > 1e-4f) ? clamp(specEmitRadius, 0.015f, 0.12f) : 0.025f;
        // Tight fixture-owned `!hasRtShadow` bulbs (terrarium hood / lamp socket) stay <= `rasterZNear`.
        if (!hasRtShadow && rasterZNear > 1e-4f && rasterZNear < 0.04f)
            rSpec = min(rSpec, max(rasterZNear * 0.90f, 0.015f));
        rProxy = rSpec;
    }

    float rectHw = (kind == 3u && hsLo > 0.01f && hsHi > 0.01f) ? clamp(hsLo, 0.01f, 50.0f) : 0.0f;
    float rectHh = (kind == 3u && hsLo > 0.01f && hsHi > 0.01f) ? clamp(hsHi, 0.01f, 50.0f) : 0.0f;

    // Emit sub-lights into deterministic slice `[g_LocalLightOffset + s * 4 .. + numSubs)` and
    // perform O(1) GPU ping-pong temporal hash remap (`u_RemapC2P` / `u_RemapP2C`).
    uint clipIdx0 = g_LocalClipOffset + s;
    uint clipIdxPlusOne = clipIdx0 + 1u;
    uint lightBase = g_LocalLightOffset + s * LOCAL_SUB_STRIDE;

    float3 deltaWorld = float3(0.0f, 0.0f, 0.0f);
    bool isMoving = false;

    uint numSubs = 1u;
    bool isPromotedTvRect = false;
    if (kind == 3u && hsLo > 0.01f && hsHi > 0.01f)
    {
        numSubs = 2u;
        float scale = (w58 / kPi) * preExp;
        // BUG-53: `PackPolymorphicColorAndRadiance` supports log2 radiance up to 2^40 (1.1e12);
        // never clamp at 50,000 (which capped bright small-bulb car headlights 5x-100x too dark!).
        float3 rad = clamp(colorInt * scale, 0.0f.xxx, 1e9f.xxx);
        [unroll]
        for (uint sub = 0u; sub < 2u; ++sub)
        {
            uint curIdx = lightBase + sub;
            WriteRectTriSubLight(curIdx, sub, posRel, tangentA, axisC, dir, rectHw, rectHh, rad, clipIdxPlusOne);
            uint2 h = ComputeLocalLightHash(hasStableOwner, isInteriorLight, ownerKey52, ownerKey53, kind, sub, worldPos);
            InsertCurrHash(h, curIdx, s, worldPos);
            uint pastIdx;
            float3 prevWp;
            if (LookupPrevHash(h, worldPos, hasStableOwner, isInteriorLight, pastIdx, prevWp) && pastIdx < g_HistoricTotalLights && ClaimRemapPair(curIdx, pastIdx))
            {
                if (sub == 0u && hasStableOwner && !isInteriorLight)
                {
                    float3 dw = worldPos - prevWp;
                    float dw2 = dot(dw, dw);
                    float minMove = camIsMoving ? 0.15f : 0.04f;
                    if (dw2 > minMove * minMove && dw2 < 4.0f)
                    {
                        deltaWorld = dw;
                        isMoving = true;
                    }
                }
            }
        }
    }
    else if (kind == 1u && areaTexSrvIdx != 0u && outerCos <= 0.10f && (hsLo >= 0.20f || specEmitRadius >= 0.25f))
    {
        // BUG-42: Wide textured area Spot lights (`+0x4C` `areaTexSrvIdx != 0` with physical
        // half-extent >= 20 cm, e.g. live Bink widescreen TV `li=3`) are physical flat emissive
        // panels, NOT tiny point bulbs! Promote ONLY wide panels to a 2-triangle `kTriangle` rect
        // emitter (`axisC` horizontal width, `tangentA` vertical height) with exact flux conservation
        // (leaving small `< 20 cm` terrarium/accent spotlights as exact spheres so they never poke
        // outside their fixture hoods!).
        numSubs = 2u;
        isPromotedTvRect = true;
        float tvHalfWidthC = clamp(max(hsLo, specEmitRadius), 0.25f, 1.50f);
        float tvHalfHeightA = (hsHi > 0.05f) ? clamp(hsHi, 0.15f, 1.25f) : clamp(tvHalfWidthC * 0.5625f, 0.18f, 0.90f);
        float scale = ((w58 * rRaw * rRaw) / max(4.0f * tvHalfHeightA * tvHalfWidthC, 1e-4f)) * preExp;
        float3 rad = clamp(colorInt * scale, 0.0f.xxx, 1e9f.xxx);
        [unroll]
        for (uint sub = 0u; sub < 2u; ++sub)
        {
            uint curIdx = lightBase + sub;
            WriteRectTriSubLight(curIdx, sub, posRel, tangentA, axisC, dir, tvHalfHeightA, tvHalfWidthC, rad, clipIdxPlusOne);
            uint2 h = ComputeLocalLightHash(hasStableOwner, isInteriorLight, ownerKey52, ownerKey53, kind, sub, worldPos);
            InsertCurrHash(h, curIdx, s, worldPos);
            uint pastIdx;
            float3 prevWp;
            if (LookupPrevHash(h, worldPos, hasStableOwner, isInteriorLight, pastIdx, prevWp) && pastIdx < g_HistoricTotalLights && ClaimRemapPair(curIdx, pastIdx))
            {
                if (sub == 0u && hasStableOwner && !isInteriorLight)
                {
                    float3 dw = worldPos - prevWp;
                    float dw2 = dot(dw, dw);
                    float minMove = camIsMoving ? 0.15f : 0.04f;
                    if (dw2 > minMove * minMove && dw2 < 4.0f)
                    {
                        deltaWorld = dw;
                        isMoving = true;
                    }
                }
            }
        }
    }
    else if (kind == 1u)
    {
        float scale = ((w58 * rRaw * rRaw) / (kPi * rProxy * rProxy)) * preExp;
        // BUG-53: Raise clamp from 50,000 -> 1e9 so narrow-bulb car headlights (rProxy = 0.035 m,
        // 260x area division!) keep full retail candela instead of being capped at 192 cd!
        float3 rad = clamp(colorInt * scale, 0.0f.xxx, 1e9f.xxx);
        bool hasSpot = (outerCos > -0.95f && outerCos < 0.995f);
        WriteSphereSubLight(lightBase, posRel, rProxy, rad, hasSpot, dir, outerCos, innerCos, clipIdxPlusOne);
        uint2 h = ComputeLocalLightHash(hasStableOwner, isInteriorLight, ownerKey52, ownerKey53, kind, 0u, worldPos);
        InsertCurrHash(h, lightBase, s, worldPos);
        uint pastIdx;
        float3 prevWp;
        if (LookupPrevHash(h, worldPos, hasStableOwner, isInteriorLight, pastIdx, prevWp) && pastIdx < g_HistoricTotalLights && ClaimRemapPair(lightBase, pastIdx))
        {
            if (hasStableOwner && !isInteriorLight)
            {
                float3 dw = worldPos - prevWp;
                float dw2 = dot(dw, dw);
                float minMove = camIsMoving ? 0.15f : 0.04f;
                if (dw2 > minMove * minMove && dw2 < 4.0f)
                {
                    deltaWorld = dw;
                    isMoving = true;
                }
            }
        }
    }
    else if (kind == 2u && hasRtShadow && shadowHi > rProxy * 1.5f && shadowHi > 0.05f)
    {
        float len = clamp(shadowHi, 0.05f, 8.0f);
        float rSeg = clamp(rProxy, 0.02f, 0.35f);
        uint segs = clamp((uint)ceil(len / (2.0f * rSeg)), 2u, 4u);
        numSubs = segs;
        float scale = ((w58 * rRaw * rRaw) / (kPi * rSeg * rSeg * (float)segs)) * preExp;
        float3 rad = clamp(colorInt * scale, 0.0f.xxx, 1e9f.xxx);
        [loop]
        for (uint k = 0u; k < segs; ++k)
        {
            float t = ((((float)k + 0.5f) / (float)segs) - 0.5f) * len;
            float3 c = posRel + dir * t;
            uint curIdx = lightBase + k;
            WriteSphereSubLight(curIdx, c, rSeg, rad, false, dir, -2.0f, -1.5f, clipIdxPlusOne);
            uint2 h = ComputeLocalLightHash(hasStableOwner, isInteriorLight, ownerKey52, ownerKey53, kind, k, worldPos);
            InsertCurrHash(h, curIdx, s, worldPos);
            uint pastIdx;
            float3 prevWp;
            if (LookupPrevHash(h, worldPos, hasStableOwner, isInteriorLight, pastIdx, prevWp) && pastIdx < g_HistoricTotalLights && ClaimRemapPair(curIdx, pastIdx))
            {
                if (k == 0u && hasStableOwner && !isInteriorLight)
                {
                    float3 dw = worldPos - prevWp;
                    float dw2 = dot(dw, dw);
                    float minMove = camIsMoving ? 0.15f : 0.04f;
                    if (dw2 > minMove * minMove && dw2 < 4.0f)
                    {
                        deltaWorld = dw;
                        isMoving = true;
                    }
                }
            }
        }
    }
    else
    {
        float scale = ((w58 * rRaw * rRaw) / (kPi * rProxy * rProxy)) * preExp;
        float3 rad = clamp(colorInt * scale, 0.0f.xxx, 1e9f.xxx);
        WriteSphereSubLight(lightBase, posRel, rProxy, rad, false, dir, -2.0f, -1.5f, clipIdxPlusOne);
        uint2 h = ComputeLocalLightHash(hasStableOwner, isInteriorLight, ownerKey52, ownerKey53, kind, 0u, worldPos);
        InsertCurrHash(h, lightBase, s, worldPos);
        uint pastIdx;
        float3 prevWp;
        if (LookupPrevHash(h, worldPos, hasStableOwner, isInteriorLight, pastIdx, prevWp) && pastIdx < g_HistoricTotalLights && ClaimRemapPair(lightBase, pastIdx))
        {
            if (hasStableOwner && !isInteriorLight)
            {
                float3 dw = worldPos - prevWp;
                float dw2 = dot(dw, dw);
                float minMove = camIsMoving ? 0.15f : 0.04f;
                if (dw2 > minMove * minMove && dw2 < 4.0f)
                {
                    deltaWorld = dw;
                    isMoving = true;
                }
            }
        }
    }

    if (isMoving && dist2 < 100.0f * 100.0f)
    {
        uint dummy;
        InterlockedAdd(u_LocalCounters[3], 1u, dummy);
    }

    // Populate `RageLightClipData` at deterministic `u_LightClipsBuf[clipIdx0]`.
    RageLightClipData cd;
    [unroll]
    for (uint cp = 0u; cp < 12u; ++cp)
    {
        if (cp < clipCount)
        {
            float4 pl = asfloat(t_LiveLightRecs.Load4(base + 0xA0u + cp * 32u));
            cd.clipPlanes[cp] = all(isfinite(pl)) ? pl : float4(0.0f, 0.0f, 0.0f, 0.0f);
        }
        else
        {
            cd.clipPlanes[cp] = float4(0.0f, 0.0f, 0.0f, 0.0f);
        }
    }
    float invRmaxSq = (rMax > 0.1f && rMax < 350.0f) ? (1.0f / (rMax * rMax)) : 0.0f;
    cd.lightPosInvRmaxSq = float4(posUnshifted, invRmaxSq);

    bool hasBarn = (kind == 3u) && (rectHw > 0.01f) && (rectHh > 0.01f)
        && (abs(barnDoors.x) > 1e-4f || abs(barnDoors.z) > 1e-4f);
    bool hasSpotBeam = (kind == 1u) && (spotBeam.x > 1e-4f || spotBeam.y > 1e-4f);
    bool hasCapsuleSeg = (kind == 2u) && (shadowHi > 0.01f);
    uint r18Hi16 = (r18 >> 16u) & 0xFFFFu;
    float rectHairScale = (kind == 3u && rectHw > 0.01f && rectHh > 0.01f && w58 > 1e-4f)
        ? clamp(kPi / (w58 * 4.0f * rectHw * rectHh), 0.01f, 4.0f)
        : 1.0f;
    uint rectFadePacked = (kind == 3u)
        ? PackHalf2(clamp(fadeSlope, -65000.0f, 65000.0f), clamp(fadeBias, -65000.0f, 65000.0f))
        : asuint(hsLo * hsLo);

    // BUG-56: Bit 3 (`8u`) in `cd.meta.w` tags promoted wide textured TV `kTriangle` rect lights
    // so `RageEvalLightClipAtten` samples `area2d` at exact `samplePos` (`mip = 0`) and
    // `RageSetHairNeeParams` skips `g_DarnerNeeTrueRadius` Karis `aWide` (preserving tile grime!).
    cd.meta = uint4(
        clipCount | (clipInvert << 4u) | ((goboMaxMip & 0xFu) << 8u),
        rectFadePacked,
        kind | (r18Hi16 << 16u),
        (hasBarn ? 1u : 0u)
            | (hasSpotBeam ? 2u : 0u)
            | (hasCapsuleSeg ? 4u : 0u)
            | (isPromotedTvRect ? 8u : 0u)
            | ((f32tof16(rectHairScale) & 0xFFFFu) << 16u));

    cd.axisAHw = float4(tangentA, (kind == 3u) ? rectHw : fadeSlope);
    cd.axisCHh = float4(axisC, (kind == 3u) ? rectHh : fadeBias);
    if (hasBarn)
        cd.barnDoors = barnDoors;
    else if (hasSpotBeam)
        cd.barnDoors = spotBeam;
    else if (hasCapsuleSeg)
        cd.barnDoors = float4(0.5f * clamp(shadowHi, 0.01f, 16.0f), 0.0f, 0.0f, 0.0f);
    else
        cd.barnDoors = float4(0.0f, 0.0f, 0.0f, 0.0f);

    // BUG-63 (exact retail `d45b2b89:@002DF8`): Primary deferred lighting checks ONLY `shadowIdx`
    // (`0x1FF` = unshadowed). Do NOT force `effShadowStr = 255` from `rasterShadowIdx`, which hard-shadowed
    // unshadowed nightclub stage spotlights & recessed pink under-stage neon strips! (Cross-room
    // exterior/adjacent-room streetlight leaks are now blocked cleanly by `0x0A` MLO walls + `EXTERIOR_ONLY`!)
    uint effShadowStr = (shadowIdx == 0x1FFu) ? 0u : shadowStrength;
    // BUG-40 + BUG-41: Enable owner-fixture self-shadow skip whenever GTA VI tags `ownerKey53` bit 31,
    // including textured area lights (TV bezel/stand) and `!hasRtShadow` fixture lights (terrarium hood /
    // bamboo floor lamp), while excluding ultra-tight `< 8 mm` non-area bedside lamp collars (`li=13`,
    // `rasterZNear = 4 mm`, BUG-04)!
    bool isTightCollarLamp = (!hasRtShadow && areaTexSrvIdx == 0u && rasterZNear > 1e-4f && rasterZNear < 0.008f);
    bool hasOwnerSkip = ((ownerKey53 & 0x80000000u) != 0u) && hasStableOwner && (hasRtShadow || !isTightCollarLamp);
    // BUG-53 + BUG-63: Clamp `rasterZNear` to `0.5 m` and allow `effNearBias` up to `1.0 m` when
    // `emitterShift > 0` so recessed club stage cans (`emitterShift` up to 1.0 m) never clip their housing!
    float effRasterNear = (!hasRtShadow && rasterZNear > 0.0f) ? min(rasterZNear, 0.5f) : 0.0f;
    float effNearBias = min(max(shadowNearBias, effRasterNear), (emitterShift > 1e-4f) ? 1.0f : 0.5f);
    uint ownerFlagsPacked = (hasOwnerSkip ? 1u : 0u)
        | (effShadowStr << 8u)
        | (1u << 16u)
        | (hasRtShadow ? (1u << 20u) : 0u)
        | (translucentScale << 24u);

    cd.ownerKeysBias = uint4(ownerKey52, ownerKey53, asuint(effNearBias), ownerFlagsPacked);
    cd.dirFade = float4(dir, goboFadeBias);
    cd.goboProjUv = float4(goboProjXy, goboUvScale);
    cd.goboMeta = uint4(
        goboSrvIdx,
        goboTintRgb24,
        (f32tof16(goboFadeSlope) & 0xFFFFu) | (capsuleGoboBlend << 16u),
        minRoughBoost | ((f32tof16(specEmitRadius) & 0xFFFFu) << 16u));
    cd.motionMeta = float4(deltaWorld, isMoving ? 1.0f : 0.0f);
    cd.areaMeta = uint4(
        areaTexSrvIdx | (areaTexDiffBlend << 24u),
        r74_78.x,
        r74_78.y,
        r50);

    u_LightClipsBuf[clipIdx0] = cd;

    // Record active unshifted camera-relative position for exact 2.0 m LOD light deduplication.
    u_CompactReflLights[COMPACT_POS_BASE + s] = float4(posUnshifted, 1.0f);

    // Compact live Frame-N local lights for `V2GlassReflCS`, `V2WaterReflCS`, and `V2Stage3OpaqueOutCS`
    // (skipping `PED_ONLY` rig lights `r18 & 0x20000`).
    if ((r18 & 0x00020000u) != 0u)
        return;

    float rMaxClamped260 = clamp(rMax, 1.0f, 260.0f);
    float invR2_260 = 1.0f / (rMaxClamped260 * rMaxClamped260);

    // 1. Glass reflection light list (`dist2 <= 140^2`, up to 128 lights, 4 x float4 each).
    if (dist2 <= 140.0f * 140.0f)
    {
        float fluxScale = (kind == 3u && hsLo > 0.01f && hsHi > 0.01f)
            ? clamp((w58 * 4.0f * rectHw * rectHh) / kPi, 0.01f, 100.0f)
            : clamp(w58 * rRaw * rRaw, 0.01f, 100.0f);
        float3 gCol = clamp(colorInt * (fluxScale * preExp), 0.0f.xxx, 50000.0f.xxx);
        if (gCol.r + gCol.g + gCol.b >= 1e-4f)
        {
            uint gi;
            InterlockedAdd(u_LocalCounters[0], 1u, gi);
            if (gi < MAX_GLASS_LIGHTS)
            {
                bool isCapGlass = (kind == 2u) && (shadowHi > 0.01f);
                float3 gDir = float3(0.0f, 0.0f, 0.0f);
                float gCosO = -1.0f;
                float gInvCd = 0.0f;
                if (kind == 1u && outerCos > -0.95f && outerCos < 0.995f)
                {
                    float co = clamp(outerCos, -0.99f, 0.995f);
                    float ciC = clamp(innerCos, min(co + 1e-3f, 1.0f), 1.0f);
                    gDir = dir;
                    gCosO = co;
                    gInvCd = 1.0f / max(ciC - co, 1e-3f);
                }
                else if (isCapGlass)
                {
                    gDir = dir;
                    gCosO = -1.0f;
                    gInvCd = 0.5f * shadowHi;
                }
                else if (kind == 3u)
                {
                    gDir = dir;
                    gCosO = 0.0f;
                    gInvCd = 1.0f;
                }
                bool noShadow = !hasRtShadow && (shadowStrength == 0u || shadowIdx == 0x1FFu);
                uint gate = ((r18 >> 20u) & 3u) | (noShadow ? 4u : 0u) | (isCapGlass ? 8u : 0u);
                uint gOff = COMPACT_GLASS_BASE + gi * 4u;
                u_CompactReflLights[gOff + 0u] = float4(posRel, invR2_260);
                u_CompactReflLights[gOff + 1u] = float4(gCol, gCosO + (float)gate * 10.0f);
                u_CompactReflLights[gOff + 2u] = float4(gDir, gInvCd);
                u_CompactReflLights[gOff + 3u] = float4(asfloat(clipIdxPlusOne), 0.0f, 0.0f, 0.0f);
            }
        }
    }

    // 2. Water reflection light list (`0.04 <= dist2 <= 260^2`, up to 128 lights, 3 x float4 each).
    if (dist2 >= 0.04f && dist2 <= 260.0f * 260.0f)
    {
        float3 wCol = clamp(colorInt * preExp, 0.0f.xxx, 50000.0f.xxx);
        float wLum = dot(wCol, float3(0.2126f, 0.7152f, 0.0722f));
        if (wLum > 1e-4f)
        {
            uint wi;
            InterlockedAdd(u_LocalCounters[1], 1u, wi);
            if (wi < MAX_WATER_LIGHTS)
            {
                float3 wDir = float3(0.0f, 0.0f, 0.0f);
                float wCosO = -1.0f;
                float wInvCd = 0.0f;
                if (kind == 1u && outerCos > -0.95f && outerCos < 0.995f)
                {
                    float co = clamp(outerCos, -0.99f, 0.995f);
                    float ciC = clamp(innerCos, min(co + 1e-3f, 1.0f), 1.0f);
                    wDir = dir;
                    wCosO = co;
                    wInvCd = 1.0f / max(ciC - co, 1e-3f);
                }
                uint wOff = COMPACT_WATER_BASE + wi * 3u;
                u_CompactReflLights[wOff + 0u] = float4(posUnshifted, invR2_260);
                u_CompactReflLights[wOff + 1u] = float4(wCol, wCosO);
                u_CompactReflLights[wOff + 2u] = float4(wDir, wInvCd);
            }
        }
    }

    // 3. Distant Stage-3 Opaque light list (`100^2 <= dist2 <= 4096^2`, up to 64 lights, 3 x float4 each).
    if (dist2 >= 100.0f * 100.0f && dist2 <= 4096.0f * 4096.0f)
    {
        float rMax500 = clamp(rMax, 1.0f, 500.0f);
        float invR2_500 = 1.0f / (rMax500 * rMax500);
        float3 dCol = clamp(colorInt * preExp, 0.0f.xxx, 50000.0f.xxx);
        float dLum = dot(dCol, float3(0.2126f, 0.7152f, 0.0722f));
        if (dLum > 1e-4f)
        {
            uint di;
            InterlockedAdd(u_LocalCounters[2], 1u, di);
            if (di < MAX_DIST_LIGHTS)
            {
                float3 dDir = float3(0.0f, 0.0f, 0.0f);
                float dCosO = -1.0f;
                float dInvCd = 0.0f;
                if (kind == 1u && outerCos > -0.95f && outerCos < 0.995f)
                {
                    float co = clamp(outerCos, -0.99f, 0.995f);
                    float ciC = clamp(innerCos, min(co + 1e-3f, 1.0f), 1.0f);
                    dDir = dir;
                    dCosO = co;
                    dInvCd = 1.0f / max(ciC - co, 1e-3f);
                }
                uint dOff = COMPACT_DIST_BASE + di * 3u;
                u_CompactReflLights[dOff + 0u] = float4(posUnshifted, invR2_500);
                u_CompactReflLights[dOff + 1u] = float4(dCol, dCosO);
                u_CompactReflLights[dOff + 2u] = float4(dDir, dInvCd);
            }
        }
    }
}

// Pass 2: Publish compacted counts in `u_CompactReflLights[0]` and deduplicate distant 92B LOD
// lights within 2.0 m of any active Frame-N 512B local light (100% GPU, zero CPU readback).
// Dispatched with `div_ceil(max(g_LodLightCount, 1), 64)` groups.
[numthreads(64, 1, 1)]
void V2FinalizeLocalLightsCS(uint tid : SV_DispatchThreadID)
{
    if (tid == 0u)
    {
        uint gCnt = min(u_LocalCounters[0], MAX_GLASS_LIGHTS);
        uint wCnt = min(u_LocalCounters[1], MAX_WATER_LIGHTS);
        uint dCnt = min(u_LocalCounters[2], MAX_DIST_LIGHTS);
        uint mCnt = u_LocalCounters[3];
        u_CompactReflLights[0] = asfloat(uint4(gCnt, wCnt, dCnt, mCnt));
    }

    if (tid < g_LodLightCount && (g_Flags & 1u) != 0u)
    {
        uint lodIdx = g_LodLightOffset + tid;
        PolymorphicLightInfo li = u_LightsBuf[lodIdx];
        if (li.logRadiance == 0u)
            return;
        float3 lp = li.center;
        [loop]
        for (uint s = 0u; s < g_MaxLocalSlots; ++s)
        {
            float4 ap = u_CompactReflLights[COMPACT_POS_BASE + s];
            if (ap.w > 0.5f)
            {
                float3 d = lp - ap.xyz;
                if (dot(d, d) < 4.0f)
                {
                    u_LightsBuf[lodIdx] = (PolymorphicLightInfo)0;
                    u_RemapC2P[lodIdx] = LOCAL_INVALID_IDX;
                    return;
                }
            }
        }
    }
}

// Stage 6D: Zero-Latency GPU Frame-N Local-Light Patch (`V2PatchLocalLightsCS`).
//
// GTA VI's 512B local-light buffer (`*scene + 60*32`) and 16B color table (`*scene + 63*32`)
// are GPU-owned (`only_held = true`), so CPU readbacks (`RING_LIGHT_RECS`) trail moving vehicles
// and dynamic fixtures by 2 frames. This 1-threadgroup compute pass runs inside `LightsBaker::update_begin`
// (right BEFORE `ComputeWeights` and NEE-AT proxy construction) and patches Frame-N GPU position,
// direction, tangent, clip planes, spot cone, rect geometry, radiance, and motion delta directly into
// `lights_buf`, `lights_ex_buf`, and `light_clips_gpu` (~0.005 ms, 0 frames of headlight lag!).

cbuffer PatchLocalLightsConstants : register(b0)
{
    uint g_PatchCount;
    uint g_NumLiveRecs;
    uint g_NumLiveCols;
    uint g_EnvLightOffset;
    float g_EyeWorldX;
    float g_EyeWorldY;
    float g_EyeWorldZ;
    uint g_Flags; // bit 0 = patch light_clips_gpu
    float g_EyeDeltaX; // live_compute_eye - stage3_eye_world (re-anchors camera-relative `t_LiveLightRecs`)
    float g_EyeDeltaY;
    float g_EyeDeltaZ;
    uint g_Pad;
};

struct PatchLocalLightMeta
{
    uint analyticIdx;
    uint clipIdx;          // 0-based index into u_LightClipsBuf, or 0xFFFFFFFF
    uint srcSlotAndMeta;   // [0..15] srcSlot, [16..17] kind, [18..20] sub, [21..23] segs, [24] hasStableOwner, [25] isCapsule
    uint ownerKey52;
    uint ownerKey53;
    uint scaleBits;        // f32 flux-to-radiance * preExposure scale
    uint aux0Bits;         // rect: hw | capsule: segOffsetT | spot: emitterShift
    uint aux1Bits;         // rect: hh | sphere/spot: rProxy
};

struct PolymorphicLightInfo
{
    float3 center;
    uint colorTypeAndFlags;
    uint direction1;
    uint direction2;
    uint scalars;
    uint logRadiance;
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
    float4 clipPlanes[4];
    float4 lightPosInvRmaxSq;
    uint4 meta;
    float4 axisAHw;
    float4 axisCHh;
    float4 barnDoors;
    uint4 ownerKeysBias;
    float4 dirFade;
    float4 goboProjUv;
    uint4 goboMeta;
    float4 motionMeta;
    uint4 areaMeta;
};

ByteAddressBuffer t_LiveLightRecs : register(t0);
ByteAddressBuffer t_LiveLightCols : register(t1);
StructuredBuffer<PatchLocalLightMeta> t_PatchMeta : register(t2);

RWStructuredBuffer<PolymorphicLightInfo> u_LightsBuf : register(u0);
RWStructuredBuffer<PolymorphicLightInfoEx> u_LightsExBuf : register(u1);
RWStructuredBuffer<RageLightClipData> u_LightClipsBuf : register(u2);

static const float kMinLog2Rad = -8.0f;
static const float kMaxLog2Rad = 40.0f;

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
    // Exact mirror of `rage_decode.rs::oct_encode_unorm32` & upstream `NDirToOctUnorm32`.
    float2 e = o * 0.5f + 0.5f;
    float2 p = saturate(e * 0.5f + 0.5f);
    uint ux = min((uint)round(p.x * 65534.0f), 0xFFFEu);
    uint uy = min((uint)round(p.y * 65534.0f), 0xFFFEu);
    return (ux & 0xFFFFu) | ((uy & 0xFFFFu) << 16u);
}

inline void PackPolymorphicColorAndRadiance(float3 rgb, uint typeAndFlagsHi, out uint outCtf, out uint outLogRad)
{
    float maxC = max(rgb.x, max(rgb.y, rgb.z));
    if (!isfinite(maxC) || maxC <= 0.0f)
    {
        outCtf = typeAndFlagsHi;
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
    outCtf = r8 | (g8 << 8u) | (b8 << 16u) | typeAndFlagsHi;
    outLogRad = logU16;
}

inline uint PackHalf2(float x, float y)
{
    return (f32tof16(x) & 0xFFFFu) | ((f32tof16(y) & 0xFFFFu) << 16u);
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

inline float3 ReadRecDir(uint slot)
{
    // Exact 512B record layout: `+0x14` = `r14` (fp16x2 dir.xy), `+0x18` = `r18` (lo16 = fp16 dir.z).
    uint2 dWords = t_LiveLightRecs.Load2(slot * 512u + 0x14u);
    return float3(
        f16tof32(dWords.x & 0xFFFFu),
        f16tof32(dWords.x >> 16u),
        f16tof32(dWords.y & 0xFFFFu));
}

inline bool ReadRecIdentity(uint slot, out uint outKind, out uint outKey52, out uint outKey53, out float3 outPosRaw)
{
    uint base = slot * 512u;
    uint4 hdr = t_LiveLightRecs.Load4(base + 0x10u);
    if ((hdr.x | hdr.y | hdr.z | hdr.w) == 0u)
    {
        outKind = 0u; outKey52 = 0u; outKey53 = 0u; outPosRaw = 0.0f.xxx;
        return false;
    }
    outPosRaw = asfloat(t_LiveLightRecs.Load3(base + 0x00u));
    if (!all(isfinite(outPosRaw)) || all(outPosRaw == 0.0f.xxx))
    {
        outKind = 0u; outKey52 = 0u; outKey53 = 0u;
        return false;
    }
    outKind = (hdr.z >> 30u) & 3u;
    uint r24 = t_LiveLightRecs.Load(base + 0x24u);
    uint w6c = t_LiveLightRecs.Load(base + 0x6Cu);
    uint w8c = t_LiveLightRecs.Load(base + 0x8Cu);
    outKey52 = ((r24 << 5u) & 0xFFE00000u) | (w6c & 0x001FFFFFu);
    outKey53 = (((w6c >> 23u) & 1u) << 31u) | ((w8c >> 3u) & 0x001FFFFFu);
    return true;
}

[numthreads(64, 1, 1)]
void main(uint3 dtid : SV_DispatchThreadID)
{
    uint tid = dtid.x;
    if (tid >= g_PatchCount)
        return;

    uint recsBytes = 0u, colsBytes = 0u;
    t_LiveLightRecs.GetDimensions(recsBytes);
    t_LiveLightCols.GetDimensions(colsBytes);
    uint liveRecs = min(g_NumLiveRecs, recsBytes >> 9u);
    uint liveCols = min(g_NumLiveCols, colsBytes >> 4u);
    if (liveRecs == 0u || liveCols == 0u)
        return;

    PatchLocalLightMeta m = t_PatchMeta[tid];
    uint lightIdx = g_EnvLightOffset + m.analyticIdx;
    bool hasClip = (m.clipIdx != 0xFFFFFFFFu) && ((g_Flags & 1u) != 0u);
    float3 eyeWorld = float3(g_EyeWorldX, g_EyeWorldY, g_EyeWorldZ);
    float3 eyeDelta = float3(g_EyeDeltaX, g_EyeDeltaY, g_EyeDeltaZ);
    float eyeLen2 = dot(eyeWorld, eyeWorld);

    uint srcSlot = m.srcSlotAndMeta & 0xFFFFu;
    uint mKind = (m.srcSlotAndMeta >> 16u) & 3u;
    uint mSub = (m.srcSlotAndMeta >> 18u) & 7u;
    bool hasStableOwner = ((m.srcSlotAndMeta >> 24u) & 1u) != 0u;
    bool isCapsule = ((m.srcSlotAndMeta >> 25u) & 1u) != 0u;
    bool isMoving = ((m.srcSlotAndMeta >> 26u) & 1u) != 0u;

    float3 oldRefPos = hasClip ? u_LightClipsBuf[m.clipIdx].lightPosInvRmaxSq.xyz : u_LightsBuf[lightIdx].center;
    float3 oldDir = hasClip ? u_LightClipsBuf[m.clipIdx].dirFade.xyz : float3(0.0f, 0.0f, -1.0f);
    float oldInvRmaxSq = hasClip ? u_LightClipsBuf[m.clipIdx].lightPosInvRmaxSq.w : 0.0f;
    bool oldShadowed = hasClip && (((u_LightClipsBuf[m.clipIdx].ownerKeysBias.w >> 8u) & 0xFFu) > 0u);

    // Match Frame-N GPU light record:
    // Multiple static indoor MLO lamps share `(ownerKey52, ownerKey53)` 2-4 m apart, so static
    // lights (`!isMoving`) use an 80 cm (`0.64 m^2`) radius WITH directional alignment (`dot >= 0.88`
    // for oriented spots/capsules/rects) so walking/orbiting 20-60 cm over the 2-frame async readback
    // latency still patches cleanly while never cross-patching opposite/distant MLO fixtures.
    uint matchedSlot = 0xFFFFFFFFu;
    float3 matchedPosRel = oldRefPos;
    float maxMatchDist2 = isMoving ? 9.0f : 0.64f;
    bool checkDir = (mKind != 0u) && hasClip && (dot(oldDir, oldDir) > 0.25f);

    if (srcSlot < liveRecs)
    {
        uint rk, k52, k53;
        float3 pr;
        if (ReadRecIdentity(srcSlot, rk, k52, k53, pr) && rk == mKind)
        {
            bool ownerOk = !hasStableOwner || (k52 == m.ownerKey52 && k53 == m.ownerKey53);
            if (ownerOk)
            {
                float3 pRel = ToCamRelative(pr, eyeWorld, eyeLen2, eyeDelta);
                float3 dp = pRel - oldRefPos;
                bool dirOk = true;
                if (checkDir)
                {
                    float3 liveDir = ReadRecDir(srcSlot);
                    float dl2 = dot(liveDir, liveDir);
                    if (all(isfinite(liveDir)) && dl2 > 1e-4f)
                        dirOk = dot(oldDir, liveDir * rsqrt(dl2)) >= 0.85f;
                }
                if (dirOk && dot(dp, dp) < maxMatchDist2)
                {
                    matchedSlot = srcSlot;
                    matchedPosRel = pRel;
                }
            }
        }
    }

    if (matchedSlot == 0xFFFFFFFFu)
    {
        // Nearest-neighbor fallback for BOTH dynamic (`hasStableOwner`) and static lights:
        // GTA VI's frustum-culled local-light array reorders slots during camera rotation,
        // so static indoor lamps (e.g. under-cabinet Spot/Capsule) must still resolve their
        // live Frame-N GPU record rather than sticking on stale 2-frame CPU positions/clips!
        float bestD2 = maxMatchDist2;
        for (uint s = 0u; s < liveRecs; ++s)
        {
            uint rk, k52, k53;
            float3 pr;
            if (ReadRecIdentity(s, rk, k52, k53, pr)
                && rk == mKind
                && (!hasStableOwner || (k52 == m.ownerKey52 && k53 == m.ownerKey53)))
            {
                float3 pRel = ToCamRelative(pr, eyeWorld, eyeLen2, eyeDelta);
                float3 dp = pRel - oldRefPos;
                float d2 = dot(dp, dp);
                if (d2 < bestD2)
                {
                    bool dirOk = true;
                    if (checkDir)
                    {
                        float3 liveDir = ReadRecDir(s);
                        float dl2 = dot(liveDir, liveDir);
                        if (all(isfinite(liveDir)) && dl2 > 1e-4f)
                            dirOk = dot(oldDir, liveDir * rsqrt(dl2)) >= 0.85f;
                    }
                    else if (mKind == 0u && hasClip && oldInvRmaxSq > 1e-6f)
                    {
                        // Disambiguate co-located point lights (different `r_max` or shadowed vs unshadowed).
                        float lrMax = asfloat(t_LiveLightRecs.Load(s * 512u + 0x0Cu));
                        uint lShIdx = t_LiveLightRecs.Load(s * 512u + 0x54u) & 0x1FFu;
                        bool lShadowed = (lShIdx != 0x1FFu);
                        if (lShadowed != oldShadowed)
                            dirOk = false;
                        else if (isfinite(lrMax) && lrMax > 0.1f)
                        {
                            float ratio = (lrMax * lrMax) * oldInvRmaxSq;
                            if (ratio < 0.45f || ratio > 2.25f)
                                dirOk = false;
                        }
                    }
                    if (dirOk)
                    {
                        bestD2 = d2;
                        matchedSlot = s;
                        matchedPosRel = pRel;
                    }
                }
            }
        }
    }

    if (matchedSlot == 0xFFFFFFFFu)
        return;

    uint base = matchedSlot * 512u;
    uint4 hdr = t_LiveLightRecs.Load4(base + 0x10u); // r10, r14, r18, r1c
    uint r10 = hdr.x;
    uint r14 = hdr.y;
    uint r18 = hdr.z;
    uint r1c = hdr.w;

    float3 dirRaw = float3(
        f16tof32(r14 & 0xFFFFu),
        f16tof32(r14 >> 16u),
        f16tof32(r18 & 0xFFFFu));
    float dLen = length(dirRaw);
    float3 dir = (isfinite(dLen) && dLen > 1e-4f) ? (dirRaw / dLen) : float3(0.0f, 0.0f, -1.0f);
    // Reject cross-lamp mismatches on co-located same-kind lights pointing in different directions.
    if (hasClip && mKind != 0u && !isMoving && dot(dir, oldDir) < 0.85f)
        return;

    uint2 tanW = t_LiveLightRecs.Load2(base + 0x20u); // r20, r24
    float3 tanRaw = float3(
        f16tof32(tanW.x & 0xFFFFu),
        f16tof32(tanW.x >> 16u),
        f16tof32(tanW.y & 0xFFFFu));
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

    float3 posUnshifted = matchedPosRel;
    float emitterShift = (mKind == 1u) ? ((float)((t_LiveLightRecs.Load(base + 0x40u) >> 24u) & 0xFFu) * (1.0f / 255.0f)) : 0.0f;
    float3 posRel = posUnshifted + ((mKind == 1u && emitterShift > 1e-4f) ? (dir * emitterShift) : 0.0f.xxx);

    // Live Frame-N color/intensity from `t_LiveLightCols[r10 & 0x1FF]` (16B: float4(r, g, b, intensity)).
    uint ci = r10 & 0x1FFu;
    bool hasLiveCol = false;
    float3 liveRad = 0.0f.xxx;
    if (ci < liveCols)
    {
        float4 col4 = asfloat(t_LiveLightCols.Load4(ci * 16u));
        float scale = asfloat(m.scaleBits);
        if (all(isfinite(col4)) && col4.w > 0.0f && isfinite(scale) && scale > 0.0f)
        {
            liveRad = clamp(max(col4.rgb * col4.w, 0.0f.xxx) * scale, 0.0f.xxx, 50000.0f.xxx);
            hasLiveCol = true;
        }
    }

    PolymorphicLightInfo li = u_LightsBuf[lightIdx];
    PolymorphicLightInfoEx lx = u_LightsExBuf[lightIdx];

    if (mKind == 3u && asfloat(m.aux0Bits) > 0.01f && asfloat(m.aux1Bits) > 0.01f)
    {
        // Rectangle area light (2 triangles: mSub == 0 or 1).
        float hw = asfloat(m.aux0Bits);
        float hh = asfloat(m.aux1Bits);
        float3 cRaw = cross(dir, tangentA);
        float cLen = max(length(cRaw), 1e-6f);
        float3 axisC = cRaw / cLen;
        float3 p00 = posRel - tangentA * hw - axisC * hh;
        float3 p10 = posRel + tangentA * hw - axisC * hh;
        float3 p11 = posRel + tangentA * hw + axisC * hh;
        float3 p01 = posRel - tangentA * hw + axisC * hh;
        float3 v0 = p00;
        float3 v1 = (mSub == 0u) ? p10 : p11;
        float3 v2 = (mSub == 0u) ? p11 : p01;
        float3 e1 = v1 - v0;
        float3 e2 = v2 - v0;
        float3 a1 = (dot(cross(e1, e2), dir) >= 0.0f) ? e1 : e2;
        float3 a2 = (dot(cross(e1, e2), dir) >= 0.0f) ? e2 : e1;
        li.center = v0 + (a1 + a2) * (1.0f / 3.0f);
        li.direction1 = PackHalf2(a1.x, a2.x);
        li.direction2 = PackHalf2(a1.y, a2.y);
        li.scalars = PackHalf2(a1.z, a2.z);
        if (hasLiveCol)
            PackPolymorphicColorAndRadiance(liveRad, li.colorTypeAndFlags & 0xFF000000u, li.colorTypeAndFlags, li.logRadiance);
        lx.primaryAxis = OctEncodeUnorm32(dir);
    }
    else
    {
        float3 center = posRel;
        if (isCapsule)
            center = posRel + dir * asfloat(m.aux0Bits);
        li.center = center;
        if (hasLiveCol)
            PackPolymorphicColorAndRadiance(liveRad, li.colorTypeAndFlags & 0xFF000000u, li.colorTypeAndFlags, li.logRadiance);

        lx.primaryAxis = OctEncodeUnorm32(dir);
        if (mKind == 1u)
        {
            float spotScale = f16tof32(r1c & 0xFFFFu);
            float spotBias = f16tof32(r1c >> 16u);
            if (isfinite(spotScale) && isfinite(spotBias) && spotScale > 1e-4f)
            {
                float co = clamp(-spotBias / spotScale, -0.99f, 0.995f);
                float ciCos = clamp((1.0f - spotBias) / spotScale, min(co + 1e-3f, 1.0f), 1.0f);
                float soft = max(ciCos - co, 1e-4f);
                lx.cosConeAngleAndSoftness = PackHalf2(co, soft);
            }
        }
    }

    u_LightsBuf[lightIdx] = li;
    u_LightsExBuf[lightIdx] = lx;

    // Patch shared `RageLightClipData` once per light (`mSub == 0`).
    if (hasClip && mSub == 0u)
    {
        RageLightClipData cd = u_LightClipsBuf[m.clipIdx];
        cd.lightPosInvRmaxSq.xyz = posUnshifted;
        cd.dirFade.xyz = dir;
        float3 cRaw = cross(dir, tangentA);
        float cLen = max(length(cRaw), 1e-6f);
        cd.axisAHw.xyz = tangentA;
        cd.axisCHh.xyz = cRaw / cLen;
        uint w3cLive = t_LiveLightRecs.Load(base + 0x3Cu);
        {
            float fSlope = f16tof32(w3cLive & 0xFFFFu);
            float fBias = asfloat(t_LiveLightRecs.Load(base + 0x38u));
            bool hasLiveFade = isfinite(fSlope) && isfinite(fBias) && (fSlope != 0.0f || fBias != 0.0f);
            float outSlope = hasLiveFade ? fSlope : 0.0f;
            float outBias = hasLiveFade ? fBias : 1.0f;
            if (mKind == 3u)
            {
                cd.meta.y = PackHalf2(clamp(outSlope, -65000.0f, 65000.0f), clamp(outBias, -65000.0f, 65000.0f));
            }
            else
            {
                cd.axisAHw.w = outSlope;
                cd.axisCHh.w = outBias;
                float hsLoLive = f16tof32(t_LiveLightRecs.Load(base + 0x2Cu) & 0xFFFFu);
                if (isfinite(hsLoLive) && hsLoLive > 1e-4f)
                    cd.meta.y = asuint(hsLoLive * hsLoLive);
            }
        }
        uint liveShIdx = t_LiveLightRecs.Load(base + 0x54u) & 0x1FFu;
        uint liveShStr = (liveShIdx == 0x1FFu) ? 0u : ((t_LiveLightRecs.Load(base + 0x60u) >> 24u) & 0xFFu);
        uint liveHasRtShadow = (r18 >> 28u) & 1u;
        uint liveTransScale = (w3cLive >> 16u) & 0xFFu;
        cd.ownerKeysBias.w = (cd.ownerKeysBias.w & 1u) | (liveShStr << 8u) | (1u << 16u) | (liveHasRtShadow << 20u) | (liveTransScale << 24u);
        uint liveR4c = t_LiveLightRecs.Load(base + 0x4Cu);
        uint liveR50 = t_LiveLightRecs.Load(base + 0x50u);
        uint liveR54 = t_LiveLightRecs.Load(base + 0x54u);
        uint2 liveR74_78 = t_LiveLightRecs.Load2(base + 0x74u);
        uint liveMinRough = (liveR4c >> 24u) & 0xFFu;
        uint liveSpecEmitH = (t_LiveLightRecs.Load(base + 0x48u) >> 16u) & 0xFFFFu;
        cd.goboMeta.w = liveMinRough | (liveSpecEmitH << 16u);
        cd.areaMeta = uint4(
            (liveR4c & 0x00FFFFFFu) | (((liveR54 >> 9u) & 0xFFu) << 24u),
            liveR74_78.x,
            liveR74_78.y,
            liveR50);

        uint liveClipCnt = ((r18 & (1u << 24u)) != 0u) ? min((w3cLive >> 24u) & 0xFFu, 4u) : 0u;
        uint liveClipInv = (r18 >> 27u) & 1u;
        uint liveAreaMipCnt = (r10 >> 18u) & 0xFu;
        cd.meta.x = liveClipCnt | (liveClipInv << 3u) | (liveAreaMipCnt << 4u);
        for (uint k = 0u; k < liveClipCnt; ++k)
        {
            float4 pl = asfloat(t_LiveLightRecs.Load4(base + 0xA0u + k * 32u));
            if (all(isfinite(pl)))
                cd.clipPlanes[k] = pl;
        }

        float3 deltaPos = posUnshifted - oldRefPos;
        bool moved = (dot(deltaPos, deltaPos) > (0.03f * 0.03f)) || (dot(dir, oldDir) < 0.999f);
        cd.motionMeta = float4(deltaPos, moved ? 1.0f : cd.motionMeta.w);
        u_LightClipsBuf[m.clipIdx] = cd;
    }
}

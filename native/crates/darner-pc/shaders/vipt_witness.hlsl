// SPDX-License-Identifier: GPL-3.0-or-later
// Experimental one-ray measurement. All ten SRVs come from the same
// allocator pair as the real RR input. No resources are written by NGX here.
#include "vipt_frame.hlsli"
Texture2D<float4> resultColor : register(t0);
Texture2D<float4> resultDiffuse : register(t1);
Texture2D<float4> resultSpecular : register(t2);
Texture2D<float4> resultNormal : register(t3);
Texture2D<float> resultDistance : register(t4);
Texture2D<float4> controlColor : register(t5);
Texture2D<float4> controlDiffuse : register(t6);
Texture2D<float4> controlSpecular : register(t7);
Texture2D<float4> controlNormal : register(t8);
Texture2D<float> controlDistance : register(t9);
ByteAddressBuffer orderOK : register(t0, space1);
RWByteAddressBuffer snapshot : register(u0, space1);

// Count material changes in the actual camera-space RR input. Ignore
// differences of at most two FP16 steps from half conversion/rounding.
void compareDepths(uint index) {
    if (index >= min(MAX_COMPARE,snapshot.Load(COMPARE))) return;
    uint4 data = snapshot.Load4(compareRow(index));
    bool weighted = (data.x & (WEIGHT_ROW | PROFILE_ROW)) != 0;
    uint where = (data.x & PROFILE_ROW) ? PROFILE_RR : WEIGHT_RR;
    uint2 pixel = uint2(data.x & 65535, (data.x & ~(WEIGHT_ROW | PROFILE_ROW)) >> 16);
    bool mirror = (data.y & 65535) == MIRROR_ROW;
    float3 two = secondRGB(data.yzw);
    float3 one = mirror ? two : firstRGB(data.yzw);
    float3 actual = resultColor[pixel].rgb;
    uint unused;
    uint3 a = f32tof16(max(one,0)), b = f32tof16(max(two,0)), c = f32tof16(max(actual,0));
    if ((mirror && f32tof16(resultDistance[pixel]) != (data.w & 65535)) ||
        !all(isfinite(one)) || !all(isfinite(two)) || !all(isfinite(actual)) ||
        any(a > b + 2) || any(b > c + 2)) {
        if (mirror && f32tof16(resultDistance[pixel]) != (data.w & 65535))
            snapshot.InterlockedAdd(GLOSS_STATS+12,1,unused);
        if (weighted) snapshot.InterlockedAdd(where+12,1,unused);
        snapshot.InterlockedAdd(COMPARE+24,1,unused);
        return;
    }
    if (weighted) snapshot.InterlockedAdd(where,1,unused);
    snapshot.InterlockedAdd(COMPARE+4,1,unused);
    if (any(b > a + 2)) snapshot.InterlockedAdd(COMPARE+8,1,unused);
    if (any(c > b + 2)) {
        snapshot.InterlockedAdd(COMPARE+12,1,unused);
        if (mirror) {
            [unroll] for (uint i=0; i<3; ++i)
                if (data.z & (1u<<i)) snapshot.InterlockedAdd(MIRROR_STATS + 4*(12+i),1,unused);
            [unroll] for (uint j=0; j<3; ++j)
                if (data.z & (8u<<j)) snapshot.InterlockedAdd(GLOSS_STATS + 4*(4+j),1,unused);
        }
        const float3 weights = float3(0.2126,0.7152,0.0722);
        float relative = dot(actual-two,weights) / max(0.001,dot(two,weights));
        if (weighted) {
            snapshot.InterlockedAdd(where+4,1,unused);
            if (relative > 0.01) snapshot.InterlockedAdd(where+8,1,unused);
        }
        if (relative > 0.01) snapshot.InterlockedAdd(COMPARE+16,1,unused);
        if (relative > 0.10) snapshot.InterlockedAdd(COMPARE+20,1,unused);
    }
}

[numthreads(5,5,1)]
void main(uint2 local : SV_DispatchThreadID) {
    [branch] if (!orderOK.Load(0)) return;
    if (local.x >= 5) {
        compareDepths((local.x - 5) * 5 + local.y);
        return;
    }
    if (!snapshot.Load(76)) return;
    uint2 pixel = snapshot.Load2(80) + local - 2;
    uint2 size = snapshot.Load2(192);
    if (any(pixel >= size)) return;
    uint unused;
    if (all(local == 2) && snapshot.Load(156) == 0x501u &&
        resultDistance[pixel] != f16tof32(f32tof16(asfloat(snapshot.Load(184))))) {
        snapshot.InterlockedAdd(72,1,unused);
    }
    if (any(asuint(resultDiffuse[pixel]) != asuint(controlDiffuse[local]))
     || any(asuint(resultSpecular[pixel]) != asuint(controlSpecular[local]))
     || any(asuint(resultNormal[pixel]) != asuint(controlNormal[local]))
     || asuint(resultDistance[pixel]) != asuint(controlDistance[local])) {
        snapshot.InterlockedAdd(72,1,unused);
    }
    float3 before = controlColor[local].rgb;
    float3 after = resultColor[pixel].rgb;
    if (any(after > before)) snapshot.InterlockedAdd(68,1,unused);
    uint at = MEASUREMENTS + (local.x + 5 * local.y) * 32;
    uint xy = pixel.x | (pixel.y << 16);
    snapshot.Store4(at, uint4(xy,asuint(before)));
    snapshot.Store4(at + 16, uint4(xy,asuint(after)));
}

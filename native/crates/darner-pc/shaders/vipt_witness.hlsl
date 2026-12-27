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

[numthreads(5,5,1)]
void main(uint2 local : SV_DispatchThreadID) {
    [branch] if (!orderOK.Load(0)) return;
    if (!snapshot.Load(76)) return;
    uint2 pixel = snapshot.Load2(80) + local - 2;
    uint2 size = snapshot.Load2(192);
    if (any(pixel >= size)) return;
    uint unused;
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

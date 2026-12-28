// SPDX-License-Identifier: GPL-3.0-or-later
// See NOTICE.md and VIPT v0.3.4 full_pt/lamps.hlsl::skyFrom.
// Capture on the light pass while the title's cube and raw views are live.
#include "vipt_frame.hlsli"
#include "vipt_sky.hlsli"

cbuffer Params : register(b0) { uint2 shifts; uint2 frame; };
RWByteAddressBuffer capture : register(u0);
TextureCube<float4> skyCube : register(t0);
ByteAddressBuffer exposure : register(t1);
ByteAddressBuffer frameData : register(t2);
SamplerState linearClamp : register(s0);

// One group owns the entire slot. RECORDS clears valid even if this pass
// is skipped. The producer's UAV barrier orders the subsequent reader.
[RootSignature("RootConstants(num32BitConstants=4,b0), UAV(u0), "
    "DescriptorTable(SRV(t0,numDescriptors=1,flags=DESCRIPTORS_VOLATILE | DATA_VOLATILE)), "
    "SRV(t1), SRV(t2), StaticSampler(s0,filter=FILTER_MIN_MAG_MIP_LINEAR,"
    "addressU=TEXTURE_ADDRESS_CLAMP,addressV=TEXTURE_ADDRESS_CLAMP,addressW=TEXTURE_ADDRESS_CLAMP)")]
[numthreads(16,16,1)]
void main(uint2 lane : SV_GroupThreadID) {
    uint width, height;
    skyCube.GetDimensions(width, height);
    if (!width || width != height || any(shifts > 12) || any(shifts & 3)) return;

    // Byte offsets from the original views, adjusted once for root alignment.
    float inverseExposure = asfloat(exposure.Load(8 + shifts.x));
    float scale = asfloat(frameData.Load(1832 + shifts.y));
    float gain = inverseExposure * scale;
    if (!(inverseExposure > 0 && scale > 0 && gain > 0 && viptSkyFinite(float3(inverseExposure, scale, gain)))) return;

    [unroll] for (uint y = 0; y < SKY_SIDE; y += 16) {
        [unroll] for (uint x = 0; x < SKY_SIDE; x += 16) {
            uint2 p = lane + uint2(x,y);
            float3 d = viptSkyDirection((p + 0.5) / SKY_SIDE);
            float3 rgb = viptSkyRadiance(skyCube.SampleLevel(linearClamp,d,0).rgb, inverseExposure, scale);
            capture.Store4(viptSkyAddress(p), uint4(asuint(rgb),0));
        }
    }
    if (all(lane == 0)) capture.Store4(SKY_DATA, uint4(1,frame,0));
}

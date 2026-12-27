// SPDX-License-Identifier: GPL-3.0-or-later
// Experimental. See NOTICE.md for source and permission. Native tabled
// views are bound here only while the original dispatch owns their data.
#include "vipt_frame.hlsli"

cbuffer Params : register(b0) { uint4 params; };
RWByteAddressBuffer capture : register(u0);

#ifdef SUN
ByteAddressBuffer sunlight : register(t0);
ByteAddressBuffer environment : register(t1);
ByteAddressBuffer frameData : register(t2);
Texture1D<float4> atmosphere : register(t3);
SamplerState linearClamp : register(s0);
cbuffer Camera : register(b1) { float4 viewRows[13]; };

[RootSignature("RootConstants(num32BitConstants=4,b0), UAV(u0), SRV(t0), SRV(t1), SRV(t2), CBV(b1), DescriptorTable(SRV(t3,numDescriptors=1,flags=DESCRIPTORS_VOLATILE | DATA_VOLATILE)), StaticSampler(s0,filter=FILTER_MIN_MAG_MIP_LINEAR,addressU=TEXTURE_ADDRESS_CLAMP,addressV=TEXTURE_ADDRESS_CLAMP,addressW=TEXTURE_ADDRESS_CLAMP)")]
[numthreads(1,1,1)]
void main() {
    // Direct sunlight from full_pt/lamps.hlsl. The camera is in world
    // coordinates. The two near structures are camera relative.
    float3 d = -asfloat(sunlight.Load3(288 + params.x));
    float3 rgb = asfloat(sunlight.Load3(316 + params.x));
    float factor = asfloat(environment.Load(180 + params.y));
    float scale = asfloat(frameData.Load(1808 + params.z));
    float height = -viewRows[12].z;
    uint width;
    atmosphere.GetDimensions(width);
    float3 air = atmosphere.SampleLevel(linearClamp, pow(max(height,1.0)/8000.0,0.25), 0).rgb;
    float3 energy = rgb * factor * air * scale;
    bool ok = width > 0 && isfinite(height) && abs(dot(d, d) - 1) < 0.05 && all(isfinite(energy)) && any(energy > 0);
    capture.Store4(16, uint4(asuint(ok ? normalize(d) : 0), ok));
    capture.Store3(32, asuint(ok ? max(energy,0) : 0));
}
#else
ByteAddressBuffer source : register(t0);
uint tyre(uint id) {
    if (id >= params.x) return 0;
    uint at = params.y + id * 116;
    uint head = source.Load(at);
    uint number = head >> 22;
    if (number != 16 && number != 147) return 0;
    uint family = head & 7;
    bool cut = (head & 256) && (family == 0 || family == 2) && asfloat(source.Load(at + 84)) > 0;
    bool solid = !cut && family != 3 && !(head & (4096 | 2048 | 245760 | 512));
    return solid ? number : 0;
}

[RootSignature("RootConstants(num32BitConstants=4,b0), UAV(u0), SRV(t0)")]
[numthreads(64,1,1)]
void main(uint id : SV_DispatchThreadID) {
    if (id * 4 >= params.x) return;
    if (!id) {
        capture.Store4(0, uint4(params.zw, params.x, 0));
        [unroll] for (uint k = 16; k < MEASUREMENTS; k += 16) capture.Store4(k, 0);
    }
    // A tyre has a distinct identifier in the raytracing material record.
    // No texture, instance palette or fallback tint is involved in this
    // branch of full_pt/colour.hlsli (painted).
    // Four byte-sized identifiers share a word. Each lane owns its word.
    uint first = 4 * id;
    uint ids = tyre(first) | (tyre(first+1) << 8) | (tyre(first+2) << 16) | (tyre(first+3) << 24);
    capture.Store(MATERIAL_IDS + first, ids);
}
#endif

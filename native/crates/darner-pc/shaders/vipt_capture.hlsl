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
#elif defined(EXPOSURE)
ByteAddressBuffer exposure : register(t0);

// VIPT gather.hlsl::begin and Native's Final Gather read element 23
// of table 0. Use the actual word pair, including the root SRV shift.
[RootSignature("RootConstants(num32BitConstants=4,b0), UAV(u0), SRV(t0)")]
[numthreads(1,1,1)]
void main() {
    capture.Store2(200, exposure.Load2(params.x));
    capture.Store(172, params.y);
}
#elif defined(ALBEDO)
// The generic diffuse branch of full_pt/trace.hlsl uses the texture
// at +52 and, if present, a vertex-selected palette at +60. Limit this
// estimate to unpaletted records with an independently matching base
// texture in the current material list (full_pt/colour.hlsli::layered).
// Integrate the last small mip in linear space for a broad diffuse lobe.
// No reconstruction of per-vertex tints, layer masks, or high-frequency UVs.
ByteAddressBuffer lists : register(t0);
ByteAddressBuffer indices : register(t1);
Texture2D<float4> pictures[65536] : register(t0, space1);

[RootSignature("RootConstants(num32BitConstants=4,b0), UAV(u0), SRV(t0), SRV(t1), DescriptorTable(SRV(t0,space=1,numDescriptors=65536,flags=DESCRIPTORS_VOLATILE | DATA_VOLATILE))")]
[numthreads(64,1,1)]
void main(uint id : SV_DispatchThreadID) {
    if (id >= params.x) return;
    uint at = MATERIAL_IDS + 16 * id;
    uint4 candidate = capture.Load4(at);
    uint number = candidate.y, slot = candidate.z, offset = candidate.w;
    bool coat = candidate.x == (0x40000000u | number) && reflectionBase(number);
    if (!baseLayer(number) && !coat) return;
    if (!slot || slot >= 606782 || !offset || (offset & 3) || params.z < 4 || offset > params.z - 4) return;
    if ((lists.Load(offset + params.y) & 0x7ffffffu) != slot) return;
    uint index = indices.Load(4 * slot);
    if (!index || index >= 65536) return;
    Texture2D<float4> image = pictures[NonUniformResourceIndex(index)];
    uint width, height, levels;
    image.GetDimensions(0, width, height, levels);
    if (!width || !height || !levels || levels > 16) return;
    uint mip = levels - 1;
    width = max(1u, width >> mip);
    height = max(1u, height >> mip);
    if (max(width,height) > 32) return;
    float3 sum = 0;
    [loop] for (uint y = 0; y < height; ++y)
        [loop] for (uint x = 0; x < width; ++x)
            sum += image.Load(int3(x,y,mip)).rgb;
    float3 base = sum / (width * height);
    if (!all(isfinite(base)) || any(base < 0) || any(base > 1) || !any(base > 0)) return;
    // Publish only after every check. Zero in word zero means not shaded.
    uint tag = 0x80000000u | (mip << 24) | (width << 16) | (height << 10) | number;
    // Preserve the raster-only tag for the existing diffuse path. The
    // extra RGB is consumed exclusively by an off-screen reflection ray.
    capture.Store4(at, uint4(coat ? (candidate.x | 0x20000000u) : tag, asuint(base)));
}
#else
ByteAddressBuffer source : register(t0);
uint4 identify(uint id, bool wide) {
    if (id >= params.x) return 0;
    uint at = (params.y & 15u) + id * 116;
    uint head = source.Load(at);
    uint number = head >> 22;
    bool tyre = number == 16 || number == 147;
    uint family = head & 7;
    bool paint = wide && (params.y&1024u) && family==2 && paintedPart(number);
    if (!tyre && !paint && (!wide || family != 0 || (!baseLayer(number) && !maskedLayer(number)))) return 0;
    if (family == 3 || (head & (4096 | 2048 | 245760 | 512))) return 0;
    if ((head & 256) && (family == 0 || family == 2) && !(asfloat(source.Load(at + 84)) <= 0)) return 0;
    if (tyre) return uint4(number,0,0,0);
    // Mark as requiring an actual raster match. A paint mask is never RGB.
    if (paint) return uint4(0x10000000u | number,0,0,0);
    if (maskedLayer(number)) {
        if (!(params.y & 64u)) return 0;
        if ((params.y & 512u) && reflectionBase(number))
            return uint4(0x40000000u | number,number,source.Load(at+52) & 0x7ffffffu,source.Load(at+64));
        return uint4(0x40000000u | number,0,0,0);
    }
    if ((source.Load(at + 60) & 0x7ffffffu) != 0) return 0;
    uint base = source.Load(at + 52) & 0x7ffffffu;
    return uint4(0, number, base, source.Load(at + 64));
}

[RootSignature("RootConstants(num32BitConstants=4,b0), UAV(u0), SRV(t0)")]
[numthreads(64,1,1)]
void main(uint id : SV_DispatchThreadID) {
    if ((params.y & 32u) && id < 512) {
        if (id < (MAX_DEPTH - 1) * PATH_BYTES / 16) capture.Store4(PATH + 16*id, 0);
        capture.Store4(metricRow(id), 0);
        capture.Store3(metricRow(id) + 16, 0);
    }
    if (!id) {
        capture.Store4(0, uint4(params.zw, params.x, 0));
        if (params.y & 256u)
            [unroll] for (uint j=0; j<64; j+=16) capture.Store4(LAMP_DATA+j,0);
        if (params.y & 128u) capture.Store4(SKY_DATA,0);
        [unroll] for (uint k = 16; k < MEASUREMENTS; k += 16) capture.Store4(k, 0);
    }
    if (params.y & 16u) {
        if (id < params.x) capture.Store4(MATERIAL_IDS + id*16, identify(id,true));
    } else {
        // Preserve the compact, texture-independent tyre-only path.
        uint i = 4*id;
        if (i >= params.x) return;
        uint packed = identify(i,false).x | (identify(i+1,false).x << 8) |
            (identify(i+2,false).x << 16) | (identify(i+3,false).x << 24);
        capture.Store(MATERIAL_IDS + i, packed);
    }
}
#endif

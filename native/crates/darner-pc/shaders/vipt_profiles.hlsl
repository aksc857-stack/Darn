// SPDX-License-Identifier: GPL-3.0-or-later
// Experimental Native capture. Field layout from VIPT 4d0d78e lamps.hlsl.
// Only an active spot with a pinned 2D file SRV can publish a profile.
#include "vipt_frame.hlsli"
cbuffer Args : register(b0) { uint4 params; };
RWByteAddressBuffer capture : register(u0);
ByteAddressBuffer lights : register(t0);
ByteAddressBuffer indices : register(t1);
Texture2D<float4> pictures[65536] : register(t0, space1);
SamplerState linearWrap : register(s0);
groupshared uint invalid;

bool finite3(float3 v) { return all((asuint(v)&0x7f800000u) != 0x7f800000u); }
float2 halves(uint w) { return float2(f16tof32(w&65535u), f16tof32(w>>16)); }

[RootSignature("RootConstants(num32BitConstants=4,b0), UAV(u0), SRV(t0), SRV(t1), DescriptorTable(SRV(t0,space=1,numDescriptors=65536,flags=DESCRIPTORS_VOLATILE | DATA_VOLATILE)), StaticSampler(s0,filter=FILTER_MIN_MAG_MIP_LINEAR,addressU=TEXTURE_ADDRESS_WRAP,addressV=TEXTURE_ADDRESS_WRAP)")]
[numthreads(16,16,1)]
void main(uint i : SV_GroupID, uint2 xy : SV_GroupThreadID, uint lane : SV_GroupIndex) {
    if (i>=LAMP_COUNT || i>=params.y) return;
    uint dst = profileAt(params.z,i);
    if (!lane) {
        if (!i) capture.Store(LAMP_DATA+60,params.z);
        capture.Store(dst+12,0);
        invalid=0;
    }
    uint bit=i+8;
    if (!(capture.Load(LAMP_DATA+4*(bit>>5)) & (1u<<(bit&31)))) return;
    uint src=params.x+i*512;
    uint flags=lights.Load(src+24), slot=lights.Load(src+48)&0xffffffu;
    if (!slot || flags>>30 != 1 || (flags&0xc60000u) || (lights.Load(src+108)&0x1000000u)) return;
    uint ignored;
    if (!lane && params.w) capture.InterlockedAdd(PROFILE_STATS,1,ignored);
    if (slot>=606782u) return;
    uint index=indices.Load(4*slot);
    if (!index || index>=65536u) return;
    if (!lane && params.w) capture.InterlockedAdd(PROFILE_STATS+4,1,ignored);
    float3 axis=float3(halves(lights.Load(src+20)), f16tof32(flags&65535u));
    float3 side=float3(halves(lights.Load(src+32)), f16tof32(lights.Load(src+36)&65535u));
    if (!finite3(axis) || !finite3(side) || abs(dot(axis,axis)-1)>0.05 ||
        abs(dot(side,side)-1)>0.05 || abs(dot(axis,side))>0.05) return;
    float2 lens=halves(lights.Load(src+40));
    float2 scales=halves(lights.Load(src+112));
    float2 fade=float2(f16tof32(lights.Load(src+52)&65535u),asfloat(lights.Load(src+100)));
    if (!finite3(float3(lens,0)) || !finite3(float3(scales,0)) || !finite3(float3(fade,0)) ||
        any(lens<=0) || any(scales==0)) return;
    float2 projection=0.5*lens.x/lens.y*scales;
    if (!finite3(float3(projection,0))) return;
    Texture2D<float4> picture=pictures[NonUniformResourceIndex(index)];
    uint width,height,levels;
    picture.GetDimensions(0,width,height,levels);
    if (!width || !height || !levels || levels>16) return;
    GroupMemoryBarrierWithGroupSync();
    float3 rgb=picture.SampleLevel(linearWrap,(float2(xy)+0.5)/PROFILE_SIDE,0).rgb;
    if (!finite3(rgb) || any(rgb<0) || any(rgb>1)) InterlockedOr(invalid,1);
    uint3 h=f32tof16(rgb);
    capture.Store2(dst+48+8*lane,uint2(h.x|(h.y<<16),h.z));
    GroupMemoryBarrierWithGroupSync();
    // A UAV barrier separates this entire dispatch from light compaction.
    if (!lane && !invalid) {
        capture.Store4(dst,uint4(asuint(normalize(side)),slot));
        capture.Store4(dst+16,asuint(float4(projection,fade)));
        capture.Store4(dst+32,uint4(lights.Load(src+64)&0xffffffu,capture.Load2(0),0));
        if (params.w) capture.InterlockedAdd(PROFILE_STATS+8,1,ignored);
    }
}

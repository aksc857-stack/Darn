// SPDX-License-Identifier: GPL-3.0-or-later
// Experimental Native capture adapted from VIPT v0.3.4 full_pt/lamps.hlsl.
// Only records selected by the current world light grid are eligible.
#include "vipt_frame.hlsli"

cbuffer Args : register(b0) { uint4 params; };
RWByteAddressBuffer capture : register(u0);

#ifdef LIGHT_MASK
ByteAddressBuffer frameData : register(t0);
Buffer<float4> grid : register(t1);

[RootSignature("RootConstants(num32BitConstants=4,b0), UAV(u0), SRV(t0), DescriptorTable(SRV(t1,numDescriptors=1,flags=DESCRIPTORS_VOLATILE | DATA_VOLATILE))")]
[numthreads(64,1,1)]
void main(uint i : SV_DispatchThreadID) {
    if (params.y && i<512) {
        capture.Store4(CELLS+i*32,0);
        capture.Store4(CELLS+i*32+16,0);
    }
    uint n = min(frameData.Load(params.x + 1772),64u);
    uint cells = 6*n*n*n;
    uint elements;
    grid.GetDimensions(elements);
    if (!cells || elements < 8*cells) return;
    uint bits[8] = {0,0,0,0,0,0,0,0};
    for (uint c=i; c<cells; c+=4096) {
        uint first = asuint(grid[8*c].x);
        bits[0] |= first & 0xffffff00u;
        uint rest = first & 127;
        while (rest) {
            uint j = firstbitlow(rest);
            bits[j+1] |= asuint(grid[8*c+1+j].x);
            rest &= rest-1;
        }
    }
    [unroll] for (uint word=0; word<8; ++word)
        if (bits[word]) capture.InterlockedOr(LAMP_DATA + 4*word, bits[word]);
}
#else
ByteAddressBuffer lamps : register(t0);
ByteAddressBuffer colors : register(t1);
ByteAddressBuffer frameData : register(t2);
cbuffer Camera : register(b1) { float4 viewRows[13]; };

[RootSignature("RootConstants(num32BitConstants=4,b0), UAV(u0), SRV(t0), SRV(t1), SRV(t2), CBV(b1)")]
[numthreads(64,1,1)]
void main(uint i : SV_DispatchThreadID) {
    if (!i) {
#ifdef WEIGHTED_COPY
        capture.Store(LAMP_DATA+36,7u);
#else
        capture.Store(LAMP_DATA+36,(params.w>>20)&3);
#endif
        capture.Store2(LAMP_DATA+40,capture.Load2(0));
        capture.Store3(LAMP_DATA+48,asuint(-viewRows[12].xyz));
    }
    if (i>=LAMP_COUNT || i>=(params.w&255)) return;
    uint bit = i+8;
    if (!(capture.Load(LAMP_DATA + 4*(bit>>5)) & (1u << (bit&31)))) return;
    uint at = i*512 + params.x;
    uint4 pos = lamps.Load4(at);
    uint4 words = lamps.Load4(at+16);
    uint flags = words.z, type = flags >> 30, tint = words.x & 511;
    uint ignored;
    bool measure = (params.w>>31)!=0;
    if (measure) capture.InterlockedAdd(LAMP_STATS+4*type,1,ignored);
    if (tint >= ((params.w>>8)&1023)) return;
    float share = f16tof32((words.x >> 17) & 0x7fe0) * asfloat(frameData.Load(1788+params.z));
    if (!(share>0 && isfinite(share)) || (flags & 0x20000) || (lamps.Load(at+108) & 0x1000000)) return;
    if (measure) capture.InterlockedAdd(LAMP_STATS+16+4*type,1,ignored);
    // A projected profile needs a separate texture lookup. Never
    // replace one with a uniform light or let a lamp cross a room bound.
    if (type == 3) return;
    if (measure) {
        if (flags & 0xc40000u) capture.InterlockedAdd(LAMP_STATS+44,1,ignored);
        if (flags & 0x1000000u) capture.InterlockedAdd(LAMP_STATS+48,1,ignored);
        if (lamps.Load(at+48)&0xffffff) capture.InterlockedAdd(LAMP_STATS+52,1,ignored);
    }
    if (flags & 0xc40000u) return;
    uint beam = lamps.Load(at+48)&0xffffff;
#ifdef WEIGHTED_COPY
    if (beam) {
        uint base = capture.Load(LAMP_DATA+60);
        if (!base || type != 1) return;
        uint where = profileAt(base,i);
        if (capture.Load(where+12) != beam || any(capture.Load2(where+36) != capture.Load2(0))) return;
    }
#else
    if (beam) return;
#endif
    float4 palette = asfloat(colors.Load4(params.y+16*tint));
    float3 rgb = palette.rgb * palette.a * asfloat(lamps.Load(at+88)) * min(share,1000);
    float inv = f16tof32(pos.w & 65535);
    float radius = f16tof32(lamps.Load(at+44)&65535);
    uint limits = lamps.Load(at+60);
    float2 fade = float2(asfloat(lamps.Load(at+56)),f16tof32(limits&65535));
    if (!(inv>0 && radius>0 && isfinite(inv) && isfinite(radius)) ||
        !all(isfinite(asfloat(pos.xyz))) || !all(isfinite(rgb)) || !all(isfinite(fade)) ||
        !all(rgb>=0) || !any(rgb>0)) return;

    float4 shape = 0;
    uint4 spot = 0;
    if (type == 1 || type == 2) {
        float3 axis = float3(f16tof32(words.y & 65535), f16tof32(words.y >> 16), f16tof32(flags & 65535));
        if (!all(isfinite(axis)) || abs(dot(axis,axis)-1)>0.05) return;
        shape.xyz = normalize(axis);
        if (type == 2) {
            float len = f16tof32(lamps.Load(at+44)>>16);
            if (!(len>0 && isfinite(len))) return;
            shape.w = 0.5*len;
        } else {
            spot = uint4(words.w,lamps.Load(at+92),lamps.Load(at+68),lamps.Load(at+64)>>24);
            if (!all(isfinite(f16tof32(spot.xyz & 65535))) || !all(isfinite(f16tof32(spot.xyz>>16)))) return;
        }
    }

    uint count = (flags & 0x1000000u) ? limits >> 24 : 0;
    bool invert = (flags & 0x9000000u) == 0x9000000u;
    if (count > 11 || (!count && invert)) return;
    // Keep cold data indexed by the original grid id even after compaction.
    uint extra = lampBounds(i);
    if (type == 1) capture.Store4(extra,spot);
    [loop] for (uint j=0; j<count; ++j) {
        uint4 plane = lamps.Load4(at+160+j*32);
        if (!all(isfinite(asfloat(plane)))) return;
        capture.Store4(extra+16+j*16,plane);
    }
    uint index;
    capture.InterlockedAdd(LAMP_DATA+32,1,index);
    uint dest = LAMP_DATA + 64 + index * 64;
    capture.Store4(dest,uint4(pos.xyz,asuint(inv)));
    capture.Store4(dest+16,asuint(float4(rgb,radius*radius)));
    capture.Store4(dest+32,uint4(asuint(fade),i,type | (count<<8) | (uint(invert)<<16) | (uint(beam!=0)<<17)));
    capture.Store4(dest+48,asuint(shape));
    if (params.w & (1u<<20)) {
        // Bound by the entire influence sphere, extended along a tube.
        // Clipping and attenuation stay in the exact per-hit evaluation.
        float3 extent = (1.001 * rsqrt(inv) + 0.001) + abs(shape.xyz)*shape.w;
        float3 cell = asfloat(pos.xyz)/CELL_SIZE + 4;
#ifdef WEIGHTED_COPY
        cell += cellShift(-viewRows[12].xyz);
#endif
        int3 lo = int3(floor(clamp(cell-extent/CELL_SIZE,0,8)));
        int3 hi = int3(floor(clamp(cell+extent/CELL_SIZE,-1,7)));
        [loop] for (int z=lo.z; z<=hi.z; ++z)
        [loop] for (int y=lo.y; y<=hi.y; ++y)
        [loop] for (int x=lo.x; x<=hi.x; ++x)
            capture.InterlockedOr(cellAddress(uint3(x,y,z))+4*(index>>5),1u<<(index&31));
    }
    if (measure) capture.InterlockedAdd(LAMP_STATS+32,1,ignored);
}
#endif

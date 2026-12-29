// SPDX-License-Identifier: GPL-3.0-or-later
// Experimental spatial proposals for secondary lamp sampling. See VIPT
// 4d0d78e trace.hlsl (gridAt/direct). No cross-frame light reuse.
#include "vipt_frame.hlsli"
#define WEIGHTED_LAMPS
#include "vipt_weights.hlsli"
cbuffer Args : register(b0) { uint destination, tick, highTick, measure; };
RWByteAddressBuffer capture : register(u0);

struct Bucket {
    uint leader, leaderSlot, chosen, chosenSlot;
    float first, sum, minimum, priority, mass;
};

// The attenuation at the centre only proposes a light. Every reachable
// source has positive mass, even if its cone touches just a corner.
void insert(inout Bucket b, uint i, uint slot, float importance, uint key) {
    if (!b.leader || importance>b.first || (importance==b.first && slot<b.leaderSlot)) {
        uint old=b.leader, who=b.leaderSlot;
        float oldWeight=b.first;
        b.first=importance;
        b.leader=i;
        b.leaderSlot=slot;
        i=old;
        slot=who;
        importance=oldWeight;
    }
    if (!i) return;
    float mass=0.25+0.75*(importance/(1+importance));
    uint hash=lampMix(uint4(slot^key,0,0,0)).x;
    float u=(float(hash>>9)+0.5)*(1.0/8388608.0);
    float priority=-log2(u)/mass;
    b.sum+=mass;
    b.minimum=b.minimum ? min(b.minimum,mass) : mass;
    if (!b.chosen || priority<b.priority || (priority==b.priority && slot<b.chosenSlot)) {
        b.priority=priority;
        b.mass=mass;
        b.chosen=i;
        b.chosenSlot=slot;
    }
}

[RootSignature("RootConstants(num32BitConstants=4,b0), UAV(u0)")]
[numthreads(64,1,1)]
void main(uint index : SV_DispatchThreadID) {
    if (index>=512) return;
    uint dst=destination+GRID_BYTES*index;
    capture.Store4(dst,0);
    uint4 header=capture.Load4(LAMP_DATA+32);
    if (!header.x || header.x>LAMP_COUNT || header.y!=7 || any(header.zw!=uint2(tick,highTick))) return;
    uint3 coord=uint3(index&7,(index>>3)&7,index>>6);
    float3 eye=asfloat(capture.Load3(LAMP_DATA+48));
    if (any((asuint(eye)&0x7f800000u)==0x7f800000u)) return;
    float3 centre=(float3(coord)-3.5-cellShift(eye))*CELL_SIZE;
    int3 world=int3(floor(eye/CELL_SIZE))+int3(coord)-4;
    uint4 h=lampMix(uint4(asuint(world),0x51c93873u)^uint4(173,541,23,1));
    uint key=h.x^h.y^h.z^h.w;
    Bucket groups[4];
    [unroll] for (uint j=0;j<4;++j) groups[j]=(Bucket)0;
    uint n=0;
    [loop] for (uint word=0;word<8;++word) {
        uint bits=capture.Load(cellAddress(coord)+word*4);
        [loop] while(bits) {
            uint i=word*32+firstbitlow(bits);
            bits&=bits-1;
            if (i>=header.x) return;
            uint at=LAMP_DATA+64+i*64;
            float4 pos=asfloat(capture.Load4(at));
            float4 rgb=asfloat(capture.Load4(at+16));
            uint slot=capture.Load(at+40);
            float3 v=pos.xyz-centre;
            float power=dot(rgb.rgb,float3(.2126,.7152,.0722))*rgb.a/(1+dot(v,v));
            if (slot>=LAMP_COUNT || !(power>=0) || (asuint(power)&0x7f800000u)==0x7f800000u) return;
            insert(groups[slot&3],i+1,slot,power,key);
            ++n;
        }
    }
    if (!n) return;
    uint count=0;
    [unroll] for (uint k=0;k<4;++k) {
        Bucket b=groups[k];
        // Reject the whole proposal independently of the winner. Never
        // clamp inverse probabilities, which would bias the estimator.
        if (b.sum>8*b.minimum) return;
        if (b.leader) capture.Store2(dst+16+8*count++,uint2(b.leader-1,asuint(1.0)));
        if (b.chosen) capture.Store2(dst+16+8*count++,uint2(b.chosen-1,asuint(b.sum/b.mass)));
    }
    if (count < n) capture.Store4(dst,uint4(count,n,tick,highTick));
    if (measure) {
        uint ignored;
        capture.InterlockedAdd(GRID_STATS,1,ignored);
        capture.InterlockedAdd(GRID_STATS+4,uint(count<n),ignored);
        capture.InterlockedAdd(GRID_STATS+8,n,ignored);
        capture.InterlockedAdd(GRID_STATS+12,count,ignored);
    }
}

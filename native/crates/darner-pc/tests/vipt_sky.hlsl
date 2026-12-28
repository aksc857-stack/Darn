// SPDX-License-Identifier: GPL-3.0-or-later
// CPU-only: dxc -T cs_6_6 -HV 2021 -E main -O3 -Fc check.ll -Fo check.dxil tests/vipt_sky.hlsl
// Inspect the sole rawBufferStore: its value0 must be a literal i32 0.
// Each set bit identifies one failing check. No shader execution needed.
static const uint SKY_DATA = 256;
#include "../shaders/vipt_sky.hlsli"

RWByteAddressBuffer result : register(u0);
[numthreads(1,1,1)]
void main() {
    uint errors = 0;
    [unroll] for (uint i=0; i<5; i++) {
        float3 v = i==0 ? float3(0,0,1) : i==1 ? float3(1,0,0) :
            i==2 ? float3(0,-1,0) : i==3 ? normalize(float3(-2,3,7)) : normalize(float3(3,-4,1));
        if (dot(v, viptSkyDirection(viptSkyUV(v))) < 0.99999) errors |= 1;
    }
    if (any(abs(viptSkyUV(float3(0,0,1)) - 0.5) > 1e-5)) errors |= 2;
    if (!viptSkyCurrent(uint4(1,4,2,0), uint2(4,2)) ||
        viptSkyCurrent(uint4(1,4,1,0), uint2(4,2)) ||
        viptSkyCurrent(uint4(1,3,2,0), uint2(4,2)) ||
        viptSkyCurrent(uint4(0,4,2,0), uint2(4,2))) errors |= 4;
    uint2 pixel;
    if (!viptSkyPixel(float3(0,0,1), float2(.125,0), uint2(16,10), pixel) ||
        any(pixel != uint2(7,5))) errors |= 8;
    if (viptSkyPixel(float3(0,0,-1),0,uint2(16,10),pixel) ||
        viptSkyPixel(float3(-0.99,0,1),0,uint2(16,10),pixel) ||
        viptSkyPixel(float3(0,0.99,1),0,uint2(16,10),pixel) ||
        viptSkyPixel(float3(0,0,1),0,uint2(2,2),pixel)) errors |= 16;
    if (any(viptSkyRadiance(float3(1,2,-3), 0.5, 6) != float3(3,6,0)) ||
        any(viptSkyRadiance(float3(1,2,3), 0, 6)) ||
        any(viptSkyRadiance(float3(1,2,3), 1, -6))) errors |= 32;
    if (!viptSkyClear(0,0,0) || viptSkyClear(0.001,0,0) ||
        viptSkyClear(0,float3(0,1,0),0) || viptSkyClear(0,0,float4(0,0,0,1))) errors |= 64;
    if (viptSkyFinite(float3(0,asfloat(0x7f800000u),0)) ||
        viptSkyFinite(float3(asfloat(0x7fc00000u),0,1))) errors |= 128;
    if (viptSkyAddress(uint2(0,0)) != SKY_DATA + 16 ||
        viptSkyAddress(uint2(31,31)) + 16 != SKY_DATA + 16400) errors |= 256;
    if (viptSkyPixel(float3(0,0,1),float2(0,asfloat(0x7fc00000u)),uint2(16,10),pixel)) errors |= 512;
    result.Store(0,errors);
}

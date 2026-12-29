// SPDX-License-Identifier: GPL-3.0-or-later
// Experimental beam projection adapted from VIPT 4d0d78e trace.hlsl::beam.
// Coordinates are saturated before the wrapped bilinear sample, as there.
float3 beamTexel(uint src, int2 texel) {
    uint2 p=uint2(texel)&(PROFILE_SIDE-1);
    uint2 bits=snapshot.Load2(src+48+8*(p.x+p.y*PROFILE_SIDE));
    return f16tof32(uint3(bits.x&65535u,bits.x>>16,bits.y));
}

float3 projectedBeam(uint slot, float3 axis, float3 v, float d2) {
    uint base=snapshot.Load(LAMP_DATA+60);
    if (!base || slot>=LAMP_COUNT) return 0;
    uint src=profileAt(base,slot);
    float along=dot(axis,v);
    if (!(along < -1e-5) || !snapshot.Load(src+12) ||
        any(snapshot.Load2(src+36)!=uint2(tick,highTick))) return 0;
    float3 side=asfloat(snapshot.Load3(src));
    float4 lens=asfloat(snapshot.Load4(src+16));
    float2 uv=0.5+lens.xy*float2(dot(cross(axis,side),v),-dot(side,v))/along;
    float fade=lens.z*d2+lens.w;
    if (!viptSkyFinite(float3(uv,fade))) return 0;
    float2 at=saturate(uv)*PROFILE_SIDE-0.5;
    int2 lo=int2(floor(at));
    float2 f=frac(at);
    float3 top=lerp(beamTexel(src,lo),beamTexel(src,lo+int2(1,0)),f.x);
    float3 bottom=lerp(beamTexel(src,lo+int2(0,1)),beamTexel(src,lo+1),f.x);
    float3 rgb=lerp(top,bottom,f.y);
    uint color=snapshot.Load(src+32);
    if (color) rgb=saturate(float3(color&255u,(color>>8)&255u,color>>16)/255.0+1-rgb.y)*rgb.x;
    return lerp(rgb,1.0,saturate(fade));
}

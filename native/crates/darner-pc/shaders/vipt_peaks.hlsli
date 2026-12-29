// SPDX-License-Identifier: GPL-3.0-or-later
// Native current-frame highlight guard. Only isolated outliers may
// change. Never mix RGB, guide distances or samples from another frame.
float peakRatio(float centre, float strongest, float floorValue, uint matches) {
    if (matches<3 || centre<=0) return 1;
    return saturate(max(2.5*strongest,floorValue)/centre);
}

float peakEnergy(float3 c) { return max(c.r,max(c.g,c.b)); }

float mirrorLimit(uint2 id, float4 centre, float4 nr, float z, float3 spec, float3 color) {
    if (nr.w<0.08 || any(id<1) || any(id+1>=size)) return 1;
    float high=0;
    uint accepted=0;
    [unroll] for (int k=0;k<4;++k) {
        int2 at=int2(id)+int2((k&1)==0,(k&1)!=0)*(k<2 ? 1 : -1);
        float4 side=normal[at], ray=mirrorRay[at];
        float3 ds=abs(spec-specular[at].rgb);
        if (ray.w>=0 || abs(ray.w-centre.w)>0.1+0.035*abs(centre.w) ||
            abs(linearDepth(at)-z)>0.015+0.012*z || dot(side.xyz,nr.xyz)<0.985 ||
            abs(side.w-nr.w)>0.04 || any(ds>0.04) || !opaque(at,side.xyz)) continue;
        high=max(high,peakEnergy(spec*ray.rgb));
        ++accepted;
    }
    return peakRatio(peakEnergy(spec*centre.rgb),high,0.12*peakEnergy(max(color,0)),accepted);
}

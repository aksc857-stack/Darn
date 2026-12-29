// SPDX-License-Identifier: GPL-3.0-or-later
// Native: use the same head-on reflectance decode as guides.hlsl. Only
// a verified hit can read raster albedo, including its paint and masks.
float3 decodeF0(float3 encoded) {
    float3 x2 = encoded*encoded;
    return x2*(2-x2);
}

// The direct-light factors already contain N.L/pi. Add only the
// view-dependent single-scatter GGX response at the secondary surface.
// The primary specular guide must not be multiplied a second time.
float3 responseAt(SurfaceHit h, float3 l) {
#ifdef WEIGHTED_LAMPS
    if (h.finish) {
        float3 v=h.toward;
        float3 sum=l+v;
        float nv=saturate(dot(h.geometric,v)), nl=saturate(dot(h.geometric,l));
        if (nv<=0 || nl<=0 || dot(sum,sum)<1e-8) return h.reflectance;
        float3 halfWay=normalize(sum);
        float nh=saturate(dot(h.geometric,halfWay));
        float a=max(h.rough*h.rough,0.0025);
        float d=1-nh*nh+nh*nh*a*a;
        float vis=0.5/max(1e-6,nl*length(float2(nv,a*sqrt(saturate(1-nv*nv))))+
                               nv*length(float2(nl,a*sqrt(saturate(1-nl*nl)))));
        float grazing=1-saturate(dot(halfWay,v));
        float3 fresnel=lerp(h.f0,1.0,grazing*grazing*grazing*grazing*grazing);
        return h.reflectance + fresnel*(vis*a*a/(d*d));
    }
#endif
    return h.reflectance;
}

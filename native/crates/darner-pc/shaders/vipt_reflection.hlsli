// SPDX-License-Identifier: GPL-3.0-or-later
// Experimental Native off-screen reflections. See NOTICE.md and VIPT
// v0.3.4 full_pt/path.hlsl (mirrorSpread, mirrorWay, lead, onward).
// The opaque specular guide already integrates the view-dependent BRDF.
// Never multiply it by a second Fresnel term or infer a vehicle id from it.
struct ReturnLight {
    float distance;
    float3 sun, lamp, sky;
#ifdef PROOF_TRACE
    SurfaceHit hit;
    float3 projection;
    uint material;
    bool outside, hidden, clearSky;
#endif
};

float3 returned(ReturnLight q) { return q.sun + q.lamp + q.sky; }

ReturnLight reflectedHit(float3 o, float3 d) {
    ReturnLight result = (ReturnLight)0;
    NearQuery a, b;
    bool second;
    if (!closest(a,b,o,d,second)) {
        // No guessed distance for a miss. Require two actual sky windows
        // and long, conservative visibility in both current near scenes.
        if (flags&4) {
            result.sky = viptSkyMiss(o,d);
#ifdef PROOF_TRACE
            result.clearSky = any(result.sky>0);
#endif
        }
        return result;
    }
    float t = second ? b.CommittedRayT() : a.CommittedRayT();
    result.distance = t;
    if (!(t > 0.03 && t <= 250)) return result;
    float3 p = o + t*d;
    float z = -dot(back,p);
    float2 ndc = float2(dot(p,right)*scaleX,dot(p,up)*scaleY)/max(z,0.1) - jitter;
    bool outside = z < 0 || (z > 0.1 && any(abs(ndc)>1));
    if (!outside) {
        if (!(flags&4) || z<=0.1) return result;
        float2 uv=ndc*float2(0.5,-0.5)+0.5;
        if (any(uv<=0) || any(uv>=1)) return result;
        uint2 at=uint2(uv*size);
        // Only a distinct opaque foreground can hide a valid endpoint.
        // A screen-lit hit and this path are mutually exclusive.
        if (!opaque(at,normal[at].xyz) || !(linearDepth(at)+0.02+0.012*z < z)) return result;
    }
#ifdef PROOF_TRACE
    result.hidden = !outside;
    result.outside = outside;
    result.projection = float3(ndc,z);
#endif
    // Do not skip an unsupported foreground hit to shade one behind it.
    uint material;
    SurfaceHit h;
    if (second) h = readSurface(b,true,o,d,material,true);
    else h = readSurface(a,false,o,d,material,true);
    if (!material || !(dot(h.geometric,-d) > 0)) return result;
#ifdef PROOF_TRACE
    result.hit = h;
    result.material = material;
#endif
    float3 n = h.geometric;
    float3 origin = p + n*0.012;
    float3 l = asfloat(snapshot.Load3(16));
    float cosine = saturate(dot(n,l));
    if (snapshot.Load(28) == 1 && cosine > 0 && !occluded(origin,l))
        result.sun = responseAt(h,l) * asfloat(snapshot.Load3(32)) * (cosine / 3.14159265);
    // Lamp shadows and room bounds are evaluated at this exact hit.
    result.lamp = directLamp(p,h,false,true).value;
    // One deterministic diffuse sky approximation. The sky helper requires
    // the current sky capture, two clear windows and both long visibility tests.
    if (n.z > -0.999) {
        float3 v = normalize(n + float3(0,0,1));
        result.sky = h.reflectance * viptSkyMiss(origin,v) * (0.5 + 0.5*n.z);
    }
    return result;
}

#ifdef PROOF_TRACE
void mirrorCount(uint k) {
    uint old;
    snapshot.InterlockedAdd(MIRROR_STATS + 4*k,1,old);
}

void measureMirror(uint2 id, ReturnLight q, float3 r, float3 n, float rough, float nv,
    float3 f0, float3 sides, float blend, float3 exposed, float support) {
    uint old;
    mirrorCount(4);
    if (q.hidden) snapshot.InterlockedAdd(GLOSS_STATS,1,old);
    if (rough>=0.4) snapshot.InterlockedAdd(GLOSS_STATS+4,1,old);
    if (q.clearSky) snapshot.InterlockedAdd(GLOSS_STATS+8,1,old);
    if (q.hit.tag & 0x20000000) mirrorCount(5);
    if (any(q.sun > 0)) mirrorCount(6);
    if (any(q.lamp > 0)) mirrorCount(7);
    if (any(q.sky > 0)) mirrorCount(8);
    bool bright = any(f0 >= 0.5);
    if (bright) mirrorCount(9);
    if (rough >= 0.15) mirrorCount(10);
    if (blend > 0 && any(sides > 0)) mirrorCount(11);
    if (((mode>>2)&7)>1) {
        snapshot.InterlockedAdd(COMPARE,1,old);
        if (old < MAX_COMPARE) {
            uint subset = ((q.hit.tag >> 29) & 1u) | (bright ? 2u : 0u) | (rough >= 0.15 ? 4u : 0u);
            subset |= (q.hidden ? 8u : 0u) | (rough>=0.4 ? 16u : 0u) | (q.clearSky ? 32u : 0u);
            snapshot.Store4(compareRow(old),uint4(id.x | (id.y<<16),subset,f32tof16(q.distance),0));
        }
    }
    // Retain the original centre-hit witness contract. The comparison
    // list above covers misses, hidden points and the wider lobe as well.
    if (!q.outside || rough>=0.4 || (q.hit.tag&0x40000000u)) return;
    if (any(id < 2) || any(id+2 >= size)) return;
    // Rotate the example only. Population counts cover all valid rays.
    uint pick = (tick / 60) % 4;
    if ((pick == 1 && !bright) || (pick == 2 && !(q.hit.tag & 0x20000000))) return;
    snapshot.InterlockedCompareExchange(76,0,1,old);
    if (old) return;
    SurfaceHit h = q.hit;
    snapshot.Store(12,asuint(preExposure));
    snapshot.Store4(80,uint4(id,q.material,h.sceneIndex));
    snapshot.Store4(96,uint4(h.instance,h.geometry,h.primitive,h.record));
    snapshot.Store4(112,asuint(float4(q.projection,dot(h.geometric,-r))));
    snapshot.Store4(128,uint4(asuint(h.reflectance),h.tag));
    snapshot.Store4(144,uint4(asuint(returned(q)),0x501u));
    snapshot.Store3(160,asuint(h.geometric));
    uint4 geometry = orderOK.Load4(16);
    snapshot.Store4(176,uint4(h.instanceId,h.contribution,asuint(h.distance),geometry[2+h.sceneIndex]));
    snapshot.Store2(192,size);
    snapshot.Store3(208,orderOK.Load3(0));
    snapshot.Store2(224,geometry.zw);
    snapshot.Store4(PATH,uint4(1,q.material,h.tag,h.sceneIndex));
    snapshot.Store4(PATH+16,asuint(float4(h.reflectance,rough)));
    snapshot.Store4(PATH+32,asuint(float4(f0,nv)));
    snapshot.Store4(PATH+48,asuint(float4(q.sun,support)));
    snapshot.Store4(PATH+64,asuint(float4(q.lamp,0)));
    snapshot.Store4(PATH+80,asuint(float4(q.sky,h.distance)));
    snapshot.Store4(PATH+96,asuint(float4(sides,blend)));
    snapshot.Store4(PATH+112,uint4(asuint(exposed),5));
    snapshot.Store4(PATH+128,uint4(asuint(r),h.record));
    snapshot.Store4(PATH+144,uint4(asuint(n),1));
}
#endif

// Keep the exact centre hit distance. Only the private trace target uses
// the sign to indicate pre-exposed off-screen radiance, never an RR guide.
float4 reflectOutside(uint2 id, float3 o, float3 eye, float3 n, float rough) {
    float3 r = reflect(-eye,n);
    ReturnLight q = reflectedHit(o,r);
    float t = q.distance;
    float4 fallback = float4(shown(o,r,t).rgb,t > 0 ? t : 65504);
#ifdef PROOF_TRACE
    mirrorCount(0);
    if (t > 0) mirrorCount(1);
    if (q.outside) mirrorCount(2);
    if (q.material) mirrorCount(3);
#endif
    float3 centre = returned(q);
    if (!viptSkyFinite(centre) || !any(centre > 0)) return fallback;
    float2 pair = asfloat(snapshot.Load2(200));
    if (!all(isfinite(pair)) || any(pair<=0) || abs(pair.x*pair.y-1)>0.01) return fallback;
    float3 encoded = headOn[id].rgb;
    float3 sq = encoded * encoded;
    float3 f0 = sq*(2-sq);
    float3 response = specular[id].rgb;
    float nv = saturate(dot(n,eye));
    if (!all(isfinite(f0)) || !all(isfinite(response)) || !any(f0>0) ||
        any(f0<0) || any(f0>1) || any(response<0) || !any(response>0) || nv<=0) return fallback;

    // Symmetric samples at the median GGX slope (alpha=roughness^2).
    // No temporal dither. Secondary directions never read the HDR picture.
    float blend = 0.5*smoothstep(0.03,0.20,rough);
    float3 sides = 0;
    [branch] if (blend>0) {
        float3 tangent = cross(n,eye);
        tangent = dot(tangent,tangent)>1e-6 ? normalize(tangent) : cosineSample(n,float2(1,0));
        float3 slope = tangent * (rough*rough);
        [loop] for (int i=-1; i<=1; i+=2) {
            float3 d = reflect(-eye,normalize(n+i*slope));
            if (dot(d,n)>0) sides += returned(reflectedHit(o,d));
        }
    }
    // A broad lobe is useful only where the actual opaque guide reflects.
    float support = (flags&4) ? 1-smoothstep(0.32,any(f0>=0.5) ? 0.58 : 0.48,rough)
                               : 1-smoothstep(0.28,0.4,rough);
    float3 exposed = (centre + blend*sides) * (support*pair.y/(1+2*blend));
    if (!viptSkyFinite(exposed) || !any(exposed>0)) return fallback;
    exposed = min(exposed,65000);
#ifdef PROOF_TRACE
    measureMirror(id,q,r,n,rough,nv,f0,sides,blend,exposed,support);
#endif
    return float4(exposed,t>0 ? -t : -65504);
}

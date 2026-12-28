// SPDX-License-Identifier: GPL-3.0-or-later
// Experimental diffuse continuation. See NOTICE.md and VIPT v0.3.4
// full_pt/trace.hlsl (hash32, rnd2, direct) and path.hlsl (meet, onward, lead).
// The first hit is off screen. This segment never reads the displayed color.
uint mixSeed(uint x) {
    x ^= x >> 16;
    x *= 0x7feb352du;
    x ^= x >> 15;
    x *= 0x846ca68bu;
    return x ^ (x >> 16);
}

// Different dimensions from the first ray's Hilbert sequence. Retain the
// upper 24 bits so rounding a uint to float cannot put us on the horizon.
float2 continuationSample(uint2 pixel) {
    uint a = mixSeed((pixel.y * size.x + pixel.x) ^ 0x4f1bbcdcu);
    uint b = mixSeed(a ^ 0x5bd1e995u);
    uint2 v = uint2(a,b) + (tick & 4095u) * uint2(3242174889u,2447445414u);
    return float2(v >> 8) * (1.0 / 16777216.0);
}

struct Continuation {
    float3 radiance;
#ifdef PROOF_TRACE
    SurfaceHit surface2;
    uint material;
    float3 direction, position, projection;
    float3 reflected;
    float cosine;
    bool outside;
#endif
};

#ifdef PROOF_TRACE
void countPath(uint index) {
    uint unused;
    snapshot.InterlockedAdd(PATH_COUNTS + index * 4, 1, unused);
}
#endif

Continuation continueDiffuse(uint2 pixel, float3 p, SurfaceHit first, float3 light, float3 energy) {
    Continuation result = (Continuation)0;
    float3 d = cosineSample(first.geometric, continuationSample(pixel));
    if (!(dot(d, first.geometric) > 0)) return result;
    float3 o = p + 0.012 * first.geometric;
#ifdef PROOF_TRACE
    countPath(0);
#endif
    // Compare both scenes before accepting a material. An unsupported
    // nearer surface must still hide a supported one behind it.
    NearQuery a, b;
    bool second;
    if (!closest(a,b,o,d,second)) return result;
#ifdef PROOF_TRACE
    countPath(1);
#endif
    uint material;
    SurfaceHit hit;
    if (second) hit = readSurface(b,true,o,d,material);
    else hit = readSurface(a,false,o,d,material);
    if (!material) return result;
#ifdef PROOF_TRACE
    countPath(2);
#endif
    if (!(hit.distance > 0.03 && hit.distance <= 250 && dot(hit.geometric,-d) > 0)) return result;
    if (hit.sceneIndex == first.sceneIndex && hit.instance == first.instance &&
        hit.geometry == first.geometry && hit.primitive == first.primitive) return result;
#ifdef PROOF_TRACE
    countPath(3);
#endif
    float c = dot(hit.geometric, light);
    if (!(c > 0)) return result;
#ifdef PROOF_TRACE
    countPath(4);
#endif
    float3 q = o + hit.distance*d;
    if (occluded(q + 0.012 * hit.geometric, light)) return result;

    // Sampling the hemisphere at the first hit with pdf cos(theta)/pi
    // cancels that cosine and the Lambertian 1/pi. The final hit still
    // evaluates direct sun. Both reflectances enter exactly once.
    float3 reflected = hit.reflectance * energy * (c / 3.14159265);
    float3 radiance = first.reflectance * reflected;
    if (!all(isfinite(radiance)) || !any(radiance > 0)) return result;
    result.radiance = radiance;
#ifdef PROOF_TRACE
    float z = -dot(back,q);
    float2 ndc = float2(dot(q,right)*scaleX, dot(q,up)*scaleY) / max(z,0.1) - jitter;
    result.outside = z < 0 || (z > 0.1 && any(abs(ndc) > 1));
    result.surface2 = hit;
    result.material = material;
    result.direction = d;
    result.position = q;
    result.projection = float3(ndc,z);
    result.reflected = reflected;
    result.cosine = c;
    countPath(5);
    if (result.outside) countPath(6);
    countPath(10 + hit.sceneIndex);
    countPath(material == 16 ? 12 : material == 147 ? 13 : material == 36 ? 14 : 15);
#endif
    return result;
}

#ifdef PROOF_TRACE
// Append a second, independently checkable hit to a selected control.
// The original header still describes the first hit and its sun alone.
void savePath(Continuation b, float3 p, SurfaceHit first, bool direct) {
    SurfaceHit h = b.surface2;
    snapshot.Store(156, 2);
    snapshot.Store4(PATH, uint4(2,b.material,h.sceneIndex,h.tag));
    snapshot.Store4(PATH+16, uint4(h.instance,h.instanceId,h.contribution,h.record));
    snapshot.Store4(PATH+32, uint4(h.geometry,h.primitive,asuint(h.distance),asuint(b.cosine)));
    snapshot.Store4(PATH+48, asuint(float4(h.geometric,b.projection.z)));
    snapshot.Store4(PATH+64, asuint(float4(h.reflectance,dot(first.geometric,b.direction))));
    snapshot.Store4(PATH+80, asuint(float4(b.direction,dot(h.geometric,-b.direction))));
    snapshot.Store4(PATH+96, uint4(asuint(b.radiance),direct));
    snapshot.Store4(PATH+112, asuint(float4(p,b.projection.x)));
    snapshot.Store4(PATH+128, asuint(float4(b.position,b.projection.y)));
    snapshot.Store4(PATH+144, uint4(asuint(b.reflected),1));
}
#endif

// SPDX-License-Identifier: GPL-3.0-or-later
// Experimental near hit and world-space triangle normal. Source in NOTICE.md.
struct SurfaceHit {
    float distance;
    uint sceneIndex, instance, instanceId, geometry, primitive, contribution, record;
    float3 geometric;
};

typedef RayQuery<RAY_FLAG_CULL_BACK_FACING_TRIANGLES | RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> NearQuery;

// Only the nearer of the two intersections can use a material. Check the
// record first, before accessing the instance and triangle buffers.
SurfaceHit readSurface(inout NearQuery q, bool second, float3 origin, float3 direction, out uint material) {
    SurfaceHit h = (SurfaceHit)0;
    material = 0;
    h.distance = q.CommittedRayT();
    h.sceneIndex = second ? 1 : 0;
    h.geometry = q.CommittedGeometryIndex();
    h.contribution = q.CommittedInstanceContributionToHitGroupIndex() & 0xffffffu;
    h.record = h.contribution + h.geometry;
    if (h.record >= records) return h;
    uint four = snapshot.Load(MATERIAL_IDS + (h.record & ~3u));
    material = (four >> (8*(h.record & 3u))) & 255u;
    if (material == 0) return h;
    h.instance = q.CommittedInstanceIndex();
    h.primitive = q.CommittedPrimitiveIndex();
#ifdef PROOF_TRACE
    h.instanceId = q.CommittedInstanceID();
#endif
    uint4 geometry = orderOK.Load4(16);
    uint2 places = geometry.xy, instances = geometry.zw;
    if (h.instance >= instances[h.sceneIndex]) return h;
    if (places[h.sceneIndex] >= poolBytes || instances[h.sceneIndex] > (poolBytes-places[h.sceneIndex])/4) return h;
    uint off = triangles.Load(places[h.sceneIndex] + 4*h.instance);
    if (off == 0 || off >= poolBytes || poolBytes-off < 12 || (off & 3)) return h;
    uint count = triangles.Load(off);
    if (h.geometry >= count || count > (poolBytes-off-8)/4) return h;
    uint2 span = triangles.Load2(off + 4*(1+h.geometry));
    if (span.y <= span.x || h.primitive >= span.y-span.x) return h;
    uint start = off + 4*(count+2);
    if (span.y > (poolBytes-start)/36) return h;
    uint at = start + 36*(span.x+h.primitive);
    float3 a = asfloat(triangles.Load3(at)), b = asfloat(triangles.Load3(at+12)), c = asfloat(triangles.Load3(at+24));
    float3x4 world = q.CommittedObjectToWorld3x4();
    float2 bary = q.CommittedTriangleBarycentrics();
    float3 p = mul(world,float4(a+(b-a)*bary.x+(c-a)*bary.y,1));
    float3 n = cross(mul((float3x3)world,b-a),mul((float3x3)world,c-a));
    float len = length(n);
    // Reject a moved/reused geometry even if the numeric indices still fit.
    if (!(len>1e-12 && isfinite(len) && distance(p,origin+direction*h.distance)<0.02)) return h;
    h.geometric = (dot(n,direction) > 0 ? -n : n) / len;
    return h;
}

// Conservative visibility: solid occluders, even on alpha-tested geometry.
// The ground can sit above the picture. Only cull its back faces in scene 0.
bool occluded(float3 origin, float3 direction) {
    RayDesc shadow = {origin, 0.004, direction, 2000.0};
    RayQuery<RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> query;
    query.TraceRayInline(scene, RAY_FLAG_CULL_BACK_FACING_TRIANGLES, 218u, shadow);
    while (query.Proceed()) {}
    if (query.CommittedStatus() != COMMITTED_NOTHING) return true;
    query.TraceRayInline(scene1, RAY_FLAG_NONE, 218u, shadow);
    while (query.Proceed()) {}
    return query.CommittedStatus() != COMMITTED_NOTHING;
}

float4 secondaryLight(uint2 pixel, float3 o, float3 d) {
    RayDesc ray = {o, 0.003, d, 250};
    NearQuery a, b;
    b.TraceRayInline(scene1, RAY_FLAG_NONE, 218u, ray);
    while (b.Proceed()) {}
    bool second = b.CommittedStatus() == COMMITTED_TRIANGLE_HIT;
    if (second) ray.TMax = b.CommittedRayT();
    a.TraceRayInline(scene, RAY_FLAG_NONE, 218u, ray);
    while (a.Proceed()) {}
    if (a.CommittedStatus() == COMMITTED_TRIANGLE_HIT) second = false;
    else if (!second) return 0;
    float t = second ? b.CommittedRayT() : a.CommittedRayT();
    if (t <= 0.03) return 0;
    float3 p = o + t*d;
    float z = -dot(back,p);
    float2 ndc = float2(dot(p,right)*scaleX, dot(p,up)*scaleY) / max(z,0.1) - jitter;
    if (z > 0.1 && all(abs(ndc) <= 1)) return shownAt(d,t,ndc,z);
    if (!(z < 0 || (z > 0.1 && any(abs(ndc) > 1)))) return 0;

#ifdef PROOF_TRACE
    uint previous;
    snapshot.InterlockedAdd(220,1,previous);
#endif
    uint material;
    SurfaceHit hit;
    if (second) hit = readSurface(b,true,o,d,material);
    else hit = readSurface(a,false,o,d,material);
    if (material != 16 && material != 147) return 0;
#ifdef PROOF_TRACE
    snapshot.InterlockedAdd(56,1,previous);
#endif
    float3 l = asfloat(snapshot.Load3(16));
    float cosine = dot(hit.geometric,l);
    if (!(cosine > 0)) return 0;
#ifdef PROOF_TRACE
    snapshot.InterlockedAdd(60,1,previous);
#endif
    if (occluded(p + 0.012 * hit.geometric, l)) return 0;

    // full_pt/colour.hlsli painted(): the measured hit must actually name a
    // tyre. Its diffuse response is independent of paint and texture data.
    float3 reflectance = 0.05;
    float3 outgoing = reflectance * asfloat(snapshot.Load3(32)) * (cosine / 3.14159265);
    if (!all(isfinite(outgoing)) || !any(outgoing > 0)) return 0;
#ifdef PROOF_TRACE
    {
        snapshot.InterlockedAdd(64,1,previous);
        // Prefer a hit in front of the camera but outside the frustum, with
        // a complete 5x5 resolve neighbourhood for the control measurement.
        if (z > 0.1 && all(pixel >= 2) && all(pixel+2 < size)) {
            snapshot.InterlockedCompareExchange(76,0,1,previous);
            if (!previous) {
                snapshot.Store(12,asuint(preExposure));
                snapshot.Store4(80,uint4(pixel,material,hit.sceneIndex));
                snapshot.Store4(96,uint4(hit.instance,hit.geometry,hit.primitive,hit.record));
                snapshot.Store4(112,uint4(asuint(ndc),asuint(z),asuint(cosine)));
                snapshot.Store3(128,asuint(reflectance));
                snapshot.Store3(144,asuint(outgoing));
                snapshot.Store3(160,asuint(hit.geometric));
                uint4 geometry = orderOK.Load4(16);
                snapshot.Store4(176,uint4(hit.instanceId,hit.contribution,asuint(hit.distance),geometry[2+hit.sceneIndex]));
                snapshot.Store2(192,size);
                snapshot.Store3(208,orderOK.Load3(0));
                snapshot.Store2(224,geometry.zw);
            }
        }
    }
#endif
    return float4(min(outgoing,65000),-1);
}

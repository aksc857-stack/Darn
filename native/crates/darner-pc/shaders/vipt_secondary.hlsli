// SPDX-License-Identifier: GPL-3.0-or-later
// Experimental near hit and world-space triangle normal. Source in NOTICE.md.
struct SurfaceHit {
    float distance;
    uint sceneIndex, instance, instanceId, geometry, primitive, contribution, record;
    float3 geometric, reflectance;
    uint tag;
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
    uint id;
    if (mode & 2u) {
        uint4 row = snapshot.Load4(MATERIAL_IDS + h.record*16);
        id = row.x & 1023;
        if ((row.x & 0x80000000u) && baseLayer(id)) {
            h.reflectance = asfloat(row.yzw);
            if (!all(isfinite(h.reflectance)) || any(h.reflectance < 0) ||
                any(h.reflectance > 1) || !any(h.reflectance > 0)) return h;
            h.tag = row.x;
        }
    } else {
        uint four = snapshot.Load(MATERIAL_IDS + (h.record & ~3u));
        id = (four >> (8*(h.record & 3u))) & 255u;
    }
    // full_pt/colour.hlsli::painted has a separate constant response
    // for tyres. No other material can borrow it.
    if (id == 16 || id == 147) h.reflectance = 0.05;
    else if (!h.tag) return h;
    material = id;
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

// Match the exact same nearest surface for both diffuse segments.
// Defer geometry and material reads until the screen test on the first.
bool closest(inout NearQuery a, inout NearQuery b, float3 o, float3 d, out bool second) {
    RayDesc ray = {o, 0.003, d, 250};
    b.TraceRayInline(scene1, RAY_FLAG_NONE, 218u, ray);
    while (b.Proceed()) {}
    second = b.CommittedStatus() == COMMITTED_TRIANGLE_HIT;
    if (second) ray.TMax = b.CommittedRayT();
    a.TraceRayInline(scene, RAY_FLAG_NONE, 218u, ray);
    while (a.Proceed()) {}
    if (a.CommittedStatus() == COMMITTED_TRIANGLE_HIT) second = false;
    else if (!second) return false;
    return true;
}

#include "vipt_bounce.hlsli"

float4 secondaryLight(uint2 pixel, float3 o, float3 d) {
    NearQuery a, b;
    bool second;
    if (!closest(a,b,o,d,second)) return 0;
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
    // Only the off-screen sun starts in world radiance. The DLSS
    // pre-exposure parameter is not the game's current exposure.
    float2 pair = asfloat(snapshot.Load2(200));
    if (!all(isfinite(pair)) || any(pair <= 0) || abs(pair.x*pair.y - 1) > 0.01) return 0;
    uint material;
    SurfaceHit hit;
    if (second) hit = readSurface(b,true,o,d,material);
    else hit = readSurface(a,false,o,d,material);
    if (!material) return 0;
#ifdef PROOF_TRACE
    uint bin = metricRow(material);
    snapshot.InterlockedAdd(bin,1,previous);
    if (any(hit.geometric != 0)) snapshot.InterlockedAdd(bin+4,1,previous);
    snapshot.InterlockedAdd(56,1,previous);
#endif
    if (!any(hit.geometric != 0)) return 0;
    float3 l = asfloat(snapshot.Load3(16));
    float3 energy = asfloat(snapshot.Load3(32));
    float cosine = dot(hit.geometric,l);
    bool direct = false;
    if (cosine > 0) {
#ifdef PROOF_TRACE
        snapshot.InterlockedAdd(bin+8,1,previous);
        snapshot.InterlockedAdd(60,1,previous);
#endif
        direct = !occluded(p + 0.012 * hit.geometric, l);
    }
    float3 reflectance = hit.reflectance;
    float3 outgoing = direct ? reflectance * energy * (cosine / 3.14159265) : 0;
    // Bit 0 selects controls, bit 1 the material table. The remaining
    // bits count additional surfaces after the first validated hit.
    uint steps = (mode & 2u) ? min(mode >> 2, MAX_DEPTH - 1) : 0;
    Continuation path = (Continuation)0;
    path.radiance = outgoing;
    [branch] if (steps)
        path = continueDiffuse(pixel,p,hit,material,l,energy,outgoing,steps,false);
    float3 exposed = path.radiance * pair.y;
    if (!all(isfinite(exposed)) || !any(exposed > 0)) return 0;
#ifdef PROOF_TRACE
    {
        if (direct) {
            snapshot.InterlockedAdd(bin+12,1,previous);
            snapshot.InterlockedAdd(bin+16+4*hit.sceneIndex,1,previous);
            snapshot.InterlockedAdd(64,1,previous);
        }
        // Compare the same camera sample at depth one, two and the
        // requested depth. A shadow at hit two may still have lit hits later.
        if (steps > 1 && any(path.radiance > outgoing)) {
            snapshot.InterlockedAdd(COMPARE,1,previous);
            if (previous < MAX_COMPARE) {
                uint xy = pixel.x | (pixel.y << 16);
                uint3 terms = packedRGB(min(outgoing * pair.y,65000),min(path.twoHits * pair.y,65000));
                snapshot.Store4(compareRow(records,previous),uint4(xy,terms));
            }
        }
        uint pick = (tick / 240) % 3;
        bool selectHit = steps ? path.selectHit : (!(mode & 2u) ||
            (pick == 0 ? material == 98 : pick == 1 ? material == 36 : hit.tag == 0));
        bool projected = z > 0.1 || (steps && z < 0);
        if (selectHit && projected && all(pixel >= 2) && all(pixel+2 < size)) {
            snapshot.InterlockedCompareExchange(76,0,1,previous);
            if (!previous) {
                if (steps) {
                    Continuation saved = continueDiffuse(pixel,p,hit,material,l,energy,outgoing,steps,true);
                    // The reported terms must match the path that was actually used.
                    if (saved.reached == path.reached && all(asuint(saved.radiance) == asuint(path.radiance)))
                        snapshot.Store(156,saved.reached);
                }
                snapshot.Store(12,asuint(preExposure));
                snapshot.Store4(80,uint4(pixel,material,hit.sceneIndex));
                snapshot.Store4(96,uint4(hit.instance,hit.geometry,hit.primitive,hit.record));
                snapshot.Store4(112,uint4(asuint(ndc),asuint(z),asuint(cosine)));
                snapshot.Store4(128,uint4(asuint(reflectance),hit.tag));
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
    return float4(min(exposed,65000),-1);
}

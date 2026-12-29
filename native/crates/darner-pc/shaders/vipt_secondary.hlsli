// SPDX-License-Identifier: GPL-3.0-or-later
// Experimental near hit and world-space triangle normal. Source in NOTICE.md.
struct SurfaceHit {
    float distance;
    uint sceneIndex, instance, instanceId, geometry, primitive, contribution, record;
    float3 geometric, reflectance;
    uint tag;
#ifdef WEIGHTED_LAMPS
    float3 f0, toward;
    float rough;
    bool finish;
#endif
#ifdef PROOF_TRACE
    uint texel;
#endif
};

#include "vipt_finish.hlsli"

typedef RayQuery<RAY_FLAG_CULL_BACK_FACING_TRIANGLES | RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> NearQuery;

// Use the current raster's fully shaded material color (never its light).
// The pixel's opaque point must land on the actual triangle in both plane
// distance and barycentrics. Reject overlays, disocclusion and silhouettes.
bool resolvedAlbedo(float3 p, float3 a, float3 u, float3 v, float3 n, out float3 rho, out uint texel) {
    rho = 0;
    texel = 0;
    float z = -dot(back,p);
    if (!(z > 0.1)) return false;
    float2 ndc = float2(dot(p,right)*scaleX,dot(p,up)*scaleY)/z - jitter;
    float2 uv = ndc * float2(0.5,-0.5) + 0.5;
    // A neighbouring edge texel is eligible only on this same triangle,
    // with an even tighter distance check than a normal raster match.
    bool outside = !all(uv > 0) || !all(uv < 1);
    if (outside && (!(flags&8) || any(abs(ndc)>1+2.0/size))) return false;
    uint2 at = uint2(clamp(uv*size,0,float2(size)-1));
    if (any(at >= size)) return false;
    float3 face = normal[at].xyz;
    if (!opaque(at,face) || !(dot(face,n) > 0.9)) return false;
    float3 samplePoint = viewRay(at) * linearDepth(at);
    float3 diff = samplePoint - a;
    if (!(abs(dot(diff,n)) < 0.02 && distance(samplePoint,p) < (outside ? 0.08 : 0.25))) return false;
    float area = dot(cross(u,v),n);
    float2 bc = float2(dot(cross(diff,v),n),dot(cross(u,diff),n)) / area;
    if (!all(bc >= 0) || !(bc.x + bc.y <= 1)) return false;
    rho = albedo[at].rgb;
    texel = at.x | (at.y << 16);
    return all(rho >= 0) && all(rho <= 1) && any(rho > 0);
}

// Only the nearer of the two intersections can use a material. Check the
// record first, before accessing the instance and triangle buffers.
SurfaceHit readSurface(inout NearQuery q, bool second, float3 origin, float3 direction, out uint material, bool mirror = false) {
    SurfaceHit h = (SurfaceHit)0;
    material = 0;
    h.distance = q.CommittedRayT();
    h.sceneIndex = second ? 1 : 0;
    h.geometry = q.CommittedGeometryIndex();
    h.contribution = q.CommittedInstanceContributionToHitGroupIndex() & 0xffffffu;
    h.record = h.contribution + h.geometry;
    if (h.record >= records) return h;
    uint id;
    bool resolved = false;
    bool useFinish = false;
#ifdef WEIGHTED_LAMPS
    useFinish = (flags&8) && (mode>>5)==5;
#endif
    if (mode & 2u) {
        uint4 row = snapshot.Load4(MATERIAL_IDS + h.record*16);
        id = row.x & 1023;
        bool baseReady = row.x == (0x60000000u | id) && reflectionBase(id);
        resolved = (mode >> 5) && (baseReady || row.x == (0x40000000u | id)) && maskedLayer(id);
        if (useFinish && row.x==(0x10000000u|id) && paintedPart(id)) resolved=true;
        if (mirror && resolved && !baseReady && !useFinish) return h;
        if (mirror && resolved && baseReady) {
            h.reflectance = asfloat(row.yzw);
            if (!all(isfinite(h.reflectance)) || any(h.reflectance < 0) ||
                any(h.reflectance > 1) || !any(h.reflectance > 0)) return h;
            h.tag = 0x20000000u | id;
            resolved = false;
        }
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
    else if (!h.tag && !resolved) return h;
    if (!resolved) material = id;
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
    if (resolved || (useFinish && h.tag)) {
        uint texel;
        float3 rho;
        if (resolvedAlbedo(p,mul(world,float4(a,1)),mul((float3x3)world,b-a),
            mul((float3x3)world,c-a),h.geometric,rho,texel)) {
#ifdef WEIGHTED_LAMPS
            if (useFinish) {
                uint2 raster=uint2(texel&65535,texel>>16);
                float3 encoded=headOn[raster].rgb;
                float rough=normal[raster].w;
                if (!all(isfinite(encoded)) || !all(encoded>=0) || any(encoded>1) ||
                    !(rough>=0 && rough<=1)) return h;
                h.finish=true;
                h.f0=decodeF0(encoded);
                h.rough=rough;
                h.toward=-direction;
#ifdef PROOF_TRACE
                uint ignored;
                snapshot.InterlockedAdd(FINISH_STATS,1,ignored);
                if (any(h.f0>=0.5)) snapshot.InterlockedAdd(FINISH_STATS+4,1,ignored);
                if (paintedPart(id)) snapshot.InterlockedAdd(FINISH_STATS+8,1,ignored);
                if (maskedLayer(id)) snapshot.InterlockedAdd(FINISH_STATS+12,1,ignored);
                snapshot.InterlockedAdd(FINISH_STATS+(rough<0.4 ? 24 : 28),1,ignored);
#endif
            }
#endif
            h.reflectance=rho;
            material = id;
            h.tag = 0x40000000u | id;
#ifdef PROOF_TRACE
            h.texel = texel;
#endif
        }
    }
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

#include "vipt_sky.hlsli"
#include "vipt_lamps.hlsli"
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
    float3 outgoing = direct ? responseAt(hit,l) * energy * (cosine / 3.14159265) : 0;
    // Bit 0 controls, bit 1 opaque, bits 2..4 extra hits, bits 5..7 GI stage.
    uint steps = (mode & 2u) ? ((mode >> 2) & 7u) : 0;
    // Only the first off-screen hit or its continuation can use a
    // lamp. Screen hits already contain the title's illumination.
    uint stage = mode >> 5;
    LocalLight lamp = (LocalLight)0;
    [branch] if (stage >= 3) lamp = directLamp(p,hit,false,false);
    bool seekLamp = stage >= 4 && !any(lamp.value > 0);
    Continuation path = (Continuation)0;
    path.radiance = outgoing;
    [branch] if (steps)
        path = continueDiffuse(pixel,p,hit,material,l,energy,outgoing,steps,seekLamp,false);
    if (stage >= 3) {
#ifdef PROOF_TRACE
        // In retry mode compare against the original one-shadow result.
        // A visible winner must be identical in both resolves.
        path.baseline = path.radiance;
#ifdef WEIGHTED_LAMPS
        // At stage five the control adds the dominant term below. Do
        // not fold the entire estimate into the prefix a second time.
        path.selectHit = false;
        if (stage == 4) path.baseline += lamp.value;
#else
        if (stage == 4) {
            path.baseline += lamp.value;
            path.selectHit = any(path.secondLight > 0);
        } else {
            if (lamp.retryMode && !lamp.recovered) path.baseline += lamp.value;
            path.selectHit = (!lamp.retryMode || lamp.recovered) && any(lamp.value > 0);
        }
#endif
        if (any(lamp.value > 0)) snapshot.InterlockedAdd(LAMP_STATS+40,1,previous);
#endif
        path.radiance += lamp.value;
        if (stage >= 4) path.radiance += path.secondLight;
    }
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
        bool gi = (mode >> 5) != 0;
        float3 one = gi ? path.baseline : outgoing;
        float3 two = gi ? path.baseline : path.twoHits;
#ifdef WEIGHTED_LAMPS
        // Compare only rough, non-mirror receivers with an unblocked
        // winner. Thus the original visible mode would have stopped at
        // exactly this lamp, with the same continuation and screen terms.
        // The extra readback is exclusive to weighted witnesses. Cache
        // reflected local radiance before exposure, never screen lighting.
        if (stage == 5 && any(lamp.value>0)) {
            uint tail = orderOK.Load(44);
            if (tail) {
                uint countAt = PATH + 3*PATH_BYTES + 160;
                snapshot.InterlockedAdd(countAt,1,previous);
                if (previous < 2048) {
                    float3 eye = asfloat(orderOK.Load3(32));
                    if (!previous) snapshot.Store3(countAt+4,asuint(eye));
                    uint dst = tail + previous*80;
                    snapshot.Store4(dst,uint4(asuint(p+eye),hit.tag));
                    snapshot.Store4(dst+16,uint4(asuint(hit.geometric),hit.sceneIndex));
                    snapshot.Store4(dst+32,uint4(hit.instanceId,hit.geometry,hit.primitive,hit.record));
                    snapshot.Store4(dst+48,lamp.signature);
                    snapshot.Store4(dst+64,uint4(asuint(lamp.value),1));
                }
            }
        }
        bool beam = any(lamp.value>lamp.withoutBeam);
        if (stage == 5 && steps > 1 && normal[pixel].w >= ((flags&4) ? 0.58 : 0.4) &&
            (beam || (any(lamp.dominant>0) && any(lamp.value>lamp.dominant)))) {
            snapshot.InterlockedAdd(COMPARE,1,previous);
            if (previous < MAX_COMPARE) {
                uint xy = pixel.x | (pixel.y << 16) | (beam ? PROFILE_ROW : WEIGHT_ROW);
                float3 base = min((path.baseline + (beam ? lamp.withoutBeam : lamp.dominant)) * pair.y,65000);
                snapshot.Store4(compareRow(previous),uint4(xy,packedRGB(base,base)));
            }
        }
#endif
        if (stage != 5 && steps > 1 && any(path.radiance > one)) {
            snapshot.InterlockedAdd(COMPARE,1,previous);
            if (previous < MAX_COMPARE) {
                uint xy = pixel.x | (pixel.y << 16);
                uint3 terms = packedRGB(min(one * pair.y,65000),min(two * pair.y,65000));
                snapshot.Store4(compareRow(previous),uint4(xy,terms));
            }
        }
        uint pick = (tick / 240) % 3;
        bool selectHit = steps ? path.selectHit : (!(mode & 2u) ||
            (pick == 0 ? material == 98 : pick == 1 ? material == 36 : hit.tag == 0));
        bool projected = z > 0.1 || (steps && z < 0);
        if (stage != 5 && selectHit && projected && all(pixel >= 2) && all(pixel+2 < size)) {
            snapshot.InterlockedCompareExchange(76,0,1,previous);
            if (!previous) {
                if ((mode >> 5) == 3) {
                    recordGI(1,material,hit.tag,lamp.number,hit.reflectance,hit.sceneIndex,1,
                        lamp.factor,lamp.source,p,lamp.distance,hit.geometric,hit.record,lamp.direction);
                    snapshot.Store(PATH+60,uint(lamp.recovered));
                    snapshot.Store(156,0x301);
                    snapshot.Store4(PATH+96,uint4(asuint(path.baseline),direct));
                    snapshot.Store4(PATH+112,uint4(asuint(path.radiance),3));
                } else if (steps) {
                    Continuation saved = continueDiffuse(pixel,p,hit,material,l,energy,outgoing,steps,seekLamp,true);
                    if (stage == 4) saved.radiance += saved.secondLight;
                    // The reported terms must match the path that was actually used.
                    if (saved.reached == path.reached && all(asuint(saved.radiance) == asuint(path.radiance)))
                    {
                        snapshot.Store(156,saved.reached | ((mode >> 5) << 8));
                        if (gi) {
                            snapshot.Store4(PATH+96,uint4(asuint(path.baseline),direct));
                            snapshot.Store4(PATH+112,uint4(asuint(path.radiance),mode >> 5));
                        }
                    }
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

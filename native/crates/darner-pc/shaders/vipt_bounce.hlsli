// SPDX-License-Identifier: GPL-3.0-or-later
// Experimental diffuse continuation. See NOTICE.md and VIPT v0.3.4
// full_pt/trace.hlsl (hash32, rnd2, direct) and path.hlsl (meet, onward, lead).
// The first hit is off screen. Subsequent hits never read the displayed color.
uint mixSeed(uint x) {
    x ^= x >> 16;
    x *= 0x7feb352du;
    x ^= x >> 15;
    x *= 0x846ca68bu;
    return x ^ (x >> 16);
}

// Different dimensions from the first ray's Hilbert sequence. Retain the
// upper 24 bits so rounding a uint to float cannot put us on the horizon.
float2 continuationSample(uint2 pixel, uint step) {
    // Preserve the second hit exactly. Scramble later dimensions by
    // both segment and frame, including when a path revisits a surface.
    uint salt = step == 0 ? 0 : mixSeed(tick ^ (step * 0x9e3779b9u));
    uint a = mixSeed((pixel.y * size.x + pixel.x) ^ 0x4f1bbcdcu ^ salt);
    uint b = mixSeed(a ^ 0x5bd1e995u);
    uint2 v = uint2(a,b) + (tick & 4095u) * uint2(3242174889u,2447445414u);
    return float2(v >> 8) * (1.0 / 16777216.0);
}

struct Continuation {
    float3 radiance;
    float3 secondLight;
#ifdef PROOF_TRACE
    float3 twoHits;
    float3 baseline;
    bool selectHit;
    uint reached;
#endif
};

#ifdef PROOF_TRACE
void countPath(uint at, uint index) {
    uint unused;
    snapshot.InterlockedAdd(at + 192 + index * 4, 1, unused);
}

// GI controls retain one actual lighting event and its throughput.
// Words 24..31 are filled by the caller with the full matched pair.
void recordGI(uint bounce, uint material, uint tag, uint texel, float3 rho, uint sceneId,
    float3 through, float factor, float3 source, float3 p, float t, float3 n, uint record, float3 toLight) {
    snapshot.Store4(PATH,uint4(bounce,material,tag,texel));
    snapshot.Store4(PATH+16,uint4(asuint(rho),sceneId));
    snapshot.Store4(PATH+32,asuint(float4(through,factor)));
    snapshot.Store3(PATH+48,asuint(source));
    snapshot.Store3(PATH+64,asuint(through*rho*source*factor));
    snapshot.Store4(PATH+80,asuint(float4(p,t)));
    snapshot.Store4(PATH+128,uint4(asuint(n),record));
    snapshot.Store4(PATH+144,uint4(asuint(toLight),1));
}

// Only the selected pixel replays its deterministic path to record the
// individual terms. No per-pixel array of hits in either shader.
void saveSegment(uint at, uint depth, SurfaceHit h, uint material, float3 p,
    float3 n, float3 d, float3 q, float3 projection, float cosine,
    float3 reflected, float3 term, float3 prior, bool lit) {
    snapshot.Store4(at, uint4(depth,material,h.sceneIndex,h.tag));
    snapshot.Store4(at+16, uint4(h.instance,h.instanceId,h.contribution,h.record));
    snapshot.Store4(at+32, uint4(h.geometry,h.primitive,asuint(h.distance),asuint(cosine)));
    snapshot.Store4(at+48, asuint(float4(h.geometric,projection.z)));
    snapshot.Store4(at+64, asuint(float4(h.reflectance,dot(n,d))));
    snapshot.Store4(at+80, asuint(float4(d,dot(h.geometric,-d))));
    snapshot.Store4(at+96, uint4(asuint(term),any(prior > 0)));
    snapshot.Store4(at+112, asuint(float4(p,projection.x)));
    snapshot.Store4(at+128, asuint(float4(q,projection.y)));
    snapshot.Store4(at+144, uint4(asuint(reflected),lit));
}
#endif

// Throughput is the product of the preceding diffuse reflectances.
// Sampling with pdf cos(theta)/pi cancels the Lambertian term at each
// departure. Direct sun at the arrival still has its own cosine and 1/pi.
Continuation continueDiffuse(uint2 pixel, float3 p, SurfaceHit prev, uint prevMaterial,
    float3 light, float3 energy, float3 firstSun, uint steps, bool seekLamp, bool replay) {
    Continuation result = (Continuation)0;
    result.radiance = firstSun;
    float3 through = prev.reflectance;
#ifdef PROOF_TRACE
    uint pick = (tick / 240) % 3;
    float3 beforeSurface = 1;
    uint gi = mode >> 5;
    bool changed = false;
    result.baseline = firstSun;
#endif
    [loop] for (uint step = 0; step < steps; ++step) {
        if (!any(through > 0)) break;
        float3 n = prev.geometric;
        float3 d = cosineSample(n, continuationSample(pixel,step));
        if (!(dot(d,n) > 0)) break;
        float3 o = p + 0.012 * n;
#ifdef PROOF_TRACE
        uint at = PATH + step * PATH_BYTES;
        if (!replay) countPath(at,0);
#endif
        // Never skip an unsupported surface to shade one behind it.
        NearQuery a, b;
        bool second;
        if (!closest(a,b,o,d,second)) {
            [branch] if ((mode >> 5) >= 2u) {
                float3 sky = viptSkyMiss(o,d);
                float3 incident = through * sky;
#ifdef PROOF_TRACE
                if (!replay) {
                    uint unused;
                    snapshot.InterlockedAdd(METRICS,1,unused);
                    if (d.z > 0) snapshot.InterlockedAdd(METRICS+4,1,unused);
                    if (any(incident > 0)) snapshot.InterlockedAdd(METRICS+8,1,unused);
                }
                if (!step) result.twoHits = result.radiance + incident;
                if (gi == 2 && any(incident > 0)) {
                    result.reached = step+2;
                    result.selectHit = true;
                    if (replay) recordGI(step+2,prevMaterial,prev.tag,prev.texel,prev.reflectance,prev.sceneIndex,
                        beforeSurface,1,sky,o,2000,n,prev.record,d);
                }
#endif
                result.radiance += incident;
            }
            break;
        }
#ifdef PROOF_TRACE
        if (!replay) countPath(at,1);
#endif
        uint material;
        SurfaceHit hit;
        if (second) hit = readSurface(b,true,o,d,material);
        else hit = readSurface(a,false,o,d,material);
        if (!material) break;
#ifdef PROOF_TRACE
        if (!replay) countPath(at,2);
#endif
        if (!(hit.distance > 0.03 && hit.distance <= 250 && dot(hit.geometric,-d) > 0)) break;
        if (hit.sceneIndex == prev.sceneIndex && hit.instance == prev.instance &&
            hit.geometry == prev.geometry && hit.primitive == prev.primitive) break;

        float3 q = o + hit.distance*d;
        // A later hit is evaluated from its own geometry, never from HDR.
        // Throughput here is exactly the first surface's reflectance.
        [branch] if (seekLamp && step == 0) {
            LocalLight secondLamp = directLamp(q,hit,true,replay);
            result.secondLight = through * secondLamp.value;
#ifdef PROOF_TRACE
            if (replay && any(result.secondLight > 0)) {
                recordGI(2,material,hit.tag,hit.texel,hit.reflectance,hit.sceneIndex,
                    through,secondLamp.factor,secondLamp.source,q,secondLamp.distance,
                    hit.geometric,hit.record,secondLamp.direction);
                snapshot.Store(PATH+60,secondLamp.number);
            }
#endif
        }
        float c = dot(hit.geometric,light);
        bool lit = false;
        if (c > 0) lit = !occluded(q + 0.012 * hit.geometric,light);
#if defined(PROOF_TRACE) && defined(WEIGHTED_LAMPS)
        if (!replay && lit && hit.finish) {
            uint counted;
            snapshot.InterlockedAdd(FINISH_STATS+16,1,counted);
        }
#endif
        float3 reflected = lit ? responseAt(hit,light) * energy * (c / 3.14159265) : 0;
        float3 term = through * reflected;
        if (!all(isfinite(result.radiance + term))) break;
#ifdef PROOF_TRACE
        float z = -dot(back,q);
        float2 ndc = float2(dot(q,right)*scaleX, dot(q,up)*scaleY) / max(z,0.1) - jitter;
        bool outside = z < 0 || (z > 0.1 && any(abs(ndc) > 1));
        if (seekLamp && !step && !replay) {
            uint unused;
            snapshot.InterlockedAdd(LATER_STATS,1,unused);
            if (any(result.secondLight > 0)) {
                snapshot.InterlockedAdd(LATER_STATS+4,1,unused);
                if (outside) snapshot.InterlockedAdd(LATER_STATS+8,1,unused);
                if (hit.tag & 0x40000000u) snapshot.InterlockedAdd(LATER_STATS+12,1,unused);
            }
        }
        result.reached = step + 2;
        if (!step) result.twoHits = result.radiance + term;
        if (gi == 1 && (hit.tag & 0x40000000u)) {
            changed = true;
            if (any(term > 0) && !result.selectHit) {
                result.selectHit = true;
                if (replay) recordGI(step+2,material,hit.tag,hit.texel,hit.reflectance,hit.sceneIndex,
                    through,c / 3.14159265,energy,q,hit.distance,hit.geometric,hit.record,light);
            }
        }
        beforeSurface = through;
        if (!changed) result.baseline += term;
        if (replay && !gi) {
            saveSegment(at,step+2,hit,material,p,n,d,q,float3(ndc,z),c,
                reflected,term,result.radiance,lit);
        } else if (!replay) {
            countPath(at,3);
            if (c > 0) countPath(at,4);
            if (any(term > 0)) {
                bool earlier = any(result.radiance > 0);
                bool ahead = -dot(back,p) > 0.1 && z > 0.1;
                countPath(at,5);
                if (outside) countPath(at,6);
                if (outside && !earlier) countPath(at,7);
                countPath(at,earlier ? 8 : 9);
                countPath(at,10 + hit.sceneIndex);
                if (prev.record != hit.record) countPath(at,12);
                if (prevMaterial != material) countPath(at,13);
                if (z < 0) countPath(at,14);
                if (ahead && outside) countPath(at,15);
                if (!step) {
                    uint unused;
                    snapshot.InterlockedAdd(metricRow(material)+24,1,unused);
                }
                // Rotate only the recorded example, never the counts.
                if (!gi && steps == 1) {
                    result.selectHit = outside && (pick == 0 ? !earlier && prevMaterial != material :
                        pick == 1 ? earlier : ahead);
                } else if (!gi && step > 0 && outside) {
                    if (pick == 0 ? !earlier : pick == 1 ? earlier : step >= min(steps-1,4u))
                        result.selectHit = true;
                }
            }
        }
#endif
        // A shadow extinguishes only the local direct term.
        result.radiance += term;
        through *= hit.reflectance;
        p = q;
        prev = hit;
        prevMaterial = material;
    }
    return result;
}

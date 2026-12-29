// SPDX-License-Identifier: GPL-3.0-or-later
// Adapted from noasden/VIPT v0.3.4 (4d0d78e00983d2db87663c92fe5574123bb2f235)
// full_pt/trace.hlsl: hilbert, evenly, cosineSample, intersect1, startOf;
// full_pt/path.hlsl: place, shown, onward (USE_PICTURE), together.
// Experimental. A mirror sample and a bounded diffuse path from
// supported off-screen hits. One diffuse bounce by default.
#if defined(TEMPORAL) || defined(TEMPORAL_CONTROL)
#define WITH_HISTORY
#ifdef TEMPORAL_CONTROL
#define CONTROL
#else
#define LOCAL_SUN
#endif
#endif
// Separate PSOs keep the ordinary trace's resource and register costs.
#if defined(WEIGHTED_TRACE) || defined(WEIGHTED_PROOF) || defined(WEIGHTED_FOUR) || defined(WEIGHTED_FOUR_PROOF)
#define WEIGHTED_LAMPS
#define MIRROR_TRACE
#endif
#if defined(WEIGHTED_FOUR) || defined(WEIGHTED_FOUR_PROOF)
#define FOUR_TRACE
#endif
#if defined(WEIGHTED_PROOF) || defined(WEIGHTED_FOUR_PROOF)
#define PROOF_TRACE
#endif
#if defined(MIRROR_TRACE) || defined(MIRROR_PROOF) || defined(MIRROR_FOUR) || defined(MIRROR_FOUR_PROOF)
#define REFLECTION_TRACE
#define SECOND_TRACE
#endif
#if defined(MIRROR_PROOF) || defined(MIRROR_FOUR_PROOF)
#define PROOF_TRACE
#endif
#if defined(MIRROR_FOUR) || defined(MIRROR_FOUR_PROOF)
#define FOUR_TRACE
#endif
#ifdef FOUR_PROOF
#define PROOF_TRACE
#endif
#if (defined(FOUR_TRACE) || defined(PROOF_TRACE)) && !defined(SECOND_TRACE)
#define SECOND_TRACE
#endif
#if defined(SECOND_TRACE) || defined(CONTROL) || defined(WITH_HISTORY)
#include "vipt_frame.hlsli"
RWByteAddressBuffer snapshot : register(u0, space1);
#endif
#ifdef SECOND_TRACE
#define TRACE
ByteAddressBuffer orderOK : register(t2, space1);
RWByteAddressBuffer triangles : register(u1, space1);
#endif
#if defined(CONTROL) || defined(WITH_HISTORY)
ByteAddressBuffer orderOK : register(t0, space1);
#endif
cbuffer Frame : register(b0) {
    uint2 size; uint tick; float preExposure;
    float3 right; float scaleX;
    float3 up; float scaleY;
    float3 back; uint flags;
    float nearZ; float bias; float2 jitter;
#ifdef SECOND_TRACE
    uint records; uint poolBytes; uint highTick; uint mode;
#elif defined(WITH_HISTORY)
    row_major float4x4 toPrevious;
    float2 mvScale, previousJitter;
    uint continuous, vectorsJittered, statistics, reserved;
#endif
};
Texture2D<float4> hdr : register(t0);
Texture2D<float> depth : register(t1);
Texture2D<float4> albedo : register(t2);
Texture2D<float4> specular : register(t3);
Texture2D<float4> normal : register(t4);
#ifdef REFLECTION_TRACE
// Trace does not read the distance guide. Resolve retains its original t5.
Texture2D<float4> headOn : register(t5);
#else
Texture2D<float> distanceIn : register(t5);
#endif
Texture2D<float4> surface : register(t6);

float linearDepth(int2 p) { return nearZ / (depth[p] + bias); }
float3 viewRay(uint2 id) {
    float2 ndc = (id + 0.5) / size * float2(2, -2) + float2(-1, 1) + jitter;
    return right * (ndc.x / scaleX) + up * (ndc.y / scaleY) - back;
}

// Compare to the underlying opaque surface. RR can replace its guides at glass
// and water, and uses an unwritten normal at sky pixels (Darner guides.hlsl).
bool opaque(int2 id, float3 n) {
    uint3 b = uint3(round(saturate(surface[id].gba) * 255));
    uint p = b.x | (b.y << 8) | (b.z << 16);
    float2 e = float2(p & 4095, p >> 12) / 2047.5 - 1;
    float3 g = float3(e, 1 - abs(e.x) - abs(e.y));
    g.xy -= sign(g.xy) * saturate(-g.z);
    return depth[id] > 0 && dot(normalize(g), n) > 0.995 && abs(1 - surface[id].r - normal[id].w) < 0.01;
}

#ifdef TRACE
RaytracingAccelerationStructure scene : register(t0, space1);
RaytracingAccelerationStructure scene1 : register(t1, space1);
RWTexture2D<float4> diffuseRay : register(u0);
RWTexture2D<float4> mirrorRay : register(u1);

uint hilbert(uint2 p)
{
    uint i = 0;
    p &= 63u;
    [unroll] for (uint s = 32u; s > 0u; s >>= 1)
    {
        uint rx = (p.x & s) ? 1u : 0u, ry = (p.y & s) ? 1u : 0u;
        i += s * s * ((3u * rx) ^ ry);
        if (ry == 0u)
        {
            if (rx == 1u) p = 63u - p;
            p = p.yx;
        }
    }
    return i;
}
float2 evenly(uint2 p, uint t, uint2 shift = 0u)
{
    uint i = hilbert(p) + 288u * (t & 1023u);
    return float2(i * 3242174889u + shift.x, i * 2447445414u + shift.y) * (1.0 / 4294967296.0);
}
float3 cosineSample(float3 n, float2 u)
{
    float phi = 6.28318530718 * u.y, r = sqrt(u.x);
    float s = n.z >= 0.0 ? 1.0 : -1.0;
    float a = -1.0 / (s + n.z), b = n.x * n.y * a;
    float3 t = float3(1.0 + s * n.x * n.x * a, s * b, -s * n.x);
    float3 k = float3(b, s + n.y * n.y * a, -n.y);
    return normalize(t * (r * cos(phi)) + k * (r * sin(phi)) + n * sqrt(max(0.0, 1.0 - u.x)));
}

// Distance-only path for visible hits and the specular guide.
float intersect1(bool second, float3 origin, float3 direction, float farT) {
    RayDesc r = {origin, 0.003, direction, farT};
    RayQuery<RAY_FLAG_CULL_BACK_FACING_TRIANGLES | RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> q;
    if (second) q.TraceRayInline(scene1, RAY_FLAG_NONE, 218u, r);
    else q.TraceRayInline(scene, RAY_FLAG_NONE, 218u, r);
    while (q.Proceed()) {}
    return q.CommittedStatus() == COMMITTED_TRIANGLE_HIT ? q.CommittedRayT() : 0;
}
float intersect(float3 origin, float3 d) {
    float t = intersect1(true, origin, d, 250);
    float s = intersect1(false, origin, d, t > 0 ? t : 250);
    return s > 0 ? s : t;
}

// Project the actual world hit. Only accept radiance from the same
// surface; an occluded or off-screen point contributes no extra light.
float4 shownAt(float3 d, float t, float2 ndc, float z) {
    float2 uv = ndc * float2(0.5,-0.5) + 0.5;
    if (any(uv <= 0) || any(uv >= 1)) return 0;
    int2 at = int2(uv * size);
    float3 n = normal[at].xyz;
    if (abs(linearDepth(at) - z) > 0.02 + 0.012 * z || dot(n,-d) < 0.05 || !opaque(at,n)) return 0;
    float3 radiance = max(hdr[at].rgb, 0) / preExposure;
    return all(isfinite(radiance)) ? float4(radiance,t) : 0;
}

float4 shown(float3 o, float3 d, float t) {
    if (t <= 0.03) return 0;
    float3 q = o + d * t;
    float z = -dot(back, q);
    if (z <= 0.1) return 0;
    float2 ndc = float2(dot(q,right) * scaleX, dot(q,up) * scaleY) / z - jitter;
    return shownAt(d,t,ndc,z);
}

#ifdef SECOND_TRACE
#include "vipt_secondary.hlsli"
#ifdef REFLECTION_TRACE
#include "vipt_reflection.hlsli"
#endif
#endif

[numthreads(8,8,1)]
void main(uint2 id : SV_DispatchThreadID) {
    if (any(id >= size)) return;
    float4 nr = normal[id];
    float z = linearDepth(id);
    float4 diff = 0, mir = 0;
#ifdef SECOND_TRACE
    // An unordered consumer must not touch the capture, even for a diagnostic.
    [branch] if (!orderOK.Load(0)) {
        diffuseRay[id] = 0;
        mirrorRay[id] = 0;
        return;
    }
    uint3 key = snapshot.Load3(0);
    bool ready = snapshot.Load(28) != 0;
    // A night sky may remain valid after direct sun is gone. Use the
    // same test with and without local lights for a clean comparison.
    [branch] if (!ready && (mode >> 5) >= 2)
        ready = viptSkyCurrent(snapshot.Load4(SKY_DATA),uint2(tick,highTick));
    if (any(key != uint3(tick, highTick, records)) || !ready) {
        diffuseRay[id] = 0;
        mirrorRay[id] = 0;
        return;
    }
#endif
    if (opaque(id,nr.xyz) && isfinite(z) && z > 0.1 && z < 250) {
        float3 v = viewRay(id), p = v*z, eye = -normalize(v);
        float3 n = normalize(nr.xyz + eye * max(0,0.02 - dot(nr.xyz,eye)));
        float3 o = p + n*(0.008 + 0.0014*z) + eye*(0.006 + 0.0012*z);
        float2 xi = evenly(id,tick);
        float3 d = cosineSample(n,xi);
        // cos/pi divided by the sampling PDF is one for the diffuse lobe.
#ifdef SECOND_TRACE
        diff = secondaryLight(id,o,d);
#else
        diff = shown(o,d,intersect(o,d));
#endif
        float3 r = reflect(-eye,n);
#ifdef REFLECTION_TRACE
        [branch] if ((mode >> 5) == 5 && nr.w >= 0 && nr.w < ((flags&4) ? 0.58 : 0.4)) {
            mir = reflectOutside(id,o,eye,n,nr.w);
        } else
#endif
        {
            float t = intersect(o,r);
            if (nr.w < 0.4) mir = shown(o,r,t);
            mir.w = t > 0 ? t : 65504;
        }
#if defined(FOUR_TRACE) || defined(FOUR_PROOF)
        if (nr.w >= 0.4 && mir.w>=0) {
            // The broad diffuse lobe can otherwise project one bright
            // screen hit across a whole patch. Stratify both dimensions,
            // keeping the same pixel, footprint and normalization.
            float3 screen = diff.w < 0 ? 0 : diff.rgb;
            // Take the diagonal pair or all four strata. Pairing azimuth
            // and squared radius puts ray two in the opposite half of
            // both dimensions. Choose the count before looking at energy:
            // a bright hit and a miss must have the same sampling weight.
            uint count = (flags & 2) ? 2 : 4;
            [loop] for (uint k = 1; k < count; ++k) {
                float2 offset = count == 2 ? float2(0.5,0.5) : float2(k & 1u,k >> 1) * 0.5;
                float3 dir = cosineSample(n,frac(xi + offset));
                screen += shown(o,dir,intersect(o,dir)).rgb;
            }
            screen *= count == 2 ? 0.5 : 0.25;
            // Only the original ray estimates off-screen transport.
            // Here the mirror lobe is inactive. Its unused RGB can hold
            // the screen estimate without changing the RR distance.
            if (diff.w < 0) {
                if (any(screen > 0)) {
                    mir.rgb = screen;
                    diff.w = -2;
                }
            } else {
                diff.rgb = screen;
            }
        }
#endif
    }
    diffuseRay[id] = diff;
    mirrorRay[id] = mir;
}
#else
Texture2D<float4> diffuseRay : register(t7);
Texture2D<float4> mirrorRay : register(t8);
RWTexture2D<float4> colorOut : register(u0);
RWTexture2D<float4> diffuseOut : register(u1);
RWTexture2D<float4> specularOut : register(u2);
RWTexture2D<float4> normalOut : register(u3);
RWTexture2D<float> hitOut : register(u4);

#include "vipt_peaks.hlsli"
#ifdef WITH_HISTORY
static const uint HISTORY_STATS = METRICS + 7*28;
#include "vipt_temporal.hlsli"
#endif

[numthreads(8,8,1)]
void main(uint2 id : SV_DispatchThreadID) {
#ifdef CONTROL
    [branch] if (!orderOK.Load(0)) return;
    uint2 dest = id, selected = 0;
    uint row = 0;
    uint3 terms = 0;
    if (id.x >= 8) {
        // Extra groups resolve only the affected pixels. No color or
        // guide from this comparison is ever used as an input to RR.
        uint index = (id.x - 8) * 8 + id.y;
        if (index >= min(MAX_COMPARE,snapshot.Load(COMPARE))) return;
        row = compareRow(index);
        uint4 data = snapshot.Load4(row);
        id = uint2(data.x & 65535, (data.x & ~(WEIGHT_ROW | PROFILE_ROW)) >> 16);
        terms = data.yzw;
    } else {
        // The first group keeps the selected ray and 24 neighbours.
        if (any(id >= 5) || !snapshot.Load(76)) return;
        selected = snapshot.Load2(80);
        id = selected + dest - 2;
    }
#endif
    if (any(id >= size)) return;
#ifdef TEMPORAL
    // Invalid pixels cannot be read as history in the next picture.
    irradianceOut[id] = 0;
    receiverOut[id] = 0;
    materialOut[id] = 0;
#endif
    float4 color = hdr[id], a = albedo[id], s = specular[id], nr = normal[id];
    float dist = (flags&1) != 0 ? distanceIn[id] : 65504;
    if (opaque(id,nr.xyz)) {
        float z = linearDepth(id);
        float3 sum = 0;
        float4 brightest = 0;
        float nextPower=0, centrePower=0;
#if defined(LOCAL_SUN) || defined(CONTROL)
        float3 localSun = 0;
#endif
        float weight = 0;
        // A short edge-aware resolve at full render size. Include misses
        // in the denominator to avoid brightening isolated samples.
        [unroll] for (int j = -2; j <= 2; ++j) {
            [unroll] for (int i = -2; i <= 2; ++i) {
                int2 at = clamp(int2(id) + int2(i,j), 0, int2(size)-1);
                float dz = abs(linearDepth(at)-z);
                float w = saturate(1 - dz / (0.05 + 0.04*z)) * saturate((dot(nr.xyz,normal[at].xyz)-0.85)/0.15);
#if defined(LOCAL_SUN) || defined(CONTROL)
                float4 bounced = diffuseRay[at];
                // Screen samples share the edge-aware filter. A secondary
                // sun ray estimates irradiance at just its own receiver.
                // Keep it out of the neighbours' screen-space estimate.
                float3 term = w * (bounced.w == -2 ? mirrorRay[at].rgb : (bounced.w < 0 ? 0 : bounced.rgb));
                if (i == 0 && j == 0 && bounced.w < 0) {
#ifdef CONTROL
                    if (!row && all(id == selected) && mirrorRay[id].w >= 0) {
                        // Depth two compares to one. Longer paths compare to
                        // the identical first two hits. Quantize once, like the
                        // real FP16 ray texture, after applying exposure.
                        uint reached = snapshot.Load(156);
                        if (reached >= 2) {
                            float3 prefix = asfloat(snapshot.Load3(144));
                            if (reached >> 8) prefix = asfloat(snapshot.Load3(PATH + 96));
                            else if (reached > 2) prefix += asfloat(snapshot.Load3(PATH + 96));
                            localSun = f16tof32(f32tof16(min(prefix * asfloat(snapshot.Load(204)),65000)));
                        }
                    } else
#endif
                    localSun = bounced.rgb;
                }
#else
                float3 term = w * diffuseRay[at].rgb;
#endif
                sum += term;
                // Only a neighbour can spread an isolated bright hit.
                if (i != 0 || j != 0) {
                    float3 received = a.rgb * term;
                    float power = max(received.r, max(received.g, received.b));
                    nextPower=max(nextPower,min(power,brightest.w));
                    brightest = power > brightest.w ? float4(term, power) : brightest;
                } else {
                    centrePower=peakEnergy(a.rgb*term);
                }
                weight += w;
            }
        }
        // Bound one borrowed ray by the other samples and one sample
        // of the receiver's current brightness. Keep its RGB ratio, the
        // center sample and the original normalization (including misses).
        float3 rest = max(sum - brightest.rgb, 0);
        float3 received = a.rgb * rest;
        float limit = max(received.r, max(received.g, received.b))
            + max(0, max(color.r, max(color.g, color.b))) / preExposure;
        // Preserve the central sample and any neighbouring highlight
        // supported by another tap. Only tighten the borrowed peak.
        bool limited=false;
        if ((flags&32) && weight>=8 && brightest.w>0) {
            float ratio=peakRatio(brightest.w,max(nextPower,centrePower),0.4*peakEnergy(max(color.rgb,0))/preExposure,4);
            limited=ratio*brightest.w<min(brightest.w,limit);
            limit=min(limit,ratio*brightest.w);
        }
        if (brightest.w > limit) sum = rest + brightest.rgb * (limit / brightest.w);
        float4 mirror = mirrorRay[id];
        float3 screen = sum / max(weight,1);
#ifdef WITH_HISTORY
        screen = accumulateScreen(id,screen,z,nr,a.rgb,color.rgb);
#endif
        float3 light = a.rgb * screen;
        // 65504 is a miss. Keep a valid current RR distance for that pixel.
        if (mirror.w > 0 && mirror.w < 65504) {
            light += s.rgb * mirror.rgb * saturate(1 - nr.w / 0.4);
            dist = mirror.w;
        }
#if defined(LOCAL_SUN) || defined(CONTROL)
        bool finiteHit = mirror.w < 0 && mirror.w >= -250;
        bool reflected = finiteHit || ((flags&4) && mirror.w == -65504);
        if (finiteHit) dist = -mirror.w;
        [branch] if ((flags&32) && reflected) {
            float keep=mirrorLimit(id,mirror,nr,z,s.rgb,color.rgb);
            limited=limited || keep<1;
            mirror.rgb*=keep;
#ifdef CONTROL
            if (!row && all(id==selected) && keep<1) {
                // Preserve the CPU witness's pre-quantization reconstruction.
                snapshot.Store(PATH+60,asuint(asfloat(snapshot.Load(PATH+60))*keep));
                snapshot.Store3(PATH+112,asuint(asfloat(snapshot.Load3(PATH+112))*keep));
            }
#endif
        }
#endif
        // Keep stock direct lighting; bound the extra indirect energy in
        // camera space. Reapply the same exposure once, before RR.
#ifdef CONTROL
        if (row) {
            // Include the same screen samples, mirror and energy limiter
            // as in the actual resolve. Pack in place for the next pass.
            if (limited) {
                uint count;
                snapshot.InterlockedAdd(GLOSS_STATS+28,1,count);
            }
            float3 base = light * preExposure;
            float3 cap = max(color.rgb,0) * 0.8;
            if (reflected) {
                // Reflections have only one control color. Reuse the low
                // half words for the material flags and expected RR distance.
                float3 control = color.rgb + min(base + a.rgb * localSun,cap);
                // Sky misses must keep the original (possibly absent) guide.
                uint expected = (terms.x&32u) ? f32tof16(dist) : terms.y;
                uint3 comparison = (f32tof16(min(control,65000)) << 16) | uint3(MIRROR_ROW,terms.x,expected);
                snapshot.Store3(row+4,comparison);
                return;
            }
            float3 one = color.rgb + min(base + a.rgb * firstRGB(terms),cap);
            float3 two = color.rgb + min(base + a.rgb * secondRGB(terms),cap);
            snapshot.Store3(row+4,packedRGB(min(one,65000),min(two,65000)));
            return;
        }
        // Retain the three terms needed to independently reconstruct the
        // two resolved colors, including the exposure and energy bound.
        if (all(id == selected)) {
            snapshot.Store3(44, asuint(reflected ? s.rgb : a.rgb));
            snapshot.Store3(232, asuint(color.rgb));
            snapshot.Store3(244, asuint(light * preExposure + (reflected ? a.rgb * localSun : 0)));
        }
#endif
        float3 addition = light * preExposure;
#if defined(LOCAL_SUN) || defined(CONTROL)
        // The off-screen term already includes Final Gather's exposure.
        addition += a.rgb * localSun;
        // The guide is the integrated directional weight from guides.hlsl.
        // Control omits only the extra mirror ray and preserves its distance.
#ifdef CONTROL
        if (reflected && any(id != selected)) addition += s.rgb * mirror.rgb;
#else
        if (reflected) addition += s.rgb * mirror.rgb;
#endif
#endif
        addition = min(addition, max(color.rgb, 0) * 0.8);
        if (all(isfinite(addition))) color.rgb = min(color.rgb + addition,65000);
    }
#ifdef CONTROL
    if (row) return;
    id = dest;
#endif
    colorOut[id] = color;
    diffuseOut[id] = a;
    specularOut[id] = s;
    normalOut[id] = nr;
    hitOut[id] = dist;
}
#endif

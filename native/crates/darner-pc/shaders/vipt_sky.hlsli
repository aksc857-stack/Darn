// SPDX-License-Identifier: GPL-3.0-or-later
// Private sky snapshot. SKY_DATA is a byte offset after the material and
// comparison storage. The first uint4 is (valid, frameLo, frameHi, reserved).
static const uint SKY_SIDE = 32;

uint viptSkyAddress(uint2 p) {
    return SKY_DATA + 16 * (1 + p.x + SKY_SIDE * p.y);
}

// Rotate the upper octahedron's diamond to fill the square. No samples
// wrap across the horizon. Directions use camera-relative world axes (+Z up).
float3 viptSkyDirection(float2 uv) {
    float2 q = uv * 2 - 1;
    float2 xy = float2(q.x + q.y, q.x - q.y) * 0.5;
    return normalize(float3(xy, max(0, 1 - abs(xy.x) - abs(xy.y))));
}

float2 viptSkyUV(float3 d) {
    float2 xy = d.xy / (abs(d.x) + abs(d.y) + d.z);
    return 0.5 + 0.5 * float2(xy.x + xy.y, xy.x - xy.y);
}

// Reject NaNs and infinities even with the normal fast-math build.
bool viptSkyFinite(float3 v) {
    return all((asuint(v) & 0x7f800000u) != 0x7f800000u);
}

float3 viptSkyRadiance(float3 sampleRGB, float inverseExposure, float scale) {
    float3 light = sampleRGB * (inverseExposure * scale);
    return inverseExposure > 0 && scale > 0 && viptSkyFinite(light) ? max(light, 0) : 0;
}

bool viptSkyCurrent(uint4 header, uint2 frame) {
    return header.x == 1 && all(header.yz == frame) && header.w == 0;
}

bool viptSkyClear(float z, float3 surfaceRGB, float4 guide) {
    return z == 0 && !any(surfaceRGB != 0) && !any(guide != 0);
}

// clip.xy is scaled by the lens, clip.z is positive in front.
// The whole 3x3 neighbourhood must fit. An OOB load can also read zero.
bool viptSkyPixel(float3 clip, float2 offset, uint2 extent, out uint2 pixel) {
    pixel = 0;
    if (!(clip.z > 0) || !viptSkyFinite(clip) || !viptSkyFinite(float3(offset,0)) || any(extent < 3)) return false;
    float2 uv = (clip.xy / clip.z - offset) * float2(0.5, -0.5) + 0.5;
    float2 at = uv * extent;
    if (!viptSkyFinite(float3(at,0)) || !all(at >= 1) || !all(at < float2(extent) - 1)) return false;
    pixel = uint2(at);
    return true;
}

#ifdef SECOND_TRACE
// Require the cleared surface and the zero RR normal from guides.hlsl.
// A populated guide on glass or water must also disqualify the window.
bool viptSkyWindow(float3 p) {
    float3 clip = float3(dot(p,right) * scaleX, dot(p,up) * scaleY, -dot(p,back));
    uint2 pixel;
    if (!viptSkyPixel(clip, jitter, size, pixel)) return false;
    [loop] for (int y = -1; y <= 1; ++y) {
        [loop] for (int x = -1; x <= 1; ++x) {
            int2 at = int2(pixel) + int2(x,y);
            if (!viptSkyClear(depth[at], surface[at].rgb, normal[at])) return false;
        }
    }
    return true;
}

// The material walk culls back faces and ends at 250. For sky, any
// triangle (both sides, all instance masks) or procedural candidate blocks.
bool viptSkyBlocked(RaytracingAccelerationStructure geometryAS, RayDesc ray) {
    RayQuery<RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH> q;
    q.TraceRayInline(geometryAS, RAY_FLAG_NONE, 255u, ray);
    if (q.Proceed()) return true;
    return q.CommittedStatus() != COMMITTED_NOTHING;
}

float3 viptSkyTexel(uint2 p) {
    return asfloat(snapshot.Load3(viptSkyAddress(p)));
}

// Only on a continuation miss. The caller has already checked orderOK,
// the material record, and Final Gather's exposure pair. Return scene
// radiance: throughput and the single exposure conversion belong upstream.
float3 viptSkyMiss(float3 o, float3 d) {
    if (!(d.z > 0) || !viptSkyFinite(o) || !viptSkyFinite(d) || !(abs(dot(d,d) - 1) < 0.001)) return 0;
    if (!viptSkyCurrent(snapshot.Load4(SKY_DATA), uint2(tick, highTick))) return 0;
    const float reach = 2000;
    // Without a validated far AS, require current camera evidence both
    // at the end of the traced segment and at its direction at infinity.
    if (!viptSkyWindow(d) || !viptSkyWindow(o + reach * d)) return 0;
    RayDesc ray = {o, 0.0, d, reach};
    if (viptSkyBlocked(scene, ray) || viptSkyBlocked(scene1, ray)) return 0;

    float2 at = clamp(viptSkyUV(d) * SKY_SIDE - 0.5, 0, SKY_SIDE - 1);
    uint2 lo = uint2(at), hi = min(lo + 1, SKY_SIDE - 1);
    float2 f = frac(at);
    float3 a = lerp(viptSkyTexel(lo), viptSkyTexel(uint2(hi.x,lo.y)), f.x);
    float3 b = lerp(viptSkyTexel(uint2(lo.x,hi.y)), viptSkyTexel(hi), f.x);
    return lerp(a,b,f.y);
}
#endif

// SPDX-License-Identifier: GPL-3.0-or-later
// Experimental Native screen-diffuse history. A pixel can only borrow
// irradiance from the immediately preceding accepted direct-queue frame.
// No final color, off-screen path, mirror radiance or RR guide is filtered.
Texture2D<float2> velocity : register(t9);
Texture2D<float4> irradianceIn : register(t10); // scene units, effective count
Texture2D<float4> receiverIn : register(t11);   // oct normal, linear depth, roughness
Texture2D<float4> materialIn : register(t12);   // albedo, stock scene luminance

#ifndef CONTROL
RWTexture2D<float4> irradianceOut : register(u5);
RWTexture2D<float4> receiverOut : register(u6);
RWTexture2D<float4> materialOut : register(u7);
#endif

float2 octWrap(float2 v) {
    return (1 - abs(v.yx)) * float2(v.x < 0 ? -1 : 1, v.y < 0 ? -1 : 1);
}
float2 packFacing(float3 n) {
    n /= dot(abs(n),1.0.xxx);
    return n.z < 0 ? octWrap(n.xy) : n.xy;
}
float3 unpackFacing(float2 xy) {
    float3 n = float3(xy,1-abs(xy.x)-abs(xy.y));
    if (n.z < 0) n.xy = octWrap(n.xy);
    return normalize(n);
}

bool temporalFinite(float4 v) { return all((asuint(v) & 0x7f800000u) != 0x7f800000u); }
bool samePaint(float3 a, float3 b) {
    return all(abs(a-b) < 0.045 + 0.24 * max(a,b));
}

// Match the primary surface vector with the independent camera projection.
// The view matrices omit jitter. Address the actual jittered history, not
// a reconstructed DLSS pixel or a vector for the reflection behind it.
bool reproject(uint2 id, float z, out int2 old, out float oldZ, out float speed) {
    old = 0; oldZ = speed = 0;
    float2 ndc = (id + 0.5) / size * float2(2,-2) + float2(-1,1) + jitter;
    float4 clip = mul(float4(ndc*z,nearZ-bias*z,z),toPrevious);
    if (!temporalFinite(clip) || clip.w <= 0.1) return false;
    oldZ = clip.w;
    float2 delta = (clip.xy/clip.w - ndc) * float2(0.5,-0.5) * size;
    float2 shift = (jitter - previousJitter) * float2(0.5,-0.5) * size;
    float2 mv = velocity[id]*mvScale;
    if (vectorsJittered) mv -= shift;
    if (!temporalFinite(float4(mv,delta)) || length(delta - mv) > 0.35) return false;
    speed = max(length(mv),length(delta));
    if (speed > 3.0) return false;
    // Keep a fixed nominal pixel under pure sample jitter. Repeated
    // bilinear resampling would diffuse a signal even at a fixed camera.
    old = int2(id);
    if (speed > 0.2) old += int2(round(delta + shift));
    return all(old >= 1) && all(old < int2(size)-1);
}

bool sameReceiver(float4 g, float4 m, float z, float4 nr, float4 paint) {
    return temporalFinite(g) && temporalFinite(m) && abs(g.z-z) <= 0.018 + z*0.012
        && abs(g.w-nr.w) < 0.065 && dot(unpackFacing(g.xy),nr.xyz) > 0.98
        && samePaint(m.rgb,paint.rgb) && abs(m.w-paint.w) < 0.002 + 0.25*max(m.w,paint.w);
}

float3 accumulateScreen(uint2 id, float3 incoming, float z, float4 nr, float3 a, float3 base) {
    // Zero distance identifies an invalid trace. An actual miss has 65504.
    if (!orderOK.Load(0) || mirrorRay[id].w == 0 || !(nr.w >= 0.4 && z > 0.1 && z < 250)
        || any(id < 1) || any(id+1 >= size)) return incoming;
    float2 pair = asfloat(snapshot.Load2(200));
    float exposure = preExposure * pair.x;
    if (!temporalFinite(float4(pair,exposure,z)) || !(exposure>0 && pair.y>0)
        || abs(pair.x*pair.y-1)>0.01) return incoming;
    float4 paint = float4(a,dot(max(base,0),float3(0.2126,0.7152,0.0722))*pair.x);
    // Apply the same existing energy ceiling to the screen component
    // before it can enter history. A hidden firefly cannot leak later.
    float3 ceiling = max(base,0)*0.8 / max(a*preExposure,1e-8);
    float3 sampleLight = min(incoming,ceiling)*exposure;
    if (!temporalFinite(paint) || !temporalFinite(float4(sampleLight,0)) ||
        any(sampleLight < 0) || any(sampleLight > 65000) || paint.w > 65000) return incoming;
    // Do not seed an unstable silhouette or a sharp material edge.
    [unroll] for (int k=0;k<4;k++) {
        int2 off = int2((k&1)==0,(k&1)!=0) * (k<2 ? 1 : -1);
        int2 at = int2(id) + off;
        float4 side = normal[at];
        if (!(abs(linearDepth(at)-z) < 0.04+0.035*z && dot(side.xyz,nr.xyz)>0.94 &&
            abs(side.w-nr.w)<0.14 && samePaint(a,albedo[at].rgb))) return incoming;
    }
    float count = 1;
    int2 old;
    float oldZ, speed;
    [branch] if (continuous && orderOK.Load(12) && reproject(id,z,old,oldZ,speed)) {
        float4 prior = irradianceIn[old];
        if (prior.a>=1 && prior.a<=12 && temporalFinite(prior)
            && sameReceiver(receiverIn[old],materialIn[old],oldZ,nr,paint)) {
            count = min(prior.a+1, speed > 0.2 ? 3.0 : 12.0);
            sampleLight = lerp(prior.rgb,sampleLight,1/count);
        }
    }
#ifndef CONTROL
    irradianceOut[id] = float4(sampleLight,count);
    receiverOut[id] = float4(packFacing(nr.xyz),z,nr.w);
    materialOut[id] = paint;
    if (statistics) {
        uint unused;
        snapshot.InterlockedAdd(HISTORY_STATS + (count > 1 ? 4 : 0),1,unused);
        if (count >= 8) snapshot.InterlockedAdd(HISTORY_STATS+8,1,unused);
    }
#endif
    return count>1 ? sampleLight/exposure : incoming;
}

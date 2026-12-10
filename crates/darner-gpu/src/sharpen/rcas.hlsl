// AMD FidelityFX Robust Contrast Adaptive Sharpening (RCAS), the sharpening
// pass of FidelityFX Super Resolution 1 (GPUOpen-Effects/FidelityFX-FSR
// ffx_fsr1.h, FsrRcas): the five-tap cross, the lobe bounded so the result
// cannot leave [0, 1] (no ringing), and the noise damping. Written out from
// the maths, with exact division. The picture is clamped at its edges, and
// the sharpness is a strength 0 to 1 that scales the lobe (1: AMD's most,
// 0.1875 of the neighbours' sum).
//
// The linear HDR mode (RCAS_HDR 1) is taken from VODKA's HDR-safe RCAS
// (https://github.com/skuza-oss/vodka, GPL-3.0, crates/larp-gpu/src/sharpen.rs,
// commit 69079dbb3, skuza): the colour goes into [0, 1) by a hue-preserving
// sqrt(m / (1 + m)) on its largest channel, and comes back through its
// inverse, capped at 1.25 times the largest linear value of the five taps
// plus 0.25, so no firefly or halo rises past what the neighbourhood holds.
//
// Copyright (c) 2020 Advanced Micro Devices, Inc. All rights reserved.
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in
// all copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT.  IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN
// THE SOFTWARE.


cbuffer cb : register(b0) {
    float strength; // 0 to 1
    uint2 size;     // the region sharpened
};
Texture2D in_texture : register(t0);
RWTexture2D<float4> out_texture : register(u0);

#ifndef RCAS_HDR
#define RCAS_HDR 0
#endif

float3 fetch(int2 at) {
    float3 c = in_texture.Load(int3(clamp(at, int2(0, 0), int2(size) - 1), 0)).rgb;
    // Negative and NaN to 0 (max returns its other argument for a NaN), infinity to a large finite.
    return min(max(c, 0.0), 3.0e38);
}

float peak(float3 c) {
    return max(c.r, max(c.g, c.b));
}

#if RCAS_HDR
float3 to_work(float3 c) {
    float m = peak(c);
    return m > 1e-6 ? c * (sqrt(m / (1.0 + m)) / m) : float3(0.0, 0.0, 0.0);
}
float3 from_work(float3 t, float max_linear) {
    t = max(t, 0.0);
    float tm = peak(t);
    if (tm <= 1e-6) return float3(0.0, 0.0, 0.0);
    float u = min(tm, 0.9999);
    float u2 = u * u;
    float m = min(u2 / max(1.0 - u2, 1e-4), max_linear * 1.25 + 0.25);
    return t * (m / tm);
}
#else
float3 to_work(float3 c) {
    return saturate(c);
}
float3 from_work(float3 t, float max_linear) {
    return saturate(t);
}
#endif

float luma(float3 c) {
    return 0.25 * c.r + 0.5 * c.g + 0.25 * c.b;
}

[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) {
    if (any(id.xy >= size)) return;
    int2 at = int2(id.xy);
    //   b
    // d e f
    //   h
    float3 b_lin = fetch(at + int2(0, -1));
    float3 d_lin = fetch(at + int2(-1, 0));
    float3 e_lin = fetch(at);
    float3 f_lin = fetch(at + int2(1, 0));
    float3 h_lin = fetch(at + int2(0, 1));
    float3 b = to_work(b_lin);
    float3 d = to_work(d_lin);
    float3 e = to_work(e_lin);
    float3 f = to_work(f_lin);
    float3 h = to_work(h_lin);
    float max_lin = max(max(max(peak(b_lin), peak(d_lin)), max(peak(f_lin), peak(h_lin))), peak(e_lin));

    // Noise damping: a centre far from its neighbours' mean, against their range, is left alone.
    float bL = luma(b), dL = luma(d), eL = luma(e), fL = luma(f), hL = luma(h);
    float nz = 0.25 * (bL + dL + fL + hL) - eL;
    float range = max(max(max(bL, dL), max(fL, hL)), eL) - min(min(min(bL, dL), min(fL, hL)), eL);
    nz = 1.0 - 0.5 * saturate(abs(nz) / max(range, 1e-5));

    // The most negative lobe that keeps every channel inside [0, 1].
    float3 mn4 = min(min(b, d), min(f, h));
    float3 mx4 = max(max(b, d), max(f, h));
    float3 hit_min = min(mn4, e) / max(4.0 * mx4, 1e-5);
    float3 hit_max = (1.0 - max(mx4, e)) / min(4.0 * mn4 - 4.0, -1e-5);
    float3 lobe_rgb = max(-hit_min, hit_max);
    // AMD's limit: 0.25 - 1/16.
    float lobe = max(-0.1875, min(peak(lobe_rgb), 0.0)) * saturate(strength) * nz;
    float3 c = (lobe * (b + d + f + h) + e) / (4.0 * lobe + 1.0);
    out_texture[id.xy] = float4(from_work(c, max_lin), in_texture.Load(int3(at, 0)).a);
}

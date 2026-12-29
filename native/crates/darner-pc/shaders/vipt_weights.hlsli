// SPDX-License-Identifier: GPL-3.0-or-later
struct Candidate {
    float3 direction, energy;
    float distance, score, factor;
    uint number;
};

bool preferred(Candidate a, Candidate b) {
    return a.score > b.score || (a.score == b.score && (a.number&255) < (b.number&255));
}

#ifdef WEIGHTED_LAMPS
// After the brightest lamp, take one independent weighted sample in
// each of two disjoint sets. Exponential races have P(i) = score_i / sum.
// The phase and gradient depend on the original light slot, independent
// of frame, camera, screen pixel and order of compaction.
uint4 lampMix(uint4 x) {
    x ^= x >> 16;
    x *= 0x7feb352du;
    x ^= x >> 15;
    x *= 0x846ca68bu;
    return x ^ (x >> 16);
}

// The mask can switch at an 8 m face, but the random variable should
// not. Add a continuous offset to the uniform phase and fold instead of
// wrapping at the seam. For any fixed offset the folded value is again
// uniform on [0,1]. Normalize the gradient so small random vectors cannot
// lock a slot to almost the same rank for a whole neighbourhood.
float lampUniform(uint slot, float3 world) {
    uint4 bits = lampMix(slot ^ uint4(0xa3ce951fu,0x24de39a7u,0x94bfa251u,0xba3d417du));
    float4 r = (float4(bits >> 9) + 0.5) * (1.0 / 8388608.0);
    // Each component is formed at the midpoint of a bin, never exactly 0.5.
    float phase = r.w + 0.35 * dot(world,normalize(r.xyz-0.5));
    float u = abs(2*frac(phase)-1);
    return clamp(u,1.0/16777216.0,1.0-1.0/16777216.0);
}

struct Draw {
    Candidate lamp;
    float sum, priority;
};

void offer(inout Draw draw, Candidate q, float3 world) {
    float u = lampUniform(q.number & 255u,world);
    float priority = -log2(u) / q.score;
    draw.sum += q.score;
    if (!draw.lamp.score || priority < draw.priority ||
        (priority == draw.priority && preferred(q,draw.lamp))) {
        draw.priority = priority;
        draw.lamp = q;
    }
}
#endif

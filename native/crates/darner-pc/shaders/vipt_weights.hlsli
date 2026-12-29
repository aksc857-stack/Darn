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
// The key uses world coordinates and the original source slot, never
// the frame, screen pixel or the order of the GPU compaction atomics.
uint cellMix(uint x) {
    x ^= x >> 16;
    x *= 0x7feb352du;
    x ^= x >> 15;
    x *= 0x846ca68bu;
    return x ^ (x >> 16);
}

uint lampSeed(int3 world) {
    return cellMix(asuint(world.x) ^ cellMix(asuint(world.y) ^ cellMix(asuint(world.z))));
}

struct Draw {
    Candidate lamp;
    float sum, priority;
};

void offer(inout Draw draw, Candidate q, uint seed) {
    uint bits = cellMix(seed ^ (q.number & 255u));
    float u = (float(bits >> 9) + 0.5) * (1.0 / 8388608.0);
    float priority = -log2(u) / q.score;
    draw.sum += q.score;
    if (!draw.lamp.score || priority < draw.priority ||
        (priority == draw.priority && preferred(q,draw.lamp))) {
        draw.priority = priority;
        draw.lamp = q;
    }
}
#endif

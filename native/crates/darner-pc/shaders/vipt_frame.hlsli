// SPDX-License-Identifier: GPL-3.0-or-later
// Private capture layout, in bytes. See render/secondary.rs.
static const uint MEASUREMENTS = 256;
static const uint PATH = MEASUREMENTS + 25 * 32;
// Depth includes the first off-screen hit. Counters occupy the last
// 64 bytes of each optional continuation record in the control buffer.
static const uint MAX_DEPTH = 8;
static const uint PATH_BYTES = 256;
static const uint METRICS = PATH + (MAX_DEPTH - 1) * PATH_BYTES;
static const uint MATERIAL_IDS = METRICS + 512 * 28;

// Aggregate counters in unused words of the first diagnostic segment.
// Keep the optional comparison list after all live lighting inputs.
static const uint COMPARE = PATH + 160;
static const uint MAX_COMPARE = 262144;
static const uint SKY_DATA = MATERIAL_IDS + 32768 * 16;
static const uint LAMP_DATA = SKY_DATA + 16400;
static const uint LAMP_COUNT = 248;
static const uint LAMP_BYTES = 64 + LAMP_COUNT * (64 + 192);
// Optional, camera-relative or snapped to the world lattice. Each 8 m cube holds every overlapping
// lamp (8 words for up to 248 compact indices), without truncation.
static const uint CELLS = LAMP_DATA + LAMP_BYTES;
static const uint CELL_STATS = METRICS + 3*28;
static const float CELL_SIZE = 8;
uint cellAddress(uint3 p) { return CELLS + 32*(p.x + 8*p.y + 64*p.z); }
// Origin in the producer's relative coordinates. Rebase by whole cells
// only. A fixed world point keeps its cell and sample when the camera moves.
float3 cellShift(float3 eye) { return frac(eye / CELL_SIZE); }
static const uint WEIGHT_STATS = METRICS + 43*4; // six words before HISTORY_STATS
// Y is at most 16383 for a D3D12 texture. Tag diagnostic rows only.
static const uint WEIGHT_ROW = 0x80000000u;
static const uint PROFILE_ROW = 0x40000000u;
// Unused words before continuation counters at byte 192 in each record.
static const uint GRID_STATS = PATH + 4*PATH_BYTES + 160;
static const uint FINISH_STATS = PATH + 5*PATH_BYTES + 160;
static const uint GLOSS_STATS = PATH + 6*PATH_BYTES + 160;
static const uint GRID_BYTES = 80;
static const uint PROFILE_STATS = PATH + PATH_BYTES + 160;
static const uint PROFILE_RR = PATH + 2*PATH_BYTES + 160;
static const uint PROFILE_SIDE = 16;
static const uint PROFILE_BYTES = 48 + PROFILE_SIDE*PROFILE_SIDE*8;
uint profileAt(uint base, uint id) { return base + id*PROFILE_BYTES; }
static const uint WEIGHT_RR = METRICS + 52*4;    // four before material 8
uint compareRow(uint index) { return CELLS + 512*32 + index*16; }
uint3 packedRGB(float3 a, float3 b) { return f32tof16(a) | (f32tof16(b) << 16); }
float3 firstRGB(uint3 packed) { return f16tof32(packed & 65535); }
float3 secondRGB(uint3 packed) { return f16tof32(packed >> 16); }

uint metricRow(uint id) { return METRICS + id * 28; }

// Verified layered materials (full_pt/colour.hlsli::layered). For each,
// the generic diffuse lookup and the first texture of the layer list
// must agree. A live palette, cutout or non-world family still excludes it.
bool baseLayer(uint id) {
    return id == 36 || id == 51 || id == 64 || id == 97 || id == 98 ||
           id == 220 || id == 274 || id == 321 || id == 325 || id == 359;
}

// Opaque world surfaces measured in both Native test routes. Their
// raster albedo includes the material masks and instance tint.
// VIPT colour.hlsli::carPart (tyres use their existing path).
bool paintedPart(uint id) {
    return id==1 || id==10 || id==40 || id==58 || id==145 || id==156 ||
           id==186 || id==191 || id==204 || id==264 || id==300;
}
bool maskedLayer(uint id) {
    // Further texture-and-tint records seen on the street and under
    // cover. Their palette and worn edges are already in the opaque MRT.
    if (id == 34 || id == 104 || id == 161 || id == 198 || id == 257) return true;
    return id == 67 || id == 77 || id == 81 || id == 122 || id == 132 ||
           id == 203 || id == 236 || id == 278 || id == 293 || id == 331;
}

// Material zero is reserved for sky and continuation measurements.
static const uint LATER_STATS = METRICS + 12;
static const uint LAMP_STATS = METRICS + 28;
uint lampBounds(uint id) { return LAMP_DATA + 64 + LAMP_COUNT*64 + id*192; }

// For off-screen reflection endpoints only. These opaque texture-and-tint
// families use the first texture of the material list as the diffuse base.
// No instance palette, worn edge or emissive color is synthesized here.
bool reflectionBase(uint id) {
    return id == 77 || id == 81 || id == 132 || id == 198 ||
           id == 236 || id == 278 || id == 293 || id == 331;
}
// Distinct from every finite half-precision component of an ordinary row.
static const uint MIRROR_ROW = 0x7fffu;
static const uint MIRROR_STATS = METRICS + 4*28;

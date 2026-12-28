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

uint metricRow(uint id) { return METRICS + id * 28; }

// Verified layered materials (full_pt/colour.hlsli::layered). For each,
// the generic diffuse lookup and the first texture of the layer list
// must agree. A live palette, cutout or non-world family still excludes it.
bool baseLayer(uint id) {
    return id == 36 || id == 51 || id == 64 || id == 97 || id == 98 ||
           id == 220 || id == 274 || id == 321 || id == 325 || id == 359;
}

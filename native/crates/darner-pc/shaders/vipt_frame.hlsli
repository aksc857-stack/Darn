// SPDX-License-Identifier: GPL-3.0-or-later
// Private capture layout, in bytes. See render/secondary.rs.
static const uint MEASUREMENTS = 256;
static const uint PATH = MEASUREMENTS + 25 * 32;
static const uint PATH_COUNTS = PATH + 192;
static const uint METRICS = PATH + 256;
static const uint MATERIAL_IDS = METRICS + 512 * 28;

uint metricRow(uint id) { return METRICS + id * 28; }

// Verified layered materials (full_pt/colour.hlsli::layered). For each,
// the generic diffuse lookup and the first texture of the layer list
// must agree. A live palette, cutout or non-world family still excludes it.
bool baseLayer(uint id) {
    return id == 36 || id == 51 || id == 64 || id == 97 || id == 98 ||
           id == 220 || id == 274 || id == 321 || id == 325 || id == 359;
}

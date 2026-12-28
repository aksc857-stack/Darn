// SPDX-License-Identifier: GPL-3.0-or-later
// Private capture layout, in bytes. See render/secondary.rs.
static const uint MEASUREMENTS = 256;
static const uint PATH = MEASUREMENTS + 25 * 32;
static const uint PATH_COUNTS = PATH + 192;
static const uint METRICS = PATH + 256;
static const uint MATERIAL_IDS = METRICS + 512 * 24;

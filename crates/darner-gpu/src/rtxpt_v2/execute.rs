//! RTXPT v2 Per-Frame Execution Engine.
//! Runs 100% unmodified NVIDIA RTXPT v1.9.0 in pre-exposed HDR (`middle grey = 0.18`):
//!   - `Mode::Reference`: `PathTracerReference` (unbiased oracle -> straight to output)
//!   - `Mode::Ultra` / `Mode::High`:
//!       1. `SharcTrain` (1/25 sub-sampled) + `SharcResolve`
//!       2. `BuildLayers` (primary/PSR V-buffer + 3-layer decomposition)
//!       3. `PathTracerFill` (1 spp + NEE + SHaRC multi-bounce GI)
//!       4. `DenoiseSpecHitT` (2-pass ping/pong)
//!       5. `PrepareDLSSRRGuides` -> Direct NGX DLSS-RR handoff (ZERO legacy hybrid RR!)

use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use crate::dlss::rr;
use crate::host::{HostList, host, transition};

use super::abi::{
    EnvMapImportanceSamplingParams, EnvMapSceneParams, LIGHT_TYPE_DIRECTIONAL,
    LightsBakerEnvMapParams, NeeatControlData, POLYMORPHIC_LIGHT_SHAPING_BIT,
    PathTracerCameraData, PathTracerConstants, PolymorphicLightInfo, PolymorphicLightInfoEx,
    RageLightClipData, SampleConstants, SharcConstants, SimpleViewConstants,
    make_directional_light, make_rect_as_triangles, make_sphere_light,
};
use super::rage_decode::{f32_to_f16, oct_encode_unorm32};
use super::dumper;
use super::frame_inputs::{self, FrameSnapshot};
use super::lights_baker::{
    ENV_IMP_DIM, ENV_IMP_MIPS, LightsBaker, MAX_BAKER_LIGHTS, MAX_BAKER_PROXIES,
    light_identity_hash,
};
use super::pipelines::{Pipelines, RtPipeline};
use super::rtxdi_pass::RtxdiPass;
use super::resources::{
    DENOISING_LAYER_COUNT, DENOISING_LAYER_STRIDE, FrameResources, MAX_V2_LIGHTS,
    PersistentResources, PROBE_BYTES, RING_SLOTS, SHARC_CAPACITY,
};
use super::root_sig::{
    MAT_TABLES_COUNT, OFF_MAT_TABLES, OFF_REF_ACCUM_UAVS, OFF_SHARC_BINDLESS, OFF_SRV,
    OFF_UAV_DEBUG, OFF_UAV_LAYERS, OFF_UAV_LIGHT_FB, OFF_UAV_OUT, OFF_UAV_PROBE,
    OFF_UAV_RR_GUIDES, RP_MAT_TABLES, RP_MINI_CONSTS, RP_SAMPLE_CBV, RP_SRV_TABLE, RP_UAV_DEBUG,
    RP_UAV_LAYERS, RP_UAV_LIGHT_FB, RP_UAV_OUT, RP_UAV_PROBE, RP_UAV_RR_GUIDES,
    TOTAL_FRAME_DESCRIPTORS,
};
use super::{Mode, PrimarySource, SubSamplingMode};

/// Direct output handed straight to `dlss.rs` (zero legacy `rr::gather()`).
pub(crate) enum FrameOutput {
    /// `Mode::Reference`: unbiased multi-frame accumulated HDR image ready for direct copy / clean upscale.
    Reference { color: ID3D12Resource, accum_count: u32 },
    /// `Mode::Ultra` / `Mode::High`: official NVIDIA `PrepareDLSSRRGuides` textures for direct NGX DLSS-RR.
    DirectRr {
        color: ID3D12Resource,
        depth: ID3D12Resource,
        motion_vectors: ID3D12Resource,
        guides: rr::Guides,
    },
}

/// Fixed-bucket 2.0 m intrusive spatial hash grid for O(N+M) local-vs-LOD light deduplication.
struct SpatialGrid2m {
    heads: [u32; 512],
    positions: Vec<[f32; 3]>,
    next: Vec<u32>,
}

impl Default for SpatialGrid2m {
    fn default() -> Self {
        Self {
            heads: [u32::MAX; 512],
            positions: Vec::with_capacity(256),
            next: Vec::with_capacity(256),
        }
    }
}

impl SpatialGrid2m {
    const MASK: usize = 511;

    #[inline]
    fn bucket(cx: i32, cy: i32, cz: i32) -> usize {
        ((cx.wrapping_mul(73_856_093) ^ cy.wrapping_mul(19_349_663) ^ cz.wrapping_mul(83_492_791))
            as usize)
            & Self::MASK
    }

    fn clear(&mut self) {
        self.heads.fill(u32::MAX);
        self.positions.clear();
        self.next.clear();
    }

    #[inline]
    fn insert(&mut self, p: [f32; 3]) {
        let cx = (p[0] * 0.5).floor() as i32;
        let cy = (p[1] * 0.5).floor() as i32;
        let cz = (p[2] * 0.5).floor() as i32;
        let b = Self::bucket(cx, cy, cz);
        let idx = self.positions.len() as u32;
        self.positions.push(p);
        self.next.push(self.heads[b]);
        self.heads[b] = idx;
    }

    #[inline]
    fn has_within_2m(&self, p: [f32; 3]) -> bool {
        let cx = (p[0] * 0.5).floor() as i32;
        let cy = (p[1] * 0.5).floor() as i32;
        let cz = (p[2] * 0.5).floor() as i32;
        for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    let mut idx = self.heads[Self::bucket(cx + dx, cy + dy, cz + dz)];
                    while idx != u32::MAX {
                        let lp = self.positions[idx as usize];
                        let rx = lp[0] - p[0];
                        let ry = lp[1] - p[1];
                        let rz = lp[2] - p[2];
                        if rx * rx + ry * ry + rz * rz < 4.0 {
                            return true;
                        }
                        idx = self.next[idx as usize];
                    }
                }
            }
        }
        false
    }
}

/// Reusable per-frame CPU scratch buffers for light packing (eliminates per-frame `Vec` allocations).
struct AnalyticLightScratch {
    lights: Vec<PolymorphicLightInfo>,
    lights_ex: Vec<PolymorphicLightInfoEx>,
    hashes: Vec<u64>,
    light_clips: Vec<RageLightClipData>,
    local_grid: SpatialGrid2m,
    lod_cands: Vec<(f32, [f32; 3], usize)>,
    water_params: Vec<f32>,
    water_lights: Vec<(f32, [f32; 12])>,
}

impl Default for AnalyticLightScratch {
    fn default() -> Self {
        Self {
            lights: Vec::with_capacity(512),
            lights_ex: Vec::with_capacity(512),
            hashes: Vec::with_capacity(512),
            light_clips: Vec::with_capacity(512),
            local_grid: SpatialGrid2m::default(),
            lod_cands: Vec::with_capacity(1024),
            water_params: Vec::with_capacity(28 + 128 * 12),
            water_lights: Vec::with_capacity(256),
        }
    }
}

struct Engine {
    pipelines: Pipelines,
    persistent: PersistentResources,
    lights_baker: LightsBaker,
    rtxdi: Option<RtxdiPass>,
    frame_res: Option<FrameResources>,
    frame_index: u32,
    water_frame_index: u32,
    prev_view: Option<SimpleViewConstants>,
    prev_cam_data: Option<PathTracerCameraData>,
    prev_rr_view: Option<rr::View>,
    prev_camera_pos: [f32; 3],
    prev_delta_cam: [f32; 3],
    sharc_origin: Option<[f32; 3]>,
    sharc_ref_pre_exp: f32,
    avg_lum_warmup_frames: u32,
    last_probe_frame: u64,
    last_config_gen: u64,
    last_mode: Mode,
    last_restir_mode: super::RestirMode,
    ref_accum_count: u32,
    ref_prev_cam_pos: [f32; 3],
    ref_prev_cam_dir: [f32; 3],
    water_clock_start: std::time::Instant,
    water_frozen_sec: Option<f32>,
    prev_output_pre_exp: f32,
    // Persistent 4-ring descriptor slices inside GTA VI's live shader-visible `HostHeap`.
    ring_view_heap_ptr: usize,
    ring_base_slots: [u32; RING_SLOTS],
    ring_static_init: [bool; RING_SLOTS],
    ring_per_res_gen: [u64; RING_SLOTS],
    ring_rtxdi_gen: [u64; RING_SLOTS],
    ring_ref_accum_init: [bool; RING_SLOTS],
    per_res_gen: u64,
    water_ring_view_heap_ptr: usize,
    water_ring_base_slots: [u32; RING_SLOTS],
    water_ring_static_init: [bool; RING_SLOTS],
    light_scratch: AnalyticLightScratch,
    shader_stamp: Option<std::time::SystemTime>,
}

static ENGINE: OnceLock<Mutex<Result<Engine, String>>> = OnceLock::new();

fn uav_barrier(res: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: non-owning resource pointer valid through `ResourceBarrier`.
                pResource: unsafe { std::mem::transmute_copy(res) },
            }),
        },
    }
}

fn mat_mul(a: &[[f32; 4]; 4], b: &[[f32; 4]; 4]) -> [[f32; 4]; 4] {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..4).map(|k| a[r][k] * b[k][c]).sum()))
}

fn shift_world_to_view(w2v: &[[f32; 4]; 4], delta: [f32; 3]) -> [[f32; 4]; 4] {
    let mut m = *w2v;
    for c in 0..4 {
        m[3][c] += delta[0] * w2v[0][c] + delta[1] * w2v[1][c] + delta[2] * w2v[2][c];
    }
    m
}

fn build_view_and_camera(view: &rr::View, size: [u32; 2]) -> (SimpleViewConstants, PathTracerCameraData, [f32; 3]) {
    let [w, h] = size;
    let wf = w as f32;
    let hf = h as f32;
    let eye_world = view.eye_position();
    // GTA VI's `SceneBVH` TLAS is in camera-relative coordinates (`origin = (0, 0, 0)`), and
    // `view.world_to_view` / `view.view_to_world` are already camera-relative rotation matrices!
    let w2v = view.world_to_view;
    let v2w = view.view_to_world;

    let mut proj_jit = view.projection;
    proj_jit[2][0] = view.jitter[0];
    proj_jit[2][1] = view.jitter[1];

    let w2c_no_off = mat_mul(&w2v, &view.projection);
    let c2w_no_off = mat_mul(&view.inverse_projection, &v2w);
    let w2c = mat_mul(&w2v, &proj_jit);

    let simple = SimpleViewConstants {
        mat_world_to_view: w2v,
        mat_view_to_clip: proj_jit,
        mat_world_to_clip: w2c,
        mat_world_to_clip_no_offset: w2c_no_off,
        mat_clip_to_world_no_offset: c2w_no_off,
        viewport_origin: [0.0, 0.0],
        viewport_size: [wf, hf],
        viewport_size_inv: [1.0 / wf, 1.0 / hf],
        pixel_offset: [-0.5 * wf * view.jitter[0], 0.5 * hf * view.jitter[1]],
        clip_to_window_scale: [0.5 * wf, -0.5 * hf],
        clip_to_window_bias: [0.5 * wf, 0.5 * hf],
    };

    // Exact match to `PathTracerHelpers.hlsli::ComputeNonNormalizedRayDirPinhole`:
    //   `rayDir = ndc.x * CameraU + ndc.y * CameraV + CameraW`
    let inv_sx = if view.scale[0].abs() > 1e-6 { 1.0 / view.scale[0] } else { 1.0 };
    let inv_sy = if view.scale[1].abs() > 1e-6 { 1.0 / view.scale[1] } else { 1.0 };
    let cam_u = [v2w[0][0] * inv_sx, v2w[0][1] * inv_sx, v2w[0][2] * inv_sx];
    let cam_v = [v2w[1][0] * inv_sy, v2w[1][1] * inv_sy, v2w[1][2] * inv_sy];
    let cam_w = [-v2w[2][0], -v2w[2][1], -v2w[2][2]];
    let pixel_spread = (2.0 * inv_sy / hf.max(1.0)).atan();

    let camera = PathTracerCameraData {
        pos_w: [0.0, 0.0, 0.0], // Camera-relative TLAS origin
        near_z: 0.05,
        direction_w: cam_w,
        pixel_cone_spread_angle: pixel_spread,
        camera_u: cam_u,
        far_z: 50_000.0,
        camera_v: cam_v,
        focal_distance: 1.0,
        camera_w: cam_w,
        aspect_ratio: wf / hf.max(1.0),
        viewport_size: [w, h],
        aperture_radius: 0.0,
        _padding0: 0.0,
        jitter: [-0.5 * wf * view.jitter[0], -0.5 * hf * view.jitter[1]],
        _padding1: 0.0,
        _padding2: 0.0,
    };

    (simple, camera, eye_world)
}

/// Builds GTA VI's per-light clip-plane, finite-range (`r_max`), and rect barn-door descriptor
/// (`2561af9577c47289.compute.hlsl:5751-5815, 6155-6164, 6706-6756`) when any shaping is active.
fn make_rage_light_clip(
    pl: &super::rage_decode::RageLocalLight,
    pos_unshifted: [f32; 3],
    hw: f32,
    hh: f32,
) -> Option<RageLightClipData> {
    let has_clips = pl.clip_planes > 0;
    let inv_rmax_sq = if pl.r_max.is_finite() && pl.r_max > 0.1 && pl.r_max < 350.0 {
        1.0 / (pl.r_max * pl.r_max)
    } else {
        0.0
    };
    let has_barn = pl.kind == 3
        && hw > 0.01
        && hh > 0.01
        && pl.barn_doors.iter().all(|v| v.is_finite())
        && (pl.barn_doors[0].abs() > 1e-4 || pl.barn_doors[2].abs() > 1e-4);
    let is_ped_only = (pl.flags_r18 & 0x0002_0000) != 0;
    let has_owner_skip = (pl.owner_key53 & 0x8000_0000) != 0
        && (pl.owner_key52 != 0 || (pl.owner_key53 & 0x7FFF_FFFF) != 0x001F_FFFF);
    let shadow_near_bias = if pl.shadow_near_bias.is_finite() && pl.shadow_near_bias > 0.0 {
        pl.shadow_near_bias.min(0.5)
    } else {
        0.0
    };
    if !has_clips && inv_rmax_sq <= 0.0 && !has_barn && !is_ped_only && !has_owner_skip && shadow_near_bias <= 1e-4 {
        return None;
    }
    let ax = pl.tangent_a;
    let d = pl.dir;
    // Exact GTA VI `axisC = cross(dir, axisA)` (`2561af9577c47289.compute.hlsl:5730-5738`).
    let c_raw = [
        d[1] * ax[2] - d[2] * ax[1],
        d[2] * ax[0] - d[0] * ax[2],
        d[0] * ax[1] - d[1] * ax[0],
    ];
    let cl = (c_raw[0] * c_raw[0] + c_raw[1] * c_raw[1] + c_raw[2] * c_raw[2]).sqrt().max(1e-6);
    let ac = [c_raw[0] / cl, c_raw[1] / cl, c_raw[2] / cl];
    Some(RageLightClipData {
        clip_planes: pl.clip_plane_data,
        light_pos_inv_rmax_sq: [pos_unshifted[0], pos_unshifted[1], pos_unshifted[2], inv_rmax_sq],
        meta: [
            u32::from(pl.clip_planes.min(4)),
            u32::from(pl.clip_invert),
            u32::from(pl.kind) | if is_ped_only { 0x100 } else { 0 },
            u32::from(has_barn),
        ],
        axis_a_hw: [ax[0], ax[1], ax[2], hw],
        axis_c_hh: [ac[0], ac[1], ac[2], hh],
        barn_doors: if has_barn { pl.barn_doors } else { [0.0; 4] },
        owner_keys_bias: [
            pl.owner_key52,
            pl.owner_key53,
            shadow_near_bias.to_bits(),
            u32::from(has_owner_skip),
        ],
    })
}

/// Attaches a 1-based `t_RageLightClips` index to `PolymorphicLightInfoEx::ies_profile_index`.
/// Ensures `POLYMORPHIC_LIGHT_SHAPING_ENABLE_BIT` is set (with an all-pass omnidirectional cone
/// `-2.0..=-1.5` for non-spot lights) so unmodified upstream `LightSampler::LoadLight` loads
/// `LightsExBuffer` and `RTXDI` `PackCompactInfo` preserves `Extended` with zero upstream edits.
fn attach_clip_index(
    l: &mut PolymorphicLightInfo,
    lx: &mut PolymorphicLightInfoEx,
    clip_idx_plus_one: u32,
    fallback_axis: [f32; 3],
) {
    if clip_idx_plus_one == 0 {
        return;
    }
    lx.ies_profile_index = clip_idx_plus_one;
    if (l.color_type_and_flags & POLYMORPHIC_LIGHT_SHAPING_BIT) == 0 {
        l.color_type_and_flags |= POLYMORPHIC_LIGHT_SHAPING_BIT;
        lx.primary_axis = oct_encode_unorm32(fallback_axis);
        lx.cos_cone_angle_and_softness =
            u32::from(f32_to_f16(-2.0)) | (u32::from(f32_to_f16(0.5)) << 16);
    }
}

/// Collects GTA VI's live directional sun + local point/spot/rect lights into upstream RTXPT
/// `PolymorphicLightInfo` / `PolymorphicLightInfoEx` arrays plus deterministic 64-bit world-space
/// identity hashes and optional per-light GTA VI clip-plane / range / barn-door descriptors,
/// reusing `scratch` buffers across frames for zero steady-state allocations.
fn build_analytic_lights_into(
    scratch: &mut AnalyticLightScratch,
    snap: &FrameSnapshot,
    eye_world: [f32; 3],
    pre_exposure: f32,
    cloud_base: f32,
) {
    scratch.lights.clear();
    scratch.lights_ex.clear();
    scratch.hashes.clear();
    scratch.light_clips.clear();
    scratch.local_grid.clear();
    scratch.lod_cands.clear();
    let lights = &mut scratch.lights;
    let lights_ex = &mut scratch.lights_ex;
    let hashes = &mut scratch.hashes;
    let light_clips = &mut scratch.light_clips;
    let local_grid = &mut scratch.local_grid;
    let lod_cands = &mut scratch.lod_cands;

    const SUN_DIST: f32 = 600.0;
    let sun_raw = snap.sun_dir_to;
    let sun_len = (sun_raw[0] * sun_raw[0] + sun_raw[1] * sun_raw[1] + sun_raw[2] * sun_raw[2]).sqrt();
    let sun_dir = if sun_len > 1e-4 {
        [sun_raw[0] / sun_len, sun_raw[1] / sun_len, sun_raw[2] / sun_len]
    } else {
        sun_raw
    };
    if snap.sun_valid && sun_len > 1e-4 && sun_dir[2] > -0.05 && snap.sun_radiance_si.iter().any(|&v| v > 1e-5) {
        let half_ang = snap.sun_half_angle_rad.clamp(0.00465, 0.05);
        let sun_radius = (SUN_DIST * half_ang.sin()).clamp(1.5, 60.0);
        let sin_th2 = (sun_radius / SUN_DIST) * (sun_radius / SUN_DIST);
        let cos_th = (1.0 - sin_th2).max(0.0).sqrt();
        let solid_angle = 2.0 * std::f32::consts::PI * (1.0 - cos_th);
        let inv_omega = 1.0 / solid_angle.max(1e-7);
        let trans = if snap.sun_trans_rgb.iter().any(|&v| v > 1e-4) {
            snap.sun_trans_rgb
        } else {
            [1.0, 1.0, 1.0]
        };
        let rad = [
            (snap.sun_radiance_si[0] * trans[0] * pre_exposure * cloud_base * inv_omega).max(0.0),
            (snap.sun_radiance_si[1] * trans[1] * pre_exposure * cloud_base * inv_omega).max(0.0),
            (snap.sun_radiance_si[2] * trans[2] * pre_exposure * cloud_base * inv_omega).max(0.0),
        ];
        let sun_center = [sun_dir[0] * SUN_DIST, sun_dir[1] * SUN_DIST, sun_dir[2] * SUN_DIST];
        let (l, lx) = make_sphere_light(sun_center, sun_radius, rad, None);
        lights.push(l);
        lights_ex.push(lx);
        hashes.push(0x554E_0000_0000_0001u64);
    }

    let eye_len2 = eye_world[0] * eye_world[0] + eye_world[1] * eye_world[1] + eye_world[2] * eye_world[2];
    let cam_shift = snap.local_lights_copy_eye.and_then(|copy_eye| {
        let s = [
            copy_eye[0] - eye_world[0],
            copy_eye[1] - eye_world[1],
            copy_eye[2] - eye_world[2],
        ];
        let s2 = s[0] * s[0] + s[1] * s[1] + s[2] * s[2];
        (s2.is_finite() && s2 < 2500.0).then_some(s)
    });
    for pl in &snap.local_lights {
        if lights.len() + 4 >= MAX_V2_LIGHTS {
            break;
        }
        let raw_d2 = pl.pos_raw[0] * pl.pos_raw[0] + pl.pos_raw[1] * pl.pos_raw[1] + pl.pos_raw[2] * pl.pos_raw[2];
        let is_world_pos = eye_len2 > 250_000.0 && {
            let d = [
                pl.pos_raw[0] - eye_world[0],
                pl.pos_raw[1] - eye_world[1],
                pl.pos_raw[2] - eye_world[2],
            ];
            d[0] * d[0] + d[1] * d[1] + d[2] * d[2] < raw_d2
        };
        let mut pos_rel = if is_world_pos {
            [
                pl.pos_raw[0] - eye_world[0],
                pl.pos_raw[1] - eye_world[1],
                pl.pos_raw[2] - eye_world[2],
            ]
        } else if let Some(shift) = cam_shift {
            // Re-anchor GTA VI's camera-relative 512B light position from `copy_eye` (2-frame
            // async readback) into the current frame: `(P_world - copy_eye) + (copy_eye - eye_world)`
            // == `P_world - eye_world`. Eliminates bulb drift into walls/lampshades AND keeps
            // `world_pos` / `light_identity_hash` 100% invariant during 3rd-person camera orbit!
            [
                pl.pos_raw[0] + shift[0],
                pl.pos_raw[1] + shift[1],
                pl.pos_raw[2] + shift[2],
            ]
        } else {
            pl.pos_raw
        };
        let dist2 = pos_rel[0] * pos_rel[0] + pos_rel[1] * pos_rel[1] + pos_rel[2] * pos_rel[2];
        if !dist2.is_finite() || dist2 > 350.0 * 350.0 || dist2 < 0.04 {
            continue;
        }
        let pos_unshifted = pos_rel;
        local_grid.insert(pos_unshifted);
        if pl.kind == 1 && pl.emitter_shift > 1e-4 {
            pos_rel[0] += pl.dir[0] * pl.emitter_shift;
            pos_rel[1] += pl.dir[1] * pl.emitter_shift;
            pos_rel[2] += pl.dir[2] * pl.emitter_shift;
        }
        let world_pos = [
            pos_rel[0] + eye_world[0],
            pos_rel[1] + eye_world[1],
            pos_rel[2] + eye_world[2],
        ];
        let w58 = if pl.w58.is_finite() && pl.w58 > 0.0 { pl.w58 } else { 1.0 };
        let r_proxy = if pl.radius.is_finite() { pl.radius.clamp(0.015, 0.85) } else { 0.035 };
        let r_raw = if pl.raw_radius.is_finite() && pl.raw_radius > 1e-4 { pl.raw_radius } else { r_proxy };
        let rect_hw = if pl.kind == 3 && pl.hs_lo > 0.01 && pl.hs_hi > 0.01 { pl.hs_lo.clamp(0.01, 50.0) } else { 0.0 };
        let rect_hh = if pl.kind == 3 && pl.hs_lo > 0.01 && pl.hs_hi > 0.01 { pl.hs_hi.clamp(0.01, 50.0) } else { 0.0 };
        let clip_idx_plus_one = if let Some(clip) = make_rage_light_clip(pl, pos_unshifted, rect_hw, rect_hh) {
            light_clips.push(clip);
            light_clips.len() as u32
        } else {
            0
        };
        match pl.kind {
            3 if pl.hs_lo > 0.01 && pl.hs_hi > 0.01 => {
                let hw = rect_hw;
                let hh = rect_hh;
                let scale = (w58 / std::f32::consts::PI) * pre_exposure;
                let rad = pl.color_intensity.map(|v| (v * scale).clamp(0.0, 50_000.0));
                for (sub, (mut l, mut lx)) in make_rect_as_triangles(pos_rel, pl.tangent_a, pl.dir, hw, hh, rad).into_iter().enumerate() {
                    attach_clip_index(&mut l, &mut lx, clip_idx_plus_one, pl.dir);
                    lights.push(l);
                    lights_ex.push(lx);
                    hashes.push(light_identity_hash(u32::from(pl.kind), world_pos, sub as u32));
                }
            }
            1 => {
                let scale = ((w58 * r_raw * r_raw) / (std::f32::consts::PI * r_proxy * r_proxy)) * pre_exposure;
                let rad = pl.color_intensity.map(|v| (v * scale).clamp(0.0, 50_000.0));
                let spot = (pl.outer_cos.is_finite() && pl.outer_cos > -0.95 && pl.outer_cos < 0.995).then(|| {
                    let outer_c = pl.outer_cos.clamp(-0.99, 0.995);
                    let inner_c = if pl.inner_cos.is_finite() {
                        pl.inner_cos.clamp((outer_c + 1e-3).min(1.0), 1.0)
                    } else {
                        (outer_c + 1e-3).min(1.0)
                    };
                    (pl.dir, outer_c, inner_c)
                });
                let (mut l, mut lx) = make_sphere_light(pos_rel, r_proxy, rad, spot);
                attach_clip_index(&mut l, &mut lx, clip_idx_plus_one, pl.dir);
                lights.push(l);
                lights_ex.push(lx);
                hashes.push(light_identity_hash(u32::from(pl.kind), world_pos, 0));
            }
            2 if pl.shadow_hi > r_proxy * 1.5 && pl.shadow_hi > 0.05 => {
                // GTA VI capsule/tube light (`07c93bfb77fecebb.compute.hlsl:1926-2084`):
                // emit N flux-conserving spheres along `pl.dir` over `[-0.5 * L, +0.5 * L]`
                // so fluorescent/tube fixtures cast true elongated 360-degree soft shadows.
                let len = pl.shadow_hi.clamp(0.05, 8.0);
                let r_seg = r_proxy.clamp(0.02, 0.35);
                let segs = ((len / (2.0 * r_seg)).ceil() as usize).clamp(2, 4);
                let scale = ((w58 * r_raw * r_raw) / (std::f32::consts::PI * r_seg * r_seg * segs as f32)) * pre_exposure;
                let rad = pl.color_intensity.map(|v| (v * scale).clamp(0.0, 50_000.0));
                for k in 0..segs {
                    let t = (((k as f32 + 0.5) / segs as f32) - 0.5) * len;
                    let c = [
                        pos_rel[0] + pl.dir[0] * t,
                        pos_rel[1] + pl.dir[1] * t,
                        pos_rel[2] + pl.dir[2] * t,
                    ];
                    let (mut l, mut lx) = make_sphere_light(c, r_seg, rad, None);
                    attach_clip_index(&mut l, &mut lx, clip_idx_plus_one, pl.dir);
                    lights.push(l);
                    lights_ex.push(lx);
                    hashes.push(light_identity_hash(u32::from(pl.kind), world_pos, k as u32));
                }
            }
            0 | 2 | 3 => {
                let scale = ((w58 * r_raw * r_raw) / (std::f32::consts::PI * r_proxy * r_proxy)) * pre_exposure;
                let rad = pl.color_intensity.map(|v| (v * scale).clamp(0.0, 50_000.0));
                let (mut l, mut lx) = make_sphere_light(pos_rel, r_proxy, rad, None);
                attach_clip_index(&mut l, &mut lx, clip_idx_plus_one, pl.dir);
                lights.push(l);
                lights_ex.push(lx);
                hashes.push(light_identity_hash(u32::from(pl.kind), world_pos, 0));
            }
            _ => {}
        }
    }

    // 2b. GTA VI 92-byte Distant LOD Lights (`b0f711280e298008`): illuminates distant props beyond
    //     the ~76 m near local-light cutoff (e.g. 137.5 m orange dock pilings in `night-deck`).
    if !snap.lod_lights.is_empty() && lights.len() + 4 < MAX_V2_LIGHTS {
        let lod_shift = snap.lod_lights_copy_eye.and_then(|copy_eye| {
            let s = [
                copy_eye[0] - eye_world[0],
                copy_eye[1] - eye_world[1],
                copy_eye[2] - eye_world[2],
            ];
            let s2 = s[0] * s[0] + s[1] * s[1] + s[2] * s[2];
            (s2.is_finite() && s2 < 2500.0).then_some(s)
        });
        for (ll_idx, ll) in snap.lod_lights.iter().enumerate() {
            let raw_d2 = ll.pos_raw[0] * ll.pos_raw[0] + ll.pos_raw[1] * ll.pos_raw[1] + ll.pos_raw[2] * ll.pos_raw[2];
            let is_world_pos = eye_len2 > 250_000.0 && {
                let d = [
                    ll.pos_raw[0] - eye_world[0],
                    ll.pos_raw[1] - eye_world[1],
                    ll.pos_raw[2] - eye_world[2],
                ];
                d[0] * d[0] + d[1] * d[1] + d[2] * d[2] < raw_d2
            };
            let pos_rel = if is_world_pos {
                [
                    ll.pos_raw[0] - eye_world[0],
                    ll.pos_raw[1] - eye_world[1],
                    ll.pos_raw[2] - eye_world[2],
                ]
            } else if let Some(shift) = lod_shift {
                [
                    ll.pos_raw[0] + shift[0],
                    ll.pos_raw[1] + shift[1],
                    ll.pos_raw[2] + shift[2],
                ]
            } else {
                ll.pos_raw
            };
            let dist2 = pos_rel[0] * pos_rel[0] + pos_rel[1] * pos_rel[1] + pos_rel[2] * pos_rel[2];
            if !dist2.is_finite() || dist2 > 280.0 * 280.0 || dist2 < 1.0 {
                continue;
            }
            // Deduplicate against already-emitted 512B local lights within 2.0 m in O(1).
            if local_grid.has_within_2m(pos_rel) {
                continue;
            }
            let lum = (ll.color_intensity[0] * 0.2126
                + ll.color_intensity[1] * 0.7152
                + ll.color_intensity[2] * 0.0722)
                .max(0.0);
            let score = (lum * ll.range) / (dist2 + 100.0);
            lod_cands.push((score, pos_rel, ll_idx));
        }
        const MAX_LOD_LIGHTS: usize = 384;
        if lod_cands.len() > MAX_LOD_LIGHTS {
            lod_cands.select_nth_unstable_by(MAX_LOD_LIGHTS, |a, b| b.0.total_cmp(&a.0));
            lod_cands.truncate(MAX_LOD_LIGHTS);
        }
        for &(_, pos_rel, ll_idx) in lod_cands.iter() {
            if lights.len() + 2 >= MAX_V2_LIGHTS {
                break;
            }
            let ll = &snap.lod_lights[ll_idx];
            let r_proxy: f32 = 0.08;
            let scale = (1.0 / (std::f32::consts::PI * r_proxy * r_proxy)) * pre_exposure;
            let rad = ll.color_intensity.map(|v| (v * scale).clamp(0.0, 50_000.0));
            let spot = ll.is_spot.then(|| {
                let outer_c = if ll.cos_outer.is_finite() {
                    ll.cos_outer.clamp(-0.99, 0.995)
                } else {
                    0.0
                };
                let inner_c = if ll.cos_inner.is_finite() {
                    ll.cos_inner.clamp((outer_c + 1e-3).min(1.0), 1.0)
                } else {
                    (outer_c + 1e-3).min(1.0)
                };
                (ll.dir, outer_c, inner_c)
            });
            let (mut l, mut lx) = make_sphere_light(pos_rel, r_proxy, rad, spot);
            let inv_rmax_sq = 1.0 / (ll.range * ll.range).max(0.25);
            let mut clip_planes = [[0.0f32; 4]; 4];
            let clip_cnt = if ll.has_clip_plane {
                clip_planes[0] = ll.clip_plane;
                1u32
            } else {
                0u32
            };
            light_clips.push(RageLightClipData {
                clip_planes,
                light_pos_inv_rmax_sq: [pos_rel[0], pos_rel[1], pos_rel[2], inv_rmax_sq],
                meta: [clip_cnt, 0, u32::from(ll.is_spot), 0],
                axis_a_hw: [0.0; 4],
                axis_c_hh: [0.0; 4],
                barn_doors: [0.0; 4],
                owner_keys_bias: [0, 0, 0, 0],
            });
            attach_clip_index(&mut l, &mut lx, light_clips.len() as u32, ll.dir);
            let world_pos = [
                pos_rel[0] + eye_world[0],
                pos_rel[1] + eye_world[1],
                pos_rel[2] + eye_world[2],
            ];
            lights.push(l);
            lights_ex.push(lx);
            hashes.push(light_identity_hash(16 + u32::from(ll.is_spot), world_pos, 0));
        }
    }

    if lights.is_empty() {
        let dir = [0.3f32, -0.5, 0.81];
        let dlen = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
        let sun_center = [dir[0] / dlen * SUN_DIST, dir[1] / dlen * SUN_DIST, dir[2] / dlen * SUN_DIST];
        let (l, lx) = make_sphere_light(sun_center, 3.0, [2.0, 1.9, 1.7], None);
        let _ = (LIGHT_TYPE_DIRECTIONAL, make_directional_light);
        lights.push(l);
        lights_ex.push(lx);
        hashes.push(0x554E_0000_0000_0002u64);
    }
}

#[cfg(test)]
fn build_analytic_lights(
    snap: &FrameSnapshot,
    eye_world: [f32; 3],
    pre_exposure: f32,
    cloud_base: f32,
) -> (
    Vec<PolymorphicLightInfo>,
    Vec<PolymorphicLightInfoEx>,
    Vec<u64>,
    Vec<RageLightClipData>,
) {
    let mut scratch = AnalyticLightScratch::default();
    build_analytic_lights_into(&mut scratch, snap, eye_world, pre_exposure, cloud_base);
    (scratch.lights, scratch.lights_ex, scratch.hashes, scratch.light_clips)
}

#[allow(dead_code)]
fn build_lights(
    snap: &FrameSnapshot,
    eye_world: [f32; 3],
    pre_exposure: f32,
    cloud_base: f32,
) -> (
    NeeatControlData,
    Vec<PolymorphicLightInfo>,
    Vec<PolymorphicLightInfoEx>,
    Vec<u32>,
    Vec<u32>,
) {
    let mut lights = Vec::with_capacity(256);
    let mut lights_ex = Vec::with_capacity(256);
    // Relative importance weight per emitted light (used to fill unbiased NEEAT global proxy buckets).
    let mut weights: Vec<f32> = Vec::with_capacity(256);
    let mut has_sun = false;

    // 1. Directional Sun -> distant physical `kSphere` emitter at 5,000 m so unmodified
    // `RTXPT-v2/Rtxpt/Shaders/PathTracer/PathTracerNEE.hlsli` (which computes `lightSample.Position - posW`)
    // traces exact parallel sun rays (`TMax ~ 5,000 m > 250 m`) and triggers volumetric cloud shadows!
    // (Note: upstream `DirectionalLight::CalcSample` stores a unit vector in `Position` intended for
    // RTXDI's `kDirectional` branch, which `PathTracerNEE.hlsli` does not special-case.)
    const SUN_DIST: f32 = 600.0;
    let sun_raw = snap.sun_dir_to;
    let sun_len = (sun_raw[0] * sun_raw[0] + sun_raw[1] * sun_raw[1] + sun_raw[2] * sun_raw[2]).sqrt();
    let sun_dir = if sun_len > 1e-4 {
        [sun_raw[0] / sun_len, sun_raw[1] / sun_len, sun_raw[2] / sun_len]
    } else {
        sun_raw
    };
    if snap.sun_valid && sun_len > 1e-4 && sun_dir[2] > -0.05 && snap.sun_radiance_si.iter().any(|&v| v > 1e-5) {
        let half_ang = snap.sun_half_angle_rad.clamp(0.00465, 0.05);
        let sun_radius = (SUN_DIST * half_ang.sin()).clamp(1.5, 60.0);
        let sin_th2 = (sun_radius / SUN_DIST) * (sun_radius / SUN_DIST);
        let cos_th = (1.0 - sin_th2).max(0.0).sqrt();
        let solid_angle = 2.0 * std::f32::consts::PI * (1.0 - cos_th);
        let inv_omega = 1.0 / solid_angle.max(1e-7);
        let trans = if snap.sun_trans_rgb.iter().any(|&v| v > 1e-4) {
            snap.sun_trans_rgb
        } else {
            [1.0, 1.0, 1.0]
        };
        let rad = [
            (snap.sun_radiance_si[0] * trans[0] * pre_exposure * cloud_base * inv_omega).max(0.0),
            (snap.sun_radiance_si[1] * trans[1] * pre_exposure * cloud_base * inv_omega).max(0.0),
            (snap.sun_radiance_si[2] * trans[2] * pre_exposure * cloud_base * inv_omega).max(0.0),
        ];
        let sun_center = [sun_dir[0] * SUN_DIST, sun_dir[1] * SUN_DIST, sun_dir[2] * SUN_DIST];
        let (l, lx) = make_sphere_light(sun_center, sun_radius, rad, None);
        lights.push(l);
        lights_ex.push(lx);
        weights.push(1.0); // Sun receives its own balanced share below so both indoor & outdoor scenes stay low-variance.
        has_sun = true;
    }

    // 2. GTA VI 512B Local Lights (camera-relative positions -> unmodified `kSphere` & `kTriangle`).
    // Exact physical radiance conversion verified in GTA VI `2561af9577c47289.compute.hlsl`:
    //   - `kind == 3` (Rect): `L = I * w58 / PI`
    //   - `kind == 0/1/2` (Point/Spot/Capsule): `L = I * (w58 * r_raw^2) / (PI * r_proxy^2)`
    let eye_len2 = eye_world[0] * eye_world[0] + eye_world[1] * eye_world[1] + eye_world[2] * eye_world[2];
    let cam_shift = snap.local_lights_copy_eye.and_then(|copy_eye| {
        let s = [
            copy_eye[0] - eye_world[0],
            copy_eye[1] - eye_world[1],
            copy_eye[2] - eye_world[2],
        ];
        let s2 = s[0] * s[0] + s[1] * s[1] + s[2] * s[2];
        (s2.is_finite() && s2 < 2500.0).then_some(s)
    });
    for pl in &snap.local_lights {
        if lights.len() + 4 >= MAX_V2_LIGHTS {
            break;
        }
        let raw_d2 = pl.pos_raw[0] * pl.pos_raw[0] + pl.pos_raw[1] * pl.pos_raw[1] + pl.pos_raw[2] * pl.pos_raw[2];
        let is_world_pos = eye_len2 > 250_000.0 && {
            let d = [
                pl.pos_raw[0] - eye_world[0],
                pl.pos_raw[1] - eye_world[1],
                pl.pos_raw[2] - eye_world[2],
            ];
            d[0] * d[0] + d[1] * d[1] + d[2] * d[2] < raw_d2
        };
        let mut pos_rel = if is_world_pos {
            [
                pl.pos_raw[0] - eye_world[0],
                pl.pos_raw[1] - eye_world[1],
                pl.pos_raw[2] - eye_world[2],
            ]
        } else if let Some(shift) = cam_shift {
            // Re-anchor GTA VI's camera-relative 512B light position from `copy_eye` (2-frame
            // async readback) into the current frame: `(P_world - copy_eye) + (copy_eye - eye_world)`
            // == `P_world - eye_world`. Eliminates bulb drift into walls/lampshades AND keeps
            // `world_pos` / `light_identity_hash` 100% invariant during 3rd-person camera orbit!
            [
                pl.pos_raw[0] + shift[0],
                pl.pos_raw[1] + shift[1],
                pl.pos_raw[2] + shift[2],
            ]
        } else {
            pl.pos_raw
        };
        let dist2 = pos_rel[0] * pos_rel[0] + pos_rel[1] * pos_rel[1] + pos_rel[2] * pos_rel[2];
        if !dist2.is_finite() || dist2 > 350.0 * 350.0 || dist2 < 0.04 {
            continue;
        }
        if pl.kind == 1 && pl.emitter_shift > 1e-4 {
            pos_rel[0] += pl.dir[0] * pl.emitter_shift;
            pos_rel[1] += pl.dir[1] * pl.emitter_shift;
            pos_rel[2] += pl.dir[2] * pl.emitter_shift;
        }
        let w58 = if pl.w58.is_finite() && pl.w58 > 0.0 { pl.w58 } else { 1.0 };
        let r_proxy = if pl.radius.is_finite() { pl.radius.clamp(0.015, 0.85) } else { 0.035 };
        let r_raw = if pl.raw_radius.is_finite() && pl.raw_radius > 1e-4 { pl.raw_radius } else { r_proxy };
        let luma_i = 0.2126 * pl.color_intensity[0] + 0.7152 * pl.color_intensity[1] + 0.0722 * pl.color_intensity[2];
        let dist_atten = 1.0 / (dist2 + 0.5);
        match pl.kind {
            3 if pl.hs_lo > 0.01 && pl.hs_hi > 0.01 => {
                // Rect area light -> exact pair of unmodified `kTriangle` emitters (`L = I * w58 / PI`).
                let hw = pl.hs_lo.clamp(0.01, 50.0);
                let hh = pl.hs_hi.clamp(0.01, 50.0);
                let scale = (w58 / std::f32::consts::PI) * pre_exposure;
                let rad = pl.color_intensity.map(|v| (v * scale).clamp(0.0, 50_000.0));
                let flux_w = (luma_i * w58 * (2.0 * hw * hh) * dist_atten).max(1e-4);
                for (l, lx) in make_rect_as_triangles(pos_rel, pl.tangent_a, pl.dir, hw, hh, rad) {
                    lights.push(l);
                    lights_ex.push(lx);
                    weights.push(flux_w);
                }
            }
            1 => {
                // Spot -> shaped sphere emitter with exact GTA VI outer/inner cone angles.
                let scale = ((w58 * r_raw * r_raw) / (std::f32::consts::PI * r_proxy * r_proxy)) * pre_exposure;
                let rad = pl.color_intensity.map(|v| (v * scale).clamp(0.0, 50_000.0));
                let spot = (pl.outer_cos.is_finite() && pl.outer_cos > -0.95 && pl.outer_cos < 0.995).then(|| {
                    let outer_c = pl.outer_cos.clamp(-0.99, 0.995);
                    let inner_c = if pl.inner_cos.is_finite() {
                        pl.inner_cos.clamp((outer_c + 1e-3).min(1.0), 1.0)
                    } else {
                        (outer_c + 1e-3).min(1.0)
                    };
                    (pl.dir, outer_c, inner_c)
                });
                let (l, lx) = make_sphere_light(pos_rel, r_proxy, rad, spot);
                lights.push(l);
                lights_ex.push(lx);
                weights.push((luma_i * w58 * r_raw * r_raw * dist_atten).max(1e-4));
            }
            0 | 2 | 3 => {
                // Point / capsule / fallback small rect -> physical sphere emitter conserving flux.
                let scale = ((w58 * r_raw * r_raw) / (std::f32::consts::PI * r_proxy * r_proxy)) * pre_exposure;
                let rad = pl.color_intensity.map(|v| (v * scale).clamp(0.0, 50_000.0));
                let (l, lx) = make_sphere_light(pos_rel, r_proxy, rad, None);
                lights.push(l);
                lights_ex.push(lx);
                weights.push((luma_i * w58 * r_raw * r_raw * dist_atten).max(1e-4));
            }
            _ => {}
        }
    }

    // Fallback distant sun if scene hasn't published lighting buffers yet on frame 0.
    if lights.is_empty() {
        let dir = [0.3f32, -0.5, 0.81];
        let dlen = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
        let sun_center = [dir[0] / dlen * SUN_DIST, dir[1] / dlen * SUN_DIST, dir[2] / dlen * SUN_DIST];
        let (l, lx) = make_sphere_light(sun_center, 3.0, [2.0, 1.9, 1.7], None);
        let _ = (LIGHT_TYPE_DIRECTIONAL, make_directional_light);
        lights.push(l);
        lights_ex.push(lx);
        weights.push(1.0);
        has_sun = true;
    }

    // Build exact unbiased importance-weighted NEEAT global proxy buckets (`MAX_V2_PROXIES = 4096`):
    // - Every light gets >= 1 bucket (`pdf = proxy_counters[i] / total_proxies` is 100% exact).
    // - Use sub-linear power compression (`w^0.35`) with a per-light cap so an occluded super-bright
    //   outdoor/hallway light behind a wall can never starve visible interior lamps (e.g. motel bedside lamp).
    let n = lights.len();
    let target_total = super::resources::MAX_V2_PROXIES.min(2048).max(n);
    let mut proxy_counters = vec![1u32; n];
    let extra = target_total.saturating_sub(n);
    if extra > 0 {
        let distribute = |indices: std::ops::Range<usize>, budget: usize, counters: &mut [u32]| {
            let count = indices.len();
            if count == 0 || budget == 0 {
                return;
            }
            let max_each = ((budget as f32) * 0.18).ceil().max(1.0) as usize;
            let comp: Vec<f32> = indices.clone().map(|i| weights[i].max(1e-4).powf(0.35)).collect();
            let sum: f32 = comp.iter().copied().sum::<f32>().max(1e-6);
            let mut rem = budget;
            for (k, i) in indices.clone().enumerate() {
                let add = (((comp[k] / sum) * (budget as f32)).floor() as usize).min(max_each).min(rem);
                counters[i] += add as u32;
                rem -= add;
            }
            // Spread any leftover slots round-robin across the highest-weighted lights below the cap.
            let mut order: Vec<usize> = indices.collect();
            order.sort_by(|&a, &b| weights[b].total_cmp(&weights[a]));
            let mut cursor = 0usize;
            while rem > 0 {
                let i = order[cursor % count];
                counters[i] += 1;
                rem -= 1;
                cursor += 1;
            }
        };
        if has_sun && n > 1 {
            let sun_extra = extra / 2;
            proxy_counters[0] += sun_extra as u32;
            distribute(1..n, extra - sun_extra, &mut proxy_counters);
        } else {
            distribute(0..n, extra, &mut proxy_counters);
        }
    }
    let total_proxies: u32 = proxy_counters.iter().copied().sum();
    let mut proxy_indices = Vec::with_capacity(total_proxies as usize);
    for (i, &cnt) in proxy_counters.iter().enumerate() {
        for _ in 0..cnt {
            proxy_indices.push(i as u32);
        }
    }

    let mut ctrl = NeeatControlData::default();
    ctrl.total_light_count = n as u32;
    ctrl.analytic_light_count = n as u32;
    ctrl.sampling_proxy_count = total_proxies;
    ctrl.historic_total_light_count = n as u32;
    ctrl.importance_sampling_type = 0;
    ctrl.temporal_feedback_required = 0;
    ctrl.last_frame_temporal_feedback_available = 0;
    ctrl.last_frame_local_samples_available = 0;
    ctrl.local_to_global_sample_ratio = 0.0;
    ctrl.global_feedback_use_weight = 0.0;

    (ctrl, lights, lights_ex, proxy_counters, proxy_indices)
}

pub(super) fn write_null_tex2d_srv(device: &ID3D12Device, at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
        },
    };
    // SAFETY: valid device and heap slot.
    unsafe { device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at) };
}

pub(super) fn write_null_raw_srv(device: &ID3D12Device, at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                NumElements: 1,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                ..Default::default()
            },
        },
    };
    // SAFETY: valid device and heap slot.
    unsafe { device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at) };
}

fn write_null_uav_buf(device: &ID3D12Device, at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_UAV {
                NumElements: 1,
                Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                ..Default::default()
            },
        },
    };
    // SAFETY: valid device and heap slot.
    unsafe {
        device.CreateUnorderedAccessView(
            None::<&ID3D12Resource>,
            None::<&ID3D12Resource>,
            Some(&desc),
            at,
        )
    };
}

fn write_null_uav_tex2d(device: &ID3D12Device, fmt: DXGI_FORMAT, at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: fmt,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
        },
    };
    // SAFETY: valid device and heap slot.
    unsafe {
        device.CreateUnorderedAccessView(
            None::<&ID3D12Resource>,
            None::<&ID3D12Resource>,
            Some(&desc),
            at,
        )
    };
}

pub(crate) fn write_tlas_srv(
    device: &ID3D12Device,
    tlas_gpu: u64,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    let tlas_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_SRV_DIMENSION_RAYTRACING_ACCELERATION_STRUCTURE,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            RaytracingAccelerationStructure: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_SRV {
                Location: tlas_gpu,
            },
        },
    };
    // SAFETY: live TLAS GPU VA and valid descriptor slot.
    unsafe { device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&tlas_desc), at) };
}

pub(crate) fn write_cube_srv(
    device: &ID3D12Device,
    cube: &ID3D12Resource,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    // SAFETY: live texture resource.
    let cdesc = unsafe { cube.GetDesc() };
    let srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: concrete_srv_format(cdesc.Format),
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURECUBE,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            TextureCube: D3D12_TEXCUBE_SRV {
                MostDetailedMip: 0,
                MipLevels: u32::MAX,
                ResourceMinLODClamp: 0.0,
            },
        },
    };
    // SAFETY: live cubemap resource and valid descriptor slot.
    unsafe { device.CreateShaderResourceView(cube, Some(&srv), at) };
}

pub(crate) fn write_tex2d_srv(
    device: &ID3D12Device,
    res: &ID3D12Resource,
    fmt: DXGI_FORMAT,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: fmt,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: u32::MAX, ..Default::default() },
        },
    };
    // SAFETY: live resource and valid descriptor slot.
    unsafe { device.CreateShaderResourceView(res, Some(&desc), at) };
}

pub(crate) fn write_tex3d_srv(
    device: &ID3D12Device,
    res: &ID3D12Resource,
    fmt: DXGI_FORMAT,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: fmt,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE3D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture3D: D3D12_TEX3D_SRV { MostDetailedMip: 0, MipLevels: u32::MAX, ResourceMinLODClamp: 0.0 },
        },
    };
    // SAFETY: live Texture3D resource and valid descriptor slot.
    unsafe { device.CreateShaderResourceView(res, Some(&desc), at) };
}

pub(super) fn write_null_tex3d_srv(device: &ID3D12Device, at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE3D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture3D: D3D12_TEX3D_SRV { MostDetailedMip: 0, MipLevels: 1, ResourceMinLODClamp: 0.0 },
        },
    };
    // SAFETY: valid device and heap slot.
    unsafe { device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at) };
}

pub(crate) fn concrete_srv_format(fmt: DXGI_FORMAT) -> DXGI_FORMAT {
    match fmt {
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT => DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
        DXGI_FORMAT_R32_TYPELESS | DXGI_FORMAT_D32_FLOAT => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT => DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R16G16_TYPELESS => DXGI_FORMAT_R16G16_FLOAT,
        other => other,
    }
}

fn write_tex2d_uav(
    device: &ID3D12Device,
    res: &ID3D12Resource,
    fmt: DXGI_FORMAT,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: fmt,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
        },
    };
    // SAFETY: live resource and valid descriptor slot.
    unsafe { device.CreateUnorderedAccessView(res, None::<&ID3D12Resource>, Some(&desc), at) };
}

pub(crate) fn write_raw_srv(
    device: &ID3D12Device,
    res: &ID3D12Resource,
    offset: u64,
    bytes: u64,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    if bytes < 4 || !offset.is_multiple_of(4) {
        write_null_raw_srv(device, at);
        return;
    }
    // Clamp raw SRV view size to D3D12's 2 GiB - 4 B limit and create via Darner's
    // `ID3D12Device15::TryCreateShaderResourceView` byte-offset helper (`crate::byteviews::srv`)
    // so title buffers ending past the first 4 GiB of a giant host copy (like `t_RageMatHeap` /
    // `t_VehPaintMat`) never trigger Microsoft D3D12's `DXGI_ERROR_INVALID_CALL` device removal!
    let clamped_bytes = bytes.min(0x7FFF_FFFC);
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R32_TYPELESS,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                FirstElement: offset / 4,
                NumElements: (clamped_bytes / 4).max(1) as u32,
                StructureByteStride: 0,
                Flags: D3D12_BUFFER_SRV_FLAG_RAW,
            },
        },
    };
    crate::byteviews::srv(device, res, &desc, 4, at);
}

/// Writes a 16-byte-aligned raw SRV for title structured tables whose host-copy byte offset
/// may be 4/8/12-byte aligned (D3D12 requires `D3D12_RAW_UAV_SRV_BYTE_ALIGNMENT = 16`).
/// Callers pass the 2-bit dword shift `((offset & 15) >> 2)` via `Stage2MatTables::packed_strides()`.
pub(crate) fn write_raw_srv_aligned(
    device: &ID3D12Device,
    res: &ID3D12Resource,
    offset: u64,
    bytes: u64,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    let shift = offset & 15;
    let aligned_off = offset - shift;
    let aligned_bytes = (bytes.saturating_add(shift) + 3) & !3;
    write_raw_srv(device, res, aligned_off, aligned_bytes, at);
}

fn write_typed_srv(
    device: &ID3D12Device,
    res: &ID3D12Resource,
    offset: u64,
    count: u32,
    fmt: DXGI_FORMAT,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: fmt,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                FirstElement: offset / 4,
                NumElements: count.max(1),
                StructureByteStride: 0,
                Flags: D3D12_BUFFER_SRV_FLAG_NONE,
            },
        },
    };
    // SAFETY: live typed buffer and valid descriptor slot.
    unsafe { device.CreateShaderResourceView(res, Some(&desc), at) };
}

fn write_struct_srv(
    device: &ID3D12Device,
    res: &ID3D12Resource,
    offset: u64,
    count: u32,
    stride: u32,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    debug_assert_eq!(offset % u64::from(stride), 0, "StructuredBuffer SRV offset must be a multiple of stride");
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                FirstElement: offset / u64::from(stride),
                NumElements: count.max(1),
                StructureByteStride: stride,
                Flags: D3D12_BUFFER_SRV_FLAG_NONE,
            },
        },
    };
    // SAFETY: live buffer and valid descriptor slot.
    unsafe { device.CreateShaderResourceView(res, Some(&desc), at) };
}

fn write_struct_uav(
    device: &ID3D12Device,
    res: &ID3D12Resource,
    count: u32,
    stride: u32,
    at: D3D12_CPU_DESCRIPTOR_HANDLE,
) {
    let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_UAV {
                FirstElement: 0,
                NumElements: count.max(1),
                StructureByteStride: stride,
                CounterOffsetInBytes: 0,
                Flags: D3D12_BUFFER_UAV_FLAG_NONE,
            },
        },
    };
    // SAFETY: live buffer and valid descriptor slot.
    unsafe { device.CreateUnorderedAccessView(res, None::<&ID3D12Resource>, Some(&desc), at) };
}

fn dispatch_rays(list4: &ID3D12GraphicsCommandList4, rt: &RtPipeline, w: u32, h: u32) {
    let desc = D3D12_DISPATCH_RAYS_DESC {
        RayGenerationShaderRecord: D3D12_GPU_VIRTUAL_ADDRESS_RANGE {
            StartAddress: rt.raygen_addr,
            SizeInBytes: rt.record_size,
        },
        MissShaderTable: D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE {
            StartAddress: rt.miss_addr,
            SizeInBytes: rt.record_size,
            StrideInBytes: 0,
        },
        HitGroupTable: D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE {
            StartAddress: rt.hitgroup_addr,
            SizeInBytes: rt.record_size,
            StrideInBytes: 0,
        },
        CallableShaderTable: D3D12_GPU_VIRTUAL_ADDRESS_RANGE_AND_STRIDE::default(),
        Width: w,
        Height: h,
        Depth: 1,
    };
    // SAFETY: `list4` is open with `global_rs` and descriptor heap bound; `rt` stays alive for the process.
    unsafe {
        list4.SetPipelineState1(&rt.state_object);
        list4.DispatchRays(&desc);
    }
}

/// Runs one frame of RTXPT v2 and returns either the pure Reference output or the official
/// NVIDIA `PrepareDLSSRRGuides` textures for direct NGX DLSS-RR handoff.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_frame(
    list: &HostList,
    render: [u32; 2],
    jitter: [f32; 2],
    mvec_scale: [f32; 2],
    depth_title: usize,
    primary_color: &ID3D12Resource,
    primary_depth: &ID3D12Resource,
    primary_motion: &ID3D12Resource,
    pre_exposure_param: f32,
) -> Option<FrameOutput> {
    let mode = super::mode();
    if mode == Mode::Off {
        return None;
    }

    let host = host()?;
    let device = &host.device;
    let engine_lock = ENGINE.get_or_init(|| {
        Mutex::new((|| -> Result<Engine, String> {
            let pipelines = Pipelines::load(device)?;
            let preset_cfg = super::active_preset_config(mode);
            super::omm_baker::set_hardware_active(pipelines.dxr12_active, preset_cfg.omm_force_2state);
            let persistent = PersistentResources::new(device)?;
            let lights_baker = LightsBaker::new(device, &pipelines.shader_dir)?;
            let rtxdi = if super::restir_mode().any() {
                Some(RtxdiPass::new(device, &pipelines.shader_dir)?)
            } else {
                None
            };
            let shader_stamp = Pipelines::stamp_mtime(&pipelines.shader_dir);
            Ok(Engine {
                pipelines,
                persistent,
                lights_baker,
                rtxdi,
                frame_res: None,
                frame_index: 0,
                water_frame_index: 0,
                prev_view: None,
                prev_cam_data: None,
                prev_rr_view: None,
                prev_camera_pos: [0.0; 3],
                prev_delta_cam: [0.0; 3],
                sharc_origin: None,
                sharc_ref_pre_exp: 0.0,
                avg_lum_warmup_frames: 0,
                last_probe_frame: 0,
                last_config_gen: super::config_generation(),
                last_mode: mode,
                last_restir_mode: super::restir_mode(),
                ref_accum_count: 0,
                ref_prev_cam_pos: [0.0; 3],
                ref_prev_cam_dir: [0.0; 3],
                water_clock_start: std::time::Instant::now(),
                water_frozen_sec: None,
                prev_output_pre_exp: 0.0,
                ring_view_heap_ptr: 0,
                ring_base_slots: [0; RING_SLOTS],
                ring_static_init: [false; RING_SLOTS],
                ring_per_res_gen: [0; RING_SLOTS],
                ring_rtxdi_gen: [0; RING_SLOTS],
                ring_ref_accum_init: [false; RING_SLOTS],
                per_res_gen: 0,
                water_ring_view_heap_ptr: 0,
                water_ring_base_slots: [0; RING_SLOTS],
                water_ring_static_init: [false; RING_SLOTS],
                light_scratch: AnalyticLightScratch::default(),
                shader_stamp,
            })
        })())
    });

    let mut guard = engine_lock.lock().unwrap_or_else(|e| e.into_inner());
    let engine = match guard.as_mut() {
        Ok(e) => e,
        Err(err) => {
            static ONCE_ERR: std::sync::Once = std::sync::Once::new();
            ONCE_ERR.call_once(|| tracing::error!(error = %err, "RTXPT v2 initialization failed"));
            return None;
        }
    };

    // 1. Gather immutable per-frame inputs: camera, TLAS, G-buffer, lighting snapshot, title view heap.
    //    When Darner Frozen-Frame Snapshot (`DARNER_RTXPT_V2_FREEZE=1`) is active, every mode renders
    //    against the exact same frozen frame's TLAS, G-buffer, water, clouds, sky, lights, and exposure!
    let frozen = super::freeze::current().filter(|f| f.render == render);
    let is_frozen = frozen.is_some();
    if !is_frozen {
        frame_inputs::poll_readbacks();
    }
    let (view_heap_ptr, view_heap) = frame_inputs::active_view_heap()?;

    let (
        view,
        tlas,
        snap,
        jitter,
        mvec_scale,
        pre_exposure_param,
        primary_color_res,
        primary_depth_res,
        primary_motion_res,
        gbuf0,
        gbuf1,
        gbuf2,
        gbuf_extra3,
        gbuf_extra4,
        gbuf_wetness,
        water_surface,
        glass_layer,
        glass_trans,
    ) = if let Some(frz) = frozen {
        (
            frz.view,
            frz.tlas,
            frz.snap,
            frz.jitter,
            [0.0f32, 0.0f32],
            frz.pre_exposure_param,
            frz.primary_color,
            frz.primary_depth,
            frz.zero_motion,
            frz.gbuf0,
            frz.gbuf1,
            frz.gbuf2,
            frz.gbuf_extra3,
            frz.gbuf_extra4,
            frz.gbuf_wetness,
            frz.water_surface,
            frz.glass_layer,
            frz.glass_trans,
        )
    } else {
        let view = rr::lookup_view(render, jitter, depth_title)?;
        let tlas = crate::rt::latest_top_level()?;
        let snap = frame_inputs::latest_snapshot();
        let gbuf_bound = rr::gbuffer::latest(depth_title);
        let resolve_gbuf_slot = |slot: usize| -> Option<ID3D12Resource> {
            let bound = gbuf_bound.as_ref()?;
            let res_ptr = rr::gbuffer::slot_resource(bound, slot);
            if res_ptr == 0 {
                return None;
            }
            crate::resource::host_copy(res_ptr as crate::object::This).map(|t| t.texture.clone())
        };
        let gbuf0 = resolve_gbuf_slot(0);
        let gbuf1 = resolve_gbuf_slot(1);
        let gbuf2 = resolve_gbuf_slot(2);
        let gbuf_extra3 = (snap.gbuf_extra3 != 0)
            .then(|| crate::resource::host_copy(snap.gbuf_extra3 as crate::object::This).map(|t| t.texture.clone()))
            .flatten();
        let gbuf_extra4 = (snap.gbuf_extra4 != 0)
            .then(|| crate::resource::host_copy(snap.gbuf_extra4 as crate::object::This).map(|t| t.texture.clone()))
            .flatten();
        let gbuf_wetness = (snap.gbuf_wetness != 0)
            .then(|| crate::resource::host_copy(snap.gbuf_wetness as crate::object::This).map(|t| t.texture.clone()))
            .flatten();
        let water_surface = rr::water::latest_surface(6);
        let glass_layer = rr::glass::latest_layer(6, render);
        let glass_trans = rr::glass_trans::prepare_for_rtxpt_v2(list, render);
        (
            view,
            tlas,
            snap,
            jitter,
            mvec_scale,
            pre_exposure_param,
            primary_color.clone(),
            primary_depth.clone(),
            primary_motion.clone(),
            gbuf0,
            gbuf1,
            gbuf2,
            gbuf_extra3,
            gbuf_extra4,
            gbuf_wetness,
            water_surface,
            glass_layer,
            glass_trans,
        )
    };
    let primary_color = &primary_color_res;
    let primary_depth = &primary_depth_res;
    let primary_motion = &primary_motion_res;

    // Extract unbaked forward glass smudges (`DLSS.TransparencyLayer` + `DLSS.TransparencyLayerMvecs`)
    // before binding RTXPT's descriptor heap (uses RR's own compute heap and rests outputs in SRV state).
    // `DirectRr` feeds NGX with `rr_scale = [1.0, 1.0]` (exact pixel delta `prev_px - curr_px`), so
    // `glass_smudge` must scale raw title motion vectors by `mvec_scale` and reproject glass panes
    // with UV-to-pixel scale `[1 / render_w, 1 / render_h]`.
    let mv_mul_init = [
        if mvec_scale[0] == 0.0 { 1.0 } else { mvec_scale[0] },
        if mvec_scale[1] == 0.0 { 1.0 } else { mvec_scale[1] },
    ];
    let glass_pixel_scale = [1.0 / render[0].max(1) as f32, 1.0 / render[1].max(1) as f32];
    let mut smudge_held: Vec<crate::resource::Held> = Vec::new();
    let glass_smudge = rr::glass_smudge::record(
        list,
        render,
        primary_depth,
        primary_motion,
        &view,
        engine.prev_rr_view.as_ref(),
        glass_pixel_scale,
        mv_mul_init,
        &mut smudge_held,
        6,
    );
    engine.prev_rr_view = Some(view);

    // Ensure per-resolution render targets exist.
    let needs_resize = engine.frame_res.as_ref().is_none_or(|r| r.size != render);
    if needs_resize {
        match FrameResources::new(device, render) {
            Ok(fr) => {
                engine.frame_res = Some(fr);
                engine.per_res_gen = engine.per_res_gen.wrapping_add(1).max(1);
                engine.ring_ref_accum_init = [false; RING_SLOTS];
            }
            Err(e) => {
                tracing::error!(error = %e, "RTXPT v2 FrameResources allocation failed");
                return None;
            }
        }
    }
    if mode == Mode::Reference
        && let Some(fr_mut) = engine.frame_res.as_mut()
        && let Err(e) = fr_mut.ensure_ref_accum(device)
    {
        tracing::warn!(error = %e, "RTXPT v2 lazy ref_accum allocation failed");
        return None;
    }

    // Reserve a persistent 4-ring slice inside GTA VI's shader-visible `HostHeap` once per heap
    // (eliminates per-frame `HostHeap::next` mutex contention and ~140 invariant CreateSRV/UAV calls).
    if engine.ring_view_heap_ptr != view_heap_ptr {
        let total_ring_descs = TOTAL_FRAME_DESCRIPTORS * (RING_SLOTS as u32);
        let block_base = view_heap.dynamic(total_ring_descs)?;
        if engine.ring_view_heap_ptr != 0
            && let Some(old_h) = crate::descriptor::heap(engine.ring_view_heap_ptr as crate::object::This).host()
        {
            old_h.release(engine.ring_base_slots[0], total_ring_descs);
        }
        engine.ring_view_heap_ptr = view_heap_ptr;
        engine.ring_base_slots = std::array::from_fn(|i| block_base + (i as u32) * TOTAL_FRAME_DESCRIPTORS);
        engine.ring_static_init = [false; RING_SLOTS];
        engine.ring_per_res_gen = [0; RING_SLOTS];
        engine.ring_rtxdi_gen = [0; RING_SLOTS];
        engine.ring_ref_accum_init = [false; RING_SLOTS];
    }
    let frame_idx = engine.frame_index;
    engine.frame_index = engine.frame_index.wrapping_add(1);

    // Live DXIL shader hot-reload: poll `reload.stamp` every 30 frames (~0.5 s) and hot-swap
    // RTXPT + RTXDI pipelines without restarting GTA VI!
    let mut hot_reloaded = false;
    if frame_idx > 0 && frame_idx.is_multiple_of(30) {
        let cur_stamp = Pipelines::stamp_mtime(&engine.pipelines.shader_dir);
        if cur_stamp.is_some() && cur_stamp != engine.shader_stamp {
            let t0 = std::time::Instant::now();
            let dir = engine.pipelines.shader_dir.clone();
            match engine.pipelines.reload_from_disk(device, list) {
                Ok(()) => {
                    if let Some(ref mut rtxdi) = engine.rtxdi
                        && let Err(e) = rtxdi.reload_pipelines(device, &dir, list)
                    {
                        tracing::warn!(error = %e, "RTXPT v2 live hot-reload: RTXDI PSO reload failed");
                    }
                    engine.shader_stamp = cur_stamp;
                    engine.ref_accum_count = 0;
                    hot_reloaded = true;
                    tracing::info!(
                        ms = format_args!("{:.1}", t0.elapsed().as_secs_f64() * 1000.0),
                        dir = %dir.display(),
                        "RTXPT v2 LIVE SHADER HOT-RELOAD succeeded!"
                    );
                }
                Err(e) => {
                    engine.shader_stamp = cur_stamp;
                    tracing::warn!(error = %e, "RTXPT v2 live shader hot-reload failed (keeping previous pipelines)");
                }
            }
        }
    }
    let ring = (frame_idx as usize) % RING_SLOTS;
    let base_slot = engine.ring_base_slots[ring];
    let fr = engine.frame_res.as_ref()?;

    // 2. Build camera-relative constants & lights in GTA VI's physical HDR working space.
    let (cur_view, cam_data, eye_world) = build_view_and_camera(&view, render);
    frame_inputs::note_frame_eye(crate::queue::presented() + 1, eye_world);
    let had_prev_view = engine.prev_view.is_some();
    let prev_eye_world = engine.prev_camera_pos;
    let delta_cam = if had_prev_view {
        [
            eye_world[0] - prev_eye_world[0],
            eye_world[1] - prev_eye_world[1],
            eye_world[2] - prev_eye_world[2],
        ]
    } else {
        [0.0; 3]
    };
    let mut prev_view = engine.prev_view.unwrap_or(cur_view);
    if had_prev_view {
        prev_view.mat_world_to_view = shift_world_to_view(&prev_view.mat_world_to_view, delta_cam);
        prev_view.mat_world_to_clip = mat_mul(&prev_view.mat_world_to_view, &prev_view.mat_view_to_clip);
        // Unjittered previous projection: clear [2][0..2] from mat_view_to_clip
        let mut prev_proj_no_jit = prev_view.mat_view_to_clip;
        prev_proj_no_jit[2][0] = 0.0;
        prev_proj_no_jit[2][1] = 0.0;
        prev_view.mat_world_to_clip_no_offset = mat_mul(&prev_view.mat_world_to_view, &prev_proj_no_jit);
    }
    let mut prev_cam_data = engine.prev_cam_data.unwrap_or(cam_data);
    if engine.prev_cam_data.is_some() {
        prev_cam_data.pos_w = [-delta_cam[0], -delta_cam[1], -delta_cam[2]];
    }
    let prev_delta_cam = engine.prev_delta_cam;
    engine.prev_view = Some(cur_view);
    engine.prev_cam_data = Some(cam_data);
    engine.prev_camera_pos = eye_world;
    engine.prev_delta_cam = delta_cam;

    // Exact GTA VI HDR working-space pre-exposure (`1.0 / inv_pre_exposure` from `93cbd0fbe56c13e3`).
    // Scales sun, sky cubemap, and local lights 1:1 into GTA VI's `stock_color` HDR units!
    let inv_pre_exp = if snap.inv_pre_exposure_val > 1e-4 {
        snap.inv_pre_exposure_val
    } else if pre_exposure_param.is_finite() && pre_exposure_param > 1e-4 {
        1.0 / pre_exposure_param
    } else {
        1.0
    };
    let pre_exp = 1.0 / inv_pre_exp;
    let cloud_active = snap.cloud_shadow.is_some() && snap.cloud_shadow_params.valid;
    // Upload full unattenuated sun radiance and evaluate exact Beer-Lambert `RageEvalCloudShadow(posW)`
    // continuously at every primary & secondary bounce vertex (never clamp distant sunlit bounces to a
    // camera-local cloud shadow minimum!).
    let cloud_base = 1.0_f32;
    // Verified against live `t_RageSkyCube` peak sun texel vs world `sun_dir_to`:
    // standard D3D12 TextureCube sampling uses identity `(+world.x, +world.y, +world.z)`.
    let sky_xform = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
    ];
    // Sky miss & reflection passes multiply `t_RageSkyA` by live `g_LuxCompressionInfo[0].z`
    // (`sky_cube_inv_scale`, typically `8.0`) to recover SI `cd/m²`.
    let rage_sky_cube_to_si = if snap.sky_cube_inv_scale > 0.01 {
        snap.sky_cube_inv_scale
    } else {
        8.0
    };
    let sky_scale = rage_sky_cube_to_si * pre_exp;
    let sky_enabled = if snap.sky_cube.is_some() { 1.0 } else { 0.0 };
    let nee_mode = if mode == Mode::Reference {
        super::NeeMode::NeeAt
    } else {
        super::nee_mode()
    };

    let restir = if mode == Mode::Reference {
        super::RestirMode::Off
    } else {
        super::restir_mode()
    };

    let cur_gen = super::config_generation();
    let switched_live = engine.last_config_gen != cur_gen;
    let reset_history = switched_live
        || hot_reloaded
        || engine.last_mode != mode
        || engine.last_restir_mode != restir
        || needs_resize;
    if switched_live {
        engine.last_config_gen = cur_gen;
        engine.ref_accum_count = 0;
        let preset_cfg_now = super::active_preset_config(mode);
        super::omm_baker::set_hardware_active(engine.pipelines.dxr12_active, preset_cfg_now.omm_force_2state);
    }
    if reset_history {
        engine.last_mode = mode;
        engine.last_restir_mode = restir;
        engine.avg_lum_warmup_frames = 0;
        engine.lights_baker.reset_history();
        tracing::info!(
            mode = ?mode,
            restir = ?restir,
            switched_live,
            needs_resize,
            "RTXPT v2 temporal history reset (NEE-AT + ReSTIR DI/GI/PT + Reference)"
        );
    }
    if mode != Mode::Reference {
        engine.ref_accum_count = 0;
    } else {
        let pos_d2 = (eye_world[0] - engine.ref_prev_cam_pos[0]).powi(2)
            + (eye_world[1] - engine.ref_prev_cam_pos[1]).powi(2)
            + (eye_world[2] - engine.ref_prev_cam_pos[2]).powi(2);
        let dir_dot = cam_data.direction_w[0] * engine.ref_prev_cam_dir[0]
            + cam_data.direction_w[1] * engine.ref_prev_cam_dir[1]
            + cam_data.direction_w[2] * engine.ref_prev_cam_dir[2];
        // Allow subtle idle character camera sway (< 5 cm / < 1.8 deg) without resetting accumulation.
        if engine.ref_accum_count == 0 || pos_d2 > 0.0025 || dir_dot < 0.9995 {
            if engine.ref_accum_count > 0 {
                tracing::info!(
                    prev_accum = engine.ref_accum_count,
                    pos_d = pos_d2.sqrt(),
                    dir_dot,
                    "RTXPT v2 Reference accumulation reset (camera moved)"
                );
            }
            engine.ref_accum_count = 0;
            engine.ref_prev_cam_pos = eye_world;
            engine.ref_prev_cam_dir = cam_data.direction_w;
        }
    }

    // Run official upstream EnvMapImportanceSamplingBaker (used by both NEE-AT and ReSTIR DI/PT)
    // + LightsBaker::UpdateBegin (skipped in ReSTIR PT, which reads `RtxdiPass` light buffers directly!).
    build_analytic_lights_into(&mut engine.light_scratch, &snap, eye_world, pre_exp, cloud_base);
    let (light_clips_off, light_clips_count) =
        engine.persistent.write_light_clips(ring, &engine.light_scratch.light_clips);
    // Bind GTA VI's live shader-visible descriptor heap ONCE for the entire RTXPT v2 pass graph
    // (`EnvMapIS`, `LightsBaker`, `OMMBake`, `BuildLayers`, `SHaRC`, `Fill`, `RTXDI`, `SkyHandoff`, `SyncHdr`),
    // eliminating 3-4 `SetDescriptorHeaps` WFI GPU stalls per frame!
    // SAFETY: `list.list` is open and `view_heap.heap` stays alive through execution.
    unsafe {
        list.list.SetDescriptorHeaps(&[Some(view_heap.heap.clone())]);
    }
    {
        let sky_cube = snap.sky_cube.as_ref().unwrap_or(&engine.persistent.fallback_cube);
        crate::cardzones::own(list, "layer: RTXPT v2 EnvMapIS");
        let env_updated = engine.lights_baker.update_env_map(
            list,
            device,
            view_heap,
            view_heap_ptr,
            sky_cube,
            u64::from(frame_idx),
        );
        if !restir.use_pt() {
            crate::cardzones::own(list, "layer: RTXPT v2 LightsBakerBegin");
            let lb_env_params = LightsBakerEnvMapParams {
                transform: sky_xform,
                inv_transform: sky_xform,
                color_multiplier: [sky_scale, sky_scale, sky_scale],
                enabled: sky_enabled,
            };
            if let Err(e) = engine.lights_baker.update_begin(
                list,
                device,
                view_heap,
                view_heap_ptr,
                render,
                &cur_view.mat_world_to_clip,
                lb_env_params,
                env_updated,
                nee_mode,
                &engine.light_scratch.lights,
                &engine.light_scratch.lights_ex,
                &engine.light_scratch.hashes,
                u64::from(frame_idx),
            ) {
                tracing::error!(error = %e, "RTXPT v2 LightsBaker::update_begin failed");
                return None;
            }
            // Only transition LightsBaker buffers to SRV now when `LightsBakerEnd` won't run before
            // the first LightSampler consumer (e.g. `NeeMode::Uniform` or `Mode::Reference` without NEE-AT).
            // Under `NeeMode::NeeAt`, `BuildLayers` never reads LightsBaker and `update_end` runs
            // immediately after `BuildLayers`, eliminating 16 redundant UAV<->SRV buffer barriers/frame!
            if nee_mode != super::NeeMode::NeeAt {
                engine.lights_baker.transition_for_path_tracer(list);
            }
        }
    }
    let light_count = if restir.use_pt() {
        engine.light_scratch.lights.len() as u32
    } else {
        engine.lights_baker.total_light_count()
    };

    // Volumetric cloud shadow + live sun parameters (`t30`: 6 x float4 = 96B):
    // - `[0..3]`: cloud shadow projection rows + `(fallback, minShadow, active, 1/cloud_base)`
    // - `[4]`: `(sunDirTo.xyz, sunHalfAngleRad)`
    // - `[5]`: `(sunIrradPreExp.rgb, sunValid)` (available to `V2SkyHandoff` in ALL modes incl. ReSTIR PT)
    let (sun_dir_4, sun_irrad_4) = {
        let sr = snap.sun_dir_to;
        let sl = (sr[0] * sr[0] + sr[1] * sr[1] + sr[2] * sr[2]).sqrt();
        let valid = snap.sun_valid
            && sl > 1e-4
            && sr[2] / sl > -0.05
            && snap.sun_radiance_si.iter().any(|&v| v > 1e-5);
        if valid {
            let sd = [sr[0] / sl, sr[1] / sl, sr[2] / sl];
            let half_ang = snap.sun_half_angle_rad.clamp(0.00465, 0.05);
            let trans = if snap.sun_trans_rgb.iter().any(|&v| v > 1e-4) {
                snap.sun_trans_rgb
            } else {
                [1.0, 1.0, 1.0]
            };
            let irrad = [
                (snap.sun_radiance_si[0] * trans[0] * pre_exp * cloud_base).max(0.0),
                (snap.sun_radiance_si[1] * trans[1] * pre_exp * cloud_base).max(0.0),
                (snap.sun_radiance_si[2] * trans[2] * pre_exp * cloud_base).max(0.0),
            ];
            ([sd[0], sd[1], sd[2], half_ang], [irrad[0], irrad[1], irrad[2], 1.0])
        } else {
            ([0.0, 0.0, 1.0, 0.005], [0.0, 0.0, 0.0, 0.0])
        }
    };
    let ped_extra_half_ang = if snap.sun_valid {
        (snap.ped_sun_half_angle_rad - sun_dir_4[3]).clamp(0.0, 0.08)
    } else {
        0.0
    };
    let cloud_params_raw: [f32; 28] = if cloud_active {
        let cs = snap.cloud_shadow_params;
        let dx = eye_world[0] - cs.copy_eye[0];
        let dy = eye_world[1] - cs.copy_eye[1];
        let dz = eye_world[2] - cs.copy_eye[2];
        let (dx, dy, dz) = if dx * dx + dy * dy + dz * dz < 2500.0 { (dx, dy, dz) } else { (0.0, 0.0, 0.0) };
        let mut rows = cs.rows;
        for r in &mut rows {
            r[3] += r[0] * dx + r[1] * dy + r[2] * dz;
        }
        [
            rows[0][0], rows[0][1], rows[0][2], rows[0][3],
            rows[1][0], rows[1][1], rows[1][2], rows[1][3],
            rows[2][0], rows[2][1], rows[2][2], rows[2][3],
            cs.fallback, cs.min_shadow, 1.0, 1.0 / cloud_base,
            sun_dir_4[0], sun_dir_4[1], sun_dir_4[2], sun_dir_4[3],
            sun_irrad_4[0], sun_irrad_4[1], sun_irrad_4[2], sun_irrad_4[3],
            ped_extra_half_ang, pre_exp, inv_pre_exp, 0.0,
        ]
    } else {
        [
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
            1.0, 0.0, 0.0, 1.0,
            sun_dir_4[0], sun_dir_4[1], sun_dir_4[2], sun_dir_4[3],
            sun_irrad_4[0], sun_irrad_4[1], sun_irrad_4[2], sun_irrad_4[3],
            ped_extra_half_ang, pre_exp, inv_pre_exp, 0.0,
        ]
    };
    let cloud_params_off = engine.persistent.write_cloud_params(ring, &cloud_params_raw);

    let sharc_hash_slot = base_slot + OFF_SHARC_BINDLESS;
    let sharc_accum_slot = base_slot + OFF_SHARC_BINDLESS + 1;
    let sharc_resolved_slot = base_slot + OFF_SHARC_BINDLESS + 2;
    let sharc_state_slot = base_slot + OFF_SHARC_BINDLESS + 3;

    let mut cb = SampleConstants::default();
    cb.view = cur_view;
    cb.previous_view = prev_view;
    cb.env_map_scene_params = EnvMapSceneParams {
        transform: sky_xform,
        inv_transform: sky_xform,
        color_multiplier: [sky_scale, sky_scale, sky_scale],
        enabled: sky_enabled,
    };
    cb.env_map_importance_params = EnvMapImportanceSamplingParams {
        importance_inv_dim: [1.0 / (ENV_IMP_DIM as f32), 1.0 / (ENV_IMP_DIM as f32)],
        importance_base_mip: ENV_IMP_MIPS - 1,
        padding0: 0,
    };
    cb.light_control.analytic_light_offset = engine.lights_baker.analytic_light_offset();
    cb.light_control.analytic_light_count = engine.lights_baker.analytic_light_count();
    let live_exp = if snap.title_exp_linear > 1e-6 { snap.title_exp_linear } else { 0.05 };
    let eff_post_exp = (live_exp * inv_pre_exp).clamp(0.02, 20.0);
    let gray_luma = (0.18 / eff_post_exp).clamp(0.05, 50.0);
    // Exact upstream `Sample::FireflyFilterThreshold(uiThreshold, preExposedGrayLuminance)`
    // (`RTXPT-v2/Rtxpt/Sample.cpp:2202-2208`: `ui * gray * (1e3 / sqrt(0.18))`).
    // Main Fill uses a higher threshold so sunlit indoor curtains (`sun_irrad * pre_exp ~ 2500`)
    // stay bright, while SHaRC training uses upstream's tight realtime threshold (~0.12) so
    // persistent 10-frame spatial voxels never accumulate multi-bounce firefly bloat indoors.
    const FF_GRAY_SCALE: f32 = 2357.0227; // 1000.0 / sqrt(0.18)
    let preset_cfg = super::active_preset_config(mode);
    // Match NVIDIA `SampleUI.cpp:56-76` preset firefly scaling: tighter clamp on sub-sampled modes
    // (`Half` / `ThreeQuarters`) keeps sparse 1/rate-boosted specular hits clean for DLSS-RR while
    // `Full` keeps `1.5` so sunlit indoor curtains stay bright.
    let ff_ui_scale = match preset_cfg.sub_sampling {
        SubSamplingMode::Off => 1.5,
        SubSamplingMode::ThreeQuarters => 0.35,
        SubSamplingMode::Half | SubSamplingMode::Quarter => 0.20,
    };
    let ff_thresh = (ff_ui_scale * gray_luma * FF_GRAY_SCALE).clamp(80.0, 8000.0);
    let sharc_ff_thresh = (0.12 * gray_luma * FF_GRAY_SCALE).clamp(30.0, 1200.0);
    let sharc_w = render[0].div_ceil(6).max(1);
    let sharc_h = render[1].div_ceil(6).max(1);
    let _ = &engine.pipelines.subsampling_compact;
    if restir.any() {
        if engine.rtxdi.is_none() {
            match RtxdiPass::new(device, &engine.pipelines.shader_dir) {
                Ok(pass) => {
                    tracing::info!("RTXPT v2 lazily initialized RtxdiPass for live ReSTIR switch");
                    engine.rtxdi = Some(pass);
                }
                Err(e) => {
                    tracing::error!(error = %e, "RTXPT v2 lazy RtxdiPass init failed");
                    return None;
                }
            }
        }
        if let Err(e) = engine.pipelines.ensure_fill_restir(device, restir) {
            tracing::error!(error = %e, "RTXPT v2 lazy ReSTIR Fill RTPSO load failed");
            return None;
        }
    }
    if restir.any()
        && let Some(ref mut rtxdi) = engine.rtxdi
    {
        if let Err(e) = rtxdi.ensure_per_res(device, render, fr.plane_stride, restir.use_pt()) {
            tracing::error!(error = %e, "RTXPT v2 RtxdiPass per-res allocation failed");
            return None;
        }
    }
    // Keep SHaRC's spatial hash grid locked to fixed world coordinates via a 256 m chunk anchor
    // AND fixed exposure-independent reference scale (`sharc_ref_pre_exp`).
    // `V2SharcWorldAnchor.hlsli` shifts camera-relative `shadingData.posW` by `CameraPosition.xyz`
    // (`eye_world - sharc_origin`) and converts deposit/query radiance using `CameraPosition.w`
    // (`toCache = sharc_ref_pre_exp / pre_exp`) & `CameraPositionPrev.w` (`fromCache = pre_exp / sharc_ref_pre_exp`).
    // That makes SHaRC 100% invariant to continuous auto-exposure `pre_exp` changes, eliminating the
    // `SHaRC <-> pre_exp <-> auto-exposure` runaway brightening feedback loop!
    let sharc_exp_drift = !(engine.sharc_ref_pre_exp > 1e-8 && engine.sharc_ref_pre_exp.is_finite())
        || (pre_exp / engine.sharc_ref_pre_exp) > 16.0
        || (engine.sharc_ref_pre_exp / pre_exp) > 16.0;
    let sharc_reanchor = reset_history
        || sharc_exp_drift
        || engine.sharc_origin.is_none_or(|orig| {
            let dx = eye_world[0] - orig[0];
            let dy = eye_world[1] - orig[1];
            let dz = eye_world[2] - orig[2];
            !(dx * dx + dy * dy + dz * dz).is_finite() || (dx * dx + dy * dy + dz * dz) > 256.0 * 256.0
        });
    let sharc_origin = if sharc_reanchor {
        let orig = [eye_world[0].floor(), eye_world[1].floor(), eye_world[2].floor()];
        engine.sharc_origin = Some(orig);
        engine.sharc_ref_pre_exp = pre_exp;
        orig
    } else {
        engine.sharc_origin.unwrap_or([0.0; 3])
    };
    let sharc_to_cache = (engine.sharc_ref_pre_exp / pre_exp).clamp(1.0 / 32.0, 32.0);
    let sharc_from_cache = 1.0 / sharc_to_cache;
    let sharc_cam_pos = [
        eye_world[0] - sharc_origin[0],
        eye_world[1] - sharc_origin[1],
        eye_world[2] - sharc_origin[2],
        sharc_to_cache,
    ];
    let sharc_cam_prev = if had_prev_view && !sharc_reanchor {
        [
            prev_eye_world[0] - sharc_origin[0],
            prev_eye_world[1] - sharc_origin[1],
            prev_eye_world[2] - sharc_origin[2],
            sharc_from_cache,
        ]
    } else {
        [sharc_cam_pos[0], sharc_cam_pos[1], sharc_cam_pos[2], sharc_from_cache]
    };
    cb.pt_consts = PathTracerConstants {
        camera: cam_data,
        prev_camera: if reset_history { cam_data } else { prev_cam_data },
        sharc: SharcConstants {
            camera_position: sharc_cam_pos,
            camera_position_prev: sharc_cam_prev,
            entries_num: SHARC_CAPACITY as i32,
            downscale_factor: 6,
            scene_scale: 35.0,
            min_roughness_override: 0.4,
            terminate_threshold: 1.5,
            accumulation_frame_num: if sharc_reanchor { 1 } else { 10 },
            stale_frame_num: if sharc_reanchor { 1 } else { 64 },
            material_demodulation: 1,
            separate_emissive: 1,
            path_state_capacity: sharc_w * sharc_h,
            hash_entries_bindless_index: sharc_hash_slot,
            accumulation_bindless_index: sharc_accum_slot,
            resolved_bindless_index: sharc_resolved_slot,
            path_state_bindless_index: sharc_state_slot,
            ..Default::default()
        },
        frame_index: frame_idx,
        sample_base_index: frame_idx,
        image_width: render[0],
        image_height: render[1],
        use_restir_di: u32::from(mode != Mode::Reference && restir.use_di()),
        use_restir_gi: u32::from(mode != Mode::Reference && restir.use_gi()),
        bounce_count: if mode == Mode::Reference { 6 } else { preset_cfg.bounce_count },
        diffuse_bounce_count: if mode == Mode::Reference { 4 } else { preset_cfg.diffuse_bounce_count },
        environment_map_diffuse_sample_mip_level: preset_cfg.env_diffuse_mip_level,
        tex_lod_bias: preset_cfg.tex_lod_bias,
        inv_sub_sample_count: 1.0,
        pre_exposed_gray_luminance: gray_luma,
        firefly_filter_threshold: if mode == Mode::Reference { 100_000.0 } else { ff_thresh },
        dlss_rr_brightness_clamp_k: 65000.0,
        generic_ts_line_stride: fr.line_stride,
        generic_ts_plane_stride: fr.plane_stride,
        active_denoising_layer_count: preset_cfg.active_denoising_layers.min(DENOISING_LAYER_COUNT),
        max_denoising_layer_vertex_depth: 3,
        allow_primary_surface_replacement: u32::from(preset_cfg.allow_psr),
        nee_type: nee_mode as u32,
        nee_candidate_samples: preset_cfg.nee_candidate_samples,
        nee_full_samples: preset_cfg.nee_full_samples,
        ..Default::default()
    };
    let cb_gpu = engine.persistent.write_sample_cb(ring, &cb);
    let mut sharc_cb = cb;
    sharc_cb.pt_consts.bounce_count = 5;
    sharc_cb.pt_consts.diffuse_bounce_count = 2;
    sharc_cb.pt_consts.nee_candidate_samples = 4;
    sharc_cb.pt_consts.nee_full_samples = 1;
    sharc_cb.pt_consts.tex_lod_bias = 1.0;
    sharc_cb.pt_consts.firefly_filter_threshold = sharc_ff_thresh;
    let sharc_cb_gpu = engine.persistent.write_sharc_sample_cb(ring, &sharc_cb);

    // 3. Populate descriptors in this ring's persistent slice: invariant SRVs/UAVs are written ONCE
    //    on init/resize, and the 11 submit-patched SRVs are skipped here when `!is_frozen`.
    let slot_cpu = |off: u32| view_heap.cpu(base_slot + off);

    if !engine.ring_static_init[ring] {
        for i in 0..super::root_sig::SRV_TABLE_COUNT {
            write_null_raw_srv(device, slot_cpu(OFF_SRV + i));
        }
        // t4: t_ViewShifts
        if let Some(shifts) = view_heap.shifts_buffer() {
            write_raw_srv(device, shifts, 0, u64::from(view_heap.count()) * 4, slot_cpu(OFF_SRV + 4));
        }
        // t8: t_RageMaterialSidecar (fixed offset 0 in DEFAULT VRAM)
        write_struct_srv(
            device,
            &engine.persistent.material_sidecar_buf,
            0,
            super::material_sidecar::SIDECAR_TOTAL_SLOTS as u32,
            std::mem::size_of::<super::material_sidecar::RageMaterialSidecar>() as u32,
            slot_cpu(OFF_SRV + 8),
        );
        // t11: t_EnvironmentMapImportanceMap
        write_tex2d_srv(device, &engine.lights_baker.env_importance_map, DXGI_FORMAT_R32_FLOAT, slot_cpu(OFF_SRV + 11));
        // t12..t16, t18..t19: LightsBaker static GPU buffers & lookup map
        write_struct_srv(
            device,
            &engine.lights_baker.control_buf,
            0,
            1,
            std::mem::size_of::<NeeatControlData>() as u32,
            slot_cpu(OFF_SRV + 12),
        );
        write_struct_srv(
            device,
            &engine.lights_baker.lights_buf,
            0,
            MAX_BAKER_LIGHTS,
            std::mem::size_of::<PolymorphicLightInfo>() as u32,
            slot_cpu(OFF_SRV + 13),
        );
        write_struct_srv(
            device,
            &engine.lights_baker.lights_ex_buf,
            0,
            MAX_BAKER_LIGHTS,
            std::mem::size_of::<PolymorphicLightInfoEx>() as u32,
            slot_cpu(OFF_SRV + 14),
        );
        write_typed_srv(
            device,
            &engine.lights_baker.proxy_counters,
            0,
            MAX_BAKER_LIGHTS + 1,
            DXGI_FORMAT_R32_UINT,
            slot_cpu(OFF_SRV + 15),
        );
        write_typed_srv(
            device,
            &engine.lights_baker.proxy_indices,
            0,
            MAX_BAKER_PROXIES,
            DXGI_FORMAT_R32_UINT,
            slot_cpu(OFF_SRV + 16),
        );
        write_tex2d_srv(device, &engine.lights_baker.env_lookup_map, DXGI_FORMAT_R32_UINT, slot_cpu(OFF_SRV + 18));
        write_typed_srv(
            device,
            &engine.lights_baker.light_weights_boost,
            0,
            MAX_BAKER_LIGHTS + 1,
            DXGI_FORMAT_R32_FLOAT,
            slot_cpu(OFF_SRV + 19),
        );
        // t30: cloud params + sun/ped-cone buffer at this ring slot's fixed offset (7 x float4 = 112B)
        write_struct_srv(
            device,
            &engine.persistent.cloud_params_buf,
            (ring as u64) * 112,
            7,
            16,
            slot_cpu(OFF_SRV + 30),
        );

        // Null defaults for UAV tables
        for i in 0..super::root_sig::UAV_OUT_COUNT {
            write_null_uav_tex2d(device, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(OFF_UAV_OUT + i));
        }
        write_null_uav_tex2d(device, DXGI_FORMAT_R32_FLOAT, slot_cpu(OFF_UAV_LIGHT_FB + 0));
        write_null_uav_tex2d(device, DXGI_FORMAT_R32_UINT, slot_cpu(OFF_UAV_LIGHT_FB + 1));
        for i in 0..super::root_sig::UAV_LAYERS_COUNT {
            write_null_uav_buf(device, slot_cpu(OFF_UAV_LAYERS + i));
        }
        for i in 0..super::root_sig::UAV_DEBUG_COUNT {
            write_null_uav_buf(device, slot_cpu(OFF_UAV_DEBUG + i));
        }
        write_null_uav_tex2d(device, DXGI_FORMAT_R32G32B32A32_FLOAT, slot_cpu(OFF_UAV_PROBE + 0));
        write_null_uav_tex2d(device, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(OFF_UAV_PROBE + 1));
        {
            let pdesc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: (PROBE_BYTES / 4) as u32,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            // SAFETY: live probe buffer and valid heap slot.
            unsafe {
                device.CreateUnorderedAccessView(
                    &engine.persistent.probe_gpu,
                    None::<&ID3D12Resource>,
                    Some(&pdesc),
                    slot_cpu(OFF_UAV_PROBE + 2),
                );
            }
        }
        write_null_uav_tex2d(device, DXGI_FORMAT_R32_UINT, slot_cpu(OFF_UAV_PROBE + 3));
        write_null_uav_tex2d(device, DXGI_FORMAT_R16_FLOAT, slot_cpu(OFF_UAV_PROBE + 4));
        for i in 0..super::root_sig::UAV_RR_GUIDES_COUNT {
            write_null_uav_tex2d(device, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(OFF_UAV_RR_GUIDES + i));
        }
        write_null_uav_tex2d(device, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(super::root_sig::OFF_UAV_DEBUG_OUT));
        // SHaRC persistent bindless UAVs
        write_struct_uav(device, &engine.persistent.sharc_hash_entries, SHARC_CAPACITY, 8, slot_cpu(OFF_SHARC_BINDLESS + 0));
        write_struct_uav(device, &engine.persistent.sharc_accumulation, SHARC_CAPACITY, 16, slot_cpu(OFF_SHARC_BINDLESS + 1));
        write_struct_uav(device, &engine.persistent.sharc_resolved, SHARC_CAPACITY, 16, slot_cpu(OFF_SHARC_BINDLESS + 2));
        for i in 0..MAT_TABLES_COUNT {
            write_null_raw_srv(device, slot_cpu(OFF_MAT_TABLES + i));
        }
        engine.ring_static_init[ring] = true;
    }

    let cur_per_res_gen = engine.per_res_gen ^ engine.lights_baker.per_res_gen().rotate_left(17);
    if engine.ring_per_res_gen[ring] != cur_per_res_gen {
        if let Some((local_buf, local_elems)) = engine.lights_baker.local_sampling_buf() {
            write_typed_srv(device, local_buf, 0, local_elems, DXGI_FORMAT_R32_UINT, slot_cpu(OFF_SRV + 17));
        } else {
            write_null_raw_srv(device, slot_cpu(OFF_SRV + 17));
        }
        write_tex2d_srv(device, &fr.water_hit_t, DXGI_FORMAT_R16_FLOAT, slot_cpu(OFF_SRV + 34));
        write_tex2d_uav(device, &fr.output_color, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(OFF_UAV_OUT + 0));
        write_tex2d_uav(device, &fr.throughput, DXGI_FORMAT_R32_UINT, slot_cpu(OFF_UAV_OUT + 4));
        write_tex2d_uav(device, &fr.motion_vectors, DXGI_FORMAT_R16G16_FLOAT, slot_cpu(OFF_UAV_OUT + 5));
        write_tex2d_uav(device, &fr.depth, DXGI_FORMAT_R32_FLOAT, slot_cpu(OFF_UAV_OUT + 6));
        write_tex2d_uav(device, &fr.specular_hitt, DXGI_FORMAT_R16_FLOAT, slot_cpu(OFF_UAV_OUT + 7));
        write_tex2d_uav(device, &fr.scratch_float1, DXGI_FORMAT_R16_FLOAT, slot_cpu(OFF_UAV_OUT + 8));
        if let (Some(fb_w), Some(fb_c)) = (
            engine.lights_baker.feedback_total_weight(),
            engine.lights_baker.feedback_candidates(),
        ) {
            write_tex2d_uav(device, fb_w, DXGI_FORMAT_R32_FLOAT, slot_cpu(OFF_UAV_LIGHT_FB + 0));
            write_tex2d_uav(device, fb_c, DXGI_FORMAT_R32_UINT, slot_cpu(OFF_UAV_LIGHT_FB + 1));
        } else {
            write_null_uav_tex2d(device, DXGI_FORMAT_R32_FLOAT, slot_cpu(OFF_UAV_LIGHT_FB + 0));
            write_null_uav_tex2d(device, DXGI_FORMAT_R32_UINT, slot_cpu(OFF_UAV_LIGHT_FB + 1));
        }
        {
            let arr_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_UINT,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2DARRAY,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Texture2DArray: D3D12_TEX2D_ARRAY_UAV {
                        MipSlice: 0,
                        FirstArraySlice: 0,
                        ArraySize: 4,
                        PlaneSlice: 0,
                    },
                },
            };
            // SAFETY: live 4-slice Texture2DArray and valid heap slot.
            unsafe {
                device.CreateUnorderedAccessView(
                    &fr.denoising_layers_header,
                    None::<&ID3D12Resource>,
                    Some(&arr_desc),
                    slot_cpu(OFF_UAV_LAYERS + 0),
                );
            }
        }
        write_struct_uav(
            device,
            &fr.denoising_layers_buffer,
            fr.plane_stride * DENOISING_LAYER_COUNT,
            DENOISING_LAYER_STRIDE,
            slot_cpu(OFF_UAV_LAYERS + 2),
        );
        write_tex2d_uav(device, &fr.stable_radiance, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(OFF_UAV_LAYERS + 4));
        write_tex2d_uav(device, &fr.rr_diffuse_albedo, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(OFF_UAV_RR_GUIDES + 0));
        write_tex2d_uav(device, &fr.rr_spec_albedo, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(OFF_UAV_RR_GUIDES + 1));
        write_tex2d_uav(device, &fr.rr_normals_and_roughness, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(OFF_UAV_RR_GUIDES + 2));
        write_tex2d_uav(device, &fr.rr_spec_motion_vectors, DXGI_FORMAT_R16G16_FLOAT, slot_cpu(OFF_UAV_RR_GUIDES + 3));
        write_tex2d_uav(device, &fr.rr_sss_guide, DXGI_FORMAT_R16_FLOAT, slot_cpu(OFF_UAV_RR_GUIDES + 4));
        {
            let sdesc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: (fr.sharc_path_state_bytes / 4).max(1) as u32,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            // SAFETY: live SHaRC path state buffer and valid heap slot.
            unsafe {
                device.CreateUnorderedAccessView(
                    &fr.sharc_path_state,
                    None::<&ID3D12Resource>,
                    Some(&sdesc),
                    slot_cpu(OFF_SHARC_BINDLESS + 3),
                );
            }
        }
        engine.ring_per_res_gen[ring] = cur_per_res_gen;
    }

    if restir.any()
        && let Some(ref rtxdi) = engine.rtxdi
    {
        let cur_rtxdi_gen = rtxdi.per_res_gen();
        if engine.ring_rtxdi_gen[ring] != cur_rtxdi_gen {
            if let Some((surf_buf, surf_elems)) = rtxdi.surface_data() {
                write_struct_uav(device, surf_buf, surf_elems, 64, slot_cpu(OFF_UAV_LAYERS + 5));
            }
            if let (Some(sec_pn), Some(sec_rad)) = (rtxdi.secondary_pos_norm(), rtxdi.secondary_radiance()) {
                write_tex2d_uav(device, sec_pn, DXGI_FORMAT_R32G32B32A32_FLOAT, slot_cpu(OFF_UAV_PROBE + 0));
                write_tex2d_uav(device, sec_rad, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(OFF_UAV_PROBE + 1));
            }
            rtxdi.write_descriptors(device, view_heap, base_slot);
            engine.ring_rtxdi_gen[ring] = cur_rtxdi_gen;
        }
    }

    // Dirty-chunk incremental patch for `t_RageMaterialSidecar` (`t8`, fixed offset 0 in DEFAULT VRAM).
    let _ = engine.persistent.sync_material_sidecar(list, u64::from(frame_idx));
    let _ = cloud_params_off;

    let inst_offset_count = tlas.instance_offsets.map_or(0, |(_, len)| (len / 4) as u32);
    // When `!is_frozen`, `host.rs::submit` calls `apply_submit_patch` to write all 11 submit-ordered
    // SRVs (`t0, t1, t2, t3, t5, t6, t7, t9, t10, t27, t29`) and keep their resources on `list`.
    // Skip redundant recording-time writes for those 11 slots!
    if is_frozen {
        list.mark_rtxpt_v2_graphics_submit();
        write_tlas_srv(device, tlas.tlas_gpu, slot_cpu(OFF_SRV));
        tlas.keep_on(list);
        if let Some(ref routing) = snap.routing {
            write_raw_srv(device, &routing.resource, routing.offset, routing.size, slot_cpu(OFF_SRV + 1));
            list.keep(&routing.resource);
        } else {
            write_null_raw_srv(device, slot_cpu(OFF_SRV + 1));
        }
        if let Some(ref inst_buf) = tlas.instance_descs {
            write_raw_srv(device, inst_buf, 0, u64::from(tlas.instance_count.max(1)) * 64, slot_cpu(OFF_SRV + 2));
        } else {
            write_null_raw_srv(device, slot_cpu(OFF_SRV + 2));
        }
        if let Some(ref attrs) = snap.attributes {
            write_raw_srv(device, &attrs.resource, attrs.offset, attrs.size, slot_cpu(OFF_SRV + 3));
            list.keep(&attrs.resource);
        } else {
            write_null_raw_srv(device, slot_cpu(OFF_SRV + 3));
        }
        if let Some(ref pool) = tlas.positions_pool {
            // SAFETY: live buffer.
            let pool_sz = unsafe { pool.GetDesc().Width };
            write_raw_srv(device, pool, 0, pool_sz.min(u64::from(u32::MAX) * 4), slot_cpu(OFF_SRV + 5));
            if let Some((at, len)) = tlas.instance_offsets {
                write_raw_srv(device, pool, at, len, slot_cpu(OFF_SRV + 7));
            } else {
                write_null_raw_srv(device, slot_cpu(OFF_SRV + 7));
            }
        } else {
            write_null_raw_srv(device, slot_cpu(OFF_SRV + 5));
            write_null_raw_srv(device, slot_cpu(OFF_SRV + 7));
        }
        if let Some(ref cards) = snap.shadow_cards {
            write_raw_srv(device, &cards.resource, cards.offset, cards.size, slot_cpu(OFF_SRV + 6));
            list.keep(&cards.resource);
        } else {
            write_null_raw_srv(device, slot_cpu(OFF_SRV + 6));
        }
        if let Some(ref spm) = snap.studio_ped_mat {
            write_raw_srv(device, &spm.resource, spm.offset, spm.size, slot_cpu(OFF_SRV + 9));
            list.keep(&spm.resource);
        } else {
            write_null_raw_srv(device, slot_cpu(OFF_SRV + 9));
        }
        let cube = snap.sky_cube.as_ref().unwrap_or(&engine.persistent.fallback_cube);
        write_cube_srv(device, cube, slot_cpu(OFF_SRV + 10));
        list.keep(cube);
        let mt = &snap.stage2_mat_tables;
        for (idx, opt) in [
            &mt.mat_heap,
            &mt.veh_paint_mat,
            &mt.veh_paint_flags,
            &mt.veh_inst,
            &mt.veh_decal,
            &mt.entity_emissive,
            &mt.ped_tint_2d,
        ]
        .iter()
        .enumerate()
        {
            if let Some(buf) = opt {
                if idx == 0 {
                    write_raw_srv(device, &buf.resource, buf.offset, buf.size, slot_cpu(OFF_MAT_TABLES + idx as u32));
                } else {
                    write_raw_srv_aligned(device, &buf.resource, buf.offset, buf.size, slot_cpu(OFF_MAT_TABLES + idx as u32));
                }
                list.keep(&buf.resource);
            } else {
                write_null_raw_srv(device, slot_cpu(OFF_MAT_TABLES + idx as u32));
            }
        }
    } else {
        list.set_rtxpt_v2_submit_patch(frame_inputs::RtxptV2SubmitPatch {
            view_heap_ptr,
            base_slot,
            srv_offset: OFF_SRV,
            mat_tables_offset: OFF_MAT_TABLES,
            is_water_pass: false,
            fallback_cube: engine.persistent.fallback_cube.clone(),
        });
    }

    // Dynamic per-frame RAGE G-Buffer, HDR color, water, glass, and light-clip SRVs:
    let bind_gbuf = |off: u32, opt: Option<&ID3D12Resource>, srgb: bool| {
        if let Some(tex) = opt {
            // SAFETY: live texture resource.
            let raw_fmt = unsafe { tex.GetDesc().Format };
            let fmt = if srgb
                && matches!(
                    raw_fmt,
                    DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
                )
            {
                DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
            } else {
                concrete_srv_format(raw_fmt)
            };
            write_tex2d_srv(device, tex, fmt, slot_cpu(OFF_SRV + off));
            list.keep(tex);
        } else {
            write_null_tex2d_srv(device, slot_cpu(OFF_SRV + off));
        }
    };
    bind_gbuf(20, gbuf0.as_ref(), true);
    bind_gbuf(21, gbuf1.as_ref(), false);
    bind_gbuf(22, gbuf2.as_ref(), false);
    bind_gbuf(23, Some(primary_depth), false);
    bind_gbuf(24, Some(primary_motion), false);
    bind_gbuf(25, gbuf_extra3.as_ref(), false);
    bind_gbuf(26, gbuf_extra4.as_ref(), false);
    if is_frozen {
        bind_gbuf(27, snap.title_exposure.as_ref(), false);
        bind_gbuf(29, snap.cloud_shadow.as_ref(), false);
    }
    bind_gbuf(28, Some(primary_color), false);
    bind_gbuf(31, water_surface.as_ref().map(|(t, _, _)| t), false);
    bind_gbuf(32, water_surface.as_ref().map(|(_, d, _)| d), false);
    write_struct_srv(
        device,
        &engine.persistent.light_clips_buf,
        light_clips_off,
        light_clips_count,
        std::mem::size_of::<RageLightClipData>() as u32,
        slot_cpu(OFF_SRV + 33),
    );
    if let Some(ref gl) = glass_layer {
        write_tex2d_srv(device, gl, DXGI_FORMAT_R32G32_UINT, slot_cpu(OFF_SRV + 35));
        list.keep(gl);
    } else {
        let null_u2 = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32G32_UINT,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
            },
        };
        // SAFETY: valid device and descriptor heap slot.
        unsafe { device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&null_u2), slot_cpu(OFF_SRV + 35)) };
    }
    bind_gbuf(36, glass_trans.as_ref(), false);
    bind_gbuf(37, glass_smudge.transparency_layer.as_ref(), false);
    bind_gbuf(38, gbuf_wetness.as_ref(), false);
    // t39..t41: live 1D tint indirection tables + 48B Skin SSS profile buffer (bound via `apply_submit_patch`
    // on live frames, and directly from `snap` when frozen); t42 spare null raw SRV.
    if is_frozen {
        if let Some(ref ett) = snap.entity_tint_table {
            write_raw_srv(device, &ett.resource, ett.offset, ett.size, slot_cpu(OFF_SRV + 39));
            list.keep(&ett.resource);
        } else {
            write_null_raw_srv(device, slot_cpu(OFF_SRV + 39));
        }
        if let Some(ref trt) = snap.tint_row_table {
            write_raw_srv(device, &trt.resource, trt.offset, trt.size, slot_cpu(OFF_SRV + 40));
            list.keep(&trt.resource);
        } else {
            write_null_raw_srv(device, slot_cpu(OFF_SRV + 40));
        }
        if let Some(ref sss) = snap.sss_profiles {
            write_raw_srv(device, &sss.resource, sss.offset, sss.size, slot_cpu(OFF_SRV + 41));
            list.keep(&sss.resource);
        } else {
            write_null_raw_srv(device, slot_cpu(OFF_SRV + 41));
        }
    }
    write_null_raw_srv(device, slot_cpu(OFF_SRV + 42));

    // u65: `u_NativeHdrSync` — binds GTA VI's live `primary_color` UAV.
    // SAFETY: live D3D12 resource from `dlss.rs`.
    let pcol_desc = unsafe { primary_color.GetDesc() };
    let can_sync_hdr = (pcol_desc.Flags.0 & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS.0) != 0
        && pcol_desc.Width as u32 >= render[0]
        && pcol_desc.Height >= render[1];
    if can_sync_hdr {
        let pcol_uav_fmt = concrete_srv_format(pcol_desc.Format);
        write_tex2d_uav(device, primary_color, pcol_uav_fmt, slot_cpu(OFF_UAV_PROBE + 5));
    } else {
        write_null_uav_tex2d(device, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(OFF_UAV_PROBE + 5));
    }

    // 4. Record the unmodified NVIDIA RTXPT pass graph!
    let list4: ID3D12GraphicsCommandList4 = list.list.cast().ok()?;
    let probe_px = super::probe_pixel();
    let use_gbuf = super::primary_source() == PrimarySource::GBuffer && gbuf0.is_some();
    let has_water = water_surface.is_some();
    let has_analytic_ocean = has_water || (eye_world[2].is_finite() && eye_world[2] > 0.25);
    let water_rough_bias = water_surface.as_ref().map_or(0.0f32, |(_, _, b)| *b);
    let pt_water_refl = has_water && super::skip_rage_rt_mode() != 0;
    const MAT_AUDIT_CAPTURE_FRAME: u32 = 12;
    let mat_audit_capture_now = super::mat_audit_enabled() && frame_idx == MAT_AUDIT_CAPTURE_FRAME;
    let mat_audit_heatmap = super::mat_audit_heatmap();
    let has_glass_layer = glass_layer.is_some();
    let has_glass_trans = glass_trans.is_some();
    let has_glass_smudge = glass_smudge.transparency_layer.is_some();
    let bridge_flags = u32::from(use_gbuf)
        | (u32::from(probe_px.is_some()) << 1)
        | (u32::from(has_water) << 2)
        | (u32::from(pt_water_refl) << 3)
        | (u32::from(mode == Mode::Reference) << 4)
        | (u32::from(mat_audit_capture_now) << 5)
        | (u32::from(mat_audit_heatmap) << 6)
        | (u32::from(has_glass_layer) << 7)
        | (u32::from(has_glass_trans) << 8)
        | (u32::from(has_glass_smudge) << 9)
        | (u32::from(super::skip_rage_rt_mode() != 0) << 10)
        | (u32::from(has_analytic_ocean) << 11);
    if mat_audit_capture_now {
        // Zero the 32 KiB audit/probe buffer before tracing via upload copy (zero extra descriptors/stalls).
        // SAFETY: open list; `probe_gpu` and `probe_zero` live for the process.
        unsafe {
            list.list.ResourceBarrier(&[transition(
                &engine.persistent.probe_gpu,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            list.list.CopyBufferRegion(&engine.persistent.probe_gpu, 0, &engine.persistent.probe_zero, 0, PROBE_BYTES);
            list.list.ResourceBarrier(&[transition(
                &engine.persistent.probe_gpu,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
        }
    }
    let mv_sx = if mvec_scale[0] == 0.0 { 1.0 } else { mvec_scale[0] };
    let mv_sy = if mvec_scale[1] == 0.0 { 1.0 } else { mvec_scale[1] };

    let water_z_rel: f32 = if has_analytic_ocean && eye_world[2].is_finite() {
        -eye_world[2]
    } else {
        -1.0e6
    };
    let water_time_sec: f32 = if is_frozen {
        *engine
            .water_frozen_sec
            .get_or_insert_with(|| engine.water_clock_start.elapsed().as_secs_f32() % 3600.0)
    } else {
        engine.water_frozen_sec = None;
        engine.water_clock_start.elapsed().as_secs_f32() % 3600.0
    };
    let mat_strides = snap.stage2_mat_tables.packed_strides();
    let rt_mini: [u32; 16] = [
        0, mat_strides[0], mat_strides[1], mat_strides[2], // params.x = subSampleIndex, yzw = packed Stage-2 table strides
        mv_sx.to_bits(), mv_sy.to_bits(), probe_px.map_or(0, |p| p[0]), probe_px.map_or(0, |p| p[1]),
        view_heap.count(), inst_offset_count, bridge_flags, water_rough_bias.to_bits(),
        water_z_rel.to_bits(), eye_world[0].to_bits(), eye_world[1].to_bits(), water_time_sec.to_bits(),
    ];

    let bind_common = || {
        // SAFETY: `list.list` is open with `view_heap.heap` already bound once at start of `run_frame`.
        unsafe {
            list.list.SetComputeRootSignature(&engine.pipelines.global_rs);
            list.list.SetComputeRootConstantBufferView(RP_SAMPLE_CBV, cb_gpu);
            list.list.SetComputeRoot32BitConstants(RP_MINI_CONSTS, 16, rt_mini.as_ptr().cast(), 0);
            list.list.SetComputeRootDescriptorTable(RP_SRV_TABLE, view_heap.gpu_handle(base_slot + OFF_SRV));
            list.list.SetComputeRootDescriptorTable(RP_UAV_OUT, view_heap.gpu_handle(base_slot + OFF_UAV_OUT));
            list.list.SetComputeRootDescriptorTable(RP_UAV_LIGHT_FB, view_heap.gpu_handle(base_slot + OFF_UAV_LIGHT_FB));
            list.list.SetComputeRootDescriptorTable(RP_UAV_LAYERS, view_heap.gpu_handle(base_slot + OFF_UAV_LAYERS));
            list.list.SetComputeRootDescriptorTable(RP_UAV_DEBUG, view_heap.gpu_handle(base_slot + OFF_UAV_DEBUG));
            list.list.SetComputeRootDescriptorTable(RP_UAV_PROBE, view_heap.gpu_handle(base_slot + OFF_UAV_PROBE));
            list.list.SetComputeRootDescriptorTable(RP_UAV_RR_GUIDES, view_heap.gpu_handle(base_slot + OFF_UAV_RR_GUIDES));
            list.list.SetComputeRootDescriptorTable(
                super::root_sig::RP_UAV_DEBUG_OUT,
                view_heap.gpu_handle(base_slot + super::root_sig::OFF_UAV_DEBUG_OUT),
            );
            list.list.SetComputeRootDescriptorTable(
                RP_MAT_TABLES,
                view_heap.gpu_handle(base_slot + OFF_MAT_TABLES),
            );
        }
    };

    if mode == Mode::Reference
        && !engine.ring_ref_accum_init[ring]
        && let Some(ref ref_accum) = fr.ref_accum
    {
        write_tex2d_uav(device, &fr.output_color, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(OFF_REF_ACCUM_UAVS));
        write_tex2d_uav(device, ref_accum, DXGI_FORMAT_R32G32B32A32_FLOAT, slot_cpu(OFF_REF_ACCUM_UAVS + 1));
        engine.ring_ref_accum_init[ring] = true;
    }

    // 4a-0. DXR 1.2 Hardware OMM async GPU baking (non-blocking, batched up to 24 static alpha-tested BLASes/frame during warmup).
    if !is_frozen
        && engine.pipelines.dxr12_active
        && super::omm_baker::has_work(u64::from(frame_idx))
        && let Some(shifts) = view_heap.shifts_buffer()
        && snap.routing.is_some()
    {
        crate::cardzones::own(list, "layer: RTXPT v2 OMMBake");
        // SAFETY: `shifts` is a live buffer; `view_heap.heap` is already bound on `list.list`.
        let shifts_gpu = unsafe { shifts.GetGPUVirtualAddress() };
        super::omm_baker::bake_pending(
            list,
            &list4,
            device,
            &engine.pipelines.shader_dir,
            view_heap.gpu_handle(base_slot + OFF_SRV + 1),
            shifts_gpu,
            view_heap.count(),
            u64::from(frame_idx),
        );
    }

    bind_common();

    if mode == Mode::Reference {
        // Run unbiased NEE-AT `LightsBaker::UpdateEnd` so indoor lamps & outdoor sun/sky are both
        // importance-sampled with exact unbiased MIS weights (prevents 99.99% sun-dominated variance).
        if nee_mode == super::NeeMode::NeeAt {
            crate::cardzones::own(list, "layer: RTXPT v2 Reference LightsBakerEnd");
            engine.lights_baker.update_end(
                list,
                device,
                view_heap,
                view_heap_ptr,
                &fr.depth,
                &fr.motion_vectors,
                nee_mode,
                reset_history,
            );
            engine.lights_baker.transition_for_path_tracer(list);
            bind_common();
        }
        let burst_spp = super::ref_burst_spp();
        if burst_spp > 1 {
            // Multi-frame burst accumulation: trace `burst_spp` unbiased samples per frame and
            // continue Welford FP32 accumulation across stationary/frozen frames (e.g. 64 spp x 6 = 384 spp)
            // with zero Windows GPU TDR risk!
            let base_accum = engine.ref_accum_count;
            crate::cardzones::own(list, "layer: RTXPT v2 Reference Burst");
            for k in 0..burst_spp {
                let sample_idx = base_accum.saturating_add(k);
                let mut sample_mini = rt_mini;
                sample_mini[0] = sample_idx;
                if k > 0 {
                    bind_common();
                }
                // SAFETY: open list, live root signature and 16-dword mini constants.
                unsafe {
                    list.list.SetComputeRoot32BitConstants(
                        RP_MINI_CONSTS,
                        16,
                        sample_mini.as_ptr().cast(),
                        0,
                    );
                }
                dispatch_rays(&list4, &engine.pipelines.reference, render[0], render[1]);
                // SAFETY: open list, live output/depth/ref_accum textures.
                unsafe {
                    if k == 0 {
                        list.list.ResourceBarrier(&[
                            uav_barrier(&fr.output_color),
                            uav_barrier(&fr.depth),
                        ]);
                    } else {
                        list.list.ResourceBarrier(&[uav_barrier(&fr.output_color)]);
                    }
                    let acc_consts = [render[0], render[1], sample_idx, 0u32];
                    list.list.SetComputeRootSignature(&engine.pipelines.ref_accum_rs);
                    list.list.SetComputeRoot32BitConstants(0, 4, acc_consts.as_ptr().cast(), 0);
                    list.list.SetComputeRootDescriptorTable(1, view_heap.gpu_handle(base_slot + OFF_REF_ACCUM_UAVS));
                    list.list.SetPipelineState(&engine.pipelines.ref_accum);
                    list.list.Dispatch(render[0].div_ceil(8), render[1].div_ceil(8), 1);
                    list.list.ResourceBarrier(&[
                        uav_barrier(&fr.output_color),
                        uav_barrier(fr.ref_accum.as_ref().expect("ref_accum ensured in Reference mode")),
                    ]);
                }
            }
            // Apply single-frame sky / ocean water / distant horizon handoff once onto the converged buffer.
            bind_common();
            // SAFETY: open list, live sky_handoff PSO, depth and output_color UAVs.
            unsafe {
                list.list.ResourceBarrier(&[uav_barrier(&fr.depth)]);
                list.list.SetPipelineState(&engine.pipelines.sky_handoff);
                list.list.Dispatch(render[0].div_ceil(8), render[1].div_ceil(8), 1);
                list.list.ResourceBarrier(&[uav_barrier(&fr.output_color)]);
            }
            engine.ref_accum_count = base_accum.saturating_add(burst_spp);
            tracing::info!(
                burst_spp,
                total_spp = engine.ref_accum_count,
                frame_idx,
                "RTXPT v2 Reference burst accumulation progress"
            );
        } else {
            crate::cardzones::own(list, "layer: RTXPT v2 Reference");
            dispatch_rays(&list4, &engine.pipelines.reference, render[0], render[1]);
            // SAFETY: open list, live output/depth textures.
            unsafe {
                list.list.ResourceBarrier(&[
                    uav_barrier(&fr.output_color),
                    uav_barrier(&fr.depth),
                ]);
                // Sky / ocean water / distant horizon beyond Near TLAS so Reference matches Ultra 1:1.
                list.list.SetPipelineState(&engine.pipelines.sky_handoff);
                list.list.Dispatch(render[0].div_ceil(8), render[1].div_ceil(8), 1);
                list.list.ResourceBarrier(&[uav_barrier(&fr.output_color)]);
                // FP32 Welford multi-frame accumulation while camera is stationary.
                let acc_consts = [render[0], render[1], engine.ref_accum_count, 0u32];
                list.list.SetComputeRootSignature(&engine.pipelines.ref_accum_rs);
                list.list.SetComputeRoot32BitConstants(0, 4, acc_consts.as_ptr().cast(), 0);
                list.list.SetComputeRootDescriptorTable(1, view_heap.gpu_handle(base_slot + OFF_REF_ACCUM_UAVS));
                list.list.SetPipelineState(&engine.pipelines.ref_accum);
                list.list.Dispatch(render[0].div_ceil(8), render[1].div_ceil(8), 1);
                list.list.ResourceBarrier(&[
                    uav_barrier(&fr.output_color),
                    uav_barrier(fr.ref_accum.as_ref().expect("ref_accum ensured in Reference mode")),
                ]);
            }
            engine.ref_accum_count = engine.ref_accum_count.saturating_add(1);
            if matches!(engine.ref_accum_count, 1 | 16 | 32 | 64 | 128) {
                tracing::info!(accum = engine.ref_accum_count, "RTXPT v2 Reference accumulation progress");
            }
        }
    } else {
        // 4a. DenoisingLayers Build (primary + PSR layers -> outputs `fr.depth` & `fr.motion_vectors`)
        crate::cardzones::own(list, "layer: RTXPT v2 BuildLayers");
        dispatch_rays(&list4, &engine.pipelines.build_layers, render[0], render[1]);
        // SAFETY: open list, live layer buffers.
        unsafe {
            let mut b = vec![
                uav_barrier(&fr.denoising_layers_header),
                uav_barrier(&fr.denoising_layers_buffer),
                uav_barrier(&fr.stable_radiance),
                uav_barrier(&fr.depth),
                uav_barrier(&fr.motion_vectors),
                uav_barrier(&fr.throughput),
            ];
            if let Some(ref rtxdi) = engine.rtxdi
                && let Some((surf_buf, _)) = rtxdi.surface_data()
            {
                b.push(uav_barrier(surf_buf));
            }
            list.list.ResourceBarrier(&b);
        }

        // 4b. Upstream NEE-AT `LightsBaker::UpdateEnd` (motion-reprojects previous feedback into
        //     8x8 tile local light caches `t_LightLocalSamplingBuffer` and clears reservoirs for `Fill`).
        //     Skipped when `ReSTIR PT` is active since `Fill` is skipped and PT uses `RtxdiPass` lights.
        if nee_mode == super::NeeMode::NeeAt && !restir.use_pt() {
            crate::cardzones::own(list, "layer: RTXPT v2 LightsBakerEnd");
            engine.lights_baker.update_end(
                list,
                device,
                view_heap,
                view_heap_ptr,
                &fr.depth,
                &fr.motion_vectors,
                nee_mode,
                reset_history,
            );
            engine.lights_baker.transition_for_path_tracer(list);
            bind_common();
        }

        // 4b-2. Official Upstream NVIDIA RTXDI Presampling (`PresampleLights` + `PresampleEnvironmentMap`)
        // Route the directional sun into `infiniteLightBufferRegion` (`kDirectional`) and true
        // local point/spot/rect emitters into `localLightBufferRegion`, matching `PrepareLightsPass.cpp:318-321`.
        if mode != Mode::Reference
            && restir.any()
            && let Some(ref mut rtxdi) = engine.rtxdi
        {
            crate::cardzones::own(list, "layer: RTXPT v2 RTXDI Begin");
            let has_sun_at_zero = engine
                .light_scratch
                .hashes
                .first()
                .is_some_and(|&h| h == 0x554E_0000_0000_0001u64 || h == 0x554E_0000_0000_0002u64);
            let local_start = usize::from(has_sun_at_zero);
            let sun_raw = snap.sun_dir_to;
            let sun_len = (sun_raw[0] * sun_raw[0] + sun_raw[1] * sun_raw[1] + sun_raw[2] * sun_raw[2]).sqrt();
            let infinite_sun = if snap.sun_valid
                && sun_len > 1e-4
                && sun_raw[2] / sun_len > -0.05
                && snap.sun_radiance_si.iter().any(|&v| v > 1e-5)
            {
                let sun_dir = [sun_raw[0] / sun_len, sun_raw[1] / sun_len, sun_raw[2] / sun_len];
                let half_ang = snap.sun_half_angle_rad.clamp(0.005, 0.05);
                let solid_angle = 2.0 * std::f32::consts::PI * (1.0 - half_ang.cos());
                let inv_omega = 1.0 / solid_angle.max(1e-7);
                let trans = if snap.sun_trans_rgb.iter().any(|&v| v > 1e-4) {
                    snap.sun_trans_rgb
                } else {
                    [1.0, 1.0, 1.0]
                };
                let rad = [
                    (snap.sun_radiance_si[0] * trans[0] * pre_exp * cloud_base * inv_omega).max(0.0),
                    (snap.sun_radiance_si[1] * trans[1] * pre_exp * cloud_base * inv_omega).max(0.0),
                    (snap.sun_radiance_si[2] * trans[2] * pre_exp * cloud_base * inv_omega).max(0.0),
                ];
                Some(make_directional_light(sun_dir, half_ang, rad))
            } else {
                None
            };
            rtxdi.begin_frame(
                list,
                view_heap,
                base_slot,
                cb_gpu,
                &rt_mini,
                render,
                frame_idx,
                snap.sky_cube.is_some(),
                ENV_IMP_MIPS,
                restir,
                &engine.light_scratch.lights[local_start..],
                &engine.light_scratch.lights_ex[local_start..],
                &engine.light_scratch.hashes[local_start..],
                infinite_sun,
                delta_cam,
                prev_delta_cam,
                reset_history,
            );
            bind_common();
        }

        // 4c & 4d. SHaRC + PathTracer Fill (skipped when `DARNER_RTXPT_V2_RESTIR=pt`, since ReSTIR DI
        //          + ReSTIR PT Enhanced trace all direct + multi-bounce indirect paths directly).
        if !restir.use_pt() {
            // 4c. SHaRC Update (1/25 sub-sampled, `RTXPT_SKIP_NEEAT_FEEDBACK=1`, upstream 8/4 bounces) + SHaRC Resolve
            crate::cardzones::own(list, "layer: RTXPT v2 SHaRC Train");
            // SAFETY: open list, live SHaRC CB slice with `bounce_count=8, diffuse_bounce_count=4`.
            unsafe {
                list.list.SetComputeRootConstantBufferView(0, sharc_cb_gpu);
            }
            let sharc_w = render[0].div_ceil(6).max(1);
            let sharc_h = render[1].div_ceil(6).max(1);
            dispatch_rays(&list4, &engine.pipelines.sharc_train, sharc_w, sharc_h);
            // SAFETY: open list, restore primary CB and barrier live SHaRC buffers.
            unsafe {
                list.list.SetComputeRootConstantBufferView(0, cb_gpu);
                list.list.ResourceBarrier(&[
                    uav_barrier(&engine.persistent.sharc_hash_entries),
                    uav_barrier(&engine.persistent.sharc_accumulation),
                ]);
            }
            crate::cardzones::own(list, "layer: RTXPT v2 SHaRC Resolve");
            // SAFETY: open list, live SHaRC buffers.
            unsafe {
                list.list.SetPipelineState(&engine.pipelines.sharc_resolve);
                list.list.Dispatch(SHARC_CAPACITY.div_ceil(256), 1, 1);
                list.list.ResourceBarrier(&[uav_barrier(&engine.persistent.sharc_resolved)]);
            }

            // 4d. PathTracer Fill (1 spp full / ReSTIR DI+GI / SobolBlock 3/4, 1/2, 1/4 + NEE-AT + SHaRC GI)
            crate::cardzones::own(list, "layer: RTXPT v2 Fill");
            let (fill_pipe, fill_dims) = if let Some(restir_pipe) = engine.pipelines.fill_restir_for(restir) {
                (restir_pipe, render)
            } else {
                match preset_cfg.sub_sampling {
                    SubSamplingMode::Off => (&engine.pipelines.fill, render),
                    SubSamplingMode::ThreeQuarters => {
                        (&engine.pipelines.fill_3q, SubSamplingMode::ThreeQuarters.sobol_dispatch_dims(render))
                    }
                    SubSamplingMode::Half => {
                        (&engine.pipelines.fill_half, SubSamplingMode::Half.sobol_dispatch_dims(render))
                    }
                    SubSamplingMode::Quarter => {
                        (&engine.pipelines.fill_quarter, SubSamplingMode::Quarter.sobol_dispatch_dims(render))
                    }
                }
            };
            dispatch_rays(&list4, fill_pipe, fill_dims[0], fill_dims[1]);
            // SAFETY: open list, live layer & hitT buffers.
            unsafe {
                list.list.ResourceBarrier(&[
                    uav_barrier(&fr.denoising_layers_buffer),
                    uav_barrier(&fr.specular_hitt),
                ]);
            }
        }

        // 4d-2. Official Upstream NVIDIA RTXDI (`ReSTIR DI` + `ReSTIR GI` / `FusedDIGIFinal` / `ReSTIR PT Enhanced`)
        if restir.any()
            && let Some(ref rtxdi) = engine.rtxdi
        {
            crate::cardzones::own(list, "layer: RTXPT v2 RTXDI");
            if restir.use_gi()
                && let (Some(sec_pn), Some(sec_rad)) = (rtxdi.secondary_pos_norm(), rtxdi.secondary_radiance())
            {
                // SAFETY: open list, live ReSTIR GI surface/radiance UAVs.
                unsafe {
                    list.list.ResourceBarrier(&[uav_barrier(sec_pn), uav_barrier(sec_rad)]);
                }
            }
            rtxdi.execute(
                list,
                view_heap,
                base_slot,
                cb_gpu,
                &rt_mini,
                render,
                restir,
                &fr.denoising_layers_buffer,
                &fr.specular_hitt,
                reset_history,
            );
            bind_common();
        }

        // 4d. DenoiseSpecHitT (2-pass ping/pong) + PrepareDLSSRRGuides (official NVIDIA guides)
        crate::cardzones::own(list, "layer: RTXPT v2 DenoiseSpecHitT");
        let gx = render[0].div_ceil(8);
        let gy = render[1].div_ceil(8);
        let dgb_ping: [u32; 16] = [render[0], render[1], render[0], render[1], 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        let dgb_pong: [u32; 16] = [render[0], render[1], render[0], render[1], 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        // SAFETY: open list with global_rs and descriptor heap bound.
        unsafe {
            list.list.SetPipelineState(&engine.pipelines.denoise_spechitt);
            list.list.SetComputeRoot32BitConstants(RP_MINI_CONSTS, 16, dgb_ping.as_ptr().cast(), 0);
            list.list.Dispatch(gx, gy, 1);
            list.list.ResourceBarrier(&[uav_barrier(&fr.scratch_float1)]);
            list.list.SetComputeRoot32BitConstants(RP_MINI_CONSTS, 16, dgb_pong.as_ptr().cast(), 0);
            list.list.Dispatch(gx, gy, 1);
            list.list.ResourceBarrier(&[uav_barrier(&fr.specular_hitt)]);
        }

        crate::cardzones::own(list, "layer: RTXPT v2 PrepareDLSSRRGuides");
        // SAFETY: open list with global_rs and descriptor heap bound.
        unsafe {
            list.list.SetPipelineState(&engine.pipelines.prepare_rr_guides);
            list.list.Dispatch(gx, gy, 1);
            list.list.ResourceBarrier(&[
                uav_barrier(&fr.output_color),
                uav_barrier(&fr.rr_diffuse_albedo),
                uav_barrier(&fr.rr_spec_albedo),
                uav_barrier(&fr.rr_normals_and_roughness),
                uav_barrier(&fr.rr_spec_motion_vectors),
            ]);
        }

        // 4d-3. Native-Parity Golubev-Burley Skin SSS Resolve (`V2SkinSss.hlsl`) + `DLSSD.ScreenSpaceSubsurfaceScatteringGuide`.
        //       Reuses `fr.stable_radiance` (unused after `PrepareDLSSRRGuides`) for diffuse-only pre-scatter storage
        //       so crisp dual-lobe GGX skin pores are never blurred, then writes R16F luminance delta to `fr.rr_sss_guide`.
        crate::cardzones::own(list, "layer: RTXPT v2 SkinSSS");
        // SAFETY: open list with global_rs and descriptor heap bound.
        unsafe {
            list.list.SetComputeRoot32BitConstants(RP_MINI_CONSTS, 16, rt_mini.as_ptr().cast(), 0);
            list.list.SetPipelineState(&engine.pipelines.skin_sss_prefilter);
            list.list.Dispatch(gx, gy, 1);
            list.list.ResourceBarrier(&[uav_barrier(&fr.stable_radiance)]);
            list.list.SetPipelineState(&engine.pipelines.skin_sss_resolve);
            list.list.Dispatch(gx, gy, 1);
            list.list.ResourceBarrier(&[
                uav_barrier(&fr.output_color),
                uav_barrier(&fr.rr_sss_guide),
            ]);
        }

        // 4e. Sky Dome (4K clouds), Distant Horizon (> ~180 m Near TLAS), & Ocean Water Handoff.
        //     `dlss.rs` immediately transitions all 8 guide textures `UAV -> NON_PIXEL_SHADER_RESOURCE`,
        //     which implicitly flushes UAV writes; only emit explicit UAV barriers when dumping raw frames.
        crate::cardzones::own(list, "layer: RTXPT v2 SkyHandoff");
        // SAFETY: open list with global_rs and descriptor heap bound.
        unsafe {
            list.list.SetPipelineState(&engine.pipelines.sky_handoff);
            list.list.SetComputeRoot32BitConstants(RP_MINI_CONSTS, 16, rt_mini.as_ptr().cast(), 0);
            list.list.Dispatch(gx, gy, 1);
            if super::dump_dir().is_some() {
                list.list.ResourceBarrier(&[
                    uav_barrier(&fr.output_color),
                    uav_barrier(&fr.depth),
                    uav_barrier(&fr.motion_vectors),
                    uav_barrier(&fr.specular_hitt),
                    uav_barrier(&fr.rr_diffuse_albedo),
                    uav_barrier(&fr.rr_spec_albedo),
                    uav_barrier(&fr.rr_normals_and_roughness),
                    uav_barrier(&fr.rr_spec_motion_vectors),
                ]);
            }
        }
    }

    // 4f. Sync final pre-exposed RTXPT v2 HDR radiance back into GTA VI's native `primary_color`
    //     AND reduce frame SI average luminance (`geo_mean`, `arith_mean`) into `probe_gpu[224..240]`
    //     so GTA VI's own unmodified `00fae01469d3945d` auto-exposure pass adapts directly to the
    //     real path-traced HDR image even when RAGE GI/AO/shadow-mask passes are retired.
    let ran_avg_lum_sync = mode != Mode::Reference;
    if ran_avg_lum_sync {
        crate::cardzones::own(list, "layer: RTXPT v2 SyncHdr");
        let gx = render[0].div_ceil(8);
        let gy = render[1].div_ceil(8);
        let sync_mini: [u32; 16] = [
            inv_pre_exp.to_bits(),
            u32::from(can_sync_hdr),
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        // SAFETY: open list with global_rs & view_heap bound; `primary_color` arrives in SRV state
        // from `dlss.rs::input_resource` and returns to SRV state right after this dispatch.
        unsafe {
            if can_sync_hdr {
                list.list.ResourceBarrier(&[
                    uav_barrier(&fr.output_color),
                    uav_barrier(&engine.persistent.probe_gpu),
                    transition(
                        primary_color,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    ),
                ]);
            } else {
                list.list.ResourceBarrier(&[
                    uav_barrier(&fr.output_color),
                    uav_barrier(&engine.persistent.probe_gpu),
                ]);
            }
            list.list.SetPipelineState(&engine.pipelines.sync_hdr);
            list.list.SetComputeRoot32BitConstants(RP_MINI_CONSTS, 16, sync_mini.as_ptr().cast(), 0);
            list.list.Dispatch(gx, gy, 1);
            if can_sync_hdr {
                list.list.ResourceBarrier(&[transition(
                    primary_color,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )]);
            }
        }
    }

    engine.prev_output_pre_exp = pre_exp;

    // Readback GPU forensic probe / material audit (full 32 KiB) OR SI avg-luminance + 64-bin histogram + 64B SSS telemetry (336B, zero stalls!).
    const AVG_LUM_BASE: u64 = 28_672;
    const AVG_LUM_BYTES: u64 = 272; // 16B raw sums + 256B 64-bin log2 tile histogram
    const SSS_TEL_BASE: u64 = 28_944;
    const SSS_TEL_BYTES: u64 = 64; // 16 dwords written by V2SkinSss.hlsl
    const AVG_AND_SSS_BYTES: u64 = AVG_LUM_BYTES + SSS_TEL_BYTES;
    if probe_px.is_some() || mat_audit_capture_now || ran_avg_lum_sync {
        let off = (ring as u64) * PROBE_BYTES;
        let (src_off, copy_len) = if probe_px.is_some() || mat_audit_capture_now {
            (0u64, PROBE_BYTES)
        } else {
            (AVG_LUM_BASE, AVG_AND_SSS_BYTES)
        };
        // SAFETY: open list; `probe_gpu` and `probe_rb` stay alive for the process.
        unsafe {
            list.list.ResourceBarrier(&[
                transition(&engine.persistent.probe_gpu, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
            ]);
            list.list.CopyBufferRegion(
                &engine.persistent.probe_rb,
                off + src_off,
                &engine.persistent.probe_gpu,
                src_off,
                copy_len,
            );
            list.list.ResourceBarrier(&[
                transition(&engine.persistent.probe_gpu, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ]);
        }
    }
    if ran_avg_lum_sync {
        engine.avg_lum_warmup_frames = engine.avg_lum_warmup_frames.saturating_add(1);
    }
    // Wait only `RING_SLOTS` (4) frames after startup / history reset for readback latency so
    // switching Stock -> NEE-AT never lets GTA VI's auto-exposure (`00fae01469d3945d`) read 16 frames
    // of dark skipped-RAGE primary_color and spike exposure upward by +0.5 EV.
    if ran_avg_lum_sync && frame_idx >= RING_SLOTS as u32 && engine.avg_lum_warmup_frames >= RING_SLOTS as u32 {
        let read_slot = (ring + 1) % RING_SLOTS;
        let mut lum_buf = [0u32; 68];
        // SAFETY: `probe_rb_ptr` is permanently mapped and `read_slot` is >= 3 frames old.
        unsafe {
            std::ptr::copy_nonoverlapping(
                engine.persistent.probe_rb_ptr.add(read_slot * PROBE_BYTES as usize + AVG_LUM_BASE as usize),
                lum_buf.as_mut_ptr().cast::<u8>(),
                AVG_LUM_BYTES as usize,
            );
        }
        let groups = lum_buf[3];
        if groups >= 100 {
            let g = f64::from(groups);
            let raw_arith_si = (f64::from(lum_buf[0]) + f64::from(lum_buf[1]) / 65536.0) / g;
            let log2_avg = f64::from(lum_buf[2]) / (2048.0 * g) - 16.0;
            let geo_si = 2.0_f64.powf(log2_avg);

            // Decode exact percentile + highlight-band SI luminance from the 64-bin log2 tile
            // histogram (`[-14, +18]` EV, 0.5 EV/bin) matching GTA VI's native `t_AvgLuminance.xyz`
            // contract (`x = median/P50`, `y = highlight-weighted upper band P80..P92`, `z = P98`).
            let hist = &lum_buf[4..68];
            let hist_total: u64 = hist.iter().map(|&c| u64::from(c)).sum();
            let pct_si = |q_num: u64, q_den: u64| -> f64 {
                if hist_total == 0 {
                    return raw_arith_si;
                }
                let target = (hist_total * q_num) / q_den;
                let mut acc = 0u64;
                for (b, &cnt) in hist.iter().enumerate() {
                    let c = u64::from(cnt);
                    if acc + c > target && c > 0 {
                        let frac = (target - acc) as f64 / (c as f64);
                        let ev = -14.0 + (b as f64 + frac) * 0.5;
                        return 2.0_f64.powf(ev);
                    }
                    acc += c;
                }
                2.0_f64.powf(18.0)
            };
            let band_mean_si = |lo_num: u64, hi_num: u64, den: u64| -> f64 {
                if hist_total < 100 {
                    return raw_arith_si;
                }
                let lo_cut = (hist_total * lo_num) / den;
                let hi_cut = (hist_total * hi_num) / den;
                let mut seen = 0u64;
                let mut kept = 0u64;
                let mut weighted_lin = 0.0_f64;
                for (b, &cnt) in hist.iter().enumerate() {
                    let c = u64::from(cnt);
                    let s = seen;
                    let e = seen + c;
                    seen = e;
                    let o_lo = s.max(lo_cut);
                    let o_hi = e.min(hi_cut);
                    if o_hi > o_lo {
                        let take = o_hi - o_lo;
                        let bin_ev = -14.0 + (b as f64 + 0.5) * 0.5;
                        weighted_lin += 2.0_f64.powf(bin_ev) * (take as f64);
                        kept += take;
                    }
                }
                if kept > 0 { weighted_lin / (kept as f64) } else { raw_arith_si }
            };
            let p50_si = pct_si(50, 100);
            let p85_si = pct_si(85, 100);
            let p90_si = pct_si(90, 100);
            let p98_si = pct_si(98, 100);
            // Match Stock GTA VI's `ComputeAverageLuminanceFromHistogramCS` middle trimmed band
            // `[lowPercent, 1 - highPercent]` over Stock's albedo-free SI luminance (`V2SyncNativeHdrCS`).
            let hi_band_si = band_mean_si(20, 92, 100);
            if hi_band_si.is_finite() && p50_si.is_finite() && p98_si.is_finite() && hi_band_si > 1e-5 {
                frame_inputs::note_rtxpt_avg_lum(p50_si as f32, hi_band_si as f32, p98_si as f32);
                if frame_idx == 25 || frame_idx == 60 || frame_idx == 450 || frame_idx == 500 || (frame_idx % 120 == 0) {
                    let mut sss_tel = [0u32; 16];
                    // SAFETY: `probe_rb_ptr` is permanently mapped and `read_slot` is >= 3 frames old.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            engine.persistent.probe_rb_ptr.add(read_slot * PROBE_BYTES as usize + SSS_TEL_BASE as usize),
                            sss_tel.as_mut_ptr().cast::<u8>(),
                            SSS_TEL_BYTES as usize,
                        );
                    }
                    let act = sss_tel[1].max(1) as f64;
                    let avg_rad_px = f64::from(sss_tel[6]) / (16.0 * act);
                    let avg_abs_delta = f64::from(sss_tel[7]) / (1000.0 * act);
                    let avg_orig_luma = f64::from(sss_tel[8]) / (1000.0 * act);
                    tracing::info!(
                        frame_idx,
                        p50_si,
                        hi_band_si,
                        p85_si,
                        p90_si,
                        p98_si,
                        raw_arith_si,
                        geo_si,
                        "RTXPT v2 SI luminance histogram summary"
                    );
                    tracing::info!(
                        frame_idx,
                        skin_px = sss_tel[0],
                        active_sss_px = sss_tel[1],
                        live_prof_px = sss_tel[2],
                        backlit_a_px = sss_tel[3],
                        max_e4a = sss_tel[4],
                        max_e4b = sss_tel[5],
                        avg_rad_px = format_args!("{avg_rad_px:.2}"),
                        avg_abs_delta = format_args!("{avg_abs_delta:.4}"),
                        avg_orig_luma = format_args!("{avg_orig_luma:.4}"),
                        eye_px = sss_tel[9],
                        skin_ao_lt1_px = sss_tel[11],
                        "RTXPT v2 live Skin SSS & Eye GPU telemetry"
                    );
                }
            }
        }
    }
    if super::mat_audit_enabled() && frame_idx == MAT_AUDIT_CAPTURE_FRAME + RING_SLOTS as u32 {
        let audit_slot = (MAT_AUDIT_CAPTURE_FRAME as usize) % RING_SLOTS;
        let mut audit_bytes = vec![0u8; PROBE_BYTES as usize];
        // SAFETY: `probe_rb_ptr` is permanently mapped and `audit_slot` is `RING_SLOTS` frames old.
        unsafe {
            std::ptr::copy_nonoverlapping(
                engine.persistent.probe_rb_ptr.add(audit_slot * PROBE_BYTES as usize),
                audit_bytes.as_mut_ptr(),
                PROBE_BYTES as usize,
            );
        }
        let out_path = super::mat_audit_out_path();
        super::mat_audit::emit_once(MAT_AUDIT_CAPTURE_FRAME, &audit_bytes, out_path.as_deref());
    }
    if let Some([px, py]) = probe_px {
        let now_frame = crate::queue::presented();
        let in_trace_win = (74..=84).contains(&frame_idx)
            || (259..=270).contains(&frame_idx)
            || (399..=410).contains(&frame_idx);
        if frame_idx >= RING_SLOTS as u32 && (in_trace_win || now_frame >= engine.last_probe_frame + 60) {
            if !in_trace_win {
                engine.last_probe_frame = now_frame;
            }
            let read_slot = (ring + 1) % RING_SLOTS;
            let probe_frame = frame_idx.saturating_sub((RING_SLOTS - 1) as u32);
            let mut raw = [0u32; 48];
            // SAFETY: `probe_rb_ptr` is permanently mapped and `read_slot` is >= 3 frames old.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    engine.persistent.probe_rb_ptr.add(read_slot * PROBE_BYTES as usize),
                    raw.as_mut_ptr().cast::<u8>(),
                    raw.len() * 4,
                );
            }
            let f = |i: usize| f32::from_bits(raw[i]);
            let sc = super::material_sidecar::read_direct(raw[25] as usize);
            tracing::info!(
                probe_frame,
                px, py,
                pos_w = ?[f(0), f(1), f(2)],
                hit_t = f(3),
                gbuf_t = f(15),
                diffuse = ?[f(4), f(5), f(6)],
                roughness = f(7),
                normal_w = ?[f(12), f(13), f(14)],
                face_n = ?[f(16), f(17), f(18)],
                translucency = f(19),
                diag_n_hit_t = f(22),
                used_gbuf = f(23) > 0.5,
                mat_id = raw[24],
                route_idx = raw[25],
                sc_type_id = sc.shader_type_flags & 0xFFFF,
                sc_schema = (sc.shader_type_flags >> 16) & 3,
                sc_flags = format_args!("{:#x}", sc.shader_type_flags >> 18),
                sc_pbr = format_args!("{:#x}", sc.pbr_packed0),
                sc_diff = sc.diffuse_srv_check,
                sc_spec = sc.spec_srv,
                sc_spec2 = format_args!("{:#x}", sc.spec2_srv),
                word0 = format_args!("{:#x}", raw[26]),
                inst_idx = raw[27],
                inst_mask = format_args!("{:#x}", raw[28]),
                hit_kind = raw[29],
                cloud_trans = f(30),
                hw_depth = f(31),
                sun_hit_t = f(32),
                sun_inst_id = format_args!("{:#x}", raw[33]),
                sun_route = raw[34],
                sun_rflags = format_args!("{:#x}", raw[35]),
                sun_word0 = format_args!("{:#x}", raw[36]),
                sun_front = (raw[37] & 1) != 0,
                sun_cands = (raw[37] >> 8) & 0xFF,
                sun_mask = format_args!("{:#x}", (raw[37] >> 16) & 0xFF),
                card_rflags = format_args!("{:#x}", raw[38]),
                card_front = (raw[39] & 1) != 0,
                card_commit = (raw[39] & 2) != 0,
                card_uv = ?[f(40), f(41)],
                card_alpha_y = f(42),
                card_cutoff = f(43),
                card_tex = raw[44],
                card_idx = raw[45],
                card_alpha_x = f(46),
                card_t = f(47),
                "RTXPT v2 1-pixel forensic probe"
            );
        }
    }

    // Optional 1-shot offline raw frame dump (`DARNER_RTXPT_V2_DUMP=<dir>`): captures both
    // GTA VI's raw G-buffer inputs AND RTXPT v2's pre-RR outputs in one clean snapshot!
    if super::dump_dir().is_some() {
        let mut tex_list: Vec<(&'static str, &ID3D12Resource)> = Vec::with_capacity(16);
        tex_list.push(("stock_color", primary_color));
        tex_list.push(("depth", primary_depth));
        tex_list.push(("motion", primary_motion));
        if let Some(ref t) = gbuf0 { tex_list.push(("gbuf0_albedo", t)); }
        if let Some(ref t) = gbuf1 { tex_list.push(("gbuf1_normals", t)); }
        if let Some(ref t) = gbuf2 { tex_list.push(("gbuf2_specular", t)); }
        if let Some(ref t) = gbuf_extra3 { tex_list.push(("gbuf_extra3", t)); }
        if let Some(ref t) = gbuf_extra4 { tex_list.push(("gbuf_extra4", t)); }
        if let Some(ref t) = gbuf_wetness { tex_list.push(("gbuf_wetness", t)); }
        if let Some((ref wt, ref wd, _)) = water_surface {
            tex_list.push(("water_surface", wt));
            tex_list.push(("water_depth", wd));
        }
        if let Some(ref gl) = glass_layer { tex_list.push(("glass_layer", gl)); }
        if let Some(ref gt) = glass_trans { tex_list.push(("glass_trans", gt)); }
        if let Some(ref gs) = glass_smudge.transparency_layer { tex_list.push(("glass_smudge", gs)); }
        tex_list.push(("rtxpt_color", &fr.output_color));
        tex_list.push(("rtxpt_depth", &fr.depth));
        tex_list.push(("rtxpt_diff_albedo", &fr.rr_diffuse_albedo));
        tex_list.push(("rtxpt_spec_albedo", &fr.rr_spec_albedo));
        tex_list.push(("rtxpt_normals_rough", &fr.rr_normals_and_roughness));
        tex_list.push(("rtxpt_spec_hitt", &fr.specular_hitt));
        let meta = format!(
            "{{\n  \"frame_idx\": {},\n  \"render\": [{}, {}],\n  \"mode\": \"{:?}\",\n  \"eye\": [{:.4}, {:.4}, {:.4}],\n  \"jitter\": [{:.6}, {:.6}],\n  \"mvec_scale\": [{:.4}, {:.4}],\n  \"pre_exposure\": {:.6},\n  \"inv_pre_exposure\": {:.4},\n  \"title_exp_linear\": {:.6},\n  \"has_sky_cube\": {},\n  \"has_routing\": {},\n  \"cloud_shadow_active\": {},\n  \"cloud_base_max\": {:.4},\n  \"has_water\": {},\n  \"water_rough_bias\": {:.6},\n  \"tlas_instances\": {},\n  \"light_count\": {},\n  \"local_lights\": {},\n  \"sun_valid\": {},\n  \"sun_dir_to\": [{:.5}, {:.5}, {:.5}],\n  \"sun_radiance_si\": [{:.4}, {:.4}, {:.4}],\n  \"sun_trans_rgb\": [{:.4}, {:.4}, {:.4}]\n}}\n",
            frame_idx, render[0], render[1], mode,
            eye_world[0], eye_world[1], eye_world[2],
            jitter[0], jitter[1], mvec_scale[0], mvec_scale[1], pre_exp, inv_pre_exp,
            snap.title_exp_linear, snap.sky_cube.is_some(), snap.routing.is_some(), cloud_active, cloud_base, has_water, water_rough_bias,
            tlas.instance_count,
            light_count, snap.local_lights.len(), snap.sun_valid,
            snap.sun_dir_to[0], snap.sun_dir_to[1], snap.sun_dir_to[2],
            snap.sun_radiance_si[0], snap.sun_radiance_si[1], snap.sun_radiance_si[2],
            snap.sun_trans_rgb[0], snap.sun_trans_rgb[1], snap.sun_trans_rgb[2],
        );
        dumper::maybe_dump_frame(list, u64::from(frame_idx), render, &snap, &tex_list, meta);
    }

    // Frame-locked screenshot harness (`DARNER_RR_SHOT_DIR` + `DARNER_RR_SHOT_FRAMES`, e.g. `260-264`).
    // Per-frame temporal stability trace when forensic probe is active (`DARNER_RTXPT_V2_PROBE`).
    if super::probe_pixel().is_some()
        && ((72..=82).contains(&frame_idx) || (256..=266).contains(&frame_idx) || (396..=406).contains(&frame_idx))
    {
        let hero = crate::rt::hero_tlas_dest();
        let sky_ptr = snap.sky_cube.as_ref().map_or(0usize, |r| r.as_raw() as usize);
        tracing::info!(
            frame_idx,
            tlas_dest = format_args!("{:#x}", tlas.title_dest),
            hero_dest = format_args!("{:#x}", hero),
            tlas_match = (hero != 0 && tlas.title_dest == hero),
            tlas_instances = tlas.instance_count,
            inv_pre_exp,
            pre_exp,
            title_exp = snap.title_exp_linear,
            dlss_pre_exp = pre_exposure_param,
            light_count,
            local_lights = snap.local_lights.len(),
            sun_irrad = snap.sun_radiance_si[0],
            sky_ptr = format_args!("{:#x}", sky_ptr),
            jitter = ?jitter,
            "RTXPT v2 frame stability trace"
        );
    }

    maybe_request_frame_shot(frame_idx);

    if frame_idx == 60 {
        tracing::info!(
            frame_idx,
            tlas_instances = tlas.instance_count,
            has_sky = snap.sky_cube.is_some(),
            has_routing = snap.routing.is_some(),
            attrs_bytes = snap.attributes.as_ref().map_or(0, |b| b.size),
            cards_bytes = snap.shadow_cards.as_ref().map_or(0, |b| b.size),
            cloud_active,
            cloud_base,
            has_water,
            has_glass_layer,
            has_glass_trans,
            has_glass_smudge,
            title_exp = snap.title_exp_linear,
            inv_pre_exp,
            pre_exp,
            sun_valid = snap.sun_valid,
            sun_dir = ?snap.sun_dir_to,
            sun_half_ang_deg = snap.sun_half_angle_rad.to_degrees(),
            sun_irrad = ?snap.sun_radiance_si,
            local_lights = snap.local_lights.len(),
            light_count,
            "RTXPT v2 steady-state scene inputs (frame 60)"
        );
        if std::env::var("DARNER_RTXPT_V2_LOG_LIGHTS").is_ok_and(|v| v.trim() == "1") {
            let eye_len2 = eye_world[0] * eye_world[0] + eye_world[1] * eye_world[1] + eye_world[2] * eye_world[2];
            for (li, pl) in snap.local_lights.iter().enumerate() {
                let raw_d2 = pl.pos_raw[0] * pl.pos_raw[0] + pl.pos_raw[1] * pl.pos_raw[1] + pl.pos_raw[2] * pl.pos_raw[2];
                let pos_rel = if eye_len2 > 250_000.0 {
                    let d = [pl.pos_raw[0] - eye_world[0], pl.pos_raw[1] - eye_world[1], pl.pos_raw[2] - eye_world[2]];
                    if d[0] * d[0] + d[1] * d[1] + d[2] * d[2] < raw_d2 { d } else { pl.pos_raw }
                } else {
                    pl.pos_raw
                };
                let dist = (pos_rel[0] * pos_rel[0] + pos_rel[1] * pos_rel[1] + pos_rel[2] * pos_rel[2]).sqrt();
                if dist <= 25.0 {
                    tracing::info!(
                        li,
                        kind = pl.kind,
                        dist = format_args!("{dist:.2}"),
                        pos_rel = ?[
                            (pos_rel[0] * 100.0).round() / 100.0,
                            (pos_rel[1] * 100.0).round() / 100.0,
                            (pos_rel[2] * 100.0).round() / 100.0,
                        ],
                        dir = ?[
                            (pl.dir[0] * 100.0).round() / 100.0,
                            (pl.dir[1] * 100.0).round() / 100.0,
                            (pl.dir[2] * 100.0).round() / 100.0,
                        ],
                        hs = ?[pl.hs_lo, pl.hs_hi],
                        sh = ?[pl.shadow_lo, pl.shadow_hi],
                        r_emit = pl.radius,
                        sh_bias = pl.shadow_near_bias,
                        sh_str = pl.shadow_strength,
                        cone = ?[pl.outer_cos, pl.inner_cos],
                        r18 = format_args!("{:#x}", pl.flags_r18),
                        clip_n = pl.clip_planes,
                        clip_inv = pl.clip_invert,
                        clip0 = ?pl.clip_plane_data[0],
                        barn = ?pl.barn_doors,
                        beam = ?pl.spot_beam,
                        col = ?pl.color_intensity,
                        w58 = pl.w58,
                        shift = pl.emitter_shift,
                        "RTXPT v2 local light nearby"
                    );
                }
            }
        }
    }

    // Keep TLAS snapshot alive until this command list finishes (descriptor slice is persistent).
    list.hold(Box::new(tlas));

    static ONCE_RAN: std::sync::Once = std::sync::Once::new();
    ONCE_RAN.call_once(|| {
        tracing::info!(
            ?mode,
            preset = ?preset_cfg.preset,
            subsample = ?preset_cfg.sub_sampling,
            restir = ?restir,
            bounces = preset_cfg.bounce_count,
            diffuse_bounces = preset_cfg.diffuse_bounce_count,
            omm_2state = preset_cfg.omm_force_2state,
            ?render,
            dxr12 = engine.pipelines.dxr12_active,
            nee = ?nee_mode,
            light_count,
            use_gbuf,
            pre_exp,
            "RTXPT v2 first frame executed cleanly"
        );
    });

    if mode == Mode::Reference {
        Some(FrameOutput::Reference {
            color: fr.output_color.clone(),
            accum_count: engine.ref_accum_count,
        })
    } else {
        Some(FrameOutput::DirectRr {
            color: fr.output_color.clone(),
            depth: fr.depth.clone(),
            motion_vectors: fr.motion_vectors.clone(),
            guides: rr::Guides {
                diffuse_albedo: fr.rr_diffuse_albedo.clone(),
                specular_albedo: fr.rr_spec_albedo.clone(),
                normals: fr.rr_normals_and_roughness.clone(),
                roughness: None,
                // Match `Stock` (`dlss/rr.rs:1325`) and upstream `RTXPT-v2/Rtxpt/Sample.cpp:3740,3768`:
                // never bind `specular_hit_distance` simultaneously with `specular_motion` (prevents
                // DLSS-RR specular/hair temporal smearing).
                specular_hit_distance: None,
                specular_motion: Some(fr.rr_spec_motion_vectors.clone()),
                color_before_transparency: None,
                dof_guide: None,
                sss_guide: Some(fr.rr_sss_guide.clone()),
                responsivity_mask: None,
                transparency_layer: glass_smudge.transparency_layer,
                transparency_mvecs: glass_smudge.transparency_mvecs,
                reflector_depth: None,
                hit_owners: None,
                view,
                packed: true,
                _held: smudge_held,
            },
        })
    }
}

/// Runs RTXPT v2's native DXR 1.2 Hardware OMM path-traced ocean water reflection shader
/// (`V2WaterRefl.hlsl`) directly in place of GTA VI's retired water reflection resolve
/// (`441c0b3940ddfa2d`), writing unweighted GGX reflection radiance in RGB9E5 straight into
/// `water_refl_uav` (`R32_UINT`) and recording exact hit distances in `fr.water_hit_t` for
/// `V2SkyHandoff.hlsl` / DLSS-RR.
///
/// Caller must ensure `water_refl_uav` is in an unordered-access-compatible layout and call
/// `after_foreign(list)` when this returns `true`.
pub(crate) fn record_water_reflections(
    list: &HostList,
    water_refl_uav: &ID3D12Resource,
) -> bool {
    let mode = super::mode();
    if mode == Mode::Off || super::skip_rage_rt_mode() == 0 {
        return false;
    }
    let Some(h) = host() else { return false };
    let device = &h.device;
    let engine_lock = ENGINE.get_or_init(|| {
        Mutex::new((|| -> Result<Engine, String> {
            let pipelines = Pipelines::load(device)?;
            let persistent = PersistentResources::new(device)?;
            let lights_baker = LightsBaker::new(device, &pipelines.shader_dir)?;
            let rtxdi = if super::restir_mode().any() {
                Some(RtxdiPass::new(device, &pipelines.shader_dir)?)
            } else {
                None
            };
            let preset_cfg = super::active_preset_config(super::mode());
            super::omm_baker::set_hardware_active(pipelines.dxr12_active, preset_cfg.omm_force_2state);
            let shader_stamp = Pipelines::stamp_mtime(&pipelines.shader_dir);
            Ok(Engine {
                pipelines,
                persistent,
                lights_baker,
                rtxdi,
                frame_res: None,
                frame_index: 0,
                water_frame_index: 0,
                prev_view: None,
                prev_cam_data: None,
                prev_rr_view: None,
                prev_camera_pos: [0.0; 3],
                prev_delta_cam: [0.0; 3],
                sharc_origin: None,
                sharc_ref_pre_exp: 0.0,
                avg_lum_warmup_frames: 0,
                last_probe_frame: 0,
                last_config_gen: super::config_generation(),
                last_mode: super::mode(),
                last_restir_mode: super::restir_mode(),
                ref_accum_count: 0,
                ref_prev_cam_pos: [0.0; 3],
                ref_prev_cam_dir: [0.0; 3],
                water_clock_start: std::time::Instant::now(),
                water_frozen_sec: None,
                prev_output_pre_exp: 0.0,
                ring_view_heap_ptr: 0,
                ring_base_slots: [0; RING_SLOTS],
                ring_static_init: [false; RING_SLOTS],
                ring_per_res_gen: [0; RING_SLOTS],
                ring_rtxdi_gen: [0; RING_SLOTS],
                ring_ref_accum_init: [false; RING_SLOTS],
                per_res_gen: 0,
                water_ring_view_heap_ptr: 0,
                water_ring_base_slots: [0; RING_SLOTS],
                water_ring_static_init: [false; RING_SLOTS],
                light_scratch: AnalyticLightScratch::default(),
                shader_stamp,
            })
        })())
    });
    let Ok(mut guard) = engine_lock.lock() else {
        return false;
    };
    let Ok(engine) = guard.as_mut() else {
        return false;
    };
    let Some((view_heap_ptr, view_heap)) = frame_inputs::active_view_heap() else {
        return false;
    };
    // SAFETY: live D3D12 output texture (`441c0b3940ddfa2d` table+80*4).
    let out_desc = unsafe { water_refl_uav.GetDesc() };
    let render = [out_desc.Width as u32, out_desc.Height];
    if render[0] == 0 || render[1] == 0 {
        return false;
    }
    let Some(view) = rr::latest_view(render) else { return false };
    let Some(tlas) = crate::rt::latest_top_level() else { return false };
    let Some((water_tex, water_depth, water_rough_bias)) = rr::water::latest_surface(6) else {
        return false;
    };
    if engine.frame_res.as_ref().is_none_or(|fr| fr.size != render) {
        match FrameResources::new(device, render) {
            Ok(fr) => {
                engine.frame_res = Some(fr);
                engine.per_res_gen = engine.per_res_gen.wrapping_add(1).max(1);
                engine.ring_ref_accum_init = [false; RING_SLOTS];
            }
            Err(_) => return false,
        }
    }
    let Some(fr) = engine.frame_res.as_ref() else { return false };

    let snap = frame_inputs::latest_snapshot();
    const WATER_PASS_DESCS: u32 =
        super::root_sig::SRV_TABLE_COUNT + super::root_sig::UAV_PROBE_COUNT + MAT_TABLES_COUNT;
    if engine.water_ring_view_heap_ptr != view_heap_ptr {
        let total_water_descs = WATER_PASS_DESCS * (RING_SLOTS as u32);
        let Some(block_base) = view_heap.dynamic(total_water_descs) else {
            return false;
        };
        if engine.water_ring_view_heap_ptr != 0
            && let Some(old_h) = crate::descriptor::heap(engine.water_ring_view_heap_ptr as crate::object::This).host()
        {
            old_h.release(engine.water_ring_base_slots[0], total_water_descs);
        }
        engine.water_ring_view_heap_ptr = view_heap_ptr;
        engine.water_ring_base_slots = std::array::from_fn(|i| block_base + (i as u32) * WATER_PASS_DESCS);
        engine.water_ring_static_init = [false; RING_SLOTS];
    }
    let water_idx = engine.water_frame_index;
    engine.water_frame_index = engine.water_frame_index.wrapping_add(1);
    let ring = (water_idx as usize) % RING_SLOTS;
    let base_slot = engine.water_ring_base_slots[ring];
    let (cur_view, cam_data, eye_world) = build_view_and_camera(&view, render);

    let inv_pre_exp = if snap.inv_pre_exposure_val > 1e-4 {
        snap.inv_pre_exposure_val
    } else {
        1.0
    };
    let pre_exp = 1.0 / inv_pre_exp;
    let cloud_active = snap.cloud_shadow.is_some() && snap.cloud_shadow_params.valid;
    // Upload full unattenuated sun radiance and evaluate exact Beer-Lambert `RageEvalCloudShadow(posW)`
    // continuously at every primary & secondary bounce vertex (never clamp distant sunlit bounces to a
    // camera-local cloud shadow minimum!).
    let cloud_base = 1.0_f32;
    let sky_xform = [
        [1.0, 0.0, 0.0, 0.0],
        [0.0, 1.0, 0.0, 0.0],
        [0.0, 0.0, 1.0, 0.0],
    ];
    let rage_sky_cube_to_si = if snap.sky_cube_inv_scale > 0.01 {
        snap.sky_cube_inv_scale
    } else {
        8.0
    };
    let sky_scale = rage_sky_cube_to_si * pre_exp;
    let sky_enabled = if snap.sky_cube.is_some() { 1.0 } else { 0.0 };

    let (sun_dir_4, sun_irrad_4) = {
        let sr = snap.sun_dir_to;
        let sl = (sr[0] * sr[0] + sr[1] * sr[1] + sr[2] * sr[2]).sqrt();
        if snap.sun_valid && sl > 1e-4 && snap.sun_radiance_si.iter().any(|&v| v > 1.0) {
            let sd = [sr[0] / sl, sr[1] / sl, sr[2] / sl];
            let half_ang = snap.sun_half_angle_rad.clamp(0.00465, 0.05);
            let trans = if snap.sun_trans_rgb.iter().any(|&v| v > 1e-4) {
                snap.sun_trans_rgb
            } else {
                [1.0, 1.0, 1.0]
            };
            let irrad = [
                (snap.sun_radiance_si[0] * trans[0] * pre_exp * cloud_base).max(0.0),
                (snap.sun_radiance_si[1] * trans[1] * pre_exp * cloud_base).max(0.0),
                (snap.sun_radiance_si[2] * trans[2] * pre_exp * cloud_base).max(0.0),
            ];
            ([sd[0], sd[1], sd[2], half_ang], [irrad[0], irrad[1], irrad[2], 1.0])
        } else {
            ([0.0, 0.0, 1.0, 0.005], [0.0, 0.0, 0.0, 0.0])
        }
    };
    let scene_depth_opt = rr::gbuffer::latest_depth_for(render, 6);
    let far_rad_opt = rr::water::latest_radiance(6);
    // Prefer `&fr.output_color` (frame N-1 post-volumetric, post-4K-cloud, post-blimp-halo,
    // post-RTXPT HDR radiance) over `water + 16*4` (pre-cloud ExSurfaceLight) once frame 0 has run.
    let use_prev_pt_rad = engine.frame_index > 0 && engine.prev_output_pre_exp > 1e-6;
    let has_far_ssr = scene_depth_opt.is_some() && (use_prev_pt_rad || far_rad_opt.is_some());
    let far_exp_ratio = if use_prev_pt_rad {
        (pre_exp / engine.prev_output_pre_exp).clamp(0.25, 4.0)
    } else {
        1.0
    };

    // Pack cloud shadow params [0..3], sun dir/irrad [4..5], header [6], and up to 128 active
    // local + distant LOD lights [7..] (3 float4s each) for `V2WaterRefl.hlsl` using reusable scratch.
    let scratch = &mut engine.light_scratch;
    scratch.water_params.clear();
    let water_params = &mut scratch.water_params;
    if cloud_active {
        let cs = snap.cloud_shadow_params;
        let dx = eye_world[0] - cs.copy_eye[0];
        let dy = eye_world[1] - cs.copy_eye[1];
        let dz = eye_world[2] - cs.copy_eye[2];
        let (dx, dy, dz) = if dx * dx + dy * dy + dz * dz < 2500.0 { (dx, dy, dz) } else { (0.0, 0.0, 0.0) };
        let mut rows = cs.rows;
        for r in &mut rows {
            r[3] += r[0] * dx + r[1] * dy + r[2] * dz;
        }
        water_params.extend_from_slice(&[
            rows[0][0], rows[0][1], rows[0][2], rows[0][3],
            rows[1][0], rows[1][1], rows[1][2], rows[1][3],
            rows[2][0], rows[2][1], rows[2][2], rows[2][3],
            cs.fallback, cs.min_shadow, 1.0, 1.0 / cloud_base,
            sun_dir_4[0], sun_dir_4[1], sun_dir_4[2], sun_dir_4[3],
            sun_irrad_4[0], sun_irrad_4[1], sun_irrad_4[2], sun_irrad_4[3],
        ]);
    } else {
        water_params.extend_from_slice(&[
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
            1.0, 0.0, 0.0, 1.0,
            sun_dir_4[0], sun_dir_4[1], sun_dir_4[2], sun_dir_4[3],
            sun_irrad_4[0], sun_irrad_4[1], sun_irrad_4[2], sun_irrad_4[3],
        ]);
    }
    let header_idx = water_params.len();
    water_params.extend_from_slice(&[
        f32::from_bits(0u32),
        if has_far_ssr { 1.0 } else { 0.0 },
        if scene_depth_opt.is_some() { 1.0 } else { 0.0 },
        far_exp_ratio,
    ]);
    {
        let eye_len2 = eye_world[0] * eye_world[0] + eye_world[1] * eye_world[1] + eye_world[2] * eye_world[2];
        let loc_shift = snap.local_lights_copy_eye.and_then(|ce| {
            let s = [ce[0] - eye_world[0], ce[1] - eye_world[1], ce[2] - eye_world[2]];
            let s2 = s[0] * s[0] + s[1] * s[1] + s[2] * s[2];
            (s2.is_finite() && s2 < 2500.0).then_some(s)
        });
        let lod_shift = snap.lod_lights_copy_eye.and_then(|ce| {
            let s = [ce[0] - eye_world[0], ce[1] - eye_world[1], ce[2] - eye_world[2]];
            let s2 = s[0] * s[0] + s[1] * s[1] + s[2] * s[2];
            (s2.is_finite() && s2 < 2500.0).then_some(s)
        });
        scratch.water_lights.clear();
        scratch.local_grid.clear();
        let water_lights = &mut scratch.water_lights;
        let local_grid = &mut scratch.local_grid;
        for pl in &snap.local_lights {
            if (pl.flags_r18 & 0x0002_0000) != 0 {
                continue; // skip character-only rig lights on water reflections
            }
            let raw_d2 = pl.pos_raw[0] * pl.pos_raw[0] + pl.pos_raw[1] * pl.pos_raw[1] + pl.pos_raw[2] * pl.pos_raw[2];
            let is_world = eye_len2 > 250_000.0 && {
                let d = [pl.pos_raw[0] - eye_world[0], pl.pos_raw[1] - eye_world[1], pl.pos_raw[2] - eye_world[2]];
                d[0] * d[0] + d[1] * d[1] + d[2] * d[2] < raw_d2
            };
            let pos = if is_world {
                [pl.pos_raw[0] - eye_world[0], pl.pos_raw[1] - eye_world[1], pl.pos_raw[2] - eye_world[2]]
            } else if let Some(sh) = loc_shift {
                [pl.pos_raw[0] + sh[0], pl.pos_raw[1] + sh[1], pl.pos_raw[2] + sh[2]]
            } else {
                pl.pos_raw
            };
            let d2 = pos[0] * pos[0] + pos[1] * pos[1] + pos[2] * pos[2];
            if !d2.is_finite() || d2 > 260.0 * 260.0 || d2 < 0.04 {
                continue;
            }
            local_grid.insert(pos);
            let inv_rmax_sq = 1.0 / (pl.r_max.clamp(1.0, 260.0) * pl.r_max.clamp(1.0, 260.0));
            let col = pl.color_intensity.map(|v| (v * pre_exp).clamp(0.0, 50_000.0));
            let lum = col[0] * 0.2126 + col[1] * 0.7152 + col[2] * 0.0722;
            if lum <= 1e-4 {
                continue;
            }
            let (dir, cos_o, inv_cd) = if pl.kind == 1 && pl.outer_cos > -0.95 && pl.outer_cos < 0.995 {
                let co = pl.outer_cos.clamp(-0.99, 0.995);
                let ci = pl.inner_cos.clamp(co + 1e-3, 1.0);
                (pl.dir, co, 1.0 / (ci - co).max(1e-3))
            } else {
                ([0.0, 0.0, 0.0], -1.0, 0.0)
            };
            let score = (lum * pl.r_max) / (d2 + 25.0);
            water_lights.push((
                score,
                [
                    pos[0], pos[1], pos[2], inv_rmax_sq,
                    col[0], col[1], col[2], cos_o,
                    dir[0], dir[1], dir[2], inv_cd,
                ],
            ));
        }
        for ll in &snap.lod_lights {
            let raw_d2 = ll.pos_raw[0] * ll.pos_raw[0] + ll.pos_raw[1] * ll.pos_raw[1] + ll.pos_raw[2] * ll.pos_raw[2];
            let is_world = eye_len2 > 250_000.0 && {
                let d = [ll.pos_raw[0] - eye_world[0], ll.pos_raw[1] - eye_world[1], ll.pos_raw[2] - eye_world[2]];
                d[0] * d[0] + d[1] * d[1] + d[2] * d[2] < raw_d2
            };
            let pos = if is_world {
                [ll.pos_raw[0] - eye_world[0], ll.pos_raw[1] - eye_world[1], ll.pos_raw[2] - eye_world[2]]
            } else if let Some(sh) = lod_shift {
                [ll.pos_raw[0] + sh[0], ll.pos_raw[1] + sh[1], ll.pos_raw[2] + sh[2]]
            } else {
                ll.pos_raw
            };
            let d2 = pos[0] * pos[0] + pos[1] * pos[1] + pos[2] * pos[2];
            if !d2.is_finite() || d2 > 260.0 * 260.0 || d2 < 1.0 {
                continue;
            }
            if local_grid.has_within_2m(pos) {
                continue;
            }
            let inv_rmax_sq = 1.0 / (ll.range * ll.range).max(0.25);
            let col = ll.color_intensity.map(|v| (v * pre_exp).clamp(0.0, 50_000.0));
            let lum = col[0] * 0.2126 + col[1] * 0.7152 + col[2] * 0.0722;
            if lum <= 1e-4 {
                continue;
            }
            let (dir, cos_o, inv_cd) = if ll.is_spot {
                let co = ll.cos_outer.clamp(-0.99, 0.995);
                let ci = ll.cos_inner.clamp(co + 1e-3, 1.0);
                (ll.dir, co, 1.0 / (ci - co).max(1e-3))
            } else {
                ([0.0, 0.0, 0.0], -1.0, 0.0)
            };
            let score = (lum * ll.range) / (d2 + 25.0);
            water_lights.push((
                score,
                [
                    pos[0], pos[1], pos[2], inv_rmax_sq,
                    col[0], col[1], col[2], cos_o,
                    dir[0], dir[1], dir[2], inv_cd,
                ],
            ));
        }
        if water_lights.len() > 128 {
            water_lights.select_nth_unstable_by(128, |a, b| b.0.total_cmp(&a.0));
        }
        let count = water_lights.len().min(128);
        water_params[header_idx] = f32::from_bits(count as u32);
        for (_, rec) in water_lights.iter().take(count) {
            water_params.extend_from_slice(rec);
        }
    }
    let (cloud_params_off, cloud_params_count) =
        engine.persistent.write_water_cloud_params(ring, &scratch.water_params);

    let live_exp: f32 = if snap.title_exp_linear > 1e-6 { snap.title_exp_linear } else { 0.05 };
    let eff_post_exp: f32 = (live_exp * inv_pre_exp).clamp(0.02, 20.0);
    let ff_thresh: f32 = (30.0f32 / eff_post_exp).clamp(30.0, 2000.0);

    let mut cb = SampleConstants::default();
    cb.view = cur_view;
    cb.env_map_scene_params = EnvMapSceneParams {
        transform: sky_xform,
        inv_transform: sky_xform,
        color_multiplier: [sky_scale, sky_scale, sky_scale],
        enabled: sky_enabled,
    };
    cb.pt_consts = PathTracerConstants {
        camera: cam_data,
        image_width: render[0],
        image_height: render[1],
        frame_index: water_idx,
        firefly_filter_threshold: ff_thresh,
        ..Default::default()
    };
    let cb_gpu = engine.persistent.write_water_sample_cb(ring, &cb);

    let slot_cpu = |off: u32| view_heap.cpu(base_slot + off);
    let uav_off = super::root_sig::SRV_TABLE_COUNT;
    let mat_off = uav_off + super::root_sig::UAV_PROBE_COUNT;
    if !engine.water_ring_static_init[ring] {
        for i in 0..super::root_sig::SRV_TABLE_COUNT {
            write_null_raw_srv(device, slot_cpu(i));
        }
        for i in 0..MAT_TABLES_COUNT {
            write_null_raw_srv(device, slot_cpu(mat_off + i));
        }
        if let Some(shifts) = view_heap.shifts_buffer() {
            write_raw_srv(device, shifts, 0, u64::from(view_heap.count()) * 4, slot_cpu(4));
        }
        write_struct_srv(
            device,
            &engine.persistent.material_sidecar_buf,
            0,
            super::material_sidecar::SIDECAR_TOTAL_SLOTS as u32,
            std::mem::size_of::<super::material_sidecar::RageMaterialSidecar>() as u32,
            slot_cpu(8),
        );
        write_null_uav_tex2d(device, DXGI_FORMAT_R32G32B32A32_FLOAT, slot_cpu(uav_off + 0));
        write_null_uav_tex2d(device, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(uav_off + 1));
        {
            let pdesc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: 1,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            // SAFETY: null raw buffer UAV into a valid descriptor heap slot.
            unsafe {
                device.CreateUnorderedAccessView(
                    None::<&ID3D12Resource>,
                    None::<&ID3D12Resource>,
                    Some(&pdesc),
                    slot_cpu(uav_off + 2),
                );
            }
        }
        write_null_uav_tex2d(device, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(uav_off + 5));
        engine.water_ring_static_init[ring] = true;
    }
    write_tlas_srv(device, tlas.tlas_gpu, slot_cpu(0));
    tlas.keep_on(list);
    if let Some(ref routing) = snap.routing {
        write_raw_srv(device, &routing.resource, routing.offset, routing.size, slot_cpu(1));
        list.keep(&routing.resource);
    } else {
        write_null_raw_srv(device, slot_cpu(1));
    }
    if let Some(ref inst_buf) = tlas.instance_descs {
        write_raw_srv(
            device,
            inst_buf,
            0,
            u64::from(tlas.instance_count.max(1)) * 64,
            slot_cpu(2),
        );
    } else {
        write_null_raw_srv(device, slot_cpu(2));
    }
    if let Some(ref attrs) = snap.attributes {
        write_raw_srv(device, &attrs.resource, attrs.offset, attrs.size, slot_cpu(3));
        list.keep(&attrs.resource);
    } else {
        write_null_raw_srv(device, slot_cpu(3));
    }
    if let Some(ref cards) = snap.shadow_cards {
        write_raw_srv(device, &cards.resource, cards.offset, cards.size, slot_cpu(6));
        list.keep(&cards.resource);
    } else {
        write_null_raw_srv(device, slot_cpu(6));
    }
    let mut inst_offset_count = 0u32;
    if let Some(ref pool) = tlas.positions_pool {
        // SAFETY: live buffer.
        let pool_sz = unsafe { pool.GetDesc().Width };
        write_raw_srv(device, pool, 0, pool_sz.min(u64::from(u32::MAX) * 4), slot_cpu(5));
        if let Some((at, len)) = tlas.instance_offsets {
            write_raw_srv(device, pool, at, len, slot_cpu(7));
            inst_offset_count = (len / 4) as u32;
        } else {
            write_null_raw_srv(device, slot_cpu(7));
        }
    } else {
        write_null_raw_srv(device, slot_cpu(5));
        write_null_raw_srv(device, slot_cpu(7));
    }
    let _ = engine.persistent.sync_material_sidecar(list, u64::from(water_idx));
    if let Some(ref spm) = snap.studio_ped_mat {
        write_raw_srv(device, &spm.resource, spm.offset, spm.size, slot_cpu(9));
        list.keep(&spm.resource);
    } else {
        write_null_raw_srv(device, slot_cpu(9));
    }
    let cube = snap.sky_cube.as_ref().unwrap_or(&engine.persistent.fallback_cube);
    write_cube_srv(device, cube, slot_cpu(10));
    list.keep(cube);
    if let Some(ref d_tex) = scene_depth_opt {
        // SAFETY: live scene depth texture.
        let d_fmt = concrete_srv_format(unsafe { d_tex.GetDesc() }.Format);
        write_tex2d_srv(device, d_tex, d_fmt, slot_cpu(23));
        list.keep(d_tex);
    } else {
        write_null_tex2d_srv(device, slot_cpu(23));
    }
    if use_prev_pt_rad {
        write_tex2d_srv(device, &fr.output_color, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(28));
    } else if let Some(ref r_tex) = far_rad_opt {
        // SAFETY: live previous-frame HDR radiance texture.
        let r_fmt = concrete_srv_format(unsafe { r_tex.GetDesc() }.Format);
        write_tex2d_srv(device, r_tex, r_fmt, slot_cpu(28));
        list.keep(r_tex);
    } else {
        write_null_tex2d_srv(device, slot_cpu(28));
    }
    if let Some(ref cs_tex) = snap.cloud_shadow {
        // SAFETY: live texture.
        let fmt = concrete_srv_format(unsafe { cs_tex.GetDesc() }.Format);
        write_tex2d_srv(device, cs_tex, fmt, slot_cpu(29));
        list.keep(cs_tex);
    } else {
        write_null_tex2d_srv(device, slot_cpu(29));
    }
    write_struct_srv(
        device,
        &engine.persistent.water_cloud_params_buf,
        cloud_params_off,
        cloud_params_count,
        16,
        slot_cpu(30),
    );
    // SAFETY: live water surface & water depth textures.
    let w_fmt = concrete_srv_format(unsafe { water_tex.GetDesc() }.Format);
    // SAFETY: live water depth texture.
    let wd_fmt = concrete_srv_format(unsafe { water_depth.GetDesc() }.Format);
    write_tex2d_srv(device, &water_tex, w_fmt, slot_cpu(31));
    write_tex2d_srv(device, &water_depth, wd_fmt, slot_cpu(32));
    list.keep(&water_tex);
    list.keep(&water_depth);
    if let Some(ref ett) = snap.entity_tint_table {
        write_raw_srv(device, &ett.resource, ett.offset, ett.size, slot_cpu(39));
        list.keep(&ett.resource);
    } else {
        write_null_raw_srv(device, slot_cpu(39));
    }
    if let Some(ref trt) = snap.tint_row_table {
        write_raw_srv(device, &trt.resource, trt.offset, trt.size, slot_cpu(40));
        list.keep(&trt.resource);
    } else {
        write_null_raw_srv(device, slot_cpu(40));
    }
    write_null_raw_srv(device, slot_cpu(41));
    write_null_raw_srv(device, slot_cpu(42));
    {
        let mt = &snap.stage2_mat_tables;
        for (idx, opt) in [
            &mt.mat_heap,
            &mt.veh_paint_mat,
            &mt.veh_paint_flags,
            &mt.veh_inst,
            &mt.veh_decal,
            &mt.entity_emissive,
            &mt.ped_tint_2d,
        ]
        .iter()
        .enumerate()
        {
            if let Some(buf) = opt {
                if idx == 0 {
                    write_raw_srv(device, &buf.resource, buf.offset, buf.size, slot_cpu(mat_off + idx as u32));
                } else {
                    write_raw_srv_aligned(device, &buf.resource, buf.offset, buf.size, slot_cpu(mat_off + idx as u32));
                }
                list.keep(&buf.resource);
            } else {
                write_null_raw_srv(device, slot_cpu(mat_off + idx as u32));
            }
        }
    }

    if super::freeze::is_frozen() {
        list.mark_rtxpt_v2_graphics_submit();
    } else {
        list.set_rtxpt_v2_submit_patch(frame_inputs::RtxptV2SubmitPatch {
            view_heap_ptr,
            base_slot,
            srv_offset: 0,
            mat_tables_offset: mat_off,
            is_water_pass: true,
            fallback_cube: engine.persistent.fallback_cube.clone(),
        });
    }

    write_tex2d_uav(device, water_refl_uav, DXGI_FORMAT_R32_UINT, slot_cpu(uav_off + 3));
    write_tex2d_uav(device, &fr.water_hit_t, DXGI_FORMAT_R16_FLOAT, slot_cpu(uav_off + 4));

    let water_mat_strides = snap.stage2_mat_tables.packed_strides();
    let bridge_flags = u32::from(mode == Mode::Reference) << 4;
    let mini: [u32; 16] = [
        0, water_mat_strides[0], water_mat_strides[1], water_mat_strides[2],
        0, 0, 0, 0,
        view_heap.count(), inst_offset_count, bridge_flags, water_rough_bias.to_bits(),
        0, 0, 0, 0,
    ];

    crate::cardzones::own(list, "layer: RTXPT v2 WaterRefl");
    list.keep(water_refl_uav);
    // SAFETY: open command list, live resources, valid heap and pipeline.
    unsafe {
        if use_prev_pt_rad {
            list.list.ResourceBarrier(&[
                transition(
                    &fr.water_hit_t,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                ),
                transition(
                    &fr.output_color,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                ),
            ]);
        } else {
            list.list.ResourceBarrier(&[transition(
                &fr.water_hit_t,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
        }
        list.list.SetDescriptorHeaps(&[Some(view_heap.heap.clone())]);
        list.list.SetComputeRootSignature(&engine.pipelines.global_rs);
        list.list.SetComputeRootConstantBufferView(RP_SAMPLE_CBV, cb_gpu);
        list.list.SetComputeRoot32BitConstants(RP_MINI_CONSTS, 16, mini.as_ptr().cast(), 0);
        list.list.SetComputeRootDescriptorTable(RP_SRV_TABLE, view_heap.gpu_handle(base_slot));
        list.list.SetComputeRootDescriptorTable(RP_UAV_PROBE, view_heap.gpu_handle(base_slot + uav_off));
        list.list.SetComputeRootDescriptorTable(RP_MAT_TABLES, view_heap.gpu_handle(base_slot + mat_off));
        list.list.SetPipelineState(&engine.pipelines.water_refl);
        list.list.Dispatch(render[0].div_ceil(8), render[1].div_ceil(8), 1);
        if use_prev_pt_rad {
            list.list.ResourceBarrier(&[
                uav_barrier(water_refl_uav),
                transition(
                    &fr.water_hit_t,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                ),
                transition(
                    &fr.output_color,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                ),
            ]);
        } else {
            list.list.ResourceBarrier(&[
                uav_barrier(water_refl_uav),
                transition(
                    &fr.water_hit_t,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                ),
            ]);
        }
    }
    list.hold(Box::new(tlas));
    true
}

struct ShotSpec {
    dir: std::path::PathBuf,
    frames: Vec<u32>,
}

fn shot_spec() -> Option<&'static ShotSpec> {
    static SPEC: OnceLock<Option<ShotSpec>> = OnceLock::new();
    SPEC.get_or_init(|| {
        let dir = std::env::var_os("DARNER_RR_SHOT_DIR")?;
        if dir.is_empty() {
            return None;
        }
        let spec = std::env::var("DARNER_RR_SHOT_FRAMES").unwrap_or_default();
        let mut frames = Vec::new();
        for tok in spec.split(',') {
            let t = tok.trim();
            if t.is_empty() {
                continue;
            }
            if let Some((a, b)) = t.split_once('-') {
                if let (Ok(lo), Ok(hi)) = (a.trim().parse::<u32>(), b.trim().parse::<u32>()) {
                    for f in lo..=hi.min(lo + 256) {
                        frames.push(f);
                    }
                }
            } else if let Ok(f) = t.parse::<u32>() {
                frames.push(f);
            }
        }
        if frames.is_empty() {
            return None;
        }
        let _ = std::fs::create_dir_all(&dir);
        Some(ShotSpec { dir: std::path::PathBuf::from(dir), frames })
    })
    .as_ref()
}

fn maybe_request_frame_shot(frame_idx: u32) {
    let Some(spec) = shot_spec() else { return };
    if spec.frames.contains(&frame_idx) {
        let path = spec.dir.join(format!("rr-f{frame_idx:04}.png"));
        crate::screenshot::request(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rtxpt_v2::rage_decode::RageLocalLight;

    #[test]
    fn build_lights_handles_degenerate_spot_and_rect_without_panic() {
        let mut snap = FrameSnapshot::default();
        snap.sun_valid = true;
        snap.sun_dir_to = [0.25, -0.63, 0.73];
        snap.sun_radiance_si = [90_000.0, 90_000.0, 90_000.0];
        snap.sun_trans_rgb = [0.94, 0.86, 0.74];
        snap.sun_half_angle_rad = 0.005;
        snap.local_lights.push(RageLocalLight {
            pos_raw: [1.0, 2.0, 1.5],
            dir: [0.0, 0.0, -1.0],
            tangent_a: [1.0, 0.0, 0.0],
            color_intensity: [500.0, 400.0, 300.0],
            kind: 1,
            flags_r18: 0,
            radius: 0.05,
            raw_radius: 0.05,
            hs_lo: 0.05,
            hs_hi: 0.0,
            shadow_lo: 0.05,
            shadow_hi: 0.0,
            w58: 1.0,
            r_max: 20.0,
            outer_cos: 1.0, // Previously panicked (`min = 1.0 > max = 0.9999`)!
            inner_cos: f32::NAN,
            fade_slope: 0.0,
            fade_bias: 1.0,
            emitter_shift: 0.1,
            barn_doors: [0.0; 4],
            spot_beam: [0.0; 4],
            clip_planes: 0,
            clip_invert: false,
            clip_plane_data: [[0.0; 4]; 4],
            shadow_idx: 511,
            shadow_strength: 255,
            owner_key52: 0,
            owner_key53: 0,
            shadow_near_bias: 0.0,
        });
        snap.local_lights.push(RageLocalLight {
            pos_raw: [0.5, 1.5, 2.0],
            dir: [0.0, 0.0, -1.0],
            tangent_a: [1.0, 0.0, 0.0],
            color_intensity: [800.0, 700.0, 600.0],
            kind: 3, // Rect -> 2 triangles
            flags_r18: 0,
            radius: 0.1,
            raw_radius: 0.5,
            hs_lo: 0.5,
            hs_hi: 0.4,
            shadow_lo: 0.5,
            shadow_hi: 0.4,
            w58: 1.0,
            r_max: 25.0,
            outer_cos: -1.0,
            inner_cos: -1.0,
            fade_slope: 0.0,
            fade_bias: 1.0,
            emitter_shift: 0.0,
            barn_doors: [0.0; 4],
            spot_beam: [0.0; 4],
            clip_planes: 0,
            clip_invert: false,
            clip_plane_data: [[0.0; 4]; 4],
            shadow_idx: 511,
            shadow_strength: 255,
            owner_key52: 0,
            owner_key53: 0,
            shadow_near_bias: 0.0,
        });

        let (ctrl, lights, lights_ex, proxy_counters, proxy_indices) = build_lights(&snap, [0.0; 3], 0.004, 1.0);
        // 1 sun + 1 spot + 2 rect triangles = 4 lights, expanded into 2048 importance-weighted proxy slots.
        assert_eq!(lights.len(), 4);
        assert_eq!(lights_ex.len(), 4);
        let sun_dist = (lights[0].center[0].powi(2) + lights[0].center[1].powi(2) + lights[0].center[2].powi(2)).sqrt();
        assert!((sun_dist - 600.0).abs() < 5.0, "sun must be distant (> 250 m) for NEE-AT: {sun_dist}");
        assert_eq!(ctrl.total_light_count, 4);
        assert_eq!(proxy_counters.len(), 4);
        assert_eq!(ctrl.sampling_proxy_count as usize, proxy_indices.len());
        assert_eq!(proxy_counters.iter().copied().sum::<u32>(), ctrl.sampling_proxy_count);
        assert!(proxy_counters.iter().all(|&c| c >= 1));
    }

    #[test]
    fn reanchors_camera_relative_lights_and_preserves_hash_during_orbit() {
        let light_world = [1240.5_f32, -830.2, 14.8];
        let eye_f0 = [1238.0_f32, -832.5, 14.2];
        let eye_f2 = [1238.45_f32, -832.15, 14.25]; // ~57 cm 3rd-person orbit over 2 frames

        let make_snap = |copy_eye: [f32; 3]| {
            let mut snap = FrameSnapshot::default();
            snap.local_lights_copy_eye = Some(copy_eye);
            snap.local_lights.push(RageLocalLight {
                pos_raw: [
                    light_world[0] - copy_eye[0],
                    light_world[1] - copy_eye[1],
                    light_world[2] - copy_eye[2],
                ],
                dir: [0.0, 0.0, -1.0],
                tangent_a: [1.0, 0.0, 0.0],
                color_intensity: [200.0, 150.0, 80.0],
                kind: 0,
                flags_r18: 0,
                radius: 0.06,
                raw_radius: 0.06,
                hs_lo: 0.06,
                hs_hi: 0.0,
                shadow_lo: 0.06,
                shadow_hi: 0.0,
                w58: 1.0,
                r_max: 12.0,
                outer_cos: -1.0,
                inner_cos: -1.0,
                fade_slope: 0.0,
                fade_bias: 1.0,
                emitter_shift: 0.0,
                barn_doors: [0.0; 4],
                spot_beam: [0.0; 4],
                clip_planes: 0,
                clip_invert: false,
                clip_plane_data: [[0.0; 4]; 4],
                shadow_idx: 511,
                shadow_strength: 255,
                owner_key52: 0,
                owner_key53: 0,
                shadow_near_bias: 0.0,
            });
            snap
        };

        let (lights_a, _, hashes_a, _) = build_analytic_lights(&make_snap(eye_f0), eye_f0, 0.03, 1.0);
        let (lights_b, _, hashes_b, _) = build_analytic_lights(&make_snap(eye_f0), eye_f2, 0.03, 1.0);

        // Even though `lights_b` read back a 2-frame-old buffer from `eye_f0`, re-anchoring puts the
        // bulb at exact `light_world - eye_f2` AND keeps the NEE-AT identity hash identical!
        assert_eq!(hashes_a[0], hashes_b[0], "NEE-AT identity hash must survive camera orbit");
        for axis in 0..3 {
            let expected = light_world[axis] - eye_f2[axis];
            assert!(
                (lights_b[0].center[axis] - expected).abs() < 1e-4,
                "axis {axis}: got {}, expected {expected}",
                lights_b[0].center[axis]
            );
        }
        let _ = lights_a;
    }
}

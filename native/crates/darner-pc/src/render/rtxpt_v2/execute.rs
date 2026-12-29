//! RTXPT v2 Per-Frame Execution Engine.
//! Runs 100% unmodified NVIDIA RTXPT v1.9.0 in pre-exposed HDR (`middle grey = 0.18`):
//!   - `Mode::Reference`: `PathTracerReference` (unbiased oracle -> straight to output)
//!   - `Mode::Ultra` / `Mode::High`:
//!       1. `SharcTrain` (1/25 sub-sampled) + `SharcResolve`
//!       2. `BuildLayers` (primary/PSR V-buffer + 3-layer decomposition)
//!       3. `PathTracerFill` (1 spp + NEE + SHaRC multi-bounce GI)
//!       4. `DenoiseSpecHitT` (2-pass ping/pong)
//!       5. `PrepareDLSSRRGuides` -> Direct NGX DLSS-RR handoff (ZERO legacy hybrid RR!)

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::bridge::rr_compat as rr;
use super::bridge::{V2List as HostList, transition_barrier as transition};

use super::abi::{
    EnvMapImportanceSamplingParams, EnvMapSceneParams, LIGHT_TYPE_DIRECTIONAL,
    LightsBakerEnvMapParams, NeeatControlData, POLYMORPHIC_LIGHT_SHAPING_BIT,
    PatchLocalLightMeta, PathTracerCameraData, PathTracerConstants, PolymorphicLightInfo,
    PolymorphicLightInfoEx, RageLightClipData, SampleConstants, SharcConstants,
    SimpleViewConstants, make_directional_light, make_rect_as_triangles, make_sphere_light,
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
    OFF_UAV_DEBUG, OFF_UAV_LAYERS, OFF_UAV_LIGHT_FB, OFF_UAV_LIGHT_FB_NULL, OFF_UAV_OUT, OFF_UAV_PROBE,
    OFF_UAV_RR_GUIDES, RP_MAT_TABLES, RP_MINI_CONSTS, RP_SAMPLE_CBV, RP_SRV_TABLE, RP_UAV_DEBUG,
    RP_UAV_LAYERS, RP_UAV_LIGHT_FB, RP_UAV_OUT, RP_UAV_PROBE, RP_UAV_RR_GUIDES,
    TOTAL_FRAME_DESCRIPTORS,
};
use super::{Mode, PrimarySource, SubSamplingMode};

/// Direct output handed straight to `dlss.rs` (zero legacy `rr::gather()`).
pub(crate) enum FrameOutput {
    /// `Mode::Reference`: unbiased multi-frame accumulated HDR image ready for direct copy / clean upscale.
    Reference {
        color: ID3D12Resource,
        accum_count: u32,
        /// When `true` (Arch 2A post-Stage-9 `primary_color`), `color` already rests in
        /// `NON_PIXEL_SHADER_RESOURCE` rather than `UNORDERED_ACCESS`.
        color_is_title_srv: bool,
    },
    /// `Mode::Ultra` / `Mode::High`: official NVIDIA `PrepareDLSSRRGuides` textures for direct NGX DLSS-RR.
    DirectRr {
        color: ID3D12Resource,
        depth: ID3D12Resource,
        motion_vectors: ID3D12Resource,
        /// True when `color` is GTA VI's native `primary_color` already in `NON_PIXEL_SHADER_RESOURCE` (Arch 2A).
        color_is_title_srv: bool,
        /// True when `motion_vectors` is GTA VI's native `primary_motion` already in `NON_PIXEL_SHADER_RESOURCE` (Arch 2A).
        mv_is_title_srv: bool,
        /// Motion-vector scale for NGX DLSS-RR (`Some(title_scale)` under Arch 2A; `None` -> `[1.0, 1.0]` under Arch 1).
        mv_scale_override: Option<[f32; 2]>,
        guides: rr::Guides,
    },
}

/// Inputs gathered at GTA VI Stage 3 (first `TL_PS_PBR_MATERIAL_*` deferred opaque draw)
/// for Arch 2A mid-frame opaque path tracing directly into `primary_color`.
pub(crate) struct Stage3OpaqueInputs {
    pub render: [u32; 2],
    pub view: rr::View,
    pub depth_title: usize,
    pub frame_sig: u64,
    pub primary_color: ID3D12Resource,
    pub primary_depth: ID3D12Resource,
    pub primary_motion: Option<ID3D12Resource>,
    pub gbuf0: Option<ID3D12Resource>,
    pub gbuf1: Option<ID3D12Resource>,
    pub gbuf2: Option<ID3D12Resource>,
    pub gbuf_extra3: Option<ID3D12Resource>,
    pub gbuf_extra4: Option<ID3D12Resource>,
    pub gbuf_wetness: Option<ID3D12Resource>,
    pub gbuf_stencil: Option<ID3D12Resource>,
    pub gbuf_interior_mask: Option<ID3D12Resource>,
    pub gbuf_bent_cones: Option<ID3D12Resource>,
    pub s3_light_recs: Option<frame_inputs::BufferSlice>,
    pub s3_light_cols: Option<frame_inputs::BufferSlice>,
    pub s3_shadow_tbl: Option<frame_inputs::BufferSlice>,
}

/// Frame state handed from Stage 3 (`run_stage3_opaque`) to `dlss.rs` (`finalize_rr_guides`).
struct Stage3CarryState {
    #[allow(dead_code)]
    frame_num: u64,
    frame_idx: u32,
    ring: usize,
    render: [u32; 2],
    #[allow(dead_code)]
    jitter: [f32; 2],
    #[allow(dead_code)]
    depth_title: usize,
    #[allow(dead_code)]
    cb_gpu: u64,
    sample_cb: Box<SampleConstants>,
    view: rr::View,
    eye_world: [f32; 3],
    inv_pre_exp: f32,
    pre_exp: f32,
    cloud_active: bool,
    light_count: u32,
    tlas_instances: u32,
    snap: std::sync::Arc<FrameSnapshot>,
    gbuf0: Option<ID3D12Resource>,
    gbuf1: Option<ID3D12Resource>,
    gbuf2: Option<ID3D12Resource>,
    gbuf_extra3: Option<ID3D12Resource>,
    gbuf_extra4: Option<ID3D12Resource>,
    gbuf_wetness: Option<ID3D12Resource>,
    gbuf_stencil: Option<ID3D12Resource>,
    gbuf_interior_mask: Option<ID3D12Resource>,
    primary_depth: Option<ID3D12Resource>,
    sharc: SharcConstants,
    ff_threshold: f32,
    gray_luma: f32,
    rt_mini_base: [u32; 16],
}

static STAGE3_PENDING: AtomicBool = AtomicBool::new(false);
static STAGE3_RECORDED_PRESENT: AtomicU64 = AtomicU64::new(0);
static STAGE3_FRAME_SIG: AtomicU64 = AtomicU64::new(0);
static STAGE3_EXPOSURE_PRESENT: AtomicU64 = AtomicU64::new(0);
static LATEST_VELOCITY_TEX: Mutex<(usize, u64)> = Mutex::new((0, 0));

/// Computes a fast 64-bit frame signature from `(color_title, depth_title, cam_bytes)` so
/// multi-frame command-list pipelining never skips Frame N+1's Stage-3 dispatch when Frame N's
/// `dlss::dispatch` has not yet cleared `STAGE3_PENDING` (eliminating opening-scene blackouts!).
#[inline]
pub(crate) fn compute_stage3_frame_sig(color_title: usize, depth_title: usize, cam_bytes: &[u8; 480]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mix = |h: &mut u64, v: u64| {
        *h ^= v;
        *h = h.wrapping_mul(0x0000_0100_0000_01b3);
    };
    mix(&mut h, color_title as u64);
    mix(&mut h, depth_title as u64);
    // Hash camera projection/view/jitter rows (first 192 bytes cover view/proj + jitter).
    for chunk in cam_bytes[..192].chunks_exact(8) {
        mix(&mut h, u64::from_le_bytes(chunk.try_into().unwrap()));
    }
    if h == 0 { 1 } else { h }
}

/// Records the velocity pass's render target so Arch 2A Stage 3 can sample it if velocity ran early.
pub(crate) fn note_velocity_target(target_title: usize, frame: u64) {
    if target_title != 0 {
        *LATEST_VELOCITY_TEX.lock().unwrap_or_else(|e| e.into_inner()) = (target_title, frame);
    }
}

/// Returns the title resource pointer of this frame's velocity buffer if it already ran before Stage 3.
pub(crate) fn latest_velocity_target(frame: u64) -> usize {
    let (ptr, f) = *LATEST_VELOCITY_TEX.lock().unwrap_or_else(|e| e.into_inner());
    if ptr != 0 && f == frame { ptr } else { 0 }
}

static STAGE3_CLAIMED_RING: Mutex<([(u64, u64, u64); 8], usize)> = Mutex::new(([(0, 0, 0); 8], 0));

/// Clears any pending Stage-3 carry state on profile switches (e.g. NEE-AT -> Stock/Reference).
pub(crate) fn reset_stage3_pending() {
    STAGE3_PENDING.store(false, Ordering::Release);
    STAGE3_FRAME_SIG.store(0, Ordering::Release);
    STAGE3_EXPOSURE_PRESENT.store(0, Ordering::Release);
    *STAGE3_CLAIMED_RING.lock().unwrap_or_else(|e| e.into_inner()) = ([(0, 0, 0); 8], 0);
    if let Some(m) = ENGINE.get()
        && let Ok(mut g) = m.try_lock()
        && let Ok(e) = g.as_mut()
    {
        e.stage3_carry.clear();
    }
}

/// Returns true when Arch 2A Stage 3 is actively driving `primary_color` for Post-FX auto-exposure
/// (`00fae01469d3945d`). Unlike `STAGE3_PENDING`, this is NOT cleared by `finalize_rr_guides`
/// (which runs BEFORE Post-FX `00fae014`), preventing stale Arch-1 `RTXPT_AVG_LUM` from hijacking
/// indoor auto-exposure!
#[inline]
pub(crate) fn arch2a_stage3_active_for_exposure() -> bool {
    if !super::arch2a_enabled() {
        return false;
    }
    let exp_p = STAGE3_EXPOSURE_PRESENT.load(Ordering::Acquire);
    if exp_p == 0 {
        return false;
    }
    let now = super::bridge::presented_frame().saturating_add(1);
    now.saturating_sub(exp_p) <= 2
}

/// Returns true when Arch 2A Stage 3 already executed for the in-flight frame and has not yet
/// been consumed by `dlss.rs::finalize_rr_guides`. When `sig != 0`, also requires the exact
/// `(color_title, depth_title, cam_bytes)` frame signature to match so Frame N+1 pipelined ahead
/// of Frame N's `dlss::dispatch` NEVER skips Stage 3 and drops `primary_color` to black!
#[inline]
pub(crate) fn stage3_ran_this_frame() -> bool {
    stage3_ran_for_frame(0)
}

/// Fast pre-check using `(color_id, cam_bytes)` (`fast_sig`) BEFORE `Recorder::draw` builds
/// descriptor tables (`self.arguments`) or reads `*scene` textures for draws #2..#480.
#[inline]
pub(crate) fn stage3_fast_already_claimed(fast_sig: u64) -> bool {
    if fast_sig == 0 {
        return false;
    }
    let now = super::bridge::presented_frame();
    let g = STAGE3_CLAIMED_RING.lock().unwrap_or_else(|e| e.into_inner());
    g.0.iter()
        .any(|&(_, fs, rec)| fs == fast_sig && now.saturating_sub(rec) < 4)
}

/// Atomically claims Stage-3 opaque execution for `(sig, fast_sig)` using an 8-entry recently-claimed
/// ring so Frame N's `finalize_rr_guides()` (running concurrently under Native 1-frame CPU-GPU
/// pipelining!) can NEVER clear Frame N+1's claim mid-pass and cause the entire path tracer to
/// execute twice (`2.0x`) for the same frame!
pub(crate) fn try_claim_stage3_frame(sig: u64, fast_sig: u64) -> bool {
    let now = super::bridge::presented_frame();
    let mut g = STAGE3_CLAIMED_RING.lock().unwrap_or_else(|e| e.into_inner());
    if sig != 0
        && g.0
            .iter()
            .any(|&(s, _, rec)| s == sig && now.saturating_sub(rec) < 4)
    {
        return false;
    }
    let idx = g.1 % g.0.len();
    g.0[idx] = (sig, fast_sig, now);
    g.1 = g.1.wrapping_add(1);
    STAGE3_FRAME_SIG.store(sig, Ordering::Release);
    STAGE3_RECORDED_PRESENT.store(now, Ordering::Release);
    STAGE3_PENDING.store(true, Ordering::Release);
    true
}

/// Releases a Stage-3 claim when `run_stage3_opaque` returned `false` (e.g. warmup before TLAS ready).
pub(crate) fn release_stage3_claim(sig: u64) {
    if sig != 0 {
        let mut g = STAGE3_CLAIMED_RING.lock().unwrap_or_else(|e| e.into_inner());
        for entry in &mut g.0 {
            if entry.0 == sig {
                *entry = (0, 0, 0);
            }
        }
        if STAGE3_FRAME_SIG.load(Ordering::Acquire) == sig {
            STAGE3_PENDING.store(false, Ordering::Release);
        }
    }
}

#[inline]
pub(crate) fn stage3_ran_for_frame(sig: u64) -> bool {
    if !STAGE3_PENDING.load(Ordering::Acquire) {
        return false;
    }
    let rec = STAGE3_RECORDED_PRESENT.load(Ordering::Acquire);
    let now = super::bridge::presented_frame();
    if now.saturating_sub(rec) >= 2 {
        STAGE3_PENDING.store(false, Ordering::Release);
        return false;
    }
    if sig != 0 {
        let last_sig = STAGE3_FRAME_SIG.load(Ordering::Acquire);
        if last_sig != 0 && sig != last_sig {
            return false;
        }
    }
    true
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
    sun_light: (PolymorphicLightInfo, PolymorphicLightInfoEx, u64),
    lod_lights: Vec<PolymorphicLightInfo>,
    lod_lights_ex: Vec<PolymorphicLightInfoEx>,
    lod_hashes: Vec<u64>,
    lod_clips: Vec<RageLightClipData>,
    // Legacy CPU-side local light scratch retained only for ReSTIR PT & offline unit tests.
    lights: Vec<PolymorphicLightInfo>,
    lights_ex: Vec<PolymorphicLightInfoEx>,
    hashes: Vec<u64>,
    light_clips: Vec<RageLightClipData>,
    patch_meta: Vec<PatchLocalLightMeta>,
    local_grid: SpatialGrid2m,
    lod_cands: Vec<(f32, [f32; 3], usize)>,
    water_params: Vec<f32>,
    water_lights: Vec<(f32, [f32; 12])>,
    distant_cloud_params: Vec<f32>,
    distant_cands: Vec<(f32, [f32; 12])>,
    prev_owner_pos: std::collections::HashMap<(u32, u32, u8, i32, i32, i32), [f32; 3]>,
    cur_owner_pos: std::collections::HashMap<(u32, u32, u8, i32, i32, i32), [f32; 3]>,
    owner_counts: std::collections::HashMap<(u32, u32, u8), u32>,
    prev_eye: [f32; 3],
    eye_tick: u64,
    cam_is_moving: bool,
    glass_clip_lookup: Vec<(u16, [f32; 3], u32)>,
    last_light_clips_count: u32,
    moving_lights_active: bool,
}

impl Default for AnalyticLightScratch {
    fn default() -> Self {
        Self {
            sun_light: (PolymorphicLightInfo::default(), PolymorphicLightInfoEx::default(), 0),
            lod_lights: Vec::with_capacity(384),
            lod_lights_ex: Vec::with_capacity(384),
            lod_hashes: Vec::with_capacity(384),
            lod_clips: Vec::with_capacity(384),
            lights: Vec::with_capacity(512),
            lights_ex: Vec::with_capacity(512),
            hashes: Vec::with_capacity(512),
            light_clips: Vec::with_capacity(512),
            patch_meta: Vec::with_capacity(64),
            local_grid: SpatialGrid2m::default(),
            lod_cands: Vec::with_capacity(1024),
            water_params: Vec::with_capacity(28 + 128 * 12),
            water_lights: Vec::with_capacity(256),
            distant_cloud_params: Vec::with_capacity(36 + 128 * 12),
            distant_cands: Vec::with_capacity(256),
            prev_owner_pos: std::collections::HashMap::with_capacity(128),
            cur_owner_pos: std::collections::HashMap::with_capacity(128),
            owner_counts: std::collections::HashMap::with_capacity(64),
            prev_eye: [0.0; 3],
            eye_tick: 0,
            cam_is_moving: false,
            glass_clip_lookup: Vec::with_capacity(64),
            last_light_clips_count: 0,
            moving_lights_active: false,
        }
    }
}

/// Computes `live_compute_eye - stage3_eye_world` to re-anchor camera-relative `t_LiveLightRecs`
/// inside `V2PatchLocalLightsCS` across Compute vs Stage-3 frame boundaries (clamped `< 50 m`).
#[inline]
fn compute_live_eye_delta(live_compute_eye: Option<[f32; 3]>, stage3_eye_world: [f32; 3]) -> [f32; 3] {
    live_compute_eye.map_or([0.0; 3], |ce| {
        let d = [
            ce[0] - stage3_eye_world[0],
            ce[1] - stage3_eye_world[1],
            ce[2] - stage3_eye_world[2],
        ];
        let d2 = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
        if d2.is_finite() && d2 < 2500.0 { d } else { [0.0; 3] }
    })
}

/// Packs `V2GlassReflCS` light gate bits: `[0..1] r18 interior/exterior`, `bit 2 = noShadow`, `bit 3 = isCapsule`.
#[inline]
fn pack_glass_light_gate(flags_r18: u32, no_shadow: bool, is_capsule: bool) -> u32 {
    ((flags_r18 >> 20) & 3) | (u32::from(no_shadow) << 2) | (u32::from(is_capsule) << 3)
}

/// Packs `t_CloudShadowParams[0..8]` header plus up to 128 distant LOD (`120..4096 m`) & far local
/// (`> 100 m`) lights at `[9..]` (3 x float4 each, count in `asuint([8].w)`) for `V2Stage3OpaqueOutCS`.
fn pack_distant_opaque_cloud_params(
    out: &mut Vec<f32>,
    cands: &mut Vec<(f32, [f32; 12])>,
    header_36: &[f32; 36],
    snap: &FrameSnapshot,
    eye_world: [f32; 3],
    pre_exp: f32,
) {
    out.clear();
    out.extend_from_slice(header_36);
    cands.clear();
    let eye_len2 = eye_world[0] * eye_world[0] + eye_world[1] * eye_world[1] + eye_world[2] * eye_world[2];
    // Far >100m 512B local lights are built 100% on the GPU into `t_LiveReflLights[1409..]` (`t66`).
    // Here we only pack distant 92B LOD lights (`120..4096 m`), zero CPU local-light readback!
    let lod_shift = snap.lod_lights_copy_eye.and_then(|ce| {
        let s = [ce[0] - eye_world[0], ce[1] - eye_world[1], ce[2] - eye_world[2]];
        let s2 = s[0] * s[0] + s[1] * s[1] + s[2] * s[2];
        (s2.is_finite() && s2 < 2500.0).then_some(s)
    });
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
        if !d2.is_finite() || d2 < 120.0 * 120.0 || d2 > 4096.0 * 4096.0 {
            continue;
        }
        let range = ll.range.clamp(1.0, 500.0);
        let inv_rmax_sq = 1.0 / (range * range);
        let col = ll.color_intensity.map(|v| (v * pre_exp).clamp(0.0, 1.0e9));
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
        let score = (lum * range) / (d2 + 1000.0);
        cands.push((
            score,
            [
                pos[0], pos[1], pos[2], inv_rmax_sq,
                col[0], col[1], col[2], cos_o,
                dir[0], dir[1], dir[2], inv_cd,
            ],
        ));
    }
    if cands.len() > 128 {
        cands.select_nth_unstable_by(128, |a, b| b.0.total_cmp(&a.0));
        cands.truncate(128);
    }
    let count = cands.len().min(128) as u32;
    out[35] = f32::from_bits(count);
    for (_, packed) in cands.iter().take(count as usize) {
        out.extend_from_slice(packed);
    }
}

/// Stable 64-bit NEE-AT identity hash for dynamic/vehicle lights keyed by `(owner_key52, owner_key53)`
/// (with optional coarse-cell disambiguator `cell_salt` when multiple bulbs share one MLO/vehicle owner).
fn owner_light_identity_hash(owner52: u32, owner53: u32, kind: u32, sub: u32, cell_salt: u64) -> u64 {
    let mut h: u64 = 0x9E37_79B9_7F4A_7C15 ^ cell_salt;
    h ^= u64::from(owner52) | (u64::from(owner53) << 32);
    h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    h ^= (u64::from(kind) << 16) | u64::from(sub);
    h = (h ^ (h >> 30)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (h ^ (h >> 31)).max(1)
}

/// Saved descriptor/constant state from the current frame's `record_water_reflections` pass so
/// `record_water_sun_shadow` (`V2WaterSunShadowCS`) can populate GTA VI's native half-res `t81`
/// (`960x544 R8G8_UNORM`) right before `PS_ResolveDeferred_0` draws without colliding with Stage 3.
struct WaterSunShadowCtx {
    frame: u64,
    view_heap_ptr: usize,
    base_slot: u32,
    cb_gpu: u64,
    mini: [u32; 16],
    kept: Vec<ID3D12Resource>,
}

struct Engine {
    pipelines: Pipelines,
    persistent: PersistentResources,
    lights_baker: LightsBaker,
    rtxdi: Option<RtxdiPass>,
    frame_res: Option<FrameResources>,
    frame_index: u32,
    water_frame_index: u32,
    glass_frame_index: u32,
    prev_view: Option<SimpleViewConstants>,
    prev_cam_data: Option<PathTracerCameraData>,
    prev_rr_view: Option<rr::View>,
    prev_finalize_view: Option<SimpleViewConstants>,
    prev_finalize_eye: [f32; 3],
    prev_camera_pos: [f32; 3],
    prev_delta_cam: [f32; 3],
    sharc_origin: Option<[f32; 3]>,
    sharc_ref_pre_exp: f32,
    avg_lum_warmup_frames: u32,
    cut_warmup_frames: u32,
    last_probe_frame: u64,
    last_config_gen: u64,
    last_mode: Mode,
    last_restir_mode: super::RestirMode,
    ref_accum_count: u32,
    ref_accum_prev_pre_exp: f32,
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
    water_refl_prev_view: Option<SimpleViewConstants>,
    water_refl_prev_eye: [f32; 3],
    water_refl_hist_ping: bool,
    water_refl_hist_valid: bool,
    water_refl_prev_pre_exp: f32,
    water_refl_last_frame: u64,
    water_hit_t_written_frame: u64,
    prev_post_stage9_valid: bool,
    prev_post_stage9_pre_exp: f32,
    last_water_sun_ctx: Option<WaterSunShadowCtx>,
    glass_ring_view_heap_ptr: usize,
    glass_ring_base_slots: [u32; RING_SLOTS],
    glass_ring_static_init: [bool; RING_SLOTS],
    glass_refl_prev_view: Option<SimpleViewConstants>,
    glass_refl_prev_eye: [f32; 3],
    glass_refl_hist_ping: bool,
    glass_refl_hist_valid: bool,
    glass_refl_hist_age: u32,
    glass_refl_prev_pre_exp: f32,
    glass_refl_last_frame: u64,
    glass_hit_t_written_frame: u64,
    glass_trans_ring_view_heap_ptr: usize,
    glass_trans_ring_base: u32,
    glass_trans_ring_idx: u32,
    glass_trans_hist_ping: bool,
    glass_trans_hist_valid: bool,
    glass_trans_hist_age: u32,
    glass_trans_prev_pre_exp: f32,
    water_seabed_hist_ping: bool,
    water_seabed_hist_valid: bool,
    water_seabed_prev_pre_exp: f32,
    finalize_ring_view_heap_ptr: usize,
    finalize_ring_base_slots: [u32; RING_SLOTS],
    finalize_ring_per_res_gen: [u64; RING_SLOTS],
    stage3_carry: std::collections::VecDeque<Stage3CarryState>,
    ref_accum_is_stage3: bool,
    cam_mlo_probe_ready: bool,
    gbuf_slot_extra3: Option<usize>,
    gbuf_slot_extra4: Option<usize>,
    gbuf_slot_wetness: Option<usize>,
    light_scratch: AnalyticLightScratch,
    shader_stamp: Option<std::time::SystemTime>,
    pending_ipc_audit: Option<(u32, std::path::PathBuf)>,
    pending_ipc_probe: Option<(u32, [u32; 2], std::path::PathBuf)>,
}

static ENGINE: OnceLock<Mutex<Result<Engine, String>>> = OnceLock::new();

/// True once the RTXPT v2 `Engine` has been initialized (used by `capture.rs` to avoid splitting
/// command lists via `rec.aside` on Frame 0 before Stage 3 has created the pipelines/resources).
#[inline]
pub(crate) fn is_engine_ready() -> bool {
    ENGINE
        .get()
        .is_some_and(|l| l.lock().unwrap_or_else(|e| e.into_inner()).is_ok())
}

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

/// Builds GTA VI's per-light clip-plane, finite-range (`r_max`), rect barn-door, 2D/Cube Gobo,
/// `r18` flag gating, and RT shadow owner-fixture descriptor (`d45b2b89` + `2561af95` + `07c93bfb`).
fn make_rage_light_clip(
    pl: &super::rage_decode::RageLocalLight,
    pos_unshifted: [f32; 3],
    hw: f32,
    hh: f32,
    delta_world: [f32; 3],
    is_moving: bool,
    raster_z_near: f32,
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
    let has_spot_beam = pl.kind == 1
        && pl.spot_beam.iter().all(|v| v.is_finite())
        && (pl.spot_beam[0] > 1e-4 || pl.spot_beam[1] > 1e-4);
    let has_fade = pl.fade_slope.is_finite()
        && pl.fade_bias.is_finite()
        && (pl.fade_slope.abs() > 1e-6 || (pl.fade_bias - 1.0).abs() > 1e-4);
    let eff_shadow_str = if pl.shadow_idx == 0x1FF { 0u8 } else { pl.shadow_strength };
    let has_rt_shadow = (pl.flags_r18 & (1 << 28)) != 0;
    let has_retail_shadow = eff_shadow_str < 255 || !has_rt_shadow;
    let is_spot_cone = pl.kind == 1 && pl.outer_cos > -0.95 && pl.outer_cos < 0.995;
    let r18_hi16 = (pl.flags_r18 >> 16) & 0xFFFF;
    let has_r18_gate = (r18_hi16 & 0x0632) != 0; // bit 17 PED_ONLY, bit 20 INTERIOR_ONLY, bit 21 EXTERIOR_ONLY, bit 25 NO_GI_BOUNCE, bit 26 EXCLUDE_PEDS
    let has_gobo = pl.gobo_srv_idx != 0;
    let has_area_tex = pl.area_tex_srv_idx != 0;
    // Retail `07c93bfb` (`trace_shadow_rays.hlsli:131-141`) ONLY uses full-prop `owner_key` skip
    // for RT-shadowed lights (`has_rt_shadow`); raster-shadowed bedside lamps (`!has_rt_shadow`)
    // use D16 cubemaps where opaque ceramic lamp vases still cast shadows onto the brass base and
    // nightstand while translucent `matId 5|7` lampshades pass light (`skipLampshade`).
    let has_owner_skip = has_rt_shadow
        && (pl.owner_key53 & 0x8000_0000) != 0
        && (pl.owner_key52 != 0 || (pl.owner_key53 & 0x7FFF_FFFF) != 0x001F_FFFF);
    let base_near_bias = if pl.shadow_near_bias.is_finite() && pl.shadow_near_bias > 0.0 {
        pl.shadow_near_bias
    } else {
        0.0
    };
    let eff_raster_near = if !has_rt_shadow && raster_z_near.is_finite() && raster_z_near > 0.0 && raster_z_near < 0.5 {
        raster_z_near
    } else {
        0.0
    };
    let shadow_near_bias = base_near_bias.max(eff_raster_near).min(0.5);
    let has_hair_area = pl.spec_emit_radius > 0.0 || pl.min_roughness_boost > 0 || pl.kind == 3;
    let has_trans_scale = pl.translucent_scale < 255;
    if !has_clips
        && inv_rmax_sq <= 0.0
        && !has_barn
        && !has_spot_beam
        && !has_fade
        && !has_retail_shadow
        && !is_spot_cone
        && !has_r18_gate
        && !has_gobo
        && !has_area_tex
        && !has_owner_skip
        && !has_hair_area
        && !has_trans_scale
        && shadow_near_bias <= 1e-4
        && !is_moving
    {
        return None;
    }
    let ax = pl.tangent_a;
    let d = pl.dir;
    // Exact GTA VI `axisC = cross(dir, axisA)` (`d45b2b89:002b68-002b9c`, `2561af95:5730-5738`).
    let c_raw = [
        d[1] * ax[2] - d[2] * ax[1],
        d[2] * ax[0] - d[0] * ax[2],
        d[0] * ax[1] - d[1] * ax[0],
    ];
    let cl = (c_raw[0] * c_raw[0] + c_raw[1] * c_raw[1] + c_raw[2] * c_raw[2]).sqrt().max(1e-6);
    let ac = [c_raw[0] / cl, c_raw[1] / cl, c_raw[2] / cl];
    let gobo_proj_xy = if pl.kind == 3 {
        pl.proj_mip_scale_xy
    } else {
        pl.gobo_proj_xy_z
    };
    // Bit 0: `has_owner_skip`, bits 8..15: `eff_shadow_str`, bit 16: retail shadow metadata valid,
    // bit 20: `has_rt_shadow` (`r18` bit 28, `07c93bfb:1756`),
    // bits 24..31: `translucent_scale` (`rec[+0x3C][23:16]`, `a9a0b814:@004870` & `78a7a69c:@005048`).
    let owner_flags_packed = u32::from(has_owner_skip)
        | (u32::from(eff_shadow_str) << 8)
        | (1u32 << 16)
        | (u32::from(has_rt_shadow) << 20)
        | (u32::from(pl.translucent_scale) << 24);
    // Exact retail `a944b2f7:@0038F4..@003920`: Rect hair `v100 = barnDoors * cosLight / d^2` (no `w58`, no `Area`, no `1/PI`)
    // vs RTXPT v2 `kTriangle` irradiance `col * (w58 * 4 * hw * hh / PI) * cosLight / d^2`:
    // exact ratio = `PI / (w58 * 4 * hw * hh)` packed as fp16 in `meta.w >> 16`.
    let rect_hair_scale = if pl.kind == 3 && hw > 0.01 && hh > 0.01 && pl.w58.is_finite() && pl.w58 > 1e-4 {
        (std::f32::consts::PI / (pl.w58 * 4.0 * hw * hh)).clamp(0.01, 4.0)
    } else {
        1.0
    };
    let has_capsule_seg = pl.kind == 2 && pl.shadow_hi.is_finite() && pl.shadow_hi > 0.01;
    let rect_fade_packed = if pl.kind == 3 {
        u32::from(f32_to_f16(pl.fade_slope.clamp(-65000.0, 65000.0)))
            | (u32::from(f32_to_f16(pl.fade_bias.clamp(-65000.0, 65000.0))) << 16)
    } else {
        // Exact retail `d45b2b89:@00332c, @003894`: store `r_bulb^2 = hs_lo^2` (`rec[+0x2C].lo^2`)
        // for softened Spot (`1 / (r_bulb^2 + distSq)`) & Capsule closest-point evaluation.
        (pl.hs_lo * pl.hs_lo).to_bits()
    };
    Some(RageLightClipData {
        clip_planes: pl.clip_plane_data,
        light_pos_inv_rmax_sq: [pos_unshifted[0], pos_unshifted[1], pos_unshifted[2], inv_rmax_sq],
        meta: [
            u32::from(pl.clip_planes.min(11))
                | (u32::from(pl.clip_invert) << 4)
                | (u32::from(pl.gobo_max_mip & 0xF) << 8),
            rect_fade_packed,
            u32::from(pl.kind) | (r18_hi16 << 16),
            u32::from(has_barn)
                | (if has_spot_beam { 2 } else { 0 })
                | (if has_capsule_seg { 4 } else { 0 })
                | (u32::from(f32_to_f16(rect_hair_scale)) << 16),
        ],
        // For `kind == 3` (Rect): `.w = hw/hh`; for `kind != 3` (Point/Spot/Capsule): `.w = fade_slope/fade_bias` (`+0x3C/+0x38`).
        axis_a_hw: [ax[0], ax[1], ax[2], if pl.kind == 3 { hw } else { pl.fade_slope }],
        axis_c_hh: [ac[0], ac[1], ac[2], if pl.kind == 3 { hh } else { pl.fade_bias }],
        // Disjoint by `kind`: `kind == 3` uses `barn_doors`, `kind == 1` uses `spot_beam`,
        // `kind == 2` uses `[0.5 * shadow_hi, 0, 0, 0]` for exact segment `distSq` (`d45b2b89:@00384c`).
        barn_doors: if has_barn {
            pl.barn_doors
        } else if has_spot_beam {
            pl.spot_beam
        } else if has_capsule_seg {
            [0.5 * pl.shadow_hi.clamp(0.01, 16.0), 0.0, 0.0, 0.0]
        } else {
            [0.0; 4]
        },
        owner_keys_bias: [
            pl.owner_key52,
            pl.owner_key53,
            shadow_near_bias.to_bits(),
            owner_flags_packed,
        ],
        dir_fade: [d[0], d[1], d[2], pl.gobo_fade_bias],
        gobo_proj_uv: [
            gobo_proj_xy[0],
            gobo_proj_xy[1],
            pl.gobo_uv_scale[0],
            pl.gobo_uv_scale[1],
        ],
        gobo_meta: [
            pl.gobo_srv_idx,
            pl.gobo_tint_rgb24,
            u32::from(f32_to_f16(pl.gobo_fade_slope)) | (u32::from(pl.capsule_gobo_blend) << 16),
            u32::from(pl.min_roughness_boost) | (u32::from(f32_to_f16(pl.spec_emit_radius)) << 16),
        ],
        motion_meta: [
            delta_world[0],
            delta_world[1],
            delta_world[2],
            if is_moving { 1.0 } else { 0.0 },
        ],
        area_meta: [
            (pl.area_tex_srv_idx & 0x00FF_FFFF) | (u32::from(pl.area_tex_diff_blend) << 24),
            pl.area_tex_uv_scale_raw,
            pl.area_tex_uv_bias_raw,
            pl.proj_mip_scale_raw,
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

/// Builds ONLY the Sun light (`slot 2812`) and distant 92B LOD lights (`[4861..]`, with clip
/// indices offset by `GPU_LOCAL_SLOTS = 512`) on the CPU. All 512B local lights are built 100%
/// on the GPU in `V2BuildLocalLightsCS` directly from GTA VI's live Frame-N VRAM buffers
/// (zero GPU->CPU readback, zero frame lag, zero `copy_eye` drift).
fn build_sun_and_lod_lights_into(
    scratch: &mut AnalyticLightScratch,
    snap: &FrameSnapshot,
    eye_world: [f32; 3],
    pre_exposure: f32,
    cloud_base: f32,
) {
    scratch.lod_lights.clear();
    scratch.lod_lights_ex.clear();
    scratch.lod_hashes.clear();
    scratch.lod_clips.clear();
    scratch.lod_cands.clear();
    scratch.moving_lights_active = false;
    scratch.eye_tick = scratch.eye_tick.wrapping_add(1);
    let prev_eye = scratch.prev_eye;
    let cam_jump_d2 = if scratch.eye_tick > 1 {
        (eye_world[0] - prev_eye[0]).powi(2)
            + (eye_world[1] - prev_eye[1]).powi(2)
            + (eye_world[2] - prev_eye[2]).powi(2)
    } else {
        0.0
    };
    scratch.cam_is_moving = cam_jump_d2.is_finite() && cam_jump_d2 > 0.02 * 0.02;
    scratch.prev_eye = eye_world;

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
        scratch.sun_light = (l, lx, 0x554E_0000_0000_0001u64);
    } else if snap.live_light_recs.is_none() && snap.lod_lights.is_empty() {
        let dir = [0.3f32, -0.5, 0.81];
        let dlen = (dir[0] * dir[0] + dir[1] * dir[1] + dir[2] * dir[2]).sqrt();
        let sun_center = [dir[0] / dlen * SUN_DIST, dir[1] / dlen * SUN_DIST, dir[2] / dlen * SUN_DIST];
        let (l, lx) = make_sphere_light(sun_center, 3.0, [2.0, 1.9, 1.7], None);
        scratch.sun_light = (l, lx, 0x554E_0000_0000_0002u64);
    } else {
        scratch.sun_light = (PolymorphicLightInfo::default(), PolymorphicLightInfoEx::default(), 0);
    }

    if !snap.lod_lights.is_empty() {
        let eye_len2 = eye_world[0] * eye_world[0] + eye_world[1] * eye_world[1] + eye_world[2] * eye_world[2];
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
            let lum = (ll.color_intensity[0] * 0.2126
                + ll.color_intensity[1] * 0.7152
                + ll.color_intensity[2] * 0.0722)
                .max(0.0);
            let score = (lum * ll.range) / (dist2 + 100.0);
            scratch.lod_cands.push((score, pos_rel, ll_idx));
        }
        const MAX_LOD_LIGHTS: usize = 384;
        if scratch.lod_cands.len() > MAX_LOD_LIGHTS {
            scratch.lod_cands.select_nth_unstable_by(MAX_LOD_LIGHTS, |a, b| b.0.total_cmp(&a.0));
            scratch.lod_cands.truncate(MAX_LOD_LIGHTS);
        }
        for &(_, pos_rel, ll_idx) in scratch.lod_cands.iter() {
            let ll = &snap.lod_lights[ll_idx];
            let r_proxy: f32 = 0.08;
            let scale = (1.0 / (std::f32::consts::PI * r_proxy * r_proxy)) * pre_exposure;
            let rad = ll.color_intensity.map(|v| (v * scale).clamp(0.0, 1.0e9));
            let spot = ll.is_spot.then(|| {
                let outer_c = if ll.cos_outer.is_finite() { ll.cos_outer.clamp(-0.99, 0.995) } else { 0.0 };
                let inner_c = if ll.cos_inner.is_finite() {
                    ll.cos_inner.clamp((outer_c + 1e-3).min(1.0), 1.0)
                } else {
                    (outer_c + 1e-3).min(1.0)
                };
                (ll.dir, outer_c, inner_c)
            });
            let (mut l, mut lx) = make_sphere_light(pos_rel, r_proxy, rad, spot);
            let inv_rmax_sq = 1.0 / (ll.range * ll.range).max(0.25);
            let mut clip_planes = [[0.0f32; 4]; 12];
            let clip_cnt = if ll.has_clip_plane {
                clip_planes[0] = ll.clip_plane;
                1u32
            } else {
                0u32
            };
            scratch.lod_clips.push(RageLightClipData {
                clip_planes,
                light_pos_inv_rmax_sq: [pos_rel[0], pos_rel[1], pos_rel[2], inv_rmax_sq],
                // BUG-63: Tag 92B distant exterior city streetlights with `EXTERIOR_ONLY` (`r18` bit 21)
                // matching retail `b0f711280e298008` so exterior Miami streetlights never flood dark MLO
                // nightclub / bar / stairwell interiors with a warm beige-grey wash!
                meta: [clip_cnt, 0, u32::from(ll.is_spot) | (1u32 << 21), 0],
                axis_a_hw: [0.0; 4],
                axis_c_hh: [0.0; 4],
                barn_doors: [0.0; 4],
                owner_keys_bias: [0, 0, 0, 0],
                dir_fade: [ll.dir[0], ll.dir[1], ll.dir[2], 0.0],
                gobo_proj_uv: [0.0; 4],
                gobo_meta: [0; 4],
                motion_meta: [0.0; 4],
                area_meta: [0; 4],
            });
            let clip_idx_plus_one = super::lights_baker::GPU_LOCAL_SLOTS + scratch.lod_clips.len() as u32;
            attach_clip_index(&mut l, &mut lx, clip_idx_plus_one, ll.dir);
            let world_pos = [
                pos_rel[0] + eye_world[0],
                pos_rel[1] + eye_world[1],
                pos_rel[2] + eye_world[2],
            ];
            scratch.lod_lights.push(l);
            scratch.lod_lights_ex.push(lx);
            scratch.lod_hashes.push(light_identity_hash(16 + u32::from(ll.is_spot), world_pos, 0));
        }
    }
}

/// Collects GTA VI's live directional sun + local point/spot/rect lights into upstream RTXPT
/// `PolymorphicLightInfo` / `PolymorphicLightInfoEx` arrays (used for ReSTIR PT & offline unit tests).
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
    scratch.patch_meta.clear();
    scratch.glass_clip_lookup.clear();
    scratch.local_grid.clear();
    scratch.lod_cands.clear();
    std::mem::swap(&mut scratch.prev_owner_pos, &mut scratch.cur_owner_pos);
    scratch.cur_owner_pos.clear();
    scratch.owner_counts.clear();
    scratch.moving_lights_active = false;
    scratch.eye_tick = scratch.eye_tick.wrapping_add(1);
    let prev_eye = scratch.prev_eye;
    let cam_jump_d2 = if scratch.eye_tick > 1 {
        (eye_world[0] - prev_eye[0]).powi(2)
            + (eye_world[1] - prev_eye[1]).powi(2)
            + (eye_world[2] - prev_eye[2]).powi(2)
    } else {
        0.0
    };
    let cam_is_moving = cam_jump_d2.is_finite() && cam_jump_d2 > 0.02 * 0.02;
    scratch.prev_eye = eye_world;
    let lights = &mut scratch.lights;
    let lights_ex = &mut scratch.lights_ex;
    let hashes = &mut scratch.hashes;
    let light_clips = &mut scratch.light_clips;
    let patch_meta = &mut scratch.patch_meta;
    let local_grid = &mut scratch.local_grid;
    let lod_cands = &mut scratch.lod_cands;
    let prev_owner_pos = &scratch.prev_owner_pos;
    let cur_owner_pos = &mut scratch.cur_owner_pos;
    let owner_counts = &mut scratch.owner_counts;
    let moving_lights_active = &mut scratch.moving_lights_active;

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
    // Build combined local light list: live Frame-N-2 readback lights + continuous-distance
    // Step 2 Clean Local-Light Architecture:
    // ZERO CPU `persisted_local_lights` cache! With `DARNER_LIGHT_OMNI=1`, GTA VI natively emits
    // ALL nearby 360-degree + adjacent MLO room lights every frame directly into `snap.local_lights`
    // (0-frame lag, 0 `copy_eye` drift, 0 teleported spotlights onto walls while walking).
    let combined_locals: Vec<(super::rage_decode::RageLocalLight, bool, Option<[f32; 3]>)> =
        snap.local_lights.iter().map(|pl| (*pl, false, None)).collect();
    // Count shared owners across the ENTIRE `combined_locals` (live + persisted) so frustum-culling
    // a sibling MLO lamp during 360-degree rotation NEVER toggles `owner_shared` (`2 <-> 1`) and
    // wipes NEE-AT `p2c` temporal feedback history!
    for (pl, _, _) in &combined_locals {
        let has_stable_owner =
            pl.owner_key52 != 0 || (pl.owner_key53 & 0x7FFF_FFFF) != 0x001F_FFFF;
        if has_stable_owner {
            *owner_counts
                .entry((pl.owner_key52, pl.owner_key53, pl.kind))
                .or_insert(0) += 1;
        }
    }
    for (pl_val, is_persisted, settled_wp) in &combined_locals {
        let pl = pl_val;
        if lights.len() + 4 >= MAX_V2_LIGHTS {
            break;
        }
        let is_interior_light = (pl.flags_r18 & (1 << 20)) != 0;
        let raw_d2 = pl.pos_raw[0] * pl.pos_raw[0] + pl.pos_raw[1] * pl.pos_raw[1] + pl.pos_raw[2] * pl.pos_raw[2];
        let is_world_pos = !*is_persisted && eye_len2 > 250_000.0 && {
            let d = [
                pl.pos_raw[0] - eye_world[0],
                pl.pos_raw[1] - eye_world[1],
                pl.pos_raw[2] - eye_world[2],
            ];
            d[0] * d[0] + d[1] * d[1] + d[2] * d[2] < raw_d2
        };
        let mut pos_rel = if *is_persisted {
            pl.pos_raw
        } else if is_interior_light && cam_is_moving
            && let Some(swp) = settled_wp
        {
            // Keep static interior MLO lamp anchored to its settled world coordinate while walking
            // so 2-frame `copy_eye` skew cannot shift it onto the wrong wall/cabinet!
            [swp[0] - eye_world[0], swp[1] - eye_world[1], swp[2] - eye_world[2]]
        } else if is_world_pos {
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
        if !dist2.is_finite() || dist2 > 350.0 * 350.0 || dist2 < 1e-6 {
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
        // Use settled world position (when available) for cell quantization & identity hashing so
        // walking `copy_eye` jitter can NEVER bounce a stationary lamp across a 50 cm grid cell!
        let hash_world_pos = if let Some(swp) = settled_wp {
            if pl.kind == 1 && pl.emitter_shift > 1e-4 {
                [
                    swp[0] + pl.dir[0] * pl.emitter_shift,
                    swp[1] + pl.dir[1] * pl.emitter_shift,
                    swp[2] + pl.dir[2] * pl.emitter_shift,
                ]
            } else {
                *swp
            }
        } else {
            world_pos
        };
        let has_stable_owner =
            pl.owner_key52 != 0 || (pl.owner_key53 & 0x7FFF_FFFF) != 0x001F_FFFF;
        let owner_shared = has_stable_owner
            && owner_counts
                .get(&(pl.owner_key52, pl.owner_key53, pl.kind))
                .copied()
                .unwrap_or(0)
                > 1;
        let (cell_x, cell_y, cell_z) = if owner_shared {
            (
                (hash_world_pos[0] * 2.0).round() as i32,
                (hash_world_pos[1] * 2.0).round() as i32,
                (hash_world_pos[2] * 2.0).round() as i32,
            )
        } else {
            (0, 0, 0)
        };
        let (delta_world, is_moving) = if has_stable_owner && !*is_persisted && !is_interior_light {
            let key = (pl.owner_key52, pl.owner_key53, pl.kind, cell_x, cell_y, cell_z);
            cur_owner_pos.insert(key, world_pos);
            if let Some(prev) = prev_owner_pos.get(&key) {
                let d = [
                    world_pos[0] - prev[0],
                    world_pos[1] - prev[1],
                    world_pos[2] - prev[2],
                ];
                let d2 = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
                // Require > 15 cm displacement while the camera itself is walking (`cam_is_moving`)
                // so `copy_eye` jitter on outdoor streetlights never falsely oscillates SHaRC
                // accumulation between 10 and 4 frames!
                let min_move = if cam_is_moving { 0.15f32 } else { 0.04f32 };
                let moved = d2.is_finite() && d2 > min_move * min_move && d2 < 2.0 * 2.0;
                if moved && dist2 < 100.0 * 100.0 {
                    *moving_lights_active = true;
                }
                (d, moved)
            } else {
                ([0.0; 3], false)
            }
        } else {
            ([0.0; 3], false)
        };
        // Unconditionally salt interior MLO fixtures with a coarse 1.0 m world cell instead of
        // conditionally toggling `cell_salt` on `owner_counts > 1`: prevents sibling frustum-cull
        // from flipping `owner_shared` (`2 <-> 1`) and wiping NEE-AT `p2c` temporal feedback,
        // while keeping exterior moving vehicle headlights (`!is_interior_light`) hash-invariant
        // across Frame 0 -> Frame 1 when they start moving!
        let cell_salt = if is_interior_light {
            let sx = hash_world_pos[0].round() as i32;
            let sy = hash_world_pos[1].round() as i32;
            let sz = hash_world_pos[2].round() as i32;
            (u64::from(sx as u32) << 42)
                ^ (u64::from(sy as u32) << 21)
                ^ u64::from(sz as u32)
        } else if owner_shared {
            (u64::from(cell_x as u32) << 42)
                ^ (u64::from(cell_y as u32) << 21)
                ^ u64::from(cell_z as u32)
        } else {
            0
        };
        let make_hash = |sub: u32| -> u64 {
            if has_stable_owner {
                owner_light_identity_hash(pl.owner_key52, pl.owner_key53, u32::from(pl.kind), sub, cell_salt)
            } else {
                light_identity_hash(u32::from(pl.kind), hash_world_pos, sub)
            }
        };
        let w58 = if pl.w58.is_finite() && pl.w58 > 0.0 { pl.w58 } else { 1.0 };
        let has_rt_shadow = (pl.flags_r18 & (1 << 28)) != 0;
        let r_default = if pl.radius.is_finite() {
            pl.radius.clamp(0.015, 0.85)
        } else {
            0.035
        };
        let r_raw = if pl.raw_radius.is_finite() && pl.raw_radius > 1e-4 { pl.raw_radius } else { r_default };
        let raster_z_near = if pl.raster_shadow_idx != 0x1FF {
            snap.shadow_table
                .get(usize::from(pl.raster_shadow_idx))
                .map_or(0.0, |e| e.z_near)
        } else {
            0.0
        };
        // Preserve soft area-light penumbras on raster-shadowed indoor Point/Spot lights (`ch1-sarc0001`
        // TV & room lamps: `hs_lo = 0.22..0.65 m`, `sh_lo = 0.08..0.22 m` — NEVER crush them down to
        // a 1.5 cm pinhole!). Only tighten `kind == 2` Capsules and fixtures physically crammed
        // `< 6 cm` under a cabinet (`raster_z_near in 0.01..0.06 m`) so they never self-occlude!
        let r_proxy = if !has_rt_shadow && pl.kind == 2 {
            let max_col = pl.color_intensity[0]
                .max(pl.color_intensity[1])
                .max(pl.color_intensity[2])
                .max(0.0);
            let r_min_no_clamp =
                ((max_col * w58 * r_raw * r_raw * pre_exposure) / (std::f32::consts::PI * 40_000.0)).sqrt();
            if r_min_no_clamp.is_finite() {
                r_min_no_clamp.clamp(0.015, 0.035)
            } else {
                0.015
            }
        } else if !has_rt_shadow && pl.kind != 3 {
            let max_col = pl.color_intensity[0]
                .max(pl.color_intensity[1])
                .max(pl.color_intensity[2])
                .max(0.0);
            let r_min_no_clamp =
                ((max_col * w58 * r_raw * r_raw * pre_exposure) / (std::f32::consts::PI * 40_000.0)).sqrt();
            let min_safe = if r_min_no_clamp.is_finite() { r_min_no_clamp.clamp(0.035, 0.05) } else { 0.035 };
            let hs_soft = if pl.hs_lo.is_finite() && pl.hs_lo > 0.0 { pl.hs_lo * 0.35 } else { 0.0 };
            let mut r_soft = r_default.max(hs_soft).clamp(0.05, 0.25);
            // Respect tight raster cubemap `z_near` (including `li=13` bedside bulb `z_near = 0.004 m`!)
            // so shaded lamp bulbs stay INSIDE their lampshade collar instead of swelling to a 10-50 cm
            // sphere that leaks onto the ceramic vase and washes out normal-mapped ridges on nearby cups!
            if raster_z_near > 1e-4 && raster_z_near < 0.06 {
                r_soft = r_soft.min((raster_z_near * 0.90).max(min_safe));
            }
            r_soft
        } else {
            r_default
        };
        let rect_hw = if pl.kind == 3 && pl.hs_lo > 0.01 && pl.hs_hi > 0.01 { pl.hs_lo.clamp(0.01, 50.0) } else { 0.0 };
        let rect_hh = if pl.kind == 3 && pl.hs_lo > 0.01 && pl.hs_hi > 0.01 { pl.hs_hi.clamp(0.01, 50.0) } else { 0.0 };
        let clip_idx_plus_one = if let Some(clip) = make_rage_light_clip(
            pl,
            pos_unshifted,
            rect_hw,
            rect_hh,
            delta_world,
            is_moving,
            raster_z_near,
        ) {
            light_clips.push(clip);
            light_clips.len() as u32
        } else {
            0
        };
        let clip_idx_0 = if clip_idx_plus_one > 0 { clip_idx_plus_one - 1 } else { u32::MAX };
        if clip_idx_plus_one > 0 {
            scratch.glass_clip_lookup.push((pl.slot_idx, pos_rel, clip_idx_plus_one));
        }
        let base_meta_bits = u32::from(pl.slot_idx)
            | (u32::from(pl.kind & 3) << 16)
            | (u32::from(has_stable_owner) << 24)
            | (u32::from(is_moving) << 26);
        match pl.kind {
            3 if pl.hs_lo > 0.01 && pl.hs_hi > 0.01 => {
                let hw = rect_hw;
                let hh = rect_hh;
                let scale = (w58 / std::f32::consts::PI) * pre_exposure;
                let rad = pl.color_intensity.map(|v| (v * scale).clamp(0.0, 1.0e9));
                for (sub, (mut l, mut lx)) in make_rect_as_triangles(pos_rel, pl.tangent_a, pl.dir, hw, hh, rad).into_iter().enumerate() {
                    attach_clip_index(&mut l, &mut lx, clip_idx_plus_one, pl.dir);
                    let a_idx = lights.len() as u32;
                    lights.push(l);
                    lights_ex.push(lx);
                    hashes.push(make_hash(sub as u32));
                    let meta_src = if *is_persisted { (base_meta_bits & !0xFFFFu32) | 0xFFFFu32 } else { base_meta_bits };
                    patch_meta.push(PatchLocalLightMeta {
                        analytic_idx: a_idx,
                        clip_idx: clip_idx_0,
                        src_slot_and_meta: meta_src | (((sub as u32) & 7) << 18) | (2u32 << 21),
                        owner_key52: pl.owner_key52,
                        owner_key53: pl.owner_key53,
                        scale_bits: scale.to_bits(),
                        aux0_bits: hw.to_bits(),
                        aux1_bits: hh.to_bits(),
                    });
                }
            }
            1 => {
                let scale = ((w58 * r_raw * r_raw) / (std::f32::consts::PI * r_proxy * r_proxy)) * pre_exposure;
                let rad = pl.color_intensity.map(|v| (v * scale).clamp(0.0, 1.0e9));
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
                let a_idx = lights.len() as u32;
                lights.push(l);
                lights_ex.push(lx);
                hashes.push(make_hash(0));
                let meta_src = if *is_persisted { (base_meta_bits & !0xFFFFu32) | 0xFFFFu32 } else { base_meta_bits };
                patch_meta.push(PatchLocalLightMeta {
                    analytic_idx: a_idx,
                    clip_idx: clip_idx_0,
                    src_slot_and_meta: meta_src | (1u32 << 21),
                    owner_key52: pl.owner_key52,
                    owner_key53: pl.owner_key53,
                    scale_bits: scale.to_bits(),
                    aux0_bits: pl.emitter_shift.to_bits(),
                    aux1_bits: r_proxy.to_bits(),
                });
            }
            2 if has_rt_shadow && pl.shadow_hi > r_proxy * 1.5 && pl.shadow_hi > 0.05 => {
                // RT-shadowed GTA VI capsule/tube light (`07c93bfb77fecebb.compute.hlsl:1926-2084`):
                // emit N flux-conserving spheres along `pl.dir` over `[-0.5 * L, +0.5 * L]`
                // so RT-shadowed fluorescent/tube fixtures cast true elongated 360-degree soft shadows.
                // Non-RT-shadowed capsules (`!has_rt_shadow`, e.g. `sh_idx == 0x1FF` under-cabinet tube)
                // fall through to a single sphere and evaluate exact `d45b2b89:@003778..@003B84`
                // closest-point segment irradiance in `DarnerPolymorphicLight::CalcSample`!
                let len = pl.shadow_hi.clamp(0.05, 8.0);
                let r_seg = r_proxy.clamp(0.02, 0.35);
                let segs = ((len / (2.0 * r_seg)).ceil() as usize).clamp(2, 4);
                let scale = ((w58 * r_raw * r_raw) / (std::f32::consts::PI * r_seg * r_seg * segs as f32)) * pre_exposure;
                let rad = pl.color_intensity.map(|v| (v * scale).clamp(0.0, 1.0e9));
                for k in 0..segs {
                    let t = (((k as f32 + 0.5) / segs as f32) - 0.5) * len;
                    let c = [
                        pos_rel[0] + pl.dir[0] * t,
                        pos_rel[1] + pl.dir[1] * t,
                        pos_rel[2] + pl.dir[2] * t,
                    ];
                    let (mut l, mut lx) = make_sphere_light(c, r_seg, rad, None);
                    attach_clip_index(&mut l, &mut lx, clip_idx_plus_one, pl.dir);
                    let a_idx = lights.len() as u32;
                    lights.push(l);
                    lights_ex.push(lx);
                    hashes.push(make_hash(k as u32));
                    let meta_src = if *is_persisted { (base_meta_bits & !0xFFFFu32) | 0xFFFFu32 } else { base_meta_bits };
                    patch_meta.push(PatchLocalLightMeta {
                        analytic_idx: a_idx,
                        clip_idx: clip_idx_0,
                        src_slot_and_meta: meta_src | (((k as u32) & 7) << 18) | (((segs as u32) & 7) << 21) | (1u32 << 25),
                        owner_key52: pl.owner_key52,
                        owner_key53: pl.owner_key53,
                        scale_bits: scale.to_bits(),
                        aux0_bits: t.to_bits(),
                        aux1_bits: r_seg.to_bits(),
                    });
                }
            }
            0 | 2 | 3 => {
                let scale = ((w58 * r_raw * r_raw) / (std::f32::consts::PI * r_proxy * r_proxy)) * pre_exposure;
                let rad = pl.color_intensity.map(|v| (v * scale).clamp(0.0, 1.0e9));
                let (mut l, mut lx) = make_sphere_light(pos_rel, r_proxy, rad, None);
                attach_clip_index(&mut l, &mut lx, clip_idx_plus_one, pl.dir);
                let a_idx = lights.len() as u32;
                lights.push(l);
                lights_ex.push(lx);
                hashes.push(make_hash(0));
                let meta_src = if *is_persisted { (base_meta_bits & !0xFFFFu32) | 0xFFFFu32 } else { base_meta_bits };
                patch_meta.push(PatchLocalLightMeta {
                    analytic_idx: a_idx,
                    clip_idx: clip_idx_0,
                    src_slot_and_meta: meta_src | (1u32 << 21),
                    owner_key52: pl.owner_key52,
                    owner_key53: pl.owner_key53,
                    scale_bits: scale.to_bits(),
                    aux0_bits: 0.0f32.to_bits(),
                    aux1_bits: r_proxy.to_bits(),
                });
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
            let rad = ll.color_intensity.map(|v| (v * scale).clamp(0.0, 1.0e9));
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
            let mut clip_planes = [[0.0f32; 4]; 12];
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
                dir_fade: [ll.dir[0], ll.dir[1], ll.dir[2], 0.0],
                gobo_proj_uv: [0.0; 4],
                gobo_meta: [0; 4],
                motion_meta: [0.0; 4],
                area_meta: [0; 4],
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
        if !dist2.is_finite() || dist2 > 350.0 * 350.0 || dist2 < 1e-6 {
            continue;
        }
        if pl.kind == 1 && pl.emitter_shift > 1e-4 {
            pos_rel[0] += pl.dir[0] * pl.emitter_shift;
            pos_rel[1] += pl.dir[1] * pl.emitter_shift;
            pos_rel[2] += pl.dir[2] * pl.emitter_shift;
        }
        let w58 = if pl.w58.is_finite() && pl.w58 > 0.0 { pl.w58 } else { 1.0 };
        let has_rt_shadow = (pl.flags_r18 & (1 << 28)) != 0;
        let r_default = if pl.radius.is_finite() {
            pl.radius.clamp(0.015, 0.85)
        } else {
            0.035
        };
        let r_raw = if pl.raw_radius.is_finite() && pl.raw_radius > 1e-4 { pl.raw_radius } else { r_default };
        let raster_z_near = if pl.raster_shadow_idx != 0x1FF {
            snap.shadow_table
                .get(usize::from(pl.raster_shadow_idx))
                .map_or(0.0, |e| e.z_near)
        } else {
            0.0
        };
        let r_proxy = if !has_rt_shadow && pl.kind == 2 {
            let max_col = pl.color_intensity[0]
                .max(pl.color_intensity[1])
                .max(pl.color_intensity[2])
                .max(0.0);
            let r_min_no_clamp =
                ((max_col * w58 * r_raw * r_raw * pre_exposure) / (std::f32::consts::PI * 40_000.0)).sqrt();
            if r_min_no_clamp.is_finite() {
                r_min_no_clamp.clamp(0.015, 0.035)
            } else {
                0.015
            }
        } else if !has_rt_shadow && pl.kind != 3 {
            let max_col = pl.color_intensity[0]
                .max(pl.color_intensity[1])
                .max(pl.color_intensity[2])
                .max(0.0);
            let r_min_no_clamp =
                ((max_col * w58 * r_raw * r_raw * pre_exposure) / (std::f32::consts::PI * 40_000.0)).sqrt();
            let min_safe = if r_min_no_clamp.is_finite() { r_min_no_clamp.clamp(0.035, 0.05) } else { 0.035 };
            let hs_soft = if pl.hs_lo.is_finite() && pl.hs_lo > 0.0 { pl.hs_lo * 0.35 } else { 0.0 };
            let mut r_soft = r_default.max(hs_soft).clamp(0.05, 0.25);
            if raster_z_near > 1e-4 && raster_z_near < 0.06 {
                r_soft = r_soft.min((raster_z_near * 0.90).max(min_safe));
            }
            r_soft
        } else {
            r_default
        };
        let luma_i = 0.2126 * pl.color_intensity[0] + 0.7152 * pl.color_intensity[1] + 0.0722 * pl.color_intensity[2];
        let dist_atten = 1.0 / (dist2 + 0.5);
        match pl.kind {
            3 if pl.hs_lo > 0.01 && pl.hs_hi > 0.01 => {
                // Rect area light -> exact pair of unmodified `kTriangle` emitters (`L = I * w58 / PI`).
                let hw = pl.hs_lo.clamp(0.01, 50.0);
                let hh = pl.hs_hi.clamp(0.01, 50.0);
                let scale = (w58 / std::f32::consts::PI) * pre_exposure;
                let rad = pl.color_intensity.map(|v| (v * scale).clamp(0.0, 1.0e9));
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
                let rad = pl.color_intensity.map(|v| (v * scale).clamp(0.0, 1.0e9));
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
                let rad = pl.color_intensity.map(|v| (v * scale).clamp(0.0, 1.0e9));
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

pub(super) fn write_null_tex3d_srv_fmt(device: &ID3D12Device, fmt: DXGI_FORMAT, at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: fmt,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE3D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture3D: D3D12_TEX3D_SRV { MostDetailedMip: 0, MipLevels: 1, ResourceMinLODClamp: 0.0 },
        },
    };
    // SAFETY: valid device and heap slot.
    unsafe { device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&desc), at) };
}

pub(super) fn write_null_tex3d_srv(device: &ID3D12Device, at: D3D12_CPU_DESCRIPTOR_HANDLE) {
    write_null_tex3d_srv_fmt(device, DXGI_FORMAT_R16G16B16A16_FLOAT, at);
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
    super::byteviews::srv(device, res, &desc, 4, at);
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

/// Arch 2A entry point called from `draw.rs` on the first Stage-3 `TL_PS_PBR_MATERIAL_*`
/// deferred opaque lighting draw of the frame. Writes path-traced opaque HDR + albedo-free
/// luminance directly into `inputs.primary_color` (which the caller must bracket in
/// `ACCESS_UNORDERED_ACCESS`) so GTA VI Stages 4-9 run 100% natively!
/// Cached live DLSS `MV.Scale` observed at `dlss.rs` (typically `[-render_w, -render_h]`),
/// stored as packed `(x_bits | (y_bits << 32))`, `u64::MAX` when not yet observed.
static CACHED_TITLE_MVEC_SCALE: AtomicU64 = AtomicU64::new(u64::MAX);

/// Records GTA VI's live UV-to-pixel motion vector scale from `dlss.rs` so Arch 2A Stage 3
/// (`run_stage3_opaque`) writes exact pixel-space `u_MotionVectors` for `LightsBaker::UpdateEnd`
/// and `V2GlassTransPrefilterMipCS` instead of clobbering them with `[1.0, 1.0]`!
pub(crate) fn note_title_mvec_scale(scale: [f32; 2]) {
    if scale[0].is_finite()
        && scale[1].is_finite()
        && scale[0].abs() >= 1e-4
        && scale[1].abs() >= 1e-4
    {
        let packed = u64::from(scale[0].to_bits()) | (u64::from(scale[1].to_bits()) << 32);
        CACHED_TITLE_MVEC_SCALE.store(packed, Ordering::Relaxed);
    }
}

pub(crate) fn cached_title_mvec_scale() -> Option<[f32; 2]> {
    let packed = CACHED_TITLE_MVEC_SCALE.load(Ordering::Relaxed);
    if packed == u64::MAX {
        return None;
    }
    let sx = f32::from_bits(packed as u32);
    let sy = f32::from_bits((packed >> 32) as u32);
    (sx.is_finite() && sy.is_finite() && sx.abs() >= 1e-4 && sy.abs() >= 1e-4).then_some([sx, sy])
}

/// Runs Arch 2A Stage-3 opaque path tracing mid-frame (before sky/water/glass/tonemapping).
/// Returns `true` when Stage 3 executed and populated `primary_color` (`u_NativeHdrSync`).
pub(crate) fn run_stage3_opaque(list: &HostList, inputs: Stage3OpaqueInputs) -> bool {
    if !super::arch2a_enabled()
        || !super::is_enabled()
        || super::freeze::is_frozen()
    {
        return false;
    }
    let render = inputs.render;
    let depth_title = inputs.depth_title;
    let pcol = inputs.primary_color.clone();
    let pdep = inputs.primary_depth.clone();
    // Only pass `primary_motion` (setting bit 21 in `Bridge::ExportSurface`) once the real
    // pixel-space `mvec_scale` (`[-render_w, -render_h]`) has been observed from `dlss.rs`; on
    // Frame 0 before the first DLSS dispatch, pass `None` so `BuildLayers`'s exact analytic
    // pixel-space `ComputeMotionVector` is preserved instead of overwritten by `t_RageMotion * 1.0`!
    let (stage3_mvec_scale, stage3_pmot) = if let Some(s) = cached_title_mvec_scale() {
        (s, inputs.primary_motion.clone())
    } else {
        ([-(render[0] as f32), -(render[1] as f32)], None)
    };
    let jitter_px = [
        -0.5 * render[0] as f32 * inputs.view.jitter[0],
        0.5 * render[1] as f32 * inputs.view.jitter[1],
    ];
    run_frame_inner(
        list,
        render,
        jitter_px,
        stage3_mvec_scale,
        depth_title,
        &pcol,
        &pdep,
        stage3_pmot.as_ref(),
        0.0,
        Some(inputs),
    )
    .is_some()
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
    run_frame_inner(
        list,
        render,
        jitter,
        mvec_scale,
        depth_title,
        primary_color,
        primary_depth,
        Some(primary_motion),
        pre_exposure_param,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
fn run_frame_inner(
    list: &HostList,
    render: [u32; 2],
    jitter: [f32; 2],
    mvec_scale: [f32; 2],
    depth_title: usize,
    primary_color: &ID3D12Resource,
    primary_depth: &ID3D12Resource,
    primary_motion_opt: Option<&ID3D12Resource>,
    pre_exposure_param: f32,
    stage3_inputs: Option<Stage3OpaqueInputs>,
) -> Option<FrameOutput> {
    let is_stage3 = stage3_inputs.is_some();
    let stage3_frame_sig = stage3_inputs.as_ref().map_or(0, |s| s.frame_sig);
    let mode = super::mode();
    if mode == Mode::Off {
        return None;
    }

    let device = list.device();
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
                glass_frame_index: 0,
                prev_view: None,
                prev_cam_data: None,
                prev_rr_view: None,
                prev_finalize_view: None,
                prev_finalize_eye: [0.0; 3],
                prev_camera_pos: [0.0; 3],
                prev_delta_cam: [0.0; 3],
                sharc_origin: None,
                sharc_ref_pre_exp: 0.0,
                avg_lum_warmup_frames: 0,
                cut_warmup_frames: 0,
                last_probe_frame: 0,
                last_config_gen: super::config_generation(),
                last_mode: mode,
                last_restir_mode: super::restir_mode(),
                ref_accum_count: 0,
                ref_accum_prev_pre_exp: 0.0,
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
                water_refl_prev_view: None,
                water_refl_prev_eye: [0.0; 3],
                water_refl_hist_ping: false,
                water_refl_hist_valid: false,
                water_refl_prev_pre_exp: 1.0,
                water_refl_last_frame: u64::MAX,
                water_hit_t_written_frame: u64::MAX,
                prev_post_stage9_valid: false,
                prev_post_stage9_pre_exp: 0.0,
                last_water_sun_ctx: None,
                glass_ring_view_heap_ptr: 0,
                glass_ring_base_slots: [0; RING_SLOTS],
                glass_ring_static_init: [false; RING_SLOTS],
                glass_refl_prev_view: None,
                glass_refl_prev_eye: [0.0; 3],
                glass_refl_hist_ping: false,
                glass_refl_hist_valid: false,
                glass_refl_hist_age: 0,
                glass_refl_prev_pre_exp: 1.0,
                glass_refl_last_frame: u64::MAX,
                glass_hit_t_written_frame: u64::MAX,
                glass_trans_ring_view_heap_ptr: 0,
                glass_trans_ring_base: 0,
                glass_trans_ring_idx: 0,
                glass_trans_hist_ping: false,
                glass_trans_hist_valid: false,
                glass_trans_hist_age: 0,
                glass_trans_prev_pre_exp: 1.0,
                water_seabed_hist_ping: false,
                water_seabed_hist_valid: false,
                water_seabed_prev_pre_exp: 1.0,
                finalize_ring_view_heap_ptr: 0,
                finalize_ring_base_slots: [0; RING_SLOTS],
                finalize_ring_per_res_gen: [0; RING_SLOTS],
                stage3_carry: std::collections::VecDeque::with_capacity(4),
                ref_accum_is_stage3: true,
                cam_mlo_probe_ready: false,
                gbuf_slot_extra3: None,
                gbuf_slot_extra4: None,
                gbuf_slot_wetness: None,
                light_scratch: AnalyticLightScratch::default(),
                shader_stamp,
                pending_ipc_audit: None,
                pending_ipc_probe: None,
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
    let (view_heap_ptr, view_heap_val) = (list.views().seen_heap().as_raw() as usize, super::bridge::V2Heap::new(list.views()));
    let view_heap = &view_heap_val;
    let s3_direct_lights = stage3_inputs
        .as_ref()
        .map(|s| (s.s3_light_recs.clone(), s.s3_light_cols.clone(), s.s3_shadow_tbl.clone()));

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
        gbuf_stencil,
        gbuf_interior_mask,
        gbuf_bent_cones,
        water_surface,
        glass_layer,
        glass_trans,
    ) = if let Some(s3) = stage3_inputs {
        let tlas = super::bridge::tlas::latest_top_level()?;
        let snap = frame_inputs::latest_snapshot();
        (
            s3.view,
            tlas,
            snap,
            jitter,
            mvec_scale,
            pre_exposure_param,
            s3.primary_color,
            s3.primary_depth,
            primary_motion_opt.cloned(),
            s3.gbuf0,
            s3.gbuf1,
            s3.gbuf2,
            s3.gbuf_extra3,
            s3.gbuf_extra4,
            s3.gbuf_wetness,
            s3.gbuf_stencil,
            s3.gbuf_interior_mask,
            s3.gbuf_bent_cones,
            None,
            None,
            None,
        )
    } else if let Some(frz) = frozen {
        (
            frz.view,
            frz.tlas,
            frz.snap,
            frz.jitter,
            [0.0f32, 0.0f32],
            frz.pre_exposure_param,
            frz.primary_color,
            frz.primary_depth,
            Some(frz.zero_motion),
            frz.gbuf0,
            frz.gbuf1,
            frz.gbuf2,
            frz.gbuf_extra3,
            frz.gbuf_extra4,
            frz.gbuf_wetness,
            None,
            None,
            None,
            frz.water_surface,
            frz.glass_layer,
            frz.glass_trans,
        )
    } else {
        let view = rr::lookup_view(render, jitter, depth_title)?;
        let tlas = super::bridge::tlas::latest_top_level()?;
        let snap = frame_inputs::latest_snapshot();
        let gbuf_bound = rr::gbuffer::latest(depth_title);
        let resolve_title_tex = |res_ptr: usize| -> Option<ID3D12Resource> {
            if res_ptr == 0 {
                return None;
            }
            // Route every G-buffer target through `crate::dlss::input_resource` (matching Stock
            // `dlss/rr.rs::prepared_texture`) so Xbox format-aliased placed transient targets
            // (`crate::texture::alias`) and `NON_PIXEL_SHADER_RESOURCE` layout synchronization
            // (`crate::list::uses`) always run before RTXPT v2 samples `t20..t26, t38`!
            super::bridge::lookup_tex(res_ptr as u64).map(|t| t.resource.clone())
        };
        let resolve_gbuf_slot = |slot: usize| -> Option<ID3D12Resource> {
            let bound = gbuf_bound.as_ref()?;
            resolve_title_tex(rr::gbuffer::slot_resource(bound, slot))
        };
        let gbuf0 = resolve_gbuf_slot(0);
        let gbuf1 = resolve_gbuf_slot(1);
        let gbuf2 = resolve_gbuf_slot(2);
        // Self-verifying lockstep matcher for Extra3 (+0x0FA0), Extra4 (+0x13C0), and GBuffer5
        // wetness (+0x0DA0): only bind an `OMSetRenderTargets` MRT slot `3..6` directly after
        // positively matching its live title resource pointer against the verified `*scene` SRV
        // descriptor, preventing any slot-order guesswork while guaranteeing `depth_title` lockstep
        // if GTA VI ping-pongs G-buffer sets across frames.
        if let Some(ref bound) = gbuf_bound {
            static DIAG_GBUF_FRAMES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let diag_n = DIAG_GBUF_FRAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if diag_n < 4 {
                let s3 = rr::gbuffer::slot_resource(bound, 3);
                let s4 = rr::gbuffer::slot_resource(bound, 4);
                let s5 = rr::gbuffer::slot_resource(bound, 5);
                tracing::info!(
                    diag_frame = diag_n,
                    depth_title = format_args!("{depth_title:#x}"),
                    slot3 = format_args!("{s3:#x}"),
                    slot4 = format_args!("{s4:#x}"),
                    slot5 = format_args!("{s5:#x}"),
                    snap_e3 = format_args!("{:#x}", snap.gbuf_extra3),
                    snap_e4 = format_args!("{:#x}", snap.gbuf_extra4),
                    snap_w5 = format_args!("{:#x}", snap.gbuf_wetness),
                    e4_aliased = false,
                    "RTXPT v2 G-buffer MRT3/4/5 vs *scene lockstep diagnostic"
                );
            }
            for slot in 3..6 {
                let res_ptr = rr::gbuffer::slot_resource(bound, slot);
                if res_ptr == 0 {
                    continue;
                }
                if engine.gbuf_slot_extra3.is_none() && res_ptr == snap.gbuf_extra3 {
                    engine.gbuf_slot_extra3 = Some(slot);
                    tracing::info!(slot, "RTXPT v2 verified G-buffer MRT slot for Extra3 (+0x0FA0)");
                }
                if engine.gbuf_slot_extra4.is_none() && res_ptr == snap.gbuf_extra4 {
                    engine.gbuf_slot_extra4 = Some(slot);
                    tracing::info!(slot, "RTXPT v2 verified G-buffer MRT slot for Extra4 (+0x13C0)");
                }
                if engine.gbuf_slot_wetness.is_none() && res_ptr == snap.gbuf_wetness {
                    engine.gbuf_slot_wetness = Some(slot);
                    tracing::info!(slot, "RTXPT v2 verified G-buffer MRT slot for GBuffer5 wetness (+0x0DA0)");
                }
            }
        }
        let gbuf_extra3 = engine
            .gbuf_slot_extra3
            .and_then(resolve_gbuf_slot)
            .or_else(|| resolve_title_tex(snap.gbuf_extra3));
        let gbuf_extra4 = engine
            .gbuf_slot_extra4
            .and_then(resolve_gbuf_slot)
            .or_else(|| resolve_title_tex(snap.gbuf_extra4));
        let gbuf_wetness = engine
            .gbuf_slot_wetness
            .and_then(resolve_gbuf_slot)
            .or_else(|| resolve_title_tex(snap.gbuf_wetness));
        let gbuf_stencil = resolve_title_tex(snap.gbuf_stencil);
        let gbuf_interior_mask = resolve_title_tex(snap.gbuf_interior_mask);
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
            primary_motion_opt.cloned(),
            gbuf0,
            gbuf1,
            gbuf2,
            gbuf_extra3,
            gbuf_extra4,
            gbuf_wetness,
            gbuf_stencil,
            gbuf_interior_mask,
            None,
            water_surface,
            glass_layer,
            glass_trans,
        )
    };
    let primary_color = &primary_color_res;
    let primary_depth = &primary_depth_res;
    let primary_motion = primary_motion_res.as_ref();

    // Extract unbaked forward glass smudges (`DLSS.TransparencyLayer` + `DLSS.TransparencyLayerMvecs`)
    // before binding RTXPT's descriptor heap (Arch 1 only; under Arch 2A this runs at `finalize_rr_guides`
    // after Stages 4-9 finish so GTA VI's real `primary_motion` and glass layers are ready!).
    let mv_mul_init = [
        if mvec_scale[0] == 0.0 { 1.0 } else { mvec_scale[0] },
        if mvec_scale[1] == 0.0 { 1.0 } else { mvec_scale[1] },
    ];
    let glass_pixel_scale = [1.0 / render[0].max(1) as f32, 1.0 / render[1].max(1) as f32];
    let pre_reset_view = engine.last_config_gen != super::config_generation() || engine.last_mode != mode;
    let mut smudge_held: Vec<ID3D12Resource> = Vec::new();
    let glass_smudge = if !is_stage3
        && let Some(pmot) = primary_motion
    {
        let out = rr::glass_smudge::record(
            list,
            render,
            primary_depth,
            pmot,
            &view,
            if pre_reset_view { None } else { engine.prev_rr_view.as_ref() },
            glass_pixel_scale,
            mv_mul_init,
            &mut smudge_held,
            6,
        );
        engine.prev_rr_view = Some(view);
        out
    } else {
        rr::glass_smudge::Prepared { transparency_layer: None, transparency_mvecs: None }
    };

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
            { view_heap.release(engine.ring_base_slots[0], total_ring_descs);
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

    // Live DXIL shader hot-reload: poll `reload.stamp` every 5 frames when control IPC is active
    // (or every 30 frames interactively) and hot-swap RTXPT + RTXDI pipelines without restarting GTA VI!
    let mut hot_reloaded = false;
    let reload_poll_interval = if super::live_suite::is_control_active() { 5 } else { 30 };
    if frame_idx > 0 && frame_idx.is_multiple_of(reload_poll_interval) {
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
                    let reload_n = super::bump_hot_reload_count();
                    hot_reloaded = true;
                    tracing::info!(
                        reload_n,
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
    let restir = if mode == Mode::Reference {
        super::RestirMode::Off
    } else {
        super::restir_mode()
    };
    let (cur_view, mut cam_data, eye_world) = build_view_and_camera(&view, render);
    // BUG-13: Pass live retail GTA VI secondary-bounce RTGI direct-sun & emissive scales
    // (`75aa1158:0034cc..003bc4`: `s48[+0x710] * (s61[+0xB4]/s61[+0x54]) * 0.81`) to `V2ClosestHit`
    // (`pathVertexIndex >= 2`) via unused `PathTracerCameraData._padding1/_padding2` (primary vertex 1
    // in `V2RayGen` stays 1.00x untouched!).
    cam_data._padding1 = if snap.has_rt_sun_bounce_scale {
        snap.rt_sun_bounce_scale
    } else {
        1.0
    };
    cam_data._padding2 = if snap.has_rt_emissive_scale {
        snap.rt_emissive_scale
    } else {
        1.0
    };
    frame_inputs::note_frame_eye(super::bridge::presented_frame() + 1, eye_world);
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

    // Detect abrupt cutscene/interior camera teleports (e.g. exterior motel sign -> indoor kitchen
    // where GTA VI does NOT assert `desc[0x198]` DLSS reset!) and cleanly flush NEE-AT feedback,
    // SHaRC, glass/water histories, and NGX DLSS-RR (`Reset = 1`) on that exact frame so stale
    // exterior sunlight weights never explode into rainbow fireflies in a dark interior!
    // Trigger strictly on true geometric camera teleports (never on initial boot exposure ramps).
    let (cam_cut, cam_jump_m, pre_exp_ratio) = if !is_frozen && engine.prev_view.is_some() {
        let dx = eye_world[0] - engine.prev_camera_pos[0];
        let dy = eye_world[1] - engine.prev_camera_pos[1];
        let dz = eye_world[2] - engine.prev_camera_pos[2];
        let d2 = dx * dx + dy * dy + dz * dz;
        let dir_dot = engine.prev_cam_data.map_or(1.0f32, |pc| {
            cam_data.direction_w[0] * pc.direction_w[0]
                + cam_data.direction_w[1] * pc.direction_w[1]
                + cam_data.direction_w[2] * pc.direction_w[2]
        });
        let exp_ratio = if engine.prev_output_pre_exp > 1e-6 && pre_exp > 1e-6 {
            (pre_exp / engine.prev_output_pre_exp).max(engine.prev_output_pre_exp / pre_exp)
        } else {
            1.0
        };
        // BUG-51: Raise `cam_cut` distance threshold from `d2 > 9.0` (3 m) to `d2 > 100.0` (10 m)
        // so high-speed driving hitches never falsely flush DLSS-RR / SHaRC / `prev_finalize_view`!
        let is_cut = !d2.is_finite()
            || d2 > 100.0
            || (d2 > 4.0 && dir_dot < 0.25);
        (is_cut, if d2.is_finite() { d2.sqrt() } else { 999.0 }, exp_ratio)
    } else {
        (false, 0.0, 1.0)
    };
    if cam_cut {
        super::request_dlss_reset();
        engine.cut_warmup_frames = 1;
    } else if engine.cut_warmup_frames > 0 && !is_frozen {
        engine.cut_warmup_frames -= 1;
    }

    let cur_gen = super::config_generation();
    let switched_live = engine.last_config_gen != cur_gen;
    let reset_history = switched_live
        || hot_reloaded
        || cam_cut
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
        engine.prev_output_pre_exp = 0.0;
        engine.prev_view = None;
        engine.prev_cam_data = None;
        engine.prev_finalize_view = None;
        engine.glass_trans_hist_valid = false;
        engine.glass_trans_hist_age = 0;
        engine.water_seabed_hist_valid = false;
        engine.glass_refl_hist_valid = false;
        engine.glass_refl_hist_age = 0;
        engine.glass_refl_prev_view = None;
        engine.glass_refl_last_frame = u64::MAX;
        engine.glass_hit_t_written_frame = u64::MAX;
        engine.water_refl_hist_valid = false;
        engine.water_refl_prev_view = None;
        engine.water_refl_last_frame = u64::MAX;
        engine.water_hit_t_written_frame = u64::MAX;
        engine.prev_post_stage9_valid = false;
        engine.prev_post_stage9_pre_exp = 0.0;
        engine.last_water_sun_ctx = None;
        engine.lights_baker.reset_history();
        tracing::info!(
            mode = ?mode,
            restir = ?restir,
            switched_live,
            cam_cut,
            cam_jump_m = format_args!("{cam_jump_m:.2}"),
            pre_exp_ratio = format_args!("{pre_exp_ratio:.2}"),
            needs_resize,
            "RTXPT v2 temporal history reset (NEE-AT + ReSTIR DI/GI/PT + SHaRC + Reference)"
        );
    }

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
    let prev_delta_cam = if had_prev_view { engine.prev_delta_cam } else { [0.0; 3] };
    engine.prev_view = Some(cur_view);
    engine.prev_cam_data = Some(cam_data);
    engine.prev_camera_pos = eye_world;
    engine.prev_delta_cam = delta_cam;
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
    if mode != Mode::Reference {
        engine.ref_accum_count = 0;
    } else {
        let pos_d2 = (eye_world[0] - engine.ref_prev_cam_pos[0]).powi(2)
            + (eye_world[1] - engine.ref_prev_cam_pos[1]).powi(2)
            + (eye_world[2] - engine.ref_prev_cam_pos[2]).powi(2);
        let dir_dot = cam_data.direction_w[0] * engine.ref_prev_cam_dir[0]
            + cam_data.direction_w[1] * engine.ref_prev_cam_dir[1]
            + cam_data.direction_w[2] * engine.ref_prev_cam_dir[2];
        // Allow subtle idle character camera sway (< 5 cm / < 1.8 deg) without resetting accumulation,
        // but ALWAYS reset if switching between Arch 1 (`!is_stage3`) and Arch 2A (`is_stage3`) (BUG-21)!
        if engine.ref_accum_count == 0
            || engine.ref_accum_is_stage3 != is_stage3
            || pos_d2 > 0.0025
            || dir_dot < 0.9995
        {
            if engine.ref_accum_count > 0 {
                tracing::info!(
                    prev_accum = engine.ref_accum_count,
                    prev_stage3 = engine.ref_accum_is_stage3,
                    cur_stage3 = is_stage3,
                    pos_d = pos_d2.sqrt(),
                    dir_dot,
                    "RTXPT v2 Reference accumulation reset (camera or path changed)"
                );
            }
            engine.ref_accum_count = 0;
            engine.ref_accum_is_stage3 = is_stage3;
            engine.ref_prev_cam_pos = eye_world;
            engine.ref_prev_cam_dir = cam_data.direction_w;
        }
    }

    // Run official upstream EnvMapImportanceSamplingBaker + LightsBaker::UpdateBegin
    // (100% GPU-native Frame-N local light builder, unified across ALL 6 modes including ReSTIR DI/GI & ReSTIR PT!).
    let (light_clips_off, lod_clips_count, light_clips_count) = {
        build_sun_and_lod_lights_into(&mut engine.light_scratch, &snap, eye_world, pre_exp, cloud_base);
        let (off, lod_cnt) = engine.persistent.write_light_clips(ring, &engine.light_scratch.lod_clips);
        let total_clips = super::lights_baker::GPU_LOCAL_SLOTS + lod_cnt;
        engine.light_scratch.last_light_clips_count = total_clips;
        (off, lod_cnt, total_clips)
    };
    // Bind GTA VI's live shader-visible descriptor heap ONCE for the entire RTXPT v2 pass graph
    // (`EnvMapIS`, `LightsBaker`, `OMMBake`, `BuildLayers`, `SHaRC`, `Fill`, `RTXDI`, `SkyHandoff`, `SyncHdr`),
    // eliminating 3-4 `SetDescriptorHeaps` WFI GPU stalls per frame!
    // SAFETY: `list.list` is open and `view_heap.heap` stays alive through execution.
    unsafe {
        list.raw().SetDescriptorHeaps(&[Some(view_heap.raw().clone())]);
    }
    let int_sky_tint = if snap.has_interior_sky_tint {
        snap.interior_sky_tint
    } else {
        [1.0, 1.0, 1.0]
    };
    let sky_near_scale = if snap.has_sky_s48 { snap.sky_near_scale } else { 1.0 };
    let sky_fade_dist = if snap.has_sky_s48 { snap.sky_fade_dist } else { 0.0 };
    let sky_global_scale = if snap.has_sky_s48 && snap.sky_global_scale > 0.0 {
        snap.sky_global_scale
    } else {
        1.0
    };
    let s48_rep_scale = if sky_fade_dist > 1e-3 {
        0.5 * (sky_near_scale + 1.0) * sky_global_scale
    } else {
        sky_global_scale
    };
    // Initialize `LightsBaker`'s descriptor slice AND this ring's static/null descriptors FIRST
    // (BEFORE writing live Frame-N SRVs `t0..t10`, `t49..t64`, `local_live_srv_slot`, and BEFORE
    // `V2ScanEmissiveGeomsCS` / `OMMBake`!), eliminating both Frame-0 heap-slot-0 clobber AND
    // Frames 0..3 NULL-TLAS / NULL-routing wipeout!
    engine.lights_baker.ensure_heap_slice(device, view_heap, view_heap_ptr);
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
        // t30: cloud params + sun/ped-cone + up to 128 distant LOD lights at this ring slot's 8192B offset (512 x float4)
        write_struct_srv(
            device,
            &engine.persistent.cloud_params_buf,
            (ring as u64) * 8192,
            512,
            16,
            slot_cpu(OFF_SRV + 30),
        );
        // Null defaults for UAV tables
        for i in 0..super::root_sig::UAV_OUT_COUNT {
            write_null_uav_tex2d(device, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(OFF_UAV_OUT + i));
        }
        write_null_uav_tex2d(device, DXGI_FORMAT_R32_FLOAT, slot_cpu(OFF_UAV_LIGHT_FB + 0));
        write_null_uav_tex2d(device, DXGI_FORMAT_R32_UINT, slot_cpu(OFF_UAV_LIGHT_FB + 1));
        write_null_uav_tex2d(device, DXGI_FORMAT_R32_FLOAT, slot_cpu(OFF_UAV_LIGHT_FB_NULL + 0));
        write_null_uav_tex2d(device, DXGI_FORMAT_R32_UINT, slot_cpu(OFF_UAV_LIGHT_FB_NULL + 1));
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
        write_null_uav_tex2d(device, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(OFF_UAV_PROBE + 5));
        write_null_uav_tex2d(device, DXGI_FORMAT_R32_FLOAT, slot_cpu(OFF_UAV_PROBE + 6));
        for i in 0..super::root_sig::UAV_RR_GUIDES_COUNT {
            write_null_uav_tex2d(device, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(OFF_UAV_RR_GUIDES + i));
        }
        write_null_uav_tex2d(device, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(super::root_sig::OFF_UAV_DEBUG_OUT));
        // SHaRC persistent bindless UAVs
        write_struct_uav(device, &engine.persistent.sharc_hash_entries, SHARC_CAPACITY, 8, slot_cpu(OFF_SHARC_BINDLESS + 0));
        write_struct_uav(device, &engine.persistent.sharc_accumulation, SHARC_CAPACITY, 16, slot_cpu(OFF_SHARC_BINDLESS + 1));
        write_struct_uav(device, &engine.persistent.sharc_resolved, SHARC_CAPACITY, 16, slot_cpu(OFF_SHARC_BINDLESS + 2));
        for i in 0..MAT_TABLES_COUNT {
            if i == 8 || i == 10 || i == 11 || i == 18 {
                write_null_tex2d_srv(device, slot_cpu(OFF_MAT_TABLES + i));
            } else if i == 12 {
                write_null_tex3d_srv_fmt(device, DXGI_FORMAT_R16_FLOAT, slot_cpu(OFF_MAT_TABLES + i));
            } else if i == 13 || i == 14 {
                write_null_tex3d_srv(device, slot_cpu(OFF_MAT_TABLES + i));
            } else if i == 9 {
                let null_u2 = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32G32_UINT,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
                    },
                };
                // SAFETY: valid device and descriptor heap slot.
                unsafe { device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&null_u2), slot_cpu(OFF_MAT_TABLES + i)) };
            } else if i == 16 {
                write_struct_srv(
                    device,
                    &engine.lights_baker.emissive_geom_hash,
                    0,
                    super::lights_baker::EMISSIVE_HASH_SIZE,
                    16,
                    slot_cpu(OFF_MAT_TABLES + 16),
                );
            } else if i == 17 {
                write_struct_srv(
                    device,
                    &engine.lights_baker.compact_refl_lights,
                    0,
                    super::lights_baker::COMPACT_REFL_LIGHTS_ELEMS,
                    16,
                    slot_cpu(OFF_MAT_TABLES + 17),
                );
            } else {
                write_null_raw_srv(device, slot_cpu(OFF_MAT_TABLES + i));
            }
        }
        engine.ring_static_init[ring] = true;
    }

    // Prefer same-list Stage-3 `*scene[60]`/`*scene[63]`/`*scene[0]` direct Graphics-queue light
    // buffers when present (zero copy, zero cross-thread race, zero eye skew!); fall back to
    // submit-ordered `2561af95` live snapshots otherwise.
    let (s3_lr_opt, s3_lc_opt, s3_st_opt) = s3_direct_lights.unwrap_or((None, None, None));
    let using_s3_direct_lights = s3_lr_opt.is_some() && s3_lc_opt.is_some();
    let eff_live_recs = if using_s3_direct_lights { s3_lr_opt.as_ref() } else { snap.live_light_recs.as_ref() };
    let eff_live_cols = if using_s3_direct_lights { s3_lc_opt.as_ref() } else { snap.live_light_cols.as_ref() };
    let eff_shadow_tbl = s3_st_opt.as_ref().or(snap.live_shadow_tbl.as_ref());

    // Write all live Frame-N SRVs (`t0..t10`, `t49..t64`, and `V2BuildLocalLights` live light
    // SRVs) BEFORE `LightsBaker::update_begin` so `V2ScanEmissiveGeomsCS` and `V2BuildLocalLightsCS`
    // read valid Frame-N descriptors on every frame including Frame 0!
    {
        write_tlas_srv(device, tlas.tlas_gpu, slot_cpu(OFF_SRV));
        tlas.keep_on(list);
        if let Some(ref routing) = snap.routing {
            write_raw_srv(device, &routing.resource, routing.offset, routing.size, slot_cpu(OFF_SRV + 1));
            list.keep(&routing.resource);
        } else {
            write_null_raw_srv(device, slot_cpu(OFF_SRV + 1));
        }
        if let Some(ref inst_buf) = tlas.instance_descs {
            write_raw_srv(device, &inst_buf.resource, inst_buf.offset, inst_buf.size, slot_cpu(OFF_SRV + 2));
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
        // BUG-39/40: Bind live Frame-N `t_EntityTintTable` (`t39`) and `t_TintRowTable` (`t40`)
        // BEFORE `LightsBaker::update_begin` so `V2ScanEmissiveGeomsCS` can look up `emSlot` into
        // `t_EntityEmissive` (`t54`) on the very first frame and stays submit-order synced!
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
        if let Some(far_gpu) = super::bridge::tlas::latest_far_top_level_gpu() {
            write_tlas_srv(device, far_gpu, slot_cpu(OFF_MAT_TABLES + 7));
        } else {
            write_tlas_srv(device, tlas.tlas_gpu, slot_cpu(OFF_MAT_TABLES + 7));
        }
        if let Some(ref inv_pe) = snap.inv_pre_exposure {
            write_raw_srv(device, &inv_pe.resource, inv_pe.offset, inv_pe.size, slot_cpu(OFF_MAT_TABLES + 15));
            list.keep(&inv_pe.resource);
        } else {
            write_null_raw_srv(device, slot_cpu(OFF_MAT_TABLES + 15));
        }
        {
            let lp_base = engine.lights_baker.local_live_srv_slot(ring);
            if let (Some(lr), Some(lc)) = (eff_live_recs, eff_live_cols) {
                write_raw_srv(device, &lr.resource, lr.offset, lr.size, view_heap.cpu(lp_base));
                write_raw_srv(device, &lc.resource, lc.offset, lc.size, view_heap.cpu(lp_base + 1));
                list.keep(&lr.resource);
                list.keep(&lc.resource);
            } else {
                write_null_raw_srv(device, view_heap.cpu(lp_base));
                write_null_raw_srv(device, view_heap.cpu(lp_base + 1));
            }
            if let Some(lst) = eff_shadow_tbl {
                write_raw_srv(device, &lst.resource, lst.offset, lst.size, view_heap.cpu(lp_base + 2));
                list.keep(&lst.resource);
            } else {
                write_null_raw_srv(device, view_heap.cpu(lp_base + 2));
            }
        }
    }
    if !is_frozen && list.list_name() != 0 {
        let seen_cpu_start = view_heap.cpu(0).ptr;
        let seen_inc = view_heap.cpu(1).ptr - seen_cpu_start;
        frame_inputs::register_submit_patch(
            list.list_name(),
            frame_inputs::SubmitPatchTarget {
                device: device.clone(),
                seen_cpu_start,
                seen_inc,
                base_slot,
                srv_off: super::root_sig::OFF_SRV,
                mat_tables_off: super::root_sig::OFF_MAT_TABLES,
                patch_shadow_cards: true,
                patch_inv_pre_exp: true,
                local_srv_base: Some(engine.lights_baker.local_live_srv_slot(ring)),
                patch_live_lights: !using_s3_direct_lights,
                fallback_cube: engine.persistent.fallback_cube.clone(),
                omm_patches: Vec::new(),
            },
        );
    }

    // BEFORE `LightsBaker::update_begin` so `V2ScanEmissiveGeomsCS` sees Frame-N sidecar `emissiveSrv`!
    let _ = engine.persistent.sync_material_sidecar(list, u64::from(frame_idx));
    let mat_strides = snap.stage2_mat_tables.packed_strides();
    let em_word = mat_strides[2] & 0xFFFF;
    let emissive_extract_args = super::lights_baker::EmissiveExtractArgs {
        scene_srv_base_slot: base_slot + OFF_SRV,
        scene_mat_base_slot: base_slot + OFF_MAT_TABLES,
        inst_count: tlas.instance_count,
        pre_exp,
        em_stride: em_word & 0x3FFF,
        em_shift_bytes: ((em_word >> 14) & 3) * 4,
        has_entity_emissive: snap.stage2_mat_tables.entity_emissive.is_some(),
        view_heap_limit: view_heap.count(),
    };
    {
        let sky_cube = snap.sky_cube.as_ref().unwrap_or(&engine.persistent.fallback_cube);
        super::bridge::cardzone_own(list, "layer: RTXPT v2 EnvMapIS");
        let env_updated = engine.lights_baker.update_env_map(
            list,
            device,
            view_heap,
            view_heap_ptr,
            sky_cube,
            u64::from(frame_idx),
        );
        {
            super::bridge::cardzone_own(list, "layer: RTXPT v2 LightsBakerBegin");
            let lb_env_params = LightsBakerEnvMapParams {
                transform: sky_xform,
                inv_transform: sky_xform,
                color_multiplier: [sky_scale, sky_scale, sky_scale],
                enabled: sky_enabled,
            };
            let frozen_live_lights = if is_frozen {
                snap.live_light_recs
                    .as_ref()
                    .zip(snap.live_light_cols.as_ref())
                    .map(|(lr, lc)| (lr, lc, snap.live_shadow_tbl.as_ref()))
            } else {
                None
            };
            let live_eye_delta = if using_s3_direct_lights {
                [0.0; 3]
            } else {
                compute_live_eye_delta(snap.live_light_compute_eye, eye_world)
            };
            let gpu_local_args = super::lights_baker::GpuLocalLightArgs {
                has_live_recs: eff_live_recs.is_some() && eff_live_cols.is_some(),
                has_shadow_tbl: eff_shadow_tbl.is_some(),
                cam_is_moving: engine.light_scratch.cam_is_moving,
                pre_exp,
                eye_world,
                live_eye_delta,
            };
            // In ReSTIR PT mode, run `LightsBaker::update_begin` with `NeeMode::Uniform` so
            // `V2BuildLocalLightsCS` populates Frame-N GPU `lights_buf`/`lights_ex_buf`/
            // `light_clips_gpu`/`remap_c2p`/`remap_p2c`/`compact_refl_lights` (`t66`) for ReSTIR PT
            // & forward glass/water without running NEE-AT screen-space feedback passes.
            let lb_nee_mode = if restir.use_pt() { super::NeeMode::Uniform } else { nee_mode };
            if let Err(e) = engine.lights_baker.update_begin(
                list,
                device,
                view_heap,
                view_heap_ptr,
                render,
                &cur_view.mat_world_to_clip,
                lb_env_params,
                s48_rep_scale,
                env_updated,
                lb_nee_mode,
                engine.light_scratch.sun_light,
                &engine.light_scratch.lod_lights,
                &engine.light_scratch.lod_lights_ex,
                &engine.light_scratch.lod_hashes,
                gpu_local_args,
                &engine.persistent.light_clips_buf,
                light_clips_off,
                lod_clips_count,
                &engine.persistent.light_clips_gpu,
                frozen_live_lights,
                Some(emissive_extract_args),
                u64::from(frame_idx),
            ) {
                tracing::error!(error = %e, "RTXPT v2 LightsBaker::update_begin failed");
                return None;
            }
            // Transition LightsBaker buffers to SRV now when `LightsBakerEnd` won't run before
            // the first consumer (`NeeMode::Uniform`, `Mode::Reference`, or `ReSTIR PT`).
            if lb_nee_mode != super::NeeMode::NeeAt {
                engine.lights_baker.transition_for_path_tracer(list);
            } else {
                engine.lights_baker.ensure_emissive_hash_srv(list);
            }
        }
    }
    let light_count = engine.lights_baker.total_light_count();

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
    let stencil_tex_ref = gbuf_stencil.as_ref().or(Some(primary_depth));
    let stencil_srv_fmt = stencil_tex_ref.and_then(|t| {
        // SAFETY: live depth/stencil texture resource.
        let raw_fmt = unsafe { t.GetDesc().Format };
        match raw_fmt {
            DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_X32_TYPELESS_G8X24_UINT => {
                Some((DXGI_FORMAT_X32_TYPELESS_G8X24_UINT, 1u32))
            }
            DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT | DXGI_FORMAT_X24_TYPELESS_G8_UINT => {
                Some((DXGI_FORMAT_X24_TYPELESS_G8_UINT, 1u32))
            }
            _ => None,
        }
    });
    let has_stencil_srv = stencil_srv_fmt.is_some();
    let has_interior_mask_srv = gbuf_interior_mask.is_some();
    static ONCE_INT_MASK_DIAG: std::sync::Once = std::sync::Once::new();
    if is_stage3 || has_stencil_srv || has_interior_mask_srv {
        ONCE_INT_MASK_DIAG.call_once(|| {
            // SAFETY: live texture descriptions.
            let st_raw = stencil_tex_ref.map(|t| unsafe { t.GetDesc().Format.0 });
            let im_raw = gbuf_interior_mask.as_ref().map(|t| unsafe { t.GetDesc().Format.0 });
            tracing::info!(
                has_stencil_srv,
                has_interior_mask_srv,
                st_raw = ?st_raw,
                im_raw = ?im_raw,
                int_sky_tint = ?int_sky_tint,
                sky_near_scale,
                sky_fade_dist,
                sky_global_scale,
                "RTXPT v2 live interior stencil/mask & sky modifier bindings"
            );
        });
    }
    let cloud_params_raw: [f32; 36] = if cloud_active {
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
            ped_extra_half_ang, pre_exp, inv_pre_exp, sky_near_scale,
            int_sky_tint[0], int_sky_tint[1], int_sky_tint[2], sky_global_scale,
            sky_fade_dist, if has_stencil_srv { 1.0 } else { 0.0 }, if has_interior_mask_srv { 1.0 } else { 0.0 }, 0.0,
        ]
    } else {
        [
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
            1.0, 0.0, 0.0, 1.0,
            sun_dir_4[0], sun_dir_4[1], sun_dir_4[2], sun_dir_4[3],
            sun_irrad_4[0], sun_irrad_4[1], sun_irrad_4[2], sun_irrad_4[3],
            ped_extra_half_ang, pre_exp, inv_pre_exp, sky_near_scale,
            int_sky_tint[0], int_sky_tint[1], int_sky_tint[2], sky_global_scale,
            sky_fade_dist, if has_stencil_srv { 1.0 } else { 0.0 }, if has_interior_mask_srv { 1.0 } else { 0.0 }, 0.0,
        ]
    };
    pack_distant_opaque_cloud_params(
        &mut engine.light_scratch.distant_cloud_params,
        &mut engine.light_scratch.distant_cands,
        &cloud_params_raw,
        &snap,
        eye_world,
        pre_exp,
    );
    let albedo_free_s0 = if snap.has_albedo_free_ref_scale {
        snap.albedo_free_ref_scale
    } else {
        0.18
    };
    let pom_params = if snap.has_pom_depth_scale {
        [snap.pom_depth_scale, 1.0, albedo_free_s0, f32::from(u8::from(snap.has_albedo_free_ref_scale))]
    } else {
        [0.0, 0.0, albedo_free_s0, f32::from(u8::from(snap.has_albedo_free_ref_scale))]
    };
    let mat_tuning = if snap.has_mat_tuning {
        [
            snap.mat_tuning_retro_rough,
            snap.mat_tuning_retro_intensity,
            snap.mat_tuning_irid_fade,
            1.0,
        ]
    } else {
        [0.15, 1.0, 0.05, 0.0]
    };
    let bent_cone_params = if snap.has_bent_cone_spec_strength && snap.has_bent_cone_spec_curve {
        [
            snap.bent_cone_spec_strength,
            snap.bent_cone_spec_curve[0],
            snap.bent_cone_spec_curve[1],
            snap.bent_cone_spec_curve[2],
        ]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    };
    let bent_cone_diff_params = if snap.has_bent_cone_diff_params {
        snap.bent_cone_diff_params
    } else {
        [0.0, 0.0, 1.0, 1.0]
    };
    let cloth_tuning = if snap.has_cloth_tuning {
        [snap.cloth_base_rough, snap.cloth_sheen_desat, 1.0, 0.0]
    } else {
        [0.88, 0.5, 0.0, 0.0]
    };
    let glint_meta = [
        f32::from(u8::from(snap.glint_profiles.is_some())),
        f32::from(u8::from(snap.has_glint_scale && snap.has_glint_fade)),
        snap.retro_normal_tilt,
        0.0,
    ];
    let prism_diff_0 = if snap.has_prism_diff_2c0 {
        snap.prism_diff_0
    } else {
        [0.12, 1.0, 0.25, 0.25]
    };
    let prism_diff_1 = if snap.has_prism_diff_300 && snap.has_prism_diff_2c0 {
        snap.prism_diff_1
    } else {
        [0.0, 0.0, 0.0, 0.0]
    };
    let skin_wet_params = if snap.has_skin_wet_15c0 {
        snap.skin_wet_params
    } else {
        [0.05, 1.0, 1.0, snap.skin_wet_params[3]]
    };
    let (cloud_params_off, _cloud_params_count) = engine
        .persistent
        .write_cloud_params(
            ring,
            &engine.light_scratch.distant_cloud_params,
            snap.glint_profiles.as_deref(),
            snap.glint_tuning_0,
            snap.glint_tuning_1,
            glint_meta,
            prism_diff_0,
            prism_diff_1,
            skin_wet_params,
            cloth_tuning,
            bent_cone_diff_params,
            bent_cone_params,
            pom_params,
            mat_tuning,
        );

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
        padding0: engine.lights_baker.last_env_qt_scale().to_bits(),
    };
    cb.light_control.analytic_light_offset = engine.lights_baker.analytic_light_offset();
    cb.light_control.analytic_light_count = engine.lights_baker.analytic_light_count();
    let live_exp = if snap.title_exp_linear > 1e-6 { snap.title_exp_linear } else { 0.05 };
    let eff_post_exp = (live_exp * inv_pre_exp).clamp(0.02, 20.0);
    let gray_luma = (0.18 / eff_post_exp).clamp(0.05, 50.0);
    // Exact upstream `Sample::FireflyFilterThreshold(uiThreshold, preExposedGrayLuminance)`
    // (`RTXPT-v2/Rtxpt/Sample.cpp:2202-2208`: `ui * gray * (1e3 / sqrt(0.18))`).
    // Scaling strictly by live `gray_luma` (with NO unconditional outdoor-sun floor indoors!)
    // keeps bright outdoor sunlight (`gray_luma ~ 3.5 -> ff ~ 2060` vs sun `~312`) and sunlit
    // indoor curtains (`PathTracerNEE` scales `fireflyFilterK` by sample PDF) 100% intact while
    // eliminating 3,000-15,000 cd/m^2 1-px indoor sky/sun fireflies & 10-frame SHaRC voxel bloat!
    const FF_GRAY_SCALE: f32 = 2357.0227; // 1000.0 / sqrt(0.18)
    let preset_cfg = super::active_preset_config(mode);
    let ff_ui_scale = match preset_cfg.sub_sampling {
        SubSamplingMode::Off => 0.25,
        SubSamplingMode::ThreeQuarters => 0.20,
        SubSamplingMode::Half | SubSamplingMode::Quarter => 0.15,
    };
    let mut ff_thresh = (ff_ui_scale * gray_luma * FF_GRAY_SCALE).clamp(40.0, 4000.0);
    let mut sharc_ff_thresh = (0.12 * gray_luma * FF_GRAY_SCALE).clamp(25.0, 2500.0);
    // BUG-21(a): In bright daytime interiors (e.g. `ch1-sarc0010`, `pre_exp` 5.5x higher while
    // `gray_luma` drops 37x to 0.11), `sharc_ff_thresh` collapsed to 31.2 (`192x` below
    // `sun_pre_exp = 1,966`), amputating 89-98% of sunlit doorway bounce in SHaRC/NEE-AT while
    // ReSTIR-PT & Reference stayed unclamped (`+29.6 luma` divergence!). Apply a modest bounded
    // sun-aware floor (`<= 450/600`, 40x below BUG-07's 19,330 explosion, 0 at night!).
    let sun_pre_exp = sun_irrad_4[0].max(sun_irrad_4[1]).max(sun_irrad_4[2]) * cloud_base;
    if !cam_cut && sun_pre_exp > 10.0 && matches!(preset_cfg.sub_sampling, SubSamplingMode::Off) {
        ff_thresh = ff_thresh.max((0.25 * sun_pre_exp).min(600.0));
        sharc_ff_thresh = sharc_ff_thresh.max((0.18 * sun_pre_exp).min(450.0));
    }
    // On the exact camera-cut teleport frame (where DLSS-RR resets and NEE-AT local feedback is
    // empty while GTA VI's auto-exposure still reflects the previous scene), tightly clamp 1/pdf
    // un-denoised spikes so dark interiors never flash rainbow confetti on frame 0 of the cut!
    if cam_cut {
        ff_thresh = ff_thresh.min(4.0);
        sharc_ff_thresh = sharc_ff_thresh.min(4.0);
    }
    // BUG-55: Always dispatch `rtxpt_sharc_train_rgs` at its exact compiled 4x4 subsampling stride
    // so 100% of screen tiles are trained in ALL presets (previously Balanced=7 / UltraPerf=8 vs
    // compiled 6x6 left 26.5%-43.75% of the screen permanently untrained by SHaRC!), giving 2.25x
    // faster cold-room SHaRC convergence on room entry.
    let _ = preset_cfg.sharc_downscale;
    let sharc_downscale = 4u32;
    let sharc_w = render[0].div_ceil(sharc_downscale).max(1);
    let sharc_h = render[1].div_ceil(sharc_downscale).max(1);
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
    // BUG-55: Raise exposure-drift reset threshold from 16x -> 256x so walking from bright outdoor
    // sunlight into a dark interior room never wipes all 1,048,576 SHaRC voxels mid-entry!
    let sharc_exp_drift = !(engine.sharc_ref_pre_exp > 1e-8 && engine.sharc_ref_pre_exp.is_finite())
        || (pre_exp / engine.sharc_ref_pre_exp) > 256.0
        || (engine.sharc_ref_pre_exp / pre_exp) > 256.0;
    let sharc_reanchor = reset_history
        || sharc_exp_drift
        || engine.sharc_origin.is_none_or(|orig| {
            let dx = eye_world[0] - orig[0];
            let dy = eye_world[1] - orig[1];
            let dz = eye_world[2] - orig[2];
            !(dx * dx + dy * dy + dz * dz).is_finite() || (dx * dx + dy * dy + dz * dz) > 256.0 * 256.0
        });
    // Clear all 3 SHaRC spatial hash buffers on history reset / exposure drift / 256 m re-anchor
    // BEFORE binding `view_heap` (since `ambient::clear_buffer_to_zero` swaps descriptor heaps)
    // so corrupted voxels from prior Stock/RTXPT exposure never bleed across live switches.
    if sharc_reanchor {
        let _ = super::bridge::clear_buffer_to_zero(
            list,
            &engine.persistent.sharc_hash_entries,
            u64::from(SHARC_CAPACITY) * 8,
        );
        let _ = super::bridge::clear_buffer_to_zero(
            list,
            &engine.persistent.sharc_accumulation,
            u64::from(SHARC_CAPACITY) * 16,
        );
        let _ = super::bridge::clear_buffer_to_zero(
            list,
            &engine.persistent.sharc_resolved,
            u64::from(SHARC_CAPACITY) * 16,
        );
        // SAFETY: restore the main shader-visible view heap after `ambient::clear_buffer_to_zero`.
        unsafe {
            list.raw().SetDescriptorHeaps(&[Some(view_heap.raw().clone())]);
        }
    }
    let sharc_origin = if sharc_reanchor {
        let orig = [eye_world[0].floor(), eye_world[1].floor(), eye_world[2].floor()];
        engine.sharc_origin = Some(orig);
        engine.sharc_ref_pre_exp = pre_exp;
        orig
    } else {
        engine.sharc_origin.unwrap_or([0.0; 3])
    };
    let sharc_to_cache = (engine.sharc_ref_pre_exp / pre_exp).clamp(1.0 / 256.0, 256.0);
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
            downscale_factor: sharc_downscale as i32,
            // Balanced SHaRC spatial resolution (`64.0`, 1.8x finer than `pass74`'s `35.0` to keep
            // 15 cm porch overhangs sealed while delivering high Bounce-2 voxel cache hit rates).
            scene_scale: 64.0,
            min_roughness_override: 0.4,
            terminate_threshold: preset_cfg.sharc_terminate_threshold,
            accumulation_frame_num: if sharc_reanchor {
                1
            } else if engine.light_scratch.moving_lights_active {
                4
            } else {
                10
            },
            stale_frame_num: if sharc_reanchor {
                1
            } else if engine.light_scratch.moving_lights_active {
                12
            } else {
                64
            },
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
        // BUG-16: Under Arch 2A (`is_stage3`), forward glass is traced separately in Stage 7
        // (`V2GlassReflCS`), so Stage 3 opaque path tracing needs only Layer 0 (`active_denoising_layer_count = 1`).
        // Keeping `active_denoising_layer_count = 3` let Layer-1 delta split poison smooth chrome
        // `u_RRNormalsAndRoughness.w` to `0.63-0.70`, wiping `u_SpecularHitT` & `SpecMV`!
        active_denoising_layer_count: if is_stage3 {
            1
        } else {
            preset_cfg.active_denoising_layers.min(DENOISING_LAYER_COUNT)
        },
        max_denoising_layer_vertex_depth: 3,
        // BUG-38: Enable upstream NVIDIA PSR strictly for flat mirror-sharp `matId == 10`
        // (`DARNER_BSDF_CLASS_HAZE`, `dot(N, faceN) > 0.99`) bathroom/vanity mirrors WITH
        // `active_denoising_layer_count = 1` (Layer 0 reuses itself -> ZERO Layer-1 chrome splits,
        // zero `BUG-16` risk, while DLSS-RR denoises the reflected bathroom room butter-smooth!).
        allow_primary_surface_replacement: u32::from(preset_cfg.allow_psr),
        nee_type: nee_mode as u32,
        // BUG-38: Give `Mode::Reference` 16 WRS candidates / 2 full shadow rays over ~9k indoor
        // lights (eliminates `1e-3` indoor WRS PDF spikes & grainy walls on `ch1-sarc0010` and
        // smooths 64-spp moving characters on `bridge-water`!).
        nee_candidate_samples: if mode == Mode::Reference { 16 } else { preset_cfg.nee_candidate_samples },
        nee_full_samples: if mode == Mode::Reference { 2 } else { preset_cfg.nee_full_samples },
        ..Default::default()
    };
    let cb_gpu = engine.persistent.write_sample_cb(ring, &cb);
    let mut sharc_cb = cb;
    // Train SHaRC with 5/3 bounces on Full/Balanced (4/2 on UltraPerf/Perf) so Bounce-1/2
    // voxels accumulate warm multi-bounce GI cleanly without burning 2.3 ms on deep diffuse tails.
    let is_light_sharc = matches!(
        preset_cfg.preset,
        super::Preset::UltraPerformance | super::Preset::Performance
    );
    sharc_cb.pt_consts.bounce_count = if is_light_sharc { 4 } else { 5 };
    sharc_cb.pt_consts.diffuse_bounce_count = if is_light_sharc { 2 } else { 3 };
    sharc_cb.pt_consts.nee_candidate_samples = if is_light_sharc { 3 } else { 4 };
    sharc_cb.pt_consts.nee_full_samples = 1;
    sharc_cb.pt_consts.tex_lod_bias = 1.0;
    sharc_cb.pt_consts.firefly_filter_threshold = sharc_ff_thresh;
    let sharc_cb_gpu = engine.persistent.write_sharc_sample_cb(ring, &sharc_cb);

    // 3. Populate per-resolution & per-frame descriptors in this ring's persistent slice
    //    (static/null initialization already ran BEFORE `LightsBaker::update_begin` above!).
    let cur_per_res_gen = engine.per_res_gen ^ engine.lights_baker.per_res_gen().rotate_left(17);
    if engine.ring_per_res_gen[ring] != cur_per_res_gen {
        if let Some((local_buf, local_elems)) = engine.lights_baker.local_sampling_buf() {
            write_typed_srv(device, local_buf, 0, local_elems, DXGI_FORMAT_R32_UINT, slot_cpu(OFF_SRV + 17));
        } else {
            write_null_raw_srv(device, slot_cpu(OFF_SRV + 17));
        }
        write_tex2d_srv(device, &fr.water_hit_t, DXGI_FORMAT_R16_FLOAT, slot_cpu(OFF_SRV + 34));
        write_tex2d_uav(device, &fr.output_color, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(OFF_UAV_OUT + 0));
        write_tex2d_uav(device, &fr.spec_hit_inst, DXGI_FORMAT_R16_UINT, slot_cpu(OFF_UAV_OUT + 3));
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
        write_tex2d_uav(device, &fr.rr_spec_motion_vectors, DXGI_FORMAT_R32G32_FLOAT, slot_cpu(OFF_UAV_RR_GUIDES + 3));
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

    // `sync_material_sidecar` and all dynamic `t0..t10`/`t49..t64`/`lp_base` SRVs already ran
    // before `LightsBaker::update_begin` above.
    let _ = cloud_params_off;

    let inst_offset_count = tlas.instance_offsets.map_or(0, |(_, len)| (len / 4) as u32);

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
    bind_gbuf(24, primary_motion, false);
    bind_gbuf(25, gbuf_extra3.as_ref(), false);
    bind_gbuf(26, gbuf_extra4.as_ref(), false);
    bind_gbuf(27, snap.title_exposure.as_ref(), false);
    bind_gbuf(29, snap.cloud_shadow.as_ref(), false);
    // Under Arch 2A Stage 3, `primary_color` is bound as UAV `u65` (`u_NativeHdrSync`) in
    // `ACCESS_UNORDERED_ACCESS`, so keep `t28` null to prevent a simultaneous SRV+UAV state hazard.
    bind_gbuf(28, if is_stage3 { None } else { Some(primary_color) }, false);
    bind_gbuf(31, water_surface.as_ref().map(|(t, _, _)| t), false);
    bind_gbuf(32, water_surface.as_ref().map(|(_, d, _)| d), false);
    write_struct_srv(
        device,
        &engine.persistent.light_clips_gpu,
        0,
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
    // t39..t40 (`t_EntityTintTable` / `t_TintRowTable`) are already bound before `LightsBaker::update_begin`
    // and submit-patched in `on_list_submit`; bind t41 (`t_RageSssProfiles`) here.
    if let Some(ref sss) = snap.sss_profiles {
        write_raw_srv(device, &sss.resource, sss.offset, sss.size, slot_cpu(OFF_SRV + 41));
        list.keep(&sss.resource);
    } else {
        write_null_raw_srv(device, slot_cpu(OFF_SRV + 41));
    }
    bind_gbuf(42, snap.aerial_trans_2d.as_ref(), false);
    // t57 (`OFF_MAT_TABLES + 8`): live half-res GTA VI water volumetric transmittance (`cad2edef5ecea3ba` `t426`).
    if let Some(ref wt) = snap.water_trans_2d {
        // SAFETY: live texture resource.
        let fmt = concrete_srv_format(unsafe { wt.GetDesc().Format });
        write_tex2d_srv(device, wt, fmt, slot_cpu(OFF_MAT_TABLES + 8));
        list.keep(wt);
    } else {
        write_null_tex2d_srv(device, slot_cpu(OFF_MAT_TABLES + 8));
    }
    // t58 (`OFF_MAT_TABLES + 9`): live GTA VI G-buffer stencil plane (`*scene + 0x06C0`, bit 3 = interior).
    if let (Some(st_tex), Some((st_fmt, plane_slice))) = (stencil_tex_ref, stencil_srv_fmt) {
        let sdesc = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: st_fmt,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MipLevels: 1,
                    PlaneSlice: plane_slice,
                    ..Default::default()
                },
            },
        };
        // SAFETY: live depth/stencil texture with valid stencil plane format.
        unsafe { device.CreateShaderResourceView(st_tex, Some(&sdesc), slot_cpu(OFF_MAT_TABLES + 9)) };
        list.keep(st_tex);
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
        unsafe { device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&null_u2), slot_cpu(OFF_MAT_TABLES + 9)) };
    }
    // t59 (`OFF_MAT_TABLES + 10`): live GTA VI interior mask texture (`*scene + 0x1400`, `d45b2b89:001278`).
    if let Some(ref im) = gbuf_interior_mask {
        // SAFETY: live texture resource.
        let fmt = concrete_srv_format(unsafe { im.GetDesc().Format });
        write_tex2d_srv(device, im, fmt, slot_cpu(OFF_MAT_TABLES + 10));
        list.keep(im);
    } else {
        write_null_tex2d_srv(device, slot_cpu(OFF_MAT_TABLES + 10));
    }
    // t60..t63 (`OFF_MAT_TABLES + 11..14`): live GTA VI Hair Dual-Scattering LUTs (`a944b2f7` / `e5a6ec76`):
    // LUT1 (2D 256x2 Fresnel/L_path), LUT3 (3D 256x32x8 DualScale), LUT4 (3D 32x32x32 LongM), LUT5 (3D 32x64x32 AzimN).
    if let Some(ref l1) = snap.hair_luts[0] {
        // SAFETY: live Texture2D resource captured from GTA VI scene table.
        let fmt = concrete_srv_format(unsafe { l1.GetDesc().Format });
        write_tex2d_srv(device, l1, fmt, slot_cpu(OFF_MAT_TABLES + 11));
        list.keep(l1);
    } else {
        write_null_tex2d_srv(device, slot_cpu(OFF_MAT_TABLES + 11));
    }
    for (lut_idx, mat_slot) in [(1usize, 12u32), (2usize, 13u32), (3usize, 14u32)] {
        if let Some(ref l3d) = snap.hair_luts[lut_idx] {
            // SAFETY: live Texture3D resource captured from GTA VI scene table.
            let fmt = concrete_srv_format(unsafe { l3d.GetDesc().Format });
            write_tex3d_srv(device, l3d, fmt, slot_cpu(OFF_MAT_TABLES + mat_slot));
            list.keep(l3d);
        } else if lut_idx == 1 {
            write_null_tex3d_srv_fmt(device, DXGI_FORMAT_R16_FLOAT, slot_cpu(OFF_MAT_TABLES + mat_slot));
        } else {
            write_null_tex3d_srv(device, slot_cpu(OFF_MAT_TABLES + mat_slot));
        }
    }

    // t67 (`OFF_MAT_TABLES + 18`): live GTA VI Screen-Space Bent Cones (`*scene + 0x10C0`, `fd6bee808eca9976`).
    if let Some(ref bc) = gbuf_bent_cones {
        // SAFETY: live Texture2D resource captured from GTA VI Stage 3 `*scene + 0x10C0`.
        let fmt = concrete_srv_format(unsafe { bc.GetDesc().Format });
        write_tex2d_srv(device, bc, fmt, slot_cpu(OFF_MAT_TABLES + 18));
        list.keep(bc);
    } else {
        write_null_tex2d_srv(device, slot_cpu(OFF_MAT_TABLES + 18));
    }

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
    let list4: ID3D12GraphicsCommandList4 = list.raw().cast().ok()?;
    let probe_px = super::probe_pixel();
    let use_gbuf = super::primary_source() == PrimarySource::GBuffer && gbuf0.is_some();
    let has_water = water_surface.is_some();
    // BUG-21: Match `record_glass_reflections` (`line 7282`): require a live water surface so indoor
    // MLO rooms without ocean water (like `ch1-sarc0010` bathroom) never intersect an imaginary sea plane!
    let has_analytic_ocean = has_water
        || (eye_world[2].is_finite()
            && eye_world[2] > 0.25
            && rr::water::latest_surface(6).is_some());
    let water_rough_bias = water_surface.as_ref().map_or(0.0f32, |(_, _, b)| *b);
    let pt_water_refl = has_water && super::skip_rage_rt_mode() != 0;
    const MAT_AUDIT_CAPTURE_FRAME: u32 = 12;
    let ipc_audit_req = if engine.pending_ipc_audit.is_none() {
        super::mat_audit::take_audit_capture_request()
    } else {
        None
    };
    if let Some(out_path) = ipc_audit_req.as_ref() {
        engine.pending_ipc_audit = Some((frame_idx, out_path.clone()));
    }
    let ipc_probe_req = if engine.pending_ipc_probe.is_none() && probe_px.is_some() {
        super::take_probe_out_path()
    } else {
        None
    };
    if let (Some(px), Some(out_path)) = (probe_px, ipc_probe_req.as_ref()) {
        engine.pending_ipc_probe = Some((frame_idx, px, out_path.clone()));
    }
    let mat_audit_capture_now =
        (super::mat_audit_enabled() && frame_idx == MAT_AUDIT_CAPTURE_FRAME) || ipc_audit_req.is_some();
    let mat_audit_heatmap = super::mat_audit_heatmap();
    let has_glass_layer = glass_layer.is_some();
    let has_glass_trans = glass_trans.is_some();
    let has_glass_smudge = glass_smudge.transparency_layer.is_some();
    let has_aerial_trans_2d = snap.aerial_trans_2d.is_some();
    let has_water_trans_2d = snap.water_trans_2d.is_some();
    let has_far_tlas = super::bridge::tlas::has_far_top_level();
    let zero_opaque_ready = frame_inputs::has_rtxpt_avg_lum();
    let engine_cam_mlo = crate::engine::rtxpt_hooks::cam_in_mlo_room();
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
        | (u32::from(has_analytic_ocean) << 11)
        | (u32::from(has_aerial_trans_2d) << 12)
        | (u32::from(has_far_tlas) << 13)
        | (u32::from(has_water_trans_2d) << 14)
        | (u32::from(zero_opaque_ready) << 15)
        | (u32::from(is_stage3) << 17)
        | (u32::from(primary_motion.is_some()) << 21)
        | (u32::from(engine_cam_mlo.is_some()) << 25)
        | (u32::from(engine_cam_mlo == Some(true)) << 26);
    if mat_audit_capture_now {
        // Zero the 32 KiB audit/probe buffer before tracing via upload copy (zero extra descriptors/stalls).
        // SAFETY: open list; `probe_gpu` and `probe_zero` live for the process.
        unsafe {
            super::bridge::emit_enhanced_from_legacy(list, &[transition(
                &engine.persistent.probe_gpu,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            list.raw().CopyBufferRegion(&engine.persistent.probe_gpu, 0, &engine.persistent.probe_zero, 0, PROBE_BYTES);
            super::bridge::emit_enhanced_from_legacy(list, &[transition(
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
            list.raw().SetComputeRootSignature(&engine.pipelines.global_rs);
            list.raw().SetComputeRootConstantBufferView(RP_SAMPLE_CBV, cb_gpu);
            list.raw().SetComputeRoot32BitConstants(RP_MINI_CONSTS, 16, rt_mini.as_ptr().cast(), 0);
            list.raw().SetComputeRootDescriptorTable(RP_SRV_TABLE, view_heap.gpu_handle(base_slot + OFF_SRV));
            list.raw().SetComputeRootDescriptorTable(RP_UAV_OUT, view_heap.gpu_handle(base_slot + OFF_UAV_OUT));
            list.raw().SetComputeRootDescriptorTable(RP_UAV_LIGHT_FB, view_heap.gpu_handle(base_slot + OFF_UAV_LIGHT_FB));
            list.raw().SetComputeRootDescriptorTable(RP_UAV_LAYERS, view_heap.gpu_handle(base_slot + OFF_UAV_LAYERS));
            list.raw().SetComputeRootDescriptorTable(RP_UAV_DEBUG, view_heap.gpu_handle(base_slot + OFF_UAV_DEBUG));
            list.raw().SetComputeRootDescriptorTable(RP_UAV_PROBE, view_heap.gpu_handle(base_slot + OFF_UAV_PROBE));
            list.raw().SetComputeRootDescriptorTable(RP_UAV_RR_GUIDES, view_heap.gpu_handle(base_slot + OFF_UAV_RR_GUIDES));
            list.raw().SetComputeRootDescriptorTable(
                super::root_sig::RP_UAV_DEBUG_OUT,
                view_heap.gpu_handle(base_slot + super::root_sig::OFF_UAV_DEBUG_OUT),
            );
            list.raw().SetComputeRootDescriptorTable(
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
        super::bridge::cardzone_own(list, "layer: RTXPT v2 OMMBake");
        // SAFETY: `shifts` is a live buffer; `view_heap.heap` is already bound on `list.list`.
        let shifts_gpu = unsafe { shifts.GetGPUVirtualAddress() };
        let (_omm_installed, omm_patches) = super::omm_baker::bake_pending(
            list,
            &list4,
            device,
            &engine.pipelines.shader_dir,
            view_heap.gpu_handle(base_slot + OFF_SRV + 1),
            shifts_gpu,
            view_heap.count(),
            u64::from(frame_idx),
        );
        if !omm_patches.is_empty() && list.list_name() != 0 {
            frame_inputs::append_submit_omm_patches(list.list_name(), omm_patches);
        }
    }

    bind_common();

    // 4a-1. Precompute frame-uniform camera sealed-MLO canopy bit (`u_ProbeBuffer[252]`) ONCE on
    // 1 GPU thread (~2 us), eliminating 20M+ per-pixel & per-bounce non-opaque BVH walks!
    super::bridge::cardzone_own(list, "layer: RTXPT v2 CamMloProbe");
    // SAFETY: open command list, `global_rs` + descriptors already bound via `bind_common()`.
    unsafe {
        list.raw().SetPipelineState(&engine.pipelines.cam_mlo_probe);
        list.raw().Dispatch(1, 1, 1);
        super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(&engine.persistent.probe_gpu)]);
    }
    engine.cam_mlo_probe_ready = true;

    if mode == Mode::Reference {
        // Run unbiased NEE-AT `LightsBaker::UpdateEnd` so indoor lamps & outdoor sun/sky are both
        // importance-sampled with exact unbiased MIS weights (prevents 99.99% sun-dominated variance).
        if nee_mode == super::NeeMode::NeeAt {
            super::bridge::cardzone_own(list, "layer: RTXPT v2 Reference LightsBakerEnd");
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
            let frame_ref_exp_ratio: f32 = if base_accum > 0 && engine.ref_accum_prev_pre_exp > 1e-6 {
                (pre_exp / engine.ref_accum_prev_pre_exp).clamp(0.1, 10.0)
            } else {
                1.0
            };
            super::bridge::cardzone_own(list, "layer: RTXPT v2 Reference Burst");
            for k in 0..burst_spp {
                let sample_idx = base_accum.saturating_add(k);
                let mut sample_mini = rt_mini;
                sample_mini[0] = sample_idx;
                if k > 0 {
                    bind_common();
                    // BUG-38: Keep NEE-AT temporal feedback writes on `k == 0` ONLY (1 spp/frame
                    // trains NEE-AT cleanly without overflowing FP16 `FeedbackTotalWeight` across
                    // 64 burst passes while `k = 1..63` still read the trained light table!).
                    // SAFETY: open list, live root signature and null UAV descriptors.
                    unsafe {
                        list.raw().SetComputeRootDescriptorTable(
                            RP_UAV_LIGHT_FB,
                            view_heap.gpu_handle(base_slot + OFF_UAV_LIGHT_FB_NULL),
                        );
                    }
                }
                // SAFETY: open list, live root signature and 16-dword mini constants.
                unsafe {
                    list.raw().SetComputeRoot32BitConstants(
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
                        super::bridge::emit_enhanced_from_legacy(list, &[
                            uav_barrier(&fr.output_color),
                            uav_barrier(&fr.depth),
                        ]);
                    } else {
                        super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(&fr.output_color)]);
                    }
                    let exp_ratio_k = if k == 0 { frame_ref_exp_ratio } else { 1.0f32 };
                    // BUG-34/37: Bit 31 marks the first burst pass (`k == 0`) of a new game frame so
                    // `V2RefAccum.hlsl` resets animated moving pixels ONCE per frame (accumulating a
                    // full smooth 64 spp across `k = 0..63` instead of resetting down to 1 spp!).
                    let acc_count_packed = (sample_idx & 0x7FFF_FFFF) | if k == 0 { 0x8000_0000u32 } else { 0u32 };
                    let acc_consts = [render[0], render[1], acc_count_packed, exp_ratio_k.to_bits()];
                    list.raw().SetComputeRootSignature(&engine.pipelines.ref_accum_rs);
                    list.raw().SetComputeRoot32BitConstants(0, 4, acc_consts.as_ptr().cast(), 0);
                    list.raw().SetComputeRootDescriptorTable(1, view_heap.gpu_handle(base_slot + OFF_REF_ACCUM_UAVS));
                    list.raw().SetPipelineState(&engine.pipelines.ref_accum);
                    list.raw().Dispatch(render[0].div_ceil(8), render[1].div_ceil(8), 1);
                    super::bridge::emit_enhanced_from_legacy(list, &[
                        uav_barrier(&fr.output_color),
                        uav_barrier(fr.ref_accum.as_ref().expect("ref_accum ensured in Reference mode")),
                    ]);
                }
            }
            // Apply either Stage-3 opaque output injection (Arch 2A) or Arch 1 sky/water handoff once
            // onto the converged burst buffer so Reference runs the exact same Arch 2A Stages 4-9 as NEE-AT!
            bind_common();
            // SAFETY: open list, live PSO, depth and output_color UAVs.
            unsafe {
                super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(&fr.depth)]);
                if is_stage3 {
                    let mut s3_mini = rt_mini;
                    s3_mini[0] = inv_pre_exp.to_bits();
                    s3_mini[10] |= 16u32; // Reference mode: skip DLSS-RR spec hitT trace
                    list.raw().SetPipelineState(&engine.pipelines.stage3_opaque_out);
                    list.raw().SetComputeRoot32BitConstants(RP_MINI_CONSTS, 16, s3_mini.as_ptr().cast(), 0);
                    list.raw().Dispatch(render[0].div_ceil(8), render[1].div_ceil(8), 1);
                    super::bridge::emit_enhanced_from_legacy(list, &[
                        uav_barrier(primary_color),
                        uav_barrier(&fr.output_color),
                    ]);
                } else {
                    list.raw().SetPipelineState(&engine.pipelines.sky_handoff);
                    list.raw().Dispatch(render[0].div_ceil(8), render[1].div_ceil(8), 1);
                    super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(&fr.output_color)]);
                }
            }
            engine.ref_accum_count = base_accum.saturating_add(burst_spp);
            engine.ref_accum_prev_pre_exp = pre_exp;
            tracing::info!(
                burst_spp,
                total_spp = engine.ref_accum_count,
                frame_idx,
                "RTXPT v2 Reference burst accumulation progress"
            );
        } else {
            super::bridge::cardzone_own(list, "layer: RTXPT v2 Reference");
            dispatch_rays(&list4, &engine.pipelines.reference, render[0], render[1]);
            // SAFETY: open list, live output/depth textures.
            unsafe {
                super::bridge::emit_enhanced_from_legacy(list, &[
                    uav_barrier(&fr.output_color),
                    uav_barrier(&fr.depth),
                ]);
                if !is_stage3 {
                    // Sky / ocean water / distant horizon beyond Near TLAS so Reference matches Ultra 1:1.
                    list.raw().SetPipelineState(&engine.pipelines.sky_handoff);
                    list.raw().Dispatch(render[0].div_ceil(8), render[1].div_ceil(8), 1);
                    super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(&fr.output_color)]);
                }
                // FP32 Welford multi-frame accumulation while camera is stationary (rescaled across exposure drift).
                let frame_ref_exp_ratio: f32 = if engine.ref_accum_count > 0 && engine.ref_accum_prev_pre_exp > 1e-6 {
                    (pre_exp / engine.ref_accum_prev_pre_exp).clamp(0.1, 10.0)
                } else {
                    1.0
                };
                let acc_consts = [render[0], render[1], engine.ref_accum_count, frame_ref_exp_ratio.to_bits()];
                list.raw().SetComputeRootSignature(&engine.pipelines.ref_accum_rs);
                list.raw().SetComputeRoot32BitConstants(0, 4, acc_consts.as_ptr().cast(), 0);
                list.raw().SetComputeRootDescriptorTable(1, view_heap.gpu_handle(base_slot + OFF_REF_ACCUM_UAVS));
                list.raw().SetPipelineState(&engine.pipelines.ref_accum);
                list.raw().Dispatch(render[0].div_ceil(8), render[1].div_ceil(8), 1);
                super::bridge::emit_enhanced_from_legacy(list, &[
                    uav_barrier(&fr.output_color),
                    uav_barrier(fr.ref_accum.as_ref().expect("ref_accum ensured in Reference mode")),
                ]);
            }
            if is_stage3 {
                bind_common();
                let mut s3_mini = rt_mini;
                s3_mini[0] = inv_pre_exp.to_bits();
                s3_mini[10] |= 16u32; // Reference mode: skip DLSS-RR spec hitT trace
                // SAFETY: open list, live stage3_opaque_out PSO and `primary_color` in UAV state.
                unsafe {
                    list.raw().SetPipelineState(&engine.pipelines.stage3_opaque_out);
                    list.raw().SetComputeRoot32BitConstants(RP_MINI_CONSTS, 16, s3_mini.as_ptr().cast(), 0);
                    list.raw().Dispatch(render[0].div_ceil(8), render[1].div_ceil(8), 1);
                    super::bridge::emit_enhanced_from_legacy(list, &[
                        uav_barrier(primary_color),
                        uav_barrier(&fr.output_color),
                    ]);
                }
            }
            engine.ref_accum_count = engine.ref_accum_count.saturating_add(1);
            engine.ref_accum_prev_pre_exp = pre_exp;
            if matches!(engine.ref_accum_count, 1 | 16 | 32 | 64 | 128) {
                tracing::info!(accum = engine.ref_accum_count, "RTXPT v2 Reference accumulation progress");
            }
        }
    } else {
        // 4a. DenoisingLayers Build (primary + PSR layers -> outputs `fr.depth` & `fr.motion_vectors`)
        super::bridge::cardzone_own(list, "layer: RTXPT v2 BuildLayers");
        dispatch_rays(&list4, &engine.pipelines.build_layers, render[0], render[1]);
        // SAFETY: open list, live layer buffers.
        unsafe {
            let mut b = vec![
                uav_barrier(&fr.denoising_layers_header),
                uav_barrier(&fr.denoising_layers_buffer),
                uav_barrier(&fr.stable_radiance),
                uav_barrier(&fr.depth),
                uav_barrier(&fr.motion_vectors),
                uav_barrier(&fr.specular_hitt),
                uav_barrier(&fr.throughput),
            ];
            if let Some(ref rtxdi) = engine.rtxdi
                && let Some((surf_buf, _)) = rtxdi.surface_data()
            {
                b.push(uav_barrier(surf_buf));
            }
            super::bridge::emit_enhanced_from_legacy(list, &b);
        }

        // 4b. Upstream NEE-AT `LightsBaker::UpdateEnd` (motion-reprojects previous feedback into
        //     8x8 tile local light caches `t_LightLocalSamplingBuffer` and clears reservoirs for `Fill`).
        //     Skipped when `ReSTIR PT` is active since `Fill` is skipped and PT uses `RtxdiPass` lights.
        if nee_mode == super::NeeMode::NeeAt && !restir.use_pt() {
            super::bridge::cardzone_own(list, "layer: RTXPT v2 LightsBakerEnd");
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

        // 4b-2. Official Upstream NVIDIA RTXDI Presampling (`V2RtxdiImportGpuLightsCS` + `V2RtxdiPdfMipCS`
        //       + `PresampleLights` + `PresampleEnvironmentMap`): imports 100% GPU-built Frame-N local + LOD
        //       lights directly from `LightsBaker` (`lights_buf`, `lights_ex_buf`, `remap_c2p`, `remap_p2c`)
        //       with zero CPU readback, unifying `ReSTIR DI/GI` and `ReSTIR PT` with `NEE-AT` & `Reference`!
        if mode != Mode::Reference
            && restir.any()
            && let Some(ref mut rtxdi) = engine.rtxdi
        {
            super::bridge::cardzone_own(list, "layer: RTXPT v2 RTXDI Begin");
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
            let baker_local_and_lod = super::lights_baker::GPU_LOCAL_LIGHT_COUNT
                + (engine.light_scratch.lod_lights.len() as u32);
            rtxdi.begin_frame(
                list,
                device,
                view_heap,
                view_heap_ptr,
                base_slot,
                cb_gpu,
                &rt_mini,
                render,
                frame_idx,
                snap.sky_cube.is_some(),
                ENV_IMP_MIPS,
                restir,
                &engine.lights_baker,
                baker_local_and_lod,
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
            super::bridge::cardzone_own(list, "layer: RTXPT v2 SHaRC Train");
            // SAFETY: open list, live SHaRC CB slice with preset bounce budget.
            unsafe {
                list.raw().SetComputeRootConstantBufferView(0, sharc_cb_gpu);
            }
            dispatch_rays(&list4, &engine.pipelines.sharc_train, sharc_w, sharc_h);
            // SAFETY: open list, restore primary CB and barrier live SHaRC buffers.
            unsafe {
                list.raw().SetComputeRootConstantBufferView(0, cb_gpu);
                super::bridge::emit_enhanced_from_legacy(list, &[
                    uav_barrier(&engine.persistent.sharc_hash_entries),
                    uav_barrier(&engine.persistent.sharc_accumulation),
                ]);
            }
            super::bridge::cardzone_own(list, "layer: RTXPT v2 SHaRC Resolve");
            // SAFETY: open list, live SHaRC buffers.
            unsafe {
                list.raw().SetPipelineState(&engine.pipelines.sharc_resolve);
                list.raw().Dispatch(SHARC_CAPACITY.div_ceil(256), 1, 1);
                super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(&engine.persistent.sharc_resolved)]);
            }

            // 4d. PathTracer Fill (1 spp full / ReSTIR DI+GI / SobolBlock 3/4, 1/2, 1/4 + NEE-AT + SHaRC GI)
            super::bridge::cardzone_own(list, "layer: RTXPT v2 Fill");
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
                super::bridge::emit_enhanced_from_legacy(list, &[
                    uav_barrier(&fr.denoising_layers_buffer),
                    uav_barrier(&fr.specular_hitt),
                ]);
            }
        }

        // 4d-2. Official Upstream NVIDIA RTXDI (`ReSTIR DI` + `ReSTIR GI` / `FusedDIGIFinal` / `ReSTIR PT Enhanced`)
        if restir.any()
            && let Some(ref rtxdi) = engine.rtxdi
        {
            super::bridge::cardzone_own(list, "layer: RTXPT v2 RTXDI");
            if restir.use_gi()
                && let (Some(sec_pn), Some(sec_rad)) = (rtxdi.secondary_pos_norm(), rtxdi.secondary_radiance())
            {
                // SAFETY: open list, live ReSTIR GI surface/radiance UAVs.
                unsafe {
                    super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(sec_pn), uav_barrier(sec_rad)]);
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

        // 4d. DenoiseSpecHitT (2-pass ping/pong, legacy Arch 1 only — Arch 2A traces 100% dense
        //     deterministic `u_SpecularHitT` directly in `V2Stage3OpaqueOut` and filters 5x5 with
        //     grazing NoV tolerance + normal check + sky majority vote in `V2FinalizeRrGuides`)
        let gx = render[0].div_ceil(8);
        let gy = render[1].div_ceil(8);
        if !is_stage3 {
            super::bridge::cardzone_own(list, "layer: RTXPT v2 DenoiseSpecHitT");
            let dgb_ping: [u32; 16] = [render[0], render[1], render[0], render[1], 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            let dgb_pong: [u32; 16] = [render[0], render[1], render[0], render[1], 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            // SAFETY: open list with global_rs and descriptor heap bound.
            unsafe {
                list.raw().SetPipelineState(&engine.pipelines.denoise_spechitt);
                list.raw().SetComputeRoot32BitConstants(RP_MINI_CONSTS, 16, dgb_ping.as_ptr().cast(), 0);
                list.raw().Dispatch(gx, gy, 1);
                super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(&fr.scratch_float1)]);
                list.raw().SetComputeRoot32BitConstants(RP_MINI_CONSTS, 16, dgb_pong.as_ptr().cast(), 0);
                list.raw().Dispatch(gx, gy, 1);
                super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(&fr.specular_hitt)]);
            }
        }

        super::bridge::cardzone_own(list, "layer: RTXPT v2 PrepareDLSSRRGuides");
        // SAFETY: open list with global_rs and descriptor heap bound.
        unsafe {
            list.raw().SetPipelineState(&engine.pipelines.prepare_rr_guides);
            list.raw().Dispatch(gx, gy, 1);
            super::bridge::emit_enhanced_from_legacy(list, &[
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
        super::bridge::cardzone_own(list, "layer: RTXPT v2 SkinSSS");
        // SAFETY: open list with global_rs and descriptor heap bound.
        unsafe {
            list.raw().SetComputeRoot32BitConstants(RP_MINI_CONSTS, 16, rt_mini.as_ptr().cast(), 0);
            list.raw().SetPipelineState(&engine.pipelines.skin_sss_prefilter);
            list.raw().Dispatch(gx, gy, 1);
            super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(&fr.stable_radiance)]);
            list.raw().SetPipelineState(&engine.pipelines.skin_sss_resolve);
            list.raw().Dispatch(gx, gy, 1);
            super::bridge::emit_enhanced_from_legacy(list, &[
                uav_barrier(&fr.output_color),
                uav_barrier(&fr.rr_sss_guide),
            ]);
        }

        if is_stage3 {
            // Arch 2A Stage 3: write path-traced opaque HDR + albedo-free luminance directly into
            // `primary_color` (`u_NativeHdrSync`, already bracketed in `ACCESS_UNORDERED_ACCESS`
            // by `draw.rs::handle_stage3_opaque`), leaving sky (`hwDepth == 0`) untouched so GTA VI
            // executes Stages 4-9 (4K clouds, aerial fog, water SSS/caustics, forward glass, alpha,
            // auto-exposure) 100% natively!
            super::bridge::cardzone_own(list, "layer: RTXPT v2 Stage3OpaqueOut");
            let mut s3_mini = rt_mini;
            s3_mini[0] = inv_pre_exp.to_bits();
            // SAFETY: open list with global_rs and descriptor heap bound; `primary_color` is in UAV state.
            unsafe {
                list.raw().SetPipelineState(&engine.pipelines.stage3_opaque_out);
                list.raw().SetComputeRoot32BitConstants(RP_MINI_CONSTS, 16, s3_mini.as_ptr().cast(), 0);
                list.raw().Dispatch(gx, gy, 1);
                super::bridge::emit_enhanced_from_legacy(list, &[
                    uav_barrier(primary_color),
                    uav_barrier(&fr.output_color),
                    uav_barrier(&fr.depth),
                    uav_barrier(&fr.rr_diffuse_albedo),
                    uav_barrier(&fr.rr_spec_albedo),
                    uav_barrier(&fr.rr_normals_and_roughness),
                    uav_barrier(&fr.specular_hitt),
                    uav_barrier(&fr.rr_spec_motion_vectors),
                    uav_barrier(&fr.rr_sss_guide),
                ]);
            }
        } else {
            // 4e. Sky Dome (4K clouds), Distant Horizon (> ~180 m Near TLAS), & Ocean Water Handoff.
            //     `dlss.rs` immediately transitions all 8 guide textures `UAV -> NON_PIXEL_SHADER_RESOURCE`,
            //     which implicitly flushes UAV writes; only emit explicit UAV barriers when dumping raw frames.
            super::bridge::cardzone_own(list, "layer: RTXPT v2 SkyHandoff");
            // SAFETY: open list with global_rs and descriptor heap bound.
            unsafe {
                list.raw().SetPipelineState(&engine.pipelines.sky_handoff);
                list.raw().SetComputeRoot32BitConstants(RP_MINI_CONSTS, 16, rt_mini.as_ptr().cast(), 0);
                list.raw().Dispatch(gx, gy, 1);
                if dumper::is_dump_active() {
                    super::bridge::emit_enhanced_from_legacy(list, &[
                        uav_barrier(&fr.output_color),
                        uav_barrier(&fr.depth),
                        uav_barrier(&fr.motion_vectors),
                        uav_barrier(&fr.specular_hitt),
                        uav_barrier(&fr.rr_diffuse_albedo),
                        uav_barrier(&fr.rr_spec_albedo),
                        uav_barrier(&fr.rr_normals_and_roughness),
                        uav_barrier(&fr.rr_spec_motion_vectors),
                        uav_barrier(&fr.rr_sss_guide),
                    ]);
                }
            }
        }
    }

    // 4f. Sync final pre-exposed RTXPT v2 HDR radiance back into GTA VI's native `primary_color`
    //     AND reduce frame SI average luminance (`geo_mean`, `arith_mean`) into `probe_gpu[224..240]`
    //     so GTA VI's own unmodified `00fae01469d3945d` auto-exposure pass adapts directly to the
    //     real path-traced HDR image (Arch 1 only; under Arch 2A Stage 3 already wrote `primary_color`
    //     and GTA VI's native histogram + `00fae014` meters real Stages 3-9 directly!).
    let ran_avg_lum_sync = !is_stage3;
    if ran_avg_lum_sync {
        super::bridge::cardzone_own(list, "layer: RTXPT v2 SyncHdr");
        let gx = render[0].div_ceil(8);
        let gy = render[1].div_ceil(8);
        let write_native_hdr = can_sync_hdr;
        // Only zero `primary_color.rgb` on opaque pixels once `RTXPT_AVG_LUM` has warmed up (4 frames
        // after startup / Stock -> NEE-AT switch), so GTA VI's `00fae01469d3945d` auto-exposure never
        // meters a pitch-black `primary_color` and spikes exposure +4 EV during the switch!
        let sync_flags = u32::from(write_native_hdr)
            | (u32::from(write_native_hdr && frame_inputs::has_rtxpt_avg_lum()) << 1);
        let sync_mini: [u32; 16] = [
            inv_pre_exp.to_bits(),
            sync_flags,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        // SAFETY: open list with global_rs & view_heap bound; `primary_color` arrives in SRV state
        // from `dlss.rs::input_resource` and returns to SRV state right after this dispatch.
        unsafe {
            if write_native_hdr {
                super::bridge::emit_enhanced_from_legacy(list, &[
                    uav_barrier(&fr.output_color),
                    uav_barrier(&engine.persistent.probe_gpu),
                    transition(
                        primary_color,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    ),
                ]);
            } else {
                super::bridge::emit_enhanced_from_legacy(list, &[
                    uav_barrier(&fr.output_color),
                    uav_barrier(&engine.persistent.probe_gpu),
                ]);
            }
            list.raw().SetPipelineState(&engine.pipelines.sync_hdr);
            list.raw().SetComputeRoot32BitConstants(RP_MINI_CONSTS, 16, sync_mini.as_ptr().cast(), 0);
            list.raw().Dispatch(gx, gy, 1);
            if write_native_hdr {
                super::bridge::emit_enhanced_from_legacy(list, &[transition(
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
            super::bridge::emit_enhanced_from_legacy(list, &[
                transition(&engine.persistent.probe_gpu, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
            ]);
            list.raw().CopyBufferRegion(
                &engine.persistent.probe_rb,
                off + src_off,
                &engine.persistent.probe_gpu,
                src_off,
                copy_len,
            );
            super::bridge::emit_enhanced_from_legacy(list, &[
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
    if let Some((cap_frame, ref out_path)) = engine.pending_ipc_audit
        && frame_idx >= cap_frame + RING_SLOTS as u32
    {
        let audit_slot = (cap_frame as usize) % RING_SLOTS;
        let mut audit_bytes = vec![0u8; PROBE_BYTES as usize];
        // SAFETY: `probe_rb_ptr` is permanently mapped and `audit_slot` is >= `RING_SLOTS` frames old.
        unsafe {
            std::ptr::copy_nonoverlapping(
                engine.persistent.probe_rb_ptr.add(audit_slot * PROBE_BYTES as usize),
                audit_bytes.as_mut_ptr(),
                PROBE_BYTES as usize,
            );
        }
        let path = out_path.clone();
        engine.pending_ipc_audit = None;
        super::mat_audit::finish_ipc_audit(cap_frame, &audit_bytes, &path);
    }
    if let Some((cap_frame, [px, py], ref out_path)) = engine.pending_ipc_probe
        && frame_idx >= cap_frame + RING_SLOTS as u32
    {
        let read_slot = (cap_frame as usize) % RING_SLOTS;
        let mut raw = [0u32; 48];
        // SAFETY: `probe_rb_ptr` is permanently mapped and `read_slot` is >= `RING_SLOTS` frames old.
        unsafe {
            std::ptr::copy_nonoverlapping(
                engine.persistent.probe_rb_ptr.add(read_slot * PROBE_BYTES as usize),
                raw.as_mut_ptr().cast::<u8>(),
                raw.len() * 4,
            );
        }
        let f = |i: usize| {
            let v = f32::from_bits(raw[i]);
            if v.is_finite() { v } else { 0.0 }
        };
        let sc = super::material_sidecar::read_direct(raw[25] as usize);
        let raw_hex: Vec<String> = raw.iter().map(|w| format!("\"0x{w:08x}\"")).collect();
        let json = format!(
            "{{\n  \"frame\": {},\n  \"px\": [{}, {}],\n  \"pos_w\": [{:.6}, {:.6}, {:.6}],\n  \"hit_t\": {:.6},\n  \"gbuf_t\": {:.6},\n  \"diffuse\": [{:.6}, {:.6}, {:.6}],\n  \"roughness\": {:.6},\n  \"normal_w\": [{:.6}, {:.6}, {:.6}],\n  \"face_n\": [{:.6}, {:.6}, {:.6}],\n  \"translucency\": {:.6},\n  \"used_gbuf\": {},\n  \"mat_id\": {},\n  \"route_idx\": {},\n  \"word0\": \"0x{:08x}\",\n  \"inst_idx\": {},\n  \"inst_mask\": \"0x{:02x}\",\n  \"hit_kind\": {},\n  \"cloud_trans\": {:.6},\n  \"hw_depth\": {:.6},\n  \"sun_hit_t\": {:.6},\n  \"sun_route\": {},\n  \"sidecar\": {{\"type_id\": {}, \"schema\": {}, \"flags\": \"0x{:x}\", \"pbr0\": \"0x{:08x}\", \"diff_srv\": {}, \"spec_srv\": {}, \"spec2_srv\": \"0x{:08x}\"}},\n  \"raw_dwords\": [{}]\n}}\n",
            cap_frame,
            px,
            py,
            f(0), f(1), f(2),
            f(3),
            f(15),
            f(4), f(5), f(6),
            f(7),
            f(12), f(13), f(14),
            f(16), f(17), f(18),
            f(19),
            f(23) > 0.5,
            raw[24],
            raw[25],
            raw[26],
            raw[27],
            raw[28],
            raw[29],
            f(30),
            f(31),
            f(32),
            raw[34],
            sc.shader_type_flags & 0xFFFF,
            (sc.shader_type_flags >> 16) & 3,
            sc.shader_type_flags >> 18,
            sc.pbr_packed0,
            sc.diffuse_srv_check,
            sc.spec_srv,
            sc.spec2_srv,
            raw_hex.join(", "),
        );
        let path = out_path.clone();
        engine.pending_ipc_probe = None;
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = path.with_extension("json.tmp");
        let _ = std::fs::write(&tmp, &json)
            .and_then(|()| std::fs::rename(&tmp, &path))
            .or_else(|_| std::fs::write(&path, &json));
        super::finish_probe_one_shot();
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
        let now_frame = super::bridge::presented_frame();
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

    // Optional offline raw frame dump (`DARNER_RTXPT_V2_DUMP=<dir>` or live IPC `dump <dir>`):
    // Arch 1 dumps right here; under Arch 2A Stage 3, dumping runs inside `finalize_rr_guides`
    // after GTA VI Stages 4-9 finish so `stock_color` and finalized guides capture the full frame!
    if !is_stage3 && dumper::is_dump_active() {
        let mut tex_list: Vec<(&'static str, &ID3D12Resource)> = Vec::with_capacity(20);
        tex_list.push(("stock_color", primary_color));
        tex_list.push(("depth", primary_depth));
        if let Some(pmot) = primary_motion { tex_list.push(("motion", pmot)); }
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
        if let Some(ref wt2d) = snap.water_trans_2d { tex_list.push(("water_trans_2d", wt2d)); }
        if let Some(ref gl) = glass_layer { tex_list.push(("glass_layer", gl)); }
        if let Some(ref gt) = glass_trans { tex_list.push(("glass_trans", gt)); }
        if let Some(ref gs) = glass_smudge.transparency_layer { tex_list.push(("glass_smudge", gs)); }
        tex_list.push(("rtxpt_color", &fr.output_color));
        tex_list.push(("rtxpt_depth", &fr.depth));
        tex_list.push(("rtxpt_diff_albedo", &fr.rr_diffuse_albedo));
        tex_list.push(("rtxpt_spec_albedo", &fr.rr_spec_albedo));
        tex_list.push(("rtxpt_normals_rough", &fr.rr_normals_and_roughness));
        tex_list.push(("rtxpt_spec_hitt", &fr.specular_hitt));
        tex_list.push(("rtxpt_spec_mv", &fr.rr_spec_motion_vectors));
        tex_list.push(("rtxpt_sss_guide", &fr.rr_sss_guide));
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
        let hero = super::bridge::tlas::hero_tlas_dest();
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

    if !is_stage3 {
        maybe_request_frame_shot(frame_idx);
    }

    if (frame_idx % 20 == 0) && std::env::var("DARNER_RTXPT_V2_LOG_LIGHTS").is_ok_and(|v| v.trim() == "1") {
        let max_loc_rad = snap
            .local_lights
            .iter()
            .map(|l| l.color_intensity[0].max(l.color_intensity[1]).max(l.color_intensity[2]))
            .fold(0.0_f32, f32::max);
        let live_ed = compute_live_eye_delta(snap.live_light_compute_eye, eye_world);
        tracing::info!(
            frame_idx,
            inv_pre_exp = format_args!("{inv_pre_exp:.3}"),
            pre_exp = format_args!("{pre_exp:.5}"),
            title_exp = format_args!("{:.5}", snap.title_exp_linear),
            has_live_inv_pe = snap.inv_pre_exposure.is_some(),
            sun_valid = snap.sun_valid,
            local_lights = snap.local_lights.len(),
            analytic_n = engine.light_scratch.lights.len(),
            max_loc_rad = format_args!("{max_loc_rad:.1}"),
            tlas_inst = tlas.instance_count,
            sharc_reanchor,
            live_ed = ?[
                (live_ed[0] * 1000.0).round() / 1000.0,
                (live_ed[1] * 1000.0).round() / 1000.0,
                (live_ed[2] * 1000.0).round() / 1000.0,
            ],
            "RTXPT v2 frame_diag"
        );
    }

    super::stability_probe::note_pipeline_frame(
        pre_exp,
        live_exp,
        tlas.instance_count,
        reset_history,
    );

    if frame_idx == 60 || frame_idx == 265 {
        tracing::info!(
            frame_idx,
            tlas_instances = tlas.instance_count,
            has_sky = snap.sky_cube.is_some(),
            has_routing = snap.routing.is_some(),
            attrs_bytes = snap.attributes.as_ref().map_or(0, |b| b.size),
            cards_bytes = snap.shadow_cards.as_ref().map_or(0, |b| b.size),
            ent_tint_bytes = snap.entity_tint_table.as_ref().map_or(0, |b| b.size),
            tint_row_bytes = snap.tint_row_table.as_ref().map_or(0, |b| b.size),
            cloud_active,
            cloud_base,
            has_water,
            has_glass_layer,
            has_glass_trans,
            has_glass_smudge,
            has_stencil_srv,
            has_interior_mask_srv,
            int_sky_tint = ?int_sky_tint,
            sky_near_scale,
            sky_fade_dist,
            sky_global_scale,
            title_exp = snap.title_exp_linear,
            inv_pre_exp,
            pre_exp,
            sun_valid = snap.sun_valid,
            sun_dir = ?snap.sun_dir_to,
            sun_half_ang_deg = snap.sun_half_angle_rad.to_degrees(),
            sun_irrad = ?snap.sun_radiance_si,
            local_lights = snap.local_lights.len(),
            light_count,
            "RTXPT v2 steady-state scene inputs"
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
                        sh_idx = pl.shadow_idx,
                        r_sh_idx = pl.raster_shadow_idx,
                        z_near = snap.shadow_table.get(usize::from(pl.raster_shadow_idx)).map_or(0.0, |e| e.z_near),
                        sh_str = pl.shadow_strength,
                        gobo_mip = pl.gobo_max_mip,
                        area_srv = pl.area_tex_srv_idx,
                        area_blend = pl.area_tex_diff_blend,
                        area_uv_s = ?[
                            super::rage_decode::f16_to_f32((pl.area_tex_uv_scale_raw & 0xFFFF) as u16),
                            super::rage_decode::f16_to_f32((pl.area_tex_uv_scale_raw >> 16) as u16),
                        ],
                        area_uv_b = ?[
                            super::rage_decode::f16_to_f32((pl.area_tex_uv_bias_raw & 0xFFFF) as u16),
                            super::rage_decode::f16_to_f32((pl.area_tex_uv_bias_raw >> 16) as u16),
                        ],
                        r_max = pl.r_max,
                        fade = ?[pl.fade_slope, pl.fade_bias],
                        cone = ?[pl.outer_cos, pl.inner_cos],
                        r18 = format_args!("{:#x}", pl.flags_r18),
                        clip_n = pl.clip_planes,
                        clip_inv = pl.clip_invert,
                        clip0 = ?pl.clip_plane_data[0],
                        clip1 = ?pl.clip_plane_data[1],
                        clip2 = ?pl.clip_plane_data[2],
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

    let tlas_instances = tlas.instance_count;
    // Keep TLAS snapshot alive until this command list finishes (descriptor slice is persistent).
    list.hold(Box::new(tlas));

    static ONCE_RAN: std::sync::Once = std::sync::Once::new();
    ONCE_RAN.call_once(|| {
        tracing::info!(
            ?mode,
            arch2a = is_stage3,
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

    if is_stage3 {
        let cur_presented = super::bridge::presented_frame();
        frame_inputs::clear_rtxpt_avg_lum();
        while engine.stage3_carry.len() >= 4 {
            engine.stage3_carry.pop_front();
        }
        engine.stage3_carry.push_back(Stage3CarryState {
            frame_num: cur_presented + 1,
            frame_idx,
            ring,
            render,
            jitter,
            depth_title,
            cb_gpu,
            sample_cb: Box::new(cb),
            view,
            eye_world,
            inv_pre_exp,
            pre_exp,
            cloud_active,
            light_count,
            tlas_instances,
            snap,
            gbuf0,
            gbuf1,
            gbuf2,
            gbuf_extra3,
            gbuf_extra4,
            gbuf_wetness,
            gbuf_stencil,
            gbuf_interior_mask,
            primary_depth: Some(primary_depth.clone()),
            sharc: cb.pt_consts.sharc,
            ff_threshold: cb.pt_consts.firefly_filter_threshold,
            gray_luma: cb.pt_consts.pre_exposed_gray_luminance,
            rt_mini_base: rt_mini,
        });
        STAGE3_EXPOSURE_PRESENT.store(cur_presented.saturating_add(1), Ordering::Release);
        return Some(FrameOutput::Reference {
            color: primary_color.clone(),
            accum_count: 0,
            color_is_title_srv: false,
        });
    }

    // Arch-1 fallback: clear `prev_finalize_view` so returning to Arch 2A never uses a stale 2-frame delta.
    engine.prev_finalize_view = None;
    if mode == Mode::Reference {
        Some(FrameOutput::Reference {
            color: fr.output_color.clone(),
            accum_count: engine.ref_accum_count,
            color_is_title_srv: false,
        })
    } else {
        if super::mode() == Mode::Reference {
        return Some(FrameOutput::Reference {
            color: primary_color.clone(),
            accum_count: engine.ref_accum_count,
            color_is_title_srv: true,
        });
    }

    Some(FrameOutput::DirectRr {
            color: fr.output_color.clone(),
            depth: fr.depth.clone(),
            motion_vectors: fr.motion_vectors.clone(),
            color_is_title_srv: false,
            mv_is_title_srv: false,
            mv_scale_override: None,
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

/// Arch 2A Stage-9 finalizer called from `dlss.rs` right before the single NGX DLSS Ray
/// Reconstruction dispatch. Updates DLSS-RR guides ONLY on sky/water/glass pixels (leaving
/// Stage-3 opaque guides + Skin SSS 100% untouched!) using a dedicated hazard-free 4-ring
/// descriptor slice, extracts glass smudges + `ColorBeforeTransparency`, and hands GTA VI's
/// native post-Stage-9 `primary_color` & `primary_motion` directly to DLSS-RR!
#[allow(clippy::too_many_arguments)]
pub(crate) fn finalize_rr_guides(
    list: &HostList,
    render: [u32; 2],
    jitter: [f32; 2],
    mvec_scale: [f32; 2],
    color_title: usize,
    depth_title: usize,
    primary_color: &ID3D12Resource,
    primary_depth: &ID3D12Resource,
    primary_motion: &ID3D12Resource,
    pre_exposure_param: f32,
    reset: bool,
) -> Option<FrameOutput> {
    let device = list.device();
    let engine_lock = ENGINE.get()?;
    let mut guard = engine_lock.lock().unwrap_or_else(|e| e.into_inner());
    let engine = guard.as_mut().ok()?;
    if reset {
        engine.prev_view = None;
        engine.prev_rr_view = None;
        engine.prev_finalize_view = None;
        engine.water_refl_prev_view = None;
        engine.water_refl_hist_valid = false;
        engine.glass_refl_prev_view = None;
        engine.glass_refl_hist_valid = false;
        engine.glass_refl_hist_age = 0;
        engine.glass_trans_hist_valid = false;
        engine.glass_trans_hist_age = 0;
    }
    // BUG-16 / BUG-14: `stage3_carry` is a pipelined FIFO queue (`[Frame N, Frame N+1]` when
    // Stage-3 runs 1 frame ahead of `dlss.rs`). Match by exact pixel jitter first (`.position` +
    // `.remove(idx)` so we NEVER discard pipelined `Frame N+1`!), otherwise pop oldest matching
    // `render` entry FIFO (never steal `back()` which starves `Frame N+1` into `arch2a=false`!).
    let match_idx = engine
        .stage3_carry
        .iter()
        .position(|c| c.render == render && c.view.matches_pixel_jitter(jitter, render))
        .or_else(|| engine.stage3_carry.iter().position(|c| c.render == render));
    let carry = if let Some(idx) = match_idx {
        engine.stage3_carry.remove(idx)?
    } else {
        engine.prev_finalize_view = None;
        engine.prev_rr_view = None;
        tracing::warn!(
            ?render,
            carry_len = engine.stage3_carry.len(),
            "RTXPT v2 Arch 2A: stage3_carry empty/mismatched in finalize_rr_guides"
        );
        return None;
    };
    if engine.stage3_carry.is_empty() {
        STAGE3_PENDING.store(false, Ordering::Release);
    }
    if carry.render != render {
        engine.prev_finalize_view = None;
        engine.prev_rr_view = None;
        return None;
    }

    // BUG-16 + BUG-51: Resolve the exact Frame-N camera at `dlss.rs` time (`rr::latest_camera_for_v2`,
    // matching `primary_motion`'s exact frame via pixel `jitter`!). Match Stock `dlss.rs` 1:1:
    // if neither `carry.view` nor `TOLD.cameras` matches `jitter` (`!fin_exact`), clear
    // `prev_finalize_view` and fall back to `DLSSD.SpecularHitDistance` instead of poisoning
    // `GBuffer.SpecularMvec` and next frame's delta!
    let (fin_view, fin_exact) = if carry.view.matches_pixel_jitter(jitter, render) {
        (carry.view, true)
    } else if let Some(cam) = super::super::rr::latest_camera_for_v2(
        depth_title as u32,
        render,
        jitter,
        super::bridge::presented_frame() + 1,
    ) {
        (cam, true)
    } else {
        (carry.view, false)
    };
    let (fin_cur_view, fin_cam_data, fin_eye_world) = build_view_and_camera(&fin_view, render);
    let prev_fin_eye_opt = (!reset && fin_exact && engine.prev_finalize_view.is_some())
        .then_some(engine.prev_finalize_eye);
    let has_prev_fin_view = prev_fin_eye_opt.is_some();
    let mut fin_prev_view = if let Some(mut pv) = engine.prev_finalize_view.filter(|_| has_prev_fin_view) {
        let dcam = [
            fin_eye_world[0] - engine.prev_finalize_eye[0],
            fin_eye_world[1] - engine.prev_finalize_eye[1],
            fin_eye_world[2] - engine.prev_finalize_eye[2],
        ];
        pv.mat_world_to_view = shift_world_to_view(&pv.mat_world_to_view, dcam);
        pv.mat_world_to_clip = mat_mul(&pv.mat_world_to_view, &pv.mat_view_to_clip);
        let mut prev_proj_no_jit = pv.mat_view_to_clip;
        prev_proj_no_jit[2][0] = 0.0;
        prev_proj_no_jit[2][1] = 0.0;
        pv.mat_world_to_clip_no_offset = mat_mul(&pv.mat_world_to_view, &prev_proj_no_jit);
        pv
    } else {
        fin_cur_view
    };
    if reset || !fin_exact {
        fin_prev_view = fin_cur_view;
    }
    if fin_exact {
        engine.prev_finalize_view = Some(fin_cur_view);
        engine.prev_finalize_eye = fin_eye_world;
    } else {
        engine.prev_finalize_view = None;
    }
    let mut fin_cb = *carry.sample_cb;
    fin_cb.view = fin_cur_view;
    fin_cb.previous_view = fin_prev_view;
    fin_cb.pt_consts.camera = fin_cam_data;
    let fin_cb_gpu = engine.persistent.write_finalize_cb(carry.ring, &fin_cb);

    // BUG-51: Pair live Near `SceneBVH` TLAS instances with previous frame's instances via Stock's
    // `rr_objects_{ask,pair,reset,keep}.dxil` so moving cars/peds/boats reflected in paint, chrome,
    // glass, and water carry exact mirrored reflected-object motion vectors!
    let object_pairs = if fin_exact {
        super::super::rr::pair_objects_for_v2(device, list.raw(), fin_eye_world, prev_fin_eye_opt)
    } else {
        None
    };

    let (view_heap_ptr, view_heap_val) = (list.views().seen_heap().as_raw() as usize, super::bridge::V2Heap::new(list.views()));
    let view_heap = &view_heap_val;
    const FIN_SRV_OFF: u32 = 0;
    const FIN_UAV_OUT_OFF: u32 = super::root_sig::SRV_TABLE_COUNT;
    const FIN_UAV_RR_OFF: u32 = FIN_UAV_OUT_OFF + super::root_sig::UAV_OUT_COUNT;
    const FINALIZE_PASS_DESCS: u32 = FIN_UAV_RR_OFF + super::root_sig::UAV_RR_GUIDES_COUNT;
    if engine.finalize_ring_view_heap_ptr != view_heap_ptr {
        let total = FINALIZE_PASS_DESCS * (RING_SLOTS as u32);
        let block_base = view_heap.dynamic(total)?;
        if engine.finalize_ring_view_heap_ptr != 0
            { view_heap.release(engine.finalize_ring_base_slots[0], total);
        }
        engine.finalize_ring_view_heap_ptr = view_heap_ptr;
        engine.finalize_ring_base_slots = std::array::from_fn(|i| block_base + (i as u32) * FINALIZE_PASS_DESCS);
        engine.finalize_ring_per_res_gen = [0; RING_SLOTS];
    }

    let ring = carry.ring;
    let base_slot = engine.finalize_ring_base_slots[ring];
    let slot_cpu = |off: u32| view_heap.cpu(base_slot + off);
    let fr = engine.frame_res.as_ref()?;

    // Extract glass smudges + `ColorBeforeTransparency` before binding RTXPT's descriptor heap
    // (using GTA VI's real `primary_motion` + `mvec_scale` for NGX DLSS-RR!).
    let mv_sx = if mvec_scale[0] == 0.0 { 1.0 } else { mvec_scale[0] };
    let mv_sy = if mvec_scale[1] == 0.0 { 1.0 } else { mvec_scale[1] };
    // Match Stock `dlss/rr.rs:1279-1285` (`specular_mvec_scale`): pixel-to-title ratio is `mv_s / render`,
    // NOT reciprocal `1 / (render * mv_s)`!
    let glass_pixel_scale = [
        mv_sx / render[0].max(1) as f32,
        mv_sy / render[1].max(1) as f32,
    ];
    let mut smudge_held: Vec<ID3D12Resource> = Vec::new();
    let glass_smudge = rr::glass_smudge::record(
        list,
        render,
        primary_depth,
        primary_motion,
        &fin_view,
        engine.prev_rr_view.as_ref(),
        glass_pixel_scale,
        [1.0, 1.0],
        &mut smudge_held,
        6,
    );
    engine.prev_rr_view = Some(fin_view);

    let color_before_transparency = rr::color_guides::prepare_cbt_for_rtxpt_v2(
        list,
        render,
        color_title,
        depth_title,
        primary_color,
        primary_depth,
        &mut smudge_held,
        6,
    );
    // BUG-49: Hook up live render-resolution `DLSSD.DepthOfFieldGuide` (`rr/dof.rs`, `R16_FLOAT`
    // resting in `Is::Home` — never pushed into `guide_res` UAV->SRV transitions!).
    let dof_guide = super::super::rr::dof(render, super::bridge::presented_frame());
    if let Some(ref d) = dof_guide {
        smudge_held.push(d.clone());
    }

    let water_surface = rr::water::latest_surface(6);
    let glass_layer = rr::glass::latest_layer(6, render);
    let has_water = water_surface.is_some();
    let pt_water_refl = has_water && super::skip_rage_rt_mode() != 0;
    let has_glass_layer = glass_layer.is_some();
    let water_rough_bias = water_surface.as_ref().map_or(0.0f32, |(_, _, b)| *b);

    // Initialize invariant null descriptors & per-resolution guide UAVs once per ring slice.
    if engine.finalize_ring_per_res_gen[ring] != engine.per_res_gen {
        for s in 0..super::root_sig::SRV_TABLE_COUNT {
            write_null_tex2d_srv(device, slot_cpu(FIN_SRV_OFF + s));
        }
        for u in 0..super::root_sig::UAV_OUT_COUNT {
            write_null_uav_tex2d(device, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(FIN_UAV_OUT_OFF + u));
        }
        write_tex2d_uav(device, &fr.output_color, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(FIN_UAV_OUT_OFF));
        // BUG-51: u3 = opaque `spec_hit_inst`, u4 = glass `glass_hit_inst` (R16_UINT).
        write_tex2d_uav(device, &fr.spec_hit_inst, DXGI_FORMAT_R16_UINT, slot_cpu(FIN_UAV_OUT_OFF + 3));
        write_tex2d_uav(device, &fr.glass_hit_inst, DXGI_FORMAT_R16_UINT, slot_cpu(FIN_UAV_OUT_OFF + 4));
        // Exact upstream `ShaderResourceBindings.hlsli:24-31` slots: u5=MotionVectors, u6=Depth, u7=SpecularHitT!
        write_tex2d_uav(device, &fr.motion_vectors, DXGI_FORMAT_R16G16_FLOAT, slot_cpu(FIN_UAV_OUT_OFF + 5));
        write_tex2d_uav(device, &fr.depth, DXGI_FORMAT_R32_FLOAT, slot_cpu(FIN_UAV_OUT_OFF + 6));
        write_tex2d_uav(device, &fr.specular_hitt, DXGI_FORMAT_R16_FLOAT, slot_cpu(FIN_UAV_OUT_OFF + 7));
        write_tex2d_uav(device, &fr.rr_diffuse_albedo, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(FIN_UAV_RR_OFF));
        write_tex2d_uav(device, &fr.rr_spec_albedo, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(FIN_UAV_RR_OFF + 1));
        write_tex2d_uav(device, &fr.rr_normals_and_roughness, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(FIN_UAV_RR_OFF + 2));
        write_tex2d_uav(device, &fr.rr_spec_motion_vectors, DXGI_FORMAT_R32G32_FLOAT, slot_cpu(FIN_UAV_RR_OFF + 3));
        write_tex2d_uav(device, &fr.rr_sss_guide, DXGI_FORMAT_R16_FLOAT, slot_cpu(FIN_UAV_RR_OFF + 4));
        write_tex2d_uav(
            device,
            &fr.prev_post_stage9_hdr,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            slot_cpu(FIN_UAV_RR_OFF + 5),
        );
        write_null_uav_tex2d(device, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(FIN_UAV_RR_OFF + 6));
        write_tex2d_srv(device, &fr.water_hit_inst, DXGI_FORMAT_R16_UINT, slot_cpu(FIN_SRV_OFF + 18));
        write_tex2d_srv(device, &fr.water_hit_t, DXGI_FORMAT_R16_FLOAT, slot_cpu(FIN_SRV_OFF + 34));
        write_tex2d_srv(device, &fr.glass_hit_t, DXGI_FORMAT_R16_FLOAT, slot_cpu(FIN_SRV_OFF + 36));
        engine.finalize_ring_per_res_gen[ring] = engine.per_res_gen;
    }

    if let Some((ref pairs_buf, pairs_bytes, _)) = object_pairs {
        write_raw_srv(device, pairs_buf, 0, pairs_bytes, slot_cpu(FIN_SRV_OFF + 1));
        list.keep(pairs_buf);
    } else {
        write_null_raw_srv(device, slot_cpu(FIN_SRV_OFF + 1));
    }

    let bind_srv = |off: u32, opt: Option<&ID3D12Resource>| {
        if let Some(tex) = opt {
            // SAFETY: live texture resource.
            let fmt = concrete_srv_format(unsafe { tex.GetDesc().Format });
            write_tex2d_srv(device, tex, fmt, slot_cpu(FIN_SRV_OFF + off));
            list.keep(tex);
        } else {
            write_null_tex2d_srv(device, slot_cpu(FIN_SRV_OFF + off));
        }
    };
    bind_srv(23, Some(primary_depth));
    bind_srv(24, Some(primary_motion));
    bind_srv(28, Some(primary_color));
    bind_srv(31, water_surface.as_ref().map(|(t, _, _)| t));
    bind_srv(32, water_surface.as_ref().map(|(_, d, _)| d));
    if let Some(ref gl) = glass_layer {
        write_tex2d_srv(device, gl, DXGI_FORMAT_R32G32_UINT, slot_cpu(FIN_SRV_OFF + 35));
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
        // SAFETY: valid device and heap slot.
        unsafe { device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&null_u2), slot_cpu(FIN_SRV_OFF + 35)) };
    }

    let water_frame_gpu = rr::water::latest_frame_gpu(6);
    if let Some(ref fg) = water_frame_gpu {
        write_raw_srv(device, &fg.buffer, fg.offset, u64::from(fg.size), slot_cpu(FIN_SRV_OFF + 41));
        list.keep(&fg.buffer);
    } else {
        write_null_raw_srv(device, slot_cpu(FIN_SRV_OFF + 41));
    }

    let carry_f = u64::from(carry.frame_idx);
    let has_fresh_glass_hit_t = engine.glass_hit_t_written_frame == carry_f;
    let has_fresh_water_hit_t = engine.water_hit_t_written_frame == carry_f;
    let obj_eye_step = object_pairs.as_ref().map_or([0.0f32; 3], |(_, _, s)| *s);
    let mut fin_mini = carry.rt_mini_base;
    fin_mini[4] = mv_sx.to_bits();
    fin_mini[5] = mv_sy.to_bits();
    fin_mini[10] = (u32::from(has_water) << 2)
        | (u32::from(pt_water_refl) << 3)
        | (u32::from(has_glass_layer) << 7)
        | (u32::from(water_frame_gpu.is_some()) << 21)
        | (u32::from(object_pairs.is_some()) << 22)
        | (u32::from(has_fresh_glass_hit_t) << 23)
        | (u32::from(has_fresh_water_hit_t) << 24);
    fin_mini[11] = water_rough_bias.to_bits();
    fin_mini[12] = obj_eye_step[0].to_bits();
    fin_mini[13] = obj_eye_step[1].to_bits();
    fin_mini[14] = obj_eye_step[2].to_bits();

    super::bridge::cardzone_own(list, "layer: RTXPT v2 FinalizeRrGuides");
    let gx = render[0].div_ceil(8);
    let gy = render[1].div_ceil(8);
    // SAFETY: open list, live heap, root sig, CBV, and guide UAVs resting in `UNORDERED_ACCESS`.
    unsafe {
        super::bridge::emit_enhanced_from_legacy(list, &[transition(
            &fr.prev_post_stage9_hdr,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        )]);
        list.raw().SetDescriptorHeaps(&[Some(view_heap.raw().clone())]);
        list.raw().SetComputeRootSignature(&engine.pipelines.global_rs);
        list.raw().SetComputeRootConstantBufferView(RP_SAMPLE_CBV, fin_cb_gpu);
        list.raw().SetComputeRoot32BitConstants(RP_MINI_CONSTS, 16, fin_mini.as_ptr().cast(), 0);
        list.raw().SetComputeRootDescriptorTable(RP_SRV_TABLE, view_heap.gpu_handle(base_slot + FIN_SRV_OFF));
        list.raw().SetComputeRootDescriptorTable(RP_UAV_OUT, view_heap.gpu_handle(base_slot + FIN_UAV_OUT_OFF));
        list.raw().SetComputeRootDescriptorTable(RP_UAV_RR_GUIDES, view_heap.gpu_handle(base_slot + FIN_UAV_RR_OFF));
        list.raw().SetPipelineState(&engine.pipelines.finalize_rr_guides);
        list.raw().Dispatch(gx, gy, 1);
        super::bridge::emit_enhanced_from_legacy(list, &[transition(
            &fr.prev_post_stage9_hdr,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        )]);
        if dumper::is_dump_active() {
            super::bridge::emit_enhanced_from_legacy(list, &[
                uav_barrier(&fr.depth),
                uav_barrier(&fr.rr_diffuse_albedo),
                uav_barrier(&fr.rr_spec_albedo),
                uav_barrier(&fr.rr_normals_and_roughness),
                uav_barrier(&fr.rr_spec_motion_vectors),
                uav_barrier(&fr.rr_sss_guide),
            ]);
        }
    }
    
    engine.prev_post_stage9_valid = true;
    engine.prev_post_stage9_pre_exp = carry.pre_exp;

    if dumper::is_dump_active() {
        let mut tex_list: Vec<(&'static str, &ID3D12Resource)> = Vec::with_capacity(20);
        tex_list.push(("stock_color", primary_color));
        tex_list.push(("depth", primary_depth));
        tex_list.push(("motion", primary_motion));
        if let Some(ref t) = carry.gbuf0 { tex_list.push(("gbuf0_albedo", t)); }
        if let Some(ref t) = carry.gbuf1 { tex_list.push(("gbuf1_normals", t)); }
        if let Some(ref t) = carry.gbuf2 { tex_list.push(("gbuf2_specular", t)); }
        if let Some(ref t) = carry.gbuf_extra3 { tex_list.push(("gbuf_extra3", t)); }
        if let Some(ref t) = carry.gbuf_extra4 { tex_list.push(("gbuf_extra4", t)); }
        if let Some(ref t) = carry.gbuf_wetness { tex_list.push(("gbuf_wetness", t)); }
        if let Some((ref wt, ref wd, _)) = water_surface {
            tex_list.push(("water_surface", wt));
            tex_list.push(("water_depth", wd));
        }
        if let Some(ref wt2d) = carry.snap.water_trans_2d { tex_list.push(("water_trans_2d", wt2d)); }
        if let Some(ref gl) = glass_layer { tex_list.push(("glass_layer", gl)); }
        if let Some(ref gs) = glass_smudge.transparency_layer { tex_list.push(("glass_smudge", gs)); }
        // Under Arch 2A, `primary_color` holds the complete post-Stage-9 HDR input to DLSS-RR,
        // while `fr.output_color` holds Stage-3 opaque radiance.
        tex_list.push(("rtxpt_color", primary_color));
        tex_list.push(("rtxpt_stage3_opaque", &fr.output_color));
        tex_list.push(("rtxpt_depth", &fr.depth));
        tex_list.push(("rtxpt_diff_albedo", &fr.rr_diffuse_albedo));
        tex_list.push(("rtxpt_spec_albedo", &fr.rr_spec_albedo));
        tex_list.push(("rtxpt_normals_rough", &fr.rr_normals_and_roughness));
        tex_list.push(("rtxpt_spec_hitt", &fr.specular_hitt));
        tex_list.push(("rtxpt_spec_mv", &fr.rr_spec_motion_vectors));
        tex_list.push(("rtxpt_sss_guide", &fr.rr_sss_guide));
        let meta = format!(
            "{{\n  \"frame_idx\": {},\n  \"arch\": \"2A\",\n  \"render\": [{}, {}],\n  \"mode\": \"{:?}\",\n  \"eye\": [{:.4}, {:.4}, {:.4}],\n  \"jitter\": [{:.6}, {:.6}],\n  \"mvec_scale\": [{:.4}, {:.4}],\n  \"pre_exposure\": {:.6},\n  \"dlss_pre_exposure\": {:.6},\n  \"inv_pre_exposure\": {:.4},\n  \"title_exp_linear\": {:.6},\n  \"has_sky_cube\": {},\n  \"has_routing\": {},\n  \"cloud_shadow_active\": {},\n  \"has_water\": {},\n  \"water_rough_bias\": {:.6},\n  \"tlas_instances\": {},\n  \"light_count\": {},\n  \"local_lights\": {},\n  \"sun_valid\": {},\n  \"sun_dir_to\": [{:.5}, {:.5}, {:.5}],\n  \"sun_radiance_si\": [{:.4}, {:.4}, {:.4}],\n  \"sun_trans_rgb\": [{:.4}, {:.4}, {:.4}]\n}}\n",
            carry.frame_idx, render[0], render[1], super::mode(),
            carry.eye_world[0], carry.eye_world[1], carry.eye_world[2],
            jitter[0], jitter[1], mvec_scale[0], mvec_scale[1], carry.pre_exp, pre_exposure_param, carry.inv_pre_exp,
            carry.snap.title_exp_linear, carry.snap.sky_cube.is_some(), carry.snap.routing.is_some(), carry.cloud_active, has_water, water_rough_bias,
            carry.tlas_instances, carry.light_count, carry.snap.local_lights.len(), carry.snap.sun_valid,
            carry.snap.sun_dir_to[0], carry.snap.sun_dir_to[1], carry.snap.sun_dir_to[2],
            carry.snap.sun_radiance_si[0], carry.snap.sun_radiance_si[1], carry.snap.sun_radiance_si[2],
            carry.snap.sun_trans_rgb[0], carry.snap.sun_trans_rgb[1], carry.snap.sun_trans_rgb[2],
        );
        let dump_fr_to_copy = [
            transition(&fr.output_color, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
            transition(&fr.depth, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
            transition(&fr.rr_diffuse_albedo, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
            transition(&fr.rr_spec_albedo, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
            transition(&fr.rr_normals_and_roughness, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
            transition(&fr.specular_hitt, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
            transition(&fr.rr_spec_motion_vectors, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
            transition(&fr.rr_sss_guide, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE),
        ];
        super::bridge::emit_enhanced_from_legacy(list, &dump_fr_to_copy);
        dumper::maybe_dump_frame(list, u64::from(carry.frame_idx), render, &carry.snap, &tex_list, meta);
        let dump_fr_to_uav = [
            transition(&fr.output_color, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&fr.depth, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&fr.rr_diffuse_albedo, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&fr.rr_spec_albedo, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&fr.rr_normals_and_roughness, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&fr.specular_hitt, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&fr.rr_spec_motion_vectors, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            transition(&fr.rr_sss_guide, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
        ];
        super::bridge::emit_enhanced_from_legacy(list, &dump_fr_to_uav);
    }

    maybe_request_frame_shot(carry.frame_idx);

    static ONCE_FINALIZE: std::sync::Once = std::sync::Once::new();
    ONCE_FINALIZE.call_once(|| {
        tracing::info!(
            frame_idx = carry.frame_idx,
            ?render,
            has_water,
            has_glass_layer,
            has_cbt = color_before_transparency.is_some(),
            has_dof = dof_guide.is_some(),
            "RTXPT v2 Arch 2A: first Stage-9 finalize_rr_guides completed cleanly"
        );
    });

    if super::mode() == Mode::Reference {
        return Some(FrameOutput::Reference {
            color: primary_color.clone(),
            accum_count: engine.ref_accum_count,
            color_is_title_srv: true,
        });
    }

    let use_spec_mvec = fin_exact && has_prev_fin_view;
    Some(FrameOutput::DirectRr {
        color: primary_color.clone(),
        depth: fr.depth.clone(),
        // BUG-38: `V2FinalizeRrGuidesCS` copies exact `rawTitleMv` into `fr.motion_vectors` for
        // all non-PSR pixels and writes exact `fin_cb_gpu`-synced virtual room MV on flat
        // `matId == 10` PSR mirror pixels (`mv_is_title_srv: false` transitions `fr.motion_vectors`).
        motion_vectors: fr.motion_vectors.clone(),
        color_is_title_srv: true,
        mv_is_title_srv: false,
        mv_scale_override: Some(mvec_scale),
        guides: rr::Guides {
            diffuse_albedo: fr.rr_diffuse_albedo.clone(),
            specular_albedo: fr.rr_spec_albedo.clone(),
            normals: fr.rr_normals_and_roughness.clone(),
            roughness: None,
            specular_hit_distance: (!use_spec_mvec).then(|| fr.specular_hitt.clone()),
            specular_motion: use_spec_mvec.then(|| fr.rr_spec_motion_vectors.clone()),
            color_before_transparency,
            dof_guide,
            sss_guide: Some(fr.rr_sss_guide.clone()),
            responsivity_mask: None,
            transparency_layer: glass_smudge.transparency_layer,
            transparency_mvecs: glass_smudge.transparency_mvecs,
            reflector_depth: None,
            hit_owners: None,
            view: fin_view,
            packed: true,
            _held: smudge_held,
        },
    })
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
    let device = list.device();
    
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
                glass_frame_index: 0,
                prev_view: None,
                prev_cam_data: None,
                prev_rr_view: None,
                prev_finalize_view: None,
                prev_finalize_eye: [0.0; 3],
                prev_camera_pos: [0.0; 3],
                prev_delta_cam: [0.0; 3],
                sharc_origin: None,
                sharc_ref_pre_exp: 0.0,
                avg_lum_warmup_frames: 0,
                cut_warmup_frames: 0,
                last_probe_frame: 0,
                last_config_gen: super::config_generation(),
                last_mode: super::mode(),
                last_restir_mode: super::restir_mode(),
                ref_accum_count: 0,
                ref_accum_prev_pre_exp: 0.0,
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
                water_refl_prev_view: None,
                water_refl_prev_eye: [0.0; 3],
                water_refl_hist_ping: false,
                water_refl_hist_valid: false,
                water_refl_prev_pre_exp: 1.0,
                water_refl_last_frame: u64::MAX,
                water_hit_t_written_frame: u64::MAX,
                prev_post_stage9_valid: false,
                prev_post_stage9_pre_exp: 0.0,
                last_water_sun_ctx: None,
                glass_ring_view_heap_ptr: 0,
                glass_ring_base_slots: [0; RING_SLOTS],
                glass_ring_static_init: [false; RING_SLOTS],
                glass_refl_prev_view: None,
                glass_refl_prev_eye: [0.0; 3],
                glass_refl_hist_ping: false,
                glass_refl_hist_valid: false,
                glass_refl_hist_age: 0,
                glass_refl_prev_pre_exp: 1.0,
                glass_refl_last_frame: u64::MAX,
                glass_hit_t_written_frame: u64::MAX,
                glass_trans_ring_view_heap_ptr: 0,
                glass_trans_ring_base: 0,
                glass_trans_ring_idx: 0,
                glass_trans_hist_ping: false,
                glass_trans_hist_valid: false,
                glass_trans_hist_age: 0,
                glass_trans_prev_pre_exp: 1.0,
                water_seabed_hist_ping: false,
                water_seabed_hist_valid: false,
                water_seabed_prev_pre_exp: 1.0,
                finalize_ring_view_heap_ptr: 0,
                finalize_ring_base_slots: [0; RING_SLOTS],
                finalize_ring_per_res_gen: [0; RING_SLOTS],
                stage3_carry: std::collections::VecDeque::with_capacity(4),
                ref_accum_is_stage3: true,
                cam_mlo_probe_ready: false,
                gbuf_slot_extra3: None,
                gbuf_slot_extra4: None,
                gbuf_slot_wetness: None,
                light_scratch: AnalyticLightScratch::default(),
                shader_stamp,
                pending_ipc_audit: None,
                pending_ipc_probe: None,
            })
        })())
    });
    let Ok(mut guard) = engine_lock.lock() else {
        return false;
    };
    let Ok(engine) = guard.as_mut() else {
        return false;
    };
    let Some((view_heap_ptr, view_heap)) = Some((list.views().seen_heap().as_raw() as usize, super::bridge::V2Heap::new(list.views()))) else {
        return false;
    };
    // SAFETY: live D3D12 output texture (`441c0b3940ddfa2d` table+80*4).
    let out_desc = unsafe { water_refl_uav.GetDesc() };
    let render = [out_desc.Width as u32, out_desc.Height];
    if render[0] == 0 || render[1] == 0 {
        return false;
    }
    // BUG-51: Source active Frame-N camera from `stage3_carry.back()` instead of racy `rr::latest_view`.
    let Some(view) = engine
        .stage3_carry
        .back()
        .filter(|c| c.render == render)
        .map(|c| c.view)
        .or_else(|| rr::latest_view(render))
    else {
        return false;
    };
    let Some(tlas) = super::bridge::tlas::latest_top_level() else { return false };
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
    const WATER_PASS_DESCS: u32 = super::root_sig::SRV_TABLE_COUNT
        + super::root_sig::UAV_PROBE_COUNT
        + MAT_TABLES_COUNT
        + super::root_sig::UAV_OUT_COUNT;
    if engine.water_ring_view_heap_ptr != view_heap_ptr {
        let total_water_descs = WATER_PASS_DESCS * (RING_SLOTS as u32);
        let Some(block_base) = view_heap.dynamic(total_water_descs) else {
            return false;
        };
        if engine.water_ring_view_heap_ptr != 0
            { view_heap.release(engine.water_ring_base_slots[0], total_water_descs);
        }
        engine.water_ring_view_heap_ptr = view_heap_ptr;
        engine.water_ring_base_slots = std::array::from_fn(|i| block_base + (i as u32) * WATER_PASS_DESCS);
        engine.water_ring_static_init = [false; RING_SLOTS];
    }
    let water_idx = engine.water_frame_index;
    engine.water_frame_index = engine.water_frame_index.wrapping_add(1);
    let ring = (water_idx as usize) % RING_SLOTS;
    let base_slot = engine.water_ring_base_slots[ring];
    let (cur_view, mut cam_data, eye_world) = build_view_and_camera(&view, render);
    // BUG-13: Pass live retail GTA VI secondary-bounce RTGI direct-sun & emissive scales
    // (`75aa1158:0034cc..003bc4`: `s48[+0x710] * (s61[+0xB4]/s61[+0x54]) * 0.81`) to `V2ClosestHit`
    // (`pathVertexIndex >= 2`) via unused `PathTracerCameraData._padding1/_padding2` (primary vertex 1
    // in `V2RayGen` stays 1.00x untouched!).
    cam_data._padding1 = if snap.has_rt_sun_bounce_scale {
        snap.rt_sun_bounce_scale
    } else {
        1.0
    };
    cam_data._padding2 = if snap.has_rt_emissive_scale {
        snap.rt_emissive_scale
    } else {
        1.0
    };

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
    let sky_global = if snap.sky_global_scale > 0.0 && snap.sky_global_scale.is_finite() {
        snap.sky_global_scale
    } else {
        1.0
    };
    let sky_scale = rage_sky_cube_to_si * pre_exp * sky_global;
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
    let water_frame_gpu = rr::water::latest_frame_gpu(6);
    // Under Arch 2A (ALL modes including Reference!), sample our own Frame N-1 complete post-Stage-9
    // HDR snapshot (`fr.prev_post_stage9_hdr`, containing sky, 4K clouds, 3.2 km blimp, glowing
    // cloud halo, and green/white harbor beacons!) — fixing both `far_rad_opt == None` (99% Far-SSR
    // wipeout on NEE-AT/Balanced/UltraPerf) and Stage-3-only pitch-black blimp in Reference!
    let use_prev_stage9 = super::arch2a_enabled()
        && engine.prev_post_stage9_valid
        && engine.prev_post_stage9_pre_exp > 1e-6;
    let use_prev_pt_rad = !super::arch2a_enabled()
        && engine.frame_index > 0
        && engine.prev_output_pre_exp > 1e-6;
    let has_far_ssr = scene_depth_opt.is_some()
        && (use_prev_stage9 || use_prev_pt_rad || far_rad_opt.is_some());
    let far_exp_ratio = if use_prev_stage9 {
        (pre_exp / engine.prev_post_stage9_pre_exp).clamp(0.25, 4.0)
    } else if use_prev_pt_rad {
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
        // Local 512B lights are built 100% on the GPU into `t_LiveReflLights[1025..]` (`t66`).
        // Here we only pack distant 92B LOD lights (`> 1 m`, e.g. 137.5 m dock pilings in `night-deck`).
        let lod_shift = snap.lod_lights_copy_eye.and_then(|ce| {
            let s = [ce[0] - eye_world[0], ce[1] - eye_world[1], ce[2] - eye_world[2]];
            let s2 = s[0] * s[0] + s[1] * s[1] + s[2] * s[2];
            (s2.is_finite() && s2 < 2500.0).then_some(s)
        });
        scratch.water_lights.clear();
        let water_lights = &mut scratch.water_lights;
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
            let inv_rmax_sq = 1.0 / (ll.range * ll.range).max(0.25);
            let col = ll.color_intensity.map(|v| (v * pre_exp).clamp(0.0, 1.0e9));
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
    // Keep water reflection firefly cap above bright 35+ HDR distant boat/blimp lights (`night-deck`)
    // so Stage-4+ harbor coronas are never clipped before temporal resolve (retail clamps at 65408).
    let ff_thresh: f32 = (300.0f32 / eff_post_exp).clamp(300.0, 4000.0);

    let cur_presented = super::bridge::presented_frame();
    // BUG-51: Key water reflection ping-pong on `carry.frame_idx` (monotonic per recorded frame)
    // instead of `presented_frame()`, which froze ping-pong whenever 2 frames pipelined ahead!
    let cur_water_frame = engine
        .stage3_carry
        .back()
        .map_or(cur_presented, |c| u64::from(c.frame_idx));
    let new_water_frame = engine.water_refl_last_frame != cur_water_frame;
    if new_water_frame && engine.water_refl_hist_valid {
        engine.water_refl_hist_ping = !engine.water_refl_hist_ping;
    }
    let prev_w_hist_idx = usize::from(engine.water_refl_hist_ping);
    let curr_w_hist_idx = 1usize - prev_w_hist_idx;
    let has_water_hist = engine.water_refl_hist_valid
        && mode != Mode::Reference
        && engine.water_refl_prev_view.is_some();
    let water_hist_exp_ratio = if has_water_hist && engine.water_refl_prev_pre_exp > 1e-6 {
        (pre_exp / engine.water_refl_prev_pre_exp).clamp(0.25, 4.0)
    } else {
        1.0
    };

    let prev_src_view = engine.water_refl_prev_view.or(engine.prev_view);
    let prev_src_eye = if engine.water_refl_prev_view.is_some() {
        engine.water_refl_prev_eye
    } else {
        engine.prev_camera_pos
    };
    let has_prev_water_view = (use_prev_stage9 || use_prev_pt_rad || has_water_hist) && prev_src_view.is_some();
    let mut prev_water_view = prev_src_view.unwrap_or(cur_view);
    if has_prev_water_view {
        let dcam = [
            eye_world[0] - prev_src_eye[0],
            eye_world[1] - prev_src_eye[1],
            eye_world[2] - prev_src_eye[2],
        ];
        prev_water_view.mat_world_to_view = shift_world_to_view(&prev_water_view.mat_world_to_view, dcam);
        prev_water_view.mat_world_to_clip = mat_mul(&prev_water_view.mat_world_to_view, &prev_water_view.mat_view_to_clip);
        let mut prev_proj_no_jit = prev_water_view.mat_view_to_clip;
        prev_proj_no_jit[2][0] = 0.0;
        prev_proj_no_jit[2][1] = 0.0;
        prev_water_view.mat_world_to_clip_no_offset = mat_mul(&prev_water_view.mat_world_to_view, &prev_proj_no_jit);
    }
    if new_water_frame {
        engine.water_refl_last_frame = cur_water_frame;
        engine.water_refl_prev_view = Some(cur_view);
        engine.water_refl_prev_eye = eye_world;
        engine.water_refl_prev_pre_exp = pre_exp;
        engine.water_refl_hist_valid = true;
    }
    engine.water_hit_t_written_frame = cur_water_frame;

    let mut cb = SampleConstants::default();
    cb.view = cur_view;
    cb.previous_view = prev_water_view;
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
    let uav_out_off = mat_off + MAT_TABLES_COUNT;
    if !engine.water_ring_static_init[ring] {
        for i in 0..super::root_sig::SRV_TABLE_COUNT {
            write_null_raw_srv(device, slot_cpu(i));
        }
        for u in 0..super::root_sig::UAV_OUT_COUNT {
            write_null_uav_tex2d(device, DXGI_FORMAT_R16_UINT, slot_cpu(uav_out_off + u));
        }
        for i in 0..MAT_TABLES_COUNT {
            if i == 8 || i == 10 || i == 11 || i == 18 {
                write_null_tex2d_srv(device, slot_cpu(mat_off + i));
            } else if i == 12 {
                write_null_tex3d_srv_fmt(device, DXGI_FORMAT_R16_FLOAT, slot_cpu(mat_off + i));
            } else if i == 13 || i == 14 {
                write_null_tex3d_srv(device, slot_cpu(mat_off + i));
            } else if i == 9 {
                let null_u2 = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32G32_UINT,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
                    },
                };
                // SAFETY: valid device and descriptor heap slot.
                unsafe { device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&null_u2), slot_cpu(mat_off + i)) };
            } else if i == 17 {
                write_struct_srv(
                    device,
                    &engine.lights_baker.compact_refl_lights,
                    0,
                    super::lights_baker::COMPACT_REFL_LIGHTS_ELEMS,
                    16,
                    slot_cpu(mat_off + 17),
                );
            } else {
                write_null_raw_srv(device, slot_cpu(mat_off + i));
            }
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
        write_null_uav_tex2d(device, DXGI_FORMAT_R32_FLOAT, slot_cpu(uav_off + 6));
        engine.water_ring_static_init[ring] = true;
    }
    write_tlas_srv(device, tlas.tlas_gpu, slot_cpu(0));
    tlas.keep_on(list);
    list.keep(&engine.lights_baker.compact_refl_lights);
    if let Some(ref routing) = snap.routing {
        write_raw_srv(device, &routing.resource, routing.offset, routing.size, slot_cpu(1));
        list.keep(&routing.resource);
    } else {
        write_null_raw_srv(device, slot_cpu(1));
    }
    if let Some(ref inst_buf) = tlas.instance_descs {
        write_raw_srv(
            device,
            &inst_buf.resource,
            inst_buf.offset,
            inst_buf.size.min(u64::from(tlas.instance_count.max(1)) * 64),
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
    write_tex2d_srv(device, &fr.water_refl_hist[prev_w_hist_idx], DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(20));
    write_tex2d_srv(device, &fr.water_depth_hist[prev_w_hist_idx], DXGI_FORMAT_R32_FLOAT, slot_cpu(34));
    if use_prev_stage9 {
        write_tex2d_srv(device, &fr.prev_post_stage9_hdr, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(28));
    } else if use_prev_pt_rad {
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
    if let Some(ref fg) = water_frame_gpu {
        write_raw_srv(device, &fg.buffer, fg.offset, u64::from(fg.size), slot_cpu(41));
        list.keep(&fg.buffer);
    } else {
        write_null_raw_srv(device, slot_cpu(41));
    }
    write_null_tex2d_srv(device, slot_cpu(42));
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
        if let Some(far_gpu) = super::bridge::tlas::latest_far_top_level_gpu() {
            write_tlas_srv(device, far_gpu, slot_cpu(mat_off + 7));
        } else {
            write_tlas_srv(device, tlas.tlas_gpu, slot_cpu(mat_off + 7));
        }
    }

    write_tex2d_uav(device, &fr.water_refl_hist[curr_w_hist_idx], DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(uav_off + 0));
    write_tex2d_uav(device, water_refl_uav, DXGI_FORMAT_R32_UINT, slot_cpu(uav_off + 3));
    write_tex2d_uav(device, &fr.water_hit_t, DXGI_FORMAT_R16_FLOAT, slot_cpu(uav_off + 4));
    write_tex2d_uav(device, &fr.water_depth_hist[curr_w_hist_idx], DXGI_FORMAT_R32_FLOAT, slot_cpu(uav_off + 6));
    write_tex2d_uav(device, &fr.water_hit_inst, DXGI_FORMAT_R16_UINT, slot_cpu(uav_out_off + 3));

    let water_mat_strides = snap.stage2_mat_tables.packed_strides();
    let has_far_tlas = super::bridge::tlas::has_far_top_level();
    // Under Arch 2A, `V2WaterSunShadowCS` populates GTA VI's native half-res `t81` (`960x544`)
    // with exact Near+Far TLAS sun visibility + cloud shadow so `PS_ResolveDeferred_0` evaluates
    // clean post-blur analytical Beckmann sun specular — NEVER inject 600.0 sunSpec into pre-blur `t77`!
    let arch2a_sun_spec = false;
    let bridge_flags = (u32::from(mode == Mode::Reference) << 4)
        | (u32::from(has_far_tlas) << 13)
        | (u32::from(has_prev_water_view) << 15)
        | (u32::from(arch2a_sun_spec) << 16)
        | (u32::from(has_water_hist) << 20)
        | (u32::from(water_frame_gpu.is_some()) << 21)
        | (1u32 << 27); // BUG-51: `u_ReflHitInst` (`u3`) bound for mirrored reflected-object SpecMV
    let mini: [u32; 16] = [
        0, water_mat_strides[0], water_mat_strides[1], water_mat_strides[2],
        water_hist_exp_ratio.to_bits(), 0, 0, 0,
        view_heap.count(), inst_offset_count, bridge_flags, water_rough_bias.to_bits(),
        0, 0, 0, 0,
    ];

    super::bridge::cardzone_own(list, "layer: RTXPT v2 WaterRefl");
    if !super::freeze::is_frozen() && list.list_name() != 0 {
        let seen_cpu_start = view_heap.cpu(0).ptr;
        let seen_inc = view_heap.cpu(1).ptr - seen_cpu_start;
        frame_inputs::register_submit_patch(
            list.list_name(),
            frame_inputs::SubmitPatchTarget {
                device: device.clone(),
                seen_cpu_start,
                seen_inc,
                base_slot,
                srv_off: 0,
                mat_tables_off: mat_off,
                patch_shadow_cards: true,
                patch_inv_pre_exp: false,
                local_srv_base: None,
                patch_live_lights: false,
                fallback_cube: engine.persistent.fallback_cube.clone(),
                omm_patches: Vec::new(),
            },
        );
    }
    list.keep(water_refl_uav);
    // SAFETY: open command list, live resources, valid heap and pipeline.
    unsafe {
        let mut pre_b = Vec::with_capacity(5);
        pre_b.push(transition(
            &fr.water_hit_t,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        ));
        pre_b.push(transition(
            &fr.water_hit_inst,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        ));
        pre_b.push(transition(
            &fr.water_refl_hist[curr_w_hist_idx],
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        ));
        pre_b.push(transition(
            &fr.water_depth_hist[curr_w_hist_idx],
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        ));
        if use_prev_pt_rad {
            pre_b.push(transition(
                &fr.output_color,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            ));
        }
        super::bridge::emit_enhanced_from_legacy(list, &pre_b);
        list.raw().SetDescriptorHeaps(&[Some(view_heap.raw().clone())]);
        list.raw().SetComputeRootSignature(&engine.pipelines.global_rs);
        list.raw().SetComputeRootConstantBufferView(RP_SAMPLE_CBV, cb_gpu);
        list.raw().SetComputeRoot32BitConstants(RP_MINI_CONSTS, 16, mini.as_ptr().cast(), 0);
        list.raw().SetComputeRootDescriptorTable(RP_SRV_TABLE, view_heap.gpu_handle(base_slot));
        list.raw().SetComputeRootDescriptorTable(RP_UAV_OUT, view_heap.gpu_handle(base_slot + uav_out_off));
        list.raw().SetComputeRootDescriptorTable(RP_UAV_PROBE, view_heap.gpu_handle(base_slot + uav_off));
        list.raw().SetComputeRootDescriptorTable(RP_MAT_TABLES, view_heap.gpu_handle(base_slot + mat_off));
        list.raw().SetPipelineState(&engine.pipelines.water_refl);
        list.raw().Dispatch(render[0].div_ceil(8), render[1].div_ceil(8), 1);
        let mut post_b = Vec::with_capacity(6);
        post_b.push(uav_barrier(water_refl_uav));
        post_b.push(transition(
            &fr.water_hit_t,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        ));
        post_b.push(transition(
            &fr.water_hit_inst,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        ));
        post_b.push(transition(
            &fr.water_refl_hist[curr_w_hist_idx],
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        ));
        post_b.push(transition(
            &fr.water_depth_hist[curr_w_hist_idx],
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        ));
        if use_prev_pt_rad {
            post_b.push(transition(
                &fr.output_color,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            ));
        }
        super::bridge::emit_enhanced_from_legacy(list, &post_b);
    }
    
    let mut sun_kept = Vec::with_capacity(8);
    sun_kept.push(water_tex);
    sun_kept.push(water_depth);
    if let Some(ref routing) = snap.routing { sun_kept.push(routing.resource.clone()); }
    if let Some(ref attrs) = snap.attributes { sun_kept.push(attrs.resource.clone()); }
    if let Some(ref cards) = snap.shadow_cards { sun_kept.push(cards.resource.clone()); }
    if let Some(ref cs_tex) = snap.cloud_shadow { sun_kept.push(cs_tex.clone()); }
    engine.last_water_sun_ctx = Some(WaterSunShadowCtx {
        frame: cur_presented,
        view_heap_ptr,
        base_slot,
        cb_gpu,
        mini,
        kept: sun_kept,
    });
    list.hold(Box::new(tlas));
    true
}

/// Populates GTA VI's native half-res water sun-shadow mask `t81` (`960x544 R8G8_UNORM`) right
/// before `PS_ResolveDeferred_0` draws using exact Near+Far TLAS sun visibility + cloud shadow
/// (`t81.r = geoSunVis * cloudTrans`, `t81.g = cloudTrans`), eliminating pre-blur `t77` glint grain!
pub(crate) fn record_water_sun_shadow(
    list: &HostList,
    target_uav: &ID3D12Resource,
    desc: &D3D12_RESOURCE_DESC,
) -> bool {
    if !super::is_enabled() || !super::arch2a_enabled() {
        return false;
    }
    let uav_fmt = match desc.Format {
        DXGI_FORMAT_R8G8_UNORM | DXGI_FORMAT_R8G8_TYPELESS => DXGI_FORMAT_R8G8_UNORM,
        DXGI_FORMAT_R16G16_FLOAT | DXGI_FORMAT_R16G16_TYPELESS => DXGI_FORMAT_R16G16_FLOAT,
        DXGI_FORMAT_R16G16_UNORM => DXGI_FORMAT_R16G16_UNORM,
        _ => return false,
    };
    let half_w = desc.Width as u32;
    let half_h = desc.Height;
    if half_w == 0 || half_h == 0 || desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D {
        return false;
    }
    let device = list.device();
    let Some(engine_lock) = ENGINE.get() else { return false };
    let mut guard = engine_lock.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(engine) = guard.as_mut() else { return false };
    let cur_frame = super::bridge::presented_frame();
    let Some(ctx) = engine.last_water_sun_ctx.as_ref() else { return false };
    if cur_frame.saturating_sub(ctx.frame) > 2 {
        return false;
    }
    let Some((cur_heap_ptr, view_heap)) = Some((list.views().seen_heap().as_raw() as usize, super::bridge::V2Heap::new(list.views()))) else { return false };
    if cur_heap_ptr != ctx.view_heap_ptr {
        return false;
    }
    let uav_off = super::root_sig::SRV_TABLE_COUNT;
    let mat_off = uav_off + super::root_sig::UAV_PROBE_COUNT;
    write_tex2d_uav(device, target_uav, uav_fmt, view_heap.cpu(ctx.base_slot + uav_off + 5));
    let mut mini = ctx.mini;
    mini[4] = half_w;
    mini[5] = half_h;
    for r in &ctx.kept {
        list.keep(r);
    }
    list.keep(target_uav);
    if let Some(tlas) = super::bridge::tlas::latest_top_level() {
        tlas.keep_on(list);
        list.hold(Box::new(tlas));
    }
    super::bridge::cardzone_own(list, "layer: RTXPT v2 WaterSunShadow");
    // SAFETY: open command list, live resources, valid heap and pipeline, target in UAV state.
    unsafe {
        list.raw().SetDescriptorHeaps(&[Some(view_heap.raw().clone())]);
        list.raw().SetComputeRootSignature(&engine.pipelines.global_rs);
        list.raw().SetComputeRootConstantBufferView(RP_SAMPLE_CBV, ctx.cb_gpu);
        list.raw().SetComputeRoot32BitConstants(RP_MINI_CONSTS, 16, mini.as_ptr().cast(), 0);
        list.raw().SetComputeRootDescriptorTable(RP_SRV_TABLE, view_heap.gpu_handle(ctx.base_slot));
        list.raw().SetComputeRootDescriptorTable(RP_UAV_PROBE, view_heap.gpu_handle(ctx.base_slot + uav_off));
        list.raw().SetComputeRootDescriptorTable(RP_MAT_TABLES, view_heap.gpu_handle(ctx.base_slot + mat_off));
        list.raw().SetPipelineState(&engine.pipelines.water_sun_shadow);
        list.raw().Dispatch(half_w.div_ceil(8), half_h.div_ceil(8), 1);
        super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(target_uav)]);
    }
    
    true
}

/// Runs RTXPT v2's native DXR 1.2 Hardware OMM path-traced forward glass reflection shader
/// (`V2GlassReflCS`) directly in place of GTA VI's skipped `1069ceb574bc92ca` alpha reflection pass
/// under Arch 2A, writing RGB9E5 reflections into `glass_refl_uav` (`u31`, `R32_UINT`).
pub(crate) fn record_glass_reflections(
    list: &HostList,
    glass_refl_uav: &ID3D12Resource,
) -> bool {
    let mode = super::mode();
    if mode == Mode::Off || !super::arch2a_enabled() || super::skip_rage_rt_mode() == 0 {
        return false;
    }
    let device = list.device();
    let Some(engine_lock) = ENGINE.get() else { return false };
    let mut guard = engine_lock.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(engine) = guard.as_mut() else { return false };
    let Some(fr) = engine.frame_res.as_ref() else { return false };
    let render = fr.size;
    // SAFETY: live D3D12 resource from `draw.rs`.
    let uav_desc = unsafe { glass_refl_uav.GetDesc() };
    if uav_desc.Width as u32 != render[0] || uav_desc.Height != render[1] {
        return false;
    }
    let Some(glass_layer) = rr::glass::latest_layer(6, render) else {
        return false;
    };
    // BUG-51: Source active Frame-N camera from `stage3_carry.back()` instead of racy `rr::latest_view`.
    let Some(view) = engine
        .stage3_carry
        .back()
        .filter(|c| c.render == render)
        .map(|c| c.view)
        .or_else(|| rr::latest_view(render))
    else {
        return false;
    };
    let Some(tlas) = super::bridge::tlas::latest_top_level() else {
        return false;
    };
    let Some((view_heap_ptr, view_heap)) = Some((list.views().seen_heap().as_raw() as usize, super::bridge::V2Heap::new(list.views()))) else {
        return false;
    };

    let snap = frame_inputs::latest_snapshot();
    const GLASS_PASS_DESCS: u32 = super::root_sig::SRV_TABLE_COUNT
        + super::root_sig::UAV_PROBE_COUNT
        + MAT_TABLES_COUNT
        + super::root_sig::UAV_OUT_COUNT;
    if engine.glass_ring_view_heap_ptr != view_heap_ptr {
        let total = GLASS_PASS_DESCS * (RING_SLOTS as u32);
        let Some(block_base) = view_heap.dynamic(total) else {
            return false;
        };
        if engine.glass_ring_view_heap_ptr != 0
            { view_heap.release(engine.glass_ring_base_slots[0], total);
        }
        engine.glass_ring_view_heap_ptr = view_heap_ptr;
        engine.glass_ring_base_slots = std::array::from_fn(|i| block_base + (i as u32) * GLASS_PASS_DESCS);
        engine.glass_ring_static_init = [false; RING_SLOTS];
    }
    let glass_idx = engine.glass_frame_index;
    engine.glass_frame_index = engine.glass_frame_index.wrapping_add(1);
    let ring = (glass_idx as usize) % RING_SLOTS;
    let base_slot = engine.glass_ring_base_slots[ring];
    let (cur_view, mut cam_data, eye_world) = build_view_and_camera(&view, render);
    // BUG-13: Pass live retail GTA VI secondary-bounce RTGI direct-sun & emissive scales
    // (`75aa1158:0034cc..003bc4`: `s48[+0x710] * (s61[+0xB4]/s61[+0x54]) * 0.81`) to `V2ClosestHit`
    // (`pathVertexIndex >= 2`) via unused `PathTracerCameraData._padding1/_padding2` (primary vertex 1
    // in `V2RayGen` stays 1.00x untouched!).
    cam_data._padding1 = if snap.has_rt_sun_bounce_scale {
        snap.rt_sun_bounce_scale
    } else {
        1.0
    };
    cam_data._padding2 = if snap.has_rt_emissive_scale {
        snap.rt_emissive_scale
    } else {
        1.0
    };

    let inv_pre_exp = if snap.inv_pre_exposure_val > 1e-4 { snap.inv_pre_exposure_val } else { 1.0 };
    let pre_exp = 1.0 / inv_pre_exp;
    let cloud_active = snap.cloud_shadow.is_some() && snap.cloud_shadow_params.valid;
    let sky_xform = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];
    let rage_sky_cube_to_si = if snap.sky_cube_inv_scale > 0.01 { snap.sky_cube_inv_scale } else { 8.0 };
    let sky_global = if snap.sky_global_scale > 0.0 && snap.sky_global_scale.is_finite() {
        snap.sky_global_scale
    } else {
        1.0
    };
    let sky_scale = rage_sky_cube_to_si * pre_exp * sky_global;
    let sky_enabled = if snap.sky_cube.is_some() { 1.0 } else { 0.0 };

    let (sun_dir_4, sun_irrad_4) = {
        let sr = snap.sun_dir_to;
        let sl = (sr[0] * sr[0] + sr[1] * sr[1] + sr[2] * sr[2]).sqrt();
        if snap.sun_valid && sl > 1e-4 && snap.sun_radiance_si.iter().any(|&v| v > 1.0) {
            let sd = [sr[0] / sl, sr[1] / sl, sr[2] / sl];
            let half_ang = snap.sun_half_angle_rad.clamp(0.00465, 0.05);
            let trans = if snap.sun_trans_rgb.iter().any(|&v| v > 1e-4) { snap.sun_trans_rgb } else { [1.0; 3] };
            let irrad = [
                (snap.sun_radiance_si[0] * trans[0] * pre_exp).max(0.0),
                (snap.sun_radiance_si[1] * trans[1] * pre_exp).max(0.0),
                (snap.sun_radiance_si[2] * trans[2] * pre_exp).max(0.0),
            ];
            ([sd[0], sd[1], sd[2], half_ang], [irrad[0], irrad[1], irrad[2], 1.0])
        } else {
            ([0.0, 0.0, 1.0, 0.005], [0.0, 0.0, 0.0, 0.0])
        }
    };

    let scratch = &mut engine.light_scratch;
    scratch.water_params.clear();
    let gparams = &mut scratch.water_params;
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
        gparams.extend_from_slice(&[
            rows[0][0], rows[0][1], rows[0][2], rows[0][3],
            rows[1][0], rows[1][1], rows[1][2], rows[1][3],
            rows[2][0], rows[2][1], rows[2][2], rows[2][3],
            cs.fallback, cs.min_shadow, 1.0, 1.0,
            sun_dir_4[0], sun_dir_4[1], sun_dir_4[2], sun_dir_4[3],
            sun_irrad_4[0], sun_irrad_4[1], sun_irrad_4[2], sun_irrad_4[3],
        ]);
    } else {
        gparams.extend_from_slice(&[
            0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0,
            1.0, 0.0, 0.0, 1.0,
            sun_dir_4[0], sun_dir_4[1], sun_dir_4[2], sun_dir_4[3],
            sun_irrad_4[0], sun_irrad_4[1], sun_irrad_4[2], sun_irrad_4[3],
        ]);
    }
    let header_idx = gparams.len();
    let glass_int_tint = if snap.has_interior_sky_tint {
        snap.interior_sky_tint
    } else {
        [1.0, 1.0, 1.0]
    };
    gparams.extend_from_slice(&[0.0, glass_int_tint[0], glass_int_tint[1], glass_int_tint[2]]);
    // In ALL modes (including ReSTIR DI/GI & ReSTIR PT), `V2GlassReflCS` reads 100% GPU-built
    // Frame-N local lights directly from `t_LiveReflLights[513..]` (`t66`) with exact
    // `clipIdxPlusOne = s + 1`, zero CPU readback, and zero `glass_clip_lookup` matching!
    gparams[header_idx] = f32::from_bits(0u32);
    // Append live `5dc3b25986622949` ocean optical parameters (`cb27` near/far bounds + `cb14`
    // `scale_s/scale_t/flags/ovr/g_rgb`, 7x float4) right after the packed glass lights so
    // `V2GlassReflCS` evaluates exact retail underwater seabed transparency & Leonida scattering!
    let wo = &snap.water_optics;
    let has_water_optics = wo.valid;
    let has_water_opt_maps = wo.valid
        && wo.near_s.is_some()
        && wo.far_s.is_some()
        && wo.near_t.is_some()
        && wo.far_t.is_some();
    let cb14_gpu_shift_bytes: u32 = wo
        .cb14_gpu
        .as_ref()
        .map_or(0, |b| (b.offset & 15) as u32);
    let has_cb14_gpu: u32 = u32::from(wo.cb14_gpu.is_some());
    if has_water_optics {
        gparams.extend_from_slice(&[
            wo.far_bounds[0], wo.far_bounds[1], wo.far_bounds[2], wo.far_bounds[3],
            wo.near_bounds[0], wo.near_bounds[1], wo.near_bounds[2], wo.near_bounds[3],
            wo.scale_s[0], wo.scale_s[1], wo.scale_s[2], f32::from_bits(wo.flags),
            wo.scale_t[0], wo.scale_t[1], wo.scale_t[2], wo.ovr_blend,
            wo.ovr_s[0], wo.ovr_s[1], wo.ovr_s[2], wo.g_rgb[0],
            wo.ovr_t[0], wo.ovr_t[1], wo.ovr_t[2], wo.g_rgb[1],
            wo.g_rgb[2],
            if has_water_opt_maps { 1.0 } else { 0.0 },
            f32::from_bits(cb14_gpu_shift_bytes),
            f32::from_bits(has_cb14_gpu),
        ]);
    }
    let (cloud_params_off, cloud_params_count) = engine.persistent.write_glass_cloud_params(ring, gparams);

    let carry_sharc = engine.stage3_carry.back().map(|c| c.sharc);
    let carry_ff = engine.stage3_carry.back().map_or(40.0, |c| c.ff_threshold.max(10.0));
    let carry_gray_luma = engine.stage3_carry.back().map_or(0.18, |c| c.gray_luma.clamp(0.02, 50.0));
    let carry_stencil = engine.stage3_carry.back().and_then(|c| c.gbuf_stencil.clone());
    let carry_int_mask = engine.stage3_carry.back().and_then(|c| c.gbuf_interior_mask.clone());
    let carry_depth = engine.stage3_carry.back().and_then(|c| c.primary_depth.clone());
    let carry_frame_key = engine.stage3_carry.back().map_or_else(|| super::bridge::presented_frame(), |c| u64::from(c.frame_idx));
    let has_glass_ssr = carry_depth.is_some()
        && engine.prev_post_stage9_valid
        && engine.prev_post_stage9_pre_exp > 1e-6
        && engine.frame_res.as_ref().is_some_and(|fr| fr.size == render);
    let glass_ssr_exp_ratio = if has_glass_ssr {
        (pre_exp / engine.prev_post_stage9_pre_exp).clamp(0.25, 4.0)
    } else {
        1.0
    };

    // Dedicated ping-pong temporal EMA state for `V2GlassReflCS`: guard flips on `carry.frame_idx`
    // (unique per recorded frame even when 2 frames record ahead of 1 `present()`, while keeping
    // GTA VI's dual `[80, 88]` alpha-resolve calls on the same frame sharing identical history!).
    let cur_frame = carry_frame_key;
    let new_glass_frame = cur_frame != engine.glass_refl_last_frame;
    if new_glass_frame && engine.glass_refl_hist_valid {
        engine.glass_refl_hist_ping = !engine.glass_refl_hist_ping;
    }
    let prev_hist_idx = usize::from(engine.glass_refl_hist_ping);
    let curr_hist_idx = 1 - prev_hist_idx;
    let has_glass_refl_hist = engine.glass_refl_hist_valid
        && engine.glass_refl_prev_view.is_some()
        && mode != Mode::Reference;
    let exp_ratio = if has_glass_refl_hist && engine.glass_refl_prev_pre_exp > 1e-6 {
        (pre_exp / engine.glass_refl_prev_pre_exp).clamp(0.05, 20.0)
    } else {
        1.0
    };
    let mut prev_glass_view = cur_view;
    if has_glass_refl_hist && let Some(pv) = engine.glass_refl_prev_view {
        let gdelta = [
            eye_world[0] - engine.glass_refl_prev_eye[0],
            eye_world[1] - engine.glass_refl_prev_eye[1],
            eye_world[2] - engine.glass_refl_prev_eye[2],
        ];
        let mut shifted = pv;
        shifted.mat_world_to_view = shift_world_to_view(&pv.mat_world_to_view, gdelta);
        shifted.mat_world_to_clip = mat_mul(&shifted.mat_world_to_view, &shifted.mat_view_to_clip);
        let mut prev_proj_no_jit = shifted.mat_view_to_clip;
        prev_proj_no_jit[2][0] = 0.0;
        prev_proj_no_jit[2][1] = 0.0;
        shifted.mat_world_to_clip_no_offset = mat_mul(&shifted.mat_world_to_view, &prev_proj_no_jit);
        prev_glass_view = shifted;
    }
    let glass_refl_age = engine.glass_refl_hist_age;
    if new_glass_frame {
        engine.glass_refl_prev_view = Some(cur_view);
        engine.glass_refl_prev_eye = eye_world;
        engine.glass_refl_prev_pre_exp = pre_exp;
        engine.glass_refl_hist_valid = true;
        engine.glass_refl_hist_age = engine.glass_refl_hist_age.saturating_add(1);
        engine.glass_refl_last_frame = cur_frame;
    }
    engine.glass_hit_t_written_frame = cur_frame;

    let mut cb = SampleConstants {
        view: cur_view,
        previous_view: prev_glass_view,
        env_map_scene_params: EnvMapSceneParams {
            transform: sky_xform,
            inv_transform: sky_xform,
            color_multiplier: [sky_scale, sky_scale, sky_scale],
            enabled: sky_enabled,
        },
        ..SampleConstants::default()
    };
    cb.pt_consts.camera = cam_data;
    cb.pt_consts.image_width = render[0];
    cb.pt_consts.image_height = render[1];
    cb.pt_consts.frame_index = glass_idx;
    cb.pt_consts.firefly_filter_threshold = carry_ff;
    // BUG-29b: Pass live Stage-3 `pre_exposed_gray_luminance` into `V2GlassReflCS` so indoor
    // Bounce-2 GI, portal-sky escape, SSR, and temporal EMA caps scale to real indoor exposure
    // instead of falling back to `0.0 -> 1.5f` (30x-150x brighter than dark terrarium ambient!).
    cb.pt_consts.pre_exposed_gray_luminance = carry_gray_luma;
    let has_glass_sharc = if let Some(sharc_c) = carry_sharc {
        cb.pt_consts.sharc = sharc_c;
        sharc_c.entries_num > 0 && mode != Mode::Reference
    } else {
        false
    };
    let cb_gpu = engine.persistent.write_glass_cb(ring, &cb);

    let slot_cpu = |off: u32| view_heap.cpu(base_slot + off);
    let uav_off = super::root_sig::SRV_TABLE_COUNT;
    let mat_off = uav_off + super::root_sig::UAV_PROBE_COUNT;
    let uav_out_off = mat_off + MAT_TABLES_COUNT;
    if !engine.glass_ring_static_init[ring] {
        for s in 0..super::root_sig::SRV_TABLE_COUNT {
            write_null_raw_srv(device, slot_cpu(s));
        }
        for u in 0..super::root_sig::UAV_OUT_COUNT {
            write_null_uav_tex2d(device, DXGI_FORMAT_R16_UINT, slot_cpu(uav_out_off + u));
        }
        for u in 0..super::root_sig::UAV_PROBE_COUNT {
            write_null_uav_buf(device, slot_cpu(uav_off + u));
        }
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
            // SAFETY: live probe buffer and valid heap slot; lets `V2GlassReflCS` read Stage-3's
            // already-computed `V2CamMloProbeCS` result at `u_ProbeBuffer[252]`.
            unsafe {
                device.CreateUnorderedAccessView(
                    &engine.persistent.probe_gpu,
                    None::<&ID3D12Resource>,
                    Some(&pdesc),
                    slot_cpu(uav_off + 2),
                );
            }
        }
        for m in 0..MAT_TABLES_COUNT {
            if m == 8 || m == 10 || m == 11 || m == 18 {
                write_null_tex2d_srv(device, slot_cpu(mat_off + m));
            } else if m == 12 {
                write_null_tex3d_srv_fmt(device, DXGI_FORMAT_R16_FLOAT, slot_cpu(mat_off + m));
            } else if m == 13 || m == 14 {
                write_null_tex3d_srv(device, slot_cpu(mat_off + m));
            } else if m == 9 {
                let null_u2 = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32G32_UINT,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
                    },
                };
                // SAFETY: valid device and descriptor heap slot.
                unsafe { device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&null_u2), slot_cpu(mat_off + m)) };
            } else if m == 17 {
                write_struct_srv(
                    device,
                    &engine.lights_baker.compact_refl_lights,
                    0,
                    super::lights_baker::COMPACT_REFL_LIGHTS_ELEMS,
                    16,
                    slot_cpu(mat_off + 17),
                );
            } else {
                write_null_raw_srv(device, slot_cpu(mat_off + m));
            }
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
        engine.glass_ring_static_init[ring] = true;
    }

    let mut inst_offset_count = 0u32;
    write_tlas_srv(device, tlas.tlas_gpu, slot_cpu(0));
    tlas.keep_on(list);
    list.keep(&engine.lights_baker.compact_refl_lights);
    if let Some(ref rt) = snap.routing {
        write_raw_srv(device, &rt.resource, rt.offset, rt.size, slot_cpu(1));
        list.keep(&rt.resource);
    } else {
        write_null_raw_srv(device, slot_cpu(1));
    }
    if let Some(ref inst_buf) = tlas.instance_descs {
        write_raw_srv(
            device,
            &inst_buf.resource,
            inst_buf.offset,
            inst_buf.size.min(u64::from(tlas.instance_count.max(1)) * 64),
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
    if let Some(ref pool) = tlas.positions_pool {
        // SAFETY: live positions pool buffer.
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
    let _ = engine.persistent.sync_material_sidecar(list, u64::from(glass_idx));
    if let Some(ref spm) = snap.studio_ped_mat {
        write_raw_srv(device, &spm.resource, spm.offset, spm.size, slot_cpu(9));
        list.keep(&spm.resource);
    } else {
        write_null_raw_srv(device, slot_cpu(9));
    }
    let cube = snap.sky_cube.as_ref().unwrap_or(&engine.persistent.fallback_cube);
    write_cube_srv(device, cube, slot_cpu(10));
    list.keep(cube);
    if has_glass_ssr
        && let Some(ref d_tex) = carry_depth
        && let Some(fr_ref) = engine.frame_res.as_ref()
    {
        // SAFETY: live opaque depth & Frame N-1 post-Stage-9 HDR textures for short-range tabletop SSR
        // (`4be59685cba35bdf` parity: reflects forward-glass soap bottles & `< 10 cm` props on tabletops!).
        let d_fmt = concrete_srv_format(unsafe { d_tex.GetDesc() }.Format);
        write_tex2d_srv(device, &fr_ref.prev_post_stage9_hdr, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(22));
        write_tex2d_srv(device, d_tex, d_fmt, slot_cpu(23));
        list.keep(d_tex);
        list.keep(&fr_ref.prev_post_stage9_hdr);
    } else {
        write_null_tex2d_srv(device, slot_cpu(22));
        write_null_tex2d_srv(device, slot_cpu(23));
    }
    let glass_hist_pair = engine.frame_res.as_ref().filter(|fr| fr.size == render).map(|fr| {
        (
            fr.glass_refl_hist[prev_hist_idx].clone(),
            fr.glass_depth_hist[prev_hist_idx].clone(),
            fr.glass_refl_hist[curr_hist_idx].clone(),
            fr.glass_depth_hist[curr_hist_idx].clone(),
        )
    });
    if let Some((ref prev_r, ref prev_d, _, _)) = glass_hist_pair {
        write_tex2d_srv(device, prev_r, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(28));
        write_tex2d_srv(device, prev_d, DXGI_FORMAT_R32_FLOAT, slot_cpu(32));
        list.keep(prev_r);
        list.keep(prev_d);
    } else {
        write_null_tex2d_srv(device, slot_cpu(28));
        write_null_tex2d_srv(device, slot_cpu(32));
    }
    if let Some(ref cs_tex) = snap.cloud_shadow {
        // SAFETY: live texture.
        let fmt = concrete_srv_format(unsafe { cs_tex.GetDesc().Format });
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
    // Bind GTA VI's 4 live world-space `5dc3b25986622949` ocean optical biome maps onto
    // `V2GlassReflCS`'s unused `Texture2D<float4>` slots (`t20` near_s, `t31` far_s,
    // `t42` near_t, `t57` far_t) so reflected shallow water renders exact retail seabed refraction!
    let bind_opt_map = |opt: &Option<ID3D12Resource>, slot: u32| {
        if let Some(tex) = opt {
            // SAFETY: live D3D12 texture descriptor query.
            let fmt = concrete_srv_format(unsafe { tex.GetDesc().Format });
            write_tex2d_srv(device, tex, fmt, slot_cpu(slot));
            list.keep(tex);
        } else {
            write_null_tex2d_srv(device, slot_cpu(slot));
        }
    };
    bind_opt_map(&wo.near_s, 20);
    bind_opt_map(&wo.far_s, 31);
    let glass_clips_count = engine.light_scratch.last_light_clips_count;
    if glass_clips_count > 0 {
        write_struct_srv(
            device,
            &engine.persistent.light_clips_gpu,
            0,
            glass_clips_count,
            std::mem::size_of::<RageLightClipData>() as u32,
            slot_cpu(33),
        );
        list.keep(&engine.persistent.light_clips_gpu);
    } else {
        write_null_raw_srv(device, slot_cpu(33));
    }
    write_tex2d_srv(device, &glass_layer, DXGI_FORMAT_R32G32_UINT, slot_cpu(35));
    list.keep(&glass_layer);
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
    if let Some(ref cb14) = wo.cb14_gpu {
        let _ = write_raw_srv_aligned(device, &cb14.resource, cb14.offset, cb14.size, slot_cpu(41));
        list.keep(&cb14.resource);
    } else {
        write_null_raw_srv(device, slot_cpu(41));
    }
    bind_opt_map(&wo.near_t, 42);
    bind_opt_map(&wo.far_t, mat_off + 8);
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
        if let Some(far_gpu) = super::bridge::tlas::latest_far_top_level_gpu() {
            write_tlas_srv(device, far_gpu, slot_cpu(mat_off + 7));
        } else {
            write_tlas_srv(device, tlas.tlas_gpu, slot_cpu(mat_off + 7));
        }
        if let Some(ref st_tex) = carry_stencil {
            let st_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_X32_TYPELESS_G8X24_UINT,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV {
                        MipLevels: 1,
                        PlaneSlice: 1,
                        ..Default::default()
                    },
                },
            };
            // SAFETY: live stencil texture and valid descriptor slot.
            unsafe { device.CreateShaderResourceView(Some(st_tex), Some(&st_srv), slot_cpu(mat_off + 9)) };
            list.keep(st_tex);
        }
        if let Some(ref im_tex) = carry_int_mask {
            // SAFETY: live interior mask texture.
            let fmt = concrete_srv_format(unsafe { im_tex.GetDesc().Format });
            write_tex2d_srv(device, im_tex, fmt, slot_cpu(mat_off + 10));
            list.keep(im_tex);
        }
    }

    // Patch TLAS/routing/instances/attributes/positions/sky/clouds/mat-tables in exact GPU submission
    // order (`on_list_submit`) so parallel recording threads never feed mismatched Frame N-1/N+1 buffers!
    if !super::freeze::is_frozen() && list.list_name() != 0 {
        let seen_cpu_start = view_heap.cpu(0).ptr;
        let seen_inc = view_heap.cpu(1).ptr - seen_cpu_start;
        frame_inputs::register_submit_patch(
            list.list_name(),
            frame_inputs::SubmitPatchTarget {
                device: device.clone(),
                seen_cpu_start,
                seen_inc,
                base_slot,
                srv_off: 0,
                mat_tables_off: mat_off,
                patch_shadow_cards: true,
                patch_inv_pre_exp: false,
                local_srv_base: None,
                patch_live_lights: false,
                fallback_cube: engine.persistent.fallback_cube.clone(),
                omm_patches: Vec::new(),
            },
        );
    }
    list.keep(&engine.persistent.probe_gpu);

    if let Some((_, _, ref curr_r, ref curr_d)) = glass_hist_pair {
        write_tex2d_uav(device, curr_r, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(uav_off + 0));
        write_tex2d_uav(device, curr_d, DXGI_FORMAT_R32_FLOAT, slot_cpu(uav_off + 6));
        list.keep(curr_r);
        list.keep(curr_d);
    } else {
        write_null_uav_tex2d(device, DXGI_FORMAT_R16G16B16A16_FLOAT, slot_cpu(uav_off + 0));
        write_null_uav_tex2d(device, DXGI_FORMAT_R32_FLOAT, slot_cpu(uav_off + 6));
    }
    write_tex2d_uav(device, glass_refl_uav, DXGI_FORMAT_R32_UINT, slot_cpu(uav_off + 3));
    let glass_hit_t_res = engine
        .frame_res
        .as_ref()
        .filter(|fr| fr.size == render)
        .map(|fr| (fr.glass_hit_t.clone(), fr.glass_hit_inst.clone()));
    if let Some((ref ght, ref ghi)) = glass_hit_t_res {
        write_tex2d_uav(device, ght, DXGI_FORMAT_R16_FLOAT, slot_cpu(uav_off + 4));
        write_tex2d_uav(device, ghi, DXGI_FORMAT_R16_UINT, slot_cpu(uav_out_off + 3));
        list.keep(ght);
        list.keep(ghi);
    } else {
        write_null_uav_tex2d(device, DXGI_FORMAT_R16_FLOAT, slot_cpu(uav_off + 4));
        write_null_uav_tex2d(device, DXGI_FORMAT_R16_UINT, slot_cpu(uav_out_off + 3));
    }

    let mat_strides = snap.stage2_mat_tables.packed_strides();
    let has_far_tlas = super::bridge::tlas::has_far_top_level();
    // Only enable the analytic ocean-plane intersection when live water is present in the scene
    // (prevents indoor kitchens/motels above Z=-2 from reflecting a fake blue ocean through floors!).
    let has_analytic_ocean = eye_world[2] > -2.0 && rr::water::latest_surface(6).is_some();
    let water_sec = if super::freeze::is_frozen() {
        *engine.water_frozen_sec.get_or_insert_with(|| engine.water_clock_start.elapsed().as_secs_f32())
    } else {
        engine.water_frozen_sec = None;
        engine.water_clock_start.elapsed().as_secs_f32()
    };
    let has_stage3_cam_mlo = engine.cam_mlo_probe_ready;
    let engine_cam_mlo = crate::engine::rtxpt_hooks::cam_in_mlo_room();
    let bridge_flags = (u32::from(mode == Mode::Reference) << 4)
        | (u32::from(has_analytic_ocean) << 10)
        | (u32::from(has_far_tlas) << 13)
        | (u32::from(carry_int_mask.is_some()) << 17)
        | (u32::from(carry_stencil.is_some()) << 18)
        | (u32::from(has_glass_sharc) << 19)
        | (u32::from(has_glass_refl_hist && glass_hist_pair.is_some()) << 20)
        | (u32::from(has_water_optics) << 21)
        | (1u32 << 22) // stride-4 packed glass lights with `t_RageLightClips` (`t33`) index
        | (u32::from(has_glass_ssr) << 23) // short-range tabletop SSR (`t22`=prev_post_stage9_hdr, `t23`=depth)
        | (u32::from(has_stage3_cam_mlo) << 24) // Stage-3 `V2CamMloProbeCS` result live at `u_ProbeBuffer[252]`
        | (u32::from(engine_cam_mlo.is_some()) << 25) // GTA VI `CPortalTracker` ground truth available
        | (u32::from(engine_cam_mlo == Some(true)) << 26) // GTA VI `CPortalTracker` `roomIdx > 0`
        | (u32::from(glass_hit_t_res.is_some()) << 27); // BUG-51: `u_ReflHitInst` (`u3`) bound
    let mini: [u32; 16] = [
        0, mat_strides[0], mat_strides[1], mat_strides[2],
        exp_ratio.to_bits(), glass_ssr_exp_ratio.to_bits(), glass_refl_age.min(0xFFFF), 0,
        view_heap.count(), inst_offset_count, bridge_flags, 0,
        (-eye_world[2]).to_bits(), eye_world[0].to_bits(), eye_world[1].to_bits(), water_sec.to_bits(),
    ];

    super::bridge::cardzone_own(list, "layer: RTXPT v2 GlassRefl");
    list.keep(glass_refl_uav);
    // SAFETY: open command list, live resources, valid heap and pipeline.
    unsafe {
        let mut pre_barriers: Vec<D3D12_RESOURCE_BARRIER> = Vec::with_capacity(3);
        if let Some((ref ght, _)) = glass_hit_t_res {
            pre_barriers.push(transition(
                ght,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            ));
        }
        if let Some((_, _, ref curr_r, ref curr_d)) = glass_hist_pair {
            pre_barriers.push(transition(
                curr_r,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            ));
            pre_barriers.push(transition(
                curr_d,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            ));
        }
        if !pre_barriers.is_empty() {
            super::bridge::emit_enhanced_from_legacy(list, &pre_barriers);
        }
        list.raw().SetDescriptorHeaps(&[Some(view_heap.raw().clone())]);
        list.raw().SetComputeRootSignature(&engine.pipelines.global_rs);
        list.raw().SetComputeRootConstantBufferView(RP_SAMPLE_CBV, cb_gpu);
        list.raw().SetComputeRoot32BitConstants(RP_MINI_CONSTS, 16, mini.as_ptr().cast(), 0);
        list.raw().SetComputeRootDescriptorTable(RP_SRV_TABLE, view_heap.gpu_handle(base_slot));
        list.raw().SetComputeRootDescriptorTable(RP_UAV_OUT, view_heap.gpu_handle(base_slot + uav_out_off));
        list.raw().SetComputeRootDescriptorTable(RP_UAV_PROBE, view_heap.gpu_handle(base_slot + uav_off));
        list.raw().SetComputeRootDescriptorTable(RP_MAT_TABLES, view_heap.gpu_handle(base_slot + mat_off));
        list.raw().SetPipelineState(&engine.pipelines.glass_refl);
        list.raw().Dispatch(render[0].div_ceil(8), render[1].div_ceil(8), 1);
        let mut post_barriers: Vec<D3D12_RESOURCE_BARRIER> = Vec::with_capacity(5);
        post_barriers.push(uav_barrier(glass_refl_uav));
        if let Some((ref ght, ref ghi)) = glass_hit_t_res {
            post_barriers.push(transition(
                ght,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            ));
            post_barriers.push(uav_barrier(ghi));
        }
        if let Some((_, _, ref curr_r, ref curr_d)) = glass_hist_pair {
            post_barriers.push(transition(
                curr_r,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            ));
            post_barriers.push(transition(
                curr_d,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            ));
        }
        super::bridge::emit_enhanced_from_legacy(list, &post_barriers);
    }
    
    list.hold(Box::new(tlas));
    true
}

const GLASS_TRANS_DESCS: u32 = 12; // t0..t4 (5 SRVs) + u0..u6 (7 UAVs)
const GLASS_TRANS_RING_SLOTS: u32 = 64;

fn alloc_glass_trans_slot(
    engine: &mut Engine,
    view_heap_ptr: usize,
    view_heap: &super::bridge::V2Heap<'_>,
) -> Option<u32> {
    if engine.glass_trans_ring_view_heap_ptr != view_heap_ptr {
        let total = GLASS_TRANS_DESCS * GLASS_TRANS_RING_SLOTS;
        let base = view_heap.dynamic(total)?;
        if engine.glass_trans_ring_view_heap_ptr != 0 { view_heap.release(engine.glass_trans_ring_base, total);
        }
        engine.glass_trans_ring_view_heap_ptr = view_heap_ptr;
        engine.glass_trans_ring_base = base;
        engine.glass_trans_ring_idx = 0;
    }
    let idx = engine.glass_trans_ring_idx % GLASS_TRANS_RING_SLOTS;
    engine.glass_trans_ring_idx = engine.glass_trans_ring_idx.wrapping_add(1);
    Some(engine.glass_trans_ring_base + idx * GLASS_TRANS_DESCS)
}

fn normalize_glass_trans_srv(
    res: &ID3D12Resource,
    opt: Option<D3D12_SHADER_RESOURCE_VIEW_DESC>,
) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    // SAFETY: live D3D12 resource.
    let rd = unsafe { res.GetDesc() };
    let mut d = match opt {
        Some(v) if v.ViewDimension == D3D12_SRV_DIMENSION_TEXTURE2D => v,
        _ => D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: rd.Format,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV {
                    MostDetailedMip: 0,
                    MipLevels: rd.MipLevels as u32,
                    PlaneSlice: 0,
                    ResourceMinLODClamp: 0.0,
                },
            },
        },
    };
    if d.Format == DXGI_FORMAT_UNKNOWN {
        d.Format = rd.Format;
    }
    d.Format = match d.Format {
        DXGI_FORMAT_D32_FLOAT | DXGI_FORMAT_R32_TYPELESS => DXGI_FORMAT_R32_FLOAT,
        DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R32G8X24_TYPELESS => {
            DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS
        }
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        other => other,
    };
    d
}

fn normalize_glass_trans_uav(
    res: &ID3D12Resource,
    opt: Option<D3D12_UNORDERED_ACCESS_VIEW_DESC>,
) -> D3D12_UNORDERED_ACCESS_VIEW_DESC {
    // SAFETY: live D3D12 resource.
    let rd = unsafe { res.GetDesc() };
    let mut d = match opt {
        Some(v) if v.ViewDimension == D3D12_UAV_DIMENSION_TEXTURE2D => v,
        _ => D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: rd.Format,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_UAV {
                    MipSlice: 0,
                    PlaneSlice: 0,
                },
            },
        },
    };
    if d.Format == DXGI_FORMAT_UNKNOWN {
        d.Format = rd.Format;
    }
    d.Format = match d.Format {
        DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
        other => other,
    };
    d
}

fn write_null_glass_trans_srv(device: &ID3D12Device, dst: D3D12_CPU_DESCRIPTOR_HANDLE, fmt: DXGI_FORMAT) {
    let d = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: fmt,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                PlaneSlice: 0,
                ResourceMinLODClamp: 0.0,
            },
        },
    };
    // SAFETY: valid CPU descriptor handle and null SRV desc.
    unsafe { device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&d), dst) };
}

fn write_null_tex2d_uav(device: &ID3D12Device, dst: D3D12_CPU_DESCRIPTOR_HANDLE) {
    let d = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV {
                MipSlice: 0,
                PlaneSlice: 0,
            },
        },
    };
    // SAFETY: valid CPU descriptor handle and null UAV desc.
    unsafe {
        device.CreateUnorderedAccessView(None::<&ID3D12Resource>, None::<&ID3D12Resource>, Some(&d), dst)
    };
}

/// Replaces GTA VI's Karis-weighted `2da4beb386509b77` (`CS_AlphTransmissionPrefilterMip_610a2fad`)
/// with an unbiased linear 6-mip prefilter (`V2GlassTransPrefilterMipCS`) under RTXPT v2 Arch 2A.
pub(crate) fn record_glass_trans_prefilter_mip(
    list: &HostList,
    src_color: (&ID3D12Resource, Option<D3D12_SHADER_RESOURCE_VIEW_DESC>),
    opaque_depth: (&ID3D12Resource, Option<D3D12_SHADER_RESOURCE_VIEW_DESC>),
    glass_depth: (&ID3D12Resource, Option<D3D12_SHADER_RESOURCE_VIEW_DESC>),
    mip_uavs: &[Option<(&ID3D12Resource, Option<D3D12_UNORDERED_ACCESS_VIEW_DESC>)>; 6],
) -> bool {
    if !super::is_enabled() || !super::arch2a_enabled() {
        return false;
    }
    let device = list.device();
    let Some(engine_lock) = ENGINE.get() else { return false };
    let mut guard = engine_lock.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(engine) = guard.as_mut() else { return false };
    let Some((view_heap_ptr, view_heap)) = Some((list.views().seen_heap().as_raw() as usize, super::bridge::V2Heap::new(list.views()))) else {
        return false;
    };
    let Some(base_slot) = alloc_glass_trans_slot(engine, view_heap_ptr, &view_heap) else {
        return false;
    };

    // SAFETY: live D3D12 resource.
    let base_desc = unsafe { mip_uavs[0].map_or(src_color.0, |(r, _)| r).GetDesc() };
    let w = base_desc.Width as u32;
    let h = base_desc.Height;
    if w == 0 || h == 0 {
        return false;
    }

    let srv0 = normalize_glass_trans_srv(src_color.0, src_color.1);
    let srv1 = normalize_glass_trans_srv(opaque_depth.0, opaque_depth.1);
    let srv2 = normalize_glass_trans_srv(glass_depth.0, glass_depth.1);
    // SAFETY: live resources and valid dynamic descriptor slots inside `view_heap`.
    unsafe {
        device.CreateShaderResourceView(src_color.0, Some(&srv0), view_heap.cpu(base_slot));
        device.CreateShaderResourceView(opaque_depth.0, Some(&srv1), view_heap.cpu(base_slot + 1));
        device.CreateShaderResourceView(glass_depth.0, Some(&srv2), view_heap.cpu(base_slot + 2));
    }
    list.keep(src_color.0);
    list.keep(opaque_depth.0);
    list.keep(glass_depth.0);

    let mip1_w = (w >> 1).max(1);
    let mip1_h = (h >> 1).max(1);
    let cur_pre_exp = engine
        .stage3_carry
        .back()
        .map_or(1.0f32, |c| c.pre_exp)
        .max(1e-6);
    let hist_pair = engine
        .frame_res
        .as_ref()
        .filter(|fr| fr.size == [w, h])
        .map(|fr| {
            let prev_idx = usize::from(engine.glass_trans_hist_ping);
            let curr_idx = 1 - prev_idx;
            (
                fr.glass_trans_hist[prev_idx].clone(),
                fr.glass_trans_hist[curr_idx].clone(),
                fr.motion_vectors.clone(),
            )
        });
    let mut hist_valid_u32 = 0u32;
    let mut exp_ratio = 1.0f32;
    let glass_trans_age = engine.glass_trans_hist_age;
    if let Some((ref prev_hist, ref curr_hist, ref mv_tex)) = hist_pair {
        write_tex2d_srv(device, prev_hist, DXGI_FORMAT_R16G16B16A16_FLOAT, view_heap.cpu(base_slot + 3));
        write_tex2d_srv(device, mv_tex, DXGI_FORMAT_R16G16_FLOAT, view_heap.cpu(base_slot + 4));
        write_tex2d_uav(device, curr_hist, DXGI_FORMAT_R16G16B16A16_FLOAT, view_heap.cpu(base_slot + 11));
        list.keep(prev_hist);
        list.keep(curr_hist);
        list.keep(mv_tex);
        if engine.glass_trans_hist_valid && engine.glass_trans_prev_pre_exp > 1e-6 {
            hist_valid_u32 = 1;
            exp_ratio = (cur_pre_exp / engine.glass_trans_prev_pre_exp).clamp(0.05, 20.0);
        }
        engine.glass_trans_hist_ping = !engine.glass_trans_hist_ping;
        engine.glass_trans_hist_valid = true;
        engine.glass_trans_hist_age = engine.glass_trans_hist_age.saturating_add(1);
        engine.glass_trans_prev_pre_exp = cur_pre_exp;
    } else {
        write_null_glass_trans_srv(device, view_heap.cpu(base_slot + 3), DXGI_FORMAT_R16G16B16A16_FLOAT);
        write_null_glass_trans_srv(device, view_heap.cpu(base_slot + 4), DXGI_FORMAT_R16G16_FLOAT);
        write_null_tex2d_uav(device, view_heap.cpu(base_slot + 11));
    }

    let mut mip_mask = 0u32;
    let mut barriers: Vec<D3D12_RESOURCE_BARRIER> = Vec::with_capacity(8);
    let mut seen_uav_ptrs: Vec<usize> = Vec::with_capacity(8);
    for (i, slot) in mip_uavs.iter().enumerate() {
        let dst_cpu = view_heap.cpu(base_slot + 5 + i as u32);
        if let Some((res, opt_uav)) = slot {
            let ud = normalize_glass_trans_uav(res, *opt_uav);
            // SAFETY: live resource and valid CPU handle.
            unsafe {
                device.CreateUnorderedAccessView(*res, None::<&ID3D12Resource>, Some(&ud), dst_cpu);
            }
            list.keep(*res);
            mip_mask |= 1u32 << (i as u32);
            let raw = res.as_raw() as usize;
            if !seen_uav_ptrs.contains(&raw) {
                seen_uav_ptrs.push(raw);
                barriers.push(uav_barrier(res));
            }
        } else {
            write_null_tex2d_uav(device, dst_cpu);
        }
    }
    if mip_mask == 0 {
        return false;
    }

    let eff_post_exp = engine
        .stage3_carry
        .back()
        .map_or(1.0f32, |c| {
            let te = if c.snap.title_exp_linear > 1e-6 { c.snap.title_exp_linear } else { 0.05 };
            (te / c.pre_exp.max(1e-6)).clamp(0.02, 20.0)
        });
    // BUG-45: Pack active subsampling divisor (`100=1x, 133=3/4x, 200=1/2x, 400=1/4x`) in lo16
    // and temporal history age in hi16 so `V2GlassTransPrefilterMipCS` reconstructs `[0,0,0]`
    // subsampling holes behind car taillights & converges in 4-6 frames instead of 40-60!
    let mode_now = super::mode();
    let sub_scale_u16: u32 = if mode_now == Mode::Reference {
        100
    } else {
        match super::active_preset_config(mode_now).sub_sampling {
            SubSamplingMode::Off => 100,
            SubSamplingMode::ThreeQuarters => 133,
            SubSamplingMode::Half => 200,
            SubSamplingMode::Quarter => 400,
        }
    };
    let sub_and_age = (sub_scale_u16 & 0xFFFF) | ((glass_trans_age.min(0xFFFF)) << 16);
    let consts = [w, h, 0u32, mip_mask, exp_ratio.to_bits(), hist_valid_u32, eff_post_exp.to_bits(), sub_and_age];
    super::bridge::cardzone_own(list, "layer: RTXPT v2 GlassTransPrefilterMip");
    // SAFETY: open command list, live heap, valid root signature and PSO.
    unsafe {
        if let Some((ref prev_hist, _, ref mv_tex)) = hist_pair {
            super::bridge::emit_enhanced_from_legacy(list, &[
                transition(
                    prev_hist,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                ),
                transition(
                    mv_tex,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                ),
            ]);
        }
        list.raw().SetDescriptorHeaps(&[Some(view_heap.raw().clone())]);
        list.raw().SetComputeRootSignature(&engine.pipelines.glass_trans_rs);
        list.raw().SetComputeRoot32BitConstants(0, 8, consts.as_ptr().cast(), 0);
        list.raw().SetComputeRootDescriptorTable(1, view_heap.gpu_handle(base_slot));
        list.raw().SetComputeRootDescriptorTable(2, view_heap.gpu_handle(base_slot + 5));
        list.raw().SetPipelineState(&engine.pipelines.glass_trans_mip);
        list.raw().Dispatch(mip1_w.div_ceil(16), mip1_h.div_ceil(16), 1);
        if let Some((ref prev_hist, ref curr_hist, ref mv_tex)) = hist_pair {
            barriers.push(uav_barrier(curr_hist));
            barriers.push(transition(
                prev_hist,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            ));
            barriers.push(transition(
                mv_tex,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            ));
        }
        if !barriers.is_empty() {
            super::bridge::emit_enhanced_from_legacy(list, &barriers);
        }
    }
    
    true
}

/// Replaces GTA VI's Karis-weighted `3d002bca51069e01` (`BlurGaussianX`) and `f753697c1c03772b`
/// (`BlurGaussianY`) with an unbiased linear 9-tap separable Gaussian blur (`V2GlassTransBlurCS`).
pub(crate) fn record_glass_trans_blur(
    list: &HostList,
    src: (&ID3D12Resource, Option<D3D12_SHADER_RESOURCE_VIEW_DESC>),
    dst: (&ID3D12Resource, Option<D3D12_UNORDERED_ACCESS_VIEW_DESC>),
    vertical: bool,
) -> bool {
    if !super::is_enabled() || !super::arch2a_enabled() {
        return false;
    }
    let device = list.device();
    let Some(engine_lock) = ENGINE.get() else { return false };
    let mut guard = engine_lock.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(engine) = guard.as_mut() else { return false };
    let Some((view_heap_ptr, view_heap)) = Some((list.views().seen_heap().as_raw() as usize, super::bridge::V2Heap::new(list.views()))) else {
        return false;
    };
    let Some(base_slot) = alloc_glass_trans_slot(engine, view_heap_ptr, &view_heap) else {
        return false;
    };

    let srv0 = normalize_glass_trans_srv(src.0, src.1);
    let uav0 = normalize_glass_trans_uav(dst.0, dst.1);
    // SAFETY: live D3D12 resources and Texture2D union members validated by `normalize_glass_trans_*`.
    let (src_rd, dst_rd, srv_most_mip, dst_mip) = unsafe {
        (
            src.0.GetDesc(),
            dst.0.GetDesc(),
            srv0.Anonymous.Texture2D.MostDetailedMip,
            uav0.Anonymous.Texture2D.MipSlice,
        )
    };
    let mip_w = ((dst_rd.Width as u32) >> dst_mip).max(1);
    let mip_h = (dst_rd.Height >> dst_mip).max(1);
    let src_mip = if srv_most_mip == 0
        && dst_mip > 0
        && src_rd.Width == dst_rd.Width
        && src_rd.Height == dst_rd.Height
    {
        dst_mip
    } else {
        0
    };

    // SAFETY: live resources and valid dynamic descriptor slots inside `view_heap`.
    unsafe {
        device.CreateShaderResourceView(src.0, Some(&srv0), view_heap.cpu(base_slot));
        write_null_glass_trans_srv(device, view_heap.cpu(base_slot + 1), DXGI_FORMAT_R32_FLOAT);
        write_null_glass_trans_srv(device, view_heap.cpu(base_slot + 2), DXGI_FORMAT_R32_FLOAT);
        write_null_glass_trans_srv(device, view_heap.cpu(base_slot + 3), DXGI_FORMAT_R16G16B16A16_FLOAT);
        write_null_glass_trans_srv(device, view_heap.cpu(base_slot + 4), DXGI_FORMAT_R16G16_FLOAT);
        device.CreateUnorderedAccessView(
            dst.0,
            None::<&ID3D12Resource>,
            Some(&uav0),
            view_heap.cpu(base_slot + 5),
        );
        for i in 1..7u32 {
            write_null_tex2d_uav(device, view_heap.cpu(base_slot + 5 + i));
        }
    }
    list.keep(src.0);
    list.keep(dst.0);

    let eff_post_exp = engine
        .stage3_carry
        .back()
        .map_or(1.0f32, |c| {
            let te = if c.snap.title_exp_linear > 1e-6 { c.snap.title_exp_linear } else { 0.05 };
            (te / c.pre_exp.max(1e-6)).clamp(0.02, 20.0)
        });
    let consts = [mip_w, mip_h, u32::from(vertical), src_mip, 1.0f32.to_bits(), 0u32, eff_post_exp.to_bits(), 0u32];
    super::bridge::cardzone_own(list, "layer: RTXPT v2 GlassTransBlur");
    // SAFETY: open command list, live heap, valid root signature and PSO.
    unsafe {
        list.raw().SetDescriptorHeaps(&[Some(view_heap.raw().clone())]);
        list.raw().SetComputeRootSignature(&engine.pipelines.glass_trans_rs);
        list.raw().SetComputeRoot32BitConstants(0, 8, consts.as_ptr().cast(), 0);
        list.raw().SetComputeRootDescriptorTable(1, view_heap.gpu_handle(base_slot));
        list.raw().SetComputeRootDescriptorTable(2, view_heap.gpu_handle(base_slot + 5));
        list.raw().SetPipelineState(&engine.pipelines.glass_trans_blur);
        list.raw().Dispatch(mip_w.div_ceil(8), mip_h.div_ceil(8), 1);
        super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(dst.0)]);
    }
    
    true
}

/// Pass 1 of underwater seabed pre-filtering right before GTA VI's `cad2edef5ecea3ba`:
/// Reads `primary_color` (`t424`) as SRV, runs a 5x5 Winsorized depth-aware spatial filter +
/// motion-reprojected temporal EMA into `water_seabed_hist[curr]`, and leaves `water_seabed_hist[curr]`
/// in `NON_PIXEL_SHADER_RESOURCE` ready for `record_water_seabed_apply`.
pub(crate) fn record_water_seabed_denoise_pass1(
    list: &HostList,
    primary_color: (&ID3D12Resource, Option<D3D12_SHADER_RESOURCE_VIEW_DESC>),
) -> Option<(ID3D12Resource, ID3D12Resource, ID3D12Resource)> {
    if !super::is_enabled() || !super::arch2a_enabled() {
        return None;
    }
    // SAFETY: live D3D12 resource.
    let desc = unsafe { primary_color.0.GetDesc() };
    let w = desc.Width as u32;
    let h = desc.Height;
    if w == 0
        || h == 0
        || desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || (desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS) == D3D12_RESOURCE_FLAG_NONE
    {
        return None;
    }
    let Some((_, water_depth_res, _)) = rr::water::latest_surface(6) else {
        return None;
    };
    let Some(opaque_depth_res) = rr::gbuffer::latest_depth_for([w, h], 6) else {
        return None;
    };
    let device = list.device();
    let Some(engine_lock) = ENGINE.get() else { return None };
    let mut guard = engine_lock.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(engine) = guard.as_mut() else { return None };
    let Some(fr) = engine.frame_res.as_ref().filter(|fr| fr.size == [w, h]) else {
        return None;
    };
    let prev_idx = usize::from(engine.water_seabed_hist_ping);
    let curr_idx = 1 - prev_idx;
    let prev_hist = fr.water_seabed_hist[prev_idx].clone();
    let curr_hist = fr.water_seabed_hist[curr_idx].clone();
    let mv_tex = fr.motion_vectors.clone();
    let cur_pre_exp = engine
        .stage3_carry
        .back()
        .map_or(1.0f32, |c| c.pre_exp)
        .max(1e-6);
    let Some((view_heap_ptr, view_heap)) = Some((list.views().seen_heap().as_raw() as usize, super::bridge::V2Heap::new(list.views()))) else {
        return None;
    };
    let Some(base_slot) = alloc_glass_trans_slot(engine, view_heap_ptr, &view_heap) else {
        return None;
    };

    let srv0 = normalize_glass_trans_srv(primary_color.0, primary_color.1);
    let srv1 = normalize_glass_trans_srv(&opaque_depth_res, None);
    let srv2 = normalize_glass_trans_srv(&water_depth_res, None);
    // SAFETY: live resources and valid dynamic descriptor slots inside `view_heap`.
    unsafe {
        device.CreateShaderResourceView(primary_color.0, Some(&srv0), view_heap.cpu(base_slot));
        device.CreateShaderResourceView(&opaque_depth_res, Some(&srv1), view_heap.cpu(base_slot + 1));
        device.CreateShaderResourceView(&water_depth_res, Some(&srv2), view_heap.cpu(base_slot + 2));
        write_tex2d_srv(device, &prev_hist, DXGI_FORMAT_R16G16B16A16_FLOAT, view_heap.cpu(base_slot + 3));
        write_tex2d_srv(device, &mv_tex, DXGI_FORMAT_R16G16_FLOAT, view_heap.cpu(base_slot + 4));
        write_tex2d_uav(device, &curr_hist, DXGI_FORMAT_R16G16B16A16_FLOAT, view_heap.cpu(base_slot + 5));
        for i in 1..7u32 {
            write_null_tex2d_uav(device, view_heap.cpu(base_slot + 5 + i));
        }
    }
    list.keep(primary_color.0);
    list.keep(&opaque_depth_res);
    list.keep(&water_depth_res);
    list.keep(&prev_hist);
    list.keep(&curr_hist);
    list.keep(&mv_tex);

    let mut hist_valid_u32 = 0u32;
    let mut exp_ratio = 1.0f32;
    if engine.water_seabed_hist_valid && engine.water_seabed_prev_pre_exp > 1e-6 {
        hist_valid_u32 = 1;
        exp_ratio = (cur_pre_exp / engine.water_seabed_prev_pre_exp).clamp(0.05, 20.0);
    }
    engine.water_seabed_hist_ping = !engine.water_seabed_hist_ping;
    engine.water_seabed_hist_valid = true;
    engine.water_seabed_prev_pre_exp = cur_pre_exp;

    let hw = w.div_ceil(2).max(1);
    let hh = h.div_ceil(2).max(1);
    let consts = [w, h, hw, hh, exp_ratio.to_bits(), hist_valid_u32, 0u32, 0u32];
    super::bridge::cardzone_own(list, "layer: RTXPT v2 WaterSeabedDenoise");
    // SAFETY: open command list, live heap, valid root signature and PSO.
    unsafe {
        super::bridge::emit_enhanced_from_legacy(list, &[
            transition(
                &prev_hist,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            ),
            transition(
                &mv_tex,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            ),
        ]);
        list.raw().SetDescriptorHeaps(&[Some(view_heap.raw().clone())]);
        list.raw().SetComputeRootSignature(&engine.pipelines.glass_trans_rs);
        list.raw().SetComputeRoot32BitConstants(0, 8, consts.as_ptr().cast(), 0);
        list.raw().SetComputeRootDescriptorTable(1, view_heap.gpu_handle(base_slot));
        list.raw().SetComputeRootDescriptorTable(2, view_heap.gpu_handle(base_slot + 5));
        list.raw().SetPipelineState(&engine.pipelines.water_seabed_denoise);
        list.raw().Dispatch(hw.div_ceil(8), hh.div_ceil(8), 1);
        super::bridge::emit_enhanced_from_legacy(list, &[
            transition(
                &curr_hist,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            ),
            transition(
                &prev_hist,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            ),
            transition(
                &mv_tex,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            ),
        ]);
    }
    
    Some((curr_hist, opaque_depth_res, water_depth_res))
}

/// Pass 2 of underwater seabed pre-filtering: writes denoised underwater seabed pixels strictly
/// back into `primary_color.rgb` (`t424`, caller brackets UAV layout), restoring `curr_hist` to UAV.
pub(crate) fn record_water_seabed_apply(
    list: &HostList,
    primary_color: &ID3D12Resource,
    curr_hist: &ID3D12Resource,
    opaque_depth: &ID3D12Resource,
    water_depth: &ID3D12Resource,
) -> bool {
    let device = list.device();
    let Some(engine_lock) = ENGINE.get() else { return false };
    let mut guard = engine_lock.lock().unwrap_or_else(|e| e.into_inner());
    let Ok(engine) = guard.as_mut() else { return false };
    let Some((view_heap_ptr, view_heap)) = Some((list.views().seen_heap().as_raw() as usize, super::bridge::V2Heap::new(list.views()))) else {
        // SAFETY: always restore `curr_hist` back to steady-state `UNORDERED_ACCESS`.
        unsafe {
            super::bridge::emit_enhanced_from_legacy(list, &[transition(
                curr_hist,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
        }
        return false;
    };
    let Some(base_slot) = alloc_glass_trans_slot(engine, view_heap_ptr, &view_heap) else {
        // SAFETY: always restore `curr_hist` back to steady-state `UNORDERED_ACCESS`.
        unsafe {
            super::bridge::emit_enhanced_from_legacy(list, &[transition(
                curr_hist,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);
        }
        return false;
    };
    // SAFETY: live D3D12 resource.
    let desc = unsafe { primary_color.GetDesc() };
    let w = desc.Width as u32;
    let h = desc.Height;
    let srv1 = normalize_glass_trans_srv(opaque_depth, None);
    let srv2 = normalize_glass_trans_srv(water_depth, None);
    let uav0 = normalize_glass_trans_uav(primary_color, None);
    // SAFETY: live resources and valid dynamic descriptor slots inside `view_heap`.
    unsafe {
        write_tex2d_srv(device, curr_hist, DXGI_FORMAT_R16G16B16A16_FLOAT, view_heap.cpu(base_slot));
        device.CreateShaderResourceView(opaque_depth, Some(&srv1), view_heap.cpu(base_slot + 1));
        device.CreateShaderResourceView(water_depth, Some(&srv2), view_heap.cpu(base_slot + 2));
        write_null_glass_trans_srv(device, view_heap.cpu(base_slot + 3), DXGI_FORMAT_R16G16B16A16_FLOAT);
        write_null_glass_trans_srv(device, view_heap.cpu(base_slot + 4), DXGI_FORMAT_R16G16_FLOAT);
        device.CreateUnorderedAccessView(
            primary_color,
            None::<&ID3D12Resource>,
            Some(&uav0),
            view_heap.cpu(base_slot + 5),
        );
        for i in 1..7u32 {
            write_null_tex2d_uav(device, view_heap.cpu(base_slot + 5 + i));
        }
    }
    list.keep(primary_color);
    list.keep(curr_hist);
    list.keep(opaque_depth);
    list.keep(water_depth);

    let hw = w.div_ceil(2).max(1);
    let hh = h.div_ceil(2).max(1);
    let consts = [w, h, hw, hh, 1.0f32.to_bits(), 0u32, 0u32, 0u32];
    super::bridge::cardzone_own(list, "layer: RTXPT v2 WaterSeabedApply");
    // SAFETY: open command list, live heap, valid root signature and PSO.
    unsafe {
        list.raw().SetDescriptorHeaps(&[Some(view_heap.raw().clone())]);
        list.raw().SetComputeRootSignature(&engine.pipelines.glass_trans_rs);
        list.raw().SetComputeRoot32BitConstants(0, 8, consts.as_ptr().cast(), 0);
        list.raw().SetComputeRootDescriptorTable(1, view_heap.gpu_handle(base_slot));
        list.raw().SetComputeRootDescriptorTable(2, view_heap.gpu_handle(base_slot + 5));
        list.raw().SetPipelineState(&engine.pipelines.water_seabed_apply);
        list.raw().Dispatch(w.div_ceil(8), h.div_ceil(8), 1);
        super::bridge::emit_enhanced_from_legacy(list, &[
            uav_barrier(primary_color),
            transition(
                curr_hist,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            ),
        ]);
    }
    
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
        super::bridge::request_screenshot_tracked(&path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::rage_decode::RageLocalLight;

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
            clip_plane_data: [[0.0; 4]; 12],
            shadow_idx: 511,
            shadow_strength: 255,
            owner_key52: 0,
            owner_key53: 0,
            shadow_near_bias: 0.0,
            ..Default::default()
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
            clip_plane_data: [[0.0; 4]; 12],
            shadow_idx: 511,
            shadow_strength: 255,
            owner_key52: 0,
            owner_key53: 0,
            shadow_near_bias: 0.0,
            ..Default::default()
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
                clip_plane_data: [[0.0; 4]; 12],
                shadow_idx: 511,
                shadow_strength: 255,
                owner_key52: 0,
                owner_key53: 0,
                shadow_near_bias: 0.0,
                ..Default::default()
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

    #[test]
    fn moving_vehicle_headlight_keeps_stable_owner_hash_and_flags_motion() {
        let mut scratch = AnalyticLightScratch::default();
        let make_bike_snap = |pos: [f32; 3]| {
            let mut snap = FrameSnapshot::default();
            snap.local_lights.push(RageLocalLight {
                pos_raw: pos,
                dir: [0.0, 1.0, -0.15],
                tangent_a: [1.0, 0.0, 0.0],
                color_intensity: [2500.0, 2300.0, 2000.0],
                kind: 1,
                flags_r18: 1 << 30,
                radius: 0.05,
                raw_radius: 0.05,
                hs_lo: 0.05,
                shadow_lo: 0.05,
                w58: 400.0,
                r_max: 45.0,
                outer_cos: 0.65,
                inner_cos: 0.90,
                fade_bias: 1.0,
                owner_key52: 0x0012_3456,
                owner_key53: 0x8000_0042,
                gobo_srv_idx: 421,
                gobo_proj_xy_z: [1.0, -1.0],
                gobo_uv_scale: [1.0, 1.0],
                ..Default::default()
            });
            snap
        };

        let s0 = make_bike_snap([0.0, 4.0, 0.8]);
        build_analytic_lights_into(&mut scratch, &s0, [0.0; 3], 0.03, 1.0);
        let h0 = scratch.hashes[0];
        assert!(!scratch.moving_lights_active);
        assert_eq!(scratch.light_clips[0].gobo_meta[0], 421);

        // Bike moves 1.5 m forward on the next frame: NEE-AT hash MUST stay identical and motion MUST flag!
        let s1 = make_bike_snap([0.0, 5.5, 0.8]);
        build_analytic_lights_into(&mut scratch, &s1, [0.0; 3], 0.03, 1.0);
        let h1 = scratch.hashes[0];
        assert_eq!(h0, h1, "moving vehicle headlight must keep stable owner-key NEE-AT identity");
        assert!(scratch.moving_lights_active, "moving headlight must trigger responsive SHaRC");
        assert_eq!(scratch.light_clips[0].motion_meta[3], 1.0);
    }

    #[test]
    fn stage3_mvec_scale_caches_dlss_scale_and_rejects_zero_or_nan() {
        CACHED_TITLE_MVEC_SCALE.store(u64::MAX, Ordering::Relaxed);
        assert_eq!(cached_title_mvec_scale(), None);
        note_title_mvec_scale([0.0, 0.0]);
        assert_eq!(cached_title_mvec_scale(), None, "zero scale must never be cached");
        note_title_mvec_scale([f32::NAN, 1.0]);
        assert_eq!(cached_title_mvec_scale(), None, "non-finite scale must never be cached");
        note_title_mvec_scale([1.0, 1.0]);
        assert_eq!(cached_title_mvec_scale(), Some([1.0, 1.0]), "Native pixel-space [1,1] MV.Scale must be cached");
        note_title_mvec_scale([-1920.0, -1088.0]);
        assert_eq!(cached_title_mvec_scale(), Some([-1920.0, -1088.0]));
    }

    #[test]
    fn interior_mlo_lamp_uses_live_gpu_position_without_cpu_cache_ghosting() {
        let mut scratch = AnalyticLightScratch::default();
        let kitchen_world = [100.0_f32, 200.0, 12.0];
        let eye_kitchen = [100.2_f32, 200.3, 11.9];
        let make_lamp = |pos_rel: [f32; 3]| RageLocalLight {
            pos_raw: pos_rel,
            dir: [0.0, 0.0, -1.0],
            tangent_a: [1.0, 0.0, 0.0],
            color_intensity: [500.0, 500.0, 520.0],
            kind: 2,
            flags_r18: 1 << 20, // INTERIOR_ONLY MLO lamp
            radius: 0.04,
            raw_radius: 0.04,
            hs_lo: 0.005,
            hs_hi: 0.56,
            shadow_lo: 0.04,
            w58: 1.0,
            r_max: 2.5,
            fade_bias: 1.0,
            shadow_idx: 511,
            owner_key52: 0xABCD_0001,
            owner_key53: 0x0000_0010,
            ..Default::default()
        };

        // Frame 1: stationary at kitchen -> live Frame-N position.
        let mut s0 = FrameSnapshot::default();
        s0.local_lights.push(make_lamp([
            kitchen_world[0] - eye_kitchen[0],
            kitchen_world[1] - eye_kitchen[1],
            kitchen_world[2] - eye_kitchen[2],
        ]));
        build_analytic_lights_into(&mut scratch, &s0, eye_kitchen, 0.03, 1.0);
        assert_eq!(scratch.lights.len(), 1);
        let h0 = scratch.hashes[0];

        // Frame 2: player walks toward bed (`+0.30 m`) with live Frame-N GPU light position
        // (zero CPU persistence cache -> zero stale duplicates or teleported ghost lamps!).
        let eye_walk = [100.2, 200.6, 11.9];
        let mut s1 = FrameSnapshot::default();
        s1.local_lights.push(make_lamp([
            kitchen_world[0] - eye_walk[0],
            kitchen_world[1] - eye_walk[1],
            kitchen_world[2] - eye_walk[2],
        ]));
        build_analytic_lights_into(&mut scratch, &s1, eye_walk, 0.03, 1.0);
        assert_eq!(scratch.lights.len(), 1, "live Frame-N light list must not duplicate kitchen lamp");
        assert_eq!(scratch.hashes[0], h0, "kitchen lamp NEE-AT identity hash must remain invariant while walking");
        assert!(
            (scratch.lights[0].center[0] - (kitchen_world[0] - eye_walk[0])).abs() < 1e-4,
            "interior MLO lamp must track exact Frame-N camera-relative position while walking"
        );
        assert!(!scratch.moving_lights_active, "interior MLO lamp must never trigger moving_lights_active");
    }

    #[test]
    fn shared_owner_mlo_lamps_keep_neeat_hash_when_sibling_frustum_culls() {
        let mut scratch = AnalyticLightScratch::default();
        let eye = [50.0_f32, 60.0, 10.0];
        let make_mlo_spot = |pos_rel: [f32; 3]| RageLocalLight {
            pos_raw: pos_rel,
            dir: [0.0, 0.0, -1.0],
            tangent_a: [1.0, 0.0, 0.0],
            color_intensity: [400.0, 350.0, 300.0],
            kind: 1,
            flags_r18: 1 << 20, // INTERIOR_ONLY
            radius: 0.05,
            raw_radius: 0.05,
            w58: 1.0,
            r_max: 4.0,
            outer_cos: 0.5,
            inner_cos: 0.85,
            fade_bias: 1.0,
            owner_key52: 0xDEAD_BEEF,
            owner_key53: 0x0000_0077,
            ..Default::default()
        };

        // Frame 1: both sibling MLO lamps visible (`owner_counts == 2`).
        let mut s0 = FrameSnapshot::default();
        s0.local_lights.push(make_mlo_spot([1.0, 0.0, 0.5]));
        s0.local_lights.push(make_mlo_spot([-2.5, 0.0, 0.5]));
        build_analytic_lights_into(&mut scratch, &s0, eye, 0.03, 1.0);
        let hash_lamp_a_both = scratch.hashes[0];

        // Frame 2: turning 360 frustum-culls sibling lamp B from `snap.local_lights`!
        let mut s1 = FrameSnapshot::default();
        s1.local_lights.push(make_mlo_spot([1.0, 0.0, 0.5]));
        build_analytic_lights_into(&mut scratch, &s1, eye, 0.03, 1.0);
        assert_eq!(
            scratch.hashes[0], hash_lamp_a_both,
            "frustum-culling a sibling MLO lamp must NOT toggle owner_shared and wipe NEE-AT p2c history"
        );
    }

    #[test]
    fn compute_live_eye_delta_clamps_teleports_and_preserves_walk_shift() {
        let d = compute_live_eye_delta(Some([100.4, 200.2, 12.0]), [100.0, 200.0, 12.0]);
        assert!((d[0] - 0.4).abs() < 1e-5 && (d[1] - 0.2).abs() < 1e-5 && d[2].abs() < 1e-5);
        // Teleport > 50 m must safely zero out instead of displacing lights off-map.
        assert_eq!(compute_live_eye_delta(Some([500.0, 200.0, 12.0]), [100.0, 200.0, 12.0]), [0.0; 3]);
        assert_eq!(compute_live_eye_delta(None, [100.0, 200.0, 12.0]), [0.0; 3]);
    }

    #[test]
    fn glass_light_gate_packs_r18_noshadow_and_capsule_bits() {
        assert_eq!(pack_glass_light_gate(1 << 20, false, false), 1);
        assert_eq!(pack_glass_light_gate(1 << 21, true, false), 2 | 4);
        assert_eq!(pack_glass_light_gate(1 << 20, true, true), 1 | 4 | 8);
    }

    #[test]
    fn distant_opaque_cloud_params_packs_lod_lights_and_count_in_slot8w() {
        let mut out = Vec::new();
        let mut cands = Vec::new();
        let hdr = [0.0_f32; 36];
        let mut snap = FrameSnapshot::default();
        snap.lod_lights.push(super::super::rage_decode::RageLodLight {
            pos_raw: [320.0, 150.0, 18.0],
            color_intensity: [800.0, 600.0, 300.0],
            dir: [0.0, 0.0, -1.0],
            range: 85.0,
            cos_outer: -1.0,
            cos_inner: -1.0,
            is_spot: false,
            ..Default::default()
        });
        // Too-close LOD light (< 120 m) is skipped so only distant >120 m lights populate [9..].
        snap.lod_lights.push(super::super::rage_decode::RageLodLight {
            pos_raw: [40.0, 10.0, 2.0],
            color_intensity: [500.0, 500.0, 500.0],
            dir: [0.0, 0.0, -1.0],
            range: 20.0,
            cos_outer: -1.0,
            cos_inner: -1.0,
            is_spot: false,
            ..Default::default()
        });
        pack_distant_opaque_cloud_params(&mut out, &mut cands, &hdr, &snap, [0.0; 3], 0.05);
        assert_eq!(out[35].to_bits(), 1, "slot [8].w must carry exact packed distant light count");
        assert_eq!(out.len(), 36 + 12);
        assert!((out[36] - 320.0).abs() < 1e-4);
        assert!((out[40] - 40.0).abs() < 1e-4); // 800 * 0.05 pre_exp
    }
}

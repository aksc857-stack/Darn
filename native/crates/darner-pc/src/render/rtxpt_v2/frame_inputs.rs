//! Clean, immutable per-frame GPU inputs extracted from GTA VI for RTXPT v2.
//!
//! All live GPU buffer readbacks (sun, local lights, shadow table, exposure) use small 4-slot
//! D3D12 READBACK rings read strictly >= 2 frames after GPU copy — zero CPU stalls and zero
//! direct reads of title GPU-only buffers.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::rage_decode::{
    RageLocalLight, RageLodLight, ShadowMapEntry, decode_shadow_table_136b,
    parse_rage_92b_lod_lights, parse_rage_512b_lights,
};

/// A GPU buffer range owned/kept alive across the command list.
#[derive(Clone)]
pub struct BufferSlice {
    pub resource: ID3D12Resource,
    pub offset: u64,
    pub size: u64,
}

/// Live top-level acceleration structure + lockstep instance descriptors & positions pool.
#[derive(Clone)]
pub struct TlasSnapshot {
    pub gpu_va: u64,
    pub tlas_gpu: u64,
    pub title_dest: u64,
    pub instance_count: u32,
    pub instance_descs: Option<BufferSlice>,
    pub positions_pool: Option<ID3D12Resource>,
    pub instance_offsets: Option<(u64, u64)>,
    pub instance_offsets_bytes: u64,
}

impl TlasSnapshot {
    pub(crate) fn keep_on(&self, list: &super::bridge::V2List<'_>) {
        if let Some(ref d) = self.instance_descs {
            list.keep(&d.resource);
        }
        if let Some(ref p) = self.positions_pool {
            list.keep(p);
        }
    }
}

/// Live GTA VI volumetric deep cloud shadow projection matrix (`roots[1]` slot 15 `+528..576`)
/// and transmittance parameters (`roots[0]` slot 48 `+580..588`), verified in `2561af9577c47289:3044-3126`.
#[derive(Clone, Copy, Debug, Default)]
pub struct CloudShadowParams {
    pub rows: [[f32; 4]; 3],
    pub fallback: f32,
    pub min_shadow: f32,
    pub copy_eye: [f32; 3],
    pub valid: bool,
}

/// Live unified Stage-2 RT material resolve GPU tables captured zero-copy from `*scene`
/// (`+0x0A20`, `+0x0560`, `+0x0A00`, `+0x0900`, `+0x05A0`, `+0x0580`, `+0x04C0`) and bound at `t49..t55`,
/// along with their exact live `StructureByteStride`s decoded from GTA VI's SRV descriptors.
#[derive(Clone, Default)]
pub struct Stage2MatTables {
    pub mat_heap: Option<BufferSlice>,
    pub veh_paint_mat: Option<BufferSlice>,
    pub veh_paint_flags: Option<BufferSlice>,
    pub veh_inst: Option<BufferSlice>,
    pub veh_decal: Option<BufferSlice>,
    pub entity_emissive: Option<BufferSlice>,
    pub ped_tint_2d: Option<BufferSlice>,
    /// Live byte strides for `[veh_paint_mat, veh_paint_flags, veh_inst, veh_decal, entity_emissive, ped_tint_2d]`.
    pub strides: [u32; 6],
}

impl Stage2MatTables {
    pub fn merge_from(&mut self, other: &Stage2MatTables) {
        if let Some(ref v) = other.mat_heap {
            self.mat_heap = Some(v.clone());
        }
        if let Some(ref v) = other.veh_paint_mat {
            self.veh_paint_mat = Some(v.clone());
            if other.strides[0] > 0 {
                self.strides[0] = other.strides[0];
            }
        }
        if let Some(ref v) = other.veh_paint_flags {
            self.veh_paint_flags = Some(v.clone());
            if other.strides[1] > 0 {
                self.strides[1] = other.strides[1];
            }
        }
        if let Some(ref v) = other.veh_inst {
            self.veh_inst = Some(v.clone());
            if other.strides[2] > 0 {
                self.strides[2] = other.strides[2];
            }
        }
        if let Some(ref v) = other.veh_decal {
            self.veh_decal = Some(v.clone());
            if other.strides[3] > 0 {
                self.strides[3] = other.strides[3];
            }
        }
        if let Some(ref v) = other.entity_emissive {
            self.entity_emissive = Some(v.clone());
            if other.strides[4] > 0 {
                self.strides[4] = other.strides[4];
            }
        }
        if let Some(ref v) = other.ped_tint_2d {
            self.ped_tint_2d = Some(v.clone());
            if other.strides[5] > 0 {
                self.strides[5] = other.strides[5];
            }
        }
    }

    /// Packs the 6 live byte strides (`bits 0..13`) + 16B-alignment dword shift (`bits 14..15`)
    /// into 3 `u32`s (`g_MiniConst.params.yzw`, 16 bits per table).
    pub fn packed_strides(&self) -> [u32; 3] {
        let pack = |stride: u32, slice: &Option<BufferSlice>| -> u32 {
            let dword_shift = slice.as_ref().map_or(0, |b| ((b.offset & 15) >> 2) as u32) & 3;
            (stride & 0x3FFF) | (dword_shift << 14)
        };
        [
            pack(self.strides[0], &self.veh_paint_mat) | (pack(self.strides[1], &self.veh_paint_flags) << 16),
            pack(self.strides[2], &self.veh_inst) | (pack(self.strides[3], &self.veh_decal) << 16),
            pack(self.strides[4], &self.entity_emissive) | (pack(self.strides[5], &self.ped_tint_2d) << 16),
        ]
    }

    pub(crate) fn keep_on(&self, list: &super::bridge::V2List<'_>) {
        for s in [
            &self.mat_heap,
            &self.veh_paint_mat,
            &self.veh_paint_flags,
            &self.veh_inst,
            &self.veh_decal,
            &self.entity_emissive,
            &self.ped_tint_2d,
        ]
        .into_iter()
        .flatten()
        {
            list.keep(&s.resource);
        }
    }
}

/// Live Leonida Keys / world ocean optical parameters & 4 world-space 2D `sigma_s`/`sigma_t`
/// biome maps captured directly from GTA VI's `5dc3b25986622949` (`CS_TransmissionVolumetrics`).
#[derive(Clone, Default)]
pub struct WaterOptics {
    pub valid: bool,
    pub near_s: Option<ID3D12Resource>, // *scene + 0x0660 (t155/s[32:39] near sigma_s)
    pub far_s: Option<ID3D12Resource>,  // *scene + 0x0440 (t136/s[40:47] far  sigma_s)
    pub near_t: Option<ID3D12Resource>, // *scene + 0x0900 (t157/s[24:31] near sigma_t)
    pub far_t: Option<ID3D12Resource>,  // *scene + 0x03E0 (t156/s[8:15]  far  sigma_t)
    pub far_bounds: [f32; 4],           // cb16 (*scene + 0x09C0) [0..16]  = [minX, minY, sizeX, sizeY]
    pub near_bounds: [f32; 4],          // cb16 (*scene + 0x09C0) [16..32] = [minX, minY, sizeX, sizeY]
    pub cb14_gpu: Option<BufferSlice>,  // GPU-owned cb14 (*scene + 0x0980, 0x700..0x75C) bound on t41
    pub scale_s: [f32; 3],              // cb14 (*scene + 0x0980) + 0x730 (CPU fallback only)
    pub flags: u32,                     // cb14 + 0x73C (&8=useMaps, &40==40=mulScale, &16=overrideLerp)
    pub scale_t: [f32; 3],              // cb14 + 0x740
    pub ovr_s: [f32; 3],                // cb14 + 0x700
    pub ovr_blend: f32,                 // cb14 + 0x70C
    pub ovr_t: [f32; 3],                // cb14 + 0x710
    pub g_rgb: [f32; 3],                // cb14 + 0x750
}

/// Live per-frame GPU textures & buffers captured from GTA VI dispatches.
#[derive(Clone, Default)]
pub struct FrameSnapshot {
    pub frame: u64,
    pub sky_cube: Option<ID3D12Resource>,
    pub sky_cubes_extra: Vec<(u32, ID3D12Resource)>,
    pub cloud_shadow: Option<ID3D12Resource>,
    pub aerial_trans_2d: Option<ID3D12Resource>,
    pub water_trans_2d: Option<ID3D12Resource>,
    pub water_optics: WaterOptics,
    pub cloud_shadow_params: CloudShadowParams,
    pub cloud_base_max: f32,
    pub title_exposure: Option<ID3D12Resource>,
    pub inv_pre_exposure: Option<BufferSlice>,
    pub routing: Option<BufferSlice>,
    pub attributes: Option<BufferSlice>,
    pub shadow_cards: Option<BufferSlice>,
    pub studio_ped_mat: Option<BufferSlice>,
    pub entity_tint_table: Option<BufferSlice>,
    pub tint_row_table: Option<BufferSlice>,
    pub sss_profiles: Option<BufferSlice>,
    pub live_light_recs: Option<BufferSlice>,
    pub live_light_cols: Option<BufferSlice>,
    pub live_shadow_tbl: Option<BufferSlice>,
    /// Exact camera eye (`-cb0[+0xC0..+0xCC]`) from the `2561af95` Compute dispatch that built `live_light_recs`.
    pub live_light_compute_eye: Option<[f32; 3]>,
    pub stage2_mat_tables: Stage2MatTables,
    pub near_tlas: Option<TlasSnapshot>,
    pub far_tlas_va: u64,
    pub gbuf_extra3: usize,
    pub gbuf_extra4: usize,
    pub gbuf_wetness: usize,
    pub gbuf_stencil: usize,
    pub gbuf_interior_mask: usize,
    /// Immutable GTA VI Hair Dual-Scattering LUTs (`a944b2f732760372`):
    /// `[0]=LUT1 Fresnel/L_path (2D), [1]=LUT3 DualScale (3D), [2]=LUT4 LongM (3D), [3]=LUT5 AzimN (3D)`.
    pub hair_luts: [Option<ID3D12Resource>; 4],
    pub sun_dir_to: [f32; 3],
    pub sun_radiance_si: [f32; 3],
    pub sun_trans_rgb: [f32; 3],
    pub sun_half_angle_rad: f32,
    pub ped_sun_half_angle_rad: f32,
    pub sun_valid: bool,
    /// Live per-interior / MLO sky color tint from `sun_s0[+0x148..+0x154]` (`b48d48f8:0x6334`, `d45b2b89:0x2030`).
    pub interior_sky_tint: [f32; 3],
    pub has_interior_sky_tint: bool,
    /// Live distance-dependent & global sky scale from `sun_s48[+0x71C/+0x720/+0x728]` (`b48d48f8:0x2504`).
    pub sky_near_scale: f32,
    pub sky_fade_dist: f32,
    pub sky_global_scale: f32,
    pub has_sky_s48: bool,
    /// Exact retail RTGI secondary-bounce multipliers (`75aa1158` / `a6478bc7` / `280ca1bc`):
    /// - `s61[+0xB4]` (`rt_sun_lux`, secondary bounce direct sun intensity vs primary `s61[+0x54]`)
    /// - `s48[+0x710]` (`rt_sun_s48_scale`, secondary bounce sun scale)
    /// - `s48[+0x724]` (`rt_emissive_scale`, secondary bounce emissive scale)
    /// - `s48[+0x7A8..+0x7C0]` (`fg_gi_scale_a`, `fg_gi_scale_b`, `CS_FinalGather` diffuse GI RGB scales)
    pub rt_sun_lux: f32,
    pub has_rt_sun_lux: bool,
    pub rt_sun_s48_scale: f32,
    pub has_rt_sun_s48: bool,
    pub rt_emissive_scale: f32,
    pub has_rt_emissive_scale: bool,
    pub fg_gi_scale_a: [f32; 3],
    pub fg_gi_scale_b: [f32; 3],
    pub has_fg_gi_scale: bool,
    pub rt_sun_bounce_scale: f32,
    pub has_rt_sun_bounce_scale: bool,
    pub title_exp_linear: f32,
    pub inv_pre_exposure_val: f32,
    /// Exact live `g_LuxCompressionInfo[0].z` (`+0x08`, `CBV[+0x50]` in `SetLuxCompressionInfo`)
    /// multiplying `t_RageSkyA` cubemap samples into SI radiance (`cd/m²`). Falls back to `8.0`.
    pub sky_cube_inv_scale: f32,
    pub local_lights: Vec<RageLocalLight>,
    /// World-space camera eye at the exact frame `local_lights` (`RING_LIGHT_RECS`) was captured,
    /// used to re-anchor camera-relative `pos_raw` into the current frame with zero orbit lag.
    pub local_lights_copy_eye: Option<[f32; 3]>,
    pub lod_lights: Vec<RageLodLight>,
    pub lod_lights_copy_eye: Option<[f32; 3]>,
    pub lod_lights_min_dist: f32,
    pub shadow_table: Vec<ShadowMapEntry>,
    pub raw_lights_512b: Vec<u8>,
    pub raw_colors_16b: Vec<u8>,
    pub raw_shadow_table_136b: Vec<u8>,
    /// Live GTA VI `*scene + 0x2C0` global deferred material tuning CBV (`017e20bf`/`c486b5b0`):
    /// `[+0x124]` `g_RetroRoughness`, `[+0x12C]` `g_RetroIntensity`, `[+0x144]` `g_IridThicknessFade`.
    pub mat_tuning_retro_rough: f32,
    pub mat_tuning_retro_intensity: f32,
    pub mat_tuning_irid_fade: f32,
    pub has_mat_tuning: bool,
    /// Live GTA VI `*scene + 0x2C0` cloth sheen/aniso tuning (`eb85ee57`/`677ea27c`):
    /// `[+0x13C]` `cloth_base_rough` (matId 18 dry base roughness), `[+0x140]` `cloth_sheen_desat` (bit-15 desat).
    pub cloth_base_rough: f32,
    pub cloth_sheen_desat: f32,
    pub has_cloth_tuning: bool,
    /// Live GTA VI `*scene + 0x300` `[+0x134]` `s0` POM height-offset depth scale (`7ee4f3096e91f950`).
    pub pom_depth_scale: f32,
    pub has_pom_depth_scale: bool,
    /// Live GTA VI `*scene + 0x1640` `[+0x40]` `s0` neutral albedo-free luminance reference reflectance
    /// (`TL_PS_PBR_MATERIAL_STANDARD` `1cd9bc634417a981:0x4dbc-0x4ec8`: `out.a = dot(L_spec + s0 * E_diff, luma)`).
    pub albedo_free_ref_scale: f32,
    pub has_albedo_free_ref_scale: bool,
    /// Live GTA VI retail BentCones cone-cone specular occlusion parameters
    /// (`1cd9bc63:004a04..004c10` / `d45b2b89:0055c4..0057d0`):
    /// `[specOccStrength (*scene+0x2C0[+0x228]), roughSlope (+0x1640[+0x44]), visMin (+0x48), visMax (+0x4C)]`.
    pub bent_cone_spec_strength: f32,
    pub has_bent_cone_spec_strength: bool,
    pub bent_cone_spec_curve: [f32; 3],
    pub has_bent_cone_spec_curve: bool,
    /// Live GTA VI retail `CS_FinalGather` (`20b29129` / `940c2635` / `2dc364df`) `t_RageBentCones`
    /// diffuse micro-occlusion parameters from `roots[1]+0x240`:
    /// `[packed(opaqueStr +0xDC, transStr +0xF8), expNear (+0xE0), expIndoor (+0xE4), expOutdoor (+0x1FC)]`.
    pub bent_cone_diff_params: [f32; 4],
    pub has_bent_cone_diff_params: bool,
    /// BUG-64: Live GTA VI `*scene + 0x16A0` (entry 181, 768 B = 16 × 3 `float4`) Deliot-Heitz
    /// metallic flake & terrain glint profiles (`b2b24814` `matId 17`, `60aa3af5` `matId 26/27`).
    pub glint_profiles: Option<Box<[[f32; 4]; 48]>>,
    /// BUG-64: Live `*scene + 0x2C0[+0x120]` (`g_GlintScale`) & `*scene + 0x300[+0x650..+0x678]`:
    /// `glint_tuning_0 = [g_GlintScale, wetThresh0, wetThresh1, minGlintFade]`
    /// `glint_tuning_1 = [nearStart, nearWidth, farEnd, farWidth]`.
    pub glint_tuning_0: [f32; 4],
    pub glint_tuning_1: [f32; 4],
    pub has_glint_scale: bool,
    pub has_glint_fade: bool,
    /// BUG-54: Live `*scene + 0x2C0[+0x128/+0x130/+0x150/+0x154]` & `*scene + 0x300[+0x630/+0x684/+0x688/+0x690]`
    /// prismatic corner-cube retroreflection + 3-axis hexagonal Fraunhofer rainbow diffraction (`68f05ab8` `matId 25`).
    pub prism_diff_0: [f32; 4], // [prismRough, prismIntensity, diffConeFade, diffFresnelFloor]
    pub prism_diff_1: [f32; 4], // [diffGapUm, diffSlitUm, f32::from_bits(diffNPeriods), has_prism_diff]
    pub retro_normal_tilt: f32,
    pub has_prism_diff_2c0: bool,
    pub has_prism_diff_300: bool,
    /// BUG-62: Live `*scene + 0x15C0` (entry 174: `+0x1C/+0x20/+0x34`) & `*scene + 0x2C0[+0x1FA]`
    /// skin wetness tuning (`2c062bc42807dc97` `TL_PS_PBR_MATERIAL_SKIN_WETNESS`).
    pub skin_wet_params: [f32; 4], // [minWetRough, wetRoughScale, wetIntensity, wetThreshOff]
    pub has_skin_wet_15c0: bool,
}

static SNAPSHOT: OnceLock<Mutex<Arc<FrameSnapshot>>> = OnceLock::new();

fn state() -> &'static Mutex<Arc<FrameSnapshot>> {
    SNAPSHOT.get_or_init(|| Mutex::new(Arc::new(FrameSnapshot::default())))
}

fn with_state_mut<R>(f: impl FnOnce(&mut FrameSnapshot) -> R) -> R {
    let mut g = state().lock().unwrap_or_else(|e| e.into_inner());
    f(Arc::make_mut(&mut *g))
}

pub fn latest_snapshot() -> Arc<FrameSnapshot> {
    Arc::clone(&*state().lock().unwrap_or_else(|e| e.into_inner()))
}

pub fn note_sky_cube(tex: ID3D12Resource) {
    with_state_mut(|s| s.sky_cube = Some(tex));
}

pub(crate) fn note_sky_cube_named(list_name: u64, tex: ID3D12Resource) {
    if list_name != 0 {
        stage_binding(list_name, |b| b.sky_cube = Some(tex.clone()));
        with_state_mut(|s| {
            if s.sky_cube.is_none() {
                s.sky_cube = Some(tex);
            }
        });
    } else {
        note_sky_cube(tex);
    }
}

pub fn note_sky_cubes_extra(cubes: Vec<(u32, ID3D12Resource)>) {
    if super::dump_dir().is_none() {
        return;
    }
    with_state_mut(|s| s.sky_cubes_extra = cubes);
}

pub fn note_cloud_shadow(tex: ID3D12Resource) {
    with_state_mut(|s| s.cloud_shadow = Some(tex));
}

pub(crate) fn note_cloud_shadow_named(list_name: u64, tex: ID3D12Resource) {
    if list_name != 0 {
        stage_binding(list_name, |b| b.cloud_shadow = Some(tex.clone()));
        with_state_mut(|s| {
            if s.cloud_shadow.is_none() {
                s.cloud_shadow = Some(tex);
            }
        });
    } else {
        note_cloud_shadow(tex);
    }
}

pub fn note_aerial_trans_2d(tex: ID3D12Resource) {
    with_state_mut(|s| s.aerial_trans_2d = Some(tex));
}

pub fn note_water_trans_2d(tex: ID3D12Resource) {
    with_state_mut(|s| s.water_trans_2d = Some(tex));
}

pub fn note_water_optics(optics: WaterOptics) {
    with_state_mut(|s| s.water_optics = optics);
}

static CAMERA_EYE: Mutex<[f32; 3]> = Mutex::new([0.0; 3]);
const EYE_HISTORY_SLOTS: usize = 32;
static FRAME_EYE_HISTORY: Mutex<[(u64, [f32; 3]); EYE_HISTORY_SLOTS]> =
    Mutex::new([(0, [0.0; 3]); EYE_HISTORY_SLOTS]);

pub fn note_camera_eye(eye: [f32; 3]) {
    if eye.iter().all(|v| v.is_finite()) {
        *CAMERA_EYE.lock().unwrap_or_else(|e| e.into_inner()) = eye;
    }
}

/// Records the exact world-space camera eye for `frame` (`presented() + 1`) so asynchronous
/// 2-frame readbacks (`RING_LIGHT_RECS`, `RING_CLOUD_MAT`) re-anchor camera-relative positions
/// into the current frame with zero orbit/motion drift.
pub(crate) fn note_frame_eye(frame: u64, eye: [f32; 3]) {
    if frame == 0 || !eye.iter().all(|v| v.is_finite()) {
        return;
    }
    *CAMERA_EYE.lock().unwrap_or_else(|e| e.into_inner()) = eye;
    let mut ring = FRAME_EYE_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    ring[(frame as usize) % EYE_HISTORY_SLOTS] = (frame, eye);
}

fn frame_eye_for(frame: u64) -> Option<[f32; 3]> {
    if frame == 0 {
        return None;
    }
    let ring = FRAME_EYE_HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let (f, eye) = ring[(frame as usize) % EYE_HISTORY_SLOTS];
    if f == frame && eye.iter().all(|v| v.is_finite()) {
        return Some(eye);
    }
    // Nearest recorded frame within 2 frames if `note_view` skipped a frame.
    ring.iter()
        .filter(|&&(rf, e)| rf != 0 && rf.abs_diff(frame) <= 2 && e.iter().all(|v| v.is_finite()))
        .min_by_key(|&&(rf, _)| rf.abs_diff(frame))
        .map(|&(_, e)| e)
}

fn latest_camera_eye() -> [f32; 3] {
    *CAMERA_EYE.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn note_title_exposure(tex: ID3D12Resource) {
    with_state_mut(|s| s.title_exposure = Some(tex));
}

pub fn note_inv_pre_exposure(slice: BufferSlice) {
    with_state_mut(|s| s.inv_pre_exposure = Some(slice));
}

pub(crate) fn note_inv_pre_exposure_named(list_name: u64, slice: BufferSlice) {
    if list_name != 0 {
        stage_binding(list_name, |b| b.inv_pre_exposure = Some(slice.clone()));
        with_state_mut(|s| {
            if s.inv_pre_exposure.is_none() {
                s.inv_pre_exposure = Some(slice);
            }
        });
    } else {
        note_inv_pre_exposure(slice);
    }
}

static RTXPT_AVG_LUM: Mutex<Option<[f32; 3]>> = Mutex::new(None);

/// Stores the latest GPU-reduced RTXPT v2 SI scene luminance histogram percentiles
/// `[p50_si, hi_band_si, p98_si]` in `cd/m²` matching GTA VI's native `t_AvgLuminance(0,0).xyz`
/// so unmodified `00fae01469d3945d` auto-exposure adapts directly to the real path-traced HDR image.
pub(crate) fn note_rtxpt_avg_lum(p50_si: f32, hi_band_si: f32, p98_si: f32) {
    if p50_si.is_finite()
        && hi_band_si.is_finite()
        && p98_si.is_finite()
        && p50_si > 0.0
        && hi_band_si > 0.0
        && p98_si > 0.0
    {
        *RTXPT_AVG_LUM.lock().unwrap_or_else(|e| e.into_inner()) = Some([p50_si, hi_band_si, p98_si]);
    }
}

pub(crate) fn clear_rtxpt_avg_lum() {
    *RTXPT_AVG_LUM.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

pub(crate) fn has_rtxpt_avg_lum() -> bool {
    latest_rtxpt_avg_lum().is_some()
}

fn latest_rtxpt_avg_lum() -> Option<[f32; 3]> {
    *RTXPT_AVG_LUM.lock().unwrap_or_else(|e| e.into_inner())
}

fn f32_to_f16_bits(val: f32) -> u16 {
    let bits = val.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = bits & 0x007F_FFFF;
    if exp == 255 {
        return sign | 0x7C00 | u16::from(mant != 0);
    }
    let new_exp = exp - 127 + 15;
    if new_exp >= 31 {
        return sign | 0x7BFF;
    }
    if new_exp <= 0 {
        if new_exp < -10 {
            return sign;
        }
        let m = (mant | 0x0080_0000) >> (1 - new_exp);
        return sign | ((m + 0x1000) >> 13) as u16;
    }
    sign | ((new_exp as u16) << 10) | ((mant + 0x1000) >> 13) as u16
}

struct AvgLumUploadRing {
    buffer: Option<ID3D12Resource>,
    mapped: usize,
    cursor: usize,
}

static AVG_LUM_UPLOAD: Mutex<AvgLumUploadRing> = Mutex::new(AvgLumUploadRing {
    buffer: None,
    mapped: 0,
    cursor: 0,
});

/// Writes RTXPT v2's real path-traced SI luminance `(geo_mean_si, arith_mean_si)` into GTA VI's
/// 1x1 `t_AvgLuminance` texture immediately before `00fae01469d3945d` runs so GTA VI's native
/// auto-exposure, EV-comp 1D LUT, and adaptation speed stay 100% intact with zero exposure drift.
pub(crate) fn inject_rtxpt_avg_lum(
    list: &super::bridge::V2List<'_>,
    avg_lum_handle: usize,
) {
    if !super::is_enabled() || avg_lum_handle == 0 {
        return;
    }
    let Some([p50_si, hi_band_si, p98_si]) = latest_rtxpt_avg_lum() else { return };
    let Some(tex) = super::bridge::lookup_tex(avg_lum_handle as u64) else { return };
    // SAFETY: live D3D12 texture resource.
    let desc = unsafe { tex.resource.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.Width != 1 || desc.Height != 1 {
        return;
    }
    let fmt = super::execute::concrete_srv_format(desc.Format);
    let mut payload = [0u8; 16];
    let byte_len: usize = match fmt {
        DXGI_FORMAT_R32G32B32A32_FLOAT => {
            payload[0..4].copy_from_slice(&p50_si.to_le_bytes());
            payload[4..8].copy_from_slice(&hi_band_si.to_le_bytes());
            payload[8..12].copy_from_slice(&p98_si.to_le_bytes());
            payload[12..16].copy_from_slice(&0.0_f32.to_le_bytes());
            16
        }
        DXGI_FORMAT_R16G16B16A16_FLOAT => {
            payload[0..2].copy_from_slice(&f32_to_f16_bits(p50_si).to_le_bytes());
            payload[2..4].copy_from_slice(&f32_to_f16_bits(hi_band_si).to_le_bytes());
            payload[4..6].copy_from_slice(&f32_to_f16_bits(p98_si).to_le_bytes());
            payload[6..8].copy_from_slice(&0u16.to_le_bytes());
            8
        }
        DXGI_FORMAT_R32G32_FLOAT => {
            payload[0..4].copy_from_slice(&p50_si.to_le_bytes());
            payload[4..8].copy_from_slice(&hi_band_si.to_le_bytes());
            8
        }
        DXGI_FORMAT_R16G16_FLOAT => {
            payload[0..2].copy_from_slice(&f32_to_f16_bits(p50_si).to_le_bytes());
            payload[2..4].copy_from_slice(&f32_to_f16_bits(hi_band_si).to_le_bytes());
            4
        }
        DXGI_FORMAT_R32_FLOAT => {
            payload[0..4].copy_from_slice(&hi_band_si.to_le_bytes());
            4
        }
        DXGI_FORMAT_R16_FLOAT => {
            payload[0..2].copy_from_slice(&f32_to_f16_bits(hi_band_si).to_le_bytes());
            2
        }
        _ => return,
    };

    const SLOTS: usize = 8;
    const STRIDE: u64 = 512; // `D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT`
    let (up_buf, slot_off) = {
        let mut ring = AVG_LUM_UPLOAD.lock().unwrap_or_else(|e| e.into_inner());
        if ring.buffer.is_none() {
            let device = list.device();
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
            let bdesc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: (SLOTS as u64) * STRIDE,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut res: Option<ID3D12Resource> = None;
            // SAFETY: creating a 4 KiB persistent upload ring on a live device.
            let ok = unsafe {
                device
                    .CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &bdesc,
                        D3D12_RESOURCE_STATE_GENERIC_READ,
                        None,
                        &mut res,
                    )
                    .is_ok()
            };
            if !ok {
                return;
            }
            let Some(buf) = res else { return };
            let mut ptr = std::ptr::null_mut();
            // SAFETY: mapping upload heap buffer for persistent CPU writes.
            if unsafe { buf.Map(0, None, Some(&mut ptr)) }.is_err() || ptr.is_null() {
                return;
            }
            super::bridge::set_res_name(&buf, || "rtxpt_v2 avg_lum upload".into());
            ring.buffer = Some(buf);
            ring.mapped = ptr as usize;
        }
        let slot = ring.cursor % SLOTS;
        ring.cursor = ring.cursor.wrapping_add(1);
        let off = (slot as u64) * STRIDE;
        // SAFETY: `ring.mapped` is valid for `SLOTS * STRIDE` bytes; `byte_len <= 16`.
        unsafe {
            std::ptr::copy_nonoverlapping(payload.as_ptr(), (ring.mapped + off as usize) as *mut u8, byte_len);
        }
        (ring.buffer.as_ref().unwrap().clone(), off)
    };

    super::bridge::transition(
        list,
        &tex.resource,
        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(tex.resource.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    let src_loc = D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(up_buf.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: slot_off,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: fmt,
                    Width: 1,
                    Height: 1,
                    Depth: 1,
                    RowPitch: 256,
                },
            },
        },
    };
    // SAFETY: `list.raw()` is open; `tex.resource` is in `COPY_DEST` and `up_buf` is in `GENERIC_READ`.
    unsafe {
        list.raw().CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
    }
    // SAFETY: drop ManuallyDrop wrappers cleanly after `CopyTextureRegion` returns.
    unsafe {
        let mut d = dst_loc;
        let mut s = src_loc;
        std::mem::ManuallyDrop::drop(&mut d.pResource);
        std::mem::ManuallyDrop::drop(&mut s.pResource);
    }
    super::bridge::transition(
        list,
        &tex.resource,
        D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
    );
    list.keep(&tex.resource);
    list.keep(&up_buf);
    static ONCE_LOG: std::sync::Once = std::sync::Once::new();
    ONCE_LOG.call_once(|| {
        tracing::info!(
            fmt = fmt.0,
            p50_si,
            hi_band_si,
            p98_si,
            "RTXPT v2 feeding real path-traced SI luminance into GTA VI native auto-exposure (00fae01469d3945d)"
        );
    });
}

struct StockAvgLumProbe {
    rb: Option<ID3D12Resource>,
    mapped: usize,
    copies: u32,
    logged: bool,
    fmt: DXGI_FORMAT,
}

static STOCK_AVG_LUM_PROBE: Mutex<StockAvgLumProbe> = Mutex::new(StockAvgLumProbe {
    rb: None,
    mapped: 0,
    copies: 0,
    logged: false,
    fmt: DXGI_FORMAT_UNKNOWN,
});

/// One-shot diagnostic readback of GTA VI's native Stock `t_AvgLuminance(0,0).xyzw` during `Mode::Off`
/// so we can verify exact Stock vs RTXPT SI luminance parity across scenes (zero steady-state overhead).
pub(crate) fn probe_stock_avg_lum(list: &super::bridge::V2List<'_>, avg_lum_handle: usize) {
    if super::is_enabled() || !super::is_armed() || super::config_generation() < 2 || avg_lum_handle == 0 {
        return;
    }
    let mut st = STOCK_AVG_LUM_PROBE.lock().unwrap_or_else(|e| e.into_inner());
    if st.logged {
        return;
    }
    if st.copies >= 4 {
        if st.mapped != 0 {
            let mut raw = [0u8; 16];
            // SAFETY: `st.mapped` is a 512B mapped READBACK buffer copied >= 4 frames ago.
            unsafe {
                std::ptr::copy_nonoverlapping(st.mapped as *const u8, raw.as_mut_ptr(), 16);
            }
            let f = [
                f32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]),
                f32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]),
                f32::from_le_bytes([raw[8], raw[9], raw[10], raw[11]]),
                f32::from_le_bytes([raw[12], raw[13], raw[14], raw[15]]),
            ];
            tracing::info!(
                fmt = st.fmt.0,
                stock_avg_lum = ?f,
                "GTA VI native Stock t_AvgLuminance(0,0) readback"
            );
        }
        st.logged = true;
        return;
    }
    if st.copies > 0 {
        st.copies += 1;
        return;
    }
    let Some(tex) = super::bridge::lookup_tex(avg_lum_handle as u64) else { return };
    // SAFETY: live D3D12 texture resource.
    let desc = unsafe { tex.resource.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.Width != 1 || desc.Height != 1 {
        return;
    }
    let fmt = super::execute::concrete_srv_format(desc.Format);
    if fmt != DXGI_FORMAT_R32G32B32A32_FLOAT {
        st.logged = true;
        return;
    }
    let device = list.device();
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let bdesc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: 512,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut res: Option<ID3D12Resource> = None;
    // SAFETY: creating a tiny 512B readback buffer on a live device.
    if unsafe {
        device.CreateCommittedResource(
            &heap,
            D3D12_HEAP_FLAG_NONE,
            &bdesc,
            D3D12_RESOURCE_STATE_COPY_DEST,
            None,
            &mut res,
        )
    }
    .is_err()
    {
        return;
    }
    let Some(rb) = res else { return };
    let mut ptr = std::ptr::null_mut();
    // SAFETY: mapping readback buffer for one-shot CPU read after 4 frames.
    if unsafe { rb.Map(0, None, Some(&mut ptr)) }.is_err() || ptr.is_null() {
        return;
    }
    super::bridge::transition(
        list,
        &tex.resource,
        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
    );
    let src_loc = D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(tex.resource.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(rb.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: fmt,
                    Width: 1,
                    Height: 1,
                    Depth: 1,
                    RowPitch: 256,
                },
            },
        },
    };
    // SAFETY: `list.raw()` is open; `tex.resource` is in `COPY_SOURCE` and `rb` is in `COPY_DEST`.
    unsafe {
        list.raw().CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None);
    }
    // SAFETY: drop ManuallyDrop wrappers cleanly after `CopyTextureRegion` returns.
    unsafe {
        let mut d = dst_loc;
        let mut s = src_loc;
        std::mem::ManuallyDrop::drop(&mut d.pResource);
        std::mem::ManuallyDrop::drop(&mut s.pResource);
    }
    super::bridge::transition(
        list,
        &tex.resource,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
    );
    list.keep(&tex.resource);
    list.keep(&rb);
    st.rb = Some(rb);
    st.mapped = ptr as usize;
    st.fmt = fmt;
    st.copies = 1;
}

const ROUTING_RING_SLOTS: usize = 24;
const ROUTING_SLOT_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB (fits >18,000 x 116B records)
const ATTR_SLOT_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB (fits >30,800 x 68B attribute records)
const SHADOW_CARD_SLOT_BYTES: u64 = 2 * 1024 * 1024; // 2 MiB (fits 65,536 x 32B 2xfloat4 shadow cards)

struct RoutingSnapshotRing {
    slots: Vec<ID3D12Resource>,
    was_used: Vec<bool>,
    cursor: usize,
    last_list_id: u64,
    last_src_ptr: usize,
    last_src_offset: u64,
    last_slice: Option<BufferSlice>,
}

static ROUTING_RING: Mutex<RoutingSnapshotRing> = Mutex::new(RoutingSnapshotRing {
    slots: Vec::new(),
    was_used: Vec::new(),
    cursor: 0,
    last_list_id: u64::MAX,
    last_src_ptr: 0,
    last_src_offset: 0,
    last_slice: None,
});

static ATTR_RING: Mutex<RoutingSnapshotRing> = Mutex::new(RoutingSnapshotRing {
    slots: Vec::new(),
    was_used: Vec::new(),
    cursor: 0,
    last_list_id: u64::MAX,
    last_src_ptr: 0,
    last_src_offset: 0,
    last_slice: None,
});

static SHADOW_CARDS_RING: Mutex<RoutingSnapshotRing> = Mutex::new(RoutingSnapshotRing {
    slots: Vec::new(),
    was_used: Vec::new(),
    cursor: 0,
    last_list_id: u64::MAX,
    last_src_ptr: 0,
    last_src_offset: 0,
    last_slice: None,
});

static LIVE_LIGHT_RECS_RING: Mutex<RoutingSnapshotRing> = Mutex::new(RoutingSnapshotRing {
    slots: Vec::new(),
    was_used: Vec::new(),
    cursor: 0,
    last_list_id: u64::MAX,
    last_src_ptr: 0,
    last_src_offset: 0,
    last_slice: None,
});

static LIVE_LIGHT_COLS_RING: Mutex<RoutingSnapshotRing> = Mutex::new(RoutingSnapshotRing {
    slots: Vec::new(),
    was_used: Vec::new(),
    cursor: 0,
    last_list_id: u64::MAX,
    last_src_ptr: 0,
    last_src_offset: 0,
    last_slice: None,
});

static LIVE_SHADOW_TBL_RING: Mutex<RoutingSnapshotRing> = Mutex::new(RoutingSnapshotRing {
    slots: Vec::new(),
    was_used: Vec::new(),
    cursor: 0,
    last_list_id: u64::MAX,
    last_src_ptr: 0,
    last_src_offset: 0,
    last_slice: None,
});

fn snapshot_buf_ring(
    list: &super::bridge::V2List<'_>,
    src: &BufferSlice,
    ring_mtx: &Mutex<RoutingSnapshotRing>,
    slot_bytes: u64,
    min_bytes: u64,
    label: &'static str,
) -> Option<BufferSlice> {
    if super::freeze::is_frozen()
        || (!super::is_enabled() && super::dump_dir().is_none() && !super::dumper::is_dump_busy())
    {
        return None;
    }
    let copy_len = src.size.min(slot_bytes);
    if copy_len < min_bytes {
        return None;
    }
    let list_id = list.id();
    let src_ptr = windows::core::Interface::as_raw(&src.resource) as usize;
    let (dst, was_used) = {
        let mut ring = ring_mtx.lock().unwrap_or_else(|e| e.into_inner());
        if ring.last_list_id == list_id
            && ring.last_src_ptr == src_ptr
            && ring.last_src_offset == src.offset
            && let Some(ref prev_slice) = ring.last_slice
            && prev_slice.size >= copy_len
        {
            list.keep(&prev_slice.resource);
            return Some(prev_slice.clone());
        }
        if ring.slots.is_empty() {
            if super::freeze::is_frozen() {
                return None;
            }
            let device = list.device();
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: slot_bytes,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            for i in 0..ROUTING_RING_SLOTS {
                let mut res: Option<ID3D12Resource> = None;
                // SAFETY: creating an immutable GPU-only snapshot buffer on a live device.
                if unsafe {
                    device.CreateCommittedResource(
                        &heap,
                        D3D12_HEAP_FLAG_NONE,
                        &desc,
                        D3D12_RESOURCE_STATE_COMMON,
                        None,
                        &mut res,
                    )
                }
                .is_err()
                {
                    return None;
                }
                let buf = res?;
                super::bridge::set_res_name(&buf, || format!("rtxpt_v2 {label} snap {i}"));
                ring.slots.push(buf);
                ring.was_used.push(false);
            }
        }
        let idx = ring.cursor % ring.slots.len();
        ring.cursor = ring.cursor.wrapping_add(1);
        let prev = ring.was_used[idx];
        ring.was_used[idx] = true;
        let cloned = ring.slots[idx].clone();
        ring.last_list_id = list_id;
        ring.last_src_ptr = src_ptr;
        ring.last_src_offset = src.offset;
        ring.last_slice = Some(BufferSlice { resource: cloned.clone(), offset: 0, size: copy_len });
        (cloned, prev)
    };
    let pre_state = if was_used {
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
    } else {
        D3D12_RESOURCE_STATE_COMMON
    };
    super::bridge::transition(list, &dst, pre_state, D3D12_RESOURCE_STATE_COPY_DEST);
    // SAFETY: `list.raw()` is open; `dst` is `COPY_DEST` and holds at least `copy_len` bytes.
    unsafe {
        list.raw().CopyBufferRegion(&dst, 0, &src.resource, src.offset, copy_len);
    }
    super::bridge::transition(
        list,
        &dst,
        D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    );
    list.keep(&src.resource);
    list.keep(&dst);
    list.noted_barrier();
    Some(BufferSlice { resource: dst, offset: 0, size: copy_len })
}

/// Snapshots GTA VI's live 116B routing buffer on the GPU timeline into an immutable 24-slot ring
/// so frame `N+1` can never overwrite frame `N`'s `t_RageRouting` while `N` is still in flight.
pub(crate) fn snapshot_routing(list: &super::bridge::V2List<'_>, src: &BufferSlice) {
    if let Some(slice) = snapshot_buf_ring(list, src, &ROUTING_RING, ROUTING_SLOT_BYTES, 116, "routing") {
        let ln = list.list_name();
        if ln != 0 {
            stage_binding(ln, |b| b.routing = Some(slice.clone()));
            with_state_mut(|s| {
                if s.routing.is_none() {
                    s.routing = Some(slice);
                }
            });
        } else {
            note_routing_and_attributes(slice, None);
        }
    }
}

/// Snapshots GTA VI's 68B RT instance attribute buffer (`1250dc0656b3c091:227`, `roots[0] + 1*32`).
pub(crate) fn snapshot_attributes(list: &super::bridge::V2List<'_>, src: &BufferSlice) {
    if let Some(slice) = snapshot_buf_ring(list, src, &ATTR_RING, ATTR_SLOT_BYTES, 68, "attributes") {
        let ln = list.list_name();
        if ln != 0 {
            stage_binding(ln, |b| b.attributes = Some(slice.clone()));
            with_state_mut(|s| {
                if s.attributes.is_none() {
                    s.attributes = Some(slice);
                }
            });
        } else {
            with_state_mut(|s| s.attributes = Some(slice));
        }
    }
}

/// Snapshots GTA VI's 32B tree shadow-card world-to-UV matrix buffer (`1250dc0656b3c091:236`, `roots[0] + 21*32`).
pub(crate) fn snapshot_shadow_cards(list: &super::bridge::V2List<'_>, src: &BufferSlice) {
    if let Some(slice) = snapshot_buf_ring(list, src, &SHADOW_CARDS_RING, SHADOW_CARD_SLOT_BYTES, 32, "shadow_cards") {
        let ln = list.list_name();
        if ln != 0 {
            stage_binding(ln, |b| b.shadow_cards = Some(slice.clone()));
            with_state_mut(|s| {
                if s.shadow_cards.is_none() {
                    s.shadow_cards = Some(slice);
                }
            });
        } else {
            with_state_mut(|s| s.shadow_cards = Some(slice));
        }
    }
}

/// Snapshots GTA VI's 1D entity tint table (`*scene` slot 36, 48B stride) into a 16B-aligned
/// GPU ring buffer so non-16B title offsets & dynamic ring overwrites never corrupt `t39` (`BUG-39`/`40`).
pub(crate) fn snapshot_entity_tint(list: &super::bridge::V2List<'_>, src: &BufferSlice) -> bool {
    static ENTITY_TINT_RING: Mutex<RoutingSnapshotRing> = Mutex::new(RoutingSnapshotRing {
        slots: Vec::new(),
        was_used: Vec::new(),
        cursor: 0,
        last_list_id: u64::MAX,
        last_src_ptr: 0,
        last_src_offset: 0,
        last_slice: None,
    });
    const ENTITY_TINT_SLOT_BYTES: u64 = 2 * 1024 * 1024;
    if let Some(slice) = snapshot_buf_ring(list, src, &ENTITY_TINT_RING, ENTITY_TINT_SLOT_BYTES, 48, "entity_tint") {
        let ln = list.list_name();
        if ln != 0 {
            stage_binding(ln, |b| b.entity_tint_table = Some(slice.clone()));
            with_state_mut(|s| {
                if s.entity_tint_table.is_none() {
                    s.entity_tint_table = Some(slice);
                }
            });
        } else {
            with_state_mut(|s| s.entity_tint_table = Some(slice));
        }
        return true;
    }
    false
}

/// Snapshots GTA VI's 1D tint-row float table (`*scene` slot 29, 8B stride — non-16B-aligned 50% of
/// the time!) into a 16B-aligned GPU ring buffer so `t40` always reads exact row floats (`BUG-39`).
pub(crate) fn snapshot_tint_rows(list: &super::bridge::V2List<'_>, src: &BufferSlice) -> bool {
    static TINT_ROW_RING: Mutex<RoutingSnapshotRing> = Mutex::new(RoutingSnapshotRing {
        slots: Vec::new(),
        was_used: Vec::new(),
        cursor: 0,
        last_list_id: u64::MAX,
        last_src_ptr: 0,
        last_src_offset: 0,
        last_slice: None,
    });
    const TINT_ROW_SLOT_BYTES: u64 = 512 * 1024;
    if let Some(slice) = snapshot_buf_ring(list, src, &TINT_ROW_RING, TINT_ROW_SLOT_BYTES, 8, "tint_rows") {
        let ln = list.list_name();
        if ln != 0 {
            stage_binding(ln, |b| b.tint_row_table = Some(slice.clone()));
            with_state_mut(|s| {
                if s.tint_row_table.is_none() {
                    s.tint_row_table = Some(slice);
                }
            });
        } else {
            with_state_mut(|s| s.tint_row_table = Some(slice));
        }
        return true;
    }
    false
}

/// Notes GTA VI's live StudioPed 8-layer material buffer (`lb 362`, `roots[0] + 22*32`, 3840 B/entry).
pub(crate) fn note_studio_ped_mat(list: &super::bridge::V2List<'_>, slice: BufferSlice) {
    if super::freeze::is_frozen() {
        return;
    }
    list.keep(&slice.resource);
    let ln = list.list_name();
    if ln != 0 {
        stage_binding(ln, |b| b.studio_ped_mat = Some(slice.clone()));
        with_state_mut(|s| {
            if s.studio_ped_mat.is_none() {
                s.studio_ped_mat = Some(slice);
            }
        });
    } else {
        with_state_mut(|s| s.studio_ped_mat = Some(slice));
    }
}

/// Notes GTA VI's live 1D vertex-color tint indirection tables from RTGI gather passes
/// (`3592426e3e9142d8` / `b58eb3ca6ee46427` / `aeb93e0888250bd3` / `a74a0746279f960d`, `roots[0]`):
/// `entity_tint` (`*scene + 36*32`, 48B stride) and `tint_rows` (`*scene + 29*32`, 8B stride).
pub(crate) fn note_tint_tables(
    list: &super::bridge::V2List<'_>,
    entity_tint: Option<BufferSlice>,
    tint_rows: Option<BufferSlice>,
) {
    if super::freeze::is_frozen() {
        return;
    }
    if let Some(ref e) = entity_tint {
        list.keep(&e.resource);
    }
    if let Some(ref r) = tint_rows {
        list.keep(&r.resource);
    }
    let ln = list.list_name();
    if ln != 0 {
        stage_binding(ln, |b| {
            if let Some(ref e) = entity_tint {
                b.entity_tint_table = Some(e.clone());
            }
            if let Some(ref r) = tint_rows {
                b.tint_row_table = Some(r.clone());
            }
        });
        with_state_mut(|s| {
            if s.entity_tint_table.is_none()
                && let Some(e) = entity_tint
            {
                s.entity_tint_table = Some(e);
            }
            if s.tint_row_table.is_none()
                && let Some(r) = tint_rows
            {
                s.tint_row_table = Some(r);
            }
        });
    } else {
        with_state_mut(|s| {
            if let Some(e) = entity_tint {
                s.entity_tint_table = Some(e);
            }
            if let Some(r) = tint_rows {
                s.tint_row_table = Some(r);
            }
        });
    }
}

const SSS_PROFILES_DUMP_STRIDE: u64 = 768; // 16 x 48B one-shot profile dump
static RING_SSS_PROFILES: Mutex<ReadbackRing> =
    Mutex::new(ReadbackRing::new("rtxpt_v2 sss profiles rb", SSS_PROFILES_DUMP_STRIDE));
static SSS_PROFILES_DUMPED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Notes GTA VI's live 48-byte SSS profile buffer (`*scene + 20*32` on RTShadowTrace32 passes or
/// `*scene + 0x5A0` on `TL_PS_PBR_MATERIAL_SKIN`, `128 x 48B`: `invD`, `worldRadius`, `profileFlags`, backlit params).
pub(crate) fn note_sss_profiles(list: &super::bridge::V2List<'_>, slice: BufferSlice) {
    if super::freeze::is_frozen() {
        return;
    }
    if !SSS_PROFILES_DUMPED.load(Ordering::Relaxed) && slice.size >= 48 {
        RING_SSS_PROFILES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .copy_from(list, &slice, SSS_PROFILES_DUMP_STRIDE);
    }
    list.keep(&slice.resource);
    with_state_mut(|s| s.sss_profiles = Some(slice));
}

/// Captures live global deferred material tuning constants from `*scene + 0x2C0`
/// (`+0x124` `g_RetroRoughness`, `+0x12C` `g_RetroIntensity`, `+0x144` `g_IridThicknessFade`).
pub(crate) fn note_mat_tuning_cbv(retro_rough: f32, retro_intensity: f32, irid_fade: f32) {
    if super::freeze::is_frozen() {
        return;
    }
    static ONCE_RAW: std::sync::Once = std::sync::Once::new();
    ONCE_RAW.call_once(|| {
        tracing::info!(
            retro_rough,
            retro_intensity,
            irid_fade,
            "RTXPT v2 read raw *scene+0x2C0 retroreflection & iridescence tuning CBV"
        );
    });
    if !retro_rough.is_finite()
        || !retro_intensity.is_finite()
        || !irid_fade.is_finite()
        || retro_rough < 0.0
        || retro_rough > 4.0
        || retro_intensity < 0.0
        || retro_intensity > 64.0
        || irid_fade < 0.0
        || irid_fade > 4.0
    {
        return;
    }
    static ONCE_LOG: std::sync::Once = std::sync::Once::new();
    ONCE_LOG.call_once(|| {
        tracing::info!(
            retro_rough,
            retro_intensity,
            irid_fade,
            "RTXPT v2 captured live *scene+0x2C0 retroreflection & iridescence tuning CBV"
        );
    });
    with_state_mut(|s| {
        s.mat_tuning_retro_rough = retro_rough.clamp(0.001, 1.0);
        s.mat_tuning_retro_intensity = retro_intensity;
        s.mat_tuning_irid_fade = irid_fade;
        s.has_mat_tuning = true;
    });
}

/// Captures live `*scene + 0x2C0[+0x13C/+0x140]` cloth `baseRoughDry` & bit-15 `sheenDesat` (`eb85ee57`/`677ea27c`).
pub(crate) fn note_cloth_tuning_cbv(base_rough: f32, sheen_desat: f32) {
    if super::freeze::is_frozen()
        || !base_rough.is_finite()
        || !sheen_desat.is_finite()
        || !(0.01..=1.0).contains(&base_rough)
        || !(0.0..=1.0).contains(&sheen_desat)
    {
        return;
    }
    static ONCE_CLOTH: std::sync::Once = std::sync::Once::new();
    ONCE_CLOTH.call_once(|| {
        tracing::info!(
            cloth_base_rough = base_rough,
            cloth_sheen_desat = sheen_desat,
            "RTXPT v2 captured live *scene+0x2C0[+0x13C/+0x140] cloth sheen/aniso tuning CBV"
        );
    });
    with_state_mut(|s| {
        s.cloth_base_rough = base_rough;
        s.cloth_sheen_desat = sheen_desat;
        s.has_cloth_tuning = true;
    });
}

/// Captures live POM height-offset depth scale (`s0`) from `*scene + 0x300` `[+0x134]`
/// (`7ee4f3096e91f950` `CS_HeightOffsetDepthGenFullscreen_60ee3c83_Wrapped`).
pub(crate) fn note_pom_depth_scale(pom_scale: f32) {
    if super::freeze::is_frozen() || !pom_scale.is_finite() || pom_scale <= 0.0 || pom_scale > 8.0 {
        return;
    }
    static ONCE_POM: std::sync::Once = std::sync::Once::new();
    ONCE_POM.call_once(|| {
        tracing::info!(
            pom_depth_scale = pom_scale,
            "RTXPT v2 captured live *scene+0x300[+0x134] POM height-offset depth scale"
        );
    });
    with_state_mut(|s| {
        s.pom_depth_scale = pom_scale;
        s.has_pom_depth_scale = true;
    });
}

/// BUG-64: Captures live `*scene + 0x16A0` (entry 181, 768 B = 16 × 3 `float4`) Deliot-Heitz
/// metallic flake & terrain glint profiles (`b2b24814` `matId 17`, `60aa3af5` `matId 26/27`).
pub(crate) fn note_glint_profiles_cbv(bytes: &[u8; 768]) {
    if super::freeze::is_frozen() {
        return;
    }
    let mut profs = Box::new([[0.0f32; 4]; 48]);
    let mut any_nonzero = false;
    for i in 0..48 {
        let base = i * 16;
        let v = [
            f32::from_le_bytes(bytes[base..base + 4].try_into().unwrap()),
            f32::from_le_bytes(bytes[base + 4..base + 8].try_into().unwrap()),
            f32::from_le_bytes(bytes[base + 8..base + 12].try_into().unwrap()),
            f32::from_le_bytes(bytes[base + 12..base + 16].try_into().unwrap()),
        ];
        if v.iter().any(|x| x.is_nan()) {
            return;
        }
        if v.iter().any(|&x| x != 0.0) {
            any_nonzero = true;
        }
        profs[i] = v;
    }
    if !any_nonzero {
        return;
    }
    let has_nonzero_s1 = (0..16usize).any(|id| profs[id * 3 + 1].iter().any(|&x| x != 0.0));
    static ONCE_GLINT_PROFS: std::sync::Once = std::sync::Once::new();
    static ONCE_GLINT_REAL: std::sync::Once = std::sync::Once::new();
    let log_profs = |tag: &str| {
        let mut summary = String::new();
        for id in 0..16usize {
            let s0 = profs[id * 3];
            let s1 = profs[id * 3 + 1];
            let s2 = profs[id * 3 + 2];
            if s0.iter().chain(s1.iter()).chain(s2.iter()).any(|&x| x != 0.0) {
                if !summary.is_empty() {
                    summary.push_str(" | ");
                }
                summary.push_str(&format!(
                    "p{id}:s0=[{:.2},{:.2},{:.2},{:.2}],s1=[{:.2},{:.2},{:.2},{:.2}],m={:.2}/{}",
                    s0[0], s0[1], s0[2], s0[3], s1[0], s1[1], s1[2], s1[3], s2[0], s2[1].to_bits()
                ));
            }
        }
        tracing::info!(
            tag,
            profiles = %summary,
            "RTXPT v2 captured live *scene+0x16A0 (entry 181) 16x48B Deliot-Heitz metallic flake glint profiles"
        );
    };
    ONCE_GLINT_PROFS.call_once(|| log_profs("first"));
    if has_nonzero_s1 {
        ONCE_GLINT_REAL.call_once(|| log_profs("active_s1"));
    }
    with_state_mut(|s| {
        s.glint_profiles = Some(profs);
    });
}

/// BUG-64 + BUG-54: Captures live `*scene + 0x2C0` `[+0x120]` (`g_GlintScale`) and
/// `[+0x128/+0x130/+0x150/+0x154]` (`matId 25` prismatic retroreflection & diffraction tuning).
pub(crate) fn note_glint_and_prism_2c0(
    glint_scale: f32,
    prism_rough: f32,
    prism_intensity: f32,
    diff_cone_fade: f32,
    diff_fresnel_floor: f32,
) {
    if super::freeze::is_frozen() {
        return;
    }
    let glint_ok = glint_scale.is_finite() && glint_scale > 1e-3 && glint_scale < 1.0e6;
    let prism_ok = prism_rough.is_finite()
        && prism_intensity.is_finite()
        && diff_cone_fade.is_finite()
        && diff_fresnel_floor.is_finite()
        && (0.0..=4.0).contains(&prism_rough)
        && (0.0..=128.0).contains(&prism_intensity)
        && (0.0..=4.0).contains(&diff_cone_fade)
        && (0.0..=4.0).contains(&diff_fresnel_floor);
    if !glint_ok && !prism_ok {
        return;
    }
    static ONCE_2C0_EXT: std::sync::Once = std::sync::Once::new();
    ONCE_2C0_EXT.call_once(|| {
        tracing::info!(
            glint_scale,
            prism_rough,
            prism_intensity,
            diff_cone_fade,
            diff_fresnel_floor,
            "RTXPT v2 captured live *scene+0x2C0 glint scale & matId 25 prismatic/diffraction CBV"
        );
    });
    with_state_mut(|s| {
        if glint_ok {
            s.glint_tuning_0[0] = glint_scale;
            s.has_glint_scale = true;
        }
        if prism_ok {
            s.prism_diff_0 = [
                prism_rough.clamp(0.001, 1.0),
                prism_intensity,
                diff_cone_fade.max(1e-4),
                diff_fresnel_floor.clamp(0.0, 1.0),
            ];
            s.has_prism_diff_2c0 = true;
        }
    });
}

/// BUG-62: Captures live `*scene + 0x2C0[+0x1FA]` half-float skin wetness threshold offset (`2c062bc4`).
pub(crate) fn note_skin_wet_thresh_2c0(wet_thresh_off: f32) {
    if super::freeze::is_frozen() || !wet_thresh_off.is_finite() || !(-0.45..=0.45).contains(&wet_thresh_off) {
        return;
    }
    with_state_mut(|s| {
        s.skin_wet_params[3] = wet_thresh_off;
    });
}

/// BUG-62: Captures live `*scene + 0x15C0` (entry 174: `+0x1C` minWetRough, `+0x20` wetRoughScale, `+0x34` wetIntensity).
pub(crate) fn note_skin_wet_15c0(min_wet_rough: f32, wet_rough_scale: f32, wet_intensity: f32) {
    if super::freeze::is_frozen() {
        return;
    }
    if !min_wet_rough.is_finite()
        || !wet_rough_scale.is_finite()
        || !wet_intensity.is_finite()
        || !(0.0..=1.0).contains(&min_wet_rough)
        || !(0.0..=16.0).contains(&wet_rough_scale)
        || !(0.0..=16.0).contains(&wet_intensity)
    {
        return;
    }
    static ONCE_SW15C0: std::sync::Once = std::sync::Once::new();
    ONCE_SW15C0.call_once(|| {
        tracing::info!(
            min_wet_rough,
            wet_rough_scale,
            wet_intensity,
            "RTXPT v2 captured live *scene+0x15C0 skin wetness CBV (entry 174)"
        );
    });
    with_state_mut(|s| {
        s.skin_wet_params[0] = min_wet_rough;
        s.skin_wet_params[1] = wet_rough_scale;
        s.skin_wet_params[2] = wet_intensity;
        s.has_skin_wet_15c0 = true;
    });
}

/// BUG-64 + BUG-54: Captures live `*scene + 0x300` `[+0x630]` (`retro_normal_tilt`),
/// `[+0x650..+0x678]` (glint wet thresholds, `minGlintFade`, near/far fade), and
/// `[+0x684/+0x688/+0x690]` (`matId 25` grating `d_gap_um`, `a_slit_um`, `N_periods`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn note_glint_and_prism_300(
    retro_normal_tilt: f32,
    wet_t0: f32,
    wet_t1: f32,
    min_glint_fade: f32,
    near_start: f32,
    near_width: f32,
    far_end: f32,
    far_width: f32,
    diff_gap_um: f32,
    diff_slit_um: f32,
    diff_n_periods: u32,
) {
    if super::freeze::is_frozen() {
        return;
    }
    let glint_ok = [wet_t0, wet_t1, min_glint_fade, near_start, near_width, far_end, far_width]
        .iter()
        .all(|v| v.is_finite() && v.abs() < 1.0e5);
    let diff_ok = diff_gap_um.is_finite()
        && diff_slit_um.is_finite()
        && diff_gap_um >= 0.0
        && diff_gap_um <= 1000.0
        && diff_slit_um > 0.0
        && diff_slit_um <= 1000.0
        && (1..=256).contains(&diff_n_periods);
    if !glint_ok && !diff_ok {
        return;
    }
    static ONCE_300_EXT: std::sync::Once = std::sync::Once::new();
    ONCE_300_EXT.call_once(|| {
        tracing::info!(
            retro_normal_tilt,
            wet_t0,
            wet_t1,
            min_glint_fade,
            near_start,
            near_width,
            far_end,
            far_width,
            diff_gap_um,
            diff_slit_um,
            diff_n_periods,
            "RTXPT v2 captured live *scene+0x300 glint fade & matId 25 hexagonal diffraction grating CBV"
        );
    });
    with_state_mut(|s| {
        if retro_normal_tilt.is_finite() && retro_normal_tilt.abs() <= 4.0 {
            s.retro_normal_tilt = retro_normal_tilt;
        }
        if glint_ok {
            s.glint_tuning_0[1] = wet_t0;
            s.glint_tuning_0[2] = wet_t1;
            s.glint_tuning_0[3] = min_glint_fade.clamp(0.0, 1.0);
            s.glint_tuning_1 = [near_start, near_width, far_end, far_width];
            s.has_glint_fade = true;
        }
        if diff_ok {
            s.prism_diff_1 = [diff_gap_um, diff_slit_um, f32::from_bits(diff_n_periods), 1.0];
            s.has_prism_diff_300 = true;
        }
    });
}

/// Captures live neutral reference diffuse reflectance `s0` from `*scene + 0x1640` `[+0x40]`
/// (`TL_PS_PBR_MATERIAL_STANDARD` `1cd9bc634417a981:0x4dbc-0x4ec8`), used to compute exact retail
/// `primary_color.a = dot(L_spec + s0 * E_diff, luma)` for both `ComputeSceneHistogramCS` and
/// `LuminanceMinMaxDownsampleInitCS` (`ScreenEffect::DarkEdges` vertical contrast).
pub(crate) fn note_albedo_free_ref_scale(s0: f32) {
    if super::freeze::is_frozen() || !s0.is_finite() || s0 <= 1e-4 || s0 > 4.0 {
        return;
    }
    static ONCE_S0: std::sync::Once = std::sync::Once::new();
    ONCE_S0.call_once(|| {
        tracing::info!(
            albedo_free_ref_scale = s0,
            "RTXPT v2 captured live *scene+0x1640[+0x40] albedo-free luminance reference reflectance s0"
        );
    });
    with_state_mut(|s| {
        s.albedo_free_ref_scale = s0;
        s.has_albedo_free_ref_scale = true;
    });
}

/// Captures retail `CS_ScreenSpaceBentCones` cone-cone specular occlusion strength
/// `CBV[*scene + 0x2C0][+0x228]` (`1cd9bc63:004a04` / `d45b2b89:0055c4`).
pub(crate) fn note_bent_cone_spec_strength(strength: f32) {
    if super::freeze::is_frozen() || !strength.is_finite() || !(0.0..=4.0).contains(&strength) {
        return;
    }
    static ONCE_STR: std::sync::Once = std::sync::Once::new();
    ONCE_STR.call_once(|| {
        tracing::info!(
            spec_occ_strength = strength,
            "RTXPT v2 captured live *scene+0x2C0[+0x228] BentCones specOccStrength"
        );
    });
    with_state_mut(|s| {
        s.bent_cone_spec_strength = strength;
        s.has_bent_cone_spec_strength = true;
    });
}

/// Captures retail `CS_ScreenSpaceBentCones` specular occlusion curve `[roughSlope, visMin, visMax]`
/// from `CBV[*scene + 0x1640][+0x44..+0x50]` (`1cd9bc63:004b08` / `d45b2b89:0056c8`).
pub(crate) fn note_bent_cone_spec_curve(rough_slope: f32, vis_min: f32, vis_max: f32) {
    if super::freeze::is_frozen()
        || !rough_slope.is_finite()
        || !vis_min.is_finite()
        || !vis_max.is_finite()
        || (vis_max - vis_min).abs() < 1e-4
    {
        return;
    }
    static ONCE_CURVE: std::sync::Once = std::sync::Once::new();
    ONCE_CURVE.call_once(|| {
        tracing::info!(
            rough_slope,
            vis_min,
            vis_max,
            "RTXPT v2 captured live *scene+0x1640[+0x44..+0x50] BentCones specOcc curve"
        );
    });
    with_state_mut(|s| {
        s.bent_cone_spec_curve = [rough_slope, vis_min, vis_max];
        s.has_bent_cone_spec_curve = true;
    });
}

/// Captures retail `CS_FinalGather` (`20b29129` / `940c2635` / `2dc364df`) `t_RageBentCones`
/// diffuse micro-occlusion CBV parameters from `roots[1]+0x240`:
/// `+0xDC` opaque strength, `+0xF8` translucent (`matId == 5`) strength, `+0xE0` near exp,
/// `+0xE4` far exp, `+0x1FC` alt far exp.
pub(crate) fn note_bent_cone_diff_params(
    opaque_str: f32,
    trans_str: f32,
    exp_near: f32,
    exp_far: f32,
    exp_far_alt: f32,
) {
    if super::freeze::is_frozen()
        || !opaque_str.is_finite()
        || !trans_str.is_finite()
        || !exp_near.is_finite()
        || !exp_far.is_finite()
        || !(0.0..=4.0).contains(&opaque_str)
        || !(0.0..=4.0).contains(&trans_str)
        || !(0.05..=8.0).contains(&exp_near)
        || !(0.05..=8.0).contains(&exp_far)
    {
        return;
    }
    static ONCE_DIFF_BC: std::sync::Once = std::sync::Once::new();
    ONCE_DIFF_BC.call_once(|| {
        tracing::info!(
            opaque_str,
            trans_str,
            exp_near,
            exp_far,
            exp_far_alt,
            "RTXPT v2 captured live CS_FinalGather (roots[1]+0x240) BentCones diffuse micro-occlusion CBV"
        );
    });
    let exp_out = if exp_far_alt.is_finite() && (0.05..=8.0).contains(&exp_far_alt) {
        exp_far_alt
    } else {
        exp_far
    };
    let op_u16 = ((opaque_str.clamp(0.0, 4.0) / 4.0) * 65535.0).round() as u32;
    let tr_u16 = ((trans_str.clamp(0.0, 4.0) / 4.0) * 65535.0).round() as u32;
    let packed_str = f32::from_bits((op_u16 & 0xFFFF) | ((tr_u16 & 0xFFFF) << 16));
    with_state_mut(|s| {
        s.bent_cone_diff_params = [packed_str, exp_near, exp_far, exp_out];
        s.has_bent_cone_diff_params = true;
    });
}

/// Notes GTA VI's unified Stage-2 RT material resolve live GPU tables captured zero-copy from `*scene`.
pub(crate) fn note_stage2_mat_tables(list: &super::bridge::V2List<'_>, tables: Stage2MatTables) {
    if super::freeze::is_frozen() {
        return;
    }
    tables.keep_on(list);
    let ln = list.list_name();
    if ln != 0 {
        stage_binding(ln, |b| b.stage2_mat_tables.merge_from(&tables));
        with_state_mut(|s| {
            if s.stage2_mat_tables.mat_heap.is_none() {
                s.stage2_mat_tables.merge_from(&tables);
            }
        });
    } else {
        with_state_mut(|s| s.stage2_mat_tables.merge_from(&tables));
    }
}

// ---------------------------------------------------------------------------
// Native Submit-Order Binding Commit & Descriptor Patching (Zero Cross-Thread Races)
// ---------------------------------------------------------------------------
//
// Native Darner records command lists across 8 parallel CPU threads (`Recorder` instances).
// Publishing `snapshot_buf_ring` slots or TLAS builds to `FRAME_INPUTS` at record time lets
// Frame N+1's compute thread overwrite Frame N's descriptors with unexecuted ring slots!
// Instead, every Compute snapshot is staged under its monotonic `Open::name` (`list_name`)
// and committed strictly in exact GPU submission order inside `submit.rs::Order::Run(open)`,
// which then patches each Stage-3 Graphics list's dedicated descriptor ring right before
// `ID3D12CommandQueue::ExecuteCommandLists`.

#[derive(Default)]
struct PendingListBindings {
    routing: Option<BufferSlice>,
    attributes: Option<BufferSlice>,
    shadow_cards: Option<BufferSlice>,
    studio_ped_mat: Option<BufferSlice>,
    entity_tint_table: Option<BufferSlice>,
    tint_row_table: Option<BufferSlice>,
    sky_cube: Option<ID3D12Resource>,
    cloud_shadow: Option<ID3D12Resource>,
    inv_pre_exposure: Option<BufferSlice>,
    stage2_mat_tables: Stage2MatTables,
    live_light_recs: Option<BufferSlice>,
    live_light_cols: Option<BufferSlice>,
    live_shadow_tbl: Option<BufferSlice>,
    live_light_compute_eye: Option<[f32; 3]>,
    tlas: Vec<TlasSnapshot>,
    omm_routes: Vec<(u64, u32, u32)>,
}

pub(crate) struct SubmitPatchTarget {
    pub device: ID3D12Device,
    pub seen_cpu_start: usize,
    pub seen_inc: usize,
    pub base_slot: u32,
    pub srv_off: u32,
    pub mat_tables_off: u32,
    pub patch_shadow_cards: bool,
    pub patch_inv_pre_exp: bool,
    pub local_srv_base: Option<u32>,
    pub patch_live_lights: bool,
    pub fallback_cube: ID3D12Resource,
    pub omm_patches: Vec<super::omm_baker::OmmCbvPatch>,
}

static PENDING_LIST_BINDINGS: OnceLock<Mutex<std::collections::HashMap<u64, PendingListBindings>>> =
    OnceLock::new();
static PENDING_SUBMIT_PATCHES: OnceLock<Mutex<std::collections::HashMap<u64, Vec<SubmitPatchTarget>>>> =
    OnceLock::new();

fn stage_binding(list_name: u64, f: impl FnOnce(&mut PendingListBindings)) {
    if list_name == 0 {
        return;
    }
    let m = PENDING_LIST_BINDINGS.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
    if g.len() > 256 {
        let min_keep = list_name.saturating_sub(128);
        g.retain(|&k, _| k >= min_keep);
    }
    f(g.entry(list_name).or_default());
}

pub(crate) fn stage_list_tlas(list_name: u64, snap: TlasSnapshot) {
    stage_binding(list_name, |b| b.tlas.push(snap));
}

pub(crate) fn stage_list_omm_routes(list_name: u64, routes: Vec<(u64, u32, u32)>) {
    if routes.is_empty() {
        return;
    }
    stage_binding(list_name, |b| b.omm_routes = routes);
}

pub(crate) fn register_submit_patch(list_name: u64, target: SubmitPatchTarget) {
    if list_name == 0 {
        return;
    }
    let m = PENDING_SUBMIT_PATCHES.get_or_init(|| Mutex::new(std::collections::HashMap::new()));
    let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
    if g.len() > 128 {
        let min_keep = list_name.saturating_sub(64);
        g.retain(|&k, _| k >= min_keep);
    }
    g.entry(list_name).or_default().push(target);
}

pub(crate) fn append_submit_omm_patches(list_name: u64, patches: Vec<super::omm_baker::OmmCbvPatch>) {
    if list_name == 0 || patches.is_empty() {
        return;
    }
    if let Some(m) = PENDING_SUBMIT_PATCHES.get()
        && let Some(targets) = m.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&list_name)
        && let Some(target) = targets.last_mut()
    {
        target.omm_patches.extend(patches);
    }
}

/// Called from `submit.rs::Submission::go` (`Order::Run(open)`) strictly in exact GPU submission
/// order BEFORE `ExecuteCommandLists`.
pub(crate) fn on_list_submit(list_name: u64) {
    if list_name == 0 {
        return;
    }
    if let Some(m) = PENDING_LIST_BINDINGS.get()
        && let Some(b) = m.lock().unwrap_or_else(|e| e.into_inner()).remove(&list_name)
    {
        for t in b.tlas {
            super::bridge::tlas::commit_submitted_tlas(t);
        }
        if !b.omm_routes.is_empty() {
            super::omm_baker::commit_submitted_routes(&b.omm_routes);
        }
        with_state_mut(|s| {
            if let Some(v) = b.routing {
                s.routing = Some(v);
            }
            if let Some(v) = b.attributes {
                s.attributes = Some(v);
            }
            if let Some(v) = b.shadow_cards {
                s.shadow_cards = Some(v);
            }
            if let Some(v) = b.studio_ped_mat {
                s.studio_ped_mat = Some(v);
            }
            if let Some(v) = b.entity_tint_table {
                s.entity_tint_table = Some(v);
            }
            if let Some(v) = b.tint_row_table {
                s.tint_row_table = Some(v);
            }
            if let Some(v) = b.sky_cube {
                s.sky_cube = Some(v);
            }
            if let Some(v) = b.cloud_shadow {
                s.cloud_shadow = Some(v);
            }
            if let Some(v) = b.inv_pre_exposure {
                s.inv_pre_exposure = Some(v);
            }
            s.stage2_mat_tables.merge_from(&b.stage2_mat_tables);
            if let Some(v) = b.live_light_recs {
                s.live_light_recs = Some(v);
            }
            if let Some(v) = b.live_light_cols {
                s.live_light_cols = Some(v);
            }
            if let Some(v) = b.live_shadow_tbl {
                s.live_shadow_tbl = Some(v);
            }
            if let Some(v) = b.live_light_compute_eye {
                s.live_light_compute_eye = Some(v);
            }
        });
    }
    if let Some(m) = PENDING_SUBMIT_PATCHES.get()
        && let Some(targets) = m.lock().unwrap_or_else(|e| e.into_inner()).remove(&list_name)
    {
        let snap = latest_snapshot();
        let tlas_opt = super::bridge::tlas::latest_top_level();
        for target in &targets {
        let cpu = |slot: u32| D3D12_CPU_DESCRIPTOR_HANDLE {
            ptr: target.seen_cpu_start + (slot as usize) * target.seen_inc,
        };
        let slot_cpu = |off: u32| cpu(target.base_slot + off);
        let srv_off = target.srv_off;
        let mat_off = target.mat_tables_off;
        let dev = &target.device;

        if let Some(ref tlas) = tlas_opt {
            super::execute::write_tlas_srv(dev, tlas.tlas_gpu, slot_cpu(srv_off));
            if let Some(ref inst_buf) = tlas.instance_descs {
                super::execute::write_raw_srv(dev, &inst_buf.resource, inst_buf.offset, inst_buf.size, slot_cpu(srv_off + 2));
            }
            if let Some(ref pool) = tlas.positions_pool {
                // SAFETY: live pool buffer.
                let pool_sz = unsafe { pool.GetDesc().Width };
                super::execute::write_raw_srv(dev, pool, 0, pool_sz.min(u64::from(u32::MAX) * 4), slot_cpu(srv_off + 5));
                if let Some((at, len)) = tlas.instance_offsets {
                    super::execute::write_raw_srv(dev, pool, at, len, slot_cpu(srv_off + 7));
                }
            }
        }
        if let Some(ref routing) = snap.routing {
            super::execute::write_raw_srv(dev, &routing.resource, routing.offset, routing.size, slot_cpu(srv_off + 1));
        }
        for p in &target.omm_patches {
            if snap.routing.is_some()
                && let Some((inst_contrib, inst_id)) = super::omm_baker::lookup_submitted_route(p.title_blas_va)
            {
                super::omm_baker::patch_cbv_route(
                    p.cbv_cpu_ptr,
                    (inst_contrib.wrapping_add(p.geom_idx)) & 0x3FFF,
                    inst_id,
                );
            } else {
                super::omm_baker::patch_cbv_route(p.cbv_cpu_ptr, 0xFFFF_FFFF, 0);
            }
        }
        if let Some(ref attrs) = snap.attributes {
            super::execute::write_raw_srv(dev, &attrs.resource, attrs.offset, attrs.size, slot_cpu(srv_off + 3));
        }
        if target.patch_shadow_cards
            && let Some(ref cards) = snap.shadow_cards
        {
            super::execute::write_raw_srv(dev, &cards.resource, cards.offset, cards.size, slot_cpu(srv_off + 6));
        }
        if let Some(ref spm) = snap.studio_ped_mat {
            super::execute::write_raw_srv(dev, &spm.resource, spm.offset, spm.size, slot_cpu(srv_off + 9));
        }
        if let Some(ref ett) = snap.entity_tint_table {
            super::execute::write_raw_srv(dev, &ett.resource, ett.offset, ett.size, slot_cpu(srv_off + 39));
        }
        if let Some(ref trt) = snap.tint_row_table {
            super::execute::write_raw_srv(dev, &trt.resource, trt.offset, trt.size, slot_cpu(srv_off + 40));
        }
        let cube = snap.sky_cube.as_ref().unwrap_or(&target.fallback_cube);
        super::execute::write_cube_srv(dev, cube, slot_cpu(srv_off + 10));
        if let Some(ref cloud) = snap.cloud_shadow {
            // SAFETY: live cloud shadow texture.
            let cfmt = super::execute::concrete_srv_format(unsafe { cloud.GetDesc().Format });
            super::execute::write_tex2d_srv(dev, cloud, cfmt, slot_cpu(srv_off + 29));
        }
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
                    super::execute::write_raw_srv(dev, &buf.resource, buf.offset, buf.size, slot_cpu(mat_off + idx as u32));
                } else {
                    super::execute::write_raw_srv_aligned(dev, &buf.resource, buf.offset, buf.size, slot_cpu(mat_off + idx as u32));
                }
            }
        }
        if target.patch_inv_pre_exp
            && let Some(ref inv_pe) = snap.inv_pre_exposure
        {
            super::execute::write_raw_srv(dev, &inv_pe.resource, inv_pe.offset, inv_pe.size, slot_cpu(mat_off + 15));
        }
        if target.patch_live_lights
            && let Some(lp_base) = target.local_srv_base
        {
            if let (Some(lr), Some(lc)) = (&snap.live_light_recs, &snap.live_light_cols) {
                super::execute::write_raw_srv(dev, &lr.resource, lr.offset, lr.size, cpu(lp_base));
                super::execute::write_raw_srv(dev, &lc.resource, lc.offset, lc.size, cpu(lp_base + 1));
            }
            if let Some(ref lst) = snap.live_shadow_tbl {
                super::execute::write_raw_srv(dev, &lst.resource, lst.offset, lst.size, cpu(lp_base + 2));
            }
        }
        }
    }
}

pub fn note_routing_and_attributes(routing: BufferSlice, attributes: Option<BufferSlice>) {
    with_state_mut(|s| {
        s.routing = Some(routing);
        if attributes.is_some() {
            s.attributes = attributes;
        }
    });
}

pub fn note_gbuf_extras(extra3: usize, extra4: usize, wetness: usize) {
    with_state_mut(|s| {
        s.gbuf_extra3 = extra3;
        s.gbuf_extra4 = extra4;
        if wetness != 0 {
            s.gbuf_wetness = wetness;
        }
    });
}

pub fn note_gbuf_interior(stencil: usize, interior_mask: usize) {
    with_state_mut(|s| {
        if stencil != 0 {
            s.gbuf_stencil = stencil;
        }
        if interior_mask != 0 {
            s.gbuf_interior_mask = interior_mask;
        }
    });
}

pub fn note_hair_luts(luts: [Option<ID3D12Resource>; 4]) {
    with_state_mut(|s| {
        s.hair_luts = luts;
    });
}

pub fn note_tlas(near: TlasSnapshot) {
    with_state_mut(|s| s.near_tlas = Some(near));
}

static ACTIVE_VIEW_HEAP: AtomicUsize = AtomicUsize::new(0);

/// Notes the title's live shader-visible view descriptor heap pointer (`This` as `usize`).
pub(crate) fn note_active_view_heap(heap_this: usize) {
    if heap_this != 0 {
        ACTIVE_VIEW_HEAP.store(heap_this, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------------------
// Generic 4-slot GPU -> CPU readback ring (zero stalls, >= 2 frames latency)
// ---------------------------------------------------------------------------

const RING_SLOTS: usize = 4;

struct ReadbackRing {
    label: &'static str,
    stride: u64,
    buffer: Option<ID3D12Resource>,
    mapped: usize,
    slot_frames: [u64; RING_SLOTS],
    slot_bytes: [usize; RING_SLOTS],
    last_copy_frame: u64,
    last_polled_frame: u64,
}

impl ReadbackRing {
    const fn new(label: &'static str, stride: u64) -> Self {
        Self {
            label,
            stride,
            buffer: None,
            mapped: 0,
            slot_frames: [0; RING_SLOTS],
            slot_bytes: [0; RING_SLOTS],
            last_copy_frame: 0,
            last_polled_frame: 0,
        }
    }

    fn copy_from(&mut self, list: &super::bridge::V2List<'_>, src: &BufferSlice, max_bytes: u64) {
        let frame = super::bridge::presented_frame() + 1;
        if self.last_copy_frame == frame || src.size == 0 {
            return;
        }
        if self.buffer.is_none() {
            if super::freeze::is_frozen() {
        return;
    }
    let device = list.device();
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: self.stride * (RING_SLOTS as u64),
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut res: Option<ID3D12Resource> = None;
            // SAFETY: creating a readback ring buffer on a live D3D12 device.
            if unsafe {
                device.CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut res,
                )
            }
            .is_err()
            {
                return;
            }
            let Some(rb) = res else { return };
            let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
            // SAFETY: persistent map of readback buffer read only >= 2 frames after GPU copy.
            if unsafe { rb.Map(0, None, Some(&mut ptr)) }.is_err() || ptr.is_null() {
                return;
            }
            super::bridge::set_res_name(&rb, || self.label.into());
            self.buffer = Some(rb);
            self.mapped = ptr as usize;
        }
        let Some(dst) = self.buffer.clone() else { return };
        let copy_len = src.size.min(max_bytes).min(self.stride);
        let slot = (frame as usize) % RING_SLOTS;
        let dst_off = (slot as u64) * self.stride;
        // SAFETY: `list.list` is open; `copy_len <= src.size` and `dst_off + copy_len <= ring width`.
        unsafe {
            list.raw()
                .CopyBufferRegion(&dst, dst_off, &src.resource, src.offset, copy_len);
        }
        list.keep(&src.resource);
        list.keep(&dst);
        self.slot_frames[slot] = frame;
        self.slot_bytes[slot] = copy_len as usize;
        self.last_copy_frame = frame;
    }

    fn latest_ready_slot(&self, now: u64) -> Option<(usize, u64)> {
        if self.mapped == 0 {
            return None;
        }
        self.slot_frames
            .iter()
            .enumerate()
            .filter(|&(_, &f)| f != 0 && now.saturating_sub(f) >= 2 && now.saturating_sub(f) <= 32)
            .max_by_key(|&(_, &f)| f)
            .map(|(slot, &frame)| (slot, frame))
    }

    fn slot_slice(&self, slot: usize) -> &[u8] {
        let len = self.slot_bytes[slot].min(self.stride as usize);
        let src = (self.mapped + slot * (self.stride as usize)) as *const u8;
        // SAFETY: `self.mapped` is persistently mapped and `slot` completed >= 2 frames ago.
        unsafe { std::slice::from_raw_parts(src, len) }
    }

    /// Zero-allocation poll callback that runs ONLY when a newer completed frame (`>= 2` frames old)
    /// is available since `last_polled_frame`.
    fn poll_latest_with<R>(&mut self, now: u64, f: impl FnOnce(&[u8], u64) -> R) -> Option<R> {
        let (slot, frame) = self.latest_ready_slot(now)?;
        if frame == self.last_polled_frame {
            return None;
        }
        self.last_polled_frame = frame;
        Some(f(self.slot_slice(slot), frame))
    }
}

const LIGHT_RECS_STRIDE: u64 = 256 * 1024; // 512 x 512B
const LIGHT_COLS_STRIDE: u64 = 8 * 1024; // 512 x 16B
const LOD_LIGHT_CFG_STRIDE: u64 = 256;
const LOD_LIGHT_RECS_STRIDE: u64 = 144 * 1024; // up to 1602 x 92B distant LOD lights
const SHADOW_TBL_STRIDE: u64 = 52_224; // 384 x 136B (256B aligned)
const SUN_PKT_STRIDE: u64 = 256;
const SUN_LUT_STRIDE: u64 = 4096;
const CLOUD_PROBE_STRIDE: u64 = 1536; // 5 rows x 256B = 1280B (aligned)
const EXP_PKT_STRIDE: u64 = 256;

struct LightRecsRing {
    rb: ReadbackRing,
    slot_eyes: [Option<[f32; 3]>; RING_SLOTS],
}
static RING_LIGHT_RECS: Mutex<LightRecsRing> = Mutex::new(LightRecsRing {
    rb: ReadbackRing::new("rtxpt_v2 light recs rb", LIGHT_RECS_STRIDE),
    slot_eyes: [None; RING_SLOTS],
});
static RING_LIGHT_COLS: Mutex<ReadbackRing> =
    Mutex::new(ReadbackRing::new("rtxpt_v2 light cols rb", LIGHT_COLS_STRIDE));
struct LodCfgRing {
    rb: ReadbackRing,
    slot_cpu: [Option<[u8; 144]>; RING_SLOTS],
}
static RING_LOD_LIGHT_CFG: Mutex<LodCfgRing> = Mutex::new(LodCfgRing {
    rb: ReadbackRing::new("rtxpt_v2 lod light cfg rb", LOD_LIGHT_CFG_STRIDE),
    slot_cpu: [None; RING_SLOTS],
});
static RING_LOD_LIGHT_RECS: Mutex<ReadbackRing> =
    Mutex::new(ReadbackRing::new("rtxpt_v2 lod light recs rb", LOD_LIGHT_RECS_STRIDE));
static RING_MASTER_LOD_RECS: Mutex<ReadbackRing> =
    Mutex::new(ReadbackRing::new("rtxpt_v2 master lod light recs rb", LOD_LIGHT_RECS_STRIDE));
static RING_SHADOW_TBL: Mutex<ReadbackRing> =
    Mutex::new(ReadbackRing::new("rtxpt_v2 shadow table rb", SHADOW_TBL_STRIDE));
static RING_SUN_S0: Mutex<ReadbackRing> =
    Mutex::new(ReadbackRing::new("rtxpt_v2 sun s0 rb", SUN_PKT_STRIDE));
static RING_SUN_S48: Mutex<ReadbackRing> =
    Mutex::new(ReadbackRing::new("rtxpt_v2 sun s48 rb", SUN_PKT_STRIDE));
static RING_SKY_S48: Mutex<ReadbackRing> =
    Mutex::new(ReadbackRing::new("rtxpt_v2 sky s48 rb", SUN_PKT_STRIDE));
static RING_CLOUD_S48: Mutex<ReadbackRing> =
    Mutex::new(ReadbackRing::new("rtxpt_v2 cloud s48 rb", SUN_PKT_STRIDE));
static RING_SUN_S61: Mutex<ReadbackRing> =
    Mutex::new(ReadbackRing::new("rtxpt_v2 sun s61 rb", SUN_PKT_STRIDE));
static RING_TITLE_EXP: Mutex<ReadbackRing> =
    Mutex::new(ReadbackRing::new("rtxpt_v2 title exp rb", EXP_PKT_STRIDE));
static RING_INV_PRE_EXP: Mutex<ReadbackRing> =
    Mutex::new(ReadbackRing::new("rtxpt_v2 inv pre exp rb", EXP_PKT_STRIDE));

struct SunConeRing {
    rb: ReadbackRing,
    slot_cpu: [Option<[u8; 32]>; RING_SLOTS],
}

static RING_SUN_CONE: Mutex<SunConeRing> = Mutex::new(SunConeRing {
    rb: ReadbackRing::new("rtxpt_v2 sun cone rb", SUN_PKT_STRIDE),
    slot_cpu: [None; RING_SLOTS],
});

struct CloudMatRing {
    rb: ReadbackRing,
    slot_cpu: [Option<[u8; 48]>; RING_SLOTS],
    slot_eyes: [[f32; 3]; RING_SLOTS],
}

static RING_CLOUD_MAT: Mutex<CloudMatRing> = Mutex::new(CloudMatRing {
    rb: ReadbackRing::new("rtxpt_v2 cloud s15 rb", SUN_PKT_STRIDE),
    slot_cpu: [None; RING_SLOTS],
    slot_eyes: [[0.0; 3]; RING_SLOTS],
});

struct SunLutRing {
    buffer: Option<ID3D12Resource>,
    mapped: usize,
    slot_frames: [u64; RING_SLOTS],
    slot_meta: [(u32, u32); RING_SLOTS],
    last_copy_frame: u64,
}

static RING_SUN_LUT: Mutex<SunLutRing> = Mutex::new(SunLutRing {
    buffer: None,
    mapped: 0,
    slot_frames: [0; RING_SLOTS],
    slot_meta: [(0, 0); RING_SLOTS],
    last_copy_frame: 0,
});

struct CloudProbeRing {
    buffer: Option<ID3D12Resource>,
    mapped: usize,
    slot_frames: [u64; RING_SLOTS],
    slot_meta: [(u32, u32, u32, f32, f32); RING_SLOTS], // (fmt, bw, bh, z0, min_shadow)
    last_copy_frame: u64,
}

static RING_CLOUD_PROBE: Mutex<CloudProbeRing> = Mutex::new(CloudProbeRing {
    buffer: None,
    mapped: 0,
    slot_frames: [0; RING_SLOTS],
    slot_meta: [(0, 0, 0, 0.0, 0.0); RING_SLOTS],
    last_copy_frame: 0,
});

fn decode_cloud_probe_max(bytes: &[u8], fmt: u32, bw: u32, bh: u32, z0: f32, min_shadow: f32) -> Option<f32> {
    if bw == 0 || bh == 0 || !z0.is_finite() {
        return None;
    }
    let mut best = 0.0_f32;
    let mut any_valid = false;
    for row in 0..bh as usize {
        let row_off = row * 256;
        for col in 0..bw as usize {
            let cs = match fmt {
                10 => {
                    let off = row_off + col * 8;
                    if off + 8 > bytes.len() { continue; }
                    let h = |k: usize| u16::from_le_bytes([bytes[off + k], bytes[off + k + 1]]);
                    [
                        super::rage_decode::f16_to_f32(h(0)),
                        super::rage_decode::f16_to_f32(h(2)),
                        super::rage_decode::f16_to_f32(h(4)),
                    ]
                }
                2 => {
                    let off = row_off + col * 16;
                    if off + 16 > bytes.len() { continue; }
                    let f = |k: usize| f32::from_le_bytes([bytes[off + k], bytes[off + k + 1], bytes[off + k + 2], bytes[off + k + 3]]);
                    [f(0), f(4), f(8)]
                }
                26 => {
                    let off = row_off + col * 4;
                    if off + 4 > bytes.len() { continue; }
                    let w = u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
                    [decode_f11(w & 0x7FF), decode_f11((w >> 11) & 0x7FF), decode_f10((w >> 22) & 0x3FF)]
                }
                _ => return None,
            };
            if !cs.iter().all(|v| v.is_finite()) {
                continue;
            }
            let optical_depth = cs[2].min((z0 * cs[1] - cs[0]).max(0.0));
            let trans = ((-1.44269504_f32 * optical_depth).exp2() + min_shadow).clamp(0.0, 1.0);
            best = best.max(trans);
            any_valid = true;
        }
    }
    any_valid.then(|| best.clamp(0.01, 1.0))
}

/// Copies a tiny 5x5 texel neighborhood of `t_CloudShadowMap` around the camera origin so uniform
/// cloud cover scales sun radiance continuously with zero binary stochastic sun spikes.
pub(crate) fn capture_cloud_shadow_probe(list: &super::bridge::V2List<'_>, tex: &ID3D12Resource) {
    if super::freeze::is_frozen() || (!super::is_armed() && super::dump_dir().is_none()) {
        return;
    }
    // Cloud probe readback is forensic dump-only telemetry (`cloud_base_max` in `meta.json`).
    if super::dump_dir().is_none() {
        return;
    }
    let cs = state().lock().unwrap_or_else(|e| e.into_inner()).cloud_shadow_params;
    if !cs.valid {
        return;
    }
    let u0 = cs.rows[0][3];
    let v0 = cs.rows[1][3];
    let z0 = cs.rows[2][3];
    if !(0.02..=0.98).contains(&u0) || !(0.02..=0.98).contains(&v0) || !z0.is_finite() {
        return;
    }
    let frame = super::bridge::presented_frame() + 1;
    let mut ring = RING_CLOUD_PROBE.lock().unwrap_or_else(|e| e.into_inner());
    if ring.last_copy_frame == frame {
        return;
    }
    // SAFETY: live texture resource.
    let tdesc = unsafe { tex.GetDesc() };
    let fmt = tdesc.Format;
    if !matches!(fmt.0, 10 | 2 | 26) {
        return;
    }
    let mip = if tdesc.MipLevels > 1 { 1u32 } else { 0u32 };
    let mw = ((tdesc.Width as u32) >> mip).max(1);
    let mh = (tdesc.Height >> mip).max(1);
    let cx = ((u0 * mw as f32).floor() as i32).clamp(0, mw as i32 - 1) as u32;
    let cy = ((v0 * mh as f32).floor() as i32).clamp(0, mh as i32 - 1) as u32;
    let x0 = cx.saturating_sub(2).min(mw.saturating_sub(5));
    let y0 = cy.saturating_sub(2).min(mh.saturating_sub(5));
    let bw = (mw - x0).min(5).max(1);
    let bh = (mh - y0).min(5).max(1);

    if ring.buffer.is_none() {
        if super::freeze::is_frozen() {
        return;
    }
    let device = list.device();
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: CLOUD_PROBE_STRIDE * (RING_SLOTS as u64),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut res: Option<ID3D12Resource> = None;
        // SAFETY: creating a 6 KiB readback ring buffer on a live D3D12 device.
        if unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut res,
            )
        }
        .is_err()
        {
            return;
        }
        let Some(rb) = res else { return };
        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        // SAFETY: persistent map read only >= 2 frames after GPU copy.
        if unsafe { rb.Map(0, None, Some(&mut ptr)) }.is_err() || ptr.is_null() {
            return;
        }
        super::bridge::set_res_name(&rb, || "rtxpt_v2 cloud probe rb".into());
        ring.buffer = Some(rb);
        ring.mapped = ptr as usize;
    }
    let Some(dst) = ring.buffer.clone() else { return };
    let slot = (frame as usize) % RING_SLOTS;
    let dst_off = (slot as u64) * CLOUD_PROBE_STRIDE;
    let src_loc = D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(tex.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: mip },
    };
    let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(dst.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: dst_off,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: fmt,
                    Width: bw,
                    Height: bh,
                    Depth: 1,
                    RowPitch: 256,
                },
            },
        },
    };
    let box_patch = D3D12_BOX { left: x0, top: y0, front: 0, right: x0 + bw, bottom: y0 + bh, back: 1 };
    // SAFETY: open list; `tex` is bound as NON_PIXEL_SHADER_RESOURCE in `2561af9577c47289`.
    super::bridge::transition(
        list,
        tex,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
    );
    unsafe {
        list.raw().CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, Some(&box_patch));
        let mut s = src_loc;
        let mut d = dst_loc;
        std::mem::ManuallyDrop::drop(&mut s.pResource);
        std::mem::ManuallyDrop::drop(&mut d.pResource);
    }
    super::bridge::transition(
        list,
        tex,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    );
    list.keep(tex);
    list.keep(&dst);
    ring.slot_frames[slot] = frame;
    ring.slot_meta[slot] = (fmt.0 as u32, bw, bh, z0, cs.min_shadow);
    ring.last_copy_frame = frame;
}

fn decode_f11(bits: u32) -> f32 {
    let exp = (bits >> 6) & 0x1F;
    let mant = bits & 0x3F;
    if exp == 0 {
        (mant as f32) * (1.0 / 64.0) * 2.0_f32.powi(-14)
    } else if exp == 31 {
        0.0
    } else {
        (1.0 + (mant as f32) * (1.0 / 64.0)) * 2.0_f32.powi((exp as i32) - 15)
    }
}

fn decode_f10(bits: u32) -> f32 {
    let exp = (bits >> 5) & 0x1F;
    let mant = bits & 0x1F;
    if exp == 0 {
        (mant as f32) * (1.0 / 32.0) * 2.0_f32.powi(-14)
    } else if exp == 31 {
        0.0
    } else {
        (1.0 + (mant as f32) * (1.0 / 32.0)) * 2.0_f32.powi((exp as i32) - 15)
    }
}

fn decode_sun_trans_lut_texel(row: &[u8], fmt: u32, width: u32, u: f32) -> Option<[f32; 3]> {
    if width == 0 {
        return None;
    }
    let idx = ((u.clamp(0.0, 1.0) * (width.saturating_sub(1) as f32)).round() as usize)
        .min(width as usize - 1);
    let rgb = match fmt {
        10 => {
            let off = idx * 8;
            if off + 8 > row.len() { return None; }
            let h = |k: usize| u16::from_le_bytes([row[off + k], row[off + k + 1]]);
            [
                super::rage_decode::f16_to_f32(h(0)),
                super::rage_decode::f16_to_f32(h(2)),
                super::rage_decode::f16_to_f32(h(4)),
            ]
        }
        2 => {
            let off = idx * 16;
            if off + 16 > row.len() { return None; }
            let f = |k: usize| f32::from_le_bytes([row[off + k], row[off + k + 1], row[off + k + 2], row[off + k + 3]]);
            [f(0), f(4), f(8)]
        }
        26 => {
            let off = idx * 4;
            if off + 4 > row.len() { return None; }
            let w = u32::from_le_bytes([row[off], row[off + 1], row[off + 2], row[off + 3]]);
            [decode_f11(w & 0x7FF), decode_f11((w >> 11) & 0x7FF), decode_f10((w >> 22) & 0x3FF)]
        }
        24 => {
            let off = idx * 4;
            if off + 4 > row.len() { return None; }
            let w = u32::from_le_bytes([row[off], row[off + 1], row[off + 2], row[off + 3]]);
            [(w & 0x3FF) as f32 / 1023.0, ((w >> 10) & 0x3FF) as f32 / 1023.0, ((w >> 20) & 0x3FF) as f32 / 1023.0]
        }
        _ => return None,
    };
    let ok = rgb.iter().all(|v| v.is_finite() && *v >= 0.0 && *v <= 2.0)
        && rgb[0].max(rgb[1]).max(rgb[2]) > 1e-4;
    ok.then_some(rgb)
}

/// Copies row 0 of GTA VI's 1D directional sun atmospheric transmittance LUT (`2561af9577c47289` `roots[0]` slot 212).
pub(crate) fn capture_sun_trans_lut(list: &super::bridge::V2List<'_>, tex: &ID3D12Resource) {
    if super::freeze::is_frozen()
        || (!super::is_enabled() && super::dump_dir().is_none() && !super::dumper::is_dump_busy())
    {
        return;
    }
    let frame = super::bridge::presented_frame() + 1;
    let mut ring = RING_SUN_LUT.lock().unwrap_or_else(|e| e.into_inner());
    if ring.last_copy_frame == frame {
        return;
    }
    // SAFETY: live texture resource.
    let tdesc = unsafe { tex.GetDesc() };
    let fmt = tdesc.Format;
    let bpp: u32 = match fmt.0 {
        10 => 8,
        2 => 16,
        26 | 24 => 4,
        _ => return,
    };
    let width = (tdesc.Width as u32).max(1);
    let row_pitch = (width * bpp).div_ceil(256) * 256;
    if u64::from(row_pitch) > SUN_LUT_STRIDE {
        return;
    }
    if ring.buffer.is_none() {
        if super::freeze::is_frozen() {
        return;
    }
    let device = list.device();
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: SUN_LUT_STRIDE * (RING_SLOTS as u64),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut res: Option<ID3D12Resource> = None;
        // SAFETY: creating a 16 KiB readback ring buffer on a live D3D12 device.
        if unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut res,
            )
        }
        .is_err()
        {
            return;
        }
        let Some(rb) = res else { return };
        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        // SAFETY: persistent map read only >= 2 frames after GPU copy.
        if unsafe { rb.Map(0, None, Some(&mut ptr)) }.is_err() || ptr.is_null() {
            return;
        }
        super::bridge::set_res_name(&rb, || "rtxpt_v2 sun trans lut rb".into());
        ring.buffer = Some(rb);
        ring.mapped = ptr as usize;
    }
    let Some(dst) = ring.buffer.clone() else { return };
    let slot = (frame as usize) % RING_SLOTS;
    let dst_off = (slot as u64) * SUN_LUT_STRIDE;
    let src_loc = D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(tex.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(dst.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: dst_off,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: fmt,
                    Width: width,
                    Height: 1,
                    Depth: 1,
                    RowPitch: row_pitch,
                },
            },
        },
    };
    let box_row = D3D12_BOX { left: 0, top: 0, front: 0, right: width, bottom: 1, back: 1 };
    // SAFETY: open list; `tex` is bound as NON_PIXEL_SHADER_RESOURCE in `2561af9577c47289`.
    super::bridge::transition(
        list,
        tex,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
    );
    unsafe {
        list.raw().CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, Some(&box_row));
        let mut s = src_loc;
        let mut d = dst_loc;
        std::mem::ManuallyDrop::drop(&mut s.pResource);
        std::mem::ManuallyDrop::drop(&mut d.pResource);
    }
    super::bridge::transition(
        list,
        tex,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    );
    list.keep(tex);
    list.keep(&dst);
    ring.slot_frames[slot] = frame;
    ring.slot_meta[slot] = (fmt.0 as u32, width);
    ring.last_copy_frame = frame;
}

/// Schedules GPU-timeline copy of GTA VI's live 4-byte `inv_pre_exposure` buffer (`93cbd0fbe56c13e3`).
pub(crate) fn capture_inv_pre_exposure(list: &super::bridge::V2List<'_>, buf: &BufferSlice) {
    if super::freeze::is_frozen()
        || (!super::is_enabled() && super::dump_dir().is_none() && !super::dumper::is_dump_busy())
    {
        return;
    }
    if buf.size >= 4 {
        RING_INV_PRE_EXP
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .copy_from(list, buf, 16);
    }
}

/// Copies the 1x1 `title_exposure` texture (`R32G32B32A32_FLOAT` / `R16G16B16A16_FLOAT`) on the GPU timeline.
pub(crate) fn capture_title_exposure(list: &super::bridge::V2List<'_>, tex: &ID3D12Resource) {
    if super::freeze::is_frozen()
        || (!super::is_enabled() && super::dump_dir().is_none() && !super::dumper::is_dump_busy())
    {
        return;
    }
    let frame = super::bridge::presented_frame() + 1;
    let mut ring = RING_TITLE_EXP.lock().unwrap_or_else(|e| e.into_inner());
    if ring.last_copy_frame == frame {
        return;
    }
    // SAFETY: live texture resource.
    let tdesc = unsafe { tex.GetDesc() };
    let fmt = tdesc.Format;
    let bpp: u32 = match fmt.0 {
        2 => 16,  // R32G32B32A32_FLOAT
        10 => 8,  // R16G16B16A16_FLOAT
        41 => 4,  // R32_FLOAT
        _ => return,
    };
    if ring.buffer.is_none() {
        if super::freeze::is_frozen() {
        return;
    }
    let device = list.device();
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: ring.stride * (RING_SLOTS as u64),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut res: Option<ID3D12Resource> = None;
        // SAFETY: creating a readback ring buffer on a live D3D12 device.
        if unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut res,
            )
        }
        .is_err()
        {
            return;
        }
        let Some(rb) = res else { return };
        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        // SAFETY: persistent map read only >= 2 frames after GPU copy.
        if unsafe { rb.Map(0, None, Some(&mut ptr)) }.is_err() || ptr.is_null() {
            return;
        }
        super::bridge::set_res_name(&rb, || ring.label.into());
        ring.buffer = Some(rb);
        ring.mapped = ptr as usize;
    }
    let Some(dst) = ring.buffer.clone() else { return };
    let slot = (frame as usize) % RING_SLOTS;
    let dst_off = (slot as u64) * ring.stride;
    let src_loc = D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(tex.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(dst.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: dst_off,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: fmt,
                    Width: 1,
                    Height: 1,
                    Depth: 1,
                    RowPitch: 256,
                },
            },
        },
    };
    let box_1x1 = D3D12_BOX { left: 0, top: 0, front: 0, right: 1, bottom: 1, back: 1 };
    // SAFETY: open list; `tex` is in SRV state.
    super::bridge::transition(
        list,
        tex,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
    );
    unsafe {
        list.raw().CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, Some(&box_1x1));
    }
    super::bridge::transition(
        list,
        tex,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    );
    // SAFETY: drop manually-dropped clones after copy command is recorded.
    unsafe {
        let mut s = src_loc;
        let mut d = dst_loc;
        std::mem::ManuallyDrop::drop(&mut s.pResource);
        std::mem::ManuallyDrop::drop(&mut d.pResource);
    }
    list.keep(tex);
    list.keep(&dst);
    ring.slot_frames[slot] = frame;
    ring.slot_bytes[slot] = bpp as usize;
    ring.last_copy_frame = frame;
}

static SYNC_LOCAL_LIGHTS_FRAME: AtomicUsize = AtomicUsize::new(0);

/// Schedules GPU-timeline copies of GTA VI's live lighting & volumetric cloud shadow buffers during `2561af9577c47289`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn capture_lighting_buffers(
    list: &super::bridge::V2List<'_>,
    sun_s0: Option<&BufferSlice>,
    sun_s48: Option<&BufferSlice>,
    sun_s61: Option<&BufferSlice>,
    cloud_s15: Option<&BufferSlice>,
    cloud_s15_cpu: Option<[u8; 48]>,
    light_recs: Option<&BufferSlice>,
    light_cols: Option<&BufferSlice>,
    sync_lights_cpu: Option<(&[u8], &[u8])>,
    shadow_tbl: Option<&BufferSlice>,
    compute_eye: Option<[f32; 3]>,
) {
    if super::freeze::is_frozen()
        || (!super::is_enabled() && super::dump_dir().is_none() && !super::dumper::is_dump_busy())
    {
        return;
    }
    if let Some(s0) = sun_s0
        && s0.size >= 312
    {
        // Copy bytes 272..340 (68B, exact `s0_size = 340` in `2561af9577c47289`) when available so
        // `+0x148..+0x154` (`interiorSkyTint` at bytes 328..340) is captured alongside sun direction/color.
        let copy_len = if s0.size >= 340 { 68 } else { 48 };
        let sub = BufferSlice {
            resource: s0.resource.clone(),
            offset: s0.offset + 272,
            size: copy_len,
        };
        RING_SUN_S0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .copy_from(list, &sub, copy_len);
    }
    if let Some(s48) = sun_s48
        && s48.size >= 288
    {
        let sub = BufferSlice {
            resource: s48.resource.clone(),
            offset: s48.offset + 280,
            size: 8,
        };
        RING_SUN_S48
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .copy_from(list, &sub, 8);
        if s48.size >= 588 {
            let cs_sub = BufferSlice {
                resource: s48.resource.clone(),
                offset: s48.offset + 580,
                size: 8,
            };
            RING_CLOUD_S48
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .copy_from(list, &cs_sub, 8);
        }
        if s48.size >= 1984 {
            // Retail `75aa1158` / `b48d48f8` / `280ca1bc`: copy `s48[+0x710..+0x7C0]` (176 B):
            //   +0x710 (off 0):   RT sun bounce scale (`75aa1158:0034cc`)
            //   +0x71C (off 12):  sky nearScale
            //   +0x720 (off 16):  sky fadeDist
            //   +0x724 (off 20):  RT emissive bounce scale (`75aa1158:006b38`)
            //   +0x728 (off 24):  sky globalScale
            //   +0x7A8 (off 152): CS_FinalGather diffuse GI RGB scale A (`280ca1bc:000320`)
            //   +0x7B4 (off 164): CS_FinalGather diffuse GI RGB scale B (`280ca1bc:000404`)
            let sky_sub = BufferSlice {
                resource: s48.resource.clone(),
                offset: s48.offset + 1808,
                size: 176,
            };
            RING_SKY_S48
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .copy_from(list, &sky_sub, 176);
        } else if s48.size >= 1836 {
            let sky_sub = BufferSlice {
                resource: s48.resource.clone(),
                offset: s48.offset + 1820,
                size: 16,
            };
            RING_SKY_S48
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .copy_from(list, &sky_sub, 16);
        }
    }
    if let Some(s61) = sun_s61
        && s61.size >= 88
    {
        // Copy both primary `s61[+0x54]` (`sun_lux`) and secondary RTGI `s61[+0xB4]` (`rt_sun_lux`,
        // `75aa1158:0038ec` / `a6478bc7:004bd8`) in a single 100 B readback when available!
        let copy_len = if s61.size >= 184 { 100u64 } else { 4u64 };
        let sub = BufferSlice {
            resource: s61.resource.clone(),
            offset: s61.offset + 84,
            size: copy_len,
        };
        RING_SUN_S61
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .copy_from(list, &sub, copy_len);
    }
    if cloud_s15.is_some_and(|b| b.size >= 576) || cloud_s15_cpu.is_some() {
        let frame = super::bridge::presented_frame() + 1;
        let eye = compute_eye.unwrap_or_else(latest_camera_eye);
        let mut ring = RING_CLOUD_MAT.lock().unwrap_or_else(|e| e.into_inner());
        if ring.rb.last_copy_frame != frame {
            let slot = (frame as usize) % RING_SLOTS;
            if let Some(s15) = cloud_s15.filter(|b| b.size >= 576) {
                let sub = BufferSlice {
                    resource: s15.resource.clone(),
                    offset: s15.offset + 528,
                    size: 48,
                };
                ring.rb.copy_from(list, &sub, 48);
                ring.slot_cpu[slot] = None;
                ring.slot_eyes[slot] = eye;
            } else if let Some(rows_bytes) = cloud_s15_cpu {
                ring.rb.slot_frames[slot] = frame;
                ring.rb.slot_bytes[slot] = 48;
                ring.rb.last_copy_frame = frame;
                ring.slot_cpu[slot] = Some(rows_bytes);
                ring.slot_eyes[slot] = eye;
            }
        }
    }
    // Stage 6D Zero-Latency Frame-N Local Lights: when `*scene + 60*32` / `+ 63*32` are CPU-written
    // shadow buffers (`!found.owned`), parse the live Frame-N 512B records synchronously right here
    // (0-frame lag for moving headlights!) instead of waiting 2 frames on `RING_LIGHT_RECS`.
    let mut synced_n = false;
    if let Some((recs_cpu, cols_cpu)) = sync_lights_cpu {
        let frame = super::bridge::presented_frame() + 1;
        let parsed = parse_rage_512b_lights(recs_cpu, cols_cpu);
        if !parsed.is_empty() {
            let copy_eye = compute_eye.or_else(|| {
                let eye_now = latest_camera_eye();
                (eye_now.iter().any(|&v| v.abs() > 1e-4)).then_some(eye_now)
            });
            let dumping = super::dump_dir().is_some();
            let raw = dumping.then(|| (recs_cpu.to_vec(), cols_cpu.to_vec()));
            {
                let mut g = state().lock().unwrap_or_else(|e| e.into_inner());
                let s = Arc::make_mut(&mut *g);
                s.local_lights = parsed;
                s.local_lights_copy_eye = copy_eye;
                if let Some((r, c)) = raw {
                    s.raw_lights_512b = r;
                    s.raw_colors_16b = c;
                }
            }
            SYNC_LOCAL_LIGHTS_FRAME.store(frame as usize, Ordering::Release);
            synced_n = true;
            static ONCE_SYNC_L: std::sync::Once = std::sync::Once::new();
            ONCE_SYNC_L.call_once(|| {
                tracing::info!(frame, "RTXPT v2 Stage 6D: zero-latency Frame-N CPU local lights active (0-frame headlight lag!)");
            });
        }
    }
    if let (Some(r), Some(c)) = (light_recs, light_cols) {
        // 100% GPU-Native Zero-Readback Frame-N Local Lights: snapshot live Frame-N 512B records &
        // 16B colors into an immutable VRAM ring so `V2BuildLocalLightsCS` builds all RTXPT local
        // lights, clips, and temporal `c2p`/`p2c` directly on the GPU with 0 frames of lag and
        // ZERO GPU->CPU readback! Only schedule legacy CPU readbacks when ReSTIR PT or forensic
        // binary dumps explicitly need CPU-side local lights.
        if let (Some(lr), Some(lc)) = (
            snapshot_buf_ring(list, r, &LIVE_LIGHT_RECS_RING, LIGHT_RECS_STRIDE, 512, "live_light_recs"),
            snapshot_buf_ring(list, c, &LIVE_LIGHT_COLS_RING, LIGHT_COLS_STRIDE, 16, "live_light_cols"),
        ) {
            let ln = list.list_name();
            if ln != 0 {
                stage_binding(ln, |b| {
                    b.live_light_recs = Some(lr.clone());
                    b.live_light_cols = Some(lc.clone());
                    if compute_eye.is_some() {
                        b.live_light_compute_eye = compute_eye;
                    }
                });
                with_state_mut(|s| {
                    if s.live_light_recs.is_none() {
                        s.live_light_recs = Some(lr);
                        s.live_light_cols = Some(lc);
                    }
                    if compute_eye.is_some() && s.live_light_compute_eye.is_none() {
                        s.live_light_compute_eye = compute_eye;
                    }
                });
            } else {
                with_state_mut(|s| {
                    s.live_light_recs = Some(lr);
                    s.live_light_cols = Some(lc);
                    if compute_eye.is_some() {
                        s.live_light_compute_eye = compute_eye;
                    }
                });
            }
        }
        let need_cpu_local_readback = super::restir_mode().use_pt()
            || super::dump_dir().is_some()
            || super::dumper::is_dump_busy();
        if !synced_n && need_cpu_local_readback {
            let frame = super::bridge::presented_frame() + 1;
            let slot = (frame as usize) % RING_SLOTS;
            {
                let mut r_ring = RING_LIGHT_RECS.lock().unwrap_or_else(|e| e.into_inner());
                let prev_copy = r_ring.rb.last_copy_frame;
                r_ring.rb.copy_from(list, r, LIGHT_RECS_STRIDE);
                if r_ring.rb.last_copy_frame != prev_copy {
                    r_ring.slot_eyes[slot] = compute_eye;
                }
            }
            RING_LIGHT_COLS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .copy_from(list, c, LIGHT_COLS_STRIDE);
        }
    }
    if let Some(st) = shadow_tbl {
        note_shadow_table(list, st);
    }
}

/// Snapshots GTA VI's live 136-byte raster shadow table (`roots[0]+0x0000` on deferred lighting /
/// `2561af95`) into VRAM for `V2BuildLocalLightsCS` (zero CPU readback during normal gameplay).
pub(crate) fn note_shadow_table(list: &super::bridge::V2List<'_>, st: &BufferSlice) {
    if super::freeze::is_frozen()
        || (!super::is_enabled() && super::dump_dir().is_none() && !super::dumper::is_dump_busy())
    {
        return;
    }
    if st.size >= 136 {
        if let Some(lst) =
            snapshot_buf_ring(list, st, &LIVE_SHADOW_TBL_RING, SHADOW_TBL_STRIDE, 136, "live_shadow_tbl")
        {
            let ln = list.list_name();
            if ln != 0 {
                stage_binding(ln, |b| b.live_shadow_tbl = Some(lst.clone()));
                with_state_mut(|s| {
                    if s.live_shadow_tbl.is_none() {
                        s.live_shadow_tbl = Some(lst);
                    }
                });
            } else {
                with_state_mut(|s| {
                    s.live_shadow_tbl = Some(lst);
                });
            }
        }
        let need_cpu_local_readback = super::restir_mode().use_pt()
            || super::dump_dir().is_some()
            || super::dumper::is_dump_busy();
        if need_cpu_local_readback {
            RING_SHADOW_TBL
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .copy_from(list, st, SHADOW_TBL_STRIDE);
        }
    }
}

/// Schedules GPU-timeline copies of GTA VI's live 92-byte distant LOD light buffer (`b0f711280e298008`).
pub(crate) fn capture_lod_light_buffers(
    list: &super::bridge::V2List<'_>,
    cfg: Option<&BufferSlice>,
    cfg_cpu: Option<[u8; 144]>,
    recs: Option<&BufferSlice>,
) {
    if super::freeze::is_frozen()
        || (!super::is_enabled() && super::dump_dir().is_none() && !super::dumper::is_dump_busy())
    {
        return;
    }
    if cfg.is_some_and(|b| b.size >= 144) || cfg_cpu.is_some() {
        let frame = super::bridge::presented_frame() + 1;
        let mut ring = RING_LOD_LIGHT_CFG.lock().unwrap_or_else(|e| e.into_inner());
        if ring.rb.last_copy_frame != frame {
            let slot = (frame as usize) % RING_SLOTS;
            if let Some(c) = cfg.filter(|b| b.size >= 144) {
                ring.rb.copy_from(list, c, 144);
                ring.slot_cpu[slot] = None;
            } else if let Some(cpu_bytes) = cfg_cpu {
                ring.rb.slot_frames[slot] = frame;
                ring.rb.slot_bytes[slot] = 144;
                ring.rb.last_copy_frame = frame;
                ring.slot_cpu[slot] = Some(cpu_bytes);
            }
        }
    }
    if let Some(r) = recs {
        RING_LOD_LIGHT_RECS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .copy_from(list, r, LOD_LIGHT_RECS_STRIDE);
    }
}

/// Schedules a GPU-timeline copy of GTA VI's master 92-byte distant LOD light buffer
/// (`5d3a25d932263bb7` / `531722868851e35a` / `ea44aeafa5b7e1aa` / `39936c25c221af47`, `roots[1] + 1*32`),
/// which carries ALL distant LOD lights (both shadow-casting and non-shadow-casting) without
/// requiring `rt_lod_light_shadows = on`.
pub(crate) fn capture_master_lod_lights(list: &super::bridge::V2List<'_>, recs: &BufferSlice) {
    if super::freeze::is_frozen()
        || (!super::is_enabled() && super::dump_dir().is_none() && !super::dumper::is_dump_busy())
    {
        return;
    }
    if recs.size < 92 || !recs.size.is_multiple_of(92) {
        return;
    }
    RING_MASTER_LOD_RECS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .copy_from(list, recs, LOD_LIGHT_RECS_STRIDE);
}

/// Captures GTA VI's live RT sun shadow cone cosines (`ffd9788ba9fec033.compute.hlsl:5179-5220`):
/// `cb[11]` (`+176`) `.zw = (cos_clear, cos_overcast)` and `cb[12]` (`+192`) `.zw = (cos_ped_clear, cos_ped_overcast)`.
pub(crate) fn capture_sun_cone(
    list: &super::bridge::V2List<'_>,
    cone_buf: Option<&BufferSlice>,
    cone_cpu: Option<[u8; 32]>,
) {
    if super::freeze::is_frozen()
        || (!super::is_enabled() && super::dump_dir().is_none() && !super::dumper::is_dump_busy())
    {
        return;
    }
    if !cone_buf.is_some_and(|b| b.size >= 208) && cone_cpu.is_none() {
        return;
    }
    let frame = super::bridge::presented_frame() + 1;
    let mut ring = RING_SUN_CONE.lock().unwrap_or_else(|e| e.into_inner());
    if ring.rb.last_copy_frame != frame {
        let slot = (frame as usize) % RING_SLOTS;
        if let Some(b) = cone_buf.filter(|b| b.size >= 208) {
            let sub = BufferSlice {
                resource: b.resource.clone(),
                offset: b.offset + 176,
                size: 32,
            };
            ring.rb.copy_from(list, &sub, 32);
            ring.slot_cpu[slot] = None;
        } else if let Some(bytes) = cone_cpu {
            ring.rb.slot_frames[slot] = frame;
            ring.rb.slot_bytes[slot] = 32;
            ring.rb.last_copy_frame = frame;
            ring.slot_cpu[slot] = Some(bytes);
        }
    }
}

/// Decodes GTA VI's 48-byte 3x4 volumetric cloud shadow matrix (`s15 + 528..576`) and optional
/// 8-byte transmittance parameters (`s48 + 580..588`: `[fallback, min_shadow]`).
pub(crate) fn decode_cloud_shadow_packet(
    mat_bytes: &[u8],
    s48_bytes: Option<&[u8]>,
    copy_eye: [f32; 3],
) -> Option<CloudShadowParams> {
    if mat_bytes.len() < 48 {
        return None;
    }
    let rf = |src: &[u8], off: usize| {
        f32::from_le_bytes([src[off], src[off + 1], src[off + 2], src[off + 3]])
    };
    let rows = [
        [rf(mat_bytes, 0), rf(mat_bytes, 4), rf(mat_bytes, 8), rf(mat_bytes, 12)],
        [rf(mat_bytes, 16), rf(mat_bytes, 20), rf(mat_bytes, 24), rf(mat_bytes, 28)],
        [rf(mat_bytes, 32), rf(mat_bytes, 36), rf(mat_bytes, 40), rf(mat_bytes, 44)],
    ];
    if !rows.iter().flatten().all(|v| v.is_finite()) {
        return None;
    }
    let r0_len2 = rows[0][0] * rows[0][0] + rows[0][1] * rows[0][1] + rows[0][2] * rows[0][2];
    let r1_len2 = rows[1][0] * rows[1][0] + rows[1][1] * rows[1][1] + rows[1][2] * rows[1][2];
    if r0_len2 < 1e-12 || r1_len2 < 1e-12 {
        return None;
    }
    let (fallback, min_shadow) = s48_bytes
        .filter(|b| b.len() >= 8)
        .map(|b| (rf(b, 0), rf(b, 4)))
        .filter(|(fb, ms)| fb.is_finite() && ms.is_finite())
        .map(|(fb, ms)| (fb.clamp(0.0, 1.0), ms.clamp(0.0, 1.0)))
        .unwrap_or((1.0, 0.0));
    Some(CloudShadowParams {
        rows,
        fallback,
        min_shadow,
        copy_eye,
        valid: true,
    })
}

/// Polls completed readbacks (>= 2 frames old) and refreshes the cached `FrameSnapshot`
/// with zero per-frame heap allocations on the steady-state path.
pub fn poll_readbacks() {
    let now = super::bridge::presented_frame() + 1;
    let dumping = super::dump_dir().is_some();

    // Small fixed-size packets copied onto the stack (zero heap allocation, skipped when already polled).
    let sun_update = {
        let mut r0 = RING_SUN_S0.lock().unwrap_or_else(|e| e.into_inner());
        let mut r48 = RING_SUN_S48.lock().unwrap_or_else(|e| e.into_inner());
        let mut rsky48 = RING_SKY_S48.lock().unwrap_or_else(|e| e.into_inner());
        let mut r61 = RING_SUN_S61.lock().unwrap_or_else(|e| e.into_inner());
        let mut rcone = RING_SUN_CONE.lock().unwrap_or_else(|e| e.into_inner());
        let s0_ready = r0.latest_ready_slot(now);
        let s48_ready = r48.latest_ready_slot(now);
        let sky48_ready = rsky48.latest_ready_slot(now);
        let s61_ready = r61.latest_ready_slot(now);
        let cone_ready = rcone
            .rb
            .slot_frames
            .iter()
            .enumerate()
            .filter(|&(_, &f)| f != 0 && now.saturating_sub(f) >= 2 && now.saturating_sub(f) <= 32)
            .max_by_key(|&(_, &f)| f)
            .map(|(slot, &frame)| (slot, frame));
        let any_new = s0_ready.is_some_and(|(_, f)| f != r0.last_polled_frame)
            || s48_ready.is_some_and(|(_, f)| f != r48.last_polled_frame)
            || sky48_ready.is_some_and(|(_, f)| f != rsky48.last_polled_frame)
            || s61_ready.is_some_and(|(_, f)| f != r61.last_polled_frame)
            || cone_ready.is_some_and(|(_, f)| f != rcone.rb.last_polled_frame);
        if any_new && let Some((slot0, f0)) = s0_ready {
            r0.last_polled_frame = f0;
            let b0 = r0.slot_slice(slot0);
            if b0.len() >= 40 {
                let mut sun_buf = [0u8; 40];
                sun_buf.copy_from_slice(&b0[..40]);
                let interior_tint_buf = (b0.len() >= 68).then(|| {
                    let mut a = [0u8; 12];
                    a.copy_from_slice(&b0[56..68]);
                    a
                });
                let s48_buf = s48_ready.and_then(|(s, f)| {
                    r48.last_polled_frame = f;
                    let sl = r48.slot_slice(s);
                    (sl.len() >= 8).then(|| {
                        let mut a = [0u8; 8];
                        a.copy_from_slice(&sl[..8]);
                        a
                    })
                });
                let sky48_buf = sky48_ready.and_then(|(s, f)| {
                    rsky48.last_polled_frame = f;
                    let sl = rsky48.slot_slice(s);
                    if sl.len() >= 176 {
                        let mut a = [0u8; 176];
                        a.copy_from_slice(&sl[..176]);
                        Some((a, true))
                    } else if sl.len() >= 16 {
                        let mut a = [0u8; 176];
                        a[12..28].copy_from_slice(&sl[..16]);
                        Some((a, false))
                    } else {
                        None
                    }
                });
                let s61_buf = s61_ready.and_then(|(s, f)| {
                    r61.last_polled_frame = f;
                    let sl = r61.slot_slice(s);
                    if sl.len() >= 100 {
                        let mut a = [0u8; 100];
                        a.copy_from_slice(&sl[..100]);
                        Some((a, true))
                    } else if sl.len() >= 4 {
                        let mut a = [0u8; 100];
                        a[..4].copy_from_slice(&sl[..4]);
                        Some((a, false))
                    } else {
                        None
                    }
                });
                let cone_buf = cone_ready.and_then(|(s, f)| {
                    rcone.rb.last_polled_frame = f;
                    if let Some(cpu) = rcone.slot_cpu[s] {
                        Some(cpu)
                    } else if rcone.rb.mapped != 0 {
                        let sl = rcone.rb.slot_slice(s);
                        (sl.len() >= 32).then(|| {
                            let mut a = [0u8; 32];
                            a.copy_from_slice(&sl[..32]);
                            a
                        })
                    } else {
                        None
                    }
                });
                Some((sun_buf, interior_tint_buf, s48_buf, sky48_buf, s61_buf, cone_buf))
            } else {
                None
            }
        } else {
            None
        }
    };

    let cloud_update = {
        let mut rmat = RING_CLOUD_MAT.lock().unwrap_or_else(|e| e.into_inner());
        let mut rcs48 = RING_CLOUD_S48.lock().unwrap_or_else(|e| e.into_inner());
        let mat_ready = rmat
            .rb
            .slot_frames
            .iter()
            .enumerate()
            .filter(|&(_, &f)| f != 0 && now.saturating_sub(f) >= 2 && now.saturating_sub(f) <= 32)
            .max_by_key(|&(_, &f)| f)
            .map(|(slot, &frame)| (slot, frame));
        let cs48_ready = rcs48.latest_ready_slot(now);
        let any_new = mat_ready.is_some_and(|(_, f)| f != rmat.rb.last_polled_frame)
            || cs48_ready.is_some_and(|(_, f)| f != rcs48.last_polled_frame);
        if any_new && let Some((slot, copy_frame)) = mat_ready {
            rmat.rb.last_polled_frame = copy_frame;
            let eye = frame_eye_for(copy_frame).unwrap_or(rmat.slot_eyes[slot]);
            let s48_slice = cs48_ready.map(|(s, f)| {
                rcs48.last_polled_frame = f;
                rcs48.slot_slice(s)
            });
            if let Some(cpu_bytes) = rmat.slot_cpu[slot] {
                decode_cloud_shadow_packet(&cpu_bytes, s48_slice, eye)
            } else if rmat.rb.mapped != 0 {
                decode_cloud_shadow_packet(rmat.rb.slot_slice(slot), s48_slice, eye)
            } else {
                None
            }
        } else {
            None
        }
    };

    let exp_val = RING_TITLE_EXP
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .poll_latest_with(now, |b, _| {
            if b.len() < 4 {
                return None;
            }
            let exp = if b.len() == 8 {
                let h = u16::from_le_bytes([b[0], b[1]]);
                let s = ((h >> 15) & 1) as u32;
                let e = ((h >> 10) & 31) as i32;
                let m = (h & 1023) as f32;
                if e == 0 {
                    (if s != 0 { -1.0 } else { 1.0 }) * m * 2.0_f32.powi(-24)
                } else if e == 31 {
                    0.0
                } else {
                    (if s != 0 { -1.0 } else { 1.0 }) * (1.0 + m / 1024.0) * 2.0_f32.powi(e - 15)
                }
            } else {
                f32::from_le_bytes([b[0], b[1], b[2], b[3]])
            };
            (exp.is_finite() && exp > 1e-6 && exp < 1e4).then_some(exp)
        })
        .flatten();

    let inv_pre_val = RING_INV_PRE_EXP
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .poll_latest_with(now, |b, _| {
            if b.len() < 4 {
                return None;
            }
            let inv_pre = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            let inv_pre_ok = inv_pre.is_finite() && inv_pre > 1e-4 && inv_pre < 1e6;
            if !inv_pre_ok {
                return None;
            }
            // Live `g_LuxCompressionInfo[0].z` (`+0x08`): exact sky cubemap SI scale used by all
            // ray-miss and cubemap reflection passes (`06bb6e72`, etc.).
            let sky_scale = if b.len() >= 12 {
                let s = f32::from_le_bytes([b[8], b[9], b[10], b[11]]);
                (s.is_finite() && s > 0.01 && s < 1e4).then_some(s)
            } else {
                None
            };
            Some((inv_pre, sky_scale))
        })
        .flatten();

    // Parse 512B local lights directly from mapped readback slices ONLY when Stage-6D Frame-N
    // synchronous CPU capture did not already populate this frame (GPU-owned fallback).
    let sync_f = SYNC_LOCAL_LIGHTS_FRAME.load(Ordering::Acquire) as u64;
    let local_lights_update = if sync_f.saturating_add(2) >= now && sync_f > 0 {
        None
    } else {
        let mut r_rec = RING_LIGHT_RECS.lock().unwrap_or_else(|e| e.into_inner());
        let mut r_col = RING_LIGHT_COLS.lock().unwrap_or_else(|e| e.into_inner());
        if let (Some((sr, fr)), Some((sc, fc))) = (r_rec.rb.latest_ready_slot(now), r_col.latest_ready_slot(now)) {
            if fr != r_rec.rb.last_polled_frame || fc != r_col.last_polled_frame {
                r_rec.rb.last_polled_frame = fr;
                r_col.last_polled_frame = fc;
                let recs = r_rec.rb.slot_slice(sr);
                let cols = r_col.slot_slice(sc);
                let parsed = parse_rage_512b_lights(recs, cols);
                let raw = dumping.then(|| (recs.to_vec(), cols.to_vec()));
                let copy_eye = r_rec.slot_eyes[sr].or_else(|| frame_eye_for(fr));
                Some((parsed, copy_eye, raw))
            } else {
                None
            }
        } else {
            None
        }
    };

    // Parse 92B distant LOD lights directly from mapped readback slices with O(N+M) spatial grid dedup.
    let lod_lights_update = {
        let mut r_cfg = RING_LOD_LIGHT_CFG.lock().unwrap_or_else(|e| e.into_inner());
        let mut r_master = RING_MASTER_LOD_RECS.lock().unwrap_or_else(|e| e.into_inner());
        let mut r_lod = RING_LOD_LIGHT_RECS.lock().unwrap_or_else(|e| e.into_inner());
        let master_ready = r_master.latest_ready_slot(now);
        let lod_ready = r_lod.latest_ready_slot(now);
        let any_new = master_ready.is_some_and(|(_, f)| f != r_master.last_polled_frame)
            || lod_ready.is_some_and(|(_, f)| f != r_lod.last_polled_frame);
        if any_new {
            let eye_now = latest_camera_eye();
            let eye_len2 = eye_now[0] * eye_now[0] + eye_now[1] * eye_now[1] + eye_now[2] * eye_now[2];
            let to_rel = |p: [f32; 3]| -> [f32; 3] {
                let r2 = p[0] * p[0] + p[1] * p[1] + p[2] * p[2];
                if eye_len2 > 250_000.0 {
                    let d = [p[0] - eye_now[0], p[1] - eye_now[1], p[2] - eye_now[2]];
                    if d[0] * d[0] + d[1] * d[1] + d[2] * d[2] < r2 {
                        return d;
                    }
                }
                p
            };
            let cell_of = |p: [f32; 3]| -> (i32, i32, i32) {
                ((p[0] * 0.5).floor() as i32, (p[1] * 0.5).floor() as i32, (p[2] * 0.5).floor() as i32)
            };
            let mut merged = Vec::new();
            let mut grid_heads: std::collections::HashMap<(i32, i32, i32), usize> = std::collections::HashMap::new();
            let mut grid_pts: Vec<[f32; 3]> = Vec::new();
            let mut grid_next: Vec<usize> = Vec::new();
            let mut lod_frame_out = 0u64;
            let mut d_min_out = 0.0f32;
            let mut d_max_out = 500.0f32;
            let mut master_count = 0usize;
            let mut shadow_count = 0usize;
            if let Some((sm, fm)) = master_ready {
                r_master.last_polled_frame = fm;
                let (parsed, d_min, d_max) = parse_rage_92b_lod_lights(None, r_master.slot_slice(sm));
                master_count = parsed.len();
                lod_frame_out = fm;
                d_min_out = d_min;
                d_max_out = d_max;
                merged.reserve(parsed.len());
                grid_heads.reserve(parsed.len());
                grid_pts.reserve(parsed.len());
                grid_next.reserve(parsed.len());
                for ll in parsed {
                    let pr = to_rel(ll.pos_raw);
                    let idx = grid_pts.len();
                    let prev = grid_heads.insert(cell_of(pr), idx).unwrap_or(usize::MAX);
                    grid_pts.push(pr);
                    grid_next.push(prev);
                    merged.push(ll);
                }
            }
            if let Some((sl, fl)) = lod_ready {
                r_lod.last_polled_frame = fl;
                let cfg_found = r_cfg
                    .rb
                    .slot_frames
                    .iter()
                    .enumerate()
                    .filter(|&(_, &f)| f != 0 && now.saturating_sub(f) >= 2 && now.saturating_sub(f) <= 32)
                    .max_by_key(|&(_, &f)| f)
                    .map(|(s, &f)| (s, f));
                if let Some((_, f)) = cfg_found {
                    r_cfg.rb.last_polled_frame = f;
                }
                let cfg_slot = cfg_found.map(|(s, _)| s);
                let cfg_slice: Option<&[u8]> = cfg_slot.and_then(|s| {
                    if let Some(ref cpu) = r_cfg.slot_cpu[s] {
                        Some(cpu.as_slice())
                    } else if r_cfg.rb.mapped != 0 {
                        let slc = r_cfg.rb.slot_slice(s);
                        Some(&slc[..slc.len().min(144)])
                    } else {
                        None
                    }
                });
                let (parsed, d_min, d_max) = parse_rage_92b_lod_lights(cfg_slice, r_lod.slot_slice(sl));
                if lod_frame_out == 0 {
                    lod_frame_out = fl;
                    d_min_out = d_min;
                    d_max_out = d_max;
                }
                for ll in parsed {
                    let pr = to_rel(ll.pos_raw);
                    let (cx, cy, cz) = cell_of(pr);
                    let mut dup = false;
                    'nbr: for dx in -1..=1 {
                        for dy in -1..=1 {
                            for dz in -1..=1 {
                                let Some(&start) = grid_heads.get(&(cx + dx, cy + dy, cz + dz)) else {
                                    continue;
                                };
                                let mut idx = start;
                                while idx != usize::MAX {
                                    let q = grid_pts[idx];
                                    let ddx = q[0] - pr[0];
                                    let ddy = q[1] - pr[1];
                                    let ddz = q[2] - pr[2];
                                    if ddx * ddx + ddy * ddy + ddz * ddz < 4.0 {
                                        dup = true;
                                        break 'nbr;
                                    }
                                    idx = grid_next[idx];
                                }
                            }
                        }
                    }
                    if !dup {
                        let idx = grid_pts.len();
                        let prev = grid_heads.insert((cx, cy, cz), idx).unwrap_or(usize::MAX);
                        grid_pts.push(pr);
                        grid_next.push(prev);
                        merged.push(ll);
                        shadow_count += 1;
                    }
                }
            }
            static ONCE_LOD_LIGHTS: std::sync::Once = std::sync::Once::new();
            if !merged.is_empty() {
                ONCE_LOD_LIGHTS.call_once(|| {
                    let first = merged.first().map(|l| (l.pos_raw, l.range, l.color_intensity));
                    tracing::info!(
                        master_lod = master_count,
                        shadow_extra_lod = shadow_count,
                        total_lod = merged.len(),
                        min_dist = d_min_out,
                        max_dist = d_max_out,
                        first = ?first,
                        "RTXPT v2 decoded live 92-byte distant LOD lights"
                    );
                });
            }
            Some((merged, frame_eye_for(lod_frame_out), d_min_out))
        } else {
            None
        }
    };

    let sm_update = RING_SHADOW_TBL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .poll_latest_with(now, |st, _| {
            (decode_shadow_table_136b(st), if dumping { st.to_vec() } else { Vec::new() })
        });

    let sun_lut_rgb = {
        let ring = RING_SUN_LUT.lock().unwrap_or_else(|e| e.into_inner());
        if ring.mapped == 0 {
            None
        } else {
            ring.slot_frames
                .iter()
                .enumerate()
                .filter(|&(_, &f)| f != 0 && now.saturating_sub(f) >= 2 && now.saturating_sub(f) <= 32)
                .max_by_key(|&(_, &f)| f)
                .and_then(|(slot, _)| {
                    let (fmt, width) = ring.slot_meta[slot];
                    let src = (ring.mapped + slot * (SUN_LUT_STRIDE as usize)) as *const u8;
                    // SAFETY: `ring.mapped` is persistently mapped and `slot` completed >= 2 frames ago.
                    let row = unsafe { std::slice::from_raw_parts(src, SUN_LUT_STRIDE as usize) };
                    let eye_z = latest_camera_eye()[2];
                    let alt_u = if eye_z.is_finite() {
                        (eye_z.max(0.0) / 8000.0).powf(0.25).clamp(0.0, 1.0)
                    } else {
                        0.20
                    };
                    decode_sun_trans_lut_texel(row, fmt, width, alt_u)
                })
        }
    };

    let cloud_probe_max = if dumping {
        let ring = RING_CLOUD_PROBE.lock().unwrap_or_else(|e| e.into_inner());
        if ring.mapped == 0 {
            None
        } else {
            ring.slot_frames
                .iter()
                .enumerate()
                .filter(|&(_, &f)| f != 0 && now.saturating_sub(f) >= 2 && now.saturating_sub(f) <= 32)
                .max_by_key(|&(_, &f)| f)
                .and_then(|(slot, _)| {
                    let (fmt, bw, bh, z0, min_sh) = ring.slot_meta[slot];
                    let src = (ring.mapped + slot * (CLOUD_PROBE_STRIDE as usize)) as *const u8;
                    // SAFETY: `ring.mapped` is persistently mapped and `slot` completed >= 2 frames ago.
                    let slice = unsafe { std::slice::from_raw_parts(src, CLOUD_PROBE_STRIDE as usize) };
                    decode_cloud_probe_max(slice, fmt, bw, bh, z0, min_sh)
                })
        }
    } else {
        None
    };

    if !SSS_PROFILES_DUMPED.load(Ordering::Relaxed) {
        let dumped = RING_SSS_PROFILES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .poll_latest_with(now, |bytes, _| {
                let n_prof = (bytes.len() / 48).min(16);
                let rf = |off: usize| f32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
                let ru = |off: usize| u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]]);
                for i in 0..n_prof {
                    let b = i * 48;
                    tracing::info!(
                        profile = i,
                        w0_inv_d = ?[rf(b), rf(b + 4), rf(b + 8)],
                        world_radius = rf(b + 12),
                        w1_16 = ?[rf(b + 16), rf(b + 20), rf(b + 24), rf(b + 28)],
                        flags = format_args!("{:#x}", ru(b + 32)),
                        back_gamma = rf(b + 36),
                        min_back = rf(b + 40),
                        max_back = rf(b + 44),
                        "RTXPT v2 live GTA VI RageSssProfile48B dump"
                    );
                }
                true
            });
        if dumped.is_some() {
            SSS_PROFILES_DUMPED.store(true, Ordering::Relaxed);
        }
    }

    let any_snap_change = sun_lut_rgb.is_some()
        || cloud_probe_max.is_some()
        || exp_val.is_some()
        || inv_pre_val.is_some()
        || sun_update.is_some()
        || local_lights_update.is_some()
        || lod_lights_update.is_some()
        || sm_update.is_some()
        || cloud_update.is_some();
    if !any_snap_change {
        return;
    }

    with_state_mut(|snap| {
        snap.frame = now;
        if let Some(rgb) = sun_lut_rgb {
            snap.sun_trans_rgb = rgb;
        }
        if let Some(cb) = cloud_probe_max {
            snap.cloud_base_max = cb;
        }
        if let Some(exp) = exp_val {
            snap.title_exp_linear = exp;
        }
        if let Some((v, sky_scale)) = inv_pre_val {
            snap.inv_pre_exposure_val = v;
            if let Some(s) = sky_scale {
                snap.sky_cube_inv_scale = s;
                static ONCE_SKY_SCALE: std::sync::Once = std::sync::Once::new();
                ONCE_SKY_SCALE.call_once(|| {
                    tracing::info!(
                        inv_pre_exp = v,
                        sky_cube_inv_scale = s,
                        "RTXPT v2 read live g_LuxCompressionInfo[0].z (skyCubeInvScale)"
                    );
                });
            }
        }
        if let Some((b, interior_tint_bytes, s48_bytes, sky48_bytes, s61_bytes, sun_cone_bytes)) = sun_update {
            let rf = |src: &[u8], off: usize| f32::from_le_bytes([src[off], src[off + 1], src[off + 2], src[off + 3]]);
            if let Some(ref it) = interior_tint_bytes {
                let tint = [rf(it, 0), rf(it, 4), rf(it, 8)];
                if tint.iter().all(|v| v.is_finite() && *v >= 0.0 && *v <= 16.0) {
                    snap.interior_sky_tint = tint;
                    snap.has_interior_sky_tint = true;
                }
            }
            if let Some((ref sk, full_176)) = sky48_bytes {
                let near_scale = rf(sk, 12);
                let fade_dist = rf(sk, 16);
                let global_scale = rf(sk, 24);
                if near_scale.is_finite() && near_scale >= 0.0 && near_scale <= 16.0 {
                    snap.sky_near_scale = near_scale;
                    snap.has_sky_s48 = true;
                }
                if fade_dist.is_finite() && fade_dist >= 0.0 && fade_dist <= 100_000.0 {
                    snap.sky_fade_dist = fade_dist;
                }
                if global_scale.is_finite() && global_scale >= 0.0 && global_scale <= 16.0 {
                    snap.sky_global_scale = global_scale;
                    snap.has_sky_s48 = true;
                }
                if full_176 {
                    let rt_sun = rf(sk, 0);
                    let rt_emis = rf(sk, 20);
                    let fg_a = [rf(sk, 152), rf(sk, 156), rf(sk, 160)];
                    let fg_b = [rf(sk, 164), rf(sk, 168), rf(sk, 172)];
                    if rt_sun.is_finite() && rt_sun >= 0.0 && rt_sun <= 16.0 {
                        snap.rt_sun_s48_scale = rt_sun;
                        snap.has_rt_sun_s48 = true;
                    }
                    if rt_emis.is_finite() && rt_emis >= 0.0 && rt_emis <= 16.0 {
                        snap.rt_emissive_scale = rt_emis;
                        snap.has_rt_emissive_scale = true;
                    }
                    if fg_a.iter().all(|v| v.is_finite()) && fg_b.iter().all(|v| v.is_finite()) {
                        snap.fg_gi_scale_a = fg_a;
                        snap.fg_gi_scale_b = fg_b;
                        snap.has_fg_gi_scale = true;
                    }
                }
            }
            let rt_sun_lux_opt = s61_bytes
                .as_ref()
                .and_then(|(x, full_100)| full_100.then(|| rf(x, 96)))
                .filter(|v| v.is_finite() && *v >= 0.0 && *v < 500_000.0);
            if let Some(rtl) = rt_sun_lux_opt {
                snap.rt_sun_lux = rtl;
                snap.has_rt_sun_lux = true;
            }
            static ONCE_SKY_S48: std::sync::Once = std::sync::Once::new();
            if sky48_bytes.is_some() {
                ONCE_SKY_S48.call_once(|| {
                    tracing::info!(
                        sky_near_scale = snap.sky_near_scale,
                        sky_fade_dist = snap.sky_fade_dist,
                        sky_global_scale = snap.sky_global_scale,
                        rt_sun_s48_scale = snap.rt_sun_s48_scale,
                        rt_emissive_scale = snap.rt_emissive_scale,
                        rt_sun_lux = snap.rt_sun_lux,
                        has_rt_sun_lux = snap.has_rt_sun_lux,
                        fg_gi_scale_a = ?snap.fg_gi_scale_a,
                        fg_gi_scale_b = ?snap.fg_gi_scale_b,
                        "RTXPT v2 live retail s48/s61 sky & RTGI bounce modifiers (+0x710..+0x7C0, s61+0xB4)"
                    );
                });
            }
            static ONCE_SKY_S0_TINT: std::sync::Once = std::sync::Once::new();
            if interior_tint_bytes.is_some() {
                ONCE_SKY_S0_TINT.call_once(|| {
                    tracing::info!(
                        interior_sky_tint = ?snap.interior_sky_tint,
                        "RTXPT v2 live retail s0[+0x148] interiorSkyTint captured!"
                    );
                });
            }
            let neg_dir = [rf(&b, 0), rf(&b, 4), rf(&b, 8)];
            let dlen = (neg_dir[0] * neg_dir[0] + neg_dir[1] * neg_dir[1] + neg_dir[2] * neg_dir[2]).sqrt();
            let base_rgb = [rf(&b, 28), rf(&b, 32), rf(&b, 36)];
            let dir_z = if dlen > 0.5 { -neg_dir[2] / dlen } else { 0.0 };
            let sun_lux = s61_bytes
                .as_ref()
                .map(|(x, _)| rf(x, 0))
                .filter(|v| v.is_finite() && *v >= 0.0 && *v < 500_000.0)
                .unwrap_or_else(|| {
                    if dir_z > 0.02 && base_rgb[0].max(base_rgb[1]).max(base_rgb[2]) > 1e-4 {
                        95_000.0 * (dir_z * 2.0).clamp(0.15, 1.0)
                    } else {
                        0.0
                    }
                });
            if snap.has_rt_sun_lux || snap.has_rt_sun_s48 {
                let sun_ratio = if snap.has_rt_sun_lux && sun_lux > 1.0 {
                    (snap.rt_sun_lux / sun_lux).clamp(0.05, 1.5)
                } else {
                    1.0
                };
                let s48_mul = if snap.has_rt_sun_s48 {
                    snap.rt_sun_s48_scale.clamp(0.05, 2.0)
                } else {
                    1.0
                };
                // Retail `75aa1158:0034cc..003bc4`: `s48[+0x710] * (s61[+0xB4] / s61[+0x54]) * 0.81`.
                snap.rt_sun_bounce_scale = (sun_ratio * s48_mul * 0.81).clamp(0.05, 1.5);
                snap.has_rt_sun_bounce_scale = true;
            }
            let s48_raw_ang = s48_bytes
                .as_ref()
                .map(|x| rf(x, 0).atan2(rf(x, 4)))
                .filter(|v| v.is_finite() && *v > 1e-4 && *v < 0.25);
            let rt_cone_ang = sun_cone_bytes.as_ref().and_then(|x| {
                let cos_clear = rf(x, 8);
                let cos_overcast = rf(x, 12);
                let cos_ped_clear = rf(x, 24);
                let cos_ped_overcast = rf(x, 28);
                if cos_clear.is_finite() && cos_clear > 0.90 && cos_clear < 0.999999 {
                    let ang_clear = cos_clear.acos();
                    let ang_ped = if cos_ped_clear.is_finite() && cos_ped_clear > 0.90 && cos_ped_clear < 0.999999 {
                        cos_ped_clear.acos()
                    } else {
                        ang_clear
                    };
                    Some((ang_clear, ang_ped, cos_clear, cos_overcast, cos_ped_clear, cos_ped_overcast))
                } else {
                    None
                }
            });
            let half_ang = rt_cone_ang
                .map(|(ang_clear, _, _, _, _, _)| ang_clear.clamp(0.00465, 0.05))
                .or_else(|| s48_raw_ang.map(|v| v.clamp(0.00465, 0.04)))
                .unwrap_or(0.00465);
            // Stock GTA VI (`ffd9788b` `%1348..%1379`) uses a wider dedicated ped sun cone (`cb[12]`);
            // when `rt_cone_ang` is live use `ang_ped` directly, otherwise fall back to `max(half_ang * 1.85, 0.032)` (~1.8 deg).
            let ped_half_ang = rt_cone_ang
                .map(|(_, ang_ped, _, _, _, _)| ang_ped.clamp(half_ang, 0.09))
                .unwrap_or_else(|| (half_ang * 1.85).clamp(0.028, 0.075));
            if dlen > 0.5 && base_rgb.iter().all(|v| v.is_finite() && *v >= 0.0) {
                snap.sun_dir_to = [-neg_dir[0] / dlen, -neg_dir[1] / dlen, -neg_dir[2] / dlen];
                snap.sun_radiance_si = [
                    base_rgb[0] * sun_lux,
                    base_rgb[1] * sun_lux,
                    base_rgb[2] * sun_lux,
                ];
                snap.sun_half_angle_rad = half_ang;
                snap.ped_sun_half_angle_rad = ped_half_ang;
                snap.sun_valid = true;
                static ONCE_SUN_LOCKED: std::sync::Once = std::sync::Once::new();
                ONCE_SUN_LOCKED.call_once(|| {
                    tracing::info!(
                        presented = now,
                        sun_dir = ?snap.sun_dir_to,
                        sun_lux,
                        half_ang_deg = half_ang.to_degrees(),
                        s48_deg = s48_raw_ang.map(f32::to_degrees),
                        rt_cone = ?rt_cone_ang.map(|(ac, ap, cc, co, pc, po)| (ac.to_degrees(), ap.to_degrees(), cc, co, pc, po)),
                        has_s61 = s61_bytes.is_some(),
                        has_s48 = s48_bytes.is_some(),
                        inv_pre_exp = snap.inv_pre_exposure_val,
                        "RTXPT v2 locked live directional sun"
                    );
                });
            }
        }
        if let Some((parsed, copy_eye, raw)) = local_lights_update {
            snap.local_lights = parsed;
            snap.local_lights_copy_eye = copy_eye;
            if let Some((recs, cols)) = raw {
                snap.raw_lights_512b = recs;
                snap.raw_colors_16b = cols;
            }
        }
        if let Some((merged, copy_eye, d_min)) = lod_lights_update {
            snap.lod_lights = merged;
            snap.lod_lights_copy_eye = copy_eye;
            snap.lod_lights_min_dist = d_min;
        }
        if let Some((decoded, raw)) = sm_update {
            snap.shadow_table = decoded;
            snap.raw_shadow_table_136b = raw;
        }
        if let Some(cs) = cloud_update {
            snap.cloud_shadow_params = cs;
            static ONCE_CLOUD_LOCKED: std::sync::Once = std::sync::Once::new();
            ONCE_CLOUD_LOCKED.call_once(|| {
                tracing::info!(
                    row0 = ?cs.rows[0],
                    row1 = ?cs.rows[1],
                    row2 = ?cs.rows[2],
                    fallback = cs.fallback,
                    min_shadow = cs.min_shadow,
                    "RTXPT v2 locked live volumetric cloud shadow projection matrix (roots[1] slot 15 +528)"
                );
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_cloud_shadow_projection_packet() {
        let mut mat = [0u8; 48];
        let vals: [f32; 12] = [
            0.0005, 0.0, 0.0, 0.5,
            0.0, 0.0005, 0.0, 0.5,
            0.0, 0.0, -0.001, 0.8,
        ];
        for (i, v) in vals.iter().enumerate() {
            mat[i * 4..(i + 1) * 4].copy_from_slice(&v.to_le_bytes());
        }
        let mut s48 = [0u8; 8];
        s48[0..4].copy_from_slice(&1.0f32.to_le_bytes());
        s48[4..8].copy_from_slice(&0.05f32.to_le_bytes());
        let cs = decode_cloud_shadow_packet(&mat, Some(&s48), [10.0, 20.0, 30.0]).expect("valid cloud shadow");
        assert!(cs.valid);
        assert!((cs.rows[0][0] - 0.0005).abs() < 1e-7);
        assert!((cs.rows[2][3] - 0.8).abs() < 1e-6);
        assert!((cs.fallback - 1.0).abs() < 1e-6);
        assert!((cs.min_shadow - 0.05).abs() < 1e-6);
        assert_eq!(cs.copy_eye, [10.0, 20.0, 30.0]);
        assert!(decode_cloud_shadow_packet(&[0u8; 48], None, [0.0; 3]).is_none());
    }
}

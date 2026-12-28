//! Byte-exact `#[repr(C)]` Rust ABI mirroring unmodified upstream NVIDIA `RTXPT-v2` headers:
//! - `RTXPT-v2/Rtxpt/Shaders/SampleConstantBuffer.h`
//! - `RTXPT-v2/Rtxpt/Shaders/PathTracer/PathTracerShared.h`
//! - `RTXPT-v2/Rtxpt/Shaders/Libraries/SHaRC/SharcConstants.h`
//! - `RTXPT-v2/Rtxpt/Shaders/PathTracer/Lighting/PolymorphicLight.h`
//! - `RTXPT-v2/Rtxpt/Shaders/Libraries/NEE-AT/NEEATShared.hlsli`

use super::rage_decode::{f32_to_f16, oct_encode_unorm32};

pub const RTXPT_INVALID_LIGHT_INDEX: u32 = 0xFFFF_FFFF;
pub const POLYMORPHIC_LIGHT_TYPE_SHIFT: u32 = 24;
pub const POLYMORPHIC_LIGHT_SHAPING_BIT: u32 = 1 << 28;
pub const POLYMORPHIC_LIGHT_MIN_LOG2_RADIANCE: f32 = -8.0;
pub const POLYMORPHIC_LIGHT_MAX_LOG2_RADIANCE: f32 = 40.0;

pub const LIGHT_TYPE_SPHERE: u32 = 0;
pub const LIGHT_TYPE_TRIANGLE: u32 = 1;
pub const LIGHT_TYPE_DIRECTIONAL: u32 = 2;
pub const LIGHT_TYPE_ENVIRONMENT: u32 = 3;
pub const LIGHT_TYPE_POINT: u32 = 4;

/// Matches `SimpleViewConstants` in `SampleConstantBuffer.h` (368 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SimpleViewConstants {
    pub mat_world_to_view: [[f32; 4]; 4],
    pub mat_view_to_clip: [[f32; 4]; 4],
    pub mat_world_to_clip: [[f32; 4]; 4],
    pub mat_world_to_clip_no_offset: [[f32; 4]; 4],
    pub mat_clip_to_world_no_offset: [[f32; 4]; 4],
    pub viewport_origin: [f32; 2],
    pub viewport_size: [f32; 2],
    pub viewport_size_inv: [f32; 2],
    pub pixel_offset: [f32; 2],
    pub clip_to_window_scale: [f32; 2],
    pub clip_to_window_bias: [f32; 2],
}

impl Default for SimpleViewConstants {
    fn default() -> Self {
        let id = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
        Self {
            mat_world_to_view: id,
            mat_view_to_clip: id,
            mat_world_to_clip: id,
            mat_world_to_clip_no_offset: id,
            mat_clip_to_world_no_offset: id,
            viewport_origin: [0.0, 0.0],
            viewport_size: [1920.0, 1080.0],
            viewport_size_inv: [1.0 / 1920.0, 1.0 / 1080.0],
            pixel_offset: [0.0, 0.0],
            clip_to_window_scale: [960.0, -540.0],
            clip_to_window_bias: [960.0, 540.0],
        }
    }
}

/// Matches `EnvMapSceneParams` in `EnvMap.hlsli` (112 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct EnvMapSceneParams {
    pub transform: [[f32; 4]; 3],
    pub inv_transform: [[f32; 4]; 3],
    pub color_multiplier: [f32; 3],
    pub enabled: f32,
}

impl Default for EnvMapSceneParams {
    fn default() -> Self {
        // Verified against live `t_RageSkyCube` peak sun texel (`+0.9135, -0.3782, +0.1499`)
        // vs world `sun_dir_to` (`+0.9220, -0.3569, +0.1499`): standard D3D12 cube axes are identity.
        let rage_sky = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
        Self {
            transform: rage_sky,
            inv_transform: rage_sky,
            color_multiplier: [1.0, 1.0, 1.0],
            enabled: 0.0,
        }
    }
}

/// Matches `EnvMapImportanceSamplingParams` in `EnvMap.hlsli` (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct EnvMapImportanceSamplingParams {
    pub importance_inv_dim: [f32; 2],
    pub importance_base_mip: u32,
    pub padding0: u32,
}

/// Matches `PathTracerCameraData` in `PathTracerShared.h` (112 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PathTracerCameraData {
    pub pos_w: [f32; 3],
    pub near_z: f32,
    pub direction_w: [f32; 3],
    pub pixel_cone_spread_angle: f32,
    pub camera_u: [f32; 3],
    pub far_z: f32,
    pub camera_v: [f32; 3],
    pub focal_distance: f32,
    pub camera_w: [f32; 3],
    pub aspect_ratio: f32,
    pub viewport_size: [u32; 2],
    pub aperture_radius: f32,
    pub _padding0: f32,
    pub jitter: [f32; 2],
    pub _padding1: f32,
    pub _padding2: f32,
}

/// Matches `SharcConstants` in `SharcConstants.h` (96 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SharcConstants {
    pub accumulation_frame_num: i32,
    pub stale_frame_num: i32,
    pub sharc_debug: i32,
    pub padding0: i32,
    pub entries_num: i32,
    pub downscale_factor: i32,
    pub scene_scale: f32,
    pub min_roughness_override: f32,
    pub material_demodulation: u32,
    pub separate_emissive: u32,
    pub path_state_capacity: u32,
    pub terminate_threshold: f32,
    pub hash_entries_bindless_index: u32,
    pub accumulation_bindless_index: u32,
    pub resolved_bindless_index: u32,
    pub path_state_bindless_index: u32,
    pub camera_position: [f32; 4],
    pub camera_position_prev: [f32; 4],
}

impl Default for SharcConstants {
    fn default() -> Self {
        Self {
            accumulation_frame_num: 10,
            stale_frame_num: 64,
            sharc_debug: 0,
            padding0: 0,
            entries_num: 1 << 20,
            downscale_factor: 5,
            scene_scale: 35.0,
            min_roughness_override: 0.4,
            material_demodulation: 1,
            separate_emissive: 1,
            path_state_capacity: 0,
            terminate_threshold: 3.5,
            hash_entries_bindless_index: 0,
            accumulation_bindless_index: 0,
            resolved_bindless_index: 0,
            path_state_bindless_index: 0,
            camera_position: [0.0; 4],
            camera_position_prev: [0.0; 4],
        }
    }
}

/// Matches `PathTracerConstants` in `PathTracerShared.h` (464 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PathTracerConstants {
    pub image_width: u32,
    pub image_height: u32,
    pub sample_base_index: u32,
    pub per_pixel_jitter_aa_scale: f32,

    pub bounce_count: u32,
    pub diffuse_bounce_count: u32,
    pub environment_map_diffuse_sample_mip_level: f32,
    pub tex_lod_bias: f32,

    pub inv_sub_sample_count: f32,
    pub firefly_filter_threshold: f32,
    pub pre_exposed_gray_luminance: f32,
    pub denoising_enabled: u32,

    pub frame_index: u32,
    pub use_restir_di: u32,
    pub use_restir_gi: u32,
    pub _padding5: u32,

    pub denoising_layers_split_stop_threshold: f32,
    pub _padding3: f32,
    pub _padding4: u32,
    pub denoising_layers_suppress_primary_indirect_specular_k: f32,

    pub denoiser_radiance_clamp_k: f32,
    pub dlss_rr_brightness_clamp_k: f32,
    pub denoising_layers_anti_aliasing_fallthrough: f32,
    pub active_denoising_layer_count: u32,

    pub max_denoising_layer_vertex_depth: u32,
    pub allow_primary_surface_replacement: u32,
    pub generic_ts_line_stride: u32,
    pub generic_ts_plane_stride: u32,

    pub nee_enabled: u32,
    pub nee_type: u32,
    pub nee_candidate_samples: u32,
    pub nee_full_samples: u32,

    pub _padding6: u32,
    pub stf_magnification_method: u32,
    pub stf_filter_mode: u32,
    pub stf_gaussian_sigma: f32,

    pub camera: PathTracerCameraData,
    pub prev_camera: PathTracerCameraData,
    pub sharc: SharcConstants,
}

impl Default for PathTracerConstants {
    fn default() -> Self {
        // Working space is GTA VI pre-exposed HDR (`middle grey = 0.18`).
        Self {
            image_width: 1920,
            image_height: 1080,
            sample_base_index: 0,
            per_pixel_jitter_aa_scale: 0.0,
            bounce_count: 4,
            diffuse_bounce_count: 2,
            environment_map_diffuse_sample_mip_level: 0.0,
            tex_lod_bias: 0.0,
            inv_sub_sample_count: 1.0,
            firefly_filter_threshold: 8.0,
            pre_exposed_gray_luminance: 0.18,
            denoising_enabled: 1,
            frame_index: 0,
            use_restir_di: 0,
            use_restir_gi: 0,
            _padding5: 0,
            denoising_layers_split_stop_threshold: 0.05,
            _padding3: 0.0,
            _padding4: 0,
            denoising_layers_suppress_primary_indirect_specular_k: 0.0,
            denoiser_radiance_clamp_k: 25.0,
            dlss_rr_brightness_clamp_k: 25.0,
            denoising_layers_anti_aliasing_fallthrough: 0.0,
            active_denoising_layer_count: 1,
            max_denoising_layer_vertex_depth: 1,
            allow_primary_surface_replacement: 0,
            generic_ts_line_stride: 0,
            generic_ts_plane_stride: 0,
            nee_enabled: 1,
            nee_type: 1, // NEE-AT
            nee_candidate_samples: 8,
            nee_full_samples: 1,
            _padding6: 0,
            stf_magnification_method: 0,
            stf_filter_mode: 0,
            stf_gaussian_sigma: 0.0,
            camera: PathTracerCameraData::default(),
            prev_camera: PathTracerCameraData::default(),
            sharc: SharcConstants::default(),
        }
    }
}

/// Matches `DebugConstants` in `PathTracerDebug.hlsli` (64 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct DebugConstants {
    pub pick_x: i32,
    pub pick_y: i32,
    pub pick: i32,
    pub debug_line_scale: f32,
    pub show_wireframe: u32,
    pub debug_view_type: i32,
    pub debug_view_denoising_layer_index: i32,
    pub explore_delta_tree: i32,
    pub image_width: i32,
    pub image_height: i32,
    pub mouse_x: i32,
    pub mouse_y: i32,
    pub camera_pos_w: [f32; 3],
    pub _padding0: f32,
}

/// Matches `LightControlData` in `SampleConstantBuffer.h` (48 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct LightControlData {
    pub analytic_light_offset: u32,
    pub analytic_light_count: u32,
    pub local_region_first_light_index: u32,
    pub local_region_num_lights: u32,
    pub infinite_region_first_light_index: u32,
    pub infinite_region_num_lights: u32,
    pub local_region_num_analytic_lights: u32,
    pub environment_light_index: u32,
    pub environment_light_present: u32,
    pub _pad1: u32,
    pub _pad2: u32,
    pub _pad3: u32,
}

/// Matches `SampleConstants` in `SampleConstantBuffer.h` (1456 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SampleConstants {
    pub view: SimpleViewConstants,
    pub previous_view: SimpleViewConstants,
    pub env_map_scene_params: EnvMapSceneParams,
    pub env_map_importance_params: EnvMapImportanceSamplingParams,
    pub pt_consts: PathTracerConstants,
    pub debug: DebugConstants,
    pub denoising_hit_param_consts: [f32; 3],
    pub material_count: u32,
    pub light_control: LightControlData,
}

/// Matches `SampleMiniConstants` (16 root 32-bit constants = 64 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SampleMiniConstants {
    pub params: [u32; 4],
    pub params1: [u32; 4],
    pub params2: [u32; 4],
    pub params3: [u32; 4],
}

/// Matches `PolymorphicLightInfo` in `PolymorphicLight.h` (32 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PolymorphicLightInfo {
    pub center: [f32; 3],
    pub color_type_and_flags: u32,
    pub direction1: u32,
    pub direction2: u32,
    pub scalars: u32,
    pub log_radiance: u32,
}

/// Matches `PolymorphicLightInfoEx` in `PolymorphicLight.h` (16 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PolymorphicLightInfoEx {
    pub ies_profile_index: u32,
    pub primary_axis: u32,
    pub cos_cone_angle_and_softness: u32,
    pub cluster_index_and_count: u32,
}

impl Default for PolymorphicLightInfoEx {
    fn default() -> Self {
        Self {
            ies_profile_index: 0,
            primary_axis: 0,
            cos_cone_angle_and_softness: 0,
            cluster_index_and_count: RTXPT_INVALID_LIGHT_INDEX,
        }
    }
}

/// Matches `NEEAT::LightsBakerEnvMapParams` in `NEEATShared.hlsli` (112 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct LightsBakerEnvMapParams {
    pub transform: [[f32; 4]; 3],
    pub inv_transform: [[f32; 4]; 3],
    pub color_multiplier: [f32; 3],
    pub enabled: f32,
}

impl Default for LightsBakerEnvMapParams {
    fn default() -> Self {
        let id = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
        ];
        Self {
            transform: id,
            inv_transform: id,
            color_multiplier: [1.0, 1.0, 1.0],
            enabled: 0.0,
        }
    }
}

/// Matches `NEEAT::LightsBakerConstants` in `NEEATShared.hlsli` (464 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct LightsBakerConstants {
    pub distant_vs_local_relative_importance: f32,
    pub env_map_importance_map_mip_count: u32,
    pub env_map_importance_map_resolution: u32,
    pub triangle_light_task_count: u32,

    pub feedback_resolution: [u32; 2],
    pub blended_feedback_resolution: [u32; 2],

    pub mouse_cursor_pos: [u32; 2],
    pub prev_over_current_viewport_size: [f32; 2],

    pub debug_draw_type: i32,
    pub debug_draw_tile_lights: u32,
    pub update_counter: u32,
    pub debug_draw_frustum: u32,

    pub importance_boost_intensity_delta: f32,
    pub importance_boost_frustum_mul: f32,
    pub importance_boost_frustum_fade_distance: f32,
    pub light_cluster_brightness_exponent: f32,

    pub scene_camera_pos: [f32; 3],
    pub scene_average_contents_distance: f32,

    pub depth_disocclusion_threshold: f32,
    pub enable_motion_reprojection: u32,
    pub reservoir_history_dropoff: f32,
    pub enable_light_clusters: u32,

    pub current_weights_buffer_offset: u32,
    pub historic_weights_buffer_offset: u32,
    pub light_cluster_lod_exponent: f32,
    pub light_cluster_lod_multiplier: f32,

    pub frustum_planes: [[f32; 4]; 6],
    pub frustum_corners: [[f32; 4]; 8],

    pub env_map_params: LightsBakerEnvMapParams,
}

impl Default for LightsBakerConstants {
    fn default() -> Self {
        Self {
            distant_vs_local_relative_importance: 0.0,
            env_map_importance_map_mip_count: 0,
            env_map_importance_map_resolution: 0,
            triangle_light_task_count: 0,
            feedback_resolution: [0, 0],
            blended_feedback_resolution: [0, 0],
            mouse_cursor_pos: [0, 0],
            prev_over_current_viewport_size: [1.0, 1.0],
            debug_draw_type: 0,
            debug_draw_tile_lights: 0,
            update_counter: 0,
            debug_draw_frustum: 0,
            importance_boost_intensity_delta: 0.0,
            importance_boost_frustum_mul: 0.0,
            importance_boost_frustum_fade_distance: 5.0,
            light_cluster_brightness_exponent: 0.5,
            scene_camera_pos: [0.0; 3],
            scene_average_contents_distance: 10.0,
            depth_disocclusion_threshold: 1.5,
            enable_motion_reprojection: 0,
            reservoir_history_dropoff: 0.005,
            enable_light_clusters: 0,
            current_weights_buffer_offset: 0,
            historic_weights_buffer_offset: 0,
            light_cluster_lod_exponent: 2.0,
            light_cluster_lod_multiplier: 3000.0,
            frustum_planes: [[0.0; 4]; 6],
            frustum_corners: [[0.0; 4]; 8],
            env_map_params: LightsBakerEnvMapParams::default(),
        }
    }
}

/// Matches `EnvMapImportanceSamplingBakerConstants` in `EnvMapImportanceSamplingBaker.hlsl` (48 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct EnvMapImportanceSamplingBakerConstants {
    pub source_cube_dim: u32,
    pub source_cube_mip_count: u32,
    pub sample_index: u32,
    pub padding1: u32,
    pub importance_map_dim: [u32; 2],
    pub importance_map_dim_in_samples: [u32; 2],
    pub importance_map_num_samples: [u32; 2],
    pub importance_map_inv_samples: f32,
    pub importance_map_base_mip: u32,
}

const _: () = assert!(std::mem::size_of::<LightsBakerEnvMapParams>() == 112);
const _: () = assert!(std::mem::size_of::<LightsBakerConstants>() == 464);
const _: () = assert!(std::mem::size_of::<EnvMapImportanceSamplingBakerConstants>() == 48);

/// Matches `NEEAT::ControlData` in `NEEATShared.hlsli` (576 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct NeeatControlData {
    pub total_light_count: u32,
    pub envmap_quad_node_count: u32,
    pub analytic_light_count: u32,
    pub triangle_light_count: u32,

    pub sampling_proxy_count: u32,
    pub historic_total_light_count: u32,
    pub last_frame_temporal_feedback_available: u32,
    pub last_frame_local_samples_available: u32,

    pub proxy_build_task_count: u32,
    pub weights_sum_uint: u32,
    pub importance_sampling_type: u32,
    pub clustered_triangle_count: u32,

    pub temporal_feedback_required: u32,
    pub total_max_feedback_count: u32,
    pub global_feedback_use_weight: f32,
    pub local_to_global_sample_ratio: f32,

    pub tile_buffer_height: u32,
    pub screen_space_vs_world_space_threshold: f32,
    pub local_sampling_resolution: [u32; 2],

    pub local_sampling_tile_jitter: [u32; 2],
    pub local_sampling_tile_jitter_prev: [u32; 2],

    pub valid_feedback_count: u32,
    pub dbg_freeze_feedback: u32,
    pub light_cluster_count: u32,
    pub active_light_cluster_count: u32,

    pub baker_constants: LightsBakerConstants,
}

impl Default for NeeatControlData {
    fn default() -> Self {
        Self {
            total_light_count: 0,
            envmap_quad_node_count: 0,
            analytic_light_count: 0,
            triangle_light_count: 0,
            sampling_proxy_count: 0,
            historic_total_light_count: 0,
            last_frame_temporal_feedback_available: 0,
            last_frame_local_samples_available: 0,
            proxy_build_task_count: 0,
            weights_sum_uint: 0,
            importance_sampling_type: 1,
            clustered_triangle_count: 0,
            temporal_feedback_required: 0,
            total_max_feedback_count: 0,
            global_feedback_use_weight: 0.0,
            local_to_global_sample_ratio: 0.0,
            tile_buffer_height: 0,
            screen_space_vs_world_space_threshold: 0.0,
            local_sampling_resolution: [0, 0],
            local_sampling_tile_jitter: [0, 0],
            local_sampling_tile_jitter_prev: [0, 0],
            valid_feedback_count: 0,
            dbg_freeze_feedback: 0,
            light_cluster_count: 0,
            active_light_cluster_count: 0,
            baker_constants: LightsBakerConstants::default(),
        }
    }
}

/// GTA VI per-light shaping, clip-plane, 2D/Cube Gobo, `+0x4C` textured area/emissive light,
/// `r18` flags, and RT shadow owner-fixture descriptor (`d45b2b89` + `2561af95` + `07c93bfb`,
/// 240 bytes = 15 x float4), bound at `t33` (`t_RageLightClips`) and indexed via unused
/// `PolymorphicLightInfoEx::ies_profile_index` (`idx + 1`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct RageLightClipData {
    pub clip_planes: [[f32; 4]; 12],
    pub light_pos_inv_rmax_sq: [f32; 4], // xyz = camera-relative light center, w = 1 / r_max^2
    pub meta: [u32; 4],                  // x = clip_count(0..11) | (clip_invert<<4) | (area_mip_count<<8), y = rect fade / r_bulb^2, z = kind | (r18_hi16 << 16), w = flags | (rect_hair_scale<<16)
    pub axis_a_hw: [f32; 4],             // xyz = tangent_a, w = half_width
    pub axis_c_hh: [f32; 4],             // xyz = axis_c (dir x tangent_a), w = half_height
    pub barn_doors: [f32; 4],            // [a_scale, a_bias, c_scale, c_bias]
    pub owner_keys_bias: [u32; 4],       // [owner_key52, owner_key53, shadow_near_bias_bits, shadow_flags]
    pub dir_fade: [f32; 4],              // xyz = normalized dir, w = gobo_fade_bias (+0x64)
    pub gobo_proj_uv: [f32; 4],          // xy = Spot(goboProjXY,goboProjZ) / Rect(projMipScaleXY), zw = goboUvScale (+0x70)
    pub gobo_meta: [u32; 4],             // x = gobo_srv_idx, y = gobo_tint_rgb24, z = f16(gobo_fade_slope)|(capBlend<<16), w = minRoughBoost|(f16(specEmitRadius)<<16)
    pub motion_meta: [f32; 4],           // xyz = delta_world_pos, w = is_moving (0/1)
    pub area_meta: [u32; 4],             // x = area_tex_srv_idx | (diff_blend<<24), y = rec[+0x74] uvScale f16x2, z = rec[+0x78] uvBias f16x2, w = rec[+0x50] projMipScale f16x2
}

/// Stage 6D GPU Frame-N local-light patch descriptor (32 bytes = 8 x u32), matching `V2PatchLocalLights.hlsl`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PatchLocalLightMeta {
    pub analytic_idx: u32,
    pub clip_idx: u32,
    pub src_slot_and_meta: u32,
    pub owner_key52: u32,
    pub owner_key53: u32,
    pub scale_bits: u32,
    pub aux0_bits: u32,
    pub aux1_bits: u32,
}

/// Packs HDR RGB into RTXPT's exact `PolymorphicLightInfo` RGB8 + log2-radiance encoding.
pub fn pack_polymorphic_color_and_radiance(rgb: [f32; 3], light_type: u32, flags: u32) -> (u32, u32) {
    let max_c = rgb[0].max(rgb[1]).max(rgb[2]);
    if !max_c.is_finite() || max_c <= 0.0 {
        return ((light_type & 0xF) << POLYMORPHIC_LIGHT_TYPE_SHIFT | flags, 0);
    }
    let log2_r = max_c.log2().clamp(
        POLYMORPHIC_LIGHT_MIN_LOG2_RADIANCE,
        POLYMORPHIC_LIGHT_MAX_LOG2_RADIANCE,
    );
    let norm_log = (log2_r - POLYMORPHIC_LIGHT_MIN_LOG2_RADIANCE)
        / (POLYMORPHIC_LIGHT_MAX_LOG2_RADIANCE - POLYMORPHIC_LIGHT_MIN_LOG2_RADIANCE);
    let log_u16 = (norm_log * 65534.0).ceil().clamp(0.0, 65534.0) as u32 + 1;
    let decoded_r = 2.0_f32.powf(
        ((log_u16 - 1) as f32 / 65534.0)
            * (POLYMORPHIC_LIGHT_MAX_LOG2_RADIANCE - POLYMORPHIC_LIGHT_MIN_LOG2_RADIANCE)
            + POLYMORPHIC_LIGHT_MIN_LOG2_RADIANCE,
    );
    let inv = 1.0 / decoded_r.max(1e-12);
    let r8 = ((rgb[0] * inv).clamp(0.0, 1.0) * 255.0).round() as u32;
    let g8 = ((rgb[1] * inv).clamp(0.0, 1.0) * 255.0).round() as u32;
    let b8 = ((rgb[2] * inv).clamp(0.0, 1.0) * 255.0).round() as u32;
    let color_type_flags =
        r8 | (g8 << 8) | (b8 << 16) | ((light_type & 0xF) << POLYMORPHIC_LIGHT_TYPE_SHIFT) | flags;
    (color_type_flags, log_u16)
}

/// Builds an unmodified RTXPT `kDirectional` light (`dir_to_light` points toward the sun).
pub fn make_directional_light(
    dir_to_light: [f32; 3],
    half_angle_rad: f32,
    radiance: [f32; 3],
) -> (PolymorphicLightInfo, PolymorphicLightInfoEx) {
    let (ctf, log_rad) = pack_polymorphic_color_and_radiance(radiance, LIGHT_TYPE_DIRECTIONAL, 0);
    // RTXPT `DirectionalLight` expects direction FROM light (negated dir_to_light).
    let dir_from = [-dir_to_light[0], -dir_to_light[1], -dir_to_light[2]];
    let solid_angle = 2.0 * std::f32::consts::PI * (1.0 - half_angle_rad.clamp(1e-4, 0.25).cos());
    let base = PolymorphicLightInfo {
        center: [0.0; 3],
        color_type_and_flags: ctf,
        direction1: oct_encode_unorm32(dir_from),
        direction2: 0,
        scalars: u32::from(f32_to_f16(half_angle_rad)) | (u32::from(f32_to_f16(solid_angle)) << 16),
        log_radiance: log_rad,
    };
    (base, PolymorphicLightInfoEx::default())
}

/// Builds an unmodified RTXPT `kSphere` light with optional spot shaping (`(axis, cos_outer, cos_inner)`).
pub fn make_sphere_light(
    center: [f32; 3],
    radius: f32,
    radiance: [f32; 3],
    spot: Option<([f32; 3], f32, f32)>,
) -> (PolymorphicLightInfo, PolymorphicLightInfoEx) {
    let flags = if spot.is_some() { POLYMORPHIC_LIGHT_SHAPING_BIT } else { 0 };
    let (ctf, log_rad) = pack_polymorphic_color_and_radiance(radiance, LIGHT_TYPE_SPHERE, flags);
    let base = PolymorphicLightInfo {
        center,
        color_type_and_flags: ctf,
        direction1: 0,
        direction2: 0,
        scalars: u32::from(f32_to_f16(radius.clamp(0.005, 1000.0))),
        log_radiance: log_rad,
    };
    let ex = if let Some((axis, cos_outer_raw, cos_inner_raw)) = spot {
        let cos_outer = cos_outer_raw.clamp(-0.99, 0.995);
        let cos_inner = cos_inner_raw.clamp((cos_outer + 1e-3).min(1.0), 1.0);
        let softness = (cos_inner - cos_outer).max(1e-4);
        PolymorphicLightInfoEx {
            ies_profile_index: 0,
            primary_axis: oct_encode_unorm32(axis),
            cos_cone_angle_and_softness: u32::from(f32_to_f16(cos_outer))
                | (u32::from(f32_to_f16(softness)) << 16),
            cluster_index_and_count: RTXPT_INVALID_LIGHT_INDEX,
        }
    } else {
        PolymorphicLightInfoEx::default()
    };
    (base, ex)
}

/// Builds a pair of unmodified RTXPT `kTriangle` lights representing an exact physical rectangle area light.
pub fn make_rect_as_triangles(
    center: [f32; 3],
    tangent_a: [f32; 3],
    normal_b: [f32; 3],
    half_w: f32,
    half_h: f32,
    radiance: [f32; 3],
) -> [(PolymorphicLightInfo, PolymorphicLightInfoEx); 2] {
    let c = [
        normal_b[1] * tangent_a[2] - normal_b[2] * tangent_a[1],
        normal_b[2] * tangent_a[0] - normal_b[0] * tangent_a[2],
        normal_b[0] * tangent_a[1] - normal_b[1] * tangent_a[0],
    ];
    let cl = (c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt().max(1e-6);
    let axis_c = [c[0] / cl, c[1] / cl, c[2] / cl];
    let hw = half_w.clamp(0.01, 50.0);
    let hh = half_h.clamp(0.01, 50.0);
    let corner = |sa: f32, sc: f32| -> [f32; 3] {
        [
            center[0] + tangent_a[0] * (sa * hw) + axis_c[0] * (sc * hh),
            center[1] + tangent_a[1] * (sa * hw) + axis_c[1] * (sc * hh),
            center[2] + tangent_a[2] * (sa * hw) + axis_c[2] * (sc * hh),
        ]
    };
    let p00 = corner(-1.0, -1.0);
    let p10 = corner(1.0, -1.0);
    let p11 = corner(1.0, 1.0);
    let p01 = corner(-1.0, 1.0);
    let make_tri = |v0: [f32; 3], v1: [f32; 3], v2: [f32; 3]| -> (PolymorphicLightInfo, PolymorphicLightInfoEx) {
        let e1 = [v1[0] - v0[0], v1[1] - v0[1], v1[2] - v0[2]];
        let e2 = [v2[0] - v0[0], v2[1] - v0[1], v2[2] - v0[2]];
        // Ensure cross(e1, e2) aligns with emission normal_b.
        let cr = [
            e1[1] * e2[2] - e1[2] * e2[1],
            e1[2] * e2[0] - e1[0] * e2[2],
            e1[0] * e2[1] - e1[1] * e2[0],
        ];
        let (a1, a2) = if cr[0] * normal_b[0] + cr[1] * normal_b[1] + cr[2] * normal_b[2] >= 0.0 {
            (e1, e2)
        } else {
            (e2, e1)
        };
        let (ctf, log_rad) = pack_polymorphic_color_and_radiance(radiance, LIGHT_TYPE_TRIANGLE, 0);
        let pack_pair = |x: f32, y: f32| u32::from(f32_to_f16(x)) | (u32::from(f32_to_f16(y)) << 16);
        // Upstream `TriangleLight::Create` (`PolymorphicLight.hlsli:485,511`) stores the triangle
        // barycenter `v0 + (edge1 + edge2) / 3` in `Base.Center` and reconstructs `base = Center - (edge1 + edge2) / 3`.
        let barycenter = [
            v0[0] + (a1[0] + a2[0]) / 3.0,
            v0[1] + (a1[1] + a2[1]) / 3.0,
            v0[2] + (a1[2] + a2[2]) / 3.0,
        ];
        let base = PolymorphicLightInfo {
            center: barycenter,
            color_type_and_flags: ctf,
            direction1: pack_pair(a1[0], a2[0]),
            direction2: pack_pair(a1[1], a2[1]),
            scalars: pack_pair(a1[2], a2[2]),
            log_radiance: log_rad,
        };
        (base, PolymorphicLightInfoEx::default())
    };
    [make_tri(p00, p10, p11), make_tri(p00, p11, p01)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn rust_abi_sizes_match_unmodified_rtxpt_v2_headers() {
        assert_eq!(size_of::<SimpleViewConstants>(), 368);
        assert_eq!(size_of::<EnvMapSceneParams>(), 112);
        assert_eq!(size_of::<EnvMapImportanceSamplingParams>(), 16);
        assert_eq!(size_of::<PathTracerCameraData>(), 112);
        assert_eq!(size_of::<SharcConstants>(), 96);
        assert_eq!(size_of::<PathTracerConstants>(), 464);
        assert_eq!(size_of::<DebugConstants>(), 64);
        assert_eq!(size_of::<LightControlData>(), 48);
        assert_eq!(size_of::<SampleConstants>(), 1456);
        assert_eq!(size_of::<SampleMiniConstants>(), 64);
        assert_eq!(size_of::<PolymorphicLightInfo>(), 32);
        assert_eq!(size_of::<PolymorphicLightInfoEx>(), 16);
        assert_eq!(size_of::<NeeatControlData>(), 576);
        assert_eq!(size_of::<PatchLocalLightMeta>(), 32);
        assert_eq!(size_of::<RageLightClipData>(), 368);
    }

    #[test]
    fn polymorphic_light_radiance_packing_roundtrips_pre_exposed_hdr() {
        for rgb in [[0.18, 0.18, 0.18], [18.5, 16.2, 12.1], [0.005, 0.002, 0.001], [500.0, 250.0, 50.0]] {
            let (ctf, log_u16) = pack_polymorphic_color_and_radiance(rgb, LIGHT_TYPE_SPHERE, 0);
            let max_dec = 2.0_f32.powf(
                ((log_u16 - 1) as f32 / 65534.0)
                    * (POLYMORPHIC_LIGHT_MAX_LOG2_RADIANCE - POLYMORPHIC_LIGHT_MIN_LOG2_RADIANCE)
                    + POLYMORPHIC_LIGHT_MIN_LOG2_RADIANCE,
            );
            let dec = [
                ((ctf & 0xFF) as f32 / 255.0) * max_dec,
                (((ctf >> 8) & 0xFF) as f32 / 255.0) * max_dec,
                (((ctf >> 16) & 0xFF) as f32 / 255.0) * max_dec,
            ];
            for c in 0..3 {
                let err = (dec[c] - rgb[c]).abs();
                assert!(err <= rgb[c].max(1e-3) * 0.02 + 1e-3, "channel {c}: got {} vs {}", dec[c], rgb[c]);
            }
        }
    }

    #[test]
    fn rect_triangle_light_center_roundtrips_upstream_barycenter() {
        let tris = make_rect_as_triangles(
            [1.0, 2.0, 3.0],
            [1.0, 0.0, 0.0],
            [0.0, 0.0, -1.0],
            0.5,
            0.25,
            [10.0, 10.0, 10.0],
        );
        for (tri, _) in tris {
            let e1 = [
                super::super::rage_decode::f16_to_f32((tri.direction1 & 0xFFFF) as u16),
                super::super::rage_decode::f16_to_f32((tri.direction2 & 0xFFFF) as u16),
                super::super::rage_decode::f16_to_f32((tri.scalars & 0xFFFF) as u16),
            ];
            let e2 = [
                super::super::rage_decode::f16_to_f32((tri.direction1 >> 16) as u16),
                super::super::rage_decode::f16_to_f32((tri.direction2 >> 16) as u16),
                super::super::rage_decode::f16_to_f32((tri.scalars >> 16) as u16),
            ];
            // Upstream `TriangleLight::Create`: `base = Center - (e1 + e2) / 3.0`.
            let v0 = [
                tri.center[0] - (e1[0] + e2[0]) / 3.0,
                tri.center[1] - (e1[1] + e2[1]) / 3.0,
                tri.center[2] - (e1[2] + e2[2]) / 3.0,
            ];
            assert!((v0[0] - 0.5).abs() < 1e-3, "v0.x={}", v0[0]);
            assert!((v0[1] - 2.25).abs() < 1e-3 || (v0[1] - 1.75).abs() < 1e-3, "v0.y={}", v0[1]);
            assert!((v0[2] - 3.0).abs() < 1e-3, "v0.z={}", v0[2]);
        }
    }
}

//! Official Upstream NVIDIA RTXDI (`ReSTIR DI` + `ReSTIR GI` + `FusedDIGIFinal`) Pass.
//!
//! Drives all 10 unmodified upstream NVIDIA RTXDI compute passes (`V2RtxdiPass.hlsl` wrapping
//! `RTXPT/Rtxpt/RTXDI/*.hlsl` against `RTXPT-v2` v1.9.0 `DenoisingLayers` & `StandardBSDF`):
//!   - Presampling: `PresampleLights`, `PresampleEnvironmentMap`
//!   - ReSTIR DI:   `GenerateInitialSamples` -> `TemporalResampling` -> `SpatialResampling` -> `DIFinalShading`
//!   - ReSTIR GI:   `GITemporalResampling` -> `GISpatialResampling` -> `GIFinalShading`
//!   - Fused:       `FusedDIGIFinalShading` (when both DI & GI are active, matching `AdvancedSample.cpp:309`)
//!
//! Shares GTA VI's live shader-visible `HostHeap` so `ResourceDescriptorHeap` bindless alpha-test
//! and DXR 1.2 Hardware OMM work natively on every single ReSTIR visibility ray.

use std::path::Path;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::abi::{
    LIGHT_TYPE_SPHERE, LIGHT_TYPE_TRIANGLE, POLYMORPHIC_LIGHT_MAX_LOG2_RADIANCE,
    POLYMORPHIC_LIGHT_MIN_LOG2_RADIANCE, PolymorphicLightInfo, PolymorphicLightInfoEx,
};
use super::lights_baker::{GPU_LOCAL_LIGHT_OFFSET, LightsBaker, MAX_BAKER_LIGHTS};
use super::root_sig::{
    self, OFF_MAT_TABLES, OFF_RTXDI_SRVS, OFF_RTXDI_UAVS, OFF_SRV, OFF_UAV_DEBUG, OFF_UAV_DEBUG_OUT,
    OFF_UAV_LAYERS, OFF_UAV_LIGHT_FB, OFF_UAV_OUT, OFF_UAV_PROBE, OFF_UAV_RR_GUIDES,
};
use super::RestirMode;
use super::bridge::{V2Heap as HostHeap, V2List as HostList};

const MAX_RTXDI_LIGHTS: u32 = 4096; // per frame (double-buffered -> 8192 total slots; mip0 is 64x64 = 4096, holds all 2048 GPU local + 384 LOD + sun + env)
const PDF_TEX_DIM: u32 = 64; // 64x64 = 4096 texels
const PDF_TEX_MIPS: u32 = 7; // 64 -> 32 -> 16 -> 8 -> 4 -> 2 -> 1
const IMPORT_SLOT_SRVS: u32 = 0; // t0..t3: baker.{lights_buf, lights_ex_buf, remap_c2p, remap_p2c}
const IMPORT_SLOT_UAVS: u32 = 4; // u0..u2: self.{light_data_buf, light_index_mapping_buf, local_light_pdf_tex mip0}
const IMPORT_SLOT_MIPS: u32 = 7; // 6 mip levels x 2 descriptors (src_srv, dst_uav) = 12
const IMPORT_HEAP_CAPACITY: u32 = IMPORT_SLOT_MIPS + (PDF_TEX_MIPS - 1) * 2; // 19
const NEIGHBOR_OFFSET_COUNT: u32 = 8192;
const RIS_TILE_SIZE: u32 = 1024;
const RIS_TILE_COUNT: u32 = 128;
const RIS_SEGMENT_ELEMS: u32 = RIS_TILE_SIZE * RIS_TILE_COUNT; // 131,072
const RIS_TOTAL_ELEMS: u32 = RIS_SEGMENT_ELEMS * 2; // local + env = 262,144
const RING_SLOTS: usize = 6;
const SURFACE_DATA_STRIDE: u32 = 64; // sizeof(PackedPathTracerSurfaceData)
const DI_RESERVOIR_STRIDE: u32 = 24; // sizeof(RTXDI_PackedDIReservoir)
const GI_RESERVOIR_STRIDE: u32 = 32; // sizeof(RTXDI_PackedGIReservoir)
const PT_RESERVOIR_STRIDE: u32 = 64; // sizeof(RTXDI_PackedPTReservoir) = 4 x uint4
const LIGHT_FULL_STRIDE: u32 = 48; // sizeof(PolymorphicLightInfoFull) = 32 + 16
#[cfg(test)]
const LIGHT_TYPE_ENVIRONMENT: u32 = 3; // PolymorphicLightType::kEnvironment (PolymorphicLight.h:39)
#[cfg(test)]
const POLYMORPHIC_LIGHT_TYPE_SHIFT: u32 = 24;

// Exact 1:1 ABI matching `RTXPT/External/Rtxdi/Include/Rtxdi/` + `ShaderParameters.h` (1936 bytes).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiRuntimeParams {
    neighbor_offset_mask: u32,
    active_checkerboard_field: u32,
    frame_index: u32,
    pad2: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiLightBufferRegion {
    first_light_index: u32,
    num_lights: u32,
    pad1: u32,
    pad2: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiEnvLightBufferParams {
    light_present: u32,
    light_index: u32,
    pad1: u32,
    pad2: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiLightBufferParams {
    local_light_buffer_region: RtxdiLightBufferRegion,
    infinite_light_buffer_region: RtxdiLightBufferRegion,
    environment_light_params: RtxdiEnvLightBufferParams,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiRisSegmentParams {
    buffer_offset: u32,
    tile_size: u32,
    tile_count: u32,
    pad1: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiReservoirBufferParams {
    reservoir_block_row_pitch: u32,
    reservoir_array_pitch: u32,
    pad1: u32,
    pad2: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiDiBufferIndices {
    initial_sampling_output: u32,
    temporal_input: u32,
    temporal_output: u32,
    spatial_input: u32,
    spatial_output: u32,
    shading_input: u32,
    pad1: u32,
    pad2: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiDiInitialSamplingParams {
    num_local_light_samples: u32,
    num_infinite_light_samples: u32,
    num_environment_samples: u32,
    num_brdf_samples: u32,
    brdf_cutoff: f32,
    brdf_ray_min_t: f32,
    local_light_sampling_mode: u32,
    enable_initial_visibility: u32,
    environment_map_importance_sampling: u32,
    pad1: u32,
    pad2: u32,
    pad3: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiDiTemporalParams {
    max_history_length: u32,
    bias_correction_mode: u32,
    depth_threshold: f32,
    normal_threshold: f32,
    enable_visibility_shortcut: u32,
    enable_permutation_sampling: u32,
    uniform_random_number: u32,
    permutation_sampling_threshold: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiBoilingFilterParams {
    enable_boiling_filter: u32,
    boiling_filter_strength: f32,
    pad1: u32,
    pad2: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiDiSpatialParams {
    num_samples: u32,
    num_disocclusion_boost_samples: u32,
    sampling_radius: f32,
    bias_correction_mode: u32,
    depth_threshold: f32,
    normal_threshold: f32,
    target_history_length: u32,
    enable_material_similarity_test: u32,
    discount_naive_samples: u32,
    pad1: u32,
    pad2: u32,
    pad3: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiDiSpatioTemporalParams {
    raw: [u32; 12],
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiShadingParams {
    enable_final_visibility: u32,
    reuse_final_visibility: u32,
    final_visibility_max_age: u32,
    final_visibility_max_distance: f32,
    enable_denoiser_input_packing: u32,
    pad1: u32,
    pad2: u32,
    pad3: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiDiParameters {
    reservoir_buffer_params: RtxdiReservoirBufferParams,
    buffer_indices: RtxdiDiBufferIndices,
    initial_sampling_params: RtxdiDiInitialSamplingParams,
    temporal_resampling_params: RtxdiDiTemporalParams,
    boiling_filter_params: RtxdiBoilingFilterParams,
    spatial_resampling_params: RtxdiDiSpatialParams,
    spatio_temporal_resampling_params: RtxdiDiSpatioTemporalParams,
    shading_params: RtxdiShadingParams,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RegirParameters {
    raw: [u32; 324], // 1296 bytes (ReGIR disabled)
}

impl Default for RegirParameters {
    fn default() -> Self {
        Self { raw: [0; 324] }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiGiBufferIndices {
    secondary_surface_restir_di_output: u32,
    temporal_input: u32,
    temporal_output: u32,
    spatial_input: u32,
    spatial_output: u32,
    final_shading_input: u32,
    pad1: u32,
    pad2: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiGiTemporalParams {
    depth_threshold: f32,
    normal_threshold: f32,
    max_history_length: u32,
    enable_fallback_sampling: u32,
    bias_correction_mode: u32,
    max_reservoir_age: u32,
    enable_permutation_sampling: u32,
    uniform_random_number: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiGiSpatialParams {
    depth_threshold: f32,
    normal_threshold: f32,
    num_samples: u32,
    sampling_radius: f32,
    bias_correction_mode: u32,
    pad1: u32,
    pad2: u32,
    pad3: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiGiFinalShadingParams {
    enable_final_visibility: u32,
    enable_final_mis: u32,
    pad1: u32,
    pad2: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiGiParameters {
    reservoir_buffer_params: RtxdiReservoirBufferParams,
    buffer_indices: RtxdiGiBufferIndices,
    temporal_resampling_params: RtxdiGiTemporalParams,
    boiling_filter_params: RtxdiBoilingFilterParams,
    spatial_resampling_params: RtxdiGiSpatialParams,
    spatio_temporal_raw: [u32; 12],
    final_shading_params: RtxdiGiFinalShadingParams,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiBridgeConstants {
    runtime_params: RtxdiRuntimeParams,
    light_buffer_params: RtxdiLightBufferParams,
    local_lights_ris: RtxdiRisSegmentParams,
    env_light_ris: RtxdiRisSegmentParams,
    restir_di: RtxdiDiParameters,
    regir: RegirParameters,
    restir_gi: RtxdiGiParameters,
    regir_indirect: [u32; 4],
    frame_index: u32,
    environment_map_importance_sampling: u32,
    max_lights: u32,
    ray_epsilon: f32,
    pad3: [u32; 2],
    local_light_pdf_texture_size: [u32; 2],
    frame_dim: [u32; 2],
    environment_pdf_last_mip_level: u32,
    local_light_pdf_last_mip_level: u32,
    restir_gi_enable_temporal_resampling: u32,
    restir_gi_vary_age_threshold: u32,
    pad1: u32,
    pad2: u32,
}

const _: () = assert!(std::mem::size_of::<RtxdiBridgeConstants>() == 1936);

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PolymorphicLightInfoFull {
    base: PolymorphicLightInfo,
    extended: PolymorphicLightInfoEx,
}

const _: () = assert!(std::mem::size_of::<PolymorphicLightInfoFull>() == LIGHT_FULL_STRIDE as usize);

// Exact 1:1 ABI matching `Rtxdi/PT/ReSTIRPTParameters.h` + `RestirPtConstants` (`V2RestirPtBridge.hlsli`, 256 bytes).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiPtBufferIndices {
    initial_output: u32,
    temporal_input: u32,
    temporal_output: u32,
    spatial_input: u32,
    spatial_output: u32,
    final_shading_input: u32,
    pad1: u32,
    pad2: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiPtInitialSamplingParams {
    num_initial_samples: u32,
    max_bounce_depth: u32,
    max_rc_vertex_length: u32,
    pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiPtReconnectionParams {
    min_connection_footprint: f32,
    min_connection_footprint_sigma: f32,
    min_pdf_roughness: f32,
    min_pdf_roughness_sigma: f32,
    roughness_threshold: f32,
    distance_threshold: f32,
    reconnection_mode: u16, // 0 = FixedThreshold, 1 = Footprint (Enhanced)
    pad0: u16,
    pad1: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiPtTemporalParams {
    depth_threshold: f32,
    normal_threshold: f32,
    enable_permutation_sampling: u32,
    max_history_length: u32,
    max_reservoir_age: u32,
    enable_fallback_sampling: u32,
    enable_visibility_before_combine: u32,
    uniform_random_number: u32,
    duplication_based_history_reduction: u32,
    history_reduction_strength: f32,
    pad1: u32,
    pad2: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiPtHybridShiftParams {
    max_bounce_depth: u32,
    max_rc_vertex_length: u32,
    pad1: u32,
    pad2: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiPtSpatialParams {
    num_spatial_samples: u32,
    num_disocclusion_boost_samples: u32,
    max_temporal_history: u32,
    duplication_based_history_reduction: u32,
    sampling_radius: f32,
    normal_threshold: f32,
    depth_threshold: f32,
    pad1: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RtxdiPtParameters {
    reservoir_buffer: RtxdiReservoirBufferParams,
    buffer_indices: RtxdiPtBufferIndices,
    initial_sampling: RtxdiPtInitialSamplingParams,
    reconnection: RtxdiPtReconnectionParams,
    temporal_resampling: RtxdiPtTemporalParams,
    hybrid_shift: RtxdiPtHybridShiftParams,
    boiling_filter: RtxdiBoilingFilterParams,
    spatial_resampling: RtxdiPtSpatialParams,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct RestirPtConstants {
    pt: RtxdiPtParameters,
    camera_pos: [f32; 4],
    prev_camera_pos: [f32; 4],
    prev_prev_camera_pos: [f32; 4],
}

const _: () = assert!(std::mem::size_of::<RestirPtConstants>() == 256);

const CB_SLOT_BYTES: u64 = 2048; // 256B aligned >= 1936B
const PT_CB_SLOT_BYTES: u64 = 256; // 256B aligned == sizeof(RestirPtConstants)
const UPLOAD_RING_STRIDE: u64 = CB_SLOT_BYTES + PT_CB_SLOT_BYTES;

fn create_buf(
    device: &ID3D12Device,
    heap: D3D12_HEAP_TYPE,
    size: u64,
    flags: D3D12_RESOURCE_FLAGS,
    state: D3D12_RESOURCE_STATES,
    name: &str,
) -> Result<ID3D12Resource, String> {
    let hp = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size.max(256),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
        ..Default::default()
    };
    let mut res: Option<ID3D12Resource> = None;
    // SAFETY: `device` is live and descriptors are valid.
    unsafe {
        device
            .CreateCommittedResource(&hp, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut res)
            .map_err(|e| format!("{name}: CreateCommittedResource({size}) failed: {e}"))?;
    }
    let res = res.ok_or_else(|| format!("{name}: CreateCommittedResource returned None"))?;
    super::bridge::set_res_name(&res, || name.into());
    Ok(res)
}

fn create_tex2d(
    device: &ID3D12Device,
    width: u32,
    height: u32,
    mips: u16,
    fmt: DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS,
    state: D3D12_RESOURCE_STATES,
    name: &str,
) -> Result<ID3D12Resource, String> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(width.max(1)),
        Height: height.max(1),
        DepthOrArraySize: 1,
        MipLevels: mips.max(1),
        Format: fmt,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: flags,
        ..Default::default()
    };
    super::bridge::create_tex2d_enhanced_with_layout(device, &desc, state, name)
}

fn uav_barrier(res: &ID3D12Resource) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER {
                // SAFETY: non-owning clone during barrier call.
                pResource: unsafe { std::mem::transmute_copy(res) },
            }),
        },
    }
}

fn transition_sub(
    res: &ID3D12Resource,
    subresource: u32,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: non-owning clone during barrier call.
                pResource: unsafe { std::mem::transmute_copy(res) },
                Subresource: subresource,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

fn transition(
    res: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    transition_sub(res, D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES, before, after)
}

fn create_simple_rs(
    device: &ID3D12Device,
    desc: &D3D12_ROOT_SIGNATURE_DESC,
    label: &str,
) -> Result<ID3D12RootSignature, String> {
    let mut blob = None;
    let mut err = None;
    // SAFETY: `desc` references valid root signature parameters for serialization.
    unsafe {
        D3D12SerializeRootSignature(desc, D3D_ROOT_SIGNATURE_VERSION_1, &mut blob, Some(&mut err))
            .map_err(|e| {
                let msg = err
                    .as_ref()
                    .map(|b| {
                        let ptr = b.GetBufferPointer().cast::<u8>();
                        let len = b.GetBufferSize();
                        String::from_utf8_lossy(std::slice::from_raw_parts(ptr, len)).into_owned()
                    })
                    .unwrap_or_default();
                format!("{label}: D3D12SerializeRootSignature failed: {e} {msg}")
            })?;
    }
    let blob = blob.ok_or_else(|| format!("{label}: empty serialized root signature"))?;
    // SAFETY: `blob` is a valid serialized root signature.
    let bytes = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
    // SAFETY: `device` is live and `bytes` is valid.
    unsafe { device.CreateRootSignature(0, bytes) }
        .map_err(|e| format!("{label}: CreateRootSignature failed: {e}"))
}

fn create_import_lights_rs(device: &ID3D12Device) -> Result<ID3D12RootSignature, String> {
    let srv_range = [D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 4, // t0..t3: lights, lights_ex, remap_c2p, remap_p2c
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    }];
    let uav_range = [D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        NumDescriptors: 3, // u0..u2: light_data, light_map, pdf_mip0
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    }];
    let params = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: 24,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: srv_range.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: uav_range.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        NumStaticSamplers: 0,
        pStaticSamplers: std::ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    create_simple_rs(device, &desc, "rtxpt_v2.rtxdi.import_lights_rs")
}

fn create_pdf_mip_rs(device: &ID3D12Device) -> Result<ID3D12RootSignature, String> {
    let srv_range = [D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1, // t0: src mip
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    }];
    let uav_range = [D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        NumDescriptors: 1, // u0: dst mip
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    }];
    let params = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: 4,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: srv_range.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: uav_range.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        NumStaticSamplers: 0,
        pStaticSamplers: std::ptr::null(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    create_simple_rs(device, &desc, "rtxpt_v2.rtxdi.pdf_mip_rs")
}

fn load_pso(
    device: &ID3D12Device,
    rs: &ID3D12RootSignature,
    dir: &Path,
    name: &str,
) -> Result<ID3D12PipelineState, String> {
    let path = dir.join(format!("{name}.dxil"));
    let dxil = std::fs::read(&path).map_err(|e| format!("failed reading {}: {e}", path.display()))?;
    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        // SAFETY: non-owning root signature pointer valid during PSO creation.
        pRootSignature: unsafe { std::mem::transmute_copy(rs) },
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: dxil.as_ptr().cast(),
            BytecodeLength: dxil.len(),
        },
        NodeMask: 0,
        CachedPSO: D3D12_CACHED_PIPELINE_STATE::default(),
        Flags: D3D12_PIPELINE_STATE_FLAG_NONE,
    };
    // SAFETY: `device` is live and `desc` references valid root signature and DXIL.
    unsafe { device.CreateComputePipelineState(&desc) }
        .map_err(|e| format!("{name}: CreateComputePipelineState failed: {e}"))
}

/// Exact Morton / Z-curve decoder matching `RTXDI_LinearIndexToZCurve` in `RTXDI`.
#[cfg(test)]
fn linear_to_z_curve(idx: u32) -> (u32, u32) {
    let mut x = 0u32;
    let mut y = 0u32;
    for b in 0..16 {
        x |= ((idx >> (2 * b)) & 1) << b;
        y |= ((idx >> (2 * b + 1)) & 1) << b;
    }
    (x, y)
}

/// Exact upstream Hammersley-disk 2D neighbor offset table (`rtxdi::FillNeighborOffsetBuffer`).
fn build_neighbor_offsets() -> Vec<[i8; 2]> {
    let mut out = Vec::with_capacity(NEIGHBOR_OFFSET_COUNT as usize);
    let mut r = 250;
    const PHI2: f64 = 1.0 / 1.324717957244746;
    let mut u = 0.5f64;
    let mut v = 0.5f64;
    while out.len() < NEIGHBOR_OFFSET_COUNT as usize {
        u = (u + PHI2).fract();
        v = (v + PHI2 * PHI2).fract();
        let x = 2.0 * u - 1.0;
        let y = 2.0 * v - 1.0;
        let _ = r;
        r += 1;
        if x * x + y * y <= 1.0 {
            let sx = (x * 127.0).round().clamp(-127.0, 127.0) as i8;
            let sy = (y * 127.0).round().clamp(-127.0, 127.0) as i8;
            out.push([sx, sy]);
        }
    }
    out
}

struct PerResRtxdi {
    size: [u32; 2],
    plane_stride: u32,
    reservoir_block_row_pitch: u32,
    reservoir_array_pitch: u32,
    surface_data: ID3D12Resource,
    secondary_pos_norm: ID3D12Resource,
    secondary_radiance: ID3D12Resource,
    light_reservoirs: ID3D12Resource,
    gi_reservoirs: ID3D12Resource,
    /// Allocated lazily ONLY when `DARNER_RTXPT_V2_RESTIR=pt` (2 slices x 64B, 0 bytes otherwise).
    pt_reservoirs: Option<ID3D12Resource>,
    pt_duplication_map: Option<ID3D12Resource>,
}

impl PerResRtxdi {
    fn new(device: &ID3D12Device, size: [u32; 2], plane_stride: u32, need_pt: bool) -> Result<Self, String> {
        let [w, h] = size;
        let blocks_x = w.div_ceil(16);
        let blocks_y = h.div_ceil(16);
        let block_row_pitch = blocks_x * 256;
        let array_pitch = blocks_x * blocks_y * 256;

        let (pt_reservoirs, pt_duplication_map) = if need_pt {
            (
                Some(create_buf(
                    device,
                    D3D12_HEAP_TYPE_DEFAULT,
                    u64::from(array_pitch) * 2 * u64::from(PT_RESERVOIR_STRIDE),
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    "rtxpt_v2.rtxdi.pt_reservoirs",
                )?),
                Some(create_tex2d(
                    device, w, h, 1, DXGI_FORMAT_R16_UINT,
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    "rtxpt_v2.rtxdi.pt_duplication_map",
                )?),
            )
        } else {
            (None, None)
        };

        Ok(Self {
            size,
            plane_stride,
            reservoir_block_row_pitch: block_row_pitch,
            reservoir_array_pitch: array_pitch,
            surface_data: create_buf(
                device,
                D3D12_HEAP_TYPE_DEFAULT,
                u64::from(plane_stride) * 2 * u64::from(SURFACE_DATA_STRIDE),
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                "rtxpt_v2.rtxdi.surface_data",
            )?,
            secondary_pos_norm: create_tex2d(
                device, w, h, 1, DXGI_FORMAT_R32G32B32A32_FLOAT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                "rtxpt_v2.rtxdi.secondary_pos_norm",
            )?,
            secondary_radiance: create_tex2d(
                device, w, h, 1, DXGI_FORMAT_R16G16B16A16_FLOAT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                "rtxpt_v2.rtxdi.secondary_radiance",
            )?,
            light_reservoirs: create_buf(
                device,
                D3D12_HEAP_TYPE_DEFAULT,
                u64::from(array_pitch) * 3 * u64::from(DI_RESERVOIR_STRIDE),
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                "rtxpt_v2.rtxdi.light_reservoirs",
            )?,
            gi_reservoirs: create_buf(
                device,
                D3D12_HEAP_TYPE_DEFAULT,
                u64::from(array_pitch) * 2 * u64::from(GI_RESERVOIR_STRIDE),
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                "rtxpt_v2.rtxdi.gi_reservoirs",
            )?,
            pt_reservoirs,
            pt_duplication_map,
        })
    }
}

pub(crate) struct RtxdiPass {
    rs: ID3D12RootSignature,
    import_rs: ID3D12RootSignature,
    pdf_mip_rs: ID3D12RootSignature,
    pso_import_gpu_lights: ID3D12PipelineState,
    pso_pdf_mip: ID3D12PipelineState,
    pso_presample_lights: ID3D12PipelineState,
    pso_presample_env: ID3D12PipelineState,
    pso_di_initial: ID3D12PipelineState,
    pso_di_temporal: ID3D12PipelineState,
    pso_di_spatial: ID3D12PipelineState,
    pso_di_final: ID3D12PipelineState,
    pso_gi_temporal: ID3D12PipelineState,
    pso_gi_spatial: ID3D12PipelineState,
    pso_gi_final: ID3D12PipelineState,
    pso_fused_digi_final: ID3D12PipelineState,
    pso_pt_initial: ID3D12PipelineState,
    pso_pt_duplication: ID3D12PipelineState,
    pso_pt_temporal: ID3D12PipelineState,
    pso_pt_spatial: ID3D12PipelineState,
    pso_pt_final: ID3D12PipelineState,

    light_data_buf: ID3D12Resource,
    neighbor_offsets_buf: ID3D12Resource,
    light_index_mapping_buf: ID3D12Resource,
    local_light_pdf_tex: ID3D12Resource,
    ris_buf: ID3D12Resource,
    ris_light_data_buf: ID3D12Resource,

    upload_ring: ID3D12Resource,
    upload_ptr: *mut u8,
    upload_gpu: u64,

    import_heap_ptr: usize,
    import_heap_base: u32,
    per_res: Option<PerResRtxdi>,
    per_res_gen: u64,
    prev_local_count: u32,
    prev_has_sun: bool,
    prev_has_env: bool,
    has_prev_frame: bool,
    last_cb_gpu: u64,
    last_pt_cb_gpu: u64,
    last_local_count: u32,
    last_env_present: bool,
}

// SAFETY: Owned behind `execute.rs`'s `ENGINE` mutex; D3D12 objects are free-threaded.
unsafe impl Send for RtxdiPass {}

impl RtxdiPass {
    /// Hot-reloads all 17 RTXDI / ReSTIR PT compute PSOs from disk while keeping old PSOs alive on `list`.
    pub(crate) fn reload_pipelines(
        &mut self,
        device: &ID3D12Device,
        shader_dir: &Path,
        list: &HostList,
    ) -> Result<(), String> {
        #[allow(dead_code)]
        struct HeldPsos([ID3D12PipelineState; 17]);
        // SAFETY: D3D12 COM objects are only dropped once `list` retires on the GPU.
        unsafe impl Send for HeldPsos {}
        // SAFETY: `HeldPsos` is never shared across threads after move into `list.hold`.
        unsafe impl Sync for HeldPsos {}

        let rs = &self.rs;
        let fresh = [
            load_pso(device, &self.import_rs, shader_dir, "rtxdi_import_gpu_lights")?,
            load_pso(device, &self.pdf_mip_rs, shader_dir, "rtxdi_pdf_mip")?,
            load_pso(device, rs, shader_dir, "rtxdi_presample_lights")?,
            load_pso(device, rs, shader_dir, "rtxdi_presample_env")?,
            load_pso(device, rs, shader_dir, "rtxdi_di_initial")?,
            load_pso(device, rs, shader_dir, "rtxdi_di_temporal")?,
            load_pso(device, rs, shader_dir, "rtxdi_di_spatial")?,
            load_pso(device, rs, shader_dir, "rtxdi_di_final")?,
            load_pso(device, rs, shader_dir, "rtxdi_gi_temporal")?,
            load_pso(device, rs, shader_dir, "rtxdi_gi_spatial")?,
            load_pso(device, rs, shader_dir, "rtxdi_gi_final")?,
            load_pso(device, rs, shader_dir, "rtxdi_fused_digi_final")?,
            load_pso(device, rs, shader_dir, "rtxdi_pt_initial")?,
            load_pso(device, rs, shader_dir, "rtxdi_pt_duplication")?,
            load_pso(device, rs, shader_dir, "rtxdi_pt_temporal")?,
            load_pso(device, rs, shader_dir, "rtxdi_pt_spatial")?,
            load_pso(device, rs, shader_dir, "rtxdi_pt_final")?,
        ];
        let [pi0, pi1, p0, p1, p2, p3, p4, p5, p6, p7, p8, p9, p10, p11, p12, p13, p14] = fresh;
        let old = [
            std::mem::replace(&mut self.pso_import_gpu_lights, pi0),
            std::mem::replace(&mut self.pso_pdf_mip, pi1),
            std::mem::replace(&mut self.pso_presample_lights, p0),
            std::mem::replace(&mut self.pso_presample_env, p1),
            std::mem::replace(&mut self.pso_di_initial, p2),
            std::mem::replace(&mut self.pso_di_temporal, p3),
            std::mem::replace(&mut self.pso_di_spatial, p4),
            std::mem::replace(&mut self.pso_di_final, p5),
            std::mem::replace(&mut self.pso_gi_temporal, p6),
            std::mem::replace(&mut self.pso_gi_spatial, p7),
            std::mem::replace(&mut self.pso_gi_final, p8),
            std::mem::replace(&mut self.pso_fused_digi_final, p9),
            std::mem::replace(&mut self.pso_pt_initial, p10),
            std::mem::replace(&mut self.pso_pt_duplication, p11),
            std::mem::replace(&mut self.pso_pt_temporal, p12),
            std::mem::replace(&mut self.pso_pt_spatial, p13),
            std::mem::replace(&mut self.pso_pt_final, p14),
        ];
        list.hold(Box::new(HeldPsos(old)));
        Ok(())
    }

    pub(crate) fn new(device: &ID3D12Device, shader_dir: &Path) -> Result<Self, String> {
        let rs = root_sig::create_rtxdi_root_signature(device)?;
        let import_rs = create_import_lights_rs(device)?;
        let pdf_mip_rs = create_pdf_mip_rs(device)?;
        // Compile all 17 compute PSOs in parallel (`CreateComputePipelineState` is free-threaded),
        // cutting cold driver DXIL->SASS shader-cache compilation from >30s down to ~4s so lazy
        // live switches to ReSTIR never trip Native Darner's 30-second hang watchdog!
        let specs: [(&ID3D12RootSignature, &str); 17] = [
            (&import_rs, "rtxdi_import_gpu_lights"),
            (&pdf_mip_rs, "rtxdi_pdf_mip"),
            (&rs, "rtxdi_presample_lights"),
            (&rs, "rtxdi_presample_env"),
            (&rs, "rtxdi_di_initial"),
            (&rs, "rtxdi_di_temporal"),
            (&rs, "rtxdi_di_spatial"),
            (&rs, "rtxdi_di_final"),
            (&rs, "rtxdi_gi_temporal"),
            (&rs, "rtxdi_gi_spatial"),
            (&rs, "rtxdi_gi_final"),
            (&rs, "rtxdi_fused_digi_final"),
            (&rs, "rtxdi_pt_initial"),
            (&rs, "rtxdi_pt_duplication"),
            (&rs, "rtxdi_pt_temporal"),
            (&rs, "rtxdi_pt_spatial"),
            (&rs, "rtxdi_pt_final"),
        ];
        let psos: Vec<ID3D12PipelineState> = std::thread::scope(|s| {
            let handles: Vec<_> = specs
                .iter()
                .map(|&(sig, name)| {
                    let dev = device.clone();
                    let sig = sig.clone();
                    s.spawn(move || load_pso(&dev, &sig, shader_dir, name))
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().map_err(|_| "rtxdi PSO compile thread panicked".to_owned())?)
                .collect::<Result<Vec<_>, String>>()
        })?;
        let [
            pso_import_gpu_lights,
            pso_pdf_mip,
            pso_presample_lights,
            pso_presample_env,
            pso_di_initial,
            pso_di_temporal,
            pso_di_spatial,
            pso_di_final,
            pso_gi_temporal,
            pso_gi_spatial,
            pso_gi_final,
            pso_fused_digi_final,
            pso_pt_initial,
            pso_pt_duplication,
            pso_pt_temporal,
            pso_pt_spatial,
            pso_pt_final,
        ]: [ID3D12PipelineState; 17] = psos
            .try_into()
            .map_err(|_| "unexpected RTXDI PSO count".to_owned())?;

        let light_data_buf = create_buf(
            device, D3D12_HEAP_TYPE_DEFAULT,
            u64::from(MAX_RTXDI_LIGHTS) * 2 * u64::from(LIGHT_FULL_STRIDE),
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            "rtxpt_v2.rtxdi.light_data",
        )?;
        // Place neighbor offsets in ReBAR VRAM (`GPU_UPLOAD`) when available (falls back to UPLOAD).
        let (neighbor_offsets_buf, neighbor_ptr) = super::resources::upload_buffer(
            device,
            u64::from(NEIGHBOR_OFFSET_COUNT) * 2,
            "rtxpt_v2.rtxdi.neighbor_offsets",
        )?;
        {
            let offsets = build_neighbor_offsets();
            // SAFETY: persistently mapped buffer sized at least `NEIGHBOR_OFFSET_COUNT * 2`.
            unsafe {
                std::ptr::copy_nonoverlapping(offsets.as_ptr().cast::<u8>(), neighbor_ptr, offsets.len() * 2);
            }
        }
        let light_index_mapping_buf = create_buf(
            device, D3D12_HEAP_TYPE_DEFAULT,
            u64::from(MAX_RTXDI_LIGHTS) * 2 * 4,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            "rtxpt_v2.rtxdi.light_index_map",
        )?;
        let local_light_pdf_tex = create_tex2d(
            device, PDF_TEX_DIM, PDF_TEX_DIM, PDF_TEX_MIPS as u16, DXGI_FORMAT_R32_FLOAT,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            "rtxpt_v2.rtxdi.local_light_pdf",
        )?;
        let ris_buf = create_buf(
            device, D3D12_HEAP_TYPE_DEFAULT,
            u64::from(RIS_TOTAL_ELEMS) * 8,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            "rtxpt_v2.rtxdi.ris_buf",
        )?;
        let ris_light_data_buf = create_buf(
            device, D3D12_HEAP_TYPE_DEFAULT,
            u64::from(RIS_TOTAL_ELEMS) * 2 * 16,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            "rtxpt_v2.rtxdi.ris_light_data",
        )?;

        let (upload_ring, upload_ptr) = super::resources::upload_buffer(
            device,
            UPLOAD_RING_STRIDE * (RING_SLOTS as u64),
            "rtxpt_v2.rtxdi.upload_ring",
        )?;
        // SAFETY: live GPU buffer.
        let upload_gpu = unsafe { upload_ring.GetGPUVirtualAddress() };

        Ok(Self {
            rs,
            import_rs,
            pdf_mip_rs,
            pso_import_gpu_lights,
            pso_pdf_mip,
            pso_presample_lights,
            pso_presample_env,
            pso_di_initial,
            pso_di_temporal,
            pso_di_spatial,
            pso_di_final,
            pso_gi_temporal,
            pso_gi_spatial,
            pso_gi_final,
            pso_fused_digi_final,
            pso_pt_initial,
            pso_pt_duplication,
            pso_pt_temporal,
            pso_pt_spatial,
            pso_pt_final,
            light_data_buf,
            neighbor_offsets_buf,
            light_index_mapping_buf,
            local_light_pdf_tex,
            ris_buf,
            ris_light_data_buf,
            upload_ring,
            upload_ptr: upload_ptr.cast(),
            upload_gpu,
            import_heap_ptr: 0,
            import_heap_base: 0,
            per_res: None,
            per_res_gen: 0,
            prev_local_count: 0,
            prev_has_sun: false,
            prev_has_env: false,
            has_prev_frame: false,
            last_cb_gpu: 0,
            last_pt_cb_gpu: 0,
            last_local_count: 0,
            last_env_present: false,
        })
    }

    fn ensure_import_heap_slice(
        &mut self,
        device: &ID3D12Device,
        view_heap: &HostHeap,
        view_heap_ptr: usize,
        baker: &LightsBaker,
    ) -> bool {
        if self.import_heap_ptr == view_heap_ptr {
            return true;
        }
        let Some(base) = view_heap.dynamic(IMPORT_HEAP_CAPACITY) else {
            return false;
        };
        if self.import_heap_ptr != 0 {
            view_heap.release(self.import_heap_base, IMPORT_HEAP_CAPACITY);
        }
        self.import_heap_ptr = view_heap_ptr;
        self.import_heap_base = base;

        let cpu = |off: u32| view_heap.cpu(base + off);
        let s_l = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: 0,
                    NumElements: MAX_BAKER_LIGHTS,
                    StructureByteStride: std::mem::size_of::<PolymorphicLightInfo>() as u32,
                    ..Default::default()
                },
            },
        };
        let s_lx = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: 0,
                    NumElements: MAX_BAKER_LIGHTS,
                    StructureByteStride: std::mem::size_of::<PolymorphicLightInfoEx>() as u32,
                    ..Default::default()
                },
            },
        };
        let s_remap = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_UINT,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: 0,
                    NumElements: MAX_BAKER_LIGHTS + 1,
                    ..Default::default()
                },
            },
        };
        let u_ldata = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: 0,
                    NumElements: MAX_RTXDI_LIGHTS * 2,
                    StructureByteStride: LIGHT_FULL_STRIDE,
                    ..Default::default()
                },
            },
        };
        let u_lmap = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_UINT,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    FirstElement: 0,
                    NumElements: MAX_RTXDI_LIGHTS * 2,
                    ..Default::default()
                },
            },
        };
        let u_pdf0 = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32_FLOAT,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
            },
        };
        // SAFETY: all resources are persistent for process lifetime and descriptor slots are valid.
        unsafe {
            device.CreateShaderResourceView(&baker.lights_buf, Some(&s_l), cpu(IMPORT_SLOT_SRVS + 0));
            device.CreateShaderResourceView(&baker.lights_ex_buf, Some(&s_lx), cpu(IMPORT_SLOT_SRVS + 1));
            device.CreateShaderResourceView(&baker.remap_c2p, Some(&s_remap), cpu(IMPORT_SLOT_SRVS + 2));
            device.CreateShaderResourceView(&baker.remap_p2c, Some(&s_remap), cpu(IMPORT_SLOT_SRVS + 3));

            device.CreateUnorderedAccessView(&self.light_data_buf, None::<&ID3D12Resource>, Some(&u_ldata), cpu(IMPORT_SLOT_UAVS + 0));
            device.CreateUnorderedAccessView(&self.light_index_mapping_buf, None::<&ID3D12Resource>, Some(&u_lmap), cpu(IMPORT_SLOT_UAVS + 1));
            device.CreateUnorderedAccessView(&self.local_light_pdf_tex, None::<&ID3D12Resource>, Some(&u_pdf0), cpu(IMPORT_SLOT_UAVS + 2));

            for mip in 1..PDF_TEX_MIPS {
                let mslot = IMPORT_SLOT_MIPS + (mip - 1) * 2;
                let s_mip = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_FLOAT,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: mip - 1, MipLevels: 1, ..Default::default() },
                    },
                };
                let u_mip = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_FLOAT,
                    ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_UAV { MipSlice: mip, PlaneSlice: 0 },
                    },
                };
                device.CreateShaderResourceView(&self.local_light_pdf_tex, Some(&s_mip), cpu(mslot + 0));
                device.CreateUnorderedAccessView(&self.local_light_pdf_tex, None::<&ID3D12Resource>, Some(&u_mip), cpu(mslot + 1));
            }
        }
        true
    }

    pub(crate) fn ensure_per_res(
        &mut self,
        device: &ID3D12Device,
        size: [u32; 2],
        plane_stride: u32,
        need_pt: bool,
    ) -> Result<(), String> {
        if let Some(ref mut p) = self.per_res
            && p.size == size
            && p.plane_stride == plane_stride
        {
            if need_pt && p.pt_reservoirs.is_none() {
                let [w, h] = size;
                p.pt_reservoirs = Some(create_buf(
                    device,
                    D3D12_HEAP_TYPE_DEFAULT,
                    u64::from(p.reservoir_array_pitch) * 2 * u64::from(PT_RESERVOIR_STRIDE),
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    "rtxpt_v2.rtxdi.pt_reservoirs",
                )?);
                p.pt_duplication_map = Some(create_tex2d(
                    device,
                    w,
                    h,
                    1,
                    DXGI_FORMAT_R16_UINT,
                    D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    "rtxpt_v2.rtxdi.pt_duplication_map",
                )?);
                self.per_res_gen = self.per_res_gen.wrapping_add(1).max(1);
            }
            return Ok(());
        }
        self.per_res = Some(PerResRtxdi::new(device, size, plane_stride, need_pt)?);
        self.per_res_gen = self.per_res_gen.wrapping_add(1).max(1);
        Ok(())
    }

    pub(crate) fn per_res_gen(&self) -> u64 {
        self.per_res_gen
    }

    pub(crate) fn surface_data(&self) -> Option<(&ID3D12Resource, u32)> {
        self.per_res.as_ref().map(|p| (&p.surface_data, p.plane_stride * 2))
    }
    pub(crate) fn secondary_pos_norm(&self) -> Option<&ID3D12Resource> {
        self.per_res.as_ref().map(|p| &p.secondary_pos_norm)
    }
    pub(crate) fn secondary_radiance(&self) -> Option<&ID3D12Resource> {
        self.per_res.as_ref().map(|p| &p.secondary_radiance)
    }

    /// Writes the 10 RTXDI dynamic descriptors (`t21..t26` at `base_slot + OFF_RTXDI_SRVS`,
    /// `u13..u16` at `base_slot + OFF_RTXDI_UAVS`) into GTA VI's live shader-visible `HostHeap`.
    pub(crate) fn write_descriptors(&self, device: &ID3D12Device, view_heap: &HostHeap, base_slot: u32) {
        let Some(ref pr) = self.per_res else { return };
        let cpu = |off: u32| view_heap.cpu(base_slot + off);

        // t21: t_LightDataBuffer (StructuredBuffer<PolymorphicLightInfoFull>)
        let s_lights = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: 0,
                    NumElements: MAX_RTXDI_LIGHTS * 2,
                    StructureByteStride: LIGHT_FULL_STRIDE,
                    ..Default::default()
                },
            },
        };
        // t22: t_NeighborOffsets (Buffer<float2> from R8G8_SNORM)
        let s_nbr = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R8G8_SNORM,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: 0,
                    NumElements: NEIGHBOR_OFFSET_COUNT,
                    ..Default::default()
                },
            },
        };
        // t23: t_LightIndexMappingBuffer (Buffer<uint>)
        let s_map = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_UINT,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV {
                    FirstElement: 0,
                    NumElements: MAX_RTXDI_LIGHTS * 2,
                    ..Default::default()
                },
            },
        };
        // t24: unused null SRV; t26: null GeometryInstanceToLight SRV
        let s_null = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_UINT,
            ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_SRV { NumElements: 1, ..Default::default() },
            },
        };
        // t25: t_LocalLightPdfTexture (6-mip R32_FLOAT)
        let s_pdf = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: DXGI_FORMAT_R32_FLOAT,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: 0, MipLevels: PDF_TEX_MIPS, ..Default::default() },
            },
        };

        // u13: u_LightReservoirs, u14: u_GIReservoirs, u15: u_RisBuffer, u16: u_RisLightDataBuffer
        let u_di = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    NumElements: pr.reservoir_array_pitch * 3,
                    StructureByteStride: DI_RESERVOIR_STRIDE,
                    ..Default::default()
                },
            },
        };
        let u_gi = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    NumElements: pr.reservoir_array_pitch * 2,
                    StructureByteStride: GI_RESERVOIR_STRIDE,
                    ..Default::default()
                },
            },
        };
        let u_ris = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32G32_UINT,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV { NumElements: RIS_TOTAL_ELEMS, ..Default::default() },
            },
        };
        let u_ris_l = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R32G32B32A32_UINT,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV { NumElements: RIS_TOTAL_ELEMS * 2, ..Default::default() },
            },
        };

        // u17: u_PTReservoirs (64B struct UAV when Pt active, null otherwise)
        // u18: u_PTDuplicationMap (R16_UINT UAV when Pt active, null otherwise)
        let u_pt = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_UNKNOWN,
            ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Buffer: D3D12_BUFFER_UAV {
                    NumElements: pr.reservoir_array_pitch * 2,
                    StructureByteStride: PT_RESERVOIR_STRIDE,
                    ..Default::default()
                },
            },
        };
        let u_dup = D3D12_UNORDERED_ACCESS_VIEW_DESC {
            Format: DXGI_FORMAT_R16_UINT,
            ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
            Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
            },
        };

        // SAFETY: all resources are live and descriptor slots belong to this frame's dynamic slice.
        unsafe {
            device.CreateShaderResourceView(&self.light_data_buf, Some(&s_lights), cpu(OFF_RTXDI_SRVS));
            device.CreateShaderResourceView(&self.neighbor_offsets_buf, Some(&s_nbr), cpu(OFF_RTXDI_SRVS + 1));
            device.CreateShaderResourceView(&self.light_index_mapping_buf, Some(&s_map), cpu(OFF_RTXDI_SRVS + 2));
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&s_null), cpu(OFF_RTXDI_SRVS + 3));
            device.CreateShaderResourceView(&self.local_light_pdf_tex, Some(&s_pdf), cpu(OFF_RTXDI_SRVS + 4));
            device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&s_null), cpu(OFF_RTXDI_SRVS + 5));

            device.CreateUnorderedAccessView(&pr.light_reservoirs, None::<&ID3D12Resource>, Some(&u_di), cpu(OFF_RTXDI_UAVS));
            device.CreateUnorderedAccessView(&pr.gi_reservoirs, None::<&ID3D12Resource>, Some(&u_gi), cpu(OFF_RTXDI_UAVS + 1));
            device.CreateUnorderedAccessView(&self.ris_buf, None::<&ID3D12Resource>, Some(&u_ris), cpu(OFF_RTXDI_UAVS + 2));
            device.CreateUnorderedAccessView(&self.ris_light_data_buf, None::<&ID3D12Resource>, Some(&u_ris_l), cpu(OFF_RTXDI_UAVS + 3));
            device.CreateUnorderedAccessView(pr.pt_reservoirs.as_ref(), None::<&ID3D12Resource>, Some(&u_pt), cpu(OFF_RTXDI_UAVS + 4));
            device.CreateUnorderedAccessView(pr.pt_duplication_map.as_ref(), None::<&ID3D12Resource>, Some(&u_dup), cpu(OFF_RTXDI_UAVS + 5));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn bind_rtxdi(
        &self,
        list: &HostList,
        view_heap: &HostHeap,
        base_slot: u32,
        sample_cb_gpu: u64,
        rt_mini: &[u32; 16],
    ) {
        // SAFETY: open command list with `view_heap` already bound; root signatures stay alive through execution.
        unsafe {
            list.raw().SetComputeRootSignature(&self.rs);
            list.raw().SetComputeRootConstantBufferView(0, sample_cb_gpu);
            list.raw().SetComputeRoot32BitConstants(1, 16, rt_mini.as_ptr().cast(), 0);
            list.raw().SetComputeRootConstantBufferView(2, self.last_cb_gpu);
            list.raw().SetComputeRootDescriptorTable(3, view_heap.gpu_handle(base_slot + OFF_SRV));
            list.raw().SetComputeRootDescriptorTable(4, view_heap.gpu_handle(base_slot + OFF_RTXDI_SRVS));
            list.raw().SetComputeRootDescriptorTable(5, view_heap.gpu_handle(base_slot + OFF_SRV + 28));
            list.raw().SetComputeRootDescriptorTable(6, view_heap.gpu_handle(base_slot + OFF_UAV_OUT));
            list.raw().SetComputeRootDescriptorTable(7, view_heap.gpu_handle(base_slot + OFF_RTXDI_UAVS));
            list.raw().SetComputeRootDescriptorTable(8, view_heap.gpu_handle(base_slot + OFF_UAV_LIGHT_FB));
            list.raw().SetComputeRootDescriptorTable(9, view_heap.gpu_handle(base_slot + OFF_UAV_LAYERS));
            list.raw().SetComputeRootDescriptorTable(10, view_heap.gpu_handle(base_slot + OFF_UAV_DEBUG));
            list.raw().SetComputeRootDescriptorTable(11, view_heap.gpu_handle(base_slot + OFF_UAV_PROBE));
            list.raw().SetComputeRootDescriptorTable(12, view_heap.gpu_handle(base_slot + OFF_UAV_RR_GUIDES));
            list.raw().SetComputeRootDescriptorTable(13, view_heap.gpu_handle(base_slot + OFF_UAV_DEBUG_OUT));
            list.raw().SetComputeRootConstantBufferView(14, self.last_pt_cb_gpu);
            list.raw().SetComputeRootDescriptorTable(15, view_heap.gpu_handle(base_slot + OFF_SRV + 21));
            list.raw().SetComputeRootDescriptorTable(16, view_heap.gpu_handle(base_slot + OFF_MAT_TABLES));
        }
    }

    /// Imports current-frame GPU local + LOD lights directly from `LightsBaker` (`lights_buf`,
    /// `lights_ex_buf`, `remap_c2p`, `remap_p2c`), builds the 64x64 7-mip Morton Z-curve PDF
    /// pyramid on GPU (zero CPU readbacks!), uploads `RtxdiBridgeConstants` + `RestirPtConstants`,
    /// and dispatches `PresampleLights` + `PresampleEnvironmentMap`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_frame(
        &mut self,
        list: &HostList,
        device: &ID3D12Device,
        view_heap: &HostHeap,
        view_heap_ptr: usize,
        base_slot: u32,
        sample_cb_gpu: u64,
        rt_mini: &[u32; 16],
        render_size: [u32; 2],
        frame_idx: u32,
        env_present: bool,
        env_mips: u32,
        restir_mode: RestirMode,
        baker: &LightsBaker,
        baker_local_and_lod_count: u32,
        infinite_sun: Option<(PolymorphicLightInfo, PolymorphicLightInfoEx)>,
        delta_cam: [f32; 3],
        prev_delta_cam: [f32; 3],
        reset_history: bool,
    ) {
        if self.per_res.is_none() {
            return;
        }
        if !self.ensure_import_heap_slice(device, view_heap, view_heap_ptr, baker) {
            return;
        }
        let Some(ref pr) = self.per_res else { return };
        let has_prev_history = self.has_prev_frame && !reset_history;
        let ring = (frame_idx as usize) % RING_SLOTS;
        let ring_base = (ring as u64) * UPLOAD_RING_STRIDE;

        let cur_offset = if frame_idx.is_multiple_of(2) { 0u32 } else { MAX_RTXDI_LIGHTS };
        let prev_offset = MAX_RTXDI_LIGHTS - cur_offset;
        let inf_count = u32::from(infinite_sun.is_some());
        let max_local = MAX_RTXDI_LIGHTS - 1 - inf_count; // reserve slots for infinite sun + kEnvironment
        let local_count = baker_local_and_lod_count.min(max_local);
        let inf_first_idx = cur_offset + local_count;
        let env_light_idx = inf_first_idx + inf_count;

        // Exact upstream reservoir ping-pong indices (`ReSTIRDI.cpp` / `ReSTIRGI.cpp`).
        let di_prev = frame_idx % 2;
        let di_cur = 1 - di_prev;
        let gi_prev = frame_idx % 2;
        let gi_cur = 1 - gi_prev;
        let res_buf_params = RtxdiReservoirBufferParams {
            reservoir_block_row_pitch: pr.reservoir_block_row_pitch,
            reservoir_array_pitch: pr.reservoir_array_pitch,
            pad1: 0,
            pad2: 0,
        };

        let bridge_cb = RtxdiBridgeConstants {
            runtime_params: RtxdiRuntimeParams {
                neighbor_offset_mask: NEIGHBOR_OFFSET_COUNT - 1,
                active_checkerboard_field: 0,
                frame_index: frame_idx,
                pad2: 0,
            },
            light_buffer_params: RtxdiLightBufferParams {
                local_light_buffer_region: RtxdiLightBufferRegion {
                    first_light_index: cur_offset,
                    num_lights: local_count,
                    pad1: 0,
                    pad2: 0,
                },
                infinite_light_buffer_region: RtxdiLightBufferRegion {
                    first_light_index: inf_first_idx,
                    num_lights: inf_count,
                    pad1: 0,
                    pad2: 0,
                },
                environment_light_params: RtxdiEnvLightBufferParams {
                    light_present: u32::from(env_present),
                    light_index: env_light_idx,
                    pad1: 0,
                    pad2: 0,
                },
            },
            local_lights_ris: RtxdiRisSegmentParams {
                buffer_offset: 0,
                tile_size: RIS_TILE_SIZE,
                tile_count: RIS_TILE_COUNT,
                pad1: 0,
            },
            env_light_ris: RtxdiRisSegmentParams {
                buffer_offset: RIS_SEGMENT_ELEMS,
                tile_size: RIS_TILE_SIZE,
                tile_count: RIS_TILE_COUNT,
                pad1: 0,
            },
            restir_di: RtxdiDiParameters {
                reservoir_buffer_params: res_buf_params,
                buffer_indices: RtxdiDiBufferIndices {
                    initial_sampling_output: 2,
                    temporal_input: di_prev,
                    temporal_output: 2,
                    spatial_input: 2,
                    spatial_output: di_cur,
                    shading_input: di_cur,
                    pad1: 0,
                    pad2: 0,
                },
                initial_sampling_params: RtxdiDiInitialSamplingParams {
                    num_local_light_samples: if local_count > 0 { 32 } else { 0 },
                    num_infinite_light_samples: if inf_count > 0 { 1 } else { 0 },
                    num_environment_samples: if env_present { 2 } else { 0 },
                    num_brdf_samples: 0,
                    brdf_cutoff: 0.0001,
                    brdf_ray_min_t: 0.001,
                    local_light_sampling_mode: 1, // Power_RIS
                    enable_initial_visibility: 1,
                    environment_map_importance_sampling: u32::from(env_present),
                    pad1: 0,
                    pad2: 0,
                    pad3: 0,
                },
                temporal_resampling_params: RtxdiDiTemporalParams {
                    max_history_length: 20,
                    bias_correction_mode: 1, // Basic
                    depth_threshold: 0.1,
                    normal_threshold: 0.5,
                    enable_visibility_shortcut: 1,
                    enable_permutation_sampling: 0,
                    uniform_random_number: frame_idx.wrapping_mul(1_664_525).wrapping_add(1_013_904_223),
                    permutation_sampling_threshold: 0.9,
                },
                boiling_filter_params: RtxdiBoilingFilterParams {
                    enable_boiling_filter: 0,
                    boiling_filter_strength: 0.2,
                    pad1: 0,
                    pad2: 0,
                },
                spatial_resampling_params: RtxdiDiSpatialParams {
                    num_samples: 1,
                    num_disocclusion_boost_samples: 8,
                    sampling_radius: 32.0,
                    bias_correction_mode: 2, // Pairwise
                    depth_threshold: 0.1,
                    normal_threshold: 0.5,
                    target_history_length: 20,
                    enable_material_similarity_test: 1,
                    discount_naive_samples: 0,
                    pad1: 0,
                    pad2: 0,
                    pad3: 0,
                },
                spatio_temporal_resampling_params: RtxdiDiSpatioTemporalParams::default(),
                shading_params: RtxdiShadingParams {
                    enable_final_visibility: 1,
                    reuse_final_visibility: 0,
                    final_visibility_max_age: 4,
                    final_visibility_max_distance: 16.0,
                    enable_denoiser_input_packing: 0,
                    pad1: 0,
                    pad2: 0,
                    pad3: 0,
                },
            },
            regir: RegirParameters::default(),
            restir_gi: RtxdiGiParameters {
                reservoir_buffer_params: res_buf_params,
                buffer_indices: RtxdiGiBufferIndices {
                    secondary_surface_restir_di_output: 0,
                    temporal_input: gi_prev,
                    temporal_output: gi_cur,
                    spatial_input: gi_cur,
                    spatial_output: gi_prev,
                    final_shading_input: gi_prev,
                    pad1: 0,
                    pad2: 0,
                },
                temporal_resampling_params: RtxdiGiTemporalParams {
                    depth_threshold: 0.1,
                    normal_threshold: 0.6,
                    max_history_length: 20,
                    enable_fallback_sampling: 1,
                    bias_correction_mode: 1, // Basic
                    max_reservoir_age: 30,
                    enable_permutation_sampling: 1,
                    uniform_random_number: frame_idx.wrapping_mul(2_269_547).wrapping_add(1),
                },
                boiling_filter_params: RtxdiBoilingFilterParams {
                    enable_boiling_filter: 0,
                    boiling_filter_strength: 0.2,
                    pad1: 0,
                    pad2: 0,
                },
                spatial_resampling_params: RtxdiGiSpatialParams {
                    depth_threshold: 0.1,
                    normal_threshold: 0.6,
                    num_samples: 2,
                    sampling_radius: 24.0,
                    bias_correction_mode: 1, // Basic
                    pad1: 0,
                    pad2: 0,
                    pad3: 0,
                },
                spatio_temporal_raw: [0; 12],
                final_shading_params: RtxdiGiFinalShadingParams {
                    enable_final_visibility: 1,
                    enable_final_mis: 1,
                    pad1: 0,
                    pad2: 0,
                },
            },
            regir_indirect: [0; 4],
            frame_index: frame_idx,
            environment_map_importance_sampling: u32::from(env_present),
            max_lights: MAX_RTXDI_LIGHTS,
            ray_epsilon: 0.001,
            pad3: [0, 0],
            local_light_pdf_texture_size: [PDF_TEX_DIM, PDF_TEX_DIM],
            frame_dim: render_size,
            environment_pdf_last_mip_level: env_mips.saturating_sub(1),
            local_light_pdf_last_mip_level: PDF_TEX_MIPS - 1,
            restir_gi_enable_temporal_resampling: u32::from(!reset_history),
            restir_gi_vary_age_threshold: 1,
            pad1: 0,
            pad2: 0,
        };

        let pt_prev = frame_idx % 2;
        let pt_cur = 1 - pt_prev;
        let pt_cb = RestirPtConstants {
            pt: RtxdiPtParameters {
                reservoir_buffer: res_buf_params,
                buffer_indices: RtxdiPtBufferIndices {
                    initial_output: pt_cur,
                    temporal_input: pt_prev,
                    temporal_output: pt_cur,
                    spatial_input: pt_cur,
                    spatial_output: pt_prev,
                    final_shading_input: pt_prev,
                    pad1: 0,
                    pad2: 0,
                },
                initial_sampling: RtxdiPtInitialSamplingParams {
                    num_initial_samples: 1,
                    max_bounce_depth: 5,
                    max_rc_vertex_length: 5,
                    pad: 0,
                },
                reconnection: RtxdiPtReconnectionParams {
                    min_connection_footprint: 0.02,
                    min_connection_footprint_sigma: 0.2,
                    min_pdf_roughness: 0.1,
                    min_pdf_roughness_sigma: 0.01,
                    roughness_threshold: 0.1,
                    distance_threshold: 0.0,
                    reconnection_mode: 1, // RTXDI_RESTIRPT_RECONNECTION_MODE_FOOTPRINT (Enhanced)
                    pad0: 0,
                    pad1: 0,
                },
                temporal_resampling: RtxdiPtTemporalParams {
                    depth_threshold: 0.1,
                    normal_threshold: 0.6,
                    enable_permutation_sampling: 0,
                    max_history_length: 8,
                    max_reservoir_age: 30,
                    enable_fallback_sampling: 1,
                    enable_visibility_before_combine: 1,
                    uniform_random_number: frame_idx.wrapping_mul(2_269_547).wrapping_add(1),
                    duplication_based_history_reduction: 1,
                    history_reduction_strength: 0.8,
                    pad1: 0,
                    pad2: 0,
                },
                hybrid_shift: RtxdiPtHybridShiftParams {
                    max_bounce_depth: 5,
                    max_rc_vertex_length: 5,
                    pad1: 0,
                    pad2: 0,
                },
                boiling_filter: RtxdiBoilingFilterParams {
                    enable_boiling_filter: 0,
                    boiling_filter_strength: 0.2,
                    pad1: 0,
                    pad2: 0,
                },
                spatial_resampling: RtxdiPtSpatialParams {
                    num_spatial_samples: 1,
                    num_disocclusion_boost_samples: 4,
                    max_temporal_history: 8,
                    duplication_based_history_reduction: 1,
                    sampling_radius: 32.0,
                    normal_threshold: 0.6,
                    depth_threshold: 0.1,
                    pad1: 0,
                },
            },
            camera_pos: [0.0, 0.0, 0.0, 0.0],
            prev_camera_pos: [-delta_cam[0], -delta_cam[1], -delta_cam[2], 1.0],
            prev_prev_camera_pos: [
                -(delta_cam[0] + prev_delta_cam[0]),
                -(delta_cam[1] + prev_delta_cam[1]),
                -(delta_cam[2] + prev_delta_cam[2]),
                0.0,
            ],
        };

        let off_cb = ring_base;
        let off_pt_cb = off_cb + CB_SLOT_BYTES;
        // SAFETY: `upload_ptr` is mapped for `RING_SLOTS * UPLOAD_RING_STRIDE`.
        unsafe {
            std::ptr::copy_nonoverlapping(
                (&raw const bridge_cb).cast::<u8>(),
                self.upload_ptr.add(off_cb as usize),
                std::mem::size_of::<RtxdiBridgeConstants>(),
            );
            std::ptr::copy_nonoverlapping(
                (&raw const pt_cb).cast::<u8>(),
                self.upload_ptr.add(off_pt_cb as usize),
                std::mem::size_of::<RestirPtConstants>(),
            );
        }
        self.last_cb_gpu = self.upload_gpu + off_cb;
        self.last_pt_cb_gpu = self.upload_gpu + off_pt_cb;
        self.last_local_count = local_count;
        self.last_env_present = env_present;

        let (sun_base, sun_ex) = infinite_sun.unwrap_or_default();
        let import_flags = u32::from(infinite_sun.is_some())
            | (u32::from(env_present) << 1)
            | (u32::from(has_prev_history) << 2)
            | (u32::from(self.prev_has_sun) << 3)
            | (u32::from(self.prev_has_env) << 4);
        let import_consts: [u32; 24] = [
            GPU_LOCAL_LIGHT_OFFSET,
            local_count,
            self.prev_local_count,
            cur_offset,
            prev_offset,
            import_flags,
            MAX_RTXDI_LIGHTS,
            PDF_TEX_DIM,
            sun_base.center[0].to_bits(),
            sun_base.center[1].to_bits(),
            sun_base.center[2].to_bits(),
            sun_base.color_type_and_flags,
            sun_base.direction1,
            sun_base.direction2,
            sun_base.scalars,
            sun_base.log_radiance,
            sun_ex.ies_profile_index,
            sun_ex.primary_axis,
            sun_ex.cos_cone_angle_and_softness,
            sun_ex.cluster_index_and_count,
            0,
            0,
            0,
            0,
        ];
        self.prev_local_count = local_count;
        self.prev_has_sun = infinite_sun.is_some();
        self.prev_has_env = env_present;
        self.has_prev_frame = true;

        // 100% GPU-native import from `LightsBaker` (`lights_buf`, `lights_ex_buf`, `remap_c2p`,
        // `remap_p2c`) into RTXDI buffers + 7-mip Morton Z-curve PDF pyramid (zero CPU readbacks!).
        super::bridge::cardzone_own(list, "layer: RTXPT v2 RTXDI GpuImport");
        let imp_base = self.import_heap_base;
        // SAFETY: open command list with `view_heap` already bound; all resources live and kept on `list`.
        unsafe {
            super::bridge::emit_enhanced_from_legacy(list, &[
                transition(&baker.remap_c2p, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                transition(&baker.remap_p2c, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                transition(&self.light_data_buf, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&self.light_index_mapping_buf, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&self.local_light_pdf_tex, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ]);

            list.raw().SetComputeRootSignature(&self.import_rs);
            list.raw().SetPipelineState(&self.pso_import_gpu_lights);
            list.raw().SetComputeRoot32BitConstants(0, 24, import_consts.as_ptr().cast(), 0);
            list.raw().SetComputeRootDescriptorTable(1, view_heap.gpu_handle(imp_base + IMPORT_SLOT_SRVS));
            list.raw().SetComputeRootDescriptorTable(2, view_heap.gpu_handle(imp_base + IMPORT_SLOT_UAVS));
            list.raw().Dispatch(MAX_RTXDI_LIGHTS.div_ceil(64), 1, 1);

            super::bridge::emit_enhanced_from_legacy(list, &[
                transition(&baker.remap_c2p, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&baker.remap_p2c, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&self.light_data_buf, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                transition(&self.light_index_mapping_buf, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                transition_sub(&self.local_light_pdf_tex, 0, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            ]);

            list.raw().SetComputeRootSignature(&self.pdf_mip_rs);
            list.raw().SetPipelineState(&self.pso_pdf_mip);
            for mip in 1..PDF_TEX_MIPS {
                let dst_dim = (PDF_TEX_DIM >> mip).max(1);
                let mip_consts: [u32; 4] = [dst_dim, 0, 0, 0];
                let mslot = imp_base + IMPORT_SLOT_MIPS + (mip - 1) * 2;
                list.raw().SetComputeRoot32BitConstants(0, 4, mip_consts.as_ptr().cast(), 0);
                list.raw().SetComputeRootDescriptorTable(1, view_heap.gpu_handle(mslot + 0));
                list.raw().SetComputeRootDescriptorTable(2, view_heap.gpu_handle(mslot + 1));
                list.raw().Dispatch(dst_dim.div_ceil(8), dst_dim.div_ceil(8), 1);
                super::bridge::emit_enhanced_from_legacy(list, &[transition_sub(
                    &self.local_light_pdf_tex,
                    mip,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )]);
            }

            if restir_mode.use_di() {
                self.bind_rtxdi(list, view_heap, base_slot, sample_cb_gpu, rt_mini);
                // `PresampleLights` writes `ris_buf[0..RIS_SEGMENT_ELEMS]` + `ris_light_data_buf`,
                // while `PresampleEnv` writes disjoint `ris_buf[RIS_SEGMENT_ELEMS..]`: dispatch
                // both back-to-back and coalesce into a single UAV barrier!
                if local_count > 0 {
                    super::bridge::cardzone_own(list, "layer: RTXPT v2 RTXDI PresampleLights");
                    list.raw().SetPipelineState(&self.pso_presample_lights);
                    list.raw().Dispatch(RIS_TILE_SIZE.div_ceil(256), RIS_TILE_COUNT, 1);
                }
                if env_present {
                    super::bridge::cardzone_own(list, "layer: RTXPT v2 RTXDI PresampleEnv");
                    list.raw().SetPipelineState(&self.pso_presample_env);
                    list.raw().Dispatch(RIS_TILE_SIZE.div_ceil(256), RIS_TILE_COUNT, 1);
                }
                if local_count > 0 {
                    super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(&self.ris_buf), uav_barrier(&self.ris_light_data_buf)]);
                } else if env_present {
                    super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(&self.ris_buf)]);
                }
            }
        }

        list.keep(&baker.lights_buf);
        list.keep(&baker.lights_ex_buf);
        list.keep(&baker.remap_c2p);
        list.keep(&baker.remap_p2c);
        list.keep(&self.upload_ring);
        list.keep(&self.light_data_buf);
        list.keep(&self.neighbor_offsets_buf);
        list.keep(&self.light_index_mapping_buf);
        list.keep(&self.local_light_pdf_tex);
        list.keep(&self.ris_buf);
        list.keep(&self.ris_light_data_buf);
    }

    /// Executes ReSTIR DI, ReSTIR GI, FusedDIGIFinal, and/or ReSTIR PT Enhanced,
    /// writing combined direct/indirect radiance directly into `u_DenoisingLayersBuffer`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn execute(
        &self,
        list: &HostList,
        view_heap: &HostHeap,
        base_slot: u32,
        sample_cb_gpu: u64,
        rt_mini: &[u32; 16],
        render_size: [u32; 2],
        restir_mode: RestirMode,
        denoising_layers_buf: &ID3D12Resource,
        specular_hitt_tex: &ID3D12Resource,
        reset_history: bool,
    ) {
        let Some(ref pr) = self.per_res else { return };
        let gx = render_size[0].div_ceil(8);
        let gy = render_size[1].div_ceil(8);
        let fused = restir_mode.use_di() && restir_mode.use_gi();

        self.bind_rtxdi(list, view_heap, base_slot, sample_cb_gpu, rt_mini);

        // SAFETY: open command list; all buffers/textures are live and kept on `list`.
        unsafe {
            if fused {
                // `RestirMode::DiGi`: DI (`light_reservoirs`) and GI (`gi_reservoirs`) are disjoint,
                // so interleave their waves and coalesce UAV barriers (eliminates 2 full-screen stalls).
                super::bridge::cardzone_own(list, "layer: RTXPT v2 DI Initial");
                list.raw().SetPipelineState(&self.pso_di_initial);
                list.raw().Dispatch(gx, gy, 1);
                super::bridge::cardzone_own(list, "layer: RTXPT v2 GI Temporal");
                list.raw().SetPipelineState(&self.pso_gi_temporal);
                list.raw().Dispatch(gx, gy, 1);
                super::bridge::emit_enhanced_from_legacy(list, &[
                    uav_barrier(&pr.light_reservoirs),
                    uav_barrier(&pr.gi_reservoirs),
                ]);

                if !reset_history {
                    super::bridge::cardzone_own(list, "layer: RTXPT v2 DI Temporal");
                    list.raw().SetPipelineState(&self.pso_di_temporal);
                    list.raw().Dispatch(gx, gy, 1);
                }
                super::bridge::cardzone_own(list, "layer: RTXPT v2 GI Spatial");
                list.raw().SetPipelineState(&self.pso_gi_spatial);
                list.raw().Dispatch(gx, gy, 1);
                if !reset_history {
                    super::bridge::emit_enhanced_from_legacy(list, &[
                        uav_barrier(&pr.light_reservoirs),
                        uav_barrier(&pr.gi_reservoirs),
                    ]);
                } else {
                    super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(&pr.gi_reservoirs)]);
                }

                super::bridge::cardzone_own(list, "layer: RTXPT v2 DI Spatial");
                list.raw().SetPipelineState(&self.pso_di_spatial);
                list.raw().Dispatch(gx, gy, 1);
                super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(&pr.light_reservoirs)]);

                super::bridge::cardzone_own(list, "layer: RTXPT v2 FusedDIGIFinal");
                list.raw().SetPipelineState(&self.pso_fused_digi_final);
                list.raw().Dispatch(gx, gy, 1);
                super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(denoising_layers_buf)]);
            } else if restir_mode.use_di()
                && restir_mode.use_pt()
                && let (Some(pt_res), Some(pt_dup)) = (&pr.pt_reservoirs, &pr.pt_duplication_map)
            {
                // `RestirMode::Pt`: DI (`light_reservoirs`) and PT Stages 0..3 (`pt_reservoirs`,
                // `pt_duplication_map`) write completely disjoint buffers, so pair them into 4 waves
                // + PT Final (eliminates 4 full-screen GPU synchronization barriers/frame!).
                super::bridge::cardzone_own(list, "layer: RTXPT v2 DI Initial");
                list.raw().SetPipelineState(&self.pso_di_initial);
                list.raw().Dispatch(gx, gy, 1);
                super::bridge::cardzone_own(list, "layer: RTXPT v2 PT Initial");
                list.raw().SetPipelineState(&self.pso_pt_initial);
                list.raw().Dispatch(gx, gy, 1);
                super::bridge::emit_enhanced_from_legacy(list, &[
                    uav_barrier(&pr.light_reservoirs),
                    uav_barrier(pt_res),
                ]);

                if !reset_history {
                    super::bridge::cardzone_own(list, "layer: RTXPT v2 DI Temporal");
                    list.raw().SetPipelineState(&self.pso_di_temporal);
                    list.raw().Dispatch(gx, gy, 1);
                    super::bridge::cardzone_own(list, "layer: RTXPT v2 PT Duplication");
                    list.raw().SetPipelineState(&self.pso_pt_duplication);
                    list.raw().Dispatch(gx, gy, 1);
                    super::bridge::emit_enhanced_from_legacy(list, &[
                        uav_barrier(&pr.light_reservoirs),
                        uav_barrier(pt_res),
                        uav_barrier(pt_dup),
                    ]);

                    super::bridge::cardzone_own(list, "layer: RTXPT v2 DI Spatial");
                    list.raw().SetPipelineState(&self.pso_di_spatial);
                    list.raw().Dispatch(gx, gy, 1);
                    super::bridge::cardzone_own(list, "layer: RTXPT v2 PT Temporal");
                    list.raw().SetPipelineState(&self.pso_pt_temporal);
                    list.raw().Dispatch(gx, gy, 1);
                    super::bridge::emit_enhanced_from_legacy(list, &[
                        uav_barrier(&pr.light_reservoirs),
                        uav_barrier(pt_res),
                    ]);
                } else {
                    super::bridge::cardzone_own(list, "layer: RTXPT v2 DI Spatial");
                    list.raw().SetPipelineState(&self.pso_di_spatial);
                    list.raw().Dispatch(gx, gy, 1);
                    super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(&pr.light_reservoirs)]);
                }

                super::bridge::cardzone_own(list, "layer: RTXPT v2 DI Final");
                list.raw().SetPipelineState(&self.pso_di_final);
                list.raw().Dispatch(gx, gy, 1);
                super::bridge::cardzone_own(list, "layer: RTXPT v2 PT Spatial");
                list.raw().SetPipelineState(&self.pso_pt_spatial);
                list.raw().Dispatch(gx, gy, 1);
                super::bridge::emit_enhanced_from_legacy(list, &[
                    uav_barrier(denoising_layers_buf),
                    uav_barrier(pt_res),
                ]);

                super::bridge::cardzone_own(list, "layer: RTXPT v2 PT Final");
                list.raw().SetPipelineState(&self.pso_pt_final);
                list.raw().Dispatch(gx, gy, 1);
                super::bridge::emit_enhanced_from_legacy(list, &[
                    uav_barrier(denoising_layers_buf),
                    uav_barrier(specular_hitt_tex),
                ]);
            } else {
                if restir_mode.use_di() {
                    super::bridge::cardzone_own(list, "layer: RTXPT v2 DI Initial");
                    list.raw().SetPipelineState(&self.pso_di_initial);
                    list.raw().Dispatch(gx, gy, 1);
                    super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(&pr.light_reservoirs)]);

                    if !reset_history {
                        super::bridge::cardzone_own(list, "layer: RTXPT v2 DI Temporal");
                        list.raw().SetPipelineState(&self.pso_di_temporal);
                        list.raw().Dispatch(gx, gy, 1);
                        super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(&pr.light_reservoirs)]);
                    }

                    super::bridge::cardzone_own(list, "layer: RTXPT v2 DI Spatial");
                    list.raw().SetPipelineState(&self.pso_di_spatial);
                    list.raw().Dispatch(gx, gy, 1);
                    super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(&pr.light_reservoirs)]);

                    super::bridge::cardzone_own(list, "layer: RTXPT v2 DI Final");
                    list.raw().SetPipelineState(&self.pso_di_final);
                    list.raw().Dispatch(gx, gy, 1);
                    super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(denoising_layers_buf)]);
                }

                if restir_mode.use_gi() {
                    super::bridge::cardzone_own(list, "layer: RTXPT v2 GI Temporal");
                    list.raw().SetPipelineState(&self.pso_gi_temporal);
                    list.raw().Dispatch(gx, gy, 1);
                    super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(&pr.gi_reservoirs)]);

                    super::bridge::cardzone_own(list, "layer: RTXPT v2 GI Spatial");
                    list.raw().SetPipelineState(&self.pso_gi_spatial);
                    list.raw().Dispatch(gx, gy, 1);
                    super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(&pr.gi_reservoirs)]);

                    super::bridge::cardzone_own(list, "layer: RTXPT v2 GI Final");
                    list.raw().SetPipelineState(&self.pso_gi_final);
                    list.raw().Dispatch(gx, gy, 1);
                    super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(denoising_layers_buf)]);
                }

                if restir_mode.use_pt()
                    && let (Some(pt_res), Some(pt_dup)) = (&pr.pt_reservoirs, &pr.pt_duplication_map)
                {
                    super::bridge::cardzone_own(list, "layer: RTXPT v2 PT Initial");
                    list.raw().SetPipelineState(&self.pso_pt_initial);
                    list.raw().Dispatch(gx, gy, 1);
                    super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(pt_res)]);

                    if !reset_history {
                        super::bridge::cardzone_own(list, "layer: RTXPT v2 PT Duplication");
                        list.raw().SetPipelineState(&self.pso_pt_duplication);
                        list.raw().Dispatch(gx, gy, 1);
                        super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(pt_res), uav_barrier(pt_dup)]);

                        super::bridge::cardzone_own(list, "layer: RTXPT v2 PT Temporal");
                        list.raw().SetPipelineState(&self.pso_pt_temporal);
                        list.raw().Dispatch(gx, gy, 1);
                        super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(pt_res)]);
                    }

                    super::bridge::cardzone_own(list, "layer: RTXPT v2 PT Spatial");
                    list.raw().SetPipelineState(&self.pso_pt_spatial);
                    list.raw().Dispatch(gx, gy, 1);
                    super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(pt_res)]);

                    super::bridge::cardzone_own(list, "layer: RTXPT v2 PT Final");
                    list.raw().SetPipelineState(&self.pso_pt_final);
                    list.raw().Dispatch(gx, gy, 1);
                    super::bridge::emit_enhanced_from_legacy(list, &[
                        uav_barrier(denoising_layers_buf),
                        uav_barrier(specular_hitt_tex),
                    ]);
                }
            }
        }

        list.keep(&pr.surface_data);
        list.keep(&pr.secondary_pos_norm);
        list.keep(&pr.secondary_radiance);
        list.keep(&pr.light_reservoirs);
        list.keep(&pr.gi_reservoirs);
        if let Some(ref pt_res) = pr.pt_reservoirs {
            list.keep(pt_res);
        }
        if let Some(ref pt_dup) = pr.pt_duplication_map {
            list.keep(pt_dup);
        }
    }
}

#[cfg(test)]
fn f16_bits_to_f32(bits: u16) -> f32 {
    let sign = u32::from((bits >> 15) & 1) << 31;
    let exp = u32::from((bits >> 10) & 0x1F);
    let frac = u32::from(bits & 0x03FF);
    let f32_bits = if exp == 0 {
        if frac == 0 {
            sign
        } else {
            let mut m = frac;
            let mut e = 127i32 - 14;
            while (m & 0x0400) == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | ((e as u32) << 23) | ((m & 0x03FF) << 13)
        }
    } else if exp == 0x1F {
        sign | (0xFF << 23) | (frac << 13)
    } else {
        sign | ((exp + 112) << 23) | (frac << 13)
    };
    f32::from_bits(f32_bits)
}

/// Computes a positive physical luminous-flux weight (`luma * area`) for `LocalLightPdfTexture`
/// so RTXDI presampling concentrates candidates on dominant lamps while keeping dim lights live.
#[cfg(test)]
fn polymorphic_light_flux_weight(l: &PolymorphicLightInfo) -> f32 {
    let log_u16 = l.log_radiance & 0xFFFF;
    if log_u16 == 0 {
        return 1e-3;
    }
    let norm = (log_u16 - 1) as f32 / 65534.0;
    let peak = 2.0_f32.powf(
        norm * (POLYMORPHIC_LIGHT_MAX_LOG2_RADIANCE - POLYMORPHIC_LIGHT_MIN_LOG2_RADIANCE)
            + POLYMORPHIC_LIGHT_MIN_LOG2_RADIANCE,
    );
    let r = (l.color_type_and_flags & 0xFF) as f32 / 255.0;
    let g = ((l.color_type_and_flags >> 8) & 0xFF) as f32 / 255.0;
    let b = ((l.color_type_and_flags >> 16) & 0xFF) as f32 / 255.0;
    let luma = peak * (0.2126 * r + 0.7152 * g + 0.0722 * b);
    let light_type = (l.color_type_and_flags >> POLYMORPHIC_LIGHT_TYPE_SHIFT) & 0xF;
    let area = match light_type {
        LIGHT_TYPE_SPHERE => {
            let rad = f16_bits_to_f32((l.scalars & 0xFFFF) as u16).abs().clamp(0.005, 100.0);
            4.0 * std::f32::consts::PI * rad * rad
        }
        LIGHT_TYPE_TRIANGLE => {
            let e1 = [
                f16_bits_to_f32((l.direction1 & 0xFFFF) as u16),
                f16_bits_to_f32((l.direction2 & 0xFFFF) as u16),
                f16_bits_to_f32((l.scalars & 0xFFFF) as u16),
            ];
            let e2 = [
                f16_bits_to_f32((l.direction1 >> 16) as u16),
                f16_bits_to_f32((l.direction2 >> 16) as u16),
                f16_bits_to_f32((l.scalars >> 16) as u16),
            ];
            let cx = e1[1] * e2[2] - e1[2] * e2[1];
            let cy = e1[2] * e2[0] - e1[0] * e2[2];
            let cz = e1[0] * e2[1] - e1[1] * e2[0];
            0.5 * (cx * cx + cy * cy + cz * cz).sqrt().clamp(1e-4, 1000.0)
        }
        _ => 1.0,
    };
    let flux = luma * area;
    if flux.is_finite() { flux.clamp(1e-3, 1e6) } else { 1e-3 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtxdi_bridge_constants_match_hlsl_size() {
        assert_eq!(std::mem::size_of::<RtxdiBridgeConstants>(), 1936);
        assert_eq!(std::mem::size_of::<RestirPtConstants>(), 256);
        assert_eq!(std::mem::size_of::<PolymorphicLightInfoFull>(), 48);
    }

    #[test]
    fn neighbor_offsets_lie_inside_unit_disk() {
        let offs = build_neighbor_offsets();
        assert_eq!(offs.len(), NEIGHBOR_OFFSET_COUNT as usize);
        for [x, y] in offs {
            let fx = f32::from(x) / 127.0;
            let fy = f32::from(y) / 127.0;
            assert!(fx * fx + fy * fy <= 1.02, "offset ({fx}, {fy}) outside unit disk");
        }
    }

    #[test]
    fn morton_z_curve_maps_first_four_indices() {
        assert_eq!(linear_to_z_curve(0), (0, 0));
        assert_eq!(linear_to_z_curve(1), (1, 0));
        assert_eq!(linear_to_z_curve(2), (0, 1));
        assert_eq!(linear_to_z_curve(3), (1, 1));
    }

    #[test]
    fn flux_weight_ranks_brighter_sphere_light_higher() {
        let (dim, _) = super::super::abi::make_sphere_light([0.0; 3], 0.1, [1.0, 1.0, 1.0], None);
        let (bright, _) = super::super::abi::make_sphere_light([0.0; 3], 0.25, [50.0, 50.0, 50.0], None);
        let wd = polymorphic_light_flux_weight(&dim);
        let wb = polymorphic_light_flux_weight(&bright);
        assert!(wd > 0.0 && wb > wd * 50.0, "expected bright ({wb}) >> dim ({wd})");
    }
}

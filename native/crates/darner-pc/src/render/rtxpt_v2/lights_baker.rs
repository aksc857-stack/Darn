//! Official Upstream NVIDIA EnvMap Importance Sampling Baker + NEE-AT `LightsBaker`.
//!
//! Drives the unmodified upstream `RTXPT-v2` compute shaders:
//! - `RTXPT-v2/Rtxpt/Lighting/Distant/EnvMapImportanceSamplingBaker.hlsl` (`BuildMIPDescentImportanceMapCS`)
//!   + 10-level mip-pyramid downsample (`V2EnvMipDownsample.hlsl`) producing `EnvImportanceMap`
//!   (`1024x1024 R32_FLOAT`, 11 mips) and `EnvRadianceMap` (`1024x1024 RGBA16F`, 11 mips).
//! - All 20 runtime compute passes from unmodified `RTXPT-v2/Rtxpt/Shaders/Libraries/LightsBaker/LightsBaker.hlsl`
//!   supporting all three official upstream NEE modes:
//!   - `0` = `Uniform`
//!   - `1` = `Power+`
//!   - `2` = `NEE-AT` (adaptive spatiotemporal global + screen-space tile local light caches)

use std::collections::HashMap;
use std::path::Path;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::abi::{
    EnvMapImportanceSamplingBakerConstants, LightsBakerConstants, LightsBakerEnvMapParams,
    NeeatControlData, PolymorphicLightInfo, PolymorphicLightInfoEx, RageLightClipData,
};
use super::NeeMode;
use super::bridge::{V2Heap as HostHeap, V2List as HostList};

// Exact upstream constants from `NEEATConfig.h` & `NEEATBaker.hlsli` (`NEEAT_QUALITY_PRESET = 0`).
pub(crate) const ENV_IMP_DIM: u32 = 1024;
pub(crate) const ENV_IMP_MIPS: u32 = 11; // log2(1024) + 1
const ENV_IMP_SAMPLES_PER_PIXEL: u32 = 16; // 4x4

pub(crate) const ENVMAP_QT_UNBOOSTED_NODES: u32 = 4 * 4 + 3 * 20; // 76
pub(crate) const ENVMAP_QT_BOOST_MULT: u32 = 12 * 3 + 1; // 37
pub(crate) const ENVMAP_QT_TOTAL_NODES: u32 = ENVMAP_QT_UNBOOSTED_NODES * ENVMAP_QT_BOOST_MULT; // 2812

pub(crate) const MAX_BAKER_LIGHTS: u32 = 12_288; // 2812 envmap quads + 1 Sun + 2048 GPU local lights + up to 384 LOD lights + 4096 emissive-mesh kTriangle lights
pub(crate) const SUN_LIGHT_SLOT: u32 = ENVMAP_QT_TOTAL_NODES; // 2812
pub(crate) const GPU_LOCAL_LIGHT_OFFSET: u32 = ENVMAP_QT_TOTAL_NODES + 1; // 2813
pub(crate) const GPU_LOCAL_SLOTS: u32 = 512;
pub(crate) const GPU_LOCAL_SUB_STRIDE: u32 = 4;
pub(crate) const GPU_LOCAL_LIGHT_COUNT: u32 = GPU_LOCAL_SLOTS * GPU_LOCAL_SUB_STRIDE; // 2048
pub(crate) const LOD_LIGHT_OFFSET: u32 = GPU_LOCAL_LIGHT_OFFSET + GPU_LOCAL_LIGHT_COUNT; // 4861
pub(crate) const LOCAL_HASH_SIZE: u32 = 4096;
pub(crate) const COMPACT_REFL_LIGHTS_ELEMS: u32 = 1601; // 1 header + 512 pos + 128*4 glass + 128*3 water + 64*3 distant
pub(crate) const MAX_EMISSIVE_TRIS: u32 = 4096;
pub(crate) const EMISSIVE_HASH_SIZE: u32 = 2048;
const EMISSIVE_MAX_TASKS: u32 = 512;
const WEIGHTS_HALF: u32 = MAX_BAKER_LIGHTS + 1;
pub(crate) const MAX_BAKER_PROXIES: u32 = 262_144; // > 12288 * 16 + rounding margin

#[derive(Clone, Copy)]
pub(crate) struct GpuLocalLightArgs {
    pub has_live_recs: bool,
    pub has_shadow_tbl: bool,
    pub cam_is_moving: bool,
    pub pre_exp: f32,
    pub eye_world: [f32; 3],
    pub live_eye_delta: [f32; 3],
}

/// Runtime toggle for GPU emissive-mesh direct NEE-AT extraction (`DARNER_EMISSIVE_NEE=1` default).
pub(crate) fn emissive_nee_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("DARNER_EMISSIVE_NEE")
            .ok()
            .is_none_or(|v| !matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
    })
}

#[derive(Clone, Copy)]
pub(crate) struct EmissiveExtractArgs {
    pub scene_srv_base_slot: u32,
    pub scene_mat_base_slot: u32,
    pub inst_count: u32,
    pub pre_exp: f32,
    pub em_stride: u32,
    pub em_shift_bytes: u32,
    pub has_entity_emissive: bool,
    pub view_heap_limit: u32,
}
const SCRATCH_BUFFER_BYTES: u64 = 4 * 1024 * 1024; // 4 MiB for envmap scratch + proxy build tasks

const LOCAL_TILE_SIZE: u32 = 8; // NEEAT_QUALITY_PRESET == 0
const LOCAL_PROXY_COUNT: u32 = 128;
const EARLY_FEEDBACK_TILE_SIZE: u32 = 2;
const PREPROCESS_PINGPONG_SLICES: u32 = 2;
const PREPROCESS_BLOCK_INNER: u32 = 14; // 16 - 2
const LLB_THREADS_1D: u32 = 128;
const LLB_THREADS_2D: u32 = 8;
const LLB_LOCAL_BLOCK_SIZE: u32 = 32;
const LLB_MAX_PROXIES_PER_TASK: u32 = 32;
const NEEAT_INVALID_LIGHT_INDEX: u32 = 0xFFFF_FFFF;
const RING_SLOTS: usize = 6;

// Private shader-visible descriptor heap layout (`HEAP_CAPACITY = 128` descriptors):
//   0..20   : LightsBaker UAVs u0..u19
//   20..25  : LightsBaker null SRVs t1..t5
//   25..28  : LightsBaker SRVs t10..t12 (depth, motionVectors, envRadianceAndImportanceMap)
//   28..30  : LightsBaker debug null UAVs u125..u126
//   30      : EnvMapImp SRV t0 (live sky cubemap)
//   31..33  : EnvMapImp UAVs u0..u1 (env_imp mip 0, env_rad mip 0)
//   34..74  : EnvMipDownsample 10 mip levels x 4 descriptors (srcImp, srcRad, dstImp, dstRad)
const SLOT_LB_UAVS: u32 = 0;
const SLOT_LB_NULL_SRVS: u32 = 20;
const SLOT_LB_SRVS: u32 = 25;
const SLOT_LB_DBG_UAVS: u32 = 28;
const SLOT_ENV_CUBE_SRV: u32 = 30;
const SLOT_ENV_IMP_UAVS: u32 = 31;
const SLOT_ENV_MIP_BASE: u32 = 34;
const LOCAL_SRV_RING_SLOTS: u32 = 6;
const SLOT_LOCAL_SRVS_BASE: u32 = 74;      // 6-frame ring x 3 SRVs (t0: live_recs, t1: live_cols, t2: live_shadow_tbl) -> 74..92
const SLOT_LOCAL_PREV_HASH_0: u32 = 92;    // t3: local_hash_table[0]
const SLOT_LOCAL_PREV_HASH_1: u32 = 93;    // t3: local_hash_table[1]
const SLOT_LOCAL_UAVS_0: u32 = 94;         // u0..u7 (u5 = local_hash_table[0]) -> 94..102
const SLOT_LOCAL_UAVS_1: u32 = 102;        // u0..u7 (u5 = local_hash_table[1]) -> 102..110
const SLOT_EMISSIVE_PREV_SRV_0: u32 = 110; // t70: emissive_stable_hash[0]
const SLOT_EMISSIVE_PREV_SRV_1: u32 = 111; // t70: emissive_stable_hash[1]
const SLOT_EMISSIVE_UAVS_0: u32 = 112;     // u0..u7 (u5 = emissive_stable_hash[0]) -> 112..120
const SLOT_EMISSIVE_UAVS_1: u32 = 120;     // u0..u7 (u5 = emissive_stable_hash[1]) -> 120..128
const HEAP_CAPACITY: u32 = 128;

const UPLOAD_CTRL_OFFSET: u64 = 0;
const UPLOAD_LIGHTS_OFFSET: u64 = 1024;
const UPLOAD_LIGHTS_EX_OFFSET: u64 = UPLOAD_LIGHTS_OFFSET + (MAX_BAKER_LIGHTS as u64) * 32;
const UPLOAD_REMAP_C2P_OFFSET: u64 = UPLOAD_LIGHTS_EX_OFFSET + (MAX_BAKER_LIGHTS as u64) * 16;
const UPLOAD_REMAP_P2C_OFFSET: u64 = UPLOAD_REMAP_C2P_OFFSET + ((MAX_BAKER_LIGHTS as u64) + 1) * 4;
const UPLOAD_SLOT_BYTES: u64 = UPLOAD_REMAP_P2C_OFFSET + ((MAX_BAKER_LIGHTS as u64) + 1) * 4;

fn create_buf(
    device: &ID3D12Device,
    heap: D3D12_HEAP_TYPE,
    size: u64,
    flags: D3D12_RESOURCE_FLAGS,
    state: D3D12_RESOURCE_STATES,
    name: &str,
) -> Result<ID3D12Resource, String> {
    let hp = D3D12_HEAP_PROPERTIES {
        Type: heap,
        ..Default::default()
    };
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
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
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

fn create_rs(device: &ID3D12Device, desc: &D3D12_ROOT_SIGNATURE_DESC, label: &str) -> Result<ID3D12RootSignature, String> {
    let mut blob = None;
    let mut err = None;
    // SAFETY: `desc` has valid pointers for the duration of serialization.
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
    let blob = blob.ok_or_else(|| format!("{label}: empty root signature blob"))?;
    // SAFETY: `blob` is a valid serialized root signature.
    let bytes = unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
    // SAFETY: `device` is live and `bytes` is valid.
    unsafe { device.CreateRootSignature(0, bytes) }
        .map_err(|e| format!("{label}: CreateRootSignature failed: {e}"))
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

fn create_env_imp_rs(device: &ID3D12Device) -> Result<ID3D12RootSignature, String> {
    let srv_range = [D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    }];
    let uav_range = [D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        NumDescriptors: 2,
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
                    Num32BitValues: 12,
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
    let samplers = [
        D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_CLAMP,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        },
        D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            MaxLOD: f32::MAX,
            ShaderRegister: 1,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        },
    ];
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        NumStaticSamplers: samplers.len() as u32,
        pStaticSamplers: samplers.as_ptr(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    create_rs(device, &desc, "rtxpt_v2.env_imp_rs")
}

fn create_env_mip_rs(device: &ID3D12Device) -> Result<ID3D12RootSignature, String> {
    let srv_range = [D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 2,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    }];
    let uav_range = [D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        NumDescriptors: 2,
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
    create_rs(device, &desc, "rtxpt_v2.env_mip_rs")
}

fn create_build_local_lights_rs(device: &ID3D12Device) -> Result<ID3D12RootSignature, String> {
    let live_srv_range = [D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 3, // t0: live_recs, t1: live_cols, t2: live_shadow_tbl
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    }];
    let prev_hash_range = [D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1, // t3: prev local_hash_table
        BaseShaderRegister: 3,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    }];
    let uav_range = [D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        NumDescriptors: 8, // u0..u7: lights, lights_ex, light_clips, remap_c2p, remap_p2c, curr_hash, compact_refl, counters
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
                    Num32BitValues: 16,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: live_srv_range.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: prev_hash_range.as_ptr(),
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
    create_rs(device, &desc, "rtxpt_v2.build_local_lights_rs")
}

fn create_emissive_extract_rs(device: &ID3D12Device) -> Result<ID3D12RootSignature, String> {
    // RP 1 reuses `base_slot + OFF_SRV` via disjoint sub-ranges (`t1..t8`, `t39`) — completely
    // skipping `t12..t19` LightsBaker buffers so there is zero SRV+UAV simultaneous-binding hazard.
    let srv_scene_ranges = [
        D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 8, // t1..t8 (Routing, Instances, Attrs, ViewShifts, Positions, Cards, InstOffsets, Sidecar)
            BaseShaderRegister: 1,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 1,
        },
        D3D12_DESCRIPTOR_RANGE {
            RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
            NumDescriptors: 1, // t39 (EntityTintTable)
            BaseShaderRegister: 39,
            RegisterSpace: 0,
            OffsetInDescriptorsFromTableStart: 39,
        },
    ];
    // RP 2 reuses `base_slot + OFF_MAT_TABLES`, referencing ONLY `t54` (`t_EntityEmissive` at offset 5).
    let srv_mat_range = [D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1, // t54 (EntityEmissive)
        BaseShaderRegister: 54,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 5,
    }];
    let srv_prev_range = [D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1, // t70 (t_PrevStableHash)
        BaseShaderRegister: 70,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    }];
    let uav_range = [D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        NumDescriptors: 8, // u0..u7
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
                    Num32BitValues: 16,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: srv_scene_ranges.len() as u32,
                    pDescriptorRanges: srv_scene_ranges.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: srv_mat_range.len() as u32,
                    pDescriptorRanges: srv_mat_range.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: srv_prev_range.len() as u32,
                    pDescriptorRanges: srv_prev_range.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: uav_range.len() as u32,
                    pDescriptorRanges: uav_range.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    let samplers = [D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        MaxLOD: f32::MAX,
        ShaderRegister: 0,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        ..Default::default()
    }];
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        NumStaticSamplers: samplers.len() as u32,
        pStaticSamplers: samplers.as_ptr(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
    };
    create_rs(device, &desc, "rtxpt_v2.emissive_extract_rs")
}

fn create_lb_rs(device: &ID3D12Device) -> Result<ID3D12RootSignature, String> {
    let uav_main = [D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        NumDescriptors: 20, // u0..u19
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    }];
    let srv_scene = [D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 5, // t1..t5 (null placeholders)
        BaseShaderRegister: 1,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    }];
    let srv_main = [D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 3, // t10..t12 (depth, motionVectors, envRadianceAndImportanceMap)
        BaseShaderRegister: 10,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    }];
    let uav_dbg = [D3D12_DESCRIPTOR_RANGE {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_UAV,
        NumDescriptors: 2, // u125..u126 (ShaderDebug null placeholders)
        BaseShaderRegister: 125,
        RegisterSpace: 0,
        OffsetInDescriptorsFromTableStart: 0,
    }];
    let params = [
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: uav_main.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: srv_scene.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: srv_main.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE {
                    NumDescriptorRanges: 1,
                    pDescriptorRanges: uav_dbg.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: 1,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
    ];
    let samplers = [
        D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_POINT,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            MaxLOD: f32::MAX,
            ShaderRegister: 0,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        },
        D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            MaxLOD: f32::MAX,
            ShaderRegister: 1,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        },
        D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            MaxLOD: f32::MAX,
            ShaderRegister: 2,
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
            ..Default::default()
        },
    ];
    let desc = D3D12_ROOT_SIGNATURE_DESC {
        NumParameters: params.len() as u32,
        pParameters: params.as_ptr(),
        NumStaticSamplers: samplers.len() as u32,
        pStaticSamplers: samplers.as_ptr(),
        Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
    };
    create_rs(device, &desc, "rtxpt_v2.lights_baker_rs")
}

struct PerResResources {
    size: [u32; 2],
    tile_dims: [u32; 2],
    blended_dims: [u32; 2],
    feedback_total_weight: ID3D12Resource,
    feedback_candidates: ID3D12Resource,
    feedback_total_weight_scratch: ID3D12Resource,
    feedback_candidates_scratch: ID3D12Resource,
    feedback_total_weight_blended: ID3D12Resource,
    feedback_candidates_blended: ID3D12Resource,
    history_depth: ID3D12Resource,
    local_sampling_buf: ID3D12Resource,
    local_sampling_elems: u32,
}

impl PerResResources {
    fn new(device: &ID3D12Device, size: [u32; 2]) -> Result<Self, String> {
        let [w, h] = size;
        let pp_h = h * PREPROCESS_PINGPONG_SLICES;
        let bw = w.div_ceil(EARLY_FEEDBACK_TILE_SIZE).max(1);
        let bh = h.div_ceil(EARLY_FEEDBACK_TILE_SIZE).max(1);
        let tw = w.div_ceil(LOCAL_TILE_SIZE) + 1;
        let th = h.div_ceil(LOCAL_TILE_SIZE) + 1;
        let local_elems = tw * th * LOCAL_PROXY_COUNT;
        Ok(Self {
            size,
            tile_dims: [tw, th],
            blended_dims: [bw, bh],
            feedback_total_weight: create_tex2d(
                device, w, pp_h, 1, DXGI_FORMAT_R32_FLOAT,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.neeat.fb_weight",
            )?,
            feedback_candidates: create_tex2d(
                device, w, pp_h, 1, DXGI_FORMAT_R32_UINT,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.neeat.fb_cands",
            )?,
            feedback_total_weight_scratch: create_tex2d(
                device, w, h, 1, DXGI_FORMAT_R32_FLOAT,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.neeat.fb_weight_scratch",
            )?,
            feedback_candidates_scratch: create_tex2d(
                device, w, h, 1, DXGI_FORMAT_R32_UINT,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.neeat.fb_cands_scratch",
            )?,
            feedback_total_weight_blended: create_tex2d(
                device, bw, bh, 1, DXGI_FORMAT_R32_FLOAT,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.neeat.fb_weight_blended",
            )?,
            feedback_candidates_blended: create_tex2d(
                device, bw, bh, 1, DXGI_FORMAT_R32_UINT,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.neeat.fb_cands_blended",
            )?,
            history_depth: create_tex2d(
                device, w, h, 1, DXGI_FORMAT_R32_FLOAT,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.neeat.history_depth",
            )?,
            local_sampling_buf: create_buf(
                device,
                D3D12_HEAP_TYPE_DEFAULT,
                u64::from(local_elems) * 4,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                "rtxpt_v2.neeat.local_sampling",
            )?,
            local_sampling_elems: local_elems,
        })
    }
}

pub(crate) struct LightsBaker {
    env_imp_rs: ID3D12RootSignature,
    env_mip_rs: ID3D12RootSignature,
    build_local_lights_rs: ID3D12RootSignature,
    emissive_extract_rs: ID3D12RootSignature,
    lb_rs: ID3D12RootSignature,
    pso_env_imp: ID3D12PipelineState,
    pso_env_mip: ID3D12PipelineState,
    pso_local_clear: ID3D12PipelineState,
    pso_local_build: ID3D12PipelineState,
    pso_local_finalize: ID3D12PipelineState,
    pso_emissive_clear: ID3D12PipelineState,
    pso_emissive_scan: ID3D12PipelineState,
    pso_emissive_bake: ID3D12PipelineState,
    pso_reset_proxy_counters: ID3D12PipelineState,
    pso_reset_past_to_current: ID3D12PipelineState,
    pso_env_subdivide_base: ID3D12PipelineState,
    pso_env_backup_past: ID3D12PipelineState,
    pso_env_subdivide_boost: ID3D12PipelineState,
    pso_env_fill_lookup: ID3D12PipelineState,
    pso_env_map_past_to_current: ID3D12PipelineState,
    pso_compute_weights: ID3D12PipelineState,
    pso_prefilter_a: ID3D12PipelineState,
    pso_prefilter_b: ID3D12PipelineState,
    pso_feedback_p0: ID3D12PipelineState,
    pso_compute_proxy_counts: ID3D12PipelineState,
    pso_compute_proxy_offsets: ID3D12PipelineState,
    pso_create_proxy_jobs: ID3D12PipelineState,
    pso_execute_proxy_jobs: ID3D12PipelineState,
    pso_feedback_p1a: ID3D12PipelineState,
    pso_feedback_p1b: ID3D12PipelineState,
    pso_feedback_p2: ID3D12PipelineState,
    pso_feedback_p3: ID3D12PipelineState,
    pso_clear_feedback: ID3D12PipelineState,

    // Persistent 128-slot slice inside GTA VI's live shader-visible `HostHeap` (eliminates
    // per-frame `SetDescriptorHeaps` WFI shader-core drains between `LightsBaker` and path tracer).
    bound_heap_ptr: usize,
    heap_base_slot: u32,
    per_res_gen: u64,
    last_depth_ptr: usize,
    last_motion_ptr: usize,
    last_clips_gpu_ptr: usize,
    local_hash_table: [ID3D12Resource; 2],
    local_hash_in_srv: [bool; 2],
    local_hash_ping: bool,
    local_has_prev: bool,
    pub compact_refl_lights: ID3D12Resource,
    compact_refl_in_srv: bool,
    local_counters: ID3D12Resource,

    // Persistent GPU resources (always kept in UNORDERED_ACCESS between UpdateBegin/UpdateEnd,
    // transitioned to NON_PIXEL_SHADER_RESOURCE only while PathTracer samples them).
    pub env_importance_map: ID3D12Resource,
    pub env_radiance_map: ID3D12Resource,
    pub env_lookup_map: ID3D12Resource,
    pub control_buf: ID3D12Resource,
    pub lights_buf: ID3D12Resource,
    pub lights_ex_buf: ID3D12Resource,
    scratch_buf: ID3D12Resource,
    scratch_list: ID3D12Resource,
    light_weights: ID3D12Resource,
    pub light_weights_boost: ID3D12Resource,
    pub remap_c2p: ID3D12Resource,
    pub remap_p2c: ID3D12Resource,
    pub proxy_counters: ID3D12Resource,
    pub proxy_indices: ID3D12Resource,
    pub emissive_geom_hash: ID3D12Resource,
    emissive_stable_hash: [ID3D12Resource; 2],
    emissive_geom_list: ID3D12Resource,
    emissive_counters: ID3D12Resource,
    emissive_hash_in_srv: bool,
    emissive_stable_in_srv: [bool; 2],
    emissive_stable_ping: bool,
    emissive_has_prev: bool,
    prev_tri_offset: u32,

    // Ring upload buffer for CPU -> GPU per-frame uploads (ControlData, lights, remap tables).
    upload_buf: ID3D12Resource,
    upload_ptr: *mut u8,

    per_res: Option<PerResResources>,

    // Temporal state matching upstream `LightsBaker.cpp`.
    ping: bool,
    update_counter: u32,
    local_jitter_f: [f32; 2],
    local_jitter: [u32; 2],
    prev_local_jitter: [u32; 2],
    historic_total_light_count: u32,
    feedback_filled: bool,
    last_frame_temporal_avail: bool,
    last_env_cube_ptr: usize,
    last_env_bake_frame: u64,
    env_baked_once: bool,
    env_qt_baked_once: bool,
    last_env_qt_scale: f32,
    env_weight_scale: f32,
    pt_srvs_in_srv_state: bool,
    current_ctrl: NeeatControlData,
    prev_analytic_hashes: HashMap<u64, u32>,
    curr_analytic_hashes: HashMap<u64, u32>,
    c2p_scratch: Vec<u32>,
    p2c_scratch: Vec<u32>,
}

// SAFETY: `LightsBaker` is owned exclusively inside `execute.rs`'s `ENGINE` mutex; D3D12 objects are free-threaded.
unsafe impl Send for LightsBaker {}

impl LightsBaker {
    pub(crate) fn new(device: &ID3D12Device, shader_dir: &Path) -> Result<Self, String> {
        let env_imp_rs = create_env_imp_rs(device)?;
        let env_mip_rs = create_env_mip_rs(device)?;
        let build_local_lights_rs = create_build_local_lights_rs(device)?;
        let emissive_extract_rs = create_emissive_extract_rs(device)?;
        let lb_rs = create_lb_rs(device)?;

        let pso_env_imp = load_pso(device, &env_imp_rs, shader_dir, "rtxpt_envmap_importance")?;
        let pso_env_mip = load_pso(device, &env_mip_rs, shader_dir, "rtxpt_v2_env_mip_downsample")?;
        let pso_local_clear = load_pso(device, &build_local_lights_rs, shader_dir, "rtxpt_v2_clear_local_lights")?;
        let pso_local_build = load_pso(device, &build_local_lights_rs, shader_dir, "rtxpt_v2_build_local_lights")?;
        let pso_local_finalize = load_pso(device, &build_local_lights_rs, shader_dir, "rtxpt_v2_finalize_local_lights")?;
        let pso_emissive_clear = load_pso(device, &emissive_extract_rs, shader_dir, "rtxpt_v2_emissive_clear")?;
        let pso_emissive_scan = load_pso(device, &emissive_extract_rs, shader_dir, "rtxpt_v2_emissive_scan")?;
        let pso_emissive_bake = load_pso(device, &emissive_extract_rs, shader_dir, "rtxpt_v2_emissive_bake")?;
        let pso_reset_proxy_counters = load_pso(device, &lb_rs, shader_dir, "lb_reset_proxy_counters")?;
        let pso_reset_past_to_current = load_pso(device, &lb_rs, shader_dir, "lb_reset_past_to_current")?;
        let pso_env_subdivide_base = load_pso(device, &lb_rs, shader_dir, "lb_env_subdivide_base")?;
        let pso_env_backup_past = load_pso(device, &lb_rs, shader_dir, "lb_env_backup_past")?;
        let pso_env_subdivide_boost = load_pso(device, &lb_rs, shader_dir, "lb_env_subdivide_boost")?;
        let pso_env_fill_lookup = load_pso(device, &lb_rs, shader_dir, "lb_env_fill_lookup")?;
        let pso_env_map_past_to_current = load_pso(device, &lb_rs, shader_dir, "lb_env_map_past_to_current")?;
        let pso_compute_weights = load_pso(device, &lb_rs, shader_dir, "lb_compute_weights")?;
        let pso_prefilter_a = load_pso(device, &lb_rs, shader_dir, "lb_prefilter_a")?;
        let pso_prefilter_b = load_pso(device, &lb_rs, shader_dir, "lb_prefilter_b")?;
        let pso_feedback_p0 = load_pso(device, &lb_rs, shader_dir, "lb_feedback_p0")?;
        let pso_compute_proxy_counts = load_pso(device, &lb_rs, shader_dir, "lb_compute_proxy_counts")?;
        let pso_compute_proxy_offsets = load_pso(device, &lb_rs, shader_dir, "lb_compute_proxy_offsets")?;
        let pso_create_proxy_jobs = load_pso(device, &lb_rs, shader_dir, "lb_create_proxy_jobs")?;
        let pso_execute_proxy_jobs = load_pso(device, &lb_rs, shader_dir, "lb_execute_proxy_jobs")?;
        let pso_feedback_p1a = load_pso(device, &lb_rs, shader_dir, "lb_feedback_p1a")?;
        let pso_feedback_p1b = load_pso(device, &lb_rs, shader_dir, "lb_feedback_p1b")?;
        let pso_feedback_p2 = load_pso(device, &lb_rs, shader_dir, "lb_feedback_p2")?;
        let pso_feedback_p3 = load_pso(device, &lb_rs, shader_dir, "lb_feedback_p3")?;
        let pso_clear_feedback = load_pso(device, &lb_rs, shader_dir, "lb_clear_feedback")?;

        let env_importance_map = create_tex2d(
            device, ENV_IMP_DIM, ENV_IMP_DIM, ENV_IMP_MIPS as u16, DXGI_FORMAT_R32_FLOAT,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, "rtxpt_v2.env_importance_map",
        )?;
        let env_radiance_map = create_tex2d(
            device, ENV_IMP_DIM, ENV_IMP_DIM, ENV_IMP_MIPS as u16, DXGI_FORMAT_R16G16B16A16_FLOAT,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, "rtxpt_v2.env_radiance_map",
        )?;
        let env_lookup_map = create_tex2d(
            device, ENV_IMP_DIM, ENV_IMP_DIM, 1, DXGI_FORMAT_R32_UINT,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.neeat.env_lookup_map",
        )?;
        let control_buf = create_buf(
            device, D3D12_HEAP_TYPE_DEFAULT,
            std::mem::size_of::<NeeatControlData>() as u64,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.neeat.control",
        )?;
        let lights_buf = create_buf(
            device, D3D12_HEAP_TYPE_DEFAULT,
            u64::from(MAX_BAKER_LIGHTS) * std::mem::size_of::<PolymorphicLightInfo>() as u64,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.neeat.lights",
        )?;
        let lights_ex_buf = create_buf(
            device, D3D12_HEAP_TYPE_DEFAULT,
            u64::from(MAX_BAKER_LIGHTS) * std::mem::size_of::<PolymorphicLightInfoEx>() as u64,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.neeat.lights_ex",
        )?;
        let scratch_buf = create_buf(
            device, D3D12_HEAP_TYPE_DEFAULT, SCRATCH_BUFFER_BYTES,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.neeat.scratch",
        )?;
        let scratch_list = create_buf(
            device, D3D12_HEAP_TYPE_DEFAULT, u64::from(MAX_BAKER_LIGHTS + 1) * 4,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.neeat.scratch_list",
        )?;
        let light_weights = create_buf(
            device, D3D12_HEAP_TYPE_DEFAULT, u64::from(WEIGHTS_HALF) * 2 * 4,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.neeat.weights",
        )?;
        let light_weights_boost = create_buf(
            device, D3D12_HEAP_TYPE_DEFAULT, u64::from(WEIGHTS_HALF) * 4,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.neeat.weights_boost",
        )?;
        let remap_c2p = create_buf(
            device, D3D12_HEAP_TYPE_DEFAULT, u64::from(MAX_BAKER_LIGHTS + 1) * 4,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.neeat.remap_c2p",
        )?;
        let remap_p2c = create_buf(
            device, D3D12_HEAP_TYPE_DEFAULT, u64::from(MAX_BAKER_LIGHTS + 1) * 4,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.neeat.remap_p2c",
        )?;
        let proxy_counters = create_buf(
            device, D3D12_HEAP_TYPE_DEFAULT, u64::from(MAX_BAKER_LIGHTS + 1) * 4,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.neeat.proxy_counters",
        )?;
        let proxy_indices = create_buf(
            device, D3D12_HEAP_TYPE_DEFAULT, u64::from(MAX_BAKER_PROXIES) * 4,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.neeat.proxy_indices",
        )?;
        let emissive_geom_hash = create_buf(
            device, D3D12_HEAP_TYPE_DEFAULT, u64::from(EMISSIVE_HASH_SIZE) * 16,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, "rtxpt_v2.emissive_geom_hash",
        )?;
        let emissive_stable_hash = [
            create_buf(
                device, D3D12_HEAP_TYPE_DEFAULT, u64::from(EMISSIVE_HASH_SIZE) * 16,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.emissive_stable_hash_0",
            )?,
            create_buf(
                device, D3D12_HEAP_TYPE_DEFAULT, u64::from(EMISSIVE_HASH_SIZE) * 16,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, "rtxpt_v2.emissive_stable_hash_1",
            )?,
        ];
        let emissive_geom_list = create_buf(
            device, D3D12_HEAP_TYPE_DEFAULT, u64::from(EMISSIVE_MAX_TASKS) * 48,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.emissive_geom_list",
        )?;
        let emissive_counters = create_buf(
            device, D3D12_HEAP_TYPE_DEFAULT, 16,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.emissive_counters",
        )?;
        let local_hash_table = [
            create_buf(
                device,
                D3D12_HEAP_TYPE_DEFAULT,
                u64::from(LOCAL_HASH_SIZE) * 32,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                "rtxpt_v2.local_hash_table_0",
            )?,
            create_buf(
                device,
                D3D12_HEAP_TYPE_DEFAULT,
                u64::from(LOCAL_HASH_SIZE) * 32,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                "rtxpt_v2.local_hash_table_1",
            )?,
        ];
        let compact_refl_lights = create_buf(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            u64::from(COMPACT_REFL_LIGHTS_ELEMS) * 16,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            "rtxpt_v2.compact_refl_lights",
        )?;
        let local_counters = create_buf(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            16,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            "rtxpt_v2.local_counters",
        )?;

        let (upload_buf, upload_ptr) = super::resources::upload_buffer(
            device,
            UPLOAD_SLOT_BYTES * (RING_SLOTS as u64),
            "rtxpt_v2.neeat.upload",
        )?;

        let baker = Self {
            env_imp_rs,
            env_mip_rs,
            build_local_lights_rs,
            emissive_extract_rs,
            lb_rs,
            pso_env_imp,
            pso_env_mip,
            pso_local_clear,
            pso_local_build,
            pso_local_finalize,
            pso_emissive_clear,
            pso_emissive_scan,
            pso_emissive_bake,
            pso_reset_proxy_counters,
            pso_reset_past_to_current,
            pso_env_subdivide_base,
            pso_env_backup_past,
            pso_env_subdivide_boost,
            pso_env_fill_lookup,
            pso_env_map_past_to_current,
            pso_compute_weights,
            pso_prefilter_a,
            pso_prefilter_b,
            pso_feedback_p0,
            pso_compute_proxy_counts,
            pso_compute_proxy_offsets,
            pso_create_proxy_jobs,
            pso_execute_proxy_jobs,
            pso_feedback_p1a,
            pso_feedback_p1b,
            pso_feedback_p2,
            pso_feedback_p3,
            pso_clear_feedback,
            bound_heap_ptr: 0,
            heap_base_slot: 0,
            per_res_gen: 0,
            last_depth_ptr: 0,
            last_motion_ptr: 0,
            last_clips_gpu_ptr: 0,
            local_hash_table,
            local_hash_in_srv: [false, true],
            local_hash_ping: false,
            local_has_prev: false,
            compact_refl_lights,
            compact_refl_in_srv: true,
            local_counters,
            env_importance_map,
            env_radiance_map,
            env_lookup_map,
            control_buf,
            lights_buf,
            lights_ex_buf,
            scratch_buf,
            scratch_list,
            light_weights,
            light_weights_boost,
            remap_c2p,
            remap_p2c,
            proxy_counters,
            proxy_indices,
            emissive_geom_hash,
            emissive_stable_hash,
            emissive_geom_list,
            emissive_counters,
            emissive_hash_in_srv: true,
            emissive_stable_in_srv: [false, true],
            emissive_stable_ping: false,
            emissive_has_prev: false,
            prev_tri_offset: ENVMAP_QT_TOTAL_NODES,
            upload_buf,
            upload_ptr: upload_ptr.cast(),
            per_res: None,
            ping: false,
            update_counter: 0,
            local_jitter_f: [0.0, 0.0],
            local_jitter: [0, 0],
            prev_local_jitter: [0, 0],
            historic_total_light_count: 0,
            feedback_filled: false,
            last_frame_temporal_avail: false,
            last_env_cube_ptr: 0,
            last_env_bake_frame: 0,
            env_baked_once: false,
            env_qt_baked_once: false,
            last_env_qt_scale: 0.0,
            env_weight_scale: 1.0,
            pt_srvs_in_srv_state: false,
            current_ctrl: NeeatControlData::default(),
            prev_analytic_hashes: HashMap::new(),
            curr_analytic_hashes: HashMap::new(),
            c2p_scratch: Vec::with_capacity(MAX_BAKER_LIGHTS as usize),
            p2c_scratch: Vec::with_capacity(MAX_BAKER_LIGHTS as usize),
        };
        Ok(baker)
    }

    pub(crate) fn per_res_gen(&self) -> u64 {
        self.per_res_gen
    }

    /// Returns the ring-indexed base slot inside `view_heap` where Frame-N
    /// `t_LiveLightRecs` (`+0`), `t_LiveLightCols` (`+1`), and `t_LiveShadowTbl` (`+2`)
    /// are written for `V2BuildLocalLightsCS` (4-frame ring, zero in-flight descriptor hazard).
    pub(crate) fn local_live_srv_slot(&self, ring: usize) -> u32 {
        if self.bound_heap_ptr != 0 {
            self.heap_base_slot + SLOT_LOCAL_SRVS_BASE + ((ring as u32) % LOCAL_SRV_RING_SLOTS) * 3
        } else {
            0
        }
    }

    /// Ensures `LightsBaker`'s 128 persistent descriptors are allocated & populated inside `view_heap`.
    pub(crate) fn ensure_heap_slice(
        &mut self,
        device: &ID3D12Device,
        view_heap: &HostHeap,
        view_heap_ptr: usize,
    ) -> bool {
        if self.bound_heap_ptr == view_heap_ptr {
            return true;
        }
        let Some(base) = view_heap.dynamic(HEAP_CAPACITY) else {
            return false;
        };
        if self.bound_heap_ptr != 0 {
            view_heap.release(self.heap_base_slot, HEAP_CAPACITY);
        }
        self.bound_heap_ptr = view_heap_ptr;
        self.heap_base_slot = base;
        self.last_depth_ptr = 0;
        self.last_motion_ptr = 0;
        self.last_clips_gpu_ptr = 0;
        self.write_static_descriptors(device, view_heap);
        if self.per_res.is_some() {
            self.write_per_res_descriptors(device, view_heap);
        }
        true
    }

    fn cpu_handle(&self, view_heap: &HostHeap, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        view_heap.cpu(self.heap_base_slot + slot)
    }

    fn gpu_handle(&self, view_heap: &HostHeap, slot: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        view_heap.gpu_handle(self.heap_base_slot + slot)
    }

    fn write_static_descriptors(&self, device: &ID3D12Device, view_heap: &HostHeap) {
        let uav_struct = |slot: u32, res: &ID3D12Resource, count: u32, stride: u32| {
            let d = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_UNKNOWN,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: count,
                        StructureByteStride: stride,
                        ..Default::default()
                    },
                },
            };
            // SAFETY: live resource and valid heap slot.
            unsafe { device.CreateUnorderedAccessView(res, None::<&ID3D12Resource>, Some(&d), self.cpu_handle(view_heap, slot)) };
        };
        let uav_typed = |slot: u32, res: &ID3D12Resource, count: u32, fmt: DXGI_FORMAT| {
            let d = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: fmt,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: count,
                        ..Default::default()
                    },
                },
            };
            // SAFETY: live resource and valid heap slot.
            unsafe { device.CreateUnorderedAccessView(res, None::<&ID3D12Resource>, Some(&d), self.cpu_handle(view_heap, slot)) };
        };
        let uav_tex = |slot: u32, res: &ID3D12Resource, fmt: DXGI_FORMAT, mip: u32| {
            let d = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: fmt,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_UAV { MipSlice: mip, PlaneSlice: 0 },
                },
            };
            // SAFETY: live texture and valid heap slot.
            unsafe { device.CreateUnorderedAccessView(res, None::<&ID3D12Resource>, Some(&d), self.cpu_handle(view_heap, slot)) };
        };

        // LightsBaker static UAVs: u0..u10 and u19
        uav_struct(SLOT_LB_UAVS + 0, &self.control_buf, 1, std::mem::size_of::<NeeatControlData>() as u32);
        uav_struct(SLOT_LB_UAVS + 1, &self.lights_buf, MAX_BAKER_LIGHTS, std::mem::size_of::<PolymorphicLightInfo>() as u32);
        uav_struct(SLOT_LB_UAVS + 2, &self.lights_ex_buf, MAX_BAKER_LIGHTS, std::mem::size_of::<PolymorphicLightInfoEx>() as u32);
        {
            let raw_d = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: (SCRATCH_BUFFER_BYTES / 4) as u32,
                        Flags: D3D12_BUFFER_UAV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            // SAFETY: live scratch buffer and valid heap slot.
            unsafe {
                device.CreateUnorderedAccessView(&self.scratch_buf, None::<&ID3D12Resource>, Some(&raw_d), self.cpu_handle(view_heap, SLOT_LB_UAVS + 3));
            }
        }
        uav_typed(SLOT_LB_UAVS + 4, &self.scratch_list, MAX_BAKER_LIGHTS + 1, DXGI_FORMAT_R32_UINT);
        uav_typed(SLOT_LB_UAVS + 5, &self.light_weights, WEIGHTS_HALF * 2, DXGI_FORMAT_R32_FLOAT);
        uav_typed(SLOT_LB_UAVS + 6, &self.remap_c2p, MAX_BAKER_LIGHTS + 1, DXGI_FORMAT_R32_UINT);
        uav_typed(SLOT_LB_UAVS + 7, &self.remap_p2c, MAX_BAKER_LIGHTS + 1, DXGI_FORMAT_R32_UINT);
        uav_typed(SLOT_LB_UAVS + 8, &self.proxy_counters, MAX_BAKER_LIGHTS + 1, DXGI_FORMAT_R32_UINT);
        uav_typed(SLOT_LB_UAVS + 9, &self.proxy_indices, MAX_BAKER_PROXIES, DXGI_FORMAT_R32_UINT);
        uav_tex(SLOT_LB_UAVS + 10, &self.env_lookup_map, DXGI_FORMAT_R32_UINT, 0);
        uav_typed(SLOT_LB_UAVS + 19, &self.light_weights_boost, WEIGHTS_HALF, DXGI_FORMAT_R32_FLOAT);

        // Null scene SRVs t1..t5
        for i in 0..5 {
            let d = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_TYPELESS,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: 0,
                        NumElements: 1,
                        Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                        ..Default::default()
                    },
                },
            };
            // SAFETY: null SRV descriptor at valid slot.
            unsafe { device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&d), self.cpu_handle(view_heap, SLOT_LB_NULL_SRVS + i)) };
        }

        // t12: envRadianceAndImportanceMap (full 11-mip Texture2D<float4>)
        {
            let d = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV {
                        MostDetailedMip: 0,
                        MipLevels: ENV_IMP_MIPS,
                        ..Default::default()
                    },
                },
            };
            // SAFETY: live radiance map and valid slot.
            unsafe { device.CreateShaderResourceView(&self.env_radiance_map, Some(&d), self.cpu_handle(view_heap, SLOT_LB_SRVS + 2)) };
        }

        // Debug null UAVs u125..u126
        {
            let d_buf = D3D12_UNORDERED_ACCESS_VIEW_DESC {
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
            let d_tex = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            // SAFETY: null debug UAVs at valid slots.
            unsafe {
                device.CreateUnorderedAccessView(None::<&ID3D12Resource>, None::<&ID3D12Resource>, Some(&d_buf), self.cpu_handle(view_heap, SLOT_LB_DBG_UAVS + 0));
                device.CreateUnorderedAccessView(None::<&ID3D12Resource>, None::<&ID3D12Resource>, Some(&d_tex), self.cpu_handle(view_heap, SLOT_LB_DBG_UAVS + 1));
            }
        }

        // EnvMapImportanceSamplingBaker mip-0 UAVs
        uav_tex(SLOT_ENV_IMP_UAVS + 0, &self.env_importance_map, DXGI_FORMAT_R32_FLOAT, 0);
        uav_tex(SLOT_ENV_IMP_UAVS + 1, &self.env_radiance_map, DXGI_FORMAT_R16G16B16A16_FLOAT, 0);

        // EnvMipDownsample per-mip SRVs & UAVs for mips 1..10 (10 levels x 4 descriptors)
        for mip in 1..ENV_IMP_MIPS {
            let base = SLOT_ENV_MIP_BASE + (mip - 1) * 4;
            let src_imp = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R32_FLOAT,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: mip - 1, MipLevels: 1, ..Default::default() },
                },
            };
            let src_rad = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_SRV { MostDetailedMip: mip - 1, MipLevels: 1, ..Default::default() },
                },
            };
            // SAFETY: live textures and valid slots.
            unsafe {
                device.CreateShaderResourceView(&self.env_importance_map, Some(&src_imp), self.cpu_handle(view_heap, base + 0));
                device.CreateShaderResourceView(&self.env_radiance_map, Some(&src_rad), self.cpu_handle(view_heap, base + 1));
            }
            uav_tex(base + 2, &self.env_importance_map, DXGI_FORMAT_R32_FLOAT, mip);
            uav_tex(base + 3, &self.env_radiance_map, DXGI_FORMAT_R16G16B16A16_FLOAT, mip);
        }

        // 100% GPU-Native Local Light Builder descriptors (`V2BuildLocalLights.hlsl`):
        // - 4-frame ring x 3 raw SRVs (`t0` live_recs, `t1` live_cols, `t2` live_shadow_tbl)
        // - ping-pong previous hash table SRVs (`t3`)
        // - ping-pong UAV tables `u0..u7` (`u2` = light_clips_gpu bound lazily when pointer changes)
        for r in 0..LOCAL_SRV_RING_SLOTS {
            let rbase = SLOT_LOCAL_SRVS_BASE + r * 3;
            for off in 0..3 {
                let null_raw = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_TYPELESS,
                    ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_SRV {
                            FirstElement: 0,
                            NumElements: 1,
                            Flags: D3D12_BUFFER_SRV_FLAG_RAW,
                            ..Default::default()
                        },
                    },
                };
                // SAFETY: null SRV descriptor at valid slot.
                unsafe { device.CreateShaderResourceView(None::<&ID3D12Resource>, Some(&null_raw), self.cpu_handle(view_heap, rbase + off)) };
            }
        }
        for p in 0..2usize {
            let srv_slot = if p == 0 { SLOT_LOCAL_PREV_HASH_0 } else { SLOT_LOCAL_PREV_HASH_1 };
            let lh_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_UNKNOWN,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: 0,
                        NumElements: LOCAL_HASH_SIZE,
                        StructureByteStride: 32,
                        ..Default::default()
                    },
                },
            };
            // SAFETY: live local hash table buffer and valid heap slot.
            unsafe { device.CreateShaderResourceView(&self.local_hash_table[p], Some(&lh_srv), self.cpu_handle(view_heap, srv_slot)) };

            let ubase = if p == 0 { SLOT_LOCAL_UAVS_0 } else { SLOT_LOCAL_UAVS_1 };
            uav_struct(ubase + 0, &self.lights_buf, MAX_BAKER_LIGHTS, std::mem::size_of::<PolymorphicLightInfo>() as u32);
            uav_struct(ubase + 1, &self.lights_ex_buf, MAX_BAKER_LIGHTS, std::mem::size_of::<PolymorphicLightInfoEx>() as u32);
            // ubase + 2 = `light_clips_gpu` bound lazily in `update_begin`
            uav_typed(ubase + 3, &self.remap_c2p, MAX_BAKER_LIGHTS + 1, DXGI_FORMAT_R32_UINT);
            uav_typed(ubase + 4, &self.remap_p2c, MAX_BAKER_LIGHTS + 1, DXGI_FORMAT_R32_UINT);
            uav_struct(ubase + 5, &self.local_hash_table[p], LOCAL_HASH_SIZE, 32);
            uav_struct(ubase + 6, &self.compact_refl_lights, COMPACT_REFL_LIGHTS_ELEMS, 16);
            uav_typed(ubase + 7, &self.local_counters, 4, DXGI_FORMAT_R32_UINT);
        }

        // Emissive-mesh GPU extractor descriptors (`SLOT_EMISSIVE_PREV_SRV_0..1`, `SLOT_EMISSIVE_UAVS_0..1`).
        for p in 0..2usize {
            let srv_slot = if p == 0 { SLOT_EMISSIVE_PREV_SRV_0 } else { SLOT_EMISSIVE_PREV_SRV_1 };
            let sh_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                Format: DXGI_FORMAT_UNKNOWN,
                ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
                Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_SRV {
                        FirstElement: 0,
                        NumElements: EMISSIVE_HASH_SIZE,
                        StructureByteStride: 16,
                        ..Default::default()
                    },
                },
            };
            // SAFETY: live stable hash buffer and valid heap slot.
            unsafe { device.CreateShaderResourceView(&self.emissive_stable_hash[p], Some(&sh_srv), self.cpu_handle(view_heap, srv_slot)) };

            let ubase = if p == 0 { SLOT_EMISSIVE_UAVS_0 } else { SLOT_EMISSIVE_UAVS_1 };
            uav_struct(ubase + 0, &self.lights_buf, MAX_BAKER_LIGHTS, std::mem::size_of::<PolymorphicLightInfo>() as u32);
            uav_struct(ubase + 1, &self.lights_ex_buf, MAX_BAKER_LIGHTS, std::mem::size_of::<PolymorphicLightInfoEx>() as u32);
            uav_typed(ubase + 2, &self.remap_c2p, MAX_BAKER_LIGHTS + 1, DXGI_FORMAT_R32_UINT);
            uav_typed(ubase + 3, &self.remap_p2c, MAX_BAKER_LIGHTS + 1, DXGI_FORMAT_R32_UINT);
            uav_struct(ubase + 4, &self.emissive_geom_hash, EMISSIVE_HASH_SIZE, 16);
            uav_struct(ubase + 5, &self.emissive_stable_hash[p], EMISSIVE_HASH_SIZE, 16);
            uav_struct(ubase + 6, &self.emissive_geom_list, EMISSIVE_MAX_TASKS, 48);
            uav_typed(ubase + 7, &self.emissive_counters, 4, DXGI_FORMAT_R32_UINT);
        }
    }

    fn write_per_res_descriptors(&self, device: &ID3D12Device, view_heap: &HostHeap) {
        let Some(ref pr) = self.per_res else { return };
        let uav_tex = |slot: u32, res: &ID3D12Resource, fmt: DXGI_FORMAT| {
            let d = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: fmt,
                ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
                },
            };
            // SAFETY: live texture and valid slot.
            unsafe { device.CreateUnorderedAccessView(res, None::<&ID3D12Resource>, Some(&d), self.cpu_handle(view_heap, slot)) };
        };
        uav_tex(SLOT_LB_UAVS + 11, &pr.feedback_total_weight, DXGI_FORMAT_R32_FLOAT);
        uav_tex(SLOT_LB_UAVS + 12, &pr.feedback_candidates, DXGI_FORMAT_R32_UINT);
        uav_tex(SLOT_LB_UAVS + 13, &pr.feedback_total_weight_scratch, DXGI_FORMAT_R32_FLOAT);
        uav_tex(SLOT_LB_UAVS + 14, &pr.feedback_candidates_scratch, DXGI_FORMAT_R32_UINT);
        uav_tex(SLOT_LB_UAVS + 15, &pr.feedback_total_weight_blended, DXGI_FORMAT_R32_FLOAT);
        uav_tex(SLOT_LB_UAVS + 16, &pr.feedback_candidates_blended, DXGI_FORMAT_R32_UINT);
        uav_tex(SLOT_LB_UAVS + 17, &pr.history_depth, DXGI_FORMAT_R32_FLOAT);
        {
            let d = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                Format: DXGI_FORMAT_R32_UINT,
                ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                    Buffer: D3D12_BUFFER_UAV {
                        FirstElement: 0,
                        NumElements: pr.local_sampling_elems,
                        ..Default::default()
                    },
                },
            };
            // SAFETY: live buffer and valid slot.
            unsafe { device.CreateUnorderedAccessView(&pr.local_sampling_buf, None::<&ID3D12Resource>, Some(&d), self.cpu_handle(view_heap, SLOT_LB_UAVS + 18)) };
        }
    }

    fn ensure_per_res(&mut self, device: &ID3D12Device, view_heap: &HostHeap, size: [u32; 2]) -> Result<(), String> {
        if self.per_res.as_ref().is_some_and(|p| p.size == size) {
            return Ok(());
        }
        let pr = PerResResources::new(device, size)?;
        self.per_res = Some(pr);
        self.per_res_gen = self.per_res_gen.wrapping_add(1).max(1);
        self.write_per_res_descriptors(device, view_heap);
        self.feedback_filled = false;
        self.last_frame_temporal_avail = false;
        Ok(())
    }

    pub(crate) fn feedback_total_weight(&self) -> Option<&ID3D12Resource> {
        self.per_res.as_ref().map(|p| &p.feedback_total_weight)
    }
    pub(crate) fn feedback_candidates(&self) -> Option<&ID3D12Resource> {
        self.per_res.as_ref().map(|p| &p.feedback_candidates)
    }
    pub(crate) fn local_sampling_buf(&self) -> Option<(&ID3D12Resource, u32)> {
        self.per_res.as_ref().map(|p| (&p.local_sampling_buf, p.local_sampling_elems))
    }
    pub(crate) fn analytic_light_offset(&self) -> u32 {
        self.current_ctrl.envmap_quad_node_count
    }
    pub(crate) fn analytic_light_count(&self) -> u32 {
        self.current_ctrl.analytic_light_count
    }
    pub(crate) fn total_light_count(&self) -> u32 {
        self.current_ctrl.total_light_count
    }

    /// Rebuilds the 1024x1024 octahedral `EnvImportanceMap` + `EnvRadianceMap` 11-mip pyramids from
    /// GTA VI's live sky cubemap (`t_EnvironmentMap`). Runs on first frame, whenever the cubemap
    /// resource changes, and periodically every 4 frames to track dynamic clouds/time-of-day.
    pub(crate) fn update_env_map(
        &mut self,
        list: &HostList,
        device: &ID3D12Device,
        view_heap: &HostHeap,
        view_heap_ptr: usize,
        sky_cube: &ID3D12Resource,
        frame_index: u64,
    ) -> bool {
        use windows::core::Interface;
        if !self.ensure_heap_slice(device, view_heap, view_heap_ptr) {
            return false;
        }
        let cube_ptr = sky_cube.as_raw() as usize;
        if self.env_baked_once && cube_ptr == self.last_env_cube_ptr && frame_index.saturating_sub(self.last_env_bake_frame) < 4 {
            return false;
        }
        self.last_env_cube_ptr = cube_ptr;
        self.last_env_bake_frame = frame_index;
        self.env_baked_once = true;

        // SAFETY: live cubemap texture.
        let cdesc = unsafe { sky_cube.GetDesc() };
        let srv_fmt = match cdesc.Format {
            DXGI_FORMAT_R16G16B16A16_TYPELESS => DXGI_FORMAT_R16G16B16A16_FLOAT,
            DXGI_FORMAT_R11G11B10_FLOAT => DXGI_FORMAT_R11G11B10_FLOAT,
            DXGI_FORMAT_R32G32B32A32_TYPELESS => DXGI_FORMAT_R32G32B32A32_FLOAT,
            DXGI_FORMAT_R8G8B8A8_TYPELESS => DXGI_FORMAT_R8G8B8A8_UNORM,
            f => f,
        };
        let cube_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
            Format: srv_fmt,
            ViewDimension: D3D12_SRV_DIMENSION_TEXTURECUBE,
            Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
            Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                TextureCube: D3D12_TEXCUBE_SRV {
                    MostDetailedMip: 0,
                    MipLevels: u32::from(cdesc.MipLevels.max(1)),
                    ResourceMinLODClamp: 0.0,
                },
            },
        };
        // SAFETY: live sky cubemap and valid slot in `view_heap`.
        unsafe { device.CreateShaderResourceView(sky_cube, Some(&cube_srv), self.cpu_handle(view_heap, SLOT_ENV_CUBE_SRV)) };

        let samples_x = 4u32;
        let samples_y = ENV_IMP_SAMPLES_PER_PIXEL / samples_x;
        let consts = EnvMapImportanceSamplingBakerConstants {
            source_cube_dim: cdesc.Width as u32,
            source_cube_mip_count: u32::from(cdesc.MipLevels.max(1)),
            sample_index: frame_index as u32,
            padding1: 0,
            importance_map_dim: [ENV_IMP_DIM, ENV_IMP_DIM],
            importance_map_dim_in_samples: [ENV_IMP_DIM * samples_x, ENV_IMP_DIM * samples_y],
            importance_map_num_samples: [samples_x, samples_y],
            importance_map_inv_samples: 1.0 / ((samples_x * samples_y) as f32),
            importance_map_base_mip: ENV_IMP_MIPS - 1,
        };

        // SAFETY: open command list with `view_heap` already bound; resources kept alive for execution.
        unsafe {
            // Transition mip 0 to UAV for `BuildMIPDescentImportanceMapCS`.
            super::bridge::emit_enhanced_from_legacy(list, &[
                transition_sub(&self.env_importance_map, 0, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition_sub(&self.env_radiance_map, 0, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ]);
            list.raw().SetComputeRootSignature(&self.env_imp_rs);
            list.raw().SetPipelineState(&self.pso_env_imp);
            list.raw().SetComputeRoot32BitConstants(0, 12, (&raw const consts).cast(), 0);
            list.raw().SetComputeRootDescriptorTable(1, self.gpu_handle(view_heap, SLOT_ENV_CUBE_SRV));
            list.raw().SetComputeRootDescriptorTable(2, self.gpu_handle(view_heap, SLOT_ENV_IMP_UAVS));
            let g0 = ENV_IMP_DIM.div_ceil(16);
            list.raw().Dispatch(g0, g0, 1);

            // Downsample mips 1..10: transition mip `m-1` UAV->SRV, mip `m` SRV->UAV, dispatch 2x2 box filter.
            list.raw().SetComputeRootSignature(&self.env_mip_rs);
            list.raw().SetPipelineState(&self.pso_env_mip);
            for mip in 1..ENV_IMP_MIPS {
                let dst_dim = (ENV_IMP_DIM >> mip).max(1);
                let base = SLOT_ENV_MIP_BASE + (mip - 1) * 4;
                super::bridge::emit_enhanced_from_legacy(list, &[
                    transition_sub(&self.env_importance_map, mip - 1, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                    transition_sub(&self.env_radiance_map, mip - 1, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                    transition_sub(&self.env_importance_map, mip, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                    transition_sub(&self.env_radiance_map, mip, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                ]);
                let c = [dst_dim, 0u32, 0u32, 0u32];
                list.raw().SetComputeRoot32BitConstants(0, 4, c.as_ptr().cast(), 0);
                list.raw().SetComputeRootDescriptorTable(1, self.gpu_handle(view_heap, base + 0));
                list.raw().SetComputeRootDescriptorTable(2, self.gpu_handle(view_heap, base + 2));
                let g = dst_dim.div_ceil(8);
                list.raw().Dispatch(g, g, 1);
            }
            // Transition final mip (`ENV_IMP_MIPS - 1`) UAV->SRV so all 11 mips are in NON_PIXEL_SHADER_RESOURCE.
            let last_mip = ENV_IMP_MIPS - 1;
            super::bridge::emit_enhanced_from_legacy(list, &[
                transition_sub(&self.env_importance_map, last_mip, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                transition_sub(&self.env_radiance_map, last_mip, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            ]);
        }
        list.keep(sky_cube);
        list.keep(&self.env_importance_map);
        list.keep(&self.env_radiance_map);
        true
    }

    /// Ensures `emissive_geom_hash` (`t65`) is in `NON_PIXEL_SHADER_RESOURCE` state before any
    /// path-tracer or ReSTIR PT pass reads `t_EmissiveGeomHash`.
    pub(crate) fn ensure_emissive_hash_srv(&mut self, list: &HostList) {
        if !self.emissive_hash_in_srv {
            // SAFETY: open command list; `emissive_geom_hash` is live and currently in UNORDERED_ACCESS.
            unsafe {
                super::bridge::emit_enhanced_from_legacy(list, &[transition(
                    &self.emissive_geom_hash,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )]);
            }
            self.emissive_hash_in_srv = true;
        }
        list.keep(&self.emissive_geom_hash);
    }

    fn ensure_emissive_hash_uav(&mut self, list: &HostList) {
        if self.emissive_hash_in_srv {
            // SAFETY: open command list; `emissive_geom_hash` is live and currently in NON_PIXEL_SHADER_RESOURCE.
            unsafe {
                super::bridge::emit_enhanced_from_legacy(list, &[transition(
                    &self.emissive_geom_hash,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
            }
            self.emissive_hash_in_srv = false;
        }
    }

    /// Transitions path-tracer-sampled light buffers between UAV (baker writes) and SRV (path tracer reads).
    pub(crate) fn transition_for_path_tracer(&mut self, list: &HostList) {
        self.ensure_emissive_hash_srv(list);
        if self.pt_srvs_in_srv_state {
            return;
        }
        let Some(ref pr) = self.per_res else { return };
        // SAFETY: open command list; all resources are live and currently in UNORDERED_ACCESS.
        unsafe {
            super::bridge::emit_enhanced_from_legacy(list, &[
                transition(&self.control_buf, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                transition(&self.lights_buf, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                transition(&self.lights_ex_buf, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                transition(&self.proxy_counters, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                transition(&self.proxy_indices, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                transition(&pr.local_sampling_buf, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                transition(&self.env_lookup_map, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                transition(&self.light_weights_boost, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            ]);
        }
        self.pt_srvs_in_srv_state = true;
    }

    fn transition_for_baker(&mut self, list: &HostList) {
        if !self.pt_srvs_in_srv_state {
            return;
        }
        let Some(ref pr) = self.per_res else { return };
        // SAFETY: open command list; all resources are live and currently in NON_PIXEL_SHADER_RESOURCE.
        unsafe {
            super::bridge::emit_enhanced_from_legacy(list, &[
                transition(&self.control_buf, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&self.lights_buf, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&self.lights_ex_buf, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&self.proxy_counters, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&self.proxy_indices, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&pr.local_sampling_buf, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&self.env_lookup_map, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(&self.light_weights_boost, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ]);
        }
        self.pt_srvs_in_srv_state = false;
    }

    pub(crate) fn last_env_qt_scale(&self) -> f32 {
        self.last_env_qt_scale
    }

    fn bind_lb(&self, list: &HostList, view_heap: &HostHeap) {
        let scale_bits = self.env_weight_scale.to_bits();
        // SAFETY: open command list with `view_heap` already bound and live root signature.
        unsafe {
            list.raw().SetComputeRootSignature(&self.lb_rs);
            list.raw().SetComputeRootDescriptorTable(0, self.gpu_handle(view_heap, SLOT_LB_UAVS));
            list.raw().SetComputeRootDescriptorTable(1, self.gpu_handle(view_heap, SLOT_LB_NULL_SRVS));
            list.raw().SetComputeRootDescriptorTable(2, self.gpu_handle(view_heap, SLOT_LB_SRVS));
            list.raw().SetComputeRootDescriptorTable(3, self.gpu_handle(view_heap, SLOT_LB_DBG_UAVS));
            list.raw().SetComputeRoot32BitConstant(4, scale_bits, 0);
        }
    }

    /// Upstream `LightsBaker::UpdateBegin`:
    /// Builds 2,812 adaptive envmap quads + Sun (`[2812]`) + 2,048 100%-GPU Frame-N GTA VI local
    /// lights (`[2813..4861]`) + distant 92B LOD lights (`[4861..]`) + 4,096 GPU emissive triangles,
    /// with O(1) GPU ping-pong temporal remap and zero GPU->CPU local-light readback.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update_begin(
        &mut self,
        list: &HostList,
        device: &ID3D12Device,
        view_heap: &HostHeap,
        view_heap_ptr: usize,
        render_size: [u32; 2],
        view_proj: &[[f32; 4]; 4],
        env_params: LightsBakerEnvMapParams,
        s48_rep_scale: f32,
        env_updated: bool,
        nee_mode: NeeMode,
        sun_light: (PolymorphicLightInfo, PolymorphicLightInfoEx, u64),
        lod_lights: &[PolymorphicLightInfo],
        lod_lights_ex: &[PolymorphicLightInfoEx],
        lod_hashes: &[u64],
        gpu_local: GpuLocalLightArgs,
        lod_clips_upload: &ID3D12Resource,
        lod_clips_upload_off: u64,
        lod_clips_count: u32,
        light_clips_gpu: &ID3D12Resource,
        frozen_live_lights: Option<(
            &super::frame_inputs::BufferSlice,
            &super::frame_inputs::BufferSlice,
            Option<&super::frame_inputs::BufferSlice>,
        )>,
        emissive_args: Option<EmissiveExtractArgs>,
        frame_index: u64,
    ) -> Result<(), String> {
        if !self.ensure_heap_slice(device, view_heap, view_heap_ptr) {
            return Err("LightsBaker: failed to allocate persistent view_heap slice".to_owned());
        }
        self.transition_for_baker(list);
        self.ensure_per_res(device, view_heap, render_size)?;
        let (pr_tile_dims, pr_blended_dims, pr_fb_weight, pr_fb_cands) = {
            let pr = self.per_res.as_ref().unwrap();
            (
                pr.tile_dims,
                pr.blended_dims,
                pr.feedback_total_weight.clone(),
                pr.feedback_candidates.clone(),
            )
        };

        self.ping = !self.ping;
        self.prev_local_jitter = self.local_jitter;
        // Upstream R2 low-discrepancy jitter sequence (`LightsBaker::UpdateLocalJitter`).
        if self.update_counter.is_multiple_of(1024) {
            self.local_jitter_f = [0.0, 0.0];
        }
        const G: f32 = 1.324_718;
        self.local_jitter_f[0] = (self.local_jitter_f[0] + 1.0 / G).fract();
        self.local_jitter_f[1] = (self.local_jitter_f[1] + 1.0 / (G * G)).fract();
        self.local_jitter = [
            ((self.local_jitter_f[0] * LOCAL_TILE_SIZE as f32) as u32).min(LOCAL_TILE_SIZE - 1),
            ((self.local_jitter_f[1] * LOCAL_TILE_SIZE as f32) as u32).min(LOCAL_TILE_SIZE - 1),
        ];
        self.update_counter = self.update_counter.wrapping_add(1);

        let is_neeat = nee_mode == NeeMode::NeeAt;
        let last_fb_avail = is_neeat && self.feedback_filled;
        let last_local_avail = is_neeat && self.last_frame_temporal_avail && last_fb_avail;

        let extract_enabled = emissive_nee_enabled() && emissive_args.is_some();
        let max_lod = (MAX_BAKER_LIGHTS - LOD_LIGHT_OFFSET - MAX_EMISSIVE_TRIS) as usize;
        let lod_count = lod_lights.len().min(lod_lights_ex.len()).min(max_lod);
        let analytic_count = 1u32 + GPU_LOCAL_LIGHT_COUNT + lod_count as u32;
        let tri_offset = LOD_LIGHT_OFFSET + lod_count as u32;
        let tri_count = if extract_enabled { MAX_EMISSIVE_TRIS } else { 0 };
        let total_lights = tri_offset + tri_count;
        let prev_historic_total = self.historic_total_light_count;
        let prev_tri_offset = self.prev_tri_offset;

        // Build exact upstream `NEEAT::ControlData`.
        let mut ctrl = NeeatControlData {
            total_light_count: total_lights,
            envmap_quad_node_count: ENVMAP_QT_TOTAL_NODES,
            analytic_light_count: analytic_count,
            triangle_light_count: tri_count,
            sampling_proxy_count: 0,
            historic_total_light_count: self.historic_total_light_count,
            last_frame_temporal_feedback_available: u32::from(last_fb_avail),
            last_frame_local_samples_available: u32::from(last_local_avail),
            proxy_build_task_count: 0,
            weights_sum_uint: 0,
            importance_sampling_type: nee_mode as u32,
            clustered_triangle_count: 0,
            temporal_feedback_required: u32::from(is_neeat),
            total_max_feedback_count: if last_fb_avail {
                render_size[0].div_ceil(LLB_THREADS_2D)
                    * render_size[1].div_ceil(LLB_THREADS_2D)
                    * LLB_THREADS_2D
                    * LLB_THREADS_2D
            } else {
                0
            },
            global_feedback_use_weight: if last_fb_avail { 0.35 } else { 0.0 },
            local_to_global_sample_ratio: if last_fb_avail { 0.65 } else { 0.0 },
            tile_buffer_height: pr_tile_dims[1],
            screen_space_vs_world_space_threshold: 0.025,
            local_sampling_resolution: pr_tile_dims,
            local_sampling_tile_jitter: self.local_jitter,
            local_sampling_tile_jitter_prev: self.prev_local_jitter,
            valid_feedback_count: 0,
            dbg_freeze_feedback: 0,
            light_cluster_count: 0,
            active_light_cluster_count: 0,
            baker_constants: LightsBakerConstants {
                distant_vs_local_relative_importance: if env_params.enabled > 0.5 { 0.000008 } else { 0.0 },
                env_map_importance_map_mip_count: if env_params.enabled > 0.5 { ENV_IMP_MIPS } else { 0 },
                env_map_importance_map_resolution: if env_params.enabled > 0.5 { ENV_IMP_DIM } else { 0 },
                triangle_light_task_count: 0,
                feedback_resolution: render_size,
                blended_feedback_resolution: pr_blended_dims,
                mouse_cursor_pos: [0, 0],
                prev_over_current_viewport_size: [1.0, 1.0],
                debug_draw_type: 0,
                debug_draw_tile_lights: 0,
                update_counter: self.update_counter,
                debug_draw_frustum: 0,
                importance_boost_intensity_delta: 0.0,
                importance_boost_frustum_mul: 0.0,
                importance_boost_frustum_fade_distance: 10.0,
                light_cluster_brightness_exponent: 0.5,
                scene_camera_pos: [0.0, 0.0, 0.0],
                scene_average_contents_distance: 10.0,
                depth_disocclusion_threshold: 1.5,
                enable_motion_reprojection: u32::from(last_local_avail),
                reservoir_history_dropoff: 0.005,
                enable_light_clusters: 0,
                current_weights_buffer_offset: if self.ping { 0 } else { WEIGHTS_HALF },
                historic_weights_buffer_offset: if self.ping { WEIGHTS_HALF } else { 0 },
                light_cluster_lod_exponent: 2.0,
                light_cluster_lod_multiplier: 3000.0,
                frustum_planes: extract_frustum_planes(view_proj),
                frustum_corners: [[0.0; 4]; 8],
                env_map_params: env_params,
            },
        };
        let _ = &mut ctrl;
        self.historic_total_light_count = total_lights;
        self.prev_tri_offset = tri_offset;
        self.last_frame_temporal_avail = last_fb_avail;
        self.current_ctrl = ctrl;

        let was_baked_once = self.env_qt_baked_once;
        let env_scale = env_params.color_multiplier[0];
        let env_scale_changed = self.last_env_qt_scale <= 0.0
            || env_scale > self.last_env_qt_scale * 2.0
            || env_scale < self.last_env_qt_scale * 0.5;
        let rebuild_env_qt = env_updated || !was_baked_once || env_scale_changed;
        if rebuild_env_qt {
            self.env_qt_baked_once = true;
            self.last_env_qt_scale = env_scale;
        }
        let s48_clean = if s48_rep_scale.is_finite() && s48_rep_scale > 0.0 { s48_rep_scale } else { 1.0 };
        self.env_weight_scale = if self.last_env_qt_scale > 1e-6 {
            ((env_scale / self.last_env_qt_scale) * s48_clean).clamp(0.01, 100.0)
        } else {
            s48_clean.clamp(0.01, 100.0)
        };

        let ring = (frame_index as usize) % RING_SLOTS;
        let slot_base = (ring as u64) * UPLOAD_SLOT_BYTES;
        let total_n = total_lights as usize;
        let env_n = ENVMAP_QT_TOTAL_NODES as usize;

        self.curr_analytic_hashes.clear();
        self.c2p_scratch.clear();
        self.c2p_scratch.resize(total_n, NEEAT_INVALID_LIGHT_INDEX);
        let p2c_len = total_n.max(ctrl.historic_total_light_count as usize).min(MAX_BAKER_LIGHTS as usize).max(1);
        self.p2c_scratch.clear();
        self.p2c_scratch.resize(p2c_len, NEEAT_INVALID_LIGHT_INDEX);
        if (!env_updated && was_baked_once) && last_fb_avail {
            for i in 0..env_n.min(p2c_len) {
                self.c2p_scratch[i] = i as u32;
                self.p2c_scratch[i] = i as u32;
            }
        }
        // Sun sits at fixed `SUN_LIGHT_SLOT` (`2812`).
        {
            let sun_h = sun_light.2;
            if sun_h != 0 {
                if let Some(&past_idx) = self.prev_analytic_hashes.get(&sun_h)
                    && (past_idx as usize) < self.p2c_scratch.len()
                {
                    self.c2p_scratch[SUN_LIGHT_SLOT as usize] = past_idx;
                    self.p2c_scratch[past_idx as usize] = SUN_LIGHT_SLOT;
                }
                self.curr_analytic_hashes.insert(sun_h, SUN_LIGHT_SLOT);
            }
        }
        // Distant 92B LOD lights sit at `[LOD_LIGHT_OFFSET .. LOD_LIGHT_OFFSET + lod_count)`.
        for i in 0..lod_count {
            let cur_idx = LOD_LIGHT_OFFSET + i as u32;
            let h = lod_hashes.get(i).copied().unwrap_or(i as u64);
            if let Some(&past_idx) = self.prev_analytic_hashes.get(&h)
                && (past_idx as usize) < self.p2c_scratch.len()
            {
                self.c2p_scratch[cur_idx as usize] = past_idx;
                self.p2c_scratch[past_idx as usize] = cur_idx;
            }
            self.curr_analytic_hashes.insert(h, cur_idx);
        }
        std::mem::swap(&mut self.prev_analytic_hashes, &mut self.curr_analytic_hashes);

        let ctrl_bytes = std::mem::size_of::<NeeatControlData>();
        let li_stride = std::mem::size_of::<PolymorphicLightInfo>();
        let lx_stride = std::mem::size_of::<PolymorphicLightInfoEx>();
        let c2p_bytes = total_n * 4;
        let p2c_bytes = self.p2c_scratch.len() * 4;
        // Upload Sun at offset 0 of upload light region, and LOD lights right after (`+1` element).
        // SAFETY: `upload_ptr` is mapped for `RING_SLOTS * UPLOAD_SLOT_BYTES`; all slices fit strictly inside their sub-ranges.
        unsafe {
            let base = self.upload_ptr.add(slot_base as usize);
            std::ptr::copy_nonoverlapping((&raw const ctrl).cast::<u8>(), base.add(UPLOAD_CTRL_OFFSET as usize), ctrl_bytes);
            let dst_l = base.add(UPLOAD_LIGHTS_OFFSET as usize).cast::<PolymorphicLightInfo>();
            let dst_lx = base.add(UPLOAD_LIGHTS_EX_OFFSET as usize).cast::<PolymorphicLightInfoEx>();
            *dst_l = sun_light.0;
            *dst_lx = sun_light.1;
            if lod_count > 0 {
                std::ptr::copy_nonoverlapping(lod_lights.as_ptr(), dst_l.add(1), lod_count);
                std::ptr::copy_nonoverlapping(lod_lights_ex.as_ptr(), dst_lx.add(1), lod_count);
            }
            std::ptr::copy_nonoverlapping(
                self.c2p_scratch.as_ptr().cast::<u8>(),
                base.add(UPLOAD_REMAP_C2P_OFFSET as usize),
                c2p_bytes,
            );
            std::ptr::copy_nonoverlapping(
                self.p2c_scratch.as_ptr().cast::<u8>(),
                base.add(UPLOAD_REMAP_P2C_OFFSET as usize),
                p2c_bytes,
            );
        }

        let local_srv_slot = SLOT_LOCAL_SRVS_BASE + ((frame_index as u32) % LOCAL_SRV_RING_SLOTS) * 3;
        // Lazily bind `u2` (`light_clips_gpu`) UAV into BOTH ping-pong UAV tables when pointer changes.
        {
            use windows::core::Interface;
            let cg_ptr = light_clips_gpu.as_raw() as usize;
            if cg_ptr != self.last_clips_gpu_ptr {
                let d = D3D12_UNORDERED_ACCESS_VIEW_DESC {
                    Format: DXGI_FORMAT_UNKNOWN,
                    ViewDimension: D3D12_UAV_DIMENSION_BUFFER,
                    Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
                        Buffer: D3D12_BUFFER_UAV {
                            FirstElement: 0,
                            NumElements: super::resources::MAX_V2_LIGHTS as u32,
                            StructureByteStride: std::mem::size_of::<RageLightClipData>() as u32,
                            ..Default::default()
                        },
                    },
                };
                // SAFETY: live light_clips_gpu and valid heap slots.
                unsafe {
                    device.CreateUnorderedAccessView(
                        light_clips_gpu,
                        None::<&ID3D12Resource>,
                        Some(&d),
                        self.cpu_handle(view_heap, SLOT_LOCAL_UAVS_0 + 2),
                    );
                    device.CreateUnorderedAccessView(
                        light_clips_gpu,
                        None::<&ID3D12Resource>,
                        Some(&d),
                        self.cpu_handle(view_heap, SLOT_LOCAL_UAVS_1 + 2),
                    );
                }
                self.last_clips_gpu_ptr = cg_ptr;
            }
            if let Some((lr, lc, lst)) = frozen_live_lights {
                super::execute::write_raw_srv(device, &lr.resource, lr.offset, lr.size, self.cpu_handle(view_heap, local_srv_slot + 0));
                super::execute::write_raw_srv(device, &lc.resource, lc.offset, lc.size, self.cpu_handle(view_heap, local_srv_slot + 1));
                list.keep(&lr.resource);
                list.keep(&lc.resource);
                if let Some(st) = lst {
                    super::execute::write_raw_srv(device, &st.resource, st.offset, st.size, self.cpu_handle(view_heap, local_srv_slot + 2));
                    list.keep(&st.resource);
                }
            }
        }

        let prefilter_gx = render_size[0].div_ceil(PREPROCESS_BLOCK_INNER);
        let prefilter_gy = render_size[1].div_ceil(PREPROCESS_BLOCK_INNER);

        // SAFETY: open command list; all buffers are live and kept on `list`.
        unsafe {
            // 0. Upload `ControlData` first.
            super::bridge::emit_enhanced_from_legacy(list, &[transition(
                &self.control_buf,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
            list.raw().CopyBufferRegion(&self.control_buf, 0, &self.upload_buf, slot_base + UPLOAD_CTRL_OFFSET, ctrl_bytes as u64);
            super::bridge::emit_enhanced_from_legacy(list, &[transition(
                &self.control_buf,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )]);

            self.bind_lb(list, view_heap);

            // Group 1: reads only previous frame's state.
            if rebuild_env_qt {
                list.raw().SetPipelineState(&self.pso_env_subdivide_base);
                list.raw().Dispatch(1, 1, 1);
            }

            if last_fb_avail {
                list.raw().SetPipelineState(&self.pso_prefilter_a);
                list.raw().Dispatch(prefilter_gx, prefilter_gy, 1);
            }

            list.raw().SetPipelineState(&self.pso_reset_proxy_counters);
            list.raw().Dispatch((total_lights + 1).div_ceil(LLB_THREADS_1D), 1, 1);

            if rebuild_env_qt {
                let hist_max = ctrl.historic_total_light_count.max(total_lights);
                if hist_max > 0 {
                    list.raw().SetPipelineState(&self.pso_reset_past_to_current);
                    list.raw().Dispatch(hist_max.div_ceil(LLB_THREADS_1D), 1, 1);
                }

                list.raw().SetPipelineState(&self.pso_env_backup_past);
                list.raw().Dispatch(ENVMAP_QT_TOTAL_NODES.div_ceil(LLB_THREADS_1D), 1, 1);
            }

            // Copy Sun (`[2812]`), distant 92B LOD lights (`[4861..]`), and base remap tables (`c2p`/`p2c`).
            super::bridge::emit_enhanced_from_legacy(list, &[
                transition(&self.lights_buf, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST),
                transition(&self.lights_ex_buf, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST),
                transition(&self.remap_c2p, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST),
                transition(&self.remap_p2c, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST),
            ]);
            // Sun at slot 2812 (1 element)
            list.raw().CopyBufferRegion(
                &self.lights_buf,
                u64::from(SUN_LIGHT_SLOT) * (li_stride as u64),
                &self.upload_buf,
                slot_base + UPLOAD_LIGHTS_OFFSET,
                li_stride as u64,
            );
            list.raw().CopyBufferRegion(
                &self.lights_ex_buf,
                u64::from(SUN_LIGHT_SLOT) * (lx_stride as u64),
                &self.upload_buf,
                slot_base + UPLOAD_LIGHTS_EX_OFFSET,
                lx_stride as u64,
            );
            // Distant 92B LOD lights at `[LOD_LIGHT_OFFSET ..]`
            if lod_count > 0 {
                list.raw().CopyBufferRegion(
                    &self.lights_buf,
                    u64::from(LOD_LIGHT_OFFSET) * (li_stride as u64),
                    &self.upload_buf,
                    slot_base + UPLOAD_LIGHTS_OFFSET + (li_stride as u64),
                    (lod_count * li_stride) as u64,
                );
                list.raw().CopyBufferRegion(
                    &self.lights_ex_buf,
                    u64::from(LOD_LIGHT_OFFSET) * (lx_stride as u64),
                    &self.upload_buf,
                    slot_base + UPLOAD_LIGHTS_EX_OFFSET + (lx_stride as u64),
                    (lod_count * lx_stride) as u64,
                );
            }
            list.raw().CopyBufferRegion(&self.remap_c2p, 0, &self.upload_buf, slot_base + UPLOAD_REMAP_C2P_OFFSET, c2p_bytes as u64);
            list.raw().CopyBufferRegion(&self.remap_p2c, 0, &self.upload_buf, slot_base + UPLOAD_REMAP_P2C_OFFSET, p2c_bytes as u64);

            // Copy distant 92B LOD light clips into `light_clips_gpu[512..]`.
            if lod_clips_count > 0 {
                let clip_stride = std::mem::size_of::<RageLightClipData>() as u64;
                super::bridge::emit_enhanced_from_legacy(list, &[transition(
                    light_clips_gpu,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                )]);
                list.raw().CopyBufferRegion(
                    light_clips_gpu,
                    u64::from(GPU_LOCAL_SLOTS) * clip_stride,
                    lod_clips_upload,
                    lod_clips_upload_off,
                    u64::from(lod_clips_count) * clip_stride,
                );
                super::bridge::emit_enhanced_from_legacy(list, &[transition(
                    light_clips_gpu,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
            } else {
                super::bridge::emit_enhanced_from_legacy(list, &[transition(
                    light_clips_gpu,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                )]);
            }

            // Transition LightsBaker buffers back to UAV + prepare ping-pong local hash tables & compact_refl_lights.
            self.local_hash_ping = !self.local_hash_ping;
            let curr_lh = usize::from(self.local_hash_ping);
            let prev_lh = 1 - curr_lh;
            let mut build_barriers: Vec<D3D12_RESOURCE_BARRIER> = Vec::with_capacity(12);
            build_barriers.push(transition(&self.lights_buf, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS));
            build_barriers.push(transition(&self.lights_ex_buf, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS));
            build_barriers.push(transition(&self.remap_c2p, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS));
            build_barriers.push(transition(&self.remap_p2c, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS));
            if self.local_hash_in_srv[curr_lh] {
                build_barriers.push(transition(
                    &self.local_hash_table[curr_lh],
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                ));
                self.local_hash_in_srv[curr_lh] = false;
            }
            if !self.local_hash_in_srv[prev_lh] {
                build_barriers.push(transition(
                    &self.local_hash_table[prev_lh],
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                ));
                self.local_hash_in_srv[prev_lh] = true;
            }
            if self.compact_refl_in_srv {
                build_barriers.push(transition(
                    &self.compact_refl_lights,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                ));
                self.compact_refl_in_srv = false;
            }
            build_barriers.push(uav_barrier(&self.scratch_buf));
            build_barriers.push(uav_barrier(&self.scratch_list));
            build_barriers.push(uav_barrier(&self.proxy_counters));
            build_barriers.push(uav_barrier(&pr_fb_weight));
            build_barriers.push(uav_barrier(&pr_fb_cands));
            super::bridge::emit_enhanced_from_legacy(list, &build_barriers);

            // 100% GPU-Native Zero-Readback Frame-N Local Light Builder (`V2BuildLocalLights.hlsl`):
            // Builds all 512 GTA VI local light slots (up to 2,048 sub-lights), 512 `RageLightClipData`,
            // O(1) GPU ping-pong `c2p`/`p2c`, compacted Glass/Water/Distant reflection lists (`t66`),
            // and exact 2.0 m LOD light deduplication directly on the GPU BEFORE `ComputeWeights`!
            let build_flags: u32 = u32::from(gpu_local.has_live_recs)
                | (u32::from(gpu_local.has_shadow_tbl) << 1)
                | (u32::from(gpu_local.has_live_recs && self.local_has_prev && last_fb_avail) << 2)
                | (u32::from(gpu_local.cam_is_moving) << 3);
            let build_consts: [u32; 16] = [
                GPU_LOCAL_LIGHT_OFFSET,
                GPU_LOCAL_SLOTS,
                LOD_LIGHT_OFFSET,
                lod_count as u32,
                gpu_local.eye_world[0].to_bits(),
                gpu_local.eye_world[1].to_bits(),
                gpu_local.eye_world[2].to_bits(),
                gpu_local.pre_exp.to_bits(),
                gpu_local.live_eye_delta[0].to_bits(),
                gpu_local.live_eye_delta[1].to_bits(),
                gpu_local.live_eye_delta[2].to_bits(),
                build_flags,
                prev_historic_total,
                0u32, // g_LocalClipOffset
                0u32,
                0u32,
            ];
            let prev_lh_srv_slot = if prev_lh == 0 { SLOT_LOCAL_PREV_HASH_0 } else { SLOT_LOCAL_PREV_HASH_1 };
            let curr_lh_uav_slot = if curr_lh == 0 { SLOT_LOCAL_UAVS_0 } else { SLOT_LOCAL_UAVS_1 };

            super::bridge::cardzone_own(list, "layer: RTXPT v2 BuildLocalLights");
            list.raw().SetComputeRootSignature(&self.build_local_lights_rs);
            list.raw().SetComputeRoot32BitConstants(0, 16, build_consts.as_ptr().cast(), 0);
            list.raw().SetComputeRootDescriptorTable(1, self.gpu_handle(view_heap, local_srv_slot));
            list.raw().SetComputeRootDescriptorTable(2, self.gpu_handle(view_heap, prev_lh_srv_slot));
            list.raw().SetComputeRootDescriptorTable(3, self.gpu_handle(view_heap, curr_lh_uav_slot));

            // Pass 0: Clear current hash table, counters, active positions, and 2,048 local light slots.
            list.raw().SetPipelineState(&self.pso_local_clear);
            list.raw().Dispatch(LOCAL_HASH_SIZE.div_ceil(64), 1, 1);
            super::bridge::emit_enhanced_from_legacy(list, &[
                uav_barrier(&self.local_hash_table[curr_lh]),
                uav_barrier(&self.local_counters),
                uav_barrier(&self.lights_buf),
                uav_barrier(&self.lights_ex_buf),
                uav_barrier(&self.remap_c2p),
                uav_barrier(&self.compact_refl_lights),
            ]);

            // Pass 1: Build all Frame-N 512B local lights, clips, temporal remap, and reflection lists.
            if gpu_local.has_live_recs {
                list.raw().SetPipelineState(&self.pso_local_build);
                list.raw().Dispatch(GPU_LOCAL_SLOTS.div_ceil(64), 1, 1);
                super::bridge::emit_enhanced_from_legacy(list, &[
                    uav_barrier(&self.lights_buf),
                    uav_barrier(&self.lights_ex_buf),
                    uav_barrier(light_clips_gpu),
                    uav_barrier(&self.remap_c2p),
                    uav_barrier(&self.remap_p2c),
                    uav_barrier(&self.compact_refl_lights),
                    uav_barrier(&self.local_counters),
                ]);
                self.local_has_prev = true;
            } else {
                self.local_has_prev = false;
            }

            // Pass 2: Publish compacted counts and deduplicate 92B LOD lights within 2.0 m of active 512B lights.
            list.raw().SetPipelineState(&self.pso_local_finalize);
            list.raw().Dispatch((lod_count as u32).max(1).div_ceil(64), 1, 1);
            super::bridge::emit_enhanced_from_legacy(list, &[
                uav_barrier(&self.lights_buf),
                uav_barrier(&self.remap_c2p),
                transition(light_clips_gpu, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                transition(&self.compact_refl_lights, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            ]);
            self.compact_refl_in_srv = true;
            list.keep(&self.local_hash_table[0]);
            list.keep(&self.local_hash_table[1]);
            list.keep(&self.compact_refl_lights);
            list.keep(&self.local_counters);
            super::bridge::cardzone_own(list, "layer: RTXPT v2 LightsBakerBegin");
            self.bind_lb(list, view_heap);

            // GPU Emissive-Mesh Direct NEE-AT Extractor: runs right BEFORE `ComputeWeights` so
            // extracted `kTriangle` lights (`IesProfileIndex == 0`, exact BSDF-vs-NEE MIS) participate
            // in NEE-AT weights, global/local proxies, and GPU ping-pong temporal feedback!
            if let Some(ea) = emissive_args {
                self.ensure_emissive_hash_uav(list);
                self.emissive_stable_ping = !self.emissive_stable_ping;
                let curr_s = usize::from(self.emissive_stable_ping);
                let prev_s = 1 - curr_s;
                let mut st_barriers: Vec<D3D12_RESOURCE_BARRIER> = Vec::with_capacity(2);
                if self.emissive_stable_in_srv[curr_s] {
                    st_barriers.push(transition(
                        &self.emissive_stable_hash[curr_s],
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                    ));
                    self.emissive_stable_in_srv[curr_s] = false;
                }
                if !self.emissive_stable_in_srv[prev_s] {
                    st_barriers.push(transition(
                        &self.emissive_stable_hash[prev_s],
                        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    ));
                    self.emissive_stable_in_srv[prev_s] = true;
                }
                if !st_barriers.is_empty() {
                    super::bridge::emit_enhanced_from_legacy(list, &st_barriers);
                }

                let extract_flags: u32 = 1u32 // hasSidecar
                    | (u32::from(ea.has_entity_emissive) << 1)
                    | (u32::from(extract_enabled) << 2)
                    | (u32::from(extract_enabled && self.emissive_has_prev && last_fb_avail) << 3);
                let em_consts: [u32; 16] = [
                    ea.inst_count.min(16_384),
                    tri_offset,
                    tri_count,
                    ea.pre_exp.to_bits(),
                    ea.em_stride,
                    ea.em_shift_bytes,
                    ea.view_heap_limit,
                    extract_flags,
                    gpu_local.eye_world[0].to_bits(),
                    gpu_local.eye_world[1].to_bits(),
                    gpu_local.eye_world[2].to_bits(),
                    prev_historic_total,
                    prev_tri_offset,
                    0,
                    0,
                    0,
                ];
                let prev_srv_slot = if prev_s == 0 { SLOT_EMISSIVE_PREV_SRV_0 } else { SLOT_EMISSIVE_PREV_SRV_1 };
                let uav_slot = if curr_s == 0 { SLOT_EMISSIVE_UAVS_0 } else { SLOT_EMISSIVE_UAVS_1 };

                super::bridge::cardzone_own(list, "layer: RTXPT v2 EmissiveExtract");
                list.raw().SetComputeRootSignature(&self.emissive_extract_rs);
                list.raw().SetComputeRoot32BitConstants(0, 16, em_consts.as_ptr().cast(), 0);
                list.raw().SetComputeRootDescriptorTable(1, view_heap.gpu_handle(ea.scene_srv_base_slot));
                list.raw().SetComputeRootDescriptorTable(2, view_heap.gpu_handle(ea.scene_mat_base_slot));
                list.raw().SetComputeRootDescriptorTable(3, self.gpu_handle(view_heap, prev_srv_slot));
                list.raw().SetComputeRootDescriptorTable(4, self.gpu_handle(view_heap, uav_slot));

                // Pass 0: Clear hash tables, counters, and reserved triangle slots.
                list.raw().SetPipelineState(&self.pso_emissive_clear);
                list.raw().Dispatch(tri_count.max(EMISSIVE_HASH_SIZE).div_ceil(64), 1, 1);
                super::bridge::emit_enhanced_from_legacy(list, &[
                    uav_barrier(&self.emissive_geom_hash),
                    uav_barrier(&self.emissive_stable_hash[curr_s]),
                    uav_barrier(&self.emissive_counters),
                    uav_barrier(&self.lights_buf),
                    uav_barrier(&self.lights_ex_buf),
                    uav_barrier(&self.remap_c2p),
                ]);

                if extract_enabled && ea.inst_count > 0 {
                    // Pass 1: Scan near-camera TLAS instances for live emissive geometries.
                    list.raw().SetPipelineState(&self.pso_emissive_scan);
                    list.raw().Dispatch(ea.inst_count.min(16_384).div_ceil(64), 1, 1);
                    super::bridge::emit_enhanced_from_legacy(list, &[
                        uav_barrier(&self.emissive_geom_list),
                        uav_barrier(&self.emissive_counters),
                        uav_barrier(&self.emissive_geom_hash),
                        uav_barrier(&self.emissive_stable_hash[curr_s]),
                    ]);

                    // Pass 2: Bake active triangles into `u_LightsBuf`/`u_LightsExBuf` + temporal remap.
                    list.raw().SetPipelineState(&self.pso_emissive_bake);
                    list.raw().Dispatch(EMISSIVE_MAX_TASKS, 1, 1);
                    super::bridge::emit_enhanced_from_legacy(list, &[
                        uav_barrier(&self.lights_buf),
                        uav_barrier(&self.lights_ex_buf),
                        uav_barrier(&self.remap_c2p),
                        uav_barrier(&self.remap_p2c),
                    ]);
                    self.emissive_has_prev = true;
                } else {
                    self.emissive_has_prev = false;
                }

                list.keep(&self.emissive_geom_hash);
                list.keep(&self.emissive_stable_hash[0]);
                list.keep(&self.emissive_stable_hash[1]);
                list.keep(&self.emissive_geom_list);
                list.keep(&self.emissive_counters);
                super::bridge::cardzone_own(list, "layer: RTXPT v2 LightsBakerBegin");
                self.bind_lb(list, view_heap);
            }

            if rebuild_env_qt {
                // Group 2: EnvLightsSubdivideBoost + PreFilterB
                list.raw().SetPipelineState(&self.pso_env_subdivide_boost);
                list.raw().Dispatch(ENVMAP_QT_UNBOOSTED_NODES, 1, 1);

                if last_fb_avail {
                    list.raw().SetPipelineState(&self.pso_prefilter_b);
                    list.raw().Dispatch(prefilter_gx, prefilter_gy, 1);
                }

                // Group 3: ComputeWeights + EnvLightsFillLookupMap
                super::bridge::emit_enhanced_from_legacy(list, &[
                    uav_barrier(&self.lights_buf),
                    uav_barrier(&self.lights_ex_buf),
                    uav_barrier(&self.scratch_buf),
                    uav_barrier(&pr_fb_weight),
                    uav_barrier(&pr_fb_cands),
                ]);
                list.raw().SetPipelineState(&self.pso_compute_weights);
                list.raw().Dispatch(total_lights.div_ceil(LLB_LOCAL_BLOCK_SIZE * LLB_THREADS_1D), 1, 1);

                list.raw().SetPipelineState(&self.pso_env_fill_lookup);
                list.raw().Dispatch(ENVMAP_QT_TOTAL_NODES, 1, 1);

                // Group 4: EnvLightsMapPastToCurrent
                super::bridge::emit_enhanced_from_legacy(list, &[
                    uav_barrier(&self.control_buf),
                    uav_barrier(&self.light_weights),
                    uav_barrier(&self.light_weights_boost),
                    uav_barrier(&self.env_lookup_map),
                ]);
                list.raw().SetPipelineState(&self.pso_env_map_past_to_current);
                list.raw().Dispatch(ENVMAP_QT_TOTAL_NODES.div_ceil(LLB_THREADS_1D), 1, 1);

                super::bridge::emit_enhanced_from_legacy(list, &[
                    uav_barrier(&self.remap_c2p),
                    uav_barrier(&self.remap_p2c),
                ]);
            } else {
                // Non-env-update frame: `lights_buf[0..2812]` and `env_lookup_map` are unchanged,
                // so `PreFilterB` and `ComputeWeights` run in parallel in a single wave!
                if last_fb_avail {
                    list.raw().SetPipelineState(&self.pso_prefilter_b);
                    list.raw().Dispatch(prefilter_gx, prefilter_gy, 1);
                }
                list.raw().SetPipelineState(&self.pso_compute_weights);
                list.raw().Dispatch(total_lights.div_ceil(LLB_LOCAL_BLOCK_SIZE * LLB_THREADS_1D), 1, 1);

                super::bridge::emit_enhanced_from_legacy(list, &[
                    uav_barrier(&self.control_buf),
                    uav_barrier(&self.light_weights),
                    uav_barrier(&self.light_weights_boost),
                    uav_barrier(&pr_fb_weight),
                    uav_barrier(&pr_fb_cands),
                ]);
            }

            // Feedback P0 (aggregates last frame's feedback into per-light proxy counters).
            if last_fb_avail {
                list.raw().SetPipelineState(&self.pso_feedback_p0);
                list.raw().Dispatch(render_size[0].div_ceil(LLB_THREADS_2D), render_size[1].div_ceil(LLB_THREADS_2D), 1);
                super::bridge::emit_enhanced_from_legacy(list, &[
                    uav_barrier(&self.control_buf),
                    uav_barrier(&self.proxy_counters),
                    uav_barrier(&pr_fb_weight),
                    uav_barrier(&pr_fb_cands),
                ]);
            }

            // Global proxy counts -> prefix offsets -> job creation -> job execution.
            list.raw().SetPipelineState(&self.pso_compute_proxy_counts);
            list.raw().Dispatch(total_lights.div_ceil(LLB_THREADS_1D), 1, 1);
            super::bridge::emit_enhanced_from_legacy(list, &[
                uav_barrier(&self.control_buf),
                uav_barrier(&self.proxy_counters),
                uav_barrier(&self.scratch_list),
            ]);

            list.raw().SetPipelineState(&self.pso_compute_proxy_offsets);
            list.raw().Dispatch(1, 1, 1);
            super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(&self.proxy_indices)]);

            list.raw().SetPipelineState(&self.pso_create_proxy_jobs);
            list.raw().Dispatch(total_lights.div_ceil(LLB_THREADS_1D), 1, 1);
            super::bridge::emit_enhanced_from_legacy(list, &[
                uav_barrier(&self.control_buf),
                uav_barrier(&self.scratch_buf),
            ]);

            let exec_items = total_lights + MAX_BAKER_PROXIES.div_ceil(LLB_MAX_PROXIES_PER_TASK);
            list.raw().SetPipelineState(&self.pso_execute_proxy_jobs);
            list.raw().Dispatch(exec_items.div_ceil(LLB_THREADS_1D), 1, 1);
            super::bridge::emit_enhanced_from_legacy(list, &[uav_barrier(&self.proxy_indices)]);
        }

        list.keep(&self.upload_buf);
        list.keep(&self.control_buf);
        list.keep(&self.lights_buf);
        list.keep(&self.lights_ex_buf);
        list.keep(&self.scratch_buf);
        list.keep(&self.scratch_list);
        list.keep(&self.light_weights);
        list.keep(&self.light_weights_boost);
        list.keep(&self.remap_c2p);
        list.keep(&self.remap_p2c);
        list.keep(&self.proxy_counters);
        list.keep(&self.proxy_indices);
        list.keep(&self.env_lookup_map);
        list.keep(lod_clips_upload);
        list.keep(light_clips_gpu);
        Ok(())
    }

    /// Discards previous-frame NEE-AT temporal feedback and forces an immediate envmap re-bake
    /// on live mode/preset switches.
    pub(crate) fn reset_history(&mut self) {
        self.feedback_filled = false;
        self.last_frame_temporal_avail = false;
        self.env_qt_baked_once = false;
        self.env_baked_once = false;
        self.last_env_bake_frame = 0;
        self.last_env_cube_ptr = 0;
        self.prev_analytic_hashes.clear();
        self.emissive_has_prev = false;
        self.local_has_prev = false;
    }

    /// Upstream `LightsBaker::UpdateEnd`:
    /// Runs AFTER `BuildLayers` produces `depth_tex` and `motion_tex`, reprojecting last frame's
    /// NEE-AT feedback into `local_sampling_buf` (8x8 tiles x 128 proxies) and clearing the feedback
    /// reservoirs so `Fill` can record this frame's feedback cleanly.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn update_end(
        &mut self,
        list: &HostList,
        device: &ID3D12Device,
        view_heap: &HostHeap,
        view_heap_ptr: usize,
        depth_tex: &ID3D12Resource,
        motion_tex: &ID3D12Resource,
        nee_mode: NeeMode,
        reset_history: bool,
    ) {
        use windows::core::Interface;
        if nee_mode != NeeMode::NeeAt {
            return;
        }
        if !self.ensure_heap_slice(device, view_heap, view_heap_ptr) {
            return;
        }
        self.transition_for_baker(list);
        let Some(ref pr) = self.per_res else { return };

        // Bind live `t_depthBuffer` (`t10`) and `t_motionVectors` (`t11`) only when resource pointers change.
        let depth_ptr = depth_tex.as_raw() as usize;
        let motion_ptr = motion_tex.as_raw() as usize;
        // SAFETY: live textures with valid SRV descriptors.
        unsafe {
            if depth_ptr != self.last_depth_ptr {
                let depth_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: DXGI_FORMAT_R32_FLOAT,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
                    },
                };
                device.CreateShaderResourceView(depth_tex, Some(&depth_srv), self.cpu_handle(view_heap, SLOT_LB_SRVS + 0));
                self.last_depth_ptr = depth_ptr;
            }
            if motion_ptr != self.last_motion_ptr {
                let mv_fmt = motion_tex.GetDesc().Format;
                let mv_srv = D3D12_SHADER_RESOURCE_VIEW_DESC {
                    Format: mv_fmt,
                    ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
                    Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
                    Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
                        Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() },
                    },
                };
                device.CreateShaderResourceView(motion_tex, Some(&mv_srv), self.cpu_handle(view_heap, SLOT_LB_SRVS + 1));
                self.last_motion_ptr = motion_ptr;
            }

            // Transition `depth_tex` & `motion_tex` UAV -> NON_PIXEL_SHADER_RESOURCE for P1a/P1b/Clear.
            super::bridge::emit_enhanced_from_legacy(list, &[
                transition(depth_tex, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
                transition(motion_tex, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            ]);

            self.bind_lb(list, view_heap);

            if reset_history {
                // Wipe stale NEE-AT feedback before reprojection/tile-gather on live mode switches.
                list.raw().SetPipelineState(&self.pso_clear_feedback);
                list.raw().Dispatch(pr.size[0].div_ceil(LLB_THREADS_2D), pr.size[1].div_ceil(LLB_THREADS_2D), 1);
                super::bridge::emit_enhanced_from_legacy(list, &[
                    uav_barrier(&pr.feedback_total_weight),
                    uav_barrier(&pr.feedback_candidates),
                ]);
            }

            // P1a (early feedback low-res blend)
            list.raw().SetPipelineState(&self.pso_feedback_p1a);
            list.raw().Dispatch(pr.blended_dims[0].div_ceil(LLB_THREADS_2D), pr.blended_dims[1].div_ceil(LLB_THREADS_2D), 1);
            super::bridge::emit_enhanced_from_legacy(list, &[
                uav_barrier(&pr.feedback_total_weight_scratch),
                uav_barrier(&pr.feedback_candidates_scratch),
                uav_barrier(&pr.feedback_total_weight_blended),
                uav_barrier(&pr.feedback_candidates_blended),
            ]);

            // P1b (motion-reprojected full-res feedback into scratch)
            list.raw().SetPipelineState(&self.pso_feedback_p1b);
            list.raw().Dispatch(pr.size[0].div_ceil(LLB_THREADS_2D), pr.size[1].div_ceil(LLB_THREADS_2D), 1);
            super::bridge::emit_enhanced_from_legacy(list, &[
                uav_barrier(&pr.feedback_total_weight_scratch),
                uav_barrier(&pr.feedback_candidates_scratch),
                uav_barrier(&pr.feedback_total_weight),
                uav_barrier(&pr.feedback_candidates),
                uav_barrier(&pr.history_depth),
            ]);

            // P2 (gather tile candidates) + ClearFeedbackHistory (reset main feedback reservoirs for Fill)
            list.raw().SetPipelineState(&self.pso_feedback_p2);
            list.raw().Dispatch(pr.tile_dims[0].div_ceil(LLB_THREADS_2D), pr.tile_dims[1].div_ceil(LLB_THREADS_2D), 1);

            list.raw().SetPipelineState(&self.pso_clear_feedback);
            list.raw().Dispatch(pr.size[0].div_ceil(LLB_THREADS_2D), pr.size[1].div_ceil(LLB_THREADS_2D), 1);
            super::bridge::emit_enhanced_from_legacy(list, &[
                uav_barrier(&pr.local_sampling_buf),
                uav_barrier(&pr.feedback_total_weight),
                uav_barrier(&pr.feedback_candidates),
            ]);

            // P3 (sort & coalesce each tile's 128 local proxies)
            list.raw().SetPipelineState(&self.pso_feedback_p3);
            list.raw().Dispatch(pr.tile_dims[0], pr.tile_dims[1], 1);
            super::bridge::emit_enhanced_from_legacy(list, &[
                uav_barrier(&pr.local_sampling_buf),
                transition(depth_tex, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
                transition(motion_tex, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
            ]);
        }

        self.feedback_filled = true;
        list.keep(&pr.feedback_total_weight);
        list.keep(&pr.feedback_candidates);
        list.keep(&pr.feedback_total_weight_scratch);
        list.keep(&pr.feedback_candidates_scratch);
        list.keep(&pr.feedback_total_weight_blended);
        list.keep(&pr.feedback_candidates_blended);
        list.keep(&pr.history_depth);
        list.keep(&pr.local_sampling_buf);
    }
}

/// Extracts the 6 normalized view-frustum planes from a row-vector `mat_world_to_clip` matrix
/// (`clip = float4(pos, 1) * M`), matching `LightsBaker::UpdateFrustumConsts` (`LightsBaker.cpp:934-963`).
pub(crate) fn extract_frustum_planes(vp: &[[f32; 4]; 4]) -> [[f32; 4]; 6] {
    let norm = |p: [f32; 4]| -> [f32; 4] {
        let len2 = p[0] * p[0] + p[1] * p[1] + p[2] * p[2];
        let s = if len2 > 1e-12 { 1.0 / len2.sqrt() } else { 0.0 };
        [p[0] * s, p[1] * s, p[2] * s, p[3] * s]
    };
    let mut planes = [
        // Left: w + x >= 0
        norm([vp[0][3] + vp[0][0], vp[1][3] + vp[1][0], vp[2][3] + vp[2][0], -(vp[3][3] + vp[3][0])]),
        // Right: w - x >= 0
        norm([vp[0][3] - vp[0][0], vp[1][3] - vp[1][0], vp[2][3] - vp[2][0], -(vp[3][3] - vp[3][0])]),
        // Top: w - y >= 0
        norm([vp[0][3] - vp[0][1], vp[1][3] - vp[1][1], vp[2][3] - vp[2][1], -(vp[3][3] - vp[3][1])]),
        // Bottom: w + y >= 0
        norm([vp[0][3] + vp[0][1], vp[1][3] + vp[1][1], vp[2][3] + vp[2][1], -(vp[3][3] + vp[3][1])]),
        // Near (reversed-Z: w - z >= 0)
        norm([vp[0][3] - vp[0][2], vp[1][3] - vp[1][2], vp[2][3] - vp[2][2], -(vp[3][3] - vp[3][2])]),
        [0.0; 4],
    ];
    // Far plane = inverted near plane pushed out by `DISTANT_LIGHT_DISTANCE` (1e5 m).
    planes[5] = [-planes[4][0], -planes[4][1], -planes[4][2], -planes[4][3] - 1.0e5];
    planes
}

/// Computes a deterministic 64-bit identity hash for a GTA VI world-space local light so NEE-AT
/// temporal feedback tracks lights stably across frames even as lights enter/leave the frustum.
pub(crate) fn light_identity_hash(kind: u32, world_pos: [f32; 3], sub_index: u32) -> u64 {
    // Quantize to 20 cm grid so tiny float jitter during 3rd-person camera orbit/pitch
    // never flips cell boundaries and breaks frame-to-frame NEE-AT identity matching.
    let qx = (world_pos[0] * 5.0).round() as i64 as u64;
    let qy = (world_pos[1] * 5.0).round() as i64 as u64;
    let qz = (world_pos[2] * 5.0).round() as i64 as u64;
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for v in [u64::from(kind), qx, qy, qz, u64::from(sub_index)] {
        h ^= v;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envmap_qt_constants_match_neeat_config() {
        assert_eq!(ENVMAP_QT_UNBOOSTED_NODES, 76);
        assert_eq!(ENVMAP_QT_BOOST_MULT, 37);
        assert_eq!(ENVMAP_QT_TOTAL_NODES, 2812);
    }

    #[test]
    fn frustum_planes_enclose_forward_point_in_reversed_z() {
        // Simple reversed-Z perspective looking down +Y (`clip.w = y`, `clip.z = near = 0.1`, `clip.x = x`, `clip.y = z`).
        let vp = [
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 0.1, 0.0],
        ];
        let planes = extract_frustum_planes(&vp);
        let p = [0.0f32, 10.0, 0.0];
        for (i, pl) in planes.iter().enumerate() {
            let d = pl[0] * p[0] + pl[1] * p[1] + pl[2] * p[2] - pl[3];
            assert!(d > 0.0, "plane {i} rejected point in front of camera: d={d}");
        }
    }
}

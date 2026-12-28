//! Global D3D12 root signatures for RTXPT v2 (matching unmodified `RTXPT-v2/Rtxpt/Shaders/Bindings/*`).

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

/// Root parameter indices for the main RTXPT v2 global root signature.
pub(crate) const RP_SAMPLE_CBV: u32 = 0; // b0 (`SampleConstants` = 1456B)
pub(crate) const RP_MINI_CONSTS: u32 = 1; // b1 (`SampleMiniConstants` = 16 dwords)
pub(crate) const RP_SRV_TABLE: u32 = 2; // t0..t42 (43 SRVs)
pub(crate) const RP_UAV_OUT: u32 = 3; // u0..u8 (9 UAVs)
pub(crate) const RP_UAV_LIGHT_FB: u32 = 4; // u20..u21 (2 UAVs)
pub(crate) const RP_UAV_LAYERS: u32 = 5; // u40..u45 (6 UAVs)
pub(crate) const RP_UAV_DEBUG: u32 = 6; // u51..u54 (4 UAVs)
pub(crate) const RP_UAV_PROBE: u32 = 7; // u60..u66 (7 UAVs: u60/u61 ReSTIR GI / glass refl hist, u62 probe, u63 water RGB9E5, u64 water/glass hitT, u65 native HDR sync, u66 glass depth hist)
pub(crate) const RP_UAV_RR_GUIDES: u32 = 8; // u70..u76 (7 UAVs)
pub(crate) const RP_UAV_DEBUG_OUT: u32 = 9; // u126 (1 UAV — `u_DebugOut` in `DenoisingGuidesBaker.hlsl`)
pub(crate) const RP_MAT_TABLES: u32 = 11; // t49..t63 (Stage-2 GPU mat tables, FarSceneBVH, WaterTrans2D, Stencil, InteriorMask, Hair LUT1/3/4/5)

pub(crate) const SRV_TABLE_COUNT: u32 = 43;
pub(crate) const MAT_TABLES_COUNT: u32 = 19; // t49..t55 mat tables, t56 FarSceneBVH, t57 WaterTrans2D, t58 Stencil, t59 InteriorMask, t60..t63 Hair LUT1/3/4/5, t64 LiveInvPreExp, t65 EmissiveGeomHash, t66 LiveReflLights, t67 RageBentCones
pub(crate) const UAV_OUT_COUNT: u32 = 9;
pub(crate) const UAV_LIGHT_FB_COUNT: u32 = 2;
pub(crate) const UAV_LAYERS_COUNT: u32 = 6;
pub(crate) const UAV_DEBUG_COUNT: u32 = 4;
pub(crate) const UAV_PROBE_COUNT: u32 = 7; // u60/u61 ReSTIR GI / glass refl hist, u62 ProbeBuffer, u63 WaterReflRgb9e5, u64 WaterHitTOut, u65 NativeHdrSync, u66 GlassDepthHistOut
pub(crate) const UAV_RR_GUIDES_COUNT: u32 = 7;
pub(crate) const UAV_DEBUG_OUT_COUNT: u32 = 1;
pub(crate) const SHARC_BINDLESS_COUNT: u32 = 4;
pub(crate) const RTXDI_EXTRA_DESCRIPTORS: u32 = 12; // t21..t26 (6 SRVs) + u13..u18 (6 UAVs incl. ReSTIR PT)
pub(crate) const REF_ACCUM_DESCRIPTORS: u32 = 2; // u0=output_color, u1=ref_accum

/// Total contiguous dynamic descriptors allocated per dispatch frame inside the title's `HostHeap`.
pub(crate) const TOTAL_FRAME_DESCRIPTORS: u32 = SRV_TABLE_COUNT
    + UAV_OUT_COUNT
    + UAV_LIGHT_FB_COUNT
    + UAV_LAYERS_COUNT
    + UAV_DEBUG_COUNT
    + UAV_PROBE_COUNT
    + UAV_RR_GUIDES_COUNT
    + UAV_DEBUG_OUT_COUNT
    + SHARC_BINDLESS_COUNT
    + RTXDI_EXTRA_DESCRIPTORS
    + REF_ACCUM_DESCRIPTORS
    + MAT_TABLES_COUNT
    + UAV_LIGHT_FB_COUNT;

/// Descriptor offsets within the per-frame dynamic slice.
pub(crate) const OFF_SRV: u32 = 0;
pub(crate) const OFF_UAV_OUT: u32 = OFF_SRV + SRV_TABLE_COUNT;
pub(crate) const OFF_UAV_LIGHT_FB: u32 = OFF_UAV_OUT + UAV_OUT_COUNT;
pub(crate) const OFF_UAV_LAYERS: u32 = OFF_UAV_LIGHT_FB + UAV_LIGHT_FB_COUNT;
pub(crate) const OFF_UAV_DEBUG: u32 = OFF_UAV_LAYERS + UAV_LAYERS_COUNT;
pub(crate) const OFF_UAV_PROBE: u32 = OFF_UAV_DEBUG + UAV_DEBUG_COUNT;
pub(crate) const OFF_UAV_RR_GUIDES: u32 = OFF_UAV_PROBE + UAV_PROBE_COUNT;
pub(crate) const OFF_UAV_DEBUG_OUT: u32 = OFF_UAV_RR_GUIDES + UAV_RR_GUIDES_COUNT;
pub(crate) const OFF_SHARC_BINDLESS: u32 = OFF_UAV_DEBUG_OUT + UAV_DEBUG_OUT_COUNT;
pub(crate) const OFF_RTXDI_SRVS: u32 = OFF_SHARC_BINDLESS + SHARC_BINDLESS_COUNT;
pub(crate) const OFF_RTXDI_UAVS: u32 = OFF_RTXDI_SRVS + 6;
pub(crate) const OFF_REF_ACCUM_UAVS: u32 = OFF_RTXDI_UAVS + 6;
pub(crate) const OFF_MAT_TABLES: u32 = OFF_REF_ACCUM_UAVS + REF_ACCUM_DESCRIPTORS;
pub(crate) const OFF_UAV_LIGHT_FB_NULL: u32 = OFF_MAT_TABLES + MAT_TABLES_COUNT;

fn range(ty: D3D12_DESCRIPTOR_RANGE_TYPE, base: u32, count: u32) -> D3D12_DESCRIPTOR_RANGE1 {
    let data_flag = if ty == D3D12_DESCRIPTOR_RANGE_TYPE_UAV {
        D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE
    } else {
        D3D12_DESCRIPTOR_RANGE_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE
    };
    D3D12_DESCRIPTOR_RANGE1 {
        RangeType: ty,
        NumDescriptors: count,
        BaseShaderRegister: base,
        RegisterSpace: 0,
        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE | data_flag,
        OffsetInDescriptorsFromTableStart: 0,
    }
}

fn table_param(r: &D3D12_DESCRIPTOR_RANGE1) -> D3D12_ROOT_PARAMETER1 {
    D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                NumDescriptorRanges: 1,
                pDescriptorRanges: r,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

fn static_sampler(reg: u32, filter: D3D12_FILTER, addr: D3D12_TEXTURE_ADDRESS_MODE) -> D3D12_STATIC_SAMPLER_DESC {
    D3D12_STATIC_SAMPLER_DESC {
        Filter: filter,
        AddressU: addr,
        AddressV: addr,
        AddressW: addr,
        MipLODBias: 0.0,
        MaxAnisotropy: if filter == D3D12_FILTER_ANISOTROPIC { 8 } else { 1 },
        ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
        BorderColor: D3D12_STATIC_BORDER_COLOR_TRANSPARENT_BLACK,
        MinLOD: 0.0,
        MaxLOD: f32::MAX,
        ShaderRegister: reg,
        RegisterSpace: 0,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

fn static_sampler_border_black(reg: u32, filter: D3D12_FILTER) -> D3D12_STATIC_SAMPLER_DESC {
    D3D12_STATIC_SAMPLER_DESC {
        Filter: filter,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_BORDER,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_BORDER,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_BORDER,
        MipLODBias: 0.0,
        MaxAnisotropy: 1,
        ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
        BorderColor: D3D12_STATIC_BORDER_COLOR_OPAQUE_BLACK,
        MinLOD: 0.0,
        MaxLOD: f32::MAX,
        ShaderRegister: reg,
        RegisterSpace: 0,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    }
}

pub(crate) fn create_global_root_signature(device: &ID3D12Device) -> Result<ID3D12RootSignature, String> {
    let r_srv = range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 0, SRV_TABLE_COUNT);
    let r_u_out = range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 0, UAV_OUT_COUNT);
    let r_u_lfb = range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 20, UAV_LIGHT_FB_COUNT);
    let r_u_lay = range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 40, UAV_LAYERS_COUNT);
    let r_u_dbg = range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 51, UAV_DEBUG_COUNT);
    let r_u_prb = range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 60, UAV_PROBE_COUNT);
    let r_u_rr = range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 70, UAV_RR_GUIDES_COUNT);
    let r_u_dbg_out = range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 126, UAV_DEBUG_OUT_COUNT);
    let r_srv_mat = range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 49, MAT_TABLES_COUNT);

    let params = [
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 1,
                    RegisterSpace: 0,
                    Num32BitValues: 16,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        table_param(&r_srv),
        table_param(&r_u_out),
        table_param(&r_u_lfb),
        table_param(&r_u_lay),
        table_param(&r_u_dbg),
        table_param(&r_u_prb),
        table_param(&r_u_rr),
        table_param(&r_u_dbg_out),
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: 6,
                    RegisterSpace: 0,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        table_param(&r_srv_mat),
    ];

    let samplers = [
        static_sampler(0, D3D12_FILTER_MIN_MAG_MIP_LINEAR, D3D12_TEXTURE_ADDRESS_MODE_WRAP),
        static_sampler(1, D3D12_FILTER_MIN_MAG_MIP_LINEAR, D3D12_TEXTURE_ADDRESS_MODE_WRAP),
        static_sampler(2, D3D12_FILTER_MIN_MAG_MIP_POINT, D3D12_TEXTURE_ADDRESS_MODE_CLAMP),
        static_sampler(3, D3D12_FILTER_MIN_MAG_MIP_LINEAR, D3D12_TEXTURE_ADDRESS_MODE_CLAMP),
        static_sampler_border_black(5, D3D12_FILTER_MIN_MAG_MIP_LINEAR),
    ];

    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: samplers.len() as u32,
                pStaticSamplers: samplers.as_ptr(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
            },
        },
    };

    serialize_and_create(device, &desc, "rtxpt_v2_global")
}

/// Root signature for unmodified upstream NVIDIA RTXDI passes (`V2RtxdiPass.hlsl`), sharing
/// `view_heap` so bindless `ResourceDescriptorHeap` alpha-test + DXR 1.2 OMM works on every ray.
pub(crate) fn create_rtxdi_root_signature(device: &ID3D12Device) -> Result<ID3D12RootSignature, String> {
    let r_srv_lo = range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 0, 21); // t0..t20 (includes t20 t_RageAlbedo for ped-only light gating)
    let r_srv_rtxdi = range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 21, 6); // t21..t26
    let r_srv_hi = range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 28, 15); // t28..t42 (incl. t38 t_RageWetness, t39..t41 tint/SSS)
    let r_srv_gbuf = range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 43, 6); // t43..t48 (t_RageNormals..t_RageExtra4 mirror)
    let r_srv_mat = range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 49, MAT_TABLES_COUNT); // t49..t55 (live Stage-2 GPU material tables)
    let r_u_out = range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 0, UAV_OUT_COUNT);
    let r_u_rtxdi = range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 13, 6); // u13..u18 (DI, GI, RIS, RISLightData, PTReservoirs, PTDupMap)
    let r_u_lfb = range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 20, UAV_LIGHT_FB_COUNT);
    let r_u_lay = range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 40, UAV_LAYERS_COUNT);
    let r_u_dbg = range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 51, UAV_DEBUG_COUNT);
    let r_u_prb = range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 60, UAV_PROBE_COUNT);
    let r_u_rr = range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 70, UAV_RR_GUIDES_COUNT);
    let r_u_dbg_out = range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 126, UAV_DEBUG_OUT_COUNT);

    let params = [
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 1,
                    RegisterSpace: 0,
                    Num32BitValues: 16,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: 5,
                    RegisterSpace: 0,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        table_param(&r_srv_lo),
        table_param(&r_srv_rtxdi),
        table_param(&r_srv_hi),
        table_param(&r_u_out),
        table_param(&r_u_rtxdi),
        table_param(&r_u_lfb),
        table_param(&r_u_lay),
        table_param(&r_u_dbg),
        table_param(&r_u_prb),
        table_param(&r_u_rr),
        table_param(&r_u_dbg_out),
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                    ShaderRegister: 6,
                    RegisterSpace: 0,
                    Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_STATIC_WHILE_SET_AT_EXECUTE,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        table_param(&r_srv_gbuf),
        table_param(&r_srv_mat),
    ];

    let samplers = [
        static_sampler(0, D3D12_FILTER_MIN_MAG_MIP_LINEAR, D3D12_TEXTURE_ADDRESS_MODE_WRAP),
        static_sampler(1, D3D12_FILTER_MIN_MAG_MIP_LINEAR, D3D12_TEXTURE_ADDRESS_MODE_WRAP),
        static_sampler(2, D3D12_FILTER_MIN_MAG_MIP_POINT, D3D12_TEXTURE_ADDRESS_MODE_CLAMP),
        static_sampler(3, D3D12_FILTER_MIN_MAG_MIP_LINEAR, D3D12_TEXTURE_ADDRESS_MODE_CLAMP),
        static_sampler(4, D3D12_FILTER_MIN_MAG_MIP_LINEAR, D3D12_TEXTURE_ADDRESS_MODE_WRAP),
        static_sampler_border_black(5, D3D12_FILTER_MIN_MAG_MIP_LINEAR),
    ];

    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: samplers.len() as u32,
                pStaticSamplers: samplers.as_ptr(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
            },
        },
    };

    serialize_and_create(device, &desc, "rtxpt_v2_rtxdi")
}

/// Minimal compute root signature for `V2RefAccum.hlsl`: `b0` (4 dwords) + `u0..u1` (2 UAVs).
pub(crate) fn create_ref_accum_root_signature(device: &ID3D12Device) -> Result<ID3D12RootSignature, String> {
    let r_uav = range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 0, 2);
    let params = [
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: 4,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        table_param(&r_uav),
    ];
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: 0,
                pStaticSamplers: std::ptr::null(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            },
        },
    };
    serialize_and_create(device, &desc, "rtxpt_v2_ref_accum")
}

/// Compact root signature for `V2GlassTransPrefilter.hlsl` (`V2GlassTransPrefilterMipCS` +
/// `V2GlassTransBlurCS`): `b0` (8 root constants), `t0..t4` (5 SRVs), `u0..u6` (7 UAVs), `s0` (linear clamp).
pub(crate) fn create_glass_trans_root_signature(
    device: &ID3D12Device,
) -> Result<ID3D12RootSignature, String> {
    let r_srv = range(D3D12_DESCRIPTOR_RANGE_TYPE_SRV, 0, 5);
    let r_uav = range(D3D12_DESCRIPTOR_RANGE_TYPE_UAV, 0, 7);
    let params = [
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                Constants: D3D12_ROOT_CONSTANTS {
                    ShaderRegister: 0,
                    RegisterSpace: 0,
                    Num32BitValues: 8,
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        table_param(&r_srv),
        table_param(&r_uav),
    ];
    let samplers = [static_sampler(0, D3D12_FILTER_MIN_MAG_MIP_LINEAR, D3D12_TEXTURE_ADDRESS_MODE_CLAMP)];
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: samplers.len() as u32,
                pStaticSamplers: samplers.as_ptr(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_NONE,
            },
        },
    };
    serialize_and_create(device, &desc, "rtxpt_v2_glass_trans")
}

fn serialize_and_create(
    device: &ID3D12Device,
    desc: &D3D12_VERSIONED_ROOT_SIGNATURE_DESC,
    label: &str,
) -> Result<ID3D12RootSignature, String> {
    let mut blob = None;
    let mut err = None;
    // SAFETY: `desc` and all referenced arrays are valid for the duration of this call.
    let hr = unsafe { D3D12SerializeVersionedRootSignature(desc, &mut blob, Some(&mut err)) };
    if let Err(e) = hr {
        let msg = err
            .and_then(|b| {
                // SAFETY: D3D12 error blob holds UTF-8/ASCII diagnostic bytes of length `GetBufferSize()`.
                let slice = unsafe {
                    std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize())
                };
                String::from_utf8(slice.to_vec()).ok()
            })
            .unwrap_or_else(|| e.to_string());
        return Err(format!("{label}: serialize root signature failed: {msg}"));
    }
    let blob = blob.ok_or_else(|| format!("{label}: missing root signature blob"))?;
    // SAFETY: `blob` is a valid serialized D3D12 root signature.
    let slice = unsafe {
        std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize())
    };
    // SAFETY: `device` is a live D3D12 device and `slice` is a valid root signature blob.
    let rs: ID3D12RootSignature = unsafe { device.CreateRootSignature(0, slice) }
        .map_err(|e| format!("{label}: CreateRootSignature failed: {e}"))?;
    let _ = DXGI_FORMAT_UNKNOWN;
    let _ = rs.as_raw();
    Ok(rs)
}

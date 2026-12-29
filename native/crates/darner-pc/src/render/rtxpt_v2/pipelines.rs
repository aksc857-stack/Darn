//! DXR 1.1 State Object (RTPSO + SBT) and Compute PSO loader for unmodified `RTXPT-v2` DXIL binaries.

use std::path::{Path, PathBuf};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{Interface, PCWSTR, w};

use super::root_sig;

pub(crate) struct RtPipeline {
    pub state_object: ID3D12StateObject,
    pub _sbt: ID3D12Resource,
    pub raygen_addr: u64,
    pub miss_addr: u64,
    pub hitgroup_addr: u64,
    pub record_size: u64,
}

pub(crate) struct Pipelines {
    pub global_rs: ID3D12RootSignature,
    pub shader_dir: PathBuf,
    pub dxr12_active: bool,
    pub reference: RtPipeline,
    pub build_layers: RtPipeline,
    pub fill: RtPipeline,
    pub fill_3q: RtPipeline,
    pub fill_half: RtPipeline,
    pub fill_quarter: RtPipeline,
    pub fill_restir_di: Option<RtPipeline>,
    pub fill_restir_gi: Option<RtPipeline>,
    pub fill_restir_digi: Option<RtPipeline>,
    pub sharc_train: RtPipeline,
    pub sharc_resolve: ID3D12PipelineState,
    pub subsampling_compact: ID3D12PipelineState,
    pub denoise_spechitt: ID3D12PipelineState,
    pub prepare_rr_guides: ID3D12PipelineState,
    pub sky_handoff: ID3D12PipelineState,
    pub skin_sss_prefilter: ID3D12PipelineState,
    pub skin_sss_resolve: ID3D12PipelineState,
    pub sync_hdr: ID3D12PipelineState,
    pub stage3_opaque_out: ID3D12PipelineState,
    pub finalize_rr_guides: ID3D12PipelineState,
    pub water_refl: ID3D12PipelineState,
    pub water_sun_shadow: ID3D12PipelineState,
    pub cam_mlo_probe: ID3D12PipelineState,
    pub glass_refl: ID3D12PipelineState,
    pub glass_trans_rs: ID3D12RootSignature,
    pub glass_trans_mip: ID3D12PipelineState,
    pub glass_trans_blur: ID3D12PipelineState,
    pub water_seabed_denoise: ID3D12PipelineState,
    pub water_seabed_apply: ID3D12PipelineState,
    pub ref_accum_rs: ID3D12RootSignature,
    pub ref_accum: ID3D12PipelineState,
}

fn find_shader_dir(prefer_dxr12: bool) -> Result<(PathBuf, bool), String> {
    if let Ok(p) = std::env::var("DARNER_RTXPT_V2_SHADERS") {
        let pb = PathBuf::from(p.trim());
        if pb.join("rtxpt_reference_rgs.dxil").exists() {
            let is_dxr12 = prefer_dxr12 && pb.to_string_lossy().to_ascii_lowercase().contains("dxr12");
            return Ok((pb, is_dxr12));
        }
    }
    let rels: &[(&str, bool)] = if prefer_dxr12 {
        &[
            ("rtxpt-v2-shaders-dxr12", true),
            ("target/rtxpt-v2-shaders-dxr12", true),
            ("Darner-rtxpt-v2/target/rtxpt-v2-shaders-dxr12", true),
            ("rtxpt-v2-shaders", false),
            ("target/rtxpt-v2-shaders", false),
            ("Darner-rtxpt-v2/target/rtxpt-v2-shaders", false),
        ]
    } else {
        &[
            ("rtxpt-v2-shaders", false),
            ("target/rtxpt-v2-shaders", false),
            ("Darner-rtxpt-v2/target/rtxpt-v2-shaders", false),
        ]
    };
    if let Ok(exe) = std::env::current_exe() {
        for &(rel, is_dxr12) in rels {
            for ancestor in exe.ancestors().take(5) {
                let cand = ancestor.join(rel);
                if cand.join("rtxpt_reference_rgs.dxil").exists() {
                    return Ok((cand, is_dxr12));
                }
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let cwd_rels: &[(&str, bool)] = if prefer_dxr12 {
            &[
                ("target/rtxpt-v2-shaders-dxr12", true),
                ("Darner-rtxpt-v2/target/rtxpt-v2-shaders-dxr12", true),
                ("target/rtxpt-v2-shaders", false),
                ("Darner-rtxpt-v2/target/rtxpt-v2-shaders", false),
            ]
        } else {
            &[
                ("target/rtxpt-v2-shaders", false),
                ("Darner-rtxpt-v2/target/rtxpt-v2-shaders", false),
            ]
        };
        for &(rel, is_dxr12) in cwd_rels {
            let cand = cwd.join(rel);
            if cand.join("rtxpt_reference_rgs.dxil").exists() {
                return Ok((cand, is_dxr12));
            }
        }
    }
    Err("RTXPT v2 DXIL directory not found (run scripts/build-rtxpt-v2-shaders.ps1 or set DARNER_RTXPT_V2_SHADERS)".to_owned())
}

fn load_dxil(dir: &Path, name: &str) -> Result<Vec<u8>, String> {
    let path = dir.join(format!("{name}.dxil"));
    std::fs::read(&path).map_err(|e| format!("failed reading {}: {e}", path.display()))
}

fn create_compute_pso(
    device: &ID3D12Device,
    rs: &ID3D12RootSignature,
    dxil: &[u8],
    label: &str,
) -> Result<ID3D12PipelineState, String> {
    let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        // SAFETY: non-owning root signature pointer valid during `CreateComputePipelineState`.
        pRootSignature: unsafe { std::mem::transmute_copy(rs) },
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: dxil.as_ptr().cast(),
            BytecodeLength: dxil.len(),
        },
        NodeMask: 0,
        CachedPSO: D3D12_CACHED_PIPELINE_STATE::default(),
        Flags: D3D12_PIPELINE_STATE_FLAG_NONE,
    };
    // SAFETY: `device` is live and `desc` points to valid root signature and DXIL bytes.
    let pso: ID3D12PipelineState = unsafe { device.CreateComputePipelineState(&desc) }
        .map_err(|e| format!("{label}: CreateComputePipelineState failed: {e}"))?;
    Ok(pso)
}

fn create_rt_pipeline(
    device: &ID3D12Device,
    rs: &ID3D12RootSignature,
    rgs_dxil: &[u8],
    chs_dxil: &[u8],
    allow_omm: bool,
    label: &str,
) -> Result<RtPipeline, String> {
    let device5: ID3D12Device5 = device
        .cast()
        .map_err(|e| format!("{label}: ID3D12Device5 unavailable: {e}"))?;

    let raygen_name = w!("RayGen_DarnerV2");
    let miss_name = w!("Miss_DarnerV2");
    let chs_name = w!("ClosestHit_Standard");
    let ahs_name = w!("AnyHit_Standard");
    let hg_name = w!("HitGroup_Standard");

    let rgs_exports = [
        D3D12_EXPORT_DESC { Name: raygen_name, ExportToRename: PCWSTR::null(), Flags: D3D12_EXPORT_FLAG_NONE },
        D3D12_EXPORT_DESC { Name: miss_name, ExportToRename: PCWSTR::null(), Flags: D3D12_EXPORT_FLAG_NONE },
    ];
    let chs_exports = [
        D3D12_EXPORT_DESC { Name: chs_name, ExportToRename: PCWSTR::null(), Flags: D3D12_EXPORT_FLAG_NONE },
        D3D12_EXPORT_DESC { Name: ahs_name, ExportToRename: PCWSTR::null(), Flags: D3D12_EXPORT_FLAG_NONE },
    ];

    let rgs_lib = D3D12_DXIL_LIBRARY_DESC {
        DXILLibrary: D3D12_SHADER_BYTECODE {
            pShaderBytecode: rgs_dxil.as_ptr().cast(),
            BytecodeLength: rgs_dxil.len(),
        },
        NumExports: rgs_exports.len() as u32,
        pExports: rgs_exports.as_ptr(),
    };
    let chs_lib = D3D12_DXIL_LIBRARY_DESC {
        DXILLibrary: D3D12_SHADER_BYTECODE {
            pShaderBytecode: chs_dxil.as_ptr().cast(),
            BytecodeLength: chs_dxil.len(),
        },
        NumExports: chs_exports.len() as u32,
        pExports: chs_exports.as_ptr(),
    };
    let hit_group = D3D12_HIT_GROUP_DESC {
        HitGroupExport: hg_name,
        Type: D3D12_HIT_GROUP_TYPE_TRIANGLES,
        AnyHitShaderImport: ahs_name,
        ClosestHitShaderImport: chs_name,
        IntersectionShaderImport: PCWSTR::null(),
    };
    let shader_cfg = D3D12_RAYTRACING_SHADER_CONFIG {
        // Exact `sizeof(PathPayload)` = `uint4 packed[5]` = 80 bytes across all modes.
        MaxPayloadSizeInBytes: 80,
        MaxAttributeSizeInBytes: 8,
    };
    let mut pipe_flags = D3D12_RAYTRACING_PIPELINE_FLAG_SKIP_PROCEDURAL_PRIMITIVES;
    if allow_omm {
        // D3D12_RAYTRACING_PIPELINE_FLAG_ALLOW_OPACITY_MICROMAPS (0x400)
        pipe_flags |= D3D12_RAYTRACING_PIPELINE_FLAGS(0x400);
    }
    let pipeline_cfg = D3D12_RAYTRACING_PIPELINE_CONFIG1 {
        MaxTraceRecursionDepth: 1,
        Flags: pipe_flags,
    };
    let global_rs_sub = D3D12_GLOBAL_ROOT_SIGNATURE {
        // SAFETY: non-owning root signature pointer valid during `CreateStateObject`.
        pGlobalRootSignature: unsafe { std::mem::transmute_copy(rs) },
    };

    let subobjects = [
        D3D12_STATE_SUBOBJECT {
            Type: D3D12_STATE_SUBOBJECT_TYPE_DXIL_LIBRARY,
            pDesc: (&rgs_lib as *const D3D12_DXIL_LIBRARY_DESC).cast(),
        },
        D3D12_STATE_SUBOBJECT {
            Type: D3D12_STATE_SUBOBJECT_TYPE_DXIL_LIBRARY,
            pDesc: (&chs_lib as *const D3D12_DXIL_LIBRARY_DESC).cast(),
        },
        D3D12_STATE_SUBOBJECT {
            Type: D3D12_STATE_SUBOBJECT_TYPE_HIT_GROUP,
            pDesc: (&hit_group as *const D3D12_HIT_GROUP_DESC).cast(),
        },
        D3D12_STATE_SUBOBJECT {
            Type: D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_SHADER_CONFIG,
            pDesc: (&shader_cfg as *const D3D12_RAYTRACING_SHADER_CONFIG).cast(),
        },
        D3D12_STATE_SUBOBJECT {
            Type: D3D12_STATE_SUBOBJECT_TYPE_RAYTRACING_PIPELINE_CONFIG1,
            pDesc: (&pipeline_cfg as *const D3D12_RAYTRACING_PIPELINE_CONFIG1).cast(),
        },
        D3D12_STATE_SUBOBJECT {
            Type: D3D12_STATE_SUBOBJECT_TYPE_GLOBAL_ROOT_SIGNATURE,
            pDesc: (&global_rs_sub as *const D3D12_GLOBAL_ROOT_SIGNATURE).cast(),
        },
    ];

    let desc = D3D12_STATE_OBJECT_DESC {
        Type: D3D12_STATE_OBJECT_TYPE_RAYTRACING_PIPELINE,
        NumSubobjects: subobjects.len() as u32,
        pSubobjects: subobjects.as_ptr(),
    };

    // SAFETY: all subobject descriptors live through `CreateStateObject`.
    let state_object: ID3D12StateObject = unsafe { device5.CreateStateObject(&desc) }
        .map_err(|e| format!("{label}: CreateStateObject failed: {e}"))?;

    let props: ID3D12StateObjectProperties = state_object
        .cast()
        .map_err(|e| format!("{label}: ID3D12StateObjectProperties cast failed: {e}"))?;

    // Build compact 3-entry SBT (64B aligned each: RayGen @ 0, Miss @ 64, HitGroup @ 128) in ReBAR VRAM when available.
    let record_size = 64u64;
    let sbt_bytes = record_size * 3;
    let (sbt, base) = super::resources::upload_buffer(device, sbt_bytes, label)
        .map_err(|e| format!("{label}: SBT alloc failed: {e}"))?;

    // SAFETY: `base` is persistently mapped for at least `sbt_bytes` bytes; writing 3 shader identifiers.
    unsafe {
        std::ptr::write_bytes(base, 0, sbt_bytes as usize);
        for (idx, sym) in [raygen_name, miss_name, hg_name].into_iter().enumerate() {
            let id = props.GetShaderIdentifier(sym);
            if id.is_null() {
                return Err(format!("{label}: missing shader identifier at index {idx}"));
            }
            std::ptr::copy_nonoverlapping(
                id.cast::<u8>(),
                base.add(idx * record_size as usize),
                D3D12_SHADER_IDENTIFIER_SIZE_IN_BYTES as usize,
            );
        }
    }

    // SAFETY: `sbt` is a live GPU buffer.
    let gpu_base = unsafe { sbt.GetGPUVirtualAddress() };
    Ok(RtPipeline {
        state_object,
        _sbt: sbt,
        raygen_addr: gpu_base,
        miss_addr: gpu_base + record_size,
        hitgroup_addr: gpu_base + record_size * 2,
        record_size,
    })
}

impl Pipelines {
    fn load_from_dir(device: &ID3D12Device, dir: &Path, dxr12_active: bool) -> Result<Self, String> {
        let global_rs = root_sig::create_global_root_signature(device)?;

        let ref_rgs = load_dxil(dir, "rtxpt_reference_rgs")?;
        let ref_chs = load_dxil(dir, "rtxpt_reference_chs")?;
        let bld_rgs = load_dxil(dir, "rtxpt_build_layers_rgs")?;
        let bld_chs = load_dxil(dir, "rtxpt_build_layers_chs")?;
        let fil_rgs = load_dxil(dir, "rtxpt_fill_rgs")?;
        let fil_3q_rgs = load_dxil(dir, "rtxpt_fill_3q_rgs")?;
        let fil_half_rgs = load_dxil(dir, "rtxpt_fill_half_rgs")?;
        let fil_qtr_rgs = load_dxil(dir, "rtxpt_fill_quarter_rgs")?;
        let fil_chs = load_dxil(dir, "rtxpt_fill_chs")?;
        let sht_rgs = load_dxil(dir, "rtxpt_sharc_train_rgs")?;
        let sht_chs = load_dxil(dir, "rtxpt_sharc_train_chs")?;
        let sh_res = load_dxil(dir, "rtxpt_sharc_resolve")?;
        let sub_cmp = load_dxil(dir, "rtxpt_subsampling_compact")?;
        let dn_hit = load_dxil(dir, "rtxpt_denoise_spechitt")?;
        let rr_gds = load_dxil(dir, "rtxpt_prepare_rr_guides")?;
        let sky_ho = load_dxil(dir, "rtxpt_v2_sky_handoff")?;
        let sss_pre = load_dxil(dir, "rtxpt_v2_skin_sss_prefilter")?;
        let sss_res = load_dxil(dir, "rtxpt_v2_skin_sss_resolve")?;
        let sync_hdr_dxil = load_dxil(dir, "rtxpt_v2_sync_hdr")?;
        let s3_out_dxil = load_dxil(dir, "rtxpt_v2_stage3_opaque_out")?;
        let fin_rr_dxil = load_dxil(dir, "rtxpt_v2_finalize_rr_guides")?;
        let water_rf = load_dxil(dir, "rtxpt_v2_water_refl")?;
        let water_ss = load_dxil(dir, "rtxpt_v2_water_sun_shadow")?;
        let cam_mlo = load_dxil(dir, "rtxpt_v2_cam_mlo_probe")?;
        let glass_rf = load_dxil(dir, "rtxpt_v2_glass_refl")?;
        let glass_trans_mip_dxil = load_dxil(dir, "rtxpt_v2_glass_trans_mip")?;
        let glass_trans_blur_dxil = load_dxil(dir, "rtxpt_v2_glass_trans_blur")?;
        let water_seabed_denoise_dxil = load_dxil(dir, "rtxpt_v2_water_seabed_denoise")?;
        let water_seabed_apply_dxil = load_dxil(dir, "rtxpt_v2_water_seabed_apply")?;
        let glass_trans_rs = root_sig::create_glass_trans_root_signature(device)?;
        let glass_trans_mip = create_compute_pso(device, &glass_trans_rs, &glass_trans_mip_dxil, "glass_trans_mip")?;
        let glass_trans_blur = create_compute_pso(device, &glass_trans_rs, &glass_trans_blur_dxil, "glass_trans_blur")?;
        let water_seabed_denoise =
            create_compute_pso(device, &glass_trans_rs, &water_seabed_denoise_dxil, "water_seabed_denoise")?;
        let water_seabed_apply =
            create_compute_pso(device, &glass_trans_rs, &water_seabed_apply_dxil, "water_seabed_apply")?;
        let ref_acc_dxil = load_dxil(dir, "rtxpt_v2_ref_accum")?;
        let ref_accum_rs = root_sig::create_ref_accum_root_signature(device)?;
        let ref_accum = create_compute_pso(device, &ref_accum_rs, &ref_acc_dxil, "ref_accum")?;

        let (
            reference,
            build_layers,
            fill,
            fill_3q,
            fill_half,
            fill_quarter,
            sharc_train,
            water_refl,
            glass_refl,
            stage3_opaque_out,
            finalize_rr_guides,
        ) = std::thread::scope(|s| {
            let h_ref = s.spawn(|| create_rt_pipeline(device, &global_rs, &ref_rgs, &ref_chs, dxr12_active, "reference"));
            let h_bld = s.spawn(|| create_rt_pipeline(device, &global_rs, &bld_rgs, &bld_chs, dxr12_active, "build_layers"));
            let h_fil = s.spawn(|| create_rt_pipeline(device, &global_rs, &fil_rgs, &fil_chs, dxr12_active, "fill"));
            let h_f3q = s.spawn(|| create_rt_pipeline(device, &global_rs, &fil_3q_rgs, &fil_chs, dxr12_active, "fill_3q"));
            let h_fhl = s.spawn(|| create_rt_pipeline(device, &global_rs, &fil_half_rgs, &fil_chs, dxr12_active, "fill_half"));
            let h_fqt = s.spawn(|| create_rt_pipeline(device, &global_rs, &fil_qtr_rgs, &fil_chs, dxr12_active, "fill_quarter"));
            let h_sht = s.spawn(|| create_rt_pipeline(device, &global_rs, &sht_rgs, &sht_chs, dxr12_active, "sharc_train"));
            let h_wrf = s.spawn(|| create_compute_pso(device, &global_rs, &water_rf, "water_refl"));
            let h_grf = s.spawn(|| create_compute_pso(device, &global_rs, &glass_rf, "glass_refl"));
            let h_s3o = s.spawn(|| create_compute_pso(device, &global_rs, &s3_out_dxil, "stage3_opaque_out"));
            let h_frr = s.spawn(|| create_compute_pso(device, &global_rs, &fin_rr_dxil, "finalize_rr_guides"));
            (
                h_ref.join().unwrap_or_else(|_| Err("reference thread panicked".into())),
                h_bld.join().unwrap_or_else(|_| Err("build_layers thread panicked".into())),
                h_fil.join().unwrap_or_else(|_| Err("fill thread panicked".into())),
                h_f3q.join().unwrap_or_else(|_| Err("fill_3q thread panicked".into())),
                h_fhl.join().unwrap_or_else(|_| Err("fill_half thread panicked".into())),
                h_fqt.join().unwrap_or_else(|_| Err("fill_quarter thread panicked".into())),
                h_sht.join().unwrap_or_else(|_| Err("sharc_train thread panicked".into())),
                h_wrf.join().unwrap_or_else(|_| Err("water_refl thread panicked".into())),
                h_grf.join().unwrap_or_else(|_| Err("glass_refl thread panicked".into())),
                h_s3o.join().unwrap_or_else(|_| Err("stage3_opaque_out thread panicked".into())),
                h_frr.join().unwrap_or_else(|_| Err("finalize_rr_guides thread panicked".into())),
            )
        });

        let mut this = Self {
            reference: reference?,
            build_layers: build_layers?,
            fill: fill?,
            fill_3q: fill_3q?,
            fill_half: fill_half?,
            fill_quarter: fill_quarter?,
            fill_restir_di: None,
            fill_restir_gi: None,
            fill_restir_digi: None,
            sharc_train: sharc_train?,
            sharc_resolve: create_compute_pso(device, &global_rs, &sh_res, "sharc_resolve")?,
            subsampling_compact: create_compute_pso(device, &global_rs, &sub_cmp, "subsampling_compact")?,
            denoise_spechitt: create_compute_pso(device, &global_rs, &dn_hit, "denoise_spechitt")?,
            prepare_rr_guides: create_compute_pso(device, &global_rs, &rr_gds, "prepare_rr_guides")?,
            sky_handoff: create_compute_pso(device, &global_rs, &sky_ho, "sky_handoff")?,
            skin_sss_prefilter: create_compute_pso(device, &global_rs, &sss_pre, "skin_sss_prefilter")?,
            skin_sss_resolve: create_compute_pso(device, &global_rs, &sss_res, "skin_sss_resolve")?,
            sync_hdr: create_compute_pso(device, &global_rs, &sync_hdr_dxil, "sync_hdr")?,
            stage3_opaque_out: stage3_opaque_out?,
            finalize_rr_guides: finalize_rr_guides?,
            water_refl: water_refl?,
            water_sun_shadow: create_compute_pso(device, &global_rs, &water_ss, "water_sun_shadow")?,
            cam_mlo_probe: create_compute_pso(device, &global_rs, &cam_mlo, "cam_mlo_probe")?,
            glass_refl: glass_refl?,
            glass_trans_rs,
            glass_trans_mip,
            glass_trans_blur,
            water_seabed_denoise,
            water_seabed_apply,
            ref_accum_rs,
            ref_accum,
            global_rs,
            shader_dir: dir.to_path_buf(),
            dxr12_active,
        };
        let _ = this.ensure_fill_restir(device, super::restir_mode())?;
        Ok(this)
    }

    /// Lazily loads and caches the ReSTIR DI/GI `PathTracer Fill` RTPSO for live mode switching.
    pub(crate) fn ensure_fill_restir(
        &mut self,
        device: &ID3D12Device,
        restir: super::RestirMode,
    ) -> Result<(), String> {
        let (slot, rgs_name, chs_name, label) = match restir {
            super::RestirMode::Off | super::RestirMode::Pt => return Ok(()),
            super::RestirMode::Di => (
                &mut self.fill_restir_di,
                "rtxpt_fill_restir_di_rgs",
                "rtxpt_fill_restir_di_chs",
                "fill_restir_di",
            ),
            super::RestirMode::Gi => (
                &mut self.fill_restir_gi,
                "rtxpt_fill_restir_gi_rgs",
                "rtxpt_fill_restir_gi_chs",
                "fill_restir_gi",
            ),
            super::RestirMode::Both => (
                &mut self.fill_restir_digi,
                "rtxpt_fill_restir_digi_rgs",
                "rtxpt_fill_restir_digi_chs",
                "fill_restir_digi",
            ),
        };
        if slot.is_none() {
            let rgs = load_dxil(&self.shader_dir, rgs_name)?;
            let chs = load_dxil(&self.shader_dir, chs_name)?;
            *slot = Some(create_rt_pipeline(
                device,
                &self.global_rs,
                &rgs,
                &chs,
                self.dxr12_active,
                label,
            )?);
            tracing::info!(label, "RTXPT v2 lazily loaded ReSTIR Fill RTPSO for live switch");
        }
        Ok(())
    }

    pub(crate) fn fill_restir_for(&self, restir: super::RestirMode) -> Option<&RtPipeline> {
        match restir {
            super::RestirMode::Di => self.fill_restir_di.as_ref(),
            super::RestirMode::Gi => self.fill_restir_gi.as_ref(),
            super::RestirMode::Both => self.fill_restir_digi.as_ref(),
            super::RestirMode::Off | super::RestirMode::Pt => None,
        }
    }

    pub(crate) fn stamp_mtime(dir: &Path) -> Option<std::time::SystemTime> {
        std::fs::metadata(dir.join("reload.stamp")).ok()?.modified().ok()
    }

    /// Hot-reloads all RTXPT v2 RTPSOs and compute PSOs from `self.shader_dir` while keeping
    /// the previous pipelines alive on `list` until all in-flight GPU frames retire.
    pub(crate) fn reload_from_disk(
        &mut self,
        device: &ID3D12Device,
        _list: &super::bridge::V2List<'_>,
    ) -> Result<(), String> {
        let fresh = Self::load_from_dir(device, &self.shader_dir, self.dxr12_active)?;
        let old = std::mem::replace(self, fresh);
        // Leak old pipelines briefly on hot-reload (dev-only path) so in-flight GPU lists stay safe.
        std::mem::forget(old);
        Ok(())
    }

    pub(crate) fn load(device: &ID3D12Device) -> Result<Self, String> {
        let caps = super::Capabilities::query(device);
        let want_dxr12 = caps.dxr12_ser_omm && super::dxr12_allowed();
        let (dir, is_dxr12) = find_shader_dir(want_dxr12)?;
        tracing::info!(
            dir = %dir.display(),
            raytracing_tier = caps.raytracing_tier,
            highest_sm = format_args!("{:#x}", caps.highest_sm),
            dxr12_ser_omm = is_dxr12,
            "RTXPT v2 loading unmodified RTXPT-v2 DXIL pipelines"
        );
        match Self::load_from_dir(device, &dir, is_dxr12) {
            Ok(p) => Ok(p),
            Err(first_err) if is_dxr12 => {
                tracing::warn!(
                    err = %first_err,
                    "RTXPT v2 DXR 1.2 SER pipeline load failed; falling back cleanly to DXR 1.1"
                );
                let (fallback_dir, _) = find_shader_dir(false)?;
                Self::load_from_dir(device, &fallback_dir, false)
            }
            Err(err) => Err(err),
        }
    }
}

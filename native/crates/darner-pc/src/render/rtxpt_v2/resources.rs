//! Clean per-resolution render targets, SHaRC hash buffers, upload rings, and probe buffer for RTXPT v2.

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

use super::abi::SampleConstants;

pub(crate) const RING_SLOTS: usize = 6;
pub(crate) const MAX_V2_LIGHTS: usize = 4096;
pub(crate) const MAX_V2_PROXIES: usize = 4096;
pub(crate) const DENOISING_LAYER_STRIDE: u32 = 80;
pub(crate) const DENOISING_LAYER_COUNT: u32 = 3;
pub(crate) const SHARC_CAPACITY: u32 = 1 << 20; // 1,048,576 hash grid entries (~40 MiB total)
pub(crate) const SHARC_PATH_STATE_STRIDE: u32 = 64;
pub(crate) const PROBE_BYTES: u64 = super::mat_audit::AUDIT_BUFFER_BYTES;
pub(crate) const CB_SLOT_STRIDE: u64 = 2048; // 256B aligned > sizeof(SampleConstants)=1456B

pub(crate) struct FrameResources {
    pub size: [u32; 2],
    pub line_stride: u32,
    pub plane_stride: u32,
    // Standard RTXPT outputs (`u0..u8`)
    pub output_color: ID3D12Resource,
    pub ref_accum: Option<ID3D12Resource>,
    pub throughput: ID3D12Resource,
    pub motion_vectors: ID3D12Resource,
    pub depth: ID3D12Resource,
    pub specular_hitt: ID3D12Resource,
    pub spec_hit_inst: ID3D12Resource,
    pub water_hit_t: ID3D12Resource,
    pub water_hit_inst: ID3D12Resource,
    pub water_refl_hist: [ID3D12Resource; 2],
    pub water_depth_hist: [ID3D12Resource; 2],
    pub prev_post_stage9_hdr: ID3D12Resource,
    pub glass_hit_t: ID3D12Resource,
    pub glass_hit_inst: ID3D12Resource,
    pub glass_refl_hist: [ID3D12Resource; 2],
    pub glass_depth_hist: [ID3D12Resource; 2],
    pub glass_trans_hist: [ID3D12Resource; 2],
    pub water_seabed_hist: [ID3D12Resource; 2],
    pub scratch_float1: ID3D12Resource,
    // Denoising layers (`u40`, `u42`, `u44`)
    pub denoising_layers_header: ID3D12Resource,
    pub denoising_layers_buffer: ID3D12Resource,
    pub stable_radiance: ID3D12Resource,
    // Official NVIDIA DLSS-RR guides (`u70..u73`)
    pub rr_diffuse_albedo: ID3D12Resource,
    pub rr_spec_albedo: ID3D12Resource,
    pub rr_normals_and_roughness: ID3D12Resource,
    pub rr_spec_motion_vectors: ID3D12Resource,
    pub rr_sss_guide: ID3D12Resource,
    // SHaRC per-thread training scratch (depends on resolution)
    pub sharc_path_state: ID3D12Resource,
    pub sharc_path_state_bytes: u64,
}

pub(crate) struct PersistentResources {
    // 4-frame ReBAR (`GPU_UPLOAD`) / `UPLOAD` rings (mapped permanently)
    pub sample_cb: ID3D12Resource,
    pub sample_cb_ptr: *mut u8,
    pub cloud_params_buf: ID3D12Resource,
    pub cloud_params_ptr: *mut u8,
    pub light_clips_buf: ID3D12Resource,
    pub light_clips_ptr: *mut u8,
    pub light_clips_gpu: ID3D12Resource,
    // Dedicated 4-frame upload rings for the pre-composite native water reflection pass (`441c0b3940ddfa2d`)
    pub water_sample_cb: ID3D12Resource,
    pub water_sample_cb_ptr: *mut u8,
    pub water_cloud_params_buf: ID3D12Resource,
    pub water_cloud_params_ptr: *mut u8,
    // SHaRC persistent voxel hash grid
    pub sharc_hash_entries: ID3D12Resource,
    pub sharc_accumulation: ID3D12Resource,
    pub sharc_resolved: ID3D12Resource,
    // 1x1 fallback cubemap + uniform 1x1 importance map
    pub fallback_cube: ID3D12Resource,
    #[allow(dead_code)]
    pub env_importance_map: ID3D12Resource,
    // 32 KiB forensic 1-pixel probe (`0..255`) + proactive material audit tables (`256..32767`)
    pub probe_gpu: ID3D12Resource,
    pub probe_zero: ID3D12Resource,
    pub probe_rb: ID3D12Resource,
    pub probe_rb_ptr: *const u8,
    // DEFAULT VRAM PBR material sidecar (`t8`, 81,920 x 32B = 2.5 MiB) patched incrementally via
    // dirty 2 KiB chunks from a 4-frame circular UPLOAD staging ring (zero PCIe reads on hits).
    pub material_sidecar_buf: ID3D12Resource,
    pub material_sidecar_stage: ID3D12Resource,
    pub material_sidecar_stage_ptr: *mut u8,
    pub material_sidecar_stage_bytes: u64,
    pub material_sidecar_stage_cursor: u64,
    pub material_sidecar_last_frame: Option<u64>,
}

// SAFETY: D3D12 resources and persistently mapped upload/readback pointers are synchronized behind our engine Mutex.
unsafe impl Send for PersistentResources {}

fn committed_buffer(
    device: &ID3D12Device,
    heap: D3D12_HEAP_TYPE,
    bytes: u64,
    flags: D3D12_RESOURCE_FLAGS,
    initial_state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource, String> {
    let props = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: bytes.max(256),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: flags,
    };
    let mut out: Option<ID3D12Resource> = None;
    // SAFETY: valid device and resource descriptor.
    unsafe {
        device.CreateCommittedResource(
            &props,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            initial_state,
            None,
            &mut out,
        )
    }
    .map_err(|e| format!("CreateCommittedResource(buf {bytes}B) failed: {e}"))?;
    out.ok_or_else(|| "CreateCommittedResource returned null".to_owned())
}

fn committed_tex2d(
    device: &ID3D12Device,
    width: u32,
    height: u32,
    array_size: u16,
    mips: u16,
    format: DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS,
    initial_state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource, String> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(width.max(1)),
        Height: height.max(1),
        DepthOrArraySize: array_size.max(1),
        MipLevels: mips.max(1),
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: flags,
    };
    super::bridge::create_tex2d_enhanced_with_layout(
        device,
        &desc,
        initial_state,
        &format!("rtxpt_v2_tex_{width}x{height}"),
    )
}

fn map_persistent(res: &ID3D12Resource) -> Result<*mut u8, String> {
    let mut ptr = std::ptr::null_mut();
    let empty = D3D12_RANGE { Begin: 0, End: 0 };
    // SAFETY: upload/readback buffer supports persistent CPU mapping.
    unsafe { res.Map(0, Some(&empty), Some(&mut ptr)) }
        .map_err(|e| format!("Map failed: {e}"))?;
    Ok(ptr.cast::<u8>())
}

/// Allocates a persistently CPU-mapped upload buffer in ReBAR VRAM (`D3D12_HEAP_TYPE_GPU_UPLOAD`)
/// when supported by Windows/driver, falling back cleanly to `D3D12_HEAP_TYPE_UPLOAD`.
pub(crate) fn upload_buffer(
    device: &ID3D12Device,
    bytes: u64,
    name: &str,
) -> Result<(ID3D12Resource, *mut u8), String> {
    let aligned = bytes.max(256);
    let mut use_rebar = false;
    let res = if crate::render::cvv::by_windows(device) {
        match committed_buffer(
            device,
            D3D12_HEAP_TYPE_GPU_UPLOAD,
            aligned,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COMMON,
        ) {
            Ok(r) => {
                use_rebar = true;
                r
            }
            Err(_) => committed_buffer(
                device,
                D3D12_HEAP_TYPE_UPLOAD,
                aligned,
                D3D12_RESOURCE_FLAG_NONE,
                D3D12_RESOURCE_STATE_GENERIC_READ,
            )?,
        }
    } else {
        committed_buffer(
            device,
            D3D12_HEAP_TYPE_UPLOAD,
            aligned,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )?
    };
    static LOG_ONCE: std::sync::Once = std::sync::Once::new();
    LOG_ONCE.call_once(|| {
        tracing::info!(
            rebar_gpu_upload = use_rebar,
            "RTXPT v2 upload_buffer heap mode"
        );
    });
    super::bridge::set_res_name(&res, || name.to_owned());
    let ptr = map_persistent(&res)?;
    Ok((res, ptr))
}

impl FrameResources {
    pub(crate) fn new(device: &ID3D12Device, size: [u32; 2]) -> Result<Self, String> {
        let [w, h] = size;
        let line_stride = w;
        let plane_stride = w * h;
        let layers_bytes = u64::from(plane_stride)
            * u64::from(DENOISING_LAYER_COUNT)
            * u64::from(DENOISING_LAYER_STRIDE);
        let sharc_w = w.div_ceil(4).max(1);
        let sharc_h = h.div_ceil(4).max(1);
        let sharc_path_state_bytes =
            u64::from(sharc_w) * u64::from(sharc_h) * u64::from(SHARC_PATH_STATE_STRIDE);

        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let st = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;

        Ok(Self {
            size,
            line_stride,
            plane_stride,
            output_color: committed_tex2d(device, w, h, 1, 1, DXGI_FORMAT_R16G16B16A16_FLOAT, uav, st)?,
            ref_accum: None,
            throughput: committed_tex2d(device, w, h, 1, 1, DXGI_FORMAT_R32_UINT, uav, st)?,
            motion_vectors: committed_tex2d(device, w, h, 1, 1, DXGI_FORMAT_R16G16_FLOAT, uav, st)?,
            depth: committed_tex2d(device, w, h, 1, 1, DXGI_FORMAT_R32_FLOAT, uav, st)?,
            specular_hitt: committed_tex2d(device, w, h, 1, 1, DXGI_FORMAT_R16_FLOAT, uav, st)?,
            spec_hit_inst: committed_tex2d(device, w, h, 1, 1, DXGI_FORMAT_R16_UINT, uav, st)?,
            water_hit_t: committed_tex2d(
                device,
                w,
                h,
                1,
                1,
                DXGI_FORMAT_R16_FLOAT,
                uav,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )?,
            water_hit_inst: committed_tex2d(
                device,
                w,
                h,
                1,
                1,
                DXGI_FORMAT_R16_UINT,
                uav,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )?,
            water_refl_hist: [
                committed_tex2d(
                    device,
                    w,
                    h,
                    1,
                    1,
                    DXGI_FORMAT_R16G16B16A16_FLOAT,
                    uav,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )?,
                committed_tex2d(
                    device,
                    w,
                    h,
                    1,
                    1,
                    DXGI_FORMAT_R16G16B16A16_FLOAT,
                    uav,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )?,
            ],
            water_depth_hist: [
                committed_tex2d(
                    device,
                    w,
                    h,
                    1,
                    1,
                    DXGI_FORMAT_R32_FLOAT,
                    uav,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )?,
                committed_tex2d(
                    device,
                    w,
                    h,
                    1,
                    1,
                    DXGI_FORMAT_R32_FLOAT,
                    uav,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )?,
            ],
            prev_post_stage9_hdr: committed_tex2d(
                device,
                w,
                h,
                1,
                1,
                DXGI_FORMAT_R16G16B16A16_FLOAT,
                uav,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )?,
            glass_hit_t: committed_tex2d(
                device,
                w,
                h,
                1,
                1,
                DXGI_FORMAT_R16_FLOAT,
                uav,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )?,
            glass_hit_inst: committed_tex2d(device, w, h, 1, 1, DXGI_FORMAT_R16_UINT, uav, st)?,
            glass_refl_hist: [
                committed_tex2d(
                    device,
                    w,
                    h,
                    1,
                    1,
                    DXGI_FORMAT_R16G16B16A16_FLOAT,
                    uav,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )?,
                committed_tex2d(
                    device,
                    w,
                    h,
                    1,
                    1,
                    DXGI_FORMAT_R16G16B16A16_FLOAT,
                    uav,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )?,
            ],
            glass_depth_hist: [
                committed_tex2d(
                    device,
                    w,
                    h,
                    1,
                    1,
                    DXGI_FORMAT_R32_FLOAT,
                    uav,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )?,
                committed_tex2d(
                    device,
                    w,
                    h,
                    1,
                    1,
                    DXGI_FORMAT_R32_FLOAT,
                    uav,
                    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                )?,
            ],
            glass_trans_hist: [
                committed_tex2d(
                    device,
                    (w >> 1).max(1),
                    (h >> 1).max(1),
                    1,
                    1,
                    DXGI_FORMAT_R16G16B16A16_FLOAT,
                    uav,
                    st,
                )?,
                committed_tex2d(
                    device,
                    (w >> 1).max(1),
                    (h >> 1).max(1),
                    1,
                    1,
                    DXGI_FORMAT_R16G16B16A16_FLOAT,
                    uav,
                    st,
                )?,
            ],
            water_seabed_hist: [
                committed_tex2d(
                    device,
                    w.div_ceil(2).max(1),
                    h.div_ceil(2).max(1),
                    1,
                    1,
                    DXGI_FORMAT_R16G16B16A16_FLOAT,
                    uav,
                    st,
                )?,
                committed_tex2d(
                    device,
                    w.div_ceil(2).max(1),
                    h.div_ceil(2).max(1),
                    1,
                    1,
                    DXGI_FORMAT_R16G16B16A16_FLOAT,
                    uav,
                    st,
                )?,
            ],
            scratch_float1: committed_tex2d(device, w, h, 1, 1, DXGI_FORMAT_R16_FLOAT, uav, st)?,
            denoising_layers_header: committed_tex2d(device, w, h, 4, 1, DXGI_FORMAT_R32_UINT, uav, st)?,
            denoising_layers_buffer: committed_buffer(device, D3D12_HEAP_TYPE_DEFAULT, layers_bytes, uav, st)?,
            stable_radiance: committed_tex2d(device, w, h, 1, 1, DXGI_FORMAT_R16G16B16A16_FLOAT, uav, st)?,
            rr_diffuse_albedo: committed_tex2d(device, w, h, 1, 1, DXGI_FORMAT_R16G16B16A16_FLOAT, uav, st)?,
            rr_spec_albedo: committed_tex2d(device, w, h, 1, 1, DXGI_FORMAT_R16G16B16A16_FLOAT, uav, st)?,
            rr_normals_and_roughness: committed_tex2d(device, w, h, 1, 1, DXGI_FORMAT_R16G16B16A16_FLOAT, uav, st)?,
            rr_spec_motion_vectors: committed_tex2d(device, w, h, 1, 1, DXGI_FORMAT_R32G32_FLOAT, uav, st)?,
            rr_sss_guide: committed_tex2d(device, w, h, 1, 1, DXGI_FORMAT_R16_FLOAT, uav, st)?,
            sharc_path_state: committed_buffer(device, D3D12_HEAP_TYPE_DEFAULT, sharc_path_state_bytes, uav, st)?,
            sharc_path_state_bytes,
        })
    }

    /// Lazily allocates the FP32 Reference accumulation target (`33–132 MiB`) only when `Mode::Reference` runs.
    pub(crate) fn ensure_ref_accum(&mut self, device: &ID3D12Device) -> Result<&ID3D12Resource, String> {
        if self.ref_accum.is_none() {
            let [w, h] = self.size;
            let tex = committed_tex2d(
                device,
                w,
                h,
                1,
                1,
                DXGI_FORMAT_R32G32B32A32_FLOAT,
                D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            )?;
            super::bridge::set_res_name(&tex, || "rtxpt_v2.ref_accum".to_owned());
            self.ref_accum = Some(tex);
        }
        Ok(self.ref_accum.as_ref().unwrap())
    }
}

impl PersistentResources {
    pub(crate) fn new(device: &ID3D12Device) -> Result<Self, String> {
        let cb_total = CB_SLOT_STRIDE * (RING_SLOTS * 2) as u64;
        let (sample_cb, sample_cb_ptr) = upload_buffer(device, cb_total, "rtxpt_v2.sample_cb")?;
        let (cloud_params_buf, cloud_params_ptr) =
            upload_buffer(device, 8192 * RING_SLOTS as u64, "rtxpt_v2.cloud_params")?;
        let light_clips_stride = (MAX_V2_LIGHTS * std::mem::size_of::<super::abi::RageLightClipData>()) as u64;
        let (light_clips_buf, light_clips_ptr) = upload_buffer(
            device,
            light_clips_stride * RING_SLOTS as u64,
            "rtxpt_v2.light_clips",
        )?;
        let light_clips_gpu = committed_buffer(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            light_clips_stride,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        )?;
        super::bridge::set_res_name(&light_clips_gpu, || "rtxpt_v2.light_clips_gpu".to_owned());
        let (water_sample_cb, water_sample_cb_ptr) =
            upload_buffer(device, cb_total * 3, "rtxpt_v2.water_sample_cb")?;
        let (water_cloud_params_buf, water_cloud_params_ptr) =
            upload_buffer(device, 8192 * (RING_SLOTS * 2) as u64, "rtxpt_v2.water_cloud_params")?;

        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let st = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let sharc_hash_entries = committed_buffer(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            u64::from(SHARC_CAPACITY) * 8,
            uav,
            st,
        )?;
        let sharc_accumulation = committed_buffer(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            u64::from(SHARC_CAPACITY) * 16,
            uav,
            st,
        )?;
        let sharc_resolved = committed_buffer(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            u64::from(SHARC_CAPACITY) * 16,
            uav,
            st,
        )?;

        let fallback_cube = committed_tex2d(
            device,
            4,
            4,
            6,
            1,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        )?;
        let env_importance_map = committed_tex2d(
            device,
            1,
            1,
            1,
            1,
            DXGI_FORMAT_R32_FLOAT,
            uav,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        )?;

        let probe_gpu = committed_buffer(device, D3D12_HEAP_TYPE_DEFAULT, PROBE_BYTES, uav, st)?;
        let probe_zero = committed_buffer(
            device,
            D3D12_HEAP_TYPE_UPLOAD,
            PROBE_BYTES,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )?;
        {
            let zp = map_persistent(&probe_zero)?;
            // SAFETY: `probe_zero` is permanently mapped for `PROBE_BYTES` bytes.
            unsafe { std::ptr::write_bytes(zp, 0, PROBE_BYTES as usize) };
        }
        let probe_rb = committed_buffer(
            device,
            D3D12_HEAP_TYPE_READBACK,
            PROBE_BYTES * RING_SLOTS as u64,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )?;
        let probe_rb_ptr = map_persistent(&probe_rb)? as *const u8;

        let sidecar_bytes = (super::material_sidecar::SIDECAR_TOTAL_SLOTS
            * std::mem::size_of::<super::material_sidecar::RageMaterialSidecar>()) as u64;
        let material_sidecar_buf = committed_buffer(
            device,
            D3D12_HEAP_TYPE_DEFAULT,
            sidecar_bytes,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        )?;
        super::bridge::set_res_name(&material_sidecar_buf, || "rtxpt_v2.material_sidecar".to_owned());
        let material_sidecar_stage_bytes = sidecar_bytes * (RING_SLOTS as u64);
        let material_sidecar_stage = committed_buffer(
            device,
            D3D12_HEAP_TYPE_UPLOAD,
            material_sidecar_stage_bytes,
            D3D12_RESOURCE_FLAG_NONE,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )?;
        super::bridge::set_res_name(&material_sidecar_stage, || "rtxpt_v2.material_sidecar_stage".to_owned());
        let material_sidecar_stage_ptr = map_persistent(&material_sidecar_stage)?;

        Ok(Self {
            sample_cb,
            sample_cb_ptr,
            cloud_params_buf,
            cloud_params_ptr,
            light_clips_buf,
            light_clips_ptr,
            light_clips_gpu,
            water_sample_cb,
            water_sample_cb_ptr,
            water_cloud_params_buf,
            water_cloud_params_ptr,
            sharc_hash_entries,
            sharc_accumulation,
            sharc_resolved,
            fallback_cube,
            env_importance_map,
            probe_gpu,
            probe_zero,
            probe_rb,
            probe_rb_ptr,
            material_sidecar_buf,
            material_sidecar_stage,
            material_sidecar_stage_ptr,
            material_sidecar_stage_bytes,
            material_sidecar_stage_cursor: 0,
            material_sidecar_last_frame: None,
        })
    }

    /// Incrementally patches ONLY dirty 2 KiB chunks of `material_sidecar` into the DEFAULT VRAM
    /// `material_sidecar_buf` (`t8`) on the GPU timeline, at most once per frame.
    /// Returns `(byte_offset = 0, element_count)` for `t_RageMaterialSidecar`.
    pub(crate) fn sync_material_sidecar(
        &mut self,
        list: &super::bridge::V2List<'_>,
        frame_tag: u64,
    ) -> (u64, u32) {
        let total = super::material_sidecar::SIDECAR_TOTAL_SLOTS;
        if self.material_sidecar_last_frame == Some(frame_tag) {
            return (0, total as u32);
        }
        self.material_sidecar_last_frame = Some(frame_tag);

        let Some((dirty_words, dirty_chunks)) = super::material_sidecar::take_dirty_chunks() else {
            return (0, total as u32);
        };

        let elem_bytes = std::mem::size_of::<super::material_sidecar::RageMaterialSidecar>() as u64;
        let chunk_slots = super::material_sidecar::SIDECAR_CHUNK_SLOTS;
        let chunk_bytes = (chunk_slots as u64) * elem_bytes;
        let need_bytes = (dirty_chunks as u64) * chunk_bytes;
        let start_off = if self.material_sidecar_stage_cursor + need_bytes > self.material_sidecar_stage_bytes {
            0
        } else {
            self.material_sidecar_stage_cursor
        };

        // Transition DEFAULT VRAM buffer -> COPY_DEST, issue coalesced contiguous chunk runs, restore SRV.
        let to_copy = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: non-owning clone valid for the duration of `ResourceBarrier`.
                    pResource: unsafe { std::mem::transmute_copy(&self.material_sidecar_buf) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    StateAfter: D3D12_RESOURCE_STATE_COPY_DEST,
                }),
            },
        };
        let to_srv = D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    // SAFETY: non-owning clone valid for the duration of `ResourceBarrier`.
                    pResource: unsafe { std::mem::transmute_copy(&self.material_sidecar_buf) },
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: D3D12_RESOURCE_STATE_COPY_DEST,
                    StateAfter: D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                }),
            },
        };

        // SAFETY: `list.list` is open; staging buffer is persistently mapped for `material_sidecar_stage_bytes`.
        unsafe {
            super::bridge::emit_enhanced_from_legacy(list, &[to_copy]);
            let mut stage_off = start_off;
            let mut run_start: Option<usize> = None;
            let num_chunks = super::material_sidecar::SIDECAR_NUM_CHUNKS;
            for chunk in 0..=num_chunks {
                let is_dirty = chunk < num_chunks && ((dirty_words[chunk >> 6] >> (chunk & 63)) & 1) != 0;
                match (run_start, is_dirty) {
                    (None, true) => run_start = Some(chunk),
                    (Some(s), false) => {
                        let run_chunks = chunk - s;
                        let run_slots = run_chunks * chunk_slots;
                        let run_bytes = (run_chunks as u64) * chunk_bytes;
                        let dst_slice = std::slice::from_raw_parts_mut(
                            self.material_sidecar_stage_ptr
                                .add(stage_off as usize)
                                .cast::<super::material_sidecar::RageMaterialSidecar>(),
                            run_slots,
                        );
                        super::material_sidecar::copy_slot_range(s * chunk_slots, dst_slice);
                        list.raw().CopyBufferRegion(
                            &self.material_sidecar_buf,
                            (s as u64) * chunk_bytes,
                            &self.material_sidecar_stage,
                            stage_off,
                            run_bytes,
                        );
                        stage_off += run_bytes;
                        run_start = None;
                    }
                    _ => {}
                }
            }
            super::bridge::emit_enhanced_from_legacy(list, &[to_srv]);
        }
        self.material_sidecar_stage_cursor = start_off + need_bytes;
        list.keep(&self.material_sidecar_buf);
        list.keep(&self.material_sidecar_stage);
        (0, total as u32)
    }

    pub(crate) fn write_sample_cb(&self, ring: usize, cb: &SampleConstants) -> u64 {
        let off = (ring % RING_SLOTS) as u64 * CB_SLOT_STRIDE;
        // SAFETY: `sample_cb_ptr` is permanently mapped for `2 * RING_SLOTS * CB_SLOT_STRIDE` bytes, and `sizeof(SampleConstants) < CB_SLOT_STRIDE`.
        unsafe {
            std::ptr::copy_nonoverlapping(
                (cb as *const SampleConstants).cast::<u8>(),
                self.sample_cb_ptr.add(off as usize),
                std::mem::size_of::<SampleConstants>(),
            );
            self.sample_cb.GetGPUVirtualAddress() + off
        }
    }

    /// Writes a dedicated `SampleConstants` slice for `SHaRC Train` (upstream `SharcIntegration.h:52-53`
    /// uses `bounce_count = 8, diffuse_bounce_count = 4` so the voxel radiance cache holds full
    /// multi-bounce indoor GI while primary `Fill` runs 2 diffuse bounces).
    pub(crate) fn write_sharc_sample_cb(&self, ring: usize, cb: &SampleConstants) -> u64 {
        let off = ((ring % RING_SLOTS) + RING_SLOTS) as u64 * CB_SLOT_STRIDE;
        // SAFETY: `sample_cb_ptr` is permanently mapped for `2 * RING_SLOTS * CB_SLOT_STRIDE` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(
                (cb as *const SampleConstants).cast::<u8>(),
                self.sample_cb_ptr.add(off as usize),
                std::mem::size_of::<SampleConstants>(),
            );
            self.sample_cb.GetGPUVirtualAddress() + off
        }
    }

    pub(crate) fn write_water_sample_cb(&self, ring: usize, cb: &SampleConstants) -> u64 {
        let off = (ring % RING_SLOTS) as u64 * CB_SLOT_STRIDE;
        // SAFETY: `water_sample_cb_ptr` is permanently mapped for `RING_SLOTS * CB_SLOT_STRIDE` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(
                (cb as *const SampleConstants).cast::<u8>(),
                self.water_sample_cb_ptr.add(off as usize),
                std::mem::size_of::<SampleConstants>(),
            );
            self.water_sample_cb.GetGPUVirtualAddress() + off
        }
    }

    pub(crate) fn write_glass_cb(&self, ring: usize, cb: &SampleConstants) -> u64 {
        let off = ((ring % RING_SLOTS) + RING_SLOTS) as u64 * CB_SLOT_STRIDE;
        // SAFETY: `water_sample_cb_ptr` is permanently mapped for `3 * RING_SLOTS * CB_SLOT_STRIDE` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(
                (cb as *const SampleConstants).cast::<u8>(),
                self.water_sample_cb_ptr.add(off as usize),
                std::mem::size_of::<SampleConstants>(),
            );
            self.water_sample_cb.GetGPUVirtualAddress() + off
        }
    }

    pub(crate) fn write_finalize_cb(&self, ring: usize, cb: &SampleConstants) -> u64 {
        let off = ((ring % RING_SLOTS) + RING_SLOTS * 2) as u64 * CB_SLOT_STRIDE;
        // SAFETY: `water_sample_cb_ptr` is permanently mapped for `3 * RING_SLOTS * CB_SLOT_STRIDE` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(
                (cb as *const SampleConstants).cast::<u8>(),
                self.water_sample_cb_ptr.add(off as usize),
                std::mem::size_of::<SampleConstants>(),
            );
            self.water_sample_cb.GetGPUVirtualAddress() + off
        }
    }

    pub(crate) fn write_glass_cloud_params(&self, ring: usize, data: &[f32]) -> (u64, u32) {
        let off = ((ring % RING_SLOTS) + RING_SLOTS) as u64 * 8192;
        let max_floats = 8192 / 4;
        let count_f32 = data.len().min(max_floats);
        // SAFETY: `water_cloud_params_ptr` is permanently mapped for `2 * RING_SLOTS * 8192` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(
                data.as_ptr().cast::<u8>(),
                self.water_cloud_params_ptr.add(off as usize),
                count_f32 * std::mem::size_of::<f32>(),
            );
        }
        (off, (count_f32 / 4).max(6) as u32)
    }

    pub(crate) fn write_water_cloud_params(&self, ring: usize, data: &[f32]) -> (u64, u32) {
        let off = (ring % RING_SLOTS) as u64 * 8192;
        let max_floats = 8192 / 4;
        let count_f32 = data.len().min(max_floats);
        // SAFETY: `water_cloud_params_ptr` is permanently mapped for `RING_SLOTS * 8192` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(
                data.as_ptr().cast::<u8>(),
                self.water_cloud_params_ptr.add(off as usize),
                count_f32 * std::mem::size_of::<f32>(),
            );
        }
        (off, (count_f32 / 4).max(6) as u32)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn write_cloud_params(
        &self,
        ring: usize,
        data: &[f32],
        glint_profiles: Option<&[[f32; 4]; 48]>,
        glint_tuning_0: [f32; 4],
        glint_tuning_1: [f32; 4],
        glint_meta: [f32; 4],
        prism_diff_0: [f32; 4],
        prism_diff_1: [f32; 4],
        skin_wet_params: [f32; 4],
        cloth_tuning: [f32; 4],
        bent_cone_diff_params: [f32; 4],
        bent_cone_params: [f32; 4],
        pom_params: [f32; 4],
        mat_tuning: [f32; 4],
    ) -> (u64, u32) {
        let slot = ring % RING_SLOTS;
        let off = (slot as u64) * 8192;
        // Reserve [450..497] for *scene+0x16A0 (entry 181) 16x3 float4 glint profiles,
        // [498..500] for glint scale/wet/fade/retroTilt, [501..502] for matId 25 prismatic+diffraction,
        // [507] for cloth sheen/aniso, [508] for BentCones diffuse, [509] for BentCones specOcc,
        // [510] for POM/s0, [511] for *scene+0x2C0 mat tuning. Distant lights use [9..392] (<= 393).
        let max_floats = 450 * 4;
        let count_f32 = data.len().min(max_floats);
        // SAFETY: `cloud_params_ptr` is permanently mapped for `RING_SLOTS * 8192` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(
                data.as_ptr().cast::<u8>(),
                self.cloud_params_ptr.add(off as usize),
                count_f32 * std::mem::size_of::<f32>(),
            );
            if let Some(gp) = glint_profiles {
                std::ptr::copy_nonoverlapping(
                    gp.as_ptr().cast::<u8>(),
                    self.cloud_params_ptr.add((off as usize) + 450 * 16),
                    48 * 16,
                );
            } else {
                std::ptr::write_bytes(self.cloud_params_ptr.add((off as usize) + 450 * 16), 0, 48 * 16);
            }
            for (idx, vec4) in [
                (498usize, glint_tuning_0),
                (499, glint_tuning_1),
                (500, glint_meta),
                (501, prism_diff_0),
                (502, prism_diff_1),
                (503, skin_wet_params),
                (507, cloth_tuning),
                (508, bent_cone_diff_params),
                (509, bent_cone_params),
                (510, pom_params),
                (511, mat_tuning),
            ] {
                std::ptr::copy_nonoverlapping(
                    vec4.as_ptr().cast::<u8>(),
                    self.cloud_params_ptr.add((off as usize) + idx * 16),
                    16,
                );
            }
        }
        (off, (count_f32 / 4).max(9) as u32)
    }

    pub(crate) fn write_light_clips(&self, ring: usize, clips: &[super::abi::RageLightClipData]) -> (u64, u32) {
        let slot = ring % RING_SLOTS;
        let stride = (MAX_V2_LIGHTS * std::mem::size_of::<super::abi::RageLightClipData>()) as u64;
        let off = (slot as u64) * stride;
        let count = clips.len().min(MAX_V2_LIGHTS);
        // SAFETY: `light_clips_ptr` is permanently mapped for `RING_SLOTS * stride` bytes.
        unsafe {
            if count > 0 {
                std::ptr::copy_nonoverlapping(
                    clips.as_ptr().cast::<u8>(),
                    self.light_clips_ptr.add(off as usize),
                    count * std::mem::size_of::<super::abi::RageLightClipData>(),
                );
            } else {
                std::ptr::write_bytes(
                    self.light_clips_ptr.add(off as usize),
                    0,
                    std::mem::size_of::<super::abi::RageLightClipData>(),
                );
            }
        }
        (off, count.max(1) as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn structured_ring_offsets_are_exact_element_multiples() {
        let clip_stride = (MAX_V2_LIGHTS * std::mem::size_of::<super::super::abi::RageLightClipData>()) as u64;
        for slot in 0..RING_SLOTS as u64 {
            assert_eq!((slot * clip_stride) % (std::mem::size_of::<super::super::abi::RageLightClipData>() as u64), 0);
            assert_eq!((slot * 112) % 16, 0);
            assert_eq!((slot * 8192) % 16, 0);
        }
    }
}

//! Offline Raw Frame Dumper (`DARNER_RTXPT_V2_DUMP=<dir>` or live IPC `dump <dir>`).
//!
//! Captures a frame's raw RAGE GPU inputs (G-buffers, depth, lights, shadow table,
//! camera, exposure, stock HDR) and RTXPT v2 pre-RR outputs so all material/lighting/guide
//! translation math and automated oracles can be verified offline in milliseconds.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

use super::frame_inputs::FrameSnapshot;

static ENV_DUMP_WRITTEN: AtomicBool = AtomicBool::new(false);
static DUMP_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static REQUESTED_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Saved texture descriptor in a readback buffer waiting >= 3 frames to flush to disk.
struct PendingTexDump {
    name: String,
    width: u32,
    height: u32,
    format: u32,
    row_pitch: u32,
    bytes: usize,
    readback: ID3D12Resource,
}

struct DumpState {
    dir: PathBuf,
    is_env_shot: bool,
    target_frame: u64,
    meta_json: String,
    raw_lights: Vec<u8>,
    raw_colors: Vec<u8>,
    raw_shadow_table: Vec<u8>,
    textures: Vec<PendingTexDump>,
}

static PENDING: Mutex<Option<DumpState>> = Mutex::new(None);

/// Schedules an on-demand raw frame dump into `dir` (repeatable via control IPC).
pub(crate) fn request_dump(dir: PathBuf) {
    *REQUESTED_DIR.lock().unwrap_or_else(|e| e.into_inner()) = Some(dir);
    DUMP_IN_FLIGHT.store(true, Ordering::Release);
}

/// True while an IPC dump request is queued or awaiting GPU readback + disk flush.
pub(crate) fn is_dump_busy() -> bool {
    DUMP_IN_FLIGHT.load(Ordering::Acquire)
}

/// True when either an IPC dump is active or the env-var dump has not finished yet.
pub(crate) fn is_dump_active() -> bool {
    is_dump_busy() || (super::dump_dir().is_some() && !ENV_DUMP_WRITTEN.load(Ordering::Relaxed))
}

fn bytes_per_pixel(fmt: i32) -> Option<u32> {
    match fmt {
        2 => Some(16),                          // R32G32B32A32_FLOAT
        10 | 16 | 17 => Some(8),                // R16G16B16A16_FLOAT / R32G32_FLOAT / R32G32_UINT
        24 | 26 | 28 | 29 | 67 | 87 => Some(4), // R10G10B10A2 / R11G11B10 / R8G8B8A8 / R9G9B9E5 / B8G8R8A8
        34 | 41 | 40 => Some(4),                // R16G16_FLOAT / R32_FLOAT / D32_FLOAT
        45 => Some(4),                          // D32_FLOAT_S8X24 (plane 0 = R32_FLOAT)
        54 => Some(2),                          // R16_FLOAT (e.g. `rtxpt_sss_guide`)
        _ => None,
    }
}

fn concrete_copy_format(fmt: i32) -> i32 {
    match fmt {
        27 => 28,                                // R8G8B8A8_TYPELESS -> UNORM
        19 | 20 | 21 | 39 | 40 | 44 | 45 | 46 => 41, // R32G8X24/D32_S8X24/R32_X8X24 (19..21), D32 (39..40), R24G8 (44..46) -> R32_FLOAT (plane 0)
        9 => 10,                                 // R16G16B16A16_TYPELESS -> FLOAT
        15 => 17,                                // R32G32_TYPELESS -> R32G32_UINT
        _ => fmt,
    }
}

fn enqueue_tex_copy(
    list: &crate::host::HostList,
    device: &ID3D12Device,
    name: impl Into<String>,
    src: &ID3D12Resource,
    w: u32,
    h: u32,
    subresource: u32,
) -> Option<PendingTexDump> {
    // SAFETY: live D3D12 texture resource.
    let desc = unsafe { src.GetDesc() };
    let fmt = concrete_copy_format(desc.Format.0);
    let bpp = bytes_per_pixel(fmt)?;
    let cw = (desc.Width as u32).min(w).max(1);
    let ch = desc.Height.min(h).max(1);
    let row_pitch = (cw * bpp).div_ceil(256) * 256;
    let total = (row_pitch as usize) * (ch as usize);

    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let rdesc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: total as u64,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut rb: Option<ID3D12Resource> = None;
    // SAFETY: creating a temporary 1-shot readback buffer for offline frame dump.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &rdesc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut rb,
            )
            .ok()?;
    }
    let rb = rb?;
    let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(rb.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT(fmt),
                    Width: cw,
                    Height: ch,
                    Depth: 1,
                    RowPitch: row_pitch,
                },
            },
        },
    };
    let src_loc = D3D12_TEXTURE_COPY_LOCATION {
        pResource: std::mem::ManuallyDrop::new(Some(src.clone())),
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource },
    };
    let src_box = D3D12_BOX { left: 0, top: 0, front: 0, right: cw, bottom: ch, back: 1 };
    // SAFETY: `list.list` is open; `rb` is COPY_DEST of exact footprint size; `src` is kept alive.
    unsafe {
        list.list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, Some(&src_box));
        let _ = std::mem::ManuallyDrop::into_inner(dst_loc.pResource);
        let _ = std::mem::ManuallyDrop::into_inner(src_loc.pResource);
    }
    list.keep(src);
    list.keep(&rb);
    Some(PendingTexDump {
        name: name.into(),
        width: cw,
        height: ch,
        format: fmt as u32,
        row_pitch,
        bytes: total,
        readback: rb,
    })
}

/// Captures a raw frame on either an IPC `dump <dir>` request or `DARNER_RTXPT_V2_DUMP_FRAME`,
/// and flushes the readback buffers to disk >= 3 frames later (atomically writing `dump-done.json`).
pub(crate) fn maybe_dump_frame(
    list: &crate::host::HostList,
    frame: u64,
    render: [u32; 2],
    snap: &FrameSnapshot,
    textures: &[(&'static str, &ID3D12Resource)],
    meta_json: String,
) {
    // 1. Flush any previously scheduled readback once GPU is >= 3 frames past it.
    {
        let mut guard = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(st) = guard.as_ref() {
            if frame >= st.target_frame + 3 {
                let st = guard.take().unwrap();
                if let Err(e) = flush_to_disk(&st.dir, &st) {
                    tracing::warn!(error = %e, dir = %st.dir.display(), "rtxpt_v2 offline frame dump failed");
                } else {
                    tracing::info!(dir = %st.dir.display(), frame = st.target_frame, count = st.textures.len(), "rtxpt_v2 offline raw frame dump written");
                }
                if st.is_env_shot {
                    ENV_DUMP_WRITTEN.store(true, Ordering::Release);
                } else {
                    DUMP_IN_FLIGHT.store(false, Ordering::Release);
                }
            }
            return;
        }
    }

    // 2. Check for an on-demand IPC dump request first, then fall back to one-shot env var dump.
    let ipc_dir = REQUESTED_DIR.lock().unwrap_or_else(|e| e.into_inner()).take();
    let (dir, is_env_shot) = if let Some(d) = ipc_dir {
        (d, false)
    } else if let Some(env_dir) = super::dump_dir() {
        if ENV_DUMP_WRITTEN.load(Ordering::Relaxed) || frame < super::dump_frame() {
            return;
        }
        (env_dir.clone(), true)
    } else {
        return;
    };

    let Some(host) = crate::host::host() else {
        if !is_env_shot {
            DUMP_IN_FLIGHT.store(false, Ordering::Release);
        }
        return;
    };
    let mut pending = Vec::with_capacity(textures.len() + 6);
    for &(name, tex) in textures {
        if let Some(item) = enqueue_tex_copy(list, &host.device, name, tex, render[0], render[1], 0) {
            pending.push(item);
        }
    }
    if let Some(ref cube) = snap.sky_cube {
        // SAFETY: live cubemap texture.
        let cd = unsafe { cube.GetDesc() };
        if cd.DepthOrArraySize >= 6 {
            let mips = u32::from(cd.MipLevels.max(1));
            let face_names = ["sky_face0_px", "sky_face1_nx", "sky_face2_py", "sky_face3_ny", "sky_face4_pz", "sky_face5_nz"];
            for (f, fname) in face_names.iter().enumerate() {
                let sub = (f as u32) * mips;
                if let Some(item) = enqueue_tex_copy(list, &host.device, *fname, cube, cd.Width as u32, cd.Height, sub) {
                    pending.push(item);
                }
            }
        }
    }
    for (slot, cube) in &snap.sky_cubes_extra {
        // SAFETY: live cubemap texture from sky-miss scene table.
        let cd = unsafe { cube.GetDesc() };
        if cd.DepthOrArraySize >= 6 {
            let mips = u32::from(cd.MipLevels.max(1));
            let face_names = ["px", "nx", "py", "ny", "pz", "nz"];
            for (f, fn_suf) in face_names.iter().enumerate() {
                let sub = (f as u32) * mips;
                let fname = format!("cube_s{slot}_f{f}_{fn_suf}");
                if let Some(item) = enqueue_tex_copy(list, &host.device, &fname, cube, cd.Width as u32, cd.Height, sub) {
                    pending.push(item);
                }
            }
        }
    }
    *PENDING.lock().unwrap_or_else(|e| e.into_inner()) = Some(DumpState {
        dir,
        is_env_shot,
        target_frame: frame,
        meta_json,
        raw_lights: snap.raw_lights_512b.clone(),
        raw_colors: snap.raw_colors_16b.clone(),
        raw_shadow_table: snap.raw_shadow_table_136b.clone(),
        textures: pending,
    });
}

/// Captures a pure untouched Stock GTA VI HDR + G-buffer raw frame dump when `Mode::Off`
/// receives a live IPC `dump <dir>` command.
#[allow(clippy::too_many_arguments)]
pub(crate) fn maybe_dump_stock_frame(
    list: &crate::host::HostList,
    render: [u32; 2],
    primary_color: &ID3D12Resource,
    primary_depth: &ID3D12Resource,
    primary_motion: &ID3D12Resource,
    depth_title: usize,
    pre_exposure: f32,
) {
    if !is_dump_busy() {
        return;
    }
    let frame = crate::queue::presented();
    let snap = super::frame_inputs::latest_snapshot();
    let gbuf = crate::dlss::rr::gbuffer::latest(depth_title);
    let resolve_title_tex = |ptr: usize| -> Option<ID3D12Resource> {
        if ptr == 0 {
            return None;
        }
        crate::dlss::input_resource(list, ptr as crate::object::This)
            .cloned()
            .or_else(|| crate::resource::host_copy(ptr as crate::object::This).map(|t| t.texture.clone()))
    };
    let resolve_slot = |slot: usize| -> Option<ID3D12Resource> {
        let bound = gbuf.as_ref()?;
        resolve_title_tex(crate::dlss::rr::gbuffer::slot_resource(bound, slot))
    };
    let g0 = resolve_slot(0);
    let g1 = resolve_slot(1);
    let g2 = resolve_slot(2);
    let ge3 = resolve_title_tex(snap.gbuf_extra3);
    let ge4 = resolve_title_tex(snap.gbuf_extra4);
    let gwet = resolve_title_tex(snap.gbuf_wetness);
    let mut tex_list: Vec<(&'static str, &ID3D12Resource)> = Vec::with_capacity(10);
    tex_list.push(("stock_color", primary_color));
    tex_list.push(("depth", primary_depth));
    tex_list.push(("motion", primary_motion));
    if let Some(ref t) = g0 { tex_list.push(("gbuf0_albedo", t)); }
    if let Some(ref t) = g1 { tex_list.push(("gbuf1_normals", t)); }
    if let Some(ref t) = g2 { tex_list.push(("gbuf2_specular", t)); }
    if let Some(ref t) = ge3 { tex_list.push(("gbuf_extra3", t)); }
    if let Some(ref t) = ge4 { tex_list.push(("gbuf_extra4", t)); }
    if let Some(ref t) = gwet { tex_list.push(("gbuf_wetness", t)); }
    if let Some(ref wt2d) = snap.water_trans_2d { tex_list.push(("water_trans_2d", wt2d)); }
    let inv_pre = if snap.inv_pre_exposure_val > 1e-4 {
        snap.inv_pre_exposure_val
    } else if pre_exposure > 1e-4 {
        1.0 / pre_exposure
    } else {
        1.0
    };
    let meta = format!(
        "{{\n  \"frame_idx\": {},\n  \"render\": [{}, {}],\n  \"mode\": \"Off\",\n  \"pre_exposure\": {:.6},\n  \"inv_pre_exposure\": {:.4},\n  \"title_exp_linear\": {:.6},\n  \"local_lights\": {},\n  \"sun_valid\": {}\n}}\n",
        frame,
        render[0],
        render[1],
        1.0 / inv_pre,
        inv_pre,
        snap.title_exp_linear,
        snap.local_lights.len(),
        snap.sun_valid,
    );
    maybe_dump_frame(list, frame, render, &snap, &tex_list, meta);
}

fn flush_to_disk(dir: &Path, st: &DumpState) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join("meta.json"), &st.meta_json)?;
    if !st.raw_lights.is_empty() {
        std::fs::write(dir.join("lights_512b.bin"), &st.raw_lights)?;
    }
    if !st.raw_colors.is_empty() {
        std::fs::write(dir.join("colors_16b.bin"), &st.raw_colors)?;
    }
    if !st.raw_shadow_table.is_empty() {
        std::fs::write(dir.join("shadow_table_136b.bin"), &st.raw_shadow_table)?;
    }
    let mut manifest = String::from("name,width,height,dxgi_format,row_pitch\n");
    let mut written_tex = 0usize;
    for t in &st.textures {
        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        // SAFETY: readback buffer finished >= 3 frames ago; mapping for read-only copy.
        if unsafe { t.readback.Map(0, None, Some(&mut ptr)) }.is_ok() && !ptr.is_null() {
            let slice = unsafe { std::slice::from_raw_parts(ptr as *const u8, t.bytes) };
            std::fs::write(dir.join(format!("{}.bin", t.name)), slice)?;
            unsafe { t.readback.Unmap(0, None) };
            manifest.push_str(&format!("{},{},{},{},{}\n", t.name, t.width, t.height, t.format, t.row_pitch));
            written_tex += 1;
        }
    }
    std::fs::write(dir.join("textures.csv"), manifest)?;
    let done_tmp = dir.join("dump-done.json.tmp");
    let done_final = dir.join("dump-done.json");
    let done_json = format!(
        "{{\n  \"frame\": {},\n  \"textures\": {}\n}}\n",
        st.target_frame, written_tex
    );
    std::fs::write(&done_tmp, done_json)?;
    let _ = std::fs::rename(&done_tmp, &done_final);
    Ok(())
}

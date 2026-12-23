//! 1-shot Offline Raw Frame Dumper (`DARNER_RTXPT_V2_DUMP=<dir>`).
//!
//! Captures ONE frozen frame's raw RAGE GPU inputs (G-buffers, depth, lights, shadow table,
//! camera, exposure, stock HDR) so all material/lighting/guide translation math can be tested
//! and inspected offline in milliseconds without relaunching GTA VI.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

use super::frame_inputs::FrameSnapshot;

static DUMP_SCHEDULED: AtomicBool = AtomicBool::new(false);
static DUMP_WRITTEN: AtomicBool = AtomicBool::new(false);

/// Saved texture descriptor in a readback buffer waiting >= 2 frames to flush to disk.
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
    target_frame: u64,
    meta_json: String,
    raw_lights: Vec<u8>,
    raw_colors: Vec<u8>,
    raw_shadow_table: Vec<u8>,
    textures: Vec<PendingTexDump>,
}

static PENDING: std::sync::Mutex<Option<DumpState>> = std::sync::Mutex::new(None);

fn bytes_per_pixel(fmt: i32) -> Option<u32> {
    match fmt {
        2 => Some(16),           // R32G32B32A32_FLOAT
        10 | 17 => Some(8),      // R16G16B16A16_FLOAT / R32G32_UINT
        24 | 26 | 28 | 29 | 67 | 87 => Some(4), // R10G10B10A2 / R11G11B10 / R8G8B8A8 / R9G9B9E5 / B8G8R8A8
        34 | 41 | 40 => Some(4), // R16G16_FLOAT / R32_FLOAT / D32_FLOAT
        45 => Some(4),           // D32_FLOAT_S8X24 (plane 0 = R32_FLOAT)
        _ => None,
    }
}

fn concrete_copy_format(fmt: i32) -> i32 {
    match fmt {
        27 => 28, // R8G8B8A8_TYPELESS -> UNORM
        39 | 40 | 44 | 45 => 41, // D32/R32G8X24 -> R32_FLOAT (plane 0)
        9 => 10,  // R16G16B16A16_TYPELESS -> FLOAT
        15 => 17, // R32G32_TYPELESS -> R32G32_UINT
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

/// Captures 1 raw frame on `DARNER_RTXPT_V2_DUMP_FRAME` (and flushes to disk >= 3 frames later).
pub(crate) fn maybe_dump_frame(
    list: &crate::host::HostList,
    frame: u64,
    render: [u32; 2],
    snap: &FrameSnapshot,
    textures: &[(&'static str, &ID3D12Resource)],
    meta_json: String,
) {
    let Some(dir) = super::dump_dir() else { return };
    if DUMP_WRITTEN.load(Ordering::Relaxed) {
        return;
    }
    // Flush previously scheduled dump once GPU is >= 3 frames past it.
    if DUMP_SCHEDULED.load(Ordering::Relaxed) {
        let mut guard = PENDING.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(st) = guard.as_ref()
            && frame >= st.target_frame + 3
        {
            let st = guard.take().unwrap();
            if let Err(e) = flush_to_disk(dir, &st) {
                tracing::warn!(error = %e, "rtxpt_v2 offline frame dump failed");
            } else {
                tracing::info!(dir = %dir.display(), frame = st.target_frame, count = st.textures.len(), "rtxpt_v2 offline raw frame dump written");
            }
            DUMP_WRITTEN.store(true, Ordering::Relaxed);
        }
        return;
    }
    if frame < super::dump_frame() {
        return;
    }
    let Some(host) = crate::host::host() else { return };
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
        target_frame: frame,
        meta_json,
        raw_lights: snap.raw_lights_512b.clone(),
        raw_colors: snap.raw_colors_16b.clone(),
        raw_shadow_table: snap.raw_shadow_table_136b.clone(),
        textures: pending,
    });
    DUMP_SCHEDULED.store(true, Ordering::Relaxed);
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
    for t in &st.textures {
        let mut ptr: *mut std::ffi::c_void = std::ptr::null_mut();
        // SAFETY: readback buffer finished >= 3 frames ago; mapping for read-only copy.
        if unsafe { t.readback.Map(0, None, Some(&mut ptr)) }.is_ok() && !ptr.is_null() {
            let slice = unsafe { std::slice::from_raw_parts(ptr as *const u8, t.bytes) };
            std::fs::write(dir.join(format!("{}.bin", t.name)), slice)?;
            unsafe { t.readback.Unmap(0, None) };
            manifest.push_str(&format!("{},{},{},{},{}\n", t.name, t.width, t.height, t.format, t.row_pitch));
        }
    }
    std::fs::write(dir.join("textures.csv"), manifest)?;
    Ok(())
}

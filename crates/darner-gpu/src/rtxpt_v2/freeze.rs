//! Darner-native Frozen-Frame Snapshot (`DARNER_RTXPT_V2_FREEZE=1`) for pixel-exact
//! Stock-to-Reference comparisons across all RTXPT v2 modes on the EXACT same frozen
//! ocean wave, clouds, foliage, sun, exposure, and character pose — zero game hacks!

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;

use crate::dlss::rr;
use crate::host::{HostList, host, transition};
use crate::rt::TopLevelSnapshot;

use super::frame_inputs::{self, FrameSnapshot};

/// Frozen-comparison mode (`DARNER_RTXPT_V2_FREEZE=time|gpu|off`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreezeKind {
    Off,
    /// True GTA VI engine time-freeze (`SET_TIME_SCALE=0.0`, `clock_pause=1`): simulation/waves/clouds/peds
    /// freeze completely while GTA VI's renderer, Halton sub-pixel jitter, and RTXPT RNG keep cycling every frame!
    Time,
    /// GPU texture/TLAS snapshot freeze inside `darner-gpu` (fixes a single rasterized frame & jitter).
    Gpu,
}

static FREEZE_ENV_KIND: OnceLock<FreezeKind> = OnceLock::new();
static FREEZE_CAPTURE_PENDING: AtomicBool = AtomicBool::new(false);
static FREEZE_ACTIVE: AtomicBool = AtomicBool::new(false);
static TIME_FREEZE_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Immutable GPU + CPU snapshot of one exact 3D frame (`F`) held in VRAM while frozen.
#[derive(Clone)]
pub(crate) struct FrozenFrame {
    pub render: [u32; 2],
    pub jitter: [f32; 2],
    pub pre_exposure_param: f32,
    pub view: rr::View,
    pub tlas: TopLevelSnapshot,
    pub snap: std::sync::Arc<FrameSnapshot>,
    pub primary_color: ID3D12Resource,
    pub primary_depth: ID3D12Resource,
    pub zero_motion: ID3D12Resource,
    pub gbuf0: Option<ID3D12Resource>,
    pub gbuf1: Option<ID3D12Resource>,
    pub gbuf2: Option<ID3D12Resource>,
    pub gbuf_extra3: Option<ID3D12Resource>,
    pub gbuf_extra4: Option<ID3D12Resource>,
    pub gbuf_wetness: Option<ID3D12Resource>,
    pub water_surface: Option<(ID3D12Resource, ID3D12Resource, f32)>,
    pub glass_layer: Option<ID3D12Resource>,
    pub glass_trans: Option<ID3D12Resource>,
}

static FROZEN_SLOT: Mutex<Option<FrozenFrame>> = Mutex::new(None);

/// Configured freeze mode from `DARNER_RTXPT_V2_FREEZE` (`time`/`1` = engine time-freeze, `gpu` = GPU snapshot).
pub fn kind() -> FreezeKind {
    *FREEZE_ENV_KIND.get_or_init(|| {
        let raw = std::env::var("DARNER_RTXPT_V2_FREEZE")
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        match raw.as_str() {
            "1" | "true" | "on" | "yes" | "time" | "engine" => FreezeKind::Time,
            "gpu" | "snapshot" => FreezeKind::Gpu,
            _ => FreezeKind::Off,
        }
    })
}

/// Whether GPU snapshot freeze mode was requested (`DARNER_RTXPT_V2_FREEZE=gpu`).
pub fn is_requested() -> bool {
    kind() == FreezeKind::Gpu
}

/// Whether engine time-freeze is currently engaged (`SET_TIME_SCALE=0`, `clock_pause=1`).
pub fn is_time_freeze_active() -> bool {
    TIME_FREEZE_ACTIVE.load(Ordering::Acquire)
}

/// Engages or disengages engine time-freeze (consumed by `darner-hle::trainer` on the script thread).
pub fn set_time_freeze(on: bool) {
    TIME_FREEZE_ACTIVE.store(on, Ordering::Release);
}

/// Whether a GPU frozen-frame snapshot is currently active (all modes re-render against it).
pub fn is_frozen() -> bool {
    FREEZE_ACTIVE.load(Ordering::Acquire)
}

/// Arms GPU snapshot capture on the current frame inside `dlss.rs`.
pub fn request_capture_now() {
    FREEZE_CAPTURE_PENDING.store(true, Ordering::Release);
}

/// Releases both engine time-freeze and GPU snapshot freeze and resumes live world updates.
pub fn unfreeze() {
    TIME_FREEZE_ACTIVE.store(false, Ordering::Release);
    FREEZE_CAPTURE_PENDING.store(false, Ordering::Release);
    FREEZE_ACTIVE.store(false, Ordering::Release);
    if let Ok(mut g) = FROZEN_SLOT.lock() {
        *g = None;
    }
    tracing::info!("RTXPT v2 freeze released (live world resumed)");
}

/// Clones the currently active frozen snapshot (cheap ref-counted ComPtr/Arc clones).
pub(crate) fn current() -> Option<FrozenFrame> {
    if !is_frozen() {
        return None;
    }
    FROZEN_SLOT.lock().ok()?.clone()
}

fn clone_texture_gpu(
    device: &ID3D12Device,
    list: &HostList,
    src: &ID3D12Resource,
    label: &str,
) -> Option<ID3D12Resource> {
    // SAFETY: `src` is a live D3D12 texture resource.
    let mut desc = unsafe { src.GetDesc() };
    desc.Flags = D3D12_RESOURCE_FLAG_NONE;
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let mut dst: Option<ID3D12Resource> = None;
    // SAFETY: creating a read-only DEFAULT snapshot copy matching `src` dimensions & format.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut dst,
            )
            .ok()?;
    }
    let dst = dst?;
    crate::host::name(&dst, || label.into());
    // SAFETY: `list.list` is open; `src` is in SRV state at `dlss.rs` dispatch time and restored immediately.
    unsafe {
        list.list.ResourceBarrier(&[transition(
            src,
            D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        list.list.CopyResource(&dst, src);
        list.list.ResourceBarrier(&[
            transition(
                src,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            ),
            transition(
                &dst,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            ),
        ]);
    }
    list.keep(src);
    list.keep(&dst);
    Some(dst)
}

fn create_zero_texture(
    device: &ID3D12Device,
    src: &ID3D12Resource,
    label: &str,
) -> Option<ID3D12Resource> {
    // SAFETY: `src` is a live D3D12 texture resource.
    let mut desc = unsafe { src.GetDesc() };
    desc.Flags = D3D12_RESOURCE_FLAG_NONE;
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let mut dst: Option<ID3D12Resource> = None;
    // SAFETY: D3D12 committed DEFAULT textures are guaranteed zero-initialized on creation.
    unsafe {
        device
            .CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &desc,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                None,
                &mut dst,
            )
            .ok()?;
    }
    let dst = dst?;
    crate::host::name(&dst, || label.into());
    Some(dst)
}

/// Captures a complete frozen GPU+CPU snapshot if `request_capture_now()` was armed on this frame.
#[allow(clippy::too_many_arguments)]
pub(crate) fn maybe_capture(
    list: &HostList,
    render: [u32; 2],
    jitter: [f32; 2],
    depth_title: usize,
    primary_color: &ID3D12Resource,
    primary_depth: &ID3D12Resource,
    primary_motion: &ID3D12Resource,
    pre_exposure_param: f32,
) -> bool {
    if !FREEZE_CAPTURE_PENDING.load(Ordering::Relaxed)
        || !FREEZE_CAPTURE_PENDING.swap(false, Ordering::AcqRel)
    {
        return false;
    }
    let Some(h) = host() else { return false };
    let device = &h.device;

    frame_inputs::poll_readbacks();
    let Some(view) = rr::lookup_view(render, jitter, depth_title) else {
        tracing::warn!("RTXPT v2 freeze capture deferred: missing camera view");
        FREEZE_CAPTURE_PENDING.store(true, Ordering::Release);
        return false;
    };
    let Some(tlas) = crate::rt::latest_top_level() else {
        tracing::warn!("RTXPT v2 freeze capture deferred: missing TLAS snapshot");
        FREEZE_CAPTURE_PENDING.store(true, Ordering::Release);
        return false;
    };
    let mut snap = (*frame_inputs::latest_snapshot()).clone();

    let Some(col_copy) = clone_texture_gpu(device, list, primary_color, "rtxpt_v2 frozen primary_color") else {
        return false;
    };
    let Some(dep_copy) = clone_texture_gpu(device, list, primary_depth, "rtxpt_v2 frozen primary_depth") else {
        return false;
    };
    let Some(zero_mv) = create_zero_texture(device, primary_motion, "rtxpt_v2 frozen zero_motion") else {
        return false;
    };

    let gbuf_bound = rr::gbuffer::latest(depth_title);
    let clone_gbuf_slot = |slot: usize, name: &str| -> Option<ID3D12Resource> {
        let bound = gbuf_bound.as_ref()?;
        let res_ptr = rr::gbuffer::slot_resource(bound, slot);
        if res_ptr == 0 {
            return None;
        }
        let tex = crate::resource::host_copy(res_ptr as crate::object::This)?;
        clone_texture_gpu(device, list, &tex.texture, name)
    };
    let gbuf0 = clone_gbuf_slot(0, "rtxpt_v2 frozen gbuf0");
    let gbuf1 = clone_gbuf_slot(1, "rtxpt_v2 frozen gbuf1");
    let gbuf2 = clone_gbuf_slot(2, "rtxpt_v2 frozen gbuf2");
    let gbuf_extra3 = (snap.gbuf_extra3 != 0)
        .then(|| crate::resource::host_copy(snap.gbuf_extra3 as crate::object::This))
        .flatten()
        .and_then(|t| clone_texture_gpu(device, list, &t.texture, "rtxpt_v2 frozen gbuf_extra3"));
    let gbuf_extra4 = (snap.gbuf_extra4 != 0)
        .then(|| crate::resource::host_copy(snap.gbuf_extra4 as crate::object::This))
        .flatten()
        .and_then(|t| clone_texture_gpu(device, list, &t.texture, "rtxpt_v2 frozen gbuf_extra4"));
    let gbuf_wetness = (snap.gbuf_wetness != 0)
        .then(|| crate::resource::host_copy(snap.gbuf_wetness as crate::object::This))
        .flatten()
        .and_then(|t| clone_texture_gpu(device, list, &t.texture, "rtxpt_v2 frozen gbuf_wetness"));

    let water_surface = rr::water::latest_surface(6).and_then(|(wtex, wdep, bias)| {
        let wt = clone_texture_gpu(device, list, &wtex, "rtxpt_v2 frozen water_tex")?;
        let wd = clone_texture_gpu(device, list, &wdep, "rtxpt_v2 frozen water_depth")?;
        Some((wt, wd, bias))
    });
    let glass_layer = rr::glass::latest_layer(6, render)
        .and_then(|gl| clone_texture_gpu(device, list, &gl, "rtxpt_v2 frozen glass_layer"));
    let glass_trans = rr::glass_trans::prepare_for_rtxpt_v2(list, render)
        .and_then(|gt| clone_texture_gpu(device, list, &gt, "rtxpt_v2 frozen glass_trans"));

    if let Some(ref cs) = snap.cloud_shadow.clone() {
        snap.cloud_shadow = clone_texture_gpu(device, list, cs, "rtxpt_v2 frozen cloud_shadow");
    }
    if let Some(ref sky) = snap.sky_cube.clone() {
        snap.sky_cube = clone_texture_gpu(device, list, sky, "rtxpt_v2 frozen sky_cube");
    }
    if let Some(ref exp) = snap.title_exposure.clone() {
        snap.title_exposure = clone_texture_gpu(device, list, exp, "rtxpt_v2 frozen title_exposure");
    }

    let inst_count = tlas.instance_count;
    let frozen = FrozenFrame {
        render,
        jitter,
        pre_exposure_param,
        view,
        tlas,
        snap: std::sync::Arc::new(snap),
        primary_color: col_copy,
        primary_depth: dep_copy,
        zero_motion: zero_mv,
        gbuf0,
        gbuf1,
        gbuf2,
        gbuf_extra3,
        gbuf_extra4,
        gbuf_wetness,
        water_surface,
        glass_layer,
        glass_trans,
    };

    let has_water = frozen.water_surface.is_some();
    let has_sky = frozen.snap.sky_cube.is_some();
    let has_cloud = frozen.snap.cloud_shadow.is_some();
    let has_exp = frozen.snap.title_exposure.is_some();
    let has_gbuf = frozen.gbuf0.is_some();

    if let Ok(mut g) = FROZEN_SLOT.lock() {
        *g = Some(frozen);
        FREEZE_ACTIVE.store(true, Ordering::Release);
    }

    tracing::info!(
        ?render,
        ?jitter,
        tlas_instances = inst_count,
        has_gbuf,
        has_water,
        has_sky,
        has_cloud,
        has_exp,
        "RTXPT v2 frozen-frame snapshot captured (all modes now render against this exact frozen frame)"
    );
    true
}

/// Copies the frozen 1x1 `title_exposure` onto GTA VI's live exposure texture so downstream
/// post-FX tonemapping has 0.000% exposure drift across all compared modes while frozen.
pub(crate) fn pin_live_exposure(list: &HostList, live_exposure: &ID3D12Resource) {
    let Some(frozen) = current() else { return };
    let Some(ref src) = frozen.snap.title_exposure else { return };
    // SAFETY: both are live 1x1 textures of identical format; verify desc match before CopyResource.
    let (sdesc, ddesc) = unsafe { (src.GetDesc(), live_exposure.GetDesc()) };
    if sdesc.Format != ddesc.Format || sdesc.Width != ddesc.Width || sdesc.Height != ddesc.Height {
        return;
    }
    // SAFETY: `list.list` is open; `src` is immutable SRV, `live_exposure` is SRV at `dlss.rs` entry.
    unsafe {
        list.list.ResourceBarrier(&[
            transition(src, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_SOURCE),
            transition(live_exposure, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_COPY_DEST),
        ]);
        list.list.CopyResource(live_exposure, src);
        list.list.ResourceBarrier(&[
            transition(src, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
            transition(live_exposure, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
        ]);
    }
    list.keep(src);
    list.keep(live_exposure);
}

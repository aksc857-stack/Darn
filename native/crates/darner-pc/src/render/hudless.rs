//! Pre-UI HUD-less capture and HDR10 ACES replay for frame generation UI exclusion.
//!
//! Verified shader hash pairs in GTA VI Series X mode (identical to `Sauce/crates/larp-gpu/src/draw/hud_v4.rs`):
//! - `UI_HDR`   (`gs = 0x88f437208de70cbf`, `ps = 0x6cf64d35bc433830`): draws UI onto `3840x2160` `R11G11B10_FLOAT` (26).
//! - `ACES_HDR` (`gs = 0x8652ce3974dde3c4`, `ps = 0x76cf21306691cd0c`): tone-maps/PQ-encodes that buffer into
//!              `3840x2160` `R10G10B10A2_UNORM` (24), which is the presented backbuffer `planes[0]`.
//! - `UI_SDR`   (`gs = 0x0602c2384acbb3b2`, `ps = 0xa78d088fa55aa495`): SDR direct UI composite onto `planes[0]` (28).
//!
//! Flow in HDR10:
//! 1. Right before `UI_HDR` draws into the `R11G11B10_FLOAT` intermediate, copy it to `pre_ui`.
//! 2. Right after `ACES_HDR` draws into `planes[0]`, replay `ACES_HDR` with `pre_ui` bound in place of the
//!    scene SRV (matched by exact card VA) into a private 4-slot `R10G10B10A2_UNORM` ring (`hudless_hdr`).
//! 3. `screen_generated.rs` takes the latest matching `hudless_hdr` and passes it to FSR 3.1.6 FG's
//!    `Configure::without_interface` so UI text, minimap, crosshair, and vignette are excluded from warping.
//!
//! Escape hatch: `DARNER_FG_HUDLESS=0` disables capture completely.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

/// Exact verified shader pairs (matches `Sauce/crates/larp-gpu/src/draw/hud_v4.rs` & `hudless.rs`).
pub(super) const UI_HDR: [Option<u64>; 3] = [None, Some(0x88f4_3720_8de7_0cbf), Some(0x6cf6_4d35_bc43_3830)];
pub(super) const ACES_HDR: [Option<u64>; 3] = [None, Some(0x8652_ce39_74dd_e3c4), Some(0x76cf_2130_6691_cd0c)];
pub(super) const UI_SDR: [Option<u64>; 3] = [None, Some(0x0602_c238_4acb_b3b2), Some(0xa78d_088f_a55a_a495)];

const RING_LEN: usize = 4;

static SHOWN: [AtomicUsize; 4] = [const { AtomicUsize::new(0) }; 4];
static SHOWN_NEXT: AtomicU32 = AtomicU32::new(0);
static SEEN_PLANES: Mutex<Vec<Vec<(u32, u32, u32, u32)>>> = Mutex::new(Vec::new());
static SEEN_DRAWS: Mutex<Vec<([Option<u64>; 3], u32, bool, bool, u32)>> = Mutex::new(Vec::new());
static FG_DRAWS_LOGGED: AtomicU32 = AtomicU32::new(0);

/// Private pre-UI `R11G11B10_FLOAT` copy captured right before `UI_HDR`.
struct PreUi {
    /// Unique `Tex::id` of the `R11G11B10_FLOAT` source texture that `UI_HDR` draws into.
    source_id: u32,
    size: [u32; 2],
    tex: ID3D12Resource,
}

/// Private 4-slot ring for output HUD-less textures (`DXGI_FORMAT(24)` HDR10 PQ or `DXGI_FORMAT(28)` SDR).
struct OutputRing {
    size: [u32; 2],
    format: DXGI_FORMAT,
    heap: Option<ID3D12DescriptorHeap>,
    rtvs: [D3D12_CPU_DESCRIPTOR_HANDLE; RING_LEN],
    textures: [ID3D12Resource; RING_LEN],
    next: usize,
}

// SAFETY: accessed only under `STATE` mutex.
unsafe impl Send for OutputRing {}

#[derive(Default)]
struct State {
    pre_ui: Option<PreUi>,
    ring: Option<OutputRing>,
    /// Most recent completed `(presented_picture_raw, hudless_texture)`.
    ready: Option<(usize, ID3D12Resource)>,
}

static STATE: Mutex<State> = Mutex::new(State { pre_ui: None, ring: None, ready: None });

thread_local! {
    /// Active `ACES_HDR` SRV override: `(source_tex_id, pre_ui_srv_slot, matched)`.
    static ACES_OVERRIDE: Cell<Option<(u32, u32, bool)>> = const { Cell::new(None) };
}

/// Guard that clears `ACES_OVERRIDE` on drop.
pub(super) struct OverrideGuard;
impl Drop for OverrideGuard {
    fn drop(&mut self) {
        ACES_OVERRIDE.with(|o| o.set(None));
    }
}

pub(super) fn begin_aces_override(source_id: u32, srv_slot: u32) -> OverrideGuard {
    ACES_OVERRIDE.with(|o| o.set(Some((source_id, srv_slot, false))));
    OverrideGuard
}

/// Called in `recorder.rs::slot_of` when an `ACES_HDR` replay is binding its tables.
#[inline]
pub(super) fn aces_override_tex(tex_id: u32) -> Option<u32> {
    ACES_OVERRIDE.with(|o| {
        let (want_id, slot, _) = o.get()?;
        if tex_id == want_id {
            o.set(Some((want_id, slot, true)));
            Some(slot)
        } else {
            None
        }
    })
}

pub(super) fn aces_override_active() -> bool {
    ACES_OVERRIDE.with(|o| o.get().is_some())
}

pub(super) fn aces_override_matched() -> bool {
    ACES_OVERRIDE.with(|o| o.get().is_some_and(|(_, _, matched)| matched))
}

fn diag_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        matches!(
            std::env::var("DARNER_FG_DIAG").ok().as_deref().map(str::trim),
            Some("1" | "on" | "ON" | "true" | "TRUE")
        )
    })
}

/// Pre-UI HUD-less capture toggle (`DARNER_FG_HUDLESS=0` escape hatch).
pub(super) fn capture_allowed() -> bool {
    static OFF: AtomicBool = AtomicBool::new(false);
    static CHECKED: AtomicBool = AtomicBool::new(false);
    if !CHECKED.load(Relaxed) {
        let off = std::env::var("DARNER_FG_HUDLESS")
            .is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false" | "no"));
        OFF.store(off, Relaxed);
        CHECKED.store(true, Relaxed);
        if off {
            tracing::info!("hudless: DARNER_FG_HUDLESS=0, pre-UI capture disabled");
        }
    }
    !OFF.load(Relaxed)
}

/// Records a presented texture address and logs `planes` layout once per distinct configuration.
pub(super) fn note_present(picture: &ID3D12Resource, planes_info: &[(u32, u32, u32, u32)], under: usize, has_over: bool) {
    let raw = picture.as_raw() as usize;
    if raw != 0 && !SHOWN.iter().any(|s| s.load(Relaxed) == raw) {
        let slot = (SHOWN_NEXT.fetch_add(1, Relaxed) as usize) % SHOWN.len();
        SHOWN[slot].store(raw, Relaxed);
    }
    let key = planes_info.to_vec();
    let mut seen = SEEN_PLANES.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&key) {
        seen.push(key);
        tracing::info!(
            planes = planes_info.len(),
            under,
            has_over,
            layout = ?planes_info,
            "hudless diag: present plane layout (colours, format, width, height)"
        );
    }
}

/// Diagnostic logger when `DARNER_FG_DIAG=1`.
pub(super) fn diag_draw(target: &ID3D12Resource, colours: u32, has_depth: bool, hashes: [Option<u64>; 3], triangle: bool) {
    if !diag_enabled() {
        return;
    }
    let raw = target.as_raw() as usize;
    let is_shown = raw != 0 && SHOWN.iter().any(|s| s.load(Relaxed) == raw);
    // SAFETY: plain query.
    let desc = unsafe { target.GetDesc() };
    let fmt = desc.Format.0 as u32;
    let full_size_rt = colours == 1 && !has_depth && desc.Width >= 2560 && desc.Height >= 1440;
    if !is_shown && !(full_size_rt && super::generate::is_on() && FG_DRAWS_LOGGED.load(Relaxed) < 40) {
        return;
    }
    let key = (hashes, colours, has_depth, triangle, fmt);
    let mut seen = SEEN_DRAWS.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < 80 && !seen.contains(&key) {
        seen.push(key);
        if !is_shown {
            FG_DRAWS_LOGGED.fetch_add(1, Relaxed);
        }
        tracing::info!(
            is_shown,
            w = desc.Width,
            h = desc.Height,
            fmt,
            vs = ?hashes[0].map(|h| format!("{h:#018x}")),
            gs = ?hashes[1].map(|h| format!("{h:#018x}")),
            ps = ?hashes[2].map(|h| format!("{h:#018x}")),
            colours,
            has_depth,
            triangle,
            "hudless diag: draw into target"
        );
    }
}

fn make_tex(device: &ID3D12Device, [w, h]: [u32; 2], format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS) -> Result<ID3D12Resource, String> {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: w.into(),
        Height: h,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    };
    let mut tex = None;
    // SAFETY: plain committed resource creation in COMMON state.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut tex) }
        .map_err(|e| format!("hudless texture: {e}"))?;
    tex.ok_or_else(|| "hudless texture: null".into())
}

fn ensure_ring(state: &mut State, device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT, rtv: bool) -> Result<(ID3D12Resource, D3D12_CPU_DESCRIPTOR_HANDLE), String> {
    let need = state.ring.as_ref().is_none_or(|r| r.size != size || r.format != format || (rtv && r.heap.is_none()));
    if need {
        let flags = if rtv { D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET } else { D3D12_RESOURCE_FLAG_NONE };
        let textures = [
            make_tex(device, size, format, flags)?,
            make_tex(device, size, format, flags)?,
            make_tex(device, size, format, flags)?,
            make_tex(device, size, format, flags)?,
        ];
        let mut rtvs = [D3D12_CPU_DESCRIPTOR_HANDLE::default(); RING_LEN];
        let heap = if rtv {
            let desc = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: RING_LEN as u32,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            };
            // SAFETY: plain RTV heap creation.
            let h: ID3D12DescriptorHeap = unsafe { device.CreateDescriptorHeap(&desc) }.map_err(|e| format!("hudless RTV heap: {e}"))?;
            let step = unsafe { device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) } as usize;
            let base = unsafe { h.GetCPUDescriptorHandleForHeapStart() }.ptr;
            for (i, tex) in textures.iter().enumerate() {
                let handle = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: base + i * step };
                // SAFETY: live texture with ALLOW_RENDER_TARGET.
                unsafe { device.CreateRenderTargetView(tex, None, handle) };
                rtvs[i] = handle;
            }
            Some(h)
        } else {
            None
        };
        state.ring = Some(OutputRing { size, format, heap, rtvs, textures, next: 0 });
    }
    let ring = state.ring.as_mut().ok_or("hudless ring missing")?;
    let i = ring.next % RING_LEN;
    ring.next = i + 1;
    Ok((ring.textures[i].clone(), ring.rtvs[i]))
}

fn barrier(list: &ID3D12GraphicsCommandList7, tex: &ID3D12Resource, from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES) {
    let b = D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: borrowed pointer for the duration of the barrier call.
                pResource: unsafe { std::mem::transmute_copy(tex) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: from,
                StateAfter: to,
            }),
        },
    };
    // SAFETY: caller ensures open list and valid states.
    unsafe { list.ResourceBarrier(&[b]) };
}

/// Captures the pre-UI buffer right before `UI_HDR` (`R11G11B10_FLOAT`) or `UI_SDR` (`R8G8B8A8_UNORM`).
/// `rt` must currently be in `D3D12_RESOURCE_STATE_RENDER_TARGET`.
pub(super) fn capture_before_draw(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList7,
    rt: &ID3D12Resource,
    rt_tex_id: u32,
    hashes: [Option<u64>; 3],
    colours: u32,
    has_depth: bool,
) {
    if !capture_allowed() || !super::generate::fsr_on() || colours != 1 || has_depth {
        return;
    }
    // SAFETY: plain query.
    let desc = unsafe { rt.GetDesc() };
    let size = [desc.Width as u32, desc.Height];
    if size[0] < 1280 || size[1] < 720 {
        return;
    }
    if hashes == UI_HDR && desc.Format == DXGI_FORMAT_R11G11B10_FLOAT {
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let need = st.pre_ui.as_ref().is_none_or(|p| p.size != size);
        if need {
            match make_tex(device, size, DXGI_FORMAT_R11G11B10_FLOAT, D3D12_RESOURCE_FLAG_NONE) {
                Ok(tex) => {
                    tracing::info!(?size, "hudless: allocated pre-UI HDR intermediate copy (R11G11B10_FLOAT)");
                    st.pre_ui = Some(PreUi { source_id: rt_tex_id, size, tex });
                }
                Err(why) => {
                    static SAID: OnceLock<()> = OnceLock::new();
                    SAID.get_or_init(|| tracing::warn!("hudless: failed to allocate pre-UI texture: {why}"));
                    return;
                }
            }
        }
        let Some(pre) = st.pre_ui.as_mut() else { return };
        pre.source_id = rt_tex_id;
        barrier(list, rt, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
        barrier(list, &pre.tex, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST);
        // SAFETY: same size & format, open list.
        unsafe { list.CopyResource(&pre.tex, rt) };
        barrier(list, &pre.tex, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON);
        barrier(list, rt, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET);
        static ONCE: OnceLock<()> = OnceLock::new();
        ONCE.get_or_init(|| tracing::info!(?size, tex_id = rt_tex_id, "hudless: captured pre-UI HDR frame before UI_HDR"));
    } else if hashes == UI_SDR && desc.Format == DXGI_FORMAT_R8G8B8A8_UNORM {
        let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
        let Ok((dst, _)) = ensure_ring(&mut st, device, size, DXGI_FORMAT_R8G8B8A8_UNORM, false) else { return };
        barrier(list, rt, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_SOURCE);
        barrier(list, &dst, D3D12_RESOURCE_STATE_COMMON, D3D12_RESOURCE_STATE_COPY_DEST);
        // SAFETY: same size & format, open list.
        unsafe { list.CopyResource(&dst, rt) };
        barrier(list, &dst, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COMMON);
        barrier(list, rt, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_RENDER_TARGET);
        st.ready = Some((rt.as_raw() as usize, dst));
        static ONCE: OnceLock<()> = OnceLock::new();
        ONCE.get_or_init(|| tracing::info!(?size, "hudless: captured pre-UI SDR frame before UI_SDR"));
    }
}

/// Returns `(source_va, pre_ui_tex, output_hdr_tex, output_rtv)` to replay `ACES_HDR`, if ready.
pub(super) fn prepare_aces_replay(
    device: &ID3D12Device,
    target: &ID3D12Resource,
) -> Option<(u32, ID3D12Resource, ID3D12Resource, D3D12_CPU_DESCRIPTOR_HANDLE)> {
    if !capture_allowed() || !super::generate::fsr_on() {
        return None;
    }
    // SAFETY: plain query.
    let desc = unsafe { target.GetDesc() };
    if desc.Format != DXGI_FORMAT_R10G10B10A2_UNORM {
        return None;
    }
    let size = [desc.Width as u32, desc.Height];
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let (source_id, pre_tex) = {
        let pre = st.pre_ui.as_ref()?;
        if pre.size != size {
            return None;
        }
        (pre.source_id, pre.tex.clone())
    };
    let (out_tex, out_rtv) = ensure_ring(&mut st, device, size, DXGI_FORMAT_R10G10B10A2_UNORM, true).ok()?;
    Some((source_id, pre_tex, out_tex, out_rtv))
}

/// Marks a replayed HDR10 HUD-less texture as ready for `picture_raw`.
pub(super) fn finish_aces_replay(picture_raw: usize, out_tex: ID3D12Resource) {
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    st.ready = Some((picture_raw, out_tex));
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| tracing::info!("hudless: ACES HDR10 pre-UI replay active for FSR FG"));
}

/// Takes the latest HUD-less texture strictly matching `picture_raw` (guarantees same-frame pairing).
pub(super) fn take_ready(picture_raw: usize) -> Option<ID3D12Resource> {
    let mut st = STATE.lock().unwrap_or_else(|e| e.into_inner());
    if st.ready.as_ref().is_some_and(|(raw, _)| *raw == picture_raw) {
        st.ready.take().map(|(_, tex)| tex)
    } else {
        None
    }
}

pub(super) fn transition(list: &ID3D12GraphicsCommandList7, tex: &ID3D12Resource, from: D3D12_RESOURCE_STATES, to: D3D12_RESOURCE_STATES) {
    barrier(list, tex, from, to);
}

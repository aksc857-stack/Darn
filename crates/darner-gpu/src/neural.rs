//! DLSS 5 neural rendering, on the frame about to be shown (`DARNER_NR=1`).
//!
//! NVIDIA's feature 18 ("DLSSNR") is a post-process over the finished image:
//! colour in, colour out, with optional depth and motion vectors. It does not
//! trace rays — it reconstructs local tone and detail. The runtime
//! (`nvngx_dlssnr.dll`) does not export the NGX allocator or capability
//! parameters here, so the only way in is a host bridge
//! (`dlssnr_host.dll`, the community DLSS5-Neural-Render build), which owns
//! its own device and takes plain CPU buffers: 8-bit RGBA in and out, plus
//! float depth and motion.
//!
//! That shapes the whole design. A frame is read back from the card, handed
//! to the bridge, and uploaded again. It is off unless asked for, and a failed
//! or incompatible frame falls back to the title's normal present path.
//!
//! Switches:
//!
//! - `DARNER_NR` is the strength level, 0 to 4. The network runs **once per
//!   frame** regardless of this value: 2, 3, and 4 multiply the network's own
//!   intensity, tone, structure and skin parameters rather than calling it
//!   again. `1`, `true` and `on` mean one layer (the network at its own
//!   defaults). A second call over the same frame costs roughly ten times the
//!   first on this bridge (measured: 27 ms vs 341 ms), so extra passes are
//!   not an option.
//! - `DARNER_NR_HOST` / `DARNER_NR_RUNTIME` say where the bridge and the
//!   runtime live.
//! - `DARNER_NR_STYLE` (0..3), `DARNER_NR_INTENSITY` (0..1),
//!   `DARNER_NR_TONE` (-1..1), `DARNER_NR_STRUCTURE` (0..1),
//!   `DARNER_NR_SKIN` (0..1) tune it.
//! - `DARNER_NR_LOG` names the bridge's log file.
//! - `DARNER_NR_FLIP=<seconds>` is a measurement only: off that long, on that
//!   long, so both sides of its cost are seen in one scene.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::sync::OnceLock;

use darner_core::dlss5;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

use crate::host::Host;

/// The bridge's exports, as `dlssnr_host.dll` declares them.
type InitFn = unsafe extern "C" fn(i32, i32, i32, *const u16, *const u16) -> i32;
type CreateFn = unsafe extern "C" fn(i32, i32, i32) -> i32;
type ProcessFn = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void, i32) -> i32;
type OptionsFn = unsafe extern "C" fn(i32, i32, f32, f32, f32, f32, i32, i32, i32, i32, f32, f32);
type ResizeFn = unsafe extern "C" fn(i32, i32, i32) -> i32;

/// The switch: absent or `0` is off, `1`..`4` the strength the pass is asked for (see
/// [`layers`]). F1's DLSS 5 NEURAL RENDER row writes it.
pub(crate) const SWITCH: &str = "DARNER_NR";
/// The network's look, 0..3.
pub(crate) const STYLE: &str = "DARNER_NR_STYLE";
/// How much of the network's picture is mixed over the title's own frame, 0..1.
pub(crate) const INTENSITY: &str = "DARNER_NR_INTENSITY";
/// Local tone, -1..1.
pub(crate) const TONE: &str = "DARNER_NR_TONE";
/// How hard it rebuilds local detail, 0..1.
pub(crate) const STRUCTURE: &str = "DARNER_NR_STRUCTURE";
/// How hard it rebuilds skin, 0..1.
pub(crate) const SKIN_STRUCTURE: &str = "DARNER_NR_SKIN";

pub(crate) fn installed() -> bool {
    static INSTALLED: OnceLock<bool> = OnceLock::new();
    *INSTALLED.get_or_init(|| dlss5::find(&dlss5::overrides()).is_some())
}

/// While the title's own frame time (the gap between presents less what the
/// pass took) is above this, the pass stands aside: the title is loading a
/// district or storming through shaders, and the pass would only deepen it.
const STAND_ASIDE_MS: f64 = 150.0;

/// The bridge, loaded once.
struct Api {
    init: InitFn,
    create: CreateFn,
    process: ProcessFn,
    options: OptionsFn,
    resize: ResizeFn,
    /// The paths `init` is given, kept alive.
    runtime: Vec<u16>,
    log: Vec<u16>,
}

// SAFETY: plain function pointers into a library that is never unloaded, and
// two owned wide strings (no interior pointers).
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

impl Api {
    fn get() -> Option<&'static Api> {
        static API: OnceLock<Option<Api>> = OnceLock::new();
        API.get_or_init(|| {
            // SAFETY: loading a library and asking it for C functions with
            // the signatures its own header declares.
            unsafe { Self::load() }
        })
        .as_ref()
    }

    unsafe fn load() -> Option<Api> {
        let Some([path, runtime]) = dlss5::find(&dlss5::overrides()) else {
            tracing::warn!("neural rendering: missing DLLs; run `darner get-dlss5` and restart");
            return None;
        };
        let path_wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: an absolute path with a terminator, as in Streamline's loader.
        let module = unsafe {
            LoadLibraryExW(
                windows::core::PCWSTR(path_wide.as_ptr()),
                None,
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        }
            .inspect_err(|e| tracing::warn!(bridge = %path.display(), error = %e, "cannot load neural bridge")).ok()?;
        let sym = |name: &str| -> Option<*const c_void> {
            let name = std::ffi::CString::new(name).ok()?;
            // SAFETY: a loaded module, and a name with a terminator.
            let entry = unsafe { GetProcAddress(module, windows::core::PCSTR(name.as_ptr().cast())) };
            if entry.is_none() { tracing::warn!(?name, "missing neural bridge export"); }
            entry.map(|f| f as *const c_void)
        };
        // SAFETY: each export is that function.
        unsafe fn as_fn<T>(raw: *const c_void) -> T {
            unsafe { std::mem::transmute_copy(&raw) }
        }
        // SAFETY: the exports have the signatures above, as their header
        // declares them.
        let api = unsafe {
            Api {
                init: as_fn(sym("dlssnr_init")?),
                create: as_fn(sym("dlssnr_create_feature")?),
                process: as_fn(sym("dlssnr_process")?),
                options: as_fn(sym("dlssnr_set_options")?),
                resize: as_fn(sym("dlssnr_resize")?),
                runtime: runtime.as_os_str().encode_wide().chain([0]).collect(),
                log: wide(&std::env::var("DARNER_NR_LOG").unwrap_or_default()),
            }
        };
        tracing::info!(bridge = %path.display(), runtime = %runtime.display(), "DLSS 5 neural rendering: the host bridge is loaded");
        Some(api)
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Whether the pass is on now, in order: `DARNER_NR_FLIP` (a measurement run
/// flipping it mid-scene), `DARNER_NR` (F1's row, read every frame, so a
/// change takes effect on the next present), then off.
pub(crate) fn asked() -> bool {
    if let Some(on) = flipping() {
        return on;
    }
    layers() > 0
}

/// How many layers F1's row asks for: 0 is off, 1..4 multiplies the network's
/// strength by that many. One pass, not that many passes: a second pass over
/// the same frame costs ten times what the first did on this bridge (measured:
/// 27 ms against 341), and the upstream tool notes that extra passes add
/// noise. `DARNER_NR=1` is one layer, so the older on/off words still mean
/// what they did.
pub(crate) fn layers() -> u32 {
    std::env::var(SWITCH).map_or(0, |v| dlss5::strength(&v))
}

/// Measurement only: `DARNER_NR_FLIP=<seconds>` runs the pass off for that
/// many seconds, then on for as many, again and again, so both sides of its
/// cost are measured in one run and in the same scene.
fn flipping() -> Option<bool> {
    static STARTED: OnceLock<std::time::Instant> = OnceLock::new();
    let seconds: f64 = std::env::var("DARNER_NR_FLIP").ok()?.trim().parse().ok()?;
    if seconds <= 0.0 {
        return None;
    }
    let started = STARTED.get_or_init(std::time::Instant::now);
    let phase = (started.elapsed().as_secs_f64() / seconds) as u64;
    Some(phase % 2 == 1)
}

fn number<T: std::str::FromStr>(name: &str, fallback: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(fallback)
}

/// The five numbers F1's page sets — style, intensity, local tone, local
/// structure, skin structure — scaled by the layer count (`DARNER_NR`): 2X is
/// the same one pass with the strength numbers doubled. Compared frame to
/// frame so a changed value is handed to the bridge at once.
type Tuning = (i32, f32, f32, f32, f32);

fn tuning() -> Tuning {
    let gain = layers().max(1) as f32;
    (
        number::<i32>(STYLE, 0).clamp(0, 3),
        // Above 1 the runtime overshoots its own mix: the upstream tool offers
        // these uncapped, and that is what a layer is here.
        number::<f32>(INTENSITY, 1.0).clamp(0.0, 1.0) * gain,
        number::<f32>(TONE, 0.0).clamp(-1.0, 1.0) * gain,
        number::<f32>(STRUCTURE, 1.0).clamp(0.0, 1.0) * gain,
        (number::<f32>(SKIN_STRUCTURE, 0.5).clamp(0.0, 1.0) * gain).min(1.6),
    )
}

/// The bridge's tunables: `enabled, style, intensity, local tone, local
/// structure, skin structure, auto mask, UI correction, output view, output
/// mix, brightness, contrast`. The last two belong to the offline adapter's
/// own composite and stay neutral here.
fn configure(api: &Api, (style, intensity, tone, structure, skin): Tuning) {
    // SAFETY: a plain call into the bridge.
    unsafe { (api.options)(1, style, intensity, tone, structure, skin, 1, 0, 0, 2, 1.0, 1.0) };
    tracing::info!(
        style,
        intensity,
        tone,
        structure,
        skin,
        "neural rendering: the network's options are set"
    );
}

/// One frame's worth of buffers for a size: what a frame is read into, what
/// it goes back up from, and the texture the present copies into the back
/// buffer. Two are kept, so a frame still being shown is not written over.
struct Plane {
    /// Colour read back from the card, rows `pitch` apart.
    read: ID3D12Resource,
    /// The same pixels on their way back up, in the same layout.
    write: ID3D12Resource,
    /// The texture the present copies into the back buffer.
    texture: ID3D12Resource,
    /// Where the two buffers map, held for the bridge.
    read_at: *mut u8,
    write_at: *mut u8,
    rows: usize,
    pitch: usize,
    /// Tightly packed RGBA spans for swizzling BGRA or stripping row padding.
    /// Empty when we can use the mapped GPU buffers directly.
    source: Vec<u8>,
    result: Vec<u8>,
    swapped: bool,
}

// SAFETY: the two mapped pointers belong to resources this struct owns and
// are only touched from the present thread.
unsafe impl Send for Plane {}

impl Drop for Plane {
    fn drop(&mut self) {
        // SAFETY: the spans were mapped by `make` and the resources are alive.
        unsafe {
            if !self.read_at.is_null() {
                self.read.Unmap(0, None);
            }
            if !self.write_at.is_null() {
                self.write.Unmap(0, None);
            }
        }
    }
}

/// The pass: the bridge's resources for one frame size and the two lists
/// that carry a frame down to the host and back up.
pub(crate) struct Nr {
    size: [u32; 2],
    format: DXGI_FORMAT,
    /// A bridge or resource failure leaves the normal present path in use.
    failed: bool,
    planes: [Option<Plane>; 2],
    next: usize,
    /// The first frame after a break resets the network and is not shown.
    reset: bool,
    /// The numbers the bridge was last given ([`tuning`]): a change from
    /// F1's page is applied on the next present.
    tuned: Option<Tuning>,
    read_list: Option<crate::host::HostList>,
    write_list: Option<crate::host::HostList>,
    /// What the bridge is given for depth and motion: the pass runs on the
    /// finished image, so there is none to give it. Zeroed once per size.
    blank_motion: Vec<f32>,
    blank_depth: Vec<f32>,
    /// Frames run, and the summed read-back and network time.
    frames: u64,
    read_ms: f64,
    network_ms: f64,
    /// The last present the pass ran on, and what it cost: the title's own
    /// frame time is the gap between presents less this.
    seen: Option<std::time::Instant>,
    cost_ms: f64,
    /// Presents in a row the pass stood aside for, while the title was behind.
    held: u64,
}

/// The title frame and the properties used to copy it through the neural pass.
#[derive(Clone, Copy)]
struct Frame<'a> {
    texture: &'a ID3D12Resource,
    state: u32,
    size: [u32; 2],
    format: DXGI_FORMAT,
    order: u8,
}

/// A placed copy can reinterpret a typeless resource in the same format
/// family, but neither it nor the bridge converts HDR, signed or integer color.
fn channel_order(desc: &D3D12_RESOURCE_DESC, format: DXGI_FORMAT) -> Option<u8> {
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.SampleDesc.Count != 1
        || desc.DepthOrArraySize != 1 || desc.Width == 0 || desc.Height == 0
    {
        return None;
    }
    match (desc.Format, format) {
        (DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB,
         DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB) => Some(0),
        (DXGI_FORMAT_B8G8R8A8_TYPELESS | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
         DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB) => Some(1),
        _ => None,
    }
}

/// What a presented frame is shown from: the enhanced copy, or nothing (the
/// normal present path).
///
/// Runs on the present thread before the frame is copied to the back buffer.
/// A bridge failure is logged and turns the pass off for the rest of the run.
pub(crate) fn enhance(
    host: &Host,
    slot: &mut Option<Nr>,
    texture: &ID3D12Resource,
    state: u32,
    desc: &D3D12_RESOURCE_DESC,
    format: DXGI_FORMAT,
    gameplay: bool,
) -> Option<ID3D12Resource> {
    if !gameplay || !asked() {
        if let Some(nr) = slot { nr.interrupt(); }
        return None;
    }
    let Some(order) = channel_order(desc, format) else {
        if let Some(nr) = slot { nr.interrupt(); }
        static WARNED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::warn!(source = desc.Format.0, output = format.0, "neural rendering: bypassing an incompatible frame");
        }
        return None;
    };
    let size = [u32::try_from(desc.Width).ok()?, desc.Height];
    let api = Api::get()?;
    let nr = slot.get_or_insert_with(|| Nr::new(format));
    if nr.failed {
        return None;
    }
    // The title's own frame time: the gap since the last present less what the
    // pass itself took. While the title is far behind — a district loading, a
    // shader storm at the start — the pass would only add to it, so it stands
    // aside until the title is on its feet again. (Measured at the start of a
    // run: with the pass on, loading sat at 3 frames a second; it was the
    // pass, not the title.)
    let now = std::time::Instant::now();
    if let Some(seen) = nr.seen {
        let title_ms = (now - seen).as_secs_f64() * 1e3 - nr.cost_ms;
        if title_ms > STAND_ASIDE_MS {
            nr.seen = Some(now);
            nr.cost_ms = 0.0;
            nr.reset = true;
            nr.held += 1;
            if nr.held == 1 || nr.held.is_multiple_of(240) {
                tracing::info!(
                    title_ms,
                    held = nr.held,
                    "neural rendering: standing aside while the title is this far behind"
                );
            }
            return None;
        }
        if nr.held > 0 {
            tracing::info!(held = nr.held, "neural rendering: back on as the title caught up");
            nr.held = 0;
        }
    }
    nr.seen = Some(now);
    let frame = Frame { texture, state, size, format, order };
    // SAFETY: the caller's live texture, and this module's own resources.
    match unsafe { run(api, host, nr, frame) } {
        Ok(ready) => {
            nr.cost_ms = now.elapsed().as_secs_f64() * 1e3;
            ready
        }
        Err(why) => {
            tracing::warn!(error = %why, "neural rendering stopped; frames are shown as the title drew them");
            nr.failed = true;
            None
        }
    }
}

impl Nr {
    fn new(format: DXGI_FORMAT) -> Nr {
        Nr {
            size: [0, 0],
            format,
            failed: false,
            planes: [None, None],
            next: 0,
            reset: true,
            tuned: None,
            read_list: None,
            write_list: None,
            blank_motion: Vec::new(),
            blank_depth: Vec::new(),
            frames: 0,
            read_ms: 0.0,
            network_ms: 0.0,
            seen: None,
            cost_ms: 0.0,
            held: 0,
        }
    }

    fn interrupt(&mut self) {
        self.reset = true;
        self.seen = None;
        self.cost_ms = 0.0;
        self.held = 0;
    }
}

unsafe fn run(
    api: &Api,
    host: &Host,
    nr: &mut Nr,
    frame: Frame<'_>,
) -> Result<Option<ID3D12Resource>, String> {
    let Frame { size, format, order, .. } = frame;

    if nr.size != size || nr.format != format {
        if nr.size == [0, 0] {
            // SAFETY: the bridge's own init; the two strings outlive the call.
            let rc = unsafe { (api.init)(size[0] as i32, size[1] as i32, 1, api.runtime.as_ptr(), api.log.as_ptr()) };
            if rc == 0 {
                return Err("dlssnr_init refused".into());
            }
            // SAFETY: init returned success.
            if unsafe { (api.create)(size[0] as i32, size[1] as i32, 1) } == 0 {
                return Err("dlssnr_create_feature refused".into());
            }
        } else if nr.size != size {
            // SAFETY: the bridge is set up; another size is asked of it.
            let rc = unsafe { (api.resize)(size[0] as i32, size[1] as i32, 1) };
            if rc == 0 {
                // The bridge may still use the old dimensions for its buffer accesses.
                return Err(format!("dlssnr_resize refused {}x{}", size[0], size[1]));
            }
            tracing::info!(
                width = size[0],
                height = size[1],
                "neural rendering: resized"
            );
        }
        // SAFETY: plain creation of this module's own resources.
        nr.planes = [
            Some(unsafe { make(host, size, format, order)? }),
            Some(unsafe { make(host, size, format, order)? }),
        ];
        if nr.size != size {
            let pixels = size[0] as usize * size[1] as usize;
            nr.blank_motion = vec![0f32; pixels * 2];
            nr.blank_depth = vec![1f32; pixels];
        }
        nr.size = size;
        nr.format = format;
        nr.next = 0;
        nr.reset = true;
        nr.tuned = None;
    }
    // Apply F1's options after setting up the feature and again when changed.
    let wanted = tuning();
    if nr.tuned != Some(wanted) {
        configure(api, wanted);
        nr.tuned = Some(wanted);
    }
    let index = nr.next;
    nr.next ^= 1;
    let mut plane = nr.planes[index].take().ok_or("no plane")?;
    // SAFETY: the plane and frame are live; the lists are waited for in pass.
    let outcome = unsafe { pass(api, host, nr, &mut plane, frame) };
    nr.planes[index] = Some(plane);
    outcome
}

unsafe fn pass(
    api: &Api,
    host: &Host,
    nr: &mut Nr,
    plane: &mut Plane,
    frame: Frame<'_>,
) -> Result<Option<ID3D12Resource>, String> {
    let Frame { texture, state, size, format, .. } = frame;
    // Down: the frame as the title left it, into the read-back buffer.
    let down = take_list(host, &mut nr.read_list)?;
    // SAFETY: live resources; the list only records copies.
    unsafe {
        down.keep(texture);
        down.keep(&plane.read);
        let before = D3D12_RESOURCE_STATES(state as i32);
        if before != D3D12_RESOURCE_STATE_COPY_SOURCE {
            crate::barstat::rb(
                &down.list,
                &[crate::host::transition(texture, before, D3D12_RESOURCE_STATE_COPY_SOURCE)],
            );
        }
        down.list.CopyTextureRegion(
            &placed(&plane.read, plane.pitch as u32, size, format),
            0,
            0,
            0,
            &sub(texture),
            None,
        );
        if before != D3D12_RESOURCE_STATE_COPY_SOURCE {
            crate::barstat::rb(
                &down.list,
                &[crate::host::transition(texture, D3D12_RESOURCE_STATE_COPY_SOURCE, before)],
            );
        }
    }
    down.close();
    let began = std::time::Instant::now();
    host.execute(&[&down]);
    let read_ms = began.elapsed().as_secs_f64() * 1e3;
    nr.read_list = Some(down);

    // Through the bridge on the mapped spans if already tightly packed RGBA.
    let began = std::time::Instant::now();
    let (input, output) = if !plane.source.is_empty() {
        swap(plane, size, true);
        (
            plane.source.as_mut_ptr().cast::<c_void>(),
            plane.result.as_mut_ptr().cast::<c_void>(),
        )
    } else {
        (plane.read_at.cast(), plane.write_at.cast())
    };
    // (The pass runs on the finished image: no motion, no depth to give it.
    // Zeroed spans of the frame's size are what the offline adapter does.)
    let motion = nr.blank_motion.as_ptr() as *mut c_void;
    let depth = nr.blank_depth.as_ptr() as *mut c_void;
    let reset = nr.reset;
    // SAFETY: four spans the frame's size (colour, motion, depth, output).
    let ran = unsafe { (api.process)(input, motion, depth, output, i32::from(reset)) };
    if ran == 0 {
        return Err("dlssnr_process refused".into());
    }
    nr.reset = false;
    nr.frames += 1;
    nr.read_ms += read_ms;
    nr.network_ms += began.elapsed().as_secs_f64() * 1e3;
    if nr.frames.is_multiple_of(120) {
        tracing::info!(
            frames = nr.frames,
            layers = layers(),
            read_ms = nr.read_ms / nr.frames as f64,
            network_ms = nr.network_ms / nr.frames as f64,
            width = size[0],
            height = size[1],
            "neural rendering: per-frame cost so far"
        );
    }
    if reset {
        if nr.frames == 1 {
            tracing::info!("neural rendering: first world frame primes the bridge without replacing the picture");
        }
        return Ok(None);
    }
    if !plane.source.is_empty() {
        swap(plane, size, false);
    }

    // Up: the texture the present copies from.
    let up = take_list(host, &mut nr.write_list)?;
    // SAFETY: live resources; copies only.
    unsafe {
        up.keep(&plane.texture);
        up.keep(&plane.write);
        up.list.ResourceBarrier(&[crate::host::transition(
            &plane.texture,
            D3D12_RESOURCE_STATE_COMMON,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )]);
        up.list.CopyTextureRegion(
            &sub(&plane.texture),
            0,
            0,
            0,
            &placed(&plane.write, plane.pitch as u32, size, format),
            None,
        );
        up.list.ResourceBarrier(&[crate::host::transition(
            &plane.texture,
            D3D12_RESOURCE_STATE_COPY_DEST,
            D3D12_RESOURCE_STATE_COMMON,
        )]);
    }
    up.close();
    host.execute(&[&up]);
    nr.write_list = Some(up);
    Ok(Some(plane.texture.clone()))
}

/// Packs the readback rows for the bridge and unpacks the result for upload,
/// swapping red and blue in both directions only for BGRA.
fn swap(plane: &mut Plane, size: [u32; 2], down: bool) {
    let width = size[0] as usize;
    let row = width * 4;
    let (from, from_pitch, to, to_pitch) = if down {
        (plane.read_at, plane.pitch, plane.source.as_mut_ptr(), row)
    } else {
        (plane.result.as_mut_ptr(), row, plane.write_at, plane.pitch)
    };
    for y in 0..plane.rows {
        // SAFETY: the bridge span is tightly packed and the mapped rows use the GPU pitch.
        unsafe {
            let a = from.add(y * from_pitch).cast::<u32>();
            let b = to.add(y * to_pitch).cast::<u32>();
            if !plane.swapped {
                std::ptr::copy_nonoverlapping(a.cast::<u8>(), b.cast::<u8>(), row);
                continue;
            }
            for x in 0..width {
                let v = a.add(x).read_unaligned();
                // Green and alpha stay; blue and red change places.
                b.add(x).write_unaligned((v & 0xff00_ff00) | (v >> 16 & 0x0000_00ff) | (v << 16 & 0x00ff_0000));
            }
        }
    }
}

fn sub(texture: &ID3D12Resource) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a borrowed pointer the copy keeps alive on the list
        // (`keep` above); the location never releases it.
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    }
}

fn placed(buffer: &ID3D12Resource, pitch: u32, size: [u32; 2], format: DXGI_FORMAT) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as `sub`: borrowed, kept alive by the list.
        pResource: unsafe { std::mem::transmute_copy(buffer) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: format,
                    Width: size[0],
                    Height: size[1],
                    Depth: 1,
                    RowPitch: pitch,
                },
            },
        },
    }
}

/// A list of the pass's own, reset for this frame. A new one comes open and
/// empty: resetting it first would reset the allocator of a list that still
/// holds it (`new_list` leaves it open) and the card refuses.
fn take_list(host: &Host, slot: &mut Option<crate::host::HostList>) -> Result<crate::host::HostList, String> {
    match slot.take() {
        Some(list) => {
            list.reset();
            Ok(list)
        }
        None => host.new_list().map_err(|e| e.to_string()),
    }
}

/// The two buffers and the texture a frame goes through, for one size.
unsafe fn make(host: &Host, size: [u32; 2], format: DXGI_FORMAT, order: u8) -> Result<Plane, String> {
    let width = size[0];
    let height = size[1];
    // Rows of a placed copy sit 256 bytes apart, as the card requires.
    let pitch = (width as usize * 4).div_ceil(256) * 256;
    let total = (pitch * height as usize) as u64;
    // SAFETY: plain creation of this module's own resources.
    unsafe {
        let buffer = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: total,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let read = committed(
            host,
            D3D12_HEAP_TYPE_READBACK,
            &buffer,
            D3D12_RESOURCE_STATE_COPY_DEST,
            "read-back buffer",
        )?;
        let write = committed(
            host,
            D3D12_HEAP_TYPE_UPLOAD,
            &buffer,
            D3D12_RESOURCE_STATE_GENERIC_READ,
            "upload buffer",
        )?;
        let texture = committed(
            host,
            D3D12_HEAP_TYPE_DEFAULT,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(width),
                Height: height,
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: D3D12_RESOURCE_FLAG_NONE,
                ..Default::default()
            },
            D3D12_RESOURCE_STATE_COMMON,
            "enhanced texture",
        )?;
        let mut read_at = std::ptr::null_mut();
        read.Map(0, None, Some(&mut read_at))
            .map_err(|e| format!("read-back buffer map: {e}"))?;
        let mut write_at = std::ptr::null_mut();
        write
            .Map(0, None, Some(&mut write_at))
            .map_err(|e| format!("upload buffer map: {e}"))?;
        let swapped = order == 1;
        let span = if swapped || pitch != width as usize * 4 {
            vec![0u8; width as usize * 4 * height as usize]
        } else {
            Vec::new()
        };
        let swap = vec![0u8; span.len()];
        tracing::info!(
            width,
            height,
            pitch,
            bgra = swapped,
            "neural rendering: the frame's buffers are made"
        );
        Ok(Plane {
            read,
            write,
            texture,
            read_at: read_at.cast(),
            write_at: write_at.cast(),
            rows: height as usize,
            pitch,
            source: span,
            result: swap,
            swapped,
        })
    }
}

/// A committed resource in a heap of the given type.
unsafe fn committed(
    host: &Host,
    kind: D3D12_HEAP_TYPE,
    desc: &D3D12_RESOURCE_DESC,
    state: D3D12_RESOURCE_STATES,
    what: &str,
) -> Result<ID3D12Resource, String> {
    let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation; no clear value.
    unsafe {
        host.device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made)
            .map_err(|e| format!("{what}: {e}"))?;
    }
    made.ok_or_else(|| format!("{what}: none made"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    unsafe extern "C" fn init(_: i32, _: i32, _: i32, _: *const u16, _: *const u16) -> i32 { 1 }
    unsafe extern "C" fn create(_: i32, _: i32, _: i32) -> i32 { 1 }
    unsafe extern "C" fn options(
        _: i32, _: i32, _: f32, _: f32, _: f32, _: f32, _: i32, _: i32, _: i32, _: i32, _: f32, _: f32,
    ) {}

    #[test]
    fn only_compatible_eight_bit_colour_is_sent_to_the_bridge() {
        let mut desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 1920,
            Height: 1080,
            DepthOrArraySize: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Format: DXGI_FORMAT_R8G8B8A8_TYPELESS,
            ..Default::default()
        };
        assert_eq!(channel_order(&desc, DXGI_FORMAT_R8G8B8A8_UNORM), Some(0));
        assert_eq!(channel_order(&desc, DXGI_FORMAT_B8G8R8A8_UNORM), None);
        desc.Format = DXGI_FORMAT_R10G10B10A2_UNORM;
        assert_eq!(channel_order(&desc, DXGI_FORMAT_R8G8B8A8_UNORM), None);
        desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
        assert_eq!(channel_order(&desc, DXGI_FORMAT_B8G8R8A8_UNORM), Some(1));
        desc.SampleDesc.Count = 4;
        assert_eq!(channel_order(&desc, DXGI_FORMAT_B8G8R8A8_UNORM), None);
    }

    #[test]
    fn rows_are_tightly_packed_for_a_bridge_without_a_pitch_argument() {
        let Some(host) = crate::host::host() else { return };
        let size = [65, 2];
        for (format, order) in [(DXGI_FORMAT_R8G8B8A8_UNORM, 0), (DXGI_FORMAT_B8G8R8A8_UNORM, 1)] {
            // SAFETY: the plane is idle; the second row is in both mappings.
            unsafe {
                let mut plane = make(host, size, format, order).unwrap();
                let marker = [1u8, 2, 3, 4];
                std::ptr::copy_nonoverlapping(marker.as_ptr(), plane.read_at.add(plane.pitch), 4);
                swap(&mut plane, size, true);
                assert_eq!(plane.source[260..264], if order == 0 { marker } else { [3, 2, 1, 4] });
                plane.result.copy_from_slice(&plane.source);
                swap(&mut plane, size, false);
                assert_eq!(std::slice::from_raw_parts(plane.write_at.add(plane.pitch), 4), marker);
            }
        }
    }

    #[test]
    fn rejected_resize_preserves_the_previous_frame_resources() {
        static RESIZE_CALLED: AtomicBool = AtomicBool::new(false);
        static PROCESS_CALLED: AtomicBool = AtomicBool::new(false);

        unsafe extern "C" fn resize(width: i32, height: i32, _: i32) -> i32 {
            RESIZE_CALLED.store((width, height) == (128, 16), Ordering::Relaxed);
            0
        }
        unsafe extern "C" fn process(
            _: *mut c_void, _: *mut c_void, _: *mut c_void, _: *mut c_void, _: i32,
        ) -> i32 {
            PROCESS_CALLED.store(true, Ordering::Relaxed);
            0
        }
        let Some(host) = crate::host::host() else {
            eprintln!("no D3D12 host; skipped the rejected resize check");
            return;
        };
        let api = Api { init, create, process, options, resize, runtime: vec![0], log: vec![0] };
        let old_format = DXGI_FORMAT_R8G8B8A8_UNORM;
        let old_size = [64, 16];
        let mut nr = Nr::new(old_format);
        nr.size = old_size;
        // SAFETY: these are our test's resources, on the live host device.
        nr.planes = std::array::from_fn(|_| Some(unsafe { make(host, old_size, old_format, 0).expect("old plane") }));
        let read_pointers = |nr: &Nr| nr.planes.each_ref().map(|p| p.as_ref().unwrap().read_at);
        let old_read = read_pointers(&nr);
        nr.blank_motion = vec![0.0; 64 * 16 * 2];
        nr.blank_depth = vec![1.0; 64 * 16];
        nr.reset = false;
        nr.next = 1;

        let size = [128, 16];
        let format = DXGI_FORMAT_B8G8R8A8_UNORM;
        // SAFETY: the stand-in frame has the requested size and format.
        let input = unsafe { make(host, size, format, 1) }.expect("new frame");
        let frame = Frame { texture: &input.texture, state: 0, size, format, order: 1 };
        // SAFETY: the frame and planes are live; the stub never accesses their memory.
        let result = unsafe { run(&api, host, &mut nr, frame) };

        assert!(matches!(result, Err(ref why) if why == "dlssnr_resize refused 128x16"));
        assert!(RESIZE_CALLED.load(Ordering::Relaxed));
        assert!(!PROCESS_CALLED.load(Ordering::Relaxed));
        assert_eq!(nr.size, old_size);
        assert_eq!(nr.format, old_format);
        assert_eq!(read_pointers(&nr), old_read);
        assert_eq!(nr.next, 1);
        assert_eq!(nr.blank_motion.len(), 64 * 16 * 2);
        assert_eq!(nr.blank_depth.len(), 64 * 16);
        assert!(!nr.reset);
    }

    #[test]
    fn reset_output_is_never_presented() {
        const SIZE: [u32; 2] = [64, 2];
        const FORMAT: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
        static RESET: AtomicBool = AtomicBool::new(false);
        unsafe extern "C" fn resize(_: i32, _: i32, _: i32) -> i32 { 1 }
        unsafe extern "C" fn process(
            _: *mut c_void, _: *mut c_void, _: *mut c_void, out: *mut c_void, reset: i32,
        ) -> i32 {
            RESET.store(reset != 0, Ordering::Relaxed);
            // SAFETY: the test always processes a tightly packed SIZE frame.
            unsafe { out.cast::<u8>().write_bytes(0x7f, (SIZE[0] * SIZE[1] * 4) as usize) };
            1
        }

        let Some(host) = crate::host::host() else { return };
        let api = Api { init, create, process, options, resize, runtime: vec![0], log: vec![0] };
        // SAFETY: the test only copies from this live texture.
        let input = unsafe { make(host, SIZE, FORMAT, 0) }.unwrap();
        let frame = Frame { texture: &input.texture, state: 0, size: SIZE, format: FORMAT, order: 0 };
        let mut nr = Nr::new(FORMAT);
        for expect_reset in [true, false, true, false] {
            if expect_reset { nr.interrupt(); }
            // SAFETY: the stand-in frame and the bridge's buffers are live.
            let shown = unsafe { run(&api, host, &mut nr, frame) }.unwrap();
            assert_eq!(RESET.load(Ordering::Relaxed), expect_reset);
            assert_eq!(shown.is_none(), expect_reset);
        }
    }
}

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
//! to the bridge, and uploaded again, so the pass pays a round trip and one
//! hard wait on top of the network itself — about 20 ms at 2560x1440 on an
//! RTX 5070 Ti. It is off unless asked for, and every failure falls back to
//! showing the title's own frame.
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
//!   runtime live (the defaults are the ones it was developed against).
//! - `DARNER_NR_STYLE` (0..3), `DARNER_NR_INTENSITY` (0..1),
//!   `DARNER_NR_TONE` (-1..1), `DARNER_NR_STRUCTURE` (0..1),
//!   `DARNER_NR_SKIN` (0..1) tune it.
//! - `DARNER_NR_LOG` names the bridge's log file.
//! - `DARNER_NR_FLIP=<seconds>` is a measurement only: off that long, on that
//!   long, so both sides of its cost are seen in one scene.

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

use crate::host::Host;

/// The bridge's exports, as `dlssnr_host.dll` declares them.
type InitFn = unsafe extern "C" fn(i32, i32, i32, *const u16, *const u16) -> i32;
type CreateFn = unsafe extern "C" fn(i32, i32, i32) -> i32;
type ProcessFn = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void, i32) -> i32;
type OptionsFn = unsafe extern "C" fn(i32, i32, f32, f32, f32, f32, i32, i32, i32, i32, f32, f32);
type ResizeFn = unsafe extern "C" fn(i32, i32, i32) -> i32;

/// Where the bridge and the runtime are looked for, in order: the switch,
/// then a `dlss5` folder beside `darner.exe` (so a copy carries its own), then
/// the install this was developed against.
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

const HOST_NAME: &str = "dlssnr_host.dll";
const RUNTIME_NAME: &str = "nvngx_dlssnr.dll";
const BESIDE: &str = "dlss5";
/// The folder in the Darner home that `darner get-dlss5` fills.
const FETCHED: &str = "dlss5-sdk";
const DEVELOPED_AT: &str = r"E:\D5 RENDER\D5 Render\DLSS5控制台";

/// Whether the pass runs when nothing says otherwise. Off: it is a large share
/// of a frame, so it is asked for — `DARNER_NR=1`..`4`, or F1's DLSS 5 NEURAL
/// RENDER row — and never assumed.
const ON_BY_DEFAULT: bool = false;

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
        let path = locate("DARNER_NR_HOST", HOST_NAME, "native")?;
        let path_wide = wide(&path);
        // SAFETY: a path with a terminator.
        let module = unsafe { LoadLibraryW(windows::core::PCWSTR(path_wide.as_ptr())) }.ok()?;
        let sym = |name: &str| -> Option<*const c_void> {
            let name = std::ffi::CString::new(name).ok()?;
            // SAFETY: a loaded module, and a name with a terminator.
            unsafe { GetProcAddress(module, windows::core::PCSTR(name.as_ptr().cast())) }
                .map(|f| f as *const c_void)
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
                runtime: match locate("DARNER_NR_RUNTIME", RUNTIME_NAME, "payload") {
                    Some(found) => wide(&found),
                    None => return None,
                },
                log: wide(&std::env::var("DARNER_NR_LOG").unwrap_or_default()),
            }
        };
        tracing::info!(bridge = %path, "DLSS 5 neural rendering: the host bridge is loaded");
        Some(api)
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Where a file of the pass lives: the switch, else a `dlss5` folder beside
/// `darner.exe` (so a copied folder carries its own), else the install this
/// was written against. `developed` is that install's folder for the file.
fn locate(switch: &str, name: &str, developed: &str) -> Option<String> {
    if let Ok(given) = std::env::var(switch) {
        let given = given.trim();
        if !given.is_empty() {
            return Some(given.to_owned());
        }
    }
    let mut tried: Vec<std::path::PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        for candidate in [dir.join(BESIDE).join(name), dir.join(name)] {
            if candidate.is_file() {
                return Some(candidate.to_string_lossy().into_owned());
            }
            tried.push(candidate);
        }
    }
    // Where `darner get-dlss5` puts them: the Darner folder's `dlss5-sdk`, so F1 can turn
    // the pass on in a run that started without it, and so a start needs no switches.
    let home = std::env::var_os("DARNER_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(|dir| std::path::PathBuf::from(dir).join("darner")));
    if let Some(fetched) = home.map(|home| home.join(FETCHED).join(name)) {
        if fetched.is_file() {
            return Some(fetched.to_string_lossy().into_owned());
        }
        tried.push(fetched);
    }
    let stock = std::path::Path::new(DEVELOPED_AT).join(developed).join(name);
    if stock.is_file() {
        return Some(stock.to_string_lossy().into_owned());
    }
    tried.push(stock);
    tracing::warn!(
        file = name,
        "neural rendering: no such file, so the pass cannot be set up; tried {:?}",
        tried
    );
    None
}

/// The most layers F1's row offers: the network's own strength numbers
/// multiplied by this, in one pass.
pub(crate) const MAX_LAYERS: u32 = 4;

/// Whether the pass is on now, in order: `DARNER_NR_FLIP` (a measurement run
/// flipping it mid-scene), `DARNER_NR` (F1's row, read every frame, so a
/// change takes effect on the next present), then [`ON_BY_DEFAULT`].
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
    match std::env::var(SWITCH) {
        Ok(value) => {
            let value = value.trim();
            match value.parse::<u32>() {
                Ok(count) => count.min(MAX_LAYERS),
                Err(_) if value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("on") => 1,
                Err(_) => 0,
            }
        }
        Err(_) => u32::from(ON_BY_DEFAULT),
    }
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
    /// BGRA frames are given to the bridge as RGBA and put back: `source`
    /// and `result` are the two spans that happens in (empty for RGBA).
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
    /// 0 until the bridge has been set up; 2 once the pass has failed for
    /// good and every present goes back to the title's own frame.
    gravity: u8,
    planes: [Option<Plane>; 2],
    next: usize,
    /// The first frame of a run resets the network's temporal state.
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
    read_ns: f64,
    network_ns: f64,
    /// The last present the pass ran on, and what it cost: the title's own
    /// frame time is the gap between presents less this.
    seen: Option<std::time::Instant>,
    cost_ms: f64,
    /// Presents in a row the pass stood aside for, while the title was behind.
    held: u64,
    /// Whether the reason there is no pass was written out already.
    said: bool,
}

/// What a presented frame is shown from: the enhanced copy, or nothing (the
/// title's own texture).
///
/// Runs on the present thread before the frame is copied to the back buffer.
/// Any failure is logged and turns the pass off for the rest of the run, so a
/// frame that cannot go through presents exactly as it would have.
pub(crate) fn enhance(
    host: &Host,
    slot: &mut Option<Nr>,
    texture: &ID3D12Resource,
    state: u32,
    size: [u32; 2],
    format: DXGI_FORMAT,
    composed: bool,
) -> Option<ID3D12Resource> {
    // One look at what the present path actually offers, so a pass that does
    // not run says why.
    if asked() {
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
            // SAFETY: a live texture the caller is about to copy.
            let scene = unsafe { texture.GetDesc() };
            tracing::info!(
                composed,
                width = size[0],
                height = size[1],
                chain_format = format.0,
                scene_format = scene.Format.0,
                scene_width = scene.Width,
                scene_height = scene.Height,
                "neural rendering: asked for"
            );
        }
    }
    // (`composed` is only what the diagnostic above says: the pass feeds the
    // composer the enhanced base plane, so both paths use it.)
    if !asked() || size[0] == 0 || size[1] == 0 {
        return None;
    }
    let api = Api::get()?;
    let order = match format {
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => 0u8,
        DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => 1,
        _ => {
            let nr = slot.get_or_insert_with(|| Nr::new(format));
            if !nr.said {
                nr.said = true;
                tracing::warn!(
                    format = format.0,
                    "neural rendering needs an 8-bit back buffer (R8G8B8A8 or B8G8R8A8); the pass stays off"
                );
            }
            nr.gravity = 2;
            return None;
        }
    };
    let nr = slot.get_or_insert_with(|| Nr::new(format));
    if nr.gravity == 2 {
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
    // SAFETY: the caller's live texture, and this module's own resources.
    match unsafe { run(&api, host, nr, texture, state, [size[0], size[1]], format, order) } {
        Ok(ready) => Some(ready),
        Err(why) => {
            tracing::warn!(error = %why, "neural rendering stopped; frames are shown as the title drew them");
            nr.gravity = 2;
            None
        }
    }
}

impl Nr {
    fn new(format: DXGI_FORMAT) -> Nr {
        Nr {
            size: [0, 0],
            format,
            gravity: 1,
            planes: [None, None],
            next: 0,
            reset: true,
            tuned: None,
            read_list: None,
            write_list: None,
            blank_motion: Vec::new(),
            blank_depth: Vec::new(),
            frames: 0,
            read_ns: 0.0,
            network_ns: 0.0,
            seen: None,
            cost_ms: 0.0,
            held: 0,
            said: false,
        }
    }
}

unsafe fn run(
    api: &Api,
    host: &Host,
    nr: &mut Nr,
    texture: &ID3D12Resource,
    state: u32,
    size: [u32; 2],
    format: DXGI_FORMAT,
    order: u8,
) -> Result<ID3D12Resource, String> {
    // F1's five numbers are read every frame; a changed set goes to the
    // bridge before the next frame is processed, so the page is live.
    let wanted = tuning();
    if nr.tuned != Some(wanted) {
        configure(api, wanted);
        nr.tuned = Some(wanted);
    }
    if nr.size != size || nr.format != format || nr.planes.iter().any(Option::is_none) {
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
        } else {
            // SAFETY: the bridge is set up; another size is asked of it.
            let rc = unsafe { (api.resize)(size[0] as i32, size[1] as i32, 1) };
            tracing::info!(
                width = size[0],
                height = size[1],
                accepted = rc != 0,
                "neural rendering: resized"
            );
        }
        // SAFETY: plain creation of this module's own resources.
        nr.planes = [
            Some(unsafe { make(host, size, format, order)? }),
            Some(unsafe { make(host, size, format, order)? }),
        ];
        let pixels = size[0] as usize * size[1] as usize;
        nr.blank_motion = vec![0f32; pixels * 2];
        nr.blank_depth = vec![1f32; pixels];
        nr.size = size;
        nr.format = format;
        nr.next = 0;
        nr.reset = true;
    }
    let index = nr.next;
    nr.next ^= 1;
    let mut plane = nr.planes[index].take().ok_or("no plane")?;
    // SAFETY: every resource named below is alive for the call, and the two
    // lists are run and waited for before the values they wrote are read.
    let outcome = unsafe { pass(api, host, nr, &mut plane, texture, state, size, format) };
    // (The plane goes back whether or not the pass worked: a size that
    // failed step by step is not one to keep retrying, and a dead pass never
    // comes back here.)
    let ready = outcome?;
    nr.planes[index] = Some(plane);
    Ok(ready)
}

unsafe fn pass(
    api: &Api,
    host: &Host,
    nr: &mut Nr,
    plane: &mut Plane,
    texture: &ID3D12Resource,
    state: u32,
    size: [u32; 2],
    format: DXGI_FORMAT,
) -> Result<ID3D12Resource, String> {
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

    // Through the bridge, on the mapped spans themselves unless the back
    // buffer is BGRA (the bridge wants RGBA). The same two spans every frame:
    // the bridge keeps its staging keyed to the pointers it is handed.
    let began = std::time::Instant::now();
    let (input, output) = if plane.swapped {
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
    // SAFETY: four spans the frame's size (colour, motion, depth, output).
    let ran = unsafe { (api.process)(input, motion, depth, output, i32::from(nr.reset)) };
    if ran == 0 {
        return Err("dlssnr_process refused".into());
    }
    nr.reset = false;
    let network_ms = began.elapsed().as_secs_f64() * 1e3;
    if plane.swapped {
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
    // SAFETY: as above.
    host.execute(&[&up]);
    nr.write_list = Some(up);

    nr.frames += 1;
    nr.read_ns += read_ms;
    nr.network_ns += network_ms;
    // What this present paid for the pass: the next one's gap less this is the
    // title's own frame time ([`STAND_ASIDE_MS`]).
    nr.cost_ms = read_ms + network_ms;
    if nr.frames.is_multiple_of(120) {
        tracing::info!(
            frames = nr.frames,
            layers = layers(),
            read_ms = nr.read_ns / nr.frames as f64,
            network_ms = nr.network_ns / nr.frames as f64,
            width = size[0],
            height = size[1],
            "neural rendering: per-frame cost so far"
        );
    }
    Ok(plane.texture.clone())
}

/// Copies BGRA rows to RGBA (`into` the source span) or RGBA back to BGRA
/// (`into` the upload buffer).
fn swap(plane: &mut Plane, size: [u32; 2], down: bool) {
    let width = size[0] as usize;
    let (from, to): (*mut u8, *mut u8) = if down {
        (plane.read_at, plane.source.as_mut_ptr())
    } else {
        (plane.result.as_mut_ptr(), plane.write_at)
    };
    for y in 0..plane.rows {
        // SAFETY: both spans cover `rows * pitch` bytes of four-byte pixels.
        unsafe {
            let a = from.add(y * plane.pitch).cast::<u32>();
            let b = to.add(y * plane.pitch).cast::<u32>();
            for x in 0..width {
                let v = a.add(x).read_unaligned();
                // Green and alpha stay; blue and red change places.
                b.add(x).write_unaligned((v & 0x00ff_ff00) | (v >> 16 & 0x0000_00ff) | (v << 16 & 0x00ff_0000));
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
        let span = if swapped {
            vec![0u8; pitch * height as usize]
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

//! Intel XeSS Frame Generation (XeSS-FG, XeSS 3): frames made between the
//! title's, up to three for each one rendered (4x), on cards neither DLSS
//! Frame Generation nor FSR 3 frame generation has the presents on. Off by
//! default; loaded at run time from the folder `libxess.dll` was found in.
//!
//! - `DARNER_XESS_FG=1` (with `DARNER_XESS=1`): our swap chain is
//!   XeSS-FG's proxy swap chain, and every present is told the depth and
//!   motion vectors of the last upscaling submitted before it (the inputs
//!   XeSS-SR, DLSS Frame Generation and FSR 3 are given), with the camera's
//!   matrices. `libxess_fg.dll` and `libxell.dll`, beside `libxess.dll`, are
//!   loaded with their Authenticode signatures checked; nothing of Intel's
//!   is in this repository.
//! - How many frames: `DARNER_FRAMEGEN_X` (2, 3, 4: frames shown for each
//!   one rendered; more than the library takes is the most it takes), and
//!   the F1 menu's FRAME GENERATION, live. The XeSS-FG guide ("Requirements"):
//!   on non-Intel cards the most is one generated frame (2x); on Intel the
//!   driver says (and Intel Graphics Software can lower it).
//! - `DARNER_XELL_SLEEP=0`: XeLL's sleep is not called (its markers still
//!   are). XeSS-FG needs XeLL on every card ("XeSS-FG proxy swap chain will
//!   fail to initialize without XeLL context"); XeLL's checklist asks for
//!   `xellSleep` every frame, which waits on the presenting thread.
//!
//! The init flags (inverted depth, display-size motion vectors, motion
//! vectors with the jitter in them) are fixed when the swap chain is made,
//! which is at the title's first present, before its upscaling says them.
//! So the swap chain is made with [`start_flags`]: `DARNER_XESS_FG_FLAGS`
//! (`abi::INIT_*`, hex or decimal), else this title's, inverted depth only
//! (its upscaling asks FidelityFX for `0x29`: HDR, inverted depth and auto
//! exposure; first XeSS-FG run, 2026-12-02). An upscaling whose flags differ
//! leaves frame generation off for the run, with a warning naming the value
//! to set. The swap chain is not made again during the run: letting the
//! presenter go after the first upscaling, to make it again with the flags
//! then known, froze the title at its next present (the same run: "the
//! presenter was let go" was the log's last line at frame 969, "darner.exe
//! stopped interacting with Windows" a minute later, and the next present
//! never reached the swap chain's making). FSR 3 also makes its swap chain
//! once, at the start.
//!
//! Per present, in the last list before the Present (the list FSR 3's
//! prepare goes in): depth and motion vectors are tagged "only now", so
//! XeSS-FG records its copies there, from and back to the states the
//! submissions before this present left them in (only the line of
//! submissions orders the two, as for FSR 3). The frame's constants: the
//! view from the velocity pass's camera (`streamline::fsr::camera`, matched
//! to the upscaling as FSR 4 matches it; identity where none matched, as the
//! SDK's own sample passes), and a left-handed perspective from the
//! upscaling's near and far planes and vertical field of view, reversed for
//! inverted depth. The jitter and motion-vector scale are the upscaling's,
//! with `DARNER_XESS_JITTER` and `DARNER_XESS_MV`, as XeSS-SR takes them.
//! The interface is interpolated with the scene (XeSS-FG's default, its
//! guide's first recommendation); no colour without the interface is given.
//!
//! A present with no fresh upscaling (menus, loading screens, the title
//! presenting twice for one frame) turns frame generation off for it: a
//! present id with nothing tagged gives artefacts or nothing. XeSS-FG drops
//! its history when turned off, so the next upscaled present only shows its
//! own frame. shortcut: there is no movie gate; FSR 3 has none either.
//!
//! Not checked in the title yet (2026-12-02): no run with it, no capture.
//! The matrix conventions come from the SDK guide and sample, not from one.

pub(crate) mod abi;

use std::ffi::{CStr, c_char, c_void};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::*};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;

use crate::streamline::fsr::camera::Pose;
use crate::streamline::plan;

const FG_LIBRARY: &str = "libxess_fg.dll";
const XELL_LIBRARY: &str = "libxell.dll";

/// The flags the swap chain is made with when `DARNER_XESS_FG_FLAGS` is
/// unset: this title's (module docs).
const TITLE_FLAGS: u32 = abi::INIT_INVERTED_DEPTH;

/// The level XeSS-FG and XeLL are asked to log from.
const LOG_LEVEL: i32 = if cfg!(feature = "diagnostics") { abi::LOG_DEBUG } else { abi::LOG_WARNING };

/// The libraries' exports.
struct Fg {
    _fg: super::Library,
    _xell: super::Library,
    version: abi::Version,
    xell_version: abi::Version,
    tag_constants: abi::TagFrameConstants,
    set_enabled: abi::SetEnabled,
    set_present_id: abi::SetPresentId,
    last_present_status: abi::GetLastPresentStatus,
    set_logging: abi::SetLoggingCallback,
    destroy: abi::Destroy,
    set_latency_reduction: abi::SetLatencyReduction,
    set_interpolated: abi::SetNumInterpolatedFrames,
    create: abi::D3d12CreateContext,
    init: abi::D3d12InitFromSwapChainDesc,
    swap_chain: abi::D3d12GetSwapChainPtr,
    tag_resource: abi::D3d12TagFrameResource,
    init_params: abi::D3d12GetInitializationParameters,
    xell_create: abi::XellD3d12CreateContext,
    xell_sleep_mode: abi::XellSetSleepMode,
    xell_sleep: abi::XellSleep,
    xell_marker: abi::XellAddMarkerData,
    xell_logging: abi::XellSetLoggingCallback,
}

// SAFETY: module handles and function pointers into them; the calls that
// are not thread safe are made under `STATE`'s lock.
unsafe impl Send for Fg {}
// SAFETY: as above.
unsafe impl Sync for Fg {}

static LIB: OnceLock<Fg> = OnceLock::new();

/// The swap chain XeSS-FG made, and what it was made with.
struct Live {
    handle: abi::Handle,
    /// Its init flags (`abi::INIT_*`).
    flags: u32,
    /// The most interpolated frames it was made for (1 to 3).
    max: u32,
    /// The interpolated frames last asked for.
    count: u32,
    enabled: bool,
}

struct State {
    /// The XeLL context: made with the first XeSS-FG swap chain, kept for
    /// the run (XeSS-FG's must go first: "XeLL context must be destroyed
    /// after XeSS-FG context").
    xell: abi::Xell,
    live: Option<Live>,
    /// XeSS-FG would not make its swap chain.
    refused: bool,
    /// An upscaling asked for flags the swap chain was not made with:
    /// frame generation stays off for the run.
    mismatch: bool,
    /// The present id (also XeLL's frame id: the guide asks for one counter).
    present_id: u32,
    /// The frame id XeLL's sleep was called for.
    slept: Option<u32>,
    /// The present's markers before the Present were sent.
    presenting: bool,
}

// SAFETY: library handles, used under the lock.
unsafe impl Send for State {}

static STATE: Mutex<State> = Mutex::new(State {
    xell: std::ptr::null_mut(),
    live: None,
    refused: false,
    mismatch: false,
    present_id: 0,
    slept: None,
    presenting: false,
});

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A swap chain of XeSS-FG's is ours.
static LIVE: AtomicBool = AtomicBool::new(false);
/// Frame generation ran on the last present.
static ON: AtomicBool = AtomicBool::new(false);
/// Frames XeSS-FG queued at the last present.
static LAST_SHOWN: AtomicU32 = AtomicU32::new(1);
// Since the last frame-rate line.
static PRESENTS_ON: AtomicU64 = AtomicU64::new(0);
static PRESENTS_OFF: AtomicU64 = AtomicU64::new(0);
static SHOWN: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);

macro_rules! once {
    ($level:ident, $($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::$level!($($arg)*));
    }};
}

/// `DARNER_XESS_FG=1`.
pub(crate) fn asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| std::env::var("DARNER_XESS_FG").is_ok_and(|v| v.trim() == "1"))
}

/// `DARNER_XELL_SLEEP=0` leaves XeLL's sleep out.
fn sleep_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("DARNER_XELL_SLEEP").map_or(true, |v| v.trim() != "0"))
}

/// Loads XeSS-FG and XeLL from `dir` (where `libxess.dll` was found) if
/// `DARNER_XESS_FG=1`: whether they are in. Missing or unsigned libraries
/// are a warning; the presents stay as they were.
pub(crate) fn init(dir: &Path) -> bool {
    if !asked() {
        return false;
    }
    match load(dir) {
        Ok(fg) => {
            let (v, x) = (fg.version, fg.xell_version);
            tracing::info!(
                folder = %dir.display(),
                xess_fg = format_args!("{}.{}.{}", v.major, v.minor, v.patch),
                xell = format_args!("{}.{}.{}", x.major, x.minor, x.patch),
                "XeSS-FG: libxess_fg.dll and libxell.dll loaded; frame generation where DLSS's and FSR 3's do not run"
            );
            let _ = LIB.set(fg);
            true
        }
        Err(why) => {
            tracing::warn!(folder = %dir.display(), "XeSS-FG: {why}; frame generation stays off");
            false
        }
    }
}

fn load(dir: &Path) -> Result<Fg, String> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    let open = |name: &str| -> Result<super::Library, String> {
        let path = dir.join(name);
        if !path.is_file() {
            return Err(format!("no {}", path.display()));
        }
        crate::streamline::verify_signature(&path)?;
        let file = super::wide(&path);
        // Its own folder and System32 only, never the current folder.
        // SAFETY: a NUL-terminated full path.
        let module = unsafe {
            LoadLibraryExW(file.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32)
        };
        if module.is_null() {
            return Err(format!("{} did not load ({})", path.display(), std::io::Error::last_os_error()));
        }
        Ok(super::Library(module))
    };
    let xell = open(XELL_LIBRARY)?;
    let fg = open(FG_LIBRARY)?;
    let find = |module: windows_sys::Win32::Foundation::HMODULE, library: &str, name: &CStr| {
        // SAFETY: a loaded module and a NUL-terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as *const c_void)
            .ok_or_else(|| format!("{library} has no {}", name.to_string_lossy()))
    };
    macro_rules! get {
        ($module:expr, $library:expr, $name:literal, $t:ty) => {
            // SAFETY: the export of that name has the header's signature.
            unsafe { std::mem::transmute::<*const c_void, $t>(find($module, $library, $name)?) }
        };
    }
    let (f, x) = (fg.0, xell.0);
    let fg_version = get!(f, FG_LIBRARY, c"xefgSwapChainGetVersion", abi::GetVersion);
    let xell_version = get!(x, XELL_LIBRARY, c"xellGetVersion", abi::XellGetVersion);
    let (mut version, mut xv) = (abi::Version::default(), abi::Version::default());
    // SAFETY: structures to fill.
    let codes = unsafe { (fg_version(&mut version), xell_version(&mut xv)) };
    if !abi::ok(codes.0) || !abi::ok(codes.1) {
        return Err(format!("the libraries' versions were not given ({}, {})", codes.0, codes.1));
    }
    // More than one interpolated frame (`xefgSwapChainSetNumInterpolatedFrames`)
    // came with XeSS-FG 1.3 (XeSS SDK 3.0); SDK 2.1.1's 1.2.2 says
    // `maxInterpolatedFrames` "must be 1" and has no such export. The guide
    // asks for XeLL 1.3.0 or later (2.1.1 has 1.2.1).
    if (version.major, version.minor) < (1, 3) || (xv.major, xv.minor) < (1, 3) {
        return Err(format!(
            "{FG_LIBRARY} is {}.{}.{} and {XELL_LIBRARY} {}.{}.{}; this build needs XeSS-FG 1.3 and XeLL 1.3 or later (XeSS SDK 3.0.2 has them)",
            version.major, version.minor, version.patch, xv.major, xv.minor, xv.patch
        ));
    }
    Ok(Fg {
        version,
        xell_version: xv,
        tag_constants: get!(f, FG_LIBRARY, c"xefgSwapChainTagFrameConstants", abi::TagFrameConstants),
        set_enabled: get!(f, FG_LIBRARY, c"xefgSwapChainSetEnabled", abi::SetEnabled),
        set_present_id: get!(f, FG_LIBRARY, c"xefgSwapChainSetPresentId", abi::SetPresentId),
        last_present_status: get!(f, FG_LIBRARY, c"xefgSwapChainGetLastPresentStatus", abi::GetLastPresentStatus),
        set_logging: get!(f, FG_LIBRARY, c"xefgSwapChainSetLoggingCallback", abi::SetLoggingCallback),
        destroy: get!(f, FG_LIBRARY, c"xefgSwapChainDestroy", abi::Destroy),
        set_latency_reduction: get!(f, FG_LIBRARY, c"xefgSwapChainSetLatencyReduction", abi::SetLatencyReduction),
        set_interpolated: get!(f, FG_LIBRARY, c"xefgSwapChainSetNumInterpolatedFrames", abi::SetNumInterpolatedFrames),
        create: get!(f, FG_LIBRARY, c"xefgSwapChainD3D12CreateContext", abi::D3d12CreateContext),
        init: get!(f, FG_LIBRARY, c"xefgSwapChainD3D12InitFromSwapChainDesc", abi::D3d12InitFromSwapChainDesc),
        swap_chain: get!(f, FG_LIBRARY, c"xefgSwapChainD3D12GetSwapChainPtr", abi::D3d12GetSwapChainPtr),
        tag_resource: get!(f, FG_LIBRARY, c"xefgSwapChainD3D12TagFrameResource", abi::D3d12TagFrameResource),
        init_params: get!(f, FG_LIBRARY, c"xefgSwapChainD3D12GetInitializationParameters", abi::D3d12GetInitializationParameters),
        xell_create: get!(x, XELL_LIBRARY, c"xellD3D12CreateContext", abi::XellD3d12CreateContext),
        xell_sleep_mode: get!(x, XELL_LIBRARY, c"xellSetSleepMode", abi::XellSetSleepMode),
        xell_sleep: get!(x, XELL_LIBRARY, c"xellSleep", abi::XellSleep),
        xell_marker: get!(x, XELL_LIBRARY, c"xellAddMarkerData", abi::XellAddMarkerData),
        xell_logging: get!(x, XELL_LIBRARY, c"xellSetLoggingCallback", abi::XellSetLoggingCallback),
        _fg: fg,
        _xell: xell,
    })
}

fn log_line(target: &str, message: *const c_char, level: i32) {
    if message.is_null() {
        return;
    }
    // SAFETY: the library passes a NUL-terminated message for the call.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    match level {
        abi::LOG_ERROR => tracing::error!(target: "xess", "{target}: {text}"),
        abi::LOG_WARNING => tracing::warn!(target: "xess", "{target}: {text}"),
        abi::LOG_INFO => tracing::info!(target: "xess", "{target}: {text}"),
        _ => tracing::debug!(target: "xess", "{target}: {text}"),
    }
}

/// XeSS-FG's own log, into ours.
unsafe extern "C" fn fg_log(message: *const c_char, level: i32, _user: *mut c_void) {
    log_line("XeSS-FG", message, level);
}

/// XeLL's own log, into ours.
unsafe extern "C" fn xell_log(message: *const c_char, level: i32) {
    log_line("XeLL", message, level);
}

/// Whether the title's upscalings are to be noted for us: the libraries are
/// in, XeSS-SR takes the upscalings, and neither DLSS Frame Generation nor
/// FSR 3 has the presents.
pub(crate) fn noting() -> bool {
    LIB.get().is_some()
        && super::available()
        && !crate::streamline::dlss_framegen_ready()
        && !crate::streamline::fsr::live_swap_chain()
}

/// Whether `libxess_fg.dll` and `libxell.dll` are loaded.
pub(crate) fn loaded() -> bool {
    LIB.get().is_some()
}

/// Whether the presents go through XeSS-FG's swap chain.
pub(crate) fn live() -> bool {
    LIVE.load(Acquire)
}

/// Frames shown for each one rendered while XeSS-FG generates: what it
/// queued at the last present.
pub(crate) fn shown_per_frame() -> Option<u32> {
    (LIVE.load(Relaxed) && ON.load(Relaxed)).then(|| LAST_SHOWN.load(Relaxed).max(1))
}

/// XeSS-FG's init flags for an upscaling whose FidelityFX context was made
/// with `ffx` (`plan::FFX_*`).
pub(crate) fn init_flags(ffx: u32) -> u32 {
    let mut flags = abi::INIT_NONE;
    if ffx & plan::FFX_DEPTH_INVERTED != 0 {
        flags |= abi::INIT_INVERTED_DEPTH;
    }
    if ffx & plan::FFX_DISPLAY_RESOLUTION_MOTION_VECTORS != 0 {
        flags |= abi::INIT_HIGH_RES_MV;
    }
    if ffx & plan::FFX_MOTION_VECTORS_JITTER_CANCELLATION != 0 {
        flags |= abi::INIT_JITTERED_MV;
    }
    flags
}

/// Interpolated frames for `times` frames shown for each one rendered (0:
/// off), within the 1 to `max` the swap chain was made for.
pub(crate) fn interpolated(times: u32, max: u32) -> Option<u32> {
    (times != 0).then(|| times.saturating_sub(1).clamp(1, max.max(1)))
}

/// The world-to-view matrix of `pose`, row-major for row vectors (as
/// DirectXMath stores it, the SDK sample's convention): its x, y and z are
/// the camera's right, up and forward, so the view is left-handed with the
/// scene in front at positive z. Identity without a pose.
pub(crate) fn view_matrix(pose: Option<Pose>) -> [f32; 16] {
    let Some(p) = pose else {
        return [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];
    };
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let (r, u, f) = (p.right, p.up, p.forward);
    [
        r[0], u[0], f[0], 0.0,
        r[1], u[1], f[1], 0.0,
        r[2], u[2], f[2], 0.0,
        -dot(r, p.position), -dot(u, p.position), -dot(f, p.position), 1.0,
    ]
}

/// The perspective of an upscaling's camera, row-major for row vectors,
/// left-handed (z forward): from its nearer and farther planes, vertical
/// field of view (radians, as FidelityFX takes it) and the render size's
/// aspect. Inverted depth maps the near plane to 1 and the far to 0; an
/// infinite or unknown far plane has its limit.
pub(crate) fn projection_matrix(camera: &plan::Camera) -> [f32; 16] {
    let planes = camera.planes_in_order();
    let near = planes.near.max(1e-4);
    let far = planes.far;
    let infinite = camera.flags & plan::FFX_DEPTH_INFINITE != 0 || !far.is_finite() || far <= near;
    let fov = if camera.fov_y > 0.0 && camera.fov_y < std::f32::consts::PI { camera.fov_y } else { std::f32::consts::FRAC_PI_3 };
    let aspect = if camera.render[1] > 0 { camera.render[0] as f32 / camera.render[1] as f32 } else { 16.0 / 9.0 };
    let y = 1.0 / (fov * 0.5).tan();
    let x = y / aspect;
    // depth = a + b / z (z the view distance).
    let (a, b) = match (camera.depth_inverted(), infinite) {
        (false, false) => (far / (far - near), -near * far / (far - near)),
        (true, false) => (near / (near - far), -near * far / (near - far)),
        (false, true) => (1.0, -near),
        (true, true) => (0.0, near),
    };
    [
        x, 0.0, 0.0, 0.0,
        0.0, y, 0.0, 0.0,
        0.0, 0.0, a, 1.0,
        0.0, 0.0, b, 0.0,
    ]
}

/// The flags the swap chain is made with: `DARNER_XESS_FG_FLAGS` (`0x..`
/// or decimal), else [`TITLE_FLAGS`].
pub(crate) fn start_flags() -> u32 {
    parse_flags(std::env::var("DARNER_XESS_FG_FLAGS").ok().as_deref()).unwrap_or(TITLE_FLAGS)
}

fn parse_flags(value: Option<&str>) -> Option<u32> {
    let v = value?.trim();
    match v.strip_prefix("0x").or_else(|| v.strip_prefix("0X")) {
        Some(hex) => u32::from_str_radix(hex, 16).ok(),
        None => v.parse().ok(),
    }
}

/// Our swap chain, made by XeSS-FG for `hwnd` on `queue` with
/// [`start_flags`]; `None` to make it as before (XeSS-FG not loaded, another
/// frame generation has the presents, or it failed: then logged).
pub(crate) fn swap_chain(
    factory: &IDXGIFactory2,
    device: &ID3D12Device,
    queue: &ID3D12CommandQueue,
    hwnd: HWND,
    desc: &DXGI_SWAP_CHAIN_DESC1,
) -> Option<IDXGISwapChain3> {
    let fg = LIB.get()?;
    if !noting() {
        return None;
    }
    let mut s = state();
    if s.refused || s.live.is_some() {
        return None;
    }
    let flags = start_flags();
    // XeSS-FG guide, "HDR Display Support": no FP16 or scRGB.
    if desc.Format == DXGI_FORMAT_R16G16B16A16_FLOAT {
        tracing::warn!(format = desc.Format.0, "XeSS-FG: the title presents half floats, which XeSS-FG does not take; frame generation stays off");
        s.refused = true;
        return None;
    }
    if s.xell.is_null() {
        tracing::info!("XeSS-FG: making XeLL's context");
        match make_xell(fg, device) {
            Ok(xell) => s.xell = xell,
            Err(why) => {
                tracing::warn!("XeSS-FG: {why}; XeSS-FG needs XeLL, frame generation stays off");
                s.refused = true;
                return None;
            }
        }
    }
    match make(fg, s.xell, factory, device, queue, hwnd, desc, flags) {
        Ok((live, swap_chain)) => {
            tracing::info!(
                width = desc.Width,
                height = desc.Height,
                format = desc.Format.0,
                flags = format_args!("{flags:#x}"),
                most = live.max + 1,
                "XeSS-FG: our swap chain is XeSS-FG's; up to {}x",
                live.max + 1
            );
            s.live = Some(live);
            LIVE.store(true, Release);
            Some(swap_chain)
        }
        Err(why) => {
            tracing::warn!(flags = format_args!("{flags:#x}"), "XeSS-FG: {why}; made as before, frame generation off");
            s.refused = true;
            None
        }
    }
}

/// XeLL's context on `device`, with low latency on (the XeSS-FG guide:
/// "XeLL must be enabled before enabling frame generation").
fn make_xell(fg: &Fg, device: &ID3D12Device) -> Result<abi::Xell, String> {
    let mut xell: abi::Xell = std::ptr::null_mut();
    // SAFETY: our live device and a handle to fill.
    let code = unsafe { (fg.xell_create)(device.as_raw(), &mut xell) };
    if !abi::ok(code) || xell.is_null() {
        return Err(format!("xellD3D12CreateContext: {} ({code})", abi::result_name(code)));
    }
    let mode = abi::SleepParams { minimum_interval_us: 0, bits: abi::SLEEP_LOW_LATENCY };
    // SAFETY: the context just made; a static callback. Everything sent so
    // far has run (the presenter is made again only after a settle).
    let (logging, slept) = unsafe { ((fg.xell_logging)(xell, LOG_LEVEL, xell_log), (fg.xell_sleep_mode)(xell, &mode)) };
    if !abi::ok(slept) {
        tracing::warn!(code = slept, result = abi::result_name(slept), logging, "XeLL: low latency was not turned on");
    }
    tracing::info!(sleep = sleep_on(), "XeLL: context made, low latency on");
    Ok(xell)
}

#[allow(clippy::too_many_arguments)]
fn make(
    fg: &Fg,
    xell: abi::Xell,
    factory: &IDXGIFactory2,
    device: &ID3D12Device,
    queue: &ID3D12CommandQueue,
    hwnd: HWND,
    desc: &DXGI_SWAP_CHAIN_DESC1,
    flags: u32,
) -> Result<(Live, IDXGISwapChain3), String> {
    let mut handle: abi::Handle = std::ptr::null_mut();
    // (Each step that may wait is logged before it, so that a run that stops
    // here says where.)
    tracing::info!("XeSS-FG: making its context");
    // SAFETY: our live device and a handle to fill.
    let code = unsafe { (fg.create)(device.as_raw(), &mut handle) };
    if !abi::ok(code) || handle.is_null() {
        return Err(format!("xefgSwapChainD3D12CreateContext: {} ({code}); the card or driver does not take XeSS-FG", abi::result_name(code)));
    }
    let fail = |why: String| {
        // SAFETY: the context just made; no swap chain of it is referenced.
        unsafe { (fg.destroy)(handle) };
        why
    };
    let init = abi::InitParams::new(flags);
    // SAFETY: the context just made, a static callback, our XeLL context,
    // and live objects and descriptions for the call.
    let code = unsafe {
        let _ = (fg.set_logging)(handle, LOG_LEVEL, fg_log, std::ptr::null_mut());
        let reduced = (fg.set_latency_reduction)(handle, xell);
        if !abi::ok(reduced) {
            return Err(fail(format!("xefgSwapChainSetLatencyReduction: {} ({reduced})", abi::result_name(reduced))));
        }
        tracing::info!(flags = format_args!("{flags:#x}"), "XeSS-FG: making its swap chain (its kernels are compiled here)");
        (fg.init)(
            handle,
            hwnd.0,
            std::ptr::from_ref(desc).cast(),
            std::ptr::null(),
            queue.as_raw(),
            factory.as_raw(),
            &init,
        )
    };
    if !abi::ok(code) {
        return Err(fail(format!("xefgSwapChainD3D12InitFromSwapChainDesc: {} ({code})", abi::result_name(code))));
    }
    let mut used = init;
    // SAFETY: the context, initialised; a structure to fill.
    let asked = unsafe { (fg.init_params)(handle, &mut used) };
    let max = if abi::ok(asked) && (1..=8).contains(&used.max_interpolated_frames) { used.max_interpolated_frames } else { 1 };
    let mut made: *mut c_void = std::ptr::null_mut();
    // SAFETY: the context, initialised; an interface id and a pointer to fill.
    let code = unsafe { (fg.swap_chain)(handle, &IDXGISwapChain3::IID, &mut made) };
    if !abi::ok(code) || made.is_null() {
        return Err(fail(format!("xefgSwapChainD3D12GetSwapChainPtr: {} ({code})", abi::result_name(code))));
    }
    // SAFETY: the proxy swap chain XeSS-FG gave us, with the reference it took for us.
    let swap_chain = unsafe { IDXGISwapChain3::from_raw(made) };
    Ok((Live { handle, flags, max, count: max, enabled: false }, swap_chain))
}

/// Into `list` (the last list before our Present, on the same queue): with
/// a fresh upscaling, its depth and motion vectors tagged for this present,
/// and the frame's constants; XeLL's markers up to the Present, and the
/// present id.
pub(crate) fn before_present(list: &ID3D12GraphicsCommandList) {
    let Some(fg) = LIB.get() else { return };
    let mut s = state();
    if s.live.is_none() {
        return;
    }
    let fresh = if noting() { crate::streamline::fresh_inputs() } else { None };
    if let Some(inputs) = &fresh
        && !s.mismatch
        && let Some(made) = s.live.as_ref().map(|l| l.flags)
    {
        let flags = init_flags(inputs.camera.flags);
        if flags != made {
            s.mismatch = true;
            tracing::warn!(
                wanted = format_args!("{flags:#x}"),
                made = format_args!("{made:#x}"),
                ffx = format_args!("{:#x}", inputs.camera.flags),
                "XeSS-FG: the title's upscaling wants other flags than its swap chain was made with; frame generation stays off for this run (DARNER_XESS_FG_FLAGS={flags:#x} makes it with these)"
            );
        }
    }
    let mismatch = s.mismatch;
    let State { xell, live, present_id, slept, presenting, .. } = &mut *s;
    let Some(live) = live.as_mut() else { return };
    let (xell, id) = (*xell, *present_id);
    let mark = |m: u32| {
        // SAFETY: our XeLL context.
        unsafe { (fg.xell_marker)(xell, id, m) };
    };
    if *slept != Some(id) {
        if sleep_on() {
            // SAFETY: our XeLL context; the first call for this id.
            unsafe { (fg.xell_sleep)(xell, id) };
        }
        *slept = Some(id);
        mark(abi::SIMULATION_START);
    }
    mark(abi::SIMULATION_END);
    mark(abi::RENDERSUBMIT_START);
    mark(abi::RENDERSUBMIT_END);
    let line = crate::queue::line_on();
    if !line {
        once!(warn, "XeSS-FG: the line of submissions did not start (DARNER_THIN=1 or DARNER_ASYNC_SUBMIT=1); frame generation stays off");
    }
    let count = interpolated(crate::streamline::framegen_wanted(), live.max);
    let on = match (&fresh, count) {
        (Some(inputs), Some(_)) if line && !mismatch => match tag(fg, live.handle, list, id, inputs) {
            Ok(()) => true,
            Err(why) => {
                FAILED.fetch_add(1, Relaxed);
                once!(warn, "XeSS-FG: {why}; frame generation off for such presents");
                false
            }
        },
        _ => false,
    };
    if let Some(count) = count.filter(|&c| on && c != live.count) {
        // SAFETY: our initialised context; no other thread makes or ends it.
        let code = unsafe { (fg.set_interpolated)(live.handle, count) };
        if abi::ok(code) {
            tracing::info!(shown = count + 1, "XeSS-FG: {}x", count + 1);
            live.count = count;
        } else {
            once!(warn, code, result = abi::result_name(code), "XeSS-FG: xefgSwapChainSetNumInterpolatedFrames failed");
        }
    }
    if on != live.enabled {
        // SAFETY: our initialised context.
        let code = unsafe { (fg.set_enabled)(live.handle, u32::from(on)) };
        if abi::ok(code) {
            live.enabled = on;
            if ON.swap(on, Relaxed) != on {
                tracing::info!(on, present = id, "XeSS-FG switched");
            }
        } else {
            once!(warn, code, result = abi::result_name(code), "XeSS-FG: xefgSwapChainSetEnabled failed");
        }
    }
    // SAFETY: our initialised context.
    unsafe { (fg.set_present_id)(live.handle, id) };
    mark(abi::PRESENT_START);
    *presenting = true;
    (if live.enabled { &PRESENTS_ON } else { &PRESENTS_OFF }).fetch_add(1, Relaxed);
}

/// The present's depth, motion vectors and constants, for present `id`.
fn tag(
    fg: &Fg,
    handle: abi::Handle,
    list: &ID3D12GraphicsCommandList,
    id: u32,
    inputs: &crate::streamline::Inputs,
) -> Result<(), String> {
    let camera = inputs.camera;
    let (depth_size, motion_size) = (camera.render, camera.motion_size());
    if depth_size != motion_size {
        return Err(format!("motion vectors of {motion_size:?} and depth of {depth_size:?}: XeSS-FG takes the two at one size"));
    }
    for (kind, (texture, state)) in [(abi::RES_DEPTH, &inputs.depth), (abi::RES_MOTION_VECTOR, &inputs.motion)] {
        let data = abi::ResourceData {
            kind,
            validity: abi::RV_ONLY_NOW,
            base: abi::Size::default(),
            size: abi::Size { x: depth_size[0], y: depth_size[1] },
            resource: texture.as_raw(),
            incoming_state: *state,
        };
        // SAFETY: our context, the open list (an ID3D12CommandList), and a
        // live texture in the state it is in when the list runs.
        let code = unsafe { (fg.tag_resource)(handle, list.as_raw(), id, &data) };
        if !abi::ok(code) {
            return Err(format!("xefgSwapChainD3D12TagFrameResource ({kind}): {} ({code})", abi::result_name(code)));
        }
    }
    let asked = super::ASKED.get();
    let (jitter, mvec) = asked.map_or(([1.0; 2], [1.0; 2]), |a| (a.jitter, a.mvec));
    if inputs.pose.is_none() {
        once!(info, "XeSS-FG: no velocity-pass camera matched an upscaling yet; the view is given as identity");
    }
    let constants = abi::FrameConstants {
        view: view_matrix(inputs.pose),
        projection: projection_matrix(&camera),
        jitter_x: camera.jitter[0] * jitter[0],
        jitter_y: camera.jitter[1] * jitter[1],
        motion_vector_scale_x: camera.motion_scale[0] * mvec[0],
        motion_vector_scale_y: camera.motion_scale[1] * mvec[1],
        reset_history: u32::from(camera.reset),
        frame_render_time: if inputs.frame_ms.is_finite() && inputs.frame_ms > 0.0 { inputs.frame_ms } else { 0.0 },
    };
    // SAFETY: our context and a filled structure.
    let code = unsafe { (fg.tag_constants)(handle, id, &constants) };
    if !abi::ok(code) {
        return Err(format!("xefgSwapChainTagFrameConstants: {} ({code})", abi::result_name(code)));
    }
    once!(
        info,
        render = ?camera.render,
        output = ?camera.output,
        near = camera.near,
        far = camera.far,
        fov = camera.fov_y,
        jitter = ?camera.jitter,
        mvec_scale = ?camera.motion_scale,
        pose = inputs.pose.is_some(),
        depth_state = format_args!("{:#x}", inputs.depth.1),
        motion_state = format_args!("{:#x}", inputs.motion.1),
        "XeSS-FG: first frame tagged"
    );
    Ok(())
}

/// After our swap chain's Present: XeLL's last marker for the frame, what
/// XeSS-FG did with it, and the next frame's sleep and first marker.
pub(crate) fn presented() {
    let Some(fg) = LIB.get() else { return };
    let mut s = state();
    let State { xell, live, present_id, slept, presenting, .. } = &mut *s;
    let Some(live) = live.as_ref() else { return };
    if !std::mem::take(presenting) {
        return;
    }
    let xell = *xell;
    // SAFETY: our XeLL context.
    unsafe { (fg.xell_marker)(xell, *present_id, abi::PRESENT_END) };
    let mut status = abi::PresentStatus::default();
    // SAFETY: our initialised context and a structure to fill.
    let code = unsafe { (fg.last_present_status)(live.handle, &mut status) };
    if abi::ok(code) {
        SHOWN.fetch_add(u64::from(status.frames_presented), Relaxed);
        LAST_SHOWN.store(if status.is_frame_gen_enabled != 0 { status.frames_presented.max(1) } else { 1 }, Relaxed);
        if live.enabled && !abi::ok(status.frame_gen_result) {
            FAILED.fetch_add(1, Relaxed);
            once!(warn, code = status.frame_gen_result, result = abi::result_name(status.frame_gen_result), "XeSS-FG: an interpolation failed");
        }
    }
    *present_id = present_id.wrapping_add(1);
    let next = *present_id;
    if sleep_on() {
        // SAFETY: our XeLL context; the first call for this id.
        unsafe { (fg.xell_sleep)(xell, next) };
    }
    *slept = Some(next);
    // SAFETY: our XeLL context.
    unsafe { (fg.xell_marker)(xell, next, abi::SIMULATION_START) };
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    if LIB.get().is_none() {
        return;
    }
    let [on, off, shown, failed] = [&PRESENTS_ON, &PRESENTS_OFF, &SHOWN, &FAILED].map(|c| c.swap(0, Relaxed));
    if on + off == 0 {
        return;
    }
    tracing::info!(
        "XeSS-FG per frame: {:.2} presents with it on, {:.2} off, {:.2} frames shown, {:.2} failed",
        on as f64 / frames,
        off as f64 / frames,
        shown as f64 / frames,
        failed as f64 / frames,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn camera(flags: u32) -> plan::Camera {
        plan::Camera {
            jitter: [0.25, -0.25],
            motion_scale: [1.0, 1.0],
            render: [1920, 1080],
            output: [2560, 1440],
            // The title names the far plane first (`plan::Camera::planes_in_order`).
            near: 10000.0,
            far: 0.15,
            fov_y: 1.0,
            reset: false,
            flags,
        }
    }

    /// A point `z` in front of the camera, through `m` (row vector), to NDC depth.
    fn depth(m: &[f32; 16], z: f32) -> f32 {
        (z * m[10] + m[14]) / (z * m[11] + m[15])
    }

    #[test]
    fn the_title_flags_map_to_xess_fg_flags() {
        assert_eq!(init_flags(0), abi::INIT_NONE);
        let all = plan::FFX_DEPTH_INVERTED | plan::FFX_DISPLAY_RESOLUTION_MOTION_VECTORS | plan::FFX_MOTION_VECTORS_JITTER_CANCELLATION;
        assert_eq!(init_flags(all), abi::INIT_INVERTED_DEPTH | abi::INIT_HIGH_RES_MV | abi::INIT_JITTERED_MV);
        assert_eq!(init_flags(plan::FFX_HIGH_DYNAMIC_RANGE | plan::FFX_AUTO_EXPOSURE), abi::INIT_NONE);
    }

    #[test]
    fn the_start_flags_read_hex_or_decimal_and_default_to_the_titles() {
        assert_eq!(parse_flags(Some("0x11")), Some(abi::INIT_INVERTED_DEPTH | abi::INIT_JITTERED_MV));
        assert_eq!(parse_flags(Some(" 5 ")), Some(abi::INIT_INVERTED_DEPTH | abi::INIT_HIGH_RES_MV));
        assert_eq!(parse_flags(Some("inverted")), None);
        assert_eq!(parse_flags(None), None);
        // This title's FidelityFX flags (0x29) give the default.
        assert_eq!(init_flags(0x29), TITLE_FLAGS);
    }

    #[test]
    fn frames_shown_become_interpolated_frames_within_the_most() {
        assert_eq!(interpolated(0, 3), None);
        assert_eq!(interpolated(2, 3), Some(1));
        assert_eq!(interpolated(4, 3), Some(3));
        assert_eq!(interpolated(6, 3), Some(3));
        assert_eq!(interpolated(4, 1), Some(1));
        assert_eq!(interpolated(3, 0), Some(1));
    }

    #[test]
    fn inverted_depth_puts_the_near_plane_at_one() {
        let m = projection_matrix(&camera(plan::FFX_DEPTH_INVERTED));
        assert!((depth(&m, 0.15) - 1.0).abs() < 1e-4);
        assert!(depth(&m, 10000.0).abs() < 1e-4);
        let m = projection_matrix(&camera(0));
        assert!(depth(&m, 0.15).abs() < 1e-4);
        assert!((depth(&m, 10000.0) - 1.0).abs() < 1e-4);
        let m = projection_matrix(&camera(plan::FFX_DEPTH_INVERTED | plan::FFX_DEPTH_INFINITE));
        assert!((depth(&m, 0.15) - 1.0).abs() < 1e-4);
        assert!(depth(&m, 1e9) < 1e-6);
    }

    #[test]
    fn the_projection_keeps_the_field_of_view_and_aspect() {
        let m = projection_matrix(&camera(0));
        let y = 1.0 / 0.5f32.tan();
        assert!((m[5] - y).abs() < 1e-5);
        assert!((m[0] - y * 1080.0 / 1920.0).abs() < 1e-5);
        assert_eq!((m[11], m[15]), (1.0, 0.0));
    }

    #[test]
    fn the_view_puts_the_camera_at_the_origin_looking_down_z() {
        assert_eq!(view_matrix(None)[0..4], [1.0, 0.0, 0.0, 0.0]);
        let pose = Pose { position: [20.0, 40.0, -10.0], right: [0.0, 1.0, 0.0], up: [-1.0, 0.0, 0.0], forward: [0.0, 0.0, -1.0] };
        let m = view_matrix(Some(pose));
        let apply = |p: [f32; 3]| -> [f32; 3] {
            std::array::from_fn(|c| p[0] * m[c] + p[1] * m[4 + c] + p[2] * m[8 + c] + m[12 + c])
        };
        assert_eq!(apply(pose.position), [0.0, 0.0, 0.0]);
        // Five ahead, two to the right, one up.
        assert_eq!(apply([20.0 - 1.0, 40.0 + 2.0, -10.0 - 5.0]), [2.0, 1.0, 5.0]);
    }
}

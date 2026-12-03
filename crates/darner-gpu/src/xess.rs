//! Intel XeSS Super Resolution (XeSS-SR) in place of the title's FidelityFX
//! upscaling, where DLSS does not take it: the Arc A770 first (no DLSS
//! there), and any other card XeSS initialises on (its cross-vendor path
//! needs shader model 6.4). Off by default.
//!
//! - `DARNER_XESS=1`: an upscale dispatch the title makes through its
//!   FidelityFX (`ffxDispatch`, served by `darner_hle::modules::fidelityfx`)
//!   that DLSS does not take is recorded by XeSS instead, at the same place
//!   of the title's command list, from the same colour, depth, motion
//!   vectors and exposure into the same output. The scene is patched to
//!   `DARNER_XESS_MODE`'s scale, named as XeSS names its quality settings
//!   and at XeSS's ratios (`plan::Mode::from_xess_name`; `DARNER_DLSS_MODE`,
//!   DLSS's names and ratios, still goes), and XeSS's quality setting follows
//!   the sizes the title then passes, from `xessGetOptimalInputResolution`.
//! - `DARNER_XESS_DIR`: the folder of `libxess.dll` (Intel's XeSS SDK
//!   `bin`, default [`DEFAULT_DIR`]). Its Authenticode signature is checked
//!   before it is loaded; nothing of Intel's is in this repository.
//! - `DARNER_XESS_JITTER`, `DARNER_XESS_MV` (`"x,y"` multipliers):
//!   sign or scale fixes, as DLSS's are.
//! - `DARNER_XESS_REACTIVE=1`: the title's FidelityFX reactive mask is
//!   given to XeSS as its responsive pixel mask (off by default: the mask is
//!   made for FSR's heuristics, and XeSS reads its values differently).
//!
//! One upscaler per dispatch: DLSS if it is ready ([`crate::streamline`]
//! asks first), else XeSS, else the title's own FidelityFX (or, on the
//! context `fidelityfx` made smaller than asked, [`crate::upscale_fallback`]).
//! What XeSS refuses on the title's thread (no library, an unsupported card,
//! a failed initialisation, a render size no quality setting takes) goes to
//! those paths; what fails once recorded (the execution) runs the bilinear
//! fallback in its place in the same list, so the output never keeps a
//! stale frame.
//!
//! Conventions, from the dispatch, frame by frame (see `xess_sr_developer_guide`
//! of the XeSS 3 SDK, "Inputs and Outputs"): FidelityFX's jitter is in render
//! pixels with the sign XeSS uses (both shear the projection by
//! `+2 Jx / width, -2 Jy / height`); its motion vectors times their scale are
//! render pixels from this frame to the last, which is what XeSS reads
//! (`xessSetVelocityScale` takes the scale). Inverted depth, display-size
//! motion vectors, motion vectors with the jitter in them, LDR colour and
//! auto-exposure map to XeSS's init flags ([`init_flags`]); the title's
//! reset and pre-exposure are passed through.
//!
//! XeSS-SR is not thread safe (the guide, "Thread safety"): every call into
//! it is made under one lock. shortcut: its guide asks for all calls from the
//! thread that initialised it; the title's thread initialises and a list
//! thread (`DARNER_THIN=1`) may execute. The lock serialises them; no
//! thread-local state of the library's was seen to depend on it.

#![allow(clippy::not_unsafe_ptr_arg_deref)]

pub(crate) mod abi;
mod check;
pub use check::check;

use std::ffi::{CStr, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Mutex, OnceLock};

use windows::core::Interface;

use crate::streamline::plan;
use crate::streamline::{COLOUR, DEPTH, EXPOSURE, MOTION, OUTPUT, REACTIVE, Upscale};

/// Where `libxess.dll` is looked for without `DARNER_XESS_DIR` (and before
/// `intel-sdk\xess\bin` beside darner.exe).
pub const DEFAULT_DIR: &str = r"C:\dev\sdk\xess\bin";
const LIBRARY: &str = "libxess.dll";

/// XeSS's input and output states (`xess_d3d12.h`: "Must be in
/// NON_PIXEL_SHADER_RESOURCE state", "Must be in UNORDERED_ACCESS state").
const INPUT_STATE: u32 = 0x40;
const OUTPUT_STATE: u32 = 0x8;

/// Failures in a row (initialisations and executions) after which XeSS is
/// given up for the run, as DLSS is after the driver refuses it.
const FAILED_ENOUGH: u64 = 90;

/// Contexts of earlier sizes or flags kept until their recorded work is
/// surely done ([`Upscaler::retire`]).
const RETIRED_KEPT: usize = 3;

macro_rules! once {
    ($level:ident, $($arg:tt)*) => {{
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::$level!($($arg)*));
    }};
}

/// XeSS Frame Generation (`DARNER_XESS_FG=1`), loaded from the folder `libxess.dll` is in.
pub(crate) mod fg;

/// What the user asked for, read from the environment once.
#[derive(Clone, Debug)]
pub struct Asked {
    pub xess: bool,
    /// Folders `libxess.dll` is looked for in, in order.
    pub dirs: Vec<PathBuf>,
    pub jitter: [f32; 2],
    pub mvec: [f32; 2],
    pub reactive: bool,
}

impl Asked {
    pub fn from_env() -> Self {
        let var = |name: &str| std::env::var(name).ok();
        let on = |name: &str| var(name).is_some_and(|v| v.trim() == "1");
        let dirs = match var("DARNER_XESS_DIR").filter(|v| !v.trim().is_empty()) {
            Some(dir) => vec![PathBuf::from(dir)],
            None => {
                let mut dirs = vec![PathBuf::from(DEFAULT_DIR)];
                if let Some(here) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
                    dirs.push(here.join(r"intel-sdk\xess\bin"));
                    dirs.push(here);
                }
                dirs
            }
        };
        Asked {
            xess: on("DARNER_XESS"),
            dirs,
            jitter: plan::pair(var("DARNER_XESS_JITTER").as_deref()),
            mvec: plan::pair(var("DARNER_XESS_MV").as_deref()),
            reactive: on("DARNER_XESS_REACTIVE"),
        }
    }
}

struct Library(windows_sys::Win32::Foundation::HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: this owns the reference LoadLibraryExW took.
        unsafe { windows_sys::Win32::Foundation::FreeLibrary(self.0) };
    }
}

/// The library's exports.
struct Functions {
    _library: Library,
    version: abi::Version,
    get_optimal: abi::GetOptimalInputResolution,
    get_xefx_version: abi::GetIntelXeFxVersion,
    destroy: abi::DestroyContext,
    set_velocity_scale: abi::SetVelocityScale,
    set_exposure_multiplier: abi::SetExposureMultiplier,
    set_logging: abi::SetLoggingCallback,
    is_optimal_driver: abi::IsOptimalDriver,
    create: abi::D3d12CreateContext,
    init: abi::D3d12Init,
    execute: abi::D3d12Execute,
}

// SAFETY: a module handle and function pointers into it; the library's
// calls are serialised by `UPSCALER`'s lock.
unsafe impl Send for Functions {}
// SAFETY: as above.
unsafe impl Sync for Functions {}

static LIB: OnceLock<Functions> = OnceLock::new();
static ASKED: OnceLock<Asked> = OnceLock::new();
static GIVEN_UP: AtomicBool = AtomicBool::new(false);

/// Loads `libxess.dll` if `DARNER_XESS=1`: whether XeSS may take the
/// title's upscalings (the card is asked when the first one comes, on the
/// host device). A missing or unsigned library is a warning, and the title's
/// upscaling stays as it was.
pub fn init(asked: &Asked) -> bool {
    if !asked.xess {
        return false;
    }
    let _ = ASKED.set(asked.clone());
    let mut why = Vec::new();
    for dir in &asked.dirs {
        match load(&dir.join(LIBRARY)) {
            Ok(functions) => {
                let v = functions.version;
                tracing::info!(
                    folder = %dir.display(),
                    version = format_args!("{}.{}.{}", v.major, v.minor, v.patch),
                    "XeSS: libxess.dll loaded; XeSS takes the title's upscalings that DLSS does not"
                );
                let _ = LIB.set(functions);
                fg::init(dir);
                return true;
            }
            Err(e) => why.push(e),
        }
    }
    tracing::warn!(
        "XeSS: {} (DARNER_XESS_DIR names the folder of Intel's libxess.dll); the title's own upscaling runs",
        why.join("; ")
    );
    false
}

/// XeSS Frame Generation: whether it was asked for (`DARNER_XESS_FG=1`),
/// and whether its libraries are loaded (for the start's lines).
pub fn framegen() -> (bool, bool) {
    (fg::asked(), fg::loaded())
}

/// Whether XeSS is loaded and not given up.
pub fn available() -> bool {
    LIB.get().is_some() && !GIVEN_UP.load(Relaxed)
}

fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn load(path: &Path) -> Result<Functions, String> {
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    if !path.is_file() {
        return Err(format!("no {}", path.display()));
    }
    crate::streamline::verify_signature(path)?;
    let file = wide(path);
    // Its own folder and System32 only, never the current folder.
    // SAFETY: a NUL-terminated full path.
    let module =
        unsafe { LoadLibraryExW(file.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if module.is_null() {
        return Err(format!("{} did not load ({})", path.display(), std::io::Error::last_os_error()));
    }
    let library = Library(module);
    let find = |name: &CStr| {
        // SAFETY: a loaded module and a NUL-terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as *const c_void)
            .ok_or_else(|| format!("{LIBRARY} has no {}", name.to_string_lossy()))
    };
    macro_rules! get {
        ($name:literal, $t:ty) => {
            // SAFETY: the export of that name has the header's signature.
            unsafe { std::mem::transmute::<*const c_void, $t>(find($name)?) }
        };
    }
    let get_version = get!(c"xessGetVersion", abi::GetVersion);
    let mut version = abi::Version::default();
    // SAFETY: a structure to fill.
    let code = unsafe { get_version(&mut version) };
    if !abi::ok(code) {
        return Err(format!("xessGetVersion: {} ({code})", abi::result_name(code)));
    }
    // The 2.x / 3 SDK API this file is written against (`xess_d3d12_init_params_t`
    // with its node masks and heaps); 1.x lays its structures out otherwise.
    if version.major < 2 {
        return Err(format!("{LIBRARY} is XeSS {}.{}.{}; this build needs 2.0 or later", version.major, version.minor, version.patch));
    }
    Ok(Functions {
        version,
        get_optimal: get!(c"xessGetOptimalInputResolution", abi::GetOptimalInputResolution),
        get_xefx_version: get!(c"xessGetIntelXeFXVersion", abi::GetIntelXeFxVersion),
        destroy: get!(c"xessDestroyContext", abi::DestroyContext),
        set_velocity_scale: get!(c"xessSetVelocityScale", abi::SetVelocityScale),
        set_exposure_multiplier: get!(c"xessSetExposureMultiplier", abi::SetExposureMultiplier),
        set_logging: get!(c"xessSetLoggingCallback", abi::SetLoggingCallback),
        is_optimal_driver: get!(c"xessIsOptimalDriver", abi::IsOptimalDriver),
        create: get!(c"xessD3D12CreateContext", abi::D3d12CreateContext),
        init: get!(c"xessD3D12Init", abi::D3d12Init),
        execute: get!(c"xessD3D12Execute", abi::D3d12Execute),
        _library: library,
    })
}

/// XeSS's own log, into ours.
unsafe extern "C" fn log(message: *const c_char, level: i32) {
    if message.is_null() {
        return;
    }
    // SAFETY: XeSS passes a NUL-terminated message for the call.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    match level {
        abi::LOG_ERROR => tracing::error!(target: "xess", "{text}"),
        abi::LOG_WARNING => tracing::warn!(target: "xess", "{text}"),
        abi::LOG_INFO => tracing::info!(target: "xess", "{text}"),
        _ => tracing::debug!(target: "xess", "{text}"),
    }
}

/// The level XeSS is asked to log from: warnings, or everything with the
/// diagnostics build.
const LOG_LEVEL: i32 = if cfg!(feature = "diagnostics") { abi::LOG_DEBUG } else { abi::LOG_WARNING };

/// The XeSS init flags for an upscaling whose FidelityFX context was made
/// with `ffx` (`plan::FFX_*`), given whether an exposure texture and a
/// responsive mask are passed. LDR colour takes no exposure (the guide:
/// "set the exposure value to 1.0 and avoid using auto-exposure").
pub(crate) fn init_flags(ffx: u32, exposure_texture: bool, responsive: bool) -> u32 {
    let mut flags = abi::INIT_NONE;
    if ffx & plan::FFX_DISPLAY_RESOLUTION_MOTION_VECTORS != 0 {
        flags |= abi::INIT_HIGH_RES_MV;
    }
    if ffx & plan::FFX_DEPTH_INVERTED != 0 {
        flags |= abi::INIT_INVERTED_DEPTH;
    }
    if ffx & plan::FFX_MOTION_VECTORS_JITTER_CANCELLATION != 0 {
        flags |= abi::INIT_JITTERED_MV;
    }
    if ffx & plan::FFX_HIGH_DYNAMIC_RANGE == 0 {
        flags |= abi::INIT_LDR_INPUT_COLOR;
    } else if ffx & plan::FFX_AUTO_EXPOSURE != 0 {
        flags |= abi::INIT_ENABLE_AUTOEXPOSURE;
    } else if exposure_texture {
        flags |= abi::INIT_EXPOSURE_SCALE_TEXTURE;
    }
    if responsive {
        flags |= abi::INIT_RESPONSIVE_PIXEL_MASK;
    }
    flags
}

/// XeSS's answer for a quality setting and an output: the optimal input
/// size, the smallest and the largest it takes (`None` if it refused).
pub(crate) type Sizes = Option<[[u32; 2]; 3]>;

/// The quality setting for a `render` scene and an `output`: `current` if
/// its range still holds the scene (no re-initialisation for a scene that
/// moves within it), else, of the settings whose range holds it, the one
/// whose optimal size is nearest to it. `None` if none holds it.
pub(crate) fn pick_quality(render: [u32; 2], output: [u32; 2], sizes: &[(u32, Sizes)], current: Option<u32>) -> Option<u32> {
    if render.contains(&0) || render[0] > output[0] || render[1] > output[1] {
        return None;
    }
    let holds = |s: &[[u32; 2]; 3]| (0..2).all(|i| s[1][i] <= render[i] && render[i] <= s[2][i]);
    if let Some(c) = current
        && sizes.iter().any(|(q, s)| *q == c && s.as_ref().is_some_and(holds))
    {
        return Some(c);
    }
    let area = |s: [u32; 2]| u64::from(s[0]) * u64::from(s[1]);
    sizes
        .iter()
        .filter_map(|(q, s)| s.filter(|s| holds(s)).map(|s| (*q, s)))
        .min_by_key(|(_, s)| area(s[0]).abs_diff(area(render)))
        .map(|(q, _)| q)
}

/// What an XeSS context was initialised for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Config {
    output: [u32; 2],
    quality: u32,
    flags: u32,
}

/// One XeSS context. Its raw handle stays in here; it is destroyed in
/// [`Drop`], by whoever made sure no recorded work still uses it.
struct Context {
    handle: abi::Context,
    /// Which context this is (tickets name it).
    id: u64,
    config: Option<Config>,
    velocity_scale: Option<[f32; 2]>,
    exposure_multiplier: Option<f32>,
}

// SAFETY: an XeSS handle, used only under `UPSCALER`'s lock (XeSS-SR is not
// thread safe, and has no affinity this fork relies on).
unsafe impl Send for Context {}

impl Context {
    fn new(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device, id: u64) -> Result<Context, String> {
        let lib = LIB.get().ok_or("XeSS is not loaded")?;
        let mut handle: abi::Context = std::ptr::null_mut();
        // SAFETY: the live host device (borrowed for the call; XeSS takes its
        // own reference) and an out pointer.
        let code = unsafe { (lib.create)(device.as_raw(), &mut handle) };
        if !abi::ok(code) || handle.is_null() {
            return Err(format!("xessD3D12CreateContext: {} ({code})", abi::result_name(code)));
        }
        // SAFETY: a context just made and a callback that lives for the process.
        let logging = unsafe { (lib.set_logging)(handle, LOG_LEVEL, log) };
        // SAFETY: as above.
        let optimal_driver = unsafe { (lib.is_optimal_driver)(handle) };
        let mut xefx = abi::Version::default();
        // SAFETY: as above, and a structure to fill.
        let xefx_code = unsafe { (lib.get_xefx_version)(handle, &mut xefx) };
        tracing::info!(
            id,
            logging,
            optimal_driver = abi::result_name(optimal_driver),
            xefx = format_args!("{}.{}.{} ({})", xefx.major, xefx.minor, xefx.patch, abi::result_name(xefx_code)),
            "XeSS: context made on the host device"
        );
        Ok(Context { handle, id, config: None, velocity_scale: None, exposure_multiplier: None })
    }

    /// The sizes XeSS answers for each quality setting at `output`.
    fn sizes(&self, output: [u32; 2]) -> Vec<(u32, Sizes)> {
        let Some(lib) = LIB.get() else { return Vec::new() };
        abi::QUALITIES
            .iter()
            .map(|&quality| {
                let (mut optimal, mut min, mut max) = Default::default();
                // SAFETY: a live context, an output size and three to fill.
                let code = unsafe { (lib.get_optimal)(self.handle, &abi::Size::of(output), quality, &mut optimal, &mut min, &mut max) };
                let sizes = (abi::ok(code) && !optimal.pair().contains(&0)).then(|| [optimal.pair(), min.pair(), max.pair()]);
                tracing::info!(
                    quality = abi::quality_name(quality),
                    ?output,
                    result = abi::result_name(code),
                    ?sizes,
                    "XeSS: xessGetOptimalInputResolution"
                );
                (quality, sizes)
            })
            .collect()
    }

    fn init(&mut self, config: Config) -> Result<(), String> {
        let lib = LIB.get().ok_or("XeSS is not loaded")?;
        let params = abi::InitParams::new(config.output, config.quality, config.flags);
        // SAFETY: a live context no recorded work uses, and filled parameters.
        let code = unsafe { (lib.init)(self.handle, &params) };
        if !abi::ok(code) {
            self.config = None;
            return Err(format!("xessD3D12Init: {} ({code})", abi::result_name(code)));
        }
        self.config = Some(config);
        self.velocity_scale = None;
        self.exposure_multiplier = None;
        Ok(())
    }

    /// The per-frame scales, set where they changed.
    fn set_scales(&mut self, velocity: [f32; 2], exposure_multiplier: f32) -> Result<(), String> {
        let lib = LIB.get().ok_or("XeSS is not loaded")?;
        if self.velocity_scale != Some(velocity) {
            // SAFETY: a live, initialised context.
            let code = unsafe { (lib.set_velocity_scale)(self.handle, velocity[0], velocity[1]) };
            if !abi::ok(code) {
                return Err(format!("xessSetVelocityScale: {} ({code})", abi::result_name(code)));
            }
            self.velocity_scale = Some(velocity);
        }
        if self.exposure_multiplier != Some(exposure_multiplier) {
            // SAFETY: as above.
            let code = unsafe { (lib.set_exposure_multiplier)(self.handle, exposure_multiplier) };
            if !abi::ok(code) {
                return Err(format!("xessSetExposureMultiplier: {} ({code})", abi::result_name(code)));
            }
            self.exposure_multiplier = Some(exposure_multiplier);
        }
        Ok(())
    }

    /// Records the upscaling of `params` into the open `list`.
    fn execute(&self, list: &windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList, params: &abi::ExecuteParams) -> i32 {
        let Some(lib) = LIB.get() else { return abi::ERROR_UNINITIALIZED };
        // SAFETY: a live, initialised context; an open list; textures that
        // live until the list has run (the list holds them, `external::host_texture`).
        unsafe { (lib.execute)(self.handle, list.as_raw(), params) }
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        let Some(lib) = LIB.get() else { return };
        // SAFETY: our context; whoever drops it waited for the work that used it.
        let code = unsafe { (lib.destroy)(self.handle) };
        tracing::info!(id = self.id, result = abi::result_name(code), "XeSS: context destroyed");
    }
}

/// The contexts: the live one, and older ones whose recorded work may not
/// have run yet.
#[derive(Default)]
struct Upscaler {
    live: Option<Context>,
    retired: Vec<Context>,
    /// Contexts to destroy once submitted work has run ([`reap`]).
    doomed: Vec<Context>,
    next_id: u64,
    /// XeSS's sizes per output.
    sizes: Vec<([u32; 2], Vec<(u32, Sizes)>)>,
}

impl Upscaler {
    /// The context `old` (initialised, maybe in recorded lists) is put
    /// aside. shortcut: kept until [`destroyed`] or until more than
    /// [`RETIRED_KEPT`] are aside, then the oldest goes after the submitted
    /// work has run ([`reap`]). A list recorded with it and still not
    /// submitted three size changes later would read freed memory; sizes
    /// change at a resolution change, seconds apart.
    fn retire(&mut self, old: Context) {
        self.retired.push(old);
        if self.retired.len() > RETIRED_KEPT {
            let oldest = self.retired.remove(0);
            self.doomed.push(oldest);
        }
    }
}

/// Destroys the contexts marked for it, after the submitted work has run.
/// The wait is made without the lock: a list thread recording an upscaling
/// takes it, and the wait may be for that list.
fn reap(all: bool) {
    let doomed: Vec<Context> = {
        let mut guard = upscaler();
        let Some(u) = guard.as_mut() else { return };
        if all {
            let live = u.live.take();
            u.doomed.extend(u.retired.drain(..).chain(live));
        }
        std::mem::take(&mut u.doomed)
    };
    if doomed.is_empty() {
        return;
    }
    crate::external::finish_submitted();
    // Destroyed under the lock: XeSS is not thread safe.
    let guard = upscaler();
    drop(doomed);
    drop(guard);
}

static UPSCALER: Mutex<Option<Upscaler>> = Mutex::new(None);

fn upscaler() -> std::sync::MutexGuard<'static, Option<Upscaler>> {
    UPSCALER.lock().unwrap_or_else(|e| e.into_inner())
}

static TAKEN: AtomicU64 = AtomicU64::new(0);
static DONE: AtomicU64 = AtomicU64::new(0);
static DONE_ALL: AtomicU64 = AtomicU64::new(0);
static FELL_BACK: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
static FAILED_IN_A_ROW: AtomicU64 = AtomicU64::new(0);
static LAST: Mutex<Option<(Config, [u32; 2])>> = Mutex::new(None);
static LAST_AT: Mutex<Option<(u32, [u32; 2], [u32; 2], std::time::Instant)>> = Mutex::new(None);

/// A failure that counts toward giving XeSS up.
fn failed_once(why: &str) {
    let n = FAILED_IN_A_ROW.fetch_add(1, Relaxed) + 1;
    if n == FAILED_ENOUGH && !GIVEN_UP.swap(true, Relaxed) {
        tracing::warn!("XeSS: {n} failures in a row (the last: {why}); XeSS is off for the run, the title's own upscaling (or the plain one) runs");
    }
}

/// What the title's thread settled for an upscaling: the context and the
/// settings its recording uses.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Ticket {
    context: u64,
    config: Config,
    exposure_texture: bool,
    responsive: bool,
}

/// Whether input `i` of `up` is given to XeSS under `flags`.
fn used(up: &Upscale, i: usize, flags: u32) -> bool {
    !up.resources[i].0.is_null()
        && match i {
            EXPOSURE => flags & abi::INIT_EXPOSURE_SCALE_TEXTURE != 0,
            REACTIVE => flags & abi::INIT_RESPONSIVE_PIXEL_MASK != 0,
            _ => true,
        }
}

/// On the title's thread, before the upscaling is put in its list: whether
/// XeSS takes it, with the context initialised for its sizes and flags. An
/// `Err` leaves it to the title's own upscaling (or the plain one).
pub(crate) fn prepare(up: &Upscale) -> Result<Ticket, &'static str> {
    let ticket = settle(up);
    if ticket.is_err() {
        REFUSED.fetch_add(1, Relaxed);
    }
    reap(false);
    ticket
}

fn settle(up: &Upscale) -> Result<Ticket, &'static str> {
    if !available() {
        return Err(if GIVEN_UP.load(Relaxed) { "XeSS failed too often and is off for the run" } else { "XeSS is not loaded" });
    }
    let asked = ASKED.get().cloned().unwrap_or_else(Asked::from_env);
    let camera = up.camera;
    let exposure_texture = !up.resources[EXPOSURE].0.is_null();
    let responsive = asked.reactive && !up.resources[REACTIVE].0.is_null();
    let flags = init_flags(camera.flags, exposure_texture, responsive);
    // The textures, as host textures in the states XeSS reads and writes.
    for i in [COLOUR, DEPTH, MOTION, EXPOSURE, REACTIVE, OUTPUT] {
        if !used(up, i, flags) {
            continue;
        }
        let resource = up.resources[i].0;
        if !crate::resource::is_resource(resource) {
            return Err("a texture of the upscaling is no resource of ours");
        }
        let Some(copy) = crate::resource::host_copy(resource) else {
            return Err("a texture of the upscaling has no host copy (a buffer?)");
        };
        let wanted = if i == OUTPUT { OUTPUT_STATE } else { INPUT_STATE };
        if crate::host::legal_state(&copy.texture, wanted) != wanted {
            return Err(if i == OUTPUT {
                "the output cannot be written by a compute shader (no unordered access)"
            } else {
                "an input cannot be read by a compute shader"
            });
        }
    }
    let host = crate::host::host().ok_or("no host device")?;
    let mut guard = upscaler();
    let u = guard.get_or_insert_with(Upscaler::default);
    if u.live.is_none() {
        if let Some((major, minor)) = crate::streamline::device_shader_model(&host.device)
            && (major, minor) < (6, 4)
        {
            GIVEN_UP.store(true, Relaxed);
            tracing::warn!(major, minor, "XeSS: the card runs shader model {major}.{minor}, XeSS needs 6.4; XeSS is off for the run");
            return Err("the card has no shader model 6.4");
        }
        u.next_id += 1;
        match Context::new(&host.device, u.next_id) {
            Ok(c) => u.live = Some(c),
            Err(why) => {
                tracing::warn!("XeSS: {why}");
                failed_once(&why);
                return Err("XeSS made no context on this device");
            }
        }
    }
    let output = camera.output;
    if !u.sizes.iter().any(|(o, _)| *o == output) {
        let sizes = u.live.as_ref().map(|c| c.sizes(output)).unwrap_or_default();
        u.sizes.push((output, sizes));
    }
    let sizes = u.sizes.iter().find(|(o, _)| *o == output).map(|(_, s)| s.as_slice()).unwrap_or_default();
    let live_config = u.live.as_ref().and_then(|c| c.config);
    let current = live_config.filter(|c| c.output == output && c.flags == flags).map(|c| c.quality);
    let Some(quality) = pick_quality(camera.render, output, sizes, current) else {
        once!(warn, render = ?camera.render, ?output, ?sizes, "XeSS: no quality setting takes this scene size for this output");
        return Err("no XeSS quality setting takes this render size for this output");
    };
    let config = Config { output, quality, flags };
    if live_config != Some(config) {
        if live_config.is_some() {
            // The live context may be in recorded work: a new one for the new
            // sizes, the old one put aside.
            u.next_id += 1;
            let fresh = match Context::new(&host.device, u.next_id) {
                Ok(c) => c,
                Err(why) => {
                    tracing::warn!("XeSS: {why}");
                    failed_once(&why);
                    return Err("XeSS made no context on this device");
                }
            };
            if let Some(old) = u.live.replace(fresh) {
                u.retire(old);
            }
        }
        let Some(live) = u.live.as_mut() else { return Err("XeSS has no context") };
        let began = std::time::Instant::now();
        if let Err(why) = live.init(config) {
            tracing::warn!(?config, "XeSS: {why}");
            failed_once(&why);
            return Err("XeSS was not initialised for these sizes");
        }
        tracing::info!(
            context = live.id,
            ?output,
            render = ?camera.render,
            quality = abi::quality_name(quality),
            flags = format_args!("{flags:#x}"),
            ms = began.elapsed().as_millis() as u64,
            "XeSS: initialised"
        );
    }
    let Some(live) = u.live.as_mut() else { return Err("XeSS has no context") };
    let velocity = [0, 1].map(|i| camera.motion_scale[i] * asked.mvec[i]);
    let exposure_multiplier = if up.pre_exposure > 0.0 { 1.0 / up.pre_exposure } else { 1.0 };
    if let Err(why) = live.set_scales(velocity, exposure_multiplier) {
        tracing::warn!("XeSS: {why}");
        failed_once(&why);
        return Err("XeSS did not take the frame's scales");
    }
    TAKEN.fetch_add(1, Relaxed);
    Ok(Ticket { context: live.id, config, exposure_texture: used(up, EXPOSURE, flags), responsive: used(up, REACTIVE, flags) })
}

/// The upscaling `up` recorded by XeSS into `host` (where the title's list
/// now is), with what [`prepare`] settled. Where XeSS cannot run it there,
/// the plain upscaling runs in its place. Whether anything was recorded (the
/// title's state is then set again).
pub(crate) fn record(host: &crate::host::HostList, up: &Upscale, ticket: Ticket, id: u64) -> bool {
    let camera = up.camera;
    let asked = ASKED.get().cloned().unwrap_or_else(Asked::from_env);
    let mut textures: [Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource>; 7] = Default::default();
    let fail = |why: &str| {
        FAILED.fetch_add(1, Relaxed);
        failed_once(why);
        tracing::warn!(id, "XeSS: the upscaling was not recorded: {why} (the output keeps what it had)");
        false
    };
    for i in [COLOUR, DEPTH, MOTION, EXPOSURE, REACTIVE, OUTPUT] {
        if !used(up, i, ticket.config.flags) {
            continue;
        }
        let resource = up.resources[i].0;
        if i != OUTPUT && crate::external::prepare_input(host, resource).is_none() {
            return fail("an input could not be prepared");
        }
        let wanted = if i == OUTPUT { OUTPUT_STATE } else { INPUT_STATE };
        let Some((texture, legal)) = crate::external::host_texture(host, resource, wanted) else {
            return fail("a texture has no host copy");
        };
        if legal != wanted {
            return fail("a texture cannot be in the state XeSS needs");
        }
        textures[i] = Some(texture);
    }
    let (Some(colour), Some(output)) = (textures[COLOUR].clone(), textures[OUTPUT].clone()) else {
        return fail("no colour or output");
    };
    let plain = |why: &str| -> bool {
        let ran = crate::host::host().is_some_and(|h| crate::upscale_fallback::record(h, &host.list, &colour, camera.render, &output, camera.output));
        if ran {
            crate::external::output_written(up.resources[OUTPUT].0);
            FELL_BACK.fetch_add(1, Relaxed);
            once!(warn, id, "XeSS: {why}; the plain (bilinear) upscaling ran in its place");
            true
        } else {
            fail(why)
        }
    };
    let guard = upscaler();
    let Some(live) = guard.as_ref().and_then(|u| u.live.as_ref()).filter(|c| c.id == ticket.context && c.config == Some(ticket.config)) else {
        drop(guard);
        return plain("the XeSS context was remade for other sizes before this list was recorded");
    };
    let raw = |t: &Option<windows::Win32::Graphics::Direct3D12::ID3D12Resource>| t.as_ref().map_or(std::ptr::null_mut(), |t| t.as_raw());
    let jitter = [0, 1].map(|i| camera.jitter[i] * asked.jitter[i]);
    let params = abi::ExecuteParams {
        color: raw(&textures[COLOUR]),
        velocity: raw(&textures[MOTION]),
        depth: raw(&textures[DEPTH]),
        exposure_scale: if ticket.exposure_texture { raw(&textures[EXPOSURE]) } else { std::ptr::null_mut() },
        responsive_mask: if ticket.responsive { raw(&textures[REACTIVE]) } else { std::ptr::null_mut() },
        output: raw(&textures[OUTPUT]),
        jitter_x: jitter[0],
        jitter_y: jitter[1],
        exposure: 1.0,
        reset_history: u32::from(camera.reset),
        input_width: camera.render[0],
        input_height: camera.render[1],
        ..Default::default()
    };
    let code = live.execute(&host.list, &params);
    let context = live.id;
    drop(guard);
    if !abi::ok(code) {
        let why = format!("xessD3D12Execute: {} ({code})", abi::result_name(code));
        once!(warn, id, "XeSS: {why}");
        failed_once(&why);
        // XeSS may have bound its own heaps and pipeline before it failed:
        // the title's state is set again either way.
        plain("XeSS did not record the upscaling");
        return true;
    }
    FAILED_IN_A_ROW.store(0, Relaxed);
    crate::external::output_written(up.resources[OUTPUT].0);
    DONE.fetch_add(1, Relaxed);
    let all = DONE_ALL.fetch_add(1, Relaxed) + 1;
    *LAST_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some((ticket.config.quality, camera.render, camera.output, std::time::Instant::now()));
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let now = (ticket.config, camera.render);
    if all == 1 || *last != Some(now) {
        *last = Some(now);
        tracing::info!(
            context,
            render = ?camera.render,
            output = ?camera.output,
            quality = abi::quality_name(ticket.config.quality),
            flags = format_args!("{:#x}", ticket.config.flags),
            hdr = camera.flags & plan::FFX_HIGH_DYNAMIC_RANGE != 0,
            depth_inverted = camera.depth_inverted(),
            display_motion_vectors = camera.display_motion_vectors(),
            auto_exposure = ticket.config.flags & abi::INIT_ENABLE_AUTOEXPOSURE != 0,
            exposure_texture = ticket.exposure_texture,
            responsive = ticket.responsive,
            ?jitter,
            velocity_scale = ?[0, 1].map(|i| camera.motion_scale[i] * asked.mvec[i]),
            pre_exposure = up.pre_exposure,
            evaluations = all,
            "XeSS: upscaling recorded in place of the title's FidelityFX"
        );
    }
    true
}

/// What XeSS upscaled in the last two seconds: the quality setting's name,
/// the scene's size and the output's (for the F3 panel).
pub(crate) fn upscaled_lately() -> Option<(&'static str, [u32; 2], [u32; 2])> {
    let (quality, render, output, at) = (*LAST_AT.lock().unwrap_or_else(|e| e.into_inner()))?;
    (at.elapsed() < std::time::Duration::from_secs(2)).then(|| (abi::quality_name(quality), render, output))
}

/// The title's FidelityFX upscaler is destroyed: every XeSS context goes
/// once submitted work has run (the next upscaling makes one again).
pub fn destroyed() {
    let any = upscaler().as_ref().is_some_and(|u| u.live.is_some() || !u.retired.is_empty() || !u.doomed.is_empty());
    if any {
        reap(true);
        tracing::info!("XeSS: the title's upscaler was destroyed; XeSS let go of its contexts");
    }
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    if LIB.get().is_none() {
        return;
    }
    let [taken, done, plain, failed, refused] = [&TAKEN, &DONE, &FELL_BACK, &FAILED, &REFUSED].map(|c| c.swap(0, Relaxed));
    if taken + refused == 0 {
        return;
    }
    tracing::info!(
        "XeSS per frame: {:.2} upscalings taken, {:.2} recorded by XeSS, {:.2} by the plain one in its place, {:.2} failed, {:.2} left to the title's own ({} by XeSS so far{})",
        taken as f64 / frames,
        done as f64 / frames,
        plain as f64 / frames,
        failed as f64 / frames,
        refused as f64 / frames,
        DONE_ALL.load(Relaxed),
        if GIVEN_UP.load(Relaxed) { "; given up for the run" } else { "" }
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_follow_the_title_fidelityfx_flags() {
        let hdr_inverted = plan::FFX_HIGH_DYNAMIC_RANGE | plan::FFX_DEPTH_INVERTED;
        assert_eq!(init_flags(hdr_inverted, true, false), abi::INIT_INVERTED_DEPTH | abi::INIT_EXPOSURE_SCALE_TEXTURE);
        assert_eq!(init_flags(hdr_inverted, false, false), abi::INIT_INVERTED_DEPTH);
        assert_eq!(
            init_flags(hdr_inverted | plan::FFX_AUTO_EXPOSURE, true, false),
            abi::INIT_INVERTED_DEPTH | abi::INIT_ENABLE_AUTOEXPOSURE
        );
        assert_eq!(
            init_flags(plan::FFX_DISPLAY_RESOLUTION_MOTION_VECTORS | plan::FFX_MOTION_VECTORS_JITTER_CANCELLATION, true, true),
            abi::INIT_HIGH_RES_MV | abi::INIT_JITTERED_MV | abi::INIT_LDR_INPUT_COLOR | abi::INIT_RESPONSIVE_PIXEL_MASK
        );
    }

    #[test]
    fn ldr_colour_takes_no_exposure() {
        let flags = init_flags(plan::FFX_AUTO_EXPOSURE, true, false);
        assert_eq!(flags, abi::INIT_LDR_INPUT_COLOR);
    }

    /// Sizes in the shape XeSS answers for 2560x1440: each setting's optimal
    /// size with a range around it (made up for the test, not Intel's).
    fn sizes_1440p() -> Vec<(u32, Sizes)> {
        let at = |w: u32, h: u32| Some([[w, h], [w * 9 / 10, h * 9 / 10], [w * 11 / 10, h * 11 / 10]]);
        vec![
            (abi::QUALITY_AA, Some([[2560, 1440], [2560, 1440], [2560, 1440]])),
            (abi::QUALITY_ULTRA_QUALITY_PLUS, at(1969, 1108)),
            (abi::QUALITY_ULTRA_QUALITY, at(1707, 960)),
            (abi::QUALITY_QUALITY, at(1506, 847)),
            (abi::QUALITY_BALANCED, at(1280, 720)),
            (abi::QUALITY_PERFORMANCE, at(1113, 626)),
            (abi::QUALITY_ULTRA_PERFORMANCE, None),
        ]
    }

    #[test]
    fn the_quality_follows_the_scene_size() {
        let s = sizes_1440p();
        assert_eq!(pick_quality([2560, 1440], [2560, 1440], &s, None), Some(abi::QUALITY_AA));
        assert_eq!(pick_quality([1706, 960], [2560, 1440], &s, None), Some(abi::QUALITY_ULTRA_QUALITY));
        assert_eq!(pick_quality([1280, 720], [2560, 1440], &s, None), Some(abi::QUALITY_BALANCED));
        // Nothing takes a scene this small, nor one larger than the output.
        assert_eq!(pick_quality([640, 360], [2560, 1440], &s, None), None);
        assert_eq!(pick_quality([2600, 1440], [2560, 1440], &s, None), None);
        assert_eq!(pick_quality([0, 720], [2560, 1440], &s, None), None);
    }

    #[test]
    fn the_current_quality_stays_while_it_holds_the_scene() {
        let s = sizes_1440p();
        // 1160x660 is in both balanced's and performance's ranges; nearer performance.
        assert_eq!(pick_quality([1160, 660], [2560, 1440], &s, None), Some(abi::QUALITY_PERFORMANCE));
        assert_eq!(pick_quality([1160, 660], [2560, 1440], &s, Some(abi::QUALITY_BALANCED)), Some(abi::QUALITY_BALANCED));
        // A current setting that no longer holds it is left.
        assert_eq!(pick_quality([1506, 847], [2560, 1440], &s, Some(abi::QUALITY_PERFORMANCE)), Some(abi::QUALITY_QUALITY));
    }
}

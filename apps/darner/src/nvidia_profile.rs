//! An NVIDIA driver profile (DRS) for this executable, written through NVAPI (#4).
//!
//! NVIDIA's D3D12 driver reserves 512 MB of VA for the machine code of pipelines in use and can
//! remove the device when a submission needs more. Nine default-profile removals on RTX 4090s,
//! plus Darner's RTX 4070 Ti SUPER captures, clustered at 2,069-2,708 distinct first-bound
//! pipelines. A 2 GiB profile crossed 3,197 pipelines for 38.6 minutes on an RTX 4090 and 3,063
//! for 13.4 minutes on an RTX 3090. Setting `0x001ABC0F` ("the amount of VA space in bytes reserved
//! for the shader heap") raises that reservation. This writes only that setting into [`PROFILE`],
//! which holds only the current Darner executable, so [`remove`] can take it out safely.
//!
//! Adapted from xcl-dev/xcl a00530e (GPL-3.0-or-later), whose issue #2403 measured the driver
//! failure near 448 MB of cached shader code and established the NVAPI setting.

use std::ffi::c_void;
use std::path::{Path, PathBuf};

use clap::{Subcommand, ValueEnum};
use windows_sys::Win32::Foundation::{
    CloseHandle, FreeLibrary, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, INFINITE, ReleaseMutex, WaitForSingleObject,
};

/// The setting: VA space in bytes reserved for the shader heap (a multiple of 64 KiB).
pub const SHADER_HEAP_VA: u32 = 0x001A_BC0F;
/// Prefix of the path-specific profile Darner owns.
pub const PROFILE: &str = "Darner (TrustNo1)";

const UNICODE_LEN: usize = 2048;
type Wide = [u16; UNICODE_LEN];
type Handle = *mut c_void;

#[derive(Clone, Copy, ValueEnum)]
pub enum HeapSize {
    OneGib,
    TwoGib,
}

impl HeapSize {
    fn bytes(self) -> u32 {
        match self {
            Self::OneGib => 0x4000_0000,
            Self::TwoGib => 0x8000_0000,
        }
    }
}

#[derive(Clone, Copy, Subcommand)]
pub enum Action {
    /// Show the effective reservation for this executable.
    Status,
    /// Put this executable in Darner's profile and set the reservation.
    Install {
        /// Measured reservation to apply.
        #[arg(value_enum, default_value_t = HeapSize::TwoGib)]
        size: HeapSize,
    },
    /// Delete Darner's profile after verifying that it holds nothing else.
    Remove,
}

#[repr(C)]
struct Profile {
    version: u32,
    name: Wide,
    gpu_support: u32,
    is_predefined: u32,
    num_apps: u32,
    num_settings: u32,
}

#[repr(C)]
struct Application {
    version: u32,
    is_predefined: u32,
    app_name: Wide,
    friendly_name: Wide,
    launcher: Wide,
    file_in_folder: Wide,
    flags: u32,
    command_line: Wide,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Binary {
    len: u32,
    data: [u8; 4096],
}

#[repr(C)]
#[derive(Clone, Copy)]
union Value {
    u32: u32,
    binary: Binary,
    wide: Wide,
}

#[repr(C)]
struct Setting {
    version: u32,
    name: Wide,
    id: u32,
    kind: u32,
    location: u32,
    is_current_predefined: u32,
    is_predefined_valid: u32,
    predefined: Value,
    current: Value,
}

const fn ver<T>(v: u32) -> u32 {
    std::mem::size_of::<T>() as u32 | (v << 16)
}

fn wide(s: &str) -> Result<Wide, String> {
    let text: Vec<u16> = s.encode_utf16().collect();
    if text.len() >= UNICODE_LEN {
        return Err("text is too long for NVAPI".into());
    }
    let mut w = [0u16; UNICODE_LEN];
    w[..text.len()].copy_from_slice(&text);
    Ok(w)
}

fn zeroed<T>() -> Box<T> {
    // SAFETY: every type here is plain integers / arrays, for which all-zero is valid.
    unsafe { Box::new(std::mem::zeroed()) }
}

type Status = i32;
const OK: Status = 0;
const INVALID_USER_PRIVILEGE: Status = -137;
const ACCESS_DENIED: Status = -175;
const SETTING_NOT_FOUND: Status = -160;
const PROFILE_NOT_FOUND: Status = -163;
const EXECUTABLE_NOT_FOUND: Status = -166; // values from NVIDIA/nvapi nvapi_lite_common.h

struct Library(*mut c_void);

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: this is the owned handle returned by LoadLibraryExW.
        unsafe {
            FreeLibrary(self.0);
        }
    }
}

struct ProfileLock(HANDLE);

impl ProfileLock {
    fn acquire() -> Result<Self, String> {
        let name: Vec<u16> = "Global\\DarnerNvidiaProfile".encode_utf16().chain([0]).collect();
        // SAFETY: no security descriptor, initially unowned, and a NUL-terminated name.
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            return Err(format!("creating the NVIDIA profile lock: {}", std::io::Error::last_os_error()));
        }
        // SAFETY: a live mutex handle owned by this guard.
        let waited = unsafe { WaitForSingleObject(handle, INFINITE) };
        if !matches!(waited, WAIT_OBJECT_0 | WAIT_ABANDONED) {
            // SAFETY: no successful wait, but this process still owns the handle.
            unsafe {
                CloseHandle(handle);
            }
            return Err(format!("waiting for the NVIDIA profile lock failed ({waited:#x})"));
        }
        Ok(Self(handle))
    }
}

impl Drop for ProfileLock {
    fn drop(&mut self) {
        // SAFETY: the successful wait acquired this mutex; the handle is owned here.
        unsafe {
            ReleaseMutex(self.0);
            CloseHandle(self.0);
        }
    }
}

struct Api {
    _library: Library,
    unload: unsafe extern "C" fn() -> Status,
    create_session: unsafe extern "C" fn(*mut Handle) -> Status,
    destroy_session: unsafe extern "C" fn(Handle) -> Status,
    load: unsafe extern "C" fn(Handle) -> Status,
    save: unsafe extern "C" fn(Handle) -> Status,
    find_app: unsafe extern "C" fn(Handle, *const u16, *mut Handle, *mut Application) -> Status,
    find_profile: unsafe extern "C" fn(Handle, *const u16, *mut Handle) -> Status,
    create_profile: unsafe extern "C" fn(Handle, *mut Profile, *mut Handle) -> Status,
    delete_profile: unsafe extern "C" fn(Handle, Handle) -> Status,
    create_app: unsafe extern "C" fn(Handle, Handle, *mut Application) -> Status,
    set_setting: unsafe extern "C" fn(Handle, Handle, *mut Setting) -> Status,
    get_setting: unsafe extern "C" fn(Handle, Handle, u32, *mut Setting) -> Status,
    global_profile: unsafe extern "C" fn(Handle, *mut Handle) -> Status,
    base_profile: unsafe extern "C" fn(Handle, *mut Handle) -> Status,
    profile_info: unsafe extern "C" fn(Handle, Handle, *mut Profile) -> Status,
    enum_apps: unsafe extern "C" fn(Handle, Handle, u32, *mut u32, *mut Application) -> Status,
}

fn api() -> Result<Api, String> {
    let name: Vec<u16> = "nvapi64.dll".encode_utf16().chain([0]).collect();
    // SAFETY: a NUL-terminated name, searched only in System32.
    let module = unsafe {
        LoadLibraryExW(
            name.as_ptr(),
            std::ptr::null_mut(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return Err(format!("no nvapi64.dll: {}", std::io::Error::last_os_error()));
    }
    let library = Library(module);
    // SAFETY: the module stays loaded in `library`; NVIDIA documents this cdecl export.
    let qi = unsafe { GetProcAddress(module, c"nvapi_QueryInterface".as_ptr().cast()) }
        .ok_or("no nvapi_QueryInterface")?;
    // SAFETY: exact signature of NVIDIA's exported query function.
    let qi: unsafe extern "C" fn(u32) -> *const c_void = unsafe { std::mem::transmute(qi) };
    let get = |id: u32| {
        // SAFETY: a plain lookup in the live NVAPI function table.
        let p = unsafe { qi(id) };
        if p.is_null() { Err(format!("NVAPI has no function {id:#010x}")) } else { Ok(p) }
    };
    macro_rules! function {
        ($id:expr, $ty:ty) => {{
            let address = get($id)?;
            // SAFETY: the ID and signature are from NVIDIA's nvapi_interface.h and nvapi.h.
            unsafe { std::mem::transmute::<*const c_void, $ty>(address) }
        }};
    }
    let init = function!(0x0150_E828, unsafe extern "C" fn() -> Status);
    let unload = function!(0xD22B_DD7E, unsafe extern "C" fn() -> Status);
    let create_session = function!(0x0694_D52E, unsafe extern "C" fn(*mut Handle) -> Status);
    let destroy_session = function!(0xDAD9_CFF8, unsafe extern "C" fn(Handle) -> Status);
    let load = function!(0x375D_BD6B, unsafe extern "C" fn(Handle) -> Status);
    let save = function!(0xFCBC_7E14, unsafe extern "C" fn(Handle) -> Status);
    let find_app = function!(
        0xEEE5_66B2,
        unsafe extern "C" fn(Handle, *const u16, *mut Handle, *mut Application) -> Status
    );
    let find_profile = function!(
        0x7E4A_9A0B,
        unsafe extern "C" fn(Handle, *const u16, *mut Handle) -> Status
    );
    let create_profile = function!(
        0xCC17_6068,
        unsafe extern "C" fn(Handle, *mut Profile, *mut Handle) -> Status
    );
    let delete_profile = function!(0x1709_3206, unsafe extern "C" fn(Handle, Handle) -> Status);
    let create_app = function!(
        0x4347_A9DE,
        unsafe extern "C" fn(Handle, Handle, *mut Application) -> Status
    );
    let set_setting = function!(
        0x577D_D202,
        unsafe extern "C" fn(Handle, Handle, *mut Setting) -> Status
    );
    let get_setting = function!(
        0x73BF_8338,
        unsafe extern "C" fn(Handle, Handle, u32, *mut Setting) -> Status
    );
    let global_profile = function!(0x617B_FF9F, unsafe extern "C" fn(Handle, *mut Handle) -> Status);
    let base_profile = function!(0xDA84_66A0, unsafe extern "C" fn(Handle, *mut Handle) -> Status);
    let profile_info = function!(
        0x61CD_6FD6,
        unsafe extern "C" fn(Handle, Handle, *mut Profile) -> Status
    );
    let enum_apps = function!(
        0x7FA2_173A,
        unsafe extern "C" fn(Handle, Handle, u32, *mut u32, *mut Application) -> Status
    );
    // SAFETY: NVAPI has just been loaded and no other API call has been made.
    let initialized = unsafe { init() };
    if initialized != OK {
        return Err(format!("NvAPI_Initialize: {initialized}"));
    }
    Ok(Api {
        _library: library,
        unload,
        create_session,
        destroy_session,
        load,
        save,
        find_app,
        find_profile,
        create_profile,
        delete_profile,
        create_app,
        set_setting,
        get_setting,
        global_profile,
        base_profile,
        profile_info,
        enum_apps,
    })
}

impl Drop for Api {
    fn drop(&mut self) {
        // SAFETY: paired with the successful NvAPI_Initialize in `api`.
        let _ = unsafe { (self.unload)() };
    }
}

struct Session<'a> {
    api: &'a Api,
    h: Handle,
}

impl<'a> Session<'a> {
    fn open(api: &'a Api) -> Result<Self, String> {
        let mut h = std::ptr::null_mut();
        // SAFETY: valid out pointer, followed by a load on the returned session.
        unsafe {
            check("CreateSession", (api.create_session)(&mut h))?;
            let s = Session { api, h };
            check("LoadSettings", (api.load)(h))?;
            Ok(s)
        }
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        // SAFETY: paired with the successful CreateSession in `open`.
        unsafe { (self.api.destroy_session)(self.h) };
    }
}

fn check(what: &str, s: Status) -> Result<(), String> {
    match s {
        OK => Ok(()),
        INVALID_USER_PRIVILEGE | ACCESS_DENIED => Err(format!(
            "NvAPI_DRS_{what}: {s}; run this explicit command in an elevated terminal"
        )),
        _ => Err(format!("NvAPI_DRS_{what}: {s}")),
    }
}

/// A lookup's result: `true` when found, `false` only for NVAPI's not-found codes, and an error for
/// anything else (an ambiguous executable path, a failed call), so a failure is not read as absence.
fn found(what: &str, s: Status) -> Result<bool, String> {
    match s {
        OK => Ok(true),
        SETTING_NOT_FOUND | PROFILE_NOT_FOUND | EXECUTABLE_NOT_FOUND => Ok(false),
        _ => Err(format!("NvAPI_DRS_{what}: {s}")),
    }
}

/// NVDRS_CURRENT_PROFILE_LOCATION: the setting is stored in this profile rather than inherited.
const CURRENT_PROFILE_LOCATION: u32 = 0;

#[derive(Debug)]
struct AppIdentity {
    predefined: bool,
    name: String,
    friendly_name: String,
    launcher: String,
    file_in_folder: String,
    flags: u32,
    command_line: String,
}

struct HeapStatus {
    bytes: u32,
    location: u32,
    profile_name: String,
    source: ProfileSource,
}

#[derive(Clone, Copy, PartialEq)]
enum ProfileSource {
    Application,
    Global,
    Base,
}

fn app_owned(app: &AppIdentity, exe: &str) -> bool {
    !app.predefined
        // DRS returns lowercase paths with forward slashes even if CreateApplication
        // received an absolute Windows path with backslashes.
        && app.name.replace('\\', "/").eq_ignore_ascii_case(&exe.replace('\\', "/"))
        && app.friendly_name == "Darner"
        && app.launcher.is_empty()
        && app.file_in_folder.is_empty()
        && app.flags == 0
        && app.command_line.is_empty()
}

fn owned(predefined: bool, apps: &[AppIdentity], settings: u32, has_local_heap: bool, exe: &str) -> bool {
    !predefined
        && apps.len() == 1
        && app_owned(&apps[0], exe)
        && settings == 1
        && has_local_heap
}

fn profile_name_of(api: &Api, session: Handle, profile: Handle) -> Result<String, String> {
    let mut info = zeroed::<Profile>();
    info.version = ver::<Profile>(1);
    // SAFETY: live handles and the exact NVDRS_PROFILE_V1 output layout.
    check(
        "GetProfileInfo",
        unsafe { (api.profile_info)(session, profile, &mut *info) },
    )?;
    Ok(text(&info.name))
}

/// Errors unless profile has exactly the path-specific shape Darner writes.
/// Returns the locally stored heap value for an idempotent install.
fn check_owned(
    api: &Api,
    session: Handle,
    profile: Handle,
    expected_profile: &str,
    exe: &str,
) -> Result<u32, String> {
    let mut info = zeroed::<Profile>();
    info.version = ver::<Profile>(1);
    // SAFETY: live handles and the exact NVDRS_PROFILE_V1 output layout.
    check(
        "GetProfileInfo",
        unsafe { (api.profile_info)(session, profile, &mut *info) },
    )?;
    let actual_profile = text(&info.name);
    let mut apps = Vec::new();
    for index in 0..info.num_apps {
        let mut application = zeroed::<Application>();
        application.version = ver::<Application>(4);
        let mut count = 1;
        // SAFETY: live handles and one exact NVDRS_APPLICATION_V4 output.
        check(
            "EnumApplications",
            unsafe {
                (api.enum_apps)(
                    session,
                    profile,
                    index,
                    &mut count,
                    &mut *application,
                )
            },
        )?;
        apps.push(AppIdentity {
            predefined: application.is_predefined != 0,
            name: text(&application.app_name),
            friendly_name: text(&application.friendly_name),
            launcher: text(&application.launcher),
            file_in_folder: text(&application.file_in_folder),
            flags: application.flags,
            command_line: text(&application.command_line),
        });
    }
    let mut setting = zeroed::<Setting>();
    setting.version = ver::<Setting>(1);
    // SAFETY: live handles and the exact NVDRS_SETTING_V1 output layout.
    let setting_status = unsafe {
        (api.get_setting)(session, profile, SHADER_HEAP_VA, &mut *setting)
    };
    let has_local_heap = found("GetSetting", setting_status)?
        && setting.kind == 0
        && setting.location == CURRENT_PROFILE_LOCATION
        && setting.is_current_predefined == 0
        // SAFETY: the checks above establish a local DWORD value.
        && matches!(unsafe { setting.current.u32 }, 0x4000_0000 | 0x8000_0000);
    if actual_profile == expected_profile
        && owned(
            info.is_predefined != 0,
            &apps,
            info.num_settings,
            has_local_heap,
            exe,
        )
    {
        // SAFETY: has_local_heap means the DWORD current union is valid.
        return Ok(unsafe { setting.current.u32 });
    }
    Err(format!(
        "NVIDIA profile {actual_profile:?} does not have Darner's exact managed shape; \
         it is left unchanged ({} applications, {} settings)",
        apps.len(),
        info.num_settings
    ))
}

fn status(exe: &str) -> Result<Option<HeapStatus>, String> {
    let api = api()?;
    status_with(&api, exe)
}

fn status_with(api: &Api, exe: &str) -> Result<Option<HeapStatus>, String> {
    let session = Session::open(api)?;
    let name = wide(exe)?;
    let mut profile = std::ptr::null_mut();
    let mut application = zeroed::<Application>();
    application.version = ver::<Application>(4);
    // SAFETY: the session is live and every output uses the exact vendor layout.
    let app_status = unsafe {
        (api.find_app)(
            session.h,
            name.as_ptr(),
            &mut profile,
            &mut *application,
        )
    };
    if found("FindApplicationByName", app_status)? {
        return read_profile_setting(&session, profile, ProfileSource::Application);
    }

    // No application profile: check the currently selected global profile, then
    // the base profile. Reading a profile directly reports location 0 relative to
    // that profile, so the queried source is retained separately.
    // SAFETY: a live session and valid output pointer.
    check(
        "GetCurrentGlobalProfile",
        unsafe { (api.global_profile)(session.h, &mut profile) },
    )?;
    if let Some(setting) = read_profile_setting(&session, profile, ProfileSource::Global)? {
        return Ok(Some(setting));
    }
    // SAFETY: a live session and valid output pointer.
    check(
        "GetBaseProfile",
        unsafe { (api.base_profile)(session.h, &mut profile) },
    )?;
    read_profile_setting(&session, profile, ProfileSource::Base)
}

fn read_profile_setting(
    session: &Session<'_>,
    profile: Handle,
    source: ProfileSource,
) -> Result<Option<HeapStatus>, String> {
    let mut setting = zeroed::<Setting>();
    setting.version = ver::<Setting>(1);
    // SAFETY: live handles and the exact NVDRS_SETTING_V1 output layout.
    let setting_status = unsafe {
        (session.api.get_setting)(session.h, profile, SHADER_HEAP_VA, &mut *setting)
    };
    if !found("GetSetting", setting_status)? {
        return Ok(None);
    }
    if setting.kind != 0 {
        return Err(format!("the NVIDIA shader-heap setting has unexpected type {}", setting.kind));
    }
    let mut profile_info = zeroed::<Profile>();
    profile_info.version = ver::<Profile>(1);
    // SAFETY: live handles and the exact NVDRS_PROFILE_V1 output layout.
    check(
        "GetProfileInfo",
        unsafe { (session.api.profile_info)(session.h, profile, &mut *profile_info) },
    )?;
    // SAFETY: GetSetting succeeded, so the DWORD current union is valid.
    Ok(Some(HeapStatus {
        bytes: unsafe { setting.current.u32 },
        location: setting.location,
        profile_name: text(&profile_info.name),
        source,
    }))
}

fn verify_effective(api: &Api, exe: &str, profile_name: &str, bytes: u32) -> Result<(), String> {
    let observed = status_with(api, exe)?.ok_or_else(|| "no effective shader-heap value was found".to_owned())?;
    if observed.source == ProfileSource::Application
        && observed.profile_name == profile_name
        && observed.location == CURRENT_PROFILE_LOCATION
        && observed.bytes == bytes
    {
        return Ok(());
    }
    Err(format!(
        "expected {bytes:#x} from Darner profile {profile_name:?}, but selected {:?} at {} with {:#x}",
        observed.profile_name,
        status_source(&observed),
        observed.bytes
    ))
}

fn find_application_profile(session: &Session<'_>, exe: &str) -> Result<Option<Handle>, String> {
    let name = wide(exe)?;
    let mut profile = std::ptr::null_mut();
    let mut application = zeroed::<Application>();
    application.version = ver::<Application>(4);
    // SAFETY: live session and exact V4 output layout.
    let status = unsafe {
        (session.api.find_app)(
            session.h,
            name.as_ptr(),
            &mut profile,
            &mut *application,
        )
    };
    found("FindApplicationByName", status).map(|present| present.then_some(profile))
}

/// Creates Darner's strict path-specific profile, sets one heap value, saves,
/// and verifies the exact effective value through a fresh DRS session.
/// Returns false when the requested value was already stored.
fn install(profile_name: &str, exe: &str, bytes: u32) -> Result<bool, String> {
    if !matches!(bytes, 0x4000_0000 | 0x8000_0000) {
        return Err("only the measured 1 GiB and 2 GiB shader heaps are supported".into());
    }
    let api = api()?;
    let session = Session::open(&api)?;
    let profile_name_wide = wide(profile_name)?;
    let (mut profile, existed) = if let Some(selected) = find_application_profile(&session, exe)? {
        // check_owned below refuses a foreign or predefined selected profile.
        (selected, true)
    } else {
        let mut existing = std::ptr::null_mut();
        // SAFETY: live session and fixed UTF-16 profile name.
        let profile_status = unsafe {
            (api.find_profile)(session.h, profile_name_wide.as_ptr(), &mut existing)
        };
        if found("FindProfileByName", profile_status)? {
            return Err(format!(
                "NVIDIA profile {profile_name:?} exists but is not selected for this executable; it is left unchanged"
            ));
        }
        let mut info = zeroed::<Profile>();
        info.version = ver::<Profile>(1);
        info.name = profile_name_wide;
        let mut created = std::ptr::null_mut();
        // SAFETY: exact profile layout and valid output pointer.
        check(
            "CreateProfile",
            unsafe { (api.create_profile)(session.h, &mut *info, &mut created) },
        )?;
        let mut application = zeroed::<Application>();
        application.version = ver::<Application>(4);
        application.app_name = wide(exe)?;
        application.friendly_name = wide("Darner")?;
        // SAFETY: exact application layout and live profile handle.
        check(
            "CreateApplication",
            unsafe { (api.create_app)(session.h, created, &mut *application) },
        )?;
        (created, false)
    };

    if existed {
        let current = check_owned(&api, session.h, profile, profile_name, exe)?;
        if current == bytes {
            verify_effective(&api, exe, profile_name, bytes)?;
            return Ok(false);
        }
    } else {
        profile = find_application_profile(&session, exe)?.ok_or_else(|| {
            "the new NVIDIA application was not selected inside the DRS session".to_owned()
        })?;
        let actual = profile_name_of(&api, session.h, profile)?;
        if actual != profile_name {
            return Err(format!(
                "the new NVIDIA application selected foreign profile {actual:?}; no settings were saved"
            ));
        }
    }

    let mut setting = zeroed::<Setting>();
    setting.version = ver::<Setting>(1);
    setting.id = SHADER_HEAP_VA;
    setting.kind = 0; // NVDRS_DWORD_TYPE
    setting.current.u32 = bytes;
    // SAFETY: exact setting layout and live profile handle.
    check(
        "SetSetting",
        unsafe { (api.set_setting)(session.h, profile, &mut *setting) },
    )?;
    // Validate the new V4 application and exact value in the uncommitted session.
    let staged = check_owned(&api, session.h, profile, profile_name, exe)?;
    if staged != bytes {
        return Err(format!(
            "NVIDIA staged shader heap {staged:#x} instead of {bytes:#x}; nothing was saved"
        ));
    }
    // SAFETY: the loaded session contains only Darner's validated change.
    check("SaveSettings", unsafe { (api.save)(session.h) })?;
    drop(session);

    verify_effective(&api, exe, profile_name, bytes).map_err(|error| {
        format!(
            "the NVIDIA profile was saved, but its verification failed: {error}; \
             inspect or remove {profile_name:?} before retrying"
        )
    })?;
    Ok(true)
}

/// Deletes Darner's strictly validated profile and verifies that its local
/// override no longer supplies the effective value.
fn remove(profile_name: &str, exe: &str) -> Result<bool, String> {
    let api = api()?;
    let session = Session::open(&api)?;
    let profile_name_wide = wide(profile_name)?;
    let mut profile = std::ptr::null_mut();
    // SAFETY: live session and fixed UTF-16 profile name.
    let profile_status = unsafe {
        (api.find_profile)(session.h, profile_name_wide.as_ptr(), &mut profile)
    };
    if !found("FindProfileByName", profile_status)? {
        return Ok(false);
    }
    check_owned(&api, session.h, profile, profile_name, exe)?;
    // SAFETY: the strict ownership check passed for this exact profile.
    check("DeleteProfile", unsafe { (api.delete_profile)(session.h, profile) })?;
    // SAFETY: the loaded session contains only Darner's validated deletion.
    check("SaveSettings", unsafe { (api.save)(session.h) })?;
    drop(session);

    let verification = Session::open(&api)?;
    let mut found_profile = std::ptr::null_mut();
    // SAFETY: live session and fixed UTF-16 profile name.
    let status = unsafe {
        (api.find_profile)(
            verification.h,
            profile_name_wide.as_ptr(),
            &mut found_profile,
        )
    };
    if found("FindProfileByName", status)? {
        return Err(format!(
            "NVIDIA retained profile {profile_name:?} after SaveSettings"
        ));
    }
    Ok(true)
}

fn managed_profile_name(exe: &str) -> String {
    let normalized = exe.to_lowercase();
    let digest = blake3::hash(normalized.as_bytes()).to_hex();
    format!("{PROFILE} {}", &digest.as_str()[..12])
}

fn location_name(location: u32) -> &'static str {
    match location {
        CURRENT_PROFILE_LOCATION => "the application profile",
        1 => "the global profile",
        2 => "the base profile",
        3 => "the default profile",
        _ => "an unknown profile location",
    }
}

fn status_source(status: &HeapStatus) -> &'static str {
    match status.source {
        ProfileSource::Application => location_name(status.location),
        ProfileSource::Global if status.location == CURRENT_PROFILE_LOCATION => "the current global profile",
        ProfileSource::Base if status.location == CURRENT_PROFILE_LOCATION => "the base profile",
        ProfileSource::Global | ProfileSource::Base => location_name(status.location),
    }
}

fn text(value: &Wide) -> String {
    let length = value.iter().position(|&c| c == 0).unwrap_or(UNICODE_LEN);
    String::from_utf16_lossy(&value[..length])
}

fn without_verbatim_prefix(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    match text.strip_prefix(r"\\?\UNC\") {
        Some(rest) => PathBuf::from(format!(r"\\{rest}")),
        None => PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(text)),
    }
}

/// darner nvidia-shader-heap status|install|remove.
pub fn run(action: Action) -> anyhow::Result<()> {
    let _lock = match action {
        Action::Status => None,
        Action::Install { .. } | Action::Remove => {
            Some(ProfileLock::acquire().map_err(anyhow::Error::msg)?)
        }
    };
    let executable = std::env::current_exe()
        .map_err(|error| anyhow::anyhow!("finding this executable: {error}"))?
        .canonicalize()
        .map_err(|error| anyhow::anyhow!("resolving this executable: {error}"))?;
    let executable = without_verbatim_prefix(&executable);
    let exe = executable
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("this executable's path is not valid Unicode"))?
        .to_owned();
    let profile_name = managed_profile_name(&exe);

    let (changed, observed) = match action {
        Action::Status => (None, status(&exe).map_err(anyhow::Error::msg)?),
        Action::Install { size } => {
            println!(
                "Close NVIDIA Control Panel and profile editors while this command saves its one setting."
            );
            let changed = install(&profile_name, &exe, size.bytes()).map_err(anyhow::Error::msg)?;
            (
                Some(changed),
                Some(HeapStatus {
                    bytes: size.bytes(),
                    location: CURRENT_PROFILE_LOCATION,
                    profile_name: profile_name.clone(),
                    source: ProfileSource::Application,
                }),
            )
        }
        Action::Remove => {
            println!(
                "Close NVIDIA Control Panel and profile editors while this command removes its profile."
            );
            let changed = remove(&profile_name, &exe).map_err(anyhow::Error::msg)?;
            let observed = status(&exe).map_err(|error| {
                anyhow::anyhow!(
                    "the profile operation completed (changed={changed}), but final status failed: {error}"
                )
            })?;
            (Some(changed), observed)
        }
    };

    match observed {
        Some(heap) => println!(
            "{}: NVIDIA shader heap {} MiB from {}",
            executable.display(),
            heap.bytes >> 20,
            status_source(&heap)
        ),
        None => println!(
            "{}: NVAPI exposes no shader-heap override (the measured D3D12 driver default is 512 MiB)",
            executable.display()
        ),
    }
    match (action, changed) {
        (Action::Install { .. }, Some(true)) => {
            println!("Profile {profile_name:?} saved. Newly started Darner processes use it.");
        }
        (Action::Install { .. }, Some(false)) => {
            println!("Profile {profile_name:?} already held that value; nothing was saved.");
        }
        (Action::Remove, Some(true)) => {
            println!("Profile {profile_name:?} removed. Newly started Darner processes use the restored value.");
        }
        (Action::Remove, Some(false)) => println!("No Darner-owned NVIDIA profile to remove."),
        (Action::Status, None) => {}
        _ => unreachable!(),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn struct_sizes_match_nvapi() {
        assert_eq!(std::mem::size_of::<Profile>(), 4 + 4096 + 16);
        assert_eq!(std::mem::size_of::<Application>(), 12 + 5 * 4096);
        assert_eq!(std::mem::size_of::<Setting>(), 4 + 4096 + 20 + 2 * 4100);
        assert_eq!(ver::<Profile>(1), 0x0001_1014);
        assert_eq!(ver::<Application>(4), 0x0004_500c);
        assert_eq!(ver::<Setting>(1), 0x0001_3020);
    }

    #[test]
    fn only_not_found_reads_as_absent() {
        assert_eq!(found("x", OK), Ok(true));
        assert_eq!(found("x", PROFILE_NOT_FOUND), Ok(false));
        assert_eq!(found("x", EXECUTABLE_NOT_FOUND), Ok(false));
        assert_eq!(found("x", SETTING_NOT_FOUND), Ok(false));
        assert!(found("x", -1).is_err()); // NVAPI_ERROR
        assert!(found("x", -182).is_err()); // NVAPI_EXECUTABLE_PATH_IS_AMBIGUOUS
    }

    #[test]
    fn only_the_exact_path_specific_profile_is_owned() {
        let exe = r"C:\Games\Darner\darner.exe";
        let app = |name: &str| AppIdentity {
            predefined: false,
            name: name.into(),
            friendly_name: "Darner".into(),
            launcher: String::new(),
            file_in_folder: String::new(),
            flags: 0,
            command_line: String::new(),
        };
        assert!(owned(false, &[app(exe)], 1, true, exe));
        assert!(owned(false, &[app(&exe.to_uppercase())], 1, true, exe));
        assert!(owned(false, &[app("c:/games/darner/darner.exe")], 1, true, exe));
        assert!(!owned(false, &[], 0, false, exe));
        assert!(!owned(false, &[app(exe), app(exe)], 1, true, exe));
        assert!(!owned(false, &[app(r"C:\Other\darner.exe")], 1, true, exe));
        assert!(!owned(false, &[app("darner.exe")], 1, true, exe));
        assert!(!owned(false, &[app(exe)], 2, true, exe));
        assert!(!owned(false, &[app(exe)], 1, false, exe));
        assert!(!owned(true, &[app(exe)], 1, true, exe));
        let mut modified = app(exe);
        modified.command_line = "--different".into();
        assert!(!owned(false, &[modified], 1, true, exe));
    }

    #[test]
    fn profile_name_and_supported_sizes_are_bounded() {
        let one = managed_profile_name(r"C:\one\darner.exe");
        assert_eq!(one, managed_profile_name(r"c:\ONE\DARNER.EXE"));
        assert_ne!(one, managed_profile_name(r"C:\two\darner.exe"));
        assert!(one.starts_with(PROFILE));
        assert_eq!(HeapSize::OneGib.bytes(), 1 << 30);
        assert_eq!(HeapSize::TwoGib.bytes(), 2 << 30);
        assert!(wide(&"x".repeat(UNICODE_LEN)).is_err());
        assert_eq!(without_verbatim_prefix(Path::new(r"\\?\C:\Darner\darner.exe")), Path::new(r"C:\Darner\darner.exe"));
        assert_eq!(
            without_verbatim_prefix(Path::new(r"\\?\UNC\server\share\darner.exe")),
            Path::new(r"\\server\share\darner.exe")
        );
    }
}

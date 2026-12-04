//! The NGX driver records feature 18 on Darner's device before the normal
//! scene and HUD composite.
//! The colour and neutral guides match the bridge's finished-image inputs.
//! The constant guides can each be one texel. At 2560x1440, driver 616.64
//! produced byte-identical output with those and with full-sized guides.

use std::ffi::{CStr, OsString, c_void};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::ptr::{NonNull, null, null_mut};
use std::sync::{Arc, OnceLock};

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{Interface, PCSTR, PCWSTR, w};
use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};

use crate::host::{Host, HostList, transition};

mod queued;
pub(crate) use queued::{Queued, SLOT_COUNT};

const FEATURE: u32 = 18;
const SDK_VERSION: u32 = 0x15;
const GUIDE_SIZE: [u32; 2] = [1, 1];
const COLOUR: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
const COMMON: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COMMON;
const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
const UAV: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
const COPY_SRC: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_SOURCE;
const COPY_DST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_DEST;

#[repr(C)]
struct FeatureInfo {
    paths: *const *const u16,
    count: u32,
    internal: *const c_void,
    log: Option<unsafe extern "C" fn(*const i8, u32, u32)>,
    log_level: u32,
    disable_other_sinks: bool,
}

// The Set overloads in NVIDIA's nvsdk_ngx_params.h, in MSVC vtable order.
#[repr(C)]
struct Setters {
    _void: *const c_void,
    texture: unsafe extern "C" fn(Params, *const i8, *mut c_void),
    _d3d11: *const c_void,
    _int: *const c_void,
    uint: unsafe extern "C" fn(Params, *const i8, u32),
    _double: *const c_void,
    float: unsafe extern "C" fn(Params, *const i8, f32),
}

type Params = NonNull<*const Setters>;
type Init = unsafe extern "C" fn(
    *const i8, u32, *const i8, *const u16, *mut c_void, u32, *const FeatureInfo,
) -> u32;
type Capability = unsafe extern "C" fn(*mut Option<Params>) -> u32;
type Destroy = unsafe extern "C" fn(Params) -> u32;
type Create = unsafe extern "C" fn(*mut c_void, u32, Params, *mut *mut c_void) -> u32;
type Evaluate = unsafe extern "C" fn(*mut c_void, *mut c_void, Params, *const c_void) -> u32;
type Release = unsafe extern "C" fn(*mut c_void) -> u32;

struct Api {
    init: Init,
    capability: Capability,
    destroy: Destroy,
    create: Create,
    evaluate: Evaluate,
    release: Release,
}

pub(crate) fn enabled() -> bool {
    crate::toggled!("DARNER_NR_GPU")
}

pub(crate) fn queued() -> bool {
    enabled() && crate::toggled!("DARNER_NR_GPU_ASYNC")
}

fn runtime() -> Result<&'static Path, String> {
    static RUNTIME: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        let [_, runtime] = darner_core::dlss5::find(&darner_core::dlss5::overrides())
            .ok_or("run `darner get-dlss5` first")?;
        if !runtime.file_name().is_some_and(|name| name.eq_ignore_ascii_case("nvngx_dlssnr.dll")) {
            return Err("NGX looks for the runtime by its name `nvngx_dlssnr.dll`".into());
        }
        crate::streamline::verify_signature(&runtime)?;
        Ok(runtime)
    }).as_deref().map_err(Clone::clone)
}

/// NGX takes the model search paths from its first initialisation, which
/// can be Streamline's. Both paths use the verified model's directory.
pub(crate) fn runtime_dir() -> Option<&'static Path> {
    runtime().ok()?.parent()
}

fn driver_path() -> Option<PathBuf> {
    let mut value = [0u16; 1024];
    let mut bytes = std::mem::size_of_val(&value) as u32;
    // SAFETY: the registry names and output buffer live through this query.
    let status = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, w!("SOFTWARE\\NVIDIA Corporation\\Global\\NGXCore").as_ptr(),
            w!("FullPath").as_ptr(), RRF_RT_REG_SZ, null_mut(), value.as_mut_ptr().cast(), &mut bytes)
    };
    if status != 0 {
        return None;
    }
    let end = value.iter().position(|&ch| ch == 0)?;
    let path = PathBuf::from(OsString::from_wide(&value[..end]));
    path.is_absolute().then(|| path.join("_nvngx.dll"))
}

fn export<T: Copy>(module: HMODULE, symbol: &CStr) -> Result<T, String> {
    // SAFETY: the caller supplies the published C signature for each named
    // export. The driver core stays loaded for the process lifetime.
    unsafe {
        let entry = GetProcAddress(module, PCSTR(symbol.as_ptr().cast()))
            .ok_or_else(|| format!("missing NGX export {}", symbol.to_string_lossy()))?;
        Ok(std::mem::transmute_copy(&entry))
    }
}

fn accepted(operation: &str, result: u32) -> Result<(), String> {
    if result == 1 { Ok(()) } else { Err(format!("{operation}: NGX returned {result:#010x}")) }
}

impl Api {
    fn get(host: &Host) -> Result<&'static Self, String> {
        static API: OnceLock<Result<Api, String>> = OnceLock::new();
        API.get_or_init(|| Self::load(host)).as_ref().map_err(Clone::clone)
    }

    fn load(host: &Host) -> Result<Self, String> {
        let driver = driver_path().ok_or("the installed NVIDIA NGX core was not found")?;
        let model_dir = runtime()?.parent().ok_or("the neural runtime has no parent directory")?;
        let app_dir = darner_core::config::home_override();
        let utf16 = |path: &Path| path.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
        let driver = utf16(&driver);
        let model_dir = utf16(model_dir);
        let app_dir = app_dir.as_deref().map_or_else(|| model_dir.clone(), utf16);
        let paths = [model_dir.as_ptr()];
        let info = FeatureInfo {
            paths: paths.as_ptr(), count: 1, internal: null(),
            log: None, log_level: 0, disable_other_sinks: false,
        };
        // SAFETY: a terminated absolute path from the driver registration.
        let module = unsafe {
            LoadLibraryExW(PCWSTR(driver.as_ptr()), None, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32)
        }.map_err(|error| error.to_string())?;
        let api = Self {
            init: export(module, c"NVSDK_NGX_D3D12_Init_ProjectID")?,
            capability: export(module, c"NVSDK_NGX_D3D12_GetCapabilityParameters")?,
            destroy: export(module, c"NVSDK_NGX_D3D12_DestroyParameters")?,
            create: export(module, c"NVSDK_NGX_D3D12_CreateFeature")?,
            evaluate: export(module, c"NVSDK_NGX_D3D12_EvaluateFeature")?,
            release: export(module, c"NVSDK_NGX_D3D12_ReleaseFeature")?,
        };
        // SAFETY: the NGX init arguments and the host device are live.
        let result = unsafe {
            (api.init)(crate::streamline::PROJECT_ID.as_ptr(), 0, crate::streamline::ENGINE_VERSION.as_ptr(),
                app_dir.as_ptr(), host.device.as_raw(), SDK_VERSION, &info)
        };
        accepted("initialising the driver", result)?;
        Ok(api)
    }
}

struct Model {
    api: &'static Api,
    params: Params,
    handle: *mut c_void,
    size: [u32; 2],
    copied_input: Option<ID3D12Resource>,
    output: ID3D12Resource,
    guides: [ID3D12Resource; 2],
    guide_heaps: [ID3D12DescriptorHeap; 2],
}

// SAFETY: the presenter serialises all use of Params and the feature handle.
// The present lists retain shared ownership solely to defer destruction.
unsafe impl Send for Model {}
unsafe impl Sync for Model {}

impl Drop for Model {
    fn drop(&mut self) {
        // SAFETY: the owning lists have finished and released their references.
        unsafe {
            if !self.handle.is_null() {
                (self.api.release)(self.handle);
            }
            (self.api.destroy)(self.params);
        }
    }
}

impl Model {
    fn uint(&self, key: &CStr, value: u32) {
        // SAFETY: the MSVC NGX parameter object has this Set overload.
        unsafe { ((**self.params.as_ptr()).uint)(self.params, key.as_ptr(), value) }
    }

    fn float(&self, key: &CStr, value: f32) {
        // SAFETY: as for `uint`, with the float overload.
        unsafe { ((**self.params.as_ptr()).float)(self.params, key.as_ptr(), value) }
    }

    fn tex(&self, key: &CStr, value: &ID3D12Resource) {
        // SAFETY: as for `uint`, with the ID3D12Resource overload.
        unsafe { ((**self.params.as_ptr()).texture)(self.params, key.as_ptr(), value.as_raw()) }
    }

    fn tune(&self, (style, intensity, tone, structure, skin): super::Tuning) {
        self.uint(c"DLSSNR.Style", style as u32);
        self.float(c"DLSSNR.Intensity", intensity);
        self.float(c"DLSSNR.LocalToneStrength", tone);
        self.float(c"DLSSNR.LocalStructureStrength", structure);
        self.float(c"DLSSNR.SkinStructureStrength", skin);
    }

    fn create(
        host: &Host,
        list: &ID3D12GraphicsCommandList,
        size: [u32; 2],
        copy_source: bool,
        kept: &mut Option<Arc<Self>>,
    ) -> Result<Arc<Self>, String> {
        let _window = crate::title_window::hold();
        let api = Api::get(host)?;
        let create_tex = |size, format, flags, state| make_texture(&host.device, size, format, flags, state);
        let copied_input = copy_source.then(|| create_tex(size, COLOUR, D3D12_RESOURCE_FLAG_NONE, COMMON)).transpose()?;
        let output = create_tex(size, COLOUR, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, COMMON)?;
        let guides = [
            create_tex(GUIDE_SIZE, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, UAV)?,
            create_tex(GUIDE_SIZE, DXGI_FORMAT_R32G32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, UAV)?,
        ];
        let guide_heaps = guide_heaps(&host.device)?;
        let mut params = None;
        // SAFETY: the driver has been initialised and `params` can hold its result.
        let allocated = unsafe { (api.capability)(&mut params) };
        accepted("allocating neural parameters", allocated)?;
        let params = params.ok_or("NGX did not return neural parameters")?;
        let mut model = Self { api, params, handle: null_mut(), size, copied_input, output, guides, guide_heaps };
        for (key, value) in [
            (c"DLSSNR.Enabled", 1), (c"DLSSNR.Width", size[0]), (c"DLSSNR.Height", size[1]),
            (c"DLSSNR.Hint.Render.Preset", 1), (c"CreationNodeMask", 1), (c"VisibilityNodeMask", 1),
            (c"DLSSNR.UseAutoMask", 1), (c"DLSSNR.UICorrection", 0), (c"DLSSNR.DepthInverted", 0),
        ] {
            model.uint(key, value);
        }
        model.tune(super::tuning());
        // SAFETY: the presenter owns an open direct or compute list for this device.
        let result = unsafe { (api.create)(list.as_raw(), FEATURE, params, &mut model.handle) };
        let model = Arc::new(model);
        *kept = Some(model.clone());
        accepted("creating the neural feature", result)?;
        if model.handle.is_null() {
            return Err("NGX did not return the neural feature".into());
        }
        prime_guides(&host.device, list, &model.guides, &model.guide_heaps);
        for (width, height, extent) in [
            (c"DLSSNR.ColorSubrectWidth", c"DLSSNR.ColorSubrectHeight", size),
            (c"DLSSNR.OutputSubrectWidth", c"DLSSNR.OutputSubrectHeight", size),
            (c"DLSSNR.DepthSubrectWidth", c"DLSSNR.DepthSubrectHeight", GUIDE_SIZE),
            (c"DLSSNR.MVecSubrectWidth", c"DLSSNR.MVecSubrectHeight", GUIDE_SIZE),
        ] {
            model.uint(width, extent[0]);
            model.uint(height, extent[1]);
        }
        model.float(c"DLSSNR.MVecScaleX", 1.0);
        model.float(c"DLSSNR.MVecScaleY", 1.0);
        model.tex(c"DLSSNR.Depth", &model.guides[0]);
        model.tex(c"DLSSNR.MVec", &model.guides[1]);
        model.tex(c"DLSSNR.Output", &model.output);
        Ok(model)
    }

    fn evaluate(&self, list: &ID3D12GraphicsCommandList, scene: &Scene<'_>, reset: bool) -> Result<(), String> {
        let colour = self.copied_input.as_ref().unwrap_or(scene.texture);
        self.tex(c"DLSSNR.Color", colour);
        self.uint(c"DLSSNR.Reset", u32::from(reset));
        // SAFETY: the caller keeps the scene and this model alive until the
        // list has run. All our textures leave in the state they start in.
        let result = unsafe {
            if let Some(input) = &self.copied_input {
                move_to(list, scene.texture, scene.state, COPY_SRC);
                move_to(list, input, COMMON, COPY_DST);
                list.CopyTextureRegion(&super::sub(input), 0, 0, 0, &super::sub(scene.texture), None);
                move_to(list, input, COPY_DST, READ);
                move_to(list, scene.texture, COPY_SRC, scene.state);
            } else {
                move_to(list, colour, scene.state, READ);
            }
            move_to(list, &self.output, COMMON, UAV);
            let result = (self.api.evaluate)(list.as_raw(), self.handle, self.params, null());
            move_to(list, &self.output, UAV, COMMON);
            move_to(list, colour, READ, if self.copied_input.is_some() { COMMON } else { scene.state });
            result
        };
        accepted("evaluating the neural feature", result)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Scene<'a> {
    pub(crate) texture: &'a ID3D12Resource,
    pub(crate) desc: &'a D3D12_RESOURCE_DESC,
    pub(crate) state: D3D12_RESOURCE_STATES,
    pub(crate) format: DXGI_FORMAT,
    pub(crate) gameplay: bool,
}

impl Scene<'_> {
    pub(crate) fn supported(&self) -> bool {
        super::channel_order(self.desc, self.format) == Some(0)
    }
}

#[derive(Default)]
pub(crate) struct Pass {
    model: Option<Arc<Model>>,
    failed: bool,
    primed: bool,
    tuning: Option<super::Tuning>,
}

impl Pass {
    pub(crate) fn available(&self) -> bool {
        !self.failed
    }

    pub(crate) fn interrupt(&mut self) {
        self.primed = false;
    }

    pub(crate) fn discard_recording(&mut self) {
        if self.model.take().is_some() {
            self.failed = true;
            self.primed = false;
        }
    }

    fn disable(&mut self) {
        self.discard_recording();
        self.failed = true;
    }

    pub(crate) fn record(&mut self, host: &Host, list: &HostList, scene: Scene<'_>) -> Option<ID3D12Resource> {
        let mut kept = None;
        let output = self.record_on(host, &list.list, scene, &mut kept);
        if let Some(model) = kept {
            list.hold(Box::new(model));
        }
        output
    }

    fn record_on(
        &mut self,
        host: &Host,
        list: &ID3D12GraphicsCommandList,
        scene: Scene<'_>,
        kept: &mut Option<Arc<Model>>,
    ) -> Option<ID3D12Resource> {
        if self.failed || !scene.gameplay || !super::asked() {
            self.primed = false;
            return None;
        }
        if !scene.supported() {
            self.primed = false;
            return None;
        }
        let size = [u32::try_from(scene.desc.Width).ok()?, scene.desc.Height];
        let copy_source = scene.desc.Format != COLOUR || scene.desc.MipLevels != 1
            || (scene.desc.Flags & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE) != D3D12_RESOURCE_FLAG_NONE;
        let result = if let Some(model) = self.model.as_ref()
            .filter(|model| model.size == size && model.copied_input.is_some() == copy_source)
        {
            let tuning = super::tuning();
            if self.tuning != Some(tuning) {
                model.tune(tuning);
                self.tuning = Some(tuning);
            }
            *kept = Some(model.clone());
            model.evaluate(list, &scene, !self.primed).map(|()| {
                if std::mem::replace(&mut self.primed, true) {
                    Some(model.output.clone())
                } else {
                    None
                }
            })
        } else {
            Model::create(host, list, size, copy_source, kept).map_err(|error| {
                format!("{error} at {}x{} (source format {})", size[0], size[1], scene.desc.Format.0)
            }).map(|model| {
                self.model = Some(model);
                self.primed = false;
                self.tuning = None;
                // SAFETY: an ordinary query on the list used for creation.
                let compute = unsafe { list.GetType() } == D3D12_COMMAND_LIST_TYPE_COMPUTE;
                tracing::info!(width = size[0], height = size[1], copy_source, compute, "neural rendering: GPU model created");
                None
            })
        };
        match result {
            Ok(texture) => texture,
            Err(error) => {
                self.failed = true;
                self.model = None;
                tracing::warn!(%error, "neural rendering: GPU pass stopped; showing the title frame");
                None
            }
        }
    }
}

fn make_texture(device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES) -> Result<ID3D12Resource, String>
{
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: u64::from(size[0]), Height: size[1],
        DepthOrArraySize: 1, MipLevels: 1, Format: format, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN, Flags: flags, ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT, CreationNodeMask: 1, VisibleNodeMask: 1, ..Default::default()
    };
    let mut made = None;
    // SAFETY: plain allocation with live descriptors and result storage.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made) }
        .map_err(|error| error.to_string())?;
    made.ok_or_else(|| "no neural texture was allocated".into())
}

fn guide_heaps(device: &ID3D12Device) -> Result<[ID3D12DescriptorHeap; 2], String> {
    let cpu = D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 2, ..Default::default() };
    let gpu = D3D12_DESCRIPTOR_HEAP_DESC { Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, ..cpu };
    // SAFETY: plain object creation with live descriptions.
    unsafe {
        let visible: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&gpu).map_err(|error| error.to_string())?;
        let hidden: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&cpu).map_err(|error| error.to_string())?;
        Ok([visible, hidden])
    }
}

fn prime_guides(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    guides: &[ID3D12Resource; 2],
    [visible, hidden]: &[ID3D12DescriptorHeap; 2],
) {
    // SAFETY: the list keeps the model owning both heaps and textures.
    unsafe {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let step = device.GetDescriptorHandleIncrementSize(kind);
        list.SetDescriptorHeaps(&[Some(visible.clone())]);
        for (i, texture) in guides.iter().enumerate() {
            let cpu_handle = D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: hidden.GetCPUDescriptorHandleForHeapStart().ptr + i * step as usize,
            };
            let visible_cpu = D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: visible.GetCPUDescriptorHandleForHeapStart().ptr + i * step as usize,
            };
            let gpu_handle = D3D12_GPU_DESCRIPTOR_HANDLE {
                ptr: visible.GetGPUDescriptorHandleForHeapStart().ptr + i as u64 * u64::from(step),
            };
            device.CreateUnorderedAccessView(texture, None, None, cpu_handle);
            device.CopyDescriptorsSimple(1, visible_cpu, cpu_handle, kind);
            let value = if i == 0 { [1.0, 0.0, 0.0, 0.0] } else { [0.0; 4] };
            list.ClearUnorderedAccessViewFloat(gpu_handle, cpu_handle, texture, &value, &[]);
            move_to(list, texture, UAV, READ);
        }
    }
}

unsafe fn move_to(list: &ID3D12GraphicsCommandList, texture: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES)
{
    if before != after {
        // SAFETY: the caller owns the open list and knows the texture's state.
        unsafe { list.ResourceBarrier(&[transition(texture, before, after)]) }
    }
}

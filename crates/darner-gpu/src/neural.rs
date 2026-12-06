//! The local DLSS 5 model, recorded on the presentation queue before it
//! interpolates the scene. The title's HUD is composited separately.

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;
use windows_sys::Win32::Security::WinTrust::*;

use crate::dlss::{self, Map, Ngx};
use crate::host::{Host, transition};

const FEATURE: i32 = 18;
const COLOUR: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM;
const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
const UAV: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
const COPY_SRC: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_SOURCE;
const COPY_DST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_DEST;

#[derive(Clone, Copy, Debug, PartialEq)]
struct Tuning {
    strength: u32,
    style: u32,
    intensity: f32,
    tone: f32,
    structure: f32,
    skin: f32,
}

impl Tuning {
    fn set(&mut self, var: &str, value: &str) {
        let value = value.trim();
        let number = |default: f32, min| {
            value.parse::<f32>().ok().filter(|value| value.is_finite()).unwrap_or(default).clamp(min, 1.0)
        };
        match var {
            "DARNER_NR" => {
                self.strength = value.parse::<u32>().unwrap_or_else(|_| u32::from(value.eq_ignore_ascii_case("on"))).min(6);
            }
            "DARNER_NR_STYLE" => self.style = value.parse::<u32>().unwrap_or(0).min(3),
            "DARNER_NR_INTENSITY" => self.intensity = number(1.0, 0.0),
            "DARNER_NR_TONE" => self.tone = number(0.0, -1.0),
            "DARNER_NR_STRUCTURE" => self.structure = number(1.0, 0.0),
            "DARNER_NR_SKIN" => self.skin = number(0.5, 0.0),
            _ => unreachable!("unknown neural control: {var}"),
        }
    }

    fn write(self, map: &Map) {
        let gain = self.strength.max(1) as f32;
        map.set_u32(c"DLSSNR.Style", self.style);
        map.set_f32(c"DLSSNR.Intensity", self.intensity * gain);
        map.set_f32(c"DLSSNR.LocalToneStrength", self.tone * gain);
        map.set_f32(c"DLSSNR.LocalStructureStrength", self.structure * gain);
        map.set_f32(c"DLSSNR.SkinStructureStrength", (self.skin * gain).min(1.6));
    }
}

const VARIABLES: [&str; 6] = [
    "DARNER_NR", "DARNER_NR_STYLE", "DARNER_NR_INTENSITY", "DARNER_NR_TONE",
    "DARNER_NR_STRUCTURE", "DARNER_NR_SKIN",
];

fn tuning() -> MutexGuard<'static, Tuning> {
    static TUNING: OnceLock<Mutex<Tuning>> = OnceLock::new();
    TUNING.get_or_init(|| {
        let mut options = Tuning { strength: 0, style: 0, intensity: 1.0, tone: 0.0, structure: 1.0, skin: 0.5 };
        for var in VARIABLES {
            if let Ok(value) = std::env::var(var) {
                options.set(var, &value);
            }
        }
        Mutex::new(options)
    }).lock().unwrap_or_else(|error| error.into_inner())
}

/// F1 supplies new options without changing the process environment.
pub fn set_control(var: &str, value: &str) {
    tuning().set(var, value);
}

/// The requested value for this process, in the F1 row's format.
pub fn control(var: &str) -> String {
    let tuning = *tuning();
    match var {
        "DARNER_NR" if tuning.strength == 0 => String::new(),
        "DARNER_NR" => tuning.strength.to_string(),
        "DARNER_NR_STYLE" => tuning.style.to_string(),
        "DARNER_NR_INTENSITY" => tuning.intensity.to_string(),
        "DARNER_NR_TONE" => tuning.tone.to_string(),
        "DARNER_NR_STRUCTURE" => tuning.structure.to_string(),
        "DARNER_NR_SKIN" => tuning.skin.to_string(),
        _ => unreachable!("unknown neural control: {var}"),
    }
}

static RUNTIME_DIR: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Pass the verified model folder to NGX even if the effect starts off.
/// Merely registering a search path does not create or evaluate a feature.
pub(crate) fn runtime_dir() -> Option<&'static Path> {
    RUNTIME_DIR.get_or_init(|| {
        std::env::var_os("DARNER_NR_RUNTIME")?;
        match signed_runtime() {
            Ok(path) => {
                tracing::info!(runtime = %path.display(), "DLSS 5: NVIDIA model verified");
                path.parent().map(Path::to_owned)
            }
            Err(error) => {
                tracing::warn!(%error, "DLSS 5: the model could not be opened");
                None
            }
        }
    }).as_deref()
}

/// Whether this process registered a model path with NGX.
pub fn registered() -> bool {
    dlss::ngx().is_some() && RUNTIME_DIR.get().is_some_and(Option::is_some)
}

fn signed_runtime() -> Result<PathBuf, String> {
    let path = PathBuf::from(std::env::var_os("DARNER_NR_RUNTIME").ok_or("DARNER_NR_RUNTIME is missing")?);
    if !path.is_absolute() || !path.file_name().is_some_and(|name| name.eq_ignore_ascii_case("nvngx_dlssnr.dll")) {
        return Err("DARNER_NR_RUNTIME must name the absolute path of nvngx_dlssnr.dll".into());
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut file = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: wide.as_ptr(),
        hFile: null_mut(),
        pgKnownSubject: null_mut(),
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut file },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL | WTD_REVOCATION_CHECK_NONE,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: the terminated path and filled descriptors outlive verification and close.
    let status = unsafe {
        let status = WinVerifyTrust(null_mut(), &mut action, (&raw mut data).cast());
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(null_mut(), &mut action, (&raw mut data).cast());
        status
    };
    if status != 0 {
        return Err(format!("{} could not be verified ({:#010x})", path.display(), status as u32));
    }
    Ok(path)
}

struct Model {
    ngx: &'static Ngx,
    map: Map,
    handle: *mut std::ffi::c_void,
    size: [u32; 2],
    output: ID3D12Resource,
    guides: [ID3D12Resource; 2],
    guide_heaps: [ID3D12DescriptorHeap; 2],
}

// SAFETY: only the presenting thread holding its mutex records against this
// model. Retiring lists hold shared ownership to defer NGX destruction.
unsafe impl Send for Model {}
unsafe impl Sync for Model {}

impl Drop for Model {
    fn drop(&mut self) {
        let _ngx = dlss::lock();
        // SAFETY: all submitted records that retained the model have finished.
        unsafe {
            if !self.handle.is_null() {
                (self.ngx.release)(self.handle);
            }
            (self.ngx.destroy)(self.map.params);
        }
    }
}

impl Model {
    fn create(
        host: &Host, list: &ID3D12GraphicsCommandList, size: [u32; 2], options: Tuning,
        keep: &mut Option<Arc<Model>>,
    ) -> Result<Arc<Self>, String> {
        let ngx = dlss::ngx().ok_or("DLSS has not initialized NGX")?;
        let output = texture(&host.device, size, COLOUR, COPY_SRC)?;
        let guides = [
            texture(&host.device, [1, 1], DXGI_FORMAT_R32_FLOAT, UAV)?,
            texture(&host.device, [1, 1], DXGI_FORMAT_R32G32_FLOAT, UAV)?,
        ];
        let guide_heaps = guide_heaps(&host.device)?;
        let mut params = null_mut();
        {
            let _ngx = dlss::lock();
            // SAFETY: NGX is initialized and writes the allocated map here.
            let status = unsafe { (ngx.capability)(&mut params) };
            if !dlss::succeeded(status) || params.is_null() {
                if !params.is_null() {
                    // SAFETY: this call allocated the map and no list references it.
                    unsafe { (ngx.destroy)(params) };
                }
                return Err(format!("NGX neural parameters: {status:#010x}"));
            }
        }
        let map = Map { params, layout: ngx.layout };
        let mut model = Self { ngx, map, handle: null_mut(), size, output, guides, guide_heaps };
        let status = {
            let _ngx = dlss::lock();
            for (key, value) in [
                (c"DLSSNR.Enabled", 1), (c"DLSSNR.Width", size[0]), (c"DLSSNR.Height", size[1]),
                (c"DLSSNR.Hint.Render.Preset", 1), (c"CreationNodeMask", 1), (c"VisibilityNodeMask", 1),
                (c"DLSSNR.UseAutoMask", 1), (c"DLSSNR.UICorrection", 0), (c"DLSSNR.DepthInverted", 0),
                (c"DLSSNR.ColorSubrectWidth", size[0]), (c"DLSSNR.ColorSubrectHeight", size[1]),
                (c"DLSSNR.OutputSubrectWidth", size[0]), (c"DLSSNR.OutputSubrectHeight", size[1]),
                (c"DLSSNR.DepthSubrectWidth", 1), (c"DLSSNR.DepthSubrectHeight", 1),
                (c"DLSSNR.MVecSubrectWidth", 1), (c"DLSSNR.MVecSubrectHeight", 1),
            ] {
                map.set_u32(key, value);
            }
            options.write(&map);
            map.set_f32(c"DLSSNR.MVecScaleX", 1.0);
            map.set_f32(c"DLSSNR.MVecScaleY", 1.0);
            map.set_resource(c"DLSSNR.Depth", model.guides[0].as_raw());
            map.set_resource(c"DLSSNR.MVec", model.guides[1].as_raw());
            map.set_resource(c"DLSSNR.Output", model.output.as_raw());
            // SAFETY: the presenting queue owns this open direct list.
            unsafe { (ngx.create)(list.as_raw(), FEATURE, params, &mut model.handle) }
        };
        let model = Arc::new(model);
        *keep = Some(model.clone());
        if !dlss::succeeded(status) || model.handle.is_null() {
            return Err(format!("NGX neural feature creation: {status:#010x}"));
        }
        prime_guides(&host.device, list, &model.guides, &model.guide_heaps);
        tracing::info!(width = size[0], height = size[1], strength = options.strength, "DLSS 5: GPU model created");
        Ok(model)
    }

    /// `scene` is our typed, single-subresource SDR scene copy, in COPY_DST.
    /// Leave it there for the existing frame-generation barriers.
    fn evaluate(
        &self, list: &ID3D12GraphicsCommandList, scene: &ID3D12Resource, reset: bool, options: Option<Tuning>,
    ) -> Result<(), String> {
        let _ngx = dlss::lock();
        if let Some(options) = options {
            options.write(&self.map);
        }
        self.map.set_resource(c"DLSSNR.Color", scene.as_raw());
        self.map.set_u32(c"DLSSNR.Reset", u32::from(reset));
        // SAFETY: one queue owns all these commands; the list retains the
        // model and the scene. The output is used only after a successful evaluation.
        unsafe {
            list.ResourceBarrier(&[
                transition(scene, COPY_DST, READ),
                transition(&self.output, COPY_SRC, UAV),
            ]);
            let status = (self.ngx.evaluate)(list.as_raw(), self.handle, self.map.params, null());
            list.ResourceBarrier(&[
                transition(&self.output, UAV, COPY_SRC),
                transition(scene, READ, COPY_DST),
            ]);
            if !dlss::succeeded(status) {
                return Err(format!("NGX neural evaluation: {status:#010x}"));
            }
            if !reset {
                list.CopyResource(scene, &self.output);
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Pass {
    model: Option<Arc<Model>>,
    disabled: bool,
    primed: bool,
    written: Option<Tuning>,
    shown: Option<Tuning>,
}

impl Pass {
    pub(crate) fn interrupt(&mut self) {
        self.primed = false;
    }

    pub(crate) fn record(
        &mut self, host: &Host, list: &ID3D12GraphicsCommandList, scene: &ID3D12Resource,
        size: [u32; 2], format: DXGI_FORMAT, hold: &mut Option<Box<dyn std::any::Any + Send>>,
    ) -> bool {
        if self.disabled || format != COLOUR || !registered() {
            self.interrupt();
            return false;
        }
        let options = *tuning();
        if options.strength == 0 {
            self.interrupt();
            self.written = None;
            return false;
        }
        let mut keep = None;
        let result = if let Some(model) = self.model.as_ref().filter(|model| model.size == size) {
            keep = Some(model.clone());
            let update = (self.written != Some(options)).then_some(options);
            model.evaluate(list, scene, !self.primed, update).map(|()| {
                self.written = Some(options);
                std::mem::replace(&mut self.primed, true)
            })
        } else {
            Model::create(host, list, size, options, &mut keep).map(|model| {
                self.model = Some(model);
                self.primed = false;
                self.written = Some(options);
                false
            })
        };
        if let Some(model) = keep {
            *hold = Some(Box::new(model));
        }
        match result {
            Ok(applied) => applied,
            Err(error) => {
                self.disabled = true;
                self.model = None;
                tracing::warn!(%error, "DLSS 5: enhancement stopped for this run");
                false
            }
        }
    }

    /// Reports a new set of controls only after the scene copy was submitted.
    pub(crate) fn submitted(&mut self, enhanced: bool) {
        if enhanced && self.written != self.shown {
            self.shown = self.written;
            if let Some(options) = self.shown {
                tracing::info!(?options, "DLSS 5: controls applied to scene");
            }
        } else if self.written.is_none() && self.shown.take().is_some() {
            tracing::info!("DLSS 5: effect bypassed");
        }
    }

    pub(crate) fn discard(&mut self) {
        self.disabled = self.model.take().is_some() || self.disabled;
        self.interrupt();
    }
}

fn texture(
    device: &ID3D12Device, size: [u32; 2], format: DXGI_FORMAT, state: D3D12_RESOURCE_STATES,
) -> Result<ID3D12Resource, String> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D, Width: u64::from(size[0]), Height: size[1],
        DepthOrArraySize: 1, MipLevels: 1, Format: format, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN, Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, ..Default::default()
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
    // SAFETY: both descriptors live through plain object creation.
    unsafe {
        let visible = device.CreateDescriptorHeap(&gpu).map_err(|error| error.to_string())?;
        let hidden = device.CreateDescriptorHeap(&cpu).map_err(|error| error.to_string())?;
        Ok([visible, hidden])
    }
}

fn prime_guides(
    device: &ID3D12Device, list: &ID3D12GraphicsCommandList, guides: &[ID3D12Resource; 2],
    [visible, hidden]: &[ID3D12DescriptorHeap; 2],
) {
    // SAFETY: the list retains the model owning both heaps and textures.
    unsafe {
        let kind = D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV;
        let step = device.GetDescriptorHandleIncrementSize(kind);
        list.SetDescriptorHeaps(&[Some(visible.clone())]);
        for (i, texture) in guides.iter().enumerate() {
            let cpu = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: hidden.GetCPUDescriptorHandleForHeapStart().ptr + i * step as usize };
            let visible_cpu = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: visible.GetCPUDescriptorHandleForHeapStart().ptr + i * step as usize };
            let gpu = D3D12_GPU_DESCRIPTOR_HANDLE { ptr: visible.GetGPUDescriptorHandleForHeapStart().ptr + i as u64 * u64::from(step) };
            device.CreateUnorderedAccessView(texture, None, None, cpu);
            device.CopyDescriptorsSimple(1, visible_cpu, cpu, kind);
            let value = if i == 0 { [1.0, 0.0, 0.0, 0.0] } else { [0.0; 4] };
            list.ClearUnorderedAccessViewFloat(gpu, cpu, texture, &value, &[]);
            list.ResourceBarrier(&[transition(texture, UAV, READ)]);
        }
    }
}

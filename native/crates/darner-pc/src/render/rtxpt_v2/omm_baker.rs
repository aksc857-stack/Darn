//! RTXPT v2 DXR 1.2 Hardware Opacity Micromap (OMM) GPU Baker.
//!
//! Evaluates GTA VI's exact bindless alpha-test textures along the DXR 1.2 Bird Curve via
//! `V2BakeOmm.hlsl`, builds a hardware `D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_OPACITY_MICROMAP_ARRAY`
//! (`OC1_4_STATE`, with optional `OmmForce2State` preset flag), builds an OMM-linked replacement BLAS
//! (`D3D12_RAYTRACING_GEOMETRY_TYPE_OMM_TRIANGLES`) from `rt::positions_pool`, and installs it into
//! `rt.rs`'s `Structure` map so subsequent RAGE TLAS builds route alpha-tested foliage through
//! Blackwell/Ada hardware OMM units with zero extra TLAS rebuilds.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

const AS_TYPE_OPACITY_MICROMAP_ARRAY: i32 = 2;
const GEOM_TYPE_OMM_TRIANGLES: i32 = 2;
const OMM_FORMAT_OC1_4_STATE: u32 = 2;
const AS_BUILD_FLAG_ALLOW_DISABLE_OMMS: i32 = 0x80;

pub(crate) const MAX_OMM_BLAS_TRIS: u32 = 32_768;
const MAX_BAKED_BLASES: usize = 2048;
const MAX_OMM_VRAM_BYTES: u64 = 160 * 1024 * 1024;
const MAX_BAKES_PER_FRAME_STEADY: usize = 8;
const MAX_BAKES_PER_FRAME_WARMUP: usize = 16;
const WARMUP_PENDING_THRESHOLD: usize = 32;
const SEEN_FRAME_TOLERANCE: u64 = 16;

const SCRATCH_OMM_INPUT_BYTES: u64 = 2 * 1024 * 1024;
const SCRATCH_OMM_DESC_BYTES: u64 = (MAX_OMM_BLAS_TRIS as u64) * 8;
const SCRATCH_OMM_INDEX_BYTES: u64 = (MAX_OMM_BLAS_TRIS as u64) * 4;
const SCRATCH_VERTEX_BYTES: u64 = 4 * 1024 * 1024;
const SCRATCH_BUILD_BYTES: u64 = 8 * 1024 * 1024;
const COMPACT_SIZE_SLOTS: usize = 512; // 512 x 8B = 4 KiB post-build compacted-size readback ring
const BAKE_CBV_SLOTS: usize = 4096; // 4096 x 256B = 1 MiB submit-patchable BakeOmmConstants CBV ring
const BAKE_CBV_STRIDE: usize = 256;
const GPU_COMPLETION_FRAME_DELAY: u64 = 6; // >= 2x max CPU-ahead-of-GPU swapchain depth

#[repr(C)]
#[derive(Clone, Copy)]
struct OmmHistogramEntry {
    count: u32,
    subdivision_level: u32,
    format: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OmmArrayDesc {
    num_omm_histogram_entries: u32,
    _pad0: u32,
    p_omm_histogram: *const OmmHistogramEntry,
    input_buffer: u64,
    per_omm_descs: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OmmLinkageDesc {
    opacity_micromap_index_buffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE,
    opacity_micromap_index_format: DXGI_FORMAT,
    opacity_micromap_base_location: u32,
    opacity_micromap_array: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OmmTrianglesDesc {
    p_triangles: *const D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC,
    p_omm_linkage: *const OmmLinkageDesc,
}

#[repr(C)]
#[derive(Clone, Copy)]
union OmmGeomUnion {
    triangles: D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC,
    omm_triangles: OmmTrianglesDesc,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OmmGeometryDesc {
    geom_type: i32,
    flags: i32,
    data: OmmGeomUnion,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct OmmArrayBuildInputs {
    as_type: i32,
    flags: i32,
    num_descs: u32,
    descs_layout: i32,
    p_omm_array_desc: *const OmmArrayDesc,
}

const _: () = assert!(size_of::<OmmHistogramEntry>() == 12);
const _: () = assert!(size_of::<OmmArrayDesc>() == 40);
const _: () = assert!(size_of::<OmmLinkageDesc>() == 32);
const _: () = assert!(size_of::<OmmTrianglesDesc>() == 16);
const _: () = assert!(size_of::<OmmGeometryDesc>() == size_of::<D3D12_RAYTRACING_GEOMETRY_DESC>());
const _: () = assert!(
    size_of::<OmmArrayBuildInputs>() == size_of::<D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS>()
);

#[repr(C)]
#[derive(Clone, Copy)]
struct BakeOmmConstants {
    tri_count: u32,
    omm_base_idx: u32,
    omm_byte_stride: u32,
    subdiv_level: u32,
    route_index: u32,
    instance_id: u32,
    view_heap_limit: u32,
    flags: u32,
}

const _: () = assert!(size_of::<BakeOmmConstants>() == 32);

pub(crate) struct OmmCbvPatch {
    pub cbv_cpu_ptr: usize,
    pub title_blas_va: u64,
    pub geom_idx: u32,
}

pub(crate) struct OmmBakeTask {
    pub title_blas_va: u64,
    pub inst_contrib: u32,
    pub inst_id: u32,
    pub pool_gpu: u64,
    pub range_hold: Arc<dyn std::any::Any + Send + Sync>,
    pub geoms: Arc<Vec<(u32, u32)>>,
}

struct PendingCompactBlas {
    title_blas_va: u64,
    pool_gpu: u64,
    omm_blas_res: ID3D12Resource,
    omm_blas_gpu: u64,
    omm_array_res: ID3D12Resource,
    omm_array_bytes: u64,
    blas_bytes: u64,
    omm_tris: u64,
    size_slot: usize,
    ready_frame: u64,
    zero_retries: u8,
}

// SAFETY: D3D12 COM objects are synchronized behind `QUEUE`.
unsafe impl Send for PendingCompactBlas {}

struct ReadyOmmBlas {
    title_blas_va: u64,
    pool_gpu: u64,
    omm_blas_res: ID3D12Resource,
    omm_blas_gpu: u64,
    omm_array_res: ID3D12Resource,
    vram_bytes: u64,
    saved_bytes: u64,
    omm_tris: u64,
    ready_frame: u64,
}

// SAFETY: D3D12 COM objects are synchronized behind `QUEUE`.
unsafe impl Send for ReadyOmmBlas {}

struct BakerQueue {
    seen: HashSet<u64>,
    latest_route: HashMap<u64, (u32, u32, u64)>,
    baked_vram: HashMap<u64, u64>,
    pending: VecDeque<(u64, OmmBakeTask)>,
    pending_compact: VecDeque<PendingCompactBlas>,
    staged: VecDeque<ReadyOmmBlas>,
    baked_count: usize,
    vram_bytes: u64,
    saved_vram_bytes: u64,
    total_omm_tris: u64,
    last_scanned_bottoms: u64,
    same_bottoms_scans: u32,
}

impl BakerQueue {
    fn new() -> Self {
        Self {
            seen: HashSet::new(),
            latest_route: HashMap::new(),
            baked_vram: HashMap::new(),
            pending: VecDeque::new(),
            pending_compact: VecDeque::new(),
            staged: VecDeque::new(),
            baked_count: 0,
            vram_bytes: 0,
            saved_vram_bytes: 0,
            total_omm_tris: 0,
            last_scanned_bottoms: 0,
            same_bottoms_scans: 0,
        }
    }
}

struct BakerGpu {
    root_sig: ID3D12RootSignature,
    pso: ID3D12PipelineState,
    omm_input_uav: ID3D12Resource,
    omm_desc_uav: ID3D12Resource,
    omm_index_uav: ID3D12Resource,
    vertex_uav: ID3D12Resource,
    scratch_buf: ID3D12Resource,
    compact_size_uav: ID3D12Resource,
    compact_size_rb: ID3D12Resource,
    compact_size_rb_ptr: usize,
    compact_cursor: usize,
    bake_cbv_upload: ID3D12Resource,
    bake_cbv_ptr: usize,
    bake_cbv_gpu: u64,
    bake_cbv_cursor: usize,
}

impl BakerGpu {
    fn alloc_cbv(&mut self, val: &BakeOmmConstants) -> (u64, usize) {
        let slot = self.bake_cbv_cursor % BAKE_CBV_SLOTS;
        self.bake_cbv_cursor = self.bake_cbv_cursor.wrapping_add(1);
        let byte_off = slot * BAKE_CBV_STRIDE;
        let cpu_ptr = self.bake_cbv_ptr + byte_off;
        // SAFETY: `bake_cbv_upload` is persistently mapped for `BAKE_CBV_SLOTS * BAKE_CBV_STRIDE` bytes,
        // and `BakeOmmConstants` (32 B) fits inside the 256 B aligned slot.
        unsafe {
            std::ptr::write(cpu_ptr as *mut BakeOmmConstants, *val);
        }
        (self.bake_cbv_gpu + byte_off as u64, cpu_ptr)
    }
}

// SAFETY: D3D12 COM objects are synchronized behind `GPU_STATE`.
unsafe impl Send for BakerGpu {}

static QUEUE: OnceLock<Mutex<BakerQueue>> = OnceLock::new();
static SUBMITTED_ROUTES: OnceLock<Mutex<HashMap<u64, (u32, u32)>>> = OnceLock::new();
static GPU_STATE: OnceLock<Mutex<Option<BakerGpu>>> = OnceLock::new();
static OMM_ACTIVE: AtomicBool = AtomicBool::new(false);
static OMM_FORCE_2STATE: AtomicBool = AtomicBool::new(false);
static OMM_BAKED_TOTAL: AtomicU64 = AtomicU64::new(0);
static CURRENT_FRAME: AtomicU64 = AtomicU64::new(0);
static LAST_BAKE_FRAME: AtomicU64 = AtomicU64::new(0);

/// Commits the exact `(title_blas_va, inst_contrib, inst_id)` map of the Near TLAS whose
/// command list just submitted on the GPU timeline (`frame_inputs::on_list_submit`), keeping
/// `V2BakeOmmCS`'s `g_RouteIndex` 100% lockstep with submit-time `t_RageRouting`.
pub(crate) fn commit_submitted_routes(routes: &[(u64, u32, u32)]) {
    if routes.is_empty() {
        return;
    }
    let m = SUBMITTED_ROUTES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
    g.clear();
    g.reserve(routes.len());
    for &(blas_va, inst_contrib, inst_id) in routes {
        g.insert(blas_va, (inst_contrib, inst_id));
    }
}

pub(crate) fn lookup_submitted_route(title_blas_va: u64) -> Option<(u32, u32)> {
    let m = SUBMITTED_ROUTES.get()?;
    m.lock().unwrap_or_else(|e| e.into_inner()).get(&title_blas_va).copied()
}

/// Patches `route_index` and `instance_id` inside a recorded `BakeOmmConstants` upload CBV slot
/// strictly at submit time (`on_list_submit`) right before `ExecuteCommandLists`.
pub(crate) fn patch_cbv_route(cbv_cpu_ptr: usize, route_index: u32, instance_id: u32) {
    if cbv_cpu_ptr == 0 {
        return;
    }
    // SAFETY: `cbv_cpu_ptr` points into the persistently-mapped `bake_cbv_upload` ring slot
    // recorded for this command list before `ExecuteCommandLists`.
    unsafe {
        let dst = cbv_cpu_ptr as *mut BakeOmmConstants;
        std::ptr::addr_of_mut!((*dst).route_index).write(route_index);
        std::ptr::addr_of_mut!((*dst).instance_id).write(instance_id);
    }
}

/// Returns true unless `DARNER_RTXPT_V2_OMM=0` explicitly disables hardware OMM baking.
pub fn is_omm_config_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let raw = std::env::var("DARNER_RTXPT_V2_OMM").unwrap_or_default();
        !matches!(raw.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no")
    })
}

/// Marks DXR 1.2 OMM baking active once `rtxpt_v2::pipelines` confirms `dxr12_active`.
pub(crate) fn set_hardware_active(active: bool, force_2state: bool) {
    let on = active && is_omm_config_enabled();
    let f2 = force_2state
        || matches!(
            std::env::var("DARNER_RTXPT_V2_OMM_2STATE")
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "1" | "true" | "on" | "yes"
        );
    OMM_FORCE_2STATE.store(f2, Ordering::Release);
    OMM_ACTIVE.store(on, Ordering::Release);
}

pub(crate) fn wants_scan(bottoms_gen: u64) -> bool {
    if !OMM_ACTIVE.load(Ordering::Acquire) {
        return false;
    }
    let q = QUEUE.get_or_init(|| Mutex::new(BakerQueue::new()));
    let Ok(g) = q.try_lock() else { return false };
    if g.baked_count >= MAX_BAKED_BLASES || g.vram_bytes >= MAX_OMM_VRAM_BYTES {
        return false;
    }
    // Keep scanning while pending tasks or recently-recorded OMM bakes need fresh submit-time routes,
    // or until this `rt::BOTTOMS` generation has converged with zero newly-discovered BLASes.
    let cur = CURRENT_FRAME.load(Ordering::Relaxed);
    let last_bake = LAST_BAKE_FRAME.load(Ordering::Relaxed);
    if !g.pending.is_empty() || (last_bake != 0 && cur.saturating_sub(last_bake) <= 4) {
        return true;
    }
    g.last_scanned_bottoms != bottoms_gen || g.same_bottoms_scans < 2
}

pub(crate) fn enqueue_batch(tasks: &mut Vec<OmmBakeTask>, bottoms_gen: u64, tlas_instances: usize) {
    if !OMM_ACTIVE.load(Ordering::Acquire) {
        tasks.clear();
        return;
    }
    let cur = CURRENT_FRAME.load(Ordering::Relaxed);
    let q = QUEUE.get_or_init(|| Mutex::new(BakerQueue::new()));
    let mut g = q.lock().unwrap_or_else(|e| e.into_inner());
    let ready = cur.saturating_add(2);
    let mut newly_enqueued = 0usize;
    for task in tasks.drain(..) {
        g.latest_route
            .insert(task.title_blas_va, (task.inst_contrib, task.inst_id, cur));
        if g.baked_count + g.pending.len() + g.pending_compact.len() + g.staged.len() >= MAX_BAKED_BLASES
            || g.vram_bytes >= MAX_OMM_VRAM_BYTES
        {
            continue;
        }
        if g.seen.insert(task.title_blas_va) {
            newly_enqueued += 1;
            if (task.inst_id & 0x800000) != 0 {
                g.pending.push_front((ready, task));
            } else {
                g.pending.push_back((ready, task));
            }
        }
    }
    if g.last_scanned_bottoms != bottoms_gen {
        g.last_scanned_bottoms = bottoms_gen;
        g.same_bottoms_scans = if tlas_instances >= 256 && newly_enqueued == 0 { 2 } else { 1 };
    } else if newly_enqueued == 0 {
        g.same_bottoms_scans = g.same_bottoms_scans.saturating_add(1);
    } else {
        g.same_bottoms_scans = 1;
    }
}

/// Flushes stale in-flight OMM queues when toggling `Stock <-> RTXPT v2`.
/// Already-installed BLASes in `OmmOverrideTable` remain live (tracked in `baked_vram`), while
/// un-installed pre-switch tasks (whose `route_index` and `ready_frame` were captured before
/// `Stock`) are dropped and re-discovered cleanly with fresh Frame-N `t_RageRouting` slots.
pub(crate) fn on_mode_switch() {
    let Some(q) = QUEUE.get() else { return };
    let mut g = q.lock().unwrap_or_else(|e| e.into_inner());
    let dropped_pending = g.pending.len();
    let dropped_compact = g.pending_compact.len();
    let dropped_staged = g.staged.len();
    g.pending.clear();
    g.pending_compact.clear();
    g.staged.clear();
    g.latest_route.clear();
    if let Some(m) = SUBMITTED_ROUTES.get() {
        m.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    let q_mut = &mut *g;
    let baked = &q_mut.baked_vram;
    q_mut.seen.retain(|va| baked.contains_key(va));
    g.same_bottoms_scans = 0;
    if dropped_pending > 0 || dropped_compact > 0 || dropped_staged > 0 {
        tracing::info!(
            dropped_pending,
            dropped_compact,
            dropped_staged,
            retained_baked = g.baked_count,
            "RTXPT v2 OMM baker flushed stale in-flight queues on Stock <-> RTXPT switch"
        );
    }
}

pub(crate) fn note_evicted(title_blas_va: u64) {
    let Some(q) = QUEUE.get() else { return };
    let mut g = q.lock().unwrap_or_else(|e| e.into_inner());
    g.seen.remove(&title_blas_va);
    g.latest_route.remove(&title_blas_va);
    g.pending.retain(|(_, t)| t.title_blas_va != title_blas_va);
    g.pending_compact.retain(|c| c.title_blas_va != title_blas_va);
    g.staged.retain(|s| s.title_blas_va != title_blas_va);
    if let Some(bytes) = g.baked_vram.remove(&title_blas_va) {
        g.baked_count = g.baked_count.saturating_sub(1);
        g.vram_bytes = g.vram_bytes.saturating_sub(bytes);
    }
}

pub fn baked_count() -> u64 {
    OMM_BAKED_TOTAL.load(Ordering::Relaxed)
}

fn create_buf(
    device: &ID3D12Device,
    size: u64,
    flags: D3D12_RESOURCE_FLAGS,
    state: D3D12_RESOURCE_STATES,
    name: &str,
) -> Result<ID3D12Resource, String> {
    let aligned = size.max(256).next_multiple_of(256);
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let res = if state == D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: aligned,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: flags,
        };
        let mut out: Option<ID3D12Resource> = None;
        // SAFETY: valid D3D12 device and acceleration-structure buffer description (matches `field.rs:123`).
        unsafe {
            device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut out)
                .map_err(|e| format!("OMM create AS buffer {name} ({size} B): {e}"))?;
        }
        out.ok_or_else(|| format!("OMM create AS buffer {name} returned null"))?
    } else {
        // Enhanced-Barrier native buffer with `D3D12_BARRIER_LAYOUT_UNDEFINED` (matches `rays::own_buffer`),
        // eliminating legacy-state hazards across UAV / AS-build / CopyBufferRegion transitions.
        let dev10: ID3D12Device10 = device
            .cast()
            .map_err(|e| format!("OMM create buffer {name}: ID3D12Device10 cast failed: {e}"))?;
        let desc1 = D3D12_RESOURCE_DESC1 {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Alignment: 0,
            Width: aligned,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_UNKNOWN,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: flags,
            ..Default::default()
        };
        let mut out: Option<ID3D12Resource> = None;
        // SAFETY: valid ID3D12Device10 and Enhanced-Barrier buffer description.
        unsafe {
            dev10
                .CreateCommittedResource3(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc1,
                    D3D12_BARRIER_LAYOUT_UNDEFINED,
                    None,
                    None,
                    None,
                    &mut out,
                )
                .map_err(|e| format!("OMM create buffer {name} ({size} B): {e}"))?;
        }
        out.ok_or_else(|| format!("OMM create buffer {name} returned null"))?
    };
    super::bridge::set_res_name(&res, || name.to_owned());
    Ok(res)
}

fn create_bake_root_sig(device: &ID3D12Device) -> Result<ID3D12RootSignature, String> {
    let routing_range = [D3D12_DESCRIPTOR_RANGE1 {
        RangeType: D3D12_DESCRIPTOR_RANGE_TYPE_SRV,
        NumDescriptors: 1,
        BaseShaderRegister: 0,
        RegisterSpace: 0,
        Flags: D3D12_DESCRIPTOR_RANGE_FLAG_DESCRIPTORS_VOLATILE | D3D12_DESCRIPTOR_RANGE_FLAG_DATA_VOLATILE,
        OffsetInDescriptorsFromTableStart: 0,
    }];
    let mk_desc = |ty: D3D12_ROOT_PARAMETER_TYPE, reg: u32| D3D12_ROOT_PARAMETER1 {
        ParameterType: ty,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                ShaderRegister: reg,
                RegisterSpace: 0,
                Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let params = [
        mk_desc(D3D12_ROOT_PARAMETER_TYPE_CBV, 0),
        D3D12_ROOT_PARAMETER1 {
            ParameterType: D3D12_ROOT_PARAMETER_TYPE_DESCRIPTOR_TABLE,
            Anonymous: D3D12_ROOT_PARAMETER1_0 {
                DescriptorTable: D3D12_ROOT_DESCRIPTOR_TABLE1 {
                    NumDescriptorRanges: routing_range.len() as u32,
                    pDescriptorRanges: routing_range.as_ptr(),
                },
            },
            ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
        },
        mk_desc(D3D12_ROOT_PARAMETER_TYPE_SRV, 1),
        mk_desc(D3D12_ROOT_PARAMETER_TYPE_UAV, 0),
        mk_desc(D3D12_ROOT_PARAMETER_TYPE_UAV, 1),
        mk_desc(D3D12_ROOT_PARAMETER_TYPE_UAV, 2),
        mk_desc(D3D12_ROOT_PARAMETER_TYPE_UAV, 3),
        mk_desc(D3D12_ROOT_PARAMETER_TYPE_UAV, 4),
    ];
    let static_sampler = D3D12_STATIC_SAMPLER_DESC {
        Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
        AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        AddressV: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        AddressW: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
        MipLODBias: 0.0,
        MaxAnisotropy: 1,
        ComparisonFunc: D3D12_COMPARISON_FUNC_NEVER,
        BorderColor: D3D12_STATIC_BORDER_COLOR_TRANSPARENT_BLACK,
        MinLOD: 0.0,
        MaxLOD: f32::MAX,
        ShaderRegister: 0,
        RegisterSpace: 0,
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: 1,
                pStaticSamplers: &raw const static_sampler,
                Flags: D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED,
            },
        },
    };
    let mut blob = None;
    let mut err = None;
    // SAFETY: valid versioned root signature description.
    unsafe {
        D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut err))
            .map_err(|e| format!("serialize v2 OMM root sig: {e}"))?;
    }
    let blob = blob.ok_or_else(|| "serialize v2 OMM root sig returned null".to_owned())?;
    // SAFETY: valid serialized root signature bytes.
    unsafe {
        let bytes = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        device
            .CreateRootSignature(0, bytes)
            .map_err(|e| format!("create v2 OMM root sig: {e}"))
    }
}

fn init_gpu(device: &ID3D12Device, shader_dir: &std::path::Path) -> Result<BakerGpu, String> {
    let root_sig = create_bake_root_sig(device)?;
    let dxil_path = shader_dir.join("rtxpt_v2_bake_omm.dxil");
    let dxil = std::fs::read(&dxil_path).map_err(|e| format!("read {}: {e}", dxil_path.display()))?;
    let pso_desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
        // SAFETY: non-owning COM pointer valid through `CreateComputePipelineState`.
        pRootSignature: unsafe { std::mem::transmute_copy(&root_sig) },
        CS: D3D12_SHADER_BYTECODE {
            pShaderBytecode: dxil.as_ptr().cast(),
            BytecodeLength: dxil.len(),
        },
        NodeMask: 0,
        CachedPSO: D3D12_CACHED_PIPELINE_STATE::default(),
        Flags: D3D12_PIPELINE_STATE_FLAG_NONE,
    };
    // SAFETY: valid compute pipeline description and DXIL bytecode.
    let pso: ID3D12PipelineState = unsafe {
        device
            .CreateComputePipelineState(&pso_desc)
            .map_err(|e| format!("create V2BakeOmm PSO: {e}"))?
    };
    super::bridge::set_pso_name(&pso, || "rtxpt_v2.omm.bake_pso".to_owned());

    let compact_bytes = (COMPACT_SIZE_SLOTS as u64) * 8;
    let compact_size_uav = create_buf(
        device,
        compact_bytes,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        "rtxpt_v2.omm.compact_size_uav",
    )?;
    let rb_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let rb_desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: compact_bytes.max(256).next_multiple_of(256),
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut rb_out: Option<ID3D12Resource> = None;
    // SAFETY: creating a 512B persistent readback buffer on a live D3D12 device.
    unsafe {
        device
            .CreateCommittedResource(
                &rb_heap,
                D3D12_HEAP_FLAG_NONE,
                &rb_desc,
                D3D12_RESOURCE_STATE_COPY_DEST,
                None,
                &mut rb_out,
            )
            .map_err(|e| format!("OMM create compact_size_rb: {e}"))?;
    }
    let compact_size_rb = rb_out.ok_or_else(|| "OMM compact_size_rb returned null".to_owned())?;
    super::bridge::set_res_name(&compact_size_rb, || "rtxpt_v2.omm.compact_size_rb".to_owned());
    let mut rb_ptr = std::ptr::null_mut();
    // SAFETY: permanently mapping readback buffer for >= GPU_COMPLETION_FRAME_DELAY-old CPU reads.
    unsafe {
        compact_size_rb
            .Map(0, None, Some(&mut rb_ptr))
            .map_err(|e| format!("OMM map compact_size_rb: {e}"))?;
        std::ptr::write_bytes(rb_ptr.cast::<u8>(), 0, compact_bytes as usize);
    }

    let cbv_bytes = (BAKE_CBV_SLOTS * BAKE_CBV_STRIDE) as u64;
    let cbv_heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
    let cbv_desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: cbv_bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut cbv_out: Option<ID3D12Resource> = None;
    // SAFETY: creating a 1 MiB persistent upload CBV ring on a live D3D12 device.
    unsafe {
        device
            .CreateCommittedResource(
                &cbv_heap,
                D3D12_HEAP_FLAG_NONE,
                &cbv_desc,
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut cbv_out,
            )
            .map_err(|e| format!("OMM create bake_cbv_upload: {e}"))?;
    }
    let bake_cbv_upload = cbv_out.ok_or_else(|| "OMM bake_cbv_upload returned null".to_owned())?;
    super::bridge::set_res_name(&bake_cbv_upload, || "rtxpt_v2.omm.bake_cbv_upload".to_owned());
    let mut cbv_ptr = std::ptr::null_mut();
    // SAFETY: permanently mapping upload CBV ring for record/submit writes.
    let bake_cbv_gpu = unsafe {
        bake_cbv_upload
            .Map(0, None, Some(&mut cbv_ptr))
            .map_err(|e| format!("OMM map bake_cbv_upload: {e}"))?;
        bake_cbv_upload.GetGPUVirtualAddress()
    };

    Ok(BakerGpu {
        root_sig,
        pso,
        omm_input_uav: create_buf(device, SCRATCH_OMM_INPUT_BYTES, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.omm.input")?,
        omm_desc_uav: create_buf(device, SCRATCH_OMM_DESC_BYTES, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.omm.desc")?,
        omm_index_uav: create_buf(device, SCRATCH_OMM_INDEX_BYTES, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.omm.index")?,
        vertex_uav: create_buf(device, SCRATCH_VERTEX_BYTES, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.omm.vertex")?,
        scratch_buf: create_buf(device, SCRATCH_BUILD_BYTES, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, "rtxpt_v2.omm.as_scratch")?,
        compact_size_uav,
        compact_size_rb,
        compact_size_rb_ptr: rb_ptr as usize,
        compact_cursor: 0,
        bake_cbv_upload,
        bake_cbv_ptr: cbv_ptr as usize,
        bake_cbv_gpu,
        bake_cbv_cursor: 0,
    })
}

pub(crate) fn choose_subdiv(non_opaque_tris: u32) -> (u32, u32) {
    if non_opaque_tris <= 4096 { (3, 16) } else { (2, 4) }
}

/// Fast check used by `execute.rs` to skip `OMMBake` zone markers and descriptor heap binds on
/// steady-state frames when zero alpha-tested BLASes are pending or staged.
/// Also keeps `CURRENT_FRAME` synchronized so newly-streamed BLASes never see a stale frame stamp.
pub(crate) fn has_work(frame_index: u64) -> bool {
    CURRENT_FRAME.store(frame_index, Ordering::Relaxed);
    if !OMM_ACTIVE.load(Ordering::Acquire) {
        return false;
    }
    let Some(q) = QUEUE.get() else { return false };
    let g = q.lock().unwrap_or_else(|e| e.into_inner());
    !g.pending.is_empty() || !g.pending_compact.is_empty() || !g.staged.is_empty()
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn bake_pending(
    host_list: &super::bridge::V2List<'_>,
    list4: &ID3D12GraphicsCommandList4,
    device: &ID3D12Device,
    shader_dir: &std::path::Path,
    rage_routing_srv_gpu: D3D12_GPU_DESCRIPTOR_HANDLE,
    view_shifts_gpu: u64,
    view_heap_limit: u32,
    frame_index: u64,
) -> (usize, Vec<OmmCbvPatch>) {
    if !OMM_ACTIVE.load(Ordering::Acquire) || rage_routing_srv_gpu.ptr == 0 || view_shifts_gpu == 0 {
        return (0, Vec::new());
    }
    let Ok(device5) = device.cast::<ID3D12Device5>() else { return (0, Vec::new()) };
    CURRENT_FRAME.store(frame_index, Ordering::Relaxed);

    // 0a. Publish OMM BLASes whose GPU builds/compactions completed >= 2 frames ago into `rt.rs`.
    let mut ready_to_install: Vec<ReadyOmmBlas> = Vec::new();
    let mut ready_to_compact: Vec<PendingCompactBlas> = Vec::new();
    {
        let q = QUEUE.get_or_init(|| Mutex::new(BakerQueue::new()));
        let mut g = q.lock().unwrap_or_else(|e| e.into_inner());
        while let Some(front) = g.staged.front() {
            if frame_index >= front.ready_frame {
                ready_to_install.push(g.staged.pop_front().unwrap());
            } else {
                break;
            }
        }
        while let Some(front) = g.pending_compact.front() {
            if frame_index >= front.ready_frame {
                ready_to_compact.push(g.pending_compact.pop_front().unwrap());
            } else {
                break;
            }
        }
    }

    // 0b. Stage-2 async OMM BLAS compaction: read GPU post-build compacted sizes (>= GPU_COMPLETION_FRAME_DELAY frames old)
    //     and compact BLASes that shrink by >= 10% (cuts OMM BLAS VRAM ~40-50% & improves L2 BVH hit rate).
    let mut deferred_compact: Vec<PendingCompactBlas> = Vec::new();
    if !ready_to_compact.is_empty()
        && let Some(gpu_lock) = GPU_STATE.get()
    {
        let gpu_guard = gpu_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(gpu) = gpu_guard.as_ref() {
            let mut newly_staged: Vec<ReadyOmmBlas> = Vec::new();
            for mut item in ready_to_compact {
                if !super::bridge::tlas::is_omm_blas_live(item.title_blas_va, item.pool_gpu) {
                    continue;
                }
                let mut compacted_bytes = 0u64;
                // SAFETY: `compact_size_rb_ptr` is permanently mapped and `item.size_slot < COMPACT_SIZE_SLOTS`.
                unsafe {
                    let src = (gpu.compact_size_rb_ptr as *const u8).add(item.size_slot * 8);
                    std::ptr::copy_nonoverlapping(src, (&raw mut compacted_bytes).cast::<u8>(), 8);
                }
                if compacted_bytes == 0 {
                    // GPU has not yet completed `BuildRaytracingAccelerationStructure` + `CopyBufferRegion`
                    // for this slot (or the build failed). NEVER install an unbuilt/in-flight BLAS!
                    if item.zero_retries < 8 {
                        item.zero_retries += 1;
                        item.ready_frame = frame_index.saturating_add(2);
                        deferred_compact.push(item);
                    }
                    continue;
                }
                if compacted_bytes < (item.blas_bytes * 9) / 10 {
                    if let Ok(compact_res) = create_buf(
                        device,
                        compacted_bytes,
                        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                        D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
                        "rtxpt_v2.omm.blas.compact",
                    ) {
                        // SAFETY: newly created live D3D12 buffer; `list4` is open.
                        let compact_gpu = unsafe { compact_res.GetGPUVirtualAddress() };
                        // SAFETY: `item.omm_blas_res` is built with `ALLOW_COMPACTION` and kept alive on `host_list`.
                        unsafe {
                            list4.CopyRaytracingAccelerationStructure(
                                compact_gpu,
                                item.omm_blas_gpu,
                                D3D12_RAYTRACING_ACCELERATION_STRUCTURE_COPY_MODE_COMPACT,
                            );
                        }
                        host_list.keep(&item.omm_blas_res);
                        host_list.keep(&compact_res);
                        newly_staged.push(ReadyOmmBlas {
                            title_blas_va: item.title_blas_va,
                            pool_gpu: item.pool_gpu,
                            omm_blas_res: compact_res,
                            omm_blas_gpu: compact_gpu,
                            omm_array_res: item.omm_array_res,
                            vram_bytes: item.omm_array_bytes + compacted_bytes,
                            saved_bytes: item.blas_bytes.saturating_sub(compacted_bytes),
                            omm_tris: item.omm_tris,
                            ready_frame: frame_index.saturating_add(GPU_COMPLETION_FRAME_DELAY),
                        });
                        continue;
                    }
                }
                // Already compact (verified non-zero GPU completion): publish uncompacted BLAS immediately.
                ready_to_install.push(ReadyOmmBlas {
                    title_blas_va: item.title_blas_va,
                    pool_gpu: item.pool_gpu,
                    omm_blas_res: item.omm_blas_res,
                    omm_blas_gpu: item.omm_blas_gpu,
                    omm_array_res: item.omm_array_res,
                    vram_bytes: item.omm_array_bytes + item.blas_bytes,
                    saved_bytes: 0,
                    omm_tris: item.omm_tris,
                    ready_frame: frame_index,
                });
            }
            if !newly_staged.is_empty() || !deferred_compact.is_empty() {
                if !newly_staged.is_empty() {
                    host_list.as_build_barrier();
                }
                let q = QUEUE.get_or_init(|| Mutex::new(BakerQueue::new()));
                let mut g = q.lock().unwrap_or_else(|e| e.into_inner());
                g.staged.extend(newly_staged);
                for d in deferred_compact {
                    g.pending_compact.push_back(d);
                }
            }
        }
    }

    let mut installed_records: Vec<(u64, u64, u64, u64)> = Vec::new();
    for r in ready_to_install {
        if super::bridge::tlas::install_omm_blas(
            r.title_blas_va,
            r.pool_gpu,
            r.omm_blas_res,
            r.omm_blas_gpu,
            r.omm_array_res,
        ) {
            installed_records.push((r.title_blas_va, r.vram_bytes, r.saved_bytes, r.omm_tris));
        }
    }
    let installed = installed_records.len();
    if installed > 0 {
        let q = QUEUE.get_or_init(|| Mutex::new(BakerQueue::new()));
        let mut g = q.lock().unwrap_or_else(|e| e.into_inner());
        for &(va, bytes, saved, tris) in &installed_records {
            g.baked_count += 1;
            g.vram_bytes += bytes;
            g.saved_vram_bytes += saved;
            g.total_omm_tris += tris;
            g.baked_vram.insert(va, bytes);
            g.latest_route.remove(&va);
        }
        let total = OMM_BAKED_TOTAL.fetch_add(installed as u64, Ordering::Relaxed) + installed as u64;
        if total <= MAX_BAKES_PER_FRAME_WARMUP as u64 || total.is_multiple_of(32) {
            tracing::info!(
                baked_blases = g.baked_count,
                omm_tris = g.total_omm_tris,
                vram_mib = format_args!("{:.2}", g.vram_bytes as f64 / (1024.0 * 1024.0)),
                saved_mib = format_args!("{:.2}", g.saved_vram_bytes as f64 / (1024.0 * 1024.0)),
                pending = g.pending.len(),
                compacting = g.pending_compact.len(),
                staged = g.staged.len(),
                force_2state = OMM_FORCE_2STATE.load(Ordering::Relaxed),
                "RTXPT v2 DXR 1.2 Hardware OMM BLASes installed"
            );
        }
    }

    let mut batch: Vec<OmmBakeTask> = Vec::new();
    {
        let q = QUEUE.get_or_init(|| Mutex::new(BakerQueue::new()));
        let mut g = q.lock().unwrap_or_else(|e| e.into_inner());
        let max_bakes = if g.pending.len() > WARMUP_PENDING_THRESHOLD {
            MAX_BAKES_PER_FRAME_WARMUP
        } else {
            MAX_BAKES_PER_FRAME_STEADY
        };
        batch.reserve(max_bakes);
        let mut checked = 0usize;
        let max_scan = g.pending.len();
        while batch.len() < max_bakes && checked < max_scan {
            let Some((min_frame, mut task)) = g.pending.pop_front() else { break };
            checked += 1;
            if frame_index < min_frame {
                g.pending.push_back((min_frame, task));
                continue;
            }
            if let Some(&(fresh_contrib, fresh_id, seen_frame)) = g.latest_route.get(&task.title_blas_va) {
                if frame_index.saturating_sub(seen_frame) <= SEEN_FRAME_TOLERANCE {
                    task.inst_contrib = fresh_contrib;
                    task.inst_id = fresh_id;
                    batch.push(task);
                } else {
                    g.seen.remove(&task.title_blas_va);
                    g.latest_route.remove(&task.title_blas_va);
                }
            } else {
                g.seen.remove(&task.title_blas_va);
            }
        }
    }
    if batch.is_empty() {
        return (installed, Vec::new());
    }

    let gpu_lock = GPU_STATE.get_or_init(|| match init_gpu(device, shader_dir) {
        Ok(g) => Mutex::new(Some(g)),
        Err(e) => {
            tracing::warn!(error = %e, "RTXPT v2 OMM baker init failed; disabling OMM baking");
            OMM_ACTIVE.store(false, Ordering::Release);
            Mutex::new(None)
        }
    });
    let mut gpu_guard = gpu_lock.lock().unwrap_or_else(|e| e.into_inner());
    let Some(gpu) = gpu_guard.as_mut() else { return (installed, Vec::new()) };

    // SAFETY: live GPU buffers.
    let (in_gpu, desc_gpu, idx_gpu, vert_gpu, scratch_gpu, compact_uav_gpu) = unsafe {
        (
            gpu.omm_input_uav.GetGPUVirtualAddress(),
            gpu.omm_desc_uav.GetGPUVirtualAddress(),
            gpu.omm_index_uav.GetGPUVirtualAddress(),
            gpu.vertex_uav.GetGPUVirtualAddress(),
            gpu.scratch_buf.GetGPUVirtualAddress(),
            gpu.compact_size_uav.GetGPUVirtualAddress(),
        )
    };

    let bake_flags = u32::from(OMM_FORCE_2STATE.load(Ordering::Relaxed));
    let mut newly_compact: Vec<PendingCompactBlas> = Vec::with_capacity(batch.len());
    let mut omm_patches: Vec<OmmCbvPatch> = Vec::new();
    let defer_route_patch = host_list.list_name() != 0;
    let mut any_baked = false;

    for task in batch {
        if !super::bridge::tlas::is_omm_blas_live(task.title_blas_va, task.pool_gpu) {
            continue;
        }
        let total_tris: u64 = task.geoms.iter().map(|(tris, _)| u64::from(*tris)).sum();
        let non_opaque_tris: u32 = task
            .geoms
            .iter()
            .filter(|(_, flags)| (flags & 1) == 0)
            .map(|(tris, _)| *tris)
            .sum();
        if total_tris == 0
            || non_opaque_tris == 0
            || non_opaque_tris > MAX_OMM_BLAS_TRIS
            || total_tris * 36 > SCRATCH_VERTEX_BYTES
        {
            continue;
        }
        let (subdiv, byte_stride) = choose_subdiv(non_opaque_tris);
        if u64::from(non_opaque_tris) * u64::from(byte_stride) > SCRATCH_OMM_INPUT_BYTES {
            continue;
        }

        let hist = OmmHistogramEntry {
            count: non_opaque_tris,
            subdivision_level: subdiv,
            format: OMM_FORMAT_OC1_4_STATE,
        };
        let omm_array_desc = OmmArrayDesc {
            num_omm_histogram_entries: 1,
            _pad0: 0,
            p_omm_histogram: &raw const hist,
            input_buffer: in_gpu,
            per_omm_descs: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                StartAddress: desc_gpu,
                StrideInBytes: 8,
            },
        };
        let omm_inputs = OmmArrayBuildInputs {
            as_type: AS_TYPE_OPACITY_MICROMAP_ARRAY,
            flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE.0,
            num_descs: 1,
            descs_layout: D3D12_ELEMENTS_LAYOUT_ARRAY.0,
            p_omm_array_desc: &raw const omm_array_desc,
        };
        let mut omm_info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        // SAFETY: `OmmArrayBuildInputs` is layout-identical to `D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS`.
        unsafe {
            device5.GetRaytracingAccelerationStructurePrebuildInfo((&raw const omm_inputs).cast(), &mut omm_info);
        }
        if omm_info.ResultDataMaxSizeInBytes == 0 || omm_info.ScratchDataSizeInBytes > SCRATCH_BUILD_BYTES {
            continue;
        }

        let Ok(omm_array_res) = create_buf(
            device,
            omm_info.ResultDataMaxSizeInBytes,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
            "rtxpt_v2.omm.array",
        ) else {
            continue;
        };
        // SAFETY: live D3D12 buffer.
        let omm_array_gpu = unsafe { omm_array_res.GetGPUVirtualAddress() };

        let mut tri_descs: Vec<D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC> = Vec::with_capacity(task.geoms.len());
        let mut link_descs: Vec<OmmLinkageDesc> = Vec::with_capacity(task.geoms.len());
        let mut tri_cursor = 0u64;
        let mut omm_cursor = 0u32;
        for &(tri_count, flags) in task.geoms.iter() {
            tri_descs.push(D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
                Transform3x4: 0,
                IndexFormat: DXGI_FORMAT_UNKNOWN,
                VertexFormat: DXGI_FORMAT_R32G32B32_FLOAT,
                IndexCount: 0,
                VertexCount: tri_count * 3,
                IndexBuffer: 0,
                VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                    StartAddress: if tri_count > 0 { vert_gpu + tri_cursor * 36 } else { 0 },
                    StrideInBytes: 12,
                },
            });
            let is_opaque = (flags & 1) != 0 || tri_count == 0;
            if is_opaque {
                link_descs.push(OmmLinkageDesc {
                    opacity_micromap_index_buffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE::default(),
                    opacity_micromap_index_format: DXGI_FORMAT_UNKNOWN,
                    opacity_micromap_base_location: 0,
                    opacity_micromap_array: 0,
                });
            } else {
                link_descs.push(OmmLinkageDesc {
                    opacity_micromap_index_buffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE {
                        StartAddress: idx_gpu + u64::from(omm_cursor) * 4,
                        StrideInBytes: 4,
                    },
                    opacity_micromap_index_format: DXGI_FORMAT_R32_UINT,
                    opacity_micromap_base_location: 0,
                    opacity_micromap_array: omm_array_gpu,
                });
                omm_cursor += tri_count;
            }
            tri_cursor += u64::from(tri_count);
        }

        let mut geom_descs: Vec<OmmGeometryDesc> = Vec::with_capacity(task.geoms.len());
        for (g, &(tri_count, flags)) in task.geoms.iter().enumerate() {
            let is_opaque = (flags & 1) != 0 || tri_count == 0;
            if is_opaque {
                geom_descs.push(OmmGeometryDesc {
                    geom_type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES.0,
                    flags: (flags & 3) as i32,
                    data: OmmGeomUnion { triangles: tri_descs[g] },
                });
            } else {
                geom_descs.push(OmmGeometryDesc {
                    geom_type: GEOM_TYPE_OMM_TRIANGLES,
                    flags: (flags & 2) as i32,
                    data: OmmGeomUnion {
                        omm_triangles: OmmTrianglesDesc {
                            p_triangles: &raw const tri_descs[g],
                            p_omm_linkage: &raw const link_descs[g],
                        },
                    },
                });
            }
        }

        let blas_inputs = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
            Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE_BOTTOM_LEVEL,
            Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(
                D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_PREFER_FAST_TRACE.0
                    | D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAG_ALLOW_COMPACTION.0
                    | AS_BUILD_FLAG_ALLOW_DISABLE_OMMS,
            ),
            NumDescs: geom_descs.len() as u32,
            DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
            Anonymous: D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 {
                pGeometryDescs: geom_descs.as_ptr().cast(),
            },
        };
        let mut blas_info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
        // SAFETY: `geom_descs`, `tri_descs`, and `link_descs` stay alive through the build call.
        unsafe {
            device5.GetRaytracingAccelerationStructurePrebuildInfo(&blas_inputs, &mut blas_info);
        }
        if blas_info.ResultDataMaxSizeInBytes == 0 || blas_info.ScratchDataSizeInBytes > SCRATCH_BUILD_BYTES {
            continue;
        }
        let Ok(omm_blas_res) = create_buf(
            device,
            blas_info.ResultDataMaxSizeInBytes,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
            "rtxpt_v2.omm.blas",
        ) else {
            continue;
        };
        // SAFETY: live D3D12 buffer.
        let omm_blas_gpu = unsafe { omm_blas_res.GetGPUVirtualAddress() };
        let header_bytes = 4u32 * (task.geoms.len() as u32 + 2);
        any_baked = true;

        // SAFETY: `list4` is open with global shader-visible view heap bound; all resources are kept on `host_list`.
        unsafe {
            list4.SetComputeRootSignature(&gpu.root_sig);
            list4.SetPipelineState(&gpu.pso);
            list4.SetComputeRootDescriptorTable(1, rage_routing_srv_gpu);
            list4.SetComputeRootShaderResourceView(2, view_shifts_gpu);
            list4.SetComputeRootUnorderedAccessView(3, in_gpu);
            list4.SetComputeRootUnorderedAccessView(4, desc_gpu);
            list4.SetComputeRootUnorderedAccessView(5, idx_gpu);
            list4.SetComputeRootUnorderedAccessView(6, task.pool_gpu);
            list4.SetComputeRootUnorderedAccessView(7, vert_gpu);

            let copy_consts = BakeOmmConstants {
                tri_count: total_tris as u32,
                omm_base_idx: header_bytes,
                omm_byte_stride: 0,
                subdiv_level: 0,
                route_index: 0,
                instance_id: 0,
                view_heap_limit: 0,
                flags: 0,
            };
            let (copy_cbv_gpu, _) = gpu.alloc_cbv(&copy_consts);
            list4.SetComputeRootConstantBufferView(0, copy_cbv_gpu);
            list4.Dispatch((total_tris as u32).div_ceil(64), 1, 1);

            let mut base_idx = 0u32;
            for (g, &(tri_count, flags)) in task.geoms.iter().enumerate() {
                if (flags & 1) != 0 || tri_count == 0 {
                    continue;
                }
                let consts = BakeOmmConstants {
                    tri_count,
                    omm_base_idx: base_idx,
                    omm_byte_stride: byte_stride,
                    subdiv_level: subdiv,
                    route_index: if defer_route_patch {
                        0xFFFF_FFFF
                    } else {
                        (task.inst_contrib.wrapping_add(g as u32)) & 0x3FFF
                    },
                    instance_id: task.inst_id,
                    view_heap_limit,
                    flags: bake_flags,
                };
                let (cbv_gpu, cbv_cpu) = gpu.alloc_cbv(&consts);
                if defer_route_patch {
                    omm_patches.push(OmmCbvPatch {
                        cbv_cpu_ptr: cbv_cpu,
                        title_blas_va: task.title_blas_va,
                        geom_idx: g as u32,
                    });
                }
                list4.SetComputeRootConstantBufferView(0, cbv_gpu);
                list4.Dispatch(tri_count.div_ceil(64), 1, 1);
                base_idx += tri_count;
            }

            // Full Enhanced Barrier syncing `V2BakeOmmCS` UAV writes into `BUILD_RAYTRACING_ACCELERATION_STRUCTURE`.
            host_list.as_build_barrier();

            let omm_build_desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: omm_array_gpu,
                Inputs: std::ptr::read((&raw const omm_inputs).cast()),
                SourceAccelerationStructureData: 0,
                ScratchAccelerationStructureData: scratch_gpu,
            };
            list4.BuildRaytracingAccelerationStructure(&omm_build_desc, None);
            // Mandatory AS-build barrier: `omm_array_res` + shared `gpu.scratch_buf` MUST complete
            // before `BuildRaytracingAccelerationStructure(OMM_BLAS)` reads `omm_array_res` and reuses `scratch_buf`!
            host_list.as_build_barrier();

            let blas_build_desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
                DestAccelerationStructureData: omm_blas_gpu,
                Inputs: blas_inputs,
                SourceAccelerationStructureData: 0,
                ScratchAccelerationStructureData: scratch_gpu,
            };
            let size_slot = gpu.compact_cursor % COMPACT_SIZE_SLOTS;
            gpu.compact_cursor = gpu.compact_cursor.wrapping_add(1);
            // Zero the 8B post-build UAV slot on the GPU timeline (NEVER CPU-write to READBACK heap!)
            // before `BuildRaytracingAccelerationStructure` writes the compacted byte size into it.
            super::bridge::zero_buffer_range(host_list, &gpu.compact_size_uav, (size_slot as u64) * 8, 8);
            host_list.as_build_barrier();
            let post_desc = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_DESC {
                DestBuffer: compact_uav_gpu + (size_slot as u64) * 8,
                InfoType: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_POSTBUILD_INFO_COMPACTED_SIZE,
            };
            list4.BuildRaytracingAccelerationStructure(&blas_build_desc, Some(&[post_desc]));
            // Mandatory AS-build barrier before next task reuses `scratch_buf`/`vertex_uav`/`omm_*` or post-build copy runs.
            host_list.as_build_barrier();

            host_list.keep(&omm_array_res);
            host_list.keep(&omm_blas_res);
            host_list.hold(Box::new(task.range_hold));

            newly_compact.push(PendingCompactBlas {
                title_blas_va: task.title_blas_va,
                pool_gpu: task.pool_gpu,
                omm_blas_res,
                omm_blas_gpu,
                omm_array_res,
                omm_array_bytes: omm_info.ResultDataMaxSizeInBytes,
                blas_bytes: blas_info.ResultDataMaxSizeInBytes,
                omm_tris: u64::from(non_opaque_tris),
                size_slot,
                ready_frame: frame_index.saturating_add(GPU_COMPLETION_FRAME_DELAY),
                zero_retries: 0,
            });
        }
    }

    if any_baked {
        LAST_BAKE_FRAME.store(frame_index, Ordering::Relaxed);
        host_list.keep(&gpu.omm_input_uav);
        host_list.keep(&gpu.omm_desc_uav);
        host_list.keep(&gpu.omm_index_uav);
        host_list.keep(&gpu.vertex_uav);
        host_list.keep(&gpu.scratch_buf);
        host_list.keep(&gpu.bake_cbv_upload);
    }

    if !newly_compact.is_empty() {
        // SAFETY: open list; copy ONLY this batch's newly-written 8B post-build slots into READBACK ring
        // so unrelated slots remain untouched and `compact_size_rb[slot] != 0` proves GPU completion.
        unsafe {
            host_list.as_build_barrier();
            for item in &newly_compact {
                let off = (item.size_slot as u64) * 8;
                list4.CopyBufferRegion(&gpu.compact_size_rb, off, &gpu.compact_size_uav, off, 8);
            }
            host_list.as_build_barrier();
        }
        host_list.keep(&gpu.compact_size_uav);
        host_list.keep(&gpu.compact_size_rb);
        let q = QUEUE.get_or_init(|| Mutex::new(BakerQueue::new()));
        let mut g = q.lock().unwrap_or_else(|e| e.into_inner());
        g.pending_compact.extend(newly_compact);
    }

    (installed, omm_patches)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omm_abi_sizes_match_d3d12_headers() {
        assert_eq!(size_of::<OmmHistogramEntry>(), 12);
        assert_eq!(size_of::<OmmArrayDesc>(), 40);
        assert_eq!(size_of::<OmmLinkageDesc>(), 32);
        assert_eq!(size_of::<OmmTrianglesDesc>(), 16);
        assert_eq!(size_of::<OmmGeometryDesc>(), size_of::<D3D12_RAYTRACING_GEOMETRY_DESC>());
        assert_eq!(
            size_of::<OmmArrayBuildInputs>(),
            size_of::<D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS>()
        );
    }

    #[test]
    fn subdiv_selection_stays_within_scratch_budget() {
        assert_eq!(choose_subdiv(512), (3, 16));
        assert_eq!(choose_subdiv(4096), (3, 16));
        assert_eq!(choose_subdiv(4097), (2, 4));
        assert_eq!(choose_subdiv(MAX_OMM_BLAS_TRIS), (2, 4));
        assert!(u64::from(MAX_OMM_BLAS_TRIS) * 4 <= SCRATCH_OMM_INPUT_BYTES);
    }
}

//! Native Darner (`darner-pc`) <-> RTXPT v2 bridge.
//!
//! Replaces Classic Darner's `HostList`, `HostHeap`, `crate::host::transition`, `crate::rt::*`,
//! `crate::queue::presented()`, and `crate::resource::host_copy` with direct, zero-copy Native
//! `ID3D12GraphicsCommandList7` Enhanced Barriers, a fixed 4,096-slot descriptor slice at the top
//! of `Views::seen`, and lockstep `Arc<Tex>` / `Rays` TLAS tracking.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{HSTRING, Interface};

use super::frame_inputs::{BufferSlice, TlasSnapshot};
use crate::render::frames;
use crate::render::pictures;
use crate::render::recorder::Renderer;
use crate::render::textures::Tex;
use crate::render::views::{self, Views};

// ---------------------------------------------------------------------------
// Debug naming (no-op unless PIX/debug wants labels)
// ---------------------------------------------------------------------------

pub(crate) fn set_name(obj: &ID3D12Object, name: impl FnOnce() -> String) {
    let s = HSTRING::from(name());
    // SAFETY: `obj` is a live D3D12 object and `s` is null-terminated UTF-16.
    let _ = unsafe { obj.SetName(&s) };
}

pub(crate) fn set_res_name(res: &ID3D12Resource, name: impl FnOnce() -> String) {
    let s = HSTRING::from(name());
    // SAFETY: `res` is a live D3D12 resource and `s` is null-terminated UTF-16.
    let _ = unsafe { res.SetName(&s) };
}

pub(crate) fn set_pso_name(pso: &ID3D12PipelineState, name: impl FnOnce() -> String) {
    let s = HSTRING::from(name());
    // SAFETY: `pso` is a live D3D12 pipeline state and `s` is null-terminated UTF-16.
    let _ = unsafe { pso.SetName(&s) };
}

// ---------------------------------------------------------------------------
// Frame counter & screenshots
// ---------------------------------------------------------------------------

#[inline]
pub(crate) fn presented_frame() -> u64 {
    frames::so_far()
}

pub(crate) fn request_screenshot(path: &Path) {
    pictures::want_next(path);
}

// ---------------------------------------------------------------------------
// Native Command List wrapper (`V2List`) + Enhanced Barriers (Trap 1)
// ---------------------------------------------------------------------------

/// Direct wrapper around an open Native `ID3D12GraphicsCommandList7` + `Views` lifetime keeper.
pub(crate) struct V2List<'a> {
    list: &'a ID3D12GraphicsCommandList7,
    list_name: u64,
    device: &'a ID3D12Device,
    views: &'a Views,
}

impl<'a> V2List<'a> {
    pub(crate) fn new(
        list: &'a ID3D12GraphicsCommandList7,
        device: &'a ID3D12Device,
        views: &'a Views,
    ) -> Self {
        Self { list, list_name: 0, device, views }
    }

    pub(crate) fn new_named(
        list: &'a ID3D12GraphicsCommandList7,
        list_name: u64,
        device: &'a ID3D12Device,
        views: &'a Views,
    ) -> Self {
        Self { list, list_name, device, views }
    }

    #[inline]
    pub(crate) fn raw(&self) -> &ID3D12GraphicsCommandList7 {
        self.list
    }

    #[inline]
    pub(crate) fn list(&self) -> &ID3D12GraphicsCommandList7 {
        self.list
    }

    #[inline]
    pub(crate) fn device(&self) -> &ID3D12Device {
        self.device
    }

    #[inline]
    pub(crate) fn views(&self) -> &Views {
        self.views
    }

    /// Keeps `res` alive until no in-flight GPU frame can still read it.
    #[inline]
    pub(crate) fn keep(&self, res: &ID3D12Resource) {
        self.views.keep_raw(res.clone());
    }

    #[inline]
    pub(crate) fn hold<T>(&self, _val: T) {}

    /// Monotonic command-list submission ID (`Open::name`) when known, avoiding recycled-COM-pointer
    /// collisions in `snapshot_buf_ring` and enabling submit-order binding commits.
    #[inline]
    pub(crate) fn id(&self) -> u64 {
        if self.list_name != 0 {
            self.list_name
        } else {
            self.list.as_raw() as usize as u64
        }
    }

    /// Returns the monotonic `Open::name` (0 if created outside a tracked `Recorder` list).
    #[inline]
    pub(crate) fn list_name(&self) -> u64 {
        self.list_name
    }

    #[inline]
    pub(crate) fn noted_barrier(&self) {}

    #[inline]
    pub(crate) fn note_rtxpt_v2_bindings<F: FnOnce(&mut ())>(&self, _f: F) {}

    /// Emits a global UAV/compute/raytracing execution + memory barrier via Enhanced Barriers.
    pub(crate) fn uav_barrier(&self) {
        let barrier = D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING | D3D12_BARRIER_SYNC_RAYTRACING,
            SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING | D3D12_BARRIER_SYNC_RAYTRACING,
            AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
        };
        let group = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &barrier },
        };
        // SAFETY: `self.list` is open and `barrier` lives for this call.
        unsafe { self.list.Barrier(&[group]) };
    }

    /// Emits a full Acceleration-Structure build/copy + compute/copy Enhanced Barrier
    /// (`BUILD_RAYTRACING_ACCELERATION_STRUCTURE` + `COPY_RAYTRACING_ACCELERATION_STRUCTURE`
    /// + `ALL` memory) required around `BuildRaytracingAccelerationStructure` / `CopyRaytracingAccelerationStructure`
    /// (legacy UAV/buffer barriers do NOT sync AS builds under Enhanced Barriers!).
    pub(crate) fn as_build_barrier(&self) {
        let structures = D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_ALL,
            SyncAfter: D3D12_BARRIER_SYNC_ALL,
            AccessBefore: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE
                | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ
                | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
                | D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
            AccessAfter: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE
                | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ
                | D3D12_BARRIER_ACCESS_UNORDERED_ACCESS
                | D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
        };
        let memory = D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_ALL,
            SyncAfter: D3D12_BARRIER_SYNC_ALL,
            AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
            AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
        };
        let all = [memory, structures];
        let group = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: all.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: all.as_ptr() },
        };
        // SAFETY: `self.list` is open and `all` lives for this call.
        unsafe { self.list.Barrier(&[group]) };
    }

    /// Emits a full copy+compute+raytracing memory barrier via Enhanced Barriers.
    pub(crate) fn memory_barrier(&self) {
        let barrier = D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_ALL,
            SyncAfter: D3D12_BARRIER_SYNC_ALL,
            AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
            AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
        };
        let group = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &barrier },
        };
        // SAFETY: `self.list` is open and `barrier` lives for this call.
        unsafe { self.list.Barrier(&[group]) };
    }
}

impl<'a> Drop for V2List<'a> {
    #[inline]
    fn drop(&mut self) {
        gpu_prof::finish_list(self);
    }
}

/// Maps a legacy `D3D12_RESOURCE_STATES` mask to Enhanced Barrier `(sync, access, layout)`.
///
/// Native Darner keeps every engine texture at `Layout::Home` (`D3D12_BARRIER_LAYOUT_COMMON`)
/// across `Recorder::aside` and for SRV/copy reads inside `Recorder::dispatch`, and every
/// internal `rtxpt_v2` texture is created in `D3D12_BARRIER_LAYOUT_COMMON` via
/// `CreateCommittedResource3`. Keeping `D3D12_BARRIER_LAYOUT_COMMON` here preserves 100% exact
/// GPU sync + cache-flush semantics with zero layout-mismatch hazards on Native!
fn state_to_enhanced(
    state: D3D12_RESOURCE_STATES,
) -> (D3D12_BARRIER_SYNC, D3D12_BARRIER_ACCESS, D3D12_BARRIER_LAYOUT) {
    let bits = state.0;
    if bits == D3D12_RESOURCE_STATE_UNORDERED_ACCESS.0 {
        (
            D3D12_BARRIER_SYNC_ALL_SHADING | D3D12_BARRIER_SYNC_CLEAR_UNORDERED_ACCESS_VIEW,
            D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            D3D12_BARRIER_LAYOUT_UNORDERED_ACCESS,
        )
    } else if bits == D3D12_RESOURCE_STATE_COPY_DEST.0 {
        (
            D3D12_BARRIER_SYNC_COPY,
            D3D12_BARRIER_ACCESS_COPY_DEST,
            D3D12_BARRIER_LAYOUT_COMMON,
        )
    } else if bits == D3D12_RESOURCE_STATE_COPY_SOURCE.0 {
        (
            D3D12_BARRIER_SYNC_COPY,
            D3D12_BARRIER_ACCESS_COPY_SOURCE,
            D3D12_BARRIER_LAYOUT_COMMON,
        )
    } else if bits == D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0 {
        // Compute/raytracing only — never emit `ALL_SHADING` (which includes Pixel/Vertex sync bits
        // and is invalid on `D3D12_COMMAND_LIST_TYPE_COMPUTE` queues).
        (
            D3D12_BARRIER_SYNC_COMPUTE_SHADING | D3D12_BARRIER_SYNC_RAYTRACING,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
            D3D12_BARRIER_LAYOUT_COMMON,
        )
    } else if (bits
        & (D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0
            | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0))
        != 0
    {
        (
            D3D12_BARRIER_SYNC_ALL_SHADING,
            D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
            D3D12_BARRIER_LAYOUT_COMMON,
        )
    } else if bits == D3D12_RESOURCE_STATE_RENDER_TARGET.0 {
        (
            D3D12_BARRIER_SYNC_RENDER_TARGET,
            D3D12_BARRIER_ACCESS_RENDER_TARGET,
            D3D12_BARRIER_LAYOUT_RENDER_TARGET,
        )
    } else {
        (
            D3D12_BARRIER_SYNC_ALL,
            D3D12_BARRIER_ACCESS_COMMON,
            D3D12_BARRIER_LAYOUT_COMMON,
        )
    }
}

/// Enhanced Barrier replacement for Classic `crate::host::transition`.
///
/// Works safely on BOTH `CreateCommittedResource3` engine textures and `CreateCommittedResource`
/// internal buffers/textures (never calls legacy `ResourceBarrier`, obeying Trap 1).
pub(crate) fn transition(
    list: &V2List<'_>,
    res: &ID3D12Resource,
    from: D3D12_RESOURCE_STATES,
    to: D3D12_RESOURCE_STATES,
) {
    if from == to && from != D3D12_RESOURCE_STATE_UNORDERED_ACCESS {
        return;
    }
    // SAFETY: `res` is a live COM object.
    let dim = unsafe { res.GetDesc().Dimension };
    let (sb, ab, lb) = state_to_enhanced(from);
    let (sa, aa, la) = state_to_enhanced(to);
    if dim == D3D12_RESOURCE_DIMENSION_BUFFER {
        let barrier = D3D12_BUFFER_BARRIER {
            SyncBefore: sb,
            SyncAfter: sa,
            AccessBefore: ab,
            AccessAfter: aa,
            // SAFETY: `res` stays alive for the `Barrier` call; no refcount transfer.
            pResource: unsafe { std::mem::transmute_copy(res) },
            Offset: 0,
            Size: u64::MAX,
        };
        let group = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_BUFFER,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: &barrier },
        };
        // SAFETY: `list` is open and `barrier` is valid for this call.
        unsafe { list.raw().Barrier(&[group]) };
    } else {
        let barrier = D3D12_TEXTURE_BARRIER {
            SyncBefore: sb,
            SyncAfter: sa,
            AccessBefore: ab,
            AccessAfter: aa,
            LayoutBefore: lb,
            LayoutAfter: la,
            // SAFETY: `res` stays alive for the `Barrier` call; no refcount transfer.
            pResource: unsafe { std::mem::transmute_copy(res) },
            Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE {
                IndexOrFirstMipLevel: u32::MAX,
                ..Default::default()
            },
            Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
        };
        let group = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: &barrier },
        };
        // SAFETY: `list` is open and `barrier` is valid for this call.
        unsafe { list.raw().Barrier(&[group]) };
    }
}

/// Creates a 2D texture using `CreateCommittedResource3` in an Enhanced-Barrier layout matching
/// `initial_state` (`UNORDERED_ACCESS` -> `LAYOUT_UNORDERED_ACCESS`, otherwise `LAYOUT_COMMON`).
pub(crate) fn create_tex2d_enhanced_with_layout(
    device: &ID3D12Device,
    desc: &D3D12_RESOURCE_DESC,
    initial_state: D3D12_RESOURCE_STATES,
    name: &str,
) -> Result<ID3D12Resource, String> {
    let (_, _, init_layout) = state_to_enhanced(initial_state);
    let d1 = D3D12_RESOURCE_DESC1 {
        Dimension: desc.Dimension,
        Alignment: desc.Alignment,
        Width: desc.Width,
        Height: desc.Height,
        DepthOrArraySize: desc.DepthOrArraySize,
        MipLevels: desc.MipLevels,
        Format: desc.Format,
        SampleDesc: desc.SampleDesc,
        Layout: desc.Layout,
        Flags: desc.Flags,
        SamplerFeedbackMipRegion: D3D12_MIP_REGION::default(),
    };
    let hp = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let dev10: ID3D12Device10 = device
        .cast()
        .map_err(|e| format!("{name}: ID3D12Device10 cast failed: {e}"))?;
    let mut res: Option<ID3D12Resource> = None;
    // SAFETY: `dev10` is live and `d1` is valid.
    unsafe {
        dev10
            .CreateCommittedResource3(
                &hp,
                D3D12_HEAP_FLAG_NONE,
                &d1,
                init_layout,
                None,
                None,
                None,
                &mut res,
            )
            .map_err(|e| format!("{name}: CreateCommittedResource3 failed: {e}"))?;
    }
    let res = res.ok_or_else(|| format!("{name}: CreateCommittedResource3 returned None"))?;
    set_res_name(&res, || name.to_owned());
    Ok(res)
}

/// Creates a 2D texture using `CreateCommittedResource3` in `D3D12_BARRIER_LAYOUT_COMMON`
/// so it matches Native's Enhanced Barrier contract 100%.
pub(crate) fn create_tex2d_enhanced(
    device: &ID3D12Device,
    desc: &D3D12_RESOURCE_DESC,
    name: &str,
) -> Result<ID3D12Resource, String> {
    create_tex2d_enhanced_with_layout(device, desc, D3D12_RESOURCE_STATE_COMMON, name)
}

// ---------------------------------------------------------------------------
// Fixed RTXPT v2 Descriptor Slice inside `Views::seen` (`V2Heap`)
// ---------------------------------------------------------------------------

static V2_HEAP_NEXT: AtomicU32 = AtomicU32::new(views::RTXPT_V2_BASE);

/// Wrapper around Native's single persistent shader-visible `Views::seen` heap.
#[derive(Clone, Copy)]
pub(crate) struct V2Heap<'a> {
    views: &'a Views,
}

impl<'a> V2Heap<'a> {
    #[inline]
    pub(crate) fn new(views: &'a Views) -> Self {
        Self { views }
    }

    /// Permanently allocates `count` contiguous descriptor slots inside `RTXPT_V2_BASE..SLOTS`.
    pub(crate) fn alloc(&self, count: u32) -> Option<u32> {
        let mut cur = V2_HEAP_NEXT.load(Ordering::Relaxed);
        loop {
            let next = cur.checked_add(count)?;
            if next > views::SLOTS {
                return None;
            }
            match V2_HEAP_NEXT.compare_exchange_weak(cur, next, Ordering::AcqRel, Ordering::Relaxed)
            {
                Ok(_) => return Some(cur),
                Err(actual) => cur = actual,
            }
        }
    }

    #[inline]
    pub(crate) fn dynamic(&self, count: u32) -> Option<u32> {
        self.alloc(count)
    }

    #[inline]
    pub(crate) fn release(&self, _slot: u32, _count: u32) {}

    #[inline]
    pub(crate) fn cpu(&self, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        self.views.seen_cpu(slot)
    }

    #[inline]
    pub(crate) fn plain_cpu(&self, slot: u32) -> D3D12_CPU_DESCRIPTOR_HANDLE {
        self.views.plain_cpu(slot)
    }

    #[inline]
    pub(crate) fn gpu(&self, slot: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        self.views.seen_gpu(slot)
    }

    #[inline]
    pub(crate) fn gpu_handle(&self, slot: u32) -> D3D12_GPU_DESCRIPTOR_HANDLE {
        self.views.seen_gpu(slot)
    }

    #[inline]
    pub(crate) fn raw(&self) -> &ID3D12DescriptorHeap {
        self.views.seen_heap()
    }

    #[inline]
    pub(crate) fn shader_visible(&self) -> &ID3D12DescriptorHeap {
        self.views.seen_heap()
    }

    #[inline]
    pub(crate) fn samplers(&self) -> &ID3D12DescriptorHeap {
        self.views.samplers_heap()
    }

    #[inline]
    pub(crate) fn sampler_heap(&self) -> &ID3D12DescriptorHeap {
        self.views.samplers_heap()
    }

    #[inline]
    pub(crate) fn capacity(&self) -> u32 {
        views::SLOTS
    }

    #[inline]
    pub(crate) fn count(&self) -> u32 {
        views::SLOTS
    }

    #[inline]
    pub(crate) fn view_shifts(&self) -> &ID3D12Resource {
        self.views.shifts_resource()
    }

    #[inline]
    pub(crate) fn shifts_buffer(&self) -> Option<&ID3D12Resource> {
        Some(self.views.shifts_resource())
    }
}

// ---------------------------------------------------------------------------
// GPU Buffer Zero-Clear Helper (replaces `crate::ambient::clear_buffer_to_zero`)
// ---------------------------------------------------------------------------

static ZERO_SRC: OnceLock<Mutex<Option<ID3D12Resource>>> = OnceLock::new();

/// Clears a default-heap GPU buffer to zero via `CopyBufferRegion` from a persistent zero upload buffer.
pub(crate) fn clear_buffer_to_zero(list: &V2List<'_>, dst: &ID3D12Resource, bytes: u64) {
    if bytes == 0 {
        return;
    }
    let chunk = bytes.min(4 * 1024 * 1024);
    let slot = ZERO_SRC.get_or_init(|| Mutex::new(None));
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    let need_alloc = match guard.as_ref() {
        // SAFETY: `r` is a live buffer resource.
        Some(r) => unsafe { r.GetDesc().Width < chunk },
        None => true,
    };
    if need_alloc {
        let hp = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: chunk.next_multiple_of(256),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buf: Option<ID3D12Resource> = None;
        // SAFETY: upload heap buffer zeroed via `Map`.
        unsafe {
            if list
                .device()
                .CreateCommittedResource(
                    &hp,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut buf,
                )
                .is_ok()
                && let Some(b) = buf
            {
                let mut ptr = std::ptr::null_mut();
                if b.Map(0, None, Some(&mut ptr)).is_ok() {
                    std::ptr::write_bytes(ptr.cast::<u8>(), 0, desc.Width as usize);
                    b.Unmap(0, None);
                }
                *guard = Some(b);
            }
        }
    }
    let Some(src) = guard.as_ref() else { return };
    list.keep(src);
    transition(
        list,
        dst,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_COPY_DEST,
    );
    let mut off = 0u64;
    while off < bytes {
        let n = (bytes - off).min(chunk);
        // SAFETY: `dst` and `src` are live buffers with `off + n <= bytes`.
        unsafe { list.raw().CopyBufferRegion(dst, off, src, 0, n) };
        off += n;
    }
    transition(
        list,
        dst,
        D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    );
}

/// Zeroes a small byte range `[offset .. offset + bytes)` of a GPU buffer via GPU copy from the
/// persistent zero upload buffer (avoiding illegal CPU writes to `D3D12_HEAP_TYPE_READBACK`).
pub(crate) fn zero_buffer_range(list: &V2List<'_>, dst: &ID3D12Resource, offset: u64, bytes: u64) {
    if bytes == 0 {
        return;
    }
    let chunk = bytes.min(4 * 1024 * 1024);
    let slot = ZERO_SRC.get_or_init(|| Mutex::new(None));
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    let need_alloc = match guard.as_ref() {
        // SAFETY: `r` is a live buffer resource.
        Some(r) => unsafe { r.GetDesc().Width < chunk },
        None => true,
    };
    if need_alloc {
        let hp = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: chunk.next_multiple_of(256),
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut buf: Option<ID3D12Resource> = None;
        // SAFETY: upload heap buffer zeroed via `Map`.
        unsafe {
            if list
                .device()
                .CreateCommittedResource(
                    &hp,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_GENERIC_READ,
                    None,
                    &mut buf,
                )
                .is_ok()
                && let Some(b) = buf
            {
                let mut ptr = std::ptr::null_mut();
                if b.Map(0, None, Some(&mut ptr)).is_ok() {
                    std::ptr::write_bytes(ptr.cast::<u8>(), 0, desc.Width as usize);
                    b.Unmap(0, None);
                }
                *guard = Some(b);
            }
        }
    }
    let Some(src) = guard.as_ref() else { return };
    list.keep(src);
    // SAFETY: `dst` and `src` are live buffers with valid ranges.
    unsafe { list.raw().CopyBufferRegion(dst, offset, src, 0, chunk) };
}

// ---------------------------------------------------------------------------
// Live Texture Registry (`tex.id as u64 -> Arc<Tex>`) + GBuffer MRT6 + View
// ---------------------------------------------------------------------------

#[derive(Default)]
struct TexStore {
    by_id: HashMap<u64, Arc<Tex>>,
    order: VecDeque<u64>,
}

static TEX_STORE: OnceLock<Mutex<TexStore>> = OnceLock::new();

fn tex_store() -> &'static Mutex<TexStore> {
    TEX_STORE.get_or_init(|| Mutex::new(TexStore::default()))
}

/// Registers an engine `Arc<Tex>` and returns its stable `u64` handle (`tex.id as u64`).
pub(crate) fn register_tex(tex: &Arc<Tex>) -> u64 {
    let id = u64::from(tex.id);
    if id == 0 {
        return 0;
    }
    let mut s = tex_store().lock().unwrap_or_else(|e| e.into_inner());
    if !s.by_id.contains_key(&id) {
        s.order.push_back(id);
        while s.order.len() > 256 {
            if let Some(old) = s.order.pop_front() {
                s.by_id.remove(&old);
            }
        }
    }
    s.by_id.insert(id, tex.clone());
    id
}

/// Looks up a previously registered engine `Arc<Tex>` by handle.
pub(crate) fn lookup_tex(handle: u64) -> Option<Arc<Tex>> {
    if handle == 0 {
        return None;
    }
    tex_store()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .by_id
        .get(&handle)
        .cloned()
}

/// Latest 6-MRT G-buffer capture from `rr::targets` (`[gbuf0..2, extra3, extra4, wetness]` + `depth`).
#[derive(Clone)]
pub(crate) struct NativeGbufMrt6 {
    pub(crate) frame: u64,
    pub(crate) depth_id: u64,
    pub(crate) size: [u32; 2],
    pub(crate) slots: [Arc<Tex>; 6],
    pub(crate) depth: Arc<Tex>,
}

static LATEST_GBUF: OnceLock<Mutex<VecDeque<NativeGbufMrt6>>> = OnceLock::new();

pub(crate) fn note_gbuffer_mrt6(depth: &Arc<Tex>, all: &[Arc<Tex>; 6], frame: u64) {
    let depth_id = register_tex(depth);
    for t in all {
        register_tex(t);
    }
    let entry = NativeGbufMrt6 {
        frame,
        depth_id,
        size: [depth.title.width as u32, depth.title.height],
        slots: all.clone(),
        depth: depth.clone(),
    };
    let q = LATEST_GBUF.get_or_init(|| Mutex::new(VecDeque::new()));
    let mut g = q.lock().unwrap_or_else(|e| e.into_inner());
    g.retain(|e| e.depth_id != depth_id);
    while g.len() >= 16 {
        g.pop_front();
    }
    g.push_back(entry);
}

pub(crate) fn latest_gbuffer_mrt6(depth_id: u64) -> Option<NativeGbufMrt6> {
    let q = LATEST_GBUF.get_or_init(|| Mutex::new(VecDeque::new()));
    let g = q.lock().unwrap_or_else(|e| e.into_inner());
    if depth_id != 0
        && let Some(hit) = g.iter().rev().find(|e| e.depth_id == depth_id)
    {
        return Some(hit.clone());
    }
    g.back().cloned()
}

/// Returns the most recent 6-MRT G-buffer capture whose `GBuffer0` matches `g0_id` and `render`
/// size (1:1 parity with Classic `latest_depth_title_for_gbuf0`, preventing planar mirror or
/// secondary G-buffer passes from hijacking Stage 3's depth buffer).
pub(crate) fn latest_gbuffer_mrt6_for_gbuf0(g0_id: u32, render: [u32; 2]) -> Option<NativeGbufMrt6> {
    let q = LATEST_GBUF.get_or_init(|| Mutex::new(VecDeque::new()));
    let g = q.lock().unwrap_or_else(|e| e.into_inner());
    g.iter()
        .rev()
        .find(|e| e.slots[0].id == g0_id && e.size == render)
        .cloned()
}

/// Returns the most recent 6-MRT G-buffer capture matching `render` size.
pub(crate) fn latest_gbuffer_mrt6_for_size(render: [u32; 2]) -> Option<NativeGbufMrt6> {
    let q = LATEST_GBUF.get_or_init(|| Mutex::new(VecDeque::new()));
    let g = q.lock().unwrap_or_else(|e| e.into_inner());
    g.iter().rev().find(|e| e.size == render).cloned()
}

/// Latest 480-byte GTA VI camera CBV captured by `rr::tell_of_rays`.
#[derive(Clone)]
pub(crate) struct NativeCamSnap {
    pub(crate) frame: u64,
    pub(crate) depth_id: u64,
    pub(crate) drawn: bool,
    pub(crate) bytes: [u8; 480],
}

static LATEST_CAM: OnceLock<Mutex<VecDeque<NativeCamSnap>>> = OnceLock::new();

pub(crate) fn note_camera_bytes(depth_id: u64, drawn: bool, bytes: [u8; 480], frame: u64) {
    let q = LATEST_CAM.get_or_init(|| Mutex::new(VecDeque::new()));
    let mut g = q.lock().unwrap_or_else(|e| e.into_inner());
    while g.len() >= 32 {
        g.pop_front();
    }
    g.push_back(NativeCamSnap {
        frame,
        depth_id,
        drawn,
        bytes,
    });
}

pub(crate) fn latest_camera_bytes(depth_id: u64) -> Option<[u8; 480]> {
    let q = LATEST_CAM.get_or_init(|| Mutex::new(VecDeque::new()));
    let g = q.lock().unwrap_or_else(|e| e.into_inner());
    if depth_id != 0 {
        if let Some(hit) = g.iter().rev().find(|e| e.depth_id == depth_id && e.drawn) {
            return Some(hit.bytes);
        }
        if let Some(hit) = g.iter().rev().find(|e| e.depth_id == depth_id) {
            return Some(hit.bytes);
        }
    }
    g.iter()
        .rev()
        .find(|e| e.drawn)
        .or_else(|| g.back())
        .map(|e| e.bytes)
}

// ---------------------------------------------------------------------------
// Native TLAS / Far-TLAS Tracker (replaces `crate::rt::*`)
// ---------------------------------------------------------------------------

pub(crate) mod tlas {
    use super::*;

    #[derive(Default)]
    struct State {
        by_va: HashMap<u64, TlasSnapshot>,
        latest_near: Option<TlasSnapshot>,
        hero_va: u64,
        far_va: u64,
    }

    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    static HERO_VA_ATOMIC: AtomicU64 = AtomicU64::new(0);
    static FAR_VA_ATOMIC: AtomicU64 = AtomicU64::new(0);
    static BOTTOMS_GEN: AtomicU64 = AtomicU64::new(1);

    fn state() -> &'static Mutex<State> {
        STATE.get_or_init(|| Mutex::new(State::default()))
    }

    /// Called from `structures.rs::Recorder::finish` after every `TOP` (TLAS) build.
    pub(crate) fn on_tlas_build_named(
        r: &Renderer,
        list_name: u64,
        gpu_va: u64,
        instance_count: u32,
        title_instances: u64,
        pool_place: u32,
    ) {
        if gpu_va == 0 || instance_count == 0 {
            return;
        }
        let instance_descs = if title_instances != 0 {
            let addr = r.space.title_address(title_instances);
            r.space.place_of_any(addr).map(|(res, off)| BufferSlice {
                resource: res.clone(),
                offset: off,
                size: u64::from(instance_count) * 64,
            })
        } else {
            None
        };
        let pool_res = r.rays.pool_resource().clone();
        let offsets = (pool_place != u32::MAX).then_some((u64::from(pool_place), u64::from(instance_count) * 4));
        let snap = TlasSnapshot {
            gpu_va,
            tlas_gpu: gpu_va,
            title_dest: gpu_va,
            instance_count,
            instance_descs,
            positions_pool: Some(pool_res),
            instance_offsets: offsets,
            instance_offsets_bytes: u64::from(pool_place),
        };
        if list_name != 0 {
            super::super::frame_inputs::stage_list_tlas(list_name, snap.clone());
            // Only bootstrap `STATE` if this VA has never been seen yet; otherwise wait for
            // `on_list_submit` to commit in exact GPU submission order!
            let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
            if !s.by_va.contains_key(&gpu_va) {
                s.by_va.insert(gpu_va, snap.clone());
                let hero = HERO_VA_ATOMIC.load(Ordering::Relaxed);
                let far = FAR_VA_ATOMIC.load(Ordering::Relaxed);
                if hero == gpu_va || (hero == 0 && gpu_va != far && instance_count >= 16) {
                    s.latest_near = Some(snap);
                }
            }
            return;
        }
        commit_submitted_tlas(snap);
    }

    pub(crate) fn commit_submitted_tlas(snap: TlasSnapshot) {
        let gpu_va = snap.gpu_va;
        let instance_count = snap.instance_count;
        let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
        s.by_va.insert(gpu_va, snap.clone());
        let hero = HERO_VA_ATOMIC.load(Ordering::Relaxed);
        let far = FAR_VA_ATOMIC.load(Ordering::Relaxed);
        if hero == gpu_va || (hero == 0 && gpu_va != far && instance_count >= 16) {
            s.latest_near = Some(snap);
        }
    }

    /// Marks `gpu_va` as GTA VI's Near `SceneBVH` (called when reflections/RTGI/sun trace binds it).
    pub(crate) fn note_hero_tlas(gpu_va: u64) {
        if gpu_va == 0 {
            return;
        }
        HERO_VA_ATOMIC.store(gpu_va, Ordering::Relaxed);
        crate::render::rr::note_object_scene(gpu_va);
        let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
        s.hero_va = gpu_va;
        if let Some(snap) = s.by_va.get(&gpu_va).cloned() {
            s.latest_near = Some(snap);
        }
    }

    /// Marks `gpu_va` as GTA VI's 10 km `FarSceneBVH` (called when `6d7fe774` binds view 0).
    pub(crate) fn note_far_tlas(gpu_va: u64) {
        if gpu_va == 0 {
            return;
        }
        FAR_VA_ATOMIC.store(gpu_va, Ordering::Relaxed);
        let mut s = state().lock().unwrap_or_else(|e| e.into_inner());
        s.far_va = gpu_va;
    }

    pub(crate) fn latest_top_level() -> Option<TlasSnapshot> {
        let s = state().lock().unwrap_or_else(|e| e.into_inner());
        if s.hero_va != 0
            && let Some(snap) = s.by_va.get(&s.hero_va)
        {
            return Some(snap.clone());
        }
        s.latest_near.clone()
    }

    /// Returns true if `gpu_va` is GTA VI's Near `SceneBVH` (whose `inst_contrib` indexes `t_RageRouting`),
    /// excluding `FarSceneBVH` and tiny secondary enclosure TLASes.
    #[inline]
    pub(crate) fn is_near_tlas(gpu_va: u64, instance_count: u32) -> bool {
        if gpu_va == 0 || instance_count == 0 {
            return false;
        }
        let hero = HERO_VA_ATOMIC.load(Ordering::Relaxed);
        let far = FAR_VA_ATOMIC.load(Ordering::Relaxed);
        hero == gpu_va || (hero == 0 && gpu_va != far && instance_count >= 256)
    }

    pub(crate) fn latest_far_top_level_gpu() -> Option<u64> {
        let va = FAR_VA_ATOMIC.load(Ordering::Relaxed);
        (va != 0).then_some(va)
    }

    pub(crate) fn has_far_top_level() -> bool {
        FAR_VA_ATOMIC.load(Ordering::Relaxed) != 0
    }

    pub(crate) fn hero_tlas_dest() -> u64 {
        HERO_VA_ATOMIC.load(Ordering::Relaxed)
    }

    pub(crate) fn bump_bottoms_for_mode_switch() {
        BOTTOMS_GEN.fetch_add(1, Ordering::AcqRel);
    }

    pub(crate) fn bottoms_generation() -> u64 {
        BOTTOMS_GEN.load(Ordering::Acquire)
    }

    static OMM_TABLE: OnceLock<Mutex<Option<Arc<crate::render::rays::OmmOverrideTable>>>> =
        OnceLock::new();

    pub(crate) fn register_omm_table(table: Arc<crate::render::rays::OmmOverrideTable>) {
        let m = OMM_TABLE.get_or_init(|| Mutex::new(None));
        *m.lock().unwrap_or_else(|e| e.into_inner()) = Some(table);
    }

    /// Checks whether `title_blas_va` is still live with the exact same `pool_gpu` slice.
    pub(crate) fn is_omm_blas_live(title_blas_va: u64, pool_gpu: u64) -> bool {
        let Some(m) = OMM_TABLE.get() else { return false };
        let tbl = m.lock().unwrap_or_else(|e| e.into_inner()).clone();
        tbl.is_some_and(|t| t.is_live(title_blas_va, pool_gpu))
    }

    /// Installs a baked DXR 1.2 Hardware OMM replacement BLAS into `Rays`'s GPU override table,
    /// verifying atomically that `title_blas_va` still owns `expected_pool_gpu`.
    pub(crate) fn install_omm_blas(
        title_blas_va: u64,
        expected_pool_gpu: u64,
        omm_blas_res: ID3D12Resource,
        omm_blas_gpu: u64,
        omm_array_res: ID3D12Resource,
    ) -> bool {
        let Some(m) = OMM_TABLE.get() else { return false };
        let tbl = m.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let Some(tbl) = tbl else { return false };
        if tbl.install(title_blas_va, expected_pool_gpu, omm_blas_res, omm_blas_gpu, omm_array_res) {
            BOTTOMS_GEN.fetch_add(1, Ordering::AcqRel);
            true
        } else {
            false
        }
    }
}

/// Called once per frame from `render/hooks.rs::frame_ends`.
pub(crate) fn on_frame_end() {
    gpu_prof::on_frame_end();
    super::commit_pending_profile();
}

/// Returns true for sRGB DXGI texture formats (RGBA8_SRGB, BC1/2/3/7_SRGB, BGRA8_SRGB).
pub(crate) fn is_srgb_dxgi_format(fmt: u32) -> bool {
    matches!(fmt, 29 | 72 | 75 | 78 | 91 | 93 | 99)
}

/// Reads the DXGI format of a live Native 32-byte view record (`records::TAG == "vwPC"`).
///
/// # Safety
/// `desc_ptr` must point to a valid 32-byte title descriptor record.
pub(crate) unsafe fn shader_view_dxgi_format(desc_ptr: u64) -> Option<u32> {
    if desc_ptr < 0x1_0000 || (desc_ptr & 3) != 0 {
        return None;
    }
    // SAFETY: caller's contract.
    let w = unsafe { *(desc_ptr as *const [u32; 8]) };
    if w[0] != crate::render::records::TAG {
        return None;
    }
    let kind = w[1] & 7;
    let described = (w[1] & (1 << 3)) != 0;
    match kind {
        2 => {
            // `records::SHADER`
            if described {
                let fmt = crate::render::decode::pc_format(w[4] & 0xFF);
                if fmt != 0 {
                    return Some(fmt);
                }
            }
            let obj = (u64::from(w[2]) | (u64::from(w[3] & 0xFFFF) << 32)) as usize;
            match crate::render::resources::what(obj) {
                Some(crate::render::resources::What::Texture { desc, .. }) if desc[8] != 0 => {
                    Some(crate::render::decode::pc_format(desc[8]))
                }
                _ => None,
            }
        }
        4 => {
            // `records::PLACED_SHADER`: `w[2..3]` is a folded memory VA/mip-handle (NOT a Resource*),
            // and `w[3] >> 16` indexes `Views::shapes` where `shape[8]` holds the texture DXGI format!
            if described {
                let fmt = crate::render::decode::pc_format(w[4] & 0xFF);
                if fmt != 0 {
                    return Some(fmt);
                }
            }
            crate::render::views::Views::latest_shape_format((w[3] >> 16) as usize)
        }
        _ => None,
    }
}

/// Returns true for DXGI texture formats that carry multi-bit alpha (BC2/BC3/BC7/RGBA8/RGBA16F/etc.).
pub(crate) fn has_multi_bit_alpha_dxgi_format(fmt: u32) -> bool {
    matches!(
        fmt,
        1..=4
            | 9..=14
            | 27..=32
            | 73..=78
            | 87..=88
            | 90..=93
            | 97..=99
    )
}

/// Per-subpass GPU timestamp profiler (`DARNER_RTXPT_V2_GPU_PROF=1`, zero cost when off).
pub(crate) mod gpu_prof {
    use super::*;
    use std::collections::BTreeMap;

    const RINGS: usize = 6;
    const SLOTS_PER_RING: usize = 128;
    const TOTAL_SLOTS: u32 = (RINGS * SLOTS_PER_RING) as u32;

    struct Span {
        slots: Vec<usize>,
        labels: Vec<&'static str>,
    }

    struct RingData {
        next_slot: usize,
        spans: Vec<Span>,
        profile_gen: u64,
    }

    struct ActiveList {
        ring: usize,
        slots: Vec<usize>,
        labels: Vec<&'static str>,
    }

    struct State {
        heap: ID3D12QueryHeap,
        rb: ID3D12Resource,
        rb_ptr: *const u64,
        ticks_per_ms: f64,
        cur_ring: usize,
        rings: [RingData; RINGS],
        active_lists: HashMap<u64, ActiveList>,
        accum: BTreeMap<&'static str, (f64, u64)>,
        accum_frames: u64,
        accum_gen: u64,
    }

    // SAFETY: synchronized behind `STATE` mutex.
    unsafe impl Send for State {}

    static STATE: OnceLock<Mutex<Option<State>>> = OnceLock::new();

    #[inline]
    pub(crate) fn enabled() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| {
            std::env::var("DARNER_RTXPT_V2_GPU_PROF")
                .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "on"))
        })
    }

    fn init_state(device: &ID3D12Device) -> Option<State> {
        let qdesc = D3D12_QUERY_HEAP_DESC {
            Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
            Count: TOTAL_SLOTS,
            NodeMask: 0,
        };
        let hp = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let bdesc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: u64::from(TOTAL_SLOTS) * 8,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        // SAFETY: plain D3D12 query heap, readback buffer, and queue frequency query.
        unsafe {
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).ok()?;
            let freq = queue.GetTimestampFrequency().ok()? as f64;
            if freq <= 0.0 {
                return None;
            }
            let mut heap: Option<ID3D12QueryHeap> = None;
            device.CreateQueryHeap(&qdesc, &mut heap).ok()?;
            let heap = heap?;
            let mut rb: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(
                    &hp,
                    D3D12_HEAP_FLAG_NONE,
                    &bdesc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut rb,
                )
                .ok()?;
            let rb = rb?;
            let mut ptr = std::ptr::null_mut();
            rb.Map(0, None, Some(&mut ptr)).ok()?;
            Some(State {
                heap,
                rb,
                rb_ptr: ptr.cast::<u64>(),
                ticks_per_ms: freq / 1000.0,
                cur_ring: 0,
                rings: std::array::from_fn(|_| RingData {
                    next_slot: 0,
                    spans: Vec::new(),
                    profile_gen: 0,
                }),
                active_lists: HashMap::new(),
                accum: BTreeMap::new(),
                accum_frames: 0,
                accum_gen: 0,
            })
        }
    }

    pub(crate) fn mark(list: &V2List<'_>, label: &'static str) {
        if !enabled() {
            return;
        }
        let m = STATE.get_or_init(|| Mutex::new(None));
        let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
        if g.is_none() {
            *g = init_state(list.device());
        }
        let Some(s) = g.as_mut() else { return };
        let lid = list.id();
        let ring = s.active_lists.get(&lid).map_or(s.cur_ring, |a| a.ring);
        let next = s.rings[ring].next_slot;
        // Reserve 1 slot for closing timestamp when this list finishes.
        if next + 2 > SLOTS_PER_RING {
            return;
        }
        let qidx = (ring * SLOTS_PER_RING + next) as u32;
        // SAFETY: open command list and valid timestamp query index.
        unsafe {
            list.raw()
                .EndQuery(&s.heap, D3D12_QUERY_TYPE_TIMESTAMP, qidx);
        }
        s.rings[ring].next_slot = next + 1;
        s.rings[ring].profile_gen = crate::render::rtxpt_v2::config_generation();
        let entry = s.active_lists.entry(lid).or_insert_with(|| ActiveList {
            ring,
            slots: Vec::with_capacity(20),
            labels: Vec::with_capacity(20),
        });
        entry.slots.push(next);
        entry.labels.push(label);
    }

    pub(crate) fn finish_list(list: &V2List<'_>) {
        if !enabled() {
            return;
        }
        let Some(m) = STATE.get() else { return };
        let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
        let Some(s) = g.as_mut() else { return };
        let Some(mut active) = s.active_lists.remove(&list.id()) else {
            return;
        };
        if active.labels.is_empty() {
            return;
        }
        let ring = active.ring;
        let end_slot = s.rings[ring].next_slot;
        if end_slot >= SLOTS_PER_RING {
            return;
        }
        let base = ring * SLOTS_PER_RING;
        let q_end = (base + end_slot) as u32;
        // SAFETY: open command list, valid query index, persistent readback buffer.
        unsafe {
            list.raw()
                .EndQuery(&s.heap, D3D12_QUERY_TYPE_TIMESTAMP, q_end);
        }
        s.rings[ring].next_slot = end_slot + 1;
        active.slots.push(end_slot);
        // Resolve each contiguous run of slots (usually 1 run; handles interleaved multi-thread lists cleanly!).
        let mut run_start = 0usize;
        while run_start < active.slots.len() {
            let mut run_end = run_start;
            while run_end + 1 < active.slots.len()
                && active.slots[run_end + 1] == active.slots[run_end] + 1
            {
                run_end += 1;
            }
            let first = (base + active.slots[run_start]) as u32;
            let count = (run_end - run_start + 1) as u32;
            // SAFETY: open command list, valid query range, persistent readback buffer.
            unsafe {
                list.raw().ResolveQueryData(
                    &s.heap,
                    D3D12_QUERY_TYPE_TIMESTAMP,
                    first,
                    count,
                    &s.rb,
                    u64::from(first) * 8,
                );
            }
            run_start = run_end + 1;
        }
        s.rings[ring].spans.push(Span {
            slots: active.slots,
            labels: active.labels,
        });
    }

    fn flush_report(s: &mut State) {
        if s.accum_frames == 0 || s.accum.is_empty() {
            return;
        }
        let f = s.accum_frames as f64;
        let mut rows: Vec<(&'static str, f64, f64)> = s
            .accum
            .iter()
            .map(|(&k, &(ms, cnt))| (k.strip_prefix("layer: RTXPT v2 ").unwrap_or(k), ms / f, cnt as f64 / f))
            .collect();
        rows.sort_by(|a, b| b.1.total_cmp(&a.1));
        let total: f64 = rows.iter().map(|r| r.1).sum();
        let parts: Vec<String> = rows
            .iter()
            .map(|(name, ms, calls)| {
                if (*calls - 1.0).abs() > 0.15 {
                    format!("{name}={ms:.2}ms({calls:.1}x)")
                } else {
                    format!("{name}={ms:.2}ms")
                }
            })
            .collect();
        tracing::info!(
            frames = s.accum_frames,
            gen = s.accum_gen,
            total_ms = format_args!("{total:.2}"),
            breakdown = parts.join(" | "),
            "RTXPT v2 GPU per-pass timings"
        );
        s.accum.clear();
        s.accum_frames = 0;
    }

    pub(crate) fn on_frame_end() {
        if !enabled() {
            return;
        }
        let Some(m) = STATE.get() else { return };
        let mut g = m.lock().unwrap_or_else(|e| e.into_inner());
        let Some(s) = g.as_mut() else { return };
        s.cur_ring = (s.cur_ring + 1) % RINGS;
        let read_ring = s.cur_ring;
        s.active_lists.retain(|_, a| a.ring != read_ring);
        let pgen = s.rings[read_ring].profile_gen;
        let spans = std::mem::take(&mut s.rings[read_ring].spans);
        s.rings[read_ring].next_slot = 0;
        if !spans.is_empty() {
            if s.accum_frames > 0 && s.accum_gen != pgen {
                flush_report(s);
            }
            s.accum_gen = pgen;
            let base = read_ring * SLOTS_PER_RING;
            // SAFETY: `read_ring` is 5 frames old so GPU writes have completed; `rb_ptr` is mapped for `TOTAL_SLOTS`.
            let ts = unsafe { std::slice::from_raw_parts(s.rb_ptr.add(base), SLOTS_PER_RING) };
            let mut any = false;
            for sp in &spans {
                for (i, &label) in sp.labels.iter().enumerate() {
                    let a = ts[sp.slots[i]];
                    let b = ts[sp.slots[i + 1]];
                    if b >= a && a > 0 {
                        let ms = (b - a) as f64 / s.ticks_per_ms;
                        if ms < 500.0 {
                            let e = s.accum.entry(label).or_insert((0.0, 0));
                            e.0 += ms;
                            e.1 += 1;
                            any = true;
                        }
                    }
                }
            }
            if any {
                s.accum_frames += 1;
                if s.accum_frames >= 25 {
                    flush_report(s);
                }
            }
        }
    }
}

/// GPU timing zone marker (records D3D12 timestamps when `DARNER_RTXPT_V2_GPU_PROF=1`).
#[inline]
pub(crate) fn cardzone_own(list: &V2List<'_>, label: &'static str) {
    gpu_prof::mark(list, label);
}

/// Tracks whether a screenshot requested via `pictures::want_next` is still pending on disk.
static LAST_SHOT_FRAME: AtomicU64 = AtomicU64::new(0);

pub(crate) fn request_screenshot_tracked(path: &Path) {
    let f = pictures::want_next(path);
    LAST_SHOT_FRAME.store(f, Ordering::Relaxed);
}

pub(crate) fn any_screenshot_pending() -> bool {
    let target = LAST_SHOT_FRAME.load(Ordering::Relaxed);
    target != 0 && presented_frame() <= target + 1
}

/// Decoded camera view matrices for `live_suite.rs` closed-loop yaw/pitch tracking and RTXPT camera setup.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DecodedView {
    pub(crate) view_to_world: [[f32; 4]; 4],
    pub(crate) world_to_view: [[f32; 4]; 4],
    pub(crate) projection: [[f32; 4]; 4],
    pub(crate) inverse_projection: [[f32; 4]; 4],
    pub(crate) eye: [f32; 3],
    pub(crate) jitter: [f32; 2],
    pub(crate) scale: [f32; 2],
}

impl DecodedView {
    #[inline]
    pub(crate) fn eye_position(&self) -> [f32; 3] {
        self.eye
    }

    /// Constructs a `DecodedView` from Stock `rr::View` matrices (already camera-relative
    /// `world_to_view` / `view_to_world` + unjittered `projection` + NDC `jitter`).
    pub(crate) fn from_matrices(
        world_to_view: [[f32; 4]; 4],
        view_to_world: [[f32; 4]; 4],
        projection: [[f32; 4]; 4],
        eye: [f32; 3],
        jitter: [f32; 2],
    ) -> Self {
        let inverse_projection = invert_4x4(&projection);
        let scale = [projection[0][0], projection[1][1]];
        Self {
            view_to_world,
            world_to_view,
            projection,
            inverse_projection,
            eye,
            jitter,
            scale,
        }
    }

    /// Exact match to Stock `rr::View::moved`: compares NDC `self.jitter` against pixel-space
    /// `dlss.rs` `jitter_px` (`[-0.5, +0.5]`) within `0.015 px`.
    #[inline]
    pub(crate) fn matches_pixel_jitter(&self, jitter_px: [f32; 2], render: [u32; 2]) -> bool {
        (0..2).all(|a| {
            (self.jitter[a] * render[a] as f32 * [-0.5, 0.5][a] - jitter_px[a]).abs() < 0.015
        })
    }
}

fn invert_4x4(m: &[[f32; 4]; 4]) -> [[f32; 4]; 4] {
    let mut a = [[0.0f64; 8]; 4];
    for r in 0..4 {
        for c in 0..4 {
            a[r][c] = f64::from(m[r][c]);
            a[r][4 + c] = if r == c { 1.0 } else { 0.0 };
        }
    }
    for col in 0..4 {
        let mut piv = col;
        let mut best = a[col][col].abs();
        for r in (col + 1)..4 {
            if a[r][col].abs() > best {
                best = a[r][col].abs();
                piv = r;
            }
        }
        if best < 1e-18 {
            return [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ];
        }
        if piv != col {
            a.swap(col, piv);
        }
        let inv_diag = 1.0 / a[col][col];
        for c in 0..8 {
            a[col][c] *= inv_diag;
        }
        for r in 0..4 {
            if r == col {
                continue;
            }
            let f = a[r][col];
            if f != 0.0 {
                for c in 0..8 {
                    a[r][c] -= f * a[col][c];
                }
            }
        }
    }
    std::array::from_fn(|r| std::array::from_fn(|c| a[r][4 + c] as f32))
}

pub(crate) fn latest_decoded_view() -> Option<DecodedView> {
    let bytes = latest_camera_bytes(0)?;
    let word = |i: usize| {
        f32::from_le_bytes([
            bytes[4 * i],
            bytes[4 * i + 1],
            bytes[4 * i + 2],
            bytes[4 * i + 3],
        ])
    };
    let block = |at: usize| -> [[f32; 4]; 4] {
        std::array::from_fn(|r| std::array::from_fn(|c| word(at + 4 * r + c)))
    };
    let world_to_view = block(0);
    let mut projection = block(16);
    let view_to_world = block(32);
    let offset = [word(48), word(49), word(50)];
    let jitter = [projection[2][0], projection[2][1]];
    projection[2][0] = 0.0;
    projection[2][1] = 0.0;
    let inverse_projection = invert_4x4(&projection);
    let scale = [projection[0][0], projection[1][1]];
    Some(DecodedView {
        view_to_world,
        world_to_view,
        projection,
        inverse_projection,
        eye: offset.map(|v| -v),
        jitter,
        scale,
    })
}

/// Zero-clears a 2D texture UAV (`R32_UINT` / `R8G8_UNORM` / `R11G11B10_FLOAT` / `RGBA16F` / `RGBA32F`)
/// using a ring of 16 reserved scratch slots in `Views::seen` + `Views::plain`.
/// Caller must ensure `res` is in `UNORDERED_ACCESS` state.
pub(crate) fn clear_tex2d_uav_zero(
    list: &V2List<'_>,
    res: &ID3D12Resource,
    fmt: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
    is_uint: bool,
) {
    static CLEAR_RING: OnceLock<u32> = OnceLock::new();
    static CLEAR_CURSOR: AtomicU32 = AtomicU32::new(0);
    let heap = V2Heap::new(list.views());
    let base = *CLEAR_RING.get_or_init(|| heap.alloc(16).expect("RTXPT v2 UAV clear ring"));
    let slot = base + (CLEAR_CURSOR.fetch_add(1, Ordering::Relaxed) & 15);
    let desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: fmt,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
        },
    };
    let dev = list.device();
    // SAFETY: valid device, resource, and reserved descriptor slots in `seen` and `plain`.
    unsafe {
        dev.CreateUnorderedAccessView(res, None, Some(&desc), heap.cpu(slot));
        dev.CreateUnorderedAccessView(res, None, Some(&desc), heap.plain_cpu(slot));
        list.raw().SetDescriptorHeaps(&[Some(heap.raw().clone())]);
        if is_uint {
            list.raw().ClearUnorderedAccessViewUint(heap.gpu(slot), heap.plain_cpu(slot), res, &[0u32; 4], &[]);
        } else {
            list.raw().ClearUnorderedAccessViewFloat(heap.gpu(slot), heap.plain_cpu(slot), res, &[0.0f32; 4], &[]);
        }
    }
    list.keep(res);
}

/// Compatibility shim mapping Classic `crate::dlss::rr::*` helpers directly onto Native's `render/rr.rs`.
pub(crate) mod rr_compat {
    use super::*;

    pub(crate) type View = DecodedView;

    /// DLSS Ray Reconstruction guide bundle returned to `render/dlss.rs`.
    pub(crate) struct Guides {
        pub(crate) diffuse_albedo: ID3D12Resource,
        pub(crate) specular_albedo: ID3D12Resource,
        pub(crate) normals: ID3D12Resource,
        pub(crate) roughness: Option<ID3D12Resource>,
        pub(crate) specular_hit_distance: Option<ID3D12Resource>,
        pub(crate) specular_motion: Option<ID3D12Resource>,
        pub(crate) color_before_transparency: Option<ID3D12Resource>,
        pub(crate) dof_guide: Option<ID3D12Resource>,
        pub(crate) sss_guide: Option<ID3D12Resource>,
        pub(crate) responsivity_mask: Option<ID3D12Resource>,
        pub(crate) transparency_layer: Option<ID3D12Resource>,
        pub(crate) transparency_mvecs: Option<ID3D12Resource>,
        pub(crate) reflector_depth: Option<ID3D12Resource>,
        pub(crate) hit_owners: Option<ID3D12Resource>,
        pub(crate) view: View,
        pub(crate) packed: bool,
        pub(crate) _held: Vec<ID3D12Resource>,
    }

    pub(crate) fn lookup_view(_render: [u32; 2], _jitter: [f32; 2], _depth_title: usize) -> Option<View> {
        latest_decoded_view()
    }

    pub(crate) fn latest_view(_render: [u32; 2]) -> Option<View> {
        latest_decoded_view()
    }

    pub(crate) fn gather(_render: [u32; 2], _jitter: [f32; 2], _depth_title: usize) -> Option<()> {
        Some(())
    }

    pub(crate) mod gbuffer {
        use super::*;

        pub(crate) fn latest(depth_title: usize) -> Option<NativeGbufMrt6> {
            latest_gbuffer_mrt6(depth_title as u64)
        }

        pub(crate) fn latest_depth_for(render: [u32; 2], max_age: u64) -> Option<ID3D12Resource> {
            let now = presented_frame();
            let hit = latest_gbuffer_mrt6_for_size(render).or_else(|| latest_gbuffer_mrt6(0))?;
            if max_age > 0 && now > 0 && now.abs_diff(hit.frame) > max_age {
                return None;
            }
            Some(hit.depth.resource.clone())
        }

        pub(crate) fn latest_depth_tex_for(render: [u32; 2], max_age: u64) -> Option<Arc<Tex>> {
            let now = presented_frame();
            let hit = latest_gbuffer_mrt6_for_size(render).or_else(|| latest_gbuffer_mrt6(0))?;
            if max_age > 0 && now > 0 && now.abs_diff(hit.frame) > max_age {
                return None;
            }
            Some(hit.depth.clone())
        }

        pub(crate) fn slot_resource(bound: &NativeGbufMrt6, slot: usize) -> usize {
            bound.slots.get(slot).map_or(0, |t| t.id as usize)
        }
    }

    pub(crate) mod water {
        use super::*;

        pub(crate) struct FrameGpu {
            pub(crate) buffer: ID3D12Resource,
            pub(crate) offset: u64,
            pub(crate) size: u32,
        }

        pub(crate) fn latest_surface(max_age: u64) -> Option<(ID3D12Resource, ID3D12Resource, f32)> {
            crate::render::rr::latest_water_for_v2(max_age, presented_frame())
                .map(|(s, d, bias)| (s.resource.clone(), d.resource.clone(), bias))
        }

        pub(crate) fn latest_surface_texs(max_age: u64) -> Option<(Arc<Tex>, Arc<Tex>)> {
            crate::render::rr::latest_water_for_v2(max_age, presented_frame())
                .map(|(s, d, _)| (s, d))
        }

        pub(crate) fn latest_frame_gpu(_max_age: u64) -> Option<FrameGpu> {
            None
        }

        pub(crate) fn latest_radiance(_max_age: u64) -> Option<ID3D12Resource> {
            None
        }
    }

    pub(crate) mod glass {
        use super::*;

        pub(crate) fn latest_layer(max_age: u64, render: [u32; 2]) -> Option<ID3D12Resource> {
            crate::render::rr::latest_glass_for_v2(max_age, presented_frame(), render)
                .map(|t| t.resource.clone())
        }

        pub(crate) fn latest_layer_tex(max_age: u64, render: [u32; 2]) -> Option<Arc<Tex>> {
            crate::render::rr::latest_glass_for_v2(max_age, presented_frame(), render)
        }
    }

    pub(crate) mod glass_trans {
        use super::*;

        pub(crate) fn prepare_for_rtxpt_v2(_list: &V2List<'_>, _render: [u32; 2]) -> Option<ID3D12Resource> {
            None
        }
    }

    pub(crate) mod glass_smudge {
        use super::*;

        pub(crate) struct Prepared {
            pub(crate) transparency_layer: Option<ID3D12Resource>,
            pub(crate) transparency_mvecs: Option<ID3D12Resource>,
        }

        #[allow(clippy::too_many_arguments)]
        pub(crate) fn record(
            _list: &V2List<'_>,
            _render: [u32; 2],
            _depth: &ID3D12Resource,
            _motion: &ID3D12Resource,
            _view: &View,
            _prev_view: Option<&View>,
            _pixel_scale: [f32; 2],
            _mv_mul: [f32; 2],
            _held: &mut Vec<ID3D12Resource>,
            _max_age: u64,
        ) -> Prepared {
            Prepared {
                transparency_layer: None,
                transparency_mvecs: None,
            }
        }
    }

    pub(crate) mod color_guides {
        use super::*;

        #[allow(clippy::too_many_arguments)]
        pub(crate) fn prepare_cbt_for_rtxpt_v2(
            _list: &V2List<'_>,
            _render: [u32; 2],
            _color_title: usize,
            _depth_title: usize,
            _primary_color: &ID3D12Resource,
            _primary_depth: &ID3D12Resource,
            _held: &mut Vec<ID3D12Resource>,
            _max_age: u64,
        ) -> Option<ID3D12Resource> {
            None
        }
    }
}

/// Enhanced-Barrier-safe drop-in for `list.raw().ResourceBarrier(&[...])`:
/// converts both `TRANSITION` and `UAV` `D3D12_RESOURCE_BARRIER` descriptors into
/// batched `ID3D12GraphicsCommandList7::Barrier` calls (collapsing duplicate UAV barriers
/// into ONE single global barrier so multi-UAV passes never emit 9 back-to-back GPU stalls!).
pub(crate) fn emit_enhanced_from_legacy(list: &V2List<'_>, barriers: &[D3D12_RESOURCE_BARRIER]) {
    let mut need_uav = false;
    let mut need_mem = false;
    let mut tex_barriers: Vec<D3D12_TEXTURE_BARRIER> = Vec::new();
    let mut buf_barriers: Vec<D3D12_BUFFER_BARRIER> = Vec::new();
    for b in barriers {
        match b.Type {
            D3D12_RESOURCE_BARRIER_TYPE_UAV => {
                // Convert buffer-specific UAV barriers into targeted `D3D12_BUFFER_BARRIER`s
                // (buffers have no Enhanced-Barrier layout, so this is 100% layout-safe and avoids
                // 30+ GPU-wide pipeline drains per frame in LightsBaker/EmissiveExtract/SHaRC!).
                // SAFETY: `b.Type == UAV` selects the `UAV` union variant.
                let uav_res = unsafe { b.Anonymous.UAV.pResource.as_ref() };
                if let Some(res) = uav_res {
                    // SAFETY: live COM resource.
                    let dim = unsafe { res.GetDesc().Dimension };
                    if dim == D3D12_RESOURCE_DIMENSION_BUFFER {
                        buf_barriers.push(D3D12_BUFFER_BARRIER {
                            SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING | D3D12_BARRIER_SYNC_RAYTRACING,
                            SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING | D3D12_BARRIER_SYNC_RAYTRACING,
                            AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                            AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
                            // SAFETY: `res` lives through the `Barrier` call below.
                            pResource: unsafe { std::mem::transmute_copy(res) },
                            Offset: 0,
                            Size: u64::MAX,
                        });
                    } else {
                        need_uav = true;
                    }
                } else {
                    need_uav = true;
                }
            }
            D3D12_RESOURCE_BARRIER_TYPE_TRANSITION => {
                // SAFETY: `b.Type == TRANSITION` selects the `Transition` union variant.
                let tr = unsafe { &b.Anonymous.Transition };
                if let Some(res) = tr.pResource.as_ref() {
                    if tr.StateBefore == tr.StateAfter
                        && tr.StateBefore != D3D12_RESOURCE_STATE_UNORDERED_ACCESS
                    {
                        continue;
                    }
                    // SAFETY: live COM resource.
                    let dim = unsafe { res.GetDesc().Dimension };
                    let (sb, ab, lb) = state_to_enhanced(tr.StateBefore);
                    let (sa, aa, la) = state_to_enhanced(tr.StateAfter);
                    if dim == D3D12_RESOURCE_DIMENSION_BUFFER {
                        buf_barriers.push(D3D12_BUFFER_BARRIER {
                            SyncBefore: sb,
                            SyncAfter: sa,
                            AccessBefore: ab,
                            AccessAfter: aa,
                            // SAFETY: `res` lives through the `Barrier` call below.
                            pResource: unsafe { std::mem::transmute_copy(res) },
                            Offset: 0,
                            Size: u64::MAX,
                        });
                    } else {
                        let subres = if tr.Subresource == D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES {
                            D3D12_BARRIER_SUBRESOURCE_RANGE {
                                IndexOrFirstMipLevel: u32::MAX,
                                ..Default::default()
                            }
                        } else {
                            // `NumMipLevels == 0` selects the single subresource `IndexOrFirstMipLevel`
                            // (matching `D3D12_RESOURCE_TRANSITION_BARRIER.Subresource` 1:1).
                            D3D12_BARRIER_SUBRESOURCE_RANGE {
                                IndexOrFirstMipLevel: tr.Subresource,
                                NumMipLevels: 0,
                                ..Default::default()
                            }
                        };
                        tex_barriers.push(D3D12_TEXTURE_BARRIER {
                            SyncBefore: sb,
                            SyncAfter: sa,
                            AccessBefore: ab,
                            AccessAfter: aa,
                            LayoutBefore: lb,
                            LayoutAfter: la,
                            // SAFETY: `res` lives through the `Barrier` call below.
                            pResource: unsafe { std::mem::transmute_copy(res) },
                            Subresources: subres,
                            Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
                        });
                    }
                }
            }
            _ => {
                need_mem = true;
            }
        }
    }
    let mut global_barrier = D3D12_GLOBAL_BARRIER::default();
    let mut groups: [D3D12_BARRIER_GROUP; 3] = [D3D12_BARRIER_GROUP::default(); 3];
    let mut n = 0usize;
    if need_mem {
        global_barrier = D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_ALL,
            SyncAfter: D3D12_BARRIER_SYNC_ALL,
            AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
            AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
        };
        groups[n] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &global_barrier },
        };
        n += 1;
    } else if need_uav {
        global_barrier = D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING | D3D12_BARRIER_SYNC_RAYTRACING,
            SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING | D3D12_BARRIER_SYNC_RAYTRACING,
            AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
            AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
        };
        groups[n] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &global_barrier },
        };
        n += 1;
    }
    if !buf_barriers.is_empty() {
        groups[n] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_BUFFER,
            NumBarriers: buf_barriers.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: buf_barriers.as_ptr() },
        };
        n += 1;
    }
    if !tex_barriers.is_empty() {
        groups[n] = D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_TEXTURE,
            NumBarriers: tex_barriers.len() as u32,
            Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: tex_barriers.as_ptr() },
        };
        n += 1;
    }
    if n > 0 {
        // SAFETY: open command list; `global_barrier`, `buf_barriers`, `tex_barriers` live for this call.
        unsafe { list.raw().Barrier(&groups[..n]) };
    }
}

/// Builds a legacy `D3D12_RESOURCE_BARRIER` struct that `emit_enhanced_from_legacy` translates to
/// an Enhanced Barrier (zero legacy `ResourceBarrier` calls ever reach D3D12; zero COM refcount leak!).
pub(crate) fn transition_barrier(
    res: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: `res` outlives the temporary slice passed to `emit_enhanced_from_legacy`.
                pResource: unsafe { std::mem::transmute_copy(res) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

#[cfg(test)]
mod barrier_gpu_tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC};

    #[test]
    fn bridge_enhanced_barrier_close_check() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else {
            return;
        };
        let dev = &gpu.device;
        let run_case = |label: &str, f: &dyn Fn(&ID3D12GraphicsCommandList7)| {
            // SAFETY: fresh command allocator + list on test GPU.
            unsafe {
                let alloc: ID3D12CommandAllocator = dev
                    .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)
                    .unwrap();
                let list: ID3D12GraphicsCommandList7 = dev
                    .CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None)
                    .unwrap();
                f(&list);
                let res = list.Close();
                println!("CASE [{label}]: Close() = {res:?}");
                assert!(res.is_ok(), "CASE [{label}] failed Close(): {res:?}");
            }
        };

        let tex_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: 64,
            Height: 64,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let hp = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let mut legacy_tex: Option<ID3D12Resource> = None;
        // SAFETY: valid test texture.
        unsafe {
            dev.CreateCommittedResource(
                &hp,
                D3D12_HEAP_FLAG_NONE,
                &tex_desc,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                None,
                &mut legacy_tex,
            )
            .unwrap();
        }
        let legacy_tex = legacy_tex.unwrap();
        let enh_tex = create_tex2d_enhanced(dev, &tex_desc, "enh_tex").unwrap();

        let buf_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: 4096,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut buf: Option<ID3D12Resource> = None;
        // SAFETY: valid test buffer.
        unsafe {
            dev.CreateCommittedResource(
                &hp,
                D3D12_HEAP_FLAG_NONE,
                &buf_desc,
                D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
                None,
                &mut buf,
            )
            .unwrap();
        }
        let buf = buf.unwrap();

        let emit_tex = |list: &ID3D12GraphicsCommandList7, t: &ID3D12Resource, from, to| {
            let (sb, ab, lb) = state_to_enhanced(from);
            let (sa, aa, la) = state_to_enhanced(to);
            let b = D3D12_TEXTURE_BARRIER {
                SyncBefore: sb,
                SyncAfter: sa,
                AccessBefore: ab,
                AccessAfter: aa,
                LayoutBefore: lb,
                LayoutAfter: la,
                // SAFETY: live for Barrier call.
                pResource: unsafe { std::mem::transmute_copy(t) },
                Subresources: D3D12_BARRIER_SUBRESOURCE_RANGE {
                    IndexOrFirstMipLevel: u32::MAX,
                    ..Default::default()
                },
                Flags: D3D12_TEXTURE_BARRIER_FLAG_NONE,
            };
            let g = D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_TEXTURE,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 { pTextureBarriers: &b },
            };
            // SAFETY: open list.
            unsafe { list.Barrier(&[g]) };
        };

        run_case("legacy_tex_srv_to_uav", &|l| {
            emit_tex(l, &legacy_tex, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        });
        run_case("enh_tex_srv_to_uav", &|l| {
            emit_tex(l, &enh_tex, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
        });
        run_case("global_uav_barrier", &|l| {
            let b = D3D12_GLOBAL_BARRIER {
                SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING | D3D12_BARRIER_SYNC_RAYTRACING,
                SyncAfter: D3D12_BARRIER_SYNC_COMPUTE_SHADING | D3D12_BARRIER_SYNC_RAYTRACING,
                AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
                AccessAfter: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS | D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
            };
            let g = D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_GLOBAL,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &b },
            };
            // SAFETY: open list.
            unsafe { l.Barrier(&[g]) };
        });
        run_case("buf_as_barrier", &|l| {
            let (sb, ab, _) = state_to_enhanced(D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE);
            let (sa, aa, _) = state_to_enhanced(D3D12_RESOURCE_STATE_UNORDERED_ACCESS);
            let b = D3D12_BUFFER_BARRIER {
                SyncBefore: sb,
                SyncAfter: sa,
                AccessBefore: ab,
                AccessAfter: aa,
                // SAFETY: live.
                pResource: unsafe { std::mem::transmute_copy(&buf) },
                Offset: 0,
                Size: u64::MAX,
            };
            let g = D3D12_BARRIER_GROUP {
                Type: D3D12_BARRIER_TYPE_BUFFER,
                NumBarriers: 1,
                Anonymous: D3D12_BARRIER_GROUP_0 { pBufferBarriers: &b },
            };
            // SAFETY: open list.
            unsafe { l.Barrier(&[g]) };
        });
    }
}

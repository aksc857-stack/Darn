//! Bounded observations of prepared shader bindings (`DARNER_BIND_PROFILE=1`).
//! December 2026 Nsight samples identified load-stalled lighting/mesh ranges,
//! but did not say which inputs were in system memory. Inspect the resource
//! actually retained by a prepared descriptor slot and actual root arguments,
//! not a fresh lookup which could create another shadow or change placement.
//!
//! Select up to 16 shader hash prefixes with DARNER_BIND_PROFILE_SHADERS;
//! DARNER_BIND_PROFILE_FRAME starts observations at a chosen frame. At most
//! 64 pipeline names, 16 samples each, 128 frames apart, and 96 observations
//! per sample. Disabled calls do not query resources or retain root values.
//! Only D3D12 resource properties are queried, outside ownership locks: no
//! GPU commands, maps, residency calls or memory-policy changes. Heap type
//! describes allocation policy, not proof of current physical residency.
//!
//! Bindless slots chosen by shader data remain unknown. Table observations
//! describe the first slot of a declared range, or an index resolved from
//! root constants, and its retained primary resource; raw twins may be null or select the
//! same resource's bytes. They do not prove which view a shader accessed.
//! A successful binding
//! is not proof that a later draw was executed. Source addresses, values and
//! resource contents are not dumped; root constants are reported by count.

use super::{HostList, Root, RootType, State};
use crate::indirect::roots::Arg;
use crate::pipeline::host::Stage;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, OnceLock};
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;

const PIPELINES: usize = 64;
const SAMPLES: u32 = 16;
const INTERVAL: u64 = 128;
const ROWS: usize = 96;

fn on() -> bool { crate::asked_for!("DARNER_BIND_PROFILE") }

fn filters(text: &str) -> Vec<String> {
    text.split(',').map(str::trim).filter(|s| (8..=16).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .take(16).map(str::to_ascii_lowercase).collect()
}

#[derive(Default)]
struct Quota(HashMap<String, (u64, u32)>);

impl Quota {
    fn take(&mut self, name: &str, frame: u64) -> bool {
        if let Some((last, count)) = self.0.get_mut(name) {
            if *count >= SAMPLES || frame.saturating_sub(*last) < INTERVAL { return false; }
            *last = frame; *count += 1;
            return true;
        }
        if self.0.len() >= PIPELINES { return false; }
        self.0.insert(name.to_owned(), (frame, 1));
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RootArg { Words { first: u32, count: usize }, Table(u64), Buffer(u64) }

#[derive(Clone, Copy, Debug)]
struct Resource {
    id: usize, gpu: u64, dimension: i32, width: u64, height: u32,
    format: i32, heap: i32, pool: i32, cpu_page: i32,
}

impl Resource {
    fn of(resource: &ID3D12Resource) -> Self {
        let mut heap = D3D12_HEAP_PROPERTIES::default();
        // SAFETY: read-only properties of a live object held through this
        // call. No mapping, read of resource contents or GPU work is performed.
        unsafe {
            let desc = resource.GetDesc();
            let known = resource.GetHeapProperties(Some(&mut heap), None).is_ok();
            Self { id: resource.as_raw() as usize,
                gpu: if desc.Dimension == D3D12_RESOURCE_DIMENSION_BUFFER { resource.GetGPUVirtualAddress() } else { 0 },
                dimension: desc.Dimension.0, width: desc.Width, height: desc.Height, format: desc.Format.0,
                heap: if known { heap.Type.0 } else { -1 },
                pool: if known { heap.MemoryPoolPreference.0 } else { -1 },
                cpu_page: if known { heap.CPUPageProperty.0 } else { -1 } }
        }
    }

    fn contains(&self, gpu: u64) -> bool {
        self.dimension == D3D12_RESOURCE_DIMENSION_BUFFER.0
            && gpu.checked_sub(self.gpu).is_some_and(|at| at < self.width)
    }
}

struct Row { shader: String, use_: String, slot: u32, info: Option<Resource> }
struct Sample {
    name: String, frame: u64, roots: BTreeMap<u32, RootArg>, rows: Vec<Row>, omitted: usize,
}

#[derive(Default)]
pub(super) struct Current(Option<Sample>);

impl Current {
    pub(super) fn clear(&mut self) { self.0 = None; }

    pub(super) fn begin(&mut self, name: &str, frame: u64) {
        self.clear(); // Also discards a previously failed/abandoned binding.
        if !on() { return; }
        static FILTERS: OnceLock<Vec<String>> = OnceLock::new();
        static FIRST: OnceLock<u64> = OnceLock::new();
        static QUOTA: OnceLock<Mutex<Quota>> = OnceLock::new();
        let first = *FIRST.get_or_init(|| std::env::var("DARNER_BIND_PROFILE_FRAME").ok()
            .and_then(|v| v.parse().ok()).unwrap_or(0));
        let picks = FILTERS.get_or_init(|| filters(&std::env::var("DARNER_BIND_PROFILE_SHADERS").unwrap_or_default()));
        if frame < first || !picks.iter().any(|p| name.contains(p)) { return; }
        if !QUOTA.get_or_init(|| Mutex::new(Quota::default())).lock().unwrap_or_else(|e| e.into_inner()).take(name, frame) { return; }
        self.0 = Some(Sample { name: name.to_owned(), frame, roots: BTreeMap::new(), rows: Vec::new(), omitted: 0 });
    }

    pub(super) fn root(&mut self, param: u32, arg: &Arg<'_>) {
        let Some(sample) = &mut self.0 else { return };
        if param >= 64 { sample.omitted += 1; return; }
        let value = match arg {
            Arg::Words(words) => RootArg::Words { first: words.first().copied().unwrap_or(0), count: words.len() },
            Arg::Table(handle) => RootArg::Table(*handle),
            Arg::Cbv(gpu) | Arg::Srv(gpu) | Arg::Uav(gpu) => RootArg::Buffer(*gpu),
        };
        sample.roots.insert(param, value);
    }

    pub(super) fn finish(&mut self) {
        let Some(sample) = self.0.take() else { return };
        for row in sample.rows {
            let info = row.info;
            tracing::info!(pipeline = %sample.name, frame = sample.frame, shader = %row.shader,
                binding = %row.use_, slot = row.slot, known = info.is_some(),
                resource_id = info.map(|i| format!("{:#x}", i.id)),
                dimension = info.map(|i| i.dimension), width = info.map(|i| i.width), height = info.map(|i| i.height),
                format = info.map(|i| i.format), heap_type = info.map(|i| i.heap),
                memory_pool = info.map(|i| i.pool), cpu_page = info.map(|i| i.cpu_page),
                "prepared binding placement (DARNER_BIND_PROFILE; allocation properties, not access/residency proof)");
        }
        tracing::info!(pipeline = %sample.name, frame = sample.frame, omitted = sample.omitted,
            "prepared binding sample complete (DARNER_BIND_PROFILE)");
    }
}

impl Sample {
    fn push(&mut self, shader: &str, use_: String, slot: u32, resource: Option<ID3D12Resource>) {
        if self.rows.len() == ROWS { self.omitted += 1; return; }
        self.rows.push(Row { shader: shader.to_owned(), use_, slot, info: resource.as_ref().map(Resource::of) });
    }
}

fn view_heap(state: &State) -> Option<&crate::descriptor::host::HostHeap> {
    let at = state.heaps[0];
    (at != 0).then(|| crate::descriptor::heap(at as crate::object::This))?.host_if_made()
}

fn root_buffer(state: &State, list: &HostList, gpu: u64, title: Option<u64>) -> Option<ID3D12Resource> {
    if let Some(resource) = list.binding_profile_scratch(gpu) { return Some(resource); }
    if let Some(resource) = view_heap(state).and_then(|h| h.strides_buffer())
        && Resource::of(resource).contains(gpu) { return Some(resource.clone()); }
    let address = title.filter(|a| *a != 0)?;
    let mut found = None;
    // Only inspect already-live shadows. No lazy creation/refresh. Keep one
    // reference under the table locks and query its properties after release.
    crate::shadow::for_each_overlapping(address, 1, |shadow| {
        if found.is_none() && shadow.offset_in(address).is_some()
            && shadow.gpu(address) == gpu { found = Some(shadow.buffer.clone()); }
    });
    found
}

pub(super) fn stage(state: &mut State, list: &HostList, stage: &Stage, made: &[(u8, u32)], compute: bool) {
    let Some(mut sample) = state.binding_profile.0.take() else { return };
    let shader = &stage.shader.hash;
    let heap = view_heap(state);
    if let Some((param, words)) = stage.user_data {
        sample.push(shader, format!("inline-user-constants-{words}-dwords"), param, None);
    }
    for (views, kind) in [(&stage.root_cbvs, "root-cbv"), (&stage.root_srvs, "root-srv"), (&stage.root_uavs, "root-uav")] {
        for view in views {
            if sample.rows.len() >= ROWS { sample.omitted += 1; break; }
            let arg = sample.roots.get(&view.param);
            let title = match state.roots_ref(compute).get(usize::from(view.slot)) { Some(Root::View(a)) => Some(*a), _ => None };
            let resource = match arg {
                Some(RootArg::Words { first, count: 1 }) if view.indexed => heap.and_then(|h| h.binding_profile_slot(*first)),
                Some(RootArg::Table(handle)) => heap.and_then(|h| h.binding_profile_index(*handle).and_then(|i| h.binding_profile_slot(i))),
                Some(RootArg::Buffer(gpu)) => root_buffer(state, list, *gpu, title),
                _ => None,
            };
            sample.push(shader, kind.into(), u32::from(view.slot), resource);
        }
    }
    let t = stage.translated();
    for used in &t.used {
        if sample.rows.len() >= ROWS { sample.omitted += 1; break; }
        if used.root != RootType::Table || used.kind == darner_shader::ResourceType::Sampler { continue; }
        let title_heap = match state.roots_ref(compute).get(usize::from(used.slot)) {
            Some(Root::Table(table)) => state.heap_of(*table), _ => None,
        };
        let base = made.iter().find(|m| m.0 == used.slot).map(|m| m.1)
            .or_else(|| title_heap.and_then(|h| match state.roots_ref(compute).get(usize::from(used.slot)) {
                Some(Root::Table(table)) => u32::try_from(table - h.start).ok(), _ => None,
            }));
        let index = base.and_then(|base| used.table_offset_dwords.checked_mul(4)?.checked_add(base))
            .filter(|byte| byte.is_multiple_of(32)).map(|byte| byte / 32);
        let resource = title_heap.and_then(|h| h.host_if_made()).zip(index)
            .and_then(|(h, index)| h.binding_profile_slot(index));
        sample.push(shader, format!("table-range-first-{:?}-dword{}", used.kind, used.table_offset_dwords), u32::from(used.slot), resource);
    }
    for group in &t.tables.groups {
        for index in &group.indexed {
            if sample.rows.len() >= ROWS { sample.omitted += 1; break; }
            let selected = match state.roots_ref(compute).get(usize::from(index.constant_slot)) {
                Some(Root::Constants(words)) => words.get(index.constant_dword as usize)
                    .map(|word| index.byte_offset.wrapping_add(word.wrapping_shl(u32::from(index.shift)))),
                _ => None,
            };
            let table = match state.roots_ref(compute).get(usize::from(group.slot)) { Some(Root::Table(table)) => Some(*table), _ => None };
            let title_heap = table.and_then(|table| state.heap_of(table));
            let base = made.iter().find(|m| m.0 == group.slot).map(|m| m.1)
                .or_else(|| title_heap.zip(table).and_then(|(h, table)| u32::try_from(table - h.start).ok()));
            let slot = base.zip(selected).and_then(|(base, offset)| base.checked_add(offset)).map(|byte| byte / 32);
            let resource = title_heap.and_then(|h| h.host_if_made()).zip(slot)
                .and_then(|(h, index)| h.binding_profile_slot(index));
            sample.push(shader, "table-root-constant-index".into(), u32::from(group.slot), resource);
        }
    }
    let dynamic = t.used.iter().filter(|u| matches!(u.root, RootType::ResourceHeap | RootType::SamplerHeap)).count();
    if dynamic != 0 { sample.push(shader, format!("dynamic-heap-{dynamic}-accesses-unobserved"), u32::MAX, None); }
    state.binding_profile.0 = Some(sample);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotas_bound_pipeline_count_rate_and_lifetime_samples() {
        let mut q = Quota::default();
        for frame in 0..INTERVAL * u64::from(SAMPLES + 2) {
            assert_eq!(q.take("synthetic", frame), frame.is_multiple_of(INTERVAL) && frame / INTERVAL < u64::from(SAMPLES));
        }
        for i in 1..PIPELINES { assert!(q.take(&format!("synthetic{i}"), 0)); }
        assert!(!q.take("outside capacity", 0));
    }

    #[test]
    fn disabled_capture_keeps_no_constants_and_filters_reject_broad_or_invalid_names() {
        let mut current = Current::default();
        current.root(0, &Arg::Words(&[11, 22, 33]));
        assert!(current.0.is_none());
        assert_eq!(filters(" all, ,../path, AABBCCDD, 0123456789ABCDEF, xyzxyzxyz "), ["aabbccdd", "0123456789abcdef"]);
        assert_eq!(filters(&"0123456789abcdef,".repeat(100)).len(), 16);
    }

    #[test]
    fn root_snapshots_replace_parameters_and_row_limit_avoids_property_queries() {
        let mut current = Current(Some(Sample { name: "synthetic".into(), frame: 0,
            roots: BTreeMap::new(), rows: Vec::new(), omitted: 0 }));
        current.root(2, &Arg::Words(&[7, 9]));
        current.root(2, &Arg::Table(16));
        current.root(64, &Arg::Cbv(128));
        let sample = current.0.as_mut().unwrap();
        assert_eq!(sample.roots.len(), 1);
        assert_eq!(sample.roots[&2], RootArg::Table(16));
        for _ in 0..ROWS + 5 { sample.push("synthetic", "unobserved".into(), 0, None); }
        assert_eq!(sample.rows.len(), ROWS);
        assert_eq!(sample.omitted, 6);
        current.clear();
        assert!(current.0.is_none());
    }

    #[test]
    #[ignore = "owned strict WARP process with private Agility614; resource properties only, no title"]
    fn observes_prepared_slots_and_scratch_without_changing_resources() {
        use crate::descriptor::host::HostHeap;
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory2, DXGI_CREATE_FACTORY_FLAGS,
            DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter1, IDXGIFactory4};
        assert!(crate::switch::on("DARNER_D3D12_WARP"));
        assert!(crate::switch::on("DARNER_D3D12_DEBUG") && crate::switch::on("DARNER_D3D12_ERROR_ABORT"));
        let host = crate::host::host().expect("strict software host");
        // SAFETY: read-only adapter queries before the tiny resource fixture.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
            let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(host.device.GetAdapterLuid()).unwrap();
            assert_ne!(adapter.GetDesc1().unwrap().Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32, 0);
        }
        let local = host.uav_buffer(256).unwrap();
        let (shared, mapping) = host.shared_buffer(256).unwrap();
        // SAFETY: freshly mapped, 256-byte resource; no GPU work uses it.
        unsafe { mapping.cast::<u32>().write_volatile(0x1234_5678); }
        let heap = HostHeap::new(false, 2).unwrap();
        heap.raw_at(0, &local, 0, 256);
        let first = Resource::of(&heap.binding_profile_slot(0).unwrap());
        assert_eq!(first.id, local.as_raw() as usize);
        assert_eq!(first.heap, D3D12_HEAP_TYPE_DEFAULT.0);
        assert_eq!(heap.binding_profile_index(heap.gpu_handle(0).ptr), Some(0));
        assert_eq!(heap.binding_profile_index(heap.gpu_handle(0).ptr - 1), None);
        heap.raw_at(0, &shared, 0, 256);
        let second = Resource::of(&heap.binding_profile_slot(0).unwrap());
        assert_eq!(second.id, shared.as_raw() as usize, "observe the replaced slot, not its prior resource");
        assert_eq!((second.heap, second.pool, second.cpu_page),
            (D3D12_HEAP_TYPE_CUSTOM.0, D3D12_MEMORY_POOL_L0.0, D3D12_CPU_PAGE_PROPERTY_WRITE_BACK.0));
        let list = host.new_list().unwrap();
        let (buffer, gpu, _) = list.scratch_held(256).unwrap();
        assert_eq!(list.binding_profile_scratch(gpu).unwrap().as_raw(), buffer.as_raw());
        assert!(list.binding_profile_scratch(0).is_none());
        // SAFETY: same mapping, never submitted or written by the observations.
        assert_eq!(unsafe { mapping.cast::<u32>().read_volatile() }, 0x1234_5678);
        list.close();
        assert_eq!(host.log_messages(), None);
    }
}

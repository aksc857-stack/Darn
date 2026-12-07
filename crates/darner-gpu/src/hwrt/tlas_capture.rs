use std::collections::{HashMap, VecDeque};
use std::sync::Weak;

use super::*;
use crate::capture::{RrInputCapture, RrSequence};

const INSTANCE_BYTES: u64 = 64;
const MAX_INSTANCES: u32 = 1 << 15;
const MAX_BYTES_PER_PRESENT: u64 = 24 << 20;
const MAX_MUTATIONS: usize = 16384;

struct Build {
    _allocation: Weak<HostAs>,
    generation: u64,
    present: u64,
    instances: u32,
    saved: bool,
}

static BUILDS: Mutex<Option<HashMap<usize, Build>>> = Mutex::new(None);
static BYTE_BUDGET: Mutex<(u64, u64)> = Mutex::new((0, 0));
static GENERATION: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct Mutations {
    pending: VecDeque<(u64, bool)>,
    previous_trace: Option<(u64, usize)>,
    dropped: usize,
}

static MUTATIONS: Mutex<Option<Mutations>> = Mutex::new(None);

fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| crate::asked_for!("DARNER_CAPTURE_RR_TLAS"))
}

pub(super) fn blas_wave(list: &HostList, wave: &[ReadyBlas<'_>]) {
    if !enabled() {
        return;
    }
    let dests: Vec<_> = wave.iter().map(|entry| (entry.dest_as.gpu_va, entry.is_refit)).collect();
    list.at_submit(move || {
        let mut history = MUTATIONS.lock().unwrap_or_else(|e| e.into_inner());
        let Some(history) = history.as_mut() else { return };
        for &dest in &dests {
            if history.pending.len() == MAX_MUTATIONS {
                history.pending.pop_front();
                history.dropped += 1;
            }
            history.pending.push_back(dest);
        }
    });
}

pub(super) fn record(list: &HostList, tlas: &Arc<HostAs>, source: u64, instances: u32, remapped: Option<&ID3D12Resource>) {
    if !enabled() {
        return;
    }
    let present = crate::queue::presented() + 1;
    let allocation = Arc::downgrade(tlas);
    if !RrSequence::tlas_capture_window(present) {
        list.at_submit(move || {
            if let Some(builds) = BUILDS.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
                builds.remove(&(allocation.as_ptr() as usize));
            }
        });
        return;
    }
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
    let gpu_va = tlas.gpu_va;
    let bytes = u64::from(instances) * INSTANCE_BYTES;
    let saved = (1..=MAX_INSTANCES).contains(&instances) && remapped.is_some_and(|remapped| {
        {
            let mut budget = BYTE_BUDGET.lock().unwrap_or_else(|e| e.into_inner());
            if budget.0 < present {
                *budget = (present, 0);
            }
            if budget.0 != present || budget.1 + bytes > MAX_BYTES_PER_PRESENT {
                return false;
            }
            budget.1 += bytes;
        }
        let Some(readback) = host().and_then(|host| host.read_back_buffer(bytes)) else { return false };
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let copy = D3D12_RESOURCE_STATE_COPY_SOURCE;
        // SAFETY: the remap pass has made the instance buffer readable and both buffers cover the copy.
        unsafe {
            crate::barstat::rb(&list.list, &[crate::host::transition(remapped, read, copy)]);
            list.list.CopyBufferRegion(&readback, 0, remapped, 0, bytes);
            crate::barstat::rb(&list.list, &[crate::host::transition(remapped, copy, read)]);
        }
        list.keep(remapped);
        list.note_rr_input(RrInputCapture::dwords(
            format!("reflection-tlas-build-{generation:08}"), readback, instances * 16,
        ));
        true
    });
    let submitted = std::sync::atomic::AtomicBool::new(false);
    list.at_submit(move || {
        let saved = saved && !submitted.swap(true, Ordering::Relaxed);
        let mut builds = BUILDS.lock().unwrap_or_else(|e| e.into_inner());
        let builds = builds.get_or_insert_with(HashMap::new);
        builds.retain(|_, build| build.present.abs_diff(present) <= 20);
        builds.insert(allocation.as_ptr() as usize, Build { _allocation: allocation.clone(), generation, present, instances, saved });
        tracing::info!(generation, present, instances, saved, gpu_va = format_args!("{gpu_va:#x}"),
            source = format_args!("{source:#x}"), "Reflection TLAS build");
    });
}

pub(crate) fn capture_tlas_binding(list: &HostList, present: u64, dispatch: usize, bindings: [(u16, &TlasBinding); 2]) {
    let bindings = bindings.map(|(slot, binding)| (slot, binding.selection.clone()));
    list.at_submit(move || {
        {
            let mut history = MUTATIONS.lock().unwrap_or_else(|e| e.into_inner());
            let history = history.get_or_insert_with(Mutations::default);
            if let Some((previous_present, previous_dispatch)) = history.previous_trace
                && (1..=2).contains(&present.saturating_sub(previous_present))
            {
                let count = history.pending.len();
                tracing::info!(present, dispatch, previous_present, previous_dispatch, count, dropped = history.dropped,
                    "Reflection BLAS changes between traces");
                for (gpu_va, refit) in history.pending.drain(..) {
                    tracing::info!(present, dispatch, gpu_va = format_args!("{gpu_va:#x}"), refit,
                        "Reflection BLAS changed");
                }
            }
            history.pending.clear();
            history.dropped = 0;
            history.previous_trace = Some((present, dispatch));
        }
        let builds = BUILDS.lock().unwrap_or_else(|e| e.into_inner());
        for (slot, selection) in &bindings {
            let (gpu_va, identity) = match selection {
                Some(selection) => selection.lock().unwrap_or_else(|e| e.into_inner()).unwrap_or_default(),
                None => (0, 0),
            };
            let build = builds.as_ref().and_then(|builds| builds.get(&identity))
                .filter(|build| build.saved && build.present.abs_diff(present) <= 2);
            if let Some(build) = build {
                tracing::info!(present, dispatch, slot = *slot, gpu_va = format_args!("{gpu_va:#x}"), submitted = selection.is_some(),
                    tlas_generation = build.generation, build_present = build.present, instances = build.instances,
                    "Reflection TLAS binding");
            } else {
                tracing::info!(present, dispatch, slot = *slot, gpu_va = format_args!("{gpu_va:#x}"), submitted = selection.is_some(),
                    "Reflection TLAS binding has no saved build");
            }
        }
    });
}

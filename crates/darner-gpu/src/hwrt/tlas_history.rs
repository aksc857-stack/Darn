use std::collections::BTreeMap;
use std::sync::Weak;

use super::*;

const HEADER_BYTES: u64 = 16;
const INSTANCE_BYTES: u64 = 64;
const MAX_INSTANCES: u32 = 32768;
pub(super) const BYTES: u64 = HEADER_BYTES + MAX_INSTANCES as u64 * INSTANCE_BYTES;
const MAX_VERSIONS: usize = 32768;
const VERSION_BYTES: u64 = 16;

static BUILD_ID: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct Versions {
    tick: u64,
    entries: BTreeMap<u64, (u64, Weak<HostAs>)>,
    full: bool,
}

static VERSIONS: Mutex<Option<Versions>> = Mutex::new(None);

pub(super) fn allocate(device: &ID3D12Device) -> Option<ID3D12Resource> {
    if !crate::streamline::rr::native_history::enabled() {
        return None;
    }
    create_default_buffer(device, BYTES,
        D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE).ok()
}

pub(super) fn record(
    list: &HostList,
    list4: &ID3D12GraphicsCommandList4,
    sidecar: &ID3D12Resource,
    count: u32,
    remapped: Option<&ID3D12Resource>,
) {
    let remapped = remapped.filter(|_| (1..=MAX_INSTANCES).contains(&count));
    let generation = BUILD_ID.fetch_add(1, Ordering::Relaxed) + 1;
    let header = [
        if remapped.is_some() { count } else { 0 },
        generation as u32,
        (generation >> 32) as u32,
        u32::from(remapped.is_some()),
    ];
    let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    let dest = D3D12_RESOURCE_STATE_COPY_DEST;
    let copy = D3D12_RESOURCE_STATE_COPY_SOURCE;
    list.note_rr_native_history();
    list.keep(sidecar);
    // SAFETY: the open list writes the sidecar before the TLAS build and restores both buffer states.
    unsafe {
        crate::barstat::rb(&list.list, &[crate::host::transition(sidecar, read, dest)]);
        let address = sidecar.GetGPUVirtualAddress();
        let words = std::array::from_fn::<_, 4, _>(|i| {
            D3D12_WRITEBUFFERIMMEDIATE_PARAMETER { Dest: address + i as u64 * 4, Value: header[i] }
        });
        list4.WriteBufferImmediate(words.len() as u32, words.as_ptr(), None);
        if let Some(remapped) = remapped {
            crate::barstat::rb(&list.list, &[crate::host::transition(remapped, read, copy)]);
            list.list.CopyBufferRegion(sidecar, HEADER_BYTES, remapped, 0, u64::from(count) * INSTANCE_BYTES);
            crate::barstat::rb(&list.list, &[crate::host::transition(remapped, copy, read)]);
        }
        crate::barstat::rb(&list.list, &[crate::host::transition(sidecar, dest, read)]);
    }
}

pub(super) fn record_blas_wave(list: &HostList, wave: &[ReadyBlas<'_>]) {
    if !crate::streamline::rr::native_history::enabled() {
        return;
    }
    list.note_rr_native_history();
    let writes: Vec<_> = wave.iter().map(|entry| (entry.dest_as.gpu_va, Arc::downgrade(&entry.dest_as))).collect();
    list.at_submit(move || {
        let mut versions = VERSIONS.lock().unwrap_or_else(|e| e.into_inner());
        let versions = versions.get_or_insert_with(Versions::default);
        for (address, allocation) in &writes {
            let Some(tick) = versions.tick.checked_add(1) else {
                versions.full = true;
                return;
            };
            if versions.entries.len() >= MAX_VERSIONS && !versions.entries.contains_key(address) {
                versions.entries.retain(|_, (_, entry)| entry.strong_count() > 0);
                if versions.entries.len() >= MAX_VERSIONS {
                    versions.full = true;
                    continue;
                }
            }
            versions.tick = tick;
            versions.entries.insert(*address, (tick, allocation.clone()));
        }
    });
}

/// Returns the BLAS generation table for the producer at this place in the submission.
pub(crate) fn capture_blas_versions(list: &HostList) -> Option<(ID3D12Resource, u64)> {
    if !crate::streamline::rr::native_history::enabled() {
        return None;
    }
    let bytes = HEADER_BYTES + MAX_VERSIONS as u64 * VERSION_BYTES;
    let upload = list.plane_upload(bytes, (0, 0), move |dst| {
        let mut versions = VERSIONS.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the submit callback owns this aligned upload span until the list can execute.
        unsafe {
            std::ptr::write_bytes(dst as *mut u8, 0, bytes as usize);
            let Some(versions) = versions.as_mut() else { return };
            if versions.full {
                return;
            }
            versions.entries.retain(|_, (_, allocation)| allocation.strong_count() > 0);
            let header = dst as *mut u32;
            header.write(1);
            header.add(1).write(versions.entries.len() as u32);
            let records = (dst + HEADER_BYTES as usize) as *mut [u64; 2];
            for (i, (&address, &(version, _))) in versions.entries.iter().enumerate() {
                records.add(i).write([address, version]);
            }
        }
    })?;
    Some((upload, bytes))
}

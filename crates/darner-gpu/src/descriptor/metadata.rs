//! Optional GPU-local stride/address tables (DARNER_GPU_VIEW_METADATA=1).
//! The translated shaders read these tables for indexed views. CPU writes
//! already have a path which never reads the mapping: HostHeap::strides_wb
//! must remain false for this allocation, so address comparisons use the CPU
//! descriptor records instead. This changes neither table layout nor views.
//!
//! On the RTX 4080 / PCIe x4 test rig, the 2026-12-02 profile left about 40 ms
//! of title-list work after DLSS and argument clamps. Metadata placement is a
//! hypothesis, not a measured explanation for that time. Keep it opt-in.
//! Unlike the separately tested constant snapshots, each table has an 8 MiB
//! fixed region. A 64 MiB process cap includes pending allocations and buffers
//! retained by lists after the heap disappears. Lack of capability, budget or
//! allocation falls back to the original upload/write-back table.

use crate::host::{Host, references};
use std::sync::Mutex;
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

const ALIGN: u64 = 64 << 10;
const LIMIT: u64 = 64 << 20;
const MARGIN: u64 = 256 << 20;
static POOL: Mutex<Pool> = Mutex::new(Pool::new(LIMIT));

fn on() -> bool { crate::asked_for!("DARNER_GPU_VIEW_METADATA") }

fn software_backing() -> bool {
    #[cfg(test)]
    { crate::switch::on("DARNER_GPU_VIEW_METADATA_TEST_UPLOAD") }
    #[cfg(not(test))]
    { false }
}

struct Held {
    buffer: ID3D12Resource,
    bytes: u64,
}

struct Pool {
    held: Vec<Held>,
    pending: u64,
    limit: u64,
}

impl Pool {
    const fn new(limit: u64) -> Self { Self { held: Vec::new(), pending: 0, limit } }
    fn bytes(&self) -> u64 { self.pending + self.held.iter().map(|h| h.bytes).sum::<u64>() }
}

fn charged(size: u64) -> Option<u64> {
    if size == 0 { return None; }
    size.checked_add(ALIGN - 1).map(|n| n / ALIGN * ALIGN)
}

fn trim(pool: &Mutex<Pool>) {
    let mut gone = Vec::new();
    let mut retiring = 0;
    {
        let mut p = pool.lock().unwrap_or_else(|e| e.into_inner());
        let mut i = 0;
        while i < p.held.len() {
            // An external list/descriptor reference must retain its charge.
            // With only our reference left, no caller can acquire another.
            if references(&p.held[i].buffer) == 1 {
                let old = p.held.swap_remove(i);
                retiring += old.bytes;
                p.pending += old.bytes;
                gone.push(old);
            }
            else { i += 1; }
        }
    }
    // Releasing resources may enter the driver; never hold the pool lock then.
    // Keep their charge until release returns, including concurrent creators.
    drop(gone);
    pool.lock().unwrap_or_else(|e| e.into_inner()).pending -= retiring;
}

fn take(pool: &Mutex<Pool>, size: u64,
    make: impl FnOnce(u64) -> Option<(ID3D12Resource, *mut u8)>,
) -> Option<(ID3D12Resource, *mut u8)> {
    let bytes = charged(size)?;
    trim(pool);
    {
        let mut p = pool.lock().unwrap_or_else(|e| e.into_inner());
        if bytes > p.limit.saturating_sub(p.bytes()) { return None; }
        p.pending += bytes;
    }
    // The reservation bounds concurrent creators without serialising driver
    // allocation/residency under a Rust mutex. This allocator never reuses data.
    let made = make(size).filter(|(_, data)| !data.is_null());
    let mut p = pool.lock().unwrap_or_else(|e| e.into_inner());
    p.pending -= bytes;
    if let Some((buffer, _)) = &made { p.held.push(Held { buffer: buffer.clone(), bytes }); }
    made
}

pub(super) fn allocate(host: &Host, size: u64) -> Option<(ID3D12Resource, *mut u8)> {
    if !on() { return None; }
    let software = software_backing();
    let room = software || (host.mapped_card_memory()
        && host.video_memory().is_some_and(|[budget, used, ..]| budget.saturating_sub(used) >= MARGIN + LIMIT));
    let made = if room {
        take(&POOL, size, |bytes| {
            if software { host.upload_buffer(bytes) } else { host.gpu_constants_buffer(bytes) }
        })
    } else {
        trim(&POOL);
        None
    };
    let retained = POOL.lock().unwrap_or_else(|e| e.into_inner()).bytes();
    tracing::info!(bytes = size, retained, limit = LIMIT, gpu_local = made.is_some() && !software,
        fallback = made.is_none(), "view metadata placement (DARNER_GPU_VIEW_METADATA)");
    made
}

#[cfg(test)]
#[path = "metadata_tests.rs"]
mod tests;

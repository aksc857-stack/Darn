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
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

const ALIGN: u64 = 64 << 10;
const LIMIT: u64 = 64 << 20;
const MARGIN: u64 = 256 << 20;
static POOL: Mutex<Pool> = Mutex::new(Pool::new(LIMIT));

#[cfg(test)]
pub(super) static ADDRESS_STORES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(test)]
pub(super) static STRIDE_STORES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Last published metadata for mappings the CPU must not read (in particular
/// GPU_UPLOAD). The December 2026 software reproduction published one unchanged
/// address and one unchanged stride word 1,025 times each. The address cache
/// is consulted only in write_view_address,
/// under the existing slot lock, AFTER copied_view_address_sync has re-read the
/// current guest record. Using the caller's earlier snapshot to skip that lock
/// would miss the stale-record regression in metadata_tests.
///
/// Allocation failure retains the old path. At most SLOT_STRIDES_COUNT address
/// entries plus that many stride words (24 MiB) per heap; no extra GPU allocation.
/// DARNER_METADATA_WRITE_CACHE=0 disables suppression for matched comparisons.
/// Write-back mappings can compare their stride words directly, so allocate no
/// shadow. Their pre-existing address fast path is unchanged. GPU mappings are
/// never read by the CPU.
pub(super) struct WriteCache { addresses: Box<[AtomicU64]>, words: Box<[AtomicU32]> }

pub(super) fn write_cache_on() -> bool { crate::toggled!("DARNER_METADATA_WRITE_CACHE") }

impl WriteCache {
    pub(super) fn new(count: usize) -> Option<Self> {
        if !write_cache_on() || count == 0
            || count > darner_shader::emit::SLOT_STRIDES_COUNT as usize { return None; }
        let mut addresses = Vec::new();
        addresses.try_reserve_exact(count).ok()?;
        addresses.extend((0..count).map(|_| AtomicU64::new(0)));
        let count = darner_shader::emit::SLOT_STRIDES_COUNT as usize;
        let mut words = Vec::new();
        words.try_reserve_exact(count).ok()?;
        words.extend((0..count).map(|_| AtomicU32::new(0)));
        Some(Self { addresses: addresses.into_boxed_slice(), words: words.into_boxed_slice() })
    }

    // The per-slot mutex supplies ordering. Atomics let different slot owners
    // access their independent cache entries without another lock or unsafe.
    pub(super) fn same(&self, index: u32, address: u64) -> bool {
        self.addresses.get(index as usize).is_some_and(|old| old.load(Relaxed) == address)
    }

    pub(super) fn published(&self, index: u32, address: u64) {
        if let Some(old) = self.addresses.get(index as usize) { old.store(address, Relaxed); }
    }

    pub(super) fn same_word(&self, index: u32, word: u32) -> bool {
        self.words.get(index as usize).is_some_and(|old| old.load(Relaxed) == word)
    }

    pub(super) fn word_published(&self, index: u32, word: u32) {
        if let Some(old) = self.words.get(index as usize) { old.store(word, Relaxed); }
    }
}

static PUBLICATIONS: [[AtomicU64; 3]; 2] = [const { [const { AtomicU64::new(0) }; 3] }; 2];

/// Optional cumulative observations, not PCIe byte or timing measurements.
pub(super) fn address_publication(stored: bool) { publication(0, "address", stored); }
pub(super) fn stride_publication(stored: bool) { publication(1, "stride", stored); }

fn publication(index: usize, kind: &'static str, stored: bool) {
    if !crate::asked_for!("DARNER_METADATA_PUBLICATIONS") { return; }
    let counters = &PUBLICATIONS[index];
    counters[if stored { 1 } else { 2 }].fetch_add(1, Relaxed);
    let observations = counters[0].fetch_add(1, Relaxed) + 1;
    if observations.is_multiple_of(65536) {
        tracing::info!(kind, observations, mapped_stores = counters[1].load(Relaxed),
            unchanged_stores_avoided = counters[2].load(Relaxed), frame = crate::frame::current(),
            "metadata publications (DARNER_METADATA_PUBLICATIONS; concurrent cumulative CPU stores, not bus bytes)");
    }
}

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

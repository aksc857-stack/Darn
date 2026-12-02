//! Optional GPU-upload storage for table constant snapshots. These destinations
//! are only written by the CPU; submission still performs the existing ordered
//! fills, including card-step redirection. CPU-readable mirrors, shared scratch,
//! and generic copy sources are deliberately outside this allocator.
//!
//! The RTX 4080 capability query on 2026-12-02 reported GPUUploadHeapSupported.
//! GPU reads of these constants can therefore avoid demand reads over PCIe.
//! Opt-in while measured: DARNER_GPU_CONSTANTS=1. A 64 MiB process-wide limit,
//! 64 KiB pages and a local-budget margin avoid repeating TABLE_COPY's eager
//! 1 MiB-per-list residency regression. The existing scratch path is the fallback.
//!
//! The pool retains every page until neither a recording lease nor an external
//! COM reference remains. In particular, clearing a completed list cannot let
//! another recorder overwrite a page still named by a descriptor or later part.

use super::*;
use std::sync::Arc;

const PAGE: u64 = 64 << 10;
const LIMIT: u64 = 64 << 20;
const MARGIN: u64 = 256 << 20;
const SCAN: usize = 64;
static POOL: Mutex<Pool> = Mutex::new(Pool::new(LIMIT));
static ROOM: Mutex<Option<(u64, bool)>> = Mutex::new(None);
static COUNTS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

pub(super) fn on() -> bool { crate::asked_for!("DARNER_GPU_CONSTANTS") }

fn software_backing() -> bool {
    #[cfg(test)]
    { crate::switch::on("DARNER_GPU_CONSTANTS_TEST_UPLOAD") }
    #[cfg(not(test))]
    { false }
}

fn room(host: &Host) -> bool {
    if software_backing() { return true; }
    let now = now_ms();
    let mut cached = ROOM.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, enough)) = *cached && now.saturating_sub(at) < 100 { return enough; }
    let enough = host.video_memory().is_some_and(|[budget, used, ..]| budget.saturating_sub(used) >= MARGIN + PAGE);
    *cached = Some((now, enough));
    enough
}

fn aligned_len(len: u64) -> Option<u64> {
    (len != 0 && len <= PAGE).then(|| len.next_multiple_of(256))
}

struct Page {
    buffer: ID3D12Resource,
    data: usize,
    gpu: u64,
}
// SAFETY: the resource is free-threaded. Only its recording lease writes the
// mapping, into disjoint allocations, until completion releases that lease.
unsafe impl Send for Page {}
// SAFETY: shared references expose immutable metadata; mapped writes obey the
// exclusive recording lease and the caller's existing submission ordering.
unsafe impl Sync for Page {}

struct Pool {
    pages: Vec<Arc<Page>>,
    pending: u64,
    cursor: usize,
    limit: u64,
}

impl Pool {
    const fn new(limit: u64) -> Self { Self { pages: Vec::new(), pending: 0, cursor: 0, limit } }
    fn bytes(&self) -> u64 { self.pages.len() as u64 * PAGE + self.pending }
}

fn reusable(page: &Arc<Page>) -> bool {
    Arc::strong_count(page) == 1 && references(&page.buffer) == 1
}

fn take(pool: &Mutex<Pool>, host: &Host) -> Option<Arc<Page>> {
    if !room(host) { return None; }
    {
        let mut p = pool.lock().unwrap_or_else(|e| e.into_inner());
        let count = p.pages.len();
        let start = p.cursor;
        // Bound polling of descriptor-held pages. A missed page means ordinary
        // upload scratch this time, never a wait or omission of the constants.
        for step in 0..count.min(SCAN) {
            let index = (start + step) % count;
            if reusable(&p.pages[index]) {
                let page = p.pages[index].clone();
                p.cursor = (index + 1) % count;
                COUNTS[2].fetch_add(1, Ordering::Relaxed);
                return Some(page);
            }
        }
        p.cursor = if count == 0 { 0 } else { (start + count.min(SCAN)) % count };
        if p.bytes() + PAGE > p.limit { return None; }
        p.pending += PAGE;
    }
    // Resource creation/residency may wait. Reserve budget above, but do not
    // hold the pool lock across the driver call.
    let made = if software_backing() { host.upload_buffer(PAGE) } else { host.gpu_constants_buffer(PAGE) };
    let made = made.and_then(|(buffer, data)| {
        // SAFETY: a query of the live buffer just allocated.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        if data.is_null() || gpu == 0 { return None; }
        name(&buffer, || "write-only constant snapshots".into());
        Some(Arc::new(Page { buffer, data: data as usize, gpu }))
    });
    let mut p = pool.lock().unwrap_or_else(|e| e.into_inner());
    p.pending -= PAGE;
    if let Some(page) = &made { p.pages.push(page.clone()); }
    made
}

fn trim(pool: &Mutex<Pool>) {
    let mut gone = Vec::new();
    {
        let mut p = pool.lock().unwrap_or_else(|e| e.into_inner());
        let mut i = 0;
        while i < p.pages.len() {
            if reusable(&p.pages[i]) { gone.push(p.pages.swap_remove(i)); }
            else { i += 1; }
        }
        p.cursor = 0;
    }
    drop(gone);
}

#[derive(Default)]
pub(super) struct Arena {
    pages: Vec<Arc<Page>>,
    used: u64,
}

impl Arena {
    pub(super) fn allocate(&mut self, host: &Host, len: u64) -> Option<(ID3D12Resource, u64, *mut u8)> {
        let aligned = aligned_len(len)?;
        if !software_backing() && !host.mapped_card_memory() { return None; }
        let result = self.allocate_from(&POOL, host, aligned);
        if result.is_some() {
            COUNTS[0].fetch_add(1, Ordering::Relaxed);
            COUNTS[1].fetch_add(len, Ordering::Relaxed);
        } else { COUNTS[3].fetch_add(1, Ordering::Relaxed); }
        result
    }

    fn allocate_from(&mut self, pool: &Mutex<Pool>, host: &Host, aligned: u64) -> Option<(ID3D12Resource, u64, *mut u8)> {
        if self.pages.is_empty() || self.used + aligned > PAGE {
            self.pages.push(take(pool, host)?);
            self.used = 0;
        }
        let page = self.pages.last()?;
        let at = self.used;
        self.used += aligned;
        Some((page.buffer.clone(), page.gpu + at, (page.data + at as usize) as *mut u8))
    }

    /// Called only at completed submission/recording ownership boundaries.
    pub(super) fn clear(&mut self) { self.pages.clear(); self.used = 0; }
    pub(super) fn bytes(&self) -> u64 { self.pages.len() as u64 * PAGE }
}

pub(super) fn log(frames: f64) {
    if !on() {
        trim(&POOL);
        return;
    }
    if host().is_some_and(|h| !room(h)) { trim(&POOL); }
    let c: Vec<_> = COUNTS.iter().map(|v| v.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    let p = POOL.lock().unwrap_or_else(|e| e.into_inner());
    tracing::info!("GPU constant snapshots per frame: {:.1} allocations {:.1} KB, {:.1} reused pages, {:.1} pool/room fallbacks; {} pages {:.1} MB retained, limit {} MB (DARNER_GPU_CONSTANTS)",
        c[0], c[1] / 1024.0, c[2], c[3], p.pages.len(), p.bytes() as f64 / (1024.0 * 1024.0), p.limit >> 20);
}

#[cfg(test)]
#[path = "gpu_constants_tests.rs"]
mod tests;

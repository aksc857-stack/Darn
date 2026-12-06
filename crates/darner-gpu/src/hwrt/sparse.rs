//! Tiled (reserved) buffers for hardware ray-tracing structures and the
//! sanitized positions/indices work pool (ported from larp v1.1.0's
//! `crates/larp-gpu/src/sparse.rs`, adapted to Darner's `hwrt`).
//!
//! A [`Sparse`] is a D3D12 reserved buffer (`CreateReservedResource`): its GPU
//! virtual address range spans its full declared width, while physical card
//! memory is mapped chunk by chunk (whole 64 KiB tiles) via
//! `ID3D12CommandQueue::UpdateTileMappings`. Backing memory is carved from
//! 16 MiB default heaps (`D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS`), tracked in
//! `crate::cardledger` per [`Class`] and released back to D3D12 once empty
//! beyond one spare heap per class.
//!
//! Reserved resources require D3D12 tiled resources tier 1
//! (`D3D12_FEATURE_D3D12_OPTIONS`); below tier 1, under Wine by default
//! (`DARNER_WINE_NO_SPARSE`, `=0` to undo — avoids NVIDIA vkd3d
//! `vkQueueBindSparse` VA-space crashes), or with `DARNER_RT_WHOLE` set (for
//! frame captures), [`Sparse::new`] returns `None` and the caller falls back
//! to Darner's existing placed/committed buffer paths.
//!
//! Acceleration structure memory restrictions (DXR specification):
//! - A physical tile must never be mapped into an acceleration-structure buffer
//!   and a non-AS buffer simultaneously. [`Class::Structures`] and
//!   [`Class::Positions`] therefore use completely disjoint tile heap pools.
//! - Mapping a tile into or out of an acceleration structure invalidates its
//!   contents. Every live allocation holds a [`Span`] covering its chunks: new
//!   chunks are mapped on `host.queue()` before [`Sparse::span`] returns (ahead
//!   of any command list recording or submission that references them), and a
//!   chunk is unmapped to `NULL` only after all [`Span`]s covering it have been
//!   dropped (past GPU retirement) and it has sat idle for [`IDLE_US`]. Backing
//!   tiles are returned to their heap pool only after the `NULL`
//!   `UpdateTileMappings` submission retires via `crate::host::retire`.
//!
//! Opt-in behind `DARNER_HW_RT_SPARSE=1` (off by default until multi-card
//! validation).
//!
//! Lock order:
//! `SEND_LOCK` -> `SPARSE` -> `TILE_POOLS` (never reversed).
//! `ARENAS` / `POSITIONS` may take `SPARSE` (via `Sparse::span`), never under
//! `SPARSE` or `SEND_LOCK`. `CreateHeap` runs outside `TILE_POOLS` so D3D12
//! release callbacks cannot invert lock order.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;
use windows::core::Interface;

/// D3D12 tile size (64 KiB).
pub(crate) const TILE: u64 = D3D12_TILED_RESOURCE_TILE_SIZE_IN_BYTES as u64;

/// Chunk size for ray-tracing structure arenas (64 KiB = 1 tile, as larp's `BLOCK_CHUNK`).
pub(crate) const STRUCTURE_CHUNK: u64 = 64 << 10;

/// Chunk size for the positions/work pool (256 KiB = 4 tiles).
pub(crate) const POSITIONS_CHUNK: u64 = 256 << 10;

/// Virtual size of each reserved BLAS arena (256 MiB VA space, 0 physical VRAM initially).
const STRUCTURE_ARENA_BYTES: u64 = 256 << 20;

/// Virtual size of each reserved positions/work pool (64 MiB VA space, 0 physical VRAM initially).
const POSITIONS_ARENA_BYTES: u64 = 64 << 20;

/// Size of each backing physical tile heap (16 MiB = 256 tiles of 64 KiB).
const TILE_HEAP_BYTES: u64 = 16 << 20;
const TILE_HEAP_TILES: usize = (TILE_HEAP_BYTES / TILE) as usize;
const TILE_HEAP_WORDS: usize = TILE_HEAP_TILES / 64;

/// Empty backing tile heaps kept per class before releasing extras back to D3D12.
const TILE_HEAP_SPARE: usize = 1;

/// How long a mapped chunk stays idle with zero users before being unmapped (2 s, as larp).
const IDLE_US: u64 = 2_000_000;

/// Minimum interval between periodic idle-unmap sweeps (250 ms).
const SWEEP_INTERVAL_US: u64 = 250_000;

/// Whether tiled (reserved) RT memory is enabled (`DARNER_HW_RT_SPARSE=1`, off by default).
pub(crate) fn enabled() -> bool {
    let on = crate::asked_for!("DARNER_HW_RT_SPARSE");
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        if on {
            tracing::info!("hwrt: tiled (reserved) RT memory enabled (DARNER_HW_RT_SPARSE=1)");
        }
    });
    on
}

/// Which kind of RT buffer a [`Sparse`] backs (kept in disjoint tile heap pools).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(usize)]
pub(crate) enum Class {
    /// Sanitized vertex positions / clamped index work pool.
    Positions = 0,
    /// Ray-tracing acceleration structures (BLAS arenas and TLASes).
    Structures = 1,
}

const CLASSES: usize = 2;

impl Class {
    fn ledger_kind(self) -> crate::cardledger::Kind {
        match self {
            Class::Positions => crate::cardledger::Kind::RtScratch,
            Class::Structures => crate::cardledger::Kind::AccelStructure,
        }
    }
}

// ---------------------------------------------------------------------------
// Backing physical tile heap pool (per Class)
// ---------------------------------------------------------------------------

struct TileHeapHandle(ID3D12Heap);

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for TileHeapHandle {}
// SAFETY: as above.
unsafe impl Sync for TileHeapHandle {}

struct TileHeap<H> {
    heap: H,
    used: [u64; TILE_HEAP_WORDS],
    free: usize,
}

impl<H> TileHeap<H> {
    fn new(heap: H) -> Self {
        Self { heap, used: [0u64; TILE_HEAP_WORDS], free: TILE_HEAP_TILES }
    }

    fn try_take(&mut self, tiles: usize) -> Option<u32> {
        if self.free < tiles {
            return None;
        }
        let start = super::first_free_run(&self.used, tiles)?;
        super::mark_units(&mut self.used, start, tiles, true);
        self.free -= tiles;
        Some(start as u32)
    }

    fn give_back(&mut self, start: u32, tiles: usize) -> bool {
        super::mark_units(&mut self.used, start as usize, tiles, false);
        self.free += tiles;
        self.free == TILE_HEAP_TILES
    }
}

struct TilePool<H> {
    heaps: Vec<Option<TileHeap<H>>>,
}

impl<H> TilePool<H> {
    fn new() -> Self {
        Self { heaps: Vec::new() }
    }

    /// Fullest partially-used heap first so draining heaps empty out and can be
    /// released back to D3D12; falls back to an empty spare if needed.
    fn take_existing(&mut self, tiles: usize) -> Option<(usize, u32)> {
        let mut best: Option<(usize, usize)> = None;
        let mut spare: Option<usize> = None;
        for (idx, slot) in self.heaps.iter().enumerate() {
            let Some(h) = slot.as_ref() else { continue };
            if h.free < tiles {
                continue;
            }
            if h.free == TILE_HEAP_TILES {
                if spare.is_none() {
                    spare = Some(idx);
                }
                continue;
            }
            if best.is_none_or(|(_, bf)| h.free < bf) {
                best = Some((idx, h.free));
            }
        }
        let idx = best.map(|(i, _)| i).or(spare)?;
        let start = self.heaps[idx].as_mut()?.try_take(tiles)?;
        Some((idx, start))
    }

    fn push_new(&mut self, heap: H, tiles: usize) -> (usize, u32) {
        let mut th = TileHeap::new(heap);
        let start = th.try_take(tiles).expect("fresh tile heap fits chunk");
        if let Some(idx) = self.heaps.iter().position(Option::is_none) {
            self.heaps[idx] = Some(th);
            (idx, start)
        } else {
            let idx = self.heaps.len();
            self.heaps.push(Some(th));
            (idx, start)
        }
    }

    /// Returns `tiles` to heap `idx`; drops and returns the heap handle if it
    /// became completely empty and at least [`TILE_HEAP_SPARE`] other empty
    /// heaps remain.
    fn put_back(&mut self, idx: usize, start: u32, tiles: usize) -> Option<H> {
        let became_empty = self.heaps.get_mut(idx)?.as_mut()?.give_back(start, tiles);
        if !became_empty {
            return None;
        }
        let empty_count = self.heaps.iter().flatten().filter(|h| h.free == TILE_HEAP_TILES).count();
        if empty_count > TILE_HEAP_SPARE {
            self.heaps[idx].take().map(|h| h.heap)
        } else {
            None
        }
    }
}

fn tile_pools() -> &'static [Mutex<TilePool<TileHeapHandle>>; CLASSES] {
    static POOLS: OnceLock<[Mutex<TilePool<TileHeapHandle>>; CLASSES]> = OnceLock::new();
    POOLS.get_or_init(|| std::array::from_fn(|_| Mutex::new(TilePool::new())))
}

/// Physical tiles carved from a [`Class`]'s tile heap pool. Dropped only after
/// the `NULL` `UpdateTileMappings` that unmapped them has retired on the GPU.
struct Tiles {
    heap: ID3D12Heap,
    pool_idx: usize,
    start_tile: u32,
    tile_count: u32,
    class: Class,
}

// SAFETY: D3D12 heaps are free-threaded.
unsafe impl Send for Tiles {}
// SAFETY: as above.
unsafe impl Sync for Tiles {}

impl Drop for Tiles {
    fn drop(&mut self) {
        let released = {
            let mut pool = tile_pools()[self.class as usize].lock().unwrap_or_else(|e| e.into_inner());
            pool.put_back(self.pool_idx, self.start_tile, self.tile_count as usize)
        };
        if let Some(handle) = released {
            HEAPS_LIVE[self.class as usize].fetch_sub(1, Ordering::Relaxed);
            HEAPS_RELEASED[self.class as usize].fetch_add(1, Ordering::Relaxed);
            // Drop outside the pool lock.
            drop(handle);
        }
    }
}

fn take_tiles(device: &ID3D12Device, class: Class, bytes: u64) -> Option<Tiles> {
    if bytes == 0 || !bytes.is_multiple_of(TILE) || bytes > TILE_HEAP_BYTES {
        return None;
    }
    let count = (bytes / TILE) as usize;
    {
        let mut pool = tile_pools()[class as usize].lock().unwrap_or_else(|e| e.into_inner());
        if let Some((pool_idx, start_tile)) = pool.take_existing(count) {
            let heap = pool.heaps[pool_idx].as_ref()?.heap.0.clone();
            return Some(Tiles { heap, pool_idx, start_tile, tile_count: count as u32, class });
        }
    }
    // Create the backing heap outside `tile_pools()` to avoid lock-order inversion.
    let mut made: Option<ID3D12Heap> = None;
    // SAFETY: plain default heap creation for tiled buffer backing.
    unsafe {
        device.CreateHeap(
            &D3D12_HEAP_DESC {
                SizeInBytes: TILE_HEAP_BYTES,
                Properties: D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                Alignment: 0,
                Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
            },
            &mut made,
        )
    }
    .ok()?;
    let heap = made?;
    crate::cardledger::heap(&heap, class.ledger_kind());
    let mut pool = tile_pools()[class as usize].lock().unwrap_or_else(|e| e.into_inner());
    if let Some((pool_idx, start_tile)) = pool.take_existing(count) {
        let existing = pool.heaps[pool_idx].as_ref()?.heap.0.clone();
        drop(pool);
        drop(heap);
        return Some(Tiles { heap: existing, pool_idx, start_tile, tile_count: count as u32, class });
    }
    let clone = heap.clone();
    let (pool_idx, start_tile) = pool.push_new(TileHeapHandle(heap), count);
    HEAPS_LIVE[class as usize].fetch_add(1, Ordering::Relaxed);
    Some(Tiles { heap: clone, pool_idx, start_tile, tile_count: count as u32, class })
}

// ---------------------------------------------------------------------------
// Sparse reserved buffer + Span lifecycle
// ---------------------------------------------------------------------------

/// A reserved buffer mapped on demand in `chunk`-byte (whole-tile) increments.
pub(crate) struct Sparse {
    id: u64,
    resource: ID3D12Resource,
    gpu_va: u64,
    width: u64,
    chunk: u64,
    class: Class,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Sparse {}
// SAFETY: as above.
unsafe impl Sync for Sparse {}

/// Keeps chunks `first..=last` of a [`Sparse`] mapped until dropped.
pub(crate) struct Span {
    sparse: Arc<Sparse>,
    first: u32,
    last: u32,
}

struct Chunk {
    users: u32,
    tiles: Tiles,
    mapped: bool,
    idle_at: Option<u64>,
}

struct Entry {
    resource: ID3D12Resource,
    chunk: u64,
    width: u64,
    class: Class,
    chunks: BTreeMap<u32, Chunk>,
    dead: bool,
}

struct Registry {
    buffers: BTreeMap<u64, Entry>,
    next: u64,
    to_map: BTreeSet<(u64, u32)>,
    idle: VecDeque<(u64, u64, u32)>,
    dead: Vec<u64>,
}

// SAFETY: D3D12 resources and heaps are free-threaded.
unsafe impl Send for Registry {}

static SPARSE: Mutex<Registry> = Mutex::new(Registry {
    buffers: BTreeMap::new(),
    next: 0,
    to_map: BTreeSet::new(),
    idle: VecDeque::new(),
    dead: Vec::new(),
});

/// Serialises `UpdateTileMappings` flushes so no caller returns from
/// [`Sparse::span`] while any chunk in its span is still unmapped on the queue.
static SEND_LOCK: Mutex<()> = Mutex::new(());

static PENDING_MAPS: AtomicBool = AtomicBool::new(false);
static PENDING_UNMAPS: AtomicBool = AtomicBool::new(false);
static LAST_SWEEP_US: AtomicU64 = AtomicU64::new(0);
static TIER: AtomicI32 = AtomicI32::new(-1);

static BUFFERS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static RESERVED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static HELD: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static MAPPED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static WHOLE: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static REFUSED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static MAPS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static UNMAPS: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static HEAPS_LIVE: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];
static HEAPS_RELEASED: [AtomicU64; CLASSES] = [const { AtomicU64::new(0) }; CLASSES];

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    SPARSE.lock().unwrap_or_else(|e| e.into_inner())
}

fn tier(device: &ID3D12Device) -> i32 {
    let known = TIER.load(Ordering::Relaxed);
    if known >= 0 {
        return known;
    }
    let mut options = D3D12_FEATURE_DATA_D3D12_OPTIONS::default();
    // SAFETY: plain feature query into a struct of its size.
    let asked = unsafe {
        device.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS,
            (&raw mut options).cast(),
            size_of_val(&options) as u32,
        )
    };
    let mut tier = if asked.is_ok() { options.TiledResourcesTier.0 } else { 0 };
    let no_sparse = match std::env::var("DARNER_WINE_NO_SPARSE") {
        Ok(v) => v != "0",
        Err(_) => crate::resource::on_wine(),
    };
    if tier >= D3D12_TILED_RESOURCES_TIER_1.0 && no_sparse {
        tracing::warn!(
            tier,
            "DARNER_WINE_NO_SPARSE: no reserved RT buffers (NVIDIA GPU VA mapping crash under Wine); \
             falling back to placed/committed RT buffers (DARNER_WINE_NO_SPARSE=0 to undo)"
        );
        tier = 0;
        TIER.store(tier, Ordering::Relaxed);
        return tier;
    }
    if tier >= D3D12_TILED_RESOURCES_TIER_1.0 && std::env::var_os("DARNER_RT_WHOLE").is_some() {
        tracing::info!(
            tier,
            "DARNER_RT_WHOLE: RT structure and positions buffers are made whole although the host device has tiled resources"
        );
        tier = 0;
        TIER.store(tier, Ordering::Relaxed);
        return tier;
    }
    TIER.store(tier, Ordering::Relaxed);
    if tier < D3D12_TILED_RESOURCES_TIER_1.0 {
        tracing::warn!(tier, "hwrt sparse: host device lacks tiled resources tier 1; falling back to whole buffers");
    } else {
        tracing::info!(tier, "hwrt sparse: tiled resources tier {tier} active for reserved RT buffers");
    }
    tier
}

pub(crate) fn whole(class: Class) {
    WHOLE[class as usize].fetch_add(1, Ordering::Relaxed);
}

impl Sparse {
    /// Creates a reserved buffer of `size` bytes (rounded up to `chunk`, whole
    /// 64 KiB tiles) in `state` with UAV enabled and all tiles initially NULL.
    pub(crate) fn new(
        size: u64,
        chunk: u64,
        state: D3D12_RESOURCE_STATES,
        class: Class,
    ) -> Option<Arc<Sparse>> {
        let host = crate::host::host()?;
        if tier(&host.device) < D3D12_TILED_RESOURCES_TIER_1.0 || chunk == 0 || !chunk.is_multiple_of(TILE) {
            return None;
        }
        let width = size.max(1).next_multiple_of(chunk);
        if width / chunk > u64::from(u32::MAX) {
            return None;
        }
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: width,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            ..Default::default()
        };
        let mut made: Option<ID3D12Resource> = None;
        // SAFETY: plain reserved buffer creation.
        let r = unsafe { host.device.CreateReservedResource(&desc, state, None, &mut made) };
        let Some(resource) = r.as_ref().ok().and(made) else {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| {
                tracing::warn!(
                    error = ?r.err(),
                    size,
                    "hwrt sparse: CreateReservedResource failed; falling back to whole buffers (said once)"
                );
            });
            return None;
        };
        // SAFETY: live D3D12 buffer resource.
        let gpu_va = unsafe { resource.GetGPUVirtualAddress() };
        let id = {
            let mut r = registry();
            let id = r.next;
            r.next += 1;
            r.buffers.insert(
                id,
                Entry { resource: resource.clone(), chunk, width, class, chunks: BTreeMap::new(), dead: false },
            );
            id
        };
        BUFFERS[class as usize].fetch_add(1, Ordering::Relaxed);
        RESERVED[class as usize].fetch_add(width, Ordering::Relaxed);
        Some(Arc::new(Sparse { id, resource, gpu_va, width, chunk, class }))
    }

    pub(crate) fn resource(&self) -> &ID3D12Resource {
        &self.resource
    }

    pub(crate) fn gpu_va(&self) -> u64 {
        self.gpu_va
    }

    /// Pins and maps every chunk touched by `[at, at + len)`. Every chunk is
    /// guaranteed to have its `UpdateTileMappings` queued on `host.queue()`
    /// before this method returns.
    pub(crate) fn span(self: &Arc<Self>, at: u64, len: u64) -> Option<Span> {
        let (first, last) = chunk_range(at, len, self.width, self.chunk)?;
        let host = crate::host::host()?;
        let mut need_flush = false;
        {
            let mut r = registry();
            let Registry { buffers, to_map, .. } = &mut *r;
            let entry = buffers.get_mut(&self.id)?;
            for c in first..=last {
                if let Some(k) = entry.chunks.get_mut(&c) {
                    k.users += 1;
                    k.idle_at = None;
                    if !k.mapped {
                        need_flush = true;
                    }
                    continue;
                }
                match take_tiles(&host.device, self.class, self.chunk) {
                    Some(tiles) => {
                        entry.chunks.insert(c, Chunk { users: 1, tiles, mapped: false, idle_at: None });
                        to_map.insert((self.id, c));
                        HELD[self.class as usize].fetch_add(self.chunk, Ordering::Relaxed);
                        need_flush = true;
                    }
                    None => {
                        if c > first {
                            release(&mut r, self.id, first, c - 1);
                        }
                        REFUSED[self.class as usize].fetch_add(1, Ordering::Relaxed);
                        static SAID: std::sync::Once = std::sync::Once::new();
                        SAID.call_once(|| {
                            tracing::warn!(
                                bytes = self.chunk,
                                "hwrt sparse: no tile heap memory for a chunk; allocation refused (said once, counted)"
                            );
                        });
                        return None;
                    }
                }
            }
            if !r.to_map.is_empty() {
                PENDING_MAPS.store(true, Ordering::Release);
            }
        }
        if need_flush {
            flush_maps(host);
        }
        Some(Span { sparse: self.clone(), first, last })
    }
}

impl Drop for Sparse {
    fn drop(&mut self) {
        let ended = {
            let mut r = registry();
            let Some(entry) = r.buffers.get_mut(&self.id) else { return };
            let before = entry.chunks.len() as u64;
            entry.chunks.retain(|_, k| k.mapped);
            let freed = before - entry.chunks.len() as u64;
            HELD[self.class as usize].fetch_sub(freed * self.chunk, Ordering::Relaxed);
            if entry.chunks.is_empty() {
                RESERVED[self.class as usize].fetch_sub(self.width, Ordering::Relaxed);
                BUFFERS[self.class as usize].fetch_sub(1, Ordering::Relaxed);
                r.buffers.remove(&self.id).map(|e| e.resource)
            } else {
                entry.dead = true;
                r.dead.push(self.id);
                PENDING_UNMAPS.store(true, Ordering::Release);
                None
            }
        };
        if let Some(resource) = ended {
            crate::host::retire_resource(resource);
        }
    }
}

impl Drop for Span {
    fn drop(&mut self) {
        release(&mut registry(), self.sparse.id, self.first, self.last);
    }
}

fn chunk_range(at: u64, len: u64, width: u64, chunk: u64) -> Option<(u32, u32)> {
    if at >= width || chunk == 0 {
        return None;
    }
    let end = at.saturating_add(len.max(1)).min(width);
    Some(((at / chunk) as u32, ((end - 1) / chunk) as u32))
}

fn release(r: &mut Registry, id: u64, first: u32, last: u32) {
    let Registry { buffers, to_map, idle, .. } = r;
    let Some(entry) = buffers.get_mut(&id) else { return };
    let now = crate::host::now_us();
    for c in first..=last {
        let Some(k) = entry.chunks.get_mut(&c) else { continue };
        k.users = k.users.saturating_sub(1);
        if k.users > 0 {
            continue;
        }
        if k.mapped {
            k.idle_at = Some(now);
            idle.push_back((now, id, c));
            PENDING_UNMAPS.store(true, Ordering::Release);
        } else {
            entry.chunks.remove(&c);
            to_map.remove(&(id, c));
            HELD[entry.class as usize].fetch_sub(entry.chunk, Ordering::Relaxed);
        }
    }
}

struct Op {
    resource: ID3D12Resource,
    tile: u32,
    tiles: u32,
    heap: Option<(ID3D12Heap, u32)>,
}

/// Submits all queued chunk mappings on `host.queue()` under `SEND_LOCK`.
fn flush_maps(host: &crate::host::Host) {
    let _send = SEND_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if !PENDING_MAPS.load(Ordering::Acquire) {
        return;
    }
    let mut maps = Vec::new();
    {
        let mut r = registry();
        let Registry { buffers, to_map, .. } = &mut *r;
        for (id, c) in std::mem::take(to_map) {
            let Some(e) = buffers.get_mut(&id) else { continue };
            let Some(k) = e.chunks.get_mut(&c) else { continue };
            if k.mapped {
                continue;
            }
            k.mapped = true;
            let tiles = (e.chunk / TILE) as u32;
            maps.push(Op {
                resource: e.resource.clone(),
                tile: c * tiles,
                tiles,
                heap: Some((k.tiles.heap.clone(), k.tiles.start_tile)),
            });
            MAPPED[e.class as usize].fetch_add(1, Ordering::Relaxed);
            MAPS[e.class as usize].fetch_add(1, Ordering::Relaxed);
        }
        PENDING_MAPS.store(!to_map.is_empty(), Ordering::Release);
    }
    if !maps.is_empty() {
        update(host.queue(), &mut maps);
    }
}

/// Periodically unmaps chunks idle for [`IDLE_US`] and dead reserved buffers,
/// retiring their backing [`Tiles`] so physical memory returns to the heap pool
/// only after the `NULL` `UpdateTileMappings` has executed on the GPU.
pub(crate) fn sweep_idle() {
    if !PENDING_UNMAPS.load(Ordering::Acquire) {
        return;
    }
    let now = crate::host::now_us();
    let last = LAST_SWEEP_US.load(Ordering::Relaxed);
    if now.saturating_sub(last) < SWEEP_INTERVAL_US {
        return;
    }
    if LAST_SWEEP_US.compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    let Some(host) = crate::host::host() else { return };
    let _send = SEND_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut unmaps = Vec::new();
    let mut back: Vec<Tiles> = Vec::new();
    let mut ended: Vec<ID3D12Resource> = Vec::new();
    {
        let mut r = registry();
        let Registry { buffers, idle, dead, .. } = &mut *r;
        while let Some(&(at, id, c)) = idle.front() {
            if at.saturating_add(IDLE_US) > now {
                break;
            }
            idle.pop_front();
            let Some(e) = buffers.get_mut(&id).filter(|e| !e.dead) else { continue };
            if !e.chunks.get(&c).is_some_and(|k| k.mapped && k.users == 0 && k.idle_at == Some(at)) {
                continue;
            }
            let Some(k) = e.chunks.remove(&c) else { continue };
            let tiles = (e.chunk / TILE) as u32;
            unmaps.push(Op { resource: e.resource.clone(), tile: c * tiles, tiles, heap: None });
            back.push(k.tiles);
            let class = e.class as usize;
            MAPPED[class].fetch_sub(1, Ordering::Relaxed);
            UNMAPS[class].fetch_add(1, Ordering::Relaxed);
            HELD[class].fetch_sub(e.chunk, Ordering::Relaxed);
        }
        for id in std::mem::take(dead) {
            let Some(e) = buffers.remove(&id) else { continue };
            let (tiles, class) = ((e.chunk / TILE) as u32, e.class as usize);
            for (c, k) in e.chunks {
                unmaps.push(Op { resource: e.resource.clone(), tile: c * tiles, tiles, heap: None });
                back.push(k.tiles);
                MAPPED[class].fetch_sub(1, Ordering::Relaxed);
                UNMAPS[class].fetch_add(1, Ordering::Relaxed);
                HELD[class].fetch_sub(e.chunk, Ordering::Relaxed);
            }
            RESERVED[class].fetch_sub(e.width, Ordering::Relaxed);
            BUFFERS[class].fetch_sub(1, Ordering::Relaxed);
            ended.push(e.resource);
        }
        PENDING_UNMAPS.store(!idle.is_empty() || !dead.is_empty(), Ordering::Release);
    }
    if !unmaps.is_empty() {
        update(host.queue(), &mut unmaps);
    }
    if !back.is_empty() || !ended.is_empty() {
        crate::host::retire((ended, back));
    }
}

fn update(queue: &ID3D12CommandQueue, ops: &mut [Op]) {
    let key = |o: &Op| (o.resource.as_raw() as usize, o.heap.as_ref().map_or(0, |h| h.0.as_raw() as usize));
    ops.sort_by_key(key);
    let _cq = crate::host::compute_queue::to_queue(queue);
    for group in ops.chunk_by(|a, b| key(a) == key(b)) {
        let coords: Vec<D3D12_TILED_RESOURCE_COORDINATE> =
            group.iter().map(|o| D3D12_TILED_RESOURCE_COORDINATE { X: o.tile, Y: 0, Z: 0, Subresource: 0 }).collect();
        let sizes: Vec<D3D12_TILE_REGION_SIZE> = group
            .iter()
            .map(|o| D3D12_TILE_REGION_SIZE { NumTiles: o.tiles, UseBox: false.into(), ..Default::default() })
            .collect();
        let flags: Vec<D3D12_TILE_RANGE_FLAGS> = group
            .iter()
            .map(|o| if o.heap.is_some() { D3D12_TILE_RANGE_FLAG_NONE } else { D3D12_TILE_RANGE_FLAG_NULL })
            .collect();
        let offsets: Vec<u32> = group.iter().map(|o| o.heap.as_ref().map_or(0, |h| h.1)).collect();
        let counts: Vec<u32> = group.iter().map(|o| o.tiles).collect();
        let n = group.len() as u32;
        // SAFETY: live queue, reserved buffer, and heap (when mapping); arrays
        // have length `n` and stay alive across the call; regions lie inside
        // the buffer and heap ranges inside their backing tile heap.
        unsafe {
            queue.UpdateTileMappings(
                &group[0].resource,
                n,
                Some(coords.as_ptr()),
                Some(sizes.as_ptr()),
                group[0].heap.as_ref().map(|h| &h.0),
                n,
                Some(flags.as_ptr()),
                Some(offsets.as_ptr()),
                Some(counts.as_ptr()),
                D3D12_TILE_MAPPING_FLAG_NONE,
            );
        }
    }
    drop(_cq);
    crate::host::tiles_mapped_on(queue);
}

// ---------------------------------------------------------------------------
// Virtual free-list sub-allocator over reserved buffers (BLAS + Positions)
// ---------------------------------------------------------------------------

/// Coalescing first-fit free list over a `[0, capacity)` byte range.
struct FreeList {
    /// Map of `start -> len` for each disjoint free range.
    free: BTreeMap<u64, u64>,
}

impl FreeList {
    fn new(capacity: u64) -> Self {
        let mut free = BTreeMap::new();
        if capacity > 0 {
            free.insert(0, capacity);
        }
        Self { free }
    }

    fn alloc(&mut self, len: u64, align: u64) -> Option<u64> {
        let align = align.max(1);
        let len = len.max(1).next_multiple_of(align);
        let mut chosen = None;
        for (&start, &avail) in &self.free {
            let aligned = start.next_multiple_of(align);
            let pad = aligned.saturating_sub(start);
            if avail >= pad.saturating_add(len) {
                chosen = Some((start, avail, aligned));
                break;
            }
        }
        let (start, avail, aligned) = chosen?;
        self.free.remove(&start);
        if aligned > start {
            self.free.insert(start, aligned - start);
        }
        let tail_start = aligned + len;
        let end = start + avail;
        if tail_start < end {
            self.free.insert(tail_start, end - tail_start);
        }
        Some(aligned)
    }

    fn free(&mut self, offset: u64, len: u64) {
        if len == 0 {
            return;
        }
        let mut start = offset;
        let mut end = offset + len;
        if let Some((&prev_start, &prev_len)) = self.free.range(..start).next_back()
            && prev_start + prev_len == start
        {
            self.free.remove(&prev_start);
            start = prev_start;
        }
        if let Some(&next_len) = self.free.get(&end) {
            self.free.remove(&end);
            end += next_len;
        }
        self.free.insert(start, end - start);
    }
}

struct ArenaInner {
    sparse: Arc<Sparse>,
    free: Mutex<FreeList>,
}

/// An allocation inside a [`Sparse`]: holds the mapped [`Span`] and returns
/// its virtual range to the arena's free list when dropped (after retirement).
pub(crate) struct Allocation {
    _span: Span,
    arena: Arc<ArenaInner>,
    offset: u64,
    len: u64,
}

impl Drop for Allocation {
    fn drop(&mut self) {
        self.arena.free.lock().unwrap_or_else(|e| e.into_inner()).free(self.offset, self.len);
    }
}

struct ArenaPool {
    arenas: Vec<Arc<ArenaInner>>,
    arena_bytes: u64,
    chunk: u64,
    state: D3D12_RESOURCE_STATES,
    class: Class,
    align: u64,
    label: &'static str,
}

impl ArenaPool {
    fn new(
        arena_bytes: u64,
        chunk: u64,
        state: D3D12_RESOURCE_STATES,
        class: Class,
        align: u64,
        label: &'static str,
    ) -> Self {
        Self { arenas: Vec::new(), arena_bytes, chunk, state, class, align, label }
    }

    fn alloc(&mut self, bytes: u64) -> Option<(ID3D12Resource, u64, Arc<Allocation>)> {
        let len = bytes.max(self.align).next_multiple_of(self.align);
        for arena in &self.arenas {
            let offset = arena.free.lock().unwrap_or_else(|e| e.into_inner()).alloc(len, self.align);
            if let Some(offset) = offset {
                match arena.sparse.span(offset, len) {
                    Some(span) => {
                        let res = arena.sparse.resource().clone();
                        let va = arena.sparse.gpu_va() + offset;
                        let alloc = Arc::new(Allocation {
                            _span: span,
                            arena: arena.clone(),
                            offset,
                            len,
                        });
                        return Some((res, va, alloc));
                    }
                    None => {
                        arena.free.lock().unwrap_or_else(|e| e.into_inner()).free(offset, len);
                        return None;
                    }
                }
            }
        }
        let cap = self.arena_bytes.max(len.next_multiple_of(self.chunk));
        let sparse = Sparse::new(cap, self.chunk, self.state, self.class)?;
        super::name(sparse.resource(), || format!("{} ({} MB reserved)", self.label, cap >> 20));
        let arena = Arc::new(ArenaInner { sparse, free: Mutex::new(FreeList::new(cap)) });
        let offset = arena.free.lock().unwrap_or_else(|e| e.into_inner()).alloc(len, self.align)?;
        let Some(span) = arena.sparse.span(offset, len) else {
            arena.free.lock().unwrap_or_else(|e| e.into_inner()).free(offset, len);
            return None;
        };
        let res = arena.sparse.resource().clone();
        let va = arena.sparse.gpu_va() + offset;
        self.arenas.push(arena.clone());
        let alloc = Arc::new(Allocation { _span: span, arena, offset, len });
        Some((res, va, alloc))
    }
}

fn structure_arenas() -> &'static Mutex<ArenaPool> {
    static POOL: OnceLock<Mutex<ArenaPool>> = OnceLock::new();
    POOL.get_or_init(|| {
        Mutex::new(ArenaPool::new(
            STRUCTURE_ARENA_BYTES,
            STRUCTURE_CHUNK,
            D3D12_RESOURCE_STATE_RAYTRACING_ACCELERATION_STRUCTURE,
            Class::Structures,
            D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BYTE_ALIGNMENT as u64,
            "hwrt sparse BLAS arena",
        ))
    })
}

fn positions_arenas() -> &'static Mutex<ArenaPool> {
    static POOL: OnceLock<Mutex<ArenaPool>> = OnceLock::new();
    POOL.get_or_init(|| {
        Mutex::new(ArenaPool::new(
            POSITIONS_ARENA_BYTES,
            POSITIONS_CHUNK,
            D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
            Class::Positions,
            16,
            "hwrt sparse positions/work pool",
        ))
    })
}

/// Sub-allocates a 256-byte-aligned acceleration structure slice (BLAS or TLAS)
/// inside a reserved [`Class::Structures`] arena, mapping only the 64 KiB tiles
/// touched.
pub(crate) fn alloc_structure(bytes: u64) -> Option<(ID3D12Resource, u64, Arc<Allocation>)> {
    let mut pool = structure_arenas().lock().unwrap_or_else(|e| e.into_inner());
    let out = pool.alloc(bytes);
    if out.is_none() {
        whole(Class::Structures);
    }
    out
}

/// Sub-allocates a 16-byte-aligned range inside the reserved
/// [`Class::Positions`] pool for sanitized float positions / clamped indices.
pub(crate) fn alloc_positions(bytes: u64) -> Option<(ID3D12Resource, u64, Arc<Allocation>)> {
    let mut pool = positions_arenas().lock().unwrap_or_else(|e| e.into_inner());
    let out = pool.alloc(bytes);
    if out.is_none() {
        whole(Class::Positions);
    }
    out
}

/// Periodic diagnostics log line (called from `hwrt::report_line`).
pub(crate) fn report_line() {
    if !enabled() {
        return;
    }
    sweep_idle();
    let names = ["positions", "structures"];
    for (i, label) in names.iter().enumerate() {
        let bufs = BUFFERS[i].load(Ordering::Relaxed);
        let res_mb = RESERVED[i].load(Ordering::Relaxed) >> 20;
        let held_mb = HELD[i].load(Ordering::Relaxed) >> 20;
        let mapped = MAPPED[i].load(Ordering::Relaxed);
        let heaps = HEAPS_LIVE[i].load(Ordering::Relaxed);
        let released = HEAPS_RELEASED[i].load(Ordering::Relaxed);
        let maps = MAPS[i].swap(0, Ordering::Relaxed);
        let unmaps = UNMAPS[i].swap(0, Ordering::Relaxed);
        let whole_n = WHOLE[i].load(Ordering::Relaxed);
        let refused = REFUSED[i].load(Ordering::Relaxed);
        tracing::info!(
            "hardware RT sparse {label}: {bufs} reserved buffers ({res_mb} MB VA, {held_mb} MB held, \
             {mapped} chunks mapped), {heaps} tile heaps ({} MB allocated, {released} released), \
             +{maps}/-{unmaps} chunks, {whole_n} whole, {refused} refused",
            (heaps * TILE_HEAP_BYTES) >> 20,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_range_rounds_and_clamps() {
        assert_eq!(chunk_range(0, 256, 256 << 10, 64 << 10), Some((0, 0)));
        assert_eq!(chunk_range(64 << 10, 64 << 10, 256 << 10, 64 << 10), Some((1, 1)));
        assert_eq!(chunk_range((64 << 10) - 256, 512, 256 << 10, 64 << 10), Some((0, 1)));
        assert_eq!(chunk_range(256 << 10, 16, 256 << 10, 64 << 10), None);
        assert_eq!(chunk_range(0, 0, 256 << 10, 64 << 10), Some((0, 0)));
    }

    #[test]
    fn free_list_packs_256b_and_coalesces() {
        let mut fl = FreeList::new(1024);
        let a = fl.alloc(256, 256).unwrap();
        let b = fl.alloc(256, 256).unwrap();
        let c = fl.alloc(512, 256).unwrap();
        assert_eq!((a, b, c), (0, 256, 512));
        assert_eq!(fl.alloc(256, 256), None);
        fl.free(b, 256);
        fl.free(a, 256);
        // Coalesced [0, 512) fits a 512-byte allocation.
        assert_eq!(fl.alloc(512, 256), Some(0));
        fl.free(c, 512);
        fl.free(0, 512);
        assert_eq!(fl.free.len(), 1);
        assert_eq!(fl.free.get(&0), Some(&1024));
    }

    #[test]
    fn tile_pool_fullest_fit_and_releases_extra_empty_heaps() {
        let mut pool: TilePool<u32> = TilePool::new();
        let (h0, s0) = pool.push_new(10, 100);
        assert_eq!((h0, s0), (0, 0));
        // Second allocation of 200 tiles won't fit in h0 (156 free) -> push h1.
        assert_eq!(pool.take_existing(200), None);
        let (h1, s1) = pool.push_new(20, 200);
        assert_eq!((h1, s1), (1, 0));
        // Allocation of 50 tiles prefers fullest partially-used heap (h1 has 56 free < h0's 156).
        let (h_pick, s_pick) = pool.take_existing(50).unwrap();
        assert_eq!((h_pick, s_pick), (h1, 200));
        // Free h0 completely -> 1 empty heap kept as spare (TILE_HEAP_SPARE = 1).
        assert_eq!(pool.put_back(h0, s0, 100), None);
        // Free h1 completely -> 2 empty heaps > spare -> h1 is released!
        assert_eq!(pool.put_back(h1, s_pick, 50), None);
        assert_eq!(pool.put_back(h1, s1, 200), Some(20));
    }
}

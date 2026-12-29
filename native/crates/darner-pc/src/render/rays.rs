//! Structures rays are traced through (`docs/PC_RENDER.md`, "Structures").
//!
//! The engine describes geometry, asks how big a structure of it gets, takes memory for it, and has it built, updated and made smaller by the
//! console's builder. Here the card's own builder does that, and the engine deals in the card's own addresses: the memory it takes for
//! structures is a [`Field`] of ours. So what it writes into its lists of instances, binds, compares and gives back is right as it stands, and
//! nothing is looked up or exchanged on the way.
//!
//! Three things a PC's builder does not know are done for it here and in the recorder's part ([`super::recorder`], `structures.rs`):
//!
//! * Triangles whose corners are packed in blocks and positions in 8 bytes are unpacked just before a build ([`Geometry`]).
//! * A structure that comes finished in one of the game's files is the console's own. The geometry it was made of comes with it, and it is
//!   built from that.
//! * A program that hit something reads the triangle's corners out of the console's structure. They are kept in a pool beside ours.
use std::collections::HashMap;
use std::hash::Hasher;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory4};
use windows::core::{Interface, w};

use super::card::Radeon;
use super::fast::Sum;
use super::field::{ALIGN, Field};
use super::mapper::Mapper;
use super::views::Mapped;
use crate::d3d::err;
use crate::title::get;

/// Addresses for structures; and for what is kept beside them, which programs reach by 32 bits.
const SPAN: u64 = 2 << 30;
const POOL: u64 = 4 << 30;
/// "Nowhere", where a program looks for the triangles it hit.
pub(super) const NOWHERE: u32 = u32::MAX;
/// What the list of places says of a structure whose triangles are not kept. (Of memory without one it says [`NOWHERE`].)
const UNKEPT: u32 = NOWHERE - 1;

/// Kinds of structures, as the API numbers them: one of instances, one of geometry.
pub(super) const TOP: u32 = 0;
const BOTTOM: u32 = 1;
pub(super) const ALLOW_UPDATE: u32 = 1;
pub(super) const ALLOW_COMPACTION: u32 = 2;
const FAST_TRACE: u32 = 4;
const FAST_BUILD: u32 = 8;
const PERFORM_UPDATE: u32 = 0x20;
/// The flags a PC has. (The engine's others are the console's own.)
const KNOWN: u32 = 0x3f;

/// Formats the console has and a PC does not: numbers of corners packed in blocks (a PC's "16 bits of any kind"), positions in 8 bytes (a
/// PC's two floats).
const PACKED: u32 = 53;
const SMALL: u32 = 16;
const NUMBERS_16: u32 = 57;
const NUMBERS_32: u32 = 42;
const FLOATS_3: u32 = 6;
/// The bytes in front of positions in 8 bytes that say how to read them.
pub(super) const SMALL_HEAD: u64 = 32;
/// Words before a packed buffer's blocks, and the least it has behind them.
pub(super) const PACKED_HEAD: u64 = 12;

/// What a structure is made of: the API's description of it, as the engine has written it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Inputs {
    pub(super) kind: u32,
    pub(super) flags: u32,
    /// Geometries, or instances.
    pub(super) count: u32,
    /// Geometries: one behind the other (0), or an address for each.
    layout: u32,
    /// Where they are.
    pub(super) at: u64,
}

/// `DARNER_PC_RENDER_TOP_BUILD=1` (a trial): structures of instances are built the way the engine asks for, fast to build.
fn as_asked() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("DARNER_PC_RENDER_TOP_BUILD").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("PC renderer: structures of instances are built as the engine asks");
        }
        on
    })
}

impl Inputs {
    /// A structure rays go through without hitting anything.
    pub(super) fn of_nothing() -> Inputs {
        Inputs { kind: BOTTOM, flags: FAST_TRACE, count: 0, layout: 0, at: 0 }
    }

    #[cfg(test)]
    pub(super) fn new(kind: u32, flags: u32, count: u32, at: u64) -> Inputs {
        Inputs { kind, flags, count, layout: 0, at }
    }

    /// The flags for the card's builder. Rays go through the structures of instances many times a frame, and they are small: they are built to
    /// be traced fast, not to be built fast.
    pub(super) fn wanted(&self) -> u32 {
        let flags = self.flags & KNOWN & !PERFORM_UPDATE;
        if self.kind == TOP && flags & FAST_BUILD != 0 && !as_asked() { flags & !FAST_BUILD | FAST_TRACE } else { flags }
    }

    /// The geometries of a structure (none of one of instances).
    ///
    /// # Safety
    /// The engine's own, alive for the call.
    pub(super) unsafe fn geometries(&self) -> Vec<Geometry> {
        if self.kind == TOP || self.at == 0 {
            return Vec::new();
        }
        // SAFETY: the caller's: so many descriptions, or addresses of them, of seven words each.
        (0..self.count as usize)
            .map(|i| unsafe { Geometry(if self.layout == 0 { get(self.at as usize + 56 * i) } else { get(get::<usize>(self.at as usize + 8 * i)) }) })
            .collect()
    }

    /// A number for all that must be the same for a structure to be brought up to date and not built anew.
    pub(super) fn sum(&self, geometries: &[Geometry]) -> u64 {
        let mut sum = Sum::default();
        sum.write_u32(self.kind);
        sum.write_u32(self.wanted());
        // (Instances come and go: a structure of them is always built.)
        sum.write_u32(if self.kind == TOP { 0 } else { self.count });
        for g in geometries {
            let [kind, transform, formats, counts, ..] = g.0;
            [kind, u64::from(transform != 0), formats, counts].iter().for_each(|&w| sum.write_u64(w));
        }
        sum.finish()
    }
}

/// One geometry of a structure: the API's description with the console's formats in it. In words of 8 bytes: what it is and its flags; where
/// it is moved to (an address of 3 rows of 4 floats, or 0); the formats of the corners' numbers and of the corners; how many of each; where the
/// numbers are; where the corners are; from one to the next. Boxes have how many, where, and from one to the next from the second word on.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Geometry(pub(super) [u64; 7]);

impl Geometry {
    /// (Everything else the API knows is boxes.)
    pub(super) fn of_triangles(&self) -> bool {
        self.0[0] as u32 == 0
    }
    pub(super) fn transform(&self) -> u64 {
        if self.of_triangles() { self.0[1] } else { 0 }
    }
    /// The formats of the corners' numbers and of the corners.
    fn formats(&self) -> (u32, u32) {
        (self.0[2] as u32, (self.0[2] >> 32) as u32)
    }
    /// How many numbers of corners and how many corners there are.
    pub(super) fn counts(&self) -> (u32, u32) {
        let (numbers, corners) = (self.0[3] as u32, (self.0[3] >> 32) as u32);
        (if self.formats().0 == 0 { 0 } else { numbers }, corners)
    }
    pub(super) fn numbers_at(&self) -> u64 {
        self.0[4]
    }
    /// Where the corners (or the boxes) are.
    pub(super) fn corners_at(&self) -> u64 {
        if self.of_triangles() { self.0[5] } else { self.0[2] }
    }
    /// Bytes from one corner (or box) to the next. (The highest of the 16 bits the console has for it says something else.)
    pub(super) fn stride(&self) -> u64 {
        if self.of_triangles() { self.0[6] & 0x7fff } else { self.0[3] }
    }
    /// A packed triangle's first and last corner change places.
    pub(super) fn turned(&self) -> bool {
        self.of_triangles() && self.0[6] & 0x8000 != 0
    }
    pub(super) fn packed(&self) -> bool {
        self.of_triangles() && self.formats().0 == PACKED
    }
    pub(super) fn small(&self) -> bool {
        self.of_triangles() && self.formats().1 == SMALL
    }

    pub(super) fn triangles(&self) -> u32 {
        if !self.of_triangles() {
            return 0;
        }
        let (numbers, corners) = self.counts();
        (if self.formats().0 == 0 { corners } else { numbers }) / 3
    }

    /// The bytes its corners' numbers take when they are unpacked (two triangles at a time), and its corners.
    pub(super) fn unpacked(&self) -> [u64; 2] {
        let numbers = if self.packed() { 12 * u64::from(self.triangles().div_ceil(2)) } else { 0 };
        let corners = if self.small() { 12 * u64::from(self.counts().1) } else { 0 };
        [numbers, corners].map(|n| n.next_multiple_of(ALIGN))
    }

    /// The bytes of its corners' numbers and of its corners, as the engine has them, at least.
    pub(super) fn bytes(&self) -> [u64; 2] {
        let (numbers, corners) = self.counts();
        let of_numbers = match self.formats().0 {
            0 => 0,
            PACKED => PACKED_HEAD + 4 * u64::from(self.triangles()),
            NUMBERS_32 => 4 * u64::from(numbers),
            _ => 2 * u64::from(numbers),
        };
        let all = if self.of_triangles() { u64::from(corners) } else { self.0[1] };
        [of_numbers, all * self.stride()]
    }

    /// For the card: `places` are where it is moved to, its corners' numbers and its corners (or boxes), the way the card takes them.
    pub(super) fn for_card(&self, places: [u64; 3]) -> D3D12_RAYTRACING_GEOMETRY_DESC {
        let [transform, numbers_at, corners_at] = places;
        let flags = D3D12_RAYTRACING_GEOMETRY_FLAGS((self.0[0] >> 32) as i32 & 3);
        if !self.of_triangles() {
            let boxes = D3D12_RAYTRACING_GEOMETRY_AABBS_DESC {
                AABBCount: self.0[1],
                AABBs: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: corners_at, StrideInBytes: self.stride() },
            };
            return D3D12_RAYTRACING_GEOMETRY_DESC {
                Type: D3D12_RAYTRACING_GEOMETRY_TYPE_PROCEDURAL_PRIMITIVE_AABBS,
                Flags: flags,
                Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 { AABBs: boxes },
            };
        }
        let (numbers, corners) = self.counts();
        let (of_numbers, of_corners) = self.formats();
        let triangles = D3D12_RAYTRACING_GEOMETRY_TRIANGLES_DESC {
            Transform3x4: transform,
            IndexFormat: DXGI_FORMAT(if self.packed() { NUMBERS_16 } else { of_numbers } as i32),
            VertexFormat: DXGI_FORMAT(self.corners_format() as i32),
            IndexCount: if self.packed() { 3 * self.triangles() } else { numbers },
            VertexCount: corners,
            IndexBuffer: numbers_at,
            VertexBuffer: D3D12_GPU_VIRTUAL_ADDRESS_AND_STRIDE { StartAddress: corners_at, StrideInBytes: if of_corners == SMALL { 12 } else { self.stride() } },
        };
        D3D12_RAYTRACING_GEOMETRY_DESC { Type: D3D12_RAYTRACING_GEOMETRY_TYPE_TRIANGLES, Flags: flags, Anonymous: D3D12_RAYTRACING_GEOMETRY_DESC_0 { Triangles: triangles } }
    }

    /// The format of its corners on the card.
    pub(super) fn corners_format(&self) -> u32 {
        if self.small() { FLOATS_3 } else { self.formats().1 }
    }
    /// The bytes of one of its corners' numbers on the card.
    pub(super) fn number_bytes(&self) -> u32 {
        match self.formats().0 {
            0 => 0,
            NUMBERS_32 => 4,
            _ => 2,
        }
    }
}

/// What a structure was built as.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Built {
    pub(super) flags: u32,
    /// See [`Inputs::sum`].
    pub(super) sum: u64,
    /// Made smaller since.
    pub(super) small: bool,
    /// Cached `UpdateScratchDataSizeInBytes` (`sizes[2]`) from initial build, avoiding per-frame
    /// `GetRaytracingAccelerationStructurePrebuildInfo` driver calls on identical `PERFORM_UPDATE`s.
    pub(super) update_scratch: u64,
}

/// Cached unpacked 16-bit index buffer for a dynamic (`ALLOW_UPDATE`) BLAS sub-geometry:
/// `(title_numbers_va, triangles, verts, turned, offset_in_ib_cache, bytes)`.
type CachedIb = (u64, u32, u32, bool, u64, u64);

/// Memory of one structure.
#[derive(Clone, Debug, Default)]
struct Taken {
    len: u64,
    /// It lies in the stretch the engine deals out by itself.
    dealt: bool,
    built: Option<Built>,
    /// What is kept beside it, in the pool: where, and how much.
    beside: Option<(u64, u64)>,
    /// Per-geometry cached unpacked 16-bit IBs in `Rays::ib_cache` (for `ALLOW_UPDATE` BLASes).
    unpacked_ibs: Vec<Option<CachedIb>>,
    /// Per-geometry `(triangles, flags)` for static non-updatable BLASes (used by RTXPT v2 DXR 1.2 OMM baker).
    omm_geoms: Option<Arc<Vec<(u32, u32)>>>,
}

/// GPU-mapped 16-ring of 128 KiB open-addressed hash tables (`16 x 8192 x 16B = 2 MiB`: `{title_va, omm_va}`)
/// consumed by `rays_instances` to route static foliage BLASes through hardware DXR 1.2 OMMs
/// when RTXPT v2 is active (zero cost & instant revert when `omm_mask == 0` in Stock).
/// Rotating to a fresh ring slot on flush guarantees GPU `rays_instances` never observes a torn
/// CPU memcpy while in flight, and `live_pool` prevents stale evicted BLASes from ever being
/// installed onto a newly-allocated BLAS that reused the same virtual address.
pub(crate) const OMM_TABLE_SLOTS: usize = 8192;
pub(crate) const OMM_TABLE_MASK: u32 = (OMM_TABLE_SLOTS as u32) - 1;
const OMM_TABLE_BYTES: usize = OMM_TABLE_SLOTS * 16;
const OMM_TABLE_RINGS: usize = 16;

struct OmmEntry {
    omm_blas_res: ID3D12Resource,
    omm_blas_gpu: u64,
    omm_array_res: ID3D12Resource,
}

// SAFETY: D3D12 COM objects are synchronized behind `OmmOverrideTable::state`.
unsafe impl Send for OmmEntry {}

struct OmmTableState {
    entries: HashMap<u64, OmmEntry>,
    live_pool: HashMap<u64, u64>,
    ring: usize,
    dirty: bool,
}

pub(crate) struct OmmOverrideTable {
    mapped: Mapped,
    state: Mutex<OmmTableState>,
    active_count: std::sync::atomic::AtomicUsize,
}

// SAFETY: `mapped` is persistently mapped upload memory written strictly under `state` mutex into immutable ring slots.
unsafe impl Send for OmmOverrideTable {}
// SAFETY: synchronized via `state` mutex and `active_count` atomic.
unsafe impl Sync for OmmOverrideTable {}

impl OmmOverrideTable {
    fn new(device: &ID3D12Device) -> Result<Self, String> {
        let mapped = Mapped::new(device, (OMM_TABLE_BYTES * OMM_TABLE_RINGS) as u64)?;
        // SAFETY: `mapped.cpu` owns `OMM_TABLE_BYTES * OMM_TABLE_RINGS` bytes.
        unsafe { std::ptr::write_bytes(mapped.cpu as *mut u8, 0, mapped.bytes as usize) };
        Ok(Self {
            mapped,
            state: Mutex::new(OmmTableState {
                entries: HashMap::with_capacity(512),
                live_pool: HashMap::with_capacity(1024),
                ring: 0,
                dirty: false,
            }),
            active_count: std::sync::atomic::AtomicUsize::new(0),
        })
    }

    fn va(&self) -> u64 {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.dirty {
            st.ring = (st.ring + 1) % OMM_TABLE_RINGS;
            Self::rebuild_gpu_table_slot(&self.mapped, st.ring, &st.entries);
            st.dirty = false;
        }
        self.mapped.va + (st.ring * OMM_TABLE_BYTES) as u64
    }

    #[inline]
    fn active_count(&self) -> usize {
        self.active_count.load(Relaxed)
    }

    #[inline]
    fn has(&self, title_blas_va: u64) -> bool {
        if self.active_count.load(Relaxed) == 0 {
            return false;
        }
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .contains_key(&title_blas_va)
    }

    pub(crate) fn is_live(&self, title_blas_va: u64, pool_gpu: u64) -> bool {
        if title_blas_va == 0 || pool_gpu == 0 {
            return false;
        }
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .live_pool
            .get(&title_blas_va)
            .copied()
            == Some(pool_gpu)
    }

    fn note_live(&self, title_blas_va: u64, pool_gpu: u64) -> Option<(ID3D12Resource, ID3D12Resource)> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.live_pool.insert(title_blas_va, pool_gpu);
        let old = st.entries.remove(&title_blas_va);
        if old.is_some() {
            st.dirty = true;
            self.active_count.store(st.entries.len(), std::sync::atomic::Ordering::Release);
        }
        old.map(|o| (o.omm_blas_res, o.omm_array_res))
    }

    fn rebuild_gpu_table_slot(mapped: &Mapped, ring: usize, map: &HashMap<u64, OmmEntry>) {
        let mut buf = vec![[0u32; 4]; OMM_TABLE_SLOTS];
        let mask = OMM_TABLE_MASK as usize;
        for (&title_va, entry) in map {
            let lo = title_va as u32;
            let hi = (title_va >> 32) as u32;
            let h = ((lo >> 8) ^ (lo >> 20) ^ hi.wrapping_mul(0x9e37_79b9)) as usize & mask;
            for p in 0..16usize {
                let slot = (h + p) & mask;
                if buf[slot][0] == 0 && buf[slot][1] == 0 {
                    buf[slot] = [
                        lo,
                        hi,
                        entry.omm_blas_gpu as u32,
                        (entry.omm_blas_gpu >> 32) as u32,
                    ];
                    break;
                }
            }
        }
        // SAFETY: `mapped.cpu` owns `OMM_TABLE_RINGS * OMM_TABLE_BYTES` bytes; `ring < OMM_TABLE_RINGS`.
        unsafe {
            let dst = (mapped.cpu as *mut u8).add(ring * OMM_TABLE_BYTES);
            std::ptr::copy_nonoverlapping(buf.as_ptr().cast::<u8>(), dst, OMM_TABLE_BYTES);
        }
    }

    pub(crate) fn install(
        &self,
        title_blas_va: u64,
        expected_pool_gpu: u64,
        omm_blas_res: ID3D12Resource,
        omm_blas_gpu: u64,
        omm_array_res: ID3D12Resource,
    ) -> bool {
        if title_blas_va == 0 || expected_pool_gpu == 0 || omm_blas_gpu == 0 {
            return false;
        }
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if st.live_pool.get(&title_blas_va).copied() != Some(expected_pool_gpu) {
            return false;
        }
        if st.entries.contains_key(&title_blas_va) || st.entries.len() >= OMM_TABLE_SLOTS / 4 {
            return false;
        }
        st.entries.insert(
            title_blas_va,
            OmmEntry {
                omm_blas_res,
                omm_blas_gpu,
                omm_array_res,
            },
        );
        st.dirty = true;
        self.active_count.store(st.entries.len(), std::sync::atomic::Ordering::Release);
        true
    }

    fn evict(&self, title_blas_va: u64) -> Option<(ID3D12Resource, ID3D12Resource)> {
        let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
        st.live_pool.remove(&title_blas_va);
        let old = st.entries.remove(&title_blas_va)?;
        st.dirty = true;
        self.active_count.store(st.entries.len(), std::sync::atomic::Ordering::Release);
        Some((old.omm_blas_res, old.omm_array_res))
    }
}

/// Programs of ours that run for builds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Program {
    Triangles,
    Corners,
    Positions,
    Instances,
}

const CODE: [&[u8]; 4] = [
    include_bytes!("../../shaders/rays_triangles.dxil"),
    include_bytes!("../../shaders/rays_corners.dxil"),
    include_bytes!("../../shaders/rays_positions.dxil"),
    include_bytes!("../../shaders/rays_instances.dxil"),
];

/// Since the start.
#[derive(Default)]
pub(crate) struct Counts {
    pub(super) built: AtomicU64,
    pub(super) updated: AtomicU64,
    /// Those the engine wanted brought up to date, but there was nothing the same to start from.
    pub(super) anew: AtomicU64,
    pub(super) of_files: AtomicU64,
    pub(super) of_instances: AtomicU64,
    pub(super) instances: AtomicU64,
    pub(super) made_small: AtomicU64,
    pub(super) unpacked: AtomicU64,
    pub(super) triangles: AtomicU64,
    /// Sizes the engine asked for; memory it took and gave back; what there was none for.
    asked: AtomicU64,
    taken: AtomicU64,
    given_back: AtomicU64,
    refused: AtomicU64,
    /// Programs that were given one that has memory, but was never built: they get the one with nothing in it.
    pub(super) early: AtomicU64,
}

/// See the module.
pub(crate) struct Rays {
    device: ID3D12Device5,
    structures: Field,
    /// Where the triangles of a structure's geometry are kept, and for one of instances where each instance's are.
    pool: Field,
    /// Persistent unpacked 16-bit index buffers for `ALLOW_UPDATE` BLASes (topology is immutable across refits).
    ib_cache: Field,
    /// For every [`ALIGN`] bytes of the structures' memory: where in the pool the triangles of the one that begins there are.
    places: Mapped,
    /// RTXPT v2 DXR 1.2 Hardware OMM BLAS override hash table (`8192 x 16B`).
    omm_table: Arc<OmmOverrideTable>,
    /// By their places. Each belongs to whoever took it, until it is given back.
    taken: Mutex<HashMap<u64, Taken>>,
    /// Given back, but still a structure for the card: since which frame, where, and its bytes. (Locked after `taken`, never before it.)
    fading: Mutex<Vec<(u64, u64, u64)>>,
    /// The stretch the engine deals out by itself.
    dealt: Mutex<Vec<(u64, u64)>>,
    pub(super) signature: ID3D12RootSignature,
    programs: [ID3D12PipelineState; 4],
    /// A structure with no instances, for programs whose own is not there.
    pub(super) nothing: u64,
    /// The bytes a structure without geometry takes.
    pub(super) least: u64,
    /// The card can build structures at all.
    builds: bool,
    /// Structures are built (else rays hit nothing: [`super::light::rays`]).
    on: bool,
    /// Flags a structure is not brought up to date with, though it was built with them.
    not_again: u32,
    /// One of AMD's cards: see [`Self::may_be_updated`] and [`Self::at_once`].
    radeon: Option<Radeon>,
    frame: AtomicU64,
    old: Mutex<Vec<(u64, ID3D12Resource)>>,
    /// What became of each structure, if somebody looks at them ([`super::listing::follows_rays`]): when, what, its address, and a number.
    past: Mutex<Vec<(u64, &'static str, u64, u64)>>,
    pub(super) counts: Counts,
}

// SAFETY: D3D12 objects are free-threaded; the rest is atomics and mutexes.
unsafe impl Send for Rays {}
// SAFETY: as above.
unsafe impl Sync for Rays {}

/// Narrow barrier after `Step::Triangles` / `Step::Corners` / `Step::Instances` compute unpacks:
/// makes UAV writes visible to `BuildRaytracingAccelerationStructure` and `Step::Positions` SRVs
/// without draining unrelated graphics/RT passes via `SYNC_ALL`.
pub(super) fn barrier_after_unpack(list: &ID3D12GraphicsCommandList7) {
    let unpack = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        SyncAfter: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE | D3D12_BARRIER_SYNC_COMPUTE_SHADING,
        AccessBefore: D3D12_BARRIER_ACCESS_UNORDERED_ACCESS,
        AccessAfter: D3D12_BARRIER_ACCESS_SHADER_RESOURCE,
    };
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: &unpack },
    };
    // SAFETY: a list of the caller's; the barrier lives for the call.
    unsafe { list.Barrier(&[group]) };
}

/// What reads and writes structures, and what builds them, waits for what did before.
pub(super) fn barrier(list: &ID3D12GraphicsCommandList7) {
    let structures = D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_BUILD_RAYTRACING_ACCELERATION_STRUCTURE | D3D12_BARRIER_SYNC_COPY_RAYTRACING_ACCELERATION_STRUCTURE,
        SyncAfter: D3D12_BARRIER_SYNC_ALL,
        AccessBefore: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
        AccessAfter: D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_WRITE | D3D12_BARRIER_ACCESS_RAYTRACING_ACCELERATION_STRUCTURE_READ,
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
    // SAFETY: a list of the caller's; the barriers live for the call.
    unsafe { list.Barrier(&[group]) };
}

/// The API's description of a build's inputs. (`descriptions` has to live as long as it is used.)
pub(super) fn inputs(kind: u32, flags: u32, count: u32, instances: u64, descriptions: &[D3D12_RAYTRACING_GEOMETRY_DESC]) -> D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
    D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS {
        Type: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_TYPE(kind as i32),
        Flags: D3D12_RAYTRACING_ACCELERATION_STRUCTURE_BUILD_FLAGS(flags as i32),
        NumDescs: count,
        DescsLayout: D3D12_ELEMENTS_LAYOUT_ARRAY,
        Anonymous: if kind == TOP {
            D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { InstanceDescs: instances }
        } else {
            D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS_0 { pGeometryDescs: descriptions.as_ptr() }
        },
    }
}

/// How much a structure takes, a build's own notes, and an update's.
fn ask(device: &ID3D12Device5, inputs: &D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_INPUTS) -> [u64; 3] {
    let mut info = D3D12_RAYTRACING_ACCELERATION_STRUCTURE_PREBUILD_INFO::default();
    // SAFETY: a description that lives for the call, and our own answer.
    unsafe { device.GetRaytracingAccelerationStructurePrebuildInfo(inputs, &mut info) };
    [info.ResultDataMaxSizeInBytes, info.ScratchDataSizeInBytes, info.UpdateScratchDataSizeInBytes].map(|n| n.max(1).next_multiple_of(ALIGN))
}

/// A buffer of the card's own memory that builds work in: programs of ours and the builder read some of it and write some at the same time.
/// (It is made without a state for the whole of it, which would be one or the other.)
pub(super) fn own_buffer(device: &ID3D12Device, bytes: u64) -> Result<ID3D12Resource, String> {
    let desc = D3D12_RESOURCE_DESC1 {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
        ..Default::default()
    };
    let properties = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let device: ID3D12Device10 = device.cast().map_err(err("the device is no ID3D12Device10"))?;
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a plain creation.
    unsafe { device.CreateCommittedResource3(&properties, D3D12_HEAP_FLAG_NONE, &desc, D3D12_BARRIER_LAYOUT_UNDEFINED, None, None, None, &mut made) }
        .map_err(err("a buffer for builds"))?;
    let made = made.ok_or("no buffer for builds")?;
    // SAFETY: a name for whoever looks at a capture.
    let _ = unsafe { made.SetName(w!("the builds' bench")) };
    Ok(made)
}

impl Rays {
    /// `mapper`: who puts memory behind the structures' addresses.
    pub(crate) fn new(device: &ID3D12Device, mapper: &Arc<Mapper>) -> Result<Rays, String> {
        Rays::on_a_card(device, mapper, super::card::rays_of(device), super::card::radeon())
    }

    /// `tier`: how much of ray tracing the card has. Below 1.1 rays hit nothing, below 1.0 nothing is ever built.
    fn on_a_card(device: &ID3D12Device, mapper: &Arc<Mapper>, tier: i32, radeon: Option<Radeon>) -> Result<Rays, String> {
        let builds = tier >= D3D12_RAYTRACING_TIER_1_0.0;
        let own: ID3D12Device5 = device.cast().map_err(err("the device's ray tracing"))?;
        // SAFETY: plain creations; programs of ours, whose root signature stands in each of them.
        let (queue, signature, programs) = unsafe {
            let queue: ID3D12CommandQueue = device
                .CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })
                .map_err(err("the structures' queue"))?;
            let signature: ID3D12RootSignature = device.CreateRootSignature(0, CODE[0]).map_err(err("the builds' root signature"))?;
            let make = |code: &[u8]| {
                let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::ManuallyDrop::new(Some(signature.clone())),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: code.as_ptr().cast(), BytecodeLength: code.len() },
                    ..Default::default()
                };
                let made = device.CreateComputePipelineState::<ID3D12PipelineState>(&desc);
                std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
                made.map_err(err("a program for builds"))
            };
            (queue, signature.clone(), [make(CODE[0])?, make(CODE[1])?, make(CODE[2])?, make(CODE[3])?])
        };
        let structures = Field::new(device, mapper, SPAN, builds)?;
        let pool = Field::new(device, mapper, POOL, false)?;
        let ib_cache = Field::new(device, mapper, 128 << 20, false)?;
        let places = Mapped::new(device, SPAN / ALIGN * 4)?;
        // SAFETY: the whole mapping, which is ours.
        unsafe { std::ptr::write_bytes(places.cpu as *mut u8, 0xff, places.bytes as usize) };
        let omm_table = Arc::new(OmmOverrideTable::new(device)?);
        if builds {
            super::rtxpt_v2::bridge::tlas::register_omm_table(omm_table.clone());
        }
        let least = if builds { ask(&own, &inputs(BOTTOM, FAST_TRACE, 0, 0, &[]))[0] } else { NOBODY };
        // (Without builds an address with memory behind it, which no program looks at.)
        let nothing = if builds { empty(device, &own, &queue, &structures, mapper)? } else { structures.va + structures.take(NOBODY)? };
        // (The first of the pool is nobody's and stays noughts: where a program is led there, no triangle is found.)
        pool.take(ALIGN)?;
        Ok(Rays {
            device: own,
            nothing,
            least,
            on: tier >= D3D12_RAYTRACING_TIER_1_1.0 && super::light::rays(),
            builds,
            not_again: if of_nvidia(device) { ALLOW_COMPACTION } else { 0 },
            radeon,
            structures,
            pool,
            ib_cache,
            places,
            omm_table,
            taken: Mutex::default(),
            fading: Mutex::default(),
            dealt: Mutex::default(),
            signature,
            programs,
            frame: AtomicU64::new(0),
            old: Mutex::default(),
            past: Mutex::default(),
            counts: Counts::default(),
        })
    }

    /// Structures are built.
    pub(super) fn on(&self) -> bool {
        self.on
    }

    /// Whether a structure built with the flags `was` may be brought up to date with `now`, by its card. On AMD's a structure of instances is built
    /// anew instead (the update can stop the card for good), and any other whose smaller copy is wanted now and was not then, or the other way
    /// round. (From VODKA, GPL-3.0-or-later: VGLALALA and iceboerg00.)
    pub(super) fn may_be_updated(&self, top: bool, was: u32, now: u32) -> bool {
        self.radeon.is_none() || !top && (was ^ now) & ALLOW_COMPACTION == 0
    }

    /// So many builds run beside each other at the most, if there is a limit. RX 6000 cards are lost in long rows of them; there nothing of ours runs
    /// beside them either. (VODKA's, too.)
    pub(super) fn at_once(&self) -> Option<usize> {
        (self.radeon == Some(Radeon::Rdna2)).then_some(4)
    }

    /// The flags a structure built with `flags` is brought up to date with.
    pub(super) fn again(&self, flags: u32) -> u32 {
        flags & !self.not_again | PERFORM_UPDATE
    }

    pub(super) fn program(&self, which: Program) -> &ID3D12PipelineState {
        &self.programs[which as usize]
    }

    fn taken(&self) -> MutexGuard<'_, HashMap<u64, Taken>> {
        self.taken.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn fading(&self) -> MutexGuard<'_, Vec<(u64, u64, u64)>> {
        self.fading.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The card's address of the pool, and what programs that look instances up in it want to know of the structures' memory.
    pub(super) fn pool(&self) -> u64 {
        self.pool.va
    }
    pub(super) fn pool_resource(&self) -> &ID3D12Resource {
        &self.pool.resource
    }
    pub(super) fn structures_va(&self) -> u64 {
        self.structures.va
    }
    pub(super) fn places(&self) -> (u64, [u32; 3]) {
        (self.places.va, [self.structures.va as u32, (self.structures.va >> 32) as u32, (SPAN / ALIGN) as u32])
    }
    pub(super) fn omm_table_va(&self) -> u64 {
        self.omm_table.va()
    }
    pub(super) fn omm_active_count(&self) -> usize {
        self.omm_table.active_count()
    }
    pub(super) fn set_omm_geoms(&self, address: u64, geoms: Option<Arc<Vec<(u32, u32)>>>) {
        if !self.holds(address) {
            return;
        }
        let at = address - self.structures.va;
        let pool_gpu = {
            let mut taken = self.taken();
            if let Some(t) = taken.get_mut(&at) {
                t.omm_geoms = geoms;
                if t.omm_geoms.is_some() {
                    t.beside.map(|(place, _)| self.pool.va + place)
                } else {
                    None
                }
            } else {
                None
            }
        };
        let evicted = if let Some(pg) = pool_gpu {
            self.omm_table.note_live(address, pg)
        } else {
            self.omm_table.evict(address)
        };
        if let Some((blas_res, arr_res)) = evicted {
            let now = self.frame.load(Relaxed);
            let mut old = self.old.lock().unwrap_or_else(|e| e.into_inner());
            old.push((now, blas_res));
            old.push((now, arr_res));
        }
    }
    /// Looks up static non-updatable OMM-eligible BLAS metadata `(pool_gpu, geoms)` for `address`.
    pub(super) fn omm_bake_info(&self, address: u64) -> Option<(u64, Arc<Vec<(u32, u32)>>)> {
        if !self.holds(address) || self.omm_table.has(address) {
            return None;
        }
        let at = address - self.structures.va;
        let taken = self.taken();
        let t = taken.get(&at)?;
        let built = t.built?;
        if (built.flags & ALLOW_UPDATE) != 0 {
            return None;
        }
        let (place, _) = t.beside?;
        let geoms = t.omm_geoms.clone()?;
        Some((self.pool.va + place, geoms))
    }

    /// An address lies in the structures' memory.
    pub(crate) fn holds(&self, at: u64) -> bool {
        at.wrapping_sub(self.structures.va) < SPAN
    }

    // -----------------------------------------------------------------------
    // What the engine asks.
    // -----------------------------------------------------------------------

    /// How big a structure gets.
    pub(super) fn sizes(&self, of: &Inputs, geometries: &[Geometry]) -> [u64; 3] {
        self.counts.asked.fetch_add(1, Relaxed);
        if !self.builds {
            return [NOBODY; 3];
        }
        // (The builder looks whether an address is there, not where it is.)
        let there = |address: u64| if address != 0 { ALIGN } else { 0 };
        let all: Vec<_> = geometries.iter().map(|g| g.for_card([there(g.transform()), if g.counts().0 != 0 { ALIGN } else { 0 }, ALIGN])).collect();
        ask(&self.device, &inputs(of.kind, of.wanted(), if of.kind == TOP { of.count } else { all.len() as u32 }, ALIGN, &all))
    }

    /// The same for a description of the engine's. Where none are built those of geometry take nothing: that is the engine's own word for none, and it
    /// takes no memory and builds nothing then.
    ///
    /// # Safety
    /// It and its geometries are alive for the call.
    pub(crate) unsafe fn sizes_of(&self, description: usize) -> [u64; 3] {
        // SAFETY: the caller's.
        unsafe {
            let of = get::<Inputs>(description);
            if !self.on && of.kind != TOP {
                return [0; 3];
            }
            self.sizes(&of, &of.geometries())
        }
    }

    /// Memory for a structure: its address.
    pub(crate) fn take(&self, bytes: u64) -> Option<u64> {
        match self.structures.take(bytes) {
            Ok(at) => {
                self.counts.taken.fetch_add(1, Relaxed);
                self.notes("taken", at, bytes);
                self.taken().insert(at, Taken { len: bytes, ..Default::default() });
                Some(self.structures.va + at)
            }
            Err(_) => {
                self.counts.refused.fetch_add(1, Relaxed);
                None
            }
        }
    }

    /// A stretch the engine deals out by itself: memory comes behind the pieces.
    pub(crate) fn take_stretch(&self, bytes: u64) -> Option<u64> {
        let at = self.structures.take_bare(bytes)?;
        self.dealt.lock().unwrap_or_else(|e| e.into_inner()).push((at, bytes));
        Some(self.structures.va + at)
    }

    /// The engine dealt out a piece of its stretch. `false`: there is no memory for it.
    pub(crate) fn piece(&self, address: u64, bytes: u64) -> bool {
        if !self.holds(address) || bytes == 0 {
            return false;
        }
        let at = address - self.structures.va;
        if self.structures.back(at, bytes).is_err() {
            self.counts.refused.fetch_add(1, Relaxed);
            return false;
        }
        self.counts.taken.fetch_add(1, Relaxed);
        self.notes("dealt out", at, bytes);
        // (What lay there and began elsewhere is overwritten soon. One that begins at the same place gets a new entry when it is built.)
        self.fading().retain(|&(_, from, len)| {
            let over = from != at && from < at + bytes && at < from + len;
            if over {
                self.places.put((from / ALIGN) as u32, NOWHERE);
            }
            !over
        });
        let before = self.taken().insert(at, Taken { len: bytes, dealt: true, ..Default::default() });
        // (One that began there and that nobody told us the end of.)
        if let Some(t) = before {
            self.leaves(at, &t, self.frame.load(Relaxed));
        }
        true
    }

    /// The engine gives an address back (`why`: for whoever looks at it later). `true`: it was ours to deal out, and nobody else has to hear
    /// of it.
    pub(crate) fn given_back(&self, address: u64, why: &'static str) -> bool {
        if !self.holds(address) {
            return false;
        }
        let at = address - self.structures.va;
        self.notes(why, at, 0);
        let now = self.frame.load(Relaxed);
        // (The first piece of a stretch begins where the stretch does. The engine gives the stretch back when nothing of it is used.)
        let gone = self.taken().remove(&at);
        if let Some(t) = gone {
            self.leaves(at, &t, now);
            return !t.dealt;
        }
        let mut stretches = self.dealt.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = stretches.iter().position(|s| s.0 == at) {
            let (at, bytes) = stretches.swap_remove(i);
            let left: Vec<_> = self.taken().extract_if(|a, _| (at..at + bytes).contains(a)).collect();
            left.iter().for_each(|(at, t)| self.leaves(*at, t, now));
            self.structures.leave_bare(at, bytes, now);
            return true;
        }
        // (A piece nobody told us of is the engine's own to give back.)
        !stretches.iter().any(|&(from, bytes)| (from..from + bytes).contains(&at))
    }

    fn notes(&self, what: &'static str, at: u64, number: u64) {
        if super::listing::follows_rays() {
            self.past.lock().unwrap_or_else(|e| e.into_inner()).push((self.frame.load(Relaxed), what, at, number));
        }
    }

    /// What became of each structure, a line each: the frame, what, its address, and a number (bytes, an entry, flags, or another address).
    pub(super) fn past(&self) -> String {
        let all = self.past.lock().unwrap_or_else(|e| e.into_inner());
        let mut text = format!("now {}\n", self.frame.load(Relaxed));
        all.iter().for_each(|(frame, what, at, number)| text.push_str(&format!("{frame} {what} {:#x} {number:#x}\n", self.structures.va + at)));
        text
    }

    fn leaves(&self, at: u64, t: &Taken, now: u64) {
        self.counts.given_back.fetch_add(1, Relaxed);
        let full_va = self.structures.va + at;
        if let Some((blas_res, arr_res)) = self.omm_table.evict(full_va) {
            let mut old = self.old.lock().unwrap_or_else(|e| e.into_inner());
            old.push((now, blas_res));
            old.push((now, arr_res));
        }
        super::rtxpt_v2::omm_baker::note_evicted(full_va);
        // The list of places keeps it until its memory goes ([`Rays::frame`]): the card reads that list when it builds, and may be two frames behind.
        // The engine gives a structure back a frame or two after its last use. (Until 12-24 it was struck out at once, and what it belonged to was
        // missing from reflections for a frame.)
        let mut fading = self.fading();
        fading.retain(|f| f.1 != at);
        fading.push((now, at, t.len));
        drop(fading);
        if let Some((place, bytes)) = t.beside {
            self.pool.leave(place, bytes, now);
        }
        for &(_, _, _, _, off, bytes) in t.unpacked_ibs.iter().flatten() {
            self.ib_cache.leave(off, bytes, now);
        }
        if t.dealt {
            self.structures.leave_memory(at, t.len, now);
        } else {
            self.structures.leave(at, t.len, now);
        }
    }

    // -----------------------------------------------------------------------
    // What the recorder does.
    // -----------------------------------------------------------------------

    /// How much memory a structure's address has, and what was built there.
    pub(super) fn at(&self, address: u64) -> Option<(u64, Option<Built>)> {
        if !self.holds(address) {
            return None;
        }
        self.taken().get(&(address - self.structures.va)).map(|t| (t.len, t.built))
    }

    /// Returns `(gpu_va, hit)` for an unpacked 16-bit index buffer belonging to dynamic BLAS `address`
    /// sub-geometry `geom_idx`. When `allow_hit` is true and `(title_va, tris, verts, turned)` matches,
    /// returns `(va, true)` so `Step::Triangles` can be skipped cleanly on `PERFORM_UPDATE` refits.
    pub(super) fn cached_ib(
        &self,
        address: u64,
        geom_idx: usize,
        key: (u64, u32, u32, bool),
        bytes: u64,
        allow_hit: bool,
    ) -> Option<(u64, bool)> {
        if !self.holds(address) || bytes == 0 {
            return None;
        }
        let at = address - self.structures.va;
        let now = self.frame.load(Relaxed);
        let mut taken = self.taken();
        let t = taken.get_mut(&at)?;
        if t.unpacked_ibs.len() <= geom_idx {
            t.unpacked_ibs.resize(geom_idx + 1, None);
        }
        if allow_hit
            && let Some((k0, k1, k2, k3, off, len)) = t.unpacked_ibs[geom_idx]
            && (k0, k1, k2, k3) == key
            && len >= bytes
        {
            return Some((self.ib_cache.va + off, true));
        }
        if let Some((_, _, _, _, old_off, old_len)) = t.unpacked_ibs[geom_idx].take() {
            self.ib_cache.leave(old_off, old_len, now);
        }
        let off = self.ib_cache.take(bytes).ok()?;
        t.unpacked_ibs[geom_idx] = Some((key.0, key.1, key.2, key.3, off, bytes));
        Some((self.ib_cache.va + off, false))
    }

    /// Releases any previously cached unpacked IBs for `address` (called before a full non-update rebuild).
    pub(super) fn clear_cached_ibs(&self, address: u64) {
        if !self.holds(address) {
            return;
        }
        let at = address - self.structures.va;
        let now = self.frame.load(Relaxed);
        let mut taken = self.taken();
        if let Some(t) = taken.get_mut(&at) {
            for (_, _, _, _, off, bytes) in t.unpacked_ibs.drain(..).flatten() {
                self.ib_cache.leave(off, bytes, now);
            }
        }
    }

    /// A structure is built at an address from here on. `beside`: the bytes that are kept beside it, `varies`: next time it may be some more.
    /// Where they go (the same place as before if it serves), or [`NOWHERE`].
    pub(super) fn built(&self, address: u64, built: Built, beside: u64, varies: bool) -> u32 {
        let at = address.wrapping_sub(self.structures.va);
        let now = self.frame.load(Relaxed);
        self.notes("built", at, built.flags.into());
        let mut taken = self.taken();
        let Some(t) = taken.get_mut(&at) else { return NOWHERE };
        let serves = |have: u64| have >= beside && have <= 2 * beside.next_multiple_of(4096);
        if let Some((place, bytes)) = t.beside.filter(|&(_, bytes)| beside == 0 || !serves(bytes)) {
            self.pool.leave(place, bytes, now);
            t.beside = None;
        }
        if t.beside.is_none() && beside != 0 {
            let bytes = if varies { beside + beside / 4 } else { beside };
            t.beside = self.pool.take(bytes).ok().map(|place| (place, bytes));
        }
        let was_built = t.built.is_some();
        t.built = Some(built);
        // Only bump `BOTTOMS_GEN` when a genuinely NEW static OMM-eligible BLAS is built!
        // Bumping on every `PERFORM_UPDATE` (`was_built` / `ALLOW_UPDATE`) forced `omm_baker` to do a
        // 512 KB CPU TLAS readback + 2x HashSet scan on every single frame forever!
        if !varies && !was_built && (built.flags & ALLOW_UPDATE) == 0 {
            super::rtxpt_v2::bridge::tlas::bump_bottoms_for_mode_switch();
        }
        let place = t.beside.map(|(place, _)| place as u32);
        self.places.put((at / ALIGN) as u32, place.unwrap_or(UNKEPT));
        place.unwrap_or(NOWHERE)
    }

    /// A structure was made smaller: what is kept beside it goes along. (The first one's lists still find it where it was.)
    pub(super) fn made_small(&self, from: u64, to: u64) {
        let [from, to] = [from, to].map(|a| a.wrapping_sub(self.structures.va));
        self.notes("made smaller at", from, self.structures.va + to);
        let mut taken = self.taken();
        let Some(source) = taken.get(&from).cloned() else { return };
        if !taken.contains_key(&to) {
            return;
        }
        if let Some(t) = taken.get_mut(&from) {
            t.beside = None;
            t.unpacked_ibs.clear();
            t.omm_geoms = None;
        }
        let to_live_pool = if source.omm_geoms.is_some() {
            source.beside.map(|(place, _)| self.pool.va + place)
        } else {
            None
        };
        if let Some(t) = taken.get_mut(&to) {
            let now = self.frame.load(Relaxed);
            if let Some((place, bytes)) = t.beside.take() {
                self.pool.leave(place, bytes, now);
            }
            for (_, _, _, _, off, bytes) in t.unpacked_ibs.drain(..).flatten() {
                self.ib_cache.leave(off, bytes, now);
            }
            (t.built, t.beside, t.unpacked_ibs, t.omm_geoms) = (
                source.built.map(|b| Built { small: true, ..b }),
                source.beside,
                source.unpacked_ibs,
                source.omm_geoms,
            );
        }
        drop(taken);
        let from_va = self.structures.va + from;
        let to_va = self.structures.va + to;
        if let Some((blas_res, arr_res)) = self.omm_table.evict(from_va) {
            let now = self.frame.load(Relaxed);
            let mut old = self.old.lock().unwrap_or_else(|e| e.into_inner());
            old.push((now, blas_res));
            old.push((now, arr_res));
        }
        if let Some(pg) = to_live_pool
            && let Some((blas_res, arr_res)) = self.omm_table.note_live(to_va, pg)
        {
            let now = self.frame.load(Relaxed);
            let mut old = self.old.lock().unwrap_or_else(|e| e.into_inner());
            old.push((now, blas_res));
            old.push((now, arr_res));
        }
        super::rtxpt_v2::omm_baker::note_evicted(from_va);
        super::rtxpt_v2::bridge::tlas::bump_bottoms_for_mode_switch();
        self.places.put((to / ALIGN) as u32, source.beside.map_or(UNKEPT, |(place, _)| place as u32));
    }

    /// For a structure of instances: where in the pool it is said where each one's triangles are.
    pub(super) fn beside(&self, address: u64) -> Option<u64> {
        self.taken().get(&address.wrapping_sub(self.structures.va))?.beside.map(|(place, _)| place)
    }

    /// A buffer the lists recorded so far still use.
    pub(super) fn no_longer(&self, buffer: ID3D12Resource) {
        self.old.lock().unwrap_or_else(|e| e.into_inner()).push((self.frame.load(Relaxed), buffer));
    }

    pub(super) fn frame(&self) {
        let now = self.frame.fetch_add(1, Relaxed) + 1;
        // (Before the memory is anybody's again. Where something was built since, the entry is that one's.)
        {
            let taken = self.taken();
            self.fading().retain(|&(since, at, _)| {
                let stays = since + super::field::FRAMES > now;
                if !stays && taken.get(&at).is_none_or(|t| t.built.is_none()) {
                    self.places.put((at / ALIGN) as u32, NOWHERE);
                }
                stays
            });
        }
        self.structures.frame(now);
        self.pool.frame(now);
        self.ib_cache.frame(now);
        self.old.lock().unwrap_or_else(|e| e.into_inner()).retain(|(since, _)| since + super::field::FRAMES > now);
    }

    /// The buffers programs look a hit's triangle up in, for files: what their names end in, and the bytes that are used.
    pub(super) fn all(&self) -> [(&'static str, &ID3D12Resource, u64); 2] {
        [("-corners.bin", self.pool.resource(), self.pool.end()), ("-places.bin", &self.places.resource, self.places.bytes)]
    }

    /// Every structure in a line: its address, how much memory it has, what it was built as, and what is kept beside it.
    pub(super) fn text(&self) -> String {
        let mut lines: Vec<(u64, Taken)> = self.taken().iter().map(|(&at, t)| (at, t.clone())).collect();
        lines.sort_unstable_by_key(|(at, _)| *at);
        let mut text = format!("from {:#x}\n", self.structures.va);
        for (at, t) in lines {
            let built = t.built.map_or("not built".into(), |b| format!("flags {:#x}{}", b.flags, if b.small { " made smaller" } else { "" }));
            let beside = t.beside.map_or("nothing beside".into(), |(place, bytes)| format!("beside {place:#x}+{bytes:#x}"));
            text.push_str(&format!("{:#x} {:#x} {built} {beside}\n", self.structures.va + at, t.len));
        }
        text
    }

    /// The counters in one line.
    pub(crate) fn line(&self) -> String {
        let c = &self.counts;
        let n = |v: &AtomicU64| v.load(Relaxed);
        let (mut alive, mut pieces, mut built) = (0u64, 0u64, 0u64);
        for t in self.taken().values() {
            alive += 1;
            pieces += if t.dealt { t.len } else { 0 };
            built += u64::from(t.built.is_some());
        }
        let stretch: u64 = self.dealt.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|s| s.1).sum();
        let ((taken, memory), (kept, pool)) = (self.structures.bytes(), self.pool.bytes());
        format!(
            "structures: {} built ({} of the game's files, {} in place of an update), {} brought up to date, {} of instances ({} instances), {} made smaller; {} buffers unpacked, \
             {} triangles kept; {alive} there ({built} built), {} MiB in pieces of the engine's {} MiB, {} MiB in all with {} MiB of memory, triangles beside them {} of {} MiB; \
             {} sizes asked, {} taken, {} given back, {} without memory; {} times one was named before it was built",
            n(&c.built),
            n(&c.of_files),
            n(&c.anew),
            n(&c.updated),
            n(&c.of_instances),
            n(&c.instances),
            n(&c.made_small),
            n(&c.unpacked),
            n(&c.triangles),
            pieces >> 20,
            stretch >> 20,
            taken >> 20,
            memory >> 20,
            kept >> 20,
            pool >> 20,
            n(&c.asked),
            n(&c.taken),
            n(&c.given_back),
            n(&c.refused),
            n(&c.early)
        )
    }
}

/// Whether the card is one of NVIDIA's. (Its driver may stop for good where a structure that can be made smaller is brought up to date as one.)
fn of_nvidia(device: &ID3D12Device) -> bool {
    // SAFETY: plain queries.
    unsafe {
        let of = |f: IDXGIFactory4| f.EnumAdapterByLuid::<IDXGIAdapter1>(device.GetAdapterLuid())?.GetDesc1();
        CreateDXGIFactory1().and_then(of).is_ok_and(|d| d.VendorId == 0x10DE)
    }
}

/// What a structure takes on a card that builds none: the engine keeps memory for it, and nobody ever fills or reads it.
const NOBODY: u64 = 1024;

/// Builds a structure without instances, and waits for it: its address.
fn empty(device: &ID3D12Device, own: &ID3D12Device5, queue: &ID3D12CommandQueue, structures: &Field, mapper: &Mapper) -> Result<u64, String> {
    let of = inputs(TOP, FAST_TRACE, 0, 0, &[]);
    let [bytes, notes, _] = ask(own, &of);
    let at = structures.va + structures.take(bytes)?;
    let scratch = own_buffer(device, notes)?;
    // SAFETY: a list of our own with one build into memory of ours, run to its end before anything of it goes.
    unsafe {
        let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).map_err(err("an allocator"))?;
        let list: ID3D12GraphicsCommandList7 = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).map_err(err("a list"))?;
        let desc = D3D12_BUILD_RAYTRACING_ACCELERATION_STRUCTURE_DESC {
            DestAccelerationStructureData: at,
            Inputs: of,
            SourceAccelerationStructureData: 0,
            ScratchAccelerationStructureData: scratch.GetGPUVirtualAddress(),
        };
        list.BuildRaytracingAccelerationStructure(&desc, None);
        list.Close().map_err(err("the empty structure's list"))?;
        mapper.before(queue)?;
        queue.ExecuteCommandLists(&[Some(list.cast().map_err(err("a list"))?)]);
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("a fence"))?;
        queue.Signal(&fence, 1).map_err(err("a signal"))?;
        fence.SetEventOnCompletion(1, Default::default()).map_err(err("a wait"))?;
        device.GetDeviceRemovedReason().map_err(err("the card, after an empty structure"))?;
    }
    Ok(at)
}

#[cfg(test)]
#[path = "rays_tests.rs"]
mod tests;

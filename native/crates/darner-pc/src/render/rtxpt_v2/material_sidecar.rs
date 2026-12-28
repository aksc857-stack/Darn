//! Lock-free per-route-index PBR material sidecar populated by GTA VI's `0x4EE0570`
//! (`rt_build_hit_record`) and `0x006A87C0` (`rt_patch_ped_hit_record`) hooks.
//!
//! Uploaded lazily to GPU `t_RageMaterialSidecar` (`t8`) ONLY when `writes()` advances,
//! giving every secondary BVH hit (across `Reference`, `NEE-AT`, `ReSTIR DI+GI`, `ReSTIR-PT`,
//! and `V2WaterRefl`) exact `BumpTex`, `SpecularTex` (PRM: R=metallic, G=roughness, B=AO),
//! `EmissiveTex`, `TintPaletteTex` (2D ped palette), `StudioPed` 8-layer clothing offsets,
//! and live hair-dye / vehicle-paint RGB10 CBV tints — with zero screen-space hacks.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Direct 1:1 `routeIdx` table matching RAGE's 16,384-slot 116-byte routing table.
pub const SIDECAR_DIRECT_SLOTS: usize = 16_384;
/// Open-addressed hash table keyed by `diffuse_srv` so cached static BLAS records
/// (built before `routeIdx` assignment) also resolve their exact PBR sidecar in O(1).
pub const SIDECAR_HASH_SLOTS: usize = 65_536;
pub const SIDECAR_TOTAL_SLOTS: usize = SIDECAR_DIRECT_SLOTS + SIDECAR_HASH_SLOTS;
/// Dirty-tracking granularity: 64 entries x 32B = 2 KiB per chunk (1,280 chunks = 20 x u64 bitmask).
pub const SIDECAR_CHUNK_SLOTS: usize = 64;
pub const SIDECAR_NUM_CHUNKS: usize = SIDECAR_TOTAL_SLOTS / SIDECAR_CHUNK_SLOTS;
pub const SIDECAR_DIRTY_WORDS: usize = SIDECAR_NUM_CHUNKS / 64;

const _: () = assert!(SIDECAR_TOTAL_SLOTS.is_multiple_of(SIDECAR_CHUNK_SLOTS));
const _: () = assert!(SIDECAR_NUM_CHUNKS.is_multiple_of(64));

/// Matches `struct RageMaterialSidecar` (`32B`) in `Bindings/SceneBindings.hlsli` (`t8`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RageMaterialSidecar {
    /// 32-bit bindless SRV heap slot for `BumpTex` (`g_bvhShaderTable + 0x09`).
    pub bump_srv: u32,
    /// 32-bit bindless SRV heap slot for `SpecularTex` (`g_bvhShaderTable + 0x0A`, PRM: R=metal, G=rough, B=AO).
    pub spec_srv: u32,
    /// 32-bit bindless SRV heap slot for `Emissive` (`g_bvhShaderTable + 0x0B`).
    pub emissive_srv: u32,
    /// `SpecularTex2` (`+0x0E`) OR packed RGB10 live CBV tint when `pbr_packed0 & 128 != 0`.
    pub spec2_srv: u32,
    /// 2D `TintPaletteTex` SRV (`+0x2D`) OR `StudioPed` byte offset when `pbr_packed0 & 32 != 0`.
    pub tint_srv: u32,
    /// `[0..15]` = `shader_type_id`, `[16..17]` = `schema_kind`, bit 18 = `is_alpha_glass` (`RB_ALPHA`/`RB_GLASS` / `word0 & 0x4000`),
    /// bit 19 = `diff_is_non_albedo` (`diffuse_srv` aliases `bump_srv`/`SpecularTex` or binds a linear non-sRGB vehicle data map),
    /// bit 20 = `has_diffuse_alpha` (world/prop `schema_kind == 0` sRGB texture with multi-bit alpha channel, e.g. clear glass bottles).
    pub shader_type_flags: u32,
    /// Bitflags:
    ///   - bit 0 (`1`):   valid entry
    ///   - bit 1 (`2`):   has `bump_srv`
    ///   - bit 2 (`4`):   has `spec_srv`
    ///   - bit 3 (`8`):   has `emissive_srv`
    ///   - bit 4 (`16`):  has ped 2D `TintPaletteTex` (`tint_srv` = SRV, bits `[8..31]` = packed row0/1/2)
    ///   - bit 5 (`32`):  is `StudioPed` 8-layer material (`tint_srv` = byte offset in `t_StudioPedMat`)
    ///   - bit 6 (`64`):  is character / ped entity
    ///   - bit 7 (`128`): `spec2_srv` holds packed RGB10 live CBV tint (ped hair dye or vehicle paint)
    pub pbr_packed0: u32,
    /// Exact `out_rec + 0x34` diffuse SRV slot written by `0x4EE0570` for lockstep validation.
    pub diffuse_srv_check: u32,
}

const _: () = assert!(std::mem::size_of::<RageMaterialSidecar>() == 32);

struct SidecarStore {
    slots: Box<[[AtomicU32; 8]; SIDECAR_TOTAL_SLOTS]>,
    dirty_chunks: [AtomicU64; SIDECAR_DIRTY_WORDS],
    writes: AtomicU64,
    with_bump: AtomicU64,
    with_spec: AtomicU64,
    with_emissive: AtomicU64,
    with_ped_tint: AtomicU64,
    with_studio_ped: AtomicU64,
    with_cbv_tint: AtomicU64,
}

static SIDECAR: OnceLock<SidecarStore> = OnceLock::new();

fn store() -> &'static SidecarStore {
    SIDECAR.get_or_init(|| {
        let mut vec: Vec<[AtomicU32; 8]> = Vec::with_capacity(SIDECAR_TOTAL_SLOTS);
        for _ in 0..SIDECAR_TOTAL_SLOTS {
            vec.push(std::array::from_fn(|_| AtomicU32::new(0)));
        }
        let slots = vec
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("exact SIDECAR_TOTAL_SLOTS length"));
        SidecarStore {
            slots,
            dirty_chunks: std::array::from_fn(|_| AtomicU64::new(0)),
            writes: AtomicU64::new(0),
            with_bump: AtomicU64::new(0),
            with_spec: AtomicU64::new(0),
            with_emissive: AtomicU64::new(0),
            with_ped_tint: AtomicU64::new(0),
            with_studio_ped: AtomicU64::new(0),
            with_cbv_tint: AtomicU64::new(0),
        }
    })
}

#[inline]
fn mark_chunk_dirty(st: &SidecarStore, slot_idx: usize) {
    let chunk = slot_idx / SIDECAR_CHUNK_SLOTS;
    st.dirty_chunks[chunk >> 6].fetch_or(1u64 << (chunk & 63), Ordering::Release);
}

#[inline]
fn write_slot(st: &SidecarStore, slot_idx: usize, entry: RageMaterialSidecar) {
    let slot = &st.slots[slot_idx];
    // Fast-skip identical writes to avoid redundant atomic traffic & dirty-chunk GPU uploads.
    if slot[6].load(Ordering::Acquire) == entry.pbr_packed0
        && slot[7].load(Ordering::Relaxed) == entry.diffuse_srv_check
        && slot[5].load(Ordering::Relaxed) == entry.shader_type_flags
        && slot[0].load(Ordering::Relaxed) == entry.bump_srv
        && slot[1].load(Ordering::Relaxed) == entry.spec_srv
        && slot[2].load(Ordering::Relaxed) == entry.emissive_srv
        && slot[3].load(Ordering::Relaxed) == entry.spec2_srv
        && slot[4].load(Ordering::Relaxed) == entry.tint_srv
    {
        return;
    }
    slot[6].store(0, Ordering::Relaxed);
    slot[0].store(entry.bump_srv, Ordering::Relaxed);
    slot[1].store(entry.spec_srv, Ordering::Relaxed);
    slot[2].store(entry.emissive_srv, Ordering::Relaxed);
    slot[3].store(entry.spec2_srv, Ordering::Relaxed);
    slot[4].store(entry.tint_srv, Ordering::Relaxed);
    slot[5].store(entry.shader_type_flags, Ordering::Relaxed);
    slot[7].store(entry.diffuse_srv_check, Ordering::Relaxed);
    slot[6].store(entry.pbr_packed0, Ordering::Release);
    mark_chunk_dirty(st, slot_idx);
}

/// O(1) fast check used during `00-stock` (when armed but not enabled) so already-captured static
/// routes cost ~1 atomic load instead of re-running DXGI format & shader-table extraction.
#[inline]
pub fn has_exact_route_diff(route_idx: usize, diffuse_srv: u32) -> bool {
    let Some(st) = SIDECAR.get() else {
        return false;
    };
    let slot = &st.slots[route_idx & (SIDECAR_DIRECT_SLOTS - 1)];
    (slot[6].load(Ordering::Acquire) & 1) != 0 && slot[7].load(Ordering::Relaxed) == diffuse_srv
}

/// O(1) fast hash-table check used during `00-stock` for cached static drawable builds
/// (`0x1452ED350`, `entity == NULL`) so already-captured static materials skip re-extraction.
#[inline]
pub fn has_hash_diff(diffuse_srv: u32) -> bool {
    if diffuse_srv < 16 {
        return false;
    }
    let Some(st) = SIDECAR.get() else {
        return false;
    };
    let mask = SIDECAR_HASH_SLOTS - 1;
    let base = (diffuse_srv.wrapping_mul(2_654_435_761) as usize) & mask;
    for probe in 0..8usize {
        let slot = &st.slots[SIDECAR_DIRECT_SLOTS + ((base + probe) & mask)];
        let d = slot[7].load(Ordering::Relaxed);
        if d == 0 {
            return false;
        }
        if d == diffuse_srv && (slot[6].load(Ordering::Acquire) & 1) != 0 {
            return true;
        }
    }
    false
}

/// Publishes a cached static drawable's PBR sidecar (`CBaseModelInfo::BuildCachedHitRecords`,
/// `0x1452ED350`, `entity == NULL`) ONLY into the `diffuse_srv` hash table (`16384..81920`)
/// without touching any live direct `route_idx` slot (`0..16384`).
pub fn publish_hash_only(entry: RageMaterialSidecar) {
    let diff = entry.diffuse_srv_check;
    if diff < 16 {
        return;
    }
    let st = store();
    let entry_has_studio_ped = (entry.pbr_packed0 & 32) != 0;
    let entry_is_veh = ((entry.shader_type_flags >> 16) & 3) == 1 || (entry.shader_type_flags & 0xFFFF) == 478;
    let mask = SIDECAR_HASH_SLOTS - 1;
    let base = (diff.wrapping_mul(2_654_435_761) as usize) & mask;
    let mut hash_entry = entry;
    if entry_is_veh && (hash_entry.pbr_packed0 & 128) != 0 {
        hash_entry.pbr_packed0 &= !128;
        hash_entry.spec2_srv = 0;
    }
    if entry.bump_srv != 0
        || entry.spec_srv != 0
        || entry.emissive_srv != 0
        || entry.tint_srv != 0
        || entry_has_studio_ped
        || (entry.pbr_packed0 & 0xC0) != 0
        || (((entry.shader_type_flags >> 16) & 3) == 0
            || ((entry.shader_type_flags >> 16) & 3) == 2
            || (entry.shader_type_flags & (0xFF << 18)) != 0)
    {
        for probe in 0..8usize {
            let idx = SIDECAR_DIRECT_SLOTS + ((base + probe) & mask);
            let slot = &st.slots[idx];
            let cur_diff = slot[7].load(Ordering::Relaxed);
            if cur_diff == 0 || cur_diff == diff {
                // Never let an untinted cached static write clobber a live ped tint / StudioPed entry.
                if cur_diff == diff {
                    let cur_pbr = slot[6].load(Ordering::Acquire);
                    if (cur_pbr & (16 | 32 | 64)) != 0 && (hash_entry.pbr_packed0 & (16 | 32 | 64)) == 0 {
                        return;
                    }
                }
                write_slot(st, idx, hash_entry);
                st.writes.fetch_add(1, Ordering::Relaxed);
                break;
            }
        }
    }
}

/// Publishes one resolved PBR sidecar entry for `route_idx` (`0..16384`) AND inserts it into the
/// `diffuse_srv` hash table (`16384..81920`) so cached static BLAS records also resolve in O(1).
pub fn publish(route_idx: usize, mut entry: RageMaterialSidecar) {
    let st = store();
    let diff = entry.diffuse_srv_check;
    let entry_has_studio_ped = (entry.pbr_packed0 & 32) != 0;
    let entry_has_ped_tint = !entry_has_studio_ped && (entry.pbr_packed0 & 16) != 0 && entry.tint_srv >= 36;

    let entry_is_veh = ((entry.shader_type_flags >> 16) & 3) == 1 || (entry.shader_type_flags & 0xFFFF) == 478;
    if diff >= 16 {
        let mask = SIDECAR_HASH_SLOTS - 1;
        let base = (diff.wrapping_mul(2_654_435_761) as usize) & mask;
        // Never allow a later untinted cached write for the same `diffuse_srv` to erase
        // a live `StudioPed`, ped 2D `TintPaletteTex`, or ped hair CBV tint binding.
        // CRITICAL: NEVER copy per-vehicle paint `cbv_tint` (`schema_kind == 1`) from the
        // shared `diffuse_srv` hash table — all vehicles share the same paint-base SRVs (`35287`,
        // `36479`, `31`), so copying Car A's white paint onto Car B turns red cars white in reflections!
        if !entry_has_ped_tint && !entry_has_studio_ped && !entry_is_veh {
            for probe in 0..8usize {
                let hslot = &st.slots[SIDECAR_DIRECT_SLOTS + ((base + probe) & mask)];
                let hd = hslot[7].load(Ordering::Relaxed);
                if hd == diff {
                    let h_tint = hslot[4].load(Ordering::Relaxed);
                    let h_pbr = hslot[6].load(Ordering::Relaxed);
                    let h_stf = hslot[5].load(Ordering::Relaxed);
                    let h_is_veh = ((h_stf >> 16) & 3) == 1 || (h_stf & 0xFFFF) == 478;
                    if (h_pbr & 32) != 0 {
                        entry.tint_srv = h_tint;
                        entry.pbr_packed0 = (entry.pbr_packed0 & 0xCF) | (h_pbr & 0x40) | 32;
                    } else if (h_pbr & 16) != 0 && h_tint >= 36 {
                        entry.tint_srv = h_tint;
                        entry.pbr_packed0 = (entry.pbr_packed0 & 0xCF) | (h_pbr & 0xFFFF_FF50);
                    } else if !h_is_veh && (h_pbr & 0xC0) != 0 {
                        if (h_pbr & 128) != 0 && (entry.pbr_packed0 & 128) == 0 {
                            entry.spec2_srv = hslot[3].load(Ordering::Relaxed);
                            entry.pbr_packed0 |= 128;
                        }
                        if (h_pbr & 64) != 0 {
                            entry.pbr_packed0 |= 64;
                        }
                    }
                    break;
                }
                if hd == 0 {
                    break;
                }
            }
        }
        if entry.bump_srv != 0
            || entry.spec_srv != 0
            || entry.emissive_srv != 0
            || entry.tint_srv != 0
            || entry_has_studio_ped
            || (entry.pbr_packed0 & 0xC0) != 0
            || (diff >= 16
                && (((entry.shader_type_flags >> 16) & 3) == 0
                    || ((entry.shader_type_flags >> 16) & 3) == 2
                    || (entry.shader_type_flags & (0xFF << 18)) != 0))
        {
            // Strip per-vehicle instance paint `cbv_tint` before storing into the shared `diffuse_srv`
            // hash table so PBR bump/spec/schema flags remain available without poisoning other cars' colors.
            let mut hash_entry = entry;
            if entry_is_veh && (hash_entry.pbr_packed0 & 128) != 0 {
                hash_entry.pbr_packed0 &= !128;
                hash_entry.spec2_srv = 0;
            }
            for probe in 0..8usize {
                let idx = SIDECAR_DIRECT_SLOTS + ((base + probe) & mask);
                let slot = &st.slots[idx];
                let cur_diff = slot[7].load(Ordering::Relaxed);
                if cur_diff == 0 || cur_diff == diff {
                    write_slot(st, idx, hash_entry);
                    break;
                }
            }
        }
    }
    write_slot(st, route_idx & (SIDECAR_DIRECT_SLOTS - 1), entry);

    st.writes.fetch_add(1, Ordering::Relaxed);
    if entry.bump_srv != 0 {
        st.with_bump.fetch_add(1, Ordering::Relaxed);
    }
    if entry.spec_srv != 0 {
        st.with_spec.fetch_add(1, Ordering::Relaxed);
    }
    if entry.emissive_srv != 0 {
        st.with_emissive.fetch_add(1, Ordering::Relaxed);
    }
    if (entry.pbr_packed0 & 16) != 0 && entry.tint_srv != 0 {
        st.with_ped_tint.fetch_add(1, Ordering::Relaxed);
    }
    if (entry.pbr_packed0 & 32) != 0 {
        st.with_studio_ped.fetch_add(1, Ordering::Relaxed);
    }
    if (entry.pbr_packed0 & 128) != 0 {
        st.with_cbv_tint.fetch_add(1, Ordering::Relaxed);
    }
}

/// Merges a cached-BLAS ped 2D palette tint update (`0x006A87C0`) into the sidecar store.
pub fn patch_ped_tint(route_idx: usize, diffuse_srv: u32, tint_srv: u32, raw_ped_rows: u32) {
    if !(36..1_000_000).contains(&tint_srv) || (raw_ped_rows & 0xFF) == 0xFF {
        return;
    }
    let st = store();
    let slot = &st.slots[route_idx & (SIDECAR_DIRECT_SLOTS - 1)];
    let cur_diff = slot[7].load(Ordering::Relaxed);
    let mut entry = if cur_diff == diffuse_srv && cur_diff >= 16 {
        RageMaterialSidecar {
            bump_srv: slot[0].load(Ordering::Relaxed),
            spec_srv: slot[1].load(Ordering::Relaxed),
            emissive_srv: slot[2].load(Ordering::Relaxed),
            spec2_srv: slot[3].load(Ordering::Relaxed),
            tint_srv,
            shader_type_flags: slot[5].load(Ordering::Relaxed),
            pbr_packed0: (slot[6].load(Ordering::Relaxed) & 0xFF)
                | 1
                | (1 << 4)
                | (1 << 6)
                | ((raw_ped_rows & 0x00FF_FFFF) << 8),
            diffuse_srv_check: diffuse_srv,
        }
    } else {
        RageMaterialSidecar {
            tint_srv,
            pbr_packed0: 1 | (1 << 4) | (1 << 6) | ((raw_ped_rows & 0x00FF_FFFF) << 8),
            diffuse_srv_check: diffuse_srv,
            ..Default::default()
        }
    };
    if entry.bump_srv == 0 && entry.spec_srv == 0 && diffuse_srv >= 16 {
        let mask = SIDECAR_HASH_SLOTS - 1;
        let base = (diffuse_srv.wrapping_mul(2_654_435_761) as usize) & mask;
        for probe in 0..8usize {
            let hslot = &st.slots[SIDECAR_DIRECT_SLOTS + ((base + probe) & mask)];
            let hd = hslot[7].load(Ordering::Relaxed);
            if hd == diffuse_srv {
                entry.bump_srv = hslot[0].load(Ordering::Relaxed);
                entry.spec_srv = hslot[1].load(Ordering::Relaxed);
                entry.emissive_srv = hslot[2].load(Ordering::Relaxed);
                entry.spec2_srv = hslot[3].load(Ordering::Relaxed);
                entry.shader_type_flags = hslot[5].load(Ordering::Relaxed);
                entry.pbr_packed0 |= hslot[6].load(Ordering::Relaxed) & 0x0F;
                break;
            }
            if hd == 0 {
                break;
            }
        }
    }
    publish(route_idx, entry);
}

/// Backfills a packed RGB10 live CBV paint tint onto a direct `route_idx` sidecar slot when
/// `0x22C3E0` resolves a vehicle's primary paint after `0x4EE0570` already built its BLAS routes.
/// Updates ONLY the direct slot (never the shared `diffuse_srv` hash table) so other cars are untouched.
pub fn patch_cbv_tint(route_idx: usize, rgb10: u32) -> bool {
    let st = store();
    let slot_idx = route_idx & (SIDECAR_DIRECT_SLOTS - 1);
    let slot = &st.slots[slot_idx];
    let cur_pbr = slot[6].load(Ordering::Acquire);
    if (cur_pbr & 1) == 0 || (cur_pbr & 128) != 0 {
        return false;
    }
    slot[3].store(rgb10, Ordering::Relaxed);
    slot[6].store(cur_pbr | 128, Ordering::Release);
    mark_chunk_dirty(st, slot_idx);
    st.writes.fetch_add(1, Ordering::Relaxed);
    st.with_cbv_tint.fetch_add(1, Ordering::Relaxed);
    true
}

/// Reads the current direct sidecar entry for `route_idx` (used by 1-pixel forensic probes).
pub fn read_direct(route_idx: usize) -> RageMaterialSidecar {
    let Some(s) = SIDECAR.get() else {
        return RageMaterialSidecar::default();
    };
    let slot = &s.slots[route_idx & (SIDECAR_DIRECT_SLOTS - 1)];
    let pbr_packed0 = slot[6].load(Ordering::Acquire);
    RageMaterialSidecar {
        bump_srv: slot[0].load(Ordering::Relaxed),
        spec_srv: slot[1].load(Ordering::Relaxed),
        emissive_srv: slot[2].load(Ordering::Relaxed),
        spec2_srv: slot[3].load(Ordering::Relaxed),
        tint_srv: slot[4].load(Ordering::Relaxed),
        shader_type_flags: slot[5].load(Ordering::Relaxed),
        pbr_packed0,
        diffuse_srv_check: slot[7].load(Ordering::Relaxed),
    }
}

/// Monotonic write counter used to skip redundant 2.62 MiB CPU->GPU copies when static.
pub fn writes() -> u64 {
    SIDECAR.get().map_or(0, |s| s.writes.load(Ordering::Relaxed))
}

/// Returns `(writes, with_bump, with_spec, with_emissive, with_ped_tint, with_studio_ped, with_cbv_tint)`.
pub fn stats() -> (u64, u64, u64, u64, u64, u64, u64) {
    let Some(s) = SIDECAR.get() else {
        return (0, 0, 0, 0, 0, 0, 0);
    };
    (
        s.writes.load(Ordering::Relaxed),
        s.with_bump.load(Ordering::Relaxed),
        s.with_spec.load(Ordering::Relaxed),
        s.with_emissive.load(Ordering::Relaxed),
        s.with_ped_tint.load(Ordering::Relaxed),
        s.with_studio_ped.load(Ordering::Relaxed),
        s.with_cbv_tint.load(Ordering::Relaxed),
    )
}

/// Atomically drains the 20-word dirty-chunk bitmask and returns `(words, dirty_chunk_count)`.
/// Returns `None` when zero chunks changed since the last sync (fast path: 0 GPU copies).
pub(crate) fn take_dirty_chunks() -> Option<([u64; SIDECAR_DIRTY_WORDS], usize)> {
    let s = SIDECAR.get()?;
    let mut words = [0u64; SIDECAR_DIRTY_WORDS];
    let mut count = 0usize;
    for (dst, src) in words.iter_mut().zip(s.dirty_chunks.iter()) {
        let w = src.swap(0, Ordering::AcqRel);
        *dst = w;
        count += w.count_ones() as usize;
    }
    (count > 0).then_some((words, count))
}

/// Copies a contiguous slot range `[start_slot..start_slot + dst.len()]` from the live atomic store.
pub(crate) fn copy_slot_range(start_slot: usize, dst: &mut [RageMaterialSidecar]) {
    let Some(s) = SIDECAR.get() else {
        return;
    };
    let end = (start_slot + dst.len()).min(SIDECAR_TOTAL_SLOTS);
    if start_slot >= end {
        return;
    }
    for (out, slot) in dst[..(end - start_slot)].iter_mut().zip(s.slots[start_slot..end].iter()) {
        let pbr_packed0 = slot[6].load(Ordering::Acquire);
        *out = RageMaterialSidecar {
            bump_srv: slot[0].load(Ordering::Relaxed),
            spec_srv: slot[1].load(Ordering::Relaxed),
            emissive_srv: slot[2].load(Ordering::Relaxed),
            spec2_srv: slot[3].load(Ordering::Relaxed),
            tint_srv: slot[4].load(Ordering::Relaxed),
            shader_type_flags: slot[5].load(Ordering::Relaxed),
            pbr_packed0,
            diffuse_srv_check: slot[7].load(Ordering::Relaxed),
        };
    }
}

/// Copies the full live sidecar snapshot (used by unit tests).
#[cfg(test)]
pub(crate) fn copy_into(dst: &mut [RageMaterialSidecar]) -> bool {
    let Some(s) = SIDECAR.get() else {
        return false;
    };
    if s.writes.load(Ordering::Relaxed) == 0 {
        return false;
    }
    copy_slot_range(0, dst);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidecar_publish_and_preserve_studio_ped_over_cached_write() {
        let route = 4242usize;
        let diff = 555_123u32;
        publish(
            route,
            RageMaterialSidecar {
                bump_srv: 100,
                spec_srv: 200,
                tint_srv: 3840 * 5,
                pbr_packed0: 1 | 2 | 4 | 32 | 64,
                diffuse_srv_check: diff,
                ..Default::default()
            },
        );
        // Simulate a later untinted write for the same diffuse SRV at another route slot.
        publish(
            route + 1,
            RageMaterialSidecar {
                bump_srv: 100,
                spec_srv: 200,
                pbr_packed0: 1 | 2 | 4,
                diffuse_srv_check: diff,
                ..Default::default()
            },
        );
        let mut buf = vec![RageMaterialSidecar::default(); SIDECAR_TOTAL_SLOTS];
        assert!(copy_into(&mut buf));
        assert_eq!(buf[route + 1].tint_srv, 3840 * 5);
        assert_ne!(buf[route + 1].pbr_packed0 & 32, 0);
    }

    #[test]
    fn sidecar_publish_indexes_alpha_glass_without_pbr_maps() {
        let route = 4343usize;
        let diff = 555_456u32;
        publish(
            route,
            RageMaterialSidecar {
                shader_type_flags: 1 << 18,
                pbr_packed0: 1,
                diffuse_srv_check: diff,
                ..Default::default()
            },
        );
        let mut buf = vec![RageMaterialSidecar::default(); SIDECAR_TOTAL_SLOTS];
        assert!(copy_into(&mut buf));
        let mask = SIDECAR_HASH_SLOTS - 1;
        let base = (diff.wrapping_mul(2_654_435_761) as usize) & mask;
        let found = (0..8usize).any(|p| {
            let e = buf[SIDECAR_DIRECT_SLOTS + ((base + p) & mask)];
            e.diffuse_srv_check == diff && (e.shader_type_flags & (1 << 18)) != 0
        });
        assert!(found, "alpha-glass sidecar must be indexed in diffuse_srv hash table");
    }

    #[test]
    fn sidecar_publish_indexes_diffuse_alpha_glass_and_checks_dxgi_alpha_formats() {
        assert!(super::super::bridge::has_multi_bit_alpha_dxgi_format(78)); // BC3_UNORM_SRGB
        assert!(super::super::bridge::has_multi_bit_alpha_dxgi_format(99)); // BC7_UNORM_SRGB
        assert!(super::super::bridge::has_multi_bit_alpha_dxgi_format(29)); // R8G8B8A8_UNORM_SRGB
        assert!(!super::super::bridge::has_multi_bit_alpha_dxgi_format(72)); // BC1_UNORM_SRGB
        assert!(!super::super::bridge::has_multi_bit_alpha_dxgi_format(83)); // BC5_UNORM

        let route = 4344usize;
        let diff = 555_457u32;
        publish(
            route,
            RageMaterialSidecar {
                shader_type_flags: 698 | (1 << 20),
                pbr_packed0: 1,
                diffuse_srv_check: diff,
                ..Default::default()
            },
        );
        let mut buf = vec![RageMaterialSidecar::default(); SIDECAR_TOTAL_SLOTS];
        assert!(copy_into(&mut buf));
        let mask = SIDECAR_HASH_SLOTS - 1;
        let base = (diff.wrapping_mul(2_654_435_761) as usize) & mask;
        let found = (0..8usize).any(|p| {
            let e = buf[SIDECAR_DIRECT_SLOTS + ((base + p) & mask)];
            e.diffuse_srv_check == diff && (e.shader_type_flags & (1 << 20)) != 0
        });
        assert!(found, "diffuse-alpha sidecar must be indexed in diffuse_srv hash table");
    }

    #[test]
    fn vehicle_paint_tint_is_not_shared_across_cars_via_diffuse_hash() {
        let diff = 555_789u32;
        let white_route = 4401usize;
        let red_route = 4402usize;
        publish(
            white_route,
            RageMaterialSidecar {
                bump_srv: 101,
                spec_srv: 202,
                spec2_srv: 700 | (700 << 10) | (700 << 20),
                shader_type_flags: 402 | (1 << 16),
                pbr_packed0: 1 | 2 | 4 | 128,
                diffuse_srv_check: diff,
                ..Default::default()
            },
        );
        publish(
            red_route,
            RageMaterialSidecar {
                bump_srv: 101,
                spec_srv: 202,
                shader_type_flags: 402 | (1 << 16),
                pbr_packed0: 1 | 2 | 4,
                diffuse_srv_check: diff,
                ..Default::default()
            },
        );
        let mut buf = vec![RageMaterialSidecar::default(); SIDECAR_TOTAL_SLOTS];
        assert!(copy_into(&mut buf));
        assert_eq!(buf[white_route].pbr_packed0 & 128, 128);
        assert_eq!(buf[red_route].pbr_packed0 & 128, 0, "vehicle paint CBV tint must not bleed between cars");

        let red_rgb10 = 260 | (3 << 10);
        assert!(patch_cbv_tint(red_route, red_rgb10));
        assert!(copy_into(&mut buf));
        assert_eq!(buf[red_route].pbr_packed0 & 128, 128);
        assert_eq!(buf[red_route].spec2_srv, red_rgb10);
        assert_eq!(buf[white_route].spec2_srv, 700 | (700 << 10) | (700 << 20));
    }
}

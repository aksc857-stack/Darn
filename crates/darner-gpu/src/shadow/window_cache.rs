//! Pressure-triggered retirement of unused, read-only windows. The normal
//! host-RAM policy can keep them for five minutes on a 64 GiB machine even
//! after new windows are refused local memory. This opt-in experiment
//! (`DARNER_WINDOW_CACHE_TRIM=1`) shortens only their idle grace to five
//! seconds, retaining the existing four-frame and Arc/COM ownership checks.
//!
//! No allocation limit is raised and no live view is discarded. Mapped local
//! windows count too; system-memory windows, placed title memory and anything
//! ever declared GPU-written retain their normal policy. An explicit
//! `DARNER_CARD_WINDOWS_IDLE_MS`, including zero, takes precedence. The caller
//! holds LOOSE through selection/removal, then uses the existing retirement
//! path, so a new reader cannot acquire an entry between those operations.
use super::{Arc, BTreeMap, Ordering, Shadow};

const PRESSURE_IDLE_MS: u64 = 5_000;

pub(super) fn pressure() -> Option<bool> {
    if !crate::asked_for!("DARNER_WINDOW_CACHE_TRIM") { return None; }
    Some(matches!(super::window_admission(1),
        Err(crate::residency::Fallback::Budget | crate::residency::Fallback::Cap)))
}

fn grace(s: &Shadow, ordinary: u64, explicit: Option<u64>, pressure: bool) -> u64 {
    if let Some(ms) = explicit {
        return if ms > 0 && s.card.is_some() { ordinary.min(ms) } else { ordinary };
    }
    let local = s.mapped || s.card.as_ref().is_some_and(|c| !c.system && c.paged.is_none());
    if pressure && s.window && local && s.place.is_none() && !s.written.load(Ordering::Relaxed) {
        ordinary.min(PRESSURE_IDLE_MS)
    } else { ordinary }
}

fn unreferenced(s: &Arc<Shadow>) -> bool {
    Arc::strong_count(s) == 1
        && crate::host::references(&s.buffer) == 1
        // Slots made before a late move still name the shared CPU buffer.
        && s.card.as_ref().is_none_or(|c| c.staging.shared().is_none_or(|b| crate::host::references(b) == 1))
}

pub(super) fn pick(
    map: &BTreeMap<(u64, u64), Arc<Shadow>>, ordinary: u64, explicit: Option<u64>,
    pressure: Option<bool>, old: impl Fn(u64, u64) -> bool,
) -> Vec<(u64, u64)> {
    let (mut local_idle, mut held, mut freed_bytes) = (0, 0, 0u64);
    let result = map.iter().filter_map(|(key, s)| {
        if pressure.is_none() && Arc::strong_count(s) != 1 { return None; }
        let ms = grace(s, ordinary, explicit, pressure == Some(true));
        if !old(s.used.load(Ordering::Relaxed), ms) { return None; }
        let accelerated = ms < ordinary && explicit.is_none();
        if accelerated { local_idle += 1; }
        if !unreferenced(s) {
            if accelerated { held += 1; }
            return None;
        }
        if accelerated { freed_bytes += s.len; }
        Some(*key)
    }).collect();
    if let Some(pressure) = pressure {
        tracing::info!(pressure, idle_windows = local_idle, held_windows = held,
            retiring_mib = freed_bytes as f64 / (1024.0 * 1024.0),
            "window cache trim: read-only local copies idle for five seconds (DARNER_WINDOW_CACHE_TRIM)");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Uses real software-device resources and COM references, but submits no
    /// GPU work. In addition to recorded-list Arc ownership, both a current
    /// descriptor and an older descriptor naming the shared staging buffer
    /// must prevent retirement. Synthetic memory only, no title or window.
    #[test]
    fn pressure_trim_keeps_lists_and_both_generations_of_descriptors() {
        if !crate::switch::on("DARNER_D3D12_WARP") { return; }
        let h = crate::host::host().expect("explicit WARP test needs its device");
        assert!(h.adapter_name().expect("adapter identity").1, "software adapter required");
        let (cpu, data) = h.upload_buffer(65536).expect("synthetic staging");
        let buffer = h.uav_buffer(65536).expect("synthetic card side");
        // SAFETY: a live synthetic resource.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, data, gpu, 0x10000, 65536);
        shadow.window = true;
        shadow.used.store(0, Ordering::Relaxed);
        shadow.card = Some(super::super::Card {
            staging: super::super::CardCpu::Shared(cpu), before: Default::default(),
            before_lock: Default::default(), dirty: Default::default(), sent: Default::default(),
            touched: Default::default(), me: Default::default(), nomirror: Default::default(),
            size: 65536, arena: super::super::Arena::No, system: false, paged: None,
            seen: None, onepass: Default::default(),
        });
        super::super::WINDOW_CARD_BYTES.fetch_add(65536, Ordering::Relaxed);
        let mut map = BTreeMap::new();
        let key = (0x10000, 65536);
        map.insert(key, Arc::new(shadow));
        let candidates = |map: &BTreeMap<_, _>, age| pick(map, 300_000, None, Some(true), |_, ms| age >= ms);
        assert!(candidates(&map, 4_999).is_empty());
        let list = map[&key].clone();
        assert!(candidates(&map, 5_000).is_empty(), "recorded list must keep the copy");
        drop(list);
        let slot = map[&key].buffer.clone();
        assert!(candidates(&map, 5_000).is_empty(), "current descriptor must keep the copy");
        drop(slot);
        let old_slot = map[&key].card.as_ref().unwrap().staging.shared().unwrap().clone();
        assert!(candidates(&map, 5_000).is_empty(), "old staging descriptor must keep the copy");
        drop(old_slot);
        assert_eq!(candidates(&map, 5_000), vec![key]);
        map[&key].written.store(true, Ordering::Relaxed);
        assert!(candidates(&map, 5_000).is_empty(), "GPU-written contents keep their normal lifetime");
        map[&key].written.store(false, Ordering::Relaxed);
        assert!(pick(&map, 300_000, None, Some(false), |_, ms| 5_000 >= ms).is_empty());
        assert!(pick(&map, 300_000, Some(0), Some(true), |_, ms| 5_000 >= ms).is_empty());
        assert!(pick(&map, 300_000, None, None, |_, ms| 5_000 >= ms).is_empty());
        for key in candidates(&map, 5_000) { map.remove(&key); }
        assert!(map.is_empty());

        let (buffer, data) = h.upload_buffer(65536).expect("synthetic system-memory window");
        // SAFETY: a live synthetic resource.
        let gpu = unsafe { buffer.GetGPUVirtualAddress() };
        let mut shadow = Shadow::new(buffer, data, gpu, 0x20000, 65536);
        shadow.window = true;
        assert_eq!(grace(&shadow, 300_000, None, true), 300_000, "system memory is not a VRAM candidate");
        // Policy-only mapped-local classification on WARP's ordinary upload
        // backing; this does not claim WARP implements GPU_UPLOAD heaps.
        shadow.mapped = true;
        super::super::WINDOW_MAPPED_BYTES.fetch_add(65536, Ordering::Relaxed);
        assert_eq!(grace(&shadow, 300_000, None, true), 5_000);
        assert_eq!(grace(&shadow, 1_000, None, true), 1_000, "host pressure still takes precedence");
        assert_eq!(grace(&shadow, 300_000, Some(0), true), 300_000);
        shadow.written.store(true, Ordering::Relaxed);
        assert_eq!(grace(&shadow, 300_000, None, true), 300_000);
    }
}

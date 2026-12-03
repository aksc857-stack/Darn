//! GPU decisions, rather than the CPU candidate counts, for mesh fusion.
//! December 2026's prototype preserved synthetic pixels but did not improve
//! delivered frame time. Observe eligibility and actual fused selection without
//! changing any arguments. The existing list budget owns these extra words;
//! reset, readback and collection all use the same process-fixed extent.
//! Collection happens at the list's next submission after completion: final
//! unreused lists can be absent, so these are observations, not a frame census.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub(crate) const START: usize = 5;
pub(crate) const COUNT: usize = 9;
const _: () = assert!((START + COUNT) * 4 <= 256);
static COUNTS: [AtomicU64; COUNT] = [const { AtomicU64::new(0) }; COUNT];

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| super::on() && crate::asked_for!("DARNER_MESH_FUSION_COUNTS"))
}

pub(crate) fn budget_words() -> usize { if on() { START + COUNT } else { START } }

/// Caller has completed the previous use of the list's mapped budget and owns
/// at least budget_words() initialized words. The normal reset follows this read.
pub(crate) unsafe fn collect(words: *const u32) {
    if !on() { return; }
    for (i, counter) in COUNTS.iter().enumerate() {
        // SAFETY: the caller's completed mapped budget covers START..START+COUNT.
        counter.fetch_add(u64::from(unsafe { words.add(START+i).read_volatile() }), Relaxed);
    }
}

pub(super) fn line(frames: f64) {
    if !on() { return; }
    let v=COUNTS.each_ref().map(|n|n.swap(0,Relaxed) as f64/frames.max(1.0));
    tracing::info!(eligible_runs=v[0], eligible_records=v[1], eligible_groups=v[2],
        fallback_runs=v[3], fallback_records=v[4], empty_runs=v[5],
        fused_runs=v[6], fused_records=v[7], fused_groups=v[8],
        "mesh fusion GPU observations per frame (completed lists collected on reuse; not a complete frame census)");
}

#[cfg(test)]
pub(crate) fn totals() -> [u64;COUNT] { COUNTS.each_ref().map(|n|n.load(Relaxed)) }

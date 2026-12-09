//! Rules for loading-art phase detection, memory reservations, and safe SRV replacement.
//!
//! Low draw counts and tick gaps are only hints: a pause can also satisfy them.
//! The caller separately verifies the loading artwork draw before using these
//! rules to promote a copy. Tests cover both the accepted cases and the gates
//! that reject in-world activity, exhausted budgets, and unrelated views.

/// Conservative diagnostic gate, not a proof of loading: pause may also qualify.
pub(crate) fn likely_loading(since_game_ms: Option<u64>, draws_in_row: u64, in_tick: bool) -> bool {
    !in_tick && draws_in_row >= 12 && since_game_ms.is_some_and(|ms| ms >= 160)
}

/// Zero-draw presents inherit the prior nonempty frame; before the world we
/// do not use this fallback. The low-draw signature is provisional.
pub(crate) fn render_only_loading(tick_seen: bool, world_seen: bool, last_draws: u64) -> bool {
    !tick_seen && world_seen && (1..=32).contains(&last_draws)
}

/// For the opt-in pre-world experiment only. Caller still requires the
/// verified pixel pass, a bound mip-0 view and normal memory headroom.
pub(crate) fn startup_loading(enabled: bool, world_seen: bool, last_draws: u64) -> bool {
    enabled && !world_seen && (1..=96).contains(&last_draws)
}

/// Begin before saturation, but keep a hot set for repeated illustrations.
pub(crate) fn art_reclaim_needed(live: u64) -> u64 {
    const MIB: u64 = 1 << 20;
    if live < 16 * MIB { 0 } else { (live - 12 * MIB).min(8 * MIB) }
}

#[cfg(test)]
#[test]
fn art_reclaim_is_bounded_and_starts_before_saturation() {
    let mib = 1 << 20;
    assert_eq!(art_reclaim_needed(16 * mib - 1), 0);
    assert_eq!(art_reclaim_needed(16 * mib), 4 * mib);
    assert_eq!(art_reclaim_needed(32 * mib), 8 * mib);
}

#[cfg(test)]
#[test]
fn recovered_credit_admits_the_four_previously_refused_large_layers() {
    let mib = 1 << 20;
    let cap = 32 * mib;
    let live = 30 * mib + mib / 4; // Measured when two consecutive groups were refused.
    let wanted = 2 * mib;
    assert_eq!(reserve(live, wanted, cap), None);
    // Model a completed retirement, not merely a queued GPU retirement.
    let mut after = live - art_reclaim_needed(live);
    for _ in 0..4 {
        after = reserve(after, wanted, cap).expect("new layer fits after retirement");
    }
    assert_eq!(after, live);
}

pub(crate) fn reserve(used: u64, extra: u64, cap: u64) -> Option<u64> {
    (extra != 0).then(|| used.checked_add(extra).filter(|sum| *sum <= cap)).flatten()
}

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// An outstanding reservation has one owner. Dropping it returns the credit
/// whether creation failed or the last reference to the copy is retired.
pub(crate) struct Reservation<'a> {
    used: &'a AtomicU64,
    extra: u64,
}

impl<'a> Reservation<'a> {
    pub(crate) fn new(used: &'a AtomicU64, extra: u64, cap: u64) -> Option<Self> {
        used.fetch_update(Relaxed, Relaxed, |n| reserve(n, extra, cap)).ok()?;
        Some(Self { used, extra })
    }

    pub(crate) fn bytes(&self) -> u64 { self.extra }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.used.fetch_sub(self.extra, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gate_requires_both_observations_and_yields_to_simulation() {
        assert!(!likely_loading(None, 100, false));
        assert!(!likely_loading(Some(159), 12, false));
        assert!(!likely_loading(Some(160), 11, false));
        assert!(!likely_loading(Some(300), 20, true));
        assert!(likely_loading(Some(160), 12, false));
    }
    #[test]
    fn fallback_is_limited_to_low_nonempty_draws_after_world_without_tick() {
        assert!(!render_only_loading(false, false, 11));
        assert!(!render_only_loading(true, true, 11));
        assert!(!render_only_loading(false, true, 0));
        assert!(!render_only_loading(false, true, 58));
        assert!(render_only_loading(false, true, 22));
    }
    #[test]
    fn reservations_allow_reuse_without_resetting_outstanding_copies() {
        let used = AtomicU64::new(0);
        let first = Reservation::new(&used, 17, 32).unwrap();
        let second = Reservation::new(&used, 15, 32).unwrap();
        assert_eq!(second.bytes(), 15);
        assert!(Reservation::new(&used, 1, 32).is_none());
        drop(first);
        let third = Reservation::new(&used, 17, 32).unwrap();
        assert!(Reservation::new(&used, 1, 32).is_none());
        drop((second, third));
        assert_eq!(used.load(Relaxed), 0);
    }

    #[test]
    fn failed_allocation_returns_pending_credit() {
        let used = AtomicU64::new(0);
        let pending = Reservation::new(&used, 16, 32);
        assert_eq!(used.load(Relaxed), 16);
        drop(pending);
        assert!(Reservation::new(&used, 32, 32).is_some());
        assert_eq!(used.load(Relaxed), 0);
    }

    #[test]
    fn startup_path_ends_at_first_world_and_excludes_busy_frames() {
        assert!(!startup_loading(false, false, 21));
        assert!(!startup_loading(true, true, 21));
        assert!(!startup_loading(true, false, 0));
        assert!(startup_loading(true, false, 21));
        assert!(startup_loading(true, false, 96));
        assert!(!startup_loading(true, false, 97));
    }

    #[test]
    fn cap_stays_strict() {
        assert_eq!(reserve(20, 12, 32), Some(32));
        assert_eq!(reserve(20, 13, 32), None);
        assert_eq!(reserve(0, 0, 32), None);
        assert_eq!(reserve(u64::MAX, 1, u64::MAX), None);
    }
}

/// A known stale binding to a promoted mip-zero texture needs a snapshot.
/// Unknown slots and ordinary textures stay on their normal path.
pub(crate) fn snapshot_promoted_srv(promoted: bool, base: u32, mip: u32, same: Option<bool>) -> bool {
    promoted && base == 0 && mip == 0 && same == Some(false)
}

#[cfg(test)]
#[test]
fn loading_snapshot_requires_an_observed_stale_promoted_top_level() {
    assert!(snapshot_promoted_srv(true, 0, 0, Some(false)));
    assert!(!snapshot_promoted_srv(true, 0, 0, Some(true)));
    assert!(!snapshot_promoted_srv(true, 0, 0, None));
    assert!(!snapshot_promoted_srv(false, 0, 0, Some(false)));
    assert!(!snapshot_promoted_srv(true, 1, 0, Some(false)));
    assert!(!snapshot_promoted_srv(true, 0, 1, Some(false)));
}

/// Formats the loading pass may consider. The extra formats are available
/// only when the caller requires a verified content fingerprint.
pub(crate) fn art_copy_format(format: u32, identified_only: bool) -> bool {
    matches!(format, 97..=99) || (identified_only && matches!(format, 70..=72 | 76..=78))
}

#[cfg(test)]
#[test]
fn verified_art_allows_bc1_and_bc3_but_never_world_only_formats() {
    for format in 0..=132 {
        assert_eq!(art_copy_format(format, false), matches!(format, 97..=99));
        assert_eq!(art_copy_format(format, true), matches!(format, 70..=72 | 76..=78 | 97..=99));
    }
}

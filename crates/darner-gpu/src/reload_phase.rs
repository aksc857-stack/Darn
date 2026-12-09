//! Opt-in loading artwork texture detail for Medium.
//!
//! Set `DARNER_LOADING_ART=1` to enable it. The
//! phase heuristics only nominate frames; both the loading-art pixel shader
//! and the embedded texture fingerprints must match. A game update that
//! changes those inputs leaves unmatched textures at their normal quality. Promotion requires normal VRAM headroom and the live extra bytes
//! are capped at 32 MiB; dropping a promoted copy releases its reservation.
//!
//! Instrumented V9 comparisons observed no persistent return to the old
//! allocation after promotion, although a brief soft image at a fade could
//! still be visible. These observations are not measurements of the release
//! build. Promotion does not change the texture's Medium cut decision:
//! residency and park accounting still see the cut size (under-counting by
//! at most 32 MiB), and a copy they recreate starts cut again.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::Instant;

#[path = "reload_phase_rule.rs"]
mod rule;

static START: OnceLock<Instant> = OnceLock::new();
static LAST_TICK: AtomicU64 = AtomicU64::new(0);
static INSIDE_TICK: AtomicBool = AtomicBool::new(false);
static FEW: AtomicU64 = AtomicU64::new(0);
static LAST_NONEMPTY_DRAWS: AtomicU64 = AtomicU64::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static DRAW_KEPT: AtomicU64 = AtomicU64::new(0);
const TRIAL_CAP: u64 = 32 * 1024 * 1024;

/// Only content-verified loading illustrations may use this path.
#[cfg(windows)]
pub(crate) const fn identified_only() -> bool { true }

#[cfg(windows)]
pub(crate) use rule::art_copy_format;

#[cfg(windows)]
pub(crate) use rule::art_reclaim_needed;

#[cfg(windows)]
pub(crate) fn menu_art_available() -> bool {
    crate::texture::loading_art_index_available()
}

pub(crate) fn enabled() -> bool {
    crate::asked_for!("DARNER_LOADING_ART")
}

fn clock_ms() -> u64 {
    START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

pub fn note_game_tick(inside: bool) {
    if enabled() {
        if inside {
            INSIDE_TICK.store(true, Relaxed);
            ACTIVE.store(false, Relaxed);
        }
        LAST_TICK.store(clock_ms(), Relaxed);
        if !inside {
            INSIDE_TICK.store(false, Relaxed);
        }
    }
}

pub(crate) fn note_present(draws: u64) {
    if !enabled() {
        return;
    }
    let few = if draws < 128 {
        FEW.fetch_add(1, Relaxed).saturating_add(1)
    } else {
        FEW.store(0, Relaxed);
        0
    };
    let last = LAST_TICK.load(Relaxed);
    let elapsed = (last != 0).then(|| clock_ms().saturating_sub(last));
    if draws != 0 {
        LAST_NONEMPTY_DRAWS.store(draws, Relaxed);
    }
    let fallback = rule::render_only_loading(
        last != 0,
        crate::world_since().is_some(),
        LAST_NONEMPTY_DRAWS.load(Relaxed),
    );
    let active = fallback || rule::likely_loading(elapsed, few, INSIDE_TICK.load(Relaxed));
    ACTIVE.store(active, Relaxed);
}

pub(crate) fn last_nonempty_draws() -> u64 {
    LAST_NONEMPTY_DRAWS.load(Relaxed)
}

pub(crate) fn draw_trial_active() -> bool {
    if !enabled() || INSIDE_TICK.load(Relaxed) {
        return false;
    }
    let world_seen = crate::world_since().is_some();
    (world_seen && ACTIVE.load(Relaxed))
        || rule::startup_loading(true, world_seen, last_nonempty_draws())
}

pub(crate) type DrawReservation = rule::Reservation<'static>;

#[cfg(windows)]
pub(crate) fn live_draw_bytes() -> u64 { DRAW_KEPT.load(Relaxed) }

pub(crate) fn reserve_draw(extra: u64) -> Option<DrawReservation> {
    draw_trial_active().then(|| DrawReservation::new(&DRAW_KEPT, extra, TRIAL_CAP)).flatten()
}

#[cfg(windows)]
pub(crate) use rule::snapshot_promoted_srv;

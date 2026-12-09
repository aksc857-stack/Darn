//! The room a small card's planner keeps under the system's budget (`host::small_card_headroom`), as a
//! number that can follow the card's own use.
//!
//! `DARNER_SMALL_CARD_HEADROOM_MB` was one value read at the start (512 MB). With frame generation 3x on an
//! RTX 2070 SUPER 8 GB, the card memory no planner counts (the card ledger's "unaccounted": DXGI's local use
//! less the sum of the kinds the ledger names) settled at 1.16-1.21 GB, so the card sat up to 1.56 GB over
//! its planned budget for a session of 1 h 53 min and Windows moved about 3 GB to shared memory (#899).
//!
//! `DARNER_CARD_HEADROOM_ADAPT=1` (off by default; for cards of every size, whatever the name of the fixed
//! switch) lets the headroom follow that figure, once per card ledger tick (5 s, `cardledger::summary_line`;
//! with `DARNER_CARD_LEDGER=0` there is no tick and the headroom stays at its start value):
//! - start: the player's value, fixed (below); else 512 MB, or 256 MB on a card whose system budget is 7680 MB
//!   or more; with Streamline's DLSS-G `estimatedVRAMUsageInBytes` known, that plus 256 MB if it is more.
//!   The estimate is not asked for yet (`start_from` takes it, `start` passes none): it needs
//!   `DLSSGOptions.flags` `eRequestVRAMEstimate` with sizes and formats, and may be 0 on a card the MFG
//!   unlocker lifts. The headroom grows at once, so a low start finds the real need within a tick or two.
//! - U = DXGI's local use less the sum of the ledger's kinds, not below 0 (it goes negative, down to -582 MB
//!   in a real log); never the use less the plan, which moves with the headroom itself and would feed back;
//! - target = the MEDIAN of U over the last 30 s, plus 128 MB. Not the largest: when the planners free memory,
//!   DXGI's use falls later than the ledger's sum, U spikes for a tick or two, and a largest-of would hold the
//!   spike up (a ratchet). For the same reason a tick at which the sum fell by more than 32 MB since the
//!   previous one is skipped (smaller falls are the ledger's jitter: a fifth of the ticks);
//! - grows to the target at once; shrinks 64 MB a tick, and only once the target has been under the current
//!   value for 60 s;
//! - kept within 512 to 2048 MB (256 to 2048 MB on a card of 7680 MB or more);
//! - frozen for the rest of the run after more than 3 reversals of direction within 10 minutes.
//!
//! The first `DARNER_SMALL_CARD_HEADROOM_MB` is the player's fixed value (also 0): it is never changed, and
//! turns adapting off. On a card of 7680 MB or more the planner takes the headroom off only while adapting is
//! on (without it such a card is planned at the full budget, as before). Events such as a mode or resolution
//! change are not seen here; the 30 s window and the slow shrink absorb what they allocate.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

const MB: u64 = 1 << 20;
/// The headroom without a player's value, adapting off (as before).
const DEFAULT_MB: u64 = 512;
/// Cards whose system budget is at least this are "large" (`host::SMALL_CARD_BUDGET`).
const LARGE_CARD_BUDGET: u64 = 7680 * MB;
const MIN_SMALL: u64 = 512 * MB;
const MIN_LARGE: u64 = 256 * MB;
const MAX: u64 = 2048 * MB;
/// Kept over the largest unaccounted figure.
const MARGIN: u64 = 128 * MB;
/// A fall of the ledger's sum between two ticks by more than this skips the tick.
const SUM_FALL: u64 = 32 * MB;
const ESTIMATE_PLUS: u64 = 256 * MB;
const STEP_DOWN: u64 = 64 * MB;
/// The unaccounted figure is the median of this long.
const WINDOW_MS: u64 = 30_000;
/// The target must be under the headroom this long before it shrinks.
const SHRINK_AFTER_MS: u64 = 60_000;
/// More reversals than this within [`REVERSAL_SPAN_MS`] freeze the headroom.
const MAX_REVERSALS: usize = 3;
const REVERSAL_SPAN_MS: u64 = 600_000;

/// What the controller remembers between ticks.
#[derive(Clone, Debug, Default)]
pub(crate) struct State {
    samples: VecDeque<(u64, u64)>,
    prev_sum: Option<u64>,
    below_since: Option<u64>,
    /// The direction of the last change: 1 up, -1 down, 0 none yet.
    last_dir: i8,
    reversals: VecDeque<u64>,
    pub(crate) frozen: bool,
    /// What the last call did, for the log.
    pub(crate) did: Option<Did>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Did {
    Grow,
    Shrink,
    Freeze,
}

/// One tick: the headroom after a tick at `at_ms` (a clock that only goes up) that saw DXGI's local use `used`
/// and the ledger's sum `sum`, bytes, given the `current` headroom and the floor `min`. Pure.
pub(crate) fn next_headroom(mut state: State, min: u64, current: u64, at_ms: u64, used: u64, sum: u64) -> (u64, State) {
    state.did = None;
    if state.frozen {
        return (current, state);
    }
    // (The planners freed memory: DXGI's use follows later than the sum.)
    let fell = state.prev_sum.is_some_and(|p| sum.saturating_add(SUM_FALL) < p);
    state.prev_sum = Some(sum);
    if fell {
        return (current, state);
    }
    state.samples.push_back((at_ms, used.saturating_sub(sum)));
    while state.samples.front().is_some_and(|&(t, _)| at_ms.saturating_sub(t) > WINDOW_MS) {
        state.samples.pop_front();
    }
    let mut seen: Vec<u64> = state.samples.iter().map(|&(_, u)| u).collect();
    seen.sort_unstable();
    let seen = seen[seen.len() / 2];
    let target = seen.saturating_add(MARGIN).clamp(min, MAX);
    let current = current.clamp(min, MAX);
    let next = if target > current {
        state.below_since = None;
        target
    } else if target < current {
        let since = *state.below_since.get_or_insert(at_ms);
        if at_ms.saturating_sub(since) >= SHRINK_AFTER_MS { target.max(current - STEP_DOWN) } else { current }
    } else {
        state.below_since = None;
        current
    };
    if next != current {
        let dir: i8 = if next > current { 1 } else { -1 };
        if state.last_dir != 0 && dir != state.last_dir {
            state.reversals.push_back(at_ms);
            while state.reversals.front().is_some_and(|&t| at_ms.saturating_sub(t) > REVERSAL_SPAN_MS) {
                state.reversals.pop_front();
            }
        }
        state.last_dir = dir;
        state.did = Some(if dir > 0 { Did::Grow } else { Did::Shrink });
        if state.reversals.len() > MAX_REVERSALS {
            // Too restless: keep the value reached and stop.
            state.frozen = true;
            state.did = Some(Did::Freeze);
        }
    }
    (next, state)
}

/// Where the start value came from, and whether the headroom adapts.
#[derive(Debug, PartialEq, Eq)]
struct Start {
    bytes: u64,
    min: u64,
    adapt: bool,
    source: &'static str,
}

/// The start from the player's `DARNER_SMALL_CARD_HEADROOM_MB` (as text; at most 2048, unreadable counts as not
/// given), whether `DARNER_CARD_HEADROOM_ADAPT` is on, whether the card is large (system budget of 7680 MB or
/// more) and Streamline's estimate in bytes when it is known and not 0. A player's value is fixed.
fn start_from(player_mb: Option<&str>, adapt_on: bool, large: bool, estimate: Option<u64>) -> Start {
    let min = if large { MIN_LARGE } else { MIN_SMALL };
    if let Some(mb) = player_mb.and_then(|v| v.trim().parse::<u64>().ok()) {
        return Start { bytes: mb.min(2048) * MB, min, adapt: false, source: "DARNER_SMALL_CARD_HEADROOM_MB (fixed)" };
    }
    if adapt_on {
        return match estimate.filter(|&e| e > 0) {
            Some(e) => Start { bytes: e.saturating_add(ESTIMATE_PLUS).clamp(min, MAX), min, adapt: true, source: "the Streamline estimate plus 256 MB" },
            None => Start { bytes: min, min, adapt: true, source: "the floor, no estimate" },
        };
    }
    Start { bytes: DEFAULT_MB * MB, min, adapt: false, source: "default" }
}

static START: OnceLock<Start> = OnceLock::new();
static CURRENT: AtomicU64 = AtomicU64::new(0);
static STATE: Mutex<Option<State>> = Mutex::new(None);

/// The start, made at the first call that knows the system's budget (`system`, bytes; not 0).
fn start(system: u64) -> &'static Start {
    START.get_or_init(|| {
        let adapt_on = {
            #[cfg(windows)]
            {
                crate::asked_for!("DARNER_CARD_HEADROOM_ADAPT")
            }
            #[cfg(not(windows))]
            {
                false
            }
        };
        let s = start_from(std::env::var("DARNER_SMALL_CARD_HEADROOM_MB").ok().as_deref(), adapt_on, system >= LARGE_CARD_BUDGET, None);
        CURRENT.store(s.bytes, Ordering::Relaxed);
        tracing::info!(headroom_mb = s.bytes >> 20, system_mb = system >> 20, adapt = s.adapt, source = s.source, "small-card headroom: start value");
        s
    })
}

/// The headroom now, in bytes, for a card whose system budget is `system` bytes (the start is made by the first
/// call with a budget; 0 before that gives the default without making it).
pub(crate) fn current(system: u64) -> u64 {
    if system == 0 && START.get().is_none() {
        return DEFAULT_MB * MB;
    }
    start(system);
    CURRENT.load(Ordering::Relaxed)
}

/// Whether the headroom adapts (so a large card is planned under it too); false before the start is made.
pub(crate) fn adapting() -> bool {
    START.get().is_some_and(|s| s.adapt)
}

/// One card ledger tick: DXGI's local use, the sum of the ledger's kinds and the planned budget, in bytes.
/// Does nothing unless the headroom adapts.
pub(crate) fn observe(used: u64, sum: u64, budget: u64) {
    let Some(start) = START.get().filter(|s| s.adapt) else { return };
    static CLOCK: OnceLock<std::time::Instant> = OnceLock::new();
    let at_ms = CLOCK.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64;
    let unaccounted = used.saturating_sub(sum);
    let Ok(mut guard) = STATE.lock() else { return };
    let old = CURRENT.load(Ordering::Relaxed);
    let (new, state) = next_headroom(guard.take().unwrap_or_default(), start.min, old, at_ms, used, sum);
    let did = state.did;
    *guard = Some(state);
    if new != old {
        CURRENT.store(new, Ordering::Relaxed);
    }
    if let Some(did) = did {
        tracing::info!(
            ?did,
            unaccounted_mb = unaccounted >> 20,
            sum_mb = sum >> 20,
            used_mb = used >> 20,
            budget_mb = budget >> 20,
            old_mb = old >> 20,
            new_mb = new >> 20,
            "small-card headroom (DARNER_CARD_HEADROOM_ADAPT)"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = 1000;

    /// Runs `series` of (seconds, used MB, sum MB) from `h` MB; returns the headroom in MB after each tick.
    fn run(h: u64, series: &[(u64, u64, u64)]) -> (Vec<u64>, State) {
        let (mut cur, mut st, mut out) = (h * MB, State::default(), vec![]);
        for &(s, used, sum) in series {
            let (n, ns) = next_headroom(st, MIN_SMALL, cur, s * S, used * MB, sum * MB);
            cur = n;
            st = ns;
            out.push(cur >> 20);
        }
        (out, st)
    }

    /// (seconds, unaccounted MB) as ticks over a steady sum of 5,000 MB.
    fn by_u(series: &[(u64, u64)]) -> Vec<(u64, u64, u64)> {
        series.iter().map(|&(s, u)| (s, 5000 + u, 5000)).collect()
    }

    #[test]
    fn grows_to_the_target_at_once() {
        let (out, _) = run(512, &by_u(&[(0, 400), (5, 1500), (10, 1500), (15, 1500)]));
        // The median of the window is what it follows: 400, then 400 and 1500 (the upper one), ...
        assert_eq!(out, [528, 1628, 1628, 1628]);
    }

    #[test]
    fn one_spike_does_not_hold_the_headroom_up() {
        // A spike of one tick among 300 MB: the median ignores it.
        let mut series: Vec<(u64, u64)> = (0..10).map(|i| (i * 5, 300)).collect();
        series[5].1 = 1800;
        let (out, _) = run(512, &by_u(&series));
        assert_eq!(*out.iter().max().unwrap(), 512, "{out:?}");
    }

    #[test]
    fn a_drop_in_the_ledgers_sum_skips_the_tick() {
        // The planners free 800 MB; DXGI's use is read before it follows: unaccounted jumps by 800.
        let series = [(0, 5300, 5000), (5, 5300, 5000), (10, 5300, 5000), (15, 5300, 4200), (20, 5100, 4200)];
        let (out, st) = run(512, &series);
        assert!(out.iter().all(|&h| h == 512), "{out:?}");
        // the skipped tick left no sample behind
        assert_eq!(st.samples.len(), 4);
        // a smaller fall (the ledger's jitter) is still a sample
        let (_, st) = run(512, &[(0, 5300, 5000), (5, 5300, 4990)]);
        assert_eq!(st.samples.len(), 2);
    }

    #[test]
    fn a_negative_unaccounted_counts_as_zero() {
        let (out, _) = run(1000, &[(0, 700, 1282), (5, 700, 1282)]);
        assert_eq!(out, [1000, 1000]);
        let (n, st) = next_headroom(State::default(), MIN_SMALL, 1000 * MB, 0, 700 * MB, 1282 * MB);
        assert_eq!(n, 1000 * MB);
        assert_eq!(st.samples.back(), Some(&(0, 0)));
    }

    #[test]
    fn shrinks_only_after_a_minute_and_by_one_step_a_tick() {
        let series: Vec<_> = (0..=20).map(|i| (i * 5, 300)).collect();
        let (out, _) = run(1280, &by_u(&series));
        assert!(out[..12].iter().all(|&h| h == 1280), "{out:?}");
        assert_eq!(out[12], 1216);
        assert_eq!(out[13], 1152);
    }

    #[test]
    fn stays_within_512_and_2048() {
        let series: Vec<_> = (0..=10).map(|i| (i * 5, 5000)).collect();
        let (out, _) = run(1280, &by_u(&series));
        assert_eq!(*out.last().unwrap(), 2048);
        let series: Vec<_> = (0..=200).map(|i| (i * 5, 0)).collect();
        let (out, _) = run(1280, &by_u(&series));
        assert_eq!(*out.last().unwrap(), 512);
        assert!(out.iter().all(|&h| (512..=2048).contains(&h)));
    }

    #[test]
    fn freezes_after_too_many_reversals() {
        // A long run of big figures, then silence long enough to shrink several steps, repeatedly.
        let mut series = vec![];
        let mut t = 0;
        for _ in 0..6 {
            for k in 0..8 {
                series.push((t + k * 5, 2000));
            }
            for k in 8..40 {
                series.push((t + k * 5, 0));
            }
            t += 40 * 5;
        }
        let (out, st) = run(1280, &by_u(&series));
        assert!(st.frozen, "{out:?}");
        // Frozen: later samples change nothing.
        let (n, _) = next_headroom(st, MIN_SMALL, 1500 * MB, 10_000 * S, 7000 * MB, 5000 * MB);
        assert_eq!(n, 1500 * MB);
    }

    #[test]
    fn the_start_values() {
        let fixed = start_from(Some("768"), true, false, Some(900 * MB));
        assert_eq!((fixed.bytes, fixed.adapt), (768 * MB, false));
        assert_eq!(start_from(Some("0"), true, false, None).bytes, 0);
        assert_eq!(start_from(Some("9999"), false, false, None).bytes, 2048 * MB);
        let off = start_from(None, false, false, Some(900 * MB));
        assert_eq!((off.bytes, off.adapt), (512 * MB, false));
        assert_eq!(start_from(Some("x"), false, false, None).bytes, 512 * MB);
        // adapting on: the floor without an estimate (also when it is 0), the estimate plus 256 MB above it
        let on = start_from(None, true, false, None);
        assert_eq!((on.bytes, on.adapt, on.min), (512 * MB, true, 512 * MB));
        assert_eq!(start_from(None, true, false, Some(0)).bytes, 512 * MB);
        assert_eq!(start_from(None, true, false, Some(489 * MB)).bytes, 745 * MB);
        assert_eq!(start_from(None, true, false, Some(100 * MB)).bytes, 512 * MB);
        assert_eq!(start_from(None, true, false, Some(5000 * MB)).bytes, 2048 * MB);
    }

    #[test]
    fn a_large_card_starts_at_256_and_may_shrink_to_it() {
        let on = start_from(None, true, true, None);
        assert_eq!((on.bytes, on.adapt, on.min), (256 * MB, true, 256 * MB));
        assert_eq!(start_from(None, true, true, Some(300 * MB)).bytes, 556 * MB);
        // adapting off: the default value as before (the host's planner then leaves the card alone)
        let off = start_from(None, false, true, None);
        assert_eq!((off.bytes, off.adapt), (512 * MB, false));
        // the player's value stays fixed on a large card too
        let fixed = start_from(Some("300"), true, true, None);
        assert_eq!((fixed.bytes, fixed.adapt), (300 * MB, false));
        // 100 MB unaccounted: target 256 (the floor), reached by 64 MB steps after a minute
        let (mut cur, mut st) = (512 * MB, State::default());
        for i in 0..40 {
            let (n, ns) = next_headroom(st, MIN_LARGE, cur, i * 5 * S, 5100 * MB, 5000 * MB);
            cur = n;
            st = ns;
        }
        assert_eq!(cur, 256 * MB);
    }

    /// (seconds since the start, DXGI local used MB, the ledger's sum MB) of a real session of 1 h 53 min (RTX 2070
    /// SUPER 8 GB, frame generation 3x, #899), every ninth ledger line and both lines of the one fall of the sum by
    /// more than 100 MB. Unaccounted climbs from 132 to 1,208 MB. The three lines with a used below the sum are not
    /// of that log (it has none; a longer one had them down to -582 MB): added to see the clamp.
    const REAL: &[(u64, u64, u64)] = &[
    (0, 879, 747), (46, 1489, 1357), (101, 6054, 5160), (148, 6141, 5209), (195, 6158, 5226), (242, 6156, 5231),
    (288, 6167, 5244), (335, 6169, 5255), (382, 6172, 5266), (434, 6239, 5298), (481, 6388, 5438), (528, 6511, 5543),
    (576, 6677, 5699), (623, 6697, 5716), (673, 6703, 5721), (720, 6708, 5725), (766, 6724, 5740), (813, 6725, 5740),
    (861, 6702, 5704), (909, 6704, 5706), (956, 6715, 5704), (1004, 6717, 5706), (1051, 6719, 5708), (1100, 6748, 5734),
    (1146, 6772, 5756), (1193, 6775, 5745), (1240, 6778, 5748), (1287, 6774, 5744), (1336, 6804, 5774), (1383, 6821, 5775),
    (1429, 6824, 5778), (1477, 6834, 5788), (1524, 6832, 5786), (1570, 6837, 5791), (1617, 6882, 5830), (1665, 6896, 5842),
    (1712, 6906, 5850), (1759, 6941, 5869), (1806, 6963, 5868), (1852, 6959, 5864), (1899, 6976, 5880), (1945, 6976, 5881),
    (1992, 7235, 6140), (2042, 7308, 6195), (2088, 7310, 6197), (2135, 7308, 6194), (2181, 7309, 6195), (2235, 7309, 6196),
    (2281, 7312, 6198), (2328, 7335, 6222), (2344, 7316, 6203), (2349, 7187, 6074), (2375, 7380, 6266), (2420, 7385, 6267),
    (2467, 7377, 6258), (2514, 7392, 6273), (2562, 7414, 6276), (2609, 7410, 6272), (2654, 7410, 6271), (2701, 7412, 6273),
    (2748, 7414, 6274), (2795, 7421, 6281), (2842, 7405, 6264), (2891, 7413, 6273), (2938, 7434, 6275), (2985, 7370, 6210),
    (3031, 7371, 6212), (3077, 7347, 6188), (3122, 7346, 6186), (3167, 7346, 6187), (3212, 7347, 6187), (3258, 7347, 6188),
    (3303, 7347, 6188), (3348, 7367, 6207), (3395, 7375, 6215), (3441, 7365, 6205), (3486, 7342, 6182), (3532, 7341, 6181),
    (3586, 7365, 6205), (3632, 7367, 6207), (3679, 7366, 6207), (3726, 7365, 6205), (3771, 7342, 6182), (3816, 7342, 6182),
    (3862, 7342, 6182), (3907, 7342, 6182), (3952, 7342, 6182), (3998, 7342, 6182), (4043, 7343, 6183), (4088, 7342, 6182),
    (4135, 7342, 6182), (4180, 7342, 6182), (4226, 7343, 6182), (4271, 7342, 6181), (4317, 7342, 6182), (4362, 7342, 6182),
    (4409, 7367, 6204), (4459, 7391, 6226), (4505, 7386, 6202), (4551, 7386, 6202), (4596, 7386, 6202), (4643, 7415, 6230),
    (4691, 7412, 6228), (4738, 7414, 6229), (4785, 7417, 6232), (4832, 7417, 6232), (4891, 7392, 6207), (4937, 7394, 6208),
    (4990, 7415, 6228), (5037, 7435, 6228), (5083, 7436, 6229), (5129, 7414, 6207), (5174, 7414, 6207), (5220, 7416, 6209),
    (5265, 7413, 6206), (5310, 7414, 6207), (5355, 7418, 6211), (5401, 7416, 6209), (5446, 7416, 6209), (5491, 7433, 6226),
    (5536, 7414, 6207), (5582, 7414, 6207), (5627, 7414, 6207), (5672, 7414, 6207), (5717, 7414, 6207), (5763, 7417, 6209),
    (5808, 7414, 6207), (5853, 7413, 6206), (5898, 7414, 6207), (5944, 7414, 6207), (5989, 7432, 6225), (6034, 7413, 6206),
    (6079, 7413, 6206), (6125, 7413, 6206), (6170, 7437, 6230), (6217, 7441, 6234), (6263, 7425, 6219), (6308, 7419, 6212),
    (6353, 7420, 6213), (6399, 7422, 6215), (6444, 7419, 6212), (6489, 7420, 6213), (6534, 7422, 6215), (6580, 7419, 6212),
    (6625, 7419, 6212), (6670, 7420, 6213), (6715, 7420, 6213), (6761, 7438, 6231),
    ];

    #[test]
    fn replay_of_the_real_series_ends_over_its_1208_mb_and_never_ratchets() {
        let mut series: Vec<(u64, u64, u64)> = REAL.to_vec();
        for at in [900u64, 2900, 5200] {
            let i = series.iter().position(|p| p.0 >= at).unwrap();
            let (t, _, sum) = series[i];
            // (582 MB under the sum, the lowest of that log)
            series.insert(i, (t - 1, sum - 582, sum));
        }
        series.sort_by_key(|p| p.0);
        let (out, st) = run(512, &series);
        assert!(!st.frozen, "{out:?}");
        assert!(out.iter().all(|&h| (512..2048).contains(&h)), "{out:?}");
        let last = *out.last().unwrap();
        assert!((1300..=1400).contains(&last), "{last}");
        // The headroom is never more than the median-based need plus a step above the largest figure.
        assert!(*out.iter().max().unwrap() <= 1208 + 128 + 64, "{out:?}");
        // The one fall of the sum (the planners freed memory): the headroom did not move for it.
        let at = series.iter().position(|p| p.0 == 2349).unwrap();
        assert_eq!(out[at], out[at - 1], "{out:?}");
    }
}

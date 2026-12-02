//! Optional breakdown of every pending-refresh flush, including the common
//! small flushes left after no-op filtering. The older AMONG report covers
//! only the remaining large flushes and was absent in the 12/36 ms comparison
//! on RTX 4080 (2026-12-02). This observes the existing work without changing it.
//!
//! Update totals are elapsed durations, not CPU utilisation: an update can
//! itself wait or fan out. Parallel wall time minus caller update time also
//! includes dispatch/sort overhead; it must not be presented as pure waiting.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

static PHASES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static COUNTS: [AtomicU64; 7] = [const { AtomicU64::new(0) }; 7];

fn on() -> bool { crate::asked_for!("DARNER_REFRESH_PROFILE") }

pub(super) struct Profile {
    lap: Option<Instant>,
    owner: Option<std::thread::ThreadId>,
    ranges: usize,
    phases: [u64; 4],
    unmeasured: usize,
    work: AtomicU64,
    caller: AtomicU64,
    longest: AtomicU64,
    calls: AtomicU64,
}

impl Profile {
    pub(super) fn new(ranges: usize) -> Self {
        let enabled = on();
        Self { lap: enabled.then(Instant::now), owner: enabled.then(|| std::thread::current().id()),
            ranges, phases: [0; 4], unmeasured: 0,
            work: AtomicU64::new(0), caller: AtomicU64::new(0), longest: AtomicU64::new(0), calls: AtomicU64::new(0) }
    }

    pub(super) fn mark(&mut self, phase: usize) {
        if let Some(lap) = &mut self.lap {
            let now = Instant::now();
            self.phases[phase] += now.duration_since(*lap).as_nanos() as u64;
            *lap = now;
        }
    }

    pub(super) fn unmeasured(&mut self, count: usize) { self.unmeasured += count; }

    pub(super) fn update(&self, run: impl FnOnce()) {
        if self.lap.is_none() { return run(); }
        let start = Instant::now();
        run();
        let ns = start.elapsed().as_nanos() as u64;
        self.work.fetch_add(ns, Relaxed);
        self.calls.fetch_add(1, Relaxed);
        self.longest.fetch_max(ns, Relaxed);
        if self.owner == Some(std::thread::current().id()) { self.caller.fetch_add(ns, Relaxed); }
    }
}

impl Drop for Profile {
    fn drop(&mut self) {
        if self.lap.is_none() { return; }
        self.mark(3);
        for (out, ns) in PHASES.iter().zip(self.phases) { out.fetch_add(ns, Relaxed); }
        COUNTS[0].fetch_add(1, Relaxed);
        COUNTS[1].fetch_add(self.ranges as u64, Relaxed);
        COUNTS[2].fetch_add(self.work.load(Relaxed), Relaxed);
        COUNTS[3].fetch_add(self.caller.load(Relaxed), Relaxed);
        COUNTS[4].fetch_max(self.longest.load(Relaxed), Relaxed);
        COUNTS[5].fetch_add(self.calls.load(Relaxed), Relaxed);
        COUNTS[6].fetch_add(self.unmeasured as u64, Relaxed);
    }
}

pub(super) fn log(frames: f64) {
    if !on() { return; }
    let frames = frames.max(1.0);
    let p: [f64; 4] = std::array::from_fn(|i| PHASES[i].swap(0, Relaxed) as f64 / 1e6 / frames);
    let c: [u64; 7] = std::array::from_fn(|i| COUNTS[i].swap(0, Relaxed));
    tracing::info!(
        "all refresh flushes per frame (DARNER_REFRESH_PROFILE): {:.1} flushes {:.0} input ranges; \
         {:.3} ms no-op filtering, {:.3} sift/watch preparation, {:.3} update/dispatch wall, {:.3} cleanup; \
         {:.0} timed updates, elapsed sum {:.3} ms (caller {:.3} ms), longest single update {:.3} ms in report; \
         {:.0} legacy updates measured only in wall time",
        c[0] as f64 / frames, c[1] as f64 / frames, p[0], p[1], p[2], p[3],
        c[5] as f64 / frames, c[2] as f64 / 1e6 / frames, c[3] as f64 / 1e6 / frames, c[4] as f64 / 1e6, c[6] as f64 / frames,
    );
}

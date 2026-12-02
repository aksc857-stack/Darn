//! Optional breakdown of pending flushes and submission-front refreshes.
//! The older AMONG report covers only large pending flushes and was absent
//! in the 12/36 ms comparison on RTX 4080 (2026-12-02). Run186 showed pending
//! flushes accounted for less than 0.1 ms, so the front path is separate here.
//! Front updates include texture refreshes as well as buffers. The additional
//! ahead-of-write refresh path remains outside these two reports.
//!
//! Update totals are elapsed durations, not CPU utilisation: an update can
//! itself wait or fan out. Parallel wall time minus caller update time also
//! includes dispatch/sort overhead; it must not be presented as pure waiting.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

struct Stats { phases: [AtomicU64; 4], counts: [AtomicU64; 8] }
static STATS: [Stats; 2] = [const { Stats {
    phases: [const { AtomicU64::new(0) }; 4], counts: [const { AtomicU64::new(0) }; 8],
} }; 2];

#[derive(Clone, Copy)]
pub(super) enum Kind { Pending, Front }

fn on() -> bool { crate::asked_for!("DARNER_REFRESH_PROFILE") }

pub(super) struct Profile {
    kind: Kind,
    lap: Option<Instant>,
    owner: Option<std::thread::ThreadId>,
    ranges: usize,
    textures: usize,
    phases: [u64; 4],
    unmeasured: usize,
    work: AtomicU64,
    caller: AtomicU64,
    longest: AtomicU64,
    calls: AtomicU64,
}

impl Profile {
    pub(super) fn new(kind: Kind, ranges: usize, textures: usize) -> Self {
        let enabled = on();
        Self { kind, lap: enabled.then(Instant::now), owner: enabled.then(|| std::thread::current().id()),
            ranges, textures, phases: [0; 4], unmeasured: 0,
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
        let stats = &STATS[self.kind as usize];
        for (out, ns) in stats.phases.iter().zip(self.phases) { out.fetch_add(ns, Relaxed); }
        stats.counts[0].fetch_add(1, Relaxed);
        stats.counts[1].fetch_add(self.ranges as u64, Relaxed);
        stats.counts[2].fetch_add(self.work.load(Relaxed), Relaxed);
        stats.counts[3].fetch_add(self.caller.load(Relaxed), Relaxed);
        stats.counts[4].fetch_max(self.longest.load(Relaxed), Relaxed);
        stats.counts[5].fetch_add(self.calls.load(Relaxed), Relaxed);
        stats.counts[6].fetch_add(self.unmeasured as u64, Relaxed);
        stats.counts[7].fetch_add(self.textures as u64, Relaxed);
    }
}

pub(super) fn log(frames: f64) {
    if !on() { return; }
    let frames = frames.max(1.0);
    for (stats, path) in STATS.iter().zip(["pending", "front"]) {
        let p: [f64; 4] = std::array::from_fn(|i| stats.phases[i].swap(0, Relaxed) as f64 / 1e6 / frames);
        let c: [u64; 8] = std::array::from_fn(|i| stats.counts[i].swap(0, Relaxed));
        tracing::info!(
        "{path} refresh batches per frame (DARNER_REFRESH_PROFILE): {:.1} batches {:.0} input ranges {:.0} textures; \
         {:.3} ms no-op filtering, {:.3} sift/watch preparation, {:.3} update/dispatch wall, {:.3} cleanup; \
         {:.0} timed updates, elapsed sum {:.3} ms (caller {:.3} ms), longest single update {:.3} ms in report; \
         {:.0} legacy updates measured only in wall time",
        c[0] as f64 / frames, c[1] as f64 / frames, c[7] as f64 / frames, p[0], p[1], p[2], p[3],
        c[5] as f64 / frames, c[2] as f64 / 1e6 / frames, c[3] as f64 / 1e6 / frames, c[4] as f64 / 1e6, c[6] as f64 / frames,
        );
    }
}

//! Bounded slow-update samples. Only updates of at least 0.25 ms enter the
//! collector; eight per refresh path survive each report. Short updates take
//! no collector lock and construct no resource metadata. Durations include any
//! nested work or waits; requested bytes are not bytes actually copied.

use crate::shadow::RefreshInfo;

pub(super) const MIN_NS: u64 = 250_000;
const LIMIT: usize = 8;

#[derive(Clone, Copy, Debug)]
pub(super) enum Detail {
    Buffer { info: RefreshInfo, address: usize, requested_bytes: usize },
    Texture { requested_bytes: usize },
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Sample {
    pub(super) ns: u64,
    pub(super) frame: u64,
    pub(super) caller: bool,
    pub(super) detail: Detail,
}

pub(super) struct Collector { samples: [Option<Sample>; LIMIT] }

impl Collector {
    pub(super) const fn new() -> Self { Self { samples: [None; LIMIT] } }

    pub(super) fn record(&mut self, sample: Sample) {
        if sample.ns < MIN_NS { return; }
        let slot = self.samples.iter().position(Option::is_none).unwrap_or_else(|| {
            (0..LIMIT).min_by_key(|&i| self.samples[i].map_or(0, |s| s.ns)).unwrap_or(0)
        });
        if self.samples[slot].is_none_or(|old| sample.ns > old.ns) {
            self.samples[slot] = Some(sample);
        }
    }

    pub(super) fn take(&mut self) -> Vec<Sample> {
        let mut result: Vec<_> = self.samples.iter_mut().filter_map(Option::take).collect();
        result.sort_unstable_by_key(|s| std::cmp::Reverse(s.ns));
        result
    }
}

pub(super) fn log(path: &str, sample: Sample) {
    let elapsed_ms = sample.ns as f64 / 1e6;
    let frame = sample.frame;
    let caller = sample.caller;
    match sample.detail {
        Detail::Buffer { info: i, address, requested_bytes } => tracing::info!(
            path, frame, elapsed_ms, caller, kind = "buffer", shadow_id = i.id,
            title_start = format_args!("{:#x}", i.start), title_bytes = i.bytes,
            requested_start = format_args!("{address:#x}"), requested_bytes,
            window = i.window, cpu = i.cpu, gpu = i.gpu, fallback_bytes = i.fallback_bytes,
            source_wc = i.source_wc, watched = i.watched, pending = i.pending,
            written = i.written, mirror_off = i.mirror_off,
            "slow refresh update (DARNER_REFRESH_PROFILE; elapsed includes waits/nesting; range is requested, not copied bytes)"),
        Detail::Texture { requested_bytes } => tracing::info!(path, frame, elapsed_ms, caller,
            kind = "texture", requested_bytes,
            "slow refresh update (DARNER_REFRESH_PROFILE; elapsed includes waits/nesting; range is requested, not copied bytes)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(ns: u64) -> Sample {
        Sample { ns, frame: 0, caller: false, detail: Detail::Texture { requested_bytes: 64 } }
    }

    #[test]
    fn reports_only_bounded_slowest_samples_and_resets_between_reports() {
        let mut c = Collector::new();
        for n in 0..32 { c.record(sample(MIN_NS + n * 1000)); }
        c.record(sample(MIN_NS - 1));
        assert_eq!(c.take().iter().map(|s| s.ns).collect::<Vec<_>>(),
            (24..32).rev().map(|n| MIN_NS + n * 1000).collect::<Vec<_>>());
        assert!(c.take().is_empty());
        c.record(sample(MIN_NS));
        assert_eq!(c.take().len(), 1, "old report thresholds must not suppress a new sample");
    }

    #[test]
    fn concurrent_updates_keep_the_largest_samples_without_unbounded_storage() {
        let c = std::sync::Mutex::new(Collector::new());
        std::thread::scope(|scope| {
            for worker in 0..4 {
                let c = &c;
                scope.spawn(move || {
                    for n in 0..32 {
                        c.lock().unwrap().record(sample(MIN_NS + (worker * 32 + n) * 1000));
                    }
                });
            }
        });
        let result = c.lock().unwrap().take();
        assert_eq!(result.iter().map(|s| s.ns).collect::<Vec<_>>(),
            (120..128).rev().map(|n| MIN_NS + n * 1000).collect::<Vec<_>>());
    }
}

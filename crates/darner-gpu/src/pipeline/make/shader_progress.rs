//! The shader progress popup (`DARNER_SHADER_PROGRESS`, on unless `0`): while
//! the title stands on its loading screen waiting for its pipelines
//! ([`super::wait_until_all_made`]) the screen is black, and with nothing
//! on it a first run looked hung for minutes. The popup sits at the top
//! centre drawn as the F10 menu is ([`crate::overlay::dprogress`]): a
//! section name with the percentage, a bar for the batch made so far, the
//! count and the rate with the time left, and a thin bar splitting the
//! batch into pipelines loaded from the cache and compiled ones. It stays
//! undrawn while the menu is open.
//!
//! It is on at the user's request (the plan: keep it on; the switch stays
//! for a capture that must be clean). `DARNER_PORTED_HOLD=1` keeps its own
//! panel ([`super::progress_panel`]).

use crate::overlay::dprogress::{self, View};
use std::sync::OnceLock;

/// A batch smaller than this after the title's phases are built is not
/// shown: a handful made in play would flash the popup.
pub(super) const SHOWN_FROM: u64 = 10;

/// Whether the popup is wanted: `DARNER_SHADER_PROGRESS`, on unless `0`
/// (or `off`, `false`, `no`).
pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| parse(std::env::var("DARNER_SHADER_PROGRESS").ok().as_deref()))
}

/// The value of `DARNER_SHADER_PROGRESS`: off only for `0`, `off`, `false`
/// and `no`.
fn parse(value: Option<&str>) -> bool {
    !value.is_some_and(|v| {
        let v = v.trim();
        ["0", "off", "false", "no"].iter().any(|off| v.eq_ignore_ascii_case(off))
    })
}

/// Whether the popup shows for a batch of `of` pipelines: always while the
/// title stands in its wait for them, later only for a batch of
/// [`SHOWN_FROM`] or more.
pub(super) fn wanted(at_phases: bool, of: u64) -> bool {
    at_phases || of >= SHOWN_FROM
}

/// What the popup shows, as the progress thread sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Stats {
    pub made: u64,
    pub of: u64,
    /// Of the batch, pipelines whose blob was loaded from the cache.
    pub cached: u64,
    /// Of the batch, pipelines created without a blob.
    pub compiled: u64,
    /// Pipelines made per second, in tenths (0: not known yet).
    pub rate_tenths: u32,
}

/// The rate of pipelines made, smoothed over samples two seconds apart.
#[derive(Debug, Default)]
pub(super) struct Rate {
    anchor: Option<(f64, u64)>,
    per_second: f64,
}

impl Rate {
    /// Takes `made` at `at` seconds and returns the rate in tenths per
    /// second (0 while none is known).
    pub(super) fn update(&mut self, at: f64, made: u64) -> u32 {
        match self.anchor {
            None => self.anchor = Some((at, made)),
            Some((from, was)) if at - from >= 2.0 => {
                let now = made.saturating_sub(was) as f64 / (at - from);
                self.per_second = if self.per_second == 0.0 { now } else { 0.7 * self.per_second + 0.3 * now };
                self.anchor = Some((at, made));
            }
            Some(_) => {}
        }
        (self.per_second * 10.0).round() as u32
    }
}

/// The time left as `m:ss` (or `h:mm:ss`), `None` while the rate is not
/// known.
pub(super) fn time_left(of: u64, made: u64, rate_tenths: u32) -> Option<String> {
    if rate_tenths == 0 {
        return None;
    }
    let secs = (of.saturating_sub(made) as f64 * 10.0 / f64::from(rate_tenths)).ceil() as u64;
    Some(if secs >= 3600 {
        format!("{}:{:02}:{:02}", secs / 3600, secs / 60 % 60, secs % 60)
    } else {
        format!("{}:{:02}", secs / 60, secs % 60)
    })
}

/// `part` of `whole` in 65,535ths (a bar's scale), all of it for an empty `whole`.
fn fraction(part: u64, whole: u64) -> u16 {
    if whole == 0 {
        return u16::MAX;
    }
    (u128::from(part.min(whole)) * u128::from(u16::MAX) / u128::from(whole)) as u16
}

/// The rate as the popup says it: whole pipelines a second from 10 up, else with a tenth.
fn per_second(rate_tenths: u32) -> String {
    if rate_tenths >= 100 { ((rate_tenths + 5) / 10).to_string() } else { format!("{}.{}", rate_tenths / 10, rate_tenths % 10) }
}

/// What the popup shows for `s`: a section name with the percentage, the batch bar, the count
/// and the rate with the time left (or that it is being estimated), and the second bar.
pub(super) fn view(s: Stats) -> View {
    use darner_core::i18n;
    let group = |n: u64| dprogress::grouped(n);
    let rate = match time_left(s.of, s.made, s.rate_tenths) {
        Some(left) => i18n::format("overlay.shaders_rate", &[&per_second(s.rate_tenths), &left]),
        None => i18n::text("overlay.shaders_estimating").into(),
    };
    let cached = fraction(s.cached, s.of);
    View {
        header: i18n::text("overlay.shaders_title").into(),
        percent: (s.made.min(s.of) * 100).checked_div(s.of).unwrap_or(100) as u32,
        count: format!("{} / {}", group(s.made), group(s.of)),
        rate,
        batch: fraction(s.made, s.of),
        cached,
        compiled: fraction(s.compiled, s.of).min(u16::MAX - cached),
        cached_label: i18n::format("overlay.shaders_cached", &[&group(s.cached)]),
        compiled_label: i18n::format("overlay.shaders_compiled", &[&group(s.compiled)]),
    }
}

/// The popup's painter for `s`, for [`crate::overlay::show_painted_at_top`].
pub(super) fn painter(s: Stats) -> crate::overlay::Painter {
    let view = view(s);
    std::sync::Arc::new(move |width, height| dprogress::paint(&view, width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_is_on_unless_off() {
        assert!(parse(None));
        assert!(parse(Some("1")));
        assert!(parse(Some("")));
        for off in ["0", " 0 ", "off", "False", "no"] {
            assert!(!parse(Some(off)), "{off:?}");
        }
    }

    #[test]
    fn shows_at_the_phases_wait_and_later_only_for_a_real_batch() {
        assert!(wanted(true, 0));
        assert!(wanted(true, 3));
        assert!(!wanted(false, SHOWN_FROM - 1));
        assert!(wanted(false, SHOWN_FROM));
    }

    #[test]
    fn rate_waits_for_two_seconds_then_smooths() {
        let mut r = Rate::default();
        assert_eq!(r.update(0.0, 0), 0);
        assert_eq!(r.update(1.0, 50), 0);
        assert_eq!(r.update(2.0, 100), 500);
        // 100 more in 2 s is 50/s again; the smoothed value stays.
        assert_eq!(r.update(4.0, 200), 500);
        // A slower sample pulls it down: 0.7 * 50 + 0.3 * 10 = 38.
        assert_eq!(r.update(6.0, 220), 380);
    }

    #[test]
    fn time_left_is_minutes_and_seconds() {
        assert_eq!(time_left(100, 0, 0), None);
        assert_eq!(time_left(1100, 100, 100), Some("1:40".into()));
        assert_eq!(time_left(100, 100, 100), Some("0:00".into()));
        assert_eq!(time_left(40_000, 0, 100), Some("1:06:40".into()));
    }

    fn stats(made: u64, of: u64, cached: u64, compiled: u64) -> Stats {
        Stats { made, of, cached, compiled, rate_tenths: 0 }
    }

    #[test]
    fn the_view_has_percent_grouped_count_bars_and_rate() {
        let v = view(Stats { rate_tenths: 250, ..stats(50, 200, 30, 20) });
        assert_eq!(v.percent, 25);
        assert_eq!(v.count, "50 / 200");
        assert_eq!(v.batch, 16383);
        assert_eq!((v.cached, v.compiled), (9830, 6553));
        assert!(v.rate.contains("25") && v.rate.contains("0:06"), "{}", v.rate);
        assert!(v.cached_label.contains("30") && v.compiled_label.contains("20"));
        let big = view(stats(11_500, 23_000, 11_000, 500));
        assert_eq!(big.count, "11,500 / 23,000");
        assert_eq!(big.percent, 50);
    }

    #[test]
    fn the_rate_is_whole_from_ten_a_second() {
        assert_eq!(per_second(1800), "180");
        assert_eq!(per_second(100), "10");
        assert_eq!(per_second(99), "9.9");
        assert_eq!(per_second(5), "0.5");
    }

    #[test]
    fn no_rate_yet_says_estimating_and_0_of_0_is_full() {
        let v = view(stats(0, 0, 0, 0));
        assert_eq!(v.rate, darner_core::i18n::text("overlay.shaders_estimating"));
        assert_eq!(v.count, "0 / 0");
        assert_eq!((v.batch, v.percent), (u16::MAX, 100));
    }

    #[test]
    fn bars_never_overrun() {
        // More loaded and compiled than the batch holds (counted from elsewhere).
        let v = view(stats(10, 10, 10, 10));
        assert!(u32::from(v.cached) + u32::from(v.compiled) <= u32::from(u16::MAX));
    }

    #[test]
    fn the_painted_popup_fits_and_is_none_for_a_tiny_output() {
        let paint = painter(Stats { rate_tenths: 1800, ..stats(11_500, 23_000, 11_000, 500) });
        let (w, h, px) = paint(1920, 1080).expect("painted");
        assert!(w <= 1920 / 3 && h <= 1080 / 4);
        assert_eq!(px.len(), (w * h) as usize);
        assert!(paint(100, 60).is_none());
    }
}

//! The shader progress popup (`DARNER_SHADER_PROGRESS`, on unless `0`): while
//! the title stands on its loading screen waiting for its pipelines
//! ([`super::wait_until_all_made`]) the screen is black, and with nothing
//! on it a first run looked hung for minutes. The popup sits at the top
//! centre in the look of the F10 menu: a title row, the count, a bar for
//! the batch made so far, a thin bar splitting it into pipelines loaded
//! from the cache and compiled ones, and the rate with the time left.
//!
//! It is on at the user's request (the plan: keep it on; the switch stays
//! for a capture that must be clean). `DARNER_PORTED_HOLD=1` keeps its own
//! panel ([`super::progress_panel`]).

use crate::overlay::{Band, Panel, Row, Span, Tone};
use std::sync::OnceLock;

/// A batch smaller than this after the title's phases are built is not
/// shown: a handful made in play would flash the popup.
pub(super) const SHOWN_FROM: u64 = 10;

/// Columns of the popup's grid.
const COLUMNS: u16 = 44;

/// The bar colours: the batch, pipelines loaded from the cache, compiled ones.
const BATCH: [u8; 3] = [120, 170, 255];
const CACHED: [u8; 3] = [110, 200, 140];
const COMPILED: [u8; 3] = [240, 180, 90];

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

/// The popup: a title row, the count with its percentage, the batch bar,
/// the thin cache/compiled bar, and the rate with the time left.
pub(super) fn panel(s: Stats) -> Panel {
    use darner_core::i18n;
    let percent = (s.made.min(s.of) * 100).checked_div(s.of).unwrap_or(100);
    let count = format!("{} / {}  {percent}%", s.made, s.of);
    let count_w = i18n::display_width(&count) as u16;
    let batch = fraction(s.made, s.of);
    let cached = fraction(s.cached, s.of);
    let compiled = fraction(s.compiled, s.of).min(u16::MAX - cached);
    let rate = match time_left(s.of, s.made, s.rate_tenths) {
        Some(left) => {
            let per_second = format!("{}.{}", s.rate_tenths / 10, s.rate_tenths % 10);
            i18n::format("overlay.shaders_rate", &[&per_second, &left])
        }
        None => String::new(),
    };
    let rate_w = i18n::display_width(&rate) as u16;
    let mut counts = vec![
        Span { column: 0, text: i18n::format("overlay.shaders_cached", &[&s.cached]), tone: Tone::Rgb(CACHED) },
        Span { column: 0, text: i18n::format("overlay.shaders_compiled", &[&s.compiled]), tone: Tone::Rgb(COMPILED) },
    ];
    // The two counts side by side, the second after the first and a gap.
    let first_w = i18n::display_width(&counts[0].text) as u16;
    counts[1].column = first_w + 2;
    if !rate.is_empty() {
        counts.push(Span { column: COLUMNS.saturating_sub(rate_w), text: rate, tone: Tone::Dim });
    }
    Panel {
        columns: COLUMNS,
        rows: vec![
            Row {
                band: Band::Title,
                spans: vec![Span { column: 1, text: i18n::text("overlay.shaders_title").into(), tone: Tone::Heading }],
            },
            Row {
                band: Band::Plain,
                spans: vec![Span { column: COLUMNS.saturating_sub(count_w), text: count, tone: Tone::Value }],
            },
            Row { band: Band::Meter { parts: vec![(batch, BATCH)], mark: None, thick: 4 }, spans: Vec::new() },
            Row {
                band: Band::Meter { parts: vec![(cached, CACHED), (compiled, COMPILED)], mark: None, thick: 2 },
                spans: Vec::new(),
            },
            Row { band: Band::Plain, spans: counts },
        ],
    }
    .fit(COLUMNS)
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
    fn panel_has_title_count_two_bars_and_counts() {
        let p = panel(Stats { rate_tenths: 250, ..stats(50, 200, 30, 20) });
        assert_eq!(p.rows.len(), 5);
        assert_eq!(p.rows[0].band, Band::Title);
        assert!(p.rows[1].spans[0].text.starts_with("50 / 200"));
        assert!(p.rows[1].spans[0].text.ends_with("25%"));
        match &p.rows[2].band {
            Band::Meter { parts, .. } => assert_eq!(parts, &vec![(16383, BATCH)]),
            other => panic!("{other:?}"),
        }
        match &p.rows[3].band {
            Band::Meter { parts, .. } => assert_eq!(parts, &vec![(9830, CACHED), (6553, COMPILED)]),
            other => panic!("{other:?}"),
        }
        // Both counts and the rate.
        assert_eq!(p.rows[4].spans.len(), 3);
        assert!(p.rows[4].spans[2].text.contains("25.0"));
    }

    #[test]
    fn panel_without_a_rate_has_no_rate_span_and_0_of_0_is_full() {
        let p = panel(stats(0, 0, 0, 0));
        assert_eq!(p.rows[4].spans.len(), 2);
        assert!(p.rows[1].spans[0].text.starts_with("0 / 0"));
        match &p.rows[2].band {
            Band::Meter { parts, .. } => assert_eq!(parts[0].0, u16::MAX),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn bars_never_overrun() {
        // More loaded and compiled than the batch holds (counted from elsewhere).
        let p = panel(stats(10, 10, 10, 10));
        match &p.rows[3].band {
            Band::Meter { parts, .. } => assert!(u32::from(parts[0].0) + u32::from(parts[1].0) <= u32::from(u16::MAX)),
            other => panic!("{other:?}"),
        }
    }
}

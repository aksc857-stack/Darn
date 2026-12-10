//! `DARNER_ANISO`: forced anisotropic filtering on the samplers the title
//! makes (the console samplers of `crate::sampler::console`,
//! `crate::descriptor::host`), off by default. Unset, empty, `off`, `1` or
//! anything unreadable: the title's own filter, the descriptor untouched.
//! Values `2`, `4`, `8`, `16` (a number is clamped to 1..16; 1 is off).
//!
//! The rule, on the D3D12 description the console's sampler became (after
//! `crate::mip_bias`):
//!
//! - kept as the title made them: comparison samplers, minimum and maximum
//!   reduction samplers, samplers with a flat LOD range (no mip filter, which
//!   the host makes `MaxLOD == MinLOD`, or `MinLOD >= MaxLOD`), and every
//!   sampler that is not linear in minification, magnification and mip
//!   together (point, point-mip, mixed filters: they were chosen on purpose,
//!   such as hi-Z reads, pyramids, lookups, UI);
//! - the title already asked for anisotropic: `MaxAnisotropy` becomes
//!   `max(title's, level)` (never lowered);
//! - plain trilinear (min, mag and mip all linear, `0x15`): switched to
//!   `D3D12_FILTER_ANISOTROPIC` (`0x55`) with `MaxAnisotropy = level`. D3D12
//!   only reads `MaxAnisotropy` with an anisotropic filter, and anisotropic
//!   filtering selects mips linearly, so the linear-mip case is the one that
//!   changes no mip choice.
//!
//! Live: the level is read at each sampler made, so the F10 menu's row acts
//! on the samplers made from then on; descriptors already written keep theirs
//! (full effect at the next start). Static samplers in root signatures are
//! not touched: they are part of the pipeline cache's keys. One INFO line says
//! the level; once, after 30 s or 256 samplers, a second gives what became of
//! the samplers.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;

/// The switch.
pub const SWITCH: &str = "DARNER_ANISO";

const SUMMARY_SAMPLERS: u64 = 256;
const SUMMARY_AFTER: Duration = Duration::from_secs(30);

/// The level a value names: 0 is off, else 2..=16. Anything unreadable is off.
pub fn parse(value: &str) -> u32 {
    match value.trim().parse::<u32>() {
        Ok(n) if n >= 2 => n.min(16),
        _ => 0,
    }
}

fn cell() -> &'static AtomicU32 {
    static CELL: OnceLock<AtomicU32> = OnceLock::new();
    CELL.get_or_init(|| AtomicU32::new(std::env::var(SWITCH).map_or(0, |v| parse(&v))))
}

/// The level now (one atomic load); 0 is off.
fn level() -> u32 {
    cell().load(Relaxed)
}

/// The F10 menu changed the switch to `value` (for samplers made from now on).
pub fn set(value: &str) {
    let new = parse(value);
    if cell().swap(new, Relaxed) != new {
        if new == 0 {
            tracing::info!("DARNER_ANISO: off, the title's own filter (samplers made from now on; full effect at the next start)");
        } else {
            tracing::info!("DARNER_ANISO: {new}x (samplers made from now on; full effect at the next start)");
        }
    }
}

/// What became of one sampler.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// Plain trilinear, made anisotropic.
    Upgraded,
    /// Anisotropic already, its level raised.
    Raised,
    /// Anisotropic already, at or above the level.
    Enough,
    Comparison,
    Reduction,
    FlatLod,
    /// Any filter that is not linear in min, mag and mip.
    Other,
}

/// `desc` made anisotropic to `level` (2..=16) by the rule in the module doc.
fn apply(mut desc: D3D12_SAMPLER_DESC, level: u32) -> (D3D12_SAMPLER_DESC, Verdict) {
    let filter = desc.Filter.0;
    let reduction = (filter >> 7) & 3;
    let verdict = if reduction == 1 || desc.ComparisonFunc != D3D12_COMPARISON_FUNC_NEVER {
        Verdict::Comparison
    } else if reduction != 0 {
        Verdict::Reduction
    } else if desc.MinLOD >= desc.MaxLOD {
        Verdict::FlatLod
    } else if filter & 0x40 != 0 {
        if desc.MaxAnisotropy < level {
            desc.MaxAnisotropy = level;
            Verdict::Raised
        } else {
            Verdict::Enough
        }
    } else if filter & 0x15 == 0x15 {
        desc.Filter = D3D12_FILTER_ANISOTROPIC;
        desc.MaxAnisotropy = level;
        Verdict::Upgraded
    } else {
        Verdict::Other
    };
    (desc, verdict)
}

#[derive(Default)]
struct Stats {
    first: Option<Instant>,
    announced: bool,
    summarised: bool,
    total: u64,
    upgraded: u64,
    raised: u64,
    enough: u64,
    /// Comparison, reduction, flat LOD, other.
    kept: [u64; 4],
}

impl Stats {
    fn add(&mut self, verdict: Verdict) {
        self.total += 1;
        match verdict {
            Verdict::Upgraded => self.upgraded += 1,
            Verdict::Raised => self.raised += 1,
            Verdict::Enough => self.enough += 1,
            Verdict::Comparison => self.kept[0] += 1,
            Verdict::Reduction => self.kept[1] += 1,
            Verdict::FlatLod => self.kept[2] += 1,
            Verdict::Other => self.kept[3] += 1,
        }
    }

    fn summary(&self) -> String {
        format!(
            "DARNER_ANISO: {} samplers; trilinear made anisotropic {}, anisotropic raised {}, anisotropic already enough {}; kept: comparison {}, min/max {}, flat LOD range {}, other filters {}",
            self.total, self.upgraded, self.raised, self.enough, self.kept[0], self.kept[1], self.kept[2], self.kept[3]
        )
    }
}

fn stats() -> &'static Mutex<Stats> {
    static STATS: OnceLock<Mutex<Stats>> = OnceLock::new();
    STATS.get_or_init(Mutex::default)
}

/// The sampler the title made, forced anisotropic as the switch says. Off
/// (the default): `desc` as it came, at the cost of one atomic load.
pub(crate) fn adjust(desc: D3D12_SAMPLER_DESC) -> D3D12_SAMPLER_DESC {
    let level = level();
    if level == 0 {
        return desc;
    }
    let (out, verdict) = apply(desc, level);
    let mut stats = stats().lock().unwrap_or_else(|e| e.into_inner());
    let first = *stats.first.get_or_insert_with(Instant::now);
    if !stats.announced {
        stats.announced = true;
        tracing::info!("DARNER_ANISO: {level}x on the samplers the title makes");
    }
    stats.add(verdict);
    if !stats.summarised && (stats.total >= SUMMARY_SAMPLERS || first.elapsed() >= SUMMARY_AFTER) {
        stats.summarised = true;
        tracing::info!("{}", stats.summary());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn desc(words: impl FnOnce(&mut [u32; 27])) -> D3D12_SAMPLER_DESC {
        let mut w = [0u32; 27];
        w[1] = 1; // bilinear
        w[2] = 1;
        w[3] = 2; // linear mips
        w[10] = 1000.0f32.to_bits();
        w[13] = 1;
        words(&mut w);
        crate::sampler::console(&w)
    }

    #[test]
    fn the_switch_parses() {
        for off in ["", "off", "nonsense", "0", "1", "-4", "2.5", "NaN"] {
            assert_eq!(parse(off), 0, "{off:?}");
        }
        assert_eq!(parse("2"), 2);
        assert_eq!(parse(" 8 "), 8);
        assert_eq!(parse("16"), 16);
        assert_eq!(parse("99"), 16);
    }

    #[test]
    fn trilinear_becomes_anisotropic() {
        let own = desc(|_| {});
        assert_eq!(own.Filter, D3D12_FILTER_MIN_MAG_MIP_LINEAR);
        let (d, v) = apply(own, 8);
        assert_eq!((d.Filter, d.MaxAnisotropy, v), (D3D12_FILTER_ANISOTROPIC, 8, Verdict::Upgraded));
        // Everything else is as it was.
        let mut back = d;
        back.Filter = own.Filter;
        back.MaxAnisotropy = own.MaxAnisotropy;
        assert_eq!(format!("{back:?}"), format!("{own:?}"));
    }

    #[test]
    fn the_titles_anisotropy_is_raised_never_lowered() {
        let four = desc(|w| (w[1], w[2], w[13]) = (3, 3, 4));
        assert_eq!(four.MaxAnisotropy, 4);
        let (d, v) = apply(four, 16);
        assert_eq!((d.Filter, d.MaxAnisotropy, v), (D3D12_FILTER_ANISOTROPIC, 16, Verdict::Raised));
        let (d, v) = apply(four, 2);
        assert_eq!((d.MaxAnisotropy, v), (4, Verdict::Enough));
        let (d, v) = apply(four, 4);
        assert_eq!((d.MaxAnisotropy, v), (4, Verdict::Enough));
        // Anisotropic magnification alone is the title's too.
        assert_eq!(apply(desc(|w| (w[1], w[13]) = (2, 2)), 8).1, Verdict::Raised);
    }

    #[test]
    fn the_kinds_kept_are_untouched() {
        let kept = |d: D3D12_SAMPLER_DESC, why: Verdict| {
            let (out, v) = apply(d, 16);
            assert_eq!(v, why);
            assert_eq!(format!("{out:?}"), format!("{d:?}"));
        };
        kept(desc(|w| w[16] = 4), Verdict::Comparison);
        kept(desc(|w| w[5] = 1), Verdict::Reduction);
        kept(desc(|w| w[5] = 2), Verdict::Reduction);
        kept(desc(|w| w[3] = 0), Verdict::FlatLod);
        kept(desc(|w| (w[9], w[10]) = (3.0f32.to_bits(), 3.0f32.to_bits())), Verdict::FlatLod);
        // Point minification and magnification, point mip, mixed filters.
        kept(desc(|w| (w[1], w[2], w[3]) = (0, 0, 2)), Verdict::Other);
        kept(desc(|w| (w[1], w[2], w[3]) = (0, 0, 1)), Verdict::Other);
        kept(desc(|w| w[3] = 1), Verdict::Other);
        kept(desc(|w| w[1] = 0), Verdict::Other);
        kept(desc(|w| w[2] = 0), Verdict::Other);
        // A comparison sampler that is already anisotropic is still left alone.
        kept(desc(|w| (w[1], w[2], w[16]) = (3, 3, 4)), Verdict::Comparison);
    }

    /// Off (the default) hands the description back as it came.
    #[test]
    fn unset_leaves_the_descriptor_alone() {
        if level() != 0 {
            return; // the environment sets it
        }
        for d in [desc(|_| {}), desc(|w| (w[1], w[2], w[13]) = (3, 3, 2)), desc(|w| w[16] = 4)] {
            assert_eq!(format!("{:?}", adjust(d)), format!("{d:?}"));
        }
        assert_eq!(stats().lock().unwrap_or_else(|e| e.into_inner()).total, 0);
    }

    #[test]
    fn the_summary_counts_each_verdict() {
        let mut s = Stats::default();
        for v in [Verdict::Upgraded, Verdict::Upgraded, Verdict::Raised, Verdict::Enough, Verdict::Comparison, Verdict::Reduction, Verdict::FlatLod, Verdict::Other] {
            s.add(v);
        }
        assert_eq!((s.total, s.upgraded, s.raised, s.enough, s.kept), (8, 2, 1, 1, [1, 1, 1, 1]));
        assert!(s.summary().contains("8 samplers"));
    }
}

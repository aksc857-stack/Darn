//! Ranges of title memory whose card writes are not fetched and landed at
//! all (`DARNER_LAND_LEAVE=<file>`, off when unset): a list of ranges the
//! read census (`DARNER_LAND_READS=1`) found other code never touches
//! before the card writes them again. Shader writes declared there are left
//! on the card when they are declared (`Shadow::shader_writes`, as
//! `DARNER_WC_NO_BACK` leaves write-combined memory), so the card does not
//! hash or compare them either; pieces still flagged (written another way)
//! are left at the landing. Ranges `0xaddress+0xbytes` a line or
//! apart by commas, as the census prints them; `#` starts a note. Title memory and our copy
//! keep their old bytes there, so a range the title does read shows old
//! bytes, and one it writes sends the old bytes round it back to the card
//! with its own: the list is only as good as the census behind it.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};

/// Sorted, apart: from, to.
fn ranges() -> &'static [(usize, usize)] {
    static RANGES: OnceLock<Vec<(usize, usize)>> = OnceLock::new();
    RANGES.get_or_init(|| {
        let Some(path) = std::env::var_os("DARNER_LAND_LEAVE").filter(|p| !p.is_empty() && p != "0") else {
            return Vec::new();
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) => {
                tracing::warn!("DARNER_LAND_LEAVE: list not read, nothing left on the card: {e}");
                return Vec::new();
            }
        };
        let list = parse(&text);
        tracing::info!(
            "DARNER_LAND_LEAVE: {} ranges, {:.1} MB of title memory left on the card",
            list.len(),
            list.iter().map(|r| r.1 - r.0).sum::<usize>() as f64 / (1 << 20) as f64
        );
        list
    })
}

fn parse(text: &str) -> Vec<(usize, usize)> {
    let hex = |s: &str| usize::from_str_radix(s.trim().trim_start_matches("0x"), 16).ok();
    let mut list: Vec<(usize, usize)> = text
        .split(['\n', ','])
        .filter_map(|line| {
            let (at, len) = line.split('#').next()?.trim().split_once('+')?;
            let (at, len) = (hex(at)?, hex(len.split_whitespace().next()?)?);
            (len > 0).then_some((at, at + len))
        })
        .collect();
    list.sort_unstable();
    let mut apart: Vec<(usize, usize)> = Vec::new();
    for (from, to) in list {
        match apart.last_mut() {
            Some(last) if from <= last.1 => last.1 = last.1.max(to),
            _ => apart.push((from, to)),
        }
    }
    apart
}

pub(crate) fn on() -> bool {
    !ranges().is_empty()
}

/// Pieces and bytes left at the landing, and bytes of shader writes left
/// when declared, since the last frame-rate line.
static LEFT: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// `[at, at + len)` cut by the listed ranges, if any of it lies in one: the
/// parts inside (counted as declared writes left) and the parts outside.
pub(crate) fn split(at: usize, len: usize) -> Option<(Vec<(usize, usize)>, Vec<(usize, usize)>)> {
    let cut = cut(ranges(), at, len)?;
    LEFT[2].fetch_add(cut.0.iter().map(|(a, b)| (b - a) as u64).sum(), Ordering::Relaxed);
    Some(cut)
}

/// [`split`] on the sorted, apart ranges `r`.
fn cut(r: &[(usize, usize)], at: usize, len: usize) -> Option<(Vec<(usize, usize)>, Vec<(usize, usize)>)> {
    let end = at + len;
    let mut i = r.partition_point(|&(_, to)| to <= at);
    if i == r.len() || r[i].0 >= end {
        return None;
    }
    let (mut inside, mut outside, mut from) = (Vec::new(), Vec::new(), at);
    while i < r.len() && r[i].0 < end {
        let (a, b) = (r[i].0.max(at), r[i].1.min(end));
        if from < a {
            outside.push((from, a));
        }
        inside.push((a, b));
        from = b;
        i += 1;
    }
    if from < end {
        outside.push((from, end));
    }
    Some((inside, outside))
}

/// Whether `[at, at + len)` lies wholly in a listed range; counted if so.
pub(crate) fn leaves(at: usize, len: usize) -> bool {
    let r = ranges();
    let i = r.partition_point(|&(from, _)| from <= at);
    let left = i > 0 && at + len <= r[i - 1].1;
    if left {
        LEFT[0].fetch_add(1, Ordering::Relaxed);
        LEFT[1].fetch_add(len as u64, Ordering::Relaxed);
    }
    left
}

/// For the frame-rate line.
pub(super) fn log(frames: f64) {
    if !on() {
        return;
    }
    let n: Vec<f64> = LEFT.iter().map(|c| c.swap(0, Ordering::Relaxed) as f64 / frames).collect();
    tracing::info!(
        "left on the card per frame (DARNER_LAND_LEAVE): {:.1} MB of shader writes as they were declared; at the landing {:.0} pieces, {:.2} MB not fetched or landed",
        n[2] / (1 << 20) as f64,
        n[0],
        n[1] / (1 << 20) as f64
    );
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_list_reads_as_the_census_prints_it() {
        let list = super::parse("# from lr2\n0x97d500000+0x100000 12/12, 0x97d580000+0x100000\nnot a range\n0xaeb000000+0x0\n");
        assert_eq!(list, vec![(0x97d500000, 0x97d680000)]);
    }

    #[test]
    fn a_write_is_cut_by_the_listed_ranges() {
        let r = [(0x1000, 0x2000), (0x3000, 0x4000)];
        let cut = |at: usize, len: usize| super::cut(&r, at, len);
        assert_eq!(cut(0x0, 0x800), None);
        assert_eq!(cut(0x2000, 0x1000), None);
        assert_eq!(cut(0x1800, 0x2000), Some((vec![(0x1800, 0x2000), (0x3000, 0x3800)], vec![(0x2000, 0x3000)])));
        assert_eq!(cut(0x800, 0x4000), Some((vec![(0x1000, 0x2000), (0x3000, 0x4000)], vec![(0x800, 0x1000), (0x2000, 0x3000), (0x4000, 0x4800)])));
        assert_eq!(cut(0x1200, 0x100), Some((vec![(0x1200, 0x1300)], vec![])));
    }
}

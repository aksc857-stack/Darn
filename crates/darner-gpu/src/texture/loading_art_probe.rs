//! Opt-in identification of loading illustrations by compressed-block fingerprints.
use darner_formats::texture::{Dimension, Layout};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Mutex, OnceLock};

type Shape = (u32, u32, u32, u32);
type Index = BTreeMap<Shape, BTreeMap<u64, String>>;
static INDEX: OnceLock<Option<Index>> = OnceLock::new();
static EVENTS: Mutex<BTreeSet<(u64, &'static str)>> = Mutex::new(BTreeSet::new());

fn first_event(serial: u64, event: &'static str) -> bool {
    EVENTS.lock().is_ok_and(|mut seen| seen.len() < 2048 && seen.insert((serial, event)))
}

#[cfg(feature = "diagnostics")]
pub(crate) fn note_route(serial: u64, event: &'static str, mip: u32, base: u32, extra: u64, live: u64) {
    if tracing::enabled!(tracing::Level::INFO) && first_event(serial, event) {
        tracing::info!(serial, event, mip, base, extra, live, frame = crate::frame::current(), "loading art route");
    }
}

static REPORTED: Mutex<BTreeSet<(Shape, u64)>> = Mutex::new(BTreeSet::new());

fn read_index() -> Option<Index> {
    parse_index(include_str!("loading_art_fingerprints.txt"))
}

fn parse_index(data: &str) -> Option<Index> {
    let mut index = Index::new();
    for row in data.lines() {
        let mut f = row.split('\t');
        let mut number = || f.next()?.parse::<u32>().ok();
        let key = (number()?, number()?, number()?, number()?);
        let sig = u64::from_str_radix(f.next()?, 16).ok()?;
        let name = f.next()?.strip_prefix("loading_screen_")?;
        if f.next().is_some() || !name.bytes().all(|c| c.is_ascii_hexdigit() || c == b'_' || c == b'i') {
            return None;
        }
        if index.entry(key).or_default().insert(sig, name.to_owned()).is_some() {
            return None;
        }
    }
    tracing::info!(shapes = index.len(), "loading art probe index ready");
    Some(index)
}

pub(crate) fn index_available() -> bool {
    INDEX.get_or_init(read_index).as_ref().is_some_and(|index| !index.is_empty())
}

fn signature(layout: &Layout, tiled: &[u8], mip: u32) -> Option<u64> {
    let d = layout.desc;
    let width = (d.width >> mip).max(1).div_ceil(4);
    let height = (d.height >> mip).max(1).div_ceil(4);
    let size = d.element_bytes as usize;
    let mut sig = 14_695_981_039_346_656_037_u64;
    for y in (1..8).map(|k| k * (height - 1) / 8) {
        for x in (1..8).map(|k| k * (width - 1) / 8) {
            let at = usize::try_from(layout.offset(mip, x, y, 0).ok()?).ok()?;
            for &b in tiled.get(at..at.checked_add(size)?)? {
                sig = (sig ^ u64::from(b)).wrapping_mul(1_099_511_628_211);
            }
        }
    }
    Some(sig)
}

pub(super) fn observe(layout: &Layout, tiled: &[u8], first: u32, serial: u64) -> bool {
    if !crate::reload_phase::enabled() {
        return false;
    }
    let Some(index) = INDEX.get_or_init(read_index) else { return false };
    let d = layout.desc;
    if d.dimension != Dimension::Tex2d || d.block != 4 || d.depth != 1
        || d.samples != 1 || d.mips < 2 || tiled.is_empty()
    {
        return false;
    }
    let mut matched = false;
    for mip in first..=1 {
        let key = (d.width, d.height, d.element_bytes, mip);
        let Some(candidates) = index.get(&key) else { continue };
        let Some(sig) = signature(layout, tiled, mip) else { continue };
        let Some(name) = candidates.get(&sig) else { continue };
        matched = true;
        if tracing::enabled!(tracing::Level::INFO)
            && first_event(serial, if mip == 0 { "match_top" } else { "match_reduced" })
        {
            tracing::info!(serial, texture = %format_args!("loading_screen_{name}"), mip, first,
                frame = crate::frame::current(), "loading art staging identity");
        }
        if let Ok(mut seen) = REPORTED.lock() {
            if seen.insert((key, sig)) {
                tracing::info!(texture = %format_args!("loading_screen_{name}"), mip, width = d.width,
                    height = d.height, loading_phase = crate::reload_phase::draw_trial_active(),
                    "loading art probe matched");
            }
        }
    }
    matched
}

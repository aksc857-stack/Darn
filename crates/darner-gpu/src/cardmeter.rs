//! What the card's time goes to, by kind of list, when profiling is requested.
//!
//! The card's clock (`crate::host`) says how long the card had work of
//! ours, not which work. The timing run (`DARNER_GPU_TIMING`) names every
//! title command but sends each list on its own, which changes the frame,
//! and it never timed the lists the layer adds for itself: the one that
//! brings copies in the card's memory up to date and hashes their pieces
//! again, and the one that compares pieces after a submission's lists.
//! Run 187's table left 64 ms a frame of card time unexplained beside
//! them (40 ms by the count outside timing runs); with draw windows off
//! the card is the frame's limit (run 225: 85 to 98 % busy), so that sum
//! decides what is worth changing.
//!
//! Here a list gets one timestamp where it begins and one where it ends,
//! both resolved into one read-back buffer by the list itself. The card
//! writes them when it gets there; a pair is read a second and a half
//! after it was recorded, when every flight of that time has long landed,
//! and its length goes to the totals by kind. So the frame-rate
//! line's card figures are of the frames of a moment ago: right for the
//! usual frame, not for placing one long frame.
//!
//! Two queries and a resolve are added to every list. Normal builds leave
//! this measurement off; diagnostic builds enable it, as do explicit requests
//! for `DARNER_CARD_METER=1`, `DARNER_CARD_TIMES=1` or pipeline timing.
//! `DARNER_CARD_METER=0` overrides those requests. The frame-rate line is
//! followed by the per-kind totals ([`line`]) only while they are measured.
//!
//! Per-binding queries changed the frame substantially in the local 4K check
//! (profile161, 2026-12-01). `DARNER_CARD_METER_SAMPLE=N` restores the earlier
//! local sampler: one in N bindings, chosen by a hash to avoid aliasing with
//! repeating pass orders, with inverse-probability weighted counts and time.
//! Whole-list/class timings stay unsampled. The default remains one; samples
//! are estimates, and an absent sampled row is not evidence of zero cost.
//!
//! DARNER_CLAMP_TIMES=1 adds separately sampled argument-clamp intervals,
//! including their barriers. They are already inside title-list/pipeline
//! time, not additional time to add to those totals. This distinguishes
//! helper overhead from shader work after indirect grouping alone did not
//! improve the local RTX4080 result (runs196/197,2026-12-02).
//!
//! DARNER_TITLE_BARRIER_TIMES=1 samples the host barrier submissions made
//! for the title's legacy barriers, pipeline syncs and barrier groups. The
//! existing barrier contents/order are untouched. These intervals already
//! lie inside list/pipeline totals and do not include the layer's other
//! copies/clamps or barriers inside vendor code. Query boundaries themselves
//! can perturb scheduling: this is a diagnostic estimate, not an FPS score.
//! In particular, a timestamp waits for preceding work (D3D12 bottom-of-pipe
//! semantics: learn.microsoft.com/windows/win32/direct3d12/timing). A short
//! barrier-only interval therefore cannot rule out lost overlap from broad
//! synchronization; it is not the time an optimisation could necessarily save.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC;

/// What a timed list is.
#[derive(Clone, Copy)]
pub(crate) enum Kind {
    /// Ours: changed bytes go up to copies in the card's memory and their
    /// pieces are hashed again (`Host::card_before`).
    Sync,
    /// Ours: the compare of the pieces a submission's shaders may have
    /// written, and the fetch of the flagged ones inside the flight.
    Check,
    /// Every other host list: the title's own, our present copies.
    Lists,
    /// Inside one of those: from where a pipeline is bound to where the
    /// next one is, or the list ends ([`begin_named`]).
    Pipeline,
    /// With [`times`] only: a list of ours, or a stretch of ours inside a
    /// title's list, the totals above do not name ([`Own`]).
    Own(Own),
}

/// What the layer's own lists and stretches timed with [`times`] are.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Own {
    /// The prelude ahead of a title's list (`Host::record_prelude`): depth
    /// twins, texture uploads and detiles with `DARNER_PRELUDE_UPLOADS`,
    /// aliasing, the table copies. A list of its own on the drawing queue.
    Prelude = 0,
    /// DLSS's evaluation, inside the title's list that asks for it
    /// (`crate::streamline`): counted in the title's lists too.
    Dlss = 1,
    Clamp = 2,
    BatchClamp = 3,
    RootClamp = 4,
    TitleBarrier = 5,
    TitleSync = 6,
    TitleGroups = 7,
    FusionPrefix = 8,
    FusionEnabled = 9,
    FusionDisabled = 10,
}

const OWNS: usize = 11;
const OWN_NAMES: [&str; OWNS] = [
    "preludes ahead of the title's lists (lists of their own)",
    "DLSS evaluation (inside the title's lists)",
    "argument clamps with barriers (sampled, inside title lists)",
    "batched argument clamps with barriers (sampled, inside title lists)",
    "root-record argument clamps with barriers (sampled, inside title lists)",
    "title legacy barrier submissions (sampled, inside title lists)",
    "title pipeline sync submissions (sampled, inside title lists)",
    "title barrier group submissions (sampled, inside title lists)",
    "mesh fusion prefix preparation (sampled, inside title lists)",
    "held mesh runs with fusion requested, including GPU fallbacks (sampled, inside title lists)",
    "held original mesh runs with fusion prepared (sampled, inside title lists)",
];

fn clamp_times() -> bool { crate::asked_for!("DARNER_CLAMP_TIMES") }
static CLAMP_DROPPED: AtomicU64 = AtomicU64::new(0);

fn clamp_sample_period() -> u32 {
    static PERIOD: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *PERIOD.get_or_init(|| std::env::var("DARNER_CLAMP_SAMPLE").ok()
        .and_then(|v| v.parse::<u32>().ok()).unwrap_or(16).clamp(1,1024))
}

/// One sampled helper interval, without changing pipeline/binding state.
pub(crate) fn begin_clamp(list: &ID3D12GraphicsCommandList, kind: Own) -> Span {
    if !clamp_times() || !times() { return Span::NONE; }
    let i = kind as usize;
    if !(Own::Clamp as usize..=Own::RootClamp as usize).contains(&i) { return Span::NONE; }
    static NEXT: [AtomicU64; OWNS] = [const { AtomicU64::new(0) }; OWNS];
    let weight = clamp_sample_period();
    if !crate::sampling::selected(NEXT[i].fetch_add(1,Relaxed), weight) { return Span::NONE; }
    begin_weighted(list, Kind::Own(kind), weight)
}

fn fusion_times() -> bool { crate::asked_for!("DARNER_MESH_FUSION_TIMES") }
static FUSION_DROPPED: AtomicU64 = AtomicU64::new(0);

fn fusion_sample_period() -> u32 {
    static PERIOD: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *PERIOD.get_or_init(||std::env::var("DARNER_MESH_FUSION_SAMPLE").ok()
        .and_then(|v|v.parse::<u32>().ok()).unwrap_or(16).clamp(1,1024))
}

/// These spans surround the emitted prefix pass or held draw run, not the
/// earlier State::bind that can defer its commands. They share the existing
/// query ownership, bounded ring and weighted sampling; totals overlap title
/// list time and are not exclusive, independently removable frame costs.
pub(crate) fn begin_fusion(list: &ID3D12GraphicsCommandList, kind: Own) -> Span {
    if !fusion_times() || !times() || (kind as usize)<Own::FusionPrefix as usize {return Span::NONE;}
    static NEXT: [AtomicU64;3]=[const {AtomicU64::new(0)};3];
    let weight=fusion_sample_period();
    if !crate::sampling::selected(NEXT[kind as usize-Own::FusionPrefix as usize].fetch_add(1,Relaxed),weight) {return Span::NONE;}
    begin_weighted(list,Kind::Own(kind),weight)
}

fn title_barrier_times() -> bool { crate::asked_for!("DARNER_TITLE_BARRIER_TIMES") }
static TITLE_BARRIER_DROPPED: AtomicU64 = AtomicU64::new(0);

fn title_barrier_sample_period() -> u32 {
    static PERIOD: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *PERIOD.get_or_init(|| std::env::var("DARNER_TITLE_BARRIER_SAMPLE").ok()
        .and_then(|v| v.parse::<u32>().ok()).unwrap_or(16).clamp(1,1024))
}

/// Time exactly the caller's existing barrier command. The closure also runs
/// once when profiling is off, unsampled or out of query space.
pub(crate) fn record_title_barrier(list: &ID3D12GraphicsCommandList, kind: Own, record: impl FnOnce()) {
    let span = if title_barrier_times() && times() && (Own::TitleBarrier as usize..=Own::TitleGroups as usize).contains(&(kind as usize)) {
        static NEXT: [AtomicU64; OWNS] = [const { AtomicU64::new(0) }; OWNS];
        let weight = title_barrier_sample_period();
        if crate::sampling::selected(NEXT[kind as usize].fetch_add(1,Relaxed), weight) {
            begin_weighted(list, Kind::Own(kind), weight)
        } else { Span::NONE }
    } else { Span::NONE };
    record();
    end(list, span);
}

fn add_own_sample(total: &mut (u64,u64), begin: u64, end: u64, frequency: u64, weight: u32) {
    total.1 = total.1.saturating_add(u64::from(weight));
    if end > begin && frequency != 0 {
        let ns = ((end-begin) as u128 * 1_000_000_000 / frequency as u128).min(10_000_000_000);
        let us = (ns * u128::from(weight) / 1000).min(u128::from(u64::MAX)) as u64;
        total.0 = total.0.saturating_add(us);
    }
}

/// The title's lists by what they bind, for [`times`]: a class each.
const PASS_NAMES: [&str; 5] = [
    "compute only",
    "draws (vertex/pixel), no compute",
    "mesh draws, no compute",
    "compute and draws mixed",
    "no pipeline (copies, clears, barriers)",
];

/// A title list's class in [`PASS_NAMES`] by the pipelines it binds.
fn pass_class<'a>(names: impl IntoIterator<Item = &'a String>) -> usize {
    let (mut compute, mut mesh, mut draw) = (false, false, false);
    for n in names {
        if n.contains("compute") {
            compute = true;
        }
        if n.contains("mesh") || n.contains("amplification") {
            mesh = true;
        } else if n.contains("vertex") || n.contains("pixel") {
            draw = true;
        }
    }
    match (compute, mesh, draw) {
        (false, false, false) => 4,
        (true, false, false) => 0,
        (false, false, true) => 1,
        (false, true, _) => 2,
        (true, _, _) => 3,
    }
}

/// Whether the card's time is also kept by class of list for a report every
/// 600 frames (`DARNER_CARD_TIMES=1`; off by default): the layer's preludes
/// and DLSS's evaluation timed too (two more queries and a resolve each), the
/// title's lists by what they bind, and how much of the frame the card was
/// busy at all (the union of every timed list on its clock); with it the
/// windows of title memory asked for most and read over the bus
/// (`crate::shadow::hot_windows_report`). The tool for the next run.
pub(crate) fn times() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| on() && std::env::var_os("DARNER_CARD_TIMES").is_some_and(|v| v == "1"))
}

/// The ticks the card was busy on intervals of its clock, counted once where
/// they overlap, and the ticks from the first beginning to the last end.
/// Sorts `spans`; an interval that does not end after it begins is left out.
fn union_ticks(spans: &mut [(u64, u64)]) -> (u64, u64) {
    spans.sort_unstable();
    let (mut busy, mut open): (u64, Option<(u64, u64)>) = (0, None);
    let mut range = (u64::MAX, 0);
    for &(b, e) in spans.iter() {
        if e <= b {
            continue;
        }
        range = (range.0.min(b), range.1.max(e));
        open = match open {
            Some((ob, oe)) if b <= oe => Some((ob, oe.max(e))),
            Some((ob, oe)) => {
                busy += oe - ob;
                Some((b, e))
            }
            None => Some((b, e)),
        };
    }
    if let Some((ob, oe)) = open {
        busy += oe - ob;
    }
    (busy, range.1.saturating_sub(range.0))
}

/// What [`times`] keeps between its reports.
#[derive(Default)]
struct Times {
    /// By [`Own`]: microseconds and lists.
    own: [(u64, u64); OWNS],
    /// The title's lists by [`PASS_NAMES`]: microseconds and lists.
    pass: [(u64, u64); 5],
    /// The card's busy microseconds (the union), and the microseconds from
    /// the first timed list to the last, of each read.
    busy: u64,
    spanned: u64,
    frames: u64,
}

/// Since the last frame-rate line: microseconds and lists of ours that bring
/// the card's copies up to date (sync), of ours that compare (check), and of
/// every other host list.
static TOTALS: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];
/// What [`line`] took from [`TOTALS`] (`crate::host::take`): with it, run
/// totals for the benchmark record ([`totals`]).
static TAKEN: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

/// Every pair recorded while the title's Present count (`queue::presented`)
/// was below this has been read into [`TOTALS`]: what the benchmark record's
/// card columns of a row are of. Set by [`collect`].
static READ_UPTO: AtomicU64 = AtomicU64::new(0);

/// For the benchmark record: [`TOTALS`] as run totals, and [`READ_UPTO`].
pub(crate) fn totals() -> ([u64; 6], u64) {
    (
        std::array::from_fn(|i| crate::host::total(&TOTALS[i], &TAKEN[i])),
        READ_UPTO.load(Relaxed),
    )
}

/// Pairs of timestamps in the ring: eight times as many when every
/// pipeline is timed ([`pipelines`]: a few thousand bindings a frame, each
/// read a second later, did not fit and were left untimed).
fn pairs() -> u32 {
    if pipelines() { 262_144 } else { 32_768 }
}
/// A pair is read this long after it was recorded.
const AFTER: std::time::Duration = std::time::Duration::from_millis(1000);

/// A pair being recorded: its place in the ring, or none.
#[derive(Clone, Copy)]
pub(crate) struct Span(u32);

impl Span {
    pub(crate) const NONE: Span = Span(u32::MAX);
    /// For keeping in an atomic.
    pub(crate) fn raw(self) -> u32 {
        self.0
    }
    pub(crate) fn from_raw(raw: u32) -> Span {
        Span(raw)
    }
}

struct Meter {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
    /// The read-back buffer's bytes, mapped for good.
    mapped: usize,
    /// Ticks a second of the queue's clock.
    frequency: u64,
    next: u32,
    /// Pairs recorded and not read yet: place, kind, when recorded, and the
    /// inverse-probability weight, and title's Present count then (read under
    /// the lock, so it grows along the queue).
    pending: std::collections::VecDeque<(u32, Kind, std::time::Instant, u32, u64)>,
    /// What the list of a pair mostly is ([`end_named`]), by place, until
    /// the pair is read.
    names: std::collections::HashMap<u32, String>,
    /// Since the last table: by name, the lists and their microseconds.
    by_name: std::collections::HashMap<String, (u64, u64)>,
    /// The same by pipeline ([`begin_named`]): the times it was bound, the
    /// weighted nanoseconds until the next one was, and the title's draws and
    /// dispatches in between ([`end_pipeline`]).
    by_pipeline: std::collections::HashMap<String, (u64, u64, u64)>,
    /// A pipeline pair's draws and dispatches, by place, until it is read.
    cmds: std::collections::HashMap<u32, u32>,
    /// Frames since the last pipeline table (every 600).
    pipe_frames: u64,
    /// Frames since the last table.
    frames: u64,
    /// With [`times`]: a title list's class ([`pass_class`]) by place, until
    /// the pair is read, and the totals since the last report.
    classes: std::collections::HashMap<u32, u8>,
    times: Times,
    /// What each place held when it was last read: a place the card has
    /// not written since (its list never ran) still holds that, and is
    /// not counted again.
    seen: Vec<(u64, u64)>,
    /// With [`pixels`]: the pipeline-statistics heap and its read-back
    /// buffer (mapped for good, at the address kept), a query by place.
    stats: Option<(ID3D12QueryHeap, ID3D12Resource, usize)>,
    /// Places whose statistics query was begun and not ended yet, and
    /// places whose statistics are resolved and not read yet.
    stats_open: std::collections::HashSet<u32>,
    stats_wanted: std::collections::HashSet<u32>,
    /// By pipeline since the last table: pixel shader invocations and
    /// primitives rasterized ([`pixels`]).
    pixels_by_pipeline: std::collections::HashMap<String, (u64, u64)>,
}

// SAFETY: host objects (free-threaded) and a mapping only read, behind a lock.
unsafe impl Send for Meter {}

static METER: Mutex<Option<Option<Meter>>> = Mutex::new(None);

/// Whether lists are timed.
pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| match std::env::var_os("DARNER_CARD_METER") {
        Some(v) => v != "0",
        // Timing is independent of command validation. Ordinary play should
        // not add measurement commands when nobody requested their results.
        None => cfg!(feature = "diagnostics")
            || crate::asked_for!("DARNER_CARD_TIMES")
            || crate::asked_for!("DARNER_CARD_METER_PIPELINES"),
    })
}

fn make() -> Option<Meter> {
    let host = crate::host::host()?;
    let device = &host.device;
    let mut heap: Option<ID3D12QueryHeap> = None;
    let mut back: Option<ID3D12Resource> = None;
    let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: u64::from(pairs()) * 16,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    // SAFETY: plain object creation; the buffer is mapped once and stays so.
    unsafe {
        device
            .CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: pairs() * 2, NodeMask: 0 },
                &mut heap,
            )
            .ok()?;
        device
            .CreateCommittedResource(&readback, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back)
            .ok()?;
        let (heap, back) = (heap?, back?);
        let mut mapped = std::ptr::null_mut();
        back.Map(0, None, Some(&mut mapped)).ok()?;
        let frequency = host.timestamp_frequency();
        if mapped.is_null() || frequency == 0 {
            return None;
        }
        tracing::info!(
            "the card's time is measured by kind of list, a timestamp where each list begins and ends (DARNER_CARD_METER=0: not)"
        );
        let stats = if pixels() { make_stats(device) } else { None };
        if pixels() {
            tracing::info!(
                made = stats.is_some(),
                "DARNER_CARD_METER_PIXELS=1: pixel shader invocations and rasterized primitives by pipeline"
            );
        }
        Some(Meter {
            stats,
            stats_open: Default::default(),
            stats_wanted: Default::default(),
            pixels_by_pipeline: Default::default(),
            heap,
            back,
            mapped: mapped as usize,
            frequency,
            next: 0,
            pending: Default::default(),
            names: Default::default(),
            by_name: Default::default(),
            by_pipeline: Default::default(),
            frames: 0,
            classes: Default::default(),
            times: Times::default(),
            seen: vec![(0, 0); pairs() as usize],
            cmds: Default::default(),
            pipe_frames: 0,
        })
    }
}

/// [`pixels`]' query heap (a query by place of the ring) and its read-back
/// buffer, mapped.
fn make_stats(device: &ID3D12Device) -> Option<(ID3D12QueryHeap, ID3D12Resource, usize)> {
    let mut heap: Option<ID3D12QueryHeap> = None;
    let mut back: Option<ID3D12Resource> = None;
    let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: u64::from(pairs()) * STATS_BYTES,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    // SAFETY: plain object creation; the buffer is mapped once and stays so.
    unsafe {
        device
            .CreateQueryHeap(
                &D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_PIPELINE_STATISTICS, Count: pairs(), NodeMask: 0 },
                &mut heap,
            )
            .ok()?;
        device
            .CreateCommittedResource(&readback, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back)
            .ok()?;
        let (heap, back) = (heap?, back?);
        let mut mapped = std::ptr::null_mut();
        back.Map(0, None, Some(&mut mapped)).ok()?;
        (!mapped.is_null()).then_some((heap, back, mapped as usize))
    }
}

/// For the frame-rate line, over `frames` frames: the card's time per frame
/// by kind of list, as read since the last line (of the frames a moment ago,
/// see the module's notes).
pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    let [sync_us, syncs, check_us, checks, lists_us, lists] =
        [0, 1, 2, 3, 4, 5].map(|i| crate::host::take(&TOTALS[i], &TAKEN[i]));
    let ms = |us: u64| us as f64 / 1e3 / frames;
    tracing::info!(
        "the card's time per frame by kind of list (card meter, read a second after the frames): {:.1} ms in the title's \
         {:.0} lists and our present copies, {:.1} ms in {:.0} of our lists that bring the card's copies up to date, \
         {:.1} ms in {:.0} of our compare lists",
        ms(lists_us),
        lists as f64 / frames,
        ms(sync_us),
        syncs as f64 / frames,
        ms(check_us),
        checks as f64 / frames
    );
}

/// A list of `kind` begins here: the first timestamp of a pair.
pub(crate) fn begin(list: &ID3D12GraphicsCommandList, kind: Kind) -> Span {
    begin_weighted(list, kind, 1)
}

fn begin_weighted(list: &ID3D12GraphicsCommandList, kind: Kind, weight: u32) -> Span {
    if !on() || matches!(kind, Kind::Own(_)) && !times() {
        return Span::NONE;
    }
    let mut meter = METER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(m) = meter.get_or_insert_with(make) else {
        return Span::NONE;
    };
    // The ring must not come round to pairs that were not read yet.
    if m.pending.len() as u32 >= pairs() - 64 {
        if matches!(kind, Kind::Pipeline) {
            DROPPED.fetch_add(1, Relaxed);
        }
        match kind {
            Kind::Own(o) if o as usize >= Own::FusionPrefix as usize => { FUSION_DROPPED.fetch_add(1,Relaxed); }
            Kind::Own(o) if o as usize >= Own::TitleBarrier as usize => { TITLE_BARRIER_DROPPED.fetch_add(1,Relaxed); }
            Kind::Own(o) if o as usize >= Own::Clamp as usize => { CLAMP_DROPPED.fetch_add(1,Relaxed); }
            _ => {}
        }
        return Span::NONE;
    }
    let pair = m.next;
    m.next = (m.next + 1) % pairs();
    m.pending.push_back((pair, kind, std::time::Instant::now(), weight, crate::queue::presented()));
    // SAFETY: an open list and our query heap.
    unsafe { list.EndQuery(&m.heap, D3D12_QUERY_TYPE_TIMESTAMP, pair * 2) };
    Span(pair)
}

/// The list ends here: the pair's second timestamp, and both go to the
/// read-back buffer when the card has run the list.
pub(crate) fn end(list: &ID3D12GraphicsCommandList, span: Span) {
    if span.0 == u32::MAX {
        return;
    }
    let meter = METER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Some(m)) = meter.as_ref() else {
        return;
    };
    // SAFETY: an open list, our heap and our read-back buffer, the pair's
    // own sixteen bytes of it.
    unsafe {
        list.EndQuery(&m.heap, D3D12_QUERY_TYPE_TIMESTAMP, span.0 * 2 + 1);
        list.ResolveQueryData(&m.heap, D3D12_QUERY_TYPE_TIMESTAMP, span.0 * 2, 2, &m.back, u64::from(span.0) * 16);
    }
}

/// Whether the card's time is also measured pipeline by pipeline inside the
/// title's lists (`DARNER_CARD_METER_PIPELINES=1`; off by default: two
/// more queries and a resolve at every change of pipeline), reported every
/// 600 frames with the title's program names ([`pipeline_report`]).
pub(crate) fn pipelines() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| on() && std::env::var_os("DARNER_CARD_METER_PIPELINES").is_some_and(|v| v == "1"))
}

/// The pipeline `name` is bound on `list` here: the first timestamp of a
/// pair that [`end`] closes where the next pipeline is bound or the list
/// ends. What the card does between the two (the draws or dispatches of
/// that pipeline, and what the layer records around them) is that
/// pipeline's time in the table.
pub(crate) fn begin_named(list: &ID3D12GraphicsCommandList, name: &str) -> Span {
    let weight = pipeline_sample_period();
    if weight > 1 {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        if !crate::sampling::selected(NEXT.fetch_add(1, Relaxed), weight) { return Span::NONE; }
    }
    let span = begin_weighted(list, Kind::Pipeline, weight);
    if span.0 != u32::MAX {
        let mut meter = METER.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(Some(m)) = meter.as_mut() {
            m.names.insert(span.0, name.to_owned());
            // A draw pipeline on a drawing list: its pixel shader invocations
            // and rasterized primitives too (`DARNER_CARD_METER_PIXELS=1`).
            // SAFETY: an open list; the type is a property of the list.
            if name.contains("pixel")
                && let Some(stats) = m.stats.as_ref()
                && unsafe { list.GetType() } == D3D12_COMMAND_LIST_TYPE_DIRECT
            {
                // SAFETY: an open list and our heap; spans of a list do not
                // overlap (the one before ended where this one begins).
                unsafe { list.BeginQuery(&stats.0, D3D12_QUERY_TYPE_PIPELINE_STATISTICS, span.0) };
                m.stats_open.insert(span.0);
            }
        }
    }
    span
}

fn pipeline_sample_period() -> u32 {
    static PERIOD: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *PERIOD.get_or_init(|| {
        let n = std::env::var("DARNER_CARD_METER_SAMPLE").ok()
            .and_then(|v| v.parse::<u32>().ok()).unwrap_or(1).clamp(1, 1024);
        if n > 1 {
            tracing::info!(one_in = n, "pipeline GPU timings use weighted samples; whole-list timing stays unsampled");
        }
        n
    })
}

/// Counts, nanoseconds and commands of a resolved sample. Preserve sub-us
/// intervals before weighting; timings are estimates, not extra executed work.
fn add_pipeline_sample(total: &mut (u64, u64, u64), begin: u64, end: u64, frequency: u64, weight: u32, cmds: u32) {
    let weight = u64::from(weight);
    total.0 = total.0.saturating_add(weight);
    total.2 = total.2.saturating_add(u64::from(cmds).saturating_mul(weight));
    if end > begin && frequency != 0 {
        let ns = ((end - begin) as u128 * 1_000_000_000 / frequency as u128).min(10_000_000_000) as u64;
        total.1 = total.1.saturating_add(ns.saturating_mul(weight));
    }
}

/// [`end`] for a pipeline's pair ([`begin_named`]), with the title's draws
/// and dispatches recorded while it was bound.
pub(crate) fn end_pipeline(list: &ID3D12GraphicsCommandList, span: Span, cmds: u32) {
    if span.0 == u32::MAX {
        return;
    }
    end(list, span);
    let mut meter = METER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(Some(m)) = meter.as_mut() {
        m.cmds.insert(span.0, cmds);
        if m.stats_open.remove(&span.0)
            && let Some(stats) = m.stats.as_ref()
        {
            // SAFETY: the query this list began ([`begin_named`]); the
            // span's own 88 bytes of our read-back buffer.
            unsafe {
                list.EndQuery(&stats.0, D3D12_QUERY_TYPE_PIPELINE_STATISTICS, span.0);
                list.ResolveQueryData(
                    &stats.0,
                    D3D12_QUERY_TYPE_PIPELINE_STATISTICS,
                    span.0,
                    1,
                    &stats.1,
                    u64::from(span.0) * STATS_BYTES,
                );
            }
            m.stats_wanted.insert(span.0);
        }
    }
}

/// Bytes of one `D3D12_QUERY_DATA_PIPELINE_STATISTICS`.
const STATS_BYTES: u64 = std::mem::size_of::<D3D12_QUERY_DATA_PIPELINE_STATISTICS>() as u64;

/// `DARNER_CARD_METER_PIXELS=1` (with [`pipelines`]; off by default): each
/// draw pipeline's span on a drawing list also counts the pixel shader
/// invocations and the primitives rasterized (a pipeline-statistics query
/// a binding), summed by the lead program in the 600-frame table. A pass
/// whose pixel shader runs many times the screen's pixels shades hidden
/// pixels (overdraw, early depth test lost); one with few invocations for
/// its time is held by its geometry or by what it waits for.
pub(crate) fn pixels() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| pipelines() && crate::switch::on("DARNER_CARD_METER_PIXELS"))
}

/// The pixel shader invocations and rasterized primitives of a span, from
/// its statistics (`IAVertices` first, as D3D12 lays them out).
fn pixel_counts(s: &D3D12_QUERY_DATA_PIPELINE_STATISTICS) -> (u64, u64) {
    (s.PSInvocations, s.CPrimitives)
}

/// Pipeline pairs not recorded because the ring was full, since the start.
static DROPPED: AtomicU64 = AtomicU64::new(0);

/// The title's program names by shader hash ([`name_shader`]), with
/// [`pipelines`] only.
static PROGRAMS: Mutex<Option<std::collections::HashMap<String, String>>> = Mutex::new(None);

/// The title's own name of the program in a shader container: the text
/// before `_<8 hex digits>_Wrapped` (`CS_ShadowRenderTiledCascades`,
/// `PS_HeatHaze`, ...), if it holds one.
fn program_name(bytes: &[u8]) -> Option<String> {
    const END: &[u8] = b"_Wrapped";
    let at = bytes.windows(END.len()).position(|w| w == END)?;
    let ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    let mut start = at;
    while start > 0 && ident(bytes[start - 1]) {
        start -= 1;
    }
    let mut name = std::str::from_utf8(&bytes[start..at]).ok()?;
    // The wrapper's 8 hex digits.
    if let Some((head, tail)) = name.rsplit_once('_')
        && tail.len() == 8
        && tail.bytes().all(|b| b.is_ascii_hexdigit())
    {
        name = head;
    }
    (!name.is_empty()).then(|| name.to_owned())
}

/// A shader was made: its program's name is kept for the pipeline table
/// (`DARNER_CARD_METER_PIPELINES=1`; nothing otherwise).
pub(crate) fn name_shader(hash: &str, bytes: &[u8]) {
    if !pipelines() {
        return;
    }
    if let Some(name) = program_name(bytes) {
        PROGRAMS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_or_insert_with(Default::default)
            .insert(hash.to_owned(), name);
    }
}

/// A pipeline's name (`[compute <hash>]`, `[vertex <hash>, pixel <hash>]`,
/// `[mesh <hash>, pixel <hash>]`) as its programs' names: the compute or
/// pixel program's first (the lead), then the others'.
fn named_pipeline(pipeline: &str, programs: &std::collections::HashMap<String, String>) -> (String, String) {
    let mut lead = None;
    let mut rest = Vec::new();
    for part in pipeline.trim_matches(|c| c == '[' || c == ']').split(", ") {
        let Some((stage, hash)) = part.split_once(' ') else { continue };
        let hash = hash.trim_end_matches("-mask");
        let name = programs.get(hash).cloned().unwrap_or_else(|| "?".to_owned());
        if stage == "compute" || stage == "pixel" {
            lead = Some(name);
        } else {
            rest.push(name);
        }
    }
    let lead = lead.or_else(|| rest.first().cloned()).unwrap_or_else(|| "?".to_owned());
    let all = std::iter::once(lead.clone()).chain(rest.into_iter().filter(|r| *r != lead)).collect::<Vec<_>>().join(" + ");
    (lead, all)
}

/// The table of `DARNER_CARD_METER_PIPELINES=1` over `frames` frames: the
/// card's time by pipeline (from where it is bound to where the next one is,
/// so barriers and waits between them count to the one before), the 60
/// largest with their draws and dispatches and the title's program names,
/// then the same summed by the lead program's name (a pass of many
/// pipelines of one program, such as material variants), the 40 largest.
fn pipeline_report(table: std::collections::HashMap<String, (u64, u64, u64)>, frames: f64) {
    let programs = PROGRAMS.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    let mut rows: Vec<(String, (u64, u64, u64))> = table.into_iter().collect();
    rows.sort_by_key(|&(_, (_, ns, _))| std::cmp::Reverse(ns));
    let all: u64 = rows.iter().map(|&(_, (_, ns, _))| ns).sum();
    let cmds: u64 = rows.iter().map(|&(_, (_, _, c))| c).sum();
    tracing::info!(
        "card pipelines over {frames:.0} frames (DARNER_CARD_METER_PIPELINES): {:.1} ms a frame in {:.0} bindings of {} pipelines, \
         {:.0} draws and dispatches a frame; pairs left untimed (ring full) since the start: {}; one in {}, weighted estimates",
        all as f64 / 1e6 / frames,
        rows.iter().map(|&(_, (n, ..))| n).sum::<u64>() as f64 / frames,
        rows.len(),
        cmds as f64 / frames,
        DROPPED.load(Relaxed),
        pipeline_sample_period()
    );
    let mut by_program: std::collections::HashMap<String, (u64, u64, u64, usize)> = Default::default();
    for (rank, (pipeline, (n, ns, c))) in rows.iter().enumerate() {
        let (lead, names) = named_pipeline(pipeline, &programs);
        let e = by_program.entry(lead).or_default();
        e.0 += n;
        e.1 += ns;
        e.2 += c;
        e.3 += 1;
        if rank < 60 {
            tracing::info!(
                "  card pipeline {:6.2} ms a frame, {:7.1} bindings {:7.1} draws/dispatches a frame: {names} {pipeline}",
                *ns as f64 / 1e6 / frames,
                *n as f64 / frames,
                *c as f64 / frames
            );
        }
    }
    let mut by_program: Vec<_> = by_program.into_iter().collect();
    by_program.sort_by_key(|(_, (_, ns, ..))| std::cmp::Reverse(*ns));
    for (name, (n, ns, c, pipelines)) in by_program.into_iter().take(40) {
        tracing::info!(
            "  card program {:6.2} ms a frame, {:7.1} bindings {:7.1} draws/dispatches a frame, {pipelines} pipelines: {name}",
            ns as f64 / 1e6 / frames,
            n as f64 / frames,
            c as f64 / frames
        );
    }
}

/// [`pixels`]' sums by pipeline, summed by the lead program's name: pixel
/// shader invocations and primitives, largest invocations first.
fn pixels_by_program(
    table: std::collections::HashMap<String, (u64, u64)>,
    programs: &std::collections::HashMap<String, String>,
) -> Vec<(String, (u64, u64))> {
    let mut by: std::collections::HashMap<String, (u64, u64)> = Default::default();
    for (pipeline, (ps, prims)) in table {
        let e = by.entry(named_pipeline(&pipeline, programs).0).or_default();
        e.0 += ps;
        e.1 += prims;
    }
    let mut rows: Vec<_> = by.into_iter().collect();
    rows.sort_by(|a, b| b.1.0.cmp(&a.1.0).then_with(|| a.0.cmp(&b.0)));
    rows
}

/// The `DARNER_CARD_METER_PIXELS=1` table beside [`pipeline_report`]'s, the
/// 40 programs with the most pixel shader invocations.
fn pixel_report(table: std::collections::HashMap<String, (u64, u64)>, frames: f64) {
    const SCREEN: f64 = 2560.0 * 1440.0;
    let programs = PROGRAMS.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    let rows = pixels_by_program(table, &programs);
    let all: u64 = rows.iter().map(|(_, (ps, _))| ps).sum();
    tracing::info!(
        "card pixels over {frames:.0} frames (DARNER_CARD_METER_PIXELS): {:.2} M pixel shader invocations a frame in draw \
         pipelines ({:.2} times a 2560x1440 screen); by program, the most first",
        all as f64 / 1e6 / frames,
        all as f64 / SCREEN / frames
    );
    for (name, (ps, prims)) in rows.into_iter().take(40) {
        tracing::info!(
            "  card pixels {:7.3} M a frame ({:5.2} screens), {:8.1} k primitives rasterized a frame: {name}",
            ps as f64 / 1e6 / frames,
            ps as f64 / SCREEN / frames,
            prims as f64 / 1e3 / frames
        );
    }
}

/// [`end`] for one of the title's lists, with what it mostly is: the
/// pipelines it binds (`names`, in order, as the list keeps them). Every
/// 256 frames the card's time is logged by that name: which of the title's
/// passes the card's time goes to, in a run like any other (the timing run
/// that names every command sends each list alone and needs the
/// device-removed notes).
pub(crate) fn end_named(list: &ID3D12GraphicsCommandList, span: Span, names: &std::collections::BTreeSet<String>) {
    if span.0 == u32::MAX {
        return;
    }
    end(list, span);
    let name = name_of(names);
    let class = times().then(|| pass_class(names) as u8);
    let mut meter = METER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(Some(m)) = meter.as_mut() {
        m.names.insert(span.0, name);
        if let Some(class) = class {
            m.classes.insert(span.0, class);
        }
    }
}

/// A list's name in the table: how many pipelines it binds and the first
/// two of them (the set is in the order of the names, so a pass has the
/// same name every frame).
fn name_of(names: &std::collections::BTreeSet<String>) -> String {
    let short = |n: &String| n.chars().take(60).collect::<String>();
    let mut first = names.iter();
    match (first.next(), first.next()) {
        (None, _) => "no pipeline (copies, clears, barriers)".to_string(),
        (Some(a), None) => format!("1 pipeline: {}", short(a)),
        (Some(a), Some(b)) => format!("{} pipelines: {} / {}", names.len(), short(a), short(b)),
    }
}

/// `DARNER_CARD_TIMES`'s report of `t`, per frame of its frames.
fn report(t: &Times) {
    let frames = t.frames.max(1) as f64;
    let ms = |us: u64| us as f64 / 1e3 / frames;
    let [sync_us, _, check_us, _, _, _] = totals_since();
    let titled: u64 = t.pass.iter().map(|p| p.0).sum();
    tracing::info!(
        "card times by class, ms per frame over {:.0} frames (DARNER_CARD_TIMES; the card's clock, read a second late): \
         busy {:.1} (the union of every timed list; {:.1} from the first timed list to the last of each read, the rest idle \
         or untimed), title's lists {:.1}, preludes {:.1}, sends and rehash {:.1}, compares {:.1}; inside the title's lists \
         DLSS {:.1}",
        frames,
        ms(t.busy),
        ms(t.spanned),
        ms(titled),
        ms(t.own[Own::Prelude as usize].0),
        ms(sync_us),
        ms(check_us),
        ms(t.own[Own::Dlss as usize].0),
    );
    for (i, name) in PASS_NAMES.iter().enumerate() {
        let (us, n) = t.pass[i];
        tracing::info!("  card times: title's lists, {name}: {:6.2} ms a frame in {:6.1} lists", ms(us), n as f64 / frames);
    }
    for (i, name) in OWN_NAMES.iter().enumerate() {
        if i >= Own::FusionPrefix as usize {
            if !fusion_times() { continue; }
        } else if i >= Own::TitleBarrier as usize {
            if !title_barrier_times() { continue; }
        } else if i >= Own::Clamp as usize && !clamp_times() { continue; }
        let (us, n) = t.own[i];
        tracing::info!("  card times: {name}: {:6.2} ms a frame in {:6.1}", ms(us), n as f64 / frames);
    }
    if clamp_times() {
        tracing::info!(one_in=clamp_sample_period(), untimed=CLAMP_DROPPED.load(Relaxed),
            "argument clamp timings are weighted samples inside title totals; untimed pairs since start");
    }
    if title_barrier_times() {
        tracing::info!(one_in=title_barrier_sample_period(), untimed=TITLE_BARRIER_DROPPED.load(Relaxed),
            "title barrier timings are weighted samples inside title totals; untimed pairs since start");
    }
    if fusion_times() {
        tracing::info!(one_in=fusion_sample_period(),untimed=FUSION_DROPPED.load(Relaxed),
            "mesh fusion timings are weighted samples inside title totals; untimed pairs since start");
    }
}

/// [`TOTALS`] (sync, check, lists: microseconds and lists) since the last
/// [`report`], whatever the frame-rate line took.
fn totals_since() -> [u64; 6] {
    static LAST: Mutex<[u64; 6]> = Mutex::new([0; 6]);
    let (now, _) = totals();
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let out = std::array::from_fn(|i| now[i].saturating_sub(last[i]));
    *last = now;
    out
}

/// Microseconds between two timestamps of a clock of `frequency` ticks a
/// second; 0 if the second is not after the first (a pair the card has not
/// written, or a list that never ran).
fn micros(begin: u64, end: u64, frequency: u64) -> u64 {
    if end <= begin || frequency == 0 {
        return 0;
    }
    ((end - begin) as u128 * 1_000_000 / frequency as u128).min(10_000_000) as u64
}

/// The pairs recorded long enough ago are read and added to the totals the
/// frame-rate line prints ([`line`]). Called once a frame.
pub(crate) fn collect() {
    if !on() {
        return;
    }
    let mut meter = METER.lock().unwrap_or_else(|e| e.into_inner());
    let Some(Some(m)) = meter.as_mut() else {
        return;
    };
    let now = std::time::Instant::now();
    let timing = times();
    let mut spans: Vec<(u64, u64)> = Vec::new();
    // The windows' report, once the meter's lock is let go.
    let mut hot = None;
    while let Some(&(pair, kind, at, weight, _)) = m.pending.front() {
        if now.duration_since(at) < AFTER {
            break;
        }
        m.pending.pop_front();
        // SAFETY: the pair's sixteen bytes of the mapped read-back buffer;
        // the card wrote them long ago or never.
        let (begin, end) = unsafe {
            let p = (m.mapped as *const u64).add(pair as usize * 2);
            (p.read_volatile(), p.add(1).read_volatile())
        };
        if std::mem::replace(&mut m.seen[pair as usize], (begin, end)) == (begin, end) {
            if matches!(kind, Kind::Pipeline) {
                m.cmds.remove(&pair);
                m.names.remove(&pair);
                m.stats_wanted.remove(&pair);
            }
            continue;
        }
        let us = micros(begin, end, m.frequency);
        if timing && !matches!(kind, Kind::Pipeline) && us > 0 {
            spans.push((begin, end));
        }
        match kind {
            Kind::Sync => {
                TOTALS[0].fetch_add(us, Relaxed);
                TOTALS[1].fetch_add(1, Relaxed);
            }
            Kind::Check => {
                TOTALS[2].fetch_add(us, Relaxed);
                TOTALS[3].fetch_add(1, Relaxed);
            }
            Kind::Own(own) => {
                let e = &mut m.times.own[own as usize];
                add_own_sample(e, begin, end, m.frequency, weight);
            }
            Kind::Lists => {
                TOTALS[4].fetch_add(us, Relaxed);
                TOTALS[5].fetch_add(1, Relaxed);
                if let Some(class) = m.classes.remove(&pair) {
                    let e = &mut m.times.pass[usize::from(class).min(4)];
                    e.0 += us;
                    e.1 += 1;
                }
                if let Some(name) = m.names.remove(&pair) {
                    let e = m.by_name.entry(name).or_insert((0, 0));
                    e.0 += 1;
                    e.1 += us;
                }
            }
            Kind::Pipeline => {
                let cmds = m.cmds.remove(&pair).unwrap_or(0);
                let counts = match (m.stats_wanted.remove(&pair), m.stats.as_ref()) {
                    // SAFETY: the place's own bytes of the mapped read-back
                    // buffer, resolved with its timestamps long ago.
                    (true, Some(stats)) => {
                        let read = unsafe {
                            ((stats.2 as *const u8).add(pair as usize * STATS_BYTES as usize)
                                as *const D3D12_QUERY_DATA_PIPELINE_STATISTICS)
                                .read_volatile()
                        };
                        Some(pixel_counts(&read))
                    }
                    _ => None,
                };
                if let Some(name) = m.names.remove(&pair) {
                    if let Some((ps, prims)) = counts {
                        let e = m.pixels_by_pipeline.entry(name.clone()).or_insert((0, 0));
                        e.0 += ps;
                        e.1 += prims;
                    }
                    let e = m.by_pipeline.entry(name).or_insert((0, 0, 0));
                    add_pipeline_sample(e, begin, end, m.frequency, weight, cmds);
                }
            }
        }
    }
    let upto = m.pending.front().map_or_else(crate::queue::presented, |&(.., present)| present);
    READ_UPTO.store(upto, Relaxed);
    if timing {
        let (busy, spanned) = union_ticks(&mut spans);
        m.times.busy += micros(0, busy, m.frequency);
        m.times.spanned += micros(0, spanned, m.frequency);
        m.times.frames += 1;
        if m.times.frames >= 600 {
            let t = std::mem::take(&mut m.times);
            report(&t);
            hot = Some(t.frames as f64);
        }
    }
    m.frames += 1;
    if m.frames >= 256 {
        let frames = m.frames as f64;
        let mut table: Vec<(String, (u64, u64))> = m.by_name.drain().collect();
        table.sort_by_key(|&(_, (_, us))| std::cmp::Reverse(us));
        let all: u64 = table.iter().map(|&(_, (_, us))| us).sum();
        tracing::info!(
            "card time of the title's lists by what they bind, per frame over {} frames: {:.1} ms in {:.0} lists of {} kinds; the largest follow",
            m.frames,
            all as f64 / 1e3 / frames,
            table.iter().map(|&(_, (n, _))| n).sum::<u64>() as f64 / frames,
            table.len()
        );
        for (name, (n, us)) in table.into_iter().take(24) {
            tracing::info!("  card {:6.2} ms a frame in {:5.1} lists: {name}", us as f64 / 1e3 / frames, n as f64 / frames);
        }
        m.frames = 0;
    }
    if pipelines() {
        m.pipe_frames += 1;
        if m.pipe_frames >= 600 {
            let frames = m.pipe_frames as f64;
            pipeline_report(std::mem::take(&mut m.by_pipeline), frames);
            if pixels() {
                pixel_report(std::mem::take(&mut m.pixels_by_pipeline), frames);
            }
            m.pipe_frames = 0;
        }
    }
    drop(meter);
    if let Some(frames) = hot {
        crate::shadow::hot_windows_report(frames);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weighted_pipeline_samples_keep_fractional_time_and_command_counts() {
        let mut total = (0, 0, 0);
        add_pipeline_sample(&mut total, 7, 12, 10_000_000, 8, 3);
        assert_eq!(total, (8, 4_000, 24));
        add_pipeline_sample(&mut total, 3, 13, 5_000_000, 1, 2);
        assert_eq!(total, (9, 6_000, 26));
        add_pipeline_sample(&mut total, 13, 3, 5_000_000, 4, 1);
        add_pipeline_sample(&mut total, 3, 13, 0, 4, 1);
        assert_eq!(total, (17, 6_000, 34));
        let mut near_limit = (u64::MAX - 1, u64::MAX - 1, u64::MAX - 1);
        add_pipeline_sample(&mut near_limit, 1, 11, 1, 8, 3);
        assert_eq!(near_limit, (u64::MAX, u64::MAX, u64::MAX));
        let mut own = (0,0);
        add_own_sample(&mut own, 7,12,10_000_000,8);
        assert_eq!(own,(4,8),"weight before rounding a sub-microsecond interval");
        add_own_sample(&mut own, 12,7,10_000_000,8);
        assert_eq!(own,(4,16));
    }

    #[cfg(any(feature = "diagnostics", feature = "gpu-validation"))]
    #[test]
    #[ignore = "isolated WARP/debug process: CARD_METER_PIPELINES=1, CARD_METER_SAMPLE=8, LATE_WAIT=0 (DARNER_ prefix)"]
    fn sampled_pipeline_pairs_retain_their_weights_through_resolution() {
        use windows::core::{Interface, s};
        use windows::Win32::Graphics::Dxgi::*;
        assert!(crate::switch::on("DARNER_D3D12_WARP"));
        assert!(crate::switch::on("DARNER_D3D12_DEBUG") && crate::switch::on("DARNER_D3D12_ERROR_ABORT") && pipelines());
        assert!(!crate::host::late());
        assert_eq!(pipeline_sample_period(), 8);
        if clamp_times() { assert!(times()); assert_eq!(clamp_sample_period(),8); }
        if title_barrier_times() { assert!(times()); assert_eq!(title_barrier_sample_period(),8); }
        if fusion_times() { assert!(times()); assert_eq!(fusion_sample_period(),8); }
        let host = crate::host::host().expect("software host required");
        let _: ID3D12InfoQueue = host.device.cast().expect("validation required");
        // SAFETY: read-only adapter query before synthetic commands.
        unsafe {
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
            let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(host.device.GetAdapterLuid()).unwrap();
            assert_ne!(adapter.GetDesc1().unwrap().Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32, 0);
        }
        let code = crate::host::compile(
            "[RootSignature(\"\")] [numthreads(1,1,1)] void main() {}",s!("main"),s!("cs_5_1"),
        ).unwrap();
        let mut picked = Vec::new();
        let mut own_picked = Vec::new();
        let fusion_kinds=[Own::FusionPrefix,Own::FusionEnabled,Own::FusionDisabled];
        let mut fusion_picked:[Vec<u32>;3]=Default::default();
        let barrier_kinds = [Own::TitleBarrier, Own::TitleSync, Own::TitleGroups];
        let mut barrier_picked: [Vec<u32>; 3] = Default::default();
        let mut recorded_barriers = 0;
        // SAFETY: synthetic code and objects remain alive until synchronous
        // completion; every selected query pair ends on the same open list.
        unsafe {
            let root: ID3D12RootSignature = host.device.CreateRootSignature(0, &code).unwrap();
            let pso: ID3D12PipelineState = host.device.CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature:std::mem::transmute_copy(&root),
                CS:D3D12_SHADER_BYTECODE {pShaderBytecode:code.as_ptr().cast(),BytecodeLength:code.len()},
                ..Default::default()
            }).unwrap();
            let list = host.new_list().unwrap();
            list.list.SetComputeRootSignature(&root);
            list.list.SetPipelineState(&pso);
            for _ in 0..512 {
                let span = begin_named(&list.list, "synthetic sampled");
                let own = begin_clamp(&list.list, Own::BatchClamp);
                let fusion_spans=fusion_kinds.map(|kind|begin_fusion(&list.list,kind));
                list.list.Dispatch(1,1,1);
                for (i,span) in fusion_spans.into_iter().enumerate() {
                    end(&list.list,span);
                    if span.raw()!=u32::MAX {fusion_picked[i].push(span.raw());}
                }
                end(&list.list, own);
                end_pipeline(&list.list, span, 1);
                if span.raw() != u32::MAX { picked.push(span.raw()); }
                if own.raw() != u32::MAX { own_picked.push(own.raw()); }
                for kind in barrier_kinds {
                    record_title_barrier(&list.list, kind, || {
                        list.list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                            Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                                UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::ManuallyDrop::new(None) }),
                            },
                            ..Default::default()
                        }]);
                        recorded_barriers += 1;
                    });
                }
            }
            assert_eq!(recorded_barriers,512*3,"sampling must not omit or repeat commands");
            assert!(!picked.is_empty() && picked.len() < 512);
            {
                let meter = METER.lock().unwrap();
                let meter = meter.as_ref().unwrap().as_ref().unwrap();
                for pair in &picked {
                    assert_eq!(meter.pending.iter().find(|p| p.0 == *pair).unwrap().3, 8);
                }
                assert_eq!(DROPPED.load(Relaxed), 0);
                for pair in &own_picked { assert_eq!(meter.pending.iter().find(|p|p.0==*pair).unwrap().3,8); }
                assert_eq!(CLAMP_DROPPED.load(Relaxed),0);
                for picked in &fusion_picked {
                    for pair in picked {assert_eq!(meter.pending.iter().find(|p|p.0==*pair).unwrap().3,8);}
                }
                assert_eq!(FUSION_DROPPED.load(Relaxed),0);
                for (i, kind) in barrier_kinds.iter().enumerate() {
                    for &(pair, entry, _, weight, _) in &meter.pending {
                        if matches!(entry, Kind::Own(o) if o == *kind) {
                            assert_eq!(weight,8);
                            barrier_picked[i].push(pair);
                        }
                    }
                }
                assert_eq!(TITLE_BARRIER_DROPPED.load(Relaxed),0);
            }
            list.close();
            assert_eq!(host.log_messages(), None);
            host.execute(&[&list]);
            assert_eq!(host.log_messages(), None);
        }
        std::thread::sleep(AFTER + std::time::Duration::from_millis(100));
        collect();
        let meter = METER.lock().unwrap();
        let meter = meter.as_ref().unwrap().as_ref().unwrap();
        assert_eq!(meter.by_pipeline.get("synthetic sampled").unwrap().0, picked.len() as u64 * 8);
        assert_eq!(meter.by_pipeline.get("synthetic sampled").unwrap().2, picked.len() as u64 * 8);
        assert!(picked.iter().all(|pair| !meter.pending.iter().any(|p| p.0 == *pair)));
        if clamp_times() {
            assert!(!own_picked.is_empty() && own_picked.len()<512);
            assert_eq!(meter.times.own[Own::BatchClamp as usize].1,own_picked.len() as u64*8);
            assert!(own_picked.iter().all(|pair|!meter.pending.iter().any(|p|p.0==*pair)));
            eprintln!("sampled own pairs: {}, weight8 verified after software completion",own_picked.len());
        }
        for (kind, pairs) in barrier_kinds.iter().zip(&barrier_picked) {
            if title_barrier_times() {
                assert!(!pairs.is_empty() && pairs.len()<512);
                assert_eq!(meter.times.own[*kind as usize].1,pairs.len() as u64*8);
                assert!(pairs.iter().all(|pair|!meter.pending.iter().any(|p|p.0==*pair)));
            } else { assert!(pairs.is_empty()); }
        }
        eprintln!("title barrier samples: {:?}; {recorded_barriers} actual commands",barrier_picked.map(|p|p.len()));
        for (kind,pairs) in fusion_kinds.iter().zip(&fusion_picked) {
            if fusion_times() {
                assert!(!pairs.is_empty() && pairs.len()<512);
                assert_eq!(meter.times.own[*kind as usize].1,pairs.len() as u64*8);
                assert!(pairs.iter().all(|pair|!meter.pending.iter().any(|p|p.0==*pair)));
            } else {assert!(pairs.is_empty());}
        }
        eprintln!("fusion timing samples: {:?}; weights and completed resolution verified",fusion_picked.map(|p|p.len()));
    }

    #[test]
    fn a_program_is_named_as_the_title_wrapped_it() {
        let mut bytes = b"\0junk\0CS_ShadowRenderTiledCascades_1a2b3c4d_Wrapped\0more".to_vec();
        assert_eq!(program_name(&bytes).as_deref(), Some("CS_ShadowRenderTiledCascades"));
        bytes = b"x PS_HeatHaze_Wrapped".to_vec();
        assert_eq!(program_name(&bytes).as_deref(), Some("PS_HeatHaze"));
        assert_eq!(program_name(b"no name here"), None);
        let programs: std::collections::HashMap<String, String> = [
            ("aa".to_string(), "MS_VS_TransformD".to_string()),
            ("bb".to_string(), "PS_DeferredTextured".to_string()),
            ("cc".to_string(), "CS_SkyView".to_string()),
        ]
        .into();
        assert_eq!(
            named_pipeline("[mesh aa, pixel bb-mask]", &programs),
            ("PS_DeferredTextured".to_string(), "PS_DeferredTextured + MS_VS_TransformD".to_string())
        );
        assert_eq!(named_pipeline("[compute cc]", &programs), ("CS_SkyView".to_string(), "CS_SkyView".to_string()));
        assert_eq!(named_pipeline("[vertex dd]", &programs).0, "?");
    }

    #[test]
    fn pixels_are_summed_by_the_lead_program() {
        let programs: std::collections::HashMap<String, String> = [
            ("aa".to_string(), "MS_VS_TransformD".to_string()),
            ("bb".to_string(), "PS_DeferredTextured".to_string()),
            ("cc".to_string(), "PS_AlphaPrepass".to_string()),
        ]
        .into();
        let table: std::collections::HashMap<String, (u64, u64)> = [
            ("[mesh aa, pixel bb]".to_string(), (100, 10)),
            ("[mesh aa, pixel bb-mask]".to_string(), (50, 5)),
            ("[mesh aa, pixel cc]".to_string(), (120, 7)),
        ]
        .into();
        assert_eq!(
            pixels_by_program(table, &programs),
            vec![("PS_DeferredTextured".to_string(), (150, 15)), ("PS_AlphaPrepass".to_string(), (120, 7))]
        );
        let s = D3D12_QUERY_DATA_PIPELINE_STATISTICS { PSInvocations: 9, CPrimitives: 4, CInvocations: 6, ..Default::default() };
        assert_eq!(pixel_counts(&s), (9, 4));
        assert_eq!(STATS_BYTES, 88);
    }

    #[test]
    fn a_list_is_named_by_the_pipelines_it_binds() {
        let mut names = std::collections::BTreeSet::new();
        assert_eq!(name_of(&names), "no pipeline (copies, clears, barriers)");
        names.insert("compute CS_Blur".to_string());
        assert_eq!(name_of(&names), "1 pipeline: compute CS_Blur");
        names.insert("mesh VS_A, pixel PS_B".to_string());
        names.insert("a".repeat(100));
        assert_eq!(name_of(&names), format!("3 pipelines: {} / compute CS_Blur", "a".repeat(60)));
    }

    #[test]
    fn title_lists_are_classed_by_what_they_bind() {
        let set = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(pass_class(&set(&[])), 4);
        assert_eq!(pass_class(&set(&["[compute 3b47]", "[compute 9146]"])), 0);
        assert_eq!(pass_class(&set(&["[vertex 1d7b, pixel 2b4c]"])), 1);
        assert_eq!(pass_class(&set(&["[mesh 090e, pixel 823f]", "[vertex 1d7b, pixel 2b4c]"])), 2);
        assert_eq!(pass_class(&set(&["[compute 5c62]", "[mesh 04b9, pixel 1af4]"])), 3);
        assert_eq!(pass_class(&set(&["[compute 5c62]", "[vertex 1d7b, pixel 2b4c]"])), 3);
    }

    #[test]
    fn the_union_counts_overlaps_once() {
        let mut none: Vec<(u64, u64)> = Vec::new();
        assert_eq!(union_ticks(&mut none), (0, 0));
        // Apart, touching, nested, overlapping; a pair never written (0 long) left out.
        let mut spans = vec![(50, 60), (0, 10), (10, 20), (12, 15), (18, 30), (70, 70)];
        assert_eq!(union_ticks(&mut spans), (40, 60));
        let mut one = vec![(5, 9)];
        assert_eq!(union_ticks(&mut one), (4, 4));
    }

    #[test]
    fn a_pairs_length_is_in_microseconds_of_the_queues_clock() {
        assert_eq!(micros(1_000, 11_000, 10_000_000), 1_000);
        assert_eq!(micros(0, 25_000_000, 25_000_000), 1_000_000);
        // Not written, or the wrong way round: nothing.
        assert_eq!(micros(5, 5, 1_000), 0);
        assert_eq!(micros(9, 5, 1_000), 0);
        assert_eq!(micros(1, 2, 0), 0);
        // A stale second stamp from the ring's last round cannot add hours.
        assert_eq!(micros(1, u64::MAX, 1), 10_000_000);
    }
}

//! Observe format-alias copies and write-capable bindings before sharing storage.
//! The December 2026 direct-copy check removed an intermediate buffer while
//! preserving bits, but a shared texture is a different change: `texture::alias`
//! restores a source's write state because a draw can also write that source.
//! This census records real copy operations and UAV/RT/depth bindings in the
//! same State::bind scope, including writes encountered after the alias read.
//! It does not alter descriptors, resource states, copies or execution order.
//!
//! `DARNER_ALIAS_OVERLAP=1` observes 256 frames starting at
//! `DARNER_ALIAS_OVERLAP_FRAME` (default 0), then reports once. It is off by
//! default. Bounds: four nested observed bindings, 128 write resources and
//! 64 copy events per binding, 256 aggregate rows, pipeline names <=512 bytes.
//! Nested scopes restore their parent; abandoned/failed bindings are counted.
//! No resource contents, addresses or pointers are logged, nor queried anew.
//!
//! An observed overlap is evidence against blindly sharing storage. Absence
//! of an overlap is NOT a safety proof: write-capable bindings are conservative,
//! dynamic descriptor accesses may not all pass through readable(), table-cache
//! hits need not revisit them, and whole-resource observations do not resolve
//! subresources or shader control flow. Timing this instrumented run is not a
//! performance comparison. Unknown/overflowed observations are explicit.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_DESC;

const FRAMES: u64 = 256;
const WRITES: usize = 128;
const COPIES: usize = 64;
const ROWS: usize = 256;
const RT: u8 = 1;
const UAV: u8 = 2;
const DEPTH: u8 = 4;

fn on() -> bool { crate::asked_for!("DARNER_ALIAS_OVERLAP") }
fn first() -> u64 {
    static FIRST: OnceLock<u64> = OnceLock::new();
    *FIRST.get_or_init(|| std::env::var("DARNER_ALIAS_OVERLAP_FRAME").ok()
        .and_then(|s| s.parse::<u64>().ok()).unwrap_or(0).min(u64::MAX - FRAMES))
}
fn selected(frame: u64) -> bool { (first()..first() + FRAMES).contains(&frame) }

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Shape { from: i32, to: i32, dimension: i32, width: u64, height: u32, depth: u16, mips: u16 }
struct Copy { source: usize, alias: usize, parts: u64, shape: Shape }
struct Sample {
    name: String, compute: bool, writes: BTreeMap<usize, u8>, copies: Vec<Copy>,
    omitted: u64, completed: bool,
}
impl Sample {
    fn new(name: &str, compute: bool) -> Self {
        Self { name: name.to_owned(), compute, writes: BTreeMap::new(), copies: Vec::new(), omitted: 0, completed: false }
    }
    fn write(&mut self, resource: usize, kind: u8) {
        if resource == 0 { return; }
        if let Some(w) = self.writes.get_mut(&resource) { *w |= kind; }
        else if self.writes.len() < WRITES { self.writes.insert(resource, kind); }
        else { self.omitted += 1; }
    }
    fn copy(&mut self, copy: Copy) {
        if self.copies.len() < COPIES { self.copies.push(copy); }
        else { self.omitted += 1; }
    }
}

#[derive(Default)]
struct Current { sample: Option<Sample>, depth: usize }
thread_local! { static CURRENT: RefCell<Current> = RefCell::new(Current::default()); }

pub(super) struct Scope { previous: Option<Sample>, entered: bool }
impl Scope {
    fn enter(sample: Option<Sample>) -> Self {
        CURRENT.with_borrow_mut(|c| {
            c.depth += 1;
            let sample = if c.depth <= 4 { sample } else { None };
            Self { previous: std::mem::replace(&mut c.sample, sample), entered: true }
        })
    }
    pub(super) fn complete(&mut self) {
        if self.entered { CURRENT.with_borrow_mut(|c| { if let Some(s) = &mut c.sample { s.completed = true; } }); }
    }
    fn take(&mut self) -> Option<Sample> {
        if !self.entered { return None; }
        self.entered = false;
        CURRENT.with_borrow_mut(|c| {
            c.depth -= 1;
            std::mem::replace(&mut c.sample, self.previous.take())
        })
    }
}
impl Drop for Scope {
    fn drop(&mut self) {
        if let Some(s) = self.take() { totals().lock().unwrap_or_else(|e| e.into_inner()).add(s); }
    }
}

pub(super) fn begin(name: &str, compute: bool, targets: &[usize], depth: Option<usize>) -> Scope {
    if !on() { return Scope { previous: None, entered: false }; }
    let sample = if selected(crate::frame::current()) && name.len() <= 512 {
        let mut s = Sample::new(name, compute);
        if !compute {
            for &target in targets { s.write(target, RT); }
            if let Some(depth) = depth { s.write(depth, DEPTH); }
        }
        Some(s)
    } else { None };
    Scope::enter(sample)
}

pub(super) fn unordered(resource: usize) {
    if on() { CURRENT.with_borrow_mut(|c| { if let Some(s) = &mut c.sample { s.write(resource, UAV); } }); }
}

static UNSCOPED: AtomicU64 = AtomicU64::new(0);
pub(crate) fn copied(source: usize, alias: usize, desc: &D3D12_RESOURCE_DESC, to: i32, parts: usize) {
    if !on() { return; }
    CURRENT.with_borrow_mut(|c| {
        if let Some(s) = &mut c.sample {
            s.copy(Copy { source, alias, parts: parts as u64, shape: Shape { from: desc.Format.0, to,
                dimension: desc.Dimension.0, width: desc.Width, height: desc.Height,
                depth: desc.DepthOrArraySize, mips: desc.MipLevels } });
        } else if selected(crate::frame::current()) { UNSCOPED.fetch_add(1, Relaxed); }
    });
}

#[derive(Default)]
struct Counts {
    copies: u64, parts: u64, source_rt: u64, source_uav: u64, source_depth: u64,
    source_write: u64, alias_write: u64, incomplete: u64, failed_bind: u64,
}
impl Counts {
    fn add(&mut self, copy: &Copy, sample: &Sample) {
        let source = sample.writes.get(&copy.source).copied().unwrap_or(0);
        self.copies += 1; self.parts += copy.parts;
        self.source_rt += u64::from(source & RT != 0);
        self.source_uav += u64::from(source & UAV != 0);
        self.source_depth += u64::from(source & DEPTH != 0);
        self.source_write += u64::from(source != 0);
        self.alias_write += u64::from(sample.writes.contains_key(&copy.alias));
        self.incomplete += u64::from(sample.omitted != 0);
        self.failed_bind += u64::from(!sample.completed);
    }
}
#[derive(Default)]
struct Totals {
    rows: BTreeMap<(String, bool, Shape), Counts>, omitted: u64, bindings: u64,
    completed: u64, reported: bool,
}
impl Totals {
    fn add(&mut self, s: Sample) {
        if self.reported { return; }
        self.bindings += 1; self.completed += u64::from(s.completed); self.omitted += s.omitted;
        for copy in &s.copies {
            let key = (s.name.clone(), s.compute, copy.shape);
            if !self.rows.contains_key(&key) && self.rows.len() == ROWS { self.omitted += 1; continue; }
            self.rows.entry(key).or_default().add(copy, &s);
        }
    }
}
static TOTALS: OnceLock<Mutex<Totals>> = OnceLock::new();
fn totals() -> &'static Mutex<Totals> { TOTALS.get_or_init(|| Mutex::new(Totals::default())) }

pub(crate) fn frame(frame: u64) {
    if !on() || frame < first() + FRAMES { return; }
    let rows = {
        let mut t = totals().lock().unwrap_or_else(|e| e.into_inner());
        if t.reported { return; }
        t.reported = true;
        tracing::info!(first = first(), frames = FRAMES, bindings = t.bindings, completed = t.completed,
            omitted = t.omitted, unscoped = UNSCOPED.load(Relaxed), rows = t.rows.len(),
            "alias overlap census (observations only; absence is not proof of safe storage sharing)");
        std::mem::take(&mut t.rows)
    };
    for ((pipeline, compute, shape), n) in rows {
        tracing::info!(pipeline, compute, from = shape.from, to = shape.to, dimension = shape.dimension,
            width = shape.width, height = shape.height, depth = shape.depth, mips = shape.mips,
            copies = n.copies, parts = n.parts, source_rt = n.source_rt, source_uav = n.source_uav,
            source_depth = n.source_depth, source_write = n.source_write, alias_write = n.alias_write,
            incomplete = n.incomplete, failed_bind = n.failed_bind,
            "alias overlap row (write-capable bindings, whole-resource IDs; no subresource proof)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn copy(source: usize, alias: usize) -> Copy {
        Copy { source, alias, parts: 3, shape: Shape { from: 42, to: 67, dimension: 3, width: 16, height: 8, depth: 1, mips: 3 } }
    }
    #[test]
    fn a_write_seen_after_the_copy_is_still_an_overlap() {
        let mut sample = Sample::new("synthetic", true);
        sample.copy(copy(1, 2)); sample.write(1, UAV); sample.write(2, RT); sample.completed = true;
        let mut total = Totals::default(); total.add(sample);
        let n = total.rows.values().next().unwrap();
        assert_eq!((n.copies, n.parts, n.source_write, n.source_uav, n.alias_write, n.failed_bind), (1, 3, 1, 1, 1, 0));
    }
    #[test]
    fn overflow_and_abandoned_bindings_never_look_like_complete_observations() {
        let mut sample = Sample::new("synthetic", true);
        for r in 1..=WRITES { sample.write(r, UAV); }
        sample.write(WRITES + 1, UAV);
        for _ in 0..=COPIES { sample.copy(copy(WRITES + 1, WRITES + 2)); }
        assert_eq!((sample.writes.len(), sample.copies.len(), sample.omitted), (WRITES, COPIES, 2));
        let mut total = Totals::default(); total.add(sample);
        let n = total.rows.values().next().unwrap();
        assert_eq!((n.source_write, n.incomplete, n.failed_bind), (0, COPIES as u64, COPIES as u64));
        assert_eq!(total.omitted, 2);
    }
    #[test]
    fn nested_and_inactive_scopes_restore_the_parent_without_mixing_writes() {
        let mut outer = Scope::enter(Some(Sample::new("outer", false)));
        CURRENT.with_borrow_mut(|c| c.sample.as_mut().unwrap().write(10, RT));
        let mut inner = Scope::enter(Some(Sample::new("inner", true)));
        CURRENT.with_borrow_mut(|c| c.sample.as_mut().unwrap().write(20, UAV));
        inner.complete(); let inner = inner.take().unwrap();
        assert!(inner.completed); assert!(!inner.writes.contains_key(&10));
        let mut inactive = Scope::enter(None); assert!(inactive.take().is_none());
        let outer = outer.take().unwrap();
        assert!(outer.writes.contains_key(&10)); assert!(!outer.writes.contains_key(&20));
        assert!(!outer.completed);
        CURRENT.with_borrow(|c| { assert_eq!(c.depth, 0); assert!(c.sample.is_none()); });
    }
}

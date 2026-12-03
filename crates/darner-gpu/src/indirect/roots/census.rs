//! Pixel-root compatibility of mesh groups the existing recorder already joins.
//! The saved Ada trace spends substantial time in mesh drawing with low SM
//! activity. Earlier root-record grouping reduced API calls without an FPS
//! gain; it still executes separate hardware draws. Before considering a
//! different GPU batching design, count whether those groups keep every
//! pixel-visible root constant equal. Fixed root bindings and command/resource
//! boundaries remain governed by the existing joining checks.
//!
//! `DARNER_MESH_ROOT_CENSUS=1` with `DARNER_INDIRECT_ROOTS=1` observes only:
//! no command is reordered, merged differently or omitted. ALL-visible constants
//! are conservatively treated as pixel inputs. Pixel and depth-only pipelines
//! are counted separately. Whole-group equality may miss compatible subgroups.
//! Equality is NOT proof that fusion is legal: pixel wave operations, primitive
//! ordering, group IDs, GPU argument bounds and output limits still need proof.
//! No root values, addresses or shader bytes are logged. Counts describe CPU
//! recordings, not GPU duration, eliminated work or a performance improvement.

use std::sync::Mutex;

pub(super) fn on() -> bool { crate::asked_for!("DARNER_MESH_ROOT_CENSUS") }

pub(super) fn same_words(mask: u64, before: &[u32; 64], after: &[u32; 64]) -> bool {
    let mut remaining = mask;
    while remaining != 0 {
        let index = remaining.trailing_zeros() as usize;
        if before[index] != after[index] { return false; }
        remaining &= remaining - 1;
    }
    true
}

#[derive(Clone, Copy, Default)]
struct Row {
    groups: u64, records: u64, singles: u64, multi: u64,
    equal_groups: u64, equal_records: u64, largest: u32,
}
impl Row {
    const fn new() -> Self {
        Self { groups: 0, records: 0, singles: 0, multi: 0,
            equal_groups: 0, equal_records: 0, largest: 0 }
    }
    fn add(&mut self, records: u32, equal: bool) {
        self.groups += 1;
        self.records += u64::from(records);
        self.largest = self.largest.max(records);
        if records == 1 { self.singles += 1; }
        else {
            self.multi += 1;
            if equal { self.equal_groups += 1; self.equal_records += u64::from(records); }
        }
    }
}
static ROWS: Mutex<[Row; 2]> = Mutex::new([Row::new(); 2]);

pub(super) fn recorded(records: u32, pixel: bool, equal: bool) {
    if !on() || records == 0 { return; }
    ROWS.lock().unwrap_or_else(|e| e.into_inner())[usize::from(pixel)].add(records, equal);
}

pub(super) fn line(frames: f64) {
    if !on() { return; }
    let rows = std::mem::take(&mut *ROWS.lock().unwrap_or_else(|e| e.into_inner()));
    for (pixel, row) in rows.into_iter().enumerate() {
        if row.groups == 0 { continue; }
        tracing::info!(pixel_shader = pixel != 0, frames,
            groups = row.groups, records = row.records, singles = row.singles,
            multi_groups = row.multi, equal_pixel_groups = row.equal_groups,
            equal_pixel_records = row.equal_records, largest_group = row.largest,
            "mesh root compatibility census (recorded groups, not fusion safety or GPU cost)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pixel_visible_words_constrain_compatibility_including_word_63() {
        let before = [0; 64];
        let mut after = before;
        after[4] = 7;
        assert!(same_words((1 << 3) | (1 << 63), &before, &after));
        after[63] = 9;
        assert!(!same_words((1 << 3) | (1 << 63), &before, &after));
        assert!(same_words(0, &before, &after));
        assert!(!same_words(u64::MAX, &before, &after));
    }

    #[test]
    fn singles_do_not_inflate_multi_record_compatibility() {
        let mut row = Row::new();
        row.add(1, true);
        row.add(5, true);
        row.add(7, false);
        assert_eq!((row.groups, row.records, row.singles, row.multi), (3, 13, 1, 2));
        assert_eq!((row.equal_groups, row.equal_records, row.largest), (1, 5, 7));
    }
}

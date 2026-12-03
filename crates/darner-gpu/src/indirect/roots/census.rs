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
//! are counted separately. Both whole-group equality and contiguous matching
//! subruns are counted: one changed pixel value must not hide useful subruns.
//! Subruns end at every existing group boundary; singleton runs do not count.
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
struct Runs { groups: u32, records: u32, largest: u32 }
impl Runs {
    fn add(&mut self, records: u32) {
        if records >= 2 {
            self.groups += 1;
            self.records += records;
            self.largest = self.largest.max(records);
        }
    }
}

/// Carried with the last root snapshot, never across a recording boundary.
#[derive(Clone, Copy)]
pub(super) struct Sequence { records: u32, current: u32, whole_equal: bool, completed: Runs }
impl Sequence {
    pub(super) const fn new() -> Self {
        Self { records: 1, current: 1, whole_equal: true,
            completed: Runs { groups: 0, records: 0, largest: 0 } }
    }
    pub(super) fn continued(mut self, same: bool) -> Self {
        self.records += 1;
        if same { self.current += 1; }
        else {
            self.completed.add(self.current);
            self.current = 1;
            self.whole_equal = false;
        }
        self
    }
    fn finish(self) -> Runs {
        let mut runs = self.completed;
        runs.add(self.current);
        runs
    }
}

#[derive(Clone, Copy, Default)]
struct Row {
    groups: u64, records: u64, singles: u64, multi: u64,
    equal_groups: u64, equal_records: u64, largest: u32,
    subgroups: u64, subrecords: u64, largest_subrun: u32, invalid: u64,
}
impl Row {
    const fn new() -> Self {
        Self { groups: 0, records: 0, singles: 0, multi: 0,
            equal_groups: 0, equal_records: 0, largest: 0,
            subgroups: 0, subrecords: 0, largest_subrun: 0, invalid: 0 }
    }
    fn add(&mut self, records: u32, sequence: Sequence) {
        self.groups += 1;
        self.records += u64::from(records);
        self.largest = self.largest.max(records);
        if records == 1 { self.singles += 1; }
        else {
            self.multi += 1;
        }
        if sequence.records != records { self.invalid += 1; return; }
        if records >= 2 && sequence.whole_equal {
            self.equal_groups += 1;
            self.equal_records += u64::from(records);
        }
        let runs = sequence.finish();
        self.subgroups += u64::from(runs.groups);
        self.subrecords += u64::from(runs.records);
        self.largest_subrun = self.largest_subrun.max(runs.largest);
    }
}
static ROWS: Mutex<[Row; 2]> = Mutex::new([Row::new(); 2]);

pub(super) fn recorded(records: u32, pixel: bool, sequence: Sequence) {
    if !on() || records == 0 { return; }
    ROWS.lock().unwrap_or_else(|e| e.into_inner())[usize::from(pixel)].add(records, sequence);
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
            equal_subrun_groups = row.subgroups, equal_subrun_records = row.subrecords,
            largest_equal_subrun = row.largest_subrun, invalid_groups = row.invalid,
            "mesh root compatibility census (recorded groups, not fusion safety or GPU cost)");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sequence(values: &[u32]) -> Sequence {
        assert!(!values.is_empty());
        values.windows(2).fold(Sequence::new(), |state, pair| state.continued(pair[0] == pair[1]))
    }

    #[test]
    fn mixed_groups_keep_each_contiguous_equal_run_including_the_tail() {
        let s = sequence(&[1, 1, 2, 2, 2, 1, 1]);
        assert_eq!(s.records, 7);
        assert!(!s.whole_equal);
        let runs = s.finish();
        assert_eq!((runs.groups, runs.records, runs.largest), (3, 7, 3));
        let separate = sequence(&[1, 2, 1]).finish();
        assert_eq!((separate.groups, separate.records, separate.largest), (0, 0, 0));
    }

    #[test]
    fn separate_recording_boundaries_never_join_equal_singletons() {
        let mut row = Row::new();
        row.add(1, sequence(&[7]));
        row.add(1, sequence(&[7]));
        assert_eq!((row.subgroups, row.subrecords, row.largest_subrun), (0, 0, 0));
        row.add(3, sequence(&[7, 7, 7]));
        assert_eq!((row.subgroups, row.subrecords, row.largest_subrun), (1, 3, 3));
    }

    #[test]
    fn incomplete_observations_are_reported_without_inventing_compatible_records() {
        let mut row = Row::new();
        row.add(3, sequence(&[1, 1]));
        assert_eq!((row.groups, row.records, row.invalid), (1, 3, 1));
        assert_eq!((row.equal_groups, row.equal_records, row.subgroups, row.subrecords), (0, 0, 0, 0));
    }

    #[test]
    fn only_pixel_visible_words_constrain_compatibility_including_word_63() {
        let before = [0; 64];
        let mut after = before;
        after[4] = 7;
        let mask = (1 << 3) | (1 << 63);
        let state = Sequence::new().continued(same_words(mask, &before, &after));
        assert!(same_words(mask, &before, &after));
        after[4] = 8;
        let state = state.continued(same_words(mask, &before, &after));
        assert!(state.whole_equal);
        let runs = state.finish();
        assert_eq!((runs.groups, runs.records, runs.largest), (1, 3, 3));
        after[63] = 9;
        assert!(!same_words(mask, &before, &after));
        assert!(same_words(0, &before, &after));
        assert!(!same_words(u64::MAX, &before, &after));
    }

    #[test]
    fn singles_do_not_inflate_multi_record_compatibility() {
        let mut row = Row::new();
        row.add(1, sequence(&[1]));
        row.add(5, sequence(&[1; 5]));
        row.add(7, sequence(&[1, 1, 2, 2, 2, 1, 1]));
        assert_eq!((row.groups, row.records, row.singles, row.multi), (3, 13, 1, 2));
        assert_eq!((row.equal_groups, row.equal_records, row.largest), (1, 5, 7));
        assert_eq!((row.subgroups, row.subrecords, row.largest_subrun, row.invalid), (4, 12, 5, 0));
    }
}

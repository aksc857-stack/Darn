//! Incremental host-copy span tracking for heap buffer sweeps.
//!
//! Avoids rebuilding an 80k-entry `ByCopy` table on every `heap_buffers` pass by
//! linking each active heap slot into two intrusive doubly-linked lists: one for
//! its copy span (`CopySpan<T>`) and one for its `HEAP_ROUND` sweep slice.

use std::sync::Arc;

const NONE: u32 = u32::MAX;
pub(crate) const PARTS: usize = super::HEAP_ROUND as usize;

#[derive(Clone, Copy)]
struct Member {
    from: u64,
    to: u64,
    copy_idx: u32,
    part_prev: u32,
    part_next: u32,
    copy_prev: u32,
    copy_next: u32,
}

impl Member {
    const EMPTY: Self = Self {
        from: 0,
        to: 0,
        copy_idx: NONE,
        part_prev: NONE,
        part_next: NONE,
        copy_prev: NONE,
        copy_next: NONE,
    };
}

struct CopySpan<T> {
    copy: Arc<T>,
    head: u32,
    from: u64,
    to: u64,
    dirty: bool,
    active_idx: u32,
}

/// Host-copy and covered byte range per active descriptor slot, aggregated
/// incrementally into one `[from, to]` span per distinct `Arc<T>`.
pub(crate) struct IndexedSweep<T> {
    members: Vec<Member>,
    part_heads: [u32; PARTS],
    by_ptr: crate::host::ByCopy<u32>,
    copies: Vec<Option<CopySpan<T>>>,
    free_copies: Vec<u32>,
    active_copies: Vec<u32>,
    dirty_copies: Vec<u32>,
    views: u32,
}

impl<T> Default for IndexedSweep<T> {
    fn default() -> Self {
        Self {
            members: Vec::new(),
            part_heads: [NONE; PARTS],
            by_ptr: Default::default(),
            copies: Vec::new(),
            free_copies: Vec::new(),
            active_copies: Vec::new(),
            dirty_copies: Vec::new(),
            views: 0,
        }
    }
}

impl<T> IndexedSweep<T> {
    pub(crate) fn clear(&mut self) {
        self.members.fill(Member::EMPTY);
        self.part_heads.fill(NONE);
        self.by_ptr.clear();
        self.copies.clear();
        self.free_copies.clear();
        self.active_copies.clear();
        self.dirty_copies.clear();
        self.views = 0;
    }

    pub(crate) fn views(&self) -> u32 {
        self.views
    }

    pub(crate) fn len(&self) -> usize {
        self.active_copies.len()
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = (&Arc<T>, u64, u64)> {
        self.active_copies
            .iter()
            .filter_map(|&idx| self.copies[idx as usize].as_ref())
            .map(|span| (&span.copy, span.from, span.to))
    }

    pub(crate) fn for_each_member(&self, mut f: impl FnMut(&Arc<T>, u64, u64)) {
        for &copy_idx in &self.active_copies {
            let Some(span) = self.copies[copy_idx as usize].as_ref() else {
                continue;
            };
            let mut slot = span.head;
            while slot != NONE {
                let m = &self.members[slot as usize];
                f(&span.copy, m.from, m.to);
                slot = m.copy_next;
            }
        }
    }

    /// Recomputes exact `[from, to]` bounds for any copy spans whose extrema were removed.
    pub(crate) fn finish(&mut self) {
        for copy_idx in self.dirty_copies.drain(..) {
            let Some(span) = self.copies[copy_idx as usize].as_mut() else {
                continue;
            };
            if !span.dirty {
                continue;
            }
            span.dirty = false;
            let mut slot = span.head;
            let mut min_from = u64::MAX;
            let mut max_to = 0;
            while slot != NONE {
                let m = &self.members[slot as usize];
                min_from = min_from.min(m.from);
                max_to = max_to.max(m.to);
                slot = m.copy_next;
            }
            if span.head != NONE {
                span.from = min_from;
                span.to = max_to;
            }
        }
    }

    pub(crate) fn set(&mut self, slot: u32, range: Option<(Arc<T>, u64, u64)>) {
        let slot_idx = slot as usize;
        let Some((copy, from, to)) = range else {
            if slot_idx < self.members.len() && self.members[slot_idx].copy_idx != NONE {
                self.remove(slot);
            }
            return;
        };
        if slot_idx >= self.members.len() {
            self.members.resize(slot_idx + 1, Member::EMPTY);
        }
        let existing_copy = self.members[slot_idx].copy_idx;
        if existing_copy != NONE {
            let span = self.copies[existing_copy as usize].as_mut().expect("live copy span");
            if Arc::ptr_eq(&span.copy, &copy) {
                let old_from = self.members[slot_idx].from;
                let old_to = self.members[slot_idx].to;
                if old_from == from && old_to == to {
                    return;
                }
                self.members[slot_idx].from = from;
                self.members[slot_idx].to = to;
                if !span.dirty {
                    if (from > old_from && old_from == span.from) || (to < old_to && old_to == span.to) {
                        span.dirty = true;
                        self.dirty_copies.push(existing_copy);
                    } else {
                        span.from = span.from.min(from);
                        span.to = span.to.max(to);
                    }
                }
                return;
            }
            self.remove(slot);
        }

        let copy_idx = self.intern_copy(copy);
        self.link_part(slot);
        self.link_copy(slot, copy_idx, from, to);
        self.views += 1;
    }

    /// Forgets all tracked slots matching `slot % parts == part`.
    pub(crate) fn forget_part(&mut self, part: u32, parts: u32) {
        if parts as usize == PARTS {
            self.forget_bucket(part as usize);
            return;
        }
        if PARTS.is_multiple_of(parts as usize) {
            for bucket in (part as usize..PARTS).step_by(parts as usize) {
                self.forget_bucket(bucket);
            }
            return;
        }
        for slot in (part as usize..self.members.len()).step_by(parts as usize) {
            if self.members[slot].copy_idx != NONE {
                self.remove(slot as u32);
            }
        }
    }

    /// Returns all active slot indices whose host copy satisfies `f`, sorted ascending.
    pub(crate) fn slots_where(&self, mut f: impl FnMut(&T) -> bool) -> Vec<u32> {
        let mut slots = Vec::new();
        for &copy_idx in &self.active_copies {
            let Some(span) = self.copies[copy_idx as usize].as_ref() else {
                continue;
            };
            if !f(&span.copy) {
                continue;
            }
            let mut slot = span.head;
            while slot != NONE {
                slots.push(slot);
                slot = self.members[slot as usize].copy_next;
            }
        }
        slots.sort_unstable();
        slots
    }

    #[cfg(test)]
    pub(crate) fn is_none(&self, slot: u32) -> bool {
        self.members.get(slot as usize).is_none_or(|m| m.copy_idx == NONE)
    }

    fn forget_bucket(&mut self, bucket: usize) {
        let mut slot = self.part_heads[bucket];
        while slot != NONE {
            let next = self.members[slot as usize].part_next;
            self.remove(slot);
            slot = next;
        }
    }

    fn intern_copy(&mut self, copy: Arc<T>) -> u32 {
        let key = Arc::as_ptr(&copy) as usize;
        if let Some(&idx) = self.by_ptr.get(&key) {
            return idx;
        }
        let copy_idx = if let Some(idx) = self.free_copies.pop() {
            idx
        } else {
            let idx = self.copies.len() as u32;
            self.copies.push(None);
            idx
        };
        let active_idx = self.active_copies.len() as u32;
        self.active_copies.push(copy_idx);
        self.copies[copy_idx as usize] = Some(CopySpan {
            copy,
            head: NONE,
            from: 0,
            to: 0,
            dirty: false,
            active_idx,
        });
        self.by_ptr.insert(key, copy_idx);
        copy_idx
    }

    fn link_part(&mut self, slot: u32) {
        let part = (slot as usize) % PARTS;
        let head = self.part_heads[part];
        let m = &mut self.members[slot as usize];
        m.part_prev = NONE;
        m.part_next = head;
        if head != NONE {
            self.members[head as usize].part_prev = slot;
        }
        self.part_heads[part] = slot;
    }

    fn link_copy(&mut self, slot: u32, copy_idx: u32, from: u64, to: u64) {
        let span = self.copies[copy_idx as usize].as_mut().expect("live copy span");
        let head = span.head;
        if head == NONE {
            span.from = from;
            span.to = to;
        } else if !span.dirty {
            span.from = span.from.min(from);
            span.to = span.to.max(to);
        }
        span.head = slot;
        let m = &mut self.members[slot as usize];
        m.from = from;
        m.to = to;
        m.copy_idx = copy_idx;
        m.copy_prev = NONE;
        m.copy_next = head;
        if head != NONE {
            self.members[head as usize].copy_prev = slot;
        }
    }

    fn remove(&mut self, slot: u32) {
        self.unlink_part(slot);
        self.unlink_copy(slot);
        self.views -= 1;
    }

    fn unlink_part(&mut self, slot: u32) {
        let part = (slot as usize) % PARTS;
        let m = &self.members[slot as usize];
        let prev = m.part_prev;
        let next = m.part_next;
        if prev != NONE {
            self.members[prev as usize].part_next = next;
        } else {
            self.part_heads[part] = next;
        }
        if next != NONE {
            self.members[next as usize].part_prev = prev;
        }
        let m = &mut self.members[slot as usize];
        m.part_prev = NONE;
        m.part_next = NONE;
    }

    fn unlink_copy(&mut self, slot: u32) {
        let m = &self.members[slot as usize];
        let copy_idx = m.copy_idx;
        let prev = m.copy_prev;
        let next = m.copy_next;
        let old_from = m.from;
        let old_to = m.to;
        if prev != NONE {
            self.members[prev as usize].copy_next = next;
        } else if let Some(span) = self.copies[copy_idx as usize].as_mut() {
            span.head = next;
        }
        if next != NONE {
            self.members[next as usize].copy_prev = prev;
        }
        let m = &mut self.members[slot as usize];
        m.copy_idx = NONE;
        m.copy_prev = NONE;
        m.copy_next = NONE;

        let empty = self.copies[copy_idx as usize].as_ref().is_some_and(|s| s.head == NONE);
        if empty {
            let span = self.copies[copy_idx as usize].take().expect("checked empty span");
            let key = Arc::as_ptr(&span.copy) as usize;
            self.by_ptr.remove(&key);
            let pos = span.active_idx as usize;
            self.active_copies.swap_remove(pos);
            if let Some(&moved_idx) = self.active_copies.get(pos)
                && let Some(moved) = self.copies[moved_idx as usize].as_mut()
            {
                moved.active_idx = pos as u32;
            }
            self.free_copies.push(copy_idx);
        } else if let Some(span) = self.copies[copy_idx as usize].as_mut()
            && !span.dirty
            && (old_from == span.from || old_to == span.to)
        {
            span.dirty = true;
            self.dirty_copies.push(copy_idx);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Arc;

    use super::{IndexedSweep, PARTS};

    #[test]
    fn matches_reference_oracle_across_updates_and_forget_parts() {
        let copies: Vec<Arc<u32>> = (0..12).map(Arc::new).collect();
        let mut sweep = IndexedSweep::default();
        let mut oracle: HashMap<u32, (Arc<u32>, u64, u64)> = HashMap::new();

        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };

        for step in 0..1000u32 {
            let slot = (next() % 192) as u32;
            if next() % 4 == 0 {
                sweep.set(slot, None);
                oracle.remove(&slot);
            } else {
                let copy = copies[(next() % copies.len() as u64) as usize].clone();
                let from = (next() % 4096) & !15;
                let to = from + 16 + (next() % 2048);
                sweep.set(slot, Some((copy.clone(), from, to)));
                oracle.insert(slot, (copy, from, to));
            }
            if step % 19 == 0 {
                let part = step % PARTS as u32;
                sweep.forget_part(part, PARTS as u32);
                oracle.retain(|&s, _| s % PARTS as u32 != part);
            }
            sweep.finish();

            let mut expected: HashMap<usize, (u64, u64)> = HashMap::new();
            for (copy, from, to) in oracle.values() {
                let key = Arc::as_ptr(copy) as usize;
                expected
                    .entry(key)
                    .and_modify(|e| {
                        e.0 = e.0.min(*from);
                        e.1 = e.1.max(*to);
                    })
                    .or_insert((*from, *to));
            }
            assert_eq!(sweep.views() as usize, oracle.len());
            assert_eq!(sweep.len(), expected.len());
            let mut got: HashMap<usize, (u64, u64)> = HashMap::new();
            for (copy, from, to) in sweep.values() {
                got.insert(Arc::as_ptr(copy) as usize, (from, to));
            }
            assert_eq!(got, expected);
        }
    }
}

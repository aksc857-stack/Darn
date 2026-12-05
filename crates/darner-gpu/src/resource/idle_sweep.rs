use std::collections::BTreeSet;

pub(super) struct Cursor {
    from: usize,
    // Oldest first when popped. Addresses have no ownership and can disappear between sweeps.
    pending: Vec<(u64, usize)>,
}

impl Cursor {
    pub(super) const fn new() -> Self {
        Self {
            from: 0,
            pending: Vec::new(),
        }
    }

    /// Names to examine under the caller's live-texture table lock. The caller checks the
    /// current idle time and resource references before detaching any host copy.
    pub(super) fn candidates<'a>(
        &'a mut self,
        live: &'a BTreeSet<usize>,
        whole: bool,
        by_age: bool,
        part: usize,
        mut age: impl FnMut(usize) -> Option<u64> + 'a,
        mut out_of_time: impl FnMut() -> bool + 'a,
    ) -> (usize, impl Iterator<Item = usize> + 'a) {
        if !whole && !by_age {
            self.pending.clear();
        }
        // A flush can sort the whole table and stop at a byte limit. Keep its potentially
        // large allocation local to this iterator, and leave any interrupted slice in place.
        let mut whole_pending = whole.then(Vec::new);
        let mut addresses = live.range((if whole { 0 } else { self.from })..).copied();
        let resuming = !whole && !self.pending.is_empty();
        let mut found = 0;
        if by_age && !resuming {
            if !whole {
                self.from = 0;
            }
            let pending = whole_pending.as_mut().unwrap_or(&mut self.pending);
            for (i, at) in addresses
                .by_ref()
                .take(if whole { usize::MAX } else { part })
                .enumerate()
            {
                if let Some(stamp) = age(at) {
                    pending.push((stamp, at));
                }
                if !whole && i + 1 == part {
                    self.from = at.saturating_add(1);
                }
            }
            // The low half of host::moment is wall time. Keep the full stamp to detect
            // a different frame's use at the same address within a single clock tick.
            pending.sort_unstable_by_key(|&(stamp, at)| std::cmp::Reverse((stamp as u32, at)));
            found = pending.len();
        }
        let mut looked = 0;
        let iter = std::iter::from_fn(move || {
            loop {
                let check_time = !whole && looked != 0 && looked % 256 == 0;
                let at = if by_age {
                    if check_time && out_of_time() {
                        return None;
                    }
                    let (stamp, at) = whole_pending.as_mut().unwrap_or(&mut self.pending).pop()?;
                    if resuming && (!live.contains(&at) || age(at) != Some(stamp)) {
                        looked += 1;
                        continue;
                    }
                    at
                } else {
                    let Some(at) = addresses.next() else {
                        if !whole {
                            self.from = 0;
                        }
                        return None;
                    };
                    if !whole && (looked == part || (check_time && out_of_time())) {
                        self.from = at;
                        return None;
                    }
                    at
                };
                looked += 1;
                return Some(at);
            }
        });
        (found, iter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn successive_deadlines_reach_every_idle_copy_behind_held_ones() {
        use std::sync::Arc;

        let live = (0..1024).collect::<BTreeSet<_>>();
        let mut copies: Vec<_> = live.iter().map(|_| Some(Arc::new([0u8; 4096]))).collect();
        let held: Vec<_> = copies[..255]
            .iter()
            .map(|v| v.as_ref().unwrap().clone())
            .collect();
        for by_age in [true, false] {
            let mut cursor = Cursor::new();
            let mut visited = vec![0; copies.len()];
            for _ in 0..4 {
                let (_, batch) =
                    cursor.candidates(&live, false, by_age, 8192, |at| Some(at as u64), || true);
                for at in batch {
                    visited[at] += 1;
                    if copies[at]
                        .as_ref()
                        .is_some_and(|v| Arc::strong_count(v) == 1)
                    {
                        copies[at] = None;
                    }
                }
            }
            assert!(visited.iter().all(|&n| n == 1));
            assert_eq!(copies.iter().flatten().count(), held.len());
            for item in &mut copies[255..] {
                *item = Some(Arc::new([0; 4096]));
            }
        }
    }

    #[test]
    fn resumed_candidates_are_live_and_keep_age_order_across_slices() {
        let mut cursor = Cursor::new();
        let mut live: BTreeSet<_> = (1..=9).collect();
        let age = |at: usize| Some((9 - at) as u64);
        let first: Vec<_> = cursor
            .candidates(&live, false, true, 4, age, || false)
            .1
            .take(1)
            .collect();
        assert_eq!(first, [4]);
        live.remove(&3);
        // Address 3 disappeared; 2 was reused in a different frame of the same clock tick.
        let updated_age = |at| age(at).map(|stamp| if at == 2 { stamp | (1 << 32) } else { stamp });
        assert_eq!(
            cursor
                .candidates(&live, false, true, 4, updated_age, || false)
                .1
                .collect::<Vec<_>>(),
            [1]
        );
        assert_eq!(
            cursor
                .candidates(&live, false, true, 4, age, || false)
                .1
                .collect::<Vec<_>>(),
            [8, 7, 6, 5]
        );
        assert_eq!(
            cursor
                .candidates(&live, true, false, 4, age, || true)
                .1
                .collect::<Vec<_>>(),
            [1, 2, 4, 5, 6, 7, 8, 9]
        );
    }

    #[test]
    fn partial_whole_sweep_preserves_the_bounded_cursor_and_its_allocation() {
        let mut cursor = Cursor::new();
        let live: BTreeSet<_> = (1..=16_384).collect();
        let age = |at: usize| Some((16_384 - at) as u64);
        assert_eq!(
            cursor
                .candidates(&live, false, true, 4, age, || false)
                .1
                .next(),
            Some(4)
        );
        let saved_capacity = cursor.pending.capacity();
        assert_eq!(
            cursor
                .candidates(&live, true, true, 4, age, || false)
                .1
                .next(),
            Some(16_384)
        );
        assert_eq!(cursor.pending.len(), 3);
        assert_eq!(cursor.pending.capacity(), saved_capacity);
        assert_eq!(
            cursor
                .candidates(&live, true, false, 4, age, || true)
                .1
                .count(),
            live.len()
        );
        assert_eq!(
            cursor
                .candidates(&live, false, true, 4, age, || false)
                .1
                .collect::<Vec<_>>(),
            [3, 2, 1]
        );
        assert_eq!(
            cursor
                .candidates(&live, false, true, 4, age, || false)
                .1
                .collect::<Vec<_>>(),
            [8, 7, 6, 5]
        );
    }
}

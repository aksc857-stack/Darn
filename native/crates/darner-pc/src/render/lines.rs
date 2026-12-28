//! Which lines of a stretch of memory wait for their copy to the card.
//!
//! The memory the engine writes for the card and reads itself ([`super::cached`]) has a copy the processor writes. Where the processor cannot write the
//! card's memory in place, that copy is ordinary memory too, and the card would read it over the bus again and again. There the card has a third
//! one of its own ([`super::space`]), and a queue brings it what is new ([`super::carry`]). Here is written down what that is: thousands of small pieces in
//! a frame, from all threads, many beside each other or over one another. One bit for a line of 64 bytes, which is what the console's caches
//! write back, makes few copies of them, and none lies over another.
use std::sync::atomic::{AtomicU64, Ordering::AcqRel, Ordering::Release};

/// Bytes to a bit.
pub(super) const LINE: usize = 64;
/// Bytes to a word of bits.
const WORD: usize = 64 * LINE;

pub(super) struct Lines {
    len: usize,
    /// A bit for each line.
    lines: Box<[AtomicU64]>,
    /// A bit for each word of those that may have some.
    words: Box<[AtomicU64]>,
}

impl Lines {
    pub(super) fn new(len: usize) -> Lines {
        let none = |n: usize| (0..n).map(|_| AtomicU64::new(0)).collect::<Box<[_]>>();
        let words = len.div_ceil(WORD);
        Lines { len, lines: none(words), words: none(words.div_ceil(64)) }
    }

    /// `n` bytes from `off` on are new, and there already: whoever takes them ([`Self::take`]) sees them.
    pub(super) fn mark(&self, off: usize, n: usize) {
        if n == 0 {
            return;
        }
        debug_assert!(off + n <= self.len);
        let (first, last) = (off / LINE, (off + n - 1) / LINE);
        for word in first / 64..=last / 64 {
            let from = if word == first / 64 { first % 64 } else { 0 };
            let to = if word == last / 64 { last % 64 } else { 63 };
            // (The lines first: who finds the word's bit finds them, or somebody took them already.)
            self.lines[word].fetch_or((u64::MAX >> (63 - (to - from))) << from, Release);
            self.words[word / 64].fetch_or(1 << (word % 64), Release);
        }
    }

    /// Everything that was marked so far, each once: `f` gets where a row of lines begins, and its bytes. None of them touches the next.
    pub(super) fn take(&self, mut f: impl FnMut(usize, usize)) {
        // Where the row at hand begins and ends, in lines.
        let mut row = (0, 0);
        let mut end = |(from, to): (usize, usize)| {
            if from < to {
                f(from * LINE, (to * LINE).min(self.len) - from * LINE);
            }
        };
        for (i, words) in self.words.iter().enumerate() {
            let mut words = if words.load(std::sync::atomic::Ordering::Relaxed) == 0 { 0 } else { words.swap(0, AcqRel) };
            while words != 0 {
                let word = 64 * i + words.trailing_zeros() as usize;
                words &= words - 1;
                let mut lines = self.lines[word].swap(0, AcqRel);
                while lines != 0 {
                    let from = lines.trailing_zeros();
                    let count = (lines >> from).trailing_ones();
                    lines &= u64::MAX.checked_shl(from + count).unwrap_or(0);
                    let from = 64 * word + from as usize;
                    if row.1 == from {
                        row.1 += count as usize;
                    } else {
                        end(row);
                        row = (from, from + count as usize);
                    }
                }
            }
        }
        end(row);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn taken(l: &Lines) -> Vec<(usize, usize)> {
        let mut all = Vec::new();
        l.take(|at, n| all.push((at, n)));
        all
    }

    #[test]
    fn each_line_is_taken_once_and_neighbours_go_together() {
        let len = 5 * 64 * WORD + 100;
        let l = Lines::new(len);
        assert_eq!(taken(&l), []);
        // Within a line, over the edge of one, the same again, one beside it, and nothing.
        [(70, 5), (190, 10), (192, 4), (256, 1), (5000, 0)].into_iter().for_each(|(at, n)| l.mark(at, n));
        assert_eq!(taken(&l), [(64, 256)]);
        assert_eq!(taken(&l), []);
        // Over the edges of words and of words of words; the last line of all is a short one.
        [(WORD - 1, 2), (64 * WORD - 64, 3 * WORD), (len - 1, 1), (0, 1)].into_iter().for_each(|(at, n)| l.mark(at, n));
        assert_eq!(taken(&l), [(0, 64), (WORD - 64, 128), (64 * WORD - 64, 3 * WORD), (len / 64 * 64, len % 64)]);
        // All of it is one.
        l.mark(0, len);
        assert_eq!(taken(&l), [(0, len)]);
    }

    /// What a thread marks while another takes is taken now or the next time, with the bytes that were there when it was marked.
    #[test]
    fn nothing_marked_meanwhile_is_lost() {
        const N: usize = 4096;
        let l = Lines::new(N * LINE);
        let (from, to): (Vec<_>, Vec<_>) = (0..N).map(|_| (AtomicU64::new(0), AtomicU64::new(0))).unzip();
        let relaxed = std::sync::atomic::Ordering::Relaxed;
        let copies = || l.take(|at, n| (at / LINE..(at + n) / LINE).for_each(|i| to[i].store(from[i].load(relaxed), relaxed)));
        std::thread::scope(|s| {
            let writers: Vec<_> = (0..3)
                .map(|t| {
                    let (l, from) = (&l, &from);
                    s.spawn(move || {
                        for round in 1..=60u64 {
                            for i in (t..N).step_by(3) {
                                from[i].store(round, relaxed);
                                l.mark(i * LINE + t, 7);
                            }
                        }
                    })
                })
                .collect();
            while writers.iter().any(|w| !w.is_finished()) {
                copies();
            }
        });
        copies();
        assert!(to.iter().all(|v| v.load(relaxed) == 60));
    }
}

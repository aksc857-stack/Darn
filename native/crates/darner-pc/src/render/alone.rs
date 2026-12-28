//! What of the frames' data only the card writes (`docs/PC_RENDER.md`, "Without Resizable BAR").
//!
//! The engine's fourth frame heap is such: programs count there what is to be drawn, list it, and write the arguments of the draws; other programs and the
//! draws read that. The processor deals out the room and has no business with the bytes. Without Resizable BAR all the engine only writes is ordinary
//! memory, and there every count of a program that sorts went over the bus and back. So this heap gets memory of the card's own.
//!
//! That the processor writes nothing there is what was read in the engine, for the console. It is looked at here too: the ordinary memory is still where
//! the processor would write, and the card does not touch it any more. So it is filled with a pattern, and whatever else is found there later was written by
//! the processor, and the card has not seen it.
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicU64, AtomicUsize, Ordering::Relaxed};

use super::later::Later;

/// No count, no address and no number in floating point that anybody writes.
const PATTERN: u64 = 0xa5c3_96e1_5a3c_691e;

/// `DARNER_PC_RENDER_CARDS_HEAP=0`: it stays in ordinary memory.
pub(super) fn wanted() -> bool {
    std::env::var("DARNER_PC_RENDER_CARDS_HEAP").map_or(true, |v| v.trim() != "0")
}

pub(super) struct Alone {
    /// Where it begins in the block of the frames' data, where the processor finds that, and how long it is.
    from: u64,
    cpu: u64,
    len: u64,
    later: Arc<Later>,
    /// Which pieces have the pattern.
    marked: Box<[AtomicU8]>,
    /// The piece that is looked at next.
    next: AtomicUsize,
    looked: AtomicU64,
    /// Words that did not have the pattern any more.
    strange: AtomicU64,
}

impl Alone {
    /// `cpu`: `len` bytes of ordinary memory, mapped for good.
    pub(super) fn new(from: u64, cpu: u64, len: u64, later: Arc<Later>) -> Alone {
        let marked = (0..later.pieces()).map(|_| AtomicU8::new(0)).collect();
        Alone { from, cpu, len, later, marked, next: AtomicUsize::new(0), looked: AtomicU64::new(0), strange: AtomicU64::new(0) }
    }

    /// Whether some of `len` bytes at `off` in the block are in it.
    pub(super) fn has_some(&self, off: u64, len: u64) -> bool {
        // (`off` is a difference: what lies before the block is far behind it.)
        off < self.from + self.len && off.saturating_add(len.max(1)) > self.from
    }

    /// The card is about to write there.
    pub(super) fn comes(&self, off: u64, len: u64) {
        let (begin, end) = (off.max(self.from), off.saturating_add(len).min(self.from + self.len));
        if begin < end {
            self.later.comes(begin - self.from, end - begin);
        }
    }

    /// Looks at one piece: the first time it gets the pattern, later whatever is not the pattern is counted, and gets it again. It returns where the
    /// first strange word lies in the block, and what it is.
    fn look(&self) -> Option<(u64, u64)> {
        let i = self.next.fetch_add(1, Relaxed) % self.marked.len();
        let piece = self.later.piece(i)?;
        let first = self.marked[i].swap(1, Relaxed) == 0;
        let mut found = None;
        for at in piece.step_by(8) {
            // SAFETY: inside the mapping, on a multiple of eight. (If the engine writes there after all, neither of us tears a word.)
            let word = unsafe { AtomicU64::from_ptr((self.cpu + at) as *mut u64) };
            let is = word.load(Relaxed);
            if is != PATTERN {
                word.store(PATTERN, Relaxed);
                if !first {
                    self.strange.fetch_add(1, Relaxed);
                    found = found.or(Some((self.from + at, is)));
                }
            }
        }
        self.looked.fetch_add(u64::from(!first), Relaxed);
        found
    }

    /// The MiB of all its pieces.
    #[cfg(test)]
    pub(super) fn whole(&self) -> u64 {
        self.later.pieces() as u64 * u64::from(super::later::PIECE) * (64 << 10) >> 20
    }

    /// For the log. (It looks at a piece, too: 2 MiB with each line.)
    pub(super) fn line(&self) -> String {
        if let Some((at, word)) = self.look() {
            tracing::warn!(
                "PC renderer: the processor wrote {word:#x} at {at:#x} of the frames' data, where only the card was to write, and the card does not see it: with \
                 wrong pictures, DARNER_PC_RENDER_CARDS_HEAP=0 leaves that heap in ordinary memory"
            );
        }
        format!(
            "; the heap only the card writes: {} MiB from {:#x} on, {} of them the card's own so far; looked {} times for what the processor wrote there, {} words found",
            self.len >> 20,
            self.from,
            self.later.mib(),
            self.looked.load(Relaxed),
            self.strange.load(Relaxed)
        )
    }
}

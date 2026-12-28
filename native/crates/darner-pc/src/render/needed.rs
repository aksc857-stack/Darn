//! Constants the engine writes into the frames' data, in the card's own memory where the processor cannot write that (`docs/PC_RENDER.md`, "Without
//! Resizable BAR").
//!
//! The engine writes the first part of the frames' data (its pages, the pool of materials' constants) and never says when it is done, for on the
//! console the card sees such memory as it is written. Without Resizable BAR it is ordinary memory, and every draw's constants come over the bus as
//! the card gets to the draw. But who records a draw knows which constants it takes, and until the draw's list is handed to a queue they have to
//! be written. So each list brings its own: at its end the bytes are compared with what the card was sent last, and what is new goes along with the
//! engine's buffers ([`super::carry`]), before the list runs. Nothing depends on who wrote what when: a list that names constants looks at them.
//!
//! Only constants go this way. They have an address of their own on the card for it; at the engine's address the card sees the ordinary memory, as before.
//! So whatever reads the frames' data in another way still finds the newest bytes.
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Mutex};

use windows::Win32::System::Memory::{MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAlloc, VirtualFree};

use super::carry::Area;
use super::lines::LINE;

/// The card's memory is made in pieces of this, when the first constants in one are named.
pub(super) const PIECE: u64 = 4 << 20;
/// Two that look at the same block do so one after the other.
const BLOCK: usize = 64 << 10;

/// One list of so many is looked at again as it goes to a queue ([`Needed::goes`]).
const LOOKED: u64 = 16;

/// Whether each one is, to see if the engine ever writes constants so late.
pub(super) fn every() -> bool {
    std::env::var("DARNER_PC_RENDER_LATE_CONSTANTS").is_ok_and(|v| v.trim() == "1")
}

/// Stages of a piece.
const NOT_YET: u8 = 0;
const THERE: u8 = 1;
const NEVER: u8 = 2;

pub(super) struct Needed {
    /// Where the processor finds what the engine wrote, and how much of it is meant.
    own: usize,
    len: usize,
    /// The bytes the card was sent. (Pages nobody looked at cost nothing: Windows gives them as they are touched.)
    sent: usize,
    blocks: Box<[Mutex<()>]>,
    pieces: Box<[AtomicU8]>,
    area: Arc<Area>,
    /// The address of the first byte on the card, and its short one.
    pub(super) va: u64,
    pub(super) short: u64,
    looked: AtomicU64,
    looked_bytes: AtomicU64,
    new_bytes: AtomicU64,
    /// Lists whose bytes were looked at again as they went to a queue, those bytes that were others by then, and those that were others when the
    /// card was through; and whether there ever were any of the first kind.
    again: AtomicU64,
    /// One of so many is looked at again.
    looked_again: u64,
    late_bytes: AtomicU64,
    after_bytes: AtomicU64,
    late: AtomicBool,
}

/// The place and the bytes of what lists name.
pub(crate) type Names = Vec<(u64, u32)>;

impl Needed {
    /// `None`: there is no memory to note in what was sent. `every`: each list is looked at again as it goes out ([`every`]).
    ///
    /// # Safety
    /// `own` is `len` bytes, mapped for as long as this lives.
    pub(super) unsafe fn new(own: usize, len: usize, area: Arc<Area>, va: u64, short: u64, every: bool) -> Option<Needed> {
        // SAFETY: a plain request; the pages are nought, as the card's new memory is.
        let sent = unsafe { VirtualAlloc(None, len, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE) } as usize;
        let none = || AtomicU64::new(0);
        (sent != 0).then(|| Needed {
            own,
            len,
            sent,
            blocks: (0..len.div_ceil(BLOCK)).map(|_| Mutex::default()).collect(),
            pieces: (0..len.div_ceil(PIECE as usize)).map(|_| AtomicU8::new(NOT_YET)).collect(),
            area,
            va,
            short,
            looked: none(),
            looked_bytes: none(),
            new_bytes: none(),
            again: none(),
            looked_again: if every { 1 } else { LOOKED },
            late_bytes: none(),
            after_bytes: none(),
            late: AtomicBool::new(false),
        })
    }

    /// Whether the card has memory for `n` bytes from `off` on; `make` puts it behind a piece that has none, once. Where the card is `full` that
    /// waits until it is not.
    pub(super) fn has(&self, off: u64, n: u64, full: impl Fn() -> bool, make: impl Fn(u64) -> bool) -> bool {
        if n == 0 || off + n > self.len as u64 {
            return false;
        }
        (off / PIECE..=(off + n - 1) / PIECE).all(|p| {
            let stage = &self.pieces[p as usize];
            match stage.load(Acquire) {
                THERE => true,
                NEVER => false,
                _ if full() => false,
                _ => {
                    // (Nobody looks at bytes of a piece before it is there, so its first block's lock is free for this.)
                    let _one = self.blocks[(p * PIECE) as usize / BLOCK].lock().unwrap_or_else(|e| e.into_inner());
                    if stage.load(Acquire) == NOT_YET {
                        stage.store(if make(p) { THERE } else { NEVER }, Release);
                    }
                    stage.load(Acquire) == THERE
                }
            }
        })
    }

    /// How much of the block this is about, from its beginning on.
    pub(super) fn bytes(&self) -> u64 {
        self.len as u64
    }

    /// Whether a short address is one of these.
    pub(super) fn is_there(&self, short: u64) -> bool {
        short.wrapping_sub(self.short) < self.len as u64
    }

    /// The pieces with these bytes are not used any more. `true`: one of them was, or might have been.
    pub(super) fn never(&self, off: u64, n: u64) -> bool {
        if n == 0 || off >= self.len as u64 {
            return false;
        }
        let last = (off + n - 1).min(self.len as u64 - 1);
        (off / PIECE..=last / PIECE).fold(false, |was, p| was | (self.pieces[p as usize].swap(NEVER, Release) != NEVER))
    }

    /// Lists that are submitted from now on find `n` bytes from `off` on as they are now. How many of them were others.
    ///
    /// # Safety
    /// [`Self::has`] said `true` of them. Others may write beside them, and to them if no list needs them.
    pub(super) unsafe fn bring(&self, off: u64, n: u64) -> u64 {
        let (mut at, end) = (off as usize / LINE * LINE, ((off + n) as usize).next_multiple_of(LINE).min(self.len));
        self.looked.fetch_add(1, Relaxed);
        self.looked_bytes.fetch_add((end - at) as u64, Relaxed);
        let mut new = 0;
        while at < end {
            let to = ((at / BLOCK + 1) * BLOCK).min(end);
            // (Whoever finds bytes here that were sent goes on when they are marked, too: the other one has let go by then.)
            let _one = self.blocks[at / BLOCK].lock().unwrap_or_else(|e| e.into_inner());
            // Where the row of new lines at hand begins.
            let mut row = None;
            while at < to {
                let bytes = LINE.min(to - at);
                // SAFETY: inside both; what was sent is this block's, whose lock we have.
                let same = unsafe { same_or_taken((self.own + at) as *const u8, (self.sent + at) as *mut u8, bytes) };
                match (same, row) {
                    (false, None) => row = Some(at),
                    (true, Some(from)) => {
                        self.area.lines.mark(from, at - from);
                        new += at - from;
                        row = None;
                    }
                    _ => {}
                }
                at += bytes;
            }
            if let Some(from) = row {
                self.area.lines.mark(from, at - from);
                new += at - from;
            }
        }
        self.new_bytes.fetch_add(new as u64, Relaxed);
        new as u64
    }

    /// A list that named these goes to a queue now, some time after its end. The engine is not known to write constants in between, but nothing says so
    /// either: so one list of some is looked at again, and as soon as one had others by then, every one is. `true`: this one was, and the caller comes
    /// with it to [`Self::over`].
    ///
    /// # Safety
    /// As [`Self::bring`].
    pub(super) unsafe fn goes(&self, names: &Names) -> bool {
        let turn = !names.is_empty() && self.again.fetch_add(1, Relaxed).is_multiple_of(self.looked_again);
        if names.is_empty() || !turn && !self.late.load(Relaxed) {
            return false;
        }
        // SAFETY: the caller's.
        let new: u64 = names.iter().map(|&(off, n)| unsafe { self.bring(off, n.into()) }).sum();
        if new != 0 {
            self.late_bytes.fetch_add(new, Relaxed);
            if !self.late.swap(true, Relaxed) {
                tracing::warn!("PC renderer: {new} bytes of draws' constants were written after their list's end: from now on every list is looked at again as it goes out");
            }
        }
        turn
    }

    /// The card is through with such a list: what it names and is no longer what it was given may have come too late for it. (Only counted: lasting
    /// constants may change while a list runs, and the next one brings them.)
    ///
    /// # Safety
    /// As [`Self::bring`].
    pub(super) unsafe fn over(&self, names: &Names) {
        let mut other = 0;
        for &(off, n) in names {
            let (mut at, end) = (off as usize, (off as usize + n as usize).min(self.len));
            while at < end {
                let to = ((at / BLOCK + 1) * BLOCK).min(end);
                let _one = self.blocks[at / BLOCK].lock().unwrap_or_else(|e| e.into_inner());
                // SAFETY: inside both; what was sent is this block's, whose lock we have; the other is read a byte at a time.
                other += (at..to).filter(|&i| unsafe { ((self.own + i) as *const u8).read_volatile() != ((self.sent + i) as *const u8).read() }).count() as u64;
                at = to;
            }
        }
        self.after_bytes.fetch_add(other, Relaxed);
    }

    /// For the log.
    pub(super) fn line(&self) -> String {
        let [looked, bytes, new, late, after] = [&self.looked, &self.looked_bytes, &self.new_bytes, &self.late_bytes, &self.after_bytes].map(|c| c.swap(0, Relaxed));
        let there = self.pieces.iter().filter(|p| p.load(Relaxed) == THERE).count() as u64;
        format!("; constants in {} MiB of the card's own: {looked} looked at for lists since the last line ({} MiB), {} MiB of them new, {late} bytes only as a list went out, {after} others when the card was through", (there * PIECE) >> 20, bytes >> 20, new >> 20)
    }
}

impl Drop for Needed {
    fn drop(&mut self) {
        // SAFETY: our own allocation, which nobody else knows.
        let _ = unsafe { VirtualFree(self.sent as *mut _, 0, MEM_RELEASE) };
    }
}

/// Whether the bytes are the same; else they are now. (Each word is read once: somebody may write beside what is meant.)
///
/// # Safety
/// `bytes` of both are there, on multiples of eight.
unsafe fn same_or_taken(own: *const u8, sent: *mut u8, bytes: usize) -> bool {
    let mut other = 0;
    // SAFETY: the caller's.
    unsafe {
        for i in 0..bytes / 8 {
            let (from, to) = (own.cast::<u64>().add(i), sent.cast::<u64>().add(i));
            let word = from.read_volatile();
            other |= word ^ to.read();
            to.write(word);
        }
        for i in bytes / 8 * 8..bytes {
            let byte = own.add(i).read_volatile();
            other |= u64::from(byte ^ sent.add(i).read());
            sent.add(i).write(byte);
        }
    }
    other == 0
}

#[cfg(test)]
mod tests {
    use windows::Win32::Graphics::Direct3D12::{D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_NONE};

    use super::super::testgpu::{Gpu, committed};
    use super::*;

    /// One list of some is looked at again as it goes out, and each one where that is asked for.
    #[test]
    fn every_list_is_looked_at_again_if_asked_for() {
        let Some(gpu) = Gpu::get() else { return };
        let own = vec![0u64; PIECE as usize / 8];
        for (every, looked) in [(false, 2), (true, 32)] {
            let buffer = committed(&gpu.device, D3D12_HEAP_TYPE_DEFAULT, PIECE, D3D12_RESOURCE_FLAG_NONE);
            let area = Arc::new(Area { from: buffer.clone(), to: buffer, at: 0, lines: super::super::lines::Lines::new(PIECE as usize), later: None });
            // SAFETY: our own vector, which outlives it.
            let needed = unsafe { Needed::new(own.as_ptr() as usize, PIECE as usize, area, 0, 0, every) }.expect("memory");
            // SAFETY: inside it, and nobody writes there.
            let times = (0..32).filter(|_| unsafe { needed.goes(&vec![(512, 256)]) }).count();
            assert_eq!(times, looked, "{every}");
        }
    }
}

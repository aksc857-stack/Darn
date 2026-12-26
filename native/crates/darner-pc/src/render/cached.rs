//! Memory the engine writes for the card and reads itself: the processor's own, with a copy on the card.
//!
//! On the console three of the frame heaps and a few pools (what is placed in the world, draws, transforms) are memory the processor keeps
//! in its caches, and the card does not look into those. So the engine says of every stretch when it is done with it, and has the caches
//! written back: of the frame heaps once a frame, in a job whose end the card waits for, and piece by piece of what is added later. (One
//! function does it, called from 33 places.)
//!
//! On a PC such memory is ordinary memory, which the card reads over the bus, and it reads much of it in small pieces: 1.5 ms of a frame at
//! 2560x1440. In the card's memory it cannot be: the processor reads that 65 times slower, and the game went at 12 frames a second. So there
//! are both, and a stretch goes to the card when the engine says that it is done. The rule is the engine's own; nothing is watched, compared
//! or guessed.
//!
//! The engine forgets one thing, which nobody sees on the console because the caches are small there and what is in them reaches the memory
//! soon enough: the record of a draw that no batch takes ([`super::hooks`], `draw_described`). We say that for it.
//! `DARNER_PC_RENDER_CACHED_CHECK=1` looks for more of that kind, in the frame heaps at each of their turns and in all of it now and then.
//!
//! Exactly the bytes that were named are copied, though the console writes back whole lines of a cache: two threads that are done with
//! neighbours in one line would else put the other's old bytes over its new ones.
//!
//! What the job copies is large, and threads go on with the lasting data in it. A cache has the newest bytes whoever writes them back; of two
//! copies the last one stays, and that may have begun first. So the job looks after each [`BLOCK`] whether somebody was done with a piece of
//! it meanwhile, and copies that block again.
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hasher};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::Instant;

/// A line of a cache, and what the card's memory is best written in.
const LINE: usize = 64;
/// What the check looks at in one piece.
const PAGE: usize = 4096;
/// A large stretch is copied in blocks of this many bytes, each until nobody was at work in it.
const BLOCK: usize = 64 << 10;
/// From this many bytes on the time of a copy is taken.
const LARGE: usize = 64 << 10;
/// One stretch in [`Cached::sent`]; the bytes lie below.
const ONE: u64 = 1 << 40;

pub(crate) struct Cached {
    /// Where the processor has it, and where it finds the card's copy.
    own: usize,
    card: usize,
    len: usize,
    /// Since the last line: how many stretches ([`ONE`] each) and bytes, in one word, for threads say so thousands of times a frame; and the
    /// bytes and the nanoseconds of the large ones.
    sent: AtomicU64,
    large: AtomicU64,
    ns: AtomicU64,
    /// Of each block how often somebody was done with a piece of it; and how many blocks were copied again since the last line.
    pieces: Box<[AtomicU32]>,
    again: AtomicU64,
    /// With `DARNER_PC_RENDER_CACHED_CHECK=1`.
    watch: Option<Watch>,
}

/// What the engine said, to find what it did not.
struct Watch {
    /// What the card must have.
    shadow: Mutex<Vec<u8>>,
    /// Who said something: the place in the engine's code, how often, and of how many bytes.
    who: Mutex<HashMap<usize, (u64, u64)>>,
    /// Pages with bytes it had not said when last looked at, each with a mark of what was in it.
    open: Mutex<Vec<(usize, u64)>>,
}

impl Watch {
    fn new(len: usize) -> Watch {
        Watch { shadow: Mutex::new(vec![0; len]), who: Mutex::default(), open: Mutex::default() }
    }

    fn shadow(&self) -> MutexGuard<'_, Vec<u8>> {
        self.shadow.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Bytes that are others now than the engine last said: where a stretch of them begins, its length, and how many of it they are.
pub(crate) type Unsaid = (usize, usize, usize);

/// Whether what the engine never said is looked for.
fn checked() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("DARNER_PC_RENDER_CACHED_CHECK").is_ok_and(|v| v.trim() == "1"))
}

impl Cached {
    /// # Safety
    /// Both are `len` bytes of nought, mapped for as long as this lives, and lie alike within a [`LINE`].
    pub(crate) unsafe fn new(own: usize, card: usize, len: usize) -> Cached {
        debug_assert_eq!(own % LINE, card % LINE);
        let none = || AtomicU64::new(0);
        let pieces = (0..len.div_ceil(BLOCK)).map(|_| AtomicU32::new(0)).collect();
        Cached { own, card, len, sent: none(), large: none(), ns: none(), pieces, again: none(), watch: checked().then(|| Watch::new(len)) }
    }

    /// The engine is done with a stretch of memory: the card is to see it. `false`: nothing of it is in here.
    ///
    /// # Safety
    /// As the engine promises: the stretch is memory of its own, and nobody writes to it now.
    pub(crate) unsafe fn written_back(&self, at: usize, bytes: usize) -> bool {
        let Some((off, n)) = self.inside(at, bytes) else { return false };
        let began = (n >= LARGE).then(Instant::now);
        // (First: who is copying the block sees it, or is over before this begins.)
        self.pieces[off / BLOCK..=(off + n - 1) / BLOCK].iter().for_each(|p| _ = p.fetch_add(1, SeqCst));
        // SAFETY: inside; the rest is the caller's.
        unsafe { self.copy(off, n) };
        self.said(n, began);
        true
    }

    /// The same for a large stretch in which threads may be at work: whatever they are done with, here too, the card has their newest bytes in
    /// the end.
    ///
    /// # Safety
    /// The stretch is memory of the engine's. What is written to it meanwhile is said to be done, or comes with the next call.
    pub(crate) unsafe fn written_back_whole(&self, at: usize, bytes: usize) {
        // SAFETY: inside; the rest is the caller's.
        self.whole(at, bytes, |off, n| unsafe { self.copy(off, n) });
    }

    /// `copy` copies some bytes at a place in here.
    fn whole(&self, at: usize, bytes: usize, copy: impl Fn(usize, usize)) {
        let Some((off, n)) = self.inside(at, bytes) else { return };
        let began = Instant::now();
        let mut from = off;
        while from < off + n {
            let (block, to) = (&self.pieces[from / BLOCK], ((from / BLOCK + 1) * BLOCK).min(off + n));
            // (An end, should somebody never stop: then he is the last one to copy.)
            for _ in 0..1000 {
                let before = block.load(Acquire);
                copy(from, to - from);
                // What was copied is there before it is looked: a load does not wait for the stores in front of it.
                // SAFETY: every x86-64 processor has it.
                unsafe { std::arch::x86_64::_mm_mfence() };
                if block.load(Acquire) == before {
                    break;
                }
                self.again.fetch_add(1, Relaxed);
            }
            from = to;
        }
        self.said(n, Some(began));
    }

    /// The part of a stretch that is in here: where it begins, and its bytes.
    fn inside(&self, at: usize, bytes: usize) -> Option<(usize, usize)> {
        let (from, to) = (at.max(self.own), at.saturating_add(bytes).min(self.own + self.len));
        (from < to).then(|| (from - self.own, to - from))
    }

    /// # Safety
    /// `n` bytes at `off` are in here.
    unsafe fn copy(&self, off: usize, n: usize) {
        let from = (self.own + off) as *const u8;
        // SAFETY: the caller's.
        unsafe { send(from, (self.card + off) as *mut u8, n) };
        if let Some(w) = &self.watch {
            // SAFETY: as above.
            unsafe { std::ptr::copy_nonoverlapping(from, w.shadow().as_mut_ptr().add(off), n) };
        }
    }

    fn said(&self, n: usize, began: Option<Instant>) {
        self.sent.fetch_add(ONE + n as u64, Relaxed);
        if let Some(began) = began {
            self.large.fetch_add(n as u64, Relaxed);
            self.ns.fetch_add(began.elapsed().as_nanos() as u64, Relaxed);
        }
    }

    /// The pages of 4 KiB with bytes that are others now than the engine last said, with a mark of what is in them.
    fn open(&self, w: &Watch) -> Vec<(usize, u64)> {
        let shadow = w.shadow();
        // SAFETY: mapped for as long as this lives; that others write to it meanwhile is what is looked for.
        let own = unsafe { std::slice::from_raw_parts(self.own as *const u8, self.len) };
        let pages = own.chunks(PAGE).zip(shadow.chunks(PAGE)).enumerate().filter(|(_, (a, b))| a != b);
        pages
            .map(|(i, (a, _))| {
                let mut mark = DefaultHasher::new();
                mark.write(a);
                (i * PAGE, mark.finish())
            })
            .collect()
    }

    /// Looks at all of it, for [`Self::forgotten`] some frames later. (There are such pages at any time: what the engine is writing for the
    /// next frame.)
    pub(crate) fn look(&self) {
        if let Some(w) = &self.watch {
            let now = self.open(w);
            *w.open.lock().unwrap_or_else(|e| e.into_inner()) = now;
        }
    }

    /// Stretches (address, length) of pages that hold what they held when last looked at, and the engine still did not say so.
    pub(crate) fn forgotten(&self) -> Vec<(usize, usize)> {
        let Some(w) = &self.watch else { return Vec::new() };
        let before: HashMap<_, _> = std::mem::take(&mut *w.open.lock().unwrap_or_else(|e| e.into_inner())).into_iter().collect();
        let mut all: Vec<(usize, usize)> = Vec::new();
        for (at, _) in self.open(w).into_iter().filter(|(at, mark)| before.get(at) == Some(mark)) {
            match all.last_mut() {
                Some((from, len)) if *from + *len == self.own + at => *len += PAGE,
                _ => all.push((self.own + at, PAGE)),
            }
        }
        all
    }

    /// Whether what the engine never said is looked for.
    pub(crate) fn watched(&self) -> bool {
        self.watch.is_some()
    }

    /// The bytes of a stretch of memory that are others now than the engine last said; what lies less than two lines apart is one.
    pub(crate) fn unsaid_of(&self, at: usize, bytes: usize) -> Vec<Unsaid> {
        let (from, to) = (at.max(self.own), at.saturating_add(bytes).min(self.own + self.len));
        let Some(w) = self.watch.as_ref().filter(|_| from < to) else { return Vec::new() };
        let shadow = w.shadow();
        // SAFETY: as in [`Self::open`].
        let own = unsafe { std::slice::from_raw_parts(from as *const u8, to - from) };
        let mut all: Vec<Unsaid> = Vec::new();
        for (i, _) in own.iter().zip(&shadow[from - self.own..to - self.own]).enumerate().filter(|(_, (a, b))| a != b) {
            match all.last_mut() {
                Some((first, len, n)) if from + i < *first + *len + 2 * LINE => (*len, *n) = (from + i + 1 - *first, *n + 1),
                _ => all.push((from + i, 1, 1)),
            }
        }
        all
    }

    /// The place in the engine's code said it is done with some bytes, if that is looked for.
    pub(crate) fn said_by(&self, by: impl FnOnce() -> usize, bytes: usize) {
        if let Some(w) = &self.watch {
            let by = by();
            let mut who = w.who.lock().unwrap_or_else(|e| e.into_inner());
            let (n, sum) = who.entry(by).or_default();
            (*n, *sum) = (*n + 1, *sum + bytes as u64);
        }
    }

    /// Who said so since the last time, the most bytes first: place in the code, how often, and of how many bytes.
    pub(crate) fn who(&self) -> Vec<(usize, u64, u64)> {
        let Some(w) = &self.watch else { return Vec::new() };
        let who = std::mem::take(&mut *w.who.lock().unwrap_or_else(|e| e.into_inner()));
        let mut all: Vec<_> = who.into_iter().map(|(by, (n, bytes))| (by, n, bytes)).collect();
        all.sort_by_key(|(_, _, bytes)| std::cmp::Reverse(*bytes));
        all
    }

    /// Its bytes.
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// For the log.
    pub(crate) fn line(&self) -> String {
        let [sent, large, ns, again] = [&self.sent, &self.large, &self.ns, &self.again].map(|c| c.swap(0, Relaxed));
        format!(
            "{} stretches the engine was done with since the last line ({} MiB) copied there, the large ones ({} MiB) in {:.1} ms, {again} blocks of them \
             again because somebody was at work there",
            sent / ONE,
            (sent % ONE) >> 20,
            large >> 20,
            ns as f64 / 1e6
        )
    }
}

/// Copies into memory of the card's that the processor writes: whole lines past the caches, as that memory takes them best.
///
/// # Safety
/// Both are `bytes` long, do not overlap, and lie alike within a [`LINE`].
unsafe fn send(from: *const u8, to: *mut u8, bytes: usize) {
    let head = (from as usize).wrapping_neg() % LINE;
    let head = head.min(bytes);
    let lines = (bytes - head) / LINE * LINE;
    // SAFETY: the caller's; the parts lie one behind the other. (The game itself needs a processor with AVX2.)
    unsafe {
        std::ptr::copy_nonoverlapping(from, to, head);
        lines_of(from.add(head), to.add(head), lines);
        std::ptr::copy_nonoverlapping(from.add(head + lines), to.add(head + lines), bytes - head - lines);
        std::arch::x86_64::_mm_sfence();
    }
}

/// # Safety
/// As [`send`], with both on a line and whole lines of bytes.
#[target_feature(enable = "avx")]
unsafe fn lines_of(from: *const u8, to: *mut u8, bytes: usize) {
    use std::arch::x86_64::{_mm256_load_si256, _mm256_stream_si256};
    for at in (0..bytes).step_by(LINE) {
        // SAFETY: the caller's.
        unsafe {
            let (a, b) = (_mm256_load_si256(from.add(at).cast()), _mm256_load_si256(from.add(at + 32).cast()));
            _mm256_stream_si256(to.add(at).cast(), a);
            _mm256_stream_si256(to.add(at + 32).cast(), b);
        }
    }
}

/// Copies into memory of the card's that the processor writes: whole lines past the caches, as that memory takes them best.
/// Works for any relative alignment between `from` and `to` (streaming stores stay aligned to `to`).
///
/// # Safety
/// Both are `bytes` long and do not overlap.
pub(super) unsafe fn send_wc(from: *const u8, to: *mut u8, bytes: usize) {
    let head = ((to as usize).wrapping_neg() % LINE).min(bytes);
    let lines = (bytes - head) / LINE * LINE;
    let tail = bytes - head - lines;
    // SAFETY: the caller's; the parts lie one behind the other. (The game itself needs a processor with AVX2.)
    unsafe {
        if head != 0 {
            std::ptr::copy_nonoverlapping(from, to, head);
        }
        if lines != 0 {
            lines_of_unaligned(from.add(head), to.add(head), lines);
        }
        if tail != 0 {
            std::ptr::copy_nonoverlapping(from.add(head + lines), to.add(head + lines), tail);
        }
        wc_fence();
    }
}

/// # Safety
/// As [`send_wc`], with `to` aligned to [`LINE`] and `bytes` a multiple of [`LINE`].
#[target_feature(enable = "avx")]
unsafe fn lines_of_unaligned(from: *const u8, to: *mut u8, bytes: usize) {
    use std::arch::x86_64::{_mm256_loadu_si256, _mm256_stream_si256};
    for at in (0..bytes).step_by(LINE) {
        // SAFETY: the caller's.
        unsafe {
            let (a, b) = (_mm256_loadu_si256(from.add(at).cast()), _mm256_loadu_si256(from.add(at + 32).cast()));
            _mm256_stream_si256(to.add(at).cast(), a);
            _mm256_stream_si256(to.add(at + 32).cast(), b);
        }
    }
}

/// Flushes preceding non-temporal / write-combined stores once after a batch of [`diff_copy_wc`] calls.
#[inline]
pub(super) fn wc_fence() {
    // SAFETY: always valid on x86-64.
    unsafe { std::arch::x86_64::_mm_sfence() };
}

/// Compares `from` against CPU `shadow` in 64-byte lines aligned to `to`, streaming changed lines to write-combined `to`
/// (or all lines when `skip_clean` is false, while still counting changed bytes) and updating `shadow`.
/// When `fence` is false, the caller must call [`wc_fence`] once after the last granule if bytes were written.
/// Returns the number of bytes that differed from `shadow`.
///
/// # Safety
/// `from`, `to`, and `shadow` are valid for `bytes`, do not overlap, and `from`/`shadow` are readable and `shadow`/`to` writable.
pub(super) unsafe fn diff_copy_wc(from: *const u8, to: *mut u8, shadow: *mut u8, bytes: usize, skip_clean: bool, fence: bool) -> usize {
    let head = ((to as usize).wrapping_neg() % LINE).min(bytes);
    let lines = (bytes - head) / LINE * LINE;
    let tail = bytes - head - lines;
    let mut dirty = 0usize;
    // SAFETY: caller guarantees disjoint valid slices.
    unsafe {
        if head != 0 {
            let changed = std::slice::from_raw_parts(from, head) != std::slice::from_raw_parts(shadow, head);
            if changed {
                dirty += head;
                std::ptr::copy_nonoverlapping(from, shadow, head);
            }
            if changed || !skip_clean {
                std::ptr::copy_nonoverlapping(from, to, head);
            }
        }
        if lines != 0 {
            if std::arch::is_x86_feature_detected!("avx2") {
                dirty += diff_lines_of(from.add(head), to.add(head), shadow.add(head), lines, skip_clean);
            } else {
                dirty += diff_lines_scalar(from.add(head), to.add(head), shadow.add(head), lines, skip_clean);
            }
        }
        if tail != 0 {
            let off = head + lines;
            let changed = std::slice::from_raw_parts(from.add(off), tail) != std::slice::from_raw_parts(shadow.add(off), tail);
            if changed {
                dirty += tail;
                std::ptr::copy_nonoverlapping(from.add(off), shadow.add(off), tail);
            }
            if changed || !skip_clean {
                std::ptr::copy_nonoverlapping(from.add(off), to.add(off), tail);
            }
        }
        if fence && (dirty != 0 || !skip_clean) {
            wc_fence();
        }
    }
    dirty
}

/// # Safety
/// As [`diff_copy_wc`], with `to` aligned to [`LINE`] and `bytes` a multiple of [`LINE`].
#[target_feature(enable = "avx2")]
unsafe fn diff_lines_of(from: *const u8, to: *mut u8, shadow: *mut u8, bytes: usize, skip_clean: bool) -> usize {
    use std::arch::x86_64::{_mm256_loadu_si256, _mm256_or_si256, _mm256_storeu_si256, _mm256_stream_si256, _mm256_testz_si256, _mm256_xor_si256};
    let mut dirty = 0usize;
    let mut at = 0usize;
    if skip_clean {
        while at + 4 * LINE <= bytes {
            // SAFETY: caller's bounds and alignment.
            unsafe {
                let d0 = _mm256_or_si256(
                    _mm256_xor_si256(_mm256_loadu_si256(from.add(at).cast()), _mm256_loadu_si256(shadow.add(at).cast())),
                    _mm256_xor_si256(_mm256_loadu_si256(from.add(at + 32).cast()), _mm256_loadu_si256(shadow.add(at + 32).cast())),
                );
                let d1 = _mm256_or_si256(
                    _mm256_xor_si256(_mm256_loadu_si256(from.add(at + 64).cast()), _mm256_loadu_si256(shadow.add(at + 64).cast())),
                    _mm256_xor_si256(_mm256_loadu_si256(from.add(at + 96).cast()), _mm256_loadu_si256(shadow.add(at + 96).cast())),
                );
                let d2 = _mm256_or_si256(
                    _mm256_xor_si256(_mm256_loadu_si256(from.add(at + 128).cast()), _mm256_loadu_si256(shadow.add(at + 128).cast())),
                    _mm256_xor_si256(_mm256_loadu_si256(from.add(at + 160).cast()), _mm256_loadu_si256(shadow.add(at + 160).cast())),
                );
                let d3 = _mm256_or_si256(
                    _mm256_xor_si256(_mm256_loadu_si256(from.add(at + 192).cast()), _mm256_loadu_si256(shadow.add(at + 192).cast())),
                    _mm256_xor_si256(_mm256_loadu_si256(from.add(at + 224).cast()), _mm256_loadu_si256(shadow.add(at + 224).cast())),
                );
                let any = _mm256_or_si256(_mm256_or_si256(d0, d1), _mm256_or_si256(d2, d3));
                if _mm256_testz_si256(any, any) == 0 {
                    for k in 0..4 {
                        let o = at + k * LINE;
                        let fa = _mm256_loadu_si256(from.add(o).cast());
                        let fb = _mm256_loadu_si256(from.add(o + 32).cast());
                        let sa = _mm256_loadu_si256(shadow.add(o).cast());
                        let sb = _mm256_loadu_si256(shadow.add(o + 32).cast());
                        let d = _mm256_or_si256(_mm256_xor_si256(fa, sa), _mm256_xor_si256(fb, sb));
                        if _mm256_testz_si256(d, d) == 0 {
                            dirty += LINE;
                            _mm256_storeu_si256(shadow.add(o).cast(), fa);
                            _mm256_storeu_si256(shadow.add(o + 32).cast(), fb);
                            _mm256_stream_si256(to.add(o).cast(), fa);
                            _mm256_stream_si256(to.add(o + 32).cast(), fb);
                        }
                    }
                }
            }
            at += 4 * LINE;
        }
    }
    while at < bytes {
        // SAFETY: caller's bounds and alignment.
        unsafe {
            let fa = _mm256_loadu_si256(from.add(at).cast());
            let fb = _mm256_loadu_si256(from.add(at + 32).cast());
            let sa = _mm256_loadu_si256(shadow.add(at).cast());
            let sb = _mm256_loadu_si256(shadow.add(at + 32).cast());
            let diff = _mm256_or_si256(_mm256_xor_si256(fa, sa), _mm256_xor_si256(fb, sb));
            let changed = _mm256_testz_si256(diff, diff) == 0;
            if changed {
                dirty += LINE;
                _mm256_storeu_si256(shadow.add(at).cast(), fa);
                _mm256_storeu_si256(shadow.add(at + 32).cast(), fb);
            }
            if changed || !skip_clean {
                _mm256_stream_si256(to.add(at).cast(), fa);
                _mm256_stream_si256(to.add(at + 32).cast(), fb);
            }
        }
        at += LINE;
    }
    dirty
}

/// Scalar fallback when AVX2 is unavailable.
///
/// # Safety
/// As [`diff_lines_of`].
unsafe fn diff_lines_scalar(from: *const u8, to: *mut u8, shadow: *mut u8, bytes: usize, skip_clean: bool) -> usize {
    let mut dirty = 0usize;
    for at in (0..bytes).step_by(LINE) {
        // SAFETY: caller's bounds.
        unsafe {
            let f = std::slice::from_raw_parts(from.add(at), LINE);
            let s = std::slice::from_raw_parts_mut(shadow.add(at), LINE);
            let changed = f != s;
            if changed {
                dirty += LINE;
                s.copy_from_slice(f);
            }
            if changed || !skip_clean {
                std::ptr::copy_nonoverlapping(from.add(at), to.add(at), LINE);
            }
        }
    }
    dirty
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(align(64))]
    struct Memory([u8; 1 << 14]);

    #[test]
    fn exactly_what_the_engine_names_is_copied() {
        let (mut own, mut card) = (Box::new(Memory([0; 1 << 14])), Box::new(Memory([0; 1 << 14])));
        own.0.iter_mut().enumerate().for_each(|(i, b)| *b = (i * 7 % 251 + 1) as u8);
        let at = own.0.as_ptr() as usize;
        // The memory in here begins a line into the test's and ends a line before its end.
        let (from, len) = (at + LINE, own.0.len() - 2 * LINE);
        // SAFETY: the test's memory, which outlives it.
        let mut c = unsafe { Cached::new(from, card.0.as_mut_ptr() as usize + LINE, len) };
        c.watch = Some(Watch::new(len));
        let mut must = vec![0u8; own.0.len()];
        // Within a line, over the edge of one, whole ones, many with a piece at both ends, and nothing.
        for (off, n) in [(70, 5), (190, 10), (256, 128), (1001, 3333), (5000, 0)] {
            // SAFETY: as above.
            assert_eq!(unsafe { c.written_back(at + off, n) }, n != 0);
            must[off..off + n].copy_from_slice(&own.0[off..off + n]);
            assert!(card.0[..] == must[..], "{off}+{n}");
        }
        // What begins before the memory or ends behind it: the part inside. What lies outside: nothing.
        let end = own.0.len();
        for (off, n, inside) in [(0, 80, LINE..80), (end - 100, 100, end - 100..end - LINE), (0, LINE, 0..0), (end - LINE, 64, 0..0)] {
            // SAFETY: as above.
            assert_eq!(unsafe { c.written_back(at + off, n) }, !inside.is_empty());
            must[inside.clone()].copy_from_slice(&own.0[inside]);
            assert!(card.0[..] == must[..], "{off}+{n}");
        }
        let line = c.line();
        assert!(line.starts_with("6 stretches the engine was done with since the last line (0 MiB)"), "{line}");
        assert!(c.line().starts_with("0 stretches"));
        // Everything said: nothing is missing. A byte written and not said: its page is.
        // SAFETY: as above.
        unsafe { c.written_back(from, len) };
        c.look();
        assert_eq!((c.forgotten(), c.unsaid_of(from, len)), (vec![], vec![]));
        for i in [5000, 5007, 5200] {
            own.0[LINE + i] ^= 1;
        }
        assert_eq!(c.unsaid_of(from, len), vec![(from + 5000, 8, 2), (from + 5200, 1, 1)]);
        assert_eq!((c.unsaid_of(from + 4990, 10), c.unsaid_of(from + 5001, 100)), (vec![], vec![(from + 5007, 1, 1)]));
        // Two pages with something new, one of which goes on changing: the other was forgotten.
        own.0[LINE + 9000] ^= 1;
        c.look();
        own.0[LINE + 9001] ^= 1;
        assert_eq!((c.forgotten(), c.forgotten()), (vec![(from + 4096, 4096)], vec![]));
        // Who said what, once.
        [(7, 100), (9, 5000), (7, 200)].into_iter().for_each(|(by, n)| c.said_by(|| by, n));
        assert_eq!((c.who(), c.who()), (vec![(9, 1, 5000), (7, 2, 300)], vec![]));
    }

    /// Somebody changes a word and is done with it between the moment a block is read and the one it is written to the card.
    #[test]
    fn the_newest_bytes_stay_whoever_copies_last() {
        const LEN: usize = 3 * BLOCK + 4096;
        let room = || vec![0u64; LEN / 8 + 8];
        let (own, card) = (room(), room());
        let line = |v: &[u64]| (v.as_ptr() as usize).next_multiple_of(LINE);
        let (from, to) = (line(&own), line(&card));
        // SAFETY: the test's memory, which outlives it.
        let c = unsafe { Cached::new(from, to, LEN) };
        let words = |at: usize| (0..LEN / 4).map(move |i| unsafe { ((at + 4 * i) as *const u32).read_volatile() });
        let word = |off: usize, value: u32| unsafe { ((from + off) as *mut u32).write_volatile(value) };
        let blocks = Mutex::new(Vec::new());
        // SAFETY: as above, for all of these; nobody but this thread is there.
        c.whole(from, LEN, |off, n| unsafe {
            let read = std::slice::from_raw_parts((from + off) as *const u8, n).to_vec();
            let mut blocks = blocks.lock().unwrap();
            blocks.push(off / BLOCK);
            match blocks[..] {
                // In the block at work: twice, so that it is copied three times. In one that comes later, and in one that is over.
                [0] | [0, 0] => (word(8, 5 + blocks.len() as u32), c.written_back(from + 8, 4)),
                [0, 0, 0] => (word(BLOCK + 8, 8), c.written_back(from + BLOCK + 8, 4)),
                [0, 0, 0, 1] => (word(12, 9), c.written_back(from + 12, 4)),
                _ => ((), true),
            };
            std::ptr::copy_nonoverlapping(read.as_ptr(), (to + off) as *mut u8, n);
        });
        assert_eq!(*blocks.lock().unwrap(), [0, 0, 0, 1, 2, 3]);
        assert_eq!(words(to).take(4).collect::<Vec<_>>(), [0, 0, 7, 9]);
        assert!(words(from).eq(words(to)), "old bytes over new ones");
        let line = c.line();
        assert!(line.starts_with("5 stretches") && line.contains(", 2 blocks of them again"), "{line}");
        // A stretch within: just that.
        // SAFETY: as above.
        unsafe {
            (0..LEN / 4).for_each(|i| ((from + 4 * i) as *mut u32).write(77));
            c.written_back_whole(from + BLOCK - 100, BLOCK + 200);
        }
        let there: Vec<_> = words(to).enumerate().filter(|(_, w)| *w == 77).map(|(i, _)| i).collect();
        assert_eq!((there[0], there.len(), there[there.len() - 1]), ((BLOCK - 100) / 4, (BLOCK + 200) / 4, (2 * BLOCK + 100) / 4 - 1));
    }

    #[test]
    fn send_wc_handles_unaligned_source_and_dest_offsets() {
        let mut src = vec![0u8; 1 << 14];
        let mut dst = vec![0xaa; 1 << 14];
        for (i, b) in src.iter_mut().enumerate() {
            *b = (i.wrapping_mul(37) ^ (i >> 3)) as u8;
        }
        for &(so, doff, len) in &[(0, 0, 0), (1, 13, 17), (5, 32, 64), (7, 1, 255), (19, 3, 256), (3, 17, 513), (63, 61, 1024), (0, 64, 4096)] {
            dst.fill(0xaa);
            // SAFETY: disjoint heap buffers within `1 << 14`.
            unsafe { send_wc(src.as_ptr().add(so), dst.as_mut_ptr().add(doff), len) };
            assert!(dst[..doff].iter().all(|&b| b == 0xaa), "clobbered before dst ({so},{doff},{len})");
            assert_eq!(&dst[doff..doff + len], &src[so..so + len], "mismatch ({so},{doff},{len})");
            assert!(dst[doff + len..].iter().all(|&b| b == 0xaa), "clobbered after dst ({so},{doff},{len})");
        }
    }

    #[test]
    fn diff_copy_wc_writes_only_changed_lines_and_handles_probe_mode() {
        let mut src = vec![0x22u8; 4096];
        let mut shadow = vec![0x22u8; 4096];
        let mut dst = vec![0x99u8; 4096];
        // SAFETY: disjoint heap buffers.
        let d0 = unsafe { diff_copy_wc(src.as_ptr().add(3), dst.as_mut_ptr().add(13), shadow.as_mut_ptr().add(7), 1024, true, true) };
        assert_eq!(d0, 0);
        assert!(dst.iter().all(|&b| b == 0x99));
        src[5] = 0x77;
        src[3 + 300] = 0x55;
        src[3 + 1023] = 0x33;
        let d1 = unsafe { diff_copy_wc(src.as_ptr().add(3), dst.as_mut_ptr().add(13), shadow.as_mut_ptr().add(7), 1024, true, false) };
        wc_fence();
        assert!(d1 > 0 && d1 < 1024, "dirty={d1}");
        assert_eq!(dst[13 + 2], 0x77);
        assert_eq!(dst[13 + 300], 0x55);
        assert_eq!(dst[13 + 1023], 0x33);
        assert_eq!(shadow[7 + 300], 0x55);
        assert_eq!(dst[13 + 700], 0x99, "clean line should remain untouched");
        let d2 = unsafe { diff_copy_wc(src.as_ptr().add(3), dst.as_mut_ptr().add(13), shadow.as_mut_ptr().add(7), 1024, false, true) };
        assert_eq!(d2, 0);
        assert_eq!(&dst[13..13 + 1024], &src[3..3 + 1024]);
    }
}

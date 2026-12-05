//! A benchmark tool, not a game feature: the remote block of the city
//! camera bench kit (TrustNo1's `gta-bench-kit`), the block of Darner's
//! main-line `darner-gpu` `remote.rs` with the same layout. Nothing runs
//! unless `DARNER_REMOTE=<name>` is set: each hook below is then one
//! `OnceLock` read and a branch.
//!
//! The block (`DARNER_REMOTE=<name>`): a page-file mapping of 0x2000 bytes,
//! named the switch's value verbatim, through which a tool outside the
//! process drives a run nobody sits at: pinned title memory, scripted pads
//! and the tool's tags for the benchmark record (`crate::bench`). A Python
//! tool opens the same one with `mmap.mmap(-1, 0x2000, tagname=name)`
//! (the kit's `vremote.py`); either side may be first. When the mapping
//! cannot be made, one warning is logged and the run goes on without it.
//!
//! The layout is the kit's version 4, unchanged, so the kit's tools work as
//! they are. Version 4 adds only the in-game route's two words (route_state,
//! route_go; `crate::route`) to version 3, in two words 3 left free. The block
//! says 4 only when `DARNER_BENCH_ROUTE` is set; otherwise it says 3, which
//! the kit's tools before the route accept and the route's own tool refuses.
//! All fields are little-endian. The layer writes only the first part, the
//! tool only the second.
//!
//! Layer writes, tool reads:
//!
//! | Offset | Type | Field |
//! |---|---|---|
//! | 0x000 | u32 | magic 0x314D5256 (`VRM1`), stored last when the block is opened |
//! | 0x004 | u32 | version: 4 with `DARNER_BENCH_ROUTE` set, else 3 (3 has no route) |
//! | 0x008 | u32 | the process id |
//! | 0x00C | u32 | pad slots, 4 |
//! | 0x010 | u64 | frames: the title's Presents so far, stored once per Present after its pins were written |
//! | 0x018 | u64 | frame_micros: Unix time in microseconds of that Present |
//! | 0x020 | u64 | polls: pad polls so far |
//! | 0x028 | u64 | window_lo: pins are accepted only inside `[lo, hi)`; 1 << 32 |
//! | 0x030 | u64 | window_hi: 1 << 40 (the layer keeps title memory from 4 GiB up to 40 bits by default: `darner_hle` xmem `address_range`) |
//! | 0x038 | u32 | shot_taken: the last shot_request seen (no picture is taken, see below) |
//! | 0x040 | u32 x 4 | pad_seen: per slot, the seq of the pad record given to the title at the last poll |
//! | 0x050 | u64 | drawn: draws run on the host so far, as of that Present |
//! | 0x058 | u32 x 8 | patch_status: always 0 (no code patches here) |
//! | 0x078 | u32 | tags_seen: the tags_seq of the last tag record taken |
//! | 0x07C | u32 | route_state: the route the layer flies itself (`crate::route`): phase in the low byte (0 idle, 1 holding the first point, 2 flying, 3 holding the last point, 4 done, 5 given up, 6 no route file), above it the share of the checked steps that had the player's body, in thousandths |
//! | 0x080 | 64 x { u32 status; u32 applied } | pin_status: 0 never tried, 1 written, 2 refused (outside the window, len 0 or over 64), 3 the store faulted (memory not there or not writable); applied counts successful writes, wrapping |
//!
//! Tool writes, layer reads:
//!
//! | Offset | Type | Field |
//! |---|---|---|
//! | 0x400 | 4 x 40 bytes | pad: { u32 seq; u32 mode; u32 buttons; f32 lt, rt, lx, ly, rx, ry; u32 reserved } |
//! | 0x600 | u32 | shot_request |
//! | 0x604 | u32 | route_go: a new nonzero value (other than the one at the block's opening) starts the route `DARNER_BENCH_ROUTE` names (`crate::route`) |
//! | 0x608 | u8 x 1016 | shot_path |
//! | 0xA00 | u32 | pins_seq: the seqlock of the whole pin table |
//! | 0xA40 | 64 x 80 bytes | pin: { u64 address; u32 len (1 to 64); u32 on (bit 0: written at every Present; bit 1: at every pad poll); u8 bytes[64] } |
//! | 0x1E40 | u32 + u32 + 8 x 40 bytes | patch_seq, heartbeat, patch table: not read |
//! | 0x1FC0 | u32 | tags_seq: the seqlock of the tag record |
//! | 0x1FC4 | u32 | segment: the tool's id of the part of its route |
//! | 0x1FC8 | f32 x 6 | x, y, z, heading, speed, spare |
//!
//! Pads. Mode 0: what the host gave passes through; 1: this record is the
//! pad; 2: no pad in the slot. Buttons in `gameinput`'s layout (MENU 1,
//! VIEW 2, A 4, B 8, X 0x10, Y 0x20, ...). Each record is a seqlock: the
//! tool makes seq odd, writes, makes it even; the layer takes a record only
//! when its seq is even and unchanged across the read, else keeps the
//! slot's last good one (at first, mode 0). Taken at `gameinput`'s poll
//! (`darner_hle`, every 8 ms on its poll thread), before the layer's hold at the
//! menu (`held_at_menu`): while the layer makes the title's pipelines a
//! scripted pad is held at rest like a real one.
//!
//! Pins. The table is copied out under pins_seq (a torn copy reuses the
//! last good one). Every entry with a bit of the moment (Present or poll)
//! is refused outside the window or with len 0 or over 64; otherwise its
//! bytes are stored at its address by a plain copy in this process
//! ([`store`]), not by `WriteProcessMemory`: the store is to darner what a
//! store of the title's is. Write-watched heaps get the kernel's dirty bit
//! for it, and a block the guards made read-only (`crate::watch`) faults
//! into their handler, which notes the block written and opens it, as for
//! the title. A kernel write would pass the guards unseen (a host copy
//! taken before would keep the old bytes) and, from outside at every
//! Present and poll, held the process's address-space lock against
//! `GetWriteWatch` (about 8 fps in the city with pins so). A store the
//! layer's handlers do not serve (memory that is not there) reaches the
//! copy routine's own handler, registered last, and fails cleanly: status
//! 3. The crash reporter, registered before it, logs such a fault as a
//! first-chance exception, so a pin that failed is not tried again until
//! the tool writes the table again (a new pins_seq).
//!
//! Tags. At each Present, after the pins, the tag record is copied when its
//! seq is even, unchanged across the copy, and not the value tags_seq had
//! when the block was opened (a record left by a tool of an earlier run is
//! not taken). The last few are kept with the Present they were first taken
//! at; the record's row of Present n takes the newest taken at or before n.
//!
//! Route. With `DARNER_BENCH_ROUTE` set, a pad poll and a Present after
//! the pins also take one step of the in-game route (`crate::route`),
//! started by route_go; at a Present the route gives the tag record itself,
//! taken as one the tool wrote. route_go left from an earlier run (the value
//! at the block's opening) does not start it.
//!
//! Not here (the camera route does not use them): code patches
//! (the patch table is not read; patch_status stays 0) and screenshots
//! (shot_taken follows shot_request with a warning and no picture: a kit
//! run with `-Shots` waits for files that never come).
//!
//! When the block is opened, magic is cleared first, the layer's counters
//! are zeroed, the header is written and magic stored last, so a tool that
//! waits for magic sees this run's values. The tool's half carries over.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
use std::sync::{Mutex, OnceLock};

/// The block's size in bytes.
pub const SIZE: usize = 0x2000;
/// `VRM1`, little-endian.
pub const MAGIC: u32 = 0x314D_5256;
/// The kit's version 4 (with the route), said with `DARNER_BENCH_ROUTE` set.
pub const VERSION: u32 = 4;
/// Version 3 (the tag record, no route), said without it.
pub const VERSION_WITHOUT_ROUTE: u32 = 3;
/// Pad slots in the block.
pub const PADS: usize = 4;
/// Entries in the pin table.
pub const PINS: usize = 64;
/// The longest pin, in bytes.
pub const PIN_BYTES: usize = 64;
/// Where pins are accepted: title memory, from 4 GiB to 40 bits.
pub const WINDOW: (u64, u64) = (1 << 32, 1 << 40);

const MAGIC_AT: usize = 0x000;
const VERSION_AT: usize = 0x004;
const PID_AT: usize = 0x008;
const PADS_AT: usize = 0x00C;
const FRAMES_AT: usize = 0x010;
const FRAME_MICROS_AT: usize = 0x018;
const POLLS_AT: usize = 0x020;
const WINDOW_LO_AT: usize = 0x028;
const WINDOW_HI_AT: usize = 0x030;
const SHOT_TAKEN_AT: usize = 0x038;
const PAD_SEEN_AT: usize = 0x040;
const DRAWN_AT: usize = 0x050;
const PATCH_STATUS_AT: usize = 0x058;
const PATCHES: usize = 8;
const TAGS_SEEN_AT: usize = 0x078;
const ROUTE_STATE_AT: usize = 0x07C;
const PIN_STATUS_AT: usize = 0x080;
const PIN_STATUS_LEN: usize = 8;
const PAD_AT: usize = 0x400;
const PAD_LEN: usize = 40;
const SHOT_REQUEST_AT: usize = 0x600;
const ROUTE_GO_AT: usize = 0x604;
const PINS_SEQ_AT: usize = 0xA00;
const PIN_AT: usize = 0xA40;
const PIN_LEN: usize = 80;
const TAGS_SEQ_AT: usize = 0x1FC0;

const _: () = assert!(PATCH_STATUS_AT + 4 * PATCHES <= TAGS_SEEN_AT);
const _: () = assert!(TAGS_SEEN_AT + 4 <= ROUTE_STATE_AT && ROUTE_STATE_AT + 4 <= PIN_STATUS_AT);
const _: () = assert!(PIN_STATUS_AT + PIN_STATUS_LEN * PINS <= PAD_AT);
const _: () = assert!(SHOT_REQUEST_AT + 4 <= ROUTE_GO_AT && ROUTE_GO_AT + 4 <= 0x608); // shot_path
const _: () = assert!(PAD_AT + PAD_LEN * PADS <= SHOT_REQUEST_AT);
const _: () = assert!(PIN_AT + PIN_LEN * PINS <= 0x1E40);
const _: () = assert!(TAGS_SEQ_AT + 32 <= SIZE);

/// pin_status values.
pub const PIN_WRITTEN: u32 = 1;
pub const PIN_REFUSED: u32 = 2;
pub const PIN_FAILED: u32 = 3;

/// Bits of a pin's `on`: written at every Present, at every pad poll.
pub const PIN_AT_PRESENT: u32 = 1;
pub const PIN_AT_POLL: u32 = 2;

/// A pad reading the tool gave: triggers 0 to 1, sticks -1 to 1 (up
/// positive), buttons in `gameinput`'s layout.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Reading {
    pub buttons: u32,
    pub left_trigger: f32,
    pub right_trigger: f32,
    pub left_x: f32,
    pub left_y: f32,
    pub right_x: f32,
    pub right_y: f32,
}

/// What a pad slot is at a poll.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Slot {
    /// What the host gave passes through.
    Real,
    /// This reading is the pad.
    Scripted(Reading),
    /// No pad in the slot.
    Empty,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PadRecord {
    seq: u32,
    mode: u32,
    reading: Reading,
}

impl PadRecord {
    fn slot(&self) -> Slot {
        match self.mode {
            1 => Slot::Scripted(self.reading),
            2 => Slot::Empty,
            _ => Slot::Real,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Pin {
    address: u64,
    len: u32,
    on: u32,
    bytes: [u8; PIN_BYTES],
}

const PIN_OFF: Pin = Pin { address: 0, len: 0, on: 0, bytes: [0; PIN_BYTES] };

/// The last good pin table, the pins_seq it was read under, and per pin
/// the pins_seq at which its store faulted (not tried again under it).
struct Pinning {
    table: Box<[Pin; PINS]>,
    seq: u32,
    failed: [Option<u32>; PINS],
}

/// One tag record as taken: tags_seq, segment, then the bits of x, y, z,
/// heading, speed and spare (f32).
pub type Tags = [u32; 8];

const TAGS_KEPT: usize = 16;

#[derive(Default)]
struct TagsTaken {
    records: [(u64, Tags); TAGS_KEPT],
    len: usize,
}

impl TagsTaken {
    fn newest(&self) -> Option<&(u64, Tags)> {
        self.len.checked_sub(1).map(|i| &self.records[i])
    }

    fn push(&mut self, record: (u64, Tags)) {
        if self.len == TAGS_KEPT {
            self.records.rotate_left(1);
            self.records[TAGS_KEPT - 1] = record;
        } else {
            self.records[self.len] = record;
            self.len += 1;
        }
    }

    fn at(&self, present: u64) -> Option<(u64, Tags)> {
        self.records[..self.len].iter().rev().find(|&&(at, _)| at <= present).copied()
    }
}

/// A view of the page-file mapping, kept for the rest of the process.
struct Mapping {
    view: *mut u8,
}

impl Mapping {
    /// Creates the mapping named `name` or opens it when it exists; the
    /// error is `GetLastError`'s.
    fn open(name: &std::ffi::OsStr) -> Result<Mapping, u32> {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE};
        use windows_sys::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile, PAGE_READWRITE,
        };
        let wide: Vec<u16> = name.encode_wide().chain(Some(0)).collect();
        // SAFETY: a NUL-terminated name; a section on the page file.
        unsafe {
            let handle = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                std::ptr::null(),
                PAGE_READWRITE,
                0,
                SIZE as u32,
                wide.as_ptr(),
            );
            if handle.is_null() {
                return Err(GetLastError());
            }
            let view = MapViewOfFile(handle, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, SIZE).Value.cast::<u8>();
            if view.is_null() {
                let error = GetLastError();
                CloseHandle(handle);
                return Err(error);
            }
            // The handle stays open with the view, for the process's life.
            Ok(Mapping { view })
        }
    }
}

/// The block's logic over `SIZE` bytes at `base`, pins accepted in
/// `window` (`[lo, hi)`).
pub struct Block {
    base: *mut u8,
    window: (u64, u64),
    pads: Mutex<[PadRecord; PADS]>,
    pins: Mutex<Pinning>,
    tags_opened: AtomicU32,
    tags: Mutex<TagsTaken>,
    /// Shot requests seen, for one warning.
    shots: AtomicU32,
    /// Whether the in-game route is on (`DARNER_BENCH_ROUTE` set): version
    /// 4, and the route's step at each poll and Present.
    route: bool,
    /// route_go as it was when the block was opened: that value does not
    /// start the route.
    route_opened: AtomicU32,
}

// SAFETY: the shared bytes are reached only atomically or volatilely; our
// own state is behind mutexes.
unsafe impl Send for Block {}
// SAFETY: as above.
unsafe impl Sync for Block {}

impl Block {
    /// # Safety
    /// `base` is 8-byte aligned and `SIZE` bytes there stay readable and
    /// writable for as long as the block is used.
    unsafe fn new(base: *mut u8, window: (u64, u64)) -> Block {
        Block {
            base,
            window,
            pads: Mutex::new([PadRecord::default(); PADS]),
            pins: Mutex::new(Pinning { table: Box::new([PIN_OFF; PINS]), seq: 0, failed: [None; PINS] }),
            tags_opened: AtomicU32::new(0),
            tags: Mutex::new(TagsTaken::default()),
            shots: AtomicU32::new(0),
            route: false,
            route_opened: AtomicU32::new(0),
        }
    }

    /// The same block with the in-game route on or off.
    fn with_route(self, route: bool) -> Block {
        Block { route, ..self }
    }

    fn u32_at(&self, offset: usize) -> &AtomicU32 {
        debug_assert!(offset + 4 <= SIZE && offset.is_multiple_of(4));
        // SAFETY: inside the block (`new`'s contract), aligned; every access
        // to these bytes from this process is atomic.
        unsafe { AtomicU32::from_ptr(self.base.add(offset).cast()) }
    }

    fn u64_at(&self, offset: usize) -> &AtomicU64 {
        debug_assert!(offset + 8 <= SIZE && offset.is_multiple_of(8));
        // SAFETY: as in `u32_at`, 8-aligned.
        unsafe { AtomicU64::from_ptr(self.base.add(offset).cast()) }
    }

    /// The layer's header: magic cleared first and stored last, the
    /// layer's counters zeroed between. shot_taken is kept.
    fn announce(&self) {
        self.u32_at(MAGIC_AT).store(0, Ordering::Relaxed);
        fence(Ordering::Release);
        for at in [FRAMES_AT, FRAME_MICROS_AT, POLLS_AT, DRAWN_AT] {
            self.u64_at(at).store(0, Ordering::Relaxed);
        }
        for slot in 0..PADS {
            self.u32_at(PAD_SEEN_AT + 4 * slot).store(0, Ordering::Relaxed);
        }
        for word in 0..PINS * PIN_STATUS_LEN / 4 {
            self.u32_at(PIN_STATUS_AT + 4 * word).store(0, Ordering::Relaxed);
        }
        for i in 0..PATCHES {
            self.u32_at(PATCH_STATUS_AT + 4 * i).store(0, Ordering::Relaxed);
        }
        self.u32_at(TAGS_SEEN_AT).store(0, Ordering::Relaxed);
        self.u32_at(ROUTE_STATE_AT).store(0, Ordering::Relaxed);
        let go = self.u32_at(ROUTE_GO_AT).load(Ordering::Acquire);
        self.route_opened.store(go, Ordering::Relaxed);
        let opened = self.u32_at(TAGS_SEQ_AT).load(Ordering::Acquire);
        self.tags_opened.store(opened, Ordering::Relaxed);
        let version = if self.route { VERSION } else { VERSION_WITHOUT_ROUTE };
        self.u32_at(VERSION_AT).store(version, Ordering::Relaxed);
        self.u32_at(PID_AT).store(std::process::id(), Ordering::Relaxed);
        self.u32_at(PADS_AT).store(PADS as u32, Ordering::Relaxed);
        self.u64_at(WINDOW_LO_AT).store(self.window.0, Ordering::Relaxed);
        self.u64_at(WINDOW_HI_AT).store(self.window.1, Ordering::Relaxed);
        self.u32_at(MAGIC_AT).store(MAGIC, Ordering::Release);
    }

    fn read_pad(&self, slot: usize) -> Option<PadRecord> {
        let at = PAD_AT + slot * PAD_LEN;
        let seq = self.u32_at(at).load(Ordering::Acquire);
        if seq & 1 != 0 {
            return None;
        }
        let word = |i: usize| self.u32_at(at + 4 * i).load(Ordering::Relaxed);
        let record = PadRecord {
            seq,
            mode: word(1),
            reading: Reading {
                buttons: word(2),
                left_trigger: f32::from_bits(word(3)),
                right_trigger: f32::from_bits(word(4)),
                left_x: f32::from_bits(word(5)),
                left_y: f32::from_bits(word(6)),
                right_x: f32::from_bits(word(7)),
                right_y: f32::from_bits(word(8)),
            },
        };
        fence(Ordering::Acquire);
        (self.u32_at(at).load(Ordering::Relaxed) == seq).then_some(record)
    }

    /// At a pad poll: what each slot is; the pins for polls and a route
    /// step; polls counted.
    fn poll(&self) -> [Slot; PADS] {
        let mut last = self.pads.lock().unwrap_or_else(|e| e.into_inner());
        let slots = std::array::from_fn(|slot| {
            if let Some(record) = self.read_pad(slot) {
                last[slot] = record;
            }
            self.u32_at(PAD_SEEN_AT + 4 * slot).store(last[slot].seq, Ordering::Relaxed);
            last[slot].slot()
        });
        drop(last);
        self.apply_pins(PIN_AT_POLL);
        self.route_step(None);
        let polls = self.u64_at(POLLS_AT);
        polls.store(polls.load(Ordering::Relaxed).wrapping_add(1), Ordering::Release);
        slots
    }

    /// The pin table and its seq, when pins_seq is even and unchanged
    /// across the copy.
    fn read_pins(&self) -> Option<(u32, Box<[Pin; PINS]>)> {
        let seq = self.u32_at(PINS_SEQ_AT).load(Ordering::Acquire);
        if seq & 1 != 0 {
            return None;
        }
        let mut pins = Box::new([PIN_OFF; PINS]);
        for (i, pin) in pins.iter_mut().enumerate() {
            let at = PIN_AT + i * PIN_LEN;
            pin.address = self.u64_at(at).load(Ordering::Relaxed);
            pin.len = self.u32_at(at + 8).load(Ordering::Relaxed);
            pin.on = self.u32_at(at + 12).load(Ordering::Relaxed);
            for (j, chunk) in pin.bytes.chunks_exact_mut(8).enumerate() {
                let word = self.u64_at(at + 16 + 8 * j).load(Ordering::Relaxed);
                chunk.copy_from_slice(&word.to_le_bytes());
            }
        }
        fence(Ordering::Acquire);
        (self.u32_at(PINS_SEQ_AT).load(Ordering::Relaxed) == seq).then_some((seq, pins))
    }

    /// Writes every pin whose `on` has a bit of `when`, and records how it
    /// went. `store` does the writing (the tests pass their own).
    fn apply_pins_with(&self, when: u32, store: impl Fn(u64, &[u8]) -> bool) {
        let mut state = self.pins.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((seq, table)) = self.read_pins()
            && seq != state.seq
        {
            state.table = table;
            state.seq = seq;
        }
        let seq = state.seq;
        for i in 0..PINS {
            let pin = state.table[i];
            if pin.on & when == 0 || state.failed[i] == Some(seq) {
                continue;
            }
            let status_at = PIN_STATUS_AT + i * PIN_STATUS_LEN;
            let len = pin.len as usize;
            let inside = pin
                .address
                .checked_add(u64::from(pin.len))
                .is_some_and(|end| pin.address >= self.window.0 && end <= self.window.1);
            let status = if !inside || len == 0 || len > PIN_BYTES {
                PIN_REFUSED
            } else if store(pin.address, &pin.bytes[..len]) {
                state.failed[i] = None;
                let applied = self.u32_at(status_at + 4);
                applied.store(applied.load(Ordering::Relaxed).wrapping_add(1), Ordering::Relaxed);
                PIN_WRITTEN
            } else {
                state.failed[i] = Some(seq);
                tracing::warn!(
                    pin = i,
                    address = format_args!("{:#x}", pin.address),
                    len,
                    "remote pin: the store faulted (memory not there or not writable); \
                     not tried again until the tool writes the table"
                );
                PIN_FAILED
            };
            self.u32_at(status_at).store(status, Ordering::Release);
        }
    }

    fn apply_pins(&self, when: u32) {
        self.apply_pins_with(when, store);
    }

    /// A shot request: acknowledged, never taken (no pictures in darner).
    fn shot(&self) {
        let request = self.u32_at(SHOT_REQUEST_AT).load(Ordering::Acquire);
        if request != self.u32_at(SHOT_TAKEN_AT).load(Ordering::Relaxed) {
            if self.shots.fetch_add(1, Ordering::Relaxed) == 0 {
                tracing::warn!("remote screenshot asked for: this remote block takes no pictures");
            }
            self.u32_at(SHOT_TAKEN_AT).store(request, Ordering::Release);
        }
    }

    fn read_tags(&self) -> Option<Tags> {
        let seq = self.u32_at(TAGS_SEQ_AT).load(Ordering::Acquire);
        if seq & 1 != 0 {
            return None;
        }
        let mut tags: Tags = [seq; 8];
        for (i, word) in tags.iter_mut().enumerate().skip(1) {
            *word = self.u32_at(TAGS_SEQ_AT + 4 * i).load(Ordering::Relaxed);
        }
        fence(Ordering::Acquire);
        (self.u32_at(TAGS_SEQ_AT).load(Ordering::Relaxed) == seq).then_some(tags)
    }

    /// At title Present `frame`: takes a new, whole tag record.
    fn take_tags(&self, frame: u64) {
        let Some(tags) = self.read_tags() else {
            return;
        };
        if tags[0] == self.tags_opened.load(Ordering::Relaxed) {
            return;
        }
        let mut taken = self.tags.lock().unwrap_or_else(|e| e.into_inner());
        if taken.newest().is_some_and(|&(_, last)| last[0] == tags[0]) {
            return;
        }
        taken.push((frame, tags));
        drop(taken);
        self.u32_at(TAGS_SEEN_AT).store(tags[0], Ordering::Release);
    }

    /// Whether the tool has asked for the route: route_go nonzero and not
    /// the value it had when the block was opened.
    fn route_asked(&self) -> bool {
        let go = self.u32_at(ROUTE_GO_AT).load(Ordering::Acquire);
        go != 0 && go != self.route_opened.load(Ordering::Relaxed)
    }

    /// With the route on, one route step (`crate::route::step`) at title
    /// Present `frame` (or a pad poll with `None`): route_state follows,
    /// and at a Present the route's tag record is taken as if the tool had
    /// written it.
    fn route_step(&self, frame: Option<u64>) {
        if !self.route {
            return;
        }
        let Some((state, tags)) = crate::route::step(self.route_asked(), title_image(), frame)
        else {
            return;
        };
        self.u32_at(ROUTE_STATE_AT).store(state, Ordering::Release);
        if let (Some(frame), Some(tags)) = (frame, tags) {
            self.tags.lock().unwrap_or_else(|e| e.into_inner()).push((frame, tags));
            self.u32_at(TAGS_SEEN_AT).store(tags[0], Ordering::Release);
        }
    }

    fn tags(&self, present: u64) -> Option<(u64, Tags)> {
        self.tags.lock().unwrap_or_else(|e| e.into_inner()).at(present)
    }

    fn presented_at(&self, frame: u64, micros: u64, drawn: u64) {
        self.u64_at(DRAWN_AT).store(drawn, Ordering::Relaxed);
        self.u64_at(FRAME_MICROS_AT).store(micros, Ordering::Relaxed);
        self.u64_at(FRAMES_AT).store(frame, Ordering::Release);
    }
}

// The pins' store: one `rep movsb`, and a handler that sends a fault at it
// to the failure return.
#[cfg(target_arch = "x86_64")]
std::arch::global_asm!(
    ".section .text,\"xr\"",
    ".p2align 4",
    ".globl darner_remote_store",
    ".def darner_remote_store; .scl 2; .type 32; .endef",
    ".seh_proc darner_remote_store",
    "darner_remote_store:",
    "push rdi",
    ".seh_pushreg rdi",
    "push rsi",
    ".seh_pushreg rsi",
    ".seh_endprologue",
    "mov rdi, rcx",
    "mov rsi, rdx",
    "mov rcx, r8",
    ".globl darner_remote_store_at",
    "darner_remote_store_at:",
    "rep movsb",
    "xor eax, eax",
    "pop rsi",
    "pop rdi",
    "ret",
    ".globl darner_remote_store_fault",
    "darner_remote_store_fault:",
    "mov eax, 1",
    "pop rsi",
    "pop rdi",
    "ret",
    ".seh_endproc",
);

#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    /// Copies `len` bytes from `src` to `dst`; 0 if done, 1 if a fault no
    /// other handler served stopped it (part of `dst` may be written).
    fn darner_remote_store(dst: *mut u8, src: *const u8, len: usize) -> u32;
    static darner_remote_store_at: u8;
    static darner_remote_store_fault: u8;
}

/// Registers the store's handler last, once: the layer's own handlers
/// (the guards' `crate::watch`, the runtime's commits on access) serve a
/// fault of the store first, as they serve the title's.
#[cfg(target_arch = "x86_64")]
fn install() {
    use windows_sys::Win32::Foundation::{EXCEPTION_ACCESS_VIOLATION, EXCEPTION_IN_PAGE_ERROR, NTSTATUS};
    use windows_sys::Win32::System::Diagnostics::Debug::{
        AddVectoredExceptionHandler, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS,
    };
    unsafe extern "system" fn on_fault(info: *mut EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the system passes the exception being dispatched and the
        // faulting thread's context.
        unsafe {
            let r = &*(*info).ExceptionRecord;
            let code = r.ExceptionCode;
            if code != EXCEPTION_ACCESS_VIOLATION as NTSTATUS && code != EXCEPTION_IN_PAGE_ERROR as NTSTATUS {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            let context = &mut *(*info).ContextRecord;
            if context.Rip as usize != std::ptr::addr_of!(darner_remote_store_at) as usize {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            context.Rip = std::ptr::addr_of!(darner_remote_store_fault) as u64;
            EXCEPTION_CONTINUE_EXECUTION
        }
    }
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: the handler moves only a thread that faulted on the store's
    // copy instruction to that routine's failure return.
    ONCE.call_once(|| unsafe {
        AddVectoredExceptionHandler(0, Some(on_fault));
    });
}

/// Stores `bytes` at `address` in our own process as the title would; false
/// when a fault no handler of the layer served stopped it.
pub(crate) fn store(address: u64, bytes: &[u8]) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        install();
        // SAFETY: the source is our own slice; a fault at the destination
        // that the layer's handlers do not serve goes to the failure return.
        unsafe { darner_remote_store(address as *mut u8, bytes.as_ptr(), bytes.len()) == 0 }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (address, bytes);
        false
    }
}

/// Reads `out.len()` bytes at `address` in our own process by the same
/// copy; false when a fault stopped it (part of `out` may be written).
pub(crate) fn load(address: u64, out: &mut [u8]) -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        install();
        // SAFETY: the destination is our own slice; a fault at the source
        // that the layer's handlers do not serve goes to the failure return.
        unsafe { darner_remote_store(out.as_mut_ptr(), address as *const u8, out.len()) == 0 }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (address, out);
        false
    }
}

/// The title's image base, once the loader side has said (0 before).
static TITLE_IMAGE: AtomicU64 = AtomicU64::new(0);

/// Called by the loader side once the title's own executable image is
/// mapped, with its base: the in-game route (`crate::route`) finds the
/// title's values from it.
pub fn set_title_image(base: u64) {
    TITLE_IMAGE.store(base, Ordering::Release);
}

fn title_image() -> Option<u64> {
    Some(TITLE_IMAGE.load(Ordering::Acquire)).filter(|&base| base != 0)
}

static BLOCK: OnceLock<Option<Block>> = OnceLock::new();

/// The block `DARNER_REMOTE` names, opened on first use; `None` when the
/// switch is unset or empty, or the mapping could not be made.
fn block() -> Option<&'static Block> {
    BLOCK
        .get_or_init(|| {
            let name = std::env::var_os("DARNER_REMOTE").filter(|v| !v.is_empty())?;
            match Mapping::open(&name) {
                Ok(mapping) => {
                    // SAFETY: a page-aligned view of `SIZE` bytes, never
                    // unmapped.
                    let block = unsafe { Block::new(mapping.view, WINDOW) }
                        .with_route(crate::route::wanted());
                    block.announce();
                    tracing::info!(
                        name = %name.to_string_lossy(),
                        size = SIZE,
                        route = block.route,
                        "remote block open"
                    );
                    Some(block)
                }
                Err(error) => {
                    tracing::warn!(
                        name = %name.to_string_lossy(),
                        error,
                        "remote block not opened: the mapping could not be made; DARNER_REMOTE ignored"
                    );
                    None
                }
            }
        })
        .as_ref()
}

/// For `gameinput`'s pad poll: what each slot is, with the poll's pins
/// written and the poll counted; `None` without a block.
pub fn poll_pads() -> Option<[Slot; PADS]> {
    block().map(Block::poll)
}

/// The tool's tag record of title Present `present` and the Present it was
/// first taken at, for the benchmark record; `None` without a block (this
/// never opens it) or before one was taken.
pub(crate) fn tags(present: u64) -> Option<(u64, Tags)> {
    BLOCK.get()?.as_ref()?.tags(present)
}

/// At the title's Present number `frame`, on its presenting thread: the
/// pins, a route step, the tags, a shot request, then drawn, frame_micros
/// and frames.
pub(crate) fn presented(frame: u64) {
    let Some(block) = block() else {
        return;
    };
    block.apply_pins(PIN_AT_PRESENT);
    block.route_step(Some(frame));
    block.take_tags(frame);
    block.shot();
    let micros = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as u64);
    block.presented_at(frame, micros, crate::draw::drawn());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A block over a buffer of our own.
    fn block() -> (Box<[u64; SIZE / 8]>, Block) {
        let mut buffer = Box::new([0u64; SIZE / 8]);
        // SAFETY: the buffer is 8-aligned, `SIZE` bytes, and outlives the
        // block in every test (returned beside it).
        let block = unsafe { Block::new(buffer.as_mut_ptr().cast(), (0x1000, 0x2000)) };
        (buffer, block)
    }

    #[test]
    fn announce_writes_the_header() {
        let (_b, block) = block();
        block.announce();
        assert_eq!(block.u32_at(MAGIC_AT).load(Ordering::Relaxed), MAGIC);
        assert_eq!(block.u32_at(VERSION_AT).load(Ordering::Relaxed), VERSION_WITHOUT_ROUTE);
        assert_eq!(block.u64_at(WINDOW_HI_AT).load(Ordering::Relaxed), 0x2000);
    }

    #[test]
    fn the_version_says_whether_the_route_is_on() {
        let (_a, off) = block();
        off.announce();
        assert_eq!(off.u32_at(VERSION_AT).load(Ordering::Relaxed), 3);
        let (_b, on) = block();
        let on = on.with_route(true);
        on.announce();
        assert_eq!(on.u32_at(VERSION_AT).load(Ordering::Relaxed), 4);
        assert_eq!((ROUTE_STATE_AT, ROUTE_GO_AT), (0x07C, 0x604));
    }

    #[test]
    fn route_go_left_from_a_past_run_does_not_start_the_route() {
        let (_b, block) = block();
        let block = block.with_route(true);
        block.u32_at(ROUTE_GO_AT).store(7, Ordering::Relaxed);
        block.u32_at(ROUTE_STATE_AT).store(0x0003_e804, Ordering::Relaxed);
        block.announce();
        assert_eq!(block.u32_at(ROUTE_STATE_AT).load(Ordering::Relaxed), 0);
        assert!(!block.route_asked());
        block.u32_at(ROUTE_GO_AT).store(8, Ordering::Relaxed);
        assert!(block.route_asked());
        block.u32_at(ROUTE_GO_AT).store(0, Ordering::Relaxed);
        assert!(!block.route_asked());
    }

    #[test]
    fn pads_follow_whole_records_only() {
        let (_b, block) = block();
        block.announce();
        let at = PAD_AT + PAD_LEN;
        block.u32_at(at + 4).store(1, Ordering::Relaxed);
        block.u32_at(at + 8).store(4, Ordering::Relaxed);
        block.u32_at(at).store(3, Ordering::Relaxed); // odd: being written
        assert_eq!(block.poll()[1], Slot::Real);
        block.u32_at(at).store(4, Ordering::Relaxed);
        assert_eq!(block.poll()[1], Slot::Scripted(Reading { buttons: 4, ..Reading::default() }));
        assert_eq!(block.u32_at(PAD_SEEN_AT + 4).load(Ordering::Relaxed), 4);
        assert_eq!(block.u64_at(POLLS_AT).load(Ordering::Relaxed), 2);
    }

    #[test]
    fn pins_are_refused_outside_the_window_and_failures_wait_for_a_new_table() {
        let (_b, block) = block();
        block.announce();
        let set = |i: usize, address: u64, len: u32| {
            let at = PIN_AT + i * PIN_LEN;
            block.u64_at(at).store(address, Ordering::Relaxed);
            block.u32_at(at + 8).store(len, Ordering::Relaxed);
            block.u32_at(at + 12).store(PIN_AT_PRESENT, Ordering::Relaxed);
        };
        set(0, 0x1800, 8);
        set(1, 0x1ffc, 8); // ends past the window
        set(2, 0x1900, 4);
        block.u32_at(PINS_SEQ_AT).store(2, Ordering::Relaxed);
        let tries = AtomicU32::new(0);
        let store = |address: u64, _: &[u8]| {
            tries.fetch_add(1, Ordering::Relaxed);
            address != 0x1900
        };
        block.apply_pins_with(PIN_AT_PRESENT, store);
        block.apply_pins_with(PIN_AT_PRESENT, store);
        let status = |i: usize| block.u32_at(PIN_STATUS_AT + i * PIN_STATUS_LEN).load(Ordering::Relaxed);
        assert_eq!((status(0), status(1), status(2)), (PIN_WRITTEN, PIN_REFUSED, PIN_FAILED));
        // Pin 0 twice, pin 2 once (not again under the same table).
        assert_eq!(tries.load(Ordering::Relaxed), 3);
        block.u32_at(PINS_SEQ_AT).store(4, Ordering::Relaxed);
        block.apply_pins_with(PIN_AT_PRESENT, store);
        assert_eq!(tries.load(Ordering::Relaxed), 5);
        // Not on for polls: nothing.
        block.apply_pins_with(PIN_AT_POLL, store);
        assert_eq!(tries.load(Ordering::Relaxed), 5);
    }

    #[test]
    fn tags_of_an_earlier_run_are_not_taken() {
        let (_b, block) = block();
        block.u32_at(TAGS_SEQ_AT).store(6, Ordering::Relaxed);
        block.announce();
        block.take_tags(1);
        assert_eq!(block.tags(1), None);
        block.u32_at(TAGS_SEQ_AT + 4).store(2, Ordering::Relaxed);
        block.u32_at(TAGS_SEQ_AT).store(8, Ordering::Relaxed);
        block.take_tags(5);
        assert_eq!(block.tags(4), None);
        assert_eq!(block.tags(9).map(|(at, t)| (at, t[0], t[1])), Some((5, 8, 2)));
    }

    #[test]
    fn the_store_writes_and_fails_cleanly() {
        let mut target = [0u8; 8];
        assert!(store(target.as_mut_ptr() as u64, &[1, 2, 3]));
        assert_eq!(target[..3], [1, 2, 3]);
        // Page 0 is never mapped.
        assert!(!store(0x10, &[1]));
        let mut back = [0u8; 3];
        assert!(load(target.as_ptr() as u64, &mut back));
        assert_eq!(back, [1, 2, 3]);
        assert!(!load(0x10, &mut back));
    }
}

//! The card's copy of the frames' data ([`super::cached`]) where the processor cannot write the card's memory: made piece by piece, as something comes.
//!
//! The engine sets its frame heaps up for the largest frame it could ever draw, and fills each from the front. Most of it is never written, and
//! 100 MiB of the card's memory lay there for a third as much. So a piece has memory once lines of it are on their way ([`super::carry`]), or once
//! the card itself may write there. Before that the card reads noughts, which is what new memory holds.
use std::sync::atomic::{AtomicU8, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Mutex, Weak};

use windows::Win32::Graphics::Direct3D12::{ID3D12Heap, ID3D12Resource};

use super::mapper::{Mapper, Row};

/// `DARNER_PC_RENDER_FRAMES_COPY=0`: without Resizable BAR the card has no copy of the part of the frames' data that the engine says of when it is done with
/// it, and reads that over the bus, as before there was one. (To compare.)
pub(super) fn wanted() -> bool {
    std::env::var("DARNER_PC_RENDER_FRAMES_COPY").map_or(true, |v| v.trim() != "0")
}

/// The granules of a piece: 2 MiB, on multiples of that in the window the block begins in, which lets the card's own tables have one entry for all.
pub(super) const PIECE: u32 = 32;
/// Bytes to a granule.
const GRANULE: u64 = 64 << 10;

/// Stages of a piece.
const NOT_YET: u8 = 0;
const THERE: u8 = 1;
/// The card had no memory for it: it reads what the processor writes, over the bus. Nothing is copied there.
const BESIDE: u8 = 2;

/// Who makes the card's memory for a piece.
type Makes = Box<dyn Fn() -> Result<ID3D12Heap, String> + Send + Sync>;

#[derive(Default)]
struct Piece {
    /// The card's memory.
    heap: Option<ID3D12Heap>,
    /// Where it is shown: rows of tiles in a window, counted here from the block's first.
    shows: Vec<(ID3D12Resource, Row)>,
}

pub(super) struct Later {
    /// The granules of the first piece that are not the block's, and how many are.
    before: u32,
    granules: u32,
    stages: Box<[AtomicU8]>,
    pieces: Mutex<Box<[Piece]>>,
    /// What the processor writes, in one heap, and the block's first granule in that.
    beside: ID3D12Heap,
    behind: u32,
    make: Makes,
    mapper: Weak<Mapper>,
}

// SAFETY: D3D12 heaps and resources are free-threaded.
unsafe impl Send for Later {}
// SAFETY: as above.
unsafe impl Sync for Later {}

impl Later {
    /// For `granules` granules from the window's granule `at` on; the processor has them in `beside`, from its granule `behind`
    /// on.
    pub(super) fn new(at: u64, granules: u32, (beside, behind): (ID3D12Heap, u32), make: Makes, mapper: Weak<Mapper>) -> Later {
        let before = (at % u64::from(PIECE)) as u32;
        let count = (before + granules).div_ceil(PIECE);
        Later {
            before,
            granules,
            stages: (0..count).map(|_| AtomicU8::new(NOT_YET)).collect(),
            pieces: Mutex::new((0..count).map(|_| Piece::default()).collect()),
            beside,
            behind,
            make,
            mapper,
        }
    }

    /// The row's tiles, counted from the block's first, are to be seen in the window: now if they have memory, else as soon as they have.
    pub(super) fn show(&self, window: &ID3D12Resource, row: Row) {
        let mut pieces = self.pieces.lock().unwrap_or_else(|e| e.into_inner());
        let mut done = 0;
        while done < row.tiles {
            let at = self.before + row.from + done;
            let n = (PIECE - at % PIECE).min(row.tiles - done);
            let part = Row { to: row.to + done, from: row.from + done, tiles: n };
            let (i, piece) = ((at / PIECE) as usize, &mut pieces[(at / PIECE) as usize]);
            piece.shows.push((window.clone(), part));
            self.map(self.stages[i].load(Relaxed), piece, &piece.shows[piece.shows.len() - 1..]);
            done += n;
        }
    }

    fn map(&self, stage: u8, piece: &Piece, shows: &[(ID3D12Resource, Row)]) {
        let Some(mapper) = self.mapper.upgrade() else { return };
        for (window, row) in shows {
            match (stage, &piece.heap) {
                (THERE, Some(heap)) => mapper.map(window, Some(heap), &[Row { from: (self.before + row.from) % PIECE, ..*row }]),
                (BESIDE, _) => mapper.map(window, Some(&self.beside), &[Row { from: self.behind + row.from, ..*row }]),
                _ => {}
            }
        }
    }

    /// Bytes are about to get there: memory is asked for behind all of them, and whoever has work that needs it waits for the mapping, as ever. `true`:
    /// some of them are the processor's own, where nothing is to be copied ([`Self::is_beside`]).
    pub(super) fn comes(&self, at: u64, len: u64) -> bool {
        let of = |byte: u64| (byte / GRANULE + u64::from(self.before)) as usize / PIECE as usize;
        if len == 0 || at >= u64::from(self.granules) * GRANULE {
            return false;
        }
        let last = of(at + len - 1).min(self.stages.len() - 1);
        (of(at)..=last).fold(false, |beside, i| {
            let stage = match self.stages[i].load(Acquire) {
                NOT_YET => self.made(i),
                stage => stage,
            };
            beside | (stage == BESIDE)
        })
    }

    #[cold]
    fn made(&self, i: usize) -> u8 {
        let mut pieces = self.pieces.lock().unwrap_or_else(|e| e.into_inner());
        let stage = self.stages[i].load(Relaxed);
        if stage != NOT_YET {
            return stage;
        }
        let stage = match (self.make)() {
            Ok(heap) => {
                pieces[i].heap = Some(heap);
                THERE
            }
            Err(why) => {
                tracing::warn!(why, "PC renderer: a piece of the frames' data has no copy in the card's memory");
                BESIDE
            }
        };
        self.map(stage, &pieces[i], &pieces[i].shows);
        self.stages[i].store(stage, Release);
        stage
    }

    /// Whether the card reads the byte where the processor writes it.
    pub(super) fn is_beside(&self, at: u64) -> bool {
        self.stages[(at / GRANULE + u64::from(self.before)) as usize / PIECE as usize].load(Acquire) == BESIDE
    }

    /// The bytes from the block's first that piece `i` has, if it has memory of the card's.
    pub(super) fn piece(&self, i: usize) -> Option<std::ops::Range<u64>> {
        (self.stages.get(i)?.load(Acquire) == THERE).then(|| {
            let (from, to) = (i as u32 * PIECE, (i as u32 + 1) * PIECE);
            let of = |granule: u32| u64::from(granule.saturating_sub(self.before).min(self.granules)) * GRANULE;
            of(from)..of(to)
        })
    }

    /// How many pieces there are.
    pub(super) fn pieces(&self) -> usize {
        self.stages.len()
    }

    /// The bytes to the end of a piece from there.
    pub(super) fn room(&self, at: u64) -> u64 {
        let piece = u64::from(PIECE) * GRANULE;
        piece - (at + u64::from(self.before) * GRANULE) % piece
    }

    /// The card's memory there is, in MiB.
    pub(super) fn mib(&self) -> u64 {
        self.stages.iter().filter(|s| s.load(Relaxed) == THERE).count() as u64 * u64::from(PIECE) * GRANULE >> 20
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicU32;

    use windows::Win32::Graphics::Direct3D12::*;

    use super::super::cvv;
    use super::super::space::buffer_desc;
    use super::super::testgpu::Gpu;
    use super::*;

    fn heap(device: &ID3D12Device, bytes: u64, properties: D3D12_HEAP_PROPERTIES) -> ID3D12Heap {
        let desc = D3D12_HEAP_DESC { SizeInBytes: bytes, Properties: properties, Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, ..Default::default() };
        let mut heap = None;
        // SAFETY: a plain creation.
        unsafe { device.CreateHeap(&desc, &mut heap) }.expect("a heap");
        heap.expect("a heap")
    }

    /// Without memory of the card's for a piece the card reads what the processor writes, there and nowhere else.
    #[test]
    fn a_piece_the_card_has_no_room_for_stays_where_the_processor_writes() {
        let Some(gpu) = Gpu::get() else { return };
        let mapper = Mapper::new(&gpu.device).expect("a mapper");
        const TILES: u32 = 3 * PIECE;
        let beside = heap(&gpu.device, u64::from(TILES) * GRANULE, cvv::ORDINARY);
        let mut whole: Option<ID3D12Resource> = None;
        let mut window: Option<ID3D12Resource> = None;
        let mut cpu = std::ptr::null_mut();
        // SAFETY: plain creations, and bytes inside the mapping.
        unsafe {
            let desc = buffer_desc(u64::from(TILES) * GRANULE, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS);
            gpu.device.CreatePlacedResource(&beside, 0, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut whole).expect("a buffer");
            whole.as_ref().expect("a buffer").Map(0, None, Some(&mut cpu)).expect("a mapping");
            let desc = buffer_desc(4 * u64::from(PIECE) * GRANULE, D3D12_RESOURCE_FLAG_NONE);
            gpu.device.CreateReservedResource(&desc, D3D12_RESOURCE_STATE_COMMON, None, &mut window).expect("a window");
            for tile in 0..TILES as usize {
                cpu.cast::<u8>().add(tile * GRANULE as usize).cast::<u32>().write_volatile(tile as u32 + 1);
            }
        }
        let window = window.expect("a window");
        // The block begins five granules into a piece; the second piece that is asked for gets nothing.
        let (asked, device) = (Arc::new(AtomicU32::new(0)), gpu.device.clone());
        let make = {
            let asked = asked.clone();
            move || match asked.fetch_add(1, Relaxed) {
                1 => Err("no room".to_owned()),
                _ => Ok(heap(&device, u64::from(PIECE) * GRANULE, D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() })),
            }
        };
        let later = Later::new(5, TILES, (beside, 0), Box::new(make), Arc::downgrade(&mapper));
        let at = |tile: u32| u64::from(tile) * GRANULE;
        later.show(&window, Row { to: 5, from: 0, tiles: TILES - 1 });
        let seen = |tile: u32| u32::from_le_bytes(gpu.read_buffer(&window, at(tile + 5), 4).try_into().expect("a word"));
        let first = PIECE - 5;
        assert_eq!((later.room(0), later.room(at(first)), later.room(at(first) + 8)), (at(first), at(PIECE), at(PIECE) - 8));
        assert!(!later.comes(at(TILES), 4) && !later.comes(8, 0) && asked.load(Relaxed) == 0, "nothing comes there");
        assert!(!later.comes(8, 4) && !later.comes(at(first) - 4, 4));
        // (Over the end of the first one.)
        assert!(later.comes(at(first) - 4, 8) && later.comes(at(first), 4) && !later.comes(0, 4));
        assert_eq!((later.is_beside(at(first) - 1), later.is_beside(at(first)), later.is_beside(at(first + PIECE))), (false, true, false));
        assert_eq!([0, first - 1, first, first + 9, first + PIECE - 1, first + PIECE].map(seen), [0, 0, first + 1, first + 10, first + PIECE, 0]);
        // What is shown later finds the same.
        later.show(&window, Row { to: 0, from: first + 3, tiles: 1 });
        assert_eq!(u32::from_le_bytes(gpu.read_buffer(&window, 0, 4).try_into().expect("a word")), first + 4);
        assert_eq!((asked.load(Relaxed), later.mib()), (2, 2));
        assert_eq!(gpu.complaints(), Vec::<String>::new());
    }
}

//! What the processor writes for the card where it cannot write the card's memory in place (`docs/PC_RENDER.md`, "Without Resizable BAR").
//!
//! Then the memory behind the engine's buffers is the card's alone. The bytes go into ordinary memory the card can read, and from there a queue of
//! our own copies them to where they belong. Whoever submits lists lets their queue wait for what was written until then ([`Carrier::before`]), so a
//! list finds what the engine wrote before it was submitted, as where the processor writes in place.
//!
//! Some 70 writes with 10 MiB make up a frame. They are gathered for a moment and copied by a thread that does nothing else ([`Carrier::work`]), or at
//! the latest when lists are submitted.
//!
//! One piece of memory serves one batch after the other ([`Stock`]), as most batches are far smaller than it: else a few dozen small ones on their way
//! at once hold hundreds of MiB, nearly all of it empty. And a new piece is made while nobody who writes or submits stands behind it, as Windows can
//! take milliseconds for that.
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::Acquire, Ordering::Relaxed, Ordering::Release};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

use super::later::Later;
use super::lines::Lines;
use crate::d3d::err;

/// The bytes wait for their copy in pieces of memory of this size.
const CHUNK: u64 = 8 << 20;
/// Who writes so much sends it himself, without waiting for others.
const FULL: u64 = 32 << 20;
/// The most that is on its way at once: who writes more waits for the card.
const MOST: u64 = 256 << 20;
/// So many pieces of memory stay when nothing is in them.
const KEPT: usize = 8;
/// So many of them are there ahead of need.
const AHEAD: usize = 2;
/// So long others may come with the first.
const GATHER: Duration = Duration::from_micros(300);

struct Chunk {
    buffer: ID3D12Resource,
    cpu: usize,
}

/// The pieces of memory: the one that is being filled, and those with nothing in them. Batches share them, and one is free when the last batch with
/// bytes in it is through.
struct Stock<C> {
    /// And how much of it is taken.
    open: Option<(Arc<C>, u64)>,
    free: Vec<C>,
}

impl<C> Default for Stock<C> {
    fn default() -> Stock<C> {
        Stock { open: None, free: Vec::new() }
    }
}

impl<C> Stock<C> {
    /// A place for up to `len` bytes: the piece of memory, where in it, and for how many. `None`: a new one has to be made ([`Self::add`]).
    fn room(&mut self, len: u64) -> Option<(Arc<C>, u64, u64)> {
        // (Nobody else has it, so nothing in it is waited for: from the start again. Others get it only from here, under the same lock.)
        if let Some((chunk, used)) = &mut self.open
            && Arc::get_mut(chunk).is_some()
        {
            *used = 0;
        }
        if self.open.as_ref().is_none_or(|(_, used)| *used >= CHUNK) {
            let next = self.free.pop()?;
            // (The full one goes with the last batch that has it.)
            self.open = Some((Arc::new(next), 0));
        }
        let (chunk, used) = self.open.as_mut()?;
        let (from, n) = (*used, (CHUNK - *used).min(len));
        *used = (from + n).next_multiple_of(16);
        Some((chunk.clone(), from, n))
    }

    fn add(&mut self, chunk: C) {
        self.free.push(chunk);
    }

    /// A batch is through with these. Gives back what is too much, for the caller to let go of where nobody waits for him.
    fn back(&mut self, chunks: Vec<Arc<C>>) -> Vec<C> {
        self.free.extend(chunks.into_iter().filter_map(Arc::into_inner));
        let more = self.free.len().saturating_sub(KEPT);
        self.free.drain(..more).collect()
    }
}

/// Memory the processor writes without end, piece by piece, and what the card has in its place ([`super::cached`]). Its bytes need no chunk: they are
/// copied from where they lie, so what goes over is the newest there is. That is what a cache would write back, too.
pub(crate) struct Area {
    pub(super) from: ID3D12Resource,
    pub(super) to: ID3D12Resource,
    /// Where it begins in `to`.
    pub(super) at: u64,
    pub(super) lines: Lines,
    /// The memory there is made as something comes, not all at once.
    pub(super) later: Option<Arc<Later>>,
}

// SAFETY: D3D12 resources are free-threaded.
unsafe impl Send for Area {}
// SAFETY: as above.
unsafe impl Sync for Area {}

/// One copy: where to, and where its bytes wait.
struct Piece {
    to: ID3D12Resource,
    at: u64,
    chunk: usize,
    from: u64,
    len: u64,
    /// It lies over one before it, which has to be over first.
    behind: bool,
}

/// What goes with the next list.
#[derive(Default)]
struct Batch {
    chunks: Vec<Arc<Chunk>>,
    pieces: Vec<Piece>,
    /// Where the pieces go since the last one that lay over another, by title address. None of them lies over another.
    places: BTreeMap<u64, u64>,
    bytes: u64,
    /// Who still puts his bytes into a chunk.
    writers: Arc<AtomicU32>,
}

impl Batch {
    /// Notes where a piece goes, and says whether it lies over one that was noted.
    fn lies_over(&mut self, address: u64, len: u64) -> bool {
        // (The last that begins before our end: as none lies over another, none ends later.)
        let over = self.places.range(..address + len).next_back().is_some_and(|(&at, &n)| at + n > address);
        if over {
            self.places.clear();
        }
        self.places.insert(address, len);
        over
    }
}

#[derive(Default)]
struct Books {
    batch: Batch,
    stock: Stock<Chunk>,
    /// The thread that sends sleeps until somebody wakes it.
    asleep: bool,
}

struct List {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList7,
}

struct Sent {
    value: u64,
    bytes: u64,
    chunks: Vec<Arc<Chunk>>,
    list: List,
}

/// What the queue was given.
#[derive(Default)]
struct Under {
    sent: VecDeque<Sent>,
    bytes: u64,
    lists: Vec<List>,
    /// The last value the fence was asked for.
    value: u64,
}

/// See the module.
pub(super) struct Carrier {
    device: ID3D12Device,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    books: Mutex<Books>,
    some: Condvar,
    /// Who makes a piece of memory because there is none. (Taken before the books, and never by who submits lists.)
    making: Mutex<()>,
    /// (One batch after the other, and the fence's values go up. Taken before the books.)
    under: Mutex<Under>,
    /// As [`Under::value`], for who has no lock.
    told: AtomicU64,
    areas: Mutex<Vec<Arc<Area>>>,
    /// Copies of the areas' lines, and their bytes.
    rows: AtomicU64,
    row_bytes: AtomicU64,
    pieces: AtomicU64,
    bytes: AtomicU64,
    over: AtomicU64,
    waits: AtomicU64,
    held_up: AtomicU64,
    /// Pieces of memory that were made, how many of them while a writer waited, and the longest such wait in microseconds.
    made: AtomicU64,
    late: AtomicU64,
    longest: AtomicU64,
}

impl Carrier {
    pub(super) fn new(device: &ID3D12Device) -> Result<Carrier, String> {
        // SAFETY: plain creations.
        let (queue, fence) = unsafe {
            let desc = D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_COPY, Priority: D3D12_COMMAND_QUEUE_PRIORITY_HIGH.0, ..Default::default() };
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&desc).map_err(err("the queue for what the processor writes"))?;
            (queue, device.CreateFence(0, D3D12_FENCE_FLAG_NONE).map_err(err("its fence"))?)
        };
        Ok(Carrier {
            device: device.clone(),
            queue,
            fence,
            books: Mutex::default(),
            some: Condvar::new(),
            making: Mutex::new(()),
            under: Mutex::default(),
            told: AtomicU64::new(0),
            areas: Mutex::default(),
            rows: AtomicU64::new(0),
            row_bytes: AtomicU64::new(0),
            pieces: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            over: AtomicU64::new(0),
            waits: AtomicU64::new(0),
            held_up: AtomicU64::new(0),
            made: AtomicU64::new(0),
            late: AtomicU64::new(0),
            longest: AtomicU64::new(0),
        })
    }

    /// From now on what is marked there goes along with every batch.
    pub(super) fn follows(&self, area: Arc<Area>) {
        self.areas().push(area);
    }

    fn areas(&self) -> MutexGuard<'_, Vec<Arc<Area>>> {
        self.areas.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn books(&self) -> MutexGuard<'_, Books> {
        self.books.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn under(&self) -> MutexGuard<'_, Under> {
        self.under.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The bytes at `from` are to be at byte `at` of `to`, which is title address `address`, for lists that are submitted from now on. They may change
    /// as soon as this returns. `Ok(true)`: so much waits that somebody should send it.
    ///
    /// # Safety
    /// `from` is readable for `len` bytes, and `to` has as many from `at` on.
    pub(super) unsafe fn put(&self, to: &ID3D12Resource, at: u64, address: u64, from: *const u8, len: u64) -> Result<bool, String> {
        let (mut done, mut full) = (0, false);
        while done < len {
            let (cpu, n, writers, wake) = {
                let mut guard = self.books();
                let b = &mut *guard;
                let Some((room, from, n)) = b.stock.room(len - done) else {
                    // (Without the books: who has room, and who submits lists, goes on meanwhile.)
                    drop(guard);
                    self.one_more()?;
                    continue;
                };
                let batch = &mut b.batch;
                if batch.chunks.last().is_none_or(|last| !Arc::ptr_eq(last, &room)) {
                    batch.chunks.push(room);
                }
                let chunk = batch.chunks.len() - 1;
                let behind = batch.lies_over(address + done, n);
                self.over.fetch_add(behind.into(), Relaxed);
                batch.pieces.push(Piece { to: to.clone(), at: at + done, chunk, from, len: n, behind });
                batch.bytes += n;
                full |= batch.bytes >= FULL;
                // (Under the lock: who takes the batch waits until these bytes are there.)
                batch.writers.fetch_add(1, Relaxed);
                (batch.chunks[chunk].cpu + from as usize, n, batch.writers.clone(), std::mem::take(&mut b.asleep))
            };
            if wake {
                self.some.notify_one();
            }
            // SAFETY: the caller's; `n` bytes of the chunk that are nobody else's. (Such memory is written past the caches: the fence has all of it
            // there before anybody hears of it.)
            unsafe {
                std::ptr::copy_nonoverlapping(from.add(done as usize), cpu as *mut u8, n as usize);
                std::arch::x86_64::_mm_sfence();
            }
            writers.fetch_sub(1, Release);
            done += n;
            self.pieces.fetch_add(1, Relaxed);
        }
        self.bytes.fetch_add(len, Relaxed);
        Ok(full)
    }

    /// There was no room. Makes a piece of memory, unless somebody else did meanwhile.
    fn one_more(&self) -> Result<(), String> {
        let since = Instant::now();
        let _one = self.making.lock().unwrap_or_else(|e| e.into_inner());
        if self.books().stock.free.is_empty() {
            let chunk = self.chunk()?;
            self.books().stock.add(chunk);
        }
        self.late.fetch_add(1, Relaxed);
        self.longest.fetch_max(since.elapsed().as_micros() as u64, Relaxed);
        Ok(())
    }

    /// Makes pieces of memory before somebody needs them.
    fn ahead(&self) -> Result<(), String> {
        while self.books().stock.free.len() < AHEAD {
            let chunk = self.chunk()?;
            self.books().stock.add(chunk);
        }
        Ok(())
    }

    fn chunk(&self) -> Result<Chunk, String> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: CHUNK,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_UPLOAD, ..Default::default() };
        let mut buffer: Option<ID3D12Resource> = None;
        let mut cpu = std::ptr::null_mut();
        // SAFETY: a plain creation, mapped for as long as it lives.
        let buffer = unsafe {
            self.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_GENERIC_READ, None, &mut buffer)
                .map_err(err("memory for what the processor writes"))?;
            let buffer = buffer.ok_or("no memory for what the processor writes")?;
            buffer.Map(0, None, Some(&mut cpu)).map_err(err("its mapping"))?;
            buffer
        };
        self.made.fetch_add(1, Relaxed);
        Ok(Chunk { buffer, cpu: cpu as usize })
    }

    fn list(&self) -> Result<List, String> {
        // SAFETY: plain creations. (Closed, as one that comes back is.)
        unsafe {
            let allocator: ID3D12CommandAllocator = self.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_COPY).map_err(err("memory for a list of copies"))?;
            let list: ID3D12GraphicsCommandList7 =
                self.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_COPY, &allocator, None).map_err(err("a list of copies"))?;
            list.Close().map_err(err("a list of copies"))?;
            Ok(List { allocator, list })
        }
    }

    fn done(&self) -> u64 {
        // SAFETY: a plain query. (A card that is gone says it is through with everything.)
        unsafe { self.fence.GetCompletedValue() }
    }

    /// What the card is through with is there for the next ones. What is too much goes to `gone`, for the caller to let go of without a lock.
    fn land(&self, u: &mut Under, gone: &mut Vec<Chunk>) {
        let done = self.done();
        while u.sent.front().is_some_and(|s| s.value <= done)
            && let Some(s) = u.sent.pop_front()
        {
            u.bytes -= s.bytes;
            u.lists.push(s.list);
            gone.extend(self.books().stock.back(s.chunks));
        }
    }

    /// Gives the queue what was written so far. `mapped` lets it wait for the memory behind the card's addresses.
    pub(super) fn send(&self, mapped: impl FnOnce(&ID3D12CommandQueue) -> Result<(), String>) -> Result<(), String> {
        // (Declared first: it goes last, when others have the lock again.)
        let mut gone = Vec::new();
        let mut u = self.under();
        let batch = {
            let mut b = self.books();
            std::mem::take(&mut b.batch)
        };
        // (Under the lock of the lists: who finds nothing new here waits for the one who took it.)
        let areas = self.areas().clone();
        let mut rows = Vec::new();
        for (i, area) in areas.iter().enumerate() {
            area.lines.take(|at, n| {
                let (at, n) = (at as u64, n as u64);
                match &area.later {
                    // (Before the wait for mappings below.)
                    Some(later) if later.comes(at, n) => {
                        let mut from = at;
                        while from < at + n {
                            let some = later.room(from).min(at + n - from);
                            if !later.is_beside(from) {
                                rows.push((i, from, some));
                            }
                            from += some;
                        }
                    }
                    _ => rows.push((i, at, n)),
                }
            });
        }
        if batch.pieces.is_empty() && rows.is_empty() {
            return Ok(());
        }
        while batch.writers.load(Acquire) != 0 {
            std::thread::yield_now();
        }
        // (Behind taking the batch: whoever wrote asked for that memory before.)
        mapped(&self.queue)?;
        self.land(&mut u, &mut gone);
        while u.bytes + batch.bytes > MOST
            && let Some(first) = u.sent.front().map(|s| s.value)
        {
            self.held_up.fetch_add(1, Relaxed);
            // SAFETY: our fence; without an event the call returns when it has come so far.
            unsafe { self.fence.SetEventOnCompletion(first, Default::default()) }.map_err(err("a wait for copies"))?;
            self.land(&mut u, &mut gone);
        }
        let l = u.lists.pop().map_or_else(|| self.list(), Ok)?;
        // SAFETY: a list the card is through with; places inside the callers' buffers and our own, all of which live until the card is through.
        unsafe {
            l.allocator.Reset().map_err(err("memory for a list of copies"))?;
            l.list.Reset(&l.allocator, None).map_err(err("a list of copies"))?;
            for p in &batch.pieces {
                if p.behind {
                    one_after_the_other(&l.list);
                }
                l.list.CopyBufferRegion(&p.to, p.at, &batch.chunks[p.chunk].buffer, p.from, p.len);
            }
            // (Nothing else goes to the areas, and none of their rows lies over another.)
            for &(i, at, n) in &rows {
                l.list.CopyBufferRegion(&areas[i].to, areas[i].at + at, &areas[i].from, at, n);
            }
            l.list.Close().map_err(err("a list of copies"))?;
            self.queue.ExecuteCommandLists(&[Some(l.list.cast().map_err(err("a list of copies"))?)]);
        }
        self.signal(&mut u)?;
        self.rows.fetch_add(rows.len() as u64, Relaxed);
        self.row_bytes.fetch_add(rows.iter().map(|(.., n)| n).sum(), Relaxed);
        u.bytes += batch.bytes;
        let value = u.value;
        u.sent.push_back(Sent { value, bytes: batch.bytes, chunks: batch.chunks, list: l });
        Ok(())
    }

    fn signal(&self, u: &mut Under) -> Result<(), String> {
        u.value += 1;
        // SAFETY: our queue and fence.
        unsafe { self.queue.Signal(&self.fence, u.value) }.map_err(err("the copies' signal"))?;
        self.told.store(u.value, Release);
        Ok(())
    }

    /// Lists sent to `queue` from now on find all that was written before.
    pub(super) fn before(&self, queue: &ID3D12CommandQueue, mapped: impl FnOnce(&ID3D12CommandQueue) -> Result<(), String>) -> Result<bool, String> {
        self.send(mapped)?;
        let n = self.told.load(Acquire);
        if self.done() >= n {
            return Ok(false);
        }
        self.waits.fetch_add(1, Relaxed);
        // SAFETY: a queue of the same device; the signal for the value is on ours already.
        unsafe { queue.Wait(&self.fence, n) }.map_err(err("a wait for copies"))?;
        Ok(true)
    }

    /// The engine's processor says a word that a queue may wait for: `word` gets `value` when all that was written before is there. `Ok(false)`: it is
    /// there, and the caller can say it himself.
    pub(super) fn say(&self, word: &ID3D12Fence, value: u64, mapped: impl FnOnce(&ID3D12CommandQueue) -> Result<(), String>) -> Result<bool, String> {
        self.send(mapped)?;
        let mut u = self.under();
        if self.done() >= u.value {
            return Ok(false);
        }
        // SAFETY: our queue, and a fence of the same device that lives as long as the engine's words.
        unsafe { self.queue.Signal(word, value) }.map_err(err("a word behind copies"))?;
        // (Our own signal behind it: else the next word could be said by the processor, and be overtaken by this one.)
        self.signal(&mut u)?;
        Ok(true)
    }

    /// Sends what was written, a moment after the first of it, until the process ends.
    pub(super) fn work(&self, mapped: impl Fn(&ID3D12CommandQueue) -> Result<(), String>) {
        loop {
            // (If there is no memory, who needs it says so.)
            let _ = self.ahead();
            let mut b = self.books();
            while b.batch.pieces.is_empty() {
                b.asleep = true;
                b = self.some.wait(b).unwrap_or_else(|e| e.into_inner());
            }
            b.asleep = false;
            drop(b);
            std::thread::sleep(GATHER);
            if let Err(why) = self.send(&mapped) {
                // (The device is gone. Whoever submits lists says so.)
                tracing::warn!(why, "PC renderer: what the processor writes does not get to the card");
                std::thread::sleep(Duration::from_secs(5));
            }
        }
    }

    pub(super) fn line(&self) -> String {
        let n = |v: &AtomicU64| v.load(Relaxed);
        format!(
            "copies in place of Resizable BAR: {} with {} MiB in {} lists, {} over another, and {} with {} MiB of the frames' data; a queue waited for them {} times, a writer for the card {} times; {} pieces \
             of memory made, {} waits for one, the longest {} us",
            n(&self.pieces),
            n(&self.bytes) >> 20,
            n(&self.told),
            n(&self.over),
            n(&self.rows),
            n(&self.row_bytes) >> 20,
            n(&self.waits),
            n(&self.held_up),
            n(&self.made),
            n(&self.late),
            n(&self.longest)
        )
    }
}

/// What the list copies from now on lies over what it copied before.
fn one_after_the_other(list: &ID3D12GraphicsCommandList7) {
    let all = [D3D12_GLOBAL_BARRIER {
        SyncBefore: D3D12_BARRIER_SYNC_COPY,
        SyncAfter: D3D12_BARRIER_SYNC_COPY,
        AccessBefore: D3D12_BARRIER_ACCESS_COPY_DEST,
        AccessAfter: D3D12_BARRIER_ACCESS_COPY_DEST,
    }];
    let group = D3D12_BARRIER_GROUP {
        Type: D3D12_BARRIER_TYPE_GLOBAL,
        NumBarriers: 1,
        Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: all.as_ptr() },
    };
    // SAFETY: one barrier, which lives for the call.
    unsafe { list.Barrier(&[group]) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_lies_over_another_is_seen() {
        let mut b = Batch::default();
        // Beside each other, in any order: none waits for another.
        assert_eq!([(100, 50), (150, 10), (0, 100), (400, 8), (160, 240)].map(|(at, n)| b.lies_over(at, n)), [false; 5]);
        // The same place, the end of one, the beginning of one, all of several, and inside a long one.
        for (at, n) in [(100, 50), (149, 1), (90, 11), (0, 1000), (300, 4)] {
            let mut b = Batch::default();
            for (at, n) in [(100, 50), (200, 300)] {
                b.lies_over(at, n);
            }
            assert!(b.lies_over(at, n), "{at} {n}");
            // From then on it alone counts: those before it are over when it begins.
            assert_eq!(b.places.len(), 1);
            assert!(b.lies_over(at, 1) && !b.lies_over(5000, 1));
        }
    }

    /// Takes `len` bytes, and gives the pieces of memory they lie in, as a batch has them.
    fn take(stock: &mut Stock<u32>, len: u64, made: &mut u32) -> Vec<Arc<u32>> {
        let (mut done, mut chunks) = (0, Vec::<Arc<u32>>::new());
        while done < len {
            let Some((chunk, from, n)) = stock.room(len - done) else {
                *made += 1;
                stock.add(*made);
                continue;
            };
            assert!(n > 0 && from.is_multiple_of(16) && from + n <= CHUNK);
            if chunks.last().is_none_or(|last| !Arc::ptr_eq(last, &chunk)) {
                chunks.push(chunk);
            }
            done += n;
        }
        chunks
    }

    #[test]
    fn small_batches_share_a_piece_of_memory() {
        let (mut stock, mut made) = (Stock::default(), 0);
        // Forty batches of 100 KiB, and the card is through with none of them yet.
        let sent: Vec<_> = (0..40).map(|_| take(&mut stock, 100 << 10, &mut made)).collect();
        assert_eq!(made, 1, "3.9 MiB lie in one piece of 8");
        // It is not free as long as one batch has it, and no byte of it is given twice.
        let mut sent = sent.into_iter();
        let last = sent.next_back().unwrap();
        for chunks in sent {
            assert!(stock.back(chunks).is_empty() && stock.free.is_empty());
        }
        assert_eq!(stock.room(16).map(|(_, from, _)| from), Some(40 * (100 << 10)));
        assert!(stock.back(last).is_empty());
        // Then it begins at its start again.
        assert_eq!(stock.room(16).map(|(_, from, n)| (from, n)), Some((0, 16)));
        assert_eq!(made, 1);
    }

    #[test]
    fn a_full_piece_of_memory_comes_back_with_its_last_batch() {
        let (mut stock, mut made) = (Stock::default(), 0);
        let first = take(&mut stock, CHUNK - 16, &mut made);
        // It lies in the rest of the first and in a second.
        let second = take(&mut stock, 48, &mut made);
        assert_eq!((first.len(), second.len(), made), (1, 2, 2));
        assert!(stock.back(first).is_empty() && stock.free.is_empty(), "the second has bytes in it");
        assert!(stock.back(second).is_empty());
        assert_eq!(stock.free, [1]);
        // Of many at once only some stay.
        let many = take(&mut stock, 20 * CHUNK, &mut made);
        assert_eq!(made, 20);
        assert_eq!(stock.back(many).len() + stock.free.len(), 19, "all but the open one");
        assert_eq!(stock.free.len(), KEPT);
    }
}

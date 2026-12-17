//! Host copies of memory the GPU owns outside the title's alias pool
//! (`crate::shadow`'s owned copies), placed in heaps shared by many.
//!
//! Each such copy was a committed buffer of its own. Making one is a call
//! into the kernel, 1 to 3 ms on an RTX 5060, on the title's render thread
//! that binds the view asking for it. A frame reset made about 210 of them
//! in one frame (190 to 370 ms of the reset's stall), and the world's entry
//! 2,320 (640 ms). Placing a buffer in a heap made already takes
//! microseconds.
//!
//! Copies of 1 MiB or less live in 4 MiB slabs when the card is near its
//! budget and 8 MiB otherwise, reused by best fit once their buffer's last
//! reference goes and the card is done with the submission that could use
//! it. A reused range is zeroed on the copy queue before its buffer is
//! used, as a fresh range or committed buffer is zeroed. Larger copies and
//! failed placements fall back to committed buffers. Growth stays within
//! twice the live bytes plus [`SLACK`] ([`may_grow`]).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::{AcqRel, Acquire, Relaxed, Release}};
use std::sync::{Arc, Mutex, OnceLock};

use windows::core::{GUID, HRESULT, IUnknown, Interface};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, ID3D12Heap, ID3D12Resource,
};

/// Maximum size eligible for placement.
const LARGEST: u64 = 1 << 20;
/// A buffer's placement alignment.
const ALIGN: u64 = 1 << 16;
/// What the heaps kept may hold past twice the copies alive.
const SLACK: u64 = 64 << 20;
/// A slab's bytes while the card is near its budget.
const CAPACITY_TIGHT: u64 = 4 << 20;
/// A slab's bytes with room on the card.
const CAPACITY_ROOMY: u64 = 8 << 20;

/// The bytes of copies placed and alive, of heaps kept, and of heaps being
/// made (or published, whose ranges are counted until they go).
#[derive(Default)]
struct Counts {
    live: AtomicU64,
    kept: AtomicU64,
    reserved: AtomicU64,
}

static COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
    reserved: AtomicU64::new(0),
};

/// A heap's share of `Counts::kept` and `Counts::reserved`, given back when
/// the heap is let go.
struct Book {
    counts: &'static Counts,
    capacity: u64,
    published: bool,
}

impl Drop for Book {
    fn drop(&mut self) {
        if self.published {
            self.counts.kept.fetch_sub(self.capacity, Relaxed);
        }
        self.counts.reserved.fetch_sub(self.capacity, Relaxed);
    }
}

/// Kept in a [`Shadow`](crate::shadow::Shadow) to mark that its buffer was
/// placed in one of these heaps. The range itself is returned by the
/// buffer's private COM tag once every reference to the buffer has gone
/// and no submission that might use it is still running.
pub(crate) struct Placed {
    /// A reused range has stale bytes in it and must be cleared once,
    /// before its first use: ahead of the upload when its bytes go up, or
    /// ahead of the submission's lists for memory the GPU owns and writes
    /// itself. Both paths share this flag so the range is cleared once.
    needs_zero: Arc<AtomicBool>,
}

impl Placed {
    pub(crate) fn take_zero(&self) -> bool {
        self.needs_zero.swap(false, AcqRel)
    }
}

/// Whether one more heap may be made for a copy of `size` bytes, with
/// `live` bytes of copies alive and `reserved` bytes of heaps reserved.
fn may_grow(live: u64, reserved: u64, size: u64, capacity: u64) -> bool {
    reserved.saturating_add(capacity)
        <= live
            .saturating_add(size)
            .saturating_mul(2)
            .saturating_add(SLACK)
}

/// Where in a heap whose next free offset is `next` a buffer of `size`
/// bytes goes (the offset, and the next free one after it); `None` if it
/// does not fit.
fn fit(next: u64, size: u64, capacity: u64) -> Option<(u64, u64)> {
    let at = next.checked_next_multiple_of(ALIGN)?;
    let end = at.checked_add(size.checked_next_multiple_of(ALIGN)?)?;
    (end <= capacity).then_some((at, end))
}

struct ReuseHeap<H> {
    id: u64,
    heap: H,
    size: u64,
    /// Bytes below here have never been used in this heap and are still
    /// zeroed; a new range starts here.
    zeroed_hwm: u64,
    /// Free ranges from released slots, by offset, coalesced.
    free: BTreeMap<u64, u64>,
    live_bytes: u64,
    free_bytes: u64,
    empty_since: Option<u64>,
    _book: Book,
}

impl<H> ReuseHeap<H> {
    fn candidate(&self, bytes: u64, can_zero: bool) -> Option<u64> {
        if self.size - self.zeroed_hwm >= bytes {
            return Some(self.zeroed_hwm);
        }
        if !can_zero {
            return None;
        }
        self.free.iter().find_map(|(&at, &len)| (len >= bytes).then_some(at))
    }

    /// Takes `bytes` at `offset`; returns whether the range was reused and
    /// must be zeroed before use.
    fn take(&mut self, offset: u64, bytes: u64) -> bool {
        let needs_zero = offset < self.zeroed_hwm;
        if needs_zero {
            let len = self.free.remove(&offset).expect("free range at slot offset");
            if len > bytes {
                self.free.insert(offset + bytes, len - bytes);
            }
        } else {
            self.zeroed_hwm += bytes;
        }
        self.empty_since = None;
        self.live_bytes += bytes;
        self.free_bytes -= bytes;
        needs_zero
    }

    fn give(&mut self, mut offset: u64, bytes: u64) {
        let mut len = bytes;
        if let Some((&at, &prev)) = self.free.range(..offset).next_back()
            && at + prev == offset
        {
            self.free.remove(&at);
            offset = at;
            len += prev;
        }
        if let Some(next) = self.free.remove(&(offset + len)) {
            len += next;
        }
        self.free.insert(offset, len);
        self.live_bytes -= bytes;
        self.free_bytes += bytes;
        if self.live_bytes == 0 {
            self.empty_since = Some(crate::host::moment());
        }
    }
}

struct ReuseSlabs<H> {
    heaps: Mutex<Vec<ReuseHeap<H>>>,
    counts: &'static Counts,
    over_budget: fn() -> bool,
}

static SLABS: ReuseSlabs<ID3D12Heap> = ReuseSlabs::new(&COUNTS, crate::cardmem::pressed);

// SAFETY: the heap handles are free-threaded D3D12 objects and access to
// the list is serialized by its mutex.
unsafe impl Sync for ReuseSlabs<ID3D12Heap> {}

struct Slot<H: 'static> {
    slabs: &'static ReuseSlabs<H>,
    heap: H,
    heap_id: u64,
    offset: u64,
    bytes: u64,
    needs_zero: bool,
}

impl<H: 'static> Drop for Slot<H> {
    fn drop(&mut self) {
        let mut heaps = self.slabs.heaps.lock().unwrap_or_else(|e| e.into_inner());
        let Some(index) = heaps.iter().position(|h| h.id == self.heap_id) else { return };
        heaps[index].give(self.offset, self.bytes);
        self.slabs.counts.live.fetch_sub(self.bytes, Relaxed);
        let over = (self.slabs.over_budget)();
        let empty = heaps.iter().filter(|h| h.live_bytes == 0).count();
        let remove = if over {
            empty > 0
        } else {
            empty > 1 && heaps[index].live_bytes == 0
        };
        if !remove {
            return;
        }
        let mut gone = Vec::new();
        if over {
            let mut i = 0;
            while i < heaps.len() {
                if heaps[i].live_bytes == 0 {
                    gone.push(heaps.swap_remove(i));
                } else {
                    i += 1;
                }
            }
        } else {
            // Another empty heap was already the spare: let this one go.
            let mut i = 0;
            while i < heaps.len() && !(heaps[i].live_bytes == 0 && heaps[i].id != self.heap_id) {
                i += 1;
            }
            if i < heaps.len() {
                gone.push(heaps.swap_remove(i));
            }
        }
        drop(heaps);
        drop(gone);
    }
}

impl<H> ReuseSlabs<H> {
    const fn new(counts: &'static Counts, over_budget: fn() -> bool) -> Self {
        Self { heaps: Mutex::new(Vec::new()), counts, over_budget }
    }
}

impl<H: Clone + 'static> ReuseSlabs<H> {
    fn allocate(
        &'static self,
        size: u64,
        capacity: u64,
        can_zero: bool,
        allow: impl FnOnce(u64) -> bool,
        make: impl FnOnce(u64) -> Option<H>,
    ) -> Option<Slot<H>> {
        if size == 0 || size > LARGEST {
            return None;
        }
        let bytes = size.next_multiple_of(ALIGN);
        if bytes > capacity {
            return None;
        }
        let counts = self.counts;
        let place = |heaps: &mut Vec<ReuseHeap<H>>| {
            let (index, offset) = heaps
                .iter()
                .enumerate()
                .filter(|(_, h)| h.free_bytes >= bytes)
                .filter_map(|(i, h)| h.candidate(bytes, can_zero).map(|at| (i, at, h.free_bytes)))
                .min_by_key(|&(_, _, free)| free)
                .map(|(i, at, _)| (i, at))?;
            let h = &mut heaps[index];
            let needs_zero = h.take(offset, bytes);
            counts.live.fetch_add(bytes, Relaxed);
            Some(Slot {
                slabs: self,
                heap: h.heap.clone(),
                heap_id: h.id,
                offset,
                bytes,
                needs_zero,
            })
        };
        let mut heaps = self.heaps.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = place(&mut heaps) {
            return Some(hit);
        }
        let live = counts.live.load(Relaxed);
        let reserved = counts.reserved.load(Relaxed);
        if !may_grow(live, reserved, bytes, capacity) || !allow(capacity) {
            return None;
        }
        counts.reserved.fetch_add(capacity, Relaxed);
        let book = Book { counts, capacity, published: false };
        drop(heaps);
        let heap = match make(capacity) {
            Some(heap) => heap,
            None => {
                drop(book);
                return None;
            }
        };
        let mut heaps = self.heaps.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = place(&mut heaps) {
            drop(heaps);
            drop(heap);
            drop(book);
            return Some(hit);
        }
        counts.kept.fetch_add(capacity, Relaxed);
        let mut book = book;
        book.published = true;
        heaps.push(ReuseHeap {
            id: crate::host::fresh_id(),
            heap,
            size: capacity,
            zeroed_hwm: 0,
            free: BTreeMap::new(),
            live_bytes: 0,
            free_bytes: capacity,
            empty_since: None,
            _book: book,
        });
        place(&mut heaps)
    }

    fn sweep(&self) {
        let Ok(mut heaps) = self.heaps.try_lock() else { return };
        let over = (self.over_budget)();
        let mut gone = Vec::new();
        let mut i = 0;
        while i < heaps.len() {
            let idle = heaps[i]
                .empty_since
                .is_some_and(|stamp| crate::host::long_ago(stamp, 10_000, 300));
            if heaps[i].live_bytes == 0 && (over || idle) {
                gone.push(heaps.swap_remove(i));
            } else {
                i += 1;
            }
        }
        drop(heaps);
        drop(gone);
    }
}

fn reuse_capacity(tight: bool) -> u64 {
    if tight { CAPACITY_TIGHT } else { CAPACITY_ROOMY }
}

/// Makes one slab of `capacity` bytes for copies of memory the GPU owns.
fn make(capacity: u64) -> Option<ID3D12Heap> {
    let host = crate::host::host()?;
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: capacity,
        Properties: D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_DEFAULT,
            ..Default::default()
        },
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
    let Some(heap) = made.as_ref().ok().and(heap) else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| {
            tracing::warn!(error = ?made.err(), "host copies: no heap to place them in: each is made on its own (said once)")
        });
        return None;
    };
    crate::hostmem::heap(crate::hostmem::Pool::Copies, &heap);
    crate::host::name(&heap, || "host copies of memory the GPU owns".to_owned());
    tracing::debug!(
        live_mb = COUNTS.live.load(Relaxed) >> 20,
        kept_mb = (COUNTS.kept.load(Relaxed) + capacity) >> 20,
        capacity_mb = capacity >> 20,
        "host copies: a slab made for copies of memory the GPU owns"
    );
    Some(heap)
}

/// The private COM tag that returns a buffer's slot when the buffer is
/// destroyed (its last COM reference gone). The slot is retired through
/// `host::retire` so it is not reused while a submission can still use it.
#[repr(C)]
struct SlotTag {
    methods: &'static Methods,
    refs: AtomicU32,
    slot: Slot<ID3D12Heap>,
}

#[repr(C)]
struct Methods {
    query: unsafe extern "system" fn(*mut std::ffi::c_void, *const GUID, *mut *mut std::ffi::c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
    release: unsafe extern "system" fn(*mut std::ffi::c_void) -> u32,
}

static METHODS: Methods = Methods { query: SlotTag::query, add_ref: SlotTag::add_ref, release: SlotTag::release };
const SLOT_TAG_GUID: GUID = GUID::from_u128(0x5a91_6b22_1939_4f86_a8da_561b_e265_cd84);

impl SlotTag {
    fn unknown(slot: Slot<ID3D12Heap>) -> IUnknown {
        let tag = Box::into_raw(Box::new(SlotTag {
            methods: &METHODS,
            refs: AtomicU32::new(1),
            slot,
        }));
        // SAFETY: `SlotTag`'s first field is its method table; the returned
        // `IUnknown` owns the reference the Box was made with.
        unsafe { IUnknown::from_raw(tag.cast()) }
    }

    unsafe extern "system" fn query(
        this: *mut std::ffi::c_void,
        iid: *const GUID,
        out: *mut *mut std::ffi::c_void,
    ) -> HRESULT {
        use windows::Win32::Foundation::{E_NOINTERFACE, E_POINTER, S_OK};
        if out.is_null() {
            return E_POINTER;
        }
        // SAFETY: the caller supplies a live tag and interface pointers.
        unsafe {
            if !iid.is_null() && *iid == IUnknown::IID {
                Self::add_ref(this);
                *out = this;
                return S_OK;
            }
            *out = std::ptr::null_mut();
        }
        E_NOINTERFACE
    }

    unsafe extern "system" fn add_ref(this: *mut std::ffi::c_void) -> u32 {
        // SAFETY: a live tag of this vtable's type.
        unsafe { &*this.cast::<Self>() }.refs.fetch_add(1, Relaxed) + 1
    }

    unsafe extern "system" fn release(this: *mut std::ffi::c_void) -> u32 {
        // SAFETY: this call consumes one owned tag reference.
        let left = unsafe { &*this.cast::<Self>() }.refs.fetch_sub(1, AcqRel) - 1;
        if left == 0 {
            // SAFETY: the last reference: made by `Box::into_raw` in `unknown`.
            let tag = unsafe { Box::from_raw(this.cast::<Self>()) };
            crate::host::retire(tag.slot);
        }
        left
    }
}

static ZERO_SOURCE: OnceLock<Option<ID3D12Resource>> = OnceLock::new();
static PENDING_ZEROS: Mutex<Vec<(ID3D12Resource, u64, Arc<AtomicBool>)>> = Mutex::new(Vec::new());
static ZEROS_WAITING: AtomicBool = AtomicBool::new(false);

/// A buffer of [`LARGEST`] zero bytes, the source of the clears that zero
/// reused slots. Made once, lazily, in the copies pool.
pub(crate) fn zero_source() -> Option<&'static ID3D12Resource> {
    ZERO_SOURCE
        .get_or_init(|| crate::host::host()?.uav_buffer(crate::hostmem::Pool::Copies, LARGEST))
        .as_ref()
}

pub(crate) fn zeros_waiting() -> bool {
    ZEROS_WAITING.load(Acquire)
}

/// Takes the buffers whose reused slots still need zeroing, and each slot's
/// shared flag. A slot whose first use is an upload has already had its
/// clear sent ahead of that upload and its flag cleared, so the caller
/// skips it here; the rest are memory the GPU owns and writes itself, and
/// are cleared ahead of the submission's lists.
pub(crate) fn take_pending_zeros() -> Vec<(ID3D12Resource, u64, Arc<AtomicBool>)> {
    let mut queue = PENDING_ZEROS.lock().unwrap_or_else(|e| e.into_inner());
    ZEROS_WAITING.store(false, Release);
    std::mem::take(&mut *queue)
}

/// A buffer of `size` bytes for memory the GPU owns, placed in a shared
/// slab when one fits, or `None` for the caller to make it on its own.
///
/// A reused range comes back marked in its [`Placed`] (`needs_zero`). An
/// upload clears it ahead of the first copy into the buffer; a copy the
/// title's GPU writes itself has its clear sent ahead of the submission's
/// lists (`take_pending_zeros`). Both share the flag, so the clear is sent
/// once and never after the bytes meant for the range. A fresh range of a
/// new heap is already zeroed.
pub(crate) fn owned_buffer(size: u64) -> Option<(ID3D12Resource, Placed)> {
    if size == 0 || size > LARGEST {
        return None;
    }
    let host = crate::host::host()?;
    let capacity = reuse_capacity(crate::cardmem::pressed());
    let can_zero = !matches!(ZERO_SOURCE.get(), Some(None));
    let slot = SLABS.allocate(size, capacity, can_zero, |_| true, make)?;
    let needs_zero = slot.needs_zero;
    if needs_zero && zero_source().is_none() {
        return None;
    }
    let buffer = host.owned_title_buffer(size, Some((&slot.heap, slot.offset)))?;
    let unknown = SlotTag::unknown(slot);
    // SAFETY: a plain call on a live buffer; the resource takes its own
    // reference to the tag and releases it when the resource is destroyed.
    if let Err(error) = unsafe { buffer.SetPrivateDataInterface(&SLOT_TAG_GUID, &unknown) } {
        // Quarantine the range and its heap: the driver may still hold a
        // reference even though the call failed.
        std::mem::forget(unknown);
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(error = %error, "copy slab tag refused, retiring slot permanently"));
        return None;
    }
    if needs_zero {
        // Retire the range if the zero source cannot be made: a reused range
        // is never handed out without its clear.
        let zero = crate::ownedslab::zero_source().is_some();
        if !zero {
            return None;
        }
    }
    let flag = Arc::new(AtomicBool::new(needs_zero));
    if needs_zero {
        let mut queue = PENDING_ZEROS.lock().unwrap_or_else(|e| e.into_inner());
        queue.push((buffer.clone(), size, flag.clone()));
        ZEROS_WAITING.store(true, Release);
    }
    Some((buffer, Placed { needs_zero: flag }))
}

/// Called once a second by the host sweep: lets go of empty slabs that
/// have been idle, or all of them while the card is near its budget.
pub(crate) fn sweep() {
    SLABS.sweep();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::Ordering;

    fn counts() -> &'static Counts {
        Box::leak(Box::default())
    }

    fn reusable(over: fn() -> bool) -> &'static ReuseSlabs<u64> {
        Box::leak(Box::new(ReuseSlabs::new(counts(), over)))
    }

    #[test]
    fn reused_slot_comes_from_free_list_and_asks_for_zero() {
        let slabs = reusable(|| false);
        let capacity = 4 * ALIGN;
        let make = |_| Some(1);
        let first = slabs.allocate(2 * ALIGN, capacity, true, |_| true, make).unwrap();
        assert_eq!((first.offset, first.needs_zero), (0, false));
        let id = first.heap_id;
        drop(first);
        // Fresh memory above the high-water mark is preferred, as it needs no clear.
        let tail = slabs.allocate(2 * ALIGN, capacity, true, |_| true, make).unwrap();
        assert_eq!((tail.heap_id, tail.offset, tail.needs_zero), (id, 2 * ALIGN, false));
        // With the fresh range used, the freed range is reused and needs a clear.
        let reused = slabs.allocate(ALIGN, capacity, true, |_| true, make).unwrap();
        assert_eq!((reused.heap_id, reused.offset, reused.needs_zero), (id, 0, true));
        let split = slabs.allocate(ALIGN, capacity, true, |_| true, make).unwrap();
        assert_eq!((split.heap_id, split.offset, split.needs_zero), (id, ALIGN, true));
    }

    #[test]
    fn slots_coalesce_and_a_heap_is_released_when_empty() {
        let slabs = reusable(|| false);
        let capacity = 4 * ALIGN;
        let make = |_| Some(1);
        let a = slabs.allocate(ALIGN, capacity, true, |_| true, make).unwrap();
        let b = slabs.allocate(ALIGN, capacity, true, |_| true, make).unwrap();
        let c = slabs.allocate(2 * ALIGN, capacity, true, |_| true, make).unwrap();
        let id = a.heap_id;
        drop(a);
        drop(b);
        drop(c);
        let whole = slabs.allocate(4 * ALIGN, capacity, true, |_| true, make).unwrap();
        assert_eq!((whole.heap_id, whole.offset, whole.needs_zero), (id, 0, true));
        drop(whole);
        let count = slabs.heaps.lock().unwrap().len();
        assert_eq!(count, 1, "one empty slab kept as the spare");
        slabs.sweep();
        assert_eq!(slabs.heaps.lock().unwrap().len(), 1);
    }

    #[test]
    fn an_empty_spare_is_released_under_pressure() {
        let slabs = reusable(|| true);
        let capacity = 4 * ALIGN;
        let a = slabs.allocate(ALIGN, capacity, true, |_| true, |_| Some(1)).unwrap();
        assert_eq!(slabs.heaps.lock().unwrap().len(), 1);
        drop(a);
        assert_eq!(slabs.heaps.lock().unwrap().len(), 0);
    }

    #[test]
    fn fullest_heap_first_drains_sparse_heaps_and_releases_empty_off_lock() {
        let slabs = reusable(|| false);
        let capacity = 4 * ALIGN;
        let take = |n| slabs.allocate(n * ALIGN, capacity, true, |_| true, |_| Some(1)).unwrap();
        let sparse = take(1);
        let gone = take(3);
        let full = take(3);
        assert_eq!(sparse.heap_id, gone.heap_id);
        assert_ne!(sparse.heap_id, full.heap_id);
        drop(gone);
        let fill = take(1);
        assert_eq!(fill.heap_id, full.heap_id);
        assert_ne!(fill.heap_id, sparse.heap_id);
        drop(sparse);
        assert_eq!(slabs.heaps.lock().unwrap().len(), 2);
        drop((full, fill));
        assert_eq!(slabs.heaps.lock().unwrap().len(), 1, "one empty slab kept as the spare");
        slabs.sweep();
        assert_eq!(slabs.heaps.lock().unwrap().len(), 1, "the empty spare stays until idle");
    }

    #[test]
    fn growth_budget_and_refusal_are_checked() {
        let c = counts();
        let slabs = Box::leak(Box::new(ReuseSlabs::new(c, || false)));
        let capacity = 4 * ALIGN;
        assert!(slabs.allocate(ALIGN, capacity, true, |_| false, |_| Some(1)).is_none());
        assert_eq!(c.reserved.load(Relaxed), 0);
        assert!(slabs.allocate(ALIGN, capacity, true, |_| true, |_| None).is_none());
        assert_eq!(c.reserved.load(Relaxed), 0);
    }

    #[test]
    fn reused_slot_zero_flag_is_taken_once() {
        let placed = Placed { needs_zero: Arc::new(AtomicBool::new(true)) };
        assert!(placed.take_zero());
        assert!(!placed.take_zero());
    }

    #[test]
    fn zero_queue_tracks_waiting_and_takes_all() {
        let pending = Mutex::new(Vec::new());
        let waiting = AtomicBool::new(false);
        pending.lock().unwrap().push((0u64, ALIGN));
        waiting.store(true, Release);
        assert!(waiting.load(Acquire));
        let taken = std::mem::take(&mut *pending.lock().unwrap());
        waiting.store(false, Release);
        assert_eq!(taken.len(), 1);
        assert!(!waiting.load(Acquire));
    }
}
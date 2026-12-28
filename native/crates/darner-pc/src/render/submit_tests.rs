use super::super::rays::own_buffer;
use super::super::testgpu::Gpu;
use super::*;

/// Numbers in a buffer that lists copy from place to place: what is in the last says in which order they ran.
struct Bench {
    gpu: Gpu,
    s: Arc<Submission>,
    places: ID3D12Resource,
    /// What tests hold queues back with ([`Self::gate`]).
    gates: Mutex<Vec<ID3D12Fence>>,
}

impl Bench {
    fn new() -> Option<Bench> {
        let gpu = Gpu::get()?;
        let s = Arc::new(Submission::new(&gpu.device, gpu.queue.clone(), Mapper::new(&gpu.device).unwrap()).unwrap());
        let places = own_buffer(&gpu.device, 1024).unwrap();
        Some(Bench { gpu, s, places, gates: Mutex::default() })
    }

    /// A fence that nobody has signalled yet.
    fn gate(&self) -> ID3D12Fence {
        // SAFETY: a plain creation.
        let gate: ID3D12Fence = unsafe { self.gpu.device.CreateFence(0, D3D12_FENCE_FLAG_NONE) }.unwrap();
        lock(&self.gates).push(gate.clone());
        gate
    }

    fn put(&self, numbers: &[u32]) {
        self.gpu.write_buffer(&self.places, 0, &numbers.iter().flat_map(|n| n.to_le_bytes()).collect::<Vec<_>>());
    }

    fn has(&self, n: usize) -> Vec<u32> {
        self.gpu.read_buffer(&self.places, 0, 4 * n as u64).chunks(4).map(|b| u32::from_le_bytes(b.try_into().unwrap())).collect()
    }

    /// A closed list that copies the number at `from` to `to`.
    fn copy(&self, compute: bool, from: u64, to: u64) -> Order {
        let o = self.s.open(compute).unwrap();
        let all = [D3D12_GLOBAL_BARRIER {
            SyncBefore: D3D12_BARRIER_SYNC_ALL,
            SyncAfter: D3D12_BARRIER_SYNC_ALL,
            AccessBefore: D3D12_BARRIER_ACCESS_COMMON,
            AccessAfter: D3D12_BARRIER_ACCESS_COMMON,
        }];
        let group = [D3D12_BARRIER_GROUP {
            Type: D3D12_BARRIER_TYPE_GLOBAL,
            NumBarriers: 1,
            Anonymous: D3D12_BARRIER_GROUP_0 { pGlobalBarriers: all.as_ptr() },
        }];
        // SAFETY: a fresh list of ours; a buffer that lives as long as the test. (By way of a third place: a buffer is not copied onto itself.)
        unsafe {
            let between = own_buffer(&self.gpu.device, 256).unwrap();
            o.list.Barrier(&group);
            o.list.CopyBufferRegion(&between, 0, &self.places, 4 * from, 4);
            o.list.Barrier(&group);
            o.list.CopyBufferRegion(&self.places, 4 * to, &between, 0, 4);
            o.list.Barrier(&group);
            o.list.Close().unwrap();
            // (It goes when the process does.)
            std::mem::forget(between);
        }
        Order::Run(o)
    }

    /// Until `f` says so, with what the thread that follows the queues does.
    fn until(&self, what: &str, f: impl Fn() -> bool) {
        let began = Instant::now();
        while !f() {
            assert!(began.elapsed() < Duration::from_secs(5), "{what}");
            self.s.land();
            std::thread::sleep(Duration::from_micros(200));
        }
    }

    fn quiet(&self) {
        let said = self.gpu.complaints();
        assert!(said.is_empty(), "{}", said.join(" | "));
    }
}

/// A test that fails while a queue waits for what only the test would have said lets that queue go: else it waits for ever, and who gives it back with it.
impl Drop for Bench {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            return;
        }
        let words = lock(&self.s.signals.all).values().map(|s| s.fence.clone()).collect::<Vec<_>>();
        for fence in words.iter().chain(&*lock(&self.gates)) {
            // SAFETY: a live fence; more than any test waits for.
            let _ = unsafe { fence.Signal(1 << 60) };
        }
        // What their lists use lives until they are through, if that is soon.
        let began = Instant::now();
        for queue in self.s.cards.iter().map(|c| &c.queue).chain([self.s.back.queue()]) {
            // SAFETY: a plain creation, a signal behind all the queue has, and plain queries.
            unsafe {
                let Ok(end) = self.gpu.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) else { return };
                let _ = queue.Signal(&end, 1);
                while end.GetCompletedValue() < 1 && began.elapsed() < Duration::from_secs(5) {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
    }
}

#[test]
fn lists_the_card_is_through_with_are_begun_anew_ahead() {
    let Some(b) = Bench::new() else { return };
    b.put(&[5, 0, 0]);
    let done = Arc::new(Word::default());
    let pairs = |what: &[Mutex<Vec<usize>>; 2]| what.each_ref().map(|p| lock(p).len());
    // Two for graphics and one for dispatches, one after the other.
    let round = |value: u64| {
        b.s.go(0, vec![b.copy(false, 0, 1), b.copy(false, 1, 2)]);
        b.s.signal(0, &done, value);
        b.until("the batch", || done.now() == value);
        b.s.go(1, vec![b.copy(true, 2, 0)]);
        b.s.signal(1, &done, value + 1);
        b.until("the dispatches' batch", || done.now() == value + 1);
    };
    round(1);
    assert_eq!((pairs(&b.s.free), pairs(&b.s.ready)), ([2, 1], [0, 0]));
    // Nobody made them ready: whoever wants one begins it.
    round(3);
    assert_eq!((lock(&b.s.pairs).len(), b.s.counts.unready.load(Relaxed)), (3, 3));
    // The thread that does it, from now on (it ends with the process).
    let s = b.s.clone();
    std::thread::spawn(move || s.make_ready());
    b.until("they are ready", || pairs(&b.s.ready) == [2, 1]);
    round(5);
    b.until("they are ready again", || pairs(&b.s.ready) == [2, 1] && pairs(&b.s.free) == [0, 0]);
    round(7);
    assert_eq!((lock(&b.s.pairs).len(), b.s.counts.unready.load(Relaxed)), (3, 3), "none was made, none begun by who wanted it");
    assert_eq!(b.has(3), [5; 3]);
    b.quiet();
}

/// Rows for the title's processor go over the bus by a queue of their own: the queue that made them goes on, and nobody hears of its batch, nor finds
/// the words it wrote, before they are there.
#[test]
fn a_batch_is_over_when_its_rows_are_there() {
    let Some(b) = Bench::new() else { return };
    b.put(&[7, 0, 0, 0]);
    let (first, second) = (Arc::new(Word::default()), Arc::new(Word::default()));
    let said = AtomicU64::new(0);
    let rooms = crate::render::back::Rooms::default();
    let room = rooms.take(&b.gpu.device, 100, false).expect("a room");
    b.gpu.write_buffer(&room.buffer, 0, &[9u32, 8].map(u32::to_le_bytes).concat());
    // The queue for rows is held up.
    let gate = b.gate();
    // SAFETY: it lives until then.
    unsafe { b.s.back.hold(&gate) };
    let Order::Run(mut open) = b.copy(false, 0, 1) else { unreachable!() };
    open.back.push(crate::render::back::Row { room: Some(room), from: 4, to: b.places.clone(), at: 8, bytes: 4 });
    b.s.go(0, vec![Order::Run(open), Order::Write { address: said.as_ptr() as u64, value: 5 }]);
    b.s.signal(0, &first, 1);
    b.s.go(0, vec![b.copy(false, 0, 3)]);
    b.s.signal(0, &second, 1);
    // SAFETY: a plain query.
    b.until("the graphics queue goes on", || unsafe { b.s.cards[0].done.GetCompletedValue() } == 2);
    b.s.land();
    assert_eq!((first.now(), second.now(), said.load(Relaxed)), (0, 0, 0));
    assert!(rooms.take(&b.gpu.device, 100, false).is_some_and(|r| r.buffer != rooms.first()), "its room is in use");
    // SAFETY: our own fence.
    unsafe { gate.Signal(1) }.unwrap();
    b.until("the rows", || first.now() == 1 && second.now() == 1);
    assert_eq!((said.load(Relaxed), b.has(4)), (5, vec![7, 7, 8, 7]));
    assert!(rooms.take(&b.gpu.device, 100, false).is_some_and(|r| r.buffer == rooms.first()), "and free again");
    assert_eq!(rooms.there(), (2, 2 << 20));
    // On a full card none is made, but what is there and large enough serves on.
    let held = rooms.take(&b.gpu.device, 100, true).expect("one that is there");
    assert!(rooms.take(&b.gpu.device, 2 << 20, true).is_none());
    assert_eq!(rooms.there(), (1, 1 << 20));
    drop(held);
    assert!(rooms.take(&b.gpu.device, 100, true).is_some() && rooms.take(&b.gpu.device, 2 << 20, false).is_some());
    b.quiet();
}

/// For a game that stands still: also while somebody has a queue, and nobody is waited for.
#[test]
fn how_far_the_card_has_come_can_be_said() {
    let Some(b) = Bench::new() else { return };
    let done = Arc::new(Word::default());
    b.s.go(0, vec![b.copy(false, 0, 1)]);
    b.s.signal(0, &done, 1);
    b.until("the batch", || done.now() == 1);
    assert_eq!(b.s.how_far(), "the card is there, and its queues have come to signal 1 of 1; 0 of 0; 0 of 0; 0 of 0; 0 of 0");
    // The second of them waits for a word that nobody writes.
    let never = AtomicU64::new(0);
    b.s.go(1, vec![Order::Wait { address: never.as_ptr() as u64, value: 1 }, b.copy(true, 0, 1)]);
    b.s.signal(1, &done, 2);
    let held = lock(&b.s.cards[2].going);
    assert_eq!(b.s.how_far(), "the card is there, and its queues have come to signal 1 of 1; 0 of 1; 0, and somebody is just handing it work; 0 of 0; 0 of 0");
    drop(held);
    b.s.told(never.as_ptr() as u64, 1);
    b.until("the dispatches' batch", || done.now() == 2);
    b.quiet();
}

#[test]
fn queues_wait_for_each_others_words_whichever_comes_first() {
    let Some(b) = Bench::new() else { return };
    let words = [AtomicU64::new(0), AtomicU64::new(0)];
    let at = [words[0].as_ptr() as u64, words[1].as_ptr() as u64];
    b.put(&[7, 0, 0, 0]);
    // The one that waits is given to its queue first; and the third for a word of the second's.
    b.s.go(2, vec![Order::Wait { address: at[1], value: 3 }, b.copy(true, 2, 3)]);
    b.s.sent(2);
    b.s.go(1, vec![Order::Wait { address: at[0], value: 3 }, b.copy(true, 1, 2), Order::Write { address: at[1], value: 3 }]);
    b.s.sent(1);
    // (Their batches end before what they wait for is given to anybody.)
    let done: [Arc<Word>; 3] = Default::default();
    b.s.signal(1, &done[1], 12);
    b.s.signal(2, &done[2], 13);
    std::thread::sleep(Duration::from_millis(20));
    b.s.land();
    assert_eq!(words[1].load(Relaxed), 0, "it ran before what it waits for");
    assert!(done.iter().all(|d| d.now() == 0), "a batch is through that has not begun");
    b.s.go(0, vec![b.copy(false, 0, 1), Order::Write { address: at[0], value: 3 }, Order::Note { address: at[0] + 4, value: 9 }]);
    b.s.signal(0, &done[0], 11);
    b.until("the queues are not through", || done.iter().map(|d| d.now()).eq([11, 12, 13]));
    assert_eq!(b.has(4), [7; 4]);
    assert_eq!(words.each_ref().map(|w| w.load(Relaxed)), [3 | 9 << 32, 3], "what the processor finds in memory");
    // (Two were waited for before anybody was seen to write them; nothing is left of that.)
    let s = &b.s.signals;
    assert_eq!([&s.waits, &s.writes, &s.strange, &s.fell, &s.gone].map(|c| c.load(Relaxed)), [2, 2, 2, 0, 0]);
    b.until("words are late for ever", || !s.any_late());
    // Everything of a batch goes out in as few calls as its waits and writes allow.
    let before = b.s.counts.calls[0].load(Relaxed);
    b.s.go(0, vec![b.copy(false, 0, 1), b.copy(false, 1, 2)]);
    b.s.go(0, vec![b.copy(false, 2, 3), Order::Write { address: at[0], value: 4 }, b.copy(false, 0, 1)]);
    b.s.sent(0);
    assert_eq!(b.s.counts.calls[0].load(Relaxed), before + 2);
    b.s.signal(0, &done[0], 12);
    b.until("the second batch", || done[0].now() == 12);
    assert_eq!(words[0].load(Relaxed), 4 , "the whole word is written");
    b.quiet();
}

#[test]
fn a_queue_waits_for_what_the_processor_writes() {
    for which in [0, 3] {
        for_the_processor(which);
    }
}

fn for_the_processor(which: usize) {
    let Some(b) = Bench::new() else { return };
    let words = [AtomicU64::new(0), AtomicU64::new(0)];
    let at = words.each_ref().map(|w| w.as_ptr() as u64);
    b.put(&[5, 0]);
    let done: Arc<Word> = Arc::default();
    let waits = |address: u64, value| {
        b.s.go(which, vec![Order::Wait { address, value }, b.copy(which != 0, 0, 1)]);
        b.s.signal(which, &done, value);
        std::thread::sleep(Duration::from_millis(20));
        b.s.land();
        assert_ne!(done.now(), value, "it did not wait");
    };
    // We are told of the first word.
    waits(at[0], 1);
    words[0].store(1, Release);
    b.s.told(at[0], 1);
    b.until("the word was told", || done.now() == 1);
    waits(at[0], 2);
    b.s.told(at[0], 2);
    b.until("the word was told again", || done.now() == 2);
    // Of the second nobody says anything: it is looked at.
    waits(at[1], 3);
    assert!(b.s.signals.any_late());
    words[1].store(4, Release);
    b.until("the word was looked at", || done.now() == 3);
    assert_eq!(b.has(2), [5, 5]);
    // One that was reached long ago holds nobody up.
    b.s.go(which, vec![Order::Wait { address: at[1], value: 4 }, b.copy(which != 0, 0, 1)]);
    b.s.signal(which, &done, 4);
    b.until("a word that was there", || done.now() == 4);
    b.quiet();
}

/// The engine's words lie in a heap of more than a gigabyte. (Asked what is at such an address, Windows walks to the heap's end: a frame took
/// 110 ms instead of 20, two for every word.)
#[test]
fn a_word_in_a_large_heap_is_looked_at_in_no_time() {
    use windows::Win32::System::Memory::*;
    const BYTES: usize = 256 << 20;
    let Some(b) = Bench::new() else { return };
    // SAFETY: memory of our own, given back below; a word in it.
    let word = unsafe {
        let heap = VirtualAlloc(None, BYTES, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
        assert!(!heap.is_null());
        for page in (0..BYTES).step_by(4096) {
            heap.cast::<u8>().add(page).write(1);
        }
        heap.cast::<u64>().write(0);
        AtomicU64::from_ptr(heap.cast())
    };
    let done: Arc<Word> = Arc::default();
    b.put(&[4, 0]);
    // For one that waits, and for one that the card wrote.
    b.s.go(0, vec![Order::Wait { address: word.as_ptr() as u64, value: 1 }, b.copy(false, 0, 1)]);
    b.s.signal(0, &done, 1);
    let best = |f: &dyn Fn()| {
        let took = |_| {
            let began = Instant::now();
            f();
            began.elapsed()
        };
        (0..20).map(took).min().unwrap()
    };
    let looks = best(&|| _ = b.s.land());
    assert!(looks < Duration::from_micros(150), "{looks:?} for a look at a word");
    word.store(1, Release);
    b.until("the word was looked at", || done.now() == 1);
    b.s.go(0, vec![Order::Write { address: word.as_ptr() as u64, value: 2 }]);
    b.s.signal(0, &done, 2);
    b.until("a batch that writes", || done.now() == 2);
    assert_eq!(word.load(Relaxed), 2);
    b.quiet();
    // SAFETY: nobody looks there any more.
    unsafe { VirtualFree(word.as_ptr().cast(), 0, MEM_RELEASE).unwrap() };
}

#[test]
fn lists_are_used_again_when_their_batch_is_through() {
    let Some(b) = Bench::new() else { return };
    let done: Arc<Word> = Arc::default();
    b.put(&[1, 2, 3]);
    for round in 1..=4 {
        b.s.go(0, (0..3).map(|_| b.copy(false, 0, 1)).collect());
        b.s.signal(0, &done, round);
        b.until("a round", || done.now() == round);
    }
    assert_eq!(lock(&b.s.pairs).len(), 3, "the lists of the first round do for all");
    // A list for dispatches does not go to the queue for graphics; one that is not to run is free again at once.
    b.s.go(0, vec![b.copy(true, 0, 1)]);
    b.s.forgotten(vec![b.copy(false, 0, 1), Order::Write { address: 0, value: 1 }]);
    b.s.waste(match b.copy(false, 0, 1) {
        Order::Run(o) => o,
        _ => unreachable!(),
    });
    // And one for a list of the engine's that is none of ours.
    let nobody = 5usize;
    match b.copy(false, 0, 1) {
        Order::Run(o) => b.s.send(o, std::ptr::from_ref(&nobody) as usize),
        _ => unreachable!(),
    }
    let c = &b.s.counts;
    assert_eq!([&c.wrong, &c.stale, &c.nowhere].map(|c| c.load(Relaxed)), [1, 1, 1]);
    assert_eq!(b.s.free.each_ref().map(|f| lock(f).len()), [3, 1]);
    assert!(b.s.line().contains("12+0+0+0+0 run in 4+0+0+0+0 calls"), "{}", b.s.line());
    b.quiet();
}

#[test]
fn who_sleeps_on_a_word_is_woken() {
    let waits = || super::WAITS.iter().map(|n| n.load(Relaxed)).collect::<Vec<_>>();
    let word: Arc<Word> = Arc::default();
    // (It counts in 56 bits: this is one before the count begins anew.)
    word.reached((1 << 56) - 1);
    let before = waits();
    word.wait((1 << 56) - 3);
    let sleeper = {
        let word = word.clone();
        std::thread::spawn(move || {
            let began = Instant::now();
            word.wait(1);
            began.elapsed()
        })
    };
    // (Not so long that it looks by itself.)
    std::thread::sleep(Duration::from_millis(10));
    word.reached(1 << 56);
    std::thread::sleep(Duration::from_millis(5));
    word.reached(1 << 56 | 1);
    let slept = sleeper.join().unwrap();
    assert!((Duration::from_millis(10)..Duration::from_millis(1000)).contains(&slept), "{slept:?}");
    let new: Vec<_> = waits().iter().zip(before).map(|(a, b)| a - b).collect();
    assert_eq!((new[0], new[1], new[2] + new[3]), (1, 0, 1), "{new:?}");
}

/// What lists use may go when none is begun that the card is not through with, and none is begun meanwhile.
#[test]
fn nothing_is_recorded_or_runs_while_something_goes() {
    let Some(b) = Bench::new() else { return };
    let still = |f: &mut dyn FnMut()| {
        let (began, mut ran) = (Instant::now(), 0);
        let how = b.s.still(&mut || {
            ran += 1;
            f();
        });
        assert_eq!(ran, usize::from(how.is_ok()));
        (how, began.elapsed())
    };
    b.put(&[7, 0]);
    assert_eq!(still(&mut || {}).0, Ok(()));
    // Not sent yet: another thread may be about to, but nobody waits for that for long.
    let list = b.copy(false, 0, 1);
    let (how, took) = still(&mut || {});
    assert!(how == Err([1, 0]) && (UNSENT..THROUGH / 2).contains(&took), "{how:?} {took:?}");
    // Sent, and behind a word that somebody writes in a while.
    let word = Box::leak(Box::new(AtomicU64::new(0)));
    let done: Arc<Word> = Arc::default();
    b.s.go(0, vec![Order::Wait { address: word.as_ptr() as u64, value: 1 }, list]);
    b.s.signal(0, &done, 1);
    let s = b.s.clone();
    let writer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        word.store(1, Relaxed);
        s.told(word.as_ptr() as u64, 1);
        // (What the thread that follows the queues does.)
        while done.now() == 0 {
            s.land();
        }
    });
    // Who wants to begin one meanwhile has to wait.
    let (s, asks, has) = (b.s.clone(), Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
    let theirs = (asks.clone(), has.clone());
    let mut other = None;
    let (how, took) = still(&mut || {
        let (s, (asks, has)) = (s.clone(), theirs.clone());
        other = Some(std::thread::spawn(move || {
            asks.store(1, Release);
            let open = s.open(false).unwrap();
            has.store(1, Release);
            open
        }));
        while theirs.0.load(Acquire) == 0 {
            std::thread::yield_now();
        }
        std::thread::sleep(Duration::from_millis(20));
        assert_eq!(theirs.1.load(Acquire), 0, "a list was begun");
    });
    assert!(how == Ok(()) && took >= Duration::from_millis(40), "it was not through: {how:?} {took:?}");
    writer.join().unwrap();
    assert_eq!(b.has(2), [7, 7]);
    let open = other.expect("it ran").join().unwrap();
    assert_eq!((asks.load(Acquire), has.load(Acquire)), (1, 1));
    // That one counts from now on, until it is clear that it will not run.
    assert_eq!(still(&mut || {}).0, Err([1, 0]));
    b.s.waste(open);
    assert_eq!(still(&mut || {}).0, Ok(()));
    b.quiet();
}

/// Something a list may have in it goes when the card is through with all that were begun before that was taken away.
#[test]
fn it_is_known_when_all_lists_of_a_time_are_through() {
    let Some(b) = Bench::new() else { return };
    b.put(&[7, 0]);
    let early = Instant::now();
    let list = b.copy(false, 0, 1);
    let then = Instant::now();
    assert!(b.s.through(early) && !b.s.through(then));
    let done: Arc<Word> = Arc::default();
    b.s.go(0, vec![list]);
    b.s.signal(0, &done, 1);
    while done.now() == 0 {
        b.s.land();
    }
    assert!(b.s.through(then) && b.has(2) == [7, 7]);
    // Another in the same memory is another.
    let open = b.s.open(false).unwrap();
    assert!(open.number == 0 && b.s.through(then) && !b.s.through(Instant::now()));
    b.s.waste(open);
    assert!(b.s.through(Instant::now()));
    b.quiet();
}

/// With the thread that follows them.
#[test]
fn a_thread_follows_the_queues() {
    let Some(b) = Bench::new() else { return };
    let s = b.s.clone();
    // (It goes on until the test's process ends.)
    std::thread::spawn(move || s.work());
    let word = Box::leak(Box::new(AtomicU64::new(0)));
    let done: Arc<Word> = Arc::default();
    b.put(&[8, 0]);
    let began = Instant::now();
    for n in 1..=200u64 {
        b.s.go(1, vec![b.copy(true, 0, 1), Order::Write { address: word.as_ptr() as u64, value: n }]);
        b.s.signal(1, &done, n);
        while done.now() < n {
            assert!(began.elapsed() < Duration::from_secs(10), "batch {n}");
            std::hint::spin_loop();
        }
        assert_eq!(word.load(Relaxed), n, "a batch is through before a word it wrote is in memory");
    }
    println!("{:.0} us for a batch there and back", began.elapsed().as_micros() as f64 / 200.0);
    b.quiet();
}

/// A list that copies rows straight to a place, for want of a room, waits for older ones that are still on their way there: they would come last.
#[test]
fn newer_rows_are_not_overtaken_by_older_ones() {
    use crate::render::back::{Rooms, Row};
    let Some(b) = Bench::new() else { return };
    b.put(&[7, 0, 0, 0]);
    let room = Rooms::default().take(&b.gpu.device, 100, false).expect("a room");
    b.gpu.write_buffer(&room.buffer, 0, &[9u32, 8].map(u32::to_le_bytes).concat());
    let gate = b.gate();
    // SAFETY: it lives until then.
    unsafe { b.s.back.hold(&gate) };
    let with = |order, row| {
        let Order::Run(mut open) = order else { unreachable!() };
        open.back.push(row);
        Order::Run(open)
    };
    let to = |room, place: u64| Row { room, from: 4, to: b.places.clone(), at: 4 * place, bytes: 4 };
    let done = Arc::new(Word::default());
    b.s.go(0, vec![with(b.copy(false, 0, 1), to(Some(room), 2))]);
    b.s.signal(0, &done, 1);
    // One for another place needs no wait, one for this place does.
    b.s.go(0, vec![with(b.copy(false, 0, 3), to(None, 3))]);
    b.s.signal(0, &done, 2);
    b.s.go(0, vec![with(b.copy(false, 0, 2), to(None, 2))]);
    b.s.signal(0, &done, 3);
    // SAFETY: a plain query.
    let through = || unsafe { b.s.cards[0].done.GetCompletedValue() };
    b.until("the graphics queue goes on", || through() >= 2);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(through(), 2, "the last list waits");
    // SAFETY: as above.
    unsafe { gate.Signal(1) }.unwrap();
    b.until("everything", || done.now() == 3);
    assert_eq!(b.has(4), [7; 4]);
    b.quiet();
}

/// A list of a compute queue does not wait for rows of the graphics queue, which may itself wait for what the compute queue says behind that list.
#[test]
fn rows_do_not_hold_up_what_they_wait_for() {
    use crate::render::back::{Rooms, Row};
    let Some(b) = Bench::new() else { return };
    b.put(&[7, 0, 0, 0]);
    let room = Rooms::default().take(&b.gpu.device, 100, false).expect("a room");
    b.gpu.write_buffer(&room.buffer, 0, &[9u32, 8].map(u32::to_le_bytes).concat());
    let with = |order, room| {
        let Order::Run(mut open) = order else { unreachable!() };
        open.back.push(Row { room, from: 4, to: b.places.clone(), at: 8, bytes: 4 });
        Order::Run(open)
    };
    let said = AtomicU64::new(0);
    let address = said.as_ptr() as u64;
    let done = [0; 2].map(|_| Arc::new(Word::default()));
    b.s.go(0, vec![Order::Wait { address, value: 1 }, with(b.copy(false, 0, 1), Some(room))]);
    b.s.signal(0, &done[0], 1);
    b.s.go(1, vec![with(b.copy(true, 0, 3), None), Order::Write { address, value: 1 }]);
    b.s.signal(1, &done[1], 1);
    b.until("both queues", || done.iter().all(|d| d.now() == 1));
    assert_eq!(b.has(4), [7, 7, 8, 7]);
    b.quiet();
}

//! Where each host submission would go if the title's compute queues had a
//! host queue of their own, and what it would have to wait for there
//! (`DARNER_ASYNC_QUEUE=plan`). Only a plan: everything still runs on the one
//! direct queue, as before; the frame line says how the plan came out.
//!
//! Why a plan and not the queue: a list runs only on a queue of its own type
//! (D3D12 refuses a compute list on a direct queue and a direct list on a
//! compute queue), and the type is chosen when the list is made, before
//! anything is recorded into it. Every host list is a direct list now, and
//! what the layer records into the title's compute lists is not all
//! something a compute list may hold: a texture a shader reads is put in both
//! read states (0x40 | 0x80, `crate::draw`), and the pixel one is a drawing
//! state; a depth texture with a colour twin is copied through a drawn pass.
//! A submission cannot be sent to the direct queue instead once its lists
//! are compute lists, so whatever a compute list cannot hold has to be known,
//! or cut out into a direct part, while it is recorded. This module is the
//! half that can be had without that: the order between two queues, and the
//! counts of what would stand in the way, so that a run shows whether the
//! rest is worth doing.
//!
//! What the plan keeps between the queues ([`Plan::place`]), each as a wait of
//! one queue for a value the other signals behind a submission (a wait for a
//! value the queue waits behind already is left out, and so is one for a
//! submission that has finished):
//!
//! - copies in the card's memory: the sends of title bytes and the compares
//!   behind the lists are numbered in the order they are sent (`relay`'s
//!   merge leaves out bytes sent after a compare's number, and each compare
//!   flags what changed since the one before it); so a submission with them
//!   waits for the last one of the other queue that had them;
//! - steps done on the card behind the flights (`card_steps`): they read what
//!   every submission sent before wrote, so they wait for the other queue's
//!   last submission;
//! - textures: their states are moved for a whole texture, in the order of
//!   the submissions, and only one queue may write a resource at a time; a
//!   submission that names a texture the other queue's last one named waits
//!   for that one;
//! - a wait for a memory value passed because a flight in the air will write
//!   it (`late_met_known`): behind that flight, if it is on the other queue;
//! - tile mappings made while a submission is prepared (they go to its
//!   queue): behind the other queue's last submission;
//! - a texture the title's compute queue names that is in a drawing state
//!   now: its state is moved by a list on the direct queue first, and the
//!   compute queue waits for that;
//! - submissions of ours (the present's copy): behind everything.
//!
//! What it does not keep: the title's own waits for fences and for memory
//! values that are in memory already need nothing, because what they wait
//! for has landed before the waiting part is sent at all (`crate::queue`'s
//! line). Two queues writing different bytes of one buffer (the title's heap
//! is one host copy) at the same time is outside D3D12's rules ("only one
//! queue can write to a resource at a time"), as it is on the console's
//! side; the plan does not order that.
//!
//! `DARNER_ASYNC_QUEUE=1` is the queue itself. A title compute list
//! is recorded as a direct list until it has been seen not to draw
//! (`crate::list::thin`), then as a host compute list, and a submission's
//! runs of lists of one type go to that type's queue ([`send`]). How far the
//! two queues then run beside each other is [`overlap`]'s: by the
//! submissions' needs ([`Needs`], placed as the plan places them, and
//! resolved against what was really sent, [`target`]), with the submission
//! fence moved by a third queue so that neither working queue waits for the
//! other at a submission's end ([`Second::finish`]). A title's own waits
//! need nothing across the queues here either: a submission held for a
//! title fence is sent once the card has reached it.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

/// The list type of a title queue whose work would go to the compute queue.
pub(crate) const COMPUTE: u32 = 2;

/// A host queue.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Engine {
    Direct = 0,
    Compute = 1,
}

/// What a submission of the title's compute queue holds that a compute list
/// cannot hold, as the layer records it now (bits of [`Ask::holds`]).
/// A texture read in both read states (0x40 | 0x80): on a compute list it
/// would be the first alone. Counted; the plan takes it as done.
pub(crate) const READ: u8 = 1;
/// A list begins or ends with a texture in a drawing state (render target,
/// depth, resolve, index, the pixel shader's read, ...) other than that read.
/// The submission stays on the direct queue.
pub(crate) const STATE: u8 = 2;
/// A depth texture with a colour twin: copied through a drawn pass. The
/// submission stays on the direct queue.
pub(crate) const TWINS: u8 = 4;
/// A texture it names is in a drawing state now: the move out of it is
/// made on the direct queue first ([`Why::Handoff`]).
pub(crate) const NOW: u8 = 8;

/// The resource state bits a compute list may name: vertex and constant
/// buffer, unordered access, non-pixel shader resource, indirect argument,
/// copy destination and source, acceleration structure.
pub(crate) const COMPUTE_STATES: u32 = 0x1 | 0x8 | 0x40 | 0x200 | 0x400 | 0x800 | 0x40_0000;
/// The pixel shader's read state.
const PIXEL_READ: u32 = 0x80;

/// What [`READ`] and [`STATE`] say of a texture a list begins with `first`
/// and ends with `last`.
pub(crate) fn holds_of(first: u32, last: u32) -> u8 {
    let drawing = (first | last) & !COMPUTE_STATES;
    if drawing == 0 {
        0
    } else if drawing == PIXEL_READ {
        READ
    } else {
        STATE
    }
}

/// Why a submission waits for the other queue.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Why {
    Card = 0,
    Steps,
    Texture,
    Value,
    Tiles,
    Handoff,
    Ours,
}
const WHYS: usize = 7;

/// What is known of a submission when it is sent.
pub(crate) struct Ask<'a> {
    /// Its number among the submissions started.
    pub(crate) number: u64,
    /// The list type of the title queue it was given to (`None`: ours).
    pub(crate) title: Option<u32>,
    /// [`READ`], [`STATE`], [`TWINS`], [`NOW`].
    pub(crate) holds: u8,
    /// It has sends to copies in the card's memory or a compare behind it.
    pub(crate) card: bool,
    /// Steps of it are done on the card behind the flights.
    pub(crate) steps: bool,
    /// Tiles were mapped while it was prepared.
    pub(crate) tiles: bool,
    /// The host textures its lists name.
    pub(crate) textures: &'a [usize],
    /// The number of the submission whose bottom-of-pipe write met a wait
    /// it passed (0: none).
    pub(crate) after: u64,
}

/// Where a submission would go: the queue, the value signalled behind it
/// there, and the wait put before it, if one is needed (the other queue's
/// value, and why).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Placed {
    pub(crate) engine: Engine,
    pub(crate) value: u64,
    pub(crate) wait: Option<(u64, Why)>,
}

/// A submission as the plan remembers it: number, queue, value.
type Sent = (u64, Engine, u64);

/// How many submissions are remembered for the waits for memory values
/// (a frame has about thirty).
const REMEMBERED: usize = 4096;

/// The two queues' order ([`Plan::place`]).
#[derive(Default)]
pub(crate) struct Plan {
    /// The value signalled behind the last submission on each queue.
    sent: [u64; 2],
    /// The other queue's value each queue waits behind already.
    waited: [u64; 2],
    /// Each queue's last submission, and its last with copies in the
    /// card's memory.
    last: [Option<Sent>; 2],
    card: [Option<Sent>; 2],
    /// The last submission that named each texture.
    textures: HashMap<usize, Sent>,
    /// The submissions lately, in order.
    recent: VecDeque<Sent>,
}

impl Plan {
    /// Places the submission `ask` sent now; `finished`: the submissions up to
    /// this number have finished (nothing waits for them).
    pub(crate) fn place(&mut self, ask: &Ask, finished: u64) -> Placed {
        let engine = match ask.title {
            Some(COMPUTE) if ask.holds & (STATE | TWINS) == 0 => Engine::Compute,
            _ => Engine::Direct,
        };
        let (q, o) = (engine as usize, 1 - engine as usize);
        // What it has to come behind, on the other queue: the highest value.
        let mut need: Option<(u64, Why)> = None;
        let mut behind = |dep: Option<Sent>, why: Why| {
            if let Some((number, on, value)) = dep
                && on != engine
                && number > finished
                && need.is_none_or(|(v, _)| value > v)
            {
                need = Some((value, why));
            }
        };
        if ask.title.is_none() {
            behind(self.last[o], Why::Ours);
        }
        if ask.steps {
            behind(self.last[o], Why::Steps);
        }
        if ask.tiles {
            behind(self.last[o], Why::Tiles);
        }
        if ask.card {
            behind(self.card[o], Why::Card);
        }
        for t in ask.textures {
            behind(self.textures.get(t).copied(), Why::Texture);
        }
        if ask.after > finished {
            let at = self.recent.partition_point(|s| s.0 < ask.after);
            behind(self.recent.get(at).copied().filter(|s| s.0 == ask.after), Why::Value);
        }
        if engine == Engine::Compute && ask.holds & NOW != 0 {
            // A list of the direct queue's, after everything sent there,
            // with a signal of its own.
            self.sent[Engine::Direct as usize] += 1;
            let handoff = (u64::MAX, Engine::Direct, self.sent[Engine::Direct as usize]);
            self.last[Engine::Direct as usize] = Some(handoff);
            behind(Some(handoff), Why::Handoff);
        }
        let wait = need.filter(|&(value, _)| value > self.waited[q]);
        if let Some((value, _)) = wait {
            self.waited[q] = value;
        }
        self.sent[q] += 1;
        let sent = (ask.number, engine, self.sent[q]);
        self.last[q] = Some(sent);
        if ask.card {
            self.card[q] = Some(sent);
        }
        for &t in ask.textures {
            self.textures.insert(t, sent);
        }
        if self.textures.len() > 4 * REMEMBERED {
            self.textures.retain(|_, s| s.0 > finished);
        }
        self.recent.push_back(sent);
        if self.recent.len() > REMEMBERED {
            self.recent.pop_front();
        }
        Placed {
            engine,
            value: self.sent[q],
            wait,
        }
    }
}

/// Whether submissions are planned for two queues
/// (`DARNER_ASYNC_QUEUE=plan`; off by default).
///
/// The gameplay frame is about 45 ms, and the card is busy for most of it
/// running about 11,000 small commands at 130-140 W of its 220: it waits on
/// itself more than it works. A frame timeline (tl.190) had the submission
/// the title waited for stand 7.2 ms sent and not begun, behind other work
/// on the one queue. The title runs part of its work on compute queues of
/// its own, beside its drawing, and on the console that work overlaps.
/// Whether giving it a host queue of its own is worth the work it takes is
/// what this plan is for: how many submissions would go there, how many
/// would stay for what they hold, and how many waits between the queues
/// it would take. `DARNER_ASYNC_QUEUE=1` is the queue itself ([`real`]),
/// planned as well.
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| match std::env::var("DARNER_ASYNC_QUEUE").as_deref() {
        Ok("plan") => {
            tracing::info!("submissions are planned for a compute queue beside the direct queue (DARNER_ASYNC_QUEUE=plan); everything runs as before");
            true
        }
        Ok("1") => {
            tracing::info!("DARNER_ASYNC_QUEUE=1: the title's compute work is recorded into compute lists and runs on a host compute queue");
            true
        }
        _ => false,
    })
}

/// `DARNER_ASYNC_QUEUE=1`: the title's compute lists are host
/// compute lists, sent to a host compute queue.
pub(crate) fn real() -> bool {
    static REAL: OnceLock<bool> = OnceLock::new();
    *REAL.get_or_init(|| std::env::var("DARNER_ASYNC_QUEUE").as_deref() == Ok("1"))
}

/// The title queue whose submission a thread sends ([`for_title`]).
#[derive(Clone)]
pub(crate) struct Title {
    /// Its list type.
    kind: u32,
    /// Its address (0: not known): two submissions of one title queue run
    /// in its order, whichever host queue each goes to.
    queue: usize,
    /// The waits for memory values it passed because a flight in the air
    /// writes them: the place in the submission's order each stands before
    /// (the part that begins there), and the flight's number.
    after: Vec<(usize, u64)>,
}

thread_local! {
    /// The title queue whose submission this thread sends now ([`for_title`]).
    static TITLE: std::cell::RefCell<Option<Title>> = const { std::cell::RefCell::new(None) };
}

/// Runs `send`, which sends a submission of title queue `queue` (its
/// address, 0 if not known) whose lists are of type `kind`; `after` as in
/// [`Title::after`].
pub(crate) fn for_title<R>(kind: Option<u32>, queue: usize, after: Vec<(usize, u64)>, send: impl FnOnce() -> R) -> R {
    let was = TITLE.replace(kind.map(|kind| Title { kind, queue, after }));
    let sent = send();
    TITLE.set(was);
    sent
}

/// Runs `first` and `second`, the halves of a submission cut before place
/// `cut` of its order, each with the passed waits that stand in it (those
/// of the second counted from its own start).
pub(crate) fn split_title(cut: usize, first: impl FnOnce(), second: impl FnOnce()) {
    let Some(title) = TITLE.with_borrow(|t| t.clone()) else {
        first();
        second();
        return;
    };
    let (ahead, behind): (Vec<(usize, u64)>, Vec<(usize, u64)>) = title.after.iter().partition(|(at, _)| *at < cut);
    let behind = behind.into_iter().map(|(at, flight)| (at - cut, flight)).collect();
    for_title(Some(title.kind), title.queue, ahead, first);
    for_title(Some(title.kind), title.queue, behind, second);
}

/// The list type of the title queue whose submission this thread sends.
#[cfg(feature = "diagnostics")]
pub(crate) fn title_kind() -> Option<u32> {
    TITLE.with_borrow(|t| t.as_ref().map(|t| t.kind))
}

/// Waits for memory values passed because a flight will write them, by the
/// title queue that passed them (its address): where each stands, and the
/// flight's number ([`Title::after`]).
type Passed = Vec<(usize, u64)>;
static AFTER: Mutex<Vec<(usize, Passed)>> = Mutex::new(Vec::new());

/// Queue `queue` passed `wait`, which stands before place `at` of the
/// order of its next submission (0: before all of it): if a flight in the
/// air meets it, that part comes behind the flight.
pub(crate) fn value_passed(queue: usize, wait: &crate::list::ValueWait, at: usize) {
    if !on() {
        return;
    }
    let Some(by) = super::late_met_by(wait) else {
        return;
    };
    let mut after = AFTER.lock().unwrap_or_else(|e| e.into_inner());
    match after.iter_mut().find(|a| a.0 == queue) {
        Some(a) => a.1.push((at, by)),
        None => after.push((queue, vec![(at, by)])),
    }
}

/// What queue `queue`'s next submission comes behind ([`value_passed`]),
/// taken.
pub(crate) fn take_after(queue: usize) -> Vec<(usize, u64)> {
    if !on() {
        return Vec::new();
    }
    let mut after = AFTER.lock().unwrap_or_else(|e| e.into_inner());
    match after.iter().position(|a| a.0 == queue) {
        Some(i) => after.swap_remove(i).1,
        None => Vec::new(),
    }
}

/// Tile mappings put on the direct queue so far ([`Ask::tiles`]).
static TILES: AtomicU64 = AtomicU64::new(0);

/// Tiles were mapped on the direct queue.
pub(crate) fn tiles_mapped() {
    TILES.fetch_add(1, Relaxed);
}

/// The resource state bits of reads alone: vertex and constant buffer, both
/// shader resource states, indirect argument, copy source.
pub(crate) const READS: u32 = 0x1 | 0x40 | 0x80 | 0x200 | 0x800;

/// Whether a list holds a texture in one read state from its first use to
/// its end (`first`, `last`; `moved`: the list moves it in between).
pub(crate) fn held_for_reading(first: u32, last: u32, moved: bool) -> bool {
    !moved && first == last && first != 0 && first & !READS == 0
}

/// `DARNER_ASYNC_READS=1` (with `DARNER_ASYNC_QUEUE=1`): whether a
/// list's prelude leaves a texture in its `real` state instead of moving it
/// to the list's `first`: a compute list that only reads it, in a read state
/// `real` holds already (a texture a shader reads is in both read states,
/// 0x40 | 0x80, and a compute list names the first alone, `HostList::for_kind`).
/// The move was made on the direct queue before the compute list could run
/// ([`NOW`]), and the move back on the direct queue at the texture's next
/// draw: the two of them ordered the queues for a read on both.
pub(crate) fn left_as_is(compute: bool, first: u32, last: u32, moved: bool, real: u32) -> bool {
    reads() && compute && held_for_reading(first, last, moved) && real != first && real & first == first && real & !READS == 0
}

/// `DARNER_ASYNC_READS=1`: textures a compute list only reads are
/// left in the read state they are in ([`left_as_is`]), and a texture two
/// submissions only read, neither moving it, does not order them.
pub(crate) fn reads() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| real() && std::env::var("DARNER_ASYNC_READS").as_deref() == Ok("1"))
}

/// `DARNER_ASYNC_PRELUDE=1`: a compute list's prelude of state moves
/// between states a compute list may name is a compute list, run on the
/// compute queue; without it every prelude is a direct list, so a compute
/// list with one began behind everything sent to the direct queue.
pub(crate) fn compute_preludes() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| real() && std::env::var("DARNER_ASYNC_PRELUDE").as_deref() == Ok("1"))
}

/// Whether a compute list may hold `barrier`: a transition between states a
/// compute list may name (or the common state), or any other kind.
#[cfg(windows)]
pub(crate) fn compute_barrier(barrier: &windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER) -> bool {
    use windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_BARRIER_TYPE_TRANSITION;
    if barrier.Type != D3D12_RESOURCE_BARRIER_TYPE_TRANSITION {
        return true;
    }
    // SAFETY: the type says which member is set.
    let t = unsafe { &barrier.Anonymous.Transition };
    (t.StateBefore.0 as u32 | t.StateAfter.0 as u32) & !COMPUTE_STATES == 0
}

/// Since the last line: textures a compute list's prelude left as they were
/// ([`left_as_is`]); preludes of compute lists recorded as compute lists, and
/// as direct lists.
static PRELUDE_STATS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];

/// A compute list's prelude left `n` textures as they were.
pub(crate) fn reads_kept(n: u64) {
    if n > 0 {
        PRELUDE_STATS[0].fetch_add(n, Relaxed);
    }
}

/// A compute list's prelude was planned, as a compute list or not.
pub(crate) fn prelude_planned(compute: bool) {
    PRELUDE_STATS[if compute { 1 } else { 2 }].fetch_add(1, Relaxed);
}

/// A texture a submission names: its key, whether a list of it writes it or
/// moves its state (anything but [`held_for_reading`] in the state it is in),
/// and the first place in the submission's order whose list names it.
type Named = (usize, bool, usize);

/// What [`Host::submit`](super::Host) finds out about a submission before
/// its lists' preludes move the textures' states.
pub(crate) struct Probe {
    title: Option<Title>,
    holds: u8,
    /// Sorted by key, each once.
    textures: Vec<Named>,
    tiles: u64,
}

/// Looks at the lists of a submission about to be prepared (`runs`, in the
/// submission's order).
pub(crate) fn probe(runs: &[&super::HostList]) -> Probe {
    let mut holds = 0;
    let mut textures: Vec<Named> = Vec::new();
    let reads = reads();
    for (at, list) in runs.iter().enumerate() {
        let states = list.states.lock().unwrap_or_else(|e| e.into_inner());
        let moved = list.moved.lock().unwrap_or_else(|e| e.into_inner());
        for (key, (first, last, copy)) in states.iter() {
            let real = copy.state.load(Relaxed);
            let moves = moved.contains(key);
            let kept = left_as_is(list.compute, *first, *last, moves, real);
            let read = reads && held_for_reading(*first, *last, moves) && (real == *first || kept);
            textures.push((*key, !read, at));
            holds |= holds_of(*first, *last);
            if real & !COMPUTE_STATES != 0 && !kept {
                holds |= NOW;
            }
        }
        drop(moved);
        drop(states);
        if !list.twins.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
            holds |= TWINS;
        }
    }
    textures.sort_unstable();
    textures.dedup_by(|later, kept| {
        if later.0 != kept.0 {
            return false;
        }
        kept.1 |= later.1;
        kept.2 = kept.2.min(later.2);
        true
    });
    Probe {
        title: TITLE.with_borrow(|t| t.clone()),
        holds,
        textures,
        tiles: TILES.load(Relaxed),
    }
}

static PLAN: Mutex<Option<Plan>> = Mutex::new(None);

/// Since the last frame line: submissions by the title queue's type (direct,
/// compute, copy, ours or not known); lists of the compute queues'; of
/// those submissions, the ones with [`READ`], [`STATE`], [`TWINS`], [`NOW`],
/// the ones placed on the compute queue, and those of them without a wait;
/// waits by [`Why`]; waits of the compute queue for the direct one.
static STATS: [AtomicU64; 12 + WHYS] = [const { AtomicU64::new(0) }; 12 + WHYS];
const LISTS: usize = 4;
const HELD: usize = 5;
const PLACED: usize = 9;
const FREE: usize = 10;
const COMPUTE_WAITS: usize = 11;
const WAITS: usize = 12;

/// Places a submission ([`Plan::place`]): `number` as in [`Ask::number`],
/// `card` and `steps` as there, `lists` its host lists, `finished` as there.
pub(crate) fn place(probe: Probe, number: u64, card: bool, steps: bool, lists: usize, finished: u64) {
    let title = probe.title.as_ref().map(|t| t.kind);
    let keys: Vec<usize> = probe.textures.iter().map(|t| t.0).collect();
    let tiles = TILES.load(Relaxed) != probe.tiles;
    let ask = Ask {
        number,
        title,
        holds: probe.holds,
        card,
        steps,
        tiles,
        textures: &keys,
        after: probe.title.as_ref().and_then(|t| t.after.iter().map(|a| a.1).max()).unwrap_or(0),
    };
    if real() && overlap() > 0 {
        needs_placed(&probe, number, card, steps || tiles, finished);
    }
    let placed = {
        let mut plan = PLAN.lock().unwrap_or_else(|e| e.into_inner());
        plan.get_or_insert_with(Plan::default).place(&ask, finished)
    };
    let by = match title {
        Some(0) => 0,
        Some(COMPUTE) => 1,
        Some(3) => 2,
        _ => 3,
    };
    STATS[by].fetch_add(1, Relaxed);
    if title == Some(COMPUTE) {
        STATS[LISTS].fetch_add(lists as u64, Relaxed);
        for (i, bit) in [READ, STATE, TWINS, NOW].into_iter().enumerate() {
            if ask.holds & bit != 0 {
                STATS[HELD + i].fetch_add(1, Relaxed);
            }
        }
    }
    if placed.engine == Engine::Compute {
        STATS[PLACED].fetch_add(1, Relaxed);
        if placed.wait.is_none() {
            STATS[FREE].fetch_add(1, Relaxed);
        }
    }
    if let Some((_, why)) = placed.wait {
        STATS[WAITS + why as usize].fetch_add(1, Relaxed);
        if placed.engine == Engine::Compute {
            STATS[COMPUTE_WAITS].fetch_add(1, Relaxed);
        }
    }
}

/// For the frame-rate line.
pub(crate) fn line(frames: f64) {
    if !on() {
        return;
    }
    let s: Vec<f64> = STATS.iter().map(|s| s.swap(0, Relaxed) as f64 / frames).collect();
    let waits: f64 = s[WAITS..].iter().sum();
    tracing::info!(
        "two host queues, planned per frame (DARNER_ASYNC_QUEUE; everything runs on the direct queue): submissions of the \
         title's direct queue {:.1}, of its compute queues {:.1} ({:.1} lists), of its copy queues {:.1}, ours or not known {:.1}; \
         of the compute queues' submissions, {:.1} read a texture in both read states (a compute list would name the first \
         alone), {:.1} begin or end a texture in a drawing state and {:.1} copy depth twins (both stay on the direct queue), \
         {:.1} name a texture in a drawing state now (moved on the direct queue first); {:.1} would go to a compute queue, \
         {:.1} of them without a wait; waits between the queues {waits:.1}, {:.1} of them by the compute queue: for copies in \
         the card's memory {:.1}, steps on the card {:.1}, textures {:.1}, memory values a flight of the other queue writes \
         {:.1}, tile mappings {:.1}, a texture's state moved first {:.1}, ours {:.1}",
        s[0],
        s[1],
        s[LISTS],
        s[2],
        s[3],
        s[HELD],
        s[HELD + 1],
        s[HELD + 2],
        s[HELD + 3],
        s[PLACED],
        s[FREE],
        s[COMPUTE_WAITS],
        s[WAITS + Why::Card as usize],
        s[WAITS + Why::Steps as usize],
        s[WAITS + Why::Texture as usize],
        s[WAITS + Why::Value as usize],
        s[WAITS + Why::Tiles as usize],
        s[WAITS + Why::Handoff as usize],
        s[WAITS + Why::Ours as usize],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(number: u64, title: Option<u32>) -> Ask<'static> {
        Ask {
            number,
            title,
            holds: 0,
            card: false,
            steps: false,
            tiles: false,
            textures: &[],
            after: 0,
        }
    }

    const DIRECT: Option<u32> = Some(0);
    const COMPUTE_QUEUE: Option<u32> = Some(COMPUTE);

    /// The title's direct and copy queues stay on the direct queue, its
    /// compute queues go to the compute queue; each queue counts its own
    /// values, and nothing waits where nothing is shared.
    #[test]
    fn queues_are_kept_apart_and_count_their_own_values() {
        let mut plan = Plan::default();
        let a = plan.place(&ask(1, DIRECT), 0);
        let b = plan.place(&ask(2, COMPUTE_QUEUE), 0);
        let c = plan.place(&ask(3, Some(3)), 0);
        let d = plan.place(&ask(4, COMPUTE_QUEUE), 0);
        assert_eq!((a.engine, a.value, a.wait), (Engine::Direct, 1, None));
        assert_eq!((b.engine, b.value, b.wait), (Engine::Compute, 1, None));
        assert_eq!((c.engine, c.value), (Engine::Direct, 2));
        assert_eq!((d.engine, d.value, d.wait), (Engine::Compute, 2, None));
    }

    /// A texture named on both queues: the second comes behind the first,
    /// on the other queue; on the same queue the order is the queue's.
    #[test]
    fn a_texture_shared_between_the_queues_is_waited_for() {
        let mut plan = Plan::default();
        let t = [0x1000usize];
        plan.place(&Ask { textures: &t, ..ask(1, DIRECT) }, 0);
        plan.place(&Ask { textures: &t, ..ask(2, DIRECT) }, 0);
        let c = plan.place(&Ask { textures: &t, ..ask(3, COMPUTE_QUEUE) }, 0);
        assert_eq!(c.wait, Some((2, Why::Texture)));
        let d = plan.place(&Ask { textures: &t, ..ask(4, DIRECT) }, 0);
        assert_eq!((d.engine, d.wait), (Engine::Direct, Some((1, Why::Texture))));
        let e = plan.place(&Ask { textures: &t, ..ask(5, DIRECT) }, 0);
        assert_eq!(e.wait, None, "named last on the same queue");
    }

    /// A wait for a value the queue waits behind already is left out, and so
    /// is one for a submission that has finished.
    #[test]
    fn waits_are_only_put_where_they_are_new() {
        let mut plan = Plan::default();
        let (t, u) = ([1usize], [2usize]);
        plan.place(&Ask { textures: &t, ..ask(1, DIRECT) }, 0);
        plan.place(&Ask { textures: &u, ..ask(2, DIRECT) }, 0);
        let c = plan.place(&Ask { textures: &u, ..ask(3, COMPUTE_QUEUE) }, 0);
        assert_eq!(c.wait, Some((2, Why::Texture)));
        // Texture 1 was last named by the direct queue's 1: behind it already.
        let d = plan.place(&Ask { textures: &t, ..ask(4, COMPUTE_QUEUE) }, 0);
        assert_eq!(d.wait, None);
        plan.place(&Ask { textures: &t, ..ask(5, DIRECT) }, 0);
        // Submission 5 has finished: nothing to wait for.
        let f = plan.place(&Ask { textures: &t, ..ask(6, COMPUTE_QUEUE) }, 5);
        assert_eq!(f.wait, None);
    }

    /// Copies in the card's memory chain the queues: a submission with them
    /// comes behind the other queue's last one with them, not behind the rest.
    #[test]
    fn copies_in_the_cards_memory_are_sent_in_one_order() {
        let mut plan = Plan::default();
        plan.place(&Ask { card: true, ..ask(1, DIRECT) }, 0);
        plan.place(&ask(2, DIRECT), 0);
        let c = plan.place(&Ask { card: true, ..ask(3, COMPUTE_QUEUE) }, 0);
        assert_eq!(c.wait, Some((1, Why::Card)));
        let d = plan.place(&ask(4, COMPUTE_QUEUE), 0);
        assert_eq!(d.wait, None);
        let e = plan.place(&Ask { card: true, ..ask(5, DIRECT) }, 0);
        assert_eq!(e.wait, Some((1, Why::Card)), "behind the compute queue's first, its only one with copies");
    }

    /// Steps on the card, tile mappings and submissions of ours come behind
    /// everything the other queue was given.
    #[test]
    fn steps_tiles_and_ours_wait_for_everything_before() {
        let mut plan = Plan::default();
        plan.place(&ask(1, COMPUTE_QUEUE), 0);
        plan.place(&ask(2, COMPUTE_QUEUE), 0);
        let s = plan.place(&Ask { steps: true, ..ask(3, DIRECT) }, 0);
        assert_eq!(s.wait, Some((2, Why::Steps)));
        plan.place(&ask(4, COMPUTE_QUEUE), 0);
        let o = plan.place(&ask(5, None), 0);
        assert_eq!((o.engine, o.wait), (Engine::Direct, Some((3, Why::Ours))));
        plan.place(&ask(6, DIRECT), 0);
        let t = plan.place(&Ask { tiles: true, ..ask(7, COMPUTE_QUEUE) }, 0);
        assert_eq!(t.wait, Some((3, Why::Tiles)));
    }

    /// A wait for a memory value passed because a flight will write it: behind
    /// that flight if it is on the other queue, nothing if it is on the same
    /// one or has finished.
    #[test]
    fn a_value_a_flight_writes_is_waited_for_on_the_other_queue() {
        let mut plan = Plan::default();
        plan.place(&ask(1, DIRECT), 0);
        plan.place(&ask(2, COMPUTE_QUEUE), 0);
        plan.place(&ask(3, DIRECT), 0);
        let a = plan.place(&Ask { after: 1, ..ask(4, COMPUTE_QUEUE) }, 0);
        assert_eq!(a.wait, Some((1, Why::Value)));
        let b = plan.place(&Ask { after: 2, ..ask(5, COMPUTE_QUEUE) }, 0);
        assert_eq!(b.wait, None, "the same queue");
        let c = plan.place(&Ask { after: 4, ..ask(6, DIRECT) }, 4);
        assert_eq!(c.wait, None, "finished");
        let d = plan.place(&Ask { after: 5, ..ask(7, DIRECT) }, 4);
        assert_eq!(d.wait, Some((3, Why::Value)));
    }

    /// A compute submission whose lists hold what a compute list cannot stays
    /// on the direct queue; one that names a texture in a drawing state has
    /// that state moved on the direct queue first, behind everything there.
    #[test]
    fn what_a_compute_list_cannot_hold_keeps_it_on_the_direct_queue() {
        let mut plan = Plan::default();
        plan.place(&ask(1, DIRECT), 0);
        for holds in [STATE, TWINS, STATE | READ] {
            let p = plan.place(&Ask { holds, ..ask(2, COMPUTE_QUEUE) }, 0);
            assert_eq!(p.engine, Engine::Direct);
        }
        let r = plan.place(&Ask { holds: READ, ..ask(3, COMPUTE_QUEUE) }, 0);
        assert_eq!((r.engine, r.wait), (Engine::Compute, None));
        let n = plan.place(&Ask { holds: NOW, ..ask(4, COMPUTE_QUEUE) }, 0);
        // Direct: 1, then the three kept, then the handoff's own signal.
        assert_eq!((n.engine, n.wait), (Engine::Compute, Some((5, Why::Handoff))));
        let after = plan.place(&ask(5, DIRECT), 0);
        assert_eq!(after.value, 6);
    }

    /// The states a list begins and ends a texture with: the compute ones
    /// pass, the pixel shader's read alone is a read, anything else drawing.
    #[test]
    fn states_are_sorted_into_what_a_compute_list_may_name() {
        assert_eq!(holds_of(0x8, 0x40), 0);
        assert_eq!(holds_of(0x40 | 0x80, 0x8), READ);
        assert_eq!(holds_of(0x4, 0x40), STATE);
        assert_eq!(holds_of(0x20 | 0x40 | 0x80, 0x40), STATE);
        assert_eq!(holds_of(0x0, 0x800), 0);
    }
}

/// `DARNER_ASYNC_OVERLAP` (with `DARNER_ASYNC_QUEUE=1`): how far the
/// two host queues run beside each other.
///
/// - 0 (unset): not at all. A compute submission begins behind everything
///   given to the direct queue, and the direct queue waits for its end.
/// - 1: the direct queue waits for compute work only where a submission
///   needs it, and only before the part of it that does ([`Needs`]). Neither
///   queue waits for the other at the end of a submission: the submission
///   fence is moved by a third queue that does nothing else ([`finish`]).
/// - 2: as 1, and a compute submission begins behind what it needs on the
///   direct queue, not behind everything given to it ([`send`]).
///
/// The first overlap (2026-12-04, at the first level's place) gained
/// nothing, 24-25 fps both ways. Three things held the queues together beside
/// what submissions need: a compute submission began behind everything sent
/// to the direct queue; the direct queue waited before each signal of the
/// submission fence for the value before it, which the compute queue might
/// signal, so it stood at the end of every submission behind compute work;
/// and the compute queue did the same at the end of its own. At most one
/// direct submission could run beside a compute one ("went on beside it 1.0"
/// a frame).
///
/// Level 2 took those three away and gained nothing either where it was
/// measured (2026-12-05, RTX 3070 Ti, i5-12600K, Series S, the same open
/// area, one run each, both with `DARNER_PASSES_HOT=300`): 25.1 fps against
/// 24.8 without the compute queue. The card was not what held the frame
/// there: in a Nsight Systems capture with the compute queue on it stood
/// empty a quarter of the time, in 395 of 396 gaps of 1 ms or more waiting
/// for the submitting thread, not for a fence.
pub(crate) fn overlap() -> u8 {
    static LEVEL: OnceLock<u8> = OnceLock::new();
    *LEVEL.get_or_init(|| match std::env::var("DARNER_ASYNC_OVERLAP").as_deref() {
        Ok("1") => 1,
        Ok("2") => 2,
        _ => 0,
    })
}

/// Why a submission's direct lists wait for the compute queue (bits of
/// [`Needs::why`]): one of ours, steps on the card or tile mappings, copies
/// in the card's memory, a memory value a flight writes, a title fence
/// wait, a texture, the same title queue's submission before, not placed.
const NEED_WHY: [&str; 8] = ["ours", "steps or tiles", "card copies", "value", "title wait", "texture", "same title queue", "unplaced"];
const OURS: u16 = 1;
const STEPS: u16 = 2;
const CARD: u16 = 4;
const VALUE: u16 = 8;
const TITLE_WAIT: u16 = 16;
const TEXTURE: u16 = 32;
const SAME_QUEUE: u16 = 64;
const UNPLACED: u16 = 128;

/// What a placed submission has to come behind, on the other queue.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Needs {
    /// Behind everything the other queue was given: one of ours, steps on
    /// the card, tile mappings, a title fence wait.
    full: bool,
    /// Earlier submissions it needs, by number, each from a place in its
    /// order on (the part that begins there; 0: all of it).
    deps: Vec<(u64, usize)>,
    /// Why ([`NEED_WHY`]).
    why: u16,
}

/// A placed submission not known to have finished: its number, whether it
/// has copies in the card's memory, and its textures (key, writes them).
type Placed2 = (u64, bool, Vec<(usize, bool)>);

/// The submissions placed and not known to have finished, and each title
/// queue's last ([`Ledger::place`]).
#[derive(Default)]
struct Ledger {
    out: VecDeque<Placed2>,
    last_of: Vec<(usize, u64)>,
}

/// The first place of the order of a submission with `ours` (sorted by key)
/// whose texture another submission with `theirs` (sorted) names, where
/// either writes it or moves its state.
fn conflict(ours: &[Named], theirs: &[(usize, bool)]) -> Option<usize> {
    let mut first: Option<usize> = None;
    let (mut i, mut j) = (0, 0);
    while i < ours.len() && j < theirs.len() {
        match ours[i].0.cmp(&theirs[j].0) {
            std::cmp::Ordering::Less => i += 1,
            std::cmp::Ordering::Greater => j += 1,
            std::cmp::Ordering::Equal => {
                if ours[i].1 || theirs[j].1 {
                    first = Some(first.map_or(ours[i].2, |f| f.min(ours[i].2)));
                }
                i += 1;
                j += 1;
            }
        }
    }
    first
}

impl Ledger {
    /// What submission `number` (of `title`, `None` for ours) comes behind:
    /// with copies in the card's memory, every earlier one with them; for a
    /// texture, every earlier one naming it where either writes it; for a
    /// memory value a flight writes, that flight, from the part behind the
    /// wait; the title queue's submission before it; with `full` (and for
    /// ours), everything. Submissions up to `finished` have finished.
    fn place(&mut self, number: u64, title: Option<&Title>, card: bool, full: bool, textures: &[Named], finished: u64) -> Needs {
        let mut needs = Needs { full: full || title.is_none(), ..Needs::default() };
        if title.is_none() {
            needs.why |= OURS;
        } else if full {
            needs.why |= STEPS;
        }
        self.out.retain(|p| p.0 > finished);
        for (earlier, carded, theirs) in &self.out {
            if card && *carded {
                needs.deps.push((*earlier, 0));
                needs.why |= CARD;
            }
            if let Some(at) = conflict(textures, theirs) {
                needs.deps.push((*earlier, at));
                needs.why |= TEXTURE;
            }
        }
        if let Some(title) = title {
            for &(at, flight) in &title.after {
                if flight > finished {
                    needs.deps.push((flight, at));
                    needs.why |= VALUE;
                }
            }
            if title.queue != 0 {
                match self.last_of.iter_mut().find(|l| l.0 == title.queue) {
                    Some(last) => {
                        if last.1 > finished {
                            needs.deps.push((last.1, 0));
                            needs.why |= SAME_QUEUE;
                        }
                        last.1 = number;
                    }
                    None => self.last_of.push((title.queue, number)),
                }
                if self.last_of.len() > 64 {
                    self.last_of.retain(|l| l.1 > finished);
                }
            }
        }
        self.out.push_back((number, card, textures.iter().map(|t| (t.0, t.1)).collect()));
        while self.out.len() > 256 {
            self.out.pop_front();
        }
        needs
    }
}

/// What was sent, by submission number: its submission fence value and the
/// queue its last list ran on (which signals that value on its own fence,
/// [`finish`]).
#[derive(Default)]
struct Given {
    by_number: std::collections::BTreeMap<u64, (u64, Engine)>,
}

impl Given {
    fn note(&mut self, number: u64, value: u64, last: Engine) {
        self.by_number.insert(number, (value, last));
        while self.by_number.len() > 4096 {
            self.by_number.pop_first();
        }
    }
}

/// The value of the other queue's own fence that a run of lists on `engine`,
/// over places up to `last_at` of its submission's order, has to wait for
/// (0: none), by `needs` (`None`: not known, everything). `everything` is
/// the value behind all the other queue was given. A submission up to
/// `finished` needs nothing; one whose last list ran on `engine` is behind
/// already (a submission's runs are in order); one not sent, everything.
fn target(needs: Option<&Needs>, engine: Engine, last_at: usize, sent: &Given, finished: u64, everything: u64) -> u64 {
    let Some(needs) = needs.filter(|n| !n.full) else {
        return everything;
    };
    let mut most = 0;
    for &(number, at) in &needs.deps {
        if at > last_at || number <= finished {
            continue;
        }
        match sent.by_number.get(&number) {
            Some(&(_, on)) if on == engine => {}
            Some(&(value, _)) => most = most.max(value),
            None => return everything,
        }
    }
    most
}

/// The submissions placed and not sent: by number, then by submission fence
/// value ([`bind`]).
static LEDGER: Mutex<Option<Ledger>> = Mutex::new(None);
static PLACED_NEEDS: Mutex<std::collections::BTreeMap<u64, Needs>> = Mutex::new(std::collections::BTreeMap::new());
static BOUND: Mutex<std::collections::BTreeMap<u64, (u64, Needs)>> = Mutex::new(std::collections::BTreeMap::new());

/// Title queues (by list type) told to wait for a fence since their last
/// submission was placed (with the overlap).
static TITLE_WAITED: [std::sync::atomic::AtomicBool; 4] = [const { std::sync::atomic::AtomicBool::new(false) }; 4];

/// A title queue of list type `kind` was told to wait for a fence.
pub(crate) fn title_waited(kind: u32) {
    if real() && overlap() > 0 {
        TITLE_WAITED[kind.min(3) as usize].store(true, Relaxed);
    }
}

/// Work given to the host's direct queue outside the submissions since the
/// start, or one of ours placed ([`direct_used`]).
static OUTSIDE: AtomicU64 = AtomicU64::new(0);

/// Something was sent to the host's direct queue, or it was told to wait,
/// outside a submission's own lists (title bytes sent up, an upload queue's
/// copy, tile mappings, fills made beside a submission, one of ours): a
/// compute submission after it begins behind everything given to the direct
/// queue, as on the one queue (`DARNER_ASYNC_OVERLAP=2`; nothing otherwise).
pub(crate) fn direct_used() {
    if real() && overlap() >= 2 && !in_send() {
        OUTSIDE.fetch_add(1, Relaxed);
    }
}

thread_local! {
    /// This thread is in [`send`]: what it sends to the direct queue is the
    /// submission's own.
    static IN_SEND: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn in_send() -> bool {
    IN_SEND.get()
}

fn needs_placed(probe: &Probe, number: u64, card: bool, full: bool, finished: u64) {
    let title = probe.title.as_ref();
    let waited = title.is_some_and(|t| t.kind == 0) && TITLE_WAITED[0].swap(false, Relaxed);
    let mut needs = {
        let mut ledger = LEDGER.lock().unwrap_or_else(|e| e.into_inner());
        ledger.get_or_insert_with(Ledger::default).place(number, title, card, full || waited, &probe.textures, finished)
    };
    if waited {
        needs.why |= TITLE_WAIT;
    }
    if title.is_none() {
        // (Ours may name textures a compute list reads.)
        direct_used();
    }
    let mut placed = PLACED_NEEDS.lock().unwrap_or_else(|e| e.into_inner());
    placed.insert(number, needs);
    while placed.len() > 512 {
        placed.pop_first();
    }
}

/// Submission `number` signals the submission fence with `value`.
pub(crate) fn bind(number: u64, value: u64) {
    if !(real() && overlap() > 0) {
        return;
    }
    let Some(needs) = PLACED_NEEDS.lock().unwrap_or_else(|e| e.into_inner()).remove(&number) else {
        return;
    };
    let mut bound = BOUND.lock().unwrap_or_else(|e| e.into_inner());
    bound.insert(value, (number, needs));
    while bound.len() > 512 {
        bound.pop_first();
    }
}

/// Since the last line (`DARNER_ASYNC_QUEUE=1`): submissions with compute
/// lists, runs sent to the compute queue, handoffs between the queues inside
/// submissions; compute submissions that began behind everything on the
/// direct queue (the level, nothing known of them or one of the reasons of
/// [`Needs::full`], work outside the submissions), behind their own direct
/// lists, behind a direct submission they need, free; submissions whose
/// direct lists waited for the compute queue at their start, later (behind
/// a part that did not), not at all; submission fence values signalled by
/// the direct queue and by the third queue.
static SENT2: [AtomicU64; 15] = [const { AtomicU64::new(0) }; 15];
const WITH_COMPUTE: usize = 0;
const COMPUTE_RUNS: usize = 1;
const HANDOFFS: usize = 2;
const BEGAN_LEVEL: usize = 3;
const BEGAN_FULL: usize = 4;
const BEGAN_OUTSIDE: usize = 5;
const BEGAN_OWN: usize = 6;
const BEGAN_DEP: usize = 7;
const BEGAN_FREE: usize = 8;
const DIRECT_START: usize = 9;
const DIRECT_LATER: usize = 10;
const DIRECT_FREE: usize = 11;
const SIGNAL_DIRECT: usize = 12;
const SIGNAL_JOINED: usize = 13;
/// Waits put on the direct queue for the compute queue outside submissions (tiles).
const OUTSIDE_WAITS: usize = 14;
/// Since the last line: why the submissions whose direct lists waited did
/// ([`NEED_WHY`]).
static WAIT_WHY: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];

/// For the frame-rate line, with `DARNER_ASYNC_QUEUE=1`.
pub(crate) fn sent_line(frames: f64) {
    if !real() || frames <= 0.0 {
        return;
    }
    let take = |i: usize| SENT2[i].swap(0, Relaxed) as f64 / frames;
    let s: Vec<f64> = (0..SENT2.len()).map(take).collect();
    let why: Vec<String> = WAIT_WHY
        .iter()
        .zip(NEED_WHY)
        .map(|(n, name)| format!("{name} {:.1}", n.swap(0, Relaxed) as f64 / frames))
        .collect();
    let p: Vec<f64> = PRELUDE_STATS.iter().map(|n| n.swap(0, Relaxed) as f64 / frames).collect();
    tracing::info!(
        "host compute queue per frame (DARNER_ASYNC_QUEUE=1, overlap {}, reads {}, compute preludes {}): submissions with \
         compute lists {:.1}, runs on the compute queue {:.1}, handoffs inside submissions {:.1}; compute submissions began behind \
         everything on the direct queue {:.1} (the level {:.1}, a reason of their own {:.1}, work outside the submissions {:.1}), \
         behind their own direct lists {:.1}, behind a direct submission they need {:.1}, free {:.1}; submissions whose direct \
         lists waited for the compute queue at their start {:.1}, only further on {:.1}, not at all {:.1} (why they waited: {}); \
         submission fence signalled by the direct queue {:.1}, by the third queue {:.1}; waits outside submissions {:.1}; \
         textures compute lists found as they were {:.1}; compute lists' preludes as compute lists {:.1}, as direct lists {:.1}; \
         draws left out of compute lists since the start {}, drawing state calls left out of them {}; title compute lists \
         promoted to compute lists {}, kept direct as mixed {}",
        overlap(),
        reads(),
        compute_preludes(),
        s[WITH_COMPUTE],
        s[COMPUTE_RUNS],
        s[HANDOFFS],
        s[BEGAN_LEVEL] + s[BEGAN_FULL] + s[BEGAN_OUTSIDE],
        s[BEGAN_LEVEL],
        s[BEGAN_FULL],
        s[BEGAN_OUTSIDE],
        s[BEGAN_OWN],
        s[BEGAN_DEP],
        s[BEGAN_FREE],
        s[DIRECT_START],
        s[DIRECT_LATER],
        s[DIRECT_FREE],
        why.join(", "),
        s[SIGNAL_DIRECT],
        s[SIGNAL_JOINED],
        s[OUTSIDE_WAITS],
        p[0],
        p[1],
        p[2],
        crate::list::dropped_graphics(),
        crate::list::dropped_state(),
        crate::list::learned().0,
        crate::list::learned().1
    );
}

/// The host compute queue (`DARNER_ASYNC_QUEUE=1`), the third queue
/// that moves the submission fence ([`finish`]), and the fences between them.
#[cfg(windows)]
struct Second {
    queue: windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue,
    joiner: windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue,
    /// Hands a submission's runs of lists between the queues in order.
    handoff: windows::Win32::Graphics::Direct3D12::ID3D12Fence,
    /// Each queue's own: the submission fence value of the last submission
    /// whose last list ran on it ([`Engine`] order).
    done: [windows::Win32::Graphics::Direct3D12::ID3D12Fence; 2],
    state: Mutex<SendState>,
}

/// What [`send`] keeps between submissions (under its lock).
#[derive(Default)]
struct SendState {
    /// The last handoff value.
    next: u64,
    /// Each queue's last value of its own fence.
    last_done: [u64; 2],
    /// The other queue's own fence value each queue waits behind already.
    waited: [u64; 2],
    /// The last submission fence value the third queue signals.
    joined: u64,
    /// [`OUTSIDE`] at the compute queue's last wait for everything on the direct queue.
    outside: u64,
    sent: Given,
}

#[cfg(windows)]
static SECOND: OnceLock<Option<Second>> = OnceLock::new();

/// The compute queue, made on first use.
#[cfg(windows)]
fn second(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device) -> Option<&'static Second> {
    use windows::Win32::Graphics::Direct3D12::*;
    SECOND
        .get_or_init(|| {
            // SAFETY: plain object creation.
            let made = unsafe {
                (|| -> windows::core::Result<Second> {
                    let desc = D3D12_COMMAND_QUEUE_DESC {
                        Type: D3D12_COMMAND_LIST_TYPE_COMPUTE,
                        ..Default::default()
                    };
                    let queue: ID3D12CommandQueue = device.CreateCommandQueue(&desc)?;
                    let joiner: ID3D12CommandQueue = device.CreateCommandQueue(&desc)?;
                    Ok(Second {
                        queue,
                        joiner,
                        handoff: device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?,
                        done: [device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?, device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?],
                        state: Mutex::default(),
                    })
                })()
            };
            match made {
                Ok(s) => {
                    tracing::info!(overlap = overlap(), reads = reads(), compute_preludes = compute_preludes(), "host compute queue made (DARNER_ASYNC_QUEUE=1)");
                    Some(s)
                }
                Err(e) => {
                    tracing::warn!(error = %e, "no host compute queue: the title's compute lists cannot run");
                    None
                }
            }
        })
        .as_ref()
}

#[cfg(windows)]
impl Second {
    fn on<'a>(
        &'a self,
        engine: Engine,
        direct: &'a windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue,
    ) -> &'a windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue {
        match engine {
            Engine::Direct => direct,
            Engine::Compute => &self.queue,
        }
    }

    /// Queue `to` waits for everything given to queue `from` so far.
    ///
    /// # Safety
    /// Live queues.
    unsafe fn hand(
        &self,
        state: &mut SendState,
        direct: &windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue,
        from: Engine,
        to: Engine,
    ) -> windows::core::Result<()> {
        state.next += 1;
        // SAFETY: the caller's; our fence.
        unsafe {
            self.on(from, direct).Signal(&self.handoff, state.next)?;
            self.on(to, direct).Wait(&self.handoff, state.next)?;
        }
        let behind = state.last_done[from as usize];
        let waited = &mut state.waited[to as usize];
        *waited = (*waited).max(behind);
        Ok(())
    }

    /// Queue `engine` waits for the other queue's own fence to reach
    /// `value`, unless it is behind that already. Whether it waited.
    ///
    /// # Safety
    /// Live queues.
    unsafe fn wait_other(
        &self,
        state: &mut SendState,
        direct: &windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue,
        engine: Engine,
        value: u64,
    ) -> windows::core::Result<bool> {
        let other = 1 - engine as usize;
        if value <= state.waited[engine as usize] {
            return Ok(false);
        }
        // (Reached already: nothing to put on the queue.)
        // SAFETY: our fence.
        if unsafe { self.done[other].GetCompletedValue() } < value {
            // SAFETY: the caller's; our fence.
            unsafe { self.on(engine, direct).Wait(&self.done[other], value)? };
        }
        state.waited[engine as usize] = value;
        Ok(true)
    }

    /// The end of submission `value`, whose last list ran on `last`: that
    /// queue signals its own fence, and the submission fence `fence` moves
    /// to `value` once everything before it has run, on either queue.
    /// Waits on the queues that work were what held them together before
    /// ([`overlap`]): here a third queue waits, for the queue's own fence
    /// and the value before. The direct queue signals it itself where
    /// nothing the third queue was given is still to come.
    ///
    /// # Safety
    /// Live queues; `fence` the submission fence, `value` its next value.
    unsafe fn finish(
        &self,
        state: &mut SendState,
        direct: &windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue,
        fence: &windows::Win32::Graphics::Direct3D12::ID3D12Fence,
        value: u64,
        last: Engine,
    ) -> windows::core::Result<()> {
        // SAFETY: the caller's; our fences.
        unsafe {
            self.on(last, direct).Signal(&self.done[last as usize], value)?;
            state.last_done[last as usize] = value;
            if last == Engine::Direct && fence.GetCompletedValue() >= state.joined {
                direct.Signal(fence, value)?;
                SENT2[SIGNAL_DIRECT].fetch_add(1, Relaxed);
            } else {
                self.joiner.Wait(&self.done[last as usize], value)?;
                self.joiner.Wait(fence, value.saturating_sub(1))?;
                self.joiner.Signal(fence, value)?;
                state.joined = value;
                SENT2[SIGNAL_JOINED].fetch_add(1, Relaxed);
            }
        }
        Ok(())
    }
}

/// Sends `lists` (`ExecuteCommandLists` calls cut before each of `cuts`) as
/// the submission whose submission fence value is `value`, signalling
/// `fence` to it behind the last of them. `firsts`: where each place of the
/// submission's order begins in `lists`. Runs of lists of one type go to
/// that type's queue, in order, each queue waiting for the other's run
/// before it; with [`overlap`] each waits for the other queue only where
/// the submission needs it ([`Needs`], [`target`]). `None`, nothing sent:
/// without the switch, or without compute lists and the overlap.
///
/// # Safety
/// Closed lists; `fence` is the direct queue's submission fence, `value`
/// the next value for it, given in order.
#[cfg(windows)]
pub(crate) unsafe fn send(
    device: &windows::Win32::Graphics::Direct3D12::ID3D12Device,
    direct: &windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue,
    fence: &windows::Win32::Graphics::Direct3D12::ID3D12Fence,
    value: u64,
    lists: &[Option<windows::Win32::Graphics::Direct3D12::ID3D12CommandList>],
    cuts: &[usize],
    firsts: &[usize],
) -> Option<windows::core::Result<()>> {
    use windows::Win32::Graphics::Direct3D12::*;
    if !real() {
        return None;
    }
    // SAFETY: a plain query of a closed list.
    let compute_at = |i: usize| lists[i].as_ref().is_some_and(|l| unsafe { l.GetType() } == D3D12_COMMAND_LIST_TYPE_COMPUTE);
    let any = (0..lists.len()).any(compute_at);
    let level = overlap();
    if !any && level == 0 {
        return None;
    }
    let Some(s) = second(device) else {
        return any.then(|| Err(windows::core::Error::from(windows::Win32::Foundation::E_FAIL)));
    };
    let bound = BOUND.lock().unwrap_or_else(|e| e.into_inner()).remove(&value);
    let (number, needs) = match bound {
        Some((number, needs)) => (Some(number), Some(needs)),
        None => (None, None),
    };
    let finished = super::FINISHED.load(std::sync::atomic::Ordering::Acquire);
    let mut state = s.state.lock().unwrap_or_else(|e| e.into_inner());
    IN_SEND.set(true);
    if any {
        SENT2[WITH_COMPUTE].fetch_add(1, Relaxed);
    }
    // The place of the submission's order list `i` is in.
    let at = |i: usize| firsts.partition_point(|&f| f <= i).saturating_sub(1);
    // SAFETY: the caller's.
    let sent = unsafe {
        (|| -> windows::core::Result<Engine> {
            let ends: Vec<usize> = (1..lists.len())
                .filter(|&i| cuts.contains(&i) || compute_at(i) != compute_at(i - 1))
                .chain([lists.len()])
                .collect();
            let mut on: Option<Engine> = None;
            let mut from = 0;
            let mut waited_direct: Option<bool> = None;
            let mut began = false;
            for to in ends {
                if from == to {
                    continue;
                }
                let engine = if compute_at(from) { Engine::Compute } else { Engine::Direct };
                let last_at = at(to - 1);
                let everything = state.last_done[1 - engine as usize];
                match on {
                    Some(was) if was != engine => {
                        s.hand(&mut state, direct, was, engine)?;
                        SENT2[HANDOFFS].fetch_add(1, Relaxed);
                        if engine == Engine::Compute && !began {
                            SENT2[BEGAN_OWN].fetch_add(1, Relaxed);
                        }
                    }
                    None if engine == Engine::Compute => {
                        // The compute queue begins behind everything on the
                        // direct queue, or behind what it needs there.
                        let outside = OUTSIDE.load(Relaxed);
                        let why = if level < 2 {
                            Some(BEGAN_LEVEL)
                        } else if needs.as_ref().is_none_or(|n| n.full) {
                            Some(BEGAN_FULL)
                        } else if outside != state.outside {
                            Some(BEGAN_OUTSIDE)
                        } else {
                            None
                        };
                        if let Some(why) = why {
                            s.hand(&mut state, direct, Engine::Direct, Engine::Compute)?;
                            state.outside = outside;
                            SENT2[why].fetch_add(1, Relaxed);
                        } else {
                            let wanted = target(needs.as_ref(), engine, last_at, &state.sent, finished, everything);
                            let waited = wanted > 0 && s.wait_other(&mut state, direct, engine, wanted)?;
                            SENT2[if waited { BEGAN_DEP } else { BEGAN_FREE }].fetch_add(1, Relaxed);
                        }
                    }
                    _ if level > 0 => {
                        // A run of the same queue (behind a cut), or the
                        // direct queue's first: behind what this part needs.
                        let wanted = target(needs.as_ref(), engine, last_at, &state.sent, finished, everything);
                        let waited = wanted > 0 && s.wait_other(&mut state, direct, engine, wanted)?;
                        if engine == Engine::Direct && waited && waited_direct.is_none() {
                            waited_direct = Some(on.is_none());
                        }
                    }
                    _ => {}
                }
                let queue = s.on(engine, direct);
                super::before_send(queue);
                if engine == Engine::Compute {
                    SENT2[COMPUTE_RUNS].fetch_add(1, Relaxed);
                    began = true;
                }
                queue.ExecuteCommandLists(&lists[from..to]);
                on = Some(engine);
                from = to;
            }
            if level > 0 {
                match waited_direct {
                    Some(true) => SENT2[DIRECT_START].fetch_add(1, Relaxed),
                    Some(false) => SENT2[DIRECT_LATER].fetch_add(1, Relaxed),
                    None => SENT2[DIRECT_FREE].fetch_add(1, Relaxed),
                };
                if waited_direct.is_some() {
                    let why = needs.as_ref().map_or(UNPLACED, |n| n.why);
                    for (i, n) in WAIT_WHY.iter().enumerate() {
                        if why & (1 << i) != 0 {
                            n.fetch_add(1, Relaxed);
                        }
                    }
                }
            }
            let last = on.unwrap_or(Engine::Direct);
            if level == 0 {
                // One queue at a time: the compute queue signals the
                // submission fence in order, and the direct queue waits for
                // it, so all it runs later is behind this submission.
                if last == Engine::Compute {
                    s.queue.Wait(fence, value - 1)?;
                    s.queue.Signal(fence, value)?;
                    direct.Wait(fence, value)?;
                } else {
                    direct.Signal(fence, value)?;
                }
            } else {
                s.finish(&mut state, direct, fence, value, last)?;
            }
            Ok(last)
        })()
    };
    IN_SEND.set(false);
    let last = match sent {
        Ok(last) => last,
        Err(e) => return Some(Err(e)),
    };
    if let Some(number) = number {
        state.sent.note(number, value, last);
    }
    Some(Ok(()))
}

/// Signals the submission fence `fence` with `value` behind what was given
/// to the direct queue `direct` outside [`send`] (a fetch of what shaders
/// wrote, a timing): with the overlap, in its order with the third queue's
/// signals ([`Second::finish`]).
///
/// # Safety
/// Live queue and fence; `value` the fence's next value, given in order.
#[cfg(windows)]
pub(crate) unsafe fn signal(
    direct: &windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue,
    fence: &windows::Win32::Graphics::Direct3D12::ID3D12Fence,
    value: u64,
) -> windows::core::Result<()> {
    if real()
        && overlap() > 0
        && let Some(Some(s)) = SECOND.get()
    {
        let mut state = s.state.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the caller's.
        return unsafe { s.finish(&mut state, direct, fence, value, Engine::Direct) };
    }
    // SAFETY: the caller's.
    unsafe { direct.Signal(fence, value) }
}

/// Anything else sent to the direct queue (tile mappings and the like):
/// with the overlap it waits for all compute work given so far first, and a
/// compute submission after it begins behind it.
///
/// # Safety
/// A live queue.
#[cfg(windows)]
pub(crate) unsafe fn settle_all(direct: &windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue) {
    if !(real() && overlap() > 0) {
        return;
    }
    direct_used();
    let Some(Some(s)) = SECOND.get() else {
        return;
    };
    let mut state = s.state.lock().unwrap_or_else(|e| e.into_inner());
    let everything = state.last_done[Engine::Compute as usize];
    // SAFETY: the caller's; our fence.
    if everything > 0 && let Ok(true) = unsafe { s.wait_other(&mut state, direct, Engine::Direct, everything) } {
        SENT2[OUTSIDE_WAITS].fetch_add(1, Relaxed);
    }
}

#[cfg(test)]
mod needs_tests {
    use super::*;

    fn title(queue: usize, after: Vec<(usize, u64)>) -> Title {
        Title { kind: COMPUTE, queue, after }
    }

    /// Copies in the card's memory and textures one of them writes order two
    /// submissions; two that only read a texture, and submissions that have
    /// finished, do not.
    #[test]
    fn needs_come_from_card_copies_and_written_textures() {
        let mut ledger = Ledger::default();
        let t = title(0, Vec::new());
        ledger.place(1, Some(&t), true, false, &[(7, false, 0)], 0);
        ledger.place(2, Some(&t), false, false, &[(8, true, 0)], 0);
        let read = ledger.place(3, Some(&t), false, false, &[(7, false, 2)], 0);
        assert_eq!(read.deps, Vec::new(), "a texture only read on both sides");
        let written = ledger.place(4, Some(&t), true, false, &[(8, false, 3)], 0);
        assert_eq!(written.deps, vec![(1, 0), (2, 3)]);
        assert_eq!(written.why, CARD | TEXTURE);
        let later = ledger.place(5, Some(&t), true, false, &[(8, false, 0)], 4);
        assert_eq!(later.deps, Vec::new(), "all before it have finished");
    }

    /// A passed wait for a memory value is needed from its part on; the
    /// title queue's submission before is needed from the start.
    #[test]
    fn values_from_their_part_and_the_queue_before() {
        let mut ledger = Ledger::default();
        ledger.place(1, Some(&title(0xa0, Vec::new())), false, false, &[], 0);
        let n = ledger.place(2, Some(&title(0xb0, vec![(3, 1)])), false, false, &[], 0);
        assert_eq!((n.deps, n.why), (vec![(1, 3)], VALUE));
        let q = ledger.place(3, Some(&title(0xa0, Vec::new())), false, false, &[], 0);
        assert_eq!((q.deps, q.why), (vec![(1, 0)], SAME_QUEUE));
        let ours = ledger.place(4, None, false, false, &[], 0);
        assert!(ours.full);
        assert_eq!(ours.why, OURS);
    }

    /// A run waits for the other queue's fence at the value of the latest
    /// submission it needs that ended there; not for one that ended on its
    /// own queue, one that has finished, or one needed from a later part.
    #[test]
    fn a_run_waits_for_what_its_parts_need_on_the_other_queue() {
        let mut sent = Given::default();
        sent.note(1, 11, Engine::Compute);
        sent.note(2, 12, Engine::Direct);
        sent.note(3, 13, Engine::Compute);
        let needs = Needs { full: false, deps: vec![(1, 0), (2, 0), (3, 4)], why: 0 };
        assert_eq!(target(Some(&needs), Engine::Direct, 0, &sent, 0, 99), 11);
        assert_eq!(target(Some(&needs), Engine::Direct, 4, &sent, 0, 99), 13);
        assert_eq!(target(Some(&needs), Engine::Direct, 4, &sent, 3, 99), 0, "finished");
        assert_eq!(target(Some(&needs), Engine::Compute, 4, &sent, 0, 99), 12);
        let unsent = Needs { deps: vec![(9, 0)], ..Needs::default() };
        assert_eq!(target(Some(&unsent), Engine::Direct, 0, &sent, 0, 99), 99, "not sent: everything");
        assert_eq!(target(None, Engine::Direct, 0, &sent, 0, 99), 99, "not known: everything");
        let full = Needs { full: true, ..Needs::default() };
        assert_eq!(target(Some(&full), Engine::Direct, 0, &sent, 0, 99), 99);
    }

    /// A compute list leaves a texture as it is only where it reads it in
    /// one state throughout and the texture's state holds that one.
    #[test]
    fn a_compute_list_leaves_only_what_it_reads_as_found() {
        let reading = |first, last, moved, real| real != first && real & first == first && held_for_reading(first, last, moved) && real & !READS == 0;
        assert!(reading(0x40, 0x40, false, 0xC0));
        assert!(!reading(0x40, 0x40, true, 0xC0), "moved in the list");
        assert!(!reading(0x8, 0x8, false, 0x8 | 0x40), "unordered access writes");
        assert!(!reading(0x40, 0x40, false, 0x20 | 0x40), "depth read is not a plain read");
        assert!(!reading(0x40, 0x8, false, 0xC0), "ends in another state");
    }

    /// The first place of a submission's order where a texture it shares
    /// with another is written by either.
    #[test]
    fn conflicts_are_found_at_their_first_place() {
        let ours = [(1, false, 2), (3, true, 5), (4, false, 1)];
        assert_eq!(conflict(&ours, &[(1, false), (4, false)]), None);
        assert_eq!(conflict(&ours, &[(1, true), (3, false)]), Some(2));
        assert_eq!(conflict(&ours, &[(3, false), (4, true)]), Some(1));
    }
}

#[cfg(all(test, windows))]
mod gpu_tests {
    use super::*;
    use windows::Win32::Foundation::WAIT_OBJECT_0;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};

    /// With the third queue moving the submission fence, a direct
    /// submission behind a compute one that is held runs on, the fence does
    /// not pass the compute one, and both are counted once it has run.
    #[test]
    fn the_direct_queue_runs_on_while_the_fence_waits_for_compute_work() {
        let Some(host) = crate::host::host() else {
            return;
        };
        let Some(s) = second(&host.device) else {
            return;
        };
        // SAFETY: our own fences and queues; every wait put on a queue is
        // met before the test returns.
        unsafe {
            let fence: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let gate: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let probe: ID3D12Fence = host.device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let event = CreateEventW(None, false, false, None).unwrap();
            // Opens the gate however the test ends: a failed assert must not
            // leave a queue waiting on it when the process exits, which the
            // driver can only end by resetting the card.
            struct Open<'a>(&'a ID3D12Fence);
            impl Drop for Open<'_> {
                fn drop(&mut self) {
                    // SAFETY: our own fence; signalling it from the CPU only lets the queues waiting on it go on.
                    let _ = unsafe { self.0.Signal(1) };
                }
            }
            let _open = Open(&gate);
            let mut state = SendState::default();
            // Submission 1 on the compute queue, held until the gate opens.
            s.queue.Wait(&gate, 1).unwrap();
            s.finish(&mut state, &host.queue, &fence, 1, Engine::Compute).unwrap();
            // Submission 2 on the direct queue, then more direct work.
            s.finish(&mut state, &host.queue, &fence, 2, Engine::Direct).unwrap();
            host.queue.Signal(&probe, 1).unwrap();
            probe.SetEventOnCompletion(1, event).unwrap();
            assert_eq!(WaitForSingleObject(event, 5000), WAIT_OBJECT_0, "the direct queue stood behind compute work");
            assert_eq!(fence.GetCompletedValue(), 0, "the fence passed the held compute submission");
            gate.Signal(1).unwrap();
            fence.SetEventOnCompletion(2, event).unwrap();
            assert_eq!(WaitForSingleObject(event, 5000), WAIT_OBJECT_0, "the fence did not reach the direct submission");
            // Nothing held now: the direct queue signals the fence itself.
            s.finish(&mut state, &host.queue, &fence, 3, Engine::Direct).unwrap();
            fence.SetEventOnCompletion(3, event).unwrap();
            assert_eq!(WaitForSingleObject(event, 5000), WAIT_OBJECT_0);
            let _ = windows::Win32::Foundation::CloseHandle(event);
            eprintln!("the direct queue ran on while the fence waited for compute work, on the card");
        }
    }
}

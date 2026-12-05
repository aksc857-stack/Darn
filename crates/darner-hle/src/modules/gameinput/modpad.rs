//! The controller for mods: a DLL Darner loads from `%LOCALAPPDATA%\darner\mods` runs in our
//! process, and a mod's own menu (a trainer, a mod loader's quick menu) or a mod that drives the
//! player wants to read the pads, open its menu from a button combination, keep the buttons that
//! drive the menu away from the title while it is open, and give the title input of its own.
//!
//! darner.exe exports `darner_controller` (`apps/darner/src/main.rs`, `build.rs`); a mod finds
//! it with `GetProcAddress(GetModuleHandleW(NULL), "darner_controller")` and gets an [`Api`].
//! Everything runs on the input layer's poll thread, every 8 ms, not at the mod's frame rate:
//!
//! - **Clients.** `open` gives a mod an id (its name is for the log); what it holds, feeds and
//!   listens for belongs to that id, and `close` ends all of it. Several mods use the controller
//!   at once: their holds add up.
//! - **Reading.** `state` reads the host pads as the player works them, before anything is held
//!   back or fed: one pad by slot, or [`ANY`] for every pad's buttons with the first connected
//!   pad's triggers and sticks.
//! - **Holding.** `hold` keeps buttons (GameInput bits), and with [`HOLD_AXES`] the triggers and
//!   sticks, away from the title for the milliseconds given (at most [`LONGEST`]). A mod renews
//!   it every frame while its menu is open, so one that stops gives the pad back by itself.
//! - **Chords.** `chord` watches for a button combination: from the first of its buttons, the
//!   ones pressed are held back for up to `guard_ms` while the rest come; once all are down for
//!   `hold_ms` it fires (`fired` counts), and its buttons stay held until all are let go. A
//!   combination that does not come together gives the title what it held back: buttons still
//!   down from then on, and ones already let go as a press of [`TAP`], late. So a mod's menu
//!   combination never reaches the title, and a lone press of one of its buttons still does.
//! - **Feeding.** `feed` adds a mod's input to a pad for the milliseconds given (at most
//!   [`LONGEST`]): its buttons are added, and with [`FEED_AXES`] its triggers and sticks are the
//!   pad's. A slot with no pad gets one while it is fed. Fed input is never held.
//!
//! Always there, no switch: until a mod opens a client, the title's pads are untouched. Only the
//! host pads are held, where [`super::menu_share`] holds them; the keyboard's stand-in pad and
//! the mouse's look are not (a mod keeps keys from the title its own way).

use std::ffi::{CStr, c_char};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use super::{PADS, PadState};

/// The [`Api`] version this build serves; a later one only adds fields at the end.
pub const VERSION: u32 = 1;
/// `state` slot: all pads as one reading.
pub const ANY: u32 = u32::MAX;
/// `hold` flag: the triggers and sticks are held too (read as zero by the title).
pub const HOLD_AXES: u32 = 1;
/// `feed` flag: the fed triggers and sticks are the pad's.
pub const FEED_AXES: u32 = 1;
/// The longest a hold or a feed lasts without being renewed.
pub const LONGEST: Duration = Duration::from_secs(1);
/// The longest a chord's buttons are waited on together (`hold_ms`).
pub const LONGEST_CHORD_HOLD: Duration = Duration::from_secs(5);
/// The longest a chord's first buttons are held back waiting for the rest (`guard_ms`).
pub const LONGEST_GUARD: Duration = Duration::from_millis(500);
/// How long a press a chord held back and that was let go meanwhile reaches the title, late:
/// longer than a frame at 30 fps, so the title sees it.
pub const TAP: Duration = Duration::from_millis(50);
const CLIENTS: usize = 16;
const CHORDS: usize = 64;

/// A pad reading, as GameInput's `GameInputGamepadState`: buttons (GameInput bits), triggers 0
/// to 1, sticks -1 to 1 (up positive).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pad {
    pub buttons: u32,
    pub left_trigger: f32,
    pub right_trigger: f32,
    pub left_x: f32,
    pub left_y: f32,
    pub right_x: f32,
    pub right_y: f32,
}

impl Pad {
    fn of(p: &PadState) -> Self {
        let PadState { buttons, left_trigger, right_trigger, left_x, left_y, right_x, right_y } = *p;
        Self { buttons, left_trigger, right_trigger, left_x, left_y, right_x, right_y }
    }

    fn state(&self) -> PadState {
        let Self { buttons, left_trigger, right_trigger, left_x, left_y, right_x, right_y } = *self;
        PadState { buttons, left_trigger, right_trigger, left_x, left_y, right_x, right_y }
    }
}

/// A button combination to watch for (`chord`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Chord {
    /// The buttons that must all be down (GameInput bits); one button is a chord too.
    pub buttons: u32,
    /// How long they must be down together before it fires (at most [`LONGEST_CHORD_HOLD`]).
    pub hold_ms: u32,
    /// How long the first ones are held back waiting for the rest (at most [`LONGEST_GUARD`]);
    /// 0 holds nothing back until all are down.
    pub guard_ms: u32,
}

/// What `darner_controller` returns; C layout, function pointers in the C calling convention.
/// Ids are never 0; a call with an id that is not open does nothing (and returns 0).
#[repr(C)]
pub struct Api {
    /// `size_of::<Api>()`: fields past it are not there.
    pub size: u32,
    pub version: u32,
    /// Opens a client; `name` (UTF-8, NUL-terminated, may be null) is for the log. 0 when too
    /// many are open.
    pub open: unsafe extern "C" fn(name: *const c_char) -> u32,
    /// Closes a client: its hold, chords and feeds end.
    pub close: extern "C" fn(client: u32),
    /// Writes the reading of pad `slot` (0 to 3, or [`ANY`]) to `out` (when not null): 1 when
    /// that pad is connected, else 0 and a zero reading.
    pub state: unsafe extern "C" fn(slot: u32, out: *mut Pad) -> u32,
    /// Holds `buttons` (and with [`HOLD_AXES`] in `flags` the triggers and sticks) back from the
    /// title for `ms` milliseconds from now, replacing the client's hold before; 0 ends it.
    pub hold: extern "C" fn(client: u32, buttons: u32, flags: u32, ms: u32),
    /// Starts watching for `chord`; its id, or 0 (no buttons, too many chords). A chord added
    /// while its buttons are down starts once they are let go.
    pub chord: unsafe extern "C" fn(client: u32, chord: *const Chord) -> u32,
    /// How many times the chord has fired since it was added.
    pub fired: extern "C" fn(chord: u32) -> u32,
    /// Stops watching for a chord.
    pub unchord: extern "C" fn(chord: u32),
    /// Adds `pad` to pad `slot` (0 to 3) for `ms` milliseconds from now, replacing the client's
    /// feed of that slot before; a null `pad` or 0 ends it. With [`FEED_AXES`] in `flags` its
    /// triggers and sticks are the pad's (of several clients feeding one slot, the last opened).
    pub feed: unsafe extern "C" fn(client: u32, slot: u32, pad: *const Pad, flags: u32, ms: u32),
}

static API: Api = Api {
    size: size_of::<Api>() as u32,
    version: VERSION,
    open,
    close,
    state,
    hold,
    chord,
    fired,
    unchord,
    feed,
};

/// The table for a mod built against `version`: any version up to this build's (the table only
/// grows), else null.
pub fn controller(version: u32) -> *const Api {
    if (1..=VERSION).contains(&version) { &API } else { std::ptr::null() }
}

fn ms(ms: u32, longest: Duration) -> Duration {
    Duration::from_millis(u64::from(ms)).min(longest)
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Hold {
    buttons: u32,
    axes: bool,
    until: Option<Instant>,
}

impl Hold {
    fn new(buttons: u32, flags: u32, lasts: u32, now: Instant) -> Self {
        if lasts == 0 || (buttons == 0 && flags & HOLD_AXES == 0) {
            return Self::default();
        }
        Self { buttons, axes: flags & HOLD_AXES != 0, until: Some(now + ms(lasts, LONGEST)) }
    }

    fn active(&self, now: Instant) -> bool {
        self.until.is_some_and(|until| now < until)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Feed {
    pad: Pad,
    axes: bool,
    until: Instant,
}

struct Client {
    id: u32,
    name: String,
    hold: Hold,
    feeds: [Option<Feed>; PADS],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// None of its buttons is down.
    Idle,
    /// Some are down, held back until the rest come or the guard ends.
    Gathering { until: Instant },
    /// All are down, held back until `hold_ms` has passed.
    Holding { since: Instant },
    /// It fired: its buttons stay held until all are let go.
    Fired,
    /// It did not come together (or was added while down): nothing held until all are let go.
    Passed,
}

struct Watch {
    id: u32,
    client: u32,
    chord: Chord,
    phase: Phase,
    /// Its buttons that were down since it left `Idle`.
    seen: u32,
    fired: u32,
}

impl Watch {
    /// One poll with the buttons `down`: what it holds back now, and the presses it held back
    /// that were let go meanwhile (for the title to get late).
    fn step(&mut self, down: u32, now: Instant) -> (u32, u32) {
        let all = self.chord.buttons;
        let part = down & all;
        if self.phase == Phase::Idle {
            if part == 0 {
                return (0, 0);
            }
            self.seen = 0;
            self.phase = Phase::Gathering { until: now + ms(self.chord.guard_ms, LONGEST_GUARD) };
        }
        if let Phase::Gathering { until } = self.phase {
            self.seen |= part;
            if part != all {
                return if part == 0 || now >= until { self.pass(part) } else { (part, 0) };
            }
            self.phase = Phase::Holding { since: now };
        }
        match self.phase {
            Phase::Holding { since } => {
                self.seen |= part;
                if part != all {
                    return self.pass(part);
                }
                if now >= since + ms(self.chord.hold_ms, LONGEST_CHORD_HOLD) {
                    self.fired = self.fired.wrapping_add(1);
                    self.phase = Phase::Fired;
                }
                (all, 0)
            }
            Phase::Fired | Phase::Passed if part == 0 => {
                self.phase = Phase::Idle;
                (0, 0)
            }
            Phase::Fired => (part, 0),
            _ => (0, 0),
        }
    }

    /// The combination did not come together: the title gets what is still down, and the
    /// presses let go meanwhile late.
    fn pass(&mut self, part: u32) -> (u32, u32) {
        self.phase = if part == 0 { Phase::Idle } else { Phase::Passed };
        (0, self.seen & !part)
    }
}

/// Every client, chord and feed, and the last reading.
struct Controller {
    next: u32,
    clients: Vec<Client>,
    watches: Vec<Watch>,
    /// The last reading of each slot, before anything is held or fed.
    pads: [Option<Pad>; PADS],
    /// Presses held back by a chord that did not come together, given to the title late.
    late: u32,
    late_until: Option<Instant>,
}

impl Controller {
    const fn new() -> Self {
        Self { next: 1, clients: Vec::new(), watches: Vec::new(), pads: [None; PADS], late: 0, late_until: None }
    }

    fn id(&mut self) -> u32 {
        let id = self.next;
        self.next = self.next.checked_add(1).unwrap_or(1);
        id
    }

    fn client(&mut self, id: u32) -> Option<&mut Client> {
        self.clients.iter_mut().find(|c| c.id == id)
    }

    fn open(&mut self, name: &str) -> u32 {
        if self.clients.len() >= CLIENTS {
            tracing::warn!(name, "a mod asked for the controller with {CLIENTS} clients open: refused");
            return 0;
        }
        let id = self.id();
        let name = if name.is_empty() { "a mod".to_owned() } else { name.to_owned() };
        tracing::info!(client = id, name = %name, "a mod opened the controller");
        self.clients.push(Client { id, name, hold: Hold::default(), feeds: [None; PADS] });
        id
    }

    fn close(&mut self, id: u32) {
        if let Some(at) = self.clients.iter().position(|c| c.id == id) {
            let client = self.clients.remove(at);
            tracing::info!(client = id, name = %client.name, "a mod closed the controller");
        }
        self.watches.retain(|w| w.client != id);
    }

    fn hold(&mut self, client: u32, buttons: u32, flags: u32, lasts: u32, now: Instant) {
        if let Some(c) = self.client(client) {
            c.hold = Hold::new(buttons, flags, lasts, now);
        }
    }

    fn chord(&mut self, client: u32, chord: Chord) -> u32 {
        if chord.buttons == 0 || self.watches.len() >= CHORDS || self.client(client).is_none() {
            return 0;
        }
        let id = self.id();
        // Started at `Passed`: buttons already down when it is added do not count.
        self.watches.push(Watch { id, client, chord, phase: Phase::Passed, seen: 0, fired: 0 });
        id
    }

    fn fired(&self, id: u32) -> u32 {
        self.watches.iter().find(|w| w.id == id).map_or(0, |w| w.fired)
    }

    fn unchord(&mut self, id: u32) {
        self.watches.retain(|w| w.id != id);
    }

    fn feed(&mut self, client: u32, slot: u32, pad: Option<Pad>, flags: u32, lasts: u32, now: Instant) {
        let Some(c) = self.client(client) else { return };
        let Some(feed) = c.feeds.get_mut(slot as usize) else { return };
        *feed = pad.filter(|_| lasts != 0).map(|pad| Feed {
            pad,
            axes: flags & FEED_AXES != 0,
            until: now + ms(lasts, LONGEST),
        });
    }

    /// The reading of a slot, or of all pads as one ([`ANY`]): every pad's buttons, the first
    /// connected pad's triggers and sticks.
    fn reading(&self, slot: u32) -> Option<Pad> {
        if slot != ANY {
            return self.pads.get(slot as usize).copied().flatten();
        }
        let first = *self.pads.iter().flatten().next()?;
        Some(Pad { buttons: self.pads.iter().flatten().fold(0, |all, p| all | p.buttons), ..first })
    }

    /// Once per poll: keeps the pads' reading, then gives the title what is held back late,
    /// takes what is held, and adds what is fed.
    fn exchange(&mut self, now: Instant, pads: &mut [Option<PadState>; PADS]) {
        self.pads = std::array::from_fn(|slot| pads[slot].as_ref().map(Pad::of));
        let down = pads.iter().flatten().fold(0, |all, p| all | p.buttons);
        let mut held = 0;
        let mut late = 0;
        for watch in &mut self.watches {
            let (h, l) = watch.step(down, now);
            held |= h;
            late |= l;
        }
        if late != 0 {
            self.late |= late;
            self.late_until = Some(now + TAP);
        } else if self.late_until.is_some_and(|until| now >= until) {
            self.late = 0;
            self.late_until = None;
        }
        let mut axes = false;
        for c in self.clients.iter().filter(|c| c.hold.active(now)) {
            held |= c.hold.buttons;
            axes |= c.hold.axes;
        }
        for pad in pads.iter_mut().flatten() {
            pad.buttons = (pad.buttons | self.late) & !held;
            if axes {
                *pad = PadState { buttons: pad.buttons, ..PadState::default() };
            }
        }
        for c in &self.clients {
            for (pad, feed) in pads.iter_mut().zip(&c.feeds) {
                let Some(feed) = feed.filter(|f| now < f.until) else { continue };
                let pad = pad.get_or_insert_with(PadState::default);
                pad.buttons |= feed.pad.buttons;
                if feed.axes {
                    *pad = PadState { buttons: pad.buttons, ..feed.pad.state() };
                }
            }
        }
    }
}

static SHARED: Mutex<Controller> = Mutex::new(Controller::new());

fn shared() -> MutexGuard<'static, Controller> {
    SHARED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Once per poll, with the host pads: see [`Controller::exchange`].
pub(super) fn exchange(pads: &mut [Option<PadState>; PADS]) {
    shared().exchange(Instant::now(), pads);
}

unsafe extern "C" fn open(name: *const c_char) -> u32 {
    let name = if name.is_null() {
        String::new()
    } else {
        // SAFETY: the caller passes a NUL-terminated string or null.
        unsafe { CStr::from_ptr(name) }.to_string_lossy().chars().take(64).collect()
    };
    shared().open(&name)
}

extern "C" fn close(client: u32) {
    shared().close(client);
}

unsafe extern "C" fn state(slot: u32, out: *mut Pad) -> u32 {
    let pad = shared().reading(slot);
    if !out.is_null() {
        // SAFETY: the caller passes a writable `Pad` or null.
        unsafe { out.write(pad.unwrap_or_default()) };
    }
    u32::from(pad.is_some())
}

extern "C" fn hold(client: u32, buttons: u32, flags: u32, ms: u32) {
    shared().hold(client, buttons, flags, ms, Instant::now());
}

unsafe extern "C" fn chord(client: u32, chord: *const Chord) -> u32 {
    if chord.is_null() {
        return 0;
    }
    // SAFETY: the caller passes a readable `Chord` or null.
    let chord = unsafe { chord.read() };
    shared().chord(client, chord)
}

extern "C" fn fired(chord: u32) -> u32 {
    shared().fired(chord)
}

extern "C" fn unchord(chord: u32) {
    shared().unchord(chord);
}

unsafe extern "C" fn feed(client: u32, slot: u32, pad: *const Pad, flags: u32, ms: u32) {
    // SAFETY: the caller passes a readable `Pad` or null.
    let pad = (!pad.is_null()).then(|| unsafe { pad.read() });
    shared().feed(client, slot, pad, flags, ms, Instant::now());
}

#[cfg(test)]
mod tests {
    use super::super::{A, B, LEFT, LEFT_SHOULDER as LB, RIGHT_SHOULDER as RB, UP, VIEW};
    use super::*;

    fn pad(buttons: u32, left_x: f32) -> PadState {
        PadState { buttons, left_trigger: 0.5, right_trigger: 0.25, left_x, left_y: -1.0, right_x: 0.1, right_y: 0.2 }
    }

    /// Polls with one pad pressing `buttons` at `at` ms; the buttons the title gets.
    fn poll(c: &mut Controller, start: Instant, at: u64, buttons: u32) -> u32 {
        let mut pads = [Some(pad(buttons, 0.0)), None, None, None];
        c.exchange(start + Duration::from_millis(at), &mut pads);
        pads[0].unwrap().buttons
    }

    fn chord_of(c: &mut Controller, buttons: u32, hold_ms: u32, guard_ms: u32) -> u32 {
        let client = c.open("test");
        c.chord(client, Chord { buttons, hold_ms, guard_ms })
    }

    #[test]
    fn the_layouts_are_c() {
        assert_layout!(Pad, 28, {
            buttons: 0, left_trigger: 4, right_trigger: 8, left_x: 12, left_y: 16, right_x: 20,
            right_y: 24,
        });
        assert_layout!(Chord, 12, { buttons: 0, hold_ms: 4, guard_ms: 8 });
        assert_eq!(size_of::<Api>(), 8 + 8 * 8);
    }

    #[test]
    fn the_table_is_served_up_to_this_version() {
        assert!(controller(0).is_null());
        assert!(controller(VERSION + 1).is_null());
        let api = controller(1);
        assert!(!api.is_null());
        // SAFETY: a pointer to the static table.
        let api = unsafe { &*api };
        assert_eq!(api.size as usize, size_of::<Api>());
        assert_eq!(api.version, VERSION);
    }

    #[test]
    fn clients_are_counted_and_closing_one_ends_what_it_held() {
        let mut c = Controller::new();
        let ids: Vec<u32> = (0..CLIENTS).map(|_| c.open("")).collect();
        assert!(ids.iter().all(|&id| id != 0));
        assert_eq!(c.open("one too many"), 0);
        assert_eq!(c.clients[0].name, "a mod");

        let start = Instant::now();
        c.hold(ids[0], A, 0, 500, start);
        let watch = c.chord(ids[0], Chord { buttons: LB | RB, hold_ms: 0, guard_ms: 100 });
        assert_ne!(watch, 0);
        c.close(ids[0]);
        assert_eq!(c.fired(watch), 0);
        assert_eq!(poll(&mut c, start, 0, A | LB), A | LB, "nothing of it is left");
        assert_ne!(c.open("again"), 0);
        assert_eq!(c.chord(ids[0], Chord { buttons: A, ..Chord::default() }), 0, "a closed client");
    }

    #[test]
    fn holds_of_several_clients_add_up_and_end_on_their_own() {
        let mut c = Controller::new();
        let start = Instant::now();
        let (one, two) = (c.open("one"), c.open("two"));
        c.hold(one, A, 0, 100, start);
        c.hold(two, B, 0, 60_000, start);
        let mut pads = [Some(pad(A | B | UP, 0.75)), None, None, Some(pad(B, 0.0))];
        c.exchange(start, &mut pads);
        assert_eq!(pads[0], Some(pad(UP, 0.75)));
        assert_eq!(pads[3], Some(pad(0, 0.0)));

        assert_eq!(poll(&mut c, start, 100, A | B), A, "the first is over");
        assert_eq!(poll(&mut c, start, 999, A | B), A);
        assert_eq!(poll(&mut c, start, 1000, A | B), A | B, "a hold lasts a second at most");

        c.hold(one, B, HOLD_AXES, 100, start + Duration::from_secs(1));
        let mut pads = [Some(pad(A | B, 0.75)), None, None, None];
        c.exchange(start + Duration::from_secs(1), &mut pads);
        assert_eq!(pads[0], Some(PadState { buttons: A, ..PadState::default() }));
        c.hold(one, 0, 0, 0, start);
        assert_eq!(poll(&mut c, start, 1001, A | B), A | B, "hold(0) ends it");
        assert_eq!(Hold::new(A, HOLD_AXES, 0, start), Hold::default());
        assert_eq!(Hold::new(0, 0, 500, start), Hold::default());
        assert_ne!(Hold::new(0, HOLD_AXES, 500, start), Hold::default());
    }

    #[test]
    fn a_chord_pressed_together_fires_and_never_reaches_the_title() {
        let mut c = Controller::new();
        let start = Instant::now();
        let watch = chord_of(&mut c, LB | RB, 0, 100);
        assert_eq!(poll(&mut c, start, 0, 0), 0);
        assert_eq!(poll(&mut c, start, 8, LB | RB | A), A);
        assert_eq!(c.fired(watch), 1);
        assert_eq!(poll(&mut c, start, 500, LB | RB), 0, "it fires once per press");
        assert_eq!(c.fired(watch), 1);
        assert_eq!(poll(&mut c, start, 508, RB), 0, "held until all are let go");
        assert_eq!(poll(&mut c, start, 516, 0), 0);
        assert_eq!(poll(&mut c, start, 524, LB | RB), 0);
        assert_eq!(c.fired(watch), 2);
        assert_eq!(poll(&mut c, start, 600, 0), 0);
        assert_eq!(poll(&mut c, start, 700, 0), 0, "nothing is given late");
    }

    #[test]
    fn the_first_button_of_a_chord_waits_for_the_rest_within_the_guard() {
        let mut c = Controller::new();
        let start = Instant::now();
        let watch = chord_of(&mut c, LB | RB, 0, 100);
        poll(&mut c, start, 0, 0);
        assert_eq!(poll(&mut c, start, 8, LB), 0);
        assert_eq!(poll(&mut c, start, 80, LB), 0);
        assert_eq!(poll(&mut c, start, 88, LB | RB), 0);
        assert_eq!(c.fired(watch), 1);
        assert_eq!(poll(&mut c, start, 96, 0), 0, "LB never reached the title");
    }

    #[test]
    fn a_tap_of_one_button_reaches_the_title_late() {
        let mut c = Controller::new();
        let start = Instant::now();
        let watch = chord_of(&mut c, LB | RB, 0, 100);
        poll(&mut c, start, 0, 0);
        assert_eq!(poll(&mut c, start, 8, LB), 0);
        assert_eq!(poll(&mut c, start, 40, 0), LB, "let go: given late");
        assert_eq!(poll(&mut c, start, 48, A), A | LB);
        assert_eq!(poll(&mut c, start, 89, 0), LB);
        assert_eq!(poll(&mut c, start, 90, 0), 0, "for TAP");
        assert_eq!(c.fired(watch), 0);
    }

    #[test]
    fn a_button_held_past_the_guard_reaches_the_title_then() {
        let mut c = Controller::new();
        let start = Instant::now();
        let watch = chord_of(&mut c, LB | RB, 0, 100);
        poll(&mut c, start, 0, 0);
        assert_eq!(poll(&mut c, start, 8, LB), 0);
        assert_eq!(poll(&mut c, start, 100, LB), 0);
        assert_eq!(poll(&mut c, start, 108, LB), LB);
        assert_eq!(poll(&mut c, start, 116, LB | RB), LB | RB, "too late for the chord");
        assert_eq!(c.fired(watch), 0);
        assert_eq!(poll(&mut c, start, 124, 0), 0, "nothing late: it was down");
        assert_eq!(poll(&mut c, start, 132, LB | RB), 0, "a fresh press counts again");
        assert_eq!(c.fired(watch), 1);
    }

    #[test]
    fn a_held_chord_fires_after_its_hold_and_a_shorter_press_reaches_the_title_late() {
        let mut c = Controller::new();
        let start = Instant::now();
        let watch = chord_of(&mut c, VIEW, 300, 0);
        poll(&mut c, start, 0, 0);
        assert_eq!(poll(&mut c, start, 8, VIEW), 0);
        assert_eq!(poll(&mut c, start, 200, 0), VIEW, "a tap of View is the title's, late");
        assert_eq!(c.fired(watch), 0);
        assert_eq!(poll(&mut c, start, 400, VIEW), 0);
        assert_eq!(poll(&mut c, start, 699, VIEW), 0);
        assert_eq!(c.fired(watch), 0);
        assert_eq!(poll(&mut c, start, 700, VIEW), 0);
        assert_eq!(c.fired(watch), 1);
        assert_eq!(poll(&mut c, start, 1500, VIEW), 0);
        assert_eq!(poll(&mut c, start, 1508, 0), 0, "nothing late after it fired");
    }

    #[test]
    fn a_chord_without_a_guard_holds_nothing_back_until_it_is_whole() {
        let mut c = Controller::new();
        let start = Instant::now();
        let watch = chord_of(&mut c, RB | LEFT, 0, 0);
        poll(&mut c, start, 0, 0);
        assert_eq!(poll(&mut c, start, 8, RB), RB);
        assert_eq!(poll(&mut c, start, 16, 0), 0);
        assert_eq!(poll(&mut c, start, 24, RB | LEFT), 0);
        assert_eq!(c.fired(watch), 1);
    }

    #[test]
    fn a_chord_added_while_its_buttons_are_down_waits_for_them_to_be_let_go() {
        let mut c = Controller::new();
        let start = Instant::now();
        let watch = chord_of(&mut c, LB | RB, 0, 100);
        assert_eq!(poll(&mut c, start, 0, LB | RB), LB | RB);
        assert_eq!(c.fired(watch), 0);
        assert_eq!(poll(&mut c, start, 8, 0), 0);
        assert_eq!(poll(&mut c, start, 16, LB | RB), 0);
        assert_eq!(c.fired(watch), 1);
        c.unchord(watch);
        assert_eq!(poll(&mut c, start, 24, LB | RB), LB | RB);
        assert_eq!(c.fired(watch), 0);
    }

    #[test]
    fn a_feed_adds_buttons_and_sets_the_sticks_for_its_time() {
        let mut c = Controller::new();
        let start = Instant::now();
        let client = c.open("driver");
        let fed = Pad { buttons: A, left_trigger: 1.0, left_x: -0.5, ..Pad::default() };
        c.feed(client, 0, Some(fed), 0, 100, start);
        c.feed(client, 2, Some(fed), FEED_AXES, 100, start);
        c.feed(client, 9, Some(fed), 0, 100, start);
        c.hold(client, A, HOLD_AXES, 100, start);
        let mut pads = [Some(pad(B, 0.75)), None, None, None];
        c.exchange(start, &mut pads);
        assert_eq!(pads[0], Some(PadState { buttons: A | B, ..PadState::default() }), "the hold does not take fed input");
        assert_eq!(pads[2], Some(fed.state()), "an empty slot gets a pad");
        assert_eq!(c.reading(0).map(|p| p.buttons), Some(B), "the reading is the player's");
        assert_eq!(c.reading(2), None);

        let mut pads = [Some(pad(B, 0.75)), None, None, None];
        c.exchange(start + Duration::from_millis(100), &mut pads);
        assert_eq!(pads, [Some(pad(B, 0.75)), None, None, None]);
        c.feed(client, 0, Some(fed), 0, 100, start);
        c.feed(client, 0, None, 0, 100, start);
        let mut pads = [Some(pad(B, 0.75)), None, None, None];
        c.exchange(start, &mut pads);
        assert_eq!(pads[0].map(|p| p.buttons), Some(B), "a null pad ends it");
    }

    #[test]
    fn the_reading_is_per_slot_or_all_pads() {
        let mut c = Controller::new();
        assert_eq!(c.reading(ANY), None);
        let mut pads = [None, Some(pad(A, 0.75)), None, Some(pad(B | UP, -0.5))];
        c.exchange(Instant::now(), &mut pads);
        let all = c.reading(ANY).unwrap();
        assert_eq!((all.buttons, all.left_x, all.right_y), (A | B | UP, 0.75, 0.2));
        assert_eq!(c.reading(3).map(|p| p.left_x), Some(-0.5));
        assert_eq!(c.reading(0), None);
        assert_eq!(c.reading(4), None);
    }

    #[test]
    fn the_exported_functions_work_together() {
        // SAFETY: a NUL-terminated string.
        let client = unsafe { open(c"exported".as_ptr()) };
        assert_ne!(client, 0);
        // SAFETY: a readable local.
        let watch = unsafe { chord(client, &Chord { buttons: LB | RB, hold_ms: 0, guard_ms: 0 }) };
        // SAFETY: null is allowed.
        assert_eq!(unsafe { chord(client, std::ptr::null()) }, 0);
        hold(client, A, 0, 500);
        let mut pads = [Some(pad(0, 0.0)), None, None, None];
        exchange(&mut pads);
        let mut pads = [Some(pad(A | B | LB | RB, 0.75)), None, None, None];
        exchange(&mut pads);
        assert_eq!(pads[0].map(|p| p.buttons), Some(B));
        assert_eq!(fired(watch), 1);
        let mut read = Pad::default();
        // SAFETY: a writable local.
        assert_eq!(unsafe { state(ANY, &mut read) }, 1);
        assert_eq!(read.buttons, A | B | LB | RB, "the reading is before the hold");
        // SAFETY: null is allowed.
        assert_eq!(unsafe { state(0, std::ptr::null_mut()) }, 1);
        // SAFETY: a readable local.
        unsafe { feed(client, 1, &Pad { buttons: UP, ..Pad::default() }, 0, 500) };
        let mut pads = [Some(pad(0, 0.0)), None, None, None];
        exchange(&mut pads);
        assert_eq!(pads[1].map(|p| p.buttons), Some(UP));

        unchord(watch);
        close(client);
        let mut pads = [Some(pad(A | LB | RB, 0.75)), None, None, None];
        exchange(&mut pads);
        assert_eq!(pads, [Some(pad(A | LB | RB, 0.75)), None, None, None], "closed: nothing held or fed");
        let mut none = [None; PADS];
        exchange(&mut none);
        // SAFETY: a writable local.
        assert_eq!(unsafe { state(ANY, &mut read) }, 0);
        assert_eq!(read, Pad::default());
    }
}

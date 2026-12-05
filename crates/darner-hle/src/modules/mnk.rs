use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, MENU, PadState, RIGHT, RIGHT_SHOULDER,
    RIGHT_STICK, UP, VIEW, X, Y,
};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use darner_core::pad::PadControl;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    UI::{Input::KeyboardAndMouse::GetAsyncKeyState, WindowsAndMessaging as wm},
};

/// Whether `vk` names a mouse button (`Mouse1`…`Mouse5` are the Windows
/// virtual-key codes 1, 2, 4, 5 and 6).
fn is_mouse_button(vk: u8) -> bool {
    matches!(vk, 1..=6)
}

/// The mouse buttons the window's message loop has seen down, one bit per
/// key code: `WM_*BUTTONDOWN` sets a bit, `WM_*BUTTONUP` clears it. Written
/// on the title's thread (the one that pumps), read by the 8 ms poll on the
/// worker: a press the poll could race with is still seen, and the release
/// is the real `WM_*BUTTONUP` rather than a queue's read progress.
static LATCHED: AtomicU32 = AtomicU32::new(0);

fn latched(vk: u8) -> bool {
    LATCHED.load(Relaxed) & (1 << vk) != 0
}

/// Forgets every button: the focus is gone, so no `WM_*BUTTONUP` is coming.
pub(crate) fn forget_buttons() {
    LATCHED.store(0, Relaxed);
}

/// Records a mouse message from the window's loop (`message`, `wparam` as
/// the hook takes them), for [`latched`]. Returns whether it was a button
/// message at all.
pub(crate) fn note_button(message: u32, wparam: usize) -> bool {
    let (vk, held) = match message {
        wm::WM_LBUTTONDOWN => (1u8, true),
        wm::WM_LBUTTONUP => (1u8, false),
        wm::WM_RBUTTONDOWN => (2, true),
        wm::WM_RBUTTONUP => (2, false),
        wm::WM_MBUTTONDOWN => (4, true),
        wm::WM_MBUTTONUP => (4, false),
        // `wparam`'s high word: XBUTTON1 is Mouse4, XBUTTON2 is Mouse5.
        wm::WM_XBUTTONDOWN | wm::WM_XBUTTONUP => {
            let which = ((wparam >> 16) & 0xffff) as u16;
            (if which == 2 { 6 } else { 5 }, message == wm::WM_XBUTTONDOWN)
        }
        _ => return false,
    };
    if held {
        LATCHED.fetch_or(1 << vk, Relaxed);
    } else {
        LATCHED.fetch_and(!(1 << vk), Relaxed);
    }
    true
}
const BUTTONS: &[(&str, u32)] = &[
    ("A", A),
    ("B", B),
    ("X", X),
    ("Y", Y),
    ("LB", LEFT_SHOULDER),
    ("RB", RIGHT_SHOULDER),
    ("LS", LEFT_STICK),
    ("RS", RIGHT_STICK),
    ("Menu", MENU),
    ("View", VIEW),
    ("DpadUp", UP),
    ("DpadDown", DOWN),
    ("DpadLeft", LEFT),
    ("DpadRight", RIGHT),
];
/// The triggers, the left stick's four ways and the right stick's (look). The look keys
/// let `DARNER_BINDINGS_ONLY=1` push the right stick from keys, beside the mouse (car jack
/// and fishing need it pushed and held).
const AXES: [&str; 10] =
    ["LT", "RT", "MoveLeft", "MoveRight", "MoveDown", "MoveUp", "LookLeft", "LookRight", "LookDown", "LookUp"];

/// Optional driver-seat overrides in `bindings.ini` (opt-in; inactive unless configured):
/// - `DriverHorn`: extra horn/nitrous key (`LS`)
/// - `DriverHeadlights`: dedicated 80 ms short-press pulse (`B`) that never triggers duck
/// - `DriverDuck`: dedicated duck/dodge key (`B`), governed by `DriverDuckMode` (`toggle` / `hold`)
const DRIVER_KEYS: [&str; 3] = ["DriverHorn", "DriverHeadlights", "DriverDuck"];

/// Optional aircraft-pilot overrides in `bindings.ini` (opt-in; stock flight layout stays
/// unchanged unless at least one `Flight*` key is configured).
const FLIGHT_KEYS: [&str; 10] = [
    "FlightPitchDown",
    "FlightPitchUp",
    "FlightYawLeft",
    "FlightYawRight",
    "FlightRollLeft",
    "FlightRollRight",
    "FlightThrottleUp",
    "FlightThrottleDown",
    "FlightFire",
    "FlightGear",
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DuckMode {
    #[default]
    Toggle,
    Hold,
}

/// A single PC key (or comma-separated keys) mapped to a multi-input gamepad chord, e.g.
/// `LS+RS = CapsLock` or `LT+DpadLeft = E`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ChordBinding {
    keys: Vec<u8>,
    buttons: u32,
    lt: bool,
    rt: bool,
    /// Lead-in delay (ms) so aiming (`LT`) finishes entering aiming state before the paired
    /// action button fires when the player wasn't already holding RMB.
    aim_lead_ms: u64,
    /// Minimum duration (ms) the paired action button stays held after lead-in.
    action_min_ms: u64,
}

#[derive(Default, Clone, Copy)]
struct ChordSlot {
    was_down: bool,
    started_ms: Option<u64>,
    started_while_aiming: bool,
}

#[derive(Default)]
struct DriverState {
    headlights_was_down: bool,
    headlights_until_ms: Option<u64>,
    duck_was_down: bool,
    duck_latched: bool,
    duck_started_ms: Option<u64>,
    duck_release_pending: bool,
    duck_hold_until_ms: Option<u64>,
}

impl DriverState {
    fn clear(&mut self) {
        *self = Self::default();
    }

    fn step(
        &mut self,
        now_ms: u64,
        active: bool,
        horn_down: bool,
        headlights_down: bool,
        duck_down: bool,
        duck_mode: DuckMode,
        exit_down: bool,
    ) -> u32 {
        if !active {
            self.clear();
            return 0;
        }
        let mut buttons = 0u32;
        if horn_down {
            buttons |= LEFT_STICK;
        }
        if exit_down {
            self.duck_latched = false;
            self.duck_release_pending = false;
            self.duck_started_ms = None;
            self.duck_hold_until_ms = None;
        }

        // Dedicated short-press headlights pulse (80 ms, never triggers duck).
        if headlights_down && !self.headlights_was_down {
            self.duck_latched = false;
            self.duck_release_pending = false;
            self.duck_started_ms = None;
            self.duck_hold_until_ms = None;
            self.headlights_until_ms = Some(now_ms.saturating_add(80));
        }
        self.headlights_was_down = headlights_down;
        if let Some(until) = self.headlights_until_ms {
            if now_ms < until {
                buttons |= B;
            } else {
                self.headlights_until_ms = None;
            }
        }

        // Dedicated driver duck (toggle or hold, >= 420 ms floor so it never flashes headlights).
        let duck_rising = duck_down && !self.duck_was_down;
        self.duck_was_down = duck_down;
        match duck_mode {
            DuckMode::Toggle => {
                if duck_rising {
                    if self.duck_latched && !self.duck_release_pending {
                        self.duck_release_pending = true;
                    } else {
                        self.duck_latched = true;
                        self.duck_release_pending = false;
                        self.duck_started_ms = Some(now_ms);
                    }
                }
                if self.duck_latched {
                    let held_long_enough = self
                        .duck_started_ms
                        .is_none_or(|start| now_ms.saturating_sub(start) >= 420);
                    if self.duck_release_pending && held_long_enough {
                        self.duck_latched = false;
                        self.duck_release_pending = false;
                        self.duck_started_ms = None;
                    } else {
                        buttons |= B;
                    }
                }
            }
            DuckMode::Hold => {
                if duck_rising {
                    self.duck_hold_until_ms = Some(now_ms.saturating_add(420));
                }
                let floor_active = self
                    .duck_hold_until_ms
                    .is_some_and(|until| now_ms < until);
                if duck_down || floor_active {
                    buttons |= B;
                } else {
                    self.duck_hold_until_ms = None;
                }
            }
        }

        buttons
    }
}

#[derive(Default)]
struct ExtensionState {
    slots: Vec<ChordSlot>,
    driver: DriverState,
}

impl ExtensionState {
    fn clear(&mut self) {
        for slot in &mut self.slots {
            *slot = ChordSlot::default();
        }
        self.driver.clear();
    }

    fn step_chords(
        &mut self,
        chords: &[ChordBinding],
        now_ms: u64,
        seat: super::VehicleSeat,
        allow_chords: bool,
        already_aiming: bool,
        is_held: impl Fn(u8) -> bool,
    ) -> (u32, f32, f32) {
        if self.slots.len() != chords.len() {
            self.slots.resize(chords.len(), ChordSlot::default());
        }
        if !allow_chords {
            for slot in &mut self.slots {
                *slot = ChordSlot::default();
            }
            return (0, 0.0, 0.0);
        }
        let mut buttons = 0u32;
        let mut lt = 0.0f32;
        let mut rt = 0.0f32;
        for (slot, chord) in self.slots.iter_mut().zip(chords.iter()) {
            let allowed_in_seat = seat != super::VehicleSeat::AircraftPilot
                && !(chord.lt && seat == super::VehicleSeat::Driver);
            if !allowed_in_seat {
                *slot = ChordSlot::default();
                continue;
            }
            let physical_down = chord.keys.iter().any(|&vk| is_held(vk));
            if physical_down && !slot.was_down {
                slot.started_ms = Some(now_ms);
                slot.started_while_aiming = already_aiming;
            }
            slot.was_down = physical_down;
            let Some(start) = slot.started_ms else {
                continue;
            };
            let elapsed = now_ms.saturating_sub(start);
            let lead = if chord.lt && !slot.started_while_aiming {
                chord.aim_lead_ms
            } else {
                0
            };
            let min_total = lead.saturating_add(chord.action_min_ms);
            if !physical_down && elapsed >= min_total {
                slot.started_ms = None;
                continue;
            }
            if chord.lt {
                lt = 1.0;
            }
            if chord.rt {
                rt = 1.0;
            }
            if elapsed >= lead {
                buttons |= chord.buttons;
            }
        }
        (buttons, lt, rt)
    }
}

fn extension_state() -> std::sync::MutexGuard<'static, ExtensionState> {
    static STATE: OnceLock<Mutex<ExtensionState>> = OnceLock::new();
    STATE
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// The mouse wheel as two pseudo virtual keys. Real keyboards have no VK 0x0E or 0x0F (both
/// unassigned, above the mouse buttons 0x01-0x06), so they cannot collide with a key.
const WHEEL_UP: u8 = 0x0E;
const WHEEL_DOWN: u8 = 0x0F;
/// One wheel notch, as `WM_MOUSEWHEEL` counts (`WHEEL_DELTA`).
const WHEEL_DELTA: i32 = 120;
/// A notch presses its pseudo key this long, then lets go for `WHEEL_GAP_MS`: a few polls of
/// a title that reads the pad once a frame, so a press is not missed, and notches queued
/// behind each other are separate presses.
const WHEEL_PULSE_MS: u64 = 70;
const WHEEL_GAP_MS: u64 = 40;
/// Notches waiting to be pressed, at most: a wild spin is not played back for seconds.
const WHEEL_QUEUE_MAX: usize = 16;

/// Turns wheel deltas into key presses. A wheel has no held state, so each whole notch is one
/// short press of its pseudo key, played one after another.
#[derive(Default)]
struct Wheel {
    /// Delta short of a whole notch (smooth-scroll wheels and touchpads send fractions).
    rest: i32,
    queue: std::collections::VecDeque<u8>,
    /// The key being pressed, and until when (ms).
    now: Option<(u8, u64)>,
    /// No new press before this time (ms).
    free_at: u64,
}

impl Wheel {
    /// Takes a wheel delta (positive: away from the user, up) and queues the notches it completes.
    /// A turn the other way drops what was left of the first.
    fn scroll(&mut self, delta: i32) {
        if delta != 0 && self.rest != 0 && (delta < 0) != (self.rest < 0) {
            self.rest = 0;
        }
        self.rest = self.rest.saturating_add(delta);
        let key = if self.rest > 0 { WHEEL_UP } else { WHEEL_DOWN };
        let n = (self.rest / WHEEL_DELTA).unsigned_abs() as usize;
        self.rest %= WHEEL_DELTA;
        for _ in 0..n {
            if self.queue.len() < WHEEL_QUEUE_MAX {
                self.queue.push_back(key);
            }
        }
    }

    /// The pseudo key pressed at time `ms` (rising), if any.
    fn poll(&mut self, ms: u64) -> Option<u8> {
        if let Some((key, until)) = self.now {
            if ms < until {
                return Some(key);
            }
            self.now = None;
            self.free_at = until + WHEEL_GAP_MS;
        }
        if ms >= self.free_at
            && let Some(key) = self.queue.pop_front()
        {
            self.now = Some((key, ms + WHEEL_PULSE_MS));
            return Some(key);
        }
        None
    }
}

fn wheel() -> std::sync::MutexGuard<'static, Wheel> {
    static WHEEL: OnceLock<Mutex<Wheel>> = OnceLock::new();
    WHEEL
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// A `WM_MOUSEWHEEL` delta from the window procedure. Only counted while mouse and keyboard
/// are on, the game window has the focus and F1 is closed.
pub(crate) fn wheel_scroll(hwnd: HWND, delta: i32) {
    if enabled()
        && !darner_gpu::SETTINGS_MENU_OPEN.load(Relaxed)
        && unsafe { wm::GetForegroundWindow() } == hwnd
    {
        wheel().scroll(delta);
    }
}

struct Bindings {
    buttons: Vec<(u8, u32)>,
    axes: [Vec<u8>; 10],
    chords: Vec<ChordBinding>,
    driver: [Vec<u8>; 3],
    driver_duck_mode: DuckMode,
    flight: [Vec<u8>; 10],
    sensitivity: f32,
}

impl Bindings {
    fn has_driver_overrides(&self) -> bool {
        self.driver.iter().any(|k| !k.is_empty())
    }

    fn has_flight_overrides(&self) -> bool {
        self.flight.iter().any(|k| !k.is_empty())
    }

    fn has_explicit_wheel(&self) -> bool {
        let is_wheel = |vk: &u8| matches!(*vk, WHEEL_UP | WHEEL_DOWN);
        self.buttons.iter().any(|(vk, _)| is_wheel(vk))
            || self.axes.iter().any(|ks| ks.iter().any(is_wheel))
            || self.chords.iter().any(|c| c.keys.iter().any(is_wheel))
    }
}

fn parse_chord_target(out: &str) -> Option<(u32, bool, bool)> {
    let mut buttons = 0u32;
    let mut lt = false;
    let mut rt = false;
    let mut count = 0usize;
    for part in out.split('+') {
        let part = part.trim();
        if part.is_empty() {
            return None;
        }
        if part.eq_ignore_ascii_case("LT") {
            lt = true;
        } else if part.eq_ignore_ascii_case("RT") {
            rt = true;
        } else if let Some((_, bit)) = BUTTONS
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(part))
        {
            buttons |= *bit;
        } else {
            return None;
        }
        count += 1;
    }
    (count >= 2).then_some((buttons, lt, rt))
}

fn key(name: &str) -> Option<u8> {
    let name = name.trim().to_ascii_uppercase();
    if name.len() == 1 && name.as_bytes()[0].is_ascii_alphanumeric() {
        return Some(name.as_bytes()[0]);
    }
    if let Some(hex) = name.strip_prefix("0X") {
        return u8::from_str_radix(hex, 16)
            .ok()
            .filter(|v| *v > 0 && *v < 255);
    }
    Some(match name.as_str() {
        "MOUSE1" => 1,
        "MOUSE2" => 2,
        "MOUSE3" => 4,
        "MOUSE4" => 5,
        "MOUSE5" => 6,
        "WHEELUP" => WHEEL_UP,
        "WHEELDOWN" => WHEEL_DOWN,
        "BACKSPACE" => 8,
        "TAB" => 9,
        "ENTER" => 13,
        "SHIFT" => 16,
        "CTRL" => 17,
        "ALT" => 18,
        "CAPSLOCK" | "CAPS" => 0x14,
        "ESC" => 27,
        "SPACE" => 32,
        "LEFT" => 37,
        "UP" => 38,
        "RIGHT" => 39,
        "DOWN" => 40,
        _ => return None,
    })
}

fn parse(file: &str) -> Result<Bindings, String> {
    let mut b = Bindings {
        buttons: Vec::new(),
        axes: Default::default(),
        chords: Vec::new(),
        driver: Default::default(),
        driver_duck_mode: DuckMode::Toggle,
        flight: Default::default(),
        sensitivity: 0.045,
    };
    for (i, line) in file.lines().enumerate() {
        let line = line.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let err = || format!("Invalid binding on line {}: {}", i + 1, line);
        let (out, input) = line.split_once('=').ok_or_else(err)?;
        let out = out.trim();
        if out.eq_ignore_ascii_case("Sensitivity") {
            b.sensitivity = input
                .trim()
                .parse::<f32>()
                .ok()
                .filter(|s| s.is_finite() && *s > 0.0)
                .ok_or_else(err)?;
            continue;
        }
        if out.eq_ignore_ascii_case("DriverDuckMode") {
            b.driver_duck_mode = match input.trim().to_ascii_lowercase().as_str() {
                "toggle" => DuckMode::Toggle,
                "hold" => DuckMode::Hold,
                _ => return Err(err()),
            };
            continue;
        }
        let keys = input
            .split(',')
            .map(|k| key(k).ok_or_else(err))
            .collect::<Result<Vec<_>, _>>()?;
        if let Some((_, bit)) = BUTTONS
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(out))
        {
            b.buttons.extend(keys.into_iter().map(|k| (k, *bit)));
        } else if let Some(index) = AXES.iter().position(|s| s.eq_ignore_ascii_case(out)) {
            b.axes[index].extend(keys);
        } else if let Some(index) = DRIVER_KEYS.iter().position(|s| s.eq_ignore_ascii_case(out)) {
            b.driver[index].extend(keys);
        } else if let Some(index) = FLIGHT_KEYS.iter().position(|s| s.eq_ignore_ascii_case(out)) {
            b.flight[index].extend(keys);
        } else if out.contains('+') {
            let (buttons, lt, rt) = parse_chord_target(out).ok_or_else(err)?;
            let aim_lead_ms = if lt && buttons != 0 { 220 } else { 0 };
            let action_min_ms = if lt && (buttons & RIGHT_SHOULDER) != 0 {
                650
            } else if lt && buttons != 0 {
                150
            } else {
                0
            };
            b.chords.push(ChordBinding {
                keys,
                buttons,
                lt,
                rt,
                aim_lead_ms,
                action_min_ms,
            });
        } else {
            return Err(err());
        }
    }
    Ok(b)
}

fn load() -> Option<Bindings> {
    let file = std::env::var_os("DARNER_MNK_BINDINGS")?;
    match std::fs::read_to_string(file)
        .map_err(|e| e.to_string())
        .and_then(|s| parse(&s))
    {
        Ok(b) => Some(b),
        Err(e) => {
            eprintln!("Mouse and keyboard disabled: {e}");
            None
        }
    }
}

/// The keys bound to each gamepad control, first choice first, for the keyboard prompts
/// (`darner_game::prompts::use_bound_keys`); `None` while mouse and keyboard is off. The right
/// stick is the mouse, so it has none.
pub(crate) fn prompt_keys() -> Option<Vec<(PadControl, Vec<u8>)>> {
    config().map(|b| bound_controls(&b))
}

/// [`prompt_keys`] for one set of bindings.
fn bound_controls(b: &Bindings) -> Vec<(PadControl, Vec<u8>)> {
    const BUTTON_CONTROLS: [(u32, PadControl); 14] = [
        (A, PadControl::A),
        (B, PadControl::B),
        (X, PadControl::X),
        (Y, PadControl::Y),
        (LEFT_SHOULDER, PadControl::LeftShoulder),
        (RIGHT_SHOULDER, PadControl::RightShoulder),
        (LEFT_STICK, PadControl::LeftStick),
        (RIGHT_STICK, PadControl::RightStick),
        (MENU, PadControl::Menu),
        (VIEW, PadControl::View),
        (UP, PadControl::Up),
        (DOWN, PadControl::Down),
        (LEFT, PadControl::Left),
        (RIGHT, PadControl::Right),
    ];
    // In `AXES`' order.
    const AXIS_CONTROLS: [PadControl; 10] = [
        PadControl::LeftTrigger,
        PadControl::RightTrigger,
        PadControl::LeftStickLeft,
        PadControl::LeftStickRight,
        PadControl::LeftStickDown,
        PadControl::LeftStickUp,
        PadControl::RightStickLeft,
        PadControl::RightStickRight,
        PadControl::RightStickDown,
        PadControl::RightStickUp,
    ];
    let buttons = BUTTON_CONTROLS.iter().map(|&(bit, control)| {
        let keys = b.buttons.iter().filter(|&&(_, on)| on == bit).map(|&(key, _)| key);
        (control, keys.collect())
    });
    // A look way with no key stays the mouse's in the prompts, as before the look keys.
    let axes = AXIS_CONTROLS
        .iter()
        .zip(&b.axes)
        .enumerate()
        .filter(|(i, (_, keys))| *i < 6 || !keys.is_empty())
        .map(|(_, (&control, keys))| (control, keys.clone()));
    buttons.chain(axes).collect()
}

/// The bindings, read again each time F1's KEY BINDINGS wrote the file
/// (`darner_gpu::MNK_BINDINGS_CHANGED`); a file that no longer reads keeps the last ones.
fn config() -> Option<Arc<Bindings>> {
    static CONFIG: Mutex<(u32, Option<Option<Arc<Bindings>>>)> = Mutex::new((0, None));
    let changed = darner_gpu::MNK_BINDINGS_CHANGED.load(Relaxed);
    let mut c = CONFIG.lock().unwrap_or_else(|e| e.into_inner());
    refresh(&mut c, changed, load)
}

/// [`config`]'s rule: `state` is the write count last read at and what was read (`None`: not
/// yet). The file is read the first time, then again whenever the count moved since, also
/// after a file that did not read: a typo in `bindings.ini` turned mouse and keyboard off at
/// the start, and KEY BINDINGS, which writes the line picked over it ("USED AT ONCE"), was
/// never read again until a restart. A file that no longer reads keeps the last bindings.
fn refresh<B>(state: &mut (u32, Option<Option<Arc<B>>>), changed: u32, load: impl FnOnce() -> Option<B>) -> Option<Arc<B>> {
    match &state.1 {
        None => *state = (changed, Some(load().map(Arc::new))),
        Some(_) if state.0 != changed => {
            state.0 = changed;
            if let Some(b) = load() {
                state.1 = Some(Some(Arc::new(b)));
            }
        }
        _ => {}
    }
    state.1.clone().flatten()
}

/// The keys `bindings.ini` binds to gamepad buttons, as (virtual key, button), for the
/// native mouse path's stand-in pad (`gameinput::fallback_for_seat`); `None` while mouse
/// and keyboard is off or the file does not read. That path used only its own table, so
/// the shipped `Y = F` (get in a vehicle) did nothing: F was the left stick's click there
/// and the Y key the Y button (user report, v2026.11.30.01).
pub(crate) fn bound_buttons() -> Option<Vec<(u8, u32)>> {
    config().map(|b| b.buttons.clone())
}

/// The keys `bindings.ini` binds to the triggers and the left stick, in `AXES`' order (LT, RT,
/// MoveLeft, MoveRight, MoveDown, MoveUp), for the native mouse path with
/// `DARNER_BINDINGS_ONLY=1`; `None` while mouse and keyboard is off.
pub(crate) fn bound_axes() -> Option<[Vec<u8>; 10]> {
    config().map(|b| b.axes.clone())
}

pub(crate) fn enabled() -> bool {
    config().is_some()
}

#[derive(Default)]
struct Mouse {
    window: usize,
    velocity: [f32; 2],
    stick: [f32; 2],
    last: Option<Instant>,
    last_motion: Option<Instant>,
    centered: bool,
}
fn mouse() -> std::sync::MutexGuard<'static, Mouse> {
    static STATE: OnceLock<Mutex<Mouse>> = OnceLock::new();
    STATE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

// Sample cursor displacement on the input polling thread, independently of frame delivery.
fn recenter(hwnd: HWND, centered: bool) -> Option<[i32; 2]> {
    if crate::modules::lifecycle::mouse_dragging() {
        return None;
    }
    let mut rect = RECT::default();
    let mut cursor = POINT::default();
    unsafe {
        if wm::GetClientRect(hwnd, &mut rect) == 0 || rect.right <= 0 || rect.bottom <= 0 {
            return None;
        }
        let mut top_left = POINT { x: 0, y: 0 };
        let mut bottom_right = POINT {
            x: rect.right,
            y: rect.bottom,
        };
        if windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut top_left) == 0
            || windows_sys::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut bottom_right) == 0
            || wm::GetCursorPos(&mut cursor) == 0
            || wm::GetForegroundWindow() != hwnd
        {
            return None;
        }
        // Do not pull the cursor from the title bar or outside the client area
        // before mouse look is already centered.
        if !centered
            && (cursor.x < top_left.x
                || cursor.x >= bottom_right.x
                || cursor.y < top_left.y
                || cursor.y >= bottom_right.y)
        {
            return None;
        }
        let center = POINT {
            x: top_left.x + (bottom_right.x - top_left.x) / 2,
            y: top_left.y + (bottom_right.y - top_left.y) / 2,
        };
        let delta = [cursor.x - center.x, cursor.y - center.y];
        if delta != [0, 0] && wm::SetCursorPos(center.x, center.y) == 0 {
            return None;
        }
        Some(delta)
    }
}

impl Mouse {
    fn update_look(&mut self, delta: [i32; 2], now: Instant, elapsed: Duration, sensitivity: f32) {
        if delta != [0, 0] {
            self.last_motion = Some(now);
        }
        if self
            .last_motion
            .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(40))
        {
            self.velocity = [0.0; 2];
            self.stick = [0.0; 2];
            return;
        }
        let seconds = elapsed.as_secs_f32();
        let weight = 1.0 - (-seconds / 0.020).exp();
        // Filter velocity before limiting it. Clamping bursts first loses motion at low FPS.
        for (v, d) in self
            .velocity
            .iter_mut()
            .zip([delta[0] as f32, -(delta[1] as f32)])
        {
            let target = d * sensitivity * 0.008 / seconds;
            *v += weight * (target - *v);
        }
        let length = self.velocity[0].hypot(self.velocity[1]);
        if length <= 0.001 {
            self.stick = [0.0; 2];
        } else {
            // Map small movements beyond the controller dead zone, retaining direction.
            let gain = (0.24 + 0.76 * length.min(1.0)) / length;
            self.stick = self.velocity.map(|v| v * gain);
        }
    }
}
pub(super) fn sample() -> Option<PadState> {
    let b = config()?;
    let mut m = mouse();
    // F1 open or window being dragged/resized: leave the cursor free.
    if darner_gpu::SETTINGS_MENU_OPEN.load(Relaxed) || crate::modules::lifecycle::mouse_dragging() {
        *m = Mouse::default();
        *wheel() = Wheel::default();
        return Some(PadState::default());
    }
    let hwnd = unsafe { wm::GetForegroundWindow() };
    let mut pid = 0;
    unsafe { wm::GetWindowThreadProcessId(hwnd, &mut pid) };
    if hwnd.is_null() || pid != std::process::id() {
        *m = Mouse::default();
        *wheel() = Wheel::default();
        return Some(PadState::default());
    }
    if m.window != hwnd as usize {
        *m = Mouse {
            window: hwnd as usize,
            ..Default::default()
        };
    }
    let now = Instant::now();
    let elapsed = m
        .last
        .map_or(Duration::from_millis(8), |last| now.duration_since(last));
    if elapsed >= Duration::from_millis(8) {
        let displacement = recenter(hwnd, m.centered);
        let delta = if m.centered {
            displacement.unwrap_or_default()
        } else {
            [0, 0]
        };
        m.centered = displacement.is_some();
        m.update_look(delta, now, elapsed, b.sensitivity);
        m.last = Some(now);
    }
    static START: OnceLock<Instant> = OnceLock::new();
    let ms = now.duration_since(*START.get_or_init(|| now)).as_millis() as u64;
    let wheel_key = wheel().poll(ms);
    // Mouse buttons: the message pump's own record of them, beside the
    // asynchronous read. The poll runs on a worker that reads no messages,
    // so a queue-based read there proves nothing; the pump runs on the
    // title's thread and sees every down and up, so a press the 8 ms poll
    // races with is not lost and two triggers can be held at once.
    // Keyboard bindings keep the single read they had.
    // The letters the stand-in pad reads by their place (`darner_core::pad::LETTER_POSITIONS`)
    // count by their place here too, in the game window's layout: with the letter as the
    // layout prints it, forward on AZERTY was the key marked W, in the bottom row.
    let layout = {
        let thread = unsafe { wm::GetWindowThreadProcessId(hwnd, std::ptr::null_mut()) };
        unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyboardLayout(thread) }
    };
    let held = |vk: u8| match vk {
        WHEEL_UP | WHEEL_DOWN => wheel_key == Some(vk),
        _ => {
            let vk = darner_core::pad::letter_in_layout(vk, |scan| unsafe {
                use windows_sys::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VSC_TO_VK, MapVirtualKeyExW};
                MapVirtualKeyExW(scan, MAPVK_VSC_TO_VK, layout)
            });
            let down = (unsafe { GetAsyncKeyState(vk.into()) }) < 0;
            if is_mouse_button(vk) { down || latched(vk) } else { down }
        }
    };
    let axes = b
        .axes
        .each_ref()
        .map(|keys| u8::from(keys.iter().copied().any(held)) as f32);
    Some(PadState {
        buttons: b
            .buttons
            .iter()
            .filter(|(vk, _)| held(*vk))
            .fold(0, |v, (_, bit)| v | bit),
        left_trigger: axes[0],
        right_trigger: axes[1],
        left_x: axes[3] - axes[2],
        left_y: axes[5] - axes[4],
        // The look keys over the mouse while one is held.
        right_x: look(axes[7] - axes[6], m.stick[0]),
        right_y: look(axes[9] - axes[8], m.stick[1]),
    })
}

/// The right stick from the look keys (`keys`, -1 to 1) and the mouse: the keys while one is
/// held, the mouse otherwise.
fn look(keys: f32, mouse: f32) -> f32 {
    if keys != 0.0 { keys } else { mouse }
}

/// Whether `bindings.ini` defines any custom `Flight*` aircraft-pilot overrides.
pub(super) fn has_flight_overrides() -> bool {
    config().is_some_and(|b| b.has_flight_overrides())
}

/// Whether `Mouse1` is bound to `FlightFire` when custom `Flight*` overrides are active.
pub(super) fn aircraft_lmb_fires() -> bool {
    config().is_some_and(|b| b.flight[8].contains(&1))
}

fn apply_native_extensions_from(
    b: &Bindings,
    pad: &mut PadState,
    keys: &[super::KeyState],
    seat: super::VehicleSeat,
    allow_mouse_buttons: bool,
    allow_chords: bool,
    wheel_key: Option<u8>,
    now_ms: u64,
    ext: &mut ExtensionState,
    mouse_down: impl Fn(u8) -> bool,
) {
    let held_key = |vk: u8, skip_primary_mouse: bool| -> bool {
        match vk {
            WHEEL_UP | WHEEL_DOWN => wheel_key == Some(vk),
            1 | 2 | 4 => !skip_primary_mouse && allow_mouse_buttons && mouse_down(vk),
            5 | 6 => allow_mouse_buttons && mouse_down(vk),
            _ => keys
                .iter()
                .any(|k| super::pad_key(k) == vk || super::same_key(vk, k.virtual_key)),
        }
    };

    // Opt-in dedicated AircraftPilot layout when `Flight*` keys are configured in `bindings.ini`.
    if seat == super::VehicleSeat::AircraftPilot && b.has_flight_overrides() {
        ext.clear();
        let flight_held = |index: usize, skip_lmb: bool| -> bool {
            b.flight[index]
                .iter()
                .any(|&vk| held_key(vk, skip_lmb && vk == 1))
        };
        let pitch_down = if flight_held(0, false) { 1.0 } else { 0.0 };
        let pitch_up = if flight_held(1, false) { 1.0 } else { 0.0 };
        let yaw_left = flight_held(2, false);
        let yaw_right = flight_held(3, false);
        let roll_left = if flight_held(4, false) { 1.0 } else { 0.0 };
        let roll_right = if flight_held(5, false) { 1.0 } else { 0.0 };
        let throttle_up = if flight_held(6, false) { 1.0 } else { 0.0 };
        let throttle_down = if flight_held(7, false) { 1.0 } else { 0.0 };
        let fire = flight_held(8, true);
        let gear = flight_held(9, false);

        let keep_mask = Y | LEFT_SHOULDER | MENU | VIEW | UP | DOWN | LEFT | RIGHT | RIGHT_STICK;
        let mut buttons = pad.buttons & keep_mask;
        // Keep Enter (A) / Backspace (B) for in-flight phone prompts.
        if keys.iter().any(|k| super::same_key(13, k.virtual_key)) {
            buttons |= A;
        }
        if keys.iter().any(|k| super::same_key(8, k.virtual_key)) {
            buttons |= B;
        }
        if yaw_left {
            buttons |= X;
        }
        if yaw_right {
            buttons |= B;
        }
        if fire {
            buttons |= RIGHT_SHOULDER;
        }
        if gear {
            buttons |= LEFT_STICK;
        }

        pad.buttons = buttons;
        pad.left_trigger = throttle_down;
        pad.right_trigger = throttle_up;
        pad.left_x = roll_right - roll_left;
        pad.left_y = pitch_down - pitch_up;
        return;
    }

    // Opt-in dedicated driver-seat overrides (`DriverHorn`, `DriverHeadlights`, `DriverDuck`).
    let in_driver = seat == super::VehicleSeat::Driver;
    if b.has_driver_overrides() {
        let headlights_keys = &b.driver[1];
        let duck_keys = &b.driver[2];
        if in_driver && allow_chords && (!headlights_keys.is_empty() || !duck_keys.is_empty()) {
            // Suppress raw `B` if it came only from a key now owned by DriverHeadlights/DriverDuck.
            let other_b_down = b.buttons.iter().any(|&(vk, bit)| {
                bit == B
                    && !headlights_keys.contains(&vk)
                    && !duck_keys.contains(&vk)
                    && held_key(vk, false)
            });
            if !other_b_down {
                pad.buttons &= !B;
            }
        }
        let horn_down = b.driver[0].iter().any(|&vk| held_key(vk, false));
        let headlights_down = headlights_keys.iter().any(|&vk| held_key(vk, false));
        let duck_down = duck_keys.iter().any(|&vk| held_key(vk, false));
        let exit_down = (pad.buttons & Y) != 0;
        pad.buttons |= ext.driver.step(
            now_ms,
            in_driver && allow_chords,
            horn_down,
            headlights_down,
            duck_down,
            b.driver_duck_mode,
            exit_down,
        );
    } else {
        ext.driver.clear();
    }

    // Opt-in multi-input chords (`LS+RS = CapsLock`, `LT+DpadLeft = E`, etc.).
    let already_aiming =
        !in_driver && (pad.left_trigger > 0.5 || (allow_mouse_buttons && mouse_down(2)));
    if !b.chords.is_empty() {
        let (chord_buttons, chord_lt, chord_rt) = ext.step_chords(
            &b.chords,
            now_ms,
            seat,
            allow_chords,
            already_aiming,
            |vk| held_key(vk, false),
        );
        pad.buttons |= chord_buttons;
        pad.left_trigger = pad.left_trigger.max(chord_lt);
        pad.right_trigger = pad.right_trigger.max(chord_rt);
    }

    // Aiming scope zoom on mouse wheel when WheelUp/WheelDown aren't explicitly bound elsewhere.
    if allow_mouse_buttons
        && already_aiming
        && !b.has_explicit_wheel()
        && let Some(wk) = wheel_key
    {
        if wk == WHEEL_UP {
            pad.buttons |= UP;
        } else if wk == WHEEL_DOWN {
            pad.buttons |= DOWN;
        }
    }
}

/// Applies optional `bindings.ini` extensions (chords, `Driver*` overrides, `Flight*` overrides,
/// and aiming mouse-wheel zoom) onto the native-mouse stand-in pad. No-op when not configured.
pub(super) fn apply_native_extensions(
    pad: &mut PadState,
    keys: &[super::KeyState],
    seat: super::VehicleSeat,
) {
    let Some(b) = config() else {
        return;
    };
    if darner_gpu::SETTINGS_MENU_OPEN.load(Relaxed) {
        *wheel() = Wheel::default();
        extension_state().clear();
        return;
    }
    static START: OnceLock<Instant> = OnceLock::new();
    let now = Instant::now();
    let ms = now.duration_since(*START.get_or_init(|| now)).as_millis() as u64;

    let hwnd = unsafe { wm::GetForegroundWindow() };
    let mut pid = 0;
    unsafe { wm::GetWindowThreadProcessId(hwnd, &mut pid) };
    if hwnd.is_null() || pid != std::process::id() {
        *wheel() = Wheel::default();
        extension_state().clear();
        return;
    }

    let in_menu = crate::mousehook::is_menu_or_paused();
    let map_active = crate::mousehook::is_map_active();
    let wheel_active = crate::mousehook::is_radial_wheel_active();
    let dragging = crate::modules::lifecycle::mouse_dragging();
    let allow_mouse_buttons = !in_menu && !map_active && !dragging;
    let allow_chords = allow_mouse_buttons && !wheel_active;

    let wheel_key = if allow_mouse_buttons && !wheel_active {
        wheel().poll(ms)
    } else {
        *wheel() = Wheel::default();
        None
    };
    let mouse_down = |vk: u8| unsafe { GetAsyncKeyState(vk.into()) < 0 } || latched(vk);
    let mut ext = extension_state();
    apply_native_extensions_from(
        &b,
        pad,
        keys,
        seat,
        allow_mouse_buttons,
        allow_chords,
        wheel_key,
        ms,
        &mut ext,
        mouse_down,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn prompts_name_the_bound_keys() {
        let b = parse("A = Shift, Enter\nRT = Mouse1\nMoveUp = W").unwrap();
        let keys = bound_controls(&b);
        let of = |control| keys.iter().find(|(c, _)| *c == control).map(|(_, k)| k.clone());
        assert_eq!(of(PadControl::A), Some(vec![16, 13]));
        assert_eq!(of(PadControl::RightTrigger), Some(vec![1]));
        assert_eq!(of(PadControl::LeftStickUp), Some(vec![b'W']));
        assert_eq!(of(PadControl::B), Some(vec![]));
        assert_eq!(of(PadControl::RightStickUp), None, "the mouse");
        let b = parse("LookUp = I").unwrap();
        let keys = bound_controls(&b);
        assert_eq!(keys.iter().find(|(c, _)| *c == PadControl::RightStickUp).map(|(_, k)| k.clone()), Some(vec![b'I']));
        assert_eq!(b.axes[9], [b'I']);
    }
    #[test]
    fn continuous_motion_and_release() {
        let mut m = Mouse::default();
        let start = Instant::now();
        let dt = Duration::from_millis(8);
        m.update_look([1, 0], start, dt, 0.135);
        assert!(m.stick[0] > 0.24);
        for i in 1..12 {
            m.update_look([20, -20], start + dt * i, dt, 0.135);
        }
        assert!((m.stick[0] - m.stick[1]).abs() < 0.001);
        assert!((m.stick[0].hypot(m.stick[1]) - 1.0).abs() < 0.001);
        m.update_look([0, 0], start + dt * 12, dt, 0.135);
        assert!(m.stick[0] > 0.0);
        m.update_look([0, 0], start + dt * 17, dt, 0.135);
        assert_eq!(m.stick, [0.0; 2]);
    }

    #[test]
    fn shipped_profile_maps_triggers_and_vehicle() {
        let b = parse(include_str!("../../../../bindings.ini")).unwrap();
        assert_eq!(b.axes[1], [1]);
        assert_eq!(b.axes[0], [2]);
        assert!(b.buttons.contains(&(b'F', Y)));
        assert!(parse("RT=NotAKey").is_err());
    }

    /// A file that did not read at the start is read again once KEY BINDINGS wrote it, not
    /// only one that did; without a write it is not read again, and a write that no longer
    /// reads keeps the last bindings.
    #[test]
    fn bindings_are_read_again_after_a_write_even_after_a_file_that_did_not_read() {
        let mut state = (0, None);
        assert!(refresh(&mut state, 0, || parse("RT = LeftClick").ok()).is_none(), "a typo: off");
        assert!(refresh(&mut state, 0, || -> Option<Bindings> { panic!("read again with no write") }).is_none());
        // KEY BINDINGS set the line: read again, and in use at once
        let fixed = refresh(&mut state, 1, || parse("RT = Mouse1").ok()).expect("read again after the write");
        assert_eq!(fixed.axes[1], [1]);
        // a later write that does not read keeps them
        let kept = refresh(&mut state, 2, || parse("RT = LeftClick").ok()).expect("the last bindings kept");
        assert_eq!(kept.axes[1], [1]);
        assert!(refresh(&mut state, 2, || -> Option<Bindings> { panic!("read again with no write") }).is_some());
    }

    #[test]
    fn wheel_names_parse_and_bind() {
        let b = parse(
            "DpadUp = Up, WheelUp
DpadDown = wheeldown",
        )
        .unwrap();
        assert!(b.buttons.contains(&(WHEEL_UP, UP)));
        assert!(b.buttons.contains(&(WHEEL_DOWN, DOWN)));
        assert!(b.buttons.contains(&(38, UP)));
        // No real key is 0x0E or 0x0F.
        assert!(key("0x0E").is_some_and(|v| v == WHEEL_UP));
    }

    #[test]
    fn wheel_notch_is_one_pulse_then_gap() {
        let mut w = Wheel::default();
        w.scroll(120);
        assert_eq!(w.poll(1000), Some(WHEEL_UP));
        assert_eq!(w.poll(1069), Some(WHEEL_UP));
        assert_eq!(w.poll(1070), None);
        w.scroll(-240);
        // Two queued notches are two presses, with a gap between.
        assert_eq!(w.poll(1080), None);
        assert_eq!(w.poll(1110), Some(WHEEL_DOWN));
        assert_eq!(w.poll(1179), Some(WHEEL_DOWN));
        assert_eq!(w.poll(1180), None);
        assert_eq!(w.poll(1219), None);
        assert_eq!(w.poll(1220), Some(WHEEL_DOWN));
        assert_eq!(w.poll(1290), None);
        assert_eq!(w.poll(2000), None);
    }

    #[test]
    fn wheel_fractions_add_up_and_reversal_drops_them() {
        let mut w = Wheel::default();
        w.scroll(60);
        assert_eq!(w.poll(0), None);
        w.scroll(60);
        assert_eq!(w.poll(0), Some(WHEEL_UP));
        let mut w = Wheel::default();
        w.scroll(100);
        w.scroll(-100);
        assert_eq!(w.poll(0), None);
        let mut w = Wheel::default();
        w.scroll(120 * 100);
        assert_eq!(w.queue.len(), WHEEL_QUEUE_MAX);
    }

    #[test]
    fn chords_and_capslock_and_aim_wheel_zoom_work() {
        use crate::mousehook::VehicleSeat;
        let mk_key = |virtual_key: u8, scan_code: u32| super::super::KeyState {
            virtual_key,
            scan_code,
            code_point: 0,
            dead_key: false,
        };
        let b = parse(
            "LS+RS = CapsLock
LT+DpadLeft = E
RT = Mouse1
LT = Mouse2",
        )
        .unwrap();
        assert_eq!(b.chords.len(), 2);
        let mut ext = ExtensionState::default();
        let caps = [mk_key(0x14, 0x3A)];
        let mut pad = PadState::default();
        apply_native_extensions_from(
            &b,
            &mut pad,
            &caps,
            VehicleSeat::None,
            true,
            true,
            None,
            1000,
            &mut ext,
            |_| false,
        );
        assert_eq!(pad.buttons, LEFT_STICK | RIGHT_STICK);

        // LT+DpadLeft while not aiming leads with LT for 220 ms before asserting DpadLeft.
        let e_key = [mk_key(b'E', 0x12)];
        let mut pad_lead = PadState::default();
        apply_native_extensions_from(
            &b,
            &mut pad_lead,
            &e_key,
            VehicleSeat::None,
            true,
            true,
            None,
            2000,
            &mut ext,
            |_| false,
        );
        assert_eq!(pad_lead.left_trigger, 1.0);
        assert_eq!(pad_lead.buttons & LEFT, 0);

        let mut pad_fire = PadState::default();
        apply_native_extensions_from(
            &b,
            &mut pad_fire,
            &e_key,
            VehicleSeat::None,
            true,
            true,
            None,
            2240,
            &mut ext,
            |_| false,
        );
        assert_eq!(pad_fire.left_trigger, 1.0);
        assert_ne!(pad_fire.buttons & LEFT, 0);

        // Aiming wheel zoom fires DpadUp / DpadDown when RMB is held and wheel isn't bound.
        let mut pad_zoom = PadState::default();
        apply_native_extensions_from(
            &b,
            &mut pad_zoom,
            &[],
            VehicleSeat::None,
            true,
            true,
            Some(WHEEL_UP),
            3000,
            &mut ext,
            |vk| vk == 2,
        );
        assert_ne!(pad_zoom.buttons & UP, 0);
    }

    #[test]
    fn opt_in_driver_overrides_separate_headlights_and_duck() {
        use crate::mousehook::VehicleSeat;
        let mk_key = |virtual_key: u8, scan_code: u32| super::super::KeyState {
            virtual_key,
            scan_code,
            code_point: 0,
            dead_key: false,
        };
        let b = parse(
            "B = C
DriverHorn = H
DriverHeadlights = Ctrl
DriverDuck = C
DriverDuckMode = toggle",
        )
        .unwrap();
        let mut ext = ExtensionState::default();
        let ctrl = [mk_key(0xA2, 0x1D)];
        // Headlights tap pulses B for 80 ms then clears cleanly.
        let mut p1 = PadState::default();
        apply_native_extensions_from(
            &b,
            &mut p1,
            &ctrl,
            VehicleSeat::Driver,
            true,
            true,
            None,
            1000,
            &mut ext,
            |_| false,
        );
        assert_ne!(p1.buttons & B, 0);
        let mut p2 = PadState::default();
        apply_native_extensions_from(
            &b,
            &mut p2,
            &ctrl,
            VehicleSeat::Driver,
            true,
            true,
            None,
            1090,
            &mut ext,
            |_| false,
        );
        assert_eq!(p2.buttons & B, 0);

        // DriverDuck toggle latches B until tapped again after 420 ms floor.
        let c_key = [mk_key(b'C', 0x2E)];
        let mut d1 = PadState { buttons: B, ..Default::default() };
        apply_native_extensions_from(
            &b,
            &mut d1,
            &c_key,
            VehicleSeat::Driver,
            true,
            true,
            None,
            2000,
            &mut ext,
            |_| false,
        );
        assert_ne!(d1.buttons & B, 0);
        let mut d2 = PadState::default();
        apply_native_extensions_from(
            &b,
            &mut d2,
            &[],
            VehicleSeat::Driver,
            true,
            true,
            None,
            2200,
            &mut ext,
            |_| false,
        );
        assert_ne!(d2.buttons & B, 0);
        // Second tap releases once 420 ms has passed.
        let mut d3 = PadState::default();
        apply_native_extensions_from(
            &b,
            &mut d3,
            &c_key,
            VehicleSeat::Driver,
            true,
            true,
            None,
            2500,
            &mut ext,
            |_| false,
        );
        assert_eq!(d3.buttons & B, 0);
    }

    #[test]
    fn opt_in_flight_overrides_only_activate_when_configured() {
        use crate::mousehook::VehicleSeat;
        let mk_key = |virtual_key: u8, scan_code: u32| super::super::KeyState {
            virtual_key,
            scan_code,
            code_point: 0,
            dead_key: false,
        };
        let stock = parse("MoveUp = W\nMoveDown = S").unwrap();
        assert!(!stock.has_flight_overrides());

        let custom = parse(
            "FlightPitchDown = W
FlightPitchUp = S
FlightYawLeft = A
FlightYawRight = D
FlightRollLeft = Q
FlightRollRight = E
FlightThrottleUp = Shift
FlightThrottleDown = Ctrl
FlightFire = Mouse1, Space
FlightGear = G",
        )
        .unwrap();
        assert!(custom.has_flight_overrides());
        assert!(custom.flight[8].contains(&1));

        let mut ext = ExtensionState::default();
        let keys = [
            mk_key(b'W', 0x11),
            mk_key(b'A', 0x1E),
            mk_key(b'E', 0x12),
            mk_key(0xA0, 0x2A),
            mk_key(0x20, 0x39),
            mk_key(b'G', 0x22),
        ];
        let mut pad = PadState::default();
        apply_native_extensions_from(
            &custom,
            &mut pad,
            &keys,
            VehicleSeat::AircraftPilot,
            true,
            true,
            None,
            1000,
            &mut ext,
            |_| false,
        );
        assert_eq!(pad.left_y, 1.0);
        assert_eq!(pad.left_x, 1.0);
        assert_eq!(pad.right_trigger, 1.0);
        assert_eq!(pad.left_trigger, 0.0);
        assert_eq!(pad.buttons, X | RIGHT_SHOULDER | LEFT_STICK);
    }
}

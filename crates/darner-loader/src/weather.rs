//! The weather fix: `DARNER_WEATHER=dynamic` repairs the title's own weather
//! code, so weather forced by missions and scripts is handed back and the
//! weather cycle runs again; `stock` (the default) leaves the title as shipped
//! (F1: SCREEN EFFECTS > WEATHER, read at the start).
//!
//! Ported from **larp-weather-fix** by sov87 (GPL-3.0-or-later,
//! https://github.com/sov87/larp-weather-fix, commit 4a675df, `rust/weather.rs`
//! and the build table in `rust/hooks_snippet.rs`), approved for Darner in
//! #863 (task F13). Credit: sov87 (larp-weather-fix); SAS for the larp port of
//! it (SAS CNF LARP LAUNCHER 1.3) and its player-lock rule. What was changed:
//! - The build table lives here, beside the hooks (the title build's offsets
//!   under our own names), and replaces `rebar`'s `classic` walk (ZiZc3's
//!   VI-Patch "Weather fix Classic", by way of CNF-Larp), which stopped
//!   following the cycle instead of repairing it.
//! - All of it or none: every site is compared before anything is written (the
//!   source placed whichever sites matched); a site that cannot be written
//!   puts back the ones written before it.
//! - Off unless asked for (the source was on by default, `LARP_WEATHER_FIX=0`
//!   to turn it off).
//! - Left out: fix 6 (a save's season moved forward to the story's), which
//!   changes a save for good; it can be proposed on its own once the rest has
//!   been played (#863, condition 5). Also left out: SAS's player-lock rule,
//!   which keeps weather a trainer locked; Darner has no trainer.
//!
//! The fixes, in larp-weather-fix's numbering (game_scarlett_master.exe
//! 1.0.2.1, BLAKE3 `b99f876b...`, image offsets in `SITES` and `TABLE`):
//! 1. `SET_WEATHER_TYPE` stores "persist after the transition" as 1 whatever
//!    the caller asked: three bytes make it use the caller's flag.
//! 2. Handing forced weather back to the cycle fails when the type has no
//!    entry in the current subseason, and the forced weather stays for good:
//!    the lookup falls back to the subseason's generic slots and to the
//!    seasonal pairs the title's own day patterns hold (read at run time), and
//!    `CLEAR_WEATHER_TYPE_PERSIST` also clears the flag mid-transition.
//! 3. The release check, the hold timer and the forecast leave out the clock's
//!    day and time offset: all three use the shifted clock.
//! 4. "The previous day" wraps around as an unsigned number on day 0.
//! 5. `_RESET_WEATHER_OVERRIDES` is an empty stub in this build: it clears
//!    leftover locks and freezes.
//! 7. In free roam, a watchdog lets go of forced or frozen weather nobody holds
//!    any more, after 15 s (after a mission), 30 s (after a save) or 120 s,
//!    counted only while the game clock runs; never during a mission, a preset,
//!    the pause menu or a scripted transition.
//!
//! Nothing of the title is in here but offsets and the bytes that check them:
//! the weather tables, the seasonal pairs and the cycle and subseason hashes
//! are read from memory at run time.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::vi_patch::Patched;

/// One place the fix changes: where (image offset), and the whole instructions
/// it expects there. The first is fix 1's rewrite (`PERSIST_NEW` over it); the
/// others are detours over a function's first instructions, with the offsets of
/// their RIP-relative displacements (`crate::detour::detour`).
pub struct Site {
    pub name: &'static str,
    pub at: usize,
    pub old: &'static [u8],
    pub rip_relative: &'static [usize],
}

impl Site {
    /// The bytes it changes.
    pub const fn len(&self) -> usize {
        self.old.len()
    }

    /// Whether it changes nothing (never: every site has bytes).
    pub const fn is_empty(&self) -> bool {
        self.old.is_empty()
    }
}

/// Fix 1: `mov r8b, 1` becomes `mov r8b, bl` (the caller's flag).
const PERSIST_NEW: [u8; 3] = [0x41, 0x88, 0xD8];

pub const SITES: [Site; 11] = [
    // SET_WEATHER_TYPE: mov r8b, 1
    Site { name: "set_weather_type's persist flag", at: 0x3E9_5141, old: &[0x41, 0xB0, 0x01], rip_relative: &[] },
    // mov ecx, [rip+disp] (the forced type)
    Site { name: "clear_weather_persist", at: 0x3EB_8510, old: &[0x8B, 0x0D, 0xB6, 0xDC, 0xC8, 0x06], rip_relative: &[2] },
    // push rsi ; sub rsp, 20h
    Site { name: "reset_weather_overrides", at: 0x3E8_FC40, old: &[0x56, 0x48, 0x83, 0xEC, 0x20], rip_relative: &[] },
    // push r15 ; push r14 ; push r13
    Site { name: "find_weather_in_season", at: 0x237_0A60, old: &[0x41, 0x57, 0x41, 0x56, 0x41, 0x55], rip_relative: &[] },
    // push rsi ; push rdi ; push rbx ; sub rsp, 40h
    Site { name: "handoff_to_dynamic", at: 0x237_0C10, old: &[0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x40], rip_relative: &[] },
    // sub rsp, 38h ; mov r8, rdx
    Site { name: "eval_offset_hours", at: 0x237_0E40, old: &[0x48, 0x83, 0xEC, 0x38, 0x49, 0x89, 0xD0], rip_relative: &[] },
    // mov edx, [rcx] ; mov rax, [rip+disp] (the weather sets)
    Site {
        name: "get_prev_day_pattern",
        at: 0x237_0F00,
        old: &[0x8B, 0x11, 0x48, 0x8B, 0x05, 0x2F, 0x56, 0x7D, 0x08],
        rip_relative: &[5],
    },
    // push rsi ; sub rsp, 50h
    Site { name: "update_dynamic", at: 0x237_0F50, old: &[0x56, 0x48, 0x83, 0xEC, 0x50], rip_relative: &[] },
    // push r14 ; push rsi ; push rdi ; push rbx
    Site { name: "update_overtime", at: 0x237_1B40, old: &[0x41, 0x56, 0x56, 0x57, 0x53], rip_relative: &[] },
    // push rsi ; push rdi ; sub rsp, 28h
    Site { name: "weather_clock_save", at: 0x288_0CB0, old: &[0x56, 0x57, 0x48, 0x83, 0xEC, 0x28], rip_relative: &[] },
    // push rsi ; sub rsp, 20h
    Site { name: "weather_clock_load", at: 0x288_0D50, old: &[0x56, 0x48, 0x83, 0xEC, 0x20], rip_relative: &[] },
];

/// The title functions the hooks call (image offsets).
#[derive(Debug, Clone, Copy)]
struct WeatherCalls {
    lock_mutex: usize,
    unlock_mutex: usize,
    get_ms_per_game_min: usize,
    eval_dynamic_at_date: usize,
    clear_forced_weather: usize,
    start_overtime_weather: usize,
    find_segment_end_time: usize,
    find_segment_start_time: usize,
    get_time_scale_for_tod: usize,
    frac_day_to_hms: usize,
    diff_seconds: usize,
    add_seconds: usize,
    add_days: usize,
    epoch_seconds: usize,
    days_since_year: usize,
}

/// The title globals the hooks read and write (image offsets).
#[derive(Debug, Clone, Copy)]
struct WeatherGlobals {
    script_mutex: usize,
    atmos_preset_mgr_ptr: usize,
    on_mission_flag: usize,
    clock_paused_flag: usize,
    clock: usize,
    frame_dt: usize,
    clock_time_scale: usize,
    day_offset: usize,
    time_offset: usize,
    over_type_idx: usize,
    over_dur_ms: usize,
    over_rem_ms: usize,
    release_dur: usize,
    persist_after_over: usize,
    release_pending: usize,
    hold_until_epoch_sec: usize,
    force_type_idx: usize,
    freeze_weather: usize,
    script_trans_prev: usize,
    script_trans_next: usize,
    override_type_idx: usize,
    transition_frac: usize,
    day_patterns_ptr: usize,
    day_patterns_count: usize,
    weather_sets_ptr: usize,
    weather_set_count: usize,
    active_cycle_idx: usize,
    active_season_idx: usize,
}

#[derive(Debug, Clone, Copy)]
struct Weather {
    calls: WeatherCalls,
    globals: WeatherGlobals,
}

/// The one build's offsets (larp-weather-fix's table for `b99f876b...`, less
/// fix 6's story conditions and season setter).
const TABLE: Weather = Weather {
    calls: WeatherCalls {
        lock_mutex: 0x000_4B40,
        unlock_mutex: 0x4D9_DAB0,
        get_ms_per_game_min: 0x036_39B0,
        eval_dynamic_at_date: 0x158_12E0,
        clear_forced_weather: 0x237_0E70,
        start_overtime_weather: 0x237_0EB0,
        find_segment_end_time: 0x237_1ED0,
        find_segment_start_time: 0x237_1F30,
        get_time_scale_for_tod: 0x434_5340,
        frac_day_to_hms: 0x4EB_B950,
        diff_seconds: 0x51A_CF50,
        add_seconds: 0x51A_CFB0,
        add_days: 0x51A_D0A0,
        epoch_seconds: 0x535_1DC0,
        days_since_year: 0x535_1DF0,
    },
    globals: WeatherGlobals {
        script_mutex: 0xAAD_44E0,
        atmos_preset_mgr_ptr: 0x856_E340,
        on_mission_flag: 0x9E4_0E38,
        clock_paused_flag: 0x7F0_28B3,
        clock: 0xAB5_CDC0,
        frame_dt: 0xABB_EF4C,
        clock_time_scale: 0xAB4_9E78,
        day_offset: 0xAB4_6140,
        time_offset: 0xAB4_6144,
        over_type_idx: 0xAB4_61B0,
        over_dur_ms: 0xAB4_61B4,
        over_rem_ms: 0xAB4_61B8,
        release_dur: 0xAB4_61C0,
        persist_after_over: 0xAB4_61C5,
        release_pending: 0xAB4_61C6,
        hold_until_epoch_sec: 0xAB4_61C8,
        force_type_idx: 0xAB4_61CC,
        freeze_weather: 0xAB4_61D0,
        script_trans_prev: 0xAB4_61E8,
        script_trans_next: 0xAB4_61EC,
        override_type_idx: 0xAB4_6418,
        transition_frac: 0xAB4_651C,
        day_patterns_ptr: 0xAB4_6528,
        day_patterns_count: 0xAB4_6530,
        weather_sets_ptr: 0xAB4_6538,
        weather_set_count: 0xAB4_6540,
        active_cycle_idx: 0xAB4_6548,
        active_season_idx: 0xAB4_654C,
    },
};

const MAX_WEATHER_TYPES: usize = 256;
const MAX_SUBSEASONS: usize = 8;

const POST_MISSION_GRACE_SEC: f32 = 15.0;
const POST_SAVE_GRACE_SEC: f32 = 30.0;
const FREEROAM_TIMEOUT_SEC: f32 = 120.0;
const RECENT_WINDOW: Duration = Duration::from_secs(600);
const CLOCK_RUNNING_WINDOW: Duration = Duration::from_secs(5);

struct At {
    w: Weather,
    base: usize,
}

static AT: OnceLock<At> = OnceLock::new();

fn at() -> &'static At {
    AT.get().expect("weather hooks installed before title runs")
}

// What to call for each detoured function as it was (`crate::detour::detour`).
static ORIG_CLEAR_WEATHER_PERSIST: AtomicUsize = AtomicUsize::new(0);
static ORIG_RESET_WEATHER_OVERRIDES: AtomicUsize = AtomicUsize::new(0);
static ORIG_FIND_WEATHER_IN_SEASON: AtomicUsize = AtomicUsize::new(0);
static ORIG_HANDOFF_TO_DYNAMIC: AtomicUsize = AtomicUsize::new(0);
static ORIG_EVAL_OFFSET_HOURS: AtomicUsize = AtomicUsize::new(0);
static ORIG_GET_PREV_DAY_PATTERN: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATE_DYNAMIC: AtomicUsize = AtomicUsize::new(0);
static ORIG_UPDATE_OVERTIME: AtomicUsize = AtomicUsize::new(0);
static ORIG_WEATHER_CLOCK_SAVE: AtomicUsize = AtomicUsize::new(0);
static ORIG_WEATHER_CLOCK_LOAD: AtomicUsize = AtomicUsize::new(0);

// The generic <-> seasonal weather pairs, read once from the title's day patterns.
struct RuntimeSeasonMap {
    /// Generic (`arr_a`) index for a given seasonal (`arr_b`) index, or `-1`.
    b_to_a: [i16; MAX_WEATHER_TYPES],
    /// Seasonal (`arr_b`) index for `(generic_idx, subseason_rank)`, or `-1`.
    a_to_b: [[i16; MAX_SUBSEASONS]; MAX_WEATHER_TYPES],
}

static SEASON_MAP: OnceLock<RuntimeSeasonMap> = OnceLock::new();

// How often fix 4 caught the wrap (logged at powers of two).
static DAY0_WRAPS_FIXED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

struct WatchdogState {
    prev_on_mission: u8,
    prev_active_presets: u32,
    mission_ended_at: Option<Instant>,
    last_save_at: Option<Instant>,
    last_clock_sec_key: i32,
    last_clock_adv_at: Option<Instant>,
    last_tick_at: Option<Instant>,
    lock_accum_sec: f32,
    tracked_lock_type: i32,
    tracked_frozen: u8,
}

impl Default for WatchdogState {
    fn default() -> Self {
        Self {
            prev_on_mission: 0,
            prev_active_presets: 0,
            mission_ended_at: None,
            last_save_at: None,
            last_clock_sec_key: -1,
            last_clock_adv_at: None,
            last_tick_at: None,
            lock_accum_sec: 0.0,
            tracked_lock_type: -2,
            tracked_frozen: 0,
        }
    }
}

static WATCHDOG: OnceLock<Mutex<WatchdogState>> = OnceLock::new();

fn watchdog() -> &'static Mutex<WatchdogState> {
    WATCHDOG.get_or_init(|| Mutex::new(WatchdogState::default()))
}

// ---------------------------------------------------------------------------
// Title binary layouts (verified against build b99f876b)
// ---------------------------------------------------------------------------

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct DateTime {
    weekday: i32,
    day: i32,    // 1..=31
    month: i32,  // 0..=11
    year: i32,   // >= 1970
    hour: i32,   // 0..=23
    minute: i32, // 0..=59
    second: i32, // 0..=59
    ms: i32,     // 0..=999
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SeasonDayState {
    cycle_idx: u32,
    season_idx: u32,
    day_idx: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct WeatherEvalOut {
    prev_type: u32,
    next_type: u32,
    interp: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CycleEntry {
    hash: u32,
    day_of_year: i32,
    days: *const u32,
    count: u16,
    capacity: u16,
    _pad: [u8; 16],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SetEntry {
    hash: u32,
    _pad0: u32,
    cycles: *const CycleEntry,
    count: u16,
    capacity: u16,
    _pad1: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DayPattern {
    _header: [u8; 16],
    arr_a: *const u32,
    count_a: u16,
    _cap_a: u16,
    _pad_a: u32,
    arr_b: *const u32,
    count_b: u16,
    _cap_b: u16,
    _pad_b: u32,
    cum_times: *const f32,
    count_t: u16,
    _cap_t: u16,
    _pad_t: u32,
    _tail: [u8; 16],
}

const _: () = assert!(std::mem::size_of::<DateTime>() == 32);
const _: () = assert!(std::mem::size_of::<CycleEntry>() == 40);
const _: () = assert!(std::mem::size_of::<SetEntry>() == 24);
const _: () = assert!(std::mem::size_of::<DayPattern>() == 80);

// ---------------------------------------------------------------------------
// Memory & title call helpers
// ---------------------------------------------------------------------------

/// # Safety
/// `addr` must be readable for `T`.
unsafe fn get<T: Copy>(addr: usize) -> T {
    // SAFETY: readable for `T`, by the contract above (unaligned is allowed).
    unsafe { (addr as *const T).read_unaligned() }
}

/// # Safety
/// `addr` must be writable for `T`.
unsafe fn put<T>(addr: usize, value: T) {
    // SAFETY: writable for `T`, by the contract above (unaligned is allowed).
    unsafe { (addr as *mut T).write_unaligned(value) }
}

impl At {
    fn g(&self, rva: usize) -> usize {
        self.base + rva
    }

    fn f(&self, rva: usize) -> usize {
        self.base + rva
    }

    unsafe fn lock_mutex(&self) {
        // SAFETY: this build's function at the table's offset (larp-weather-fix's table), with this signature.
        let f: extern "system" fn(usize) = unsafe { std::mem::transmute(self.f(self.w.calls.lock_mutex)) };
        f(self.g(self.w.globals.script_mutex));
    }

    unsafe fn unlock_mutex(&self) {
        // SAFETY: this build's function at the table's offset (larp-weather-fix's table), with this signature.
        let f: extern "system" fn(usize) = unsafe { std::mem::transmute(self.f(self.w.calls.unlock_mutex)) };
        f(self.g(self.w.globals.script_mutex));
    }

    unsafe fn get_ms_per_game_min(&self) -> i32 {
        // SAFETY: this build's function at the table's offset (larp-weather-fix's table), with this signature.
        let f: extern "system" fn() -> i32 = unsafe { std::mem::transmute(self.f(self.w.calls.get_ms_per_game_min)) };
        f()
    }

    unsafe fn eval_dynamic_at_date(&self, dt: *mut DateTime, sd: *mut SeasonDayState, out: *mut WeatherEvalOut) {
        let f: extern "system" fn(*mut DateTime, *mut SeasonDayState, *mut WeatherEvalOut) -> u64 =
            // SAFETY: this build's function at the table's offset (larp-weather-fix's table), with this signature.
            unsafe { std::mem::transmute(self.f(self.w.calls.eval_dynamic_at_date)) };
        f(dt, sd, out);
    }

    unsafe fn clear_forced_weather(&self) {
        let f: extern "system" fn() -> u64 =
            // SAFETY: this build's function at the table's offset (larp-weather-fix's table), with this signature.
            unsafe { std::mem::transmute(self.f(self.w.calls.clear_forced_weather)) };
        f();
    }

    unsafe fn start_overtime_weather(&self, type_idx: u32, dur_sec: f32, persist_after: u8) {
        let f: extern "system" fn(u32, f32, u8) =
            // SAFETY: this build's function at the table's offset (larp-weather-fix's table), with this signature.
            unsafe { std::mem::transmute(self.f(self.w.calls.start_overtime_weather)) };
        f(type_idx, dur_sec, persist_after);
    }

    unsafe fn find_segment_end_time(&self, state: *const SeasonDayState, frac_day: f32) -> f32 {
        let f: extern "system" fn(*const SeasonDayState, f32) -> f32 =
            // SAFETY: this build's function at the table's offset (larp-weather-fix's table), with this signature.
            unsafe { std::mem::transmute(self.f(self.w.calls.find_segment_end_time)) };
        f(state, frac_day)
    }

    unsafe fn find_segment_start_time(&self, state: *const SeasonDayState, frac_day: f32) -> f32 {
        let f: extern "system" fn(*const SeasonDayState, f32) -> f32 =
            // SAFETY: this build's function at the table's offset (larp-weather-fix's table), with this signature.
            unsafe { std::mem::transmute(self.f(self.w.calls.find_segment_start_time)) };
        f(state, frac_day)
    }

    unsafe fn get_time_scale_for_tod(&self, frac_day: f32) -> f32 {
        let f: extern "system" fn(f32) -> f32 =
            // SAFETY: this build's function at the table's offset (larp-weather-fix's table), with this signature.
            unsafe { std::mem::transmute(self.f(self.w.calls.get_time_scale_for_tod)) };
        f(frac_day)
    }

    unsafe fn frac_day_to_hms(&self, frac_day: f32, h: *mut u32, m: *mut u32, s: *mut u32) {
        let f: extern "system" fn(f32, *mut u32, *mut u32, *mut u32) =
            // SAFETY: this build's function at the table's offset (larp-weather-fix's table), with this signature.
            unsafe { std::mem::transmute(self.f(self.w.calls.frac_day_to_hms)) };
        f(frac_day, h, m, s);
    }

    unsafe fn diff_seconds(&self, a: *const DateTime, b: *const DateTime) -> i32 {
        let f: extern "system" fn(*const DateTime, *const DateTime) -> i32 =
            // SAFETY: this build's function at the table's offset (larp-weather-fix's table), with this signature.
            unsafe { std::mem::transmute(self.f(self.w.calls.diff_seconds)) };
        f(a, b)
    }

    unsafe fn add_seconds(&self, dt: *mut DateTime, seconds: i32) {
        let f: extern "system" fn(*mut DateTime, i32) -> u64 =
            // SAFETY: this build's function at the table's offset (larp-weather-fix's table), with this signature.
            unsafe { std::mem::transmute(self.f(self.w.calls.add_seconds)) };
        f(dt, seconds);
    }

    unsafe fn add_days(&self, dt: *mut DateTime, days: i32) {
        let f: extern "system" fn(*mut DateTime, i32) -> u64 =
            // SAFETY: this build's function at the table's offset (larp-weather-fix's table), with this signature.
            unsafe { std::mem::transmute(self.f(self.w.calls.add_days)) };
        f(dt, days);
    }

    unsafe fn epoch_seconds(&self, dt: *const DateTime, epoch_year: u32) -> i32 {
        let f: extern "system" fn(*const DateTime, u32) -> i32 =
            // SAFETY: this build's function at the table's offset (larp-weather-fix's table), with this signature.
            unsafe { std::mem::transmute(self.f(self.w.calls.epoch_seconds)) };
        f(dt, epoch_year)
    }

    unsafe fn days_since_year(&self, dt: *const DateTime, epoch_year: u32) -> i32 {
        let f: extern "system" fn(*const DateTime, u32) -> i32 =
            // SAFETY: this build's function at the table's offset (larp-weather-fix's table), with this signature.
            unsafe { std::mem::transmute(self.f(self.w.calls.days_since_year)) };
        f(dt, epoch_year)
    }
}

fn time_of_day_fraction(dt: &DateTime) -> f32 {
    let h = dt.hour as f32
        + (dt.minute as f32) / 60.0
        + (dt.second as f32) / 3600.0
        + (dt.ms as f32) / 3_600_000.0;
    h / 24.0
}

fn clock_is_valid(c: &DateTime) -> bool {
    (1970..2600).contains(&c.year)
        && (0..12).contains(&c.month)
        && (1..=31).contains(&c.day)
        && (0..24).contains(&c.hour)
        && (0..60).contains(&c.minute)
        && (0..60).contains(&c.second)
}

unsafe fn weather_tables_ready(t: &At) -> bool {
    let g = &t.w.globals;
    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
    let set_count = unsafe { get::<u16>(t.g(g.weather_set_count)) };
    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
    let pat_count = unsafe { get::<u16>(t.g(g.day_patterns_count)) };
    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
    let sets = unsafe { get::<*const SetEntry>(t.g(g.weather_sets_ptr)) };
    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
    let pats = unsafe { get::<*const DayPattern>(t.g(g.day_patterns_ptr)) };
    if set_count < 4 || pat_count == 0 || sets.is_null() || pats.is_null() {
        return false;
    }
    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
    let ci = unsafe { get::<u32>(t.g(g.active_cycle_idx)) };
    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
    let si = unsafe { get::<u32>(t.g(g.active_season_idx)) };
    if ci >= u32::from(set_count) {
        return false;
    }
    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
    let set = unsafe { *sets.add(ci as usize) };
    if set.cycles.is_null() || si >= u32::from(set.count) {
        return false;
    }
    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
    let cyc = unsafe { *set.cycles.add(si as usize) };
    !cyc.days.is_null() && cyc.count > 0
}

unsafe fn get_active_preset_count(t: &At) -> u32 {
    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
    let mgr = unsafe { get::<usize>(t.g(t.w.globals.atmos_preset_mgr_ptr)) };
    if mgr == 0 {
        return 0;
    }
    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
    unsafe { get::<u32>(mgr + 4) }
}

/// Builds the generic <-> seasonal weather equivalence map once from the
/// title's loaded in-memory `DayPattern` `arr_a` / `arr_b` pairs.
unsafe fn ensure_season_map(t: &At) -> &'static RuntimeSeasonMap {
    SEASON_MAP.get_or_init(|| {
        let mut map = RuntimeSeasonMap {
            b_to_a: [-1; MAX_WEATHER_TYPES],
            a_to_b: [[-1; MAX_SUBSEASONS]; MAX_WEATHER_TYPES],
        };
        let g = &t.w.globals;
        // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
        let set_count = unsafe { get::<u16>(t.g(g.weather_set_count)) }.min(4);
        // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
        let pat_count = usize::from(unsafe { get::<u16>(t.g(g.day_patterns_count)) });
        // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
        let sets = unsafe { get::<*const SetEntry>(t.g(g.weather_sets_ptr)) };
        // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
        let pats = unsafe { get::<*const DayPattern>(t.g(g.day_patterns_ptr)) };
        if sets.is_null() || pats.is_null() || pat_count == 0 {
            return map;
        }
        for ci in 0..usize::from(set_count) {
            // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
            let set = unsafe { *sets.add(ci) };
            if set.cycles.is_null() {
                continue;
            }
            let sub_count = usize::from(set.count).min(2);
            for si in 0..sub_count {
                let rank = ci * 2 + si;
                if rank >= MAX_SUBSEASONS {
                    continue;
                }
                // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
                let cyc = unsafe { *set.cycles.add(si) };
                if cyc.days.is_null() {
                    continue;
                }
                for d in 0..usize::from(cyc.count) {
                    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
                    let pat_idx = unsafe { *cyc.days.add(d) } as usize;
                    if pat_idx >= pat_count {
                        continue;
                    }
                    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
                    let pat = unsafe { *pats.add(pat_idx) };
                    if pat.arr_a.is_null() || pat.arr_b.is_null() {
                        continue;
                    }
                    let n = usize::from(pat.count_a.min(pat.count_b));
                    for j in 0..n {
                        // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
                        let a = unsafe { *pat.arr_a.add(j) } as usize;
                        // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
                        let b = unsafe { *pat.arr_b.add(j) } as usize;
                        if a < MAX_WEATHER_TYPES && b < MAX_WEATHER_TYPES {
                            if map.b_to_a[b] < 0 {
                                map.b_to_a[b] = a as i16;
                            }
                            if map.a_to_b[a][rank] < 0 {
                                map.a_to_b[a][rank] = b as i16;
                            }
                        }
                    }
                }
            }
        }
        map
    })
}

/// Scans the active subseason's generic `arr_a` slots directly for `type_idx`.
unsafe fn find_in_season_array_a(t: &At, type_idx: i32, out_day_off: *mut i32, out_time_off: *mut f32) -> bool {
    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
    if type_idx < 0 || out_day_off.is_null() || out_time_off.is_null() || !unsafe { weather_tables_ready(t) } {
        return false;
    }
    let g = &t.w.globals;
    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
    let ci = unsafe { get::<u32>(t.g(g.active_cycle_idx)) } as usize;
    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
    let si = unsafe { get::<u32>(t.g(g.active_season_idx)) } as usize;
    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
    let sets = unsafe { get::<*const SetEntry>(t.g(g.weather_sets_ptr)) };
    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
    let pats = unsafe { get::<*const DayPattern>(t.g(g.day_patterns_ptr)) };
    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
    let pat_count = usize::from(unsafe { get::<u16>(t.g(g.day_patterns_count)) });
    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
    let cyc = unsafe { *(*sets.add(ci)).cycles.add(si) };
    let num_days = u32::from(cyc.count);
    if num_days == 0 {
        return false;
    }

    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
    let clk = unsafe { get::<DateTime>(t.g(g.clock)) };
    if !clock_is_valid(&clk) {
        return false;
    }
    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
    let raw_days = unsafe { t.days_since_year(&clk, 1970) }.max(0);
    let base_idx = (raw_days as u32) % num_days;
    let cur_frac = time_of_day_fraction(&clk);

    for d in 0..num_days {
        let idx = ((base_idx + d) % num_days) as usize;
        // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
        let pat_idx = unsafe { *cyc.days.add(idx) } as usize;
        if pat_idx >= pat_count {
            continue;
        }
        // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
        let pat = unsafe { *pats.add(pat_idx) };
        if pat.arr_a.is_null() || pat.cum_times.is_null() || pat.count_a == 0 || pat.count_t < pat.count_a {
            continue;
        }
        let mut found = false;
        let mut best_time = 0.0f32;
        let mut best_dist = 2.0f32;
        for j in 0..usize::from(pat.count_a) {
            // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
            if unsafe { *pat.arr_a.add(j) } as i32 == type_idx {
                // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
                let frac = unsafe { *pat.cum_times.add(j) };
                let dist = (frac - cur_frac).abs();
                if dist < best_dist {
                    best_dist = dist;
                    best_time = frac;
                    found = true;
                }
            }
        }
        if found {
            let mut diff = best_time - cur_frac;
            if diff.abs() < 0.01 {
                diff = 0.0;
            }
            // SAFETY: the title's globals, tables and functions at this build's offsets (TABLE), in its mapped image; the hooks run only once apply_dynamic matched every site.
            unsafe {
                *out_day_off = d as i32;
                *out_time_off = diff;
            }
            return true;
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Detour implementations
// ---------------------------------------------------------------------------

/// Fix 2a: Season-suffix / runtime `DayPattern` lookup + non-negative `day_offset`.
extern "system" fn hook_find_weather_in_season(type_idx: i32, out_day_off: *mut i32, out_time_off: *mut f32) -> u8 {
    let t = at();
    let orig: extern "system" fn(i32, *mut i32, *mut f32) -> u8 =
        // SAFETY: what detour() stored for this function as it was, which has this signature.
        unsafe { std::mem::transmute(ORIG_FIND_WEATHER_IN_SEASON.load(Ordering::Acquire)) };
    let mut ok = orig(type_idx, out_day_off, out_time_off);

    // SAFETY: the title's globals, tables and functions at this build's offsets (TABLE), in its mapped image; the hooks run only once apply_dynamic matched every site.
    unsafe {
        if ok == 0 && weather_tables_ready(t) {
            let g = &t.w.globals;
            let ci = get::<u32>(t.g(g.active_cycle_idx)) as usize;
            let si = get::<u32>(t.g(g.active_season_idx)) as usize;
            let rank = ci * 2 + si;

            // 1. Direct scan of the active subseason's generic `arr_a` slots.
            if find_in_season_array_a(t, type_idx, out_day_off, out_time_off) {
                ok = 1;
                tracing::debug!("weather: matched type #{type_idx} via active subseason arr_a (cycle={ci}, sub={si})");
            }

            // 2. Runtime equivalence graph across loaded `DayPattern` tables.
            if ok == 0 && type_idx >= 0 && (type_idx as usize) < MAX_WEATHER_TYPES && rank < MAX_SUBSEASONS {
                let map = ensure_season_map(t);
                let mut candidate = i32::from(map.a_to_b[type_idx as usize][rank]);
                if candidate < 0 {
                    let canon = map.b_to_a[type_idx as usize];
                    if canon >= 0 && (canon as usize) < MAX_WEATHER_TYPES {
                        candidate = i32::from(map.a_to_b[canon as usize][rank]);
                        if candidate < 0 && find_in_season_array_a(t, i32::from(canon), out_day_off, out_time_off) {
                            ok = 1;
                            tracing::debug!(
                                "weather: remapped type #{type_idx} via canonical #{canon} in arr_a (cycle={ci}, sub={si})"
                            );
                        }
                    }
                }
                if ok == 0 && candidate >= 0 && candidate != type_idx {
                    ok = orig(candidate, out_day_off, out_time_off);
                    if ok != 0 {
                        tracing::debug!(
                            "weather: remapped type #{type_idx} -> #{candidate} (cycle={ci}, sub={si})"
                        );
                    }
                }
            }
        }

        // Keep `*out_day_off >= 0` so negative offsets never push 1970-01-XX
        // into 1969 inside `days_since_year(..., 1970)`.
        if ok != 0 && !out_day_off.is_null() && !out_time_off.is_null() && weather_tables_ready(t) {
            let g = &t.w.globals;
            let ci = get::<u32>(t.g(g.active_cycle_idx)) as usize;
            let si = get::<u32>(t.g(g.active_season_idx)) as usize;
            let sets = get::<*const SetEntry>(t.g(g.weather_sets_ptr));
            let num_days = i32::from((*(*sets.add(ci)).cycles.add(si)).count);
            if num_days > 0 {
                let mut day_off = *out_day_off;
                while day_off < 0 {
                    day_off += num_days;
                }
                let clk = get::<DateTime>(t.g(g.clock));
                let raw_days = t.days_since_year(&clk, 1970);
                if raw_days + day_off <= 0 && *out_time_off < 0.0 {
                    day_off += num_days;
                }
                *out_day_off = day_off;
            }
        }
    }
    ok
}

/// Fix 2b: Never leave `force_type_idx` stuck when `allow_fallback == 0` fails lookup.
extern "system" fn hook_handoff_to_dynamic(type_idx: i32, allow_fallback: u8) {
    let t = at();
    let orig: extern "system" fn(i32, u8) =
        // SAFETY: what detour() stored for this function as it was, which has this signature.
        unsafe { std::mem::transmute(ORIG_HANDOFF_TO_DYNAMIC.load(Ordering::Acquire)) };
    orig(type_idx, allow_fallback);

    // SAFETY: the title's globals, tables and functions at this build's offsets (TABLE), in its mapped image; the hooks run only once apply_dynamic matched every site.
    unsafe {
        let g = &t.w.globals;
        let force = get::<i32>(t.g(g.force_type_idx));
        let over = get::<i32>(t.g(g.over_type_idx));
        if allow_fallback == 0 && force >= 0 && over == -1 {
            tracing::debug!("weather: unmapped handoff for type #{type_idx}, falling back to dynamic");
            orig(type_idx, 1);
            if get::<i32>(t.g(g.force_type_idx)) >= 0 && get::<i32>(t.g(g.over_type_idx)) == -1 {
                t.clear_forced_weather();
            }
        }
    }
}

/// Fix 2c: Also clear `persist_after_over` when `CLEAR_WEATHER_TYPE_PERSIST`
/// runs mid-overtime transition.
extern "system" fn hook_clear_weather_persist() {
    let t = at();
    // SAFETY: the title's globals, tables and functions at this build's offsets (TABLE), in its mapped image; the hooks run only once apply_dynamic matched every site.
    unsafe {
        let g = &t.w.globals;
        let force = get::<i32>(t.g(g.force_type_idx));
        let over = get::<i32>(t.g(g.over_type_idx));
        let pers_after = get::<u8>(t.g(g.persist_after_over));
        if force < 0 && over != -1 && pers_after == 1 {
            put::<u8>(t.g(g.persist_after_over), 0);
            tracing::debug!("weather: cleared mid-overtime persist flag for type #{over}");
        }
    }
    let orig: extern "system" fn() =
        // SAFETY: what detour() stored for this function as it was, which has this signature.
        unsafe { std::mem::transmute(ORIG_CLEAR_WEATHER_PERSIST.load(Ordering::Acquire)) };
    orig();
}

/// Fix 5: Implement `_RESET_WEATHER_OVERRIDES` (empty lock/unlock stub in this build).
extern "system" fn hook_reset_weather_overrides(ctx: usize) -> i64 {
    let t = at();
    let orig: extern "system" fn(usize) -> i64 =
        // SAFETY: what detour() stored for this function as it was, which has this signature.
        unsafe { std::mem::transmute(ORIG_RESET_WEATHER_OVERRIDES.load(Ordering::Acquire)) };
    let ret = orig(ctx);
    if ctx == 0 {
        return ret;
    }

    // SAFETY: the title's globals, tables and functions at this build's offsets (TABLE), in its mapped image; the hooks run only once apply_dynamic matched every site.
    unsafe {
        // Negative arg count at ctx+16 is a native-ID discovery query, not a script call.
        let arg_count = get::<i32>(ctx + 16);
        if arg_count < 0 {
            return ret;
        }
        t.lock_mutex();
        let g = &t.w.globals;
        let force = get::<i32>(t.g(g.force_type_idx));
        let over = get::<i32>(t.g(g.over_type_idx));
        let freeze = get::<u8>(t.g(g.freeze_weather));
        let pers_after = get::<u8>(t.g(g.persist_after_over));
        if force >= 0 || freeze != 0 || (over != -1 && pers_after == 1) {
            put::<u8>(t.g(g.freeze_weather), 0);
            if over != -1 && pers_after == 1 {
                put::<u8>(t.g(g.persist_after_over), 0);
            }
            hook_clear_weather_persist();
            if get::<i32>(t.g(g.force_type_idx)) >= 0 && get::<i32>(t.g(g.over_type_idx)) == -1 {
                t.clear_forced_weather();
            }
            tracing::debug!("weather: _RESET_WEATHER_OVERRIDES cleared residual lock/freeze");
        }
        t.unlock_mutex();
    }
    ret
}

/// Fix 4: Fix unsigned `(day_idx - 1) % num_days` wraparound on day 0.
extern "system" fn hook_get_prev_day_pattern(state: *const SeasonDayState) -> usize {
    let t = at();
    let orig: extern "system" fn(*const SeasonDayState) -> usize =
        // SAFETY: what detour() stored for this function as it was, which has this signature.
        unsafe { std::mem::transmute(ORIG_GET_PREV_DAY_PATTERN.load(Ordering::Acquire)) };
    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
    if state.is_null() || !unsafe { weather_tables_ready(t) } {
        return orig(state);
    }

    // SAFETY: the title's globals, tables and functions at this build's offsets (TABLE), in its mapped image; the hooks run only once apply_dynamic matched every site.
    unsafe {
        let g = &t.w.globals;
        let s = *state;
        let set_count = get::<u16>(t.g(g.weather_set_count));
        if s.cycle_idx >= u32::from(set_count) {
            return orig(state);
        }
        let sets = get::<*const SetEntry>(t.g(g.weather_sets_ptr));
        let set = *sets.add(s.cycle_idx as usize);
        if set.cycles.is_null() || s.season_idx >= u32::from(set.count) {
            return orig(state);
        }
        let cyc = *set.cycles.add(s.season_idx as usize);
        let num_days = u32::from(cyc.count);
        if cyc.days.is_null() || num_days == 0 {
            return orig(state);
        }

        if s.day_idx == 0 {
            let n = DAY0_WRAPS_FIXED.fetch_add(1, Ordering::Relaxed) + 1;
            if n == 1 || n.is_power_of_two() {
                tracing::debug!("weather: day-0 previous-day wraparound prevented ({n}x)");
            }
        }
        let prev_idx = (s.day_idx + num_days - 1) % num_days;
        let pat_idx = *cyc.days.add(prev_idx as usize) as usize;
        let pat_count = usize::from(get::<u16>(t.g(g.day_patterns_count)));
        if pat_idx >= pat_count {
            return orig(state);
        }
        let pat_base = get::<usize>(t.g(g.day_patterns_ptr));
        pat_base + pat_idx * std::mem::size_of::<DayPattern>()
    }
}

/// Fix 3c: Align forecast/check queries with `time_offset`.
extern "system" fn hook_eval_offset_hours(hours_ahead: f32, out: *mut WeatherEvalOut) {
    let t = at();
    // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
    let time_off_hours = unsafe { get::<f32>(t.g(t.w.globals.time_offset)) } * 24.0;
    let orig: extern "system" fn(f32, *mut WeatherEvalOut) =
        // SAFETY: what detour() stored for this function as it was, which has this signature.
        unsafe { std::mem::transmute(ORIG_EVAL_OFFSET_HOURS.load(Ordering::Acquire)) };
    orig(hours_ahead + time_off_hours, out);
}

/// Fix 3a: Align Stage-2 overtime release probe and `hold_until_epoch_sec` to
/// the shifted `(clock + day_offset + time_offset)` domain.
extern "system" fn hook_update_overtime(allow_complete: u8) -> u8 {
    let t = at();
    let orig: extern "system" fn(u8) -> u8 =
        // SAFETY: what detour() stored for this function as it was, which has this signature.
        unsafe { std::mem::transmute(ORIG_UPDATE_OVERTIME.load(Ordering::Acquire)) };

    // SAFETY: the title's globals, tables and functions at this build's offsets (TABLE), in its mapped image; the hooks run only once apply_dynamic matched every site.
    unsafe {
        let g = &t.w.globals;
        let over_before = get::<i32>(t.g(g.over_type_idx));
        if over_before == -1 {
            return 0;
        }

        // Guard against 0/0 NaN if duration <= 0 or NaN.
        let mut dur_ms = get::<f32>(t.g(g.over_dur_ms));
        if dur_ms.is_nan() || dur_ms <= 0.0 {
            dur_ms = 1.0;
            put::<f32>(t.g(g.over_dur_ms), dur_ms);
            put::<f32>(t.g(g.over_rem_ms), 0.0);
        }

        let pers_before = get::<u8>(t.g(g.persist_after_over));
        let rel_pending_before = get::<u8>(t.g(g.release_pending));

        if allow_complete == 0 || rel_pending_before != 1 {
            let done = orig(allow_complete);
            // Fix 2b (overtime completion path): if Stage 1 finished with
            // persist_after_over == 0 and HandoffToDynamic(over_before, 0)
            // left force_type_idx set, release smoothly now that over_type_idx is -1.
            if done != 0
                && allow_complete != 0
                && rel_pending_before == 0
                && pers_before == 0
                && get::<i32>(t.g(g.force_type_idx)) >= 0
                && get::<i32>(t.g(g.over_type_idx)) == -1
            {
                let handoff: extern "system" fn(i32, u8) =
                    std::mem::transmute(ORIG_HANDOFF_TO_DYNAMIC.load(Ordering::Acquire));
                handoff(over_before, 1);
                if get::<i32>(t.g(g.force_type_idx)) >= 0 && get::<i32>(t.g(g.over_type_idx)) == -1 {
                    t.clear_forced_weather();
                }
                tracing::debug!("weather: released unmapped overtime handoff for type #{over_before}");
            }
            return done;
        }

        let dt = get::<f32>(t.g(g.frame_dt));
        let next_rem = get::<f32>(t.g(g.over_rem_ms)) - 1000.0 * dt;
        // Match the title's exact completion threshold (`1.0 - min(1.0, next_rem / dur_ms) >= 1.0`).
        if (1.0f32 - (next_rem / dur_ms).min(1.0f32)) < 1.0f32 {
            return orig(allow_complete);
        }

        // Let the title finish Stage 1 cleanly without running its mismatched Stage-2 block.
        let rel_dur = get::<f32>(t.g(g.release_dur));
        put::<u8>(t.g(g.release_pending), 0);
        let done = orig(allow_complete);
        if done == 0 {
            put::<u8>(t.g(g.release_pending), 1);
            return 0;
        }

        let cur_clock = get::<DateTime>(t.g(g.clock));
        if !clock_is_valid(&cur_clock) {
            return 1;
        }

        let mut ms_per_min = t.get_ms_per_game_min();
        if ms_per_min <= 0 {
            ms_per_min = 5000;
        }
        let base_game_sec = (rel_dur * 60_000.0) / (ms_per_min as f32);
        let mut cur_scale = get::<f32>(t.g(g.clock_time_scale));
        if cur_scale <= 0.0 {
            cur_scale = 1.0;
        }

        let day_off = get::<i32>(t.g(g.day_offset));
        let time_off = get::<f32>(t.g(g.time_offset));
        let time_off_sec = (time_off * 86_400.0) as i32;

        let mut probe = cur_clock;
        t.add_seconds(&mut probe, (cur_scale * base_game_sec) as i32);
        let future_scale = t.get_time_scale_for_tod(time_of_day_fraction(&probe));
        if future_scale > cur_scale {
            probe = cur_clock;
            t.add_seconds(&mut probe, (future_scale * base_game_sec) as i32);
        }

        // Include `time_offset` before probing dynamic weather.
        t.add_seconds(&mut probe, time_off_sec);
        let mut probe_copy = probe;
        let mut sd_state = SeasonDayState::default();
        let mut eval_out = WeatherEvalOut::default();
        t.eval_dynamic_at_date(&mut probe_copy, &mut sd_state, &mut eval_out);

        t.start_overtime_weather(eval_out.next_type, rel_dur, 0);
        put::<u8>(t.g(g.release_pending), 0);
        put::<i32>(t.g(g.hold_until_epoch_sec), 0);

        if eval_out.interp < 1.0 {
            let shifted_frac = time_of_day_fraction(&probe_copy);
            let seg_end = t.find_segment_end_time(&sd_state, shifted_frac);
            let seg_start = t.find_segment_start_time(&sd_state, shifted_frac);
            let trans_frac = get::<f32>(t.g(g.transition_frac));
            let hold_frac = (seg_start + trans_frac * (seg_end - seg_start)).clamp(0.0, 0.9999);

            let (mut h, mut m, mut s) = (0u32, 0u32, 0u32);
            t.frac_day_to_hms(hold_frac, &mut h, &mut m, &mut s);

            // Compute `hold_until` in the same shifted clock domain as expiry checks.
            let mut shifted_now = cur_clock;
            t.add_days(&mut shifted_now, day_off);
            t.add_seconds(&mut shifted_now, time_off_sec);

            let mut hold_date = shifted_now;
            hold_date.hour = h.min(23) as i32;
            hold_date.minute = m.min(59) as i32;
            hold_date.second = s.min(59) as i32;
            hold_date.ms = 0;

            if t.diff_seconds(&shifted_now, &hold_date) < 0 {
                t.add_days(&mut hold_date, 1);
            }
            put::<i32>(t.g(g.hold_until_epoch_sec), t.epoch_seconds(&hold_date, 1970));
        }

        tracing::debug!(
            "weather: synced Stage-2 release -> type #{} (rel={rel_dur:.0}s, hold={})",
            eval_out.next_type,
            get::<i32>(t.g(g.hold_until_epoch_sec))
        );
    }
    1
}

extern "system" fn hook_weather_clock_save(save_buf: usize) -> i64 {
    let orig: extern "system" fn(usize) -> i64 =
        // SAFETY: what detour() stored for this function as it was, which has this signature.
        unsafe { std::mem::transmute(ORIG_WEATHER_CLOCK_SAVE.load(Ordering::Acquire)) };
    let ret = orig(save_buf);
    if let Ok(mut wd) = watchdog().lock() {
        wd.last_save_at = Some(Instant::now());
    }
    ret
}

extern "system" fn hook_weather_clock_load(save_buf: usize) -> u64 {
    let orig: extern "system" fn(usize) -> u64 =
        // SAFETY: what detour() stored for this function as it was, which has this signature.
        unsafe { std::mem::transmute(ORIG_WEATHER_CLOCK_LOAD.load(Ordering::Acquire)) };
    let ret = orig(save_buf);
    if let Ok(mut wd) = watchdog().lock() {
        wd.lock_accum_sec = 0.0;
        wd.mission_ended_at = None;
    }
    ret
}

unsafe fn release_weather_lock_on_game_thread(t: &At, reason: &str) {
    // SAFETY: the title's globals, tables and functions at this build's offsets (TABLE), in its mapped image; the hooks run only once apply_dynamic matched every site.
    unsafe {
        t.lock_mutex();
        let g = &t.w.globals;
        let old_force = get::<i32>(t.g(g.force_type_idx));
        let old_freeze = get::<u8>(t.g(g.freeze_weather));

        put::<u8>(t.g(g.freeze_weather), 0);
        put::<i32>(t.g(g.override_type_idx), -1);
        put::<u8>(t.g(g.release_pending), 0);
        if get::<i32>(t.g(g.over_type_idx)) != -1 && get::<u8>(t.g(g.persist_after_over)) == 1 {
            put::<u8>(t.g(g.persist_after_over), 0);
        }
        if get::<i32>(t.g(g.force_type_idx)) >= 0 {
            hook_clear_weather_persist();
            if get::<i32>(t.g(g.force_type_idx)) >= 0 && get::<i32>(t.g(g.over_type_idx)) == -1 {
                t.clear_forced_weather();
            }
        }
        t.unlock_mutex();
        tracing::info!("weather: released orphaned lock (force=#{old_force}, frozen={old_freeze}) — {reason}");
    }
}

/// Fix 3b (stale hold timer) and fix 7
/// (the free-roam watchdog for orphaned locks); fix 6 is left out (module notes).
extern "system" fn hook_update_dynamic() {
    let t = at();

    // Fix 3b: Clear expired or mismatched hold timer before dynamic evaluation.
    // SAFETY: the title's globals, tables and functions at this build's offsets (TABLE), in its mapped image; the hooks run only once apply_dynamic matched every site.
    unsafe {
        let g = &t.w.globals;
        let hold = get::<i32>(t.g(g.hold_until_epoch_sec));
        if hold > 0 {
            let clk = get::<DateTime>(t.g(g.clock));
            if clock_is_valid(&clk) {
                let mut shifted = clk;
                let day_off = get::<i32>(t.g(g.day_offset));
                let time_off = get::<f32>(t.g(g.time_offset));
                t.add_days(&mut shifted, day_off);
                t.add_seconds(&mut shifted, (time_off * 86_400.0) as i32);
                let now_sec = i64::from(t.epoch_seconds(&shifted, 1970));
                let hold64 = i64::from(hold);
                if hold64 < now_sec || hold64 > now_sec + 86_400 {
                    put::<i32>(t.g(g.hold_until_epoch_sec), 0);
                    tracing::debug!("weather: cleared stale/mismatched hold timer ({:+}h)", (hold64 - now_sec) / 3600);
                }
            }
        }
    }

    let orig: extern "system" fn() =
        // SAFETY: what detour() stored for this function as it was, which has this signature.
        unsafe { std::mem::transmute(ORIG_UPDATE_DYNAMIC.load(Ordering::Acquire)) };
    orig();

    // SAFETY: the title's globals, tables and functions at this build's offsets (TABLE), in its mapped image; the hooks run only once apply_dynamic matched every site.
    unsafe {
        if !weather_tables_ready(t) {
            return;
        }
        let g = &t.w.globals;
        let clk = get::<DateTime>(t.g(g.clock));
        if !clock_is_valid(&clk) {
            return;
        }

        // Prime the runtime `DayPattern` map once tables are populated.
        let _ = ensure_season_map(t);

        let now = Instant::now();
        let on_mission = get::<u8>(t.g(g.on_mission_flag));
        let active_presets = get_active_preset_count(t);
        let clock_paused = get::<u8>(t.g(g.clock_paused_flag));
        let force_type = get::<i32>(t.g(g.force_type_idx));
        let over_type = get::<i32>(t.g(g.over_type_idx));
        let pers_after = get::<u8>(t.g(g.persist_after_over));
        let rel_pending = get::<u8>(t.g(g.release_pending));
        let frozen = get::<u8>(t.g(g.freeze_weather));
        let script_prev = get::<i32>(t.g(g.script_trans_prev));
        let script_next = get::<i32>(t.g(g.script_trans_next));

        let release_in_flight = rel_pending != 0 || (over_type != -1 && pers_after == 0);
        let script_trans_active = script_prev != -1 && script_next != -1;

        let mut release_reason: Option<&'static str> = None;

        if let Ok(mut wd) = watchdog().lock() {
            let elapsed_sec = wd
                .last_tick_at
                .map(|prev| now.saturating_duration_since(prev).as_secs_f32().min(0.25))
                .unwrap_or(0.0);
            wd.last_tick_at = Some(now);

            let sec_key = clk.hour * 3600 + clk.minute * 60 + clk.second;
            if sec_key != wd.last_clock_sec_key {
                wd.last_clock_sec_key = sec_key;
                wd.last_clock_adv_at = Some(now);
            }
            let clock_running = clock_paused == 0
                && wd
                    .last_clock_adv_at
                    .is_some_and(|t0| now.saturating_duration_since(t0) < CLOCK_RUNNING_WINDOW);

            if (wd.prev_on_mission != 0 && on_mission == 0)
                || (wd.prev_active_presets > 0 && active_presets == 0)
            {
                wd.mission_ended_at = Some(now);
                wd.lock_accum_sec = 0.0;
            }
            wd.prev_on_mission = on_mission;
            wd.prev_active_presets = active_presets;

            // Fix 7: Free-roam orphaned-lock / freeze watchdog.
            let has_lock = force_type >= 0 || frozen != 0;
            let in_freeroam =
                on_mission == 0 && active_presets == 0 && !release_in_flight && !script_trans_active;
            if has_lock && in_freeroam {
                if force_type != wd.tracked_lock_type || frozen != wd.tracked_frozen {
                    wd.tracked_lock_type = force_type;
                    wd.tracked_frozen = frozen;
                    wd.lock_accum_sec = 0.0;
                }
                let recent_mission = wd
                    .mission_ended_at
                    .is_some_and(|t0| now.saturating_duration_since(t0) < RECENT_WINDOW);
                let recent_save = wd
                    .last_save_at
                    .is_some_and(|t0| now.saturating_duration_since(t0) < RECENT_WINDOW);
                let (target_sec, why) = if recent_mission {
                    (POST_MISSION_GRACE_SEC, "post-mission grace elapsed")
                } else if recent_save {
                    (POST_SAVE_GRACE_SEC, "post-save grace elapsed")
                } else {
                    (FREEROAM_TIMEOUT_SEC, "free-roam timeout elapsed")
                };
                if clock_running {
                    wd.lock_accum_sec += elapsed_sec;
                    if wd.lock_accum_sec >= target_sec {
                        wd.lock_accum_sec = 0.0;
                        wd.tracked_lock_type = -2;
                        wd.tracked_frozen = 0;
                        wd.mission_ended_at = None;
                        release_reason = Some(why);
                    }
                }
            } else {
                wd.lock_accum_sec = 0.0;
                wd.tracked_lock_type = -2;
                wd.tracked_frozen = 0;
            }
        }

        if let Some(why) = release_reason {
            release_weather_lock_on_game_thread(t, why);
        }
    }
}


// ---------------------------------------------------------------------------
// Installation
// ---------------------------------------------------------------------------

/// `DARNER_WEATHER`: whether it asks for the repair (`dynamic`), and the value
/// when it names nothing known (`classic`, the walk this replaces, included).
pub fn asked() -> Result<bool, String> {
    match std::env::var("DARNER_WEATHER").unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "" | "stock" | "off" | "0" => Ok(false),
        "dynamic" => Ok(true),
        other => Err(other.to_owned()),
    }
}

/// Whether every site of `image` holds the instructions expected.
fn all_match(image: &[u8]) -> bool {
    SITES.iter().all(|s| s.at.checked_add(s.len()).and_then(|end| image.get(s.at..end)) == Some(s.old))
}

/// The hook of each detoured site (`SITES[1..]`, in order) and where its
/// original goes.
fn hooks() -> [(usize, &'static AtomicUsize); 10] {
    [
        (hook_clear_weather_persist as *const () as usize, &ORIG_CLEAR_WEATHER_PERSIST),
        (hook_reset_weather_overrides as *const () as usize, &ORIG_RESET_WEATHER_OVERRIDES),
        (hook_find_weather_in_season as *const () as usize, &ORIG_FIND_WEATHER_IN_SEASON),
        (hook_handoff_to_dynamic as *const () as usize, &ORIG_HANDOFF_TO_DYNAMIC),
        (hook_eval_offset_hours as *const () as usize, &ORIG_EVAL_OFFSET_HOURS),
        (hook_get_prev_day_pattern as *const () as usize, &ORIG_GET_PREV_DAY_PATTERN),
        (hook_update_dynamic as *const () as usize, &ORIG_UPDATE_DYNAMIC),
        (hook_update_overtime as *const () as usize, &ORIG_UPDATE_OVERTIME),
        (hook_weather_clock_save as *const () as usize, &ORIG_WEATHER_CLOCK_SAVE),
        (hook_weather_clock_load as *const () as usize, &ORIG_WEATHER_CLOCK_LOAD),
    ]
}

/// The repair, in the image of `size` bytes at `base`: fix 1's rewrite and the
/// ten detours. All of them or none: nothing is written unless every site
/// holds the instructions expected (another build, or another change there,
/// is left alone), and a site that cannot be written puts back the ones
/// written before it.
///
/// # Safety
/// The image stays mapped and readable, and no thread runs its code or
/// changes its mappings until this returns (it goes in before the title runs).
#[cfg(windows)]
pub unsafe fn apply_dynamic(base: usize, size: usize) -> Patched {
    // SAFETY: the caller's mapped, readable image.
    let image = unsafe { std::slice::from_raw_parts(base as *const u8, size) };
    if !all_match(image) {
        return Patched::Differs;
    }
    let _ = AT.set(At { w: TABLE, base });

    // Puts the title's own bytes back over the first `done` sites (the rewrite
    // and the detours' jumps; a detour's relay page stays, unused).
    let undo = |done: usize| {
        for s in &SITES[..done] {
            // SAFETY: as below; what is there now is what this function wrote.
            let now = unsafe { std::slice::from_raw_parts((base + s.at) as *const u8, s.len()) }.to_vec();
            // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
            let _ = unsafe { crate::detour::patch(base + s.at, &now, s.old) };
        }
    };

    let persist = &SITES[0];
    // SAFETY: whole instructions of this image, compared above, replaced by
    // one of the same length; nothing runs them yet (the caller).
    if unsafe { crate::detour::patch(base + persist.at, persist.old, &PERSIST_NEW) }.is_err() {
        return Patched::Failed("Windows would not make the title's code writable");
    }
    for (i, (site, (hook, original))) in SITES[1..].iter().zip(hooks()).enumerate() {
        // SAFETY: the start of a function of this image, compared above,
        // whose named first instructions are whole and hold no relative
        // branch (larp-weather-fix's table); the hook has its signature and
        // lives as long as the process; nothing runs it yet (the caller).
        if let Err(e) = unsafe { crate::detour::detour(base + site.at, site.old, site.rip_relative, hook, original) } {
            tracing::warn!("weather: {} at title+{:#x} not detoured: {e}", site.name, site.at);
            undo(i + 1);
            return Patched::Failed("a hook could not be placed (the log says which)");
        }
    }
    Patched::Done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fix_1_s_rewrite_is_as_long_as_what_it_replaces() {
        assert_eq!(SITES[0].old.len(), PERSIST_NEW.len());
        assert_eq!(SITES[0].old, &[0x41, 0xB0, 0x01]); // mov r8b, 1
        assert_eq!(PERSIST_NEW, [0x41, 0x88, 0xD8]); // mov r8b, bl
    }

    #[test]
    fn each_detour_displaces_what_a_detour_can() {
        for s in &SITES[1..] {
            assert!((5..=19).contains(&s.len()), "{} displaces {} bytes", s.name, s.len());
            for &at in s.rip_relative {
                assert!(at + 4 <= s.len(), "{}: displacement at {at}", s.name);
            }
        }
        assert_eq!(hooks().len(), SITES.len() - 1);
    }

    #[test]
    fn the_rip_relative_operands_reach_the_weather_globals() {
        let target = |s: &Site| {
            let at = s.rip_relative[0];
            let d = i32::from_le_bytes(s.old[at..at + 4].try_into().unwrap());
            (s.at + at + 4) as i64 + i64::from(d)
        };
        // CLEAR_WEATHER_TYPE_PERSIST reads the forced type; GetPrevDayPattern the weather sets.
        assert_eq!(target(&SITES[1]), TABLE.globals.force_type_idx as i64);
        assert_eq!(target(&SITES[6]), TABLE.globals.weather_sets_ptr as i64);
    }

    #[test]
    fn the_sites_are_apart() {
        for (i, a) in SITES.iter().enumerate() {
            for b in &SITES[i + 1..] {
                assert!(a.at + a.len() <= b.at || b.at + b.len() <= a.at, "{} overlaps {}", a.name, b.name);
            }
        }
    }

    #[test]
    fn every_site_must_match() {
        let end = SITES.iter().map(|s| s.at + s.len()).max().unwrap();
        let mut image = vec![0xccu8; end];
        for s in &SITES {
            image[s.at..s.at + s.len()].copy_from_slice(s.old);
        }
        assert!(all_match(&image));
        for s in &SITES {
            let mut other = image.clone();
            other[s.at] ^= 1;
            assert!(!all_match(&other), "{}", s.name);
        }
        assert!(!all_match(&image[..end - 1]));
    }

    #[test]
    fn the_switch_has_two_values() {
        // SAFETY (env): tests in this module do not read DARNER_WEATHER in parallel.
        for (value, want) in [("", Ok(false)), ("stock", Ok(false)), ("dynamic", Ok(true)), ("classic", Err("classic".to_owned()))] {
            // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
            unsafe { std::env::set_var("DARNER_WEATHER", value) };
            assert_eq!(asked(), want, "{value:?}");
        }
        // SAFETY: the title's globals and tables at this build's offsets (TABLE), in its mapped image.
        unsafe { std::env::remove_var("DARNER_WEATHER") };
    }

    #[test]
    fn the_layouts_are_the_title_s() {
        assert_eq!(std::mem::size_of::<DateTime>(), 32);
        assert_eq!(std::mem::size_of::<CycleEntry>(), 40);
        assert_eq!(std::mem::size_of::<SetEntry>(), 24);
        assert_eq!(std::mem::size_of::<DayPattern>(), 80);
    }
}

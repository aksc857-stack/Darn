//! The view settings of F1 (VIGNETTE, LENS FLARES): what they are set to lives here, read by
//! the hooks in the title's code (`darner_hle::viewhook`) and changed by the menu while the game
//! runs.
//!
//! Port of parts of PR #3590 of the project's earlier GitHub repo (author NICKNAMErutschovkonikovan),
//! rewritten with our own names.
//!
//! - `DARNER_VIGNETTE=0`: the title's vignette is off. Every vignette it draws is packed for
//!   the graphics card with the strength 0, the strength it has when nothing asks for one.
//!   Read at each use (live: the F1 menu changes it, see `host::menu`).
//! - `DARNER_LENS_FLARE=0`: the title's lens flares are turned down to their least, by applying
//!   one of the title's own picture-adjustment presets (found by its hash, [`LENS_FLARES_MIN`])
//!   each frame, beside those the title applies itself. Live. Unset: the title's own.
//! - Unset (or anything else) for either: the title's own, nothing changed.
//!
//! The hooks are armed at the start only by the environment: `DARNER_VIGNETTE` and
//! `DARNER_LENS_FLARE` present with any value (set to 1 to arm, F1 then turns them off and on).
//! With none set, no hook is installed and no byte of the title is written. Whether each hook is
//! in ([`State`]) is said by the menu, so a line that cannot work says NOT ACTIVE (bytes differ)
//! or NOT ARMED (not installed) instead of seeming to.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

/// The vignette's switch (`0`: off; else the title's own).
pub const VIGNETTE_VAR: &str = "DARNER_VIGNETTE";
/// The lens flares' switch (`0`: off; else the title's own).
pub const LENS_FLARE_VAR: &str = "DARNER_LENS_FLARE";
/// The hash the title uses to look up the preset.
pub const LENS_FLARES_MIN: u32 = 0x17e9_ad94;

/// Whether a hook is in the title's code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Not tried (not the build this was found in, or not started yet).
    NotInstalled = 0,
    /// In, and doing its work.
    Active = 1,
    /// Tried and refused: the title's bytes were not those expected (logged once).
    Refused = 2,
    /// In, but what it needs of the title is missing (the preset is not in this build's table).
    Missing = 3,
}

impl State {
    fn of(v: u8) -> State {
        match v {
            1 => State::Active,
            2 => State::Refused,
            3 => State::Missing,
            _ => State::NotInstalled,
        }
    }
}

struct Live {
    vignette_off: AtomicBool,
    vignette_state: AtomicU8,
    lens_flare_off: AtomicBool,
    lens_flare_state: AtomicU8,
}

fn live() -> &'static Live {
    static LIVE: OnceLock<Live> = OnceLock::new();
    LIVE.get_or_init(|| Live { vignette_off: AtomicBool::new(asked_off(std::env::var(VIGNETTE_VAR).ok().as_deref())), vignette_state: AtomicU8::new(State::NotInstalled as u8),
        lens_flare_off: AtomicBool::new(asked_off(std::env::var(LENS_FLARE_VAR).ok().as_deref())),
        lens_flare_state: AtomicU8::new(State::NotInstalled as u8),
    })
}

/// Whether a value of the switch asks the vignette off: exactly `0`.
pub fn asked_off(value: Option<&str>) -> bool {
    value == Some("0")
}

/// Whether the vignette is asked off (live).
pub fn vignette_off() -> bool {
    live().vignette_off.load(Ordering::Relaxed)
}

pub fn set_vignette_off(off: bool) {
    live().vignette_off.store(off, Ordering::Relaxed);
}

pub fn vignette_state() -> State {
    State::of(live().vignette_state.load(Ordering::Relaxed))
}

pub fn set_vignette_state(s: State) {
    live().vignette_state.store(s as u8, Ordering::Relaxed);
}

/// Whether the lens flares are asked off (live).
pub fn lens_flare_off() -> bool {
    live().lens_flare_off.load(Ordering::Relaxed)
}

pub fn set_lens_flare_off(off: bool) {
    live().lens_flare_off.store(off, Ordering::Relaxed);
}

pub fn lens_flare_state() -> State {
    State::of(live().lens_flare_state.load(Ordering::Relaxed))
}

pub fn set_lens_flare_state(s: State) {
    live().lens_flare_state.store(s as u8, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_zero_asks_the_vignette_off() {
        assert!(asked_off(Some("0")));
        assert!(!asked_off(None));
        assert!(!asked_off(Some("")));
        assert!(!asked_off(Some("1")));
        assert!(!asked_off(Some("00")));
    }

    #[test]
    fn the_setting_and_the_state_change_live() {
        set_vignette_off(true);
        assert!(vignette_off());
        set_vignette_off(false);
        assert!(!vignette_off());
        set_vignette_state(State::Refused);
        assert_eq!(vignette_state(), State::Refused);
        set_vignette_state(State::Active);
        assert_eq!(vignette_state(), State::Active);
        set_vignette_state(State::NotInstalled);
        assert_eq!(vignette_state(), State::NotInstalled);
        set_lens_flare_off(true);
        assert!(lens_flare_off());
        set_lens_flare_off(false);
        assert!(!lens_flare_off());
        set_lens_flare_state(State::Missing);
        assert_eq!(lens_flare_state(), State::Missing);
        set_lens_flare_state(State::NotInstalled);
    }
}

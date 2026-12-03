//! The depth of field setting (F1, "DEPTH OF FIELD"): what it is set to lives here, read by the
//! hook in the title's code (`darner_hle::viewhook`) and shown by the menu.
//!
//! Port of the depth of field part of PR #3590 of the project's earlier GitHub repo (author
//! NICKNAMErutschovkonikovan), rewritten with our own names.
//!
//! - `DARNER_DOF=0`: the title's depth of field (blur by distance) is set up as "none" at the
//!   start, the way the title itself does when its setup fails. Not live: the title decides it
//!   once and its resources follow, so F1's DEPTH OF FIELD applies at the next start.
//! - Unset (or anything else): the title's own, nothing changed.
//!
//! The patch is made at the start only for `DARNER_DOF=0`. Otherwise no byte of the title is
//! written. Whether the patch is in ([`State`]) is said by the menu, so a line that cannot work
//! says NOT ACTIVE (bytes differ) instead of seeming to.

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

/// The depth of field's switch (`0`: off at the start; else the title's own).
pub const DOF_VAR: &str = "DARNER_DOF";

/// Whether a patch is in the title's code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Not tried (not asked for, or not started yet).
    NotInstalled = 0,
    /// Checked against the title's bytes, and doing its work when asked.
    Active = 1,
    /// Tried and refused: the title's bytes were not those expected (logged once).
    Refused = 2,
}

impl State {
    fn of(v: u8) -> State {
        match v {
            1 => State::Active,
            2 => State::Refused,
            _ => State::NotInstalled,
        }
    }
}

struct Live {
    dof_off: AtomicBool,
    dof_state: AtomicU8,
}

fn live() -> &'static Live {
    static LIVE: OnceLock<Live> = OnceLock::new();
    LIVE.get_or_init(|| Live { dof_off: AtomicBool::new(asked_off(std::env::var(DOF_VAR).ok().as_deref())), dof_state: AtomicU8::new(State::NotInstalled as u8) })
}

/// Whether a value of the switch asks the setting off: exactly `0`.
pub fn asked_off(value: Option<&str>) -> bool {
    value == Some("0")
}

/// Whether the depth of field is asked off (as the switch had it at the start).
pub fn dof_off() -> bool {
    live().dof_off.load(Ordering::Relaxed)
}

pub fn set_dof_off(off: bool) {
    live().dof_off.store(off, Ordering::Relaxed);
}

pub fn dof_state() -> State {
    State::of(live().dof_state.load(Ordering::Relaxed))
}

pub fn set_dof_state(s: State) {
    live().dof_state.store(s as u8, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_zero_asks_the_setting_off() {
        assert!(asked_off(Some("0")));
        assert!(!asked_off(None));
        assert!(!asked_off(Some("")));
        assert!(!asked_off(Some("1")));
        assert!(!asked_off(Some("00")));
    }

    #[test]
    fn the_setting_and_the_state_are_kept() {
        set_dof_off(true);
        assert!(dof_off());
        set_dof_off(false);
        assert!(!dof_off());
        set_dof_state(State::Active);
        assert_eq!(dof_state(), State::Active);
        set_dof_state(State::NotInstalled);
        assert_eq!(dof_state(), State::NotInstalled);
    }
}

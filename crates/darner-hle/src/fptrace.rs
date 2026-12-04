//! First-person view toggle (build 1.0.2.1): `DARNER_FIRST_PERSON=1`, the F1
//! menu row, F7, or both sticks clicked together on a pad.
//!
//! The title has a first-person view that no control reaches. Its own test
//! (`0x140b79480`) is true when the view mode at `[0x145073c20() + 0x98]` is
//! 2; the camera selector `0x1408317a0` then picks the first-person camera
//! (metadata hash `0xe7f48565`, the one the phone uses in a car). While the
//! toggle is on, the mode is kept at 2 from an entry hook on the selector,
//! which runs on the title's camera thread; switched off, the value found
//! there is put back. Seen working on foot and in a car on 2026-12-04
//! (pad): a short black cut, as when the title changes view.
//!
//! What did not work, so nobody tries again: asking for that camera's hash
//! at the camera switch (`0x141dbbd50`), or holding the director's phone
//! flags (`+0xbeb..+0xbee`), leaves the camera at the hips; the class
//! `camFirstPersonOrFreeCam` (factory `0x143236360`) ships no metadata.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use darner_loader::callhook::{self, Regs};

const PREFERRED: usize = 0x1_4000_0000;
const SELECT: usize = 0x0083_17a0;
const SELECT_PROLOGUE: [u8; 7] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53];
/// `0x145073c20()`: the object whose `+0x98` is the view mode.
const VIEW_STATE: usize = 0x0507_3c20;
const VIEW_MODE: usize = 0x98;
const FIRST_PERSON: u32 = 2;
const VAR: &str = "DARNER_FIRST_PERSON";

static BASE: AtomicUsize = AtomicUsize::new(0);
static ON: AtomicBool = AtomicBool::new(false);
static HELD: AtomicBool = AtomicBool::new(false);
static SAVED: AtomicU32 = AtomicU32::new(0);
static COMBO_DOWN: AtomicBool = AtomicBool::new(false);

/// Re-reads `DARNER_FIRST_PERSON` (the F1 menu changed it).
pub fn sync_from_env() {
    ON.store(std::env::var_os(VAR).is_some_and(|v| v == "1"), Ordering::Release);
}

/// F7 or the pad combo: flips the toggle and the variable the F1 menu shows.
pub fn toggle() -> bool {
    let on = !ON.fetch_xor(true, Ordering::AcqRel);
    // SAFETY: std's lock guards the environment block; `menu.rs` and
    // `mousehook::toggle_vehicle_auto_center` follow the same contract.
    unsafe {
        if on {
            std::env::set_var(VAR, "1");
        } else {
            std::env::remove_var(VAR);
        }
    }
    tracing::info!(on, "first-person view toggled");
    on
}

/// Called every pad poll with "both sticks are clicked": toggles once per press.
pub fn pad_combo(down: bool) {
    if combo_pressed(&COMBO_DOWN, down) {
        toggle();
    }
}

fn combo_pressed(was: &AtomicBool, down: bool) -> bool {
    !was.swap(down, Ordering::Relaxed) && down
}

unsafe extern "C" fn selecting(_regs: *mut Regs) {
    let base = BASE.load(Ordering::Acquire);
    // SAFETY: the title's own accessor, no arguments, called on its camera thread as the title does.
    let state = unsafe { std::mem::transmute::<usize, unsafe extern "C" fn() -> usize>(base + VIEW_STATE)() };
    if state == 0 {
        return;
    }
    let mode = (state + VIEW_MODE) as *mut u32;
    // SAFETY: `state` is the live object `0x140b79480` reads `+0x98` of.
    let now = unsafe { mode.read_unaligned() };
    let on = ON.load(Ordering::Acquire);
    if on && now != FIRST_PERSON {
        if !HELD.swap(true, Ordering::Relaxed) {
            SAVED.store(now, Ordering::Relaxed);
        }
        // SAFETY: as above.
        unsafe { mode.write_unaligned(FIRST_PERSON) };
    } else if !on && HELD.swap(false, Ordering::Relaxed) {
        // SAFETY: as above.
        unsafe { mode.write_unaligned(SAVED.load(Ordering::Relaxed)) };
    }
}

/// # Safety
/// `base` is the mapped title image and no title thread runs yet.
pub unsafe fn install(base: usize) {
    BASE.store(base, Ordering::Release);
    sync_from_env();
    // SAFETY: caller's promise; `hook_entry` checks the exact prologue bytes.
    match unsafe { callhook::hook_entry(base + SELECT, &SELECT_PROLOGUE, selecting) } {
        Ok(()) => tracing::info!(
            at = format_args!("{:#x}", PREFERRED + SELECT),
            on = ON.load(Ordering::Relaxed),
            "first-person view toggle installed (F7, both sticks clicked, or the F1 menu)"
        ),
        Err(e) => tracing::warn!(error = %e, "first-person view toggle skipped: camera selector differs (another title/build?)"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combo_toggles_once_per_press() {
        let was = AtomicBool::new(false);
        assert!(combo_pressed(&was, true));
        assert!(!combo_pressed(&was, true), "held: no second toggle");
        assert!(!combo_pressed(&was, false));
        assert!(combo_pressed(&was, true), "pressed again");
    }
}

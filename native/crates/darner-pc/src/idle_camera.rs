//! The title's idle camera comes when nobody touches the controls; the scene
//! hold keeps it away with a step too small to see. This runs the same step
//! without a scene, for VIrage runs and any mod or bench without
//! `DARNER_SCENE`.
//!
//! Off by default: the idle camera is the title's own behaviour for an idle
//! player, and the keeper sends control values while idle, including in menus.
//! `DARNER_IDLE_CAMERA=1` (or `on`) turns it on.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::Duration;

use crate::scripthook::{self, Native};

const SET_CONTROL_VALUE_NEXT_FRAME: Native = Native { rva: 0x4BD_5E70, hash: 0x045C_4FA1_175D_A798 };
const IS_CINEMATIC_IDLE_CAM_RENDERING: Native = Native { rva: 0x3CD_3DC0, hash: 0x7A1B_32DF_74B5_2D9A };

const NATIVES: [Native; 2] = [SET_CONTROL_VALUE_NEXT_FRAME, IS_CINEMATIC_IDLE_CAM_RENDERING];

/// The player is walked this often so the idle camera does not come.
const STEP_EVERY: u32 = 120;
/// So many ticks the stick is held for one.
const STEP_TICKS: u32 = 4;
/// Of 1; the least that keeps the idle camera away.
const LEAST: f32 = 0.01;
/// The walk controls: `INPUT_MOVE_UP_ONLY` (0 to 1) and `INPUT_MOVE_DOWN_ONLY` (-1 is forward).
const WALK: [(u32, f32); 2] = [(0x8FD0_15D8, 1.0), (0xFDA8_3190, -1.0)];
/// The player has the controls until this long after the last touch.
const THEIRS: Duration = Duration::from_secs(10);

static WANTED: OnceLock<bool> = OnceLock::new();
static TICKS: AtomicU32 = AtomicU32::new(0);
static LAST_FRAME: AtomicU64 = AtomicU64::new(u64::MAX);
static IDLE: AtomicBool = AtomicBool::new(false);

/// Whether the keeper is on (`DARNER_IDLE_CAMERA`).
pub(crate) fn wanted_of(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "on" | "true" | "yes")
}

/// The switch, logged once.
fn wanted() -> bool {
    *WANTED.get_or_init(|| {
        let on = std::env::var("DARNER_IDLE_CAMERA").map(|v| wanted_of(&v)).unwrap_or(false);
        tracing::info!(on, "idle camera keeper: DARNER_IDLE_CAMERA");
        on
    })
}

/// After [`scripthook::install`]; the keeper runs only when wanted.
pub(crate) fn install() {
    if !wanted() {
        return;
    }
    if !scripthook::check(&NATIVES) {
        tracing::warn!("idle camera keeper: the script update is not hooked or a script function is not where it should be; no stepping");
        return;
    }
    scripthook::each_update(tick);
    tracing::info!("idle camera keeper: the player steps without a scene");
}

/// One script update: once per frame, never inside a scene.
fn tick() {
    if crate::scene::running() {
        return;
    }
    let frame = crate::render::frames::now();
    if LAST_FRAME.swap(frame, Ordering::Relaxed) == frame {
        return;
    }
    let ticks = TICKS.fetch_add(1, Ordering::Relaxed);
    let theirs = darner_input::untouched_for().is_some_and(|ago| ago < THEIRS);
    // SAFETY: on the script thread, after its update; the function was checked in `install`.
    let idle = unsafe { scripthook::call(IS_CINEMATIC_IDLE_CAM_RENDERING, &[])[0] & 0xFF != 0 };
    if idle != IDLE.load(Ordering::Relaxed) {
        IDLE.store(idle, Ordering::Relaxed);
        tracing::info!("idle camera keeper: the title's idle camera {}", if idle { "came: the player steps until it goes" } else { "is gone" });
    }
    if let Some(forward) = step_of(ticks, idle, theirs) {
        step(forward);
    }
}

/// Whether this tick steps, and which way: the scene hold's schedule.
/// `None`: no step (the player has the controls, or the tick is not one).
fn step_of(ticks: u32, idle: bool, theirs: bool) -> Option<bool> {
    if theirs {
        return None;
    }
    let every = if idle { STEP_TICKS } else { STEP_EVERY };
    (ticks % every < STEP_TICKS && (idle || ticks >= STEP_EVERY)).then(|| ticks / every % 2 == 1)
}

fn step(forward: bool) {
    for (control, way) in WALK {
        // (`INPUT_MOVE_UP_ONLY` knows no way back.)
        if forward || way < 0.0 {
            let value = if forward { way * LEAST } else { -way * LEAST };
            // SAFETY: on the script thread, after its update; the function was checked in `install`.
            unsafe {
                scripthook::call(SET_CONTROL_VALUE_NEXT_FRAME, &[0, u64::from(control), u64::from(value.to_bits())]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_player_steps_now_and_then_but_not_for_whoever_plays() {
        // Nothing before the first step.
        for ticks in 0..STEP_EVERY {
            assert_eq!(step_of(ticks, false, false), None, "tick {ticks}");
        }
        // Four ticks forward from the first.
        for ticks in STEP_EVERY..STEP_EVERY + STEP_TICKS {
            assert_eq!(step_of(ticks, false, false), Some(true), "tick {ticks}");
        }
        // Four ticks back.
        for ticks in 2 * STEP_EVERY..2 * STEP_EVERY + STEP_TICKS {
            assert_eq!(step_of(ticks, false, false), Some(false), "tick {ticks}");
        }
        // And again, in turn.
        assert_eq!(step_of(3 * STEP_EVERY, false, false), Some(true));
        assert_eq!(step_of(4 * STEP_EVERY, false, false), Some(false));
        // Whoever plays goes where they want.
        for ticks in 0..10 * STEP_EVERY + STEP_TICKS {
            assert_eq!(step_of(ticks, false, true), None, "tick {ticks}");
        }
    }

    #[test]
    fn the_player_steps_every_tick_while_the_idle_camera_is_up() {
        for ticks in 0..1000 {
            assert_eq!(step_of(ticks, true, false), Some(ticks / STEP_TICKS % 2 == 1), "tick {ticks}");
        }
        assert_eq!(step_of(7, true, true), None);
    }

    #[test]
    fn the_switch_is_off_unless_it_is_on() {
        for on in ["1", "on", "ON", " true ", "Yes"] {
            assert!(wanted_of(on), "{on:?}");
        }
        for off in ["", "0", "off", "no", "false", "maybe"] {
            assert!(!wanted_of(off), "{off:?}");
        }
    }
}

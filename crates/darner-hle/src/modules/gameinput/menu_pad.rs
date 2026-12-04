//! Observe the focused slot-zero pad for F1 and route button edges to its open menu.
use darner_gpu::SettingsPadMode;
use std::time::{Duration, Instant};

use super::{
    A, B, DOWN, LEFT, LEFT_SHOULDER, LEFT_STICK, PadState, RIGHT, RIGHT_SHOULDER, RIGHT_STICK, UP, X, Y,
};

const STICKS: u32 = LEFT_STICK | RIGHT_STICK;
const NAVIGATION: u32 = UP | DOWN | LEFT | RIGHT | A | B | X | Y | LEFT_SHOULDER | RIGHT_SHOULDER;
const CHORD_WINDOW: Duration = Duration::from_millis(250);
const TOGGLE: u16 = 0x70; // VK_F1

#[derive(Default)]
pub(super) struct MenuPad {
    previous: Option<u32>,
    chord_armed: bool,
    first_click: Option<Instant>,
    captured: u32,
    /// The arrow held since its press, when, and the presses it has made: it repeats,
    /// faster and faster, as a held arrow key does.
    repeat: Option<(u16, Instant, u32)>,
}

impl MenuPad {
    /// Cancel outstanding actions and forget edges on disconnect, owner change or focus loss.
    pub(super) fn disconnected(&mut self, notify: impl FnOnce(Option<u16>)) {
        if self.previous.take().is_some() {
            notify(None);
        }
        self.captured = 0;
        self.repeat = None;
        darner_gpu::settings_pad_reset_hold(false);
    }

    // Time qualifies only the overlay shortcut. Each stick bit passes through on every sample.
    fn shortcut(&mut self, sticks: u32, previous: u32, clock: impl FnOnce() -> Instant) -> bool {
        if sticks == 0 {
            self.chord_armed = true;
            self.first_click = None;
        } else if self.chord_armed && sticks != previous {
            if sticks != STICKS {
                self.first_click = Some(clock());
            } else {
                self.chord_armed = false;
                return self
                    .first_click
                    .is_none_or(|first| clock().saturating_duration_since(first) <= CHORD_WINDOW);
            }
        }
        false
    }

    pub(super) fn filter(
        &mut self,
        pad: &mut Option<PadState>,
        mode: SettingsPadMode,
        context: impl FnOnce() -> (bool, bool, bool),
        clock: impl FnOnce() -> Instant,
        notify: impl FnOnce(Option<u16>),
    ) {
        if mode == SettingsPadMode::Off {
            return;
        }
        let Some(pad) = pad else {
            self.disconnected(notify);
            return;
        };
        let (focused, open, pending) = context();
        if !focused {
            self.disconnected(notify);
            return;
        }
        let buttons = pad.buttons;
        let sticks = buttons & STICKS;
        let Some(previous) = self.previous.replace(buttons) else {
            self.first_click = None;
            self.chord_armed = sticks == 0;
            return;
        };
        let pressed = buttons & !previous & NAVIGATION;
        // Y held: the menu fills its reset ring (it asks to reset the tab when full).
        darner_gpu::settings_pad_reset_hold(open && !pending && buttons & NAVIGATION == Y);
        self.captured &= buttons;
        if mode == SettingsPadMode::StickShortcut && self.shortcut(sticks, previous & STICKS, clock)
        {
            notify(Some(TOGGLE));
        } else if open && !pending && pressed != 0 {
            self.captured |= pressed;
            // Settings can be saved immediately. Require a single navigation button.
            let key = key_of(buttons);
            self.repeat = key
                .filter(|k| (0x25..=0x28).contains(k))
                .map(|k| (k, Instant::now(), 1));
            if let Some(key) = key {
                notify(Some(key));
            }
        } else if open
            && !pending
            && let Some((held, since, made)) = self.repeat.as_mut()
        {
            if key_of(buttons) == Some(*held) {
                let due = darner_gpu::settings_pad_presses(since.elapsed());
                if due > *made {
                    *made = due;
                    notify(Some(*held));
                }
            } else {
                self.repeat = None;
            }
        } else if !open {
            self.repeat = None;
        }
        pad.buttons &= !self.captured;
    }
}

/// The menu key of a single navigation button held alone.
fn key_of(buttons: u32) -> Option<u16> {
    match buttons & NAVIGATION {
        UP => Some(0x26),    // VK_UP
        DOWN => Some(0x28),  // VK_DOWN
        LEFT => Some(0x25),  // VK_LEFT
        RIGHT => Some(0x27), // VK_RIGHT
        A => Some(0x0d),     // VK_RETURN
        B => Some(0x1b),     // VK_ESCAPE
        X => Some(0x20),     // VK_SPACE: the picked setting to its default
        Y => Some(0x46),     // F: held, the tab's settings (asked first)
        // The menu's tabs, as Page Up and Page Down.
        LEFT_SHOULDER => Some(0x21),  // VK_PRIOR
        RIGHT_SHOULDER => Some(0x22), // VK_NEXT
        _ => None,
    }
}

#[cfg(test)]
mod tests;

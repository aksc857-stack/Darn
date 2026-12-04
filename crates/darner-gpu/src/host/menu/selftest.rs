//! The F1 menu's self test in the game, for a run nobody is at the keyboard for:
//! `DARNER_MENU_SELFTEST=<folder>` (and `DARNER_MENU_SELFTEST_WAIT=<seconds>` before it
//! starts, 90 by default, for the game to load).
//!
//! It never touches the real keyboard or mouse: its keys go into the menu's own queue
//! ([`super::MENU_KEYS`]), as the key watch puts them, and its clicks are a cursor of its own
//! ([`cursor`]) that the menu reads instead of the real one. So it runs with the game window
//! behind others, and nothing it does reaches another window.
//!
//! It opens the menu, walks every tab and some rows, changes a few settings that apply at once
//! and puts them back, clicks the left and right arrows where they are drawn, closes and
//! opens again, and resizes the game's own window (never brought to the front) so the
//! picture's buffers are made again. Each step and what came of it goes to `selftest.log` in
//! the folder, with `PASS` or `FAIL` where there is something to check; the frame as shown,
//! the menu on it, to `NN-name.png` there. The last line is `END pass=.. fail=..`.
//!
//! Point `DARNER_MENU_FILE` at a copy of the settings when running it: it changes settings.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_ESCAPE, VK_F1, VK_LBUTTON, VK_LEFT, VK_RIGHT, VK_UP};

use super::{ITEMS, Menu, MenuKey};

/// What a step does.
#[derive(Clone, Copy, Debug)]
enum Do {
    /// A key into the menu's queue.
    Key(u16),
    /// The menu's row picked moved down until it is the setting named (at most 40 presses).
    DownTo(&'static str),
    /// A click on the left (false) or right arrow of the row picked, where the last picture drew it.
    Click(bool),
    /// The frame as shown saved, by this name.
    Shot(&'static str),
    /// The game's window resized to this client size (not brought to the front).
    Resize(u32, u32),
    /// Its old size back.
    Restore,
    /// A pause, in steps.
    Wait(u32),
}

/// What to check after a step: the step's outcome is read at the next one.
#[derive(Clone, Copy, Debug)]
enum Check {
    None,
    Open(bool),
    /// The tab shown moved by this much (wrapping round the 7).
    TabBy(isize),
    /// The row picked is this setting.
    At(&'static str),
    /// The value of the row picked changed.
    Changed,
    /// The value of the row picked is what it was before the step marked [`Check::Remember`].
    Back,
    /// The value is remembered here for [`Check::Back`].
    Remember,
    /// The picture's buffers are this size.
    Size,
}

const TABS: usize = 7;

fn script() -> Vec<(Do, Check)> {
    use Check as C;
    use Do as D;
    let mut s = vec![
        (D::Wait(2), C::None),
        (D::Key(VK_F1), C::Open(true)),
        (D::Wait(2), C::None),
        (D::Shot("abierto"), C::None),
    ];
    // Every tab forward, then back again, a picture of each.
    for _ in 0..TABS {
        s.push((D::Key(super::VK_E), C::TabBy(1)));
        s.push((D::Shot("pestana"), C::None));
    }
    for _ in 0..TABS {
        s.push((D::Key(super::VK_Q), C::TabBy(-1)));
    }
    // Rows: down and up.
    s.extend([(D::Key(VK_DOWN), C::None), (D::Key(VK_DOWN), C::None), (D::Key(VK_UP), C::None)]);
    // The menu's language with the keys: forward, then back.
    s.extend([
        (D::DownTo(darner_core::i18n::LANGUAGE), C::At(darner_core::i18n::LANGUAGE)),
        (D::Wait(1), C::Remember),
        (D::Key(VK_RIGHT), C::Changed),
        (D::Shot("idioma-cambiado"), C::None),
        (D::Key(VK_LEFT), C::Back),
        // With the mouse, on the arrows as drawn (the left one used to step forward).
        (D::Wait(1), C::Remember),
        (D::Click(false), C::Changed),
        (D::Click(true), C::Back),
        (D::Shot("idioma-clics"), C::None),
    ]);
    // The menu's see-through: two forward, two back, a click on each arrow.
    s.extend([
        (D::DownTo(super::look::SEE), C::At(super::look::SEE)),
        (D::Wait(1), C::Remember),
        (D::Key(VK_RIGHT), C::Changed),
        (D::Shot("transparencia"), C::None),
        (D::Key(VK_LEFT), C::Back),
        (D::Wait(1), C::Remember),
        (D::Click(true), C::Changed),
        (D::Click(false), C::Back),
    ]);
    // Closed and opened again.
    s.extend([
        (D::Key(VK_ESCAPE), C::Open(false)),
        (D::Wait(2), C::None),
        (D::Key(VK_F1), C::Open(true)),
        (D::Wait(2), C::None),
        (D::Shot("reabierto"), C::None),
    ]);
    // Other sizes of the game's window, the menu open: its buffers made again each time.
    for (w, h, name) in [(1280, 720, "1280x720"), (1600, 900, "1600x900"), (2560, 1440, "2560x1440")] {
        s.push((D::Resize(w, h), C::None));
        s.push((D::Wait(8), C::Size));
        s.push((D::Key(super::VK_E), C::TabBy(1)));
        s.push((D::Wait(2), C::None));
        s.push((D::Shot(name), C::None));
    }
    s.extend([
        (D::Restore, C::None),
        (D::Wait(8), C::Size),
        (D::Shot("tamano-original"), C::None),
        (D::Key(VK_ESCAPE), C::Open(false)),
        (D::Wait(2), C::None),
    ]);
    s
}

struct Test {
    folder: PathBuf,
    log: std::fs::File,
    script: Vec<(Do, Check)>,
    at: usize,
    next: Instant,
    waiting: u32,
    /// For the check of the step done last: the tab and the value of the row picked before it.
    before: (Option<usize>, String),
    remembered: String,
    cursor: Option<(u32, u32)>,
    shots: u32,
    window: Option<(isize, (i32, i32, i32, i32))>,
    pass: u32,
    fail: u32,
    ended: bool,
}

static TEST: Mutex<Option<Test>> = Mutex::new(None);
/// The self test's cursor, in the picture's pixels, while one of its clicks is under way.
static CURSOR: Mutex<Option<(u32, u32)>> = Mutex::new(None);
/// Time between steps: a few frames even at 20 fps.
const STEP: Duration = Duration::from_millis(400);

/// The self test's cursor, which the menu reads instead of the real one while it clicks.
pub(super) fn cursor() -> Option<(u32, u32)> {
    *CURSOR.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the self test is asked for.
fn wanted() -> Option<PathBuf> {
    std::env::var_os("DARNER_MENU_SELFTEST").filter(|v| !v.is_empty()).map(PathBuf::from)
}

impl Test {
    fn say(&mut self, line: &str) {
        let _ = writeln!(self.log, "{line}");
        let _ = self.log.flush();
        tracing::info!(target: "menu_selftest", "{line}");
    }

    fn verdict(&mut self, ok: bool, what: &str) {
        if ok {
            self.pass += 1;
        } else {
            self.fail += 1;
        }
        let line = format!("  {} {what}", if ok { "PASS" } else { "FAIL" });
        self.say(&line);
    }
}

impl Menu {
    /// One look at the self test, at the start of every frame: the next step when its time has come.
    pub(super) fn selftest_tick(&mut self) {
        let mut guard = TEST.lock().unwrap_or_else(|e| e.into_inner());
        if guard.is_none() {
            let Some(folder) = wanted() else { return };
            static STARTED: std::sync::Once = std::sync::Once::new();
            let mut first = false;
            STARTED.call_once(|| first = true);
            if !first {
                return;
            }
            let _ = std::fs::create_dir_all(&folder);
            let Ok(log) = std::fs::File::create(folder.join("selftest.log")) else { return };
            let wait = std::env::var("DARNER_MENU_SELFTEST_WAIT").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(90);
            let mut t = Test {
                folder,
                log,
                script: script(),
                at: 0,
                next: Instant::now() + Duration::from_secs(wait),
                waiting: 0,
                before: (None, String::new()),
                remembered: String::new(),
                cursor: None,
                shots: 0,
                window: None,
                pass: 0,
                fail: 0,
                ended: false,
            };
            t.say(&format!("F1 self test: {} steps, starting in {wait} s", t.script.len()));
            *guard = Some(t);
        }
        let Some(t) = guard.as_mut() else { return };
        if t.ended || Instant::now() < t.next {
            return;
        }
        t.next = Instant::now() + STEP;
        // The click of the step before has been read by now: the real cursor again.
        *CURSOR.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if t.waiting > 0 {
            t.waiting -= 1;
            return;
        }
        // What the step before did.
        if t.at > 0 {
            let check = t.script[t.at - 1].1;
            self.selftest_check(t, check);
        }
        if t.at == t.script.len() {
            let line = format!("END pass={} fail={}", t.pass, t.fail);
            t.say(&line);
            t.ended = true;
            return;
        }
        let (step, check) = t.script[t.at];
        t.at += 1;
        t.before = (self.look_tab(), self.values.get(self.at).cloned().unwrap_or_default());
        if matches!(check, Check::Remember) {
            t.remembered = t.before.1.clone();
        }
        let row = ITEMS.get(self.at).map_or("(action)", |i| i.var);
        let line = format!("#{:02} {step:?} | row={row} value={:?} | {}", t.at, t.before.1, self.look_status());
        t.say(&line);
        let push = |vk: u16| super::MENU_KEYS.lock().unwrap_or_else(|e| e.into_inner()).push(MenuKey::Keyboard(vk));
        match step {
            Do::Key(vk) => push(vk),
            Do::DownTo(var) => {
                let mut presses = 0;
                let mut at = self.at;
                let rows = self.look_tab().map(|tab| self.look_rows(tab)).unwrap_or_default();
                // Where the row picked will be after each press, as the menu moves it in this tab.
                while ITEMS.get(at).is_none_or(|i| i.var != var) && presses < 40 {
                    let i = rows.iter().position(|r| *r == at).map_or(0, |i| (i + 1) % rows.len().max(1));
                    at = rows.get(i).copied().unwrap_or(at);
                    presses += 1;
                }
                for _ in 0..presses {
                    push(VK_DOWN);
                }
            }
            Do::Click(forward) => match self.look_click_at(self.at, forward) {
                Some(pos) => {
                    *CURSOR.lock().unwrap_or_else(|e| e.into_inner()) = Some(pos);
                    t.cursor = Some(pos);
                    t.say(&format!("  click at {pos:?}"));
                    push(VK_LBUTTON);
                }
                None => t.verdict(false, "no arrow to click on this row"),
            },
            Do::Shot(name) => {
                t.shots += 1;
                let path = t.folder.join(format!("{:02}-{name}.png", t.shots));
                crate::screenshot::request_after_overlays(path);
            }
            Do::Resize(w, h) => t.window = resize(Some((w, h)), t.window),
            Do::Restore => t.window = resize(None, t.window),
            Do::Wait(n) => t.waiting = n.saturating_sub(1),
        }
    }

    fn selftest_check(&self, t: &mut Test, check: Check) {
        let value = self.values.get(self.at).cloned().unwrap_or_default();
        match check {
            Check::None | Check::Remember => {}
            Check::Open(want) => t.verdict(Menu::open() == want, &format!("menu open = {want}")),
            Check::TabBy(by) => {
                let (Some(was), Some(now)) = (t.before.0, self.look_tab()) else {
                    t.verdict(false, "no tab (classic box?)");
                    return;
                };
                let want = (was as isize + by).rem_euclid(TABS as isize) as usize;
                t.verdict(now == want, &format!("tab {was} -> {now} (want {want})"));
            }
            Check::At(var) => {
                let now = ITEMS.get(self.at).map_or("(action)", |i| i.var);
                t.verdict(now == var, &format!("row picked {now} (want {var})"));
            }
            Check::Changed => t.verdict(value != t.before.1, &format!("value {:?} -> {value:?} changed", t.before.1)),
            Check::Back => t.verdict(value == t.remembered, &format!("value {value:?} back to {:?}", t.remembered)),
            Check::Size => {
                let status = self.look_status();
                let want = format!("buffers={}x{}", self.backbuffer.0, self.backbuffer.1);
                t.verdict(status.contains(&want) && status.contains("misses=0"), &format!("picture {:?}: {status}", self.backbuffer));
            }
        }
    }
}

/// The game's own top-level window: the visible one of this process.
pub(super) fn game_window() -> Option<isize> {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::core::BOOL;
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, IsWindowVisible};
    unsafe extern "system" fn each(hwnd: HWND, found: LPARAM) -> BOOL {
        let mut pid = 0;
        // SAFETY: plain queries; `found` points at the caller's `Option<isize>`.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == std::process::id() && IsWindowVisible(hwnd).as_bool() {
                *(found.0 as *mut Option<isize>) = Some(hwnd.0 as isize);
                return BOOL(0);
            }
        }
        BOOL(1)
    }
    let mut found: Option<isize> = None;
    // SAFETY: the callback writes only into `found`, which outlives the call.
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut found as *mut _ as isize));
    }
    found
}

/// The game's window to `size` (its client area), or back to how it was; never activated nor
/// raised. What it was, for the way back.
fn resize(size: Option<(u32, u32)>, was: Option<(isize, (i32, i32, i32, i32))>) -> Option<(isize, (i32, i32, i32, i32))> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{AdjustWindowRectEx, GWL_EXSTYLE, GWL_STYLE, GetWindowLongW, GetWindowRect, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER, SWP_NOZORDER, SetWindowPos, WINDOW_EX_STYLE, WINDOW_STYLE};
    let hwnd_raw = was.map(|w| w.0).or_else(game_window)?;
    let hwnd = HWND(hwnd_raw as *mut _);
    // Asked, not waited for: the window's thread may be waiting on this one (the frame's),
    // and a SetWindowPos that waits for it hung the game (first run in the game, 03-12).
    let flags = SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOMOVE;
    // SAFETY: plain window queries and a resize of our own process's window.
    unsafe {
        match size {
            Some((w, h)) => {
                let mut old = RECT::default();
                let _ = GetWindowRect(hwnd, &mut old);
                let mut r = RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 };
                let style = WINDOW_STYLE(GetWindowLongW(hwnd, GWL_STYLE) as u32);
                let ex = WINDOW_EX_STYLE(GetWindowLongW(hwnd, GWL_EXSTYLE) as u32);
                let _ = AdjustWindowRectEx(&mut r, style, false, ex);
                let _ = SetWindowPos(hwnd, None, 0, 0, r.right - r.left, r.bottom - r.top, flags);
                Some((hwnd_raw, was.map_or((old.left, old.top, old.right - old.left, old.bottom - old.top), |w| w.1)))
            }
            None => {
                let (_, (_, _, w, h)) = was?;
                let _ = SetWindowPos(hwnd, None, 0, 0, w, h, flags);
                None
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_finds_its_rows_and_ends_closed() {
        let s = script();
        assert!(matches!(s.last(), Some((Do::Wait(_), _))));
        assert!(s.iter().any(|(_, c)| matches!(c, Check::Open(false))));
        // The rows it walks to are in the first tab, where it is when it looks for them.
        let mut m = super::super::tests::blank_menu();
        m.look = Some(Box::new(super::super::look::State::new()));
        let rows = m.look_rows(0);
        for (step, _) in &s {
            if let Do::DownTo(var) = step {
                assert!(rows.iter().any(|r| ITEMS[*r].var == *var), "{var} not in the first tab");
            }
        }
    }
}

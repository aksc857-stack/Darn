//! The launcher: a window `darner play` shows before the game, at every start unless the
//! settings file says `DARNER_MENU_LAUNCHER=0` (its "Show at start" box, or F1's LAUNCHER AT
//! START row). It shows what the next start uses, and has PLAY, the F1 menu's settings (the
//! same page, drawn in this window, with the mouse, the keyboard and a pad), a check for a
//! newer release, and PRELOAD SHADERS (`darner play` then runs its own preload window,
//! `apps/darner/src/preload_ui.rs`).
//!
//! Ported from the launcher of the VIctory fork (`victory launcher`, a process of its own
//! started by `scripts\play-nvidia.ps1`, whose exit code said what was picked). Here it runs
//! in `darner play`'s process before the settings become switches, and says what was picked
//! as a [`LauncherChoice`]. Its settings are read as the next start will set them (play's
//! defaults with the settings file over them, given by `darner play`), not from this
//! process's environment, and saved to the same `darner-settings.txt` as F1's. Changes are
//! held until PLAY (or the way back from the settings asks to save them), not saved one by
//! one as in the game.
//!
//! Drawn with the F1 menu's canvas and colours (`font.rs`: GDI text, shapes with smoothed
//! edges, the PINK to CYAN gradient). The banner at the top is empty (a gradient and "Click
//! to add an image") until the player picks a picture of their own: the game's art is not
//! used. A picked one is copied beside the settings file (`launcher-banner.*`, in
//! `%LOCALAPPDATA%\darner`, never in the repository) and decoded by Windows' own WIC. "Edit
//! image" moves it (drag) and zooms it (wheel); the framing is kept beside it.
//!
//! The window is per-monitor DPI aware on its own thread only
//! (`SetThreadDpiAwarenessContext`): the process's awareness is set later, once, by
//! `darner-hle`'s `lifecycle.rs` for the game's window, and a process-wide call here would
//! have taken that call's place.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, DIB_RGB_COLORS, EndPaint, InvalidateRect, PAINTSTRUCT, ScreenToClient, SetDIBitsToDevice,
};
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

use super::super::font::{Canvas, Face, Rgb, mix, theme};
#[path = "launcher_shapes.rs"]
mod shapes;

use super::{BOX_H, ITEMS, LAUNCHER_ROW, Layout, Leave, Menu, followed, merged_settings, render_hits, shown_value, tr, write_whole};

/// What the player picked in the launcher's window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LauncherChoice {
    /// Start the game (PLAY, Enter).
    Play,
    /// The window was closed: nothing is started.
    Quit,
    /// Preload the shaders (`preload_ui`), then start the game.
    Preload,
}

/// What the window needs from `darner play`.
pub struct LauncherSetup {
    /// The settings file (`darner-settings.txt`) the window saves to.
    pub file: PathBuf,
    /// Every switch the next start would set (play's defaults, the settings file over them),
    /// read again after RESET ALL.
    pub values: Box<dyn Fn() -> BTreeMap<String, String>>,
    /// Asks whether a newer release is out; the line to show (run on a thread of its own).
    pub update: fn() -> String,
    /// CLEAR SHADER CACHE: deletes the shaders made so far in the cache the start would use;
    /// the bytes freed, or why not. The window stays.
    pub clear_shaders: Box<dyn Fn() -> Result<u64, String>>,
    /// Other pads' buttons in XInput's layout (the PlayStation pads, read over HID), beside
    /// the XInput pads the window reads itself; `None`: those are off.
    pub pad: Option<fn() -> u16>,
}

/// The first page's design: 2150 by 1272 units, laid over the window's width.
const DESIGN: (f32, f32) = (2150.0, 1272.0);
const BANNER_H: f32 = 466.0;
/// The banner's own picture, if one was picked: this name with its type's extension.
const BANNER_NAME: &str = "launcher-banner";
/// "Click to add an image" (or, with one, "Edit image"): where a click picks the banner's picture.
const IMAGE_BOX: (f32, f32, f32, f32) = (430.0, 190.0, 1010.0, 270.0);
const CHANGE_BOX: (f32, f32, f32, f32) = (24.0, 20.0, 300.0, 84.0);
/// The edit mode's buttons, in their order, and the zoom's range.
const EDIT_BUTTONS: [&str; 5] = ["launcher.edit.change", "launcher.edit.remove", "launcher.edit.reset", "launcher.edit.cancel", "launcher.edit.done"];
const ZOOM_MOST: f32 = 6.0;
/// How strongly the banner's picture is tinted toward the menu's colours.
const TINT: f32 = 0.35;
const PLAY_BOX: (f32, f32, f32, f32) = (794.0, 801.0, 1358.0, 947.0);
/// Darner's logo (the project owner's picture, `docs/darner-logo.png`, listed in
/// `docs/asset-policy.md`): drawn on the banner's right, with its transparency.
const LOGO: &[u8] = include_bytes!("../../../../docs/darner-logo.png");
/// Where the logo goes (its height decides its width): the build's line is put left of it.
const LOGO_BOX: (f32, f32, f32, f32) = (1500.0, 200.0, 1930.0, 452.0);
const BOTTOM_Y: f32 = 1196.0;
/// The link and Preload shaders, one above the other, under PLAY.
const LINK_Y: f32 = BOTTOM_Y - 30.0;
const BUILD_Y: f32 = BOTTOM_Y + 34.0;
const GEAR: (f32, f32, f32) = (2023.0, 1190.0, 52.0);
const CLOSE_BOX: (f32, f32, f32, f32) = (2060.0, 18.0, 2132.0, 90.0);
/// The settings page's close (X) and its way back (an arrow) in its top right corner, in the
/// settings box's units (`menu.rs`'s `BOX_W` by `BOX_H`).
const SETTINGS_CLOSE: (f32, f32, f32, f32) = (1120.0, 18.0, 1162.0, 60.0);
const BACK_BOX: (f32, f32, f32, f32) = (1062.0, 18.0, 1104.0, 60.0);
/// The link's address.
const LINK: &str = "https://git.gtahub.st/TrustNo1/Darner";
/// Posted to the window: show the file picker outside the click's handling; redraw.
const PICK_IMAGE: u32 = WM_APP + 1;
const REDRAW: u32 = WM_APP;
/// The timer that reads the pad and listens for a key binding.
const PAD_TIMER: usize = 7;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Spot {
    Play,
    Settings,
    Updates,
    Link,
    Build,
    Show,
    Close,
    Image,
}

/// How the banner's picture sits in it: its zoom over just covering the banner, and the
/// picture's point (0 to 1 across and down) at the banner's middle.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Framing {
    zoom: f32,
    cx: f32,
    cy: f32,
}

impl Default for Framing {
    fn default() -> Framing {
        Framing { zoom: 1.0, cx: 0.5, cy: 0.5 }
    }
}

/// The banner's picture, decoded (0x00RRGGBB).
struct Picture {
    w: u32,
    h: u32,
    pixels: Vec<u32>,
}

/// Editing the banner's picture: the framing before (for Cancel), and a drag under way (where
/// it began, and the framing then).
struct Edit {
    before: Framing,
    drag: Option<(i32, i32, Framing)>,
}

struct State {
    setup: LauncherSetup,
    menu: Menu,
    /// The window's size in pixels: the settings box's at `menu.launcher`'s scale.
    size: (u32, u32),
    settings: bool,
    hover: Option<Spot>,
    hover_back: bool,
    hover_close: bool,
    /// The update check's answer, written by its thread.
    updates: Arc<Mutex<String>>,
    /// The banner as drawn last, and for what height and framing.
    banner: Option<Vec<u32>>,
    banner_for: Option<(u32, Framing)>,
    /// The logo as drawn last (width, height, premultiplied 0xAARRGGBB), and the box height in
    /// pixels it was decoded for (0: not yet).
    logo: Option<(u32, u32, Vec<u32>)>,
    logo_for: u32,
    /// The banner's picture (looked for once: `picture_read`), and how it sits.
    picture: Option<Picture>,
    picture_read: bool,
    framing: Framing,
    edit: Option<Edit>,
    edit_hits: Vec<[i32; 4]>,
    /// Where the mouse was last (pixels).
    mouse: (i32, i32),
    /// Leaving the settings with changes not saved: the question shown, and its button picked
    /// (0 save, 1 don't save); where its buttons are, as last drawn.
    confirm: Option<usize>,
    confirm_hits: Vec<[i32; 4]>,
    /// What was picked; none when the window closes otherwise (quit).
    choice: Option<LauncherChoice>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// The launcher's menu: the settings the next start uses, at `pct` percent.
fn launcher_menu(setup: &LauncherSetup, pct: u32) -> Menu {
    let values = (setup.values)();
    let get = |var: &str| values.get(var).cloned().or_else(|| std::env::var(var).ok()).unwrap_or_default();
    let mut menu = Menu::with_values(Menu::read_values(get));
    menu.launcher = Some(pct);
    menu.file = Some(setup.file.clone());
    let layout = Layout::new(pct);
    menu.backbuffer = (layout.width, layout.height);
    menu.read_imports();
    menu
}

/// Writes `value` for the launcher's row (shown at start: "", hidden: "0") into the settings file.
fn write_shown(file: &Path, value: &str) -> std::io::Result<()> {
    let target = followed(file)?;
    let previous = match std::fs::read_to_string(&target) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    if let Some(dir) = target.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    write_whole(&target, merged_settings(&previous, &[(LAUNCHER_ROW, value)]).as_bytes())
}

/// One line of what the next start uses.
fn summary(menu: &Menu) -> String {
    let label = |var: &str| ITEMS.iter().position(|i| i.var == var).map(|i| shown_value(&ITEMS[i], &menu.values[i])).unwrap_or_default();
    let nice = |var: &str| super::nice(&label(var));
    let mut parts = Vec::new();
    if !matches!(menu.value(super::PRESET), "" | "custom") {
        parts.push(nice(super::PRESET));
    }
    if menu.value(super::CONSOLE) == "series-s" {
        parts.push(format!("{} {}", nice(super::CONSOLE), nice(super::S_RES)));
    } else {
        parts.push(nice(super::X_RES));
    }
    match menu.value(super::DLSS) {
        "" | "off" => parts.push(tr("launcher.summary.no_dlss").to_owned()),
        "dlaa" => parts.push("DLAA".to_owned()),
        _ => parts.push(darner_core::i18n::format("launcher.summary.dlss", &[&nice(super::DLSS)])),
    }
    match menu.value(super::FRAMEGEN) {
        "" | "0" => {}
        n => parts.push(darner_core::i18n::format("launcher.summary.frame_generation", &[&format!("{n}x")])),
    }
    if let Ok(fps) = menu.value("DARNER_MENU_FPS").parse::<u32>()
        && fps < 1000
    {
        parts.push(darner_core::i18n::format("launcher.summary.fps_cap", &[&fps]));
    }
    if !matches!(menu.value(super::RT), "" | "off") {
        parts.push(darner_core::i18n::format("launcher.summary.ray_tracing", &[&nice(super::RT)]));
    }
    parts.push(tr(if menu.value("DARNER_FULLSCREEN") == "1" { "launcher.summary.fullscreen" } else { "launcher.summary.window" }).to_owned());
    parts.join("  |  ")
}

/// The banner's picture, if one was picked, beside the settings file.
fn banner_file(folder: &Path) -> Option<PathBuf> {
    std::fs::read_dir(folder)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| p.file_stem().is_some_and(|n| n == BANNER_NAME) && p.is_file())
}

/// The picture (JPEG, PNG, BMP, GIF) decoded at the size `size` gives for its own (0x00RRGGBB).
fn decode(picture: &[u8], size: impl FnOnce(u32, u32) -> (u32, u32)) -> Option<(u32, u32, Vec<u32>)> {
    decode_as(picture, size, false)
}

/// As [`decode`], with `alpha` keeping the picture's transparency: 0xAARRGGBB, premultiplied.
fn decode_as(picture: &[u8], size: impl FnOnce(u32, u32) -> (u32, u32), alpha: bool) -> Option<(u32, u32, Vec<u32>)> {
    // SAFETY: COM on this thread, then WIC's own calls on a picture in memory that outlives them.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let factory: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = factory.CreateStream().ok()?;
        stream.InitializeFromMemory(picture).ok()?;
        let decoder = factory.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut iw, mut ih) = (0, 0);
        frame.GetSize(&mut iw, &mut ih).ok()?;
        if iw == 0 || ih == 0 {
            return None;
        }
        let (w, h) = size(iw, ih);
        let scaler = factory.CreateBitmapScaler().ok()?;
        scaler.Initialize(&frame, w, h, WICBitmapInterpolationModeHighQualityCubic).ok()?;
        let converter = factory.CreateFormatConverter().ok()?;
        let format = if alpha { &GUID_WICPixelFormat32bppPBGRA } else { &GUID_WICPixelFormat32bppBGR };
        converter.Initialize(&scaler, format, WICBitmapDitherTypeNone, None::<&IWICPalette>, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let mut bytes = vec![0u8; (w * h * 4) as usize];
        converter.CopyPixels(std::ptr::null(), w * 4, &mut bytes).ok()?;
        Some((w, h, bytes.chunks_exact(4).map(|p| u32::from_le_bytes([p[0], p[1], p[2], if alpha { p[3] } else { 0 }])).collect()))
    }
}

/// The picture's pixels per banner pixel at zoom 1: just covering a banner `w` by `h`.
fn cover_scale(picture: &Picture, w: u32, h: u32) -> f32 {
    (w as f32 / picture.w as f32).max(h as f32 / picture.h as f32)
}

/// `framing` with its zoom in range and the picture still covering the banner.
fn clamped(framing: Framing, picture: &Picture, w: u32, h: u32) -> Framing {
    let zoom = framing.zoom.clamp(1.0, ZOOM_MOST);
    let k = cover_scale(picture, w, h) * zoom;
    // Half the banner, as a share of the picture.
    let (hx, hy) = (w as f32 / 2.0 / k / picture.w as f32, h as f32 / 2.0 / k / picture.h as f32);
    let keep = |c: f32, half: f32| if half >= 0.5 { 0.5 } else { c.clamp(half, 1.0 - half) };
    Framing { zoom, cx: keep(framing.cx, hx), cy: keep(framing.cy, hy) }
}

/// The banner `w` by `h` pixels: the picture as `framing` places it, sampled between its pixels.
fn framed(picture: &Picture, framing: Framing, w: u32, h: u32) -> Vec<u32> {
    let k = cover_scale(picture, w, h) * framing.zoom;
    let (cx, cy) = (framing.cx * picture.w as f32, framing.cy * picture.h as f32);
    let at = |x: i32, y: i32| picture.pixels[(y.clamp(0, picture.h as i32 - 1) as u32 * picture.w + x.clamp(0, picture.w as i32 - 1) as u32) as usize];
    let mut out = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        let sy = cy + (y as f32 + 0.5 - h as f32 / 2.0) / k - 0.5;
        let (y0, fy) = (sy.floor() as i32, sy - sy.floor());
        for x in 0..w {
            let sx = cx + (x as f32 + 0.5 - w as f32 / 2.0) / k - 0.5;
            let (x0, fx) = (sx.floor() as i32, sx - sx.floor());
            let (a, b, c, d) = (at(x0, y0), at(x0 + 1, y0), at(x0, y0 + 1), at(x0 + 1, y0 + 1));
            let ch = |shift: u32| {
                let v = |p: u32| ((p >> shift) & 0xFF) as f32;
                let top = v(a) + (v(b) - v(a)) * fx;
                let bottom = v(c) + (v(d) - v(c)) * fx;
                ((top + (bottom - top) * fy).round() as u32).min(255)
            };
            out.push(ch(16) << 16 | ch(8) << 8 | ch(0));
        }
    }
    out
}

fn read_framing(file: &Path) -> Framing {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let n: Vec<f32> = text.split_whitespace().filter_map(|v| v.parse().ok()).collect();
    match n[..] {
        [zoom, cx, cy] if zoom.is_finite() && cx.is_finite() && cy.is_finite() => Framing { zoom, cx, cy },
        _ => Framing::default(),
    }
}

/// Asks for a picture (Windows' own file picker) and keeps a copy of it as the banner's, in
/// `folder`; whether one was picked.
fn pick_banner(hwnd: HWND, folder: &Path) -> bool {
    use windows::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW};
    let mut file = vec![0u16; 2048];
    let filter: Vec<u16> = format!("{} (*.jpg, *.png, *.bmp, *.gif)\0*.jpg;*.jpeg;*.png;*.bmp;*.gif\0\0", tr("launcher.edit.pictures")).encode_utf16().collect();
    let title: Vec<u16> = format!("{}\0", tr("launcher.edit.pick_title")).encode_utf16().collect();
    let mut ask = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: windows::core::PCWSTR(filter.as_ptr()),
        lpstrFile: windows::core::PWSTR(file.as_mut_ptr()),
        nMaxFile: file.len() as u32,
        lpstrTitle: windows::core::PCWSTR(title.as_ptr()),
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    // SAFETY: the structure and its buffers live through the call.
    if !unsafe { GetOpenFileNameW(&mut ask) }.as_bool() {
        return false;
    }
    let picked = PathBuf::from(String::from_utf16_lossy(&file[..file.iter().position(|&c| c == 0).unwrap_or(0)]));
    let Ok(bytes) = std::fs::read(&picked) else { return false };
    // Only a picture WIC reads is kept.
    if decode(&bytes, |_, _| (8, 8)).is_none() {
        return false;
    }
    let _ = std::fs::create_dir_all(folder);
    remove_banner(folder);
    let ext = picked.extension().map_or("jpg".to_owned(), |e| e.to_string_lossy().to_ascii_lowercase());
    std::fs::write(folder.join(format!("{BANNER_NAME}.{ext}")), bytes).is_ok()
}

/// Removes the banner's picture and its framing from `folder`.
fn remove_banner(folder: &Path) {
    while let Some(old) = banner_file(folder) {
        if std::fs::remove_file(old).is_err() {
            break;
        }
    }
    let _ = std::fs::remove_file(folder.join("launcher-banner-framing.txt"));
}

/// `colour` over the pixel at (`x`, `y`) of a canvas `w` pixels wide by `alpha`.
fn blend(buf: &mut [u8], w: u32, (x, y): (i32, i32), colour: Rgb, alpha: f32) {
    if x < 0 || y < 0 || x as u32 >= w || alpha <= 0.0 {
        return;
    }
    let at = (y as usize * w as usize + x as usize) * 4;
    let Some(px) = buf.get_mut(at..at + 4) else { return };
    let a = alpha.min(1.0);
    let m = |old: u8, new: u8| (f32::from(old) + (f32::from(new) - f32::from(old)) * a).round() as u8;
    px[0] = m(px[0], colour.2);
    px[1] = m(px[1], colour.1);
    px[2] = m(px[2], colour.0);
    px[3] = 0xFF;
}

/// A gear in `colour` at `alpha`, centred on (`cx`, `cy`) with radius `r` (pixels).
fn gear(c: &mut Canvas, (cx, cy, r): (f32, f32, f32), colour: Rgb, alpha: f32) {
    let w = c.width;
    let buf = c.pixels_mut();
    for py in (cy - r - 2.0) as i32..=(cy + r + 2.0) as i32 {
        for px in (cx - r - 2.0) as i32..=(cx + r + 2.0) as i32 {
            let (dx, dy) = (px as f32 + 0.5 - cx, py as f32 + 0.5 - cy);
            let d = (dx * dx + dy * dy).sqrt();
            let a = dy.atan2(dx);
            // Eight teeth: the outline is out at the teeth, in between them.
            let tooth = ((8.0 * a).cos() - 0.1) / 0.5;
            let outer = r * (0.74 + 0.26 * tooth.clamp(0.0, 1.0));
            let cover = (outer - d + 0.5).clamp(0.0, 1.0) * (d - r * 0.34 + 0.5).clamp(0.0, 1.0);
            blend(buf, w, (px, py), colour, cover * alpha);
        }
    }
}

/// Outlines ([`shapes`], design units) filled (non-zero winding) with smoothed edges, at `s`
/// pixels a unit, in the accents' gradient across them (`from` at their left, `to` at their right).
fn fill_shape(c: &mut Canvas, s: f32, contours: &[&[[f32; 2]]], from: Rgb, to: Rgb) {
    const SUB: usize = 4;
    let (mut x_lo, mut x_hi, mut y_lo, mut y_hi) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
    for p in contours.iter().flat_map(|c| c.iter()) {
        (x_lo, x_hi, y_lo, y_hi) = (x_lo.min(p[0]), x_hi.max(p[0]), y_lo.min(p[1]), y_hi.max(p[1]));
    }
    let (px0, px1) = ((x_lo * s).floor() as i32, (x_hi * s).ceil() as i32 + 1);
    let w = c.width;
    let buf = c.pixels_mut();
    let mut cover = vec![0f32; (px1 - px0).max(0) as usize];
    let mut xs: Vec<(f32, i32)> = Vec::new();
    for py in (y_lo * s).floor() as i32..=(y_hi * s).ceil() as i32 {
        cover.iter_mut().for_each(|v| *v = 0.0);
        for sub in 0..SUB {
            let y = (py as f32 + (sub as f32 + 0.5) / SUB as f32) / s;
            xs.clear();
            for contour in contours {
                for i in 0..contour.len() {
                    let (a, b) = (contour[i], contour[(i + 1) % contour.len()]);
                    if (a[1] <= y) != (b[1] <= y) {
                        let winding = if b[1] > a[1] { 1 } else { -1 };
                        xs.push(((a[0] + (y - a[1]) / (b[1] - a[1]) * (b[0] - a[0])) * s, winding));
                    }
                }
            }
            xs.sort_by(|a, b| a.0.total_cmp(&b.0));
            // Inside where the outlines wind around (overlapping outlines stay filled).
            let mut winding = 0;
            let mut left = 0.0;
            for &(x, turn) in &xs {
                if winding == 0 {
                    left = x;
                }
                winding += turn;
                if winding == 0 {
                    for px in left.floor() as i32..x.ceil() as i32 {
                        let part = (x.min(px as f32 + 1.0) - left.max(px as f32)).clamp(0.0, 1.0);
                        if let Some(v) = cover.get_mut((px - px0) as usize) {
                            *v += part / SUB as f32;
                        }
                    }
                }
            }
        }
        let span = ((x_hi - x_lo) * s).max(1.0);
        for (i, &a) in cover.iter().enumerate() {
            if a > 0.0 {
                let x = px0 + i as i32;
                let rgb = mix(from, to, (x as f32 - x_lo * s) / span);
                blend(buf, w, (x, py), rgb, a.min(1.0));
            }
        }
    }
}

/// A line of round dots from `a` to `b` (pixels), `dot` in radius.
fn stroke(c: &mut Canvas, a: (f32, f32), b: (f32, f32), dot: f32, colour: Rgb, alpha: f32) {
    let steps = (((b.0 - a.0).powi(2) + (b.1 - a.1).powi(2)).sqrt() / (dot * 0.6)).ceil().max(1.0) as usize;
    for i in 0..=steps {
        let t = i as f32 / steps as f32;
        let (x, y) = (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t);
        c.round_rect((x - dot, y - dot, x + dot, y + dot), dot, colour, colour, alpha, None);
    }
}

/// `text` with its middle at `mid`, over a shadow `shadow` pixels down and right (0: none);
/// how wide it is.
#[allow(clippy::too_many_arguments)]
fn say(c: &mut Canvas, x: i32, mid: i32, text: &str, face: Face, colour: Rgb, from_right: bool, shadow: i32) -> i32 {
    if shadow > 0 {
        c.text_mid(x + shadow, mid + shadow, text, face, theme::SHADOW, from_right);
    }
    c.text_mid(x, mid, text, face, colour, from_right)
}

/// A box in the middle of a picture `page` pixels in size, `k` pixels a unit: a title, lines
/// and buttons (`picked` filled with the accents' gradient); where its buttons are.
fn dialog(c: &mut Canvas, page: (f32, f32), k: f32, title: &str, lines: &[&str], buttons: &[&str], picked: usize) -> Vec<[i32; 4]> {
    let face = |size: f32, bold: bool| Face::ui(((size * k).round() as u32).max(8), bold);
    c.shade((0.0, 0.0, page.0, page.1), theme::SHADOW, theme::SHADOW, 0.6, 0.6);
    let height = 112.0 + 34.0 * lines.len().saturating_sub(1) as f32 + 104.0;
    let (x0, x1) = (page.0 / 2.0 - 320.0 * k, page.0 / 2.0 + 320.0 * k);
    let (y0, y1) = (page.1 / 2.0 - height / 2.0 * k, page.1 / 2.0 + height / 2.0 * k);
    c.round_rect((x0, y0, x1, y1), 14.0 * k, theme::BG, theme::ROW_HI, 1.0, None);
    c.round_rect((x0, y0, x1, y1), 14.0 * k, theme::BORDER, theme::BORDER, 1.0, Some((1.5 * k).max(1.0)));
    c.shade((x0 + 14.0 * k, y0, x1 - 14.0 * k, y0 + 4.0 * k), theme::PINK, theme::CYAN, 1.0, 1.0);
    let px = |v: f32| v.round() as i32;
    c.text_mid(px(x0 + 36.0 * k), px(y0 + 48.0 * k), title, face(28.0, true), theme::TEXT, false);
    c.shade((x0 + 36.0 * k, y0 + 76.0 * k, x1 - 36.0 * k, y0 + 76.0 * k + k.max(1.0)), theme::PINK, theme::CYAN, 0.8, 0.8);
    let mut y = y0 + 112.0 * k;
    for line in lines {
        c.text_mid(px(x0 + 36.0 * k), px(y), line, face(19.0, false), theme::LABEL, false);
        y += 34.0 * k;
    }
    // The buttons, right-aligned, in their order.
    let button = face(17.0, true);
    let widths: Vec<f32> = buttons.iter().map(|b| c.text_size(b, button).0 as f32 + 40.0 * k).collect();
    let mut x = x1 - 36.0 * k - widths.iter().sum::<f32>() - 14.0 * k * widths.len().saturating_sub(1) as f32;
    let by = y1 - 50.0 * k;
    let mut hits = Vec::new();
    for (i, (name, width)) in buttons.iter().zip(&widths).enumerate() {
        let (bx0, bx1, r0, r1) = (x, x + width, by - 19.0 * k, by + 19.0 * k);
        if picked == i {
            c.round_rect((bx0, r0, bx1, r1), 19.0 * k, theme::PINK, theme::CYAN, 1.0, None);
            c.text_mid(px(bx0 + 20.0 * k), px(by), name, button, theme::BG, false);
        } else {
            c.round_rect((bx0, r0, bx1, r1), 19.0 * k, theme::LABEL, theme::LABEL, 0.9, Some((1.5 * k).max(1.0)));
            c.text_mid(px(bx0 + 20.0 * k), px(by), name, button, theme::LABEL, false);
        }
        hits.push([bx0 as i32, r0 as i32, bx1.ceil() as i32, r1.ceil() as i32]);
        x = bx1 + 14.0 * k;
    }
    hits
}

fn inside(r: [i32; 4], x: i32, y: i32) -> bool {
    x >= r[0] && x < r[2] && y >= r[1] && y < r[3]
}

const VK_RETURN: u16 = 0x0D;
const VK_ESCAPE: u16 = 0x1B;
const VK_TAB: u16 = 0x09;
const VK_LEFT: u16 = 0x25;
const VK_RIGHT: u16 = 0x27;
const VK_F1: u16 = 0x70;

impl State {
    /// The first page's scale: pixels a design unit.
    fn home_scale(&self) -> f32 {
        self.size.0 as f32 / DESIGN.0
    }

    /// Darner's logo in [`LOGO_BOX`] at scale `s` (decoded again only when the size changes),
    /// right-aligned in the box. Returns where its left edge is drawn, in pixels.
    fn draw_logo(&mut self, c: &mut Canvas, s: f32) -> i32 {
        let (x0, y0, x1, y1) = LOGO_BOX;
        let fit_h = ((y1 - y0) * s).round().max(1.0) as u32;
        let fit_w = ((x1 - x0) * s).round().max(1.0) as u32;
        if self.logo_for != fit_h {
            self.logo_for = fit_h;
            self.logo = decode_as(LOGO, |iw, ih| {
                let k = (fit_h as f32 / ih as f32).min(fit_w as f32 / iw as f32);
                (((iw as f32 * k).round() as u32).max(1), ((ih as f32 * k).round() as u32).max(1))
            }, true);
        }
        let right = (x1 * s).round() as i32;
        let Some((lw, lh, pixels)) = &self.logo else { return right };
        let (left, top) = (right - *lw as i32, ((y1 * s).round() as i32) - *lh as i32);
        let w = c.width;
        let buf = c.pixels_mut();
        for y in 0..*lh as i32 {
            for x in 0..*lw as i32 {
                let q = pixels[(y as u32 * lw + x as u32) as usize];
                let a = q >> 24;
                let (cx, cy) = (left + x, top + y);
                if a == 0 || cx < 0 || cy < 0 || cx as u32 >= w {
                    continue;
                }
                let at = (cy as usize * w as usize + cx as usize) * 4;
                let Some(px) = buf.get_mut(at..at + 4) else { continue };
                // Premultiplied: the logo's colour plus what was there, by what it leaves through.
                let keep = 255 - a;
                let over = |old: u8, new: u32| (new + (u32::from(old) * keep + 127) / 255).min(255) as u8;
                px[0] = over(px[0], q & 0xFF);
                px[1] = over(px[1], (q >> 8) & 0xFF);
                px[2] = over(px[2], (q >> 16) & 0xFF);
                px[3] = 0xFF;
            }
        }
        left
    }

    /// The settings page's scale: pixels a unit of the settings box.
    fn settings_scale(&self) -> f32 {
        self.menu.layout().k()
    }

    fn folder(&self) -> PathBuf {
        self.setup.file.parent().map(Path::to_path_buf).unwrap_or_default()
    }

    fn shown(&self) -> bool {
        self.menu.value(LAUNCHER_ROW) != "0"
    }

    /// Changes the settings page holds that are not saved (the page shown is never saved).
    fn unsaved(&self) -> bool {
        ITEMS.iter().enumerate().any(|(i, item)| item.var != super::PAGE && self.menu.values[i] != self.menu.started[i])
    }

    fn spot_box(spot: Spot, picture: bool) -> (f32, f32, f32, f32) {
        match spot {
            Spot::Play => PLAY_BOX,
            Spot::Settings => (GEAR.0 - GEAR.2 - 14.0, GEAR.1 - GEAR.2 - 14.0, GEAR.0 + GEAR.2 + 14.0, GEAR.1 + GEAR.2 + 14.0),
            Spot::Updates => (24.0, BOTTOM_Y - 34.0, 760.0, BOTTOM_Y + 34.0),
            Spot::Link => (856.0, LINK_Y - 26.0, 1296.0, LINK_Y + 26.0),
            Spot::Build => (856.0, BUILD_Y - 26.0, 1296.0, BUILD_Y + 26.0),
            Spot::Show => (1600.0, BOTTOM_Y - 34.0, 1940.0, BOTTOM_Y + 34.0),
            Spot::Close => CLOSE_BOX,
            Spot::Image if picture => CHANGE_BOX,
            Spot::Image => IMAGE_BOX,
        }
    }

    /// The first page's spot under (`x`, `y`) pixels.
    fn spot_at(&self, x: i32, y: i32) -> Option<Spot> {
        if self.settings || self.edit.is_some() {
            return None;
        }
        let s = self.home_scale();
        let (x, y) = (x as f32 / s, y as f32 / s);
        [Spot::Play, Spot::Settings, Spot::Updates, Spot::Link, Spot::Build, Spot::Show, Spot::Close, Spot::Image].into_iter().find(|&spot| {
            let (x0, y0, x1, y1) = Self::spot_box(spot, self.picture.is_some());
            x >= x0 && x < x1 && y >= y0 && y < y1
        })
    }

    fn on_settings_box(&self, (x0, y0, x1, y1): (f32, f32, f32, f32), x: i32, y: i32) -> bool {
        let k = self.settings_scale();
        let (x, y) = (x as f32 / k, y as f32 / k);
        self.settings && self.confirm.is_none() && x >= x0 && x < x1 && y >= y0 && y < y1
    }

    fn on_back(&self, x: i32, y: i32) -> bool {
        self.on_settings_box(BACK_BOX, x, y)
    }

    fn on_close(&self, x: i32, y: i32) -> bool {
        self.on_settings_box(SETTINGS_CLOSE, x, y)
    }

    fn banner_px(&self) -> u32 {
        (BANNER_H * self.home_scale()).round() as u32
    }

    /// The first page.
    fn home(&mut self) -> Option<Canvas> {
        let (w, h) = self.size;
        let s = self.home_scale();
        let p = |v: f32| v * s;
        let px = |v: f32| (v * s).round() as i32;
        let face = |size: f32, bold: bool| Face::ui(((size * s).round() as u32).max(8), bold);
        let mut c = Canvas::new(w, h)?;
        // The ground, as the settings box's: dark, a little more violet to the right.
        c.clear(theme::BG);
        c.shade((0.0, 0.0, w as f32, h as f32), theme::BG, theme::ROW_HI, 1.0, 1.0);

        // The banner: its picture tinted toward the accents, or a gradient of them.
        let banner_px = self.banner_px().min(h);
        if !self.picture_read {
            let folder = self.folder();
            let file = banner_file(&folder);
            self.picture = file.and_then(|f| std::fs::read(f).ok()).and_then(|bytes| {
                decode(&bytes, |iw, ih| {
                    // At up to three times the size that covers the banner (zoom keeps it sharp).
                    let cover = (w as f32 / iw as f32).max(banner_px as f32 / ih as f32);
                    let k = (cover * 3.0).min(1.0);
                    (((iw as f32 * k).round() as u32).max(1), ((ih as f32 * k).round() as u32).max(1))
                })
            })
            .map(|(w, h, pixels)| Picture { w, h, pixels });
            self.framing = read_framing(&folder.join("launcher-banner-framing.txt"));
            self.picture_read = true;
            self.banner_for = None;
        }
        if let Some(picture) = &self.picture {
            self.framing = clamped(self.framing, picture, w, banner_px);
        }
        if self.banner_for != Some((banner_px, self.framing)) {
            self.banner = self.picture.as_ref().map(|p| framed(p, self.framing, w, banner_px));
            self.banner_for = Some((banner_px, self.framing));
        }
        {
            let buf = c.pixels_mut();
            for y in 0..banner_px {
                for x in 0..w {
                    let across = x as f32 / w as f32;
                    let accent = mix(theme::PINK, theme::CYAN, across);
                    let rgb = match &self.banner {
                        Some(picture) => {
                            let q = picture[(y * w + x) as usize];
                            let tint = mix(theme::BG, accent, 0.55);
                            let v = (((q >> 16) & 0xFF) as u8, ((q >> 8) & 0xFF) as u8, (q & 0xFF) as u8);
                            mix(v, tint, TINT)
                        }
                        None => {
                            let t = (across * 0.7 + y as f32 / banner_px as f32 * 0.3).clamp(0.0, 1.0);
                            mix(theme::BG, mix(theme::PINK, theme::CYAN, t), 0.42)
                        }
                    };
                    let at = (y * w + x) as usize * 4;
                    buf[at..at + 4].copy_from_slice(&[rgb.2, rgb.1, rgb.0, 0xFF]);
                }
            }
        }
        // The banner's foot: a shade into the ground, then the accents' line.
        for i in 0..40 {
            let y = BANNER_H - 160.0 + i as f32 * 4.0;
            let a = i as f32 / 40.0 * 0.6;
            c.shade((0.0, p(y), w as f32, p(y + 4.0)), theme::BG, theme::BG, a, a);
        }
        c.shade((0.0, p(BANNER_H), w as f32, p(BANNER_H + 6.0)), theme::PINK, theme::CYAN, 1.0, 1.0);

        let small = face(28.0, true);
        let lift = px(2.0).max(1);
        // Where a click picks the banner's picture: in its middle while it has none, in its
        // corner after.
        let image_hover = self.hover == Some(Spot::Image);
        if self.edit.is_some() {
            // Editing: an outline round the banner, its buttons and how to move it.
            c.round_rect((p(6.0), p(6.0), p(DESIGN.0 - 6.0), p(BANNER_H - 2.0)), p(6.0), theme::TEXT, theme::TEXT, 0.7, Some(p(3.0)));
            let button = face(26.0, true);
            let mut x = 28.0;
            self.edit_hits.clear();
            for (i, key) in EDIT_BUTTONS.iter().enumerate() {
                let name = tr(key);
                let width = c.text_size(name, button).0 as f32 / s;
                let (x0, x1, y0, y1) = (x, x + width + 44.0, 26.0, 78.0);
                let r = (p(x0), p(y0), p(x1), p(y1));
                c.round_rect(r, p(26.0), theme::BG, theme::BG, 0.6, None);
                if i == EDIT_BUTTONS.len() - 1 {
                    c.round_rect(r, p(26.0), theme::PINK, theme::CYAN, 1.0, None);
                    c.text_mid(px(x0 + 22.0), px((y0 + y1) / 2.0), name, button, theme::BG, false);
                } else {
                    c.round_rect(r, p(26.0), theme::TEXT, theme::TEXT, 0.85, Some(p(2.5)));
                    c.text_mid(px(x0 + 22.0), px((y0 + y1) / 2.0), name, button, theme::TEXT, false);
                }
                self.edit_hits.push([px(x0), px(y0), px(x1), px(y1)]);
                x = x1 + 16.0;
            }
            say(&mut c, px(40.0), px(116.0), tr("launcher.edit.help"), small, theme::TEXT, false, lift);
        } else if self.picture.is_none() {
            let (x0, y0, x1, y1) = IMAGE_BOX;
            let ink = if image_hover { theme::TEXT } else { theme::LABEL };
            if image_hover {
                c.round_rect((p(x0), p(y0), p(x1), p(y1)), p(40.0), theme::TEXT, theme::TEXT, 0.12, None);
            }
            c.round_rect((p(x0), p(y0), p(x1), p(y1)), p(40.0), ink, ink, 0.7, Some(p(3.0)));
            let text = format!("+   {}", tr("launcher.home.add_image"));
            let tw = c.text_size(&text, small).0;
            c.text_mid(px((x0 + x1) / 2.0) - tw / 2, px((y0 + y1) / 2.0), &text, small, ink, false);
        } else {
            let (x0, _, _, y1) = CHANGE_BOX;
            let ink = if image_hover { theme::TEXT } else { theme::LABEL };
            say(&mut c, px(x0 + 18.0), px(y1 - 32.0), tr("launcher.home.edit_image"), small, ink, false, lift);
        }

        // Darner's logo and the build left of it, on the banner's line.
        let logo_x = self.draw_logo(&mut c, s);
        say(&mut c, logo_x - px(26.0), px(BANNER_H - 38.0), crate::start_notice::BUILD, face(38.0, true), theme::TEXT, true, lift);
        // Close.
        let close_alpha = if self.hover == Some(Spot::Close) { 1.0 } else { 0.7 };
        let (x0, y0, x1, y1) = CLOSE_BOX;
        let (cx, cy) = (p((x0 + x1) / 2.0), p((y0 + y1) / 2.0));
        let arm = p(18.0);
        stroke(&mut c, (cx - arm, cy - arm), (cx + arm, cy + arm), p(2.5), theme::TEXT, close_alpha);
        stroke(&mut c, (cx - arm, cy + arm), (cx + arm, cy - arm), p(2.5), theme::TEXT, close_alpha);

        // What the next start uses.
        let line_y = 534.0;
        c.text_mid(px(148.0), px(line_y), tr("launcher.home.starts_with"), face(36.0, true), theme::MUTED, false);
        let line = summary(&self.menu);
        let line_face = face(36.0, true);
        let line = c.fitted(&line, line_face, px(2002.0 - 560.0)).to_owned();
        c.text_mid(px(2002.0), px(line_y), &line, line_face, theme::TEXT, true);
        c.shade((p(24.0), p(574.0), p(DESIGN.0 - 24.0), p(574.0) + 1.0_f32.max(s)), theme::BORDER, theme::BORDER, 1.0, 1.0);

        // Play.
        let (x0, y0, x1, y1) = PLAY_BOX;
        if self.hover == Some(Spot::Play) {
            c.round_rect((p(x0 - 12.0), p(y0 - 12.0), p(x1 + 12.0), p(y1 + 12.0)), p(46.0), theme::PINK, theme::CYAN, 0.3, None);
        }
        // A light button with the design's letters in the accents' gradient.
        c.round_rect((p(x0), p(y0), p(x1), p(y1)), p(34.0), theme::TEXT, theme::TEXT, 1.0, None);
        fill_shape(&mut c, s, shapes::PLAY_SHAPE, theme::PINK, mix(theme::CYAN, theme::BG, 0.25));

        // The hint for the box, while the mouse is on it.
        if self.hover == Some(Spot::Show) {
            let hint = c.fitted(tr("launcher.home.show_hint"), small, px(1900.0)).to_owned();
            c.text_mid(px(2002.0), px(BOTTOM_Y - 86.0), &hint, small, theme::LABEL, true);
        }

        // The bottom row.
        let bottom = face(34.0, true);
        let lit = |spot: Spot, hover: Option<Spot>| if hover == Some(spot) { theme::TEXT } else { theme::LABEL };
        let updates = self.updates.lock().map(|u| u.clone()).unwrap_or_default();
        let w_up = c.text_mid(px(40.0), px(BOTTOM_Y), tr("launcher.home.check_updates"), bottom, lit(Spot::Updates, self.hover), false);
        if !updates.is_empty() {
            let room = px(1500.0) - px(40.0) - w_up - px(28.0);
            let updates = c.fitted(&updates, small, room).to_owned();
            c.text_mid(px(40.0) + w_up + px(28.0), px(BOTTOM_Y), &updates, small, theme::CYAN, false);
        }
        // Both centred under Play.
        let middle = (PLAY_BOX.0 + PLAY_BOX.2) / 2.0;
        let link = LINK.trim_start_matches("https://").to_ascii_lowercase();
        for (spot, name, y) in [(Spot::Link, link.as_str(), LINK_Y), (Spot::Build, tr("launcher.home.preload"), BUILD_Y)] {
            let tw = c.text_size(name, bottom).0;
            c.text_mid(px(middle) - tw / 2, px(y), name, bottom, lit(spot, self.hover), false);
        }
        let ink = lit(Spot::Show, self.hover);
        let (b0, b1) = ((1620.0, BOTTOM_Y - 16.0), (1652.0, BOTTOM_Y + 16.0));
        let r = (p(b0.0), p(b0.1), p(b1.0), p(b1.1));
        if self.shown() {
            c.round_rect(r, p(6.0), theme::PINK, theme::CYAN, 1.0, None);
            stroke(&mut c, (p(1627.0), p(BOTTOM_Y + 1.0)), (p(1634.0), p(BOTTOM_Y + 8.0)), p(2.4), theme::BG, 1.0);
            stroke(&mut c, (p(1634.0), p(BOTTOM_Y + 8.0)), (p(1646.0), p(BOTTOM_Y - 9.0)), p(2.4), theme::BG, 1.0);
        } else {
            c.round_rect(r, p(6.0), ink, ink, 1.0, Some(p(3.0)));
        }
        c.text_mid(px(1670.0), px(BOTTOM_Y), tr("launcher.home.show"), bottom, ink, false);
        let gear_ink = if self.hover == Some(Spot::Settings) { (theme::TEXT, 1.0) } else { (theme::LABEL, 0.85) };
        gear(&mut c, (p(GEAR.0), p(GEAR.1), p(GEAR.2)), gear_ink.0, gear_ink.1);
        Some(c)
    }

    /// The settings page: F1's box, with a way back and a close in its corner.
    fn settings_page(&mut self) -> Option<Canvas> {
        let layout = self.menu.layout();
        let (mut c, _) = render_hits(&self.menu.view(), &layout)?;
        let k = layout.k();
        let p = |v: f32| v * k;
        // The box's own hint ("F1 or Esc closes") is under the two: covered by its ground.
        let (from, to) = (700.0, super::BOX_W - 8.0);
        let ground = |x: f32| mix(theme::BG, theme::ROW_HI, x / super::BOX_W);
        c.shade((p(from), p(8.0), p(to), p(74.0)), ground(from), ground(to), 1.0, 1.0);
        // The way back: a ring with an arrow pointing left, brighter under the mouse.
        let alpha = if self.hover_back { 1.0 } else { 0.75 };
        let (x0, y0, x1, y1) = BACK_BOX;
        let (cx, cy, r) = (p((x0 + x1) / 2.0), p((y0 + y1) / 2.0), p((x1 - x0) / 2.0));
        if self.hover_back {
            c.round_rect((p(x0), p(y0), p(x1), p(y1)), r, theme::PINK, theme::CYAN, 0.25, None);
        }
        c.round_rect((p(x0), p(y0), p(x1), p(y1)), r, theme::TEXT, theme::TEXT, alpha, Some(p(2.0)));
        let dot = p(1.8).max(1.0);
        stroke(&mut c, (cx - p(10.0), cy), (cx + p(10.0), cy), dot, theme::TEXT, alpha);
        stroke(&mut c, (cx - p(10.0), cy), (cx - p(2.0), cy - p(8.0)), dot, theme::TEXT, alpha);
        stroke(&mut c, (cx - p(10.0), cy), (cx - p(2.0), cy + p(8.0)), dot, theme::TEXT, alpha);
        // Close (X), as on the first page.
        let alpha = if self.hover_close { 1.0 } else { 0.7 };
        let (x0, y0, x1, y1) = SETTINGS_CLOSE;
        let (cx, cy, arm) = (p((x0 + x1) / 2.0), p((y0 + y1) / 2.0), p(10.0));
        stroke(&mut c, (cx - arm, cy - arm), (cx + arm, cy + arm), dot, theme::TEXT, alpha);
        stroke(&mut c, (cx - arm, cy + arm), (cx + arm, cy - arm), dot, theme::TEXT, alpha);
        if let Some(picked) = self.confirm {
            let (w, h) = (c.width as f32, c.height as f32);
            self.confirm_hits = dialog(
                &mut c,
                (w, h),
                k,
                tr("launcher.confirm.title"),
                &[tr("launcher.confirm.question")],
                &[tr("launcher.confirm.save"), tr("launcher.confirm.discard")],
                picked,
            );
        }
        Some(c)
    }

    /// The window's picture: rows of 32-bit pixels (blue, green, red, unused), top first.
    fn picture(&mut self) -> Option<Vec<u8>> {
        let c = if self.settings { self.settings_page()? } else { self.home()? };
        c.pack(DXGI_FORMAT_B8G8R8A8_UNORM, c.width as usize * 4)
    }

    /// The window ends with `choice`.
    fn pick(&mut self, choice: LauncherChoice) -> bool {
        self.choice = Some(choice);
        true
    }

    /// Saves what changed; whether it was saved (a failure shows the settings with its note).
    fn save_changes(&mut self) -> bool {
        if !self.unsaved() || self.menu.save() {
            return true;
        }
        self.settings = true;
        false
    }

    /// What an action of the settings asked for; whether the window closes.
    fn after_menu(&mut self) -> bool {
        match self.menu.leave.take() {
            Some(Leave::Play) => self.pick(LauncherChoice::Play),
            Some(Leave::Quit) => self.pick(LauncherChoice::Quit),
            Some(Leave::Preload) => self.pick(LauncherChoice::Preload),
            Some(Leave::ClearShaders) => {
                self.menu.note = match (self.setup.clear_shaders)() {
                    Ok(freed) => darner_core::i18n::format("launcher.clear.done", &[&(freed / 1_000_000)]),
                    Err(why) => darner_core::i18n::format("launcher.clear.failed", &[&why]),
                };
                false
            }
            Some(Leave::Reload) => {
                let (pct, page) = (self.menu.launcher.unwrap_or(100), self.menu.value(super::PAGE).to_owned());
                self.menu = launcher_menu(&self.setup, pct);
                if let Some(i) = ITEMS.iter().position(|item| item.var == super::PAGE) {
                    self.menu.values[i] = page;
                }
                darner_core::i18n::select(self.menu.value(darner_core::i18n::LANGUAGE));
                "menu.notice.reset".clone_into(&mut self.menu.note);
                false
            }
            Some(Leave::Back) => {
                self.leave_settings();
                false
            }
            None => false,
        }
    }

    /// Back to the first page, asking first if there are changes not saved.
    fn leave_settings(&mut self) {
        if self.unsaved() {
            self.confirm = Some(0);
        } else {
            self.settings = false;
            self.menu.note.clear();
        }
    }

    /// The question's button picked: save (or not) and go back. A failed save stays.
    fn answer(&mut self) {
        match self.confirm.take() {
            Some(0) => {
                if self.menu.save() {
                    self.settings = false;
                    self.menu.note.clear();
                }
            }
            Some(_) => {
                for (i, item) in ITEMS.iter().enumerate() {
                    if item.var != super::PAGE {
                        self.menu.values[i] = self.menu.started[i].clone();
                    }
                }
                self.menu.preset_pick = None;
                self.menu.note.clear();
                self.settings = false;
                darner_core::i18n::select(self.menu.value(darner_core::i18n::LANGUAGE));
            }
            None => {}
        }
    }

    fn open_settings(&mut self) {
        self.settings = true;
        self.hover = None;
        self.menu.note.clear();
        self.menu.last_cursor = None;
    }

    /// A list of the settings is open over its page (saves, keys, AUTO-DETECT's changes).
    fn in_list(&self) -> bool {
        self.menu.picking || self.menu.binds.is_some() || self.menu.auto.done.is_some()
    }

    /// The mouse at (`x`, `y`) on the settings page, as the menu maps it.
    fn menu_pos(&self, x: i32, y: i32) -> Option<(u32, u32)> {
        (x >= 0 && y >= 0 && (x as u32) < self.size.0 && (y as u32) < self.size.1).then_some((x as u32, y as u32))
    }

    /// A click at (`x`, `y`) pixels; whether the window closes.
    fn click(&mut self, hwnd: HWND, x: i32, y: i32) -> bool {
        if self.confirm.is_some() {
            if let Some(b) = self.confirm_hits.iter().position(|&r| inside(r, x, y)) {
                self.confirm = Some(b);
                self.answer();
            }
            return false;
        }
        if self.settings {
            if self.on_close(x, y) {
                return self.pick(LauncherChoice::Quit);
            }
            if self.on_back(x, y) {
                self.hover_back = false;
                return self.key(hwnd, VK_ESCAPE);
            }
            let hit = self.menu_pos(x, y).and_then(|pos| self.menu.hit_test(pos));
            self.menu.handle_left_click(hit);
            return self.after_menu();
        }
        if self.edit.is_some() {
            if let Some(b) = self.edit_hits.iter().position(|&r| inside(r, x, y)) {
                self.edit_button(hwnd, b);
            } else if (y as f32) < BANNER_H * self.home_scale() {
                // A drag of the picture begins.
                let framing = self.framing;
                if let Some(edit) = &mut self.edit {
                    edit.drag = Some((x, y, framing));
                }
                // SAFETY: our window keeps the mouse until the button is let go.
                unsafe {
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::SetCapture(hwnd.0);
                }
            }
            return false;
        }
        match self.spot_at(x, y) {
            Some(Spot::Play) => return self.play(),
            Some(Spot::Build) => {
                if self.save_changes() {
                    return self.pick(LauncherChoice::Preload);
                }
            }
            Some(Spot::Settings) => self.open_settings(),
            Some(Spot::Updates) => {
                *self.updates.lock().unwrap_or_else(|e| e.into_inner()) = tr("launcher.update.asking").to_owned();
                let (answer, window, ask) = (self.updates.clone(), hwnd.0 as isize, self.setup.update);
                std::thread::Builder::new()
                    .name("darner-launcher-update".to_owned())
                    .spawn(move || {
                        let said = ask();
                        *answer.lock().unwrap_or_else(|e| e.into_inner()) = said;
                        // SAFETY: a message to our window; a closed window just drops it.
                        unsafe {
                            let _ = PostMessageW(Some(HWND(window as *mut _)), REDRAW, WPARAM(0), LPARAM(0));
                        }
                    })
                    .ok();
            }
            Some(Spot::Link) => {
                let _ = std::process::Command::new("explorer.exe").arg(LINK).spawn();
            }
            Some(Spot::Show) => {
                let value = if self.shown() { "0" } else { "" };
                match write_shown(&self.setup.file, value) {
                    Ok(()) => {
                        if let Some(i) = ITEMS.iter().position(|item| item.var == LAUNCHER_ROW) {
                            (self.menu.values[i], self.menu.started[i]) = (value.to_owned(), value.to_owned());
                        }
                    }
                    Err(e) => tracing::warn!(error = %e, "launcher: whether to show it at start not saved"),
                }
            }
            Some(Spot::Close) => return self.pick(LauncherChoice::Quit),
            Some(Spot::Image) if self.picture.is_some() => self.edit = Some(Edit { before: self.framing, drag: None }),
            Some(Spot::Image) => {
                // SAFETY: a message to our own window.
                unsafe {
                    let _ = PostMessageW(Some(hwnd), PICK_IMAGE, WPARAM(0), LPARAM(0));
                }
            }
            None => {}
        }
        false
    }

    /// Saves what changed and starts the game.
    fn play(&mut self) -> bool {
        if !self.save_changes() {
            return false;
        }
        self.pick(LauncherChoice::Play)
    }

    /// An edit mode's button: change, remove, reset, cancel, done.
    fn edit_button(&mut self, hwnd: HWND, button: usize) {
        match button {
            0 => {
                // SAFETY: a message to our own window.
                unsafe {
                    let _ = PostMessageW(Some(hwnd), PICK_IMAGE, WPARAM(0), LPARAM(0));
                }
            }
            1 => {
                remove_banner(&self.folder());
                // The empty banner comes back.
                (self.picture_read, self.edit, self.framing) = (false, None, Framing::default());
            }
            2 => self.framing = Framing::default(),
            3 => {
                if let Some(edit) = self.edit.take() {
                    self.framing = edit.before;
                }
            }
            _ => {
                let folder = self.folder();
                let _ = std::fs::create_dir_all(&folder);
                let _ = std::fs::write(folder.join("launcher-banner-framing.txt"), format!("{} {} {}\r\n", self.framing.zoom, self.framing.cx, self.framing.cy));
                self.edit = None;
            }
        }
    }

    /// The mouse moved to (`x`, `y`) with a drag of the picture under way: it follows.
    fn drag_to(&mut self, x: i32, y: i32) -> bool {
        let (Some(Edit { drag: Some((x0, y0, start)), .. }), Some(picture)) = (&self.edit, &self.picture) else { return false };
        let (w, h) = (self.size.0, self.banner_px());
        let k = cover_scale(picture, w, h) * start.zoom;
        let moved = Framing { cx: start.cx - (x - x0) as f32 / k / picture.w as f32, cy: start.cy - (y - y0) as f32 / k / picture.h as f32, ..*start };
        self.framing = clamped(moved, picture, w, h);
        true
    }

    /// The mouse wheel at (`x`, `y`) while editing: zoom, keeping the picture's point under the mouse.
    fn zoom_at(&mut self, x: i32, y: i32, notches: f32) {
        let Some(picture) = &self.picture else { return };
        let (w, h) = (self.size.0, self.banner_px());
        let before = self.framing;
        let k0 = cover_scale(picture, w, h) * before.zoom;
        let zoom = (before.zoom * 1.15f32.powf(notches)).clamp(1.0, ZOOM_MOST);
        let k1 = cover_scale(picture, w, h) * zoom;
        let (dx, dy) = (x as f32 - w as f32 / 2.0, y as f32 - h as f32 / 2.0);
        let under = (before.cx * picture.w as f32 + dx / k0, before.cy * picture.h as f32 + dy / k0);
        let after = Framing { zoom, cx: (under.0 - dx / k1) / picture.w as f32, cy: (under.1 - dy / k1) / picture.h as f32 };
        self.framing = clamped(after, picture, w, h);
    }

    /// A key; whether the window closes.
    fn key(&mut self, hwnd: HWND, vk: u16) -> bool {
        if self.edit.is_some() {
            match vk {
                VK_RETURN => self.edit_button(hwnd, 4),
                VK_ESCAPE => self.edit_button(hwnd, 3),
                _ => {}
            }
            return false;
        }
        if let Some(b) = self.confirm {
            match vk {
                VK_LEFT | VK_RIGHT | VK_TAB => self.confirm = Some(1 - b),
                VK_RETURN => self.answer(),
                VK_ESCAPE => self.confirm = None,
                _ => {}
            }
            return false;
        }
        if !self.settings {
            return match vk {
                VK_RETURN => self.play(),
                VK_ESCAPE => self.pick(LauncherChoice::Quit),
                VK_F1 => {
                    self.open_settings();
                    false
                }
                _ => false,
            };
        }
        // Esc (and F1) leave the settings, or the list open over them.
        if vk == VK_F1 || (vk == VK_ESCAPE && !self.in_list()) {
            self.leave_settings();
            return false;
        }
        self.menu.press(vk);
        self.after_menu()
    }
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

fn point(lparam: LPARAM) -> (i32, i32) {
    ((lparam.0 & 0xFFFF) as i16 as i32, ((lparam.0 >> 16) & 0xFFFF) as i16 as i32)
}

extern "system" fn window_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let redraw = || {
        // SAFETY: our window.
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    };
    let close = || {
        // SAFETY: our window.
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    };
    match message {
        WM_PAINT => {
            let picture = with_state(|st| (st.size, st.picture()));
            // SAFETY: painting our window with pixels of its size.
            unsafe {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(hwnd, &mut paint);
                if let Some(((w, h), Some(pixels))) = picture {
                    let info = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: w as i32,
                            biHeight: -(h as i32),
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB.0,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    SetDIBitsToDevice(dc, 0, 0, w, h, 0, 0, 0, h, pixels.as_ptr().cast(), &info, DIB_RGB_COLORS);
                }
                let _ = EndPaint(hwnd, &paint);
            }
            LRESULT(0)
        }
        // Dragged by its banner (or the settings page's title).
        WM_NCHITTEST => {
            let (x, y) = point(lparam);
            let mut p = POINT { x, y };
            // SAFETY: our window, a point of ours.
            unsafe {
                let _ = ScreenToClient(hwnd, &mut p);
            }
            let caption = with_state(|st| {
                if st.confirm.is_some() {
                    false
                } else if st.settings {
                    p.y < (70.0 * st.settings_scale()) as i32 && !st.on_back(p.x, p.y) && !st.on_close(p.x, p.y)
                } else {
                    st.edit.is_none() && p.y < st.banner_px() as i32 && st.spot_at(p.x, p.y).is_none()
                }
            });
            if caption == Some(true) { LRESULT(HTCAPTION as isize) } else { LRESULT(HTCLIENT as isize) }
        }
        WM_MOUSEMOVE => {
            let (x, y) = point(lparam);
            if with_state(|st| {
                st.mouse = (x, y);
                if st.drag_to(x, y) {
                    return true;
                }
                let spot = st.spot_at(x, y);
                let back = st.on_back(x, y);
                let close = st.on_close(x, y);
                let mut changed = (std::mem::replace(&mut st.hover, spot) != spot)
                    | (std::mem::replace(&mut st.hover_back, back) != back)
                    | (std::mem::replace(&mut st.hover_close, close) != close);
                if st.settings && st.confirm.is_none() {
                    let pos = st.menu_pos(x, y);
                    st.menu.handle_hover(pos);
                    changed |= std::mem::take(&mut st.menu.changed);
                }
                changed
            }) == Some(true)
            {
                redraw();
            }
            LRESULT(0)
        }
        WM_SETCURSOR => {
            let (hand, moves) = with_state(|st| {
                let on_buttons = st.edit.is_some() && st.edit_hits.iter().any(|&r| inside(r, st.mouse.0, st.mouse.1));
                let moves = st.edit.is_some() && !on_buttons && (st.mouse.1 as f32) < BANNER_H * st.home_scale();
                (st.hover.is_some() || st.hover_back || st.hover_close || on_buttons, moves)
            })
            .unwrap_or((false, false));
            // SAFETY: the system's cursors.
            unsafe {
                if let Ok(cursor) = LoadCursorW(None, if moves { IDC_SIZEALL } else if hand { IDC_HAND } else { IDC_ARROW }) {
                    SetCursor(Some(cursor));
                }
            }
            LRESULT(1)
        }
        WM_LBUTTONDOWN => {
            let (x, y) = point(lparam);
            if with_state(|st| st.click(hwnd, x, y)) == Some(true) {
                close();
            } else {
                redraw();
            }
            LRESULT(0)
        }
        WM_RBUTTONDOWN => {
            // As in F1: back from a list, else back to the first page.
            if with_state(|st| {
                if st.settings && st.confirm.is_none() {
                    if st.in_list() {
                        st.menu.handle_right_click();
                    } else {
                        st.leave_settings();
                    }
                }
            })
            .is_some()
            {
                redraw();
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            if with_state(|st| st.edit.as_mut().and_then(|e| e.drag.take()).is_some()) == Some(true) {
                // SAFETY: the mouse given back.
                unsafe {
                    windows_sys::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
                }
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
            let (x, y) = point(lparam);
            let mut p = POINT { x, y };
            // SAFETY: our window, a point of ours.
            unsafe {
                let _ = ScreenToClient(hwnd, &mut p);
            }
            with_state(|st| {
                if st.settings && st.confirm.is_none() {
                    let cursor = st.menu_pos(p.x, p.y);
                    st.menu.scroll(i32::from(delta) / 120, cursor);
                } else if st.edit.is_some() {
                    st.zoom_at(p.x, p.y, f32::from(delta) / 120.0);
                }
            });
            redraw();
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if with_state(|st| st.key(hwnd, wparam.0 as u16)) == Some(true) {
                close();
            } else {
                redraw();
            }
            LRESULT(0)
        }
        PICK_IMAGE => {
            // Outside the state: the picker runs its own message loop, which paints this window.
            let folder = with_state(|st| st.folder());
            if let Some(folder) = folder
                && pick_banner(hwnd, &folder)
            {
                // Read again, framed anew, and edited at once.
                with_state(|st| {
                    (st.picture_read, st.framing) = (false, Framing::default());
                    st.edit = Some(Edit { before: Framing::default(), drag: None });
                });
            }
            redraw();
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == PAD_TIMER => {
            pad_poll(hwnd);
            // A key binding waiting for its key.
            if with_state(|st| {
                st.menu.hear_binding();
                std::mem::take(&mut st.menu.changed) && st.settings
            }) == Some(true)
            {
                redraw();
            }
            LRESULT(0)
        }
        REDRAW => {
            redraw();
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: the default handling of our window's messages.
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

/// Per-monitor DPI awareness for this thread's windows; the awareness it had (to put back).
fn thread_dpi_aware() -> Option<isize> {
    if std::env::var_os("DARNER_DPI_AWARE").is_some_and(|v| v == "0") {
        return None;
    }
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    // DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = (DPI_AWARENESS_CONTEXT)-4
    const PER_MONITOR_AWARE_V2: isize = -4;
    // SAFETY: `user32.dll` is loaded in this process (windows); the signature matches Win32's.
    unsafe {
        let user32 = GetModuleHandleW(windows_sys::core::w!("user32.dll"));
        if user32.is_null() {
            return None;
        }
        let proc = GetProcAddress(user32, c"SetThreadDpiAwarenessContext".as_ptr().cast())?;
        let set: unsafe extern "system" fn(isize) -> isize = std::mem::transmute(proc);
        let old = set(PER_MONITOR_AWARE_V2);
        (old != 0).then_some(old)
    }
}

fn thread_dpi_back(old: isize) {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    // SAFETY: as `thread_dpi_aware`.
    unsafe {
        let user32 = GetModuleHandleW(windows_sys::core::w!("user32.dll"));
        if let Some(proc) = (!user32.is_null()).then(|| GetProcAddress(user32, c"SetThreadDpiAwarenessContext".as_ptr().cast())).flatten() {
            let set: unsafe extern "system" fn(isize) -> isize = std::mem::transmute(proc);
            set(old);
        }
    }
}

/// The settings box's scale for a screen `height` pixels high: about three fifths of it.
fn scale_for(height: i32) -> u32 {
    let k = height.max(480) as f32 * 0.6 / BOX_H;
    ((k * 117.0).round() as u32).clamp(80, 400)
}

/// Shows the launcher until something is picked; what was picked. With no window (it could
/// not be made), [`LauncherChoice::Play`]: the game starts as it did before the launcher.
pub fn launcher(setup: LauncherSetup) -> LauncherChoice {
    let dpi = thread_dpi_aware();
    let words = &super::IN_LAUNCHER;
    words.store(true, std::sync::atomic::Ordering::Relaxed);
    let choice = show(setup);
    // The game's own F1 menu, later in this process, says its own words again.
    words.store(false, std::sync::atomic::Ordering::Relaxed);
    if let Some(old) = dpi {
        thread_dpi_back(old);
    }
    choice
}

fn show(setup: LauncherSetup) -> LauncherChoice {
    // SAFETY: plain window calls on this thread, which owns the window and its loop.
    unsafe {
        let screen = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let pct = scale_for(screen.1);
        let layout = Layout::new(pct);
        let size = (layout.width, layout.height);
        let menu = launcher_menu(&setup, pct);
        let state = State {
            setup,
            menu,
            size,
            settings: false,
            hover: None,
            hover_back: false,
            hover_close: false,
            updates: Arc::new(Mutex::new(String::new())),
            banner: None,
            banner_for: None,
            logo: None,
            logo_for: 0,
            picture: None,
            picture_read: false,
            framing: Framing::default(),
            edit: None,
            edit_hits: Vec::new(),
            mouse: (0, 0),
            confirm: None,
            confirm_hits: Vec::new(),
            choice: None,
        };
        STATE.with(|s| *s.borrow_mut() = Some(state));

        let Ok(module) = GetModuleHandleW(None) else { return finish(LauncherChoice::Play) };
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: module.into(),
            lpszClassName: w!("DarnerLauncher"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&class);
        let (w, h) = (size.0 as i32, size.1 as i32);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_APPWINDOW,
            w!("DarnerLauncher"),
            w!("Darner"),
            WS_POPUP | WS_SYSMENU | WS_MINIMIZEBOX,
            (screen.0 - w) / 2,
            (screen.1 - h) / 2,
            w,
            h,
            None,
            None,
            Some(module.into()),
            None,
        ) else {
            return finish(LauncherChoice::Play);
        };
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        // The pad and a key binding's key, 20 times a second.
        SetTimer(Some(hwnd), PAD_TIMER, 50, None);
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        let _ = UnregisterClassW(w!("DarnerLauncher"), Some(module.into()));
    }
    let choice = STATE.with(|s| s.borrow().as_ref().and_then(|st| st.choice)).unwrap_or(LauncherChoice::Quit);
    finish(choice)
}

/// Lets the window's state go; `choice`.
fn finish(choice: LauncherChoice) -> LauncherChoice {
    STATE.with(|s| *s.borrow_mut() = None);
    choice
}

thread_local! {
    /// The pad's buttons held at the last read, and when a held direction repeats next.
    static PAD_HELD: std::cell::Cell<(u16, Option<Instant>)> = const { std::cell::Cell::new((0, None)) };
}

/// XInput's buttons (`XINPUT_GAMEPAD_*`) this window reads.
const PAD_UP: u16 = 0x0001;
const PAD_DOWN: u16 = 0x0002;
const PAD_LEFT: u16 = 0x0004;
const PAD_RIGHT: u16 = 0x0008;
const PAD_START: u16 = 0x0010;
const PAD_BACK: u16 = 0x0020;
const PAD_LB: u16 = 0x0100;
const PAD_RB: u16 = 0x0200;
const PAD_A: u16 = 0x1000;
const PAD_B: u16 = 0x2000;
const DIRECTIONS: u16 = PAD_UP | PAD_DOWN | PAD_LEFT | PAD_RIGHT;

/// The key a pad button stands for here: the d-pad (or left stick) the arrows, A and Start
/// Enter, B Esc, View F1 (the settings), LB and RB the tabs (Q, E).
fn pad_key(bit: u16) -> Option<u16> {
    Some(match bit {
        PAD_UP => 0x26,
        PAD_DOWN => 0x28,
        PAD_LEFT => VK_LEFT,
        PAD_RIGHT => VK_RIGHT,
        PAD_A | PAD_START => VK_RETURN,
        PAD_B => VK_ESCAPE,
        PAD_BACK => VK_F1,
        PAD_LB => super::VK_Q,
        PAD_RB => super::VK_E,
        _ => return None,
    })
}

/// The buttons held on the first XInput pad found (the left stick as the d-pad).
fn pad_buttons() -> u16 {
    use windows_sys::Win32::UI::Input::XboxController::{XINPUT_STATE, XInputGetState};
    const STICK: i16 = 16_000;
    for slot in 0..4 {
        // SAFETY: a plain query into a state of our own.
        let mut state: XINPUT_STATE = unsafe { std::mem::zeroed() };
        if unsafe { XInputGetState(slot, &mut state) } != 0 {
            continue;
        }
        let pad = state.Gamepad;
        let mut held = pad.wButtons;
        let (x, y) = (pad.sThumbLX, pad.sThumbLY);
        held |= if y > STICK { PAD_UP } else { 0 } | if y < -STICK { PAD_DOWN } else { 0 };
        held |= if x < -STICK { PAD_LEFT } else { 0 } | if x > STICK { PAD_RIGHT } else { 0 };
        return held;
    }
    0
}

/// Reads the pad: a button just pressed is its key, sent as a key press; a direction held
/// repeats (after 0.4 s, then every 0.12 s). Only while the window is the one in front.
fn pad_poll(hwnd: HWND) {
    // SAFETY: a plain query.
    if unsafe { GetForegroundWindow() } != hwnd {
        PAD_HELD.set((0, None));
        return;
    }
    let more = STATE.with(|s| s.try_borrow().ok().and_then(|st| st.as_ref().and_then(|st| st.setup.pad)));
    let held = pad_buttons() | more.map_or(0, |read| read());
    let (before, repeat_at) = PAD_HELD.get();
    let pressed = held & !before;
    let mut keys: Vec<u16> = (0..16).map(|i| 1u16 << i).filter(|b| pressed & b != 0).filter_map(pad_key).collect();
    let directions = held & DIRECTIONS;
    let now = Instant::now();
    let mut next = repeat_at;
    if directions == 0 {
        next = None;
    } else if pressed & directions != 0 {
        next = Some(now + std::time::Duration::from_millis(400));
    } else if repeat_at.is_some_and(|at| now >= at) {
        keys.extend((0..4).map(|i| 1u16 << i).filter(|b| directions & b != 0).filter_map(pad_key));
        next = Some(now + std::time::Duration::from_millis(120));
    }
    PAD_HELD.set((held, next));
    for vk in keys {
        // SAFETY: a key press to our own window, handled as the keyboard's.
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(vk as usize), LPARAM(0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(w: u32, h: u32) -> Picture {
        Picture { w, h, pixels: vec![0; (w * h) as usize] }
    }

    /// A framing kept on disk is read back; a broken one is the default.
    #[test]
    fn framing_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("launcher-banner-framing.txt");
        std::fs::write(&file, "2 0.25 0.75\r\n").unwrap();
        assert_eq!(read_framing(&file), Framing { zoom: 2.0, cx: 0.25, cy: 0.75 });
        std::fs::write(&file, "2 NaN 0.5").unwrap();
        assert_eq!(read_framing(&file), Framing::default());
        assert_eq!(read_framing(&dir.path().join("none.txt")), Framing::default());
    }

    /// The picture always covers the banner: zoom in range, no edge pulled into view.
    #[test]
    fn framing_stays_covering() {
        let p = picture(1000, 500);
        let f = clamped(Framing { zoom: 9.0, cx: 0.0, cy: 1.0 }, &p, 400, 100);
        assert_eq!(f.zoom, ZOOM_MOST);
        let half_x = 400.0 / 2.0 / (cover_scale(&p, 400, 100) * f.zoom) / 1000.0;
        assert!((f.cx - half_x).abs() < 1e-6, "{f:?}");
        // At zoom 1 a picture as wide as the banner cannot move across.
        let f = clamped(Framing { zoom: 0.5, cx: 0.9, cy: 0.5 }, &picture(400, 400), 400, 100);
        assert_eq!((f.zoom, f.cx), (1.0, 0.5));
    }

    /// The show box writes the row F1 shows, and only that row.
    #[test]
    fn show_box_writes_its_row() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("darner-settings.txt");
        std::fs::write(&file, "DARNER_MENU_DLSS=quality\r\n").unwrap();
        write_shown(&file, "0").unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("DARNER_MENU_DLSS=quality"), "{text}");
        assert!(text.lines().any(|l| l.trim() == "DARNER_MENU_LAUNCHER=0"), "{text}");
        write_shown(&file, "").unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(!text.lines().any(|l| l.trim() == "DARNER_MENU_LAUNCHER=0"), "{text}");
    }

    /// The launcher's actions end its window with a choice, and never restart the process.
    #[test]
    fn actions_end_the_window() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("darner-settings.txt");
        let setup = LauncherSetup { file: file.clone(), values: Box::new(BTreeMap::new), update: String::new, clear_shaders: Box::new(|| Ok(0)), pad: None };
        let mut menu = launcher_menu(&setup, 117);
        menu.activate_action(super::super::SAVE_RESTART, false);
        assert_eq!(menu.leave, Some(Leave::Play));
        menu.leave = None;
        menu.activate_action(super::super::PRELOAD, false);
        assert_eq!(menu.leave, None, "the first press only asks");
        menu.activate_action(super::super::PRELOAD, true);
        assert_eq!(menu.leave, Some(Leave::Preload));
        menu.activate_action(super::super::CLOSE, false);
        assert_eq!(menu.leave, Some(Leave::Back));
    }

    /// A change in the launcher is held, not saved at once as in the game.
    #[test]
    fn changes_wait_for_play() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("darner-settings.txt");
        let setup = LauncherSetup { file: file.clone(), values: Box::new(BTreeMap::new), update: String::new, clear_shaders: Box::new(|| Ok(0)), pad: None };
        let mut menu = launcher_menu(&setup, 117);
        let i = ITEMS.iter().position(|item| item.var == "DARNER_MENU_DLSS").unwrap();
        menu.change_and_save(i, 1);
        assert!(!file.exists(), "saved at once");
        assert!(menu.save());
        assert!(std::fs::read_to_string(&file).unwrap().contains("DARNER_MENU_DLSS="));
    }

    /// With `DARNER_LAUNCHER_PREVIEW=<path>`: the first page and the settings page as
    /// `<path>.bmp` and `<path>-settings.bmp`, to look at without a window.
    #[test]
    fn preview() {
        let Some(path) = std::env::var_os("DARNER_LAUNCHER_PREVIEW") else { return };
        let dir = tempfile::tempdir().unwrap();
        let setup = LauncherSetup { file: dir.path().join("darner-settings.txt"), values: Box::new(BTreeMap::new), update: String::new, clear_shaders: Box::new(|| Ok(0)), pad: None };
        let pct = 150;
        let layout = Layout::new(pct);
        let mut st = State {
            menu: launcher_menu(&setup, pct),
            setup,
            size: (layout.width, layout.height),
            settings: false,
            hover: Some(Spot::Play),
            hover_back: false,
            hover_close: false,
            updates: Arc::new(Mutex::new("Up to date".to_owned())),
            banner: None,
            banner_for: None,
            logo: None,
            logo_for: 0,
            picture: None,
            picture_read: true,
            framing: Framing::default(),
            edit: None,
            edit_hits: Vec::new(),
            mouse: (0, 0),
            confirm: None,
            confirm_hits: Vec::new(),
            choice: None,
        };
        let write = |name: &str, (w, h): (u32, u32), pixels: &[u8]| {
            let mut bmp = Vec::new();
            bmp.extend(b"BM");
            for v in [54 + pixels.len() as u32, 0, 54, 40, w, (h as i32).wrapping_neg() as u32] {
                bmp.extend(v.to_le_bytes());
            }
            bmp.extend(1u16.to_le_bytes());
            bmp.extend(32u16.to_le_bytes());
            bmp.extend([0u8; 24]);
            bmp.extend(pixels);
            std::fs::write(format!("{}{name}.bmp", path.to_string_lossy()), bmp).unwrap();
        };
        write("", st.size, &st.picture().expect("drawn"));
        st.settings = true;
        st.hover_back = true;
        write("-settings", st.size, &st.picture().expect("drawn"));
        st.confirm = Some(0);
        write("-confirm", st.size, &st.picture().expect("drawn"));
    }
}

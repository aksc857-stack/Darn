//! A player's F1 choices from the earlier Darner (`main`), taken once.
//!
//! The earlier Darner keeps what its F1 menu saved in `darner-settings.txt`
//! in the Darner folder, as `DARNER_X=value` lines (an empty value: unset).
//! This build keeps the same choices elsewhere: the title's options in the
//! settings file beside the saves (`settings.ini`), Darner's rows in the
//! menu's own file beside it (`menu_style.ini`). Without this, a player who
//! moves to this build starts from the defaults again.
//!
//! At the first start that finds the earlier file, each choice it holds is
//! written where this build keeps it, translated where the two name it
//! differently, and the menu's file is marked ([`TAKEN`]) so it happens once.
//! A choice this build already has (a value in its own files) stays, so does
//! one this build has no row or value for: those are named in what it says.
//! Controls and key bindings need nothing: both builds read the same
//! `controls.ini` beside `darner.exe`.

use std::collections::BTreeMap;
use std::path::Path;

use super::extra::{STARTS, Store, not_in_build};
use super::{SETTINGS, advanced, file, menu_path, menu_values, read_text, save};

/// The earlier Darner's F1 file, in the Darner folder.
pub const MAIN_FILE: &str = "darner-settings.txt";

/// The menu file's mark that the earlier file was taken.
const TAKEN: &str = "from_main";

/// Rows whose earlier value is not this build's value of the same meaning:
/// (variable, earlier value, this build's value; `None`: nothing like it).
/// An empty earlier value is the earlier Darner's unset, named here only
/// where unset means other than this build's default.
const RENAMED: &[(&str, &str, Option<&str>)] = &[
    // Screen effects: the earlier `DARNER_NO_...` is 1 to leave the effect
    // out (unset shows it); this build's row is the effect shown.
    ("DARNER_NO_VIGNETTE", "1", Some("0")),
    ("DARNER_NO_VIGNETTE", "", Some("1")),
    ("DARNER_NO_AIM_VIGNETTE", "1", Some("0")),
    ("DARNER_NO_AIM_VIGNETTE", "", Some("1")),
    ("DARNER_NO_SCREEN_GRADIENT", "1", Some("0")),
    ("DARNER_NO_SCREEN_GRADIENT", "", Some("1")),
    ("DARNER_NO_SCREEN_OVERLAY", "1", Some("0")),
    ("DARNER_NO_SCREEN_OVERLAY", "", Some("1")),
    ("DARNER_NO_LENS_FLARE", "1", Some("0")),
    ("DARNER_NO_LENS_FLARE", "", Some("1")),
    ("DARNER_NO_DOF", "1", Some("0")),
    ("DARNER_NO_DOF", "", Some("1")),
    // Input mode: the earlier names.
    ("DARNER_CONTROLS", "keyboard", Some("mnk")),
    ("DARNER_CONTROLS", "gamepad", Some("pad")),
    // Unset in the earlier Darner, where that is not this build's default.
    ("DARNER_GPU_UPLOAD", "", Some("1")),
    ("DARNER_WC_NO_BACK", "", Some("0")),
    ("DARNER_TEXTURE_NO_WAIT", "", Some("0")),
    ("DARNER_AMBIENT", "", Some("0")),
    ("DARNER_AMBIENT_AIR", "", Some("0")),
    ("DARNER_MOUSE_CAPTURE", "", Some("0")),
    ("DARNER_EARLY_DEPTH", "", Some("0")),
    ("DARNER_RECORDING_THREADS", "", None),
    ("DARNER_DLSS_PRESET", "auto", None),
];

/// This build's value for the row `start` of the earlier `value` of its
/// variable `var`: [`RENAMED`], else the same value if the row has it.
fn row_value(var: &str, value: &str, values: &[(&str, &str)]) -> Option<String> {
    let to = match RENAMED.iter().find(|(v, from, _)| *v == var && *from == value) {
        Some((_, _, to)) => (*to)?,
        None => value,
    };
    values.iter().any(|(v, _)| *v == to).then(|| to.to_owned())
}

/// The title's options for the earlier picture rows: (option, value), the
/// value as the settings file writes it.
fn options(earlier: &BTreeMap<String, String>) -> Vec<(&'static str, String)> {
    let get = |k: &str| earlier.get(k).map(String::as_str);
    let mut out = Vec::new();
    let series_s = get("DARNER_MENU_CONSOLE") == Some("series-s");
    let resolution = if series_s {
        get("DARNER_MENU_S_RES").and_then(|r| (r == "720").then_some("1280x720"))
    } else {
        // `1080to1440` is a 2560x1440 picture drawn at 1080 lines: the
        // output is what this build's row keeps.
        get("DARNER_MENU_RES").and_then(|r| match r {
            "1440" | "1080to1440" => Some("2560x1440"),
            "4k" => Some("3840x2160"),
            _ => None,
        })
    };
    if let Some(r) = resolution {
        out.push(("resolution", r.to_owned()));
    }
    match get("DARNER_MENU_DLSS") {
        Some("off") => out.push(("upscaler", "off".to_owned())),
        Some(mode @ ("dlaa" | "quality" | "balanced" | "performance" | "ultraperformance")) => {
            out.push(("upscaler", "dlss".to_owned()));
            let mode = match mode {
                "dlaa" => "native",
                "ultraperformance" => "ultra performance",
                m => m,
            };
            out.push(("upscaler_mode", mode.to_owned()));
        }
        _ => {}
    }
    match get("DARNER_MENU_FRAMEGEN") {
        Some("0") => out.push(("frame_generation", "off".to_owned())),
        Some(n @ ("2" | "3" | "4" | "5" | "6")) => out.push(("frame_generation", format!("{n}x"))),
        _ => {}
    }
    match get("DARNER_MENU_FG_TYPE") {
        Some("dlss") => out.push(("frame_generator", "dlss".to_owned())),
        Some("fsr" | "fsr4") => out.push(("frame_generator", "fsr".to_owned())),
        _ => {}
    }
    if let Some(fps @ ("30" | "60")) = get("DARNER_MENU_FPS") {
        out.push(("frame_rate", fps.to_owned()));
    }
    // The earlier Reflex row: unset is off.
    match get("DARNER_REFLEX") {
        Some("") => out.push(("reflex", "off".to_owned())),
        Some(r @ ("on" | "boost")) => out.push(("reflex", r.to_owned())),
        _ => {}
    }
    // As `darner run` reads the earlier variable (`texture_quality_levels`).
    let detail = match get("DARNER_TEXTURE_QUALITY").map(str::to_ascii_lowercase).as_deref() {
        Some("full") => Some("full"),
        Some("high" | "medium" | "half") => Some("1 level down"),
        Some("low") => Some("2 levels down"),
        _ => None,
    };
    if let Some(d) = detail {
        out.push(("texture_detail", d.to_owned()));
    }
    out
}

/// What [`take`] did: the choices written, and the earlier lines left as
/// they were (this build had a value already, or has no row or value).
#[derive(Debug, Default, PartialEq)]
pub struct Taken {
    pub written: Vec<String>,
    pub left: Vec<String>,
}

/// The earlier lines of `text` (`NAME=value`, quotes around a value dropped,
/// as the earlier Darner reads them; the last of a name wins).
fn parse(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().trim_matches(['"', '\'', '`']).trim().to_owned()))
        .filter(|(k, _)| k.starts_with("DARNER_"))
        .collect()
}

/// Takes the earlier Darner's F1 choices in `home` (once) into the files
/// beside `settings`. `None` when there is nothing to take or it was taken
/// before. Before the title starts, before the menu's file is read.
pub fn take(settings: &Path, home: &Path) -> Option<Taken> {
    let mut menu = menu_values(settings);
    if menu.contains_key(TAKEN) {
        return None;
    }
    let earlier = parse(&std::fs::read_to_string(home.join(MAIN_FILE)).ok()?);
    let mut taken = Taken::default();
    let mut used: Vec<&str> = Vec::new();

    // Darner's rows, kept in the menu's file.
    for o in STARTS.iter().filter(|o| o.store == Store::Menu) {
        let Some(var) = o.first.filter(|v| v.starts_with("DARNER_")) else { continue };
        let Some(value) = earlier.get(var) else { continue };
        used.push(var);
        if not_in_build(o.key).is_some() || advanced::WAITING.contains(&o.key) || menu.contains_key(o.key) {
            taken.left.push(format!("{var}={value}"));
            continue;
        }
        match row_value(var, value, o.values) {
            // The default is kept as no value, as the menu keeps it.
            Some(to) if to == o.values[0].0 => {}
            Some(to) => {
                taken.written.push(format!("{}={to}", o.key));
                menu.insert(o.key.to_owned(), to);
            }
            None => taken.left.push(format!("{var}={value}")),
        }
    }
    if let Some(console @ ("series-x" | "series-s")) = earlier.get("DARNER_MENU_CONSOLE").map(String::as_str) {
        used.push("DARNER_MENU_CONSOLE");
        if menu.contains_key("console") {
            taken.left.push(format!("DARNER_MENU_CONSOLE={console}"));
        } else {
            taken.written.push(format!("console={console}"));
            menu.insert("console".to_owned(), console.to_owned());
        }
    }

    // The title's options, kept in the settings file: only where it has
    // none of its own ("default"). Without the file yet, it is written with
    // its defaults first, as the title's start would.
    let text = match read_text(settings) {
        Ok(text) => text,
        Err(_) => file::default_text(),
    };
    let mut ini = file::File::parse(&text);
    let mut changed = false;
    for (key, value) in options(&earlier) {
        let Some(def) = SETTINGS.iter().find(|d| d.key == key) else { continue };
        if !def.choices.iter().any(|c| c.text == value) {
            continue;
        }
        let own = ini.entries().filter(|e| e.key == key).last().map(|e| e.value.to_owned());
        if own.as_deref().is_some_and(|v| v != "default") {
            taken.left.push(format!("{key}={value}"));
            continue;
        }
        ini.set(key, &value, def.page);
        taken.written.push(format!("{key}={value}"));
        changed = true;
    }
    for (var, value) in &earlier {
        let picture = [
            "DARNER_MENU_RES",
            "DARNER_MENU_S_RES",
            "DARNER_MENU_DLSS",
            "DARNER_MENU_FRAMEGEN",
            "DARNER_MENU_FG_TYPE",
            "DARNER_MENU_FPS",
            "DARNER_REFLEX",
            "DARNER_TEXTURE_QUALITY",
        ];
        if !picture.contains(&var.as_str()) && !used.contains(&var.as_str()) && !value.is_empty() {
            taken.left.push(format!("{var}={value}"));
        }
    }

    if changed && let Err(e) = save(settings, &ini.text()) {
        println!("settings       earlier F1 choices: {} not written ({e})", settings.display());
        return None;
    }
    menu.insert(TAKEN.to_owned(), "1".to_owned());
    let text: String = menu.iter().map(|(k, x)| format!("{k} = {x}\n")).collect();
    if let Err(e) = save(&menu_path(settings), &text) {
        println!("settings       earlier F1 choices: menu file not written ({e})");
    }
    Some(taken)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("darner-frommain-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn earlier_choices_land_where_this_build_keeps_them_once() {
        let home = dir("home");
        let data = dir("data");
        let settings = data.join("settings.ini");
        std::fs::write(
            home.join(MAIN_FILE),
            "# Saved by the F1 menu\nDARNER_MENU_SETTINGS_VERSION=3\nDARNER_MENU_RES=1440\nDARNER_MENU_DLSS=dlaa\n\
             DARNER_MENU_FRAMEGEN=3\nDARNER_MENU_FG_TYPE=dlss\nDARNER_MENU_FPS=60\nDARNER_HDR=1\nDARNER_MENU_RT=software\n\
             DARNER_NO_DOF=\nDARNER_CONTROLS=keyboard\nDARNER_MENU_CONSOLE=series-x\nDARNER_PORTED_CORE_UPLOAD=0\n",
        )
        .unwrap();
        let t = take(&settings, &home).expect("taken");
        let ini = std::fs::read_to_string(&settings).unwrap();
        for line in ["resolution = 2560x1440", "upscaler = dlss", "upscaler_mode = native", "frame_generation = 3x", "frame_generator = dlss", "frame_rate = 60"] {
            assert!(ini.lines().any(|l| l.trim() == line), "{line} in\n{ini}");
        }
        let menu = menu_values(&settings);
        assert_eq!(menu.get("hdr").map(String::as_str), Some("1"));
        assert_eq!(menu.get("ray_tracing").map(String::as_str), Some("software"));
        // Unset in the earlier Darner shows depth of field: this build's row is the effect shown.
        assert_eq!(menu.get("depth_of_field").map(String::as_str), Some("1"));
        assert_eq!(menu.get("controls").map(String::as_str), Some("mnk"));
        assert_eq!(menu.get("console").map(String::as_str), Some("series-x"));
        assert!(t.left.iter().any(|l| l == "DARNER_PORTED_CORE_UPLOAD=0"), "{t:?}");
        // Once: the second start takes nothing.
        assert_eq!(take(&settings, &home), None);
    }

    #[test]
    fn this_builds_own_choices_stay() {
        let home = dir("home2");
        let data = dir("data2");
        let settings = data.join("settings.ini");
        std::fs::write(&settings, "[picture]\nresolution = 1920x1080\nframe_rate = default\n").unwrap();
        std::fs::write(menu_path(&settings), "hdr = 0\n").unwrap();
        std::fs::write(home.join(MAIN_FILE), "DARNER_MENU_RES=4k\nDARNER_MENU_FPS=30\nDARNER_HDR=1\nDARNER_NO_VIGNETTE=1\n").unwrap();
        let t = take(&settings, &home).expect("taken");
        let ini = std::fs::read_to_string(&settings).unwrap();
        assert!(ini.contains("resolution = 1920x1080") && ini.contains("frame_rate = 30"), "{ini}");
        assert_eq!(menu_values(&settings).get("hdr").map(String::as_str), Some("0"));
        // The earlier 1 (vignette left out) is this build's default (0): nothing written.
        assert_eq!(menu_values(&settings).get("vignette"), None);
        assert!(t.left.contains(&"resolution=3840x2160".to_owned()) && t.left.contains(&"DARNER_HDR=1".to_owned()), "{t:?}");
    }

    #[test]
    fn nothing_to_take_without_the_earlier_file() {
        let home = dir("home3");
        let data = dir("data3");
        assert_eq!(take(&data.join("settings.ini"), &home), None);
        assert!(!menu_path(&data.join("settings.ini")).exists());
    }
}

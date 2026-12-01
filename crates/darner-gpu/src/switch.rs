//! The `DARNER_*` on/off switches (`DARNER_D3D12_DEBUG=1` and its siblings).

use std::ffi::OsStr;

/// Whether a switch's value turns it on: it is set, and is not `0`.
///
/// A switch used to be on whenever its variable existed, so `DARNER_D3D12_WARP=0` (typed to switch it off, or left
/// over from comparing two runs) still selected the software adapter. Any other value keeps the old meaning.
fn value_is_on(value: Option<&OsStr>) -> bool {
    value.is_some_and(|v| v != "0")
}

/// Whether the environment variable `name` switches something on (or, unset, its
/// [`intel_default`] does).
pub(crate) fn on(name: &str) -> bool {
    match std::env::var_os(name) {
        Some(value) => value_is_on(Some(&value)),
        None => value_is_on(intel_default(name).map(OsStr::new)),
    }
}

/// Whether the host card is an Intel one ([`set_intel`]).
static INTEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Switches an Intel card gets when their variables are unset (VIctory-NVIDIA's `docs/arc-perf-frame.md`):
/// the CPU-side work the Arc A770's frame was found bound by, untimed on that card when
/// these were made defaults. Each is turned off as before by setting its variable (`0`).
///
/// - `DARNER_LAZY_COMPARE_MB`: the constants heap (174 MB), declared written by the
///   skinning passes, no longer makes every constant fill out of it wait for flights or be
///   planned onto the card (47-137 ms a frame of the submitting thread in the prison cell).
///   Accepted: a piece written for the first time is read as the title has it until the
///   sweep finds it.
/// - `DARNER_CARD_STEPS_JOIN`: the ~1,000 copies of some hundred bytes a frame into the
///   buffer between, joined where their places lie within 4 KiB of one another.
///
/// These two carried the cell runs' gain (4.3 to 5.6 fps, 2026-12-01). `DARNER_LAZY_NARROW`,
/// `DARNER_TABLE_SAME`, `DARNER_ROOT_SAME` and `DARNER_THIN_COALESCE` were defaults too and
/// each moved fps by less than run-to-run noise, so they are no longer (still `1` to set).
/// - `DARNER_LATE_WAIT=2`: the present settles the flights in the air again (stage 3 does
///   not). At stage 3 the A770 drew skinned characters with vertices thrown across the
///   screen, in the café and in the prison cell, in every run of 2026-12-01 but one; at 1
///   and at 2 in none. Stage 2 cost about 8% (median 4.8 fps against 5.2), stage 1 about
///   15%; the relay off (`DARNER_RELAY=0`), also free of them, 44%.
const INTEL_DEFAULTS: [(&str, &str); 3] = [
    ("DARNER_LAZY_COMPARE_MB", "64"),
    ("DARNER_CARD_STEPS_JOIN", "4096"),
    ("DARNER_LATE_WAIT", "2"),
];

/// Whether the host card is an Intel one (false until the device is made).
pub(crate) fn intel() -> bool {
    INTEL.load(std::sync::atomic::Ordering::Relaxed)
}

/// Notes the host card's vendor (when the device is made, before any list is translated),
/// and logs the defaults it brings.
pub(crate) fn set_intel(intel: bool) {
    INTEL.store(intel, std::sync::atomic::Ordering::Relaxed);
    if intel {
        let taken: Vec<String> = INTEL_DEFAULTS
            .iter()
            .filter(|(name, _)| std::env::var_os(name).is_none())
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        tracing::info!(defaults = %taken.join(" "), "switches an Intel card gets unless set");
    }
}

/// The value an Intel card gives `name` when it is unset ([`INTEL_DEFAULTS`]). None in unit
/// tests: a test that makes a device on an Intel card would otherwise change the switches of
/// the tests run after it.
fn intel_default(name: &str) -> Option<&'static str> {
    if cfg!(test) || !INTEL.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    INTEL_DEFAULTS.iter().find(|(n, _)| *n == name).map(|(_, value)| *value)
}

/// `std::env::var(name)`, or unset, its [`intel_default`].
pub(crate) fn var(name: &str) -> Option<String> {
    std::env::var(name).ok().or_else(|| intel_default(name).map(String::from))
}

/// A switch that is on unless its variable is `0`, read once; with
/// `DARNER_AB` naming it (diagnostics builds, `crate::ab`), on and off while
/// the title runs.
#[cfg(windows)]
#[macro_export]
#[doc(hidden)]
macro_rules! toggled {
    ($name:literal) => {{
        #[cfg(any(feature = "diagnostics", feature = "ab"))]
        {
            static BIT: std::sync::OnceLock<Result<bool, u32>> = std::sync::OnceLock::new();
            match BIT.get_or_init(|| match $crate::ab::bit($name) {
                Some(bit) => Err(bit),
                None => Ok(std::env::var_os($name).is_none_or(|v| v != "0")),
            }) {
                Ok(on) => *on,
                Err(bit) => $crate::ab::on(*bit),
            }
        }
        #[cfg(not(any(feature = "diagnostics", feature = "ab")))]
        {
            static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            *ON.get_or_init(|| std::env::var_os($name).is_none_or(|v| v != "0"))
        }
    }};
}

/// A switch that is off unless its variable is `1`, read once; with
/// `DARNER_AB` naming it (diagnostics builds), on and off while the title
/// runs.
#[cfg(windows)]
#[macro_export]
#[doc(hidden)]
macro_rules! asked_for {
    ($name:literal) => {{
        static ASKED: std::sync::OnceLock<Result<bool, u32>> = std::sync::OnceLock::new();
        let asked = ASKED.get_or_init(|| {
            #[cfg(any(feature = "diagnostics", feature = "ab"))]
            if let Some(bit) = $crate::ab::bit($name) {
                return Err(bit);
            }
            Ok(std::env::var_os($name).is_some_and(|v| v == "1"))
        });
        match *asked {
            Ok(on) => on,
            #[cfg(any(feature = "diagnostics", feature = "ab"))]
            Err(bit) => $crate::ab::on(bit),
            #[cfg(not(any(feature = "diagnostics", feature = "ab")))]
            Err(_) => false,
        }
    }};
}

#[cfg(test)]
mod tests {
    use super::value_is_on;
    use std::ffi::OsStr;

    #[test]
    fn unset_is_off() {
        assert!(!value_is_on(None));
    }

    #[test]
    fn zero_is_off() {
        assert!(!value_is_on(Some(OsStr::new("0"))));
    }

    #[test]
    fn one_is_on() {
        assert!(value_is_on(Some(OsStr::new("1"))));
    }

    #[test]
    fn other_values_keep_their_old_meaning() {
        // Documented as `=1`; anything else that was on before stays on: only `0` is new.
        for value in ["", "true", "yes", "2", "00", " 0", "0 "] {
            assert!(value_is_on(Some(OsStr::new(value))), "{value:?}");
        }
    }
}

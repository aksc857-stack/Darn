//! Lines the start adds to the notice at the top of the picture
//! (`host::panel::Notice`), above the warm-up and frame generation lines.

use std::sync::{Mutex, OnceLock};

static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
static BUILD_NAME: OnceLock<&'static str> = OnceLock::new();

/// Records the build this binary is (`apps/darner` sets this from `DARNER_BUILD` at startup).
pub fn set_build(name: &'static str) {
    let _ = BUILD_NAME.set(name);
}

/// The build this program is (`DARNER_BUILD_NAME`, else the release tag it
/// was built at, with the commits since: `v2026.12.02.01-3`).
pub fn build() -> &'static str {
    BUILD_NAME.get().copied().unwrap_or("unknown")
}

/// Adds `lines` to the start's notice. Call before the title makes its swap
/// chain: the notice is put together once, when the first frame is shown.
pub fn add(lines: &[&str]) {
    LINES.lock().unwrap_or_else(|e| e.into_inner()).extend(lines.iter().map(|l| l.to_string()));
}

/// What [`add`] was given, in order.
pub(crate) fn lines() -> Vec<String> {
    LINES.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

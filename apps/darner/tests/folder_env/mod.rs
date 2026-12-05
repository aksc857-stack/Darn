use std::{path::Path, process::Command};

pub(super) fn command(tmp: &Path, local: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_darner"));
    // Startup carries legacy values over when their current names are absent.
    for suffix in [
        "HOME",
        "HOME_PICKED",
        "CACHE_DIR",
        "CACHE_DIR_PICKED",
        "CONFIG",
        "DATA_DIR",
        "LOG_FILE",
    ] {
        cmd.env_remove(format!("DARNER_{suffix}"));
        cmd.env_remove(format!("VICTORY_{suffix}"));
    }
    cmd.current_dir(tmp).env("LOCALAPPDATA", local);
    cmd
}

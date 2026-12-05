//! Repository maintenance. Run with `cargo xtask <command>`.

mod policy;

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "xtask")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Enforce the asset policy: the repository holds only small text files
    /// we wrote. Checks tracked and untracked-but-not-ignored files.
    Policy {
        /// Check only what is staged for commit (used by the pre-commit hook).
        #[arg(long)]
        staged: bool,
    },
    /// Point git at .githooks/ so every commit runs the policy check.
    InstallHooks,
}

/// The claim a successful install makes.
const HOOKS_RUN: &str = "hooks installed: commits now run `cargo xtask policy --staged`";

fn main() -> Result<()> {
    let root = workspace_root();
    match Cli::parse().command {
        Cmd::Policy { staged } => policy::run(&root, staged),
        Cmd::InstallHooks => install_hooks(&root),
    }
}

fn install_hooks(root: &Path) -> Result<()> {
    let hook = root.join(".githooks/pre-commit");
    anyhow::ensure!(
        hook.is_file(),
        "{} is missing: this checkout cannot run the asset policy on commits",
        hook.display()
    );
    // Verify before writing the config, so a failed check leaves nothing behind.
    let claim = installed(hook_mode(&hook)?)?;
    let status = Command::new("git")
        .args(["config", "core.hooksPath", ".githooks"])
        .current_dir(root)
        .status()
        .context("running git")?;
    anyhow::ensure!(
        status.success(),
        "git config failed (is this a git repository?)"
    );
    println!("{claim}");
    Ok(())
}

/// The claim to print once `core.hooksPath` is written, for a hook whose mode is
/// `mode` (`None` where the host has no execute bit to read), or the error
/// saying the install gated nothing. Pure, so the claim is testable without git.
fn installed(mode: Option<u32>) -> Result<String> {
    match mode {
        // Git asks the OS whether it may execute the hook (`access(X_OK)`) and
        // silently ignores one it may not. A mode with no execute bit at all is
        // refused for every user, and that is exactly what checking out a
        // 100644 entry gives you — the state in which this line promised a gate
        // that did not exist. A mode with some execute bit is left to the OS:
        // it evaluates the caller's class, and this process cannot know whether
        // it is the owner, so claiming failure there could be wrong too.
        Some(mode) if mode & 0o111 == 0 => bail!(
            "`.githooks/pre-commit` is mode {mode:04o}: git will ignore it and no commit is \
             checked. Run `git update-index --chmod=+x .githooks/pre-commit`, then \
             `git checkout -- .githooks/pre-commit` (or `chmod +x` it), and run this again"
        ),
        Some(_) => Ok(HOOKS_RUN.to_owned()),
        // Windows keeps no execute bit for the file and Git for Windows runs
        // hooks without one, so there is nothing to check here; say that rather
        // than implying the mode a POSIX clone will check out was verified.
        None => Ok(format!(
            "{HOOKS_RUN} here: Windows runs the hook without an execute bit, so its mode was \
             not checked — a POSIX clone ignores `.githooks/pre-commit` unless it is executable"
        )),
    }
}

#[cfg(unix)]
fn hook_mode(hook: &Path) -> Result<Option<u32>> {
    use std::os::unix::fs::PermissionsExt;

    Ok(Some(
        std::fs::metadata(hook)
            .with_context(|| format!("reading the mode of {}", hook.display()))?
            .permissions()
            .mode(),
    ))
}

/// Windows has no execute bit to read; see `installed`'s `None` arm.
#[cfg(not(unix))]
fn hook_mode(_hook: &Path) -> Result<Option<u32>> {
    Ok(None)
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("xtask lives in the workspace")
        .into()
}

#[cfg(test)]
mod tests {
    use super::{HOOKS_RUN, installed};

    /// `install-hooks` must not claim a gate it cannot see: git ignores a hook
    /// with no execute bit, which is what a checkout of the tracked 100644 entry
    /// gave every POSIX clone.
    #[test]
    fn an_install_claims_a_gate_only_for_an_executable_hook() {
        let runs = installed(Some(0o100755)).unwrap();
        assert!(runs.contains("commits now run"), "{runs}");
        assert_eq!(runs, HOOKS_RUN);
        // Any execute bit is enough for the check; 0o744 is an owner-only hook.
        assert!(installed(Some(0o100744)).is_ok());
        for ignored in [0o100644, 0o100444] {
            let err = installed(Some(ignored))
                .expect_err("a hook with no execute bit is ignored by git")
                .to_string();
            assert!(err.contains("git will ignore"), "{err}");
            assert!(err.contains("chmod"), "the error names the remedy: {err}");
        }
        // No execute bit to read: admit the gap instead of claiming the mode.
        let windows = installed(None).unwrap();
        assert!(windows.contains(HOOKS_RUN), "{windows}");
        assert!(windows.contains("not checked"), "{windows}");
        assert!(windows.contains("POSIX"), "{windows}");
    }
}

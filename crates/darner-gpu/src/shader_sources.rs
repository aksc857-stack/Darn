//! Bounded, explicitly selected source capture before pipeline exclusion.
//!
//! `DARNER_SHADER_SAVE` runs after translation, so it cannot explain a program
//! the play preset excludes before translation. This separate capture records
//! only requested source containers when first registered. It neither translates
//! them nor asks the driver to create or run their pipelines. No file work occurs
//! while the shared shader-table lock is held. The binary validates the asset
//! policy before configuring this module; normal launches configure nothing.

use std::collections::HashSet;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

const MOST_HASHES: usize = 64;
const MOST_BYTES: usize = 64 << 20;
const MOST_CONTAINER: usize = 16 << 20;

struct Capture {
    folder: PathBuf,
    hashes: HashSet<String>,
    budget: Mutex<Budget>,
}

#[derive(Default)]
struct Budget {
    attempted: HashSet<String>,
    bytes: usize,
}

static CAPTURE: OnceLock<Capture> = OnceLock::new();

fn fits_budget(used: usize, incoming: usize) -> bool {
    incoming <= MOST_CONTAINER && used.checked_add(incoming).is_some_and(|n| n <= MOST_BYTES)
}

fn selected(spec: &str) -> anyhow::Result<HashSet<String>> {
    let mut hashes = HashSet::new();
    for hash in spec.split(',').map(str::trim) {
        anyhow::ensure!(hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "shader source capture requires comma-separated16-digit hashes, not wildcards");
        hashes.insert(hash.to_ascii_lowercase());
        anyhow::ensure!(hashes.len() <= MOST_HASHES, "at most64 shader source hashes may be captured");
    }
    anyhow::ensure!(!hashes.is_empty(), "shader source capture requires at least one hash");
    Ok(hashes)
}

/// The caller must validate the absolute folder with ensure_outside_repo first.
pub(crate) fn configure(folder: PathBuf, spec: &str) -> anyhow::Result<()> {
    let hashes = selected(spec)?;
    anyhow::ensure!(folder.is_absolute(), "shader source capture needs an absolute folder");
    std::fs::create_dir_all(&folder)?;
    let folder = folder.canonicalize()?;
    CAPTURE.set(Capture { folder, hashes, budget: Mutex::default() })
        .map_err(|_| anyhow::anyhow!("shader source capture was already configured"))
}

impl Capture {
    fn save(&self, hash: &str, stage: &str, bytes: &[u8]) -> std::io::Result<bool> {
        if !self.hashes.contains(hash) { return Ok(false); }
        // Stage labels come from our pipeline constructors, not the title.
        if stage.is_empty() || !stage.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid shader stage label"));
        }
        {
            let mut budget = self.budget.lock().unwrap_or_else(|e| e.into_inner());
            if !fits_budget(budget.bytes, bytes.len()) {
                return Err(std::io::Error::other("shader source capture byte limit reached"));
            }
            if !budget.attempted.insert(hash.to_owned()) { return Ok(false); }
            budget.bytes += bytes.len();
        }
        let path = self.folder.join(format!("{hash}.{stage}.cdxil"));
        // Existing captures are never truncated, including after a failed run.
        let mut file = tempfile::NamedTempFile::new_in(&self.folder)?;
        file.write_all(bytes)?;
        match file.persist_noclobber(path) {
            Ok(_) => {}
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
            Err(e) => return Err(e.error),
        }
        Ok(true)
    }
}

pub(crate) fn record(hash: &str, stage: &str, bytes: &[u8]) {
    let Some(capture) = CAPTURE.get() else { return };
    match capture.save(hash, stage, bytes) {
        Ok(true) => tracing::info!(hash, stage, bytes = bytes.len(), "selected shader source captured before pipeline policy"),
        Ok(false) => {}
        Err(error) => tracing::warn!(hash, stage, %error, "selected shader source capture failed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_is_explicit_bounded_and_case_insensitive() {
        assert_eq!(selected("0123456789ABCDEF,0123456789abcdef").unwrap().len(), 1);
        for bad in ["", "*", "1234", "0123456789abcdef,", "../0123456789abc"] {
            assert!(selected(bad).is_err(), "{bad}");
        }
        let many = (0..65).map(|n| format!("{n:016x}")).collect::<Vec<_>>().join(",");
        assert!(selected(&many).is_err());
    }

    #[test]
    fn only_selected_sources_are_saved_once_without_overwriting_existing_files() {
        let folder = tempfile::tempdir().unwrap();
        let bytes = b"synthetic source container, not a GPU program";
        let hash = blake3::hash(bytes).to_hex()[..16].to_owned();
        let capture = Capture { folder: folder.path().to_owned(), hashes: selected(&hash).unwrap(), budget: Mutex::default() };
        assert!(!capture.save("0000000000000000", "compute", bytes).unwrap());
        assert!(capture.save(&hash, "compute", bytes).unwrap());
        assert!(!capture.save(&hash, "compute", b"changed").unwrap());
        assert_eq!(std::fs::read(folder.path().join(format!("{hash}.compute.cdxil"))).unwrap(), bytes);
        assert_eq!(capture.budget.lock().unwrap().bytes, bytes.len());
        let second = Capture { folder: folder.path().to_owned(), hashes: selected(&hash).unwrap(), budget: Mutex::default() };
        assert!(!second.save(&hash, "compute", b"different run").unwrap());
        assert_eq!(std::fs::read(folder.path().join(format!("{hash}.compute.cdxil"))).unwrap(), bytes);
        assert!(second.save(&hash, "../escape", bytes).is_err());
    }

    #[test]
    fn capture_budget_refuses_an_excess_before_creating_a_file() {
        assert!(fits_budget(MOST_BYTES - MOST_CONTAINER, MOST_CONTAINER));
        assert!(!fits_budget(0, MOST_CONTAINER + 1));
        assert!(!fits_budget(MOST_BYTES, 1));
        assert!(!fits_budget(usize::MAX, 1));
        let folder = tempfile::tempdir().unwrap();
        let hash = "0123456789abcdef";
        let capture = Capture { folder: folder.path().to_owned(), hashes: selected(hash).unwrap(),
            budget: Mutex::new(Budget { attempted: HashSet::new(), bytes: MOST_BYTES }) };
        assert!(capture.save(hash, "pixel", &[0]).is_err());
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 0);
    }
}

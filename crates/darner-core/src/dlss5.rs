//! DLL discovery shared by the launcher and the live neural render pass.
use std::io::Read;
use std::path::{Path, PathBuf};

pub const HOST: &str = "DARNER_NR_HOST";
pub const RUNTIME: &str = "DARNER_NR_RUNTIME";
pub const SDK_DIR: &str = "dlss5-sdk";
pub const FILES: [&str; 2] = ["dlssnr_host.dll", "nvngx_dlssnr.dll"];

pub fn strength(value: &str) -> u32 {
    let value = value.trim();
    value.parse::<u32>().map(|n| n.min(6)).unwrap_or_else(|_| {
        u32::from(value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("on"))
    })
}

fn dll(path: &Path, minimum: u64) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else { return false };
    let mut header = [0; 2];
    file.metadata().is_ok_and(|m| m.len() >= minimum)
        && file.read_exact(&mut header).is_ok() && header == *b"MZ"
}

pub fn complete(paths: &[PathBuf; 2]) -> bool {
    dll(&paths[0], 20_000) && dll(&paths[1], 60_000_000)
}

pub fn overrides() -> [Option<PathBuf>; 2] {
    [HOST, RUNTIME].map(|key| std::env::var_os(key).filter(|v| !v.is_empty()).map(PathBuf::from))
}

pub fn find(named: &[Option<PathBuf>; 2]) -> Option<[PathBuf; 2]> {
    let exe = std::env::current_exe().ok()?;
    let beside = exe.parent()?;
    let homes = [crate::config::home_override(), std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("darner"))];
    let dirs = named.iter().flatten().filter_map(|p| p.parent().map(Path::to_owned))
        .chain([beside.join("dlss5"), beside.to_owned()])
        .chain(homes.into_iter().flatten().map(|p| p.join(SDK_DIR)));
    for dir in dirs {
        let pair = std::array::from_fn(|i| named[i].clone().unwrap_or_else(|| dir.join(FILES[i])));
        if complete(&pair) {
            return Some([std::path::absolute(&pair[0]).ok()?, std::path::absolute(&pair[1]).ok()?]);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn strength_accepts_the_new_levels_and_caps_at_six() {
        for (input, expected) in [("", 0), ("0", 0), ("on", 1), ("TRUE", 1), ("4", 4), ("5", 5), (" 6 ", 6), ("7", 6)] {
            assert_eq!(strength(input), expected, "{input}");
        }
    }

    #[test]
    fn explicit_paths_may_be_split_but_not_replaced_by_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let custom = dir.path().join("custom paths");
        std::fs::create_dir(&custom).unwrap();
        let paths = [dir.path().join("bridge.dll"), custom.join("runtime.dll")];
        for (file, length) in paths.iter().zip([20_000, 60_000_000]) {
            let mut f = std::fs::File::create(file).unwrap();
            f.write_all(b"MZ").unwrap();
            f.set_len(length).unwrap();
        }
        let named = paths.clone().map(Some);
        assert_eq!(find(&named), Some(paths.clone()));
        std::fs::write(&paths[1], b"MZtruncated").unwrap();
        assert!(find(&named).is_none());
    }
}

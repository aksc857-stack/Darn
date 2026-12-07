//! Where the user's files live.
//!
//! Resolution order for each value: environment variable, then the config
//! file (`DARNER_CONFIG`, else `./darner.toml`), then the default.
//! See `darner.example.toml` at the repository root.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::policy::{ensure_outside_repo, is_within};

#[derive(Debug, Default, Clone)]
pub struct Config {
    /// The user's dump of the title.
    pub game_dir: Option<PathBuf>,
    /// Optional directory for temporary sparse physical-page pools under Wine.
    pub physical_pages_dir: Option<PathBuf>,
    /// Root for all derived data. Always outside the repository.
    pub cache_dir: PathBuf,
    /// What titles write and must keep (persistent local storage). Never
    /// inside the cache, which may be deleted at any time.
    pub data_dir: PathBuf,
    /// Other titles used to exercise platform-level code.
    pub test_titles: Vec<PathBuf>,
    /// The config file that was read, if any.
    pub source: Option<PathBuf>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    #[serde(default)]
    paths: FilePaths,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FilePaths {
    game_dir: Option<PathBuf>,
    physical_pages_dir: Option<PathBuf>,
    cache_dir: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    #[serde(default)]
    test_titles: Vec<PathBuf>,
}

impl Config {
    /// Loads configuration from the environment and the config file.
    pub fn load() -> Result<Self> {
        Self::load_from(Path::new("darner.toml"), |k| std::env::var_os(k))
    }

    fn load_from(
        default_path: &Path,
        env: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Result<Self> {
        let explicit = explicit_config_path(&env);
        let path = explicit.as_deref().unwrap_or(default_path);
        let (source, parsed) = match std::fs::symlink_metadata(path) {
            Err(err) if err.kind() == ErrorKind::NotFound => {
                anyhow::ensure!(
                    explicit.is_none(),
                    "DARNER_CONFIG points at {}, which does not exist",
                    path.display()
                );
                (None, FileConfig::default())
            }
            result => {
                let metadata = result.with_context(|| format!("checking {}", path.display()))?;
                // Follow links, but don't treat a dangling link as a missing optional file.
                let metadata = if metadata.is_symlink() {
                    std::fs::metadata(path)
                        .with_context(|| format!("resolving {}", path.display()))?
                } else {
                    metadata
                };
                anyhow::ensure!(
                    metadata.is_file(),
                    "{} is not a regular file",
                    path.display()
                );
                let text = std::fs::read_to_string(path)
                    .with_context(|| format!("reading {}", path.display()))?;
                let parsed: FileConfig =
                    toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;
                (Some(path.to_path_buf()), parsed)
            }
        };
        Self::resolve_with(parsed.paths, source, env, wine::cache_on_a_disk)
    }

    /// [`Self::resolve_with`] off Wine, as the tests resolve.
    #[cfg(test)]
    fn resolve(
        file: FilePaths,
        source: Option<PathBuf>,
        env: impl Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Result<Self> {
        Self::resolve_with(file, source, env, |_| false)
    }

    /// `wine_disk` says whether file-backed pages are the default for this
    /// cache folder: under Wine on a disk ([`wine::cache_on_a_disk`]).
    fn resolve_with(
        file: FilePaths,
        source: Option<PathBuf>,
        env: impl Fn(&str) -> Option<std::ffi::OsString>,
        wine_disk: impl Fn(&Path) -> bool,
    ) -> Result<Self> {
        let env_path = |k: &str| env(k).filter(|v| !v.is_empty()).map(PathBuf::from);
        // An empty path in the file means unset, as it does in the environment:
        // the empty path is not "the default" but the process's working
        // directory, so `cache_dir = ''` wrote the cache into whatever folder
        // darner was started from instead of under `%LOCALAPPDATA%\darner`.
        let file_path = |p: Option<PathBuf>| p.filter(|p| !p.as_os_str().is_empty());
        let test_titles = match env("DARNER_TEST_TITLES") {
            Some(v) if !v.is_empty() => std::env::split_paths(&v)
                .filter(|p| !p.as_os_str().is_empty())
                .collect(),
            _ => file.test_titles.into_iter().filter(|p| !p.as_os_str().is_empty()).collect(),
        };
        let cache_dir = env_path("DARNER_CACHE_DIR")
            .or_else(|| file_path(file.cache_dir))
            .map_or_else(|| default_dir("cache", &env), Ok)?;
        let data_dir = env_path("DARNER_DATA_DIR")
            .or_else(|| file_path(file.data_dir))
            .map_or_else(|| default_dir("data", &env), Ok)?;
        let directory = file_path(file.physical_pages_dir);
        // Unset and no folder in the file: on under Wine when the cache is on a disk
        // (#800: about 6 GB less commit, 7 GB more available RAM, fps and stutter unchanged).
        let physical_pages_dir = match env("DARNER_FILE_BACKED_PAGES").filter(|v| !v.is_empty()) {
            Some(v) if v == "1" => Some(directory.unwrap_or_else(|| cache_dir.join("physical-pages"))),
            Some(_) => None,
            None => directory
                .or_else(|| wine_disk(&cache_dir).then(|| cache_dir.join("physical-pages"))),
        };
        if is_within(&data_dir, &cache_dir)? {
            anyhow::bail!(
                "data_dir ({}) must not be the cache_dir ({}) or inside it: the cache may be \
                 deleted at any time",
                data_dir.display(),
                cache_dir.display()
            );
        }
        Ok(Config {
            game_dir: env_path("DARNER_GAME_DIR").or_else(|| file_path(file.game_dir)),
            physical_pages_dir,
            cache_dir,
            data_dir,
            test_titles,
            source,
        })
    }

    /// Returns `<cache>/<sub>`, creating it, after checking the asset policy.
    pub fn cache_subdir(&self, sub: &str) -> Result<PathBuf> {
        subdir(&self.cache_dir, sub)
    }

    /// Creates the configured sparse-page pool directory only when a title
    /// will use it, and returns an absolute path that remains valid if the
    /// title changes the process working directory.
    pub fn prepare_page_files(&self) -> Result<Option<PathBuf>> {
        if let Some(choice) = wine::CHOICE.get() {
            println!("physical pages : {choice}");
        }
        self.physical_pages_dir
            .as_ref()
            .map(|dir| checked_dir(std::path::absolute(dir)?))
            .transpose()
    }

    /// Returns `<data>/<sub>`, creating it, after checking the asset policy.
    pub fn data_subdir(&self, sub: &str) -> Result<PathBuf> {
        subdir(&self.data_dir, sub)
    }

    /// Every path this configuration resolves, for policy validation (`darner config`).
    pub fn configured_paths(&self) -> impl Iterator<Item = &Path> {
        self.game_dir
            .iter()
            .chain(&self.physical_pages_dir)
            .chain(&self.test_titles)
            .map(PathBuf::as_path)
            .chain([self.cache_dir.as_path(), self.data_dir.as_path()])
    }
}

/// The config file explicitly named by the environment, if any. An empty
/// `DARNER_CONFIG` means unset, like the other path variables.
fn explicit_config_path(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    env("DARNER_CONFIG")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn subdir(root: &Path, sub: &str) -> Result<PathBuf> {
    checked_dir(root.join(sub))
}

fn checked_dir(dir: PathBuf) -> Result<PathBuf> {
    ensure_outside_repo(&dir)?;
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

/// The folder for everything of ours (settings, logs, caches, saves,
/// downloads) when `DARNER_HOME` names one: for a full C: drive, e.g.
/// `setx DARNER_HOME D:\darner`. Else `%LOCALAPPDATA%\darner`.
pub fn home_override() -> Option<PathBuf> {
    home_override_from(|k| std::env::var_os(k))
}

fn home_override_from(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<PathBuf> {
    env("DARNER_HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Whether `dir` can be made (or is there) and written in.
fn writable(dir: &std::path::Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".darner-write-{}", std::process::id()));
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// With no `DARNER_HOME`: when `%LOCALAPPDATA%\darner` cannot be made or written in
/// (os error 5 on a PC where Explorer makes it: a process at low integrity, started from a
/// sandbox or some download managers, or a deny entry on the folder), `DARNER_HOME` is set
/// to `%USERPROFILE%\AppData\LocalLow\darner`, which such a process can write. Returns
/// the folder taken, to say. Call before any other thread starts (it sets the environment).
///
/// # Safety
/// No other thread may read or write the environment meanwhile.
pub unsafe fn home_fallback() -> Option<PathBuf> {
    if home_override().is_some() {
        return None;
    }
    let local = PathBuf::from(std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty())?).join("darner");
    if writable(&local) {
        return None;
    }
    let low = PathBuf::from(std::env::var_os("USERPROFILE").filter(|v| !v.is_empty())?)
        .join("AppData")
        .join("LocalLow")
        .join("darner");
    if !writable(&low) {
        return None;
    }
    // SAFETY: the caller's.
    unsafe { std::env::set_var("DARNER_HOME", &low) };
    Some(low)
}

/// `%LOCALAPPDATA%/darner/<name>` (elsewhere the XDG or home cache), or
/// `DARNER_HOME/<name>`.
fn default_dir(
    name: &str,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<PathBuf> {
    if let Some(home) = home_override_from(&env) {
        return Ok(home.join(name));
    }
    let non_empty = |k| env(k).filter(|v| !v.is_empty());
    let base = non_empty("LOCALAPPDATA")
        .or_else(|| non_empty("XDG_CACHE_HOME"))
        .map(PathBuf::from)
        .or_else(|| non_empty("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .context("cannot determine a user directory; set DARNER_CACHE_DIR and DARNER_DATA_DIR")?;
    Ok(base.join("darner").join(name))
}

/// The default of `DARNER_FILE_BACKED_PAGES` under Wine (Proton included): the
/// game's physical pool in sparse files in the cache folder, not in the page
/// file, when that folder is on a disk of this PC. On tmpfs the files would sit
/// in RAM all the same, on a network share every page would cross the network,
/// and on a FUSE mount (ntfs-3g on a dual-boot NTFS partition, sshfs) every
/// write-back goes through a process in user space: seconds-long stalls (#806).
mod wine {
    // Only Windows builds (which run under Wine) and the tests read the mount table.
    #![cfg_attr(not(any(windows, test)), allow(dead_code))]

    use std::path::Path;
    use std::sync::OnceLock;

    /// What the default came to and why, for the run's log (set once, under Wine only).
    pub(super) static CHOICE: OnceLock<String> = OnceLock::new();

    /// File systems whose files are not on a disk of this PC, or not one the
    /// kernel writes itself.
    const NOT_A_DISK: &[&str] = &[
        "tmpfs", "ramfs", "devtmpfs", "nfs", "nfs4", "cifs", "smb3", "smbfs", "9p", "virtiofs",
        "ceph", "glusterfs", "afs",
    ];

    /// FUSE in any form: `fuse`, `fuseblk` (ntfs-3g, exfat-fuse) and `fuse.<name>`.
    fn is_fuse(fs: &str) -> bool {
        fs == "fuse" || fs == "fuseblk" || fs.starts_with("fuse.")
    }

    pub(super) fn is_a_disk(fs: &str) -> bool {
        !NOT_A_DISK.contains(&fs) && !is_fuse(fs)
    }

    /// The file system type of the mount that holds `unix` (an absolute Linux
    /// path), from the text of `/proc/self/mountinfo`: the longest mount point
    /// that contains it.
    pub(super) fn fs_type_of(mountinfo: &str, unix: &str) -> Option<String> {
        let mut best: Option<(usize, &str)> = None;
        for line in mountinfo.lines() {
            let Some((left, right)) = line.split_once(" - ") else { continue };
            let (Some(point), Some(fs)) = (left.split(' ').nth(4), right.split(' ').next()) else {
                continue;
            };
            let point = unescape(point);
            let inside = point == "/"
                || unix == point
                || unix.strip_prefix(point.as_str()).is_some_and(|rest| rest.starts_with('/'));
            if inside && best.is_none_or(|(len, _)| point.len() > len) {
                best = Some((point.len(), fs));
            }
        }
        best.map(|(_, fs)| fs.to_owned())
    }

    /// Mount points write a space, tab, newline or backslash as an octal escape (`\040`).
    fn unescape(field: &str) -> String {
        let bytes = field.as_bytes();
        let mut out = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            let octal = bytes.get(i + 1..i + 4).filter(|d| d.iter().all(|b| (b'0'..=b'7').contains(b)));
            match (bytes[i], octal) {
                (b'\\', Some(d)) => {
                    out.push(d.iter().fold(0u8, |v, b| v.wrapping_mul(8).wrapping_add(b - b'0')));
                    i += 4;
                }
                (b, _) => {
                    out.push(b);
                    i += 1;
                }
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// Under Wine, whether `cache` is on a disk; notes the choice in [`CHOICE`].
    /// Off Wine, or when the folder's file system can't be told, false.
    #[cfg(windows)]
    pub(super) fn cache_on_a_disk(cache: &Path) -> bool {
        let Some(unix) = unix_path(cache) else { return false };
        // Wine maps the Linux root to Z:.
        let fs = std::fs::read_to_string(r"Z:\proc\self\mountinfo")
            .ok()
            .and_then(|text| fs_type_of(&text, &unix));
        let (on, why) = match fs.as_deref() {
            Some(fs) if is_a_disk(fs) => {
                (true, format!("in files in the cache folder ({fs}), on by default under Wine (DARNER_FILE_BACKED_PAGES=0: the page file)"))
            }
            Some(fs) => (false, format!("in the page file: the cache folder is on {fs}, not a disk (DARNER_FILE_BACKED_PAGES=1: files there anyway)")),
            None => (false, format!("in the page file: the cache folder's file system ({unix}) could not be told (DARNER_FILE_BACKED_PAGES=1: files)")),
        };
        let _ = CHOICE.set(why);
        on
    }

    #[cfg(not(windows))]
    pub(super) fn cache_on_a_disk(_: &Path) -> bool {
        false
    }

    /// The Linux path of `path` (or of its nearest folder that has one), from
    /// Wine's `kernel32!wine_get_unix_file_name`; none off Wine.
    #[cfg(windows)]
    fn unix_path(path: &Path) -> Option<String> {
        use core::ffi::c_void;
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GetModuleHandleW(name: *const u16) -> *mut c_void;
            fn GetProcAddress(module: *mut c_void, name: *const u8) -> *const c_void;
            fn GetProcessHeap() -> *mut c_void;
            fn HeapFree(heap: *mut c_void, flags: u32, memory: *mut c_void) -> i32;
        }
        type ToUnix = unsafe extern "system" fn(*const u16) -> *mut u8;
        let kernel32: Vec<u16> = "kernel32.dll\0".encode_utf16().collect();
        // SAFETY: both names end in NUL; kernel32 is loaded in every process.
        let found = unsafe {
            GetProcAddress(GetModuleHandleW(kernel32.as_ptr()), c"wine_get_unix_file_name".as_ptr().cast())
        };
        if found.is_null() {
            return None;
        }
        // SAFETY: Wine's export has this signature: a NUL-terminated wide path in,
        // a NUL-terminated string from the process heap (or null) out.
        let to_unix = unsafe { std::mem::transmute::<*const c_void, ToUnix>(found) };
        let path = std::path::absolute(path).ok()?;
        path.ancestors().find_map(|dir| {
            let wide: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
            // SAFETY: `wide` ends in NUL and outlives the call.
            let unix = unsafe { to_unix(wide.as_ptr()) };
            if unix.is_null() {
                return None;
            }
            // SAFETY: a NUL-terminated string Wine allocated on the process heap,
            // read once and then freed there.
            unsafe {
                let text = std::ffi::CStr::from_ptr(unix.cast()).to_string_lossy().into_owned();
                HeapFree(GetProcessHeap(), 0, unix.cast());
                Some(text)
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    fn isolated_paths(dir: &Path) -> impl Fn(&str) -> Option<OsString> {
        move |key| match key {
            "DARNER_CACHE_DIR" => Some(dir.join("cache").into_os_string()),
            "DARNER_DATA_DIR" => Some(dir.join("data").into_os_string()),
            _ => None,
        }
    }

    #[test]
    fn default_config_path_cannot_be_a_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("darner.toml");
        std::fs::create_dir(&path).unwrap();

        let error = Config::load_from(&path, |_| None).unwrap_err().to_string();
        assert!(error.contains("darner.toml"), "{error}");
        assert!(error.contains("not a regular file"), "{error}");
    }

    #[test]
    fn explicit_config_path_cannot_be_a_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("custom.toml");
        std::fs::create_dir(&path).unwrap();
        let env = |k: &str| (k == "DARNER_CONFIG").then(|| path.clone().into_os_string());

        let error = Config::load_from(&tmp.path().join("darner.toml"), env)
            .unwrap_err()
            .to_string();
        assert!(error.contains("custom.toml"), "{error}");
        assert!(error.contains("not a regular file"), "{error}");
    }

    #[test]
    fn missing_default_config_is_optional() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("darner.toml");
        let cfg = Config::load_from(&path, isolated_paths(tmp.path())).unwrap();
        assert!(cfg.source.is_none());
    }

    #[test]
    fn missing_explicit_config_does_not_fall_back_to_default() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("custom.toml");
        let default = tmp.path().join("darner.toml");
        std::fs::write(&default, "[paths]\n").unwrap();
        let env = |k: &str| (k == "DARNER_CONFIG").then(|| path.clone().into_os_string());

        let error = Config::load_from(&default, env).unwrap_err().to_string();
        assert!(
            error.contains("DARNER_CONFIG") && error.contains("custom.toml"),
            "{error}"
        );
        assert!(error.contains("does not exist"), "{error}");
    }

    #[cfg(unix)]
    #[test]
    fn default_config_can_link_to_a_regular_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("darner.toml");
        std::fs::write(
            tmp.path().join("shared.toml"),
            "[paths]\ngame_dir = 'my-game'\n",
        )
        .unwrap();
        std::os::unix::fs::symlink("shared.toml", &path).unwrap();

        let cfg = Config::load_from(&path, isolated_paths(tmp.path())).unwrap();
        assert_eq!(cfg.source, Some(path));
        assert_eq!(cfg.game_dir, Some(PathBuf::from("my-game")));
    }

    #[cfg(unix)]
    #[test]
    fn dangling_default_config_link_is_not_treated_as_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("darner.toml");
        std::os::unix::fs::symlink("missing.toml", &path).unwrap();

        let error = Config::load_from(&path, |_| None).unwrap_err().to_string();
        assert!(
            error.contains("resolving") && error.contains("darner.toml"),
            "{error}"
        );
    }

    #[test]
    fn an_empty_path_in_the_file_means_unset() {
        // The defaults are the user's directories. Answer for them through the
        // injected environment, so that this test holds whether `default_dir`
        // reads the process's environment (as it does today) or the injected
        // one (as #315 makes it): with the latter, an env that answers nothing
        // cannot resolve a user directory at all, and this test would fail for
        // a reason that has nothing to do with the empty path it is about.
        let user_dirs = |k: &str| match k {
            "LOCALAPPDATA" => Some(std::ffi::OsString::from("appdata")),
            "XDG_CACHE_HOME" => Some(std::ffi::OsString::from("xdg-cache")),
            "HOME" => Some(std::ffi::OsString::from("home")),
            _ => None,
        };
        let resolve = |text: &str| {
            let file: FileConfig = toml::from_str(text).unwrap();
            Config::resolve(file.paths, None, user_dirs).unwrap()
        };
        let default = resolve("");
        // `cache_dir = ''` used to be the empty path, and `Path::new("").join`
        // put every cache file in the process's working directory.
        let empty = resolve(
            "[paths]\ncache_dir = ''\ndata_dir = ''\ngame_dir = ''\n\
             physical_pages_dir = ''\ntest_titles = ['']",
        );
        assert_eq!(empty.cache_dir, default.cache_dir);
        assert_eq!(empty.data_dir, default.data_dir);
        assert_eq!(empty.game_dir, None);
        assert_eq!(empty.physical_pages_dir, None);
        assert!(empty.test_titles.is_empty());
        // A path that is not empty still wins over the default.
        let set = resolve("[paths]\ncache_dir = 'my-cache'\ndata_dir = 'my-data'");
        assert_eq!(set.cache_dir, Path::new("my-cache"));
        assert_eq!(set.data_dir, Path::new("my-data"));
    }

    #[test]
    fn page_files_are_opt_in_and_respect_the_override() {
        let resolve = |text: &str, switch: Option<&str>| {
            let file: FileConfig = toml::from_str(text).unwrap();
            Config::resolve(file.paths, None, |key| match key {
                "DARNER_FILE_BACKED_PAGES" => switch.map(OsString::from),
                "DARNER_HOME" => Some(OsString::from("home")),
                _ => None,
            })
            .unwrap()
            .physical_pages_dir
        };
        let cache = "[paths]\ncache_dir = 'cache'";
        let disk = "[paths]\nphysical_pages_dir = 'pool'";
        assert_eq!(resolve(cache, None), None);
        assert_eq!(resolve("[paths]\nphysical_pages_dir = ''", None), None);
        assert_eq!(
            resolve(cache, Some("1")),
            Some(Path::new("cache").join("physical-pages"))
        );
        assert_eq!(resolve(disk, None), Some("pool".into()));
        assert_eq!(resolve(disk, Some("0")), None);
        assert_eq!(resolve(disk, Some("1")), Some("pool".into()));
    }

    #[test]
    fn page_files_default_on_where_the_cache_is_on_a_disk_under_wine() {
        let resolve = |text: &str, switch: Option<&str>, disk: bool| {
            let file: FileConfig = toml::from_str(text).unwrap();
            Config::resolve_with(
                file.paths,
                None,
                |key| match key {
                    "DARNER_FILE_BACKED_PAGES" => switch.map(OsString::from),
                    "DARNER_HOME" => Some(OsString::from("home")),
                    _ => None,
                },
                |_| disk,
            )
            .unwrap()
            .physical_pages_dir
        };
        let cache = "[paths]\ncache_dir = 'cache'";
        let pool = "[paths]\nphysical_pages_dir = 'pool'";
        let pages = Some(Path::new("cache").join("physical-pages"));
        assert_eq!(resolve(cache, None, true), pages);
        assert_eq!(resolve(cache, None, false), None);
        // The switch and the file's folder still win.
        assert_eq!(resolve(cache, Some("0"), true), None);
        assert_eq!(resolve(cache, Some("1"), false), pages);
        assert_eq!(resolve(pool, None, true), Some("pool".into()));
        assert_eq!(resolve(pool, Some("0"), true), None);
    }

    #[test]
    fn the_mount_that_holds_a_path_is_the_longest_that_contains_it() {
        let mountinfo = "\
21 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw
25 21 0:22 / /dev/shm rw,nosuid shared:3 - tmpfs tmpfs rw
30 21 0:40 / /home/me/net\\040share rw shared:9 - cifs //nas/share rw
31 21 259:3 / /home/me/games rw shared:10 - btrfs /dev/nvme1n1p1 rw
";
        let fs = |path: &str| wine::fs_type_of(mountinfo, path);
        assert_eq!(fs("/home/me/darner/cache").as_deref(), Some("ext4"));
        assert_eq!(fs("/dev/shm/darner").as_deref(), Some("tmpfs"));
        assert_eq!(fs("/home/me/games/darner/cache").as_deref(), Some("btrfs"));
        // A longer name that only starts with a mount point is not inside it.
        assert_eq!(fs("/home/me/gamesx/cache").as_deref(), Some("ext4"));
        assert_eq!(fs("/home/me/net share/cache").as_deref(), Some("cifs"));
        assert_eq!(wine::fs_type_of("", "/x"), None);
        assert!(wine::is_a_disk("ext4") && wine::is_a_disk("btrfs") && wine::is_a_disk("xfs"));
        assert!(!wine::is_a_disk("tmpfs") && !wine::is_a_disk("cifs") && !wine::is_a_disk("nfs4"));
        // FUSE writes back through a process in user space (ntfs-3g on a dual-boot partition).
        assert!(!wine::is_a_disk("fuseblk") && !wine::is_a_disk("fuse") && !wine::is_a_disk("fuse.sshfs"));
        assert!(wine::is_a_disk("ntfs3"));
    }

    #[test]
    fn page_file_directory_inside_repo_is_refused() {
        let cfg = Config {
            physical_pages_dir: Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("pages")),
            ..Default::default()
        };
        assert!(cfg.prepare_page_files().is_err());
    }

    #[test]
    fn invalid_page_file_directory_fails_instead_of_falling_back() {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("not-a-directory");
        std::fs::write(&file, []).unwrap();
        let cfg = Config {
            physical_pages_dir: Some(file),
            ..Default::default()
        };
        assert!(cfg.prepare_page_files().is_err());
    }

    #[test]
    fn environment_overrides_file() {
        let file = FilePaths {
            game_dir: Some("from-file".into()),
            cache_dir: Some("cache-from-file".into()),
            ..Default::default()
        };
        let env = |k: &str| match k {
            "DARNER_GAME_DIR" => Some(OsString::from("from-env")),
            "DARNER_HOME" => Some(OsString::from("home")),
            _ => None,
        };
        let cfg = Config::resolve(file, None, env).unwrap();
        assert_eq!(cfg.game_dir.unwrap(), PathBuf::from("from-env"));
        assert_eq!(cfg.cache_dir, PathBuf::from("cache-from-file"));
    }

    #[test]
    fn empty_env_values_are_ignored() {
        let file = FilePaths {
            game_dir: Some("from-file".into()),
            ..Default::default()
        };
        let env = |k: &str| match k {
            "DARNER_GAME_DIR" => Some(OsString::new()),
            "DARNER_HOME" => Some(OsString::from("home")),
            _ => None,
        };
        let cfg = Config::resolve(file, None, env).unwrap();
        assert_eq!(cfg.game_dir.unwrap(), PathBuf::from("from-file"));
    }

    #[test]
    fn empty_test_titles_env_is_ignored() {
        let file = FilePaths {
            test_titles: vec!["from-file".into()],
            ..Default::default()
        };
        let env = |k: &str| match k {
            "DARNER_TEST_TITLES" => Some(OsString::new()),
            "DARNER_HOME" => Some(OsString::from("home")),
            _ => None,
        };
        let cfg = Config::resolve(file, None, env).unwrap();
        assert_eq!(cfg.test_titles, vec![PathBuf::from("from-file")]);
    }

    #[test]
    fn test_titles_env_splits_paths() {
        let value = std::env::join_paths(["first", "second"]).unwrap();
        let file = FilePaths::default();
        let env = |k: &str| match k {
            "DARNER_TEST_TITLES" => Some(value.clone()),
            "DARNER_HOME" => Some(OsString::from("home")),
            _ => None,
        };
        let cfg = Config::resolve(file, None, env).unwrap();
        assert_eq!(
            cfg.test_titles,
            vec![PathBuf::from("first"), PathBuf::from("second")]
        );
    }

    #[test]
    fn darner_home_sets_default_cache_and_data_below_file_and_dir_overrides() {
        let base_only = Config::resolve(FilePaths::default(), None, |k| match k {
            "LOCALAPPDATA" => Some(OsString::from("appdata")),
            _ => None,
        })
        .unwrap();
        assert_eq!(base_only.cache_dir, Path::new("appdata/darner/cache"));
        assert_eq!(base_only.data_dir, Path::new("appdata/darner/data"));

        let with_home = Config::resolve(FilePaths::default(), None, |k| match k {
            "DARNER_HOME" => Some(OsString::from("d-home")),
            "LOCALAPPDATA" => Some(OsString::from("appdata")),
            _ => None,
        })
        .unwrap();
        assert_eq!(with_home.cache_dir, Path::new("d-home/cache"));
        assert_eq!(with_home.data_dir, Path::new("d-home/data"));

        let file_wins = Config::resolve(
            FilePaths {
                cache_dir: Some("toml-cache".into()),
                data_dir: Some("toml-data".into()),
                ..Default::default()
            },
            None,
            |k| (k == "DARNER_HOME").then(|| OsString::from("d-home")),
        )
        .unwrap();
        assert_eq!(file_wins.cache_dir, Path::new("toml-cache"));
        assert_eq!(file_wins.data_dir, Path::new("toml-data"));

        let env_wins = Config::resolve(
            FilePaths {
                cache_dir: Some("toml-cache".into()),
                data_dir: Some("toml-data".into()),
                ..Default::default()
            },
            None,
            |k| match k {
                "DARNER_HOME" => Some(OsString::from("d-home")),
                "DARNER_CACHE_DIR" => Some(OsString::from("env-cache")),
                "DARNER_DATA_DIR" => Some(OsString::from("env-data")),
                _ => None,
            },
        )
        .unwrap();
        assert_eq!(env_wins.cache_dir, Path::new("env-cache"));
        assert_eq!(env_wins.data_dir, Path::new("env-data"));
    }

    #[test]
    fn empty_home_and_system_base_vars_fall_through() {
        let cfg = Config::resolve(FilePaths::default(), None, |k| match k {
            "DARNER_HOME" | "LOCALAPPDATA" | "XDG_CACHE_HOME" => Some(OsString::new()),
            "HOME" => Some(OsString::from("/tmp/user")),
            _ => None,
        })
        .unwrap();
        assert_eq!(cfg.cache_dir, Path::new("/tmp/user/.cache/darner/cache"));
        assert_eq!(cfg.data_dir, Path::new("/tmp/user/.cache/darner/data"));

        let err = Config::resolve(FilePaths::default(), None, |_| Some(OsString::new()))
            .unwrap_err()
            .to_string();
        assert!(err.contains("DARNER_CACHE_DIR"), "{err}");
    }

    #[test]
    fn configured_paths_include_page_files_when_set() {
        let cfg = Config {
            game_dir: Some("game".into()),
            physical_pages_dir: Some("pages".into()),
            cache_dir: "cache".into(),
            data_dir: "data".into(),
            test_titles: vec!["t1".into()],
            source: None,
        };
        let all: Vec<&Path> = cfg.configured_paths().collect();
        assert_eq!(
            all,
            vec![
                Path::new("game"),
                Path::new("pages"),
                Path::new("t1"),
                Path::new("cache"),
                Path::new("data"),
            ]
        );
    }

    #[test]
    fn empty_config_env_is_ignored() {
        let empty = |k: &str| (k == "DARNER_CONFIG").then(OsString::new);
        assert_eq!(explicit_config_path(empty), None);
        let set = |k: &str| (k == "DARNER_CONFIG").then(|| OsString::from("custom.toml"));
        assert_eq!(
            explicit_config_path(set),
            Some(PathBuf::from("custom.toml"))
        );
    }

    #[test]
    fn example_config_parses() {
        let text = include_str!("../../../darner.example.toml");
        let parsed: FileConfig = toml::from_str(text).unwrap();
        assert!(parsed.paths.game_dir.is_some());
    }

    #[test]
    fn cache_inside_repo_is_refused() {
        let inside = Path::new(env!("CARGO_MANIFEST_DIR")).join("cache");
        let cfg = Config {
            cache_dir: inside,
            ..Default::default()
        };
        assert!(cfg.cache_subdir("x").is_err());
    }

    #[test]
    fn data_inside_repo_is_refused() {
        let inside = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
        let cfg = Config {
            data_dir: inside,
            ..Default::default()
        };
        assert!(cfg.data_subdir("x").is_err());
    }

    fn resolve_dirs(cache: &Path, data: &Path) -> Result<Config> {
        let file = FilePaths {
            cache_dir: Some(cache.to_path_buf()),
            data_dir: Some(data.to_path_buf()),
            ..Default::default()
        };
        Config::resolve(file, None, |_| None)
    }

    #[test]
    fn data_dir_equal_to_cache_dir_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(resolve_dirs(tmp.path(), tmp.path()).is_err());
    }

    #[test]
    fn data_dir_inside_cache_dir_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("cache");
        assert!(resolve_dirs(&cache, &cache.join("data")).is_err());
        assert!(resolve_dirs(&cache, &cache.join("a/../data")).is_err());
    }

    #[test]
    fn sibling_with_similar_prefix_and_cache_inside_data_are_allowed() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("cache");
        assert!(resolve_dirs(&cache, &tmp.path().join("cache-old")).is_ok());
        let data = tmp.path().join("data");
        assert!(resolve_dirs(&data.join("cache"), &data).is_ok());
    }
}

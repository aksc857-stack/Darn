//! Compiled host pipelines kept on disk, one file each (`DARNER_PIPELINE_BLOBS=1`, off by default).
//!
//! Each host pipeline is kept in a file of its own, named by `super::name`: the hash of what its
//! host description holds (kind, root signature, the translated shaders' code, the graphics state,
//! the static samplers' places), as the port source's `pipeline/blobs.rs` names its blobs. The name
//! does not hold the translator. A translator change starts the host pipeline library empty
//! (`super::made_by_another_build`) but leaves the files: a pipeline whose translation did not
//! change comes from its file and is not compiled again.
//!
//! - The library comes first: `super::pipeline` loads from it as before, and only a pipeline it does
//!   not hold comes from its file, or is made where there is none. Either way the pipeline is stored
//!   in the library, which is saved as before (what `darner play` looks for before it preloads), so
//!   the start after a translator change refills it from the files and the next start loads from it
//!   again. A pipeline loaded from the library that has no file yet gets one ([`keep_for`]).
//! - A file holds its pipeline stored alone in a host pipeline library and serialised, read back
//!   through `super::pipeline`'s `load` call. The port source hands its blob (`GetCachedBlob`) in
//!   the description's `CachedPSO` instead, which is set where the descriptions are built
//!   (`pipeline/host.rs`). A host library points into the bytes it was made from for as long as it
//!   lives (`CreatePipelineLibrary`), so every library made from a file is kept for the run with
//!   the file mapped beside it ([`keep_loaded`]): mapped, its pages are the file's, as the library's
//!   own file is (`super::Mapped`), not the process's memory. Only a run that read files keeps any.
//! - An entry's name is split into its first two hex digits and the rest, under a folder for the
//!   adapter, the driver and the PIX mode ([`folder_name`]). Each file has a header of ours (a tag,
//!   the length and a hash of what follows), so a short or damaged file is taken as absent.
//! - Files are written once, by one writer thread below normal priority fed by a channel, to a
//!   temporary name and renamed when whole. The locks shared with creation are the map of entries
//!   still queued and the set of names found on disk, never held over a disk call. Past about
//!   [`QUEUE_MAX`] queued, a new entry waits for a later start, as does an entry the queue held when
//!   the process was killed: a pipeline that run saved in the library gets its file when it is
//!   loaded from there ([`keep_for`]), and one it did not save is compiled again and gets it then.
//! - At a warm-up, only the first pipeline a build asks for may be passed over ([`may_pass_over`]).
//! - A file the host refuses (another driver, another description, a damaged library) is passed by:
//!   the pipeline is made, counted, and its file replaced.
//! - Native Windows only; under Wine nothing is kept here (the port source's vkd3d-proton path is not
//!   ported) and the library goes on as before.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, DXGI_ADAPTER_DESC1, DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_CREATE_FACTORY_FLAGS, IDXGIAdapter1, IDXGIDevice,
    IDXGIFactory4,
};
use windows::core::Interface;

/// `DARNER_PIPELINE_BLOBS=1`: compiled pipelines are kept in files of their own (A5b; off by default).
pub(crate) fn on() -> bool {
    crate::asked_for!("DARNER_PIPELINE_BLOBS")
}

type Pending = Mutex<HashMap<String, Arc<[u8]>>>;

/// The files of one adapter, driver and PIX mode, and the entries the writer has not written yet.
pub(crate) struct Store {
    entries: PathBuf,
    pending: Arc<Pending>,
    /// Names found on disk this run: a pipeline loaded from the library asks the disk once.
    known: Mutex<HashSet<String>>,
}

impl Store {
    fn new(entries: PathBuf) -> Self {
        Self { entries, pending: Arc::default(), known: Mutex::default() }
    }

    /// Whether the entry named `name` is queued or on disk.
    fn on_disk(&self, name: &str) -> bool {
        if self.known.lock().unwrap_or_else(|e| e.into_inner()).contains(name)
            || self.pending.lock().unwrap_or_else(|e| e.into_inner()).contains_key(name)
        {
            return true;
        }
        let there = std::fs::metadata(path_of(&self.entries, name)).is_ok_and(|m| m.is_file() && m.len() > HEADER as u64);
        if there {
            self.known.lock().unwrap_or_else(|e| e.into_inner()).insert(name.to_owned());
        }
        there
    }
}

/// The store, when the switch is on, the pipeline cache's folder is set and the host's adapter and
/// driver are known; `None` otherwise (and under Wine).
pub(crate) fn store() -> Option<&'static Store> {
    static STORE: OnceLock<Option<Store>> = OnceLock::new();
    if !on() {
        return None;
    }
    STORE
        .get_or_init(|| {
            if crate::host::on_wine() {
                tracing::info!("pipeline files: not under Wine (DARNER_PIPELINE_BLOBS), the library goes on as before");
                return None;
            }
            let Some(root) = super::folder() else {
                tracing::info!("pipeline files: the pipeline cache's folder is not set, none are kept (DARNER_PIPELINE_BLOBS)");
                return None;
            };
            let Some(folder) = crate::host::host().and_then(|host| folder_name(&host.device)) else {
                tracing::warn!("pipeline files: the adapter or its driver is unknown, none are kept");
                return None;
            };
            let entries = root.join(folder);
            tracing::info!(folder = %entries.display(), "pipeline files: kept one per pipeline (DARNER_PIPELINE_BLOBS)");
            Some(Store::new(entries))
        })
        .as_ref()
}

/// The folder of `device`'s entries: its adapter (as `super::adapter_dir` names it), its driver's
/// user-mode version and the PIX mode, so that a driver update starts a folder of its own and never
/// finds the old driver's files.
fn folder_name(device: &ID3D12Device) -> Option<String> {
    // SAFETY: the queries use the live D3D12 device and DXGI adapters.
    let (desc, driver) = unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).ok()?;
        let luid = device.GetAdapterLuid();
        let adapter: IDXGIAdapter1 = factory.EnumAdapterByLuid(luid).ok()?;
        let desc: DXGI_ADAPTER_DESC1 = adapter.GetDesc1().ok()?;
        (desc, adapter.CheckInterfaceSupport(&IDXGIDevice::IID).ok()?)
    };
    let kind = if desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 { "software" } else { "hardware" };
    let mode = if crate::pix::capturing() { "pix" } else { "plain" };
    Some(format!(
        "files-{kind}-{:04x}-{:04x}-{:08x}-{:02x}-{:016x}-{mode}",
        desc.VendorId, desc.DeviceId, desc.SubSysId, desc.Revision, driver as u64
    ))
}

/// The entry's file for the pipeline named `name` (`super::name`, 32 hex digits).
fn path_of(dir: &Path, name: &str) -> PathBuf {
    let split = name.len().min(2);
    dir.join(&name[..split]).join(&name[split..])
}

/// An entry's header: [`TAG`], the length of what follows (u64, little-endian) and the first 16
/// bytes of its blake3 hash.
const TAG: &[u8; 8] = b"DRNPLIB1";
const HEADER: usize = 8 + 8 + 16;

fn header(bytes: &[u8]) -> [u8; HEADER] {
    let mut header = [0u8; HEADER];
    header[..8].copy_from_slice(TAG);
    header[8..16].copy_from_slice(&(bytes.len() as u64).to_le_bytes());
    header[16..].copy_from_slice(&blake3::hash(bytes).as_bytes()[..16]);
    header
}

thread_local! {
    /// While this thread makes a pipeline only for its file ([`unless_on_disk`]): whether the next
    /// pipeline asked for may still be passed over, and whether one was.
    static WARMING: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) };
}

/// `make`'s result and whether it was passed over: with `warming`, the first pipeline asked for on
/// this thread meanwhile is not made if the library lacks it and its entry is on disk or queued
/// ([`Store::on_disk`]); `make` then sees the creation fail, quietly ([`passed_over`]). For a
/// pipeline `super::super::make` makes ahead only to let it go.
pub(crate) fn unless_on_disk<T>(warming: bool, make: impl FnOnce() -> T) -> (T, bool) {
    /// Ends the mark however `make` ends (a panic is caught further up, on this thread).
    struct Ends;
    impl Drop for Ends {
        fn drop(&mut self) {
            WARMING.set((false, false));
        }
    }
    WARMING.set((warming, false));
    let _ends = Ends;
    let made = make();
    (made, WARMING.get().1)
}

/// For each pipeline `super::pipeline` is asked for: whether [`pipeline_in`] may pass it over. Only
/// the first one asked for while warming may be: a retry of the same build, as `pipeline/host.rs`
/// makes without the rectangle geometry stage, is made.
pub(super) fn may_pass_over() -> bool {
    let (may, passed) = WARMING.get();
    WARMING.set((false, passed));
    may
}

/// Whether [`pipeline_in`] passed over the creation it was last asked for on this thread
/// ([`unless_on_disk`]): not a failure, and not to be tried another way.
pub(crate) fn passed_over() -> bool {
    WARMING.get().1
}

/// An entry's bytes: still in the writer's queue, or its file mapped.
pub(super) enum Entry {
    Queued(Arc<[u8]>),
    Mapped(super::Mapped),
}

impl Entry {
    /// What the entry holds (the header left out).
    pub(super) fn bytes(&self) -> &[u8] {
        match self {
            Entry::Queued(bytes) => bytes,
            Entry::Mapped(file) => &file.bytes()[HEADER..],
        }
    }
}

/// What [`read`] found for a pipeline.
enum Found {
    Entry(Entry),
    /// No file.
    Absent,
    /// A file that is short, of another tag or whose hash does not match, or cannot be mapped.
    Damaged,
}

/// The entry named `name`: still in the writer's queue, or on disk (mapped, its file held open
/// with it, so that a file renamed over it later leaves the view its own bytes).
fn read(store: &Store, name: &str) -> Found {
    if let Some(bytes) = store.pending.lock().unwrap_or_else(|e| e.into_inner()).get(name) {
        return Found::Entry(Entry::Queued(bytes.clone()));
    }
    let began = Instant::now();
    let path = path_of(&store.entries, name);
    let found = match super::Mapped::open_holding(&path, true) {
        Some(file) if whole(file.bytes()) => Found::Entry(Entry::Mapped(file)),
        Some(_) => Found::Damaged,
        None if path.exists() => Found::Damaged,
        None => Found::Absent,
    };
    COUNTS.read.add(began.elapsed());
    found
}

/// Whether a file's bytes are a whole entry: our tag, the length it says and the hash of the rest.
fn whole(bytes: &[u8]) -> bool {
    bytes.len() > HEADER
        && &bytes[..8] == TAG
        && u64::from_le_bytes(bytes[8..16].try_into().unwrap_or_default()) == (bytes.len() - HEADER) as u64
        && bytes[16..HEADER] == blake3::hash(&bytes[HEADER..]).as_bytes()[..16]
}

/// A time measured many times: how many, the total and the longest, in microseconds.
struct Timed([AtomicU64; 3]);

impl Timed {
    const fn new() -> Timed {
        Timed([const { AtomicU64::new(0) }; 3])
    }

    fn add(&self, took: Duration) {
        let us = took.as_micros() as u64;
        self.0[0].fetch_add(1, Relaxed);
        self.0[1].fetch_add(us, Relaxed);
        self.0[2].fetch_max(us, Relaxed);
    }

    fn n(&self) -> u64 {
        self.0[0].load(Relaxed)
    }

    /// "<n> in <total> ms, longest <longest> ms".
    fn text(&self) -> String {
        let ms = |i: usize| self.0[i].load(Relaxed) as f64 / 1e3;
        format!("{} in {:.1} ms, longest {:.1} ms", self.n(), ms(1), ms(2))
    }
}

struct Counts {
    /// Pipelines with no file, a damaged file, and their files written (with their bytes,
    /// header included), writes that failed, and pipelines the host gave nothing to keep for.
    absent: AtomicU64,
    damaged: AtomicU64,
    written: AtomicU64,
    written_bytes: AtomicU64,
    write_failed: AtomicU64,
    keep_failed: AtomicU64,
    /// Entries made for pipelines loaded from the library that had no file ([`keep_for`]); those,
    /// and those of pipelines just made, left to a later start because the queue was full
    /// ([`waits`]).
    for_library: AtomicU64,
    for_library_later: AtomicU64,
    made_later: AtomicU64,
    /// Entries in the writer's queue now, the most at once, and the bytes queued now.
    queue: AtomicU64,
    queue_peak: AtomicU64,
    queue_bytes: AtomicU64,
    write: Timed,
    serialise: Timed,
    read: Timed,
    /// Creation from a file (the host took it), and without one.
    from_file: Timed,
    without: Timed,
}

static COUNTS: Counts = Counts {
    absent: AtomicU64::new(0),
    damaged: AtomicU64::new(0),
    written: AtomicU64::new(0),
    written_bytes: AtomicU64::new(0),
    write_failed: AtomicU64::new(0),
    keep_failed: AtomicU64::new(0),
    for_library: AtomicU64::new(0),
    for_library_later: AtomicU64::new(0),
    made_later: AtomicU64::new(0),
    queue: AtomicU64::new(0),
    queue_peak: AtomicU64::new(0),
    queue_bytes: AtomicU64::new(0),
    write: Timed::new(),
    serialise: Timed::new(),
    read: Timed::new(),
    from_file: Timed::new(),
    without: Timed::new(),
};

/// Files the host refused at creation, by result code.
static REFUSED: Mutex<BTreeMap<i32, u64>> = Mutex::new(BTreeMap::new());

/// Pipelines made from their file, made without one, and not made because their file was there
/// ([`unless_on_disk`]), since the start.
pub(crate) static LOADED: AtomicU64 = AtomicU64::new(0);
pub(crate) static MADE: AtomicU64 = AtomicU64::new(0);
pub(crate) static PASSED_OVER: AtomicU64 = AtomicU64::new(0);

/// The pipeline named `name`, which the library does not hold: by `create` from its file's entry if
/// there is one, else (or if the host refuses it) by `create(None)`, what `entry` makes of it then
/// queued for the writer. `may_pass` ([`may_pass_over`]): passed over if its entry is on disk.
pub(super) fn pipeline_in<T>(
    store: &Store,
    name: &str,
    may_pass: bool,
    create: impl Fn(Option<Entry>) -> windows::core::Result<T>,
    entry: impl FnOnce(&T) -> windows::core::Result<Vec<u8>>,
) -> windows::core::Result<T> {
    if may_pass && store.on_disk(name) {
        WARMING.set((false, true));
        PASSED_OVER.fetch_add(1, Relaxed);
        return Err(windows::core::Error::from(windows::Win32::Foundation::E_ABORT));
    }
    let replace = match read(store, name) {
        Found::Entry(found) => {
            let began = Instant::now();
            match create(Some(found)) {
                Ok(made) => {
                    COUNTS.from_file.add(began.elapsed());
                    LOADED.fetch_add(1, Relaxed);
                    return Ok(made);
                }
                Err(e) => {
                    let first = {
                        let mut refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
                        let first = refused.is_empty();
                        *refused.entry(e.code().0).or_default() += 1;
                        first
                    };
                    if first {
                        tracing::info!(
                            error = %e,
                            "pipeline files: the host refused one (another driver or description, or damage); \
                             it is made without and its file replaced, the end's line counts them by code"
                        );
                    }
                    true
                }
            }
        }
        Found::Absent => {
            COUNTS.absent.fetch_add(1, Relaxed);
            false
        }
        Found::Damaged => {
            COUNTS.damaged.fetch_add(1, Relaxed);
            true
        }
    };
    let began = Instant::now();
    let made = create(None)?;
    COUNTS.without.add(began.elapsed());
    MADE.fetch_add(1, Relaxed);
    if waits(COUNTS.queue_bytes.load(Relaxed), replace) {
        COUNTS.made_later.fetch_add(1, Relaxed);
    } else {
        queue(store, name, || entry(&made), replace);
    }
    Ok(made)
}

/// About the most bytes the writer's queue holds (several threads may pass the check together):
/// the queue is the process's memory, and a first start with the switch on makes or loads
/// thousands of pipelines faster than one writer writes their files.
const QUEUE_MAX: u64 = 256 << 20;

/// Whether a new entry waits for a later start, with `queued` bytes in the queue: past
/// [`QUEUE_MAX`], unless it replaces a refused or damaged file. Its pipeline is in the library
/// then, and [`keep_for`] makes its file when it is loaded from there.
fn waits(queued: u64, replace: bool) -> bool {
    !replace && queued >= QUEUE_MAX
}

/// For a pipeline loaded from the library: its entry, made by `entry` on this thread, queued for
/// the writer unless one is on disk or queued already ([`waits`]), so that it outlives the next
/// translator change as well.
pub(super) fn keep_for(store: &Store, name: &str, entry: impl FnOnce() -> windows::core::Result<Vec<u8>>) {
    if store.on_disk(name) {
        return;
    }
    if waits(COUNTS.queue_bytes.load(Relaxed), false) {
        COUNTS.for_library_later.fetch_add(1, Relaxed);
        return;
    }
    COUNTS.for_library.fetch_add(1, Relaxed);
    queue(store, name, entry, false);
}

/// What `entry` makes, queued for the writer (`replace`: over a refused or damaged file); counted as
/// nothing to keep when it fails or is empty.
fn queue(store: &Store, name: &str, entry: impl FnOnce() -> windows::core::Result<Vec<u8>>, replace: bool) {
    let asked = Instant::now();
    let bytes = entry();
    COUNTS.serialise.add(asked.elapsed());
    match bytes {
        Ok(bytes) if !bytes.is_empty() => keep(store, name, Arc::from(bytes), replace),
        Ok(_) => {
            COUNTS.keep_failed.fetch_add(1, Relaxed);
        }
        Err(e) => {
            if COUNTS.keep_failed.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(error = %e, "pipeline files: nothing to keep for a pipeline, the next run compiles it again");
            }
        }
    }
}

/// A library made from an entry, and the entry it points into.
struct Kept {
    _library: ID3D12PipelineLibrary1,
    _entry: Entry,
}

// SAFETY: D3D12 objects are free-threaded, and a mapped view may be held by any thread; both are
// only held here, never used.
unsafe impl Send for Kept {}

/// The libraries made from entries, and the entries: a library points into its bytes while it
/// lives, and nothing says a pipeline loaded from it outlives it, so both are kept for the run.
static KEPT: Mutex<Vec<Kept>> = Mutex::new(Vec::new());
static KEPT_BYTES: AtomicU64 = AtomicU64::new(0);

/// Keeps `library`, made from `entry`, and the entry, for the run.
pub(super) fn keep_loaded(library: ID3D12PipelineLibrary1, entry: Entry) {
    KEPT_BYTES.fetch_add(entry.bytes().len() as u64, Relaxed);
    KEPT.lock().unwrap_or_else(|e| e.into_inner()).push(Kept { _library: library, _entry: entry });
}

/// What the writer is given: an entry, written unless one is there already, or over it
/// (`replace`: the one there was refused or damaged).
struct Job {
    dir: PathBuf,
    pending: Arc<Pending>,
    name: String,
    bytes: Arc<[u8]>,
    replace: bool,
}

/// Makes the entry seen by this process at once and queues it for the writer.
fn keep(store: &Store, name: &str, bytes: Arc<[u8]>, replace: bool) {
    let mut pending = store.pending.lock().unwrap_or_else(|e| e.into_inner());
    pending.insert(name.to_owned(), bytes.clone());
    COUNTS.queue_peak.fetch_max(COUNTS.queue.fetch_add(1, Relaxed) + 1, Relaxed);
    COUNTS.queue_bytes.fetch_add(bytes.len() as u64, Relaxed);
    let len = bytes.len() as u64;
    let job = Job { dir: store.entries.clone(), pending: store.pending.clone(), name: name.to_owned(), bytes, replace };
    if !send(job) {
        pending.remove(name);
        COUNTS.queue.fetch_sub(1, Relaxed);
        COUNTS.queue_bytes.fetch_sub(len, Relaxed);
    }
}

/// Removes a written entry from the queue map, unless a later one replaced it.
fn forget(pending: &Pending, name: &str, bytes: &Arc<[u8]>) {
    let mut pending = pending.lock().unwrap_or_else(|e| e.into_inner());
    if pending.get(name).is_some_and(|entry| Arc::ptr_eq(entry, bytes)) {
        pending.remove(name);
    }
    COUNTS.queue.fetch_sub(1, Relaxed);
    COUNTS.queue_bytes.fetch_sub(bytes.len() as u64, Relaxed);
}

/// Sends `job` to the writer, started on first use; whether it went.
fn send(job: Job) -> bool {
    static WRITER: OnceLock<Option<Mutex<Sender<Job>>>> = OnceLock::new();
    let writer = WRITER.get_or_init(|| {
        let (sender, jobs) = channel::<Job>();
        let spawned = std::thread::Builder::new().name("darner-pipeline-files".into()).spawn(move || {
            // Below the title's threads and the ones of ours it waits for.
            // SAFETY: a plain call on our own thread.
            unsafe {
                use windows::Win32::System::Threading::*;
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
            }
            for job in jobs {
                write(&job.dir, &job.name, &job.bytes, job.replace);
                forget(&job.pending, &job.name, &job.bytes);
            }
        });
        match spawned {
            Ok(_) => Some(Mutex::new(sender)),
            Err(e) => {
                tracing::warn!(error = %e, "pipeline files: no thread to write them, none are kept");
                None
            }
        }
    });
    writer.as_ref().is_some_and(|sender| sender.lock().unwrap_or_else(|e| e.into_inner()).send(job).is_ok())
}

/// Writes the entry named `name` (the writer's thread): to a temporary name beside it, renamed over
/// it when whole.
fn write(dir: &Path, name: &str, bytes: &[u8], replace: bool) {
    let path = path_of(dir, name);
    if !replace && path.is_file() {
        return;
    }
    let began = Instant::now();
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| {
            use std::io::Write;
            let mut file = std::fs::File::create(&tmp)?;
            file.write_all(&header(bytes))?;
            file.write_all(bytes)
        })
        .and_then(|()| std::fs::rename(&tmp, &path));
    COUNTS.write.add(began.elapsed());
    match written {
        Ok(()) => {
            COUNTS.written.fetch_add(1, Relaxed);
            COUNTS.written_bytes.fetch_add((HEADER + bytes.len()) as u64, Relaxed);
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            if COUNTS.write_failed.fetch_add(1, Relaxed) == 0 {
                tracing::warn!(error = %e, path = %path.display(), "pipeline files: an entry was not written");
            }
        }
    }
}

/// Waits up to `most` for the writer's queue to be written, then says the counts (`at`: what is
/// ending). Whether the queue is empty.
pub(crate) fn end(at: &str, most: Duration) -> bool {
    let began = Instant::now();
    while COUNTS.queue.load(Relaxed) > 0 && began.elapsed() < most {
        std::thread::sleep(Duration::from_millis(10));
    }
    say(at);
    COUNTS.queue.load(Relaxed) == 0
}

/// The counts' line.
fn say(at: &str) {
    let refused = {
        let refused = REFUSED.lock().unwrap_or_else(|e| e.into_inner());
        let n: u64 = refused.values().sum();
        let codes: Vec<String> = refused.iter().map(|(code, n)| format!("{n} with {:#x}", *code as u32)).collect();
        if codes.is_empty() { "0".to_owned() } else { format!("{n} ({})", codes.join(", ")) }
    };
    let kept = KEPT.lock().unwrap_or_else(|e| e.into_inner()).len();
    tracing::info!(
        at,
        from_file = LOADED.load(Relaxed),
        made = MADE.load(Relaxed),
        passed_over = PASSED_OVER.load(Relaxed),
        for_library = COUNTS.for_library.load(Relaxed),
        for_library_later = COUNTS.for_library_later.load(Relaxed),
        made_later = COUNTS.made_later.load(Relaxed),
        no_file = COUNTS.absent.load(Relaxed),
        damaged = COUNTS.damaged.load(Relaxed),
        refused = %refused,
        written = COUNTS.written.load(Relaxed),
        written_mb = format_args!("{:.1}", COUNTS.written_bytes.load(Relaxed) as f64 / 1e6),
        write_failed = COUNTS.write_failed.load(Relaxed),
        nothing_to_keep = COUNTS.keep_failed.load(Relaxed),
        queue_now = COUNTS.queue.load(Relaxed),
        queue_peak = COUNTS.queue_peak.load(Relaxed),
        queue_mb = format_args!("{:.1}", COUNTS.queue_bytes.load(Relaxed) as f64 / 1e6),
        kept_libraries = kept,
        kept_mapped_mb = format_args!("{:.1}", KEPT_BYTES.load(Relaxed) as f64 / 1e6),
        writes = %COUNTS.write.text(),
        serialise = %COUNTS.serialise.text(),
        reads = %COUNTS.read.text(),
        create_from_file = %COUNTS.from_file.text(),
        create_without = %COUNTS.without.text(),
        "pipeline files since the start (pipelines the library did not hold): made from their file, made \
         without one, passed over at warm-up (file on disk); files made for pipelines loaded from the library, \
         and those of both kinds left to a later start (queue full); files absent, damaged or refused, files written and \
         their MB, the queue, the libraries kept for pipelines made from files and the MB of their mapped \
         files, and the times"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    /// A folder under the system's temporary folder, removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            let dir = std::env::temp_dir().join(format!("darner-pipeline-files-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn written(store: &Store, name: &str) -> bool {
        let began = Instant::now();
        while store.pending.lock().unwrap().contains_key(name) && began.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(5));
        }
        path_of(&store.entries, name).is_file()
    }

    #[test]
    fn an_entry_is_split_by_its_first_two_digits() {
        let path = path_of(Path::new("root"), "0123456789abcdef0123456789abcdef");
        assert_eq!(path, Path::new("root").join("01").join("23456789abcdef0123456789abcdef"));
    }

    #[test]
    fn only_a_whole_entry_reads_as_one() {
        let bytes = b"a serialised library".to_vec();
        let mut file = header(&bytes).to_vec();
        file.extend_from_slice(&bytes);
        assert!(whole(&file));
        assert!(!whole(&file[..file.len() - 1]), "short");
        let mut other = file.clone();
        other[0] ^= 1;
        assert!(!whole(&other), "another tag");
        let mut damaged = file.clone();
        *damaged.last_mut().unwrap() ^= 1;
        assert!(!whole(&damaged), "the hash does not match");
        assert!(!whole(&file[..HEADER]), "nothing after the header");
    }

    #[test]
    fn a_pipeline_is_made_once_then_comes_from_its_file() {
        let dir = TempDir::new("once");
        let store = Store::new(dir.0.clone());
        let name = "00112233445566778899aabbccddeeff";
        let made = AtomicUsize::new(0);
        let create = |entry: Option<Entry>| -> windows::core::Result<u32> {
            match entry {
                Some(entry) => Ok(u32::from_le_bytes(entry.bytes()[..4].try_into().unwrap())),
                None => {
                    made.fetch_add(1, Relaxed);
                    Ok(7)
                }
            }
        };
        let keep = |value: &u32| Ok(value.to_le_bytes().to_vec());
        assert_eq!(pipeline_in(&store, name, false, create, keep).unwrap(), 7);
        assert!(written(&store, name), "the file is written");
        // A second store sees only the disk, as the next run does.
        let next = Store::new(dir.0.clone());
        assert_eq!(pipeline_in(&next, name, false, create, keep).unwrap(), 7);
        assert_eq!(made.load(Relaxed), 1, "made once");
    }

    #[test]
    fn a_refused_file_is_made_again_and_replaced() {
        let dir = TempDir::new("refused");
        let store = Store::new(dir.0.clone());
        let name = "ffeeddccbbaa99887766554433221100";
        let old = |entry: Option<Entry>| -> windows::core::Result<u32> {
            entry.map_or(Ok(1), |_| Err(windows::Win32::Foundation::E_INVALIDARG.into()))
        };
        assert_eq!(pipeline_in(&store, name, false, old, |v| Ok(v.to_le_bytes().to_vec())).unwrap(), 1);
        assert!(written(&store, name));
        let next = Store::new(dir.0.clone());
        // The host refuses what is there: made again, and the new entry replaces the file.
        let refusing = |entry: Option<Entry>| -> windows::core::Result<u32> {
            entry.map_or(Ok(2), |_| Err(windows::Win32::Foundation::E_INVALIDARG.into()))
        };
        assert_eq!(pipeline_in(&next, name, false, refusing, |v| Ok(v.to_le_bytes().to_vec())).unwrap(), 2);
        assert!(written(&next, name));
        let file = std::fs::read(path_of(&dir.0, name)).unwrap();
        assert!(whole(&file));
        assert_eq!(&file[HEADER..], &2u32.to_le_bytes(), "the refused entry was replaced");
    }

    #[test]
    fn a_damaged_file_is_made_again_and_replaced() {
        let dir = TempDir::new("damaged");
        let name = "0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f0f";
        let path = path_of(&dir.0, name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"not an entry").unwrap();
        let store = Store::new(dir.0.clone());
        let create = |entry: Option<Entry>| -> windows::core::Result<u32> {
            assert!(entry.is_none(), "a damaged file is never handed to the host");
            Ok(3)
        };
        assert_eq!(pipeline_in(&store, name, false, create, |v| Ok(v.to_le_bytes().to_vec())).unwrap(), 3);
        assert!(written(&store, name));
        assert!(whole(&std::fs::read(&path).unwrap()), "the damaged file was replaced");
    }

    #[test]
    fn at_warm_up_a_pipeline_whose_file_is_there_is_passed_over() {
        let dir = TempDir::new("warm");
        let store = Store::new(dir.0.clone());
        let name = "a5b0a5b0a5b0a5b0a5b0a5b0a5b0a5b0";
        let create = |entry: Option<Entry>| -> windows::core::Result<u32> { Ok(entry.map_or(4, |_| 5)) };
        let keep = |v: &u32| Ok(v.to_le_bytes().to_vec());
        // Not on disk yet: made, even while warming.
        let (made, passed) = unless_on_disk(true, || pipeline_in(&store, name, may_pass_over(), create, keep));
        assert_eq!(made.unwrap(), 4);
        assert!(!passed);
        // Queued or on disk: passed over, quietly, and only while warming.
        let (made, passed) = unless_on_disk(true, || pipeline_in(&store, name, may_pass_over(), create, keep));
        assert!(made.is_err() && passed);
        assert!(!passed_over(), "the mark ends with the warm-up");
        assert_eq!(pipeline_in(&store, name, false, create, keep).unwrap(), 5);
    }

    #[test]
    fn at_warm_up_only_the_first_pipeline_asked_for_is_passed_over() {
        let dir = TempDir::new("retry");
        let store = Store::new(dir.0.clone());
        let (with_stage, without) = ("a5b1a5b1a5b1a5b1a5b1a5b1a5b1a5b1", "a5b2a5b2a5b2a5b2a5b2a5b2a5b2a5b2");
        let keep = |v: &u32| Ok(v.to_le_bytes().to_vec());
        // The build without its geometry stage has its file.
        assert_eq!(pipeline_in(&store, without, false, |_| Ok(9), keep).unwrap(), 9);
        assert!(written(&store, without));
        let (made, passed) = unless_on_disk(true, || {
            // The host refuses the first: no file, so not passed over, and it fails for real.
            let refused = pipeline_in(&store, with_stage, may_pass_over(), |_| Err(windows::Win32::Foundation::E_INVALIDARG.into()), keep);
            assert!(refused.is_err());
            // The retry is made, from its file, though warming.
            pipeline_in(&store, without, may_pass_over(), |entry| Ok(entry.map_or(0, |_| 10)), keep)
        });
        assert_eq!(made.unwrap(), 10);
        assert!(!passed);
    }

    #[test]
    fn past_the_queue_bound_an_entry_waits_unless_it_replaces_one() {
        assert!(!waits(0, false));
        assert!(!waits(QUEUE_MAX - 1, false));
        assert!(waits(QUEUE_MAX, false));
        assert!(!waits(QUEUE_MAX, true), "a refused or damaged file is replaced all the same");
    }

    #[test]
    fn a_panic_while_warming_ends_the_mark() {
        let panicked = std::panic::catch_unwind(|| unless_on_disk(true, || panic!("inside")));
        assert!(panicked.is_err());
        assert!(!may_pass_over(), "a panic left the thread warming");
        assert!(!passed_over());
    }

    #[test]
    fn a_pipeline_the_library_held_gets_its_file_once() {
        let dir = TempDir::new("library");
        let store = Store::new(dir.0.clone());
        let name = "b10bb10bb10bb10bb10bb10bb10bb10b";
        let asked = AtomicUsize::new(0);
        let entry = || -> windows::core::Result<Vec<u8>> {
            asked.fetch_add(1, Relaxed);
            Ok(8u32.to_le_bytes().to_vec())
        };
        keep_for(&store, name, entry);
        keep_for(&store, name, entry);
        assert!(written(&store, name), "the file is written");
        keep_for(&Store::new(dir.0.clone()), name, entry);
        assert_eq!(asked.load(Relaxed), 1, "queued or on disk: its entry is made once");
        // A later run whose library does not hold it (a translator change) finds the file.
        let create = |entry: Option<Entry>| -> windows::core::Result<u32> {
            Ok(entry.map_or(0, |e| u32::from_le_bytes(e.bytes()[..4].try_into().unwrap())))
        };
        let keep = |v: &u32| Ok(v.to_le_bytes().to_vec());
        assert_eq!(pipeline_in(&Store::new(dir.0.clone()), name, false, create, keep).unwrap(), 8);
    }

    #[test]
    fn nothing_to_keep_leaves_no_file() {
        let dir = TempDir::new("empty");
        let store = Store::new(dir.0.clone());
        let name = "1234123412341234123412341234abcd";
        let create = |_: Option<Entry>| -> windows::core::Result<u32> { Ok(6) };
        assert_eq!(pipeline_in(&store, name, false, create, |_| Ok(Vec::new())).unwrap(), 6);
        assert!(!store.on_disk(name));
        assert!(!path_of(&dir.0, name).exists());
    }
}

//! Experimental off-screen lighting. Snapshot supported materials, the
//! direct sun and the current exposure on their original graphics list.
//! An allocator on each side keeps the snapshot until its own fence.
//! See NOTICE.md for the source contract. No title descriptor survives here.
use super::*;
use crate::render::{desc::Stage, rays, sheet, space, views::vipt_files::Images};

#[path = "vipt_world.rs"]
mod world;

const MATERIALS: u64 = 0x3273_8648_a576_fea0;
const GATHER_A: u64 = 0x2dc3_64df_5d32_78b8;
const GATHER_B: u64 = 0x940c_2635_dc13_12f4;
const EXPOSURE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_EXPOSURE.dxil"));
const ALBEDO: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_ALBEDO.dxil"));
const SUN: u64 = 0xa53a_7977_fe76_2268;
const MAX_RECORDS: u32 = 32768;
const SKY_CAPTURE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_SKY_CAPTURE.dxil"));
const LIGHT_MASK: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_LIGHT_MASK.dxil"));
const LIGHT_COPY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_LIGHT_COPY.dxil"));
const WEIGHTED_COPY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_WEIGHTED_COPY.dxil"));
const PROFILES: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_PROFILES.dxil"));
const GRID: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_GRID.dxil"));
const GRID_BYTES: u64 = 512 * 80;
const PROFILE_BYTES: u64 = 248 * (48 + 16 * 16 * 8);
const CELL_BYTES: u64 = 512 * 32;
const LAMP_BYTES: u64 = 64 + 248 * (64 + 192);
const SKY_BYTES: u64 = 16 + 32 * 32 * 16;
// 64 header words followed by the two colors of the 25 pixels affected
// by one diffuse ray. Counters and private materials follow on the GPU.
const PROOF: usize = 256 + 25 * 32;
// Same layout as vipt_frame.hlsli. Fixed space per optional segment,
// followed by seven counters per material (the last counts lit hit twos).
const MAX_DEPTH: usize = 8;
// Matches MAX_COMPARE in vipt_frame.hlsli. The optional list never crosses the fence to the CPU.
pub(super) const MAX_COMPARE: u32 = 262144;
pub(super) const COMPARE_START: u64 = MEASURED as u64 + MAX_RECORDS as u64 * 16 + SKY_BYTES + LAMP_BYTES + CELL_BYTES;
const PATH_BYTES: usize = 256;
const SEGMENT_WORDS: usize = PATH_BYTES / 4;
const PATH_END: usize = PROOF + (MAX_DEPTH - 1) * PATH_BYTES;
pub(super) const MEASURED: usize = PATH_END + 512 * 28;
const MAX_SLOTS: usize = 4;
const RECORD: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_RECORDS.dxil"));
const LIGHT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_SUN.dxil"));

struct Kernel {
    signature: ID3D12RootSignature,
    pipeline: ID3D12PipelineState,
}
impl Kernel {
    fn new(device: &ID3D12Device, code: &[u8]) -> Result<Self, String> {
        // SAFETY: our compiled shader embeds its own signature.
        unsafe {
            let signature: ID3D12RootSignature = device.CreateRootSignature(0, code).map_err(err("secondary signature"))?;
            let mut desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::ManuallyDrop::new(Some(signature.clone())),
                CS: D3D12_SHADER_BYTECODE {
                    pShaderBytecode: code.as_ptr().cast(),
                    BytecodeLength: code.len(),
                },
                ..Default::default()
            };
            let result = device.CreateComputePipelineState(&desc);
            std::mem::ManuallyDrop::drop(&mut desc.pRootSignature);
            Ok(Self {
                signature,
                pipeline: result.map_err(err("secondary capture"))?,
            })
        }
    }

    fn set(&self, list: &ID3D12GraphicsCommandList7, slot: &Slot, words: [u32; 4]) {
        rays::barrier(list);
        // SAFETY: the pair retains both PSO and UAV. The albedo kernel additionally binds a private heap.
        unsafe {
            list.SetComputeRootSignature(&self.signature);
            list.SetPipelineState(&self.pipeline);
            list.SetComputeRoot32BitConstants(0, 4, words.as_ptr().cast(), 0);
            list.SetComputeRootUnorderedAccessView(1, slot.data.GetGPUVirtualAddress());
        }
    }
}

// The existing switch selects one path length. Unknown values and the
// compact tyre-only mode retain the original one-bounce behaviour.
fn continuations(opaque: bool, value: Option<&str>) -> usize {
    match value.and_then(|s| s.parse::<usize>().ok()) {
        Some(depth @ 2..=MAX_DEPTH) if opaque => depth - 1,
        _ => 0,
    }
}

// Composable experiments, only on top of profiles. Unknown names
// disable the entire request instead of turning on a partial variant.
fn parts(value: &str) -> Option<u32> {
    let mut keys = value.split('+');
    if keys.next() != Some("profiles") {
        return None;
    }
    let mut flags = 0;
    for key in keys {
        let bit = match key {
            "gloss" => 4,
            "finish" => 8,
            "grid" => 16,
            "filter" => 32,
            _ => return None,
        };
        if flags & bit != 0 {
            return None;
        }
        flags |= bit;
    }
    Some(flags)
}

pub(super) fn refinements() -> u32 {
    static FLAGS: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *FLAGS.get_or_init(|| std::env::var("DARNER_VIPT_GI").ok().and_then(|s| parts(&s)).unwrap_or(0))
}

fn gi_mode(steps: usize, value: Option<&str>) -> u32 {
    match (steps, value) {
        (1.., Some("materials")) => 1,
        (1.., Some("sky")) => 2,
        (1.., Some("lights")) => 3,
        (1.., Some("cells")) => 4,
        (1.., Some("visible")) => 5,
        (1.., Some("indirect")) => 6,
        (1.., Some("reflections")) => 7,
        (1.., Some("weighted")) => 8,
        (1.., Some(s)) if parts(s).is_some() => 9,
        _ => 0,
    }
}

// The control and the trace agree on what is subtracted at the RR input.
fn trace_stage(gi: u32) -> u32 {
    match gi {
        7..=9 => 5,
        6 => 4,
        _ => gi.min(3),
    }
}

struct Witness {
    steps: usize,
    gi: u32,
    file: std::path::PathBuf,
    writer: Mutex<Writer>,
    world: Option<Mutex<world::Cache>>,
}

// A single capture can fall during streaming. In witness mode, sample
// across the scene without keeping a per-frame log or any game resources.
#[derive(Default)]
struct Writer {
    stream: Option<std::fs::File>,
    next: u64,
    count: usize,
}

impl Writer {
    const LIMIT: usize = 16;

    fn due(&self, frame: u64) -> bool {
        self.count < Self::LIMIT && self.next <= frame
    }

    fn append(&mut self, path: &std::path::Path, frame: u64, words: &[u32]) -> std::io::Result<()> {
        use std::io::Write;
        if self.stream.is_none() {
            self.stream = Some(std::fs::OpenOptions::new().create_new(true).write(true).open(path)?);
        }
        let bytes: Vec<_> = words.iter().flat_map(|x| x.to_le_bytes()).collect();
        self.stream.as_mut().expect("opened above").write_all(&bytes)?;
        self.next = frame.saturating_add(240);
        self.count += 1;
        Ok(())
    }
}

impl Witness {
    fn sample(&self, frame: u64) -> bool {
        // Compare both lamp modes at a fixed cadence, including scenes
        // without a suitable witness. Never run the proof every frame.
        if self.gi >= 4 {
            return frame % 60 == 0;
        }
        frame % 60 == 0 || self.writer.lock().unwrap_or_else(|e| e.into_inner()).due(frame)
    }
}

struct Measurement {
    witness: Arc<Witness>,
    back: ID3D12Resource,
    probe: u32,
    accepted: AtomicBool,
    ordered: AtomicBool,
}

struct Colors {
    images: Images,
    kernel: Kernel,
}

struct Profiles {
    kernel: Kernel,
    images: Mutex<Option<Images>>,
    start: u32,
}

struct Slot {
    profiles: Option<Profiles>,
    grid: Option<(Kernel, u32)>,
    lamps: Option<[Kernel; 2]>,
    sky: Option<Kernel>,
    colors: Mutex<Option<Colors>>,
    data: ID3D12Resource,
    gate: ID3D12Resource,
    measurement: Option<Measurement>,
    kernels: Arc<[Kernel; 3]>,
    // The RR list may be recorded before the producer finishes recording.
    // Submission is the last safe place to test the complete input set.
    ready: AtomicBool,
    // Identity of the optional two-bank screen history written by this reader.
    screen: AtomicU64,
    built: Mutex<Option<[Build; 2]>>,
}

impl Slot {
    fn new(device: &ID3D12Device, kernels: Arc<[Kernel; 3]>, witness: Option<Arc<Witness>>, opaque: bool, gi: u32) -> Result<Self, String> {
        // A bounded list of affected pixels only for same-frame depth controls.
        let extra = if witness.as_ref().is_some_and(|w| w.steps > 1) {
            u64::from(MAX_COMPARE) * 16
        } else {
            0
        };
        let records = u64::from(MAX_RECORDS) * if opaque { 16 } else { 1 };
        let sky = if opaque && gi >= 2 {
            match Kernel::new(device, SKY_CAPTURE) {
                Ok(k) => Some(k),
                Err(why) => {
                    tracing::warn!("VIPT sky unavailable: {why}");
                    None
                }
            }
        } else {
            None
        };
        let lamps = if sky.is_some() && gi >= 3 {
            match (
                Kernel::new(device, LIGHT_MASK),
                Kernel::new(device, if gi >= 8 { WEIGHTED_COPY } else { LIGHT_COPY }),
            ) {
                (Ok(mask), Ok(copy)) => Some([mask, copy]),
                _ => {
                    tracing::warn!("VIPT local light kernels unavailable");
                    None
                }
            }
        } else {
            None
        };
        // The large per-pixel comparison region exists only in witness runs.
        let bytes = if extra != 0 {
            COMPARE_START + extra
        } else {
            MEASURED as u64
                + records
                + if sky.is_some() { SKY_BYTES } else { 0 }
                + if lamps.is_some() {
                    LAMP_BYTES + if gi >= 4 { CELL_BYTES } else { 0 }
                } else {
                    0
                }
        };
        // Keep the frame-local profiles behind the optional comparison
        // area. The albedo table was frozen by an earlier dispatch. Never
        // rebind its indices to a newer file snapshot in the same list.
        let profiles = if gi == 9 && lamps.is_some() {
            match Kernel::new(device, PROFILES) {
                Ok(kernel) => Some(Profiles {
                    kernel,
                    images: Mutex::default(),
                    start: bytes as u32,
                }),
                Err(why) => {
                    tracing::warn!("VIPT spot profiles unavailable: {why}");
                    None
                }
            }
        } else {
            None
        };
        let bytes = bytes + if profiles.is_some() { PROFILE_BYTES } else { 0 };
        let probe = if witness.as_ref().is_some_and(|w| w.world.is_some()) {
            bytes as u32
        } else {
            0
        };
        let tail = if probe == 0 { 0 } else { world::BYTES as u64 };
        let grid = if gi == 9 && lamps.is_some() && refinements() & 16 != 0 {
            match Kernel::new(device, GRID) {
                Ok(k) => Some((k, (bytes + tail) as u32)),
                Err(why) => {
                    tracing::warn!("VIPT grid unavailable, using full traversal: {why}");
                    None
                }
            }
        } else {
            None
        };
        let data = rays::own_buffer(device, bytes + tail + if grid.is_some() { GRID_BYTES } else { 0 })?;
        let measurement = if let Some(witness) = witness {
            Some(Measurement {
                witness,
                probe,
                back: sheet::buffer(device, MEASURED as u64 + tail, D3D12_HEAP_TYPE_READBACK)?,
                accepted: false.into(),
                ordered: false.into(),
            })
        } else {
            None
        };
        let mut gate = None;
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_UPLOAD,
            ..Default::default()
        };
        // SAFETY: a private upload gate, written only before submitting its reader.
        unsafe {
            device.CreateCommittedResource(
                &heap,
                D3D12_HEAP_FLAG_NONE,
                &space::buffer_desc(256, D3D12_RESOURCE_FLAG_NONE),
                D3D12_RESOURCE_STATE_GENERIC_READ,
                None,
                &mut gate,
            )
        }
        .map_err(err("secondary gate"))?;
        Ok(Self {
            profiles,
            grid,
            colors: Mutex::default(),
            data,
            measurement,
            gate: gate.ok_or("no gate")?,
            kernels,
            sky,
            lamps,
            ready: AtomicBool::new(false),
            screen: AtomicU64::new(0),
            built: Mutex::default(),
        })
    }

    // The consumer gets the current trace camera before the queue
    // writes its separate order header. Neither field is subsequently reused
    // until the pair retires.
    fn set_eye(&self, eye: [f32; 3]) -> bool {
        let mut mapped = std::ptr::null_mut();
        // SAFETY: this slot is claimed once. Only the consumer reads the
        // upload buffer, and it has not yet been submitted. Bytes 32..52
        // are disjoint from the submit-time gate and fit its 256 bytes.
        unsafe {
            if self.gate.Map(0, Some(&D3D12_RANGE::default()), Some(&mut mapped)).is_err() {
                return false;
            }
            mapped.cast::<u8>().add(32).cast::<[f32; 3]>().write(eye);
            let probe = self.measurement.as_ref().map_or(0, |m| m.probe);
            mapped.cast::<u8>().add(44).cast::<u32>().write(probe);
            mapped.cast::<u8>().add(48).cast::<u32>().write(self.grid.as_ref().map_or(0, |g| g.1));
            self.gate.Unmap(0, Some(&D3D12_RANGE { Begin: 32, End: 52 }));
        }
        true
    }

    fn gate(&self, value: [u32; 8]) -> bool {
        let mut mapped = std::ptr::null_mut();
        // SAFETY: no in-flight reader on acquire. Only the consumer reads,
        // after go() has written the final value under the graphics queue lock.
        unsafe {
            if self.gate.Map(0, Some(&D3D12_RANGE::default()), Some(&mut mapped)).is_err() {
                return false;
            }
            mapped.cast::<[u32; 8]>().write(value);
            self.gate.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 32 }));
        }
        true
    }
}

/// Updated in command order while the direct queue is locked. The engine
/// records lists on different threads, so the build visible during CPU
/// recording can be older or newer than the one the card will actually use.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Build {
    pub(crate) address: u64,
    pub(crate) frame: u64,
    pub(crate) serial: u64,
    pub(crate) place: u32,
    pub(crate) count: u32,
}

#[derive(Default)]
pub(crate) struct History {
    picture: super::lighting::Window,
    last: Vec<Build>,
    screen: Option<(u64, u64)>,
}

impl History {
    fn built(&mut self, b: Build) {
        // Keep only a small bounded set. A displaced or absent entry cannot
        // supply a geometry pointer.
        if let Some(old) = self.last.iter_mut().find(|old| old.address == b.address) {
            *old = b;
        } else {
            if self.last.len() == 32 {
                self.last.remove(0);
            }
            self.last.push(b);
        }
    }

    fn current(&self, frame: u64, near: [u64; 2]) -> Option<[Build; 2]> {
        let at = |address| {
            self.last.iter().copied().find(|b| {
                b.address == address
                    && b.frame == frame
                    && b.serial != 0
                    && b.count > 0
                    && b.place != 0
                    && b.place % 4 == 0
                    && b.place.checked_add(b.count.checked_mul(4).unwrap_or(u32::MAX)).is_some()
            })
        };
        if near[0] == near[1] {
            return None;
        }
        Some([at(near[0])?, at(near[1])?])
    }
}

/// One optional capture and the top-level builds either side of it on a
/// list. Preserve the vector's capacity across allocator reuse.
#[derive(Default)]
pub(crate) struct Commands {
    pub(crate) builds: Vec<Build>,
    pub(crate) picture: Vec<super::lighting::Mark>,
    hold: Option<(usize, Hold)>,
}

impl Commands {
    pub(crate) fn retain(&mut self, hold: Hold) -> bool {
        if self.hold.is_some() {
            return false;
        }
        self.hold = Some((self.builds.len(), hold));
        true
    }

    pub(crate) fn execute(&self, history: &mut History) {
        let mut fresh = true;
        for mark in &self.picture {
            fresh &= mark.queued(&mut history.picture);
        }
        if let Some((at, hold)) = &self.hold {
            for b in &self.builds[..*at] {
                history.built(*b);
            }
            if fresh || !hold.reader {
                hold.queued(history);
            } else {
                history.screen = None;
            }
            for b in &self.builds[*at..] {
                history.built(*b);
            }
        } else {
            for b in &self.builds {
                history.built(*b);
            }
        }
    }

    pub(crate) fn retire(&mut self) -> Option<Hold> {
        self.builds.clear();
        self.picture.clear();
        self.hold.take().map(|(_, hold)| hold)
    }
}

/// Both sides must be admitted, in order, by the same direct queue.
pub(crate) struct Hold {
    slot: Arc<Slot>,
    frame: u64,
    near: [u64; 2],
    reader: bool,
}

impl Drop for Hold {
    fn drop(&mut self) {
        // Lists retire on the direct fence, or are returned unsubmitted.
        // Only the producer reads file views. RR reads private values.
        if !self.reader
            && let Some(c) = &*self.slot.colors.lock().unwrap_or_else(|e| e.into_inner())
        {
            c.images.completed();
        }
        if !self.reader
            && let Some(profiles) = &self.slot.profiles
            && let Some(images) = &*profiles.images.lock().unwrap_or_else(|e| e.into_inner())
        {
            images.completed();
        }
    }
}

impl Hold {
    fn queued(&self, history: &mut History) {
        // Recording order cannot establish the previous texture contents.
        // Consume continuity even on a rejected or reordered reader.
        let id = self.slot.screen.load(Acquire);
        let adjacent = self.reader && id != 0 && self.frame != 0 && history.screen == Some((id, self.frame.wrapping_sub(1)));
        if self.reader {
            history.screen = None;
        }
        let current = history.current(self.frame, self.near);
        let mut captured = self.slot.built.lock().unwrap_or_else(|e| e.into_inner());
        if !self.reader {
            *captured = if self.slot.ready.load(Acquire) { current } else { None };
        } else if let Some([a, b]) = current
            && *captured == current
            && self.slot.gate([
                1,
                a.serial as u32,
                b.serial as u32,
                u32::from(adjacent),
                a.place,
                b.place,
                a.count,
                b.count,
            ])
        {
            if id != 0 {
                history.screen = Some((id, self.frame));
            }
            if let Some(m) = &self.slot.measurement {
                m.ordered.store(true, Release);
            }
        } else if self.slot.measurement.is_some() && self.frame % 120 == 0 {
            let at = |address| {
                history
                    .last
                    .iter()
                    .find(|e| e.address == address)
                    .map(|e| (e.frame, e.serial))
            };
            tracing::info!(
                "VIPT secondary: rejected frame={} captured={:?} current={:?}",
                self.frame,
                captured.map(|e| e.map(|v| v.serial)),
                self.near.map(at)
            );
        }
    }

    pub(crate) fn completed(self) {
        if !self.reader {
            return;
        }
        let Some(m) = &self.slot.measurement else {
            return;
        };
        if !m.accepted.load(Acquire) || !m.ordered.load(Acquire) || !m.witness.sample(self.frame) {
            return;
        }
        let mut mapped = std::ptr::null_mut();
        // SAFETY: consumer fence completed. Keep this slot out of the pool until Unmap.
        let mut report = [0u32; MEASURED / 4];
        let tail = if m.probe != 0 { world::BYTES } else { 0 };
        let mut samples = Vec::<world::Record>::new();
        unsafe {
            let back = &m.back;
            if back
                .Map(
                    0,
                    Some(&D3D12_RANGE {
                        Begin: 0,
                        End: MEASURED + tail,
                    }),
                    Some(&mut mapped),
                )
                .is_err()
            {
                return;
            }
            std::ptr::copy_nonoverlapping(mapped.cast::<u32>(), report.as_mut_ptr(), report.len());
            if tail != 0 {
                let count = report[(PROOF + 3 * PATH_BYTES + 160) / 4] as usize;
                let start = mapped.cast::<u8>().add(MEASURED).cast::<world::Record>();
                samples.extend_from_slice(std::slice::from_raw_parts(start, count.min(world::N)));
            }
            back.Unmap(0, Some(&D3D12_RANGE::default()));
        }
        let (words, rest) = report.split_first_chunk::<{ PROOF / 4 }>().expect("measurement header");
        let (paths, metrics) = rest.split_at((MAX_DEPTH - 1) * SEGMENT_WORDS);
        let path = &paths[..m.witness.steps * SEGMENT_WORDS];
        if [words[0], words[1]] != [self.frame as u32, (self.frame >> 32) as u32] {
            return;
        }
        if self.frame % 60 == 0 {
            if m.witness.steps > 1 {
                let counts = &path[40..47];
                if counts[0] > MAX_COMPARE || counts[0] != counts[1] || counts[6] != 0 {
                    tracing::warn!("VIPT incomplete depth comparison frame={} counts={counts:?}", self.frame);
                } else if m.witness.gi != 0 {
                    tracing::info!(
                        "VIPT GI frame={} stage={} candidates/compared/reserved/gain/over_1pct/over_10pct/errors={counts:?}",
                        self.frame,
                        m.witness.gi
                    );
                } else {
                    tracing::info!(
                        "VIPT resolved frame={} candidates/compared/one_to_two/two_to_full/over_1pct/over_10pct/errors={counts:?}",
                        self.frame
                    );
                }
            }
            for (step, segment) in path.chunks_exact(SEGMENT_WORDS).enumerate() {
                tracing::info!(
                    "VIPT path frame={} launched/hit/material/geometry/facing/lit/offscreen/dark_off/prior_lit/prior_dark/near0/near1/distinct_record/distinct_material/behind/both_ahead_outside={:?} depth={}",
                    self.frame,
                    &segment[48..64],
                    step + 2
                );
            }
            use std::fmt::Write;
            let mut rows = String::new();
            if m.witness.gi >= 2 {
                tracing::info!("VIPT sky frame={} misses/up/added={:?}", self.frame, &metrics[..3]);
            }
            if m.witness.gi == 4 {
                tracing::info!(
                    "VIPT second lamp frame={} eligible/lit/outside/matched_albedo={:?}",
                    self.frame,
                    &metrics[3..7]
                );
            }
            if m.witness.gi >= 3 {
                tracing::info!(
                    "VIPT lamps frame={} active0..3/share0..3/eligible/facing/lit/special/planes/beam={:?}",
                    self.frame,
                    &metrics[7..21]
                );
                tracing::info!(
                    "VIPT selection frame={} hits/in_grid/full/tested/range_missing/visible_second/second_tested={:?}",
                    self.frame,
                    &metrics[21..28]
                );
            }
            if m.witness.gi == 5 {
                tracing::info!(
                    "VIPT reflection frame={} smooth/hit/outside/material/lit/new_base/sun/lamp/sky/high_f0/rough/spread/base_gain/high_f0_gain/rough_gain={:?}",
                    self.frame,
                    &metrics[28..43]
                );
            }
            if let Some(cache) = &m.witness.world {
                let at = 3 * SEGMENT_WORDS + 41;
                let eye = [paths[at], paths[at + 1], paths[at + 2]].map(f32::from_bits);
                let (totals, stats) = {
                    let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
                    (cache.observe(self.frame, eye, &samples), cache.stats)
                };
                tracing::info!(
                    "VIPT world frame={} samples/reused/within_10pct/stored={totals:?} reset/empty/collision/surface/plane/visibility/lamp/spatial/hits/within_10pct={stats:?}",
                    self.frame
                );
            }
            if refinements() != 0 {
                let counters = |segment: usize| &paths[segment * SEGMENT_WORDS + 40..segment * SEGMENT_WORDS + 48];
                tracing::info!("VIPT grid frame={} built/compressed/sources/kept/interior/edge/visited/represented={:?}", self.frame, counters(4));
                tracing::info!("VIPT finish frame={} samples/metal/vehicle/masked/sun/lamp/gloss/rough={:?}", self.frame, counters(5));
                tracing::info!("VIPT gloss frame={} hidden/extended/sky/distance_errors/hidden_gain/extended_gain/sky_gain/limited={:?}", self.frame, counters(6));
            }
            if self.slot.profiles.is_some() {
                let capture = SEGMENT_WORDS + 40;
                let rr = 2 * SEGMENT_WORDS + 40;
                tracing::info!(
                    "VIPT profiles frame={} requested/typed/copied/chosen/lit={:?} RR rows/gain/over_1pct/errors={:?}",
                    self.frame,
                    &paths[capture..capture + 5],
                    &paths[rr..rr + 4]
                );
            }
            if metrics[43] != 0 {
                tracing::info!(
                    "VIPT weighted frame={} cells/multi/sampled/shadows/blocked/additional={:?} RR rows/gain/over_1pct/errors={:?}",
                    self.frame, &metrics[43..49], &metrics[52..56]
                );
            }
            if self.slot.screen.load(Acquire) != 0 {
                tracing::info!("VIPT temporal frame={} seeded/reused/age8={:?}", self.frame, &metrics[49..52]);
            }
            for (id, counts) in metrics.chunks_exact(7).enumerate().skip(8) {
                if counts[0] != 0 || counts[6] != 0 {
                    let _ = write!(rows, " {id}={counts:?}");
                }
            }
            tracing::info!(
                "VIPT secondary frame={} sun={} offscreen={} matched/facing/lit={:?} changed={} guide_errors={} materials={rows}",
                self.frame,
                words[7],
                words[55],
                &words[14..17],
                words[17],
                words[18]
            );
        }
        if words[18] != 0 || words[17] > 1 {
            tracing::warn!(
                "VIPT secondary control mismatch frame={} changed={} guide_errors={}",
                self.frame,
                words[17],
                words[18]
            );
        }
        if words[39] >> 8 != m.witness.gi || !valid_witness(words, path) {
            return;
        }
        let mut writer = m.witness.writer.lock().unwrap_or_else(|e| e.into_inner());
        if !writer.due(self.frame) {
            return;
        }
        match writer.append(&m.witness.file, self.frame, &report[..PROOF / 4 + path.len()]) {
            Ok(()) => tracing::info!(
                "VIPT secondary witness RR accepted frame={} pixel=({}, {}) material={} near={} changed={} guides_equal=true next={} reached={}",
                self.frame,
                words[20],
                words[21],
                words[22],
                words[23],
                words[17],
                path.get(1).copied().unwrap_or(0),
                (words[39] & 255).max(1)
            ),
            Err(why) => {
                writer.count = Writer::LIMIT;
                tracing::warn!("VIPT secondary witness: {why}");
            }
        }
    }
}

fn material_ok(id: u32, tag: u32, rgb: &[u32]) -> bool {
    if matches!(id, 16 | 147) {
        return tag == 0 && rgb.iter().all(|&v| f32::from_bits(v) == 0.05);
    }
    matches!(id, 36 | 51 | 64 | 97 | 98 | 220 | 274 | 321 | 325 | 359)
        && (tag & 0x8000_03ff) == (0x8000_0000 | id)
        && ((tag >> 24) & 127) <= 15
        && (1..=32).contains(&((tag >> 16) & 255))
        && (1..=32).contains(&((tag >> 10) & 63))
        && rgb.iter().all(|&v| (0.0..=1.0).contains(&f32::from_bits(v)))
        && rgb.iter().any(|&v| f32::from_bits(v) > 0.0)
}

fn outside(x: f32, y: f32, z: f32) -> bool {
    x.is_finite() && y.is_finite() && z.is_finite() && (z < 0.0 || (z > 0.1 && x.abs().max(y.abs()) > 1.0))
}

// One record per segment after the first. Only the selected ray fills
// the first 48 words. The remaining 16 are population counts. Walk the
// chain with the preceding hit's identity, normal and reflectance.
fn valid_continuation(w: &[u32; PROOF / 4], path: &[u32]) -> bool {
    let f = |i: usize| f32::from_bits(w[i]);
    let vec3 = |a: &[u32], i: usize| [0, 1, 2].map(|j| f32::from_bits(a[i + j]));
    let dot = |a: [f32; 3], b: [f32; 3]| (0..3).map(|i| a[i] * b[i]).sum::<f32>();
    let light = vec3(w, 4);
    let mut through = vec3(w, 32);
    let mut n = vec3(w, 40);
    let mut last = [w[23], w[24], w[25], w[26]];
    let mut earlier = (36..39).any(|i| f(i) > 0.0);
    let mut position = None;
    let mut added = false;
    let reached = w[39] as usize;
    let limit = 1 + path.len() / SEGMENT_WORDS;
    if !(2..=MAX_DEPTH).contains(&limit) || !(limit.min(3)..=limit).contains(&reached) {
        return false;
    }
    for (step, b) in path.chunks_exact(SEGMENT_WORDS).enumerate() {
        let depth = step + 2;
        if depth > reached {
            if b[0] != 0 {
                return false;
            }
            continue;
        }
        let g = |i: usize| f32::from_bits(b[i]);
        let id = [b[2], b[4], b[8], b[9]];
        let lit = b[39] == 1;
        if b[0] as usize != depth
            || b[2] > 1
            || b[4] >= w[56 + b[2] as usize]
            || b[6].checked_add(b[8]) != Some(b[7])
            || b[7] >= w[2]
            || id == last
            || !material_ok(b[1], b[3], &b[16..19])
            || b[27] != u32::from(earlier)
            || b[39] > 1
            || !(0.03 < g(10) && g(10) <= 250.0)
            || !(g(19) > 0.0 && g(23) > 0.0)
            || (lit && g(11) <= 0.0)
            || !(10..39).filter(|&i| i != 27).all(|i| g(i).is_finite())
        {
            return false;
        }
        let normal = vec3(b, 12);
        let direction = vec3(b, 20);
        let at_sun = dot(normal, light);
        if (dot(normal, normal) - 1.0).abs() > 1e-3
            || (dot(direction, direction) - 1.0).abs() > 1e-3
            || (dot(normal, direction) + g(23)).abs() > 1e-4
            || (dot(n, direction) - g(19)).abs() > 1e-4
            || (at_sun - g(11)).abs() > 1e-4
            || position.is_some_and(|p| p != vec3(b, 28))
        {
            return false;
        }
        for i in 0..3 {
            let q = g(28 + i) + 0.012 * n[i] + g(10) * direction[i];
            let sun = if lit {
                g(16 + i) * f(8 + i) * at_sun / std::f32::consts::PI
            } else {
                0.0
            };
            let term = through[i] * sun;
            if (q - g(32 + i)).abs() > 0.001
                || (sun - g(36 + i)).abs() > 1e-4 * sun.abs().max(1.0)
                || (term - g(24 + i)).abs() > 1e-4 * term.abs().max(1.0)
            {
                return false;
            }
            through[i] *= g(16 + i);
        }
        if (24..27).any(|i| g(i) > 0.0) {
            if !lit || b[53] == 0 {
                return false;
            }
            earlier = true;
            if depth >= limit.min(3) && outside(g(31), g(35), g(15)) && b[54] > 0 {
                added = true;
            }
        }
        position = Some(vec3(b, 32));
        last = id;
        n = normal;
    }
    added
}

// A selected GI event, stored by recordGI, and the same-frame control.
fn valid_gi(w: &[u32; PROOF / 4], b: &[u32]) -> bool {
    let g = |i: usize| f32::from_bits(b[i]);
    let reached = w[39] & 255;
    if b[31] != w[39] >> 8
        || !matches!(b[31], 1 | 2 | 3 | 4)
        || b[39] != 1
        || b[27] > 1
        || b[0] < if b[31] == 3 { 1 } else { 2 }
        || b[0] > reached
        || reached as usize > 1 + b.len() / SEGMENT_WORDS
        || b[7] > 1
        || b[35] >= w[2]
        || !(g(11) > 0.0 && g(23) > 0.03)
        || !(0..3).any(|i| g(28 + i) > g(24 + i))
    {
        return false;
    }
    let dot = (0..3).map(|i| g(32 + i) * g(36 + i)).sum::<f32>();
    if b[31] == 1 || b[2] & 0x40000000 != 0 {
        if !matches!(
            b[1],
            34 | 67 | 77 | 81 | 104 | 122 | 132 | 161 | 198 | 203 | 236 | 257 | 278 | 293 | 331
        ) || b[2] != (0x40000000 | b[1])
            || b[3] & 65535 >= w[48]
            || b[3] >> 16 >= w[49]
        {
            return false;
        }
    } else if !material_ok(b[1], b[2], &b[4..7]) {
        return false;
    }
    if b[31] == 4 {
        // The texel still occupies word 3 on a projected hit.
        if b[0] != 2 || b[15] & 255 >= 248 || b[15] >> 8 > 2 || !(dot > 0.0) || b[8..11] != w[32..35] {
            return false;
        }
    } else if b[31] == 3 {
        if b[0] != 1 || b[3] & 255 >= 248 || b[3] >> 8 > 2 || !(dot > 0.0) {
            return false;
        }
    } else if b[31] == 2 {
        if !(g(38) > 0.0 && dot > 0.0 && g(11) == 1.0 && g(23) == 2000.0) {
            return false;
        }
    } else if (dot / std::f32::consts::PI - g(11)).abs() > 0.0001 {
        return false;
    }
    (0..3).all(|i| {
        let expected = g(4 + i) * g(8 + i) * g(12 + i) * g(11);
        (0.0..=1.0).contains(&g(4 + i))
            && (0.0..=1.0).contains(&g(8 + i))
            && expected.is_finite()
            && expected >= 0.0
            && (g(16 + i) - expected).abs() <= 0.0001 * expected.max(1.0)
            && g(24 + i) >= 0.0
            && g(28 + i).is_finite()
            && g(28 + i) + 0.0001 * g(28 + i).max(1.0) >= g(24 + i) + expected
    })
}

// Validate a mirror event independently of the diffuse counters. The
// selected pixel keeps the centre ray's distance even for a rough cone.
fn valid_reflection(w: &[u32; PROOF / 4], b: &[u32]) -> bool {
    if b.len() < SEGMENT_WORDS
        || b[..4] != [1, w[22], w[35], w[23]]
        || b[31] != 5
        || b[35] != w[27]
        || b[39] != 1
        || b[4..7] != w[32..35]
        || b[23] != w[46]
    {
        return false;
    }
    let g = |i: usize| f32::from_bits(b[i]);
    let f = |i: usize| f32::from_bits(w[i]);
    if !(0.0..0.4).contains(&g(7))
        || !(0.0..=1.0).contains(&g(11))
        || g(11) == 0.0
        || !(0.0..=0.5).contains(&g(27))
        || !(0.0..=1.0).contains(&g(15))
        || !(8..11).all(|i| (0.0..=1.0).contains(&g(i)))
        || !(8..11).any(|i| g(i) > 0.0)
    {
        return false;
    }
    let extra = matches!(w[22], 77 | 81 | 132 | 198 | 236 | 278 | 293 | 331) && w[35] == (0x20000000 | w[22]);
    if !extra && !material_ok(w[22], w[35], &w[32..35]) {
        return false;
    }
    let dot = |a: usize, b: usize| (0..3).map(|i| g(a + i) * g(b + i)).sum::<f32>();
    if !((dot(32, 32) - 1.).abs() < 1e-3
        && (dot(36, 36) - 1.).abs() < 1e-3
        && (dot(32, 36) - g(11)).abs() < 1e-3
        && f(31) > 0.
        && ((0..3).map(|i| -g(32 + i) * f(40 + i)).sum::<f32>() - f(31)).abs() < 1e-3)
    {
        return false;
    }
    (0..3).all(|i| {
        let centre = g(12 + i) + g(16 + i) + g(20 + i);
        let prediction = ((centre + g(27) * g(24 + i)) * g(15) * f(51) / (1. + 2. * g(27))).min(65000.);
        (0.0..=1.0).contains(&g(4 + i))
            && [12, 16, 20, 24, 28].into_iter().all(|j| g(j + i).is_finite() && g(j + i) >= 0.)
            && (centre - f(36 + i)).abs() < 1e-4 * centre.max(1.)
            && (prediction - g(28 + i)).abs() < 1e-4 * prediction.max(1.)
    })
}

// Word layout shared with the private shaders:
// 0..4 frame, record count, exposure, 4..14 sun and receiver albedo,
// 14..20 counts and selection, 20..32 pixel, material, hit and projection,
// 32..48 secondary reflectance, mip tag, radiance, normal, exposure
// source and instance identity. 48..58 size, inverse and current exposure,
// submitted build IDs and counts. 58..64 base color and light.
// The remaining 25 rows each contain the control and actual RR input.
fn valid_witness(w: &[u32; PROOF / 4], path: &[u32]) -> bool {
    if path.len() % SEGMENT_WORDS != 0 || (path.is_empty() && w[39] != 0) {
        return false;
    }
    let reflected = w[39] == 0x501;
    let direct = !reflected && (path.is_empty() || path[27] == 1);
    if (w[7] != 1 && w[39] >> 8 < 2)
        || w[14] < w[15]
        || w[15] < w[16]
        || w[14] > w[55]
        || (direct && w[16] == 0)
        || w[17] != 1
        || w[18] != 0
        || w[19] != 1
        || w[52] != 1
        || w[53] == 0
        || w[54] == 0
        || w[56] == 0
        || w[57] == 0
        || !matches!(w[43], 1 | 2)
        || w[23] > 1
        || w[47] != w[56 + w[23] as usize]
        || w[24] >= w[47]
        || w[27] >= w[2]
        || w[45].checked_add(w[25]) != Some(w[27])
        || w[20] < 2
        || w[21] < 2
        || w[20] >= w[48].saturating_sub(2)
        || w[21] >= w[49].saturating_sub(2)
        || w[48] > 65535
        || w[49] > 65535
    {
        return false;
    }
    let f = |i: usize| f32::from_bits(w[i]);
    if ![
        3, 4, 5, 6, 8, 9, 10, 11, 12, 13, 28, 29, 30, 31, 32, 33, 34, 36, 37, 38, 40, 41, 42, 46, 50, 51, 58, 59, 60, 61, 62, 63,
    ]
    .into_iter()
    .all(|i| f(i).is_finite())
        || f(3) <= 0.0
        || f(50) <= 0.0
        || f(51) <= 0.0
        || (f(50) * f(51) - 1.0).abs() > 0.01
        || (direct && f(31) <= 0.0)
        || f(46) <= 0.03
        || !outside(f(28), f(29), f(30))
        || (path.is_empty() && f(30) <= 0.1)
    {
        return false;
    }
    if [4, 40]
        .into_iter()
        .filter(|&offset| offset != 4 || w[7] == 1)
        .any(|offset| ((0..3).map(|i| f(offset + i).powi(2)).sum::<f32>() - 1.0).abs() > 1e-3)
    {
        return false;
    }
    if reflected {
        if !valid_reflection(w, path) {
            return false;
        }
    } else {
        if !material_ok(w[22], w[35], &w[32..35])
            || (!path.is_empty()
                && !(if w[39] >> 8 != 0 {
                    valid_gi(w, path)
                } else {
                    valid_continuation(w, path)
                }))
        {
            return false;
        }
        let cosine = (0..3).map(|i| f(4 + i) * f(40 + i)).sum::<f32>();
        if (cosine - f(31)).abs() > 1e-4
            || !(0..3).all(|i| {
                let expected = if direct {
                    f(32 + i) * f(8 + i) * cosine / std::f32::consts::PI
                } else {
                    0.0
                };
                (expected - f(36 + i)).abs() <= 1e-4 * expected.abs().max(1.0)
            })
        {
            return false;
        }
    }
    let mut changed = 0;
    for (i, p) in w[64..].chunks_exact(8).enumerate() {
        let xy = (w[20] - 2 + i as u32 % 5) | ((w[21] - 2 + i as u32 / 5) << 16);
        if p[0] != xy || p[4] != xy || !(1..4).all(|c| f32::from_bits(p[c]).is_finite() && f32::from_bits(p[c + 4]).is_finite()) {
            return false;
        }
        if (i != 12 && p[1..4] != p[5..8]) || (1..4).any(|c| f32::from_bits(p[c + 4]) < f32::from_bits(p[c])) {
            return false;
        }
        if (1..4).any(|c| f32::from_bits(p[c + 4]) > f32::from_bits(p[c])) {
            changed += 1;
        }
    }
    changed == w[17]
}

#[derive(Default)]
pub(super) struct State {
    opaque: bool,
    steps: usize,
    gi: u32,
    pool: Vec<Arc<Slot>>,
    pending: Option<Frame>,
    pub(super) async_top: bool,
    witness: Option<Arc<Witness>>,
}

struct Frame {
    slot: Arc<Slot>,
    frame: u64,
    list: u64,
    near: [u64; 2],
    records: u32,
    sun: bool,
    exposure: u32,
    colors: bool,
    wide: bool,
    claimed: bool,
}

impl Frame {
    fn gather(&self, frame: u64, list: u64) -> bool {
        self.frame == frame && self.list == list && self.exposure == 0
    }

    fn claim(&mut self, frame: u64, near: [u64; 2]) -> bool {
        if self.claimed || self.frame != frame || self.near != near {
            return false;
        }
        self.claimed = true;
        true
    }
}

pub(in crate::render) struct Sample {
    slot: Arc<Slot>,
    pub(super) params: [u32; 4],
    pub(super) buffers: [u64; 3],
}

impl State {
    pub(super) fn reflections(&self) -> bool {
        matches!(self.gi, 7..=9)
    }

    pub(super) fn weighted(&self) -> bool {
        matches!(self.gi, 8 | 9)
    }

    pub(super) fn enabled() -> Option<Mutex<Self>> {
        if std::env::var_os("DARNER_VIPT_SECONDARY").as_deref() != Some(std::ffi::OsStr::new("1")) {
            return None;
        }
        let opaque = std::env::var_os("DARNER_VIPT_OPAQUE").as_deref() == Some(std::ffi::OsStr::new("1"));
        let steps = continuations(opaque, std::env::var("DARNER_VIPT_BOUNCES").ok().as_deref());
        let gi = gi_mode(steps, std::env::var("DARNER_VIPT_GI").ok().as_deref());
        if gi == 9 {
            tracing::info!("VIPT profiles gloss/finish/grid/filter flags={}", refinements());
        }
        let witness = std::env::var_os("DARNER_VIPT_WITNESS")
            .filter(|p| !p.is_empty())
            .map(|file| {
                Arc::new(Witness {
                    steps,
                    gi: trace_stage(gi),
                    file: file.into(),
                    writer: Mutex::default(),
                    world: (gi >= 8).then(Mutex::default),
                })
            });

        tracing::info!(
            "VIPT secondary: Experimental opaque={opaque}, diffuse bounces={}, one sun, single-ray control={}, GI stage={gi}",
            steps + 1,
            witness.is_some()
        );
        Some(Mutex::new(Self {
            opaque,
            steps,
            gi,
            witness,
            ..Self::default()
        }))
    }

    fn acquire(&mut self, device: &ID3D12Device) -> Result<Arc<Slot>, String> {
        let free = self.pool.iter().find(|s| Arc::strong_count(s) == 1);
        let slot = if let Some(s) = free {
            s.clone()
        } else {
            if self.pool.len() >= MAX_SLOTS {
                return Err("no free secondary slot".into());
            }
            let kernels = match self.pool.first() {
                Some(s) => s.kernels.clone(),
                None => Arc::new([
                    Kernel::new(device, RECORD)?,
                    Kernel::new(device, LIGHT)?,
                    Kernel::new(device, EXPOSURE)?,
                ]),
            };
            let s = Arc::new(Slot::new(device, kernels, self.witness.clone(), self.opaque, self.gi)?);
            self.pool.push(s.clone());
            s
        };
        if let Some(m) = &slot.measurement {
            m.accepted.store(false, Release);
            m.ordered.store(false, Release);
        }
        slot.ready.store(false, Relaxed);
        slot.screen.store(0, Release);
        *slot.built.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if !slot.gate([0; 8]) {
            return Err("could not reset secondary gate".into());
        }
        Ok(slot)
    }

    pub(super) fn take(&mut self, r: &Renderer, frame: u64, near: [u64; 2], pair: usize, eye: [f32; 3]) -> Option<Sample> {
        // RR and the producer are recorded on different threads. Keep the
        // writer reachable for sun and Final Gather on the same list.
        // The direct queue and the GPU header decide whether it may be read.
        let a = self.pending.as_mut()?;
        if self.async_top || !a.claim(frame, near) {
            return None;
        }
        let end = r.rays.pool_end();
        if end == 0 {
            return None;
        }
        if !r.lists.retain_secondary(
            pair,
            Hold {
                slot: a.slot.clone(),
                frame,
                near,
                reader: true,
            },
        ) {
            return None;
        }
        // SAFETY: both resources belong to the pair and outlive its fence.
        let buffers = unsafe {
            [
                a.slot.gate.GetGPUVirtualAddress(),
                a.slot.data.GetGPUVirtualAddress(),
                r.rays.pool(),
            ]
        };
        let mut gi = trace_stage(self.gi);
        if gi >= 3 && (a.slot.lamps.is_none() || !a.slot.set_eye(eye)) {
            gi = 2;
        }
        if a.slot.sky.is_none() {
            gi = gi.min(1);
        }
        let verify = self.witness.as_ref().is_some_and(|w| w.sample(frame));
        Some(Sample {
            slot: a.slot.clone(),
            params: [
                a.records,
                end,
                (frame >> 32) as u32,
                u32::from(verify) | if a.wide { 2 | ((self.steps as u32) << 2) | (gi << 5) } else { 0 },
            ],
            buffers,
        })
    }
}

impl Sample {
    pub(super) fn screen_history(&self, id: u64) {
        self.slot.screen.store(id, Release);
    }

    pub(super) fn verify(&self) -> bool {
        self.params[3] & 1 != 0
    }

    pub(in crate::render) fn accepted(&self) {
        if self.verify()
            && let Some(m) = &self.slot.measurement
        {
            m.accepted.store(true, Release);
        }
    }

    pub(super) fn copy(&self, list: &ID3D12GraphicsCommandList7) {
        rays::barrier(list);
        // SAFETY: both buffers are private, sized for MEASURED and retained until the fence.
        if let Some(m) = &self.slot.measurement {
            unsafe {
                list.CopyBufferRegion(&m.back, 0, &self.slot.data, 0, MEASURED as u64);
                if m.probe != 0 {
                    list.CopyBufferRegion(
                        &m.back,
                        MEASURED as u64,
                        &self.slot.data,
                        u64::from(m.probe),
                        world::BYTES as u64,
                    );
                }
            }
        }
        rays::barrier(list);
    }
}

fn bound(set: &Set, param: u32) -> Option<u64> {
    let value = *set.values.get(param as usize)?;
    (value != 0 && set.valid & (1u64 << param) != 0).then_some(value)
}

fn view(stage: &StagePlan, slot: u8, entry: u32, shape: u8) -> Option<(u32, u32)> {
    let mut found = None;
    for run in &stage.srvs {
        for &(offset, v) in &run.views {
            if v.slot == slot && v.entry == entry {
                if found.is_some() || v.shape != shape || offset >= run.count {
                    return None;
                }
                found = Some((run.param, offset));
            }
        }
    }
    found
}

fn raw_range(va: u64, len: u64, min: u64) -> Option<(u64, u32, u32)> {
    let shift = (va & 15) as u32;
    if va < 16 || va % 4 != 0 || len < min || len > u64::from(u32::MAX - shift) {
        return None;
    }
    Some((va & !15, shift, len as u32))
}

impl Recorder {
    // SAFETY: called immediately after the dispatch that bound this view.
    unsafe fn secondary_raw(&mut self, pipe: Pipe, stage: &StagePlan, slot: u8, entry: u32, min: u64) -> Option<(u64, u32, u32)> {
        let r = self.shared();
        let i = unsafe { pipe.roots(self.ctx) }?.table_at(slot)?;
        let c = unsafe { self.cell(1, i, entry) };
        if c.record == 0 {
            return None;
        }
        let (addr, len) = unsafe { r.views.raw_bytes(c.record) }?;
        let addr = r.space.title_address(addr);
        if len < min || len > r.space.room(addr) || !r.space.backed(addr, len) || r.space.run(addr, len) != len {
            return None;
        }
        let va = r.space.va(addr);
        let b = raw_range(va, len, min)?;
        if let Some(raw) = stage.raw_srvs.iter().find(|raw| raw.slot == slot && raw.entry == entry) {
            if bound(&self.sets[1], raw.param)? != b.0 {
                return None;
            }
        } else {
            let (param, _) = view(stage, slot, entry, 11)?;
            bound(&self.sets[1], param)?;
            if c.slot == NONE || c.slot == NULL || r.views.va(c.slot) != va || r.views.shift(c.slot) * 4 != b.1 {
                return None;
            }
        }
        Some(b)
    }

    pub(super) unsafe fn secondary_views(&mut self, pipe: Pipe, plan: &Plan, list: &ID3D12GraphicsCommandList7, state: &Mutex<State>) {
        if self.compute_queue {
            return;
        }
        let Some(hash @ (vipt::TRACE | MATERIALS | SUN | GATHER_A | GATHER_B)) = self.hashes()[0] else {
            return;
        };
        let [stage] = &plan.stages[..] else { return };
        if stage.stage != Stage::Compute {
            return;
        }
        let Some(pair) = self.open.as_ref().map(|o| o.number) else {
            return;
        };
        let r = self.shared();
        let frame = r.space.frames();
        let mut state = state.lock().unwrap_or_else(|e| e.into_inner());
        if state.async_top || state.pending.as_ref().is_some_and(|p| p.frame > frame) {
            return;
        }
        // SAFETY: only within the producer's list. The views were just used by the
        // engine, and the snapshot is private to this list until it is submitted.
        unsafe {
            if hash == vipt::TRACE {
                state.pending = None;
                let Some((near, _)) = vipt::near(&stage.structures, &self.sets[1], r.rays.nothing, |a| {
                    Some(r.rays.at(a)?.1?.instances)
                }) else {
                    return;
                };
                let Some((from, shift, bytes)) = self.secondary_raw(pipe, stage, 0, 19, 116) else {
                    return;
                };
                let records = bytes / 116;
                if records > MAX_RECORDS {
                    return;
                }
                let slot = match state.acquire(&r.device) {
                    Ok(s) => s,
                    Err(why) => {
                        if frame % 120 == 0 {
                            tracing::warn!("VIPT secondary: {why}");
                        }
                        return;
                    }
                };
                if !r.lists.retain_secondary(
                    pair,
                    Hold {
                        slot: slot.clone(),
                        frame,
                        near,
                        reader: false,
                    },
                ) {
                    return;
                }
                self.mark(0x5649_5054_0000_0001, || "VIPT material IDs".into());
                // The low nibble is the byte shift. The other bits describe
                // the layout of our private output, never the source buffer.
                let measure = state.witness.is_some();
                let mode = shift
                    | (u32::from(state.opaque) << 4)
                    | (u32::from(measure) << 5)
                    | (u32::from(state.gi != 0) << 6)
                    | (u32::from(slot.sky.is_some()) << 7)
                    | (u32::from(slot.lamps.is_some()) << 8)
                    | (u32::from(state.reflections()) << 9)
                    | (u32::from(state.gi == 9 && refinements() & 8 != 0) << 10);
                slot.kernels[0].set(list, &slot, [records, mode, frame as u32, (frame >> 32) as u32]);
                list.SetComputeRootShaderResourceView(2, from);
                let lanes = if state.opaque { records } else { records.div_ceil(4) };
                list.Dispatch(lanes.max(if measure { 512 } else { 1 }).div_ceil(64), 1, 1);
                state.pending = Some(Frame {
                    slot,
                    frame,
                    list: self.number,
                    near,
                    records,
                    sun: false,
                    exposure: 0,
                    colors: false,
                    wide: state.opaque,
                    claimed: false,
                });
            } else if matches!(hash, GATHER_A | GATHER_B) {
                let source = if hash == GATHER_A { 1 } else { 2 };
                let Some(p) = state.pending.as_mut().filter(|p| p.gather(frame, self.number)) else {
                    return;
                };
                let Some((from, shift, _)) = self.secondary_raw(pipe, stage, 0, 23, 8) else {
                    return;
                };
                self.mark(0x5649_5054_0000_0004, || "VIPT exposure".into());
                p.slot.kernels[2].set(list, &p.slot, [shift, source, 0, 0]);
                list.SetComputeRootShaderResourceView(2, from);
                list.Dispatch(1, 1, 1);
                p.exposure = source;
                p.slot.ready.store(p.sun, Release);
            } else if hash == MATERIALS {
                if !state.opaque {
                    return;
                }
                let Some(p) = state
                    .pending
                    .as_mut()
                    .filter(|p| p.frame == frame && p.list == self.number && !p.sun && !p.colors)
                else {
                    return;
                };
                let Some((from, shift, bytes)) = self.secondary_raw(pipe, stage, 0, 81, 16) else {
                    return;
                };
                let mut colors = p.slot.colors.lock().unwrap_or_else(|e| e.into_inner());
                if colors.is_none() {
                    let make = || -> Result<_, String> {
                        Ok(Colors {
                            kernel: Kernel::new(&r.device, ALBEDO)?,
                            images: Images::watch(&r.views)?,
                        })
                    };
                    match make() {
                        Ok(c) => *colors = Some(c),
                        Err(why) => {
                            tracing::warn!("VIPT secondary: no opaque materials: {why}");
                            drop(colors);
                            state.opaque = false;
                            return;
                        }
                    }
                }
                let c = colors.as_mut().expect("initialized above");
                c.images.freeze(&r.views);
                self.mark(0x5649_5054_0000_0003, || "VIPT albedo".into());
                c.kernel.set(list, &p.slot, [p.records, shift, bytes, 0]);
                list.SetComputeRootShaderResourceView(2, from);
                c.images.bind(list);
                list.Dispatch(p.records.div_ceil(64), 1, 1);
                // Changing heaps invalidates graphics as well as compute tables.
                list.SetDescriptorHeaps(&r.views.heaps());
                self.sets[0].anew(0);
                p.colors = true;
            } else {
                let cells = u32::from(state.gi >= 4);
                let test_runner_up = u32::from(state.gi >= 5);
                let Some(p) = state.pending.as_mut().filter(|p| p.frame == frame && p.list == self.number) else {
                    return;
                };
                if p.sun {
                    return;
                }
                let Some((dir, d, _)) = self.secondary_raw(pipe, stage, 1, 1, 328) else {
                    return;
                };
                let Some((env, e, _)) = self.secondary_raw(pipe, stage, 0, 26, 184) else {
                    return;
                };
                let Some((time, t, _)) = self.secondary_raw(pipe, stage, 0, 20, 1812) else {
                    return;
                };
                let Some((_, len)) = self.bytes_said(pipe, 1, 15) else {
                    return;
                };
                if len < 208 {
                    return;
                }
                let Some(cb) = stage.cbvs.iter().find(|cb| cb.slot == 1 && cb.entry == 15) else {
                    return;
                };
                let Some(camera) = bound(&self.sets[1], cb.param) else {
                    return;
                };
                if camera == r.nothing.va {
                    return;
                }
                let Some((param, index)) = view(stage, 0, 83, 1) else {
                    return;
                };
                let Some(handle) = bound(&self.sets[1], param) else {
                    return;
                };
                let ptr = handle + u64::from(index) * (r.views.card(1).ptr - r.views.card(0).ptr);
                self.mark(0x5649_5054_0000_0002, || "VIPT sunlight".into());
                p.slot.kernels[1].set(list, &p.slot, [d, e, t, 0]);
                list.SetComputeRootShaderResourceView(2, dir);
                list.SetComputeRootShaderResourceView(3, env);
                list.SetComputeRootShaderResourceView(4, time);
                list.SetComputeRootConstantBufferView(5, camera);
                list.SetComputeRootDescriptorTable(6, D3D12_GPU_DESCRIPTOR_HANDLE { ptr });
                list.Dispatch(1, 1, 1);
                p.sun = true;
                p.slot.ready.store(p.exposure != 0, Release);
                if let Some([mask, copy]) = &p.slot.lamps
                    && let Some((from, a, bytes)) = self.secondary_raw(pipe, stage, 0, 25, 512)
                    && let Some((colors, b, len)) = self.secondary_raw(pipe, stage, 0, 27, 16)
                    && let Some((table, offset)) = view(stage, 0, 31, 10)
                    && let Some(start) = bound(&self.sets[1], table)
                    && let Some(ii) = pipe.roots(self.ctx).and_then(|roots| roots.table_at(0))
                    && let cell = self.cell(1, ii, 31)
                    && cell.record != 0
                    && cell.slot != NULL
                    && cell.slot != NONE
                {
                    let ptr = start + u64::from(offset) * (r.views.card(1).ptr - r.views.card(0).ptr);
                    self.mark(0x5649_5054_0000_0006, || "VIPT lamps".into());
                    mask.set(list, &p.slot, [t, cells, 0, 0]);
                    list.SetComputeRootShaderResourceView(2, time);
                    list.SetComputeRootDescriptorTable(3, D3D12_GPU_DESCRIPTOR_HANDLE { ptr });
                    list.Dispatch(64, 1, 1);
                    if let Some(profiles) = &p.slot.profiles {
                        let mut files = profiles.images.lock().unwrap_or_else(|e| e.into_inner());
                        if files.is_none() {
                            match Images::watch_profiles(&r.views) {
                                Ok(table) => *files = Some(table),
                                Err(why) => tracing::warn!("VIPT spot files unavailable: {why}"),
                            }
                        }
                        if let Some(images) = files.as_mut() {
                            images.freeze(&r.views);
                            let count = (bytes / 512).min(248);
                            let measure = u32::from(p.slot.measurement.is_some());
                            profiles
                                .kernel
                                .set(list, &p.slot, [a, count, profiles.start, measure]);
                            list.SetComputeRootShaderResourceView(2, from);
                            images.bind(list);
                            list.Dispatch(count, 1, 1);
                            list.SetDescriptorHeaps(&r.views.heaps());
                            self.sets[0].anew(0);
                        }
                    }
                    let limits = (bytes / 512).min(248)
                        | ((len / 16).min(512) << 8)
                        | (cells << 20)
                        | (test_runner_up << 21)
                        | (u32::from(p.slot.measurement.is_some()) << 31);
                    copy.set(list, &p.slot, [a, b, t, limits]);
                    list.SetComputeRootShaderResourceView(2, from);
                    list.SetComputeRootShaderResourceView(3, colors);
                    list.SetComputeRootShaderResourceView(4, time);
                    list.SetComputeRootConstantBufferView(5, camera);
                    list.Dispatch(4, 1, 1);
                    if let Some((grid, address)) = &p.slot.grid {
                        self.mark(0x5649_5054_0000_0007, || "VIPT grid".into());
                        grid.set(list, &p.slot, [*address, frame as u32, (frame >> 32) as u32, u32::from(p.slot.measurement.is_some())]);
                        list.Dispatch(8, 1, 1);
                    }
                }
                // Optional, on the very same list. Never invalidate the
                // sun when the cube or either raw view is unavailable.
                if let Some(sky) = &p.slot.sky
                    && let Some((ex, shift, _)) = self.secondary_raw(pipe, stage, 0, 17, 12)
                    && let Some((frame_data, bias, _)) = self.secondary_raw(pipe, stage, 0, 20, 1836)
                    && let Some((table, offset)) = view(stage, 0, 90, 5)
                    && let Some(start) = bound(&self.sets[1], table)
                    && let Some(i) = pipe.roots(self.ctx).and_then(|roots| roots.table_at(0))
                    && let cell = self.cell(1, i, 90)
                    && cell.record != 0
                    && cell.slot != NULL
                    && cell.slot != NONE
                {
                    let ptr = start + u64::from(offset) * (r.views.card(1).ptr - r.views.card(0).ptr);
                    self.mark(0x5649_5054_0000_0005, || "VIPT sky".into());
                    sky.set(list, &p.slot, [shift, bias, frame as u32, (frame >> 32) as u32]);
                    list.SetComputeRootDescriptorTable(2, D3D12_GPU_DESCRIPTOR_HANDLE { ptr });
                    list.SetComputeRootShaderResourceView(3, ex);
                    list.SetComputeRootShaderResourceView(4, frame_data);
                    list.Dispatch(1, 1, 1);
                }
            }
        }
        rays::barrier(list);
        self.state = 0;
        self.sets[1].anew(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn weighted_lamps_need_an_opaque_continuation_and_an_exact_opt_in() {
        for (opaque, depth) in [(false, "8"), (true, "1"), (true, "9")] {
            assert_eq!(gi_mode(continuations(opaque, Some(depth)), Some("weighted")), 0);
        }
        let steps = continuations(true, Some("8"));
        for value in [None, Some("1"), Some("Weighted"), Some("weighted ")] {
            assert_eq!(gi_mode(steps, value), 0);
        }
        assert_eq!(gi_mode(steps, Some("reflections")), 7);
        assert_eq!(gi_mode(steps, Some("weighted")), 8);
        assert_eq!(trace_stage(8), trace_stage(7));
        assert_eq!(gi_mode(steps, Some("profiles")), 9);
        assert_eq!(gi_mode(0, Some("profiles")), 0);
        assert_eq!(trace_stage(9), trace_stage(7));
        assert_eq!(parts("profiles"), Some(0));
        assert_eq!(parts("profiles+filter"), Some(32));
        assert_eq!(parts("profiles+gloss+finish+grid+filter"), Some(60));
        for mode in ["profiles+", "profiles+grid+grid", "profiles+bogus", "weighted+grid"] {
            assert_eq!(gi_mode(7, Some(mode)), 0);
        }
    }

    #[test]
    fn shift_and_extent_are_bounded_before_building_a_root_view() {
        assert_eq!(raw_range(0x10c, 116, 116), Some((0x100, 12, 116)));
        for (addr, bytes) in [(0, 116), (17, 116), (16, 115), (28, u32::MAX as u64)] {
            assert_eq!(raw_range(addr, bytes, 116), None);
        }
    }

    fn top(address: u64, serial: u64) -> Build {
        Build {
            address,
            frame: 51,
            serial,
            place: 4096,
            count: 32,
        }
    }

    #[test]
    fn both_builds_must_be_current_distinct_and_addressable() {
        let near = [256, 512];
        let first = top(256, 7);
        let other = top(512, 8);
        let mut h = History::default();
        h.built(first);
        assert!(h.current(51, near).is_none());
        h.built(other);
        assert_eq!(h.current(51, near), Some([first, other]));
        assert!(h.current(51, [256, 256]).is_none());
        assert!(h.current(52, near).is_none());
        for invalid in [
            Build { frame: 50, ..other },
            Build { serial: 0, ..other },
            Build { count: 0, ..other },
            Build {
                place: rays::NOWHERE,
                ..other
            },
            Build { place: 1, ..other },
            Build { count: u32::MAX, ..other },
        ] {
            h.built(invalid);
            assert!(h.current(51, near).is_none());
        }
        h.built(other);
        for n in 3..=35 {
            h.built(top(n * 256, n + 6));
        }
        assert!(h.current(51, near).is_none());
        assert_eq!(h.last.len(), 32);
    }

    #[test]
    fn gate_follows_queue_order_including_a_rebuild_inside_the_producer_list() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else {
            return;
        };
        let mut state = State::default();
        let mut history = History::default();
        let near = [256, 512];
        for (frame, reversed, rebuild, expected) in [
            (51, false, false, 1),
            (52, false, true, 0),
            (53, true, false, 0),
            (54, false, false, 1),
            (55, false, false, 0), // the sun or exposure was never recorded
            (56, false, false, 1),
            (57, false, false, 1),
            (59, false, false, 1), // skipped frame
            (60, false, false, 1), // replaced bank pair
            (61, false, false, 1),
        ] {
            let slot = state.acquire(&gpu.device).unwrap();
            assert_eq!(slot.screen.load(Acquire), 0);
            slot.screen.store(if frame >= 60 { 10 } else { 9 }, Release);
            let hold = |reader| Hold {
                slot: slot.clone(),
                frame,
                near,
                reader,
            };
            let mut writer = Commands::default();
            let mut reader = Commands::default();
            assert!(!slot.ready.load(Acquire));
            // The reader can be *recorded* first.
            assert!(reader.retain(hold(true)));
            writer.builds.push(Build { frame, ..top(256, 7) });
            writer.builds.push(Build { frame, ..top(512, 8) });
            assert!(writer.retain(hold(false)));
            assert!(!writer.retain(hold(false)));
            if rebuild {
                writer.builds.push(Build { frame, ..top(512, 9) });
            }
            if reversed {
                reader.execute(&mut history);
            }
            // Readiness can arrive after reader recording, but not after producer submission.
            slot.ready.store(frame != 55, Release);
            writer.execute(&mut history);
            slot.ready.store(true, Release);
            if !reversed {
                reader.execute(&mut history);
            }
            let read = gpu.read_buffer(&slot.gate, 0, 32);
            assert_eq!(u32::from_le_bytes(read[..4].try_into().unwrap()), expected);
            assert_eq!(
                u32::from_le_bytes(read[12..16].try_into().unwrap()),
                u32::from(matches!(frame, 57 | 61))
            );
            if expected != 0 {
                assert_eq!(&read[16..], &[4096u32, 4096, 32, 32].map(u32::to_le_bytes).concat());
            }
            assert!(reader.retire().is_some() && writer.retire().is_some());
        }
        assert_eq!(state.pool.len(), 1);
        assert!(gpu.complaints().is_empty());
    }

    #[test]
    fn claiming_the_rr_input_once_leaves_the_same_list_writable_for_gather() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else {
            return;
        };
        let mut state = State::default();
        let slot = state.acquire(&gpu.device).unwrap();
        let near = [256, 512];
        let mut p = Frame {
            slot,
            frame: 17,
            list: 101,
            near,
            records: 64,
            sun: false,
            exposure: 0,
            colors: false,
            wide: false,
            claimed: false,
        };
        assert!(!p.claim(18, near));
        assert!(!p.claim(17, [512, 256]));
        assert!(p.claim(17, near));
        assert!(!p.slot.ready.load(Acquire));
        p.sun = true;
        assert!(!p.claim(17, near));
        assert!(p.gather(17, 101));
        assert!(!p.gather(18, 101));
        assert!(!p.gather(17, 102));
        p.exposure = 1;
        assert!(!p.gather(17, 101));
    }

    #[test]
    fn material_capture_rejects_non_tyres_cutouts_glass_and_foliage_on_gpu() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else {
            return;
        };
        let slot = State::default().acquire(&gpu.device).unwrap();
        let input = [
            (16 << 22) | 2,
            (147 << 22) | 2,
            (147 << 22) | 3,
            (16 << 22) | 4096,
            (147 << 22) | 256 | 2,
            (20 << 22),
            0,
            (16 << 22) | 256 | 2,
        ];
        let mut bytes = vec![0u8; 12 + input.len() * 116];
        for (n, head) in input.into_iter().enumerate() {
            let at = 12 + n * 116;
            bytes[at..at + 4].copy_from_slice(&u32::to_le_bytes(head));
            if n == 4 {
                bytes[at + 84..at + 88].copy_from_slice(&0.5f32.to_le_bytes());
            }
        }
        let src = rays::own_buffer(&gpu.device, bytes.len() as u64).unwrap();
        gpu.write_buffer(&src, 0, &bytes);
        gpu.run(|list| {
            slot.kernels[0].set(list, &slot, [8, 12, 17, 1]);
            // SAFETY: eight synthetic records at byte 12 and a dedicated output.
            unsafe {
                list.SetComputeRootShaderResourceView(2, src.GetGPUVirtualAddress());
                list.Dispatch(1, 1, 1);
            }
            rays::barrier(list);
        });
        let result = gpu.read_buffer(&slot.data, MEASURED as u64, 8);
        assert_eq!(result, [16u8, 147, 0, 0, 0, 0, 0, 16]);
        assert!(gpu.complaints().is_empty());
    }

    #[test]
    fn preselected_lights_cover_all_candidates_and_expire_on_rebuild() {
        use crate::render::testgpu::Gpu;
        let Some(gpu) = Gpu::get() else { return };
        let slot = State { opaque: true, gi: 8, ..State::default() }.acquire(&gpu.device).unwrap();
        let generate = Kernel::new(&gpu.device, GRID).unwrap();
        // Reuse the unused material range for the output of this isolated
        // grid dispatch. Twelve lights reach each cell, four are retained
        // exactly. One emitter in each residual pair is behind a blocker.
        let base = MEASURED as u64;
        let lamps = COMPARE_START - LAMP_BYTES - CELL_BYTES;
        let mut words = vec![0u32; (LAMP_BYTES + CELL_BYTES) as usize / 4];
        words[8..12].copy_from_slice(&[12, 7, 42, 3]);
        for i in 0..12 {
            let at = 16 + 16 * i;
            let power = (i + 1) as f32 * 128.;
            words[at + 4..at + 8].copy_from_slice(&[power, power, power, 1.].map(f32::to_bits));
            words[at + 10] = i as u32;
        }
        let run = |words: &[u32], tick| {
            gpu.write_buffer(&slot.data, lamps, &words.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>());
            gpu.run(|list| {
                generate.set(list, &slot, [base as u32, tick, 3, 0]);
                // SAFETY: exactly 512 independent cell records.
                unsafe { list.Dispatch(8, 1, 1) };
                rays::barrier(list);
            });
            gpu.read_buffer(&slot.data, base, GRID_BYTES)
        };
        let mut seen = [0; 12];
        let mut total = 0.;
        let mut blocked = 0.;
        for n in 0..8 {
            words[12] = (n as f32 * 64.).to_bits();
            for cell in words[LAMP_BYTES as usize / 4..].chunks_exact_mut(8) {
                cell[0] = 4095;
            }
            let bytes = run(&words, 42);
            for row in bytes.chunks_exact(80) {
                let read = |j: usize| u32::from_le_bytes(row[4*j..4*j+4].try_into().unwrap());
                assert_eq!([read(0),read(1),read(2),read(3)], [8,12,42,3]);
                let mut selected = 0;
                for j in 0..8 {
                    let i = read(4+2*j) as usize;
                    let inverse = f32::from_bits(read(5+2*j));
                    assert!(i<12 && (1.0..=8.0).contains(&inverse));
                    assert_eq!(selected & (1<<i), 0);
                    selected |= 1<<i;
                    seen[i]+=1;
                    let weighted = (i+1) as f32 * inverse;
                    total+=weighted;
                    if i>=4 { blocked+=weighted; }
                }
            }
        }
        let expected = 78.;
        let lit = 68.;
        eprintln!("VIPT grid 4096 cells {seen:?}, estimated {} vs {expected}, blocked {} vs {lit}", total/4096., blocked/4096.);
        assert!(seen.iter().all(|n| *n>0) && seen[8..]==[4096;4]);
        assert!((total / 4096. - expected).abs() < 1.);
        assert!((blocked / 4096. - lit).abs() < 1.5);
        // Same UAV, mismatching frame; then a valid but empty new mask.
        assert!(run(&words,43).chunks_exact(80).all(|c| c[..16]==[0;16]));
        words[LAMP_BYTES as usize / 4..].fill(0);
        assert!(run(&words,42).chunks_exact(80).all(|c| c[..16]==[0;16]));
        assert!(gpu.complaints().is_empty());
    }

    #[test]
    fn spot_projection_requires_a_live_typed_file_and_matches_both_axes() {
        use crate::render::{passes, pipelines::tests::compiled, testgpu::Gpu};
        let Some(gpu) = Gpu::get() else { return };
        let device = &gpu.device;
        let slot = State {
            opaque: true,
            gi: 9,
            ..State::default()
        }
        .acquire(device)
        .unwrap();
        let profiles = slot.profiles.as_ref().unwrap();
        assert_eq!(u64::from(profiles.start), COMPARE_START);
        let format = DXGI_FORMAT_R8G8B8A8_UNORM;
        let image = passes::texture(device, [16, 16], format).unwrap();
        let mut pixels = [0u8; 16 * 256];
        for y in 0..16 {
            for x in 0..16 {
                let at = y * 256 + 4 * x;
                pixels[at..at + 4].copy_from_slice(&[
                    if x < 8 { 32 } else { 192 },
                    if y < 8 { 64 } else { 160 },
                    128,
                    255,
                ]);
            }
        }
        let upload = rays::own_buffer(device, 4096).unwrap();
        gpu.write_buffer(&upload, 0, &pixels);
        gpu.copy_rows(&image, &upload, format, [16, 16], 256, true);
        let files = Images::synthetic(device, 41, &image);
        let src = rays::own_buffer(device, 512).unwrap();
        let shader = concat!(
            include_str!("../../shaders/vipt_frame.hlsli"),
            r#"
            RWByteAddressBuffer snapshot : register(u0,space1);
            cbuffer Time : register(b0) { uint tick; };
            static const uint highTick = 0;
            "#,
            include_str!("../../shaders/vipt_sky.hlsli"),
            include_str!("../../shaders/vipt_projection.hlsli"),
            r#"
            [numthreads(1,1,1)] void main() {
                float3 n = float3(0,0,1);
                snapshot.Store3(80,asuint(projectedBeam(0,n,float3(0.5,-0.5,-1),1.5)));
                snapshot.Store3(92,asuint(projectedBeam(0,n,float3(-0.5,0.5,-1),1.5)));
                snapshot.Store3(104,asuint(projectedBeam(0,n,float3(0,0,1),1)));
            }"#,
        );
        let Some(code) = compiled("cs_6_6", shader) else {
            return;
        };
        let mut probe = passes::Pass::with_buffers(device, &code, 1, 0, 0, [0, 1]).unwrap();
        let lamps = COMPARE_START - LAMP_BYTES - CELL_BYTES;
        let mut sample = |index: u32, kind: u32, side: u32, frame: u32, bias: f32| {
            let mut raw = [0u32; 128];
            raw[6] = (kind << 30) | 0x3c00;
            raw[8] = side;
            raw[10] = 0x3c003c00;
            raw[12] = index;
            raw[25] = bias.to_bits();
            raw[28] = 0x3c003c00;
            gpu.write_buffer(&src, 0, &raw.map(u32::to_le_bytes).concat());
            gpu.write_buffer(&slot.data, 0, &9u64.to_le_bytes());
            gpu.write_buffer(&slot.data, lamps, &256u32.to_le_bytes());
            gpu.run(|list| {
                profiles.kernel.set(list, &slot, [0, 1, profiles.start, 0]);
                // SAFETY: this test owns the mapped typed view, its backing
                // image and the complete 512-byte lamp until the fence.
                unsafe {
                    list.SetComputeRootShaderResourceView(2, src.GetGPUVirtualAddress());
                    files.bind(list);
                    list.Dispatch(1, 1, 1);
                    rays::barrier(list);
                    probe.run_with(
                        device,
                        list,
                        &[frame],
                        &[],
                        &[],
                        &[slot.data.GetGPUVirtualAddress()],
                        [1, 1],
                    );
                }
                rays::barrier(list);
            });
            let data = gpu.read_buffer(&slot.data, 80, 36);
            std::array::from_fn::<_, 9, _>(|i| {
                f32::from_le_bytes(data[i * 4..i * 4 + 4].try_into().unwrap())
            })
        };
        let actual = sample(41, 1, 0x3c00, 9, 0.);
        eprintln!("VIPT projected +UV/-UV/behind {actual:?}");
        for (c, byte) in actual
            .into_iter()
            .zip([192., 160., 128., 32., 64., 128., 0., 0., 0.])
        {
            assert!((c - byte / 255.).abs() < 0.001);
        }
        assert_eq!(sample(41, 1, 0x3c00, 9, 1.)[..6], [1.; 6]);
        for (index, kind, side, frame) in [
            (42, 1, 0x3c00, 9),
            (41, 0, 0x3c00, 9),
            (41, 1, 0, 9),
            (41, 1, 0x3c00, 8),
            (606782, 1, 0x3c00, 9),
        ] {
            assert_eq!(sample(index, kind, side, frame, 0.), [0.; 9]);
        }
        assert!(gpu.complaints().is_empty());
    }

    #[test]
    fn a_real_texture_can_only_color_a_matched_opaque_hit() {
        use crate::render::{passes, testgpu::Gpu};
        let Some(gpu) = Gpu::get() else { return };
        let slot = State {
            opaque: true,
            ..State::default()
        }
        .acquire(&gpu.device)
        .unwrap();
        let shader = Kernel::new(&gpu.device, ALBEDO).unwrap();
        let format = DXGI_FORMAT_R8G8B8A8_UNORM;
        let texture = passes::texture(&gpu.device, [1, 1], format).unwrap();
        let upload = rays::own_buffer(&gpu.device, 256).unwrap();
        gpu.write_buffer(&upload, 0, &[64, 128, 192, 255]);
        gpu.copy_rows(&texture, &upload, format, [1, 1], 256, true);
        let images = Images::synthetic(&gpu.device, 41, &texture);

        // Matching diffuse, mismatched base, slot not ready, palette,
        // cutout, truncated list, unsupported family, 36 and a tyre.
        let mut records = vec![0u8; 9 * 116];
        let mut lists = vec![0u8; 64];
        for i in 0..9 {
            let at = i * 116;
            let number: u32 = if i == 7 {
                36
            } else if i == 8 {
                147
            } else {
                98
            };
            let head = (number << 22)
                | match i {
                    4 => 256,
                    6 => 3,
                    _ => 0,
                };
            let pic: u32 = if i == 2 { 42 } else { 41 };
            let offset = if i == 5 { 64u32 } else { 4 + 4 * i as u32 };
            let palette = u32::from(i == 3);
            for (p, value) in [(0, head), (52, pic), (60, palette), (64, offset), (84, 0.5f32.to_bits())] {
                records[at + p..at + p + 4].copy_from_slice(&value.to_le_bytes());
            }
            if offset < 64 {
                let v = if i == 1 { 42 } else { pic };
                lists[offset as usize..offset as usize + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
        let input = |bytes: &[u8]| {
            let b = rays::own_buffer(&gpu.device, bytes.len() as u64).unwrap();
            gpu.write_buffer(&b, 0, bytes);
            b
        };
        let (src, constants) = (input(&records), input(&lists));
        gpu.run(|list| {
            // SAFETY: synthetic SRVs are each sized for the given extent,
            // the list is waited on before any of the resources are dropped.
            unsafe {
                slot.kernels[0].set(list, &slot, [9, 16, 42, 0]);
                list.SetComputeRootShaderResourceView(2, src.GetGPUVirtualAddress());
                list.Dispatch(1, 1, 1);
                shader.set(list, &slot, [9, 0, 64, 0]);
                list.SetComputeRootShaderResourceView(2, constants.GetGPUVirtualAddress());
                images.bind(list);
                list.Dispatch(1, 1, 1);
            }
            rays::barrier(list);
        });
        let result = gpu.read_buffer(&slot.data, MEASURED as u64, 9 * 16);
        let word = |at: usize| u32::from_le_bytes(result[at * 4..at * 4 + 4].try_into().unwrap());
        for i in [0, 7] {
            assert_eq!(word(i * 4), 0x80010400 | if i == 7 { 36 } else { 98 });
            for (j, c) in [64.0, 128.0, 192.0].into_iter().enumerate() {
                assert!((f32::from_bits(word(i * 4 + j + 1)) - c / 255.0).abs() < 1e-5);
            }
        }
        for i in 1..7 {
            assert_eq!(word(i * 4), 0, "record {i}");
        }
        assert_eq!(word(8 * 4), 147);
        assert!(gpu.complaints().is_empty());
    }

    #[test]
    fn large_resident_mips_are_integrated_only_for_matching_unpaletted_layers() {
        use crate::render::{passes, testgpu::Gpu};
        let Some(gpu) = Gpu::get() else { return };
        let slot = State {
            opaque: true,
            ..State::default()
        }
        .acquire(&gpu.device)
        .unwrap();
        let shader = Kernel::new(&gpu.device, ALBEDO).unwrap();
        let ids = [36u32, 51, 64, 97, 98, 220, 274, 321, 325, 359, 67, 278, 216, 58, 321];
        let count = ids.len() as u32;
        let mut bytes = vec![0u8; 116 * ids.len()];
        for (i, id) in ids.into_iter().enumerate() {
            for (off, word) in [(0, id << 22), (52, 41), (60, u32::from(i + 1 == ids.len())), (64, 4)] {
                let at = i * 116 + off;
                bytes[at..at + 4].copy_from_slice(&word.to_le_bytes());
            }
        }
        let src = rays::own_buffer(&gpu.device, bytes.len() as u64).unwrap();
        gpu.write_buffer(&src, 0, &bytes);
        let lists = rays::own_buffer(&gpu.device, 16).unwrap();
        let format = DXGI_FORMAT_R8G8B8A8_UNORM;
        let mirror = 16 | 64 | 512;
        for (width, flags, slot_number) in [(32, 16, 41u32), (33, 16, 41), (32, mirror, 41), (33, mirror, 41), (32, mirror, 42)] {
            gpu.write_buffer(&lists, 4, &slot_number.to_le_bytes());
            let size = [width, 16];
            let t = passes::texture(&gpu.device, size, format).unwrap();
            let upload = rays::own_buffer(&gpu.device, 256 * 16).unwrap();
            let mut rows = vec![0; 256 * 16];
            for y in 0..16 {
                for x in 0..width as usize {
                    let at = y * 256 + x * 4;
                    rows[at..at + 4].copy_from_slice(if x < 16 { &[64, 64, 200, 255] } else { &[192, 128, 100, 255] });
                }
            }
            gpu.write_buffer(&upload, 0, &rows);
            gpu.copy_rows(&t, &upload, format, size, 256, true);
            let images = Images::synthetic(&gpu.device, 41, &t);
            gpu.run(|list| {
                // SAFETY: synthetic records, valid root addresses and private heap through the fence.
                unsafe {
                    slot.kernels[0].set(list, &slot, [count, flags, 42, 0]);
                    list.SetComputeRootShaderResourceView(2, src.GetGPUVirtualAddress());
                    list.Dispatch(1, 1, 1);
                    shader.set(list, &slot, [count, 0, 16, 0]);
                    list.SetComputeRootShaderResourceView(2, lists.GetGPUVirtualAddress());
                    images.bind(list);
                    list.Dispatch(1, 1, 1);
                }
                rays::barrier(list);
            });
            let data = gpu.read_buffer(&slot.data, MEASURED as u64, 16 * u64::from(count));
            for (i, row) in data.chunks_exact(16).enumerate() {
                let w = |at: usize| u32::from_le_bytes(row[at * 4..at * 4 + 4].try_into().unwrap());
                let matched = width <= 32 && slot_number == 41;
                if flags & 64 != 0 && (i == 10 || (i == 11 && !matched)) {
                    assert_eq!(w(0), 0x40000000 | ids[i]);
                } else if matched && (i < 10 || (i == 11 && flags & 512 != 0)) {
                    let tag = if i == 11 { 0x60000000 } else { 0x80000000 | width << 16 | 16 << 10 };
                    assert_eq!(w(0), tag | ids[i]);
                    for (j, want) in [128., 96., 150.].into_iter().enumerate() {
                        assert!((f32::from_bits(w(j + 1)) - want / 255.).abs() < 1e-5);
                    }
                } else {
                    assert_eq!(w(0), 0, "record {i}");
                }
            }
        }
        assert!(gpu.complaints().is_empty());
    }

    #[test]
    #[ignore = "needs a Native tabled pack with hardware rays"]
    fn material_and_sun_views_match_native_pack() {
        use crate::render::{
            pack::{Pack, tests::real},
            rootsig,
        };
        let pack = Pack::open(&real()).unwrap();
        // The Native guide pass keeps an RGBA8 fifth target.
        assert_eq!(rr::SURFACES[4], DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32);
        let trace = pack.find(vipt::TRACE, Stage::Compute).unwrap();
        let trace = rootsig::build(&[(Stage::Compute, trace.bindings.as_ref())], false).unwrap();
        let t = &trace.plan.stages[0];
        assert!(view(t, 0, 19, 11).is_some());
        assert!(view(t, 1, 19, 11).is_none());
        assert_eq!(
            t.structures.iter().map(|s| (s.register, s.slot, s.entry)).collect::<Vec<_>>(),
            [(248, 1, 1), (249, 1, 3), (250, 1, 6)]
        );
        for hash in [GATHER_A, GATHER_B] {
            let input = pack.find(hash, Stage::Compute).unwrap();
            let input = rootsig::build(&[(Stage::Compute, input.bindings.as_ref())], false).unwrap();
            assert!(
                input.plan.stages[0]
                    .raw_srvs
                    .iter()
                    .any(|r| (r.slot, r.entry) == (0, 23) && r.max_bytes >= 8)
            );
        }
        let material = pack.find(MATERIALS, Stage::Compute).unwrap();
        let material = rootsig::build(&[(Stage::Compute, material.bindings.as_ref())], false).unwrap();
        let m = &material.plan.stages[0];
        assert!(view(m, 0, 81, 11).is_some());
        assert!(view(m, 0, 81, 2).is_none());
        let light = pack.find(SUN, Stage::Compute).unwrap();
        let light = rootsig::build(&[(Stage::Compute, light.bindings.as_ref())], false).unwrap();
        let l = &light.plan.stages[0];
        assert!(view(l, 0, 20, 11).is_some());
        assert!(view(l, 0, 83, 1).is_some());
        assert!(view(l, 0, 83, 2).is_none());
        assert!(l.raw_srvs.iter().any(|r| (r.slot, r.entry) == (1, 1) && r.max_bytes >= 328));
        assert!(l.raw_srvs.iter().any(|r| (r.slot, r.entry) == (0, 26) && r.max_bytes >= 184));
        assert!(l.cbvs.iter().any(|c| (c.slot, c.entry) == (1, 15)));
    }

    #[test]
    fn witness_rejects_bad_projection_stale_geometry_and_changed_neighbours() {
        let mut w = [0; PROOF / 4];
        for i in [2, 7, 14, 15, 16, 17, 19, 47, 52, 53, 54, 55, 56, 57] {
            w[i] = 1;
        }
        for i in [3, 6, 30, 31, 42, 46, 50, 51] {
            w[i] = 1f32.to_bits();
        }
        w[8] = std::f32::consts::PI.to_bits();
        w[43] = 1;
        w[20..24].copy_from_slice(&[4, 4, 147, 1]);
        w[28] = (-2.0f32).to_bits();
        w[32..35].fill(0.05f32.to_bits());
        w[36] = 0.05f32.to_bits();
        w[48..50].fill(9);
        for (i, p) in w[64..].chunks_exact_mut(8).enumerate() {
            p[0] = (2 + i as u32 % 5) | ((2 + i as u32 / 5) << 16);
            p[4] = p[0];
            if i == 12 {
                p[5] = 0.05f32.to_bits();
            }
        }
        assert!(valid_witness(&w, &[]));
        let mut mirror = w;
        mirror[39] = 0x501;
        mirror[22] = 278;
        mirror[35] = 0x20000000 | 278;
        mirror[11] = 1f32.to_bits();
        let mut reflection = [0; SEGMENT_WORDS];
        reflection[..4].copy_from_slice(&[1, 278, mirror[35], 1]);
        reflection[4..7].copy_from_slice(&w[32..35]);
        for i in [8, 11, 15, 23] {
            reflection[i] = 1f32.to_bits();
        }
        reflection[12] = w[36];
        reflection[28] = w[36];
        reflection[31] = 5;
        reflection[34] = (-1f32).to_bits();
        reflection[38] = reflection[34];
        reflection[39] = 1;
        assert!(valid_witness(&mirror, &reflection));
        for (word, bad) in [(7, 0.4f32.to_bits()), (8, 0), (12, 0), (23, 0), (28, 0), (34, 0), (35, 1)] {
            let mut other = reflection;
            other[word] = bad;
            assert!(!valid_witness(&mirror, &other), "reflection word {word}");
        }

        let mut colored = w;
        colored[22] = 98;
        colored[35] = 0x8804_1000 | 98;
        colored[32] = 0.25f32.to_bits();
        colored[36] = 0.25f32.to_bits();
        assert!(valid_witness(&colored, &[]));
        for (word, bad) in [
            (35, 0),
            (35, 0x8804_1000 | 36),
            (35, 0x8821_1000 | 98),
            (32, f32::NAN.to_bits()),
            (32, 0),
        ] {
            let mut other = colored;
            other[word] = bad;
            assert!(!valid_witness(&other, &[]));
        }
        for (index, value) in [
            (53, 0),
            (54, 0),
            (55, 0),
            (35, 1),
            (43, 0),
            (50, 0),
            (51, 0.5f32.to_bits()),
            (28, 0),
            (31, 0),
            (46, f32::NAN.to_bits()),
            (7, 0),
            (18, 1),
            (52, 0),
            (56, 0),
            (24, 1),
            (25, 1),
            (27, 1),
            (22, 2),
            (36, 0),
            (40, 1f32.to_bits()),
            (69, 1f32.to_bits()),
        ] {
            let mut bad = w;
            bad[index] = value;
            assert!(!valid_witness(&bad, &[]), "word {index}");
        }
    }

    #[test]
    fn a_path_control_retains_the_first_hit_and_checks_the_second_segment() {
        let mut w = [0; PROOF / 4];
        for i in [7, 14, 15, 17, 19, 23, 43, 47, 52, 53, 54, 55, 56, 57] {
            w[i] = 1;
        }
        w[2] = 2;
        for i in [3, 6, 30, 31, 42, 46, 50, 51] {
            w[i] = 1f32.to_bits();
        }
        w[8] = std::f32::consts::PI.to_bits();
        w[20..23].copy_from_slice(&[4, 4, 147]);
        w[28] = 2f32.to_bits();
        w[32..35].fill(0.05f32.to_bits());
        w[39] = 2;
        w[48..50].fill(9);
        for (i, p) in w[64..].chunks_exact_mut(8).enumerate() {
            p[0] = (2 + i as u32 % 5) | ((2 + i as u32 / 5) << 16);
            p[4] = p[0];
            if i == 12 {
                p[5] = 0.015f32.to_bits();
            }
        }
        let mut b = [0; PATH_BYTES / 4];
        b[0] = 2;
        b[1] = 98;
        b[3] = 0x80010400 | 98;
        for i in [6, 7, 39, 53, 54] {
            b[i] = 1;
        }
        b[10..16].copy_from_slice(&[2., 0.6, -0.8, 0., 0.6, -1.].map(f32::to_bits));
        b[16..20].copy_from_slice(&[0.5, 0.5, 0.5, 0.6].map(f32::to_bits));
        b[20..24].copy_from_slice(&[0.8, 0., 0.6, 0.28].map(f32::to_bits));
        b[24] = 0.015f32.to_bits();
        b[32..35].copy_from_slice(&[1.6, 0., 1.212].map(f32::to_bits));
        b[36] = 0.3f32.to_bits();
        assert!(valid_witness(&w, &b)); // a shadowed first hit is allowed
        assert!(!valid_witness(&w, &[]));
        // A shadowed middle hit propagates reflectance, but no direct
        // radiance. Check a third, sunlit hit and an unused fourth slot.
        let mut long = w;
        long[39] = 3;
        let mut chain = [0; 3 * SEGMENT_WORDS];
        chain[..SEGMENT_WORDS].copy_from_slice(&b);
        for i in [24, 36, 39, 53, 54] {
            chain[i] = 0;
        }
        let third = &mut chain[SEGMENT_WORDS..2 * SEGMENT_WORDS];
        third[0] = 3;
        third[1] = 325;
        third[2] = 1;
        third[3] = 0x80010400 | 325;
        third[10..16].copy_from_slice(&[1., 1., 0., 0., 1., -1.].map(f32::to_bits));
        third[16..20].copy_from_slice(&[0.5, 0.5, 0.5, 0.28].map(f32::to_bits));
        third[20..24].copy_from_slice(&[-0.8, 0., -0.6, 0.6].map(f32::to_bits));
        third[24] = 0.0125f32.to_bits();
        third[28..31].copy_from_slice(&b[32..35]);
        third[32..35].copy_from_slice(&[0.7904, 0., 0.6192].map(f32::to_bits));
        third[36] = 0.5f32.to_bits();
        for i in [39, 53, 54] {
            third[i] = 1;
        }
        long[64 + 12 * 8 + 5] = third[24];
        assert!(valid_witness(&long, &chain));
        assert!(!valid_witness(&long, &chain[..SEGMENT_WORDS]));
        for (i, bad) in [(0, 4), (24, 0.025f32.to_bits()), (28, 0), (39, 0)] {
            let mut other = chain;
            other[SEGMENT_WORDS + i] = bad;
            assert!(!valid_witness(&long, &other));
        }
        for (i, bad) in [
            (0, 0),
            (1, 147),
            (2, 2),
            (4, 1),
            (6, u32::MAX),
            (10, 0),
            (11, 0),
            (15, 1f32.to_bits()),
            (16, 0),
            (19, 0),
            (20, f32::NAN.to_bits()),
            (23, 0),
            (24, 0.3f32.to_bits()),
            (27, 1),
            (32, 0),
            (36, 0),
            (39, 0),
            (54, 0),
        ] {
            let mut other = b;
            other[i] = bad;
            assert!(!valid_witness(&w, &other), "path word {i}");
        }
        // Both light terms may coexist. Dropping the first from its
        // reference must not turn it into additional second-hit energy.
        b[27] = 1;
        w[16] = 1;
        w[36] = 0.05f32.to_bits();
        w[64 + 12 * 8 + 1] = 0.05f32.to_bits();
        w[64 + 12 * 8 + 5] = 0.065f32.to_bits();
        assert!(valid_witness(&w, &b));
        b[24] = 0.065f32.to_bits();
        assert!(!valid_witness(&w, &b));
    }

    #[test]
    fn depth_requires_opaque_and_a_bounded_opt_in() {
        for v in [
            None,
            Some(""),
            Some("0"),
            Some("1"),
            Some("9"),
            Some("99"),
            Some("-1"),
            Some("auto"),
        ] {
            assert_eq!(continuations(true, v), 0);
        }
        for d in 2..=MAX_DEPTH {
            let input = d.to_string();
            assert_eq!(continuations(false, Some(&input)), 0);
            assert_eq!(continuations(true, Some(&input)), d - 1);
        }
    }

    #[test]
    fn optional_measurements_are_spaced_and_bounded() {
        let mut writer = Writer::default();
        assert!(writer.due(12));
        writer.next = 252;
        assert!(!writer.due(251));
        assert!(writer.due(252));
        writer.count = Writer::LIMIT;
        assert!(!writer.due(10000));
    }
}

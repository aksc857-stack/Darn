//! Experimental diffuse paths for Native DLSS-RR. The private trace
//! and resolve run on the same list as NGX. Only an explicit witness
//! requests a readback. See secondary.rs for producer ordering.
use super::*;
#[path = "vipt_temporal.rs"]
pub(in crate::render) mod temporal;
use crate::render::{
    desc::Stage,
    passes::{self, Is, plain, texture, turn},
    rays,
};

const TRACE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_TRACE.dxil"));
const RESOLVE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_RESOLVE.dxil"));
const FLOAT: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;
const SLOTS: usize = 4;

// Keep the low-cost shader as a separate PSO. A runtime branch inside
// the multi-sample kernel would still change the one-sample register cost.
fn screen_samples(value: Option<&str>) -> u32 {
    match value {
        Some("2") => 2,
        Some("4") => 4,
        _ => 1,
    }
}

fn samples() -> u32 {
    static COUNT: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *COUNT.get_or_init(|| {
        let n = screen_samples(std::env::var("DARNER_VIPT_SAMPLES").ok().as_deref());
        tracing::info!("VIPT diffuse screen samples on rough surfaces: {n}");
        n
    })
}

pub(super) fn requested() -> bool {
    std::env::var_os("DARNER_VIPT").as_deref() == Some(std::ffi::OsStr::new("1"))
}

#[derive(Clone, Copy)]
pub(super) struct Scenes {
    frame: u64,
    addresses: [u64; 2],
    allocations: [u64; 2],
}

impl Scenes {
    fn current(self, frame: u64, allocations: [u64; 2]) -> bool {
        self.frame == frame && !allocations.contains(&0) && self.allocations == allocations
    }
}

fn allocation(r: &Renderer, addresses: [u64; 2]) -> [u64; 2] {
    addresses.map(|a| r.rays.at(a).and_then(|(_, b)| b).map_or(0, |b| if b.instances > 0 { b.allocation } else { 0 }))
}

// The space counter advances when allocations retire. A draw can
// precede its increment. Only the direct queue can prove that the exact
// inputs were produced again between two adjacent RR submissions.
#[derive(Clone, Copy, PartialEq)]
pub(in crate::render) enum Input {
    Surfaces(u32, [u32; 3]),
    Camera(u32, [u32; 2], rr::View),
}

pub(crate) struct Mark {
    frame: u64,
    what: Event,
}

enum Event {
    Wrote(Input),
    Resolve { surfaces: Option<Input>, camera: Option<Input> },
}

#[derive(Default)]
pub(crate) struct Window {
    prior: Option<u64>,
    surfaces: Option<Input>,
    camera: Option<Input>,
}

impl Mark {
    pub(crate) fn queued(&self, window: &mut Window) -> bool {
        match self.what {
            Event::Wrote(input) => {
                let current = window.prior.is_some_and(|last| last == self.frame || last.checked_add(1) == Some(self.frame));
                // Even an out-of-window write supersedes the earlier contents.
                match input {
                    Input::Surfaces(..) => window.surfaces = current.then_some(input),
                    Input::Camera(..) => window.camera = current.then_some(input),
                }
                true
            }
            Event::Resolve { surfaces, camera } => {
                let old = std::mem::replace(
                    window,
                    Window {
                        prior: Some(self.frame),
                        ..Window::default()
                    },
                );
                (surfaces.is_none() && camera.is_none())
                    || (old.prior.and_then(|n| n.checked_add(1)) == Some(self.frame)
                        && (surfaces.is_none() || old.surfaces == surfaces)
                        && (camera.is_none() || old.camera == camera))
            }
        }
    }
}

// RR and the trace dispatch can be recorded by different workers.
// Publish only once the trace list has also registered its private slot.
// Waiting here protects camera selection as well as the later scene claim.
#[derive(Default)]
struct Arrival {
    frame: Option<u64>,
    armed: bool,
    parallel: bool,
    scene: Option<Scenes>,
}

impl Arrival {
    fn pending(&self, frame: u64) -> bool {
        self.armed && self.frame.and_then(|n| n.checked_add(1)) == Some(frame)
    }
}

#[derive(Default)]
struct SceneFeed {
    latest: Mutex<Arrival>,
    changed: std::sync::Condvar,
}

impl SceneFeed {
    fn publish(&self, frame: u64, scene: Option<Scenes>) {
        let mut latest = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        if latest.frame.is_some_and(|seen| seen > frame) {
            return;
        }
        let scene = scene.filter(|s| s.frame == frame && !s.allocations.contains(&0));
        let parallel = latest.parallel && latest.pending(frame) && scene.is_some();
        *latest = Arrival {
            frame: Some(frame),
            parallel,
            armed: scene.is_some(),
            scene,
        };

        self.changed.notify_all();
    }

    fn wait(&self, frame: u64) -> bool {
        let guard = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        // Only a valid trace in the immediately preceding frame can arm
        // this wait. It releases the feed mutex and never waits on the GPU.
        if !guard.pending(frame) {
            return false;
        }

        // Only a producer which previously woke this waiter for an
        // adjacent frame can use the longer budget. Never wait on a fence.
        let limit = if guard.parallel { 16 } else { 4 };
        let (mut ready, timeout) = self
            .changed
            .wait_timeout_while(guard, std::time::Duration::from_millis(limit), |s| s.pending(frame))
            .unwrap_or_else(|e| e.into_inner());

        // If the producer cannot run yet (even on this same thread), let
        // the normal missing-input path run. Never wait twice on one gap.
        if timeout.timed_out() && ready.pending(frame) {
            ready.armed = false;
            ready.parallel = false;
        } else if ready.frame == Some(frame) && ready.armed {
            // The producer published while this worker had released the mutex.
            ready.parallel = true;
        }
        true
    }

    fn take(&self, frame: u64) -> Option<Scenes> {
        let mut latest = self.latest.lock().unwrap_or_else(|e| e.into_inner());
        if latest.frame != Some(frame) {
            return None;
        }
        latest.scene.take()
    }
}

pub(in crate::render) struct Lighting {
    pub(super) secondary: Option<Mutex<secondary::State>>,
    scenes: SceneFeed,
    pool: Mutex<Vec<Arc<Mutex<Slot>>>>,
    disabled: AtomicBool,
    reasons: AtomicU64,
    counts: Mutex<[u32; 13]>,
    made: AtomicU64,
    exercise: bool,
}

impl Lighting {
    pub(super) fn enabled() -> Option<Box<Self>> {
        requested().then(|| {
            let exercise = std::env::var_os("DARNER_VIPT_TEST_RESET").as_deref() == Some(std::ffi::OsStr::new("1"));
            tracing::info!("VIPT lighting: requested, requires current near TLAS and RR, reset test={exercise}");
            Box::new(Self {
                secondary: secondary::State::enabled(),
                scenes: SceneFeed::default(),
                pool: Mutex::default(),
                disabled: AtomicBool::new(false),
                reasons: AtomicU64::new(0),
                counts: Mutex::default(),
                made: AtomicU64::new(0),
                exercise,
            })
        })
    }

    pub(super) fn observe(&self, r: &Renderer, pair: usize, input: Input) {
        if self.secondary.is_some() {
            r.lists.picture_mark(
                pair,
                Mark {
                    frame: r.space.frames(),
                    what: Event::Wrote(input),
                },
            );
        }
    }

    pub(super) fn capture(r: &Renderer, frame: u64, plan: &Plan, set: &Set) -> Option<Scenes> {
        let [stage] = &plan.stages[..] else { return None };
        if stage.stage != Stage::Compute || !r.rays.on() {
            return None;
        }
        let (addresses, _) = vipt::near(&stage.structures, set, r.rays.nothing, |address| {
            Some(r.rays.at(address)?.1?.instances)
        })?;
        Some(Scenes {
            frame,
            addresses,
            allocations: allocation(r, addresses),
        })
    }

    pub(super) fn publish(&self, frame: u64, scene: Option<Scenes>) {
        self.scenes.publish(frame, scene);
    }

    pub(in crate::render) fn before_rr(&self, frame: u64) {
        if self.secondary.is_some() && !self.disabled.load(Relaxed) {
            self.scenes.wait(frame);
        }
    }

    fn stock(&self, reason: u32, why: &str, frame: u64) -> Option<Output> {
        if reason == 5 || reason == 7 {
            self.counts.lock().unwrap_or_else(|e| e.into_inner())[if reason == 5 { 10 } else { 11 }] += 1;
        }
        if self.reasons.fetch_or(1 << reason, Relaxed) & (1 << reason) == 0 {
            tracing::info!("VIPT lighting: stock frame={frame} reason={why}");
        }
        None
    }

    pub(in crate::render) fn refused(&self) {
        self.disabled.store(true, Relaxed);
        tracing::warn!("VIPT lighting: RR refused private inputs, restoring stock");
    }

    pub(in crate::render) fn accepted(&self, frame: u64, render: [u32; 2], reset: bool) {
        let n = self.made.fetch_add(1, Relaxed) + 1;
        if n == 1 || n % 300 == 0 || (reset && self.exercise) {
            tracing::info!(
                "VIPT lighting: RR accepted PT color, diffuse, specular, normal/roughness and specular hit distance; frame={frame} size={render:?} count={n} reset={reset}"
            );
        }
    }

    // Only the pool and an in-flight allocator pair can own a slot.
    fn acquire(&self, device: &ID3D12Device, size: [u32; 2]) -> Result<Option<Arc<Mutex<Slot>>>, String> {
        let mut pool = self.pool.lock().unwrap_or_else(|e| e.into_inner());
        pool.retain(|slot| Arc::strong_count(slot) > 1 || slot.lock().unwrap_or_else(|e| e.into_inner()).size == size);
        if let Some(slot) = pool.iter().find(|s| Arc::strong_count(s) == 1) {
            return Ok(Some(slot.clone()));
        }
        if pool.len() == SLOTS {
            return Ok(None);
        }
        let (reflections, weighted) = self.secondary.as_ref().map_or((false, false), |s| {
            let state = s.lock().unwrap_or_else(|e| e.into_inner());
            (state.reflections(), state.weighted())
        });
        let slot = Arc::new(Mutex::new(Slot::new(device, size, self.secondary.is_some(), reflections, weighted)?));
        pool.push(slot.clone());
        Ok(Some(slot))
    }

    #[allow(clippy::too_many_arguments)]
    pub(in crate::render) fn render(
        &self,
        r: &Renderer,
        list: &ID3D12GraphicsCommandList7,
        pair: usize,
        found: &rr::Found,
        guides: &rr::Guides,
        color: &Tex,
        depth: &Tex,
        clean: Option<&ID3D12Resource>,
        size: [u32; 2],
        frame: u64,
        exposure: f32,
        reset: bool,
        history: temporal::Request<'_>,
    ) -> Option<Output> {
        if self.disabled.load(Relaxed) {
            return None;
        }
        let scene = self.scenes.take(frame);
        let missing = found.missing(frame, size);
        // If a recording stamp differs, the upload gate must stay closed
        // until submission confirms new draws of those same resources.
        let ordered = self.secondary.is_some()
            && r.lists.picture_mark(
                pair,
                Mark {
                    frame,
                    what: Event::Resolve {
                        surfaces: (missing & 2 != 0).then(|| Input::Surfaces(depth.id, found.surfaces.each_ref().map(|t| t.id))),
                        camera: (missing & 1 != 0).then_some(Input::Camera(depth.id, size, found.view)),
                    },
                },
            );
        let valid = scene.is_some_and(|s| s.current(frame, allocation(r, s.addresses)));
        let simulated = self.exercise && frame % 240 < 60;
        {
            let mut c = self.counts.lock().unwrap_or_else(|e| e.into_inner());
            c[0] += 1;
            c[1] += u32::from(scene.is_none());
            c[2] += u32::from(scene.is_some_and(|s| s.frame != frame));
            c[3] += u32::from(scene.is_some_and(|s| s.frame == frame && !valid));
            for i in 0..5 {
                c[4 + i] += (missing >> i) & 1;
            }
            c[9] += u32::from(reset || simulated);
            if c[0] % 300 == 0 {
                tracing::info!(
                    "VIPT lighting: frame={frame} accepted={} counts [RR, absent, old, reallocated, camera, surfaces, mirrored, glass, water, reset, busy, race, submitted]={:?}",
                    self.made.load(Relaxed),
                    *c
                );
            }
        }
        if reset || simulated {
            return self.stock(0, "reset", frame);
        }
        let Some(scene) = scene.filter(|_| valid) else {
            return self.stock(1, "no current pair of built near scenes", frame);
        };
        // Only camera and opaque MRTs are required for our secondary rays.
        // The guide textures are generated anew on *this* list. A stale
        // mirror/overlay descriptor must never supply a PT hit distance.
        if missing & 3 != 0 && (!ordered || (missing & 1 != 0 && !found.exact)) {
            return self.stock(2, "incomplete current RR inputs", frame);
        }
        let exposure = if exposure == 0.0 { 1.0 } else { exposure };
        let fits = |t: &Tex| [t.title.width as u32, t.title.height] == size && t.title.samples <= 1;
        if size.contains(&0) || !fits(depth) || !fits(color) || !exposure.is_finite() || exposure <= 0.0 {
            return self.stock(3, "size or exposure", frame);
        }
        let format = |t: &Tex| t.view_format(0, false, 0).map(|f| plain(DXGI_FORMAT(f as i32)));
        let picture = match clean {
            Some(tex) => (tex, FLOAT),
            None => (&color.resource, format(color)?),
        };
        let face = &found.surfaces[1];
        if face.view_format(28, false, 0) != Some(28) {
            return self.stock(4, "opaque surface format", frame);
        }
        let reads = [
            Some(picture),
            Some((&depth.resource, format(depth)?)),
            Some((&guides[0], FLOAT)),
            Some((&guides[1], FLOAT)),
            Some((&guides[2], FLOAT)),
            Some((&guides[3], rr::FORMATS[3])),
            Some((&face.resource, DXGI_FORMAT_R8G8B8A8_UNORM)),
        ];
        let keep = match self.acquire(&r.device, size) {
            Ok(Some(s)) => s,
            Ok(None) => return self.stock(5, "all slots in flight", frame),
            Err(why) => {
                self.disabled.store(true, Relaxed);
                return self.stock(6, &why, frame);
            }
        };
        if !scene.current(r.space.frames(), allocation(r, scene.addresses)) || !r.lists.retain_light(pair, keep.clone()) {
            return self.stock(7, "frame or allocation changed before recording", frame);
        }
        let sample = if let Some(state) = &self.secondary {
            let capture = state.lock().unwrap_or_else(|e| e.into_inner()).take(r, frame, scene.addresses, pair, found.view.eye);
            let Some(s) = capture else {
                return self.stock(8, "missing or changed secondary inputs", frame);
            };
            Some(s)
        } else {
            None
        };
        let mut slot = keep.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = &sample && let Err(why) = slot.prepare_secondary(&r.device, s.verify()) {
            self.disabled.store(true, Relaxed);
            return self.stock(6, &why, frame);
        }
        let mut words = found.lighting_words(size, frame as u32, exposure);
        words[15] = u32::from(missing == 0);
        clock::part("VIPT trace");
        // Order inline reads after the AS writes that fed this picture.
        rays::barrier(list);
        self.counts.lock().unwrap_or_else(|e| e.into_inner())[12] += 1;
        let f0 = &found.surfaces[2];
        let head_on = (slot.reflections && fits(f0) && f0.view_format(28, false, 0) == Some(28)
            && f0.id != face.id && f0.id != color.id && f0.id != depth.id)
            .then_some((&f0.resource, DXGI_FORMAT_R8G8B8A8_UNORM));
        if head_on.is_some() && sample.as_ref().is_some_and(|s| s.params[3] >> 5 == 5) {
            words[15] |= secondary::refinements();
        }
        let temporal = sample.as_ref().and_then(|s| match history.prepare(&r.device, found, &mut slot, s, &words) {
            Ok(active) => active,
            Err(why) => {
                if frame % 300 == 0 {
                    tracing::warn!("VIPT temporal: retaining current screen light: {why}");
                }
                None
            }
        });
        Some(slot.record(&r.device, list, &words, reads, scene.addresses, sample, head_on, temporal))
    }
}

pub(in crate::render) struct Output {
    pub(in crate::render) secondary: Option<secondary::Sample>,
    pub(in crate::render) color: ID3D12Resource,
    pub(in crate::render) guides: rr::Guides,
}

pub(crate) struct Slot {
    history: Option<Box<temporal::History>>,
    reflections: bool,
    weighted: bool,
    control: Option<Control>,
    size: [u32; 2],
    trace: passes::Pass,
    resolve: passes::Pass,
    samples: [ID3D12Resource; 2],
    result: Output,
}

impl Slot {
    fn new(device: &ID3D12Device, size: [u32; 2], secondary: bool, reflections: bool, weighted: bool) -> Result<Self, String> {
        const LOCAL_SUN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_LOCAL_SUN.dxil"));
        let trace = if secondary {
            const HIT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_SECOND_TRACE.dxil"));
            const FOUR: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_FOUR_TRACE.dxil"));
            const MIRROR: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_MIRROR_TRACE.dxil"));
            const WIDE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_MIRROR_FOUR.dxil"));
            let code = match (reflections, samples() > 1) {
                (true, true) if weighted => include_bytes!(concat!(env!("OUT_DIR"), "/vipt_WEIGHTED_FOUR.dxil")).as_slice(),
                (true, false) if weighted => include_bytes!(concat!(env!("OUT_DIR"), "/vipt_WEIGHTED_TRACE.dxil")).as_slice(),
                (true, true) => WIDE,
                (true, false) => MIRROR,
                (false, true) => FOUR,
                (false, false) => HIT,
            };
            passes::Pass::with_buffers(device, code, 24, 7, 2, [3, 2])?
        } else {
            passes::Pass::with_buffers(device, TRACE, 20, 7, 2, [2, 0])?
        };
        let rgba = || texture(device, size, FLOAT);
        Ok(Self {
            reflections,
            weighted,
            control: None,
            history: None,
            size,
            trace,
            resolve: passes::Pass::new(device, if secondary { LOCAL_SUN } else { RESOLVE }, 20, 9, 5)?,
            samples: [rgba()?, rgba()?],
            result: Output {
                secondary: None,
                color: rgba()?,
                guides: [rgba()?, rgba()?, rgba()?, texture(device, size, rr::FORMATS[3])?],
            },
        })
    }

    fn prepare_secondary(&mut self, device: &ID3D12Device, verify: bool) -> Result<(), String> {
        if verify && self.control.is_none() {
            self.control = Some(Control::new(device, self.reflections, self.weighted)?);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn record(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList7,
        words: &[u32; 20],
        reads: [Option<passes::Seen<'_>>; 7],
        scenes: [u64; 2],
        sample: Option<secondary::Sample>,
        head_on: Option<passes::Seen<'_>>,
        temporal: Option<temporal::Frame<'_>>,
    ) -> Output {
        let groups = self.size.map(|n| n.div_ceil(8));
        let [a, b] = &self.samples;
        let rays = [(a, FLOAT), (b, FLOAT)];
        let [diff, spec, norm, hit] = &self.result.guides;
        let writes = [(&self.result.color, FLOAT), (diff, FLOAT), (spec, FLOAT), (norm, FLOAT), (hit, rr::FORMATS[3])];
        for &(t, _) in reads.iter().flatten() {
            turn(list, t, Is::Home, Is::Read)
        }
        for (t, _) in rays {
            turn(list, t, Is::Home, Is::Written)
        }
        if let Some(s) = &sample {
            let p = match &mut self.control {
                Some(control) if s.verify() => &mut control.trace,
                _ => &mut self.trace,
            };
            let mut params = [0; 24];
            params[..20].copy_from_slice(words);
            params[20..].copy_from_slice(&s.params);
            // Only the trace sees bit 1. Resolve still reads the original
            // distance-guide flag from words[15], including in the control.
            if samples() == 2 {
                params[15] |= 2;
            }
            let [gate, data, pool] = s.buffers;
            // The trace variant reads the same opaque F0 source as guides.
            // Keep the distance SRV and all other inputs intact for resolve.
            let mut trace_reads = reads;
            if self.reflections {
                if let Some((tex, _)) = head_on {
                    turn(list, tex, Is::Home, Is::Read);
                    trace_reads[5] = head_on;
                } else if params[23] >> 5 == 5 {
                    params[23] = (params[23] & 31) | (4 << 5);
                }
            }
            p.run_with(device, list, &params, &trace_reads, &rays, &[scenes[0], scenes[1], gate, data, pool], groups);
            if let Some((tex, _)) = head_on {
                turn(list, tex, Is::Read, Is::Home);
            }
            if s.verify() { rays::barrier(list); }
        } else {
            self.trace.run_with(device, list, words, &reads, &rays, &scenes, groups);
        }
        for (t, _) in rays {
            turn(list, t, Is::Written, Is::Read)
        }
        for (t, _) in writes {
            turn(list, t, Is::Home, Is::Written)
        }
        let mut all = [None; 9];
        all[..7].copy_from_slice(&reads);
        all[7] = Some(rays[0]);
        all[8] = Some(rays[1]);
        clock::part("VIPT resolve");
        let proof = self.control.as_mut().zip(sample.as_ref().filter(|s| s.verify()));
        if let (Some(t), Some(h), Some(s)) = (temporal, self.history.as_mut(), sample.as_ref()) {
            h.run(device, list, t, &all, &writes, &s.buffers[..2], groups, proof);
        } else {
            self.resolve.run(device, list, words, &all, &writes, groups);
            if let Some((control, s)) = proof {
                control.measure(device, list, words, &all, &writes, s, None);
            } else {
                for (t, _) in writes {
                    turn(list, t, Is::Written, Is::Home)
                }
            }
        }
        for &(t, _) in all.iter().flatten() {
            turn(list, t, Is::Read, Is::Home)
        }
        Output {
            secondary: sample,
            color: self.result.color.clone(),
            guides: self.result.guides.clone(),
        }
    }
}

/// Diagnostic only. Check the impact of one ray and the four guides in
/// a 5×5 region. For longer paths, additional groups compare all affected
/// pixels up to MAX_COMPARE, keeping just the aggregate counts.
struct Control {
    trace: passes::Pass,
    resolve: passes::Pass,
    compare: passes::Pass,
    targets: [ID3D12Resource; 5],
}

impl Control {
    fn new(device: &ID3D12Device, reflections: bool, weighted: bool) -> Result<Self, String> {
        const MEASURE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_PROOF_TRACE.dxil"));
        const FOUR: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_FOUR_PROOF.dxil"));
        const CONTROL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_CONTROL.dxil"));
        const CHECK: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_WITNESS.dxil"));
        const MIRROR: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_MIRROR_PROOF.dxil"));
        const WIDE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_MIRROR_FOUR_PROOF.dxil"));
        let code = match (reflections, samples() > 1) {
            (true, true) if weighted => include_bytes!(concat!(env!("OUT_DIR"), "/vipt_WEIGHTED_FOUR_PROOF.dxil")).as_slice(),
            (true, false) if weighted => include_bytes!(concat!(env!("OUT_DIR"), "/vipt_WEIGHTED_PROOF.dxil")).as_slice(),
            (true, true) => WIDE,
            (true, false) => MIRROR,
            (false, true) => FOUR,
            (false, false) => MEASURE,
        };
        let rgba = || texture(device, [5, 5], FLOAT);
        Ok(Self {
            trace: passes::Pass::with_buffers(device, code, 24, 7, 2, [3, 2])?,
            resolve: passes::Pass::with_buffers(device, CONTROL, 20, 9, 5, [1, 1])?,
            compare: passes::Pass::with_buffers(device, CHECK, 1, 10, 0, [1, 1])?,
            targets: [rgba()?, rgba()?, rgba()?, rgba()?, texture(device, [5, 5], rr::FORMATS[3])?],
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn measure(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList7,
        words: &[u32],
        inputs: &[Option<passes::Seen<'_>>],
        result: &[passes::Seen<'_>; 5],
        sample: &secondary::Sample,
        temporal: Option<&mut passes::Pass>,
    ) {
        clock::part("VIPT single-ray control");
        let control: [_; 5] = std::array::from_fn(|i| (&self.targets[i], result[i].1));
        for (t, _) in control {
            turn(list, t, Is::Home, Is::Written);
        }
        let buffers = &sample.buffers[..2];
        let pixels = if (sample.params[3] >> 2) & 7 > 1 { secondary::MAX_COMPARE } else { 0 };
        temporal.unwrap_or(&mut self.resolve).run_with(device, list, words, inputs, &control, buffers, [1 + pixels.div_ceil(64), 1]);
        rays::barrier(list);
        let both: [_; 10] = std::array::from_fn(|i| Some(if i < 5 { result[i] } else { control[i - 5] }));
        for &(t, _) in both.iter().flatten() {
            turn(list, t, Is::Written, Is::Read);
        }
        self.compare.run_with(device, list, &[0], &both, &[], buffers, [1 + pixels.div_ceil(25), 1]);
        for &(t, _) in both.iter().flatten() {
            turn(list, t, Is::Read, Is::Home);
        }
        sample.copy(list);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sample_scene(frame: u64) -> Scenes {
        Scenes {
            frame,
            addresses: [0x1000, 0x2000],
            allocations: [3, 5],
        }
    }

    #[test]
    fn only_a_valid_adjacent_trace_arms_the_wait() {
        let feed = SceneFeed::default();
        assert!(!feed.wait(1));
        feed.publish(1, None);
        assert!(!feed.wait(2));
        feed.publish(
            2,
            Some(Scenes {
                allocations: [3, 0],
                ..sample_scene(2)
            }),
        );
        assert!(!feed.wait(3));
        feed.publish(3, Some(sample_scene(3)));
        assert!(!feed.wait(3));
        assert!(!feed.wait(5));
        assert!(feed.take(2).is_none());
        assert!(feed.take(3).unwrap().current(3, [3, 5]));
        assert!(feed.take(3).is_none());
        feed.publish(5, Some(sample_scene(4)));
        assert!(feed.take(5).is_none());
        assert!(!feed.wait(6));
    }

    #[test]
    fn same_thread_missing_producer_times_out_without_consuming_old_input() {
        let feed = SceneFeed::default();
        feed.publish(40, Some(sample_scene(40)));
        assert!(feed.wait(41));
        assert!(feed.take(41).is_none());
        assert!(!feed.wait(41));
        feed.publish(42, Some(sample_scene(42)));
        feed.publish(41, Some(sample_scene(41)));
        assert!(feed.take(41).is_none());
        assert!(feed.take(42).unwrap().current(42, [3, 5]));
    }

    #[test]
    fn longer_budget_requires_a_prior_signal_and_is_disarmed_after_a_gap() {
        let feed = SceneFeed::default();
        feed.publish(1, Some(sample_scene(1)));
        assert!(!feed.latest.lock().unwrap().parallel);
        // Model the state after a successful wake from another recorder.
        feed.latest.lock().unwrap().parallel = true;
        feed.publish(2, Some(sample_scene(2)));
        assert!(feed.latest.lock().unwrap().parallel);
        feed.publish(4, Some(sample_scene(4)));
        assert!(!feed.latest.lock().unwrap().parallel);
        feed.latest.lock().unwrap().parallel = true;
        feed.publish(5, None);
        assert!(!feed.latest.lock().unwrap().parallel);
        assert!(!feed.wait(6));
    }

    #[test]
    fn adjacent_trace_can_be_published_by_another_recorder() {
        let feed = SceneFeed::default();
        feed.publish(17, Some(sample_scene(17)));
        assert!(feed.take(17).is_some());
        std::thread::scope(|scope| {
            let other = scope.spawn(|| feed.publish(18, Some(sample_scene(18))));
            feed.wait(18);
            other.join().unwrap();
        });
        assert!(feed.take(18).unwrap().current(18, [3, 5]));
        assert!(feed.take(18).is_none());
    }

    #[test]
    fn only_a_new_opaque_draw_queued_between_adjacent_rr_calls_can_bridge_a_tick() {
        let mut window = Window::default();
        let draw = |frame| Mark {
            frame,
            what: Event::Wrote(Input::Surfaces(8, [1, 2, 3])),
        };
        let resolve = |frame, id| Mark {
            frame,
            what: Event::Resolve {
                surfaces: Some(Input::Surfaces(id, [1, 2, 3])),
                camera: None,
            },
        };
        draw(40).queued(&mut window);
        assert!(!resolve(41, 8).queued(&mut window)); // no preceding RR
        draw(41).queued(&mut window);
        assert!(resolve(42, 8).queued(&mut window));
        assert!(!resolve(43, 8).queued(&mut window)); // no re-use
        draw(43).queued(&mut window);
        assert!(!resolve(44, 7).queued(&mut window)); // wrong depth
        draw(44).queued(&mut window);
        assert!(!resolve(46, 8).queued(&mut window)); // gap
        draw(46).queued(&mut window);
        draw(45).queued(&mut window);
        assert!(!resolve(47, 8).queued(&mut window)); // stale write supersedes the valid one
        draw(47).queued(&mut window);
        let other = Mark { frame: 48, what: Event::Resolve { surfaces: Some(Input::Surfaces(8, [1, 2, 5])), camera: None } };
        assert!(!other.queued(&mut window));
    }

    #[test]
    fn only_the_two_supported_grids_select_extra_screen_rays() {
        for (value, n) in [(None, 1), (Some("1"), 1), (Some("2"), 2), (Some("3"), 1), (Some("4"), 4)] {
            assert_eq!(screen_samples(value), n);
        }
    }

    #[test]
    fn screen_footprint_and_secondary_terms_are_independent_before_rr() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let device = &gpu.device;
        let size = [9, 9];
        let upload = rays::own_buffer(device, 9 * 256).unwrap();
        let image = |fmt, pixel: &[u8], centre: &[u8], radius: usize, edge: bool| {
            let resource = texture(device, size, fmt).unwrap();
            let mut rows = vec![0; 9 * 256];
            for y in 0usize..9 {
                for x in 0usize..9 {
                    let at = y * 256 + x * pixel.len();
                    let active = if edge { x > 4 } else { x.abs_diff(4).max(y.abs_diff(4)) <= radius };
                    rows[at..at + pixel.len()].copy_from_slice(if active { centre } else { pixel });
                }
            }
            gpu.write_buffer(&upload, 0, &rows);
            gpu.copy_rows(&resource, &upload, fmt, size, 256, true);
            resource
        };
        let rgba = DXGI_FORMAT_R8G8B8A8_UNORM;
        let solid = |fmt, px: &[u8]| image(fmt, px, px, 0, false);
        let hdr = solid(rgba, &[255; 4]);
        let depth = solid(DXGI_FORMAT_R32_FLOAT, &1f32.to_le_bytes());
        let step = image(DXGI_FORMAT_R32_FLOAT, &1f32.to_le_bytes(), &0.5f32.to_le_bytes(), 0, true);
        let albedo = solid(rgba, &[255; 4]);
        let paint = image(rgba, &[255; 4], &[64, 128, 255, 255], 0, true);
        let n = solid(rgba, &[255, 0, 0, 255]);
        let f = solid(rgba, &[0, 255, 15, 128]);
        let mirror = solid(FLOAT, &[0; 8]);
        // Read the mathematical output before the UAV rounds to FP16.
        let targets = |i: usize| match i {
            0 => DXGI_FORMAT_R32G32B32A32_FLOAT,
            4 => rr::FORMATS[3],
            _ => FLOAT,
        };
        let out: [_; 5] = std::array::from_fn(|i| texture(device, size, targets(i)).unwrap());
        let writes: [_; 5] = std::array::from_fn(|i| (&out[i], targets(i)));
        let shader = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_LOCAL_SUN.dxil"));
        let mut resolve = passes::Pass::new(device, shader, 20, 9, 5).unwrap();
        let mut camera = [0; 20];
        camera[..4].copy_from_slice(&[9, 9, 0, 1f32.to_bits()]);
        camera[16] = 1f32.to_bits();
        // With a flat receiver the per-pixel denominator is exactly 25.
        // Include a bright impulse, coherent lights, depth and albedo
        // boundaries and a local term, which must not enter the footprint.
        for (case, red, kind, radius) in [
            ("single", 0x3a40u16, 0u16, 0),
            ("pair", 0x3640, 0, 0),
            ("bright", 0x4800, 0, 0),
            ("limited", 0x4800, 0, 0),
            ("detail", 0x3400, 0, 1),
            ("group", 0x3400, 0, 1),
            ("field", 0x3400, 0, 4),
            ("step", 0x3a40, 0, 0),
            ("paint", 0x3a40, 0, 0),
            ("local", 0x3800, 0xbc00, 0),
        ] {
            camera[15] = if matches!(case, "limited" | "detail") { 32 } else { 0 };
            let ray = image(FLOAT, &[0; 8], &[red, 0, 0, kind].map(u16::to_le_bytes).concat(), radius, false);
            let d = if case == "step" { &step } else { &depth };
            let a = if case == "paint" { &paint } else { &albedo };
            let reads = [
                Some((&hdr, rgba)),
                Some((d, DXGI_FORMAT_R32_FLOAT)),
                Some((a, rgba)),
                None,
                Some((&n, rgba)),
                None,
                Some((&f, rgba)),
                Some((&ray, FLOAT)),
                Some((&mirror, FLOAT)),
            ];
            gpu.run(|list| {
                for &(t, _) in reads.iter().flatten() {
                    turn(list, t, Is::Home, Is::Read);
                }
                for &(t, _) in &writes {
                    turn(list, t, Is::Home, Is::Written);
                }
                resolve.run(device, list, &camera, &reads, &writes, [2, 2]);
                for &(t, _) in &writes {
                    turn(list, t, Is::Written, Is::Home);
                }
                for &(t, _) in reads.iter().flatten() {
                    turn(list, t, Is::Read, Is::Home);
                }
            });
            gpu.copy_rows(&out[0], &upload, targets(0), size, 256, false);
            let bytes = gpu.read_buffer(&upload, 0, 9 * 256);
            let mut field = [[0f32; 9]; 9];
            for (y, row) in field.iter_mut().enumerate() {
                for (x, v) in row.iter_mut().enumerate() {
                    let at = y * 256 + x * 16;
                    *v = f32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) - 1.;
                    let dx = x.abs_diff(4);
                    let dy = y.abs_diff(4);
                    let centre = dx == 0 && dy == 0;
                    let nearby = dx.max(dy) <= 2;
                    let overlap = |k: usize| (4usize.saturating_sub(k)).min(3) as f32;
                    let expected = match case {
                        "local" => {
                            if centre {
                                0.5
                            } else {
                                0.
                            }
                        }
                        "field" => 0.25,
                        "group" | "detail" => 0.25 * overlap(dx) * overlap(dy) / 25.,
                        _ if !nearby => 0.,
                        "step" => {
                            if x > 4 {
                                0.
                            } else {
                                (25. / 32.) / ((7 - x) * 5) as f32
                            }
                        }
                        "paint" if x > 4 => (64. / 255.) / 32.,
                        "pair" => 1. / 64.,
                        "limited" => if centre { 8. / 25. } else { 0.4 / 25. },
                        "bright" => {
                            if centre {
                                8. / 25.
                            } else {
                                1. / 25.
                            }
                        }
                        _ => 1. / 32.,
                    };
                    assert!((*v - expected).abs() < 2e-6, "{case} {x} {y} {v} vs {expected}");
                }
            }
            eprintln!(
                "VIPT footprint {case}: centre {}, inner {}, corner {}, sum {}",
                field[4][4],
                field[4][3],
                field[2][2],
                field.iter().flatten().sum::<f32>()
            );
        }
        // The extra shiny-pixel guard changes amplitude only. A second
        // agreeing sample, a guide discontinuity or a miss retains detail.
        let spec = solid(rgba, &[255; 4]);
        let miss = solid(DXGI_FORMAT_R16_FLOAT, &0x4400u16.to_le_bytes());
        for (flag, radius, distance, expected) in [(0,0,0xbc00u16,0.5), (32,0,0xbc00,0.12), (32,1,0xbc00,0.5), (5,0,0xfbff,0.5)] {
            camera[15]=flag;
            let shine=image(FLOAT, &[0,0,0,distance].map(u16::to_le_bytes).concat(),
                &[0x3800,0x3400,0x3000,distance].map(u16::to_le_bytes).concat(),radius,false);
            let reads = [
                Some((&hdr, rgba)), Some((&depth, DXGI_FORMAT_R32_FLOAT)), Some((&albedo,rgba)), Some((&spec,rgba)),
                Some((&n,rgba)), Some((&miss,DXGI_FORMAT_R16_FLOAT)), Some((&f,rgba)), Some((&mirror,FLOAT)), Some((&shine,FLOAT)),
            ];
            gpu.run(|list| {
                for &(t,_) in reads.iter().flatten() { turn(list,t,Is::Home,Is::Read); }
                for &(t,_) in &writes { turn(list,t,Is::Home,Is::Written); }
                resolve.run(device,list,&camera,&reads,&writes,[2,2]);
                for &(t,_) in &writes { turn(list,t,Is::Written,Is::Home); }
                for &(t,_) in reads.iter().flatten() { turn(list,t,Is::Read,Is::Home); }
            });
            gpu.copy_rows(&out[0],&upload,targets(0),size,256,false);
            let rgb=gpu.read_buffer(&upload,4*256+4*16,12);
            for (i,c) in rgb.chunks_exact(4).enumerate() {
                let added=f32::from_le_bytes(c.try_into().unwrap())-1.;
                assert!((added-expected/(1<<i) as f32).abs()<2e-6, "flag {flag} {added}");
            }
            gpu.copy_rows(&out[4],&upload,targets(4),size,256,false);
            let guide=gpu.read_buffer(&upload,4*256+4*2,2);
            assert_eq!(guide, if distance==0xfbff {0x4400u16} else {0x3c00u16}.to_le_bytes());
        }
        assert!(gpu.complaints().is_empty());
    }

    #[test]
    fn only_a_resolved_change_counts_towards_diffuse_coverage() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let device = &gpu.device;
        let mut control = Control::new(device, false, false).unwrap();
        let buffer = |n| rays::own_buffer(device, n).unwrap();
        let texel = |format, data: &[u8]| {
            let t = texture(device, [1, 1], format).unwrap();
            let upload = buffer(256);
            gpu.write_buffer(&upload, 0, data);
            gpu.copy_rows(&t, &upload, format, [1, 1], 256, true);
            t
        };
        let rgba = DXGI_FORMAT_R8G8B8A8_UNORM;
        let hdr = texel(rgba, &[255; 4]);
        let depth = texel(DXGI_FORMAT_R32_FLOAT, &1f32.to_le_bytes());
        let albedo = texel(rgba, &[255; 4]);
        let spec = texel(rgba, &[0; 4]);
        let normal = texel(rgba, &[255, 0, 0, 255]);
        let surface = texel(rgba, &[0, 255, 15, 128]);
        // Rough receivers leave their mirror RGB free for the screen
        // samples, even if the primary diffuse ray returned local light.
        let mirror = texel(FLOAT, &[0x3000u16,0x3000,0x3000,0].map(u16::to_le_bytes).concat());
        // A pre-exposed reflection at t=3 and a coloured specular guide.
        let reflected = texel(FLOAT, &[0x3800u16, 0x3800, 0x3800, 0xc200].map(u16::to_le_bytes).concat());
        let metal = texel(FLOAT, &[0x3800u16, 0x3400, 0, 0].map(u16::to_le_bytes).concat());
        let gate = buffer(32);
        gpu.write_buffer(&gate, 0, &1u32.to_le_bytes());
        // The first FP16 comparison pair follows the reserved lighting inputs.
        let first = secondary::COMPARE_START;
        let counts = 256 + 25 * 32 + 160;
        let data = buffer(first + 16);
        // SAFETY: both resources remain live through the synchronous runs.
        let buffers = unsafe { [gate.GetGPUVirtualAddress(), data.GetGPUVirtualAddress()] };
        let mut camera = [0; 20];
        camera[..4].copy_from_slice(&[1, 1, 0, 1f32.to_bits()]);
        camera[16] = 1f32.to_bits();
        let shader = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_LOCAL_SUN.dxil"));
        let mut resolve = passes::Pass::new(device, shader, 20, 9, 5).unwrap();
        let targets = |i: usize| if i == 4 { rr::FORMATS[3] } else { FLOAT };
        let result: [_; 5] = std::array::from_fn(|i| texture(device, [1, 1], targets(i)).unwrap());
        // RGB 0.125 -> 0.25 -> 0.5 changes the resolved pixel twice.
        // RGB 1 -> 2 -> 4 is completely absorbed by the 80% energy cap.
        for (one, two, last, expected) in [(0x3000u16, 0x3400u16, 0x3800u16, 1), (0x3c00, 0x4000, 0x4400, 0), (0, 0, 0x3000, 1)] {
            let shiny = one == 0;
            let ray = [last, last, last, if shiny { 0xbc00 } else { 0xc000 }].map(u16::to_le_bytes).concat();
            let diffuse = texel(FLOAT, &ray);
            let reads = [
                Some((&hdr, rgba)),
                Some((&depth, DXGI_FORMAT_R32_FLOAT)),
                Some((&albedo, rgba)),
                Some(if shiny { (&metal, FLOAT) } else { (&spec, rgba) }),
                Some((&normal, rgba)),
                None,
                Some((&surface, rgba)),
                Some((&diffuse, FLOAT)),
                Some((if shiny { &reflected } else { &mirror }, FLOAT)),
            ];
            let words = if shiny { [0, 0, 7, 0, 0x4200, 0, 0, 0] } else { [0, 0, one, one, one, two, two, two] };
            let row = words.map(u16::to_le_bytes).concat();
            let mut initial = vec![0u8; first as usize + 16];
            initial[8] = 1;
            initial[counts] = 1;
            initial[first as usize..].copy_from_slice(&row);
            gpu.write_buffer(&data, 0, &initial);
            let writes: [_; 5] = std::array::from_fn(|i| (&result[i], targets(i)));
            let check: [_; 5] = std::array::from_fn(|i| (&control.targets[i], targets(i)));
            let both: [_; 10] = std::array::from_fn(|i| Some(if i < 5 { writes[i] } else { check[i - 5] }));
            gpu.run(|list| {
                for &(t, _) in reads.iter().flatten() {
                    turn(list, t, Is::Home, Is::Read);
                }
                for &(t, _) in both.iter().flatten() {
                    turn(list, t, Is::Home, Is::Written);
                }
                resolve.run(device, list, &camera, &reads, &writes, [1, 1]);
                control.resolve.run_with(device, list, &camera, &reads, &check, &buffers, [2, 1]);
                rays::barrier(list);
                for &(t, _) in both.iter().flatten() {
                    turn(list, t, Is::Written, Is::Read);
                }
                control.compare.run_with(device, list, &[0], &both, &[], &buffers, [2, 1]);
                rays::barrier(list);
                for &(t, _) in reads.iter().chain(&both).flatten() {
                    turn(list, t, Is::Read, Is::Home);
                }
            });
            if shiny {
                let read = buffer(256);
                gpu.copy_rows(&result[0], &read, FLOAT, [1, 1], 256, false);
                // One white pixel + 0.125 diffuse + [0.25, 0.125, 0] reflection.
                assert_eq!(gpu.read_buffer(&read, 0, 6), [0x3d80u16, 0x3d00, 0x3c80].map(u16::to_le_bytes).concat());
                gpu.copy_rows(&result[4], &read, targets(4), [1, 1], 256, false);
                assert_eq!(gpu.read_buffer(&read, 0, 2), 0x4200u16.to_le_bytes());
            } else if expected == 1 {
                let rgb = buffer(256);
                gpu.copy_rows(&result[0], &rgb, FLOAT, [1, 1], 256, false);
                // One white pixel + 0.5 local + 0.125 screen. The
                // receiver still gets the full independent local term.
                assert_eq!(gpu.read_buffer(&rgb, 0, 6), [0x3e80u16;3].map(u16::to_le_bytes).concat());
            }
            let read = gpu.read_buffer(&data, counts as u64, 32);
            let words: Vec<_> = read.chunks_exact(4).map(|p| u32::from_le_bytes(p.try_into().unwrap())).collect();
            if shiny {
                let metrics = secondary::MEASURED - 512 * 28;
                let subsets = gpu.read_buffer(&data, (metrics + 40 * 4) as u64, 12);
                assert_eq!(subsets, [1u32; 3].map(u32::to_le_bytes).concat());
            }
            let gain = if shiny { 0 } else { expected };
            assert_eq!(words[..7], [1, 1, gain, expected, expected, expected, 0]);
        }
        assert!(gpu.complaints().is_empty());
    }

    #[test]
    fn in_place_rebuild_keeps_the_allocation_but_reuse_does_not() {
        let top = |allocation| rays::Built {
            allocation,
            instances: 2,
            flags: 0,
            sum: 0,
            small: false,
        };
        let original = top(1).in_allocation(None);
        assert_eq!(top(2).in_allocation(Some(original)).allocation, 1);
        assert_eq!(top(3).in_allocation(None).allocation, 3);
        assert_eq!(top(0).in_allocation(Some(original)).allocation, 0);
    }

    #[test]
    fn only_current_frame_and_both_allocations_are_valid() {
        let scenes = Scenes {
            frame: 12,
            addresses: [256, 512],
            allocations: [3, 9],
        };
        assert!(scenes.current(12, [3, 9]));
        for (frame, allocations) in [(13, [3, 9]), (11, [3, 9]), (12, [3, 10]), (12, [4, 9]), (12, [0, 9])] {
            assert!(!scenes.current(frame, allocations));
        }
    }
}

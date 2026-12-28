//! Experimental diffuse paths for Native DLSS-RR. The private trace
//! and resolve run on the same list as NGX. Only an explicit witness
//! requests a readback. See secondary.rs for producer ordering.
use super::*;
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
// the four-sample kernel would still change the one-sample register cost.
fn four_samples() -> bool {
    static FOUR: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *FOUR.get_or_init(|| {
        let on = std::env::var_os("DARNER_VIPT_SAMPLES").as_deref() == Some(std::ffi::OsStr::new("4"));
        tracing::info!("VIPT diffuse screen samples on rough surfaces: {}", if on { 4 } else { 1 });
        on
    })
}

pub(super) fn requested() -> bool {
    std::env::var_os("DARNER_VIPT").as_deref() == Some(std::ffi::OsStr::new("1"))
}

#[derive(Clone, Copy)]
struct Scenes {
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

pub(in crate::render) struct Lighting {
    pub(super) secondary: Option<Mutex<secondary::State>>,
    scenes: Mutex<Option<Scenes>>,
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
                scenes: Mutex::default(),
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

    pub(super) fn capture(&self, r: &Renderer, plan: &Plan, set: &Set) {
        let frame = r.space.frames();
        let mut saved = self.scenes.lock().unwrap_or_else(|e| e.into_inner());
        if saved.is_some_and(|s| s.frame > frame) {
            return;
        }
        *saved = None;
        let [stage] = &plan.stages[..] else { return };
        if stage.stage != Stage::Compute || !r.rays.on() {
            return;
        }
        let Some((addresses, _)) = vipt::near(&stage.structures, set, r.rays.nothing, |address| Some(r.rays.at(address)?.1?.instances)) else {
            return;
        };
        *saved = Some(Scenes {
            frame,
            addresses,
            allocations: allocation(r, addresses),
        });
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
        let slot = Arc::new(Mutex::new(Slot::new(device, size, self.secondary.is_some())?));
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
    ) -> Option<Output> {
        if self.disabled.load(Relaxed) {
            return None;
        }
        let scene = self.scenes.lock().unwrap_or_else(|e| e.into_inner()).take();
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
        Some(slot.record(&r.device, list, &words, reads, scene.addresses, sample))
    }
}

pub(in crate::render) struct Output {
    pub(in crate::render) secondary: Option<secondary::Sample>,
    pub(in crate::render) color: ID3D12Resource,
    pub(in crate::render) guides: rr::Guides,
}

pub(crate) struct Slot {
    control: Option<Control>,
    size: [u32; 2],
    trace: passes::Pass,
    resolve: passes::Pass,
    samples: [ID3D12Resource; 2],
    result: Output,
}

impl Slot {
    fn new(device: &ID3D12Device, size: [u32; 2], secondary: bool) -> Result<Self, String> {
        const LOCAL_SUN: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_LOCAL_SUN.dxil"));
        let trace = if secondary {
            const HIT: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_SECOND_TRACE.dxil"));
            const FOUR: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_FOUR_TRACE.dxil"));
            passes::Pass::with_buffers(device, if four_samples() { FOUR } else { HIT }, 24, 7, 2, [3, 2])?
        } else {
            passes::Pass::with_buffers(device, TRACE, 20, 7, 2, [2, 0])?
        };
        let rgba = || texture(device, size, FLOAT);
        Ok(Self {
            control: None,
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
            self.control = Some(Control::new(device)?);
        }
        Ok(())
    }

    fn record(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList7,
        words: &[u32; 20],
        reads: [Option<passes::Seen<'_>>; 7],
        scenes: [u64; 2],
        sample: Option<secondary::Sample>,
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
            let [gate, data, pool] = s.buffers;
            p.run_with(device, list, &params, &reads, &rays, &[scenes[0], scenes[1], gate, data, pool], groups);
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
        self.resolve.run(device, list, words, &all, &writes, groups);
        if let Some((control, s)) = self.control.as_mut().zip(sample.as_ref().filter(|s| s.verify())) {
            clock::part("VIPT single-ray control");
            control.measure(device, list, words, &all, &writes, s);
        } else {
            for (t, _) in writes {
                turn(list, t, Is::Written, Is::Home)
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
    fn new(device: &ID3D12Device) -> Result<Self, String> {
        const MEASURE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_PROOF_TRACE.dxil"));
        const FOUR: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_FOUR_PROOF.dxil"));
        const CONTROL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_CONTROL.dxil"));
        const CHECK: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_WITNESS.dxil"));
        let rgba = || texture(device, [5, 5], FLOAT);
        Ok(Self {
            trace: passes::Pass::with_buffers(device, if four_samples() { FOUR } else { MEASURE }, 24, 7, 2, [3, 2])?,
            resolve: passes::Pass::with_buffers(device, CONTROL, 20, 9, 5, [1, 1])?,
            compare: passes::Pass::with_buffers(device, CHECK, 1, 10, 0, [1, 1])?,
            targets: [rgba()?, rgba()?, rgba()?, rgba()?, texture(device, [5, 5], rr::FORMATS[3])?],
        })
    }

    fn measure(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList7,
        words: &[u32; 20],
        inputs: &[Option<passes::Seen<'_>>; 9],
        result: &[passes::Seen<'_>; 5],
        sample: &secondary::Sample,
    ) {
        let control: [_; 5] = std::array::from_fn(|i| (&self.targets[i], result[i].1));
        for (t, _) in control {
            turn(list, t, Is::Home, Is::Written);
        }
        let buffers = &sample.buffers[..2];
        let pixels = if (sample.params[3] >> 2) & 7 > 1 { secondary::MAX_COMPARE } else { 0 };
        self.resolve.run_with(device, list, words, inputs, &control, buffers, [1 + pixels.div_ceil(64), 1]);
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
    fn only_a_resolved_change_counts_towards_diffuse_coverage() {
        let Some(gpu) = crate::render::testgpu::Gpu::get() else { return };
        let device = &gpu.device;
        let mut control = Control::new(device).unwrap();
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
        for (one, two, last, expected) in [(0x3000u16, 0x3400u16, 0x3800u16, 1), (0x3c00, 0x4000, 0x4400, 0)] {
            let ray = [last, last, last, 0xc000].map(u16::to_le_bytes).concat();
            let diffuse = texel(FLOAT, &ray);
            let reads = [
                Some((&hdr, rgba)),
                Some((&depth, DXGI_FORMAT_R32_FLOAT)),
                Some((&albedo, rgba)),
                Some((&spec, rgba)),
                Some((&normal, rgba)),
                None,
                Some((&surface, rgba)),
                Some((&diffuse, FLOAT)),
                Some((&mirror, FLOAT)),
            ];
            let row = [0, 0, one, one, one, two, two, two].map(u16::to_le_bytes).concat();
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
            if expected == 1 {
                let rgb = buffer(256);
                gpu.copy_rows(&result[0], &rgb, FLOAT, [1, 1], 256, false);
                // One white pixel + 0.5 local + 0.125 screen. The
                // receiver still gets the full independent local term.
                assert_eq!(gpu.read_buffer(&rgb, 0, 6), [0x3e80u16;3].map(u16::to_le_bytes).concat());
            }
            let read = gpu.read_buffer(&data, counts as u64, 32);
            let words: Vec<_> = read.chunks_exact(4).map(|p| u32::from_le_bytes(p.try_into().unwrap())).collect();
            assert_eq!(words[..7], [1, 1, expected, expected, expected, expected, 0]);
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

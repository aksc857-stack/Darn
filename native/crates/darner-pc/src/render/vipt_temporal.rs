//! Optional screen-only temporal estimator. A DLSS context owns a pair
//! of banks. Each command allocator also retains the pair through its fence.
//! Direct-queue order and transitions through Home serialize the textures.
use super::*;

const RESOLVE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_TEMPORAL.dxil"));
const CONTROL: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/vipt_TEMPORAL_CONTROL.dxil"));
const WORDS: usize = 44;

pub(in crate::render) struct Banks {
    id: u64,
    size: [u32; 2],
    sides: [[ID3D12Resource; 3]; 2],
}

impl Banks {
    fn new(device: &ID3D12Device, size: [u32; 2]) -> Result<Arc<Self>, String> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let side = || -> Result<_, String> {
            Ok([
                texture(device, size, FLOAT)?,
                texture(device, size, FLOAT)?,
                texture(device, size, FLOAT)?,
            ])
        };
        let sides = [side()?, side()?];
        Ok(Arc::new(Self {
            id: NEXT.fetch_add(1, Relaxed),
            size,
            sides,
        }))
    }
}

pub(in crate::render) struct Request<'a> {
    pub(in crate::render) banks: &'a mut Option<Arc<Banks>>,
    pub(in crate::render) previous: Option<&'a rr::View>,
    pub(in crate::render) scale: [f32; 2],
    pub(in crate::render) jittered: bool,
}

pub(super) struct History {
    banks: Arc<Banks>,
    resolve: passes::Pass,
    control: Option<passes::Pass>,
}
pub(super) struct Frame<'a> {
    pub(super) params: [u32; WORDS],
    pub(super) vectors: passes::Seen<'a>,
    pub(super) side: usize,
}

fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("DARNER_VIPT_TEMPORAL").as_deref() == Some(std::ffi::OsStr::new("1")))
}

impl Request<'_> {
    pub(super) fn prepare<'a>(
        self,
        device: &ID3D12Device,
        found: &'a rr::Found,
        slot: &mut Slot,
        sample: &secondary::Sample,
        words: &[u32; 20],
    ) -> Result<Option<Frame<'a>>, String> {
        if !enabled() {
            return Ok(None);
        }
        let Some(vectors) = found.history_vectors(slot.size) else {
            if words[2] % 300 == 0 {
                tracing::info!("VIPT temporal: bypass, exact camera or primary vectors unavailable");
            }
            return Ok(None);
        };
        if !self.scale.iter().all(|v| v.is_finite() && *v != 0.) {
            return Ok(None);
        }
        let mut params = [0; WORDS];
        params[..20].copy_from_slice(words);
        if let Some(previous) = self.previous {
            let (matrix, jitter) = found.history_projection(previous);
            if matrix.iter().flatten().all(|x| x.is_finite()) {
                for (p, x) in params[20..36].iter_mut().zip(matrix.into_iter().flatten()) {
                    *p = x.to_bits();
                }
                params[38..40].copy_from_slice(&jitter.map(f32::to_bits));
                params[40] = 1;
            }
        }
        params[36..38].copy_from_slice(&self.scale.map(f32::to_bits));
        params[41] = u32::from(self.jittered);
        params[42] = u32::from(sample.verify());
        if self.banks.as_ref().is_none_or(|b| b.size != slot.size) {
            *self.banks = Some(Banks::new(device, slot.size)?);
            tracing::info!(
                "VIPT temporal: size={:?} primary vectors={:?} scale={:?} jittered={}",
                slot.size,
                vectors.1,
                self.scale,
                self.jittered
            );
            params[40] = 0;
        }
        let b = self.banks.as_ref().unwrap();
        if slot.history.is_none() {
            slot.history = Some(Box::new(History {
                banks: b.clone(),
                resolve: passes::Pass::with_buffers(device, RESOLVE, WORDS as u32, 13, 8, [1, 1])?,
                control: None,
            }));
        }
        let h = slot.history.as_mut().unwrap();
        if sample.verify() && h.control.is_none() {
            h.control = Some(passes::Pass::with_buffers(device, CONTROL, WORDS as u32, 13, 5, [1, 1])?);
        }
        // The slot cannot be reclaimed while its command list is in flight.
        h.banks = b.clone();
        sample.screen_history(b.id);
        Ok(Some(Frame {
            params,
            vectors,
            side: (words[2] & 1) as usize,
        }))
    }
}

impl History {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn run(
        &mut self,
        device: &ID3D12Device,
        list: &ID3D12GraphicsCommandList7,
        frame: Frame<'_>,
        reads: &[Option<passes::Seen<'_>>; 9],
        outputs: &[passes::Seen<'_>; 5],
        data: &[u64],
        groups: [u32; 2],
        control: Option<(&mut Control, &secondary::Sample)>,
    ) {
        let old = &self.banks.sides[1 - frame.side];
        let now = &self.banks.sides[frame.side];
        let inputs: [_; 13] = std::array::from_fn(|i| match i {
            0..=8 => reads[i],
            9 => Some(frame.vectors),
            _ => Some((&old[i - 10], FLOAT)),
        });
        let writes: [_; 8] = std::array::from_fn(|i| if i < 5 { outputs[i] } else { (&now[i - 5], FLOAT) });
        for (t, _) in inputs[9..].iter().flatten() {
            turn(list, t, Is::Home, Is::Read);
        }
        for t in now {
            turn(list, t, Is::Home, Is::Written);
        }
        self.resolve.run_with(device, list, &frame.params, &inputs, &writes, data, groups);
        for t in now {
            turn(list, t, Is::Written, Is::Home);
        }
        if let Some((c, s)) = control {
            rays::barrier(list);
            c.measure(device, list, &frame.params, &inputs, outputs, s, self.control.as_mut());
        } else {
            for &(t, _) in outputs {
                turn(list, t, Is::Written, Is::Home);
            }
        }
        for (t, _) in inputs[9..].iter().flatten() {
            turn(list, t, Is::Read, Is::Home);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::render::testgpu::Gpu;

    #[test]
    fn screen_history_tracks_exposure_and_rejects_stale_light_on_gpu() {
        let Some(gpu) = Gpu::get() else { return };
        let device = &gpu.device;
        let size = [9, 9];
        let f = DXGI_FORMAT_R32G32B32A32_FLOAT;
        let upload = rays::own_buffer(device, 9 * 256).unwrap();
        let image = || texture(device, size, f).unwrap();
        let put = |tex: &ID3D12Resource, pixel: [f32; 4], right: [f32; 4]| {
            let mut rows = vec![0; 9 * 256];
            for y in 0..9 {
                for x in 0..9 {
                    let start = y * 256 + x * 16;
                    let data = if x > 4 { right } else { pixel };
                    rows[start..start + 16].copy_from_slice(&data.map(f32::to_le_bytes).concat());
                }
            }
            gpu.write_buffer(&upload, 0, &rows);
            gpu.copy_rows(tex, &upload, f, size, 256, true);
        };
        let constant = |tex: &ID3D12Resource, v| put(tex, v, v);
        let inputs: [_; 10] = std::array::from_fn(|_| image());
        let target: [_; 5] = std::array::from_fn(|_| image());
        let reads: [_; 9] = std::array::from_fn(|i| Some((&inputs[i], f)));
        let writes: [_; 5] = std::array::from_fn(|i| (&target[i], f));
        let gate = rays::own_buffer(device, 256).unwrap();
        let capture = rays::own_buffer(device, secondary::MEASURED as u64).unwrap();
        // SAFETY: all private test resources outlive the synchronous queue.
        let buffers = unsafe { [gate.GetGPUVirtualAddress(), capture.GetGPUVirtualAddress()] };
        let mut h = History {
            banks: Banks::new(device, size).unwrap(),
            resolve: passes::Pass::with_buffers(device, RESOLVE, WORDS as u32, 13, 8, [1, 1]).unwrap(),
            control: None,
        };
        let _proof = passes::Pass::with_buffers(device, CONTROL, WORDS as u32, 13, 5, [1, 1]).unwrap();
        let read = |tex: &ID3D12Resource| {
            gpu.copy_rows(tex, &upload, f, size, 256, false);
            let bytes = gpu.read_buffer(&upload, 4 * 256 + 4 * 16, 16);
            std::array::from_fn::<_, 4, _>(|i| f32::from_le_bytes(bytes[4 * i..4 * i + 4].try_into().unwrap()))
        };
        constant(&inputs[0], [1.; 4]);
        constant(&inputs[1], [1.; 4]);
        constant(&inputs[2], [1.; 4]);
        constant(&inputs[3], [0.125; 4]);
        constant(&inputs[4], [1., 0., 0., 1.]);
        constant(&inputs[5], [11.; 4]);
        constant(&inputs[6], [0., 1., 15. / 255., 128. / 255.]);
        constant(&inputs[9], [0.; 4]);
        let mut tick = 0u32;
        let split = std::cell::Cell::new(false);
        let turn_jitter = std::cell::Cell::new(false);
        let specular = std::cell::Cell::new(false);
        // A rough surface can have a screen estimate and an independent
        // off-screen term. That term must bypass history even at age 12.
        let mut run = |screen: f32, local: f32, exposure: f32, delta: f32, reset: bool, order: u32| {
            tick += 1;
            let side = (tick & 1) as usize;
            constant(&inputs[7], [local, local, local, -2.]);
            if specular.get() {
                constant(&inputs[7], [local, local, local, -1.]);
                constant(&inputs[8], [screen, screen, screen, -3.]);
            } else if split.get() {
                put(&inputs[8], [0., 0., 0., 3.], [screen, screen, screen, 3.]);
            } else {
                constant(&inputs[8], [screen, screen, screen, 3.]);
            }
            gpu.write_buffer(
                &gate,
                0,
                &[u32::from(order != 0), 1, 1, u32::from(order == 2)].map(u32::to_le_bytes).concat(),
            );
            gpu.write_buffer(&capture, 200, &[exposure.recip(), exposure].map(f32::to_le_bytes).concat());
            let mut params = [0; WORDS];
            params[..4].copy_from_slice(&[9, 9, tick, 1f32.to_bits()]);
            for i in [16, 20, 25, 30, 35, 36, 37] {
                params[i] = 1f32.to_bits();
            }
            params[32] = (2. * delta / 9.).to_bits();
            if turn_jitter.get() {
                params[18] = (1f32 / 9.).to_bits();
                params[41] = 1;
            }
            params[40] = u32::from(!reset);
            let frame = Frame {
                params,
                vectors: (&inputs[9], f),
                side,
            };
            gpu.run(|list| {
                for &(t, _) in reads.iter().flatten() {
                    turn(list, t, Is::Home, Is::Read);
                }
                for &(t, _) in &writes {
                    turn(list, t, Is::Home, Is::Written);
                }
                h.run(device, list, frame, &reads, &writes, &buffers, [2, 2], None);
                for &(t, _) in reads.iter().flatten() {
                    turn(list, t, Is::Read, Is::Home);
                }
            });
            assert_eq!(read(&target[4])[0], 3.);
            let result = read(&target[0])[0];
            gpu.copy_rows(&h.banks.sides[side][0], &upload, FLOAT, size, 256, false);
            let age = u16::from_le_bytes(gpu.read_buffer(&upload, 4 * 256 + 4 * 8 + 6, 2).try_into().unwrap());
            (result, age)
        };
        let seed = (1.25, 0x3c00);
        assert_eq!(run(0.25, 0., 1., 0., true, 2), seed);
        assert_eq!(run(0., 0.125, 1., 0., false, 2), (1.25, 0x4000));
        assert_eq!(run(0.25, 0., 1., 0., false, 1), seed);
        constant(&inputs[0], [2.; 4]);
        assert_eq!(run(0., 0., 2., 0., false, 2), (2.25, 0x4000));
        constant(&inputs[0], [1.; 4]);
        assert_eq!(run(0.25, 0., 1., 0., true, 2), seed);
        assert_eq!(run(0., 0., 1., 0., false, 0), (1., 0));
        assert_eq!(run(0.25, 0., 1., 0., false, 2), seed);
        constant(&inputs[9], [1., 0., 0., 0.]);
        assert_eq!(run(0., 0., 1., 1., false, 2), (1.125, 0x4000));
        assert_eq!(run(0.25, 0., 1., 0., false, 2), seed);
        constant(&inputs[9], [4., 0., 0., 0.]);
        assert_eq!(run(0., 0., 1., 4., false, 2), (1., 0x3c00));
        constant(&inputs[9], [0.; 4]);
        constant(&inputs[1], [0.5; 4]);
        assert_eq!(run(0.25, 0., 1., 0., false, 2), seed);
        constant(&inputs[2], [0.5; 4]);
        assert_eq!(run(0., 0., 1., 0., false, 2), (1., 0x3c00));
        put(&inputs[2], [1.; 4], [0.5; 4]);
        assert_eq!(run(0.25, 0., 1., 0., false, 2), (1.25, 0));
        constant(&inputs[2], [1.; 4]);
        assert_eq!(run(0.25, 0., 1., 0., false, 2), seed);
        constant(&inputs[0], [0.5; 4]);
        assert_eq!(run(0., 0., 1., 0., false, 2), (0.5, 0x3c00));
        constant(&inputs[0], [1.; 4]);
        let mut values = Vec::new();
        for i in 0..60 {
            let (v, age) = run(if i % 2 == 0 { 0.25 } else { 0. }, 0., 1., 0., i == 0, 2);
            if i >= 12 {
                assert_eq!(age, 0x4a00);
                values.push(v);
            }
        }
        let mean = values.iter().sum::<f32>() / values.len() as f32;
        let amplitude = values.windows(2).map(|p| (p[1] - p[0]).abs()).fold(0., f32::max);
        eprintln!("VIPT temporal output mean={mean} max_step={amplitude}");
        assert!((mean - 1.125).abs() < 0.002 && amplitude < 0.015);
        assert_eq!(read(&target[1]), [1.; 4]);
        assert_eq!(read(&target[2]), [0.125; 4]);
        assert_eq!(read(&target[3]), [1., 0., 0., 1.]);

        // Only columns 5 and 6 contribute to the first footprint. Reproject
        // by one pixel to a receiver which previously had three bright columns.
        split.set(true);
        assert_eq!(run(0.625, 0., 1., 0., true, 2), seed);
        split.set(false);
        constant(&inputs[9], [1., 0., 0., 0.]);
        assert_eq!(run(0., 0., 1., 1., false, 2), (1.1875, 0x4000));
        constant(&inputs[9], [0.; 4]);
        assert_eq!(run(0.25, 0., 1., 0., true, 2), seed);
        constant(&inputs[9], [0.5, 0., 0., 0.]);
        turn_jitter.set(true);
        assert_eq!(run(0., 0., 1., 0., false, 2), (1.125, 0x4000));
        turn_jitter.set(false);
        constant(&inputs[9], [0.; 4]);
        // A missing exposure invalidates the slot without dropping current light.
        assert_eq!(run(0.25, 0., 0., 0., false, 2), (1.25, 0));
        assert_eq!(run(0.25, 0., 1., 0., false, 2), seed);
        // Transition to a polished mirror with its own local term. Neither
        // term can be attenuated by the preceding rough receiver.
        specular.set(true);
        constant(&inputs[4], [1., 0., 0., 0.]);
        constant(&inputs[6], [1., 1., 15. / 255., 128. / 255.]);
        assert_eq!(run(0.5, 0.125, 1., 0., false, 2), (1.1875, 0));
        assert_eq!(run(0., 0., 1., 0., false, 2), (1., 0));
        assert_eq!(read(&target[3]), [1., 0., 0., 0.]);
        assert!(gpu.complaints().is_empty());
    }
}

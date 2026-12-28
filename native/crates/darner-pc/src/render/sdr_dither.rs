//! Optional SDR output dither control. Independent of PT and of the RR guides.
//! See shaders/replace/7c649c422f6208e4.pixel.hlsl:177-183, 1392-1423.
//! The 8-bit resolve b30b0ce52e51bc0c samples the same 64x64 noise
//! array again. Its separate constants (table 1, entry 2) stay untouched.
//! Earlier passes also sample the array. Only the final RGB amplitudes in
//! a private copy of this draw's constants change. Never alter the texture,
//! the layer selector, the engine's table, the exposure or the alpha channel.
use super::*;
use crate::render::desc::Stage;

pub(super) const COMPOSITE: u64 = 0x7c64_9c42_2f62_08e4;
const RGB: usize = 384 / 4;
const BYTES: u32 = 1392;
const SDR10: u32 = DXGI_FORMAT_R10G10B10A2_UNORM.0 as u32;
const INPUT: f32 = 1.0 / 255.0;
const OUTPUT: f32 = 1.0 / 1023.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Mode {
    Probe,
    Reduced,
}
impl Mode {
    fn parse(value: Option<&str>) -> Option<Self> {
        match value {
            Some("probe") => Some(Self::Probe),
            Some("1") => Some(Self::Reduced),
            _ => None,
        }
    }
    pub(super) fn requested() -> Option<Self> {
        Self::parse(std::env::var("DARNER_VIPT_SDR_DITHER").ok().as_deref())
    }
}

fn parameter(stage: &StagePlan) -> Option<u32> {
    if stage.stage != Stage::Pixel
        || !stage.raw_srvs.iter().any(|r| (r.slot, r.entry, r.max_bytes) == (0, 6, 1524))
        || !stage
            .srvs
            .iter()
            .flat_map(|run| &run.views)
            .any(|(_, v)| (v.slot, v.entry, v.shape) == (0, 21, 7))
    {
        return None;
    }
    stage.cbvs.iter().find(|c| (c.slot, c.entry) == (1, 42)).map(|c| c.param)
}

fn replace(data: &mut [u32], mode: Mode, hash: u64, format: u32, hdr: bool) -> Option<[f32; 3]> {
    if mode != Mode::Reduced || hash != COMPOSITE || hdr || format != SDR10 || data.len() != BYTES as usize / 4 {
        return None;
    }
    // A one-code step for the actual intermediate precision. Do not
    // change artistic grain, non-neutral weights, or other encodings.
    if !data[RGB..RGB + 3].iter().all(|&bits| bits == INPUT.to_bits()) {
        return None;
    }
    data[RGB..RGB + 3].fill(OUTPUT.to_bits());
    Some([OUTPUT; 3])
}

impl Recorder {
    // SAFETY: only called on the current graphics draw after its arguments
    // are recorded and while the engine's table records remain readable.
    pub(super) unsafe fn sdr_dither(
        &mut self,
        list: &ID3D12GraphicsCommandList7,
        plan: &Plan,
        hash: u64,
        mode: Mode,
    ) -> Option<(u32, u64)> {
        if hash != COMPOSITE {
            return None;
        }
        let r = self.shared();
        let frame = r.space.frames();
        static OBSERVATIONS: AtomicU64 = AtomicU64::new(0);
        let count = OBSERVATIONS.fetch_add(1, Relaxed);
        let report = count < 5 || count % 240 == 0;
        let target = self.bound_colour()?;
        let format = target.format;
        let stage = plan.stages.iter().find(|s| s.stage == Stage::Pixel)?;
        let Some(param) = parameter(stage) else {
            if report {
                tracing::info!("SDR dither bypass frame={frame} ps={hash:016x} format={format} unmatched plan");
            }
            return None;
        };
        let original = self.sets[0].values[param as usize];
        if original == 0 || original == r.nothing.va || self.sets[0].valid & (1u64 << param) == 0 {
            return None;
        }
        // SAFETY: as for stage() and beside(). The record is the current
        // draw's, in the slot selected by its own graphics root layout.
        let (source, size) = unsafe {
            let i = Pipe::Graphics.roots(self.ctx)?.table_at(1)?;
            let c = self.cell(0, i, 42);
            if c.record == 0 {
                return None;
            }
            Views::constants_at(c.record)?
        };
        // SAFETY: the source belongs to the validated binding for this draw.
        let to = unsafe { self.dither_copy(source, size, original, hash, mode, format, report) }?;
        self.set(list, 0, param, Kind::Constants, to);
        Some((param, original))
    }

    // SAFETY: the source is a readable, immutable view for this draw.
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn dither_copy(
        &mut self,
        source: u64,
        size: u32,
        original: u64,
        hash: u64,
        mode: Mode,
        format: u32,
        report: bool,
    ) -> Option<u64> {
        let r = self.shared();
        let frame = r.space.frames();
        let address = r.space.title_address(source);
        if size != BYTES || address.checked_add(u64::from(size)).is_none() {
            if report {
                tracing::info!("SDR dither bypass frame={frame} ps={hash:016x} format={format} bytes={size}");
            }
            return None;
        }
        let direct = r.space.va(address);
        let copy = self.beside.get(&(address, size)).map(|p| p.0);
        if direct != original && copy != Some(original) {
            if report {
                tracing::info!("SDR dither bypass frame={frame} ps={hash:016x} format={format} bytes={size} different view");
            }
            return None;
        }
        // Like copy_constants, use the title's CPU-visible constants. Never
        // write into the cached aligned copy used by earlier or later draws.
        let mut words = [0u32; BYTES as usize / 4];
        // SAFETY: this is the exact current constant view validated above.
        // The array covers its full byte range and the draw still owns it.
        if !unsafe { r.space.read(address, words.as_mut_ptr().cast(), u64::from(size)) } {
            if report {
                tracing::info!("SDR dither bypass frame={frame} ps={hash:016x} format={format} bytes={size} unreadable");
            }
            return None;
        }
        let input: [f32; 3] = std::array::from_fn(|i| 255. * f32::from_bits(words[RGB + i]));
        let hdr = crate::render::hdr::on();
        let output = replace(&mut words, mode, hash, format, hdr);
        if report {
            let codes = output.map(|rgb| rgb.map(|v| v * 255.));
            tracing::info!(
                "SDR dither frame={frame} ps={hash:016x} format={format} bytes={size} hdr={hdr} mode={mode:?} codes={input:?} adjusted={codes:?}"
            );
        }
        output?;
        let (offset, to) = self.room(u64::from(size), 256);
        // SAFETY: this list owns an aligned, disjoint range until its
        // fence. Use the tracked setter, then restore the binding after draw.
        unsafe { std::ptr::copy_nonoverlapping(words.as_ptr(), to, words.len()) };
        Some(r.views.tables.va + offset)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sdr_strength_requires_explicit_opt_in_and_verified_neutral_codes() {
        assert_eq!(Mode::parse(None), None);
        assert_eq!(Mode::parse(Some("0")), None);
        assert_eq!(Mode::parse(Some("1")), Some(Mode::Reduced));
        let mut source: [u32; BYTES as usize / 4] = std::array::from_fn(|i| i as u32);
        source[RGB..RGB + 3].fill(INPUT.to_bits());
        let mut words = source;
        for (mode, hash, format, hdr) in [
            (Mode::Probe, COMPOSITE, SDR10, false),
            (Mode::Reduced, COMPOSITE, SDR10, true),
            (Mode::Reduced, 0xb30b_0ce5_2e51_bc0c, SDR10, false),
            (Mode::Reduced, COMPOSITE, 28, false),
            (Mode::Reduced, COMPOSITE, 10, false),
        ] {
            assert_eq!(replace(&mut words, mode, hash, format, hdr), None);
            assert_eq!(words, source);
        }
        assert_eq!(replace(&mut words[..337], Mode::Reduced, COMPOSITE, SDR10, false), None);
        for bad in [0., OUTPUT, 2. / 255., -1., f32::NAN, f32::INFINITY] {
            let mut other = source;
            other[RGB + 1] = bad.to_bits();
            assert_eq!(replace(&mut other, Mode::Reduced, COMPOSITE, SDR10, false), None);
        }
        assert_eq!(replace(&mut words, Mode::Reduced, COMPOSITE, SDR10, false), Some([OUTPUT; 3]));
        assert_eq!(&words[..RGB], &source[..RGB]);
        assert_eq!(&words[RGB + 3..], &source[RGB + 3..]);
    }

    #[test]
    fn dither_on_a_shallow_ramp_stays_centred_and_nonzero() {
        // Exercise the precision hand-off on an independent synthetic ramp
        // with the same signed variate applied before both quantizations.
        let mut error = 0f64;
        let mut noise = [0f64; 2];
        for i in 0..1024 {
            let code = 5.0 + i as f64 / 32.0;
            let mut mean = 0.;
            for j in 0..256 {
                let v = (j as f64 + 0.5) / 128. - 1.;
                for (n, strength) in [INPUT, OUTPUT].into_iter().enumerate() {
                    let wide = ((code / 255. + v * strength as f64) * 1023.).round();
                    let pixel = (wide * 255. / 1023. + v).round();
                    if n == 1 {
                        mean += pixel / 256.;
                    }
                    noise[n] += (pixel - code).powi(2);
                }
            }
            error = error.max((mean - code).abs());
        }
        assert!(error < 0.15 && noise[1] > 0. && noise[1] < noise[0] * 0.55);
    }

    #[test]
    #[ignore = "requires the tabled Native pack"]
    fn native_composite_uses_a_separate_amplitude_and_layer() {
        use crate::render::{
            pack::{Pack, tests::real},
            rootsig,
        };
        let pack = Pack::open(&real()).unwrap();
        let pixel = pack.find(COMPOSITE, Stage::Pixel).unwrap();
        let bindings = pixel.bindings.as_ref();
        assert!(bindings.cbvs.iter().any(|b| (b.register, b.slot, b.entry) == (128, 1, 42)));
        let plan = rootsig::build(&[(Stage::Pixel, bindings)], false).unwrap();
        let late = pack.find(0xb30b_0ce5_2e51_bc0c, Stage::Pixel).unwrap();
        let other = rootsig::build(&[(Stage::Pixel, late.bindings.as_ref())], false).unwrap();
        assert_eq!(parameter(&other.plan.stages[0]), None);
        let mut stage = plan.plan.stages[0].clone();
        assert!(parameter(&stage).is_some());
        stage.raw_srvs.clear();
        assert!(parameter(&stage).is_none());
    }
}

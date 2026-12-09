use super::*;
use crate::emit::USER_REFLECTION_RESOLVE;

const OPAQUE_RESOLVE: [u8; 16] = [
    0xcd, 0x20, 0x65, 0xfd, 0xd2, 0x92, 0x7b, 0x7a, 0x24, 0x73, 0xaa, 0x25, 0xd6, 0x88, 0xcf, 0x14,
];
/// `sr_denoising:CS_TemporalResolveWater` (441c0b3940ddfa2d).
const WATER_RESOLVE: [u8; 16] = [
    0x5f, 0x1d, 0x2f, 0x31, 0x5d, 0x91, 0xa7, 0x86, 0x18, 0x33, 0x66, 0xa8, 0x09, 0x93, 0xc7, 0x85,
];

/// `sr_denoising:CS_TemporalResolveAlpha` (1069ceb574bc92ca).
const ALPHA_RESOLVE: [u8; 16] = [
    0x69, 0xc8, 0xca, 0x4f, 0x25, 0x30, 0xb5, 0x64, 0x81, 0x86, 0x1f, 0x58, 0x57, 0x13, 0xbc, 0xe7,
];

/// A reflection resolve whose store takes the current sample: the table dwords of the current
/// color and of the two outputs (one R32_UINT target), and the host word that gives the extent.
#[derive(Clone, Copy)]
pub(super) struct Resolve {
    input: u32,
    outputs: [u32; 2],
    /// The ray word of each texel of the ray grid: -1 without a ray.
    owner: Option<u32>,
    /// The ray word bits of a texel that keeps the resolve's own result.
    filled: u32,
    extent: u32,
}

/// The opaque resolve's material texture (B8G8R8A8): the roughness in alpha.
const ROUGHNESS: u32 = 96;
const OPAQUE: Resolve = Resolve { input: 48, outputs: [120, 136], owner: None, filled: 0, extent: 0 };
/// The water resolve fills each pixel from the ray-grid texel at table dword 72. It takes the
/// ray word's bits 24 and 25 as the pixel of a 2x2 block that traced, which the water prepass
/// leaves 0 on the full grid, so three of four pixels take a random texel within 1.5 texels
/// instead of their own. With [`crate::emit::own_rays`] each pixel with a ray stores that ray's
/// sample. A texel with bit 29 keeps the resolve's fill (`CS_TemporalResolveWater` 0x02b8..0x02f4).
const WATER: Resolve = Resolve { input: 72, outputs: [80, 88], owner: Some(40), filled: 1 << 29, extent: crate::emit::WATER_RESOLVE_EXTENT };
/// The alpha resolve (glass) has the water resolve's table layout. With [`crate::emit::own_rays`]
/// the budget cull traces every glass ray, so each texel with a ray word holds a sample of its own
/// at dword 72. With the title's cull three of four texels at the porch window panes (deck save)
/// hold a copy of a traced neighbour's sample, which shows as horizontal steps in a camera pan.
/// Output error at the pane with the near leaves, median (p90), at rest and in a pan: 0.0019 and
/// 0.033 (0.25) with every glass ray traced, 0.0060 and 0.044 (0.37) with the title's cull, 0.0103
/// and 0.024 (0.12) with stock SR.
const ALPHA: Resolve = Resolve { input: 72, outputs: [80, 88], owner: Some(40), filled: 0, extent: crate::emit::WATER_RESOLVE_EXTENT };

pub const REFLECTION_STRIPE_BIT: u32 = 1 << 31;
#[cfg(feature = "diagnostics")]
pub const REFLECTION_STRIPE_PERIOD: u32 = 32;
#[cfg(feature = "diagnostics")]
pub const REFLECTION_STRIPE_WIDTH: u32 = 16;

pub fn reflection_stripes_enabled() -> bool {
    #[cfg(feature = "diagnostics")]
    {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ENABLED.get_or_init(|| std::env::var_os("DARNER_DIAG_RR_REFLECTION_STRIPES").is_some_and(|value| value == "1"))
    }
    #[cfg(not(feature = "diagnostics"))]
    false
}

pub fn reflection_stripes_for(container: &[u8]) -> bool {
    reflection_stripes_enabled() && container.starts_with(b"DXBC")
        && container.get(4..20) == Some(&OPAQUE_RESOLVE)
}

/// The current color is stored without the ratio to the resolve's own result: with
/// [`crate::emit::own_rays`] (the ratio form makes a bright sample a function of the resolve's
/// 3x3 mean, so neighbouring pixels of RR Color Input correlate at 0.55), or with
/// `DARNER_DIAG_RR_RAW_REFLECTION=1`.
pub fn raw_reflection_enabled() -> bool {
    #[cfg(feature = "diagnostics")]
    {
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ENABLED.get_or_init(|| {
            crate::emit::own_rays() || std::env::var_os("DARNER_DIAG_RR_RAW_REFLECTION").is_some_and(|value| value == "1")
        })
    }
    #[cfg(not(feature = "diagnostics"))]
    crate::emit::own_rays()
}

pub fn raw_reflection_for(container: &[u8]) -> bool {
    container.starts_with(b"DXBC")
        && container.get(4..20).and_then(|d| <[u8; 16]>::try_from(d).ok()).and_then(resolve).is_some()
}

fn resolve(digest: [u8; 16]) -> Option<Resolve> {
    match digest {
        OPAQUE_RESOLVE if raw_reflection_enabled() => Some(OPAQUE),
        WATER_RESOLVE if crate::emit::own_rays() => Some(WATER),
        ALPHA_RESOLVE if crate::emit::own_rays() => Some(ALPHA),
        _ => None,
    }
}

fn descriptor(parts: &Parts, source: &Source) -> Option<(usize, u32)> {
    let Source::Loaded { load, first } = source else { return None };
    let (_, address) = parts.res.scalar.iter().find(|(site, _)| site == load)?;
    let root = parts.native.layout.get(address.param)?;
    (root.root == RootType::Table && root.slot == 1 && address.dynamic.is_none() && address.dynamic2.is_none())
        .then_some((address.param, address.offset / 4 + u32::from(*first)))
}

pub(super) fn table(parts: &Parts, digest: [u8; 16]) -> Option<(usize, Resolve)> {
    let resolve = match digest {
        OPAQUE_RESOLVE => OPAQUE,
        _ => self::resolve(digest)?,
    };
    if parts.native.stage != HwStage::Cs {
        return None;
    }
    let mut matched = [false; 2];
    let mut input = None;
    for desc in parts.res.descriptors.iter().filter(|desc| desc.role == Role::Resource) {
        let inst = parts.p.blocks.get(desc.site.0)?.insts.get(desc.site.1)?;
        if inst.name() == "image_store" {
            for leaf in desc.source.leaves() {
                if let Some((_, dword)) = descriptor(parts, leaf)
                    && let Some(slot) = resolve.outputs.iter().position(|&slot| slot == dword)
                {
                    matched[slot] = true;
                }
            }
        } else if inst.name().starts_with("image_")
            && let Some((param, dword)) = descriptor(parts, &desc.source)
            && dword == resolve.input
        {
            input = Some(param);
        }
    }
    matched.into_iter().all(|found| found).then_some((input?, resolve))
}

#[cfg(test)]
#[test]
#[ignore = "requires the local opaque reflection shader container"]
fn lowers_current_color_for_the_opaque_resolve_fixture() {
    let path = std::env::var_os("DARNER_TEST_OPAQUE_REFLECTION_SHADER").expect("set DARNER_TEST_OPAQUE_REFLECTION_SHADER");
    let native = std::fs::read(path).unwrap();
    let shader = crate::emit::translate(&native).unwrap();
    assert!(shader.user_data.iter().any(|entry| entry.root == RootType::Other(USER_REFLECTION_RESOLVE)));
}

impl Lower<'_> {
    pub(super) fn current_reflection_store(
        &mut self, site: Site, src: &Source, cs: &[V], guard: Option<V>, inst: &Inst, reg: u16,
    ) -> Result<Option<V>, Why> {
        let Some((table, resolve)) = self.resolve_store else { return Ok(guard) };
        let leaves = src.leaves();
        let slots: Vec<u32> = leaves.iter().filter_map(|leaf| descriptor(self.x, leaf).map(|(_, slot)| slot)).collect();
        if leaves.is_empty() || slots.len() != leaves.len() || slots.iter().any(|slot| !resolve.outputs.contains(slot)) {
            return Ok(guard);
        }
        // The resolve's own result `T`, its compression scale `s` and its output scale, both the
        // same for every lane: `s` is the factor of the last `v_fma_f32` before the store
        // (`1 - s·Y`, 0x1f18), the output scale the s4 of the last `v_mul_legacy_f32` by it
        // (0x1f38). The wave64 fold (`fold.rs`) holds each of them twice, at other offsets. One
        // store serves both outputs: three floats and a zero into slot 120, or one packed RGB9E5
        // word in all four registers into slot 136.
        let limit = crate::emit::reflection_limit().filter(|_| resolve.owner.is_none());
        let ratio = !(raw_reflection_enabled() || resolve.owner.is_some());
        let scales = if ratio || limit.is_some() {
            let before = |name: &'static str| {
                self.x.p.blocks.iter().flat_map(|b| &b.insts)
                    .filter(move |i| i.machine.offset < inst.machine.offset && i.name() == name)
            };
            let scale = before("v_fma_f32").max_by_key(|i| i.machine.offset)
                .and_then(|i| i.reads.iter().find(|read| i.write(read.0).is_none()).map(|read| read.1))
                .ok_or("the resolve's compression scale")?;
            let output = before("v_mul_legacy_f32").filter_map(|i| Some((i.machine.offset, i.read(Reg::S(4))?)))
                .max_by_key(|found| found.0).map(|found| found.1).ok_or("the resolve's output scale")?;
            Some((self.i32_of(scale)?, self.i32_of(output)?))
        } else {
            None
        };
        let resolved = if let (true, Some((scale, output))) = (ratio, scales) {
            let mut data = [scale; 4];
            for (k, value) in data.iter_mut().enumerate() {
                let v = inst.read(Reg::V(reg + k as u16)).ok_or("the resolve's result")?;
                *value = self.i32_of(v)?;
            }
            let floats = [0, 1, 2].map(|k| self.as_float(data[k]));
            let title = {
                let word = data[0];
                let c = self.cur;
                let m = &mut self.s.m;
                let (e_shift, bias, mant, nine, eighteen, f_shift) = (m.i32(27), m.i32(103), m.i32(511), m.i32(9), m.i32(18), m.i32(23));
                // RGB9E5: mantissa · 2^(exponent − 24), the power made as float bits.
                let exponent = m.bin(c, Bin::LShr, word, e_shift);
                let exponent = m.bin(c, Bin::Add, exponent, bias);
                let exponent = m.bin(c, Bin::Shl, exponent, f_shift);
                let power = m.cast(c, Cast::Bitcast, exponent, self.s.t.f32);
                let zero = m.i32(0);
                let packed = m.cmp(c, pred::EQ, data[3], word);
                let mut k = 0;
                [zero, nine, eighteen].map(|at| {
                    let v = m.bin(c, Bin::LShr, word, at);
                    let v = m.bin(c, Bin::And, v, mant);
                    let v = m.cast(c, Cast::UiToFp, v, self.s.t.f32);
                    let v = m.bin(c, Bin::Mul, v, power);
                    k += 1;
                    m.select(c, packed, v, floats[k - 1])
                })
            };
            Some((title, self.as_float(scale), self.as_float(output)))
        } else {
            None
        };
        let c = self.cur;
        let extent = self.host_word(RootType::Other(USER_REFLECTION_RESOLVE), 1, resolve.extent);
        let half = self.s.m.i32(16);
        let bits = self.s.m.i32(0xffff);
        let width = self.s.m.bin(c, Bin::And, extent, bits);
        let height = self.s.m.bin(c, Bin::LShr, extent, half);
        #[cfg(feature = "diagnostics")]
        let height = if reflection_stripes_enabled() {
            let mask = self.s.m.i32((!REFLECTION_STRIPE_BIT) >> 16);
            self.s.m.bin(c, Bin::And, height, mask)
        } else {
            height
        };
        let within_x = self.s.m.cmp(c, pred::IULT, cs[0], width);
        let within_y = self.s.m.cmp(c, pred::IULT, cs[1], height);
        let replace = self.s.m.bin(c, Bin::And, within_x, within_y);
        let Val::I32(base) = self.user(table, 0) else { return Err("the reflection color table") };
        let shift = self.s.m.i32(5);
        let iu = self.s.m.undef(self.s.t.i32);
        let zero = self.s.m.i32(0);
        let replace = match resolve.owner {
            Some(slot) => {
                let i32t = self.s.t.i32;
                let offset = self.s.m.i32(4 * slot);
                let address = self.s.m.bin(c, Bin::Add, base, offset);
                let index = self.s.m.bin(c, Bin::LShr, address, shift);
                let source = self.s.heap_handle_at(c, index, false, false, (2, 0x405), false);
                let ret = self.s.m.named_struct("dx.types.ResRet.i32", vec![i32t; 5]);
                let word = self.s.op(c, "textureLoad.i32", Attr::ReadOnly, ret, 66, &[source, zero, cs[0], cs[1], iu, iu, iu, iu]);
                let m = &mut self.s.m;
                let word = m.extract(c, word, 0);
                let (none, filled) = (m.i32(u32::MAX), m.i32(resolve.filled));
                let traced = m.cmp(c, pred::NE, word, none);
                let flag = m.bin(c, Bin::And, word, filled);
                let own = m.cmp(c, pred::EQ, flag, zero);
                let own = m.bin(c, Bin::And, traced, own);
                m.bin(c, Bin::And, replace, own)
            }
            None => replace,
        };
        let active = guard.map_or(replace, |guard| self.s.m.bin(c, Bin::And, guard, replace));
        let at = self.begin_guarded(Some(active));
        let c = self.cur;
        let offset = self.s.m.i32(4 * resolve.input);
        let address = self.s.m.bin(c, Bin::Add, base, offset);
        let index = self.s.m.bin(c, Bin::LShr, address, shift);
        let source = self.s.heap_handle_at(c, index, false, false, (2, 0x409), false);
        let color = self.s.op(c, "textureLoad.f32", Attr::ReadOnly, self.s.t.res_ret, 66,
            &[source, zero, cs[0], cs[1], iu, iu, iu, iu]);
        let channels = [0, 1, 2].map(|i| self.s.m.extract(c, color, i));
        let channels = match resolved {
            Some((title, scale, output)) => {
                // The resolve averages `c(x) = x / (1 + s·Y(x))` over its neighbourhood, in the
                // pre-exposed space (stored value ÷ output scale), and stores the inverse `T`.
                // `x · (1 + s·Y(T)) / (1 + s·Y(x))` keeps the sample; the neighbourhood's
                // weighted mean in the compressed space is the title's.
                let m = &mut self.s.m;
                let one = m.f32(1.0f32.to_bits());
                let weights = [0.2125f32, 0.7154, 0.0721].map(|w| m.f32(w.to_bits()));
                let mut factor = [one; 2];
                for (k, rgb) in [title, channels].into_iter().enumerate() {
                    let mut luma = m.f32(0);
                    for (ch, w) in rgb.into_iter().zip(weights) {
                        let term = m.bin(c, Bin::Mul, ch, w);
                        luma = m.bin(c, Bin::Add, luma, term);
                    }
                    let luma = m.bin(c, Bin::SDiv, luma, output);
                    let luma = m.bin(c, Bin::Mul, luma, scale);
                    factor[k] = m.bin(c, Bin::Add, one, luma);
                }
                let ratio = m.bin(c, Bin::SDiv, factor[0], factor[1]);
                channels.map(|ch| m.bin(c, Bin::Mul, ch, ratio))
            }
            None => channels,
        };
        let blend = crate::emit::limit_blend() && resolve.owner.is_none();
        let channels = if limit.is_some() || blend {
            let words = crate::emit::LIMIT_BLEND_WORDS.map(|dword| self.host_word(RootType::Other(USER_REFLECTION_RESOLVE), 1, dword));
            let load = |lower: &mut Self, table: V, offset: u32| {
                let m = &mut lower.s.m;
                let offset = m.i32(offset);
                let address = m.bin(c, Bin::Add, table, offset);
                let index = m.bin(c, Bin::LShr, address, shift);
                let source = lower.s.heap_handle_at(c, index, false, false, (2, 0x409), false);
                lower.s.op(c, "textureLoad.f32", Attr::ReadOnly, lower.s.t.res_ret, 66, &[source, zero, cs[0], cs[1], iu, iu, iu, iu])
            };
            let probe = load(self, words[5], 0);
            let probe = [0, 1, 2].map(|k| self.s.m.extract(c, probe, k));
            let none = self.s.m.i32(0);
            let noted = [words[4], words[5]].map(|w| self.s.m.cmp(c, pred::NE, w, none));
            let channels = match (limit, scales) {
                (Some(factor), Some((scale, output))) => {
                    // The sample keeps its colour with at most `factor` times the luminance of the
                    // probe term `P`, the title's smooth estimate of the light this pixel reflects.
                    // Where the probe holds less, the limit is `REFLECTION_LIMIT_DARK / s` of the
                    // pre-exposed space: `1 / s` is where the resolve's `x / (1 + s·Y(x))` saturates.
                    let (scale, output) = (self.as_float(scale), self.as_float(output));
                    let m = &mut self.s.m;
                    let weights = [0.2125f32, 0.7154, 0.0721].map(|w| m.f32(w.to_bits()));
                    let [luma, smooth] = [channels, probe].map(|rgb| {
                        let mut luma = m.f32(0);
                        for (ch, w) in rgb.into_iter().zip(weights) {
                            let term = m.bin(c, Bin::Mul, ch, w);
                            luma = m.bin(c, Bin::Add, luma, term);
                        }
                        luma
                    });
                    let (factor, dark) = (m.f32(factor.to_bits()), m.f32(crate::emit::REFLECTION_LIMIT_DARK.to_bits()));
                    let top = m.bin(c, Bin::Mul, smooth, factor);
                    let least = m.bin(c, Bin::Mul, output, dark);
                    let least = m.bin(c, Bin::SDiv, least, scale);
                    let low = m.cmp(c, pred::OLT, top, least);
                    let top = m.select(c, low, least, top);
                    let over = m.cmp(c, pred::OGT, luma, top);
                    let over = m.bin(c, Bin::And, over, noted[1]);
                    let down = m.bin(c, Bin::SDiv, top, luma);
                    let one = m.f32(1.0f32.to_bits());
                    let down = m.select(c, over, down, one);
                    channels.map(|ch| m.bin(c, Bin::Mul, ch, down))
                }
                _ => channels,
            };
            if blend {
                // `t = saturate(a · r + b)` as `CS_GenerateMaterialMasks` makes it: r is the alpha of
                // table dword 96, (a, b) the frame constants 0x100/0x104 where bit 3 of the green of
                // the masks pass' stencil is set, else 0x108/0x10c. The resolve's own scene table and
                // stencil (dword 56) are other views, so the host gives the masks pass' view. The
                // masks' view term is left out: on the bench floor the roughness term alone gives the
                // title's traced share per roughness bin.
                let f32t = self.s.t.f32;
                let i32t = self.s.t.i32;
                let roughness = load(self, base, 4 * ROUGHNESS);
                let stencil = load(self, words[4], 0);
                let m = &mut self.s.m;
                let rough = m.extract(c, roughness, 3);
                let stencil = m.extract(c, stencil, 1);
                let stencil = m.cast(c, Cast::Bitcast, stencil, i32t);
                let (three, one) = (m.i32(3), m.i32(1));
                let bit = m.bin(c, Bin::LShr, stencil, three);
                let bit = m.bin(c, Bin::And, bit, one);
                let first = m.cmp(c, pred::NE, bit, none);
                let [a0, b0, a1, b1] = [words[0], words[1], words[2], words[3]].map(|w| m.cast(c, Cast::Bitcast, w, f32t));
                let a = m.select(c, first, a0, a1);
                let b = m.select(c, first, b0, b1);
                let term = m.bin(c, Bin::Mul, a, rough);
                let term = m.bin(c, Bin::Add, term, b);
                let (lo, hi) = (m.f32(0), m.f32(1.0f32.to_bits()));
                let above = m.cmp(c, pred::OGT, term, lo);
                let term = m.select(c, above, term, lo);
                let below = m.cmp(c, pred::OLT, term, hi);
                let term = m.select(c, below, term, hi);
                let noted = m.bin(c, Bin::And, noted[0], noted[1]);
                let term = m.select(c, noted, term, lo);
                [0, 1, 2].map(|k| {
                    let step = m.bin(c, Bin::Sub, probe[k], channels[k]);
                    let step = m.bin(c, Bin::Mul, step, term);
                    m.bin(c, Bin::Add, channels[k], step)
                })
            } else {
                channels
            }
        } else {
            channels
        };
        let word = self.reflection_rgb9e5(channels);
        #[cfg(feature = "diagnostics")]
        let word = if reflection_stripes_enabled() {
            let m = &mut self.s.m;
            let period_mask = m.i32(REFLECTION_STRIPE_PERIOD - 1);
            let x = m.bin(c, Bin::And, cs[0], period_mask);
            let width = m.i32(REFLECTION_STRIPE_WIDTH);
            let in_stripe = m.cmp(c, pred::IULT, x, width);
            let phase_bit = m.i32(REFLECTION_STRIPE_BIT);
            let phase = m.bin(c, Bin::And, extent, phase_bit);
            let zero = m.i32(0);
            let marked = m.cmp(c, pred::NE, phase, zero);
            let suppress = m.bin(c, Bin::And, marked, in_stripe);
            let red_mask = m.i32(!0x1ff);
            let without_red = m.bin(c, Bin::And, word, red_mask);
            m.select(c, suppress, without_red, word)
        } else {
            word
        };
        let output = self.handle(site, src, false, (0x1002, 0x405))?;
        let all_channels = self.s.m.i8(15);
        self.s.op(c, "textureStore.i32", Attr::NoUnwind, self.s.t.void, 67,
            &[output, cs[0], cs[1], iu, word, word, word, word, all_channels]);
        self.end_guarded(at, &[]);
        let c = self.cur;
        let yes = self.s.m.bool(true);
        let original = self.s.m.bin(c, Bin::Xor, replace, yes);
        Ok(Some(guard.map_or(original, |g| self.s.m.bin(c, Bin::And, g, original))))
    }

    fn reflection_rgb9e5(&mut self, rgb: [V; 3]) -> V {
        let c = self.cur;
        let m = &mut self.s.m;
        let i32t = self.s.t.i32;
        let f32t = self.s.t.f32;
        let zero = m.f32(0);
        let limit = m.f32(65408.0f32.to_bits());
        let rgb = rgb.map(|channel| {
            let positive = m.cmp(c, pred::OGT, channel, zero);
            let channel = m.select(c, positive, channel, zero);
            let over = m.cmp(c, pred::OGT, channel, limit);
            m.select(c, over, limit, channel)
        });
        let rg = m.cmp(c, pred::OGT, rgb[0], rgb[1]);
        let top = m.select(c, rg, rgb[0], rgb[1]);
        let blue = m.cmp(c, pred::OGT, rgb[2], top);
        let top = m.select(c, blue, rgb[2], top);
        let mantissa_bits = m.i32(23);
        let top_bits = m.cast(c, Cast::Bitcast, top, i32t);
        let exponent = m.bin(c, Bin::LShr, top_bits, mantissa_bits);
        let bias = m.i32(111);
        let small = m.cmp(c, pred::IULT, exponent, bias);
        let unbiased = m.bin(c, Bin::Sub, exponent, bias);
        let zero_word = m.i32(0);
        let exponent = m.select(c, small, zero_word, unbiased);
        let scale_bias = m.i32(151);
        let scale = |m: &mut super::super::bitcode::Module, exponent| {
            let bits = m.bin(c, Bin::Sub, scale_bias, exponent);
            let bits = m.bin(c, Bin::Shl, bits, mantissa_bits);
            m.cast(c, Cast::Bitcast, bits, f32t)
        };
        let initial_scale = scale(m, exponent);
        let mantissa = m.bin(c, Bin::Mul, top, initial_scale);
        let rounding = m.f32(511.5f32.to_bits());
        let advance = m.cmp(c, pred::OGE, mantissa, rounding);
        let advance = m.cast(c, Cast::ZExt, advance, i32t);
        let exponent = m.bin(c, Bin::Add, exponent, advance);
        let scale = scale(m, exponent);
        let half = m.f32(0.5f32.to_bits());
        let mantissas = rgb.map(|channel| {
            let mantissa = m.bin(c, Bin::Mul, channel, scale);
            let rounded = m.bin(c, Bin::Add, mantissa, half);
            m.cast(c, Cast::FpToUi, rounded, i32t)
        });
        let green_shift = m.i32(9);
        let blue_shift = m.i32(18);
        let exp_shift = m.i32(27);
        let green = m.bin(c, Bin::Shl, mantissas[1], green_shift);
        let blue = m.bin(c, Bin::Shl, mantissas[2], blue_shift);
        let exponent = m.bin(c, Bin::Shl, exponent, exp_shift);
        let rg = m.bin(c, Bin::Or, mantissas[0], green);
        let rgb = m.bin(c, Bin::Or, rg, blue);
        m.bin(c, Bin::Or, rgb, exponent)
    }
}

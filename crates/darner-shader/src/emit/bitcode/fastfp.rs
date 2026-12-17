//! `DARNER_FAST_FP` (`emit::fast_fp`): which f32 binary operations the writer gives LLVM's
//! `fast` flags. Everything but: what the position, depth, render-target and viewport index,
//! clip and cull outputs are computed from (a pass that tests depth for equality needs the
//! same bits every time), what a NaN or infinity test reads, quotients, and sums and
//! products of a value that may be an infinity (`log2(0) * 0.25` into `exp2` is 0 by
//! design). Credits: `NOTICE.md`.
//!
//! With the switch off nothing here runs: the module is written as before.

/// DXIL semantic kinds whose outputs' cones stay strict: position (3), render-target and
/// viewport array index (4, 5), clip and cull distance (6, 7), depth,
/// depth less-equal and greater-equal (17 to 19).
pub(crate) fn strict_kind(kind: u32) -> bool {
    matches!(kind, 3..=7 | 17..=19)
}

// The writer's strict cone and `fast` decision live in `bitcode.rs` (merged with the
// VODKA 0.7.5 optimizer port's stricter class-input / FMad handling); this module keeps
// the semantic-kind table and its tests.

#[cfg(test)]
mod tests {
    use super::super::{Attr, Bin, Module, V, pred};

    /// A module with a float input `x` (a load) in block 0.
    fn module() -> (Module, usize, V) {
        let mut m = Module::default();
        let b = m.new_block();
        let f32t = m.float();
        let g = m.global("x", f32t, 3);
        let x = m.load(b, g);
        (m, b, x)
    }

    fn index(v: V) -> usize {
        match v {
            V::Inst(i) => i as usize,
            _ => panic!("not an instruction"),
        }
    }

    #[test]
    fn plain_arithmetic_is_fast_and_negation_is_not() {
        let (mut m, b, x) = module();
        let two = m.f32(2f32.to_bits());
        let zero = m.f32(0);
        let mul = m.bin(b, Bin::Mul, x, two);
        let add = m.bin(b, Bin::Add, mul, x);
        let neg = m.bin(b, Bin::Sub, zero, add);
        let strict = m.strict_fp_insts();
        assert!(m.fast_bin(index(mul) as u32, &strict));
        assert!(m.fast_bin(index(add) as u32, &strict));
        assert!(!m.fast_bin(index(neg) as u32, &strict));
    }

    #[test]
    fn quotients_and_arithmetic_on_possible_infinities_stay_strict() {
        let (mut m, b, x) = module();
        let one = m.f32(1f32.to_bits());
        let div = m.bin(b, Bin::SDiv, one, x);
        let after = m.bin(b, Bin::Mul, div, x);
        let f32t = m.float();
        let i32t = m.int(32);
        let fty = m.func_ty(f32t, vec![i32t, f32t]);
        let log = m.function("dx.op.unary.f32", fty, Some(Attr::ReadNone), false);
        let op = m.i32(23);
        let l = m.call(b, log, vec![op, x]);
        let quarter = m.f32(0.25f32.to_bits());
        let scaled = m.bin(b, Bin::Mul, l, quarter);
        let other = m.bin(b, Bin::Mul, x, quarter);
        let strict = m.strict_fp_insts();
        for v in [div, after, scaled] {
            assert!(strict[index(v)]);
        }
        assert!(!strict[index(other)]);
    }

    #[test]
    fn a_nan_test_keeps_its_cone() {
        let (mut m, b, x) = module();
        let two = m.f32(2f32.to_bits());
        let y = m.bin(b, Bin::Mul, x, two);
        let z = m.bin(b, Bin::Add, y, two);
        let _ = m.cmp(b, pred::UNO, z, z);
        let w = m.bin(b, Bin::Add, x, two);
        let strict = m.strict_fp_insts();
        assert!(strict[index(y)] && strict[index(z)]);
        assert!(!strict[index(w)]);
    }

    #[test]
    fn only_the_strict_outputs_cone_stays_strict() {
        let (mut m, b, x) = module();
        let two = m.f32(2f32.to_bits());
        let pos = m.bin(b, Bin::Mul, x, two);
        let colour = m.bin(b, Bin::Add, x, two);
        let void = m.void();
        let (i32t, i8t, f32t) = (m.int(32), m.int(8), m.float());
        let fty = m.func_ty(void, vec![i32t, i32t, i32t, i8t, f32t]);
        let store = m.function("dx.op.storeOutput.f32", fty, Some(Attr::NoUnwind), false);
        let (op, row, col) = (m.i32(5), m.i32(0), m.i8(0));
        for (sig, v) in [(0, pos), (1, colour)] {
            let sig = m.i32(sig);
            m.call(b, store, vec![op, sig, row, col, v]);
        }
        m.set_strict_outputs(vec![0]);
        let strict = m.strict_fp_insts();
        assert!(strict[index(pos)]);
        assert!(!strict[index(colour)]);
    }

    #[test]
    fn the_strict_kinds() {
        let kinds: Vec<u32> = (0..32).filter(|&k| super::strict_kind(k)).collect();
        assert_eq!(kinds, [3, 4, 5, 6, 7, 17, 18, 19]);
    }
}

//! Local regression tests for loading-art credit, without starting the game.
#[path = "../src/reload_phase_rule.rs"]
mod rule;

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

const MIB: u64 = 1 << 20;
const CAP: u64 = 32 * MIB;
const BLOCK: u64 = MIB / 8;

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn replay(seed: u64) {
    let count = AtomicU64::new(0);
    let mut random = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    let mut active = Vec::new();
    let mut pending = Vec::new();
    let mut accepted = 0;
    let mut rejected = 0;
    let mut released = 0;
    for step in 0..400 {
        let n = next(&mut random);
        if n % 17 < 12 {
            let bytes = (1 + n % (16 + seed % 49)) * BLOCK;
            let before = count.load(Relaxed);
            let result = rule::Reservation::new(&count, bytes, CAP);
            assert_eq!(result.is_some(), bytes <= CAP - before, "seed {seed}, step {step}");
            if let Some(ticket) = result {
                assert_eq!(ticket.bytes(), bytes);
                active.push(ticket);
                accepted += 1;
            } else {
                assert_eq!(count.load(Relaxed), before);
                rejected += 1;
            }
        } else if !active.is_empty() {
            let idx = (n as usize / 17) % active.len();
            let before = count.load(Relaxed);
            pending.push(active.swap_remove(idx));
            assert_eq!(count.load(Relaxed), before, "queueing is not completion");
        }
        if n % 19 == 0 && !pending.is_empty() {
            let before = count.load(Relaxed);
            let old = pending.remove(0);
            let bytes = old.bytes();
            drop(old);
            assert_eq!(count.load(Relaxed), before - bytes);
            released += 1;
        }
        let live = count.load(Relaxed);
        let independently_summed: u64 = active.iter().chain(&pending).map(|ticket| ticket.bytes()).sum();
        assert_eq!(live, independently_summed);
        assert!(live <= CAP);
        let need = rule::art_reclaim_needed(live);
        if live < 16 * MIB {
            assert_eq!(need, 0);
        } else {
            assert!(need <= 8 * MIB);
            assert!(live - need >= 12 * MIB);
            if live <= 20 * MIB { assert_eq!(live - need, 12 * MIB); }
        }
    }
    assert!(accepted > 0 && rejected > 0 && released > 0, "scenario coverage, seed {seed}");
    drop((active, pending));
    assert_eq!(count.load(Relaxed), 0);
}

macro_rules! scenarios {
    ($($name:ident = $seed:literal,)*) => { $(#[test] fn $name() { replay($seed); })* };
}

scenarios! {
    scenario_001 = 1,
    scenario_002 = 2,
    scenario_003 = 3,
    scenario_004 = 4,
    scenario_005 = 5,
    scenario_006 = 6,
    scenario_007 = 7,
    scenario_008 = 8,
    scenario_009 = 9,
    scenario_010 = 10,
    scenario_011 = 11,
    scenario_012 = 12,
    scenario_013 = 13,
    scenario_014 = 14,
    scenario_015 = 15,
    scenario_016 = 16,
    scenario_017 = 17,
    scenario_018 = 18,
    scenario_019 = 19,
    scenario_020 = 20,
    scenario_021 = 21,
    scenario_022 = 22,
    scenario_023 = 23,
    scenario_024 = 24,
    scenario_025 = 25,
    scenario_026 = 26,
    scenario_027 = 27,
    scenario_028 = 28,
    scenario_029 = 29,
    scenario_030 = 30,
    scenario_031 = 31,
    scenario_032 = 32,
    scenario_033 = 33,
    scenario_034 = 34,
    scenario_035 = 35,
    scenario_036 = 36,
    scenario_037 = 37,
    scenario_038 = 38,
    scenario_039 = 39,
    scenario_040 = 40,
    scenario_041 = 41,
    scenario_042 = 42,
    scenario_043 = 43,
    scenario_044 = 44,
    scenario_045 = 45,
    scenario_046 = 46,
    scenario_047 = 47,
    scenario_048 = 48,
    scenario_049 = 49,
    scenario_050 = 50,
    scenario_051 = 51,
    scenario_052 = 52,
    scenario_053 = 53,
    scenario_054 = 54,
    scenario_055 = 55,
    scenario_056 = 56,
    scenario_057 = 57,
    scenario_058 = 58,
    scenario_059 = 59,
    scenario_060 = 60,
    scenario_061 = 61,
    scenario_062 = 62,
    scenario_063 = 63,
    scenario_064 = 64,
    scenario_065 = 65,
    scenario_066 = 66,
    scenario_067 = 67,
    scenario_068 = 68,
    scenario_069 = 69,
    scenario_070 = 70,
    scenario_071 = 71,
    scenario_072 = 72,
    scenario_073 = 73,
    scenario_074 = 74,
    scenario_075 = 75,
    scenario_076 = 76,
    scenario_077 = 77,
    scenario_078 = 78,
    scenario_079 = 79,
    scenario_080 = 80,
    scenario_081 = 81,
    scenario_082 = 82,
    scenario_083 = 83,
    scenario_084 = 84,
    scenario_085 = 85,
    scenario_086 = 86,
    scenario_087 = 87,
    scenario_088 = 88,
    scenario_089 = 89,
    scenario_090 = 90,
    scenario_091 = 91,
    scenario_092 = 92,
    scenario_093 = 93,
    scenario_094 = 94,
    scenario_095 = 95,
    scenario_096 = 96,
    scenario_097 = 97,
    scenario_098 = 98,
    scenario_099 = 99,
    scenario_100 = 100,
}

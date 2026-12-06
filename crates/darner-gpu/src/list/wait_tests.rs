//! The title's waits for memory values (`list::ValueWait`): a 32-bit wait
//! compares the word through the title's mask with `DARNER_WAIT_MASK=1`
//! (larp v1.1.0, its `list/wait_tests.rs` `masks_the_observed_word_only`),
//! and the whole word as before without it. larp's GPU test of the same
//! (`wait32_mask_on_guest_queues`) needs host queue support Darner does not
//! have, and is not here.

use super::ValueWait;

/// What a 32-bit wait compared before the mask was read (main 8f2b058b's
/// `holds_for`): the low halves of the word and of the reference.
fn old_holds_for(comparison: u32, reference: u64, value: u64) -> bool {
    let (value, reference) = (value & 0xFFFF_FFFF, reference & 0xFFFF_FFFF);
    match comparison {
        1 => false,
        2 => value < reference,
        3 => value == reference,
        4 => value <= reference,
        5 => value > reference,
        6 => value != reference,
        7 => value >= reference,
        _ => true,
    }
}

const EDGES: [u64; 7] = [
    0,
    1,
    0xFFFF,
    u32::MAX as u64,
    0x0000_0002_ABCD_0001,
    0xFFFF_FFFF_0000_0000,
    u64::MAX,
];

#[test]
fn masks_the_observed_word_only() {
    let word = 0x0000_0002_ABCD_0001_u64;
    let wait = ValueWait {
        address: std::ptr::from_ref(&word) as u64,
        comparison: 3,
        reference: 1,
        mask: Some(0xffff),
    };
    assert!(wait.met());
    assert!(wait.holds_for(word));
    assert_eq!(wait.place().1, 4);

    let unmasked_reference = ValueWait {
        reference: 0xABCD_0001,
        ..wait
    };
    assert!(!unmasked_reference.met());
    assert!(!unmasked_reference.holds_for(word));

    let zero_mask = ValueWait {
        mask: Some(0),
        ..wait
    };
    assert!(!zero_mask.holds_for(u64::MAX));
    let zero_reference = ValueWait {
        reference: 0,
        ..zero_mask
    };
    assert!(zero_reference.holds_for(u64::MAX));
}

/// The reference is not masked: one with bits outside the mask is never
/// equal to the masked word, whatever the word holds.
#[test]
fn a_reference_outside_the_mask_never_matches() {
    let wait = ValueWait {
        address: 0,
        comparison: 3,
        reference: 0x1_0001,
        mask: Some(0xFFFF),
    };
    for value in EDGES.into_iter().chain([0x1_0001, 0x0001]) {
        assert!(!wait.holds_for(value), "{value:#x}");
    }
    // Not equal holds for every word instead.
    let differs = ValueWait { comparison: 6, ..wait };
    assert!(EDGES.into_iter().all(|v| differs.holds_for(v)));
}

/// With the switch off, a 32-bit wait is recorded with the whole word as
/// its mask and the reference cut to 32 bits (`wait_value_masked`,
/// `wait_value`): it decides as main did, for every comparison and the
/// edge values, high bits in the word and the reference included.
#[test]
fn switch_off_compares_as_before() {
    for comparison in 0..=9 {
        for reference in EDGES {
            let wait = ValueWait {
                address: 0,
                comparison,
                reference: u64::from(reference as u32),
                mask: Some(u32::MAX),
            };
            for value in EDGES {
                assert_eq!(
                    wait.holds_for(value),
                    old_holds_for(comparison, reference, value),
                    "comparison {comparison} reference {reference:#x} value {value:#x}"
                );
            }
        }
    }
}

/// A 64-bit wait has no mask: it reads and compares all 64 bits.
#[test]
fn a_64_bit_wait_compares_the_whole_value() {
    let word = 0x0000_0002_0000_0001_u64;
    let wait = ValueWait {
        address: std::ptr::from_ref(&word) as u64,
        comparison: 3,
        reference: word,
        mask: None,
    };
    assert_eq!(wait.place().1, 8);
    assert!(wait.met());
    assert!(!ValueWait { reference: 1, ..wait }.met());
}

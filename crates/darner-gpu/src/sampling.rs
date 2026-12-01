//! Deterministic selection for GPU measurements. Hashing the sequence avoids
//! repeatedly selecting the same passes when a frame's length divides the
//! sampling period. The caller retains that period as the sample's weight.

pub(crate) fn selected(sequence: u64, period: u32) -> bool {
    let mut x = sequence.wrapping_add(0x9e3779b97f4a7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    (x ^ (x >> 31)).is_multiple_of(u64::from(period.max(1)))
}

#[cfg(test)]
mod tests {
    use super::selected;

    #[test]
    fn repeated_frames_do_not_always_select_the_same_passes() {
        for position in 0..64u64 {
            let n = (0..2048).filter(|frame| selected(frame * 64 + position, 16)).count();
            assert!((64..196).contains(&n), "position {position}: {n} samples");
        }
        assert!((0..1024).all(|sequence| selected(sequence, 1)));
    }
}

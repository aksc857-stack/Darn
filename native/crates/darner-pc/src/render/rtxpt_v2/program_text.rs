//! Rolling-hash substring matcher for GTA VI shader containers (ported from `darner-gpu`).

const BASE: u64 = 0x0000_0100_0000_01B3;

pub(crate) const fn hash(bytes: &[u8]) -> u64 {
    let mut h = 0u64;
    let mut i = 0;
    while i < bytes.len() {
        h = h.wrapping_mul(BASE).wrapping_add(bytes[i] as u64);
        i += 1;
    }
    h
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Text {
    len: usize,
    hash: u64,
}

impl Text {
    pub(crate) const fn new(len: usize, hash: u64) -> Self {
        Self { len, hash }
    }

    pub(crate) fn is_in(self, bytes: &[u8]) -> bool {
        self.any_at(bytes, |_| true)
    }

    pub(crate) fn any_at(self, bytes: &[u8], mut at: impl FnMut(usize) -> bool) -> bool {
        let n = self.len;
        if n == 0 || bytes.len() < n {
            return false;
        }
        let top = (1..n).fold(1u64, |p, _| p.wrapping_mul(BASE));
        let mut h = hash(&bytes[..n]);
        if h == self.hash && at(0) {
            return true;
        }
        for i in n..bytes.len() {
            h = h
                .wrapping_sub((bytes[i - n] as u64).wrapping_mul(top))
                .wrapping_mul(BASE)
                .wrapping_add(bytes[i] as u64);
            if h == self.hash && at(i + 1 - n) {
                return true;
            }
        }
        false
    }
}

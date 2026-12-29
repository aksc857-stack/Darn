// SPDX-License-Identifier: GPL-3.0-or-later
//! Diagnostic world-space cache for the reflected local-light component
//! at secondary diffuse hits. Only witness frames reach this CPU prototype.
//! Never seed a new frame with another sample from that same frame. Compare
//! a lookup with fresh tracing, without feeding an estimate back to RR.
pub(super) const N: usize = 2048;
pub(super) type Record = [u32; 20];
pub(super) const BYTES: usize = N * size_of::<Record>();
const SLOTS: usize = 8192;
const INTERVAL: u64 = 60;

#[derive(Clone, Copy, Default)]
struct Entry {
    point: [f32; 3],
    normal: [f32; 3],
    surface: [u32; 6],
    light: [u32; 4],
    radiance: [f32; 3],
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn difference(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|i| a[i] - b[i])
}

impl Entry {
    fn from_record(w: &Record) -> Option<Self> {
        let v = |i: usize| [w[i], w[i + 1], w[i + 2]].map(f32::from_bits);
        let point = v(0);
        let normal = v(4);
        let radiance = v(16);
        if w[19] != 1
            || w[7] > 1
            || !point.iter().all(|v| v.is_finite() && v.abs() < 1e6)
            || !(0.999..=1.001).contains(&dot(normal, normal))
            || !radiance.iter().all(|v| v.is_finite() && *v >= 0.0)
        {
            return None;
        }
        Some(Self {
            point,
            normal,
            surface: [w[3], w[7], w[8], w[9], w[10], w[11]],
            light: [w[12], w[13], w[14], w[15]],
            radiance,
        })
    }

    fn cell(&self) -> [i32; 3] {
        self.point.map(|v| (v * 4.0).floor() as i32)
    }

    fn index(&self) -> usize {
        let [x, y, z] = self.cell().map(|n| n as u32);
        (x.wrapping_mul(73856093)
            ^ y.wrapping_mul(19349663)
            ^ z.wrapping_mul(83492791)
            ^ self.surface[2].wrapping_mul(2654435761)) as usize
            & (SLOTS - 1)
    }
}

#[derive(Debug)]
enum Miss {
    Empty,
    Collision,
    Surface,
    Plane,
    Visibility,
    Lamp,
}

pub(super) struct Cache {
    // Includes non-overlapping same-frame checks against another point.
    pub(super) stats: [usize; 10],
    data: Box<[Option<Entry>]>,
    last: Option<(u64, [f32; 3])>,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            stats: [0; 10],
            data: vec![None; SLOTS].into_boxed_slice(),
            last: None,
        }
    }
}

impl Cache {
    fn lookup(&self, sample: &Entry) -> Result<[f32; 3], Miss> {
        let old = self.data[sample.index()].ok_or(Miss::Empty)?;
        if old.cell() != sample.cell() {
            return Err(Miss::Collision);
        }
        if old.surface != sample.surface {
            return Err(Miss::Surface);
        }
        let d = difference(sample.point, old.point);
        if dot(old.normal, sample.normal) <= 0.995
            || dot(d, d) >= 0.04
            || dot(old.normal, d).abs() >= 0.005
        {
            return Err(Miss::Plane);
        }
        if old.light[3] != sample.light[3] {
            return Err(Miss::Visibility);
        }
        if old.light != sample.light {
            return Err(Miss::Lamp);
        }
        Ok(old.radiance)
    }

    fn agrees(cached: [f32; 3], sample: &Entry) -> bool {
        let delta = difference(cached, sample.radiance);
        let scale = dot(sample.radiance, sample.radiance).max(1e-8);
        dot(delta, delta) <= scale * 0.01
    }

    pub(super) fn observe(&mut self, frame: u64, eye: [f32; 3], records: &[Record]) -> [usize; 4] {
        self.stats = [0; 10];
        let mut counts = [0; 4];
        if !eye.iter().all(|x| x.is_finite()) || records.is_empty() {
            self.data.fill(None);
            self.last = None;
            return counts;
        }
        let adjacent = self.last.is_some_and(|(tick, prior)| {
            let d = difference(prior, eye);
            tick.checked_add(INTERVAL) == Some(frame) && dot(d, d) < 4.0
        });
        for sample in records.iter().filter_map(Entry::from_record) {
            counts[0] += 1;
            if !adjacent {
                self.stats[0] += 1;
                continue;
            }
            match self.lookup(&sample) {
                Ok(cached) => {
                    counts[1] += 1;
                    counts[2] += usize::from(Self::agrees(cached, &sample));
                }
                Err(reason) => self.stats[1 + reason as usize] += 1,
            }
        }
        self.data.fill(None);
        for sample in records.iter().filter_map(Entry::from_record) {
            let i = sample.index();
            if self.data[i].is_none() {
                self.data[i] = Some(sample);
                counts[3] += 1;
            } else {
                // A separate spatial holdout. Never report these as reuse
                // across frames or compare a record with its own value.
                self.stats[7] += 1;
                if let Ok(cached) = self.lookup(&sample) {
                    self.stats[8] += 1;
                    self.stats[9] += usize::from(Self::agrees(cached, &sample));
                }
            }
        }
        self.last = Some((frame, eye));
        counts
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_current_matching_secondary_surface_can_reuse_light() {
        let mut x = [0; 20];
        x[0] = 0.1f32.to_bits();
        x[6] = 1f32.to_bits();
        x[8] = 21;
        x[12] = 5;
        x[16] = 2f32.to_bits();
        x[19] = 1;
        let mut c = Cache::default();
        let eye = [0.; 3];
        assert_eq!(c.observe(60, eye, &[x, x]), [2, 0, 0, 1]);
        assert_eq!(c.stats, [2, 0, 0, 0, 0, 0, 0, 1, 1, 1]);
        let mut y = x;
        y[0] = 0.12f32.to_bits();
        assert_eq!(c.observe(120, [0.25, 0., 0.], &[y]), [1, 1, 1, 1]);
        // A stale value must not be used to validate itself.
        y[16] = 4f32.to_bits();
        assert_eq!(c.observe(180, eye, &[y]), [1, 1, 0, 1]);
        for (index, value) in [
            (12, 7),
            (15, 4),
            (3, 2),
            (7, 1),
            (8, 9),
            (9, 2),
            (10, 2),
            (11, 3),
            (2, 0.01f32.to_bits()),
            (6, (-1f32).to_bits()),
            (0, (-0.02f32).to_bits()),
        ] {
            let mut other = y;
            other[index] = value;
            assert!(c.lookup(&Entry::from_record(&other).unwrap()).is_err());
        }
        let mut changed = y;
        changed[12] ^= 1;
        assert_eq!(c.observe(240, eye, &[changed])[1], 0);
        assert_eq!(c.stats[6], 1);
        assert_eq!(c.observe(360, eye, &[y])[1], 0);
        assert_eq!(c.stats[0], 1);
        assert_eq!(c.observe(420, [50., 0., 0.], &[y])[1], 0);
        assert_eq!(c.observe(120, [50., 0., 0.], &[y])[1], 0);
        c.observe(180, eye, &[]);
        assert_eq!(c.observe(240, eye, &[x])[1], 0);
        x[2] = f32::NAN.to_bits();
        assert!(Entry::from_record(&x).is_none());
    }
}

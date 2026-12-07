use std::sync::{Mutex, OnceLock};
use std::time::Instant;

#[derive(Clone, Copy)]
pub struct Sample {
    pub frame: u64,
    pub position: [f32; 3],
    pub forward: [f32; 3],
    pub observed: Instant,
}

static SIZE: OnceLock<[u32; 2]> = OnceLock::new();
static LATEST: Mutex<Option<Sample>> = Mutex::new(None);

pub fn arm(size: [u32; 2]) {
    let _ = SIZE.set(size);
}

pub(crate) fn requested() -> bool {
    SIZE.get().is_some()
}

pub fn latest() -> Option<Sample> {
    *LATEST.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn record(frame: u64, viewport: [f32; 2], view: &super::rr::View) {
    let Some(size) = SIZE.get() else { return };
    if !viewport.into_iter().zip(size).all(|(extent, pixels)| (extent - *pixels as f32).abs() < 0.5) {
        return;
    }
    let mut latest = LATEST.lock().unwrap_or_else(|e| e.into_inner());
    if latest.is_none_or(|sample| sample.frame <= frame) {
        *latest = Some(Sample {
            frame,
            position: view.position,
            forward: std::array::from_fn(|axis| -view.view_to_world[2][axis]),
            observed: Instant::now(),
        });
    }
}

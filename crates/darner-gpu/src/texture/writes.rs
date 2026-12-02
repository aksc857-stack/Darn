//! GPU-written mip ownership for deferred uploads. Adapted from the
//! submission-order approach in lobomfz/VIctory-xmem 2039e43 (lucalocastro).
//! A strict WARP reproduction here copied mip 1, then submitted an earlier
//! recorded CPU upload: the old whole-texture guard left mip 0 zero-filled.
//!
//! DARNER_GPU_WRITTEN_MIPS=1 is opt-in and requires prelude uploads. A list's
//! writes become visible only after its own prelude has been planned. Tickets
//! hold the exact host copy, and an epoch prevents an abandoned older mapping's
//! ticket from marking a new use of that copy. Unknown writes or more than 64
//! subresources retain whole-texture protection instead of losing the guard.
//! A fresh GPU atlas initialised with zeros remains opaque: untouched bytes
//! in its reused title allocation are not evidence of CPU-authored mip data.

use std::sync::{Arc, Mutex};
use crate::host::HostList;
use crate::object::This;
use crate::resource::HostTexture;
use windows::Win32::Graphics::Direct3D12::*;

pub(crate) fn on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = crate::asked_for!("DARNER_GPU_WRITTEN_MIPS") && super::prelude_uploads();
        if on { tracing::info!("GPU-written mip preservation enabled for deferred uploads (DARNER_GPU_WRITTEN_MIPS)"); }
        on
    })
}

pub(super) fn note_upload(mask: Mask, first: u32, parts: usize) {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    let kept = (0..parts).filter(|&i| first.checked_add(i as u32).is_some_and(|sub| mask.contains(sub))).count();
    if kept == 0 { return; }
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let n = COUNT.fetch_add(1, Relaxed) + 1;
    if n <= 8 || n.is_power_of_two() {
        tracing::info!(n, gpu_levels_kept = kept, cpu_levels_queued = parts - kept,
            "deferred texture upload preserves submitted GPU-written subresources");
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(crate) struct Mask { bits: u64, all: bool }

impl Mask {
    fn merge(&mut self, other: Self) { self.bits |= other.bits; self.all |= other.all; }
    pub(super) fn contains(self, sub: u32) -> bool {
        self.all || 1u64.checked_shl(sub).is_some_and(|bit| self.bits & bit != 0)
    }
    pub(super) fn covers(self, first: u32, count: usize) -> bool {
        count != 0 && (self.all || (count <= 64 && (0..count).all(|i| {
            first.checked_add(i as u32).is_some_and(|sub| self.contains(sub))
        })))
    }
}

#[derive(Default)]
struct Inner { epoch: u64, recorded: bool, opaque: bool, submitted: Mask }

pub(crate) struct State { count: u32, inner: Mutex<Inner> }

#[derive(Clone, Copy)]
pub(crate) struct Ticket { epoch: u64, mask: Mask }

impl State {
    pub(crate) fn of(desc: &D3D12_RESOURCE_DESC) -> Self {
        let layers = if desc.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE3D { 1 } else { u32::from(desc.DepthOrArraySize).max(1) };
        Self { count: u32::from(desc.MipLevels).max(1) * layers, inner: Mutex::default() }
    }

    fn begin(inner: &mut Inner, renew: bool) {
        if renew { *inner = Inner { epoch: inner.epoch.wrapping_add(1), ..Default::default() }; }
    }

    fn record(&self, sub: Option<u32>, renew: bool) -> Ticket {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::begin(&mut inner, renew);
        inner.recorded = true;
        let mask = match sub {
            Some(sub) if self.count <= 64 && sub < self.count => Mask { bits: 1 << sub, all: false },
            // Whole copies, unsupported counts and extra/unknown planes all
            // keep the conservative protection; never silently drop a write.
            _ => Mask { bits: 0, all: true },
        };
        Ticket { epoch: inner.epoch, mask }
    }

    fn opaque(&self, renew: bool) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::begin(&mut inner, renew);
        inner.opaque = true;
    }

    pub(crate) fn submit(&self, ticket: Ticket) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.epoch == ticket.epoch { inner.submitted.merge(ticket.mask); }
    }

    fn submitted(&self) -> Option<Mask> {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        (inner.recorded && !inner.opaque).then_some(inner.submitted)
    }
}

pub(crate) struct Pending { pub(crate) copy: Arc<HostTexture>, pub(crate) ticket: Ticket }

impl Pending {
    pub(crate) fn join(&mut self, copy: &Arc<HostTexture>, ticket: Ticket) -> bool {
        if Arc::ptr_eq(&self.copy, copy) && self.ticket.epoch == ticket.epoch {
            self.ticket.mask.merge(ticket.mask);
            true
        } else { false }
    }
}

/// Mark the legacy ownership and the new state under the same lock. Readers
/// cannot observe a newly registered resource with an old epoch's mip mask.
pub(super) fn opaque(resource: This) -> bool {
    if !on() { return super::mark_host_written(resource as usize); }
    let copy = crate::resource::made_copy(resource);
    let mut set = super::HOST_WRITTEN.write().unwrap_or_else(|e| e.into_inner());
    let new = set.get_or_insert_with(Default::default).insert(resource as usize);
    if let Some(copy) = copy { copy.gpu_written.opaque(new); }
    new
}

/// Existing copy/resolve call sites provide the host subresource they write.
pub(crate) fn copied_into(list: &HostList, resource: This, sub: Option<u32>) {
    if !on() {
        super::host_written(resource);
        super::host_write_listed(list, resource);
        return;
    }
    let copy = crate::resource::made_copy(resource);
    let (new, ticket) = {
        let mut set = super::HOST_WRITTEN.write().unwrap_or_else(|e| e.into_inner());
        let new = set.get_or_insert_with(Default::default).insert(resource as usize);
        (new, copy.as_ref().map(|copy| copy.gpu_written.record(sub, new)))
    };
    super::note_host_written(resource, new);
    if let (Some(copy), Some(ticket)) = (copy, ticket) { list.note_texture_copy(copy, ticket); }
    // Preserve the existing inline/movie/bake upload predicate path.
    super::host_write_listed(list, resource);
}

/// None retains the old whole-texture guard for unknown or external writes.
pub(super) fn snapshot(resource: This, copy: &HostTexture) -> Option<Mask> {
    let set = super::HOST_WRITTEN.read().unwrap_or_else(|e| e.into_inner());
    if !set.as_ref().is_some_and(|set| set.contains(&(resource as usize))) {
        return Some(Mask::default());
    }
    copy.gpu_written.submitted()
}

pub(super) fn can_upload(resource: This, copy: &HostTexture, first: u32) -> bool {
    let first = first.saturating_sub(copy.base);
    snapshot(resource, copy).is_some_and(|mask| !mask.covers(first, copy.gpu_written.count.saturating_sub(first) as usize))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn texture_state(mips: u16, layers: u16) -> State {
        State::of(&D3D12_RESOURCE_DESC { Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            MipLevels: mips, DepthOrArraySize: layers, ..Default::default() })
    }
    #[test]
    fn only_submitted_copies_own_levels_and_old_epochs_cannot_return() {
        let state = texture_state(3, 1);
        let small = state.record(Some(2), true);
        assert_eq!(state.submitted(), Some(Mask::default()));
        state.submit(small);
        assert_eq!(state.submitted(), Some(Mask { bits: 4, all: false }));
        let fresh = state.record(Some(0), true);
        state.submit(small);
        assert_eq!(state.submitted(), Some(Mask::default()));
        state.submit(fresh);
        assert_eq!(state.submitted(), Some(Mask { bits: 1, all: false }));
        state.opaque(false);
        assert_eq!(state.submitted(), None);
    }
    #[test]
    fn arrays_ranges_and_unsupported_counts_keep_conservative_protection() {
        let state = texture_state(4, 2);
        let last = state.record(Some(7), true);
        state.submit(last);
        let mask = state.submitted().unwrap();
        assert!(mask.covers(7, 1));
        assert!(!mask.covers(3, 1));
        assert!(!mask.covers(0, 8));
        assert!(!mask.covers(u32::MAX, 2));
        let big = texture_state(4, 17);
        big.submit(big.record(Some(64), true));
        assert!(big.submitted().unwrap().covers(0, 68));
        let plane = texture_state(4, 1);
        plane.submit(plane.record(Some(5), true));
        assert!(plane.submitted().unwrap().covers(0, 4));
    }
}

//! Read-only metadata for slow refresh observations. No GPU calls, memory
//! queries, lazy initialisation or shadow locks: these are properties already
//! recorded by the copy machinery. Atomic fields are a diagnostic snapshot,
//! never an ownership decision. Source write-combining stays unknown until the
//! renderer itself has queried it (wc: 0 unknown, 1 no, 2 yes).

use super::{CardCpu, Shadow};
use std::sync::atomic::Ordering::Relaxed;

#[derive(Clone, Copy, Debug)]
pub(crate) struct RefreshInfo {
    pub(crate) id: u64,
    pub(crate) start: u64,
    pub(crate) bytes: u64,
    pub(crate) window: bool,
    pub(crate) cpu: &'static str,
    pub(crate) gpu: &'static str,
    pub(crate) fallback_bytes: u64,
    pub(crate) source_wc: u8,
    pub(crate) watched: u8,
    pub(crate) pending: bool,
    pub(crate) written: bool,
    pub(crate) mirror_off: bool,
}

impl Shadow {
    pub(crate) fn refresh_info(&self) -> RefreshInfo {
        let cpu = match self.card.as_ref().map(|c| &c.staging) {
            Some(CardCpu::Shared(_)) => "resource",
            Some(CardCpu::Private { .. }) => "private",
            Some(CardCpu::File { .. }) => "file",
            Some(CardCpu::Lazy { .. }) => "lazy",
            None => "single-side",
        };
        let gpu = if self.place.is_some() { "in-place" }
            else if self.mapped { "mapped-local" }
            else if self.card.as_ref().is_some_and(|c| c.paged.is_some()) { "tiled" }
            else if self.card.as_ref().is_some_and(|c| c.system) { "system" }
            else if self.card.is_some() { "device-local" }
            else { "single-side-unqueried" };
        RefreshInfo { id: self.id, start: self.start, bytes: self.len, window: self.window,
            cpu, gpu, fallback_bytes: self.fallback.0, source_wc: self.wc.load(Relaxed),
            watched: self.watched.load(Relaxed), pending: self.has_pending.load(Relaxed),
            written: self.written.load(Relaxed),
            mirror_off: self.card.as_ref().is_some_and(|c| c.nomirror.off.load(Relaxed)) }
    }
}

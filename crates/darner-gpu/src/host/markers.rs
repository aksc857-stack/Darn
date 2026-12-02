//! Optional command ranges for external GPU profilers (`DARNER_GPU_MARKERS=1`).
//! The December 2026 RTX 4080 Nsight capture had frame-wide load stalls but no
//! title-command labels. Binding-to-binding timestamps also include helpers
//! and barriers. These ranges bracket the actual draw/dispatch/indirect call;
//! preparation, clamps and later depth work stay outside. A deferred indirect
//! run carries its label until it is recorded, rather than labelling its enqueue.
//!
//! No queries, fences, waits, state changes or shader substitutions are added.
//! Profiler timings still depend on overlap and instrumentation; a labelled
//! duration is not necessarily isolated shader execution time. Disabled calls
//! do not resolve the pipeline name or allocate text. Game-derived labels go
//! only into the command stream and external captures, never into source data.
//!
//! We use the legacy nul-terminated UTF-16 PIX marker format, metadata 0,
//! also used by HostList's DRED markers. Microsoft's format definitions:
//! https://github.com/microsoft/PixEvents/blob/main/include/pix3_win.h

use windows::Win32::Graphics::Direct3D12::ID3D12GraphicsCommandList;

const MAX_UNITS: usize = 1024;

pub(crate) fn on() -> bool { crate::asked_for!("DARNER_GPU_MARKERS") }

/// Owned by a deferred run, so a released or rebound pipeline cannot rename it.
pub(crate) struct Label(Box<[u16]>);

impl Label {
    pub(crate) fn new(kind: &str, name: &str) -> Option<Self> {
        on().then(|| Self::encode(kind, name))
    }

    fn encode(kind: &str, name: &str) -> Self {
        let mut text = Vec::with_capacity(MAX_UNITS.min(kind.len() + name.len() + 16));
        for ch in "Darner / ".chars().chain(kind.chars()).chain(" / ".chars()).chain(name.chars()) {
            // Keep a complete Unicode scalar and room for the trailing nul.
            if text.len() + ch.len_utf16() >= MAX_UNITS { break; }
            let mut units = [0; 2];
            text.extend_from_slice(if ch == '\0' { '?'.encode_utf16(&mut units) } else { ch.encode_utf16(&mut units) });
        }
        text.push(0);
        Self(text.into_boxed_slice())
    }
}

#[must_use = "keep the marker alive only around the command being labelled"]
pub(crate) struct Range<'a>(Option<&'a ID3D12GraphicsCommandList>);

/// The label is copied by BeginEvent; it need not survive the recording call.
pub(crate) fn begin_label<'a>(list: &'a ID3D12GraphicsCommandList, label: Option<&Label>) -> Range<'a> {
    let Some(label) = label else { return Range(None) };
    // SAFETY: callers record into an open list. The bounded, nul-terminated
    // UTF-16 payload is live for this call and copied by the runtime.
    unsafe { list.BeginEvent(0, Some(label.0.as_ptr().cast()), (label.0.len() * 2) as u32) };
    Range(Some(list))
}

pub(crate) fn begin<'a, 'n>(list: &'a ID3D12GraphicsCommandList, kind: &str,
    name: impl FnOnce() -> Option<&'n str>) -> Range<'a>
{
    let label = if on() { Some(Label::encode(kind, name().unwrap_or("unknown pipeline"))) } else { None };
    begin_label(list, label.as_ref())
}

impl Drop for Range<'_> {
    fn drop(&mut self) {
        if let Some(list) = self.0 {
            // SAFETY: the scope ends before the caller closes or resets the
            // list, matching exactly the BeginEvent issued by begin_label.
            unsafe { list.EndEvent() };
        }
    }
}

#[cfg(test)]
#[path = "markers_tests.rs"]
mod tests;

//! Host command validation and device-removal reports.
//!
//! Kept together so lightweight validation can be built without per-command
//! tracing. The current renderer always collects its removal context; enabling
//! validation must not turn that reporting off in ordinary builds.

use std::sync::{Mutex, OnceLock};
use std::sync::atomic::Ordering;
use anyhow::Context;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::Interface;
use super::{Host, HostList, host, now_us, SUBMITTING, RETIREMENTS, STARTED, FINISHED, TRAIL, ALIVE, LISTS, PRELUDES_ALIVE, landing_waits_note, thread_id_of_submitter};
#[cfg(feature = "diagnostics")]
use super::{indirects, list_number, LIST_NOTES};

pub(super) struct Settings {
    debug: bool,
    strict: bool,
    pub(super) software: bool,
}

impl Settings {
    pub(super) fn requested() -> anyhow::Result<Self> {
        Self::checked(
            cfg!(any(feature = "diagnostics", feature = "gpu-validation")),
            crate::switch::on("DARNER_D3D12_DEBUG"),
            crate::asked_for!("DARNER_D3D12_ERROR_ABORT"),
            crate::switch::on("DARNER_D3D12_WARP"),
        )
    }

    fn checked(supported: bool, debug: bool, strict: bool, software: bool) -> anyhow::Result<Self> {
        // A software-only test must never fall through to hardware just because
        // the caller picked a binary without the validation feature.
        anyhow::ensure!(supported || !(debug || strict || software),
            "D3D12 validation or software selection requested in a build without gpu-validation or diagnostics; refusing device creation");
        Ok(Self { debug: debug || strict, strict, software })
    }

    pub(super) fn enable(&self) -> anyhow::Result<()> {
        if self.debug {
            // SAFETY: enable the process-local debug layer before any device.
            unsafe {
                let mut layer: Option<ID3D12Debug> = None;
                match D3D12GetDebugInterface(&mut layer) {
                    Ok(()) => {
                        anyhow::ensure!(!self.strict || layer.is_some(),
                            "required D3D12 debug layer returned no interface");
                        if let Some(layer) = &layer {
                            layer.EnableDebugLayer();
                            tracing::info!(strict = self.strict, "D3D12 command validation enabled");
                        }
                    }
                    Err(e) if self.strict => return Err(e).context(
                        "required D3D12 debug layer unavailable; refusing an unvalidated device"),
                    Err(e) => tracing::warn!(error = %e, "no D3D12 debug layer"),
                }
                // Preserve the existing opt-in GPU validation mode; ordinary
                // command validation does not instrument shaders.
                if crate::switch::on("DARNER_D3D12_GBV")
                    && let Some(layer) = &layer
                {
                    if let Ok(d1) = layer.cast::<ID3D12Debug1>() {
                        d1.SetEnableGPUBasedValidation(true);
                    }
                    if let Ok(d2) = layer.cast::<ID3D12Debug2>() {
                        d2.SetGPUBasedValidationFlags(D3D12_GPU_BASED_VALIDATION_FLAGS_DISABLE_STATE_TRACKING);
                    }
                    tracing::info!("GPU-based validation on");
                }
            }
        }
        enable_removal_data();
        Ok(())
    }
}

pub(super) struct Messages {
    queue: Option<ID3D12InfoQueue>,
    strict: bool,
    read: Mutex<Read>,
}

#[derive(Default)]
struct Read {
    next: u64,
    first_error: Option<String>,
}

impl Messages {
    pub(super) fn new(device: &ID3D12Device, settings: &Settings) -> anyhow::Result<Self> {
        let queue = if settings.debug {
            match device.cast::<ID3D12InfoQueue>() {
                Ok(queue) => Some(queue),
                Err(e) if settings.strict => return Err(e).context(
                    "required D3D12 info queue unavailable; refusing an unvalidated device"),
                Err(_) => None,
            }
        } else { None };
        if settings.strict && let Some(queue) = &queue {
            // Cold pipeline libraries emit a warning for every missing entry
            // before compiling it normally. The first rework game check filled
            // the history with those warnings (ID 971, 2026-12-01). Keep only
            // fatal severities in strict mode: never clear or overwrite errors
            // to make room for nonfatal messages. Ordinary debug logging still
            // retains warnings. This changes storage, not API validation.
            let mut nonfatal = [D3D12_MESSAGE_SEVERITY_WARNING,
                D3D12_MESSAGE_SEVERITY_INFO, D3D12_MESSAGE_SEVERITY_MESSAGE];
            let filter = D3D12_INFO_QUEUE_FILTER {
                DenyList: D3D12_INFO_QUEUE_FILTER_DESC {
                    NumSeverities: nonfatal.len() as u32,
                    pSeverityList: nonfatal.as_mut_ptr(),
                    ..Default::default()
                },
                ..Default::default()
            };
            // SAFETY: D3D12 copies these filter entries during the call; the
            // severity array and filter are valid for its whole duration.
            unsafe { queue.AddStorageFilterEntries(&filter) }
                .context("preserving required D3D12 error history")?;
            // SAFETY: a live debug queue; this bounds stored messages, not GPU work.
            unsafe { queue.SetMessageCountLimit(1024) }
                .context("bounding required D3D12 validation history")?;
        }
        Ok(Self { queue, strict: settings.strict, read: Mutex::new(Read::default()) })
    }

    pub(super) fn is_none(&self) -> bool { self.queue.is_none() }

    pub(super) fn check_startup(&self) -> anyhow::Result<()> {
        if self.strict && let Some(error) = self.read() {
            anyhow::bail!("Direct3D validation refused host initialisation: {error}");
        }
        Ok(())
    }

    fn read(&self) -> Option<String> {
        let queue = self.queue.as_ref()?;
        let mut read = self.read.lock().unwrap_or_else(|e| e.into_inner());
        let mut first_error = None;
        // SAFETY: the queue reports each message's size; the buffer is aligned
        // for D3D12_MESSAGE and its description remains alive while inspected.
        unsafe {
            let count = queue.GetNumStoredMessages();
            if self.strict && count < read.next {
                first_error = Some("D3D12 validation history was cleared outside the host logger".to_owned());
            }
            for i in read.next..count {
                let mut size = 0;
                if queue.GetMessage(i, None, &mut size).is_err() || size == 0 {
                    if self.strict && first_error.is_none() {
                        first_error = Some(format!("D3D12 validation message {i} could not be sized"));
                    }
                    continue;
                }
                let mut buffer = vec![0u64; size.div_ceil(8)];
                let message = buffer.as_mut_ptr().cast::<D3D12_MESSAGE>();
                if queue.GetMessage(i, Some(message), &mut size).is_ok() {
                    let m = &*message;
                    let text = std::slice::from_raw_parts(m.pDescription, m.DescriptionByteLength);
                    let text = String::from_utf8_lossy(text);
                    let text = text.trim_end_matches('\0');
                    tracing::warn!(id = m.ID.0, severity = m.Severity.0, "D3D12: {text}");
                    if m.Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 && first_error.is_none() {
                        first_error = Some(text.to_owned());
                    }
                } else if self.strict && first_error.is_none() {
                    first_error = Some(format!("D3D12 validation message {i} could not be read"));
                }
            }
            if self.strict {
                // Clearing after a snapshot can erase an error another thread
                // appended during the read. Keep a bounded history instead,
                // advancing a cursor, and fail closed if any message was lost.
                // This works without ID3D12InfoQueue1, unavailable on the test
                // machine even with the private Agility 614 debug layer.
                let lost = queue.GetNumMessagesDiscardedByMessageCountLimit();
                if lost != 0 {
                    let overflow = format!("D3D12 validation history overflowed ({lost} messages lost)");
                    first_error = Some(match first_error {
                        Some(error) => format!("{error}; {overflow}"),
                        None => overflow,
                    });
                }
                read.next = count;
                if read.first_error.is_none() { read.first_error = first_error; }
                read.first_error.clone()
            } else {
                queue.ClearStoredMessages();
                first_error
            }
        }
    }
}

/// Check before queue execution, including copy and presentation queues which
/// do not need the residency wait in `before_send`. Never creates a device.
pub(crate) fn validate_submission() {
    if cfg!(any(feature = "diagnostics", feature = "gpu-validation"))
        && let Some(host) = super::made_host()
        && host.messages.strict
        && let Some(error) = host.log_messages()
    {
        super::fail(format_args!("Direct3D validation refused further submission: {error}"));
    }
}

/// What was going on when the host device went: whether a submission was
/// on the card, the pipeline library's state and the calls running in it,
/// and the trail.
pub(crate) fn removal_context() -> String {
    use std::fmt::Write;
    let now = now_us();
    let ms = |at: u64| now.saturating_sub(at) as f64 / 1000.0;
    // What the submitting thread was doing says nothing of the card: submissions sent before
    // (the relay's flights) may still be on it. Players read "nothing of ours was running" as
    // an idle card while 24 submissions were in flight (#303, TheBen on #297).
    let started = STARTED.load(Ordering::Relaxed);
    let finished = FINISHED.load(Ordering::Relaxed);
    // (`STARTED` counts a submission from the start of its preparing.)
    let doing = SUBMITTING[0].load(Ordering::Relaxed);
    let on_card = match started.saturating_sub(finished).saturating_sub(u64::from(doing == 1)) {
        0 => "nothing of ours was on the card".to_owned(),
        1 => "1 submission of ours was still on the card".to_owned(),
        n => format!("{n} submissions of ours were still on the card"),
    };
    let phase = match doing {
        0 => format!("between submissions ({on_card})"),
        1 => format!("preparing a submission ({on_card})"),
        2 => "waiting for the card to run a submission".to_owned(),
        _ => format!("copying back what a submission wrote ({on_card})"),
    };
    let mut text = format!(
        "the submitting thread was {phase}, of {} lists, for {:.1} ms; {}; objects let go at once {} and after a running submission {}; submissions started {} finished {}",
        SUBMITTING[1].load(Ordering::Relaxed),
        ms(SUBMITTING[2].load(Ordering::Relaxed)),
        crate::pipeline::library_removal_note(),
        RETIREMENTS[0].load(Ordering::Relaxed),
        RETIREMENTS[1].load(Ordering::Relaxed),
        started,
        finished,
    );
    let _ = write!(text, "{}", landing_waits_note(now, thread_id_of_submitter()));
    // Command allocators alive, one per host list and per prelude: on AMD cards each was said
    // to take about 1 MiB of the card's 2 GB aperture, filled by 1,000 to 1,600 lists at the
    // world-load burst (NominalDegu's traces, RX 6950 XT). Whether the losses here line up.
    let _ = write!(
        text,
        "; host lists alive {} ({} never used), preludes alive {}",
        ALIVE[0].load(Ordering::Relaxed),
        LISTS[3].load(Ordering::Relaxed),
        PRELUDES_ALIVE.load(Ordering::Relaxed)
    );
    let trail = TRAIL.lock().unwrap_or_else(|e| e.into_inner());
    let _ = write!(text, "; the last {} things done, newest last:", trail.len());
    for (at, thread, what) in trail.iter() {
        let _ = write!(text, "\n  {:.1} ms before, thread {thread}: {what}", ms(*at));
    }
    text
}

/// Says [`removal_context`] in the log, once, with the removal reason and
/// the device-removed data the runtime kept ([`dred_kept`]: the faulting
/// address in every build, breadcrumbs with hardware ray tracing): called by
/// whoever finds the host device removed. Always: a crash path.
pub(crate) fn log_removal_context() {
    static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if SAID.swap(true, Ordering::AcqRel) {
        // Another thread found the device gone first and is writing this.
        // Waiting for it (a while at most, in case it waits for a lock held
        // here): returning at once let this thread's failure end the process
        // before the report was in the log (5 of 13 losses on an RTX 3090).
        let since = std::time::Instant::now();
        while !DONE.load(Ordering::Acquire) && since.elapsed() < std::time::Duration::from_secs(3) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        return;
    }
    say_removal_context();
    DONE.store(true, Ordering::Release);
}

fn say_removal_context() {
    tracing::error!("when the host device went: {}", removal_context());
    let Some(host) = host() else { return };
    // SAFETY: plain queries of a removed device.
    let reason = match unsafe { host.device.GetDeviceRemovedReason() } {
        Ok(()) => "none given (the device says it is not removed)".to_owned(),
        Err(e) => format!("{e}"),
    };
    let (faults, crumbs) = dred_kept();
    let data = host.removal_data(&[]);
    tracing::error!(
        "device removed: {reason}; device-removed data (faulting address kept {faults}, breadcrumbs kept {crumbs}){}",
        if data.is_empty() { "; none: no page fault recorded" } else { &data }
    );
}

/// What device-removed data the runtime is asked to keep, at the device's
/// making: `(faulting address, breadcrumbs)`. The faulting address in every
/// build (it costs next to nothing); breadcrumbs (which list stopped, at
/// which command) with the diagnostics switches, and with hardware ray
/// tracing (`DARNER_HW_RT=1`, whose device losses name nothing otherwise)
/// when asked for with `DARNER_D3D12_DRED=1` or `light`, in any build: on
/// an RTX 2080 Ti they took the card from 49 to 134 ms a frame.
/// `DARNER_D3D12_DRED=0`: none.
pub(crate) fn dred_kept() -> (bool, bool) {
    static KEPT: OnceLock<(bool, bool)> = OnceLock::new();
    *KEPT.get_or_init(|| {
        let asked = std::env::var_os("DARNER_D3D12_DRED");
        if asked.as_ref().is_some_and(|v| v == "0") {
            return (false, false);
        }
        let rt_crumbs = asked.is_some_and(|v| v == "1" || v == "light") && crate::hwrt::requested();
        (true, dred_on() || dred_light() || rt_crumbs)
    })
}

/// Whether device-removed data is on (`DARNER_D3D12_DRED`, diagnostics
/// builds).
pub(crate) fn dred_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| cfg!(feature = "diagnostics") && crate::switch::on("DARNER_D3D12_DRED") && !dred_faults() && !dred_light())
}

/// Breadcrumbs and the faulting address, but no markers and no texts
/// (`DARNER_D3D12_DRED=light`): which list a removed device stopped in, at
/// which of its commands, and the pipelines the list binds; formatting a text
/// for every command is what makes the whole of it slow.
pub(crate) fn dred_light() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        cfg!(any(feature = "diagnostics", feature = "gpu-validation")) && std::env::var_os("DARNER_D3D12_DRED").is_some_and(|v| v == "light")
    })
}

/// Any of the three.
pub(crate) fn dred_any() -> bool {
    dred_on() || dred_light() || dred_faults()
}

/// Whether only the faulting address of a removed device is kept
/// (`DARNER_D3D12_DRED=faults`): no breadcrumbs, no markers and no texts, so
/// it costs next to nothing and can stay on while the title is played.
pub(crate) fn dred_faults() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        cfg!(any(feature = "diagnostics", feature = "gpu-validation")) && std::env::var_os("DARNER_D3D12_DRED").is_some_and(|v| v == "faults")
    })
}

impl Host {
    /// With `DARNER_D3D12_DRED`: the faulting address and the allocations
    /// it lies in (by the names we give them) or the title memory copy just
    /// below it; for each list that did not finish, the command it stopped
    /// at and what the draws and dispatches in flight there run (or, in
    /// lists that never started, the pipelines they bind).
    pub(super) fn removal_data(&self, runs: &[&HostList]) -> String {
        let Ok(dred) = self.device.cast::<ID3D12DeviceRemovedExtendedData1>() else {
            return String::new();
        };
        let mut text = String::new();
        let mut fault_va = None;
        // SAFETY: the outputs are the runtime's, valid while the device
        // lives; nodes are walked as linked, histories have their counts.
        unsafe {
            let fault = dred.GetPageFaultAllocationOutput1();
            if fault.as_ref().is_ok_and(|f| f.PageFaultVA == 0) {
                // A hang (0x887A0006) is a timeout, not a bad address: no fault to name.
                text.push_str("; no page fault (a hang or a reset, not a bad address)");
            }
            if let Ok(fault) = fault
                && fault.PageFaultVA != 0
            {
                let va = fault.PageFaultVA;
                fault_va = Some(va);
                text.push_str(&format!("; page fault at {va:#x}"));
                for (what, head) in [
                    ("inside", fault.pHeadExistingAllocationNode),
                    ("inside freed", fault.pHeadRecentFreedAllocationNode),
                ] {
                    let mut names = Vec::new();
                    let mut node = head;
                    while let Some(n) = node.as_ref()
                        && names.len() < 8
                    {
                        let name = if n.ObjectNameW.is_null() {
                            "unnamed".to_owned()
                        } else {
                            n.ObjectNameW.to_string().unwrap_or_default()
                        };
                        names.push(format!("{name} (type {})", n.AllocationType.0));
                        node = n.pNext;
                    }
                    if !names.is_empty() {
                        text.push_str(&format!("; {what} {names:?}"));
                    }
                }
                text.push_str(&crate::shadow::near(va));
                text.push_str(&crate::descriptor::host::near_heaps(va));
                #[cfg(feature = "diagnostics")]
                text.push_str(&crate::book::at_loss(va));
            }
            // The plain output: the extended one (with marker texts) came
            // back without stopped lists on this host.
            if dred_faults() {
                return text;
            }
            // Breadcrumbs not asked for at the device's making: the runtime answers
            // DXGI_ERROR_UNSUPPORTED (0x887A0004), which says nothing about the loss.
            if !dred_kept().1 {
                text.push_str("; breadcrumbs not kept in this run");
                return text;
            }
            let crumbs = match dred.GetAutoBreadcrumbsOutput() {
                Ok(crumbs) => crumbs,
                Err(e) => {
                    text.push_str(&format!("; no breadcrumbs ({e})"));
                    return text;
                }
            };
            // Every list's progress (done/count), in the runtime's order.
            let mut progress = Vec::new();
            let mut node = crumbs.pHeadAutoBreadcrumbNode;
            while let Some(p) = node.as_ref() {
                let done = p.pLastBreadcrumbValue.as_ref().copied().unwrap_or(0);
                let ours = p.pCommandList.as_ref().map(|l| l.as_raw());
                let index = runs.iter().position(|r| Some(r.list.as_raw()) == ours);
                progress.push(format!("{done}/{} {index:?}", p.BreadcrumbCount));
                node = p.pNext;
            }
            text.push_str(&format!("; breadcrumbs (done/count, list) {progress:?}"));
            let mut plain = crumbs.pHeadAutoBreadcrumbNode;
            while let Some(p) = plain.as_ref() {
                let done = p.pLastBreadcrumbValue.as_ref().copied().unwrap_or(0);
                if done < p.BreadcrumbCount && !p.pCommandHistory.is_null() {
                    let history =
                        std::slice::from_raw_parts(p.pCommandHistory, p.BreadcrumbCount as usize);
                    text.push_str(&format!(
                        "; a list stopped at command {done} of {} (op {})",
                        p.BreadcrumbCount, history[done as usize].0
                    ));
                    let list = p.pCommandList.as_ref().map(|l| l.as_raw());
                    let run = runs.iter().find(|r| Some(r.list.as_raw()) == list);
                    let named = [
                        (!p.pCommandListDebugNameW.is_null()).then(|| p.pCommandListDebugNameW.to_string().unwrap_or_default()),
                        (!p.pCommandListDebugNameA.is_null()).then(|| {
                            std::ffi::CStr::from_ptr(p.pCommandListDebugNameA.cast()).to_string_lossy().into_owned()
                        }),
                    ]
                    .into_iter()
                    .flatten()
                    .next()
                    .unwrap_or_default();
                    text.push_str(&format!(" of \"{named}\""));
                    // Not one of the caller's: by the name.
                    #[cfg(feature = "diagnostics")]
                    let by_name = list_number(&named).and_then(|n| {
                        let all = LIST_NOTES.lock().unwrap_or_else(|e| e.into_inner());
                        all.get(&n).map(|(notes, pipelines, _)| (notes.upgrade(), pipelines.upgrade()))
                    });
                    #[cfg(feature = "diagnostics")]
                    let indirects = run.map(|r| r.indirects.clone()).or_else(|| {
                        let n = list_number(&named)?;
                        LIST_NOTES.lock().unwrap_or_else(|e| e.into_inner()).get(&n)?.2.upgrade()
                    });
                    #[cfg(not(feature = "diagnostics"))]
                    #[allow(clippy::type_complexity)]
                    let by_name: Option<(Option<()>, Option<std::sync::Arc<Mutex<std::collections::BTreeSet<String>>>>)> = None;
                    #[cfg(feature = "diagnostics")]
                    let noted = run.map(|r| r.notes.clone()).or_else(|| by_name.as_ref().and_then(|b| b.0.clone()));
                    let bound = run.map(|r| r.pipelines.clone()).or_else(|| by_name.as_ref().and_then(|b| b.1.clone()));
                    // The k-th marker command is the k-th note.
                    #[cfg(feature = "diagnostics")]
                    let markers: Vec<(u32, String)> = noted.map_or_else(Vec::new, |notes| {
                        let notes = notes.lock().unwrap_or_else(|e| e.into_inner());
                        history
                            .iter()
                            .enumerate()
                            .filter(|(_, op)| **op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER)
                            .zip(notes.iter())
                            .map(|((at, _), (note, range))| {
                                let place = fault_va.zip(*range).map(|(va, r)| fault_in(va, r));
                                (at as u32, format!("{note}{}", place.unwrap_or_default()))
                            })
                            .collect()
                    });
                    #[cfg(not(feature = "diagnostics"))]
                    let markers: Vec<(u32, String)> = Vec::new();
                    #[cfg(not(feature = "diagnostics"))]
                    let _ = fault_va;
                    if done > 0 {
                        text.push_str(&in_flight(history, &markers, done as usize));
                    }
                    #[cfg(feature = "diagnostics")]
                    if let Some(indirects) = indirects {
                        text.push_str(&indirects_around(history, done as usize, &indirects));
                    }
                    // (Without markers a list that stopped midway says what
                    // it may have been at only by what it binds.)
                    if (done == 0 || markers.is_empty())
                        && let Some(bound) = bound
                    {
                        let pipelines = bound.lock().unwrap_or_else(|e| e.into_inner());
                        text.push_str(&format!(", its pipelines {pipelines:?}"));
                    }
                }
                plain = p.pNext;
            }
        }
        text
    }

    /// Moves the debug layer's messages into our log. Strict validation keeps
    /// the first error even when an earlier reporting call already drained it.
    pub(crate) fn log_messages(&self) -> Option<String> {
        self.messages.read()
    }

}

/// For adapters without device-removed data (the software one): the last
/// commands each list of the failed submission noted (diagnostics, with
/// `DARNER_D3D12_DRED`).
pub(super) fn last_notes(runs: &[&HostList]) -> String {
    #[cfg(feature = "diagnostics")]
    {
        let mut text = String::new();
        for (i, r) in runs.iter().enumerate() {
            let notes = r.notes.lock().unwrap_or_else(|e| e.into_inner());
            for (n, _) in notes.iter().rev().take(6).rev() {
                text.push_str(&format!("; list {i} of {}, of its {}: {n}", runs.len(), notes.len()));
            }
        }
        text
    }
    #[cfg(not(feature = "diagnostics"))]
    {
        let _ = runs;
        String::new()
    }
}

/// Where the faulting address `va` lies against a range `(start, bytes)` a
/// command reads (diagnostics).
#[cfg(feature = "diagnostics")]
fn fault_in(va: u64, (start, bytes): (u64, u64)) -> String {
    let end = start + bytes;
    if va < start {
        format!(" (fault {:#x} below its source)", start - va)
    } else if va < end {
        format!(" (fault at source +{:#x})", va - start)
    } else {
        format!(" (fault {:#x} past its source's end)", va - end)
    }
}

/// The commands that may have been running where a list stopped at
/// command `done`: those between the barriers around it (work between
/// barriers overlaps on the GPU), by kind, and what the markers just
/// before them say (`HostList::note_op`: diagnostics builds with
/// device-removed data on).
/// For a list that stopped at command `done`: what the indirect executions
/// there ran, from the one before it to the next barrier (four at most), and
/// what the heap slots their user data names hold now.
#[cfg(feature = "diagnostics")]
fn indirects_around(history: &[D3D12_AUTO_BREADCRUMB_OP], done: usize, all: &indirects::Shared) -> String {
    let indirect = |op: &D3D12_AUTO_BREADCRUMB_OP| *op == D3D12_AUTO_BREADCRUMB_OP_EXECUTEINDIRECT;
    let all = all.lock().unwrap_or_else(|e| e.into_inner());
    let mut text = String::new();
    let mut shown = 0;
    let mesh = |op: &D3D12_AUTO_BREADCRUMB_OP| *op == D3D12_AUTO_BREADCRUMB_OP_DISPATCHMESH;
    for (at, op) in history.iter().enumerate().skip(done.saturating_sub(1)) {
        if shown == 4 || (at > done && *op == D3D12_AUTO_BREADCRUMB_OP_RESOURCEBARRIER) {
            break;
        }
        if !indirect(op) && !mesh(op) {
            continue;
        }
        shown += 1;
        let direct = mesh(op);
        let nth = if direct { indirects::before(history, at, mesh) } else { indirects::before(history, at, indirect) };
        let Some((what, words)) = all.nth(nth, direct) else {
            continue;
        };
        text.push_str(&format!("; command {at} ran {what}"));
        for (word, slot, what) in crate::descriptor::host::describe_slots(words) {
            text.push_str(&format!(", word {word} slot {slot}: {what}"));
        }
    }
    text
}

fn in_flight(history: &[D3D12_AUTO_BREADCRUMB_OP], markers: &[(u32, String)], done: usize) -> String {
    let barrier = |op: &D3D12_AUTO_BREADCRUMB_OP| *op == D3D12_AUTO_BREADCRUMB_OP_RESOURCEBARRIER;
    let from = history[..done].iter().rposition(barrier).map_or(0, |b| b + 1);
    let to = history[done..]
        .iter()
        .position(barrier)
        .map_or(history.len(), |b| (done + b).max(done + 1));
    let mut text = format!(", commands {from}..{to} between its barriers:");
    let mut shown = 0;
    // From just before the command the GPU had not finished: the first
    // twelve after the barrier named draws long done when a list of 79
    // mesh draws stopped at its 45th (run 41).
    for i in from.max(done.saturating_sub(4))..to {
        let op = history[i];
        if op == D3D12_AUTO_BREADCRUMB_OP_SETMARKER || shown == 12 {
            continue;
        }
        shown += 1;
        let marker = i
            .checked_sub(1)
            .filter(|&m| history[m] == D3D12_AUTO_BREADCRUMB_OP_SETMARKER)
            .and_then(|m| markers.iter().find(|(at, _)| *at as usize == m))
            .map_or("no marker", |(_, s)| s.as_str());
        text.push_str(&format!("; command {i} (op {}): {marker}", op.0));
    }
    text
}


fn enable_removal_data() {
    // SAFETY: process-local D3D12 diagnostic settings, before making the device.
    unsafe {
        // Diagnostics: device-removed data (the command that faulted, the
        // faulting address), read when the device is removed.
        let (faults, crumbs) = dred_kept();
        if faults || crumbs {
            let mut dred: Option<ID3D12DeviceRemovedExtendedDataSettings> = None;
            if D3D12GetDebugInterface(&mut dred).is_ok()
                && let Some(dred) = dred
            {
                if crumbs {
                    dred.SetAutoBreadcrumbsEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                }
                if faults {
                    dred.SetPageFaultEnablement(D3D12_DRED_ENABLEMENT_FORCED_ON);
                }
                tracing::info!(
                    faults,
                    breadcrumbs = crumbs,
                    markers = dred_on(),
                    "crash tracing on (device-removed data; DARNER_D3D12_DRED=0: off)"
                );
            } else {
                tracing::warn!("crash tracing asked for and not there: no device-removed data settings");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_cannot_silently_fall_back_in_an_ordinary_build() {
        for (debug, strict, software) in [(true, false, false), (false, true, false), (false, false, true)] {
            assert!(Settings::checked(false, debug, strict, software).is_err());
        }
        let plain = Settings::checked(false, false, false, false).unwrap();
        assert!(!plain.debug && !plain.strict && !plain.software);
        let strict = Settings::checked(true, false, true, true).unwrap();
        assert!(strict.debug && strict.strict && strict.software);
    }

    #[cfg(any(feature = "diagnostics", feature = "gpu-validation"))]
    fn software_host() -> &'static Host {
        assert!(crate::switch::on("DARNER_D3D12_WARP")
            && crate::switch::on("DARNER_D3D12_DEBUG")
            && crate::switch::on("DARNER_D3D12_ERROR_ABORT"));
        let made = super::super::create().unwrap_or_else(|e| panic!("validated software host: {e:#}"));
        super::super::HOST.set(Some(made)).unwrap_or_else(|_| panic!("test needs its own process"));
        let host = host().expect("published software host");
        // warp_adapter checks DXGI_ADAPTER_FLAG_SOFTWARE before making the
        // device. Check the actual selected device again before the fixture.
        // SAFETY: a read-only query on the retained adapter of the live host.
        let desc = unsafe { host.adapter.as_ref().expect("WARP adapter").GetDesc1() }.unwrap();
        assert_ne!(desc.Flags & windows::Win32::Graphics::Dxgi::DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32, 0);
        eprintln!("software adapter flags={:#x}, runtime={:?}", desc.Flags, crate::streamline::d3d12_core_path());
        assert_eq!(host.log_messages(), None, "clean host creation");
        host
    }

    #[cfg(any(feature = "diagnostics", feature = "gpu-validation"))]
    #[test]
    #[ignore = "own software-only process: DARNER_D3D12_WARP=1 DARNER_D3D12_DEBUG=1 DARNER_D3D12_ERROR_ABORT=1"]
    fn drained_validation_errors_still_refuse_submission() {
        let host = software_host();
        let info: ID3D12InfoQueue = host.device.cast().unwrap();
        // SAFETY: application messages only, with static descriptions; this
        // test records and submits no invalid D3D commands.
        unsafe { info.AddApplicationMessage(D3D12_MESSAGE_SEVERITY_WARNING,
            windows::core::s!("synthetic nonfatal validation warning")).unwrap(); }
        super::validate_submission();
        assert_eq!(host.log_messages(), None);

        // SAFETY: a static application message and a live info queue only.
        unsafe { info.AddApplicationMessage(D3D12_MESSAGE_SEVERITY_ERROR,
            windows::core::s!("synthetic validation refusal")).unwrap(); }
        let first = host.log_messages().expect("the reporter sees the error");
        assert!(first.contains("synthetic validation refusal"));
        // Reporting keeps a cursor rather than clearing the queue. No producer
        // can have its newly appended error erased by our reporting thread.
        // SAFETY: read-only message count on the retained queue.
        assert!(unsafe { info.GetNumStoredMessages() } >= 1);
        // SAFETY: simulate a second consumer clearing messages after reporting.
        unsafe { info.ClearStoredMessages(); }
        assert_eq!(host.log_messages().as_deref(), Some(first.as_str()));
        fn report(message: &str) -> ! { panic!("{message}") }
        super::super::on_failure(report);
        for _ in 0..2 {
            let reached_queue = std::cell::Cell::new(false);
            let refused = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                super::super::before_send(&host.queue);
                reached_queue.set(true);
            }));
            assert!(refused.is_err() && !reached_queue.get(), "error allowed a submission");
        }
    }

    #[cfg(any(feature = "diagnostics", feature = "gpu-validation"))]
    #[test]
    #[ignore = "own software-only process: DARNER_D3D12_WARP=1 DARNER_D3D12_DEBUG=1 DARNER_D3D12_ERROR_ABORT=1"]
    fn full_validation_history_refuses_unobserved_commands() {
        let host = software_host();
        let info: ID3D12InfoQueue = host.device.cast().unwrap();
        // SAFETY: capacity and synthetic errors only; no recorded GPU work.
        unsafe {
            info.SetMessageCountLimit(info.GetNumStoredMessages() + 1).unwrap();
            for _ in 0..2 {
                let _ = info.AddApplicationMessage(D3D12_MESSAGE_SEVERITY_ERROR,
                    windows::core::s!("an error filling the bounded history"));
            }
            assert!(info.GetNumMessagesDiscardedByMessageCountLimit() > 0);
        }
        let error = host.log_messages().expect("an incomplete history must fail closed");
        assert!(error.contains("history overflowed"), "{error}");
        fn report(message: &str) -> ! { panic!("{message}") }
        super::super::on_failure(report);
        assert!(std::panic::catch_unwind(super::validate_submission).is_err());
    }

    #[cfg(any(feature = "diagnostics", feature = "gpu-validation"))]
    #[test]
    #[ignore = "own software-only process: DARNER_D3D12_WARP=1 DARNER_D3D12_DEBUG=1 DARNER_D3D12_ERROR_ABORT=1"]
    fn reporting_preserves_messages_from_another_recording_thread() {
        let host = software_host();
        let info: ID3D12InfoQueue = host.device.cast().unwrap();
        // SAFETY: read-only query of the retained queue.
        let before = unsafe { info.GetNumStoredMessages() };
        std::thread::scope(|scope| {
            let info = info.clone();
            let writer = scope.spawn(move || {
                for _ in 0..64 {
                    // SAFETY: application messages with static descriptions;
                    // the thread owns a COM reference to the debug queue.
                    unsafe { info.AddApplicationMessage(D3D12_MESSAGE_SEVERITY_ERROR,
                        windows::core::s!("concurrent synthetic error")).unwrap(); }
                    std::thread::yield_now();
                }
            });
            for _ in 0..64 {
                let _ = host.log_messages();
                std::thread::yield_now();
            }
            writer.join().unwrap();
        });
        assert!(host.log_messages().is_some());
        // SAFETY: read-only queue count. A logger using ClearStoredMessages
        // loses this history, including possible concurrent fatal messages.
        assert_eq!(unsafe { info.GetNumStoredMessages() }, before + 64);
    }

    #[cfg(any(feature = "diagnostics", feature = "gpu-validation"))]
    #[test]
    #[ignore = "own software-only process: DARNER_D3D12_WARP=1 DARNER_D3D12_DEBUG=1 DARNER_D3D12_ERROR_ABORT=1"]
    fn nonfatal_messages_cannot_exhaust_fatal_validation_history() {
        let host = software_host();
        let info: ID3D12InfoQueue = host.device.cast().unwrap();
        // SAFETY: application-generated messages on the software device's
        // info queue only; no invalid command or GPU work is submitted.
        unsafe {
            let before = info.GetNumStoredMessages();
            for severity in [D3D12_MESSAGE_SEVERITY_WARNING, D3D12_MESSAGE_SEVERITY_INFO,
                D3D12_MESSAGE_SEVERITY_MESSAGE]
            {
                for _ in 0..2048 {
                    info.AddApplicationMessage(severity,
                        windows::core::s!("synthetic nonfatal cache message")).unwrap();
                }
            }
            assert_eq!(info.GetNumStoredMessages(), before);
            assert_eq!(info.GetNumMessagesDiscardedByMessageCountLimit(), 0);
            assert_eq!(host.log_messages(), None);
            super::validate_submission();
            for severity in [D3D12_MESSAGE_SEVERITY_ERROR, D3D12_MESSAGE_SEVERITY_CORRUPTION] {
                info.AddApplicationMessage(severity,
                    windows::core::s!("fatal message after the warning flood")).unwrap();
            }
            assert_eq!(info.GetNumStoredMessages(), before + 2, "both fatal severities must be retained");
        }
        assert!(host.log_messages().unwrap().contains("fatal message after the warning flood"));
        fn report(message: &str) -> ! { panic!("{message}") }
        super::super::on_failure(report);
        assert!(std::panic::catch_unwind(super::validate_submission).is_err());
    }
}

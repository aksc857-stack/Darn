//! Live mode-switching controller, synchronous control IPC, and 1-launch capture sequencer for RTXPT v2.
//!
//! Two runtime interfaces (both zero-overhead when unset):
//! 1. **Automated 1-launch capture suite** (`DARNER_RTXPT_V2_SUITE`, `DARNER_RTXPT_V2_SUITE_DIR`,
//!    `DARNER_RTXPT_V2_SUITE_START`): waits for the scene to settle once, then walks through every
//!    requested profile (`stock`, `neeat`, `balanced`, `restir-both`, `restir-pt`, `reference`, ...),
//!    captures exact consecutive PNG frames via `crate::screenshot::request`, measures steady-state
//!    frame time / FPS per mode, and atomically writes `<dir>/suite-done.json`.
//! 2. **Synchronous live control IPC** (`DARNER_RTXPT_V2_CONTROL_FILE=<path>`): polled every 2 frames
//!    when idle. Accepts multi-line command batches (`seq`, `profile`, `freeze`, `wait`, `probe`,
//!    `dump`, `audit`, `shot`), executes them sequentially waiting for every async GPU readback/flush,
//!    and atomically writes `<stem>.ack.json` when the entire batch completes.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

static CONTROL_ACTIVE: AtomicBool = AtomicBool::new(false);
/// Closed-loop virtual right-stick override for exact camera-yaw/pitch rotation (`spin`/`pitch`).
/// `u64::MAX` = inactive; otherwise `(x.to_bits() as u64) | ((y.to_bits() as u64) << 32)`.
static VIRTUAL_RIGHT_STICK: AtomicU64 = AtomicU64::new(u64::MAX);
/// Deterministic virtual left-stick override for movement repros (`walk` IPC command).
static VIRTUAL_LEFT_STICK: AtomicU64 = AtomicU64::new(u64::MAX);

/// Returns the active deterministic virtual left-stick `(x, y)` override, if any.
pub fn virtual_left_stick() -> Option<(f32, f32)> {
    let raw = VIRTUAL_LEFT_STICK.load(Ordering::Relaxed);
    if raw == u64::MAX {
        return None;
    }
    let x = f32::from_bits(raw as u32);
    let y = f32::from_bits((raw >> 32) as u32);
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

fn set_virtual_left_stick(stick: Option<(f32, f32)>) {
    let raw = match stick {
        Some((x, y)) if x.is_finite() && y.is_finite() => {
            u64::from(x.to_bits()) | (u64::from(y.to_bits()) << 32)
        }
        _ => u64::MAX,
    };
    VIRTUAL_LEFT_STICK.store(raw, Ordering::Relaxed);
}

/// Returns the active closed-loop virtual right-stick `(x, y)` override, if any.
/// Consumed by `darner-hle::modules::gameinput::script` on pad slot 0.
pub fn virtual_right_stick() -> Option<(f32, f32)> {
    let raw = VIRTUAL_RIGHT_STICK.load(Ordering::Relaxed);
    if raw == u64::MAX {
        return None;
    }
    let x = f32::from_bits(raw as u32);
    let y = f32::from_bits((raw >> 32) as u32);
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

fn set_virtual_right_stick(stick: Option<(f32, f32)>) {
    let raw = match stick {
        Some((x, y)) if x.is_finite() && y.is_finite() => {
            u64::from(x.to_bits()) | (u64::from(y.to_bits()) << 32)
        }
        _ => u64::MAX,
    };
    VIRTUAL_RIGHT_STICK.store(raw, Ordering::Relaxed);
}

fn live_camera_yaw_deg(render: [u32; 2]) -> Option<f32> {
    let view = crate::dlss::rr::latest_view(render)?;
    let m = view.world_to_view;
    let fx = m[0][2];
    let fy = m[1][2];
    if !fx.is_finite() || !fy.is_finite() || (fx * fx + fy * fy) < 1e-6 {
        return None;
    }
    Some(fy.atan2(fx).to_degrees())
}

fn live_camera_pitch_deg(render: [u32; 2]) -> Option<f32> {
    let view = crate::dlss::rr::latest_view(render)?;
    let m = view.world_to_view;
    let fx = -m[0][2];
    let fy = -m[1][2];
    let fz = -m[2][2];
    if !fx.is_finite() || !fy.is_finite() || !fz.is_finite() {
        return None;
    }
    let horiz = (fx * fx + fy * fy).sqrt();
    if horiz + fz.abs() < 1e-4 {
        return None;
    }
    Some(fz.atan2(horiz).to_degrees())
}

fn wrap_deg_180(mut d: f32) -> f32 {
    while d > 180.0 {
        d -= 360.0;
    }
    while d < -180.0 {
        d += 360.0;
    }
    d
}

/// Returns `true` when `DARNER_RTXPT_V2_CONTROL_FILE` is configured for this session.
pub(crate) fn is_control_active() -> bool {
    CONTROL_ACTIVE.load(Ordering::Relaxed)
}

#[derive(Clone, Debug, PartialEq)]
pub enum ControlCmd {
    Profile(String),
    Freeze(String),
    Wait(u32),
    Probe { px: Option<[u32; 2]>, out_path: Option<PathBuf> },
    Dump(PathBuf),
    Audit(PathBuf),
    Shot(PathBuf),
    /// Closed-loop camera-yaw rotation: spins exact `target_deg` degrees (positive = CCW/left,
    /// negative = CW/right) using live `rr::latest_view` yaw feedback, optionally capturing
    /// `shots + 1` screenshots at exact angular intervals (`0°, step, ..., target_deg`).
    Spin {
        target_deg: f32,
        shots: u32,
        prefix: Option<PathBuf>,
        speed: f32,
        dump_dir: Option<PathBuf>,
    },
    /// Closed-loop camera-pitch sweep to absolute `target_deg` (`+` up, `-` down) using live
    /// `rr::latest_view` pitch feedback with physical pitch-stop stall detection.
    Pitch {
        target_deg: f32,
        shots: u32,
        prefix: Option<PathBuf>,
        speed: f32,
    },
    /// Captures `frames` consecutive screenshots (`<prefix>_f01.png` .. `<prefix>_fNN.png`)
    /// for mandatory temporal flicker verification.
    Flicker {
        frames: u32,
        prefix: PathBuf,
    },
    /// Holds virtual left stick `(x, y)` for `frames` frames (walking/strafing repros, e.g.
    /// walking from kitchen to bed or walking outdoors), optionally capturing `shots` screenshots.
    Walk {
        x: f32,
        y: f32,
        frames: u32,
        shots: u32,
        prefix: Option<PathBuf>,
    },
    /// Captures a `DARNER_PROFILE_PASSES=1` GPU per-pass timestamp breakdown over `frames` frames
    /// and writes the canonical JSON report (`mean/p50/p95/max`) to `out_path`.
    GpuProfile {
        frames: u32,
        out_path: PathBuf,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ControlBatch {
    pub seq: Option<u64>,
    pub cmds: Vec<ControlCmd>,
}

/// Parses a multi-line control IPC file into an ordered [`ControlBatch`].
pub fn parse_control_batch(text: &str) -> ControlBatch {
    let mut seq = None;
    let mut cmds = Vec::new();
    for line in text.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if let Some(rest) = l.strip_prefix("seq ") {
            if let Ok(n) = rest.trim().parse::<u64>() {
                seq = Some(n);
            }
        } else if let Some(rest) = l.strip_prefix("wait ") {
            if let Ok(n) = rest.trim().parse::<u32>() {
                cmds.push(ControlCmd::Wait(n));
            }
        } else if let Some(rest) = l.strip_prefix("shot ") {
            let p = rest.trim();
            if !p.is_empty() {
                cmds.push(ControlCmd::Shot(PathBuf::from(p)));
            }
        } else if let Some(rest) = l.strip_prefix("dump ") {
            let p = rest.trim();
            if !p.is_empty() {
                cmds.push(ControlCmd::Dump(PathBuf::from(p)));
            }
        } else if let Some(rest) = l.strip_prefix("audit ") {
            let p = rest.trim();
            if !p.is_empty() {
                cmds.push(ControlCmd::Audit(PathBuf::from(p)));
            }
        } else if let Some(rest) = l.strip_prefix("probe ") {
            let r = rest.trim();
            if r.eq_ignore_ascii_case("off") || r.eq_ignore_ascii_case("none") {
                cmds.push(ControlCmd::Probe { px: None, out_path: None });
            } else {
                let mut parts = r.splitn(3, char::is_whitespace).filter(|s| !s.is_empty());
                if let (Some(xs), Some(ys)) = (parts.next(), parts.next())
                    && let (Ok(x), Ok(y)) = (xs.parse::<u32>(), ys.parse::<u32>())
                {
                    let out_path = parts
                        .next()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(PathBuf::from);
                    cmds.push(ControlCmd::Probe { px: Some([x, y]), out_path });
                }
            }
        } else if let Some(rest) = l.strip_prefix("spin ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if let Some(Ok(deg)) = parts.first().map(|s| s.parse::<f32>())
                && deg.is_finite()
                && deg.abs() >= 0.5
            {
                let shots = parts.get(1).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
                let prefix = parts
                    .get(2)
                    .filter(|s| **s != "-" && !s.is_empty())
                    .map(PathBuf::from);
                let speed = parts
                    .get(3)
                    .and_then(|s| s.parse::<f32>().ok())
                    .filter(|v| v.is_finite() && *v > 0.05 && *v <= 1.0)
                    .unwrap_or(0.85);
                let dump_dir = parts
                    .get(4)
                    .filter(|s| **s != "-" && !s.is_empty())
                    .map(PathBuf::from);
                cmds.push(ControlCmd::Spin {
                    target_deg: deg,
                    shots,
                    prefix,
                    speed,
                    dump_dir,
                });
            }
        } else if let Some(rest) = l.strip_prefix("pitch ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if let Some(Ok(deg)) = parts.first().map(|s| s.parse::<f32>())
                && deg.is_finite()
            {
                let shots = parts.get(1).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
                let prefix = parts
                    .get(2)
                    .filter(|s| **s != "-" && !s.is_empty())
                    .map(PathBuf::from);
                let speed = parts
                    .get(3)
                    .and_then(|s| s.parse::<f32>().ok())
                    .filter(|v| v.is_finite() && *v > 0.05 && *v <= 1.0)
                    .unwrap_or(0.85);
                cmds.push(ControlCmd::Pitch {
                    target_deg: deg.clamp(-89.0, 89.0),
                    shots,
                    prefix,
                    speed,
                });
            }
        } else if let Some(rest) = l.strip_prefix("flicker ") {
            let mut parts = rest.trim().splitn(2, char::is_whitespace);
            if let (Some(ns), Some(p)) = (parts.next(), parts.next())
                && let Ok(frames) = ns.parse::<u32>()
                && frames > 0
                && !p.trim().is_empty()
            {
                cmds.push(ControlCmd::Flicker {
                    frames,
                    prefix: PathBuf::from(p.trim()),
                });
            }
        } else if let Some(rest) = l.strip_prefix("walk ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if let (Some(Ok(x)), Some(Ok(y)), Some(Ok(frames))) = (
                parts.first().map(|s| s.parse::<f32>()),
                parts.get(1).map(|s| s.parse::<f32>()),
                parts.get(2).map(|s| s.parse::<u32>()),
            ) && x.is_finite()
                && y.is_finite()
                && frames > 0
            {
                let shots = parts.get(3).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0);
                let prefix = parts
                    .get(4)
                    .filter(|s| **s != "-" && !s.is_empty())
                    .map(PathBuf::from);
                cmds.push(ControlCmd::Walk {
                    x: x.clamp(-1.0, 1.0),
                    y: y.clamp(-1.0, 1.0),
                    frames,
                    shots,
                    prefix,
                });
            }
        } else if let Some(rest) = l.strip_prefix("freeze ") {
            let r = rest.trim();
            if !r.is_empty() {
                cmds.push(ControlCmd::Freeze(r.to_ascii_lowercase()));
            }
        } else if let Some(rest) = l.strip_prefix("gpuprofile ") {
            let mut parts = rest.trim().splitn(2, char::is_whitespace);
            if let (Some(ns), Some(p)) = (parts.next(), parts.next())
                && let Ok(frames) = ns.parse::<u32>()
                && frames > 0
                && !p.trim().is_empty()
            {
                cmds.push(ControlCmd::GpuProfile {
                    frames,
                    out_path: PathBuf::from(p.trim()),
                });
            }
        } else if let Some(rest) = l.strip_prefix("profile ") {
            let r = rest.trim();
            if !r.is_empty() {
                cmds.push(ControlCmd::Profile(r.to_string()));
            }
        } else {
            cmds.push(ControlCmd::Profile(l.to_string()));
        }
    }
    ControlBatch { seq, cmds }
}

/// Computes `<stem>.ack.json` next to `<ctrl_path>` (e.g. `ctrl.txt` -> `ctrl.ack.json`).
pub fn ack_path_for(ctrl_path: &Path) -> PathBuf {
    let stem = ctrl_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("ctrl");
    ctrl_path.with_file_name(format!("{stem}.ack.json"))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuiteStage {
    pub profile: String,
    pub settle_frames: u32,
    pub capture_frames: u32,
}

#[derive(Clone, Debug)]
struct StageResult {
    index: usize,
    profile: String,
    settle_frames: u32,
    capture_frames: u32,
    avg_frame_ms: f64,
    fps: f64,
    files: Vec<String>,
    gpu_profile: Option<crate::cardzones::PassProfileSnapshot>,
}

struct SuiteRunner {
    dir: PathBuf,
    start_frame: u64,
    stages: Vec<SuiteStage>,
    stage_idx: usize,
    stage_frame: u32,
    captured_in_stage: u32,
    stage_files: Vec<String>,
    steady_start_time: Option<Instant>,
    steady_frames: u32,
    steady_avg_ms: f64,
    steady_fps: f64,
    steady_locked: bool,
    profile_start_frame: u64,
    profile_end_frame: u64,
    results: Vec<StageResult>,
    drain_frames: u32,
    done: bool,
    render: [u32; 2],
    upscale: [u32; 2],
}

struct ActiveSpin {
    nominal_abs_deg: f32,
    target_abs_deg: f32,
    want_sign: f32,
    stick_sign: f32,
    speed: f32,
    shots: u32,
    prefix: Option<PathBuf>,
    dump_dir: Option<PathBuf>,
    dump_triggered: bool,
    next_shot_idx: u32,
    start_yaw: Option<f32>,
    prev_yaw: Option<f32>,
    cum_deg: f32,
    sign_checked: bool,
    frames: u32,
    started_at: Instant,
}

struct ActivePitch {
    target_deg: f32,
    want_sign: f32,
    stick_sign: f32,
    speed: f32,
    shots: u32,
    prefix: Option<PathBuf>,
    next_shot_idx: u32,
    start_pitch: Option<f32>,
    prev_pitch: Option<f32>,
    span_deg: f32,
    sign_checked: bool,
    stall_frames: u32,
    frames: u32,
    started_at: Instant,
}

struct ActiveFlicker {
    total_frames: u32,
    captured: u32,
    prefix: PathBuf,
}

struct ActiveWalk {
    x: f32,
    y: f32,
    total_frames: u32,
    elapsed_frames: u32,
    shots: u32,
    prefix: Option<PathBuf>,
    next_shot_idx: u32,
}

struct ActiveGpuProfile {
    start_frame: u64,
    end_frame: u64,
    remaining_frames: u32,
    drain_frames: u32,
    out_path: PathBuf,
}

struct ControlWatcher {
    path: PathBuf,
    last_content: String,
    queue: VecDeque<ControlCmd>,
    wait_remaining: u32,
    active_seq: Option<u64>,
    auto_seq: u64,
    batch_start_time: Option<Instant>,
    batch_start_frame: u64,
    needs_ack: bool,
    active_spin: Option<ActiveSpin>,
    active_pitch: Option<ActivePitch>,
    active_flicker: Option<ActiveFlicker>,
    active_walk: Option<ActiveWalk>,
    active_gpu_profile: Option<ActiveGpuProfile>,
    last_spin_err_deg: f32,
    last_pitch_deg: f32,
    anchor_yaw_deg: Option<f32>,
}

struct LiveState {
    upscale_frames: u64,
    suite: Option<SuiteRunner>,
    control: Option<ControlWatcher>,
}

static LIVE_STATE: OnceLock<Mutex<LiveState>> = OnceLock::new();

/// Parses `"stock:25:4,neeat:35:6,reference:64:1"` into ordered [`SuiteStage`] entries.
pub fn parse_suite_spec(raw: &str) -> Vec<SuiteStage> {
    let mut out = Vec::new();
    for tok in raw.split(',') {
        let t = tok.trim();
        if t.is_empty() {
            continue;
        }
        let mut parts = t.split(':').map(str::trim);
        let Some(profile) = parts.next().filter(|s| !s.is_empty()) else {
            continue;
        };
        let settle = parts
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(30)
            .max(1);
        let capture = parts
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(4)
            .clamp(1, 32);
        out.push(SuiteStage {
            profile: profile.to_ascii_lowercase(),
            settle_frames: settle,
            capture_frames: capture,
        });
    }
    out
}

fn init_state() -> LiveState {
    let suite = std::env::var("DARNER_RTXPT_V2_SUITE")
        .ok()
        .map(|raw| parse_suite_spec(&raw))
        .filter(|stages| !stages.is_empty())
        .map(|stages| {
            let dir = std::env::var("DARNER_RTXPT_V2_SUITE_DIR")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("rtxpt-v2-suite"));
            let _ = std::fs::create_dir_all(&dir);
            let start_frame = std::env::var("DARNER_RTXPT_V2_SUITE_START")
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(240);
            tracing::info!(
                dir = %dir.display(),
                start_frame,
                stages = stages.len(),
                "RTXPT v2 live 1-launch capture suite armed"
            );
            SuiteRunner {
                dir,
                start_frame,
                stages,
                stage_idx: 0,
                stage_frame: 0,
                captured_in_stage: 0,
                stage_files: Vec::new(),
                steady_start_time: None,
                steady_frames: 0,
                steady_avg_ms: 0.0,
                steady_fps: 0.0,
                steady_locked: false,
                profile_start_frame: 0,
                profile_end_frame: 0,
                results: Vec::new(),
                drain_frames: 0,
                done: false,
                render: [0, 0],
                upscale: [0, 0],
            }
        });

    let control = std::env::var("DARNER_RTXPT_V2_CONTROL_FILE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(|p| {
            CONTROL_ACTIVE.store(true, Ordering::Relaxed);
            tracing::info!(path = %p, "RTXPT v2 synchronous control IPC armed");
            ControlWatcher {
                path: PathBuf::from(p),
                last_content: String::new(),
                queue: VecDeque::new(),
                wait_remaining: 0,
                active_seq: None,
                auto_seq: 0,
                batch_start_time: None,
                batch_start_frame: 0,
                needs_ack: false,
                active_spin: None,
                active_pitch: None,
                active_flicker: None,
                active_walk: None,
                active_gpu_profile: None,
                last_spin_err_deg: 0.0,
                last_pitch_deg: 0.0,
                anchor_yaw_deg: None,
            }
        });

    LiveState {
        upscale_frames: 0,
        suite,
        control,
    }
}

fn write_control_ack(ctrl: &ControlWatcher, frame: u64) {
    let seq = ctrl.active_seq.unwrap_or(ctrl.auto_seq);
    let elapsed_ms = ctrl
        .batch_start_time
        .map_or(0.0, |t| t.elapsed().as_secs_f64() * 1000.0);
    let frames = frame.saturating_sub(ctrl.batch_start_frame);
    let fps = if frames > 0 && elapsed_ms > 1.0 {
        (frames as f64) * 1000.0 / elapsed_ms
    } else {
        0.0
    };
    let ack_path = ack_path_for(&ctrl.path);
    let tmp_path = ack_path.with_extension("json.tmp");
    let json = format!(
        "{{\n  \"seq\": {},\n  \"frame\": {},\n  \"profile\": \"{}\",\n  \"fps\": {:.2},\n  \"elapsed_ms\": {:.1},\n  \"hot_reloads\": {},\n  \"spin_err_deg\": {:.2},\n  \"pitch_deg\": {:.2}\n}}\n",
        seq,
        frame,
        json_escape(super::active_profile_name()),
        fps,
        elapsed_ms,
        super::hot_reload_count(),
        ctrl.last_spin_err_deg,
        ctrl.last_pitch_deg,
    );
    if let Some(parent) = ack_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let res = std::fs::write(&tmp_path, json.as_bytes())
        .and_then(|()| std::fs::rename(&tmp_path, &ack_path))
        .or_else(|_| std::fs::write(&ack_path, json.as_bytes()));
    if let Err(e) = res {
        tracing::warn!(error = %e, path = %ack_path.display(), "RTXPT v2 failed writing control ack");
    } else {
        tracing::info!(
            seq,
            frame,
            profile = super::active_profile_name(),
            hot_reloads = super::hot_reload_count(),
            path = %ack_path.display(),
            "RTXPT v2 control IPC batch complete"
        );
    }
}

fn async_ops_busy() -> bool {
    super::dumper::is_dump_busy()
        || super::mat_audit::is_audit_busy()
        || super::is_probe_busy()
        || crate::screenshot::any_pending()
}

fn step_control(ctrl: &mut ControlWatcher, frame: u64, render: [u32; 2]) {
    // 0a. Advance active closed-loop camera-yaw spin (runs BEFORE async_ops_busy so rotation stays
    //     smooth while async screenshot writebacks complete in the background!).
    if let Some(spin) = ctrl.active_spin.as_mut() {
        spin.frames += 1;
        if let Some(yaw) = live_camera_yaw_deg(render) {
            if spin.start_yaw.is_none() {
                spin.start_yaw = Some(yaw);
                spin.prev_yaw = Some(yaw);
                // On full 360-deg spins, lock onto the session's first anchor yaw so repeated
                // multi-mode 360-deg spins accumulate ZERO multi-mode drift (< 0.5 deg total!).
                if (spin.target_abs_deg - 360.0).abs() < 1.0 {
                    let anchor = *ctrl.anchor_yaw_deg.get_or_insert(yaw);
                    let drift = wrap_deg_180(anchor - yaw) * spin.want_sign;
                    spin.target_abs_deg = (360.0 + drift).clamp(330.0, 390.0);
                }
                if spin.shots > 0
                    && let Some(ref pfx) = spin.prefix
                {
                    let shot = PathBuf::from(format!("{}_000deg.png", pfx.display()));
                    if let Some(parent) = shot.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    crate::screenshot::request(shot);
                    spin.next_shot_idx = 1;
                }
            } else if let Some(prev) = spin.prev_yaw {
                let d = wrap_deg_180(yaw - prev);
                spin.cum_deg += d;
                spin.prev_yaw = Some(yaw);
                // Auto-detect stick-to-yaw sign if camera rotated the opposite direction (> 4 deg).
                if !spin.sign_checked && spin.cum_deg.abs() > 4.0 {
                    if spin.cum_deg * spin.want_sign < 0.0 {
                        spin.stick_sign = -spin.stick_sign;
                        spin.cum_deg = -spin.cum_deg;
                        spin.want_sign = -spin.want_sign;
                    }
                    spin.sign_checked = true;
                }
            }
        }
        let progress = (spin.cum_deg * spin.want_sign).max(0.0);
        if !spin.dump_triggered
            && progress >= spin.target_abs_deg * 0.45
            && let Some(ref ddir) = spin.dump_dir
            && !super::dumper::is_dump_busy()
        {
            super::dumper::request_dump(ddir.clone());
            spin.dump_triggered = true;
            tracing::info!(
                dir = %ddir.display(),
                progress_deg = progress,
                "RTXPT v2 triggered active-motion mid-spin GPU dump"
            );
        }
        if spin.shots > 0
            && let Some(ref pfx) = spin.prefix
        {
            while spin.next_shot_idx <= spin.shots {
                let milestone = spin.target_abs_deg * (spin.next_shot_idx as f32) / (spin.shots as f32);
                if progress + 0.75 >= milestone && !crate::screenshot::any_pending() {
                    let deg_lbl = (spin.nominal_abs_deg * (spin.next_shot_idx as f32) / (spin.shots as f32)).round() as u32;
                    let shot = PathBuf::from(format!("{}_{:03}deg.png", pfx.display(), deg_lbl));
                    if let Some(parent) = shot.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    crate::screenshot::request(shot);
                    spin.next_shot_idx += 1;
                } else {
                    break;
                }
            }
        }
        let remaining = spin.target_abs_deg - progress;
        // GTA VI rotates in degrees/sec (frame-rate independent), so allow up to 1800 frames / 35s
        // so high-FPS modes (UltraPerf/Stock) never hit a frame-count timeout mid-360 spin.
        let timed_out = spin.frames >= 1800 || spin.started_at.elapsed().as_secs_f32() > 35.0;
        if remaining <= 0.6 || timed_out {
            set_virtual_right_stick(None);
            if spin.shots > 0
                && spin.next_shot_idx <= spin.shots
                && let Some(ref pfx) = spin.prefix
            {
                if crate::screenshot::any_pending() && !timed_out {
                    return;
                }
                let deg_lbl = spin.nominal_abs_deg.round() as u32;
                let shot = PathBuf::from(format!("{}_{:03}deg.png", pfx.display(), deg_lbl));
                if let Some(parent) = shot.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                crate::screenshot::request(shot);
                spin.next_shot_idx = spin.shots + 1;
            }
            let err = remaining;
            ctrl.last_spin_err_deg = err;
            tracing::info!(
                target_deg = spin.target_abs_deg * spin.want_sign,
                actual_deg = spin.cum_deg,
                err_deg = err,
                frames = spin.frames,
                timed_out,
                "RTXPT v2 closed-loop camera spin complete"
            );
            ctrl.active_spin = None;
            // Wait 2 frames for camera angular velocity to settle before next command.
            ctrl.wait_remaining = 2;
        } else {
            // GTA VI's right-stick analog deadzone ends at ~0.27: keep magnitude strictly >= 0.36
            // so the camera never stalls in the deadzone near 353 deg while still tapering smoothly
            // in the final 20 deg for < 0.8 deg stop accuracy (and zero cumulative drift via anchor_yaw)!
            let taper = (remaining / 20.0).clamp(0.0, 1.0);
            let mag = 0.36 + (spin.speed.max(0.36) - 0.36) * taper;
            let rx = spin.stick_sign * mag;
            set_virtual_right_stick(Some((rx, 0.0)));
        }
        return;
    }

    // 0a2. Advance active closed-loop camera-pitch sweep (with physical pitch-stop stall detection).
    if let Some(p) = ctrl.active_pitch.as_mut() {
        p.frames += 1;
        let mut cur_pitch = p.prev_pitch.unwrap_or(0.0);
        if let Some(pitch) = live_camera_pitch_deg(render) {
            cur_pitch = pitch;
            if p.start_pitch.is_none() {
                p.start_pitch = Some(pitch);
                p.prev_pitch = Some(pitch);
                p.want_sign = if p.target_deg >= pitch { 1.0 } else { -1.0 };
                p.stick_sign = p.want_sign;
                p.span_deg = (p.target_deg - pitch).abs().clamp(4.0, 90.0);
                if p.shots > 0
                    && let Some(ref pfx) = p.prefix
                {
                    let shot = PathBuf::from(format!("{}_f00.png", pfx.display()));
                    if let Some(parent) = shot.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    crate::screenshot::request(shot);
                    p.next_shot_idx = 1;
                }
            } else if let Some(prev) = p.prev_pitch {
                let d = pitch - prev;
                p.prev_pitch = Some(pitch);
                let total_move = pitch - p.start_pitch.unwrap_or(pitch);
                if !p.sign_checked && total_move.abs() > 2.0 {
                    if total_move * p.want_sign < 0.0 {
                        p.stick_sign = -p.stick_sign;
                    }
                    p.sign_checked = true;
                }
                if p.frames > 8 && d.abs() < 0.12 {
                    p.stall_frames += 1;
                } else {
                    p.stall_frames = 0;
                }
            }
        }
        let start_p = p.start_pitch.unwrap_or(cur_pitch);
        let progress = ((cur_pitch - start_p) * p.want_sign).max(0.0);
        if p.shots > 0
            && let Some(ref pfx) = p.prefix
        {
            while p.next_shot_idx <= p.shots {
                let milestone = p.span_deg * (p.next_shot_idx as f32) / (p.shots as f32);
                if progress + 0.5 >= milestone && !crate::screenshot::any_pending() {
                    let shot = PathBuf::from(format!("{}_f{:02}.png", pfx.display(), p.next_shot_idx));
                    if let Some(parent) = shot.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    crate::screenshot::request(shot);
                    p.next_shot_idx += 1;
                } else {
                    break;
                }
            }
        }
        let remaining = (p.target_deg - cur_pitch) * p.want_sign;
        let hit_stop = p.stall_frames >= 12;
        let timed_out = p.frames >= 900 || p.started_at.elapsed().as_secs_f32() > 20.0;
        if remaining <= 0.6 || hit_stop || timed_out {
            set_virtual_right_stick(None);
            if p.shots > 0
                && let Some(ref pfx) = p.prefix
            {
                if crate::screenshot::any_pending() && !timed_out {
                    return;
                }
                let shot = PathBuf::from(format!("{}_end.png", pfx.display()));
                if let Some(parent) = shot.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                crate::screenshot::request(shot);
            }
            ctrl.last_pitch_deg = cur_pitch;
            tracing::info!(
                target_deg = p.target_deg,
                final_pitch_deg = cur_pitch,
                hit_stop,
                timed_out,
                frames = p.frames,
                "RTXPT v2 closed-loop camera pitch complete"
            );
            ctrl.active_pitch = None;
            ctrl.wait_remaining = 2;
        } else {
            let taper = (remaining / 15.0).clamp(0.0, 1.0);
            let mag = 0.36 + (p.speed.max(0.36) - 0.36) * taper;
            let ry = p.stick_sign * mag;
            set_virtual_right_stick(Some((0.0, ry)));
        }
        return;
    }

    // 0b. Advance active consecutive-frame flicker burst.
    if let Some(gp) = ctrl.active_gpu_profile.as_mut() {
        if gp.remaining_frames > 0 {
            gp.remaining_frames -= 1;
            if gp.remaining_frames == 0 {
                gp.end_frame = crate::queue::presented();
            }
            return;
        }
        if gp.drain_frames > 0 {
            gp.drain_frames -= 1;
            return;
        }
        let json = crate::cardzones::profile_snapshot_range(gp.start_frame, gp.end_frame)
            .map(|s| s.to_json())
            .unwrap_or_else(|| "{\"frames\": 0, \"passes\": []}\n".to_string());
        if let Some(parent) = gp.out_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(&gp.out_path, json.as_bytes());
        tracing::info!(path = %gp.out_path.display(), "RTXPT v2 control IPC wrote GPU pass profile JSON");
        ctrl.active_gpu_profile = None;
        return;
    }

    if let Some(fl) = ctrl.active_flicker.as_mut() {
        if async_ops_busy() {
            return;
        }
        fl.captured += 1;
        let shot = PathBuf::from(format!("{}_f{:02}.png", fl.prefix.display(), fl.captured));
        if let Some(parent) = shot.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        crate::screenshot::request(shot);
        if fl.captured >= fl.total_frames {
            ctrl.active_flicker = None;
        }
        return;
    }

    // 0c. Advance active virtual left-stick walk sequence.
    if let Some(w) = ctrl.active_walk.as_mut() {
        w.elapsed_frames += 1;
        set_virtual_left_stick(Some((w.x, w.y)));
        if w.shots > 0
            && let Some(ref pfx) = w.prefix
        {
            while w.next_shot_idx < w.shots {
                let target_f = ((w.next_shot_idx + 1) * w.total_frames) / w.shots.max(1);
                if w.elapsed_frames >= target_f && !crate::screenshot::any_pending() {
                    let shot = PathBuf::from(format!("{}_w{:02}.png", pfx.display(), w.next_shot_idx + 1));
                    if let Some(parent) = shot.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    crate::screenshot::request(shot);
                    w.next_shot_idx += 1;
                } else {
                    break;
                }
            }
        }
        if w.elapsed_frames >= w.total_frames {
            set_virtual_left_stick(None);
            ctrl.active_walk = None;
            ctrl.wait_remaining = 4;
        }
        return;
    }

    // 1. Poll for new batch content every 2 frames when idle.
    if ctrl.queue.is_empty()
        && ctrl.wait_remaining == 0
        && !ctrl.needs_ack
        && frame.is_multiple_of(2)
        && let Ok(text) = std::fs::read_to_string(&ctrl.path)
    {
        let trimmed = text.trim();
        if !trimmed.is_empty() && trimmed != ctrl.last_content {
            ctrl.last_content = trimmed.to_string();
            let batch = parse_control_batch(trimmed);
            ctrl.auto_seq = ctrl.auto_seq.wrapping_add(1);
            ctrl.active_seq = batch.seq;
            ctrl.batch_start_time = Some(Instant::now());
            ctrl.batch_start_frame = frame;
            ctrl.queue = batch.cmds.into_iter().collect();
            ctrl.needs_ack = true;
            tracing::info!(
                seq = ctrl.active_seq.unwrap_or(ctrl.auto_seq),
                cmds = ctrl.queue.len(),
                frame,
                "RTXPT v2 control IPC received batch"
            );
        }
    }

    if !ctrl.needs_ack {
        return;
    }

    // 2. Honor explicit frame wait before dispatching the next command.
    if ctrl.wait_remaining > 0 {
        ctrl.wait_remaining -= 1;
        return;
    }

    // 3. Wait for any in-flight GPU readback / screenshot / dump / audit / probe before advancing.
    if async_ops_busy() {
        return;
    }

    // 4. Execute queued commands sequentially until hitting a `wait`, `profile` boundary, or async op.
    while let Some(cmd) = ctrl.queue.pop_front() {
        match cmd {
            ControlCmd::Wait(n) => {
                ctrl.wait_remaining = n;
                return;
            }
            ControlCmd::Profile(name) => {
                let ok = super::apply_profile(&name);
                tracing::info!(profile = %name, ok, "RTXPT v2 control IPC profile switch");
                // Profile switches commit on `queue::present()`, so wait 1 frame before subsequent
                // dump/audit/probe/shot commands unless the batch already starts with `wait`.
                if !matches!(ctrl.queue.front(), Some(ControlCmd::Wait(_))) && !ctrl.queue.is_empty() {
                    ctrl.wait_remaining = 1;
                    return;
                }
            }
            ControlCmd::Freeze(mode) => match mode.as_str() {
                "on" | "1" | "true" | "time" => super::freeze::set_time_freeze(true),
                "gpu" => super::freeze::request_capture_now(),
                "off" | "0" | "false" => super::freeze::unfreeze(),
                _ => {}
            },
            ControlCmd::Probe { px, out_path } => {
                if px.is_some() && out_path.is_some() && !super::is_enabled() {
                    tracing::warn!("RTXPT v2 control IPC probe ignored while Mode::Off (stock)");
                    continue;
                }
                super::set_probe_pixel(px, out_path);
                if super::is_probe_busy() {
                    return;
                }
            }
            ControlCmd::Dump(dir) => {
                super::dumper::request_dump(dir);
                return;
            }
            ControlCmd::Audit(out_path) => {
                if !super::is_enabled() {
                    tracing::warn!(path = %out_path.display(), "RTXPT v2 control IPC audit ignored while Mode::Off (stock)");
                    continue;
                }
                super::mat_audit::request_audit(out_path);
                return;
            }
            ControlCmd::Shot(pb) => {
                if let Some(parent) = pb.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                tracing::info!(path = %pb.display(), "RTXPT v2 control IPC requested screenshot");
                crate::screenshot::request(pb);
                return;
            }
            ControlCmd::Spin {
                target_deg,
                shots,
                prefix,
                speed,
                dump_dir,
            } => {
                let want_sign = if target_deg >= 0.0 { 1.0 } else { -1.0 };
                let stick_sign = -want_sign;
                tracing::info!(
                    target_deg,
                    shots,
                    speed,
                    "RTXPT v2 control IPC starting closed-loop camera spin"
                );
                ctrl.active_spin = Some(ActiveSpin {
                    nominal_abs_deg: target_deg.abs(),
                    target_abs_deg: target_deg.abs(),
                    want_sign,
                    stick_sign,
                    speed,
                    shots,
                    prefix,
                    dump_dir,
                    dump_triggered: false,
                    next_shot_idx: 0,
                    start_yaw: None,
                    prev_yaw: None,
                    cum_deg: 0.0,
                    sign_checked: false,
                    frames: 0,
                    started_at: Instant::now(),
                });
                return;
            }
            ControlCmd::Pitch {
                target_deg,
                shots,
                prefix,
                speed,
            } => {
                tracing::info!(
                    target_deg,
                    shots,
                    speed,
                    "RTXPT v2 control IPC starting closed-loop camera pitch"
                );
                ctrl.active_pitch = Some(ActivePitch {
                    target_deg,
                    want_sign: if target_deg >= 0.0 { 1.0 } else { -1.0 },
                    stick_sign: if target_deg >= 0.0 { 1.0 } else { -1.0 },
                    speed,
                    shots,
                    prefix,
                    next_shot_idx: 0,
                    start_pitch: None,
                    prev_pitch: None,
                    span_deg: 45.0,
                    sign_checked: false,
                    stall_frames: 0,
                    frames: 0,
                    started_at: Instant::now(),
                });
                return;
            }
            ControlCmd::Flicker { frames, prefix } => {
                tracing::info!(frames, prefix = %prefix.display(), "RTXPT v2 control IPC starting flicker burst");
                ctrl.active_flicker = Some(ActiveFlicker {
                    total_frames: frames,
                    captured: 0,
                    prefix,
                });
                return;
            }
            ControlCmd::Walk {
                x,
                y,
                frames,
                shots,
                prefix,
            } => {
                tracing::info!(x, y, frames, shots, "RTXPT v2 control IPC starting virtual left-stick walk");
                set_virtual_left_stick(Some((x, y)));
                ctrl.active_walk = Some(ActiveWalk {
                    x,
                    y,
                    total_frames: frames,
                    elapsed_frames: 0,
                    shots,
                    prefix,
                    next_shot_idx: 0,
                });
                return;
            }
            ControlCmd::GpuProfile { frames, out_path } => {
                let start_frame = crate::cardzones::profile_begin_window();
                tracing::info!(
                    frames,
                    start_frame,
                    path = %out_path.display(),
                    "RTXPT v2 control IPC starting GPU pass profile capture"
                );
                ctrl.active_gpu_profile = Some(ActiveGpuProfile {
                    start_frame,
                    end_frame: start_frame,
                    remaining_frames: frames,
                    drain_frames: 4,
                    out_path,
                });
                return;
            }
        }
    }

    // 5. All commands dispatched and all async ops completed -> atomically emit ack JSON!
    if !async_ops_busy() {
        write_control_ack(ctrl, frame);
        ctrl.needs_ack = false;
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn write_suite_manifest(runner: &SuiteRunner) {
    let mut json = String::with_capacity(2048);
    json.push_str("{\n");
    json.push_str(&format!(
        "  \"render\": [{}, {}],\n  \"upscale\": [{}, {}],\n  \"stages\": [\n",
        runner.render[0], runner.render[1], runner.upscale[0], runner.upscale[1]
    ));
    for (i, r) in runner.results.iter().enumerate() {
        json.push_str("    {\n");
        json.push_str(&format!("      \"index\": {},\n", r.index));
        json.push_str(&format!("      \"profile\": \"{}\",\n", json_escape(&r.profile)));
        json.push_str(&format!("      \"settle_frames\": {},\n", r.settle_frames));
        json.push_str(&format!("      \"capture_frames\": {},\n", r.capture_frames));
        json.push_str(&format!("      \"avg_frame_ms\": {:.3},\n", r.avg_frame_ms));
        json.push_str(&format!("      \"fps\": {:.2},\n", r.fps));
        json.push_str("      \"files\": [");
        for (fi, f) in r.files.iter().enumerate() {
            if fi > 0 {
                json.push_str(", ");
            }
            json.push('"');
            json.push_str(&json_escape(f));
            json.push('"');
        }
        if let Some(ref gp) = r.gpu_profile {
            json.push_str("],\n      \"gpu_profile\": ");
            json.push_str(&gp.to_json().replace('\n', "\n      "));
            json.push_str("\n    }");
        } else {
            json.push_str("]\n    }");
        }
        if i + 1 < runner.results.len() {
            json.push(',');
        }
        json.push('\n');
    }
    json.push_str("  ]\n}\n");

    let final_path = runner.dir.join("suite-done.json");
    let tmp_path = runner.dir.join("suite-done.json.tmp");
    if let Err(e) = std::fs::write(&tmp_path, json.as_bytes())
        .and_then(|()| std::fs::rename(&tmp_path, &final_path))
    {
        tracing::error!(error = %e, path = %final_path.display(), "RTXPT v2 failed writing suite-done.json");
    } else {
        tracing::info!(
            path = %final_path.display(),
            stages = runner.results.len(),
            "RTXPT v2 live 1-launch capture suite complete"
        );
    }
}

fn step_suite(runner: &mut SuiteRunner, global_frame: u64, render: [u32; 2], upscale: [u32; 2]) {
    if runner.done {
        return;
    }
    runner.render = render;
    runner.upscale = upscale;

    if global_frame < runner.start_frame {
        return;
    }

    // In engine time-freeze mode (`DARNER_RTXPT_V2_FREEZE=time|1`), engage `SET_TIME_SCALE=0` +
    // `clock_pause=1` right as Stage 0 begins so Stock and every RTXPT v2 mode render on the exact
    // same still simulation moment while Halton sub-pixel jitter and RTXPT RNG keep cycling!
    if super::freeze::kind() == super::freeze::FreezeKind::Time && !super::freeze::is_time_freeze_active() {
        super::freeze::set_time_freeze(true);
    }

    if runner.stage_idx >= runner.stages.len() {
        runner.drain_frames += 1;
        let last_ready = runner
            .results
            .last()
            .and_then(|r| r.files.last())
            .is_none_or(|f| runner.dir.join(f).exists());
        if runner.drain_frames >= 6 && !crate::screenshot::any_pending() && (last_ready || runner.drain_frames >= 90) {
            write_suite_manifest(runner);
            runner.done = true;
        }
        return;
    }

    let stage = runner.stages[runner.stage_idx].clone();

    if runner.stage_frame == 0 {
        if !super::apply_profile(&stage.profile) {
            tracing::warn!(profile = %stage.profile, "RTXPT v2 suite unknown profile; skipping");
            runner.stage_idx += 1;
            return;
        }
        runner.captured_in_stage = 0;
        runner.stage_files.clear();
        runner.steady_start_time = None;
        runner.steady_frames = 0;
        runner.steady_avg_ms = 0.0;
        runner.steady_fps = 0.0;
        runner.steady_locked = false;
        runner.profile_start_frame = 0;
        runner.profile_end_frame = 0;
        tracing::info!(
            stage = runner.stage_idx,
            profile = %stage.profile,
            settle = stage.settle_frames,
            capture = stage.capture_frames,
            global_frame,
            "RTXPT v2 suite starting stage"
        );
    }

    // Measure steady-state FPS after initial switch/lazy-PSO warmup:
    // - Stock gets up to 20 warmup frames so one-time lazy RAGE RT/RR-guide PSO compiles (~900 ms)
    //   never pollute Stock's steady-state FPS timer!
    // - Reference gets 1-frame warmup so short multi-spp bursts still report true FPS.
    // - FPS timer locks at `stage_frame == stage.settle_frames` BEFORE 4K PNG screenshot readbacks!
    let warmup = if stage.profile == "reference" {
        1.min(stage.settle_frames.saturating_sub(1))
    } else if stage.profile == "stock" {
        20.min(stage.settle_frames.saturating_sub(5).max(1))
    } else {
        stage.settle_frames.min(6)
    };
    if runner.stage_frame == warmup {
        runner.steady_start_time = Some(Instant::now());
        runner.steady_frames = 0;
        runner.steady_locked = false;
        runner.profile_start_frame = crate::cardzones::profile_begin_window();
        crate::cardzones::discard_sums();
    } else if runner.stage_frame > warmup && runner.steady_start_time.is_some() && !runner.steady_locked {
        runner.steady_frames += 1;
    }

    if runner.stage_frame == stage.settle_frames && !runner.steady_locked {
        let elapsed_s = runner
            .steady_start_time
            .map_or(0.0, |t| t.elapsed().as_secs_f64());
        if runner.steady_frames > 0 && elapsed_s > 1e-4 {
            let f = f64::from(runner.steady_frames);
            runner.steady_avg_ms = (elapsed_s * 1000.0) / f;
            runner.steady_fps = f / elapsed_s;
        }
        runner.steady_locked = true;
        runner.profile_end_frame = crate::queue::presented();
        if crate::cardzones::times() {
            tracing::info!(
                stage = runner.stage_idx,
                profile = %stage.profile,
                steady_frames = runner.steady_frames,
                "RTXPT v2 suite GPU cardzones breakdown"
            );
            crate::cardzones::report();
        }
    }

    if runner.stage_frame >= stage.settle_frames {
        if !crate::screenshot::any_pending() {
            let fname = format!("{:02}-{}-f{:04}.png", runner.stage_idx, stage.profile, global_frame);
            let path = runner.dir.join(&fname);
            crate::screenshot::request(path);
            runner.stage_files.push(fname);
            runner.captured_in_stage += 1;
        }
        if runner.captured_in_stage >= stage.capture_frames {
            // In frozen-frame comparison mode (`DARNER_RTXPT_V2_FREEZE=1`), capture the exact GPU+CPU
            // snapshot on the final Stock frame (stage 0) so every subsequent mode renders against
            // that exact same frozen ocean wave, cloud, foliage, exposure, and character pose!
            if runner.stage_idx == 0 && super::freeze::is_requested() && !super::freeze::is_frozen() {
                super::freeze::request_capture_now();
            }
            let (avg_ms, fps) = (runner.steady_avg_ms, runner.steady_fps);
            let gpu_profile = if runner.profile_start_frame > 0 && runner.profile_end_frame >= runner.profile_start_frame {
                crate::cardzones::profile_snapshot_range(runner.profile_start_frame, runner.profile_end_frame)
            } else {
                None
            };
            tracing::info!(
                stage = runner.stage_idx,
                profile = %stage.profile,
                avg_frame_ms = format_args!("{avg_ms:.2}"),
                fps = format_args!("{fps:.2}"),
                shots = runner.stage_files.len(),
                has_gpu_profile = gpu_profile.is_some(),
                "RTXPT v2 suite completed stage"
            );
            runner.results.push(StageResult {
                index: runner.stage_idx,
                profile: stage.profile,
                settle_frames: stage.settle_frames,
                capture_frames: stage.capture_frames,
                avg_frame_ms: avg_ms,
                fps,
                files: std::mem::take(&mut runner.stage_files),
                gpu_profile,
            });
            runner.stage_idx += 1;
            runner.stage_frame = 0;
            return;
        }
    }

    runner.stage_frame += 1;
}

/// Called once per rendered 3D world frame inside `dlss.rs`, right before `rtxpt_v2::is_enabled()`.
pub(crate) fn on_upscale_frame(render: [u32; 2], upscale: [u32; 2]) {
    static ACTIVE: OnceLock<bool> = OnceLock::new();
    let active = *ACTIVE.get_or_init(|| {
        let state = init_state();
        let has_work = state.control.is_some() || state.suite.is_some();
        let _ = LIVE_STATE.set(Mutex::new(state));
        has_work
    });
    if !active {
        return;
    }
    let lock = LIVE_STATE.get_or_init(|| Mutex::new(init_state()));
    let mut state = lock.lock().unwrap_or_else(|e| e.into_inner());
    let frame = state.upscale_frames;
    state.upscale_frames = frame.wrapping_add(1);

    if let Some(ref mut ctrl) = state.control {
        step_control(ctrl, frame, render);
    }

    if let Some(ref mut runner) = state.suite {
        step_suite(runner, frame, render, upscale);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_suite_spec_entries() {
        let stages = parse_suite_spec("stock:20:4, neeat:30:6, restir-pt, reference:64:1");
        assert_eq!(stages.len(), 4);
        assert_eq!(stages[0], SuiteStage { profile: "stock".into(), settle_frames: 20, capture_frames: 4 });
        assert_eq!(stages[1], SuiteStage { profile: "neeat".into(), settle_frames: 30, capture_frames: 6 });
        assert_eq!(stages[2], SuiteStage { profile: "restir-pt".into(), settle_frames: 30, capture_frames: 4 });
        assert_eq!(stages[3], SuiteStage { profile: "reference".into(), settle_frames: 64, capture_frames: 1 });
    }

    #[test]
    fn parses_synchronous_control_batch_and_ack_path() {
        let raw = "\
# inner loop verification batch
seq 42
profile neeat
wait 15
probe 960 540 C:/tmp/probe.json
dump C:/tmp/dump_neeat
audit C:/tmp/audit.json
shot C:/tmp/neeat.png
probe off
";
        let batch = parse_control_batch(raw);
        assert_eq!(batch.seq, Some(42));
        assert_eq!(
            batch.cmds,
            vec![
                ControlCmd::Profile("neeat".into()),
                ControlCmd::Wait(15),
                ControlCmd::Probe {
                    px: Some([960, 540]),
                    out_path: Some(PathBuf::from("C:/tmp/probe.json")),
                },
                ControlCmd::Dump(PathBuf::from("C:/tmp/dump_neeat")),
                ControlCmd::Audit(PathBuf::from("C:/tmp/audit.json")),
                ControlCmd::Shot(PathBuf::from("C:/tmp/neeat.png")),
                ControlCmd::Probe { px: None, out_path: None },
            ]
        );
        assert_eq!(
            ack_path_for(Path::new("C:/tmp/ctrl.txt")),
            PathBuf::from("C:/tmp/ctrl.ack.json")
        );
    }

    #[test]
    fn parses_closed_loop_spin_and_flicker_commands() {
        let raw = "\
seq 7
spin 360 8 C:/tmp/spin_neeat 0.8
spin -135 0 - 0.75
flicker 8 C:/tmp/fl
";
        let batch = parse_control_batch(raw);
        assert_eq!(batch.seq, Some(7));
        assert_eq!(
            batch.cmds,
            vec![
                ControlCmd::Spin {
                    target_deg: 360.0,
                    shots: 8,
                    prefix: Some(PathBuf::from("C:/tmp/spin_neeat")),
                    speed: 0.8,
                    dump_dir: None,
                },
                ControlCmd::Spin {
                    target_deg: -135.0,
                    shots: 0,
                    prefix: None,
                    speed: 0.75,
                    dump_dir: None,
                },
                ControlCmd::Flicker {
                    frames: 8,
                    prefix: PathBuf::from("C:/tmp/fl"),
                },
            ]
        );
        assert!((wrap_deg_180(350.0) - (-10.0)).abs() < 1e-4);
        assert!((wrap_deg_180(-190.0) - 170.0).abs() < 1e-4);
    }

    #[test]
    fn parses_walk_command_and_sets_virtual_left_stick() {
        let raw = "seq 9\nwalk -0.35 0.90 75 5 C:/tmp/bedwalk\nwalk 0.0 -1.0 30\n";
        let batch = parse_control_batch(raw);
        assert_eq!(batch.seq, Some(9));
        assert_eq!(
            batch.cmds,
            vec![
                ControlCmd::Walk {
                    x: -0.35,
                    y: 0.90,
                    frames: 75,
                    shots: 5,
                    prefix: Some(PathBuf::from("C:/tmp/bedwalk")),
                },
                ControlCmd::Walk {
                    x: 0.0,
                    y: -1.0,
                    frames: 30,
                    shots: 0,
                    prefix: None,
                },
            ]
        );
        set_virtual_left_stick(Some((-0.35, 0.90)));
        assert_eq!(virtual_left_stick(), Some((-0.35, 0.90)));
        set_virtual_left_stick(None);
        assert_eq!(virtual_left_stick(), None);
    }
}

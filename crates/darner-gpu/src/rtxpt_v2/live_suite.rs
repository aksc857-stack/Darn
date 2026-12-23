//! Live mode-switching controller and 1-launch Stock-to-Reference capture sequencer for RTXPT v2.
//!
//! Two runtime interfaces (both zero-overhead when unset):
//! 1. **Automated 1-launch capture suite** (`DARNER_RTXPT_V2_SUITE`, `DARNER_RTXPT_V2_SUITE_DIR`,
//!    `DARNER_RTXPT_V2_SUITE_START`): waits for the scene to settle once, then walks through every
//!    requested profile (`stock`, `neeat`, `balanced`, `restir-both`, `restir-pt`, `reference`, ...),
//!    captures exact consecutive PNG frames via `crate::screenshot::request`, measures steady-state
//!    frame time / FPS per mode, and atomically writes `<dir>/suite-done.json`.
//! 2. **Live control file** (`DARNER_RTXPT_V2_CONTROL_FILE=<path>`): polled every 10 frames so an
//!    external script or developer can switch modes or trigger named screenshots on a running game.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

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
    results: Vec<StageResult>,
    drain_frames: u32,
    done: bool,
    render: [u32; 2],
    upscale: [u32; 2],
}

struct ControlWatcher {
    path: PathBuf,
    last_content: String,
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
        .map(|p| ControlWatcher {
            path: PathBuf::from(p),
            last_content: String::new(),
        });

    LiveState {
        upscale_frames: 0,
        suite,
        control,
    }
}

fn poll_control_file(ctrl: &mut ControlWatcher) {
    let Ok(text) = std::fs::read_to_string(&ctrl.path) else {
        return;
    };
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed == ctrl.last_content {
        return;
    }
    ctrl.last_content = trimmed.to_string();
    for line in trimmed.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        if let Some(rest) = l.strip_prefix("shot ") {
            let p = rest.trim();
            if !p.is_empty() {
                let pb = PathBuf::from(p);
                if let Some(parent) = pb.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                crate::screenshot::request(pb);
                tracing::info!(path = p, "RTXPT v2 control file requested screenshot");
            }
        } else if let Some(rest) = l.strip_prefix("freeze ") {
            match rest.trim().to_ascii_lowercase().as_str() {
                "on" | "1" | "true" | "time" => super::freeze::set_time_freeze(true),
                "gpu" => super::freeze::request_capture_now(),
                "off" | "0" | "false" => super::freeze::unfreeze(),
                _ => {}
            }
        } else if let Some(rest) = l.strip_prefix("profile ") {
            let _ = super::apply_profile(rest.trim());
        } else {
            let _ = super::apply_profile(l);
        }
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
        json.push_str("]\n    }");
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
        tracing::info!(
            stage = runner.stage_idx,
            profile = %stage.profile,
            settle = stage.settle_frames,
            capture = stage.capture_frames,
            global_frame,
            "RTXPT v2 suite starting stage"
        );
    }

    // Measure steady-state FPS after initial switch/lazy-PSO warmup (use 1-frame warmup for
    // short multi-spp Reference bursts so `steady_frames` is non-zero and true FPS is reported).
    let warmup = if stage.profile == "reference" {
        1.min(stage.settle_frames.saturating_sub(1))
    } else {
        stage.settle_frames.min(6)
    };
    if runner.stage_frame == warmup {
        runner.steady_start_time = Some(Instant::now());
        runner.steady_frames = 0;
        crate::cardzones::discard_sums();
    } else if runner.stage_frame > warmup && runner.steady_start_time.is_some() {
        runner.steady_frames += 1;
    }

    if runner.stage_frame == stage.settle_frames && runner.captured_in_stage == 0 && crate::cardzones::times() {
        tracing::info!(
            stage = runner.stage_idx,
            profile = %stage.profile,
            steady_frames = runner.steady_frames,
            "RTXPT v2 suite GPU cardzones breakdown"
        );
        crate::cardzones::report();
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
            let elapsed_s = runner
                .steady_start_time
                .map_or(0.0, |t| t.elapsed().as_secs_f64());
            let (avg_ms, fps) = if runner.steady_frames > 0 && elapsed_s > 1e-4 {
                let f = f64::from(runner.steady_frames);
                ((elapsed_s * 1000.0) / f, f / elapsed_s)
            } else {
                (0.0, 0.0)
            };
            tracing::info!(
                stage = runner.stage_idx,
                profile = %stage.profile,
                avg_frame_ms = format_args!("{avg_ms:.2}"),
                fps = format_args!("{fps:.2}"),
                shots = runner.stage_files.len(),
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

    if frame.is_multiple_of(10)
        && let Some(ref mut ctrl) = state.control
    {
        poll_control_file(ctrl);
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
}

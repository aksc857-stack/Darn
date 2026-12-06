use std::ffi::OsStr;
use std::path::PathBuf;
use std::time::Duration;

use darner_gpu::streamline::replay_pose;

const TOLERANCE: f32 = 0.28;
const SETTLE_MS: u64 = 400;
const PAN_RATE: f32 = 4.0;
const MAX_PAN_STEP: f32 = 1.5;

struct Config {
    yaw: f32,
    sweep: f32,
    size: [u32; 2],
}

impl Config {
    fn parse(line: &str) -> Option<Self> {
        let ["camera", yaw, sweep, width, height]: [&str; 5] = line.split_whitespace().collect::<Vec<_>>().try_into().ok()? else {
            return None;
        };
        let yaw: f32 = yaw.parse().ok()?;
        let sweep: f32 = sweep.parse().ok()?;
        let size = [width.parse().ok()?, height.parse().ok()?];
        (yaw.is_finite() && (1.0..=45.0).contains(&sweep.abs()) && !size.contains(&0)).then_some(Self { yaw, sweep, size })
    }
}

fn angle(to: f32, from: f32) -> f32 {
    (to - from + 180.0).rem_euclid(360.0) - 180.0
}

fn stick(error: f32, limit: f32) -> f32 {
    -error.signum() * (0.36 + 0.037 * error.abs()).min(limit)
}

#[derive(Clone, Copy)]
struct Pose {
    frame: u64,
    yaw: f32,
    position: [f32; 3],
    forward: [f32; 3],
}

#[derive(Default)]
struct Settle {
    from: u64,
    frames: u32,
}

impl Settle {
    fn settled(&mut self, ms: u64, reached: bool) -> bool {
        if !reached {
            self.frames = 0;
            return false;
        }
        if self.frames == 0 {
            self.from = ms;
        }
        self.frames += 1;
        self.frames >= 4 && ms - self.from >= SETTLE_MS
    }
}

enum Phase {
    Align(Settle),
    Wait(Pose),
    Pan { start: Pose, from: u64, progress: f32, peak: f32, peak_step: f32, samples: u32, settle: Settle },
    Finished,
}

enum Output {
    Stick(f32),
    Aligned,
    Done { sweep: f32, peak_step: f32, samples: u32 },
    Failed(&'static str),
}

fn steer(config: &Config, phase: &mut Phase, pose: Pose, ms: u64, pan: bool) -> Output {
    match phase {
        Phase::Align(settle) => {
            let error = angle(config.yaw, pose.yaw);
            if settle.settled(ms, error.abs() <= TOLERANCE) {
                *phase = Phase::Wait(pose);
                return Output::Aligned;
            }
            Output::Stick(if error.abs() <= TOLERANCE { 0.0 } else { stick(error, 1.0) })
        }
        Phase::Wait(start) => {
            if angle(start.yaw, pose.yaw).abs() > 0.45 {
                return Output::Failed("The camera moved after alignment.");
            }
            if pan {
                *phase = Phase::Pan { start: *start, from: ms, progress: 0.0, peak: 0.0, peak_step: 0.0, samples: 0, settle: Settle::default() };
            }
            Output::Stick(0.0)
        }
        Phase::Pan { start, from, progress, peak, peak_step, samples, settle } => {
            let direction = config.sweep.signum();
            let travel = angle(pose.yaw, start.yaw) * direction;
            let expected = angle(config.yaw + config.sweep, start.yaw) * direction;
            let delta = travel - *progress;
            *progress = travel;
            *peak = peak.max(travel);
            *peak_step = peak_step.max(delta.abs());
            *samples += u32::from(delta > 0.02);
            let moved_sq = pose.position.into_iter().zip(start.position).map(|(a, b)| (a - b).powi(2)).sum::<f32>();
            if *peak - travel > 0.5 || *peak_step > MAX_PAN_STEP || travel > expected + 0.65
                || moved_sq > 0.25 || (pose.forward[2] - start.forward[2]).abs() > 0.04
            {
                return Output::Failed("The camera left the pan range.");
            }
            if ms - *from > 15_000 {
                return Output::Failed("The camera did not complete the pan.");
            }
            let error = expected - travel;
            let reached = error.abs() <= TOLERANCE;
            if settle.settled(ms, reached) {
                if *samples < 5 || travel < expected - TOLERANCE {
                    return Output::Failed("The camera did not sample the pan range.");
                }
                let result = Output::Done { sweep: travel * direction, peak_step: *peak_step, samples: *samples };
                *phase = Phase::Finished;
                return result;
            }
            let ramp = ((ms - *from) as f32 * (PAN_RATE / 1000.0) + 0.35).min(expected);
            let ahead = ramp - travel;
            let x = if !reached && ramp == expected && error < 0.0 {
                stick(error * direction, 0.42)
            } else if !reached && ahead > 0.10 {
                stick(ahead * direction, 0.52)
            } else {
                0.0
            };
            Output::Stick(x)
        }
        Phase::Finished => Output::Stick(0.0),
    }
}

pub(super) struct Feedback {
    config: Config,
    phase: Phase,
    tape: PathBuf,
    start: Option<u64>,
    frame: u64,
    last_seen: u64,
    poll_pan: u64,
    last_stick: f32,
}

impl Feedback {
    pub(super) fn from_tape(text: &str, path: &OsStr) -> Option<Self> {
        let mut lines = text.lines().filter(|line| line.split_whitespace().next() == Some("camera"));
        let line = lines.next()?;
        let tape = PathBuf::from(path);
        let config = Config::parse(line).filter(|_| lines.next().is_none());
        let Some(config) = config else {
            Self::write(&tape, ".failed", "Invalid replay camera directive.");
            return None;
        };
        replay_pose::arm(config.size);
        Some(Self { config, tape, phase: Phase::Align(Settle::default()), start: None, frame: 0, last_seen: 0, poll_pan: 0, last_stick: 0.0 })
    }

    fn marker(tape: &std::path::Path, extension: &str) -> PathBuf {
        let mut path = tape.as_os_str().to_os_string();
        path.push(extension);
        path.into()
    }

    fn write(tape: &std::path::Path, extension: &str, text: &str) {
        let path = Self::marker(tape, extension);
        let tmp = Self::marker(&path, ".tmp");
        if let Err(error) = std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, &path)) {
            tracing::warn!(%error, "Replay camera status could not be saved");
        }
    }

    fn fail(&mut self, reason: &str) -> f32 {
        self.phase = Phase::Finished;
        Self::write(&self.tape, ".failed", reason);
        0.0
    }

    pub(super) fn poll(&mut self, ms: u64) -> f32 {
        if matches!(self.phase, Phase::Finished) {
            return 0.0;
        }
        let began = *self.start.get_or_insert(ms);
        if ms - began > 90_000 || matches!(self.phase, Phase::Align(_)) && ms - began > 45_000 {
            return self.fail("The replay camera timed out.");
        }
        let sample = replay_pose::latest().filter(|sample| sample.observed.elapsed() <= Duration::from_millis(500));
        let Some(sample) = sample.filter(|sample| sample.frame > self.frame) else {
            if ms - self.last_seen.max(began) > 5_000 {
                return self.fail("The fullscreen velocity pass did not supply a current camera.");
            }
            return if sample.is_some() { self.last_stick } else { 0.0 };
        };
        self.frame = sample.frame;
        self.last_seen = ms;
        let pose = Pose {
            frame: sample.frame, yaw: sample.forward[1].atan2(sample.forward[0]).to_degrees(),
            position: sample.position, forward: sample.forward,
        };
        if sample.forward[0].hypot(sample.forward[1]) < 0.2 {
            return self.fail("The replay camera has no horizontal heading.");
        }
        let pan = if matches!(self.phase, Phase::Wait(_)) && ms >= self.poll_pan + 100 {
            self.poll_pan = ms;
            Self::marker(&self.tape, ".pan").is_file()
        } else {
            false
        };
        self.last_stick = match steer(&self.config, &mut self.phase, pose, ms, pan) {
            Output::Stick(x) => x,
            Output::Failed(reason) => return self.fail(reason),
            result => {
                let fields = format!("\"frame\":{},\"yaw\":{},\"position\":{:?},\"forward\":{:?}", pose.frame, pose.yaw, pose.position, pose.forward);
                match result {
                    Output::Aligned => Self::write(&self.tape, ".aligned", &format!("{{{fields}}}")),
                    Output::Done { sweep, peak_step, samples } => Self::write(&self.tape, ".done", &format!("{{{fields},\"sweep\":{sweep},\"peak_step\":{peak_step},\"samples\":{samples}}}")),
                    _ => unreachable!(),
                }
                0.0
            }
        };
        self.last_stick
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pose(yaw: f32, frame: u64) -> Pose {
        let direction = yaw.to_radians();
        Pose { frame, yaw, position: [1.0, 2.0, 3.0], forward: [direction.cos(), direction.sin(), 0.0] }
    }

    #[test]
    fn the_camera_takes_the_short_path_across_the_yaw_boundary() {
        assert_eq!(angle(-179.0, 179.0), 2.0);
        assert_eq!(angle(179.0, -179.0), -2.0);
        let config = Config::parse("camera -179 6 1920 1080").unwrap();
        let mut phase = Phase::Align(Settle::default());
        assert!(matches!(steer(&config, &mut phase, pose(179.0, 1), 0, false), Output::Stick(x) if x < 0.0));
        assert!(matches!(steer(&config, &mut phase, pose(-175.0, 2), 100, false), Output::Stick(x) if x > 0.0));
    }

    #[test]
    fn the_pan_starts_and_ends_on_a_settled_pose_in_both_directions() {
        for sweep in [-6.0, 6.0] {
            let config = Config { yaw: 179.0, sweep, size: [1920, 1080] };
            let mut phase = Phase::Align(Settle::default());
            for frame in 1..=4 {
                assert!(matches!(steer(&config, &mut phase, pose(config.yaw, frame), frame * 100, false), Output::Stick(0.0)));
            }
            assert!(matches!(steer(&config, &mut phase, pose(config.yaw, 5), 500, false), Output::Aligned));
            assert!(matches!(steer(&config, &mut phase, pose(config.yaw, 6), 600, true), Output::Stick(0.0)));
            assert!(matches!(steer(&config, &mut phase, pose(config.yaw, 7), 700, true), Output::Stick(x) if x.signum() == -sweep.signum()));
            for frame in 1..=15 {
                let yaw = angle(config.yaw + sweep * frame as f32 / 15.0, 0.0);
                assert!(matches!(steer(&config, &mut phase, pose(yaw, 7 + frame), 700 + frame * 100, true), Output::Stick(_)));
            }
            for frame in 1..=3 {
                assert!(matches!(steer(&config, &mut phase, pose(config.yaw + sweep, 22 + frame), 2200 + frame * 100, true), Output::Stick(0.0)));
            }
            assert!(matches!(steer(&config, &mut phase, pose(config.yaw + sweep, 26), 2600, true),
                Output::Done { sweep: traveled, samples, .. } if (traveled - sweep).abs() < 0.01 && samples == 15));
        }
    }

    #[test]
    fn a_camera_jump_cannot_complete_the_pan() {
        let config = Config::parse("camera 99.25 -6 1920 1080").unwrap();
        let mut phase = Phase::Wait(pose(config.yaw, 1));
        steer(&config, &mut phase, pose(config.yaw, 2), 0, true);
        assert!(matches!(steer(&config, &mut phase, pose(config.yaw + config.sweep, 3), 1500, true), Output::Failed(_)));
        assert!(Config::parse("camera NaN -6 1920 1080").is_none());
    }
}

import argparse
import csv
import json
import math
import os
import re
import sys
from pathlib import Path

os.environ["OPENBLAS_NUM_THREADS"] = "1"
os.environ["OMP_NUM_THREADS"] = "1"
if os.name == "nt":
    import ctypes

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.GetCurrentProcess.restype = ctypes.c_void_p
    process = ctypes.c_void_p(kernel.GetCurrentProcess())
    current_mask = ctypes.c_size_t()
    system_mask = ctypes.c_size_t()
    if not kernel.GetProcessAffinityMask(process, ctypes.byref(current_mask), ctypes.byref(system_mask)):
        raise ctypes.WinError(ctypes.get_last_error())
    if not kernel.SetProcessAffinityMask(process, ctypes.c_size_t(current_mask.value & 0xFFFFF)):
        raise ctypes.WinError(ctypes.get_last_error())

import numpy as np
from PIL import Image, ImageDraw


START = re.compile(r"sequence capture started frame=(\d+) count=(\d+) base=\[1920, 1080\] roi=\[([\d, ]+)\]")
FRAME = re.compile(
    r"sequence frame id=(\d+) rr=(true|false) reset=(true|false).*pre_exposure=([^ ]+)"
    r".* position=Some\(\[([^\]]+)\]\) forward=Some\(\[([^\]]+)\]\)"
)
WINDOW = (1608, 220, 204, 348)
Y_BAND = (252, 367)
WINDOW_YAW = (93.3, 95.35)
POSE_TOLERANCE = (0.10, 0.03)
ANGULAR_STEP_TOLERANCE = 0.08
GLASS_NORMAL = np.array([-0.990, 0.140, 0.007], dtype=np.float32)
LIGHTING = {
    "Lit foliage": (65, 0, 53, 55),
    "Shaded facade": (775, 304, 104, 197),
    "Shaded trim": (613, 303, 47, 105),
    "Shaded pavement": (60, 950, 245, 80),
}


def load_run(path):
    replay = json.loads((path / "camera.tape.done").read_text(encoding="utf-8-sig"))
    if replay["samples"] < 5 or not 4 <= abs(replay["sweep"]) <= 8:
        raise ValueError(f"{path.name}: the controlled sweep must cover four to eight degrees")
    capture = None
    poses = {}
    with (path / "stderr.txt").open(encoding="utf-8", errors="replace") as log:
        for line in log:
            if "Ray Reconstruction sequence" in line:
                start = START.search(line)
                frame = FRAME.search(line)
                if start:
                    if capture is not None:
                        raise ValueError(f"{path.name}: use one capture per run")
                    capture = start
                if frame:
                    index, mode, reset, exposure, position, forward = frame.groups()
                    poses[int(index)] = (mode, reset, float(exposure), [float(v) for v in position.split(",")],
                                         [float(v) for v in forward.split(",")][:3])
    if capture is None:
        raise ValueError(f"{path.name}: missing 1920 by 1080 sequence")
    first, count = (int(capture[i]) for i in (1, 2))
    origin_x, origin_y, width, height = (int(v) for v in capture[3].split(","))
    if not (origin_x <= WINDOW[0] and origin_y <= WINDOW[1]
            and origin_x + width >= WINDOW[0] + WINDOW[2] and origin_y + height >= WINDOW[1] + WINDOW[3]):
        raise ValueError(f"{path.name}: capture does not cover the house window crop")
    cameras = {}
    previous = None
    for index in range(first, first + count):
        state = poses.get(index)
        if state is None or state[1] != "false" or not math.isfinite(state[2]) or state[2] <= 0:
            raise ValueError(f"{path.name}: missing pose, reset or exposure error at frame {index}")
        mode, _, exposure, position, forward = state
        if not all(math.isfinite(v) for v in position + forward) or math.hypot(*forward) < 0.99:
            raise ValueError(f"{path.name}: invalid camera pose at frame {index}")
        yaw = math.degrees(math.atan2(forward[1], forward[0]))
        cameras[index] = (exposure, position, forward, yaw, abs(yaw - previous) if previous is not None else 0)
        previous = yaw
    if len({poses[index][0] for index in cameras}) != 1:
        raise ValueError(f"{path.name}: upscaler mode changes in the capture")
    return path, ("RR" if poses[first][0] == "true" else "SR"), (origin_x, origin_y, width, height), cameras


def pose_delta(a, b):
    _, xyz_a, forward_a, _, _ = a
    _, xyz_b, forward_b, _, _ = b
    cosine = sum(x * y for x, y in zip(forward_a, forward_b)) / (math.hypot(*forward_a) * math.hypot(*forward_b))
    return math.degrees(math.acos(max(-1, min(1, cosine)))), math.dist(xyz_a, xyz_b)


def pixels(run, frame, rectangle, stage="output"):
    path, _, (x0, y0, width, height), cameras = run
    x, y, w, h = rectangle
    if x < 2 * x0 or y < 2 * y0 or x + w > 2 * (x0 + width) or y + h > 2 * (y0 + height):
        raise ValueError(f"{path.name}: native pixel crop leaves the sequence")
    scale = 2 if stage == "output" else 1
    width, height = width * scale, height * scale
    raw = path / "frames" / f"sequence-{frame:08}-{stage}-{width}x{height}.rgba16f"
    if raw.stat().st_size != width * height * 8:
        raise ValueError(f"{path.name}: invalid {stage} size at frame {frame}")
    view = np.memmap(raw, dtype="<f2", mode="r", shape=(height, width, 4))
    divisor = 2 // scale
    x, y, w, h = (x - 2 * x0) // divisor, (y - 2 * y0) // divisor, w // divisor, h // divisor
    color = view[y:y + h, x:x + w, :3].astype(np.float32) / cameras[frame][0]
    if not np.isfinite(color).all():
        raise ValueError(f"{path.name}: nonfinite native output at frame {frame}")
    return color


def half_width(profile, origin):
    index = int(profile.argmax())
    values = profile - np.percentile(profile, 10)
    if values[index] < 0.006:
        return None
    half = values[index] / 2
    left = right = index
    while left > 0 and values[left - 1] >= half:
        left -= 1
    while right + 1 < len(values) and values[right + 1] >= half:
        right += 1
    if left == 0 or right + 1 == len(values):
        return None
    a = left - 1 + (half - values[left - 1]) / (values[left] - values[left - 1])
    b = right + (values[right] - half) / (values[right] - values[right + 1])
    return float(b - a), float(origin + (a + b) / 2)


def features(run, frame, pole, mullion):
    x1, x2 = pole - 28, mullion - 9
    y = 2 * Y_BAND[0]
    h = 2 * (Y_BAND[1] - Y_BAND[0])
    glass = pixels(run, frame, (x1, y, 56, h))
    chroma = np.maximum(0, glass[..., 0] - glass[..., 1])
    samples = [half_width(profile, x1) for profile in np.median(chroma.reshape(23, 10, -1), axis=1)]
    samples = np.array([profile for profile in samples if profile is not None])
    if len(samples) < 15 or np.percentile(samples[:, 1], 90) - np.percentile(samples[:, 1], 10) > 16:
        return None
    width, center = np.median(samples, axis=0)
    wood = pixels(run, frame, (x2, y, 18, h)) @ np.array([0.2126, 0.7152, 0.0722], dtype=np.float32)
    edge = half_width(np.abs(np.diff(np.median(wood, axis=0))), x2)
    if edge is None or not 6 <= width <= 45 or not 0.5 <= edge[0] <= 3.5:
        return None
    input_pixels = pixels(run, frame, (x1, y, 56, h), "input")
    input_chroma = np.maximum(0, input_pixels[..., 0] - input_pixels[..., 1])
    input_samples = [half_width(profile, x1 // 2) for profile in np.median(input_chroma.reshape(23, 5, -1), axis=1)]
    input_samples = [profile for profile in input_samples if profile is not None]
    if len(input_samples) < 15:
        return None
    input_width, input_center = np.median(input_samples, axis=0) * 2
    return {"pole_width": float(width), "pole_center": float(center), "pole_input_width": input_width,
            "pole_input_center": float(input_center), "pole_broadening": float(width - input_width),
            "pole_center_shift": float(center - input_center),
            "mullion_width": edge[0],
            "mullion_center": edge[1], "pole_roi": [x1, y, 56, h], "mullion_roi": [x2, y, 18, h]}


def guides(run, frames):
    path, mode, (origin_x, origin_y, width, height), _ = run
    if mode == "SR":
        return {"status": "not_requested"}
    manifest_path = path / "run.json"
    if not manifest_path.is_file():
        return {"status": "manifest_missing"}
    settings = json.loads(manifest_path.read_text(encoding="utf-8-sig"))["settings"]
    if str(settings.get("DARNER_RR_HIT")) != "1":
        return {"status": "not_requested"}

    def read_layer(frame, name, suffix, channels, x, y):
        x, y = x - origin_x, y - origin_y
        if x < 0 or y < 0 or x + 12 > width or y + 56 > height:
            raise ValueError(f"{path.name}: pole guide crop leaves the sequence at frame {frame}")
        file = path / "frames" / f"sequence-{frame:08}-{name}-{width}x{height}.{suffix}"
        dtype = "<f4" if suffix == "r32f" else "<f2"
        if file.stat().st_size != width * height * channels * np.dtype(dtype).itemsize:
            raise ValueError(f"{path.name}: invalid {name} size at frame {frame}")
        view = np.memmap(file, dtype=dtype, mode="r", shape=(height, width, channels))
        samples = view[y:y + 56, x:x + 12, :].astype(np.float32)
        if not np.isfinite(samples).all():
            raise ValueError(f"{path.name}: nonfinite {name} at frame {frame}")
        return samples

    rows = []
    distances = []
    for frame, center, phase in frames:
        x, y = round(center / 2) - 6, 300
        normal = read_layer(frame, "normal-roughness", "rgba16f", 4, x, y)
        alignment = normal[..., :3] @ GLASS_NORMAL
        glass = (normal[..., 3] < 0.07) & (alignment > 0.98)
        row = {"frame": frame, "phase": phase, "render_roi": [x, y, 12, 56], "glass_pixels": int(glass.sum())}
        for name in ("albedo", "specular-albedo"):
            color = read_layer(frame, name, "rgba16f", 4, x, y)[glass, :3]
            row[name + "_median_luma"] = float(np.median(color @ [0.2126, 0.7152, 0.0722])) if len(color) else None
        row["glass_roughness_median"] = float(np.median(normal[..., 3][glass])) if glass.any() else None
        row["glass_normal_dot_median"] = float(np.median(alignment[glass])) if glass.any() else None
        for suffix in ("r32f", "r16f"):
            try:
                hit = read_layer(frame, "hit-distance", suffix, 1, x, y)[..., 0]
                break
            except FileNotFoundError:
                continue
        else:
            row["distance_dump"] = "missing"
            rows.append(row)
            continue
        if np.any(hit < 0):
            raise ValueError(f"{path.name}: negative hit distance at frame {frame}")
        hits = hit[glass]
        environment = (hits == 65504) | (hits == np.finfo(np.float32).max)
        surface = hits[(hits > 0) & ~environment]
        distances.extend(surface.tolist())
        row.update(distance_dump=suffix, finite_surface_hits=int(surface.size),
                   environment_hits=int(environment.sum()), missing_ray_pixels=int((hits == 0).sum()),
                   surface_distance_median=float(np.median(surface)) if surface.size else None)
        rows.append(row)
    counted = sum(row["glass_pixels"] for row in rows if row["distance_dump"] != "missing")
    counts = {field: sum(row.get(field, 0) for row in rows)
              for field in ("finite_surface_hits", "environment_hits", "missing_ray_pixels")}
    return {"status": "measured" if counted else "unavailable", "frames": rows, "sampled_glass_pixels": counted,
            "frames_without_distance_dump": sum(row["distance_dump"] == "missing" for row in rows),
            "glass_pixels_without_distance_dump": sum(row["glass_pixels"] for row in rows if row["distance_dump"] == "missing"),
            "frames_without_glass_pixels": sum(row["glass_pixels"] == 0 for row in rows),
            "coverage": {field: count / counted if counted else None for field, count in counts.items()},
            "surface_distance_median": float(np.median(distances)) if distances else None}


def picture(run, frame, label=None, stage="output"):
    color = np.maximum(0, pixels(run, frame, tuple(2 * value for value in WINDOW), stage))
    rgb = np.uint8(np.round(255 * (color / (1 + color)) ** (1 / 2.2)))
    preview = Image.fromarray(rgb)
    if label is None:
        return preview
    image = Image.new("RGB", (rgb.shape[1], rgb.shape[0] + 25), (22, 22, 22))
    image.paste(preview, (0, 25))
    ImageDraw.Draw(image).text((7, 5), f"{run[1]} {frame} | {label}", fill="white")
    return image


def lighting_photo(path):
    replay = json.loads((path / "camera.tape.done").read_text(encoding="utf-8-sig"))
    with (path / "shots.csv").open(newline="", encoding="utf-8-sig") as file:
        shot = next((row for row in csv.DictReader(file) if row["shot"] == "05-static-after-pan"), None)
    if shot is None or int(shot["frame"]) < replay["frame"] or replay["samples"] < 5:
        raise ValueError(f"{path.name}: missing photograph after the controlled turn")
    image = Image.open(path / "shots" / "05-static-after-pan.png").convert("RGB")
    if image.size != (1920, 1080) or not 93.3 <= replay["yaw"] <= 93.65:
        raise ValueError(f"{path.name}: shaded regions must use the settled house view")
    rgb = np.asarray(image).astype(np.float32) / 255
    linear = np.where(rgb <= 0.04045, rgb / 12.92, ((rgb + 0.055) / 1.055) ** 2.4)
    luma = linear @ np.array([0.2126, 0.7152, 0.0722], dtype=np.float32)
    samples = {name: luma[y:y + h, x:x + w] for name, (x, y, w, h) in LIGHTING.items()}
    light = float(np.percentile(samples.pop("Lit foliage"), 90))
    if not 0.15 <= light <= 0.85:
        raise ValueError(f"{path.name}: lit reference is outside the exposure range")
    return image, int(shot["frame"]), replay, light, {name: values / light for name, values in samples.items()}


def finish(report, path):
    path = path.with_suffix(".json")
    path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"{report['result']}: {path}")
    sys.exit({"pass": 0, "regression": 1, "inconclusive": 2}[report["result"]])


parser = argparse.ArgumentParser(description="Compare or export native house-v19 window captures.")
parser.add_argument("--baseline", type=Path)
parser.add_argument("--candidate", type=Path)
parser.add_argument("--single-run", type=Path, help="Export one RR or SR window sequence")
parser.add_argument("--still-frames", type=int, nargs=3, metavar=("BEFORE", "TURN", "SETTLED"),
                    help="Select three still frames for the single-run export")
parser.add_argument("--baseline-label", default="Baseline")
parser.add_argument("--candidate-label", default="Candidate")
parser.add_argument("--output", type=Path, required=True, help="Path prefix for the JSON report and native images")
parser.add_argument("--report-only", action="store_true", help="Write the JSON report only")
parser.add_argument("--probe-gi", action="store_true", help="Compare settled shaded regions and a lit reference")
args = parser.parse_args()
if args.single_run:
    if args.baseline or args.candidate or args.report_only or args.probe_gi:
        parser.error("Use --single-run without comparison options.")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    report = {"run": str(args.single_run), "native_window_roi": [2 * value for value in WINDOW]}
    try:
        run = load_run(args.single_run)
        frame_ids = list(run[3])
        first, last = frame_ids[0], frame_ids[-1]
        first_yaw, last_yaw = run[3][first][3], run[3][last][3]
        mid_yaw = (first_yaw + last_yaw) / 2
        moving = [frame for frame, camera in run[3].items() if camera[4] >= 0.04]
        if not moving:
            raise ValueError("The sequence must include the camera turn.")
        still_frames = args.still_frames or [first, min(moving, key=lambda frame: abs(run[3][frame][3] - mid_yaw)), last]
        if not (first <= still_frames[0] < still_frames[1] < still_frames[2] <= last):
            raise ValueError("Select three distinct still frames in capture order.")
        phases = dict(zip(still_frames, ("before-turn", "turn", "settled")))
        stem = args.output.name
        mode = "DLSS Ray Reconstruction" if run[1] == "RR" else "DLSS Super Resolution"
        output_frames = []
        comparison_frames = []
        still_panels = []
        for frame in frame_ids:
            input_image = picture(run, frame, stage="input")
            output_image = picture(run, frame)
            output_frames.append(output_image)
            width, height = output_image.size
            panel = Image.new("RGB", (width * 2, height + 25), (22, 22, 22))
            panel.paste(input_image.resize(output_image.size, Image.Resampling.NEAREST), (0, 25))
            panel.paste(output_image, (width, 25))
            draw = ImageDraw.Draw(panel)
            draw.text((7, 5), f"Input | frame {frame}", fill="white")
            draw.text((width + 7, 5), mode, fill="white")
            comparison_frames.append(panel)
            if frame in phases:
                still_panels.append(panel)
                for stage, image in (("input", input_image), ("output", output_image)):
                    image.save(args.output.with_name(f"{stem}-{phases[frame]}-{stage}.png"))
        for name, images in (("output", output_frames), ("input-output", comparison_frames)):
            images[0].save(args.output.with_name(f"{stem}-{name}.webp"), save_all=True, append_images=images[1:],
                           duration=40, loop=0, lossless=True, method=1)
        sheet = Image.new("RGB", (still_panels[0].width, still_panels[0].height * len(still_panels)))
        for index, panel in enumerate(still_panels):
            sheet.paste(panel, (0, index * panel.height))
        sheet.save(args.output.with_name(f"{stem}-stills.png"))
        report.update(result="pass", mode=mode, frame_ids=[first, last], playback_fps=25, duration_seconds=len(frame_ids) / 25,
                      still_frames={phase: frame for frame, phase in phases.items()})
    except (KeyError, OSError, ValueError) as error:
        report.update(result="inconclusive", reason=str(error))
    finish(report, args.output)

if not args.baseline or not args.candidate or args.still_frames:
    parser.error("Use --baseline and --candidate for comparison, or use --single-run for export.")
report = {"candidate": str(args.candidate), "baseline": str(args.baseline), "native_window_roi": [2 * v for v in WINDOW]}

if args.probe_gi:
    report.pop("native_window_roi")
    try:
        baseline_image, baseline_frame, baseline_pose, baseline_light, baseline_shade = lighting_photo(args.baseline)
        candidate_image, candidate_frame, candidate_pose, candidate_light, candidate_shade = lighting_photo(args.candidate)
        angle, distance = pose_delta((0, baseline_pose["position"], baseline_pose["forward"], 0, 0),
                                     (0, candidate_pose["position"], candidate_pose["forward"], 0, 0))
        if angle > POSE_TOLERANCE[0] or distance > POSE_TOLERANCE[1] or not 0.60 <= candidate_light / baseline_light <= 1.67:
            raise ValueError("The settled photographs differ in pose or lit-reference exposure")
        report.update(baseline_frame=baseline_frame, candidate_frame=candidate_frame,
                      pose_degrees=angle, position_difference=distance, roi=LIGHTING,
                      baseline_lit_p90=baseline_light, candidate_lit_p90=candidate_light)
        shade = {}
        for name, values in baseline_shade.items():
            observed = candidate_shade[name]
            floor = 0.65 * np.percentile(values, 20)
            shade[name] = {
                "baseline_median": float(np.median(values)),
                "candidate_median": float(np.median(observed)),
                "median_ratio": float(np.median(observed) / np.median(values)),
                "p25_ratio": float(np.percentile(observed, 25) / np.percentile(values, 25)),
                "extra_dark_fraction": float(np.mean(observed < floor) - np.mean(values < floor)),
            }
        report["shade"] = shade
        dim = sum(row["median_ratio"] < 0.75 for row in shade.values())
        mottled = any(row["p25_ratio"] < 0.80 and row["extra_dark_fraction"] >= 0.12 for row in shade.values())
        report["result"] = "regression" if dim >= 2 or mottled else "pass"
        if not args.report_only:
            column, height = 245, 222
            image = Image.new("RGB", (4 * column, 2 * height), (22, 22, 22))
            draw = ImageDraw.Draw(image)
            for row, (source, label) in enumerate(((candidate_image, args.candidate_label),
                                                   (baseline_image, args.baseline_label))):
                for col, (name, (x, y, w, h)) in enumerate(LIGHTING.items()):
                    draw.text((col * column + 5, row * height + 4), f"{label} | {name}", fill="white")
                    image.paste(source.crop((x, y, x + w, y + h)), (col * column, row * height + 25))
            image.save(args.output.with_suffix(".png"))
    except (KeyError, OSError, ValueError) as error:
        report.update(result="inconclusive", reason=str(error))
    finish(report, args.output)

try:
    baseline, candidate = load_run(args.baseline), load_run(args.candidate)
    report["modes"] = {"baseline": baseline[1], "candidate": candidate[1]}
    start_a, start_b = next(iter(candidate[3])), next(iter(baseline[3]))
    angle, distance = pose_delta(candidate[3][start_a], baseline[3][start_b])
    initial_matched = angle <= POSE_TOLERANCE[0] and distance <= POSE_TOLERANCE[1]
    report["initial_pose"] = {"candidate_frame": start_a, "baseline_frame": start_b,
                              "degrees": angle, "position_difference": distance, "matched": initial_matched}
    if initial_matched and all(99.35 <= run[3][start][3] <= 99.55
                               for run, start in ((candidate, start_a), (baseline, start_b))):
        preroll = {}
        for side, run, start in (("candidate", candidate, start_a), ("baseline", baseline, start_b)):
            samples = []
            frames = []
            for frame, camera in run[3].items():
                drift, translation = pose_delta(camera, run[3][start])
                if drift > 0.03 or translation > POSE_TOLERANCE[1]:
                    break
                row = features(run, frame, 3624, 3406)
                if row is not None and abs(row["mullion_center"] - 3406) <= 3:
                    frames.append(frame)
                    samples.append(row)
            if samples:
                preroll[side] = {"frames": frames, **{
                    field: float(np.median([row[field] for row in samples]))
                    for field in ("pole_input_width", "pole_width", "pole_broadening", "mullion_center")
                }}
        if len(preroll) == 2:
            report["initial_medians"] = preroll
    matches = []
    settled = []
    accepted_baseline = set()
    settled_baseline = set()
    last_candidate_motion = max((frame for frame, camera in candidate[3].items() if camera[4] >= 0.02), default=start_a)
    last_baseline_motion = max((frame for frame, camera in baseline[3].items() if camera[4] >= 0.02), default=start_b)
    for index, camera in candidate[3].items():
        yaw, step = camera[3:]
        if not WINDOW_YAW[0] <= yaw <= WINDOW_YAW[1]:
            continue
        ranked = []
        for ref, reference in baseline[3].items():
            their_step = reference[4]
            angle, distance = pose_delta(camera, reference)
            moving = step >= 0.04 and their_step >= 0.04
            quiet = index > last_candidate_motion and ref > last_baseline_motion and ref not in settled_baseline
            if (angle <= POSE_TOLERANCE[0] and distance <= POSE_TOLERANCE[1]
                    and abs(step - their_step) <= ANGULAR_STEP_TOLERANCE and (moving or quiet)):
                ranked.append((angle + 3 * distance + 0.2 * abs(step - their_step), ref, angle, distance, moving))
        if not ranked:
            continue
        _, ref, angle, distance, moving = min(ranked)
        if moving and ref in accepted_baseline:
            continue
        pole = round(3284 + 55 * (yaw - 93.45))
        mullion = round(3490 + 34 * (yaw - 93.45))
        observed = features(candidate, index, pole, mullion)
        reference = features(baseline, ref, pole, mullion)
        if observed is None or reference is None or abs(observed["mullion_center"] - reference["mullion_center"]) > 3:
            continue
        row = {"candidate_frame": index, "baseline_frame": ref, "yaw": yaw, "pose_degrees": angle,
               "position_difference": distance, "candidate_step_degrees": step,
               "baseline_step_degrees": baseline[3][ref][4], "candidate": observed, "baseline": reference}
        row["baseline_deltas"] = {
            field: observed[field] - reference[field] for field in (
                "pole_input_width", "pole_width", "pole_broadening", "pole_input_center", "pole_center", "pole_center_shift"
            )
        }
        if moving:
            matches.append(row)
            accepted_baseline.add(ref)
        else:
            settled.append(row)
            settled_baseline.add(ref)
    report["turn_pairs"] = matches
    report["settled_pairs"] = settled
    if len(matches) < 6 or not settled:
        raise ValueError(f"Only {len(matches)} matched moving pairs and {len(settled)} settled pairs locate the fixture")
    differences = [row["candidate"]["pole_width"] - row["baseline"]["pole_width"] for row in matches]
    ratios = [row["candidate"]["pole_width"] / row["baseline"]["pole_width"] for row in matches]
    report["pole_median_delta"] = float(np.median(differences))
    report["pole_median_ratio"] = float(np.median(ratios))
    report["fraction_more_than_two_pixels_wider"] = float(np.mean(np.array(differences) > 2))
    report["moving_medians"] = {
        side: {field: float(np.median([row[side][field] for row in matches]))
               for field in ("pole_input_width", "pole_width", "pole_broadening", "pole_center_shift", "mullion_width")}
        for side in ("candidate", "baseline")
    }
    report["settled_medians"] = {
        side: {field: float(np.median([row[side][field] for row in settled]))
               for field in ("pole_input_width", "pole_width", "pole_broadening")}
        for side in ("candidate", "baseline")
    }
    report["median_baseline_deltas"] = {
        field: float(np.median([row["baseline_deltas"][field] for row in matches]))
        for field in ("pole_input_width", "pole_width", "pole_broadening", "pole_input_center", "pole_center", "pole_center_shift")
    }
    excess = [row["baseline_deltas"]["pole_broadening"] for row in matches]
    report["fraction_added_excess_over_two_pixels"] = float(np.mean(np.array(excess) > 2))
    report["output_width_regression"] = (report["pole_median_delta"] >= 4 and report["pole_median_ratio"] >= 1.25
        and report["fraction_more_than_two_pixels_wider"] >= 0.70)
    report["added_broadening_regression"] = (candidate[1] == "RR" and report["pole_median_delta"] > 0
        and report["median_baseline_deltas"]["pole_broadening"] >= 4
        and report["fraction_added_excess_over_two_pixels"] >= 0.70)
    report["result"] = "regression" if report["added_broadening_regression"] else "pass"
    last = settled[-1]
    useful = min(matches, key=lambda row: abs(row["candidate"]["pole_width"] - row["baseline"]["pole_width"]
                                              - report["pole_median_delta"]))
    report["still_turn_pair"] = useful
    report["still_settled_pair"] = last
    report["pole_guides"] = {
        side: guides(run, [(row[f"{side}_frame"], row[side]["pole_center"], phase)
                           for phase, rows in (("turn", matches), ("settled", [last])) for row in rows])
        for side, run in (("candidate", candidate), ("baseline", baseline))
    }
    initial = "Before turn" if initial_matched else "Before turn, different poses"
    phases = [(start_a, start_b, initial), (useful["candidate_frame"], useful["baseline_frame"], "Pose-matched turn"),
              (last["candidate_frame"], last["baseline_frame"], "Pose-matched settled")]
    if not args.report_only:
        w, h = WINDOW[2] * 2, WINDOW[3] * 2 + 25
        still = Image.new("RGB", (w * 3, h * 2))
        for col, (a, b, label) in enumerate(phases):
            still.paste(picture(candidate, a, f"{args.candidate_label}, {label}"), (w * col, 0))
            still.paste(picture(baseline, b, f"{args.baseline_label}, {label}"), (w * col, h))
        still.save(args.output.with_suffix(".png"))
        loop = []
        for a, b, label in [phases[0], *((r["candidate_frame"], r["baseline_frame"], "Pose-matched turn")
                                          for r in matches), phases[-1]]:
            panel = Image.new("RGB", (w * 2, h))
            panel.paste(picture(candidate, a, f"{args.candidate_label}, {label}"), (0, 0))
            panel.paste(picture(baseline, b, f"{args.baseline_label}, {label}"), (w, 0))
            loop.append(panel)
        loop[0].save(args.output.with_suffix(".webp"), save_all=True, append_images=loop[1:],
                     duration=[650] + [75] * len(matches) + [650], loop=0, lossless=True, method=1)
except (KeyError, OSError, ValueError) as error:
    report["result"] = "inconclusive"
    report["reason"] = str(error)

finish(report, args.output)

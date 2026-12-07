import argparse
import csv
import json
import re
import sys
from collections import Counter
from pathlib import Path

from house_window import WINDOW, WINDOW_YAW, Y_BAND, features, load_run, pixels, pose_delta, window_feature_centers
import numpy as np
from PIL import Image, ImageDraw


POSE_TOLERANCE = (0.10, 0.03)
ANGULAR_STEP_TOLERANCE = 0.08
MOTION_DIFFERENCE_PX = 0.125
SPECULAR_MOTION_SOURCES = (
    "No usable history or primary motion",
    "Verified visible secondary",
    "No finite surface hit",
    "Rough or invalid reflector normal",
    "Invalid primary depth",
    "Back-facing or grazing reflector",
    "Secondary outside the current view",
    "Secondary overlaps the primary texel",
    "Current visible depth mismatch",
    "Current target normal or motion invalid, or target faces away",
    "Previous raster unavailable or overlaps the primary texel",
    "Previous depth mismatch",
    "Previous normal mismatch",
    "Invalid previous virtual projection",
    "Verified static reflected triangle",
)
MOTION_GROUPS = ("fallback", "visible_secondary", "static_triangle")
GLASS_NORMAL = np.array([-0.990, 0.140, 0.007], dtype=np.float32)
LIGHTING = {
    "Lit foliage": (65, 0, 53, 55),
    "Shaded facade": (775, 304, 58, 84),
    "Shaded trim": (613, 303, 47, 105),
    "Shaded pavement": (60, 950, 245, 80),
}
FACADE_CONTEXT = (775, 304, 104, 197)
FLOWER_ROI = (3282, 940, 80, 170)
FLICKER_REGIONS = {
    "pole_glass": (3260, 516, 70, 194),
    "flowers": FLOWER_ROI,
    "mullion": (3482, 516, 16, 194),
}
FLICKER_LIMIT_STOPS = 0.30
MIN_SETTLED_PAIRS = 8
OPAQUE_TLAS_SLOTS = (230, 231, 232)
MIN_TLAS_PRESENTS = 8
TLAS_REPORTS_PER_PRESENT = 12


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


def settled_frames(run, end_motion):
    cameras = run[3]
    anchor = cameras[max(cameras)]
    if not 93.35 <= anchor[3] <= 93.55:
        return []
    frames = []
    for frame, camera in cameras.items():
        angle, distance = pose_delta(camera, anchor)
        if frame > end_motion and angle <= 0.01 and distance <= 0.002:
            frames.append(frame)
    return frames


def settled_region(run, frames, region, stage):
    previous = None
    changes, red_fraction, brightness = [], [], []
    for frame in frames:
        rgb = pixels(run, frame, region, stage)
        r, g, b = rgb.transpose(2, 0, 1)
        red_fraction.append(float(np.mean((r > 1.3*g) & (r > 1.2*b) & (r-np.maximum(g, b) > 0.012))))
        linear = rgb @ [0.2126, 0.7152, 0.0722]
        brightness.append(float(np.median(linear)))
        luma = np.log2(np.maximum(linear, 0.001))
        if previous is not None and frame == previous[0] + 1:
            delta = luma - previous[1]
            changes.append(float(np.percentile(np.abs(delta - np.median(delta)), 90)))
        previous = frame, luma
    return {"frames": frames, "consecutive_pairs": len(changes),
            "median_red_fraction": float(np.median(red_fraction)) if red_fraction else None,
            "median_linear_luma": float(np.median(brightness)) if brightness else None,
            "median_p90_local_luma_change_stops": float(np.median(changes)) if len(changes) >= MIN_SETTLED_PAIRS else None,
            "p90_p90_local_luma_change_stops": float(np.percentile(changes, 90)) if len(changes) >= MIN_SETTLED_PAIRS else None}


def opaque_tlas_order(run):
    path, _, _, cameras = run
    manifest = path / "run.json"
    if not manifest.is_file():
        return {"result": "not_requested"}
    settings = json.loads(manifest.read_text(encoding="utf-8-sig"))["settings"]
    if str(settings.get("DARNER_DIAG_HW_RT_ORDER")) != "1":
        return {"result": "not_requested"}

    eval_present = re.compile(r"Ray Reconstruction sequence frame id=(\d+) .*?\bpresent=(\d+)\b")
    binding = re.compile(
        r"hardware RT opaque TLAS order present=(\d+) recorded_present=(\d+) list=(0x[\da-fA-F]+) slot=(\d+)"
        r" .*?\b(bound_gpu|recorded_gpu)=(0x[\da-fA-F]+) expected_gpu=(0x[\da-fA-F]+)\b"
    )
    presents, events = {}, []
    with (path / "stderr.txt").open(encoding="utf-8", errors="replace") as log:
        for line in log:
            if "Ray Reconstruction sequence frame id=" in line:
                match = eval_present.search(line)
                if match is not None and int(match[1]) in cameras:
                    presents.setdefault(int(match[1]), set()).add(int(match[2]))
            elif "hardware RT opaque TLAS order" in line:
                events.append(line)
    if len(presents) != len(cameras) or any(len(values) != 1 for values in presents.values()):
        return {"result": "inconclusive", "reason": "The sequence lacks an unambiguous present for each evaluation."}
    captured = set().union(*presents.values())
    first, last = min(captured), max(captured)

    samples = Counter()
    address_fields = Counter()
    by_slot = {slot: {"matched": 0, "mismatched": 0, "unknown": 0} for slot in OPAQUE_TLAS_SLOTS}
    groups, last_group = {}, {}
    malformed = 0
    for line in events:
        match = binding.search(line)
        if match is None:
            present = re.search(r"hardware RT opaque TLAS order present=(\d+)\b", line)
            malformed += int(present is None or first <= int(present[1]) <= last)
            continue
        present, recorded, cmdlist, slot, kind, bound, expected = match.groups()
        present, slot = int(present), int(slot)
        if not first <= present <= last or slot not in by_slot:
            continue
        key = present, cmdlist
        groups.setdefault(key, set()).add(slot)
        last_group[present] = key
        samples[present] += 1
        address_fields[kind] += 1
        status = "unknown"
        if int(expected, 16):
            status = "matched" if int(bound, 16) == int(expected, 16) else "mismatched"
        counts = by_slot[slot]
        counts[status] += 1
        if status != "matched":
            counts.setdefault(f"first_{status}", {"present": present, "recorded_present": int(recorded), "command_list": cmdlist,
                                                   kind: bound, "expected_gpu": expected})

    complete_presents = set()
    incomplete_groups, capped_groups = [], []
    for key, slots in groups.items():
        present, cmdlist = key
        missing = sorted(set(OPAQUE_TLAS_SLOTS) - slots)
        if not missing:
            complete_presents.add(present)
            continue
        entry = {"present": present, "command_list": cmdlist, "missing_slots": missing}
        if key == last_group[present] and samples[present] == TLAS_REPORTS_PER_PRESENT:
            capped_groups.append(entry)
        else:
            incomplete_groups.append(entry)

    full_coverage = len(complete_presents & captured)
    mismatched = sum(counts["mismatched"] for counts in by_slot.values())
    unknown = sum(counts["unknown"] for counts in by_slot.values())
    result = "pass"
    if mismatched:
        result = "regression"
    elif unknown or malformed or incomplete_groups or full_coverage < MIN_TLAS_PRESENTS:
        result = "inconclusive"
    return {"result": result, "present_range": [first, last], "captured_presents": len(captured),
            "minimum_captured_presents": MIN_TLAS_PRESENTS, "captured_presents_with_all_slots": full_coverage,
            "observed_presents": len(samples), "unobserved_presents": last - first + 1 - len(samples),
            "captured_presents_without_all_slots": sorted(captured - complete_presents),
            "samples": sum(samples.values()), "mismatched": mismatched, "unknown": unknown, "malformed": malformed,
            "incomplete_groups": incomplete_groups, "capped_groups": capped_groups, "address_fields": address_fields, "slots": by_slot}


def finish(report, path):
    path = path.with_suffix(".json")
    path.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"{report['result']}: {path}")
    sys.exit({"pass": 0, "regression": 1, "inconclusive": 2}[report["result"]])


def motion_residual(observed, predicted):
    error = observed - predicted
    motion_power = predicted @ predicted
    return {"observed_median_dx": float(np.median(observed)), "predicted_median_dx": float(np.median(predicted)),
            "median_signed_residual": float(np.median(error)), "median_absolute_residual": float(np.median(np.abs(error))),
            "p90_absolute_residual": float(np.percentile(np.abs(error), 90)),
            "median_absolute_residual_reverse_sign": float(np.median(np.abs(observed + predicted))),
            "median_absolute_residual_half_scale": float(np.median(np.abs(observed - predicted / 2))),
            "median_absolute_residual_double_scale": float(np.median(np.abs(observed - predicted * 2))),
            "observed_over_predicted_fit": float((predicted @ observed) / motion_power)
            if motion_power > len(predicted) * MOTION_DIFFERENCE_PX**2 else None}


def split_specular_motion(source, scene, specular, scale):
    result = {}
    counts = np.bincount(source.ravel(), minlength=len(SPECULAR_MOTION_SOURCES))
    classes = np.zeros(len(SPECULAR_MOTION_SOURCES), dtype=np.uint8)
    classes[1], classes[14] = 1, 2
    for index, kind in enumerate(MOTION_GROUPS):
        mask = classes[source] == index
        group = result[kind] = {"pixels": int(mask.sum()), "source_counts": {
            str(value): int(count) for value, count in enumerate(counts) if count and classes[value] == index}}
        if not group["pixels"]:
            continue
        primary, guide = -scene[mask] * scale, -specular[mask] * scale
        difference = np.linalg.norm(guide - primary, axis=1)
        group.update(scene_median_dxdy=np.median(primary, axis=0).tolist(),
                     specular_median_dxdy=np.median(guide, axis=0).tolist(),
                     median_difference_px=float(np.median(difference)), p90_difference_px=float(np.percentile(difference, 90)),
                     pixels_different_from_scene=int((difference > MOTION_DIFFERENCE_PX).sum()))
    return result


def summarize_source_motion(groups):
    result = {"frames": len(groups), "pixels": sum(group["pixels"] for group in groups),
              "pixels_different_from_scene": sum(group["pixels_different_from_scene"] for group in groups),
              "source_counts": {}}
    if groups:
        for group in groups:
            for value, count in group["source_counts"].items():
                result["source_counts"][value] = result["source_counts"].get(value, 0) + count
        for field in ("scene_median_dxdy", "specular_median_dxdy", "median_difference_px", "p90_difference_px"):
            result[f"median_frame_{field}"] = np.median([group[field] for group in groups], axis=0).tolist()
    return result


parser = argparse.ArgumentParser(description="Compare or export native house-v19 window captures.")
parser.add_argument("--baseline", type=Path)
parser.add_argument("--candidate", type=Path)
parser.add_argument("--single-run", type=Path, help="Export one RR or SR window sequence")
parser.add_argument("--scene-motion", type=Path, metavar="RUN", help="Compare scene motion to pole and mullion motion")
parser.add_argument("--independent-replay", action="store_true", help="Export both runs in their own 90-frame capture order")
parser.add_argument("--still-frames", type=int, nargs=3, metavar=("BEFORE", "TURN", "SETTLED"),
                    help="Select three still frames for the single-run export")
parser.add_argument("--baseline-label", default="Baseline")
parser.add_argument("--candidate-label", default="Candidate")
parser.add_argument("--output", type=Path, required=True, help="Path prefix for the JSON report and native images")
parser.add_argument("--report-only", action="store_true", help="Write the JSON report only")
parser.add_argument("--probe-gi", action="store_true", help="Compare settled shaded regions and a lit reference")
parser.add_argument("--stationary-flicker", action="store_true", help="Check flicker in settled render inputs and outputs")
args = parser.parse_args()
if args.scene_motion:
    if (args.baseline or args.candidate or args.single_run or args.still_frames or args.probe_gi
            or args.independent_replay or args.stationary_flicker):
        parser.error("Use --scene-motion with one run and an output path.")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    report = {"run": str(args.scene_motion), "units": "signed output pixels per DLSS evaluation", "pairs": []}
    try:
        run = load_run(args.scene_motion)
        log = (args.scene_motion / "stderr.txt").read_text(encoding="utf-8", errors="replace")
        camera_settings = set(re.findall(
            r"DLSS: upscaling recorded .*?render=\[(\d+), (\d+)\] output=\[(\d+), (\d+)\]"
            r".*?display_motion_vectors=(\w+).*?mvec_scale=\[([^,]+), ([^\]]+)\]", log,
        ))
        if len(camera_settings) != 1:
            raise ValueError("The log must report one DLSS motion vector scale.")
        rw, rh, ow, oh, display_motion, sx, sy = camera_settings.pop()
        if (int(rw), int(rh), int(ow), int(oh), display_motion) != (1920, 1080, 3840, 2160, "false"):
            raise ValueError("Use 1920×1080 scene motion vectors and 3840×2160 output.")
        mvec_scale = np.array([float(sx), float(sy)])
        if not np.isfinite(mvec_scale).all() or (mvec_scale == 0).any():
            raise ValueError("The scene motion vector scale must be finite and nonzero.")
        scale = np.array([int(ow), int(oh)]) * mvec_scale
        report.update(mode=run[1], streamline_mvec_scale=mvec_scale.tolist(), output_pixels_per_vector_unit=scale.tolist(),
                      vector_direction="current-to-previous", motion_rows_at_render_size=Y_BAND)
        present_at = {int(frame): int(present) for frame, present in re.findall(
            r"sequence frame id=(\d+) rr=\w+ reset=false present=(\d+)\b", log)}
        jitter_at = {int(frame): np.array([float(x), float(y)]) for frame, x, y in re.findall(
            r"sequence frame id=(\d+) rr=\w+ reset=false(?: present=\d+)? jitter=\[([^,]+), ([^\]]+)\]", log)}
        ox, oy, width, height = run[2]
        poses = run[3]
        last_motion = max((frame for frame, pose in poses.items() if pose[4] >= 0.04), default=max(poses))
        tracked = {frame: features(run, frame, *window_feature_centers(pose[3]))
                   for frame, pose in poses.items() if WINDOW_YAW[0] <= pose[3] <= WINDOW_YAW[1]}
        source_frames = {}
        for frame, pose in poses.items():
            current, previous = tracked.get(frame), tracked.get(frame - 1)
            yaw, step = pose[3:]
            tracked_pair = current and previous and (step >= 0.04 or frame > last_motion and step <= 0.01)
            filename = args.scene_motion / "frames" / f"sequence-{frame:08}-scene-motion-{width}x{height}.rg16f"
            source_file = filename.with_name(f"sequence-{frame:08}-specular-motion-source-{width}x{height}.r32u")
            has_source = source_file.is_file()
            if not tracked_pair and not has_source:
                continue
            if filename.stat().st_size != width * height * 4:
                raise ValueError(f"Frame {frame} has an invalid scene motion capture size.")
            motion = np.memmap(filename, dtype="<f2", mode="r", shape=(height, width, 2))
            reflected_file = filename.with_name(f"sequence-{frame:08}-specular-motion-{width}x{height}.rg32f")
            reflected = None
            if reflected_file.is_file():
                if reflected_file.stat().st_size != width * height * 8:
                    raise ValueError(f"Frame {frame} has an invalid specular motion capture size.")
                reflected = np.memmap(reflected_file, dtype="<f4", mode="r", shape=(height, width, 2))
            source = None
            if has_source:
                if reflected is None or source_file.stat().st_size != width * height * 4:
                    raise ValueError(f"Frame {frame} has a specular motion source without matching motion and dimensions.")
                source = np.memmap(source_file, dtype="<u4", mode="r", shape=(height, width))
                if (source >= len(SPECULAR_MOTION_SOURCES)).any() or not (np.isfinite(motion).all() and np.isfinite(reflected).all()):
                    raise ValueError(f"Frame {frame} has invalid specular motion source or vectors.")
                source_frames[frame] = split_specular_motion(source, motion, reflected, scale)
            if not tracked_pair:
                continue
            pair = {"previous_evaluation": frame - 1, "evaluation": frame, "yaw": yaw, "yaw_step": step,
                    "phase": "turn" if step >= 0.04 else "rest",
                    "present_gap": present_at[frame] - present_at[frame - 1] if frame in present_at and frame - 1 in present_at else None}
            if frame in jitter_at and frame - 1 in jitter_at:
                jitter_delta = (jitter_at[frame] - jitter_at[frame - 1]) * np.array([int(ow) / int(rw), int(oh) / int(rh)])
                if not np.isfinite(jitter_delta).all():
                    raise ValueError(f"Frame {frame} has invalid jitter.")
                pair["jitter_delta_output_px"] = jitter_delta.tolist()
            if source is not None:
                pair["source_motion"] = {"crop": source_frames[frame]}
            for label in ("mullion", "pole"):
                center = current[f"{label}_center"]
                x = round(center / 2) - ox
                strip = np.s_[Y_BAND[0] - oy:Y_BAND[1] - oy, x - 2:x + 3]
                sample = motion[strip].astype(np.float32)
                if sample.shape != (Y_BAND[1] - Y_BAND[0], 5, 2) or not np.isfinite(sample).all():
                    raise ValueError(f"Frame {frame} has invalid scene motion below the {label}.")
                dx, dy = -np.median(sample, axis=(0, 1)) * scale
                feature = pair[label] = {"observed_dx": center - previous[f"{label}_center"],
                                         "scene_predicted_dx": float(dx), "scene_predicted_dy": float(dy)}
                if reflected is not None:
                    guide = reflected[strip]
                    if not np.isfinite(guide).all():
                        raise ValueError(f"Frame {frame} has invalid specular motion below the {label}.")
                    dx, dy = -np.median(guide, axis=(0, 1)) * scale
                    different = np.linalg.norm((guide - sample) * scale, axis=2) > MOTION_DIFFERENCE_PX
                    feature.update(specular_predicted_dx=float(dx), specular_predicted_dy=float(dy),
                                   specular_strip_pixels=different.size, specular_pixels_different_from_scene=int(different.sum()))
                    if source is not None:
                        pair["source_motion"][label] = split_specular_motion(source[strip], sample, guide, scale)
            report["pairs"].append(pair)
        turn = [pair for pair in report["pairs"] if pair["phase"] == "turn"]
        rest = [pair for pair in report["pairs"] if pair["phase"] == "rest"]
        if len(turn) < 5:
            raise ValueError("At least five consecutive moving evaluations must show both features.")
        report["summary"] = {}
        one_present = [pair for pair in turn if pair["present_gap"] == 1]
        for group, pairs in (("all", turn), ("one_present", one_present), ("rest", rest)):
            summary = report["summary"][group] = {"pairs": len(pairs)}
            if not pairs:
                continue
            for label in ("mullion", "pole"):
                observed, predicted = (np.array([pair[label][field] for pair in pairs]) for field in ("observed_dx", "scene_predicted_dx"))
                feature = summary[label] = motion_residual(observed, predicted)
                feature["scene_predicted_median_dx"] = feature.pop("predicted_median_dx")
        report["bound_specular_motion"] = {"difference_threshold_output_px": MOTION_DIFFERENCE_PX,
            "capture_source": {"masked_frames": len(source_frames), "eligible_frames": len(poses)}}
        if source_frames:
            report["bound_specular_motion"]["source_codes"] = dict(enumerate(SPECULAR_MOTION_SOURCES))
            report["bound_specular_motion"]["capture_source"]["crop"] = {
                kind: summarize_source_motion([split[kind] for split in source_frames.values() if split[kind]["pixels"]])
                for kind in MOTION_GROUPS}
        for phase, pairs in (("turn", turn), ("rest", rest)):
            available = [pair for pair in pairs if "specular_predicted_dx" in pair["pole"]]
            phase_report = report["bound_specular_motion"][phase] = {"guide_pairs": len(available), "eligible_pairs": len(pairs)}
            if not available:
                continue
            masked = [pair for pair in available if "source_motion" in pair]
            phase_report["source_mask_pairs"] = len(masked)
            if masked:
                phase_report["source_motion"] = {}
                for region in ("crop", "mullion", "pole"):
                    region_report = phase_report["source_motion"][region] = {}
                    for kind in MOTION_GROUPS:
                        used = [pair for pair in masked if pair["source_motion"][region][kind]["pixels"]]
                        groups = [pair["source_motion"][region][kind] for pair in used]
                        entry = region_report[kind] = summarize_source_motion(groups)
                        if groups and region != "crop":
                            observed = np.array([pair[region]["observed_dx"] for pair in used])
                            for tag in ("scene", "specular"):
                                dx = np.array([group[f"{tag}_median_dxdy"][0] for group in groups])
                                entry[f"{tag}_median_absolute_residual"] = float(np.median(np.abs(observed - dx)))
            for label in ("mullion", "pole"):
                observed, scene, specular = (np.array([pair[label][field] for pair in available]) for field in
                                             ("observed_dx", "scene_predicted_dx", "specular_predicted_dx"))
                feature = phase_report[label] = {"scene": motion_residual(observed, scene), "specular": motion_residual(observed, specular),
                    "strip_pixels": sum(pair[label]["specular_strip_pixels"] for pair in available),
                    "pixels_different_from_scene": sum(pair[label]["specular_pixels_different_from_scene"] for pair in available)}
                if phase == "rest":
                    flow = np.array([[pair[label]["specular_predicted_dx"], pair[label]["specular_predicted_dy"]] for pair in available])
                    feature["p90_specular_speed_output_px"] = float(np.percentile(np.linalg.norm(flow, axis=1), 90))
                    jitter_pairs = [pair for pair in available if "jitter_delta_output_px" in pair]
                    if len(jitter_pairs) >= 5:
                        jitter = np.array([pair["jitter_delta_output_px"] for pair in jitter_pairs])
                        residual = np.array([[pair[label][f"specular_predicted_d{axis}"] - pair[label][f"scene_predicted_d{axis}"]
                                              for axis in ("x", "y")] for pair in jitter_pairs])
                        centered = jitter - jitter.mean(axis=0)
                        feature["specular_minus_scene_jitter_fit"] = {"pairs": len(jitter_pairs),
                            "same_axis_slopes": [(float((x @ y) / (x @ x)) if x.any() else None) for x, y in zip(centered.T, residual.T)]}
        control = report["summary"]["all"]["mullion"]
        error = control["median_absolute_residual"]
        if error > 0.5 or control["p90_absolute_residual"] > 1.5 or error >= min(
            control["median_absolute_residual_reverse_sign"], control["median_absolute_residual_half_scale"],
            control["median_absolute_residual_double_scale"],
        ):
            raise ValueError("The mullion does not confirm the scene vector direction and scale.")
        report["result"] = "pass"
    except (KeyError, OSError, ValueError) as error:
        report.update(result="inconclusive", reason=str(error))
    finish(report, args.output)

if args.single_run:
    if (args.baseline or args.candidate or args.report_only or args.probe_gi
            or args.independent_replay or args.stationary_flicker):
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
    parser.error("Use --baseline and --candidate for comparison, --single-run for export, or --scene-motion for motion analysis.")
report = {"candidate": str(args.candidate), "baseline": str(args.baseline), "native_window_roi": [2 * v for v in WINDOW]}

if args.independent_replay:
    if args.probe_gi or args.report_only or args.stationary_flicker:
        parser.error("Use --independent-replay without analysis options.")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    try:
        runs = [load_run(args.baseline), load_run(args.candidate)]
        if any(len(run[3]) != 90 for run in runs):
            raise ValueError("Each run must have 90 consecutive evaluations and camera poses.")
        labels = (args.baseline_label, args.candidate_label)
        frame_times = []
        for run in runs:
            manifest = run[0] / "run.json"
            if manifest.is_file():
                settings = json.loads(manifest.read_text(encoding="utf-8-sig"))["settings"]
                if settings.get("DARNER_RR") in ("0", "1") and (settings["DARNER_RR"] == "1") != (run[1] == "RR"):
                    raise ValueError(f"{run[0].name} did not capture its requested DLSS mode.")
        w, h = WINDOW[2] * 2, WINDOW[3] * 2 + 25
        loop = []
        for ids in zip(*(run[3] for run in runs)):
            panel = Image.new("RGB", (w * 2, h + 23), (22, 22, 22))
            ImageDraw.Draw(panel).text((7, 5), "Independent captures | Evaluation order", fill="white")
            for col, (run, frame, label) in enumerate(zip(runs, ids, labels)):
                yaw = run[3][frame][3]
                panel.paste(picture(run, frame, f"{label} | Yaw {yaw:.2f}°"), (w * col, 23))
            loop.append(panel)
        movie = args.output.with_suffix(".webp")
        loop[0].save(movie, save_all=True, append_images=loop[1:], duration=40, loop=0, quality=90, method=3)
        with Image.open(movie) as check:
            for frame in range(check.n_frames):
                check.seek(frame)
                check.load()
                frame_times.append(check.info["duration"])
        if frame_times != [40] * 90:
            raise ValueError("The replay must contain 90 frames of 40 ms each.")
        report.update(result="pass", playback_fps=25, frames=90, frame_duration_ms=40, frame_order="independent",
                      webp_quality=90, modes={"baseline": runs[0][1], "candidate": runs[1][1]},
                      baseline_frames=list(runs[0][3]), candidate_frames=list(runs[1][3]))
    except (KeyError, OSError, ValueError) as error:
        report.update(result="inconclusive", reason=str(error))
    finish(report, args.output)

if args.stationary_flicker:
    if args.probe_gi:
        parser.error("Use --stationary-flicker without --probe-gi.")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    report.update(output_regions=FLICKER_REGIONS, limit_stops=FLICKER_LIMIT_STOPS, minimum_pairs=MIN_SETTLED_PAIRS)
    runs = report["runs"] = {}
    anchors = {}
    for side in ("baseline", "candidate"):
        row = runs[side] = {"result": "inconclusive"}
        try:
            run = load_run(getattr(args, side))
            row["opaque_tlas_order"] = opaque_tlas_order(run)
            cameras = run[3]
            end_motion = max((frame for frame, camera in cameras.items() if camera[4] >= 0.02), default=max(cameras))
            anchor = cameras[max(cameras)]
            anchors[side] = anchor
            frames = settled_frames(run, end_motion)
            pairs = sum(b == a + 1 for a, b in zip(frames, frames[1:]))
            row.update(mode=run[1], yaw=anchor[3], valid_pose_count=len(frames), consecutive_pairs=pairs)
            if pairs < MIN_SETTLED_PAIRS:
                raise ValueError(f"Only {pairs} consecutive settled pairs locate the fixture.")
            metrics = row["regions"] = {
                name: {stage: settled_region(run, frames, region, stage) for stage in ("input", "output")}
                for name, region in FLICKER_REGIONS.items()
            }
            failures = row["regions_above_limit"] = {
                stage: [name for name in ("pole_glass", "flowers")
                        if metrics[name][stage]["median_p90_local_luma_change_stops"] > FLICKER_LIMIT_STOPS]
                for stage in ("input", "output")
            }
            row["flicker_result"] = "regression" if any(failures.values()) else "pass"
        except (KeyError, OSError, ValueError) as error:
            row["reason"] = str(error)
        results = {row.get("flicker_result", "inconclusive"), row.get("opaque_tlas_order", {}).get("result")}
        row["result"] = next((verdict for verdict in ("regression", "inconclusive") if verdict in results), "pass")
    results = {row["result"] for row in runs.values()}
    report["result"] = next((verdict for verdict in ("regression", "inconclusive") if verdict in results), "pass")
    if len(anchors) == 2:
        angle, distance = pose_delta(anchors["baseline"], anchors["candidate"])
        report["settled_pose"] = {"degrees": angle, "position_difference": distance}
        if angle > POSE_TOLERANCE[0] or distance > POSE_TOLERANCE[1]:
            report.update(result="inconclusive", reason="The runs differ in settled camera pose.")
    finish(report, args.output)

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
                      pose_degrees=angle, position_difference=distance, roi=LIGHTING, facade_context_roi=FACADE_CONTEXT,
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
                for col, (name, (x, y, w, h)) in enumerate((LIGHTING | {"Shaded facade": FACADE_CONTEXT}).items()):
                    draw.text((col * column + 5, row * height + 4), f"{label} | {name}", fill="white")
                    image.paste(source.crop((x, y, x + w, y + h)), (col * column, row * height + 25))
                    if name == "Shaded facade":
                        sx, sy, sw, sh = LIGHTING[name]
                        left, top = col * column + sx - x, row * height + 25 + sy - y
                        draw.rectangle((left, top, left + sw - 1, top + sh - 1), outline="#ffc81e")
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
    last_candidate_motion = max((frame for frame, camera in candidate[3].items() if camera[4] >= 0.02), default=start_a)
    last_baseline_motion = max((frame for frame, camera in baseline[3].items() if camera[4] >= 0.02), default=start_b)
    report["settled_flowers"] = {"output_roi": FLOWER_ROI}
    for side, run, end_motion in (("candidate", candidate, last_candidate_motion),
                                  ("baseline", baseline, last_baseline_motion)):
        if not 93.35 <= run[3][max(run[3])][3] <= 93.55:
            continue
        frames = settled_frames(run, end_motion)
        for stage in ("input", "output"):
            sample = settled_region(run, frames, FLOWER_ROI, stage)
            report["settled_flowers"].setdefault(side, {})[stage] = {field: sample[field] for field in (
                "frames", "consecutive_pairs", "median_red_fraction", "median_p90_local_luma_change_stops"
            )}
    eligible = {}
    reference_features = {}
    for index, camera in candidate[3].items():
        yaw, step = camera[3:]
        if not WINDOW_YAW[0] <= yaw <= WINDOW_YAW[1]:
            continue
        pose_pairs = []
        for ref, reference in baseline[3].items():
            their_step = reference[4]
            angle, distance = pose_delta(camera, reference)
            moving = step >= 0.04 and their_step >= 0.04
            quiet = index > last_candidate_motion and ref > last_baseline_motion
            if (angle <= POSE_TOLERANCE[0] and distance <= POSE_TOLERANCE[1]
                    and abs(step - their_step) <= ANGULAR_STEP_TOLERANCE and (moving or quiet)):
                pose_pairs.append((angle + 3 * distance + 0.2 * abs(step - their_step), ref, angle, distance, moving))
        if not pose_pairs:
            continue
        pole, mullion = window_feature_centers(yaw)
        observed = features(candidate, index, pole, mullion)
        if observed is None:
            continue
        for error, ref, angle, distance, moving in pose_pairs:
            key = (ref, pole, mullion)
            if key not in reference_features:
                reference_features[key] = features(baseline, ref, pole, mullion)
            reference = reference_features[key]
            if reference is None or abs(observed["mullion_center"] - reference["mullion_center"]) > 3:
                continue
            row = {"candidate_frame": index, "baseline_frame": ref, "yaw": yaw, "pose_degrees": angle,
                   "position_difference": distance, "candidate_step_degrees": step,
                   "baseline_step_degrees": baseline[3][ref][4], "candidate": observed, "baseline": reference}
            row["baseline_deltas"] = {
                field: observed[field] - reference[field] for field in (
                    "pole_input_width", "pole_width", "pole_broadening", "pole_input_center", "pole_center", "pole_center_shift"
                )
            }
            eligible[index, ref] = (error, moving, row)

    # Each prefix keeps the most pairs, then the least total pose error.
    empty = (0, 0.0, ())
    previous = [empty] * (len(baseline[3]) + 1)
    for index in candidate[3]:
        current = [empty]
        for j, ref in enumerate(baseline[3]):
            best = max(current[-1], previous[j + 1], key=lambda choice: choice[:2])
            pair = eligible.get((index, ref))
            if pair is not None:
                error, moving, row = pair
                count, negative_error, pairs = previous[j]
                matched = (count + 1, negative_error - error, (*pairs, (moving, row)))
                if matched[:2] > best[:2]:
                    best = matched
            current.append(best)
        previous = current
    _, _, pairs = previous[-1]
    matches = [row for moving, row in pairs if moving]
    settled = [row for moving, row in pairs if not moving]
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

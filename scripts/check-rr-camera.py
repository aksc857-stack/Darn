import argparse
import json
import re
from pathlib import Path

from house_window import START
import numpy as np


FRAME = re.compile(
    r"sequence frame id=(\d+) rr=true reset=false present=(\d+) .*?"
    r"position=Some\(\[([^]]+)\]\) forward=Some\(\[([^]]+)\]\)"
)
SETTINGS = re.compile(r"upscaling recorded in place.*mvec_scale=\[([^]]+)\].*fov=([0-9.]+)")
DEPTH_STAGE = "b0b1393933688a5a"
PANE_NORMAL = [-0.990, 0.140, 0.007]
AXIS_SCALE = np.array([2.0, -2.0])


def vector(value):
    return np.array([float(part) for part in value.split(",")])


def axes(forward):
    right = np.cross(forward, [0, 0, 1])
    right /= np.linalg.norm(right)
    return np.stack((right, np.cross(right, forward), -forward))


def measure(run):
    log = (run / "stderr.txt").read_text(encoding="utf-8-sig", errors="replace")
    start = START.search(log)
    settings = SETTINGS.search(log)
    if not start or not settings:
        raise ValueError(f"{run}: missing capture or upscaler settings")
    left, top, width, height = (int(value) for value in start[3].split(","))
    render = np.array([1920, 1080])
    y, x = np.indices((height, width))
    ndc = ((np.column_stack((x.ravel(), y.ravel())) + [left, top] + 0.5) / render - 0.5) * AXIS_SCALE
    scale = np.array([render[1] / render[0], 1.0]) / np.tan(float(settings[2]) / 2)
    motion_to_pixels = vector(settings[1]) * render
    frames = {int(frame): (int(present), vector(origin), vector(forward))
              for frame, present, origin, forward in FRAME.findall(log)}
    by_present = {}
    for frame, (present, _, _) in frames.items():
        by_present.setdefault(present, []).append(frame)

    size = f"{width}x{height}"
    for path in sorted((run / "frames").glob(f"reflection-*-{DEPTH_STAGE}-linear-depth-{size}.r32f")):
        present = int(path.name.split("-")[1])
        ids = by_present.get(present, [])
        if len(ids) != 1 or ids[0] - 1 not in frames:
            continue
        frame = ids[0]
        _, origin, forward = frames[frame]
        _, old_origin, old_forward = frames[frame - 1]
        delta = origin - old_origin
        if np.linalg.norm(delta) < 0.0008:
            continue
        frame_path = run / "frames" / f"sequence-{frame:08}"
        motion = np.fromfile(f"{frame_path}-scene-motion-{size}.rg16f", "<f2").reshape(-1, 2).astype(float)
        material = np.fromfile(f"{frame_path}-normal-roughness-{size}.rgba16f", "<f2").reshape(-1, 4)
        depth = np.fromfile(path, "<f4").astype(float)
        pane = (material[:, :3] @ PANE_NORMAL > 0.98) & (material[:, 3] < 0.07)
        valid = pane & np.isfinite(depth) & (depth > 0.1) & (depth < 1000) & np.isfinite(motion).all(axis=1)
        if valid.sum() < 100:
            continue
        measured = motion[valid] * motion_to_pixels
        view_xy = ndc[valid]
        view_depth = depth[valid]
        point = np.column_stack((view_xy / scale, -np.ones(len(view_xy)))) * view_depth[:, None]
        old_axes = axes(old_forward)
        rotated = point @ axes(forward) @ old_axes.T
        translation = delta @ old_axes.T
        errors, median_x = {}, {}
        for name, shift in [("rotation_only", 0), ("raw_origin", 1), ("physical_eye", -1)]:
            previous = rotated + shift * translation
            previous_ndc = previous[:, :2] * scale / -previous[:, 2, None]
            expected = (previous_ndc - view_xy) / AXIS_SCALE * render
            errors[name] = float(np.median(np.linalg.norm(expected - measured, axis=1)))
            median_x[name] = float(np.median(expected[:, 0]))
        yield {
            "run": run.name, "present": present, "evaluation": frame, "pixels": int(valid.sum()),
            "median_depth": float(np.median(view_depth)), "title_origin_delta": delta.tolist(),
            "measured_median_x_px": float(np.median(measured[:, 0])),
            "predicted_median_x_px": median_x, "median_error_px": errors,
        }


def main():
    parser = argparse.ArgumentParser(description="Compare both camera translation signs on the House-19 glass.")
    parser.add_argument("runs", type=Path, nargs="+")
    args = parser.parse_args()
    rows = [row for run in args.runs for row in measure(run)]
    if not rows:
        parser.exit(1, "The captures contain no matched depth and motion with camera translation.\n")
    print(json.dumps(rows, indent=2))
    if any(row["median_error_px"]["physical_eye"] >= row["median_error_px"]["raw_origin"] / 4 for row in rows):
        parser.exit(1, "The physical eye sign does not pass the motion comparison.\n")


if __name__ == "__main__":
    main()

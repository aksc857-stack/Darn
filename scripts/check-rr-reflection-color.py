import argparse
from collections import Counter
import json
from pathlib import Path
import re

from house_window import FRAME, START
import numpy as np


parser = argparse.ArgumentParser(description="Measure the opaque reflection red-channel diagnostic in RR Color Input.")
parser.add_argument("--reference", type=Path, required=True)
parser.add_argument("--stripes", type=Path, required=True)
parser.add_argument("--output", type=Path, required=True)
args = parser.parse_args()
report = {}
for label, run in (("reference", args.reference), ("stripes", args.stripes)):
    manifest = json.loads((run / "run.json").read_text(encoding="utf-8-sig"))
    enabled = manifest["settings"].get("DARNER_DIAG_RR_REFLECTION_STRIPES") == "1"
    if enabled != (label == "stripes"):
        parser.error(f"{run.name} has the wrong diagnostic setting.")
    log = (run / "stderr.txt").read_text(encoding="utf-8", errors="replace")
    starts = START.findall(log)
    if len(starts) != 1:
        parser.error(f"{run.name} requires one capture sequence.")
    first, count, region = starts[0]
    x, y, w, h = map(int, region.split(","))
    signature = (region, manifest["seedFiles"], manifest["rrDllSha256"])
    if label == "reference":
        reference_signature = signature
    elif signature != reference_signature:
        parser.error("The captures require the same crop, source save, and RR library.")
    columns = (x + np.arange(w)) % 32
    masks = ((columns >= 2) & (columns < 14), (columns >= 18) & (columns < 30))
    stages = []
    if enabled:
        phase_log = {int(p): phase == "true" for p, phase in re.findall(
            r"RR reflection stripe phase recording_present=(\d+) red_stripes=(true|false)", log)}
        for path in sorted((run / "frames").glob("reflection-*-4031c6c05fa7ec48-resolve-output-*.r32u")):
            prefix, present, _ = path.name.split("-", 2)
            raw_prefix = run / "frames" / f"{prefix}-{present}"
            owner = np.fromfile(f"{raw_prefix}-791a92afb55bdaf6-owners-{w}x{h}.r32u", dtype="<u4").reshape(h,w)
            source = np.fromfile(f"{raw_prefix}-4031c6c05fa7ec48-resolve-input-{w}x{h}.r11g11b10f",
                                 dtype="<u4").reshape(h,w)
            output = np.fromfile(path, dtype="<u4").reshape(h,w)
            direct = ((owner & 0xa0000000) == 0x80000000) & ((source & 0x7ff) >= 512)
            coverage = []
            for mask in masks:
                red = output[direct & mask] & 511
                if red.size < 100:
                    parser.error(f"Present {present} lacks lit direct samples in both stripes.")
                coverage.append(float((red > 0).mean()))
            p = int(present)
            active = p % 2 == 0
            if phase_log.get(p) != active or coverage[1] < .9 or (coverage[0] != 0 if active else coverage[0] < .9):
                parser.error(f"Present {p} has inconsistent stripe phase or reflection color: {coverage}")
            stages.append({"present": p, "active": active, "nonzero_red_fractions": coverage})
        if {stage["active"] for stage in stages} != {True, False}:
            parser.error("The resolve capture requires both stripe phases.")
    frames = {}
    presents = Counter()
    for line in log.splitlines():
        if "sequence frame id=" not in line:
            continue
        pose = FRAME.search(line)
        physical = re.search(r"\bpresent=(\d+)", line)
        if physical is None:
            continue
        present = int(physical[1])
        presents[present] += 1
        if pose and pose[2] == "true" and pose[3] == "false":
            frames[int(pose[1])] = (present, float(pose[4]), np.fromstring(pose[5], sep=","),
                                    np.fromstring(pose[6], sep=","))
    pairs = []
    for i in range(int(first), int(first) + int(count) - 1):
        if i not in frames or i + 1 not in frames:
            continue
        (p, exposure, pos, direction), (q, next_exposure, next_pos, next_direction) = frames[i], frames[i + 1]
        if (p % 2 != 0 or q != p + 1 or presents[p] != 1 or presents[q] != 1
                or np.linalg.norm(pos - next_pos) > 0.001 or np.linalg.norm(direction - next_direction) > 0.0001):
            continue
        images = []
        floor = np.ones((h, w), dtype=bool)
        for frame, scale in ((i, exposure), (i + 1, next_exposure)):
            if not np.isfinite(scale) or scale <= 0:
                parser.error(f"{run.name} has invalid exposure at frame {frame}.")
            prefix = run / "frames" / f"sequence-{frame:08}"
            normal = np.memmap(f"{prefix}-normal-roughness-{w}x{h}.rgba16f", dtype="<f2", mode="r", shape=(h,w,4))
            color = np.memmap(f"{prefix}-input-{w}x{h}.rgba16f", dtype="<f2", mode="r", shape=(h,w,4))
            images.append(color[..., :3].astype(np.float32) / scale)
            floor &= (normal[..., 2] > 0.95) & np.isfinite(images[-1]).all(axis=2)
        losses = []
        for mask in masks:
            selected = floor & mask
            if selected.sum() < 100:
                break
            active, control = (image[selected].mean(axis=0, dtype=np.float64) for image in images)
            if np.any(control <= 0):
                break
            losses.append((control - active) / control)
        if len(losses) == 2:
            pairs.append({"presents": [p, q], "stripe_minus_control_rgb": (losses[0] - losses[1]).tolist()})
    if len(pairs) < 8:
        parser.error(f"{run.name} needs at least eight adjacent settled pairs. Measured {len(pairs)}.")
    changes = np.array([pair["stripe_minus_control_rgb"] for pair in pairs])
    report[label] = {"run": str(run), "stages": stages, "pairs": pairs, "median_rgb": np.median(changes, axis=0).tolist(),
                     "p10_rgb": np.percentile(changes, 10, axis=0).tolist(),
                     "p90_rgb": np.percentile(changes, 90, axis=0).tolist()}
null = [abs(channel) for key in ("p10_rgb", "p90_rgb") for channel in report["reference"][key]]
null.extend(abs(channel) for key in ("p10_rgb", "p90_rgb") for channel in report["stripes"][key][1:])
report["red_detected_in_input"] = report["stripes"]["p10_rgb"][0] > max(null)
args.output.parent.mkdir(parents=True, exist_ok=True)
args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
print("Median stripe response (RGB)", report["stripes"]["median_rgb"])
raise SystemExit(0 if report["red_detected_in_input"] else 1)

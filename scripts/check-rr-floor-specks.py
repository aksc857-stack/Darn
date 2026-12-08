import argparse
import json
import math
from pathlib import Path
import re

from house_window import FRAME, START
import numpy as np


parser = argparse.ArgumentParser(description="Measure isolated bright samples on the bench floor in RR input and output.")
parser.add_argument("runs", nargs="+", type=Path)
parser.add_argument("--output", required=True, type=Path)
parser.add_argument("--expect-owned-distance", action="store_true")
args = parser.parse_args()
report = {}
for run in args.runs:
    if args.expect_owned_distance:
        settings = json.loads((run / "run.json").read_text(encoding="utf-8-sig"))["settings"]
        required = {"DARNER_HW_RT": "1", "DARNER_RR_FULL_GRID": "1", "DARNER_RR_OPAQUE_SSR": "0"}
        if any(settings.get(key) != value for key, value in required.items()):
            parser.error(f"{run.name} needs full-grid hardware reflections with opaque SSR disabled.")
    log = (run / "stderr.txt").read_text(encoding="utf-8", errors="replace")
    [(first, count, crop)] = START.findall(log)
    x, y, w, h = map(int, crop.split(","))
    poses = {int(i): (mode, reset, float(exposure), np.fromstring(position, sep=","),
                      np.fromstring(forward, sep=","))
             for i, mode, reset, exposure, position, forward in FRAME.findall(log)}
    owner_checks = []
    owners_at = {}
    for path in sorted((run / "frames").glob(f"reflection-*-791a92afb55bdaf6-owners-{w}x{h}.r32u")):
        present = int(path.name.split("-")[1])
        evaluations = re.findall(rf"sequence frame id=(\d+) rr=(\w+) reset=(\w+) present={present}\b", log)
        if len(evaluations) != 1 or evaluations[0][1:] != ("true", "false"):
            continue
        i = int(evaluations[0][0])
        if not int(first) <= i < int(first) + int(count):
            continue
        distance_file = run / "frames" / f"sequence-{i:08}-hit-distance-{w}x{h}.r32f"
        if not distance_file.exists():
            continue
        owners = np.fromfile(path, dtype="<u4").reshape(h,w)
        distance = np.fromfile(distance_file, dtype="<f4").reshape(h,w)
        title_hit = np.fromfile(path.with_name(path.name.replace("-owners-", "-hit-").replace(".r32u", ".rg16f")),
                                dtype="<f2").reshape(h,w,2)[...,0].astype(np.float32)
        normal = np.fromfile(run / "frames" / f"sequence-{i:08}-normal-roughness-{w}x{h}.rgba16f",
                             dtype="<f2").reshape(h,w,4)
        unowned = (owners == 0) & (normal[...,2] > .95)
        direct = ((owners & 0xa0000000) == 0x80000000) & (normal[...,2] > .95)
        owners_at[i] = owners[3:-3,3:-3]
        finite_hit = (distance > 0) & (distance < 65504)
        owner_checks.append({"present": present, "evaluation": i, "unowned": int(unowned.sum()),
                             "unowned_finite": int((unowned & finite_hit).sum()),
                             "unowned_equal_title_hit": int((unowned & finite_hit & (distance == title_hit)).sum()),
                             "direct_finite": int((direct & finite_hit).sum())})
    rows = []
    previous_rest = None
    for i in range(int(first) + 1, int(first) + int(count)):
        mode, reset, exposure, position, forward = poses[i]
        if mode != "true" or reset != "false" or poses[i-1][1] != "false":
            continue
        prev = poses[i-1][4]
        angle = math.degrees(math.atan2(np.linalg.norm(np.cross(prev, forward)), prev @ forward))
        phase = "turn" if angle >= .1 else "rest" if angle < .01 and np.linalg.norm(position-poses[i-1][3]) < .001 else None
        if not phase:
            continue
        prefix = run / "frames" / f"sequence-{i:08}"
        normal = np.memmap(f"{prefix}-normal-roughness-{w}x{h}.rgba16f", dtype="<f2", mode="r", shape=(h,w,4))
        floor = np.isfinite(normal).all(2) & (normal[..., 2] > .95)
        shell = [(dy, dx) for dy in (-3,0,3) for dx in (-3,0,3) if dy or dx]
        valid = floor[3:-3,3:-3].copy()
        for dy, dx in shell:
            valid &= floor[3+dy:h-3+dy,3+dx:w-3+dx]
        if not valid.any():
            raise ValueError(f"{run.name}: no floor samples at evaluation {i}.")
        row = {"evaluation": i, "phase": phase, "floor_pixels": int(valid.sum())}
        for stage, scale in (("input",1),("output",2)):
            rgba = np.memmap(f"{prefix}-{stage}-{w*scale}x{h*scale}.rgba16f",
                             dtype="<f2", mode="r", shape=(h*scale,w*scale,4))
            luma = (rgba[...,:3].astype(np.float32) @ np.array([.2126,.7152,.0722],np.float32)) / exposure
            if not np.isfinite(luma).all():
                raise ValueError(f"{run.name}: nonfinite {stage} at evaluation {i}.")
            if scale == 2:
                peak = luma.reshape(h,2,w,2).max(axis=(1,3))[3:-3,3:-3]
                luma = luma.reshape(h,2,w,2).mean(axis=(1,3))
            neighbors = np.stack([luma[3+dy:h-3+dy,3+dx:w-3+dx] for dy,dx in shell])
            local = np.partition(neighbors, 6, axis=0)[6]
            center = luma[3:-3,3:-3]
            spikes = valid & (center > 4 * local) & (center > local + .05)
            row[stage] = int(spikes.sum())
            if stage == "output":
                row["output_peak"] = int((valid & (peak > 4 * local) & (peak > local + .05)).sum())
                distance_file = Path(f"{prefix}-hit-distance-{w}x{h}.r32f")
                if distance_file.exists():
                    distance = np.memmap(distance_file, dtype="<f4", mode="r", shape=(h,w))[3:-3,3:-3]
                    groups = {"surface": (distance > 0) & (distance < 65504),
                              "environment": (distance == 65504) | (distance == np.finfo(np.float32).max),
                              "zero": distance == 0}
                    row["hit_distance"] = {key: [int((valid & group).sum()), int((spikes & group).sum())]
                                           for key, group in groups.items()}
                    if i in owners_at:
                        mask = (owners_at[i] == 0) & groups["surface"]
                        row["specks_with_unowned_distance"] = int((spikes & mask).sum())
                if phase == "rest":
                    if previous_rest is not None and previous_rest[0] == i-1:
                        _, last_valid, last_luma = previous_rest
                        row["rest_bright_transitions"] = int((spikes & last_valid & (center > 2 * last_luma)).sum())
                    previous_rest = (i, valid, center)
                category = Path(f"{prefix}-specular-motion-source-{w}x{h}.r32u")
                if category.exists():
                    source = np.memmap(category, dtype="<u4", mode="r", shape=(h,w))[3:-3,3:-3]
                    row["motion_source_floor"] = np.bincount(source[valid],minlength=15).tolist()
                    row["motion_source_specks"] = np.bincount(source[spikes],minlength=15).tolist()
        rows.append(row)
    summary = {}
    for phase in ("turn", "rest"):
        subset = [row for row in rows if row["phase"] == phase]
        if not subset:
            raise ValueError(f"{run.name}: no {phase} evaluations.")
        summary[phase] = {"frames": len(subset), "floor_samples": sum(row["floor_pixels"] for row in subset),
                          **{stage: sum(row[stage] for row in subset) for stage in ("input", "output", "output_peak")}}
        if phase == "rest":
            summary[phase]["rest_bright_transitions"] = sum(row.get("rest_bright_transitions", 0) for row in subset)
    report[run.name] = {"crop": [x,y,w,h], "summary": summary, "owner_checks": owner_checks, "rows": rows}
    print(run.name, summary, owner_checks)
args.output.parent.mkdir(parents=True, exist_ok=True)
args.output.write_text(json.dumps(report,indent=2) + "\n",encoding="utf-8")
if args.expect_owned_distance:
    for result in report.values():
        samples = result["owner_checks"]
        if not samples or any(row["unowned"] == 0 or row["direct_finite"] == 0 for row in samples):
            raise SystemExit(2)
        if any(row["unowned_finite"] for row in samples):
            raise SystemExit(1)

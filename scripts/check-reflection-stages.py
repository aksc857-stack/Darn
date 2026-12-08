import argparse
import hashlib
import json
import re
from pathlib import Path

from house_window import START, WINDOW_YAW, features, load_run, pixels, window_feature_centers
import numpy as np
from PIL import Image, ImageDraw


LUMA = np.array([0.2126, 0.7152, 0.0722], dtype=np.float32)
DRAW_NAMES = {
    "b0b1393933688a5a": "count",
    "791a92afb55bdaf6": "standard",
    "4031c6c05fa7ec48": "opaque",
    "34fb51b8a0312e82": "caustics",
    "63381c3250b287fa": "stock",
    "71883e40620a567a": "stock",
}
FORMATS = {26: "r11g11b10f", 34: "rg16f", 41: "r32f", 42: "r32u", 67: "rgb9e5"}


def decode(words, layout):
    channels = []
    if layout == 26:
        for offset, bits in ((0, 6), (11, 6), (22, 5)):
            mantissa = ((words >> offset) & ((1 << bits) - 1)).astype(np.float32)
            exponent = ((words >> (offset + bits)) & 31).astype(np.int32)
            significand = mantissa + np.where(exponent == 0, 0, 1 << bits)
            rgb = np.ldexp(significand, np.maximum(exponent, 1) - 15 - bits)
            channels.append(np.where(exponent == 31, np.nan, rgb))
    else:
        exponent = (words >> 27).astype(np.int32) - 24
        for offset in (0, 9, 18):
            channels.append(np.ldexp(((words >> offset) & 511).astype(np.float32), exponent))
    return np.stack(channels, axis=2).astype(np.float32)


def transition(profile, center, width, step, right):
    if right:
        profile = profile[::-1]
        center = len(profile) - 1 - center
    offsets = np.arange(len(profile))
    edge = center - width / (2 * step)
    low = profile[(offsets >= edge - 12 / step) & (offsets <= edge - 6 / step)]
    high = profile[np.abs(offsets - center) <= max(width / (4 * step), 1)]
    if not len(low) or not len(high):
        return None
    bottom = np.median(low)
    span = np.percentile(high, 75) - bottom
    if span < 0.006:
        return None
    values = (profile - bottom) / span
    limits = (0.2, 0.5, 0.8)
    lower, mid, upper = [np.flatnonzero((values[:-1] < n) & (values[1:] >= n)) for n in limits]
    mid = [j for j in mid if abs(j + 0.5 - edge) * step <= 7]
    if not mid:
        return None
    middle = min(mid, key=lambda j: abs(j + 0.5 - edge))
    starts = lower[lower <= middle]
    ends = upper[upper >= middle]
    if not len(starts) or not len(ends):
        return None
    start, end = starts[-1], ends[0]
    if (end + 1 - start) * step > 24 or np.maximum(0, -np.diff(values[start:end + 2])).sum() > 0.12:
        return None
    lo, hi = [j + (level - values[j]) / (values[j + 1] - values[j]) for j, level in zip((start, end), (0.2, 0.8))]
    return float((hi - lo) * step)


def budget_sample(report, present, allow_rest_queue_join):
    samples = [sample for sample in report["samples"] if sample["present"] == present]
    if len(samples) != 1:
        raise ValueError(f"Present {present} must have one stage capture.")
    sample = samples[0]
    if sample["join"] == "unique" and len(sample["edges"]) == 1:
        camera = sample["edges"][0]
        if camera["phase"] != "settled" or not 0 <= camera["yaw_step"] <= 0.01:
            raise ValueError(f"Present {present} must have a settled camera.")
        match = {"association": "unique", "frame": camera["frame_candidate"], "hdr_grid": sample.get("hdr_grid")}
    elif allow_rest_queue_join and sample.get("queue_rest_pose"):
        camera = match = sample["queue_rest_pose"]
    else:
        raise ValueError(f"Present {present} must match an eligible settled camera.")
    queue = sample.get("opaque_ray_queue", {})
    if queue.get("status") != "verified" or min(queue["groups"], queue["rays"]) <= 0:
        raise ValueError(f"Present {present} must have a verified, nonempty opaque queue.")
    grids = {}
    for kind in ("trace", "owners"):
        dimensions = {tuple(resource["dimensions"]) for resource in sample["stages"]
                      if resource["stage"] == kind and resource["sha256"]}
        if len(dimensions) != 1:
            raise ValueError(f"Present {present} must have one verified {kind} grid size.")
        grids[kind] = list(dimensions.pop())
    hdr = match["hdr_grid"]
    if hdr is None:
        raise ValueError(f"Present {present} has no verified HDR input grid.")
    return {"run": report["run"], "requested_present": sample.get("requested_present", present),
            "present": present, **match, "yaw": camera["yaw"],
            "position": camera["position"], "forward": camera["forward"], "grids": {**grids, "hdr": hdr}, "queue": queue}


parser = argparse.ArgumentParser(description="Inspect reflection stage captures by physical present.")
parser.add_argument("--run", type=Path)
parser.add_argument("--output", required=True, type=Path, help="Path prefix for the JSON report and pole crops")
parser.add_argument("--source-probe", type=Path, help="Check a same-dispatch reflection color probe")
parser.add_argument("--expect-source", choices=("current-only", "history"), help="Require a reflection color source")
parser.add_argument("--require-scaling-input", action="store_true", help="Require a causal result at the DLSS input")
parser.add_argument("--resolve-region", nargs=4, type=int, metavar=("X", "Y", "WIDTH", "HEIGHT"),
                    help="Compare same-present opaque resolve color in render pixels")
parser.add_argument("--normal-z", type=float, help="Require world normal Z above this value and finite, lit trace color")
parser.add_argument("--expect-current-copy", action="store_true", help="Fail if the resolve differs by more than one RGB9E5 step")
parser.add_argument("--expect-owner-copy", action="store_true", help="Check the copy only on verified direct-owner pixels")
parser.add_argument("--budget-reference", type=Path, help="Reference stage JSON from this checker")
parser.add_argument("--budget-presents", nargs=2, type=int, metavar=("REFERENCE", "CANDIDATE"))
parser.add_argument("--ray-ratio", nargs=2, type=float, metavar=("MIN", "MAX"), help="Allowed candidate-to-reference ratio")
parser.add_argument("--expect-owner-grid", nargs=2, type=int, metavar=("WIDTH", "HEIGHT"))
parser.add_argument("--allow-rest-queue-join", action="store_true", help="Use settled poses to compare physical queues")
args = parser.parse_args()
budget_args = (args.budget_reference, args.budget_presents, args.ray_ratio)
region_options = (args.resolve_region, args.normal_z is not None, args.expect_current_copy, args.expect_owner_copy)
if args.source_probe:
    if args.run or any(budget_args) or args.expect_owner_grid or args.allow_rest_queue_join or any(region_options):
        parser.error("Use --source-probe without stage inspection options.")
    report = {"probe": str(args.source_probe), "result": "inconclusive"}
    try:
        probe = json.loads(args.source_probe.read_text(encoding="utf-8-sig"))
        invocation = probe["invocation"]
        if (invocation["present"] < 1 or not re.fullmatch(r"[0-9a-f]{16}", invocation["shader"])
                or len(invocation["dispatch"]) != 3 or min(invocation["dispatch"]) < 1):
            raise ValueError("The capture lacks a physical present and a valid dispatch.")
        cases = probe["cases"]
        cases_order = ("baseline", "repeat", "prior", "current")
        if set(cases) != set(cases_order):
            raise ValueError("Capture the baseline, repeat, prior and current trials.")
        for field in ("root_sha256", "fixed_inputs_sha256", "initial_writes_sha256"):
            digest = cases["baseline"][field]
            if not re.fullmatch(r"[0-9a-f]{64}", digest) or any(row[field] != digest for row in cases.values()):
                raise ValueError(f"The trials disagree on {field}.")
        planes = {"prior", "current", "resolve"}
        if "scaling_input" in cases["baseline"]["planes"]:
            planes.add("scaling_input")
        if args.require_scaling_input and "scaling_input" not in planes:
            raise ValueError("Capture the DLSS input after each trial.")

        data, signatures = {}, {}
        root = args.source_probe.resolve().parent
        for case in cases_order:
            trial = cases[case]
            if trial["invocation"] != invocation or set(trial["planes"]) != planes:
                raise ValueError(f"{case}: capture the same dispatch and texture planes.")
            for role, entry in trial["planes"].items():
                signature = tuple(entry[field] for field in ("binding", "serial", "subresource", "format"))
                roi = tuple(entry["roi"])
                x, y, w, h = roi
                if min(x, y, w - 1, h - 1, signature[2]) < 0 or signature[1] < 1:
                    raise ValueError(f"{case}: invalid {role} resource or crop.")
                if signatures.setdefault(role, (signature, roi)) != (signature, roi):
                    raise ValueError(f"{case}: {role} binding or crop changed.")
                path = (root / entry["file"]).resolve()
                if not path.is_relative_to(root):
                    raise ValueError(f"{case}: {role} capture file leaves the probe directory.")
                format = signature[3]
                if format in (26, 67):
                    raw = np.fromfile(path, dtype="<u4").reshape(h, w)
                    rgb = decode(raw, format)
                elif format == 10:
                    words = np.fromfile(path, dtype="<u2").reshape(h, w, 4)
                    raw = words[..., :3]
                    rgb = raw.view("<f2").astype(np.float32)
                else:
                    raise ValueError(f"{case}: unsupported {role} color format {format}.")
                if not np.isfinite(rgb).all():
                    raise ValueError(f"{case}: nonfinite {role} color.")
                data[case, role] = raw, rgb
        identities = [signature[:3] for signature, _ in signatures.values()]
        if len(set(identities)) != len(identities):
            raise ValueError("Each color role requires a distinct bound subresource.")

        report["invocation"] = invocation
        metrics = report["trials"] = {}
        for case in cases_order[1:]:
            changes = metrics[case] = {}
            for role in sorted(planes):
                before, base_rgb = data["baseline", role]
                after, trial_rgb = data[case, role]
                changed = np.any(base_rgb != trial_rgb, axis=-1)
                error = np.max(np.abs(trial_rgb - base_rgb), axis=-1)
                changes[role] = {"pixels": int(changed.size), "changed_rgb_pixels": int(changed.sum()),
                                 "changed_color_words": int(np.count_nonzero(before != after)),
                                 "p90_changed_max_rgb": float(np.percentile(error[changed], 90)) if changed.any() else 0.0}
                if case == "repeat" and np.any(before != after):
                    raise ValueError(f"The unmodified repeat changed {role}.")
                if role in ("prior", "current") and case != "repeat":
                    if case == role and not changed.any():
                        raise ValueError(f"The {case} trial did not change RGB in the bound {role} texture.")
                    if case != role and np.any(before != after):
                        raise ValueError(f"The {case} trial also changed the bound {role} texture.")
        report["stages"] = {}
        for role in ("resolve", "scaling_input"):
            if role not in planes:
                continue
            current = metrics["current"][role]["changed_rgb_pixels"]
            history = metrics["prior"][role]["changed_rgb_pixels"]
            if current == 0:
                raise ValueError(f"The current-color control had no effect at {role}.")
            report["stages"][role] = {"source": "current-and-history" if history else "current-only",
                                      "prior_changed_rgb_pixels": history, "current_changed_rgb_pixels": current}
        expected = {"current-only": "current-only", "history": "current-and-history"}.get(args.expect_source)
        report["result"] = "regression" if expected and any(
            stage["source"] != expected for stage in report["stages"].values()
        ) else "pass"
    except (OSError, KeyError, TypeError, ValueError) as error:
        report["reason"] = str(error)
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.with_suffix(".json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"Reflection source: {report['result']}")
    raise SystemExit({"pass": 0, "regression": 1, "inconclusive": 2}[report["result"]])
if not args.run or args.expect_source or args.require_scaling_input:
    parser.error("Use --run for stage inspection or --source-probe for color validation.")
if any(budget_args) and not all(budget_args) or args.expect_owner_grid and not all(budget_args):
    parser.error("The budget check needs --budget-reference, --budget-presents and --ray-ratio.")
if args.ray_ratio and (not np.isfinite(args.ray_ratio).all() or not 0 <= args.ray_ratio[0] <= args.ray_ratio[1]):
    parser.error("The ray ratio bounds must be finite, ordered and nonnegative.")
if args.expect_owner_grid and min(args.expect_owner_grid) <= 0:
    parser.error("The owner grid dimensions must be positive.")
if args.resolve_region:
    x, y, w, h = args.resolve_region
    if min(x, y) < 0 or min(w, h) <= 0 or x + w > 1920 or y + h > 1080:
        parser.error("The resolve region must be inside the 1920 by 1080 render grid.")
    if any(budget_args) or args.allow_rest_queue_join:
        parser.error("Use --resolve-region without ray budget options.")
elif any(region_options):
    parser.error("Use the normal Z and copy checks with --resolve-region.")
if args.expect_current_copy and args.expect_owner_copy:
    parser.error("Select either the whole region or the direct-owner copy check.")
if args.normal_z is not None and not -1 <= args.normal_z < 1:
    parser.error("The normal Z threshold must be at least -1 and below 1.")
log = (args.run / "stderr.txt").read_text(encoding="utf-8", errors="replace")
armed = re.findall(r"Reflection stage capture armed (requested_)?present=(\d+) offset=(\d+) base=\[1920, 1080\] roi=\[([^]]+)\]", log)
if not armed:
    parser.error("The run must contain an armed reflection stage capture.")
requests = {int(requested): bool(window) for window, requested, _, _ in armed}
if len(requests) != len(armed):
    parser.error("The run must arm each reflection request once.")
claims = {}
used = {requested for requested, window in requests.items() if not window}
for requested, present in re.findall(r"Reflection stage capture claimed requested_present=(\d+) present=(\d+)", log):
    requested, present = int(requested), int(present)
    if not requests.get(requested) or requested in claims or present in used or not 0 <= present - requested <= 2:
        parser.error("The run has conflicting reflection stage presents.")
    claims[requested] = present
    used.add(present)
recorded = re.findall(
    r'Reflection stage capture recorded present=(\d+) hash="?([0-9a-f]{16})"? stage="?([a-z-]+)"? serial=(\d+)'
    r" size=\[(\d+), (\d+)\] format=(\d+)(?: roi=\[([^]]+)\])?", log,
)
evaluations = re.findall(r"sequence frame id=(\d+) rr=(\w+) reset=(\w+) present=(\d+)\b", log)
evaluations_at = {}
for frame, rr, reset, physical in evaluations:
    evaluations_at.setdefault(int(physical), []).append((int(frame), rr, reset))
queues = re.findall(
    r"Opaque hardware reflection queue capture=reflection-(\d+)-opaque-ray-queue groups=(\d+) rays=(\d+) stride=(\d+)", log,
)
frames = args.run / "frames"
if args.resolve_region:
    report = {"run": str(args.run), "render_roi": args.resolve_region, "normal_z_above": args.normal_z,
              "expect_current_copy": args.expect_current_copy, "expect_owner_copy": args.expect_owner_copy, "samples": []}
    sequence = list(START.finditer(log))
    for window, requested, offset, roi in armed:
        requested = int(requested)
        actual = claims.get(requested) if window else requested
        sample = {"requested_present": requested, "present": actual, "offset": int(offset)}
        report["samples"].append(sample)
        try:
            if actual is None:
                raise ValueError("No stage capture claimed this request.")
            cx, cy, cw, ch = map(int, roi.split(","))
            u, v = x - cx, y - cy
            if min(u, v) < 0 or u + w > cw or v + h > ch:
                raise ValueError("The region leaves the stage capture.")
            rows = [row for row in recorded if int(row[0]) == actual]
            resolve = [row for row in rows if row[2] in ("resolve-input", "resolve-output")]
            if (len(resolve) != 2 or len({row[1] for row in resolve}) != 1
                    or {row[2] for row in resolve} != {"resolve-input", "resolve-output"}):
                raise ValueError("The present must contain one opaque resolve input and output from the same shader.")
            pair = {}
            for row in rows:
                _, shader, stage, serial, width, height, layout, recorded_roi = row
                if row not in resolve and not (stage == "trace"
                        or (shader, stage) in (("791a92afb55bdaf6", "owners"), ("34fb51b8a0312e82", "caustics-output"))):
                    continue
                if ((width, height) != ("1920", "1080") or not recorded_roi
                        or tuple(map(int, recorded_roi.split(","))) != (cx, cy, cw, ch)):
                    if row not in resolve:
                        continue
                    raise ValueError("The opaque resolve stages must share the captured render grid and crop.")
                layout = int(layout)
                path = frames / f"reflection-{actual:08}-{shader}-{stage}-{cw}x{ch}.{FORMATS[layout]}"
                if not path.is_file() or path.stat().st_size != cw * ch * 4:
                    if row not in resolve:
                        continue
                    raise ValueError(f"{path.name} is missing or has the wrong size.")
                words = np.memmap(path, dtype="<u4", mode="r", shape=(ch, cw))[v:v+h, u:u+w]
                pair.setdefault(stage, []).append((layout, words, int(serial), path.name))
            input_format, input_words, input_serial, input_file = pair["resolve-input"][0]
            output_format, output_words, output_serial, output_file = pair["resolve-output"][0]
            if input_format != 26 or output_format not in (42, 67) or input_serial == output_serial:
                raise ValueError("The resolve requires separate R11G11B10F and packed RGB9E5 resources.")
            source, output = decode(input_words, input_format), decode(output_words, output_format)
            valid = np.isfinite(source).all(axis=2) & np.isfinite(output).all(axis=2) & np.any(source > 0, axis=2)
            sample.update(shader=resolve[0][1], current_file=input_file, resolve_file=output_file,
                          current_format="R11G11B10_FLOAT", resolve_format="RGB9E5",
                          resolve_storage=FORMATS[output_format], region_pixels=w*h,
                          current_lit_finite_pixels=int(valid.sum()))
            if args.normal_z is not None:
                evals = evaluations_at.get(actual, [])
                if len(evals) != 1 or evals[0][1:] != ("true", "false") or len(sequence) != 1:
                    raise ValueError("The floor mask requires one reset-free RR evaluation at this present.")
                frame = evals[0][0]
                first, count = map(int, sequence[0].groups()[:2])
                nx, ny, nw, nh = map(int, sequence[0][3].split(","))
                a, b = x - nx, y - ny
                if not first <= frame < first + count or min(a, b) < 0 or a + w > nw or b + h > nh:
                    raise ValueError("The region or evaluation leaves the normal capture.")
                path = frames / f"sequence-{frame:08}-normal-roughness-{nw}x{nh}.rgba16f"
                if not path.is_file() or path.stat().st_size != nw * nh * 8:
                    raise ValueError(f"{path.name} is missing or has the wrong size.")
                normal = np.memmap(path, dtype="<f2", mode="r", shape=(nh, nw, 4))[b:b+h, a:a+w, :3]
                floor = np.isfinite(normal).all(axis=2) & (normal[..., 2] > args.normal_z)
                traces = [(words, filename) for layout, words, _, filename in pair.get("trace", []) if layout == 26]
                if not traces or any(not np.array_equal(words, traces[0][0]) for words, _ in traces[1:]):
                    raise ValueError("The floor mask requires one unambiguous full-grid R11G11B10F trace.")
                trace = decode(traces[0][0], 26)
                lit = np.isfinite(trace).all(axis=2) & np.any(trace > 0, axis=2)
                sample.update(evaluation=frame, normal_pixels=int(floor.sum()), floor_lit_trace_pixels=int((floor & lit).sum()),
                              trace_files=[filename for _, filename in traces])
                valid &= floor & lit
            if not valid.any():
                raise ValueError("The region has no supported pixels.")
            current, resolved = source[valid], output[valid]
            steps = np.ldexp(1.0, (output_words[valid] >> 27).astype(np.int32) - 24)
            input_exponents = (input_words[valid, None] >> [6, 17, 27]) & 31
            input_steps = np.ldexp(1.0, np.maximum(input_exponents, 1) - [21, 21, 20])
            delta_rgb = np.abs(current - resolved)
            delta = delta_rgb.max(axis=1)
            source_luma = current @ LUMA
            resolved_luma = resolved @ LUMA
            relative = (resolved_luma - source_luma) / np.maximum(source_luma, 0.001)
            black = np.all(resolved == 0, axis=1)
            full = delta > steps
            sample.update(status="measured", supported_pixels=int(valid.sum()),
                          black_resolve_pixels=int(black.sum()),
                          black_resolve_pixels_beyond_one_packed_step=int((black & full).sum()),
                          lit_resolve_pixels=int((~black).sum()),
                          lit_resolve_pixels_beyond_one_packed_step=int((~black & full).sum()),
                          pixels_beyond_half_packed_step=int((delta > steps / 2).sum()),
                          pixels_beyond_one_packed_step=int(full.sum()),
                          fraction_beyond_one_packed_step=float(full.mean()),
                          pixels_beyond_one_packed_step_plus_half_input_step=int(
                              np.any(delta_rgb > steps[:, None] + input_steps / 2, axis=1).sum()),
                          median_r11g11b10_step_rgb=np.median(input_steps, axis=0).tolist(),
                          median_rgb9e5_step=float(np.median(steps)),
                          median_current_luma=float(np.median(source_luma)),
                          median_resolve_luma=float(np.median(resolved_luma)),
                          median_signed_relative_luma_change=float(np.median(relative)),
                          median_absolute_relative_luma_change=float(np.median(np.abs(relative))),
                          p90_absolute_relative_luma_change=float(np.percentile(np.abs(relative), 90)))
            owner_rows = [row for row in rows if row[1:3] == ("791a92afb55bdaf6", "owners")]
            owners = pair.get("owners", [])
            owner_groups = {}
            if len(owner_rows) == len(owners) == 1 and owners[0][0] == 42:
                owner_words = owners[0][1][valid]
                direct = (owner_words & 0xa0000000) == 0x80000000
                owner_groups = {"direct": direct, "without_direct": ~direct, "zero_word": owner_words == 0}
                sample["owners"] = {"status": "verified", "file": owners[0][3], "groups": {
                    name: {"pixels": int(mask.sum()), "pixels_beyond_one_packed_step": int((mask & full).sum()),
                           "black_resolve_pixels": int((mask & black).sum())}
                    for name, mask in owner_groups.items()
                }}
            else:
                sample["owners"] = {"status": "missing or ambiguous standard owner stage"}
            seed_rows = [row for row in rows if row[1:3] == ("34fb51b8a0312e82", "caustics-output")]
            seeds = pair.get("caustics-output", [])
            sample["earlier_destination"] = {"status": "missing, ambiguous, later or different destination"}
            if (len(seed_rows) == len(seeds) == 1 and seeds[0][0] in (42, 67) and seeds[0][2] == output_serial
                    and rows.index(seed_rows[0]) < min(rows.index(row) for row in resolve)):
                equal = seeds[0][1][valid] == output_words[valid]
                sample["earlier_destination"] = {
                    "status": "same serial recorded before resolve", "serial": output_serial, "file": seeds[0][3],
                    "equal_packed_pixels": int(equal.sum()),
                    "equal_packed_pixels_by_owner": {name: int((mask & equal).sum()) for name, mask in owner_groups.items()},
                }
        except (OSError, KeyError, ValueError) as error:
            sample.update(status="inconclusive", reason=str(error))
    direct_groups = [sample.get("owners", {}).get("groups", {}).get("direct", {}) for sample in report["samples"]]
    if ((args.expect_current_copy and any(sample.get("pixels_beyond_one_packed_step", 0) for sample in report["samples"]))
            or (args.expect_owner_copy and any(group.get("pixels_beyond_one_packed_step", 0) for group in direct_groups))):
        report["result"] = "regression"
    elif (any(sample["status"] != "measured" for sample in report["samples"])
          or (args.expect_owner_copy and any(group.get("pixels", 0) == 0 for group in direct_groups))):
        report["result"] = "inconclusive"
    else:
        report["result"] = "measured"
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.with_suffix(".json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
    print(f"Resolve region: {report['result']}")
    raise SystemExit({"measured": 0, "regression": 1, "inconclusive": 2}[report["result"]])
run = load_run(args.run, allow_gaps=True)
report = {"run": str(args.run), "mode": run[1], "distance_units": "output pixels", "samples": [],
          "reset_evaluations": [int(frame) for frame, _, reset, _ in evaluations if reset == "true"],
          "ineligible_evaluations": [int(frame) for frame, _, _, _ in evaluations if int(frame) not in run[3]]}
panels = []
last_motion = max((frame for frame, camera in run[3].items() if camera[4] >= 0.04), default=max(run[3]))
for window, requested, offset, roi in armed:
    cx, cy, cw, ch = map(int, roi.split(","))
    if any(n % 2 for n in (cx, cy, cw, ch)):
        parser.error("The sequence crop must have even coordinates and dimensions.")
    requested = int(requested)
    actual = claims.get(requested) if window else requested
    if actual is None:
        report["samples"].append({"requested_present": requested, "present": None, "offset": int(offset),
                                  "capture": "unclaimed", "join": "missing", "evaluation_frames": [],
                                  "eligible_evaluation_frames": [], "stages": [], "edges": []})
        continue
    present = str(actual)
    present_frames = [int(frame) for frame, _, _, physical in evaluations if physical == present]
    candidates = [frame for frame in present_frames if frame in run[3]]
    sample = {"requested_present": requested, "present": actual, "offset": int(offset), "evaluation_frames": present_frames,
              "capture": "exact" if actual == requested else "fallback",
              "eligible_evaluation_frames": candidates,
              "join": "ambiguous" if len(present_frames) > 1 else "unique" if candidates else "ineligible" if present_frames else "missing",
              "stages": [], "edges": []}
    report["samples"].append(sample)
    queue_records = [tuple(map(int, row[1:])) for row in queues if int(row[0]) == int(present)]
    if len(queue_records) > 1:
        sample["opaque_ray_queue"] = {"status": "ambiguous queue log", "records": queue_records}
    if len(queue_records) == 1:
        groups, rays, stride = queue_records[0]
        paths = list(frames.glob(f"reflection-{int(present):08}-opaque-ray-queue-*x1.r32u"))
        queue = {"groups": groups, "rays": rays, "header_stride": stride, "status": "raw file unavailable"}
        sample["opaque_ray_queue"] = queue
        if len(paths) == 1:
            words = np.fromfile(paths[0], dtype="<u4")
            lines = stride // 4
            queue["file"] = paths[0].name
            if words.size >= 3 and lines > 0 and stride % 4 == 0 and groups * lines <= words.size - 3:
                counts = words[3:3 + groups * lines:lines] >> 27
                ray_total = int(np.where(counts == 0, 32, counts).sum())
                emitted_groups = int(words[0]) if words[1] and words[2] else 0
                queue["status"] = "verified" if groups == emitted_groups and rays == ray_total else "raw count differs"
            else:
                queue["status"] = "invalid raw queue"
    if sample["join"] == "unique":
        hdr = frames / f"sequence-{candidates[0]:08}-input-{cw}x{ch}.rgba16f"
        if hdr.is_file() and hdr.stat().st_size == cw * ch * 8:
            sample["hdr_grid"] = [1920, 1080]
    if sample["join"] in ("ambiguous", "missing"):
        physical = int(present)
        pose_presents = [physical] if present_frames else [physical - 1, physical + 1]
        anchors = [evaluations_at.get(tag, []) for tag in pose_presents]
        pose_frames = [frame for rows in anchors for frame, _, _ in rows]
        if all(anchors) and all(
            rr == "true" and reset == "false" and frame in run[3] and frame > last_motion and 0 <= run[3][frame][4] <= 0.01
            for rows in anchors for frame, rr, reset in rows
        ):
            _, xyz, forward, yaw, _ = run[3][pose_frames[0]]
            vectors = np.array([run[3][frame][2] for frame in pose_frames])
            vectors /= np.linalg.norm(vectors, axis=1, keepdims=True)
            positions = np.array([run[3][frame][1] for frame in pose_frames])
            pose_degrees = float(np.degrees(np.arccos(np.clip(vectors @ vectors.T, -1, 1))).max())
            position_distance = float(np.linalg.norm(positions[:, None] - positions, axis=2).max())
            hdr_paths = [frames / f"sequence-{frame:08}-input-{cw}x{ch}.rgba16f" for frame in pose_frames]
            if pose_degrees <= 0.005 and position_distance <= 0.001 and all(
                path.is_file() and path.stat().st_size == cw * ch * 8 for path in hdr_paths
            ):
                sample["queue_rest_pose"] = {"association": "same-present" if present_frames else "adjacent-presents",
                                             "physical_presents": pose_presents, "frame_candidates": pose_frames,
                                             "yaw": yaw, "position": xyz, "forward": forward, "hdr_grid": [1920, 1080],
                                             "pose_span_degrees": pose_degrees, "position_span": position_distance}
    for physical, shader, stage, serial, w, h, layout, _ in recorded:
        if physical != present:
            continue
        spacing = 3840 // int(w)
        layout = int(layout)
        name = f"reflection-{int(present):08}-{shader}-{stage}-{2*cw//spacing}x{2*ch//spacing}.{FORMATS[layout]}"
        path = frames / name
        digest = hashlib.sha256(path.read_bytes()).hexdigest() if path.is_file() else None
        sample["stages"].append({"shader": shader, "stage": stage, "serial": int(serial), "dimensions": [int(w), int(h)],
                                 "format": layout, "step_px": spacing, "file": name, "sha256": digest})
    keys = {(item["shader"], item["stage"]): item["sha256"] for item in sample["stages"] if item["sha256"]}
    for label, a, b in (
        ("trace copies", ("b0b1393933688a5a", "trace"), ("791a92afb55bdaf6", "trace")),
        ("hit copies", ("b0b1393933688a5a", "hit"), ("791a92afb55bdaf6", "hit")),
        ("opaque resolve input", ("791a92afb55bdaf6", "upsample"), ("4031c6c05fa7ec48", "resolve-input")),
        ("stock resolve input", ("63381c3250b287fa", "upsample"), ("71883e40620a567a", "resolve-input")),
    ):
        if a in keys and b in keys:
            sample.setdefault("identical_raw_bytes", {})[label] = keys[a] == keys[b]
    for shader in ("b0b1393933688a5a", "791a92afb55bdaf6", "63381c3250b287fa"):
        tiles = {resource["stage"]: resource for resource in sample["stages"]
                 if resource["shader"] == shader and resource["sha256"]}
        if not {"hit", "owners", "linear-depth", "trace"} <= tiles.keys():
            continue
        step = tiles["hit"]["step_px"]
        if any(tiles[kind]["step_px"] != step for kind in ("owners", "linear-depth", "trace")):
            continue
        height, width = 2*ch//step, 2*cw//step
        shape = (height, width)
        hit = np.memmap(frames / tiles["hit"]["file"], dtype="<f2", mode="r", shape=(*shape, 2))[..., 0]
        owners = np.memmap(frames / tiles["owners"]["file"], dtype="<u4", mode="r", shape=shape)
        depth = np.memmap(frames / tiles["linear-depth"]["file"], dtype="<f4", mode="r", shape=shape)
        trace = np.memmap(frames / tiles["trace"]["file"], dtype="<u4", mode="r", shape=shape)
        finite = np.isfinite(hit) & (hit > 0) & (hit < 65504)
        valid_depth = np.isfinite(depth) & (depth > 0)
        skipped = ((owners & 0xa0000000) == 0xa0000000) & (owners != 0xffffffff)
        donors = ((owners & 0xa0000000) == 0x80000000) & finite & valid_depth
        padded_hit = np.pad(hit, 1)
        padded_depth = np.pad(depth, 1)
        padded_trace = np.pad(trace, 1)
        padded_donors = np.pad(donors, 1)
        distance_matches = np.zeros(shape, dtype=bool)
        trace_matches = np.zeros(shape, dtype=bool)
        for dy in range(3):
            for dx in range(3):
                if dx == dy == 1:
                    continue
                neighbor = np.s_[dy:dy + height, dx:dx + width]
                donor_depth = padded_depth[neighbor]
                close_depth = np.abs(depth - donor_depth) <= 0.01 * np.minimum(depth, donor_depth)
                same_distance = padded_donors[neighbor] & close_depth & (padded_hit[neighbor] == hit)
                distance_matches |= same_distance
                trace_matches |= same_distance & (trace != 0) & (padded_trace[neighbor] == trace)
        sample.setdefault("hit_donors", {})[shader] = {
            "skipped": int(skipped.sum()),
            "skipped_finite": int((skipped & finite).sum()),
            "skipped_zero": int((skipped & (hit == 0)).sum()),
            "skipped_negative": int((skipped & (hit < 0)).sum()),
            "direct_finite": int(donors.sum()),
            "matching_distance_and_depth": int((skipped & finite & valid_depth & distance_matches).sum()),
            "matching_distance_depth_and_color": int((skipped & finite & valid_depth & trace_matches).sum()),
        }
    if not candidates or len({tuple(run[3][frame][1] + run[3][frame][2]) for frame in candidates}) != 1:
        continue
    for frame in candidates:
        _, xyz, forward, yaw, motion = run[3][frame]
        phase = "turn" if motion >= 0.04 else "settled" if frame > last_motion else "still"
        analysis = {"frame_candidate": frame, "yaw": yaw, "yaw_step": motion, "phase": phase, "position": xyz,
                    "forward": forward, "widths": {}}
        sample["edges"].append(analysis)
        if not WINDOW_YAW[0] <= yaw <= WINDOW_YAW[1]:
            analysis["status"] = "outside the pole heading range"
            continue
        pole = features(run, frame, *window_feature_centers(yaw))
        if pole is None:
            analysis["status"] = "pole or mullion unavailable"
            continue
        center, width = pole["pole_input_center"], pole["pole_input_width"]
        analysis["input_pole"] = {"center": center, "width": width}
        x, y = int(center - 36) // 4 * 4, 504
        bounds = (x, y, 72, 228)
        colors = {"DLSS input": (pixels(run, frame, bounds, "input"), 2), "DLSS output": (pixels(run, frame, bounds), 1)}
        input_luma = colors["DLSS input"][0] @ LUMA
        core = np.abs(np.arange(input_luma.shape[1]) * 2 + x + 0.5 - center) <= 0.3 * width
        stripe = input_luma[:, core]
        bright = np.percentile(np.lib.stride_tricks.sliding_window_view(np.pad(stripe, ((8, 8), (0, 0)), mode="reflect"), 17, axis=0), 75, axis=2)
        dark = (stripe < bright * 0.8).mean(axis=1) >= 0.6
        lit = ~dark.reshape(19, 6).any(axis=1)
        analysis["lit_strips"] = int(lit.sum())
        packed_steps = None
        for resource in sample["stages"]:
            if resource["sha256"] is None:
                continue
            kind = resource["stage"]
            if kind in {"hit", "linear-depth"}:
                continue
            label = f"{DRAW_NAMES.get(resource['shader'], resource['shader'])} {kind}"
            step = resource["step_px"]
            words = np.memmap(frames / resource["file"], dtype="<u4", mode="r", shape=(2*ch//step, 2*cw//step))
            u, v = (x - 2*cx) // step, (y - 2*cy) // step
            crop = words[v:v + 228//step, u:u + 72//step]
            if kind == "owners":
                core = np.abs(np.arange(crop.shape[1]) * step + x + (step - 1) / 2 - center) <= width / 2
                cells = crop[np.repeat(lit, 12//step)][:, core]
                valid = (cells & 0x20000000) == 0
                offsets = ((cells >> 24) & 3)[valid].astype(np.int64)
                analysis.setdefault("owners", {})[label] = {"cells": int(cells.size), "unflagged": int(valid.sum()),
                                                            "offset_counts": np.bincount(offsets, minlength=4).tolist(),
                                                            "distinct_words": int(np.unique(cells).size)}
            else:
                colors[label] = (decode(crop, resource["format"]), step)
                if label == "opaque resolve-output" and resource["format"] in (42, 67):
                    packed_steps = np.ldexp(1.0, (crop >> 27).astype(np.int32) - 24)
        if sample["join"] == "unique" and packed_steps is not None and "opaque resolve-input" in colors:
            source, source_step = colors["opaque resolve-input"]
            output, output_step = colors["opaque resolve-output"]
            if source_step == output_step and source.shape == output.shape:
                valid = np.isfinite(source).all(axis=2) & np.isfinite(output).all(axis=2)
                valid &= np.any(source > 0, axis=2) & np.any(output > 0, axis=2)
                if valid.any():
                    delta = (np.abs(source - output) > packed_steps[..., None]).any(axis=2)[valid]
                    source_luma = source[valid] @ LUMA
                    relative = np.abs(output[valid] @ LUMA - source_luma) / np.maximum(source_luma, 0.001)
                    analysis["opaque_resolve_change"] = {"output_roi": bounds, "step_px": output_step,
                        "total_pixels": valid.size, "supported_pixels": int(valid.sum()),
                        "pixels_beyond_one_packed_step": int(delta.sum()), "fraction_beyond_one_packed_step": float(delta.mean()),
                        "median_relative_luma_change": float(np.median(relative)),
                        "p90_relative_luma_change": float(np.percentile(relative, 90))}
        for label, (rgb, step) in colors.items():
            valid = np.isfinite(rgb).all(axis=2) & np.any(rgb > 0, axis=2)
            linear = np.where(valid[..., None], rgb, 0)
            core = np.abs(np.arange(rgb.shape[1]) * step + x + (step - 1) / 2 - center) <= width / 2 + 5
            support = valid[:, core].reshape(19, 12//step, -1).mean(axis=(1, 2)) >= 0.75
            profiles = np.median((linear @ LUMA).reshape(19, 12//step, -1), axis=1)
            sides = {}
            for side in ("left", "right"):
                values = {row: value for row, profile in enumerate(profiles) if lit[row] and support[row]
                          if (value := transition(profile, (center - x - (step - 1) / 2)/step, width, step, side == "right")) is not None}
                sides[side] = {"median_px": float(np.median(list(values.values()))) if len(values) >= 3 else None, "strips": values}
            analysis["widths"][label] = {"step_px": step, **sides}
        for a, b in (("opaque resolve-input", "opaque resolve-output"), ("stock resolve-input", "stock resolve-output"),
                     ("DLSS input", "DLSS output")):
            if a in analysis["widths"] and b in analysis["widths"]:
                deltas = {}
                for side in ("left", "right"):
                    before, after = (analysis["widths"][name][side]["strips"] for name in (a, b))
                    common = before.keys() & after.keys()
                    values = [after[row] - before[row] for row in common]
                    deltas[side] = {"strips": len(common), "median_px": float(np.median(values)) if len(common) >= 3 else None}
                analysis.setdefault("same_strip_width_change", {})[f"{a} to {b}"] = deltas
        panels.append((f"{phase.capitalize()} | present {present} | evaluation {frame}" + (" candidate" if sample["join"] != "unique" else ""), colors))

exit_code = 0
if args.budget_reference:
    budget = {"allowed_ratio": args.ray_ratio}
    report["ray_budget"] = budget
    try:
        reference = budget_sample(json.loads(args.budget_reference.read_text(encoding="utf-8-sig")),
                                  args.budget_presents[0], args.allow_rest_queue_join)
        candidate = budget_sample(report, args.budget_presents[1], args.allow_rest_queue_join)
        a = np.asarray(reference["forward"])
        b = np.asarray(candidate["forward"])
        angle = float(np.degrees(np.arccos(np.clip(a @ b / (np.linalg.norm(a) * np.linalg.norm(b)), -1, 1))))
        distance = float(np.linalg.norm(np.asarray(reference["position"]) - candidate["position"]))
        budget.update(reference=reference, candidate=candidate, pose_degrees=angle, position_distance=distance)
        if not (angle <= 0.10 and distance <= 0.03):
            raise ValueError("The settled camera poses do not match.")
        if reference["grids"]["hdr"] != candidate["grids"]["hdr"]:
            raise ValueError("The HDR input grids differ.")
        ratio = candidate["queue"]["rays"] / reference["queue"]["rays"]
        grid_matches = args.expect_owner_grid is None or candidate["grids"]["owners"] == args.expect_owner_grid
        passed = args.ray_ratio[0] <= ratio <= args.ray_ratio[1] and grid_matches
        budget.update(result="pass" if passed else "fail", ratio=ratio, expected_owner_grid=args.expect_owner_grid,
                      owner_grid_matches=grid_matches)
        exit_code = 0 if passed else 1
    except (OSError, KeyError, TypeError, ValueError) as error:
        budget.update(result="inconclusive", reason=str(error))
        exit_code = 2
    print(f"Ray budget: {budget['result']}")

args.output.parent.mkdir(parents=True, exist_ok=True)
args.output.with_suffix(".json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
if panels:
    groups = (("Trace", "standard trace", "stock trace", "count trace"), ("Resolve input", "opaque resolve-input", "stock resolve-input"),
              ("Resolve output", "opaque resolve-output", "stock resolve-output"), ("DLSS input", "DLSS input"), ("DLSS output", "DLSS output"))
    sheet = Image.new("RGB", (650, 26 + len(panels) * 270), (22, 22, 22))
    draw = ImageDraw.Draw(sheet)
    for column, (title, *keys) in enumerate(groups):
        draw.text((column * 130 + 5, 6), title, fill="white")
        for row, (title, images) in enumerate(panels):
            yy = 26 + 270 * row
            if column == 0:
                draw.text((5, yy + 2), title, fill="white")
            rgb = next((images[key][0] for key in keys if key in images), None)
            if rgb is not None:
                values = np.maximum(0, np.where(np.isfinite(rgb), rgb, 0))
                image = Image.fromarray(np.uint8(np.round(255 * (values / (1 + values)) ** (1 / 2.2))))
                sheet.paste(image.resize((76, 240), Image.Resampling.NEAREST), (column * 130 + 5, yy + 22))
    sheet.save(args.output.with_suffix(".png"))
raise SystemExit(exit_code)

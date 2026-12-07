import argparse
from collections import Counter
import json
from pathlib import Path
import re
import numpy as np


parser = argparse.ArgumentParser()
parser.add_argument("run", type=Path)
parser.add_argument("--output", type=Path, required=True)
parser.add_argument("--gpu-stamps", action="store_true", help="Check the GPU producer and evaluation stamps")
parser.add_argument("--require-submitted-tlas", action="store_true", help="Require native motion from submitted TLAS sidecars")
args = parser.parse_args()
if args.require_submitted_tlas and not args.gpu_stamps:
    parser.error("--require-submitted-tlas requires --gpu-stamps")
args.output.mkdir(parents=True, exist_ok=True)
folder = args.run / "frames"


def read_array(path, data_type, shape):
    dtype = np.dtype(data_type)
    if path.stat().st_size != int(np.prod(shape)) * dtype.itemsize:
        raise ValueError(f"{path.name} has an incorrect byte count")
    return np.fromfile(path, dtype=dtype).reshape(shape)


def parse_fields(line):
    return dict(re.findall(r"(\w+)=(0x[0-9a-f]+|\d+|true|false)(?:\s|$)", line))


if args.gpu_stamps:
    magic = 0x52524854
    audits = []
    snapshots = {}
    sources = {}
    for path in folder.glob("sequence-*-specular-motion-source-*.r32u"):
        match = re.fullmatch(r"sequence-(\d+)-specular-motion-source-(\d+)x(\d+)", path.stem)
        if match is None or int(match[1]) in sources:
            raise ValueError(f"Invalid or duplicate motion source map {path.name}")
        evaluation, width, height = (int(value) for value in match.groups())
        if not (0 < width <= 1920 and 0 < height <= 1080):
            raise ValueError(f"Invalid motion source map dimensions in {path.name}")
        source = read_array(path, "<u4", (height, width))
        sources[evaluation] = (int(np.count_nonzero(source == 14)), source.size)
    for path in folder.glob("native-motion-*.r32u"):
        match = re.fullmatch(r"native-motion-(\d+)-(current|previous)-51x1", path.stem)
        if match is None:
            raise ValueError(f"{path.name} has an incorrect snapshot layout")
        evaluation, name = int(match[1]), match[2]
        if name in snapshots.setdefault(evaluation, {}):
            raise ValueError(f"Duplicate {name} snapshot for evaluation {evaluation}")
        snapshots[evaluation][name] = path
    for evaluation, files in sorted(snapshots.items()):
        audit = {"evaluation": evaluation, "pair_errors": []}
        audits.append(audit)
        if len(files) != 2:
            audit["pair_errors"].append("missing readback")
            continue
        for name, file in files.items():
            words = read_array(file, "<u4", (51,))
            producer, rr, dispatch, tlas0, tlas1, blas = np.split(words, [18, 36, 39, 43, 47])
            errors = []
            submitted_tlas = producer[16] == 2
            if args.require_submitted_tlas and not submitted_tlas:
                errors.append("missing submitted TLAS sidecar")
            if producer[0] != magic or rr[0] != magic:
                errors.append("missing marker")
            if producer[1] != rr[1]:
                errors.append("GPU present mismatch")
            if not np.array_equal(producer[2:4], rr[4:6]):
                errors.append("depth mismatch")
            if not np.array_equal(producer[6:8], rr[8:10]) or not np.array_equal(rr[8:10], [1920, 1080]):
                errors.append("viewport mismatch")
            producer_jitter, rr_jitter = producer[4:6].view("<f4"), rr[6:8].view("<f4")
            producer_position, rr_position = producer[10:13].view("<f4"), rr[10:13].view("<f4")
            producer_forward, rr_forward = producer[13:16].view("<f4"), rr[13:16].view("<f4")
            if not np.isfinite(np.r_[producer_jitter, rr_jitter, producer_position, rr_position, producer_forward, rr_forward]).all():
                errors.append("invalid camera")
            elif (np.max(np.abs(producer_jitter - rr_jitter)) > .015
                  or np.linalg.norm(producer_position - rr_position) > .001
                  or np.linalg.norm(producer_forward - rr_forward) > .000175
                  or abs(producer_forward @ producer_forward - 1) >= .002
                  or abs(rr_forward @ rr_forward - 1) >= .002):
                errors.append("camera mismatch")
            if not (0 < dispatch[0] <= producer[8] <= 72000 and dispatch[1] == dispatch[2] == 1 and 0 < producer[9] <= 2300000):
                errors.append("invalid ray queue")
            used_tlas = (tlas1,) if submitted_tlas else (tlas0, tlas1)
            if tlas1[0] > 8192 or not all(0 < tlas[0] <= 32768 and tlas[3] == 1 and (tlas[1] or tlas[2]) for tlas in used_tlas):
                errors.append("invalid TLAS")
            if not (blas[0] == 1 and 0 < blas[1] <= 32768):
                errors.append("invalid BLAS table")
            audit[name] = dict(evaluation=int(rr[2]) | int(rr[3]) << 32, gpu_present=int(rr[1]), producer_present=int(producer[1]),
                               depth_serial=int(rr[4]) | int(rr[5]) << 32, dispatch=dispatch.tolist(),
                               submitted_tlas=bool(submitted_tlas), tlas_counts=[int(tlas0[0]), int(tlas1[0])],
                               tlas_generations=[int(tlas[1]) | int(tlas[2]) << 32 for tlas in (tlas0, tlas1)],
                               blas_count=int(blas[1]), reset=bool(rr[16]), errors=errors)
        current, prior = audit["current"], audit["previous"]
        if current["evaluation"] != evaluation or prior["evaluation"] != evaluation - 1:
            audit["pair_errors"].append("nonconsecutive evaluations")
        clock_step = (current["gpu_present"] - prior["gpu_present"]) & 0xFFFFFFFF
        if not 1 <= clock_step <= 2:
            audit["pair_errors"].append("GPU present gap")
        if current["reset"] or prior["reset"]:
            audit["pair_errors"].append("RR history reset")
        if current["depth_serial"] != prior["depth_serial"]:
            audit["pair_errors"].append("history depth mismatch")
    if not audits:
        raise SystemExit("No GPU snapshot readbacks")
    log_path = args.run / "stderr.txt"
    expected = set()
    if log_path.is_file():
        log = log_path.read_text(encoding="utf-8-sig", errors="replace")
        expected = {int(value) for value in re.findall(r"Ray Reconstruction sequence frame id=(\d+) rr=true", log)}
    usable = {entry["evaluation"] for entry in audits
              if not entry["pair_errors"] and not entry["current"]["errors"] and not entry["previous"]["errors"]}
    summary = dict(pairs=len(audits), usable_pairs=len(usable),
        submitted_usable_pairs=sum(entry["evaluation"] in usable and entry["current"]["submitted_tlas"]
                                   and entry["previous"]["submitted_tlas"] for entry in audits),
        usable_pairs_with_native_motion=sum(frame in usable and count > 0 for frame, (count, _) in sources.items()),
        native_pixels=sum(count for frame, (count, _) in sources.items() if frame in usable),
        measured_pixels=sum(pixels for frame, (_, pixels) in sources.items() if frame in usable),
        native_motion_without_usable_pair=sorted(frame for frame, (count, _) in sources.items() if count and frame not in usable),
        missing_evaluations=sorted(expected - snapshots.keys()),
        pair_errors=dict(Counter(error for entry in audits for error in entry["pair_errors"])),
        current_errors=dict(Counter(error for entry in audits for error in entry.get("current", {}).get("errors", []))),
        previous_errors=dict(Counter(error for entry in audits for error in entry.get("previous", {}).get("errors", []))))
    (args.output / "gpu-stamps.json").write_text(json.dumps(dict(summary=summary, pairs=audits), indent=2) + "\n", encoding="utf-8")
    print(json.dumps(summary, indent=2))
    if not summary["usable_pairs"]:
        raise SystemExit("No usable GPU history pairs")
    if args.require_submitted_tlas and (not summary["native_pixels"] or summary["native_motion_without_usable_pair"]):
        raise SystemExit("Native motion requires usable submitted history pairs")
    raise SystemExit(0)

log = (args.run / "stderr.txt").read_text(encoding="utf-8-sig", errors="replace")
capture_pattern = (
    r"Opaque reflected hits captured present=(\d+) grid=(\[[^]]+\]) roi=(\[[^]]+\])"
    r" jitter=(\[[^]]+\]) forward=(\[[^]]+\]) position=(\[[^]]+\])(?: list=(\d+))?"
)
evaluation_pattern = (
    r"Ray Reconstruction sequence frame id=(\d+) rr=true reset=false present=(\d+) "
    r"jitter=(\[[^]]+\]).*?position=Some\((\[[^]]+\])\) forward=Some\((\[[^]]+\])\)"
)
sequence_pattern = (
    r"Ray Reconstruction sequence capture started frame=(\d+) count=(\d+) "
    r"base=(\[[^]]+\]) roi=(\[[^]]+\])"
)
evaluations = {}
sequences = [(int(frame), int(frame) + int(count), json.loads(base), json.loads(roi))
             for frame, count, base, roi in re.findall(sequence_pattern, log)]
for eid, present, jitter, position, forward in re.findall(evaluation_pattern, log):
    evaluations.setdefault(int(present), []).append((int(eid), *(json.loads(v) for v in (jitter, position, forward))))

seen = set()
matched_evaluations = set()
reports = []
for present_text, grid, roi, jitter, forward, position, dispatch_id in re.findall(capture_pattern, log):
    present = int(present_text)
    if present in seen:
        raise ValueError(f"Duplicate opaque capture at present {present}")
    seen.add(present)
    grid, roi, jitter, forward, position = map(json.loads, (grid, roi, jitter, forward, position))
    left, top, width, height = roi
    if not (0 <= left < left + width <= grid[0] <= 65536
            and 0 <= top < top + height <= grid[1] <= 65536
            and width * height <= 16_777_216):
        raise ValueError(f"Invalid grid or crop for present {present}")
    if any(len(values) != count or not np.isfinite(values).all()
           for values, count in ((jitter, 2), (forward, 3), (position, 3))) or np.linalg.norm(forward) == 0:
        raise ValueError(f"Invalid camera for present {present}")
    matches = []
    for rr_present in range(present - 1, present + 2):
        for frame, expected_jitter, expected_position, expected_forward in evaluations.get(rr_present, []):
            facing = np.asarray(expected_forward)
            direction = np.asarray(forward)
            length = np.linalg.norm(facing) * np.linalg.norm(direction)
            if not np.isfinite(length) or length == 0:
                continue
            angle = np.degrees(np.arccos(np.clip(np.dot(facing, direction) / length, -1, 1)))
            if np.max(np.abs(np.asarray(expected_jitter) - jitter)) < .015 and np.linalg.norm(np.asarray(expected_position) - position) < .001 and angle < .01:
                matches.append((frame, rr_present))

    prefix = f"reflection-{present:08}-opaque-hit-"
    paths = tuple(folder / f"{prefix}{kind}-{w}x{h}.r32u" for kind, w, h in (
        ("words", 3 * width, height), ("companion", width, height),
        ("owners", width, height), ("args", 3, 1)))
    result = dict(present=present, evaluations=[frame for frame, _ in matches],
                  evaluation_presents=[rr_present for _, rr_present in matches], grid=grid, roi=roi, jitter=jitter,
                  forward=forward, position=position, dispatch_id=int(dispatch_id) if dispatch_id else None)
    if not all(path.exists() for path in paths):
        result["status"] = "missing readback"
        reports.append(result)
        continue
    words = read_array(paths[0], "<u4", (height, width, 3))
    companion = read_array(paths[1], "<u4", (height, width))
    owner = read_array(paths[2], "<u4", (height, width))
    groups = read_array(paths[3], "<u4", (3,))
    a, b, c = np.moveaxis(words, -1, 0)
    ray_t = (a & 0x7fff).astype("<u2").view("<f2")
    bary = np.stack((c & 0x7ff, (a >> 16) & 0x7ff), axis=-1).astype(np.uint16)
    iid = ((b >> 17) & 0x7fff).astype(np.uint16)
    geom = (b & 0x3ff).astype(np.uint16)
    prim = (c >> 11) & 0x1ffff
    tlas_slot = np.where(c & (1 << 29), 230, 231).astype(np.uint8)
    direct = ((owner & 0xa0000000) == 0x80000000)
    triangle = ((c >> 31) != 0) & (iid != 0x7fff) & (geom != 0x3ff) & (prim != 0x1ffff)
    positive = np.isfinite(ray_t) & (ray_t > 0) & (ray_t < 65504)
    queued = np.zeros((height, width), dtype=bool)
    active_x, active_y, active_z = map(int, groups)
    [headers, coordinates] = [list(folder.glob(f"{prefix}{kind}-*x1.r32u")) for kind in ("groups", "pixels")]
    queue_status = "empty dispatch"
    if active_x > 0 and active_y == active_z == 1:
        queue_status = "missing queue"
        if len(headers) == len(coordinates) == 1:
            [headers, coordinates] = [
                read_array(path, "<u4", (int(path.stem.removesuffix("x1").rsplit("-", 1)[1]),))
                if 0 < path.stat().st_size <= 16 << 20 else np.zeros(0, dtype=np.uint32)
                for path in (headers[0], coordinates[0])
            ]
            queue_status = "invalid queue extent"
            if active_x <= headers.size:
                headers = headers[:active_x]
                count = headers >> 27
                count[count == 0] = 32
                starts = headers & 0x7ffffff
                total = int(count.sum(dtype=np.uint64))
                if total <= min(coordinates.size, grid[0] * grid[1]) and np.all(starts + count <= coordinates.size):
                    begin = np.cumsum(count, dtype=np.int64) - count
                    lanes = np.repeat(starts.astype(np.int64) - begin, count) + np.arange(total)
                    pixels = coordinates[lanes]
                    px = pixels & 0xffff
                    py = pixels >> 16
                    queue_status = "invalid queue coordinates"
                    if np.all((px < grid[0]) & (py < grid[1])) and np.unique(pixels).size == total:
                        inside = (px >= left) & (px < left + width) & (py >= top) & (py < top + height)
                        queued[py[inside] - top, px[inside] - left] = True
                        queue_status = "verified"
                        result["queued_rays"] = int(lanes.size)
    elif active_x > 0 and active_y > 0 and active_z > 0:
        queue_status = "unsupported dispatch"
    valid = queued & direct & triangle & positive & (bary.sum(axis=2) <= 2048)
    result.update(dispatch=[int(v) for v in groups], direct=int(direct.sum()), queue_status=queue_status,
                  queued_in_crop=int(queued.sum()), queued_direct=int((queued & direct).sum()),
                  triangle=int((queued & direct & triangle).sum()), valid=int(valid.sum()),
                  unique_keys=int(np.unique(np.stack((tlas_slot[valid], iid[valid], geom[valid], prim[valid]), axis=-1),axis=0).shape[0]),
                  status="unique evaluation" if len(matches) == 1 else "no unique evaluation")
    reports.append(result)
    if len(matches) == 1 and queue_status == "verified":
        frame, _ = matches[0]
        if frame in matched_evaluations:
            raise ValueError(f"Duplicate opaque capture for RR evaluation {frame}")
        matched_evaluations.add(frame)
        sequence = [item for item in sequences if item[0] <= frame < item[1]]
        if len(sequence) == 1 and sequence[0][2:] == (grid, roi):
            packed = folder / f"sequence-{frame:08}-hit-distance-{width}x{height}.r32f"
            if packed.is_file():
                guide = read_array(packed, "<f4", (height, width))[valid]
                positive_guide = np.isfinite(guide) & (guide > 0) & (guide < 65504)
                packed_half = guide[positive_guide].astype("<f2").view("<u2").astype(np.int32)
                native_half = ray_t[valid][positive_guide].view("<u2")
                delta = packed_half - native_half
                result["ray_t_agreement"] = dict(positive=int(positive_guide.sum()), exact=int((delta == 0).sum()),
                                                 within_one_half_ulp=int((np.abs(delta) <= 1).sum()))
        np.savez_compressed(args.output / f"opaque-hit-{present:08}.npz", valid=valid, ray_t=ray_t, owner=owner, companion=companion,
                            instance_index=iid, geometry=geom, primitive=prim, bary=bary, words=words, queued=queued, tlas_slot=tlas_slot)
if not reports:
    raise ValueError("No opaque hit capture records")

bindings = {}
changes = {}
changed = {}
builds = {}
for line in log.splitlines():
    if "Reflection TLAS binding" in line:
        fields = parse_fields(line)
        key = tuple(int(fields[name]) for name in ("present", "dispatch", "slot"))
        if key in bindings:
            raise ValueError(f"Duplicate TLAS binding {key}")
        bindings[key] = fields
    elif "Reflection TLAS build" in line:
        fields = parse_fields(line)
        generation = int(fields["generation"])
        if generation in builds:
            builds[generation] = {}
        else:
            builds[generation] = fields
    elif "Reflection BLAS changes between traces" in line:
        fields = parse_fields(line)
        key = tuple(int(fields[name]) for name in ("present", "dispatch"))
        if key in changes:
            raise ValueError(f"Duplicate BLAS interval {key}")
        changes[key] = fields
    elif "Reflection BLAS changed" in line:
        fields = parse_fields(line)
        key = tuple(int(fields[name]) for name in ("present", "dispatch"))
        changed.setdefault(key, []).append(int(fields["gpu_va"], 16))

if bindings:
    snapshots = {}
    views = {}
    pairs = []
    for report in reports:
        if report.get("queue_status") != "verified" or len(report["evaluations"]) != 1:
            continue
        present, dispatch = report["present"], report["dispatch_id"]
        frame = report["evaluations"][0]
        view = {}
        native = args.output / f"opaque-hit-{present:08}.npz"
        report["tlas"] = []
        with np.load(native) as hit:
            for slot in (230, 231):
                indices = hit["instance_index"][hit["valid"] & (hit["tlas_slot"] == slot)]
                if len(indices) == 0:
                    continue
                entry = dict(slot=slot, valid_hits=len(indices), status="missing build")
                report["tlas"].append(entry)
                binding = bindings.get((present, dispatch, slot), {})
                if "tlas_generation" not in binding:
                    continue
                generation = int(binding["tlas_generation"])
                count = int(binding["instances"])
                build = builds.get(generation, {})
                if (not 0 < count <= 32768 or build.get("instances") != str(count)
                        or build.get("present") != binding["build_present"] or build.get("gpu_va") != binding["gpu_va"]
                        or build.get("saved") != "true"):
                    entry["status"] = "invalid or repeated build"
                    continue
                snapshot = folder / f"reflection-tlas-build-{generation:08}-{count*16}x1.r32u"
                if not snapshot.is_file():
                    entry["status"] = "missing readback"
                    continue
                if generation not in snapshots:
                    words = read_array(snapshot, "<u4", (count, 16))
                    host_va = words[:, 14].astype(np.uint64) | words[:, 15].astype(np.uint64) << 32
                    instance = words[:, 12] & 0x00ffffff
                    masks = words[:, 12] >> 24
                    mask_and_flags = words[:, 13].astype(np.uint64) | masks.astype(np.uint64) << 32
                    transform = words[:, :12].view("<f4").astype(np.float64).reshape(count, 3, 4)
                    finite = np.isfinite(transform).all(axis=(1, 2))
                    nonsingular = np.zeros(count, dtype=bool)
                    nonsingular[finite] = np.abs(np.linalg.det(transform[finite, :, :3])) > 1e-8
                    keys = list(zip(instance.tolist(), host_va.tolist(), mask_and_flags.tolist()))
                    eligible = np.flatnonzero((masks != 0) & (host_va != 0) & nonsingular)
                    frequencies = Counter(keys[index] for index in eligible)
                    unique = {keys[index]: int(index) for index in eligible if frequencies[keys[index]] == 1}
                    snapshots[generation] = (keys, unique, transform)
                keys, unique, transform = snapshots[generation]
                rows = set(indices[indices < count].astype(int).tolist())
                covered = {row: keys[row] for row in rows if unique.get(keys[row]) == row}
                entry.update(status="verified build", generation=generation, instances=count,
                             unique_descriptor_hits=int(np.isin(indices, list(covered)).sum()))
                view[slot] = (generation, binding, indices, covered)
        views[frame] = ((present, dispatch), view)
        previous = views.get(frame - 1)
        if previous is None:
            continue
        source, prior_view = previous
        target = (present, dispatch)
        interval = changes.get(target, {})
        mutations = changed.get(target, [])
        complete = (interval.get("previous_present") == str(source[0]) and interval.get("previous_dispatch") == str(source[1])
                    and interval.get("dropped") == "0" and interval.get("count") == str(len(mutations)))
        for slot in view.keys() & prior_view.keys():
            earlier_generation, earlier_binding, _, _ = prior_view[slot]
            generation, binding, indices, covered = view[slot]
            _, before, earlier_transform = snapshots[earlier_generation]
            _, _, transform = snapshots[generation]
            mapped = {row: before[key] for row, key in covered.items() if key in before}
            same_tlas = earlier_binding["gpu_va"] == binding["gpu_va"]
            unchanged_blas = {row: old for row, old in mapped.items() if covered[row][1] not in mutations}
            pairs.append(dict(evaluations=[frame - 1, frame], presents=[source[0], present], slot=slot,
                              generations=[earlier_generation, generation], same_tlas=same_tlas, complete_blas_log=complete,
                              valid_hits=len(indices), unique_identity_hits=int(np.isin(indices, list(mapped)).sum()),
                              rigid_candidates=int(np.isin(indices, list(unchanged_blas)).sum()) if complete and same_tlas else 0,
                              changed_instance_indices=sum(row != old for row, old in mapped.items()),
                              changed_transforms=sum(not np.array_equal(transform[row], earlier_transform[old]) for row, old in mapped.items())))
    (args.output / "tlas-pairs.json").write_text(json.dumps(pairs, indent=2) + "\n", encoding="utf-8")

(args.output/"records.json").write_text(json.dumps(reports, indent=2) + "\n", encoding="utf-8")
for record in reports:
    print(json.dumps(record))
if not matched_evaluations:
    raise SystemExit("No positive producer dispatch has a verified queue and a unique RR view")

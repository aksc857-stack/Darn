import argparse
import csv
from datetime import datetime
import json
import math
from pathlib import Path
from statistics import median


def number(row, field):
    value = row.get(field)
    return float(value) if value else 0.0


def window(rows, name, begin, end, cpu_seconds):
    first = datetime.fromisoformat(begin).timestamp() * 1_000_000
    last = datetime.fromisoformat(end).timestamp() * 1_000_000
    seconds = (last - first) / 1_000_000
    selected = [row for row in rows if first <= int(row["unix_us"]) - float(row["frame_ms"]) * 1000 < int(row["unix_us"]) <= last]
    if seconds <= 0 or len(selected) < 3:
        raise ValueError(f"{name} does not contain enough complete frame intervals.")
    row_numbers = [int(row["host_row"]) for row in selected]
    if row_numbers[-1] - row_numbers[0] + 1 != len(row_numbers) or any(number(row, "rows_lost") for row in selected):
        raise ValueError(f"The benchmark writer lost frame rows in {name}.")
    times = sorted(float(row["frame_ms"]) for row in selected)
    first_present, last_present = (int(selected[i]["present"]) for i in (0, -1))
    wall_coverage = sum(times) / (seconds * 1000)
    if wall_coverage < 0.8:
        raise ValueError(f"The benchmark CSV covers less than 80% of {name}.")
    result = {"window_seconds": seconds, "complete_intervals": len(selected), "first_present": first_present,
              "last_present": last_present, "wall_coverage": wall_coverage, "present_fps": len(times) * 1000 / sum(times),
              "frame_p50_ms": median(times), "frame_p95_ms": times[math.ceil(0.95 * len(times)) - 1],
              "process_cpu_seconds": cpu_seconds, "average_cpu_cores": cpu_seconds / seconds,
              "median_preparing_ms": median(number(row, "prep_ms") for row in selected),
              "median_copyback_ms": median(number(row, "copyback_ms") for row in selected),
              "median_draws": median(number(row, "draws") for row in selected),
              "dropped_draws_or_dispatches": sum(number(row, "dropped") for row in selected),
              "refused_presents": sum(row.get("present_status") == "2" for row in selected)}
    totals = {field: 0.0 for field in ("card_lists_ms", "card_sync_ms", "card_check_ms")}
    pending = totals.copy()
    previous = None
    covered = 0
    for row in rows:
        value = row.get("card_read_upto_present")
        if not value:
            continue
        present = int(value)
        if previous is None:
            previous = present
            continue
        for field in pending:
            pending[field] += number(row, field)
        if present == previous:
            continue
        if first_present <= previous + 1 <= present <= last_present:
            covered += present - previous
            for field in totals:
                totals[field] += pending[field]
        pending = dict.fromkeys(pending, 0.0)
        previous = present
    coverage = covered / max(1, last_present - first_present + 1)
    result["gpu_timed_present_coverage"] = coverage
    if coverage >= 0.8 and sum(totals.values()) > 0:
        result["gpu_list_ms_per_present"] = {key: value / covered for key, value in totals.items()}
        result["gpu_all_list_ms_per_present"] = sum(totals.values()) / covered
    return result


parser = argparse.ArgumentParser(description="Compare fixed house camera benchmarks from the native frame CSV.")
parser.add_argument("--run", nargs="+", type=Path, required=True)
parser.add_argument("--output", type=Path, required=True)
args = parser.parse_args()
report = {"runs": [], "comparison": [], "scope": [
    "Frame percentiles cover complete host-present intervals. The sweep includes final camera settling.",
    "Process CPU seconds sum Darner threads. Preparing and copyback are separate counters and can overlap other work.",
    "GPU list times are delayed timestamp totals mapped to physical presents. Lists can overlap across queues.",
]}
reference = None
for path in args.run:
    benchmark = json.loads((path / "benchmark.json").read_text(encoding="utf-8-sig"))
    manifest = json.loads((path / "run.json").read_text(encoding="utf-8-sig"))
    with (path / "bench.csv").open(newline="", encoding="utf-8-sig") as file:
        reader = csv.DictReader(file)
        if not {"unix_us", "host_row", "present", "frame_ms", "rows_lost"} <= set(reader.fieldnames or ()):
            raise ValueError(f"{path.name} has no native benchmark frame table.")
        rows = [row for row in reader if None not in row.values()]
    phases = {name: window(rows, name, benchmark[begin], benchmark[end], benchmark[cpu])
              for name, begin, end, cpu in (("sweep", "sweepStartUtc", "sweepEndUtc", "sweepCpuSeconds"),
                                            ("settled", "startUtc", "endUtc", "cpuSeconds"))}
    entry = {"run": str(path), "binary_sha256": manifest["sha256"], "streamline_dll_sha256": manifest["rrDllSha256"],
             "cpu_mask": manifest["cpuMask"], "watch": manifest["watch"], "settled_pose": benchmark["settled"],
             "shader_cache": manifest["settings"]["DARNER_CACHE_DIR"], "phases": phases}
    report["runs"].append(entry)
    print(f"{path.name}: settled p50 {phases['settled']['frame_p50_ms']:.2f} ms, p95 {phases['settled']['frame_p95_ms']:.2f} ms")
    if reference is None:
        reference = (entry, manifest, benchmark)
        continue
    base, base_manifest, base_benchmark = reference
    a = base_benchmark["settled"]["forward"]
    b = benchmark["settled"]["forward"]
    direction = sum(x*y for x,y in zip(a,b)) / (math.hypot(*a) * math.hypot(*b))
    angle = math.degrees(math.acos(max(-1, min(1, direction))))
    position = math.dist(base_benchmark["settled"]["position"], benchmark["settled"]["position"])
    settings = {key: [base_manifest["settings"].get(key), manifest["settings"].get(key)]
                for key in base_manifest["settings"].keys() | manifest["settings"].keys()
                if key not in ("DARNER_HOME", "DARNER_DATA_DIR", "DARNER_INPUT_REPLAY", "DARNER_BENCH_CSV")
                and base_manifest["settings"].get(key) != manifest["settings"].get(key)}
    common = [key for key in ("cpuMask", "inputSha256", "rrDllSha256", "watch", "benchmarkSeconds", "benchmarkSettleSeconds", "seedFiles")
              if manifest.get(key) != base_manifest.get(key)]
    common += [key for key in ("DARNER_WINDOW_OFFSCREEN", "DARNER_WINDOW_MAX", "DARNER_PRESENT_ASIDE", "DARNER_PRESENT_QUEUE",
                                "DARNER_CARD_METER", "DARNER_GPU_TIMING", "DARNER_GPU_TIMES", "DARNER_CACHE_DIR") if key in settings]
    report["comparison"].append({"reference": base["run"], "candidate": entry["run"], "pose_degrees": angle,
                                  "pose_distance": position, "matched_setup": not common and angle <= 0.10 and position <= 0.03,
                                  "setup_differences": common, "setting_differences": settings,
                                  "binary_matches": base["binary_sha256"] == entry["binary_sha256"]})

args.output.parent.mkdir(parents=True, exist_ok=True)
args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

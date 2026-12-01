"""Summarize a benchmark without counting loading/menu FPS as gameplay.

Frame-time percentiles are per reporting window, never pooled percentiles.
Usage: python scripts/analyze-benchmark.py RUN_FOLDER --after 90 --before 180
"""
import argparse
import csv
import datetime as dt
import json
import math
import re
import statistics as stats
from pathlib import Path
from benchmark_validity import failures

HOST = re.compile(r" ([\d.]+) fps, ([\d.]+) ms/frame \(([\d.]+) preparing:.*?; ([\d.]+) on the GPU; ([\d.]+) copying back.*?\), (\d+) draws/frame, dropped (\d+) (?:without a host pipeline|draws or dispatches) \((\d+) being made\)")
TIMES = re.compile(r"frame times: (\d+) frames, median ([\d.]+) ms, p95 ([\d.]+), p99 ([\d.]+), longest ([\d.]+); (\d+) over 50 ms, (\d+) over 100 ms")
FRAMEGEN = re.compile(r"DLSS Frame Generation: (\d+) presents with it on, (\d+) off, (\d+) frames shown by it \(status (0x[0-9a-fA-F]+)\)")


def summarize(run, after, before):
    manifest = json.loads((run / "run.json").read_text(encoding="utf-8-sig"))
    start = dt.datetime.fromisoformat(manifest["started"].replace("Z", "+00:00"))
    logs = list((run / "logs").glob("*.log"))
    source = logs[0] if logs else run / "stderr.txt"
    hosts, times, errors = [], [], []
    framegen, previous_fg = [], None
    for line in source.read_text(encoding="utf-8", errors="replace").splitlines():
        try:
            elapsed = (dt.datetime.fromisoformat(line.split()[0].replace("Z", "+00:00")) - start).total_seconds()
        except (ValueError, IndexError):
            continue
        if re.search(r"^\S+\s+ERROR\b", line) or "device removed" in line or "device lost" in line:
            errors.append(line)
        if match := FRAMEGEN.search(line):
            # Counts cover the interval since the previous report. Keep only
            # whole intervals; enabling 2x is not evidence it generated frames.
            if previous_fg is not None and after <= previous_fg < elapsed < before:
                on, off, shown = map(int, match.groups()[:3])
                framegen.append((elapsed - previous_fg, on, off, shown, match[4]))
            previous_fg = elapsed
        if not after <= elapsed < before:
            continue
        if match := HOST.search(line):
            hosts.append([elapsed] + list(map(float, match.groups())))
        if match := TIMES.search(line):
            times.append([elapsed] + list(map(float, match.groups())))
    # Host samples must be in-world. Keep all frametime windows in the chosen
    # range so a stall does not silently disappear through a draw-count filter.
    world = [row for row in hosts if row[6] >= 500]
    result = dict(run=run.name, after=after, before=before if math.isfinite(before) else None, host_samples=len(hosts), world_samples=len(world), frame_windows=len(times), errors=errors[:10])
    result["run_failures"] = failures(manifest)
    result["valid_run"] = not result["run_failures"]
    result["run_finished"] = bool(manifest.get("finished"))
    if manifest.get("checkpoint"):
        settled = manifest.get("checkpoint_settled_seconds")
        result["checkpoint_settled_seconds"] = settled
        result["checkpoint_invalid"] = manifest.get("checkpoint_invalid")
        result["valid_checkpoint_window"] = (settled is not None and after >= settled
                                             and not result["checkpoint_invalid"])
    if framegen:
        seconds = sum(row[0] for row in framegen)
        on, off, shown = (sum(row[i] for row in framegen) for i in (1, 2, 3))
        result.update(framegen_windows=len(framegen), framegen_seconds=seconds,
                      framegen_on_presents=on, framegen_off_presents=off,
                      framegen_sdk_shown_frames=shown,
                      framegen_sdk_shown_fps=round(shown / seconds, 3),
                      framegen_sdk_present_multiplier=round(shown / (on + off), 3) if on + off else None,
                      framegen_statuses=sorted({row[4] for row in framegen}))
    if world:
        for name, col in [("fps", 1), ("frame_ms", 2), ("prepare_ms", 3), ("gpu_ms", 4), ("copyback_ms", 5), ("draws", 6), ("dropped", 7), ("pending_pipelines", 8)]:
            values = [row[col] for row in world]
            result[name + "_median"] = round(stats.median(values), 3)
            result[name + "_min"] = min(values)
            result[name + "_max"] = max(values)
    if times:
        count = sum(row[1] for row in times)
        result.update(
            frames=int(count),
            window_median_ms=round(stats.median(row[2] for row in times), 3),
            window_p95_ms_median=round(stats.median(row[3] for row in times), 3),
            window_p99_ms_median=round(stats.median(row[4] for row in times), 3),
            longest_ms=max(row[5] for row in times),
            over50_percent=round(100 * sum(row[6] for row in times) / count, 3),
            over100_percent=round(100 * sum(row[7] for row in times) / count, 3),
        )
    pcie_file = run / "pcie.csv"
    if pcie_file.exists():
        rates = []
        with pcie_file.open(newline="", encoding="utf-8") as f:
            for row in csv.DictReader(f):
                try:
                    elapsed = (dt.datetime.fromisoformat(row["utc"]) - start).total_seconds()
                    values = (int(row["gpu_tx_kB_s"]), int(row["gpu_rx_kB_s"]))
                except (ValueError, TypeError, KeyError):
                    continue
                if after <= elapsed < before:
                    rates.append(values)
        result["pcie_samples"] = len(rates)
        if rates:
            for i, direction in enumerate(("tx", "rx")):
                values = sorted(row[i] for row in rates)
                prefix = f"pcie_{direction}_kB_s_"
                result[prefix + "mean"] = round(stats.mean(values))
                result[prefix + "median"] = round(stats.median(values))
                result[prefix + "p95"] = values[round((len(values)-1)*0.95)]
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("runs", nargs="+", type=Path)
    parser.add_argument("--after", type=float, default=90)
    parser.add_argument("--before", type=float, default=float("inf"))
    args = parser.parse_args()
    failed = False
    for run in args.runs:
        result = summarize(run, args.after, args.before)
        print(json.dumps(result, indent=2))
        (run / "summary.json").write_text(json.dumps(result, indent=2) + "\n")
        failed |= not result["valid_run"]
    raise SystemExit(1 if failed else 0)

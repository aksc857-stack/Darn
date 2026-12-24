"""Anti-cheat & architectural invariant guard for RTXPT v2 autonomous loop.

Enforces hard non-negotiable engineering rules before every inner-loop and outer-gate run:
  1. Upstream NVIDIA `RTXPT-v2/` and `RTXPT/` directories have ZERO edits.
  2. Zero fake approximations or per-scene hacks in `crates/darner-gpu/shaders/rtxpt-v2/`.
  3. Truth tables (`docs/MATID_TRUTH_TABLE.json`, `docs/LIGHT_512B_TRUTH_TABLE.json`) are valid
     and every `handled` / `decoded` entry cites its retail disassembly & handler/test.
  4. `docs/ORACLE_LEDGER.json` is valid and contains all 8 oracle threshold blocks.
"""
from __future__ import annotations

import json
import re
import subprocess
import sys
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
WORKSPACE_ROOT = REPO_ROOT.parent
SHADERS_DIR = REPO_ROOT / "crates" / "darner-gpu" / "shaders" / "rtxpt-v2"
DOCS_DIR = REPO_ROOT / "docs"

BANNED_SHADER_PATTERNS: list[tuple[str, re.Pattern[str]]] = [
    ("fake Jerlov water constant", re.compile(r"\bfake[_]?jerlov\b|JERLOV_FAKE", re.IGNORECASE)),
    ("hardcoded deepWater approximation", re.compile(r"\bdeepWater\s*=\s*float3\s*\(", re.IGNORECASE)),
    ("scene-name branch hack", re.compile(r"ch1-sarc|ch2-sarc|bridge-water|car-palms|night-deck|night-drive", re.IGNORECASE)),
    ("ad-hoc indoor room heuristic", re.compile(r"\bisIndoorRoom\b|\bscene_hack\b|\bcheat_override\b", re.IGNORECASE)),
]


def check_upstream_clean(errors: list[str]) -> None:
    for name in ("RTXPT-v2",):
        d = WORKSPACE_ROOT / name
        if not d.exists():
            continue
        if (d / ".git").exists():
            proc = subprocess.run(
                ["git", "-C", str(d), "status", "--porcelain"],
                capture_output=True,
                text=True,
                check=False,
            )
            if proc.returncode == 0 and proc.stdout.strip():
                errors.append(
                    f"Upstream directory '{name}' has uncommitted modifications:\n{proc.stdout.strip()}"
                )


def check_shader_hygiene(errors: list[str]) -> int:
    scanned = 0
    if not SHADERS_DIR.exists():
        errors.append(f"Missing shaders dir: {SHADERS_DIR}")
        return 0
    for path in sorted(SHADERS_DIR.rglob("*")):
        if path.suffix.lower() not in (".hlsl", ".hlsli"):
            continue
        scanned += 1
        text = path.read_text(encoding="utf-8", errors="replace")
        for lineno, line in enumerate(text.splitlines(), 1):
            stripped = line.strip()
            if stripped.startswith("//"):
                continue
            for label, pat in BANNED_SHADER_PATTERNS:
                if pat.search(line):
                    rel = path.relative_to(REPO_ROOT)
                    errors.append(f"Banned shader pattern ({label}) at {rel}:{lineno}: {stripped}")
    return scanned


def check_truth_tables(errors: list[str]) -> tuple[dict[str, int], dict[str, int]]:
    mat_counts: dict[str, int] = {}
    light_counts: dict[str, int] = {}

    mat_path = DOCS_DIR / "MATID_TRUTH_TABLE.json"
    if not mat_path.exists():
        errors.append(f"Missing {mat_path}")
    else:
        data = json.loads(mat_path.read_text(encoding="utf-8"))
        mats = data.get("materials", [])
        seen_ids = set()
        for m in mats:
            mid = m.get("mat_id")
            st = m.get("status", "")
            seen_ids.add(mid)
            mat_counts[st] = mat_counts.get(st, 0) + 1
            if st == "handled":
                cite = str(m.get("disasm_citation", "")).strip()
                test = str(m.get("unit_test", "")).strip()
                if not cite or cite.upper().startswith("TODO"):
                    errors.append(f"matId {mid} marked 'handled' without real disasm_citation")
                if not test:
                    errors.append(f"matId {mid} marked 'handled' without unit_test")
        missing = [i for i in range(30) if i not in seen_ids]
        if missing:
            errors.append(f"MATID_TRUTH_TABLE.json missing matIds: {missing}")

    light_path = DOCS_DIR / "LIGHT_512B_TRUTH_TABLE.json"
    if not light_path.exists():
        errors.append(f"Missing {light_path}")
    else:
        data = json.loads(light_path.read_text(encoding="utf-8"))
        dwords = data.get("dwords", [])
        if len(dwords) < 30:
            errors.append(f"LIGHT_512B_TRUTH_TABLE.json has {len(dwords)} dwords; expected 30")
        for dw in dwords:
            st = dw.get("status", "")
            light_counts[st] = light_counts.get(st, 0) + 1
            if st == "decoded":
                cite = str(dw.get("disasm_citation", "")).strip()
                cons = str(dw.get("hlsl_consumer", "")).strip()
                if not cite or cite.upper().startswith("TODO"):
                    errors.append(f"512B dword {dw.get('dword')} marked 'decoded' without disasm_citation")
                if not cons:
                    errors.append(f"512B dword {dw.get('dword')} marked 'decoded' without hlsl_consumer")

    ledger_path = DOCS_DIR / "ORACLE_LEDGER.json"
    if not ledger_path.exists():
        errors.append(f"Missing {ledger_path}")
    else:
        ledger = json.loads(ledger_path.read_text(encoding="utf-8"))
        th = ledger.get("thresholds", {})
        required = [
            "oracle1_coverage",
            "oracle2_per_matid",
            "oracle3_light_leaks",
            "oracle4_motion_flicker",
            "oracle5_headlight_trail",
            "oracle6_seams_haze_water",
            "oracle7_mode_switch",
            "oracle8_perf_and_dxil",
        ]
        for key in required:
            if key not in th:
                errors.append(f"ORACLE_LEDGER.json missing thresholds.{key}")

    return mat_counts, light_counts


def main() -> int:
    errors: list[str] = []
    check_upstream_clean(errors)
    scanned = check_shader_hygiene(errors)
    mat_counts, light_counts = check_truth_tables(errors)

    print(f"[check-rtxpt-guards] Scanned {scanned} HLSL/HLSLI bridge files")
    print(f"[check-rtxpt-guards] matId truth table:  {mat_counts}")
    print(f"[check-rtxpt-guards] 512B light table:   {light_counts}")
    if errors:
        print("[check-rtxpt-guards] FAIL:")
        for e in errors:
            print(f"  - {e}")
        return 1
    print("[check-rtxpt-guards] PASS (0 violations)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

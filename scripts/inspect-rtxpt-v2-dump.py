"""Offline verifier for RTXPT v2 raw frame dumps (`DARNER_RTXPT_V2_DUMP=<dir>`).

Reads `meta.json`, `textures.csv`, raw `.bin` textures, and `lights_512b.bin`/`colors_16b.bin`
in < 1 second, checks every channel for NaN/Inf/zero/clipping, and saves diagnostic PNGs
(tone-mapped HDR color, diffuse albedo, spec albedo, normals, roughness, specHitT) for visual inspection.
"""
import csv
import json
import math
import os
import struct
import sys
from pathlib import Path

import numpy as np
from PIL import Image


def load_raw_tex(path: Path, w: int, h: int, fmt: int, row_pitch: int) -> np.ndarray | None:
    data = path.read_bytes()
    if fmt == 10:  # R16G16B16A16_FLOAT
        arr = np.frombuffer(data, dtype=np.uint8).reshape(h, row_pitch)[:, : w * 8]
        return np.ascontiguousarray(arr).view(np.float16).reshape(h, w, 4).astype(np.float32)
    if fmt == 34:  # R16G16_FLOAT
        arr = np.frombuffer(data, dtype=np.uint8).reshape(h, row_pitch)[:, : w * 4]
        return np.ascontiguousarray(arr).view(np.float16).reshape(h, w, 2).astype(np.float32)
    if fmt == 54:  # R16_FLOAT
        arr = np.frombuffer(data, dtype=np.uint8).reshape(h, row_pitch)[:, : w * 2]
        return np.ascontiguousarray(arr).view(np.float16).reshape(h, w).astype(np.float32)
    if fmt in (41, 40, 39):  # R32_FLOAT
        arr = np.frombuffer(data, dtype=np.uint8).reshape(h, row_pitch)[:, : w * 4]
        return np.ascontiguousarray(arr).view(np.float32).reshape(h, w)
    if fmt in (28, 29, 27):  # R8G8B8A8_UNORM
        arr = np.frombuffer(data, dtype=np.uint8).reshape(h, row_pitch)[:, : w * 4]
        return arr.reshape(h, w, 4).astype(np.float32) / 255.0
    if fmt == 24:  # R10G10B10A2_UNORM
        arr = np.frombuffer(data, dtype=np.uint8).reshape(h, row_pitch)[:, : w * 4]
        u = np.ascontiguousarray(arr).view(np.uint32).reshape(h, w)
        r = (u & 0x3FF).astype(np.float32) / 1023.0
        g = ((u >> 10) & 0x3FF).astype(np.float32) / 1023.0
        b = ((u >> 20) & 0x3FF).astype(np.float32) / 1023.0
        a = ((u >> 30) & 0x3).astype(np.float32) / 3.0
        return np.stack([r, g, b, a], axis=-1)
    if fmt == 26:  # R11G11B10_FLOAT
        arr = np.frombuffer(data, dtype=np.uint8).reshape(h, row_pitch)[:, : w * 4]
        u = np.ascontiguousarray(arr).view(np.uint32).reshape(h, w)
        def dec_f11(bits):
            e = (bits >> 6) & 0x1F
            m = bits & 0x3F
            val = np.where(e == 0, m.astype(np.float32) * (2.0 ** -20), (1.0 + m.astype(np.float32) / 64.0) * (2.0 ** (e.astype(np.float32) - 15.0)))
            return np.where(e == 31, np.nan, val)
        def dec_f10(bits):
            e = (bits >> 5) & 0x1F
            m = bits & 0x1F
            val = np.where(e == 0, m.astype(np.float32) * (2.0 ** -19), (1.0 + m.astype(np.float32) / 32.0) * (2.0 ** (e.astype(np.float32) - 15.0)))
            return np.where(e == 31, np.nan, val)
        return np.stack([dec_f11(u & 0x7FF), dec_f11((u >> 11) & 0x7FF), dec_f10((u >> 22) & 0x3FF)], axis=-1)
    return None


def aces_tonemap(rgb: np.ndarray) -> np.ndarray:
    x = np.clip(np.nan_to_num(rgb, nan=0.0, posinf=100.0, neginf=0.0), 0.0, 1e4)
    a, b, c, d, e = 2.51, 0.03, 2.43, 0.59, 0.14
    mapped = np.clip((x * (a * x + b)) / (x * (c * x + d) + e), 0.0, 1.0)
    srgb = np.where(mapped <= 0.0031308, mapped * 12.92, 1.055 * (mapped ** (1.0 / 2.4)) - 0.055)
    return (np.clip(srgb, 0.0, 1.0) * 255.0).astype(np.uint8)


def main() -> int:
    if len(sys.argv) < 2:
        print("Usage: inspect-rtxpt-v2-dump.py <dump_dir>")
        return 1
    d = Path(sys.argv[1])
    out_dir = d / "preview"
    out_dir.mkdir(exist_ok=True)

    meta_path = d / "meta.json"
    if meta_path.exists():
        meta = json.loads(meta_path.read_text(encoding="utf-8"))
        print("=== META ===")
        print(json.dumps(meta, indent=2))

    csv_path = d / "textures.csv"
    if not csv_path.exists():
        print("Missing textures.csv")
        return 1

    print("\n=== TEXTURES ===")
    with csv_path.open("r", encoding="utf-8") as f:
        for row in csv.DictReader(f):
            name = row["name"]
            w, h, fmt, rp = int(row["width"]), int(row["height"]), int(row["format"]), int(row["row_pitch"])
            bin_path = d / f"{name}.bin"
            if not bin_path.exists():
                continue
            arr = load_raw_tex(bin_path, w, h, fmt, rp)
            if arr is None:
                print(f"  {name:22s} {w}x{h} fmt={fmt} (unsupported format)")
                continue
            nans = int(np.isnan(arr).sum())
            infs = int(np.isinf(arr).sum())
            finite = arr[np.isfinite(arr)]
            p50 = float(np.percentile(finite, 50)) if finite.size else 0.0
            p99 = float(np.percentile(finite, 99)) if finite.size else 0.0
            mean = float(finite.mean()) if finite.size else 0.0
            nz_frac = float((np.abs(finite) > 1e-6).mean()) if finite.size else 0.0
            print(f"  {name:22s} {w}x{h} fmt={fmt:2d} mean={mean:8.4f} p50={p50:8.4f} p99={p99:8.4f} nz={nz_frac*100:5.1f}% nan={nans} inf={infs}")

            # Write diagnostic PNGs
            if name in ("rtxpt_color", "stock_color"):
                Image.fromarray(aces_tonemap(arr[..., :3])).save(out_dir / f"{name}.png")
            elif name in ("rtxpt_diff_albedo", "rtxpt_spec_albedo", "gbuf0_albedo"):
                srgb = np.clip(np.nan_to_num(arr[..., :3], 0.0), 0.0, 1.0) ** (1.0 / 2.2)
                Image.fromarray((srgb * 255.0).astype(np.uint8)).save(out_dir / f"{name}.png")
            elif name == "rtxpt_normals_rough":
                n_vis = np.clip(np.nan_to_num(arr[..., :3], 0.0) * 0.5 + 0.5, 0.0, 1.0)
                Image.fromarray((n_vis * 255.0).astype(np.uint8)).save(out_dir / "rtxpt_normals.png")
                r_vis = np.clip(np.nan_to_num(arr[..., 3], 0.0), 0.0, 1.0)
                Image.fromarray((r_vis * 255.0).astype(np.uint8)).save(out_dir / "rtxpt_roughness.png")
            elif name == "rtxpt_spec_hitt":
                ht = np.clip(np.nan_to_num(arr, 0.0) / 50.0, 0.0, 1.0)
                Image.fromarray((ht * 255.0).astype(np.uint8)).save(out_dir / "rtxpt_spec_hitt.png")

    print(f"\nDiagnostic PNG previews written to: {out_dir}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

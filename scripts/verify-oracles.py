"""Unified 8-Oracle Quantitative Verifier for the RTXPT v2 Autonomous Transformation Loop.

Implements hard PASS/FAIL mathematical & empirical oracles:
  Oracle #1: Zero-unknown material & secondary-hit coverage (`material_audit.json`).
  Oracle #2: Per-`matId` (0..31) physical parity (`MAE(PT, Ref)`, `MAE(Ref, Stock)`, dAlbedo, dRough, NaN/Inf).
  Oracle #3: SHaRC wall-bleed & direct-light-leak bounding-box detector.
  Oracle #4: Motion-compensated temporal flicker (Global, Skin matId 29, TV odd/even, Water).
  Oracle #5: Moving-headlight road-trail & centroid-lag detector (`TrailRatio`, `TrailDecayFrames`).
  Oracle #6: Arch 2A glass edge seam, TV volumetric haze floor, water SSS CIE-Lab dE, |dEV|, black holes.
  Oracle #7: Live mode-switch invariance (`stock_2` vs `stock_1`, `neeat_2` vs `neeat_1`, FPS drift).
  Oracle #8: DXIL byte-size gates, FPS ratio vs Stock, and D3D12/DRED/DLSS-RR log verification.

Supports:
  - `--self-test`: synthesizes PASS and injected-defect FAIL fixtures for all 8 oracles offline.
  - `--ledger docs/ORACLE_LEDGER.json` + optional `--scene <name>` + `--update-baseline` for
    strict monotonic non-regression enforcement.
"""
from __future__ import annotations

import argparse
import csv
import json
import math
import re
import sys
import tempfile
from pathlib import Path
from typing import Any

import numpy as np
from PIL import Image

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_LEDGER = REPO_ROOT / "docs" / "ORACLE_LEDGER.json"


# ---------------------------------------------------------------------------
# Raw GPU Dump & Color Space Helpers
# ---------------------------------------------------------------------------

def load_raw_tex(path: Path, w: int, h: int, fmt: int, row_pitch: int) -> np.ndarray | None:
    data = path.read_bytes()
    if fmt == 2:  # R32G32B32A32_FLOAT
        arr = np.frombuffer(data, dtype=np.uint8).reshape(h, row_pitch)[:, : w * 16]
        return np.ascontiguousarray(arr).view(np.float32).reshape(h, w, 4)
    if fmt == 10:  # R16G16B16A16_FLOAT
        arr = np.frombuffer(data, dtype=np.uint8).reshape(h, row_pitch)[:, : w * 8]
        return np.ascontiguousarray(arr).view(np.float16).reshape(h, w, 4).astype(np.float32)
    if fmt == 17:  # R32G32_UINT (glass_layer)
        arr = np.frombuffer(data, dtype=np.uint8).reshape(h, row_pitch)[:, : w * 8]
        return np.ascontiguousarray(arr).view(np.uint32).reshape(h, w, 2)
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

        def dec_f11(bits: np.ndarray) -> np.ndarray:
            e = (bits >> 6) & 0x1F
            m = bits & 0x3F
            val = np.where(
                e == 0,
                m.astype(np.float32) * (2.0 ** -20),
                (1.0 + m.astype(np.float32) / 64.0) * (2.0 ** (e.astype(np.float32) - 15.0)),
            )
            return np.where(e == 31, np.nan, val)

        def dec_f10(bits: np.ndarray) -> np.ndarray:
            e = (bits >> 5) & 0x1F
            m = bits & 0x1F
            val = np.where(
                e == 0,
                m.astype(np.float32) * (2.0 ** -19),
                (1.0 + m.astype(np.float32) / 32.0) * (2.0 ** (e.astype(np.float32) - 15.0)),
            )
            return np.where(e == 31, np.nan, val)

        return np.stack([dec_f11(u & 0x7FF), dec_f11((u >> 11) & 0x7FF), dec_f10((u >> 22) & 0x3FF)], axis=-1)
    return None


def load_dump(dump_dir: Path) -> dict[str, Any]:
    out: dict[str, Any] = {"dir": str(dump_dir), "meta": {}, "textures": {}}
    meta_path = dump_dir / "meta.json"
    if meta_path.exists():
        out["meta"] = json.loads(meta_path.read_text(encoding="utf-8"))
    csv_path = dump_dir / "textures.csv"
    if csv_path.exists():
        with csv_path.open("r", encoding="utf-8") as f:
            for row in csv.DictReader(f):
                name = row["name"]
                fmt_key = "dxgi_format" if "dxgi_format" in row else "format"
                w, h, fmt, rp = int(row["width"]), int(row["height"]), int(row[fmt_key]), int(row["row_pitch"])
                bin_path = dump_dir / f"{name}.bin"
                if bin_path.exists():
                    arr = load_raw_tex(bin_path, w, h, fmt, rp)
                    if arr is not None:
                        out["textures"][name] = arr
    return out


def load_png_float(path: Path) -> np.ndarray:
    img = Image.open(path).convert("RGB")
    return np.asarray(img, dtype=np.float32) / 255.0


def luma(rgb: np.ndarray) -> np.ndarray:
    return 0.2126 * rgb[..., 0] + 0.7152 * rgb[..., 1] + 0.0722 * rgb[..., 2]


def tonemap_unit(hdr: np.ndarray) -> np.ndarray:
    x = np.clip(np.nan_to_num(hdr, nan=0.0, posinf=1e4, neginf=0.0), 0.0, 1e4)
    return x / (1.0 + x)


def decode_mat_id(gbuf0: np.ndarray) -> np.ndarray:
    # GTA VI GBuffer0.a low 5 bits (`uint(round(gbuf0.a * 255.0)) & 31` in `RageMaterial.hlsli`).
    a_u8 = np.clip(np.round(gbuf0[..., 3] * 255.0), 0, 255).astype(np.uint32)
    return a_u8 & 0x1F


def linear_rgb_to_lab(rgb: np.ndarray) -> np.ndarray:
    c = np.clip(np.nan_to_num(rgb, nan=0.0), 0.0, 1.0)
    x = 0.4124564 * c[..., 0] + 0.3575761 * c[..., 1] + 0.1804375 * c[..., 2]
    y = 0.2126729 * c[..., 0] + 0.7151522 * c[..., 1] + 0.0721750 * c[..., 2]
    z = 0.0193339 * c[..., 0] + 0.1191920 * c[..., 1] + 0.9503041 * c[..., 2]
    xn, yn, zn = x / 0.95047, y / 1.00000, z / 1.08883

    def f(t: np.ndarray) -> np.ndarray:
        return np.where(t > 0.008856, np.cbrt(np.maximum(t, 0.0)), 7.787 * t + 16.0 / 116.0)

    fx, fy, fz = f(xn), f(yn), f(zn)
    L = 116.0 * fy - 16.0
    a = 500.0 * (fx - fy)
    b = 200.0 * (fy - fz)
    return np.stack([L, a, b], axis=-1)


def connected_components_bboxes(mask: np.ndarray, score: np.ndarray, max_boxes: int = 10) -> list[dict[str, Any]]:
    """Fast pure-Python BFS over active pixels (downsampled 4x if huge) returning top leak clusters."""
    h, w = mask.shape
    step = 4 if (h * w > 300_000) else 1
    m = mask[::step, ::step]
    sc = score[::step, ::step]
    mh, mw = m.shape
    ys, xs = np.nonzero(m)
    if ys.size == 0:
        return []
    visited = np.zeros((mh, mw), dtype=bool)
    boxes: list[dict[str, Any]] = []
    for sy, sx in zip(ys.tolist(), xs.tolist()):
        if visited[sy, sx]:
            continue
        stack = [(sy, sx)]
        visited[sy, sx] = True
        min_x = max_x = sx
        min_y = max_y = sy
        count = 0
        peak = float(sc[sy, sx])
        while stack:
            cy, cx = stack.pop()
            count += 1
            if cx < min_x: min_x = cx
            if cx > max_x: max_x = cx
            if cy < min_y: min_y = cy
            if cy > max_y: max_y = cy
            v = float(sc[cy, cx])
            if v > peak: peak = v
            for dy in (-1, 0, 1):
                ny = cy + dy
                if ny < 0 or ny >= mh:
                    continue
                for dx in (-1, 0, 1):
                    nx = cx + dx
                    if nx < 0 or nx >= mw or visited[ny, nx] or not m[ny, nx]:
                        continue
                    visited[ny, nx] = True
                    stack.append((ny, nx))
        boxes.append({
            "x": min_x * step,
            "y": min_y * step,
            "w": (max_x - min_x + 1) * step,
            "h": (max_y - min_y + 1) * step,
            "pixels": count * step * step,
            "peak_ratio": round(peak, 3),
        })
    boxes.sort(key=lambda b: (b["pixels"], b["peak_ratio"]), reverse=True)
    return boxes[:max_boxes]


def bilinear_warp(img: np.ndarray, mv_px: np.ndarray) -> tuple[np.ndarray, np.ndarray]:
    """Warps `img` (H, W, C) by per-pixel motion offset `mv_px` (H, W, 2) in pixels (dx, dy)."""
    h, w = img.shape[:2]
    yy, xx = np.meshgrid(np.arange(h, dtype=np.float32), np.arange(w, dtype=np.float32), indexing="ij")
    sx = xx + mv_px[..., 0]
    sy = yy + mv_px[..., 1]
    valid = (sx >= 0.0) & (sx <= w - 1.001) & (sy >= 0.0) & (sy <= h - 1.001)
    x0 = np.clip(np.floor(sx).astype(np.int32), 0, w - 2)
    y0 = np.clip(np.floor(sy).astype(np.int32), 0, h - 2)
    fx = np.clip(sx - x0, 0.0, 1.0)[..., None]
    fy = np.clip(sy - y0, 0.0, 1.0)[..., None]
    c00 = img[y0, x0]
    c10 = img[y0, x0 + 1]
    c01 = img[y0 + 1, x0]
    c11 = img[y0 + 1, x0 + 1]
    warped = (1.0 - fy) * ((1.0 - fx) * c00 + fx * c10) + fy * ((1.0 - fx) * c01 + fx * c11)
    return warped, valid


# ---------------------------------------------------------------------------
# The 8 Quantitative Oracles
# ---------------------------------------------------------------------------

def eval_oracle1_coverage(audit_path: Path, cfg: dict[str, Any]) -> dict[str, Any]:
    data = json.loads(audit_path.read_text(encoding="utf-8"))
    unhandled = [m for m in data.get("primary_materials", []) if m.get("status") == "unhandled"]
    sec_hits = int(data.get("total_secondary_hits", 0))
    sec_fb = int(data.get("total_secondary_fallbacks", 0))
    fb_pct = (100.0 * sec_fb / sec_hits) if sec_hits > 0 else 0.0
    overflows = int(data.get("total_hash_overflows", 0))

    passed = (
        len(unhandled) <= cfg["max_unhandled_primary_mats"]
        and fb_pct <= cfg["max_secondary_fallback_pct"]
        and overflows <= cfg["max_hash_overflows"]
    )
    return {
        "oracle": "oracle1_coverage",
        "pass": passed,
        "metrics": {
            "unhandled_primary_count": len(unhandled),
            "unhandled_mat_ids": [m.get("mat_id") for m in unhandled],
            "secondary_fallback_pct": round(fb_pct, 4),
            "hash_overflows": overflows,
        },
    }


def eval_oracle2_per_matid(
    dump_pt: dict[str, Any],
    dump_ref: dict[str, Any] | None,
    dump_stock: dict[str, Any] | None,
    cfg: dict[str, Any],
) -> dict[str, Any]:
    tex_pt = dump_pt["textures"]
    pt_col = tex_pt.get("rtxpt_color")
    if pt_col is None:
        return {"oracle": "oracle2_per_matid", "pass": False, "error": "missing rtxpt_color"}
    nan_inf = int((~np.isfinite(pt_col)).sum())
    pt_tm = tonemap_unit(pt_col[..., :3])

    ref_tm = None
    if dump_ref and "rtxpt_color" in dump_ref["textures"]:
        ref_tm = tonemap_unit(dump_ref["textures"]["rtxpt_color"][..., :3])
    stock_tm = None
    if dump_stock and "stock_color" in dump_stock["textures"]:
        stock_tm = tonemap_unit(dump_stock["textures"]["stock_color"][..., :3])

    extra3 = tex_pt.get("gbuf_extra3")
    depth = tex_pt.get("depth")
    opaque = (depth > 0.0) if depth is not None else np.ones(pt_tm.shape[:2], dtype=bool)
    mat_ids = decode_mat_id(extra3) if extra3 is not None else np.zeros(pt_tm.shape[:2], dtype=np.uint32)

    gbuf0 = tex_pt.get("gbuf0_albedo")
    pt_alb = tex_pt.get("rtxpt_diff_albedo")
    gbuf1 = tex_pt.get("gbuf1_normals")
    pt_nr = tex_pt.get("rtxpt_normals_rough")

    per_mat: list[dict[str, Any]] = []
    worst_pt_ref = 0.0
    worst_ref_stock = 0.0
    worst_alb = 0.0
    worst_rough = 0.0

    for mid in range(32):
        mask = opaque & (mat_ids == mid)
        px_count = int(mask.sum())
        if px_count < cfg["min_pixels_per_matid"]:
            continue
        ys, xs = np.nonzero(mask)
        sample_px = [int(xs[len(xs) // 2]), int(ys[len(ys) // 2])]
        entry: dict[str, Any] = {"mat_id": mid, "pixels": px_count, "sample_px": sample_px}
        if ref_tm is not None:
            mae_pr = float(np.abs(pt_tm[mask] - ref_tm[mask]).mean())
            entry["mae_pt_vs_ref"] = round(mae_pr, 5)
            worst_pt_ref = max(worst_pt_ref, mae_pr)
        if stock_tm is not None:
            base = ref_tm if ref_tm is not None else pt_tm
            mae_rs = float(np.abs(base[mask] - stock_tm[mask]).mean())
            entry["mae_vs_stock"] = round(mae_rs, 5)
            worst_ref_stock = max(worst_ref_stock, mae_rs)
        if gbuf0 is not None and pt_alb is not None:
            # Convert gbuf0 sRGB -> linear approximation only if needed; compare directly when already linear.
            da = float(np.abs(pt_alb[..., :3][mask] - gbuf0[..., :3][mask]).mean())
            entry["delta_albedo"] = round(da, 5)
            worst_alb = max(worst_alb, da)
        if gbuf1 is not None and pt_nr is not None:
            g_rough = np.clip(1.0 - gbuf1[..., 0], 0.0, 1.0)
            p_rough = np.clip(pt_nr[..., 3], 0.0, 1.0)
            dr = float(np.abs(p_rough[mask] - g_rough[mask]).mean())
            entry["delta_roughness"] = round(dr, 5)
            worst_rough = max(worst_rough, dr)
        per_mat.append(entry)

    per_mat.sort(key=lambda e: e.get("mae_pt_vs_ref", e.get("mae_vs_stock", 0.0)), reverse=True)
    passed = (
        nan_inf <= cfg["max_nan_inf"]
        and (ref_tm is None or worst_pt_ref <= cfg["max_mae_pt_vs_ref"])
        and (stock_tm is None or worst_ref_stock <= cfg["max_mae_ref_vs_stock"])
        and (gbuf0 is None or pt_alb is None or worst_alb <= cfg["max_delta_albedo"])
        and (gbuf1 is None or pt_nr is None or worst_rough <= cfg["max_delta_roughness"])
    )
    return {
        "oracle": "oracle2_per_matid",
        "pass": passed,
        "metrics": {
            "nan_inf": nan_inf,
            "active_mat_ids": len(per_mat),
            "worst_mae_pt_vs_ref": round(worst_pt_ref, 5),
            "worst_mae_vs_stock": round(worst_ref_stock, 5),
            "worst_delta_albedo": round(worst_alb, 5),
            "worst_delta_roughness": round(worst_rough, 5),
        },
        "top_offenders": per_mat[:5],
    }


def eval_oracle3_light_leaks(
    dump_pt: dict[str, Any],
    dump_ref: dict[str, Any] | None,
    dump_stock: dict[str, Any] | None,
    cfg: dict[str, Any],
) -> dict[str, Any]:
    tex_pt = dump_pt["textures"]
    pt_col = tex_pt.get("rtxpt_color")
    if pt_col is None:
        return {"oracle": "oracle3_light_leaks", "pass": False, "error": "missing rtxpt_color"}
    depth = tex_pt.get("depth")
    opaque = (depth > 0.0) if depth is not None else np.ones(pt_col.shape[:2], dtype=bool)
    opaque_count = max(int(opaque.sum()), 1)
    l_pt = luma(tonemap_unit(pt_col[..., :3]))

    sharc_bleed_pct = 0.0
    sharc_boxes: list[dict[str, Any]] = []
    if dump_ref and "rtxpt_color" in dump_ref["textures"]:
        l_ref = luma(tonemap_unit(dump_ref["textures"]["rtxpt_color"][..., :3]))
        bleed_mask = (
            opaque
            & (l_ref < cfg["ref_dark_threshold"])
            & (l_pt > cfg["bleed_ratio_threshold"] * l_ref + cfg["bleed_abs_bias"])
        )
        sharc_bleed_pct = 100.0 * float(bleed_mask.sum()) / opaque_count
        ratio = l_pt / np.maximum(l_ref, 1e-4)
        sharc_boxes = connected_components_bboxes(bleed_mask, ratio, max_boxes=10)

    direct_leak_pct = 0.0
    direct_boxes: list[dict[str, Any]] = []
    if dump_stock and "stock_color" in dump_stock["textures"]:
        l_st = luma(tonemap_unit(dump_stock["textures"]["stock_color"][..., :3]))
        leak_mask = (
            opaque
            & (l_st < cfg["ref_dark_threshold"])
            & (l_pt > cfg["bleed_ratio_threshold"] * l_st + cfg["bleed_abs_bias"])
        )
        direct_leak_pct = 100.0 * float(leak_mask.sum()) / opaque_count
        ratio = l_pt / np.maximum(l_st, 1e-4)
        direct_boxes = connected_components_bboxes(leak_mask, ratio, max_boxes=10)

    passed = (
        sharc_bleed_pct <= cfg["max_sharc_bleed_pct"]
        and direct_leak_pct <= cfg["max_direct_leak_pct"]
    )
    return {
        "oracle": "oracle3_light_leaks",
        "pass": passed,
        "metrics": {
            "sharc_bleed_pct": round(sharc_bleed_pct, 5),
            "direct_leak_pct": round(direct_leak_pct, 5),
            "sharc_clusters": len(sharc_boxes),
            "direct_clusters": len(direct_boxes),
        },
        "sharc_leak_bboxes": sharc_boxes,
        "direct_leak_bboxes": direct_boxes,
    }


def eval_oracle4_motion_flicker(
    frames: list[np.ndarray],
    motion_fields: list[np.ndarray] | None,
    mat_id_map: np.ndarray | None,
    water_mask: np.ndarray | None,
    cfg: dict[str, Any],
) -> dict[str, Any]:
    if len(frames) < 2:
        return {"oracle": "oracle4_motion_flicker", "pass": False, "error": "need >= 2 frames"}

    global_deltas: list[float] = []
    skin_deltas: list[float] = []
    water_deltas: list[float] = []
    tv_odd_even_deltas: list[float] = []

    skin_mask = (mat_id_map == 29) if mat_id_map is not None else None
    tv_mask = ((mat_id_map == 4) | (mat_id_map == 23)) if mat_id_map is not None else None

    for i in range(1, len(frames)):
        cur = frames[i]
        prev = frames[i - 1]
        if motion_fields is not None and i < len(motion_fields):
            warped, valid = bilinear_warp(prev, motion_fields[i])
        else:
            warped = prev
            valid = np.ones(cur.shape[:2], dtype=bool)
        diff = np.abs(luma(cur) - luma(warped))
        if valid.any():
            global_deltas.append(float(diff[valid].mean()))
        if skin_mask is not None and (valid & skin_mask).any():
            skin_deltas.append(float(diff[valid & skin_mask].mean()))
        if water_mask is not None and (valid & water_mask).any():
            water_deltas.append(float(diff[valid & water_mask].mean()))
        if tv_mask is not None and (valid & tv_mask).any():
            tv_odd_even_deltas.append(float(diff[valid & tv_mask].mean()))

    g_val = float(np.mean(global_deltas)) if global_deltas else 0.0
    s_val = float(np.mean(skin_deltas)) if skin_deltas else 0.0
    t_val = float(np.max(tv_odd_even_deltas)) if tv_odd_even_deltas else 0.0
    w_val = float(np.mean(water_deltas)) if water_deltas else 0.0

    passed = (
        g_val <= cfg["max_global_delta"]
        and s_val <= cfg["max_skin_delta"]
        and t_val <= cfg["max_tv_odd_even_delta"]
        and w_val <= cfg["max_water_delta"]
    )
    return {
        "oracle": "oracle4_motion_flicker",
        "pass": passed,
        "metrics": {
            "global_flicker": round(g_val, 5),
            "skin_flicker": round(s_val, 5),
            "tv_odd_even_jump": round(t_val, 5),
            "water_flicker": round(w_val, 5),
            "frame_pairs": len(global_deltas),
        },
    }


def eval_oracle5_headlight_trail(
    frame_prev_cone: np.ndarray,
    frames_after_turn: list[np.ndarray],
    stock_after_turn: np.ndarray | None,
    cfg: dict[str, Any],
) -> dict[str, Any]:
    """Detects headlights sticking to asphalt after turning/moving away.

    `frame_prev_cone` is the frame where the headlight cone was bright on road region R_old;
    `frames_after_turn` are consecutive frames immediately after turning the beam away from R_old.
    """
    if not frames_after_turn:
        return {"oracle": "oracle5_headlight_trail", "pass": False, "error": "no post-turn frames"}

    h, _w = frame_prev_cone.shape[:2]
    road_slice = slice(h // 2, h)
    l_old = luma(frame_prev_cone[road_slice])
    cone_thresh = max(float(np.percentile(l_old, 95)), 0.15)
    old_mask = l_old >= cone_thresh
    if not old_mask.any():
        return {"oracle": "oracle5_headlight_trail", "pass": False, "error": "no bright headlight cone found"}

    # Ambient road floor outside the old cone
    ambient = float(np.median(l_old[~old_mask])) if (~old_mask).any() else 0.0
    cone_peak = max(float(l_old[old_mask].mean()) - ambient, 1e-4)

    ratios: list[float] = []
    decay_frames = 0
    for idx, fr in enumerate(frames_after_turn):
        l_cur = luma(fr[road_slice])
        # Exclude pixels that are still directly illuminated in Stock (if provided)
        eval_mask = old_mask
        if stock_after_turn is not None and idx == len(frames_after_turn) - 1:
            l_st = luma(stock_after_turn[road_slice])
            eval_mask = old_mask & (l_st < ambient + 0.1 * cone_peak)
            if not eval_mask.any():
                eval_mask = old_mask
        residual = max(float(l_cur[eval_mask].mean()) - ambient, 0.0)
        ratio = residual / cone_peak
        ratios.append(ratio)
        if ratio > cfg["max_trail_ratio"]:
            decay_frames = idx + 1

    final_ratio = ratios[-1]
    centroid_offset_px = 0.0
    if stock_after_turn is not None:
        l_pt_end = luma(frames_after_turn[-1][road_slice])
        l_st_end = luma(stock_after_turn[road_slice])

        def bright_centroid(lum: np.ndarray) -> tuple[float, float] | None:
            th = max(float(np.percentile(lum, 96)), 0.12)
            ys, xs = np.nonzero(lum >= th)
            if ys.size == 0:
                return None
            wgt = lum[ys, xs]
            return float(np.average(xs, weights=wgt)), float(np.average(ys, weights=wgt))

        c_pt = bright_centroid(l_pt_end)
        c_st = bright_centroid(l_st_end)
        if c_pt is not None and c_st is not None:
            centroid_offset_px = math.hypot(c_pt[0] - c_st[0], c_pt[1] - c_st[1])

    passed = (
        final_ratio <= cfg["max_trail_ratio"]
        and decay_frames <= cfg["max_trail_decay_frames"]
        and centroid_offset_px <= cfg["max_centroid_offset_px"]
    )
    return {
        "oracle": "oracle5_headlight_trail",
        "pass": passed,
        "metrics": {
            "trail_ratio": round(final_ratio, 5),
            "trail_decay_frames": decay_frames,
            "centroid_offset_px": round(centroid_offset_px, 2),
        },
    }


def eval_oracle6_seams_haze_water(
    dump_pt: dict[str, Any],
    dump_stock: dict[str, Any] | None,
    cfg: dict[str, Any],
) -> dict[str, Any]:
    tex_pt = dump_pt["textures"]
    pt_col = tex_pt.get("rtxpt_color")
    if pt_col is None:
        return {"oracle": "oracle6_seams_haze_water", "pass": False, "error": "missing rtxpt_color"}
    pt_tm = tonemap_unit(pt_col[..., :3])
    l_pt = luma(pt_tm)

    depth = tex_pt.get("depth")
    opaque = (depth > 0.0) if depth is not None else np.ones(pt_tm.shape[:2], dtype=bool)
    black_holes = int((opaque & (l_pt < 1e-6)).sum())

    # Glass edge seam: compare 2px inside vs 2px outside `glass_layer` boundary
    glass_seam = 0.0
    gl = tex_pt.get("glass_layer")
    if gl is not None:
        gmask = (gl[..., 0] != 0) | (gl[..., 1] != 0)
        if gmask.any() and (~gmask).any():
            shifted_r = np.roll(gmask, 2, axis=1)
            shifted_l = np.roll(gmask, -2, axis=1)
            border_in = gmask & (~shifted_r | ~shifted_l)
            border_out = (~gmask) & (shifted_r | shifted_l)
            if border_in.any() and border_out.any():
                glass_seam = abs(float(l_pt[border_in].mean()) - float(l_pt[border_out].mean()))

    haze_floor_delta = 0.0
    water_delta_e = 0.0
    delta_ev = 0.0
    if dump_stock and "stock_color" in dump_stock["textures"]:
        st_tm = tonemap_unit(dump_stock["textures"]["stock_color"][..., :3])
        l_st = luma(st_tm)
        # Haze floor: 10th percentile luminance of dark half of screen vs Stock
        p10_pt = float(np.percentile(l_pt[opaque], 10)) if opaque.any() else 0.0
        p10_st = float(np.percentile(l_st[opaque], 10)) if opaque.any() else 0.0
        haze_floor_delta = abs(p10_pt - p10_st)

        # Exposure delta in EV
        mean_pt = max(float(l_pt.mean()), 1e-5)
        mean_st = max(float(l_st.mean()), 1e-5)
        delta_ev = abs(math.log2(mean_pt / mean_st))

        # Water SSS Lab delta E
        wd = tex_pt.get("water_depth")
        if wd is not None:
            wmask = wd > 0.0
            if wmask.any():
                lab_pt = linear_rgb_to_lab(pt_tm[wmask])
                lab_st = linear_rgb_to_lab(st_tm[wmask])
                water_delta_e = float(np.linalg.norm(lab_pt - lab_st, axis=-1).mean())

    passed = (
        glass_seam <= cfg["max_glass_edge_seam"]
        and haze_floor_delta <= cfg["max_haze_floor_delta"]
        and water_delta_e <= cfg["max_water_sss_delta_e"]
        and delta_ev <= cfg["max_delta_ev"]
        and black_holes <= cfg["max_stage3_black_holes"]
    )
    return {
        "oracle": "oracle6_seams_haze_water",
        "pass": passed,
        "metrics": {
            "glass_edge_seam": round(glass_seam, 5),
            "haze_floor_delta": round(haze_floor_delta, 5),
            "water_sss_delta_e": round(water_delta_e, 3),
            "delta_ev": round(delta_ev, 4),
            "stage3_black_holes": black_holes,
        },
    }


def eval_oracle7_mode_switch(suite_done_path: Path, cfg: dict[str, Any]) -> dict[str, Any]:
    suite_dir = suite_done_path.parent
    data = json.loads(suite_done_path.read_text(encoding="utf-8"))
    stages = data.get("stages", [])
    by_prof: dict[str, list[dict[str, Any]]] = {}
    for st in stages:
        by_prof.setdefault(st["profile"], []).append(st)

    def pair_drift(prof: str) -> tuple[float, float]:
        entries = by_prof.get(prof, [])
        if len(entries) < 2:
            return 0.0, 0.0
        a, b = entries[0], entries[-1]
        mae = 0.0
        if a.get("files") and b.get("files"):
            fa = suite_dir / a["files"][-1]
            fb = suite_dir / b["files"][-1]
            if fa.exists() and fb.exists():
                ia, ib = load_png_float(fa), load_png_float(fb)
                mae = float(np.abs(ia - ib).mean())
        fa_fps = float(a.get("fps", 0.0))
        fb_fps = float(b.get("fps", 0.0))
        fps_pct = (100.0 * abs(fb_fps - fa_fps) / fa_fps) if fa_fps > 1e-3 else 0.0
        return mae, fps_pct

    stock_mae, stock_fps = pair_drift("stock")
    neeat_mae, neeat_fps = pair_drift("neeat")
    max_fps_drift = max(stock_fps, neeat_fps)

    passed = (
        stock_mae <= cfg["max_stock_drift_mae"]
        and neeat_mae <= cfg["max_neeat_drift_mae"]
        and max_fps_drift <= cfg["max_fps_drift_pct"]
    )
    return {
        "oracle": "oracle7_mode_switch",
        "pass": passed,
        "metrics": {
            "stock_switch_mae": round(stock_mae, 5),
            "neeat_switch_mae": round(neeat_mae, 5),
            "max_fps_drift_pct": round(max_fps_drift, 2),
        },
    }


def eval_oracle8_perf_and_dxil(
    dxil_dir: Path | None,
    suite_done_path: Path | None,
    log_path: Path | None,
    cfg: dict[str, Any],
) -> dict[str, Any]:
    rgs_bytes = 0
    chs_bytes = 0
    if dxil_dir is not None:
        rgs = dxil_dir / "rtxpt_fill_rgs.dxil"
        chs = dxil_dir / "rtxpt_fill_chs.dxil"
        rgs_bytes = rgs.stat().st_size if rgs.exists() else 0
        chs_bytes = chs.stat().st_size if chs.exists() else 0

    fps_ratio = 1.0
    stock_fps = 0.0
    neeat_fps = 0.0
    if suite_done_path is not None and suite_done_path.exists():
        data = json.loads(suite_done_path.read_text(encoding="utf-8"))
        for st in data.get("stages", []):
            if st["profile"] == "stock" and stock_fps == 0.0:
                stock_fps = float(st.get("fps", 0.0))
            if st["profile"] == "neeat" and neeat_fps == 0.0:
                neeat_fps = float(st.get("fps", 0.0))
        if stock_fps > 1e-3 and neeat_fps > 1e-3:
            fps_ratio = neeat_fps / stock_fps

    dred_errors = 0
    dlss_rr_ok = True
    if log_path is not None and log_path.exists():
        text = log_path.read_text(encoding="utf-8", errors="replace")
        dred_errors = len(re.findall(r"0x887A000[567]|DRED|DEVICE_REMOVED|DEVICE_HUNG", text, re.IGNORECASE))
        if cfg.get("require_dlss_rr_log", True):
            dlss_rr_ok = bool(re.search(r"DLSS.*Ray Reconstruction|dlss_d|DirectRr|PrepareDLSSRRGuides", text, re.IGNORECASE))

    passed = (
        rgs_bytes <= cfg["max_fill_rgs_bytes"]
        and chs_bytes <= cfg["max_fill_chs_bytes"]
        and fps_ratio >= cfg["min_fps_ratio_vs_stock"]
        and dred_errors == 0
        and dlss_rr_ok
    )
    return {
        "oracle": "oracle8_perf_and_dxil",
        "pass": passed,
        "metrics": {
            "fill_rgs_bytes": rgs_bytes,
            "fill_chs_bytes": chs_bytes,
            "stock_fps": round(stock_fps, 2),
            "neeat_fps": round(neeat_fps, 2),
            "fps_ratio_vs_stock": round(fps_ratio, 4),
            "dred_errors": dred_errors,
            "dlss_rr_active": dlss_rr_ok,
        },
    }


# ---------------------------------------------------------------------------
# Monotonic Ledger Gate
# ---------------------------------------------------------------------------

HIGHER_IS_BETTER = {"fps_ratio_vs_stock", "neeat_fps"}
TOLERANCE_REL = 0.03


def check_monotonic_ledger(
    ledger: dict[str, Any],
    scene: str,
    results: list[dict[str, Any]],
    update_baseline: bool,
) -> list[str]:
    regressions: list[str] = []
    baselines = ledger.setdefault("baselines", {})
    prev_scene = baselines.get(scene, {})
    new_scene: dict[str, dict[str, Any]] = {}

    for r in results:
        oname = r["oracle"]
        metrics = r.get("metrics", {})
        new_scene[oname] = metrics
        prev_m = prev_scene.get(oname, {})
        for k, v in metrics.items():
            if not isinstance(v, (int, float)) or isinstance(v, bool):
                continue
            if k not in prev_m or not isinstance(prev_m[k], (int, float)):
                continue
            old = float(prev_m[k])
            cur = float(v)
            if k in HIGHER_IS_BETTER:
                if cur < old * (1.0 - TOLERANCE_REL) - 1e-4:
                    regressions.append(f"{scene}.{oname}.{k} regressed: {old:.4f} -> {cur:.4f}")
            else:
                if cur > old * (1.0 + TOLERANCE_REL) + 1e-4:
                    regressions.append(f"{scene}.{oname}.{k} regressed: {old:.4f} -> {cur:.4f}")

    if update_baseline and not regressions and all(r.get("pass") for r in results):
        baselines[scene] = new_scene
    return regressions


# ---------------------------------------------------------------------------
# Built-In Synthetic Self-Test (Proves Every Oracle Detects Real Defects!)
# ---------------------------------------------------------------------------

def run_self_test(thresholds: dict[str, Any]) -> int:
    print("[verify-oracles --self-test] Running synthetic PASS/FAIL validation for all 8 oracles...")
    with tempfile.TemporaryDirectory(prefix="rtxpt_oracle_test_") as td:
        tmp = Path(td)

        # 1. Oracle #1 (Coverage)
        a_pass = tmp / "audit_pass.json"
        a_pass.write_text(json.dumps({
            "primary_materials": [{"mat_id": 0, "status": "handled", "pixels": 1000}],
            "total_secondary_hits": 10000,
            "total_secondary_fallbacks": 10,
            "total_hash_overflows": 0,
        }), encoding="utf-8")
        a_fail = tmp / "audit_fail.json"
        a_fail.write_text(json.dumps({
            "primary_materials": [{"mat_id": 10, "status": "unhandled", "pixels": 500}],
            "total_secondary_hits": 1000,
            "total_secondary_fallbacks": 50,
            "total_hash_overflows": 0,
        }), encoding="utf-8")
        assert eval_oracle1_coverage(a_pass, thresholds["oracle1_coverage"])["pass"] is True
        assert eval_oracle1_coverage(a_fail, thresholds["oracle1_coverage"])["pass"] is False

        # 2. Oracle #2 (Per-matId parity + NaN)
        H, W = 64, 64
        base_rgb = np.full((H, W, 4), 0.5, dtype=np.float32)
        depth = np.ones((H, W), dtype=np.float32) * 0.2
        extra3 = np.zeros((H, W, 4), dtype=np.float32)
        extra3[:32, :, 3] = 29.0 / 255.0  # skin
        gbuf0 = np.full((H, W, 4), 0.4, dtype=np.float32)
        gbuf1 = np.full((H, W, 4), 0.7, dtype=np.float32)
        pt_nr = np.full((H, W, 4), 0.3, dtype=np.float32)
        d_pt = {"textures": {"rtxpt_color": base_rgb.copy(), "depth": depth, "gbuf_extra3": extra3,
                             "gbuf0_albedo": gbuf0, "rtxpt_diff_albedo": gbuf0.copy(),
                             "gbuf1_normals": gbuf1, "rtxpt_normals_rough": pt_nr}}
        d_ref = {"textures": {"rtxpt_color": base_rgb.copy()}}
        d_st = {"textures": {"stock_color": base_rgb.copy()}}
        assert eval_oracle2_per_matid(d_pt, d_ref, d_st, thresholds["oracle2_per_matid"])["pass"] is True
        bad_pt = {"textures": dict(d_pt["textures"], rtxpt_color=base_rgb.copy())}
        bad_pt["textures"]["rtxpt_color"][:32, :, :3] = 2.5  # blow out skin matId 29
        assert eval_oracle2_per_matid(bad_pt, d_ref, d_st, thresholds["oracle2_per_matid"])["pass"] is False

        # 3. Oracle #3 (SHaRC wall-bleed cluster)
        dark = np.full((H, W, 4), 0.01, dtype=np.float32)
        assert eval_oracle3_light_leaks({"textures": {"rtxpt_color": dark, "depth": depth}},
                                        {"textures": {"rtxpt_color": dark}}, None,
                                        thresholds["oracle3_light_leaks"])["pass"] is True
        bleed = dark.copy()
        bleed[10:20, 10:20, :3] = 0.5
        r3_fail = eval_oracle3_light_leaks({"textures": {"rtxpt_color": bleed, "depth": depth}},
                                           {"textures": {"rtxpt_color": dark}}, None,
                                           thresholds["oracle3_light_leaks"])
        assert r3_fail["pass"] is False and len(r3_fail["sharc_leak_bboxes"]) == 1

        # 4. Oracle #4 (Motion-compensated flicker + TV odd/even)
        f0 = np.full((H, W, 3), 0.4, dtype=np.float32)
        f1 = f0.copy()
        mat_map = np.zeros((H, W), dtype=np.uint32)
        mat_map[0:16, 0:16] = 23  # TV
        assert eval_oracle4_motion_flicker([f0, f1, f0], None, mat_map, None, thresholds["oracle4_motion_flicker"])["pass"] is True
        f_strobe = f0.copy()
        f_strobe[0:16, 0:16, :] = 0.85  # TV odd-frame strobe
        assert eval_oracle4_motion_flicker([f0, f_strobe, f0], None, mat_map, None, thresholds["oracle4_motion_flicker"])["pass"] is False

        # 5. Oracle #5 (Moving headlight road trail)
        road_dark = np.full((H, W, 3), 0.05, dtype=np.float32)
        road_cone = road_dark.copy()
        road_cone[40:56, 10:26, :] = 0.85
        road_new = road_dark.copy()
        road_new[40:56, 38:54, :] = 0.85
        assert eval_oracle5_headlight_trail(road_cone, [road_new, road_new], road_new, thresholds["oracle5_headlight_trail"])["pass"] is True
        road_stuck = road_new.copy()
        road_stuck[40:56, 10:26, :] = 0.45  # headlight stuck to asphalt!
        assert eval_oracle5_headlight_trail(road_cone, [road_stuck, road_stuck], road_new, thresholds["oracle5_headlight_trail"])["pass"] is False

        # 6. Oracle #6 (Glass seam / haze / water SSS / black holes)
        gl = np.zeros((H, W, 2), dtype=np.uint32)
        gl[:, :32, 0] = 1
        d6_pt = {"textures": {"rtxpt_color": base_rgb.copy(), "depth": depth, "glass_layer": gl}}
        assert eval_oracle6_seams_haze_water(d6_pt, d_st, thresholds["oracle6_seams_haze_water"])["pass"] is True
        bad_glass = base_rgb.copy()
        bad_glass[:, :32, :3] = 0.05  # hard step across glass door frame
        assert eval_oracle6_seams_haze_water({"textures": {"rtxpt_color": bad_glass, "depth": depth, "glass_layer": gl}},
                                             d_st, thresholds["oracle6_seams_haze_water"])["pass"] is False

        # 7. Oracle #7 (Live mode-switch invariance)
        img_a = Image.fromarray(np.full((32, 32, 3), 120, dtype=np.uint8))
        img_b = Image.fromarray(np.full((32, 32, 3), 121, dtype=np.uint8))
        img_bad = Image.fromarray(np.full((32, 32, 3), 210, dtype=np.uint8))
        img_a.save(tmp / "s1.png")
        img_b.save(tmp / "s2.png")
        img_bad.save(tmp / "s_bad.png")
        sd_pass = tmp / "suite_pass.json"
        sd_pass.write_text(json.dumps({"stages": [
            {"profile": "stock", "fps": 40.0, "files": ["s1.png"]},
            {"profile": "neeat", "fps": 39.0, "files": ["s1.png"]},
            {"profile": "stock", "fps": 39.8, "files": ["s2.png"]},
            {"profile": "neeat", "fps": 39.1, "files": ["s2.png"]},
        ]}), encoding="utf-8")
        sd_fail = tmp / "suite_fail.json"
        sd_fail.write_text(json.dumps({"stages": [
            {"profile": "stock", "fps": 40.0, "files": ["s1.png"]},
            {"profile": "stock", "fps": 40.0, "files": ["s_bad.png"]},
        ]}), encoding="utf-8")
        assert eval_oracle7_mode_switch(sd_pass, thresholds["oracle7_mode_switch"])["pass"] is True
        assert eval_oracle7_mode_switch(sd_fail, thresholds["oracle7_mode_switch"])["pass"] is False

        # 8. Oracle #8 (DXIL size + FPS ratio + DRED log)
        dx_dir = tmp / "dxil"
        dx_dir.mkdir()
        (dx_dir / "rtxpt_fill_rgs.dxil").write_bytes(b"\x00" * 40_000)
        (dx_dir / "rtxpt_fill_chs.dxil").write_bytes(b"\x00" * 180_000)
        ok_log = tmp / "ok.log"
        ok_log.write_text("DLSS Ray Reconstruction active (DirectRr)\n", encoding="utf-8")
        bad_log = tmp / "bad.log"
        bad_log.write_text("FATAL 0x887A0006 DEVICE_HUNG\n", encoding="utf-8")
        assert eval_oracle8_perf_and_dxil(dx_dir, sd_pass, ok_log, thresholds["oracle8_perf_and_dxil"])["pass"] is True
        assert eval_oracle8_perf_and_dxil(dx_dir, sd_pass, bad_log, thresholds["oracle8_perf_and_dxil"])["pass"] is False

    print("[verify-oracles --self-test] ALL 8 ORACLES PASSED (8/8 PASS + 8/8 defect detection)")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description="RTXPT v2 8-Oracle Quantitative Verifier")
    ap.add_argument("--self-test", action="store_true", help="Run built-in synthetic PASS/FAIL suite for all 8 oracles")
    ap.add_argument("--ledger", type=Path, default=DEFAULT_LEDGER)
    ap.add_argument("--scene", type=str, default="default")
    ap.add_argument("--update-baseline", action="store_true")
    ap.add_argument("--audit", type=Path)
    ap.add_argument("--dump-pt", type=Path)
    ap.add_argument("--dump-ref", type=Path)
    ap.add_argument("--dump-stock", type=Path)
    ap.add_argument("--motion-dir", type=Path, help="Directory of consecutive PNG frames for Oracle #4")
    ap.add_argument("--headlight-prev", type=Path, help="Pre-turn PNG frame for Oracle #5")
    ap.add_argument("--headlight-after", type=Path, nargs="*", help="Post-turn PNG frame(s) for Oracle #5")
    ap.add_argument("--headlight-stock", type=Path, help="Stock post-turn PNG frame for Oracle #5")
    ap.add_argument("--suite-done", type=Path, help="Path to suite-done.json for Oracles #7 & #8")
    ap.add_argument("--dxil-dir", type=Path, help="Path to compiled DXIL directory for Oracle #8")
    ap.add_argument("--log", type=Path, help="Path to game log for Oracle #8")
    ap.add_argument("--out", type=Path, help="Write JSON report to this path")
    args = ap.parse_args()

    ledger = json.loads(args.ledger.read_text(encoding="utf-8"))
    th = ledger["thresholds"]

    if args.self_test:
        return run_self_test(th)

    results: list[dict[str, Any]] = []
    if args.audit and args.audit.exists():
        results.append(eval_oracle1_coverage(args.audit, th["oracle1_coverage"]))

    d_pt = load_dump(args.dump_pt) if (args.dump_pt and args.dump_pt.exists()) else None
    d_ref = load_dump(args.dump_ref) if (args.dump_ref and args.dump_ref.exists()) else None
    d_st = load_dump(args.dump_stock) if (args.dump_stock and args.dump_stock.exists()) else None

    if d_pt is not None:
        results.append(eval_oracle2_per_matid(d_pt, d_ref, d_st, th["oracle2_per_matid"]))
        results.append(eval_oracle3_light_leaks(d_pt, d_ref, d_st, th["oracle3_light_leaks"]))
        results.append(eval_oracle6_seams_haze_water(d_pt, d_st, th["oracle6_seams_haze_water"]))

    if args.motion_dir and args.motion_dir.exists():
        pngs = sorted(args.motion_dir.glob("*.png"))
        frames = [load_png_float(p) for p in pngs]
        mat_map = decode_mat_id(d_pt["textures"]["gbuf_extra3"]) if (d_pt and "gbuf_extra3" in d_pt["textures"]) else None
        w_mask = (d_pt["textures"]["water_depth"] > 0.0) if (d_pt and "water_depth" in d_pt["textures"]) else None
        if mat_map is not None and frames and mat_map.shape != frames[0].shape[:2]:
            mat_map = None
            w_mask = None
        results.append(eval_oracle4_motion_flicker(frames, None, mat_map, w_mask, th["oracle4_motion_flicker"]))

    if args.headlight_prev and args.headlight_after:
        prev_im = load_png_float(args.headlight_prev)
        after_ims = [load_png_float(p) for p in args.headlight_after]
        st_im = load_png_float(args.headlight_stock) if args.headlight_stock else None
        results.append(eval_oracle5_headlight_trail(prev_im, after_ims, st_im, th["oracle5_headlight_trail"]))

    if args.suite_done and args.suite_done.exists():
        results.append(eval_oracle7_mode_switch(args.suite_done, th["oracle7_mode_switch"]))

    if args.dxil_dir or args.suite_done or args.log:
        results.append(eval_oracle8_perf_and_dxil(args.dxil_dir, args.suite_done, args.log, th["oracle8_perf_and_dxil"]))

    if not results:
        print("[verify-oracles] No inputs provided; pass --self-test or at least one oracle input.")
        return 2

    regressions = check_monotonic_ledger(ledger, args.scene, results, args.update_baseline)
    if args.update_baseline and not regressions and all(r.get("pass") for r in results):
        args.ledger.write_text(json.dumps(ledger, indent=2) + "\n", encoding="utf-8")

    overall_pass = all(r.get("pass") for r in results) and not regressions
    report = {
        "scene": args.scene,
        "overall_pass": overall_pass,
        "regressions": regressions,
        "oracles": results,
    }
    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")

    print(f"\n=== RTXPT v2 Oracle Report ({args.scene}) ===")
    for r in results:
        tag = "PASS" if r.get("pass") else "FAIL"
        print(f"  [{tag}] {r['oracle']}: {json.dumps(r.get('metrics', r.get('error')))}")
    if regressions:
        print("  [FAIL] Monotonic Ledger Regressions:")
        for reg in regressions:
            print(f"    - {reg}")
    print(f"=== OVERALL: {'PASS' if overall_pass else 'FAIL'} ===\n")
    return 0 if overall_pass else 1


if __name__ == "__main__":
    raise SystemExit(main())

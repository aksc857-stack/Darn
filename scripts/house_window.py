import json
import math
import os
import re

os.environ["OPENBLAS_NUM_THREADS"] = "1"
os.environ["OMP_NUM_THREADS"] = "1"
if os.name == "nt":
    import ctypes

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    kernel.GetCurrentProcess.restype = ctypes.c_void_p
    process = ctypes.c_void_p(kernel.GetCurrentProcess())
    current_mask = ctypes.c_size_t()
    system_mask = ctypes.c_size_t()
    if not kernel.GetProcessAffinityMask(process, ctypes.byref(current_mask), ctypes.byref(system_mask)):
        raise ctypes.WinError(ctypes.get_last_error())
    if not kernel.SetProcessAffinityMask(process, ctypes.c_size_t(current_mask.value & 0xFFFFF)):
        raise ctypes.WinError(ctypes.get_last_error())

import numpy as np


START = re.compile(r"sequence capture started frame=(\d+) count=(\d+) base=\[1920, 1080\] roi=\[([\d, ]+)\]")
FRAME = re.compile(
    r"sequence frame id=(\d+) rr=(true|false) reset=(true|false).*pre_exposure=([^ ]+)"
    r".* position=Some\(\[([^\]]+)\]\) forward=Some\(\[([^\]]+)\]\)"
)
WINDOW = (1608, 220, 204, 348)
Y_BAND = (252, 367)
WINDOW_YAW = (93.3, 95.35)


def load_run(path, allow_gaps=False):
    replay = json.loads((path / "camera.tape.done").read_text(encoding="utf-8-sig"))
    if replay["samples"] < 5 or not 4 <= abs(replay["sweep"]) <= 8:
        raise ValueError(f"{path.name}: the controlled sweep must cover four to eight degrees")
    capture = None
    poses = {}
    with (path / "stderr.txt").open(encoding="utf-8", errors="replace") as log:
        for line in log:
            if "Ray Reconstruction sequence" in line:
                start = START.search(line)
                frame = FRAME.search(line)
                if start:
                    if capture is not None:
                        raise ValueError(f"{path.name}: use one capture per run")
                    capture = start
                if frame:
                    index, mode, reset, exposure, position, forward = frame.groups()
                    poses[int(index)] = (mode, reset, float(exposure), [float(v) for v in position.split(",")],
                                         [float(v) for v in forward.split(",")][:3])
    if capture is None:
        raise ValueError(f"{path.name}: missing 1920 by 1080 sequence")
    first, count = (int(capture[i]) for i in (1, 2))
    origin_x, origin_y, width, height = (int(v) for v in capture[3].split(","))
    if not (origin_x <= WINDOW[0] and origin_y <= WINDOW[1]
            and origin_x + width >= WINDOW[0] + WINDOW[2] and origin_y + height >= WINDOW[1] + WINDOW[3]):
        raise ValueError(f"{path.name}: capture does not cover the house window crop")
    cameras = {}
    previous = None
    for index in range(first, first + count):
        state = poses.get(index)
        if state is None or not math.isfinite(state[2]) or state[2] <= 0:
            if allow_gaps:
                previous = None
                continue
            raise ValueError(f"{path.name}: missing pose, reset or exposure error at frame {index}")
        mode, reset, exposure, position, forward = state
        if not all(math.isfinite(v) for v in position + forward) or math.hypot(*forward) < 0.99:
            if allow_gaps:
                previous = None
                continue
            raise ValueError(f"{path.name}: invalid camera pose at frame {index}")
        yaw = math.degrees(math.atan2(forward[1], forward[0]))
        if reset != "false":
            if allow_gaps:
                previous = yaw
                continue
            raise ValueError(f"{path.name}: missing pose, reset or exposure error at frame {index}")
        cameras[index] = (exposure, position, forward, yaw, abs(yaw - previous) if previous is not None else 0)
        previous = yaw
    modes = {poses[index][0] for index in cameras}
    if not cameras or len(modes) != 1 and not allow_gaps:
        raise ValueError(f"{path.name}: upscaler mode changes in the capture")
    mode = "RR" if modes == {"true"} else "SR" if modes == {"false"} else "mixed"
    return path, mode, (origin_x, origin_y, width, height), cameras


def pose_delta(a, b):
    _, xyz_a, forward_a, _, _ = a
    _, xyz_b, forward_b, _, _ = b
    cosine = sum(x * y for x, y in zip(forward_a, forward_b)) / (math.hypot(*forward_a) * math.hypot(*forward_b))
    return math.degrees(math.acos(max(-1, min(1, cosine)))), math.dist(xyz_a, xyz_b)


def pixels(run, frame, rectangle, stage="output"):
    path, _, (x0, y0, width, height), cameras = run
    x, y, w, h = rectangle
    if x < 2 * x0 or y < 2 * y0 or x + w > 2 * (x0 + width) or y + h > 2 * (y0 + height):
        raise ValueError(f"{path.name}: native pixel crop leaves the sequence")
    scale = 2 if stage == "output" else 1
    width, height = width * scale, height * scale
    raw = path / "frames" / f"sequence-{frame:08}-{stage}-{width}x{height}.rgba16f"
    if raw.stat().st_size != width * height * 8:
        raise ValueError(f"{path.name}: invalid {stage} size at frame {frame}")
    view = np.memmap(raw, dtype="<f2", mode="r", shape=(height, width, 4))
    divisor = 2 // scale
    x, y, w, h = (x - 2 * x0) // divisor, (y - 2 * y0) // divisor, w // divisor, h // divisor
    color = view[y:y + h, x:x + w, :3].astype(np.float32) / cameras[frame][0]
    if not np.isfinite(color).all():
        raise ValueError(f"{path.name}: nonfinite native output at frame {frame}")
    return color


def half_width(profile, origin):
    index = int(profile.argmax())
    values = profile - np.percentile(profile, 10)
    if values[index] < 0.006:
        return None
    half = values[index] / 2
    left = right = index
    while left > 0 and values[left - 1] >= half:
        left -= 1
    while right + 1 < len(values) and values[right + 1] >= half:
        right += 1
    if left == 0 or right + 1 == len(values):
        return None
    a = left - 1 + (half - values[left - 1]) / (values[left] - values[left - 1])
    b = right + (values[right] - half) / (values[right] - values[right + 1])
    return float(b - a), float(origin + (a + b) / 2)


def window_feature_centers(yaw):
    return round(3284 + 55 * (yaw - 93.45)), round(3490 + 34 * (yaw - 93.45))


def features(run, frame, pole, mullion):
    x1, x2 = pole - 28, mullion - 9
    y = 2 * Y_BAND[0]
    h = 2 * (Y_BAND[1] - Y_BAND[0])
    glass = pixels(run, frame, (x1, y, 56, h))
    chroma = np.maximum(0, glass[..., 0] - glass[..., 1])
    samples = [half_width(profile, x1) for profile in np.median(chroma.reshape(23, 10, -1), axis=1)]
    samples = np.array([profile for profile in samples if profile is not None])
    if len(samples) < 15 or np.percentile(samples[:, 1], 90) - np.percentile(samples[:, 1], 10) > 16:
        return None
    width, center = np.median(samples, axis=0)
    wood = pixels(run, frame, (x2, y, 18, h)) @ np.array([0.2126, 0.7152, 0.0722], dtype=np.float32)
    edge = half_width(np.abs(np.diff(np.median(wood, axis=0))), x2)
    if edge is None or not 6 <= width <= 45 or not 0.5 <= edge[0] <= 3.5:
        return None
    input_pixels = pixels(run, frame, (x1, y, 56, h), "input")
    input_chroma = np.maximum(0, input_pixels[..., 0] - input_pixels[..., 1])
    input_samples = [half_width(profile, x1 // 2) for profile in np.median(input_chroma.reshape(23, 5, -1), axis=1)]
    input_samples = [profile for profile in input_samples if profile is not None]
    if len(input_samples) < 15:
        return None
    input_width, input_center = np.median(input_samples, axis=0) * 2
    return {"pole_width": float(width), "pole_center": float(center), "pole_input_width": input_width,
            "pole_input_center": float(input_center), "pole_broadening": float(width - input_width),
            "pole_center_shift": float(center - input_center),
            "mullion_width": edge[0],
            "mullion_center": edge[1], "pole_roi": [x1, y, 56, h], "mullion_roi": [x2, y, 18, h]}

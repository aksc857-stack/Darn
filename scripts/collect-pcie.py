"""Read NVIDIA PCIe traffic while one benchmark process is alive (Windows)."""
import argparse
import csv
import ctypes as c
import datetime as dt
import time
from pathlib import Path


def collect(pid, output, interval):
    kernel = c.WinDLL("kernel32", use_last_error=True)
    kernel.OpenProcess.argtypes = [c.c_uint32, c.c_int, c.c_uint32]
    kernel.OpenProcess.restype = c.c_void_p
    kernel.WaitForSingleObject.argtypes = [c.c_void_p, c.c_uint32]
    kernel.WaitForSingleObject.restype = c.c_uint32
    kernel.CloseHandle.argtypes = [c.c_void_p]
    process = kernel.OpenProcess(0x100000, False, pid)  # SYNCHRONIZE only
    if not process:
        raise c.WinError(c.get_last_error())
    nvml = c.CDLL("nvml.dll")
    initialized = False
    try:
        code = nvml.nvmlInit_v2()
        if code:
            raise RuntimeError(f"nvmlInit: {code}")
        initialized = True
        nvml.nvmlDeviceGetHandleByIndex_v2.argtypes = [c.c_uint, c.POINTER(c.c_void_p)]
        device = c.c_void_p()
        code = nvml.nvmlDeviceGetHandleByIndex_v2(0, c.byref(device))
        if code:
            raise RuntimeError(f"NVML device: {code}")
        nvml.nvmlDeviceGetPcieThroughput.argtypes = [c.c_void_p, c.c_uint, c.POINTER(c.c_uint)]
        began = time.perf_counter()
        with output.open("x", newline="", encoding="utf-8") as f:
            writer = csv.writer(f)
            writer.writerow(["utc", "elapsed_s", "gpu_tx_kB_s", "gpu_rx_kB_s"])
            while kernel.WaitForSingleObject(process, 0) == 258:  # WAIT_TIMEOUT
                sampled = time.perf_counter()
                rates = []
                for counter in (0, 1):
                    value = c.c_uint()
                    code = nvml.nvmlDeviceGetPcieThroughput(device, counter, c.byref(value))
                    if code:
                        raise RuntimeError(f"NVML PCIe counter {counter}: {code}")
                    rates.append(value.value)
                writer.writerow([dt.datetime.now(dt.timezone.utc).isoformat(), f"{sampled-began:.6f}", *rates])
                # The benchmark's owned job ends at its hard deadline; retain
                # the last samples even if process teardown skips this finally.
                f.flush()
                time.sleep(max(0, interval - (time.perf_counter() - sampled)))
    finally:
        if initialized:
            nvml.nvmlShutdown()
        kernel.CloseHandle(process)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pid", required=True, type=int)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--interval", type=float, default=0.02)
    args = parser.parse_args()
    collect(args.pid, args.out, max(0.005, min(1.0, args.interval)))

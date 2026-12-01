"""Run-level failures invalidate performance comparisons, including pre-fault averages."""

def failures(manifest):
    reasons = []
    for field in ("result_invalid", "gpu_fault", "runner_error", "checkpoint_invalid",
                  "termination_pending", "stopped_for_commit_pressure", "ended_early"):
        if manifest.get(field):
            reasons.append(f"{field}: {manifest[field]}")
    reason = manifest.get("watchdog_reason")
    if reason and reason != "duration_limit":
        reasons.append(f"watchdog: {reason}")
    code = manifest.get("exit_code")
    if code not in (None, 0) and not manifest.get("stopped_at_limit"):
        reasons.append(f"abnormal exit: {code}")
    return reasons

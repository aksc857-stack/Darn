"""Synthetic checks for the measurements reported by analyze-benchmark.py."""
import importlib.util
import json
import tempfile
import sys
import unittest
from pathlib import Path

sys.dont_write_bytecode = True

spec = importlib.util.spec_from_file_location("analyze", Path(__file__).with_name("analyze-benchmark.py"))
analyze = importlib.util.module_from_spec(spec)
spec.loader.exec_module(analyze)


class SummaryTests(unittest.TestCase):
    def test_error_switch_name_is_not_an_error_log_level(self):
        note = "2026-01-01T00:00:10Z INFO host: D3D12 stops on errors (DARNER_D3D12_ERROR_BREAK)"
        error = "2026-01-01T00:00:11Z ERROR streamline: present bookkeeping missing"
        result = self.run_summary([note, error])
        self.assertEqual(result["errors"], [error])

    def run_summary(self, lines, after=0, before=100, **manifest):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            (root / "run.json").write_text(json.dumps({"started": "2026-01-01T00:00:00Z", **manifest}))
            (root / "logs").mkdir()
            (root / "logs" / "test.log").write_text("\n".join(lines))
            return analyze.summarize(root, after, before)

    @staticmethod
    def host(second, fps, draws):
        return f"2026-01-01T00:00:{second:02d}Z INFO host: {fps} fps, 40.0 ms/frame (12.0 preparing: copies 2 ms; 20.0 on the GPU; 3.0 copying back 1 MB), {draws} draws/frame, dropped 2 without a host pipeline (0 being made)"

    def test_menu_samples_do_not_raise_world_fps(self):
        result = self.run_summary([self.host(10, 700, 8), self.host(20, 25, 6000)])
        self.assertEqual(result["host_samples"], 2)
        self.assertEqual(result["world_samples"], 1)
        self.assertEqual(result["fps_median"], 25)

    def test_updated_host_log_and_invalid_checkpoint_are_reported(self):
        line = self.host(20, 25, 6000).replace("without a host pipeline", "draws or dispatches")
        result = self.run_summary([line], after=15, checkpoint="scene.pose", checkpoint_settled_seconds=10)
        self.assertEqual(result["fps_median"], 25)
        self.assertTrue(result["valid_checkpoint_window"])
        for fields in ({"checkpoint_invalid":"lost view"}, {"checkpoint_settled_seconds":18}):
            info = {"checkpoint":"scene.pose", "checkpoint_settled_seconds":10, **fields}
            result = self.run_summary([line], after=15, **info)
            self.assertFalse(result["valid_checkpoint_window"])

    def test_driver_failure_and_watchdog_stops_are_not_accepted_as_benchmarks(self):
        line = self.host(20, 25, 6000)
        for fields in ({"gpu_fault":{"id":153}}, {"runner_error":"probe timeout"},
                       {"watchdog_reason":"render_stalled"}, {"termination_pending":True},
                       {"exit_code":-1}, {"result_invalid":True}):
            result = self.run_summary([line], **fields)
            self.assertFalse(result["valid_run"])
            self.assertTrue(result["run_failures"])
        result = self.run_summary([line], exit_code=1, stopped_at_limit=True, watchdog_reason="duration_limit")
        self.assertTrue(result["valid_run"], "an intentional deadline stop differs from a fault")

    def test_window_boundaries_exclude_warmup(self):
        result = self.run_summary([self.host(10, 2, 6000), self.host(20, 25, 6000), self.host(30, 10, 6000)], 20, 30)
        self.assertEqual(result["fps_median"], 25)
        self.assertEqual(result["host_samples"], 1)

    def test_framegen_enabled_does_not_imply_twice_the_rendered_rate(self):
        lines = [self.host(20, 20, 6000)]
        for second in (19, 20, 21):
            lines.append(f"2026-01-01T00:00:{second}Z INFO DLSS Frame Generation: 20 presents with it on, 0 off, 20 frames shown by it (status 0x0)")
        result = self.run_summary(lines, after=20, before=22)
        self.assertEqual(result["fps_median"], 20)
        self.assertEqual(result["framegen_sdk_shown_fps"], 20)
        self.assertEqual(result["framegen_sdk_present_multiplier"], 1)
        self.assertEqual(result["framegen_windows"], 1, "exclude the interval that straddles warmup")

    def test_stalls_are_weighted_by_frames_not_windows(self):
        result = self.run_summary([
            "2026-01-01T00:00:20Z INFO frame times: 10 frames, median 90.0 ms, p95 100.0, p99 110.0, longest 110.0; 10 over 50 ms, 1 over 100 ms",
            "2026-01-01T00:00:21Z INFO frame times: 30 frames, median 30.0 ms, p95 40.0, p99 45.0, longest 45.0; 0 over 50 ms, 0 over 100 ms",
        ])
        self.assertEqual(result["over50_percent"], 25)
        self.assertEqual(result["over100_percent"], 2.5)
        self.assertEqual(result["longest_ms"], 110)
        self.assertEqual(result["window_p95_ms_median"], 70)
        self.assertNotIn("fps_median", result)


if __name__ == "__main__":
    unittest.main()

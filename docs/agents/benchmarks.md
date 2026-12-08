# Benchmarks, for agents

Read this before you measure in the game or post a benchmark or A/B result. The rule is in [AGENTS.md](../../AGENTS.md),
"Benchmarks": every game benchmark and A/B result (on an issue, a pull request or a ROADMAP task) is measured with the
bench kit in `tools/bench-kit/` ([its README](../../tools/bench-kit/README.md)).

- **What it does.** One command flies the same city route every run and records every frame.
- **What it gives.** A scorecard for the whole flight and each part (fps, frame times, where the time went, memory), `bench-report.py`'s per-frame report (median and slowest-tenth fps, p95/p99 frame times, texture lag) and one row per part in `results\results2.csv`.
- **The same save.** The kit ships the fixed save, `tools/bench-kit/save/bench-base` (the owner's, by the owner's decision of 2026-12-06): every run starts from it, so everyone's numbers start from the same place. Don't replace it; a task that needs another spot uses `-Base <folder>` and says so with the results (the kit's `save/README.md`). Records and pictures stay on your PC (Rule #1).
- **Like with like.** An A/B is two builds or two settings on the same PC, save and settings, each side run at least twice, counting from the second run of a new exe. Numbers from other setups or tools (another PC or save, `scripts/bench.ps1`, `-InGame` against the default flight) are not compared with the kit's.
- **The settings for ROADMAP tasks.** In `kit-config.json`, `"Res": "1440"` and `"Dlss": "off"`; ray tracing on in the F1 menu (it is saved in `darner-settings.txt`, which bench runs use too). Keep every other F1 choice the same on both sides and say what they were.

## Step by step, from a closed title

1. `git pull`, then copy the kit out of the repository (`robocopy tools\bench-kit C:\bench\darner-bench-kit /E`; it refuses to run inside it). Copying again refreshes the kit and the save and keeps your config and results. Fill in `kit-config.json` the first time.
2. Build side A (usually `main`) with `cargo build --release --locked -p darner --features bench-remote`. Without the feature the camera never flies and the scorecard is empty.
3. Run `powershell -ExecutionPolicy Bypass -File C:\bench\darner-bench-kit\tools\bench.ps1 -Restart` twice; keep the second run's scorecard and report.
4. Build side B (your branch) the same way, into another folder or after saving side A's numbers, and run it twice too. To keep both builds, set `AltLayerDir` and `AltCacheDir` in `kit-config.json` and run side B with `bench.ps1 -Restart -Build new`; two builds never share one shader cache.
5. Don't touch the mouse, keyboard or controller during a run, and close other programs.

## Reading and posting

- **What counts.** A difference smaller than the noise floor (ROADMAP task T7: the spread of the same run five times) is no difference. Say so rather than calling it faster or slower.
- **What to post** in the pull request or task, per run: the scorecard and the `bench-report.py` output as text, the commit of each side, card and driver, CPU, the settings, and the number of runs.
- **Measured on testers' PCs too.** Staff can approve a pull request for the one-click tester by commenting `testcall-ok <commit>` on it. Testers then build `main` and that commit on their own PCs and run each twice, and Mulder posts the result in #benchmark-results. That adds other cards and CPUs; it doesn't replace your own A/B. A new commit needs a new `testcall-ok`.

<p align="center">
  <img src="docs/darner-logo.png" alt="Darner" width="300">
</p>

<h1 align="center">Xbox Series X|S emulation on Windows</h1>

<p align="center">
  <a href="https://git.gtahub.st/TrustNo1/Darner/releases/latest"><img src="https://img.shields.io/badge/Download%20Darner-39752E?style=for-the-badge" alt="Download Darner"></a>
  <a href="#quick-start"><img src="https://img.shields.io/badge/Quick%20start-29342C?style=for-the-badge" alt="Quick start"></a>
  <a href="#help-test"><img src="https://img.shields.io/badge/Help%20test-29342C?style=for-the-badge" alt="Help test"></a>
  <a href="#report-a-problem"><img src="https://img.shields.io/badge/Report%20a%20problem-29342C?style=for-the-badge" alt="Report a problem"></a>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Platform-Windows%20x64-3F5E43?style=flat-square" alt="Platform: Windows x64">
  <img src="https://img.shields.io/badge/Status-Active%20development-42743B?style=flat-square" alt="Status: Active development">
</p>

## Quick start

1. Download `darner.exe` from the [latest release][releases].
2. Place `darner.exe` in the local directory that contains `game_scarlett_master.exe`.
3. Run `darner.exe`. A new build may spend time compiling shaders. Use **F1 → Tools → Preload Shaders** to prepare them before a test.

**Distribution** · The release download provides the Darner launcher. The [asset policy](docs/asset-policy.md) documents what the project accepts in the repository, including exceptions.

**Documented baseline** · Windows 10 or 11 (x64), AVX2 CPU, 32 GB RAM or more, SSD and a GeForce RTX GPU with recent drivers. Windows 10 may prompt for the Direct3D 12 Agility SDK.

<kbd>F1</kbd> Settings and tools · <kbd>F3</kbd> FPS, frame time, RAM and VRAM

## Release and compatibility

- **Published build** · [v2026.12.03.01][release-notes] adds HDR10 and updates Radeon FSR upscaling. The release notes list the affected GPUs and known issues.
- **Changes on `main`** · The tabbed F1 menu and FSR version readouts in F3 landed after that release. [Compare the release to `main`][compare]
- **GPU coverage** · Native DLSS frame generation starts with RTX 40. Reports on AMD Radeon and Intel Arc are welcome. Stability varies by GPU and driver.
- **Known issues** · Visual artifacts, device hangs and high memory use are still tracked. For ray-tracing device losses, retest with **F1 → Ray Tracing → Off**.

## Help test

1. **Start with the latest release.** Record the release tag or exact commit if testing `main` or a pull request.
2. **Compare the same scene.** Keep hardware, resolution, quality and shader-cache state comparable. Start with frame generation off and change one setting per run.
3. **Record what changed.** Use F3 to capture frame time, FPS and RAM/VRAM usage. If you enable frame generation, distinguish rendered FPS from displayed FPS. Note whether the previous build was better, worse or the same.

## Report a problem

For v2026.12.03.01, use the [release discussion][feedback]. Before opening a new report, check [Troubleshooting](docs/troubleshooting.md) and [existing issues][issues].

- **Build and PC** · Darner release or commit, GPU and VRAM, GPU driver, RAM and Windows build.
- **Reproduction** · Steps, scene, approximate time, what you expected and what happened. Include resolution, texture quality and frame generation mode.
- **Attachments** · Play log and any crash logs from that run.

<details>
<summary><strong>Where to find the logs</strong></summary>

- **Play log** · The startup window prints the path on its `Log:` line. The default folder is `%LOCALAPPDATA%\darner\logs`.
- **Crash logs** · Run `darner.exe config` to find the active `data_dir`. Attach `<title id>\crashes.log` and the matching `<title id>\temp\*.crash.log` when available.

</details>

Check logs for private data and describe visual faults in words. Follow the [contribution guide](CONTRIBUTING.md) and [asset policy](docs/asset-policy.md) when sharing evidence.

## Documentation

- [F1 menu guide][f1] · [DLSS and frame generation](docs/dlss.md) · [Troubleshooting](docs/troubleshooting.md)
- [Build from source][build] · [Architecture](docs/architecture.md) · [Full technical guide][manual]

[Credits](CREDITS.md) · [GPL-3.0-or-later](LICENSE)

[releases]: https://git.gtahub.st/TrustNo1/Darner/releases/latest
[release-notes]: https://git.gtahub.st/TrustNo1/Darner/releases/tag/v2026.12.03.01
[compare]: https://git.gtahub.st/TrustNo1/Darner/compare/v2026.12.03.01...57dea7f2367c4e902b8ef507f90536564b670b04
[feedback]: https://git.gtahub.st/TrustNo1/Darner/issues/100
[issues]: https://git.gtahub.st/TrustNo1/Darner/issues
[manual]: https://git.gtahub.st/TrustNo1/Darner/src/commit/57dea7f2367c4e902b8ef507f90536564b670b04/README.md
[f1]: https://git.gtahub.st/TrustNo1/Darner/src/commit/57dea7f2367c4e902b8ef507f90536564b670b04/README.md#user-content-the-f1-menu-every-setting-explained
[build]: https://git.gtahub.st/TrustNo1/Darner/src/commit/57dea7f2367c4e902b8ef507f90536564b670b04/README.md#user-content-how-to-run-it

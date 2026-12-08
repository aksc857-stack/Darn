# The codebase, for agents

Read this before you change code. The rules every task needs are in [AGENTS.md](../../AGENTS.md); this file has the
detail: how a title runs, where things live, the conventions, the toolchain and the tests. `docs/architecture.md` is
the authoritative overview; read it before any cross-crate change.

Darner is an emulator for Xbox Series X|S games: it runs a title's **own x86-64 executable natively on Windows** (the CPU is not emulated; the console's system and graphics are). The title image is mapped into our process, its console imports are bound to our implementations, its D3D12.X calls become host D3D12, and its RDNA2 shader binaries are translated to PC DXIL. Darner is tuned for NVIDIA RTX cards (DLSS upscaling and frame generation, AMD FSR 3 frame generation for older cards, ray tracing).

## Architecture & Data Flow

```
game executable ─► darner-loader ──► title code runs natively (x86-64)
                   prepare/map/bind        │ imports
                                           ▼
                                      darner-hle ──► host Windows DLLs (HostPolicy)
                                           │ D3D12.X
                                           ▼
                                      darner-gpu ──► host D3D12 (+ Streamline/DLSS, FSR 3)
                                           │ shader bytes at pipeline creation
                                           ▼
                                      darner-shader ◄─► cache_dir (content-addressed)
```

- `darner run --execute` (`fn run` in `apps/darner/src/run.rs`): CPU check → `Config::load` → `streamline::Asked::from_env` → `darner_loader::prepare` (rewrites the PE: clears `FORCE_INTEGRITY`, zeroes the checksum, neuters the TLS callback and import directory) → `load` (map via `LoadLibraryExW`) → `bind_imports` → `write_sites::apply_asked` → crash reporter → `spawn_main`.
- **Import resolution order** (`docs/architecture.md`, "Import resolution"): our `darner-hle` registry wins → host DLL if `HostPolicy` allows it → a DLL the title ships → generated stub (`--unimplemented trap` breaks and aborts, `zero` logs once and returns 0).
- **Console objects are not COM objects.** A "pointer" the title holds is a Rust struct whose first field is a `Table<N>` of raw `extern "system"` fn pointers; `QueryInterface` goes through `object::answer` (`crates/darner-gpu/src/object.rs`). Layouts are `repr(C)` with `const _: () = assert!(size_of::<T>() == N)` checks, and fields the title's inlined code reads stay zero on purpose (`List::put`, `List::reserved`: "all zero, so every inline check fails").
- **Shaders are translated when the title creates a pipeline**, from the bytes it passes, not from files (`docs/architecture.md`). `pipeline.rs` hashes the container (blake3) → `shader_cache` → `darner_shader::emit::translate`. Offline `darner translate`/`warm` only pre-fill the same cache.
- Shader stages: `Container::parse` → `native_programs` (XDAT/XBCH/FSSM, zlib) → `gfx10::decode` → `ir::build` (SSA) → `structure` (removes EXEC: lane masks become per-lane booleans) → `resource::track` (descriptor → root parameter) → `io::raise` → `emit::lower` → DXIL container + optional `dxil.dll` validation.
- Present path (`present_planes` in `crates/darner-gpu/src/host.rs`): `present_planes` → swap chain (FSR-3 / Streamline proxy / plain) → Series-S two-plane compose → `streamline::present_*` → F3 panel and F1 menu drawn onto the back buffer.

## Key Directories

| Path | Purpose |
|---|---|
| `apps/darner` | the `darner` CLI: `run`, `play`, `census`, `inspect`, `translate`, `warm`, `preload`, `replay`, `zip-logs`, `get-*` |
| `crates/darner-core` | `Config`, `logging::init`, `ensure_outside_repo`, `i18n` (UI and `--help` text from `locales/*.json`) |
| `crates/darner-pe` | read-only PE32+/COFF import-library parsing (patching lives in the loader) |
| `crates/darner-loader` | prepare/map/bind/start the title; TLS redirect, threads, crash reporter, Zen 2-only instruction emulation |
| `crates/darner-hle` | console API surface, one module per DLL under `src/modules/` |
| `crates/darner-gpu` | the bulk: object model + command path, and `host*`/`streamline*`/`replay*` runtime |
| `crates/darner-shader` | GFX10 → PC DXIL translator |
| `crates/darner-formats` | texture layouts, BCPack, XMA — **zero dependencies**, platform-level |
| `crates/darner-pipeline` | `Converter` trait + content-addressed `Cache` |
| `crates/darner-game` | the only title-specific crate (build identities, SGD5) |
| `crates/darner-simd` | shared SIMD kernels with a scalar reference each (`DARNER_SIMD=baseline`) |
| `xtask`, `.githooks` | asset policy, git hooks |
| `scripts/`, `*.cmd` | PowerShell/cmd launchers and vendor-SDK fetchers |

## Development Commands

The three gates are in [AGENTS.md](../../AGENTS.md), "Development Commands". Besides them:

```bash
cargo build --release --locked -p darner                           # target\release\darner.exe
cargo build --locked --profile diag -p darner --features diagnostics   # target\diag\darner.exe

cargo xtask policy            # asset policy over the tree
cargo xtask policy --staged   # what the pre-commit hook runs
cargo xtask install-hooks     # git config core.hooksPath .githooks
```

Narrower checks while iterating: `cargo test -p darner-shader --lib`, `cargo test -p darner-gpu`, `cargo clippy -p darner-gpu --all-targets -- -D warnings`.

`cargo build --locked --profile fast -p darner` is the quicker build (no fat LTO) that `scripts\build-darner.ps1` makes unless given `-Build release`.

Running a title: `darner run <exe> --console series-s|series-x --execute`, or the launchers `scripts\build-darner.ps1 -Exe <exe>`, `Play-Darner.cmd` and `PLAY_FRAMEGEN.cmd`.

## Code Conventions & Common Patterns

- **Module docs explain *why*, with evidence.** Nearly every `.rs` file opens with a `//!` essay citing measured runs, dates, hardware, issue numbers and upstream commits (`(upstream 0b35b7f)`, `(From the port source.)`). Keep that voice; `shortcut:` tags mark deliberate simplifications. Spelling leans British in prose (`colour`); `color` is mostly in API identifiers like `Target::Color`.
- **Errors by layer.** Binaries and the pipeline use `anyhow::Result` with `.with_context(|| format!("reading {}", path.display()))`; leaf crates define `thiserror` enums (`PeError`, `PolicyError`, `ShaderError::{NotDxbc, Malformed, Isa, Unsupported}`); HLE and GPU code facing the title return **`HRESULT` `i32`** (`S_OK`, `E_NOTIMPL`) and otherwise `tracing::warn!` and degrade. A fatal GPU loss goes through `host::fail` → `tracing::error!` → `abort()` or the hook given to `on_failure`. Do not `unwrap()` on a title thread; poisoned mutexes are recovered with `.unwrap_or_else(|e| e.into_inner())` (the usual pattern in `darner-gpu`).
- **Logging** is `tracing` only (`info!`/`warn!`/`debug!` with structured fields such as `hr = format_args!("{:#010x}", hr)`); title output goes to `target: "title"`. `darner_core::logging::init` reads `DARNER_LOG`, falling back to `RUST_LOG`; the level is capped at INFO unless the `diagnostics` feature is on (the `CAP` constant in `crates/darner-core/src/logging.rs`).
- **Env switches are the configuration system.** Many distinct `DARNER_*` names exist (count them with `grep -rhoE 'DARNER_[A-Z0-9_]+' crates apps --include='*.rs' | sort -u | wc -l`), most in `darner-gpu`; there is no central registry, only the F1 menu's curated `ITEMS` (`crates/darner-gpu/src/host/menu.rs`), the switch tables in `README.md` and the one in `docs/dlss.md`. Read them through the established helpers, never ad hoc: `toggled!("DARNER_X")` = on unless the value is exactly `"0"`; `asked_for!("DARNER_X")` = on only when `"1"` (the two macros in `crates/darner-gpu/src/switch.rs`). Values are cached in a `OnceLock` and read **once**, so a knob cannot change mid-run except via `DARNER_AB` or the menu items marked `live: true`.
- **No async runtime anywhere.** `std::thread::Builder` with named threads (`darner-relay`, `darner-window`, `darner-heap-sync`, `darner-pipelines-{i}`, `darner-list-{i}`), `Mutex`/`Condvar`/`mpsc`/`OnceLock`/atomics. Async-shaped console APIs are implemented on top of threads: `xasync::pending_with` spawns a thread and completes the `XOVERLAPPED` call it began.
- **No dependency injection**: crates call each other directly (`crates/darner-hle/src/modules/d3d12x.rs` does `use darner_gpu::device;` and calls `device::create`), and process-wide state lives in `static` `OnceLock`/`Mutex`/`RwLock` (`DEVICE`, `RETIRED`, `SHADER_HEAPS`).
- **Unsafe is pervasive and documented**: nearly every `unsafe {` block carries a `// SAFETY:` comment. `unsafe_op_in_unsafe_fn` and `unused_must_use` are **denied** workspace-wide; `undocumented_unsafe_blocks` is allowed only because, as `Cargo.toml` records, a few blocks in the fork's newer GPU code still lack a comment — do not add another.
- **Naming**: crates `darner-*`, files single-word snake_case (`descriptor.rs`, `copystat.rs`); a module with children is either `foo.rs` + `foo/` (`host`, `pipeline`, `streamline`) or `foo/mod.rs` (`replay`, `emit`, `gfx10`, `hle`'s `modules`) — follow the directory you are in; `extern "system"` for Win32-shaped functions and `extern "C"` for CRT ones (`__p___argc`); `SCREAMING_CASE` consts; test functions as snake_case sentences without a `test_` prefix (`loads_binds_and_calls_probe`, `rejects_paths_inside_this_repo`).
- **Adding a console import** (the module doc of `crates/darner-hle/src/modules/mod.rs`): write a `pub extern "system" fn` named exactly like the import, then list it with `hle_export!(Name)` in that module's `exports` in its `module()` function; `HleModule::serves` matches DLL names, with a trailing `*` as a prefix (API sets), and ordinals resolve as `"#42"`. A new module also needs its `pub mod` line and a place in `all()`. `darner census` lists what is still missing; registering nothing is what makes an import fall through to the host, a title DLL, or a stub.

## Important Files

| File | Why it matters |
|---|---|
| `docs/architecture.md` | the authoritative overview; read it before any cross-crate change |
| `docs/asset-policy.md`, `xtask/src/policy.rs` | what may exist in the repo — the policy source is the authority |
| `apps/darner/src/main.rs` | the clap `Command` enum; `--help` text comes from `locales/*.json` (`i18n::text`), or the doc comment where an option has no `help =` |
| `crates/darner-core/src/config.rs` | `Config::load`: env > `darner.toml` (`DARNER_CONFIG`) > defaults |
| `crates/darner-gpu/src/switch.rs` | `toggled!`/`asked_for!`, the only correct way to read a switch |
| `crates/darner-gpu/src/host.rs` | the one host device, queue, window, submission and present path |
| `crates/darner-shader/src/emit/mod.rs` | `translate`, `emit` |
| `crates/darner-gpu/build.rs`, `src/shader_cache.rs` | `DARNER_TRANSLATOR`, the shader cache's key |
| `darner.example.toml` | copy to `darner.toml` (git-ignored); every path must be outside the repo |
| the three gates in AGENTS.md, "Development Commands" | the full definition of "green" (there is no CI; run them yourself) |

## Runtime/Tooling Preferences

- **Rust, pinned.** `rust-toolchain.toml` pins the toolchain with target `x86_64-pc-windows-msvc` and components rustfmt + clippy; `rust-version` in `Cargo.toml` is the declared MSRV. Workspace `resolver = "3"`, `edition = "2024"` — 2024 syntax is in use (`#[unsafe(no_mangle)]`, `unsafe extern`, let-chains).
- **Windows-only in practice.** Nothing fails to compile elsewhere (there is no `compile_error!`), but `cfg(not(windows))` paths are stubs and the gates are only run on Windows. Never claim Linux support from a Windows run; `docs/linux-proton.md` covers cross-building with `cargo xwin` plus Proton.
- **Cargo only; `--locked` everywhere.** Commit `Cargo.lock` with any dependency change. `main` in `crates/darner-gpu/build.rs` hashes the translator's source (comments and test modules left out), its `Cargo.toml`, `rust-toolchain.toml` and the `Cargo.lock` entries `darner-shader` is built from into `DARNER_TRANSLATOR`, so changing any of those clears every user's shader cache.
- **`cargo xtask` is the repo tool** (`.cargo/config.toml` aliases it to `run --quiet --package xtask --`).
- **Vendor SDKs are never in the tree.** `Get-NVIDIA-DLSS.cmd` (Streamline, `nvngx_dlss.dll`, `sl.interposer.dll` → `nvidia-sdk\`), `Get-AMD-FSR.cmd` (FidelityFX → `amd-sdk\`) and `darner get-d3d12` (Agility SDK → `D3D12\` beside the exe) fetch them at run time. They are not needed to build.
- **Line endings**: `*.ps1` and `*.cmd` are CRLF, everything else LF; `*.png` and `*.ico` are binary (`.gitattributes`).

## Testing

- Plain `cargo test` with the built-in harness: no tokio, criterion, proptest or snapshot tooling; mostly inline `#[cfg(test)] mod tests` beside the code, plus sibling `*_tests.rs` files in `crates/darner-shader/src/emit/`, most included as `#[cfg(all(test, windows))] mod valu_tests;`.
- Integration tests live in each crate's `tests/` folder. `crates/darner-loader/tests/load_probe.rs` builds `tests/fixtures/hle-probe` (a `cdylib` standalone crate, excluded from the workspace) by shelling out to `$CARGO` with its own `--target-dir`, because the outer cargo holds the lock on the main one.
- **The suite must pass on a bare runner**: no game data, no GPU, no fixtures. Tests that need real files take paths from env vars and return early when unset; tests needing the adapter return early when `host()` is `None`, WARP ones when `WarpHarness::new()` is `None`. Never add a test that needs a title, and never commit reference data: a golden-style test pins its `(len, hash)` pairs in source (`written_bytes_unchanged` in `crates/darner-shader/src/emit/bitcode.rs`).
- `#[ignore]` means "needs a rig", and the reason is the runbook: `#[ignore = "benchmark"]`, `#[ignore = "a measurement, not a check"]`, `#[ignore = "wants DARNER_RELAY=2 DARNER_RELAY_COPY=1 and a process of its own"]`. Run them as `cargo test --release -p <crate> <name> -- --ignored --nocapture`. The only `[[bench]]` target is `cargo bench -p darner-shader` (`guard_runs`, `harness = false`, not run by CI).
- **Coverage trap**: `cargo test --workspace` never compiles `crates/darner-gpu/tests/replay*.rs` — they are `#![cfg(all(windows, feature = "diagnostics"))]`, and only gate 2 (the `--all-features` clippy step) type-checks them. Use `cargo test -p darner-gpu --features diagnostics` when touching replay.
- Before committing, assume `cargo xtask policy --staged` will run: a new `.bin`, `.png`, `.log` or any file over 1 MiB is refused, as is any long hex/base64 run. Allowed extensions are listed in `ALLOWED_EXTENSIONS` in `xtask/src/policy.rs` and the few waived files in its `EXCEPTIONS`; of data, only `crates/darner-formats/src/bcpack-tables.bin` is accepted, and `docs/asset-policy.md` says nothing else of that kind will be. A violation that lands needs a history rewrite, not a follow-up commit.

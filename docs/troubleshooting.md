# Troubleshooting

The questions asked most often in the issues, with the answers given there.
Before opening a new issue, update to the
[latest release](https://git.gtahub.st/TrustNo1/Darner/releases/latest)
and look for your error below. Many crashes reported on older releases are
already fixed.

This page is for the **Merge** build line (v2026.12.05.01-test on). Entries
carried over from the older builds say so when they have not been checked on
this one.

## Before you report a problem

Attach the logs from the run that went wrong. Without them we can only guess.
The easy way is one zip:

- **In the game**: F1, tab **TOOLS**, then **ZIP LOGS FOR A BUG REPORT**.
- **After a crash**: in the folder with `darner.exe`, type `cmd` into File
  Explorer's address bar and press Enter, then run `darner.exe zip-logs`.

File Explorer opens on `darner-logs-<date>-<time>.zip` in
`%LOCALAPPDATA%\darner\data\reports\`: attach that zip. It holds
`%LOCALAPPDATA%\darner\data\<title id>\crashes.log`, the newest
`*.crash.log` in that folder's `temp\`, the newest `darner-*.log` of the
`logs` folder (the log of a start that failed,
`%LOCALAPPDATA%\darner\data\logs\darner-start-<date>-<time>-<number>.log`) and
a `README.txt` saying what was cut, and nothing else. The user folder in paths is written as `%USERPROFILE%`; the user
name elsewhere in the text is not replaced, so look through the files before
you post them.

This build writes no play log file of its own: what happened during the run is
in the **console window** that opens with the game. Copy its text into your
report as well (or the part around the problem).

Also say:

- which release you used (or which commit, if you built it yourself);
- your GPU, driver version, RAM, and Windows version (10 or 11, and its build;
  the BUILD line of the F3 panel names the Darner build);
- when it happens: right at the start, at the menu, while loading, or in play
  (and where).

Never attach anything from the game's folder.

If your crash is already reported (same error, or the same `+0x...` address
in `crashes.log`), add your logs to that issue rather than opening a new one.
The stops seen most often are listed by address in
[crash-addresses.md](crash-addresses.md).

## Crashes at start

### The window closes at once, or the game crashes at the start

On the first test builds of this line there were two causes, below: the
replacement shaders and Microsoft's Direct3D 12 runtime. The console window
closes with the start, so look at the log it kept: the start's error is saved
in `%LOCALAPPDATA%\darner\data\logs\darner-start-<date>-<time>-<number>.log`, and
`darner.exe zip-logs` (or F1, TOOLS) packs it. Attach that zip to the issue.

### `Error: no replacement shaders: none of these folders exists: ...\shader-replace`

The full line ends with `(DARNER_SHADER_REPLACE=<folder> names another)`
(`crates/darner-gpu/src/shader_replace.rs:216`). The first test builds needed a
`shader-replace` folder beside `darner.exe`. A build from commit f6f49da4d on
has the replacement shaders inside `darner.exe` and, when no `shader-replace`
folder is found, unpacks them to
`%LOCALAPPDATA%\darner\shader-replace\<build>` (`apps/darner/src/embedded_shaders.rs`),
so the exe alone runs. Update to a build from that commit or later; until then,
put the release's `shader-replace` folder beside `darner.exe`.

### "Microsoft's Direct3D 12 runtime (the D3D12 Agility SDK) is not beside this program yet"

The first start prints this (`apps/darner/src/play.rs:810`) and offers to fetch
the runtime. If it was declined or failed, run `darner.exe get-d3d12` (see the
next two entries).

### `0x887E0003`, "The D3D12 SDK version configuration of the host exe is invalid"

Windows refused to start Direct3D 12 because `darner.exe` asked for a version
of Microsoft's Direct3D 12 runtime that was not there.

- This build always asks for version **1.620**, from a `D3D12` folder beside
  `darner.exe`. A `D3D12` folder holding another version (1.614, 1.618) does
  not match: delete it and run `darner.exe get-d3d12`, which fetches 1.620.
- Not yet re-checked on this build: the error itself. The older builds asked
  for the version that was there.

### Crash at `+0xb5a5f8` on Windows 10

Windows 10's own Direct3D 12 stops at shader model 6.5 and refuses some of
the game's shaders, which need 6.6. `darner.exe` uses Microsoft's newer
runtime (the D3D12 Agility SDK, `D3D12Core.dll`, about 22 MB from nuget.org)
in a `D3D12` folder beside it.

- The first start offers to fetch it (Enter is yes).
- To fetch it by hand, open a command prompt in the folder with `darner.exe`
  (type `cmd` in File Explorer's address bar there) and run
  `darner.exe get-d3d12`.

This build asks for the runtime on Windows 11 too: it needs the buffer views
that Windows 11 24H2's own runtime lacks. If the `D3D12` folder is missing,
no Direct3D 12 device is made, on either Windows.

### GTX 10 series card

The console window shows `host device: mesh shaders` with `supported=false`,
and pipelines are refused with "the host GPU has no mesh shaders (or no shader
model 6.6)". These cards can't run the game: it draws with mesh shaders (at shader
model 6.6) that the card or its driver does not offer
(`crates/darner-gpu/src/host.rs:5708`, `pipeline/host.rs:608`). No setting changes
that. An RTX 20 series card or newer is needed.

### AMD and Intel Arc cards

Upscaling and frame generation are AMD's FSR there (F1, PICTURE, UPSCALER).
This build is built and tested most on NVIDIA cards, so on AMD and Intel GPUs
it may crash where an NVIDIA card doesn't, often inside the GPU driver.
Reports with logs are still welcome.

### Microsoft Defender reports `darner.exe` as a trojan

A false positive: `darner.exe` isn't signed, and it loads and patches the
game's exe in memory, which looks like what malware does. To be sure your copy
is the released one, compare its SHA-256 with the one listed on the release
page:

```
certutil -hashfile darner.exe SHA256
```

You can also build it yourself from the source (see the [README](../README.md)).

### The preload window at the start

Before the game starts, a window makes the shader pipelines of earlier runs
and shows how far it is. **Play now** starts the game at once; the rest is
made beside it. It shows after a new `darner.exe`, a new graphics driver or
many new pipelines. `DARNER_PRELOAD=0` never shows it, `DARNER_PRELOAD=1`
shows it at every start. (Source: `apps/darner/src/play.rs`, module comment.)

## Controls

### The game doesn't react to the mouse

Press **F1**, tab **CONTROLS**, set **MOUSE AND KEYBOARD** to **MOUSE AND
KEYBOARD**. The keys of `bindings.ini` then press the pad and the mouse aims
the camera. With a pad, **MOUSE CAPTURE** ON keeps the mouse in the game
window.

### The controller doesn't work

Xbox pads (XInput), DualSense, DualSense Edge, DualShock 4, generic HID pads
and the Stadia controller are read directly, over USB or Bluetooth where the
pad has both (`crates/darner-hle/src/modules/gameinput.rs:3-4`; README, "Pads").
If a generic pad's buttons come out wrong, set `DARNER_PAD_LOG=1` and
`DARNER_PAD_BUTTONS=` (12 button numbers) as the README describes. A remapper
such as Steam Input or DS4Windows can show one pad twice.

Open reports: a DualSense with L2/R2 and some buttons not working (#566), and
a DualSense over Bluetooth giving no input on v2026.12.04.01 (#499). Not yet
re-checked on this build. Add your logs to those issues.

## DLSS and frame generation

### Frame generation doesn't turn on

- Frame generation needs **DLSS or FSR upscaling on** (F1, PICTURE, UPSCALER
  not OFF).
- **On an RTX 50 and RTX 40:** DLSS frame generation. If NVIDIA's runtime says
  it is not available, the console window says
  `frame generation is not available (FrameGeneration.Available ...)`, or that
  it needs a newer driver. Update the NVIDIA driver.
- **On an RTX 20 or 30, AMD and Intel:** NVIDIA doesn't offer DLSS frame
  generation on RTX 20 and 30, so AMD FSR frame generation (2X) is used. It
  needs AMD's FidelityFX files: run `darner.exe get-fsr`.
- **F1, FRAME GEN, FRAME GEN TYPE** picks DLSS or FSR; both work with either
  upscaler.

Not yet re-checked on this build: the Windows "Hardware-accelerated GPU
scheduling" setting, which the older builds named in their log line.

### I pressed N when asked to download NVIDIA's or AMD's files

`darner.exe` remembers the answer and doesn't ask again. To get the files:

- run `darner.exe get-dlss` (NVIDIA's DLSS and frame generation files) or
  `darner.exe get-fsr` (AMD's FSR files) from a command prompt in the folder
  with `darner.exe`;
- or delete the `declined` file in `%LOCALAPPDATA%\darner\nvidia-sdk\` or
  `%LOCALAPPDATA%\darner\amd-fidelityfx\`, and start again to be asked once
  more.

## Picture and speed

### The interface is not laid out for my aspect ratio or 1440p

The line `display ... the interface layout for WxH is only known for the retail
build; left out` in the console window means the game's exe is not the
unmodified retail build the layout is made for. A modified exe does not match,
and copying a file doesn't change that. Use the original exe from your own
copy of the game.

### Black areas, freezes or low-resolution textures on an 8 GB card

Try the Series S profile (F1, PICTURE, **CONSOLE**, **SERIES S (FASTER)**),
DLSS or FSR at PERFORMANCE, **TEXTURE QUALITY** 1 LEVEL DOWN (F1, MEMORY) and
**VIDEO MEMORY LIMIT** a little under your card's size. Without NVIDIA's or
AMD's files (see `darner.exe get-dlss` and `get-fsr` above), the game renders
at full resolution with no upscaling.

### Faces or objects missing on the first loads

These are shaders not built yet. They appear once the shader cache has them.
Let the preload window finish at the next start (see above).

### Wrong lighting, neon-green or wrong colours, HUD size

These are known, and rendering is what's being worked on. No setting fixes
them yet. Watch the release notes. Lighting in rooms and houses is reported in
#499.

### Windows says it is out of memory, or the low-memory warning shows

Windows can only promise so much memory: RAM plus the page file. When that
runs out, the game's allocations fail and the run ends.

- With **WHAT LIMITS FPS** on (F2, or F1 DISPLAY), a line at the top says
  `WARNING: WINDOWS IS OUT OF MEMORY TO GIVE (<n> GB RAM + PAGE FILE)` when less
  than 2 GB is left (`crates/darner-gpu/src/overlay/stats.rs:1302-1305`). It
  suggests freeing about 30 GB of disk for the page file, or closing other
  programs.
- The F3 panel's row `RAM + PAGE FILE LEFT` shows the same number
  (`stats.rs:838`).
- When the run ends on it, `crashes.log` holds `darner: Windows commit limit
  reached while committing ... bytes of physical pages` with the commit total
  and limit (`crates/darner-hle/src/modules/xmem.rs:1238`).
- Let Windows manage the page file, or set a large one (tens of GB) on an SSD,
  then restart the PC. In #474 the page file "was the missing piece" for an
  8 GB card.

### Textures load late or go black when driving fast

Low-resolution or black textures around the player at speed, catching up when
slower. Texture streaming does not keep up yet. No fix is documented. Reported
in #226 and #622.

### Character clothing or textures flicker black

Clothes, faces or NPC textures flash black, or to another texture, for single
frames. Cause not known. Reported in #487, #488 and #311 (texture re-upload
warnings with grey smears and black patches); #575 is the frame generation
relay case.

### Where are my saves?

In `%LOCALAPPDATA%\darner\data\<title id>\storage` (`apps/darner/src/run.rs:76`;
the `<title id>` is the game's 8-digit hex id). If you moved the data folder (F1
TOOLS, DARNER FOLDER, or `DARNER_DATA_DIR`), look there instead. To copy a
save, use `darner.exe export-save` and `import-save`, or F1, TOOLS, EXPORT SAVE
and IMPORT SAVE (`crates/darner-hle/src/settings/menu.rs`; README).

### C: drive full

F1, tab **TOOLS**, **DARNER FOLDER** and **SHADER CACHE FOLDER**, or
`darner.exe folders --data "D:\Darner data" --cache "D:\Darner cache"`: the
next start copies the files over (the old folder stays). `DARNER_DATA_DIR` and `DARNER_CACHE_DIR` set
in Windows win over both.

## Known issues of v2026.12.04.01, from #499

The maintainer's list in #499, written for v2026.12.04.01 and not yet re-checked
on this build. Add a thumbs-up or your logs there rather than opening a new
issue.

- **PC memory use can still climb over a long session on some PCs** (#499).
  The frame rate may fall after 30 to 60 minutes. Cause not known; restarting
  the game gives the memory back. Add your logs to #499.
- **Ray tracing can end with a lost device (`0x887A0005`) on NVIDIA cards**
  (#499). `darner.exe nv-profile` is reported to help (#499): it sets a larger shader heap for
  `darner.exe` in NVIDIA's driver profiles (needs administrator rights: it stops with
  "run this from an administrator prompt" otherwise, `apps/darner/src/nvprofile.rs:305`;
  `--remove` takes it away). Run it from a command prompt opened **as
  administrator**, in the folder with `darner.exe`. The
  crash log then holds a line `darner: host GPU failure: ...; device removed:
  ...`, with no address.
- **Trees can still flicker for a single frame now and then** (#499). Trees and
  props that vanish for one frame belong here too.
- **`0x887A0006` ("device hung") also with ray tracing off**: reported on AMD,
  Intel Arc and some NVIDIA cards, with the game's play minutes in. Cause not
  known and no fix confirmed. Open reports: #531, #340, #424, #444 and, for an
  Arc card, #477. Update to the latest release and add your logs to the
  matching issue.

## Lines in the console window that are normal

- `HTTP connection blocked` with a host and port: the game's network access to
  anything but the PC itself is kept closed on purpose. It isn't a cause of
  crashes.
- `first-chance exception`: the game may catch and recover from them. The last
  lines of the log show what actually stopped the run.
- The game's fast path into its own pipeline library (device methods `0x1c8`
  and `0x218`) always fails on purpose; the game then creates each pipeline by
  another method. Seen in runs that work fine.

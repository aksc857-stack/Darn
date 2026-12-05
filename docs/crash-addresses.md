# Known stops, by address

When the game stops, `%LOCALAPPDATA%\darner\data\<title id>\crashes.log` gets an
entry like this one:

```
darner: unhandled exception 0x80000003 at darner-image-b99f876b74d4a77f.dll+0x2219650
```

The part after `+` is where in the game the stop happened. `b99f876b…` is the
game's Series 1.0.2.1 executable; the addresses below are for that build. Look
for yours here before opening an issue. If it is listed, add your logs to the
issue named there rather than opening a new one. To make the zip of the logs,
see [troubleshooting.md](troubleshooting.md#before-you-report-a-problem).

Each entry says what is known, and nothing more. "Cause not known" means just
that. Issue numbers (#NNN) are those of the project's former Codeberg tracker, not
of git.gtahub.st: they are kept as the names of the reports, not as links to
the current tracker, and some mean something else there. The "What to
do" lines were written for the older builds: where this build has not been
checked, the entry says so.

## No address: a failure of the host GPU

A GPU failure ends the run too, and is written to `crashes.log` as
`darner: host GPU failure: ...`, with the removal reason when the device was
removed (`device removed: ...`). It has no `+0x...` address: it is the layer's
own report (`crates/darner-hle/src/modules/d3d12x.rs`, `host_gpu_failed`;
`crates/darner-gpu/src/host.rs`, `fail`), not a stop inside the game. A lost
device (`0x887A0005`) with ray tracing on NVIDIA cards is a known issue: see
[troubleshooting.md](troubleshooting.md#known-issues-of-v20261204-from-499) and
#499.

## `+0x2219650`: Series S with DLAA

- **What you see:** `0x80000003` during the boot screens, at every start since
  a settings change. The registers read `rdx = rdi = 0x882000` and
  `r8 = rsi = 0x10000`.
- **What it is:** the Series S game stops when its scene is DLAA's 1920x1080
  (F1, PICTURE: CONSOLE SERIES S (FASTER) with the DLSS/FSR4 row at DLAA and
  RESOLUTION 1920X1080).
- **What to do:** in F1, PICTURE, set the DLSS/FSR4 row to anything but DLAA
  (PERFORMANCE is the default), or set CONSOLE to SERIES X, which runs DLAA.
  If F1 does not open, delete `%LOCALAPPDATA%\darner\darner-settings.txt`.
  Not yet re-checked on this build.
- **Fix:** #750 (on the older builds; old Codeberg tracker numbers, see above). **Reports:** #707, #710, #969, #1130,
  #1152, #1210, #1228.

## `+0x2237178` or `+0x2237320`: the game's package mounts

- **What you see:** within a second of the start, at `System Init`, frame 0.
  `+0x2237178` is an `0x80000003`, and `+0x2237320` a read of address 0. Both
  sit under `+0x2236dae` in the stack. In #1102's log the game opens
  `appdata0.rpf` and no other archive.
- **What it is:** the game sets up its package mounts (`packroot:/`,
  `packcache:/config`) and one step failed. This comes from a static reading of
  the function in Marvisak/VIctory#8 (old GitHub, dead link). Upstream reproduced it by removing
  `appdata0.rpf` (Marvisak/VIctory#12, old GitHub, dead link). In #1102, an `appdata0.rpf` of the right
  size but other contents stopped here, and a copy from another source got
  past it.
  At `+0x2237178`, the registers `rax = rbx = rcx = 0`, `rdx = 0x66` are the ones a missing
  `appdata0.rpf` gives.
- **What to do:**
  - Keep `game_scarlett_master.exe` in the folder that holds the package's
    archives. Darner maps the game's `G:` drive to the executable's folder
    (`apps/darner/src/run.rs`, `mount_at('G', title_dir)`). In #1255 the
    executables were at the root and the package one folder deeper, so the
    game's lookup of `G:\appdata0.rpf` missed.
  - Check the archives are there under their own names: a download's second
    copy is saved as `appdata0 (1).rpf`, which the game never opens (#1190).
  - Use the `appdata0.rpf` of the same package as the executable (#1102).
- **Reports:** #1102, #1190, #1255.

## `+0x1ce6e13`: the game's check of its data

- **What you see:** an `0x80000003` at `System Init`, frame 0, right after the
  first archives open, often right after `levels.rpf`.
- **What it is:** the game's own check of its data at start. In the old tracker's #474 five
  archives were cut short. In #1102 it came once a mismatched `appdata0.rpf` had
  been replaced, so other files did not match either.
- **What to do:** check the 12 archives beside the executable against the sizes
  listed in that report (old #474), and take them all from one complete copy of the package.
- **Reports:** #474, #602, #727, #1102.

## `+0x29defb1`: damaged game files of the right size

- **What you see:** an `0x80000003` one to four minutes into the start, while
  the loading screen is up. The stack is `+0x2225c03`, `+0x21b7851`,
  `+0x2afe5c3`.
- **What it is:** a lookup table of the game's own is left almost empty. In
  Marvisak/VIctory#3492 (old GitHub, dead link), three files had the right sizes but zero-filled blocks,
  written by a download that was paused and resumed. One of them was
  `pack\story000_restofworld\story000_restofworld.rpf`, with its first 16 MiB
  zeroed. Replacing them ended the stop.
- **What to do:** check the files themselves, including the `pack` folder.
  Every `.rpf` should start with the bytes `9FPR`. Blocks zeroed further into a
  file only show by comparing whole-file hashes with a copy known to be good.
  (The older builds checked the start of each file before the start; this build
  has not been found to.)
- **Reports:** #1250.

## `+0x2215c35` or `+0x23cf683`: the game's hang watchdog

- **What you see:** a write to address 0 on a thread of the game's own (its
  thread starts at `+0x2215eca`). Before it, frames stop coming for 10 seconds or
  more: the picture freezes, and the sound may go on.
- **What it is:** the game crashes on purpose when its main loop's heartbeat
  has not changed for 30 one-second ticks (#1428 found the loop). It shows what
  stalled, not why.
- **What to do:** if it happens on the first start after a new `darner.exe`,
  the shaders are most likely being made again. Let the preload window finish
  at the next start (`DARNER_PRELOAD=1` shows it every time). The maintainer
  follows these stalls in #628, and #846 and #990 hold more of them.
- **Reports:** #628, #846, #990, #1031, #1100, #1180, #1221, #1419.

## `+0x3e42541`: after the title screen

- **What you see:** an `0x80000003` a few seconds after pressing A on the title
  screen. The stack has 21 frames, and some registers are the same on every PC:
  `rcx = 0x1f31873945e`, `rsi = 0xf98c39ca2f0cd62a`,
  `rdi = 0x29db39a8e9fc1f17`.
- **What it is:** a check of the game's own; the cause is not known. In #345,
  another player said a corrupted game file had caused the same stop for them.
- **What to do:** check the archives as above, then add your logs to #421.
- **Reports:** #345, #421, #595, #1234.

## `+0x1dac734`: during Game Init

- **What you see:** an `0x80000003` on a thread at start, in `Game Init`, after
  the game's audio set-up. The stack is `+0x5b97b29`, `+0x63e78`, `+0x4eaa05a`,
  `+0x221c29c`, `+0x2215eca`. The registers read `rdx = 0x…00000001` and
  `r8 = r9 = 0xffffffff00000000`.
- **What it is:** a check of the game's own; the cause is not known. It has been
  seen on quite different PCs (AMD and Intel processors, 16 and 32 GB, Series X
  and Series S).
- **Reports:** #790, #1100.

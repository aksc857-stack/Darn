# Repeatable outdoor benchmark checkpoints

`DARNER_CHECKPOINT_DIR` enables an opt-in pose checkpoint mailbox for the
verified Xbox Series master build. It restores the on-foot player's position,
orientation and orbit-camera heading/pitch after a fresh executable starts.
This avoids navigating out of the house for each renderer build.

These are **pose checkpoints**, not complete emulator save states. Use the
same disposable native-save seed for each comparison. Story state, weather,
time of day, traffic, animations and streaming contents are not serialized in
the pose file. Allow streaming and temporal rendering to settle after restore;
inspect the resulting frame before accepting a performance comparison.

The checkpoint contains no pointers. The title's own transform setter updates
its spatial/physics state on its camera-update thread. Camera restoration uses
the title's normal radian look-input path. The known executable hash, hook
prologues and live player's setter are checked before use. Unknown builds fail
closed. Normal play installs no checkpoint hooks unless the directory is set.

All state files and mailboxes must be outside the repository. For example,
start an isolated run with `--set DARNER_CHECKPOINT_DIR=C:\darner-tests\poses`,
then use the controller from another PowerShell:

```powershell
.\scripts\checkpoint.ps1 -Root C:\darner-tests\poses -Action capture -Name balcony
.\scripts\checkpoint.ps1 -Root C:\darner-tests\poses -Action restore -Name balcony
.\scripts\checkpoint.ps1 -Root C:\darner-tests\poses -Action hold -Name balcony
.\scripts\checkpoint.ps1 -Root C:\darner-tests\poses -Action status
.\scripts\checkpoint.ps1 -Root C:\darner-tests\poses -Action release
```

Capture names are never overwritten. `restore` waits for six stable camera
updates and then releases camera control. `hold` waits for 120 stable updates,
keeps the view fixed and pulses the synthetic pad's HUD button for 80 ms every
three seconds to prevent the idle cinematic. This keeps the HUD visible; it
does not send Windows input, move the avatar or switch the user's desktop.
It does not repeatedly teleport the player. Release it before walking, driving
or opening menus. A held view is checked every 30 camera updates; position or
camera drift writes `lost ...` to `health.txt` and ends the hold. Checkpoint
filesystem work runs on a separate worker, outside the camera update.

The benchmark runner supports a complete fresh-process cycle:

```powershell
.\scripts\benchmark.ps1 -Exe C:\Games\Title\game_scarlett_master.exe `
    -Name balcony-build-a -Root C:\darner-tests\runs `
    -Seed C:\darner-tests\native-save-seed `
    -Checkpoint C:\darner-tests\poses\balcony.pose -Seconds 300
```

It clones the native save and checkpoint into the run directory, starts hidden
and muted on an inactive desktop, cancels the initial home activity with normal
scripted input, and restores/holds the pose after startup. A home animation may
move the player back inside; unsettled restores are retried, and a later lost
view stops the benchmark. `run.json` records the checkpoint hash, acknowledgement
and settlement time. Exclude startup, restore and screenshot intervals from FPS
measurements; the checkpoint acknowledgement is not a streaming-complete signal.

Validation on 2026-11-29: player transforms survived fresh-process reloads;
walking away and rotating the camera then restoring the balcony took 1.102 s.
The automatic daytime run `checkpoint05-auto` settled at 70.43 s from launch,
including one rejected restore while the bathroom activity was still active.
Its longer interval is rejected: the idle cinematic replaced the visible camera
despite the orbit angles staying fixed. This exposed the need for pad activity.
Run `checkpoint06-activity` restored automatically at 73.31 s including startup
and the activity retry; later screenshots retained the outdoor player camera
with pad activity enabled. Native world time and animation continue to advance.
The title-specific crate's 45 tests and its all-targets clippy check pass.
Synthetic tests cover negative world-cell packing, preserved transform padding,
serialization, wrong build/version, invalid coordinates and non-rigid matrices.

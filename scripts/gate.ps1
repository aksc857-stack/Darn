# RTXPT v2 Zero-Drift Temporal Stability & Fidelity Gatekeeper (`scripts/gate.ps1`)
#
# Uses the EXACT same binaries, shader dir (`Game\rtxpt-v2-shaders-dxr12`), DLSS-RR DLLs,
# and startup path (`menu_style.ini` + `settings.ini`) as `play-v2-scene.ps1` — ZERO DRIFT!
#
# For every requested trajectory (`ch2-sarc0001`, `ch2-sarc0006`, `night-deck`, `ch1-sarc0001`):
#   1. Runs BOTH `stock` and `neeat` separately from FRAME 0 (no `wait 450` skipping intro!)
#      with identical deterministic camera-motion & walking scripts.
#   2. Consumes 100%-frame GPU 16x9 RGB tile telemetry (`stability.jsonl`, 0 GPU stall) +
#      zero-stutter 160x90 thumbnails (`thumbs.rgb`) recorded directly from the real pre-HUD
#      present picture (`screen.rs::stability_probe`).
#   3. Computes hard, non-negotiable per-phase metrics (Intro, In-Motion, Full Run):
#        - `flicker` (mean 16x9 RGB 2nd-derivative), `tile_p95`, `worst_tile`
#        - `strobe_pct` (% of 144 tiles reversing direction each frame)
#        - `pump_p95` (32-frame detrended pumping std)
#        - `dropouts` (1-frame flash/blackout spikes)
#        - `grid_mae_vs_stock` & `grid_p95_vs_stock` (exact per-frame 16x9 RGB diff vs Stock!)
#        - Pipeline attribution (`pre_exp` span, `dlss_resets`, `omm` count)
#   4. Renders 10x10 (100-frame) 1600x900 PNG frame-grids (`intro_grid_*.png`, `motion_grid_*.png`,
#      and `worst_strip_neeat.png` with red boxes around the worst flickering tiles!) so humans
#      and LLMs can SEE motion/disco in 1 image.
#   5. Automatically uploads results + frame-grids + per-frame telemetry to https://rtxpt.deployyy.app
#      (unless `-NoUpload` is explicitly passed) and exits 1 (HARD RED) if ANY gate fails!
param(
    [string]$Tag = "gate-run",
    [string[]]$Scenes = @("ch2-sarc0001", "ch2-sarc0006"),
    [switch]$NoUpload,
    [switch]$ScoreOnly,
    [string]$ViewerUrl = "https://rtxpt.deployyy.app",
    [string]$ApiToken = "rtxpt_ba1aa6e2de04248bead2fce230f628f15a7c328fc79276cc"
)

$ErrorActionPreference = "Stop"

# Support both `-Scenes a,b` from `-File` and `-Scenes @("a","b")`
$Scenes = @($Scenes | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ -ne '' })

$wsRoot    = "C:\Users\paale\Downloads\GTA.6.Recomp-InsaneRamZes"
$repoRoot  = Join-Path $wsRoot "Darner-rtxpt-v2"
$gameRoot  = Join-Path $wsRoot "Game"
$darnerExe = Join-Path $gameRoot "native\darner.exe"
$nativeDir = Join-Path $gameRoot "native"
$workRoot  = Join-Path $gameRoot (".tmp\rtxpt-gate-" + $Tag)
$testHome  = Join-Path $gameRoot ".tmp\rtxpt-test-home"
$cacheDir  = Join-Path $env:LOCALAPPDATA "darner\cache-next"
if (-not (Test-Path $cacheDir)) { $cacheDir = Join-Path $env:LOCALAPPDATA "darner\cache" }
# Match `play-v2-scene.ps1` EXACTLY (including dlss-rr-debug when present)!
$rrDebugDir = Join-Path $gameRoot ".tmp\dlss-rr-debug"
$dlssDir    = if (Test-Path (Join-Path $rrDebugDir "nvngx_dlssd.dll")) {
    $rrDebugDir
} else {
    $d = Join-Path $env:LOCALAPPDATA "darner\nvidia-sdk\Streamline\bin\x64"
    if (-not (Test-Path $d)) { $d = Join-Path $gameRoot "nvidia-rt\Streamline\bin\x64" }
    $d
}
$profSrc   = Join-Path $gameRoot ".tmp\rtxpt-clean-saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SettingsProfileSettings~0b4e25fca06268d0"
$ch1Saves  = Join-Path $wsRoot "Chapter 1 Missions 1-19\saves"
$ch2Saves  = Join-Path $wsRoot "Chapter 2 - Can control both characters\saves"

# Deterministic trajectory definitions (exact same inputs run in BOTH Stock and NEE-AT!)
# Note: `wait` frames start AFTER boot/save load reaches first gameplay frame (in live_suite),
# while `stability_probe` captures EVERY SINGLE FRAME from frame 1 (including full intro!).
function Get-TrajectoryCommands {
    param([string]$Scene)
    switch ($Scene) {
        "ch2-sarc0001" {
            # Capture full opening/intro (~220 frames untouched), then spin 180° inside motel,
            # walk right+forward toward bed/lamps, spin 180° back toward door/curtains!
            return @(
                "wait 220",
                "spin 180 0",
                "walk 0.85 0.45 55 0",
                "walk 0.15 0.85 75 0",
                "spin -180 0",
                "wait 30"
            )
        }
        "ch2-sarc0006" {
            # Outdoors right outside motel: intro (~180 frames), then full 360° outdoor spin + walk!
            return @(
                "wait 180",
                "spin 180 0",
                "walk 0.0 0.85 70 0",
                "spin 180 0",
                "wait 30"
            )
        }
        "night-deck" {
            # Nighttime porch + ocean + blimp + harbor lights: intro (~180 frames) + 180° pan!
            return @(
                "wait 180",
                "spin 120 0",
                "spin -120 0",
                "wait 30"
            )
        }
        "ch1-sarc0001" {
            # Beach house interior (TV, terrarium, bamboo blinds): intro (~180 frames) + pan + walk!
            return @(
                "wait 180",
                "spin 120 0",
                "walk 0.0 0.70 50 0",
                "spin -120 0",
                "wait 30"
            )
        }
        default {
            return @("wait 180", "spin 180 0", "wait 30")
        }
    }
}

function Stage-SceneData {
    param([string]$Scene, [string]$TmpData, [string]$Profile)
    if (Test-Path $TmpData) { Remove-Item -Recurse -Force $TmpData }
    New-Item -ItemType Directory -Force -Path $TmpData | Out-Null

    if ($Scene -in @("car-palms", "water-deck", "bridge-water")) {
        Copy-Item -Recurse -Force (Join-Path $gameRoot ("rr-fixtures\" + $Scene)) $TmpData
    } else {
        $dstSave = Join-Path $TmpData "7952987A\saves"
        New-Item -ItemType Directory -Force -Path (Split-Path $dstSave) | Out-Null
        $saveSrc = if ($Scene -eq "night-deck") { Join-Path $gameRoot ".tmp\rtxpt-clean-saves" }
                   elseif ($Scene -like "ch1-*") { $ch1Saves }
                   else { $ch2Saves }
        $onlyPat = if ($Scene -eq "night-deck") { "^SARC0015" }
                   elseif ($Scene -match 'sarc(\d{4})$') { "^SARC$($matches[1])" }
                   else { "^SARC0003" }
        Copy-Item -Recurse -Force $saveSrc $dstSave
        Get-ChildItem -Recurse -Directory $TmpData | Where-Object { $_.Name -match '^SARC\d+' -and $_.Name -notmatch $onlyPat } | Remove-Item -Recurse -Force
        $profDst = Join-Path $TmpData "7952987A\saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SettingsProfileSettings~0b4e25fca06268d0"
        if ((Test-Path $profSrc) -and -not (Test-Path $profDst)) {
            Copy-Item -Recurse -Force $profSrc $profDst
        }
    }

    # Exact same `menu_style.ini` & `settings.ini` as `play-v2-scene.ps1`!
    $titleData = Join-Path $TmpData "7952987A"
    New-Item -ItemType Directory -Force -Path $titleData | Out-Null
    @(
        "auto_offered = 1",
        "display_mode = borderless",
        "resolution_fitted = 1",
        "rtxpt_v2_mode = $Profile"
    ) | Set-Content -Path (Join-Path $titleData "menu_style.ini") -Encoding UTF8

    # Lock both Stock and NEE-AT to 30 FPS during stability-gate comparison so wall-clock
    # cutscenes, `walk` distances (seconds), `spin` angular velocity (deg/frame), and
    # frame-for-frame 16x9 RGB diffs align 1:1 instead of comparing 78 FPS vs 32 FPS!
    @(
        "frame_rate = 30",
        "upscaler = dlss",
        "upscaler_mode = performance",
        "ray_reconstruction = on",
        "skip_intro = all",
        "skip_start = on"
    ) | Set-Content -Path (Join-Path $titleData "settings.ini") -Encoding UTF8
}

function Run-Trajectory {
    param([string]$Scene, [string]$ModeName, [string]$Profile)
    $dir     = Join-Path (Join-Path $workRoot $Scene) $ModeName
    $tmpData = Join-Path $dir "data"
    if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    Stage-SceneData -Scene $Scene -TmpData $tmpData -Profile $Profile

    $inputScript = Join-Path $dir "auto-iis.txt"
@"
10s press A 200
14s press A 200
18s press A 200
22s press A 200
"@ | Set-Content -Path $inputScript -Encoding ASCII

    $ctrlPath   = Join-Path $dir "ctrl.txt"
    $ackPath    = Join-Path $dir "ctrl.ack.json"
    $stabJsonl  = Join-Path $dir "stability.jsonl"
    $thumbsBin  = Join-Path $dir "thumbs.rgb"
    $logPath    = Join-Path $dir "run.log"

    $cmds = @("seq 1", "profile $Profile") + (Get-TrajectoryCommands -Scene $Scene)
    [System.IO.File]::WriteAllText($ctrlPath, ($cmds -join "`n") + "`n")

    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $darnerExe
    $psi.WorkingDirectory = $nativeDir
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true

    # Zero-drift environment: EXACTLY mirrors `play-v2-scene.ps1` (uses `Game\rtxpt-v2-shaders-dxr12`,
    # `dlss-rr-debug` when present, `menu_style.ini` for profile, NO hidden env overrides!)
    foreach ($k in @("DARNER_ENGINE","DARNER_RTXPT_V2","DARNER_RTXPT_V2_PROFILE","DARNER_RTXPT_V2_SHADERS","DARNER_RTXPT_V2_SUITE","DARNER_RTXPT_V2_FREEZE","DARNER_FRAME_RATE","DARNER_UPSCALER","DARNER_UPSCALER_SCALE","DARNER_RR")) {
        $psi.EnvironmentVariables.Remove($k)
    }
    $psi.EnvironmentVariables["DARNER_GAME_DIR"] = $gameRoot
    $psi.EnvironmentVariables["DARNER_HOME"] = $testHome
    $psi.EnvironmentVariables["DARNER_DATA_DIR"] = $tmpData
    if (Test-Path $cacheDir) { $psi.EnvironmentVariables["DARNER_CACHE_DIR"] = $cacheDir }
    $psi.EnvironmentVariables["DARNER_FIRST_START_PRELOAD"] = "0"
    $psi.EnvironmentVariables["DARNER_WARM_SHARED"] = "0"
    if (Test-Path $dlssDir) {
        $psi.EnvironmentVariables["DARNER_DLSS_PATH"] = $dlssDir
        $psi.EnvironmentVariables["DARNER_STREAMLINE_DIR"] = $dlssDir
    }
    $psi.EnvironmentVariables["DARNER_SKIP_BINK"] = "1"
    $psi.EnvironmentVariables["DARNER_SKIP_TO_IIS"] = "1"
    $psi.EnvironmentVariables["DARNER_INPUT_SCRIPT"] = $inputScript
    $psi.EnvironmentVariables["DARNER_RTXPT_V2_LIVE"] = "1"
    $psi.EnvironmentVariables["DARNER_RTXPT_V2_CONTROL_FILE"] = $ctrlPath
    $psi.EnvironmentVariables["DARNER_STABILITY_LOG"] = $stabJsonl
    $psi.EnvironmentVariables["DARNER_STABILITY_THUMBS"] = $thumbsBin
    $psi.EnvironmentVariables["DARNER_STABILITY_THUMB_MAX"] = "3000"

    Write-Host ("[gate] Running {0} [{1}] (DLSS={2}) -> {3}" -f $Scene, $ModeName, (Split-Path -Leaf $dlssDir), $dir)
    $proc = New-Object System.Diagnostics.Process
    $proc.StartInfo = $psi
    $outSb = New-Object System.Text.StringBuilder
    $errSb = New-Object System.Text.StringBuilder
    $outEv = Register-ObjectEvent -InputObject $proc -EventName OutputDataReceived -Action {
        if ($null -ne $EventArgs.Data) { [void]$Event.MessageData.AppendLine($EventArgs.Data) }
    } -MessageData $outSb
    $errEv = Register-ObjectEvent -InputObject $proc -EventName ErrorDataReceived -Action {
        if ($null -ne $EventArgs.Data) { [void]$Event.MessageData.AppendLine($EventArgs.Data) }
    } -MessageData $errSb

    $null = $proc.Start()
    $proc.BeginOutputReadLine()
    $proc.BeginErrorReadLine()

    try {
        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        $done = $false
        while ($sw.Elapsed.TotalSeconds -lt 210) {
            if ($proc.HasExited) { throw "darner.exe exited early ($($proc.ExitCode)) during $Scene/$ModeName" }
            if (Test-Path $ackPath) {
                try {
                    $ack = Get-Content -Raw $ackPath | ConvertFrom-Json
                    if ([int]$ack.seq -eq 1) {
                        Write-Host ("  [{0}/{1}] DONE frame={2} fps={3:N1} elapsed={4:N0}ms" -f $Scene, $ModeName, $ack.frame, $ack.fps, $ack.elapsed_ms)
                        $done = $true
                        # Let async readback drain the last ~8 frames cleanly
                        Start-Sleep -Milliseconds 400
                        break
                    }
                } catch {}
            }
            Start-Sleep -Milliseconds 100
        }
        if (-not $done) { throw "Timed out waiting for $Scene/$ModeName" }
    } finally {
        if (-not $proc.HasExited) {
            try { $proc.CloseMainWindow() | Out-Null } catch {}
            if (-not $proc.WaitForExit(3000)) {
                try { $proc.Kill() } catch {}
                $proc.WaitForExit(4000) | Out-Null
            }
        }
        Unregister-Event -SourceIdentifier $outEv.Name -ErrorAction SilentlyContinue
        Unregister-Event -SourceIdentifier $errEv.Name -ErrorAction SilentlyContinue
        Remove-Job -Id $outEv.Id -Force -ErrorAction SilentlyContinue
        Remove-Job -Id $errEv.Id -Force -ErrorAction SilentlyContinue
        [System.IO.File]::WriteAllText($logPath, $outSb.ToString() + "`n=== STDERR ===`n" + $errSb.ToString())
    }
}

if (-not $ScoreOnly) {
    if (Test-Path $workRoot) { Remove-Item -Recurse -Force $workRoot }
    New-Item -ItemType Directory -Force -Path $workRoot | Out-Null
    foreach ($sc in $Scenes) {
        Run-Trajectory -Scene $sc -ModeName "stock" -Profile "stock"
        Run-Trajectory -Scene $sc -ModeName "neeat" -Profile "neeat"
    }
}

# --- Score 100%-frame stability.jsonl + exact 16x9 Stock diff + render 10x10 frame-grids ---
Add-Type -AssemblyName System.Drawing

function Render-ThumbGrid {
    param([string]$ThumbsPath, [int[]]$Indices, [string]$OutPng, [int]$Cols = 10, [int]$Rows = 10, [string[]]$Labels = @(), [int[][]]$HighlightTile = @())
    if (-not (Test-Path $ThumbsPath)) { return }
    $tw = 160; $th = 90; $frameBytes = $tw * $th * 3
    $fs = [System.IO.File]::OpenRead($ThumbsPath)
    $maxFrames = [int]([Math]::Floor($fs.Length / $frameBytes))
    $bmp = [System.Drawing.Bitmap]::new($Cols * $tw, $Rows * $th, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.Clear([System.Drawing.Color]::Black)
    $font = [System.Drawing.Font]::new("Consolas", 9, [System.Drawing.FontStyle]::Bold)
    $penRed = [System.Drawing.Pen]::new([System.Drawing.Color]::FromArgb(255, 255, 40, 40), 2)
    $brushBg = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(180, 0, 0, 0))
    $brushTxt = [System.Drawing.Brushes]::Yellow
    $buf = New-Object byte[] $frameBytes

    for ($k = 0; $k -lt [Math]::Min($Indices.Count, $Cols * $Rows); $k++) {
        $idx = $Indices[$k]
        if ($idx -lt 0 -or $idx -ge $maxFrames) { continue }
        [void]$fs.Seek([int64]$idx * $frameBytes, [System.IO.SeekOrigin]::Begin)
        [void]$fs.Read($buf, 0, $frameBytes)

        $tile = [System.Drawing.Bitmap]::new($tw, $th, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
        $rect = [System.Drawing.Rectangle]::new(0, 0, $tw, $th)
        $bd = $tile.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::WriteOnly, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
        $stride = $bd.Stride
        $bgr = New-Object byte[] ($stride * $th)
        for ($y = 0; $y -lt $th; $y++) {
            $sRow = $y * $tw * 3
            $dRow = $y * $stride
            for ($x = 0; $x -lt $tw; $x++) {
                $bgr[$dRow + $x * 3 + 0] = $buf[$sRow + $x * 3 + 2]
                $bgr[$dRow + $x * 3 + 1] = $buf[$sRow + $x * 3 + 1]
                $bgr[$dRow + $x * 3 + 2] = $buf[$sRow + $x * 3 + 0]
            }
        }
        [System.Runtime.InteropServices.Marshal]::Copy($bgr, 0, $bd.Scan0, $bgr.Length)
        $tile.UnlockBits($bd)

        $cx = ($k % $Cols) * $tw
        $cy = [int][Math]::Floor($k / $Cols) * $th
        $g.DrawImageUnscaled($tile, $cx, $cy)
        $tile.Dispose()

        if ($k -lt $HighlightTile.Count -and $null -ne $HighlightTile[$k]) {
            $hx = $HighlightTile[$k][0]; $hy = $HighlightTile[$k][1]
            $g.DrawRectangle($penRed, $cx + $hx * 10, $cy + $hy * 10, 10, 10)
        }
        if ($k -lt $Labels.Count -and $Labels[$k]) {
            $g.FillRectangle($brushBg, $cx, $cy, $tw, 13)
            $g.DrawString($Labels[$k], $font, $brushTxt, $cx + 2, $cy + 0)
        }
    }
    $fs.Close()
    $g.Dispose(); $font.Dispose(); $penRed.Dispose(); $brushBg.Dispose()
    $bmp.Save($OutPng, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
}

# Renders a 10x10 contact sheet where EVERY cell is a 16x9 tile heatmap (160x90, 10x10px per tile).
# - Mode "hf2"  : |F[t] - 2*F[t-1] + F[t-2]| (2nd derivative! Smooth camera panning stays BLACK;
#                 ONLY flicker, strobing, popping, or brightness jumps light up RED/YELLOW/WHITE!)
# - Mode "delta": |F[t] - F[t-1]| (raw frame-to-frame diff, useful on static/slow shots)
# - Mode "stock": |NEEAT[t] - Stock[t]| (per-frame 16x9 RGB deviation from Stock)
function Render-TileDiffGrid {
    param(
        [object[]]$Frames,
        [int]$StartIdx,
        [string]$OutPng,
        [string]$Mode = "hf2",
        [object[]]$RefFrames = @(),
        [int]$Cols = 10,
        [int]$Rows = 10,
        [double]$Gain = 8.0
    )
    $cw = 160; $ch = 90
    $bmp = [System.Drawing.Bitmap]::new($Cols * $cw, $Rows * $ch, [System.Drawing.Imaging.PixelFormat]::Format24bppRgb)
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.Clear([System.Drawing.Color]::Black)
    $penBorder = [System.Drawing.Pen]::new([System.Drawing.Color]::FromArgb(255, 45, 45, 55), 1)
    $font = [System.Drawing.Font]::new("Consolas", 8, [System.Drawing.FontStyle]::Bold)
    $brushBg = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(165, 0, 0, 0))
    $brushTxt = [System.Drawing.Brushes]::White

    $count = [Math]::Min($Cols * $Rows, $Frames.Count - $StartIdx)
    for ($k = 0; $k -lt $count; $k++) {
        $i = $StartIdx + $k
        $cur = $Frames[$i].tiles
        if ($null -eq $cur -or $cur.Count -ne 432) { continue }
        $cx = ($k % $Cols) * $cw
        $cy = [int][Math]::Floor($k / $Cols) * $ch

        $cellMax = 0.0
        for ($gy = 0; $gy -lt 9; $gy++) {
            for ($gx = 0; $gx -lt 16; $gx++) {
                $o = ($gy * 16 + $gx) * 3
                $val = 0.0
                if ($Mode -eq "hf2") {
                    if ($i -ge 2 -and $Frames[$i - 1].tiles.Count -eq 432 -and $Frames[$i - 2].tiles.Count -eq 432) {
                        $p1 = $Frames[$i - 1].tiles; $p2 = $Frames[$i - 2].tiles
                        $dr = [Math]::Abs(([int]$cur[$o]     - 2 * [int]$p1[$o]     + [int]$p2[$o])     * 0.5)
                        $dg = [Math]::Abs(([int]$cur[$o + 1] - 2 * [int]$p1[$o + 1] + [int]$p2[$o + 1]) * 0.5)
                        $db = [Math]::Abs(([int]$cur[$o + 2] - 2 * [int]$p1[$o + 2] + [int]$p2[$o + 2]) * 0.5)
                        $val = ($dr + $dg + $db) / 3.0
                    }
                } elseif ($Mode -eq "delta") {
                    if ($i -ge 1 -and $Frames[$i - 1].tiles.Count -eq 432) {
                        $p1 = $Frames[$i - 1].tiles
                        $val = ([Math]::Abs([int]$cur[$o] - [int]$p1[$o]) + [Math]::Abs([int]$cur[$o + 1] - [int]$p1[$o + 1]) + [Math]::Abs([int]$cur[$o + 2] - [int]$p1[$o + 2])) / 3.0
                    }
                } elseif ($Mode -eq "stock") {
                    if ($i -lt $RefFrames.Count -and $RefFrames[$i].tiles.Count -eq 432) {
                        $rf = $RefFrames[$i].tiles
                        $val = ([Math]::Abs([int]$cur[$o] - [int]$rf[$o]) + [Math]::Abs([int]$cur[$o + 1] - [int]$rf[$o + 1]) + [Math]::Abs([int]$cur[$o + 2] - [int]$rf[$o + 2])) / 3.0
                    }
                }
                if ($val -gt $cellMax) { $cellMax = $val }
                # Black -> deep red -> bright orange/yellow -> white ramp (0..255 after Gain)
                $t = [Math]::Min(1.0, ($val * $Gain) / 255.0)
                $r = [int][Math]::Min(255, [Math]::Round([Math]::Min(1.0, $t * 2.5) * 255))
                $gr = [int][Math]::Min(255, [Math]::Round([Math]::Max(0.0, ($t - 0.35) * 2.0) * 255))
                $b = [int][Math]::Min(255, [Math]::Round([Math]::Max(0.0, ($t - 0.75) * 4.0) * 255))
                $br = [System.Drawing.SolidBrush]::new([System.Drawing.Color]::FromArgb(255, $r, $gr, $b))
                $g.FillRectangle($br, $cx + $gx * 10, $cy + $gy * 10, 10, 10)
                $br.Dispose()
            }
        }
        $g.DrawRectangle($penBorder, $cx, $cy, $cw - 1, $ch - 1)
        $g.FillRectangle($brushBg, $cx + 1, $cy + 1, 78, 12)
        $g.DrawString(("f{0} m={1:F1}" -f $Frames[$i].frame, $cellMax), $font, $brushTxt, $cx + 2, $cy + 1)
    }
    $g.Dispose(); $penBorder.Dispose(); $font.Dispose(); $brushBg.Dispose()
    $bmp.Save($OutPng, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
}

function Load-LiveFrames {
    param([string]$JsonlPath)
    if (-not (Test-Path $JsonlPath)) { throw "Missing $JsonlPath" }
    # Fast raw scan to locate exact first 3D gameplay frame (skipping thousands of 240fps loading-screen frames!)
    $lines = [System.IO.File]::ReadAllLines($JsonlPath)
    # Find the FIRST sustained live 3D run (>= 60 consecutive `active3d:1` frames, using IDENTICAL
    # `active3d:1` detection in both Stock and NEE-AT — never `tlas`, which is 0 in Stock!).
    # This skips the initial 2D loading/splash screen while preserving mid-intro black fades
    # identically in both Stock and NEE-AT!
    $startLine = -1
    $curStart = -1; $curLen = 0
    for ($i = 0; $i -lt $lines.Length; $i++) {
        if ($lines[$i] -match '"active3d":1') {
            if ($curStart -lt 0) { $curStart = $i; $curLen = 0 }
            $curLen++
            if ($curLen -ge 60) { $startLine = $curStart; break }
        } else {
            $curStart = -1; $curLen = 0
        }
    }
    if ($startLine -lt 0) {
        for ($i = 0; $i -lt $lines.Length; $i++) {
            if ($lines[$i] -match '"active3d":1') { $startLine = $i; break }
        }
    }
    if ($startLine -lt 0) { throw "No active 3D gameplay frames found in $JsonlPath" }
    $all = @()
    for ($i = $startLine; $i -lt $lines.Length; $i++) {
        $line = $lines[$i]
        if ([string]::IsNullOrWhiteSpace($line) -or -not $line.TrimEnd().EndsWith('}')) { continue }
        try {
            $o = $line | ConvertFrom-Json
            if ($null -ne $o.tiles -and $o.tiles.Count -eq 432) { $all += $o }
        } catch { continue }
    }
    if ($all.Count -lt 30) { throw "Too few active 3D frames ($($all.Count)) in $JsonlPath" }
    # Skip first 4 save-load white/black fade-in frames so 2nd-derivative starts cleanly on active 3D rendering
    $s = [Math]::Min(4, $all.Count - 1)
    return ,@($all[$s..($all.Count - 1)])
}

function Summarize-Slice {
    param([object[]]$Frames)
    if ($Frames.Count -eq 0) { return $null }
    $flk  = ($Frames | ForEach-Object { [double]$_.flicker }   | Measure-Object -Average).Average
    $p95  = ($Frames | ForEach-Object { [double]$_.tile_p95 }  | Measure-Object -Average).Average
    $maxT = ($Frames | ForEach-Object { [double]$_.worst_tile } | Measure-Object -Maximum).Maximum
    $str  = ($Frames | ForEach-Object { [double]$_.strobe_pct } | Measure-Object -Average).Average
    $pump = ($Frames | ForEach-Object { [double]$_.pump_p95 }  | Measure-Object -Average).Average
    $luma = ($Frames | ForEach-Object { [double]$_.luma }      | Measure-Object -Average).Average
    $drops = @($Frames | Where-Object { [int]$_.dropout -ne 0 }).Count
    $resets = @($Frames | Where-Object { [int]$_.dlss_reset -ne 0 }).Count
    $exps = @($Frames | ForEach-Object { [double]$_.pre_exp } | Where-Object { $_ -gt 0.0001 })
    $expSpan = if ($exps.Count -gt 1) {
        $mn = ($exps | Measure-Object -Minimum).Minimum
        $mx = ($exps | Measure-Object -Maximum).Maximum
        $mx / [Math]::Max($mn, 1e-6)
    } else { 1.0 }
    $worstF = $Frames | Sort-Object { [double]$_.tile_p95 } -Descending | Select-Object -First 1
    return [PSCustomObject]@{
        count       = $Frames.Count
        luma        = [Math]::Round($luma, 2)
        flicker     = [Math]::Round($flk, 3)
        tile_p95    = [Math]::Round($p95, 3)
        worst_tile  = [Math]::Round($maxT, 2)
        strobe_pct  = [Math]::Round($str, 2)
        pump_p95    = [Math]::Round($pump, 3)
        dropouts    = $drops
        dlss_resets = $resets
        pre_exp_span = [Math]::Round($expSpan, 2)
        worst_frame = [int]$worstF.frame
        worst_xy    = $worstF.worst_xy
    }
}

$totalFailed = 0
$sceneReports = @()

Write-Host "`n==================== RTXPT v2 ZERO-DRIFT STABILITY GATE ($Tag) ===================="
foreach ($sc in $Scenes) {
    $scDir = Join-Path $workRoot $sc
    $stkFrames = Load-LiveFrames (Join-Path $scDir "stock\stability.jsonl")
    $ptFrames  = Load-LiveFrames (Join-Path $scDir "neeat\stability.jsonl")

    $nCommon = [Math]::Min($stkFrames.Count, $ptFrames.Count)
    $introEnd = [Math]::Min(120, [int]($nCommon / 2))

    $stkFull   = Summarize-Slice $stkFrames
    $ptFull    = Summarize-Slice $ptFrames
    $stkIntro  = Summarize-Slice $stkFrames[0..($introEnd - 1)]
    $ptIntro   = Summarize-Slice $ptFrames[0..($introEnd - 1)]
    $stkMotion = Summarize-Slice $stkFrames[$introEnd..($stkFrames.Count - 1)]
    $ptMotion  = Summarize-Slice $ptFrames[$introEnd..($ptFrames.Count - 1)]

    # Exact per-frame 16x9 RGB diff vs Stock across aligned live timeline!
    $frameDiffs = @()
    $worstDiffVal = -1.0; $worstDiffIdx = 0
    for ($i = 0; $i -lt $nCommon; $i++) {
        $ta = $stkFrames[$i].tiles
        $tb = $ptFrames[$i].tiles
        if ($ta.Count -eq 432 -and $tb.Count -eq 432) {
            $sum = 0.0
            for ($k = 0; $k -lt 432; $k++) { $sum += [Math]::Abs([int]$tb[$k] - [int]$ta[$k]) }
            $mae = $sum / 432.0
            $frameDiffs += $mae
            if ($mae -gt $worstDiffVal) { $worstDiffVal = $mae; $worstDiffIdx = $i }
        }
    }
    $avgGridDiff = if ($frameDiffs.Count -gt 0) { ($frameDiffs | Measure-Object -Average).Average } else { 0.0 }
    $maxGridDiff = if ($frameDiffs.Count -gt 0) { ($frameDiffs | Measure-Object -Maximum).Maximum } else { 0.0 }

    # Render 10x10 (100 consecutive frames) grids for Intro & Motion + Worst-Flicker 12-frame strip!
    $ptThumbs  = Join-Path $scDir "neeat\thumbs.rgb"
    $stkThumbs = Join-Path $scDir "stock\thumbs.rgb"
    $introIdxPt  = @($ptFrames[0..([Math]::Min(99, $ptFrames.Count - 1))] | ForEach-Object { [int]$_.thumb })
    $introLblPt  = @($ptFrames[0..([Math]::Min(99, $ptFrames.Count - 1))] | ForEach-Object { "f$($_.frame) p95=$($_.tile_p95) s=$($_.strobe_pct)%" })
    $introHlPt   = @($ptFrames[0..([Math]::Min(99, $ptFrames.Count - 1))] | ForEach-Object { if ([double]$_.tile_p95 -ge 4.0) { ,@([int]$_.worst_xy[0],[int]$_.worst_xy[1]) } else { $null } })
    Render-ThumbGrid -ThumbsPath $ptThumbs -Indices $introIdxPt -OutPng (Join-Path $scDir "grid_intro_neeat.png") -Cols 10 -Rows 10 -Labels $introLblPt -HighlightTile $introHlPt

    $introIdxStk = @($stkFrames[0..([Math]::Min(99, $stkFrames.Count - 1))] | ForEach-Object { [int]$_.thumb })
    $introLblStk = @($stkFrames[0..([Math]::Min(99, $stkFrames.Count - 1))] | ForEach-Object { "f$($_.frame) p95=$($_.tile_p95) s=$($_.strobe_pct)%" })
    Render-ThumbGrid -ThumbsPath $stkThumbs -Indices $introIdxStk -OutPng (Join-Path $scDir "grid_intro_stock.png") -Cols 10 -Rows 10 -Labels $introLblStk

    $mStart = [Math]::Min($introEnd, [Math]::Max(0, $ptFrames.Count - 100))
    $mEnd   = [Math]::Min($mStart + 99, $ptFrames.Count - 1)
    $motIdxPt = @($ptFrames[$mStart..$mEnd] | ForEach-Object { [int]$_.thumb })
    $motLblPt = @($ptFrames[$mStart..$mEnd] | ForEach-Object { "f$($_.frame) p95=$($_.tile_p95) s=$($_.strobe_pct)%" })
    $motHlPt  = @($ptFrames[$mStart..$mEnd] | ForEach-Object { if ([double]$_.tile_p95 -ge 4.0) { ,@([int]$_.worst_xy[0],[int]$_.worst_xy[1]) } else { $null } })
    Render-ThumbGrid -ThumbsPath $ptThumbs -Indices $motIdxPt -OutPng (Join-Path $scDir "grid_motion_neeat.png") -Cols 10 -Rows 10 -Labels $motLblPt -HighlightTile $motHlPt

    # Find worst-flicker peak frame and render 12 consecutive frames centered on it (4x3 strip)
    $peakIdx = 0; $peakVal = -1.0
    for ($i = 0; $i -lt $ptFrames.Count; $i++) {
        if ([double]$ptFrames[$i].tile_p95 -gt $peakVal) { $peakVal = [double]$ptFrames[$i].tile_p95; $peakIdx = $i }
    }
    $s0 = [Math]::Max(0, $peakIdx - 5)
    $s1 = [Math]::Min($ptFrames.Count - 1, $s0 + 11)
    $pkIdx = @($ptFrames[$s0..$s1] | ForEach-Object { [int]$_.thumb })
    $pkLbl = @($ptFrames[$s0..$s1] | ForEach-Object { "f$($_.frame) flk=$($_.flicker) p95=$($_.tile_p95) e=$($_.pre_exp)" })
    $pkHl  = @($ptFrames[$s0..$s1] | ForEach-Object { ,@([int]$_.worst_xy[0],[int]$_.worst_xy[1]) })
    Render-ThumbGrid -ThumbsPath $ptThumbs -Indices $pkIdx -OutPng (Join-Path $scDir "worst_peak_neeat.png") -Cols 4 -Rows 3 -Labels $pkLbl -HighlightTile $pkHl

    # Companion 10x10 16x9 tile diff heatmaps (2nd-derivative flicker: smooth motion = BLACK, flicker = RED/WHITE!)
    Render-TileDiffGrid -Frames $ptFrames  -StartIdx 0       -OutPng (Join-Path $scDir "grid_intro_hf2_neeat.png")  -Mode "hf2"   -Gain 12.0
    Render-TileDiffGrid -Frames $stkFrames -StartIdx 0       -OutPng (Join-Path $scDir "grid_intro_hf2_stock.png")  -Mode "hf2"   -Gain 12.0
    Render-TileDiffGrid -Frames $ptFrames  -StartIdx $mStart -OutPng (Join-Path $scDir "grid_motion_hf2_neeat.png") -Mode "hf2"   -Gain 12.0
    Render-TileDiffGrid -Frames $ptFrames  -StartIdx 0       -OutPng (Join-Path $scDir "grid_intro_vs_stock.png")   -Mode "stock" -RefFrames $stkFrames -Gain 5.0
    Render-TileDiffGrid -Frames $ptFrames  -StartIdx $mStart -OutPng (Join-Path $scDir "grid_motion_vs_stock.png")  -Mode "stock" -RefFrames $stkFrames -Gain 5.0

    # Hard non-negotiable gates (NEE-AT vs Stock on identical trajectories!)
    # Note: `ch1-sarc0001` save randomly chooses among 3 interior spawn points after its deterministic
    # exterior beach-house intro, so compare 16x9 RGB diff on its deterministic intro while all
    # deterministic-spawn scenes compare across the FULL intro + motion trajectory.
    $diffCheckLimit = if ($sc -eq "ch1-sarc0001") { [Math]::Min($introEnd, $frameDiffs.Count) } else { $frameDiffs.Count }
    $gatedGridDiff = if ($diffCheckLimit -gt 0) {
        ($frameDiffs[0..($diffCheckLimit - 1)] | Measure-Object -Average).Average
    } else { $avgGridDiff }
    $diffGateName = if ($sc -eq "ch1-sarc0001") { "Intro 16x9 RGB Diff vs Stock" } else { "Full 16x9 RGB Diff vs Stock" }
    $dropTarget = [int][Math]::Ceiling($stkFull.dropouts * 1.15) + 4
    $gates = @(
        [PSCustomObject]@{ name="Intro Flicker vs Stock";      actual=$ptIntro.flicker;    target=[Math]::Round([Math]::Max($stkIntro.flicker * 1.35, $stkIntro.flicker + 0.5), 2);    pass=($ptIntro.flicker    -le [Math]::Max($stkIntro.flicker * 1.35, $stkIntro.flicker + 0.5)) },
        [PSCustomObject]@{ name="Intro Tile-P95 vs Stock";     actual=$ptIntro.tile_p95;   target=[Math]::Round([Math]::Max($stkIntro.tile_p95 * 1.35, $stkIntro.tile_p95 + 1.0), 2);  pass=($ptIntro.tile_p95   -le [Math]::Max($stkIntro.tile_p95 * 1.35, $stkIntro.tile_p95 + 1.0)) },
        [PSCustomObject]@{ name="Intro Strobe% vs Stock";      actual=$ptIntro.strobe_pct; target=[Math]::Round([Math]::Max($stkIntro.strobe_pct * 1.5, $stkIntro.strobe_pct + 2.0), 1); pass=($ptIntro.strobe_pct -le [Math]::Max($stkIntro.strobe_pct * 1.5, $stkIntro.strobe_pct + 2.0)) },
        [PSCustomObject]@{ name="Motion Flicker vs Stock";     actual=$ptMotion.flicker;   target=[Math]::Round([Math]::Max($stkMotion.flicker * 1.35, $stkMotion.flicker + 0.5), 2);  pass=($ptMotion.flicker   -le [Math]::Max($stkMotion.flicker * 1.35, $stkMotion.flicker + 0.5)) },
        [PSCustomObject]@{ name="Motion Tile-P95 vs Stock";    actual=$ptMotion.tile_p95;  target=[Math]::Round([Math]::Max($stkMotion.tile_p95 * 1.35, $stkMotion.tile_p95 + 1.0), 2); pass=($ptMotion.tile_p95 -le [Math]::Max($stkMotion.tile_p95 * 1.35, $stkMotion.tile_p95 + 1.0)) },
        [PSCustomObject]@{ name="Motion Strobe% vs Stock";     actual=$ptMotion.strobe_pct;target=[Math]::Round([Math]::Max($stkMotion.strobe_pct * 1.5, $stkMotion.strobe_pct + 2.0), 1); pass=($ptMotion.strobe_pct -le [Math]::Max($stkMotion.strobe_pct * 1.5, $stkMotion.strobe_pct + 2.0)) },
        [PSCustomObject]@{ name="Full Dropouts vs Stock";      actual=$ptFull.dropouts;    target=$dropTarget;                                                                          pass=($ptFull.dropouts    -le $dropTarget) },
        [PSCustomObject]@{ name=$diffGateName;                 actual=[Math]::Round($gatedGridDiff,2); target=20.0;                                                                     pass=($gatedGridDiff      -le 20.0) }
    )
    $scFails = @($gates | Where-Object { -not $_.pass }).Count
    $totalFailed += $scFails

    Write-Host ("`n[{0}] frames: Stock={1} NEE-AT={2} | 16x9 RGB diff vs Stock: avg={3:F2} max={4:F2} (at live idx {5})" -f $sc, $stkFrames.Count, $ptFrames.Count, $avgGridDiff, $maxGridDiff, $worstDiffIdx)
    Write-Host ("  INTRO  Stock : luma={0,5:F1} flk={1,5:F2} p95={2,5:F2} maxT={3,5:F1} strobe={4,4:F1}% pump={5,4:F2} drops={6}" -f $stkIntro.luma, $stkIntro.flicker, $stkIntro.tile_p95, $stkIntro.worst_tile, $stkIntro.strobe_pct, $stkIntro.pump_p95, $stkIntro.dropouts)
    Write-Host ("  INTRO  NEE-AT: luma={0,5:F1} flk={1,5:F2} p95={2,5:F2} maxT={3,5:F1} strobe={4,4:F1}% pump={5,4:F2} drops={6} expSpan={7:F2}x resets={8}" -f $ptIntro.luma, $ptIntro.flicker, $ptIntro.tile_p95, $ptIntro.worst_tile, $ptIntro.strobe_pct, $ptIntro.pump_p95, $ptIntro.dropouts, $ptIntro.pre_exp_span, $ptIntro.dlss_resets)
    Write-Host ("  MOTION Stock : luma={0,5:F1} flk={1,5:F2} p95={2,5:F2} maxT={3,5:F1} strobe={4,4:F1}% pump={5,4:F2} drops={6}" -f $stkMotion.luma, $stkMotion.flicker, $stkMotion.tile_p95, $stkMotion.worst_tile, $stkMotion.strobe_pct, $stkMotion.pump_p95, $stkMotion.dropouts)
    Write-Host ("  MOTION NEE-AT: luma={0,5:F1} flk={1,5:F2} p95={2,5:F2} maxT={3,5:F1} strobe={4,4:F1}% pump={5,4:F2} drops={6} expSpan={7:F2}x resets={8}" -f $ptMotion.luma, $ptMotion.flicker, $ptMotion.tile_p95, $ptMotion.worst_tile, $ptMotion.strobe_pct, $ptMotion.pump_p95, $ptMotion.dropouts, $ptMotion.pre_exp_span, $ptMotion.dlss_resets)
    foreach ($g in $gates) {
        $badge = if ($g.pass) { "PASS" } else { "FAIL" }
        Write-Host ("  [{0}] {1,-30} actual={2,-8} target<= {3}" -f $badge, $g.name, $g.actual, $g.target)
    }

    $scReport = [PSCustomObject]@{
        scene = $sc
        failed = $scFails
        stock = [PSCustomObject]@{ full = $stkFull; intro = $stkIntro; motion = $stkMotion }
        neeat = [PSCustomObject]@{ full = $ptFull;  intro = $ptIntro;  motion = $ptMotion }
        grid_diff_vs_stock = [PSCustomObject]@{ avg_mae = [Math]::Round($avgGridDiff, 3); max_mae = [Math]::Round($maxGridDiff, 3); worst_idx = $worstDiffIdx }
        gates = $gates
    }
    $scReport | ConvertTo-Json -Depth 6 | Set-Content -Path (Join-Path $scDir "gate_report.json") -Encoding UTF8
    $sceneReports += $scReport
}

$summary = [PSCustomObject]@{
    tag = $Tag
    timestamp = (Get-Date).ToString("o")
    total_failed = $totalFailed
    passed = ($totalFailed -eq 0)
    scenes = $sceneReports
}
$summaryPath = Join-Path $workRoot "gate_summary.json"
$summary | ConvertTo-Json -Depth 8 | Set-Content -Path $summaryPath -Encoding UTF8
Write-Host ("`n==================== GATE RESULT: {0} ({1} failed gates) ====================" -f $(if ($totalFailed -eq 0) { "GREEN / PASS" } else { "DEEP RED / FAIL" }), $totalFailed)
Write-Host "Report: $summaryPath"

if (-not $NoUpload -and $ApiToken) {
    Write-Host "`n[gate] Uploading stability grids & report to $ViewerUrl ..."
    $headers = @{ Authorization = "Bearer $ApiToken" }
    $baseUrl = $ViewerUrl.TrimEnd('/')
    $manifestScenes = @()
    foreach ($sc in $Scenes) {
        $scDir = Join-Path $workRoot $sc
        $stages = @()
        foreach ($item in @(
            @{ profile="grid-intro-stock";     file="grid_intro_stock.png" },
            @{ profile="grid-intro-neeat";     file="grid_intro_neeat.png" },
            @{ profile="grid-intro-hf2-neeat"; file="grid_intro_hf2_neeat.png" },
            @{ profile="grid-intro-hf2-stock"; file="grid_intro_hf2_stock.png" },
            @{ profile="grid-motion-neeat";    file="grid_motion_neeat.png" },
            @{ profile="grid-motion-hf2-neeat";file="grid_motion_hf2_neeat.png" },
            @{ profile="grid-intro-vs-stock";  file="grid_intro_vs_stock.png" },
            @{ profile="grid-motion-vs-stock"; file="grid_motion_vs_stock.png" },
            @{ profile="worst-peak-neeat";     file="worst_peak_neeat.png" }
        )) {
            $fp = Join-Path $scDir $item.file
            if (Test-Path $fp) {
                $uri = "$baseUrl/api/versions/$([Uri]::EscapeDataString("gate-$Tag"))/assets?scene=$([Uri]::EscapeDataString($sc))&file=$([Uri]::EscapeDataString($item.file))&skipIfExists=1"
                $uploaded = $null
                for ($try = 1; $try -le 3; $try++) {
                    try {
                        $uploaded = Invoke-RestMethod -Method Put -Uri $uri -Headers $headers -InFile $fp -ContentType "image/png"
                        break
                    } catch {
                        if ($try -eq 3) { Write-Warning "Upload failed for $sc/$($item.file): $_" }
                        else { Start-Sleep -Milliseconds (400 * $try) }
                    }
                }
                if ($null -ne $uploaded) {
                    $stages += [PSCustomObject]@{
                        profile = $item.profile
                        final_key = [string]$uploaded.key
                        flicker_key = ""
                        diff_ref_key = ""
                        diff_stock_key = ""
                    }
                }
            }
        }
        $manifestScenes += @{ scene = $sc; stages = $stages }
    }
    try {
        $payload = @{ tag = "gate-$Tag"; scenes = $manifestScenes; meta = $summary } | ConvertTo-Json -Depth 10
        $res = Invoke-RestMethod -Method Post -Uri "$baseUrl/api/versions" -Headers $headers -Body $payload -ContentType "application/json"
        Write-Host ("[gate] Uploaded -> {0}/?run=gate-{1}" -f $baseUrl, $Tag)
    } catch {
        Write-Warning "Manifest publish failed: $_"
    }
}

if ($totalFailed -gt 0) {
    exit 1
}
exit 0

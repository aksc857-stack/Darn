# Deterministic BEFORE/AFTER Reproduction & Numerical Gate Suite for Playtest Bugs BUG-10..BUG-16:
#   - bug10_door      : ch2-sarc0001 early spin right toward closed motel door (OMM sky-hole / ptDepth==0)
#   - bug11_hair_dof  : ch2-sarc0001 Lucia close-up DOF blur + bright white hair speckles vs Stock
#   - bug12_13_porch  : ch2-sarc0006 Room 06 shaded porch glowing yellow curb leaves + flat GI / missing corner AO
#   - bug14_sun_flash : ch2-sarc0001 walk inside -> outside motel doorway sun-off flash (per-frame luma trace)
#   - bug15_bathroom  : ch2-sarc0001 motel bathroom doorway sharp rectangular light/clip-plane cutoff (>4 clip planes)
#   - bug16_specmv    : ch2-sarc0000 & car-palms reflection SpecularMvec sync error, chrome Layer-1 poison & pan jutter
param(
    [string]$Tag = "before",
    [string[]]$Only = @("bug10_door", "bug11_hair_dof", "bug12_13_porch", "bug15_bathroom", "bug14_sun_flash", "bug16_specmv"),
    [int]$RefBurstSpp = 64
)
$ErrorActionPreference = "Stop"
$Only = @($Only | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ -ne '' })

$wsRoot    = "C:\Users\paale\Downloads\GTA.6.Recomp-InsaneRamZes"
$repoRoot  = Join-Path $wsRoot "Darner-rtxpt-v2"
$gameRoot  = Join-Path $wsRoot "Game"
$darnerExe = Join-Path $gameRoot "native\darner.exe"
$nativeDir = Join-Path $gameRoot "native"
$dxilDir12 = Join-Path $repoRoot "target\rtxpt-v2-shaders-dxr12"
$workRoot  = Join-Path $gameRoot (".tmp\rtxpt-playtest7-" + $Tag)
$testHome  = Join-Path $gameRoot ".tmp\rtxpt-test-home"
$cacheDir  = Join-Path $env:LOCALAPPDATA "darner\cache-next"
if (-not (Test-Path $cacheDir)) { $cacheDir = Join-Path $env:LOCALAPPDATA "darner\cache" }
$rrDebugDir = Join-Path $gameRoot ".tmp\dlss-rr-debug"
$dlssDir   = if (Test-Path (Join-Path $rrDebugDir "nvngx_dlssd.dll")) {
    $rrDebugDir
} else {
    $d = Join-Path $env:LOCALAPPDATA "darner\nvidia-sdk\Streamline\bin\x64"
    if (-not (Test-Path $d)) { $d = Join-Path $gameRoot "nvidia-rt\Streamline\bin\x64" }
    $d
}
$profSrc   = Join-Path $gameRoot ".tmp\rtxpt-clean-saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SettingsProfileSettings~0b4e25fca06268d0"
$ch2Saves  = Join-Path $wsRoot "Chapter 2 - Can control both characters\saves"

New-Item -ItemType Directory -Force -Path $workRoot | Out-Null

function Stage-Ch2Save {
    param([string]$SarcPat, [string]$TmpData)
    if (Test-Path $TmpData) { Remove-Item -Recurse -Force $TmpData }
    $dstSave = Join-Path $TmpData "7952987A\saves"
    New-Item -ItemType Directory -Force -Path (Split-Path $dstSave) | Out-Null
    Copy-Item -Recurse -Force $ch2Saves $dstSave
    Get-ChildItem -Recurse -Directory $TmpData | Where-Object { $_.Name -match '^SARC\d+' -and $_.Name -notmatch $SarcPat } | Remove-Item -Recurse -Force
    $profDst = Join-Path $TmpData "7952987A\saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SettingsProfileSettings~0b4e25fca06268d0"
    if ((Test-Path $profSrc) -and -not (Test-Path $profDst)) {
        Copy-Item -Recurse -Force $profSrc $profDst
    }
}

function Invoke-LiveSession {
    param(
        [string]$SubName,
        [string]$SarcPat,
        [scriptblock]$RunBatches,
        [hashtable]$ExtraEnv = @{},
        [string[]]$ExtraInputLines = @()
    )
    $dir = Join-Path $workRoot $SubName
    if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $tmpData = Join-Path $dir "data"
    Stage-Ch2Save -SarcPat $SarcPat -TmpData $tmpData

    $inputScript = Join-Path $dir "boot-only.txt"
    $inLines = @(
        "10s press A 200",
        "14s press A 200",
        "18s press A 200",
        "22s press A 200"
    ) + $ExtraInputLines
    $inLines | Set-Content -Path $inputScript -Encoding ASCII

    $ctrlPath = Join-Path $dir "ctrl.txt"
    $ackPath  = Join-Path $dir "ctrl.ack.json"
    $logPath  = Join-Path $dir "run.log"
    $errPath  = Join-Path $dir "run.err.log"

    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $darnerExe
    $psi.Arguments = ""
    $psi.WorkingDirectory = $nativeDir
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $false
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true

    $psi.EnvironmentVariables.Remove("DARNER_ENGINE")
    $psi.EnvironmentVariables["DARNER_GAME_DIR"] = $gameRoot
    $psi.EnvironmentVariables["DARNER_HOME"] = $testHome
    $psi.EnvironmentVariables["DARNER_DATA_DIR"] = $tmpData
    if (Test-Path $cacheDir) { $psi.EnvironmentVariables["DARNER_CACHE_DIR"] = $cacheDir }
    $psi.EnvironmentVariables["DARNER_FIRST_START_PRELOAD"] = "0"
    $psi.EnvironmentVariables["DARNER_WARM_SHARED"] = "0"
    $psi.EnvironmentVariables["DARNER_FRAME_RATE"] = "1000"
    $psi.EnvironmentVariables["DARNER_SKIP_START"] = "1"
    $psi.EnvironmentVariables["DARNER_SKIP_INTRO"] = "2"
    $psi.EnvironmentVariables["DARNER_POSTFX_GRID"] = "1"
    $psi.EnvironmentVariables["DARNER_RR"] = "1"
    $psi.EnvironmentVariables["DARNER_UPSCALER"] = "dlss"
    $psi.EnvironmentVariables["DARNER_UPSCALER_SCALE"] = "performance"
    if (Test-Path $dlssDir) {
        $psi.EnvironmentVariables["DARNER_DLSS_PATH"] = $dlssDir
        $psi.EnvironmentVariables["DARNER_STREAMLINE_DIR"] = $dlssDir
    }
    $psi.EnvironmentVariables["DARNER_SKIP_BINK"] = "1"
    $psi.EnvironmentVariables["DARNER_SKIP_TO_IIS"] = "1"
    $psi.EnvironmentVariables["DARNER_INPUT_SCRIPT"] = $inputScript
    $psi.EnvironmentVariables["DARNER_RTXPT_V2"] = "ultra"
    $psi.EnvironmentVariables["DARNER_RTXPT_V2_PROFILE"] = "neeat"
    $psi.EnvironmentVariables["DARNER_RTXPT_V2_LIVE"] = "1"
    $psi.EnvironmentVariables["DARNER_RTXPT_V2_CONTROL_FILE"] = $ctrlPath
    $psi.EnvironmentVariables["DARNER_RTXPT_V2_REF_BURST_SPP"] = "$RefBurstSpp"
    $psi.EnvironmentVariables["DARNER_RTXPT_V2_SHADERS"] = $dxilDir12
    $psi.EnvironmentVariables["DARNER_RTXPT_V2_LOG_LIGHTS"] = "1"
    $psi.EnvironmentVariables.Remove("DARNER_RTXPT_V2_SUITE")
    $psi.EnvironmentVariables.Remove("DARNER_RTXPT_V2_FREEZE")
    foreach ($k in $ExtraEnv.Keys) { $psi.EnvironmentVariables[$k] = $ExtraEnv[$k] }

    Write-Host "`n=== [$SubName] Launching Native ($SarcPat) -> $dir ==="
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

    $sendBatch = {
        param([int]$Seq, [string[]]$Lines, [int]$Sec = 180)
        $body = (@("seq $Seq") + $Lines) -join "`n"
        $tmp = "$ctrlPath.tmp"
        [System.IO.File]::WriteAllText($tmp, $body + "`n")
        Move-Item -Force -Path $tmp -Destination $ctrlPath
        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        while ($sw.Elapsed.TotalSeconds -lt $Sec) {
            if ($proc.HasExited) { throw "darner.exe exited ($($proc.ExitCode)) waiting seq=$Seq" }
            if (Test-Path $ackPath) {
                try {
                    $ack = Get-Content -Raw $ackPath | ConvertFrom-Json
                    if ([int]$ack.seq -eq $Seq) {
                        Write-Host ("  [seq={0,2}] frame={1,4} profile={2,-10} fps={3,5:N1} spinErr={4,5:F2} elapsed={5:N0}ms" -f $ack.seq, $ack.frame, $ack.profile, $ack.fps, $ack.spin_err_deg, $ack.elapsed_ms)
                        return $ack
                    }
                } catch {}
            }
            Start-Sleep -Milliseconds 50
        }
        throw "Timed out waiting seq=$Seq in $SubName"
    }

    try {
        & $RunBatches $dir $sendBatch
    } finally {
        try { if (-not $proc.HasExited) { $proc.Kill() } } catch {}
        try { $proc.WaitForExit(3000) } catch {}
        Unregister-Event -SourceIdentifier $outEv.Name -ErrorAction SilentlyContinue
        Unregister-Event -SourceIdentifier $errEv.Name -ErrorAction SilentlyContinue
        [System.IO.File]::WriteAllText($logPath, $outSb.ToString())
        [System.IO.File]::WriteAllText($errPath, $errSb.ToString())
    }
    return $dir
}

# 1. BUG-10: Motel door sky-hole turning right (-68 deg) immediately when fridge cutscene hands control over
if ($Only -contains "bug10_door") {
    $d10 = Invoke-LiveSession -SubName "bug10_door" -SarcPat "^SARC0001" -RunBatches {
        param($dir, $send)
        # Wait 250 frames (right as intro fridge cutscene ends), spin RIGHT (-68 deg) onto blue motel door, walk close!
        $null = & $send 1 @(
            "profile neeat",
            "wait 250",
            "spin -68 6 $(Join-Path $dir 'door_spin_neeat') 0.85",
            "walk 0.0 0.85 65 4 $(Join-Path $dir 'door_walk_neeat')",
            "wait 15",
            "shot $(Join-Path $dir 'door_neeat_early.png')",
            "dump $(Join-Path $dir 'dump_door_neeat')"
        ) 240
        $null = & $send 2 @(
            "profile stock",
            "wait 45",
            "shot $(Join-Path $dir 'door_stock.png')"
        ) 120
        $null = & $send 3 @(
            "profile reference",
            "wait 15",
            "shot $(Join-Path $dir 'door_ref.png')"
        ) 180
    }
}

# 2. BUG-11 (close-up Lucia face/hair DOF smear + white hair speckles) + BUG-15 (motel bathroom with ceiling light ON!)
if (($Only -contains "bug11_hair_dof") -or ($Only -contains "bug15_bathroom")) {
    # Press Y (Triangle = "TURN ON" bathroom light switch right beside Lucia after fridge cutscene at ~28-29s!)
    $d11 = Invoke-LiveSession -SubName "bug11_15_motel" -SarcPat "^SARC0001" -ExtraInputLines @("29s press Y 300") -RunBatches {
        param($dir, $send)
        # Replicate exact before/bath_scout 330deg close-up on Lucia's face & dark hair (triggers close-up DOF smear + hair fireflies!)
        $null = & $send 1 @(
            "profile neeat",
            "wait 360",
            "walk -0.75 -0.35 35 0",
            "wait 15",
            "spin -30 0 - 0.85",
            "wait 25",
            "shot $(Join-Path $dir 'bug11_hair_neeat.png')",
            "dump $(Join-Path $dir 'dump_bug11_neeat')"
        ) 240
        $null = & $send 2 @(
            "profile stock",
            "wait 45",
            "shot $(Join-Path $dir 'bug11_hair_stock.png')"
        ) 120
        $null = & $send 3 @(
            "profile reference",
            "wait 15",
            "shot $(Join-Path $dir 'bug11_hair_ref.png')"
        ) 180
        # Walk past kitchenette brown partition wall toward bed/couch, turn LEFT into open bathroom doorway, step close!
        $null = & $send 4 @(
            "profile neeat",
            "spin 15 0 - 0.85",
            "walk 0.0 0.90 75 0",
            "spin 135 0 - 0.85",
            "walk 0.0 0.80 42 0",
            "wait 25",
            "shot $(Join-Path $dir 'bug15_bath_neeat.png')",
            "dump $(Join-Path $dir 'dump_bug15_neeat')"
        ) 240
        $null = & $send 5 @(
            "profile stock",
            "wait 45",
            "shot $(Join-Path $dir 'bug15_bath_stock.png')"
        ) 120
        $null = & $send 6 @(
            "profile reference",
            "wait 15",
            "shot $(Join-Path $dir 'bug15_bath_ref.png')"
        ) 180
    }
}

# 3. BUG-12 (glowing yellow curb leaves) + BUG-13 (flat shaded outdoor porch GI & corner AO)
if ($Only -contains "bug12_13_porch") {
    $d12 = Invoke-LiveSession -SubName "bug12_13_porch" -SarcPat "^SARC0006" -RunBatches {
        param($dir, $send)
        $null = & $send 1 @(
            "profile neeat",
            "wait 360",
            "shot $(Join-Path $dir 'porch_spawn_neeat.png')",
            "spin -35 0 - 0.85",
            "pitch -18 0 - 0.85",
            "wait 25",
            "shot $(Join-Path $dir 'porch_curb_neeat.png')",
            "dump $(Join-Path $dir 'dump_porch_neeat')"
        ) 240
        $null = & $send 2 @(
            "profile stock",
            "wait 45",
            "shot $(Join-Path $dir 'porch_curb_stock.png')"
        ) 120
        $null = & $send 3 @(
            "profile reference",
            "wait 15",
            "shot $(Join-Path $dir 'porch_curb_ref.png')"
        ) 180
    }
}

# 4. BUG-14 (walk inside -> outside motel doorway sun-off flash) + BUG-12/13 (shaded Room 06 porch & glowing curb leaves!)
if ($Only -contains "bug14_sun_flash") {
    $stabDirN = Join-Path $workRoot "bug14_sun_flash\stab_neeat"
    $stabDirS = Join-Path $workRoot "bug14_sun_flash\stab_stock"
    New-Item -ItemType Directory -Force -Path $stabDirN, $stabDirS | Out-Null
    $stabLogN = Join-Path $stabDirN "stability.jsonl"
    $stabLogS = Join-Path $stabDirS "stability.jsonl"
    # Lock both NEE-AT and Stock to 30 FPS (like gate.ps1) so walk-out distance & doorway crossing frame match 1:1!
    $d14n = Invoke-LiveSession -SubName "bug14_neeat" -SarcPat "^SARC0001" -ExtraEnv @{
        "DARNER_STABILITY_LOG" = $stabLogN
        "DARNER_FRAME_RATE"    = "30"
    } -RunBatches {
        param($dir, $send)
        # Spin RIGHT (-53 deg = dead center on blue entrance door!) and walk straight through door onto shaded Room 06 porch!
        $null = & $send 1 @(
            "profile neeat",
            "wait 340",
            "spin -53 0 - 0.85",
            "wait 15",
            "walk 0.0 0.90 280 28 $(Join-Path $dir 'walkout_neeat')",
            "wait 20",
            "spin -135 0 - 0.85",
            "pitch -15 0 - 0.85",
            "wait 25",
            "shot $(Join-Path $dir 'shaded_porch_neeat.png')",
            "profile stock",
            "wait 45",
            "shot $(Join-Path $dir 'shaded_porch_stock.png')",
            "profile reference",
            "wait 15",
            "shot $(Join-Path $dir 'shaded_porch_ref.png')"
        ) 360
    }
    $d14s = Invoke-LiveSession -SubName "bug14_stock" -SarcPat "^SARC0001" -ExtraEnv @{
        "DARNER_STABILITY_LOG" = $stabLogS
        "DARNER_FRAME_RATE"    = "30"
    } -RunBatches {
        param($dir, $send)
        $null = & $send 1 @(
            "profile stock",
            "wait 340",
            "spin -53 0 - 0.85",
            "wait 15",
            "walk 0.0 0.90 280 28 $(Join-Path $dir 'walkout_stock')",
            "wait 20",
            "shot $(Join-Path $dir 'outside_stock.png')"
        ) 240
    }
}

# 5. BUG-16 (SpecularMvec on ch2-sarc0000 & car-palms)
if ($Only -contains "bug16_specmv") {
    & (Join-Path $repoRoot "scripts\verify-specmv-motion.ps1") -Scene ch2-sarc0000 -Tag ("bug16-sarc0000-" + $Tag) -IntroSettleFrames 360
    & (Join-Path $repoRoot "scripts\verify-specmv-motion.ps1") -Scene car-palms -Tag ("bug16-carpalms-" + $Tag) -IntroSettleFrames 360
}

Write-Host "`n[verify-playtest-7bugs] DONE -> $workRoot"
& (Join-Path $repoRoot "scripts\analyze-playtest-7bugs.ps1") -Tag $Tag -SpecMvTag $Tag

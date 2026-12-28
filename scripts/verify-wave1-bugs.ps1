# Deterministic BEFORE/AFTER Reproduction & Numerical Gate Suite for Wave-1 Bugs:
#   - bug27_belowdeck_drop : bridge-water walk under wooden stilt deck + pitch up/spin (triggers V2CamMloProbeCS
#                            through-floor MLO false positive -> full Sun/Sky lighting blackout!)
#   - bug31_trees_island   : bridge-water under-deck view facing palms & distant coastal island (2.5x distant
#                            matId==5 blowout + SHaRC Sky-NEE energy creation + 64cm backlit leaf skip)
#   - bug30_tiles_glaze    : ch1-sarc0010 bathroom ceramic tiles specular glaze-vs-matte contrast parity vs Stock
param(
    [string]$Tag = "before",
    [string[]]$Only = @("bug27_31_belowdeck", "bug30_tiles"),
    [int]$RefBurstSpp = 64
)
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing
$Only = @($Only | ForEach-Object { $_ -split ',' } | ForEach-Object { $_.Trim() } | Where-Object { $_ -ne '' })

$wsRoot    = "C:\Users\paale\Downloads\GTA.6.Recomp-InsaneRamZes"
$repoRoot  = Join-Path $wsRoot "Darner-rtxpt-v2"
$gameRoot  = Join-Path $wsRoot "Game"
$darnerExe = Join-Path $gameRoot "native\darner.exe"
$nativeDir = Join-Path $gameRoot "native"
$dxilDir12 = Join-Path $repoRoot "target\rtxpt-v2-shaders-dxr12"
$workRoot  = Join-Path $gameRoot (".tmp\rtxpt-wave1-" + $Tag)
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
$ch1Saves  = Join-Path $wsRoot "Chapter 1 Missions 1-19\saves"

New-Item -ItemType Directory -Force -Path $workRoot | Out-Null

function Stage-SceneData {
    param([string]$Scene, [string]$TmpData)
    if (Test-Path $TmpData) { Remove-Item -Recurse -Force $TmpData }
    if ($Scene -eq "bridge-water") {
        Copy-Item -Recurse -Force (Join-Path $gameRoot "rr-fixtures\bridge-water") $TmpData
    } else {
        $dstSave = Join-Path $TmpData "7952987A\saves"
        New-Item -ItemType Directory -Force -Path (Split-Path $dstSave) | Out-Null
        Copy-Item -Recurse -Force $ch1Saves $dstSave
        Get-ChildItem -Recurse -Directory $TmpData | Where-Object { $_.Name -match '^SARC\d+' -and $_.Name -notmatch '^SARC0010' } | Remove-Item -Recurse -Force
        $profDst = Join-Path $TmpData "7952987A\saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SettingsProfileSettings~0b4e25fca06268d0"
        if ((Test-Path $profSrc) -and -not (Test-Path $profDst)) {
            Copy-Item -Recurse -Force $profSrc $profDst
        }
    }
}

function Invoke-LiveSession {
    param(
        [string]$SubName,
        [string]$Scene,
        [scriptblock]$RunBatches,
        [hashtable]$ExtraEnv = @{}
    )
    $dir = Join-Path $workRoot $SubName
    if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
    New-Item -ItemType Directory -Force -Path $dir | Out-Null
    $tmpData = Join-Path $dir "data"
    Stage-SceneData -Scene $Scene -TmpData $tmpData

    $inputScript = Join-Path $dir "boot-only.txt"
    @(
        "10s press A 200",
        "14s press A 200",
        "18s press A 200",
        "22s press A 200"
    ) | Set-Content -Path $inputScript -Encoding ASCII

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
    $psi.EnvironmentVariables.Remove("DARNER_RTXPT_V2_SUITE")
    $psi.EnvironmentVariables.Remove("DARNER_RTXPT_V2_FREEZE")
    foreach ($k in $ExtraEnv.Keys) { $psi.EnvironmentVariables[$k] = $ExtraEnv[$k] }

    Write-Host "`n=== [$SubName] Launching Native ($Scene) -> $dir ==="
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
        try { [void]$proc.WaitForExit(3000) } catch {}
        Unregister-Event -SourceIdentifier $outEv.Name -ErrorAction SilentlyContinue
        Unregister-Event -SourceIdentifier $errEv.Name -ErrorAction SilentlyContinue
        [System.IO.File]::WriteAllText($logPath, $outSb.ToString())
        [System.IO.File]::WriteAllText($errPath, $errSb.ToString())
    }
    return $dir
}

function Score-StabilityTrace {
    param([string]$JsonlPath, [string]$Label, [string]$ModeFilter = "", [int]$StartFrame = 360)
    if (-not (Test-Path $JsonlPath)) {
        Write-Host "  [$Label] MISSING stability.jsonl"
        return $null
    }
    $rows = Get-Content $JsonlPath | ForEach-Object {
        try { $_ | ConvertFrom-Json } catch { $null }
    } | Where-Object {
        $null -ne $_ -and [int]$_.frame -ge $StartFrame -and ($ModeFilter -eq "" -or $_.mode -eq $ModeFilter)
    }
    if ($rows.Count -lt 10) {
        Write-Host "  [$Label] Too few rows ($($rows.Count))"
        return $null
    }
    $worst1FrDrop = 0.0; $worst1FrFrame = 0
    $worstValley = 0.0; $worstValleyFrame = 0
    $strobeFrames = 0; $blackoutFrames = 0; $dropCnt = 0
    $maxAbsFlk = 0.0; $maxStrobePct = 0.0
    for ($i = 1; $i -lt $rows.Count; $i++) {
        $prev = [double]$rows[$i - 1].luma
        $cur  = [double]$rows[$i].luma
        $d1   = $cur - $prev
        if ($d1 -lt $worst1FrDrop) { $worst1FrDrop = $d1; $worst1FrFrame = [int]$rows[$i].frame }
        if ($i -ge 5 -and $i -lt ($rows.Count - 5)) {
            $baseL = 0.5 * ([double]$rows[$i - 5].luma + [double]$rows[$i + 5].luma)
            $val = $cur - $baseL
            if ($val -lt $worstValley) { $worstValley = $val; $worstValleyFrame = [int]$rows[$i].frame }
            if ($val -lt -12.0) { $blackoutFrames++ }
        }
        $flk = [double]$rows[$i].flicker
        if ($flk -gt $maxAbsFlk) { $maxAbsFlk = $flk }
        $sp = [double]$rows[$i].strobe_pct
        if ($sp -gt $maxStrobePct) { $maxStrobePct = $sp }
        if ($sp -gt 10.0) { $strobeFrames++ }
        if ([int]$rows[$i].dropout -gt 0) { $dropCnt++ }
    }
    Write-Host ("  [{0,-8}] n={1} worst1FrDrop={2,6:F2}@f{3} worstValley={4,6:F2}@f{5} blackoutFr={6} strobe>10%={7} maxStrobe={8,4:F1}% drops={9} maxFlk={10,5:F2}" -f $Label, $rows.Count, $worst1FrDrop, $worst1FrFrame, $worstValley, $worstValleyFrame, $blackoutFrames, $strobeFrames, $maxStrobePct, $dropCnt, $maxAbsFlk)
    return [pscustomobject]@{
        Label = $Label; N = $rows.Count; Worst1FrDrop = $worst1FrDrop; WorstValley = $worstValley;
        BlackoutFrames = $blackoutFrames; StrobeFrames = $strobeFrames; MaxStrobePct = $maxStrobePct; Drops = $dropCnt; MaxFlk = $maxAbsFlk
    }
}

function Score-BoxStats {
    param([string]$ImgPath, [double]$nx, [double]$ny, [double]$nw, [double]$nh)
    $bmp = [System.Drawing.Bitmap]::new($ImgPath)
    try {
        $x0 = [int][Math]::Floor($nx * $bmp.Width); $y0 = [int][Math]::Floor($ny * $bmp.Height)
        $x1 = [int][Math]::Ceiling(($nx + $nw) * $bmp.Width); $y1 = [int][Math]::Ceiling(($ny + $nh) * $bmp.Height)
        $vals = New-Object System.Collections.Generic.List[double]
        $gradSum = 0.0; $gradCnt = 0; $sum = 0.0; $brightPx = 0
        for ($y = $y0; $y -lt $y1; $y += 2) {
            for ($x = $x0; $x -lt $x1; $x += 2) {
                $c = $bmp.GetPixel($x, $y)
                $l = 0.2126 * $c.R + 0.7152 * $c.G + 0.0722 * $c.B
                $vals.Add($l); $sum += $l
                if ($l -gt 140.0) { $brightPx++ }
                if ($x + 2 -lt $x1) {
                    $c2 = $bmp.GetPixel($x + 2, $y)
                    $l2 = 0.2126 * $c2.R + 0.7152 * $c2.G + 0.0722 * $c2.B
                    $gradSum += [Math]::Abs($l2 - $l); $gradCnt++
                }
            }
        }
        $vals.Sort()
        $n = $vals.Count
        return [pscustomobject]@{
            Mean = $sum / [Math]::Max($n, 1)
            P50  = $vals[[int]($n * 0.50)]
            P95  = $vals[[int]($n * 0.95)]
            P99  = $vals[[int]($n * 0.99)]
            Span = $vals[[int]($n * 0.99)] - $vals[[int]($n * 0.50)]
            Grad = $gradSum / [Math]::Max($gradCnt, 1)
            BrightPct = 100.0 * $brightPx / [Math]::Max($n, 1)
        }
    } finally { $bmp.Dispose() }
}

# 1. BUG-27 (Below-deck periodic full lighting dropout) + BUG-31 (Under-deck bright palms & distant island)
if ($Only -contains "bug27_31_belowdeck") {
    $stabN = Join-Path $workRoot "bug27_neeat\stability.jsonl"
    $stabS = Join-Path $workRoot "bug27_stock\stability.jsonl"

    $dN = Invoke-LiveSession -SubName "bug27_neeat" -Scene "bridge-water" -ExtraEnv @{
        "DARNER_STABILITY_LOG" = $stabN
        "DARNER_FRAME_RATE"    = "30"
    } -RunBatches {
        param($dir, $send)
        # Walk straight forward under the wooden stilt house deck, pitch up toward the deck floor (MLO upstairs!),
        # walk sideways & spin 180 to look out from under the deck toward the palms and distant island!
        $null = & $send 1 @(
            "profile neeat",
            "wait 340",
            "walk 0.0 0.90 150 10 $(Join-Path $dir 'underdeck_walk_neeat')",
            "pitch 18 6 $(Join-Path $dir 'underdeck_pitch_neeat') 0.85",
            "spin 180 12 $(Join-Path $dir 'underdeck_spin_neeat') 0.85",
            "pitch -14 0 - 0.85",
            "wait 20",
            "shot $(Join-Path $dir 'underdeck_view_neeat.png')"
        ) 300
        $null = & $send 2 @(
            "profile stock",
            "wait 45",
            "shot $(Join-Path $dir 'underdeck_view_stock.png')"
        ) 120
        $null = & $send 3 @(
            "profile reference",
            "wait 15",
            "shot $(Join-Path $dir 'underdeck_view_ref.png')"
        ) 180
    }

    $dS = Invoke-LiveSession -SubName "bug27_stock" -Scene "bridge-water" -ExtraEnv @{
        "DARNER_STABILITY_LOG" = $stabS
        "DARNER_FRAME_RATE"    = "30"
    } -RunBatches {
        param($dir, $send)
        $null = & $send 1 @(
            "profile stock",
            "wait 340",
            "walk 0.0 0.90 150 10 $(Join-Path $dir 'underdeck_walk_stock')",
            "pitch 18 6 $(Join-Path $dir 'underdeck_pitch_stock') 0.85",
            "spin 180 12 $(Join-Path $dir 'underdeck_spin_stock') 0.85",
            "wait 10"
        ) 300
    }

    Write-Host "`n=== BUG-27 BELOW-DECK LIGHTING DROPOUT SCORECARD [$Tag] (gameplay frame>=450) ==="
    $sN = Score-StabilityTrace -JsonlPath $stabN -Label "NEE-AT" -ModeFilter "neeat" -StartFrame 450
    $sS = Score-StabilityTrace -JsonlPath $stabS -Label "Stock"  -ModeFilter "stock" -StartFrame 450
    $carryWarns = (Select-String -Path (Join-Path $dN "run.log") -Pattern "stage3_carry empty" -ErrorAction SilentlyContinue).Count
    Write-Host "  stage3_carry empty warnings (NEE-AT): $carryWarns"
    if ($null -ne $sN -and $null -ne $sS) {
        $pass27 = ($sN.WorstValley -ge ($sS.WorstValley - 10.0)) -and ($sN.BlackoutFrames -le ($sS.BlackoutFrames + 2))
        Write-Host ("  [BUG-27 GATE] {0} (NEE-AT valley={1:F2}, blackouts={2} vs Stock valley={3:F2}, blackouts={4})" -f $(if($pass27){"PASS"}else{"FAIL RED"}), $sN.WorstValley, $sN.BlackoutFrames, $sS.WorstValley, $sS.BlackoutFrames)
    }

    Write-Host "`n=== BUG-27/31 UNDER-DECK FOREGROUND & DISTANT ISLAND SCORECARD [$Tag] ==="
    foreach ($mode in @(@("Stock","underdeck_view_stock.png"), @("NEE-AT","underdeck_view_neeat.png"), @("Ref","underdeck_view_ref.png"))) {
        $p = Join-Path $dN $mode[1]
        if (Test-Path $p) {
            $fg = Score-BoxStats $p 0.05 0.45 0.90 0.50
            $isl = Score-BoxStats $p 0.42 0.20 0.24 0.14
            Write-Host ("  [{0,-6}] UnderDeckFG={1,5:F1} (P50={2,5:F1}) | DistantIsland={3,5:F1} (P95={4,5:F1})" -f $mode[0], $fg.Mean, $fg.P50, $isl.Mean, $isl.P95)
        }
    }
}

# 2. BUG-30 (Bathroom ceramic tile shinyness/glaze contrast on ch1-sarc0010)
if ($Only -contains "bug30_tiles") {
    $d30 = Invoke-LiveSession -SubName "bug30_tiles" -Scene "ch1-sarc0010" -RunBatches {
        param($dir, $send)
        $null = & $send 1 @(
            "profile neeat",
            "wait 450",
            "shot $(Join-Path $dir 'tiles_neeat.png')",
            "profile stock",
            "wait 45",
            "shot $(Join-Path $dir 'tiles_stock.png')",
            "profile reference",
            "wait 15",
            "shot $(Join-Path $dir 'tiles_ref.png')"
        ) 300
    }
    Write-Host "`n=== BUG-30 BATHROOM CERAMIC TILE GLAZE CONTRAST SCORECARD [$Tag] ==="
    # Green ceramic tile wall ROI right behind Jason's shoulder in ch1-sarc0010
    foreach ($mode in @(@("Stock","tiles_stock.png"), @("NEE-AT","tiles_neeat.png"), @("Ref","tiles_ref.png"))) {
        $p = Join-Path $d30 $mode[1]
        if (Test-Path $p) {
            $t = Score-BoxStats $p 0.55 0.55 0.40 0.40
            Write-Host ("  [{0,-6}] TileWall Mean={1,5:F1} P50={2,5:F1} P95={3,5:F1} P99={4,5:F1} SpecSpan(P99-P50)={5,5:F1} hGrad={6,4:F2}" -f $mode[0], $t.Mean, $t.P50, $t.P95, $t.P99, $t.Span, $t.Grad)
        }
    }
}

Write-Host "`n[verify-wave1-bugs] DONE -> $workRoot"

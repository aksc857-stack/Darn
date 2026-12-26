# Ruthless Deterministic Oracle & Temporal Reproduction Suite for ch2-sarc0001 Motel Bugs:
#   1. Walk through doorway toward bed & lamps (issue_motel_walk_lights):
#      Captures 16 frames DURING walking (NEE-AT vs Stock), detects teleported/nuclear lights
#      (16x9 grid hotspot detector vs Stock), extreme brightness swings, arrival 12-frame
#      flicker + DFT temporal frequency spectrogram, nightstand glass & white cup blowout.
#   2. Motel green curtains (issue_motel_curtains_mat5):
#      Direct view in NEE-AT vs Stock vs Reference (green translucency ratio, MAE, 12-frame flicker).
#   3. Back frosted kitchen window (issue_motel_backwin_boiling):
#      LIVE (UNFROZEN!) 12-frame static boiling + 12-frame live pan boiling (NEE-AT vs Stock)
#      with exact window-ROI temporal noise metrics + DFT frequency spectrogram.
#   4. -UploadEvidence publishes all temporal curves, DFT spectrograms, multi-frame screenshots,
#      and repro scripts to https://rtxpt.deployyy.app and prints the server's run-to-run
#      comparison report immediately!
param(
    [string]$Tag = "motel-before",
    [int]$IntroSettleFrames = 450,
    [int]$RefBurstSpp = 64,
    [switch]$UploadEvidence,
    [switch]$ScoreOnly,
    [string]$ViewerUrl = "https://rtxpt.deployyy.app",
    [string]$ApiToken = $env:RTXPT_VIEWER_TOKEN
)
$ErrorActionPreference = "Stop"
if (-not $ApiToken) { $ApiToken = "rtxpt_ba1aa6e2de04248bead2fce230f628f15a7c328fc79276cc" }

$wsRoot    = "C:\Users\paale\Downloads\GTA.6.Recomp-InsaneRamZes"
$repoRoot  = Join-Path $wsRoot "Darner-rtxpt-v2"
$gameRoot  = Join-Path $wsRoot "Game"
$darnerExe = Join-Path $gameRoot "native\darner.exe"
$nativeDir = Join-Path $gameRoot "native"
$dxilDir12 = Join-Path $repoRoot "target\rtxpt-v2-shaders-dxr12"
$workDir   = Join-Path $gameRoot (".tmp\rtxpt-oracle-motel-" + $Tag)
$tmpData   = Join-Path $workDir "data"
$testHome  = Join-Path $gameRoot ".tmp\rtxpt-test-home"
$cacheDir  = Join-Path $env:LOCALAPPDATA "darner\cache-next"
if (-not (Test-Path $cacheDir)) { $cacheDir = Join-Path $env:LOCALAPPDATA "darner\cache" }
$dlssDir   = Join-Path $env:LOCALAPPDATA "darner\nvidia-sdk\Streamline\bin\x64"
if (-not (Test-Path $dlssDir)) { $dlssDir = Join-Path $gameRoot "nvidia-rt\Streamline\bin\x64" }
$profSrc   = Join-Path $gameRoot ".tmp\rtxpt-clean-saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SettingsProfileSettings~0b4e25fca06268d0"
$ch2Saves  = Join-Path $wsRoot "Chapter 2 - Can control both characters\saves"

if (-not $ScoreOnly) {
    if (Test-Path $workDir) { Remove-Item -Recurse -Force $workDir }
    New-Item -ItemType Directory -Force -Path $workDir | Out-Null

    $dstSave = Join-Path $tmpData "7952987A\saves"
    New-Item -ItemType Directory -Force -Path (Split-Path $dstSave) | Out-Null
    Copy-Item -Recurse -Force $ch2Saves $dstSave
    Get-ChildItem -Recurse -Directory $tmpData | Where-Object { $_.Name -match '^SARC\d+' -and $_.Name -notmatch '^SARC0001' } | Remove-Item -Recurse -Force
    $profDst = Join-Path $tmpData "7952987A\saves\0009000000000001\00000000-0000-0000-0000-00007952987a\SettingsProfileSettings~0b4e25fca06268d0"
    if ((Test-Path $profSrc) -and -not (Test-Path $profDst)) {
        Copy-Item -Recurse -Force $profSrc $profDst
    }

    $inputScript = Join-Path $workDir "boot-only.txt"
@"
10s press A 200
14s press A 200
18s press A 200
22s press A 200
"@ | Set-Content -Path $inputScript -Encoding ASCII

    $ctrlPath = Join-Path $workDir "ctrl.txt"
    $ackPath  = Join-Path $workDir "ctrl.ack.json"
    $logPath  = Join-Path $workDir "oracle.log"
    $errPath  = Join-Path $workDir "oracle.err.log"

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

    function Send-Batch {
        param([System.Diagnostics.Process]$Proc, [int]$Seq, [string[]]$Lines, [int]$Sec = 240)
        $body = (@("seq $Seq") + $Lines) -join "`n"
        $tmp = "$ctrlPath.tmp"
        [System.IO.File]::WriteAllText($tmp, $body + "`n")
        Move-Item -Force -Path $tmp -Destination $ctrlPath
        $sw = [System.Diagnostics.Stopwatch]::StartNew()
        while ($sw.Elapsed.TotalSeconds -lt $Sec) {
            if ($Proc.HasExited) { throw "darner.exe exited with code $($Proc.ExitCode) waiting seq=$Seq" }
            if (Test-Path $ackPath) {
                try {
                    $ack = Get-Content -Raw $ackPath | ConvertFrom-Json
                    if ([int]$ack.seq -eq $Seq) {
                        Write-Host ("  [seq={0,2}] frame={1,4} profile={2,-12} fps={3,5:N1} spinErr={4,5:F2} elapsed={5:N0}ms" -f $ack.seq, $ack.frame, $ack.profile, $ack.fps, $ack.spin_err_deg, $ack.elapsed_ms)
                        return $ack
                    }
                } catch {}
            }
            Start-Sleep -Milliseconds 50
        }
        throw "Timed out waiting for seq=$Seq"
    }

    Write-Host "[verify-motel-oracle] Launching ch2-sarc0001 -> $workDir"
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
        $seq = 1
        # 0. Boot & settle at spawn (kitchenette looking through doorway toward bed/Jason/lamps/curtains)
        $null = Send-Batch -Proc $proc -Seq $seq -Sec 300 -Lines @(
            "profile neeat",
            "wait $IntroSettleFrames"
        )
        $seq++

        # 1. TEST A (WALK THROUGH DOORWAY TO BED & LAMPS):
        #    Step right around the kitchenette partition wall (walk 0.85 0.45 65),
        #    then walk straight into the bedroom toward the bed/Jason/lamps (walk 0.15 0.85 95).
        $null = Send-Batch -Proc $proc -Seq $seq -Lines @(
            "profile neeat",
            "wait 20",
            "shot $(Join-Path $workDir 'spawn_neeat.png')",
            "walk 0.85 0.45 65 6 $(Join-Path $workDir 'walk1_neeat')",
            "walk 0.15 0.85 95 10 $(Join-Path $workDir 'walk2_neeat')",
            "wait 18",
            "shot $(Join-Path $workDir 'bed_arr_neeat.png')",
            "flicker 12 $(Join-Path $workDir 'bed_arr_flk_neeat')",
            "dump $(Join-Path $workDir 'dump_bed_neeat')"
        )
        $seq++

        $null = Send-Batch -Proc $proc -Seq $seq -Lines @(
            "profile stock",
            "wait 40",
            "shot $(Join-Path $workDir 'bed_arr_stock.png')",
            "flicker 12 $(Join-Path $workDir 'bed_arr_flk_stock')",
            "dump $(Join-Path $workDir 'dump_bed_stock')"
        )
        $seq++

        $null = Send-Batch -Proc $proc -Seq $seq -Sec 240 -Lines @(
            "profile reference",
            "wait 12",
            "shot $(Join-Path $workDir 'bed_arr_ref.png')"
        )
        $seq++

        # Walk back out in Stock, then walk forward again in Stock for apples-to-apples walk curve vs NEE-AT
        $null = Send-Batch -Proc $proc -Seq $seq -Lines @(
            "profile stock",
            "wait 35",
            "walk -0.15 -0.85 95 0 -",
            "walk -0.85 -0.45 65 0 -",
            "wait 25",
            "shot $(Join-Path $workDir 'spawn_stock.png')",
            "walk 0.85 0.45 65 6 $(Join-Path $workDir 'walk1_stock')",
            "walk 0.15 0.85 95 10 $(Join-Path $workDir 'walk2_stock')",
            "wait 18"
        )
        $seq++

        # 2. TEST B (CURTAINS DIRECT VIEW): turn -65 deg toward right/bedroom green curtains
        $null = Send-Batch -Proc $proc -Seq $seq -Lines @(
            "profile neeat",
            "spin -65 0 - 0.85",
            "wait 35",
            "shot $(Join-Path $workDir 'curtain_neeat.png')",
            "flicker 12 $(Join-Path $workDir 'curtain_flk_neeat')",
            "dump $(Join-Path $workDir 'dump_curtain_neeat')"
        )
        $seq++

        $null = Send-Batch -Proc $proc -Seq $seq -Lines @(
            "profile stock",
            "wait 40",
            "shot $(Join-Path $workDir 'curtain_stock.png')",
            "flicker 12 $(Join-Path $workDir 'curtain_flk_stock')",
            "dump $(Join-Path $workDir 'dump_curtain_stock')"
        )
        $seq++

        $null = Send-Batch -Proc $proc -Seq $seq -Sec 240 -Lines @(
            "profile reference",
            "wait 12",
            "shot $(Join-Path $workDir 'curtain_ref.png')"
        )
        $seq++

        # 3. TEST C (FROSTED BACK WINDOW LIVE BOILING - UNFROZEN STATIC + LIVE PAN):
        #    Walk back to kitchen doorway and face the frosted back window (+185 deg from curtains)
        $null = Send-Batch -Proc $proc -Seq $seq -Lines @(
            "profile neeat",
            "spin 185 0 - 0.85",
            "walk 0.0 0.70 70 0 -",
            "wait 35",
            "shot $(Join-Path $workDir 'backwin_neeat.png')",
            "flicker 12 $(Join-Path $workDir 'backwin_flk_neeat')",
            "spin 20 12 $(Join-Path $workDir 'backwin_pan_neeat') 0.45",
            "spin -20 0 - 0.85",
            "wait 15",
            "dump $(Join-Path $workDir 'dump_backwin_neeat')"
        )
        $seq++

        $null = Send-Batch -Proc $proc -Seq $seq -Lines @(
            "profile stock",
            "wait 40",
            "shot $(Join-Path $workDir 'backwin_stock.png')",
            "flicker 12 $(Join-Path $workDir 'backwin_flk_stock')",
            "spin 20 12 $(Join-Path $workDir 'backwin_pan_stock') 0.45",
            "spin -20 0 - 0.85",
            "wait 15",
            "dump $(Join-Path $workDir 'dump_backwin_stock')"
        )
        $seq++

        Write-Host "[verify-motel-oracle] All captures finished -> scoring..."
    } finally {
        if (-not $proc.HasExited) { try { $proc.Kill() } catch {} }
        try { $proc.WaitForExit(3000) } catch {}
        try { Unregister-Event -SubscriptionId $outEv.Id -ErrorAction SilentlyContinue } catch {}
        try { Unregister-Event -SubscriptionId $errEv.Id -ErrorAction SilentlyContinue } catch {}
        [System.IO.File]::WriteAllText($logPath, $outSb.ToString())
        [System.IO.File]::WriteAllText($errPath, $errSb.ToString())
    }
}

# ==============================================================================
# Automated Temporal & Spectrogram Scoring Engine
# ==============================================================================
Add-Type -AssemblyName System.Drawing

function Compute-DftSpectrum {
    param([double[]]$Values)
    $n = $Values.Count
    if ($n -lt 2) { return [PSCustomObject]@{ Labels = @(); Power = @(); HighFreqEnergy = 0.0 } }
    $mean = ($Values | Measure-Object -Average).Average
    $centered = @($Values | ForEach-Object { $_ - $mean })
    $half = [int][Math]::Floor($n / 2)
    $labels = @()
    $power = @()
    $hfSum = 0.0
    for ($k = 1; $k -le $half; $k++) {
        $re = 0.0; $im = 0.0
        for ($t = 0; $t -lt $n; $t++) {
            $ang = -2.0 * [Math]::PI * $k * $t / $n
            $re += $centered[$t] * [Math]::Cos($ang)
            $im += $centered[$t] * [Math]::Sin($ang)
        }
        $mag = [Math]::Sqrt($re * $re + $im * $im) / ($n / 2.0)
        $cyc = [Math]::Round([double]$k / [double]$n, 2)
        $labels += ("{0:F2} cyc/f" -f $cyc)
        $power += [Math]::Round($mag, 3)
        if ($cyc -ge 0.25) { $hfSum += $mag }
    }
    return [PSCustomObject]@{ Labels = $labels; Power = $power; HighFreqEnergy = [Math]::Round($hfSum, 3) }
}

function Get-SeqMetrics {
    param([string[]]$Patterns, [double]$Rx=0, [double]$Ry=0, [double]$Rw=1, [double]$Rh=1)
    $files = @()
    foreach ($pat in $Patterns) {
        $files += @(Get-ChildItem $workDir -Filter $pat -ErrorAction SilentlyContinue | Sort-Object Name)
    }
    if ($files.Count -lt 2) {
        return [PSCustomObject]@{
            Count=$files.Count; WorstMeanD=-1; WorstP95=-1; WorstMaxD=-1; WorstPctGe15=-1; LumaSpan=-1
            Lumas=@(); FrameDeltas=@(); FrameLabels=@(); Spectrum=(Compute-DftSpectrum @())
            Files=@($files | ForEach-Object { $_.FullName })
        }
    }
    $bmps = @($files | ForEach-Object { [System.Drawing.Bitmap]::new($_.FullName) })
    $bw = $bmps[0].Width; $bh = $bmps[0].Height
    $X = [int][Math]::Floor($Rx * $bw); $Y = [int][Math]::Floor($Ry * $bh)
    $W = [Math]::Max(1, [int][Math]::Floor($Rw * $bw)); $H = [Math]::Max(1, [int][Math]::Floor($Rh * $bh))
    $worstMean = 0.0; $worstP95 = 0; $worstMax = 0.0; $worstGe15 = 0.0
    $lumas = @(); $frameDeltas = @(); $frameLabels = @()
    for ($fi = 0; $fi -lt $bmps.Count; $fi++) {
        $b = $bmps[$fi]
        $s = 0.0; $n = 0
        for ($yy = $Y; $yy -lt ($Y+$H); $yy += 8) {
            for ($xx = $X; $xx -lt ($X+$W); $xx += 8) {
                $c = $b.GetPixel($xx, $yy)
                $s += 0.2126*$c.R + 0.7152*$c.G + 0.0722*$c.B; $n++
            }
        }
        $lumas += [Math]::Round($s / [Math]::Max(1,$n), 2)
        $frameLabels += ("f{0:D2}" -f ($fi + 1))
    }
    for ($i = 1; $i -lt $bmps.Count; $i++) {
        $diffs = New-Object System.Collections.Generic.List[int]
        $sumD = 0.0; $ge15 = 0; $mx = 0
        for ($yy = $Y; $yy -lt ($Y+$H); $yy += 6) {
            for ($xx = $X; $xx -lt ($X+$W); $xx += 6) {
                $c0 = $bmps[$i-1].GetPixel($xx, $yy)
                $c1 = $bmps[$i].GetPixel($xx, $yy)
                $d = [int][Math]::Round([Math]::Abs((0.2126*($c1.R-$c0.R) + 0.7152*($c1.G-$c0.G) + 0.0722*($c1.B-$c0.B))))
                $diffs.Add($d); $sumD += $d
                if ($d -ge 15) { $ge15++ }
                if ($d -gt $mx) { $mx = $d }
            }
        }
        $diffs.Sort()
        $cnt = [Math]::Max(1, $diffs.Count)
        $meanD = $sumD / $cnt
        $p95 = $diffs[[int]($cnt * 0.95)]
        $pct15 = 100.0 * $ge15 / $cnt
        $frameDeltas += [Math]::Round($meanD, 2)
        if ($meanD -gt $worstMean) { $worstMean = $meanD }
        if ($p95 -gt $worstP95) { $worstP95 = $p95 }
        if ($mx -gt $worstMax) { $mx = $mx; $worstMax = $mx }
        if ($pct15 -gt $worstGe15) { $worstGe15 = $pct15 }
    }
    foreach ($b in $bmps) { $b.Dispose() }
    $span = ($lumas | Measure-Object -Maximum).Maximum - ($lumas | Measure-Object -Minimum).Minimum
    $spec = Compute-DftSpectrum -Values $lumas
    return [PSCustomObject]@{
        Count=$files.Count
        WorstMeanD=[Math]::Round($worstMean,2)
        WorstP95=$worstP95
        WorstMaxD=$worstMax
        WorstPctGe15=[Math]::Round($worstGe15,3)
        LumaSpan=[Math]::Round($span,2)
        Lumas=$lumas
        FrameDeltas=$frameDeltas
        FrameLabels=$frameLabels
        Spectrum=$spec
        Files=@($files | ForEach-Object { $_.FullName })
    }
}

function Get-GridHotspotDelta {
    param([string]$TestPath, [string]$StockPath)
    $a = [System.Drawing.Bitmap]::new($TestPath)
    $b = [System.Drawing.Bitmap]::new($StockPath)
    $gx = 16; $gy = 9
    $cw = [int]($a.Width / $gx); $ch = [int]($a.Height / $gy)
    $worstDelta = -999.0; $worstCell = ""; $worstA = 0.0; $worstB = 0.0
    $maeSum = 0.0; $maeCnt = 0
    for ($cy = 0; $cy -lt $gy; $cy++) {
        for ($cx = 0; $cx -lt $gx; $cx++) {
            if (($cx -le 2 -and $cy -eq 0) -or ($cx -ge 13 -and $cy -eq 8)) { continue }
            $sa = 0.0; $sb = 0.0; $n = 0
            for ($yy = $cy*$ch; $yy -lt ($cy+1)*$ch; $yy += 12) {
                for ($xx = $cx*$cw; $xx -lt ($cx+1)*$cw; $xx += 12) {
                    $ca = $a.GetPixel($xx, $yy); $cb = $b.GetPixel($xx, $yy)
                    $la = 0.2126*$ca.R + 0.7152*$ca.G + 0.0722*$ca.B
                    $lb = 0.2126*$cb.R + 0.7152*$cb.G + 0.0722*$cb.B
                    $sa += $la; $sb += $lb; $maeSum += [Math]::Abs($la - $lb); $n++; $maeCnt++
                }
            }
            $ma = $sa / [Math]::Max(1,$n); $mb = $sb / [Math]::Max(1,$n)
            $d = $ma - $mb
            if ($d -gt $worstDelta) { $worstDelta = $d; $worstCell = "$cx,$cy"; $worstA = $ma; $worstB = $mb }
        }
    }
    $a.Dispose(); $b.Dispose()
    return [PSCustomObject]@{ WorstCell=$worstCell; Delta=[Math]::Round($worstDelta,1); TestLuma=[Math]::Round($worstA,1); StockLuma=[Math]::Round($worstB,1); Mae=[Math]::Round($maeSum/[Math]::Max(1,$maeCnt),2) }
}

function Get-BoxRgb {
    param([string]$Path, [double]$Rx, [double]$Ry, [double]$Rw, [double]$Rh)
    $bmp = [System.Drawing.Bitmap]::new($Path)
    $x0 = [int]($Rx * $bmp.Width); $y0 = [int]($Ry * $bmp.Height)
    $x1 = [int](($Rx+$Rw) * $bmp.Width); $y1 = [int](($Ry+$Rh) * $bmp.Height)
    $sr=0.0; $sg=0.0; $sb=0.0; $n=0
    for ($y=$y0; $y -lt $y1; $y += 4) {
        for ($x=$x0; $x -lt $x1; $x += 4) {
            $c = $bmp.GetPixel($x,$y); $sr+=$c.R; $sg+=$c.G; $sb+=$c.B; $n++
        }
    }
    $bmp.Dispose()
    $n = [Math]::Max(1,$n)
    return [PSCustomObject]@{ R=[Math]::Round($sr/$n,1); G=[Math]::Round($sg/$n,1); B=[Math]::Round($sb/$n,1); Luma=[Math]::Round((0.2126*$sr+0.7152*$sg+0.0722*$sb)/$n,1) }
}

Write-Host "================ MOTEL ORACLE SCORECARD ($Tag) ================"
$bedHotspot  = Get-GridHotspotDelta (Join-Path $workDir "bed_arr_neeat.png") (Join-Path $workDir "bed_arr_stock.png")
$curtHotspot = Get-GridHotspotDelta (Join-Path $workDir "curtain_neeat.png") (Join-Path $workDir "curtain_stock.png")
$winHotspot  = Get-GridHotspotDelta (Join-Path $workDir "backwin_neeat.png") (Join-Path $workDir "backwin_stock.png")

$walkPatsN = if (Test-Path (Join-Path $workDir "walk1_neeat_w01.png")) { @("walk1_neeat_*.png", "walk2_neeat_*.png") } else { @("walk_bed_neeat_*.png") }
$walkPatsS = if (Test-Path (Join-Path $workDir "walk1_stock_w01.png")) { @("walk1_stock_*.png", "walk2_stock_*.png") } else { @("walk_bed_stock_*.png") }

$walkNeeat = Get-SeqMetrics -Patterns $walkPatsN
$walkStock = Get-SeqMetrics -Patterns $walkPatsS
$bedFlkN   = Get-SeqMetrics -Patterns @("bed_arr_flk_neeat_*.png")
$bedFlkS   = Get-SeqMetrics -Patterns @("bed_arr_flk_stock_*.png")
$curtFlkN  = Get-SeqMetrics -Patterns @("curtain_flk_neeat_*.png")
$curtFlkS  = Get-SeqMetrics -Patterns @("curtain_flk_stock_*.png")
$winFlkN   = Get-SeqMetrics -Patterns @("backwin_flk_neeat_*.png") -Rx 0.15 -Ry 0.08 -Rw 0.55 -Rh 0.45
$winFlkS   = Get-SeqMetrics -Patterns @("backwin_flk_stock_*.png") -Rx 0.15 -Ry 0.08 -Rw 0.55 -Rh 0.45
$winPanN   = Get-SeqMetrics -Patterns @("backwin_pan_neeat_*.png") -Rx 0.10 -Ry 0.08 -Rw 0.65 -Rh 0.48
$winPanS   = Get-SeqMetrics -Patterns @("backwin_pan_stock_*.png") -Rx 0.10 -Ry 0.08 -Rw 0.65 -Rh 0.48

$curtRgbS = Get-BoxRgb (Join-Path $workDir "curtain_stock.png") 0.25 0.15 0.55 0.65
$curtRgbN = Get-BoxRgb (Join-Path $workDir "curtain_neeat.png") 0.25 0.15 0.55 0.65
$curtRgbR = Get-BoxRgb (Join-Path $workDir "curtain_ref.png")   0.25 0.15 0.55 0.65
$curtGreenRatio = [Math]::Round($curtRgbN.G / [Math]::Max(1.0, $curtRgbS.G), 3)

Write-Host ("1. BED ARRIVAL HOTSPOT : cell={0} NEE-AT={1} vs Stock={2} (delta={3:+#.0;-#.0}) MAE={4}" -f $bedHotspot.WorstCell, $bedHotspot.TestLuma, $bedHotspot.StockLuma, $bedHotspot.Delta, $bedHotspot.Mae)
Write-Host ("   WALK TO BED LUMAS   : NEE-AT span={0} hfSpec={1} [{2}]" -f $walkNeeat.LumaSpan, $walkNeeat.Spectrum.HighFreqEnergy, ($walkNeeat.Lumas -join ","))
Write-Host ("   WALK TO BED LUMAS   : STOCK  span={0} hfSpec={1} [{2}]" -f $walkStock.LumaSpan, $walkStock.Spectrum.HighFreqEnergy, ($walkStock.Lumas -join ","))
Write-Host ("   BED ARR FLICKER(12) : NEE-AT meanD={0} p95={1} ge15={2}% span={3} | STOCK meanD={4} p95={5} ge15={6}% span={7}" -f $bedFlkN.WorstMeanD,$bedFlkN.WorstP95,$bedFlkN.WorstPctGe15,$bedFlkN.LumaSpan,$bedFlkS.WorstMeanD,$bedFlkS.WorstP95,$bedFlkS.WorstPctGe15,$bedFlkS.LumaSpan)
Write-Host ("2. CURTAINS (matId=5)  : Stock G={0} | NEE-AT G={1} ({2}x) | Ref G={3} | MAE={4}" -f $curtRgbS.G, $curtRgbN.G, $curtGreenRatio, $curtRgbR.G, $curtHotspot.Mae)
Write-Host ("3. BACK WINDOW STATIC  : NEE-AT meanD={0} p95={1} ge15={2}% hfSpec={3} | STOCK meanD={4} p95={5} ge15={6}% hfSpec={7}" -f $winFlkN.WorstMeanD,$winFlkN.WorstP95,$winFlkN.WorstPctGe15,$winFlkN.Spectrum.HighFreqEnergy,$winFlkS.WorstMeanD,$winFlkS.WorstP95,$winFlkS.WorstPctGe15,$winFlkS.Spectrum.HighFreqEnergy)
Write-Host ("   BACK WINDOW PAN(12) : NEE-AT meanD={0} p95={1} ge15={2}% | STOCK meanD={3} p95={4} ge15={5}%" -f $winPanN.WorstMeanD,$winPanN.WorstP95,$winPanN.WorstPctGe15,$winPanS.WorstMeanD,$winPanS.WorstP95,$winPanS.WorstPctGe15)

$summary = [PSCustomObject]@{
    tag = $Tag
    bed_hotspot = $bedHotspot
    curtain_hotspot = $curtHotspot
    curtain_rgb = @{ stock=$curtRgbS; neeat=$curtRgbN; ref=$curtRgbR; green_ratio=$curtGreenRatio }
    backwin_hotspot = $winHotspot
    walk_neeat = $walkNeeat
    walk_stock = $walkStock
    bed_flk_neeat = $bedFlkN
    bed_flk_stock = $bedFlkS
    curt_flk_neeat = $curtFlkN
    curt_flk_stock = $curtFlkS
    win_flk_neeat = $winFlkN
    win_flk_stock = $winFlkS
    win_pan_neeat = $winPanN
    win_pan_stock = $winPanS
}
$summary | ConvertTo-Json -Depth 6 | Set-Content (Join-Path $workDir "scorecard.json") -Encoding UTF8
Write-Host "[verify-motel-oracle] Saved scorecard -> $(Join-Path $workDir 'scorecard.json')"

# ==============================================================================
# Publish Temporal Evidence (Charts + DFT Spectrograms + Filmstrips) to Viewer
# and Print the Server's Run-to-Run Comparison Report!
# ==============================================================================
if ($UploadEvidence) {
    $baseUrl = $ViewerUrl.TrimEnd("/")
    $headers = @{ Authorization = "Bearer $ApiToken" }
    $assetTag = "oracle-$Tag"

    function Upload-JpegAsset {
        param([string]$FilePath, [string]$OutName)
        if (-not (Test-Path $FilePath)) { return $null }
        $jpgPath = Join-Path $workDir ("upload_" + $OutName)
        $src = [System.Drawing.Bitmap]::new($FilePath)
        $tw = 1280; $th = [int][Math]::Round($src.Height * ($tw / [double]$src.Width))
        $dst = New-Object System.Drawing.Bitmap($tw, $th)
        $g = [System.Drawing.Graphics]::FromImage($dst)
        $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $g.DrawImage($src, 0, 0, $tw, $th)
        $g.Dispose(); $src.Dispose()
        $codec = [System.Drawing.Imaging.ImageCodecInfo]::GetImageEncoders() | Where-Object { $_.MimeType -eq "image/jpeg" } | Select-Object -First 1
        $ep = New-Object System.Drawing.Imaging.EncoderParameters(1)
        $ep.Param[0] = New-Object System.Drawing.Imaging.EncoderParameter([System.Drawing.Imaging.Encoder]::Quality, [long]88)
        $dst.Save($jpgPath, $codec, $ep)
        $dst.Dispose()
        $bytes = [System.IO.File]::ReadAllBytes($jpgPath)
        $uri = "$baseUrl/api/versions/$([uri]::EscapeDataString($assetTag))/assets?scene=ch2-sarc0001&file=$([uri]::EscapeDataString($OutName))&skipIfExists=0"
        $res = Invoke-RestMethod -Method Put -Uri $uri -Headers $headers -Body $bytes -ContentType "image/jpeg"
        return $res.key
    }

    function Ensure-IssuePin {
        param([string]$Id, [string]$Title, [string]$Category, [string]$Note, [double]$X, [double]$Y, [double]$W, [double]$H, [string]$ReproCmd, [string]$ReproScript)
        $fb = Invoke-RestMethod -Method Get -Uri "$baseUrl/api/feedback"
        $exists = $fb.pins | Where-Object { $_.id -eq $Id } | Select-Object -First 1
        if ($exists) {
            $patch = @{ title=$Title; category=$Category; reproCommand=$ReproCmd; reproScript=$ReproScript } | ConvertTo-Json -Depth 4
            $null = Invoke-RestMethod -Method Patch -Uri "$baseUrl/api/feedback/pins/$Id" -Headers $headers -Body ([System.Text.Encoding]::UTF8.GetBytes($patch)) -ContentType "application/json; charset=utf-8"
        } else {
            $body = @{
                id=$Id; runTag="v10-pins4"; scene="ch2-sarc0001"; mode="neeat"; layer="final"
                x=$X; y=$Y; w=$W; h=$H; title=$Title; category=$Category; note=$Note
                author="RTXPT Oracle"; status="open"; reproCommand=$ReproCmd; reproScript=$ReproScript
            } | ConvertTo-Json -Depth 4
            $null = Invoke-RestMethod -Method Post -Uri "$baseUrl/api/feedback/pins" -Headers $headers -Body ([System.Text.Encoding]::UTF8.GetBytes($body)) -ContentType "application/json; charset=utf-8"
        }
    }

    function Publish-Evidence {
        param([string]$PinId, [object]$Payload)
        $json = $Payload | ConvertTo-Json -Depth 10
        $res = Invoke-RestMethod -Method Post -Uri "$baseUrl/api/feedback/pins/$PinId/evidence" -Headers $headers -Body ([System.Text.Encoding]::UTF8.GetBytes($json)) -ContentType "application/json; charset=utf-8"
        $cmp = $res.comparison
        Write-Host ("`n  [EVIDENCE UPLOADED -> {0}] ({1} runs stored)" -f $PinId, $res.evidenceCount)
        if ($cmp) {
            Write-Host ("    COMPARISON ({0} -> {1}): {2}" -f $(if ($cmp.prevRunTag) { $cmp.prevRunTag } else { "BASELINE" }), $cmp.newRunTag, $cmp.summary)
            foreach ($md in $cmp.metricDeltas) {
                $dStr = if ($null -ne $md.delta) { "{0:+#0.00;-#0.00;0.00}" -f $md.delta } else { "new" }
                Write-Host ("      metric [{0,-9}] {1,-36} prev={2} -> curr={3} ({4})" -f $md.status, $md.name, $md.prev, $md.curr, $dStr)
            }
            foreach ($sd in $cmp.seriesDeltas) {
                if ($null -ne $sd.deltaMean) {
                    Write-Host ("      series {0,-38} mean={1} ({2:+#0.00;-#0.00;0.00}) peak={3} ({4:+#0.00;-#0.00;0.00})" -f $sd.name, $sd.currMean, $sd.deltaMean, $sd.currMax, $sd.deltaMax)
                }
            }
        }
    }

    $reproCmd = "powershell -ExecutionPolicy Bypass -File .\Darner-rtxpt-v2\scripts\verify-motel-oracle.ps1 -Tag verify -UploadEvidence"
    $reproDesc = @"
Automated deterministic reproduction (ch2-sarc0001, live unfrozen 4K DLSS-RR):
1. Settle at spawn (450 frames), step right around doorway partition (walk 0.85 0.45 65),
   walk straight to bed & lamps (walk 0.15 0.85 95), capturing 16 frames in-motion (NEE-AT vs Stock),
   16x9 hotspot grid, and 12-frame arrival flicker + DFT frequency spectrogram.
2. Spin -65 deg to motel green curtains (matId=5): capture NEE-AT, Stock, Reference + 12-frame flicker.
3. Spin +185 deg to frosted back kitchen window: capture 12-frame live static boiling + 12-frame
   slow pan (+20 deg @ 0.45) boiling in NEE-AT vs Stock + DFT boiling spectrogram.
"@

    Write-Host "`n[verify-motel-oracle] Uploading temporal telemetry & filmstrips to $baseUrl..."

    # Upload gallery frames
    $kBedN = Upload-JpegAsset (Join-Path $workDir "bed_arr_neeat.png") "bed_arr_neeat.jpg"
    $kBedS = Upload-JpegAsset (Join-Path $workDir "bed_arr_stock.png") "bed_arr_stock.jpg"
    $kBedR = Upload-JpegAsset (Join-Path $workDir "bed_arr_ref.png")   "bed_arr_ref.jpg"
    $kWalkMid = if ($walkNeeat.Files.Count -ge 4) { Upload-JpegAsset $walkNeeat.Files[[int]($walkNeeat.Files.Count / 2)] "walk_mid_neeat.jpg" } else { $null }
    $kCurtN = Upload-JpegAsset (Join-Path $workDir "curtain_neeat.png") "curtain_neeat.jpg"
    $kCurtS = Upload-JpegAsset (Join-Path $workDir "curtain_stock.png") "curtain_stock.jpg"
    $kCurtR = Upload-JpegAsset (Join-Path $workDir "curtain_ref.png")   "curtain_ref.jpg"
    $kWinN  = Upload-JpegAsset (Join-Path $workDir "backwin_neeat.png") "backwin_neeat.jpg"
    $kWinS  = Upload-JpegAsset (Join-Path $workDir "backwin_stock.png") "backwin_stock.jpg"
    $kWinP1 = if ($winPanN.Files.Count -ge 4) { Upload-JpegAsset $winPanN.Files[3] "backwin_pan_neeat.jpg" } else { $null }

    # 1. Issue: Walk-to-Bed Teleported Lights & Temporal Brightness Swings
    Ensure-IssuePin -Id "issue_motel_walk_lights" -Title "Walk-to-bed light teleporting, brightness swings & arrival flicker" `
        -Category "temporal" -Note "Walking toward the bed/lamps causes extreme brightness swings, arrival flicker, and spotlights teleporting onto walls behind Jason due to lagged persisted_local_lights CPU cache + 0.80m/3.0m fuzzy slot patching." `
        -X 0.56 -Y 0.25 -W 0.22 -H 0.30 -ReproCmd $reproCmd -ReproScript $reproDesc

    $walkPass = ($bedHotspot.Delta -le 35.0) -and ($bedFlkN.WorstPctGe15 -le 0.20)
    $bedGallery = @()
    if ($kWalkMid) { $bedGallery += @{ label="Mid-Walk (NEE-AT)"; imageKey=$kWalkMid; caption="Captured while walking through doorway toward bed" } }
    if ($kBedN)    { $bedGallery += @{ label="Bed Arrival (NEE-AT)"; imageKey=$kBedN; caption="Hotspot cell $($bedHotspot.WorstCell) delta=$($bedHotspot.Delta)" } }
    if ($kBedS)    { $bedGallery += @{ label="Bed Arrival (Stock)"; imageKey=$kBedS; caption="Stock ground truth at exact same camera pose" } }
    if ($kBedR)    { $bedGallery += @{ label="Bed Arrival (Reference)"; imageKey=$kBedR; caption="64-spp unbiased path-traced reference" } }

    Publish-Evidence -PinId "issue_motel_walk_lights" -Payload ([PSCustomObject]@{
        runTag = $Tag
        summary = "16-frame walk curve + 16x9 hotspot detector (delta=$($bedHotspot.Delta) at cell $($bedHotspot.WorstCell)) + 12-frame arrival flicker (ge15=$($bedFlkN.WorstPctGe15)% vs Stock $($bedFlkS.WorstPctGe15)%)"
        pass = $walkPass
        metrics = @(
            @{ id="bed_hotspot_delta"; name="Bed Arrival 16x9 Hotspot vs Stock"; category="lighting"; pass=($bedHotspot.Delta -le 35.0); actual=$bedHotspot.Delta; expected="<= 35.0 luma"; unit="luma"; stock_val=$bedHotspot.StockLuma; neeat_val=$bedHotspot.TestLuma },
            @{ id="bed_arr_flicker_ge15"; name="Bed Arrival Flicker (px>=15)"; category="temporal"; pass=($bedFlkN.WorstPctGe15 -le 0.20); actual=$bedFlkN.WorstPctGe15; expected="<= 0.20 %"; unit="%"; stock_val=$bedFlkS.WorstPctGe15; neeat_val=$bedFlkN.WorstPctGe15 },
            @{ id="walk_luma_span"; name="Walk Brightness Swing Span"; category="temporal"; pass=([Math]::Abs($walkNeeat.LumaSpan - $walkStock.LumaSpan) -le 12.0); actual=$walkNeeat.LumaSpan; expected=("Stock {0:F1} ± 12" -f $walkStock.LumaSpan); unit="luma"; stock_val=$walkStock.LumaSpan; neeat_val=$walkNeeat.LumaSpan }
        )
        series = @(
            @{ name="Walk Mean Luma (NEE-AT)"; kind="line"; unit="luma"; color="#38bdf8"; labels=$walkNeeat.FrameLabels; values=$walkNeeat.Lumas },
            @{ name="Walk Mean Luma (Stock)";  kind="line"; unit="luma"; color="#94a3b8"; labels=$walkStock.FrameLabels; values=$walkStock.Lumas },
            @{ name="Arrival Flicker DFT Spectrogram (NEE-AT)"; kind="spectrogram"; unit="amp"; color="#f59e0b"; labels=$bedFlkN.Spectrum.Labels; values=$bedFlkN.Spectrum.Power; thresholdMax=0.8 },
            @{ name="Walk Luma DFT Spectrogram (NEE-AT)"; kind="spectrogram"; unit="amp"; color="#fb7185"; labels=$walkNeeat.Spectrum.Labels; values=$walkNeeat.Spectrum.Power }
        )
        gallery = $bedGallery
    })

    # 2. Issue: Green Curtains (matId == 5) Dead Black
    Ensure-IssuePin -Id "issue_motel_curtains_mat5" -Title "Motel green curtains dead black (matId=5 backlit translucency broken)" `
        -Category "material" -Note "Sunlit motel curtains (matId=5, DARNER_BSDF_CLASS_SHEEN) lost all sky-dome and bounced outdoor backlit transmission after v10-pins4 gated transmission on g_DarnerNeeIsDirectLight." `
        -X 0.775 -Y 0.28 -W 0.11 -H 0.23 -ReproCmd $reproCmd -ReproScript $reproDesc

    $curtPass = ($curtGreenRatio -ge 0.75 -and $curtGreenRatio -le 1.35)
    $curtGallery = @()
    if ($kCurtN) { $curtGallery += @{ label="Curtains (NEE-AT)"; imageKey=$kCurtN; caption="Green=$($curtRgbN.G) ($($curtGreenRatio)x Stock)" } }
    if ($kCurtS) { $curtGallery += @{ label="Curtains (Stock)"; imageKey=$kCurtS; caption="Stock Green=$($curtRgbS.G)" } }
    if ($kCurtR) { $curtGallery += @{ label="Curtains (Reference)"; imageKey=$kCurtR; caption="Ref Green=$($curtRgbR.G)" } }

    Publish-Evidence -PinId "issue_motel_curtains_mat5" -Payload ([PSCustomObject]@{
        runTag = $Tag
        summary = "Direct curtain view: NEE-AT G=$($curtRgbN.G) ($($curtGreenRatio)x Stock $($curtRgbS.G)), Ref G=$($curtRgbR.G), MAE=$($curtHotspot.Mae)"
        pass = $curtPass
        metrics = @(
            @{ id="curtain_green_ratio"; name="Curtain Backlit Green Ratio vs Stock"; category="material"; pass=$curtPass; actual=$curtGreenRatio; expected="0.75x - 1.35x"; unit="x"; stock_val=$curtRgbS.G; neeat_val=$curtRgbN.G; ref_val=$curtRgbR.G },
            @{ id="curtain_mae_stock"; name="Curtain Full-View MAE vs Stock"; category="material"; pass=($curtHotspot.Mae -le 15.0); actual=$curtHotspot.Mae; expected="<= 15.0 MAE"; unit="MAE" },
            @{ id="curtain_flicker"; name="Curtain 12-Frame Flicker (absD)"; category="temporal"; pass=($curtFlkN.WorstMeanD -le 2.0); actual=$curtFlkN.WorstMeanD; expected="<= 2.0 absD"; unit="absD"; stock_val=$curtFlkS.WorstMeanD; neeat_val=$curtFlkN.WorstMeanD }
        )
        series = @(
            @{ name="Curtain Static Frame Delta (NEE-AT)"; kind="line"; unit="absD"; color="#34d399"; labels=$curtFlkN.FrameLabels[1..($curtFlkN.FrameLabels.Count-1)]; values=$curtFlkN.FrameDeltas; thresholdMax=2.0 },
            @{ name="Curtain Static Frame Delta (Stock)";  kind="line"; unit="absD"; color="#94a3b8"; labels=$curtFlkS.FrameLabels[1..($curtFlkS.FrameLabels.Count-1)]; values=$curtFlkS.FrameDeltas },
            @{ name="Curtain Flicker DFT Spectrogram (NEE-AT)"; kind="spectrogram"; unit="amp"; color="#34d399"; labels=$curtFlkN.Spectrum.Labels; values=$curtFlkN.Spectrum.Power }
        )
        gallery = $curtGallery
    })

    # 3. Issue: Back Frosted Window Live Boiling
    Ensure-IssuePin -Id "issue_motel_backwin_boiling" -Title "Frosted back kitchen window live temporal boiling (static + pan)" `
        -Category "temporal" -Note "Frosted kitchen window exhibits live temporal boiling during camera motion due to 1-spp behind-glass Stage-3 prefilter using 5.82m MVs while DLSS-RR receives 1.5m glass-pane MVs." `
        -X 0.16 -Y 0.10 -W 0.25 -H 0.22 -ReproCmd $reproCmd -ReproScript $reproDesc

    $winPass = ($winFlkN.WorstMeanD -le ($winFlkS.WorstMeanD + 0.6)) -and ($winPanN.WorstP95 -le ($winPanS.WorstP95 + 5))
    $winGallery = @()
    if ($kWinN)  { $winGallery += @{ label="Back Window Static (NEE-AT)"; imageKey=$kWinN; caption="meanD=$($winFlkN.WorstMeanD) p95=$($winFlkN.WorstP95)" } }
    if ($kWinS)  { $winGallery += @{ label="Back Window Static (Stock)"; imageKey=$kWinS; caption="meanD=$($winFlkS.WorstMeanD) p95=$($winFlkS.WorstP95)" } }
    if ($kWinP1) { $winGallery += @{ label="Back Window Pan (NEE-AT)"; imageKey=$kWinP1; caption="Pan p95=$($winPanN.WorstP95) vs Stock $($winPanS.WorstP95)" } }

    Publish-Evidence -PinId "issue_motel_backwin_boiling" -Payload ([PSCustomObject]@{
        runTag = $Tag
        summary = "Frosted window ROI: Static meanD=$($winFlkN.WorstMeanD) vs Stock $($winFlkS.WorstMeanD), Pan p95=$($winPanN.WorstP95) vs Stock $($winPanS.WorstP95), Static HF-DFT=$($winFlkN.Spectrum.HighFreqEnergy)"
        pass = $winPass
        metrics = @(
            @{ id="backwin_static_meand"; name="Window Static Boiling (meanD)"; category="temporal"; pass=($winFlkN.WorstMeanD -le ($winFlkS.WorstMeanD + 0.6)); actual=$winFlkN.WorstMeanD; expected=("<= {0:F2} absD" -f ($winFlkS.WorstMeanD + 0.6)); unit="absD"; stock_val=$winFlkS.WorstMeanD; neeat_val=$winFlkN.WorstMeanD },
            @{ id="backwin_pan_p95"; name="Window Live Pan Boiling (p95)"; category="temporal"; pass=($winPanN.WorstP95 -le ($winPanS.WorstP95 + 5)); actual=$winPanN.WorstP95; expected=("<= {0} p95" -f ($winPanS.WorstP95 + 5)); unit="p95"; stock_val=$winPanS.WorstP95; neeat_val=$winPanN.WorstP95 },
            @{ id="backwin_hf_energy"; name="Window Static HF DFT Boiling Energy"; category="temporal"; pass=($winFlkN.Spectrum.HighFreqEnergy -le ($winFlkS.Spectrum.HighFreqEnergy + 0.5)); actual=$winFlkN.Spectrum.HighFreqEnergy; expected=("<= {0:F2}" -f ($winFlkS.Spectrum.HighFreqEnergy + 0.5)); unit="amp"; stock_val=$winFlkS.Spectrum.HighFreqEnergy; neeat_val=$winFlkN.Spectrum.HighFreqEnergy }
        )
        series = @(
            @{ name="Window Pan Frame Delta (NEE-AT)"; kind="line"; unit="absD"; color="#f59e0b"; labels=$winPanN.FrameLabels[1..($winPanN.FrameLabels.Count-1)]; values=$winPanN.FrameDeltas; thresholdMax=($winPanS.WorstMeanD + 2.0) },
            @{ name="Window Pan Frame Delta (Stock)";  kind="line"; unit="absD"; color="#94a3b8"; labels=$winPanS.FrameLabels[1..($winPanS.FrameLabels.Count-1)]; values=$winPanS.FrameDeltas },
            @{ name="Window Static Boiling DFT Spectrogram (NEE-AT)"; kind="spectrogram"; unit="amp"; color="#fb7185"; labels=$winFlkN.Spectrum.Labels; values=$winFlkN.Spectrum.Power; thresholdMax=0.8 },
            @{ name="Window Pan Boiling DFT Spectrogram (NEE-AT)"; kind="spectrogram"; unit="amp"; color="#f59e0b"; labels=$winPanN.Spectrum.Labels; values=$winPanN.Spectrum.Power }
        )
        gallery = $winGallery
    })
}

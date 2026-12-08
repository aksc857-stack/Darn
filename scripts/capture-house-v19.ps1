param(
    [Parameter(Mandatory)][string]$Exe,
    [Parameter(Mandatory)][ValidatePattern('^[a-zA-Z0-9-]+$')][string]$Label,
    [string]$Workspace = (Join-Path $PSScriptRoot '../..'),
    [string]$GameExe,
    [string]$SaveSeed,
    [string]$RetailSdk,
    [string]$DevelopmentSdk,
    [string]$AgilitySdk,
    [string]$ArtifactRoot,
    [string]$WorkingDirectory,
    [string]$Cache,
    [string]$TapeFile,
    [switch]$UseExeInPlace,
    [ValidateRange(350,2000)][int]$PanDurationMs = 1200,
    [switch]$LegacyTape,
    [ValidateRange(-360.0,360.0)][double]$CameraYaw = 99.25,
    [ValidateScript({ [Math]::Abs($_) -ge 1 -and [Math]::Abs($_) -le 45 })][double]$PanDegrees = -6,
    [string[]]$Setting = @(),
    [long]$CpuMask = 0xFFFFF,
    [ValidateRange(1,64)][int]$WarmJobs = 8,
    [ValidateRange(60,1800)][int]$GameplayTimeoutSeconds = 600,
    [ValidateRange(12,300)][int]$BenchmarkSeconds,
    [ValidateRange(0,120)][int]$BenchmarkSettleSeconds = 5,
    [switch]$Warm,
    [switch]$Sequence,
    [ValidateCount(4,4)][int[]]$SequenceCrop = @(1440,180,480,410),
    [ValidateRange(1,89)][int[]]$ReflectionStageOffsets = @(),
    [switch]$FullReflectionGrid,
    [switch]$DisableScreenSpaceReflections,
    [switch]$Watch,
    [switch]$DebugViews,
    [switch]$DebugFocus,
    [ValidateRange(1,16)][int]$DebugSteps = 11
)

$ErrorActionPreference = 'Stop'
if ($Watch -and $DebugViews) { throw 'Watch mode uses scripted gamepad input only.' }
if ($DebugFocus -and !$DebugViews) { throw 'Temporary focus requires the NVIDIA debug views.' }
if ($BenchmarkSeconds -and ($Sequence -or $DebugViews -or $LegacyTape)) {
    throw 'The benchmark uses camera feedback and a settled view without capture requests.'
}
if ($ReflectionStageOffsets.Count -and !$Sequence) { throw 'Reflection stage capture requires -Sequence.' }
if ($ReflectionStageOffsets.Count -gt 24 -or @($ReflectionStageOffsets | Sort-Object -Unique).Count -ne $ReflectionStageOffsets.Count) {
    throw 'Select up to 24 distinct reflection stage frames.'
}
$exePath = (Resolve-Path -LiteralPath $Exe).Path
$workspacePath = (Resolve-Path -LiteralPath $Workspace).Path
$game = Join-Path $workspacePath 'Game'
$rig = Join-Path $game '.tmp/rr-benchmark-bc729511'
if (!$GameExe) { $GameExe = Join-Path $game 'game_scarlett_master.exe' }
if (!$SaveSeed) { $SaveSeed = Join-Path $rig 'seed' }
if (!$RetailSdk) { $RetailSdk = Join-Path $rig 'nvidia/Streamline/bin/x64' }
if (!$DevelopmentSdk) { $DevelopmentSdk = Join-Path $rig 'sdk-debug-2.14.16/streamline-development-bin' }
if (!$AgilitySdk) { $AgilitySdk = Join-Path $rig 'D3D12' }
if (!$ArtifactRoot) { $ArtifactRoot = Join-Path $game '.tmp/pr431-house-v19' }
if (!$WorkingDirectory) { $WorkingDirectory = Split-Path -Parent $exePath }
$gamePath = (Resolve-Path -LiteralPath $GameExe).Path
$seedPath = (Resolve-Path -LiteralPath $SaveSeed).Path
$agilityPath = (Resolve-Path -LiteralPath $AgilitySdk).Path
$workingPath = (Resolve-Path -LiteralPath $WorkingDirectory).Path
$outputPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($ArtifactRoot)
$run = Join-Path $outputPath ("$Label-" + (Get-Date -Format yyyyMMdd-HHmmss-fff))
$homePath = Join-Path $run 'home'
$frames = Join-Path $run 'frames'
$shots = Join-Path $run 'shots'
$tape = Join-Path $run 'camera.tape'
$stderr = Join-Path $run 'stderr.txt'
$stdout = Join-Path $run 'stdout.txt'
$cameraFeedback = !$LegacyTape

if (Get-Process -Name 'darner','darner-*','larp','larp-*','victory','victory-*','game_scarlett*' -ErrorAction SilentlyContinue |
    Where-Object { !$_.HasExited }) {
    throw 'Close the running game before starting a capture.'
}
$shell = [Diagnostics.Process]::GetCurrentProcess()
$originalAffinity = $shell.ProcessorAffinity
$originalPriority = $shell.PriorityClass
try {
    if ($CpuMask -gt 0) {
        $allowedAffinity = $originalAffinity.ToInt64() -band $CpuMask
        if (!$allowedAffinity) { throw 'The requested CPU mask has no processors available to this shell.' }
        $shell.ProcessorAffinity = [IntPtr]$allowedAffinity
        if ($shell.ProcessorAffinity.ToInt64() -ne $allowedAffinity) { throw 'The capture shell affinity differs from the requested mask.' }
    }
    $affinity = $shell.ProcessorAffinity.ToInt64()
    $shell.PriorityClass = 'BelowNormal'
    if (!$Cache) { $Cache = Join-Path $rig 'cache-pr589' }
    $sdkPath = (Resolve-Path -LiteralPath $(if ($DebugViews) { $DevelopmentSdk } else { $RetailSdk })).Path
    if ($DebugViews) {
        Add-Type -AssemblyName System.Drawing
        if (!('DarnerCaptureKeys' -as [type])) {
            Add-Type @'
using System;
using System.Runtime.InteropServices;
public static class DarnerCaptureKeys {
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, out uint pid);
    [DllImport("user32.dll")] static extern bool SetForegroundWindow(IntPtr window);
    [DllImport("user32.dll")] static extern bool AttachThreadInput(uint caller, uint target, bool attach);
    [DllImport("user32.dll")] static extern bool PeekMessage(out Message message, IntPtr window, uint first, uint last, uint remove);
    [DllImport("kernel32.dll")] static extern uint GetCurrentThreadId();
    [DllImport("user32.dll")] public static extern void keybd_event(byte key, byte scan, uint flags, UIntPtr extra);

    [StructLayout(LayoutKind.Sequential)]
    struct Message {
        public IntPtr Window;
        public uint Number;
        public UIntPtr WParam;
        public IntPtr LParam;
        public uint Time;
        public int X;
        public int Y;
        public uint Private;
    }

    public static bool Focus(IntPtr window) {
        if (GetWindowThreadProcessId(window, out _) == 0) return false;
        if (GetForegroundWindow() == window || SetForegroundWindow(window)) return true;
        uint foreground = GetWindowThreadProcessId(GetForegroundWindow(), out _);
        uint caller = GetCurrentThreadId();
        PeekMessage(out _, IntPtr.Zero, 0, 0, 0);
        if (foreground == 0 || !AttachThreadInput(caller, foreground, true)) return false;
        try { return SetForegroundWindow(window) || GetForegroundWindow() == window; }
        finally { AttachThreadInput(caller, foreground, false); }
    }
}
'@
        }
    }
    $settings = [ordered]@{
        DARNER_HOME = $homePath
        DARNER_DATA_DIR = Join-Path $homePath 'data'
        DARNER_CACHE_DIR = (Resolve-Path -LiteralPath $Cache).Path
        DARNER_STREAMLINE_DIR = (Resolve-Path -LiteralPath $sdkPath).Path
        DARNER_HDR = '0'
        DARNER_HW_RT = '1'
        DARNER_BVH_MISS = '1'
        DARNER_EXACT64 = '1'
        DARNER_NAN_SCRUB = '1'
        DARNER_SKIP_BINK = '1'
        DARNER_SKIP_START = '1'
        DARNER_SKIP_TO_IIS = '1'
        DARNER_FIRST_START_PRELOAD = '0'
        DARNER_WARM_SHARED = '1'
        DARNER_LIBRARY_KEEP_OLD = '1'
        DARNER_UPDATE_CHECK = '0'
        DARNER_PIPELINE_WAIT_ALL = '1'
        DARNER_CAPTURE_ON_REQUEST = '1'
        DARNER_CAPTURE_PHOTOS_ONLY = '1'
        DARNER_CAPTURE = $frames
        DARNER_INPUT_REPLAY = $tape
        DARNER_CONTROLS = 'gamepad'
        DARNER_MNK = '0'
        DARNER_NATIVE_MOUSE = '0'
        DARNER_MOUSE_CAPTURE = '0'
        DARNER_MOUSE_STICK = '0'
        DARNER_WINDOW_OFFSCREEN = if ($Watch -or $DebugViews) { '0' } else { '1' }
        DARNER_WINDOW_NOACTIVATE = if ($Watch) { '1' } else { '0' }
        DARNER_FULLSCREEN = '0'
        DARNER_RR = '1'
        DARNER_RR_HIT = '1'
        DARNER_LOG = 'warn,darner_shader=info,darner_gpu::streamline=info,darner_gpu::host=info,darner_gpu::capture=info,darner_gpu::pipeline=info,darner_gpu::shader_cache=info'
    }
    if ($Watch -or $DebugFocus) { $settings.DARNER_WINDOW_MAX = '1280x720' }
    if ($Sequence) { $settings.DARNER_CAPTURE_RR_SEQUENCE = '1' }
    if ($ReflectionStageOffsets.Count) { $settings.DARNER_CAPTURE_REFLECTION_STAGES = '1' }
    foreach ($item in $Setting) {
        if ($item -notmatch '^(DARNER_[A-Z0-9_]+)=(.*)$') { throw "Invalid setting $item" }
        if ($Matches[1] -in 'DARNER_HOME','DARNER_DATA_DIR','DARNER_CACHE_DIR','DARNER_STREAMLINE_DIR','DARNER_CAPTURE','DARNER_INPUT_REPLAY',
            'DARNER_CONTROLS','DARNER_MNK','DARNER_NATIVE_MOUSE','DARNER_MOUSE_CAPTURE','DARNER_MOUSE_STICK','DARNER_WINDOW_OFFSCREEN',
            'DARNER_WINDOW_NOACTIVATE','DARNER_FULLSCREEN','DARNER_MNK_BINDINGS') {
            throw "Use the capture parameters for $($Matches[1])."
        }
        $settings[$Matches[1]] = $Matches[2]
    }
    if ($FullReflectionGrid) {
        if ($settings.DARNER_RR -ne '1') { throw '-FullReflectionGrid requires Ray Reconstruction.' }
        $settings.DARNER_RR_FULL_GRID = '1'
    }
    if ($settings.DARNER_CAPTURE_RR_TLAS -eq '1') {
        $settings.DARNER_LOG += ',darner_gpu::hwrt::tlas_capture=info'
    }
    if ($settings.DARNER_DIAG_HW_RT_ORDER -eq '1' -and
        $settings.DARNER_LOG -notmatch '(^|,)darner_gpu::hwrt::tlas_order=(trace|debug|info)(,|$)') {
        $settings.DARNER_LOG += ',darner_gpu::hwrt::tlas_order=info'
    }
    if ($DisableScreenSpaceReflections) {
        if ($settings.DARNER_RR -ne '1') { throw '-DisableScreenSpaceReflections requires Ray Reconstruction.' }
        $settings.DARNER_RR_OPAQUE_SSR = '0'
    }
    if ($settings.DARNER_RR_OPAQUE_SSR -eq '0' -and $settings.DARNER_TITLE_PATCH -match '(?i)(^|,)\s*(0x)?0*359288f\s*:') {
        throw 'Remove the shared screen-space reflection patch before selecting the opaque option.'
    }
    if ($BenchmarkSeconds) {
        foreach ($name in @($settings.Keys -like 'DARNER_CAPTURE*')) { $settings.Remove($name) }
        $settings.DARNER_BENCH_CSV = Join-Path $run 'bench.csv'
        $settings.DARNER_GPU_TIMING = '0'
        $settings.DARNER_LOG += ',darner_gpu::cardmeter=info,darner_gpu::frame_times=info,darner_gpu::framelog=info'
    }
    $upscale = if ($settings.DARNER_RR -eq '1') { 'Ray Reconstruction: first upscaling recorded' } else { 'DLSS: upscaling recorded' }
    if ($DebugViews -and $settings.DARNER_RR -ne '1') { throw 'The NVIDIA Ray Reconstruction debug views require DARNER_RR=1.' }
    if ($Sequence) {
        $x,$y,$w,$h = $SequenceCrop
        if ($x -lt 0 -or $y -lt 0 -or $w -lt 1 -or $h -lt 1 -or $x + $w -gt 1920 -or $y + $h -gt 1080) {
            throw 'The sequence crop must fit the 1920 by 1080 render size.'
        }
    }

    New-Item -ItemType Directory -Path $run,$homePath,$frames,$shots | Out-Null
    Copy-Item -LiteralPath $seedPath -Destination $settings.DARNER_DATA_DIR -Recurse
    $runExe = $exePath
    if (!$UseExeInPlace) {
        $runExe = Join-Path $run 'darner.exe'
        Copy-Item -LiteralPath $exePath -Destination $runExe
        Copy-Item -LiteralPath $agilityPath -Destination (Join-Path $run 'D3D12') -Recurse
    }
    if ($TapeFile) {
        Copy-Item -LiteralPath (Resolve-Path -LiteralPath $TapeFile).Path -Destination $tape
    } elseif ($cameraFeedback) {
        $culture = [Globalization.CultureInfo]::InvariantCulture
        @('0 0 0 0 0 0 0 0 0', 'wait', ('camera {0} {1} 1920 1080' -f $CameraYaw.ToString($culture),$PanDegrees.ToString($culture))) |
            Set-Content -LiteralPath $tape -Encoding ascii
    } else {
        $panEndHex = '{0:x}' -f (6000 + $PanDurationMs)
        @('0 0 0 0 0 0 0 0 0', 'wait', '0 0 0 0 0 0 0 3f800000 0', '384 0 0 0 0 0 0 0 0',
            '1770 0 0 0 0 0 0 3ecccccd 0', "$panEndHex 0 0 0 0 0 0 0 0") | Set-Content -LiteralPath $tape -Encoding ascii
    }
    $arguments = @('play', ('"{0}"' -f $gamePath), '--res', '4k', '--dlss', 'performance', '--no-framegen-ready')
    $envBlock = @{}
    foreach ($name in [Environment]::GetEnvironmentVariables().Keys) {
        if ($name.StartsWith('DARNER_', [StringComparison]::OrdinalIgnoreCase)) { $envBlock[$name] = $null }
    }
    foreach ($name in $settings.Keys) {
        if ($name -in 'DARNER_HOME','DARNER_DATA_DIR','DARNER_CACHE_DIR','DARNER_STREAMLINE_DIR') {
            $envBlock[$name] = $settings[$name]
        } else {
            $arguments += @('--set', ('"{0}={1}"' -f $name, $settings[$name]))
        }
    }
    [ordered]@{
        binary = $exePath
        launchedBinary = $runExe
        sha256 = (Get-FileHash -LiteralPath $runExe).Hash
        rrDllSha256 = (Get-FileHash -LiteralPath (Join-Path $sdkPath 'nvngx_dlssd.dll')).Hash
        inputSha256 = (Get-FileHash -LiteralPath $tape).Hash
        panDurationMs = if (!$cameraFeedback) { $PanDurationMs }
        cameraYaw = if ($cameraFeedback) { $CameraYaw }
        panDegrees = if ($cameraFeedback) { $PanDegrees }
        saveSeed = $seedPath
        seedFiles = @(Get-ChildItem -LiteralPath $seedPath -File -Recurse | Sort-Object FullName | ForEach-Object {
            @{ path = [IO.Path]::GetRelativePath($seedPath, $_.FullName); sha256 = (Get-FileHash -LiteralPath $_.FullName).Hash }
        })
        cpuMask = ('0x{0:X}' -f $affinity)
        warmJobs = $WarmJobs
        watch = $Watch.IsPresent
        debugFocus = $DebugFocus.IsPresent
        gameplayTimeoutSeconds = $GameplayTimeoutSeconds
        benchmarkSeconds = if ($BenchmarkSeconds) { $BenchmarkSeconds }
        benchmarkSettleSeconds = if ($BenchmarkSeconds) { $BenchmarkSettleSeconds }
        sequenceCrop = if ($Sequence) { $SequenceCrop }
        reflectionStageOffsets = $ReflectionStageOffsets
        workingDirectory = $workingPath
        arguments = $arguments
        settings = $settings
    } | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $run 'run.json')

    $pending = @{}
    function Save-Shot([string]$Name, [switch]$Queue) {
        if (!$pending.ContainsKey($Name)) {
            $marker = Join-Path $frames 'next-frame.request'
            $requested = $replay.Elapsed.TotalSeconds
            $requestTime = [DateTimeOffset]::UtcNow
            [IO.File]::WriteAllText($marker, '')
            $wait = [Diagnostics.Stopwatch]::StartNew()
            do {
                if ($process.WaitForExit(25)) { throw "Darner exited during capture $Name." }
                $request = Get-Content -LiteralPath $stderr -Tail 400 | Select-String '^(\S+).*capturing the requested frame.*frame=(\d+)' | Select-Object -Last 1
                if ($request -and [DateTimeOffset]::Parse($request.Matches[0].Groups[1].Value) -ge $requestTime -and
                    $request.Matches[0].Groups[2].Value -ne $script:lastFrame -and !(Test-Path -LiteralPath $marker)) {
                    $script:lastFrame = $request.Matches[0].Groups[2].Value
                    $pending[$Name] = @{ frame = $script:lastFrame; requestSeconds = $requested; acceptedSeconds = $replay.Elapsed.TotalSeconds }
                    break
                }
            } while ($wait.Elapsed.TotalSeconds -lt 15)
        }
        if (!$pending.ContainsKey($Name)) { throw "Darner did not accept capture $Name." }
        if ($Queue) { return }
        $shot = $pending[$Name]
        $frame = $shot.frame
        $path = Join-Path $frames "frame-$frame.png"
        $wait = [Diagnostics.Stopwatch]::StartNew()
        do {
            if ($process.WaitForExit(25)) { throw "Darner exited during capture $Name." }
            if ((Test-Path -LiteralPath $path) -and (Select-String -LiteralPath $stderr -SimpleMatch "frame-$frame.png" -Quiet)) {
                Copy-Item -LiteralPath $path -Destination (Join-Path $shots "$Name.png")
                $numberFormat = [Globalization.CultureInfo]::InvariantCulture
                [pscustomobject]@{ shot = $Name; frame = $frame; requestSeconds = $shot.requestSeconds.ToString('F3',$numberFormat);
                    acceptedSeconds = $shot.acceptedSeconds.ToString('F3',$numberFormat) } |
                    Export-Csv -LiteralPath (Join-Path $run 'shots.csv') -NoTypeInformation -Append
                return
            }
        } while ($wait.Elapsed.TotalSeconds -lt 15)
        throw "Darner did not save capture $Name."
    }

    function Wait-CameraMarker([string]$Name) {
        $marker = "$tape.$Name"
        $wait = [Diagnostics.Stopwatch]::StartNew()
        while ($wait.Elapsed.TotalSeconds -lt 45) {
            if ($process.WaitForExit(100)) { throw "Darner exited before camera marker $Name." }
            if (Test-Path -LiteralPath "$tape.failed") { throw (Get-Content -LiteralPath "$tape.failed" -Raw) }
            if (Test-Path -LiteralPath $marker) {
                try { return (Get-Content -LiteralPath $marker -Raw | ConvertFrom-Json) } catch { continue }
            }
        }
        throw "Darner did not publish camera marker $Name."
    }

    if ($Warm) {
        $warmEnvironment = $envBlock.Clone()
        foreach ($name in $settings.Keys) { $warmEnvironment[$name] = $settings[$name] }
        $warmup = Start-Process -FilePath $runExe -ArgumentList 'warm','--used','--jobs',$WarmJobs -Environment $warmEnvironment -WorkingDirectory $workingPath `
            -WindowStyle Hidden -RedirectStandardOutput (Join-Path $run 'warm-stdout.txt') `
            -RedirectStandardError (Join-Path $run 'warm-stderr.txt') -PassThru
        'Warm PID {0}. CPU affinity 0x{1:X}. Priority {2}. Capture folder {3}' -f $warmup.Id,$warmup.ProcessorAffinity.ToInt64(),$warmup.PriorityClass,$run
        $warmup.WaitForExit()
        if ($warmup.ExitCode -ne 0) { throw "Darner cache warm failed. Code $($warmup.ExitCode)." }
    }
    if ($DebugFocus) { $priorFocus = [DarnerCaptureKeys]::GetForegroundWindow() }
    $process = Start-Process -FilePath $runExe -ArgumentList $arguments -Environment $envBlock -WorkingDirectory $workingPath `
        -WindowStyle Hidden -RedirectStandardOutput $stdout -RedirectStandardError $stderr -PassThru
    $boot = [Diagnostics.Stopwatch]::StartNew()
    $lastFrame = ''
    try {
        $gameAffinity = $process.ProcessorAffinity.ToInt64()
        if ($gameAffinity -ne $affinity) { throw ('Darner affinity 0x{0:X} differs from shell affinity 0x{1:X}.' -f $gameAffinity, $affinity) }
        'Game PID {0}. CPU affinity 0x{1:X}. Capture folder {2}' -f $process.Id,$gameAffinity,$run
        if ($Watch -or $DebugFocus) {
            $placement = & (Join-Path $PSScriptRoot 'place-house-watch.ps1') -GamePid $process.Id
            $placement | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $run 'watch-window.json')
            $placement | Format-List | Out-String
        }
        $gameLog = [IO.StreamReader]::new([IO.File]::Open($stderr, [IO.FileMode]::Open, [IO.FileAccess]::Read, [IO.FileShare]::ReadWrite))
        $steadyReports = 0
        $upscaleSeen = $false
        $lastRate = 0
        try {
            do {
                if ($process.WaitForExit(250)) { throw "Darner exited before replay. Code $($process.ExitCode)." }
                if ($boot.Elapsed.TotalSeconds -gt $GameplayTimeoutSeconds) { throw 'Darner did not reach steady gameplay with the requested upscaler.' }
                while ($null -ne ($line = $gameLog.ReadLine())) {
                    if ($line.Contains($upscale)) { $upscaleSeen = $true }
                    if ($line -match ' ([0-9.]+) fps, .* (\d+) draws/frame') {
                        if ([double]($Matches[1]) -ge 15 -and [int]($Matches[2]) -ge 3000) { $steadyReports++ } else { $steadyReports = 0 }
                        $lastRate = $boot.ElapsedMilliseconds
                    }
                }
            } until ($boot.Elapsed.TotalSeconds -ge 58 -and $steadyReports -ge 2 -and
                $boot.ElapsedMilliseconds - $lastRate -lt 12000 -and $upscaleSeen)
        } finally { $gameLog.Dispose() }
        if (!(Select-String -LiteralPath $stdout -SimpleMatch 'replayed from a file:' -Quiet)) {
            throw 'Darner did not load the camera replay tape.'
        }
        if ($FullReflectionGrid) {
            foreach ($rva in '6b4d780','6b4d880','6b4d980') {
                if (!(Select-String -LiteralPath $stdout -SimpleMatch "title patch    +0x$rva " -Quiet)) {
                    throw "The title did not apply the full reflection grid at +0x$rva."
                }
            }
        }
        if ($settings.DARNER_RR_OPAQUE_SSR -eq '0' -and !(Select-String -LiteralPath $stdout -Pattern 'title patch\s+\+0x[0-9a-f]+ DARNER_RR_OPAQUE_SSR=0,' -Quiet)) {
            throw 'The title did not apply the opaque screen-space reflection option.'
        }
        if ($settings.DARNER_DIAG_REFLECTION_QUALITY -in 'low','ultra') {
            $level = if ($settings.DARNER_DIAG_REFLECTION_QUALITY -eq 'low') { 0 } else { 3 }
            $active = Select-String -LiteralPath $stderr -Pattern 'Reflection quality in active title settings' | Select-Object -Last 1
            if (!$active -or !$active.Line.Contains("current=$level asked=$level confirmed=true")) {
                throw "The active title settings did not confirm reflection quality $level."
            }
        }

        if ($BenchmarkSeconds) {
            [IO.File]::WriteAllText("$tape.go", '')
            $aligned = Wait-CameraMarker 'aligned'
            $panStarted = [DateTimeOffset]::UtcNow
            $panCpuStarted = $process.TotalProcessorTime
            [IO.File]::WriteAllText("$tape.pan", '')
            $settled = Wait-CameraMarker 'done'
            $panEnded = [DateTimeOffset]::UtcNow
            $panCpuElapsed = $process.TotalProcessorTime - $panCpuStarted
            if (!$aligned.forward -or !$settled.forward -or !$settled.position) { throw 'The benchmark requires the replay camera poses.' }
            if ($BenchmarkSettleSeconds -and $process.WaitForExit($BenchmarkSettleSeconds * 1000)) { throw 'Darner exited before the benchmark.' }
            $started = [DateTimeOffset]::UtcNow
            $timer = [Diagnostics.Stopwatch]::StartNew()
            $cpuStarted = $process.TotalProcessorTime
            'Benchmark holds yaw {0:F3}° for {1} seconds. Capture folder {2}' -f $settled.yaw,$BenchmarkSeconds,$run
            while (($remaining = [int]($BenchmarkSeconds * 1000 - $timer.Elapsed.TotalMilliseconds)) -gt 0) {
                if ($process.WaitForExit([Math]::Min($remaining, 1000))) { throw 'Darner exited during the benchmark.' }
            }
            $cpuElapsed = $process.TotalProcessorTime - $cpuStarted
            [ordered]@{
                startUtc = $started.ToString('o')
                endUtc = [DateTimeOffset]::UtcNow.ToString('o')
                wallSeconds = $timer.Elapsed.TotalSeconds
                cpuSeconds = $cpuElapsed.TotalSeconds
                settleSeconds = $BenchmarkSettleSeconds
                sweepStartUtc = $panStarted.ToString('o')
                sweepEndUtc = $panEnded.ToString('o')
                sweepCpuSeconds = $panCpuElapsed.TotalSeconds
                aligned = $aligned
                settled = $settled
            } | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $run 'benchmark.json')
            [void]$process.WaitForExit(3000)
            if (!(Test-Path -LiteralPath (Join-Path $run 'bench.csv'))) { throw 'Darner did not publish the benchmark CSV.' }
            return
        }

        $replay = [Diagnostics.Stopwatch]::StartNew()
        Save-Shot '00-before-turn' -Queue
        [IO.File]::WriteAllText("$tape.go", '')
        $replay.Restart()
        $sequenceMarker = Join-Path $frames 'rr-sequence.request'
        if ($ReflectionStageOffsets.Count) {
            [IO.File]::WriteAllText((Join-Path $frames 'reflection-stages.request'), ($ReflectionStageOffsets -join ' '))
        }
        $samples = '01-static','02-pan-start','03-pan-mid','04-pan-end','05-static-after-pan'
        if ($cameraFeedback) {
            $aligned = Wait-CameraMarker 'aligned'
            if (!$aligned.forward -or !$aligned.position) { throw 'Darner did not report the aligned camera pose.' }
            'Aligned camera yaw {0:F3}° at frame {1}.' -f $aligned.yaw,$aligned.frame
            Save-Shot '01-static' -Queue
            if ($Sequence) {
                [IO.File]::WriteAllText($sequenceMarker, ('90 ' + ($SequenceCrop -join ' ')))
                $wait = [Diagnostics.Stopwatch]::StartNew()
                while (Test-Path -LiteralPath $sequenceMarker) {
                    if ($process.WaitForExit(100) -or $wait.Elapsed.TotalSeconds -gt 10) { throw 'Darner did not start the DLSS sequence.' }
                }
            }
            Start-Sleep -Milliseconds 450
            Save-Shot '02-pan-start' -Queue
            [IO.File]::WriteAllText("$tape.pan", '')
            $panClock = [Diagnostics.Stopwatch]::StartNew()
            $duration = [Math]::Abs($PanDegrees) * 250
            Start-Sleep -Milliseconds ([int]($duration / 2))
            Save-Shot '03-pan-mid' -Queue
            $delay = [int]($duration - $panClock.ElapsedMilliseconds)
            if ($delay -gt 0) { Start-Sleep -Milliseconds $delay }
            Save-Shot '04-pan-end' -Queue
            $settled = Wait-CameraMarker 'done'
            if (!$settled.forward -or !$settled.position) { throw 'Darner did not report the settled camera pose.' }
            'Settled camera yaw {0:F3}° at frame {1} after a {2:F3}° sweep over {3} motion samples.' -f $settled.yaw,$settled.frame,$settled.sweep,$settled.samples
            Save-Shot '05-static-after-pan' -Queue
        } else {
            $captureStart = if ($PanDurationMs -gt 600) { 4250 } else { 4000 }
            Start-Sleep -Milliseconds $captureStart
            if ($Sequence) { [IO.File]::WriteAllText($sequenceMarker, ('90 ' + ($SequenceCrop -join ' '))) }
            Save-Shot '01-static' -Queue
            $captureTimes = 5780, (5750 + $PanDurationMs / 2), (5800 + $PanDurationMs), (7500 + $PanDurationMs)
            for ($i = 0; $i -lt $captureTimes.Count; $i++) {
                $delay = [int]($captureTimes[$i] - $replay.ElapsedMilliseconds)
                if ($delay -gt 0) { Start-Sleep -Milliseconds $delay }
                Save-Shot $samples[$i + 1] -Queue
            }
        }
        Save-Shot '00-before-turn'
        foreach ($sample in $samples) { Save-Shot $sample }

        if ($Sequence) {
            $wait = [Diagnostics.Stopwatch]::StartNew()
            do {
                $sequenceFrames = @(Get-ChildItem -LiteralPath $frames -File -Filter 'sequence-*-output-*.rgba16f')
                if ($sequenceFrames.Count -ge 90) { break }
            } while (!$process.WaitForExit(250) -and $wait.Elapsed.TotalSeconds -lt 38)
            if ($sequenceFrames.Count -ne 90) { throw "Expected 90 DLSS sequence frames. Captured $($sequenceFrames.Count)." }
            if ($ReflectionStageOffsets.Count) {
                $armed = @(Select-String -LiteralPath $stderr -Pattern 'Reflection stage capture armed (?<window>requested_)?present=(?<id>\d+) offset=(?<offset>\d+)')
                $offsets = @($armed | ForEach-Object { [int]$_.Matches[0].Groups['offset'].Value })
                if ($offsets.Count -ne $ReflectionStageOffsets.Count -or (Compare-Object $offsets $ReflectionStageOffsets)) {
                    throw 'The renderer did not arm every requested reflection sample.'
                }
                $requestedPresents = @($armed | Where-Object { $_.Matches[0].Groups['window'].Success } |
                    ForEach-Object { [long]$_.Matches[0].Groups['id'].Value })
                $stageWait = [Diagnostics.Stopwatch]::StartNew()
                do {
                    $claims = @{}
                    $used = @{}
                    foreach ($claim in (Select-String -LiteralPath $stderr -Pattern 'Reflection stage capture claimed requested_present=(\d+) present=(\d+)')) {
                        $requested = [long]$claim.Matches[0].Groups[1].Value
                        $present = [long]$claim.Matches[0].Groups[2].Value
                        if ($requested -notin $requestedPresents -or $claims.ContainsKey($requested) -or $used.ContainsKey($present) -or $present -lt $requested -or $present -gt $requested + 2) {
                            throw 'The renderer reported conflicting reflection stage presents.'
                        }
                        $claims[$requested] = $present
                        $used[$present] = $true
                    }
                    $stageResults = foreach ($sample in $armed) {
                        $groups = $sample.Matches[0].Groups
                        $requested = [long]$groups['id'].Value
                        $present = if ($groups['window'].Success) { $claims[$requested] } else { $requested }
                        if ($null -eq $present) {
                            [pscustomobject]@{ Requested = $requested; Present = $null; Missing = @() }
                            continue
                        }
                        $files = @(Get-ChildItem -LiteralPath $frames -File -Filter ('reflection-{0:D8}-*' -f $present))
                        $missing = @('trace','upsample','resolve-input','resolve-output' | Where-Object { !($files.Name -like "*-$_-*") })
                        [pscustomobject]@{ Requested = $requested; Present = $present; Missing = $missing }
                    }
                    $incomplete = @($stageResults | Where-Object { $null -eq $_.Present -or $_.Missing.Count })
                    if (!$incomplete.Count) { break }
                } while (!$process.WaitForExit(125) -and $stageWait.Elapsed.TotalSeconds -lt 2)
                foreach ($sample in $incomplete) {
                    if ($null -eq $sample.Present) {
                        Write-Warning "Request $($sample.Requested) has no reflection stage capture."
                    } else {
                        Write-Warning "Request $($sample.Requested) at present $($sample.Present) lacks reflection stages: $($sample.Missing -join ', ')."
                    }
                }
                if ($incomplete.Count -eq $armed.Count) { throw 'No requested present has a complete reflection capture.' }
            }
            if ($cameraFeedback) {
                $poses = @(Select-String -LiteralPath $stderr -Pattern 'Ray Reconstruction sequence frame id=(\d+).*position=Some\(\[.*\]\) forward=Some\(\[' |
                    ForEach-Object { [int]$_.Matches[0].Groups[1].Value })
                $withoutPose = @($sequenceFrames | Where-Object { [int]($_.Name.Split('-')[1]) -notin $poses })
                if ($withoutPose.Count) { throw "$($withoutPose.Count) DLSS sequence frames lack a camera pose." }
            }
        }

        if ($DebugViews) {
            try {
                if ($DebugFocus) {
                    $gameWindow = [IntPtr][Convert]::ToInt64($placement.window.Substring(2),16)
                    $currentFocus = [DarnerCaptureKeys]::GetForegroundWindow()
                    $currentPid = 0u
                    [void][DarnerCaptureKeys]::GetWindowThreadProcessId($currentFocus,[ref]$currentPid)
                    if ($currentPid -ne $process.Id) { $priorFocus = $currentFocus }
                    [void][DarnerCaptureKeys]::Focus($gameWindow)
                    if ([DarnerCaptureKeys]::GetForegroundWindow() -ne $gameWindow) {
                        New-Item -ItemType File -Path (Join-Path $run 'debug-needs-focus') | Out-Null
                        Write-Warning 'Select the Darner title window for the NVIDIA guide capture.'
                        $wait = [Diagnostics.Stopwatch]::StartNew()
                        while ([DarnerCaptureKeys]::GetForegroundWindow() -ne $gameWindow) {
                            if ($process.WaitForExit(250) -or $wait.Elapsed.TotalSeconds -ge 180) { throw 'The Darner title window did not receive focus.' }
                        }
                    }
                }
                $foregroundPid = 0u
                [void][DarnerCaptureKeys]::GetWindowThreadProcessId([DarnerCaptureKeys]::GetForegroundWindow(), [ref]$foregroundPid)
                if ($foregroundPid -ne $process.Id) { throw 'NVIDIA hotkeys require the foreground Darner window.' }
                $process.Modules | Where-Object ModuleName -Match '^(nvngx|sl\.)' |
                    Select-Object ModuleName,FileName | Export-Csv -LiteralPath (Join-Path $run 'debug-modules.csv') -NoTypeInformation
                Save-Shot 'debug-00-before-hotkeys'
                $referencePng = [Drawing.Image]::FromFile((Join-Path $shots 'debug-00-before-hotkeys.png'))
                try { $reference = [Drawing.Bitmap]::new($referencePng,96,54) } finally { $referencePng.Dispose() }
                try {
                    $fullscreenGuideSeen = $false
                    for ($i = 0; $i -le $DebugSteps; $i++) {
                        [void][DarnerCaptureKeys]::GetWindowThreadProcessId([DarnerCaptureKeys]::GetForegroundWindow(), [ref]$foregroundPid)
                        if ($foregroundPid -ne $process.Id) { throw 'The Darner window lost focus during the NVIDIA capture.' }
                        $functionKey = if ($i -eq 0) { 0x7A } else { 0x7B }
                        foreach ($key in 0x11,0x12,$functionKey) { [DarnerCaptureKeys]::keybd_event($key, 0, 0, [UIntPtr]::Zero) }
                        try { Start-Sleep -Milliseconds 55 } finally {
                            foreach ($key in $functionKey,0x12,0x11) { [DarnerCaptureKeys]::keybd_event($key, 0, 2, [UIntPtr]::Zero) }
                        }
                        Start-Sleep -Milliseconds 650
                        $view = if ($i -eq 0) { 'debug-00-after-f11' } else { 'rr-{0:00}' -f $i }
                        Save-Shot $view
                        $png = [Drawing.Image]::FromFile((Join-Path $shots "$view.png"))
                        $image = [Drawing.Bitmap]::new($png,96,54)
                        $png.Dispose()
                        $changed = 0
                        $changedOutsideInset = 0
                        try {
                            for ($y=0; $y -lt 54; $y++) {
                                for ($x=0; $x -lt 96; $x++) {
                                    $before = $reference.GetPixel($x,$y)
                                    $after = $image.GetPixel($x,$y)
                                    $difference = [Math]::Max([Math]::Abs($before.R-$after.R), [Math]::Max([Math]::Abs($before.G-$after.G),[Math]::Abs($before.B-$after.B)))
                                    if ($difference -ge 24) {
                                        $changed++
                                        if ($x -lt 72 -or $y -ge 16) { $changedOutsideInset++ }
                                    }
                                }
                            }
                        } finally { $image.Dispose() }
                        if ($i -gt 0 -and $changedOutsideInset -ge 1200) { $fullscreenGuideSeen = $true }
                        [pscustomobject]@{ shot = $view; pixelsChanged = $changed; outsideInsetChanged = $changedOutsideInset; sampledPixels = 5184 } |
                            Export-Csv -LiteralPath (Join-Path $run 'debug-pixels.csv') -NoTypeInformation -Append
                    }
                    if ($DebugSteps -ge 4 -and !$fullscreenGuideSeen) { throw 'The NVIDIA capture contains no visible fullscreen guide.' }
                } finally { $reference.Dispose() }
            } finally {
                $foregroundPid = 0u
                $foreground = [DarnerCaptureKeys]::GetForegroundWindow()
                [void][DarnerCaptureKeys]::GetWindowThreadProcessId($foreground,[ref]$foregroundPid)
                $restoreFocus = $DebugFocus -and $foregroundPid -eq $process.Id -and $foreground -ne $priorFocus
                if ($restoreFocus) {
                    if (![DarnerCaptureKeys]::Focus($priorFocus)) { Write-Warning 'Windows did not restore the previous foreground window.' }
                }
                if ($DebugFocus) {
                    [pscustomobject]@{
                        gameHadFocusAtExit = $foregroundPid -eq $process.Id
                        previousForegroundRestored = if ($restoreFocus) { [DarnerCaptureKeys]::GetForegroundWindow() -eq $priorFocus } else { $null }
                    } | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $run 'debug-focus.json')
                }
            }
        }

    } finally {
        try {
            if (!$process.HasExited) {
                Stop-Process -InputObject $process
                [void]$process.WaitForExit(15000)
            }
        } finally { $process.Dispose() }
    }
    Get-Content -LiteralPath (Join-Path $run 'shots.csv')
} finally {
    try { if ($CpuMask -gt 0) { $shell.ProcessorAffinity = $originalAffinity } } finally { $shell.PriorityClass = $originalPriority }
}

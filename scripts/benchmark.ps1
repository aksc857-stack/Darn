param(
    [string]$Exe = '',
    [Parameter(Mandatory)][string]$Name,
    [string]$Binary = "$PSScriptRoot\..\target\release\darner.exe",
    [string]$Root = "$env:LOCALAPPDATA\darner-perf-4080",
    [string]$Seed = '',
    [ValidateSet('4k','1440','1080to1440')][string]$Resolution = '1440',
    [string]$SettingsFile = '',
    [string]$Checkpoint = '',
    [switch]$SyntheticDepthProbe,
    [ValidateRange(0,180)][int]$CheckpointDelaySeconds = 60,
    [ValidateRange(1,86400)][int]$Seconds = 180,
    [string]$Dlss = 'balanced',
    [ValidateSet(0,2)][int]$FrameGen = 0,
    [string[]]$Set = @(),
    [string]$Affinity = '',
    [switch]$GpuTelemetry,
    [switch]$Pcie,
    [ValidateRange(1,30)][int]$GpuQueryTimeoutSeconds = 2,
    [ValidateRange(0,65536)][int]$MinCommitMiB = 4096,
    [ValidateRange(0,65536)][int]$MinPhysicalMiB = 4096,
    [ValidateRange(1,120)][int]$StallSeconds = 15,
    [ValidateRange(0,600)][int]$StartupGraceSeconds = 90
)
$ErrorActionPreference = 'Stop'
if ($SyntheticDepthProbe) {
    if ($Checkpoint -or $FrameGen -or $Seconds -gt 60) { throw 'Synthetic depth probes allow no checkpoint/framegen and at most 60 seconds.' }
} elseif (-not $Exe) { throw 'A title executable is required for a game benchmark.' }
$pauseFile = Join-Path $env:LOCALAPPDATA 'darner\benchmarks\graphics-tests-paused.json'
if (Test-Path -LiteralPath $pauseFile) {
    $pause = Get-Content -LiteralPath $pauseFile -Raw | ConvertFrom-Json
    $validation = $pause.validation
    if (-not $validation -or $validation.name -ne $Name -or $Seconds -gt $validation.maximum_seconds -or
        (Get-FileHash -LiteralPath $Binary).Hash -ne $validation.sha256) {
        throw "Graphics testing is paused after a machine crash. This run is not the recorded repair-validation build/name/duration in $pauseFile. No process was started."
    }
}
if (-not ('BenchmarkDesktop' -as [type])) { . "$PSScriptRoot\benchmark-desktop.ps1" }
if ($Name -notmatch '^[a-zA-Z0-9_-]+$') { throw 'Name must be alphanumeric with - or _.' }
if ($Pcie -and -not $GpuTelemetry) { throw 'PCIe sampling requires explicit -GpuTelemetry; driver telemetry is off by default.' }
$run = Join-Path $Root $Name
if (Test-Path -LiteralPath $run) { throw "Run already exists: $run" }
New-Item -ItemType Directory -Path $run -Force | Out-Null
if ($SettingsFile) {
    $SettingsFile = (Resolve-Path -LiteralPath $SettingsFile).ProviderPath
    # Use a private copy: the user's F1 settings must never be changed by a test.
    Copy-Item -LiteralPath $SettingsFile -Destination (Join-Path $run 'darner-settings.txt')
}
if ($SyntheticDepthProbe) {
    New-Item -ItemType Directory -Path (Join-Path $run 'data') | Out-Null
} else {
    if (-not $Seed) { $Seed = Join-Path $Root 'seed-data' }
    $Seed = (Resolve-Path -LiteralPath $Seed).ProviderPath
    Copy-Item -LiteralPath $Seed -Destination (Join-Path $run 'data') -Recurse
}
$Binary = (Resolve-Path -LiteralPath $Binary).ProviderPath
if (-not $SyntheticDepthProbe) { $Exe = (Resolve-Path -LiteralPath $Exe).ProviderPath }
$savedEnv = @{}
$envValues = @{
    DARNER_HOME = $run
    DARNER_CACHE_DIR = "$env:LOCALAPPDATA\darner\cache"
    DARNER_DATA_DIR = (Join-Path $run 'data')
    DARNER_STREAMLINE_DIR = "$env:LOCALAPPDATA\darner\nvidia-sdk\Streamline\bin\x64"
    DARNER_LOG = 'info'
}
$arguments = @('play', ('"{0}"' -f $Exe), '--res', $Resolution, '--dlss', $Dlss, '--fg-type', 'dlss', '--no-framegen-ready')
if ($FrameGen) { $arguments += @('--framegen', [string]$FrameGen) }
$switches = @(
    'DARNER_BENCH_BACKGROUND=1', 'DARNER_WARMUP_RESTART=0',
    'DARNER_MNK=0', 'DARNER_MOUSE_CAPTURE=0', 'DARNER_IME_ENGLISH=0',
    'DARNER_FULLSCREEN=0', 'DARNER_KEYS=15:Enter,25:Enter,35:Enter',
    "DARNER_KEYS_FILE=$run\keys.txt", "DARNER_CAPTURE_TRIGGER=$run\capture.request"
) + $Set
if ($Checkpoint) {
    $Checkpoint = (Resolve-Path -LiteralPath $Checkpoint).ProviderPath
    if ((Get-Item -LiteralPath $Checkpoint).Length -gt 4096) { throw 'Checkpoint is too large.' }
    $checkpointRoot = Join-Path $run 'checkpoint'
    New-Item -ItemType Directory -Path $checkpointRoot -Force | Out-Null
    Copy-Item -LiteralPath $Checkpoint -Destination (Join-Path $checkpointRoot 'scene.pose')
    $switches = @($switches | Where-Object { $_ -notmatch '^DARNER_CHECKPOINT_DIR=' })
    $switches += "DARNER_CHECKPOINT_DIR=$checkpointRoot"
}
if ($SyntheticDepthProbe) {
    $arguments = @('upscaler-check', '--validate', '--output', '640x480', '--iterations', '4')
    foreach ($setting in $switches) {
        $parts = $setting.Split('=', 2)
        if ($parts.Count -ne 2 -or $parts[0] -notmatch '^DARNER_[A-Z0-9_]+$') { throw 'Invalid probe setting.' }
        $envValues[$parts[0]] = $parts[1]
    }
    $envValues['DARNER_DLSS_MODE'] = $Dlss
    foreach ($key in @('DARNER_D3D12_DEBUG','DARNER_D3D12_ERROR_ABORT','DARNER_D3D12_ERROR_BREAK','DARNER_FATAL_BREAKPOINT','DARNER_CHECK_DEPTH_REUSE')) {
        $envValues[$key] = '1'
    }
    $switches = @($envValues.GetEnumerator() | Sort-Object Key | ForEach-Object { "$($_.Key)=$($_.Value)" })
} else {
    foreach ($setting in $switches) { $arguments += @('--set', ('"{0}"' -f $setting)) }
}
Set-Content -LiteralPath (Join-Path $run 'keys.txt') -Value ''
$manifest = [ordered]@{
    binary = $Binary; sha256 = (Get-FileHash -LiteralPath $Binary).Hash
    synthetic_depth_probe = [bool]$SyntheticDepthProbe
    seed = $Seed
    requested_resolution = $Resolution
    settings_file = $SettingsFile
    settings_sha256 = if ($SettingsFile) { (Get-FileHash -LiteralPath $SettingsFile).Hash } else { $null }
    checkpoint = $Checkpoint
    checkpoint_sha256 = if ($Checkpoint) { (Get-FileHash -LiteralPath $Checkpoint).Hash } else { $null }
    commit = (git -C "$PSScriptRoot\.." rev-parse HEAD); seconds = $Seconds
    dlss = $Dlss; switches = $switches; started = [DateTime]::UtcNow.ToString('o')
    requested_framegen_multiplier = $FrameGen
    affinity = $Affinity
    gpu_telemetry = [bool]$GpuTelemetry
    pcie_telemetry = [bool]$Pcie
    minimum_commit_free_mib = $MinCommitMiB
    minimum_physical_free_mib = $MinPhysicalMiB
    memory_columns = @('timestamp','commit_limit_mib','commit_free_mib','physical_free_mib')
    render_stall_seconds = $StallSeconds
    startup_grace_seconds = $StartupGraceSeconds
    working_tree_dirty = [bool](git -C "$PSScriptRoot\.." status --porcelain)
    gpu_columns = @('timestamp','utilization.gpu','utilization.memory','memory.used','power.draw','clocks.gr','temperature.gpu','pcie.link.gen.current','pcie.link.width.current')
}
foreach ($quarantinePath in @((Join-Path $Root 'quarantined-binaries.json'),
    (Join-Path $env:LOCALAPPDATA 'darner\benchmarks\quarantined-binaries.json'))) {
    if (Test-Path -LiteralPath $quarantinePath) {
        $quarantined = @(Get-Content -LiteralPath $quarantinePath -Raw | ConvertFrom-Json) |
            Where-Object { $_.sha256 -eq $manifest.sha256 }
        if ($quarantined) { throw "This local build is quarantined: $($quarantined[0].reason)" }
    }
}
$manifest | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $run 'run.json')
# Keep both the name and path stable for a given build/runtime, so driver
# application caches can warm between runs. Never alter CPU rules for the
# user's normal darner.exe. Every run records the complete executable hash.
$runtime = Join-Path (Split-Path $Binary) 'D3D12'
$runtimeKey = 'system'
if (Test-Path -LiteralPath (Join-Path $runtime 'D3D12Core.dll')) {
    $runtimeKey = (Get-FileHash -LiteralPath (Join-Path $runtime 'D3D12Core.dll')).Hash.Substring(0,12)
    $layers = Join-Path $runtime 'd3d12SDKLayers.dll'
    if (Test-Path -LiteralPath $layers) {
        $runtimeKey += '-' + (Get-FileHash -LiteralPath $layers).Hash.Substring(0,8)
    }
}
$bin = Join-Path $Root ('builds\' + $manifest.sha256.Substring(0,16) + '-' + $runtimeKey)
New-Item -ItemType Directory -Path $bin -Force | Out-Null
$staged = Join-Path $bin 'darner-benchmark.exe'
if (-not (Test-Path -LiteralPath $staged)) { Copy-Item -LiteralPath $Binary -Destination $staged }
if ((Get-FileHash -LiteralPath $staged).Hash -ne $manifest.sha256) { throw 'Staged executable hash mismatch.' }
if ((Test-Path -LiteralPath $runtime) -and -not (Test-Path -LiteralPath (Join-Path $bin 'D3D12'))) {
    Copy-Item -LiteralPath $runtime -Destination (Join-Path $bin 'D3D12') -Recurse
}
$Binary = Join-Path $bin 'darner-benchmark.exe'
$gameProcess = $null
$collector = $null
$guard = $null
$probe = $null
$gpuWatcher = $null
$gpuEventName = 'Darner-benchmark-gpu-' + [Guid]::NewGuid().ToString('N')
$runMutex = [Threading.Mutex]::new($false, 'Local\Darner-Isolated-Benchmark')
$ownsMutex = $false
$desktopForRun = [IntPtr]::Zero
try {
    try { $ownsMutex = $runMutex.WaitOne(0) } catch [Threading.AbandonedMutexException] { $ownsMutex = $true }
    if (-not $ownsMutex) { throw 'Another isolated benchmark is already running.' }
    if (Get-Process -Name 'darner*' -ErrorAction SilentlyContinue) { throw 'A Darner process is already running; this test will not overlap it.' }
    if (($MinCommitMiB -and [BenchmarkDesktop]::AvailableCommitMiB() -lt $MinCommitMiB) -or
        ($MinPhysicalMiB -and [BenchmarkDesktop]::AvailablePhysicalMiB() -lt $MinPhysicalMiB)) { throw 'Not enough memory headroom to start this benchmark.' }
    # Subscribe to new fault/recovery events, without touching the driver.
    $query = [System.Diagnostics.Eventing.Reader.EventLogQuery]::new('System',
        [System.Diagnostics.Eventing.Reader.PathType]::LogName,
        "*[System[(Provider[@Name='nvlddmkm'] and (EventID=14 or EventID=153)) or (Provider[@Name='Display'] and EventID=4101)]]")
    $gpuWatcher = [System.Diagnostics.Eventing.Reader.EventLogWatcher]::new($query)
    Register-ObjectEvent -InputObject $gpuWatcher -EventName EventRecordWritten -SourceIdentifier $gpuEventName | Out-Null
    $gpuWatcher.Enabled = $true
    foreach ($key in $envValues.Keys) {
        $savedEnv[$key] = [Environment]::GetEnvironmentVariable($key, 'Process')
        [Environment]::SetEnvironmentVariable($key, $envValues[$key], 'Process')
    }
    $manifest['started'] = [DateTime]::UtcNow.ToString('o')
    $gameProcess = [BenchmarkDesktop]::Start($Binary, ($arguments -join ' '), (Split-Path $Binary), $run, $Affinity)
    $desktopForRun = [BenchmarkDesktop]::Desktop
    $gameProcess.EnableRaisingEvents = $true
    $guard = [BenchmarkGuard]::new($gameProcess, $Seconds, $MinCommitMiB, $MinPhysicalMiB,
        (Join-Path $run 'stderr.txt'), $StartupGraceSeconds, $StallSeconds)
    if ($Pcie) {
        $python = (Get-Command python -ErrorAction Stop).Source
        $collectorArgs = @(('"{0}"' -f (Join-Path $PSScriptRoot 'collect-pcie.py')), '--pid', $gameProcess.Id, '--out', ('"{0}"' -f (Join-Path $run 'pcie.csv')), '--interval', '1')
        $collector = Start-Process -FilePath $python -ArgumentList $collectorArgs -WindowStyle Hidden -PassThru -RedirectStandardError (Join-Path $run 'pcie-errors.txt')
        $collector.EnableRaisingEvents = $true
        [BenchmarkDesktop]::AttachOwnedProcess($gameProcess.Id, $collector)
        $collector.PriorityClass = 'BelowNormal'
    }
    Set-Content -LiteralPath (Join-Path $run 'pid.txt') -Value $gameProcess.Id
    $manifest['launch_binary'] = $Binary
    $manifest | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $run 'run.json')
    Write-Output "Run $Name PID $($gameProcess.Id), $Seconds seconds, logs in $run"
    $timer = [Diagnostics.Stopwatch]::StartNew()
    $checkpointDone = -not [bool]$Checkpoint
    $checkpointAttempt = 0
    $checkpointId = ''
    $checkpointNext = $CheckpointDelaySeconds
    $checkpointSent = 0
    $checkpointPrepared = $false
    $checkpointStage = 'restore'
    $finalCaptureRequested = $false
    $finalCaptureAt = [Math]::Max(0, $Seconds - 4)
    $nextTelemetry = 0
    $nextProcessSample = 0
    $nvidia = if ($GpuTelemetry) { (Get-Command nvidia-smi -ErrorAction Stop).Source } else { $null }
    while (-not $gameProcess.HasExited -and $timer.Elapsed.TotalSeconds -lt $Seconds) {
        foreach ($event in @(Get-Event -SourceIdentifier $gpuEventName -ErrorAction SilentlyContinue)) {
            $record = $event.SourceEventArgs.EventRecord
            try {
                if ($record) {
                    $guard.Stop('gpu_driver_event')
                    $manifest['gpu_fault'] = @{ provider=$record.ProviderName; id=$record.Id; time=$record.TimeCreated.ToUniversalTime().ToString('o') }
                    throw "GPU fault/recovery event $($record.Id); stopping this benchmark."
                }
                if ($event.SourceEventArgs.EventException) { throw $event.SourceEventArgs.EventException }
            } finally {
                if ($record) { $record.Dispose() }
                Remove-Event -EventIdentifier $event.EventIdentifier
            }
        }
        if ($guard.Reason) {
            if ($guard.Reason -eq 'duration_limit') { break }
            throw "Benchmark watchdog stopped the run: $($guard.Reason)"
        }
        if ($MinCommitMiB) {
            $commitFree = [BenchmarkDesktop]::AvailableCommitMiB()
            if ($commitFree -lt $MinCommitMiB) {
                $manifest['stopped_for_commit_pressure'] = $true
                $manifest['commit_free_mib_at_stop'] = $commitFree
                $guard.Stop('commit_headroom')
                throw "Stopping this benchmark: only $commitFree MiB of commit headroom remains."
            }
        }
        if ($Checkpoint) {
            $health = Get-Content -LiteralPath (Join-Path $checkpointRoot 'health.txt') -Raw -ErrorAction SilentlyContinue
            if ($health -and $health.StartsWith('lost ')) {
                $manifest['checkpoint_invalid'] = $health.Trim()
                throw $health
            }
        }
        if ($Checkpoint -and $checkpointDone -and -not $finalCaptureRequested -and $timer.Elapsed.TotalSeconds -ge $finalCaptureAt) {
            # The initial image follows pose restoration. Also capture after
            # the measured interval, once camera interpolation and animation
            # have settled; keep its readback/encoding out of the FPS window.
            Set-Content -LiteralPath (Join-Path $run 'capture.request') -Value ([DateTime]::UtcNow.ToString('o'))
            $manifest['capture_final_request_seconds'] = $timer.Elapsed.TotalSeconds
            $finalCaptureRequested = $true
        }
        if (-not $checkpointDone) {
            if (-not $checkpointPrepared -and $timer.Elapsed.TotalSeconds -ge [Math]::Max(0,$checkpointNext-5)) {
                # Leave the title's spawn activity before applying a pose. A
                # running bathroom/TV task can otherwise move the player back.
                Add-Content -LiteralPath (Join-Path $run 'keys.txt') -Value @('W 0.8','Back 0.1 1')
                $checkpointPrepared = $true
            }
            if ($checkpointId) {
                $response = Get-Content -LiteralPath (Join-Path $checkpointRoot 'response.txt') -Raw -ErrorAction SilentlyContinue
                if (-not $response -or -not $response.StartsWith($checkpointId + ' ')) {
                    $response = Get-Content -LiteralPath (Join-Path $checkpointRoot 'responses.log') -Tail 32 -ErrorAction SilentlyContinue |
                        Where-Object { $_.StartsWith($checkpointId + ' ') } | Select-Object -Last 1
                }
                if ($response -and $response.StartsWith($checkpointId + ' ')) {
                    if ($response.StartsWith($checkpointId + ' ok ')) {
                        if ($checkpointStage -eq 'restore') {
                            # At the outdoor point, X drops a carried drink.
                            # Let that finish (or a jump, with empty hands)
                            # before the final pose restore and stability check.
                            Add-Content -LiteralPath (Join-Path $run 'keys.txt') -Value 'X 0.4'
                            $manifest['checkpoint_initial_restore_seconds'] = $timer.Elapsed.TotalSeconds
                            $checkpointStage = 'hold'
                            $checkpointId = ''
                            $checkpointNext = $timer.Elapsed.TotalSeconds + 3
                        } else {
                            $checkpointDone = $true
                            $manifest['checkpoint_settled_seconds'] = $timer.Elapsed.TotalSeconds
                            $manifest['checkpoint_response'] = $response.Trim()
                            $manifest | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $run 'run.json')
                            Write-Output ("Checkpoint restored and view held at {0:N2} seconds: {1}" -f $timer.Elapsed.TotalSeconds, $response.Trim())
                            Set-Content -LiteralPath (Join-Path $run 'capture.request') -Value ([DateTime]::UtcNow.ToString('o'))
                        }
                    } else {
                        Add-Content -LiteralPath (Join-Path $run 'checkpoint-attempts.txt') -Value $response.Trim()
                        if ($checkpointAttempt -ge 6) { throw "Checkpoint failed: $response" }
                        $checkpointId = ''
                        $checkpointNext = $timer.Elapsed.TotalSeconds + 5
                        $checkpointPrepared = $false
                        $checkpointStage = 'restore'
                    }
                } elseif ($timer.Elapsed.TotalSeconds - $checkpointSent -gt 30) {
                    throw 'Checkpoint was not acknowledged; stopping this run before collecting a different scene.'
                }
            } elseif ($timer.Elapsed.TotalSeconds -ge $checkpointNext) {
                $checkpointAttempt++
                $checkpointId = 'benchmark-' + [Guid]::NewGuid().ToString('N')
                [IO.File]::WriteAllText((Join-Path $checkpointRoot 'command.txt'), "$checkpointId $checkpointStage scene", [Text.UTF8Encoding]::new($false))
                $checkpointSent = $timer.Elapsed.TotalSeconds
            }
        }
        if ($GpuTelemetry) {
            if (-not $probe -and $timer.Elapsed.TotalSeconds -ge $nextTelemetry) {
                $probe = [BenchmarkProbe]::new($nvidia, '--query-gpu=timestamp,utilization.gpu,utilization.memory,memory.used,power.draw,clocks.gr,temperature.gpu,pcie.link.gen.current,pcie.link.width.current --format=csv,noheader,nounits', $gameProcess.Id)
                $nextTelemetry = $timer.Elapsed.TotalSeconds + 2
            }
            if ($probe) {
                $probeStatus = $probe.Poll($GpuQueryTimeoutSeconds * 1000)
                if ($probeStatus -eq 'ok') {
                    Add-Content -LiteralPath (Join-Path $run 'gpu.csv') -Value $probe.Output.TrimEnd()
                    $probe.Dispose(); $probe = $null
                } elseif ($probeStatus -ne 'running') {
                    $manifest['gpu_telemetry_failure'] = $probeStatus
                    $guard.Stop('gpu_telemetry_' + $probeStatus)
                    throw "GPU telemetry $probeStatus; stopping this test without waiting on the driver."
                }
            }
        }
        Start-Sleep -Milliseconds 250
        $gameProcess.Refresh()
        if (-not $gameProcess.HasExited -and $timer.Elapsed.TotalSeconds -ge $nextProcessSample) {
            ('{0:o},{1},{2},{3}' -f [DateTime]::UtcNow, [BenchmarkDesktop]::CommitLimitMiB(),
                [BenchmarkDesktop]::AvailableCommitMiB(), [BenchmarkDesktop]::AvailablePhysicalMiB()) |
                Add-Content -LiteralPath (Join-Path $run 'memory.csv')
            ('{0:o},{1},{2},{3},{4:x}' -f [DateTime]::UtcNow, $gameProcess.CPU, $gameProcess.WorkingSet64, $gameProcess.PrivateMemorySize64, $gameProcess.ProcessorAffinity.ToInt64()) | Add-Content -LiteralPath (Join-Path $run 'process.csv')
            $nextProcessSample = $timer.Elapsed.TotalSeconds + 2
        }
    }
    if ($guard.Reason -and $guard.Reason -ne 'duration_limit') {
        throw "Benchmark watchdog stopped the run: $($guard.Reason)"
    }
    if (-not $gameProcess.HasExited) {
        # Only the process created for this run, using a disposable save copy.
        $guard.Stop('duration_limit')
        if (-not $gameProcess.WaitForExit(5000)) { $manifest['termination_pending'] = $true }
    }
    $manifest['stopped_at_limit'] = $guard.Reason -eq 'duration_limit' -or $timer.Elapsed.TotalSeconds -ge $Seconds
    if (-not $manifest['stopped_at_limit']) { $manifest['ended_early'] = $true }
    if ($gameProcess.HasExited) { $manifest['exit_code'] = $gameProcess.ExitCode }
    $manifest['elapsed_seconds'] = $timer.Elapsed.TotalSeconds
} catch {
    $manifest['runner_error'] = $_.Exception.Message
    throw
} finally {
    if ($guard) {
        if ($gameProcess -and -not $gameProcess.HasExited) { $guard.Stop('controller_cleanup') }
        $manifest['watchdog_reason'] = $guard.Reason
        $guard.Dispose()
    }
    if ($gameProcess) {
        [BenchmarkDesktop]::CloseOwned($gameProcess.Id)
        if ($gameProcess.WaitForExit(5000)) { $manifest['exit_code'] = $gameProcess.ExitCode }
        else { $manifest['termination_pending'] = $true }
    }
    if ($probe) { $probe.Dispose() }
    if ($timer) { $manifest['elapsed_seconds'] = $timer.Elapsed.TotalSeconds }
    $manifest['finished'] = [DateTime]::UtcNow.ToString('o')
    if ($collector) { $collector.Dispose() }
    if ($desktopForRun -ne [IntPtr]::Zero) { [BenchmarkDesktop]::CloseDesktop($desktopForRun) | Out-Null }
    if ($gpuWatcher) { $gpuWatcher.Enabled = $false; $gpuWatcher.Dispose() }
    Unregister-Event -SourceIdentifier $gpuEventName -ErrorAction SilentlyContinue
    Get-Event -SourceIdentifier $gpuEventName -ErrorAction SilentlyContinue | Remove-Event -ErrorAction SilentlyContinue
    if ($ownsMutex) { $runMutex.ReleaseMutex() }
    $runMutex.Dispose()
    foreach ($key in $savedEnv.Keys) { [Environment]::SetEnvironmentVariable($key, $savedEnv[$key], 'Process') }
    $manifest | ConvertTo-Json -Depth 4 | Set-Content -LiteralPath (Join-Path $run 'run.json')
}

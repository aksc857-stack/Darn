# CPU-only supervision regressions. No game, D3D device or NVIDIA API is used.
param(
    [string]$Root = (Join-Path $env:TEMP ('darner-guard-tests-' + [Guid]::NewGuid().ToString('N'))),
    [switch]$GuardOnly
)
$ErrorActionPreference = 'Stop'
if (Test-Path -LiteralPath $Root) { throw 'Choose a fresh test output directory.' }
New-Item -ItemType Directory -Path $Root | Out-Null
$Root = (Resolve-Path -LiteralPath $Root).ProviderPath
. "$PSScriptRoot\benchmark-desktop.ps1"
$fixtureSource = Join-Path $Root 'fixture.cs'
$fixtureExe = Join-Path $Root 'fixture.exe'
@'
using System;
using System.Diagnostics;
using System.Threading;
class Fixture {
    static void Main(string[] args) {
        string mode = args.Length > 0 && args[0].StartsWith("--") ? args[0] : "--frames";
        mode = Environment.GetEnvironmentVariable("DARNER_GUARD_FIXTURE_MODE") ?? mode;
        if (mode == "--flood") {
            for (int i=0;i<4096;i++) Console.WriteLine(new string('x',128));
            Console.Error.WriteLine("synthetic diagnostic"); return;
        }
        if (mode == "--child") {
            Process child = Process.Start(new ProcessStartInfo(Process.GetCurrentProcess().MainModule.FileName,"--hang") {
                UseShellExecute=false,CreateNoWindow=true,WindowStyle=ProcessWindowStyle.Hidden
            });
            Console.WriteLine(child.Id); Console.Out.Flush();
        }
        for (;;) {
            if (mode == "--frames") Console.Error.WriteLine("SYNTHETIC darner_gpu::host: 1.0 fps, 1000.0 ms/frame");
            if (mode == "--noise") Console.Error.WriteLine("SYNTHETIC xmem heartbeat, not a rendered frame");
            if (mode.StartsWith("--validation-")) Console.Error.WriteLine("SYNTHETIC darner_gpu::host: D3D12: validation fixture id=538 severity=" + mode.Substring(13));
            Thread.Sleep(50);
        }
    }
}
'@ | Set-Content -LiteralPath $fixtureSource -Encoding ASCII
$compiler = Join-Path $env:WINDIR 'Microsoft.NET\Framework64\v4.0.30319\csc.exe'
& $compiler /nologo /target:exe ("/out:$fixtureExe") $fixtureSource
if ($LASTEXITCODE -ne 0) { throw 'Fixture compilation failed.' }
function Assert($condition, [string]$message) { if (-not $condition) { throw $message } }
function Start-Fixture([string]$name,[string]$mode) {
    $dir = Join-Path $Root $name
    New-Item -ItemType Directory -Path $dir | Out-Null
    $child = [BenchmarkDesktop]::Start($fixtureExe,$mode,$Root,$dir,'')
    return @{ child=$child; dir=$dir; desktop=[BenchmarkDesktop]::Desktop }
}
function Close-Fixture($fixture,$guard) {
    if ($guard) { $guard.Dispose() }
    [BenchmarkDesktop]::CloseOwned($fixture.child.Id)
    Assert ($fixture.child.WaitForExit(5000)) 'Synthetic child did not terminate.'
    [void][BenchmarkDesktop]::CloseDesktop($fixture.desktop)
    $fixture.child.Dispose()
}

$f = Start-Fixture 'deadline' '--hang'
$guard = [BenchmarkGuard]::new($f.child,0.6,0,0,(Join-Path $f.dir 'stderr.txt'),90,15)
try {
    # The controller deliberately does no polling while blocked.
    Start-Sleep -Milliseconds 1600
    Assert $f.child.HasExited 'Independent deadline did not stop the child.'
    Assert ($guard.Reason -eq 'duration_limit') 'Wrong deadline reason.'
} finally { Close-Fixture $f $guard }
Write-Output 'PASS: deadline runs while controller is blocked'

$f = Start-Fixture 'noise' '--noise'
$guard = [BenchmarkGuard]::new($f.child,10,0,0,(Join-Path $f.dir 'stderr.txt'),0.3,0.6)
try {
    Assert ($f.child.WaitForExit(4000)) 'Stalled renderer was kept alive by unrelated log activity.'
    Assert ($guard.Reason -eq 'render_stalled') 'Wrong stall reason.'
} finally { Close-Fixture $f $guard }
Write-Output 'PASS: unrelated log activity does not hide a rendering stall'

$f = Start-Fixture 'frames' '--frames'
$guard = [BenchmarkGuard]::new($f.child,2.0,0,0,(Join-Path $f.dir 'stderr.txt'),0.5,0.7)
try {
    Assert ($f.child.WaitForExit(5000)) 'Progressing fixture did not stop at deadline.'
    Assert ($guard.Reason -eq 'duration_limit') 'Frame progress was incorrectly classified as a stall.'
} finally { Close-Fixture $f $guard }
Write-Output 'PASS: actual frame log markers keep the progress check alive'

foreach ($severity in @(0,1,2)) {
    $f = Start-Fixture "validation-$severity" "--validation-$severity"
    $guard = [BenchmarkGuard]::new($f.child,0.8,0,0,(Join-Path $f.dir 'stderr.txt'),90,15)
    try {
        Assert ($f.child.WaitForExit(4000)) 'Validation fixture did not stop.'
        $expected = if ($severity -lt 2) { 'd3d12_validation_error' } else { 'duration_limit' }
        Assert ($guard.Reason -eq $expected) "Unexpected validation-stop classification for severity $severity."
    } finally { Close-Fixture $f $guard }
}
Write-Output 'PASS: D3D12 errors/corruption stop the job; warnings do not'

$f = Start-Fixture 'probe' '--hang'
$guard = [BenchmarkGuard]::new($f.child,10,0,0,(Join-Path $f.dir 'stderr.txt'),90,15)
$probe = $null
try {
    $probe = [BenchmarkProbe]::new($fixtureExe,'--flood',$f.child.Id)
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do { $state = $probe.Poll(2500); Start-Sleep -Milliseconds 20 } while ($state -eq 'running' -and $timer.Elapsed.TotalSeconds -lt 4)
    Assert ($state -eq 'ok') 'Large probe output blocked the subprocess.'
    Assert ($probe.Output.Length -le 16386) 'Probe output was not bounded.'
    Assert ($probe.Error -match 'synthetic diagnostic') 'Probe error output was lost.'
    $probe.Dispose(); $probe = [BenchmarkProbe]::new($fixtureExe,'--hang',$f.child.Id)
    $timer.Restart()
    do { $state = $probe.Poll(150); Start-Sleep -Milliseconds 20 } while ($state -eq 'running' -and $timer.Elapsed.TotalSeconds -lt 2)
    Assert ($state -eq 'timeout') 'Hung telemetry was not timed out.'
    Assert ($timer.Elapsed.TotalSeconds -lt 1.5) 'Probe polling blocked the controller.'
    $guard.Stop('synthetic_probe_timeout')
} finally { if ($probe) { $probe.Dispose() }; Close-Fixture $f $guard }
Write-Output 'PASS: bounded probe output and hung-query timeout'

$f = Start-Fixture 'descendants' '--child'
$descendant = $null
try {
    $timer = [Diagnostics.Stopwatch]::StartNew()
    do {
        $idText = Get-Content -LiteralPath (Join-Path $f.dir 'stdout.txt') -ErrorAction SilentlyContinue
        if ($idText) { break }
        Start-Sleep -Milliseconds 20
    } while ($timer.Elapsed.TotalSeconds -lt 3)
    Assert ([bool]$idText) 'Fixture did not create its descendant.'
    $descendant = [Diagnostics.Process]::GetProcessById([int]$idText)
    $descendant.EnableRaisingEvents = $true
    [BenchmarkDesktop]::CloseOwned($f.child.Id)
    Assert ($descendant.WaitForExit(5000)) 'Closing the owned job left a descendant running.'
} finally { Close-Fixture $f $null; if ($descendant) { $descendant.Dispose() } }
Write-Output 'PASS: job closure stops owned descendants'

$controllerSource = Join-Path $Root 'controller.ps1'
$controllerDir = Join-Path $Root 'controller-exit'
New-Item -ItemType Directory -Path $controllerDir | Out-Null
@'
param([string]$DesktopScript,[string]$Fixture,[string]$Output)
$ErrorActionPreference='Stop'
. $DesktopScript
$child=[BenchmarkDesktop]::Start($Fixture,'--hang',(Split-Path $Fixture),$Output,'')
Set-Content -LiteralPath (Join-Path $Output 'child.pid') -Value $child.Id
while (-not $child.HasExited) { Start-Sleep -Milliseconds 250 }
'@ | Set-Content -LiteralPath $controllerSource -Encoding ASCII
$controller = Start-Process powershell.exe -WindowStyle Hidden -PassThru -ArgumentList @(
    '-NoProfile','-File',('"'+$controllerSource+'"'),'-DesktopScript',('"'+(Join-Path $PSScriptRoot 'benchmark-desktop.ps1')+'"'),
    '-Fixture',('"'+$fixtureExe+'"'),'-Output',('"'+$controllerDir+'"')
) -RedirectStandardOutput (Join-Path $controllerDir 'controller.out') -RedirectStandardError (Join-Path $controllerDir 'controller.err')
$controller.EnableRaisingEvents=$true
$orphan = $null
try {
    $timer=[Diagnostics.Stopwatch]::StartNew()
    do {
        $childId=Get-Content -LiteralPath (Join-Path $controllerDir 'child.pid') -ErrorAction SilentlyContinue
        if ($childId) { break }
        if ($controller.HasExited) { throw ('Controller failed: '+(Get-Content (Join-Path $controllerDir 'controller.err') -Raw)) }
        Start-Sleep -Milliseconds 100
    } while ($timer.Elapsed.TotalSeconds -lt 10)
    Assert ([bool]$childId) 'Controller did not report its child.'
    $orphan=[Diagnostics.Process]::GetProcessById([int]$childId)
    $orphan.EnableRaisingEvents=$true
    $controller.Kill()
    Assert ($controller.WaitForExit(5000)) 'Synthetic controller did not exit.'
    Assert ($orphan.WaitForExit(5000)) 'An interrupted controller left its workload running.'
} finally {
    if (-not $controller.HasExited) { $controller.Kill(); [void]$controller.WaitForExit(5000) }
    $controller.Dispose()
    if ($orphan) { $orphan.Dispose() }
}
Write-Output 'PASS: abrupt controller exit cleans up its child (Windows PowerShell 5)'

foreach ($kind in @('commit','physical')) {
    $f=Start-Fixture ('headroom-'+$kind) '--hang'
    $commit=if ($kind -eq 'commit') { [System.UInt64]::MaxValue } else { 0 }
    $physical=if ($kind -eq 'physical') { [System.UInt64]::MaxValue } else { 0 }
    $guard=[BenchmarkGuard]::new($f.child,10,$commit,$physical,(Join-Path $f.dir 'stderr.txt'),90,15)
    try {
        Assert ($f.child.WaitForExit(4000)) 'Headroom guard did not terminate the synthetic process.'
        Assert ($guard.Reason -eq ($kind+'_headroom')) 'Wrong headroom stop reason.'
    } finally { Close-Fixture $f $guard }
}
Write-Output 'PASS: memory guards without allocating or exhausting memory'

if ($GuardOnly) {
    Write-Output 'Guard-only checks complete; full runner/quarantine integration checks were not requested.'
    return
}

$seed = Join-Path $Root 'seed'
New-Item -ItemType Directory -Path $seed | Out-Null
& "$PSScriptRoot\benchmark.ps1" -Exe $fixtureExe -Binary $fixtureExe -Name cpu-only-runner `
    -Root $Root -Seed $seed -Seconds 2 -MinCommitMiB 0 -MinPhysicalMiB 0
$manifest = Get-Content -LiteralPath (Join-Path $Root 'cpu-only-runner\run.json') -Raw | ConvertFrom-Json
Assert $manifest.stopped_at_limit 'Runner did not record its deadline stop.'
Assert (-not $manifest.gpu_telemetry) 'GPU telemetry unexpectedly enabled in the CPU fixture.'
Assert (-not $manifest.termination_pending) 'Runner failed to reap the CPU fixture.'
Write-Output "PASS: complete CPU-only runner; artifacts in $Root"

$previousMode=$env:DARNER_GUARD_FIXTURE_MODE
$rejected=$false
try {
    $env:DARNER_GUARD_FIXTURE_MODE='--noise'
    try {
        & "$PSScriptRoot\benchmark.ps1" -Exe $fixtureExe -Binary $fixtureExe -Name cpu-only-stall `
            -Root $Root -Seed $seed -Seconds 5 -MinCommitMiB 0 -MinPhysicalMiB 0 -StartupGraceSeconds 1 -StallSeconds 1
    } catch { $rejected=$_.Exception.Message -match 'render_stalled' }
} finally { $env:DARNER_GUARD_FIXTURE_MODE=$previousMode }
Assert $rejected 'The runner accepted a watchdog stall as a successful run.'
$manifest=Get-Content -LiteralPath (Join-Path $Root 'cpu-only-stall\run.json') -Raw | ConvertFrom-Json
Assert ($manifest.watchdog_reason -eq 'render_stalled' -and $manifest.runner_error) 'Stall failure missing from manifest.'
Write-Output 'PASS: runner records and rejects a rendering stall'

@{sha256=(Get-FileHash -LiteralPath $fixtureExe).Hash;reason='Synthetic quarantine test'} |
    ConvertTo-Json | Set-Content -LiteralPath (Join-Path $Root 'quarantined-binaries.json')
$rejected=$false
try {
    & "$PSScriptRoot\benchmark.ps1" -Exe $fixtureExe -Binary $fixtureExe -Name cpu-quarantined -Root $Root -Seed $seed -Seconds 1
} catch { $rejected=$_.Exception.Message -match 'quarantined' }
Assert $rejected 'Quarantined fixture was not refused.'
Assert (-not (Test-Path -LiteralPath (Join-Path $Root 'cpu-quarantined\pid.txt'))) 'Quarantine was checked after process creation.'
Write-Output 'PASS: quarantined binaries are refused before launch'

# Exercise the launcher's STA runspace and WinForms message loop without showing a window.
. (Join-Path (Split-Path -Parent $PSScriptRoot) 'preload-window.ps1')

Describe 'Closing the preload display' {
    It 'finishes the UI callback before shutdown, including a second close' {
        $saved = $script:PreloadWindowUi
        try {
            $script:PreloadWindowUi = {
                param($sync)
                Add-Type -AssemblyName System.Windows.Forms
                $context = New-Object Windows.Forms.ApplicationContext
                $timer = New-Object Windows.Forms.Timer
                $timer.Interval = 50
                $timer.Add_Tick({
                    if ($sync.Close -or $sync.UserClosed) {
                        $timer.Stop()
                        $context.ExitThread()
                    }
                })
                $timer.Start()
                $sync.Ready = $true
                try { [Windows.Forms.Application]::Run($context) } finally {
                    $timer.Dispose()
                    $context.Dispose()
                    $sync.Finished = $true
                }
            }
            foreach ($case in 'immediate', 'running', 'already closed') {
                $w = Start-PreloadWindow
                $async = $w.Async
                $ps = $w.PowerShell
                $rs = $ps.Runspace
                try {
                    if ($case -ne 'immediate') {
                        $time = [Diagnostics.Stopwatch]::StartNew()
                        while (-not $w.Ready -and $time.Elapsed.TotalSeconds -lt 5) { Start-Sleep -Milliseconds 5 }
                        $w.Ready | Should Be $true
                    }
                    if ($case -eq 'already closed') {
                        $w.UserClosed = $true
                        $async.AsyncWaitHandle.WaitOne(5000) | Should Be $true
                    }
                    Close-PreloadWindow $w
                    $w.Finished | Should Be $true
                    $async.IsCompleted | Should Be $true
                    Close-PreloadWindow $w
                } finally {
                    if ($w.PowerShell) {
                        $w.Close = $true
                        if ($async.AsyncWaitHandle.WaitOne(5000)) { [void]$ps.EndInvoke($async) }
                        $ps.Dispose()
                        $rs.Dispose()
                    }
                }
            }
        } finally { $script:PreloadWindowUi = $saved }
    }
}

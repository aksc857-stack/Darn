param([Parameter(Mandatory)][int]$GamePid)

$ErrorActionPreference = 'Stop'
if (!('WatchWindowPlacement' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
public static class WatchWindowPlacement {
    [StructLayout(LayoutKind.Sequential)] public struct Rect { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct Point { public int X, Y; }
    [StructLayout(LayoutKind.Sequential)] public struct MonitorInfo { public int Size; public Rect Monitor, Work; public uint Flags; }
    public delegate bool Enumerate(IntPtr window, IntPtr param);
    [DllImport("user32.dll")] static extern bool EnumWindows(Enumerate visit, IntPtr param);
    [DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr window, out uint process);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr window);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr window, out Rect rect);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetWindowText(IntPtr window, StringBuilder text, int length);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] static extern int GetClassName(IntPtr window, StringBuilder text, int length);
    [DllImport("user32.dll")] public static extern IntPtr MonitorFromWindow(IntPtr window, uint flags);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern bool GetMonitorInfo(IntPtr monitor, ref MonitorInfo info);
    [DllImport("user32.dll", SetLastError=true)] public static extern bool SetWindowPos(IntPtr window, IntPtr insertAfter, int x, int y, int width, int height, uint flags);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int GetWindowLong(IntPtr window, int index);
    [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern int SetWindowLong(IntPtr window, int index, int style);
    [DllImport("user32.dll")] public static extern IntPtr WindowFromPoint(Point point);
    [DllImport("user32.dll")] public static extern IntPtr GetAncestor(IntPtr window, uint flags);
    [DllImport("user32.dll")] public static extern bool GetClipCursor(out Rect rect);
    [DllImport("user32.dll")] public static extern int GetSystemMetrics(int index);
    [DllImport("dwmapi.dll")] static extern int DwmGetWindowAttribute(IntPtr window, uint attribute, out uint result, uint bytes);
    public sealed class Window {
        public IntPtr Handle;
        public string Title;
        public string Class;
        public Rect Bounds;
        public bool Cloaked;
        public bool Visible;
    }
    public static Window[] Windows(int process) {
        var windows = new List<Window>();
        EnumWindows((window, _) => {
            GetWindowThreadProcessId(window, out uint owner);
            if (owner != process) return true;
            var title = new StringBuilder(256);
            var name = new StringBuilder(256);
            GetWindowText(window, title, title.Capacity);
            GetClassName(window, name, name.Capacity);
            GetWindowRect(window, out Rect rect);
            DwmGetWindowAttribute(window, 14, out uint cloaked, 4);
            windows.Add(new Window {Handle=window, Title=title.ToString(), Class=name.ToString(), Bounds=rect, Cloaked=cloaked!=0, Visible=IsWindowVisible(window)});
            return true;
        }, IntPtr.Zero);
        return windows.ToArray();
    }
}
'@
}
$game = Get-Process -Id $GamePid
if ($game.Name -ne 'darner') { throw 'The target PID does not belong to Darner.' }
$before = [WatchWindowPlacement]::GetForegroundWindow()
$foregroundPid = 0u
[void][WatchWindowPlacement]::GetWindowThreadProcessId($before,[ref]$foregroundPid)
$session = if ($foregroundPid) { (Get-Process -Id $foregroundPid).SessionId }
if (!$before -or $session -ne $game.SessionId) { throw 'The Darner window and foreground window have different Windows sessions.' }
$clock = [Diagnostics.Stopwatch]::StartNew()
do {
    if ($game.WaitForExit(100)) { throw 'Darner exited before its watch window opened.' }
    $title = [WatchWindowPlacement]::Windows($GamePid) |
        Where-Object { $_.Visible -and !$_.Cloaked -and $_.Title -and $_.Class -ne 'ConsoleWindowClass' } |
        Sort-Object @{ Expression = { $_.Class -eq 'sgaWindowClass' }; Descending = $true },
            @{ Expression = { ($_.Bounds.Right-$_.Bounds.Left)*($_.Bounds.Bottom-$_.Bounds.Top) }; Descending = $true } |
        Select-Object -First 1
} until ($title -or $clock.Elapsed.TotalSeconds -ge 15)
if (!$title) { throw 'Darner has no visible title window on the current Windows desktop.' }
$work = [WatchWindowPlacement+MonitorInfo]::new()
$work.Size = [Runtime.InteropServices.Marshal]::SizeOf([type][WatchWindowPlacement+MonitorInfo])
$monitor = [WatchWindowPlacement]::MonitorFromWindow($before,2)
if (![WatchWindowPlacement]::GetMonitorInfo($monitor,[ref]$work)) { throw 'Windows did not report the active display work area.' }
$width = [Math]::Min(960,$work.Work.Right-$work.Work.Left-56)
$height = [int]($width * 9 / 16)
$x = $work.Work.Right-$width-28
$y = $work.Work.Top+28
$style = [WatchWindowPlacement]::GetWindowLong($title.Handle,-20)
[void][WatchWindowPlacement]::SetWindowLong($title.Handle,-20,(($style -bor 0x40000) -band (-bnot 0x80)))
if (![WatchWindowPlacement]::SetWindowPos($title.Handle,[IntPtr](-1),$x,$y,$width,$height,0x0070)) { throw 'Windows did not place the Darner watch window.' }
Start-Sleep -Milliseconds 250
$after = [WatchWindowPlacement]::GetForegroundWindow()
$bounds = [WatchWindowPlacement+Rect]::new()
[void][WatchWindowPlacement]::GetWindowRect($title.Handle,[ref]$bounds)
$point = [WatchWindowPlacement+Point]::new()
$point.X = [int](($bounds.Left+$bounds.Right)/2)
$point.Y = [int](($bounds.Top+$bounds.Bottom)/2)
$top = [WatchWindowPlacement]::GetAncestor([WatchWindowPlacement]::WindowFromPoint($point),2)
$topPid = 0u
[void][WatchWindowPlacement]::GetWindowThreadProcessId($top,[ref]$topPid)
$clip = [WatchWindowPlacement+Rect]::new()
$clipKnown = [WatchWindowPlacement]::GetClipCursor([ref]$clip)
$screenLeft = [WatchWindowPlacement]::GetSystemMetrics(76)
$screenTop = [WatchWindowPlacement]::GetSystemMetrics(77)
[pscustomobject]@{
    pid = $GamePid
    title = $title.Title
    class = $title.Class
    window = '0x{0:X}' -f $title.Handle.ToInt64()
    bounds = @($bounds.Left,$bounds.Top,$bounds.Right,$bounds.Bottom)
    monitorWorkArea = @($work.Work.Left,$work.Work.Top,$work.Work.Right,$work.Work.Bottom)
    center = @($point.X,$point.Y)
    gameAtCenter = $topPid -eq $GamePid
    foregroundUnchanged = $before -eq $after
    cursorUnconfined = $clipKnown -and $clip.Left -eq $screenLeft -and $clip.Top -eq $screenTop -and
        $clip.Right -eq ($screenLeft + [WatchWindowPlacement]::GetSystemMetrics(78)) -and
        $clip.Bottom -eq ($screenTop + [WatchWindowPlacement]::GetSystemMetrics(79))
    session = $session
}

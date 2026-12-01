# Native process creation for benchmark.ps1; no input-desktop switch.
Add-Type -TypeDefinition @'
using System;
using System.ComponentModel;
using System.Diagnostics;
using System.Runtime.InteropServices;
using System.Collections.Generic;
using System.IO;
using System.Text;
using System.Threading;

// Create the process on an inactive desktop from its first instruction, so
// every GUI thread inherits it. Never switch the user's input desktop.
public static class BenchmarkDesktop
{
    [StructLayout(LayoutKind.Sequential)]
    struct MemoryStatus {
        public uint length, load;
        public ulong totalPhysical, availablePhysical, totalPage, availablePage, totalVirtual, availableVirtual, availableExtended;
    }
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool GlobalMemoryStatusEx(ref MemoryStatus status);
    public static ulong AvailableCommitMiB() {
        MemoryStatus status = new MemoryStatus { length = (uint)Marshal.SizeOf(typeof(MemoryStatus)) };
        if (!GlobalMemoryStatusEx(ref status)) throw new Win32Exception();
        return status.availablePage >> 20;
    }
    public static ulong CommitLimitMiB() {
        MemoryStatus status = new MemoryStatus { length = (uint)Marshal.SizeOf(typeof(MemoryStatus)) };
        if (!GlobalMemoryStatusEx(ref status)) throw new Win32Exception();
        return status.totalPage >> 20;
    }
    public static ulong AvailablePhysicalMiB() {
        MemoryStatus status = new MemoryStatus { length = (uint)Marshal.SizeOf(typeof(MemoryStatus)) };
        if (!GlobalMemoryStatusEx(ref status)) throw new Win32Exception();
        return status.availablePhysical >> 20;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct JobLimits {
        public long processTime, jobTime;
        public uint flags;
        public UIntPtr minimumWorkingSet, maximumWorkingSet;
        public uint activeProcesses;
        public UIntPtr affinity;
        public uint priority, scheduling;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct JobExtendedLimits {
        public JobLimits basic;
        public ulong readOps, writeOps, otherOps, readBytes, writeBytes, otherBytes;
        public UIntPtr processMemory, jobMemory, peakProcessMemory, peakJobMemory;
    }
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr CreateJobObjectW(IntPtr attributes, string name);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool SetInformationJobObject(IntPtr job, int kind, ref JobExtendedLimits limits, uint length);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool AssignProcessToJobObject(IntPtr job, IntPtr process);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern bool TerminateJobObject(IntPtr job, uint code);
    static readonly Dictionary<int, IntPtr> Jobs = new Dictionary<int, IntPtr>();

    static IntPtr NewOwnedJob() {
        IntPtr job = CreateJobObjectW(IntPtr.Zero, null);
        if (job == IntPtr.Zero) throw new Win32Exception();
        var limits = new JobExtendedLimits();
        limits.basic.flags = 0x2000; // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE.
        if (!SetInformationJobObject(job, 9, ref limits, (uint)Marshal.SizeOf(typeof(JobExtendedLimits)))) {
            int error = Marshal.GetLastWin32Error(); CloseHandle(job); throw new Win32Exception(error);
        }
        return job;
    }
    public static void AttachOwnedProcess(int owner, Process child) {
        lock (Jobs) {
            IntPtr job;
            if (!Jobs.TryGetValue(owner, out job)) throw new InvalidOperationException("No owned benchmark job");
            if (!AssignProcessToJobObject(job, child.Handle)) throw new Win32Exception();
        }
    }
    public static void StopOwned(int owner) {
        lock (Jobs) {
            IntPtr job;
            if (Jobs.TryGetValue(owner, out job) && !TerminateJobObject(job, 1)) throw new Win32Exception();
        }
    }
    public static void CloseOwned(int owner) {
        lock (Jobs) {
            IntPtr job;
            if (Jobs.TryGetValue(owner, out job)) { Jobs.Remove(owner); CloseHandle(job); }
        }
    }
    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    struct Startup {
        public uint cb; public string reserved, desktop, title;
        public uint x, y, width, height, xChars, yChars, fill, flags;
        public ushort show, reservedBytes; public IntPtr reservedPointer, input, output, error;
    }
    [StructLayout(LayoutKind.Sequential)]
    struct ProcessInfo { public IntPtr process, thread; public uint id, threadId; }
    [StructLayout(LayoutKind.Sequential)]
    struct Security { public uint length; public IntPtr descriptor; public int inherit; }
    [DllImport("user32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr CreateDesktopW(string name, IntPtr device, IntPtr mode, uint flags, uint access, IntPtr attributes);
    [DllImport("user32.dll", SetLastError = true)]
    public static extern bool CloseDesktop(IntPtr desktop);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern bool CreateProcessW(string app, System.Text.StringBuilder command, IntPtr pa, IntPtr ta, bool inherit, uint flags, IntPtr environment, string directory, ref Startup startup, out ProcessInfo process);
    [DllImport("kernel32.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern IntPtr CreateFileW(string path, uint access, uint share, ref Security security, uint creation, uint flags, IntPtr template);
    [DllImport("kernel32.dll")] static extern bool CloseHandle(IntPtr handle);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool GetProcessAffinityMask(IntPtr process, out UIntPtr current, out UIntPtr system);
    [DllImport("kernel32.dll", SetLastError = true)] static extern bool SetProcessAffinityMask(IntPtr process, UIntPtr mask);
    [DllImport("kernel32.dll", SetLastError = true)] static extern uint ResumeThread(IntPtr thread);
    [DllImport("kernel32.dll")] static extern bool TerminateProcess(IntPtr process, uint code);
    public static IntPtr Desktop;

    public static Process Start(string exe, string arguments, string directory, string logDirectory, string affinity)
    {
        return Start(exe, arguments, directory, logDirectory, affinity, true);
    }

    public static Process Start(string exe, string arguments, string directory, string logDirectory, string affinity, bool isolated)
    {
        string name = isolated ? "Darner-bench-" + Guid.NewGuid().ToString("N") : null;
        // GENERIC_ALL on a private, process-lifetime desktop.
        if (isolated) {
            Desktop = CreateDesktopW(name, IntPtr.Zero, IntPtr.Zero, 0, 0x10000000, IntPtr.Zero);
            if (Desktop == IntPtr.Zero) throw new Win32Exception();
        }
        Security security = new Security { length = (uint)Marshal.SizeOf(typeof(Security)), inherit = 1 };
        IntPtr output = CreateFileW(logDirectory + "\\stdout.txt", 0x40000000, 3, ref security, 2, 0x80, IntPtr.Zero);
        IntPtr error = CreateFileW(logDirectory + "\\stderr.txt", 0x40000000, 3, ref security, 2, 0x80, IntPtr.Zero);
        IntPtr input = CreateFileW("NUL", 0x80000000, 3, ref security, 3, 0x80, IntPtr.Zero);
        IntPtr job = IntPtr.Zero;
        try {
            if (output == new IntPtr(-1) || error == new IntPtr(-1) || input == new IntPtr(-1)) throw new Win32Exception();
            if (isolated) job = NewOwnedJob();
            Startup startup = new Startup { cb = (uint)Marshal.SizeOf(typeof(Startup)), desktop = name,
                flags = isolated ? 0x101u : 0x100u, show = 0, output = output, error = error, input = input };
            ProcessInfo info;
            // CREATE_NO_WINDOW; STARTF_USESHOWWINDOW/SW_HIDE also applies to GUI startup.
            if (!CreateProcessW(exe, new System.Text.StringBuilder("\"" + exe + "\" " + arguments), IntPtr.Zero, IntPtr.Zero, true, 0x08000004, IntPtr.Zero, directory, ref startup, out info)) throw new Win32Exception();
            try {
                // Attach while suspended, before the child can initialize a driver.
                if (isolated && !AssignProcessToJobObject(job, info.process)) throw new Win32Exception();
                UIntPtr current, system;
                if (!GetProcessAffinityMask(info.process, out current, out system)) throw new Win32Exception();
                UIntPtr mask = String.IsNullOrEmpty(affinity) ? system : new UIntPtr(Convert.ToUInt64(affinity, 16));
                if (!SetProcessAffinityMask(info.process, mask)) throw new Win32Exception();
                Process child = Process.GetProcessById((int)info.id);
                child.EnableRaisingEvents = true;
                if (ResumeThread(info.thread) == UInt32.MaxValue) throw new Win32Exception();
                if (isolated) { lock (Jobs) { Jobs.Add(child.Id, job); } job = IntPtr.Zero; }
                return child;
            } catch { TerminateProcess(info.process, 1); throw; }
            finally { CloseHandle(info.thread); CloseHandle(info.process); }
        } finally {
            if (job != IntPtr.Zero) CloseHandle(job);
            if (output != new IntPtr(-1)) CloseHandle(output);
            if (error != new IntPtr(-1)) CloseHandle(error);
            if (input != new IntPtr(-1)) CloseHandle(input);
        }
    }
}

// No driver API is called here. The deadline/memory loop remains runnable
// even if the PowerShell controller or a telemetry subprocess stops responding.
public sealed class BenchmarkGuard : IDisposable {
    readonly Process child;
    readonly Stopwatch clock = Stopwatch.StartNew();
    readonly Thread deadline, reader;
    readonly double seconds, grace, stall;
    readonly ulong minCommit, minPhysical;
    readonly string logPath;
    volatile bool disposed;
    volatile string reason;
    int stopping;
    long lastFrame;
    public string Reason { get { return reason; } }

    public BenchmarkGuard(Process child, double seconds, ulong minCommit, ulong minPhysical,
                          string logPath, double grace, double stall) {
        this.child = child; this.seconds = seconds; this.minCommit = minCommit;
        this.minPhysical = minPhysical; this.logPath = logPath; this.grace = grace; this.stall = stall;
        deadline = new Thread(Watch) { IsBackground = true, Name = "benchmark-deadline" };
        reader = new Thread(ReadFrames) { IsBackground = true, Name = "benchmark-progress" };
        deadline.Start(); reader.Start();
    }
    public void Stop(string why) {
        if (Interlocked.CompareExchange(ref stopping, 1, 0) != 0) return;
        reason = why;
        try { BenchmarkDesktop.StopOwned(child.Id); }
        catch (Exception error) { reason += "; termination request failed: " + error.Message; }
    }
    void Watch() {
        try {
            while (!disposed && !child.WaitForExit(250)) {
                if (clock.Elapsed.TotalSeconds >= seconds) { Stop("duration_limit"); return; }
                if (minCommit != 0 && BenchmarkDesktop.AvailableCommitMiB() < minCommit) { Stop("commit_headroom"); return; }
                if (minPhysical != 0 && BenchmarkDesktop.AvailablePhysicalMiB() < minPhysical) { Stop("physical_headroom"); return; }
                if (stall > 0 && clock.Elapsed.TotalSeconds >= grace &&
                    clock.Elapsed.TotalSeconds - (double)Interlocked.Read(ref lastFrame) / Stopwatch.Frequency >= stall) {
                    Stop("render_stalled"); return;
                }
            }
        } catch (Exception error) { if (!disposed) Stop("watchdog_error: " + error.Message); }
    }
    void ReadFrames() {
        // Read only the benchmark's own log. Unrelated heartbeat/noise lines
        // must not keep a stalled renderer alive (observed in the failed run).
        long position = 0;
        string tail = "";
        byte[] bytes = new byte[65536];
        while (!disposed) {
            try {
                using (var file = new FileStream(logPath, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete)) {
                    if (file.Length < position) { position = 0; tail = ""; }
                    file.Position = position;
                    for (int part = 0; part < 16; ++part) {
                        int n = file.Read(bytes, 0, bytes.Length);
                        if (n == 0) break;
                        position += n;
                        string text = tail + Encoding.UTF8.GetString(bytes, 0, n);
                        int from = 0, end;
                        while ((end = text.IndexOf('\n', from)) >= 0) {
                            string line = text.Substring(from, end - from);
                            if (line.Contains("darner_gpu::host: D3D12:") &&
                                System.Text.RegularExpressions.Regex.IsMatch(line, @"\bseverity=(?:0|1)(?:\s|$)")) {
                                Stop("d3d12_validation_error"); return;
                            }
                            if (line.Contains("darner_gpu::host:") && line.Contains(" fps, ") && line.Contains(" ms/frame"))
                                Interlocked.Exchange(ref lastFrame, clock.ElapsedTicks);
                            from = end + 1;
                        }
                        tail = text.Substring(from);
                        if (tail.Length > 65536) tail = tail.Substring(tail.Length - 65536);
                    }
                }
            } catch (IOException) { } catch (UnauthorizedAccessException) { }
            Thread.Sleep(200);
        }
    }
    public void Dispose() { disposed = true; deadline.Join(1000); reader.Join(1000); }
}

// Optional telemetry is a disposable subprocess with bounded output and time.
// Poll never waits for driver output; a timeout ends the benchmark, not its timer.
public sealed class BenchmarkProbe : IDisposable {
    readonly Process process;
    readonly Stopwatch clock = Stopwatch.StartNew();
    readonly StringBuilder output = new StringBuilder(), error = new StringBuilder();
    volatile bool outDone, errDone;
    public int Id { get { return process.Id; } }
    static void Append(StringBuilder into, string line) {
        lock (into) { if (into.Length < 16384) into.AppendLine(line.Substring(0, Math.Min(line.Length, 16384 - into.Length))); }
    }
    public BenchmarkProbe(string executable, string arguments, int owner) {
        process = new Process();
        process.StartInfo = new ProcessStartInfo(executable, arguments) {
            UseShellExecute = false, CreateNoWindow = true, WindowStyle = ProcessWindowStyle.Hidden,
            RedirectStandardOutput = true, RedirectStandardError = true
        };
        process.OutputDataReceived += (sender, e) => { if (e.Data == null) outDone = true; else Append(output, e.Data); };
        process.ErrorDataReceived += (sender, e) => { if (e.Data == null) errDone = true; else Append(error, e.Data); };
        process.Start(); process.EnableRaisingEvents = true;
        try { BenchmarkDesktop.AttachOwnedProcess(owner, process); }
        catch { try { process.Kill(); } catch { } process.Dispose(); throw; }
        process.BeginOutputReadLine(); process.BeginErrorReadLine();
    }
    public string Poll(int timeoutMs) {
        if (process.HasExited && outDone && errDone) return process.ExitCode == 0 ? "ok" : "error";
        if (clock.ElapsedMilliseconds >= timeoutMs) { try { if (!process.HasExited) process.Kill(); } catch { } return "timeout"; }
        return "running";
    }
    public string Output { get { lock (output) return output.ToString(); } }
    public string Error { get { lock (error) return error.ToString(); } }
    public void Dispose() { try { if (!process.HasExited) process.Kill(); } catch { } process.Dispose(); }
}

'@

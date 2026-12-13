<#
.SYNOPSIS
  Helpers shared by measure-ram.ps1 and measure-perf.ps1 (dot-sourced): temporary
  LOREM_HOME folders, starting / stopping Lorem silently, memory and window queries.

  Every run is silent and offline: LOREM_NULL_OUTPUT=1 (no audio device is opened),
  a temporary LOREM_HOME whose config.toml turns off update checks, LRCLIB and online
  album art. Nothing outside %TEMP% is written.

  Memory: the private working set is README section 19's `\Process(lorem)\Working Set -
  Private` counter (Task Manager's "Memory" column). Counter paths are localized
  (a Turkish Windows has no "\Process(...)\Working Set - Private"), so it is read
  through WMI's Win32_PerfFormattedData_PerfProc_Process.WorkingSetPrivate (the same
  counter, locale-independent names, selected by process id). WMI takes ~0.3 s per
  query, so peaks (T3) are sampled every 100 ms with GetProcessMemoryInfo's
  PROCESS_MEMORY_COUNTERS_EX2.PrivateWorkingSetSize (the same number, Windows 10
  21H2+). PrivateMemorySize64 is the private commit ("Private Bytes").
  "MB" in the tables is 2^20 bytes, as in Task Manager.
#>

$ErrorActionPreference = "Stop"
# Tables with decimal points whatever the system locale (a Turkish Windows writes 52,4).
[System.Threading.Thread]::CurrentThread.CurrentCulture = [System.Globalization.CultureInfo]::InvariantCulture

if (-not ("LoremMeasure" -as [type])) {
    Add-Type @"
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text;
using System.Threading;

public static class LoremMeasure {
    [StructLayout(LayoutKind.Sequential)]
    struct MemInfo {
        public IntPtr BaseAddress;
        public IntPtr AllocationBase;
        public uint AllocationProtect;
        public ushort PartitionId;
        public UIntPtr RegionSize;
        public uint State;
        public uint Protect;
        public uint Type;
    }

    [StructLayout(LayoutKind.Sequential)]
    struct WsEx {
        public IntPtr VirtualAddress;
        public UIntPtr Attributes;
    }

    [DllImport("kernel32.dll", SetLastError = true)]
    static extern UIntPtr VirtualQueryEx(IntPtr process, IntPtr address, out MemInfo info, UIntPtr size);
    [DllImport("psapi.dll", SetLastError = true)]
    static extern bool QueryWorkingSetEx(IntPtr process, [In, Out] WsEx[] pages, uint cb);
    [DllImport("psapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
    static extern uint GetMappedFileName(IntPtr process, IntPtr address, StringBuilder name, uint size);

    /// Where the private working set of `pid` is: resident pages that are not
    /// shareable (QueryWorkingSetEx), by region kind, by module (image pages written
    /// to: .data, relocations) and the largest private allocations (heaps, driver
    /// buffers). `top` lines per list.
    public static string PrivateBreakdown(int pid, int top) {
        IntPtr h = OpenProcess(0x0400 | 0x0010, false, pid); // QUERY_INFORMATION | VM_READ
        if (h == IntPtr.Zero) return "breakdown: cannot open the process";
        try {
            var regions = new List<MemInfo>();
            long addr = 0;
            MemInfo mbi;
            var mbiSize = (UIntPtr)Marshal.SizeOf(typeof(MemInfo));
            while (VirtualQueryEx(h, new IntPtr(addr), out mbi, mbiSize) != UIntPtr.Zero) {
                if (mbi.State == 0x1000) regions.Add(mbi); // MEM_COMMIT
                long next = mbi.BaseAddress.ToInt64() + (long)mbi.RegionSize.ToUInt64();
                if (next <= addr) break;
                addr = next;
            }
            var kinds = new Dictionary<string, long>();
            var modules = new Dictionary<string, long>();
            var allocs = new Dictionary<long, long>();
            var names = new Dictionary<long, string>();
            // Shareable pages of mapped sections that only this process maps (share
            // count 1): not private working set, but memory the process alone uses
            // (e.g. GDI DIB sections of window render targets).
            var sole = new Dictionary<long, long>();
            int entry = Marshal.SizeOf(typeof(WsEx));
            const int Batch = 8192;
            var buf = new WsEx[Batch];
            foreach (var r in regions) {
                long start = r.BaseAddress.ToInt64();
                long pages = (long)(r.RegionSize.ToUInt64() / 4096);
                long priv = 0, alone = 0;
                for (long done = 0; done < pages; done += Batch) {
                    int n = (int)Math.Min(Batch, pages - done);
                    for (int i = 0; i < n; i++) {
                        buf[i].VirtualAddress = new IntPtr(start + (done + i) * 4096);
                        buf[i].Attributes = UIntPtr.Zero;
                    }
                    if (!QueryWorkingSetEx(h, buf, (uint)(n * entry))) continue;
                    for (int i = 0; i < n; i++) {
                        ulong a = buf[i].Attributes.ToUInt64();
                        if ((a & 1UL) == 0) continue;
                        if ((a & (1UL << 15)) == 0) priv += 4096;
                        else if (((a >> 1) & 7UL) == 1) alone += 4096; // ShareCount (bits 1-3)
                    }
                }
                if (alone > 0 && r.Type == 0x40000) {
                    long sv;
                    sole.TryGetValue(r.AllocationBase.ToInt64(), out sv);
                    sole[r.AllocationBase.ToInt64()] = sv + alone;
                }
                if (priv == 0) continue;
                string kind = r.Type == 0x1000000 ? "image" : r.Type == 0x40000 ? "mapped" : "private";
                long v;
                kinds.TryGetValue(kind, out v);
                kinds[kind] = v + priv;
                long baseAddr = r.AllocationBase.ToInt64();
                if (kind == "image") {
                    string name;
                    if (!names.TryGetValue(baseAddr, out name)) {
                        var sb = new StringBuilder(520);
                        name = GetMappedFileName(h, r.AllocationBase, sb, 520) > 0
                            ? System.IO.Path.GetFileName(sb.ToString()) : "?";
                        names[baseAddr] = name;
                    }
                    modules.TryGetValue(name, out v);
                    modules[name] = v + priv;
                } else if (kind == "private") {
                    allocs.TryGetValue(baseAddr, out v);
                    allocs[baseAddr] = v + priv;
                }
            }
            Func<long, string> mb = b => (b / 1048576.0).ToString("0.00", System.Globalization.CultureInfo.InvariantCulture);
            var o = new StringBuilder();
            o.Append("private working set by kind: ");
            o.Append(string.Join(", ", kinds.OrderByDescending(k => k.Value).Select(k => k.Key + " " + mb(k.Value) + " MB")));
            o.Append(" (total " + mb(kinds.Values.Sum()) + " MB)\n");
            o.Append("  modules: ");
            o.Append(string.Join(", ", modules.OrderByDescending(k => k.Value).Take(top).Select(k => k.Key + " " + mb(k.Value))));
            o.Append("\n  private allocations: " + allocs.Count + ", largest: ");
            o.Append(string.Join(", ", allocs.OrderByDescending(k => k.Value).Take(top).Select(k => "0x" + k.Key.ToString("x") + " " + mb(k.Value))));
            o.Append("\n  mapped pages only this process uses (not private WS): " + mb(sole.Values.Sum()) + " MB, largest: ");
            o.Append(string.Join(", ", sole.OrderByDescending(k => k.Value).Take(top).Select(k => "0x" + k.Key.ToString("x") + " " + mb(k.Value))));
            return o.ToString();
        } finally {
            CloseHandle(h);
        }
    }

    [StructLayout(LayoutKind.Sequential)]
    struct Counters {
        public uint cb;
        public uint PageFaultCount;
        public UIntPtr PeakWorkingSetSize;
        public UIntPtr WorkingSetSize;
        public UIntPtr QuotaPeakPagedPoolUsage;
        public UIntPtr QuotaPagedPoolUsage;
        public UIntPtr QuotaPeakNonPagedPoolUsage;
        public UIntPtr QuotaNonPagedPoolUsage;
        public UIntPtr PagefileUsage;
        public UIntPtr PeakPagefileUsage;
        public UIntPtr PrivateUsage;
        public UIntPtr PrivateWorkingSetSize;
        public ulong SharedCommitUsage;
    }

    [DllImport("psapi.dll", SetLastError = true)]
    static extern bool GetProcessMemoryInfo(IntPtr process, out Counters counters, uint cb);
    [DllImport("kernel32.dll", SetLastError = true)]
    static extern IntPtr OpenProcess(uint access, bool inherit, int pid);
    [DllImport("kernel32.dll")]
    static extern bool CloseHandle(IntPtr handle);

    public delegate bool EnumProc(IntPtr hwnd, IntPtr lp);
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc cb, IntPtr lp);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)]
    static extern int GetClassName(IntPtr hwnd, StringBuilder sb, int n);
    [DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr hwnd, int cmd);
    [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr wp, IntPtr lp);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr hwnd);
    [StructLayout(LayoutKind.Sequential)] struct Rect { public int L, T, R, B; }
    [DllImport("user32.dll")] static extern bool GetClientRect(IntPtr hwnd, out Rect r);
    [DllImport("user32.dll")] static extern uint GetDpiForWindow(IntPtr hwnd);
    [DllImport("user32.dll")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);

    /// The window's client area in physical pixels and its DPI: the render target
    /// buffers grow with it ("2240x1346 px, 168 dpi").
    public static string ClientSize(IntPtr hwnd) {
        IntPtr old = SetThreadDpiAwarenessContext(new IntPtr(-4)); // per-monitor v2
        try {
            Rect r;
            if (!GetClientRect(hwnd, out r)) return "?";
            return (r.R - r.L) + "x" + (r.B - r.T) + " px, " + GetDpiForWindow(hwnd) + " dpi";
        } finally {
            SetThreadDpiAwarenessContext(old);
        }
    }

    static bool Query(int pid, out Counters c) {
        c = new Counters();
        IntPtr h = OpenProcess(0x1000, false, pid); // PROCESS_QUERY_LIMITED_INFORMATION
        if (h == IntPtr.Zero) return false;
        try {
            c.cb = (uint)Marshal.SizeOf(typeof(Counters));
            return GetProcessMemoryInfo(h, out c, c.cb);
        } finally {
            CloseHandle(h);
        }
    }

    /// Private working set in bytes (-1 when unavailable).
    public static long PrivateWorkingSet(int pid) {
        Counters c;
        return Query(pid, out c) ? (long)c.PrivateWorkingSetSize.ToUInt64() : -1;
    }

    /// Kernel-tracked peak of the whole working set (shared pages included), bytes.
    public static long PeakWorkingSet(int pid) {
        Counters c;
        return Query(pid, out c) ? (long)c.PeakWorkingSetSize.ToUInt64() : -1;
    }

    /// Kernel-tracked peak of the private commit, bytes.
    public static long PeakPrivateBytes(int pid) {
        Counters c;
        return Query(pid, out c) ? (long)c.PeakPagefileUsage.ToUInt64() : -1;
    }

    /// Lorem's main window ("LoremMainWindow") of process `pid`, if any.
    public static IntPtr MainWindow(int pid, bool visibleOnly) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => {
            uint p;
            GetWindowThreadProcessId(h, out p);
            if (p != (uint)pid) return true;
            if (visibleOnly && !IsWindowVisible(h)) return true;
            var sb = new StringBuilder(64);
            GetClassName(h, sb, 64);
            if (sb.ToString() == "LoremMainWindow") { found = h; return false; }
            return true;
        }, IntPtr.Zero);
        return found;
    }

    /// Starts Lorem silently with `home` as LOREM_HOME.
    public static Process Launch(string exe, string args, string home) {
        var psi = new ProcessStartInfo(exe, args);
        psi.UseShellExecute = false;
        psi.EnvironmentVariables["LOREM_NULL_OUTPUT"] = "1";
        psi.EnvironmentVariables["LOREM_HOME"] = home;
        return Process.Start(psi);
    }

    /// Starts Lorem and returns the milliseconds until its main window is visible
    /// (polled continuously), or -1 after `timeoutMs`.
    public static double LaunchUntilVisible(string exe, string args, string home, int timeoutMs, out Process process) {
        var psi = new ProcessStartInfo(exe, args);
        psi.UseShellExecute = false;
        psi.EnvironmentVariables["LOREM_NULL_OUTPUT"] = "1";
        psi.EnvironmentVariables["LOREM_HOME"] = home;
        var sw = Stopwatch.StartNew();
        process = Process.Start(psi);
        int pid = process.Id;
        while (sw.ElapsedMilliseconds < timeoutMs) {
            if (MainWindow(pid, true) != IntPtr.Zero) return sw.Elapsed.TotalMilliseconds;
            if (process.HasExited) return -1;
            Thread.Yield();
        }
        return -1;
    }
}
"@
}

$script:LoremRepo = Split-Path -Parent $PSScriptRoot

function Get-LoremRepo { $script:LoremRepo }

# Base config.toml of every measurement home (offline).
$script:LoremBaseConfig = "[general]`ncheck_updates = false`n`n[lyrics]`nlrclib = false`n`n[art]`nonline = false`n"

<#
  A fresh LOREM_HOME under $Root with config.toml = the base config plus $Toml lines
  merged into its sections ($Toml is a hashtable section -> array of "key = value").
#>
function New-LoremHome {
    param(
        [Parameter(Mandatory)] [string]$Root,
        [Parameter(Mandatory)] [string]$Name,
        [hashtable]$Toml = @{}
    )
    $dir = Join-Path $Root ("home-{0}-{1}" -f $Name, [Guid]::NewGuid().ToString("N").Substring(0, 8))
    New-Item -ItemType Directory -Force $dir | Out-Null
    $sections = [ordered]@{
        "general" = @("check_updates = false")
        "lyrics"  = @("lrclib = false")
        "art"     = @("online = false")
    }
    foreach ($k in $Toml.Keys) {
        if ($sections.Contains($k)) { $sections[$k] += $Toml[$k] } else { $sections[$k] = @($Toml[$k]) }
    }
    $text = ""
    foreach ($k in $sections.Keys) {
        $text += "[$k]`n" + (($sections[$k]) -join "`n") + "`n`n"
    }
    [IO.File]::WriteAllText((Join-Path $dir "config.toml"), $text, (New-Object Text.UTF8Encoding $false))
    $dir
}

function Start-Lorem {
    param(
        [Parameter(Mandatory)] [string]$Exe,
        [Parameter(Mandatory)] [string]$LoremHome,
        [string]$AppArgs = ""
    )
    [LoremMeasure]::Launch($Exe, $AppArgs, $LoremHome)
}

function Wait-LoremWindow {
    param([Parameter(Mandatory)] $Process, [int]$TimeoutMs = 20000)
    $deadline = [DateTime]::UtcNow.AddMilliseconds($TimeoutMs)
    while ([DateTime]::UtcNow -lt $deadline) {
        $h = [LoremMeasure]::MainWindow($Process.Id, $true)
        if ($h -ne [IntPtr]::Zero) { return $h }
        if ($Process.HasExited) { throw "Lorem exited early (code $($Process.ExitCode))" }
        Start-Sleep -Milliseconds 20
    }
    throw "Lorem's window did not appear within $TimeoutMs ms"
}

# Closes Lorem with WM_CLOSE (it saves and exits); kills it after $TimeoutMs.
function Stop-Lorem {
    param([Parameter(Mandatory)] $Process, [int]$TimeoutMs = 15000)
    if ($Process.HasExited) { return }
    $h = [LoremMeasure]::MainWindow($Process.Id, $false)
    if ($h -ne [IntPtr]::Zero) {
        [void][LoremMeasure]::PostMessage($h, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero)
        if ($Process.WaitForExit($TimeoutMs)) { return }
    }
    if (-not $Process.HasExited) {
        Stop-Process -Id $Process.Id -Force
        [void]$Process.WaitForExit(5000)
    }
}

# README section 19's counter through WMI (bytes); -1 when the process is gone.
function Get-PrivateWorkingSet {
    param([Parameter(Mandatory)] [int]$ProcessId)
    $c = Get-CimInstance Win32_PerfFormattedData_PerfProc_Process -Filter "IDProcess=$ProcessId" -ErrorAction SilentlyContinue
    if ($null -eq $c) { return -1 }
    [int64]($c | Select-Object -First 1).WorkingSetPrivate
}

function ConvertTo-MB([double]$Bytes) { [math]::Round($Bytes / 1MB, 1) }

<#
  README section 19 sampling: $Samples samples $IntervalMs apart (the caller waits the 10 s
  first). Returns the averages in bytes: WsPrivate (WMI counter), WsPrivateApi
  (PROCESS_MEMORY_COUNTERS_EX2, cross-check), PrivateBytes, WorkingSet.
#>
function Measure-LoremMemory {
    param([Parameter(Mandatory)] $Process, [int]$Samples = 3, [int]$IntervalMs = 1000)
    $ws = @(); $api = @(); $priv = @(); $total = @()
    for ($i = 0; $i -lt $Samples; $i++) {
        if ($i -gt 0) { Start-Sleep -Milliseconds $IntervalMs }
        if ($Process.HasExited) { throw "Lorem exited during the measurement" }
        $ws += Get-PrivateWorkingSet -ProcessId $Process.Id
        $api += [LoremMeasure]::PrivateWorkingSet($Process.Id)
        $Process.Refresh()
        $priv += $Process.PrivateMemorySize64
        $total += $Process.WorkingSet64
    }
    [pscustomobject]@{
        WsPrivate    = ($ws | Measure-Object -Average).Average
        WsPrivateApi = ($api | Measure-Object -Average).Average
        PrivateBytes = ($priv | Measure-Object -Average).Average
        WorkingSet   = ($total | Measure-Object -Average).Average
    }
}

# Waits until a line matching $Pattern appears in the home's log; returns the line.
function Wait-LoremLog {
    param(
        [Parameter(Mandatory)] [string]$LoremHome,
        [Parameter(Mandatory)] [string]$Pattern,
        [int]$TimeoutMs = 60000
    )
    $log = Join-Path $LoremHome "logs\lorem.log"
    $deadline = [DateTime]::UtcNow.AddMilliseconds($TimeoutMs)
    while ([DateTime]::UtcNow -lt $deadline) {
        if (Test-Path $log) {
            $line = Get-Content -LiteralPath $log -Encoding UTF8 -ErrorAction SilentlyContinue |
                Where-Object { $_ -match $Pattern } | Select-Object -Last 1
            if ($line) { return $line }
        }
        Start-Sleep -Milliseconds 100
    }
    $null
}

# Runs `cargo <args>` in the repository; throws on failure. The output goes to the
# console, not into the caller's result.
function Invoke-Cargo {
    param([Parameter(Mandatory)] [string[]]$CargoArgs)
    Push-Location (Get-LoremRepo)
    try {
        & cargo @CargoArgs | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "cargo $($CargoArgs -join ' ') failed ($LASTEXITCODE)" }
    }
    finally { Pop-Location }
}

# Runs an xtask command (release by default: bench-library times need it).
function Invoke-Xtask {
    param([Parameter(Mandatory)] [string[]]$XtaskArgs, [switch]$DebugBuild)
    $prof = if ($DebugBuild) { @() } else { @("--release") }
    Invoke-Cargo -CargoArgs (@("run", "-q") + $prof + @("-p", "xtask", "--") + $XtaskArgs)
}

function Get-DefaultExe([switch]$DebugBuild) {
    if ($DebugBuild) { Join-Path (Get-LoremRepo) "target\debug\lorem.exe" }
    else { Join-Path (Get-LoremRepo) "target\x86_64-pc-windows-msvc\release\lorem.exe" }
}

# -- Generated data, cached in a data folder ------------------------------------------

# The 46 FLAC files of `xtask gen-fixtures --flac-album`, in playlist order.
function Get-LoremFlac46 {
    param([Parameter(Mandatory)] [string]$DataDir)
    $dir = Join-Path $DataDir "flac46"
    $list = Join-Path $dir "playlist.m3u8"
    if (-not (Test-Path $list)) {
        Write-Host "generating the 46 FLAC files (gen-fixtures --flac-album) ..."
        Invoke-Xtask -XtaskArgs @("gen-fixtures", "--flac-album", "--out", $dir)
    }
    @(Get-Content -LiteralPath $list -Encoding UTF8 | Where-Object { $_ -and -not $_.StartsWith("#") })
}

# A folder of $Count small tagged WAV files (`xtask gen-fixtures --many`).
function Get-LoremMany {
    param([Parameter(Mandatory)] [string]$DataDir, [Parameter(Mandatory)] [int]$Count)
    $dir = Join-Path $DataDir "many$Count"
    $done = Join-Path $DataDir "many$Count.complete"
    if (-not (Test-Path $done)) {
        if (Test-Path $dir) { Remove-Item -Recurse -Force $dir }
        Write-Host "generating $Count tagged files (gen-fixtures --many $Count) ..."
        Invoke-Xtask -XtaskArgs @("gen-fixtures", "--many", "$Count", "--out", $dir)
        New-Item -ItemType File $done | Out-Null
    }
    $dir
}

# A synthetic library database (`xtask bench-library N --db FILE --no-bench`).
function Get-LoremLibrary {
    param(
        [Parameter(Mandatory)] [string]$DataDir,
        [Parameter(Mandatory)] [string]$Name,
        [int]$Tracks = 150000,
        [string[]]$Extra = @()
    )
    $db = Join-Path $DataDir "$Name.db"
    if (-not (Test-Path $db)) {
        Write-Host "writing the $Tracks-track library $Name (bench-library --no-bench) ..."
        Invoke-Xtask -XtaskArgs (@("bench-library", "$Tracks", "--db", $db, "--no-bench") + $Extra)
        foreach ($s in @("-wal", "-shm")) { Remove-Item -Force -ErrorAction SilentlyContinue "$db$s" }
    }
    $db
}

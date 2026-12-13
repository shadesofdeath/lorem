<#
.SYNOPSIS
  Starts Lorem, drives its main window with posted mouse / keyboard messages
  (the real cursor and keyboard are not touched) and captures the window together
  with its open popup menus via PrintWindow. Used for the manual interaction check
  of phase 3. No audio: LOREM_NULL_OUTPUT=1, settings go to a temp LOREM_HOME.

.PARAMETER Steps
  Actions, run in order. Coordinates are 96-DPI client units (scaled by the
  window's DPI):
    move:X,Y  click:X,Y  dblclick:X,Y  rclick:X,Y  down:X,Y  up:X,Y
    key:VK (hex or decimal)  syskey:VK  char:C  syschar:C  wait:MS  shot:FILE
    target:TITLE   send the following steps to the process's top-level window
                   with this title (a dialog); target:main goes back
    type:TEXT      characters to the focused control (e.g. a dialog's EDIT)
    fkey:VK        a key to the focused control
    frclick        right click in the middle of the focused control (its own
                   context menu path, e.g. a subclassed EDIT)
    post:MSG,W,L   post a raw message (hex or decimal) to the target window,
                   e.g. post:0x112,0xF020,0 (WM_SYSCOMMAND SC_MINIMIZE)
    run:ARGS       start a second Lorem with these arguments (same LOREM_HOME;
                   run: alone has none) and wait for it to exit (phase 13:
                   single instance forwarding)
    state          print whether the main window is visible and minimized
    close          WM_CLOSE to the main window, then wait for the process to exit

.EXAMPLE
  scripts\drive-window.ps1 -Exe target\debug\lorem.exe -Steps "click:18,10","wait:300","shot:scratch\file.png"
#>
param(
    [string]$Exe = "target\release\lorem.exe",
    [string]$AppArgs = "--fixture demo",
    [string[]]$Steps = @(),
    [int]$StartWaitMs = 1500,
    [string]$HomeName = "lorem-drive"
)

$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
public static class LoremDrive {
    public delegate bool EnumProc(IntPtr hwnd, IntPtr lp);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hwnd, IntPtr hdc, uint flags);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd, out RECT rect);
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr hwnd, out RECT rect);
    [DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr hwnd, ref POINT p);
    [DllImport("user32.dll")] public static extern IntPtr FindWindow(string cls, string title);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern bool PostMessage(IntPtr hwnd, uint msg, IntPtr wp, IntPtr lp);
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr value);
    [DllImport("user32.dll")] public static extern uint GetDpiForWindow(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc cb, IntPtr lp);
    [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern bool IsIconic(IntPtr hwnd);
    [DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint pid);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetClassName(IntPtr hwnd, StringBuilder sb, int n);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern int GetWindowText(IntPtr hwnd, StringBuilder sb, int n);
    [DllImport("user32.dll")] public static extern bool GetGUIThreadInfo(uint tid, ref GUITHREADINFO info);
    [StructLayout(LayoutKind.Sequential)] public struct GUITHREADINFO {
        public int cbSize; public int flags; public IntPtr hwndActive; public IntPtr hwndFocus;
        public IntPtr hwndCapture; public IntPtr hwndMenuOwner; public IntPtr hwndMoveSize;
        public IntPtr hwndCaret; public RECT rcCaret;
    }
    public static IntPtr Focused(IntPtr anyWindowOfThread) {
        uint pid; uint tid = GetWindowThreadProcessId(anyWindowOfThread, out pid);
        var gi = new GUITHREADINFO(); gi.cbSize = Marshal.SizeOf(typeof(GUITHREADINFO));
        if (!GetGUIThreadInfo(tid, ref gi)) return IntPtr.Zero;
        return gi.hwndFocus;
    }
    public static IntPtr ByTitle(uint pid, string title) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            if (p == pid && IsWindowVisible(h)) {
                var sb = new StringBuilder(256); GetWindowText(h, sb, 256);
                if (sb.ToString() == title) { found = h; return false; }
            }
            return true;
        }, IntPtr.Zero);
        return found;
    }
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
    public static IntPtr MainOf(uint pid) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            if (p == pid) {
                var sb = new StringBuilder(64); GetClassName(h, sb, 64);
                if (sb.ToString() == "LoremMainWindow") { found = h; return false; }
            }
            return true;
        }, IntPtr.Zero);
        return found;
    }
    public static List<IntPtr> Popups(uint pid) {
        var list = new List<IntPtr>();
        EnumWindows((h, l) => {
            uint p; GetWindowThreadProcessId(h, out p);
            if (p == pid && IsWindowVisible(h)) {
                var sb = new StringBuilder(64); GetClassName(h, sb, 64);
                if (sb.ToString() == "LoremPopup") list.Add(h);
            }
            return true;
        }, IntPtr.Zero);
        list.Reverse(); // bottom-most first so deeper menus paint on top
        return list;
    }
}
"@

[void][LoremDrive]::SetProcessDpiAwarenessContext([IntPtr]-4)

function Get-WinRect([IntPtr]$h) {
    $r = New-Object LoremDrive+RECT
    [void][LoremDrive]::GetWindowRect($h, [ref]$r)
    return $r
}

function Save-Shot([IntPtr]$main, [uint32]$procId, [string]$file, [bool]$withPopups = $true) {
    $wins = @($main)
    if ($withPopups) { $wins += @([LoremDrive]::Popups($procId)) }
    $rects = $wins | ForEach-Object { Get-WinRect $_ }
    $left = ($rects | Measure-Object -Property Left -Minimum).Minimum
    $top = ($rects | Measure-Object -Property Top -Minimum).Minimum
    $right = ($rects | Measure-Object -Property Right -Maximum).Maximum
    $bottom = ($rects | Measure-Object -Property Bottom -Maximum).Maximum
    $bmp = New-Object System.Drawing.Bitmap ([int]($right - $left)), ([int]($bottom - $top))
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $g.Clear([System.Drawing.Color]::Magenta)
    for ($i = 0; $i -lt $wins.Count; $i++) {
        $r = $rects[$i]
        $w = $r.Right - $r.Left; $h = $r.Bottom - $r.Top
        $part = New-Object System.Drawing.Bitmap $w, $h
        $pg = [System.Drawing.Graphics]::FromImage($part)
        $hdc = $pg.GetHdc()
        [void][LoremDrive]::PrintWindow($wins[$i], $hdc, 2)
        $pg.ReleaseHdc($hdc); $pg.Dispose()
        $g.DrawImage($part, [int]($r.Left - $left), [int]($r.Top - $top), $w, $h)
        $part.Dispose()
    }
    $g.Dispose()
    $dir = Split-Path -Parent $file
    if ($dir -and -not (Test-Path $dir)) { New-Item -ItemType Directory -Force $dir | Out-Null }
    $bmp.Save($file, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
    Write-Output ("shot {0} ({1} popups)" -f $file, ($wins.Count - 1))
}

$env:LOREM_NULL_OUTPUT = "1"
$env:LOREM_HOME = Join-Path $env:TEMP $HomeName
New-Item -ItemType Directory -Force $env:LOREM_HOME | Out-Null
if ($AppArgs) {
    $proc = Start-Process -FilePath $Exe -ArgumentList $AppArgs -PassThru
} else {
    $proc = Start-Process -FilePath $Exe -PassThru
}
try {
    $hwnd = [IntPtr]::Zero
    $deadline = (Get-Date).AddSeconds(10)
    while ($hwnd -eq [IntPtr]::Zero -and (Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 100
        $hwnd = [LoremDrive]::MainOf([uint32]$proc.Id)
    }
    if ($hwnd -eq [IntPtr]::Zero) { throw "main window not found" }
    $mainHwnd = $hwnd
    Start-Sleep -Milliseconds $StartWaitMs
    $scale = [LoremDrive]::GetDpiForWindow($hwnd) / 96.0
    function LParam([string]$xy) {
        $p = $xy.Split(',')
        $x = [int][math]::Round([double]$p[0] * $scale)
        $y = [int][math]::Round([double]$p[1] * $scale)
        return [IntPtr](($y -shl 16) -bor ($x -band 0xFFFF))
    }
    foreach ($s in $Steps) {
        $kind, $arg = $s.Split(':', 2)
        switch ($kind) {
            "move" { [void][LoremDrive]::PostMessage($hwnd, 0x200, [IntPtr]0, (LParam $arg)) }
            "down" { [void][LoremDrive]::PostMessage($hwnd, 0x201, [IntPtr]1, (LParam $arg)) }
            "up" { [void][LoremDrive]::PostMessage($hwnd, 0x202, [IntPtr]0, (LParam $arg)) }
            "click" {
                $lp = LParam $arg
                [void][LoremDrive]::PostMessage($hwnd, 0x200, [IntPtr]0, $lp)
                [void][LoremDrive]::PostMessage($hwnd, 0x201, [IntPtr]1, $lp)
                [void][LoremDrive]::PostMessage($hwnd, 0x202, [IntPtr]0, $lp)
            }
            "dblclick" {
                $lp = LParam $arg
                [void][LoremDrive]::PostMessage($hwnd, 0x201, [IntPtr]1, $lp)
                [void][LoremDrive]::PostMessage($hwnd, 0x202, [IntPtr]0, $lp)
                [void][LoremDrive]::PostMessage($hwnd, 0x203, [IntPtr]1, $lp)
                [void][LoremDrive]::PostMessage($hwnd, 0x202, [IntPtr]0, $lp)
            }
            "rclick" {
                $lp = LParam $arg
                [void][LoremDrive]::PostMessage($hwnd, 0x200, [IntPtr]0, $lp)
                [void][LoremDrive]::PostMessage($hwnd, 0x204, [IntPtr]2, $lp)
                [void][LoremDrive]::PostMessage($hwnd, 0x205, [IntPtr]0, $lp)
            }
            "key" {
                $vk = [Convert]::ToInt32($arg, $(if ($arg -like "0x*") { 16 } else { 10 }))
                [void][LoremDrive]::PostMessage($hwnd, 0x100, [IntPtr]$vk, [IntPtr]1)
                [void][LoremDrive]::PostMessage($hwnd, 0x101, [IntPtr]$vk, [IntPtr]0xC0000001)
            }
            "syskey" {
                $vk = [Convert]::ToInt32($arg, $(if ($arg -like "0x*") { 16 } else { 10 }))
                [void][LoremDrive]::PostMessage($hwnd, 0x104, [IntPtr]$vk, [IntPtr]0x20000001)
                [void][LoremDrive]::PostMessage($hwnd, 0x105, [IntPtr]$vk, [IntPtr]0xE0000001)
            }
            "char" { [void][LoremDrive]::PostMessage($hwnd, 0x102, [IntPtr][int][char]$arg, [IntPtr]1) }
            "syschar" { [void][LoremDrive]::PostMessage($hwnd, 0x106, [IntPtr][int][char]$arg, [IntPtr]0x20000001) }
            "wait" { Start-Sleep -Milliseconds ([int]$arg) }
            "shot" { Start-Sleep -Milliseconds 150; Save-Shot $hwnd ([uint32]$proc.Id) $arg $true }
            "target" {
                if ($arg -eq "main") { $hwnd = $mainHwnd } else {
                    $h = [IntPtr]::Zero
                    $deadline = (Get-Date).AddSeconds(5)
                    while ($h -eq [IntPtr]::Zero -and (Get-Date) -lt $deadline) {
                        $h = [LoremDrive]::ByTitle([uint32]$proc.Id, $arg)
                        if ($h -eq [IntPtr]::Zero) { Start-Sleep -Milliseconds 100 }
                    }
                    if ($h -eq [IntPtr]::Zero) { throw "window '$arg' not found" }
                    $hwnd = $h
                }
            }
            "type" {
                foreach ($ch in $arg.ToCharArray()) {
                    $f = [LoremDrive]::Focused($hwnd)
                    if ($f -eq [IntPtr]::Zero) { $f = $hwnd }
                    [void][LoremDrive]::PostMessage($f, 0x102, [IntPtr][int]$ch, [IntPtr]1)
                    Start-Sleep -Milliseconds 15
                }
            }
            "fkey" {
                $vk = [Convert]::ToInt32($arg, $(if ($arg -like "0x*") { 16 } else { 10 }))
                $f = [LoremDrive]::Focused($hwnd)
                if ($f -eq [IntPtr]::Zero) { $f = $hwnd }
                [void][LoremDrive]::PostMessage($f, 0x100, [IntPtr]$vk, [IntPtr]1)
                [void][LoremDrive]::PostMessage($f, 0x101, [IntPtr]$vk, [IntPtr]0xC0000001)
            }
            "frclick" {
                $f = [LoremDrive]::Focused($hwnd)
                if ($f -eq [IntPtr]::Zero) { throw "no focused control" }
                $r = New-Object LoremDrive+RECT
                [void][LoremDrive]::GetClientRect($f, [ref]$r)
                $cx = [int]($r.Right / 2); $cy = [int]($r.Bottom / 2)
                $flp = [IntPtr]((($cy -band 0xFFFF) -shl 16) -bor ($cx -band 0xFFFF))
                [void][LoremDrive]::PostMessage($f, 0x204, [IntPtr]2, $flp)
                [void][LoremDrive]::PostMessage($f, 0x205, [IntPtr]0, $flp)
            }
            "post" {
                $p = $arg.Split(',') | ForEach-Object {
                    [Convert]::ToInt64($_, $(if ($_ -like "0x*") { 16 } else { 10 }))
                }
                [void][LoremDrive]::PostMessage($hwnd, [uint32]$p[0], [IntPtr]$p[1], [IntPtr]$p[2])
            }
            "run" {
                # A second instance: its commands go to the running one.
                if ($arg) {
                    $second = Start-Process -FilePath $Exe -ArgumentList $arg -PassThru
                } else {
                    $second = Start-Process -FilePath $Exe -PassThru
                }
                $null = $second.Handle  # keeps the exit code readable after a fast exit
                if (-not $second.WaitForExit(15000)) {
                    Stop-Process -Id $second.Id -Force
                    throw "the second instance ($arg) did not exit within 15 s"
                }
                "second instance '$arg': exit code $($second.ExitCode)"
            }
            "state" {
                "main window: visible={0} minimized={1}" -f `
                    [LoremDrive]::IsWindowVisible($mainHwnd), [LoremDrive]::IsIconic($mainHwnd)
            }
            "close" {
                # WM_CLOSE to the main window; waits for a clean exit.
                [void][LoremDrive]::PostMessage($mainHwnd, 0x10, [IntPtr]0, [IntPtr]0)
                if (-not $proc.WaitForExit(10000)) { throw "the window did not close within 10 s" }
                "closed, exit code $($proc.ExitCode)"
            }
            default { throw "unknown step $s" }
        }
    }
}
finally {
    if (-not $proc.HasExited) { Stop-Process -Id $proc.Id -Force }
}

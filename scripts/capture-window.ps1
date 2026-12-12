<#
.SYNOPSIS
  Starts Lorem, waits for its main window and captures it (title bar included) with
  PrintWindow(PW_RENDERFULLCONTENT) into a PNG. The app is closed afterwards.

.EXAMPLE
  scripts\capture-window.ps1 -Exe target\release\lorem.exe -Out docs\snapshots\window.png -AppArgs "--fixture demo"
#>
param(
    [string]$Exe = "target\release\lorem.exe",
    [string]$Out = "window.png",
    [string]$AppArgs = "--fixture demo",
    [int]$WaitMs = 1500,
    [switch]$KeepRunning
)

$ErrorActionPreference = "Stop"

Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class LoremCapture {
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hwnd, IntPtr hdc, uint flags);
    [DllImport("user32.dll")] public static extern bool GetWindowRect(IntPtr hwnd, out RECT rect);
    [DllImport("user32.dll")] public static extern IntPtr FindWindow(string cls, string title);
    [DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr value);
    [StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
}
"@

# Per-monitor-v2 so coordinates are physical pixels.
[void][LoremCapture]::SetProcessDpiAwarenessContext([IntPtr]-4)

$env:LOREM_NULL_OUTPUT = "1"
$proc = Start-Process -FilePath $Exe -ArgumentList $AppArgs -PassThru
try {
    $hwnd = [IntPtr]::Zero
    $deadline = (Get-Date).AddSeconds(10)
    while ($hwnd -eq [IntPtr]::Zero -and (Get-Date) -lt $deadline) {
        Start-Sleep -Milliseconds 100
        $hwnd = [LoremCapture]::FindWindow("LoremMainWindow", [NullString]::Value)
    }
    if ($hwnd -eq [IntPtr]::Zero) { throw "main window not found" }
    Start-Sleep -Milliseconds $WaitMs
    $r = New-Object LoremCapture+RECT
    [void][LoremCapture]::GetWindowRect($hwnd, [ref]$r)
    $w = $r.Right - $r.Left; $h = $r.Bottom - $r.Top
    $bmp = New-Object System.Drawing.Bitmap $w, $h
    $g = [System.Drawing.Graphics]::FromImage($bmp)
    $hdc = $g.GetHdc()
    [void][LoremCapture]::PrintWindow($hwnd, $hdc, 2)   # PW_RENDERFULLCONTENT
    $g.ReleaseHdc($hdc)
    $g.Dispose()
    $dir = Split-Path -Parent $Out
    if ($dir -and -not (Test-Path $dir)) { New-Item -ItemType Directory -Force $dir | Out-Null }
    $bmp.Save($Out, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
    Write-Output "captured ${w}x${h} -> $Out"
}
finally {
    if (-not $KeepRunning -and -not $proc.HasExited) {
        Stop-Process -Id $proc.Id -Force
    }
}

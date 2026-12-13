<#
.SYNOPSIS
  README section 19 start-up time and CPU use of the release build.

.DESCRIPTION
  Silent and offline (see measure-common.ps1).

  Startup  milliseconds from CreateProcess until Lorem's main window is visible
           (IsWindowVisible, polled continuously), T0 home (empty playlist, no
           library). The home is prepared by one start first, so that the settings,
           state and log files exist as on a normal start.
           warm: the median of -Runs starts of the same executable (budget 150 ms).
           cold: each start runs a fresh unbuffered copy (xcopy /J) of the executable
           from a new folder, so neither its pages nor a prefetch trace are in memory
           (budget 400 ms). System DLLs (Direct2D, DirectWrite, ...) stay cached: a
           true cold start needs a reboot, so this is the executable's share only.
  Cpu      the 46-track FLAC playlist (`xtask gen-fixtures --flac-album`; the first
           track lasts 300 s) is opened and plays with the null output. After 10 s,
           the process CPU time over -CpuSeconds is divided by the wall time: percent
           of one core, window visible (budget 1 %), then minimised (budget 0.5 %).

.EXAMPLE
  scripts\measure-perf.ps1
  scripts\measure-perf.ps1 -Measure Cpu -Render both -NoBuild
#>
param(
    [ValidateSet("Startup", "Cpu", "All")]
    [string[]]$Measure = @("All"),
    [string]$Exe = "",
    [ValidateSet("hardware", "software", "both")]
    [string]$Render = "hardware",
    [string]$DataDir = (Join-Path $env:TEMP "lorem-measure"),
    [int]$Runs = 7,
    [int]$CpuSeconds = 30,
    [switch]$NoBuild,
    [switch]$Clean
)

. (Join-Path $PSScriptRoot "measure-common.ps1")

if ($Measure -contains "All") { $Measure = @("Startup", "Cpu") }
if (-not $Exe) { $Exe = Get-DefaultExe }
if (-not $NoBuild) { Invoke-Cargo -CargoArgs @("build", "--release", "--target", "x86_64-pc-windows-msvc") }
New-Item -ItemType Directory -Force $DataDir | Out-Null
$DataDir = (Resolve-Path $DataDir).Path
$Exe = (Resolve-Path $Exe).Path
$renders = if ($Render -eq "both") { @("hardware", "software") } else { @($Render) }
$Results = New-Object System.Collections.Generic.List[object]

function Get-Median([double[]]$Values) {
    $s = @($Values | Sort-Object)
    if ($s.Count -eq 0) { return [double]::NaN }
    if ($s.Count % 2) { return $s[[int][math]::Floor($s.Count / 2)] }
    ($s[$s.Count / 2 - 1] + $s[$s.Count / 2]) / 2
}

# One start: milliseconds until the window is visible; the instance is closed again.
function Measure-Start([string]$ExePath, [string]$LoremHome, [string]$AppArgs) {
    $p = $null
    $ms = [LoremMeasure]::LaunchUntilVisible($ExePath, $AppArgs, $LoremHome, 20000, [ref]$p)
    if ($p) {
        Start-Sleep -Milliseconds 300
        Stop-Lorem $p
    }
    if ($ms -lt 0) { throw "the window did not appear ($ExePath)" }
    $ms
}

function Measure-Startup([string]$RenderMode) {
    $renderArg = if ($RenderMode -eq "software") { "--render=software" } else { "--render=hardware" }
    $h = New-LoremHome -Root $DataDir -Name "startup"
    try {
        [void](Measure-Start $Exe $h $renderArg)   # prepares the home, warms the caches
        $warm = @()
        for ($i = 0; $i -lt $Runs; $i++) { $warm += Measure-Start $Exe $h $renderArg }
        $cold = @()
        for ($i = 0; $i -lt $Runs; $i++) {
            $dir = Join-Path $DataDir ("cold-" + [Guid]::NewGuid().ToString("N").Substring(0, 8))
            New-Item -ItemType Directory -Force $dir | Out-Null
            $null = & xcopy.exe /J /Q /Y $Exe "$dir\" 2>&1
            if ($LASTEXITCODE -ne 0) { throw "xcopy /J failed ($LASTEXITCODE)" }
            try { $cold += Measure-Start (Join-Path $dir (Split-Path -Leaf $Exe)) $h $renderArg }
            finally { Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $dir }
        }
        foreach ($k in @(@("warm", $warm, 150), @("cold", $cold, 400))) {
            $med = Get-Median $k[1]
            $Results.Add([pscustomobject]@{
                Measure = "start-up $($k[0])"
                Render  = $RenderMode
                Value   = "{0:N0} ms" -f $med
                Range   = ("{0:N0}-{1:N0} ms" -f ($k[1] | Measure-Object -Minimum).Minimum, ($k[1] | Measure-Object -Maximum).Maximum)
                Budget  = "$($k[2]) ms"
                Result  = if ($med -le $k[2]) { "ok" } else { "OVER" }
                Note    = "median of $Runs, until the window is visible"
            })
        }
    }
    finally { Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $h }
}

function Measure-CpuWindow($Process, [int]$Seconds) {
    $Process.Refresh()
    $cpu0 = $Process.TotalProcessorTime.TotalMilliseconds
    $sw = [Diagnostics.Stopwatch]::StartNew()
    Start-Sleep -Seconds $Seconds
    $Process.Refresh()
    if ($Process.HasExited) { throw "Lorem exited during the CPU measurement" }
    $cpu1 = $Process.TotalProcessorTime.TotalMilliseconds
    100.0 * ($cpu1 - $cpu0) / $sw.Elapsed.TotalMilliseconds
}

function Measure-Cpu([string]$RenderMode) {
    $files = Get-LoremFlac46 -DataDir $DataDir
    $renderArg = if ($RenderMode -eq "software") { "--render=software " } else { "--render=hardware " }
    $argLine = $renderArg + (($files | Select-Object -First 1 | ForEach-Object { '"' + $_ + '"' }) -join " ")
    $h = New-LoremHome -Root $DataDir -Name "cpu"
    $p = Start-Lorem -Exe $Exe -LoremHome $h -AppArgs $argLine
    try {
        $hwnd = Wait-LoremWindow $p
        Start-Sleep -Seconds 10
        $visible = Measure-CpuWindow $p $CpuSeconds
        [void][LoremMeasure]::ShowWindow($hwnd, 6)  # SW_MINIMIZE
        Start-Sleep -Seconds 3
        if (-not [LoremMeasure]::IsIconic($hwnd)) { throw "the window did not minimise" }
        $minimised = Measure-CpuWindow $p $CpuSeconds
        foreach ($k in @(@("visible", $visible, 1.0), @("minimised", $minimised, 0.5))) {
            $Results.Add([pscustomobject]@{
                Measure = "CPU playing, $($k[0])"
                Render  = $RenderMode
                Value   = "{0:N2} %" -f $k[1]
                Range   = ""
                Budget  = "$($k[2]) %"
                Result  = if ($k[1] -le $k[2]) { "ok" } else { "OVER" }
                Note    = "one core, $CpuSeconds s, FLAC 44.1 kHz, null output"
            })
        }
    }
    finally {
        Stop-Lorem $p
        Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $h
    }
}

foreach ($m in $Measure) {
    foreach ($r in $renders) {
        if ($m -eq "Startup") { Measure-Startup $r } else { Measure-Cpu $r }
    }
}

Write-Host ""
Write-Host "README section 19 start-up and CPU ($Exe)"
$Results | Format-Table -AutoSize | Out-String -Width 220 | Write-Host
Write-Host "| Measure | Render | Value | Range | Budget | Result | Note |"
Write-Host "|---|---|---:|---|---:|---|---|"
foreach ($r in $Results) {
    Write-Host ("| {0} | {1} | {2} | {3} | {4} | {5} | {6} |" -f $r.Measure, $r.Render, $r.Value, $r.Range, $r.Budget, $r.Result, $r.Note)
}

if ($Clean) { Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $DataDir }

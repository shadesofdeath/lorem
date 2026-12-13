<#
.SYNOPSIS
  README section 19 RAM budget: starts the release build in each scenario, waits 10 s and
  prints the average of 3 samples of the private working set
  (`\Process(lorem)\Working Set - Private`, Task Manager's "Memory") and of
  PrivateMemorySize64, one table row per scenario.

.DESCRIPTION
  Silent and offline (see measure-common.ps1): LOREM_NULL_OUTPUT=1, a temporary
  LOREM_HOME per run with check_updates / lrclib / online art off.

  T0    start-up: empty playlist, no library, stopped, window visible (<= 15 MB)
  T1    the sample playlist (Ek A: 46 tagged FLAC files with embedded covers, made by
        `xtask gen-fixtures --flac-album`) opened on the command line: the first
        track plays (null output), its cover shows in layout A (<= 22 MB)
  T2    a 150,000-track library (synthetic rows written by `xtask bench-library
        150000 --db ... --no-bench`; the files do not exist and no library folder is
        registered, so the start-up scan checks nothing and no row turns missing),
        layout B with the library tree, and a 1,000-track playlist of real tagged
        files (`xtask gen-fixtures --many 1000`) (<= 45 MB)
  T3    T2 plus a registered library folder of 5,000 real files (`gen-fixtures
        --many 5000`) that the start-up scan reads: the peak (sampled every 100 ms
        until 5 s after the scan's log line) must stay <= 80 MB and 30 s after the
        scan the private working set must be back at the T2 level of the scanned
        library (155,000 tracks): Lorem is then closed and started again on the same
        home (the scan finds nothing new) and its level after the usual wait is the
        "T3 restart" row; "T3 +30 s" is "NOT BACK" unless some sample after the scan
        line fell to that level +5 % within the 30 s, "OVER" above the T2 budget
  Heap  T0 with the debug build: the counting allocator's line in the log 10 s after
        start-up (README: the application's own heap <= 3 MB)

  The note column gives the window's client size in physical pixels (the default
  window at 175 % scaling is about 2240x1346 px, 11.5 MB per 32-bit window-sized
  buffer). -WindowSize opens the window at another size: the outer window rect of
  state.toml [window] in physical pixels at the current DPI; the client area keeps
  its minimum of 800x469 DIP (1400x821 px at 175 %). Generated data is cached in
  -DataDir (deleted with -Clean).

.EXAMPLE
  scripts\measure-ram.ps1
  scripts\measure-ram.ps1 -Scenario T0 -Render both -Breakdown
  scripts\measure-ram.ps1 -Scenario T2,T3 -NoBuild -DataDir $env:TEMP\lorem-measure
  scripts\measure-ram.ps1 -Scenario T1 -Heap      # the scenario's heap (debug build)
  scripts\measure-ram.ps1 -Scenario T0 -WindowSize 1424x885   # smallest window at 175 %
#>
param(
    [ValidateSet("T0", "T1", "T2", "T3", "Heap", "All")]
    [string[]]$Scenario = @("All"),
    [string]$Exe = "",
    [string]$DebugExe = "",
    [ValidateSet("hardware", "software", "both")]
    [string]$Render = "hardware",
    [string]$DataDir = (Join-Path $env:TEMP "lorem-measure"),
    [int]$WaitSeconds = 10,
    [int]$Samples = 3,
    [int]$Tracks = 150000,
    # Run the scenarios with the debug build and report its heap line instead.
    [switch]$Heap,
    # Also print where the private working set is (kinds, modules, allocations).
    [switch]$Breakdown,
    # Restored window size "WxH" in physical pixels (default: the first-run size).
    [string]$WindowSize = "",
    [switch]$NoBuild,
    [switch]$Clean
)

. (Join-Path $PSScriptRoot "measure-common.ps1")

$Budget = @{ T0 = 15; T1 = 22; T2 = 45; T3 = 80; Heap = 3 }

if ($Scenario -contains "All") { $Scenario = @("T0", "T1", "T2", "T3", "Heap") }
if (-not $Exe) { $Exe = Get-DefaultExe }
if (-not $DebugExe) { $DebugExe = Get-DefaultExe -DebugBuild }
$needRelease = -not $Heap -and ($Scenario | Where-Object { $_ -ne "Heap" })
$needDebug = $Heap -or ($Scenario -contains "Heap")
if (-not $NoBuild) {
    if ($needRelease) { Invoke-Cargo -CargoArgs @("build", "--release", "--target", "x86_64-pc-windows-msvc") }
    if ($needDebug) { Invoke-Cargo -CargoArgs @("build") }
}
New-Item -ItemType Directory -Force $DataDir | Out-Null
$DataDir = (Resolve-Path $DataDir).Path

# -- Data (cached in $DataDir) -------------------------------------------------------

function Get-Flac46 { Get-LoremFlac46 -DataDir $DataDir }
function Get-Many([int]$Count) { Get-LoremMany -DataDir $DataDir -Count $Count }
function Get-Library([string]$Name, [string[]]$Extra = @()) {
    Get-LoremLibrary -DataDir $DataDir -Name $Name -Tracks $Tracks -Extra $Extra
}

# playlists.toml + 1.m3u8 with $Files (absolute paths), active.
function Write-Playlist([string]$LoremHome, [string[]]$Files) {
    $dir = Join-Path $LoremHome "playlists"
    New-Item -ItemType Directory -Force $dir | Out-Null
    $utf8 = New-Object Text.UTF8Encoding $false
    $meta = "version = 1`nactive = 0`n`n[[playlist]]`nname = `"Default`"`nfile = 1`nkind = `"normal`"`n"
    [IO.File]::WriteAllText((Join-Path $dir "playlists.toml"), $meta, $utf8)
    $m3u = "#EXTM3U`r`n" + (($Files | ForEach-Object { "$_`r`n" }) -join "")
    [IO.File]::WriteAllText((Join-Path $dir "1.m3u8"), $m3u, $utf8)
}

# state.toml with the -WindowSize window rect, saved at the current DPI.
function Write-WindowState([string]$LoremHome) {
    if (-not $WindowSize) { return }
    if ($WindowSize -notmatch '^(\d+)x(\d+)$') { throw "-WindowSize must look like 1424x885" }
    $dpi = (Get-ItemProperty 'HKCU:\Control Panel\Desktop\WindowMetrics' -ErrorAction SilentlyContinue).AppliedDPI
    if (-not $dpi) { $dpi = 96 }
    $text = "[window]`nx = 40`ny = 40`nw = $($Matches[1])`nh = $($Matches[2])`nmaximized = false`ndpi = $dpi`n"
    [IO.File]::WriteAllText((Join-Path $LoremHome "state.toml"), $text, (New-Object Text.UTF8Encoding $false))
}

function Format-Args([string[]]$Paths) {
    ($Paths | ForEach-Object { '"' + $_ + '"' }) -join " "
}

# -- Scenarios ----------------------------------------------------------------------

<# The home and command line of a scenario: @{ Home; Args } #>
function New-Scenario([string]$Name, [string]$RenderMode) {
    $s = New-ScenarioHome $Name $RenderMode
    Write-WindowState $s.Home
    $s
}

function New-ScenarioHome([string]$Name, [string]$RenderMode) {
    $renderArg = if ($RenderMode -eq "software") { "--render=software" } else { "--render=hardware" }
    switch ($Name) {
        "T0" {
            $h = New-LoremHome -Root $DataDir -Name "t0"
            return @{ Home = $h; Args = $renderArg }
        }
        "T1" {
            $files = Get-Flac46
            $h = New-LoremHome -Root $DataDir -Name "t1"
            return @{ Home = $h; Args = ("$renderArg " + (Format-Args $files)).Trim() }
        }
        { $_ -in "T2", "T3" } {
            $files = @(Get-ChildItem -LiteralPath (Get-Many 1000) -Recurse -Filter *.wav |
                Sort-Object FullName | ForEach-Object { $_.FullName })
            $db = if ($Name -eq "T2") { Get-Library "lib$Tracks" } else {
                $many = Get-Many 5000
                Get-Library "lib$Tracks-t3" @("--folder", $many)
            }
            $h = New-LoremHome -Root $DataDir -Name $Name.ToLower() -Toml @{ general = @('layout = "advanced"') }
            Copy-Item -LiteralPath $db -Destination (Join-Path $h "library.db")
            Write-Playlist $h $files
            return @{ Home = $h; Args = $renderArg }
        }
    }
}

$Results = New-Object System.Collections.Generic.List[object]

function Add-Row([string]$Name, [string]$RenderMode, $Mem, [string]$Note = "") {
    $budget = $Budget[$Name]
    $ws = ConvertTo-MB $Mem.WsPrivate
    $row = [pscustomobject]@{
        Scenario       = $Name
        Render         = $RenderMode
        "WS private MB" = $ws
        "API check MB"  = ConvertTo-MB $Mem.WsPrivateApi
        "Private MB"   = ConvertTo-MB $Mem.PrivateBytes
        "WS total MB"  = ConvertTo-MB $Mem.WorkingSet
        "Budget MB"    = $budget
        Result         = if ($ws -le $budget) { "ok" } else { "OVER" }
        Note           = $Note
    }
    $Results.Add($row)
    $row | Format-Table -AutoSize | Out-String -Width 200 | Write-Host
}

function Measure-Steady([string]$Name, [string]$RenderMode) {
    $s = New-Scenario $Name $RenderMode
    $p = Start-Lorem -Exe $Exe -LoremHome $s.Home -AppArgs $s.Args
    try {
        $hwnd = Wait-LoremWindow $p
        Start-Sleep -Seconds $WaitSeconds
        $mem = Measure-LoremMemory $p -Samples $Samples
        $note = [LoremMeasure]::ClientSize($hwnd)
        if ($Name -eq "T1") { $note = "46 FLAC, first playing (null output), cover shown; $note" }
        Add-Row $Name $RenderMode $mem $note
        if ($Breakdown) { Write-Host ([LoremMeasure]::PrivateBreakdown($p.Id, 8)) }
    }
    finally {
        Stop-Lorem $p
        Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $s.Home
    }
}

function Measure-T3([string]$RenderMode) {
    $s = New-Scenario "T3" $RenderMode
    $p = Start-Lorem -Exe $Exe -LoremHome $s.Home -AppArgs $s.Args
    $log = Join-Path $s.Home "logs\lorem.log"
    try {
        $sw = [Diagnostics.Stopwatch]::StartNew()
        $trace = New-Object System.Collections.Generic.List[object]
        $scanLine = $null; $scanAt = $null
        while ($sw.Elapsed.TotalSeconds -lt 120) {
            $ws = [LoremMeasure]::PrivateWorkingSet($p.Id)
            if ($ws -lt 0 -or $p.HasExited) { throw "Lorem exited during T3" }
            $trace.Add([pscustomobject]@{ T = $sw.Elapsed.TotalSeconds; Ws = $ws })
            if (-not $scanLine -and (Test-Path $log)) {
                $scanLine = Get-Content -LiteralPath $log -Encoding UTF8 -ErrorAction SilentlyContinue |
                    Where-Object { $_ -match "library scan: \d+ new" } | Select-Object -First 1
                if ($scanLine) { $scanAt = $sw.Elapsed.TotalSeconds }
            }
            if ($scanAt -and $sw.Elapsed.TotalSeconds -ge $scanAt + 30) { break }
            Start-Sleep -Milliseconds 100
        }
        if (-not $scanAt) { throw "no 'library scan:' line in $log" }
        $peak = ($trace | Where-Object { $_.T -le $scanAt + 5 } | Measure-Object -Property Ws -Maximum).Maximum
        $mem = Measure-LoremMemory $p -Samples $Samples
        if ($Breakdown) { Write-Host ([LoremMeasure]::PrivateBreakdown($p.Id, 8)) }
        $peakPrivate = [LoremMeasure]::PeakPrivateBytes($p.Id)
        $scanMs = if ($scanLine -match "in (\d+) ms") { $Matches[1] } else { "?" }
        $peakMb = ConvertTo-MB $peak
        # "Back to T2": the T2 level of the scanned library, measured like T2 on a new start
        # of the same home (the 5,000 files are known, the scan finds nothing new).
        Stop-Lorem $p
        $skip = @(Get-Content -LiteralPath $log -Encoding UTF8 -ErrorAction SilentlyContinue).Count
        $p = Start-Lorem -Exe $Exe -LoremHome $s.Home -AppArgs $s.Args
        [void](Wait-LoremWindow $p)
        $rescan = $null
        $sw2 = [Diagnostics.Stopwatch]::StartNew()
        while (-not $rescan -and $sw2.Elapsed.TotalSeconds -lt 60) {
            $rescan = Get-Content -LiteralPath $log -Encoding UTF8 -ErrorAction SilentlyContinue |
                Select-Object -Skip $skip | Where-Object { $_ -match "library scan: \d+ new" } |
                Select-Object -First 1
            if (-not $rescan) { Start-Sleep -Milliseconds 100 }
        }
        if (-not $rescan) { throw "no 'library scan:' line after the restart in $log" }
        Start-Sleep -Seconds ([math]::Max(0, $WaitSeconds - [int]$sw2.Elapsed.TotalSeconds))
        $restart = Measure-LoremMemory $p -Samples $Samples
        $restartMb = ConvertTo-MB $restart.WsPrivate
        $level = $restartMb * 1.05
        $back = $trace | Where-Object { $_.T -gt $scanAt -and $_.Ws -le $level * 1MB } | Select-Object -First 1
        $backText = if ($back) { "{0:N1} s" -f ($back.T - $scanAt) } else { "not within 30 s" }
        $t2 = $Results | Where-Object { $_.Scenario -eq "T2" -and $_.Render -eq $RenderMode } | Select-Object -First 1
        $t2Text = if ($t2) { "; T2 of this run {0:N1} MB" -f [double]$t2."WS private MB" } else { "" }
        $Results.Add([pscustomobject]@{
            Scenario        = "T3 peak"
            Render          = $RenderMode
            "WS private MB" = $peakMb
            "API check MB"  = ""
            "Private MB"    = ConvertTo-MB $peakPrivate
            "WS total MB"   = ""
            "Budget MB"     = $Budget.T3
            Result          = if ($peakMb -le $Budget.T3) { "ok" } else { "OVER" }
            Note            = ("scan $scanMs ms, ends {0:N1} s after start; Private MB = kernel peak" -f $scanAt)
        })
        $after = ConvertTo-MB $mem.WsPrivate
        $Results.Add([pscustomobject]@{
            Scenario        = "T3 +30 s"
            Render          = $RenderMode
            "WS private MB" = $after
            "API check MB"  = ConvertTo-MB $mem.WsPrivateApi
            "Private MB"    = ConvertTo-MB $mem.PrivateBytes
            "WS total MB"   = ConvertTo-MB $mem.WorkingSet
            "Budget MB"     = $Budget.T2
            Result          = if ($after -gt $Budget.T2) { "OVER" } elseif (-not $back) { "NOT BACK" } else { "ok" }
            Note            = ("back to the T3 restart level +5 % ({0:N1} MB) after $backText$t2Text" -f $level)
        })
        $Results.Add([pscustomobject]@{
            Scenario        = "T3 restart"
            Render          = $RenderMode
            "WS private MB" = $restartMb
            "API check MB"  = ConvertTo-MB $restart.WsPrivateApi
            "Private MB"    = ConvertTo-MB $restart.PrivateBytes
            "WS total MB"   = ConvertTo-MB $restart.WorkingSet
            "Budget MB"     = $Budget.T2
            Result          = if ($restartMb -le $Budget.T2) { "ok" } else { "OVER" }
            Note            = "the scanned library (150,000 + 5,000 tracks) started again: its T2 level"
        })
        $Results | Select-Object -Last 3 | Format-Table -AutoSize | Out-String -Width 200 | Write-Host
    }
    finally {
        Stop-Lorem $p
        Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $s.Home
    }
}

# The debug build's heap line ($WaitSeconds after start-up) in scenario $Name.
function Measure-Heap([string]$Name) {
    $s = New-Scenario $Name "hardware"
    $p = Start-Lorem -Exe $DebugExe -LoremHome $s.Home -AppArgs $s.Args
    try {
        [void](Wait-LoremWindow $p 60000)
        # T0 / T1: the 10 s line; T2 / T3 load 150,000 rows slowly in a debug build: 30 s.
        $at = if ($Name -in "T2", "T3") { 30 } else { 10 }
        $line = Wait-LoremLog -LoremHome $s.Home -Pattern "heap: .*\($at s after start-up\)" -TimeoutMs 90000
        if (-not $line) { throw "no heap line in the log (is $DebugExe a debug build?)" }
        $live = if ($line -match "heap: ([\d,]+) bytes live") { [double]($Matches[1] -replace ",", "") } else { 0 }
        $peak = if ($line -match "peak ([\d,]+) bytes") { [double]($Matches[1] -replace ",", "") } else { 0 }
        $blocks = if ($line -match "in ([\d,]+) blocks") { $Matches[1] } else { "?" }
        $allocs = if ($line -match "([\d,]+) allocations") { $Matches[1] } else { "?" }
        $mb = [math]::Round($live / 1MB, 2)
        # README: the application's own heap <= 3 MB at T0; other scenarios for reference.
        $limit = if ($Name -eq "T0") { $Budget.Heap } else { "" }
        $verdict = if ($Name -ne "T0") { "info" } elseif ($mb -le $Budget.Heap) { "ok" } else { "OVER" }
        $Results.Add([pscustomobject]@{
            Scenario        = "Heap ($Name, debug)"
            Render          = "hardware"
            "WS private MB" = $mb
            "API check MB"  = ""
            "Private MB"    = ""
            "WS total MB"   = ""
            "Budget MB"     = $limit
            Result          = $verdict
            Note            = ("live heap; peak {0:N2} MB, {1} blocks, {2} allocations" -f ($peak / 1MB), $blocks, $allocs)
        })
        $Results | Select-Object -Last 1 | Format-Table -AutoSize | Out-String -Width 200 | Write-Host
    }
    finally {
        Stop-Lorem $p
        Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $s.Home
    }
}

# -- Run ----------------------------------------------------------------------------

$renders = if ($Render -eq "both") { @("hardware", "software") } else { @($Render) }
foreach ($name in $Scenario) {
    if ($Heap -or $name -eq "Heap") {
        Measure-Heap $(if ($name -eq "Heap") { "T0" } else { $name })
        continue
    }
    foreach ($r in $renders) {
        if ($name -eq "T3") { Measure-T3 $r } else { Measure-Steady $name $r }
    }
}

Write-Host ""
Write-Host "README section 19 RAM ($Samples samples after $WaitSeconds s; MB = 2^20 bytes; $Exe)"
$Results | Format-Table -AutoSize | Out-String -Width 220 | Write-Host
# Markdown for PROGRESS.md
Write-Host "| Scenario | Render | WS private MB | Private MB | WS total MB | Budget MB | Result | Note |"
Write-Host "|---|---|---:|---:|---:|---:|---|---|"
foreach ($r in $Results) {
    Write-Host ("| {0} | {1} | {2} | {3} | {4} | {5} | {6} | {7} |" -f $r.Scenario, $r.Render,
        $r."WS private MB", $r."Private MB", $r."WS total MB", $r."Budget MB", $r.Result, $r.Note)
}

if ($Clean) { Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $DataDir }

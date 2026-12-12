<#
.SYNOPSIS
    Configure the current PowerShell session to cross-compile for aarch64-pc-windows-msvc
    on an x64 machine whose Visual Studio has no "MSVC ARM64 build tools".

.DESCRIPTION
    Dot-source it (it only sets environment variables of the current session; nothing is
    installed and no admin rights are needed):

        . .\scripts\arm64-env.ps1
        $env:CARGO_TARGET_DIR = 'target-arm64'
        cargo build --release --target aarch64-pc-windows-msvc

    Toolchain used for the aarch64 target:
      C/C++ compiler  clang-cl.exe   from Visual Studio ("C++ Clang tools for Windows")
      archiver        llvm-lib.exe   same
      linker          lld-link.exe   same
      MSVC CRT + STL  tools\msvc-arm64\VC\Tools\MSVC\<ver>\lib\arm64 and \include: release ARM64
                      libraries and the matching headers, extracted from the official Visual
                      Studio package feed (see tools\msvc-arm64\packages.json)
      Windows SDK     the installed one (Lib\<ver>\um\arm64, Lib\<ver>\ucrt\arm64); clang-cl and
                      lld-link locate it themselves and use the newest installed version

    Only target-specific variables are set:
      CC_, CXX_, AR_, CFLAGS_, CXXFLAGS_aarch64_pc_windows_msvc   (read by the cc crate)
      CARGO_TARGET_AARCH64_PC_WINDOWS_MSVC_LINKER and _RUSTFLAGS  (read by cargo)
    INCLUDE and LIB are deliberately NOT touched: clang-cl gets /vctoolsdir (which also makes it
    ignore %INCLUDE%) and lld-link gets /lldignoreenv + /vctoolsdir. So x64/i686 builds in the
    same shell keep using cl.exe/link.exe exactly as before, and the INCLUDE/LIB of a Developer
    Prompt cannot leak into the ARM64 build. Running the script again just overwrites the values.
#>

& {
    param([string] $ScriptDir)

    Set-StrictMode -Version 2.0
    $ErrorActionPreference = 'Stop'

    $triple = 'aarch64-pc-windows-msvc'
    $suffix = 'aarch64_pc_windows_msvc'

    # The cc crate splits CFLAGS on whitespace and cargo splits RUSTFLAGS on whitespace, so a
    # path that goes into them must not contain spaces; fall back to the 8.3 short name.
    function Get-PathWithoutSpaces([string] $Path) {
        if ($Path -notmatch '\s') { return $Path }
        try {
            $short = (New-Object -ComObject Scripting.FileSystemObject).GetFolder($Path).ShortPath
            if ($short -and $short -notmatch '\s') { return $short }
        } catch { }
        throw "'$Path' contains spaces and has no 8.3 short name, but it has to go into CFLAGS/RUSTFLAGS (split on whitespace). Move the repository to a path without spaces."
    }

    # --- Visual Studio instance with clang-cl, lld-link and llvm-lib (newest first) ---------------
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Test-Path -LiteralPath $vswhere)) { throw "vswhere.exe not found: $vswhere" }
    $llvmHosts = @('x64')
    if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { $llvmHosts = @('ARM64', 'x64') }
    $vsRoot = $null
    $llvmBin = $null
    foreach ($instance in @(& $vswhere -products * -prerelease -sort -property installationPath)) {
        if (-not $instance) { continue }
        foreach ($llvmHost in $llvmHosts) {
            $bin = Join-Path $instance "VC\Tools\Llvm\$llvmHost\bin"
            $complete = $true
            foreach ($tool in @('clang-cl.exe', 'lld-link.exe', 'llvm-lib.exe')) {
                if (-not (Test-Path -LiteralPath (Join-Path $bin $tool))) { $complete = $false }
            }
            if ($complete) { $vsRoot = $instance; $llvmBin = $bin; break }
        }
        if ($vsRoot) { break }
    }
    if (-not $vsRoot) {
        throw 'No Visual Studio instance with "C++ Clang tools for Windows" found (need VC\Tools\Llvm\<host>\bin\clang-cl.exe, lld-link.exe and llvm-lib.exe).'
    }

    # --- ARM64 MSVC CRT/STL from tools\msvc-arm64 (newest toolset version that is complete) -------
    $msvcRoot = Join-Path (Split-Path -Parent $ScriptDir) 'tools\msvc-arm64\VC\Tools\MSVC'
    $requiredLibs = @('libcmt.lib', 'libvcruntime.lib', 'libcpmt.lib', 'oldnames.lib')
    $toolset = $null
    if (Test-Path -LiteralPath $msvcRoot) {
        $candidates = Get-ChildItem -LiteralPath $msvcRoot -Directory |
            Where-Object { $_.Name -match '^\d+\.\d+\.\d+$' } |
            Sort-Object { [version] $_.Name } -Descending
        foreach ($candidate in $candidates) {
            $libDir = Join-Path $candidate.FullName 'lib\arm64'
            $complete = $true
            foreach ($lib in $requiredLibs) {
                if (-not (Test-Path -LiteralPath (Join-Path $libDir $lib))) { $complete = $false }
            }
            if ($complete) { $toolset = $candidate; break }
        }
    }
    if (-not $toolset) {
        throw ("ARM64 MSVC CRT libraries ($($requiredLibs -join ', ')) not found under $msvcRoot. " +
            'Extract Contents\VC\Tools\MSVC\<ver>\lib\arm64 from the Visual Studio packages ' +
            'Microsoft.VC.<ver>.CRT.ARM64.Desktop.base and Microsoft.VC.<ver>.CRT.ARM64.Store.base ' +
            '(and \include from Microsoft.VC.<ver>.CRT.Headers.base) into tools\msvc-arm64\VC\Tools\MSVC\<ver>.')
    }
    $toolsetVer = $toolset.Name
    $toolsetDir = Get-PathWithoutSpaces $toolset.FullName

    # --- Compiler flags (cc already passes --target for clang-cl; repeated for older cc versions) --
    $flags = New-Object System.Collections.Generic.List[string]
    $flags.Add("--target=$triple")
    if (Test-Path -LiteralPath (Join-Path $toolset.FullName 'include\yvals_core.h')) {
        # MSVC headers from the bundle, i.e. exactly the version of the ARM64 libraries, even after
        # Visual Studio moves to a newer toolset. Windows SDK headers are still auto-detected.
        $flags.Add('/vctoolsdir')
        $flags.Add($toolsetDir)
        $headerDir = Join-Path $toolset.FullName 'include'
    } elseif (Test-Path -LiteralPath (Join-Path $vsRoot "VC\Tools\MSVC\$toolsetVer\include\yvals_core.h")) {
        $flags.Add('/vctoolsversion')
        $flags.Add($toolsetVer)
        $headerDir = Join-Path $vsRoot "VC\Tools\MSVC\$toolsetVer\include"
    } else {
        $headerDir = '(newest installed toolset, auto-detected by clang-cl)'
        Write-Warning "MSVC $toolsetVer headers not found in tools\msvc-arm64 or in $vsRoot; clang-cl will use the newest installed MSVC headers, which may not match the ARM64 libraries."
    }
    # clang-cl takes _MSC_VER from the cl.exe in bin\Host<host>\arm64, which does not exist here,
    # and would fall back to 19.33. Report the version of this toolset's cl.exe instead.
    $msvcVer = $null
    $clBin = Join-Path $vsRoot "VC\Tools\MSVC\$toolsetVer\bin"
    if (Test-Path -LiteralPath $clBin) {
        $cl = Get-ChildItem -LiteralPath $clBin -Filter 'cl.exe' -Recurse -ErrorAction SilentlyContinue |
            Select-Object -First 1
        if ($cl -and $cl.VersionInfo.FileMajorPart -eq 19) {
            $msvcVer = '{0}.{1}.{2}' -f $cl.VersionInfo.FileMajorPart, $cl.VersionInfo.FileMinorPart, $cl.VersionInfo.FileBuildPart
        }
    }
    if (-not $msvcVer) {
        $parts = $toolsetVer.Split('.')   # toolset 14.YY.BBBBB ships cl.exe 19.YY.BBBBB
        $msvcVer = '19.{0}.{1}' -f $parts[1], $parts[2]
    }
    $flags.Add("-fms-compatibility-version=$msvcVer")
    $cflags = $flags -join ' '
    # clang-cl rejects try/throw unless /EHsc is given (cl.exe only warns), so C++ gets it here.
    $cxxflags = "$cflags /EHsc"

    # --- Windows SDK sanity check (clang-cl and lld-link use the newest version under Include) ----
    $kitsRoot = $null
    try {
        $kitsRoot = (Get-ItemProperty -LiteralPath 'HKLM:\SOFTWARE\Microsoft\Windows Kits\Installed Roots' -Name KitsRoot10).KitsRoot10
    } catch { }
    if (-not $kitsRoot) { $kitsRoot = Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10' }
    $sdk = Get-ChildItem -LiteralPath (Join-Path $kitsRoot 'Include') -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match '^10\.\d+\.\d+\.\d+$' } |
        Sort-Object { [version] $_.Name } -Descending |
        Select-Object -First 1
    if (-not $sdk) { throw "No Windows SDK found under $kitsRoot" }
    $sdkVer = $sdk.Name
    foreach ($file in @("Lib\$sdkVer\um\arm64\kernel32.lib", "Lib\$sdkVer\ucrt\arm64\libucrt.lib",
                        "Include\$sdkVer\um\windows.h", "Include\$sdkVer\ucrt\stdio.h")) {
        if (-not (Test-Path -LiteralPath (Join-Path $kitsRoot $file))) {
            throw "Windows SDK $sdkVer (the newest one, which clang-cl/lld-link pick) lacks $file; install its ARM64 libraries."
        }
    }

    # --- Export (target-specific only) ---------------------------------------------------------
    $clangCl = Join-Path $llvmBin 'clang-cl.exe'
    Set-Item -LiteralPath "Env:CC_$suffix" -Value $clangCl
    Set-Item -LiteralPath "Env:CXX_$suffix" -Value $clangCl
    Set-Item -LiteralPath "Env:AR_$suffix" -Value (Join-Path $llvmBin 'llvm-lib.exe')
    Set-Item -LiteralPath "Env:CFLAGS_$suffix" -Value $cflags
    Set-Item -LiteralPath "Env:CXXFLAGS_$suffix" -Value $cxxflags
    $env:CARGO_TARGET_AARCH64_PC_WINDOWS_MSVC_LINKER = Join-Path $llvmBin 'lld-link.exe'
    # Cargo appends this to the [target.aarch64-pc-windows-msvc] rustflags of .cargo/config.toml
    # (+crt-static stays). /lldignoreenv: ignore %LIB%/%LINK% and find the Windows SDK libraries
    # automatically; /vctoolsdir: take the MSVC CRT/STL libraries (lib\arm64) from the bundle.
    $env:CARGO_TARGET_AARCH64_PC_WINDOWS_MSVC_RUSTFLAGS = "-Clink-arg=/lldignoreenv -Clink-arg=/vctoolsdir:$toolsetDir"

    if ($env:RUSTFLAGS -or $env:CARGO_ENCODED_RUSTFLAGS) {
        Write-Warning 'RUSTFLAGS/CARGO_ENCODED_RUSTFLAGS is set: cargo then ignores all target rustflags, including +crt-static from .cargo/config.toml and the lld-link settings above.'
    }

    Write-Host "ARM64 cross-build environment set for $triple"
    Write-Host "  clang-cl, llvm-lib, lld-link : $llvmBin"
    Write-Host "  MSVC CRT/STL libraries       : $(Join-Path $toolset.FullName 'lib\arm64')"
    Write-Host "  MSVC headers                 : $headerDir"
    Write-Host "  Windows SDK                  : $sdkVer ($kitsRoot)"
    Write-Host "  _MSC_VER reported            : $msvcVer"
} $PSScriptRoot

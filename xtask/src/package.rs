//! `cargo xtask package [--arch x64|x86|arm64[,...]]... [--skip-build] [--no-setup] [--out DIR]`
//! builds the release packages of README §21.3 into `dist/`:
//!
//! * `Lorem-<version>-<arch>-portable.zip` (x64, x86, arm64): `Lorem.exe` (cargo builds
//!   `lorem.exe`), `portable.txt`, `LICENSE` and `THIRD_PARTY_LICENSES.md`, written by the
//!   bsdtar that ships with Windows (`%SystemRoot%\System32\tar.exe`, deflate);
//! * `Lorem-<version>-<arch>-setup.exe`: `installer/lorem.iss` compiled by Inno Setup 6
//!   (`ISCC.exe` from the `ISCC` environment variable, the default install folders, the Inno
//!   Setup uninstall registry keys or `PATH`); without it the setups are skipped with a
//!   message and the zips are still built;
//! * `RELEASE_NOTES.md` (from `installer/release-notes.md`) and `SHA256SUMS.txt`
//!   (`sha256sum` format) for every file in `dist/`.
//!
//! The version is the one in Cargo.toml. Each exe is built with `cargo build --release
//! --locked --target <triple>` (aarch64 in `target-arm64`, with the environment of
//! `scripts/arm64-env.ps1` unless the shell already has it) and checked before packaging:
//! PE machine type, no dynamically linked C runtime (+crt-static) and VERSIONINFO equal to
//! the version. Nothing is uploaded anywhere.

mod pe;
mod sha256;

use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

const USAGE: &str = "\
usage: cargo xtask package [--arch x64|x86|arm64[,...]]... [--skip-build] [--no-setup] [--out DIR]
  --arch ARCH   architectures to package, repeatable (default: x64, x86 and arm64)
  --skip-build  package the existing release builds instead of running cargo build
  --no-setup    portable zips only (no Inno Setup)
  --out DIR     output folder (default: dist in the repository)";

/// Contents of the portable zip, in this order (README §21.3).
const ZIP_FILES: [&str; 4] = [
    "Lorem.exe",
    "portable.txt",
    "LICENSE",
    "THIRD_PARTY_LICENSES.md",
];
const RELEASE_NOTES: &str = "RELEASE_NOTES.md";
const SUMS: &str = "SHA256SUMS.txt";

/// Lorem only checks that `portable.txt` exists next to the exe (`config::paths`); the text
/// is for people who open it.
const PORTABLE_TXT: &str = "Lorem portable mode\r\n\
\r\n\
Because this file is next to Lorem.exe, Lorem keeps its settings, library,\r\n\
playlists, logs and caches in the \"data\" folder beside Lorem.exe instead of\r\n\
%APPDATA%\\Lorem and %LOCALAPPDATA%\\Lorem.\r\n\
\r\n\
Delete this file to use those per-user folders.\r\n";

const ISCC_MISSING: &str = "Inno Setup 6 (ISCC.exe) not found, so no setup.exe is built (the \
portable zips are). Install it with `winget install --id JRSoftware.InnoSetup --silent \
--accept-package-agreements --accept-source-agreements` (README §21.1) or set ISCC to the \
path of ISCC.exe.";

/// Uninstall keys of Inno Setup 6 (per user; per machine, 64- and 32-bit registry views).
const ISCC_KEYS: [&str; 3] = [
    r"HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Inno Setup 6_is1",
    r"HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Inno Setup 6_is1",
    r"HKLM\SOFTWARE\WOW6432Node\Microsoft\Windows\CurrentVersion\Uninstall\Inno Setup 6_is1",
];

/// Prefix of the environment lines printed by the PowerShell wrapper of arm64-env.ps1.
const ENV_MARK: &str = "XTASK-ENV ";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arch {
    X64,
    X86,
    Arm64,
}

impl Arch {
    const ALL: [Arch; 3] = [Arch::X64, Arch::X86, Arch::Arm64];

    fn parse(s: &str) -> Option<Arch> {
        Arch::ALL.into_iter().find(|a| a.label() == s)
    }

    /// Name in package file names (`build_info::arch`).
    fn label(self) -> &'static str {
        match self {
            Arch::X64 => "x64",
            Arch::X86 => "x86",
            Arch::Arm64 => "arm64",
        }
    }

    fn triple(self) -> &'static str {
        match self {
            Arch::X64 => "x86_64-pc-windows-msvc",
            Arch::X86 => "i686-pc-windows-msvc",
            Arch::Arm64 => "aarch64-pc-windows-msvc",
        }
    }

    fn machine(self) -> u16 {
        match self {
            Arch::X64 => pe::MACHINE_X64,
            Arch::X86 => pe::MACHINE_X86,
            Arch::Arm64 => pe::MACHINE_ARM64,
        }
    }

    /// Release notes wording.
    fn platform(self) -> &'static str {
        match self {
            Arch::X64 => "64-bit Windows (x64)",
            Arch::X86 => "32-bit Windows (x86)",
            Arch::Arm64 => "Windows on Arm (ARM64)",
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Options {
    archs: Vec<Arch>,
    build: bool,
    setup: bool,
    out: Option<PathBuf>,
}

fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut opts = Options {
        archs: Vec::new(),
        build: true,
        setup: true,
        out: None,
    };
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--arch" => {
                let value = it.next().ok_or("--arch needs a value")?;
                for name in value.split(',') {
                    let arch = Arch::parse(name.trim()).ok_or_else(|| {
                        format!("unknown architecture '{name}' (x64, x86, arm64)")
                    })?;
                    if !opts.archs.contains(&arch) {
                        opts.archs.push(arch);
                    }
                }
            }
            "--skip-build" => opts.build = false,
            "--no-setup" => opts.setup = false,
            "--out" => opts.out = Some(PathBuf::from(it.next().ok_or("--out needs a folder")?)),
            other => return Err(format!("unknown argument '{other}'\n{USAGE}")),
        }
    }
    if opts.archs.is_empty() {
        opts.archs = Arch::ALL.to_vec();
    }
    opts.archs
        .sort_by_key(|a| Arch::ALL.iter().position(|b| b == a));
    Ok(opts)
}

pub fn run(root: &Path, args: &[String]) -> Result<(), String> {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return Ok(());
    }
    let opts = parse_args(args)?;
    let dist = match &opts.out {
        Some(out) => std::path::absolute(out).map_err(|e| format!("{}: {e}", out.display()))?,
        None => root.join("dist"),
    };
    let version = lorem::build_info::VERSION;
    let tar = tar_exe()?;
    let iscc = if opts.setup { find_iscc() } else { None };
    match &iscc {
        Some(iscc) => println!("Inno Setup: {}", iscc.display()),
        None if opts.setup => eprintln!("warning: {ISCC_MISSING}"),
        None => {}
    }

    if opts.build {
        for &arch in &opts.archs {
            build(root, arch)?;
        }
    }
    let mut exes = Vec::new();
    for &arch in &opts.archs {
        let exe = exe_path(root, arch);
        let summary = check_exe(&exe, arch, version)?;
        println!("{}: {}: {summary}", arch.label(), exe.display());
        exes.push((arch, exe));
    }

    clean_dist(&dist, version, &opts.archs)?;
    let script = root.join("installer").join("lorem.iss");
    let mut warnings = Vec::new();
    for (arch, exe) in &exes {
        let stage = stage(root, *arch, exe)?;
        let zip = dist.join(zip_name(version, *arch));
        make_zip(&tar, &stage, &zip)?;
        println!(
            "{}: {} ({})",
            arch.label(),
            zip.display(),
            ZIP_FILES.join(", ")
        );
        if let Some(iscc) = &iscc {
            let exe = stage.join(ZIP_FILES[0]);
            for w in make_setup(iscc, &script, *arch, version, &exe, &dist)? {
                warnings.push(format!("{} setup: {w}", arch.label()));
            }
        }
    }
    write_release_notes(root, &dist, version, &release_date())?;
    let files = write_sums(&dist)?;

    println!("\n{}:", dist.display());
    for (name, size) in &files {
        println!("  {name:<36} {:>12}", group_digits(*size));
    }
    if let Some(note) = manifest_note(root, version) {
        println!("note: {note}");
    }
    for w in &warnings {
        println!("warning: {w}");
    }
    if opts.setup && iscc.is_none() {
        println!("warning: {ISCC_MISSING}");
    }
    Ok(())
}

fn zip_name(version: &str, arch: Arch) -> String {
    format!("Lorem-{version}-{}-portable.zip", arch.label())
}

fn setup_stem(version: &str, arch: Arch) -> String {
    format!("Lorem-{version}-{}-setup", arch.label())
}

fn setup_name(version: &str, arch: Arch) -> String {
    format!("{}.exe", setup_stem(version, arch))
}

/// x64/x86 use the normal target folder; aarch64 is built in `target-arm64` (the folder
/// `scripts/arm64-env.ps1` documents), so its cross toolchain never mixes with the others.
fn target_dir(root: &Path, arch: Arch) -> PathBuf {
    match (arch, std::env::var_os("CARGO_TARGET_DIR")) {
        (Arch::Arm64, _) => root.join("target-arm64"),
        (_, Some(dir)) => root.join(dir),
        (_, None) => root.join("target"),
    }
}

fn exe_path(root: &Path, arch: Arch) -> PathBuf {
    target_dir(root, arch)
        .join(arch.triple())
        .join("release")
        .join("lorem.exe")
}

fn system32(exe: &str) -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32")
        .join(exe)
}

/// Windows' bsdtar: Git for Windows puts a GNU tar without zip support first on PATH.
fn tar_exe() -> Result<PathBuf, String> {
    let tar = system32("tar.exe");
    if tar.is_file() {
        Ok(tar)
    } else {
        Err(format!(
            "{} not found: the portable zips are written with the bsdtar of Windows 10 1803 and later",
            tar.display()
        ))
    }
}

fn powershell() -> PathBuf {
    let ps = system32(r"WindowsPowerShell\v1.0\powershell.exe");
    if ps.is_file() {
        ps
    } else {
        PathBuf::from("powershell.exe")
    }
}

fn build(root: &Path, arch: Arch) -> Result<(), String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let target_dir = target_dir(root, arch);
    let mut cmd = Command::new(cargo);
    cmd.current_dir(root)
        .args(["build", "--release", "--locked", "--package", "lorem"])
        .args(["--bin", "lorem", "--target", arch.triple(), "--target-dir"])
        .arg(&target_dir);
    // Either variable replaces the target rustflags of .cargo/config.toml (+crt-static).
    for var in ["RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS"] {
        if std::env::var_os(var).is_some() {
            println!("note: {var} is not passed to the release build");
            cmd.env_remove(var);
        }
    }
    if arch == Arch::Arm64 {
        cmd.envs(arm64_env(root)?);
    }
    println!(
        "== {}: cargo build --release --target {} --target-dir {}",
        arch.label(),
        arch.triple(),
        target_dir.display()
    );
    let status = cmd.status().map_err(|e| format!("cannot run cargo: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "cargo build --release --target {} failed ({status})",
            arch.triple()
        ))
    }
}

/// The target-specific variables of `scripts/arm64-env.ps1` (clang-cl, llvm-lib, lld-link and
/// the bundled ARM64 MSVC libraries), unless this process already has them (the script was
/// dot-sourced in the calling shell).
fn arm64_env(root: &Path) -> Result<Vec<(String, String)>, String> {
    if std::env::var_os("CARGO_TARGET_AARCH64_PC_WINDOWS_MSVC_LINKER").is_some() {
        println!("note: using the ARM64 build environment of the calling shell");
        return Ok(Vec::new());
    }
    let script = root.join("scripts").join("arm64-env.ps1");
    let script = script.to_string_lossy().replace('\'', "''");
    // Single quotes only: the whole command is one command-line argument.
    let command = format!(
        "[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding $false; \
         . '{script}' | Out-Null; \
         Get-ChildItem Env: | \
         Where-Object {{ $_.Name -like '*_aarch64_pc_windows_msvc' -or \
                         $_.Name -like 'CARGO_TARGET_AARCH64_PC_WINDOWS_MSVC_*' }} | \
         ForEach-Object {{ '{ENV_MARK}' + $_.Name + '=' + $_.Value }}"
    );
    let output = Command::new(powershell())
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
        ])
        .args(["-Command", &command])
        .current_dir(root)
        .output()
        .map_err(|e| format!("cannot run PowerShell for scripts/arm64-env.ps1: {e}"))?;
    let mut vars = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let line = line.trim_start_matches('\u{feff}');
        match line
            .strip_prefix(ENV_MARK)
            .and_then(|kv| kv.split_once('='))
        {
            Some((name, value)) => vars.push((name.to_string(), value.to_string())),
            None if !line.trim().is_empty() => println!("   {line}"),
            None => {}
        }
    }
    if !output.status.success() || vars.is_empty() {
        return Err(format!(
            "scripts/arm64-env.ps1 failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(vars)
}

/// `[major, minor, patch, 0]` exactly as build.rs feeds FILEVERSION/PRODUCTVERSION.
fn version_numbers(version: &str) -> [u16; 4] {
    let mut parts = version.split('.').map(|p| {
        p.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse::<u16>()
            .unwrap_or(0)
    });
    [
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        parts.next().unwrap_or(0),
        0,
    ]
}

fn dotted(v: &[u16; 4]) -> String {
    format!("{}.{}.{}.{}", v[0], v[1], v[2], v[3])
}

/// §21.2 checks of a built exe: machine type, static C runtime and VERSIONINFO = `version`.
fn check_exe(exe: &Path, arch: Arch, version: &str) -> Result<String, String> {
    let data = fs::read(exe).map_err(|e| {
        format!(
            "cannot read {}: {e} (with --skip-build it must already be built)",
            exe.display()
        )
    })?;
    let pe = pe::Pe::parse(&data).map_err(|e| format!("{}: {e}", exe.display()))?;
    if pe.machine != arch.machine() {
        return Err(format!(
            "{} is an {} executable, not {}",
            exe.display(),
            pe::machine_name(pe.machine),
            arch.label()
        ));
    }
    let imports = pe.imports();
    if let Some(dll) = imports.iter().find(|d| pe::is_dynamic_crt(d)) {
        return Err(format!(
            "{} imports {dll}: the C runtime must be linked statically (+crt-static, .cargo/config.toml)",
            exe.display()
        ));
    }
    let info = pe
        .version_info()
        .ok_or_else(|| format!("{} has no VERSIONINFO resource", exe.display()))?;
    let numbers = version_numbers(version);
    if info.file != numbers
        || info.product != numbers
        || info.file_version.as_deref() != Some(version)
        || info.product_version.as_deref() != Some(version)
    {
        return Err(format!(
            "{}: VERSIONINFO {} / {:?} / {:?} is not the Cargo.toml version {version}: rebuild it \
             (without --skip-build)",
            exe.display(),
            dotted(&info.file),
            info.file_version,
            info.product_version
        ));
    }
    Ok(format!(
        "{}, {} bytes, version {version} ({}), static CRT; imports {}",
        pe::machine_name(pe.machine),
        group_digits(data.len() as u64),
        dotted(&numbers),
        imports.join(" ")
    ))
}

fn copy(from: &Path, to: &Path) -> Result<(), String> {
    fs::copy(from, to)
        .map(|_| ())
        .map_err(|e| format!("copy {} -> {}: {e}", from.display(), to.display()))
}

/// `target/package/<arch>/`: the files of the zip; the setup packs the same Lorem.exe.
fn stage(root: &Path, arch: Arch, exe: &Path) -> Result<PathBuf, String> {
    let dir = root.join("target").join("package").join(arch.label());
    let err = |e: std::io::Error| format!("{}: {e}", dir.display());
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(err)?;
    }
    fs::create_dir_all(&dir).map_err(err)?;
    copy(exe, &dir.join("Lorem.exe"))?;
    fs::write(dir.join("portable.txt"), PORTABLE_TXT).map_err(err)?;
    for file in ["LICENSE", "THIRD_PARTY_LICENSES.md"] {
        copy(&root.join(file), &dir.join(file))?;
    }
    Ok(dir)
}

fn make_zip(tar: &Path, stage: &Path, zip: &Path) -> Result<(), String> {
    let status = Command::new(tar)
        .args(["--format", "zip", "--options", "zip:compression=deflate"])
        .arg("-c")
        .arg("-f")
        .arg(zip)
        .arg("-C")
        .arg(stage)
        .args(ZIP_FILES)
        .status()
        .map_err(|e| format!("cannot run {}: {e}", tar.display()))?;
    if !status.success() {
        return Err(format!(
            "tar.exe could not write {} ({status})",
            zip.display()
        ));
    }
    let listing = Command::new(tar)
        .arg("-t")
        .arg("-f")
        .arg(zip)
        .output()
        .map_err(|e| format!("cannot run {}: {e}", tar.display()))?;
    let names: Vec<String> = String::from_utf8_lossy(&listing.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect();
    if !listing.status.success() || names != ZIP_FILES {
        return Err(format!(
            "{} lists {names:?}, expected {ZIP_FILES:?}",
            zip.display()
        ));
    }
    Ok(())
}

/// `ISCC.exe`: `ISCC` variable, default install folders, uninstall registry keys, `PATH`.
fn find_iscc() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("ISCC").map(PathBuf::from) {
        if path.is_file() {
            return Some(path);
        }
        eprintln!("warning: ISCC={} is not a file", path.display());
    }
    let folders = [
        std::env::var_os("ProgramFiles(x86)").map(PathBuf::from),
        std::env::var_os("ProgramFiles").map(PathBuf::from),
        std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join("Programs")),
    ];
    let known = folders
        .into_iter()
        .flatten()
        .map(|d| d.join("Inno Setup 6").join("ISCC.exe"));
    let registry = ISCC_KEYS
        .iter()
        .filter_map(|key| reg_install_location(key))
        .map(|d| d.join("ISCC.exe"));
    let path = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .unwrap_or_default()
        .into_iter()
        .map(|d| d.join("ISCC.exe"));
    known.chain(registry).chain(path).find(|p| p.is_file())
}

/// `InstallLocation` of an uninstall key, via reg.exe.
fn reg_install_location(key: &str) -> Option<PathBuf> {
    let output = Command::new(system32("reg.exe"))
        .args(["query", key, "/v", "InstallLocation"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .find_map(|line| {
            let rest = line.trim().strip_prefix("InstallLocation")?;
            let value = rest.trim_start().strip_prefix("REG_SZ")?.trim();
            (!value.is_empty()).then(|| PathBuf::from(value))
        })
}

/// Compiles `installer/lorem.iss`; returns the compiler's warnings.
fn make_setup(
    iscc: &Path,
    script: &Path,
    arch: Arch,
    version: &str,
    exe: &Path,
    dist: &Path,
) -> Result<Vec<String>, String> {
    let stem = setup_stem(version, arch);
    let output = Command::new(iscc)
        .arg(format!("/DArch={}", arch.label()))
        .arg(format!("/DSourceExe={}", exe.display()))
        .arg(format!("/DAppVersion={version}"))
        .arg(format!("/O{}", dist.display()))
        .arg(format!("/F{stem}"))
        .arg(script)
        .output()
        .map_err(|e| format!("cannot run {}: {e}", iscc.display()))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if !output.status.success() {
        eprintln!("{text}");
        return Err(format!(
            "ISCC failed for {} ({})",
            arch.label(),
            output.status
        ));
    }
    let setup = dist.join(format!("{stem}.exe"));
    if !setup.is_file() {
        return Err(format!("ISCC did not write {}", setup.display()));
    }
    let warnings: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with("Warning:"))
        .map(String::from)
        .collect();
    println!(
        "{}: {} (Inno Setup, {} warning(s))",
        arch.label(),
        setup.display(),
        warnings.len()
    );
    Ok(warnings)
}

/// Removes what this run rewrites (the selected architectures, notes, sums) and packages of
/// other versions; other files stay and are listed in the sums.
fn clean_dist(dist: &Path, version: &str, archs: &[Arch]) -> Result<(), String> {
    fs::create_dir_all(dist).map_err(|e| format!("{}: {e}", dist.display()))?;
    let current = format!("Lorem-{version}-");
    let entries = fs::read_dir(dist).map_err(|e| format!("{}: {e}", dist.display()))?;
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let stale = name == RELEASE_NOTES
            || name == SUMS
            || (name.starts_with("Lorem-") && !name.starts_with(&current))
            || archs
                .iter()
                .any(|&a| name == zip_name(version, a) || name == setup_name(version, a));
        if stale && path.is_file() {
            fs::remove_file(&path).map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
        }
    }
    Ok(())
}

/// The table of packages in `dist`, setup before zip, x64 → x86 → arm64.
fn files_table(dist: &Path, version: &str) -> String {
    let mut table = String::from("| File | Package |\n|---|---|\n");
    for arch in Arch::ALL {
        for (name, kind) in [
            (setup_name(version, arch), "Setup"),
            (zip_name(version, arch), "Portable zip"),
        ] {
            if dist.join(&name).is_file() {
                let _ = writeln!(table, "| `{name}` | {kind}, {} |", arch.platform());
            }
        }
    }
    table.trim_end().to_string()
}

fn render_notes(template: &str, version: &str, date: &str, files: &str) -> String {
    template
        .replace("{{version}}", version)
        .replace("{{date}}", date)
        .replace("{{files}}", files)
}

fn write_release_notes(root: &Path, dist: &Path, version: &str, date: &str) -> Result<(), String> {
    let path = root.join("installer").join("release-notes.md");
    let template = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let text = render_notes(&template, version, date, &files_table(dist, version));
    let out = dist.join(RELEASE_NOTES);
    fs::write(&out, text).map_err(|e| format!("{}: {e}", out.display()))
}

/// One `sha256sum` line: digest, two spaces (text mode), file name.
fn sums_line(digest: &[u8; 32], name: &str) -> String {
    format!("{}  {name}\n", sha256::hex(digest))
}

/// Writes `SHA256SUMS.txt` for every other file in `dist`; returns all files with sizes.
fn write_sums(dist: &Path) -> Result<Vec<(String, u64)>, String> {
    let entries = fs::read_dir(dist).map_err(|e| format!("{}: {e}", dist.display()))?;
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|e| e.path().is_file())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n != SUMS)
        .collect();
    names.sort();
    let mut text = String::new();
    for name in &names {
        text.push_str(&sums_line(&sha256::file(&dist.join(name))?, name));
    }
    let sums = dist.join(SUMS);
    fs::write(&sums, text).map_err(|e| format!("{}: {e}", sums.display()))?;
    names.push(SUMS.to_string());
    names.sort();
    names
        .into_iter()
        .map(|name| {
            let path = dist.join(&name);
            let size = fs::metadata(&path)
                .map_err(|e| format!("{}: {e}", path.display()))?
                .len();
            Ok((name, size))
        })
        .collect()
}

/// UTC date for the release notes; `SOURCE_DATE_EPOCH` (seconds) overrides the clock.
fn release_date() -> String {
    let secs = std::env::var("SOURCE_DATE_EPOCH")
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0)
        });
    let (y, m, d) = civil_from_days(secs.div_euclid(86_400));
    format!("{y:04}-{m:02}-{d:02}")
}

/// Days since 1970-01-01 → (year, month, day) in the proleptic Gregorian calendar
/// (Howard Hinnant's `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(month <= 2), month, day)
}

/// The application manifest's assemblyIdentity version is informational (Windows ignores it
/// for applications) and not generated: point out when it no longer matches.
fn manifest_note(root: &Path, version: &str) -> Option<String> {
    let text = fs::read_to_string(root.join("res").join("lorem.manifest")).ok()?;
    let identity = &text[text.find("<assemblyIdentity")?..];
    let start = identity.find("version=\"")? + "version=\"".len();
    let found = &identity[start..start + identity[start..].find('"')?];
    let want = dotted(&version_numbers(version));
    (found != want).then(|| {
        format!(
            "res/lorem.manifest assemblyIdentity version is {found}, Cargo.toml is {version} \
             ({want}); it is informational only, update it with the version"
        )
    })
}

/// 10066944 → "10,066,944".
fn group_digits(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("xtask-package-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn options() {
        let all = parse_args(&[]).unwrap();
        assert_eq!(
            all,
            Options {
                archs: Arch::ALL.to_vec(),
                build: true,
                setup: true,
                out: None,
            }
        );
        let some = parse_args(&args(&[
            "--arch",
            "arm64,x64",
            "--arch",
            "x64",
            "--skip-build",
            "--no-setup",
            "--out",
            "x",
        ]))
        .unwrap();
        assert_eq!(some.archs, vec![Arch::X64, Arch::Arm64]);
        assert!(!some.build && !some.setup);
        assert_eq!(some.out, Some(PathBuf::from("x")));
        assert!(parse_args(&args(&["--arch"])).is_err());
        assert!(parse_args(&args(&["--arch", "mips"])).is_err());
        assert!(parse_args(&args(&["--out"])).is_err());
        assert!(parse_args(&args(&["--frobnicate"])).is_err());
    }

    #[test]
    fn names_and_paths() {
        assert_eq!(zip_name("0.1.0", Arch::X64), "Lorem-0.1.0-x64-portable.zip");
        assert_eq!(
            setup_name("0.1.0", Arch::Arm64),
            "Lorem-0.1.0-arm64-setup.exe"
        );
        assert_eq!(setup_stem("1.2.3", Arch::X86), "Lorem-1.2.3-x86-setup");
        let root = Path::new(r"C:\repo");
        assert_eq!(
            exe_path(root, Arch::Arm64),
            Path::new(r"C:\repo\target-arm64\aarch64-pc-windows-msvc\release\lorem.exe")
        );
        for arch in Arch::ALL {
            assert_eq!(Arch::parse(arch.label()), Some(arch));
        }
        // Same labels as the application's own architecture name.
        assert!(Arch::parse(lorem::build_info::arch()).is_some());
    }

    #[test]
    fn version_numbers_follow_build_rs() {
        assert_eq!(version_numbers("0.1.0"), [0, 1, 0, 0]);
        assert_eq!(version_numbers("1.22.333-beta.4"), [1, 22, 333, 0]);
        assert_eq!(version_numbers("2"), [2, 0, 0, 0]);
        assert_eq!(dotted(&version_numbers("0.1.0")), "0.1.0.0");
    }

    #[test]
    fn dates() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(civil_from_days(11_017), (2000, 3, 1));
        assert_eq!(civil_from_days(20_800), (2026, 12, 13));
    }

    #[test]
    fn digit_groups() {
        assert_eq!(group_digits(0), "0");
        assert_eq!(group_digits(999), "999");
        assert_eq!(group_digits(1_000), "1,000");
        assert_eq!(group_digits(10_066_944), "10,066,944");
    }

    #[test]
    fn portable_txt_uses_crlf() {
        assert!(PORTABLE_TXT.ends_with("\r\n"));
        assert_eq!(
            PORTABLE_TXT.matches('\n').count(),
            PORTABLE_TXT.matches("\r\n").count()
        );
    }

    #[test]
    fn sums_format() {
        assert_eq!(
            sums_line(&sha256::digest(b"abc"), "a.zip"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  a.zip\n"
        );
    }

    #[test]
    fn dist_cleanup_and_sums() {
        let dist = temp_dir("dist");
        for name in [
            "Lorem-0.0.9-x64-portable.zip",
            "Lorem-0.1.0-x64-portable.zip",
            "Lorem-0.1.0-x64-setup.exe",
            "Lorem-0.1.0-x86-portable.zip",
            "RELEASE_NOTES.md",
            "SHA256SUMS.txt",
            "other.txt",
        ] {
            fs::write(dist.join(name), b"abc").unwrap();
        }
        clean_dist(&dist, "0.1.0", &[Arch::X64]).unwrap();
        let mut left: Vec<String> = fs::read_dir(&dist)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(left, ["Lorem-0.1.0-x86-portable.zip", "other.txt"]);

        fs::write(dist.join("empty.txt"), b"").unwrap();
        let files = write_sums(&dist).unwrap();
        let sums = fs::read_to_string(dist.join(SUMS)).unwrap();
        let _ = fs::remove_dir_all(&dist);
        assert_eq!(
            sums,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  Lorem-0.1.0-x86-portable.zip\n\
             e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  empty.txt\n\
             ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  other.txt\n"
        );
        let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(
            names,
            [
                "Lorem-0.1.0-x86-portable.zip",
                "SHA256SUMS.txt",
                "empty.txt",
                "other.txt"
            ]
        );
        assert_eq!(files[0].1, 3);
    }

    #[test]
    fn release_notes_template() {
        let root = crate::repo_root();
        let template = fs::read_to_string(root.join("installer").join("release-notes.md")).unwrap();
        for key in ["{{version}}", "{{date}}", "{{files}}"] {
            assert!(template.contains(key), "{key}");
        }
        let dist = temp_dir("notes");
        fs::write(dist.join(zip_name("9.8.7", Arch::X86)), b"").unwrap();
        fs::write(dist.join(setup_name("9.8.7", Arch::X64)), b"").unwrap();
        let table = files_table(&dist, "9.8.7");
        let _ = fs::remove_dir_all(&dist);
        assert_eq!(
            table,
            "| File | Package |\n|---|---|\n\
             | `Lorem-9.8.7-x64-setup.exe` | Setup, 64-bit Windows (x64) |\n\
             | `Lorem-9.8.7-x86-portable.zip` | Portable zip, 32-bit Windows (x86) |"
        );
        let notes = render_notes(&template, "9.8.7", "2026-12-13", &table);
        assert!(notes.starts_with("# Lorem 9.8.7\n"));
        assert!(notes.contains("2026-12-13"));
        assert!(notes.contains(&table));
        assert!(!notes.contains("{{"));
    }

    #[test]
    fn manifest_version_matches_cargo() {
        let root = crate::repo_root();
        assert_eq!(manifest_note(&root, lorem::build_info::VERSION), None);
        assert!(manifest_note(&root, "99.0.0").is_some());
    }
}

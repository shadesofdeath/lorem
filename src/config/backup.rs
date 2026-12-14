//! Backup and restore of the user data (Faz 37).
//!
//! File › Backup… writes one `.lorembackup` file: a ZIP archive of stored
//! entries ([`crate::util::zip`]) that any ZIP tool opens.
//! * `data/…`: the files of the data folder by their paths below it —
//!   `config.toml`, `state.toml`, `playlists\` (`playlists.toml` and the
//!   playlist files), `eq\` (equalizer presets), `positions.tsv` and any other
//!   file kept there;
//! * `data/library.db`: a consistent copy of the library made while it is in
//!   use (`VACUUM INTO`): ratings, play and skip counts, the listening
//!   history, added dates, lyrics offsets, radio favourites; its lyrics cache
//!   is emptied;
//! * `manifest.json`: format, app version, date, library schema version and
//!   every other entry with its size and CRC-32.
//!
//! Never in a backup: logs, caches (album art, waveforms, radio lists, AutoEQ,
//! the health center's results, and `cache\` under the data folder),
//! organizer journals, the live library files (`library.db` and its `-wal`,
//! `-shm`) and what backups and restores leave behind.
//!
//! Restore reads a backup whole first (every CRC-32, every name checked to stay
//! below the data folder, a newer format or library schema refused). Then:
//! * **Full restore** ([`stage_full`]): the backup is unpacked into
//!   `restore-pending.tmp\` in the data folder, its library brought to this
//!   version by the usual migrations, and the folder renamed `restore-pending\`
//!   once complete. Lorem then exits and starts again; at that start, before
//!   anything is read ([`apply_pending`]), each current file or folder is
//!   renamed with `.before-restore` added and the restored one put in its
//!   place, undoing every step if one fails.
//! * **Ratings and statistics only** ([`extract_library`]): the backup's
//!   library is unpacked to `restore-library.tmp` and merged into the open
//!   library by file path (`Db::merge_user_data`); nothing else changes.
//!
//! Files are written only to the chosen backup path and inside the data
//! folder.

use crate::build_info;
use crate::config::Paths;
use crate::i18n::{self, Lang};
use crate::library::db::backup as library_backup;
use crate::library::db::SCHEMA_VERSION;
use crate::sys::time::LocalTime;
use crate::util::zip::{DosTime, ZipError, ZipReader, ZipWriter};
use crate::{log_error, log_info, t};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The file name extension of backups.
pub const EXTENSION: &str = "lorembackup";
/// Version of the archive layout; a newer one is refused.
pub const FORMAT: u32 = 1;
pub const MANIFEST: &str = "manifest.json";
/// Entries below this folder are files of the data folder.
const DATA: &str = "data/";
const LIBRARY: &str = "library.db";
/// A complete full restore waiting for the next start.
pub const PENDING: &str = "restore-pending";
const PENDING_TMP: &str = "restore-pending.tmp";
/// Working folder of a backup (the library copy, the archive being written).
const WORK: &str = "backup.tmp";
/// The backup's library during Ratings and statistics only.
const STATS_TMP: &str = "restore-library.tmp";
/// Added to the names of the files a full restore replaced.
pub const KEPT: &str = ".before-restore";
const MANIFEST_MAX: u64 = 4 << 20;
/// Folder depth below the data folder.
const DEPTH_MAX: usize = 8;
const FILES_MAX: usize = 20_000;

/// What a full restore always replaces: the current one is kept aside even
/// when the backup has none (a backup made before there were presets leaves no
/// presets).
const KNOWN: &[&str] = &[
    "config.toml",
    "state.toml",
    "playlists",
    "eq",
    LIBRARY,
    "positions.tsv",
];
/// Files of the open library besides `library.db`: an old log must never meet
/// a restored database.
const LIBRARY_SIDE: &[&str] = &["library.db-wal", "library.db-shm", "library.db-journal"];
/// Top-level folders never backed up nor restored.
const SKIP_DIRS: &[&str] = &["logs", "cache", "organize", PENDING, PENDING_TMP, WORK];

/// `manifest.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub app: String,
    pub app_version: String,
    /// Local time of the backup, `YYYY-MM-DDTHH:MM:SS`.
    pub created: String,
    /// `PRAGMA user_version` of `data/library.db` (this Lorem's when there is
    /// no library).
    pub schema_version: i32,
    pub files: Vec<ManifestFile>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestFile {
    pub path: String,
    pub size: u64,
    pub crc32: u32,
}

/// Why a backup could not be made or used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackupError {
    /// A file could not be read or written (what, with the system's text).
    Io(String),
    /// The library could not be copied, prepared or merged.
    Library(String),
    /// Not a Lorem backup.
    NotBackup,
    /// Damaged or cut short (the detail, for the log).
    Damaged(String),
    /// Made by a newer Lorem: a newer archive format.
    NewerFormat(u32),
    /// Made by a newer Lorem: its library has this newer schema version.
    NewerSchema(i32),
    /// An entry that would land outside the data folder.
    UnsafeName(String),
    /// Ratings and statistics only, but the backup has no library.
    NoLibrary,
}

impl BackupError {
    /// The message in the interface language.
    pub fn message(&self) -> String {
        match self {
            BackupError::Io(e) => t!("backup.error_io", error = e),
            BackupError::Library(e) => t!("backup.error_library", error = e),
            BackupError::NotBackup => t!("backup.not_backup").to_string(),
            BackupError::Damaged(_) => t!("backup.damaged").to_string(),
            BackupError::NewerFormat(_) => t!("backup.newer_format").to_string(),
            BackupError::NewerSchema(v) => t!("backup.newer_schema", version = v),
            BackupError::UnsafeName(n) => t!("backup.unsafe_name", name = n),
            BackupError::NoLibrary => t!("backup.no_library").to_string(),
        }
    }
}

fn io_err(path: &Path, e: io::Error) -> BackupError {
    BackupError::Io(format!("{}: {e}", path.display()))
}

fn write_err(e: ZipError) -> BackupError {
    BackupError::Io(e.to_string())
}

/// `default_name`'s date in `Lorem-backup-YYYY-MM-DD.lorembackup`.
pub fn default_file_name(when: &LocalTime) -> String {
    format!(
        "Lorem-backup-{:04}-{:02}-{:02}.{EXTENSION}",
        when.year, when.month, when.day
    )
}

fn iso(when: &LocalTime) -> String {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        when.year, when.month, when.day, when.hour, when.minute, when.second
    )
}

/// `created` of a manifest as shown: `YYYY-MM-DD HH:MM`.
pub fn shown_date(created: &str) -> String {
    let s: String = created.chars().take(16).collect();
    s.replacen('T', " ", 1)
}

/// Whether `s` can be one part of a path below the data folder: not empty,
/// not `.` / `..`, no characters or device names Windows refuses.
fn safe_component(s: &str) -> bool {
    let bad = |c: char| {
        c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
    };
    let stem = s
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.as_bytes()[3].is_ascii_digit());
    !s.is_empty()
        && s.len() <= 255
        && s != "."
        && s != ".."
        && !s.ends_with('.')
        && !s.ends_with(' ')
        && !s.chars().any(bad)
        && !device
}

/// Whether a file of the data folder stays out of backups (`top`: directly in
/// it). Lower-case name.
fn skipped_file(top: bool, lower: &str) -> bool {
    (top && (lower == LIBRARY || LIBRARY_SIDE.contains(&lower)))
        || lower.ends_with(KEPT)
        || lower.ends_with(".tmp")
        || lower.ends_with(&format!(".{EXTENSION}"))
}

/// The path below the data folder of archive entry `name` (`data/…`); `None`
/// for anything else: other roots, empty, `.` or `..` parts, drives, device
/// names, names a backup never has.
pub fn entry_path(name: &str) -> Option<PathBuf> {
    let rest = name.strip_prefix(DATA)?;
    let parts: Vec<&str> = rest.split('/').collect();
    if parts.len() > DEPTH_MAX || !parts.iter().all(|p| safe_component(p)) {
        return None;
    }
    let top = parts[0].to_ascii_lowercase();
    let last = parts[parts.len() - 1].to_ascii_lowercase();
    if SKIP_DIRS.contains(&top.as_str()) && parts.len() > 1
        || skipped_file(parts.len() == 1, &last) && name != format!("{DATA}{LIBRARY}")
        || top.ends_with(KEPT)
    {
        return None;
    }
    Some(parts.iter().collect())
}

/// The files of the data folder that go into a backup, as (entry name, path),
/// sorted by name.
pub fn collect(paths: &Paths) -> Result<Vec<(String, PathBuf)>, BackupError> {
    let mut out = Vec::new();
    walk(&paths.data, "", 0, paths, &mut out)?;
    out.sort();
    Ok(out)
}

fn walk(
    dir: &Path,
    prefix: &str,
    depth: usize,
    paths: &Paths,
    out: &mut Vec<(String, PathBuf)>,
) -> Result<(), BackupError> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if depth > 0 => {
            log_error!("backup: skipping {}: {e}", dir.display());
            return Ok(());
        }
        Err(e) => return Err(io_err(dir, e)),
    };
    for entry in entries {
        let entry = entry.map_err(|e| io_err(dir, e))?;
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            log_error!("backup: skipping {} (not Unicode)", path.display());
            continue;
        };
        // Links and junctions are not followed.
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if !safe_component(&name) || meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            let skip = (depth == 0 && SKIP_DIRS.contains(&lower.as_str()))
                || path == paths.cache
                || lower.ends_with(KEPT)
                || lower.ends_with(".tmp")
                || depth + 2 > DEPTH_MAX;
            if !skip {
                walk(&path, &format!("{prefix}{name}/"), depth + 1, paths, out)?;
            }
        } else if meta.is_file() && !skipped_file(depth == 0, &lower) {
            if out.len() >= FILES_MAX {
                return Err(BackupError::Io(t!("backup.too_many", count = FILES_MAX)));
            }
            out.push((format!("{DATA}{prefix}{name}"), path));
        }
    }
    Ok(())
}

/// What [`create`] wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Created {
    pub path: PathBuf,
    /// Entries besides the manifest.
    pub files: usize,
    pub bytes: u64,
}

/// Writes a backup of the data folder of `paths` to `dest` (replacing it),
/// dated `when`. The archive is written in the data folder first and moved to
/// `dest` once complete, so a failure leaves an existing `dest` as it was.
/// Run this off the UI thread.
pub fn create(paths: &Paths, dest: &Path, when: &LocalTime) -> Result<Created, BackupError> {
    let work = paths.data.join(WORK);
    // The working folder is removed afterwards: never the destination.
    if dest.starts_with(&work) {
        return Err(io_err(dest, io::ErrorKind::InvalidInput.into()));
    }
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).map_err(|e| io_err(&work, e))?;
    let r = create_in(paths, &work, dest, when);
    if let Err(e) = fs::remove_dir_all(&work) {
        log_error!("backup: removing {}: {e}", work.display());
    }
    r
}

fn create_in(
    paths: &Paths,
    work: &Path,
    dest: &Path,
    when: &LocalTime,
) -> Result<Created, BackupError> {
    let files = collect(paths)?;
    let db = paths.library_db();
    let copy = work.join(LIBRARY);
    let schema = if db.is_file() {
        Some(library_backup::snapshot_file(&db, &copy).map_err(BackupError::Library)?)
    } else {
        None
    };
    let tmp = work.join("archive.tmp");
    let file = File::create(&tmp).map_err(|e| io_err(&tmp, e))?;
    let stamp = DosTime::new(
        when.year,
        when.month,
        when.day,
        when.hour,
        when.minute,
        when.second,
    );
    let mut zip = ZipWriter::new(BufWriter::new(file), stamp);
    let mut listed = Vec::new();
    let mut sources: Vec<(String, PathBuf)> = files;
    if schema.is_some() {
        sources.push((format!("{DATA}{LIBRARY}"), copy.clone()));
    }
    for (name, path) in &sources {
        let mut f = match File::open(path) {
            Ok(f) => f,
            // Removed since it was listed.
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(io_err(path, e)),
        };
        let (crc32, size) = zip.add(name, &mut f).map_err(write_err)?;
        listed.push(ManifestFile {
            path: name.clone(),
            size,
            crc32,
        });
    }
    let manifest = Manifest {
        format: FORMAT,
        app: build_info::NAME.to_string(),
        app_version: build_info::VERSION.to_string(),
        created: iso(when),
        schema_version: schema.unwrap_or(SCHEMA_VERSION),
        files: listed,
    };
    let json = serde_json::to_vec_pretty(&manifest).map_err(|e| BackupError::Io(e.to_string()))?;
    zip.add_bytes(MANIFEST, &json).map_err(write_err)?;
    let out = zip.finish().map_err(write_err)?;
    let file = out.into_inner().map_err(|e| io_err(&tmp, e.into_error()))?;
    file.sync_all().map_err(|e| io_err(&tmp, e))?;
    drop(file);
    let bytes = fs::metadata(&tmp).map_err(|e| io_err(&tmp, e))?.len();
    // Another drive: copied.
    if fs::rename(&tmp, dest).is_err() {
        fs::copy(&tmp, dest).map_err(|e| io_err(dest, e))?;
    }
    log_info!(
        "backup: {} files, {bytes} bytes to {}",
        manifest.files.len(),
        dest.display()
    );
    Ok(Created {
        path: dest.to_path_buf(),
        files: manifest.files.len(),
        bytes,
    })
}

/// What a backup holds, for the restore window.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Contents {
    /// `config.toml`.
    pub settings: bool,
    /// `state.toml`.
    pub state: bool,
    /// Playlist files (`playlists\*.m3u8`).
    pub playlists: usize,
    /// Equalizer presets (`eq\…`).
    pub eq_presets: usize,
    pub library: bool,
    /// Any other file.
    pub other: usize,
}

impl Contents {
    pub fn of(manifest: &Manifest) -> Contents {
        let mut c = Contents::default();
        for f in &manifest.files {
            let Some(rest) = f.path.strip_prefix(DATA) else {
                continue;
            };
            let lower = rest.to_ascii_lowercase();
            match lower.as_str() {
                "config.toml" => c.settings = true,
                "state.toml" => c.state = true,
                LIBRARY => c.library = true,
                _ if lower.starts_with("playlists/") && lower.ends_with(".m3u8") => {
                    c.playlists += 1;
                }
                // The index and its spare copy come with the playlists.
                _ if lower.starts_with("playlists/") => {}
                _ if lower.starts_with("eq/") => c.eq_presets += 1,
                _ => c.other += 1,
            }
        }
        c
    }

    /// One line per part, in `lang`.
    pub fn lines_in(&self, lang: Lang) -> Vec<String> {
        let counted = |key: &'static str, n: usize| {
            i18n::format(i18n::plural_in(lang, key, n as u64), &[("count", &n)])
        };
        let mut out = Vec::new();
        if self.settings {
            out.push(i18n::text_in(lang, "backup.part_settings").to_string());
        }
        if self.state {
            out.push(i18n::text_in(lang, "backup.part_state").to_string());
        }
        if self.playlists > 0 {
            out.push(counted("backup.part_playlists", self.playlists));
        }
        if self.eq_presets > 0 {
            out.push(counted("backup.part_presets", self.eq_presets));
        }
        if self.library {
            out.push(i18n::text_in(lang, "backup.part_library").to_string());
        }
        if self.other > 0 {
            out.push(counted("backup.part_other", self.other));
        }
        out
    }
}

/// A backup that was read and checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Backup {
    pub path: PathBuf,
    pub manifest: Manifest,
    pub contents: Contents,
}

fn read_err(e: ZipError) -> BackupError {
    match e {
        ZipError::Io(e) => BackupError::Io(e.to_string()),
        ZipError::NotZip => BackupError::NotBackup,
        e => BackupError::Damaged(e.to_string()),
    }
}

fn open_zip(path: &Path) -> Result<ZipReader<BufReader<File>>, BackupError> {
    let file = File::open(path).map_err(|e| io_err(path, e))?;
    match ZipReader::new(BufReader::new(file)) {
        Ok(z) => Ok(z),
        // A ZIP cut short has no end record: damaged, not "not a backup".
        Err(ZipError::NotZip) => {
            let mut head = [0u8; 4];
            let zip_start = File::open(path)
                .and_then(|mut f| f.read_exact(&mut head))
                .is_ok()
                && head == [0x50, 0x4B, 0x03, 0x04];
            Err(if zip_start {
                BackupError::Damaged("no end of central directory".into())
            } else {
                BackupError::NotBackup
            })
        }
        Err(e) => Err(read_err(e)),
    }
}

/// Reads and checks the backup at `path`: its manifest, that every entry
/// belongs below the data folder and matches the manifest, every CRC-32, and
/// that it was not made by a newer Lorem.
pub fn open(path: &Path) -> Result<Backup, BackupError> {
    let mut zip = open_zip(path)?;
    let i = zip.find(MANIFEST).ok_or(BackupError::NotBackup)?;
    let json = zip.read(i, MANIFEST_MAX).map_err(read_err)?;
    let manifest: Manifest = serde_json::from_slice(&json).map_err(|e| {
        log_error!("backup manifest: {e}");
        BackupError::NotBackup
    })?;
    if manifest.format == 0 {
        return Err(BackupError::NotBackup);
    }
    if manifest.format > FORMAT {
        return Err(BackupError::NewerFormat(manifest.format));
    }
    if manifest.schema_version > SCHEMA_VERSION {
        return Err(BackupError::NewerSchema(manifest.schema_version));
    }
    let mut seen = HashSet::new();
    for e in zip.entries() {
        if e.name == MANIFEST {
            continue;
        }
        if entry_path(&e.name).is_none() {
            return Err(BackupError::UnsafeName(e.name.clone()));
        }
        if !seen.insert(e.name.to_lowercase()) {
            return Err(BackupError::Damaged(format!("{} twice", e.name)));
        }
    }
    if seen.len() != manifest.files.len() {
        return Err(BackupError::Damaged(
            "entries differ from the manifest".into(),
        ));
    }
    for f in &manifest.files {
        let e = zip
            .find(&f.path)
            .map(|i| &zip.entries()[i])
            .ok_or_else(|| BackupError::Damaged(format!("{} missing", f.path)))?;
        if e.size != f.size || e.crc != f.crc32 {
            return Err(BackupError::Damaged(format!("{} differs", f.path)));
        }
    }
    zip.verify().map_err(read_err)?;
    let contents = Contents::of(&manifest);
    Ok(Backup {
        path: path.to_path_buf(),
        manifest,
        contents,
    })
}

/// Unpacks entry `i` of `zip` to `dest` (CRC-32 checked).
fn unpack(zip: &mut ZipReader<BufReader<File>>, i: usize, dest: &Path) -> Result<(), BackupError> {
    if let Some(dir) = dest.parent() {
        fs::create_dir_all(dir).map_err(|e| io_err(dir, e))?;
    }
    let file = File::create(dest).map_err(|e| io_err(dest, e))?;
    let mut out = BufWriter::new(file);
    zip.copy_to(i, &mut out).map_err(read_err)?;
    let file = out.into_inner().map_err(|e| io_err(dest, e.into_error()))?;
    file.sync_all().map_err(|e| io_err(dest, e))
}

/// Full restore, first half: the backup unpacked into `restore-pending\` of
/// the data folder, its library migrated, for [`apply_pending`] at the next
/// start. Nothing current is touched.
pub fn stage_full(paths: &Paths, backup: &Backup) -> Result<(), BackupError> {
    let tmp = paths.data.join(PENDING_TMP);
    let pending = paths.data.join(PENDING);
    let _ = fs::remove_dir_all(&tmp);
    let r = stage_into(&tmp, backup);
    if r.is_err() {
        let _ = fs::remove_dir_all(&tmp);
        return r;
    }
    let _ = fs::remove_dir_all(&pending);
    fs::rename(&tmp, &pending).map_err(|e| {
        let _ = fs::remove_dir_all(&tmp);
        io_err(&pending, e)
    })
}

fn stage_into(tmp: &Path, backup: &Backup) -> Result<(), BackupError> {
    fs::create_dir_all(tmp).map_err(|e| io_err(tmp, e))?;
    let mut zip = open_zip(&backup.path)?;
    let names: Vec<String> = zip.entries().iter().map(|e| e.name.clone()).collect();
    for (i, name) in names.iter().enumerate() {
        if name == MANIFEST {
            continue;
        }
        let rel = entry_path(name).ok_or_else(|| BackupError::UnsafeName(name.clone()))?;
        unpack(&mut zip, i, &tmp.join(rel))?;
    }
    let db = tmp.join(LIBRARY);
    if db.is_file() {
        match library_backup::file_schema_version(&db) {
            Ok(v) if v > SCHEMA_VERSION => return Err(BackupError::NewerSchema(v)),
            Ok(_) => {}
            Err(e) => return Err(BackupError::Library(e)),
        }
        let from = library_backup::prepare_restored(&db).map_err(BackupError::Library)?;
        if from < SCHEMA_VERSION {
            log_info!("restore: library migrated from version {from}");
        }
    }
    Ok(())
}

/// Ratings and statistics only: the backup's library unpacked to
/// `restore-library.tmp` in the data folder, for `Db::merge_user_data` (which
/// removes it). A newer schema is refused.
pub fn extract_library(paths: &Paths, backup: &Backup) -> Result<PathBuf, BackupError> {
    let mut zip = open_zip(&backup.path)?;
    let i = zip
        .find(&format!("{DATA}{LIBRARY}"))
        .ok_or(BackupError::NoLibrary)?;
    let dest = paths.data.join(STATS_TMP);
    let _ = fs::remove_file(&dest);
    let checked =
        unpack(&mut zip, i, &dest).and_then(|()| {
            match library_backup::file_schema_version(&dest) {
                Ok(v) if v > SCHEMA_VERSION => Err(BackupError::NewerSchema(v)),
                Ok(_) => Ok(()),
                Err(e) => Err(BackupError::Library(e)),
            }
        });
    match checked {
        Ok(()) => Ok(dest),
        Err(e) => {
            let _ = fs::remove_file(&dest);
            Err(e)
        }
    }
}

/// How the restore waiting at this start went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Applied {
    Restored,
    /// Undone; why (the system's text).
    Failed(String),
}

impl Applied {
    pub fn message(&self) -> String {
        match self {
            Applied::Restored => t!("backup.restored", suffix = KEPT),
            Applied::Failed(e) => t!("backup.restore_failed", error = e),
        }
    }
}

static OUTCOME: Mutex<Option<Applied>> = Mutex::new(None);

/// Keeps the result of [`apply_pending`] for the window ([`take_outcome`]).
pub fn set_outcome(a: Option<Applied>) {
    if let Ok(mut o) = OUTCOME.lock() {
        *o = a;
    }
}

pub fn take_outcome() -> Option<Applied> {
    OUTCOME.lock().ok().and_then(|mut o| o.take())
}

fn exists(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok()
}

fn remove_any(p: &Path) -> io::Result<()> {
    match fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(p),
        Ok(_) => fs::remove_file(p),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// Full restore, second half, at start-up before anything is read (and only
/// in the first instance): what a finished [`stage_full`] left replaces the
/// current files, which are kept with [`KEPT`] added to their names. A swap
/// that fails is undone and tried again a few times (the Lorem that just
/// exited may still be letting go of its files), then given up. Clears what
/// an interrupted backup or restore left. `None` when nothing waited.
pub fn apply_pending(paths: &Paths) -> Option<Applied> {
    apply_pending_tries(paths, 5, std::time::Duration::from_millis(300))
}

fn apply_pending_tries(paths: &Paths, tries: u32, wait: std::time::Duration) -> Option<Applied> {
    let data = &paths.data;
    for left in [WORK, PENDING_TMP] {
        let p = data.join(left);
        if p.exists() {
            let _ = fs::remove_dir_all(&p);
        }
    }
    let _ = fs::remove_file(data.join(STATS_TMP));
    let pending = data.join(PENDING);
    if !pending.is_dir() {
        return None;
    }
    let mut r = swap_in(data, &pending);
    for _ in 1..tries {
        if r.is_ok() {
            break;
        }
        std::thread::sleep(wait);
        r = swap_in(data, &pending);
    }
    if let Err(e) = fs::remove_dir_all(&pending) {
        log_error!("restore: removing {}: {e}", pending.display());
    }
    Some(match r {
        Ok(()) => {
            log_info!("restore: done");
            Applied::Restored
        }
        Err(e) => {
            log_error!("restore failed, undone: {e}");
            Applied::Failed(e)
        }
    })
}

enum Step {
    /// The current item renamed (from, to).
    Aside(PathBuf, PathBuf),
    /// The restored item moved in (from, to).
    Placed(PathBuf, PathBuf),
}

fn swap_in(data: &Path, pending: &Path) -> Result<(), String> {
    let mut names: Vec<String> = KNOWN
        .iter()
        .chain(LIBRARY_SIDE)
        .map(|s| s.to_string())
        .collect();
    let listing = fs::read_dir(pending).map_err(|e| format!("{}: {e}", pending.display()))?;
    for entry in listing.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        if !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            names.push(name);
        }
    }
    let mut done: Vec<Step> = Vec::new();
    for name in &names {
        let cur = data.join(name);
        let kept = data.join(format!("{name}{KEPT}"));
        let new = pending.join(name);
        let mut step = || -> io::Result<()> {
            if exists(&cur) {
                remove_any(&kept)?;
                fs::rename(&cur, &kept)?;
                done.push(Step::Aside(cur.clone(), kept.clone()));
            }
            if exists(&new) {
                fs::rename(&new, &cur)?;
                done.push(Step::Placed(new.clone(), cur.clone()));
            }
            Ok(())
        };
        if let Err(e) = step() {
            for s in done.iter().rev() {
                let (from, to) = match s {
                    Step::Aside(cur, kept) => (kept, cur),
                    Step::Placed(new, cur) => (cur, new),
                };
                if let Err(e) = fs::rename(from, to) {
                    log_error!("restore: undoing {}: {e}", from.display());
                }
            }
            return Err(format!("{name}: {e}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::db::Db;
    use crate::library::track::TrackInfo;
    use crate::util::zip::crc32;
    use std::io::Cursor;

    fn when() -> LocalTime {
        LocalTime {
            year: 2026,
            month: 12,
            day: 14,
            hour: 18,
            minute: 30,
            second: 15,
            millis: 0,
        }
    }

    /// A data folder (a test home) with a bit of everything.
    fn home(tag: &str) -> Paths {
        let dir = std::env::temp_dir().join(format!("lorem-backup-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let paths = Paths::for_dir(&dir);
        paths.ensure();
        fs::write(paths.config_file(), "[general]\ncheck_updates = false\n").unwrap();
        fs::write(paths.state_file(), "[window]\nmaximized = false\n").unwrap();
        fs::write(
            paths.playlists_dir().join("playlists.toml"),
            "version = 1\n",
        )
        .unwrap();
        fs::write(
            paths.playlists_dir().join("1.m3u8"),
            "#EXTM3U\nC:\\a.flac\n",
        )
        .unwrap();
        fs::write(paths.playlists_dir().join("2.m3u8"), "#EXTM3U\n").unwrap();
        fs::write(paths.eq_dir().join("Warm.toml"), "gains = [1.0]\n").unwrap();
        fs::write(paths.positions_file(), "C:\\book.m4b#0\t60000\n").unwrap();
        fs::create_dir_all(paths.data.join("notes")).unwrap();
        fs::write(paths.data.join("notes").join("mine.txt"), "keep me").unwrap();
        // Never backed up.
        fs::write(paths.logs_dir().join("lorem.log"), "log").unwrap();
        fs::create_dir_all(paths.art_cache_dir()).unwrap();
        fs::write(paths.art_cache_dir().join("x.jpg"), "art").unwrap();
        fs::create_dir_all(paths.organize_dir()).unwrap();
        fs::write(paths.organize_dir().join("run.tsv"), "j").unwrap();
        fs::write(paths.data.join("config.toml.tmp"), "half").unwrap();
        fs::write(paths.data.join("old.lorembackup"), "old").unwrap();
        let mut db = Db::open(&paths.library_db()).unwrap();
        db.upsert_tracks(
            &[TrackInfo {
                path: "C:\\Music\\One.flac".into(),
                title: "One".into(),
                size: 10,
                mtime: 1,
                added: 1_600_000_000,
                ..TrackInfo::default()
            }],
            true,
        )
        .unwrap();
        db.set_rating("C:\\Music\\One.flac#0", 5).unwrap();
        db.record_play("C:\\Music\\One.flac#0", 1_700_000_000)
            .unwrap();
        drop(db);
        paths
    }

    fn cleanup(paths: &Paths) {
        let _ = fs::remove_dir_all(&paths.data);
    }

    fn rating(path: &Path, key: &str) -> u8 {
        let db = Db::open(path).unwrap();
        db.stats_for(&[key.to_string()])
            .unwrap()
            .get(key)
            .map_or(0, |s| s.rating)
    }

    #[test]
    fn the_file_name_has_the_date() {
        assert_eq!(
            default_file_name(&when()),
            "Lorem-backup-2026-12-14.lorembackup"
        );
        assert_eq!(shown_date("2026-12-14T18:30:15"), "2026-12-14 18:30");
    }

    #[test]
    fn entry_names_stay_in_the_data_folder() {
        for good in [
            "data/config.toml",
            "data/playlists/1.m3u8",
            "data/library.db",
            "data/notes/sub dir/ünïcode.txt",
        ] {
            assert!(entry_path(good).is_some(), "{good}");
        }
        for bad in [
            "config.toml",
            "data/",
            "data//x",
            "data/../x",
            "data/a/../../x",
            "data/./x",
            "/data/x",
            "data/C:/x",
            "data/a\\..\\x",
            "data/con",
            "data/LPT1.txt",
            "data/x.",
            "data/x ",
            "data/a|b",
            "data/logs/lorem.log",
            "data/restore-pending/config.toml",
            "data/library.db-wal",
            "data/config.toml.before-restore",
            "data/x.tmp",
            "data/a/b/c/d/e/f/g/h/i.txt",
        ] {
            assert!(entry_path(bad).is_none(), "{bad}");
        }
    }

    /// A backup has the user files, a library copy and a manifest that
    /// describes them, and none of the logs, caches, journals or leftovers.
    #[test]
    fn a_backup_holds_the_user_files() {
        let paths = home("contents");
        let dest = paths.data.join("..").join(format!(
            "lorem-backup-out-{}.lorembackup",
            std::process::id()
        ));
        let made = create(&paths, &dest, &when()).unwrap();
        assert!(!paths.data.join(WORK).exists(), "working folder left");
        let b = open(&dest).unwrap();
        let names: Vec<&str> = b.manifest.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(
            names,
            [
                "data/config.toml",
                "data/eq/Warm.toml",
                "data/notes/mine.txt",
                "data/playlists/1.m3u8",
                "data/playlists/2.m3u8",
                "data/playlists/playlists.toml",
                "data/positions.tsv",
                "data/state.toml",
                "data/library.db",
            ]
        );
        assert_eq!(made.files, names.len());
        assert_eq!(b.manifest.format, FORMAT);
        assert_eq!(b.manifest.app, "Lorem");
        assert_eq!(b.manifest.app_version, build_info::VERSION);
        assert_eq!(b.manifest.created, "2026-12-14T18:30:15");
        assert_eq!(b.manifest.schema_version, SCHEMA_VERSION);
        assert_eq!(
            b.contents,
            Contents {
                settings: true,
                state: true,
                playlists: 2,
                eq_presets: 1,
                library: true,
                other: 2,
            }
        );
        // The bytes are the files'.
        let mut zip = open_zip(&dest).unwrap();
        let i = zip.find("data/notes/mine.txt").unwrap();
        assert_eq!(zip.read(i, 100).unwrap(), b"keep me");
        let f = &b.manifest.files[2];
        assert_eq!((f.size, f.crc32), (7, crc32(b"keep me")));
        // The library copy has the ratings and plays.
        let lib = paths.data.join("check.db");
        let i = zip.find("data/library.db").unwrap();
        fs::write(&lib, zip.read(i, u64::MAX).unwrap()).unwrap();
        assert_eq!(rating(&lib, "C:\\Music\\One.flac#0"), 5);
        let _ = fs::remove_file(&dest);
        cleanup(&paths);
    }

    #[test]
    fn a_home_without_a_library_is_backed_up() {
        let paths = home("nolib");
        fs::remove_file(paths.library_db()).unwrap();
        let dest = paths.data.join("x.lorembackup");
        create(&paths, &dest, &when()).unwrap();
        let b = open(&dest).unwrap();
        assert!(!b.contents.library);
        assert_eq!(b.manifest.schema_version, SCHEMA_VERSION);
        assert_eq!(extract_library(&paths, &b), Err(BackupError::NoLibrary));
        cleanup(&paths);
    }

    /// Writes an archive with these entries and a manifest describing them
    /// (`schema` as its library version).
    fn handmade(path: &Path, entries: &[(&str, &[u8])], schema: i32, format: u32) {
        let mut w = ZipWriter::new(Cursor::new(Vec::new()), DosTime::default());
        let mut files = Vec::new();
        for (name, data) in entries {
            let (crc32, size) = w.add_bytes(name, data).unwrap();
            files.push(ManifestFile {
                path: name.to_string(),
                size,
                crc32,
            });
        }
        let m = Manifest {
            format,
            app: "Lorem".into(),
            app_version: "9.9.9".into(),
            created: "2030-01-01T00:00:00".into(),
            schema_version: schema,
            files,
        };
        w.add_bytes(MANIFEST, &serde_json::to_vec(&m).unwrap())
            .unwrap();
        fs::write(path, w.finish().unwrap().into_inner()).unwrap();
    }

    #[test]
    fn newer_backups_are_refused() {
        let paths = home("newer");
        let f = paths.data.join("n.lorembackup");
        handmade(
            &f,
            &[("data/config.toml", b"x")],
            SCHEMA_VERSION + 1,
            FORMAT,
        );
        assert_eq!(open(&f), Err(BackupError::NewerSchema(SCHEMA_VERSION + 1)));
        handmade(
            &f,
            &[("data/config.toml", b"x")],
            SCHEMA_VERSION,
            FORMAT + 1,
        );
        assert_eq!(open(&f), Err(BackupError::NewerFormat(FORMAT + 1)));
        // A manifest that understates the library's version: the file itself
        // is checked before anything is replaced.
        let newer = paths.data.join("newer.db");
        drop(Db::open(&newer).unwrap());
        rusqlite::Connection::open(&newer)
            .unwrap()
            .execute_batch(&format!("PRAGMA user_version = {}", SCHEMA_VERSION + 1))
            .unwrap();
        let bytes = fs::read(&newer).unwrap();
        handmade(&f, &[("data/library.db", &bytes)], SCHEMA_VERSION, FORMAT);
        let b = open(&f).unwrap();
        assert_eq!(
            stage_full(&paths, &b),
            Err(BackupError::NewerSchema(SCHEMA_VERSION + 1))
        );
        assert!(!paths.data.join(PENDING).exists());
        assert!(!paths.data.join(PENDING_TMP).exists());
        assert_eq!(
            extract_library(&paths, &b),
            Err(BackupError::NewerSchema(SCHEMA_VERSION + 1))
        );
        assert!(!paths.data.join(STATS_TMP).exists());
        cleanup(&paths);
    }

    #[test]
    fn damaged_and_foreign_files_are_refused() {
        let paths = home("damaged");
        let dest = paths.data.join("good.lorembackup");
        create(&paths, &dest, &when()).unwrap();
        let good = fs::read(&dest).unwrap();
        let f = paths.data.join("bad.lorembackup");
        // Cut short anywhere.
        for cut in [
            10,
            good.len() / 3,
            good.len() / 2,
            good.len() - 30,
            good.len() - 1,
        ] {
            fs::write(&f, &good[..cut]).unwrap();
            assert!(
                matches!(open(&f), Err(BackupError::Damaged(_))),
                "cut at {cut}: {:?}",
                open(&f)
            );
        }
        // A flipped byte inside the first entry's data.
        let mut flipped = good.clone();
        let name_len = u16::from_le_bytes([good[26], good[27]]) as usize;
        flipped[30 + name_len] ^= 0x20;
        fs::write(&f, &flipped).unwrap();
        assert!(matches!(open(&f), Err(BackupError::Damaged(_))));
        // Not a ZIP, a ZIP without a manifest, a broken manifest.
        fs::write(&f, b"hello, not an archive").unwrap();
        assert_eq!(open(&f), Err(BackupError::NotBackup));
        let mut w = ZipWriter::new(Cursor::new(Vec::new()), DosTime::default());
        w.add_bytes("readme.txt", b"hi").unwrap();
        fs::write(&f, w.finish().unwrap().into_inner()).unwrap();
        assert_eq!(open(&f), Err(BackupError::NotBackup));
        let mut w = ZipWriter::new(Cursor::new(Vec::new()), DosTime::default());
        w.add_bytes(MANIFEST, b"{ not json").unwrap();
        fs::write(&f, w.finish().unwrap().into_inner()).unwrap();
        assert_eq!(open(&f), Err(BackupError::NotBackup));
        // An entry that would leave the data folder.
        handmade(&f, &[("data/../evil.txt", b"x")], SCHEMA_VERSION, FORMAT);
        assert_eq!(
            open(&f),
            Err(BackupError::UnsafeName("data/../evil.txt".into()))
        );
        // Entries the manifest does not list.
        let mut w = ZipWriter::new(Cursor::new(Vec::new()), DosTime::default());
        w.add_bytes("data/config.toml", b"x").unwrap();
        let m = Manifest {
            format: FORMAT,
            app: "Lorem".into(),
            app_version: "0".into(),
            created: String::new(),
            schema_version: 1,
            files: Vec::new(),
        };
        w.add_bytes(MANIFEST, &serde_json::to_vec(&m).unwrap())
            .unwrap();
        fs::write(&f, w.finish().unwrap().into_inner()).unwrap();
        assert!(matches!(open(&f), Err(BackupError::Damaged(_))));
        assert!(!paths.data.parent().unwrap().join("evil.txt").exists());
        cleanup(&paths);
    }

    /// Full restore on a test home: staged, then swapped in at the "next
    /// start"; the files of before are kept beside them, the library is the
    /// backup's (with its rating), files the backup lacks are moved aside.
    #[test]
    fn a_full_restore_replaces_and_keeps_the_files_of_before() {
        let paths = home("full");
        let dest = paths.data.join("b.lorembackup");
        create(&paths, &dest, &when()).unwrap();
        // Life goes on after the backup.
        fs::write(
            paths.config_file(),
            "[general]\ncheck_updates = false\n# changed\n",
        )
        .unwrap();
        fs::write(paths.playlists_dir().join("3.m3u8"), "#EXTM3U\n").unwrap();
        fs::remove_file(paths.eq_dir().join("Warm.toml")).unwrap();
        fs::write(paths.eq_dir().join("Cold.toml"), "gains = [0.0]\n").unwrap();
        fs::remove_file(paths.positions_file()).unwrap();
        {
            let db = Db::open(&paths.library_db()).unwrap();
            db.set_rating("C:\\Music\\One.flac#0", 1).unwrap();
        }
        // A log the closed library left (it must not meet the restored one).
        fs::write(paths.data.join("library.db-wal"), "stale log").unwrap();
        let b = open(&dest).unwrap();
        stage_full(&paths, &b).unwrap();
        assert!(paths.data.join(PENDING).is_dir());
        // Nothing current changed yet.
        assert!(fs::read_to_string(paths.config_file())
            .unwrap()
            .contains("# changed"));
        assert_eq!(apply_pending(&paths), Some(Applied::Restored));
        assert!(!paths.data.join(PENDING).exists());
        assert!(!fs::read_to_string(paths.config_file())
            .unwrap()
            .contains("# changed"));
        assert!(
            fs::read_to_string(paths.data.join("config.toml.before-restore"))
                .unwrap()
                .contains("# changed")
        );
        assert!(!paths.playlists_dir().join("3.m3u8").exists());
        assert!(paths
            .data
            .join("playlists.before-restore")
            .join("3.m3u8")
            .exists());
        assert!(paths.eq_dir().join("Warm.toml").exists());
        assert!(!paths.eq_dir().join("Cold.toml").exists());
        assert!(paths.positions_file().exists());
        assert!(!paths.data.join("library.db-wal").exists());
        assert!(paths.data.join("library.db-wal.before-restore").exists());
        assert_eq!(rating(&paths.library_db(), "C:\\Music\\One.flac#0"), 5);
        assert_eq!(
            rating(
                &paths.data.join("library.db.before-restore"),
                "C:\\Music\\One.flac#0"
            ),
            1
        );
        assert!(
            paths.logs_dir().join("lorem.log").exists(),
            "logs untouched"
        );
        // Nothing waits any more.
        assert_eq!(apply_pending(&paths), None);
        cleanup(&paths);
    }

    /// An older library in a backup is migrated while staged.
    #[test]
    fn an_older_library_is_migrated_on_restore() {
        let paths = home("older");
        let old = paths.data.join("old.db");
        {
            let db = Db::open(&old).unwrap();
            db.set_rating("C:\\x.flac#0", 3).unwrap();
        }
        {
            let conn = rusqlite::Connection::open(&old).unwrap();
            conn.execute_batch(
                "DROP TABLE plays; DROP TABLE play_keys; DROP TRIGGER IF EXISTS stats_key_au;
                 ALTER TABLE stats DROP COLUMN skip_count; ALTER TABLE stats DROP COLUMN last_skipped;
                 PRAGMA journal_mode = DELETE; PRAGMA user_version = 3;",
            )
            .unwrap();
        }
        let bytes = fs::read(&old).unwrap();
        let f = paths.data.join("o.lorembackup");
        handmade(&f, &[("data/library.db", &bytes)], 3, FORMAT);
        let b = open(&f).unwrap();
        stage_full(&paths, &b).unwrap();
        assert_eq!(apply_pending(&paths), Some(Applied::Restored));
        let db = Db::open(&paths.library_db()).unwrap();
        assert_eq!(db.schema_version().unwrap(), SCHEMA_VERSION);
        drop(db);
        assert_eq!(rating(&paths.library_db(), "C:\\x.flac#0"), 3);
        // The backup had no settings: the current ones were moved aside.
        assert!(!paths.config_file().exists());
        assert!(paths.data.join("config.toml.before-restore").exists());
        cleanup(&paths);
    }

    /// A swap that fails half way is undone: the files of before are back.
    #[test]
    fn a_failed_swap_is_undone() {
        let paths = home("undo");
        let dest = paths.data.join("b.lorembackup");
        create(&paths, &dest, &when()).unwrap();
        stage_full(&paths, &open(&dest).unwrap()).unwrap();
        fs::write(paths.config_file(), "mine").unwrap();
        // A file the swap cannot move: open without delete sharing.
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .read(true)
                .share_mode(1) // FILE_SHARE_READ only
                .open(paths.eq_dir().join("Warm.toml"))
                .unwrap()
        };
        let r = apply_pending_tries(&paths, 2, std::time::Duration::from_millis(10));
        drop(held);
        assert!(matches!(r, Some(Applied::Failed(_))), "{r:?}");
        assert_eq!(fs::read_to_string(paths.config_file()).unwrap(), "mine");
        assert!(!paths.data.join("config.toml.before-restore").exists());
        assert!(paths.playlists_dir().join("1.m3u8").exists());
        assert!(!paths.data.join(PENDING).exists(), "not tried again");
        cleanup(&paths);
    }

    #[test]
    fn leftovers_are_cleared_at_start() {
        let paths = home("left");
        for d in [WORK, PENDING_TMP] {
            fs::create_dir_all(paths.data.join(d)).unwrap();
            fs::write(paths.data.join(d).join("x"), "x").unwrap();
        }
        fs::write(paths.data.join(STATS_TMP), "x").unwrap();
        assert_eq!(apply_pending(&paths), None);
        assert!(!paths.data.join(WORK).exists());
        assert!(!paths.data.join(PENDING_TMP).exists());
        assert!(!paths.data.join(STATS_TMP).exists());
        cleanup(&paths);
    }

    /// Ratings and statistics only, end to end on a test home: the backup's
    /// library is unpacked into the data folder and merged by path.
    #[test]
    fn ratings_and_statistics_only_merge_into_the_library() {
        let paths = home("stats");
        let dest = paths.data.join("b.lorembackup");
        create(&paths, &dest, &when()).unwrap();
        // A new library where the same file is spelt otherwise.
        fs::remove_file(paths.library_db()).unwrap();
        let mut db = Db::open(&paths.library_db()).unwrap();
        db.upsert_tracks(
            &[TrackInfo {
                path: "c:\\music\\one.FLAC".into(),
                size: 10,
                mtime: 1,
                ..TrackInfo::default()
            }],
            true,
        )
        .unwrap();
        let b = open(&dest).unwrap();
        let tmp = extract_library(&paths, &b).unwrap();
        assert!(tmp.starts_with(&paths.data));
        let report = db.merge_user_data(&tmp).unwrap();
        assert_eq!(report.matched, 1);
        let st = db
            .stats_for(&["c:\\music\\one.FLAC#0".to_string()])
            .unwrap();
        let st = st.get("c:\\music\\one.FLAC#0").unwrap();
        assert_eq!((st.rating, st.play_count), (5, 1));
        drop(db);
        // The other files did not change.
        assert!(!paths.data.join("config.toml.before-restore").exists());
        cleanup(&paths);
    }

    #[test]
    fn errors_have_texts_in_both_languages() {
        let all = [
            BackupError::Io("x".into()),
            BackupError::Library("x".into()),
            BackupError::NotBackup,
            BackupError::Damaged("x".into()),
            BackupError::NewerFormat(2),
            BackupError::NewerSchema(9),
            BackupError::UnsafeName("data/../x".into()),
            BackupError::NoLibrary,
        ];
        for e in &all {
            let m = e.message();
            assert!(!m.is_empty() && !m.starts_with("backup."), "{m}");
            assert!(!m.contains('{'), "{m}");
        }
        assert!(BackupError::NewerSchema(9).message().contains('9'));
        assert!(Applied::Restored.message().contains(KEPT));
        assert!(Applied::Failed("disk full".into())
            .message()
            .contains("disk full"));
    }
}

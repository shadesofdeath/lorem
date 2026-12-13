//! File organizer (Faz 22): moves, copies or renames library files to the paths a
//! title format template gives ([`super::naming`]), with their side files, a dry-run
//! plan and an undo journal.
//!
//! # Steps
//!
//! 1. [`plan`] reads the disk and changes nothing. Library tracks become one [`Op`]
//!    per distinct file (the tracks of a CUE image share one), plus the files that
//!    go with it:
//!    * side files ([`Role::Side`]): same-stem `.lrc` / `.txt` lyrics, a WavPack
//!      correction file (`.wvc`) and a CUE sheet that describes only that file; they
//!      take the audio file's new stem;
//!    * CUE sheets describing several files of the plan ([`Role::Sheet`]): they keep
//!      their name and follow when all of their files go to one folder;
//!    * folder files ([`Role::Folder`]): pictures, logs, info and checksum files, PDF
//!      booklets, `.m3u` / `.m3u8` playlists and stray sheets of a folder, moved along
//!      when every audio file of that folder goes to the same destination folder.
//!
//!    A sheet's `FILE` lines and a playlist's entries are rewritten when the files they
//!    name get new names or places ([`Rewrite`]). Problems are data, for the caller to
//!    show in its language: [`Skip`] (why an op does not run), [`Note`] (numbered,
//!    overwrites, case-only), [`Unplaced`] (tracks without an op) and [`Left`] (files
//!    that stay behind).
//! 2. [`execute`] runs the ready ops in [`Plan::order`] with cancellation and progress
//!    ([`Event`]), writing an undo journal first and while it runs. Same volume:
//!    rename; other volume: copy to a temporary name, verify the size, rename into
//!    place, then delete the source. Nothing is ever replaced by accident: a name is
//!    taken with an exclusive create before the rename that fills it, so a file that
//!    appeared after planning is never overwritten ([`Failure::Occupied`]). Replacing
//!    ([`Existing::Overwrite`]) first renames the old file aside (kept until
//!    [`settle`]). Case-only renames go through a temporary name; swaps and cycles of
//!    names park one source under a temporary name first. Source folders left empty
//!    can be removed.
//! 3. [`undo`] reads the journal and puts everything back that it can, reporting the
//!    rest ([`UndoProblem`]); it also completes the rollback of a run that was
//!    interrupted (crash, power loss). [`settle`] keeps what a run did instead, and
//!    [`journals`] lists the journals of a folder (for example at startup).
//!
//! # Library integration
//!
//! [`Report::steps`] lists the audio files' renames (Move and Rename modes) as a
//! sequence that is safe to apply in order (chains from their free end, swaps and
//! cycles through a temporary name), for [`crate::library::db::Db::rename_files`]:
//! rows and play statistics follow the files. Apply them exactly once, then call
//! [`library_updated`] so that [`undo`] knows to return the way back
//! ([`UndoReport::steps`]) and [`settle`] that nothing is owed. [`Report::moved`]
//! (old path → final path) is for open playlists and the play queue ([`Renames`]
//! looks paths up as Windows compares them).
//!
//! Every function blocks on file I/O: call them on a worker thread. A [`Plan`] and the
//! reports are plain data (`Send`).

mod exec;
mod journal;
mod plan;
mod text;

use std::collections::HashMap;
use std::path::PathBuf;

pub use exec::execute;
pub use journal::{
    journals, library_updated, read_journal, settle, undo, JournalError, JournalInfo, RunState,
    UndoProblem, UndoReport,
};
pub use plan::plan;

/// Longest destination path, in UTF-16 units without the terminating NUL (`MAX_PATH`
/// is 260 with it): longer paths are skipped ([`Skip::TooLong`]), since Explorer and
/// most programs cannot open them.
pub const MAX_PATH_UNITS: usize = 259;
/// Longest file or folder name, in UTF-16 units (NTFS).
pub const MAX_NAME_UNITS: usize = 255;
/// Extensions (lower case) of same-stem files that go with an audio file and take its
/// new stem. CUE sheets describing only that file go along the same way.
pub const SIDE_EXTENSIONS: &[&str] = &["lrc", "txt", "wvc"];
/// Extensions (lower case) of folder files: moved along when every audio file of
/// their folder goes to the same destination folder.
pub const FOLDER_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "bmp", "webp", "tif", "tiff", "log", "txt", "nfo", "pdf", "md5",
    "sfv", "ffp", "accurip", "m3u", "m3u8", "cue",
];
/// Start of the names of temporary files and backups the organizer creates.
pub const TEMP_PREFIX: &str = "~lorem-";

/// How files reach their new paths.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Into the root folder: renamed on the same volume, else copied and deleted.
    #[default]
    Move,
    /// Into the root folder; the sources stay.
    Copy,
    /// In place: every file keeps its folder and takes only the file name of the
    /// template's last component.
    Rename,
}

/// What happens when a destination exists and is not part of the plan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Existing {
    /// The file (with its side files) stays where it is ([`Skip::Exists`]).
    #[default]
    Skip,
    /// The existing file is replaced ([`Note::Overwrites`]); it is renamed aside until
    /// [`settle`], so [`undo`] can bring it back. A file of the plan is never replaced.
    Overwrite,
    /// The new file is numbered instead: `name (2).ext` ([`Note::KeptBoth`]).
    KeepBoth,
}

/// What [`plan`] does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Options {
    pub mode: Mode,
    /// Destination folder of [`Mode::Move`] and [`Mode::Copy`] (absolute); unused by
    /// [`Mode::Rename`].
    pub root: PathBuf,
    /// Title format template ([`super::naming::relative_path`]).
    pub template: String,
    pub existing: Existing,
    /// Side files and CUE sheets go along.
    pub side_files: bool,
    /// Folder files go along.
    pub folder_files: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            mode: Mode::Move,
            root: PathBuf::new(),
            template: super::naming::DEFAULT_TEMPLATE.to_owned(),
            existing: Existing::Skip,
            side_files: true,
            folder_files: true,
        }
    }
}

/// Why [`plan`] could not start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlanError {
    /// [`Mode::Move`] and [`Mode::Copy`] need an absolute root folder.
    NoRoot,
}

/// What an [`Op`] moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Role {
    /// A library file: one op per distinct file (a CUE image's tracks share one).
    Audio,
    /// A file named after one audio file (see [`SIDE_EXTENSIONS`]); takes its new stem.
    Side,
    /// A CUE sheet describing several audio files of the plan; keeps its name.
    Sheet,
    /// A folder file (see [`FOLDER_EXTENSIONS`]); keeps its name.
    Folder,
}

/// Content rewritten on the way ([`Op::refs`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Rewrite {
    /// A CUE sheet: `FILE` lines naming moved files get their new names. A sheet that
    /// was neither UTF-8 nor UTF-16 (ANSI) is written back as UTF-8 with a BOM.
    Cue,
    /// An M3U playlist: entries naming moved files get their new paths (relative
    /// entries stay relative to the playlist's new folder).
    Playlist,
}

/// Why an op does not run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Skip {
    /// Already at its destination.
    InPlace,
    /// The destination exists and the policy is [`Existing::Skip`] (or no free
    /// numbered name was left).
    Exists,
    /// The destination path is longer than [`MAX_PATH_UNITS`] or a name longer than
    /// [`MAX_NAME_UNITS`].
    TooLong,
    /// A folder on the destination path is a file (on disk or of this plan), or the
    /// destination is a folder (on disk or a folder this plan fills).
    Blocked,
    /// A CUE sheet splitting this image cannot go along (it also names files that stay
    /// or go to another folder).
    SheetStays,
    /// The audio file this file goes with does not move.
    OwnerStays,
}

/// Something worth showing about a ready op.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Note {
    /// Other files of the plan (or files of it that stay) wanted the same destination:
    /// this one is numbered.
    Numbered,
    /// The destination existed: numbered instead ([`Existing::KeepBoth`]).
    KeptBoth,
    /// The destination exists and is replaced ([`Existing::Overwrite`]).
    Overwrites,
    /// Only the case of the name changes (two renames through a temporary name).
    CaseOnly,
}

/// One file of a [`Plan`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Op {
    pub role: Role,
    pub from: PathBuf,
    pub to: PathBuf,
    /// Size of the source when planned.
    pub size: u64,
    /// Why it does not run; `None` = ready.
    pub skip: Option<Skip>,
    pub notes: Vec<Note>,
    /// Indices of the audio ops it waits for: a side file's audio file, a sheet's
    /// images, a folder file's audio files. It does not run when one of them failed.
    pub owners: Vec<usize>,
    /// Indices of the planned tracks it carries (audio ops).
    pub tracks: Vec<usize>,
    pub rewrite: Option<Rewrite>,
    /// (reference as written, replacement) of a rewritten file: `FILE` names of a
    /// sheet, entry lines of a playlist.
    pub refs: Vec<(String, String)>,
    /// Its source is first renamed aside (a swap or a cycle of names).
    pub park: bool,
}

impl Op {
    pub fn ready(&self) -> bool {
        self.skip.is_none()
    }

    pub fn has(&self, note: Note) -> bool {
        self.notes.contains(&note)
    }
}

/// Why a planned track got no op.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Unplaced {
    /// A stream, an empty or a relative path.
    NotAFile,
    /// The file is not on disk.
    Missing,
    /// The template gave no usable name.
    EmptyName,
}

/// Why a file that would normally go along stays behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Left {
    /// A CUE sheet naming files that stay or go to different folders.
    SheetSplit,
    /// A folder file whose folder's audio files do not all go to one folder.
    FolderSplit,
}

/// What [`plan`] found: what [`execute`] would do.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub mode: Mode,
    /// The root folder ([`Mode::Move`], [`Mode::Copy`]).
    pub root: PathBuf,
    /// Every op, ready or not: each audio file followed by its side files, then the
    /// sheets, then the folder files.
    pub ops: Vec<Op>,
    /// The ready ops in execution order (a file whose destination another file
    /// vacates comes after it; side files, sheets and folder files after their audio
    /// files).
    pub order: Vec<usize>,
    /// (track index, reason) of planned tracks without an op.
    pub unplaced: Vec<(usize, Unplaced)>,
    /// Files that stay behind although they would normally go along.
    pub left: Vec<(PathBuf, Left)>,
}

impl Plan {
    /// Ops that will run.
    pub fn ready(&self) -> usize {
        self.ops.iter().filter(|o| o.ready()).count()
    }

    /// Bytes of the ops that will run.
    pub fn bytes(&self) -> u64 {
        self.ops.iter().filter(|o| o.ready()).map(|o| o.size).sum()
    }

    /// (old path, new path) of the audio files that will move or be copied.
    pub fn moves(&self) -> Vec<(String, String)> {
        self.ops
            .iter()
            .filter(|o| o.ready() && o.role == Role::Audio)
            .map(|o| (path_text(&o.from), path_text(&o.to)))
            .collect()
    }
}

/// What [`execute`] does besides the ops.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExecOptions {
    /// Remove source folders left empty ([`Mode::Move`]): folders that held nothing
    /// but moved files, and then their parents left empty, up to the protected ones.
    pub remove_empty_folders: bool,
    /// Folders never removed besides the root, the destination folders and their
    /// parents (the library folders, say).
    pub keep: Vec<PathBuf>,
}

/// Progress of [`execute`] and [`undo`], reported on their thread.
#[derive(Debug)]
pub enum Event<'a> {
    /// Op `op` is about to run (an index of [`Plan::ops`]; for [`undo`] the op's
    /// number in the journal, the same index).
    Started { op: usize },
    /// Bytes done of the whole run (a rename counts its file's size at once).
    Bytes { done: u64, total: u64 },
    /// Op `op` finished.
    Finished { op: usize, outcome: &'a Outcome },
}

/// What became of an op in [`execute`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Not reached (cancelled before, or the run stopped).
    NotRun,
    Done,
    /// Skipped by the plan.
    Skipped(Skip),
    Failed(Failure),
}

/// Why an op failed. A failed op leaves its file where it was.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The source is gone (or is no longer a file).
    SourceMissing,
    /// The destination is taken: it appeared after planning, or the file that was to
    /// vacate it did not move. Nothing is replaced.
    Occupied,
    /// The copy's size differs from the source's; the copy was deleted.
    SizeMismatch,
    /// An audio file it goes with failed or did not run.
    OwnerFailed,
    /// Cancelled while copying; the partial copy was deleted.
    Cancelled,
    /// A file system call failed.
    Io(IoFailure),
}

/// A failed file system call, as data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IoFailure {
    pub action: Action,
    pub kind: std::io::ErrorKind,
    /// The Windows error code, when there is one.
    pub code: Option<i32>,
}

impl IoFailure {
    pub fn new(action: Action, e: &std::io::Error) -> IoFailure {
        IoFailure {
            action,
            kind: e.kind(),
            code: e.raw_os_error(),
        }
    }
}

/// The file system call of an [`IoFailure`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    CreateFolder,
    Rename,
    Read,
    Write,
    Delete,
    /// Writing or reading the undo journal.
    Journal,
}

/// What [`execute`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// The undo journal (for [`undo`], [`settle`], [`library_updated`]); empty when no
    /// op began (nothing to undo, no journal kept).
    pub journal: PathBuf,
    /// One per op of [`Plan::ops`].
    pub outcomes: Vec<Outcome>,
    /// (old path, new path) of every audio file done: moved, renamed or (copy mode)
    /// copied.
    pub moved: Vec<(String, String)>,
    /// The audio files' renames ([`Mode::Move`] and [`Mode::Rename`]) as steps safe to
    /// apply in this order (a swap goes through a temporary name): for
    /// [`crate::library::db::Db::rename_files`], applied once.
    pub steps: Vec<(String, String)>,
    /// Source folders removed because the run left them empty.
    pub removed_folders: Vec<PathBuf>,
    /// (old path, temporary path) of files parked to break a cycle of names whose op
    /// failed and whose old name was taken meanwhile: they wait under the temporary
    /// name ([`undo`] puts them back). Audio files among them are in
    /// [`Report::moved`] and [`Report::steps`] too.
    pub stranded: Vec<(PathBuf, PathBuf)>,
    pub cancelled: bool,
    /// The journal could not be written: the run stopped there (ops after it did not
    /// run).
    pub journal_failure: Option<IoFailure>,
    /// Bytes of the ops done.
    pub bytes: u64,
}

impl Report {
    /// Ops done.
    pub fn done(&self) -> usize {
        self.outcomes
            .iter()
            .filter(|o| matches!(o, Outcome::Done))
            .count()
    }

    /// (op index, failure) of the failed ops.
    pub fn failures(&self) -> Vec<(usize, Failure)> {
        self.outcomes
            .iter()
            .enumerate()
            .filter_map(|(i, o)| match o {
                Outcome::Failed(f) => Some((i, *f)),
                _ => None,
            })
            .collect()
    }
}

/// Old → new paths of moved files ([`Report::moved`]), looked up as Windows compares
/// paths ([`fs_key`]): for open playlists and the play queue.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Renames(HashMap<String, String>);

impl Renames {
    pub fn new(moved: &[(String, String)]) -> Renames {
        Renames(
            moved
                .iter()
                .map(|(old, new)| (fs_key(old), new.clone()))
                .collect(),
        )
    }

    /// The new path of `path`, if it moved.
    pub fn get(&self, path: &str) -> Option<&str> {
        self.0.get(&fs_key(path)).map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Key of a path as NTFS compares names: `/` and `\` alike, and letters folded one
/// UTF-16 unit at a time to the upper case whose lower case gives them back. That is
/// what this file system does (checked): `i`/`I`, `ş`/`Ş`, `σ`/`Σ` match, while the
/// Turkish `ı` and `İ`, `ß`, `ς`, the Kelvin sign and letters outside the BMP match
/// nothing else. Unlike [`super::naming::path_key`] it does not fold `ς` with `σ` nor
/// the Kelvin sign with `k`.
pub fn fs_key(path: &str) -> String {
    path.chars()
        .map(|c| match c {
            '/' => '\\',
            c => upper_unit(c),
        })
        .collect()
}

/// `c` folded as [`fs_key`] does.
fn upper_unit(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_uppercase();
    }
    if u32::from(c) > 0xFFFF {
        return c;
    }
    let mut up = c.to_uppercase();
    let (Some(u), None) = (up.next(), up.next()) else {
        return c;
    };
    if u == c || u32::from(u) > 0xFFFF {
        return c;
    }
    let mut low = u.to_lowercase();
    match (low.next(), low.next()) {
        (Some(l), None) if l == c => u,
        _ => c,
    }
}

/// A path as library text (the planner only builds paths from Unicode text).
fn path_text(p: &std::path::Path) -> String {
    p.to_string_lossy().into_owned()
}

/// [`fs_key`] of a path.
fn key_of(p: &std::path::Path) -> String {
    fs_key(&p.to_string_lossy())
}

/// The lower-case extension of a path (`""` without one).
fn ext_lower(p: &std::path::Path) -> String {
    p.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_fold_like_ntfs() {
        assert_eq!(fs_key("C:/Music/abc"), fs_key(r"c:\MUSIC\ABC"));
        assert_eq!(fs_key("şarkı"), "ŞARKı");
        // Turkish dotted and dotless i stay apart from i / I.
        assert_ne!(fs_key("ı"), fs_key("I"));
        assert_ne!(fs_key("İ"), fs_key("i"));
        assert_eq!(fs_key("i"), fs_key("I"));
        assert_eq!(fs_key("ğüşöç"), fs_key("ĞÜŞÖÇ"));
        // Final sigma, sharp s, the Kelvin sign: their own keys.
        assert_eq!(fs_key("σ"), fs_key("Σ"));
        assert_ne!(fs_key("ς"), fs_key("Σ"));
        assert_ne!(fs_key("ß"), fs_key("SS"));
        assert_ne!(fs_key("\u{212a}"), fs_key("k"));
        // Outside the BMP nothing folds.
        assert_ne!(fs_key("\u{10428}"), fs_key("\u{10400}"));
    }

    #[test]
    fn renames_look_paths_up_case_insensitively() {
        let r = Renames::new(&[(r"C:\M\Şarkı.flac".into(), r"D:\N\a.flac".into())]);
        assert_eq!(r.get("c:/m/şARKı.FLAC"), Some(r"D:\N\a.flac"));
        assert_eq!(r.get(r"C:\M\ŞARKI.flac"), None);
        assert_eq!(r.len(), 1);
    }
}

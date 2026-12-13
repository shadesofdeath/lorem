//! The undo journal of [`super::execute`]: a UTF-8 text file in a folder the caller
//! chooses, one record per line, fields separated by tabs (`%`, tabs, line breaks and
//! other control characters percent-escaped). The header lists the ops to run; the
//! progress records that follow are written before the change they announce where
//! recovery needs them (`begin`, `park`, `backup`, `temp`, `orig`, `placing`,
//! `mkdir`, `rmdir`), after it otherwise (`→` stands for a tab):
//!
//! ```text
//! lorem-organize→1
//! run→1a2b3c4d
//! mode→move
//! started→1765700000
//! op→0→a→-→5120000→C:\In\01.flac→D:\Out\A\01 X.flac
//! ready
//! begin→0→5120000
//! mkdir→D:\Out\A
//! done→0
//! end→completed
//! ```
//!
//! The file is synced when the header is complete, before a source whose content
//! only the journal keeps (`orig`) is deleted, at the end, and otherwise at most once
//! a second. Records lost to a crash are made up for by the disk: a source that is
//! gone while its destination holds a file of its size was moved.

use super::exec::{crosses_devices, remove_forced, rename_new, run_id, write_new, Place, Temps};
use super::plan::{order, Move};
use super::{
    fs_key, key_of, path_text, Action, Event, Failure, IoFailure, Mode, Note, Outcome, Plan, Role,
    TEMP_PREFIX,
};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAGIC: &str = "lorem-organize";
const VERSION: u32 = 1;
/// Longest time records may wait for a sync.
const SYNC_EVERY: Duration = Duration::from_secs(1);
/// Copies whose times differ by less than this are unchanged (FAT keeps 2 s).
const TIME_SLACK: Duration = Duration::from_secs(2);

/// Why a journal could not be used.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JournalError {
    /// It could not be created, read or appended to.
    Io(IoFailure),
    /// Not an organizer journal.
    NotAJournal,
    /// Written by a newer version of the organizer.
    Version(u32),
}

/// Where a journalled run stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RunState {
    /// It stopped without finishing (crash, power loss, journal failure): [`undo`]
    /// rolls it back, [`settle`] keeps what it did.
    Interrupted,
    Completed,
    Cancelled,
    /// An [`undo`] put some ops back but not all (see its problems).
    PartlyUndone,
}

/// A journal at a glance ([`read_journal`], [`journals`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalInfo {
    pub path: PathBuf,
    pub mode: Mode,
    pub state: RunState,
    /// Unix time the run started.
    pub started: i64,
    /// Ops journalled (the ready ops of the plan).
    pub ops: usize,
    /// Ops done.
    pub done: usize,
    /// [`library_updated`] was called.
    pub library_updated: bool,
}

/// Why [`undo`] or [`settle`] could not put a file where it belongs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UndoProblem {
    /// The file is no longer where the run put it.
    Missing,
    /// The name it goes back to is taken.
    Occupied,
    /// A copy changed since the run; it was kept.
    Changed,
    /// The file the run replaced is gone (its backup was deleted by [`settle`]).
    BackupMissing,
    Io(IoFailure),
}

/// What [`undo`] or [`settle`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UndoReport {
    /// Ops put back.
    pub restored: usize,
    /// Renames for [`crate::library::db::Db::rename_files`], in order: [`undo`] gives
    /// the way back when the run's own steps were applied ([`library_updated`]);
    /// [`settle`] gives the run's steps when they were not. Apply them once.
    pub steps: Vec<(String, String)>,
    /// (old path, new path) of the audio files that moved, for open playlists and the
    /// play queue ([`super::Renames`]).
    pub moved: Vec<(String, String)>,
    /// (path, problem) of the files that could not be handled.
    pub problems: Vec<(PathBuf, UndoProblem)>,
    pub cancelled: bool,
}

fn io_err(e: io::Error) -> JournalError {
    JournalError::Io(IoFailure::new(Action::Journal, &e))
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

fn mode_name(mode: Mode) -> &'static str {
    match mode {
        Mode::Move => "move",
        Mode::Copy => "copy",
        Mode::Rename => "rename",
    }
}

fn role_code(role: Role) -> &'static str {
    match role {
        Role::Audio => "a",
        Role::Side => "s",
        Role::Sheet => "h",
        Role::Folder => "f",
    }
}

// ---- writing ------------------------------------------------------------------------

/// Appends records to a journal.
pub(super) struct Writer {
    file: File,
    path: PathBuf,
    last_sync: Instant,
    dirty: bool,
}

impl Writer {
    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn record(&mut self, fields: &[&str]) -> io::Result<()> {
        let mut line = String::with_capacity(64);
        for (n, f) in fields.iter().enumerate() {
            if n > 0 {
                line.push('\t');
            }
            escape_into(&mut line, f);
        }
        line.push('\n');
        self.file.write_all(line.as_bytes())?;
        self.dirty = true;
        if self.last_sync.elapsed() >= SYNC_EVERY {
            self.sync()?;
        }
        Ok(())
    }

    pub fn sync(&mut self) -> io::Result<()> {
        if self.dirty {
            self.file.sync_data()?;
            self.dirty = false;
        }
        self.last_sync = Instant::now();
        Ok(())
    }

    fn append(j: &Journal) -> Result<Writer, JournalError> {
        let mut file = OpenOptions::new()
            .append(true)
            .open(&j.path)
            .map_err(io_err)?;
        if !j.tail_ok {
            // A record cut short by a crash ends here.
            file.write_all(b"\n").map_err(io_err)?;
        }
        Ok(Writer {
            file,
            path: j.path.clone(),
            last_sync: Instant::now(),
            dirty: false,
        })
    }
}

/// Creates the journal of a run of `plan` (header synced).
pub(super) fn create(dir: &Path, plan: &Plan, tag: &str) -> Result<Writer, JournalError> {
    fs::create_dir_all(dir).map_err(io_err)?;
    let started = unix_now();
    let path = dir.join(format!("organize-{started}-{tag}.txt"));
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(io_err)?;
    let mut w = Writer {
        file,
        path,
        last_sync: Instant::now(),
        dirty: false,
    };
    if let Err(e) = write_header(&mut w, plan, tag, started) {
        let path = w.path.clone();
        drop(w);
        let _ = fs::remove_file(path);
        return Err(io_err(e));
    }
    Ok(w)
}

fn write_header(w: &mut Writer, plan: &Plan, tag: &str, started: i64) -> io::Result<()> {
    w.record(&[MAGIC, &VERSION.to_string()])?;
    w.record(&["run", tag])?;
    w.record(&["mode", mode_name(plan.mode)])?;
    w.record(&["started", &started.to_string()])?;
    for &i in &plan.order {
        let Some(op) = plan.ops.get(i).filter(|o| o.ready()) else {
            continue;
        };
        let mut flags = String::new();
        if op.rewrite.is_some() && !op.refs.is_empty() {
            flags.push('r');
        }
        if op.has(Note::Overwrites) {
            flags.push('o');
        }
        if flags.is_empty() {
            flags.push('-');
        }
        w.record(&[
            "op",
            &i.to_string(),
            role_code(op.role),
            &flags,
            &op.size.to_string(),
            &path_text(&op.from),
            &path_text(&op.to),
        ])?;
    }
    w.record(&["ready"])?;
    w.sync()
}

fn escape_into(out: &mut String, s: &str) {
    for c in s.chars() {
        if c == '%' || c.is_control() {
            let mut buf = [0u8; 4];
            for b in c.encode_utf8(&mut buf).bytes() {
                let _ = write!(out, "%{b:02X}");
            }
        } else {
            out.push(c);
        }
    }
}

fn unescape(s: &str) -> String {
    if !s.contains('%') {
        return s.to_owned();
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        let byte = (b == b'%')
            .then(|| bytes.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match byte {
            Some(v) => {
                out.push(v);
                i += 3;
            }
            None => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Lower-case hex of `bytes`.
pub(super) fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| s.get(i..i + 2).and_then(|h| u8::from_str_radix(h, 16).ok()))
        .collect()
}

// ---- reading ------------------------------------------------------------------------

/// An op of a journal with what the records say about it.
#[derive(Debug, Default)]
pub(super) struct JOp {
    pub id: usize,
    pub role: Option<Role>,
    pub rewrite: bool,
    pub size: u64,
    pub from: PathBuf,
    pub to: PathBuf,
    /// Size of the source when it began.
    pub begun: Option<u64>,
    /// The temporary name its file sits under (parked, or half of a two-step rename).
    pub park: Option<PathBuf>,
    pub backup: Option<PathBuf>,
    /// The backup was deleted ([`settle`]).
    pub backup_dropped: bool,
    pub temps: Vec<PathBuf>,
    pub orig: Option<Vec<u8>>,
    /// Size of the file about to be renamed into place.
    pub placing: Option<u64>,
    pub done: bool,
    pub failed: bool,
    pub undone: bool,
}

pub(super) struct Journal {
    pub path: PathBuf,
    pub tag: String,
    pub mode: Mode,
    pub started: i64,
    pub ops: Vec<JOp>,
    pub mkdirs: Vec<PathBuf>,
    pub rmdirs: Vec<PathBuf>,
    /// `Some(cancelled)` once the run ended.
    pub end: Option<bool>,
    pub library: bool,
    /// The file ends with a line break.
    tail_ok: bool,
}

fn fields(line: &str) -> Vec<String> {
    line.trim_end_matches('\r')
        .split('\t')
        .map(unescape)
        .collect()
}

fn parse_op(f: &[String]) -> Option<JOp> {
    let flags = f.get(3)?;
    Some(JOp {
        id: f.get(1)?.parse().ok()?,
        role: match f.get(2)?.as_str() {
            "a" => Some(Role::Audio),
            "s" => Some(Role::Side),
            "h" => Some(Role::Sheet),
            "f" => Some(Role::Folder),
            _ => None,
        },
        rewrite: flags.contains('r'),
        size: f.get(4)?.parse().ok()?,
        from: PathBuf::from(f.get(5)?),
        to: PathBuf::from(f.get(6)?),
        ..JOp::default()
    })
}

pub(super) fn load(path: &Path) -> Result<Journal, JournalError> {
    let bytes = fs::read(path).map_err(io_err)?;
    let text = String::from_utf8_lossy(&bytes);
    let mut lines: Vec<&str> = text.split('\n').collect();
    // The part after the last line break: empty, or a record cut short.
    let tail = lines.pop().unwrap_or_default();
    let mut lines = lines.into_iter();
    let head = lines.next().map(fields).unwrap_or_default();
    if head.first().map(String::as_str) != Some(MAGIC) {
        return Err(JournalError::NotAJournal);
    }
    let version = head.get(1).and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
    if version != VERSION {
        return Err(JournalError::Version(version));
    }
    let mut j = Journal {
        path: path.to_path_buf(),
        tag: String::new(),
        mode: Mode::Move,
        started: 0,
        ops: Vec::new(),
        mkdirs: Vec::new(),
        rmdirs: Vec::new(),
        end: None,
        library: false,
        tail_ok: tail.is_empty(),
    };
    let mut pos: HashMap<usize, usize> = HashMap::new();
    let mut ready = false;
    for line in lines {
        let f = fields(line);
        let arg = |n: usize| f.get(n).map(String::as_str).unwrap_or_default();
        match arg(0) {
            "op" if !ready => {
                if let Some(op) = parse_op(&f) {
                    pos.insert(op.id, j.ops.len());
                    j.ops.push(op);
                }
                continue;
            }
            "run" => j.tag = arg(1).to_owned(),
            "mode" => {
                j.mode = match arg(1) {
                    "copy" => Mode::Copy,
                    "rename" => Mode::Rename,
                    _ => Mode::Move,
                }
            }
            "started" => j.started = arg(1).parse().unwrap_or(0),
            "ready" => ready = true,
            "mkdir" => j.mkdirs.push(PathBuf::from(arg(1))),
            "rmdir" => j.rmdirs.push(PathBuf::from(arg(1))),
            "end" => j.end = Some(arg(1) == "cancelled"),
            "library" => j.library = true,
            _ => {}
        }
        let Some(op) = arg(1)
            .parse::<usize>()
            .ok()
            .and_then(|id| pos.get(&id))
            .and_then(|&p| j.ops.get_mut(p))
        else {
            continue;
        };
        match arg(0) {
            "begin" => op.begun = Some(arg(2).parse().unwrap_or(op.size)),
            "park" => op.park = Some(PathBuf::from(arg(2))),
            "unpark" => op.park = None,
            "backup" => op.backup = Some(PathBuf::from(arg(2))),
            "restore" => op.backup = None,
            "dropbak" => {
                op.backup = None;
                op.backup_dropped = true;
            }
            "temp" => op.temps.push(PathBuf::from(arg(2))),
            "orig" => op.orig = unhex(arg(2)),
            "placing" => op.placing = arg(2).parse().ok(),
            "done" => op.done = true,
            "fail" => op.failed = true,
            "undone" => {
                op.undone = true;
                op.park = None;
            }
            _ => {}
        }
    }
    if j.tag.is_empty() {
        j.tag = format!("{:08x}", run_id());
    }
    Ok(j)
}

/// What a journal says (see [`JournalInfo`]).
pub fn read_journal(path: &Path) -> Result<JournalInfo, JournalError> {
    let j = load(path)?;
    let state = if j.ops.iter().any(|o| o.undone) {
        RunState::PartlyUndone
    } else {
        match j.end {
            None => RunState::Interrupted,
            Some(true) => RunState::Cancelled,
            Some(false) => RunState::Completed,
        }
    };
    Ok(JournalInfo {
        path: j.path,
        mode: j.mode,
        state,
        started: j.started,
        ops: j.ops.len(),
        done: j.ops.iter().filter(|o| o.done).count(),
        library_updated: j.library,
    })
}

/// The journals in `dir` (`organize-*.txt`), oldest first; unreadable ones are left
/// out. At startup, one that is [`RunState::Interrupted`] needs [`undo`] or
/// [`settle`].
pub fn journals(dir: &Path) -> Vec<JournalInfo> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out: Vec<JournalInfo> = rd
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_ascii_lowercase();
            name.starts_with("organize-") && name.ends_with(".txt")
        })
        .filter_map(|e| read_journal(&e.path()).ok())
        .collect();
    out.sort_by(|a, b| a.started.cmp(&b.started).then_with(|| a.path.cmp(&b.path)));
    out
}

/// Records that the run's [`super::Report::steps`] were applied to the library, so
/// that [`undo`] returns the way back and [`settle`] owes nothing.
pub fn library_updated(journal: &Path) -> Result<(), JournalError> {
    let j = load(journal)?;
    let mut w = Writer::append(&j)?;
    w.record(&["library"]).map_err(io_err)?;
    w.sync().map_err(io_err)
}

/// Renames `old → new` (applied in this order) for a library whose rows are at the
/// `old` paths: chains run from their free end, and a cycle (a swap) goes through a
/// temporary name, so no step lands on a row that has yet to move.
pub(super) fn steps_for(moves: &[(String, String)], tag: &str) -> Vec<(String, String)> {
    let nodes: Vec<Move> = moves
        .iter()
        .map(|(old, new)| Move {
            active: old != new,
            from: fs_key(old),
            to: fs_key(new),
            after: Vec::new(),
        })
        .collect();
    let (order, parked) = order(&nodes, true);
    let park_for: HashMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .filter(|(i, _)| parked.get(*i).copied().unwrap_or(false))
        .map(|(i, n)| (n.from.as_str(), i))
        .collect();
    let mut at: Vec<Option<String>> = vec![None; moves.len()];
    let mut out = Vec::with_capacity(moves.len() + 2);
    let mut n = 0;
    for i in order {
        let (Some(node), Some((old, new))) = (nodes.get(i), moves.get(i)) else {
            continue;
        };
        if let Some(&p) = park_for.get(node.to.as_str()) {
            if let (true, Some((p_old, _))) = (p != i && at[p].is_none(), moves.get(p)) {
                n += 1;
                let tmp = Path::new(p_old).with_file_name(format!("{TEMP_PREFIX}{tag}-s{n}.tmp"));
                let tmp = path_text(&tmp);
                out.push((p_old.clone(), tmp.clone()));
                at[p] = Some(tmp);
            }
        }
        let from = at
            .get_mut(i)
            .and_then(Option::take)
            .unwrap_or_else(|| old.clone());
        out.push((from, new.clone()));
    }
    out
}

// ---- undo and settle ----------------------------------------------------------------

fn file_len(p: &Path) -> Option<u64> {
    fs::symlink_metadata(p)
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.len())
}

fn name_of(p: &Path) -> Option<String> {
    p.file_name().map(|n| n.to_string_lossy().into_owned())
}

/// The name on disk of the file `p` names (case-insensitively).
fn disk_name(p: &Path) -> Option<String> {
    let key = fs_key(&name_of(p)?);
    fs::read_dir(p.parent()?)
        .ok()?
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .find(|n| fs_key(n) == key)
}

fn in_place(op: &JOp) -> bool {
    key_of(&op.from) == key_of(&op.to)
}

/// Where an op's file is when it is away from its source (moved, parked, renamed in
/// case or rewritten in place), for [`undo`] to bring back.
fn away(mode: Mode, op: &JOp) -> Option<PathBuf> {
    if op.undone || mode == Mode::Copy {
        return None;
    }
    let same = in_place(op);
    if let Some(p) = op.park.as_ref().filter(|p| file_len(p).is_some()) {
        // Rewritten in place, the parked file is the old version, left over.
        if !(op.done && op.rewrite && same) {
            return Some(p.clone());
        }
    }
    if same {
        let changed = if op.rewrite {
            match (&op.orig, fs::read(&op.to)) {
                (Some(orig), Ok(now)) => now != *orig,
                _ => false,
            }
        } else {
            disk_name(&op.to).is_some_and(|n| Some(&n) == name_of(&op.to).as_ref())
                && name_of(&op.from) != name_of(&op.to)
        };
        return changed.then(|| op.to.clone());
    }
    let len = file_len(&op.to)?;
    if op.done {
        return Some(op.to.clone());
    }
    // No `done` record (cut short): moved if the source is gone and the destination
    // holds a file of its size.
    let source_gone = fs::symlink_metadata(&op.from).is_err();
    let size_ok = op.rewrite || len == op.begun.unwrap_or(op.size);
    (source_gone && size_ok && !op.failed && op.begun.is_some()).then(|| op.to.clone())
}

/// Maps a failed placement to a problem.
fn problem(e: &Place) -> UndoProblem {
    match e {
        Place::Taken => UndoProblem::Occupied,
        Place::Io(_, e) if e.kind() == io::ErrorKind::NotFound => UndoProblem::Missing,
        Place::Io(a, e) => UndoProblem::Io(IoFailure::new(*a, e)),
    }
}

fn failure_of(p: UndoProblem) -> Failure {
    match p {
        UndoProblem::Missing | UndoProblem::BackupMissing => Failure::SourceMissing,
        UndoProblem::Occupied => Failure::Occupied,
        UndoProblem::Changed => Failure::SizeMismatch,
        UndoProblem::Io(f) => Failure::Io(f),
    }
}

/// Undo's and settle's shared state.
struct Fixer<'j> {
    j: &'j Journal,
    w: Writer,
    names: Temps,
    report: UndoReport,
}

impl<'j> Fixer<'j> {
    fn new(j: &'j Journal) -> Result<Fixer<'j>, JournalError> {
        Ok(Fixer {
            j,
            w: Writer::append(j)?,
            names: Temps::new(run_id()),
            report: UndoReport::default(),
        })
    }

    /// Journals a record; undoing goes on without it (a later run finds the files by
    /// looking).
    fn log(&mut self, fields: &[&str]) {
        let _ = self.w.record(fields);
    }

    fn problem(&mut self, path: &Path, p: UndoProblem) {
        self.report.problems.push((path.to_path_buf(), p));
    }

    /// Deletes what an unfinished op left: temporary files, and a copy renamed into
    /// place while the source is still there.
    fn clean_unfinished(&mut self, op: &JOp) {
        for t in &op.temps {
            if file_len(t).is_some() {
                let _ = remove_forced(t);
            }
        }
        if op.done || op.undone {
            return;
        }
        if let Some(size) = op.placing.filter(|_| !op.failed) {
            let source_there = file_len(&op.from).is_some();
            if source_there && !in_place(op) && file_len(&op.to) == Some(size) {
                let _ = remove_forced(&op.to);
            }
        }
    }

    /// Puts the file the op replaced back at its destination (which must be free).
    fn restore_backup(&mut self, op: &JOp) {
        if let Some(bak) = &op.backup {
            if file_len(bak).is_none() {
                self.problem(&op.to, UndoProblem::BackupMissing);
                return;
            }
            match rename_new(bak, &op.to) {
                Ok(()) => self.log(&["restore", &op.id.to_string()]),
                Err(e) => self.problem(bak, problem(&e)),
            }
        } else if op.backup_dropped {
            self.problem(&op.to, UndoProblem::BackupMissing);
        }
    }

    /// Deletes the backup of a done op: the replaced file is gone for good.
    fn drop_backup(&mut self, op: &JOp) {
        if let Some(bak) = &op.backup {
            if file_len(bak).is_some() {
                if let Err(e) = remove_forced(bak) {
                    self.problem(bak, UndoProblem::Io(IoFailure::new(Action::Delete, &e)));
                    return;
                }
            }
            self.log(&["dropbak", &op.id.to_string()]);
        }
    }

    /// Moves the file at `current` back to the op's source.
    fn bring_back(&mut self, op: &JOp, current: &Path) -> Result<(), UndoProblem> {
        if op.rewrite {
            if let Some(orig) = &op.orig {
                return self.restore_content(op, current, orig);
            }
        }
        if file_len(current).is_none() {
            return Err(UndoProblem::Missing);
        }
        let target = &op.from;
        if let Some(dir) = target.parent() {
            fs::create_dir_all(dir)
                .map_err(|e| UndoProblem::Io(IoFailure::new(Action::CreateFolder, &e)))?;
        }
        if key_of(current) == key_of(target) {
            // Back in case: through a temporary name.
            let tmp = self.names.name(current.parent(), "tmp");
            self.log(&["park", &op.id.to_string(), &path_text(&tmp)]);
            rename_new(current, &tmp).map_err(|e| problem(&e))?;
            if let Err(e) = rename_new(&tmp, target) {
                let _ = rename_new(&tmp, current);
                return Err(problem(&e));
            }
            return Ok(());
        }
        match rename_new(current, target) {
            Ok(()) => Ok(()),
            Err(Place::Io(_, e)) if crosses_devices(&e) => self.copy_back(op, current),
            Err(e) => Err(problem(&e)),
        }
    }

    /// Moves a file back across volumes: copy, check, rename into place, delete.
    fn copy_back(&mut self, op: &JOp, current: &Path) -> Result<(), UndoProblem> {
        let target = &op.from;
        let tmp = self.names.name(target.parent(), "tmp");
        self.log(&["temp", &op.id.to_string(), &path_text(&tmp)]);
        let fail = |a: Action| move |e: io::Error| UndoProblem::Io(IoFailure::new(a, &e));
        let copied = fs::copy(current, &tmp).map_err(fail(Action::Write));
        let placed = copied.and_then(|n| {
            if Some(n) != file_len(current) {
                return Err(UndoProblem::Changed);
            }
            rename_new(&tmp, target).map_err(|e| problem(&e))
        });
        if let Err(p) = placed {
            let _ = remove_forced(&tmp);
            return Err(p);
        }
        if let Err(e) = remove_forced(current) {
            self.problem(current, UndoProblem::Io(IoFailure::new(Action::Delete, &e)));
        }
        Ok(())
    }

    /// Writes a rewritten file's original content back to its source and deletes the
    /// rewritten version.
    fn restore_content(
        &mut self,
        op: &JOp,
        current: &Path,
        orig: &[u8],
    ) -> Result<(), UndoProblem> {
        let target = &op.from;
        let id = op.id.to_string();
        let fail = |a: Action| move |e: io::Error| UndoProblem::Io(IoFailure::new(a, &e));
        if let Some(dir) = target.parent() {
            fs::create_dir_all(dir).map_err(fail(Action::CreateFolder))?;
        }
        let tmp = self.names.name(target.parent(), "tmp");
        self.log(&["temp", &id, &path_text(&tmp)]);
        if let Err(e) = write_new(&tmp, orig) {
            let _ = remove_forced(&tmp);
            return Err(fail(Action::Write)(e));
        }
        // Rewritten in place: the new version is what holds the name.
        let mut aside = None;
        if in_place(op) && file_len(&op.to).is_some() {
            let a = self.names.name(op.to.parent(), "tmp");
            self.log(&["park", &id, &path_text(&a)]);
            if let Err(e) = rename_new(&op.to, &a) {
                let _ = remove_forced(&tmp);
                return Err(problem(&e));
            }
            aside = Some(a);
        }
        if let Err(e) = rename_new(&tmp, target) {
            if let Some(a) = &aside {
                let _ = rename_new(a, &op.to);
            }
            let _ = remove_forced(&tmp);
            return Err(problem(&e));
        }
        if let Some(a) = aside {
            let _ = remove_forced(&a);
        }
        if key_of(current) != key_of(target) && file_len(current).is_some() {
            if let Err(e) = remove_forced(current) {
                self.problem(current, UndoProblem::Io(IoFailure::new(Action::Delete, &e)));
            }
        }
        Ok(())
    }

    /// Ends: the journal goes when nothing is left to do.
    fn finish(mut self) -> UndoReport {
        if self.report.problems.is_empty() && !self.report.cancelled {
            let path = self.j.path.clone();
            drop(self.w);
            let _ = fs::remove_file(path);
        } else {
            let _ = self.w.sync();
        }
        self.report
    }
}

/// Undoes the run of `journal`: files go back to their old paths (rewritten sheets and
/// playlists get their old content), files it replaced come back, folders it created
/// go when empty and folders it removed come back; copies are deleted unless they
/// changed. Also completes the rollback of an interrupted run. The journal is
/// deleted when everything was put back; otherwise it stays (state
/// [`RunState::PartlyUndone`]) and a later call retries the rest.
///
/// `on_event` gets `Started` / `Finished` with the journalled op numbers (the
/// plan's op indices).
pub fn undo(
    journal: &Path,
    cancel: &AtomicBool,
    on_event: &mut dyn FnMut(Event<'_>),
) -> Result<UndoReport, JournalError> {
    let j = load(journal)?;
    let mut f = Fixer::new(&j)?;
    for d in j.rmdirs.iter().rev() {
        let _ = fs::create_dir_all(d);
    }
    // What to bring back.
    let mut backs: Vec<(&JOp, PathBuf)> = Vec::new();
    for op in j.ops.iter().filter(|o| !o.undone) {
        f.clean_unfinished(op);
        match away(j.mode, op) {
            Some(cur) => backs.push((op, cur)),
            None => {
                let home = file_len(&op.from).is_some();
                if op.done && j.mode != Mode::Copy && !home {
                    f.problem(&op.to, UndoProblem::Missing);
                }
            }
        }
    }
    let nodes: Vec<Move> = backs
        .iter()
        .map(|(op, cur)| Move {
            active: true,
            from: key_of(cur),
            to: key_of(&op.from),
            after: Vec::new(),
        })
        .collect();
    let (order, parked) = order(&nodes, true);
    let park_for: HashMap<String, usize> = nodes
        .iter()
        .enumerate()
        .filter(|(k, _)| parked.get(*k).copied().unwrap_or(false))
        .map(|(k, n)| (n.from.clone(), k))
        .collect();
    let mut current: Vec<PathBuf> = backs.iter().map(|b| b.1.clone()).collect();
    let mut moved_aside = vec![false; backs.len()];
    let mut finished = vec![false; backs.len()];
    let total: u64 = backs.iter().map(|(op, _)| op.size).sum();
    let mut done_bytes = 0;
    let mut moves: Vec<(String, String)> = Vec::new();
    for k in order {
        if cancel.load(Ordering::Relaxed) {
            f.report.cancelled = true;
            break;
        }
        let Some(&(op, ref initial)) = backs.get(k) else {
            continue;
        };
        // A move-back waiting in a cycle on this one's old name goes aside first.
        if let Some(&p) = park_for.get(&key_of(&op.from)) {
            if p != k && !moved_aside[p] && !finished[p] {
                if let (Some(&(pop, _)), Some(cur)) = (backs.get(p), current.get(p).cloned()) {
                    let tmp = f.names.name(cur.parent(), "tmp");
                    f.log(&["park", &pop.id.to_string(), &path_text(&tmp)]);
                    if rename_new(&cur, &tmp).is_ok() {
                        current[p] = tmp;
                        moved_aside[p] = true;
                    }
                }
            }
        }
        on_event(Event::Started { op: op.id });
        let cur = current.get(k).cloned().unwrap_or_default();
        let outcome = match f.bring_back(op, &cur) {
            Ok(()) => {
                finished[k] = true;
                f.log(&["undone", &op.id.to_string()]);
                f.restore_backup(op);
                f.report.restored += 1;
                if op.role == Some(Role::Audio) {
                    moves.push((path_text(initial), path_text(&op.from)));
                }
                Outcome::Done
            }
            Err(p) => {
                f.problem(&cur, p);
                Outcome::Failed(failure_of(p))
            }
        };
        done_bytes += op.size;
        on_event(Event::Bytes {
            done: done_bytes,
            total,
        });
        on_event(Event::Finished {
            op: op.id,
            outcome: &outcome,
        });
    }
    // Cancelled: what went aside goes back to where the run left it.
    for (k, (op, initial)) in backs.iter().enumerate() {
        if moved_aside[k] && !finished[k] {
            if let Some(cur) = current.get(k) {
                if rename_new(cur, initial).is_ok() {
                    f.log(&["unpark", &op.id.to_string()]);
                }
            }
        }
    }
    if j.mode == Mode::Copy && !f.report.cancelled {
        for op in j.ops.iter().filter(|o| !o.undone) {
            undo_copy(&mut f, op);
        }
    }
    // Backups of ops that did not complete.
    if !f.report.cancelled {
        for op in j.ops.iter().filter(|o| !o.undone && !o.done) {
            if op.backup.as_ref().is_some_and(|b| file_len(b).is_some()) {
                f.restore_backup(op);
            }
        }
        for d in j.mkdirs.iter().rev() {
            let _ = fs::remove_dir(d);
        }
    }
    if j.library {
        f.report.steps = steps_for(&moves, &f.names.tag);
    }
    f.report.moved = moves;
    Ok(f.finish())
}

/// Deletes the copy of a Copy-mode op unless it changed since.
fn undo_copy(f: &mut Fixer<'_>, op: &JOp) {
    let Ok(meta) = fs::symlink_metadata(&op.to) else {
        if op.done {
            f.problem(&op.to, UndoProblem::Missing);
        }
        return;
    };
    if !meta.is_file() {
        return;
    }
    let len = meta.len();
    let ours = if op.rewrite {
        op.placing == Some(len)
    } else {
        match fs::metadata(&op.from) {
            Ok(src) => {
                let close = match (src.modified(), meta.modified()) {
                    (Ok(a), Ok(b)) => {
                        a.duration_since(b)
                            .or_else(|_| b.duration_since(a))
                            .unwrap_or_default()
                            < TIME_SLACK
                    }
                    _ => false,
                };
                src.len() == len && close
            }
            Err(_) => len == op.begun.unwrap_or(op.size),
        }
    };
    // Without a `done` record only a copy known to have been placed is ours.
    if !op.done && (op.failed || op.placing.is_none()) {
        return;
    }
    if !ours {
        f.problem(&op.to, UndoProblem::Changed);
        return;
    }
    match remove_forced(&op.to) {
        Ok(()) => {
            f.log(&["undone", &op.id.to_string()]);
            f.restore_backup(op);
            f.report.restored += 1;
        }
        Err(e) => f.problem(&op.to, UndoProblem::Io(IoFailure::new(Action::Delete, &e))),
    }
}

/// Keeps what the run of `journal` did: an interrupted run's unfinished ops are
/// rolled back (or, when a cycle left a file without its old name, completed), and
/// backups of replaced files and temporary files are deleted. Returns the steps the
/// library still owes (none once [`library_updated`] was recorded); apply them at
/// once, they are not returned again. The journal is deleted unless problems remain.
pub fn settle(journal: &Path) -> Result<UndoReport, JournalError> {
    let j = load(journal)?;
    let mut f = Fixer::new(&j)?;
    let mut moves: Vec<(String, String)> = Vec::new();
    for op in j.ops.iter().filter(|o| !o.undone) {
        f.clean_unfinished(op);
        let id = op.id.to_string();
        let audio = op.role == Some(Role::Audio);
        if j.mode == Mode::Copy {
            let placed = op.done || (op.placing.is_some() && !op.failed);
            if placed && file_len(&op.to).is_some() {
                f.drop_backup(op);
                if audio {
                    moves.push((path_text(&op.from), path_text(&op.to)));
                }
            } else if op.backup.is_some() {
                f.restore_backup(op);
            }
            continue;
        }
        let at = away(j.mode, op);
        let parked = at.as_ref().filter(|p| key_of(p) != key_of(&op.to)).cloned();
        if let Some(tmp) = parked {
            // Parked and not done: back to its name, else on to its destination.
            if rename_new(&tmp, &op.from).is_ok() {
                f.log(&["unpark", &id]);
                f.report.restored += 1;
                if op.backup.is_some() {
                    f.restore_backup(op);
                }
            } else if rename_new(&tmp, &op.to).is_ok() {
                f.log(&["done", &id]);
                f.drop_backup(op);
                if audio {
                    moves.push((path_text(&op.from), path_text(&op.to)));
                }
            } else {
                f.problem(&tmp, UndoProblem::Occupied);
                if audio {
                    moves.push((path_text(&op.from), path_text(&tmp)));
                }
            }
            continue;
        }
        if at.is_some() || (op.done && file_len(&op.to).is_some()) {
            f.drop_backup(op);
            // Rewritten in place: the old version left aside goes too.
            if let Some(p) = op.park.as_ref().filter(|p| file_len(p).is_some()) {
                let _ = remove_forced(p);
            }
            if audio && !in_place(op) || audio && at.is_some() {
                moves.push((path_text(&op.from), path_text(&op.to)));
            }
        } else if op.backup.is_some() {
            f.restore_backup(op);
        }
    }
    if !j.library {
        if j.mode != Mode::Copy {
            f.report.steps = steps_for(&moves, &f.names.tag);
        }
        f.report.moved = moves;
    }
    f.log(&["library"]);
    Ok(f.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_round_trip_through_escapes() {
        let mut line = String::new();
        escape_into(&mut line, "a%b\tc\nd\re\u{1}ş");
        assert_eq!(line, "a%25b%09c%0Ad%0De%01ş");
        assert_eq!(unescape(&line), "a%b\tc\nd\re\u{1}ş");
        assert_eq!(unescape("100%"), "100%");
        assert_eq!(unescape("%zz"), "%zz");
        assert_eq!(unhex(&hex(b"\x00\xffFILE")), Some(b"\x00\xffFILE".to_vec()));
        assert_eq!(unhex("abc"), None);
    }

    #[test]
    fn steps_put_cycles_through_a_temporary_name() {
        let s = |a: &str, b: &str| (a.to_owned(), b.to_owned());
        // A chain runs from its free end.
        let steps = steps_for(&[s(r"C:\a", r"C:\b"), s(r"C:\b", r"C:\c")], "t");
        assert_eq!(steps, vec![s(r"C:\b", r"C:\c"), s(r"C:\a", r"C:\b")]);
        // A swap parks one row.
        let steps = steps_for(&[s(r"C:\a", r"C:\b"), s(r"C:\b", r"C:\a")], "t");
        assert_eq!(
            steps,
            vec![
                s(r"C:\a", r"C:\~lorem-t-s1.tmp"),
                s(r"C:\b", r"C:\a"),
                s(r"C:\~lorem-t-s1.tmp", r"C:\b"),
            ]
        );
        // Case-only renames are steps of their own (the library compares paths
        // without case for ASCII only).
        let steps = steps_for(&[s(r"C:\a", r"C:\A")], "t");
        assert_eq!(steps, vec![s(r"C:\a", r"C:\A")]);
    }
}

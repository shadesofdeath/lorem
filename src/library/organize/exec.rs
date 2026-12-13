//! [`execute`]: runs a [`Plan`], writing the undo journal ([`super::journal`]) ahead of
//! every change; and the file system steps that [`super::undo`] shares.

use super::journal::{self, JournalError, Writer};
use super::plan::dir_key;
use super::{
    key_of, path_text, text, Action, Event, ExecOptions, Failure, IoFailure, Mode, Note, Outcome,
    Plan, Report, Rewrite, Role, Skip, TEMP_PREFIX,
};
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::os::windows::fs::FileTimesExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Copy buffer; cancellation is checked once per chunk.
const CHUNK: usize = 1 << 20;
/// `ERROR_NOT_SAME_DEVICE`.
const NOT_SAME_DEVICE: i32 = 17;
/// `ERROR_ACCESS_DENIED`, `ERROR_SHARING_VIOLATION`: a virus scanner or the indexer
/// may hold a file just created for a moment.
const BUSY: [i32; 2] = [5, 32];

/// Runs the ready ops of `plan` in [`Plan::order`].
///
/// The undo journal is created in `journal_dir` (made when missing) before the first
/// change; when it cannot be created nothing runs and the error is returned. Each op
/// is journalled before it changes anything; when the journal cannot be written the
/// run stops there ([`Report::journal_failure`]). A run that began no op deletes its
/// journal ([`Report::journal`] is then empty). `cancel` is checked between ops and
/// while copying; `on_event` reports progress on this thread.
pub fn execute(
    plan: &Plan,
    journal_dir: &Path,
    options: &ExecOptions,
    cancel: &AtomicBool,
    on_event: &mut dyn FnMut(Event<'_>),
) -> Result<Report, JournalError> {
    let run = run_id();
    let mut names = Temps::new(run);
    let writer = journal::create(journal_dir, plan, &names.tag)?;
    let park_for: HashMap<String, usize> = plan
        .ops
        .iter()
        .enumerate()
        .filter(|(_, o)| o.park && o.ready())
        .map(|(i, o)| (key_of(&o.from), i))
        .collect();
    let mut report = Report {
        journal: writer.path().to_path_buf(),
        ..Report::default()
    };
    let mut r = Run {
        plan,
        journal: writer,
        cancel,
        on_event,
        outcomes: plan
            .ops
            .iter()
            .map(|o| o.skip.map_or(Outcome::NotRun, Outcome::Skipped))
            .collect(),
        parked: HashMap::new(),
        park_for,
        stranded: Vec::new(),
        done_bytes: 0,
        total: plan.bytes(),
        failure: None,
        began: false,
        names: &mut names,
    };
    for &i in &plan.order {
        if r.failure.is_some() {
            break;
        }
        if cancel.load(Ordering::Relaxed) {
            report.cancelled = true;
            break;
        }
        if !plan.ops.get(i).is_some_and(|o| o.ready()) {
            continue;
        }
        (r.on_event)(Event::Started { op: i });
        let outcome = match r.run_op(i) {
            Ok(()) => Outcome::Done,
            Err(f) => {
                report.cancelled |= f == Failure::Cancelled;
                Outcome::Failed(f)
            }
        };
        let id = i.to_string();
        r.note(&[
            if outcome == Outcome::Done {
                "done"
            } else {
                "fail"
            },
            &id,
        ]);
        if let Some(slot) = r.outcomes.get_mut(i) {
            *slot = outcome;
        }
        if let Some(outcome) = r.outcomes.get(i) {
            (r.on_event)(Event::Finished { op: i, outcome });
        }
        if report.cancelled {
            break;
        }
    }
    r.unpark_rest();
    if options.remove_empty_folders
        && plan.mode == Mode::Move
        && !report.cancelled
        && r.failure.is_none()
    {
        report.removed_folders = r.remove_empty(options);
    }
    r.note(&[
        "end",
        if report.cancelled {
            "cancelled"
        } else {
            "completed"
        },
    ]);
    if let Err(e) = r.journal.sync() {
        r.failure.get_or_insert(IoFailure::new(Action::Journal, &e));
    }
    // Where the audio files are now.
    let mut moved: Vec<(String, String)> = Vec::new();
    for (i, op) in plan.ops.iter().enumerate() {
        if op.role != Role::Audio {
            continue;
        }
        if r.outcomes.get(i) == Some(&Outcome::Done) {
            moved.push((path_text(&op.from), path_text(&op.to)));
        } else if let Some((_, tmp)) = r.stranded.iter().find(|(p, _)| *p == i) {
            moved.push((path_text(&op.from), path_text(tmp)));
        }
    }
    report.steps = match plan.mode {
        Mode::Copy => Vec::new(),
        Mode::Move | Mode::Rename => journal::steps_for(&moved, &r.names.tag),
    };
    report.moved = moved;
    report.stranded = r
        .stranded
        .iter()
        .filter_map(|(i, tmp)| plan.ops.get(*i).map(|o| (o.from.clone(), tmp.clone())))
        .collect();
    report.bytes = plan
        .ops
        .iter()
        .zip(&r.outcomes)
        .filter(|(_, o)| **o == Outcome::Done)
        .map(|(op, _)| op.size)
        .sum();
    report.journal_failure = r.failure;
    let untouched = !r.began && report.removed_folders.is_empty();
    report.outcomes = r.outcomes;
    if untouched {
        // Nothing changed: nothing to undo.
        drop(r.journal);
        if fs::remove_file(&report.journal).is_ok() {
            report.journal = PathBuf::new();
        }
    }
    Ok(report)
}

/// A run's id: the process, the time and a counter, so that runs of one process and
/// of several processes never share temporary names.
pub(super) fn run_id() -> u32 {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| {
        d.subsec_nanos() ^ (d.as_secs() as u32).rotate_left(7)
    });
    nanos ^ std::process::id().rotate_left(16) ^ COUNTER.fetch_add(0x9E37_79B9, Ordering::Relaxed)
}

/// Temporary names of one run: `~lorem-<run>-<n>.<ext>` in a given folder.
pub(super) struct Temps {
    pub tag: String,
    next: u32,
}

impl Temps {
    pub fn new(run: u32) -> Temps {
        Temps {
            tag: format!("{run:08x}"),
            next: 0,
        }
    }

    pub fn name(&mut self, dir: Option<&Path>, ext: &str) -> PathBuf {
        self.next += 1;
        let name = format!("{TEMP_PREFIX}{}-{}.{ext}", self.tag, self.next);
        match dir {
            Some(d) => d.join(name),
            None => PathBuf::from(name),
        }
    }
}

struct Run<'a, 'e> {
    plan: &'a Plan,
    journal: Writer,
    cancel: &'a AtomicBool,
    on_event: &'e mut dyn FnMut(Event<'_>),
    outcomes: Vec<Outcome>,
    /// Ops whose source sits under a temporary name now.
    parked: HashMap<usize, PathBuf>,
    /// Key of the source of an op that parks first → the op.
    park_for: HashMap<String, usize>,
    /// Parked sources that could not go back to their names.
    stranded: Vec<(usize, PathBuf)>,
    done_bytes: u64,
    total: u64,
    failure: Option<IoFailure>,
    /// Some op began (the journal is worth keeping).
    began: bool,
    names: &'a mut Temps,
}

impl Run<'_, '_> {
    /// Journals a record that must be written before the change it announces.
    fn log(&mut self, fields: &[&str]) -> Result<(), Failure> {
        if let Some(f) = self.failure {
            return Err(Failure::Io(f));
        }
        self.journal.record(fields).map_err(|e| {
            let f = IoFailure::new(Action::Journal, &e);
            self.failure = Some(f);
            Failure::Io(f)
        })
    }

    /// Journals a record after the fact: a failure stops the run after this op.
    fn note(&mut self, fields: &[&str]) {
        if self.failure.is_some() {
            return;
        }
        if let Err(e) = self.journal.record(fields) {
            self.failure = Some(IoFailure::new(Action::Journal, &e));
        }
    }

    fn add_bytes(&mut self, n: u64) {
        self.done_bytes = self.done_bytes.saturating_add(n);
        (self.on_event)(Event::Bytes {
            done: self.done_bytes,
            total: self.total,
        });
    }

    fn run_op(&mut self, i: usize) -> Result<(), Failure> {
        let plan = self.plan;
        let Some(op) = plan.ops.get(i) else {
            return Err(Failure::SourceMissing);
        };
        for &o in &op.owners {
            match self.outcomes.get(o) {
                Some(Outcome::Done | Outcome::Skipped(Skip::InPlace)) => {}
                _ => return Err(Failure::OwnerFailed),
            }
        }
        if plan.mode != Mode::Copy {
            self.park_blocker(i);
        }
        let src = self
            .parked
            .get(&i)
            .cloned()
            .unwrap_or_else(|| op.from.clone());
        let size = match fs::symlink_metadata(&src) {
            Ok(m) if m.is_file() => m.len(),
            _ => return Err(Failure::SourceMissing),
        };
        let id = i.to_string();
        self.log(&["begin", &id, &size.to_string()])?;
        self.began = true;
        if let Some(dir) = op.to.parent() {
            self.make_dirs(dir)?;
        }
        let backup = self.back_up(i, &src)?;
        let start = self.done_bytes;
        match self.transfer(i, &src) {
            Ok(()) => {
                self.parked.remove(&i);
                Ok(())
            }
            Err(f) => {
                self.done_bytes = start;
                if let Some(bak) = backup {
                    if rename_new(&bak, &op.to).is_ok() {
                        self.note(&["restore", &id]);
                    }
                }
                Err(f)
            }
        }
    }

    /// Parks the source of the op that `i`'s destination waits for in a cycle.
    fn park_blocker(&mut self, i: usize) {
        let plan = self.plan;
        let Some(op) = plan.ops.get(i) else {
            return;
        };
        let Some(&p) = self.park_for.get(&key_of(&op.to)) else {
            return;
        };
        if p == i || self.parked.contains_key(&p) || self.outcomes.get(p) != Some(&Outcome::NotRun)
        {
            return;
        }
        let Some(from) = plan.ops.get(p).map(|o| &o.from) else {
            return;
        };
        let tmp = self.names.name(from.parent(), "tmp");
        if self
            .log(&["park", &p.to_string(), &path_text(&tmp)])
            .is_err()
        {
            return;
        }
        if rename_new(from, &tmp).is_ok() {
            self.parked.insert(p, tmp);
        }
    }

    /// Parked sources whose ops did not complete go back to their names.
    fn unpark_rest(&mut self) {
        let mut left: Vec<(usize, PathBuf)> = self.parked.drain().collect();
        left.sort();
        for (p, tmp) in left {
            let Some(from) = self.plan.ops.get(p).map(|o| &o.from) else {
                continue;
            };
            if rename_new(&tmp, from).is_ok() {
                self.note(&["unpark", &p.to_string()]);
            } else {
                self.stranded.push((p, tmp));
            }
        }
    }

    /// Creates the missing folders of `dir`, each journalled first.
    fn make_dirs(&mut self, dir: &Path) -> Result<(), Failure> {
        let mut missing = Vec::new();
        let mut d = Some(dir);
        while let Some(x) = d {
            if x.as_os_str().is_empty() || x.is_dir() {
                break;
            }
            missing.push(x.to_path_buf());
            d = x.parent();
        }
        for x in missing.iter().rev() {
            self.log(&["mkdir", &path_text(x)])?;
            match fs::create_dir(x) {
                Ok(()) => {}
                Err(e) if e.kind() == ErrorKind::AlreadyExists && x.is_dir() => {}
                Err(e) => return Err(Failure::Io(IoFailure::new(Action::CreateFolder, &e))),
            }
        }
        Ok(())
    }

    /// Renames a file to be replaced aside ([`Note::Overwrites`]).
    fn back_up(&mut self, i: usize, src: &Path) -> Result<Option<PathBuf>, Failure> {
        let Some(op) = self.plan.ops.get(i) else {
            return Ok(None);
        };
        if !op.has(Note::Overwrites) || key_of(&op.to) == key_of(src) {
            return Ok(None);
        }
        match fs::symlink_metadata(&op.to) {
            Ok(m) if m.is_file() => {}
            Ok(_) => return Err(Failure::Occupied),
            Err(_) => return Ok(None),
        }
        let bak = self.names.name(op.to.parent(), "bak");
        self.log(&["backup", &i.to_string(), &path_text(&bak)])?;
        rename_new(&op.to, &bak).map_err(|e| e.failure())?;
        Ok(Some(bak))
    }

    fn transfer(&mut self, i: usize, src: &Path) -> Result<(), Failure> {
        let plan = self.plan;
        let Some(op) = plan.ops.get(i) else {
            return Err(Failure::SourceMissing);
        };
        if let Some(kind) = op.rewrite.filter(|_| !op.refs.is_empty()) {
            return self.rewrite(i, src, kind);
        }
        if plan.mode == Mode::Copy {
            return self.copy_to(i, src, false);
        }
        if key_of(src) == key_of(&op.to) {
            return self.two_step(i, src);
        }
        match rename_new(src, &op.to) {
            Ok(()) => {
                self.add_bytes(op.size);
                Ok(())
            }
            Err(Place::Io(_, e)) if crosses_devices(&e) => self.copy_to(i, src, true),
            Err(e) => Err(e.failure()),
        }
    }

    /// A case-only rename: through a temporary name.
    fn two_step(&mut self, i: usize, src: &Path) -> Result<(), Failure> {
        let Some(op) = self.plan.ops.get(i) else {
            return Err(Failure::SourceMissing);
        };
        let id = i.to_string();
        let tmp = self.names.name(src.parent(), "tmp");
        self.log(&["park", &id, &path_text(&tmp)])?;
        rename_new(src, &tmp).map_err(|e| e.failure())?;
        match rename_new(&tmp, &op.to) {
            Ok(()) => {
                self.add_bytes(op.size);
                Ok(())
            }
            Err(e) => {
                if rename_new(&tmp, src).is_ok() {
                    self.note(&["unpark", &id]);
                } else {
                    self.parked.insert(i, tmp);
                }
                Err(e.failure())
            }
        }
    }

    /// Copies to a temporary name next to the destination, checks the size, renames
    /// the copy into place and (moving) deletes the source.
    fn copy_to(&mut self, i: usize, src: &Path, delete_source: bool) -> Result<(), Failure> {
        let Some(op) = self.plan.ops.get(i) else {
            return Err(Failure::SourceMissing);
        };
        let id = i.to_string();
        let tmp = self.names.name(op.to.parent(), "tmp");
        self.log(&["temp", &id, &path_text(&tmp)])?;
        let copied = self.copy_file(src, &tmp).and_then(|len| {
            self.log(&["placing", &id, &len.to_string()])?;
            rename_new(&tmp, &op.to).map_err(|e| e.failure())
        });
        if let Err(f) = copied {
            let _ = remove_forced(&tmp);
            return Err(f);
        }
        copy_read_only(src, &op.to);
        if delete_source {
            if let Err(e) = remove_forced(src) {
                let _ = remove_forced(&op.to);
                return Err(Failure::Io(IoFailure::new(Action::Delete, &e)));
            }
        }
        Ok(())
    }

    /// Copies `src` to the new file `tmp` (synced, times kept, size checked); returns
    /// the size.
    fn copy_file(&mut self, src: &Path, tmp: &Path) -> Result<u64, Failure> {
        let fail = |a: Action| move |e: io::Error| Failure::Io(IoFailure::new(a, &e));
        let mut input = File::open(src).map_err(fail(Action::Read))?;
        let meta = input.metadata().map_err(fail(Action::Read))?;
        let mut out = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(tmp)
            .map_err(fail(Action::Write))?;
        let mut buf = vec![0u8; CHUNK];
        let mut copied: u64 = 0;
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                return Err(Failure::Cancelled);
            }
            let n = match input.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                Err(e) => return Err(fail(Action::Read)(e)),
            };
            let chunk = buf.get(..n).unwrap_or_default();
            out.write_all(chunk).map_err(fail(Action::Write))?;
            copied += n as u64;
            self.add_bytes(n as u64);
        }
        out.sync_all().map_err(fail(Action::Write))?;
        let _ = out.set_times(times_of(&meta));
        drop(out);
        let len = fs::metadata(tmp).map_err(fail(Action::Read))?.len();
        if len != meta.len() || copied != meta.len() {
            return Err(Failure::SizeMismatch);
        }
        Ok(len)
    }

    /// A sheet or playlist written with its references changed. Moving, the original
    /// content is journalled (synced) before the source goes.
    fn rewrite(&mut self, i: usize, src: &Path, kind: Rewrite) -> Result<(), Failure> {
        let plan = self.plan;
        let Some(op) = plan.ops.get(i) else {
            return Err(Failure::SourceMissing);
        };
        let id = i.to_string();
        let fail = |a: Action| move |e: io::Error| Failure::Io(IoFailure::new(a, &e));
        let old = fs::read(src).map_err(fail(Action::Read))?;
        let new = text::rewrite(&old, kind, &op.refs).unwrap_or_else(|| old.clone());
        let keep = plan.mode == Mode::Copy;
        if !keep {
            self.log(&["orig", &id, &journal::hex(&old)])?;
            if let Err(e) = self.journal.sync() {
                let f = IoFailure::new(Action::Journal, &e);
                self.failure = Some(f);
                return Err(Failure::Io(f));
            }
        }
        let tmp = self.names.name(op.to.parent(), "tmp");
        self.log(&["temp", &id, &path_text(&tmp)])?;
        if let Err(e) = write_new(&tmp, &new) {
            let _ = remove_forced(&tmp);
            return Err(fail(Action::Write)(e));
        }
        if key_of(src) == key_of(&op.to) && !keep {
            // Rewritten in place: the old version goes aside until the new one is in.
            let aside = self.names.name(src.parent(), "tmp");
            let parked = self
                .log(&["park", &id, &path_text(&aside)])
                .and_then(|()| rename_new(src, &aside).map_err(|e| e.failure()));
            if let Err(f) = parked {
                let _ = remove_forced(&tmp);
                return Err(f);
            }
            self.note(&["placing", &id, &new.len().to_string()]);
            if let Err(e) = rename_new(&tmp, &op.to) {
                if rename_new(&aside, src).is_ok() {
                    self.note(&["unpark", &id]);
                }
                let _ = remove_forced(&tmp);
                return Err(e.failure());
            }
            if remove_forced(&aside).is_ok() {
                self.note(&["unpark", &id]);
            }
        } else {
            if let Err(f) = self.log(&["placing", &id, &new.len().to_string()]) {
                let _ = remove_forced(&tmp);
                return Err(f);
            }
            if let Err(e) = rename_new(&tmp, &op.to) {
                let _ = remove_forced(&tmp);
                return Err(e.failure());
            }
            if !keep {
                if let Err(e) = remove_forced(src) {
                    let _ = remove_forced(&op.to);
                    return Err(Failure::Io(IoFailure::new(Action::Delete, &e)));
                }
            }
        }
        self.add_bytes(op.size);
        Ok(())
    }

    /// Removes source folders the run left empty, deepest first, then their parents
    /// left empty; never the root, a destination folder, a kept folder, any of their
    /// parents, or a drive's root.
    fn remove_empty(&mut self, options: &ExecOptions) -> Vec<PathBuf> {
        let plan = self.plan;
        let mut protected: HashSet<String> = HashSet::new();
        let mut protect = |p: &Path| {
            let mut d = Some(p);
            while let Some(x) = d {
                if x.as_os_str().is_empty() || !protected.insert(dir_key(x)) {
                    break;
                }
                d = x.parent();
            }
        };
        protect(&plan.root);
        for k in &options.keep {
            protect(k);
        }
        for op in &plan.ops {
            if let Some(d) = op.to.parent() {
                protect(d);
            }
        }
        let mut heap: BinaryHeap<(usize, String, PathBuf)> = BinaryHeap::new();
        let mut seen: HashSet<String> = HashSet::new();
        let mut push = |heap: &mut BinaryHeap<(usize, String, PathBuf)>, d: &Path| {
            let key = dir_key(d);
            if seen.insert(key.clone()) {
                heap.push((d.components().count(), key, d.to_path_buf()));
            }
        };
        for (op, outcome) in plan.ops.iter().zip(&self.outcomes) {
            if *outcome == Outcome::Done {
                if let Some(d) = op.from.parent() {
                    push(&mut heap, d);
                }
            }
        }
        let mut removed = Vec::new();
        while let Some((_, key, dir)) = heap.pop() {
            let Some(parent) = dir.parent() else {
                continue;
            };
            if protected.contains(&key) || parent.as_os_str().is_empty() || !is_empty_dir(&dir) {
                continue;
            }
            if self.log(&["rmdir", &path_text(&dir)]).is_err() {
                break;
            }
            if fs::remove_dir(&dir).is_ok() {
                removed.push(dir.clone());
                push(&mut heap, parent);
            }
        }
        removed
    }
}

fn is_empty_dir(dir: &Path) -> bool {
    fs::read_dir(dir).is_ok_and(|mut r| r.next().is_none())
}

/// The times of `meta` for a copy.
pub(super) fn times_of(meta: &fs::Metadata) -> FileTimes {
    let mut times = FileTimes::new();
    if let Ok(t) = meta.modified() {
        times = times.set_modified(t);
    }
    if let Ok(t) = meta.accessed() {
        times = times.set_accessed(t);
    }
    if let Ok(t) = meta.created() {
        times = times.set_created(t);
    }
    times
}

/// A read-only source makes a read-only copy.
pub(super) fn copy_read_only(src: &Path, dst: &Path) {
    if let Ok(meta) = fs::metadata(src) {
        if meta.permissions().readonly() {
            let _ = fs::set_permissions(dst, meta.permissions());
        }
    }
}

/// Why [`rename_new`] did not place a file.
#[derive(Debug)]
pub(super) enum Place {
    /// The destination exists.
    Taken,
    Io(Action, io::Error),
}

impl Place {
    pub fn failure(&self) -> Failure {
        match self {
            Place::Taken => Failure::Occupied,
            Place::Io(_, e) if e.kind() == ErrorKind::NotFound => Failure::SourceMissing,
            Place::Io(a, e) => Failure::Io(IoFailure::new(*a, e)),
        }
    }
}

/// Moves `from` to `to` only when `to` is free: the name is taken with an exclusive
/// create first, so the rename (which would replace an existing file) replaces only
/// that empty placeholder. Not for case-only renames (the placeholder cannot be made).
pub(super) fn rename_new(from: &Path, to: &Path) -> Result<(), Place> {
    match OpenOptions::new().write(true).create_new(true).open(to) {
        Ok(f) => drop(f),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => return Err(Place::Taken),
        Err(e) => return Err(Place::Io(Action::Rename, e)),
    }
    let mut tries = 0;
    loop {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) if tries < 4 && e.raw_os_error().is_some_and(|c| BUSY.contains(&c)) => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(25 * tries));
            }
            Err(e) => {
                let _ = fs::remove_file(to);
                return Err(Place::Io(Action::Rename, e));
            }
        }
    }
}

/// A rename failed because the two paths are on different volumes.
pub(super) fn crosses_devices(e: &io::Error) -> bool {
    e.kind() == ErrorKind::CrossesDevices || e.raw_os_error() == Some(NOT_SAME_DEVICE)
}

/// Deletes a file, clearing its read-only attribute when that is what stops it.
pub(super) fn remove_forced(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(e) if e.kind() == ErrorKind::PermissionDenied => {
            let meta = fs::symlink_metadata(path)?;
            let mut perms = meta.permissions();
            if !perms.readonly() {
                return Err(e);
            }
            #[allow(clippy::permissions_set_readonly_false)]
            perms.set_readonly(false);
            fs::set_permissions(path, perms)?;
            fs::remove_file(path)
        }
        r => r,
    }
}

/// Writes `bytes` to the new file `path`, synced.
pub(super) fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut f = OpenOptions::new().write(true).create_new(true).open(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

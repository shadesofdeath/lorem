//! Library scanning (README §10.2).
//!
//! [`scan`] walks the library folders without recursion, skips tag reading for files
//! whose `(size, mtime)` did not change, reads the others on a small worker pool and
//! writes them [`BATCH`] rows per transaction; rows whose files vanished are marked
//! missing. [`update_paths`] applies the folder watcher's batched changes the same way.
//!
//! Both run on the calling (background) thread and write through the given [`Db`];
//! only tag reading fans out, to `min(4, cores − 1)` scoped threads in background mode.
//!
//! * A vanished row and a new file with the same file name, size and mtime are one
//!   file that moved: the row takes the new path and keeps its id, `added` time and
//!   statistics, so renaming or reorganising folders loses nothing, even when the
//!   watcher was not running.
//! * Folders that cannot be read (a disconnected drive, access denied) never mark their
//!   rows missing. Directory links are not followed (no cycles); file links are.

use super::db::{self, Db, RowState};
use super::query;
use super::track::TrackInfo;
use crate::tags::read as tags;
use std::cmp::Ordering as Order;
use std::collections::HashMap;
use std::iter::Peekable;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::UNIX_EPOCH;

/// Rows per write transaction.
pub const BATCH: usize = 500;
/// Error of a scan stopped by its cancel flag. Batches written before stay; missing
/// files are only marked by a complete scan.
pub const CANCELLED: &str = "scan cancelled";
/// Progress is reported at least this often (files).
const PROGRESS_STEP: usize = 100;
/// Upper bound of the tag reading pool (README §5.1).
const MAX_WORKERS: usize = 4;

/// Scan progress: `total` is the number of audio files found.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub done: usize,
    pub total: usize,
}

/// What a scan or an update changed.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScanResult {
    /// New rows.
    pub added: usize,
    /// Rows whose tags were read again or whose file moved.
    pub updated: usize,
    /// Files whose `(size, mtime)` matched their row.
    pub unchanged: usize,
    /// Rows newly marked missing.
    pub missing: usize,
    /// (path, reason) of files and folders that could not be read.
    pub errors: Vec<(String, String)>,
}

/// Scans the library folders `roots`: new and changed files are read and stored with
/// `in_library = 1`, unchanged ones are skipped, rows below a root whose file is gone
/// become missing as of `now_unix`. Roots that do not exist are reported in `errors`
/// and leave their rows alone. `progress` runs on the calling thread, at least every
/// 100 files and once at the end. Returns `Err(CANCELLED)` when `cancel` is set.
pub fn scan(
    db: &mut Db,
    roots: &[PathBuf],
    now_unix: i64,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Progress),
) -> Result<ScanResult, String> {
    let mut result = ScanResult::default();
    let mut trees = Vec::new();
    let mut found = 0;
    for root in prepare_roots(roots) {
        if !Path::new(&root).is_dir() {
            result.errors.push((root, "folder not found".into()));
            continue;
        }
        let tree = walk(&root, cancel, &mut |n| {
            progress(Progress {
                done: 0,
                total: found + n,
            })
        })?;
        found += tree.files.len();
        trees.push((root, tree));
    }
    let mut plan = Plan::default();
    for (root, tree) in trees {
        check_cancel(cancel)?;
        result.errors.extend(failed_folders(&tree));
        merge(db, &root, tree, true, &mut plan)?;
    }
    check_cancel(cancel)?;
    execute(db, plan, now_unix, cancel, progress, &mut result)?;
    Ok(result)
}

/// Applies a batch of folder watcher events below the library folders `roots`:
///
/// * `changed`: files are read again when their `(size, mtime)` changed; new files
///   below a root are added; folders are rescanned; paths that no longer exist count
///   as removed.
/// * `removed`: rows at the path or below it (a folder) become missing.
/// * `renamed`: rows of the old file or folder take the new path and keep their id
///   and statistics; a file renamed to a non-audio name counts as removed.
pub fn update_paths(
    db: &mut Db,
    roots: &[PathBuf],
    changed: &[PathBuf],
    removed: &[PathBuf],
    renamed: &[(PathBuf, PathBuf)],
    now_unix: i64,
) -> Result<ScanResult, String> {
    let roots = prepare_roots(roots);
    let in_library = |path: &str| {
        roots
            .iter()
            .any(|r| r.eq_ignore_ascii_case(path) || db::is_under(path, r))
    };
    let mut result = ScanResult::default();
    let mut plan = Plan::default();
    let mut check: Vec<String> = Vec::new();
    for (old, new) in renamed {
        let (Some(old), Some(new)) = (path_text(old), path_text(new)) else {
            continue;
        };
        let target = Path::new(&new);
        if target.is_dir() || tags::is_audio(target) {
            let moved = db.rename_path(&old, &new)?;
            result.updated += moved;
            if moved == 0 {
                check.push(new);
            }
        } else {
            plan.gone.extend(db.rows_at_or_under(&old)?);
        }
    }
    for path in removed.iter().filter_map(|p| path_text(p)) {
        if Path::new(&path).exists() {
            // Re-created since: look at what is there now.
            check.push(path);
        } else {
            plan.gone.extend(db.rows_at_or_under(&path)?);
        }
    }
    check.extend(changed.iter().filter_map(|p| path_text(p)));
    check.sort_unstable_by(|a, b| cmp_nocase(a, b));
    check.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
    let never = AtomicBool::new(false);
    for path in check {
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_dir() => {
                let tree = walk(&path, &never, &mut |_| {})?;
                result.errors.extend(failed_folders(&tree));
                let library = in_library(&path);
                merge(db, &path, tree, library, &mut plan)?;
            }
            Ok(meta) => {
                if meta.is_file() && tags::is_audio(Path::new(&path)) {
                    let library = in_library(&path);
                    let file = Found {
                        size: file_size(&meta),
                        mtime: mtime_of(&meta),
                        path,
                    };
                    check_file(db, file, library, &mut plan)?;
                }
            }
            Err(_) => plan.gone.extend(db.rows_at_or_under(&path)?),
        }
    }
    execute(db, plan, now_unix, &never, &mut |_| {}, &mut result)?;
    Ok(result)
}

/// An audio file found on disk.
struct Found {
    path: String,
    size: i64,
    mtime: i64,
}

/// A file whose tags must be read.
struct Job {
    file: Found,
    /// No row yet.
    new: bool,
    /// Stored with `in_library = 1`.
    library: bool,
}

/// What a scan or an update decided to do.
#[derive(Default)]
struct Plan {
    reads: Vec<Job>,
    /// (row id, in library) of rows whose file is present.
    found: Vec<(i64, bool)>,
    /// Rows whose stored path changes (case-only renames, moves).
    renames: Vec<(i64, String)>,
    /// Rows whose file is not on disk (newly or already missing).
    gone: Vec<RowState>,
    unchanged: usize,
}

/// The audio files below a folder.
struct Tree {
    files: Vec<Found>,
    /// Folders that could not be listed: rows below them are left alone.
    failed: Vec<String>,
}

/// Lists the audio files below `dir` with an explicit stack. Hidden system folders
/// (`$RECYCLE.BIN`, `System Volume Information`) and directory links are skipped.
fn walk(dir: &str, cancel: &AtomicBool, found: &mut dyn FnMut(usize)) -> Result<Tree, String> {
    let mut tree = Tree {
        files: Vec::new(),
        failed: Vec::new(),
    };
    let mut stack = vec![PathBuf::from(dir)];
    while let Some(dir) = stack.pop() {
        check_cancel(cancel)?;
        let Ok(entries) = std::fs::read_dir(&dir) else {
            tree.failed.extend(path_text(&dir));
            continue;
        };
        for entry in entries {
            let Ok(entry) = entry else {
                // The listing broke off: treat the folder as unreadable.
                tree.failed.extend(path_text(&dir));
                break;
            };
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if kind.is_dir() {
                if !is_hidden_system(&entry) {
                    stack.push(path);
                }
                continue;
            }
            if !tags::is_audio(&path) {
                continue;
            }
            let meta = if kind.is_symlink() {
                std::fs::metadata(&path)
            } else {
                entry.metadata()
            };
            let (Ok(meta), Some(text)) = (meta, path_text(&path)) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            tree.files.push(Found {
                path: text,
                size: file_size(&meta),
                mtime: mtime_of(&meta),
            });
            if tree.files.len().is_multiple_of(PROGRESS_STEP) {
                found(tree.files.len());
            }
        }
    }
    Ok(tree)
}

#[cfg(windows)]
fn is_hidden_system(entry: &std::fs::DirEntry) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN_SYSTEM: u32 = 0x2 | 0x4;
    entry
        .metadata()
        .is_ok_and(|m| m.file_attributes() & HIDDEN_SYSTEM == HIDDEN_SYSTEM)
}

#[cfg(not(windows))]
fn is_hidden_system(_entry: &std::fs::DirEntry) -> bool {
    false
}

fn failed_folders(tree: &Tree) -> impl Iterator<Item = (String, String)> + '_ {
    tree.failed
        .iter()
        .map(|dir| (dir.clone(), "cannot read folder".to_owned()))
}

/// Matches the files of `tree` with the stored rows below `root`. Both sides go in
/// NOCASE path order (the database's `ORDER BY path`), so this is a single merge pass.
/// New files are only taken when `library` is set.
fn merge(db: &Db, root: &str, tree: Tree, library: bool, plan: &mut Plan) -> Result<(), String> {
    let Tree { mut files, failed } = tree;
    files.sort_unstable_by(|a, b| cmp_nocase(&a.path, &b.path));
    files.dedup_by(|a, b| a.path.eq_ignore_ascii_case(&b.path));
    let mut merger = Merger {
        files: files.into_iter().peekable(),
        failed,
        library,
    };
    let mut group: Vec<RowState> = Vec::new();
    db.rows_under(root, &mut |row| {
        if group
            .first()
            .is_some_and(|g| !g.path.eq_ignore_ascii_case(&row.path))
        {
            merger.rows(std::mem::take(&mut group), plan);
        }
        group.push(row);
        Ok(())
    })?;
    merger.rows(group, plan);
    merger.finish(plan);
    Ok(())
}

struct Merger {
    files: Peekable<std::vec::IntoIter<Found>>,
    failed: Vec<String>,
    library: bool,
}

impl Merger {
    /// Handles the stored rows of one path (all its subsongs).
    fn rows(&mut self, rows: Vec<RowState>, plan: &mut Plan) {
        let Some(first) = rows.first() else {
            return;
        };
        while let Some(file) = self
            .files
            .next_if(|f| cmp_nocase(&f.path, &first.path) == Order::Less)
        {
            self.new_file(file, plan);
        }
        let matched = self
            .files
            .next_if(|f| f.path.eq_ignore_ascii_case(&first.path));
        match matched {
            Some(file) => classify(rows, file, self.library, plan),
            None => {
                let unreadable = self.failed.iter().any(|d| db::is_under(&first.path, d));
                if !unreadable {
                    plan.gone.extend(rows);
                }
            }
        }
    }

    fn new_file(&self, file: Found, plan: &mut Plan) {
        if self.library {
            plan.reads.push(Job {
                file,
                new: true,
                library: true,
            });
        }
    }

    fn finish(mut self, plan: &mut Plan) {
        while let Some(file) = self.files.next() {
            self.new_file(file, plan);
        }
    }
}

/// Checks one file against its rows (none for a new file).
fn check_file(db: &Db, file: Found, library: bool, plan: &mut Plan) -> Result<(), String> {
    let rows = db.rows_at(&file.path)?;
    if rows.is_empty() {
        if library {
            plan.reads.push(Job {
                file,
                new: true,
                library,
            });
        }
    } else {
        classify(rows, file, library, plan);
    }
    Ok(())
}

/// Decides what to do with a file that has stored rows (`rows` share its path).
fn classify(rows: Vec<RowState>, file: Found, library: bool, plan: &mut Plan) {
    let needs_flags = |r: &RowState| r.missing || (library && !r.in_library);
    for row in rows.iter().filter(|r| r.path != file.path) {
        // Same file, different letter case: store the name as it is now.
        plan.renames.push((row.id, file.path.clone()));
    }
    let unchanged = match rows.iter().find(|r| r.subsong == 0) {
        Some(main) => main.size == file.size && main.mtime == file.mtime,
        // Only CUE sub-tracks are stored for this file: nothing to read.
        None => true,
    };
    if unchanged {
        plan.unchanged += 1;
        plan.found.extend(
            rows.iter()
                .filter(|r| needs_flags(r))
                .map(|r| (r.id, library)),
        );
    } else {
        // The subsong 0 row is refreshed by the upsert; the others only get flags.
        plan.found.extend(
            rows.iter()
                .filter(|r| r.subsong != 0 && needs_flags(r))
                .map(|r| (r.id, library)),
        );
        plan.reads.push(Job {
            file,
            new: false,
            library,
        });
    }
}

/// Carries out a plan: moves, flags, tag reading in batches, missing rows.
fn execute(
    db: &mut Db,
    mut plan: Plan,
    now_unix: i64,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(Progress),
    result: &mut ScanResult,
) -> Result<(), String> {
    let total = plan.unchanged + plan.reads.len();
    plan.gone.sort_unstable_by_key(|r| r.id);
    plan.gone.dedup_by_key(|r| r.id);
    let moved = pair_moves(&mut plan);
    db.apply_moves(&plan.renames)?;
    db.mark_found(&plan.found)?;
    result.unchanged += plan.unchanged;
    result.updated += moved;
    let mut done = plan.unchanged + moved;
    progress(Progress { done, total });
    let jobs = std::mem::take(&mut plan.reads);
    read_and_store(db, &jobs, now_unix, cancel, result, &mut |n| {
        done += n;
        if done.is_multiple_of(PROGRESS_STEP) {
            progress(Progress { done, total });
        }
    })?;
    let gone: Vec<i64> = plan
        .gone
        .iter()
        .filter(|r| !r.missing)
        .map(|r| r.id)
        .collect();
    result.missing += db.mark_missing(&gone, now_unix)?;
    progress(Progress { done: total, total });
    Ok(())
}

/// Treats new files that match a vanished path (same file name, size and mtime) as
/// moves: all rows of that path go to `renames` and `found`, the file leaves `reads`.
/// Returns the number of files moved.
fn pair_moves(plan: &mut Plan) -> usize {
    if plan.gone.is_empty() || !plan.reads.iter().any(|j| j.new) {
        return 0;
    }
    // Vanished paths, each with the indices of its rows in `gone`.
    let mut groups: Vec<Vec<usize>> = Vec::new();
    let mut group_of: HashMap<String, usize> = HashMap::new();
    for (i, row) in plan.gone.iter().enumerate() {
        let g = *group_of
            .entry(row.path.to_ascii_lowercase())
            .or_insert_with(|| {
                groups.push(Vec::new());
                groups.len() - 1
            });
        groups[g].push(i);
    }
    let mut by_key: HashMap<(String, i64, i64), Vec<usize>> = HashMap::new();
    for (g, rows) in groups.iter().enumerate() {
        let Some(row) = rows.first().map(|&i| &plan.gone[i]) else {
            continue;
        };
        if row.size > 0 {
            by_key
                .entry(move_key(&row.path, row.size, row.mtime))
                .or_default()
                .push(g);
        }
    }
    let mut taken = vec![false; plan.gone.len()];
    let mut moved = 0;
    for job in std::mem::take(&mut plan.reads) {
        let group = if job.new {
            by_key
                .get_mut(&move_key(&job.file.path, job.file.size, job.file.mtime))
                .and_then(Vec::pop)
        } else {
            None
        };
        let Some(g) = group else {
            plan.reads.push(job);
            continue;
        };
        for &i in &groups[g] {
            taken[i] = true;
            plan.renames.push((plan.gone[i].id, job.file.path.clone()));
            plan.found.push((plan.gone[i].id, job.library));
        }
        moved += 1;
    }
    let mut i = 0;
    plan.gone.retain(|_| {
        let keep = !taken[i];
        i += 1;
        keep
    });
    moved
}

fn move_key(path: &str, size: i64, mtime: i64) -> (String, i64, i64) {
    (query::file_name(path).to_ascii_lowercase(), size, mtime)
}

/// Reads the tags of `jobs` and stores them [`BATCH`] rows per transaction. What was
/// read is stored even when the scan is cancelled or a write fails.
fn read_and_store(
    db: &mut Db,
    jobs: &[Job],
    now_unix: i64,
    cancel: &AtomicBool,
    result: &mut ScanResult,
    step: &mut dyn FnMut(usize),
) -> Result<(), String> {
    if jobs.is_empty() {
        return Ok(());
    }
    let mut library: Vec<TrackInfo> = Vec::with_capacity(BATCH.min(jobs.len()));
    let mut other: Vec<TrackInfo> = Vec::new();
    let read = read_tags(jobs, cancel, &mut |i, read| {
        let Some(job) = jobs.get(i) else {
            return Ok(());
        };
        match read {
            Ok(mut t) => {
                // The walk's values, so that the next walk compares like with like.
                t.size = job.file.size.max(0) as u64;
                t.mtime = job.file.mtime;
                t.added = now_unix;
                if job.new {
                    result.added += 1;
                } else {
                    result.updated += 1;
                }
                let batch = if job.library {
                    &mut library
                } else {
                    &mut other
                };
                batch.push(t);
                if batch.len() >= BATCH {
                    db.upsert_tracks(batch, job.library)?;
                    batch.clear();
                }
            }
            Err(e) => result.errors.push((job.file.path.clone(), e)),
        }
        step(1);
        Ok(())
    });
    let stored = db
        .upsert_tracks(&library, true)
        .and_then(|_| db.upsert_tracks(&other, false));
    read?;
    stored?;
    check_cancel(cancel)
}

/// Hands a read result (job index, tags) to the calling thread.
type Deliver<'a> = dyn FnMut(usize, Result<TrackInfo, String>) -> Result<(), String> + 'a;

/// Reads the tags of `jobs` on up to [`MAX_WORKERS`] threads; `deliver` runs on the
/// calling thread, in completion order. Stops early on cancel or when `deliver` fails.
fn read_tags(jobs: &[Job], cancel: &AtomicBool, deliver: &mut Deliver<'_>) -> Result<(), String> {
    let read_here = |deliver: &mut Deliver<'_>| -> Result<(), String> {
        for (i, job) in jobs.iter().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            deliver(i, tags::read(Path::new(&job.file.path)))?;
        }
        Ok(())
    };
    let workers = worker_count(jobs.len());
    if workers <= 1 {
        return read_here(deliver);
    }
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    std::thread::scope(|s| {
        let (tx, rx) = mpsc::sync_channel(BATCH * 2);
        let mut spawned = 0;
        for _ in 0..workers {
            let tx = tx.clone();
            let (next, stop) = (&next, &stop);
            let worker = move || {
                crate::sys::process::enter_background_mode();
                while !cancel.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = jobs.get(i) else {
                        break;
                    };
                    if tx.send((i, tags::read(Path::new(&job.file.path)))).is_err() {
                        break;
                    }
                }
            };
            let builder = std::thread::Builder::new().name("library-scan".into());
            if builder.spawn_scoped(s, worker).is_ok() {
                spawned += 1;
            }
        }
        drop(tx);
        if spawned == 0 {
            return read_here(deliver);
        }
        for (i, read) in rx {
            if let Err(e) = deliver(i, read) {
                // Dropping the receiver unblocks the workers.
                stop.store(true, Ordering::Relaxed);
                return Err(e);
            }
        }
        Ok(())
    })
}

/// `min(4, cores − 1)` threads, fewer for short lists (one means the calling thread).
fn worker_count(jobs: usize) -> usize {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    cores
        .saturating_sub(1)
        .clamp(1, MAX_WORKERS)
        .min(jobs.div_ceil(16))
}

/// Normalised roots without duplicates; a root inside another root is dropped.
fn prepare_roots(roots: &[PathBuf]) -> Vec<String> {
    let mut list: Vec<String> = roots
        .iter()
        .filter_map(|r| path_text(r))
        .filter(|r| !r.is_empty())
        .collect();
    list.sort_by_key(String::len);
    let mut out: Vec<String> = Vec::new();
    for root in list {
        if !out
            .iter()
            .any(|o| o.eq_ignore_ascii_case(&root) || db::is_under(&root, o))
        {
            out.push(root);
        }
    }
    out
}

/// The database text of a path; `None` for names that are not valid Unicode.
fn path_text(path: &Path) -> Option<String> {
    path.to_str().map(db::normalize_path)
}

/// SQLite's NOCASE order: bytes compared after folding ASCII letters.
fn cmp_nocase(a: &str, b: &str) -> Order {
    a.bytes()
        .map(|c| c.to_ascii_lowercase())
        .cmp(b.bytes().map(|c| c.to_ascii_lowercase()))
}

fn file_size(meta: &std::fs::Metadata) -> i64 {
    i64::try_from(meta.len()).unwrap_or(i64::MAX)
}

/// Whole seconds, as `tags::read` stores them.
fn mtime_of(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64)
}

fn check_cancel(cancel: &AtomicBool) -> Result<(), String> {
    if cancel.load(Ordering::Relaxed) {
        Err(CANCELLED.to_owned())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::fixtures::{write_wav, Pcm};
    use crate::library::query::compile;

    const NOW: i64 = 1_800_000_000;

    /// A temporary folder, removed on drop.
    struct Temp(PathBuf);

    impl Temp {
        fn new(tag: &str) -> Temp {
            let dir = std::env::temp_dir().join(format!("lorem-scan-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("temp dir");
            Temp(dir)
        }

        fn at(&self, rel: &str) -> PathBuf {
            self.0.join(rel)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A short silent WAV; `frames` sets its size.
    fn wav(path: &Path, frames: usize) {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).expect("dir");
        }
        write_wav(path, 8000, 1, Pcm::I16, &vec![0.0; frames]).expect("wav");
    }

    fn text(path: &Path) -> String {
        path.to_str().expect("utf-8 path").to_owned()
    }

    fn run(db: &mut Db, roots: &[PathBuf]) -> ScanResult {
        scan(db, roots, NOW, &AtomicBool::new(false), &mut |_| {}).expect("scan")
    }

    fn update(
        db: &mut Db,
        roots: &[PathBuf],
        changed: &[PathBuf],
        removed: &[PathBuf],
        renamed: &[(PathBuf, PathBuf)],
    ) -> ScanResult {
        update_paths(db, roots, changed, removed, renamed, NOW).expect("update")
    }

    fn row(db: &Db, path: &Path) -> Option<(i64, TrackInfo)> {
        db.track_by_path(&text(path), 0).expect("lookup")
    }

    /// Paths of the library tracks, sorted.
    fn library(db: &Db) -> Vec<String> {
        let q = compile("", NOW).expect("compile");
        db.search(&q, Some(("path", false)))
            .expect("search")
            .into_iter()
            .map(|(_, t)| t.path)
            .collect()
    }

    #[test]
    fn nocase_order_matches_sqlite() {
        let words = [
            r"a b\x", "a.flac", r"a\y", r"B\z", "_x", "Zeta", "ä", "a", "A B C", "[x", "^", "`x",
            "{", "~", "a]", r"a\", "Ab", "aC", "ı", "İ", "0", "9z",
        ];
        let conn = rusqlite::Connection::open_in_memory().expect("open");
        conn.execute_batch("CREATE TABLE t(v TEXT COLLATE NOCASE)")
            .expect("table");
        for w in words {
            conn.execute("INSERT INTO t VALUES (?1)", [w])
                .expect("insert");
        }
        let mut stmt = conn.prepare("SELECT v FROM t ORDER BY v").expect("prepare");
        let sqlite: Vec<String> = stmt
            .query_map([], |r| r.get(0))
            .expect("query")
            .collect::<rusqlite::Result<_>>()
            .expect("rows");
        let mut ours: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
        ours.sort_by(|a, b| cmp_nocase(a, b));
        assert_eq!(ours, sqlite);
    }

    #[test]
    fn roots_are_normalised_and_nested_ones_dropped() {
        let roots: Vec<PathBuf> = [
            r"C:/Music/",
            r"c:\music\Jazz",
            r"C:\Music2",
            r"D:\",
            r"C:\MUSIC",
        ]
        .iter()
        .map(PathBuf::from)
        .collect();
        assert_eq!(
            prepare_roots(&roots),
            vec![r"D:\", r"C:\Music", r"C:\Music2"]
        );
    }

    #[test]
    fn scan_adds_skips_rereads_and_marks_missing() {
        let tmp = Temp::new("basic");
        let one = tmp.at(r"Artist\Album\01.wav");
        let two = tmp.at(r"Artist\Album\02.wav");
        let other = tmp.at(r"Other\x.WAV");
        for path in [&one, &two, &other] {
            wav(path, 80);
        }
        std::fs::write(tmp.at(r"Artist\Album\cover.jpg"), b"jpg").expect("jpg");
        std::fs::write(tmp.at("notes.txt"), b"x").expect("txt");
        let mut db = Db::open_in_memory().expect("open");
        let roots = vec![tmp.0.clone()];
        let added = ScanResult {
            added: 3,
            ..ScanResult::default()
        };
        assert_eq!(run(&mut db, &roots), added);
        assert_eq!(library(&db), vec![text(&one), text(&two), text(&other)]);
        let (id, t) = row(&db, &one).expect("row");
        assert_eq!(
            (t.codec.as_str(), t.samplerate, t.channels, t.bits, t.added),
            ("PCM", 8000, 1, 16, NOW)
        );
        // Unchanged files are not read again: an edited title survives a rescan.
        let edited = TrackInfo {
            title: "Edited".into(),
            ..t
        };
        db.upsert_tracks(&[edited], true).expect("edit");
        let unchanged = ScanResult {
            unchanged: 3,
            ..ScanResult::default()
        };
        assert_eq!(run(&mut db, &roots), unchanged);
        assert_eq!(row(&db, &one).map(|(_, t)| t.title), Some("Edited".into()));
        // A new size means new tags.
        wav(&one, 160);
        let updated = ScanResult {
            updated: 1,
            unchanged: 2,
            ..ScanResult::default()
        };
        assert_eq!(run(&mut db, &roots), updated);
        assert_eq!(
            row(&db, &one).map(|(i, t)| (i, t.title)),
            Some((id, String::new()))
        );
        // Deleted files become missing, once.
        std::fs::remove_file(&two).expect("delete");
        let gone = ScanResult {
            unchanged: 2,
            missing: 1,
            ..ScanResult::default()
        };
        assert_eq!(run(&mut db, &roots), gone);
        let still = ScanResult {
            unchanged: 2,
            ..ScanResult::default()
        };
        assert_eq!(run(&mut db, &roots), still);
        assert_eq!(library(&db), vec![text(&one), text(&other)]);
        // A file that comes back keeps its row.
        let (two_id, _) = row(&db, &two).expect("missing rows stay");
        wav(&two, 80);
        let back = run(&mut db, &roots);
        assert_eq!(
            (back.added, back.missing, back.updated + back.unchanged),
            (0, 0, 3)
        );
        assert_eq!(row(&db, &two).map(|(i, _)| i), Some(two_id));
        assert_eq!(library(&db).len(), 3);
    }

    #[test]
    fn moved_folders_keep_ids_and_statistics() {
        let tmp = Temp::new("moves");
        let a = tmp.at(r"lib\Old\01.wav");
        let b = tmp.at(r"lib\Old\02.wav");
        wav(&a, 80);
        wav(&b, 96);
        let mut db = Db::open_in_memory().expect("open");
        let roots = vec![tmp.at("lib")];
        run(&mut db, &roots);
        let (a_id, a_track) = row(&db, &a).expect("a");
        let (b_id, b_track) = row(&db, &b).expect("b");
        db.record_play(&a_track.key(), NOW).expect("play");
        db.set_rating(&b_track.key(), 5).expect("rate");
        std::fs::create_dir_all(tmp.at(r"lib\Artist")).expect("dir");
        std::fs::rename(tmp.at(r"lib\Old"), tmp.at(r"lib\Artist\New")).expect("move");
        let moved = ScanResult {
            updated: 2,
            ..ScanResult::default()
        };
        assert_eq!(run(&mut db, &roots), moved);
        let (id, t) = row(&db, &tmp.at(r"lib\Artist\New\01.wav")).expect("moved a");
        assert_eq!((id, t.play_count, t.added), (a_id, 1, a_track.added));
        let (id, t) = row(&db, &tmp.at(r"lib\Artist\New\02.wav")).expect("moved b");
        assert_eq!((id, t.rating), (b_id, 5));
        assert!(row(&db, &a).is_none());
        assert_eq!(library(&db).len(), 2);
    }

    #[test]
    fn case_only_renames_update_the_stored_name() {
        let tmp = Temp::new("case");
        let old = tmp.at("song.wav");
        wav(&old, 80);
        let mut db = Db::open_in_memory().expect("open");
        let roots = vec![tmp.0.clone()];
        run(&mut db, &roots);
        let (id, t) = row(&db, &old).expect("row");
        db.record_play(&t.key(), NOW).expect("play");
        let new = tmp.at("Song.WAV");
        std::fs::rename(&old, &new).expect("rename");
        let unchanged = ScanResult {
            unchanged: 1,
            ..ScanResult::default()
        };
        assert_eq!(run(&mut db, &roots), unchanged);
        let (same, t) = row(&db, &new).expect("row");
        assert_eq!((same, t.path, t.play_count), (id, text(&new), 1));
    }

    #[test]
    fn unreadable_roots_keep_their_rows() {
        let tmp = Temp::new("offline");
        wav(&tmp.at(r"lib\a.wav"), 80);
        let mut db = Db::open_in_memory().expect("open");
        let roots = vec![tmp.at("lib")];
        run(&mut db, &roots);
        std::fs::rename(tmp.at("lib"), tmp.at("unplugged")).expect("rename");
        let r = run(&mut db, &roots);
        assert_eq!(
            r.errors,
            vec![(text(&tmp.at("lib")), "folder not found".to_owned())]
        );
        assert_eq!((r.missing, library(&db).len()), (0, 1));
    }

    #[test]
    fn cancelling_keeps_rows_and_marks_nothing_missing() {
        let tmp = Temp::new("cancel");
        let file = |i: usize| tmp.at(&format!(r"lib\{i:02}.wav"));
        for i in 0..40 {
            wav(&file(i), 80);
        }
        let mut db = Db::open_in_memory().expect("open");
        let roots = vec![tmp.at("lib")];
        let cancelled = scan(&mut db, &roots, NOW, &AtomicBool::new(true), &mut |_| {});
        assert_eq!(cancelled, Err(CANCELLED.to_owned()));
        assert!(library(&db).is_empty());
        run(&mut db, &roots);
        for i in 0..5 {
            std::fs::remove_file(file(i)).expect("delete");
        }
        wav(&tmp.at(r"lib\new.wav"), 80);
        // Cancelled once the files are counted.
        let cancel = AtomicBool::new(false);
        let cancelled = scan(&mut db, &roots, NOW, &cancel, &mut |p| {
            if p.total > 0 {
                cancel.store(true, Ordering::Relaxed);
            }
        });
        assert_eq!(cancelled, Err(CANCELLED.to_owned()));
        assert_eq!(library(&db).len(), 40);
        let r = run(&mut db, &roots);
        assert_eq!((r.added, r.missing, r.unchanged), (1, 5, 35));
    }

    #[test]
    fn progress_counts_up_to_the_number_of_files() {
        let tmp = Temp::new("progress");
        for i in 0..250 {
            wav(&tmp.at(&format!(r"lib\{}\{i:03}.wav", i % 7)), 40);
        }
        let mut db = Db::open_in_memory().expect("open");
        let mut seen = Vec::new();
        let r = scan(
            &mut db,
            &[tmp.at("lib")],
            NOW,
            &AtomicBool::new(false),
            &mut |p| seen.push(p),
        )
        .expect("scan");
        assert_eq!(r.added, 250);
        assert_eq!(
            seen.last(),
            Some(&Progress {
                done: 250,
                total: 250
            })
        );
        assert!(
            seen.contains(&Progress {
                done: 0,
                total: 100
            }),
            "walk: {seen:?}"
        );
        let reading: Vec<usize> = seen
            .iter()
            .filter(|p| p.total == 250)
            .map(|p| p.done)
            .collect();
        assert!(reading.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");
        assert_eq!(reading, vec![0, 100, 200, 250]);
    }

    #[test]
    fn watcher_batches_update_the_library() {
        let tmp = Temp::new("watch");
        let lib = tmp.at("lib");
        let a = lib.join("a.wav");
        let b = lib.join(r"Dir\b.wav");
        let c = lib.join(r"Dir\c.wav");
        for path in [&a, &b, &c] {
            wav(path, 80);
        }
        let mut db = Db::open_in_memory().expect("open");
        let roots = vec![lib.clone()];
        run(&mut db, &roots);
        let (a_id, t) = row(&db, &a).expect("a");
        db.record_play(&t.key(), NOW).expect("play");
        let (b_id, t) = row(&db, &b).expect("b");
        db.set_rating(&t.key(), 3).expect("rate");
        let none: &[PathBuf] = &[];
        let no_moves: &[(PathBuf, PathBuf)] = &[];

        // A new file, a changed one and an unchanged one.
        let fresh = lib.join("new.wav");
        wav(&fresh, 80);
        wav(&a, 160);
        let r = update(
            &mut db,
            &roots,
            &[fresh.clone(), a.clone(), c.clone()],
            none,
            no_moves,
        );
        let expected = ScanResult {
            added: 1,
            updated: 1,
            unchanged: 1,
            ..ScanResult::default()
        };
        assert_eq!(r, expected);
        assert_eq!(
            row(&db, &a).map(|(i, t)| (i, t.play_count)),
            Some((a_id, 1))
        );

        // A renamed file and a renamed folder.
        let a2 = lib.join("a2.wav");
        std::fs::rename(&a, &a2).expect("rename");
        let r = update(&mut db, &roots, none, none, &[(a.clone(), a2.clone())]);
        let one_updated = ScanResult {
            updated: 1,
            ..ScanResult::default()
        };
        assert_eq!(r, one_updated);
        assert_eq!(
            row(&db, &a2).map(|(i, t)| (i, t.play_count)),
            Some((a_id, 1))
        );
        let dir2 = lib.join("Dir2");
        std::fs::rename(lib.join("Dir"), &dir2).expect("rename");
        let r = update(
            &mut db,
            &roots,
            none,
            none,
            &[(lib.join("Dir"), dir2.clone())],
        );
        assert_eq!(r.updated, 2);
        assert_eq!(
            row(&db, &dir2.join("b.wav")).map(|(i, t)| (i, t.rating)),
            Some((b_id, 3))
        );

        // A removed file and a removed folder.
        std::fs::remove_file(&fresh).expect("delete");
        assert_eq!(
            update(
                &mut db,
                &roots,
                none,
                std::slice::from_ref(&fresh),
                no_moves
            )
            .missing,
            1
        );
        std::fs::remove_dir_all(&dir2).expect("delete");
        assert_eq!(
            update(&mut db, &roots, none, std::slice::from_ref(&dir2), no_moves).missing,
            2
        );
        assert_eq!(library(&db), vec![text(&a2)]);

        // A folder moved elsewhere arrives as "removed" + "changed": statistics follow.
        let x = lib.join(r"X\m.wav");
        wav(&x, 96);
        assert_eq!(
            update(&mut db, &roots, &[lib.join("X")], none, no_moves).added,
            1
        );
        let (x_id, t) = row(&db, &x).expect("x");
        db.set_rating(&t.key(), 5).expect("rate");
        std::fs::create_dir_all(lib.join("Y")).expect("dir");
        std::fs::rename(lib.join("X"), lib.join(r"Y\X")).expect("move");
        let r = update(
            &mut db,
            &roots,
            &[lib.join(r"Y\X")],
            &[lib.join("X")],
            no_moves,
        );
        assert_eq!(r, one_updated);
        let moved = row(&db, &lib.join(r"Y\X\m.wav"));
        assert_eq!(moved.map(|(i, t)| (i, t.rating)), Some((x_id, 5)));

        // Renamed to a name that is not audio, then back.
        let bak = lib.join("a2.wav.bak");
        std::fs::rename(&a2, &bak).expect("rename");
        let r = update(&mut db, &roots, none, none, &[(a2.clone(), bak.clone())]);
        assert_eq!(r.missing, 1);
        std::fs::rename(&bak, &a2).expect("rename");
        let r = update(&mut db, &roots, none, none, &[(bak.clone(), a2.clone())]);
        let unchanged = ScanResult {
            unchanged: 1,
            ..ScanResult::default()
        };
        assert_eq!(r, unchanged);
        assert_eq!(
            row(&db, &a2).map(|(i, t)| (i, t.play_count)),
            Some((a_id, 1))
        );
        assert_eq!(library(&db).len(), 2);

        // Paths outside the library folders are ignored; vanished ones count as removed.
        let outside = tmp.at("outside.wav");
        wav(&outside, 80);
        assert_eq!(
            update(&mut db, &roots, &[outside], none, no_moves),
            ScanResult::default()
        );
        std::fs::remove_file(&a2).expect("delete");
        assert_eq!(
            update(&mut db, &roots, std::slice::from_ref(&a2), none, no_moves).missing,
            1
        );
    }
}

//! Library service (§10): the database behind two background threads.
//!
//! * The writer thread owns the scanning connection: folder changes, scans (at
//!   startup, on Rescan, on watcher batches), play counts and ratings.
//! * The reader thread answers searches, autoplaylist queries, folder lists,
//!   statistics and counts on its own connection (WAL lets both run at once).
//!
//! Results come back as [`LibEvent`]s; the UI is woken with `APP_LIBRARY`.

use crate::library::db::{Db, Folder, Stats};
use crate::library::query;
use crate::library::scan::{self, Progress, ScanResult};
use crate::library::track::TrackInfo;
use crate::library::watch::{Changes, LibraryWatcher};
use crate::sys::window::Poster;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;

/// `WM_APP` message id: library results are waiting in [`Library::take`].
pub const APP_LIBRARY: u32 = 4;
/// Missing files are removed after this many days (§10.2).
const PURGE_DAYS: i64 = 30;

/// What the library reports back to the UI.
#[derive(Debug)]
pub enum LibEvent {
    /// Scan progress (`Scanning library… done / total`).
    Progress(Progress),
    /// A scan or a watcher batch finished.
    Scanned(ScanResult),
    /// Library contents changed: autoplaylists and counts are stale.
    Changed,
    Folders(Vec<Folder>),
    Counts(u64, u64),
    /// Results of [`Library::search`] number `seq`.
    Search {
        seq: u64,
        result: Result<Vec<TrackInfo>, String>,
    },
    /// New contents of autoplaylist `playlist` (file id).
    Auto {
        playlist: u32,
        result: Result<Vec<TrackInfo>, String>,
    },
    /// Play statistics for tracks shown in playlists (`path#subsong` keys).
    Stats(HashMap<String, Stats>),
    /// Groups of the library tree (layout B) in `view`.
    Tree {
        view: crate::library::tree::View,
        entries: Vec<crate::library::tree::Entry>,
    },
    /// Tracks of a tree node, request number `seq` (library order).
    TreeTracks {
        seq: u64,
        tracks: Vec<TrackInfo>,
    },
    /// Something failed (status bar message).
    Error(String),
}

enum WriteCmd {
    Rescan,
    AddFolder(String),
    RemoveFolder(String),
    SetWatch(bool),
    Batch(Changes),
    RecordPlay {
        key: String,
        when: i64,
    },
    SetRating {
        keys: Vec<String>,
        rating: u8,
    },
    /// Fresh information of files whose tags were written.
    Tagged(Vec<TrackInfo>),
    Quit,
}

enum ReadCmd {
    Search {
        seq: u64,
        query: String,
        order: Option<(String, bool)>,
    },
    Auto {
        playlist: u32,
        query: String,
        sort: String,
    },
    Folders,
    Counts,
    /// Answered once the writer applied the first `after` play counts / ratings
    /// (a read never undoes a rating the UI already shows).
    Stats {
        keys: Vec<String>,
        after: u64,
    },
    Tree(crate::library::tree::View),
    TreeTracks {
        seq: u64,
        pick: crate::library::tree::Pick,
    },
    Quit,
}

/// Handle owned by the UI thread.
pub struct Library {
    write: Sender<WriteCmd>,
    read: Sender<ReadCmd>,
    events: Receiver<LibEvent>,
    writer_thread: Option<JoinHandle<()>>,
    reader_thread: Option<JoinHandle<()>>,
    cancel: Arc<AtomicBool>,
    /// Set while an `APP_LIBRARY` wake-up is queued.
    posted: Arc<AtomicBool>,
    /// Play counts / ratings sent to the writer (it counts the applied ones).
    stats_sent: AtomicU64,
}

fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Sends an event and wakes the UI once per burst.
#[derive(Clone)]
struct Out {
    tx: Sender<LibEvent>,
    poster: Option<Poster>,
    posted: Arc<AtomicBool>,
}

impl Out {
    fn send(&self, e: LibEvent) {
        if self.tx.send(e).is_ok() && !self.posted.swap(true, Ordering::AcqRel) {
            if let Some(p) = &self.poster {
                p.post(APP_LIBRARY, 0, 0);
            }
        }
    }
}

impl Library {
    /// Opens `db_path` on two threads and starts the startup work (purge,
    /// incremental rescan, watchers). `poster` wakes the UI (none in tests).
    pub fn start(db_path: &Path, poster: Option<Poster>) -> Library {
        let (wtx, wrx) = mpsc::channel::<WriteCmd>();
        let (rtx, rrx) = mpsc::channel::<ReadCmd>();
        let (etx, erx) = mpsc::channel::<LibEvent>();
        let posted = Arc::new(AtomicBool::new(false));
        let out = Out {
            tx: etx,
            poster,
            posted: Arc::clone(&posted),
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let stats_done = Arc::new(AtomicU64::new(0));
        // The reader opens the database once the writer has created / migrated it.
        let (ready_tx, ready_rx) = mpsc::channel::<()>();
        let (path_w, out_w, cancel_w, wtx_w, done_w) = (
            db_path.to_path_buf(),
            out.clone(),
            Arc::clone(&cancel),
            wtx.clone(),
            Arc::clone(&stats_done),
        );
        let writer_thread = std::thread::Builder::new()
            .name("lorem-library".into())
            .spawn(move || writer(&path_w, wrx, wtx_w, out_w, cancel_w, done_w, ready_tx))
            .ok();
        let (path_r, out_r, done_r) = (db_path.to_path_buf(), out, stats_done);
        let reader_thread = std::thread::Builder::new()
            .name("lorem-library-read".into())
            .spawn(move || {
                // Err: the writer could not open the database (or never ran).
                if ready_rx.recv().is_ok() {
                    reader(&path_r, rrx, out_r, &done_r);
                }
            })
            .ok();
        Library {
            write: wtx,
            read: rtx,
            events: erx,
            writer_thread,
            reader_thread,
            cancel,
            posted,
            stats_sent: AtomicU64::new(0),
        }
    }

    /// Everything reported since the last call (re-arms the UI wake-up).
    pub fn take(&self) -> Vec<LibEvent> {
        self.posted.store(false, Ordering::Release);
        self.events.try_iter().collect()
    }

    pub fn rescan(&self) {
        let _ = self.write.send(WriteCmd::Rescan);
    }

    pub fn add_folder(&self, path: &Path) {
        let _ = self
            .write
            .send(WriteCmd::AddFolder(path.to_string_lossy().into_owned()));
    }

    pub fn remove_folder(&self, path: &str) {
        let _ = self.write.send(WriteCmd::RemoveFolder(path.to_string()));
    }

    /// "Watch for changes" for every folder.
    /// Tags written by the application: the records of these files (read again
    /// after writing) are updated; files that are not in the library are ignored.
    pub fn tags_written(&self, tracks: Vec<TrackInfo>) {
        if !tracks.is_empty() {
            let _ = self.write.send(WriteCmd::Tagged(tracks));
        }
    }

    pub fn set_watch(&self, on: bool) {
        let _ = self.write.send(WriteCmd::SetWatch(on));
    }

    pub fn record_play(&self, key: String, when: i64) {
        self.stats_sent.fetch_add(1, Ordering::AcqRel);
        let _ = self.write.send(WriteCmd::RecordPlay { key, when });
    }

    pub fn set_rating(&self, keys: Vec<String>, rating: u8) {
        self.stats_sent.fetch_add(1, Ordering::AcqRel);
        let _ = self.write.send(WriteCmd::SetRating { keys, rating });
    }

    pub fn search(&self, seq: u64, query: &str, order: Option<(String, bool)>) {
        let _ = self.read.send(ReadCmd::Search {
            seq,
            query: query.to_string(),
            order,
        });
    }

    /// Reads the tree groups of `view` ([`LibEvent::Tree`]).
    pub fn tree(&self, view: crate::library::tree::View) {
        let _ = self.read.send(ReadCmd::Tree(view));
    }

    /// Reads the tracks below a tree node ([`LibEvent::TreeTracks`]).
    pub fn tree_tracks(&self, seq: u64, pick: crate::library::tree::Pick) {
        let _ = self.read.send(ReadCmd::TreeTracks { seq, pick });
    }

    pub fn autoplaylist(&self, playlist: u32, query: &str, sort: &str) {
        let _ = self.read.send(ReadCmd::Auto {
            playlist,
            query: query.to_string(),
            sort: sort.to_string(),
        });
    }

    pub fn request_folders(&self) {
        let _ = self.read.send(ReadCmd::Folders);
    }

    pub fn request_counts(&self) {
        let _ = self.read.send(ReadCmd::Counts);
    }

    pub fn request_stats(&self, keys: Vec<String>) {
        if !keys.is_empty() {
            let after = self.stats_sent.load(Ordering::Acquire);
            let _ = self.read.send(ReadCmd::Stats { keys, after });
        }
    }
}

impl Drop for Library {
    /// Stops a running scan, closes the reader, then the writer: the writer's
    /// connection is the last one, so the log is folded into the database file.
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        let _ = self.read.send(ReadCmd::Quit);
        if let Some(h) = self.reader_thread.take() {
            let _ = h.join();
        }
        let _ = self.write.send(WriteCmd::Quit);
        if let Some(h) = self.writer_thread.take() {
            let _ = h.join();
        }
    }
}

/// Sort field and direction of an autoplaylist (`"artist"`, `"year desc"`).
pub fn parse_sort(sort: &str) -> Result<Option<(String, bool)>, String> {
    let s = sort.trim();
    if s.is_empty() {
        return Ok(None);
    }
    let lower = s.to_lowercase();
    let (field, desc) = match lower.strip_suffix(" desc") {
        Some(f) => (f.trim().to_string(), true),
        None => match lower.strip_suffix(" asc") {
            Some(f) => (f.trim().to_string(), false),
            None => (lower.clone(), false),
        },
    };
    if query::order_by(&field, desc).is_none() {
        return Err(crate::t!("library.unknown_sort_field", field = field));
    }
    Ok(Some((field, desc)))
}

fn roots_of(folders: &[Folder]) -> Vec<PathBuf> {
    folders.iter().map(|f| PathBuf::from(&f.path)).collect()
}

/// Restarts the folder watcher on the watched folders and reports the list.
fn restart_watch(db: &Db, watcher: &mut Option<LibraryWatcher>, tx: &Sender<WriteCmd>, out: &Out) {
    let folders = db.folders().unwrap_or_default();
    let roots: Vec<PathBuf> = folders
        .iter()
        .filter(|f| f.watch)
        .map(|f| PathBuf::from(&f.path))
        .collect();
    if watcher
        .as_ref()
        .is_some_and(|w| w.roots() == roots.as_slice())
    {
        out.send(LibEvent::Folders(folders));
        return;
    }
    // Changes still waiting for their quiet time are delivered (the watcher
    // handles its messages in order), then the old watcher stops before the new
    // one starts.
    if let Some(w) = watcher.as_ref() {
        w.flush();
    }
    *watcher = None;
    if !roots.is_empty() {
        let tx = tx.clone();
        *watcher = Some(LibraryWatcher::start(
            &roots,
            Box::new(move |c| {
                let _ = tx.send(WriteCmd::Batch(c));
            }),
        ));
    }
    out.send(LibEvent::Folders(folders));
}

fn writer(
    path: &Path,
    rx: Receiver<WriteCmd>,
    tx: Sender<WriteCmd>,
    out: Out,
    cancel: Arc<AtomicBool>,
    stats_done: Arc<AtomicU64>,
    ready: Sender<()>,
) {
    let mut db = match Db::open(path) {
        Ok(db) => db,
        Err(e) => {
            crate::log_error!("library database: {e}");
            out.send(LibEvent::Error(crate::t!(
                "library.database_unavailable",
                error = e
            )));
            return;
        }
    };
    let _ = ready.send(());
    if let Err(e) = db.purge_missing(now_unix(), PURGE_DAYS) {
        crate::log_error!("library purge: {e}");
    }
    let mut watcher: Option<LibraryWatcher> = None;
    restart_watch(&db, &mut watcher, &tx, &out);
    // Startup: bring the database up to date with changes made while closed.
    let mut pending_scan = true;
    loop {
        if pending_scan {
            pending_scan = false;
            let roots = roots_of(&db.folders().unwrap_or_default());
            run_scan(&mut db, &roots, &out, &cancel);
        }
        let Ok(cmd) = rx.recv() else {
            break;
        };
        match cmd {
            WriteCmd::Quit => break,
            WriteCmd::Rescan => pending_scan = true,
            WriteCmd::AddFolder(p) => {
                let added = db.add_folder(&p, true);
                restart_watch(&db, &mut watcher, &tx, &out);
                match added {
                    // Only the new folder needs reading.
                    Ok(_) => run_scan(&mut db, &[PathBuf::from(&p)], &out, &cancel),
                    Err(e) => out.send(LibEvent::Error(crate::t!(
                        "library.add_folder_failed",
                        error = e
                    ))),
                }
            }
            WriteCmd::RemoveFolder(p) => {
                if let Err(e) = db.remove_folder(&p) {
                    out.send(LibEvent::Error(crate::t!(
                        "library.remove_folder_failed",
                        error = e
                    )));
                }
                restart_watch(&db, &mut watcher, &tx, &out);
                out.send(LibEvent::Changed);
            }
            WriteCmd::SetWatch(on) => {
                for f in db.folders().unwrap_or_default() {
                    if let Err(e) = db.set_watch(&f.path, on) {
                        crate::log_error!("library watch flag: {e}");
                    }
                }
                restart_watch(&db, &mut watcher, &tx, &out);
            }
            WriteCmd::Batch(c) => {
                // Lost events / recovered roots first; `update_paths` then applies
                // renames, removals and changes (see the watcher's contract).
                if !c.rescan.is_empty() {
                    // Events were lost (buffer overflow) or a folder came back.
                    run_scan(&mut db, &c.rescan, &out, &cancel);
                }
                if c.changed.is_empty() && c.removed.is_empty() && c.renamed.is_empty() {
                    continue;
                }
                let roots = roots_of(&db.folders().unwrap_or_default());
                match scan::update_paths(
                    &mut db,
                    &roots,
                    &c.changed,
                    &c.removed,
                    &c.renamed,
                    now_unix(),
                ) {
                    Ok(r) => {
                        log_scan_errors(&r);
                        out.send(LibEvent::Scanned(r));
                        out.send(LibEvent::Changed);
                    }
                    Err(e) => crate::log_error!("library update: {e}"),
                }
            }
            WriteCmd::RecordPlay { key, when } => {
                if let Err(e) = db.record_play(&key, when) {
                    crate::log_error!("play count: {e}");
                }
                stats_done.fetch_add(1, Ordering::AcqRel);
            }
            WriteCmd::Tagged(tracks) => {
                // Only files the library knows; the stored `added` time and the
                // statistics stay.
                let known: Vec<TrackInfo> = tracks
                    .into_iter()
                    .filter(|t| matches!(db.track_by_path(&t.path, t.subsong), Ok(Some(_))))
                    .collect();
                if !known.is_empty() {
                    match db.upsert_tracks(&known, false) {
                        Ok(_) => out.send(LibEvent::Changed),
                        Err(e) => crate::log_error!("library tag update: {e}"),
                    }
                }
            }
            WriteCmd::SetRating { keys, rating } => {
                for k in keys {
                    if let Err(e) = db.set_rating(&k, rating) {
                        crate::log_error!("rating: {e}");
                    }
                }
                stats_done.fetch_add(1, Ordering::AcqRel);
            }
        }
    }
    drop(watcher);
    // The reader is closed by now: fold the write-ahead log into the database.
    if let Err(e) = db.checkpoint() {
        crate::log_error!("library checkpoint: {e}");
    }
}

/// Scans `roots` (library folders) with progress in the status bar.
fn run_scan(db: &mut Db, roots: &[PathBuf], out: &Out, cancel: &AtomicBool) {
    if roots.is_empty() {
        out.send(LibEvent::Changed);
        return;
    }
    let started = std::time::Instant::now();
    let mut last = started;
    let mut progress = |p: Progress| {
        // At most ~10 updates a second reach the UI.
        if p.done == p.total || last.elapsed().as_millis() >= 100 {
            last = std::time::Instant::now();
            out.send(LibEvent::Progress(p));
        }
    };
    match scan::scan(db, roots, now_unix(), cancel, &mut progress) {
        Ok(r) => {
            log_scan_errors(&r);
            // One line per scan (`scripts/measure-ram.ps1 -Scenario T3` waits for it).
            crate::log_info!(
                "library scan: {} new, {} updated, {} unchanged, {} missing, {} unreadable in {} ms",
                r.added,
                r.updated,
                r.unchanged,
                r.missing,
                r.errors.len(),
                started.elapsed().as_millis()
            );
            out.send(LibEvent::Scanned(r));
        }
        // The application is closing.
        Err(e) if e == scan::CANCELLED => return,
        Err(e) => {
            crate::log_error!("library scan: {e}");
            out.send(LibEvent::Error(crate::t!("library.scan_failed", error = e)));
        }
    }
    out.send(LibEvent::Changed);
}

/// Files and folders a scan could not read go to the log (the first few).
fn log_scan_errors(r: &ScanResult) {
    const SHOWN: usize = 20;
    for (path, reason) in r.errors.iter().take(SHOWN) {
        crate::log_error!("library scan: {path}: {reason}");
    }
    if r.errors.len() > SHOWN {
        crate::log_error!(
            "library scan: {} more unreadable files",
            r.errors.len() - SHOWN
        );
    }
}

fn reader(path: &Path, rx: Receiver<ReadCmd>, out: Out, stats_done: &AtomicU64) {
    let db = match Db::open(path) {
        Ok(db) => db,
        Err(e) => {
            crate::log_error!("library database (reader): {e}");
            return;
        }
    };
    // Statistics reads waiting for the writer (see `ReadCmd::Stats`); the other
    // reads go on meanwhile.
    let mut waiting: Vec<ReadCmd> = Vec::new();
    let run = |cmd: ReadCmd, waiting: &mut Vec<ReadCmd>| match cmd {
        ReadCmd::Stats { after, .. } if after > stats_done.load(Ordering::Acquire) => {
            waiting.push(cmd)
        }
        cmd => handle_read(&db, cmd, &out),
    };
    loop {
        let next = if waiting.is_empty() {
            rx.recv().ok()
        } else {
            match rx.recv_timeout(std::time::Duration::from_millis(10)) {
                Ok(cmd) => Some(cmd),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        };
        match next {
            // Only the newest search matters while the user types.
            Some(cmd @ ReadCmd::Search { .. }) => {
                let mut last = cmd;
                let mut quit = false;
                while let Ok(next) = rx.try_recv() {
                    match next {
                        ReadCmd::Search { .. } => last = next,
                        ReadCmd::Quit => {
                            quit = true;
                            break;
                        }
                        other => run(other, &mut waiting),
                    }
                }
                if quit {
                    break;
                }
                run(last, &mut waiting);
            }
            Some(ReadCmd::Quit) => break,
            Some(cmd) => run(cmd, &mut waiting),
            None if waiting.is_empty() => break,
            None => {}
        }
        for cmd in std::mem::take(&mut waiting) {
            run(cmd, &mut waiting);
        }
    }
}

fn run_query(db: &Db, q: &str, order: Option<(String, bool)>) -> Result<Vec<TrackInfo>, String> {
    let compiled = query::compile(q, now_unix()).map_err(|e| e.to_string())?;
    let order = order.as_ref().map(|(f, d)| (f.as_str(), *d));
    Ok(db
        .search(&compiled, order)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|(_, t)| t)
        .collect())
}

fn handle_read(db: &Db, cmd: ReadCmd, out: &Out) {
    match cmd {
        ReadCmd::Quit => {}
        ReadCmd::Search { seq, query, order } => {
            let result = run_query(db, &query, order);
            out.send(LibEvent::Search { seq, result });
        }
        ReadCmd::Auto {
            playlist,
            query,
            sort,
        } => {
            let result = parse_sort(&sort).and_then(|order| run_query(db, &query, order));
            out.send(LibEvent::Auto { playlist, result });
        }
        ReadCmd::Folders => match db.folders() {
            Ok(f) => out.send(LibEvent::Folders(f)),
            Err(e) => crate::log_error!("library folders: {e}"),
        },
        ReadCmd::Counts => match db.counts() {
            Ok((t, a)) => out.send(LibEvent::Counts(t, a)),
            Err(e) => crate::log_error!("library counts: {e}"),
        },
        ReadCmd::Stats { keys, .. } => match db.stats_for(&keys) {
            Ok(m) => out.send(LibEvent::Stats(m)),
            Err(e) => crate::log_error!("library stats: {e}"),
        },
        ReadCmd::Tree(view) => match db.tree_entries(view) {
            Ok(entries) => out.send(LibEvent::Tree { view, entries }),
            Err(e) => crate::log_error!("library tree: {e}"),
        },
        ReadCmd::TreeTracks { seq, pick } => match db.tracks_for(&pick) {
            Ok(rows) => out.send(LibEvent::TreeTracks {
                seq,
                tracks: rows.into_iter().map(|(_, t)| t).collect(),
            }),
            Err(e) => crate::log_error!("library tree tracks: {e}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sort_field_parsing() {
        assert_eq!(parse_sort(""), Ok(None));
        assert_eq!(parse_sort("artist"), Ok(Some(("artist".into(), false))));
        assert_eq!(parse_sort("Year DESC"), Ok(Some(("year".into(), true))));
        assert!(parse_sort("nonsense").is_err());
    }
}

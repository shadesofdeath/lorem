//! Library service (§10): the database behind two background threads.
//!
//! * The writer thread owns the scanning connection: folder changes, scans (at
//!   startup, on Rescan, on watcher batches), play counts and ratings.
//! * The reader thread answers searches, autoplaylist queries, folder lists,
//!   statistics and counts on its own connection (WAL lets both run at once).
//!
//! Results come back as [`LibEvent`]s; the UI is woken with `APP_LIBRARY`.

use crate::library::albums::{AlbumIndex, AlbumList};
use crate::library::db::{Db, Folder, Stats};
use crate::library::facets::{self, FacetIndex};
use crate::library::query;
use crate::library::scan::{self, Progress, ScanResult};
use crate::library::track::TrackInfo;
use crate::library::watch::{Changes, LibraryWatcher};
use crate::sys::window::Poster;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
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
        result: Result<SearchResults, String>,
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
    /// The filter panel's lists (Faz 32b), request number `seq`; `total`: the
    /// library tracks.
    Facets {
        seq: u64,
        lists: Vec<facets::ListResult>,
        total: u32,
    },
    /// The album grid's albums (Faz 35), request number `seq`: every library
    /// album, and the indices of those the filter panel lets through (`None`:
    /// all of them).
    Albums {
        seq: u64,
        list: Arc<AlbumList>,
        member: Option<Vec<u32>>,
    },
    /// Ratings and play counts read from the tags of `keys` (Faz 24).
    TagStats {
        keys: Vec<String>,
        report: TagStatsReport,
    },
    /// Restore › Ratings and statistics only finished (Faz 37).
    Merged(Result<crate::library::db::backup::MergeReport, String>),
    /// The external tags the library keeps (Faz 47), once at start-up.
    External(Vec<crate::library::external::Entry>),
    /// Something failed (status bar message).
    Error(String),
}

/// What an import of ratings and play counts from tags did (Faz 24).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TagStatsReport {
    /// Files whose tags were read.
    pub read: usize,
    /// Tracks that got a rating from their tags.
    pub ratings: usize,
    /// Tracks that got a play count from their tags.
    pub plays: usize,
    /// Files that could not be read.
    pub failed: usize,
}

enum WriteCmd {
    Rescan,
    AddFolder(String),
    /// Folders listed in `config.toml` (`[library] folders`): the ones the
    /// library does not have are added and read, with this watch flag.
    AddListed(Vec<String>, bool),
    RemoveFolder(String),
    SetWatch(bool),
    Batch(Changes),
    RecordPlay {
        key: String,
        when: i64,
    },
    /// A finished listen for the listening history (Faz 29).
    RecordListen(crate::library::db::Listen),
    SetRating {
        keys: Vec<String>,
        rating: u8,
    },
    /// Ratings and play counts from the tags of (key, path) (Faz 24).
    ImportTagStats(Vec<(String, String)>),
    /// The ratings, statistics and listening history of the library database
    /// at this path (a backup's, Faz 37) merged in; the file is removed after.
    MergeUserData(PathBuf),
    /// What the ReplayGain scan measured beyond the tags, by (path, subsong)
    /// (Faz 46).
    SetLoudness(Vec<(String, u32, crate::library::db::Loudness)>),
    /// Fresh information of files whose tags were written.
    Tagged(Vec<TrackInfo>),
    /// External tags to keep (Faz 47).
    External(Vec<crate::library::external::Entry>),
    /// The organizer is about to move files (Faz 22): stop watching (changes
    /// already seen are applied first), then say so.
    PauseWatch(Sender<()>),
    /// Watch again (the organizer moved nothing).
    ResumeWatch,
    /// The organizer moved files: the database renames, then the journal is
    /// marked done; `add_root` becomes a library folder when rows moved there;
    /// `rescan` reads copies made into library folders. Watching resumes.
    Organized {
        steps: Vec<(String, String)>,
        journal: Option<PathBuf>,
        add_root: Option<String>,
        rescan: bool,
    },
    /// The organizer window closed: keep the run of this journal
    /// (`organize::settle`), after its renames were applied.
    Settle(PathBuf),
    Quit,
}

/// Rows that come with a search's results: every row when there are no more matches
/// than this, else the first ones. The Library search window keeps at most this many
/// rows and reads the others when they are shown (README §19's 512-row LRU).
pub const SEARCH_ROWS: usize = 512;

/// What a search found, in order.
///
/// A large result brings every match's database id and group (header text) but only
/// the first [`SEARCH_ROWS`] rows; [`SearchResults::source`] reads others.
#[derive(Debug, Default)]
pub struct SearchResults {
    /// Database ids of the matches.
    pub ids: Vec<i64>,
    /// Rows of the first matches: all of them when [`SearchResults::complete`].
    pub rows: Vec<TrackInfo>,
    /// Group of every match (consecutive equal header texts share one) and the texts,
    /// made with the format of [`set_search_format`]. Empty for a complete result
    /// (the window groups its rows itself, as a playlist).
    pub groups: Vec<u32>,
    pub titles: Vec<String>,
    /// Reads further rows (`None` for results made without a library).
    pub source: Option<RowSource>,
}

impl SearchResults {
    /// Whether every match's row is in [`SearchResults::rows`].
    pub fn complete(&self) -> bool {
        self.rows.len() == self.ids.len()
    }
}

/// The rows that came with the results: every match's when
/// [`SearchResults::complete`] (always up to [`SEARCH_ROWS`] matches).
impl IntoIterator for SearchResults {
    type Item = TrackInfo;
    type IntoIter = std::vec::IntoIter<TrackInfo>;

    fn into_iter(self) -> Self::IntoIter {
        self.rows.into_iter()
    }
}

/// Rows read for [`RowSource::fetch`]: the tag given and `(database id, track)` pairs.
pub type FetchedRows = (u64, Vec<(i64, TrackInfo)>);

/// Reads rows of search results on the library's reader thread.
#[derive(Clone, Debug)]
pub struct RowSource {
    read: Sender<ReadCmd>,
}

impl RowSource {
    /// Reads the tracks of `ids` (in that order; ids no longer in the library are left
    /// out), sends them through `reply` with `tag` and posts `WM_APP + msg` to `wake`.
    /// False when the library has closed.
    pub fn fetch(
        &self,
        tag: u64,
        ids: Vec<i64>,
        reply: Sender<FetchedRows>,
        wake: Poster,
        msg: u32,
    ) -> bool {
        self.read
            .send(ReadCmd::Rows {
                tag,
                ids,
                reply,
                wake,
                msg,
            })
            .is_ok()
    }
}

#[cfg(test)]
impl RowSource {
    /// A source whose library has closed (tests of what holds one).
    pub(crate) fn closed() -> RowSource {
        let (read, _) = mpsc::channel();
        RowSource { read }
    }
}

/// The Library search window's group header format: large results come with each
/// match's header text so that the window needs only the rows it shows.
static SEARCH_FORMAT: Mutex<String> = Mutex::new(String::new());

/// Sets the format [`SearchResults::titles`] are made with (the Library search window
/// does when it opens; its format stays as long as it is open).
pub fn set_search_format(fmt: &str) {
    if let Ok(mut f) = SEARCH_FORMAT.lock() {
        fmt.clone_into(&mut f);
    }
}

fn search_format() -> String {
    SEARCH_FORMAT.lock().map(|f| f.clone()).unwrap_or_default()
}

enum ReadCmd {
    Search {
        seq: u64,
        query: String,
        order: Option<(String, bool)>,
        format: String,
        source: RowSource,
    },
    /// See [`RowSource::fetch`].
    Rows {
        tag: u64,
        ids: Vec<i64>,
        reply: Sender<FetchedRows>,
        wake: Poster,
        msg: u32,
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
    /// The filter panel's lists ([`LibEvent::Facets`]) over the tracks the search
    /// box text `search` lets through and, with `tracks`, the tracks they let
    /// through as [`LibEvent::TreeTracks`] number `tracks`.
    Facets {
        seq: u64,
        levels: Vec<facets::Level>,
        search: String,
        tracks: Option<u64>,
    },
    /// The album grid's albums ([`LibEvent::Albums`], Faz 35) among the tracks
    /// the filter lists `levels` and the search box text `search` let through
    /// (every album when neither narrows).
    Albums {
        seq: u64,
        levels: Vec<facets::Level>,
        search: String,
    },
    /// The tracks of the albums `keys` as [`LibEvent::TreeTracks`] number `seq`.
    AlbumTracks {
        seq: u64,
        keys: Vec<u64>,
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
    /// [`LibEvent::Changed`] events sent so far: the reader's filter panel index
    /// is stale once this moved (Faz 32b).
    changes: Arc<AtomicU64>,
}

impl Out {
    fn send(&self, e: LibEvent) {
        if matches!(e, LibEvent::Changed) {
            self.changes.fetch_add(1, Ordering::AcqRel);
        }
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
        Library::start_with_folders(db_path, poster, Vec::new(), true)
    }

    /// [`Library::start`] that first adds the `listed` folders the database
    /// does not have yet (`config.toml` `[library] folders`, README §17.1),
    /// watched when `watch`; the startup scan then reads them. A folder that
    /// is not listed is never removed: the database keeps the folders (§10),
    /// so an empty or reset `config.toml` leaves the library as it is.
    pub fn start_with_folders(
        db_path: &Path,
        poster: Option<Poster>,
        listed: Vec<String>,
        watch: bool,
    ) -> Library {
        let (wtx, wrx) = mpsc::channel::<WriteCmd>();
        let (rtx, rrx) = mpsc::channel::<ReadCmd>();
        let (etx, erx) = mpsc::channel::<LibEvent>();
        let posted = Arc::new(AtomicBool::new(false));
        let out = Out {
            tx: etx,
            poster,
            posted: Arc::clone(&posted),
            changes: Arc::new(AtomicU64::new(0)),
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
            .spawn(move || {
                writer(
                    &path_w,
                    (listed, watch),
                    wrx,
                    wtx_w,
                    out_w,
                    cancel_w,
                    done_w,
                    ready_tx,
                )
            })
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

    /// Adds the folders of `folders` the library does not have (a folder
    /// listed by hand in `config.toml` while running) and reads them; the
    /// others stay as they are.
    pub fn add_listed_folders(&self, folders: Vec<String>, watch: bool) {
        if !folders.is_empty() {
            let _ = self.write.send(WriteCmd::AddListed(folders, watch));
        }
    }

    /// External tags changed (Faz 47): each (path, subsong) keeps the
    /// overlay given (empty: none), and its stored row shows it.
    pub fn set_external(&self, entries: Vec<crate::library::external::Entry>) {
        if !entries.is_empty() {
            let _ = self.write.send(WriteCmd::External(entries));
        }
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

    /// Stops watching the folders until [`Self::organized`] or
    /// [`Self::resume_watch`] (Faz 22: the organizer moves files, which the
    /// watcher would take for removals and additions). The receiver hears once
    /// the watcher stopped; `None` when the library is not running.
    pub fn pause_watch(&self) -> Option<Receiver<()>> {
        let (tx, rx) = mpsc::channel();
        self.write.send(WriteCmd::PauseWatch(tx)).ok()?;
        Some(rx)
    }

    pub fn resume_watch(&self) {
        let _ = self.write.send(WriteCmd::ResumeWatch);
    }

    /// The organizer's renames ([`crate::library::db::Db::rename_files`], in
    /// order), then its `journal` is marked done
    /// ([`crate::library::organize::library_updated`]) and watching resumes.
    /// `add_root` (a Move into a folder outside the library) becomes a library
    /// folder when library tracks moved there; `rescan` reads the library
    /// folders again (copies made into one).
    pub fn organized(
        &self,
        steps: Vec<(String, String)>,
        journal: Option<PathBuf>,
        add_root: Option<String>,
        rescan: bool,
    ) {
        let _ = self.write.send(WriteCmd::Organized {
            steps,
            journal,
            add_root,
            rescan,
        });
    }

    /// Keeps an organizer run (its window closed): after the renames already
    /// sent, so the journal knows they were applied.
    pub fn settle(&self, journal: PathBuf) {
        let _ = self.write.send(WriteCmd::Settle(journal));
    }

    pub fn record_play(&self, key: String, when: i64) {
        self.stats_sent.fetch_add(1, Ordering::AcqRel);
        let _ = self.write.send(WriteCmd::RecordPlay { key, when });
    }

    /// Records a finished listen in the listening history (Faz 29).
    pub fn record_listen(&self, listen: crate::library::db::Listen) {
        self.stats_sent.fetch_add(1, Ordering::AcqRel);
        let _ = self.write.send(WriteCmd::RecordListen(listen));
    }

    /// Stores the true peak and loudness range the ReplayGain scan measured
    /// (Faz 46); files the library does not have are left out.
    pub fn set_loudness(&self, items: Vec<(String, u32, crate::library::db::Loudness)>) {
        if !items.is_empty() {
            let _ = self.write.send(WriteCmd::SetLoudness(items));
        }
    }

    pub fn set_rating(&self, keys: Vec<String>, rating: u8) {
        self.stats_sent.fetch_add(1, Ordering::AcqRel);
        let _ = self.write.send(WriteCmd::SetRating { keys, rating });
    }

    /// Reads ratings and play counts from the tags of (key, path) into the
    /// library where it has none (Faz 24); answers with [`LibEvent::TagStats`].
    pub fn import_tag_stats(&self, items: Vec<(String, String)>) {
        if items.is_empty() {
            return;
        }
        self.stats_sent.fetch_add(1, Ordering::AcqRel);
        let _ = self.write.send(WriteCmd::ImportTagStats(items));
    }

    /// Merges the ratings, statistics, listening history, lyrics offsets and
    /// added dates of the library database `path` (unpacked from a backup;
    /// removed afterwards) by file path; answers with [`LibEvent::Merged`].
    pub fn merge_user_data(&self, path: PathBuf) {
        self.stats_sent.fetch_add(1, Ordering::AcqRel);
        let _ = self.write.send(WriteCmd::MergeUserData(path));
    }

    /// Searches the library ([`LibEvent::Search`]; large results grouped with the
    /// format of [`set_search_format`]).
    pub fn search(&self, seq: u64, query: &str, order: Option<(String, bool)>) {
        let _ = self.read.send(ReadCmd::Search {
            seq,
            query: query.to_string(),
            order,
            format: search_format(),
            source: RowSource {
                read: self.read.clone(),
            },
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

    /// The filter panel's lists for `levels` ([`LibEvent::Facets`] number `seq`)
    /// over the tracks the search box text `search` lets through (Faz 32c) and,
    /// with `tracks`, the tracks they let through (Faz 32b).
    pub fn facets(
        &self,
        seq: u64,
        levels: Vec<facets::Level>,
        search: String,
        tracks: Option<u64>,
    ) {
        let _ = self.read.send(ReadCmd::Facets {
            seq,
            levels,
            search,
            tracks,
        });
    }

    /// The album grid's albums ([`LibEvent::Albums`] number `seq`, Faz 35)
    /// among the tracks the filter panel's `levels` and `search` let through.
    pub fn albums(&self, seq: u64, levels: Vec<facets::Level>, search: String) {
        let _ = self.read.send(ReadCmd::Albums {
            seq,
            levels,
            search,
        });
    }

    /// The tracks of the albums `keys` ([`LibEvent::TreeTracks`] number `seq`).
    pub fn album_tracks(&self, seq: u64, keys: Vec<u64>) {
        let _ = self.read.send(ReadCmd::AlbumTracks { seq, keys });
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

/// Reads the ratings and play counts kept in the tags of (key, path) and fills
/// in what the library lacks (`MergePolicy::FillMissing`: a second import
/// changes nothing).
pub fn import_tag_stats(db: &Db, items: &[(String, String)]) -> TagStatsReport {
    use crate::tags::stats::{merge, read_stats, MergePolicy};
    let keys: Vec<String> = items.iter().map(|(k, _)| k.clone()).collect();
    let current = db.stats_for(&keys).unwrap_or_default();
    let mut report = TagStatsReport::default();
    for (key, path) in items {
        let tag = match read_stats(Path::new(path)) {
            Ok(t) => t,
            Err(e) => {
                crate::log_error!("tag statistics: {path}: {e}");
                report.failed += 1;
                continue;
            }
        };
        report.read += 1;
        let (rating, plays) = current
            .get(key)
            .map(|s| (s.rating, s.play_count))
            .unwrap_or((0, 0));
        let (r, p) = merge(rating, plays, &tag, MergePolicy::FillMissing);
        if r != rating {
            match db.set_rating(key, r) {
                Ok(()) => report.ratings += 1,
                Err(e) => crate::log_error!("rating: {e}"),
            }
        }
        if p != plays {
            match db.set_play_count(key, p) {
                Ok(()) => report.plays += 1,
                Err(e) => crate::log_error!("play count: {e}"),
            }
        }
    }
    report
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

/// What `config.toml`'s `[library]` becomes for the library's `folders`
/// (README §17.1: the file shows them; the database keeps them, §10): `None`
/// when it already says so. `watch` follows the folders, as "Watch for
/// changes" does (on when one is watched); with no folders it stays.
pub fn listed_folders(
    lib: &crate::config::settings::LibrarySettings,
    folders: &[Folder],
) -> Option<(Vec<String>, bool)> {
    let paths: Vec<String> = folders.iter().map(|f| f.path.clone()).collect();
    let watch = if folders.is_empty() {
        lib.watch
    } else {
        folders.iter().any(|f| f.watch)
    };
    (lib.folders != paths || lib.watch != watch).then_some((paths, watch))
}

/// The folders `new` lists that `old` did not (`config.toml` edited while
/// running), compared as the library compares folders.
pub fn newly_listed(
    old: &crate::config::settings::LibrarySettings,
    new: &crate::config::settings::LibrarySettings,
) -> Vec<String> {
    let norm = |p: &String| crate::library::db::normalize_path(p.trim());
    new.folders
        .iter()
        .filter(|p| {
            let n = norm(p);
            !n.is_empty() && !old.folders.iter().any(|o| norm(o).eq_ignore_ascii_case(&n))
        })
        .cloned()
        .collect()
}

/// Adds the folders of `listed` that `db` does not have (compared as
/// [`Db::add_folder`] compares them: normalized, ASCII case-insensitive) and
/// returns the ones added; folders already there keep their watch flag.
fn add_listed_folders(db: &Db, listed: &[String], watch: bool, out: &Out) -> Vec<PathBuf> {
    let mut have: Vec<String> = db
        .folders()
        .unwrap_or_default()
        .into_iter()
        .map(|f| f.path)
        .collect();
    let mut added = Vec::new();
    for p in listed {
        let path = crate::library::db::normalize_path(p.trim());
        if path.is_empty() || have.iter().any(|h| h.eq_ignore_ascii_case(&path)) {
            continue;
        }
        match db.add_folder(&path, watch) {
            Ok(_) => {
                crate::log_info!("library: added folder {path} (config.toml)");
                added.push(PathBuf::from(&path));
                have.push(path);
            }
            Err(e) => out.send(LibEvent::Error(crate::t!(
                "library.add_folder_failed",
                error = e
            ))),
        }
    }
    added
}

/// Restarts the folder watcher on the watched folders and reports the list.
fn restart_watch(
    db: &Db,
    watcher: &mut Option<LibraryWatcher>,
    tx: &Sender<WriteCmd>,
    out: &Out,
    paused: bool,
) {
    let folders = db.folders().unwrap_or_default();
    // Paused (the organizer is moving files): no watcher at all.
    let roots: Vec<PathBuf> = folders
        .iter()
        .filter(|f| f.watch && !paused)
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

#[allow(clippy::too_many_arguments)]
fn writer(
    path: &Path,
    (listed, listed_watch): (Vec<String>, bool),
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
    match db.external_tags() {
        Ok(list) if !list.is_empty() => out.send(LibEvent::External(list)),
        Ok(_) => {}
        Err(e) => crate::log_error!("external tags: {e}"),
    }
    if let Err(e) = db.purge_missing(now_unix(), PURGE_DAYS) {
        crate::log_error!("library purge: {e}");
    }
    if let Err(e) = db.trim_history(crate::library::db::HISTORY_MAX) {
        crate::log_error!("listening history: {e}");
    }
    // Folders listed in config.toml that the database lacks: in the first
    // folder report and read by the startup scan.
    add_listed_folders(&db, &listed, listed_watch, &out);
    let mut watcher: Option<LibraryWatcher> = None;
    let mut paused = false;
    restart_watch(&db, &mut watcher, &tx, &out, paused);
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
                restart_watch(&db, &mut watcher, &tx, &out, paused);
                match added {
                    // Only the new folder needs reading.
                    Ok(_) => run_scan(&mut db, &[PathBuf::from(&p)], &out, &cancel),
                    Err(e) => out.send(LibEvent::Error(crate::t!(
                        "library.add_folder_failed",
                        error = e
                    ))),
                }
            }
            WriteCmd::AddListed(listed, watch) => {
                let added = add_listed_folders(&db, &listed, watch, &out);
                if !added.is_empty() {
                    restart_watch(&db, &mut watcher, &tx, &out, paused);
                    // Only the new folders need reading.
                    run_scan(&mut db, &added, &out, &cancel);
                }
            }
            WriteCmd::RemoveFolder(p) => {
                if let Err(e) = db.remove_folder(&p) {
                    out.send(LibEvent::Error(crate::t!(
                        "library.remove_folder_failed",
                        error = e
                    )));
                }
                restart_watch(&db, &mut watcher, &tx, &out, paused);
                out.send(LibEvent::Changed);
            }
            WriteCmd::SetWatch(on) => {
                for f in db.folders().unwrap_or_default() {
                    if let Err(e) = db.set_watch(&f.path, on) {
                        crate::log_error!("library watch flag: {e}");
                    }
                }
                restart_watch(&db, &mut watcher, &tx, &out, paused);
            }
            WriteCmd::PauseWatch(ack) => {
                paused = true;
                // Changes still waiting for their quiet time reach the queue first
                // (in front of the organizer's renames).
                restart_watch(&db, &mut watcher, &tx, &out, paused);
                let _ = ack.send(());
            }
            WriteCmd::ResumeWatch => {
                paused = false;
                restart_watch(&db, &mut watcher, &tx, &out, paused);
            }
            WriteCmd::Organized {
                steps,
                journal,
                add_root,
                rescan,
            } => {
                let moved = if steps.is_empty() {
                    Ok(0)
                } else {
                    db.rename_files(&steps)
                };
                match moved {
                    Ok(n) => {
                        if let Some(j) = &journal {
                            if let Err(e) = crate::library::organize::library_updated(j) {
                                crate::log_error!("organize journal: {e:?}");
                            }
                        }
                        crate::log_info!("organizer: {n} library rows follow their files");
                        if n > 0 {
                            out.send(LibEvent::Changed);
                        }
                        paused = false;
                        match add_root {
                            Some(root) if n > 0 => {
                                let added = db.add_folder(&root, true);
                                restart_watch(&db, &mut watcher, &tx, &out, paused);
                                if added.is_ok() {
                                    run_scan(&mut db, &[PathBuf::from(&root)], &out, &cancel);
                                }
                            }
                            _ => restart_watch(&db, &mut watcher, &tx, &out, paused),
                        }
                        if rescan {
                            pending_scan = true;
                        }
                    }
                    Err(e) => {
                        // The journal keeps the steps: the next start applies them.
                        crate::log_error!("organizer database update: {e}");
                        paused = false;
                        restart_watch(&db, &mut watcher, &tx, &out, paused);
                    }
                }
            }
            WriteCmd::Settle(journal) => match crate::library::organize::settle(&journal) {
                Ok(r) => {
                    if !r.steps.is_empty() {
                        match db.rename_files(&r.steps) {
                            Ok(_) => out.send(LibEvent::Changed),
                            Err(e) => crate::log_error!("organizer database update: {e}"),
                        }
                    }
                }
                Err(e) => crate::log_error!("organize settle: {e:?}"),
            },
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
            WriteCmd::RecordListen(listen) => {
                if let Err(e) = db.record_listen(&listen) {
                    crate::log_error!("listening history: {e}");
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
            WriteCmd::External(entries) => {
                if keep_external(&mut db, entries) {
                    out.send(LibEvent::Changed);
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
            WriteCmd::SetLoudness(items) => {
                for (path, subsong, l) in &items {
                    if let Err(e) = db.set_loudness(path, *subsong, l) {
                        crate::log_error!("loudness: {e}");
                    }
                }
            }
            WriteCmd::ImportTagStats(items) => {
                let report = import_tag_stats(&db, &items);
                stats_done.fetch_add(1, Ordering::AcqRel);
                let keys = items.into_iter().map(|(k, _)| k).collect();
                out.send(LibEvent::TagStats { keys, report });
            }
            WriteCmd::MergeUserData(path) => {
                let r = db.merge_user_data(&path);
                if let Err(e) = std::fs::remove_file(&path) {
                    crate::log_error!("restore: removing {}: {e}", path.display());
                }
                if let Err(e) = db.trim_history(crate::library::db::HISTORY_MAX) {
                    crate::log_error!("listening history: {e}");
                }
                stats_done.fetch_add(1, Ordering::AcqRel);
                let changed = r.is_ok();
                out.send(LibEvent::Merged(r));
                if changed {
                    out.send(LibEvent::Changed);
                }
            }
        }
    }
    drop(watcher);
    // The reader is closed by now: fold the write-ahead log into the database.
    if let Err(e) = db.checkpoint() {
        crate::log_error!("library checkpoint: {e}");
    }
}

/// Keeps external tags (Faz 47) and stores the rows of the tracks they
/// belong to with them applied; a row that loses fields is made from its
/// file again first (its sheet for a CUE track). Returns whether a row
/// changed.
fn keep_external(db: &mut Db, entries: Vec<crate::library::external::Entry>) -> bool {
    let mut rows = Vec::new();
    for (path, subsong, overlay) in entries {
        let before = db.external_for(&path, subsong).unwrap_or_default();
        if let Err(e) = db.set_external(&path, subsong, &overlay, now_unix()) {
            crate::log_error!("external tags: {e}");
            continue;
        }
        let Ok(Some(row)) = db.external_row(&path, subsong) else {
            continue;
        };
        let lost = before
            .as_ref()
            .is_some_and(|b| b.keys().any(|k| !overlay.contains_key(k)));
        let fresh = if lost {
            let file = std::path::Path::new(&path);
            if subsong == 0 {
                crate::tags::read::read(file).ok()
            } else {
                crate::tags::cue::find_track(file, subsong)
            }
        } else {
            None
        };
        // `upsert_tracks` puts the overlay on the row.
        rows.push(fresh.unwrap_or(row));
    }
    if rows.is_empty() {
        return false;
    }
    match db.upsert_tracks(&rows, false) {
        Ok(_) => true,
        Err(e) => {
            crate::log_error!("external tags: {e}");
            false
        }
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
    let mut facet_cache = FacetCache::default();
    let mut album_cache = AlbumCache::default();
    let mut run = |cmd: ReadCmd, waiting: &mut Vec<ReadCmd>| match cmd {
        ReadCmd::Stats { after, .. } if after > stats_done.load(Ordering::Acquire) => {
            waiting.push(cmd)
        }
        ReadCmd::Facets {
            seq,
            levels,
            search,
            tracks,
        } => read_facets(&db, &mut facet_cache, &out, seq, &levels, &search, tracks),
        ReadCmd::Albums {
            seq,
            levels,
            search,
        } => read_albums(
            &db,
            &mut album_cache,
            &mut facet_cache,
            &out,
            seq,
            &levels,
            &search,
        ),
        ReadCmd::AlbumTracks { seq, keys } => {
            read_album_tracks(&db, &mut album_cache, &out, seq, &keys)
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
            // Only the newest filter panel lists matter (keys moving, a scan's
            // changes); the tracks an earlier request asked for still come, for
            // the newest lists.
            Some(ReadCmd::Facets {
                mut seq,
                mut levels,
                mut search,
                mut tracks,
            }) => {
                let mut quit = false;
                while let Ok(next) = rx.try_recv() {
                    match next {
                        ReadCmd::Facets {
                            seq: s,
                            levels: l,
                            search: q,
                            tracks: t,
                        } => {
                            seq = s;
                            levels = l;
                            search = q;
                            tracks = t.or(tracks);
                        }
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
                run(
                    ReadCmd::Facets {
                        seq,
                        levels,
                        search,
                        tracks,
                    },
                    &mut waiting,
                );
            }
            // Only the newest albums matter too (filter selections moving).
            Some(ReadCmd::Albums {
                mut seq,
                mut levels,
                mut search,
            }) => {
                let mut quit = false;
                while let Ok(next) = rx.try_recv() {
                    match next {
                        ReadCmd::Albums {
                            seq: s,
                            levels: l,
                            search: q,
                        } => {
                            seq = s;
                            levels = l;
                            search = q;
                        }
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
                run(
                    ReadCmd::Albums {
                        seq,
                        levels,
                        search,
                    },
                    &mut waiting,
                );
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

/// A search as the Library search window gets it: every match's id and (for a
/// large result) group under `format`, the first [`SEARCH_ROWS`] rows. The rows are
/// read one at a time, so a large result never holds every row.
pub fn read_search(
    db: &Db,
    q: &str,
    order: Option<(String, bool)>,
    format: &str,
    source: Option<RowSource>,
) -> Result<SearchResults, String> {
    let compiled = query::compile(q, now_unix()).map_err(|e| e.to_string())?;
    let order = order.as_ref().map(|(f, d)| (f.as_str(), *d));
    let mut r = SearchResults {
        source,
        ..SearchResults::default()
    };
    let mut groups = crate::ui::state::Grouper::new(format);
    let mut prev: Option<TrackInfo> = None;
    db.search_each(&compiled, order, |id, t| {
        groups.push(prev.as_ref().map(Some), Some(&t));
        r.ids.push(id);
        if r.rows.len() < SEARCH_ROWS {
            r.rows.push(t.clone());
        }
        prev = Some(t);
    })
    .map_err(|e| e.to_string())?;
    if !r.complete() {
        (r.groups, r.titles) = groups.finish();
    }
    r.ids.shrink_to_fit();
    Ok(r)
}

/// The reader's filter panel index (Faz 32b): built on the first request, again
/// when the library changed (the writer sent [`LibEvent::Changed`]) or a list
/// shows a field it lacks, or the search box is used and it lacks the titles
/// (Faz 32c). It holds values, folded titles and track ids, never rows.
#[derive(Default)]
struct FacetCache {
    /// [`Out::changes`] when `index` was read.
    changes: u64,
    index: Option<FacetIndex>,
    /// The folded text of the last search over `index` and the tracks it let
    /// through: selections change more often than the search text.
    search: Option<(String, Vec<u32>)>,
}

impl FacetCache {
    /// The index with every field of `fields` (and, with `search`, what the
    /// search box looks in), read from `db` when stale.
    fn index(
        &mut self,
        db: &Db,
        changes: u64,
        fields: &[facets::Field],
        search: bool,
    ) -> Result<&FacetIndex, String> {
        let same = self.changes == changes;
        let fits = |ix: &FacetIndex| ix.has(fields) && (!search || ix.searchable());
        if !same || !self.index.as_ref().is_some_and(fits) {
            let mut want = fields.to_vec();
            let mut with_search = search;
            if let Some(ix) = self.index.as_ref().filter(|_| same) {
                want.extend(ix.fields().into_iter().filter(|f| !fields.contains(f)));
                with_search |= ix.searchable();
            }
            let started = std::time::Instant::now();
            let mut b = facets::Builder::new(&want, with_search);
            db.facet_rows(with_search, |id, src| b.push(id, src))?;
            let ix = b.finish();
            crate::log_debug!(
                "filter panel: {} tracks indexed in {} ms",
                ix.len(),
                started.elapsed().as_millis()
            );
            self.changes = changes;
            self.index = Some(ix);
            self.search = None;
        }
        self.index.as_ref().ok_or_else(String::new)
    }

    /// The lists of `levels` over the tracks the search box text `search` lets
    /// through (every track when blank), from the index [`FacetCache::index`]
    /// read; `None` before it.
    fn cascade(&mut self, levels: &[facets::Level], search: &str) -> Option<facets::Cascade> {
        let ix = self.index.as_ref()?;
        let q = crate::library::query::fold(search.trim());
        if q.is_empty() {
            return Some(ix.cascade(levels));
        }
        if self.search.as_ref().is_none_or(|(k, _)| *k != q) {
            let hits = ix.search(&q).unwrap_or_default();
            self.search = Some((q, hits));
        }
        let within = self.search.as_ref().map(|(_, hits)| hits.as_slice());
        Some(ix.cascade_within(levels, within))
    }
}

/// [`ReadCmd::Facets`]: the lists, then (with `tracks`) the tracks they let
/// through, in library order.
fn read_facets(
    db: &Db,
    cache: &mut FacetCache,
    out: &Out,
    seq: u64,
    levels: &[facets::Level],
    search: &str,
    tracks: Option<u64>,
) {
    let fields: Vec<facets::Field> = levels.iter().map(|l| l.field).collect();
    let changes = out.changes.load(Ordering::Acquire);
    if let Err(e) = cache.index(db, changes, &fields, !search.trim().is_empty()) {
        crate::log_error!("library filter panel: {e}");
        return;
    }
    let Some(cascade) = cache.cascade(levels, search) else {
        return;
    };
    let Some(ix) = cache.index.as_ref() else {
        return;
    };
    let total = ix.len() as u32;
    let ids = tracks.map(|_| ix.ids(&cascade.result));
    out.send(LibEvent::Facets {
        seq,
        lists: cascade.lists,
        total,
    });
    if let (Some(seq), Some(ids)) = (tracks, ids) {
        match db.tracks_by_ids(&ids) {
            Ok(rows) => out.send(LibEvent::TreeTracks {
                seq,
                tracks: rows.into_iter().map(|(_, t)| t).collect(),
            }),
            Err(e) => crate::log_error!("library filter panel tracks: {e}"),
        }
    }
}

/// The reader's album grid index (Faz 35): read on the first request, again
/// once the library changed ([`Out::changes`] moved). It holds the albums (the
/// UI shares them) and the tracks' ids, never rows.
#[derive(Default)]
struct AlbumCache {
    changes: u64,
    index: Option<AlbumIndex>,
}

impl AlbumCache {
    fn index(&mut self, db: &Db, changes: u64) -> Result<&AlbumIndex, String> {
        if self.changes != changes || self.index.is_none() {
            let started = std::time::Instant::now();
            let mut b = crate::library::albums::Builder::new();
            db.album_rows(|id, src| b.push(id, src))?;
            let ix = b.finish();
            crate::log_debug!(
                "album grid: {} albums of {} tracks indexed in {} ms",
                ix.list.len(),
                ix.len(),
                started.elapsed().as_millis()
            );
            self.changes = changes;
            self.index = Some(ix);
        }
        self.index.as_ref().ok_or_else(String::new)
    }
}

/// [`ReadCmd::Albums`]: every album, and those holding a track the filter
/// panel's lists and search box let through when they narrow anything.
fn read_albums(
    db: &Db,
    cache: &mut AlbumCache,
    facets: &mut FacetCache,
    out: &Out,
    seq: u64,
    levels: &[facets::Level],
    search: &str,
) {
    let changes = out.changes.load(Ordering::Acquire);
    if let Err(e) = cache.index(db, changes) {
        crate::log_error!("library album grid: {e}");
        return;
    }
    let narrows = !search.trim().is_empty() || levels.iter().any(|l| !l.selected.is_empty());
    let mut member = None;
    if narrows {
        let fields: Vec<facets::Field> = levels.iter().map(|l| l.field).collect();
        if let Err(e) = facets.index(db, changes, &fields, !search.trim().is_empty()) {
            crate::log_error!("library album grid filter: {e}");
            return;
        }
        let ids = match (facets.cascade(levels, search), facets.index.as_ref()) {
            (Some(c), Some(ix)) => ix.ids(&c.result),
            _ => Vec::new(),
        };
        member = cache.index.as_ref().map(|ix| ix.albums_of(&ids));
    }
    let Some(ix) = cache.index.as_ref() else {
        return;
    };
    out.send(LibEvent::Albums {
        seq,
        list: ix.list.clone(),
        member,
    });
}

/// [`ReadCmd::AlbumTracks`]: the albums' tracks in library order.
fn read_album_tracks(db: &Db, cache: &mut AlbumCache, out: &Out, seq: u64, keys: &[u64]) {
    let changes = out.changes.load(Ordering::Acquire);
    let ids = match cache.index(db, changes) {
        Ok(ix) => ix.track_ids(keys),
        Err(e) => {
            crate::log_error!("library album grid: {e}");
            return;
        }
    };
    match db.tracks_by_ids(&ids) {
        Ok(rows) => out.send(LibEvent::TreeTracks {
            seq,
            tracks: rows.into_iter().map(|(_, t)| t).collect(),
        }),
        Err(e) => crate::log_error!("library album grid tracks: {e}"),
    }
}

fn handle_read(db: &Db, cmd: ReadCmd, out: &Out) {
    match cmd {
        ReadCmd::Quit => {}
        // Answered by the reader loop (it keeps the indexes).
        ReadCmd::Facets { .. } | ReadCmd::Albums { .. } | ReadCmd::AlbumTracks { .. } => {}
        ReadCmd::Search {
            seq,
            query,
            order,
            format,
            source,
        } => {
            let result = read_search(db, &query, order, &format, Some(source));
            out.send(LibEvent::Search { seq, result });
        }
        ReadCmd::Rows {
            tag,
            ids,
            reply,
            wake,
            msg,
        } => {
            let rows = db.tracks_by_id(&ids).unwrap_or_else(|e| {
                crate::log_error!("library rows: {e}");
                Vec::new()
            });
            if reply.send((tag, rows)).is_ok() {
                wake.post(msg, 0, 0);
            }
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

    /// Library › Tagging › Import ratings and play counts (Faz 24): the tags
    /// fill what the library lacks and nothing else; a second import changes
    /// nothing; unreadable files are counted.
    #[test]
    fn tag_statistics_fill_what_the_library_lacks() {
        use crate::audio::fixtures::{write_flac, Pcm};
        use crate::tags::stats::{write_stats, TagStats};
        let dir = std::env::temp_dir().join(format!("lorem-tagstats-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let file = |name: &str, rating: Option<u8>, plays: Option<u32>| {
            let p = dir.join(name);
            write_flac(&p, 44_100, 2, Pcm::I16, &[0.0; 882]).expect("flac");
            let stats = TagStats {
                rating,
                play_count: plays,
                ..TagStats::default()
            };
            write_stats(&p, &stats).expect("tags");
            p.to_string_lossy().into_owned()
        };
        let a = file("a.flac", Some(4), Some(12));
        let b = file("b.flac", Some(2), Some(3));
        let c = file("c.flac", None, None);
        let missing = dir.join("gone.flac").to_string_lossy().into_owned();
        let db = Db::open_in_memory().expect("db");
        let key = |p: &str| format!("{p}#0");
        // B is already rated and played in the library: it keeps its values.
        db.set_rating(&key(&b), 5).expect("rate");
        db.record_play(&key(&b), 1_700_000_000).expect("play");
        let items: Vec<(String, String)> = [&a, &b, &c, &missing]
            .iter()
            .map(|p| (key(p), p.to_string()))
            .collect();
        let report = import_tag_stats(&db, &items);
        assert_eq!(
            report,
            TagStatsReport {
                read: 3,
                ratings: 1,
                plays: 1,
                failed: 1
            }
        );
        let keys: Vec<String> = items.iter().map(|(k, _)| k.clone()).collect();
        let stats = db.stats_for(&keys).expect("stats");
        assert_eq!(
            stats.get(&key(&a)).map(|s| (s.rating, s.play_count)),
            Some((4, 12))
        );
        assert_eq!(
            stats.get(&key(&b)).map(|s| (s.rating, s.play_count)),
            Some((5, 1))
        );
        assert!(!stats.contains_key(&key(&c)));
        let again = import_tag_stats(&db, &items);
        assert_eq!((again.ratings, again.plays), (0, 0));
        // A play count set back to 0 on an unrated track drops its row.
        db.set_rating(&key(&a), 0).expect("unrate");
        db.set_play_count(&key(&a), 0).expect("plays");
        assert!(!db.stats_for(&keys).expect("stats").contains_key(&key(&a)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn library(n: usize) -> (Db, Vec<i64>) {
        let mut db = Db::open_in_memory().expect("open");
        let tracks: Vec<TrackInfo> = (0..n)
            .map(|i| TrackInfo {
                path: format!("C:\\M\\{:03}\\{i:05}.flac", i / 7),
                title: format!("Track {i}"),
                artist: format!("Artist {}", i / 50),
                album: format!("Album {}", i / 7),
                date: if i % 3 == 0 {
                    String::new()
                } else {
                    "2001".into()
                },
                track_no: (i % 7) as u32 + 1,
                ..TrackInfo::default()
            })
            .collect();
        let ids = db.upsert_tracks(&tracks, true).expect("upsert");
        (db, ids)
    }

    /// Faz 32b: the reader's filter panel lists match the same lists made from
    /// the library tracks themselves; the tracks come in library order; a
    /// library change rebuilds the index and selections are kept by value.
    #[test]
    fn filter_panel_lists_follow_the_library() {
        use crate::library::facets::{FacetIndex, Field, Level, Source};
        let mut db = Db::open_in_memory().expect("open");
        let genres = ["Rock; Jazz", "jazz", "", "Pop;Rock", "Folk", "rock"];
        let tracks: Vec<TrackInfo> = (0..60)
            .map(|i| TrackInfo {
                path: format!("C:\\M\\{:02}\\{i:03}.flac", i / 6),
                title: format!("Track {i}"),
                artist: format!("Artist {}", i % 7),
                album_artist: if i % 5 == 0 {
                    String::new()
                } else {
                    format!("Band {}", i % 4)
                },
                album: if i % 11 == 0 {
                    String::new()
                } else {
                    format!("Album {}", i / 6)
                },
                genre: genres[i % genres.len()].into(),
                date: if i % 3 == 0 {
                    String::new()
                } else {
                    format!("{}-01-02", 1990 + i % 9)
                },
                codec: if i % 2 == 0 { "FLAC" } else { "MP3" }.into(),
                composer: if i % 4 == 0 {
                    format!("Writer {}; Writer {}", i % 3, i % 5)
                } else {
                    String::new()
                },
                track_no: (i % 6) as u32 + 1,
                ..TrackInfo::default()
            })
            .collect();
        db.upsert_tracks(&tracks, true).expect("upsert");
        let (tx, rx) = mpsc::channel();
        let out = Out {
            tx,
            poster: None,
            posted: Arc::new(AtomicBool::new(false)),
            changes: Arc::new(AtomicU64::new(0)),
        };
        let mut cache = FacetCache::default();
        let levels = |genre: &[&str], artist: &[&str]| -> Vec<Level> {
            let keys = |k: &[&str]| k.iter().map(|s| s.to_string()).collect();
            vec![
                Level {
                    field: Field::Genre,
                    selected: keys(genre),
                },
                Level {
                    field: Field::AlbumArtist,
                    selected: keys(artist),
                },
                Level {
                    field: Field::Year,
                    selected: Vec::new(),
                },
                Level {
                    field: Field::Codec,
                    selected: Vec::new(),
                },
            ]
        };
        // The same index made from the library's own track records.
        let expected = |db: &Db, levels: &[Level]| {
            let all = db
                .tracks_for(&crate::library::tree::Pick::All)
                .expect("all");
            let fields: Vec<Field> = levels.iter().map(|l| l.field).collect();
            let ix = FacetIndex::build(
                all.iter().map(|(id, t)| (*id, Source::of(t))),
                &fields,
                false,
            );
            let c = ix.cascade(levels);
            let ids = ix.ids(&c.result);
            (c.lists, ids, ix.len() as u32)
        };
        let ask = |db: &Db, cache: &mut FacetCache, levels: &[Level], tracks: Option<u64>| {
            read_facets(db, cache, &out, 3, levels, "", tracks);
            rx.try_iter().collect::<Vec<LibEvent>>()
        };
        let l = levels(&["rock"], &["band 1"]);
        let events = ask(&db, &mut cache, &l, Some(9));
        let (want_lists, want_ids, want_total) = expected(&db, &l);
        let mut got_tracks = Vec::new();
        for e in events {
            match e {
                LibEvent::Facets { seq, lists, total } => {
                    assert_eq!(seq, 3);
                    assert_eq!(lists, want_lists);
                    assert_eq!(total, want_total);
                    assert_eq!(lists[0].selected, vec!["rock".to_string()]);
                    assert!(lists[0].values.iter().any(|v| v.key.is_empty()));
                }
                LibEvent::TreeTracks { seq, tracks } => {
                    assert_eq!(seq, 9);
                    got_tracks = tracks;
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        // The genre list against a count over the library's records.
        let all = db
            .tracks_for(&crate::library::tree::Pick::All)
            .expect("all");
        for v in &want_lists[0].values {
            let n = all
                .iter()
                .filter(|(_, t)| {
                    let g = crate::library::db::split_values(&t.genre);
                    if v.key.is_empty() {
                        g.is_empty()
                    } else {
                        g.iter().any(|g| crate::library::query::fold(g) == v.key)
                    }
                })
                .count();
            assert_eq!(v.count as usize, n, "{}", v.label);
        }
        assert_eq!(want_lists[0].values.len(), 5, "rock, jazz, pop, folk, none");
        let want_paths: Vec<String> = db
            .tracks_by_ids(&want_ids)
            .expect("rows")
            .into_iter()
            .map(|(_, t)| t.path)
            .collect();
        assert!(!want_paths.is_empty());
        assert_eq!(
            got_tracks
                .iter()
                .map(|t| t.path.clone())
                .collect::<Vec<_>>(),
            want_paths
        );
        // A library change: a new genre appears once the writer says so.
        let mut extra = tracks[1].clone();
        extra.path = "C:\\M\\new.flac".into();
        extra.genre = "Ambient; rock".into();
        extra.album_artist = "Band 1".into();
        db.upsert_tracks(&[extra], true).expect("upsert");
        let stale = ask(&db, &mut cache, &l, None);
        assert!(matches!(&stale[..], [LibEvent::Facets { lists, .. }]
            if !lists[0].values.iter().any(|v| v.key == "ambient")));
        out.send(LibEvent::Changed);
        let _ = rx.try_iter().count();
        let fresh = ask(&db, &mut cache, &l, None);
        let (want_lists, _, _) = expected(&db, &l);
        match &fresh[..] {
            [LibEvent::Facets { lists, total, .. }] => {
                assert_eq!(lists, &want_lists);
                assert_eq!(*total, 61);
                assert!(lists[0].values.iter().any(|v| v.key == "ambient"));
                assert_eq!(lists[1].selected, vec!["band 1".to_string()]);
            }
            other => panic!("unexpected {other:?}"),
        }
        // A list showing a new field: read again with it.
        let mut l2 = l.clone();
        l2[3].field = Field::Album;
        let events = ask(&db, &mut cache, &l2, None);
        let (want_lists, _, _) = expected(&db, &l2);
        assert!(matches!(&events[..], [LibEvent::Facets { lists, .. }] if *lists == want_lists));
        // Faz 32c: the search box text narrows list 0's tracks (the index is read
        // again with the titles); the tracks come for the lists and the search.
        assert!(!cache.index.as_ref().is_some_and(FacetIndex::searchable));
        let all = db
            .tracks_for(&crate::library::tree::Pick::All)
            .expect("all");
        let found = |t: &TrackInfo, q: &str| {
            let q = crate::library::query::fold(q);
            let has = |s: &str| crate::library::query::fold(s).contains(&q);
            has(&t.title)
                || has(t.album.trim())
                || [&t.artist, &t.album_artist, &t.genre, &t.composer]
                    .iter()
                    .any(|f| crate::library::db::split_values(f).into_iter().any(has))
        };
        let mut l3 = levels(&[], &[]);
        l3.push(Level {
            field: Field::Composer,
            selected: Vec::new(),
        });
        for q in ["TRACK 1", "writer 2", "band 3", "rock", "nothing"] {
            read_facets(&db, &mut cache, &out, 4, &l3, &format!("  {q} "), Some(10));
            let events: Vec<LibEvent> = rx.try_iter().collect();
            let want: Vec<String> = all
                .iter()
                .filter(|(_, t)| found(t, q))
                .map(|(_, t)| t.path.clone())
                .collect();
            match &events[..] {
                [LibEvent::Facets { lists, total, .. }, LibEvent::TreeTracks { seq: 10, tracks }] =>
                {
                    assert_eq!(*total, 61, "{q}");
                    assert_eq!(lists[0].tracks as usize, want.len(), "{q}");
                    let paths: Vec<String> = tracks.iter().map(|t| t.path.clone()).collect();
                    assert_eq!(paths, want, "{q}");
                }
                other => panic!("{q}: unexpected {other:?}"),
            }
        }
        assert!(cache.index.as_ref().is_some_and(FacetIndex::searchable));
        // Composer values are listed (multi-value: each writer once per track).
        read_facets(&db, &mut cache, &out, 5, &l3, "writer", None);
        let events: Vec<LibEvent> = rx.try_iter().collect();
        let [LibEvent::Facets { lists, .. }] = &events[..] else {
            panic!("unexpected {events:?}");
        };
        let writers: Vec<&str> = lists[4].values.iter().map(|v| v.label.as_str()).collect();
        assert_eq!(
            writers,
            ["Writer 0", "Writer 1", "Writer 2", "Writer 3", "Writer 4"]
        );
        assert!(!lists[4].values.iter().any(|v| v.key.is_empty()));
    }

    #[test]
    fn large_searches_bring_every_id_and_header_but_the_first_rows() {
        let (db, _) = library(1300);
        let fmt = "%album artist% \u{2013} %album%[ (%date%)]";
        let all = db
            .search(&query::compile("", 0).expect("query"), None)
            .expect("search");
        let r = read_search(&db, "", None, fmt, Some(RowSource::closed())).expect("results");
        assert!(!r.complete());
        assert_eq!(r.ids, all.iter().map(|(id, _)| *id).collect::<Vec<_>>());
        assert_eq!(r.rows.len(), SEARCH_ROWS);
        assert_eq!(
            r.rows[..],
            all[..SEARCH_ROWS]
                .iter()
                .map(|(_, t)| t.clone())
                .collect::<Vec<_>>()[..]
        );
        // The headers a playlist of every row would show.
        let mut g = crate::ui::state::Grouper::new(fmt);
        let mut prev: Option<&TrackInfo> = None;
        for (_, t) in &all {
            g.push(prev.map(Some), Some(t));
            prev = Some(t);
        }
        let (groups, titles) = g.finish();
        assert_eq!((r.groups, r.titles), (groups, titles));
        assert!(r.source.is_some());
        // Small results come whole and the window groups them.
        let small = read_search(&db, "\"Track 12\"", None, fmt, None).expect("results");
        assert!(small.complete() && !small.ids.is_empty());
        assert!(small.groups.is_empty() && small.titles.is_empty());
        let titles: Vec<String> = small.into_iter().map(|t| t.title).collect();
        assert!(
            titles.iter().all(|t| t.starts_with("Track 12")),
            "{titles:?}"
        );
    }

    #[test]
    fn rows_are_read_for_the_search_window() {
        let (db, ids) = library(20);
        let (tx, _rx) = mpsc::channel();
        let out = Out {
            tx,
            poster: None,
            posted: Arc::new(AtomicBool::new(false)),
            changes: Arc::new(AtomicU64::new(0)),
        };
        let (reply, rows) = mpsc::channel();
        let wake = crate::sys::window::WindowId::NULL.poster();
        handle_read(
            &db,
            ReadCmd::Rows {
                tag: 7,
                ids: vec![ids[3], ids[1], 999_999],
                reply,
                wake,
                msg: 1,
            },
            &out,
        );
        let (tag, got) = rows.try_recv().expect("rows");
        assert_eq!(tag, 7);
        let got: Vec<(i64, String)> = got.into_iter().map(|(id, t)| (id, t.title)).collect();
        assert_eq!(
            got,
            [
                (ids[3], "Track 3".to_string()),
                (ids[1], "Track 1".to_string())
            ]
        );
    }

    #[test]
    fn sort_field_parsing() {
        assert_eq!(parse_sort(""), Ok(None));
        assert_eq!(parse_sort("artist"), Ok(Some(("artist".into(), false))));
        assert_eq!(parse_sort("Year DESC"), Ok(Some(("year".into(), true))));
        assert!(parse_sort("nonsense").is_err());
    }

    fn lib_settings(folders: &[&str], watch: bool) -> crate::config::settings::LibrarySettings {
        crate::config::settings::LibrarySettings {
            folders: folders.iter().map(|f| f.to_string()).collect(),
            watch,
        }
    }

    fn folder(path: &str, watch: bool) -> Folder {
        Folder {
            id: 0,
            path: path.into(),
            watch,
        }
    }

    #[test]
    fn config_toml_shows_the_library_folders() {
        // Nothing to write when the file already says it.
        let s = lib_settings(&[r"D:\Music"], true);
        assert_eq!(listed_folders(&s, &[folder(r"D:\Music", true)]), None);
        // Folders added in Preferences (or by an older version) appear.
        let s = lib_settings(&[], true);
        assert_eq!(
            listed_folders(&s, &[folder(r"D:\Music", true), folder(r"E:\Rips", false)]),
            Some((vec![r"D:\Music".to_string(), r"E:\Rips".to_string()], true))
        );
        // A path written by hand takes the library's spelling.
        let s = lib_settings(&["d:/music/"], true);
        assert_eq!(
            listed_folders(&s, &[folder(r"D:\Music", true)]),
            Some((vec![r"D:\Music".to_string()], true))
        );
        // Watching follows the folders ("Watch for changes" off for all) ...
        let s = lib_settings(&[r"D:\Music"], true);
        assert_eq!(
            listed_folders(&s, &[folder(r"D:\Music", false)]),
            Some((vec![r"D:\Music".to_string()], false))
        );
        // ... and stays as it is without folders.
        let s = lib_settings(&[r"D:\Gone"], false);
        assert_eq!(listed_folders(&s, &[]), Some((Vec::new(), false)));
        assert_eq!(listed_folders(&lib_settings(&[], false), &[]), None);
    }

    #[test]
    fn folders_listed_while_running_are_the_new_ones() {
        let old = lib_settings(&[r"D:\Music"], true);
        let new = lib_settings(&["d:/music/", r"E:\Rips", "  ", r"e:\rips\"], true);
        // The same folder spelled differently is not new; blanks are skipped;
        // a folder listed twice is the library's to merge.
        assert_eq!(newly_listed(&old, &new), [r"E:\Rips", r"e:\rips\"]);
        // Left out is not removed: nothing new to add.
        assert!(newly_listed(&new, &lib_settings(&[], true)).is_empty());
    }

    /// Filter panel timings on a large library (Faz 32b), measured on a copy of
    /// a `cargo xtask bench-library 150000` database named by `LOREM_FACETS_DB`
    /// (`cargo test --release --lib filter_panel_timings -- --ignored
    /// --nocapture`). The index is read once per library change; each cascade
    /// (every list's values and counts), and each search box update (search and
    /// cascade, Faz 32c), must stay within 50 ms.
    #[test]
    #[ignore]
    fn filter_panel_timings_on_a_large_library() {
        use crate::library::facets::{Field, Level};
        use std::time::Instant;
        let Ok(path) = std::env::var("LOREM_FACETS_DB") else {
            eprintln!("LOREM_FACETS_DB is not set: nothing measured");
            return;
        };
        let db = Db::open(Path::new(&path)).expect("open");
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
        let mut cache = FacetCache::default();
        let t = Instant::now();
        let n = cache
            .index(&db, 0, &Field::DEFAULT, false)
            .expect("index")
            .len();
        eprintln!(
            "index of {n} tracks (genre, album artist, album): {:.1} ms",
            ms(t)
        );
        let first = |ix: &FacetIndex, f: Field, skip: usize| -> String {
            let v = ix.values(f);
            v.get(skip.min(v.len().saturating_sub(1)))
                .map(|v| v.key.clone())
                .unwrap_or_default()
        };
        let ix = cache.index(&db, 0, &Field::DEFAULT, false).expect("index");
        let level = |field: Field, selected: Vec<String>| Level { field, selected };
        let genre = first(ix, Field::Genre, 0);
        let genres: Vec<String> = (0..3).map(|i| first(ix, Field::Genre, i)).collect();
        let steps: Vec<(&str, Vec<Level>)> = vec![
            (
                "nothing selected",
                Field::DEFAULT
                    .iter()
                    .map(|f| level(*f, Vec::new()))
                    .collect(),
            ),
            (
                "one genre",
                vec![
                    level(Field::Genre, vec![genre.clone()]),
                    level(Field::AlbumArtist, Vec::new()),
                    level(Field::Album, Vec::new()),
                ],
            ),
            (
                "three genres",
                vec![
                    level(Field::Genre, genres.clone()),
                    level(Field::AlbumArtist, Vec::new()),
                    level(Field::Album, Vec::new()),
                ],
            ),
        ];
        let mut worst = 0.0_f64;
        let mut picked = Vec::new();
        for (name, levels) in &steps {
            let t = Instant::now();
            let c = ix.cascade(levels);
            let took = ms(t);
            worst = worst.max(took);
            eprintln!(
                "cascade, {name}: {took:.1} ms ({} tracks through, {} values in the last list)",
                c.result.len(),
                c.lists.last().map_or(0, |l| l.values.len())
            );
            picked = c.result;
        }
        // One genre and its first album artist, then that artist's first album.
        let c = ix.cascade(&steps[1].1);
        let artist = c.lists[1].values.first().map(|v| v.key.clone());
        let mut levels = steps[1].1.clone();
        levels[1].selected = artist.into_iter().collect();
        let t = Instant::now();
        let c = ix.cascade(&levels);
        let took = ms(t);
        worst = worst.max(took);
        eprintln!(
            "cascade, genre and album artist: {took:.1} ms ({} tracks)",
            c.result.len()
        );
        let one_genre = ix.ids(&ix.cascade(&steps[1].1).result);
        let t = Instant::now();
        let rows = db.tracks_by_ids(&one_genre).expect("rows");
        eprintln!("tracks of one genre ({}): {:.1} ms", rows.len(), ms(t));
        let t = Instant::now();
        let rows = db.tracks_by_ids(&ix.ids(&picked)).expect("rows");
        eprintln!("tracks of three genres ({}): {:.1} ms", rows.len(), ms(t));
        // A list changes its field: the index reads the new one too.
        let t = Instant::now();
        let fields = [Field::Genre, Field::Year, Field::Artist, Field::Codec];
        cache.index(&db, 0, &fields, false).expect("index");
        eprintln!("index with every field: {:.1} ms", ms(t));
        let ix = cache.index(&db, 0, &fields, false).expect("index");
        let levels: Vec<Level> = fields.iter().map(|f| level(*f, Vec::new())).collect();
        let t = Instant::now();
        ix.cascade(&levels);
        let took = ms(t);
        worst = worst.max(took);
        eprintln!("cascade, four lists: {took:.1} ms");
        // Faz 32c: the search box. The first search reads the index again with the
        // titles and the search fields (once per library change); each new search
        // text is then one search plus one cascade, the update typing causes.
        let t = Instant::now();
        let ix = cache.index(&db, 0, &Field::DEFAULT, true).expect("index");
        eprintln!("index for the search: {:.1} ms", ms(t));
        let genre_label = ix
            .values(Field::Genre)
            .first()
            .map(|v| v.label.clone())
            .unwrap_or_default();
        let defaults: Vec<Level> = Field::DEFAULT
            .iter()
            .map(|f| level(*f, Vec::new()))
            .collect();
        for q in [
            "a",
            "e",
            "the",
            "artist 1",
            &genre_label,
            "zzzz no such text",
        ] {
            let t = Instant::now();
            let hits = ix.search(q).unwrap_or_default();
            let c = ix.cascade_within(&defaults, Some(&hits));
            let took = ms(t);
            worst = worst.max(took);
            eprintln!(
                "search {q:?} and cascade: {took:.1} ms ({} tracks found, {} values in the last list)",
                hits.len(),
                c.lists.last().map_or(0, |l| l.values.len())
            );
        }
        // A selection under a search: the search result is kept.
        let mut selected = defaults.clone();
        selected[0].selected = vec![genre.clone()];
        cache.cascade(&defaults, "e");
        let t = Instant::now();
        let c = cache.cascade(&selected, "e").expect("cascade");
        let took = ms(t);
        worst = worst.max(took);
        eprintln!(
            "cascade under a kept search, one genre: {took:.1} ms ({} tracks)",
            c.result.len()
        );
        if !cfg!(debug_assertions) {
            assert!(worst <= 50.0, "slowest update {worst:.1} ms");
        }
    }

    /// Faz 35: the reader's album grid albums are those of an index made from
    /// the library's own records; the filter panel narrows them; an album's
    /// tracks come in library order; a library change rebuilds the index.
    #[test]
    fn album_grid_reads_follow_the_library() {
        use crate::library::albums::{AlbumIndex, AlbumSource, Sort};
        use crate::library::facets::{Field, Level};
        let mut db = Db::open_in_memory().expect("open");
        let tracks: Vec<TrackInfo> = (0..40)
            .map(|i| TrackInfo {
                path: format!("C:\\M\\{:02}\\{i:03}.flac", i / 5),
                title: format!("Track {i}"),
                artist: format!("Artist {}", i % 3),
                album_artist: if i % 4 == 0 {
                    String::new()
                } else {
                    format!("Band {}", i / 10)
                },
                album: if i % 13 == 0 {
                    String::new()
                } else {
                    format!("Album {}", i / 5)
                },
                genre: if i < 20 { "Rock" } else { "Jazz" }.into(),
                date: format!("{}", 1990 + i / 5),
                added: 1_000 + i as i64,
                track_no: (i % 5) as u32 + 1,
                ..TrackInfo::default()
            })
            .collect();
        db.upsert_tracks(&tracks, true).expect("upsert");
        let (tx, rx) = mpsc::channel();
        let out = Out {
            tx,
            poster: None,
            posted: Arc::new(AtomicBool::new(false)),
            changes: Arc::new(AtomicU64::new(0)),
        };
        let mut albums = AlbumCache::default();
        let mut facets = FacetCache::default();
        let all = db
            .tracks_for(&crate::library::tree::Pick::All)
            .expect("all");
        let expected = AlbumIndex::build(all.iter().map(|(id, t)| (*id, AlbumSource::of(t))));
        let genre = |g: &[&str]| {
            vec![Level {
                field: Field::Genre,
                selected: g.iter().map(|s| s.to_string()).collect(),
            }]
        };
        read_albums(&db, &mut albums, &mut facets, &out, 4, &genre(&[]), "");
        let events: Vec<LibEvent> = rx.try_iter().collect();
        let [LibEvent::Albums { seq, list, member }] = &events[..] else {
            panic!("{events:?}");
        };
        assert_eq!((*seq, member), (4, &None));
        assert_eq!(**list, *expected.list);
        assert!(list.len() > 5);
        assert!(list.albums.iter().any(|a| a.is_none()));
        // A genre picked: only albums with a jazz track.
        read_albums(
            &db,
            &mut albums,
            &mut facets,
            &out,
            5,
            &genre(&["jazz"]),
            "",
        );
        let events: Vec<LibEvent> = rx.try_iter().collect();
        let [LibEvent::Albums {
            member: Some(m),
            list,
            ..
        }] = &events[..]
        else {
            panic!("{events:?}");
        };
        let jazz_ids: Vec<i64> = all
            .iter()
            .filter(|(_, t)| t.genre == "Jazz")
            .map(|(id, _)| *id)
            .collect();
        assert_eq!(*m, expected.albums_of(&jazz_ids));
        assert!(!m.is_empty() && m.len() < list.len());
        // The search box narrows too.
        read_albums(
            &db,
            &mut albums,
            &mut facets,
            &out,
            6,
            &genre(&[]),
            "track 39",
        );
        let events: Vec<LibEvent> = rx.try_iter().collect();
        let [LibEvent::Albums {
            member: Some(m), ..
        }] = &events[..]
        else {
            panic!("{events:?}");
        };
        assert_eq!(m.len(), 1);
        // An album's tracks in library order.
        let first = list.order(Sort::Album)[0];
        let key = list.albums[first as usize].key;
        read_album_tracks(&db, &mut albums, &out, 7, &[key]);
        let events: Vec<LibEvent> = rx.try_iter().collect();
        let [LibEvent::TreeTracks {
            seq: 7,
            tracks: got,
        }] = &events[..]
        else {
            panic!("{events:?}");
        };
        let want: Vec<i64> = expected.track_ids(&[key]);
        let got_paths: Vec<&str> = got.iter().map(|t| t.path.as_str()).collect();
        let want_paths: Vec<&str> = want
            .iter()
            .filter_map(|id| all.iter().find(|(i, _)| i == id))
            .map(|(_, t)| t.path.as_str())
            .collect();
        assert_eq!(got_paths, want_paths);
        assert_eq!(got.len() as u32, list.albums[first as usize].tracks);
        // A library change: the next request reads the albums again.
        let mut more = tracks[0].clone();
        more.path = "C:\\M\\new.flac".into();
        more.album = "Brand New".into();
        db.upsert_tracks(&[more], true).expect("upsert");
        read_albums(&db, &mut albums, &mut facets, &out, 8, &genre(&[]), "");
        let stale: Vec<LibEvent> = rx.try_iter().collect();
        let [LibEvent::Albums { list: l, .. }] = &stale[..] else {
            panic!("{stale:?}");
        };
        assert_eq!(l.len(), list.len(), "same changes count: kept");
        out.send(LibEvent::Changed);
        let _ = rx.try_iter().count();
        read_albums(&db, &mut albums, &mut facets, &out, 9, &genre(&[]), "");
        let fresh: Vec<LibEvent> = rx.try_iter().collect();
        let [LibEvent::Albums { list: l, .. }] = &fresh[..] else {
            panic!("{fresh:?}");
        };
        assert_eq!(l.len(), list.len() + 1);
        assert!(l.albums.iter().any(|a| a.title == "Brand New"));
    }

    /// Album grid timings on a large library (Faz 35), measured like the filter
    /// panel's on a `cargo xtask bench-library 150000` database named by
    /// `LOREM_FACETS_DB` (`cargo test --release --lib album_grid_timings --
    /// --ignored --nocapture`): reading the albums, narrowing them by a genre,
    /// the four orders and an album's tracks.
    #[test]
    #[ignore]
    fn album_grid_timings_on_a_large_library() {
        use crate::library::albums::{list_bytes, Sort};
        use crate::library::facets::{Field, Level};
        use std::time::Instant;
        let Ok(path) = std::env::var("LOREM_FACETS_DB") else {
            eprintln!("LOREM_FACETS_DB is not set: nothing measured");
            return;
        };
        let db = Db::open(Path::new(&path)).expect("open");
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
        // The parts: the database walk alone, the facet walk beside it, the build.
        let t = Instant::now();
        let mut n = 0;
        db.album_rows(|_, _| n += 1).expect("walk");
        eprintln!("album walk: {n} rows in {:.1} ms", ms(t));
        let t = Instant::now();
        db.facet_rows(false, |_, _| n += 1).expect("walk");
        eprintln!("facet walk: in {:.1} ms", ms(t));
        // The rows in memory, then the build alone.
        struct Row {
            id: i64,
            texts: [String; 4],
            year: Option<i64>,
            added: i64,
        }
        let mut rows: Vec<Row> = Vec::new();
        db.album_rows(|id, s| {
            rows.push(Row {
                id,
                texts: [s.artist, s.album_artist, s.album, s.path].map(str::to_string),
                year: s.year,
                added: s.added,
            })
        })
        .expect("walk");
        let t = Instant::now();
        let mut b = crate::library::albums::Builder::new();
        for r in &rows {
            let [artist, album_artist, album, path] = &r.texts;
            b.push(
                r.id,
                &crate::library::albums::AlbumSource {
                    artist,
                    album_artist,
                    album,
                    year: r.year,
                    added: r.added,
                    path,
                },
            );
        }
        eprintln!("album pushes: {:.1} ms", ms(t));
        let t = Instant::now();
        let built = b.finish();
        eprintln!(
            "album finish: {:.1} ms ({} albums)",
            ms(t),
            built.list.len()
        );
        drop((rows, built));
        let mut cache = AlbumCache::default();
        let t = Instant::now();
        let (albums, tracks, reader_bytes, ui_bytes) = {
            let ix = cache.index(&db, 0).expect("index");
            (
                ix.list.len(),
                ix.len(),
                ix.reader_bytes(),
                list_bytes(&ix.list),
            )
        };
        eprintln!(
            "album index: {albums} albums of {tracks} tracks in {:.1} ms \
             (shared list {:.1} MB, reader tables {:.1} MB)",
            ms(t),
            ui_bytes as f64 / 1_048_576.0,
            reader_bytes as f64 / 1_048_576.0
        );
        let ix = cache.index.as_ref().expect("index");
        for sort in Sort::ALL {
            let t = Instant::now();
            let shown = ix.list.shown(sort, None);
            eprintln!(
                "shown in {sort:?} order: {:.2} ms ({} tiles)",
                ms(t),
                shown.len()
            );
        }
        let mut facets = FacetCache::default();
        let genre = facets
            .index(&db, 0, &[Field::Genre], false)
            .expect("facets")
            .values(Field::Genre)
            .first()
            .map(|v| v.key.clone())
            .unwrap_or_default();
        let levels = vec![Level {
            field: Field::Genre,
            selected: vec![genre.clone()],
        }];
        let t = Instant::now();
        let c = facets.cascade(&levels, "").expect("cascade");
        let ids = facets
            .index
            .as_ref()
            .map(|f| f.ids(&c.result))
            .unwrap_or_default();
        let member = ix.albums_of(&ids);
        let narrowed = ix.list.shown(Sort::Album, Some(&member));
        eprintln!(
            "genre {genre:?}: {} tracks → {} albums in {:.1} ms",
            ids.len(),
            narrowed.len(),
            ms(t)
        );
        let keys: Vec<u64> = narrowed
            .iter()
            .take(3)
            .filter_map(|&i| ix.list.get(i))
            .map(|a| a.key)
            .collect();
        let t = Instant::now();
        let ids = ix.track_ids(&keys);
        let rows = db.tracks_by_ids(&ids).expect("rows");
        eprintln!(
            "three albums' tracks: {} rows in {:.1} ms",
            rows.len(),
            ms(t)
        );
        grid_ui_timings(ix.list.clone());
    }

    /// The UI thread's part over `list`: View › Album grid in a 1280×769
    /// window painted into an offscreen bitmap, with covers in view.
    fn grid_ui_timings(list: Arc<AlbumList>) {
        use crate::app::commands::Cmd;
        use crate::app::controller::Controller;
        use crate::sys::d2d::PixelImage;
        use crate::sys::window::Mods;
        use crate::ui::theme::{SystemTheme, ThemeMode};
        use std::time::Instant;
        let ms = |t: Instant| t.elapsed().as_secs_f64() * 1000.0;
        let _com = crate::sys::com::ComGuard::mta();
        let gfx = crate::sys::d2d::Gfx::new().expect("gfx");
        let u = crate::ui::state::UiState::new(ThemeMode::Light, SystemTheme::default());
        let mut c = Controller::new(crate::app::model::Model::new(), u);
        c.library_backed = true;
        c.layout(&gfx, 1280, 769);
        c.exec(&gfx, Cmd::AlbumGrid);
        let q = c.take_effects().grid_query.expect("asked for");
        let t = Instant::now();
        c.grid_answer(q.seq, list.clone(), None);
        eprintln!(
            "grid: {} albums shown in {:.2} ms (UI thread)",
            c.u.grid.shown.len(),
            ms(t)
        );
        let fill = |c: &mut Controller| {
            let px = c.grid_cover_px();
            let side = px as usize;
            for w in c.grid_covers_wanted(&|_| false) {
                let img = PixelImage {
                    w: px,
                    h: px,
                    data: vec![128; side * side * 4],
                    id: w.key,
                };
                c.put_grid_cover(w.key, px, img);
            }
        };
        let t = Instant::now();
        let wanted = c.grid_covers_wanted(&|_| false).len();
        eprintln!("covers wanted: {wanted} in {:.2} ms", ms(t));
        fill(&mut c);
        let target = gfx.bitmap_target(1280, 769).expect("target");
        let paint = |c: &Controller| {
            target
                .draw(&gfx, |cv| {
                    crate::ui::paint::paint_main(cv, &c.m, &c.u, &c.f)
                })
                .expect("paint");
        };
        paint(&c);
        let t = Instant::now();
        for _ in 0..20 {
            paint(&c);
        }
        eprintln!(
            "paint (whole window, covers in view): {:.2} ms",
            ms(t) / 20.0
        );
        let r = c.f.grid.expect("centre");
        let (x, y) = (r.x + 50, r.y + 100);
        let t = Instant::now();
        for _ in 0..50 {
            c.wheel(&gfx, -120, x, y, Mods::NONE);
            c.take_effects();
            fill(&mut c);
            paint(&c);
        }
        eprintln!("wheel a row + covers + paint: {:.2} ms", ms(t) / 50.0);
        let t = Instant::now();
        c.key_down(&gfx, 0x23, Mods::NONE, false);
        eprintln!("End: {:.2} ms (scroll {})", ms(t), c.u.grid.scroll[1]);
        for (i, name) in [(1, "artist"), (2, "year"), (3, "added"), (0, "album")] {
            let t = Instant::now();
            c.exec(&gfx, Cmd::GridSort(i));
            eprintln!("sort by {name}: {:.2} ms", ms(t));
        }
        let t = Instant::now();
        c.key_down(
            &gfx,
            0x41,
            Mods {
                ctrl: true,
                shift: false,
                alt: false,
            },
            false,
        );
        eprintln!(
            "Ctrl+A: {} selected in {:.2} ms",
            c.u.grid.selected.len(),
            ms(t)
        );
        eprintln!(
            "covers held: {} ({:.1} MB)",
            c.u.grid.covers.len(),
            c.u.grid.covers.bytes() as f64 / 1_048_576.0
        );
    }
}

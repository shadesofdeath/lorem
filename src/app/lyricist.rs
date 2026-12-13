//! Lyrics worker thread (§13, §5.1 "Net"): looks up the lyrics of the shown track
//! in README §13.1 order (embedded tags → `.lrc` / `.txt` → global folder →
//! cache → LRCLIB), prefetches the next track's, runs the search dialog's LRCLIB
//! queries and keeps the per-track offsets — all off the UI thread, with its
//! own database connection. Answers come back through `APP_LYRICS`.
//!
//! Work order: database writes (offsets, a picked search result) first, then
//! the newest lookup for the panel (older ones are dropped), the newest manual
//! search, and last the newest prefetch.

use crate::library::db::Db;
use crate::lyrics::lrclib::LrclibRecord;
use crate::lyrics::resolve::{self, Options, Outcome, Query, Resolution};
use crate::net::http::Http;
use crate::net::limit::RateLimiter;
use crate::sys::window::Poster;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;

/// Window message that wakes the UI for [`LyricsEvent`]s.
pub const APP_LYRICS: u32 = 7;

#[derive(Debug)]
pub enum LyricsEvent {
    /// Lyrics of lookup `seq` (`key`: the track's cache / offset key) with the
    /// user offset stored for it.
    Shown {
        seq: u64,
        key: String,
        resolution: Resolution,
        offset_ms: i32,
    },
    /// Results of manual search `seq` (error text for the dialog).
    Searched {
        seq: u64,
        result: Result<Vec<LrclibRecord>, String>,
    },
    /// A search result picked for `key` is stored; what to show for it now.
    Remembered {
        seq: u64,
        key: String,
        outcome: Result<Outcome, String>,
    },
}

enum Job {
    Show {
        seq: u64,
        query: Query,
        opts: Options,
    },
    Prefetch {
        query: Query,
        opts: Options,
    },
    Search {
        seq: u64,
        q: String,
    },
    Remember {
        seq: u64,
        query: Query,
        record: LrclibRecord,
        now_unix: i64,
    },
    Offset {
        key: String,
        offset_ms: i32,
    },
    ClearCache(crate::app::radio::Done),
    Quit,
}

/// Handle owned by the UI thread. Dropping it lets the thread end after its
/// current job without waiting (a lookup may wait for LRCLIB); [`stop`] waits.
///
/// [`stop`]: LyricsLoader::stop
pub struct LyricsLoader {
    tx: Sender<Job>,
    events: Receiver<LyricsEvent>,
    posted: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl LyricsLoader {
    /// Starts the thread. `db`: the library database (`None`: an in-memory one —
    /// nothing is kept, as in tests); `poster` wakes the UI; `http`: the LRCLIB
    /// client (`None`: local sources and the cache only).
    pub fn start(
        poster: Option<Poster>,
        db: Option<PathBuf>,
        http: Option<Arc<dyn Http>>,
        limiter: Arc<RateLimiter>,
    ) -> LyricsLoader {
        let (tx, rx) = mpsc::channel::<Job>();
        let (etx, erx) = mpsc::channel::<LyricsEvent>();
        let posted = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&posted);
        let send = move |e: LyricsEvent| {
            if etx.send(e).is_ok() && !flag.swap(true, Ordering::AcqRel) {
                if let Some(p) = &poster {
                    p.post(APP_LYRICS, 0, 0);
                }
            }
        };
        let thread = std::thread::Builder::new()
            .name("lorem-lyrics".into())
            .spawn(move || worker(rx, send, db, http, limiter))
            .ok();
        LyricsLoader {
            tx,
            events: erx,
            posted,
            thread,
        }
    }

    /// Lyrics for the panel (answered with [`LyricsEvent::Shown`]).
    pub fn show(&self, seq: u64, query: Query, opts: Options) {
        let _ = self.tx.send(Job::Show { seq, query, opts });
    }

    /// Looks up the next track ahead of time (§13.2): its LRCLIB answer lands in
    /// the cache; nothing is reported.
    pub fn prefetch(&self, query: Query, opts: Options) {
        let _ = self.tx.send(Job::Prefetch { query, opts });
    }

    /// "Search lyrics…" query (answered with [`LyricsEvent::Searched`]).
    pub fn search(&self, seq: u64, q: String) {
        let _ = self.tx.send(Job::Search { seq, q });
    }

    /// Stores the search result picked for `query` (answered with
    /// [`LyricsEvent::Remembered`]).
    pub fn remember(&self, seq: u64, query: Query, record: LrclibRecord, now_unix: i64) {
        let _ = self.tx.send(Job::Remember {
            seq,
            query,
            record,
            now_unix,
        });
    }

    /// Stores the user offset of a track (0 deletes it).
    pub fn set_offset(&self, key: String, offset_ms: i32) {
        let _ = self.tx.send(Job::Offset { key, offset_ms });
    }

    /// Preferences › Lyrics › Clear cache; `done` gets the number of entries
    /// removed (on the lyrics thread).
    pub fn clear_cache(&self, done: crate::app::radio::Done) {
        let _ = self.tx.send(Job::ClearCache(done));
    }

    /// Everything reported since the last call (re-arms the UI wake-up).
    pub fn take(&self) -> Vec<LyricsEvent> {
        self.posted.store(false, Ordering::Release);
        self.events.try_iter().collect()
    }

    /// Stops the thread and waits for it.
    pub fn stop(mut self) {
        let _ = self.tx.send(Job::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for LyricsLoader {
    fn drop(&mut self) {
        let _ = self.tx.send(Job::Quit);
    }
}

#[derive(Default)]
struct Pending {
    writes: std::collections::VecDeque<Job>,
    show: Option<(u64, Query, Options)>,
    search: Option<(u64, String)>,
    prefetch: Option<(Query, Options)>,
}

impl Pending {
    fn is_empty(&self) -> bool {
        self.writes.is_empty()
            && self.show.is_none()
            && self.search.is_none()
            && self.prefetch.is_none()
    }

    /// Queues a job; `false` for Quit.
    fn add(&mut self, job: Job) -> bool {
        match job {
            Job::Show { seq, query, opts } => self.show = Some((seq, query, opts)),
            Job::Prefetch { query, opts } => self.prefetch = Some((query, opts)),
            Job::Search { seq, q } => self.search = Some((seq, q)),
            Job::Quit => return false,
            w => self.writes.push_back(w),
        }
        true
    }

    fn drain(&mut self, rx: &Receiver<Job>) -> bool {
        loop {
            match rx.try_recv() {
                Ok(job) => {
                    if !self.add(job) {
                        return false;
                    }
                }
                Err(mpsc::TryRecvError::Empty) => return true,
                Err(mpsc::TryRecvError::Disconnected) => return false,
            }
        }
    }
}

fn worker(
    rx: Receiver<Job>,
    send: impl Fn(LyricsEvent),
    db: Option<PathBuf>,
    http: Option<Arc<dyn Http>>,
    limiter: Arc<RateLimiter>,
) {
    let db = match db
        .as_deref()
        .map(Db::open)
        .unwrap_or_else(Db::open_in_memory)
    {
        Ok(d) => d,
        Err(e) => {
            crate::log_error!("lyrics: cannot open the database: {e}");
            match Db::open_in_memory() {
                Ok(d) => d,
                Err(_) => return,
            }
        }
    };
    let mut pending = Pending::default();
    loop {
        if pending.is_empty() {
            match rx.recv() {
                Ok(job) => {
                    if !pending.add(job) {
                        return;
                    }
                }
                Err(_) => return,
            }
        }
        if !pending.drain(&rx) {
            return;
        }
        if let Some(job) = pending.writes.pop_front() {
            match job {
                Job::Offset { key, offset_ms } => {
                    if let Err(e) = db.set_lyrics_offset(&key, offset_ms) {
                        crate::log_error!("lyrics offset: {e}");
                    }
                }
                Job::Remember {
                    seq,
                    query,
                    record,
                    now_unix,
                } => {
                    let outcome = resolve::remember(&db, &query, &record, now_unix);
                    send(LyricsEvent::Remembered {
                        seq,
                        key: query.key(),
                        outcome,
                    });
                }
                Job::ClearCache(done) => {
                    let result = db.clear_lyrics_cache();
                    if let Err(e) = &result {
                        crate::log_error!("lyrics cache: {e}");
                    }
                    done(result);
                }
                _ => {}
            }
        } else if let Some((seq, query, opts)) = pending.show.take() {
            let resolution = resolve::resolve(&query, &opts, &db, http.as_deref(), &limiter);
            let key = query.key();
            let offset_ms = db.lyrics_offset(&key).unwrap_or(0);
            send(LyricsEvent::Shown {
                seq,
                key,
                resolution,
                offset_ms,
            });
        } else if let Some((seq, q)) = pending.search.take() {
            let result = match http.as_deref() {
                Some(h) => {
                    resolve::search_manual(h, &limiter, &q).map_err(|e| format!("LRCLIB: {e}"))
                }
                None => Err(format!("LRCLIB: {}", crate::t!("net.no_connection"))),
            };
            send(LyricsEvent::Searched { seq, result });
        } else if let Some((query, opts)) = pending.prefetch.take() {
            let _ = resolve::resolve(&query, &opts, &db, http.as_deref(), &limiter);
        }
    }
}

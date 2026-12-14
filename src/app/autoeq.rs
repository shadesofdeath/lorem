//! AutoEQ downloads for the Parametric EQ window (Faz 26): a worker thread that
//! loads AutoEQ's index of headphones and downloads the `ParametricEQ.txt` of the
//! one picked, over the application's HTTP client. The index is kept in
//! `<cache>\autoeq\INDEX.md` and reused for [`INDEX_CACHE`]; when a download
//! fails, an older copy stands in. Answers come back as [`AutoEqEvent`]s; the
//! owner's window is woken with the message it chose.
//!
//! Work order: a profile request replaces one that has not started (only the last
//! pick matters); the index is loaded once per request.

use crate::config::autoeq::{self, AutoEqError, IndexEntry, Profile};
use crate::net::http::{Http, NetError};
use crate::sys::window::Poster;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

/// How long a downloaded index is reused (AutoEQ adds headphones now and then).
pub const INDEX_CACHE: Duration = Duration::from_secs(7 * 24 * 3600);
/// The cached index, in the cache folder given to [`AutoEqService::start`].
pub const INDEX_FILE: &str = "INDEX.md";

#[derive(Debug)]
pub enum AutoEqEvent {
    /// The index (or why there is none, for the status line).
    Index(Result<Vec<IndexEntry>, String>),
    /// The profile of `entry` asked for with request number `seq`.
    Profile {
        seq: u64,
        entry: IndexEntry,
        result: Result<Profile, String>,
    },
}

enum Job {
    Index,
    Profile { seq: u64, entry: IndexEntry },
    Quit,
}

/// Handle owned by the window; dropping it ends the thread after its current job.
pub struct AutoEqService {
    tx: Sender<Job>,
    events: Receiver<AutoEqEvent>,
    posted: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl AutoEqService {
    /// Starts the thread. `poster` and `msg`: how to wake the owner when events
    /// wait (once until [`AutoEqService::take`]); `http`: the transport (`None`:
    /// offline, every download fails); `cache`: the folder of [`INDEX_FILE`].
    pub fn start(
        poster: Option<Poster>,
        msg: u32,
        http: Option<Arc<dyn Http>>,
        cache: Option<PathBuf>,
    ) -> AutoEqService {
        let (tx, rx) = mpsc::channel::<Job>();
        let (etx, erx) = mpsc::channel::<AutoEqEvent>();
        let posted = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&posted);
        let send = move |e: AutoEqEvent| {
            if etx.send(e).is_ok() && !flag.swap(true, Ordering::AcqRel) {
                if let Some(p) = &poster {
                    p.post(msg, 0, 0);
                }
            }
        };
        let thread = std::thread::Builder::new()
            .name("lorem-autoeq".into())
            .spawn(move || worker(rx, send, http, cache))
            .ok();
        AutoEqService {
            tx,
            events: erx,
            posted,
            thread,
        }
    }

    /// Loads the index (answered with [`AutoEqEvent::Index`]).
    pub fn load_index(&self) {
        let _ = self.tx.send(Job::Index);
    }

    /// Downloads `entry`'s profile (answered with [`AutoEqEvent::Profile`]).
    pub fn fetch(&self, seq: u64, entry: IndexEntry) {
        let _ = self.tx.send(Job::Profile { seq, entry });
    }

    /// Everything reported since the last call (re-arms the wake-up).
    pub fn take(&self) -> Vec<AutoEqEvent> {
        self.posted.store(false, Ordering::Release);
        self.events.try_iter().collect()
    }

    /// Stops the thread and waits for it (tests).
    pub fn stop(mut self) {
        let _ = self.tx.send(Job::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for AutoEqService {
    fn drop(&mut self) {
        let _ = self.tx.send(Job::Quit);
    }
}

fn worker(
    rx: Receiver<Job>,
    send: impl Fn(AutoEqEvent),
    http: Option<Arc<dyn Http>>,
    cache: Option<PathBuf>,
) {
    let http = http.as_deref();
    while let Ok(first) = rx.recv() {
        // Only the newest profile request is worth the wait.
        let (mut index, mut profile) = (false, None);
        let mut quit = false;
        for job in std::iter::once(first).chain(rx.try_iter()) {
            match job {
                Job::Index => index = true,
                Job::Profile { seq, entry } => profile = Some((seq, entry)),
                Job::Quit => quit = true,
            }
        }
        if quit {
            return;
        }
        if index {
            send(AutoEqEvent::Index(load_index(http, cache.as_deref())));
        }
        if let Some((seq, entry)) = profile {
            let result = match http {
                Some(h) => autoeq::fetch_profile(h, &entry).map_err(|e| error_text(&e)),
                None => Err(offline()),
            };
            send(AutoEqEvent::Profile { seq, entry, result });
        }
    }
}

/// The index from the cache when it is younger than [`INDEX_CACHE`], else
/// downloaded and stored; an older copy stands in when the download fails.
fn load_index(http: Option<&dyn Http>, dir: Option<&Path>) -> Result<Vec<IndexEntry>, String> {
    let path = dir.map(|d| d.join(INDEX_FILE));
    let read = |p: &Path| -> Option<(Vec<IndexEntry>, bool)> {
        let fresh = std::fs::metadata(p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < INDEX_CACHE);
        let text = std::fs::read_to_string(p).ok()?;
        let entries = autoeq::parse_index(&text);
        (!entries.is_empty()).then_some((entries, fresh))
    };
    let cached = path.as_deref().and_then(read);
    if let Some((entries, true)) = cached {
        return Ok(entries);
    }
    let fetched = match http {
        Some(h) => autoeq::fetch_index_text(h).map_err(|e| error_text(&e)),
        None => Err(offline()),
    };
    match fetched {
        Ok(text) => {
            if let Some(p) = &path {
                if let Some(d) = p.parent() {
                    let _ = std::fs::create_dir_all(d);
                }
                if let Err(e) = std::fs::write(p, &text) {
                    crate::log_error!("autoeq: cannot cache the index: {e}");
                }
            }
            Ok(autoeq::parse_index(&text))
        }
        Err(e) => {
            crate::log_error!("autoeq: index: {e}");
            cached.map(|(entries, _)| entries).ok_or(e)
        }
    }
}

/// A download failure as the window shows it (interface language).
fn error_text(e: &AutoEqError) -> String {
    match e {
        AutoEqError::Net(n) => n.to_string(),
        AutoEqError::NotFound => crate::t!("dialog.peq.not_found").to_string(),
        AutoEqError::Status(status) => NetError::Status(*status).to_string(),
        AutoEqError::TooLarge { .. } => crate::t!("dialog.peq.too_large").to_string(),
        AutoEqError::Invalid(_) => crate::t!("dialog.peq.invalid_download").to_string(),
    }
}

/// No HTTP client (snapshot mode, or WinHTTP could not start).
fn offline() -> String {
    crate::t!("net.no_client").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp::peq::BandKind;
    use crate::net::http::MockHttp;
    use std::time::{Instant, SystemTime};

    const INDEX: &str = "# Index\n\n\
        - [Sennheiser HD 650](./oratory1990/over-ear/Sennheiser%20HD%20650) by oratory1990\n\
        - [AKG K371](./crinacle/GRAS%2043AG-7%20over-ear/AKG%20K371) by crinacle on GRAS 43AG-7\n";

    const HD650: &str = "Preamp: -6.4 dB\n\
        Filter 1: ON LSC Fc 105 Hz Gain 6.5 dB Q 0.70\n\
        Filter 2: ON PK Fc 2950 Hz Gain -3.1 dB Q 2.25\n";

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> TempDir {
            let d =
                std::env::temp_dir().join(format!("lorem-autoeq-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            TempDir(d)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Waits for `n` events (or panics after 10 s).
    fn events(s: &AutoEqService, n: usize) -> Vec<AutoEqEvent> {
        let start = Instant::now();
        let mut all = Vec::new();
        while all.len() < n {
            all.extend(s.take());
            assert!(start.elapsed() < Duration::from_secs(10), "{all:?}");
            std::thread::sleep(Duration::from_millis(2));
        }
        all
    }

    fn index_of(e: &AutoEqEvent) -> &Result<Vec<IndexEntry>, String> {
        match e {
            AutoEqEvent::Index(r) => r,
            other => panic!("not the index: {other:?}"),
        }
    }

    #[test]
    fn the_index_is_downloaded_once_and_cached_for_a_week() {
        let dir = TempDir::new("cache");
        let mock = Arc::new(MockHttp::new());
        mock.on(autoeq::INDEX_URL, 200, INDEX);
        let http: Arc<dyn Http> = mock.clone();
        let s = AutoEqService::start(None, 1, Some(http.clone()), Some(dir.0.clone()));
        s.load_index();
        let ev = events(&s, 1);
        let entries = index_of(&ev[0]).as_ref().expect("index");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "Sennheiser HD 650");
        assert_eq!(mock.request_count(), 1);
        let cached = dir.0.join(INDEX_FILE);
        assert_eq!(std::fs::read_to_string(&cached).expect("cached"), INDEX);
        // Fresh: no second download.
        s.load_index();
        let ev = events(&s, 1);
        assert_eq!(index_of(&ev[0]).as_ref().map(Vec::len), Ok(2));
        assert_eq!(mock.request_count(), 1);
        s.stop();

        // Eight days old: downloaded again; when that fails the old copy is used.
        let old = SystemTime::now() - Duration::from_secs(8 * 24 * 3600);
        std::fs::File::options()
            .write(true)
            .open(&cached)
            .and_then(|f| f.set_modified(old))
            .expect("age the cache");
        let failing = Arc::new(MockHttp::new());
        failing.on(autoeq::INDEX_URL, 500, "");
        let http: Arc<dyn Http> = failing.clone();
        let s = AutoEqService::start(None, 1, Some(http), Some(dir.0.clone()));
        s.load_index();
        let ev = events(&s, 1);
        assert_eq!(index_of(&ev[0]).as_ref().map(Vec::len), Ok(2));
        assert_eq!(failing.request_count(), 1, "a stale cache is refreshed");
        s.stop();

        // No cache and no network: an error for the status line.
        let empty = TempDir::new("empty");
        let s = AutoEqService::start(None, 1, None, Some(empty.0.clone()));
        s.load_index();
        let ev = events(&s, 1);
        assert!(index_of(&ev[0]).is_err());
        s.stop();
    }

    #[test]
    fn a_profile_is_downloaded_for_an_entry() {
        let mock = Arc::new(MockHttp::new());
        let entries = autoeq::parse_index(INDEX);
        mock.on(&autoeq::profile_url(&entries[0]), 200, HD650);
        mock.on(&autoeq::profile_url(&entries[1]), 404, "Not Found");
        let http: Arc<dyn Http> = mock.clone();
        let s = AutoEqService::start(None, 1, Some(http), None);
        s.fetch(7, entries[0].clone());
        let ev = events(&s, 1);
        let AutoEqEvent::Profile { seq, entry, result } = &ev[0] else {
            panic!("{ev:?}");
        };
        assert_eq!((*seq, entry), (7, &entries[0]));
        let p = result.as_ref().expect("profile");
        assert_eq!(p.preamp_db, -6.4);
        assert_eq!(p.bands.len(), 2);
        assert_eq!(p.bands[0].kind, BandKind::LowShelf);
        // A missing file: an error text, nothing applied.
        s.fetch(8, entries[1].clone());
        let ev = events(&s, 1);
        let AutoEqEvent::Profile { seq: 8, result, .. } = &ev[0] else {
            panic!("{ev:?}");
        };
        assert!(result.is_err());
        let urls: Vec<String> = mock.requests().into_iter().map(|r| r.url).collect();
        assert_eq!(urls.len(), 2);
        assert!(urls[0].ends_with("Sennheiser%20HD%20650%20ParametricEQ.txt"));
        s.stop();
    }
}

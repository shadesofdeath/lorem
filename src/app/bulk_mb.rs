//! MusicBrainz lookups of the bulk tag editor (Faz 28) on a thread: the
//! releases titled like the selection's album, then the chosen release with
//! its media and tracks (`tags::musicbrainz`), through the application's
//! `Http` and paced for MusicBrainz (one request a second; a long wait comes
//! back as `MbError::Backoff`). Answers come back through [`APP_BULK_TAGS`];
//! the window keeps only the answer to its newest request.

use crate::net::http::Http;
use crate::net::limit::RateLimiter;
use crate::sys::window::Poster;
use crate::tags::musicbrainz::{self as mb, MbError, Release, ReleaseCandidate};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// `WM_APP` offset of the lookup's answers.
pub const APP_BULK_TAGS: u32 = 23;

/// What the window asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Releases titled `album` by `artist`; `tracks`: how many files are
    /// selected (a hint for the search).
    Search {
        artist: String,
        album: String,
        tracks: Option<u32>,
    },
    /// The release with this MBID, with its media and tracks.
    Fetch { id: String },
}

/// The answer to a [`Request`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    Found(Result<Vec<ReleaseCandidate>, MbError>),
    /// (Boxed: a release is much larger than the other answers.)
    Fetched(Result<Box<Release>, MbError>),
}

/// Carries out `req` (blocking): the thread's work.
pub fn lookup(http: &dyn Http, limiter: &RateLimiter, req: &Request) -> Answer {
    let paced = mb::limited(http, limiter);
    match req {
        Request::Search {
            artist,
            album,
            tracks,
        } => Answer::Found(mb::search_releases(&paced, artist, album, *tracks)),
        Request::Fetch { id } => Answer::Fetched(mb::fetch_release(&paced, id).map(Box::new)),
    }
}

/// The MusicBrainz pacing of the bulk tag editor: one for the whole session,
/// so a window opened again does not start a fresh budget.
pub fn shared_limiter() -> Arc<RateLimiter> {
    static LIMITER: OnceLock<Arc<RateLimiter>> = OnceLock::new();
    LIMITER
        .get_or_init(|| Arc::new(RateLimiter::new(Duration::from_secs(1))))
        .clone()
}

/// The lookup thread of one window. Dropping it lets the thread end after its
/// current request without waiting for it (a request may wait for the
/// network).
pub struct MbLookup {
    tx: Sender<(u64, Request)>,
    answers: Arc<Mutex<Vec<(u64, Answer)>>>,
    posted: Arc<AtomicBool>,
}

impl MbLookup {
    /// Starts the thread; `poster` wakes the window's owner with
    /// [`APP_BULK_TAGS`] when an answer is there.
    pub fn start(http: Arc<dyn Http>, limiter: Arc<RateLimiter>, poster: Option<Poster>) -> Self {
        let (tx, rx) = mpsc::channel::<(u64, Request)>();
        let answers = Arc::new(Mutex::new(Vec::new()));
        let posted = Arc::new(AtomicBool::new(false));
        let (out, flag) = (Arc::clone(&answers), Arc::clone(&posted));
        let spawned = std::thread::Builder::new()
            .name("lorem-bulk-mb".into())
            .spawn(move || {
                while let Ok(mut job) = rx.recv() {
                    // Only the newest request matters.
                    while let Ok(newer) = rx.try_recv() {
                        job = newer;
                    }
                    let (seq, req) = job;
                    let answer = lookup(http.as_ref(), &limiter, &req);
                    if let Ok(mut a) = out.lock() {
                        a.push((seq, answer));
                    }
                    if !flag.swap(true, Ordering::AcqRel) {
                        if let Some(p) = poster {
                            p.post(APP_BULK_TAGS, 0, 0);
                        }
                    }
                }
            });
        if let Err(e) = spawned {
            crate::log_error!("bulk tag editor lookup thread: {e}");
        }
        MbLookup {
            tx,
            answers,
            posted,
        }
    }

    /// Sends request `seq` (an older one still waiting is dropped).
    pub fn request(&self, seq: u64, req: Request) {
        let _ = self.tx.send((seq, req));
    }

    /// The answers that came in, oldest first.
    pub fn take(&self) -> Vec<(u64, Answer)> {
        self.posted.store(false, Ordering::Release);
        self.answers
            .lock()
            .map(|mut a| std::mem::take(&mut *a))
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::http::{MockHttp, NetError};
    use crate::net::limit::ManualClock;
    use std::time::Instant;

    const SEARCH_PREFIX: &str = "https://musicbrainz.org/ws/2/release/?query=";

    fn limiter() -> RateLimiter {
        RateLimiter::with_clock(Duration::ZERO, Arc::new(ManualClock::new()))
    }

    const SEARCH: &str = r#"{"count": 1, "offset": 0, "releases": [{
        "id": "5f6c2a3e-8b1d-4c9a-9e2f-1a7b3c5d7e90", "score": 100, "title": "Low Tide Radio",
        "status": "Official",
        "artist-credit": [{"name": "Northern Static", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static"}}],
        "date": "2019-03-15", "country": "GB", "track-count": 2,
        "media": [{"format": "CD", "track-count": 2}]}]}"#;

    #[test]
    fn lookup_searches_through_the_paced_client() {
        let http = MockHttp::new();
        http.on(SEARCH_PREFIX, 200, SEARCH);
        let req = Request::Search {
            artist: "Northern Static".into(),
            album: "Low Tide Radio".into(),
            tracks: Some(2),
        };
        let Answer::Found(Ok(found)) = lookup(&http, &limiter(), &req) else {
            panic!("search answer");
        };
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].title, "Low Tide Radio");
        assert_eq!(found[0].country.as_deref(), Some("GB"));
        assert_eq!(http.request_count(), 1);
        // A blank album asks nothing.
        let blank = Request::Search {
            artist: "x".into(),
            album: " ".into(),
            tracks: None,
        };
        assert_eq!(
            lookup(&http, &limiter(), &blank),
            Answer::Found(Ok(Vec::new()))
        );
        assert_eq!(http.request_count(), 1);
    }

    #[test]
    fn errors_come_back_as_answers() {
        let http = MockHttp::new();
        http.on_error(SEARCH_PREFIX, NetError::Timeout);
        let req = Request::Search {
            artist: String::new(),
            album: "Low Tide Radio".into(),
            tracks: None,
        };
        assert_eq!(
            lookup(&http, &limiter(), &req),
            Answer::Found(Err(MbError::Net(NetError::Timeout)))
        );
        let bad = Request::Fetch { id: "nope".into() };
        assert_eq!(
            lookup(&http, &limiter(), &bad),
            Answer::Fetched(Err(MbError::InvalidId("nope".into())))
        );
    }

    #[test]
    fn the_thread_answers_with_the_request_number() {
        let http = Arc::new(MockHttp::new());
        http.on(SEARCH_PREFIX, 200, SEARCH);
        let lookup = MbLookup::start(http.clone(), Arc::new(limiter()), None);
        lookup.request(
            7,
            Request::Search {
                artist: "Northern Static".into(),
                album: "Low Tide Radio".into(),
                tracks: None,
            },
        );
        let start = Instant::now();
        let mut got = Vec::new();
        while got.is_empty() && start.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(5));
            got = lookup.take();
        }
        assert_eq!(got.len(), 1, "an answer within the time limit");
        let (seq, answer) = &got[0];
        assert_eq!(*seq, 7);
        assert!(matches!(answer, Answer::Found(Ok(r)) if r.len() == 1));
        assert!(http.requests()[0].url.starts_with(SEARCH_PREFIX));
    }
}

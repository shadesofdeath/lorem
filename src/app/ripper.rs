//! Audio CD work off the UI thread (Faz 39): reading a disc (its TOC, CD-Text
//! and the MusicBrainz releases with its disc ID) before it plays or is
//! ripped, and the rip itself ([`crate::cd::rip::rip`]). Both report through
//! one coalesced `APP_CD` message.

use crate::cd::access::{CdAccess, Session};
use crate::cd::drive::CdError;
use crate::cd::rip::{RipEvent, RipOutcome, RipPlan};
use crate::net::http::Http;
use crate::net::limit::RateLimiter;
use crate::sys::window::Poster;
use crate::tags::musicbrainz::{self, DiscRelease};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const APP_CD: u32 = 39;

/// Progress reports of a track come at most this often.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

/// What a disc was read for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Play,
    Rip,
}

/// A disc read ([`DiscReader::read`]).
pub struct DiscRead {
    pub purpose: Purpose,
    pub letter: char,
    pub session: Result<Arc<Session>, CdError>,
    /// The MusicBrainz releases with the disc, best first (none when not
    /// asked), or why the lookup failed.
    pub releases: Result<Vec<DiscRelease>, String>,
}

/// MusicBrainz for a disc read: the client and its rate limit.
#[derive(Clone)]
pub struct Lookup {
    pub http: Arc<dyn Http>,
    pub limiter: Arc<RateLimiter>,
}

/// Wakes the UI thread once per batch of reports.
#[derive(Clone)]
struct Wake {
    posted: Arc<AtomicBool>,
    poster: Option<Poster>,
}

impl Wake {
    fn new(poster: Option<Poster>) -> Wake {
        Wake {
            posted: Arc::new(AtomicBool::new(false)),
            poster,
        }
    }

    fn post(&self) {
        if !self.posted.swap(true, Ordering::AcqRel) {
            if let Some(p) = &self.poster {
                p.post(APP_CD, 0, 0);
            }
        }
    }

    fn rearm(&self) {
        self.posted.store(false, Ordering::Release);
    }
}

/// Reads discs on short-lived threads, one per request.
pub struct DiscReader {
    tx: Sender<DiscRead>,
    rx: Receiver<DiscRead>,
    wake: Wake,
}

impl DiscReader {
    pub fn new(poster: Option<Poster>) -> DiscReader {
        let (tx, rx) = mpsc::channel();
        DiscReader {
            tx,
            rx,
            wake: Wake::new(poster),
        }
    }

    /// Reads the disc in `letter` again (a changed disc is seen), then looks
    /// it up on MusicBrainz with `lookup`.
    pub fn read(
        &self,
        access: Arc<CdAccess>,
        letter: char,
        purpose: Purpose,
        lookup: Option<Lookup>,
    ) {
        let tx = self.tx.clone();
        let wake = self.wake.clone();
        let spawned = std::thread::Builder::new()
            .name("lorem-cd-disc".into())
            .spawn(move || {
                let read = read_disc(&access, letter, purpose, lookup.as_ref());
                if tx.send(read).is_ok() {
                    wake.post();
                }
            });
        if let Err(e) = spawned {
            crate::log_error!("cd thread: {e}");
        }
    }

    /// Everything read since the last call (re-arms the UI wake-up).
    pub fn take(&self) -> Vec<DiscRead> {
        self.wake.rearm();
        self.rx.try_iter().collect()
    }
}

/// The blocking part of [`DiscReader::read`].
pub fn read_disc(
    access: &CdAccess,
    letter: char,
    purpose: Purpose,
    lookup: Option<&Lookup>,
) -> DiscRead {
    let session = access.refresh(letter);
    let releases = match (&session, lookup) {
        (Ok(s), Some(l)) => {
            let http = musicbrainz::limited(l.http.as_ref(), &l.limiter);
            musicbrainz::lookup_disc(
                &http,
                &s.disc_id,
                &crate::cd::discid::musicbrainz_toc(&s.toc),
                s.toc.audio_count(),
            )
            .map_err(|e| e.to_string())
        }
        _ => Ok(Vec::new()),
    };
    DiscRead {
        purpose,
        letter,
        session,
        releases,
    }
}

/// What a rip reports to the window.
#[derive(Clone, Debug, PartialEq)]
pub enum RipMsg {
    Event(RipEvent),
    /// Always the last report.
    Finished(Box<RipOutcome>),
}

/// A rip running on its own thread.
pub struct Ripper {
    events: Receiver<RipMsg>,
    wake: Wake,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Ripper {
    /// Rips `plan` from `session`. `http`: AccurateRip and, with `cover_of`
    /// (a release MBID), the front cover from the Cover Art Archive when the
    /// plan has none.
    pub fn start(
        session: Arc<Session>,
        mut plan: RipPlan,
        http: Option<Arc<dyn Http>>,
        cover_of: Option<String>,
        poster: Option<Poster>,
    ) -> Ripper {
        let (tx, rx) = mpsc::channel::<RipMsg>();
        let wake = Wake::new(poster);
        let cancel = Arc::new(AtomicBool::new(false));
        let (stop, w) = (Arc::clone(&cancel), wake.clone());
        let thread = std::thread::Builder::new()
            .name("lorem-rip".into())
            .spawn(move || {
                if plan.cover.is_none() {
                    if let (Some(h), Some(id)) = (&http, &cover_of) {
                        plan.cover = fetch_cover(h.as_ref(), id);
                    }
                }
                let send = |m: RipMsg| {
                    if tx.send(m).is_ok() {
                        w.post();
                    }
                };
                let mut last = Instant::now() - PROGRESS_EVERY;
                let outcome =
                    crate::cd::rip::rip(&session, &plan, http.as_deref(), &stop, &mut |e| {
                        if matches!(e, RipEvent::Progress(..)) {
                            if last.elapsed() < PROGRESS_EVERY {
                                return;
                            }
                            last = Instant::now();
                        }
                        send(RipMsg::Event(e));
                    });
                send(RipMsg::Finished(Box::new(outcome)));
            })
            .map_err(|e| crate::log_error!("rip thread: {e}"))
            .ok();
        Ripper {
            events: rx,
            wake,
            cancel,
            thread,
        }
    }

    /// Everything reported since the last call (re-arms the UI wake-up).
    pub fn take(&self) -> Vec<RipMsg> {
        self.wake.rearm();
        self.events.try_iter().collect()
    }

    /// Asks the rip to stop: the track being read is discarded.
    pub fn stop(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn stopping(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// The rip ended (or its thread is gone).
    pub fn finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }
}

impl Drop for Ripper {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The release's front cover from the Cover Art Archive (a picture, or none).
pub fn fetch_cover(http: &dyn Http, release_id: &str) -> Option<Vec<u8>> {
    use crate::art::musicbrainz::{cover_url, sniff_image};
    let req = crate::net::http::Request::get(cover_url(release_id))
        .header("User-Agent", &musicbrainz::user_agent());
    let resp = crate::net::http::fetch(http, &req).ok()?;
    (resp.is_success() && sniff_image(&resp.body).is_some()).then_some(resp.body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cd::drive::{MockDisc, MockDrive, MockOpener};
    use crate::net::http::MockHttp;

    fn access() -> Arc<CdAccess> {
        Arc::new(CdAccess::new(Box::new(MockOpener {
            drives: vec![MockDrive::new('D', Some(MockDisc::demo()))],
        })))
    }

    #[test]
    fn a_disc_read_brings_its_releases() {
        let access = access();
        let disc_id = access.session('D').unwrap().disc_id.clone();
        let http = Arc::new(MockHttp::new());
        http.on(
            "https://musicbrainz.org/ws/2/discid/",
            200,
            &crate::cd::meta::demo_disc_json(&disc_id),
        );
        let lookup = Lookup {
            http: http.clone(),
            limiter: Arc::new(RateLimiter::new(Duration::ZERO)),
        };
        let read = read_disc(&access, 'D', Purpose::Play, Some(&lookup));
        assert_eq!(read.session.unwrap().toc.audio_count(), 3);
        let releases = read.releases.unwrap();
        assert_eq!(releases.len(), 2);
        assert_eq!(http.request_count(), 1);
        // Without a lookup: no request.
        let read = read_disc(&access, 'D', Purpose::Rip, None);
        assert_eq!(read.releases.unwrap().len(), 0);
        assert_eq!(http.request_count(), 1);
        // An empty drive.
        let empty = CdAccess::new(Box::new(MockOpener {
            drives: vec![MockDrive::new('E', None)],
        }));
        let read = read_disc(&empty, 'E', Purpose::Play, Some(&lookup));
        assert!(matches!(read.session, Err(CdError::NoDisc)));
    }

    #[test]
    fn the_cover_must_be_a_picture() {
        let http = MockHttp::new();
        http.on_with_headers(
            "https://coverartarchive.org/release/r1/",
            200,
            &[],
            b"\xFF\xD8\xFFjpeg",
        );
        http.on("https://coverartarchive.org/release/r2/", 200, "<html>");
        assert!(fetch_cover(&http, "r1").is_some());
        assert!(fetch_cover(&http, "r2").is_none());
        assert!(fetch_cover(&http, "r3").is_none());
    }
}

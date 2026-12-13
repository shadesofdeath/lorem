//! Album art loader thread (§12): its own COM apartment and Direct2D/WIC factory
//! resolve covers away from the UI thread — embedded picture, folder files, then
//! the online cover (downloaded only for the playing album, cached on disk). The
//! newest art panel request wins over older ones and over group thumbnails;
//! answers come back through `APP_ART`.

use crate::art::cache::Cache;
use crate::art::lookup::{self, ArtOptions, ArtRequest, RateLimiter};
use crate::art::Source;
use crate::net::http::Http;
use crate::sys::com::ComGuard;
use crate::sys::d2d::{Gfx, PixelImage};
use crate::sys::window::Poster;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;

/// Window message that wakes the UI for [`ArtEvent`]s.
pub const APP_ART: u32 = 6;

/// Thumbnail requests kept waiting at most (the newest; older ones scrolled away).
const MAX_THUMBS: usize = 128;

#[derive(Debug)]
pub enum ArtEvent {
    /// Art panel cover for request `seq`; `None`: no cover (the placeholder). When
    /// an online lookup follows, a second answer for the same `seq` comes after it.
    Panel {
        seq: u64,
        image: Option<PixelImage>,
        source: Option<Source>,
    },
    /// Group header thumbnail of album `key`, `px` pixels; `None`: none found.
    Thumb {
        key: u64,
        px: u32,
        image: Option<PixelImage>,
    },
}

/// What a request may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reach {
    /// Preferences "online album art": downloaded covers are shown at all.
    pub online: bool,
    /// May download (the playing album, §12).
    pub fetch: bool,
}

enum Job {
    Panel {
        seq: u64,
        req: ArtRequest,
        reach: Reach,
    },
    Thumb {
        key: u64,
        req: ArtRequest,
        online: bool,
    },
    /// Work on the disk cache, done before any lookup.
    Chore(Chore),
    Quit,
}

/// Preferences › Album Art: changes to the disk cache, made on this thread so
/// they never race a lookup that writes to it.
enum Chore {
    /// Clear cache; the closure gets how many covers went.
    Clear(crate::app::radio::Done),
    /// A new size limit in bytes.
    Limit(u64),
}

/// Handle owned by the UI thread. Dropping it lets the thread end after its current
/// job without waiting for it (an online lookup can take seconds; exit must not);
/// [`ArtLoader::stop`] waits.
pub struct ArtLoader {
    tx: Sender<Job>,
    events: Receiver<ArtEvent>,
    posted: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ArtLoader {
    /// Starts the thread; `poster` wakes the UI (none in tests), `http` is the
    /// client for online covers (none: local and cached covers only).
    pub fn start(
        poster: Option<Poster>,
        cache: Arc<Cache>,
        http: Option<Arc<dyn Http>>,
        limiter: Arc<RateLimiter>,
    ) -> ArtLoader {
        let (tx, rx) = mpsc::channel::<Job>();
        let (etx, erx) = mpsc::channel::<ArtEvent>();
        let posted = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&posted);
        let send = move |e: ArtEvent| {
            if etx.send(e).is_ok() && !flag.swap(true, Ordering::AcqRel) {
                if let Some(p) = &poster {
                    p.post(APP_ART, 0, 0);
                }
            }
        };
        let thread = std::thread::Builder::new()
            .name("lorem-art".into())
            .spawn(move || worker(rx, send, cache, http, limiter))
            .ok();
        ArtLoader {
            tx,
            events: erx,
            posted,
            thread,
        }
    }

    /// Cover for the art panel (answered with [`ArtEvent::Panel`]).
    pub fn panel(&self, seq: u64, req: ArtRequest, reach: Reach) {
        let _ = self.tx.send(Job::Panel { seq, req, reach });
    }

    /// Group header thumbnail (answered with [`ArtEvent::Thumb`]); never downloads.
    pub fn thumb(&self, key: u64, req: ArtRequest, online: bool) {
        let _ = self.tx.send(Job::Thumb { key, req, online });
    }

    /// Deletes every cached cover after the job in progress; `done` gets the
    /// outcome on the art thread.
    pub fn clear_cache(&self, done: crate::app::radio::Done) {
        let _ = self.tx.send(Job::Chore(Chore::Clear(done)));
    }

    /// Keeps the disk cache under `bytes` from now on (evicting at once).
    pub fn set_cache_limit(&self, bytes: u64) {
        let _ = self.tx.send(Job::Chore(Chore::Limit(bytes)));
    }

    /// Everything reported since the last call (re-arms the UI wake-up).
    pub fn take(&self) -> Vec<ArtEvent> {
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

impl Drop for ArtLoader {
    fn drop(&mut self) {
        let _ = self.tx.send(Job::Quit);
    }
}

/// Requests not handled yet: cache chores, the newest panel request and the
/// thumbnails.
#[derive(Default)]
struct Pending {
    /// In the order they came.
    chores: Vec<Chore>,
    panel: Option<(u64, ArtRequest, Reach)>,
    /// Oldest first; the newest is served first.
    thumbs: Vec<(u64, ArtRequest, bool)>,
}

impl Pending {
    fn is_empty(&self) -> bool {
        self.chores.is_empty() && self.panel.is_none() && self.thumbs.is_empty()
    }

    /// Queues a job; `false` for Quit.
    fn add(&mut self, job: Job) -> bool {
        match job {
            Job::Panel { seq, req, reach } => self.panel = Some((seq, req, reach)),
            Job::Thumb { key, req, online } => {
                self.thumbs.retain(|(k, r, _)| *k != key || r.px != req.px);
                self.thumbs.push((key, req, online));
                if self.thumbs.len() > MAX_THUMBS {
                    self.thumbs.remove(0);
                }
            }
            Job::Chore(c) => self.chores.push(c),
            Job::Quit => return false,
        }
        true
    }

    /// Takes every queued job; `false` once Quit came (or the UI side is gone).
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
    send: impl Fn(ArtEvent),
    cache: Arc<Cache>,
    http: Option<Arc<dyn Http>>,
    limiter: Arc<RateLimiter>,
) {
    let _com = ComGuard::mta();
    let gfx = match Gfx::new() {
        Ok(g) => g,
        Err(e) => {
            crate::log_error!("album art: no graphics factory: {e}");
            return;
        }
    };
    // Probed on the first lookup: WIC's WebP codec loads several system DLLs
    // (~0.5 MB at start-up) that an idle player never needs.
    let mut webp: Option<bool> = None;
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
        if !pending.chores.is_empty() {
            for chore in std::mem::take(&mut pending.chores) {
                match chore {
                    Chore::Clear(done) => done(cache.clear().map_err(|e| e.to_string())),
                    Chore::Limit(bytes) => {
                        cache.set_limit(bytes);
                    }
                }
            }
            continue;
        }
        if let Some((seq, req, reach)) = pending.panel.take() {
            let opts = ArtOptions {
                online: reach.online,
                webp: *webp.get_or_insert_with(|| crate::sys::wic::has_webp(&gfx)),
                ..ArtOptions::default()
            };
            if let Some(r) = lookup::resolve_local(&req, &opts, &gfx)
                .or_else(|| lookup::resolve_online(&req, &opts, None, &limiter, &cache, &gfx))
            {
                send(ArtEvent::Panel {
                    seq,
                    image: Some(r.image),
                    source: Some(r.source),
                });
                continue;
            }
            send(ArtEvent::Panel {
                seq,
                image: None,
                source: None,
            });
            let Some(http) = http.as_deref().filter(|_| reach.fetch && reach.online) else {
                continue;
            };
            if req.album.trim().is_empty() {
                continue;
            }
            // A newer panel request makes the download pointless.
            if !pending.drain(&rx) {
                return;
            }
            if pending.panel.is_some() {
                continue;
            }
            if let Some(r) = lookup::resolve_online(&req, &opts, Some(http), &limiter, &cache, &gfx)
            {
                send(ArtEvent::Panel {
                    seq,
                    image: Some(r.image),
                    source: Some(r.source),
                });
            }
        } else if let Some((key, req, online)) = pending.thumbs.pop() {
            let opts = ArtOptions {
                online,
                webp: *webp.get_or_insert_with(|| crate::sys::wic::has_webp(&gfx)),
                ..ArtOptions::default()
            };
            let px = req.px;
            let image = lookup::resolve(&req, &opts, None, &limiter, &cache, &gfx).map(|r| r.image);
            send(ArtEvent::Thumb { key, px, image });
        }
    }
}

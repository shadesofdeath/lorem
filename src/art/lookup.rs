//! The README §12 resolution order for one album: embedded picture → folder
//! files → online (only when enabled and nothing local was found): the disk
//! cache, then MusicBrainz → best match's MBID → Cover Art Archive
//! `front-500`.
//!
//! Everything here blocks (file I/O, WIC decoding, HTTP): run it on the art
//! thread (§5.1), which initialises COM (`ComGuard::mta()`) and owns its own
//! [`Gfx`]. Failures never surface as errors — a cover that cannot be found,
//! read, decoded or downloaded is `None` (online failures are logged).
//!
//! - Only online results go to the disk cache. Local sources are the truth
//!   and may change at any time (tag editor, a new `cover.jpg`); a per-album
//!   cache entry could not even tell two files' embedded pictures apart. They
//!   are read and scaled again on every call (the UI keeps the visible
//!   bitmaps in memory, §12).
//! - Online art is at most [`ONLINE_PX`] (the CAA image size): the 500 px
//!   entry doubles as the master that smaller sizes are scaled from, so an
//!   album is downloaded once however many sizes the UI asks for.
//! - MusicBrainz requests go through a [`RateLimiter`] shared by all callers
//!   (one request per second, exponential back-off after HTTP 503/429). A call
//!   never waits longer than [`ArtOptions::max_wait_ms`] for it: during a long
//!   back-off the online step is skipped and the album is tried again on the
//!   next call. A search without a match is not remembered; §12 limits online
//!   lookups to the playing album, so that is one request per album change.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::cache::{self, Cache};
use super::local;
use super::musicbrainz::{self, ArtNetError, CoverResult};
use super::Source;
use crate::net::http::Http;
use crate::sys::d2d::{Gfx, PixelImage};
use crate::sys::wic;

/// Size of the Cover Art Archive image (`front-500`) and the largest online
/// cache entry; requests for larger sizes (or 0) get this one.
pub const ONLINE_PX: u32 = 500;

/// Default [`ArtOptions::max_wait_ms`].
pub const DEFAULT_MAX_WAIT_MS: u64 = 5_000;

/// Default [`ArtOptions::max_retries`].
pub const DEFAULT_MAX_RETRIES: u32 = 2;

/// User-Agent for MusicBrainz and the Cover Art Archive (README §12):
/// `Lorem/<version> ( https://github.com/shadesofdeath/lorem )`.
pub fn user_agent() -> String {
    crate::build_info::user_agent_with_contact()
}

/// The album to find a cover for.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ArtRequest {
    /// An audio file of the album: embedded picture and folder files.
    pub path: PathBuf,
    pub artist: String,
    pub album_artist: String,
    pub album: String,
    /// Longer side of the wanted image in physical pixels (0 = original size;
    /// images are never enlarged).
    pub px: u32,
}

impl ArtRequest {
    /// Album artist, or the artist when the album artist is empty: the artist
    /// of the cache key and of the MusicBrainz query.
    pub fn key_artist(&self) -> &str {
        if self.album_artist.trim().is_empty() {
            &self.artist
        } else {
            &self.album_artist
        }
    }

    /// Disk cache key ([`cache::key`] of [`ArtRequest::key_artist`] and album).
    pub fn key(&self) -> u64 {
        cache::key(self.key_artist(), &self.album)
    }
}

/// Lookup settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtOptions {
    /// Preferences "online album art" (default on). Off: neither downloads nor
    /// previously downloaded covers are used.
    pub online: bool,
    /// WIC has a WebP decoder ([`wic::has_webp`]): `.webp` folder files count.
    pub webp: bool,
    /// Longest wait for the MusicBrainz rate limit / back-off in one call.
    pub max_wait_ms: u64,
    /// Further attempts after a 503/429 within one call.
    pub max_retries: u32,
}

impl Default for ArtOptions {
    fn default() -> Self {
        Self {
            online: true,
            webp: false,
            max_wait_ms: DEFAULT_MAX_WAIT_MS,
            max_retries: DEFAULT_MAX_RETRIES,
        }
    }
}

/// A found cover, decoded for display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtResult {
    /// Premultiplied BGRA, longer side at most the requested size. Every
    /// result gets a fresh `id`: `forget_image` the previous one on replace.
    pub image: PixelImage,
    pub source: Source,
    /// Served from the disk cache (no download, no decoding of the original).
    pub from_cache: bool,
}

/// Monotonic time and sleeping, injectable so tests never really wait.
pub trait Clock: Send + Sync {
    /// Milliseconds on a monotonic time line.
    fn now_ms(&self) -> u64;
    /// Blocks until `now_ms() >= t`.
    fn sleep_until_ms(&self, t: u64);
}

/// The real clock ([`Instant`] + [`std::thread::sleep`]).
#[derive(Debug, Clone, Copy)]
pub struct SystemClock {
    origin: Instant,
}

impl SystemClock {
    pub fn new() -> SystemClock {
        SystemClock {
            origin: Instant::now(),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        SystemClock::new()
    }
}

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn sleep_until_ms(&self, t: u64) {
        let now = self.now_ms();
        if t > now {
            std::thread::sleep(Duration::from_millis(t - now));
        }
    }
}

/// Request pacing for one web service plus exponential back-off after HTTP
/// 503/429 — MusicBrainz allows one request per second per IP (§12). Share
/// one instance between all callers (e.g. in an `Arc`); requests from
/// several threads are given consecutive slots `interval` apart.
pub struct RateLimiter {
    interval_ms: u64,
    clock: Arc<dyn Clock>,
    state: Mutex<LimiterState>,
}

#[derive(Debug, Default)]
struct LimiterState {
    /// Earliest start of the next request.
    next_ms: u64,
    /// Consecutive back-offs.
    attempt: u32,
}

impl std::fmt::Debug for RateLimiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RateLimiter")
            .field("interval_ms", &self.interval_ms)
            .field("state", &*self.lock())
            .finish_non_exhaustive()
    }
}

impl RateLimiter {
    /// At most one request per `interval_ms`, on the real clock.
    pub fn new(interval_ms: u64) -> RateLimiter {
        RateLimiter::with_clock(interval_ms, Arc::new(SystemClock::new()))
    }

    /// Same on an injected clock (tests).
    pub fn with_clock(interval_ms: u64, clock: Arc<dyn Clock>) -> RateLimiter {
        RateLimiter {
            interval_ms,
            clock,
            state: Mutex::new(LimiterState::default()),
        }
    }

    /// The MusicBrainz limiter: [`musicbrainz::MIN_INTERVAL_MS`] (1 s).
    pub fn musicbrainz() -> RateLimiter {
        RateLimiter::new(musicbrainz::MIN_INTERVAL_MS)
    }

    pub fn interval_ms(&self) -> u64 {
        self.interval_ms
    }

    /// Takes the next free request slot and sleeps until it starts; returns
    /// the slot's start on the limiter's clock. When the slot (rate limit or
    /// back-off) is more than `max_wait_ms` away, nothing is reserved and
    /// `None` comes back at once.
    pub fn acquire(&self, max_wait_ms: u64) -> Option<u64> {
        let slot = {
            let mut state = self.lock();
            let now = self.clock.now_ms();
            let start = state.next_ms.max(now);
            if start - now > max_wait_ms {
                return None;
            }
            state.next_ms = start.saturating_add(self.interval_ms);
            start
        };
        self.clock.sleep_until_ms(slot);
        Some(slot)
    }

    /// Milliseconds until a request may start (0 = now).
    pub fn wait_ms(&self) -> u64 {
        let next = self.lock().next_ms;
        next.saturating_sub(self.clock.now_ms())
    }

    /// Records HTTP 503/429: no request for `retry_after_s` seconds; counts
    /// one more consecutive back-off.
    pub fn back_off(&self, retry_after_s: u64) {
        let mut state = self.lock();
        let until = self
            .clock
            .now_ms()
            .saturating_add(retry_after_s.saturating_mul(1000));
        state.next_ms = state.next_ms.max(until);
        state.attempt = state.attempt.saturating_add(1);
    }

    /// Records a normal answer: back-offs start again from the first step.
    pub fn succeeded(&self) {
        self.lock().attempt = 0;
    }

    /// Consecutive back-offs so far: the `attempt` of
    /// [`musicbrainz::fetch_cover_attempt`] (0, 1, 2… → 2 s, 4 s, 8 s…).
    pub fn attempt(&self) -> u32 {
        self.lock().attempt
    }

    fn lock(&self) -> MutexGuard<'_, LimiterState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The cover for `req` in §12 order: [`resolve_local`], then
/// [`resolve_online`]. `http` = `None` uses previously downloaded covers but
/// sends no request (e.g. for albums other than the playing one).
pub fn resolve(
    req: &ArtRequest,
    opts: &ArtOptions,
    http: Option<&dyn Http>,
    limiter: &RateLimiter,
    cache: &Cache,
    gfx: &Gfx,
) -> Option<ArtResult> {
    resolve_local(req, opts, gfx).or_else(|| resolve_online(req, opts, http, limiter, cache, gfx))
}

/// Embedded picture, then folder files (a candidate that does not decode is
/// skipped), scaled to `req.px`. Never touches the cache or the network.
pub fn resolve_local(req: &ArtRequest, opts: &ArtOptions, gfx: &Gfx) -> Option<ArtResult> {
    if let Some(bytes) = local::embedded_picture(&req.path) {
        if let Some(image) = decode(gfx, &bytes, req.px) {
            return Some(ArtResult {
                image,
                source: Source::Embedded,
                from_cache: false,
            });
        }
        crate::log_debug!(
            "album art: embedded picture of {:?} does not decode",
            req.path
        );
    }
    let dir = local::parent_dir(&req.path);
    for path in local::folder_images(&dir, &req.album, opts.webp) {
        let Some(bytes) = local::read_image(&path) else {
            continue;
        };
        if let Some(image) = decode(gfx, &bytes, req.px) {
            return Some(ArtResult {
                image,
                source: Source::Folder(path),
                from_cache: false,
            });
        }
        crate::log_debug!("album art: {:?} does not decode", path);
    }
    None
}

/// The online cover (when `opts.online` and the album is not blank): the disk
/// cache entry for the size, else one scaled from the cached 500 px master,
/// else — with `http` — a MusicBrainz search and the Cover Art Archive image,
/// stored in the cache as the master and the requested size.
pub fn resolve_online(
    req: &ArtRequest,
    opts: &ArtOptions,
    http: Option<&dyn Http>,
    limiter: &RateLimiter,
    cache: &Cache,
    gfx: &Gfx,
) -> Option<ArtResult> {
    if !opts.online || req.album.trim().is_empty() {
        return None;
    }
    let key = req.key();
    let px = online_px(req.px);
    let cached = |image| {
        Some(ArtResult {
            image,
            source: Source::Online,
            from_cache: true,
        })
    };
    if let Some(image) = cached_image(cache, key, px, gfx) {
        return cached(image);
    }
    if px != ONLINE_PX {
        if let Some(master) = cache.get(key, ONLINE_PX) {
            if let Some(image) = decode(gfx, &master, px) {
                store(cache, gfx, key, px, &image);
                return cached(image);
            }
            cache.remove(key, ONLINE_PX);
        }
    }
    let bytes = download(req, opts, http?, limiter)?;
    let Some(master) = decode(gfx, &bytes, ONLINE_PX) else {
        crate::log_warn!(
            "album art: downloaded cover for {:?} does not decode",
            req.album
        );
        return None;
    };
    store(cache, gfx, key, ONLINE_PX, &master);
    let image = if px == ONLINE_PX {
        master
    } else {
        let image = decode(gfx, &bytes, px)?;
        store(cache, gfx, key, px, &image);
        image
    };
    Some(ArtResult {
        image,
        source: Source::Online,
        from_cache: false,
    })
}

/// The cover at original size for "Save cover as…" / "Copy" (§12): the local
/// source's own bytes, else (online enabled) the cached 500 px online cover
/// as PNG. Never downloads.
pub fn original(req: &ArtRequest, opts: &ArtOptions, cache: &Cache) -> Option<(Vec<u8>, Source)> {
    if let Some(found) = local::find_local(&req.path, &req.album, opts.webp) {
        return Some(found);
    }
    if !opts.online || req.album.trim().is_empty() {
        return None;
    }
    cache
        .get(req.key(), ONLINE_PX)
        .map(|png| (png, Source::Online))
}

/// Cache size for an online request.
fn online_px(px: u32) -> u32 {
    if px == 0 || px >= ONLINE_PX {
        ONLINE_PX
    } else {
        px
    }
}

/// MusicBrainz search + Cover Art Archive download, paced by `limiter`.
fn download(
    req: &ArtRequest,
    opts: &ArtOptions,
    http: &dyn Http,
    limiter: &RateLimiter,
) -> Option<Vec<u8>> {
    let ua = user_agent();
    for _ in 0..=opts.max_retries {
        if limiter.acquire(opts.max_wait_ms).is_none() {
            crate::log_debug!(
                "album art: MusicBrainz back-off ({} ms), {:?} skipped",
                limiter.wait_ms(),
                req.album
            );
            return None;
        }
        match musicbrainz::fetch_cover_attempt(
            http,
            &ua,
            &req.album,
            req.key_artist(),
            limiter.attempt(),
        ) {
            Ok(CoverResult::Image(bytes)) => {
                limiter.succeeded();
                return Some(bytes);
            }
            Ok(CoverResult::NotFound) => {
                limiter.succeeded();
                return None;
            }
            Ok(CoverResult::Backoff { retry_after_s }) => limiter.back_off(retry_after_s),
            Err(e) => {
                // The service answered (just not usefully): no longer backing off.
                if !matches!(e, ArtNetError::Net(_)) {
                    limiter.succeeded();
                }
                crate::log_warn!("{e} ({:?})", req.album);
                return None;
            }
        }
    }
    None
}

/// The cached PNG `(key, px)` decoded; an entry that does not decode is deleted.
fn cached_image(cache: &Cache, key: u64, px: u32, gfx: &Gfx) -> Option<PixelImage> {
    let png = cache.get(key, px)?;
    let image = decode(gfx, &png, 0);
    if image.is_none() {
        cache.remove(key, px);
    }
    image
}

/// Stores `image` as the cache entry `(key, px)`; failures are only logged.
fn store(cache: &Cache, gfx: &Gfx, key: u64, px: u32, image: &PixelImage) {
    let stored = cache::to_png(gfx, image)
        .map_err(|e| e.to_string())
        .and_then(|png| cache.put(key, px, &png).map_err(|e| e.to_string()));
    if let Err(e) = stored {
        crate::log_warn!(
            "album art cache: cannot store {}: {e}",
            cache::file_name(key, px)
        );
    }
}

/// Decodes and scales an encoded image, with a fresh image id.
fn decode(gfx: &Gfx, bytes: &[u8], px: u32) -> Option<PixelImage> {
    wic::decode_bytes(gfx, bytes, px, next_image_id()).ok()
}

/// Unique ids for art bitmaps (high byte tagged to stay clear of other ids).
fn next_image_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    0xA7 << 56 | NEXT.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn online_sizes_are_capped_at_the_caa_size() {
        assert_eq!(online_px(0), ONLINE_PX);
        assert_eq!(online_px(32), 32);
        assert_eq!(online_px(499), 499);
        assert_eq!(online_px(500), 500);
        assert_eq!(online_px(960), 500);
    }

    #[test]
    fn key_artist_falls_back_to_artist() {
        let mut req = ArtRequest {
            artist: "Track Artist".into(),
            album: "Album".into(),
            ..ArtRequest::default()
        };
        assert_eq!(req.key_artist(), "Track Artist");
        req.album_artist = "  ".into();
        assert_eq!(req.key_artist(), "Track Artist");
        req.album_artist = "Various Artists".into();
        assert_eq!(req.key_artist(), "Various Artists");
        assert_eq!(req.key(), cache::key("various artists", "ALBUM"));
    }

    #[test]
    fn image_ids_are_unique_and_tagged() {
        let a = next_image_id();
        let b = next_image_id();
        assert_ne!(a, b);
        assert_eq!(a >> 56, 0xA7);
    }

    #[test]
    fn user_agent_has_contact() {
        assert_eq!(
            user_agent(),
            format!(
                "Lorem/{} ( https://github.com/shadesofdeath/lorem )",
                env!("CARGO_PKG_VERSION")
            )
        );
    }
}

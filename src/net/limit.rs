//! Per-host request spacing for the online services (README §12: MusicBrainz at
//! most one request per second; §13.2: LRCLIB at most one request per second and
//! `Retry-After` honoured on 429).
//!
//! A [`RateLimiter`] keeps, per host, the earliest time the next request may
//! start: the previous request's start plus the host's minimum interval, or a
//! later "not before" time set from a 429 `Retry-After` or a 503 back-off
//! ([`RateLimiter::honour`]). Callers reserve a slot before sending
//! ([`RateLimiter::acquire`], [`RateLimiter::acquire_within`]); [`LimitedHttp`]
//! wraps any [`Http`] and does both for every request.
//!
//! The limiter is `Send + Sync`: share one through an `Arc` between all threads
//! that talk to the same services. A slot is reserved under the lock and the
//! wait happens outside it, so concurrent callers queue up one interval apart.
//! Time comes from a [`Clock`]; tests inject a [`ManualClock`], whose `sleep`
//! only advances its own time.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::http::{Http, NetError, Request, Response};
use super::url;

/// Wait after a 429 without a usable `Retry-After` header.
pub const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(60);
/// First back-off step after a 503; doubles with every further consecutive 503.
pub const BACKOFF_BASE: Duration = Duration::from_secs(2);
/// Upper bound of every deferral; longer `Retry-After` values are cut to it.
pub const MAX_DEFER: Duration = Duration::from_secs(3_600);

/// Source of time for a [`RateLimiter`].
pub trait Clock: Send + Sync {
    /// Monotonic current time.
    fn now(&self) -> Instant;
    /// Blocks the calling thread for `d`.
    fn sleep(&self, d: Duration);
}

/// The real clock: [`Instant::now`] and [`std::thread::sleep`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

/// Test clock: time only moves through [`ManualClock::advance`] and `sleep`,
/// which returns at once after advancing the time and recording the duration.
#[derive(Debug)]
pub struct ManualClock {
    start: Instant,
    state: Mutex<ManualState>,
}

#[derive(Debug, Default)]
struct ManualState {
    elapsed: Duration,
    sleeps: Vec<Duration>,
}

impl ManualClock {
    pub fn new() -> Self {
        Self {
            start: Instant::now(),
            state: Mutex::new(ManualState::default()),
        }
    }

    /// Moves the time forward by `d` (not recorded as a sleep).
    pub fn advance(&self, d: Duration) {
        let mut state = self.lock();
        state.elapsed = state.elapsed.saturating_add(d);
    }

    /// Time passed since the clock was created.
    pub fn elapsed(&self) -> Duration {
        self.lock().elapsed
    }

    /// Every `sleep` so far, oldest first.
    pub fn sleeps(&self) -> Vec<Duration> {
        self.lock().sleeps.clone()
    }

    fn lock(&self) -> MutexGuard<'_, ManualState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Default for ManualClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        let elapsed = self.lock().elapsed;
        self.start.checked_add(elapsed).unwrap_or(self.start)
    }

    fn sleep(&self, d: Duration) {
        let mut state = self.lock();
        state.elapsed = state.elapsed.saturating_add(d);
        state.sleeps.push(d);
    }
}

/// Per-host request spacing and back-off (see the module docs).
///
/// Hosts are compared case-insensitively. Every host uses the default interval
/// given at construction unless [`RateLimiter::set_interval`] or
/// [`RateLimiter::ensure_interval`] chose another one for it.
pub struct RateLimiter {
    clock: Arc<dyn Clock>,
    default_interval: Duration,
    hosts: Mutex<HashMap<String, HostState>>,
}

#[derive(Debug, Clone, Default)]
struct HostState {
    /// Overrides the limiter's default interval.
    interval: Option<Duration>,
    /// Earliest start of the next request (previous slot + interval).
    next: Option<Instant>,
    /// Set from `Retry-After` / back-off.
    not_before: Option<Instant>,
    /// Consecutive 503 answers.
    failures: u32,
}

impl RateLimiter {
    /// A limiter on the system clock; `min_interval` applies to every host.
    pub fn new(min_interval: Duration) -> Self {
        Self::with_clock(min_interval, Arc::new(SystemClock))
    }

    /// A limiter on `clock` (tests: [`ManualClock`]).
    pub fn with_clock(min_interval: Duration, clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            default_interval: min_interval,
            hosts: Mutex::new(HashMap::new()),
        }
    }

    /// Sets the minimum spacing between two requests to `host`.
    pub fn set_interval(&self, host: &str, interval: Duration) {
        self.with_host(host, |st| st.interval = Some(interval));
    }

    /// Raises the spacing for `host` to at least `min` (keeps a larger one).
    pub fn ensure_interval(&self, host: &str, min: Duration) {
        let default = self.default_interval;
        self.with_host(host, |st| {
            st.interval = Some(st.interval.unwrap_or(default).max(min));
        });
    }

    /// The minimum spacing between two requests to `host`.
    pub fn interval(&self, host: &str) -> Duration {
        let default = self.default_interval;
        self.with_host(host, |st| st.interval.unwrap_or(default))
    }

    /// How long a request to `host` would have to wait now (nothing is reserved).
    pub fn wait_time(&self, host: &str) -> Duration {
        let now = self.clock.now();
        self.with_host(host, |st| {
            start_time(st, now).saturating_duration_since(now)
        })
    }

    /// Reserves the next slot for `host`, sleeping until it starts. Returns the
    /// time waited (at most [`MAX_DEFER`] plus the queued intervals).
    pub fn acquire(&self, host: &str) -> Duration {
        match self.acquire_within(host, Duration::MAX) {
            Ok(waited) | Err(waited) => waited,
        }
    }

    /// Like [`RateLimiter::acquire`], but only if the slot starts within
    /// `max_wait`: `Ok(time waited)`, or `Err(wait needed)` without reserving
    /// anything or sleeping.
    pub fn acquire_within(&self, host: &str, max_wait: Duration) -> Result<Duration, Duration> {
        let now = self.clock.now();
        let default = self.default_interval;
        let wait = self.with_host(host, |st| {
            let at = start_time(st, now);
            let wait = at.saturating_duration_since(now);
            if wait > max_wait {
                return Err(wait);
            }
            let interval = st.interval.unwrap_or(default);
            st.next = Some(at.checked_add(interval).unwrap_or(at));
            Ok(wait)
        })?;
        if !wait.is_zero() {
            self.clock.sleep(wait);
        }
        Ok(wait)
    }

    /// No request to `host` before `wait` from now (an earlier deferral that
    /// ends later is kept). `wait` is capped at [`MAX_DEFER`].
    pub fn defer(&self, host: &str, wait: Duration) {
        let now = self.clock.now();
        self.with_host(host, |st| defer_state(st, now, wait));
    }

    /// Feeds an answer from `host` back: 429 defers by `Retry-After` (else
    /// [`DEFAULT_RETRY_AFTER`]); 503 defers by the larger of `Retry-After` and
    /// an exponential back-off ([`BACKOFF_BASE`] doubled per consecutive 503);
    /// any other status resets the back-off. Returns the deferral applied.
    pub fn honour(&self, host: &str, resp: &Response) -> Option<Duration> {
        self.honour_status(host, resp.status, resp.retry_after_s())
    }

    /// [`RateLimiter::honour`] from a status code and an optional `Retry-After`
    /// in seconds (for transports that report statuses as errors).
    pub fn honour_status(
        &self,
        host: &str,
        status: u16,
        retry_after_s: Option<u64>,
    ) -> Option<Duration> {
        let now = self.clock.now();
        self.with_host(host, |st| {
            let wait = match status {
                429 => retry_after_s.map_or(DEFAULT_RETRY_AFTER, Duration::from_secs),
                503 => {
                    st.failures = st.failures.saturating_add(1);
                    let backoff = backoff(st.failures);
                    retry_after_s.map_or(backoff, |s| Duration::from_secs(s).max(backoff))
                }
                _ => {
                    st.failures = 0;
                    return None;
                }
            };
            let wait = wait.min(MAX_DEFER);
            defer_state(st, now, wait);
            Some(wait)
        })
    }

    fn with_host<T>(&self, host: &str, f: impl FnOnce(&mut HostState) -> T) -> T {
        let mut hosts = self.hosts.lock().unwrap_or_else(PoisonError::into_inner);
        let key = host.trim().to_ascii_lowercase();
        f(hosts.entry(key).or_default())
    }
}

impl fmt::Debug for RateLimiter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let hosts = self.hosts.lock().unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("RateLimiter")
            .field("default_interval", &self.default_interval)
            .field("hosts", &*hosts)
            .finish_non_exhaustive()
    }
}

/// When the next request may start: now, or later if spacing or a deferral says so.
fn start_time(st: &HostState, now: Instant) -> Instant {
    [st.next, st.not_before]
        .into_iter()
        .flatten()
        .fold(now, Instant::max)
}

fn defer_state(st: &mut HostState, now: Instant, wait: Duration) {
    let until = now.checked_add(wait.min(MAX_DEFER)).unwrap_or(now);
    st.not_before = Some(st.not_before.map_or(until, |t| t.max(until)));
}

/// Back-off for the `failures`-th consecutive 503 (1-based): 2 s, 4 s, 8 s, …
fn backoff(failures: u32) -> Duration {
    let factor = 1u32
        .checked_shl(failures.saturating_sub(1))
        .unwrap_or(u32::MAX);
    BACKOFF_BASE
        .checked_mul(factor)
        .unwrap_or(MAX_DEFER)
        .min(MAX_DEFER)
}

/// Lower-case host of an `http(s)` URL; empty when the URL cannot be parsed
/// (such requests share one slot).
pub fn host_of(url: &str) -> String {
    url::parse(url).map(|p| p.host).unwrap_or_default()
}

/// An [`Http`] that spaces requests through a [`RateLimiter`] (keyed by the
/// URL's host) and feeds every answer back into it.
///
/// A request whose slot would start later than `max_wait` from now is not
/// sent: the adapter answers it with a synthetic `429` whose `Retry-After`
/// (whole seconds, rounded up) says how long the limiter still blocks the
/// host, so protocol code handles it exactly like the server's own 429.
pub struct LimitedHttp<'a> {
    inner: &'a dyn Http,
    limiter: &'a RateLimiter,
    max_wait: Duration,
}

impl<'a> LimitedHttp<'a> {
    pub fn new(inner: &'a dyn Http, limiter: &'a RateLimiter, max_wait: Duration) -> Self {
        Self {
            inner,
            limiter,
            max_wait,
        }
    }
}

impl Http for LimitedHttp<'_> {
    fn send(&self, req: &Request) -> Result<Response, NetError> {
        let host = host_of(&req.url);
        if let Err(wait) = self.limiter.acquire_within(&host, self.max_wait) {
            return Ok(blocked_response(wait));
        }
        let result = self.inner.send(req);
        match &result {
            Ok(resp) => {
                self.limiter.honour(&host, resp);
            }
            Err(NetError::Status(status)) => {
                self.limiter.honour_status(&host, *status, None);
            }
            Err(_) => {}
        }
        result
    }
}

/// The synthetic answer for a request the limiter does not let through.
fn blocked_response(wait: Duration) -> Response {
    let secs = wait
        .as_secs()
        .saturating_add(u64::from(wait.subsec_nanos() > 0))
        .max(1);
    Response {
        status: 429,
        headers: vec![("Retry-After".to_string(), secs.to_string())],
        body: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::http::MockHttp;

    const SEC: Duration = Duration::from_secs(1);

    fn limiter(interval: Duration) -> (Arc<ManualClock>, RateLimiter) {
        let clock = Arc::new(ManualClock::new());
        let limiter = RateLimiter::with_clock(interval, clock.clone());
        (clock, limiter)
    }

    #[test]
    fn requests_are_spaced_per_host() {
        let (clock, rl) = limiter(SEC);
        assert_eq!(rl.acquire("lrclib.net"), Duration::ZERO);
        assert_eq!(rl.acquire("LRCLIB.net"), SEC);
        assert_eq!(rl.acquire("musicbrainz.org"), Duration::ZERO);
        assert_eq!(clock.elapsed(), SEC);
        clock.advance(Duration::from_millis(400));
        assert_eq!(rl.wait_time("lrclib.net"), Duration::from_millis(600));
        assert_eq!(rl.acquire("lrclib.net"), Duration::from_millis(600));
        clock.advance(Duration::from_secs(5));
        assert_eq!(rl.acquire("lrclib.net"), Duration::ZERO);
        assert_eq!(clock.sleeps(), vec![SEC, Duration::from_millis(600)]);
    }

    #[test]
    fn intervals_can_be_set_and_raised() {
        let (_clock, rl) = limiter(Duration::ZERO);
        assert_eq!(rl.interval("a.test"), Duration::ZERO);
        rl.ensure_interval("a.test", SEC);
        assert_eq!(rl.interval("a.test"), SEC);
        rl.set_interval("b.test", Duration::from_secs(3));
        rl.ensure_interval("b.test", SEC);
        assert_eq!(rl.interval("b.test"), Duration::from_secs(3));
        assert_eq!(rl.acquire("a.test"), Duration::ZERO);
        assert_eq!(rl.acquire("a.test"), SEC);
        assert_eq!(rl.acquire("c.test"), Duration::ZERO);
        assert_eq!(rl.acquire("c.test"), Duration::ZERO);
    }

    #[test]
    fn acquire_within_refuses_long_waits_without_reserving() {
        let (clock, rl) = limiter(SEC);
        rl.defer("h.test", Duration::from_secs(30));
        assert_eq!(
            rl.acquire_within("h.test", SEC),
            Err(Duration::from_secs(30))
        );
        assert_eq!(rl.wait_time("h.test"), Duration::from_secs(30));
        assert!(clock.sleeps().is_empty());
        clock.advance(Duration::from_secs(29));
        assert_eq!(rl.acquire_within("h.test", SEC), Ok(SEC));
        assert_eq!(rl.acquire_within("h.test", SEC), Ok(SEC));
    }

    #[test]
    fn retry_after_and_backoff() {
        let (_clock, rl) = limiter(Duration::ZERO);
        let with = |status: u16, retry: Option<&str>| Response {
            status,
            headers: retry
                .map(|v| vec![("Retry-After".to_string(), v.to_string())])
                .unwrap_or_default(),
            body: Vec::new(),
        };
        assert_eq!(
            rl.honour("h", &with(429, Some("17"))),
            Some(Duration::from_secs(17))
        );
        assert_eq!(rl.wait_time("h"), Duration::from_secs(17));
        // A shorter deferral does not shorten the current one.
        rl.defer("h", SEC);
        assert_eq!(rl.wait_time("h"), Duration::from_secs(17));
        assert_eq!(rl.honour("x", &with(429, None)), Some(DEFAULT_RETRY_AFTER));
        assert_eq!(
            rl.honour("y", &with(429, Some("99999999"))),
            Some(MAX_DEFER)
        );
        // 503: 2 s, 4 s, 8 s …; Retry-After raises a step; success resets.
        assert_eq!(
            rl.honour("m", &with(503, None)),
            Some(Duration::from_secs(2))
        );
        assert_eq!(
            rl.honour("m", &with(503, None)),
            Some(Duration::from_secs(4))
        );
        assert_eq!(
            rl.honour("m", &with(503, Some("30"))),
            Some(Duration::from_secs(30))
        );
        assert_eq!(
            rl.honour("m", &with(503, None)),
            Some(Duration::from_secs(16))
        );
        assert_eq!(rl.honour("m", &with(200, None)), None);
        assert_eq!(
            rl.honour("m", &with(503, None)),
            Some(Duration::from_secs(2))
        );
        assert_eq!(backoff(40), MAX_DEFER);
        assert_eq!(rl.honour("m", &with(404, None)), None);
    }

    /// Time stands still; sleeps are only recorded.
    #[derive(Default)]
    struct FrozenClock {
        start: Option<Instant>,
        sleeps: Mutex<Vec<Duration>>,
    }

    impl Clock for FrozenClock {
        fn now(&self) -> Instant {
            self.start.unwrap_or_else(Instant::now)
        }

        fn sleep(&self, d: Duration) {
            self.sleeps
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(d);
        }
    }

    #[test]
    fn shared_between_threads() {
        let clock = Arc::new(FrozenClock {
            start: Some(Instant::now()),
            sleeps: Mutex::new(Vec::new()),
        });
        let rl = Arc::new(RateLimiter::with_clock(SEC, clock.clone()));
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let rl = Arc::clone(&rl);
                scope.spawn(move || {
                    for _ in 0..5 {
                        rl.acquire("lrclib.net");
                    }
                });
            }
        });
        // 20 requests got 20 distinct slots one second apart: waits 1 s … 19 s
        // (the first one did not wait).
        let mut sleeps = clock.sleeps.lock().unwrap().clone();
        sleeps.sort();
        let expected: Vec<Duration> = (1..20).map(Duration::from_secs).collect();
        assert_eq!(sleeps, expected);
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<RateLimiter>();
        assert_send_sync::<LimitedHttp<'static>>();
    }

    #[test]
    fn limited_http_spaces_and_blocks() {
        let (clock, rl) = limiter(SEC);
        let mock = MockHttp::new();
        mock.on("https://api.test/ok", 200, "fine");
        mock.on("https://API.test/ok", 200, "fine");
        mock.on_with_headers("https://api.test/busy", 429, &[("Retry-After", "20")], b"");
        let http = LimitedHttp::new(&mock, &rl, Duration::from_secs(5));
        let get = |url: &str| http.send(&Request::get(url)).unwrap();
        assert_eq!(get("https://api.test/ok").text(), "fine");
        assert_eq!(get("https://API.test/ok").status, 200);
        assert_eq!(clock.sleeps(), vec![SEC]);
        assert_eq!(get("https://api.test/busy").status, 429);
        // Blocked for ~20 s now: answered locally, nothing sent.
        let blocked = get("https://api.test/ok");
        assert_eq!(blocked.status, 429);
        assert_eq!(blocked.retry_after_s(), Some(20));
        assert_eq!(mock.request_count(), 3);
        // Other hosts are not affected.
        mock.on("https://other.test/", 200, "x");
        assert_eq!(get("https://other.test/").status, 200);
        clock.advance(Duration::from_secs(20));
        assert_eq!(get("https://api.test/ok").status, 200);
        assert_eq!(mock.request_count(), 5);
    }

    #[test]
    fn hosts_from_urls() {
        assert_eq!(host_of("https://LRCLIB.net/api/get?x=1"), "lrclib.net");
        assert_eq!(host_of("http://musicbrainz.org:8080/ws"), "musicbrainz.org");
        assert_eq!(host_of("not a url"), "");
        assert_eq!(
            blocked_response(Duration::from_millis(1)).retry_after_s(),
            Some(1)
        );
        assert_eq!(
            blocked_response(Duration::from_millis(2500)).retry_after_s(),
            Some(3)
        );
        assert_eq!(blocked_response(Duration::ZERO).retry_after_s(), Some(1));
    }
}

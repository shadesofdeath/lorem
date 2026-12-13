//! Scrobbler thread (§16 Last.fm / ListenBrainz): announces the playing track,
//! queues every scrobble in `scrobble_queue` before sending it, sends the queue
//! in batches of at most 50 with exponential backoff, and runs the account steps
//! of Preferences › Integrations (Last.fm Connect / I have authorized,
//! ListenBrainz Validate) — all off the UI thread, with its own database
//! connection. Answers come back through `APP_SCROBBLE`.
//!
//! Failures: a temporary one (network, HTTP 5xx/429, Last.fm 11/16/29) keeps
//! the batch queued, counts an attempt on its rows and waits
//! [`retry_delay_s`]; a permanent one drops the batch (logged); rejected
//! credentials stop that service, keep its queue and report
//! [`ScrobblerEvent::Rejected`] until the settings change. "Now playing" is
//! best effort and never queued.

use crate::config::settings::Settings;
use crate::integrations::lastfm::{LastFm, LastFmError, MAX_BATCH};
use crate::integrations::listenbrainz::{self, LbError, ListenType};
use crate::integrations::scrobble::{retry_delay_s, ScrobbleEvent, ScrobbleItem, RETRY_BASE_S};
use crate::library::db::Db;
use crate::net::http::Http;
use crate::sys::window::Poster;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Window message that wakes the UI for [`ScrobblerEvent`]s.
pub const APP_SCROBBLE: u32 = 13;

/// Last.fm API key and secret built in at compile time, if any.
const BUILT_IN_KEY: Option<&str> = option_env!("LOREM_LASTFM_KEY");
const BUILT_IN_SECRET: Option<&str> = option_env!("LOREM_LASTFM_SECRET");

/// A scrobbling service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Service {
    LastFm,
    ListenBrainz,
}

impl Service {
    pub const ALL: [Service; 2] = [Service::LastFm, Service::ListenBrainz];

    /// `scrobble_queue.service`.
    pub fn key(self) -> &'static str {
        match self {
            Service::LastFm => "lastfm",
            Service::ListenBrainz => "listenbrainz",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Service::LastFm => "Last.fm",
            Service::ListenBrainz => "ListenBrainz",
        }
    }
}

/// The Last.fm API key and secret: the config's pair when both are set, else
/// the pair built in at compile time (`LOREM_LASTFM_KEY`, `LOREM_LASTFM_SECRET`),
/// else none ("API key not set").
pub fn lastfm_credentials(api_key: &str, api_secret: &str) -> Option<(String, String)> {
    pick_credentials((api_key, api_secret), (BUILT_IN_KEY, BUILT_IN_SECRET))
}

fn pick_credentials(
    config: (&str, &str),
    built_in: (Option<&str>, Option<&str>),
) -> Option<(String, String)> {
    let pair = |k: &str, s: &str| {
        let (k, s) = (k.trim(), s.trim());
        (!k.is_empty() && !s.is_empty()).then(|| (k.to_string(), s.to_string()))
    };
    pair(config.0, config.1).or_else(|| match built_in {
        (Some(k), Some(s)) => pair(k, s),
        _ => None,
    })
}

/// What the thread needs of the settings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    pub lastfm_enabled: bool,
    /// API key and secret; `None`: "API key not set".
    pub lastfm_api: Option<(String, String)>,
    pub lastfm_session: String,
    pub lb_enabled: bool,
    pub lb_token: String,
}

impl Config {
    pub fn from_settings(s: &Settings) -> Config {
        Config {
            lastfm_enabled: s.lastfm.enabled,
            lastfm_api: lastfm_credentials(&s.lastfm.api_key, &s.lastfm.api_secret),
            lastfm_session: s.lastfm.session_key.trim().to_string(),
            lb_enabled: s.listenbrainz.enabled,
            lb_token: s.listenbrainz.token.trim().to_string(),
        }
    }

    /// Scrobbles are kept for `service`: it is enabled and has credentials.
    fn active(&self, service: Service) -> bool {
        match service {
            Service::LastFm => {
                self.lastfm_enabled && self.lastfm_api.is_some() && !self.lastfm_session.is_empty()
            }
            Service::ListenBrainz => self.lb_enabled && !self.lb_token.is_empty(),
        }
    }

    /// What identifies the account of `service`.
    fn credentials(&self, service: Service) -> (Option<&(String, String)>, &str) {
        match service {
            Service::LastFm => (self.lastfm_api.as_ref(), &self.lastfm_session),
            Service::ListenBrainz => (None, &self.lb_token),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScrobblerEvent {
    /// Last.fm Connect: the request token and the page where the user allows
    /// access with it.
    AuthUrl { token: String, url: String },
    /// Last.fm I have authorized: the session (store it in the config).
    Connected { session_key: String, user: String },
    /// Last.fm Connect / I have authorized failed. `not_approved`: the token
    /// was not allowed yet (try I have authorized again after allowing it).
    ConnectFailed { message: String, not_approved: bool },
    /// ListenBrainz Validate of `token`: `Ok(Some(user))` valid, `Ok(None)`
    /// invalid, `Err` not checked (network).
    Validated {
        token: String,
        result: Result<Option<String>, String>,
    },
    /// `service` rejected its credentials while sending: it is stopped (its
    /// queue is kept) until its settings change.
    Rejected { service: Service, message: String },
}

enum Job {
    Listen(ScrobbleEvent),
    Configure(Config),
    Connect,
    Authorize(String),
    Validate(String),
    Quit,
}

/// Handle owned by the UI thread. Dropping it lets the thread end after its
/// current request without waiting (everything sent later is in the queue);
/// [`Scrobbler::stop`] waits.
pub struct Scrobbler {
    tx: Sender<Job>,
    events: Receiver<ScrobblerEvent>,
    posted: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Scrobbler {
    /// Starts the thread, which first sends what is left in the queue. `db`:
    /// the library database (`None`: an in-memory one); `poster` wakes the UI;
    /// `http`: `None` sends nothing (everything stays queued).
    pub fn start(
        poster: Option<Poster>,
        db: Option<PathBuf>,
        http: Option<Arc<dyn Http>>,
        cfg: Config,
    ) -> Scrobbler {
        let (tx, rx) = mpsc::channel::<Job>();
        let (etx, erx) = mpsc::channel::<ScrobblerEvent>();
        let posted = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&posted);
        let send = move |e: ScrobblerEvent| {
            if etx.send(e).is_ok() && !flag.swap(true, Ordering::AcqRel) {
                if let Some(p) = &poster {
                    p.post(APP_SCROBBLE, 0, 0);
                }
            }
        };
        let thread = std::thread::Builder::new()
            .name("lorem-scrobbler".into())
            .spawn(move || worker(rx, send, db, http, cfg))
            .ok();
        Scrobbler {
            tx,
            events: erx,
            posted,
            thread,
        }
    }

    /// A play event of the player.
    pub fn listen(&self, e: ScrobbleEvent) {
        let _ = self.tx.send(Job::Listen(e));
    }

    /// New settings.
    pub fn configure(&self, cfg: Config) {
        let _ = self.tx.send(Job::Configure(cfg));
    }

    /// Last.fm Connect: answered with `AuthUrl` or `ConnectFailed`.
    pub fn connect(&self) {
        let _ = self.tx.send(Job::Connect);
    }

    /// Last.fm I have authorized: answered with `Connected` or `ConnectFailed`.
    pub fn authorize(&self, token: String) {
        let _ = self.tx.send(Job::Authorize(token));
    }

    /// ListenBrainz Validate: answered with `Validated`.
    pub fn validate(&self, token: String) {
        let _ = self.tx.send(Job::Validate(token));
    }

    /// Events since the last call (re-arms the wake-up message).
    pub fn take(&self) -> Vec<ScrobblerEvent> {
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

    /// Stops the thread and waits at most `wait` for it (exit: what it was
    /// given is stored unless a request outlasts the wait).
    pub fn finish(mut self, wait: Duration) {
        let _ = self.tx.send(Job::Quit);
        if let Some(t) = self.thread.take() {
            let end = Instant::now() + wait;
            while !t.is_finished() && Instant::now() < end {
                std::thread::sleep(Duration::from_millis(5));
            }
            if t.is_finished() {
                let _ = t.join();
            }
        }
    }
}

impl Drop for Scrobbler {
    fn drop(&mut self) {
        let _ = self.tx.send(Job::Quit);
    }
}

fn worker(
    rx: Receiver<Job>,
    send: impl Fn(ScrobblerEvent),
    db: Option<PathBuf>,
    http: Option<Arc<dyn Http>>,
    cfg: Config,
) {
    let db = match db
        .as_deref()
        .map(Db::open)
        .unwrap_or_else(Db::open_in_memory)
    {
        Ok(d) => d,
        Err(e) => {
            crate::log_error!("scrobbler: cannot open the database: {e}");
            match Db::open_in_memory() {
                Ok(d) => d,
                Err(_) => return,
            }
        }
    };
    let start = Instant::now();
    let now = || u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let mut core = Core::new(db, http, cfg);
    let mut out = Vec::new();
    loop {
        core.pump(now(), &mut out);
        for e in out.drain(..) {
            send(e);
        }
        let job = match core.wait_ms(now()) {
            Some(0) => match rx.try_recv() {
                Ok(job) => job,
                Err(TryRecvError::Empty) => continue,
                Err(TryRecvError::Disconnected) => return,
            },
            Some(ms) => match rx.recv_timeout(Duration::from_millis(ms)) {
                Ok(job) => job,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return,
            },
            None => match rx.recv() {
                Ok(job) => job,
                Err(_) => return,
            },
        };
        let mut next = Some(job);
        while let Some(job) = next {
            if !core.handle(job, now(), &mut out) {
                return;
            }
            next = rx.try_recv().ok();
        }
        for e in out.drain(..) {
            send(e);
        }
    }
}

/// Per-service sending state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ServiceState {
    /// The queue may hold scrobbles of this service.
    pending: bool,
    /// Failed sends in a row (this session); sets the backoff.
    failures: u32,
    /// After a failure: no send before this time (ms, the core's clock).
    retry_at: Option<u64>,
    /// Last send attempt (ms).
    last_try: Option<u64>,
    /// The credentials were rejected: stopped until the settings change.
    rejected: bool,
}

/// How a failed request is handled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Failure {
    /// Keep the batch and try again later.
    Retry,
    /// Stop the service until its settings change.
    Auth,
    /// Drop the batch.
    Permanent,
}

fn lastfm_failure(e: &LastFmError) -> Failure {
    if e.is_auth() {
        Failure::Auth
    } else if e.is_retryable() {
        Failure::Retry
    } else {
        Failure::Permanent
    }
}

fn lb_failure(e: &LbError) -> Failure {
    if e.is_auth() {
        Failure::Auth
    } else if e.is_retryable() {
        Failure::Retry
    } else {
        Failure::Permanent
    }
}

/// The thread's state and logic, driven by a millisecond clock (tests drive it
/// directly).
struct Core {
    db: Db,
    http: Option<Arc<dyn Http>>,
    cfg: Config,
    lastfm: ServiceState,
    lb: ServiceState,
}

impl Core {
    fn new(db: Db, http: Option<Arc<dyn Http>>, cfg: Config) -> Core {
        // Start-up: whatever was left in the queue is sent first.
        let st = ServiceState {
            pending: true,
            ..ServiceState::default()
        };
        Core {
            db,
            http,
            cfg,
            lastfm: st,
            lb: st,
        }
    }

    fn state(&mut self, service: Service) -> &mut ServiceState {
        match service {
            Service::LastFm => &mut self.lastfm,
            Service::ListenBrainz => &mut self.lb,
        }
    }

    /// Runs one job; `false` for Quit.
    fn handle(&mut self, job: Job, now: u64, out: &mut Vec<ScrobblerEvent>) -> bool {
        match job {
            Job::Listen(e) => self.listen(e, now, out),
            Job::Configure(cfg) => self.configure(cfg),
            Job::Connect => self.connect(out),
            Job::Authorize(token) => self.authorize(&token, out),
            Job::Validate(token) => self.validate(&token, out),
            Job::Quit => return false,
        }
        true
    }

    /// New settings: a service whose account (or enabled flag) changed starts
    /// over — no stop, no backoff, its queue is sent.
    fn configure(&mut self, cfg: Config) {
        for service in Service::ALL {
            let changed = self.cfg.credentials(service) != cfg.credentials(service)
                || self.cfg.active(service) != cfg.active(service);
            if changed {
                *self.state(service) = ServiceState {
                    pending: true,
                    ..ServiceState::default()
                };
            }
        }
        self.cfg = cfg;
    }

    /// Whether `service` sends now (active, not stopped, not waiting).
    fn ready(&self, service: Service, now: u64) -> bool {
        let st = match service {
            Service::LastFm => &self.lastfm,
            Service::ListenBrainz => &self.lb,
        };
        self.cfg.active(service) && !st.rejected && st.retry_at.is_none_or(|t| now >= t)
    }

    fn listen(&mut self, e: ScrobbleEvent, now: u64, out: &mut Vec<ScrobblerEvent>) {
        match e {
            ScrobbleEvent::NowPlaying(item) => {
                for service in Service::ALL {
                    if self.ready(service, now) {
                        self.now_playing(service, &item, out);
                    }
                }
            }
            ScrobbleEvent::Scrobble(item) => {
                let payload = item.to_json();
                let created = crate::sys::time::unix_now();
                for service in Service::ALL {
                    if !self.cfg.active(service) {
                        continue;
                    }
                    if let Err(e) = self.db.queue_scrobble(service.key(), &payload, created) {
                        crate::log_error!("scrobble queue: {e}");
                        continue;
                    }
                    let st = self.state(service);
                    st.pending = true;
                    // A new scrobble during a long backoff tries again soon (the
                    // network may be back), at most every RETRY_BASE_S.
                    if st.retry_at.is_some()
                        && st
                            .last_try
                            .is_none_or(|t| now >= t.saturating_add(RETRY_BASE_S * 1000))
                    {
                        st.retry_at = Some(now);
                    }
                }
            }
        }
    }

    fn now_playing(
        &mut self,
        service: Service,
        item: &ScrobbleItem,
        out: &mut Vec<ScrobblerEvent>,
    ) {
        let Some(http) = self.http.clone() else {
            return;
        };
        let failure = match service {
            Service::LastFm => {
                let Some((key, secret)) = &self.cfg.lastfm_api else {
                    return;
                };
                let md5 = crate::sys::hash::md5_hex;
                let lf = LastFm::new(&*http, key, secret, &md5);
                lf.update_now_playing(&self.cfg.lastfm_session, item)
                    .err()
                    .map(|e| (lastfm_failure(&e), e.to_string()))
            }
            Service::ListenBrainz => listenbrainz::submit(
                &*http,
                &self.cfg.lb_token,
                ListenType::PlayingNow,
                std::slice::from_ref(item),
            )
            .err()
            .map(|e| (lb_failure(&e), e.to_string())),
        };
        match failure {
            None => {}
            Some((Failure::Auth, message)) => self.reject(service, message, out),
            Some((_, message)) => crate::log_info!("now playing: {message}"),
        }
    }

    fn reject(&mut self, service: Service, message: String, out: &mut Vec<ScrobblerEvent>) {
        crate::log_warn!("{}: credentials rejected: {message}", service.name());
        self.state(service).rejected = true;
        out.push(ScrobblerEvent::Rejected { service, message });
    }

    /// Milliseconds until the next send is due (`Some(0)`: now), `None` when
    /// nothing waits.
    fn wait_ms(&self, now: u64) -> Option<u64> {
        Service::ALL
            .iter()
            .filter_map(|&service| {
                let st = match service {
                    Service::LastFm => &self.lastfm,
                    Service::ListenBrainz => &self.lb,
                };
                (st.pending && !st.rejected && self.cfg.active(service) && self.http.is_some())
                    .then(|| st.retry_at.map_or(0, |t| t.saturating_sub(now)))
            })
            .min()
    }

    /// Sends one batch for each service that is due.
    fn pump(&mut self, now: u64, out: &mut Vec<ScrobblerEvent>) {
        for service in Service::ALL {
            let st = match service {
                Service::LastFm => self.lastfm,
                Service::ListenBrainz => self.lb,
            };
            if st.pending && self.http.is_some() && self.ready(service, now) {
                self.send_batch(service, now, out);
            }
        }
    }

    /// Sends the oldest batch (≤ 50) of `service`'s queue.
    fn send_batch(&mut self, service: Service, now: u64, out: &mut Vec<ScrobblerEvent>) {
        let rows = match self.db.queued_scrobbles(service.key(), MAX_BATCH) {
            Ok(rows) => rows,
            Err(e) => {
                crate::log_error!("scrobble queue: {e}");
                self.state(service).pending = false;
                return;
            }
        };
        if rows.is_empty() {
            self.state(service).pending = false;
            return;
        }
        let mut ids = Vec::with_capacity(rows.len());
        let mut items = Vec::with_capacity(rows.len());
        let mut unreadable = Vec::new();
        for row in rows {
            match ScrobbleItem::from_json(&row.payload) {
                Ok(item) => {
                    ids.push(row.id);
                    items.push(item);
                }
                Err(e) => {
                    crate::log_warn!("scrobble queue: dropping unreadable entry {}: {e}", row.id);
                    unreadable.push(row.id);
                }
            }
        }
        if !unreadable.is_empty() {
            if let Err(e) = self.db.remove_scrobbles(&unreadable) {
                crate::log_error!("scrobble queue: {e}");
                self.state(service).pending = false;
                return;
            }
        }
        if items.is_empty() {
            return;
        }
        self.state(service).last_try = Some(now);
        match self.submit(service, &items) {
            Ok(()) => {
                let st = self.state(service);
                st.failures = 0;
                st.retry_at = None;
                if let Err(e) = self.db.remove_scrobbles(&ids) {
                    crate::log_error!("scrobble queue: {e}");
                    self.state(service).pending = false;
                }
            }
            Err((Failure::Retry, message)) => {
                if let Err(e) = self.db.bump_scrobble_attempts(&ids) {
                    crate::log_error!("scrobble queue: {e}");
                }
                let st = self.state(service);
                st.failures = st.failures.saturating_add(1);
                let delay = retry_delay_s(st.failures);
                st.retry_at = Some(now.saturating_add(delay * 1000));
                crate::log_info!(
                    "{}: {message}; {} scrobble(s) kept, retry in {delay} s",
                    service.name(),
                    ids.len()
                );
            }
            Err((Failure::Auth, message)) => self.reject(service, message, out),
            Err((Failure::Permanent, message)) => {
                crate::log_warn!(
                    "{}: {message}; dropping {} scrobble(s)",
                    service.name(),
                    ids.len()
                );
                if let Err(e) = self.db.remove_scrobbles(&ids) {
                    crate::log_error!("scrobble queue: {e}");
                    self.state(service).pending = false;
                }
            }
        }
    }

    fn submit(&self, service: Service, items: &[ScrobbleItem]) -> Result<(), (Failure, String)> {
        let Some(http) = self.http.as_deref() else {
            return Err((Failure::Retry, crate::t!("net.no_client").into()));
        };
        match service {
            Service::LastFm => {
                let Some((key, secret)) = &self.cfg.lastfm_api else {
                    return Err((Failure::Auth, LastFmError::NotConfigured.to_string()));
                };
                let md5 = crate::sys::hash::md5_hex;
                let lf = LastFm::new(http, key, secret, &md5);
                match lf.scrobble(&self.cfg.lastfm_session, items) {
                    Ok(summary) => {
                        if summary.ignored > 0 {
                            crate::log_info!(
                                "Last.fm ignored {} of {} scrobble(s)",
                                summary.ignored,
                                items.len()
                            );
                        }
                        Ok(())
                    }
                    Err(e) => Err((lastfm_failure(&e), e.to_string())),
                }
            }
            Service::ListenBrainz => {
                let kind = if items.len() == 1 {
                    ListenType::Single
                } else {
                    ListenType::Import
                };
                listenbrainz::submit(http, &self.cfg.lb_token, kind, items)
                    .map_err(|e| (lb_failure(&e), e.to_string()))
            }
        }
    }

    /// Last.fm Connect: a request token and its approval page.
    fn connect(&mut self, out: &mut Vec<ScrobblerEvent>) {
        let failed = |message: String| ScrobblerEvent::ConnectFailed {
            message,
            not_approved: false,
        };
        let (Some(http), Some((key, secret))) = (self.http.as_deref(), &self.cfg.lastfm_api) else {
            out.push(failed(if self.cfg.lastfm_api.is_none() {
                LastFmError::NotConfigured.to_string()
            } else {
                crate::t!("net.no_client").into()
            }));
            return;
        };
        let md5 = crate::sys::hash::md5_hex;
        let lf = LastFm::new(http, key, secret, &md5);
        out.push(match lf.get_token() {
            Ok(token) => ScrobblerEvent::AuthUrl {
                url: lf.auth_url(&token),
                token,
            },
            Err(e) => failed(e.to_string()),
        });
    }

    /// Last.fm I have authorized: the session for the approved `token`.
    fn authorize(&mut self, token: &str, out: &mut Vec<ScrobblerEvent>) {
        let (Some(http), Some((key, secret))) = (self.http.as_deref(), &self.cfg.lastfm_api) else {
            out.push(ScrobblerEvent::ConnectFailed {
                message: LastFmError::NotConfigured.to_string(),
                not_approved: false,
            });
            return;
        };
        let md5 = crate::sys::hash::md5_hex;
        let lf = LastFm::new(http, key, secret, &md5);
        out.push(match lf.get_session(token) {
            Ok((session_key, user)) => ScrobblerEvent::Connected { session_key, user },
            Err(e) => ScrobblerEvent::ConnectFailed {
                not_approved: matches!(e, LastFmError::Api { code: 14, .. }),
                message: e.to_string(),
            },
        });
    }

    /// ListenBrainz Validate.
    fn validate(&mut self, token: &str, out: &mut Vec<ScrobblerEvent>) {
        let result = match self.http.as_deref() {
            Some(http) => listenbrainz::validate_token(http, token).map_err(|e| e.to_string()),
            None => Err(crate::t!("net.no_client").into()),
        };
        out.push(ScrobblerEvent::Validated {
            token: token.to_string(),
            result,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::http::{MockHttp, NetError, Request};

    const LASTFM: &str = "https://ws.audioscrobbler.com/2.0/";
    const LB_SUBMIT: &str = "https://api.listenbrainz.org/1/submit-listens";
    const LB_VALIDATE: &str = "https://api.listenbrainz.org/1/validate-token";
    const SCROBBLE_OK: &str = r#"{"scrobbles":{"@attr":{"accepted":1,"ignored":0},"scrobble":[]}}"#;
    const LB_OK: &str = r#"{"status":"ok"}"#;

    fn item(n: u32) -> ScrobbleItem {
        ScrobbleItem {
            artist: "Northern Static".into(),
            title: format!("Track {n}"),
            album: "Low Tide Radio".into(),
            album_artist: String::new(),
            track_no: Some(n),
            duration_s: 200,
            timestamp: 1_765_000_000 + i64::from(n) * 300,
        }
    }

    fn lastfm_only() -> Config {
        Config {
            lastfm_enabled: true,
            lastfm_api: Some(("test-key".into(), "test-secret".into())),
            lastfm_session: "test-session".into(),
            ..Config::default()
        }
    }

    fn both() -> Config {
        Config {
            lb_enabled: true,
            lb_token: "test-token".into(),
            ..lastfm_only()
        }
    }

    /// A canned reply: (status, body) or a transport error.
    type Reply<'a> = Result<(u16, &'a str), NetError>;

    /// A mock whose prefixes answer with the replies given, in order (the last
    /// one keeps answering).
    fn mock(routes: &[(&str, Reply)]) -> Arc<MockHttp> {
        let m = Arc::new(MockHttp::new());
        for (prefix, reply) in routes {
            match reply {
                Ok((status, body)) => m.on(prefix, *status, body),
                Err(e) => m.on_error(prefix, e.clone()),
            }
        }
        m
    }

    fn client(m: &Arc<MockHttp>) -> Option<Arc<dyn Http>> {
        let http: Arc<dyn Http> = m.clone();
        Some(http)
    }

    fn core(m: &Arc<MockHttp>, cfg: Config) -> Core {
        Core::new(Db::open_in_memory().unwrap(), client(m), cfg)
    }

    fn queued(c: &Core, service: Service) -> u64 {
        c.db.queued_scrobble_count(service.key()).unwrap()
    }

    /// Runs the core until nothing is due at `now`.
    fn settle(c: &mut Core, now: u64, out: &mut Vec<ScrobblerEvent>) {
        for _ in 0..1000 {
            if c.wait_ms(now) != Some(0) {
                return;
            }
            c.pump(now, out);
        }
        panic!("the queue never settles");
    }

    /// Decodes a form body or query string.
    fn form(encoded: &str) -> Vec<(String, String)> {
        let decode = |s: &str| {
            let b = s.as_bytes();
            let mut out = Vec::new();
            let mut i = 0;
            while i < b.len() {
                if b[i] == b'%' && i + 2 < b.len() + 1 {
                    let hex = std::str::from_utf8(&b[i + 1..i + 3]).unwrap();
                    out.push(u8::from_str_radix(hex, 16).unwrap());
                    i += 3;
                } else {
                    out.push(b[i]);
                    i += 1;
                }
            }
            String::from_utf8(out).unwrap()
        };
        encoded
            .split('&')
            .filter_map(|kv| kv.split_once('='))
            .map(|(k, v)| (decode(k), decode(v)))
            .collect()
    }

    fn body_form(r: &Request) -> Vec<(String, String)> {
        form(&String::from_utf8_lossy(
            r.body.as_deref().unwrap_or_default(),
        ))
    }

    fn body_json(r: &Request) -> serde_json::Value {
        serde_json::from_slice(r.body.as_deref().unwrap_or_default()).unwrap()
    }

    fn param<'a>(f: &'a [(String, String)], key: &str) -> Option<&'a str> {
        f.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    fn header<'a>(r: &'a Request, name: &str) -> Option<&'a str> {
        r.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn credentials_prefer_the_config_pair_then_the_built_in_one() {
        let pair = |k: &str, s: &str| Some((k.to_string(), s.to_string()));
        assert_eq!(
            pick_credentials(("k", "s"), (Some("bk"), Some("bs"))),
            pair("k", "s")
        );
        // Half a pair in the config does not count.
        assert_eq!(
            pick_credentials(("k", " "), (Some("bk"), Some("bs"))),
            pair("bk", "bs")
        );
        assert_eq!(pick_credentials(("", ""), (Some("bk"), None)), None);
        assert_eq!(pick_credentials(("", ""), (Some(""), Some(""))), None);
        assert_eq!(pick_credentials(("", ""), (None, None)), None);
        assert_eq!(
            pick_credentials((" k ", "s\n"), (None, None)),
            pair("k", "s")
        );
    }

    #[test]
    fn config_from_settings_needs_enabled_and_credentials() {
        let mut s = Settings::default();
        s.lastfm.enabled = true;
        s.lastfm.api_key = "key".into();
        s.lastfm.api_secret = "secret".into();
        s.listenbrainz.enabled = true;
        s.listenbrainz.token = "  token  ".into();
        let cfg = Config::from_settings(&s);
        assert!(!cfg.active(Service::LastFm), "no session yet");
        assert!(cfg.active(Service::ListenBrainz));
        assert_eq!(cfg.lb_token, "token");
        s.lastfm.session_key = "sk".into();
        assert!(Config::from_settings(&s).active(Service::LastFm));
        s.lastfm.enabled = false;
        s.listenbrainz.enabled = false;
        let cfg = Config::from_settings(&s);
        assert!(!cfg.active(Service::LastFm) && !cfg.active(Service::ListenBrainz));
    }

    #[test]
    fn scrobbles_are_queued_first_and_removed_once_sent() {
        let m = mock(&[(LASTFM, Ok((200, SCROBBLE_OK)))]);
        let mut c = core(&m, lastfm_only());
        let mut out = Vec::new();
        settle(&mut c, 0, &mut out);
        assert_eq!(m.request_count(), 0, "nothing queued at start-up");
        c.listen(ScrobbleEvent::Scrobble(item(1)), 10, &mut out);
        assert_eq!(queued(&c, Service::LastFm), 1, "queued before sending");
        assert_eq!(queued(&c, Service::ListenBrainz), 0, "ListenBrainz is off");
        settle(&mut c, 10, &mut out);
        assert_eq!(queued(&c, Service::LastFm), 0);
        let reqs = m.requests();
        assert_eq!(reqs.len(), 1);
        let f = body_form(&reqs[0]);
        assert_eq!(param(&f, "method"), Some("track.scrobble"));
        assert_eq!(param(&f, "sk"), Some("test-session"));
        assert_eq!(param(&f, "artist[0]"), Some("Northern Static"));
        assert_eq!(param(&f, "track[0]"), Some("Track 1"));
        assert_eq!(param(&f, "timestamp[0]"), Some("1765000300"));
        assert!(param(&f, "api_sig").is_some_and(|s| s.len() == 32));
        assert!(out.is_empty());
    }

    #[test]
    fn the_queue_is_sent_in_batches_of_fifty() {
        let m = mock(&[
            (LASTFM, Ok((200, SCROBBLE_OK))),
            (LB_SUBMIT, Ok((200, LB_OK))),
        ]);
        let mut c = Core::new(Db::open_in_memory().unwrap(), None, both());
        let mut out = Vec::new();
        // No client: 120 scrobbles pile up for both services.
        for n in 0..120 {
            c.listen(ScrobbleEvent::Scrobble(item(n)), 0, &mut out);
        }
        assert_eq!(c.wait_ms(0), None, "nothing can be sent");
        assert_eq!(queued(&c, Service::LastFm), 120);
        assert_eq!(queued(&c, Service::ListenBrainz), 120);
        c.http = client(&m);
        settle(&mut c, 0, &mut out);
        assert_eq!(queued(&c, Service::LastFm), 0);
        assert_eq!(queued(&c, Service::ListenBrainz), 0);
        let reqs = m.requests();
        let lastfm: Vec<&Request> = reqs.iter().filter(|r| r.url.starts_with(LASTFM)).collect();
        let lb: Vec<&Request> = reqs
            .iter()
            .filter(|r| r.url.starts_with(LB_SUBMIT))
            .collect();
        // 50 + 50 + 20, oldest first.
        let sizes: Vec<usize> = lastfm
            .iter()
            .map(|r| {
                body_form(r)
                    .iter()
                    .filter(|(k, _)| k.starts_with("artist["))
                    .count()
            })
            .collect();
        assert_eq!(sizes, [50, 50, 20]);
        let first = body_form(lastfm[0]);
        assert_eq!(param(&first, "track[0]"), Some("Track 0"));
        assert_eq!(param(&first, "track[49]"), Some("Track 49"));
        assert_eq!(param(&body_form(lastfm[2]), "track[19]"), Some("Track 119"));
        // ListenBrainz batches are imports of the same sizes.
        let lb_sizes: Vec<usize> = lb
            .iter()
            .map(|r| {
                let v = body_json(r);
                assert_eq!(v["listen_type"], "import");
                v["payload"].as_array().map_or(0, Vec::len)
            })
            .collect();
        assert_eq!(lb_sizes, [50, 50, 20]);
    }

    #[test]
    fn temporary_failures_keep_the_batch_and_back_off() {
        let m = mock(&[(LASTFM, Err(NetError::Timeout))]);
        let mut c = core(&m, lastfm_only());
        let mut out = Vec::new();
        c.listen(ScrobbleEvent::Scrobble(item(1)), 0, &mut out);
        c.listen(ScrobbleEvent::Scrobble(item(2)), 0, &mut out);
        c.pump(0, &mut out);
        assert_eq!(m.request_count(), 1, "both in one batch");
        let rows = c.db.queued_scrobbles("lastfm", 50).unwrap();
        assert_eq!(rows.iter().map(|r| r.attempts).collect::<Vec<_>>(), [1, 1]);
        assert_eq!(c.lastfm.failures, 1);
        // 30 s, then 60 s, 120 s, 240 s … (retry_delay_s).
        assert_eq!(c.wait_ms(0), Some(30_000));
        c.pump(29_999, &mut out);
        assert_eq!(m.request_count(), 1, "not before the delay");
        let mut now = 30_000;
        for (n, delay_s) in [(2, 60), (3, 120), (4, 240)] {
            c.pump(now, &mut out);
            assert_eq!(m.request_count(), n);
            assert_eq!(c.wait_ms(now), Some(delay_s * 1000), "after failure {n}");
            now += delay_s * 1000;
        }
        let rows = c.db.queued_scrobbles("lastfm", 50).unwrap();
        assert!(rows.iter().all(|r| r.attempts == 4));
        // Back online: sent, removed, backoff cleared.
        c.http = client(&mock(&[(LASTFM, Ok((200, SCROBBLE_OK)))]));
        c.pump(now, &mut out);
        assert_eq!(queued(&c, Service::LastFm), 0);
        assert_eq!((c.lastfm.failures, c.lastfm.retry_at), (0, None));
        assert!(out.is_empty());
        // HTTP 503 and Last.fm "service offline" (11) are temporary too.
        for (status, body) in [
            (503, "busy"),
            (200, r#"{"error":11,"message":"Service Offline"}"#),
        ] {
            c.http = client(&mock(&[
                (LASTFM, Ok((status, body))),
                (LASTFM, Ok((200, SCROBBLE_OK))),
            ]));
            c.listen(ScrobbleEvent::Scrobble(item(3)), now, &mut out);
            c.pump(now, &mut out);
            assert_eq!(queued(&c, Service::LastFm), 1, "{status} {body}");
            assert_eq!(c.wait_ms(now), Some(30_000));
            now += 30_000;
            c.pump(now, &mut out);
            assert_eq!(queued(&c, Service::LastFm), 0);
        }
    }

    #[test]
    fn a_new_scrobble_retries_early_but_not_too_often() {
        let m = mock(&[(LASTFM, Err(NetError::Connect("offline".into())))]);
        let mut c = core(&m, lastfm_only());
        let mut out = Vec::new();
        c.lastfm.failures = 9; // a long outage: the next delay is hours
        c.listen(ScrobbleEvent::Scrobble(item(1)), 0, &mut out);
        c.pump(0, &mut out);
        assert_eq!(m.request_count(), 1);
        assert_eq!(c.wait_ms(0), Some(retry_delay_s(10) * 1000));
        // Another scrobble 10 s later waits (less than RETRY_BASE_S) …
        c.listen(ScrobbleEvent::Scrobble(item(2)), 10_000, &mut out);
        c.pump(10_000, &mut out);
        assert_eq!(m.request_count(), 1);
        assert_eq!(queued(&c, Service::LastFm), 2);
        // … one 30 s after the last try goes at once, with the whole queue.
        c.listen(ScrobbleEvent::Scrobble(item(3)), 30_000, &mut out);
        assert_eq!(c.wait_ms(30_000), Some(0));
        let ok = mock(&[(LASTFM, Ok((200, SCROBBLE_OK)))]);
        c.http = client(&ok);
        c.pump(30_000, &mut out);
        assert_eq!(ok.request_count(), 1);
        assert_eq!(queued(&c, Service::LastFm), 0);
    }

    #[test]
    fn permanent_failures_drop_the_batch() {
        let m = mock(&[
            (
                LASTFM,
                Ok((200, r#"{"error":6,"message":"Invalid parameters"}"#)),
            ),
            (LB_SUBMIT, Ok((400, r#"{"code":400,"error":"bad listen"}"#))),
        ]);
        let mut c = core(&m, both());
        let mut out = Vec::new();
        c.listen(ScrobbleEvent::Scrobble(item(1)), 0, &mut out);
        c.db.queue_scrobble("lastfm", "not json", 0).unwrap();
        settle(&mut c, 0, &mut out);
        assert_eq!(m.request_count(), 2);
        assert_eq!(queued(&c, Service::LastFm), 0);
        assert_eq!(queued(&c, Service::ListenBrainz), 0);
        assert_eq!((c.lastfm.retry_at, c.lb.retry_at), (None, None));
        assert!(!c.lastfm.rejected && !c.lb.rejected);
        assert!(out.is_empty());
    }

    #[test]
    fn rejected_credentials_stop_the_service_and_keep_the_queue() {
        let m = mock(&[
            (
                LASTFM,
                Ok((200, r#"{"error":9,"message":"Invalid session key"}"#)),
            ),
            (
                LB_SUBMIT,
                Ok((
                    401,
                    r#"{"code":401,"error":"Invalid authorization token."}"#,
                )),
            ),
        ]);
        let mut cfg = both();
        let mut c = core(&m, cfg.clone());
        let mut out = Vec::new();
        c.listen(ScrobbleEvent::Scrobble(item(1)), 0, &mut out);
        settle(&mut c, 0, &mut out);
        assert_eq!(m.request_count(), 2);
        assert_eq!(out.len(), 2);
        assert!(matches!(
            &out[0],
            ScrobblerEvent::Rejected { service: Service::LastFm, message }
                if message.contains("Invalid session key")
        ));
        assert!(matches!(
            &out[1],
            ScrobblerEvent::Rejected {
                service: Service::ListenBrainz,
                ..
            }
        ));
        // Kept, but nothing more is sent: no retries, no "now playing".
        assert_eq!(queued(&c, Service::LastFm), 1);
        assert_eq!(queued(&c, Service::ListenBrainz), 1);
        assert_eq!(c.wait_ms(0), None);
        let later = 99_000_000;
        c.listen(ScrobbleEvent::NowPlaying(item(2)), later, &mut out);
        c.listen(ScrobbleEvent::Scrobble(item(2)), later, &mut out);
        settle(&mut c, later, &mut out);
        assert_eq!(m.request_count(), 2);
        assert_eq!(queued(&c, Service::LastFm), 2, "still queued while stopped");
        // Connected again (a new session): the queue is sent.
        let ok = mock(&[(LASTFM, Ok((200, SCROBBLE_OK)))]);
        c.http = client(&ok);
        cfg.lastfm_session = "new-session".into();
        c.configure(cfg.clone());
        settle(&mut c, later, &mut out);
        assert_eq!(queued(&c, Service::LastFm), 0);
        assert_eq!(
            param(&body_form(&ok.requests()[0]), "sk"),
            Some("new-session")
        );
        assert_eq!(
            queued(&c, Service::ListenBrainz),
            2,
            "same token: still stopped"
        );
        // The same settings again change nothing.
        c.configure(cfg);
        assert!(c.lb.rejected);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn now_playing_is_sent_but_never_queued() {
        let m = mock(&[
            (LASTFM, Ok((200, r#"{"nowplaying":{}}"#))),
            (LB_SUBMIT, Ok((200, LB_OK))),
        ]);
        let mut c = core(&m, both());
        let mut out = Vec::new();
        c.listen(ScrobbleEvent::NowPlaying(item(4)), 0, &mut out);
        let reqs = m.requests();
        assert_eq!(reqs.len(), 2);
        let f = body_form(&reqs[0]);
        assert_eq!(param(&f, "method"), Some("track.updateNowPlaying"));
        assert_eq!(param(&f, "track"), Some("Track 4"));
        assert_eq!(param(&f, "timestamp"), None);
        let v = body_json(&reqs[1]);
        assert_eq!(v["listen_type"], "playing_now");
        assert!(v["payload"][0].get("listened_at").is_none());
        assert_eq!(header(&reqs[1], "Authorization"), Some("Token test-token"));
        assert_eq!(
            queued(&c, Service::LastFm) + queued(&c, Service::ListenBrainz),
            0
        );
        // Failing is fine: nothing queued, no backoff, no event.
        c.http = client(&mock(&[
            (LASTFM, Err(NetError::Timeout)),
            (LB_SUBMIT, Ok((500, "oops"))),
        ]));
        c.listen(ScrobbleEvent::NowPlaying(item(5)), 0, &mut out);
        assert_eq!(
            queued(&c, Service::LastFm) + queued(&c, Service::ListenBrainz),
            0
        );
        assert_eq!((c.lastfm.retry_at, c.lb.retry_at), (None, None));
        assert!(out.is_empty());
        // A single ListenBrainz scrobble is a "single" listen with its time.
        let ok = mock(&[
            (LASTFM, Ok((200, SCROBBLE_OK))),
            (LB_SUBMIT, Ok((200, LB_OK))),
        ]);
        c.http = client(&ok);
        c.listen(ScrobbleEvent::Scrobble(item(6)), 0, &mut out);
        settle(&mut c, 0, &mut out);
        let lb = ok
            .requests()
            .into_iter()
            .find(|r| r.url.starts_with(LB_SUBMIT))
            .unwrap();
        let v = body_json(&lb);
        assert_eq!(v["listen_type"], "single");
        assert_eq!(v["payload"][0]["listened_at"], 1_765_001_800);
        let meta = &v["payload"][0]["track_metadata"];
        assert_eq!(meta["artist_name"], "Northern Static");
        assert_eq!(meta["track_name"], "Track 6");
        assert_eq!(meta["release_name"], "Low Tide Radio");
    }

    #[test]
    fn disabled_or_unconnected_services_send_and_keep_nothing() {
        let m = mock(&[]);
        let mut cfg = lastfm_only();
        cfg.lastfm_session.clear();
        let mut c = core(&m, cfg);
        let mut out = Vec::new();
        c.listen(ScrobbleEvent::NowPlaying(item(1)), 0, &mut out);
        c.listen(ScrobbleEvent::Scrobble(item(1)), 0, &mut out);
        settle(&mut c, 0, &mut out);
        assert_eq!(m.request_count(), 0);
        assert_eq!(queued(&c, Service::LastFm), 0);
        assert_eq!(c.wait_ms(0), None);
    }

    #[test]
    fn lastfm_desktop_authorization() {
        let m = mock(&[
            (LASTFM, Ok((200, r#"{"token":"test-request-token"}"#))),
            (
                LASTFM,
                Ok((
                    200,
                    r#"{"error":14,"message":"Unauthorized Token - This token has not been authorized"}"#,
                )),
            ),
            (
                LASTFM,
                Ok((
                    200,
                    r#"{"session":{"name":"test-user","key":"test-session-key","subscriber":0}}"#,
                )),
            ),
            (LASTFM, Err(NetError::Timeout)),
        ]);
        let mut cfg = lastfm_only();
        cfg.lastfm_session.clear();
        cfg.lastfm_enabled = false;
        let mut c = core(&m, cfg);
        let mut out = Vec::new();
        c.connect(&mut out);
        assert_eq!(
            out.pop(),
            Some(ScrobblerEvent::AuthUrl {
                token: "test-request-token".into(),
                url: "https://www.last.fm/api/auth/?api_key=test-key&token=test-request-token"
                    .into(),
            })
        );
        let q = form(m.requests()[0].url.split_once('?').map_or("", |(_, q)| q));
        assert_eq!(param(&q, "method"), Some("auth.getToken"));
        assert_eq!(param(&q, "api_key"), Some("test-key"));
        // "I have authorized" before allowing access: try again later.
        c.authorize("test-request-token", &mut out);
        assert!(matches!(
            out.pop(),
            Some(ScrobblerEvent::ConnectFailed {
                not_approved: true,
                ..
            })
        ));
        // After allowing it: the session and the user name.
        c.authorize("test-request-token", &mut out);
        assert_eq!(
            out.pop(),
            Some(ScrobblerEvent::Connected {
                session_key: "test-session-key".into(),
                user: "test-user".into(),
            })
        );
        let q = form(m.requests()[2].url.split_once('?').map_or("", |(_, q)| q));
        assert_eq!(param(&q, "method"), Some("auth.getSession"));
        assert_eq!(param(&q, "token"), Some("test-request-token"));
        // Network trouble is reported.
        c.connect(&mut out);
        assert!(matches!(
            out.pop(),
            Some(ScrobblerEvent::ConnectFailed {
                not_approved: false,
                ..
            })
        ));
        // Without an API key nothing is requested.
        c.configure(Config::default());
        c.connect(&mut out);
        assert_eq!(
            out.pop(),
            Some(ScrobblerEvent::ConnectFailed {
                message: "API key not set".into(),
                not_approved: false,
            })
        );
        assert_eq!(m.request_count(), 4);
    }

    #[test]
    fn listenbrainz_validation() {
        let m = mock(&[
            (
                LB_VALIDATE,
                Ok((
                    200,
                    r#"{"code":200,"message":"Token valid.","valid":true,"user_name":"test-user"}"#,
                )),
            ),
            (
                LB_VALIDATE,
                Ok((
                    200,
                    r#"{"code":200,"message":"Token invalid.","valid":false}"#,
                )),
            ),
            (LB_VALIDATE, Err(NetError::Timeout)),
        ]);
        let mut c = core(&m, Config::default());
        let mut out = Vec::new();
        c.validate("good-token", &mut out);
        assert_eq!(
            out.pop(),
            Some(ScrobblerEvent::Validated {
                token: "good-token".into(),
                result: Ok(Some("test-user".into())),
            })
        );
        assert_eq!(
            header(&m.requests()[0], "Authorization"),
            Some("Token good-token")
        );
        c.validate("bad-token", &mut out);
        assert!(matches!(
            out.pop(),
            Some(ScrobblerEvent::Validated {
                result: Ok(None),
                ..
            })
        ));
        c.validate("any-token", &mut out);
        assert!(matches!(
            out.pop(),
            Some(ScrobblerEvent::Validated { result: Err(_), .. })
        ));
    }

    #[test]
    fn the_thread_keeps_the_queue_across_restarts() {
        let dir = std::env::temp_dir().join(format!("lorem-scrobbler-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let db = dir.join("library.db");
        let count = || {
            Db::open(&db)
                .and_then(|d| d.queued_scrobble_count("lastfm"))
                .unwrap_or(u64::MAX)
        };
        let wait = |what: &str, f: &mut dyn FnMut() -> bool| {
            let end = Instant::now() + Duration::from_secs(20);
            while !f() {
                assert!(Instant::now() < end, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        // Offline: the scrobbles wait in the database.
        let offline = mock(&[(LASTFM, Err(NetError::Connect("offline".into())))]);
        let s = Scrobbler::start(None, Some(db.clone()), client(&offline), lastfm_only());
        for n in 0..3 {
            s.listen(ScrobbleEvent::Scrobble(item(n)));
        }
        wait("the queue", &mut || {
            count() == 3 && offline.request_count() >= 1
        });
        s.stop();
        assert_eq!(count(), 3);
        // The next start sends the queue at once, in one batch.
        let online = mock(&[
            (LASTFM, Ok((200, SCROBBLE_OK))),
            (
                LB_VALIDATE,
                Ok((200, r#"{"valid":true,"user_name":"test-user"}"#)),
            ),
        ]);
        let s = Scrobbler::start(None, Some(db.clone()), client(&online), lastfm_only());
        wait("the flush", &mut || count() == 0);
        assert_eq!(online.request_count(), 1);
        // Account steps answer through events.
        s.validate("test-token".into());
        let mut events = Vec::new();
        wait("the answer", &mut || {
            events.extend(s.take());
            !events.is_empty()
        });
        assert_eq!(
            events,
            [ScrobblerEvent::Validated {
                token: "test-token".into(),
                result: Ok(Some("test-user".into())),
            }]
        );
        s.stop();
        let _ = std::fs::remove_dir_all(&dir);
    }
}

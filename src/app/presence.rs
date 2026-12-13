//! Discord Rich Presence (README §16). While a track plays, Discord shows
//! "Listening to Lorem" with the title, `by <artist>` and the track's progress
//! (start/end timestamps); pausing or stopping clears it. A worker thread owns
//! the IPC connection and exists only while `[discord] enabled = true` with a
//! `client_id`. It connects to the first `\\.\pipe\discord-ipc-N` that answers
//! once there is something to show, tries again every 30 s while Discord is
//! missing or after it went away, and sends only what changed. The pipe sits
//! behind [`Connector`] / [`Conn`], so tests talk to a fake Discord.

use std::collections::VecDeque;
use std::io;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::app::model::{Model, PlayStatus};
use crate::config::settings::DiscordSettings;
use crate::integrations::discord::{
    self, Event, OP_CLOSE, OP_FRAME, OP_HANDSHAKE, OP_PING, OP_PONG,
};
use crate::sys::pipe::Pipe;

/// Wait before connecting again while Discord is missing or went away.
const RETRY: Duration = Duration::from_secs(discord::RETRY_INTERVAL_S);
/// How long Discord may take to accept the handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long Discord may take to answer a command.
const REPLY_TIMEOUT: Duration = Duration::from_secs(3);
/// While connected, incoming frames (PING, CLOSE) are looked at this often.
const POLL_INTERVAL: Duration = Duration::from_secs(5);
/// Discord takes 5 activity updates per 20 s; later ones wait for the window.
const BUDGET: usize = 5;
const BUDGET_WINDOW: Duration = Duration::from_secs(20);
/// A larger incoming frame ends the connection (the length field is trusted).
const MAX_FRAME: usize = 64 * 1024;
/// Timestamps within this of the ones sent are not sent again: the playback
/// position only moves on player ticks.
const TOLERANCE_MS: i64 = 2000;

/// What Discord shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Activity {
    /// The title (radio: the ICY title, else the station).
    pub details: String,
    /// `by <artist>` (radio: the station while the ICY title is shown).
    pub state: String,
    /// Unix ms when the track started / ends at the current speed.
    pub start_ms: Option<i64>,
    pub end_ms: Option<i64>,
}

impl Activity {
    /// The same texts, timestamps within [`TOLERANCE_MS`].
    fn close_to(&self, o: &Activity) -> bool {
        let near = |a: Option<i64>, b: Option<i64>| match (a, b) {
            (Some(a), Some(b)) => (a - b).abs() <= TOLERANCE_MS,
            (None, None) => true,
            _ => false,
        };
        self.details == o.details
            && self.state == o.state
            && near(self.start_ms, o.start_ms)
            && near(self.end_ms, o.end_ms)
    }
}

/// The activity for the model at `now_ms` (Unix ms): `None` unless playing.
/// Files: title, `by <artist>` (album artist when the artist is empty), start
/// and end. Radio: the ICY title (station as state) or the station name, and
/// only a start. Timestamps follow the playback speed.
pub fn activity_for(m: &Model, now_ms: i64) -> Option<Activity> {
    if m.status != PlayStatus::Playing {
        return None;
    }
    let np = m.now.as_ref()?;
    let info = &np.info;
    let speed = if m.speed.is_finite() && m.speed > 0.0 {
        f64::from(m.speed)
    } else {
        1.0
    };
    let scaled = |ms: u64| (ms as f64 / speed).round() as i64;
    let start_ms = Some(now_ms.saturating_sub(scaled(np.position_ms)));
    if info.is_stream() {
        let station = info.display_title();
        let icy = np
            .stream_title
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty());
        let (details, state) = match icy {
            Some(t) => (t.to_owned(), station),
            None => (station, String::new()),
        };
        return Some(Activity {
            details,
            state,
            start_ms,
            end_ms: None,
        });
    }
    let artist = [info.artist.trim(), info.album_artist.trim()]
        .into_iter()
        .find(|a| !a.is_empty());
    let end_ms = (np.duration_ms > 0)
        .then(|| now_ms.saturating_add(scaled(np.duration_ms.saturating_sub(np.position_ms))));
    Some(Activity {
        details: info.display_title(),
        // "by Artist" in the interface language (§18).
        state: artist
            .map(|a| crate::t!("presence.by_artist", artist = a))
            .unwrap_or_default(),
        start_ms,
        end_ms,
    })
}

/// One open connection to Discord: the pipe in the app, a fake in tests.
pub trait Conn: Send {
    fn write(&mut self, data: &[u8]) -> io::Result<()>;
    /// Reads what has arrived, waiting up to `timeout` for it: `Ok(0)` when
    /// nothing came, an error once the connection is gone.
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize>;
}

/// Opens connections by pipe name.
pub trait Connector: Send + Sync {
    fn connect(&self, name: &str) -> io::Result<Box<dyn Conn>>;
}

/// Windows named pipes.
pub struct PipeConnector;

impl Connector for PipeConnector {
    fn connect(&self, name: &str) -> io::Result<Box<dyn Conn>> {
        let pipe = Pipe::open(name).map_err(|e| io::Error::other(e.to_string()))?;
        Ok(Box::new(PipeConn(pipe)))
    }
}

struct PipeConn(Pipe);

impl Conn for PipeConn {
    fn write(&mut self, data: &[u8]) -> io::Result<()> {
        self.0
            .write_all(data)
            .map_err(|e| io::Error::new(io::ErrorKind::BrokenPipe, e.to_string()))
    }

    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.0
            .read(buf, timeout)
            .map_err(|e| io::Error::new(io::ErrorKind::BrokenPipe, e.to_string()))
    }
}

/// An accepted connection (after READY).
struct Live {
    conn: Box<dyn Conn>,
    /// Received bytes not yet forming a whole frame.
    buf: Vec<u8>,
    pid: u32,
    nonce: u64,
    /// Activities carry `"type": 2` ("Listening to"); cleared when this Discord
    /// refuses the type, so it shows the default "Playing" instead.
    typed: bool,
}

impl Live {
    fn write_frame(&mut self, op: u32, json: &str) -> io::Result<()> {
        self.conn.write(&discord::encode_frame(op, json))
    }

    /// The next whole frame, waiting up to `timeout`; `None` when none came.
    fn read_frame(&mut self, timeout: Duration) -> io::Result<Option<(u32, String)>> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some((op, json, used)) = discord::decode_frame(&self.buf) {
                self.buf.drain(..used);
                return Ok(Some((op, json)));
            }
            let declared = self
                .buf
                .get(4..8)
                .and_then(|b| <[u8; 4]>::try_from(b).ok())
                .map(u32::from_le_bytes);
            if declared.is_some_and(|len| len as usize > MAX_FRAME) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "oversized frame from Discord",
                ));
            }
            let mut chunk = [0u8; 4096];
            let left = deadline.saturating_duration_since(Instant::now());
            let n = self.conn.read(&mut chunk, left)?;
            if n == 0 {
                return Ok(None);
            }
            self.buf
                .extend_from_slice(chunk.get(..n).unwrap_or_default());
        }
    }

    /// Answers PING; CLOSE ends the connection.
    fn housekeeping(&mut self, op: u32, json: &str) -> io::Result<()> {
        match op {
            OP_PING => self.write_frame(OP_PONG, json),
            OP_CLOSE => Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                close_reason(json),
            )),
            _ => Ok(()),
        }
    }

    /// Handles what arrived meanwhile without waiting.
    fn poll(&mut self) -> io::Result<()> {
        while let Some((op, json)) = self.read_frame(Duration::ZERO)? {
            self.housekeeping(op, &json)?;
        }
        Ok(())
    }

    /// Waits for the answer to the command sent with `nonce`.
    fn reply(&mut self, nonce: &str, timeout: Duration) -> io::Result<Option<Event>> {
        let deadline = Instant::now() + timeout;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let Some((op, json)) = self.read_frame(left)? else {
                return Ok(None);
            };
            self.housekeeping(op, &json)?;
            if op == OP_FRAME && nonce_of(&json).as_deref() == Some(nonce) {
                return Ok(Some(discord::parse_event(&json)));
            }
        }
    }

    fn next_nonce(&mut self) -> String {
        self.nonce += 1;
        self.nonce.to_string()
    }

    /// Sends SET_ACTIVITY (`None` clears) and waits for the answer: `None`
    /// when Discord did not answer in time.
    fn set_activity(&mut self, a: Option<&Activity>) -> io::Result<Option<Event>> {
        let nonce = self.next_nonce();
        let json = match a {
            Some(a) => activity_json(self.pid, &nonce, a, self.typed),
            None => discord::clear_activity_json(self.pid, &nonce),
        };
        self.write_frame(OP_FRAME, &json)?;
        self.reply(&nonce, REPLY_TIMEOUT)
    }
}

/// Handshake on a fresh connection; `Ok` once Discord sent READY.
fn handshake(conn: Box<dyn Conn>, client_id: &str, pid: u32) -> io::Result<Live> {
    let mut live = Live {
        conn,
        buf: Vec::new(),
        pid,
        nonce: 0,
        typed: true,
    };
    live.write_frame(OP_HANDSHAKE, &discord::handshake_json(client_id))?;
    let deadline = Instant::now() + HANDSHAKE_TIMEOUT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let Some((op, json)) = live.read_frame(left)? else {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "no answer to the handshake",
            ));
        };
        live.housekeeping(op, &json)?;
        if op == OP_FRAME {
            match discord::parse_event(&json) {
                Event::Ready => return Ok(live),
                Event::Error { code, message } => {
                    return Err(io::Error::other(format!("error {code}: {message}")));
                }
                Event::Other => {}
            }
        }
    }
}

/// SET_ACTIVITY for `a`, without the activity type when `typed` is false.
fn activity_json(pid: u32, nonce: &str, a: &Activity, typed: bool) -> String {
    let json = discord::set_activity_json(pid, nonce, &a.details, &a.state, a.start_ms, a.end_ms);
    if typed {
        return json;
    }
    let Ok(mut v) = serde_json::from_str::<Value>(&json) else {
        return json;
    };
    if let Some(activity) = v
        .pointer_mut("/args/activity")
        .and_then(Value::as_object_mut)
    {
        activity.remove("type");
    }
    v.to_string()
}

fn nonce_of(json: &str) -> Option<String> {
    let v: Value = serde_json::from_str(json).ok()?;
    v.get("nonce")?.as_str().map(str::to_owned)
}

/// CLOSE payload (`{"code":4000,"message":"Invalid Client ID"}`) as text.
fn close_reason(json: &str) -> String {
    let v: Value = serde_json::from_str(json).unwrap_or(Value::Null);
    let code = v.get("code").and_then(Value::as_i64);
    let message = v.get("message").and_then(Value::as_str).unwrap_or("");
    match code {
        Some(code) => format!("Discord closed the connection ({code} {message})"),
        None => "Discord closed the connection".to_owned(),
    }
}

/// The connection state machine the worker drives. Synchronous, with the time
/// passed in, so tests step it without waiting.
pub struct Session {
    connector: Arc<dyn Connector>,
    pid: u32,
    enabled: bool,
    client_id: String,
    live: Option<Live>,
    /// No connection attempt before this.
    retry_at: Option<Instant>,
    /// What should be shown, and what Discord shows from us (`None` = nothing).
    want: Option<Activity>,
    shown: Option<Activity>,
    /// SET_ACTIVITY sends inside the last [`BUDGET_WINDOW`].
    sends: VecDeque<Instant>,
}

impl Session {
    /// Disabled until [`Session::configure`]; `pid` goes into every activity.
    pub fn new(connector: Arc<dyn Connector>, pid: u32) -> Session {
        Session {
            connector,
            pid,
            enabled: false,
            client_id: String::new(),
            live: None,
            retry_at: None,
            want: None,
            shown: None,
            sends: VecDeque::new(),
        }
    }

    /// Off unless `enabled` with a non-blank `client_id`. A change ends the
    /// current connection (clearing what it showed).
    pub fn configure(&mut self, enabled: bool, client_id: &str, now: Instant) {
        let id = client_id.trim();
        if self.enabled == enabled && self.client_id == id {
            return;
        }
        self.shutdown();
        self.enabled = enabled;
        self.client_id = id.to_owned();
        self.retry_at = None;
        self.sync(now);
    }

    /// What to show (`None` clears).
    pub fn set_activity(&mut self, a: Option<Activity>, now: Instant) {
        self.want = a;
        self.sync(now);
    }

    /// Periodic work: answers PING, notices a lost connection, reconnects and
    /// sends what is due.
    pub fn tick(&mut self, now: Instant) {
        if let Some(live) = self.live.as_mut() {
            if let Err(e) = live.poll() {
                self.lost(&e, now);
            }
        }
        self.sync(now);
    }

    /// How long the worker may sleep before [`Session::tick`] has work to do
    /// (`None` = until the next message).
    pub fn wait(&self, now: Instant) -> Option<Duration> {
        if !self.active() {
            return None;
        }
        let at = if self.live.is_some() {
            let poll = now + POLL_INTERVAL;
            match self.budget_free_at(now) {
                Some(free) if self.want != self.shown => poll.min(free),
                _ => poll,
            }
        } else if self.want.is_some() {
            self.retry_at.unwrap_or(now)
        } else {
            return None;
        };
        Some(at.saturating_duration_since(now))
    }

    /// Clears what we show and closes the connection (no waiting for answers).
    pub fn shutdown(&mut self) {
        if let Some(mut live) = self.live.take() {
            if self.shown.is_some() {
                let nonce = live.next_nonce();
                let _ = live.write_frame(OP_FRAME, &discord::clear_activity_json(live.pid, &nonce));
            }
        }
        self.shown = None;
    }

    pub fn connected(&self) -> bool {
        self.live.is_some()
    }

    fn active(&self) -> bool {
        self.enabled && !self.client_id.is_empty()
    }

    fn sync(&mut self, now: Instant) {
        if !self.active() {
            return;
        }
        if self.live.is_none() {
            // Connect only for something to show, and not before the retry time.
            if self.want.is_none() || self.retry_at.is_some_and(|t| now < t) {
                return;
            }
            match self.connect() {
                Some(live) => {
                    self.live = Some(live);
                    self.retry_at = None;
                    self.shown = None;
                }
                None => {
                    self.retry_at = Some(now + RETRY);
                    return;
                }
            }
        }
        if self.want == self.shown || self.budget_free_at(now).is_some() {
            return;
        }
        if let Err(e) = self.send(now) {
            self.lost(&e, now);
        }
    }

    fn connect(&self) -> Option<Live> {
        for name in discord::pipe_names() {
            let Ok(conn) = self.connector.connect(&name) else {
                continue;
            };
            match handshake(conn, &self.client_id, self.pid) {
                Ok(live) => {
                    crate::log_info!("Discord: connected to {name}");
                    return Some(live);
                }
                Err(e) => crate::log_warn!("Discord: handshake on {name} failed: {e}"),
            }
        }
        None
    }

    fn send(&mut self, now: Instant) -> io::Result<()> {
        while self
            .sends
            .front()
            .is_some_and(|&t| now.saturating_duration_since(t) >= BUDGET_WINDOW)
        {
            self.sends.pop_front();
        }
        let want = self.want.clone();
        let Some(live) = self.live.as_mut() else {
            return Ok(());
        };
        let reply = live.set_activity(want.as_ref())?;
        self.sends.push_back(now);
        if let Some(Event::Error { code, message }) = reply {
            match &want {
                Some(a) if live.typed => {
                    // Discord builds that take only "Playing" from RPC refuse the type.
                    live.typed = false;
                    let again = live.set_activity(Some(a))?;
                    self.sends.push_back(now);
                    if let Some(Event::Error { code, message }) = again {
                        live.typed = true;
                        crate::log_warn!("Discord: activity refused: {code} {message}");
                    } else {
                        crate::log_info!(
                            "Discord: \"Listening\" refused ({code} {message}); using the default type"
                        );
                    }
                }
                _ => crate::log_warn!("Discord: SET_ACTIVITY refused: {code} {message}"),
            }
        }
        // Also after a refusal: the same activity is not sent over and over.
        self.shown = want;
        Ok(())
    }

    fn lost(&mut self, e: &io::Error, now: Instant) {
        crate::log_info!("Discord: connection lost: {e}");
        self.live = None;
        self.shown = None;
        self.retry_at = Some(now + RETRY);
    }

    /// When the next SET_ACTIVITY fits the budget; `None` = now.
    fn budget_free_at(&self, now: Instant) -> Option<Instant> {
        let recent: Vec<Instant> = self
            .sends
            .iter()
            .copied()
            .filter(|&t| now.saturating_duration_since(t) < BUDGET_WINDOW)
            .collect();
        // Sends that have to leave the window before one more fits.
        let leave = (recent.len() + 1).saturating_sub(BUDGET);
        if leave == 0 {
            return None;
        }
        recent.get(leave - 1).map(|&t| t + BUDGET_WINDOW)
    }
}

enum Msg {
    /// Another client id.
    Configure(String),
    Activity(Option<Activity>),
    Quit,
}

fn run(rx: Receiver<Msg>, mut session: Session) {
    loop {
        let first = match session.wait(Instant::now()) {
            Some(d) => match rx.recv_timeout(d) {
                Ok(m) => Some(m),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => Some(Msg::Quit),
            },
            None => Some(rx.recv().unwrap_or(Msg::Quit)),
        };
        let now = Instant::now();
        let Some(first) = first else {
            session.tick(now);
            continue;
        };
        // Only the newest of the activities queued meanwhile is sent.
        let mut latest = None;
        for msg in std::iter::once(first).chain(rx.try_iter()) {
            match msg {
                Msg::Configure(id) => session.configure(true, &id, now),
                Msg::Activity(a) => latest = Some(a),
                Msg::Quit => {
                    session.shutdown();
                    return;
                }
            }
        }
        match latest {
            Some(a) => session.set_activity(a, now),
            None => session.tick(now),
        }
    }
}

/// The UI thread's side: follows the settings and the model, and runs the
/// worker only while presence is enabled.
pub struct Presence {
    connector: Arc<dyn Connector>,
    /// The worker and the client id it uses.
    worker: Option<(String, Sender<Msg>)>,
    /// The activity for the model as last seen (handed to a worker that starts later).
    last: Option<Activity>,
}

impl Presence {
    pub fn new(settings: &DiscordSettings) -> Presence {
        Presence::with_connector(Arc::new(PipeConnector), settings)
    }

    pub fn with_connector(connector: Arc<dyn Connector>, settings: &DiscordSettings) -> Presence {
        let mut p = Presence {
            connector,
            worker: None,
            last: None,
        };
        p.apply(settings);
        p
    }

    /// Follows changed `[discord]` settings without a restart: starts, re-keys
    /// or stops the worker (stopping clears the presence).
    pub fn apply(&mut self, settings: &DiscordSettings) {
        let id = settings.client_id.trim();
        if !settings.enabled || id.is_empty() {
            self.stop();
            return;
        }
        if let Some((current, tx)) = &mut self.worker {
            if current.as_str() != id && tx.send(Msg::Configure(id.to_owned())).is_ok() {
                *current = id.to_owned();
            }
            return;
        }
        self.worker =
            spawn(Arc::clone(&self.connector), id, self.last.clone()).map(|tx| (id.to_owned(), tx));
    }

    /// Call after model changes (cheap when nothing changed).
    pub fn update(&mut self, m: &Model) {
        self.show(activity_for(m, unix_ms()));
    }

    pub fn running(&self) -> bool {
        self.worker.is_some()
    }

    fn show(&mut self, a: Option<Activity>) {
        let same = match (&a, &self.last) {
            (Some(a), Some(b)) => a.close_to(b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        self.last = a.clone();
        if let Some((_, tx)) = &self.worker {
            let _ = tx.send(Msg::Activity(a));
        }
    }

    /// The worker clears the presence and ends; it is not waited for.
    fn stop(&mut self) {
        if let Some((_, tx)) = self.worker.take() {
            let _ = tx.send(Msg::Quit);
        }
    }
}

impl Drop for Presence {
    fn drop(&mut self) {
        self.stop();
    }
}

fn spawn(
    connector: Arc<dyn Connector>,
    client_id: &str,
    initial: Option<Activity>,
) -> Option<Sender<Msg>> {
    let (tx, rx) = mpsc::channel();
    let id = client_id.to_owned();
    let spawned = std::thread::Builder::new()
        .name("lorem-discord".into())
        .spawn(move || {
            let mut session = Session::new(connector, std::process::id());
            let now = Instant::now();
            session.configure(true, &id, now);
            session.set_activity(initial, now);
            run(rx, session);
        });
    match spawned {
        Ok(_) => Some(tx),
        Err(e) => {
            crate::log_error!("Discord: cannot start the worker: {e}");
            None
        }
    }
}

fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::model::NowPlaying;
    use crate::library::track::TrackInfo;
    use serde_json::json;
    use std::sync::{Mutex, MutexGuard};

    const PID: u32 = 4242;

    /// What the fake Discord saw and will answer.
    #[derive(Default)]
    struct Discord {
        /// The pipe it listens on (`None` = not running).
        pipe: Option<String>,
        attempts: Vec<String>,
        /// Frames received, decoded.
        frames: Vec<(u32, Value)>,
        /// Bytes waiting for the client.
        inbox: Vec<u8>,
        /// Number of the current connection; older ones are broken.
        conn: u32,
        broken: bool,
        open: usize,
        reject_typed: bool,
        reject_client: bool,
    }

    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<Discord>>);

    impl Fake {
        fn listening(n: usize) -> Fake {
            let f = Fake::default();
            f.listen(n);
            f
        }

        fn listen(&self, n: usize) {
            self.lock().pipe = Some(format!(r"\\.\pipe\discord-ipc-{n}"));
        }

        fn lock(&self) -> MutexGuard<'_, Discord> {
            self.0.lock().unwrap_or_else(|e| e.into_inner())
        }

        fn push(&self, op: u32, v: Value) {
            let frame = discord::encode_frame(op, &v.to_string());
            self.lock().inbox.extend_from_slice(&frame);
        }

        fn frames(&self, op: u32) -> Vec<Value> {
            let d = self.lock();
            d.frames
                .iter()
                .filter(|(o, _)| *o == op)
                .map(|(_, v)| v.clone())
                .collect()
        }

        /// `args.activity` of every SET_ACTIVITY (`None` = a clear).
        fn activities(&self) -> Vec<Option<Value>> {
            self.frames(OP_FRAME)
                .into_iter()
                .filter(|v| v["cmd"] == "SET_ACTIVITY")
                .map(|v| v["args"].get("activity").cloned())
                .collect()
        }

        fn handshakes(&self) -> Vec<Value> {
            self.frames(OP_HANDSHAKE)
        }

        fn attempts(&self) -> usize {
            self.lock().attempts.len()
        }
    }

    impl Connector for Fake {
        fn connect(&self, name: &str) -> io::Result<Box<dyn Conn>> {
            let mut d = self.lock();
            d.attempts.push(name.to_owned());
            if d.pipe.as_deref() != Some(name) {
                return Err(io::Error::new(io::ErrorKind::NotFound, "no pipe"));
            }
            d.conn += 1;
            d.broken = false;
            d.inbox.clear();
            d.open += 1;
            Ok(Box::new(FakeConn {
                d: Arc::clone(&self.0),
                id: d.conn,
            }))
        }
    }

    struct FakeConn {
        d: Arc<Mutex<Discord>>,
        id: u32,
    }

    impl FakeConn {
        fn lock(&self) -> io::Result<MutexGuard<'_, Discord>> {
            let d = self.d.lock().unwrap_or_else(|e| e.into_inner());
            if d.broken || d.conn != self.id {
                return Err(io::Error::new(io::ErrorKind::BrokenPipe, "pipe broken"));
            }
            Ok(d)
        }
    }

    impl Conn for FakeConn {
        fn write(&mut self, data: &[u8]) -> io::Result<()> {
            let mut d = self.lock()?;
            let (op, json, used) = discord::decode_frame(data).expect("whole frame");
            assert_eq!(used, data.len(), "one frame per write");
            let v: Value = serde_json::from_str(&json).expect("JSON payload");
            d.frames.push((op, v.clone()));
            let reply = match op {
                OP_HANDSHAKE if d.reject_client => Some((
                    OP_CLOSE,
                    json!({"code": 4000, "message": "Invalid Client ID"}),
                )),
                OP_HANDSHAKE => Some((
                    OP_FRAME,
                    json!({"cmd": "DISPATCH", "evt": "READY", "data": {"v": 1}}),
                )),
                OP_FRAME if d.reject_typed && v.pointer("/args/activity/type").is_some() => Some((
                    OP_FRAME,
                    json!({"cmd": "SET_ACTIVITY", "evt": "ERROR",
                           "data": {"code": 4000, "message": "child \"type\" fails"},
                           "nonce": v["nonce"]}),
                )),
                OP_FRAME => Some((
                    OP_FRAME,
                    json!({"cmd": "SET_ACTIVITY", "evt": null,
                           "data": v["args"].get("activity"), "nonce": v["nonce"]}),
                )),
                _ => None,
            };
            if let Some((op, v)) = reply {
                let frame = discord::encode_frame(op, &v.to_string());
                d.inbox.extend_from_slice(&frame);
            }
            Ok(())
        }

        fn read(&mut self, buf: &mut [u8], _timeout: Duration) -> io::Result<usize> {
            let mut d = self.lock()?;
            let n = buf.len().min(d.inbox.len());
            buf[..n].copy_from_slice(&d.inbox[..n]);
            d.inbox.drain(..n);
            Ok(n)
        }
    }

    impl Drop for FakeConn {
        fn drop(&mut self) {
            let mut d = self.d.lock().unwrap_or_else(|e| e.into_inner());
            d.open -= 1;
        }
    }

    fn session(fake: &Fake, enabled: bool, id: &str, now: Instant) -> Session {
        let mut s = Session::new(Arc::new(fake.clone()), PID);
        s.configure(enabled, id, now);
        s
    }

    fn song(details: &str) -> Activity {
        Activity {
            details: details.to_owned(),
            state: "by Artist".to_owned(),
            start_ms: Some(1_700_000_000_000),
            end_ms: Some(1_700_000_200_000),
        }
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn handshake_then_activity_then_clear() {
        let fake = Fake::listening(0);
        let t0 = Instant::now();
        let mut s = session(&fake, true, " 1234 ", t0);
        // Nothing to show yet: no connection.
        assert_eq!(fake.attempts(), 0);
        assert_eq!(s.wait(t0), None);

        s.set_activity(Some(song("Song")), t0);
        assert!(s.connected());
        assert_eq!(fake.lock().attempts, [r"\\.\pipe\discord-ipc-0"]);
        assert_eq!(fake.handshakes(), [json!({"v": 1, "client_id": "1234"})]);
        let sent = fake.frames(OP_FRAME);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["cmd"], "SET_ACTIVITY");
        assert_eq!(sent[0]["args"]["pid"], PID);
        assert_eq!(
            sent[0]["args"]["activity"],
            json!({
                "type": 2,
                "details": "Song",
                "state": "by Artist",
                "timestamps": {"start": 1_700_000_000_000_i64, "end": 1_700_000_200_000_i64},
            })
        );

        // Unchanged: nothing is sent.
        s.set_activity(Some(song("Song")), t0 + secs(1));
        s.tick(t0 + secs(2));
        assert_eq!(fake.activities().len(), 1);

        // Pause / stop: cleared once.
        s.set_activity(None, t0 + secs(3));
        s.set_activity(None, t0 + secs(4));
        let acts = fake.activities();
        assert_eq!(acts.len(), 2);
        assert_eq!(acts[1], None);
        // Still connected, polling now and then.
        assert!(s.connected());
        assert_eq!(s.wait(t0 + secs(4)), Some(POLL_INTERVAL));
    }

    #[test]
    fn first_available_pipe_is_used() {
        let fake = Fake::listening(2);
        let t0 = Instant::now();
        let mut s = session(&fake, true, "1234", t0);
        s.set_activity(Some(song("Song")), t0);
        assert!(s.connected());
        assert_eq!(
            fake.lock().attempts,
            [
                r"\\.\pipe\discord-ipc-0",
                r"\\.\pipe\discord-ipc-1",
                r"\\.\pipe\discord-ipc-2"
            ]
        );
    }

    #[test]
    fn missing_discord_is_retried_every_30_s() {
        let fake = Fake::default();
        let t0 = Instant::now();
        let mut s = session(&fake, true, "1234", t0);
        s.set_activity(Some(song("Song")), t0);
        assert!(!s.connected());
        assert_eq!(fake.attempts(), 10, "all ten pipes");
        assert_eq!(s.wait(t0), Some(RETRY));

        s.tick(t0 + secs(29));
        s.set_activity(Some(song("Other")), t0 + secs(29));
        assert_eq!(fake.attempts(), 10, "not before 30 s");
        s.tick(t0 + secs(30));
        assert_eq!(fake.attempts(), 20);

        fake.listen(3);
        s.tick(t0 + secs(59));
        assert!(!s.connected());
        s.tick(t0 + secs(60));
        assert!(s.connected());
        assert_eq!(fake.attempts(), 24);
        let acts = fake.activities();
        assert_eq!(acts.len(), 1);
        assert_eq!(
            acts[0].as_ref().map(|a| a["details"].clone()),
            Some(json!("Other"))
        );
    }

    #[test]
    fn reconnects_after_a_broken_pipe() {
        let fake = Fake::listening(0);
        let t0 = Instant::now();
        let mut s = session(&fake, true, "1234", t0);
        s.set_activity(Some(song("Song")), t0);
        assert!(s.connected());

        // Discord quits: the next poll notices.
        fake.lock().broken = true;
        s.tick(t0 + secs(5));
        assert!(!s.connected());
        assert_eq!(fake.lock().open, 0, "the dead connection is closed");
        assert_eq!(fake.attempts(), 1);
        fake.lock().broken = false;
        s.tick(t0 + secs(34));
        assert_eq!(fake.attempts(), 1, "30 s pass first");
        s.tick(t0 + secs(35));
        assert!(s.connected());
        assert_eq!(fake.handshakes().len(), 2);
        // What was shown is shown again on the new connection.
        assert_eq!(fake.activities().len(), 2);

        // A write into a broken pipe counts the same.
        fake.lock().broken = true;
        s.set_activity(Some(song("Next")), t0 + secs(40));
        assert!(!s.connected());
        fake.lock().broken = false;
        s.tick(t0 + secs(70));
        assert!(s.connected());
        let acts = fake.activities();
        assert_eq!(acts.len(), 3);
        assert_eq!(
            acts[2].as_ref().map(|a| a["details"].clone()),
            Some(json!("Next"))
        );
    }

    #[test]
    fn disabled_or_blank_client_id_never_connects() {
        let fake = Fake::listening(0);
        let t0 = Instant::now();
        let mut s = session(&fake, false, "1234", t0);
        s.set_activity(Some(song("Song")), t0);
        s.tick(t0 + secs(60));
        assert_eq!(s.wait(t0 + secs(60)), None);

        s.configure(true, "   ", t0 + secs(61));
        s.set_activity(Some(song("Other")), t0 + secs(62));
        s.tick(t0 + secs(120));
        assert_eq!(s.wait(t0 + secs(120)), None);
        assert_eq!(fake.attempts(), 0);
        assert!(fake.lock().frames.is_empty());

        // Enabling connects at once for what is playing.
        s.configure(true, "1234", t0 + secs(121));
        assert!(s.connected());
        assert_eq!(fake.activities().len(), 1);
    }

    #[test]
    fn another_client_id_reconnects() {
        let fake = Fake::listening(0);
        let t0 = Instant::now();
        let mut s = session(&fake, true, "1234", t0);
        s.set_activity(Some(song("Song")), t0);
        s.configure(true, "5678", t0 + secs(1));
        assert!(s.connected());
        let hs = fake.handshakes();
        assert_eq!(hs.len(), 2);
        assert_eq!(hs[1]["client_id"], "5678");
        let acts = fake.activities();
        assert_eq!(
            acts.len(),
            3,
            "shown, cleared on the old connection, shown again"
        );
        assert_eq!(acts[1], None);
        assert_eq!(fake.lock().open, 1);

        // Turning it off clears and closes.
        s.configure(false, "5678", t0 + secs(2));
        assert!(!s.connected());
        assert_eq!(fake.activities().last(), Some(&None));
        assert_eq!(fake.lock().open, 0);
    }

    #[test]
    fn listening_type_falls_back_when_refused() {
        let fake = Fake::listening(0);
        fake.lock().reject_typed = true;
        let t0 = Instant::now();
        let mut s = session(&fake, true, "1234", t0);
        s.set_activity(Some(song("Song")), t0);
        let acts = fake.activities();
        assert_eq!(acts.len(), 2);
        assert_eq!(acts[0].as_ref().map(|a| a["type"].clone()), Some(json!(2)));
        assert_eq!(
            acts[1].as_ref().map(|a| a.get("type").is_none()),
            Some(true)
        );
        assert_eq!(
            acts[1].as_ref().map(|a| a["details"].clone()),
            Some(json!("Song"))
        );
        // The connection keeps the plain type.
        s.set_activity(Some(song("Next")), t0 + secs(1));
        let acts = fake.activities();
        assert_eq!(acts.len(), 3);
        assert_eq!(
            acts[2].as_ref().map(|a| a.get("type").is_none()),
            Some(true)
        );
    }

    #[test]
    fn refused_client_id_is_retried_later() {
        let fake = Fake::listening(0);
        fake.lock().reject_client = true;
        let t0 = Instant::now();
        let mut s = session(&fake, true, "bad", t0);
        s.set_activity(Some(song("Song")), t0);
        assert!(!s.connected());
        assert_eq!(fake.handshakes().len(), 1);
        assert_eq!(fake.lock().open, 0);
        assert_eq!(s.wait(t0), Some(RETRY));
        assert!(fake.activities().is_empty());
    }

    #[test]
    fn updates_are_rate_limited() {
        let fake = Fake::listening(0);
        let t0 = Instant::now();
        let mut s = session(&fake, true, "1234", t0);
        for i in 0..7 {
            s.set_activity(Some(song(&format!("Song {i}"))), t0);
        }
        assert_eq!(fake.activities().len(), 5);
        // Woken for the budget when it frees before the next poll.
        assert_eq!(s.wait(t0 + secs(1)), Some(POLL_INTERVAL));
        assert_eq!(s.wait(t0 + secs(16)), Some(secs(4)));
        s.tick(t0 + secs(19));
        assert_eq!(fake.activities().len(), 5);
        s.tick(t0 + secs(20));
        let acts = fake.activities();
        assert_eq!(acts.len(), 6, "only the newest of the waiting ones");
        assert_eq!(
            acts[5].as_ref().map(|a| a["details"].clone()),
            Some(json!("Song 6"))
        );
    }

    #[test]
    fn ping_is_answered_and_close_disconnects() {
        let fake = Fake::listening(0);
        let t0 = Instant::now();
        let mut s = session(&fake, true, "1234", t0);
        s.set_activity(Some(song("Song")), t0);
        fake.push(OP_PING, json!({"n": 1}));
        s.tick(t0 + secs(5));
        assert_eq!(fake.frames(OP_PONG), [json!({"n": 1})]);
        assert!(s.connected());
        fake.push(OP_CLOSE, json!({"code": 1000, "message": "bye"}));
        s.tick(t0 + secs(10));
        assert!(!s.connected());
        assert_eq!(s.wait(t0 + secs(10)), Some(RETRY));
    }

    #[test]
    fn oversized_frames_end_the_connection() {
        let fake = Fake::listening(0);
        let t0 = Instant::now();
        let mut s = session(&fake, true, "1234", t0);
        s.set_activity(Some(song("Song")), t0);
        let mut big = OP_FRAME.to_le_bytes().to_vec();
        big.extend_from_slice(&(MAX_FRAME as u32 + 1).to_le_bytes());
        fake.lock().inbox.extend_from_slice(&big);
        s.tick(t0 + secs(5));
        assert!(!s.connected());
    }

    fn model(status: PlayStatus, info: TrackInfo, pos: u64, dur: u64) -> Model {
        Model {
            status,
            speed: 1.0,
            now: Some(NowPlaying {
                playlist: Some(0),
                item: Some(0),
                track: 0,
                info: Arc::new(info),
                position_ms: pos,
                duration_ms: dur,
                stream_title: None,
            }),
            ..Model::default()
        }
    }

    fn track(title: &str, artist: &str, album_artist: &str) -> TrackInfo {
        TrackInfo {
            path: r"C:\Music\a.flac".to_owned(),
            title: title.to_owned(),
            artist: artist.to_owned(),
            album_artist: album_artist.to_owned(),
            ..TrackInfo::default()
        }
    }

    #[test]
    fn activity_follows_the_model() {
        let now = 1_700_000_100_000;
        let m = model(
            PlayStatus::Playing,
            track("Song", "Artist", ""),
            30_000,
            200_000,
        );
        assert_eq!(
            activity_for(&m, now),
            Some(Activity {
                details: "Song".to_owned(),
                state: "by Artist".to_owned(),
                start_ms: Some(now - 30_000),
                end_ms: Some(now + 170_000),
            })
        );
        for status in [PlayStatus::Paused, PlayStatus::Stopped] {
            let m = model(status, track("Song", "Artist", ""), 30_000, 200_000);
            assert_eq!(activity_for(&m, now), None);
        }
        let idle = Model {
            status: PlayStatus::Playing,
            ..Model::default()
        };
        assert_eq!(activity_for(&idle, now), None);

        // Album artist when the artist is empty; nothing without either.
        let m = model(PlayStatus::Playing, track("Song", " ", "Band"), 0, 0);
        let a = activity_for(&m, now).expect("playing");
        assert_eq!(a.state, "by Band");
        assert_eq!(a.end_ms, None, "unknown duration: no end");
        let m = model(PlayStatus::Playing, track("Song", "", ""), 0, 1000);
        assert_eq!(activity_for(&m, now).map(|a| a.state), Some(String::new()));

        // Twice the speed: half the remaining time.
        let mut m = model(
            PlayStatus::Playing,
            track("Song", "Artist", ""),
            40_000,
            200_000,
        );
        m.speed = 2.0;
        let a = activity_for(&m, now).expect("playing");
        assert_eq!(a.start_ms, Some(now - 20_000));
        assert_eq!(a.end_ms, Some(now + 80_000));
    }

    #[test]
    fn radio_shows_the_stream_title_without_an_end() {
        let now = 1_700_000_100_000;
        let station = TrackInfo {
            path: "https://radio.example/stream".to_owned(),
            title: "Example FM".to_owned(),
            ..TrackInfo::default()
        };
        let mut m = model(PlayStatus::Playing, station, 65_000, 0);
        assert_eq!(
            activity_for(&m, now),
            Some(Activity {
                details: "Example FM".to_owned(),
                state: String::new(),
                start_ms: Some(now - 65_000),
                end_ms: None,
            })
        );
        if let Some(np) = m.now.as_mut() {
            np.stream_title = Some("Band - Tune".to_owned());
            np.duration_ms = 1000;
        }
        let a = activity_for(&m, now).expect("playing");
        assert_eq!(a.details, "Band - Tune");
        assert_eq!(a.state, "Example FM");
        assert_eq!(a.end_ms, None);
    }

    #[test]
    fn small_timestamp_drift_is_not_a_change() {
        let a = song("Song");
        let mut b = a.clone();
        b.start_ms = b.start_ms.map(|t| t + TOLERANCE_MS);
        b.end_ms = b.end_ms.map(|t| t - 1500);
        assert!(a.close_to(&b));
        b.start_ms = b.start_ms.map(|t| t + 1);
        assert!(!a.close_to(&b));
        let mut c = a.clone();
        c.end_ms = None;
        assert!(!a.close_to(&c));
        let mut d = a.clone();
        d.details = "Other".to_owned();
        assert!(!a.close_to(&d));
    }

    fn wait_for(what: &str, mut cond: impl FnMut() -> bool) {
        let until = Instant::now() + Duration::from_secs(10);
        while !cond() {
            assert!(Instant::now() < until, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn worker_runs_only_while_enabled() {
        let fake = Fake::listening(0);
        let off = DiscordSettings {
            enabled: false,
            client_id: "1234".to_owned(),
        };
        let blank = DiscordSettings {
            enabled: true,
            client_id: " ".to_owned(),
        };
        let on = DiscordSettings {
            enabled: true,
            client_id: "1234".to_owned(),
        };
        let playing = model(PlayStatus::Playing, track("Song", "Artist", ""), 0, 200_000);
        let paused = model(PlayStatus::Paused, track("Song", "Artist", ""), 0, 200_000);

        let mut p = Presence::with_connector(Arc::new(fake.clone()), &off);
        assert!(!p.running());
        p.update(&playing);
        p.apply(&blank);
        assert!(!p.running());

        // Enabled: the worker starts with what is playing.
        p.apply(&on);
        assert!(p.running());
        wait_for("the activity", || fake.activities().len() == 1);
        p.update(&playing);
        p.update(&paused);
        wait_for("the clear", || fake.activities().len() == 2);
        assert_eq!(fake.activities()[1], None);
        p.update(&playing);
        wait_for("the activity again", || fake.activities().len() == 3);

        // Disabled: cleared, closed, no worker.
        p.apply(&off);
        assert!(!p.running());
        wait_for("the connection to close", || fake.lock().open == 0);
        assert_eq!(fake.activities().last(), Some(&None));
        assert_eq!(fake.handshakes().len(), 1);
        assert_eq!(fake.handshakes()[0]["client_id"], "1234");
    }
}

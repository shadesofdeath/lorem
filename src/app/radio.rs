//! Radio service (README §14.2): a worker thread that talks to radio-browser.info
//! (server discovery, station search, top lists, countries and tags with a 24-hour
//! disk cache, click counting) and keeps the favourites and recently played stations
//! in SQLite with its own connection. Answers come back as [`RadioEvent`]s, the UI
//! woken with `APP_RADIO`.
//!
//! Work order: database writes first, then the newest station list request (older
//! ones are dropped: the window only shows the last), the country/tag lists, and the
//! click counts last (they may wait for the network and nobody waits for them).

use crate::library::db::Db;
use crate::net::http::Http;
use crate::radio::browser::{self, Client, Country, SearchParams, Station, Tag};
use crate::sys::window::Poster;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

/// Window message that wakes the UI for [`RadioEvent`]s.
pub const APP_RADIO: u32 = 10;

/// How long the country and tag lists are reused (README §14.2: 24 hours).
pub const LIST_CACHE: Duration = Duration::from_secs(24 * 3600);

/// Stations asked for per list or search (README §14.2: `limit=100`).
pub const PAGE: u32 = 100;

/// The Radio browser's left list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListKind {
    Favorites,
    TopClicks,
    TopVotes,
    Recent,
}

#[derive(Debug)]
pub enum RadioEvent {
    /// Stations of search or list request `seq` (error text for the status line).
    Stations {
        seq: u64,
        result: Result<Vec<Station>, String>,
    },
    Countries(Vec<Country>),
    Tags(Vec<Tag>),
    /// The favourites, after start-up and after every change (tree, stars).
    Favorites(Vec<Station>),
    /// A database write failed (status bar).
    Failed(String),
}

enum Job {
    Search {
        seq: u64,
        params: SearchParams,
    },
    List {
        seq: u64,
        list: ListKind,
    },
    Lists,
    Favorite {
        station: Station,
        on: bool,
        now: i64,
    },
    Played {
        station: Station,
        now: i64,
    },
    PlayedUrl {
        url: String,
        now: i64,
    },
    ClearRecent(Done),
    Quit,
}

/// Runs on the radio thread with the outcome of a clean-up: how many entries
/// went, or why nothing did.
pub type Done = Box<dyn FnOnce(Result<usize, String>) + Send>;

/// Handle owned by the UI thread; dropping it ends the thread after its current job.
pub struct RadioService {
    tx: Sender<Job>,
    events: Receiver<RadioEvent>,
    posted: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl RadioService {
    /// Starts the thread. `db`: the library database (`None`: in memory, as in
    /// tests); `http`: the radio-browser transport (`None`: offline — lists and
    /// searches fail with "No connection"); `cache`: the country/tag cache folder.
    pub fn start(
        poster: Option<Poster>,
        db: Option<PathBuf>,
        http: Option<Arc<dyn Http>>,
        cache: Option<PathBuf>,
    ) -> RadioService {
        let (tx, rx) = mpsc::channel::<Job>();
        let (etx, erx) = mpsc::channel::<RadioEvent>();
        let posted = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&posted);
        let send = move |e: RadioEvent| {
            if etx.send(e).is_ok() && !flag.swap(true, Ordering::AcqRel) {
                if let Some(p) = &poster {
                    p.post(APP_RADIO, 0, 0);
                }
            }
        };
        let thread = std::thread::Builder::new()
            .name("lorem-radio".into())
            .spawn(move || worker(rx, send, db, http, cache))
            .ok();
        RadioService {
            tx,
            events: erx,
            posted,
            thread,
        }
    }

    /// Station search (answered with [`RadioEvent::Stations`]).
    pub fn search(&self, seq: u64, params: SearchParams) {
        let _ = self.tx.send(Job::Search { seq, params });
    }

    /// A left-list entry (answered with [`RadioEvent::Stations`]).
    pub fn list(&self, seq: u64, list: ListKind) {
        let _ = self.tx.send(Job::List { seq, list });
    }

    /// Countries and tags for the window's combo and suggestions.
    pub fn lists(&self) {
        let _ = self.tx.send(Job::Lists);
    }

    /// Adds or removes a favourite (answered with [`RadioEvent::Favorites`]).
    pub fn set_favorite(&self, station: Station, on: bool, now: i64) {
        let _ = self.tx.send(Job::Favorite { station, on, now });
    }

    /// A station started: Recently played + the click counter (README §14.2).
    pub fn played(&self, station: Station, now: i64) {
        let _ = self.tx.send(Job::Played { station, now });
    }

    /// A stream item started from a playlist: counted like [`RadioService::played`]
    /// when the URL belongs to a favourite or recently played station.
    pub fn played_url(&self, url: String, now: i64) {
        let _ = self.tx.send(Job::PlayedUrl { url, now });
    }

    /// Preferences › Radio "clear recently played"; `done` gets the outcome.
    pub fn clear_recent(&self, done: Done) {
        let _ = self.tx.send(Job::ClearRecent(done));
    }

    /// Everything reported since the last call (re-arms the UI wake-up).
    pub fn take(&self) -> Vec<RadioEvent> {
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

impl Drop for RadioService {
    fn drop(&mut self) {
        let _ = self.tx.send(Job::Quit);
    }
}

#[derive(Default)]
struct Pending {
    writes: VecDeque<Job>,
    stations: Option<Job>,
    lists: bool,
    clicks: VecDeque<String>,
}

impl Pending {
    fn is_empty(&self) -> bool {
        self.writes.is_empty() && self.stations.is_none() && !self.lists && self.clicks.is_empty()
    }

    /// Queues a job; `false` for Quit.
    fn add(&mut self, job: Job) -> bool {
        match job {
            Job::Search { .. } | Job::List { .. } => self.stations = Some(job),
            Job::Lists => self.lists = true,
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
    send: impl Fn(RadioEvent),
    db: Option<PathBuf>,
    http: Option<Arc<dyn Http>>,
    cache: Option<PathBuf>,
) {
    let db = match db
        .as_deref()
        .map(Db::open)
        .unwrap_or_else(Db::open_in_memory)
    {
        Ok(d) => d,
        Err(e) => {
            crate::log_error!("radio: cannot open the database: {e}");
            match Db::open_in_memory() {
                Ok(d) => d,
                Err(_) => return,
            }
        }
    };
    send(RadioEvent::Favorites(
        db.radio_favorites().unwrap_or_default(),
    ));
    let ua = crate::build_info::user_agent();
    let mut net = Net {
        http: http.as_deref(),
        ua: &ua,
        client: None,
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
            write(&db, job, &send, &mut pending.clicks);
            continue;
        }
        if let Some(job) = pending.stations.take() {
            let (seq, result) = match job {
                Job::Search { seq, params } => (seq, net.search(&params)),
                Job::List { seq, list } => (seq, stations(&db, &mut net, list)),
                _ => continue,
            };
            send(RadioEvent::Stations { seq, result });
            continue;
        }
        if pending.lists {
            pending.lists = false;
            let dir = cache.as_deref();
            if let Some(c) = cached_list(dir, COUNTRIES, || net.countries()) {
                send(RadioEvent::Countries(c));
            }
            if let Some(t) = cached_list(dir, TAGS, || net.tags()) {
                send(RadioEvent::Tags(t));
            }
            continue;
        }
        if let Some(uuid) = pending.clicks.pop_front() {
            if let Err(e) = net.click(&uuid) {
                crate::log_error!("radio: click not counted: {e}");
            }
        }
    }
}

fn write(db: &Db, job: Job, send: &impl Fn(RadioEvent), clicks: &mut VecDeque<String>) {
    match job {
        Job::Favorite { station, on, now } => {
            let r = if on {
                db.add_radio_favorite(&station, now)
            } else {
                db.remove_radio_favorite(&station.uuid)
            };
            match r.and_then(|()| db.radio_favorites()) {
                Ok(f) => send(RadioEvent::Favorites(f)),
                Err(e) => send(RadioEvent::Failed(crate::t!(
                    "radio.save_favorites_failed",
                    error = e
                ))),
            }
        }
        Job::Played { station, now } => {
            if station.uuid.is_empty() {
                return;
            }
            if let Err(e) =
                db.add_radio_recent(&station.uuid, &station.name, station.stream_url(), now)
            {
                crate::log_error!("radio: recently played not saved: {e}");
            }
            clicks.push_back(station.uuid);
        }
        Job::PlayedUrl { url, now } => match db.radio_station_by_url(&url) {
            Ok(Some((uuid, name))) => {
                if let Err(e) = db.add_radio_recent(&uuid, &name, &url, now) {
                    crate::log_error!("radio: recently played not saved: {e}");
                }
                clicks.push_back(uuid);
            }
            Ok(None) => {}
            Err(e) => crate::log_error!("radio: station lookup failed: {e}"),
        },
        Job::ClearRecent(done) => done(db.clear_radio_recent()),
        _ => {}
    }
}

/// Preferences › Radio "Export favorites…" (README §14.2, §17.2): an extended
/// M3U — `#EXTM3U`, then `#EXTINF:-1,<name>` and the stream URL for every
/// favourite with one (CRLF; write it as UTF-8 without BOM).
pub fn favorites_m3u8(favorites: &[Station]) -> String {
    let entries: Vec<crate::playlist::format::Entry> = favorites
        .iter()
        .filter(|s| !s.stream_url().is_empty())
        .map(|s| crate::playlist::format::Entry {
            location: s.stream_url().to_string(),
            title: Some(s.name.trim().to_string()),
            duration_s: Some(-1),
            ..Default::default()
        })
        .collect();
    crate::playlist::format::write_m3u8(&entries, None, false)
}

fn stations(db: &Db, net: &mut Net, list: ListKind) -> Result<Vec<Station>, String> {
    match list {
        ListKind::Favorites => db.radio_favorites(),
        ListKind::Recent => db.radio_recent(),
        ListKind::TopClicks => net.with(|c| c.top_clicks(PAGE)),
        ListKind::TopVotes => net.with(|c| c.top_votes(PAGE)),
    }
}

/// The radio-browser client, made on first use (server discovery is a request).
struct Net<'a> {
    http: Option<&'a dyn Http>,
    ua: &'a str,
    client: Option<Client<'a>>,
}

impl<'a> Net<'a> {
    fn with<T>(
        &mut self,
        f: impl FnOnce(&Client<'a>) -> Result<T, browser::RadioError>,
    ) -> Result<T, String> {
        let Some(http) = self.http else {
            return Err(crate::t!("radio.no_connection").to_string());
        };
        let client = match self.client.take() {
            Some(c) => c,
            None => {
                let servers = browser::discover_servers(http, self.ua, seed());
                Client::new(http, self.ua, servers)
            }
        };
        let r = f(&client).map_err(|e| short(&e));
        self.client = Some(client);
        r
    }

    fn search(&mut self, p: &SearchParams) -> Result<Vec<Station>, String> {
        self.with(|c| c.search(p))
    }

    fn countries(&mut self) -> Result<Vec<Country>, String> {
        self.with(|c| c.countries())
    }

    fn tags(&mut self) -> Result<Vec<Tag>, String> {
        self.with(|c| c.tags(0))
    }

    fn click(&mut self, uuid: &str) -> Result<(), String> {
        self.with(|c| c.click(uuid))
    }
}

/// Short status-line text for a radio-browser failure: the service's name, then
/// what went wrong (in the interface language when it is the connection, §18).
fn short(e: &browser::RadioError) -> String {
    match e {
        browser::RadioError::Net(_) => crate::t!("radio.service_offline").to_string(),
        other => format!("Radio Browser: {other}"),
    }
}

fn seed() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1)
}

// -- country / tag cache ------------------------------------------------------------

/// A cached list: file name and its line format (tab-separated fields).
trait Cached: Sized {
    fn to_line(&self) -> String;
    fn from_line(line: &str) -> Option<Self>;
}

const COUNTRIES: &str = "countries.tsv";
const TAGS: &str = "tags.tsv";

impl Cached for Country {
    fn to_line(&self) -> String {
        format!(
            "{}\t{}\t{}",
            clean(&self.code),
            clean(&self.name),
            self.stationcount
        )
    }

    fn from_line(line: &str) -> Option<Country> {
        let mut f = line.split('\t');
        let code = f.next()?.to_string();
        let name = f.next()?.to_string();
        let stationcount = f.next()?.parse().ok()?;
        Some(Country {
            name,
            code,
            stationcount,
        })
    }
}

impl Cached for Tag {
    fn to_line(&self) -> String {
        format!("{}\t{}", clean(&self.name), self.stationcount)
    }

    fn from_line(line: &str) -> Option<Tag> {
        let mut f = line.split('\t');
        let name = f.next()?.to_string();
        let stationcount = f.next()?.parse().ok()?;
        Some(Tag { name, stationcount })
    }
}

fn clean(s: &str) -> String {
    s.replace(['\t', '\r', '\n'], " ")
}

/// The list from the cache when it is younger than [`LIST_CACHE`], else fetched and
/// stored; a stale cache stands in when fetching fails. `None`: nothing to show.
fn cached_list<T: Cached>(
    dir: Option<&Path>,
    file: &str,
    fetch: impl FnOnce() -> Result<Vec<T>, String>,
) -> Option<Vec<T>> {
    let path = dir.map(|d| d.join(file));
    let read = |p: &Path| -> Option<(Vec<T>, bool)> {
        let fresh = std::fs::metadata(p)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age < LIST_CACHE);
        let text = std::fs::read_to_string(p).ok()?;
        let items: Vec<T> = text.lines().filter_map(T::from_line).collect();
        (!items.is_empty()).then_some((items, fresh))
    };
    let cached = path.as_deref().and_then(read);
    if let Some((items, true)) = cached {
        return Some(items);
    }
    match fetch() {
        Ok(items) => {
            if let (Some(p), false) = (&path, items.is_empty()) {
                let text: String = items.iter().map(|i| i.to_line() + "\n").collect();
                if let Some(d) = p.parent() {
                    let _ = std::fs::create_dir_all(d);
                }
                if let Err(e) = std::fs::write(p, text) {
                    crate::log_error!("radio: cannot cache {file}: {e}");
                }
            }
            Some(items)
        }
        Err(e) => {
            crate::log_error!("radio: {file}: {e}");
            cached.map(|(items, _)| items)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::http::MockHttp;
    use std::time::Instant;

    const STATION: &str = r#"[{"stationuuid":"u1","name":"Night Ferry FM","url":"http://a.example/s",
        "url_resolved":"http://a.example/s.mp3","codec":"MP3","bitrate":128,"votes":5,
        "countrycode":"NO","tags":"indie"}]"#;

    fn mock() -> Arc<MockHttp> {
        let m = MockHttp::new();
        m.on(
            browser::SERVERS_URL,
            200,
            r#"[{"name":"de1.api.radio-browser.info"}]"#,
        );
        m.on(
            "https://de1.api.radio-browser.info/json/stations/search",
            200,
            STATION,
        );
        m.on(
            "https://de1.api.radio-browser.info/json/stations/topclick",
            200,
            STATION,
        );
        m.on(
            "https://de1.api.radio-browser.info/json/url/",
            200,
            r#"{"ok":true}"#,
        );
        m.on(
            "https://de1.api.radio-browser.info/json/countries",
            200,
            r#"[{"name":"Norway","iso_3166_1":"NO","stationcount":12}]"#,
        );
        m.on(
            "https://de1.api.radio-browser.info/json/tags",
            200,
            r#"[{"name":"indie","stationcount":40}]"#,
        );
        Arc::new(m)
    }

    fn wait(svc: &RadioService, n: usize) -> Vec<RadioEvent> {
        let mut out = Vec::new();
        let until = Instant::now() + Duration::from_secs(5);
        while out.len() < n && Instant::now() < until {
            out.extend(svc.take());
            std::thread::sleep(Duration::from_millis(5));
        }
        out
    }

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lorem-radio-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn searches_lists_favourites_and_clicks() {
        let http = mock();
        let cache = temp("svc");
        let svc = RadioService::start(
            None,
            None,
            Some(http.clone() as Arc<dyn Http>),
            Some(cache.clone()),
        );
        let first = wait(&svc, 1);
        assert!(matches!(&first[..], [RadioEvent::Favorites(f)] if f.is_empty()));
        svc.search(
            7,
            SearchParams {
                name: "ferry".into(),
                ..SearchParams::default()
            },
        );
        let ev = wait(&svc, 1);
        let Some(RadioEvent::Stations {
            seq: 7,
            result: Ok(s),
        }) = ev.first()
        else {
            panic!("{ev:?}");
        };
        assert_eq!(s[0].name, "Night Ferry FM");
        let station = s[0].clone();
        svc.set_favorite(station.clone(), true, 100);
        let ev = wait(&svc, 1);
        assert!(matches!(&ev[..], [RadioEvent::Favorites(f)] if f.len() == 1 && f[0].uuid == "u1"));
        svc.played(station, 200);
        svc.list(8, ListKind::Recent);
        let ev = wait(&svc, 1);
        let Some(RadioEvent::Stations {
            seq: 8,
            result: Ok(r),
        }) = ev.first()
        else {
            panic!("{ev:?}");
        };
        assert_eq!(r[0].stream_url(), "http://a.example/s.mp3");
        // Preferences › Radio: clear recently played (the outcome comes back).
        let (tx, rx) = mpsc::channel();
        svc.clear_recent(Box::new(move |r| {
            let _ = tx.send(r);
        }));
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(Ok(1)));
        svc.list(10, ListKind::Recent);
        let ev = wait(&svc, 1);
        assert!(
            matches!(ev.first(), Some(RadioEvent::Stations { seq: 10, result: Ok(r) }) if r.is_empty()),
            "{ev:?}"
        );
        svc.list(9, ListKind::TopClicks);
        assert!(matches!(
            wait(&svc, 1).first(),
            Some(RadioEvent::Stations {
                seq: 9,
                result: Ok(_)
            })
        ));
        svc.lists();
        let ev = wait(&svc, 2);
        assert!(ev
            .iter()
            .any(|e| matches!(e, RadioEvent::Countries(c) if c[0].code == "NO")));
        assert!(ev
            .iter()
            .any(|e| matches!(e, RadioEvent::Tags(t) if t[0].name == "indie")));
        // The click went out (after the list requests).
        let until = Instant::now() + Duration::from_secs(5);
        while !http
            .requests()
            .iter()
            .any(|r| r.url.contains("/json/url/u1"))
        {
            assert!(Instant::now() < until, "no click request");
            std::thread::sleep(Duration::from_millis(5));
        }
        // A playlist start of a known stream counts too; unknown URLs do not.
        let clicks = || {
            http.requests()
                .iter()
                .filter(|r| r.url.contains("/json/url/"))
                .count()
        };
        svc.played_url("http://unknown.example/live".into(), 300);
        svc.played_url("http://a.example/s.mp3".into(), 301);
        let until = Instant::now() + Duration::from_secs(5);
        while clicks() < 2 {
            assert!(Instant::now() < until, "no second click");
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(clicks(), 2);
        svc.stop();
        // The lists are cached on disk: a second service offline still gets them.
        let offline = RadioService::start(None, None, None, Some(cache.clone()));
        let _ = wait(&offline, 1);
        offline.lists();
        let ev = wait(&offline, 2);
        assert!(ev
            .iter()
            .any(|e| matches!(e, RadioEvent::Countries(c) if c.len() == 1)));
        offline.search(1, SearchParams::default());
        let ev = wait(&offline, 1);
        assert!(matches!(
            ev.first(),
            Some(RadioEvent::Stations { result: Err(e), .. }) if e == "No connection"
        ));
        offline.stop();
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn favourites_export_as_extended_m3u() {
        let station = |name: &str, url: &str, resolved: &str| Station {
            uuid: name.to_lowercase(),
            name: name.into(),
            url: url.into(),
            url_resolved: resolved.into(),
            ..Station::default()
        };
        let favs = [
            station(
                "Night Ferry FM",
                "http://a.example/s",
                "http://a.example/s.mp3",
            ),
            station(" Kuzey Işıkları Radyo ", "https://b.example/live", ""),
            station("No URL", "", "  "),
            station("Two\nLines", "http://c.example/x", ""),
        ];
        assert_eq!(
            favorites_m3u8(&favs),
            "#EXTM3U\r\n\
             #EXTINF:-1,Night Ferry FM\r\nhttp://a.example/s.mp3\r\n\
             #EXTINF:-1,Kuzey Işıkları Radyo\r\nhttps://b.example/live\r\n\
             #EXTINF:-1,Two Lines\r\nhttp://c.example/x\r\n"
        );
        assert_eq!(favorites_m3u8(&[]), "#EXTM3U\r\n");
        // It reads back as the same stations.
        let back = crate::playlist::format::parse_m3u(&favorites_m3u8(&favs[..1]), None);
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].location, "http://a.example/s.mp3");
        assert_eq!(back[0].title.as_deref(), Some("Night Ferry FM"));
    }

    #[test]
    fn list_lines_round_trip() {
        let c = Country {
            name: "Côte\td'Ivoire".into(),
            code: "CI".into(),
            stationcount: 3,
        };
        let back = Country::from_line(&c.to_line()).expect("line");
        assert_eq!(back.name, "Côte d'Ivoire");
        assert_eq!((back.code.as_str(), back.stationcount), ("CI", 3));
        assert!(Tag::from_line("broken").is_none());
    }
}

//! Update check (README §16). At start-up, at most once a day and only with
//! `[general] check_updates = true`, a background thread asks GitHub for the
//! latest release; a newer one puts `Update available: v0.2.0` at the start
//! of the status bar's right part, and clicking it opens the release page.
//! Help › Check for updates… checks at once and answers in a message box.
//! The time of the last successful check and the release it found live in
//! `state.toml` `[update]`, so the notice survives restarts and a start-up
//! within 24 h does not ask again. Start-up failures are only logged.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use crate::build_info;
use crate::config::state::UpdateState;
use crate::integrations::update::{self, Release, UpdateError};
use crate::net::http::{Http, NetError};
use crate::sys::window::{self, MessageKind, Poster, WindowId};
use crate::sys::{dialogs, shell};
use crate::t;

/// Window message: a check finished ([`Updater::take`] the results).
pub const APP_UPDATE: u32 = 15;

type CheckResult = Result<Option<Release>, UpdateError>;

/// A finished check, for the window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Done {
    /// The status bar notice now (`None` = none).
    pub notice: Option<String>,
    /// What Help › Check for updates… tells the user, when it asked.
    pub report: Option<Report>,
}

/// The answer to Help › Check for updates….
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Report {
    UpToDate { current: String },
    Available { tag: String, url: String },
    Failed { reason: String },
}

impl Report {
    /// The message box text, in the interface language (§18).
    pub fn text(&self) -> String {
        match self {
            Report::UpToDate { current } => {
                t!("updater.up_to_date", version = bare(current))
            }
            Report::Available { tag, .. } => t!("updater.available", version = bare(tag)),
            Report::Failed { reason } => t!("updater.failed", reason = reason),
        }
    }

    /// Shows the message box; Yes on a new release opens its page. Modal: run
    /// it from a deferred task.
    pub fn show(&self, owner: WindowId) {
        let text = self.text();
        match self {
            Report::Available { url, .. } => {
                if dialogs::ask(Some(owner), t!("app.name"), &text) {
                    open_page(url);
                }
            }
            Report::UpToDate { .. } => {
                window::message_box(Some(owner), t!("app.name"), &text, MessageKind::Info);
            }
            Report::Failed { .. } => {
                window::message_box(Some(owner), t!("app.name"), &text, MessageKind::Warning);
            }
        }
    }
}

/// Opens a release page in the browser (failures are logged).
pub fn open_page(url: &str) {
    if let Err(e) = shell::open_url(url) {
        crate::log_error!("opening {url}: {e}");
    }
}

/// `Update available: v0.2.0` for a release tag, in the interface language
/// (§18): after a language change ask [`Updater::notice`] again.
pub fn notice_text(tag: &str) -> String {
    t!("updater.notice", version = bare(tag))
}

/// `0.2.0` from `v0.2.0` / `V0.2.0` / `0.2.0`.
fn bare(version: &str) -> &str {
    let v = version.trim();
    v.strip_prefix(['v', 'V']).unwrap_or(v)
}

/// Short reason for "Cannot check for updates: …" (network errors as the
/// network layer words them).
fn reason(e: &UpdateError) -> String {
    match e {
        UpdateError::Net(e) => e.to_string(),
        UpdateError::Status(status) => t!("updater.http_status", status = status),
        UpdateError::Parse(_) => t!("updater.invalid_response").to_owned(),
    }
}

fn report_for(result: &CheckResult, current: &str) -> Report {
    match result {
        Ok(None) => Report::UpToDate {
            current: current.to_owned(),
        },
        Ok(Some(r)) => Report::Available {
            tag: r.tag_name.clone(),
            url: r.html_url.clone(),
        },
        Err(e) => Report::Failed { reason: reason(e) },
    }
}

/// Runs checks on background threads and keeps `[update]` up to date.
pub struct Updater {
    http: Option<Arc<dyn Http>>,
    poster: Option<Poster>,
    tx: Sender<CheckResult>,
    rx: Receiver<CheckResult>,
    /// A wake-up is posted and not taken yet.
    posted: Arc<AtomicBool>,
    /// Checks started and not taken yet.
    running: usize,
    /// Help › Check for updates… waits for the next result.
    manual: bool,
    state: UpdateState,
    /// The running version (`build_info::VERSION`).
    current: String,
}

impl Updater {
    /// `state` is `[update]` from `state.toml`; without `http` every check fails
    /// with "no network client".
    pub fn new(http: Option<Arc<dyn Http>>, poster: Option<Poster>, state: UpdateState) -> Updater {
        Updater::with_version(http, poster, state, build_info::VERSION)
    }

    fn with_version(
        http: Option<Arc<dyn Http>>,
        poster: Option<Poster>,
        state: UpdateState,
        current: &str,
    ) -> Updater {
        let (tx, rx) = mpsc::channel();
        Updater {
            http,
            poster,
            tx,
            rx,
            posted: Arc::new(AtomicBool::new(false)),
            running: 0,
            manual: false,
            state,
            current: current.to_owned(),
        }
    }

    /// The start-up check: only with `check_updates` and at most once per
    /// 24 h (`now` is Unix seconds). True when a check was started.
    pub fn startup(&mut self, check_updates: bool, now: i64) -> bool {
        if !check_updates || !update::due(self.state.last_check, now) {
            return false;
        }
        self.running > 0 || self.spawn()
    }

    /// Help › Check for updates…: checks now (or waits for the check already
    /// running) and reports the result.
    pub fn check_now(&mut self) {
        self.manual = true;
        if self.running == 0 {
            self.spawn();
        }
    }

    /// Results that came in (call on [`APP_UPDATE`]); `now` is Unix seconds.
    pub fn take(&mut self, now: i64) -> Vec<Done> {
        self.posted.store(false, Ordering::Release);
        let mut out = Vec::new();
        while let Ok(result) = self.rx.try_recv() {
            self.running = self.running.saturating_sub(1);
            out.push(self.finish(result, now));
        }
        out
    }

    /// The status bar notice for the newest release known to be newer than
    /// this build.
    pub fn notice(&self) -> Option<String> {
        update::is_newer(&self.state.tag, &self.current).then(|| notice_text(&self.state.tag))
    }

    /// Where the notice leads: the release page (the releases list when unknown).
    pub fn page(&self) -> String {
        if self.state.url.trim().is_empty() {
            format!("https://github.com/{}/releases/latest", build_info::REPO)
        } else {
            self.state.url.trim().to_owned()
        }
    }

    /// `[update]` for `state.toml`.
    pub fn state(&self) -> &UpdateState {
        &self.state
    }

    /// Whether a check is running.
    pub fn busy(&self) -> bool {
        self.running > 0
    }

    fn finish(&mut self, result: CheckResult, now: i64) -> Done {
        match &result {
            Ok(found) => {
                // Only answers count as a check: failures are tried again next start.
                self.state.last_check = now;
                let (tag, url) = found
                    .as_ref()
                    .map(|r| (r.tag_name.clone(), r.html_url.clone()))
                    .unwrap_or_default();
                self.state.tag = tag;
                self.state.url = url;
            }
            Err(e) => crate::log_warn!("{e}"),
        }
        let report = std::mem::take(&mut self.manual).then(|| report_for(&result, &self.current));
        Done {
            notice: self.notice(),
            report,
        }
    }

    fn spawn(&mut self) -> bool {
        let tx = self.tx.clone();
        let poster = self.poster;
        let posted = Arc::clone(&self.posted);
        let Some(http) = self.http.clone() else {
            let missing = NetError::Other(crate::t!("net.no_client").to_owned());
            if tx.send(Err(UpdateError::Net(missing))).is_ok() {
                self.running += 1;
                wake(poster, &posted);
            }
            return true;
        };
        let current = self.current.clone();
        let spawned = std::thread::Builder::new()
            .name("lorem-update".into())
            .spawn(move || {
                let result = update::check(
                    http.as_ref(),
                    &build_info::user_agent(),
                    build_info::REPO,
                    &current,
                );
                if tx.send(result).is_ok() {
                    wake(poster, &posted);
                }
            });
        match spawned {
            Ok(_) => {
                self.running += 1;
                true
            }
            Err(e) => {
                crate::log_error!("update check: cannot start the thread: {e}");
                false
            }
        }
    }
}

/// Posts [`APP_UPDATE`] once until the results are taken.
fn wake(poster: Option<Poster>, posted: &AtomicBool) {
    if !posted.swap(true, Ordering::AcqRel) {
        if let Some(p) = poster {
            p.post(APP_UPDATE, 0, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::http::MockHttp;
    use std::time::{Duration, Instant};

    const API: &str = "https://api.github.com/repos/";
    const NOW: i64 = 1_765_000_000;
    const DAY: i64 = 24 * 60 * 60;

    fn release(tag: &str) -> String {
        format!(
            r#"{{"tag_name":"{tag}","html_url":"https://github.com/shadesofdeath/lorem/releases/tag/{tag}","name":"Lorem {tag}"}}"#
        )
    }

    fn updater(mock: &Arc<MockHttp>, state: UpdateState) -> Updater {
        let http: Arc<dyn Http> = mock.clone();
        Updater::with_version(Some(http), None, state, "0.1.0")
    }

    /// Waits (bounded) for the background check and takes its results.
    fn wait(u: &mut Updater, now: i64) -> Vec<Done> {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            let done = u.take(now);
            if !done.is_empty() {
                return done;
            }
            assert!(Instant::now() < until, "the check did not finish");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn startup_runs_at_most_once_a_day() {
        let mock = Arc::new(MockHttp::new());
        mock.on(API, 200, &release("v0.1.0"));
        let mut u = updater(&mock, UpdateState::default());
        assert!(!u.startup(false, NOW), "check_updates = false");
        assert_eq!(mock.request_count(), 0);

        assert!(u.startup(true, NOW));
        let done = wait(&mut u, NOW);
        assert_eq!(
            done,
            [Done {
                notice: None,
                report: None
            }]
        );
        assert_eq!(u.state().last_check, NOW);
        let reqs = mock.requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(
            reqs[0].url,
            "https://api.github.com/repos/shadesofdeath/lorem/releases/latest"
        );
        assert_eq!(reqs[0].timeout_ms, 10_000);
        let ua = reqs[0]
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
            .map(|(_, v)| v.clone());
        assert_eq!(ua, Some(build_info::user_agent()));

        // The next start within 24 h does not ask again.
        let mut again = updater(&mock, u.state().clone());
        assert!(!again.startup(true, NOW + DAY - 1));
        assert!(again.startup(true, NOW + DAY));
        wait(&mut again, NOW + DAY);
        assert_eq!(mock.request_count(), 2);
    }

    #[test]
    fn newer_release_shows_the_notice_and_is_remembered() {
        let mock = Arc::new(MockHttp::new());
        mock.on(API, 200, &release("v0.2.0"));
        let mut u = updater(&mock, UpdateState::default());
        assert_eq!(u.notice(), None);
        u.startup(true, NOW);
        let done = wait(&mut u, NOW);
        assert_eq!(
            done,
            [Done {
                notice: Some("Update available: v0.2.0".to_owned()),
                report: None
            }]
        );
        assert_eq!(
            u.page(),
            "https://github.com/shadesofdeath/lorem/releases/tag/v0.2.0"
        );
        let st = u.state().clone();
        assert_eq!((st.last_check, st.tag.as_str()), (NOW, "v0.2.0"));

        // The next start (within 24 h, no request) shows it again…
        let restarted = updater(&mock, st.clone());
        assert_eq!(
            restarted.notice().as_deref(),
            Some("Update available: v0.2.0")
        );
        // …unless this build is already that new.
        let http: Arc<dyn Http> = mock.clone();
        let upgraded = Updater::with_version(Some(http), None, st, "0.2.0");
        assert_eq!(upgraded.notice(), None);
        assert_eq!(mock.request_count(), 1);
    }

    #[test]
    fn equal_or_older_release_is_up_to_date() {
        for tag in ["v0.1.0", "0.0.9", "v0.1.0-beta.1"] {
            let mock = Arc::new(MockHttp::new());
            mock.on(API, 200, &release(tag));
            let stale = UpdateState {
                last_check: NOW - 2 * DAY,
                tag: "v0.1.5".to_owned(),
                url: "https://github.com/shadesofdeath/lorem/releases/tag/v0.1.5".to_owned(),
            };
            let mut u = updater(&mock, stale);
            assert!(u.notice().is_some());
            u.check_now();
            let done = wait(&mut u, NOW);
            assert_eq!(
                done,
                [Done {
                    notice: None,
                    report: Some(Report::UpToDate {
                        current: "0.1.0".to_owned()
                    })
                }],
                "{tag}"
            );
            assert_eq!(
                u.state(),
                &UpdateState {
                    last_check: NOW,
                    ..UpdateState::default()
                }
            );
        }
    }

    #[test]
    fn manual_check_reports_a_new_release() {
        let mock = Arc::new(MockHttp::new());
        mock.on(API, 200, &release("v0.2.0"));
        // Also when the start-up check would not be due.
        let recent = UpdateState {
            last_check: NOW - 60,
            ..UpdateState::default()
        };
        let mut u = updater(&mock, recent);
        assert!(!u.startup(true, NOW));
        u.check_now();
        assert!(u.busy());
        let done = wait(&mut u, NOW);
        assert!(!u.busy());
        let report = done[0].report.clone().expect("manual check reports");
        assert_eq!(
            report,
            Report::Available {
                tag: "v0.2.0".to_owned(),
                url: "https://github.com/shadesofdeath/lorem/releases/tag/v0.2.0".to_owned()
            }
        );
        assert_eq!(
            report.text(),
            "Lorem v0.2.0 is available.\n\nOpen the release page?"
        );
        assert_eq!(done[0].notice.as_deref(), Some("Update available: v0.2.0"));
    }

    #[test]
    fn failures_are_reported_and_not_remembered() {
        let mock = Arc::new(MockHttp::new());
        mock.on_error(API, NetError::Timeout);
        let old = UpdateState {
            last_check: NOW - 2 * DAY,
            tag: "v0.2.0".to_owned(),
            url: "https://github.com/shadesofdeath/lorem/releases/tag/v0.2.0".to_owned(),
        };
        let mut u = updater(&mock, old.clone());

        // Start-up: nothing to report, the old notice stays, the time is not stamped.
        assert!(u.startup(true, NOW));
        let done = wait(&mut u, NOW);
        assert_eq!(
            done,
            [Done {
                notice: Some("Update available: v0.2.0".to_owned()),
                report: None
            }]
        );
        assert_eq!(u.state(), &old);

        // Manual: the reason is shown.
        u.check_now();
        let done = wait(&mut u, NOW);
        let report = done[0].report.clone().expect("manual check reports");
        assert_eq!(report.text(), "Cannot check for updates: request timed out");
    }

    #[test]
    fn failure_reasons() {
        let cases = [
            (
                UpdateError::Net(NetError::Connect("no route".into())),
                "connection failed: no route",
            ),
            (UpdateError::Status(403), "GitHub answered HTTP 403"),
            (
                UpdateError::Parse("missing tag_name".into()),
                "invalid response from GitHub",
            ),
        ];
        for (e, want) in cases {
            assert_eq!(
                report_for(&Err(e), "0.1.0"),
                Report::Failed {
                    reason: want.to_owned()
                }
            );
        }
        // HTTP errors from GitHub end the same way.
        let mock = Arc::new(MockHttp::new());
        mock.on(API, 503, "busy");
        let mut u = updater(&mock, UpdateState::default());
        u.check_now();
        let done = wait(&mut u, NOW);
        assert_eq!(
            done[0].report.as_ref().map(Report::text).as_deref(),
            Some("Cannot check for updates: GitHub answered HTTP 503")
        );
        assert_eq!(u.state().last_check, 0);
    }

    #[test]
    fn without_a_network_client_checks_fail() {
        let mut u = Updater::with_version(None, None, UpdateState::default(), "0.1.0");
        u.check_now();
        let done = u.take(NOW);
        assert_eq!(
            done[0].report.as_ref().map(Report::text).as_deref(),
            Some("Cannot check for updates: no network client")
        );
    }

    #[test]
    fn texts() {
        assert_eq!(notice_text("v0.2.0"), "Update available: v0.2.0");
        assert_eq!(notice_text("0.2.0"), "Update available: v0.2.0");
        assert_eq!(
            notice_text(" V1.0.0-rc.1 "),
            "Update available: v1.0.0-rc.1"
        );
        let up = Report::UpToDate {
            current: "0.1.0".to_owned(),
        };
        assert_eq!(up.text(), "Lorem v0.1.0 is up to date.");
        // Without a known page the notice leads to the releases list.
        let u = Updater::with_version(None, None, UpdateState::default(), "0.1.0");
        assert_eq!(
            u.page(),
            "https://github.com/shadesofdeath/lorem/releases/latest"
        );
    }
}

//! Window-layer side of scrobbling (§16): starts the scrobbler thread, passes
//! it the controller's play events and the settings, answers its events and
//! runs Preferences › Integrations (Last.fm Connect / I have authorized /
//! Disconnect, ListenBrainz Validate, OK / Apply).

use super::Gui;
use crate::app::dialogs::prefs_integrations::{
    IntegrationAction, LastFmStatus, LbStatus, Status, Values,
};
use crate::app::scrobbler::{lastfm_credentials, Config, Scrobbler, ScrobblerEvent, Service};
use crate::integrations::scrobble::ScrobbleEvent;
use crate::sys::{shell, window};
use std::path::PathBuf;
use std::time::Duration;

/// How long exit waits for the thread to store what it was given.
const EXIT_WAIT: Duration = Duration::from_millis(1500);

/// Scrobbling state of the window.
#[derive(Default)]
pub(super) struct Integrations {
    /// The scrobbler thread (normal runs only).
    thread: Option<Scrobbler>,
    lastfm: LastFmStatus,
    /// Last.fm request token waiting for "I have authorized".
    token: Option<String>,
    lb: LbStatus,
    /// The ListenBrainz token `lb` is about.
    lb_token: String,
}

impl Gui {
    /// Sets the integrations up from the settings and, with the library
    /// database (normal runs), starts the scrobbler thread, which first sends
    /// what is left in the queue.
    pub(super) fn init_integrations(&mut self, db: Option<PathBuf>) {
        let s = &self.settings;
        self.integrations.lastfm = if s.lastfm.session_key.trim().is_empty() {
            LastFmStatus::NotConnected
        } else {
            LastFmStatus::Connected(self.state.lastfm.user.clone())
        };
        self.integrations.lb_token = s.listenbrainz.token.trim().to_string();
        if let Some(db) = db {
            self.integrations.thread = Some(Scrobbler::start(
                Some(self.main.poster()),
                Some(db),
                self.http.clone(),
                Config::from_settings(s),
            ));
        }
    }

    /// Exit: lets the thread store the scrobbles it was given (bounded wait;
    /// a request in progress is not waited for longer).
    pub(super) fn end_integrations(&mut self) {
        if let Some(t) = self.integrations.thread.take() {
            t.finish(EXIT_WAIT);
        }
    }

    /// Play events of the controller.
    pub(super) fn forward_scrobbles(&mut self, events: Vec<ScrobbleEvent>) {
        if let Some(t) = &self.integrations.thread {
            for e in events {
                t.listen(e);
            }
        }
    }

    /// `APP_SCROBBLE`: answers of the scrobbler thread.
    pub(super) fn scrobbler_events(&mut self) {
        let events = match &self.integrations.thread {
            Some(t) => t.take(),
            None => return,
        };
        for e in events {
            match e {
                ScrobblerEvent::AuthUrl { token, url } => {
                    self.integrations.token = Some(token);
                    self.integrations.lastfm = LastFmStatus::Authorizing;
                    window::defer(Box::new(move || {
                        if let Err(e) = shell::open_url(&url) {
                            crate::log_error!("opening the Last.fm page: {e}");
                        }
                        None
                    }));
                }
                ScrobblerEvent::Connected { session_key, user } => {
                    self.integrations.token = None;
                    self.settings.lastfm.session_key = session_key;
                    self.save_settings_now();
                    self.set_lastfm_user(&user);
                    self.integrations.lastfm = LastFmStatus::Connected(user.clone());
                    self.reconfigure_scrobbler();
                    self.ctl.message(if user.is_empty() {
                        crate::t!("scrobble.connected").to_string()
                    } else {
                        crate::t!("scrobble.connected_as", user = user)
                    });
                }
                ScrobblerEvent::ConnectFailed {
                    message,
                    not_approved,
                } => {
                    self.integrations.lastfm = if not_approved {
                        LastFmStatus::Failed(crate::t!("scrobble.not_authorized").into(), true)
                    } else {
                        self.integrations.token = None;
                        LastFmStatus::Failed(
                            crate::t!("scrobble.connect_failed", message = message),
                            false,
                        )
                    };
                }
                ScrobblerEvent::Validated { token, result } => {
                    self.integrations.lb_token = token;
                    self.integrations.lb = match result {
                        Ok(Some(user)) => LbStatus::Valid(user),
                        Ok(None) => LbStatus::Invalid,
                        Err(e) => LbStatus::Failed(crate::t!("scrobble.check_failed", error = e)),
                    };
                }
                ScrobblerEvent::Rejected { service, message } => {
                    match service {
                        Service::LastFm => self.integrations.lastfm = LastFmStatus::Rejected,
                        Service::ListenBrainz => {
                            self.integrations.lb = LbStatus::Rejected;
                            self.integrations.lb_token =
                                self.settings.listenbrainz.token.trim().to_string();
                        }
                    }
                    self.ctl.message(crate::t!(
                        "scrobble.rejected",
                        message = message,
                        service = service.name()
                    ));
                }
            }
        }
        self.push_integrations();
    }

    /// Preferences opened: the Integrations page's settings and status.
    pub(super) fn init_prefs_integrations(&mut self) {
        let values = self.integration_values();
        let status = self.integration_status();
        if let Some(p) = &mut self.prefs {
            p.set_integrations(values, status);
        }
    }

    /// Preferences › Integrations asked for something.
    pub(super) fn integrations_action(&mut self, a: IntegrationAction) {
        let offline = crate::t!("scrobble.offline").to_string();
        match a {
            IntegrationAction::Save(v) => self.save_integrations(v),
            IntegrationAction::Connect => {
                self.integrations.token = None;
                self.integrations.lastfm = match &self.integrations.thread {
                    Some(t) => {
                        t.connect();
                        LastFmStatus::Requesting
                    }
                    None => LastFmStatus::Failed(offline, false),
                };
            }
            IntegrationAction::Authorized => {
                self.integrations.lastfm =
                    match (&self.integrations.thread, self.integrations.token.clone()) {
                        (Some(t), Some(token)) => {
                            t.authorize(token);
                            LastFmStatus::Checking
                        }
                        _ => LastFmStatus::NotConnected,
                    };
            }
            IntegrationAction::Disconnect => {
                self.integrations.token = None;
                self.integrations.lastfm = LastFmStatus::NotConnected;
                self.settings.lastfm.session_key.clear();
                self.save_settings_now();
                self.set_lastfm_user("");
                self.reconfigure_scrobbler();
            }
            IntegrationAction::Validate(token) => {
                self.integrations.lb = match &self.integrations.thread {
                    Some(t) => {
                        t.validate(token.clone());
                        LbStatus::Checking
                    }
                    None => LbStatus::Failed(offline),
                };
                self.integrations.lb_token = token;
            }
        }
        self.push_integrations();
    }

    /// OK / Apply on the Integrations page.
    fn save_integrations(&mut self, v: Values) {
        let s = &mut self.settings;
        s.lastfm.enabled = v.lastfm_enabled;
        s.listenbrainz.enabled = v.lb_enabled;
        s.listenbrainz.token = v.lb_token.trim().to_string();
        s.discord.enabled = v.discord_enabled;
        s.discord.client_id = v.discord_client_id.trim().to_string();
        if self.integrations.lb == LbStatus::Rejected
            && self.integrations.lb_token != self.settings.listenbrainz.token
        {
            self.integrations.lb = LbStatus::Unknown;
        }
        self.save_settings_now();
        self.reconfigure_scrobbler();
    }

    /// Keeps the Last.fm account name in `state.toml` (written at once).
    fn set_lastfm_user(&mut self, user: &str) {
        if self.state.lastfm.user == user {
            return;
        }
        self.state.lastfm.user = user.to_string();
        if let Some(paths) = &self.paths {
            if let Err(e) = self.state.save(&paths.state_file()) {
                crate::log_error!("saving state: {e}");
            }
        }
    }

    /// `[lastfm]` / `[listenbrainz]` changed outside the Integrations page
    /// (`config.toml` edited): the scrobbler, the connection status and an
    /// open Preferences window follow.
    pub(super) fn integrations_reloaded(&mut self) {
        let connected = !self.settings.lastfm.session_key.trim().is_empty();
        match (&self.integrations.lastfm, connected) {
            (LastFmStatus::Connected(_), false) => {
                self.integrations.lastfm = LastFmStatus::NotConnected;
            }
            (LastFmStatus::NotConnected, true) => {
                self.integrations.lastfm = LastFmStatus::Connected(self.state.lastfm.user.clone());
            }
            _ => {}
        }
        let token = self.settings.listenbrainz.token.trim().to_string();
        if token != self.integrations.lb_token {
            self.integrations.lb_token = token;
            self.integrations.lb = LbStatus::Unknown;
        }
        self.reconfigure_scrobbler();
        self.push_integrations();
    }

    fn reconfigure_scrobbler(&self) {
        if let Some(t) = &self.integrations.thread {
            t.configure(Config::from_settings(&self.settings));
        }
    }

    fn integration_values(&self) -> Values {
        let s = &self.settings;
        Values {
            lastfm_enabled: s.lastfm.enabled,
            lb_enabled: s.listenbrainz.enabled,
            lb_token: s.listenbrainz.token.clone(),
            discord_enabled: s.discord.enabled,
            discord_client_id: s.discord.client_id.clone(),
        }
    }

    fn integration_status(&self) -> Status {
        let lf = &self.settings.lastfm;
        Status {
            has_key: lastfm_credentials(&lf.api_key, &lf.api_secret).is_some(),
            lastfm: self.integrations.lastfm.clone(),
            lb: self.integrations.lb.clone(),
            lb_token: self.integrations.lb_token.clone(),
        }
    }

    /// Shows the status on an open Preferences window (the event handlers
    /// apply the controller's effects, e.g. a status bar message, afterwards).
    fn push_integrations(&mut self) {
        let status = self.integration_status();
        if let Some(p) = &mut self.prefs {
            p.set_integration_status(status);
        }
    }
}

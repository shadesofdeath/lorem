//! `state.toml`: window placement, splitter positions, view toggles and the
//! resume point (README §8.1 "Kaldığı yerden devam"). Written by the app;
//! anything unreadable falls back to the defaults.

use super::file;
use super::settings::config_enum;
use crate::geom::Rect;
use serde::{Deserialize, Serialize};
use std::io;
use std::path::Path;

/// DPI of a 100 % display; the default [`WindowState::dpi`].
pub const BASE_DPI: u32 = 96;

/// Everything in `state.toml`. Read with [`State::load`], write with
/// [`State::save`] (at exit and every 30 s, README §8.1).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct State {
    pub window: WindowState,
    pub layout: LayoutState,
    pub view: ViewState,
    pub resume: ResumeState,
    /// `[lyrics_window]`: layout A's Lyrics window (§7.7), restored rect.
    pub lyrics_window: WindowState,
    /// `[update]`: the update check (README §16).
    pub update: UpdateState,
    /// `[lastfm]`: the connected Last.fm account (§16); left out while empty.
    #[serde(skip_serializing_if = "LastFmState::is_empty")]
    pub lastfm: LastFmState,
}

/// `[update]`: when GitHub was last asked for the latest release, and the
/// newest release seen that was newer than the build that saw it (shown again
/// at start-up until this build is at least that new).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UpdateState {
    /// Unix time (s) of the last successful check; 0 = never.
    pub last_check: i64,
    /// `tag_name` of that release (`v0.2.0`); empty when none is known.
    pub tag: String,
    /// Its release page.
    pub url: String,
}

/// `[lastfm]`: the name of the connected Last.fm account, shown in Preferences
/// as "Connected as <user>" (the session key is in `config.toml`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LastFmState {
    #[serde(skip_serializing_if = "String::is_empty")]
    pub user: String,
}

impl LastFmState {
    fn is_empty(&self) -> bool {
        self.user.is_empty()
    }
}

/// `[window]`: the restored (not maximized) window rect in physical pixels,
/// as saved at `dpi`. Unset values are left out of the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowState {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub w: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub h: Option<i32>,
    pub maximized: bool,
    /// DPI the rect was saved at; scale the rect when the window opens on a
    /// monitor with another DPI. Never 0 after [`State::load`].
    pub dpi: u32,
}

impl Default for WindowState {
    fn default() -> WindowState {
        WindowState {
            x: None,
            y: None,
            w: None,
            h: None,
            maximized: false,
            dpi: BASE_DPI,
        }
    }
}

impl WindowState {
    /// The saved rect when all four values are set and the size is positive.
    pub fn rect(&self) -> Option<Rect> {
        match (self.x, self.y, self.w, self.h) {
            (Some(x), Some(y), Some(w), Some(h)) if w > 0 && h > 0 => Some(Rect::new(x, y, w, h)),
            _ => None,
        }
    }

    /// Stores the restored window rect (physical pixels) and the DPI it was
    /// measured at.
    pub fn set_rect(&mut self, rect: Rect, dpi: u32) {
        self.x = Some(rect.x);
        self.y = Some(rect.y);
        self.w = Some(rect.w);
        self.h = Some(rect.h);
        self.dpi = dpi;
    }
}

/// `[layout]`: splitter positions in 96-DPI units; `None` = the layout's
/// default. Unset values are left out of the file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutState {
    /// Layout A: side panel width.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub side_w: Option<i32>,
    /// Layout A: album art height.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub art_h: Option<i32>,
    /// Layout B: library tree width.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lib_w: Option<i32>,
    /// Layout B: right panel width.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub right_w: Option<i32>,
    /// Layout B: album art height in the right panel.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub art_b_h: Option<i32>,
}

/// `[view]`: View menu toggles.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewState {
    pub status_bar: bool,
    pub always_on_top: bool,
    /// Layout A: the Lyrics window is open.
    pub lyrics_visible: bool,
    /// Layout B: the lyrics panel under the album art is shown.
    pub lyrics_panel: bool,
}

impl Default for ViewState {
    fn default() -> ViewState {
        ViewState {
            status_bar: true,
            always_on_top: false,
            lyrics_visible: false,
            lyrics_panel: true,
        }
    }
}

config_enum! {
    /// `resume.status`: what the player was doing when the state was saved.
    pub enum ResumeStatus {
        Playing = "playing",
        Paused = "paused",
        #[default]
        Stopped = "stopped",
    }
}

/// `[resume]`: the track to reopen, paused, on startup (README §8.1).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResumeState {
    /// Index of the playlist that was playing.
    pub playlist: usize,
    /// Item index in that playlist; may be stale, so check it against `path`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub item: Option<usize>,
    /// Path (or URL) of the track; empty = nothing to resume.
    pub path: String,
    /// Subsong (CUE track) number; 0 for a whole file.
    pub subsong: u32,
    pub position_ms: u64,
    pub status: ResumeStatus,
}

/// First line of a saved `state.toml`.
const HEADER: &str = "# Lorem window and playback state, written automatically.\n\n";

impl State {
    /// Reads `state.toml`; never fails. A missing or corrupt file gives the
    /// defaults; a value of the wrong type or range takes its default alone.
    pub fn load(path: &Path) -> State {
        let Some(mut doc) = file::read(path)
            .ok()
            .flatten()
            .and_then(|b| file::parse(&b))
        else {
            return State::default();
        };
        file::drop_invalid::<State>(&mut doc, |_, _, _| {});
        let mut state = State::deserialize(toml::Value::Table(doc)).unwrap_or_default();
        if state.window.dpi == 0 {
            state.window.dpi = BASE_DPI;
        }
        state
    }

    /// Writes the state atomically (`state.toml.tmp` then a rename); creates
    /// the folder when missing.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let body = toml::to_string(self).map_err(io::Error::other)?;
        file::write_atomic(path, &format!("{HEADER}{body}"))
    }

    /// There is a track to reopen: a path, and it was playing or paused.
    pub fn has_resume(&self) -> bool {
        !self.resume.path.is_empty() && self.resume.status != ResumeStatus::Stopped
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::file::TempDir;

    fn sample() -> State {
        let mut s = State::default();
        s.window.set_rect(Rect::new(-8, 20, 1280, 800), 168);
        s.window.maximized = true;
        s.layout = LayoutState {
            side_w: Some(240),
            art_h: Some(200),
            lib_w: None,
            right_w: Some(300),
            art_b_h: Some(320),
        };
        s.view = ViewState {
            status_bar: false,
            always_on_top: true,
            lyrics_visible: true,
            lyrics_panel: false,
        };
        s.resume = ResumeState {
            playlist: 2,
            item: Some(17),
            path: r"C:\Müzik\Harbour Lights.flac".to_owned(),
            subsong: 3,
            position_ms: 83_000,
            status: ResumeStatus::Paused,
        };
        s.update = UpdateState {
            last_check: 1_765_000_000,
            tag: "v0.2.0".to_owned(),
            url: "https://github.com/shadesofdeath/lorem/releases/tag/v0.2.0".to_owned(),
        };
        s.lastfm.user = "test-user".to_owned();
        s
    }

    #[test]
    fn round_trip() {
        let dir = TempDir::new("state-round-trip");
        let path = dir.path("state.toml");
        let s = sample();
        s.save(&path).expect("save");
        assert!(!dir.path("state.toml.tmp").exists());
        assert_eq!(State::load(&path), s);

        // Unset values are left out and read back as unset.
        State::default().save(&path).expect("save");
        let text = std::fs::read_to_string(&path).expect("read");
        let doc: toml::Table = toml::from_str(&text).expect("TOML");
        assert!(doc["window"].get("x").is_none());
        assert!(doc["layout"].as_table().is_some_and(|t| t.is_empty()));
        assert!(doc["resume"].get("item").is_none());
        assert_eq!(doc["resume"]["status"].as_str(), Some("stopped"));
        assert_eq!(doc["view"]["status_bar"].as_bool(), Some(true));
        assert_eq!(doc["update"]["last_check"].as_integer(), Some(0));
        assert!(doc.get("lastfm").is_none());
        assert_eq!(State::load(&path), State::default());
    }

    #[test]
    fn update_section_falls_back_alone() {
        let dir = TempDir::new("state-update");
        let path = dir.path("state.toml");
        std::fs::write(
            &path,
            "[update]\nlast_check = \"yesterday\"\ntag = \"v0.3.0\"\nurl = 5\n",
        )
        .expect("write");
        let s = State::load(&path);
        assert_eq!(
            s.update,
            UpdateState {
                last_check: 0,
                tag: "v0.3.0".to_owned(),
                url: String::new(),
            }
        );
        // Files written before the section existed read as "never checked".
        std::fs::write(&path, "[view]\nstatus_bar = false\n").expect("write");
        assert_eq!(State::load(&path).update, UpdateState::default());
    }

    #[test]
    fn missing_or_corrupt_gives_defaults() {
        let dir = TempDir::new("state-corrupt");
        let path = dir.path("state.toml");
        assert_eq!(State::load(&path), State::default());
        std::fs::write(&path, "[window\nx = ").expect("write");
        assert_eq!(State::load(&path), State::default());
        std::fs::write(&path, b"\xFF\xFE\x00").expect("write");
        assert_eq!(State::load(&path), State::default());
        assert!(
            path.exists(),
            "a corrupt state file is simply overwritten later"
        );
    }

    #[test]
    fn invalid_values_fall_back_one_by_one() {
        let dir = TempDir::new("state-invalid");
        let path = dir.path("state.toml");
        std::fs::write(
            &path,
            "window = 3\n[layout]\nside_w = 250\nart_h = \"tall\"\n\
             [view]\nstatus_bar = false\nlyrics_visible = 1\n\
             [resume]\nplaylist = 1\nitem = -1\npath = 'C:\\a.flac'\nposition_ms = -5\n\
             status = \"Playing\"\nextra = true\n",
        )
        .expect("write");
        let s = State::load(&path);
        assert_eq!(s.window, WindowState::default());
        assert_eq!((s.layout.side_w, s.layout.art_h), (Some(250), None));
        assert_eq!(
            s.view,
            ViewState {
                status_bar: false,
                ..ViewState::default()
            }
        );
        assert_eq!(
            s.resume,
            ResumeState {
                playlist: 1,
                item: None,
                path: r"C:\a.flac".to_owned(),
                subsong: 0,
                position_ms: 0,
                status: ResumeStatus::Playing,
            }
        );

        std::fs::write(&path, "[window]\nx = 1\ny = 2\nw = 3\nh = 4\ndpi = 0\n").expect("write");
        let s = State::load(&path);
        assert_eq!(s.window.dpi, BASE_DPI);
        assert_eq!(s.window.rect(), Some(Rect::new(1, 2, 3, 4)));
    }

    #[test]
    fn rect_needs_all_values() {
        let mut w = WindowState::default();
        assert_eq!(w.rect(), None);
        w.x = Some(0);
        w.y = Some(0);
        w.w = Some(800);
        assert_eq!(w.rect(), None);
        w.h = Some(0);
        assert_eq!(w.rect(), None);
        w.h = Some(469);
        assert_eq!(w.rect(), Some(Rect::new(0, 0, 800, 469)));
    }

    #[test]
    fn has_resume_needs_a_path_and_a_running_status() {
        let mut s = sample();
        assert!(s.has_resume());
        s.resume.status = ResumeStatus::Playing;
        assert!(s.has_resume());
        s.resume.status = ResumeStatus::Stopped;
        assert!(!s.has_resume());
        s.resume.status = ResumeStatus::Paused;
        s.resume.path.clear();
        assert!(!s.has_resume());
        assert!(!State::default().has_resume());
        assert_eq!(ResumeStatus::parse("paused"), Some(ResumeStatus::Paused));
        assert_eq!(ResumeStatus::default().as_str(), "stopped");
    }
}

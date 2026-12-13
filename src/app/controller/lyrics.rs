//! Lyrics panel (§13.4) on the controller side: which track's lyrics are shown,
//! lookups for the window to hand to the lyrics thread, the active line
//! following playback, wheel, click-to-seek and the panel menu's commands.
//!
//! The panel follows the art panel's track: the playing track, else the focused
//! one. Its lyrics are looked up whether the panel is visible or not (the
//! Library › Lyrics commands use them); LRCLIB is asked only for the playing
//! track (§13.2).

use super::Controller;
use crate::app::model::PlayStatus;
use crate::geom::Rect;
use crate::lyrics::resolve::{Outcome, Query, Resolution};
use crate::ui::lyrics::{Content, FontSize, LyricsPanel, OFFSET_STEP_MS};
use crate::ui::state::LayoutKind;

/// Next line / word boundary of synced lyrics.
pub const TIMER_LYRICS: usize = 9;
/// Prefetch the next track's lyrics this long before the end (§13.2).
pub const PREFETCH_MS: u64 = 10_000;
/// Largest user offset (either way).
pub const MAX_OFFSET_MS: i32 = 60_000;

/// Work for the lyrics thread, carried out by the window.
#[derive(Clone, Debug, PartialEq)]
pub enum LyricsJob {
    /// Look up the shown track. `online`: LRCLIB may be asked (the playing
    /// track); `refresh`: not answered from the cache (Reload).
    Show {
        seq: u64,
        query: Query,
        online: bool,
        refresh: bool,
    },
    /// The next track ahead of time (§13.2): its LRCLIB answer lands in the cache.
    Prefetch { query: Query },
    /// Store the user offset of `key` (0 removes it).
    Offset { key: String, offset_ms: i32 },
}

/// Lookup state kept between events.
#[derive(Clone, Debug, Default)]
pub struct LyricsTrack {
    pub seq: u64,
    /// Query of the shown track (`None`: nothing shown).
    pub query: Option<Query>,
    /// The running / last lookup could ask LRCLIB.
    online: bool,
    /// Track whose follow-up was prefetched (once per playing track).
    prefetched: Option<(u32, u64)>,
    /// Clock time the boundary timer fires (`None`: not running).
    deadline: Option<u64>,
    /// The next [`Controller::lyrics_timer`] call sets the timer even when the
    /// deadline looks unchanged (the lyrics, offset or view changed).
    force: bool,
    /// Wheel remainder (device px × 120).
    wheel_rest: i32,
}

impl Controller {
    /// Where the lyrics are drawn: layout B's panel, or layout A's Lyrics window
    /// ([`Controller::lyrics_window`], in that window's client pixels).
    pub fn lyrics_view(&self) -> Option<Rect> {
        let r = match self.u.layout {
            LayoutKind::Advanced => self
                .f
                .b
                .as_ref()
                .filter(|_| self.u.b.lyrics_visible)
                .map(|b| b.lyrics_text),
            LayoutKind::Classic => self.lyrics_window,
        }?;
        (r.w > 0 && r.h > 0).then_some(r)
    }

    /// The track whose lyrics the panel shows, with its query and whether LRCLIB
    /// may be asked for it.
    fn lyrics_wanted(&self) -> Option<(u32, Query, bool)> {
        let id = crate::ui::snapshot::art_track(&self.m)?;
        let t = self.m.track(id)?;
        if t.is_stream() {
            return None;
        }
        let playing = self.m.status != PlayStatus::Stopped
            && self.m.now.as_ref().is_some_and(|n| n.track == id);
        Some((id, Query::from_track(t), playing))
    }

    /// Starts a lookup when the shown track changed (called after every event).
    pub fn sync_lyrics(&mut self) {
        match self.lyrics_wanted() {
            None => {
                if self.lyr.query.take().is_some() || self.u.lyrics.content != Content::Empty {
                    self.u.lyrics.start(0, String::new());
                    self.lyrics_dirty(true);
                }
            }
            Some((track, query, online)) => {
                let same = self.u.lyrics.track == track && self.lyr.query.as_ref() == Some(&query);
                if !same {
                    self.u.lyrics.start(track, query.key());
                    self.lyrics_lookup(query, online, false);
                    self.lyrics_dirty(true);
                } else if online
                    && !self.lyr.online
                    && !self.u.lyrics.synced()
                    && self.u.lyrics.content != Content::Instrumental
                {
                    // It started playing: LRCLIB may have synced lyrics. The panel
                    // keeps what it shows until the answer comes.
                    self.lyrics_lookup(query, true, false);
                }
            }
        }
        self.lyrics_prefetch();
        self.lyrics_tick();
    }

    fn lyrics_lookup(&mut self, query: Query, online: bool, refresh: bool) {
        self.lyr.seq += 1;
        self.lyr.online = online;
        self.lyr.query = Some(query.clone());
        self.fx.lyrics.push(LyricsJob::Show {
            seq: self.lyr.seq,
            query,
            online,
            refresh,
        });
    }

    /// The lyrics thread answered lookup `seq`.
    pub fn lyrics_shown(&mut self, seq: u64, key: &str, res: &Resolution, offset_ms: i32) {
        if seq != self.lyr.seq || key != self.u.lyrics.key {
            return;
        }
        if let Some(e) = &res.error {
            crate::log_error!("lyrics: {e}");
        }
        let keep_plain = matches!(res.outcome, Outcome::NotFound)
            && self.u.lyrics.content == Content::Text
            && !self.u.lyrics.lyrics.synced;
        if !keep_plain {
            self.u
                .lyrics
                .show(&res.outcome, res.outcome.label(), offset_ms);
        }
        self.lyrics_deadline_reset();
        self.lyrics_dirty(true);
        self.lyrics_tick();
    }

    /// A search result was stored for `key`: shown if that track is still shown.
    pub fn lyrics_remembered(&mut self, key: &str, outcome: &Outcome) {
        if key != self.u.lyrics.key || self.u.lyrics.track == 0 {
            return;
        }
        let offset = self.u.lyrics.offset_ms;
        self.u.lyrics.show(outcome, outcome.label(), offset);
        self.lyr.seq += 1; // a lookup still running is outdated now
        self.lyrics_deadline_reset();
        self.lyrics_dirty(true);
        self.lyrics_tick();
    }

    /// Edit lyrics › Save: the edited text is shown at once (`source` / `path`:
    /// where it was written; an empty text shows "No lyrics").
    pub fn lyrics_edited(
        &mut self,
        key: &str,
        text: &str,
        source: crate::lyrics::resolve::Source,
        path: Option<std::path::PathBuf>,
    ) {
        use crate::lyrics::resolve::Found;
        let outcome = if text.trim().is_empty() {
            Outcome::NotFound
        } else {
            let lyrics = crate::lyrics::lrc::parse(text);
            Outcome::Found(Found {
                source,
                synced: lyrics.synced,
                lyrics,
                text: text.to_string(),
                path,
            })
        };
        self.lyrics_remembered(key, &outcome);
    }

    /// Prefetches the next track's lyrics 10 s before the playing one ends.
    fn lyrics_prefetch(&mut self) {
        if !self.lyrics_prefetch_on || self.m.status != PlayStatus::Playing {
            return;
        }
        let Some(n) = self.m.now.as_ref() else {
            return;
        };
        if n.duration_ms == 0 || n.position_ms + PREFETCH_MS < n.duration_ms {
            return;
        }
        let mark = (n.track, self.player.serial());
        if self.lyr.prefetched == Some(mark) {
            return;
        }
        self.lyr.prefetched = Some(mark);
        // The follow-up the player prepared for gapless playback.
        let Some(t) = self.player.next_track().and_then(|id| self.m.track(id)) else {
            return;
        };
        if t.is_stream() {
            return;
        }
        self.fx.lyrics.push(LyricsJob::Prefetch {
            query: Query::from_track(t),
        });
    }

    /// Follows the playback position: active line, scrolling, and the timer for
    /// the next line / word change.
    pub(super) fn lyrics_tick(&mut self) {
        let Some(view) = self.lyrics_view() else {
            self.lyrics_timer(None);
            return;
        };
        if !self.u.lyrics.synced() {
            self.lyrics_timer(None);
            return;
        }
        let now = (self.clock)();
        if self.player.tick(&mut self.m, now) {
            self.dirty(self.f.toolbar.seek);
            self.dirty_status();
        }
        let track = self.u.lyrics.track;
        let pos = self
            .m
            .now
            .as_ref()
            .filter(|n| n.track == track && self.m.status != PlayStatus::Stopped)
            .map(|n| n.position_ms);
        let changed = match pos {
            Some(p) => self.u.lyrics.update(p, now, view.h, self.u.scale),
            None => {
                let was = (self.u.lyrics.active, self.u.lyrics.word);
                self.u.lyrics.active = None;
                self.u.lyrics.word = None;
                was != (None, None)
            }
        };
        if changed {
            self.lyrics_dirty(false);
        }
        let next = match (pos, self.m.status) {
            (Some(p), PlayStatus::Playing) => self.u.lyrics.next_change_ms(p).map(|d| {
                let speed = f64::from(self.m.speed.max(0.25));
                (d as f64 / speed).ceil() as u64 + 5
            }),
            _ => None,
        };
        // A wheel scroll's hold ends without a line change: come back then.
        let hold = self.u.lyrics.hold_until;
        let next = match (next, hold > now && pos.is_some()) {
            (Some(d), true) => Some(d.min(hold - now + 5)),
            (None, true) => Some(hold - now + 5),
            (d, false) => d,
        };
        self.lyrics_timer(next.map(|d| now + d));
    }

    fn lyrics_deadline_reset(&mut self) {
        self.lyr.force = true;
    }

    /// Arms the boundary timer for clock time `at` (`None` stops it); a timer
    /// already due within 5 ms of it is left alone.
    fn lyrics_timer(&mut self, at: Option<u64>) {
        let now = (self.clock)();
        let force = std::mem::take(&mut self.lyr.force);
        match (at, self.lyr.deadline) {
            (None, None) if !force => {}
            (None, _) => {
                self.lyr.deadline = None;
                self.fx.timers.push((TIMER_LYRICS, None));
            }
            (Some(a), Some(d)) if !force && a.abs_diff(d) <= 5 && d > now => {}
            (Some(a), _) => {
                self.lyr.deadline = Some(a);
                let ms = a.saturating_sub(now).clamp(10, 600_000) as u32;
                self.fx.timers.push((TIMER_LYRICS, Some(ms)));
            }
        }
    }

    /// TIMER_LYRICS fired.
    pub(super) fn lyrics_timer_fired(&mut self) {
        self.lyr.deadline = None;
        self.fx.timers.push((TIMER_LYRICS, None));
        self.lyrics_tick();
    }

    /// Repaints the panel (`header`: also the header with the source label).
    fn lyrics_dirty(&mut self, header: bool) {
        match self.u.layout {
            LayoutKind::Advanced => {
                if let Some(b) = self.f.b.as_ref().filter(|_| self.u.b.lyrics_visible) {
                    let r = if header {
                        b.lyrics_header.union(&b.lyrics)
                    } else {
                        b.lyrics
                    };
                    self.dirty(r);
                }
            }
            LayoutKind::Classic => self.fx.lyrics_window = true,
        }
    }

    /// Wheel over the panel.
    pub fn lyrics_wheel(&mut self, delta: i32) {
        let Some(view) = self.lyrics_view() else {
            return;
        };
        let lines = if self.wheel_lines == u32::MAX {
            3
        } else {
            self.wheel_lines.min(20) as i32
        };
        let row = LyricsPanel::row_h(self.u.scale);
        let total = self.lyr.wheel_rest - delta * lines * row;
        self.lyr.wheel_rest = total % 120;
        let now = (self.clock)();
        if self.u.lyrics.wheel(total / 120, now, view.h, self.u.scale) {
            self.lyrics_dirty(false);
        }
        self.lyrics_tick();
    }

    /// Left click on line `i`: synced lyrics of the current track seek there.
    pub fn lyrics_click(&mut self, i: usize) {
        let Some(ms) = self.u.lyrics.seek_ms(i) else {
            return;
        };
        let Some(n) = self.m.now.as_ref() else {
            return;
        };
        if n.track != self.u.lyrics.track || self.m.status == PlayStatus::Stopped {
            return;
        }
        let delta = ms as i64 - n.position_ms as i64;
        if crate::app::playback::seek_by(&mut self.m, delta) {
            self.player.seek(&self.m, (self.clock)());
            self.dirty(self.f.toolbar.seek);
            self.dirty_status();
            // The wheel's hold ends: the clicked line becomes the active one.
            self.u.lyrics.hold_until = 0;
            self.lyrics_deadline_reset();
            self.lyrics_tick();
        }
    }

    /// The panel appeared, disappeared or changed size (View › Lyrics, layout
    /// switch, window size).
    pub(super) fn lyrics_layout_changed(&mut self) {
        if let Some(v) = self.lyrics_view() {
            self.u.lyrics.resized(v.h, self.u.scale);
        }
        self.lyrics_deadline_reset();
        self.lyrics_tick();
    }

    /// The Lyrics window was opened, resized or closed (layout A).
    pub fn set_lyrics_window(&mut self, view: Option<Rect>) {
        self.lyrics_window = view;
        if let Some(v) = view {
            self.u.lyrics.resized(v.h, self.u.scale);
        }
        self.lyrics_deadline_reset();
        self.lyrics_tick();
    }

    /// Panel commands of the context menu (§13.4); `false` for other commands.
    pub(super) fn exec_lyrics(&mut self, cmd: crate::app::commands::Cmd) -> bool {
        use crate::app::commands::Cmd;
        match cmd {
            Cmd::LyricsOffsetUp | Cmd::LyricsOffsetDown | Cmd::LyricsOffsetReset => {
                if !self.u.lyrics.synced() {
                    return true;
                }
                let o = match cmd {
                    Cmd::LyricsOffsetUp => self.u.lyrics.offset_ms + OFFSET_STEP_MS,
                    Cmd::LyricsOffsetDown => self.u.lyrics.offset_ms - OFFSET_STEP_MS,
                    _ => 0,
                };
                self.set_lyrics_offset(o.clamp(-MAX_OFFSET_MS, MAX_OFFSET_MS));
            }
            Cmd::LyricsCopy => {
                if self.u.lyrics.content == Content::Text {
                    self.fx.clipboard_text = Some(self.u.lyrics.plain_text());
                }
            }
            Cmd::LyricsFont(i) => {
                self.u.lyrics.font = match i {
                    0 => FontSize::Small,
                    2 => FontSize::Large,
                    _ => FontSize::Medium,
                };
                self.lyrics_relayout();
            }
            Cmd::LyricsAlign(i) => {
                self.u.lyrics.center = i == 1;
                self.lyrics_relayout();
            }
            Cmd::LyricsReload => {
                if let Some((track, query, online)) = self.lyrics_wanted() {
                    self.u.lyrics.start(track, query.key());
                    self.lyrics_lookup(query, online, true);
                    self.lyrics_deadline_reset();
                    self.lyrics_dirty(true);
                    self.lyrics_tick();
                }
            }
            _ => return false,
        }
        true
    }

    /// Stores a new user offset for the shown track.
    pub fn set_lyrics_offset(&mut self, offset_ms: i32) {
        if self.u.lyrics.track == 0 || self.u.lyrics.offset_ms == offset_ms {
            return;
        }
        self.u.lyrics.offset_ms = offset_ms;
        self.fx.lyrics.push(LyricsJob::Offset {
            key: self.u.lyrics.key.clone(),
            offset_ms,
        });
        self.lyrics_deadline_reset();
        self.lyrics_tick();
        self.lyrics_dirty(false);
    }

    fn lyrics_relayout(&mut self) {
        if let Some(v) = self.lyrics_view() {
            self.u.lyrics.resized(v.h, self.u.scale);
        }
        self.lyrics_dirty(false);
        self.fx.save_state = true;
    }

    /// Lyrics of the panel's track for Save as .lrc and Embed: LRC with the
    /// complete offset when synced, else the plain text (`None`: no lyrics).
    pub fn lyrics_export(&self) -> Option<String> {
        let l = &self.u.lyrics;
        if l.content != Content::Text {
            return None;
        }
        Some(if l.lyrics.synced {
            crate::lyrics::lrc::to_lrc_string(&l.lyrics, l.total_offset())
        } else {
            l.text.clone()
        })
    }

    /// The user offset went into a saved / embedded file's `[offset:]`.
    pub fn lyrics_offset_saved(&mut self) {
        let l = &mut self.u.lyrics;
        if l.offset_ms == 0 {
            return;
        }
        l.lyrics.meta.offset_ms = l.total_offset();
        l.offset_ms = 0;
        let key = l.key.clone();
        self.fx.lyrics.push(LyricsJob::Offset { key, offset_ms: 0 });
    }

    /// Opens the panel menu at (`x`, `y`) in main-window client pixels (the
    /// Lyrics window of layout A converts its point).
    pub fn open_lyrics_menu(&mut self, gfx: &crate::sys::d2d::Gfx, x: i32, y: i32) {
        let menu = crate::app::menus::lyrics_context(&self.menu_env());
        self.open_menu(
            gfx,
            super::MenuSource::Lyrics,
            menu,
            crate::ui::menu::Anchor::At(x, y),
            false,
        );
    }

    /// The panel's query (the search dialog's fields, a picked result's key).
    pub fn lyrics_query(&self) -> Option<&Query> {
        self.lyr.query.as_ref().filter(|_| self.u.lyrics.track != 0)
    }

    /// The panel shows nothing yet (snapshots set demo lyrics this way).
    pub fn lyrics_panel_mut(&mut self) -> &mut LyricsPanel {
        &mut self.u.lyrics
    }
}

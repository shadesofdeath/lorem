//! Keeps the Windows shell in step with playback (§16): the SMTC session (media
//! flyout, lock screen, keyboard media keys) and the taskbar button (thumbnail
//! toolbar Previous · Play/Pause · Next, progress bar).
//!
//! What the shell should show is a pure function of the model ([`session`],
//! [`thumbs`], [`progress`]) diffed against what was sent last, so syncing after
//! every event is cheap and the system objects only hear about changes. The
//! system calls themselves live in `sys::smtc` and `sys::taskbar`.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;

use super::commands::Cmd;
use super::controller::Controller;
use super::model::{Model, PlayStatus};
use super::playback;
use crate::geom::Color;
use crate::sys::d2d::{Gfx, PixelImage, Shape};
use crate::sys::registry::system_uses_light_theme;
use crate::sys::smtc::{self, MusicInfo, Request, Smtc, Status, Timeline};
use crate::sys::taskbar::{self, Icon, ProgressState, Taskbar, ThumbButton};
use crate::sys::window::WindowId;
use crate::sys::SysResult;
use crate::ui::icons;
use crate::ui::paint::button_enabled;
use crate::ui::tokens::{Tokens, DEFAULT_ACCENT};
use crate::util::text::fnv1a64;
use crate::{log_debug, log_warn};

/// `WM_APP` message: media key / flyout requests are waiting.
pub const APP_SMTC: u32 = 11;

/// Thumbnail toolbar button ids (`Event::ThumbButton`).
pub const THUMB_PREVIOUS: u16 = 1;
pub const THUMB_PLAY_PAUSE: u16 = 2;
pub const THUMB_NEXT: u16 = 3;

/// While playing, the session's timeline is refreshed this often (the flyout
/// moves the position on by itself in between).
pub const TIMELINE_EVERY_MS: u64 = 5000;
/// A position this far from where the session expects it is a seek. The model's
/// position moves once a second, so it may lag by about that much.
const JUMP_MS: f64 = 2000.0;
/// A new image of the cover already shown for the same track (the art panel was
/// resized, the lookup repeated) replaces it at most this often.
const COVER_EVERY_MS: u64 = 2000;
/// Steps of the taskbar progress bar: 0.5 %, finer than the button can show.
pub const PROGRESS_STEPS: u64 = 200;

/// Identity of a play: (track starts, track id). A restart is a new play.
pub type Ident = (u64, u32);

pub fn ident(m: &Model) -> Ident {
    (m.starts, m.now.as_ref().map_or(0, |n| n.track))
}

// ----- SMTC: what to show --------------------------------------------------------

/// The SMTC session as the model wants it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
    pub status: Status,
    /// Metadata of the playing item (`None`: the display is cleared).
    pub info: Option<MusicInfo>,
    /// Zero (hidden) for radio, unknown lengths and while nothing plays.
    pub timeline: Timeline,
}

pub fn session(m: &Model) -> Session {
    let n = match (&m.now, m.status) {
        (Some(n), PlayStatus::Playing | PlayStatus::Paused) => n,
        _ => {
            // Stopped: the session stays (a media key can start playback) while
            // there is something to play, and closes when there is nothing.
            let status = if button_enabled(m)[1] {
                Status::Stopped
            } else {
                Status::Closed
            };
            return Session {
                status,
                info: None,
                timeline: Timeline::default(),
            };
        }
    };
    let status = if m.status == PlayStatus::Playing {
        Status::Playing
    } else {
        Status::Paused
    };
    let t = &n.info;
    if t.is_stream() {
        // Radio: the stream title as the window title shows it, else the
        // station; the station goes under a stream title. No timeline.
        let title = crate::ui::fmt::artist_title(m).unwrap_or_default();
        let station = t.display_title();
        let artist = if station != title {
            station
        } else {
            String::new()
        };
        return Session {
            status,
            info: Some(MusicInfo {
                title,
                artist,
                ..MusicInfo::default()
            }),
            timeline: Timeline::default(),
        };
    }
    let timeline = if n.duration_ms > 0 {
        Timeline {
            end_ms: n.duration_ms,
            position_ms: n.position_ms.min(n.duration_ms),
            seekable: playback::can_seek(m),
        }
    } else {
        Timeline::default()
    };
    Session {
        status,
        info: Some(MusicInfo {
            title: t.display_title(),
            artist: t.artist.clone(),
            album_artist: t.album_artist.clone(),
            album: t.album.clone(),
        }),
        timeline,
    }
}

/// The command for a media key or flyout button, if it applies now: the §6.3
/// rules of the toolbar buttons, and Play never restarts a playing track nor
/// Pause resumes a paused one (a toggle key arrives as one of the two, chosen
/// by the status the session reports).
pub fn media_command(b: smtc::Button, m: &Model) -> Option<Cmd> {
    let e = button_enabled(m);
    let playing = m.status == PlayStatus::Playing;
    match b {
        smtc::Button::Play => (!playing && e[1]).then_some(Cmd::Play),
        smtc::Button::Pause => (playing && e[2]).then_some(Cmd::Pause),
        smtc::Button::Stop => e[0].then_some(Cmd::Stop),
        smtc::Button::Previous => e[3].then_some(Cmd::Previous),
        smtc::Button::Next => e[4].then_some(Cmd::Next),
    }
}

/// Seeks the playing track to `ms` (the flyout's timeline); false when it
/// cannot seek (stopped, radio, unknown length).
pub fn seek_to(ctl: &mut Controller, ms: u64) -> bool {
    let Some(n) = ctl.m.now.as_ref() else {
        return false;
    };
    let delta = ms.min(n.duration_ms) as i64 - n.position_ms as i64;
    if !playback::seek_by(&mut ctl.m, delta) {
        return false;
    }
    ctl.player.seek(&ctl.m, (ctl.clock)());
    // The seek bar and the status bar show the position.
    let seek = ctl.f.toolbar.seek;
    if !seek.is_empty() {
        ctl.fx.dirty.push(seek);
    }
    if let Some(r) = ctl.f.chrome.status {
        ctl.fx.dirty.push(r);
    }
    true
}

/// A timeline as sent: for which play and status, and when.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TimelineSent {
    pub ident: Ident,
    pub status: Status,
    pub timeline: Timeline,
    pub at_ms: u64,
}

/// Whether `want` must be sent after `last`: another play, status, length or
/// seekability, a position jump (a seek), or 5 s of playback since the last
/// time — not every position tick.
pub fn timeline_due(last: Option<&TimelineSent>, want: &TimelineSent, speed: f32) -> bool {
    let Some(last) = last else {
        return true;
    };
    if last.ident != want.ident
        || last.status != want.status
        || last.timeline.end_ms != want.timeline.end_ms
        || last.timeline.seekable != want.timeline.seekable
    {
        return true;
    }
    if want.timeline.end_ms == 0 {
        return last.timeline != want.timeline;
    }
    let elapsed = want.at_ms.saturating_sub(last.at_ms);
    let playing = want.status == Status::Playing;
    if playing && elapsed >= TIMELINE_EVERY_MS {
        return true;
    }
    let moved = if playing {
        elapsed as f64 * rate(speed)
    } else {
        0.0
    };
    let expected = last.timeline.position_ms as f64 + moved;
    (want.timeline.position_ms as f64 - expected).abs() > JUMP_MS
}

/// Playback rate the session moves the position with.
fn rate(speed: f32) -> f64 {
    if speed.is_finite() && speed > 0.0 {
        speed as f64
    } else {
        1.0
    }
}

// ----- SMTC: the cover ----------------------------------------------------------

/// The session's thumbnail comes from the art panel, which shows the playing
/// track's cover while something plays (§7.4). Its image is replaced only when
/// the art loader answers, so after a track change the panel briefly still holds
/// the previous cover; this tells the two apart.
#[derive(Clone, Debug, Default)]
pub struct CoverWatch {
    /// File whose cover the panel asked for.
    want: Option<PathBuf>,
    /// Id of the panel's image.
    image: Option<u64>,
    /// `want` was asked for and its image has not arrived yet.
    pending: bool,
}

/// What the session's thumbnail should become.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Thumb {
    /// The panel's image with this id.
    Image(u64),
    /// No cover.
    None,
    /// Not known yet (the lookup runs).
    Keep,
}

impl CoverWatch {
    /// Notes the panel's request (`want`) and image id after an event.
    pub fn observe(&mut self, want: Option<&Path>, image: Option<u64>) {
        // A new image answers the request made before it; a request made in the
        // same round is still open (so it is checked second).
        if image != self.image {
            self.image = image;
            self.pending = false;
        }
        if want != self.want.as_deref() {
            self.want = want.map(Path::to_path_buf);
            self.pending = want.is_some();
        }
    }

    /// The thumbnail for the playing file `playing`.
    pub fn thumb(&self, playing: &str) -> Thumb {
        match &self.want {
            // Radio, or no art panel.
            None => Thumb::None,
            Some(w) if w.as_os_str() != playing || self.pending => Thumb::Keep,
            Some(_) => self.image.map_or(Thumb::None, Thumb::Image),
        }
    }
}

/// The cover on the session: which panel image it was made from, for which
/// album and play, and when it was sent.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct CoverMeta {
    pub image: u64,
    pub art_key: u64,
    pub ident: Ident,
    pub at_ms: u64,
}

/// What to do with the session's cover.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CoverPick {
    /// Show none.
    None,
    /// Leave the one shown.
    Keep,
    /// Encode the panel image with this id and show it.
    Encode(u64),
}

/// While the lookup runs, the cover of the same album stays and any other goes
/// (no wrong cover); a new image of the cover shown for this play replaces it at
/// most every [`COVER_EVERY_MS`].
pub fn pick_cover(
    thumb: Thumb,
    sent: Option<CoverMeta>,
    ident: Ident,
    art_key: u64,
    now_ms: u64,
) -> CoverPick {
    match (thumb, sent) {
        (Thumb::None, _) => CoverPick::None,
        (Thumb::Keep, Some(c)) if c.ident == ident || (art_key != 0 && c.art_key == art_key) => {
            CoverPick::Keep
        }
        (Thumb::Keep, _) => CoverPick::None,
        (Thumb::Image(id), Some(c))
            if c.image == id
                || (c.ident == ident && now_ms.saturating_sub(c.at_ms) < COVER_EVERY_MS) =>
        {
            CoverPick::Keep
        }
        (Thumb::Image(id), _) => CoverPick::Encode(id),
    }
}

// ----- taskbar: what to show ----------------------------------------------------

/// The thumbnail toolbar as the model wants it (enabled states as §6.3).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Thumbs {
    pub previous: bool,
    /// The middle button shows Pause (playing) instead of Play.
    pub shows_pause: bool,
    pub play_pause: bool,
    pub next: bool,
}

pub fn thumbs(m: &Model) -> Thumbs {
    let e = button_enabled(m);
    let playing = m.status == PlayStatus::Playing;
    Thumbs {
        previous: e[3],
        shows_pause: playing,
        play_pause: if playing { e[2] } else { e[1] },
        next: e[4],
    }
}

/// The command of a thumbnail toolbar button, if it is enabled.
pub fn thumb_command(id: u16, m: &Model) -> Option<Cmd> {
    let t = thumbs(m);
    match id {
        THUMB_PREVIOUS => t.previous.then_some(Cmd::Previous),
        THUMB_PLAY_PAUSE => t.play_pause.then_some(Cmd::PlayPause),
        THUMB_NEXT => t.next.then_some(Cmd::Next),
        _ => None,
    }
}

/// The taskbar progress bar: state, and value out of [`PROGRESS_STEPS`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    pub state: ProgressState,
    pub value: u64,
}

/// Normal while playing, paused (keeping its value) while paused, none when
/// stopped, for radio and for unknown lengths.
pub fn progress(m: &Model) -> Progress {
    let none = Progress {
        state: ProgressState::None,
        value: 0,
    };
    let Some(n) = &m.now else {
        return none;
    };
    if n.info.is_stream() || n.duration_ms == 0 {
        return none;
    }
    let state = match m.status {
        PlayStatus::Playing => ProgressState::Normal,
        PlayStatus::Paused => ProgressState::Paused,
        PlayStatus::Stopped => return none,
    };
    Progress {
        state,
        value: n.position_ms.min(n.duration_ms) * PROGRESS_STEPS / n.duration_ms,
    }
}

/// The calls that take the bar from `sent` to `want`: a state and/or a value.
pub fn progress_calls(
    sent: Option<Progress>,
    want: Progress,
) -> (Option<ProgressState>, Option<u64>) {
    let state = (sent.map(|s| s.state) != Some(want.state)).then_some(want.state);
    let value = match (want.state, sent) {
        (ProgressState::None, _) => None,
        // Without a bar the taskbar forgot the value.
        (_, Some(s)) if s.state != ProgressState::None && s.value == want.value => None,
        _ => Some(want.value),
    };
    (state, value)
}

/// Colour of the thumbnail button icons: light on a dark taskbar, dark on a
/// light one (the icon colours of the dark and light themes).
pub fn icon_color(light_taskbar: bool) -> Color {
    if light_taskbar {
        Tokens::light(DEFAULT_ACCENT).icon
    } else {
        Tokens::dark().icon
    }
}

/// A §7.8 icon drawn at `size` px: straight-alpha `0xAARRGGBB` pixels, row-major.
pub fn icon_pixels(gfx: &Gfx, shapes: &[Shape], size: u32, color: Color) -> SysResult<Vec<u32>> {
    let t = gfx.bitmap_target(size, size)?;
    let scale = size as f32 / 16.0;
    t.draw(gfx, |c| {
        c.clear(Color::TRANSPARENT);
        c.shapes(shapes, 0.0, 0.0, scale, color);
    })?;
    t.pixels()
}

/// The thumbnail button icons for one size and taskbar theme.
struct IconSet {
    size: u32,
    light: bool,
    previous: Icon,
    play: Icon,
    pause: Icon,
    next: Icon,
}

impl IconSet {
    fn render(gfx: &Gfx, size: u32, light: bool) -> SysResult<IconSet> {
        let color = icon_color(light);
        let icon =
            |shapes: &[Shape]| Icon::from_argb(size, &icon_pixels(gfx, shapes, size, color)?);
        Ok(IconSet {
            size,
            light,
            previous: icon(icons::PREVIOUS)?,
            play: icon(icons::PLAY)?,
            pause: icon(icons::PAUSE)?,
            next: icon(icons::NEXT)?,
        })
    }

    /// The buttons with their tooltips in the interface language (§18).
    fn buttons(&self, t: Thumbs) -> [ThumbButton<'_>; 3] {
        let (icon, tip) = if t.shows_pause {
            (&self.pause, crate::t!("shell.pause"))
        } else {
            (&self.play, crate::t!("shell.play"))
        };
        [
            ThumbButton {
                id: THUMB_PREVIOUS.into(),
                icon: &self.previous,
                tip: crate::t!("shell.previous"),
                enabled: t.previous,
            },
            ThumbButton {
                id: THUMB_PLAY_PAUSE.into(),
                icon,
                tip,
                enabled: t.play_pause,
            },
            ThumbButton {
                id: THUMB_NEXT.into(),
                icon: &self.next,
                tip: crate::t!("shell.next"),
                enabled: t.next,
            },
        ]
    }
}

// ----- the live objects ---------------------------------------------------------

/// The SMTC session and what it was told.
struct SmtcSync {
    smtc: Smtc,
    status: Option<Status>,
    display: Option<Display>,
    cover: Option<Cover>,
    /// A panel image that could not be encoded (not tried again).
    bad_image: Option<u64>,
    covers: CoverWatch,
    timeline: Option<TimelineSent>,
    rate: Option<f64>,
}

/// The session's metadata as sent (`cover`: hash of the PNG).
#[derive(Clone, Debug, PartialEq, Eq)]
enum Display {
    Cleared,
    Shown { info: MusicInfo, cover: Option<u64> },
}

struct Cover {
    meta: CoverMeta,
    hash: u64,
    png: Vec<u8>,
}

impl SmtcSync {
    fn new(smtc: Smtc) -> SmtcSync {
        SmtcSync {
            smtc,
            status: None,
            display: None,
            cover: None,
            bad_image: None,
            covers: CoverWatch::default(),
            timeline: None,
            rate: None,
        }
    }

    fn sync(
        &mut self,
        gfx: &Gfx,
        m: &Model,
        art: Option<&PixelImage>,
        want: Option<&Path>,
        now: u64,
    ) -> SysResult<()> {
        self.covers.observe(want, art.map(|a| a.id));
        let s = session(m);
        let ident = ident(m);
        // Metadata and cover first, so a new status never shows old metadata.
        let display = match (&s.info, &m.now) {
            (Some(info), Some(n)) => {
                let thumb = self.covers.thumb(&n.info.path);
                let sent = self.cover.as_ref().map(|c| c.meta);
                let cover = match pick_cover(thumb, sent, ident, n.info.art_key, now) {
                    CoverPick::None => None,
                    CoverPick::Keep => self.cover.as_ref().map(|c| c.hash),
                    CoverPick::Encode(id) => {
                        let meta = CoverMeta {
                            image: id,
                            art_key: n.info.art_key,
                            ident,
                            at_ms: now,
                        };
                        self.encode(gfx, art.filter(|a| a.id == id), meta)
                    }
                };
                Display::Shown {
                    info: info.clone(),
                    cover,
                }
            }
            _ => Display::Cleared,
        };
        if self.display.as_ref() != Some(&display) {
            let r = match &display {
                Display::Cleared => {
                    self.cover = None;
                    self.smtc.clear()
                }
                Display::Shown { info, cover } => {
                    if cover.is_none() {
                        self.cover = None;
                    }
                    let png = self
                        .cover
                        .as_ref()
                        .filter(|c| Some(c.hash) == *cover)
                        .map(|c| c.png.as_slice());
                    self.smtc.show(info, png)
                }
            };
            // Recorded even when the call failed: it is not retried every event.
            self.display = Some(display);
            r?;
        }
        let tl = TimelineSent {
            ident,
            status: s.status,
            timeline: s.timeline,
            at_ms: now,
        };
        if timeline_due(self.timeline.as_ref(), &tl, m.speed) {
            self.timeline = Some(tl);
            self.smtc.set_timeline(s.timeline)?;
        }
        let r = rate(m.speed);
        if self.rate != Some(r) {
            self.rate = Some(r);
            self.smtc.set_rate(r)?;
        }
        if self.status != Some(s.status) {
            self.status = Some(s.status);
            self.smtc.set_status(s.status)?;
        }
        Ok(())
    }

    /// Makes `image` the session's cover (PNG) and returns its hash; `None` when
    /// there is no image or it cannot be encoded.
    fn encode(&mut self, gfx: &Gfx, image: Option<&PixelImage>, meta: CoverMeta) -> Option<u64> {
        let image = image.filter(|_| self.bad_image != Some(meta.image))?;
        let png = match crate::art::cache::to_png(gfx, image) {
            Ok(p) => p,
            Err(e) => {
                log_debug!("media controls: cover not encoded: {e}");
                self.bad_image = Some(meta.image);
                return None;
            }
        };
        let hash = fnv1a64(&png);
        match &mut self.cover {
            // The same picture again: it stays, only its source is updated.
            Some(c) if c.hash == hash => {
                c.meta.image = meta.image;
                c.meta.ident = meta.ident;
                c.meta.art_key = meta.art_key;
            }
            c => *c = Some(Cover { meta, hash, png }),
        }
        Some(hash)
    }
}

/// The taskbar button and what it was told.
struct TaskbarSync {
    bar: Taskbar,
    /// `TaskbarButtonCreated` arrived: the toolbar is added, progress shows.
    ready: bool,
    icons: Option<IconSet>,
    thumbs: Option<Thumbs>,
    progress: Option<Progress>,
}

impl TaskbarSync {
    fn button_created(&mut self, gfx: &Gfx, m: &Model, size: u32, light: bool) -> SysResult<()> {
        self.ready = true;
        self.thumbs = None;
        self.progress = None;
        if self
            .icons
            .as_ref()
            .is_none_or(|i| i.size != size || i.light != light)
        {
            self.icons = Some(IconSet::render(gfx, size, light)?);
        }
        if let Some(icons) = &self.icons {
            let want = thumbs(m);
            let b = icons.buttons(want);
            // A button announced again in the same Explorer (the window was
            // hidden and shown) still has its toolbar.
            if self.bar.add_buttons(&b).is_err() {
                self.bar.update_buttons(&b)?;
            }
            self.thumbs = Some(want);
        }
        self.sync(m)
    }

    /// Icons for another size or taskbar theme.
    fn restyle(&mut self, gfx: &Gfx, size: u32, light: bool) -> SysResult<()> {
        if self
            .icons
            .as_ref()
            .is_none_or(|i| i.size == size && i.light == light)
        {
            return Ok(());
        }
        let new = IconSet::render(gfx, size, light)?;
        if let (true, Some(t)) = (self.ready, self.thumbs) {
            self.bar.update_buttons(&new.buttons(t))?;
        }
        // The old icons go only now that the taskbar has the new ones.
        self.icons = Some(new);
        Ok(())
    }

    /// The interface language changed: the tooltips again.
    fn relabel(&mut self) -> SysResult<()> {
        if let (true, Some(icons), Some(t)) = (self.ready, &self.icons, self.thumbs) {
            self.bar.update_buttons(&icons.buttons(t))?;
        }
        Ok(())
    }

    fn sync(&mut self, m: &Model) -> SysResult<()> {
        if !self.ready {
            return Ok(());
        }
        let want = thumbs(m);
        if self.thumbs != Some(want) {
            if let Some(icons) = &self.icons {
                self.thumbs = Some(want);
                self.bar.update_buttons(&icons.buttons(want))?;
            }
        }
        let p = progress(m);
        let (state, value) = progress_calls(self.progress, p);
        self.progress = Some(p);
        if let Some(s) = state {
            self.bar.set_progress_state(s)?;
        }
        if let Some(v) = value {
            self.bar.set_progress_value(v, PROGRESS_STEPS)?;
        }
        Ok(())
    }
}

/// SMTC session and taskbar button of the main window. `Default` is inactive.
#[derive(Default)]
pub struct ShellMedia {
    win: WindowId,
    smtc: Option<SmtcSync>,
    taskbar: Option<TaskbarSync>,
    requests: Option<Receiver<Request>>,
    /// An `APP_SMTC` message is queued.
    posted: Arc<AtomicBool>,
    smtc_failed: bool,
    taskbar_failed: bool,
}

impl ShellMedia {
    /// Opens the main window's SMTC session and taskbar button. Either may be
    /// unavailable (logged once); the player works without them.
    pub fn start(win: WindowId) -> ShellMedia {
        let (tx, rx) = mpsc::channel();
        let posted = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&posted);
        let poster = win.poster();
        let on_request = move |r: Request| {
            if tx.send(r).is_ok() && !flag.swap(true, Ordering::AcqRel) {
                poster.post(APP_SMTC, 0, 0);
            }
        };
        let smtc = match Smtc::for_window(win, on_request) {
            Ok(s) => Some(SmtcSync::new(s)),
            Err(e) => {
                log_warn!("media controls (SMTC) unavailable: {e}");
                None
            }
        };
        let taskbar = match Taskbar::new(win) {
            Ok(bar) => Some(TaskbarSync {
                bar,
                ready: false,
                icons: None,
                thumbs: None,
                progress: None,
            }),
            Err(e) => {
                log_warn!("taskbar button unavailable: {e}");
                None
            }
        };
        ShellMedia {
            win,
            smtc,
            taskbar,
            requests: Some(rx),
            posted,
            smtc_failed: false,
            taskbar_failed: false,
        }
    }

    /// Brings the session and the taskbar button up to date (after every event;
    /// only changes reach the system). `art_want`: the file whose cover the art
    /// panel asked the art loader for.
    pub fn sync(&mut self, gfx: &Gfx, ctl: &Controller, art_want: Option<&Path>) {
        let now = (ctl.clock)();
        if let Some(s) = self.smtc.as_mut() {
            let r = s.sync(gfx, &ctl.m, ctl.u.art.as_ref(), art_want, now);
            report(&mut self.smtc_failed, "media controls", r);
        }
        if let Some(t) = self.taskbar.as_mut() {
            let r = t.sync(&ctl.m);
            report(&mut self.taskbar_failed, "taskbar", r);
        }
    }

    /// `APP_SMTC`: runs the media key / flyout requests.
    pub fn requests(&mut self, gfx: &Gfx, ctl: &mut Controller) {
        self.posted.store(false, Ordering::Release);
        let Some(rx) = &self.requests else {
            return;
        };
        let requests: Vec<Request> = rx.try_iter().collect();
        for r in requests {
            match r {
                Request::Button(b) => {
                    if let Some(cmd) = media_command(b, &ctl.m) {
                        ctl.exec(gfx, cmd);
                    }
                }
                Request::Seek { ms } => {
                    seek_to(ctl, ms);
                }
            }
        }
    }

    /// `TaskbarButtonCreated`: adds the thumbnail toolbar (again after an
    /// Explorer restart) and shows the progress.
    pub fn button_created(&mut self, gfx: &Gfx, m: &Model) {
        let size = taskbar::small_icon_size(self.win.dpi());
        if let Some(t) = self.taskbar.as_mut() {
            let r = t.button_created(gfx, m, size, system_uses_light_theme());
            report(&mut self.taskbar_failed, "taskbar", r);
        }
    }

    /// A thumbnail toolbar button was clicked.
    pub fn thumb_clicked(&mut self, gfx: &Gfx, ctl: &mut Controller, id: u16) {
        if let Some(cmd) = thumb_command(id, &ctl.m) {
            ctl.exec(gfx, cmd);
        }
    }

    /// `WM_SETTINGCHANGE` "ImmersiveColorSet": the taskbar may have turned light
    /// or dark.
    pub fn theme_changed(&mut self, gfx: &Gfx) {
        self.restyle(gfx, self.win.dpi());
    }

    pub fn dpi_changed(&mut self, gfx: &Gfx, dpi: u32) {
        self.restyle(gfx, dpi);
    }

    /// The interface language changed (§18): the thumbnail buttons' tooltips.
    pub fn relabel(&mut self) {
        if let Some(t) = self.taskbar.as_mut() {
            let r = t.relabel();
            report(&mut self.taskbar_failed, "taskbar", r);
        }
    }

    fn restyle(&mut self, gfx: &Gfx, dpi: u32) {
        if let Some(t) = self.taskbar.as_mut() {
            let r = t.restyle(
                gfx,
                taskbar::small_icon_size(dpi),
                system_uses_light_theme(),
            );
            report(&mut self.taskbar_failed, "taskbar", r);
        }
    }

    /// The window is going away: closes the session (it leaves the flyout) and
    /// releases the taskbar objects and icons while COM still runs.
    pub fn shutdown(&mut self) {
        self.smtc = None;
        self.taskbar = None;
        self.requests = None;
    }
}

/// Logs the first failure of a kind; later ones only at debug level.
fn report(failed: &mut bool, what: &str, r: SysResult<()>) {
    if let Err(e) = r {
        if *failed {
            log_debug!("{what}: {e}");
        } else {
            *failed = true;
            log_warn!("{what}: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::track::TrackInfo;
    use crate::sys::com::ComGuard;
    use crate::ui::state::UiState;
    use crate::ui::theme::{SystemTheme, ThemeMode};

    fn demo(status: PlayStatus) -> Model {
        Model::demo(status)
    }

    /// The demo with a radio stream playing (ICY title optional).
    fn radio(stream_title: Option<&str>) -> Model {
        let mut m = demo(PlayStatus::Playing);
        if let Some(n) = m.now.as_mut() {
            n.info = Arc::new(TrackInfo {
                path: "http://radio.example/stream".into(),
                title: "Example FM".into(),
                ..TrackInfo::default()
            });
            n.duration_ms = 0;
            n.position_ms = 61_000;
            n.stream_title = stream_title.map(str::to_string);
        }
        m
    }

    fn stopped_empty() -> Model {
        let mut m = demo(PlayStatus::Stopped);
        m.active = 3; // "New Playlist"
        m
    }

    #[test]
    fn session_follows_playback() {
        let s = session(&demo(PlayStatus::Playing));
        assert_eq!(s.status, Status::Playing);
        let info = s.info.expect("metadata");
        assert_eq!(info.title, "Harbour Lights");
        assert_eq!(info.artist, "Northern Static");
        assert_eq!(info.album_artist, "Northern Static");
        assert_eq!(info.album, "Low Tide Radio");
        assert_eq!(
            s.timeline,
            Timeline {
                end_ms: 296_000,
                position_ms: 83_000,
                seekable: true
            }
        );
        let s = session(&demo(PlayStatus::Paused));
        assert_eq!(s.status, Status::Paused);
        assert!(s.info.is_some());
        assert_eq!(s.timeline.position_ms, 83_000);
        // Stopped with something to play: the session stays, without metadata.
        let s = session(&demo(PlayStatus::Stopped));
        assert_eq!(s.status, Status::Stopped);
        assert_eq!(s.info, None);
        assert_eq!(s.timeline, Timeline::default());
        // Nothing to play: closed.
        assert_eq!(session(&stopped_empty()).status, Status::Closed);
    }

    #[test]
    fn unknown_length_has_no_timeline() {
        let mut m = demo(PlayStatus::Playing);
        if let Some(n) = m.now.as_mut() {
            n.duration_ms = 0;
        }
        let s = session(&m);
        assert_eq!(s.status, Status::Playing);
        assert_eq!(s.timeline, Timeline::default());
    }

    #[test]
    fn radio_shows_the_stream_title_without_timeline() {
        let s = session(&radio(Some("Some Artist - Some Song")));
        let info = s.info.expect("metadata");
        assert_eq!(info.title, "Some Artist - Some Song");
        assert_eq!(info.artist, "Example FM");
        assert_eq!(info.album, "");
        assert_eq!(s.timeline, Timeline::default());
        // Without (or with an empty) ICY title: the station name.
        for t in [None, Some("")] {
            let info = session(&radio(t)).info.expect("metadata");
            assert_eq!(info.title, "Example FM");
            assert_eq!(info.artist, "");
        }
        // Radio cannot seek, and the taskbar shows no progress.
        let m = radio(Some("x"));
        assert_eq!(progress(&m).state, ProgressState::None);
        let mut ctl = Controller::new(m, UiState::new(ThemeMode::Light, SystemTheme::default()));
        assert!(!seek_to(&mut ctl, 10_000));
    }

    #[test]
    fn media_buttons_follow_the_status() {
        use smtc::Button as B;
        let playing = demo(PlayStatus::Playing);
        let paused = demo(PlayStatus::Paused);
        let stopped = demo(PlayStatus::Stopped);
        let empty = stopped_empty();
        // Play never restarts, Pause never resumes.
        assert_eq!(media_command(B::Play, &playing), None);
        assert_eq!(media_command(B::Pause, &playing), Some(Cmd::Pause));
        assert_eq!(media_command(B::Play, &paused), Some(Cmd::Play));
        assert_eq!(media_command(B::Pause, &paused), None);
        assert_eq!(media_command(B::Play, &stopped), Some(Cmd::Play));
        assert_eq!(media_command(B::Pause, &stopped), None);
        assert_eq!(media_command(B::Stop, &playing), Some(Cmd::Stop));
        assert_eq!(media_command(B::Stop, &stopped), None);
        assert_eq!(media_command(B::Next, &playing), Some(Cmd::Next));
        assert_eq!(media_command(B::Previous, &paused), Some(Cmd::Previous));
        // Nothing to play: nothing applies.
        for b in [B::Play, B::Pause, B::Stop, B::Next, B::Previous] {
            assert_eq!(media_command(b, &empty), None, "{b:?}");
        }
    }

    #[test]
    fn flyout_seeks_move_the_position() {
        let ui = || UiState::new(ThemeMode::Light, SystemTheme::default());
        let mut ctl = Controller::new(demo(PlayStatus::Playing), ui());
        assert!(seek_to(&mut ctl, 200_000));
        assert_eq!(ctl.m.now.as_ref().map(|n| n.position_ms), Some(200_000));
        // Past the end: clamped to the length.
        assert!(seek_to(&mut ctl, 999_000));
        assert_eq!(ctl.m.now.as_ref().map(|n| n.position_ms), Some(296_000));
        let mut ctl = Controller::new(demo(PlayStatus::Stopped), ui());
        assert!(!seek_to(&mut ctl, 1_000));
    }

    fn sent(status: Status, pos: u64, at: u64) -> TimelineSent {
        TimelineSent {
            ident: (1, 7),
            status,
            timeline: Timeline {
                end_ms: 296_000,
                position_ms: pos,
                seekable: true,
            },
            at_ms: at,
        }
    }

    #[test]
    fn timeline_goes_out_every_5_s_and_on_changes() {
        let p = Status::Playing;
        let last = sent(p, 10_000, 1_000);
        assert!(timeline_due(None, &last, 1.0));
        // Position ticks in between: not sent.
        for s in 1..5u64 {
            let want = sent(p, 10_000 + s * 1000, 1_000 + s * 1000);
            assert!(!timeline_due(Some(&last), &want, 1.0), "{s} s");
        }
        // A lagging model position is no seek either.
        assert!(!timeline_due(Some(&last), &sent(p, 10_000, 2_900), 1.0));
        // 5 s of playback: sent.
        assert!(timeline_due(Some(&last), &sent(p, 15_000, 6_000), 1.0));
        // A seek: sent at once.
        assert!(timeline_due(Some(&last), &sent(p, 60_000, 2_000), 1.0));
        assert!(timeline_due(Some(&last), &sent(p, 2_000, 2_000), 1.0));
        // Pause / resume and track changes: sent.
        assert!(timeline_due(
            Some(&last),
            &sent(Status::Paused, 10_500, 1_500),
            1.0
        ));
        let other = TimelineSent {
            ident: (2, 8),
            ..sent(p, 0, 1_500)
        };
        assert!(timeline_due(Some(&last), &other, 1.0));
        // Paused: the position stands still, nothing goes out however long.
        let paused = sent(Status::Paused, 10_000, 1_000);
        assert!(!timeline_due(
            Some(&paused),
            &sent(Status::Paused, 10_000, 600_000),
            1.0
        ));
        // …unless it is moved (seek while paused).
        assert!(timeline_due(
            Some(&paused),
            &sent(Status::Paused, 40_000, 2_000),
            1.0
        ));
        // Faster playback moves the expected position faster.
        assert!(!timeline_due(Some(&last), &sent(p, 17_000, 5_000), 1.5));
        assert!(timeline_due(Some(&last), &sent(p, 17_000, 5_000), 1.0));
    }

    #[test]
    fn hidden_timelines_go_out_once() {
        let radio = |at| TimelineSent {
            ident: (1, 7),
            status: Status::Playing,
            timeline: Timeline::default(),
            at_ms: at,
        };
        let last = radio(0);
        assert!(!timeline_due(Some(&last), &radio(60_000), 1.0));
        assert!(timeline_due(
            Some(&sent(Status::Playing, 1, 0)),
            &radio(10),
            1.0
        ));
    }

    #[test]
    fn cover_waits_for_the_new_track() {
        let a = Path::new("C:\\Music\\a.flac");
        let b = Path::new("C:\\Music\\b.flac");
        let mut w = CoverWatch::default();
        // Track A starts: its lookup runs, then the image arrives.
        w.observe(Some(a), None);
        assert_eq!(w.thumb("C:\\Music\\a.flac"), Thumb::Keep);
        w.observe(Some(a), Some(1));
        assert_eq!(w.thumb("C:\\Music\\a.flac"), Thumb::Image(1));
        // Track B: the panel still holds A's image until B's arrives.
        w.observe(Some(b), Some(1));
        assert_eq!(w.thumb("C:\\Music\\b.flac"), Thumb::Keep);
        w.observe(Some(b), Some(2));
        assert_eq!(w.thumb("C:\\Music\\b.flac"), Thumb::Image(2));
        // Back to A, which has no cover: the answer is "none".
        w.observe(Some(a), Some(2));
        assert_eq!(w.thumb("C:\\Music\\a.flac"), Thumb::Keep);
        w.observe(Some(a), None);
        assert_eq!(w.thumb("C:\\Music\\a.flac"), Thumb::None);
        // An answer and a new request in the same round: the request is open.
        w.observe(Some(b), Some(3));
        assert_eq!(w.thumb("C:\\Music\\b.flac"), Thumb::Keep);
        // A panel showing another file than the playing one is not trusted.
        w.observe(Some(b), Some(4));
        assert_eq!(w.thumb("C:\\Music\\c.flac"), Thumb::Keep);
        // Radio: no request, no cover.
        w.observe(None, None);
        assert_eq!(w.thumb("http://radio.example/stream"), Thumb::None);
    }

    #[test]
    fn covers_stay_within_an_album_and_resend_rarely() {
        let shown = CoverMeta {
            image: 5,
            art_key: 42,
            ident: (1, 7),
            at_ms: 1_000,
        };
        let next_track = (2, 8);
        // Looking up the next track of the same album: the cover stays.
        assert_eq!(
            pick_cover(Thumb::Keep, Some(shown), next_track, 42, 2_000),
            CoverPick::Keep
        );
        // Another album: the old cover goes at once.
        assert_eq!(
            pick_cover(Thumb::Keep, Some(shown), next_track, 43, 2_000),
            CoverPick::None
        );
        assert_eq!(
            pick_cover(Thumb::Keep, Some(shown), next_track, 0, 2_000),
            CoverPick::None
        );
        assert_eq!(
            pick_cover(Thumb::Keep, None, next_track, 42, 2_000),
            CoverPick::None
        );
        // The image it came from: nothing to do.
        assert_eq!(
            pick_cover(Thumb::Image(5), Some(shown), (1, 7), 42, 9_000),
            CoverPick::Keep
        );
        // A new image for the same play (panel resized): at most every 2 s.
        assert_eq!(
            pick_cover(Thumb::Image(6), Some(shown), (1, 7), 42, 2_500),
            CoverPick::Keep
        );
        assert_eq!(
            pick_cover(Thumb::Image(6), Some(shown), (1, 7), 42, 3_000),
            CoverPick::Encode(6)
        );
        // A new play's image goes out at once.
        assert_eq!(
            pick_cover(Thumb::Image(6), Some(shown), next_track, 42, 1_100),
            CoverPick::Encode(6)
        );
        assert_eq!(
            pick_cover(Thumb::Image(6), None, next_track, 42, 0),
            CoverPick::Encode(6)
        );
        assert_eq!(
            pick_cover(Thumb::None, Some(shown), (1, 7), 42, 0),
            CoverPick::None
        );
    }

    #[test]
    fn thumbnail_buttons_switch_play_and_pause() {
        let t = thumbs(&demo(PlayStatus::Playing));
        assert_eq!(
            t,
            Thumbs {
                previous: true,
                shows_pause: true,
                play_pause: true,
                next: true
            }
        );
        let t = thumbs(&demo(PlayStatus::Paused));
        assert!(!t.shows_pause && t.play_pause);
        let t = thumbs(&demo(PlayStatus::Stopped));
        assert!(!t.shows_pause && t.play_pause && t.previous && t.next);
        let t = thumbs(&stopped_empty());
        assert!(!t.previous && !t.play_pause && !t.next);

        let playing = demo(PlayStatus::Playing);
        assert_eq!(thumb_command(THUMB_PREVIOUS, &playing), Some(Cmd::Previous));
        assert_eq!(
            thumb_command(THUMB_PLAY_PAUSE, &playing),
            Some(Cmd::PlayPause)
        );
        assert_eq!(thumb_command(THUMB_NEXT, &playing), Some(Cmd::Next));
        assert_eq!(thumb_command(99, &playing), None);
        let empty = stopped_empty();
        for id in [THUMB_PREVIOUS, THUMB_PLAY_PAUSE, THUMB_NEXT] {
            assert_eq!(thumb_command(id, &empty), None);
        }
    }

    #[test]
    fn progress_follows_the_status() {
        let p = progress(&demo(PlayStatus::Playing));
        assert_eq!(p.state, ProgressState::Normal);
        assert_eq!(p.value, 83_000 * PROGRESS_STEPS / 296_000);
        let q = progress(&demo(PlayStatus::Paused));
        assert_eq!(q.state, ProgressState::Paused);
        assert_eq!(q.value, p.value);
        assert_eq!(
            progress(&demo(PlayStatus::Stopped)).state,
            ProgressState::None
        );
        let mut m = demo(PlayStatus::Playing);
        if let Some(n) = m.now.as_mut() {
            n.duration_ms = 0;
        }
        assert_eq!(progress(&m).state, ProgressState::None);
    }

    #[test]
    fn progress_sends_only_visible_changes() {
        let normal = |value| Progress {
            state: ProgressState::Normal,
            value,
        };
        let paused = |value| Progress {
            state: ProgressState::Paused,
            value,
        };
        let none = Progress {
            state: ProgressState::None,
            value: 0,
        };
        assert_eq!(
            progress_calls(None, normal(5)),
            (Some(ProgressState::Normal), Some(5))
        );
        assert_eq!(progress_calls(Some(normal(5)), normal(5)), (None, None));
        assert_eq!(progress_calls(Some(normal(5)), normal(6)), (None, Some(6)));
        // Pausing keeps the value.
        assert_eq!(
            progress_calls(Some(normal(6)), paused(6)),
            (Some(ProgressState::Paused), None)
        );
        assert_eq!(
            progress_calls(Some(paused(6)), normal(6)),
            (Some(ProgressState::Normal), None)
        );
        assert_eq!(
            progress_calls(Some(normal(6)), none),
            (Some(ProgressState::None), None)
        );
        // After "no progress" the value goes out again.
        assert_eq!(
            progress_calls(Some(none), paused(6)),
            (Some(ProgressState::Paused), Some(6))
        );
        assert_eq!(progress_calls(Some(none), none), (None, None));
        // A 4-minute track moves the bar about every 1.2 s, not every tick.
        let at = |ms: u64| ms * PROGRESS_STEPS / 240_000;
        assert_eq!(at(60_000), at(61_000));
    }

    #[test]
    fn icon_colours_follow_the_taskbar() {
        assert_eq!(icon_color(false), Tokens::dark().icon);
        assert_eq!(icon_color(true), Tokens::light(DEFAULT_ACCENT).icon);
        assert_ne!(icon_color(false), icon_color(true));
    }

    fn px(p: &[u32], size: u32, x: u32, y: u32) -> u32 {
        p[(y * size + x) as usize]
    }

    #[test]
    fn thumbnail_icons_are_drawn_from_the_icon_geometry() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        let color = icon_color(false);
        let rgb = color.to_rgb();
        let opaque = 0xFF00_0000 | rgb;
        // Play at 16 px: the triangle's body is solid, the corners are empty.
        let p = icon_pixels(&gfx, icons::PLAY, 16, color).expect("pixels");
        assert_eq!(p.len(), 256);
        assert_eq!(px(&p, 16, 6, 8), opaque);
        assert_eq!(px(&p, 16, 1, 1), 0);
        assert_eq!(px(&p, 16, 14, 2), 0);
        assert_eq!(px(&p, 16, 2, 8) >> 24, 0);
        // Pause: two bars and a gap.
        let p = icon_pixels(&gfx, icons::PAUSE, 16, color).expect("pixels");
        assert_eq!(px(&p, 16, 4, 8), opaque);
        assert_eq!(px(&p, 16, 11, 8), opaque);
        assert_eq!(px(&p, 16, 7, 8), 0);
        assert_eq!(px(&p, 16, 8, 1), 0);
        // Previous / Next: bar on the left / right of the triangle.
        let p = icon_pixels(&gfx, icons::PREVIOUS, 16, color).expect("pixels");
        assert_eq!(px(&p, 16, 3, 8), opaque);
        assert_eq!(px(&p, 16, 11, 8), opaque);
        assert_eq!(px(&p, 16, 14, 8), 0);
        let p = icon_pixels(&gfx, icons::NEXT, 16, color).expect("pixels");
        assert_eq!(px(&p, 16, 4, 8), opaque);
        assert_eq!(px(&p, 16, 12, 8), opaque);
        assert_eq!(px(&p, 16, 1, 8), 0);
        // Every visible pixel has the icon colour (straight alpha); edges are
        // antialiased.
        let p = icon_pixels(&gfx, icons::PLAY, 32, color).expect("pixels");
        assert_eq!(p.len(), 32 * 32);
        assert_eq!(px(&p, 32, 12, 16), opaque);
        assert_eq!(px(&p, 32, 4, 16), 0);
        for &v in p.iter().filter(|v| *v >> 24 >= 0x80) {
            let d = |s: u32| ((v >> s) & 0xFF).abs_diff((rgb >> s) & 0xFF);
            assert!(d(16) <= 2 && d(8) <= 2 && d(0) <= 2, "{v:08X}");
        }
        assert!(p.iter().any(|v| (1..0xFF).contains(&(v >> 24))));
        // The light taskbar's dark icons.
        let dark = icon_color(true);
        let p = icon_pixels(&gfx, icons::PLAY, 16, dark).expect("pixels");
        assert_eq!(px(&p, 16, 6, 8), 0xFF00_0000 | dark.to_rgb());
    }

    #[test]
    fn icon_sets_become_icon_handles() {
        let _com = ComGuard::mta();
        let gfx = Gfx::new().expect("gfx");
        // Off-screen icon handles only; no taskbar button is involved.
        for (size, light) in [(16, false), (20, true), (32, false)] {
            let set = IconSet::render(&gfx, size, light).expect("icons");
            assert_eq!((set.size, set.light), (size, light));
            let b = set.buttons(thumbs(&demo(PlayStatus::Playing)));
            assert_eq!(b.map(|b| b.tip), ["Previous", "Pause", "Next"]);
            assert_eq!(
                b.map(|b| b.id),
                [THUMB_PREVIOUS, THUMB_PLAY_PAUSE, THUMB_NEXT].map(u32::from)
            );
            let b = set.buttons(thumbs(&stopped_empty()));
            assert_eq!(b.map(|b| b.tip), ["Previous", "Play", "Next"]);
            assert!(b.iter().all(|b| !b.enabled));
        }
    }
}

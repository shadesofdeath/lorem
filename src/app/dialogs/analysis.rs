//! Analysis results window: BPM and key (Faz 44: Library › Tagging › Analyze BPM
//! and key…) and the ReplayGain scan (Faz 46: Library › ReplayGain › Scan as tracks
//! / albums, with sample and true peak and the loudness range). It opens when the
//! job starts and fills in as the files are done: the progress under the table
//! (and in the status bar), then every track's values. Nothing is written until
//! Write tags; Close (or Esc) discards the results and stops a running job.

use super::{Action, Buttons, DialogWin, Env};
use crate::audio::bpmkey::{self, Analysis};
use crate::audio::replaygain::{self, Values};
use crate::geom::{px, Rect};
use crate::library::musickey;
use crate::library::track::TrackInfo;
use crate::sys::d2d::{Align, BitmapTarget, Canvas, Gfx};
use crate::sys::window::{self, Event, MouseButton, WindowId};
use crate::sys::SysResult;
use crate::tags::read::{BPM, INITIAL_KEY};
use crate::tags::write::Edit;
use crate::ui::draw::{font, Ctx, W_REGULAR, W_SEMIBOLD};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, ButtonLook, CheckLook, BUTTON_H, CHECK_BOX, CHECK_ROW};
use crate::ui::widgets::linelist::{LineList, Press};
use crate::{t, tn};
use std::path::Path;
use std::sync::Arc;

const PAD: i32 = 12;
/// Smallest client size at 96 DPI.
const MIN: (i32, i32) = (480, 320);
const HEADER_H: i32 = 22;
const LINE_H: i32 = 18;
const CELL_PAD: i32 = 6;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;

/// What the window shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Tempo and key (Faz 44).
    BpmKey,
    /// ReplayGain values (Faz 46); `albums`: scanned as albums.
    Loudness { albums: bool },
}

impl Kind {
    /// Client size at 96 DPI.
    fn size(self) -> (i32, i32) {
        match self {
            Kind::BpmKey => (640, 440),
            Kind::Loudness { albums: false } => (720, 460),
            Kind::Loudness { albums: true } => (880, 460),
        }
    }

    fn title(self) -> &'static str {
        match self {
            Kind::BpmKey => t!("dialog.analysis.title"),
            Kind::Loudness { .. } => t!("dialog.analysis.rg_title"),
        }
    }

    fn heading(self) -> &'static str {
        match self {
            Kind::BpmKey => t!("dialog.analysis.heading"),
            Kind::Loudness { .. } => t!("dialog.analysis.rg_heading"),
        }
    }

    /// The columns: label, width at 96 DPI (0: the rest) and alignment.
    fn columns(self) -> Vec<(&'static str, i32, Align)> {
        let mut v = vec![(t!("dialog.analysis.col_track"), 0, Align::Left)];
        match self {
            Kind::BpmKey => v.extend([
                (t!("dialog.analysis.col_bpm"), 64, Align::Right),
                (t!("dialog.analysis.col_key"), 128, Align::Left),
            ]),
            Kind::Loudness { albums } => {
                v.extend([
                    (t!("dialog.analysis.col_gain"), 84, Align::Right),
                    (t!("dialog.analysis.col_peak"), 100, Align::Right),
                    (t!("dialog.analysis.col_true_peak"), 104, Align::Right),
                    (t!("dialog.analysis.col_lra"), 68, Align::Right),
                ]);
                if albums {
                    v.extend([
                        (t!("dialog.analysis.col_album_gain"), 100, Align::Right),
                        (t!("dialog.analysis.col_album_lra"), 84, Align::Right),
                    ]);
                }
            }
        }
        v
    }
}

/// One file's result.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Bpm(Analysis),
    Loudness {
        track: Values,
        album: Option<Values>,
    },
}

impl Outcome {
    /// Something to write.
    fn found(&self) -> bool {
        match self {
            Outcome::Bpm(a) => a.bpm.is_some() || a.key.is_some(),
            Outcome::Loudness { .. } => true,
        }
    }
}

/// Write tags (default), Close.
fn button_labels() -> [&'static str; 2] {
    [t!("dialog.analysis.write"), t!("dialog.analysis.close")]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    List,
    Check,
    Stop,
    Button(usize),
}

/// Where the job is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Running,
    /// Stopped before the end: what was done can still be written.
    Stopped,
    Done,
}

#[derive(Clone, Debug, Default)]
struct Layout {
    header: Rect,
    table_header: Rect,
    /// x and width of each column.
    cols: Vec<(i32, i32)>,
    /// "Use true peak for peak tags" row and its clickable part (ReplayGain).
    check: Rect,
    check_hit: Rect,
    status: Rect,
    stop: Rect,
}

pub struct AnalysisDialog {
    pub d: DialogWin,
    kind: Kind,
    tracks: Vec<Arc<TrackInfo>>,
    results: Vec<Option<Result<Outcome, String>>>,
    done: usize,
    phase: Phase,
    /// ReplayGain: the peak tags take the true peak.
    true_peak: bool,
    list: LineList,
    buttons: Buttons,
    focus: Focus,
    cues: bool,
    stop_hover: bool,
    stop_pressed: bool,
    check_hover: bool,
    l: Layout,
}

impl AnalysisDialog {
    /// The window for `tracks`, the job running; `true_peak`: the ReplayGain
    /// option's state (`playback.rg_true_peak_tags`).
    pub fn open(
        owner: WindowId,
        env: &Env,
        kind: Kind,
        tracks: Vec<Arc<TrackInfo>>,
        true_peak: bool,
    ) -> Option<AnalysisDialog> {
        let d = DialogWin::create(owner, kind.title(), kind.size(), MIN, true, env.t)?;
        let n = tracks.len();
        let mut dlg = AnalysisDialog {
            d,
            kind,
            tracks,
            results: vec![None; n],
            done: 0,
            phase: Phase::Running,
            true_peak,
            list: LineList::new(None),
            buttons: Buttons::new(&button_labels(), Some(0)),
            focus: Focus::List,
            cues: false,
            stop_hover: false,
            stop_pressed: false,
            check_hover: false,
            l: Layout::default(),
        };
        dlg.list.set_len(n);
        if n > 0 {
            dlg.list.select(0);
        }
        dlg.layout(env);
        dlg.update_buttons();
        dlg.d.win.show(window::Show::Normal);
        dlg.d.win.focus();
        Some(dlg)
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    pub fn activate(&self) {
        self.d.win.bring_to_front();
        self.d.win.focus();
    }

    pub fn running(&self) -> bool {
        self.phase == Phase::Running
    }

    /// The tracks the window is about, in the job's order.
    pub fn tracks(&self) -> &[Arc<TrackInfo>] {
        &self.tracks
    }

    pub fn retheme(&mut self, env: &Env) {
        self.d.retheme(env.t);
        self.relabel(env);
    }

    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(self.kind.title());
        self.buttons.labels = button_labels().to_vec();
        self.layout(env);
        self.d.win.invalidate();
    }

    /// File `index` is done (`done` of the total so far).
    pub fn progress(&mut self, done: usize, last: Option<(usize, Result<Outcome, String>)>) {
        self.done = done;
        if let Some((i, r)) = last {
            if let Some(slot) = self.results.get_mut(i) {
                *slot = Some(r);
            }
        }
        self.d.win.invalidate();
    }

    /// The job ended with these results (one per track).
    pub fn finish(&mut self, results: Vec<Result<Outcome, String>>) {
        for (slot, r) in self.results.iter_mut().zip(results) {
            *slot = Some(r);
        }
        self.done = self.tracks.len();
        self.phase = Phase::Done;
        self.update_buttons();
        self.d.win.invalidate();
    }

    /// The job was stopped; the results so far stay.
    pub fn stopped(&mut self) {
        if self.phase == Phase::Running {
            self.phase = Phase::Stopped;
            if self.focus == Focus::Stop {
                self.focus = Focus::List;
            }
            self.update_buttons();
            self.d.win.invalidate();
        }
    }

    fn found(&self) -> usize {
        self.results
            .iter()
            .filter(|r| matches!(r, Some(Ok(o)) if o.found()))
            .count()
    }

    fn update_buttons(&mut self) {
        let can_write = self.phase != Phase::Running && self.found() > 0;
        self.buttons.disabled = vec![!can_write, false];
        self.buttons.default = Some(if can_write { 0 } else { 1 });
        if self.focus == Focus::Button(0) && !can_write {
            self.focus = Focus::Button(1);
        }
    }

    /// The tag edits for the tracks with a result: `BPM` and `INITIALKEY` (in the
    /// chosen notation), or the `REPLAYGAIN_*` values.
    pub fn batch(&self) -> crate::app::tagger::Batch {
        batch(
            &self.tracks,
            &self.results,
            musickey::notation(),
            self.true_peak,
        )
    }

    fn layout(&mut self, env: &Env) {
        let s = self.d.scale;
        self.l = layout(
            env.gfx,
            s,
            self.kind,
            (self.d.w, self.d.h),
            &mut self.list,
            &mut self.buttons,
        );
    }

    fn press(&mut self, i: usize, out: &mut Vec<Action>) {
        if self.buttons.disabled.get(i).copied().unwrap_or(true) {
            return;
        }
        if i == 0 {
            out.push(Action::WriteTags(self.batch()));
        }
        out.push(Action::Close);
    }

    fn toggle(&mut self, out: &mut Vec<Action>) {
        self.true_peak = !self.true_peak;
        out.push(Action::RgTruePeakTags(self.true_peak));
        self.d.win.invalidate();
    }

    fn has_check(&self) -> bool {
        matches!(self.kind, Kind::Loudness { .. })
    }

    fn order(&self) -> Vec<Focus> {
        let mut v = vec![Focus::List];
        if self.has_check() {
            v.push(Focus::Check);
        }
        if self.phase == Phase::Running {
            v.push(Focus::Stop);
        }
        for i in 0..2 {
            if !self.buttons.disabled.get(i).copied().unwrap_or(false) {
                v.push(Focus::Button(i));
            }
        }
        v
    }

    fn next_focus(&mut self, back: bool) {
        self.cues = true;
        let order = self.order();
        let n = order.len();
        let cur = order.iter().position(|f| *f == self.focus).unwrap_or(0);
        let next = if back {
            (cur + n - 1) % n
        } else {
            (cur + 1) % n
        };
        if let Some(&f) = order.get(next) {
            self.focus = f;
        }
        self.d.win.invalidate();
    }

    pub fn on_event(&mut self, env: &Env, ev: Event, out: &mut Vec<Action>) -> Option<isize> {
        match ev {
            Event::Paint => {
                self.paint(env);
                Some(0)
            }
            Event::Size {
                w, h, minimized, ..
            } => {
                if !minimized {
                    self.d.resized(w, h);
                    self.layout(env);
                }
                Some(0)
            }
            Event::DpiChanged { dpi } => {
                self.d.scale = dpi as f32 / 96.0;
                self.retheme(env);
                None
            }
            Event::KeyDown { vk, mods, .. } => {
                match vk {
                    VK_ESCAPE => out.push(Action::Close),
                    VK_TAB => self.next_focus(mods.shift),
                    VK_RETURN | VK_SPACE => match self.focus {
                        Focus::Button(i) => self.press(i, out),
                        Focus::Stop => out.push(Action::AnalysisStop),
                        Focus::Check if vk == VK_SPACE => self.toggle(out),
                        Focus::List | Focus::Check if vk == VK_RETURN => {
                            if let Some(i) = self.buttons.default {
                                self.press(i, out);
                            }
                        }
                        Focus::List | Focus::Check => {}
                    },
                    _ => {
                        if self.focus == Focus::List && self.list.key(vk) {
                            self.cues = true;
                            self.d.win.invalidate();
                        }
                    }
                }
                Some(0)
            }
            Event::Wheel { delta, .. } => {
                self.list.wheel(delta, window::wheel_scroll_lines());
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                let mut changed = self.buttons.hover_at(x, y);
                changed |= self.list.mouse_move(x, y);
                let sh = self.phase == Phase::Running && self.l.stop.contains(x, y);
                changed |= sh != self.stop_hover;
                self.stop_hover = sh;
                let ch = self.has_check() && self.l.check_hit.contains(x, y);
                changed |= ch != self.check_hover;
                self.check_hover = ch;
                if changed {
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseLeave => {
                self.buttons.hover = None;
                self.stop_hover = false;
                self.check_hover = false;
                self.list.mouse_leave();
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseDown {
                button: MouseButton::Left,
                x,
                y,
                ..
            } => {
                if let Some(i) = self.buttons.at(x, y) {
                    self.buttons.pressed = Some(i);
                    self.buttons.hover = Some(i);
                    self.d.win.set_capture();
                    self.focus = Focus::Button(i);
                } else if self.phase == Phase::Running && self.l.stop.contains(x, y) {
                    self.stop_pressed = true;
                    self.d.win.set_capture();
                    self.focus = Focus::Stop;
                } else if self.has_check() && self.l.check_hit.contains(x, y) {
                    self.focus = Focus::Check;
                    self.toggle(out);
                } else if self.list.rect.contains(x, y) {
                    if matches!(self.list.mouse_down(x, y), Press::Thumb) {
                        self.d.win.set_capture();
                    }
                    self.focus = Focus::List;
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseUp {
                button: MouseButton::Left,
                x,
                y,
                ..
            } => {
                window::WindowId::release_capture();
                self.list.mouse_up();
                if self.stop_pressed {
                    self.stop_pressed = false;
                    if self.phase == Phase::Running && self.l.stop.contains(x, y) {
                        out.push(Action::AnalysisStop);
                    }
                } else if let Some(i) = self.buttons.release(x, y) {
                    self.press(i, out);
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::CaptureLost => {
                self.buttons.pressed = None;
                self.stop_pressed = false;
                self.list.mouse_up();
                self.d.win.invalidate();
                Some(0)
            }
            Event::SetFocus | Event::KillFocus => {
                self.d.win.invalidate();
                Some(0)
            }
            Event::Close => {
                out.push(Action::Close);
                Some(0)
            }
            _ => None,
        }
    }

    fn paint(&mut self, env: &Env) {
        let window_focus = self.d.win.has_focus();
        let focused = |f: Focus| self.cues && window_focus && self.focus == f;
        let rows = rows(self.kind, &self.tracks, &self.results, &self.list);
        let p = Paint {
            kind: self.kind,
            l: &self.l,
            list: &self.list,
            rows: &rows,
            summary: tn!("common.tracks", self.tracks.len()),
            status: status(
                self.kind,
                self.phase,
                self.done,
                self.tracks.len(),
                &self.results,
            ),
            check: self.has_check().then_some(CheckLook {
                checked: self.true_peak,
                hover: self.check_hover,
                focused: focused(Focus::Check),
                disabled: false,
            }),
            stop: (self.phase == Phase::Running).then_some(ButtonLook {
                hover: self.stop_hover,
                pressed: self.stop_pressed,
                focused: focused(Focus::Stop),
                default: false,
                disabled: false,
            }),
            buttons: &self.buttons,
            focus: window_focus.then_some(self.focus),
            cues: self.cues,
            size: (self.d.w, self.d.h),
            scale: self.d.scale,
        };
        self.d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

/// The tag edits of `results` for `tracks`.
fn batch(
    tracks: &[Arc<TrackInfo>],
    results: &[Option<Result<Outcome, String>>],
    notation: crate::config::settings::KeyNotation,
    true_peak: bool,
) -> crate::app::tagger::Batch {
    tracks
        .iter()
        .zip(results)
        .filter_map(|(t, r)| {
            let Some(Ok(o)) = r else {
                return None;
            };
            let mut edits = Vec::new();
            match o {
                Outcome::Bpm(a) => {
                    if let Some(bpm) = a.bpm {
                        edits.push(Edit::Set {
                            name: BPM.into(),
                            values: vec![bpmkey::bpm_tag_text(bpm, Path::new(&t.path))],
                        });
                    }
                    if let Some(key) = a.key {
                        edits.push(Edit::Set {
                            name: INITIAL_KEY.into(),
                            values: vec![key.tag_text(notation)],
                        });
                    }
                }
                Outcome::Loudness { track, album } => edits.push(Edit::ReplayGain {
                    track: Some(track.texts(true_peak)),
                    album: album.map(|a| a.texts(true_peak)),
                }),
            }
            (!edits.is_empty()).then(|| (t.path.clone(), edits))
        })
        .collect()
}

fn layout(
    gfx: &Gfx,
    s: f32,
    kind: Kind,
    (w, h): (i32, i32),
    list: &mut LineList,
    buttons: &mut Buttons,
) -> Layout {
    let pad = px(PAD, s);
    let bh = px(BUTTON_H, s);
    let line_h = px(LINE_H, s);
    let inner_w = (w - 2 * pad).max(0);
    let header = Rect::new(pad, pad, inner_w, px(22, s));
    let buttons_r = Rect::new(pad, h - pad - bh, inner_w, bh);
    let status = Rect::new(pad, buttons_r.y - px(8, s) - line_h, inner_w, line_h);
    let (check, check_hit, list_bottom) = match kind {
        Kind::Loudness { .. } => {
            let row = Rect::new(pad, status.y - px(CHECK_ROW, s), inner_w, px(CHECK_ROW, s));
            // As `controls::draw_checkbox` lays the box and its label out.
            let label = gfx.measure(t!("dialog.analysis.true_peak_tags"), font(s, W_REGULAR));
            let hit_w = px(CHECK_BOX, s) + px(6, s) + label.ceil() as i32 + px(2, s);
            let hit = Rect::new(row.x, row.y, hit_w.min(inner_w), row.h);
            (row, hit, row.y - px(4, s))
        }
        Kind::BpmKey => (Rect::default(), Rect::default(), status.y - px(6, s)),
    };
    let table_header = Rect::new(pad, header.bottom() + px(8, s), inner_w, px(HEADER_H, s));
    let top = table_header.bottom() - 1;
    list.set_rect(Rect::new(pad, top, inner_w, (list_bottom - top).max(0)), s);
    let widths: Vec<i32> = kind.columns().iter().map(|(_, w, _)| px(*w, s)).collect();
    let fixed: i32 = widths.iter().sum();
    let mut x = pad;
    let cols = widths
        .iter()
        .map(|&cw| {
            let cw = if cw == 0 {
                (inner_w - fixed).max(0)
            } else {
                cw
            };
            let col = (x, cw);
            x += cw;
            col
        })
        .collect();
    buttons.layout(gfx, buttons_r, s);
    let stop_label = t!("dialog.analysis.stop");
    Layout {
        header,
        table_header,
        cols,
        check,
        check_hit,
        status,
        stop: Rect::new(
            pad,
            buttons_r.y,
            controls::button_width(gfx, stop_label, s),
            bh,
        ),
    }
}

/// One table row: its cells, and whether the row is an error (the reason in the
/// secondary colour, spanning every column after the track).
type Row = (Vec<String>, bool);

/// The cells of `o` after the track name.
fn cells(o: &Outcome, albums: bool, notation: crate::config::settings::KeyNotation) -> Vec<String> {
    let none = || "\u{2014}".to_string();
    match o {
        Outcome::Bpm(a) => vec![
            a.bpm.map_or_else(none, bpmkey::format_bpm_exact),
            a.key.map_or_else(none, |k| k.shown(notation)),
        ],
        Outcome::Loudness { track, album } => {
            let mut v = vec![
                replaygain::format_gain(track.gain_db),
                replaygain::format_dbfs(track.sample_peak_db()),
                replaygain::format_dbtp(track.true_peak_db()),
                replaygain::format_lra(track.lra),
            ];
            if albums {
                v.push(album.map_or_else(none, |a| replaygain::format_gain(a.gain_db)));
                v.push(album.map_or_else(none, |a| replaygain::format_lra(a.lra)));
            }
            v
        }
    }
}

/// The visible rows (from the list's first visible row).
fn rows(
    kind: Kind,
    tracks: &[Arc<TrackInfo>],
    results: &[Option<Result<Outcome, String>>],
    list: &LineList,
) -> Vec<Row> {
    let notation = musickey::notation();
    let albums = matches!(kind, Kind::Loudness { albums: true });
    list.visible()
        .iter()
        .filter_map(|(i, _)| {
            let t = tracks.get(*i)?;
            let name = crate::app::dialogs::convert::track_name(t);
            Some(match results.get(*i).and_then(Option::as_ref) {
                None => (vec![name, "\u{2026}".into()], false),
                Some(Ok(o)) => {
                    let mut v = vec![name];
                    v.extend(cells(o, albums, notation));
                    (v, false)
                }
                Some(Err(e)) => (
                    vec![name, t!("dialog.analysis.skipped_row", reason = e)],
                    true,
                ),
            })
        })
        .collect()
}

/// Progress while running; then how many have values and how many were skipped.
fn status(
    kind: Kind,
    phase: Phase,
    done: usize,
    total: usize,
    results: &[Option<Result<Outcome, String>>],
) -> String {
    let skipped = results.iter().filter(|r| matches!(r, Some(Err(_)))).count();
    let ok = results
        .iter()
        .filter(|r| matches!(r, Some(Ok(o)) if o.found()))
        .count();
    let bpm = kind == Kind::BpmKey;
    let mut s = match phase {
        Phase::Running if bpm => t!("dialog.analysis.running", done = done, total = total),
        Phase::Running => t!("dialog.analysis.rg_running", done = done, total = total),
        Phase::Stopped => t!("dialog.analysis.stopped", done = done, total = total),
        Phase::Done if bpm => tn!("dialog.analysis.analysed", ok),
        Phase::Done => tn!("dialog.analysis.rg_scanned", ok),
    };
    if phase != Phase::Running && skipped > 0 {
        s.push_str(" \u{00B7} ");
        s.push_str(&tn!("dialog.analysis.skipped", skipped));
    }
    if phase != Phase::Running && ok > 0 {
        s.push_str(" \u{00B7} ");
        s.push_str(t!("dialog.analysis.write_hint"));
    }
    s
}

struct Paint<'a> {
    kind: Kind,
    l: &'a Layout,
    list: &'a LineList,
    rows: &'a [Row],
    summary: String,
    status: String,
    /// The true peak option (ReplayGain).
    check: Option<CheckLook>,
    /// The Stop button while the job runs.
    stop: Option<ButtonLook>,
    buttons: &'a Buttons,
    focus: Option<Focus>,
    cues: bool,
    size: (i32, i32),
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let cx = Ctx::new(c, t, p.scale);
    let s = p.scale;
    c.fill(Rect::new(0, 0, p.size.0, p.size.1), t.chrome_bg);
    c.text(
        p.kind.heading(),
        p.l.header,
        &cx.style_w(t.text, W_SEMIBOLD),
    );
    c.text(
        &p.summary,
        p.l.header,
        &cx.style(t.text_secondary).align(Align::Right),
    );
    let pad = px(CELL_PAD, s);
    let h = p.l.table_header;
    c.fill(h, t.header_bg);
    c.frame(h, t.line, 1);
    let columns = p.kind.columns();
    for (i, (label, _, align)) in columns.iter().enumerate() {
        let Some(&(x, w)) = p.l.cols.get(i) else {
            continue;
        };
        if i > 0 {
            c.vline(x, h.y + 1, h.h - 2, t.line_header);
        }
        let r = Rect::new(x + pad, h.y, (w - 2 * pad).max(0), h.h);
        c.text(label, r, &cx.style(t.text_header).align(*align));
    }
    let first = p.list.visible().first().map_or(0, |(i, _)| *i);
    let cols = &p.l.cols;
    p.list.draw_rows(
        &cx,
        p.focus == Some(Focus::List),
        |i, r, main_c, second_c| {
            let Some((cells, error)) = p.rows.get(i.wrapping_sub(first)) else {
                return;
            };
            let cell = |k: usize| {
                let (x, w) = cols.get(k).copied().unwrap_or_default();
                Rect::new(x + pad, r.y, (w - 2 * pad).max(0), r.h)
            };
            for (k, text) in cells.iter().enumerate() {
                if k == 0 {
                    c.text(text, cell(0), &cx.style(main_c));
                } else if *error {
                    // The reason spans the value columns.
                    let x = cols.get(1).map_or(0, |c| c.0);
                    let right = cols.last().map_or(0, |c| c.0 + c.1);
                    let span = Rect::new(x + pad, r.y, (right - x - 2 * pad).max(0), r.h);
                    c.text(text, span, &cx.style(second_c));
                } else {
                    let align = columns.get(k).map_or(Align::Left, |c| c.2);
                    let style = cx.style(main_c).align(align).tnum(align == Align::Right);
                    c.text(text, cell(k), &style);
                }
            }
        },
    );
    if let Some(look) = p.check {
        controls::draw_checkbox(&cx, p.l.check, t!("dialog.analysis.true_peak_tags"), look);
    }
    cx.text(&p.status, p.l.status, t.text_secondary);
    if let Some(look) = p.stop {
        controls::draw_button(&cx, p.l.stop, t!("dialog.analysis.stop"), look);
    }
    let button_focus = match p.focus {
        Some(Focus::Button(i)) if p.cues => Some(i),
        _ => None,
    };
    p.buttons.draw(&cx, button_focus);
}

/// Snapshot mode: the window of `kind` over `tracks` with `results`; `running`
/// shows the job half way; `true_peak`: the ReplayGain option.
fn snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    kind: Kind,
    tracks: &[Arc<TrackInfo>],
    results: &[Result<Outcome, String>],
    (running, true_peak): (bool, bool),
) -> SysResult<BitmapTarget> {
    let size = kind.size();
    let (w, h) = (px(size.0, scale), px(size.1, scale));
    let n = tracks.len();
    let shown = if running { n / 2 } else { n };
    let mut all: Vec<Option<Result<Outcome, String>>> =
        results.iter().take(shown).cloned().map(Some).collect();
    all.resize(n, None);
    let mut list = LineList::new(None);
    list.set_len(n);
    if n > 0 {
        list.select(0);
    }
    let mut buttons = Buttons::new(&button_labels(), Some(0));
    let l = layout(gfx, scale, kind, (w, h), &mut list, &mut buttons);
    let phase = if running { Phase::Running } else { Phase::Done };
    buttons.disabled = vec![running, false];
    buttons.default = Some(if running { 1 } else { 0 });
    let rows = rows(kind, tracks, &all, &list);
    let p = Paint {
        kind,
        l: &l,
        list: &list,
        rows: &rows,
        summary: tn!("common.tracks", n),
        status: status(kind, phase, shown, n, &all),
        check: matches!(kind, Kind::Loudness { .. }).then_some(CheckLook {
            checked: true_peak,
            ..CheckLook::default()
        }),
        stop: running.then_some(ButtonLook::default()),
        buttons: &buttons,
        focus: Some(Focus::List),
        cues: false,
        size: (w, h),
        scale,
    };
    let target = gfx.bitmap_target(w as u32, h as u32)?;
    target.draw(gfx, |c| paint(c, t, &p))?;
    Ok(target)
}

/// Snapshot mode (`--dialog bpm-key[:running]`, Faz 44; `--dialog
/// replaygain[:albums|running|truepeak]`, Faz 46): the demo playlist's tracks
/// with made-up results (one file that cannot be read; one without a key).
pub fn demo_snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    tracks: &[TrackInfo],
    loudness: bool,
    page: &str,
) -> SysResult<BitmapTarget> {
    const BPMS: [f64; 8] = [128.0, 92.4, 174.0, 120.0, 86.1, 140.0, 104.5, 124.0];
    const KEYS: [&str; 8] = ["Am", "C", "F#m", "Eb", "Bbm", "G", "Dm", "E"];
    let page = page.trim().to_ascii_lowercase();
    let tracks: Vec<Arc<TrackInfo>> = tracks.iter().cloned().map(Arc::new).collect();
    let kind = if loudness {
        Kind::Loudness {
            albums: page == "albums" || page == "truepeak",
        }
    } else {
        Kind::BpmKey
    };
    // Two albums of the demo playlist, louder the second.
    let album = |i: usize| Values {
        gain_db: if i < 10 { -7.84 } else { -4.12 },
        sample_peak: if i < 10 { 0.988_1 } else { 0.912_4 },
        true_peak: if i < 10 { 1.057_9 } else { 0.944_2 },
        lra: if i < 10 { 7.9 } else { 11.3 },
    };
    let results: Vec<Result<Outcome, String>> = (0..tracks.len())
        .map(|i| match (loudness, i) {
            (_, 4) => Err(t!("error.not_measured").to_string()),
            (false, 7) => Ok(Outcome::Bpm(Analysis {
                bpm: Some(BPMS[i % 8]),
                key: None,
            })),
            (false, _) => Ok(Outcome::Bpm(Analysis {
                bpm: Some(BPMS[i % 8] + (i / 8) as f64 * 3.0),
                key: musickey::Key::parse(KEYS[(i + i / 8) % 8]),
            })),
            (true, _) => {
                let f = (i % 7) as f64;
                Ok(Outcome::Loudness {
                    track: Values {
                        gain_db: -8.6 + f * 0.83,
                        sample_peak: 0.71 + f * 0.045,
                        true_peak: 0.73 + f * 0.052,
                        lra: 4.2 + f * 1.1,
                    },
                    album: matches!(kind, Kind::Loudness { albums: true }).then(|| album(i)),
                })
            }
        })
        .collect();
    snapshot(
        gfx,
        t,
        scale,
        kind,
        &tracks,
        &results,
        (page == "running", page == "truepeak"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::settings::KeyNotation;
    use crate::library::musickey::Key;

    fn track(path: &str) -> Arc<TrackInfo> {
        Arc::new(TrackInfo {
            path: path.into(),
            ..Default::default()
        })
    }

    #[test]
    fn batch_writes_only_results() {
        let tracks = vec![track(r"C:\a.flac"), track(r"C:\b.mp3"), track(r"C:\c.flac")];
        let results = vec![
            Some(Ok(Outcome::Bpm(Analysis {
                bpm: Some(120.5),
                key: Key::parse("Am"),
            }))),
            Some(Ok(Outcome::Bpm(Analysis {
                bpm: Some(120.5),
                key: None,
            }))),
            Some(Err("silence".into())),
        ];
        let b = batch(&tracks, &results, KeyNotation::Camelot, false);
        assert_eq!(b.len(), 2);
        assert_eq!(
            b[0].1,
            vec![
                Edit::Set {
                    name: "BPM".into(),
                    values: vec!["120.5".into()]
                },
                Edit::Set {
                    name: "INITIALKEY".into(),
                    values: vec!["8A".into()]
                }
            ]
        );
        assert_eq!(
            b[1].1,
            vec![Edit::Set {
                name: "BPM".into(),
                values: vec!["121".into()]
            }]
        );
        let b = batch(&tracks[..1], &results[..1], KeyNotation::Standard, false);
        assert!(matches!(&b[0].1[1], Edit::Set { values, .. } if values == &["Am"]));
    }

    /// Faz 46: the peak tags take the sample peak unless the option says true peak.
    #[test]
    fn replaygain_batch_follows_the_true_peak_option() {
        let v = Values {
            gain_db: -6.534,
            sample_peak: 0.988_123_4,
            true_peak: 1.05,
            lra: 6.0,
        };
        let tracks = vec![track(r"C:\a.flac"), track(r"C:\b.flac")];
        let results = vec![
            Some(Ok(Outcome::Loudness {
                track: v,
                album: Some(v),
            })),
            Some(Ok(Outcome::Loudness {
                track: v,
                album: None,
            })),
        ];
        let b = batch(&tracks, &results, KeyNotation::Standard, false);
        let pair = |g: &str, p: &str| Some((g.to_string(), p.to_string()));
        assert_eq!(
            b[0].1,
            vec![Edit::ReplayGain {
                track: pair("-6.53 dB", "0.988123"),
                album: pair("-6.53 dB", "0.988123"),
            }]
        );
        assert_eq!(
            b[1].1,
            vec![Edit::ReplayGain {
                track: pair("-6.53 dB", "0.988123"),
                album: None,
            }]
        );
        let b = batch(&tracks, &results, KeyNotation::Standard, true);
        assert_eq!(
            b[0].1,
            vec![Edit::ReplayGain {
                track: pair("-6.53 dB", "1.050000"),
                album: pair("-6.53 dB", "1.050000"),
            }]
        );
        let Some(Ok(first)) = &results[0] else {
            panic!("a result");
        };
        let cells = cells(first, true, KeyNotation::Standard);
        assert_eq!(
            cells,
            [
                "-6.53 dB",
                "-0.10 dBFS",
                "+0.42 dBTP",
                "6.0 LU",
                "-6.53 dB",
                "6.0 LU"
            ]
        );
    }

    #[test]
    fn status_texts() {
        let ok = Some(Ok(Outcome::Bpm(Analysis {
            bpm: Some(128.0),
            key: None,
        })));
        let results = vec![ok.clone(), Some(Err("x".into())), None];
        let k = Kind::BpmKey;
        assert_eq!(
            status(k, Phase::Running, 2, 3, &results),
            "Analyzing: 2 of 3"
        );
        assert!(status(k, Phase::Done, 3, 3, &results).starts_with("1 track analyzed · 1 skipped"));
        assert!(status(k, Phase::Stopped, 2, 3, &results).starts_with("Stopped after 2 of 3"));
        let rg = Kind::Loudness { albums: false };
        assert_eq!(
            status(rg, Phase::Running, 1, 3, &results),
            "Scanning: 1 of 3"
        );
    }
}

//! Analysis results window (Faz 44: Library › Tagging › Analyze BPM and key…).
//! It opens when the analysis starts and fills in as the files are done: the
//! progress under the table (and in the status bar), then every track's tempo and
//! key. Nothing is written until Write tags; Close (or Esc) discards the results
//! and stops a running analysis.

use super::{Action, Buttons, DialogWin, Env};
use crate::audio::bpmkey::{self, Analysis};
use crate::geom::{px, Rect};
use crate::library::musickey;
use crate::library::track::TrackInfo;
use crate::sys::d2d::{Align, BitmapTarget, Canvas, Gfx};
use crate::sys::window::{self, Event, MouseButton, WindowId};
use crate::sys::SysResult;
use crate::tags::read::{BPM, INITIAL_KEY};
use crate::tags::write::Edit;
use crate::ui::draw::{Ctx, W_SEMIBOLD};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, ButtonLook, BUTTON_H};
use crate::ui::widgets::linelist::{LineList, Press};
use crate::{t, tn};
use std::path::Path;
use std::sync::Arc;

const PAD: i32 = 12;
/// Client size at 96 DPI, and the smallest.
const SIZE: (i32, i32) = (640, 440);
const MIN: (i32, i32) = (480, 320);
const HEADER_H: i32 = 22;
const LINE_H: i32 = 18;
const CELL_PAD: i32 = 6;
/// Widths of the BPM and key columns at 96 DPI (the track takes the rest).
const BPM_W: i32 = 64;
const KEY_W: i32 = 128;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;

/// Write tags (default), Close.
fn button_labels() -> [&'static str; 2] {
    [t!("dialog.analysis.write"), t!("dialog.analysis.close")]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Focus {
    List,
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
    /// x and width of the track, BPM and key columns.
    cols: [(i32, i32); 3],
    status: Rect,
    stop: Rect,
}

pub struct AnalysisDialog {
    pub d: DialogWin,
    tracks: Vec<Arc<TrackInfo>>,
    results: Vec<Option<Result<Analysis, String>>>,
    done: usize,
    phase: Phase,
    list: LineList,
    buttons: Buttons,
    focus: Focus,
    cues: bool,
    stop_hover: bool,
    stop_pressed: bool,
    l: Layout,
}

impl AnalysisDialog {
    /// The window for `tracks`, analysis running.
    pub fn open(owner: WindowId, env: &Env, tracks: Vec<Arc<TrackInfo>>) -> Option<AnalysisDialog> {
        let d = DialogWin::create(owner, t!("dialog.analysis.title"), SIZE, MIN, true, env.t)?;
        let n = tracks.len();
        let mut dlg = AnalysisDialog {
            d,
            tracks,
            results: vec![None; n],
            done: 0,
            phase: Phase::Running,
            list: LineList::new(None),
            buttons: Buttons::new(&button_labels(), Some(0)),
            focus: Focus::List,
            cues: false,
            stop_hover: false,
            stop_pressed: false,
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

    pub fn retheme(&mut self, env: &Env) {
        self.d.retheme(env.t);
        self.relabel(env);
    }

    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(t!("dialog.analysis.title"));
        self.buttons.labels = button_labels().to_vec();
        self.layout(env);
        self.d.win.invalidate();
    }

    /// File `index` is done (`done` of the total so far).
    pub fn progress(&mut self, done: usize, last: Option<(usize, Result<Analysis, String>)>) {
        self.done = done;
        if let Some((i, r)) = last {
            if let Some(slot) = self.results.get_mut(i) {
                *slot = Some(r);
            }
        }
        self.d.win.invalidate();
    }

    /// The job ended with these results (one per track).
    pub fn finish(&mut self, results: Vec<Result<Analysis, String>>) {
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
            .filter(|r| matches!(r, Some(Ok(a)) if a.bpm.is_some() || a.key.is_some()))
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
    /// chosen notation).
    pub fn batch(&self) -> crate::app::tagger::Batch {
        batch(&self.tracks, &self.results, musickey::notation())
    }

    fn layout(&mut self, env: &Env) {
        let s = self.d.scale;
        self.l = layout(
            env.gfx,
            s,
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

    fn order(&self) -> Vec<Focus> {
        let mut v = vec![Focus::List];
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
                        Focus::List if vk == VK_RETURN => {
                            if let Some(i) = self.buttons.default {
                                self.press(i, out);
                            }
                        }
                        Focus::List => {}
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
                if changed {
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseLeave => {
                self.buttons.hover = None;
                self.stop_hover = false;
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
        let rows = rows(&self.tracks, &self.results, &self.list);
        let p = Paint {
            l: &self.l,
            list: &self.list,
            rows: &rows,
            summary: tn!("common.tracks", self.tracks.len()),
            status: status(self.phase, self.done, self.tracks.len(), &self.results),
            stop: (self.phase == Phase::Running).then_some(ButtonLook {
                hover: self.stop_hover,
                pressed: self.stop_pressed,
                focused: self.cues && window_focus && self.focus == Focus::Stop,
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
    results: &[Option<Result<Analysis, String>>],
    notation: crate::config::settings::KeyNotation,
) -> crate::app::tagger::Batch {
    tracks
        .iter()
        .zip(results)
        .filter_map(|(t, r)| {
            let Some(Ok(a)) = r else {
                return None;
            };
            let mut edits = Vec::new();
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
            (!edits.is_empty()).then(|| (t.path.clone(), edits))
        })
        .collect()
}

fn layout(
    gfx: &Gfx,
    s: f32,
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
    let table_header = Rect::new(pad, header.bottom() + px(8, s), inner_w, px(HEADER_H, s));
    let top = table_header.bottom() - 1;
    let bottom = status.y - px(6, s);
    list.set_rect(Rect::new(pad, top, inner_w, (bottom - top).max(0)), s);
    let (bpm_w, key_w) = (px(BPM_W, s), px(KEY_W, s));
    let track_w = (inner_w - bpm_w - key_w).max(0);
    let cols = [
        (pad, track_w),
        (pad + track_w, bpm_w),
        (pad + track_w + bpm_w, key_w),
    ];
    buttons.layout(gfx, buttons_r, s);
    let stop_label = t!("dialog.analysis.stop");
    Layout {
        header,
        table_header,
        cols,
        status,
        stop: Rect::new(
            pad,
            buttons_r.y,
            controls::button_width(gfx, stop_label, s),
            bh,
        ),
    }
}

/// One table row: track, BPM, key, and whether the row is an error (secondary
/// colour, spanning BPM and key).
type Row = (String, String, String, bool);

/// The visible rows (from the list's first visible row).
fn rows(
    tracks: &[Arc<TrackInfo>],
    results: &[Option<Result<Analysis, String>>],
    list: &LineList,
) -> Vec<Row> {
    let notation = musickey::notation();
    list.visible()
        .iter()
        .filter_map(|(i, _)| {
            let t = tracks.get(*i)?;
            let name = crate::app::dialogs::convert::track_name(t);
            Some(match results.get(*i).and_then(Option::as_ref) {
                None => (name, "\u{2026}".into(), String::new(), false),
                Some(Ok(a)) => (
                    name,
                    a.bpm.map_or("\u{2014}".into(), bpmkey::format_bpm_exact),
                    a.key.map_or("\u{2014}".into(), |k| k.shown(notation)),
                    false,
                ),
                Some(Err(e)) => (
                    name,
                    t!("dialog.analysis.skipped_row", reason = e),
                    String::new(),
                    true,
                ),
            })
        })
        .collect()
}

/// Progress while running; then how many have values and how many were skipped.
fn status(
    phase: Phase,
    done: usize,
    total: usize,
    results: &[Option<Result<Analysis, String>>],
) -> String {
    let skipped = results.iter().filter(|r| matches!(r, Some(Err(_)))).count();
    let ok = results
        .iter()
        .filter(|r| matches!(r, Some(Ok(a)) if a.bpm.is_some() || a.key.is_some()))
        .count();
    let mut s = match phase {
        Phase::Running => t!("dialog.analysis.running", done = done, total = total),
        Phase::Stopped => t!("dialog.analysis.stopped", done = done, total = total),
        Phase::Done => tn!("dialog.analysis.analysed", ok),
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
    l: &'a Layout,
    list: &'a LineList,
    rows: &'a [Row],
    summary: String,
    status: String,
    /// The Stop button while the analysis runs.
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
        t!("dialog.analysis.heading"),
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
    let headers = [
        (t!("dialog.analysis.col_track"), Align::Left),
        (t!("dialog.analysis.col_bpm"), Align::Right),
        (t!("dialog.analysis.col_key"), Align::Left),
    ];
    for (i, (label, align)) in headers.iter().enumerate() {
        let (x, w) = p.l.cols[i];
        if i > 0 {
            c.vline(x, h.y + 1, h.h - 2, t.line_header);
        }
        let r = Rect::new(x + pad, h.y, (w - 2 * pad).max(0), h.h);
        c.text(label, r, &cx.style(t.text_header).align(*align));
    }
    let first = p.list.visible().first().map_or(0, |(i, _)| *i);
    let cols = p.l.cols;
    p.list.draw_rows(
        &cx,
        p.focus == Some(Focus::List),
        |i, r, main_c, second_c| {
            let Some((name, bpm, key, error)) = p.rows.get(i.wrapping_sub(first)) else {
                return;
            };
            let cell = |k: usize| {
                let (x, w) = cols[k];
                Rect::new(x + pad, r.y, (w - 2 * pad).max(0), r.h)
            };
            c.text(name, cell(0), &cx.style(main_c));
            if *error {
                let span = Rect::new(
                    cols[1].0 + pad,
                    r.y,
                    (cols[1].1 + cols[2].1 - 2 * pad).max(0),
                    r.h,
                );
                c.text(bpm, span, &cx.style(second_c));
            } else {
                c.text(
                    bpm,
                    cell(1),
                    &cx.style(main_c).align(Align::Right).tnum(true),
                );
                c.text(key, cell(2), &cx.style(main_c));
            }
        },
    );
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

/// Snapshot mode (`--dialog bpm-key[:running]`, Faz 44): the window over `tracks`
/// with `results`; `running` shows the analysis half way.
pub fn snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    tracks: &[Arc<TrackInfo>],
    results: &[Result<Analysis, String>],
    running: bool,
) -> SysResult<BitmapTarget> {
    let (w, h) = (px(SIZE.0, scale), px(SIZE.1, scale));
    let n = tracks.len();
    let shown = if running { n / 2 } else { n };
    let mut all: Vec<Option<Result<Analysis, String>>> =
        results.iter().take(shown).cloned().map(Some).collect();
    all.resize(n, None);
    let mut list = LineList::new(None);
    list.set_len(n);
    if n > 0 {
        list.select(0);
    }
    let mut buttons = Buttons::new(&button_labels(), Some(0));
    let l = layout(gfx, scale, (w, h), &mut list, &mut buttons);
    let phase = if running { Phase::Running } else { Phase::Done };
    buttons.disabled = vec![running, false];
    buttons.default = Some(if running { 1 } else { 0 });
    let rows = rows(tracks, &all, &list);
    let p = Paint {
        l: &l,
        list: &list,
        rows: &rows,
        summary: tn!("common.tracks", n),
        status: status(phase, shown, n, &all),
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

/// Snapshot mode (`--dialog bpm-key[:running]`): the demo playlist's tracks with
/// made-up results (one file that cannot be read, one without a key).
pub fn demo_snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    tracks: &[TrackInfo],
    page: &str,
) -> SysResult<BitmapTarget> {
    const BPMS: [f64; 8] = [128.0, 92.4, 174.0, 120.0, 86.1, 140.0, 104.5, 124.0];
    const KEYS: [&str; 8] = ["Am", "C", "F#m", "Eb", "Bbm", "G", "Dm", "E"];
    let tracks: Vec<Arc<TrackInfo>> = tracks.iter().cloned().map(Arc::new).collect();
    let results: Vec<Result<Analysis, String>> = (0..tracks.len())
        .map(|i| match i {
            4 => Err(t!("error.not_measured").to_string()),
            7 => Ok(Analysis {
                bpm: Some(BPMS[i % 8]),
                key: None,
            }),
            _ => Ok(Analysis {
                bpm: Some(BPMS[i % 8] + (i / 8) as f64 * 3.0),
                key: musickey::Key::parse(KEYS[(i + i / 8) % 8]),
            }),
        })
        .collect();
    snapshot(gfx, t, scale, &tracks, &results, page.trim() == "running")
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
            Some(Ok(Analysis {
                bpm: Some(120.5),
                key: Key::parse("Am"),
            })),
            Some(Ok(Analysis {
                bpm: Some(120.5),
                key: None,
            })),
            Some(Err("silence".into())),
        ];
        let b = batch(&tracks, &results, KeyNotation::Camelot);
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
        let b = batch(&tracks[..1], &results[..1], KeyNotation::Standard);
        assert!(matches!(&b[0].1[1], Edit::Set { values, .. } if values == &["Am"]));
    }

    #[test]
    fn status_texts() {
        let ok = Some(Ok(Analysis {
            bpm: Some(128.0),
            key: None,
        }));
        let results = vec![ok.clone(), Some(Err("x".into())), None];
        assert_eq!(status(Phase::Running, 2, 3, &results), "Analyzing: 2 of 3");
        assert!(status(Phase::Done, 3, 3, &results).starts_with("1 track analyzed · 1 skipped"));
        assert!(status(Phase::Stopped, 2, 3, &results).starts_with("Stopped after 2 of 3"));
    }
}

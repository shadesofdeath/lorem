//! Convert window (Faz 21, playlist context menu › Convert…). Setup: the format
//! (a lossless and a lossy row), its quality, the output folder, the file name
//! template with the first track's path as a preview and what to do with files
//! that exist. Convert starts the conversion in the window: a progress bar, the
//! files being written and the counts; then a summary with what failed and why.
//! Closing the window stops a running conversion; its unfinished files are
//! removed (see `transcode::convert`).

use super::{style_edit, Action, Buttons, DialogWin, Env};
use crate::app::converter::{Conversion, RunOptions, Tally};
use crate::geom::{px, Rect};
use crate::library::track::TrackInfo;
use crate::sys::d2d::{Align, BitmapTarget, Canvas, Gfx};
use crate::sys::edit::Edit;
use crate::sys::window::{self, Event, MouseButton, Poster, WindowId};
use crate::sys::SysResult;
use crate::transcode::convert::{self, Codec, Existing, Failure, Job, Settings};
use crate::ui::draw::{Ctx, W_SEMIBOLD};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, ButtonLook, BUTTON_H, EDIT_H};
use crate::{t, tn};
use std::path::{Path, PathBuf};

const PAD: i32 = 12;
const LABEL_W: i32 = 96;
/// Client size at 96 DPI.
const SIZE: (i32, i32) = (640, 330);
const ROW_GAP: i32 = 6;
const SEG_MIN_W: i32 = 72;
/// FLAC has nine levels: narrower buttons for the quality row.
const QUALITY_MIN_W: i32 = 36;
const SEG_GAP: i32 = 4;
const LINE_H: i32 = 18;
const BAR_H: i32 = 14;
const FOLDER_ID: u16 = 270;
const TEMPLATE_ID: u16 = 271;
const FOLDER_MAX: usize = 1024;
const TEMPLATE_MAX: usize = 512;
const EN_CHANGE: u16 = 0x0300;
const EN_SETFOCUS: u16 = 0x0100;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_LEFT: u32 = 0x25;
const VK_UP: u32 = 0x26;
const VK_RIGHT: u32 = 0x27;
const VK_DOWN: u32 = 0x28;

const LOSSLESS_ROW: usize = 0;
const LOSSY_ROW: usize = 1;
const QUALITY_ROW: usize = 2;
const EXISTING_ROW: usize = 3;
const ROWS: usize = 4;
/// Files shown while converting (one per worker, at most).
const RUNNING_LINES: usize = 4;

/// Convert, Cancel.
fn setup_labels() -> [&'static str; 2] {
    [t!("dialog.convert.convert"), t!("common.cancel")]
}

/// Stop (Stopping… once pressed).
fn running_labels(stopping: bool) -> [&'static str; 1] {
    if stopping {
        [t!("dialog.convert.stopping")]
    } else {
        [t!("dialog.convert.stop")]
    }
}

/// Open folder, Close.
fn done_labels() -> [&'static str; 2] {
    [t!("dialog.convert.open_folder"), t!("dialog.convert.close")]
}

/// The quality entry `q` of `codec` as the window shows it.
pub fn quality_label(codec: Codec, q: u32) -> String {
    match codec {
        Codec::Flac => q.to_string(),
        Codec::Wav | Codec::Alac => match q {
            0 => t!("dialog.convert.like_source").to_string(),
            32 => t!("dialog.convert.float32").to_string(),
            n => t!("dialog.convert.bits", n = n),
        },
        Codec::WavPack | Codec::Ape => match q {
            0 => t!("dialog.convert.fast").to_string(),
            1 => t!("dialog.convert.normal").to_string(),
            2 => t!("dialog.convert.high").to_string(),
            3 if codec == Codec::WavPack => t!("dialog.convert.very_high").to_string(),
            3 => t!("dialog.convert.extra_high").to_string(),
            _ => t!("dialog.convert.insane").to_string(),
        },
        _ => t!("dialog.convert.kbps", n = q),
    }
}

/// The label of the quality row: Compression level / Bit depth / Compression / Bitrate.
fn quality_row_label(codec: Codec) -> &'static str {
    match codec {
        Codec::Flac => t!("dialog.convert.level"),
        Codec::Wav | Codec::Alac => t!("dialog.convert.depth"),
        Codec::WavPack | Codec::Ape => t!("dialog.convert.compression"),
        _ => t!("dialog.convert.bitrate"),
    }
}

/// Skip, Overwrite, Keep both (the order of [`Existing::ALL`]).
fn existing_labels() -> [&'static str; 3] {
    [
        t!("dialog.convert.skip"),
        t!("dialog.convert.overwrite"),
        t!("dialog.convert.keep_both"),
    ]
}

/// What the format leaves out or changes, shown under the choices.
fn codec_note(codec: Codec) -> &'static str {
    match codec {
        Codec::Opus => t!("dialog.convert.note_opus"),
        Codec::Wma => t!("dialog.convert.note_wma"),
        Codec::WavPack | Codec::Ape => t!("dialog.convert.note_no_lyrics"),
        Codec::Alac | Codec::Aac | Codec::HeAac | Codec::Mp3 => t!("dialog.convert.note_system"),
        Codec::Flac | Codec::Wav => t!("dialog.convert.note_lossless"),
    }
}

/// Why a file was not written, for the summary.
pub fn failure_text(f: &Failure) -> String {
    match f {
        Failure::Cancelled => t!("dialog.convert.why_cancelled").to_string(),
        Failure::NoName => t!("dialog.convert.why_no_name").to_string(),
        Failure::SameFile => t!("dialog.convert.why_same_file").to_string(),
        Failure::Source(e) => t!("dialog.convert.why_source", error = e),
        Failure::Encoder(e) => t!("dialog.convert.why_encoder", error = e),
        Failure::Write(e) => t!("dialog.convert.why_write", error = e),
    }
}

/// `Artist – Title`, the title alone, or the file name when untagged.
pub fn track_name(t: &TrackInfo) -> String {
    let title = t.title.trim();
    if title.is_empty() {
        return Path::new(&t.path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| t.path.clone());
    }
    match t.artist.trim() {
        "" => title.to_string(),
        a => format!("{a} \u{2013} {title}"),
    }
}

/// The format row `codec` is in.
fn codec_row(codec: Codec) -> usize {
    if codec.lossless() {
        LOSSLESS_ROW
    } else {
        LOSSY_ROW
    }
}

/// The formats of row `row` (lossless or lossy).
fn row_codecs(row: usize) -> &'static [Codec] {
    if row == LOSSY_ROW {
        &Codec::LOSSY
    } else {
        &Codec::LOSSLESS
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Row(usize),
    Folder,
    Browse,
    Template,
    Button(usize),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Stage {
    Setup,
    Running,
    Done,
}

#[derive(Clone, Debug, Default)]
struct Layout {
    header: Rect,
    /// Label area and entries of every row.
    labels: [Rect; ROWS],
    rows: [Vec<Rect>; ROWS],
    folder_label: Rect,
    folder: Rect,
    browse: Rect,
    template_label: Rect,
    template: Rect,
    preview: Rect,
    note: Rect,
    /// Running / done: the progress bar and the lines under it.
    bar: Rect,
    counts: Rect,
    lines: Vec<Rect>,
}

/// One line of the summary: a file and what happened.
#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    pub name: String,
    pub text: String,
}

pub struct ConvertDialog {
    pub d: DialogWin,
    tracks: Vec<TrackInfo>,
    settings: Settings,
    /// Which formats the system can write, by [`Codec::index`].
    available: [bool; 10],
    folder: Option<Edit>,
    template: Option<Edit>,
    buttons: Buttons,
    focus: Focus,
    /// Focus rectangles appear once the keyboard is used (as in Windows).
    cues: bool,
    /// (row, entry) under the pointer; the Browse button is (`ROWS`, 0).
    hover: Option<(usize, usize)>,
    browse_pressed: bool,
    stage: Stage,
    /// Setup: why Convert is disabled.
    problem: Option<&'static str>,
    preview: String,
    jobs: Vec<Job>,
    /// Tracks the template gives no file name (not converted).
    unnamed: Vec<String>,
    run: Option<Conversion>,
    tally: Tally,
    poster: Option<Poster>,
    l: Layout,
}

impl ConvertDialog {
    /// The window for `tracks` (local files), starting from `settings`; the
    /// conversion posts its progress to `poster` (the main window), which hands
    /// it back with [`Self::poll`].
    pub fn open(
        owner: WindowId,
        env: &Env,
        tracks: Vec<TrackInfo>,
        settings: Settings,
        poster: Option<Poster>,
    ) -> Option<ConvertDialog> {
        let d = DialogWin::create(owner, &title(tracks.len()), SIZE, SIZE, false, env.t)?;
        let available = Codec::ALL.map(Codec::available);
        let mut dlg = ConvertDialog::new(d, tracks, settings, available, poster);
        dlg.layout(env);
        let s = dlg.d.scale;
        let boxes = [
            (FOLDER_ID, dlg.l.folder, FOLDER_MAX),
            (TEMPLATE_ID, dlg.l.template, TEMPLATE_MAX),
        ];
        for (id, r, limit) in boxes {
            match Edit::create(dlg.d.win, id, controls::edit_child_rect(r, s), false, 12) {
                Ok(mut e) => {
                    style_edit(&mut e, dlg.d.win, env.t, s, env.t.control_bg);
                    e.set_limit(limit);
                    if id == FOLDER_ID {
                        e.set_text(&dlg.settings.folder);
                        e.set_cue(t!("dialog.convert.folder_cue"));
                        dlg.folder = Some(e);
                    } else {
                        e.set_text(&dlg.settings.template);
                        dlg.template = Some(e);
                    }
                }
                Err(e) => crate::log_error!("convert box: {e}"),
            }
        }
        dlg.update();
        dlg.d.win.show(window::Show::Normal);
        dlg.d.win.focus();
        Some(dlg)
    }

    fn new(
        d: DialogWin,
        tracks: Vec<TrackInfo>,
        settings: Settings,
        available: [bool; 10],
        poster: Option<Poster>,
    ) -> ConvertDialog {
        let mut settings = settings.sanitized();
        if !available
            .get(settings.codec.index())
            .copied()
            .unwrap_or(false)
        {
            settings.codec = Codec::Flac;
        }
        ConvertDialog {
            d,
            tally: Tally::new(0),
            tracks,
            focus: Focus::Row(codec_row(settings.codec)),
            settings,
            available,
            folder: None,
            template: None,
            buttons: Buttons::new(&setup_labels(), Some(0)),
            cues: false,
            hover: None,
            browse_pressed: false,
            stage: Stage::Setup,
            problem: None,
            preview: String::new(),
            jobs: Vec::new(),
            unnamed: Vec::new(),
            run: None,
            poster,
            l: Layout::default(),
        }
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    pub fn stage(&self) -> Stage {
        self.stage
    }

    /// The window's choices (kept in `state.toml` when Convert is pressed).
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn activate(&self) {
        self.d.win.bring_to_front();
        self.d.win.focus();
    }

    pub fn retheme(&mut self, env: &Env) {
        let s = self.d.scale;
        for e in [self.folder.as_mut(), self.template.as_mut()]
            .into_iter()
            .flatten()
        {
            style_edit(e, self.d.win, env.t, s, env.t.control_bg);
        }
        self.d.retheme(env.t);
        self.relabel(env);
    }

    /// The interface language changed (§18): the title, the cue banner and a
    /// new layout (labels and buttons follow their texts).
    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(&title(self.tracks.len()));
        if let Some(e) = &self.folder {
            e.set_cue(t!("dialog.convert.folder_cue"));
        }
        self.buttons.labels = self.button_labels();
        self.update();
        self.layout(env);
    }

    /// The folder picked with Browse….
    pub fn set_folder(&mut self, dir: &Path) {
        let text = dir.to_string_lossy();
        if let Some(e) = &self.folder {
            e.set_text(&text);
        }
        self.settings.folder = text.into_owned();
        self.update();
    }

    fn button_labels(&self) -> Vec<&'static str> {
        match self.stage {
            Stage::Setup => setup_labels().to_vec(),
            Stage::Running => running_labels(self.stopping()).to_vec(),
            Stage::Done => done_labels().to_vec(),
        }
    }

    fn stopping(&self) -> bool {
        self.run.as_ref().is_some_and(Conversion::stopping)
    }

    fn layout(&mut self, env: &Env) {
        self.l = compute_layout(
            env.gfx,
            (self.d.w, self.d.h),
            self.d.scale,
            self.settings.codec,
            self.stage,
            &mut self.buttons,
        );
        let s = self.d.scale;
        if let Some(e) = &self.folder {
            e.set_rect(controls::edit_child_rect(self.l.folder, s));
        }
        if let Some(e) = &self.template {
            e.set_rect(controls::edit_child_rect(self.l.template, s));
        }
    }

    /// Reads the boxes, then the preview, the note and whether Convert can start.
    fn update(&mut self) {
        if let Some(e) = &self.folder {
            self.settings.folder = e.text().trim().to_string();
        }
        if let Some(e) = &self.template {
            self.settings.template = e.text();
        }
        let (preview, problem) = check(&self.settings, &self.tracks, &self.available);
        self.preview = preview;
        self.problem = problem;
        if self.stage == Stage::Setup {
            self.buttons.disabled = vec![problem.is_some(), false];
            if problem.is_some() && self.focus == Focus::Button(0) {
                self.focus = Focus::Button(1);
            }
        }
        self.d.win.invalidate();
    }

    /// Convert: plans the files and starts the workers.
    fn start(&mut self, env: &Env, out: &mut Vec<Action>) {
        self.update();
        if self.problem.is_some() || self.stage != Stage::Setup {
            return;
        }
        let settings = self.settings.clone();
        out.push(Action::ConvertSettings(settings.clone()));
        let (jobs, unnamed) = convert::plan(
            &self.tracks,
            Path::new(settings.folder.trim()),
            &settings.template,
            settings.codec,
            settings.existing,
        );
        self.unnamed = unnamed
            .iter()
            .filter_map(|&i| self.tracks.get(i).map(track_name))
            .collect();
        self.tally = Tally::new(jobs.len());
        let opts = RunOptions {
            codec: settings.codec,
            quality: settings.quality(),
            existing: settings.existing,
        };
        self.run = Some(Conversion::start(jobs.clone(), opts, 0, self.poster));
        self.jobs = jobs;
        self.enter(env, Stage::Running);
        if self.tally.done {
            self.enter(env, Stage::Done);
        }
    }

    fn enter(&mut self, env: &Env, stage: Stage) {
        self.stage = stage;
        let setup = stage == Stage::Setup;
        for e in [&self.folder, &self.template].into_iter().flatten() {
            e.show(setup);
        }
        self.buttons = Buttons::new(
            &self.button_labels(),
            match stage {
                Stage::Setup => Some(0),
                Stage::Running => None,
                Stage::Done => Some(1),
            },
        );
        self.focus = match stage {
            Stage::Setup => Focus::Row(codec_row(self.settings.codec)),
            Stage::Running => Focus::Button(0),
            Stage::Done => Focus::Button(1),
        };
        self.hover = None;
        self.layout(env);
        self.d.win.focus();
        self.d.win.invalidate();
    }

    /// The conversion posted progress (`APP_CONVERT`): count it; at the end,
    /// the summary.
    pub fn poll(&mut self, env: &Env) {
        let Some(run) = &self.run else {
            return;
        };
        let events = run.take();
        if events.is_empty() {
            return;
        }
        for e in &events {
            self.tally.apply(e);
        }
        if self.tally.done && self.stage == Stage::Running {
            self.enter(env, Stage::Done);
        }
        self.d.win.invalidate();
    }

    /// The folder the files went to (Open folder).
    fn output_folder(&self) -> PathBuf {
        PathBuf::from(self.settings.folder.trim())
    }

    fn press(&mut self, env: &Env, i: usize, out: &mut Vec<Action>) {
        if self.buttons.disabled.get(i).copied().unwrap_or(false) {
            return;
        }
        match (self.stage, i) {
            (Stage::Setup, 0) => self.start(env, out),
            (Stage::Running, _) => {
                if let Some(run) = &self.run {
                    run.stop();
                }
                self.buttons.labels = self.button_labels();
                self.buttons.disabled = vec![true];
                self.layout(env);
                self.d.win.invalidate();
            }
            (Stage::Done, 0) => out.push(Action::OpenFolder(self.output_folder())),
            _ => out.push(Action::Close),
        }
    }

    fn set_focus(&mut self, f: Focus) {
        self.focus = f;
        match f {
            Focus::Folder => {
                if let Some(e) = &self.folder {
                    e.focus();
                }
            }
            Focus::Template => {
                if let Some(e) = &self.template {
                    e.focus();
                }
            }
            _ => self.d.win.focus(),
        }
        self.d.win.invalidate();
    }

    fn order(&self) -> Vec<Focus> {
        match self.stage {
            Stage::Setup => vec![
                Focus::Row(LOSSLESS_ROW),
                Focus::Row(LOSSY_ROW),
                Focus::Row(QUALITY_ROW),
                Focus::Folder,
                Focus::Browse,
                Focus::Template,
                Focus::Row(EXISTING_ROW),
                Focus::Button(0),
                Focus::Button(1),
            ],
            Stage::Running => vec![Focus::Button(0)],
            Stage::Done => vec![Focus::Button(0), Focus::Button(1)],
        }
        .into_iter()
        .filter(|f| match f {
            Focus::Button(i) => !self.buttons.disabled.get(*i).copied().unwrap_or(false),
            _ => true,
        })
        .collect()
    }

    fn next_focus(&mut self, back: bool) {
        self.cues = true;
        let order = self.order();
        if order.is_empty() {
            return;
        }
        let cur = order.iter().position(|&f| f == self.focus).unwrap_or(0);
        let n = order.len();
        let next = if back {
            (cur + n - 1) % n
        } else {
            (cur + 1) % n
        };
        if let Some(&f) = order.get(next) {
            self.set_focus(f);
        }
    }

    /// The selected entry of `row`, if it has one (a format row only when the
    /// chosen format is in it).
    fn selected(&self, row: usize) -> Option<usize> {
        selected(&self.settings, row)
    }

    fn enabled(&self, row: usize, i: usize) -> bool {
        match row {
            LOSSLESS_ROW | LOSSY_ROW => row_codecs(row)
                .get(i)
                .is_some_and(|c| self.available.get(c.index()).copied().unwrap_or(false)),
            _ => true,
        }
    }

    fn pick(&mut self, env: &Env, row: usize, i: usize) {
        if !self.enabled(row, i) {
            return;
        }
        let before = self.settings.codec;
        choose(&mut self.settings, row, i);
        if self.settings.codec != before {
            // The quality row has other entries.
            self.layout(env);
        }
        self.update();
    }

    /// Left / Right in `row`: the next enabled entry.
    fn step(&mut self, env: &Env, row: usize, forward: bool) {
        let n = entries(&self.settings, row);
        if n == 0 {
            return;
        }
        let mut i = match self.selected(row) {
            Some(i) => i as isize,
            None if forward => -1,
            None => n as isize,
        };
        loop {
            i += if forward { 1 } else { -1 };
            if i < 0 || i >= n as isize {
                return;
            }
            if self.enabled(row, i as usize) {
                self.pick(env, row, i as usize);
                return;
            }
        }
    }

    /// The entry under (`x`, `y`): (row, entry); Browse is (`ROWS`, 0).
    fn entry_at(&self, x: i32, y: i32) -> Option<(usize, usize)> {
        if self.stage != Stage::Setup {
            return None;
        }
        for (row, rects) in self.l.rows.iter().enumerate() {
            if let Some(i) = rects.iter().position(|r| r.contains(x, y)) {
                return Some((row, i));
            }
        }
        self.l.browse.contains(x, y).then_some((ROWS, 0))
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
            Event::Command { id, code, .. } if id == FOLDER_ID || id == TEMPLATE_ID => {
                if code == EN_CHANGE {
                    self.update();
                } else if code == EN_SETFOCUS {
                    self.focus = if id == FOLDER_ID {
                        Focus::Folder
                    } else {
                        Focus::Template
                    };
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::EditKey { vk, mods, .. } => match vk {
                VK_ESCAPE => {
                    out.push(Action::Close);
                    Some(0)
                }
                VK_RETURN => {
                    self.start(env, out);
                    Some(0)
                }
                VK_TAB => {
                    self.next_focus(mods.shift);
                    Some(0)
                }
                _ => None,
            },
            Event::KeyDown { vk, mods, .. } => {
                match vk {
                    VK_ESCAPE => out.push(Action::Close),
                    VK_TAB => self.next_focus(mods.shift),
                    VK_LEFT | VK_RIGHT => {
                        self.cues = true;
                        match self.focus {
                            Focus::Row(row) => self.step(env, row, vk == VK_RIGHT),
                            Focus::Button(i) => {
                                let order = self.order();
                                let buttons: Vec<usize> = order
                                    .iter()
                                    .filter_map(|f| match f {
                                        Focus::Button(b) => Some(*b),
                                        _ => None,
                                    })
                                    .collect();
                                let at = buttons.iter().position(|b| *b == i).unwrap_or(0);
                                let next = if vk == VK_LEFT {
                                    at.saturating_sub(1)
                                } else {
                                    (at + 1).min(buttons.len().saturating_sub(1))
                                };
                                if let Some(&b) = buttons.get(next) {
                                    self.set_focus(Focus::Button(b));
                                }
                            }
                            _ => {}
                        }
                    }
                    VK_UP | VK_DOWN => {
                        self.cues = true;
                        if let Focus::Row(row) = self.focus {
                            let next = match (row, vk == VK_DOWN) {
                                (LOSSLESS_ROW, true) => Some(LOSSY_ROW),
                                (LOSSY_ROW, true) => Some(QUALITY_ROW),
                                (LOSSY_ROW, false) => Some(LOSSLESS_ROW),
                                (QUALITY_ROW, false) => Some(LOSSY_ROW),
                                _ => None,
                            };
                            if let Some(r) = next {
                                self.set_focus(Focus::Row(r));
                            }
                        }
                    }
                    VK_RETURN | VK_SPACE => match self.focus {
                        Focus::Button(i) => self.press(env, i, out),
                        Focus::Browse => out.push(Action::ConvertBrowse),
                        _ if vk == VK_RETURN && self.stage == Stage::Setup => self.start(env, out),
                        _ => {}
                    },
                    _ => {}
                }
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                let e = self.entry_at(x, y);
                let changed = self.buttons.hover_at(x, y) || e != self.hover;
                self.hover = e;
                if changed {
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseLeave => {
                self.buttons.hover = None;
                self.hover = None;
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
                    if !self.buttons.disabled.get(i).copied().unwrap_or(false) {
                        self.buttons.pressed = Some(i);
                        self.buttons.hover = Some(i);
                        self.d.win.set_capture();
                        self.set_focus(Focus::Button(i));
                    }
                } else if let Some((row, i)) = self.entry_at(x, y) {
                    if row == ROWS {
                        self.browse_pressed = true;
                        self.d.win.set_capture();
                        self.set_focus(Focus::Browse);
                    } else {
                        self.pick(env, row, i);
                        self.set_focus(Focus::Row(row));
                    }
                }
                Some(0)
            }
            Event::MouseUp {
                button: MouseButton::Left,
                x,
                y,
                ..
            } => {
                window::WindowId::release_capture();
                if self.browse_pressed {
                    self.browse_pressed = false;
                    if self.l.browse.contains(x, y) {
                        out.push(Action::ConvertBrowse);
                    }
                } else if let Some(i) = self.buttons.release(x, y) {
                    self.press(env, i, out);
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::CaptureLost => {
                self.buttons.pressed = None;
                self.browse_pressed = false;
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

    /// The lines under the progress bar: the files being written (running) or
    /// what went wrong (done).
    fn lines(&self) -> Vec<(String, String)> {
        let name = |i: usize| self.jobs.get(i).map(|j| track_name(&j.track));
        match self.stage {
            Stage::Setup => Vec::new(),
            Stage::Running => self
                .tally
                .running
                .iter()
                .take(RUNNING_LINES)
                .filter_map(|&(i, f)| Some((name(i)?, format!("{}%", (f * 100.0).floor() as u32))))
                .collect(),
            Stage::Done => summary_lines(&self.tally, &self.jobs, &self.unnamed)
                .into_iter()
                .map(|p| (p.name, p.text))
                .collect(),
        }
    }

    fn paint(&mut self, env: &Env) {
        let window_focus = self.cues && self.d.win.has_focus();
        let lines = self.lines();
        let p = Paint {
            l: &self.l,
            settings: &self.settings,
            available: &self.available,
            tracks: self.tracks.len(),
            stage: self.stage,
            stopping: self.stopping(),
            tally: &self.tally,
            unnamed: self.unnamed.len(),
            lines: &lines,
            problem: self.problem,
            preview: &self.preview,
            hover: self.hover,
            browse_pressed: self.browse_pressed,
            buttons: &self.buttons,
            focus: if window_focus || matches!(self.focus, Focus::Folder | Focus::Template) {
                Some(self.focus)
            } else {
                None
            },
            texts: None,
            size: (self.d.w, self.d.h),
            scale: self.d.scale,
        };
        self.d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

/// `Convert 12 tracks`.
fn title(n: usize) -> String {
    tn!("dialog.convert.title", n)
}

/// The selected entry of `row` for `settings` (a format row only when the
/// chosen format is in it).
fn selected(settings: &Settings, row: usize) -> Option<usize> {
    match row {
        LOSSLESS_ROW | LOSSY_ROW => row_codecs(row).iter().position(|c| *c == settings.codec),
        QUALITY_ROW => {
            let q = settings.quality();
            settings.codec.qualities().iter().position(|x| *x == q)
        }
        _ => Existing::ALL.iter().position(|e| *e == settings.existing),
    }
}

/// Number of entries of `row`.
fn entries(settings: &Settings, row: usize) -> usize {
    match row {
        LOSSLESS_ROW | LOSSY_ROW => row_codecs(row).len(),
        QUALITY_ROW => settings.codec.qualities().len(),
        _ => Existing::ALL.len(),
    }
}

/// `settings` with entry `i` of `row` chosen.
fn choose(settings: &mut Settings, row: usize, i: usize) {
    match row {
        LOSSLESS_ROW | LOSSY_ROW => {
            if let Some(c) = row_codecs(row).get(i) {
                settings.codec = *c;
            }
        }
        QUALITY_ROW => {
            if let Some(q) = settings.codec.qualities().get(i) {
                settings.set_quality(*q);
            }
        }
        _ => {
            if let Some(e) = Existing::ALL.get(i) {
                settings.existing = *e;
            }
        }
    }
}

/// The preview of the first track's path and why Convert cannot start (no
/// folder, a relative folder, a template that names nothing, a missing format).
fn check(
    settings: &Settings,
    tracks: &[TrackInfo],
    available: &[bool; 10],
) -> (String, Option<&'static str>) {
    let preview = tracks
        .first()
        .and_then(|t| convert::relative_dest(&settings.template, t, settings.codec))
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let folder = settings.folder.trim();
    let problem = if tracks.is_empty() {
        Some(t!("dialog.convert.no_tracks"))
    } else if !available
        .get(settings.codec.index())
        .copied()
        .unwrap_or(false)
    {
        Some(t!("dialog.convert.unavailable"))
    } else if folder.is_empty() {
        Some(t!("dialog.convert.need_folder"))
    } else if !Path::new(folder).is_absolute() {
        Some(t!("dialog.convert.need_full_folder"))
    } else if settings.template.trim().is_empty() || preview.is_empty() {
        Some(t!("dialog.convert.need_template"))
    } else {
        None
    };
    (preview, problem)
}

/// The summary's lines: files that failed (not those stopped by Stop),
/// tracks without a file name, then files written without their tags.
pub fn summary_lines(tally: &Tally, jobs: &[Job], unnamed: &[String]) -> Vec<Problem> {
    let name = |i: usize| {
        jobs.get(i)
            .map(|j| track_name(&j.track))
            .unwrap_or_default()
    };
    let mut out: Vec<Problem> = tally
        .failures
        .iter()
        .filter(|(_, f)| *f != Failure::Cancelled)
        .map(|(i, f)| Problem {
            name: name(*i),
            text: failure_text(f),
        })
        .collect();
    out.extend(unnamed.iter().map(|n| Problem {
        name: n.clone(),
        text: failure_text(&Failure::NoName),
    }));
    out.extend(tally.warnings.iter().map(|(i, w)| Problem {
        name: name(*i),
        text: t!("dialog.convert.why_tags", error = w),
    }));
    out
}

/// Width of the label column: [`LABEL_W`], wider for a longer translation.
fn label_w(gfx: &Gfx, s: f32, codec: Codec) -> i32 {
    let base = px(LABEL_W, s);
    let font = crate::ui::draw::font(s, crate::ui::draw::W_REGULAR);
    let text = [
        t!("dialog.convert.format"),
        quality_row_label(codec),
        t!("dialog.convert.folder"),
        t!("dialog.convert.template"),
        t!("dialog.convert.existing"),
    ]
    .iter()
    .map(|l| gfx.measure(l, font))
    .fold(0.0f32, f32::max);
    if text <= (base - px(12, s)) as f32 {
        base
    } else {
        text.ceil() as i32 + px(16, s)
    }
}

/// Places the controls of `stage` in a `w`×`h` client area.
fn compute_layout(
    gfx: &Gfx,
    (w, h): (i32, i32),
    s: f32,
    codec: Codec,
    stage: Stage,
    buttons: &mut Buttons,
) -> Layout {
    let pad = px(PAD, s);
    let bh = px(BUTTON_H, s);
    let eh = px(EDIT_H, s);
    let gap = px(SEG_GAP, s);
    let row_gap = px(ROW_GAP, s);
    let line_h = px(LINE_H, s);
    let inner_w = (w - 2 * pad).max(0);
    let mut l = Layout {
        header: Rect::new(pad, pad, inner_w, px(22, s)),
        ..Layout::default()
    };
    let buttons_r = Rect::new(pad, h - pad - bh, inner_w, bh);
    if stage != Stage::Setup {
        l.bar = Rect::new(pad, l.header.bottom() + px(10, s), inner_w, px(BAR_H, s));
        l.counts = Rect::new(pad, l.bar.bottom() + px(6, s), inner_w, line_h);
        let mut y = l.counts.bottom() + px(8, s);
        while y + line_h <= buttons_r.y - px(8, s) {
            l.lines.push(Rect::new(pad, y, inner_w, line_h));
            y += line_h;
        }
        buttons.layout(gfx, buttons_r, s);
        return l;
    }
    let x = pad + label_w(gfx, s, codec);
    let right = w - pad;
    let seg_w = Codec::ALL
        .iter()
        .map(|c| controls::button_width(gfx, c.name(), s))
        .chain(
            existing_labels()
                .iter()
                .map(|t| controls::button_width(gfx, t, s)),
        )
        .max()
        .unwrap_or(0)
        .max(px(SEG_MIN_W, s));
    let mut y = l.header.bottom() + px(10, s);
    for row in [LOSSLESS_ROW, LOSSY_ROW] {
        l.labels[row] = Rect::new(pad, y, x - pad, bh);
        l.rows[row] = (0..row_codecs(row).len())
            .map(|i| Rect::new(x + i as i32 * (seg_w + gap), y, seg_w, bh))
            .collect();
        y += bh + row_gap;
    }
    // Quality: as wide as each label needs.
    l.labels[QUALITY_ROW] = Rect::new(pad, y, x - pad, bh);
    let font = crate::ui::draw::font(s, crate::ui::draw::W_REGULAR);
    let mut qx = x;
    for q in codec.qualities() {
        let text = quality_label(codec, *q);
        let tw = gfx.measure(&text, font).ceil() as i32 + 2 * px(10, s);
        let bw = tw.max(px(QUALITY_MIN_W, s));
        l.rows[QUALITY_ROW].push(Rect::new(qx, y, bw, bh));
        qx += bw + gap;
    }
    y += bh + px(12, s);
    let browse_w = controls::button_width(gfx, t!("dialog.convert.browse"), s);
    l.folder_label = Rect::new(pad, y, x - pad, eh);
    l.browse = Rect::new(right - browse_w, y + (eh - bh) / 2, browse_w, bh);
    l.folder = Rect::new(x, y, (l.browse.x - px(6, s) - x).max(0), eh);
    y += eh + row_gap;
    l.template_label = Rect::new(pad, y, x - pad, eh);
    l.template = Rect::new(x, y, (right - x).max(0), eh);
    y += eh + px(2, s);
    l.preview = Rect::new(x, y, (right - x).max(0), line_h);
    y += line_h + px(8, s);
    l.labels[EXISTING_ROW] = Rect::new(pad, y, x - pad, bh);
    l.rows[EXISTING_ROW] = (0..Existing::ALL.len())
        .map(|i| Rect::new(x + i as i32 * (seg_w + gap), y, seg_w, bh))
        .collect();
    y += bh + px(10, s);
    l.note = Rect::new(pad, y, inner_w, line_h);
    buttons.layout(gfx, buttons_r, s);
    l
}

/// Everything the window draws (shared by the window and snapshot mode).
struct Paint<'a> {
    l: &'a Layout,
    settings: &'a Settings,
    available: &'a [bool; 10],
    tracks: usize,
    stage: Stage,
    stopping: bool,
    tally: &'a Tally,
    unnamed: usize,
    /// Running: (file, percent); done: (file, what happened).
    lines: &'a [(String, String)],
    problem: Option<&'a str>,
    preview: &'a str,
    hover: Option<(usize, usize)>,
    browse_pressed: bool,
    buttons: &'a Buttons,
    /// Keyboard focus (with its cue), when the window shows it.
    focus: Option<Focus>,
    /// Snapshot mode: the texts of the folder and template boxes (the window
    /// has native EDIT controls there).
    texts: Option<(&'a str, &'a str)>,
    size: (i32, i32),
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let s = p.scale;
    let cx = Ctx::new(c, t, s);
    let l = p.l;
    c.fill(Rect::new(0, 0, p.size.0, p.size.1), t.chrome_bg);
    let header = match p.stage {
        Stage::Setup => tn!("dialog.convert.header", p.tracks),
        Stage::Running if p.stopping => t!("dialog.convert.header_stopping").to_string(),
        Stage::Running => tn!("dialog.convert.header_running", p.tally.total + p.unnamed),
        Stage::Done if p.tally.cancelled > 0 => t!("dialog.convert.header_stopped").to_string(),
        Stage::Done => t!("dialog.convert.header_done").to_string(),
    };
    c.text(&header, l.header, &cx.style_w(t.text, W_SEMIBOLD));
    let button_focus = match p.focus {
        Some(Focus::Button(i)) => Some(i),
        _ => None,
    };
    if p.stage != Stage::Setup {
        paint_progress(&cx, p);
        p.buttons.draw(&cx, button_focus);
        return;
    }
    let codec = p.settings.codec;
    let focus_row = match p.focus {
        Some(Focus::Row(r)) => Some(r),
        _ => None,
    };
    cx.text(t!("dialog.convert.format"), l.labels[LOSSLESS_ROW], t.text);
    cx.text(quality_row_label(codec), l.labels[QUALITY_ROW], t.text);
    cx.text(
        t!("dialog.convert.existing"),
        l.labels[EXISTING_ROW],
        t.text,
    );
    for row in 0..ROWS {
        let labels: Vec<String> = match row {
            LOSSLESS_ROW | LOSSY_ROW => row_codecs(row).iter().map(|c| c.name().into()).collect(),
            QUALITY_ROW => codec
                .qualities()
                .iter()
                .map(|q| quality_label(codec, *q))
                .collect(),
            _ => existing_labels().iter().map(|s| s.to_string()).collect(),
        };
        let sel = selected(p.settings, row);
        for (i, (r, text)) in l.rows[row].iter().zip(labels).enumerate() {
            let on = sel == Some(i);
            let disabled = matches!(row, LOSSLESS_ROW | LOSSY_ROW)
                && row_codecs(row)
                    .get(i)
                    .is_some_and(|c| !p.available.get(c.index()).copied().unwrap_or(false));
            let look = ButtonLook {
                hover: p.hover == Some((row, i)) && !on && !disabled,
                pressed: on,
                focused: focus_row == Some(row) && (on || (sel.is_none() && i == 0)),
                default: false,
                disabled,
            };
            controls::draw_button(&cx, *r, &text, look);
        }
    }
    cx.text(t!("dialog.convert.folder"), l.folder_label, t.text);
    cx.text(t!("dialog.convert.template"), l.template_label, t.text);
    controls::draw_edit_frame(&cx, l.folder, p.focus == Some(Focus::Folder));
    controls::draw_edit_frame(&cx, l.template, p.focus == Some(Focus::Template));
    if let Some((folder, template)) = p.texts {
        let folder_r = controls::edit_child_rect(l.folder, s).inset(0, 0, 0, px(3, s));
        if folder.is_empty() {
            cx.text(t!("dialog.convert.folder_cue"), folder_r, t.text_secondary);
        } else {
            cx.text(folder, folder_r, t.text);
        }
        let template_r = controls::edit_child_rect(l.template, s).inset(0, 0, 0, px(3, s));
        cx.text(template, template_r, t.text);
    }
    let look = ButtonLook {
        hover: p.hover == Some((ROWS, 0)),
        pressed: p.browse_pressed,
        focused: p.focus == Some(Focus::Browse),
        default: false,
        disabled: false,
    };
    controls::draw_button(&cx, l.browse, t!("dialog.convert.browse"), look);
    if !p.preview.is_empty() {
        let text = t!("dialog.convert.preview", path = p.preview);
        cx.text(&text, l.preview, t.text_secondary);
    }
    match p.problem {
        Some(problem) => cx.text(problem, l.note, t.text),
        None => cx.text(codec_note(codec), l.note, t.text_secondary),
    }
    p.buttons.draw(&cx, button_focus);
}

/// The progress bar, the counts and the lines under them.
fn paint_progress(cx: &Ctx, p: &Paint) {
    let t = cx.t;
    let c = cx.c;
    let l = p.l;
    let bar = l.bar;
    c.fill(bar, t.control_bg);
    c.frame(bar, t.control_border, 1);
    let inner = bar.inset_all(1);
    let fraction = if p.stage == Stage::Done && p.tally.cancelled == 0 {
        1.0
    } else {
        p.tally.fraction()
    };
    let fill_w = (inner.w as f32 * fraction.clamp(0.0, 1.0)).round() as i32;
    if fill_w > 0 {
        c.fill(Rect::new(inner.x, inner.y, fill_w, inner.h), t.accent);
    }
    let tally = p.tally;
    // Tracks without a file name were never jobs, but they were selected.
    let mut counts = tn!(
        "dialog.convert.counts",
        tally.converted,
        total = tally.total + p.unnamed
    );
    if tally.skipped > 0 {
        counts.push_str(" \u{00B7} ");
        counts.push_str(&tn!("dialog.convert.skipped", tally.skipped));
    }
    let failed = tally.failed + p.unnamed;
    if failed > 0 {
        counts.push_str(" \u{00B7} ");
        counts.push_str(&tn!("dialog.convert.failed", failed));
    }
    if p.stage == Stage::Done && tally.cancelled > 0 {
        counts.push_str(" \u{00B7} ");
        counts.push_str(&tn!("dialog.convert.not_converted", tally.cancelled));
    }
    cx.text(&counts, l.counts, t.text);
    if p.stage == Stage::Done && p.lines.is_empty() {
        if let Some(r) = l.lines.first() {
            let all_good = tally.failed == 0 && p.unnamed == 0 && tally.warnings.is_empty();
            if all_good && tally.cancelled == 0 {
                cx.text(t!("dialog.convert.all_done"), *r, t.text_secondary);
            }
        }
        return;
    }
    let shown = l.lines.len();
    let more = p.lines.len().saturating_sub(shown);
    for (k, (r, (name, what))) in l.lines.iter().zip(p.lines).enumerate() {
        if more > 0 && k + 1 == shown {
            let text = tn!("dialog.convert.more", more + 1);
            cx.text(&text, *r, t.text_secondary);
            break;
        }
        let what_w = if p.stage == Stage::Running {
            px(48, cx.s)
        } else {
            r.w * 11 / 20
        };
        let name_r = Rect::new(r.x, r.y, (r.w - what_w - px(8, cx.s)).max(0), r.h);
        let what_r = Rect::new(r.right() - what_w, r.y, what_w, r.h);
        cx.text(name, name_r, t.text);
        let align = if p.stage == Stage::Running {
            Align::Right
        } else {
            Align::Left
        };
        c.text(what, what_r, &cx.style(t.text_secondary).align(align));
    }
}

/// What snapshot mode shows (`--dialog convert-*`).
pub struct SnapshotState<'a> {
    pub tracks: &'a [TrackInfo],
    pub settings: &'a Settings,
    pub stage: Stage,
    pub tally: &'a Tally,
    pub jobs: &'a [Job],
    pub unnamed: &'a [String],
}

/// Snapshot mode (Faz 21): the window in `state.stage`, with the keyboard on
/// the format row (setup) or the default button.
pub fn snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    state: &SnapshotState,
) -> SysResult<BitmapTarget> {
    let (w, h) = (px(SIZE.0, scale), px(SIZE.1, scale));
    let settings = state.settings.clone().sanitized();
    let available = [true; 10];
    let (labels, default, focus): (Vec<&'static str>, Option<usize>, Focus) = match state.stage {
        Stage::Setup => (
            setup_labels().to_vec(),
            Some(0),
            Focus::Row(codec_row(settings.codec)),
        ),
        Stage::Running => (running_labels(false).to_vec(), None, Focus::Button(0)),
        Stage::Done => (done_labels().to_vec(), Some(1), Focus::Button(1)),
    };
    let mut buttons = Buttons::new(&labels, default);
    let (preview, problem) = check(&settings, state.tracks, &available);
    if state.stage == Stage::Setup {
        buttons.disabled = vec![problem.is_some(), false];
    }
    let l = compute_layout(
        gfx,
        (w, h),
        scale,
        settings.codec,
        state.stage,
        &mut buttons,
    );
    let lines: Vec<(String, String)> = match state.stage {
        Stage::Setup => Vec::new(),
        Stage::Running => state
            .tally
            .running
            .iter()
            .filter_map(|&(i, f)| {
                let j = state.jobs.get(i)?;
                Some((
                    track_name(&j.track),
                    format!("{}%", (f * 100.0).floor() as u32),
                ))
            })
            .collect(),
        Stage::Done => summary_lines(state.tally, state.jobs, state.unnamed)
            .into_iter()
            .map(|p| (p.name, p.text))
            .collect(),
    };
    let p = Paint {
        l: &l,
        settings: &settings,
        available: &available,
        tracks: state.tracks.len(),
        stage: state.stage,
        stopping: false,
        tally: state.tally,
        unnamed: state.unnamed.len(),
        lines: &lines,
        problem,
        preview: &preview,
        hover: None,
        browse_pressed: false,
        buttons: &buttons,
        focus: Some(focus),
        texts: Some((&settings.folder, &settings.template)),
        size: (w, h),
        scale,
    };
    let target = gfx.bitmap_target(w as u32, h as u32)?;
    target.draw(gfx, |c| paint(c, t, &p))?;
    Ok(target)
}

/// Snapshot mode's states (`--dialog convert[:opus|running|done]`) for the demo
/// `tracks`: FLAC level 8 into a chosen folder; Opus without a folder (Convert
/// disabled); twelve files with three being written; the summary of a run with
/// a skipped file, a failure, a track without a file name and a tag problem.
pub fn demo_snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    tracks: &[TrackInfo],
    page: &str,
) -> SysResult<BitmapTarget> {
    use crate::app::converter::ConvertEvent;
    use crate::transcode::convert::Outcome;
    let mut settings = Settings {
        folder: r"D:\Music\Converted".into(),
        ..Settings::default()
    };
    settings.set_quality(8);
    // The summary's last track is one the template gives no file name.
    let named = if page == "done" {
        tracks.len().saturating_sub(1)
    } else {
        tracks.len()
    };
    let jobs: Vec<Job> = tracks[..named]
        .iter()
        .map(|tr| Job {
            track: tr.clone(),
            dest: PathBuf::from(r"D:\Music\Converted").join(
                convert::relative_dest(&settings.template, tr, settings.codec).unwrap_or_default(),
            ),
        })
        .collect();
    let mut tally = Tally::new(jobs.len());
    let mut unnamed = Vec::new();
    let stage = match page {
        "running" => {
            for (i, job) in jobs.iter().enumerate().take(5) {
                let result = if i == 2 {
                    Ok(Outcome::Skipped(job.dest.clone()))
                } else {
                    Ok(Outcome::Converted {
                        path: job.dest.clone(),
                        warning: None,
                    })
                };
                tally.apply(&ConvertEvent::Finished { index: i, result });
            }
            for (i, f) in [(5, 0.62), (6, 0.31), (7, 0.08)] {
                if i < jobs.len() {
                    tally.apply(&ConvertEvent::Started { index: i });
                    tally.apply(&ConvertEvent::Progress {
                        index: i,
                        fraction: f,
                    });
                }
            }
            Stage::Running
        }
        "done" => {
            for (i, job) in jobs.iter().enumerate() {
                let result = match i {
                    1 => Ok(Outcome::Skipped(job.dest.clone())),
                    4 => Err(Failure::Source("unsupported format".into())),
                    _ => Ok(Outcome::Converted {
                        path: job.dest.clone(),
                        warning: (i == 6).then(|| "access denied".to_string()),
                    }),
                };
                tally.apply(&ConvertEvent::Finished { index: i, result });
            }
            tally.apply(&ConvertEvent::Done);
            unnamed.push("Track 14.wav".to_string());
            Stage::Done
        }
        "opus" => {
            settings.codec = Codec::Opus;
            settings.folder.clear();
            Stage::Setup
        }
        _ => Stage::Setup,
    };
    let state = SnapshotState {
        tracks,
        settings: &settings,
        stage,
        tally: &tally,
        jobs: &jobs,
        unnamed: &unnamed,
    };
    snapshot(gfx, t, scale, &state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::converter::ConvertEvent;
    use crate::i18n::Lang;
    use crate::transcode::convert::Outcome;

    fn track(title: &str, artist: &str) -> TrackInfo {
        TrackInfo {
            path: format!(r"C:\Music\{title}.flac"),
            title: title.into(),
            artist: artist.into(),
            album: "Low Tide Radio".into(),
            track_no: 3,
            ..TrackInfo::default()
        }
    }

    #[test]
    fn rows_choose_format_quality_and_policy() {
        let mut s = Settings::default();
        assert_eq!(selected(&s, LOSSLESS_ROW), Some(0));
        assert_eq!(selected(&s, LOSSY_ROW), None);
        assert_eq!(selected(&s, QUALITY_ROW), Some(5), "FLAC level 5");
        choose(&mut s, LOSSY_ROW, 3);
        assert_eq!(s.codec, Codec::Mp3);
        assert_eq!(selected(&s, LOSSLESS_ROW), None);
        assert_eq!(entries(&s, QUALITY_ROW), 5);
        choose(&mut s, QUALITY_ROW, 0);
        assert_eq!(s.quality(), 128);
        // Every format keeps its own quality.
        choose(&mut s, LOSSLESS_ROW, 0);
        assert_eq!(s.quality(), 5);
        choose(&mut s, LOSSY_ROW, 3);
        assert_eq!(s.quality(), 128);
        choose(&mut s, EXISTING_ROW, 2);
        assert_eq!(s.existing, Existing::KeepBoth);
        // Out of range: nothing changes.
        let before = s.clone();
        choose(&mut s, LOSSY_ROW, 9);
        choose(&mut s, QUALITY_ROW, 9);
        choose(&mut s, EXISTING_ROW, 3);
        assert_eq!(s, before);
    }

    #[test]
    fn convert_needs_a_full_folder_and_a_template_that_names_the_file() {
        let tracks = vec![track("Harbour Lights", "Northern Static")];
        let all = [true; 10];
        let mut s = Settings::default();
        let (preview, problem) = check(&s, &tracks, &all);
        assert_eq!(
            preview,
            r"Northern Static\Low Tide Radio\03 Harbour Lights.flac"
        );
        assert_eq!(problem, Some(t!("dialog.convert.need_folder")));
        s.folder = "relative".into();
        assert_eq!(
            check(&s, &tracks, &all).1,
            Some(t!("dialog.convert.need_full_folder"))
        );
        s.folder = r"D:\Converted".into();
        assert_eq!(check(&s, &tracks, &all).1, None);
        s.template = "[%comment%]".into();
        let (preview, problem) = check(&s, &tracks, &all);
        assert!(preview.is_empty());
        assert_eq!(problem, Some(t!("dialog.convert.need_template")));
        s.template = "%title%".into();
        s.codec = Codec::Opus;
        assert_eq!(check(&s, &tracks, &all).0, "Harbour Lights.opus");
        let mut none = all;
        none[Codec::Opus.index()] = false;
        assert_eq!(
            check(&s, &tracks, &none).1,
            Some(t!("dialog.convert.unavailable"))
        );
        assert_eq!(check(&s, &[], &all).1, Some(t!("dialog.convert.no_tracks")));
    }

    #[test]
    fn summary_lists_failures_unnamed_and_tag_problems() {
        let jobs: Vec<Job> = ["One", "Two", "Three", "Four"]
            .iter()
            .map(|n| Job {
                track: track(n, "Ilse Corva"),
                dest: PathBuf::from(format!(r"D:\out\{n}.flac")),
            })
            .collect();
        let mut tally = Tally::new(jobs.len());
        let events = [
            ConvertEvent::Finished {
                index: 0,
                result: Ok(Outcome::Converted {
                    path: jobs[0].dest.clone(),
                    warning: Some("access denied".into()),
                }),
            },
            ConvertEvent::Finished {
                index: 1,
                result: Err(Failure::Source("unreadable".into())),
            },
            ConvertEvent::Finished {
                index: 2,
                result: Err(Failure::Cancelled),
            },
            ConvertEvent::Finished {
                index: 3,
                result: Ok(Outcome::Skipped(jobs[3].dest.clone())),
            },
            ConvertEvent::Done,
        ];
        for e in &events {
            tally.apply(e);
        }
        let lines = summary_lines(&tally, &jobs, &["Nameless".to_string()]);
        let names: Vec<&str> = lines.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Ilse Corva \u{2013} Two",
                "Nameless",
                "Ilse Corva \u{2013} One"
            ],
            "{lines:?}"
        );
        assert!(lines[0].text.contains("unreadable"));
        assert!(lines[2].text.contains("access denied"));
    }

    #[test]
    fn names_and_quality_labels() {
        assert_eq!(track_name(&track("Static Bloom", "")), "Static Bloom");
        let untagged = TrackInfo {
            path: r"C:\Music\take 3.wav".into(),
            ..TrackInfo::default()
        };
        assert_eq!(track_name(&untagged), "take 3.wav");
        crate::app::menus::in_lang(Lang::En, || {
            assert_eq!(quality_label(Codec::Flac, 8), "8");
            assert_eq!(quality_label(Codec::Wav, 24), "24-bit");
            assert_eq!(quality_label(Codec::Wav, 32), "32-bit float");
            assert_eq!(quality_label(Codec::Mp3, 320), "320 kbps");
            assert_eq!(quality_label(Codec::Ape, 4), "Insane");
            assert_eq!(quality_label(Codec::WavPack, 3), "Very high");
        });
    }

    #[test]
    fn texts_exist_in_both_languages() {
        for lang in [Lang::En, Lang::Tr] {
            crate::app::menus::in_lang(lang, || {
                let mut all: Vec<String> = Vec::new();
                all.extend(setup_labels().iter().map(|s| s.to_string()));
                all.extend(running_labels(false).iter().map(|s| s.to_string()));
                all.extend(running_labels(true).iter().map(|s| s.to_string()));
                all.extend(done_labels().iter().map(|s| s.to_string()));
                all.extend(existing_labels().iter().map(|s| s.to_string()));
                for c in Codec::ALL {
                    all.push(quality_row_label(c).into());
                    all.push(codec_note(c).into());
                    all.extend(c.qualities().iter().map(|q| quality_label(c, *q)));
                }
                for f in [
                    Failure::Cancelled,
                    Failure::NoName,
                    Failure::SameFile,
                    Failure::Source("x".into()),
                    Failure::Encoder("x".into()),
                    Failure::Write("x".into()),
                ] {
                    all.push(failure_text(&f));
                }
                all.push(title(2));
                all.push(tn!("dialog.convert.header", 1));
                all.push(tn!("dialog.convert.header_running", 3));
                all.push(tn!("dialog.convert.counts", 2, total = 5));
                all.push(tn!("dialog.convert.skipped", 1));
                all.push(tn!("dialog.convert.failed", 4));
                all.push(tn!("dialog.convert.not_converted", 4));
                all.push(tn!("dialog.convert.more", 7));
                all.push(t!("dialog.convert.preview", path = "x"));
                all.push(t!("dialog.convert.why_tags", error = "x"));
                for key in [
                    t!("dialog.convert.header_stopping"),
                    t!("dialog.convert.header_stopped"),
                    t!("dialog.convert.header_done"),
                    t!("dialog.convert.all_done"),
                    t!("dialog.convert.format"),
                    t!("dialog.convert.folder"),
                    t!("dialog.convert.template"),
                    t!("dialog.convert.existing"),
                    t!("dialog.convert.browse"),
                    t!("dialog.convert.folder_cue"),
                    t!("dialog.convert.no_tracks"),
                    t!("dialog.convert.unavailable"),
                    t!("dialog.convert.need_folder"),
                    t!("dialog.convert.need_full_folder"),
                    t!("dialog.convert.need_template"),
                ] {
                    all.push(key.into());
                }
                for text in all {
                    assert!(
                        !text.is_empty() && !text.starts_with("dialog."),
                        "{lang:?}: {text}"
                    );
                }
            });
        }
    }
}

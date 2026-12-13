//! Library health center (Faz 23, Library › Health center…). Left: the
//! categories with their counts; right: what was found in the selected one
//! (subject and detail). The tag checks run when the window opens; Check files
//! decodes every file not checked yet (broken and transcoded files, FLAC
//! checksums, dynamic range) on worker threads, remembering the results for the
//! next time. Send to playlist puts the tracks of a finding (or of the whole
//! category) into a new playlist, where the usual tools fix them.

use super::{Action, Buttons, DialogWin, Env};
use crate::app::health::{
    self, Category, CheckEvent, Damage, FileCheck, FileProblem, Finding, FindingKind, HealthScan,
    QuickReport, Results, SpectrumResult,
};
use crate::geom::{px, Rect};
use crate::health::consistency::{IssueKind, TagField};
use crate::library::track::TrackInfo;
use crate::sys::d2d::{Align, BitmapTarget, Canvas, Gfx};
use crate::sys::window::{self, Event, MouseButton, Poster, WindowId};
use crate::sys::SysResult;
use crate::ui::draw::{Ctx, W_SEMIBOLD};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, ButtonLook, BUTTON_H};
use crate::ui::widgets::linelist::{LineList, Press};
use crate::{t, tn};
use std::path::PathBuf;
use std::sync::Arc;

const PAD: i32 = 12;
/// Client size at 96 DPI, and the smallest.
const SIZE: (i32, i32) = (860, 540);
const MIN: (i32, i32) = (640, 400);
const CATS_W: i32 = 236;
const LINE_H: i32 = 18;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_LEFT: u32 = 0x25;
const VK_RIGHT: u32 = 0x27;

/// Send to playlist, Show in Explorer, Close.
fn button_labels() -> [&'static str; 3] {
    [
        t!("dialog.health.send"),
        t!("dialog.health.explorer"),
        t!("dialog.health.close"),
    ]
}

pub fn category_label(c: Category) -> &'static str {
    match c {
        Category::Duplicates => t!("dialog.health.duplicates"),
        Category::MissingTags => t!("dialog.health.missing_tags"),
        Category::AlbumTags => t!("dialog.health.album_tags"),
        Category::Gaps => t!("dialog.health.gaps"),
        Category::Covers => t!("dialog.health.covers"),
        Category::Broken => t!("dialog.health.broken"),
        Category::Transcoded => t!("dialog.health.transcoded"),
        Category::Checksum => t!("dialog.health.checksum"),
        Category::DynamicRange => t!("dialog.health.dynamic_range"),
    }
}

/// What the category is about, under the lists.
fn category_hint(c: Category) -> &'static str {
    match c {
        Category::Duplicates => t!("dialog.health.hint_duplicates"),
        Category::MissingTags => t!("dialog.health.hint_missing_tags"),
        Category::AlbumTags => t!("dialog.health.hint_album_tags"),
        Category::Gaps => t!("dialog.health.hint_gaps"),
        Category::Covers => t!("dialog.health.hint_covers"),
        Category::Broken => t!("dialog.health.hint_broken"),
        Category::Transcoded => t!("dialog.health.hint_transcoded"),
        Category::Checksum => t!("dialog.health.hint_checksum"),
        Category::DynamicRange => t!("dialog.health.hint_dynamic_range"),
    }
}

fn field_label(f: TagField) -> &'static str {
    match f {
        TagField::Title => t!("dialog.health.f_title"),
        TagField::Artist => t!("dialog.health.f_artist"),
        TagField::Album => t!("dialog.health.f_album"),
        TagField::AlbumArtist => t!("dialog.health.f_album_artist"),
        TagField::Date => t!("dialog.health.f_date"),
        TagField::Genre => t!("dialog.health.f_genre"),
        TagField::TrackNumber => t!("dialog.health.f_track_number"),
        TagField::TrackTotal => t!("dialog.health.f_track_total"),
        TagField::DiscNumber => t!("dialog.health.f_disc_number"),
    }
}

/// `m:ss` (or `h:mm:ss`) of a position.
fn clock(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// `16.0 kHz`.
fn khz(hz: f32) -> String {
    format!("{:.1}", hz / 1000.0)
}

fn join<T: ToString>(values: &[T]) -> String {
    values
        .iter()
        .map(|v| v.to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// `Artist – Title`, the title alone, or the file name when untagged.
fn track_name(t: &TrackInfo) -> String {
    crate::app::dialogs::convert::track_name(t)
}

/// A disc prefix for multi-disc albums (`Disc 2 · `).
fn disc_prefix(disc: u32) -> String {
    if disc > 1 {
        t!("dialog.health.disc", n = disc)
    } else {
        String::new()
    }
}

/// The detail column of a finding.
pub fn detail(f: &Finding) -> String {
    match &f.kind {
        FindingKind::Duplicate { .. } => tn!("dialog.health.copies", f.tracks.len()),
        FindingKind::Tags(kind) => match kind {
            IssueKind::MissingTags { fields } => {
                let list = fields
                    .iter()
                    .map(|x| field_label(*x))
                    .collect::<Vec<_>>()
                    .join(", ");
                if f.tracks.len() > 1 {
                    tn!("dialog.health.missing_in", f.tracks.len(), fields = list)
                } else {
                    t!("dialog.health.missing", fields = list)
                }
            }
            IssueKind::InconsistentAlbumArtist { values } => {
                t!("dialog.health.album_artists", values = values.join(" / "))
            }
            IssueKind::MixedYears { years } => t!("dialog.health.years", values = join(years)),
            IssueKind::MixedDates { dates } => t!("dialog.health.dates", values = join(dates)),
            IssueKind::TrackNumberGaps { disc, missing } => format!(
                "{}{}",
                disc_prefix(*disc),
                t!("dialog.health.gap_numbers", values = join(missing))
            ),
            IssueKind::DuplicateTrackNumber { disc, track_no } => format!(
                "{}{}",
                disc_prefix(*disc),
                t!("dialog.health.same_number", n = track_no)
            ),
            IssueKind::InconsistentTrackTotal { disc, totals } => format!(
                "{}{}",
                disc_prefix(*disc),
                t!("dialog.health.totals", values = join(totals))
            ),
            IssueKind::TrackBeyondTotal {
                disc,
                track_no,
                total,
            } => format!(
                "{}{}",
                disc_prefix(*disc),
                t!("dialog.health.beyond_total", n = track_no, total = total)
            ),
            IssueKind::MissingCover => t!("dialog.health.no_cover").to_string(),
            IssueKind::MixedAlbumsInFolder { albums, .. } => {
                t!("dialog.health.mixed_albums", values = albums.join(", "))
            }
        },
        FindingKind::Broken(FileProblem::Unreadable(why)) => {
            t!("dialog.health.unreadable", error = why)
        }
        FindingKind::Broken(FileProblem::Damaged { kind, at_ms, count }) => {
            let at = clock(*at_ms);
            let what = match kind {
                Damage::Corrupt => t!("dialog.health.corrupt", at = at),
                Damage::MissingAudio => t!("dialog.health.missing_audio", at = at),
                Damage::Stopped => t!("dialog.health.stops", at = at),
                Damage::Truncated => t!("dialog.health.truncated", at = at),
            };
            if *count > 1 {
                format!("{what} {}", tn!("dialog.health.places", *count))
            } else {
                what
            }
        }
        FindingKind::Transcoded(SpectrumResult::Transcoded {
            cutoff_hz,
            likely_source,
            ..
        }) => t!(
            "dialog.health.lossy_source",
            khz = khz(*cutoff_hz),
            source = likely_source
        ),
        FindingKind::Transcoded(SpectrumResult::Suspicious { cutoff_hz }) => {
            t!("dialog.health.maybe_lossy", khz = khz(*cutoff_hz))
        }
        FindingKind::Transcoded(_) => String::new(),
        FindingKind::ChecksumMismatch => t!("dialog.health.md5_mismatch").to_string(),
        FindingKind::AlbumDr { dr, tracks, .. } => {
            tn!("dialog.health.dr", *tracks, dr = dr)
        }
    }
}

/// The subject column of a finding: its album, its folder, or its track.
pub fn subject(f: &Finding, tracks: &[TrackInfo], quick: Option<&QuickReport>) -> String {
    if let FindingKind::Tags(IssueKind::MixedAlbumsInFolder { folder, .. }) = &f.kind {
        return folder.clone();
    }
    if let FindingKind::Duplicate { keeper } = f.kind {
        return tracks.get(keeper).map(track_name).unwrap_or_default();
    }
    let album = f
        .album
        .and_then(|a| quick.and_then(|q| q.albums.get(a)))
        .filter(|_| f.tracks.len() != 1 || f.category.needs_files());
    if let Some(a) = album {
        return match a.artist.trim() {
            "" => a.album.clone(),
            artist => format!("{artist} \u{2013} {}", a.album),
        };
    }
    match f.tracks.as_slice() {
        [one] => tracks.get(*one).map(track_name).unwrap_or_default(),
        many => tn!("common.tracks", many.len()),
    }
}

/// The findings of each category (indices into `all`).
fn by_category(all: &[Finding]) -> Vec<Vec<usize>> {
    let mut out = vec![Vec::new(); Category::ALL.len()];
    for (i, f) in all.iter().enumerate() {
        if let Some(k) = Category::ALL.iter().position(|c| *c == f.category) {
            out[k].push(i);
        }
    }
    out
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Categories,
    Findings,
    Check,
    Button(usize),
}

#[derive(Clone, Debug, Default)]
struct Layout {
    header: Rect,
    summary: Rect,
    status: Rect,
    check: Rect,
}

pub struct HealthDialog {
    pub d: DialogWin,
    tracks: Arc<Vec<TrackInfo>>,
    quick: Option<QuickReport>,
    results: Results,
    findings: Vec<Finding>,
    by_cat: Vec<Vec<usize>>,
    cats: LineList,
    list: LineList,
    focus: Focus,
    cues: bool,
    buttons: Buttons,
    check_hover: bool,
    check_pressed: bool,
    scan: Option<HealthScan>,
    check: Option<FileCheck>,
    /// File check progress (done, total) and problems found so far.
    progress: Option<(usize, usize)>,
    found: usize,
    /// Files still to check (after the scan).
    unchecked: usize,
    poster: Option<Poster>,
    cache: Option<PathBuf>,
    l: Layout,
}

impl HealthDialog {
    /// The window, reading the library; [`Self::set_tracks`] hands it the tracks.
    pub fn open(
        owner: WindowId,
        env: &Env,
        cache: Option<PathBuf>,
        poster: Option<Poster>,
    ) -> Option<HealthDialog> {
        let d = DialogWin::create(owner, t!("dialog.health.title"), SIZE, MIN, true, env.t)?;
        let mut dlg = HealthDialog {
            d,
            tracks: Arc::new(Vec::new()),
            quick: None,
            results: Results::new(),
            findings: Vec::new(),
            by_cat: vec![Vec::new(); Category::ALL.len()],
            cats: LineList::new(None),
            list: LineList::new(Some(0.46)),
            focus: Focus::Categories,
            cues: false,
            buttons: Buttons::new(&button_labels(), None),
            check_hover: false,
            check_pressed: false,
            scan: None,
            check: None,
            progress: None,
            found: 0,
            unchecked: 0,
            poster,
            cache,
            l: Layout::default(),
        };
        dlg.cats.set_len(Category::ALL.len());
        dlg.cats.select(0);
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

    /// Checking files (closing the window stops it).
    pub fn checking(&self) -> bool {
        self.check.is_some()
    }

    pub fn retheme(&mut self, env: &Env) {
        self.d.retheme(env.t);
        self.relabel(env);
    }

    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(t!("dialog.health.title"));
        self.buttons.labels = button_labels().to_vec();
        self.layout(env);
        self.d.win.invalidate();
    }

    /// The library's tracks: the tag checks start.
    pub fn set_tracks(&mut self, tracks: Vec<TrackInfo>) {
        self.tracks = Arc::new(tracks);
        self.quick = None;
        self.scan = Some(HealthScan::start(
            self.tracks.clone(),
            self.cache.clone(),
            self.poster,
        ));
        self.d.win.invalidate();
    }

    /// `APP_HEALTH`: the scan's result or the file check's progress.
    pub fn poll(&mut self, env: &Env) {
        if let Some(scan) = self.scan.as_mut() {
            if let Some(done) = scan.take() {
                self.scan = None;
                self.quick = Some(done.quick);
                self.results = done.results;
                self.refresh(env);
            }
        }
        let Some(check) = &self.check else {
            return;
        };
        let mut finished = false;
        for e in check.take() {
            match e {
                CheckEvent::Progress { done, total } => self.progress = Some((done, total)),
                CheckEvent::File { key, result } => {
                    let bad = result.problem.is_some()
                        || result.md5_mismatch
                        || matches!(result.spectrum, SpectrumResult::Transcoded { .. });
                    if bad {
                        self.found += 1;
                    }
                    self.results.insert(key, result);
                }
                CheckEvent::Done { .. } => finished = true,
            }
        }
        if finished {
            self.check = None;
            self.progress = None;
            self.refresh(env);
        }
        self.d.win.invalidate();
    }

    /// New findings from the tracks, the tag checks and the file results.
    fn refresh(&mut self, env: &Env) {
        let Some(quick) = &self.quick else {
            return;
        };
        self.findings = health::findings(&self.tracks, quick, &self.results);
        self.by_cat = by_category(&self.findings);
        self.unchecked = health::unchecked(&self.tracks, &self.results).len();
        let n = self.current().len();
        self.list.set_len(n);
        self.update_buttons();
        self.layout(env);
        self.d.win.invalidate();
    }

    fn category(&self) -> Category {
        self.cats
            .selected
            .and_then(|i| Category::ALL.get(i).copied())
            .unwrap_or(Category::Duplicates)
    }

    /// The selected category's findings (indices into `findings`).
    fn current(&self) -> &[usize] {
        self.cats
            .selected
            .and_then(|i| self.by_cat.get(i))
            .map_or(&[], Vec::as_slice)
    }

    fn selected_finding(&self) -> Option<&Finding> {
        let i = *self.current().get(self.list.selected?)?;
        self.findings.get(i)
    }

    /// The tracks Send to playlist takes: the selected finding's, or the whole
    /// category's when the category list has the keyboard.
    fn tracks_to_send(&self) -> Vec<TrackInfo> {
        let mut seen = std::collections::HashSet::new();
        let picks: Vec<&Finding> = match (self.focus, self.selected_finding()) {
            (Focus::Categories, _) | (_, None) => self
                .current()
                .iter()
                .filter_map(|&i| self.findings.get(i))
                .collect(),
            (_, Some(f)) => vec![f],
        };
        picks
            .iter()
            .flat_map(|f| f.tracks.iter())
            .filter(|&&i| seen.insert(i))
            .filter_map(|&i| self.tracks.get(i).cloned())
            .collect()
    }

    fn update_buttons(&mut self) {
        let any = !self.current().is_empty();
        let has_file = self.selected_finding().is_some();
        self.buttons.disabled = vec![!any, !has_file, false];
    }

    fn select_category(&mut self, i: usize) {
        if self.cats.selected != Some(i) {
            self.cats.select(i);
            let n = self.current().len();
            self.list.set_len(n);
            self.list.selected = None;
            self.list.scroll_to(0);
        }
        self.update_buttons();
        self.d.win.invalidate();
    }

    fn layout(&mut self, env: &Env) {
        let s = self.d.scale;
        let (w, h) = (self.d.w, self.d.h);
        let pad = px(PAD, s);
        let bh = px(BUTTON_H, s);
        let line_h = px(LINE_H, s);
        let header = Rect::new(pad, pad, (w - 2 * pad).max(0), px(22, s));
        let buttons_r = Rect::new(pad, h - pad - bh, (w - 2 * pad).max(0), bh);
        let status = Rect::new(
            pad,
            buttons_r.y - px(8, s) - line_h,
            (w - 2 * pad).max(0),
            line_h,
        );
        let top = header.bottom() + px(8, s);
        let bottom = status.y - px(6, s);
        let cats_w = px(CATS_W, s).min((w - 3 * pad) / 2);
        let cats = Rect::new(pad, top, cats_w, (bottom - top).max(0));
        let list = Rect::new(
            cats.right() + px(8, s),
            top,
            (w - pad - cats.right() - px(8, s)).max(0),
            (bottom - top).max(0),
        );
        self.cats.set_rect(cats, s);
        self.list.set_rect(list, s);
        let check_label = self.check_label();
        let cw = controls::button_width(env.gfx, check_label, s);
        self.l = Layout {
            header,
            summary: header,
            status,
            check: Rect::new(pad, buttons_r.y, cw, bh),
        };
        self.buttons.layout(env.gfx, buttons_r, s);
    }

    fn check_label(&self) -> &'static str {
        match &self.check {
            Some(c) if c.stopping() => t!("dialog.health.stopping"),
            Some(_) => t!("dialog.health.stop"),
            None => t!("dialog.health.check"),
        }
    }

    fn check_enabled(&self) -> bool {
        match &self.check {
            Some(c) => !c.stopping(),
            None => self.quick.is_some() && self.unchecked > 0,
        }
    }

    /// Check files / Stop.
    fn toggle_check(&mut self, env: &Env) {
        if !self.check_enabled() {
            return;
        }
        if let Some(c) = &self.check {
            c.stop();
        } else {
            let paths = health::unchecked(&self.tracks, &self.results);
            if paths.is_empty() {
                return;
            }
            self.found = 0;
            self.progress = Some((0, paths.len()));
            self.check = Some(FileCheck::start(
                paths,
                self.results.clone(),
                self.cache.clone(),
                0,
                self.poster,
            ));
        }
        self.layout(env);
        self.d.win.invalidate();
    }

    fn press(&mut self, i: usize, out: &mut Vec<Action>) {
        if self.buttons.disabled.get(i).copied().unwrap_or(false) {
            return;
        }
        match i {
            0 => {
                let tracks = self.tracks_to_send();
                if !tracks.is_empty() {
                    let name = t!(
                        "dialog.health.playlist_name",
                        category = category_label(self.category())
                    );
                    out.push(Action::SendAs(tracks, name));
                }
            }
            1 => {
                let path = self
                    .selected_finding()
                    .and_then(|f| f.tracks.first())
                    .and_then(|&i| self.tracks.get(i))
                    .map(|t| PathBuf::from(&t.path));
                if let Some(p) = path {
                    out.push(Action::ShowInExplorer(p));
                }
            }
            _ => out.push(Action::Close),
        }
    }

    fn order(&self) -> Vec<Focus> {
        let mut v = vec![Focus::Categories, Focus::Findings];
        if self.check_enabled() {
            v.push(Focus::Check);
        }
        for i in 0..3 {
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
            self.set_focus(f);
        }
    }

    fn set_focus(&mut self, f: Focus) {
        self.focus = f;
        if f == Focus::Findings && self.list.selected.is_none() && self.list.len > 0 {
            self.list.select(0);
            self.update_buttons();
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
                    self.d.win.invalidate();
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
                        Focus::Check => self.toggle_check(env),
                        Focus::Findings if vk == VK_RETURN => self.press(0, out),
                        Focus::Categories if vk == VK_RETURN => self.set_focus(Focus::Findings),
                        _ => {}
                    },
                    VK_RIGHT if self.focus == Focus::Categories => {
                        self.cues = true;
                        self.set_focus(Focus::Findings);
                    }
                    VK_LEFT if self.focus == Focus::Findings => {
                        self.cues = true;
                        self.set_focus(Focus::Categories);
                    }
                    _ => {
                        self.cues = true;
                        match self.focus {
                            Focus::Categories => {
                                let before = self.cats.selected;
                                if self.cats.key(vk) {
                                    let now = self.cats.selected;
                                    self.cats.selected = before;
                                    if let Some(i) = now {
                                        self.select_category(i);
                                    }
                                }
                            }
                            Focus::Findings if self.list.key(vk) => self.update_buttons(),
                            _ => {}
                        }
                        self.d.win.invalidate();
                    }
                }
                Some(0)
            }
            Event::Wheel { delta, x, y, .. } => {
                let lines = window::wheel_scroll_lines();
                if self.cats.rect.contains(x, y) {
                    self.cats.wheel(delta, lines);
                } else {
                    self.list.wheel(delta, lines);
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                let mut changed = self.buttons.hover_at(x, y);
                changed |= self.cats.mouse_move(x, y);
                changed |= self.list.mouse_move(x, y);
                let ch = self.l.check.contains(x, y) && self.check_enabled();
                changed |= ch != self.check_hover;
                self.check_hover = ch;
                if changed {
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseLeave => {
                self.buttons.hover = None;
                self.check_hover = false;
                self.cats.mouse_leave();
                self.list.mouse_leave();
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseDown {
                button: MouseButton::Left,
                x,
                y,
                double,
                ..
            } => {
                if let Some(i) = self.buttons.at(x, y) {
                    if !self.buttons.disabled.get(i).copied().unwrap_or(false) {
                        self.buttons.pressed = Some(i);
                        self.buttons.hover = Some(i);
                        self.d.win.set_capture();
                        self.set_focus(Focus::Button(i));
                    }
                } else if self.l.check.contains(x, y) {
                    if self.check_enabled() {
                        self.check_pressed = true;
                        self.d.win.set_capture();
                        self.set_focus(Focus::Check);
                    }
                } else if self.cats.rect.contains(x, y) {
                    let before = self.cats.selected;
                    match self.cats.mouse_down(x, y) {
                        Press::Row(i) => {
                            self.cats.selected = before;
                            self.select_category(i);
                        }
                        Press::Thumb => self.d.win.set_capture(),
                        _ => {}
                    }
                    self.set_focus(Focus::Categories);
                } else if self.list.rect.contains(x, y) {
                    match self.list.mouse_down(x, y) {
                        Press::Row(_) => {
                            self.update_buttons();
                            if double {
                                self.focus = Focus::Findings;
                                self.press(0, out);
                            }
                        }
                        Press::Thumb => self.d.win.set_capture(),
                        _ => {}
                    }
                    self.set_focus(Focus::Findings);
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
                self.cats.mouse_up();
                self.list.mouse_up();
                if self.check_pressed {
                    self.check_pressed = false;
                    if self.l.check.contains(x, y) {
                        self.toggle_check(env);
                    }
                } else if let Some(i) = self.buttons.release(x, y) {
                    self.press(i, out);
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::CaptureLost => {
                self.buttons.pressed = None;
                self.check_pressed = false;
                self.cats.mouse_up();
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
        let counts = counts(
            &self.by_cat,
            self.quick.is_some(),
            !self.results.is_empty() || self.checking(),
        );
        let rows: Vec<(String, String)> = self
            .list
            .visible()
            .iter()
            .map(|(i, _)| {
                self.current()
                    .get(*i)
                    .and_then(|&k| self.findings.get(k))
                    .map(|f| (subject(f, &self.tracks, self.quick.as_ref()), detail(f)))
                    .unwrap_or_default()
            })
            .collect();
        let first = self.list.visible().first().map_or(0, |(i, _)| *i);
        let p = Paint {
            l: &self.l,
            cats: &self.cats,
            list: &self.list,
            counts: &counts,
            rows: &rows,
            first_row: first,
            empty: empty_text(
                self.category(),
                self.quick.is_some(),
                self.results.len(),
                self.unchecked,
            ),
            summary: self.summary(),
            status: self.status(),
            check_label: self.check_label(),
            check_look: ButtonLook {
                hover: self.check_hover,
                pressed: self.check_pressed,
                focused: self.cues && window_focus && self.focus == Focus::Check,
                default: false,
                disabled: !self.check_enabled(),
            },
            buttons: &self.buttons,
            focus: window_focus.then_some(self.focus),
            cues: self.cues,
            size: (self.d.w, self.d.h),
            scale: self.d.scale,
        };
        self.d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }

    /// `4,512 tracks · 3,980 files checked`.
    fn summary(&self) -> String {
        if self.quick.is_none() {
            return String::new();
        }
        summary_text(self.tracks.len(), self.results.len())
    }

    /// Progress, or what the category is about.
    fn status(&self) -> String {
        if self.quick.is_none() {
            return t!("dialog.health.reading").to_string();
        }
        if let Some((done, total)) = self.progress {
            return progress_text(done, total, self.found);
        }
        let c = self.category();
        let mut s = category_hint(c).to_string();
        if c.needs_files() && self.unchecked > 0 {
            s.push(' ');
            s.push_str(&tn!("dialog.health.unchecked", self.unchecked));
        }
        s
    }
}

fn summary_text(tracks: usize, files: usize) -> String {
    let mut s = tn!("common.tracks", tracks);
    if files > 0 {
        s.push_str(" \u{00B7} ");
        s.push_str(&tn!("dialog.health.files_checked", files));
    }
    s
}

fn progress_text(done: usize, total: usize, found: usize) -> String {
    let mut s = t!("dialog.health.checking", done = done, total = total);
    if found > 0 {
        s.push_str(" \u{00B7} ");
        s.push_str(&tn!("dialog.health.found", found));
    }
    s
}

/// What an empty list says: nothing found, or the files still to check.
fn empty_text(c: Category, scanned: bool, checked: usize, unchecked: usize) -> &'static str {
    if !scanned {
        ""
    } else if c.needs_files() && checked == 0 {
        t!("dialog.health.check_first")
    } else if c.needs_files() && unchecked > 0 {
        t!("dialog.health.nothing_yet")
    } else {
        t!("dialog.health.nothing")
    }
}

/// The count shown beside each category: the findings, or a dash for file
/// checks never run (and nothing while the library is read).
fn counts(by_cat: &[Vec<usize>], scanned: bool, files_known: bool) -> Vec<String> {
    Category::ALL
        .iter()
        .enumerate()
        .map(|(k, c)| {
            if !scanned {
                String::new()
            } else if c.needs_files() && !files_known {
                "\u{2013}".to_string()
            } else {
                by_cat.get(k).map_or(0, Vec::len).to_string()
            }
        })
        .collect()
}

struct Paint<'a> {
    l: &'a Layout,
    cats: &'a LineList,
    list: &'a LineList,
    counts: &'a [String],
    /// The visible findings' (subject, detail), from `first_row`.
    rows: &'a [(String, String)],
    first_row: usize,
    /// Shown in an empty list.
    empty: &'static str,
    summary: String,
    status: String,
    check_label: &'a str,
    check_look: ButtonLook,
    buttons: &'a Buttons,
    focus: Option<Focus>,
    cues: bool,
    size: (i32, i32),
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let cx = Ctx::new(c, t, p.scale);
    c.fill(Rect::new(0, 0, p.size.0, p.size.1), t.chrome_bg);
    c.text(
        t!("dialog.health.heading"),
        p.l.header,
        &cx.style_w(t.text, W_SEMIBOLD),
    );
    c.text(
        &p.summary,
        p.l.summary,
        &cx.style(t.text_secondary).align(Align::Right),
    );
    let cats_focus = p.focus == Some(Focus::Categories);
    p.cats.draw(&cx, cats_focus, |i| {
        let label = Category::ALL.get(i).map_or("", |c| category_label(*c));
        (
            label.to_string(),
            p.counts.get(i).cloned().unwrap_or_default(),
        )
    });
    let list_focus = p.focus == Some(Focus::Findings);
    p.list.draw(&cx, list_focus, |i| {
        p.rows
            .get(i.wrapping_sub(p.first_row))
            .cloned()
            .unwrap_or_default()
    });
    if p.list.len == 0 && !p.empty.is_empty() {
        let inner = p.list.rect.inset_all(px(12, p.scale));
        let style = cx.style(t.text_secondary).align(Align::Center);
        c.text(p.empty, inner, &style);
    }
    cx.text(&p.status, p.l.status, t.text_secondary);
    controls::draw_button(&cx, p.l.check, p.check_label, p.check_look);
    let button_focus = match p.focus {
        Some(Focus::Button(i)) if p.cues => Some(i),
        _ => None,
    };
    p.buttons.draw(&cx, button_focus);
}

/// Snapshot mode (`--dialog health[:page]`, Faz 23): the window over `tracks`
/// with `results` (synthetic file results) and folder covers from `has_cover`,
/// showing category `page` (e.g. `broken`) or the first one with findings;
/// `checking` shows a running check.
pub fn snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    tracks: &[TrackInfo],
    results: &Results,
    has_cover: &mut dyn FnMut(&str, &str) -> bool,
    page: &str,
) -> SysResult<BitmapTarget> {
    let (w, h) = (px(SIZE.0, scale), px(SIZE.1, scale));
    let quick = health::quick_checks(tracks, has_cover);
    let findings = health::findings(tracks, &quick, results);
    let by_cat = by_category(&findings);
    let checking = page == "checking";
    let wanted = Category::ALL.iter().position(|c| {
        let key = format!("{c:?}").to_ascii_lowercase();
        key == page.replace(['-', '_'], "")
    });
    let cat = wanted
        .or_else(|| by_cat.iter().position(|v| !v.is_empty()))
        .unwrap_or(0);
    let mut cats = LineList::new(None);
    let mut list = LineList::new(Some(0.46));
    let pad = px(PAD, scale);
    let bh = px(BUTTON_H, scale);
    let line_h = px(LINE_H, scale);
    let header = Rect::new(pad, pad, w - 2 * pad, px(22, scale));
    let buttons_r = Rect::new(pad, h - pad - bh, w - 2 * pad, bh);
    let status_r = Rect::new(
        pad,
        buttons_r.y - px(8, scale) - line_h,
        w - 2 * pad,
        line_h,
    );
    let top = header.bottom() + px(8, scale);
    let bottom = status_r.y - px(6, scale);
    let cats_r = Rect::new(pad, top, px(CATS_W, scale), bottom - top);
    let list_r = Rect::new(
        cats_r.right() + px(8, scale),
        top,
        w - pad - cats_r.right() - px(8, scale),
        bottom - top,
    );
    cats.set_rect(cats_r, scale);
    cats.set_len(Category::ALL.len());
    cats.select(cat);
    list.set_rect(list_r, scale);
    let current = by_cat.get(cat).cloned().unwrap_or_default();
    list.set_len(current.len());
    if !current.is_empty() {
        list.select(0);
    }
    let rows: Vec<(String, String)> = list
        .visible()
        .iter()
        .filter_map(|(i, _)| {
            let f = findings.get(*current.get(*i)?)?;
            Some((subject(f, tracks, Some(&quick)), detail(f)))
        })
        .collect();
    let mut buttons = Buttons::new(&button_labels(), None);
    buttons.disabled = vec![current.is_empty(), current.is_empty(), false];
    buttons.layout(gfx, buttons_r, scale);
    let check_label = if checking {
        t!("dialog.health.stop")
    } else {
        t!("dialog.health.check")
    };
    let l = Layout {
        header,
        summary: header,
        status: status_r,
        check: Rect::new(
            pad,
            buttons_r.y,
            controls::button_width(gfx, check_label, scale),
            bh,
        ),
    };
    let unchecked = health::unchecked(tracks, results).len();
    let status = if checking {
        progress_text(results.len(), results.len() + unchecked.max(1), 2)
    } else {
        let c = Category::ALL[cat];
        let mut s = category_hint(c).to_string();
        if c.needs_files() && unchecked > 0 {
            s.push(' ');
            s.push_str(&tn!("dialog.health.unchecked", unchecked));
        }
        s
    };
    let counts = counts(&by_cat, true, !results.is_empty());
    let p = Paint {
        l: &l,
        cats: &cats,
        list: &list,
        counts: &counts,
        rows: &rows,
        first_row: 0,
        empty: empty_text(Category::ALL[cat], true, results.len(), unchecked),
        summary: summary_text(tracks.len(), results.len()),
        status,
        check_label,
        check_look: ButtonLook {
            hover: false,
            pressed: false,
            focused: false,
            default: false,
            disabled: !checking && unchecked == 0,
        },
        buttons: &buttons,
        focus: Some(Focus::Findings),
        cues: false,
        size: (w, h),
        scale,
    };
    let target = gfx.bitmap_target(w as u32, h as u32)?;
    target.draw(gfx, |c| paint(c, t, &p))?;
    Ok(target)
}

/// Snapshot mode over the demo library: a few problems are put in (a copy
/// downloaded as MP3, a missing track, a year that differs) and the file
/// checks of the five demo albums are made up (two damaged files, two
/// transcodes, a checksum error, dynamic range); `unchecked` shows the window
/// before any file check.
pub fn demo_snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    library: &[TrackInfo],
    page: &str,
) -> SysResult<BitmapTarget> {
    use crate::app::health::FileResult;
    let mut tracks: Vec<TrackInfo> = library
        .iter()
        .filter(|t| !(t.album == "Low Tide Radio" && t.title == "Long Wave"))
        .cloned()
        .collect();
    // The library-only albums' generic "Track N" titles would all be copies
    // of each other: give every album its own lengths.
    for t in &mut tracks {
        if t.title.starts_with("Track ") {
            let salt: u64 = t.album.bytes().map(u64::from).sum();
            t.duration_ms += (salt % 23) * 9_000;
        }
    }
    if let Some(t) = tracks.iter_mut().find(|t| t.title == "Mission Garden") {
        t.date = "2018".into();
    }
    if let Some(src) = tracks.iter().find(|t| t.title == "Harbour Lights").cloned() {
        tracks.push(TrackInfo {
            path: format!(
                "{}\\Downloads\\Harbour Lights.mp3",
                crate::app::fixture::MUSIC_ROOT
            ),
            codec: "MP3".into(),
            bitrate: 320,
            lossless: false,
            bits: 0,
            has_art: false,
            genre: String::new(),
            ..src
        });
    }
    let mut results = Results::new();
    if page != "unchecked" {
        let base = |album: &str| match album {
            "Low Tide Radio" => Some(8.3),
            "Glass Orchard" => Some(11.6),
            "Signal Path" => Some(5.7),
            "Paper Satellites" => Some(9.2),
            "Winter Sessions" => Some(13.4),
            _ => None,
        };
        for (i, tr) in tracks.iter().enumerate() {
            let Some(dr) = base(&tr.album).filter(|_| !tr.path.contains("\\Downloads\\")) else {
                continue;
            };
            let flac = tr.lossless;
            let spectrum = if !flac {
                SpectrumResult::NotChecked
            } else {
                match tr.title.as_str() {
                    "Orbit Decay" => SpectrumResult::Transcoded {
                        cutoff_hz: 16_050.0,
                        likely_source: "MP3 \u{2264} 128 kbps".into(),
                        confidence: 0.93,
                    },
                    "Apogee" => SpectrumResult::Transcoded {
                        cutoff_hz: 16_000.0,
                        likely_source: "MP3 \u{2264} 128 kbps".into(),
                        confidence: 0.88,
                    },
                    "Mirror Season" => SpectrumResult::Suspicious {
                        cutoff_hz: 19_600.0,
                    },
                    _ => SpectrumResult::Genuine,
                }
            };
            let problem = match tr.title.as_str() {
                "Undertow" => Some(FileProblem::Damaged {
                    kind: Damage::Corrupt,
                    at_ms: 161_000,
                    count: 2,
                }),
                "Woodsmoke" => Some(FileProblem::Damaged {
                    kind: Damage::Truncated,
                    at_ms: 298_000,
                    count: 1,
                }),
                _ => None,
            };
            results.insert(
                health::path_key(&tr.path),
                FileResult {
                    size: tr.size,
                    mtime: tr.mtime.max(0) as u64,
                    problem,
                    spectrum,
                    md5_mismatch: flac && tr.title == "Glasshouse",
                    dr: Some(dr + (i % 5) as f64 * 0.2 - 0.4),
                },
            );
        }
    }
    let page = if page == "unchecked" { "broken" } else { page };
    // Two of the library-only albums have no cover image in their folder.
    let mut has_cover =
        |_: &str, album: &str| album != "Coastline Demos" && album != "Telemetry EP";
    snapshot(gfx, t, scale, &tracks, &results, &mut has_cover, page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::health::FileResult;
    use crate::i18n::Lang;

    fn track(path: &str, title: &str, no: u32) -> TrackInfo {
        TrackInfo {
            path: path.into(),
            title: title.into(),
            artist: "Northern Static".into(),
            album: "Low Tide Radio".into(),
            date: "2019".into(),
            genre: "Indie Rock".into(),
            track_no: no,
            duration_ms: 200_000 + u64::from(no) * 1000,
            has_art: true,
            ..TrackInfo::default()
        }
    }

    #[test]
    fn subjects_and_details() {
        crate::app::menus::in_lang(Lang::En, || {
            let tracks = vec![
                track(r"C:\M\A\01.flac", "Harbour Lights", 1),
                track(r"C:\M\A\02.flac", "Static Bloom", 2),
                track(r"C:\M\A\05.flac", "Paper Boats", 5),
                track(r"C:\M\Copy\01.mp3", "Harbour Lights", 1),
            ];
            let quick = health::quick_checks(&tracks, &mut |_, _| true);
            let mut results = Results::new();
            results.insert(
                health::path_key(r"C:\M\A\02.flac"),
                FileResult {
                    size: 1,
                    mtime: 1,
                    problem: Some(FileProblem::Damaged {
                        kind: Damage::Truncated,
                        at_ms: 125_000,
                        count: 1,
                    }),
                    spectrum: SpectrumResult::Transcoded {
                        cutoff_hz: 16_000.0,
                        likely_source: "MP3 ≤ 128 kbps".into(),
                        confidence: 0.9,
                    },
                    md5_mismatch: false,
                    dr: Some(7.7),
                },
            );
            let all = health::findings(&tracks, &quick, &results);
            let text = |c: Category| -> Vec<(String, String)> {
                all.iter()
                    .filter(|f| f.category == c)
                    .map(|f| (subject(f, &tracks, Some(&quick)), detail(f)))
                    .collect()
            };
            assert_eq!(
                text(Category::Duplicates),
                [(
                    "Northern Static \u{2013} Harbour Lights".to_string(),
                    "2 copies".to_string()
                )]
            );
            let gaps = text(Category::Gaps);
            assert_eq!(gaps.len(), 1, "{gaps:?}");
            assert_eq!(gaps[0].0, "Northern Static \u{2013} Low Tide Radio");
            assert!(gaps[0].1.contains("3, 4"), "{gaps:?}");
            assert_eq!(
                text(Category::Broken),
                [(
                    "Northern Static \u{2013} Static Bloom".to_string(),
                    "Ends early at 2:05".to_string()
                )]
            );
            assert_eq!(
                text(Category::Transcoded)[0].1,
                "Cut off at 16.0 kHz \u{2013} likely MP3 ≤ 128 kbps"
            );
            assert_eq!(text(Category::DynamicRange)[0].1, "DR8 \u{00B7} 1 track");
            let counts = counts(&by_category(&all), true, false);
            assert_eq!(counts[0], "1");
            assert_eq!(counts[5], "\u{2013}", "file checks not known");
        });
    }

    #[test]
    fn clock_and_texts() {
        assert_eq!(clock(61_000), "1:01");
        assert_eq!(clock(3_725_000), "1:02:05");
        assert_eq!(khz(19_560.0), "19.6");
        {
            {
                let lang = Lang::En;
                let mut all: Vec<String> = Vec::new();
                for c in Category::ALL {
                    all.push(category_label(c).into());
                    all.push(category_hint(c).into());
                }
                for f in [
                    TagField::Title,
                    TagField::Artist,
                    TagField::Album,
                    TagField::AlbumArtist,
                    TagField::Date,
                    TagField::Genre,
                    TagField::TrackNumber,
                    TagField::TrackTotal,
                    TagField::DiscNumber,
                ] {
                    all.push(field_label(f).into());
                }
                all.extend(button_labels().iter().map(|s| s.to_string()));
                all.push(summary_text(3, 2));
                all.push(progress_text(1, 9, 2));
                all.push(tn!("dialog.health.unchecked", 4));
                all.push(t!("dialog.health.playlist_name", category = "x"));
                for key in [
                    t!("dialog.health.title"),
                    t!("dialog.health.heading"),
                    t!("dialog.health.reading"),
                    t!("dialog.health.nothing"),
                    t!("dialog.health.nothing_yet"),
                    t!("dialog.health.check_first"),
                    t!("dialog.health.check"),
                    t!("dialog.health.stop"),
                    t!("dialog.health.stopping"),
                    t!("dialog.health.no_cover"),
                    t!("dialog.health.md5_mismatch"),
                ] {
                    all.push(key.into());
                }
                let kinds = [
                    FindingKind::Tags(IssueKind::MixedYears {
                        years: vec![2019, 2020],
                    }),
                    FindingKind::Tags(IssueKind::MixedDates {
                        dates: vec!["2019".into()],
                    }),
                    FindingKind::Tags(IssueKind::InconsistentAlbumArtist {
                        values: vec!["A".into(), "B".into()],
                    }),
                    FindingKind::Tags(IssueKind::DuplicateTrackNumber {
                        disc: 2,
                        track_no: 4,
                    }),
                    FindingKind::Tags(IssueKind::InconsistentTrackTotal {
                        disc: 1,
                        totals: vec![10, 12],
                    }),
                    FindingKind::Tags(IssueKind::TrackBeyondTotal {
                        disc: 1,
                        track_no: 13,
                        total: 12,
                    }),
                    FindingKind::Tags(IssueKind::MixedAlbumsInFolder {
                        folder: "f".into(),
                        albums: vec!["A".into()],
                    }),
                    FindingKind::Tags(IssueKind::MissingTags {
                        fields: vec![TagField::Date],
                    }),
                    FindingKind::Broken(FileProblem::Unreadable("x".into())),
                    FindingKind::Broken(FileProblem::Damaged {
                        kind: Damage::Corrupt,
                        at_ms: 1,
                        count: 3,
                    }),
                    FindingKind::Broken(FileProblem::Damaged {
                        kind: Damage::MissingAudio,
                        at_ms: 1,
                        count: 1,
                    }),
                    FindingKind::Broken(FileProblem::Damaged {
                        kind: Damage::Stopped,
                        at_ms: 1,
                        count: 1,
                    }),
                    FindingKind::Transcoded(SpectrumResult::Suspicious {
                        cutoff_hz: 19_500.0,
                    }),
                    FindingKind::ChecksumMismatch,
                ];
                for kind in kinds {
                    let f = Finding {
                        category: Category::AlbumTags,
                        kind,
                        album: None,
                        tracks: vec![0, 1],
                    };
                    all.push(detail(&f));
                }
                for text in all {
                    assert!(
                        !text.is_empty() && !text.contains("dialog."),
                        "{lang:?}: {text}"
                    );
                }
            }
        }
        // The texts come in the process language (English in tests); the
        // Turkish table has every key (`i18n` checks), spot-checked here.
        for key in [
            "dialog.health.title",
            "dialog.health.check_first",
            "dialog.health.lossy_source",
        ] {
            assert_ne!(
                crate::i18n::text_in(Lang::Tr, key),
                crate::i18n::text_in(Lang::En, key)
            );
        }
    }
}

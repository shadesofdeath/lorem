//! Rip audio CD window (Faz 39, Library › Rip audio CD…). While the disc is
//! read (TOC, CD-Text, MusicBrainz by disc ID) the window says so; then the
//! disc's tracks with a box each, the album's and the selected track's names
//! (from MusicBrainz, the CD-Text or none, all editable; another release of
//! several is chosen with Other release…), the output format, folder and file
//! names, secure mode, C2, AccurateRip, the log and the drive's read offset.
//! Rip reads the chosen tracks on a worker thread: each row shows how far it
//! is, then what happened (AccurateRip's verdict, re-reads, suspicious
//! positions, errors); the rest goes on when a track fails. Closing the
//! window stops a rip; the track being read is discarded.

use super::{style_edit, Action, Buttons, DialogWin, Env};
use crate::app::ripper::{RipMsg, Ripper};
use crate::cd::access::Session;
use crate::cd::accuraterip::ArStatus;
use crate::cd::meta::{DiscMeta, MetaSource};
use crate::cd::reader::ReadOptions;
use crate::cd::rip::{self, ArLookup, RipEvent, RipOutcome, RipPlan, TrackResult};
use crate::geom::{px, Rect};
use crate::net::http::Http;
use crate::sys::d2d::{Align, BitmapTarget, Canvas, Gfx};
use crate::sys::edit::Edit;
use crate::sys::window::{self, Event, MouseButton, Poster, WindowId};
use crate::sys::SysResult;
use crate::tags::musicbrainz::DiscRelease;
use crate::transcode::convert::Codec;
use crate::ui::draw::{Ctx, W_REGULAR, W_SEMIBOLD};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, ButtonLook, CheckLook, BUTTON_H, CHECK_ROW, EDIT_H};
use crate::ui::widgets::linelist::{LineList, Press};
use crate::ui::widgets::listview::draw_scrollbar;
use crate::{t, tn};
use std::path::{Path, PathBuf};
use std::sync::Arc;

const PAD: i32 = 12;
/// Client size at 96 DPI, and the smallest.
pub const SIZE: (i32, i32) = (720, 620);
const MIN: (i32, i32) = (640, 580);
const ROW_GAP: i32 = 6;
const CELL_GAP: i32 = 12;
const SEG_GAP: i32 = 4;
const SEG_MIN_W: i32 = 64;
const LABEL_MIN_W: i32 = 88;
const LINE_H: i32 = 18;
const BAR_H: i32 = 14;
const HEAD_H: i32 = 22;
const CELL_PAD: i32 = 6;
const CHECK_COL: i32 = 28;
const NUMBER_COL: i32 = 36;
const LENGTH_COL: i32 = 60;
const FIELD_MAX: usize = 512;
const FOLDER_MAX: usize = 1024;
const EN_CHANGE: u16 = 0x0300;
const EN_SETFOCUS: u16 = 0x0100;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_LEFT: u32 = 0x25;
const VK_RIGHT: u32 = 0x27;
/// Wheel lines per notch in the track list.
const WHEEL_LINES: u32 = 3;

/// The formats offered (the converter's, without the rarely wanted ones).
pub const FORMATS: [Codec; 7] = [
    Codec::Flac,
    Codec::Wav,
    Codec::Alac,
    Codec::WavPack,
    Codec::Mp3,
    Codec::Opus,
    Codec::Aac,
];

/// A text box of the window.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Field {
    AlbumArtist,
    Album,
    Year,
    Genre,
    Disc,
    Title,
    Artist,
    Number,
    Folder,
    Naming,
    Offset,
}

const FIELDS: [Field; 11] = [
    Field::AlbumArtist,
    Field::Album,
    Field::Year,
    Field::Genre,
    Field::Disc,
    Field::Title,
    Field::Artist,
    Field::Number,
    Field::Folder,
    Field::Naming,
    Field::Offset,
];

impl Field {
    fn id(self) -> u16 {
        300 + FIELDS.iter().position(|f| *f == self).unwrap_or(0) as u16
    }

    fn from_id(id: u16) -> Option<Field> {
        FIELDS.get(usize::from(id.checked_sub(300)?)).copied()
    }

    fn label(self) -> &'static str {
        match self {
            Field::AlbumArtist => t!("dialog.rip.album_artist"),
            Field::Album => t!("dialog.rip.album"),
            Field::Year => t!("dialog.rip.year"),
            Field::Genre => t!("dialog.rip.genre"),
            Field::Disc => t!("dialog.rip.disc"),
            Field::Title => t!("dialog.rip.title_field"),
            Field::Artist => t!("dialog.rip.artist"),
            Field::Number => t!("dialog.rip.number"),
            Field::Folder => t!("dialog.rip.folder"),
            Field::Naming => t!("dialog.rip.naming"),
            Field::Offset => t!("dialog.rip.offset"),
        }
    }

    /// A field of the selected track.
    fn per_track(self) -> bool {
        matches!(self, Field::Title | Field::Artist | Field::Number)
    }
}

/// The option boxes.
const CHECKS: usize = 4;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Field(Field),
    Table,
    Release,
    Format,
    Browse,
    Check(usize),
    Button(usize),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Hit {
    Release,
    Browse,
    Format(usize),
    Check(usize),
    /// A row's box.
    Box(usize),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Stage {
    /// The disc is being read.
    Reading,
    /// It could not be read.
    Failed,
    Setup,
    Running,
    Done,
}

/// The choices a rip starts from, kept in `[cd]`.
#[derive(Clone, Debug, PartialEq)]
pub struct RipChoices {
    pub codec: Codec,
    pub quality: u32,
    pub folder: String,
    pub naming: String,
    pub secure: bool,
    pub c2: bool,
    pub accuraterip: bool,
    pub write_log: bool,
    /// The drive's read offset correction.
    pub offset: i32,
    pub passes: u32,
    pub max_rereads: u32,
}

impl RipChoices {
    /// From `[cd]`; `folder`: where files go when `[cd]` names no folder;
    /// `offset`: the drive's.
    pub fn from_settings(
        cd: &crate::config::settings::CdSettings,
        folder: &str,
        offset: i32,
    ) -> RipChoices {
        let codec = cd.codec();
        RipChoices {
            codec,
            quality: codec.valid_quality(cd.quality),
            folder: if cd.folder.trim().is_empty() {
                folder.to_string()
            } else {
                cd.folder.clone()
            },
            naming: if cd.naming.trim().is_empty() {
                crate::library::naming::DEFAULT_TEMPLATE.to_string()
            } else {
                cd.naming.clone()
            },
            secure: cd.secure,
            c2: cd.c2,
            accuraterip: cd.accuraterip,
            write_log: cd.write_log,
            offset,
            passes: cd.passes,
            max_rereads: cd.max_rereads,
        }
    }

    pub fn read_options(&self) -> ReadOptions {
        ReadOptions {
            offset: self.offset,
            secure: self.secure,
            passes: self.passes.max(2),
            max_rereads: self.max_rereads,
            c2: self.c2,
            ..ReadOptions::default()
        }
    }
}

/// What a row shows once a rip started.
#[derive(Clone, Debug, PartialEq)]
pub enum RowState {
    /// Not chosen.
    Idle,
    Waiting,
    Reading(f32),
    Done(Box<TrackResult>),
}

/// Everything the window shows, apart from the native controls.
#[derive(Clone)]
pub struct RipModel {
    pub stage: Stage,
    pub letter: char,
    pub session: Option<Arc<Session>>,
    /// Why the disc could not be read.
    pub error: String,
    pub meta: DiscMeta,
    pub releases: Vec<DiscRelease>,
    pub release: Option<usize>,
    /// Why MusicBrainz could not be asked.
    pub lookup_error: Option<String>,
    /// Per audio track: chosen, and the track number written.
    pub checked: Vec<bool>,
    pub numbers: Vec<u32>,
    pub choices: RipChoices,
    /// The offset box's text (it may not parse).
    pub offset_text: String,
    pub rows: Vec<RowState>,
    pub lookup: Option<ArLookup>,
    pub outcome: Option<RipOutcome>,
    /// Tracks the template gave no name.
    pub unnamed: usize,
}

impl RipModel {
    pub fn new(letter: char, choices: RipChoices) -> RipModel {
        RipModel {
            stage: Stage::Reading,
            letter,
            session: None,
            error: String::new(),
            meta: DiscMeta::default(),
            releases: Vec::new(),
            release: None,
            lookup_error: None,
            checked: Vec::new(),
            numbers: Vec::new(),
            offset_text: offset_text(choices.offset),
            choices,
            rows: Vec::new(),
            lookup: None,
            outcome: None,
            unnamed: 0,
        }
    }

    /// The disc was read: its names from the first release, else the CD-Text.
    pub fn set_disc(
        &mut self,
        session: Result<Arc<Session>, crate::cd::drive::CdError>,
        releases: Result<Vec<DiscRelease>, String>,
    ) {
        match session {
            Ok(s) => {
                let n = s.toc.audio_count();
                self.checked = vec![true; n];
                self.numbers = s.toc.audio_tracks().map(|t| u32::from(t.number)).collect();
                self.rows = vec![RowState::Idle; n];
                match releases {
                    Ok(r) => self.releases = r,
                    Err(e) => self.lookup_error = Some(e),
                }
                self.session = Some(s);
                self.stage = Stage::Setup;
                self.choose_release(if self.releases.is_empty() {
                    None
                } else {
                    Some(0)
                });
            }
            Err(e) => {
                self.error = e.to_string();
                self.stage = Stage::Failed;
            }
        }
    }

    /// Names from release `i` (none: the CD-Text's).
    pub fn choose_release(&mut self, i: Option<usize>) {
        let Some(s) = &self.session else {
            return;
        };
        self.release = i.filter(|&i| i < self.releases.len());
        self.meta = match self.release.and_then(|i| self.releases.get(i)) {
            Some(r) => DiscMeta::from_disc_release(&s.toc, r),
            None => DiscMeta::from_cd_text(&s.toc, &s.cd_text),
        };
        if self.meta.disc_no == 0 {
            self.meta.disc_no = 1;
            self.meta.disc_total = self.meta.disc_total.max(1);
        }
    }

    fn track_count(&self) -> usize {
        self.meta.tracks.len()
    }

    /// The text of `f` (the selected track's for a track field).
    pub fn text(&self, f: Field, selected: Option<usize>) -> String {
        let track = selected.and_then(|i| self.meta.tracks.get(i));
        match f {
            Field::AlbumArtist => self.meta.album_artist.clone(),
            Field::Album => self.meta.album.clone(),
            Field::Year => self.meta.date.clone(),
            Field::Genre => self.meta.genre.clone(),
            Field::Disc => match (self.meta.disc_no, self.meta.disc_total) {
                (0, _) => String::new(),
                (n, 0) | (n, 1) => n.to_string(),
                (n, m) => format!("{n}/{m}"),
            },
            Field::Title => track.map(|t| t.title.clone()).unwrap_or_default(),
            Field::Artist => track.map(|t| t.artist.clone()).unwrap_or_default(),
            Field::Number => selected
                .and_then(|i| self.numbers.get(i))
                .map(|n| n.to_string())
                .unwrap_or_default(),
            Field::Folder => self.choices.folder.clone(),
            Field::Naming => self.choices.naming.clone(),
            Field::Offset => self.offset_text.clone(),
        }
    }

    /// `f` edited to `v`.
    pub fn set_text(&mut self, f: Field, selected: Option<usize>, v: &str) {
        let track = selected.and_then(|i| self.meta.tracks.get_mut(i));
        match f {
            Field::AlbumArtist => self.meta.album_artist = v.to_string(),
            Field::Album => self.meta.album = v.to_string(),
            Field::Year => self.meta.date = v.trim().to_string(),
            Field::Genre => self.meta.genre = v.to_string(),
            Field::Disc => {
                let (n, m) = v.split_once('/').unwrap_or((v, ""));
                self.meta.disc_no = n.trim().parse().unwrap_or(0);
                self.meta.disc_total = m.trim().parse().unwrap_or(0);
            }
            Field::Title => {
                if let Some(t) = track {
                    t.title = v.to_string();
                }
            }
            Field::Artist => {
                if let Some(t) = track {
                    t.artist = v.to_string();
                }
            }
            Field::Number => {
                if let Some(n) = selected.and_then(|i| self.numbers.get_mut(i)) {
                    *n = v.trim().parse().unwrap_or(0);
                }
            }
            Field::Folder => self.choices.folder = v.to_string(),
            Field::Naming => self.choices.naming = v.to_string(),
            Field::Offset => {
                self.offset_text = v.to_string();
                if let Some(o) = parse_offset(v) {
                    self.choices.offset = o;
                }
            }
        }
    }

    /// The chosen tracks' tags and names, in disc order: (row, tags, names).
    fn chosen(
        &self,
    ) -> Vec<(
        usize,
        crate::library::track::TrackInfo,
        crate::cd::meta::TrackMeta,
    )> {
        let Some(s) = &self.session else {
            return Vec::new();
        };
        self.meta
            .tracks
            .iter()
            .enumerate()
            .filter(|(i, _)| self.checked.get(*i).copied().unwrap_or(false))
            .map(|(i, m)| {
                let mut info = self.meta.track_info(s, m.number);
                info.track_no = self.numbers.get(i).copied().unwrap_or(info.track_no);
                (i, info, m.clone())
            })
            .collect()
    }

    /// The first chosen track's path under the folder, and why Rip cannot
    /// start.
    pub fn check(&self, available: &[bool; 10]) -> (String, Option<&'static str>) {
        let chosen = self.chosen();
        let c = &self.choices;
        let preview = chosen
            .first()
            .and_then(|(_, t, _)| crate::transcode::convert::relative_dest(&c.naming, t, c.codec))
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let folder = c.folder.trim();
        let problem = if chosen.is_empty() {
            Some(t!("dialog.rip.need_tracks"))
        } else if !available.get(c.codec.index()).copied().unwrap_or(false) {
            Some(t!("dialog.rip.unavailable"))
        } else if folder.is_empty() {
            Some(t!("dialog.rip.need_folder"))
        } else if !Path::new(folder).is_absolute() {
            Some(t!("dialog.rip.need_full_folder"))
        } else if c.naming.trim().is_empty() || preview.is_empty() {
            Some(t!("dialog.rip.need_naming"))
        } else if parse_offset(&self.offset_text).is_none() {
            Some(t!("dialog.rip.bad_offset"))
        } else {
            None
        };
        (preview, problem)
    }

    /// The rip of the chosen tracks, and the rows they are.
    pub fn plan(&mut self) -> Option<(RipPlan, Vec<usize>)> {
        let chosen = self.chosen();
        let pairs: Vec<_> = chosen
            .iter()
            .map(|(_, t, m)| (t.clone(), m.clone()))
            .collect();
        let c = &self.choices;
        let (tracks, unnamed) =
            rip::plan_tracks(&pairs, Path::new(c.folder.trim()), &c.naming, c.codec);
        self.unnamed = unnamed.len();
        let rows: Vec<usize> = chosen
            .iter()
            .enumerate()
            .filter(|(k, _)| !unnamed.contains(k))
            .map(|(_, (row, _, _))| *row)
            .collect();
        if tracks.is_empty() {
            return None;
        }
        Some((
            RipPlan {
                tracks,
                codec: c.codec,
                quality: c.codec.valid_quality(c.quality),
                read: c.read_options(),
                accuraterip: c.accuraterip,
                write_log: c.write_log,
                cover: None,
                release_id: self.meta.release_id.clone(),
                release_group_id: self.meta.release_group_id.clone(),
                barcode: self.meta.barcode.clone(),
            },
            rows,
        ))
    }

    /// The disc's length.
    fn length_ms(&self) -> u64 {
        self.session
            .as_ref()
            .map(|s| {
                s.toc
                    .audio_tracks()
                    .map(|t| s.toc.duration_ms(t.number))
                    .sum()
            })
            .unwrap_or(0)
    }

    fn row_length(&self, i: usize) -> String {
        match (&self.session, self.meta.tracks.get(i)) {
            (Some(s), Some(t)) => crate::util::text::format_duration(s.toc.duration_ms(t.number)),
            _ => String::new(),
        }
    }

    /// Ripped tracks and how many AccurateRip confirmed.
    fn tally(&self) -> (usize, usize, usize) {
        let mut ok = 0;
        let mut accurate = 0;
        let mut total = 0;
        for r in &self.rows {
            match r {
                RowState::Idle => {}
                RowState::Done(res) => {
                    total += 1;
                    if res.ok() {
                        ok += 1;
                    }
                    if matches!(res.ar, ArStatus::Accurate { .. }) {
                        accurate += 1;
                    }
                }
                _ => total += 1,
            }
        }
        (ok, accurate, total + self.unnamed)
    }

    fn fraction(&self) -> f32 {
        let mut done = 0.0f32;
        let mut n = 0usize;
        for r in &self.rows {
            match r {
                RowState::Idle => continue,
                RowState::Waiting => {}
                RowState::Reading(f) => done += f.clamp(0.0, 1.0),
                RowState::Done(_) => done += 1.0,
            }
            n += 1;
        }
        if n == 0 {
            0.0
        } else {
            done / n as f32
        }
    }
}

/// `+6`, `0`, `-30`.
fn offset_text(o: i32) -> String {
    if o > 0 {
        format!("+{o}")
    } else {
        o.to_string()
    }
}

/// An offset box's value, inside the range.
pub fn parse_offset(s: &str) -> Option<i32> {
    let s = s.trim().replace('\u{2212}', "-");
    let v: i32 = s.strip_prefix('+').unwrap_or(&s).parse().ok()?;
    (v.abs() <= crate::cd::access::MAX_OFFSET).then_some(v)
}

/// `Title – Artist (2019, GB)`, the way the source line and the chooser name
/// a release.
pub fn release_name(r: &DiscRelease) -> String {
    let rel = &r.release;
    let mut out = format!("{} \u{2013} {}", rel.title, rel.artist);
    let extra: Vec<&str> = [rel.date.as_deref(), rel.country.as_deref()]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect();
    if !extra.is_empty() {
        out.push_str(&format!(" ({})", extra.join(", ")));
    }
    out
}

/// What a row's status column says, and whether it is secondary text.
pub fn status_text(row: &RowState) -> (String, bool) {
    match row {
        RowState::Idle => (String::new(), true),
        RowState::Waiting => (t!("dialog.rip.waiting").to_string(), true),
        RowState::Reading(f) => (
            t!(
                "dialog.rip.reading_pct",
                percent = (f * 100.0).floor() as u32
            ),
            false,
        ),
        RowState::Done(r) => {
            if let Some(e) = &r.error {
                if *e == crate::cd::drive::CdError::Cancelled.to_string() {
                    return (t!("dialog.rip.st_cancelled").to_string(), true);
                }
                return (t!("dialog.rip.st_failed", error = e), false);
            }
            let mut parts = vec![match r.ar {
                ArStatus::Accurate { confidence, .. } => {
                    t!("dialog.rip.st_accurate", confidence = confidence)
                }
                ArStatus::Mismatch { total } => t!("dialog.rip.st_mismatch", total = total),
                ArStatus::NotInDatabase => t!("dialog.rip.st_not_in_db").to_string(),
                ArStatus::Unknown => t!("dialog.rip.st_copied").to_string(),
            }];
            if !r.stats.suspicious.is_empty() {
                parts.push(tn!("dialog.rip.st_suspicious", r.stats.suspicious.len()));
            } else if r.stats.rereads > 0 {
                parts.push(tn!("dialog.rip.st_rereads", r.stats.rereads));
            }
            if let Some(w) = &r.warning {
                parts.push(t!("dialog.rip.st_tags", error = w));
            }
            (parts.join(" \u{00B7} "), false)
        }
    }
}

/// The AccurateRip line under the counts.
fn lookup_text(l: &ArLookup) -> String {
    match l {
        ArLookup::Off => t!("dialog.rip.ar_off").to_string(),
        ArLookup::Found(p) => tn!("dialog.rip.ar_found", p.len()),
        ArLookup::NotFound => t!("dialog.rip.ar_not_found").to_string(),
        ArLookup::Failed(e) => t!("dialog.rip.ar_failed", error = e),
    }
}

#[derive(Clone, Debug, Default)]
struct Layout {
    header: Rect,
    source: Rect,
    release: Rect,
    /// Every text box's label and frame.
    fields: Vec<(Field, Rect, Rect)>,
    /// The track table: its frame (header strip included).
    table: Rect,
    format_label: Rect,
    formats: Vec<Rect>,
    browse: Rect,
    preview: Rect,
    checks: Vec<Rect>,
    offset_note: Rect,
    note: Rect,
    bar: Rect,
    counts: Rect,
    lines: Vec<Rect>,
}

impl Layout {
    fn field(&self, f: Field) -> Option<(Rect, Rect)> {
        self.fields
            .iter()
            .find(|(g, _, _)| *g == f)
            .map(|(_, l, r)| (*l, *r))
    }
}

fn check_labels() -> [&'static str; CHECKS] {
    [
        t!("dialog.rip.secure"),
        t!("dialog.rip.c2"),
        t!("dialog.rip.accuraterip"),
        t!("dialog.rip.write_log"),
    ]
}

fn check_value(c: &RipChoices, i: usize) -> bool {
    match i {
        0 => c.secure,
        1 => c.c2,
        2 => c.accuraterip,
        _ => c.write_log,
    }
}

fn toggle_check(c: &mut RipChoices, i: usize) {
    match i {
        0 => c.secure = !c.secure,
        1 => c.c2 = !c.c2,
        2 => c.accuraterip = !c.accuraterip,
        _ => c.write_log = !c.write_log,
    }
}

/// The buttons of `stage`.
fn button_labels(stage: Stage, stopping: bool) -> Vec<&'static str> {
    match stage {
        Stage::Reading => vec![t!("common.cancel")],
        Stage::Failed => vec![t!("dialog.rip.close")],
        Stage::Setup => vec![t!("dialog.rip.rip"), t!("common.cancel")],
        Stage::Running if stopping => vec![t!("dialog.rip.stopping")],
        Stage::Running => vec![t!("dialog.rip.stop")],
        Stage::Done => vec![t!("dialog.rip.open_folder"), t!("dialog.rip.close")],
    }
}

fn default_button(stage: Stage) -> Option<usize> {
    match stage {
        Stage::Setup => Some(0),
        Stage::Done => Some(1),
        Stage::Failed => Some(0),
        _ => None,
    }
}

/// A row of label + box cells from `x0` to `x1`: fixed boxes keep their
/// width (96 DPI), the others share the rest.
fn cell_row(
    gfx: &Gfx,
    s: f32,
    (x0, x1, y): (i32, i32, i32),
    cells: &[(Field, Option<i32>)],
    out: &mut Vec<(Field, Rect, Rect)>,
) {
    let font = crate::ui::draw::font(s, W_REGULAR);
    let gap = px(CELL_GAP, s);
    let eh = px(EDIT_H, s);
    let labels: Vec<i32> = cells
        .iter()
        .map(|(f, _)| gfx.measure(f.label(), font).ceil() as i32 + px(8, s))
        .collect();
    let fixed: i32 = cells.iter().filter_map(|(_, w)| w.map(|w| px(w, s))).sum();
    let flex = cells.iter().filter(|(_, w)| w.is_none()).count().max(1) as i32;
    let used = labels.iter().sum::<i32>() + fixed + gap * (cells.len() as i32 - 1).max(0);
    let share = ((x1 - x0 - used) / flex).max(px(40, s));
    let mut x = x0;
    for ((f, w), lw) in cells.iter().zip(labels) {
        let bw = w.map(|w| px(w, s)).unwrap_or(share);
        out.push((*f, Rect::new(x, y, lw, eh), Rect::new(x + lw, y, bw, eh)));
        x += lw + bw + gap;
    }
}

/// Width of the label column of the lower rows.
fn label_w(gfx: &Gfx, s: f32) -> i32 {
    let font = crate::ui::draw::font(s, W_REGULAR);
    let text = [
        t!("dialog.rip.format"),
        t!("dialog.rip.folder"),
        t!("dialog.rip.naming"),
        t!("dialog.rip.offset"),
    ]
    .iter()
    .map(|l| gfx.measure(l, font))
    .fold(0.0f32, f32::max);
    (text.ceil() as i32 + px(16, s)).max(px(LABEL_MIN_W, s))
}

/// Places the controls of `m.stage` in a `w`×`h` client area.
fn compute_layout(
    gfx: &Gfx,
    (w, h): (i32, i32),
    s: f32,
    m: &RipModel,
    buttons: &mut Buttons,
    list: &mut LineList,
) -> Layout {
    let pad = px(PAD, s);
    let bh = px(BUTTON_H, s);
    let eh = px(EDIT_H, s);
    let gap = px(ROW_GAP, s);
    let line_h = px(LINE_H, s);
    let inner_w = (w - 2 * pad).max(0);
    let right = w - pad;
    let mut l = Layout {
        header: Rect::new(pad, pad, inner_w, px(22, s)),
        ..Layout::default()
    };
    let buttons_r = Rect::new(pad, h - pad - bh, inner_w, bh);
    buttons.layout(gfx, buttons_r, s);
    let mut y = l.header.bottom() + px(2, s);
    if matches!(m.stage, Stage::Reading | Stage::Failed) {
        l.source = Rect::new(pad, y, inner_w, line_h * 3);
        return l;
    }
    let release_w = if m.releases.len() > 1 && m.stage == Stage::Setup {
        controls::button_width(gfx, t!("dialog.rip.other_release"), s)
    } else {
        0
    };
    l.release = Rect::new(right - release_w, y, release_w, bh);
    l.source = Rect::new(
        pad,
        y,
        (inner_w - release_w - if release_w > 0 { gap } else { 0 }).max(0),
        bh,
    );
    y += bh + px(8, s);
    if m.stage != Stage::Setup {
        let lines = 2;
        l.bar = Rect::new(
            pad,
            buttons_r.y - px(10, s) - line_h * (lines + 1) - px(6, s) - px(BAR_H, s),
            inner_w,
            px(BAR_H, s),
        );
        l.counts = Rect::new(pad, l.bar.bottom() + px(6, s), inner_w, line_h);
        let mut ly = l.counts.bottom();
        for _ in 0..lines {
            l.lines.push(Rect::new(pad, ly, inner_w, line_h));
            ly += line_h;
        }
        l.table = Rect::new(pad, y, inner_w, (l.bar.y - px(10, s) - y).max(0));
        place_list(list, l.table, s, m.track_count());
        return l;
    }
    cell_row(
        gfx,
        s,
        (pad, right, y),
        &[(Field::AlbumArtist, None), (Field::Album, None)],
        &mut l.fields,
    );
    y += eh + gap;
    cell_row(
        gfx,
        s,
        (pad, right, y),
        &[
            // A full date (2019-03-08) fits, not only a year (Faz 50).
            (Field::Year, Some(84)),
            (Field::Genre, None),
            (Field::Disc, Some(56)),
        ],
        &mut l.fields,
    );
    y += eh + px(10, s);
    let table_top = y;
    // From the buttons up.
    let lw = label_w(gfx, s);
    let x = pad + lw;
    let mut by = buttons_r.y - px(8, s) - line_h;
    l.note = Rect::new(pad, by, inner_w, line_h);
    by -= px(4, s) + eh;
    let offset_y = by;
    by -= gap + px(CHECK_ROW, s);
    let checks_y = by;
    by -= px(4, s) + line_h;
    l.preview = Rect::new(x, by, (right - x).max(0), line_h);
    by -= px(2, s) + eh;
    let naming_y = by;
    by -= gap + eh;
    let folder_y = by;
    by -= gap + bh;
    let format_y = by;
    by -= px(10, s) + eh;
    let track_y = by;
    // Format buttons.
    l.format_label = Rect::new(pad, format_y, lw, bh);
    let seg_w = FORMATS
        .iter()
        .map(|c| controls::button_width(gfx, c.name(), s))
        .max()
        .unwrap_or(0)
        .max(px(SEG_MIN_W, s));
    let seg_w = seg_w
        .min(((right - x) - px(SEG_GAP, s) * (FORMATS.len() as i32 - 1)) / FORMATS.len() as i32);
    l.formats = (0..FORMATS.len())
        .map(|i| Rect::new(x + i as i32 * (seg_w + px(SEG_GAP, s)), format_y, seg_w, bh))
        .collect();
    let browse_w = controls::button_width(gfx, t!("dialog.rip.browse"), s);
    l.browse = Rect::new(right - browse_w, folder_y + (eh - bh) / 2, browse_w, bh);
    l.fields.push((
        Field::Folder,
        Rect::new(pad, folder_y, lw, eh),
        Rect::new(x, folder_y, (l.browse.x - gap - x).max(0), eh),
    ));
    l.fields.push((
        Field::Naming,
        Rect::new(pad, naming_y, lw, eh),
        Rect::new(x, naming_y, (right - x).max(0), eh),
    ));
    let mut cx = pad;
    let font = crate::ui::draw::font(s, W_REGULAR);
    for label in check_labels() {
        let cw = px(controls::CHECK_BOX, s) + px(8, s) + gfx.measure(label, font).ceil() as i32;
        l.checks.push(Rect::new(cx, checks_y, cw, px(CHECK_ROW, s)));
        cx += cw + px(18, s);
    }
    let ow = px(64, s);
    l.fields.push((
        Field::Offset,
        Rect::new(pad, offset_y, lw, eh),
        Rect::new(x, offset_y, ow, eh),
    ));
    l.offset_note = Rect::new(
        x + ow + px(8, s),
        offset_y,
        (right - x - ow - px(8, s)).max(0),
        eh,
    );
    cell_row(
        gfx,
        s,
        (pad, right, track_y),
        &[
            (Field::Number, Some(48)),
            (Field::Title, None),
            (Field::Artist, None),
        ],
        &mut l.fields,
    );
    l.table = Rect::new(
        pad,
        table_top,
        inner_w,
        (track_y - px(10, s) - table_top).max(0),
    );
    place_list(list, l.table, s, m.track_count());
    l
}

/// The list of rows inside a table frame (below its header strip).
fn place_list(list: &mut LineList, table: Rect, s: f32, len: usize) {
    let hh = px(HEAD_H, s);
    list.set_rect(
        Rect::new(
            table.x,
            table.y + hh - 1,
            table.w,
            (table.h - hh + 1).max(0),
        ),
        s,
    );
    list.set_len(len);
}

/// The columns of the track table: (x, width) of box, number, title,
/// artist or length, length or status.
fn table_columns(rows: Rect, s: f32, setup: bool) -> [(i32, i32); 5] {
    let (cw, nw, lw) = (px(CHECK_COL, s), px(NUMBER_COL, s), px(LENGTH_COL, s));
    let flex = (rows.w - cw - nw - lw).max(0);
    let x0 = rows.x;
    let x1 = x0 + cw;
    let x2 = x1 + nw;
    if setup {
        let tw = flex * 55 / 100;
        let x3 = x2 + tw;
        let x4 = x3 + (flex - tw);
        [(x0, cw), (x1, nw), (x2, tw), (x3, flex - tw), (x4, lw)]
    } else {
        // The status says the most once the rip runs.
        let tw = flex * 30 / 100;
        let x3 = x2 + tw;
        let x4 = x3 + lw;
        [(x0, cw), (x1, nw), (x2, tw), (x3, lw), (x4, flex - tw)]
    }
}

/// A table's frame, header strip and column lines; returns its rows' area.
pub(super) fn paint_table_frame(
    cx: &Ctx,
    table: Rect,
    cols: &[(i32, i32)],
    heads: &[&str],
    focused: bool,
) {
    let (c, t, s) = (cx.c, cx.t, cx.s);
    let cp = px(CELL_PAD, s);
    c.fill(table, t.surface);
    let hh = px(HEAD_H, s);
    let head = Rect::new(
        table.x + 1,
        table.y + 1,
        (table.w - 2).max(0),
        (hh - 2).max(0),
    );
    c.fill(head, t.header_bg);
    c.hline(head.x, table.y + hh - 1, head.w, t.line_header);
    for (i, ((x, w), label)) in cols.iter().zip(heads).enumerate() {
        if i + 1 < cols.len() {
            c.vline(x + w - 1, head.y, head.h, t.line_header);
        }
        let r = Rect::new(x + cp, head.y, (w - 2 * cp).max(0), head.h);
        cx.text(label, r, t.text_header);
    }
    c.frame(table, if focused { t.accent } else { t.line }, 1);
}

/// Everything the window draws (shared by the window and snapshot mode).
struct Paint<'a> {
    l: &'a Layout,
    m: &'a RipModel,
    list: &'a LineList,
    available: &'a [bool; 10],
    preview: &'a str,
    problem: Option<&'a str>,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    buttons: &'a Buttons,
    focus: Option<Focus>,
    /// Snapshot mode: the boxes' texts (the window has native EDIT controls).
    texts: bool,
    stopping: bool,
    size: (i32, i32),
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let s = p.scale;
    let cx = Ctx::new(c, t, s);
    let (l, m) = (p.l, p.m);
    c.fill(Rect::new(0, 0, p.size.0, p.size.1), t.chrome_bg);
    let drive = format!("{}:", m.letter);
    let header = match m.stage {
        Stage::Reading => t!("dialog.rip.reading", drive = drive),
        Stage::Failed => t!("dialog.rip.failed", drive = drive),
        Stage::Setup => t!("dialog.rip.header", drive = drive),
        Stage::Running if p.stopping => t!("dialog.rip.header_stopping").to_string(),
        Stage::Running => tn!(
            "dialog.rip.header_running",
            m.rows.iter().filter(|r| **r != RowState::Idle).count(),
            drive = drive
        ),
        Stage::Done if m.outcome.as_ref().is_some_and(|o| o.cancelled) => {
            t!("dialog.rip.header_stopped").to_string()
        }
        Stage::Done => t!("dialog.rip.header_done").to_string(),
    };
    c.text(&header, l.header, &cx.style_w(t.text, W_SEMIBOLD));
    let button_focus = match p.focus {
        Some(Focus::Button(i)) => Some(i),
        _ => None,
    };
    if matches!(m.stage, Stage::Reading | Stage::Failed) {
        let line = Rect::new(l.source.x, l.source.y, l.source.w, px(LINE_H, s));
        if m.stage == Stage::Failed {
            // The reason reads as part of a sentence elsewhere ("…: reason").
            let mut chars = m.error.chars();
            let reason: String = chars
                .next()
                .map(|c| crate::i18n::to_upper(&c.to_string()) + chars.as_str())
                .unwrap_or_default();
            cx.text(&reason, line, t.text);
        } else {
            cx.text(t!("dialog.rip.reading_note"), line, t.text_secondary);
        }
        p.buttons.draw(&cx, button_focus);
        return;
    }
    // Drive, length and where the names came from.
    if let Some(sess) = &m.session {
        let info = format!(
            "{} \u{00B7} {} \u{00B7} {}",
            sess.model,
            tn!("common.tracks", m.track_count()),
            crate::util::text::format_duration(m.length_ms())
        );
        let iw = cx.measure(&info, W_REGULAR);
        let ir = Rect::new(l.header.right() - iw, l.header.y, iw, l.header.h);
        c.text(&info, ir, &cx.style(t.text_secondary).align(Align::Right));
    }
    let source = source_text(m);
    cx.text(&source, l.source, t.text_secondary);
    if l.release.w > 0 {
        let look = ButtonLook {
            hover: p.hover == Some(Hit::Release),
            pressed: p.pressed == Some(Hit::Release),
            focused: p.focus == Some(Focus::Release),
            default: false,
            disabled: false,
        };
        controls::draw_button(&cx, l.release, t!("dialog.rip.other_release"), look);
    }
    paint_tracks(&cx, p);
    if m.stage != Stage::Setup {
        paint_progress(&cx, p);
        p.buttons.draw(&cx, button_focus);
        return;
    }
    let sel = p.list.selected;
    for (f, lr, br) in &l.fields {
        cx.text(f.label(), *lr, t.text);
        let focused = p.focus == Some(Focus::Field(*f));
        controls::draw_edit_frame(&cx, *br, focused);
        if p.texts {
            let tr = controls::edit_child_rect(*br, s).inset(0, 0, 0, px(3, s));
            let text = m.text(*f, sel);
            if text.is_empty() && *f == Field::AlbumArtist {
                cx.text(t!("dialog.rip.album_artist_cue"), tr, t.text_secondary);
            } else {
                cx.text(&text, tr, t.text);
            }
        }
    }
    cx.text(t!("dialog.rip.format"), l.format_label, t.text);
    for (i, (r, codec)) in l.formats.iter().zip(FORMATS).enumerate() {
        let on = m.choices.codec == codec;
        let disabled = !p.available.get(codec.index()).copied().unwrap_or(false);
        let look = ButtonLook {
            hover: p.hover == Some(Hit::Format(i)) && !on && !disabled,
            pressed: on,
            focused: p.focus == Some(Focus::Format) && on,
            default: false,
            disabled,
        };
        controls::draw_button(&cx, *r, codec.name(), look);
    }
    let look = ButtonLook {
        hover: p.hover == Some(Hit::Browse),
        pressed: p.pressed == Some(Hit::Browse),
        focused: p.focus == Some(Focus::Browse),
        default: false,
        disabled: false,
    };
    controls::draw_button(&cx, l.browse, t!("dialog.rip.browse"), look);
    if !p.preview.is_empty() {
        cx.text(
            &t!("dialog.rip.preview", path = p.preview),
            l.preview,
            t.text_secondary,
        );
    }
    for (i, (r, label)) in l.checks.iter().zip(check_labels()).enumerate() {
        let look = CheckLook {
            checked: check_value(&m.choices, i),
            hover: p.hover == Some(Hit::Check(i)),
            focused: p.focus == Some(Focus::Check(i)),
            disabled: false,
        };
        controls::draw_checkbox(&cx, *r, label, look);
    }
    cx.text(
        t!("dialog.rip.offset_note"),
        l.offset_note,
        t.text_secondary,
    );
    match p.problem {
        Some(problem) => cx.text(problem, l.note, t.text),
        None if m.choices.secure => cx.text(t!("dialog.rip.note_secure"), l.note, t.text_secondary),
        None => cx.text(t!("dialog.rip.note_burst"), l.note, t.text_secondary),
    }
    p.buttons.draw(&cx, button_focus);
}

/// Where the names came from.
fn source_text(m: &RipModel) -> String {
    let base = match (m.release.and_then(|i| m.releases.get(i)), m.meta.source) {
        (Some(r), _) => t!("dialog.rip.source_mb", release = release_name(r)),
        (None, MetaSource::CdText) => t!("dialog.rip.source_cdtext").to_string(),
        _ => t!("dialog.rip.source_none").to_string(),
    };
    match &m.lookup_error {
        Some(e) if m.stage == Stage::Setup => {
            format!(
                "{base} \u{00B7} {}",
                t!("dialog.rip.lookup_failed", error = e)
            )
        }
        _ => base,
    }
}

fn paint_tracks(cx: &Ctx, p: &Paint) {
    let (c, t, s) = (cx.c, cx.t, cx.s);
    let (l, m, list) = (p.l, p.m, p.list);
    let setup = m.stage == Stage::Setup;
    let rows = list.rows_rect();
    let cols = table_columns(rows, s, setup);
    let heads = if setup {
        [
            "",
            t!("dialog.rip.col_number"),
            t!("dialog.rip.col_title"),
            t!("dialog.rip.col_artist"),
            t!("dialog.rip.col_length"),
        ]
    } else {
        [
            "",
            t!("dialog.rip.col_number"),
            t!("dialog.rip.col_title"),
            t!("dialog.rip.col_length"),
            t!("dialog.rip.col_status"),
        ]
    };
    let focused = p.focus == Some(Focus::Table);
    paint_table_frame(cx, l.table, &cols, &heads, focused);
    let cp = px(CELL_PAD, s);
    c.push_clip(rows);
    for (i, r) in list.visible() {
        let selected = setup && list.selected == Some(i);
        let bg = if selected && focused {
            Some(t.selection)
        } else if selected {
            Some(t.selection_inactive)
        } else if list.hover == Some(i) && setup {
            Some(t.hover_row)
        } else {
            None
        };
        if let Some(bg) = bg {
            c.fill(r, bg);
        }
        let color = if selected && focused {
            t.selection_text
        } else {
            t.text
        };
        let second = if selected && focused {
            t.selection_text
        } else {
            t.text_secondary
        };
        let cell = |k: usize| {
            let (x, w) = cols[k];
            Rect::new(x + cp, r.y, (w - 2 * cp).max(0), r.h)
        };
        let checked = m.checked.get(i).copied().unwrap_or(false);
        let (bx, bw) = cols[0];
        let box_r = Rect::new(
            bx + (bw - px(controls::CHECK_BOX, s)) / 2,
            r.y,
            px(controls::CHECK_BOX, s),
            r.h,
        );
        controls::draw_checkbox(
            cx,
            box_r,
            "",
            CheckLook {
                checked,
                hover: p.hover == Some(Hit::Box(i)),
                focused: false,
                disabled: !setup,
            },
        );
        let number = m
            .numbers
            .get(i)
            .map(|n| format!("{n:02}"))
            .unwrap_or_default();
        c.text(&number, cell(1), &cx.style(second).align(Align::Right));
        let title = m
            .meta
            .tracks
            .get(i)
            .map(|tr| m.meta.title_of(tr.number))
            .unwrap_or_default();
        cx.text(&title, cell(2), color);
        let length = m.row_length(i);
        if setup {
            let artist = m
                .meta
                .tracks
                .get(i)
                .map(|tr| m.meta.artist_of(tr.number))
                .unwrap_or_default();
            cx.text(&artist, cell(3), color);
            c.text(&length, cell(4), &cx.style(second).align(Align::Right));
        } else {
            c.text(&length, cell(3), &cx.style(second).align(Align::Right));
            let (text, dim) = m
                .rows
                .get(i)
                .map(status_text)
                .unwrap_or((String::new(), true));
            let tone = if dim { t.text_secondary } else { t.text };
            if let Some(RowState::Reading(f)) = m.rows.get(i) {
                // A thin bar under the text.
                let (x, w) = cols[4];
                let bar = Rect::new(x + cp, r.bottom() - px(4, s), (w - 2 * cp).max(0), px(2, s));
                c.fill(bar, t.control_bg);
                let fw = (bar.w as f32 * f.clamp(0.0, 1.0)).round() as i32;
                c.fill(Rect::new(bar.x, bar.y, fw, bar.h), t.accent);
            }
            cx.text(&text, cell(4), tone);
        }
        if selected && focused && p.focus.is_some() {
            c.dotted_frame(r, t.selection_text);
        }
    }
    c.pop_clip();
    if let Some(sb) = list.scrollbar_rect() {
        draw_scrollbar(cx, sb, list.thumb(), list.sb_state);
    }
}

/// The progress bar and the lines under it.
fn paint_progress(cx: &Ctx, p: &Paint) {
    let (c, t) = (cx.c, cx.t);
    let (l, m) = (p.l, p.m);
    let bar = l.bar;
    c.fill(bar, t.control_bg);
    c.frame(bar, t.control_border, 1);
    let inner = bar.inset_all(1);
    let fraction = if m.stage == Stage::Done && !m.outcome.as_ref().is_some_and(|o| o.cancelled) {
        1.0
    } else {
        m.fraction()
    };
    let fill_w = (inner.w as f32 * fraction.clamp(0.0, 1.0)).round() as i32;
    if fill_w > 0 {
        c.fill(Rect::new(inner.x, inner.y, fill_w, inner.h), t.accent);
    }
    let (ok, accurate, total) = m.tally();
    let mut counts = tn!("dialog.rip.counts", ok, total = total);
    if accurate > 0 {
        counts.push_str(" \u{00B7} ");
        counts.push_str(&tn!("dialog.rip.accurate_count", accurate));
    }
    if m.unnamed > 0 {
        counts.push_str(" \u{00B7} ");
        counts.push_str(&tn!("dialog.rip.unnamed", m.unnamed));
    }
    cx.text(&counts, l.counts, t.text);
    let mut lines: Vec<String> = Vec::new();
    if let Some(lk) = &m.lookup {
        lines.push(lookup_text(lk));
    }
    if let Some(o) = &m.outcome {
        if let Some(log) = &o.log {
            lines.push(t!("dialog.rip.log", path = log.display()));
        } else if let Some(e) = &o.log_error {
            lines.push(t!("dialog.rip.log_failed", error = e));
        }
    }
    for (r, text) in l.lines.iter().zip(&lines) {
        cx.text(text, *r, t.text_secondary);
    }
}

pub struct RipDialog {
    d: DialogWin,
    m: RipModel,
    list: LineList,
    edits: Vec<(Field, Edit)>,
    focus: Focus,
    /// Focus cues shown (the keyboard was used).
    cues: bool,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    buttons: Buttons,
    available: [bool; 10],
    run: Option<Ripper>,
    /// The plan's rows (plan index → table row).
    plan_rows: Vec<usize>,
    /// Where the files went (Open folder).
    dest: Option<PathBuf>,
    poster: Option<Poster>,
    l: Layout,
}

impl RipDialog {
    /// The window for the disc in `letter`, which is being read.
    pub fn open(
        owner: WindowId,
        env: &Env,
        letter: char,
        choices: RipChoices,
        poster: Option<Poster>,
    ) -> Option<RipDialog> {
        let title = t!("dialog.rip.title_drive", drive = format!("{letter}:"));
        let d = DialogWin::create(owner, &title, SIZE, MIN, true, env.t)?;
        let mut dlg = RipDialog {
            d,
            m: RipModel::new(letter, choices),
            list: LineList::new(None),
            edits: Vec::new(),
            focus: Focus::Button(0),
            cues: false,
            hover: None,
            pressed: None,
            buttons: Buttons::default(),
            available: Codec::ALL.map(Codec::available),
            run: None,
            plan_rows: Vec::new(),
            dest: None,
            poster,
            l: Layout::default(),
        };
        dlg.enter(env, Stage::Reading);
        dlg.d.win.show(window::Show::Normal);
        dlg.d.win.focus();
        Some(dlg)
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    pub fn letter(&self) -> char {
        self.m.letter
    }

    pub fn stage(&self) -> Stage {
        self.m.stage
    }

    pub fn activate(&self) {
        self.d.win.bring_to_front();
        self.d.win.focus();
    }

    /// The releases to choose from (Other release…) and the chosen one.
    pub fn releases(&self) -> (&[DiscRelease], Option<usize>) {
        (&self.m.releases, self.m.release)
    }

    /// The disc was read (`offset`: its drive's read offset).
    pub fn set_disc(
        &mut self,
        env: &Env,
        session: Result<Arc<Session>, crate::cd::drive::CdError>,
        releases: Result<Vec<DiscRelease>, String>,
        offset: i32,
    ) {
        if self.m.stage != Stage::Reading {
            return;
        }
        // The drive's own offset, once its model is known.
        self.m.choices.offset = offset;
        self.m.offset_text = offset_text(offset);
        self.m.set_disc(session, releases);
        let stage = self.m.stage;
        if stage == Stage::Setup {
            self.list.select(0);
            self.create_edits(env);
        }
        self.enter(env, stage);
        if stage == Stage::Setup {
            self.set_focus(Focus::Table);
        }
    }

    /// Release `i` of the disc's releases names the tracks.
    pub fn set_release(&mut self, env: &Env, i: usize) {
        if self.m.stage != Stage::Setup {
            return;
        }
        self.m.choose_release(Some(i));
        self.sync_edits(false);
        self.update(env);
    }

    /// The folder chosen with Browse….
    pub fn set_folder(&mut self, env: &Env, dir: &Path) {
        let text = dir.to_string_lossy().into_owned();
        self.m.choices.folder = text.clone();
        if let Some(e) = self.edit(Field::Folder) {
            e.set_text(&text);
        }
        self.update(env);
    }

    /// The choices as they are now (kept in `[cd]` when a rip starts).
    pub fn choices(&self) -> &RipChoices {
        &self.m.choices
    }

    /// The drive's model (its read offset is kept under it).
    pub fn model(&self) -> Option<String> {
        self.m.session.as_ref().map(|s| s.model.clone())
    }

    /// Starts the rip (after `Action::RipStart` kept the choices): `http` for
    /// AccurateRip and the cover (`cover`: fetch it).
    pub fn begin(&mut self, env: &Env, http: Option<Arc<dyn Http>>, cover: bool) -> bool {
        if self.m.stage != Stage::Setup || self.run.is_some() {
            return false;
        }
        let Some(session) = self.m.session.clone() else {
            return false;
        };
        let Some((plan, rows)) = self.m.plan() else {
            return false;
        };
        for (i, r) in self.m.rows.iter_mut().enumerate() {
            *r = if rows.contains(&i) {
                RowState::Waiting
            } else {
                RowState::Idle
            };
        }
        self.dest = plan
            .tracks
            .first()
            .and_then(|t| t.dest.parent().map(Path::to_path_buf));
        let cover_of = (cover && !plan.release_id.is_empty()).then(|| plan.release_id.clone());
        let http = http.filter(|_| plan.accuraterip || cover_of.is_some());
        self.plan_rows = rows;
        self.run = Some(Ripper::start(session, plan, http, cover_of, self.poster));
        self.enter(env, Stage::Running);
        true
    }

    /// Takes the rip's reports (`APP_CD`): the files written when it ended.
    pub fn poll(&mut self, env: &Env) -> Option<Vec<PathBuf>> {
        let msgs = self.run.as_ref()?.take();
        let mut finished = None;
        for msg in msgs {
            match msg {
                RipMsg::Event(RipEvent::Lookup(l)) => self.m.lookup = Some(l),
                RipMsg::Event(RipEvent::Started(i)) => self.set_row(i, RowState::Reading(0.0)),
                RipMsg::Event(RipEvent::Progress(i, f)) => self.set_row(i, RowState::Reading(f)),
                RipMsg::Event(RipEvent::Done(i, r)) => self.set_row(i, RowState::Done(Box::new(r))),
                RipMsg::Finished(o) => {
                    let files: Vec<PathBuf> =
                        o.results.iter().filter_map(|r| r.path.clone()).collect();
                    // Rows never started (stopped) say so.
                    for r in &mut self.m.rows {
                        if matches!(r, RowState::Waiting | RowState::Reading(_)) {
                            *r = RowState::Done(Box::new(TrackResult {
                                number: 0,
                                title: String::new(),
                                path: None,
                                error: Some(crate::cd::drive::CdError::Cancelled.to_string()),
                                warning: None,
                                stats: Default::default(),
                                ar_v1: 0,
                                ar_v2: 0,
                                ar: ArStatus::Unknown,
                            }));
                        }
                    }
                    self.m.outcome = Some(*o);
                    finished = Some(files);
                }
            }
        }
        if finished.is_some() {
            self.run = None;
            self.enter(env, Stage::Done);
        }
        self.d.win.invalidate();
        finished
    }

    fn set_row(&mut self, plan_index: usize, state: RowState) {
        if let Some(r) = self
            .plan_rows
            .get(plan_index)
            .and_then(|&row| self.m.rows.get_mut(row))
        {
            *r = state;
        }
    }

    fn stopping(&self) -> bool {
        self.run.as_ref().is_some_and(Ripper::stopping)
    }

    pub fn retheme(&mut self, env: &Env) {
        self.d.retheme(env.t);
        let (win, s) = (self.d.win, self.d.scale);
        for (_, e) in &mut self.edits {
            style_edit(e, win, env.t, s, env.t.control_bg);
        }
        self.layout(env);
    }

    fn create_edits(&mut self, env: &Env) {
        self.layout(env);
        let s = self.d.scale;
        for (f, _, r) in self.l.fields.clone() {
            match Edit::create(
                self.d.win,
                f.id(),
                controls::edit_child_rect(r, s),
                false,
                12,
            ) {
                Ok(mut e) => {
                    style_edit(&mut e, self.d.win, env.t, s, env.t.control_bg);
                    e.set_limit(if f == Field::Folder {
                        FOLDER_MAX
                    } else {
                        FIELD_MAX
                    });
                    if f == Field::AlbumArtist {
                        e.set_cue(t!("dialog.rip.album_artist_cue"));
                    }
                    self.edits.push((f, e));
                }
                Err(e) => crate::log_error!("rip box: {e}"),
            }
        }
        self.sync_edits(false);
    }

    fn edit(&self, f: Field) -> Option<&Edit> {
        self.edits.iter().find(|(g, _)| *g == f).map(|(_, e)| e)
    }

    /// The boxes show the model (only the selected track's, with `track_only`).
    fn sync_edits(&self, track_only: bool) {
        let sel = self.list.selected;
        for (f, e) in &self.edits {
            if !track_only || f.per_track() {
                e.set_text(&self.m.text(*f, sel));
            }
        }
    }

    fn enter(&mut self, env: &Env, stage: Stage) {
        self.m.stage = stage;
        let setup = stage == Stage::Setup;
        for (_, e) in &self.edits {
            e.show(setup);
        }
        self.buttons = Buttons::new(
            &button_labels(stage, self.stopping()),
            default_button(stage),
        );
        self.focus = match stage {
            Stage::Setup => self.focus,
            Stage::Running => Focus::Button(0),
            Stage::Done => Focus::Button(1),
            Stage::Reading | Stage::Failed => Focus::Button(0),
        };
        if !setup {
            self.d.win.focus();
        }
        self.update(env);
    }

    /// Layout, the Rip button's state and a repaint.
    fn update(&mut self, env: &Env) {
        if self.m.stage == Stage::Setup {
            let (_, problem) = self.m.check(&self.available);
            self.buttons.disabled = vec![problem.is_some(), false];
        }
        if self.m.stage == Stage::Running && self.stopping() {
            self.buttons.disabled = vec![true];
        }
        self.layout(env);
    }

    fn layout(&mut self, env: &Env) {
        self.l = compute_layout(
            env.gfx,
            (self.d.w, self.d.h),
            self.d.scale,
            &self.m,
            &mut self.buttons,
            &mut self.list,
        );
        let s = self.d.scale;
        for (f, e) in &self.edits {
            if let Some((_, r)) = self.l.field(*f) {
                e.set_rect(controls::edit_child_rect(r, s));
            }
        }
        self.d.win.invalidate();
    }

    fn order(&self) -> Vec<Focus> {
        match self.m.stage {
            Stage::Setup => {
                let mut v = Vec::new();
                if self.l.release.w > 0 {
                    v.push(Focus::Release);
                }
                v.extend(
                    [
                        Field::AlbumArtist,
                        Field::Album,
                        Field::Year,
                        Field::Genre,
                        Field::Disc,
                    ]
                    .map(Focus::Field),
                );
                v.push(Focus::Table);
                v.extend([Field::Number, Field::Title, Field::Artist].map(Focus::Field));
                v.push(Focus::Format);
                v.push(Focus::Field(Field::Folder));
                v.push(Focus::Browse);
                v.push(Focus::Field(Field::Naming));
                v.extend((0..CHECKS).map(Focus::Check));
                v.push(Focus::Field(Field::Offset));
                v.push(Focus::Button(0));
                v.push(Focus::Button(1));
                v
            }
            Stage::Done => vec![Focus::Button(0), Focus::Button(1)],
            _ => vec![Focus::Button(0)],
        }
        .into_iter()
        .filter(|f| match f {
            Focus::Button(i) => !self.buttons.disabled.get(*i).copied().unwrap_or(false),
            _ => true,
        })
        .collect()
    }

    fn set_focus(&mut self, f: Focus) {
        self.focus = f;
        match f {
            Focus::Field(field) => {
                if let Some(e) = self.edit(field) {
                    e.focus();
                    e.select_all();
                }
            }
            _ => self.d.win.focus(),
        }
        self.d.win.invalidate();
    }

    fn next_focus(&mut self, back: bool) {
        self.cues = true;
        let order = self.order();
        if order.is_empty() {
            return;
        }
        let n = order.len();
        let cur = order.iter().position(|&f| f == self.focus);
        let next = match (cur, back) {
            (Some(c), false) => (c + 1) % n,
            (Some(c), true) => (c + n - 1) % n,
            (None, _) => 0,
        };
        self.set_focus(order[next]);
    }

    /// A press of button `i`.
    fn press(&mut self, env: &Env, i: usize, out: &mut Vec<Action>) {
        match (self.m.stage, i) {
            (Stage::Setup, 0) => self.start(out),
            (Stage::Running, 0) => {
                if let Some(r) = &self.run {
                    r.stop();
                }
                self.buttons = Buttons::new(&button_labels(Stage::Running, true), None);
                self.update(env);
            }
            (Stage::Done, 0) => {
                if let Some(d) = &self.dest {
                    out.push(Action::OpenFolder(d.clone()));
                }
            }
            _ => out.push(Action::Close),
        }
    }

    fn start(&mut self, out: &mut Vec<Action>) {
        if self.m.stage != Stage::Setup {
            return;
        }
        let (_, problem) = self.m.check(&self.available);
        if problem.is_none() {
            out.push(Action::RipStart(Box::new(self.m.choices.clone())));
        }
    }

    fn select_row(&mut self, i: usize) {
        if self.list.selected != Some(i) {
            self.list.select(i);
        }
        self.sync_edits(true);
        self.d.win.invalidate();
    }

    fn toggle_row(&mut self, env: &Env, i: usize) {
        if let Some(c) = self.m.checked.get_mut(i) {
            *c = !*c;
        }
        self.update(env);
    }

    fn pick_format(&mut self, env: &Env, i: usize) {
        let Some(&codec) = FORMATS.get(i) else {
            return;
        };
        if self.available.get(codec.index()).copied().unwrap_or(false) {
            self.m.choices.codec = codec;
            self.m.choices.quality = codec.valid_quality(self.m.choices.quality);
            self.update(env);
        }
    }

    fn step_format(&mut self, env: &Env, forward: bool) {
        let cur = FORMATS
            .iter()
            .position(|c| *c == self.m.choices.codec)
            .unwrap_or(0) as isize;
        let mut i = cur;
        loop {
            i += if forward { 1 } else { -1 };
            if i < 0 || i >= FORMATS.len() as isize {
                return;
            }
            if self.available[FORMATS[i as usize].index()] {
                self.pick_format(env, i as usize);
                return;
            }
        }
    }

    fn hit(&self, x: i32, y: i32) -> Option<Hit> {
        if self.m.stage != Stage::Setup {
            return None;
        }
        if self.l.release.w > 0 && self.l.release.contains(x, y) {
            return Some(Hit::Release);
        }
        if self.l.browse.contains(x, y) {
            return Some(Hit::Browse);
        }
        if let Some(i) = self.l.formats.iter().position(|r| r.contains(x, y)) {
            return Some(Hit::Format(i));
        }
        if let Some(i) = self.l.checks.iter().position(|r| r.contains(x, y)) {
            return Some(Hit::Check(i));
        }
        let row = self.list.row_at(x, y)?;
        let (bx, bw) = table_columns(self.list.rows_rect(), self.d.scale, true)[0];
        (x >= bx && x < bx + bw).then_some(Hit::Box(row))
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
            Event::Command { id, code, .. } => {
                let f = Field::from_id(id)?;
                if code == EN_CHANGE {
                    if let Some(e) = self.edit(f) {
                        let text = e.text();
                        self.m.set_text(f, self.list.selected, &text);
                    }
                    self.update(env);
                } else if code == EN_SETFOCUS {
                    self.focus = Focus::Field(f);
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
                    self.start(out);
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
                    VK_SPACE if self.focus == Focus::Table => {
                        if let Some(i) = self.list.selected {
                            self.toggle_row(env, i);
                        }
                    }
                    VK_SPACE | VK_RETURN => match self.focus {
                        Focus::Button(i) => self.press(env, i, out),
                        Focus::Browse => out.push(Action::RipBrowse),
                        Focus::Release => out.push(Action::CdReleases),
                        Focus::Check(i) if vk == VK_SPACE => {
                            toggle_check(&mut self.m.choices, i);
                            self.update(env);
                        }
                        _ if vk == VK_RETURN => self.start(out),
                        _ => {}
                    },
                    VK_LEFT | VK_RIGHT if self.focus == Focus::Format => {
                        self.cues = true;
                        self.step_format(env, vk == VK_RIGHT);
                    }
                    _ if self.focus == Focus::Table => {
                        self.cues = true;
                        if self.list.key(vk) {
                            if let Some(i) = self.list.selected {
                                self.select_row(i);
                            }
                        }
                        self.d.win.invalidate();
                    }
                    _ => {}
                }
                Some(0)
            }
            Event::Wheel { delta, .. } => {
                self.list.wheel(delta, WHEEL_LINES);
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                let h = self.hit(x, y);
                let mut changed = self.buttons.hover_at(x, y) || h != self.hover;
                changed |= self.list.mouse_move(x, y);
                self.hover = h;
                if changed {
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseLeave => {
                self.buttons.hover = None;
                self.hover = None;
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
                    self.buttons.pressed = Some(i);
                    self.buttons.hover = Some(i);
                    self.d.win.set_capture();
                    self.set_focus(Focus::Button(i));
                    return Some(0);
                }
                match self.hit(x, y) {
                    Some(h @ (Hit::Release | Hit::Browse)) => {
                        self.pressed = Some(h);
                        self.d.win.set_capture();
                        self.set_focus(if h == Hit::Release {
                            Focus::Release
                        } else {
                            Focus::Browse
                        });
                    }
                    Some(Hit::Format(i)) => {
                        self.pick_format(env, i);
                        self.set_focus(Focus::Format);
                    }
                    Some(Hit::Check(i)) => {
                        toggle_check(&mut self.m.choices, i);
                        self.set_focus(Focus::Check(i));
                        self.update(env);
                    }
                    Some(Hit::Box(i)) => {
                        self.select_row(i);
                        self.toggle_row(env, i);
                        self.set_focus(Focus::Table);
                    }
                    None if self.m.stage == Stage::Setup => match self.list.mouse_down(x, y) {
                        Press::Row(i) => {
                            self.select_row(i);
                            if double {
                                self.toggle_row(env, i);
                            }
                            self.set_focus(Focus::Table);
                        }
                        Press::Thumb => self.d.win.set_capture(),
                        Press::Track | Press::Empty => self.set_focus(Focus::Table),
                        Press::Outside => {}
                    },
                    None => {
                        if self.list.mouse_down(x, y) == Press::Thumb {
                            self.d.win.set_capture();
                        }
                        self.list.selected = None;
                    }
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
                if let Some(h) = self.pressed.take() {
                    if self.hit(x, y) == Some(h) {
                        out.push(if h == Hit::Release {
                            Action::CdReleases
                        } else {
                            Action::RipBrowse
                        });
                    }
                } else if let Some(i) = self.buttons.release(x, y) {
                    self.press(env, i, out);
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::CaptureLost => {
                self.buttons.pressed = None;
                self.pressed = None;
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
        let window_focus = self.cues && self.d.win.has_focus();
        let (preview, problem) = if self.m.stage == Stage::Setup {
            self.m.check(&self.available)
        } else {
            (String::new(), None)
        };
        let p = Paint {
            l: &self.l,
            m: &self.m,
            list: &self.list,
            available: &self.available,
            preview: &preview,
            problem,
            hover: self.hover,
            pressed: self.pressed,
            buttons: &self.buttons,
            focus: if window_focus || matches!(self.focus, Focus::Field(_) | Focus::Table) {
                Some(self.focus)
            } else {
                None
            },
            texts: false,
            stopping: self.stopping(),
            size: (self.d.w, self.d.h),
            scale: self.d.scale,
        };
        self.d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

/// Snapshot mode (`--dialog rip[:reading|failed|running|done|errors|blank]`):
/// the window for the demo disc (a mock drive) with the canned MusicBrainz
/// answer, at its default size.
pub fn demo_snapshot(gfx: &Gfx, t: &Tokens, scale: f32, page: &str) -> SysResult<BitmapTarget> {
    let m = demo_model(page);
    let (w, h) = (px(SIZE.0, scale), px(SIZE.1, scale));
    let mut buttons = Buttons::new(&button_labels(m.stage, false), default_button(m.stage));
    let mut list = LineList::new(None);
    let available = [true; 10];
    let (preview, problem) = if m.stage == Stage::Setup {
        m.check(&available)
    } else {
        (String::new(), None)
    };
    if m.stage == Stage::Setup {
        buttons.disabled = vec![problem.is_some(), false];
    }
    let l = compute_layout(gfx, (w, h), scale, &m, &mut buttons, &mut list);
    if m.stage == Stage::Setup {
        list.select(1);
    }
    let focus = match m.stage {
        Stage::Setup => Focus::Table,
        Stage::Done => Focus::Button(1),
        _ => Focus::Button(0),
    };
    let p = Paint {
        l: &l,
        m: &m,
        list: &list,
        available: &available,
        preview: &preview,
        problem,
        hover: None,
        pressed: None,
        buttons: &buttons,
        focus: Some(focus),
        texts: true,
        stopping: false,
        size: (w, h),
        scale,
    };
    let target = gfx.bitmap_target(w as u32, h as u32)?;
    target.draw(gfx, |c| paint(c, t, &p))?;
    Ok(target)
}

/// The demo disc's window in state `page` (snapshots and tests).
pub fn demo_model(page: &str) -> RipModel {
    use crate::cd::drive::{MockDisc, MockDrive};
    let drive = MockDrive::new('D', Some(MockDisc::demo()));
    let choices = RipChoices {
        codec: Codec::Flac,
        quality: 5,
        folder: r"D:\Music".into(),
        naming: crate::library::naming::DEFAULT_TEMPLATE.into(),
        secure: true,
        c2: false,
        accuraterip: true,
        write_log: true,
        offset: 6,
        passes: 2,
        max_rereads: 10,
    };
    let mut m = RipModel::new('D', choices);
    if page == "reading" {
        return m;
    }
    if page == "failed" {
        m.set_disc(Err(crate::cd::drive::CdError::NoDisc), Ok(Vec::new()));
        return m;
    }
    let session = Session::read(Box::new(drive)).map(Arc::new);
    let releases = match &session {
        Ok(s) if page != "blank" => crate::tags::musicbrainz::parse_disc(
            &crate::cd::meta::demo_disc_json(&s.disc_id),
            &s.disc_id,
            s.toc.audio_count(),
        )
        .map_err(|e| e.to_string()),
        _ => Ok(Vec::new()),
    };
    m.set_disc(session, releases);
    if page == "blank" {
        m.meta = DiscMeta::blank(
            &m.session
                .as_ref()
                .map(|s| s.toc.clone())
                .unwrap_or_default(),
        );
        m.lookup_error = Some(crate::net::http::NetError::Timeout.to_string());
        m.choices.folder.clear();
        return m;
    }
    let pressings = {
        let toc = m
            .session
            .as_ref()
            .map(|s| s.toc.clone())
            .unwrap_or_default();
        let p = crate::cd::accuraterip::ArPressing {
            ids: crate::cd::accuraterip::ids(&toc),
            tracks: Vec::new(),
        };
        ArLookup::Found(vec![p.clone(), p])
    };
    let result = |n: u8, ar: ArStatus| {
        let title = m.meta.title_of(n);
        TrackResult {
            number: n,
            title: title.clone(),
            path: Some(PathBuf::from(format!(
                r"D:\Music\Northern Static\Low Tide Radio\{n:02} {title}.flac"
            ))),
            error: None,
            warning: None,
            stats: Default::default(),
            ar_v1: 0,
            ar_v2: 0,
            ar,
        }
    };
    match page {
        "running" => {
            m.stage = Stage::Running;
            m.rows = vec![
                RowState::Done(Box::new(result(
                    1,
                    ArStatus::Accurate {
                        confidence: 12,
                        version: 2,
                    },
                ))),
                RowState::Reading(0.42),
                RowState::Waiting,
            ];
            m.lookup = Some(pressings.clone());
        }
        "done" => {
            m.stage = Stage::Done;
            m.rows = (1..=3)
                .map(|n| {
                    RowState::Done(Box::new(result(
                        n,
                        ArStatus::Accurate {
                            confidence: 14 - u32::from(n),
                            version: 2,
                        },
                    )))
                })
                .collect();
            m.lookup = Some(pressings.clone());
            m.outcome = Some(RipOutcome {
                results: Vec::new(),
                lookup: ArLookup::NotFound,
                log: Some(PathBuf::from(
                    r"D:\Music\Northern Static\Low Tide Radio\Low Tide Radio.log",
                )),
                log_error: None,
                cancelled: false,
            });
        }
        "errors" => {
            m.stage = Stage::Done;
            // What Windows says in the user's language (system messages).
            let tr = crate::i18n::lang() == crate::i18n::Lang::Tr;
            let (not_ready, denied) = if tr {
                ("aygıt hazır değil", "erişim engellendi")
            } else {
                ("the device is not ready", "access denied")
            };
            let mut second = result(2, ArStatus::Mismatch { total: 9 });
            second.stats.rereads = 14;
            second.stats.suspicious = vec![1_215, 1_230];
            let mut third = result(3, ArStatus::Unknown);
            third.path = None;
            third.error = Some(
                crate::cd::drive::CdError::Read {
                    lba: 2_351,
                    message: not_ready.into(),
                }
                .to_string(),
            );
            m.rows = vec![
                RowState::Done(Box::new(result(
                    1,
                    ArStatus::Accurate {
                        confidence: 12,
                        version: 1,
                    },
                ))),
                RowState::Done(Box::new(second)),
                RowState::Done(Box::new(third)),
            ];
            m.lookup = Some(pressings.clone());
            m.outcome = Some(RipOutcome {
                results: Vec::new(),
                lookup: ArLookup::NotFound,
                log: None,
                log_error: Some(denied.into()),
                cancelled: false,
            });
        }
        _ => {}
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Lang;

    #[test]
    fn the_demo_disc_is_named_from_its_first_release() {
        let m = demo_model("setup");
        assert_eq!(m.stage, Stage::Setup);
        assert_eq!(m.releases.len(), 2);
        assert_eq!(m.release, Some(0));
        assert_eq!(m.meta.album, "Low Tide Radio");
        assert_eq!(m.text(Field::Title, Some(1)), "Undertow");
        assert_eq!(m.text(Field::Disc, None), "1");
        assert_eq!(m.text(Field::Offset, None), "+6");
        let (preview, problem) = m.check(&[true; 10]);
        assert_eq!(problem, None);
        assert_eq!(
            preview,
            r"Northern Static\Low Tide Radio\01 Harbour Lights.flac"
        );
        assert!(source_text(&m).starts_with("Names from MusicBrainz: Low Tide Radio"));
        let blank = demo_model("blank");
        assert_eq!(blank.meta.source, MetaSource::None);
        assert_eq!(blank.meta.title_of(2), "Track 02");
        assert_eq!(
            blank.check(&[true; 10]).1,
            Some(t!("dialog.rip.need_folder"))
        );
        assert_eq!(demo_model("failed").stage, Stage::Failed);
    }

    #[test]
    fn edits_reach_the_tags_and_the_checks_block_rip() {
        let mut m = demo_model("setup");
        m.set_text(Field::Title, Some(0), "Harbour Lights (Live)");
        m.set_text(Field::Number, Some(0), "7");
        m.set_text(Field::Disc, None, "2/3");
        m.set_text(Field::Year, None, " 2020 ");
        let (plan, rows) = m.plan().unwrap();
        assert_eq!(rows, [0, 1, 2]);
        let first = &plan.tracks[0];
        // The disc's track 1 is read; the tags say 7.
        assert_eq!(first.number, 1);
        assert_eq!(first.info.track_no, 7);
        assert_eq!(first.info.title, "Harbour Lights (Live)");
        assert_eq!((first.info.disc_no, first.info.disc_total), (2, 3));
        assert_eq!(first.info.date, "2020");
        assert_eq!(plan.read.offset, 6);
        m.set_text(Field::Offset, None, "+4000");
        assert_eq!(m.check(&[true; 10]).1, Some(t!("dialog.rip.bad_offset")));
        m.set_text(Field::Offset, None, "\u{2212}30");
        assert_eq!(m.choices.offset, -30);
        m.checked = vec![false; 3];
        assert_eq!(m.check(&[true; 10]).1, Some(t!("dialog.rip.need_tracks")));
        m.checked[2] = true;
        m.choices.folder = "relative".into();
        assert_eq!(
            m.check(&[true; 10]).1,
            Some(t!("dialog.rip.need_full_folder"))
        );
        m.choices.folder = r"C:\Rips".into();
        assert_eq!(m.check(&[false; 10]).1, Some(t!("dialog.rip.unavailable")));
        let (plan, rows) = m.plan().unwrap();
        assert_eq!(rows, [2]);
        assert_eq!(plan.tracks.len(), 1);
        // The CD-Text names instead of a release.
        m.choose_release(None);
        assert_eq!(m.meta.source, MetaSource::CdText);
    }

    #[test]
    fn status_texts_say_what_happened() {
        let m = demo_model("errors");
        let texts: Vec<String> = m.rows.iter().map(|r| status_text(r).0).collect();
        assert_eq!(texts[0], "Accurately ripped (confidence 12)");
        assert_eq!(
            texts[1],
            "Not matched by AccurateRip (9 results) \u{00B7} 2 suspicious positions"
        );
        assert!(texts[2].starts_with("Failed: sector 2351"), "{}", texts[2]);
        assert_eq!(m.tally(), (2, 1, 3));
        assert_eq!(parse_offset(" +667 "), Some(667));
        assert_eq!(parse_offset("x"), None);
        // Turkish has its own words for the verdicts.
        for key in ["dialog.rip.st_accurate", "dialog.rip.st_mismatch"] {
            let tr = crate::i18n::text_in(Lang::Tr, key);
            assert_ne!(tr, crate::i18n::text_in(Lang::En, key));
            assert!(tr.contains('{'), "{key}: {tr}");
        }
    }
}

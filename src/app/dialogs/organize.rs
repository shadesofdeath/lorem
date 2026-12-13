//! Organize files window (Faz 22; playlist context menu › Organize files…,
//! Library › Organize library files…): moves, copies or renames the tracks'
//! files into folders named from their tags with a pattern
//! (`%album artist%\%album%\…`). The preview is planned again on a thread
//! whenever a choice changes and lists every file: where it goes, or why it
//! stays. The run happens in the window with a progress bar; afterwards Undo
//! puts everything back while the window is open (closing it keeps the
//! result). The library, the open playlists and the play queue follow the
//! files (`gui.rs` applies [`Finished`]).

use super::{style_edit, Action, Buttons, DialogWin, Env};
use crate::app::organizer::{Planner, Run, RunEvent};
use crate::geom::{px, Rect};
use crate::library::organize::{
    self, ExecOptions, Existing, Failure, IoFailure, Left, Mode, Note, Op, Options, Outcome, Plan,
    Report, Skip, UndoProblem, UndoReport, Unplaced,
};
use crate::library::track::TrackInfo;
use crate::sys::d2d::{Align, BitmapTarget, Canvas, Gfx};
use crate::sys::edit::Edit;
use crate::sys::window::{self, Event, MouseButton, Poster, WindowId};
use crate::sys::SysResult;
use crate::ui::draw::{Ctx, W_REGULAR, W_SEMIBOLD};
use crate::ui::fmt::format_size;
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, ButtonLook, CheckLook, BUTTON_H, CHECK_BOX, EDIT_H};
use crate::ui::widgets::linelist::{LineList, Press};
use crate::{t, tn};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::Arc;

const PAD: i32 = 12;
const LABEL_W: i32 = 96;
/// Client size at 96 DPI, and the smallest one.
const SIZE: (i32, i32) = (760, 560);
const MIN: (i32, i32) = (620, 470);
const ROW_GAP: i32 = 6;
const SEG_MIN_W: i32 = 72;
const SEG_GAP: i32 = 4;
const LINE_H: i32 = 18;
const CHECK_H: i32 = 22;
const CHECK_GAP: i32 = 18;
const BAR_H: i32 = 14;
const FOLDER_ID: u16 = 280;
const TEMPLATE_ID: u16 = 281;
const FOLDER_MAX: usize = 1024;
const TEMPLATE_MAX: usize = 512;
const EN_CHANGE: u16 = 0x0300;
const EN_SETFOCUS: u16 = 0x0100;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_LEFT: u32 = 0x25;
const VK_RIGHT: u32 = 0x27;

const MODE_ROW: usize = 0;
const EXISTING_ROW: usize = 1;
const ROWS: usize = 2;
/// Side files, folder files, remove emptied folders.
const CHECKS: usize = 3;
/// `hover` of the Browse button and of the check boxes.
const BROWSE: usize = ROWS;
const CHECK: usize = ROWS + 1;

/// The modes in the window's order.
pub const MODES: [Mode; 3] = [Mode::Move, Mode::Copy, Mode::Rename];
/// The existing-file policies in the window's order.
pub const EXISTING: [Existing; 3] = [Existing::Skip, Existing::Overwrite, Existing::KeepBoth];

/// The window's choices (`state.toml` `[organizer]`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub mode: Mode,
    /// The folder the files go into (Move, Copy).
    pub folder: String,
    pub template: String,
    pub existing: Existing,
    pub side_files: bool,
    pub folder_files: bool,
    /// Move: remove the folders the run empties.
    pub remove_empty: bool,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            mode: Mode::Move,
            folder: String::new(),
            template: crate::library::naming::DEFAULT_TEMPLATE.to_string(),
            existing: Existing::Skip,
            side_files: true,
            folder_files: true,
            remove_empty: true,
        }
    }
}

impl Settings {
    /// The planner's options.
    pub fn options(&self) -> Options {
        Options {
            mode: self.mode,
            root: PathBuf::from(self.folder.trim()),
            template: self.template.clone(),
            existing: self.existing,
            side_files: self.side_files,
            folder_files: self.folder_files,
        }
    }

    fn check(&self, i: usize) -> bool {
        match i {
            0 => self.side_files,
            1 => self.folder_files,
            _ => self.remove_empty,
        }
    }

    fn toggle(&mut self, i: usize) {
        match i {
            0 => self.side_files = !self.side_files,
            1 => self.folder_files = !self.folder_files,
            _ => self.remove_empty = !self.remove_empty,
        }
    }
}

/// `state.toml` spelling of a mode.
pub fn mode_key(m: Mode) -> &'static str {
    match m {
        Mode::Move => "move",
        Mode::Copy => "copy",
        Mode::Rename => "rename",
    }
}

pub fn parse_mode(s: &str) -> Option<Mode> {
    MODES.into_iter().find(|m| mode_key(*m) == s)
}

/// `state.toml` spelling of an existing-file policy.
pub fn existing_key(e: Existing) -> &'static str {
    match e {
        Existing::Skip => "skip",
        Existing::Overwrite => "overwrite",
        Existing::KeepBoth => "keep_both",
    }
}

pub fn parse_existing(s: &str) -> Option<Existing> {
    EXISTING.into_iter().find(|e| existing_key(*e) == s)
}

fn mode_label(m: Mode) -> &'static str {
    match m {
        Mode::Move => t!("dialog.organize.move"),
        Mode::Copy => t!("dialog.organize.copy"),
        Mode::Rename => t!("dialog.organize.rename"),
    }
}

fn existing_label(e: Existing) -> &'static str {
    match e {
        Existing::Skip => t!("dialog.organize.skip"),
        Existing::Overwrite => t!("dialog.organize.overwrite"),
        Existing::KeepBoth => t!("dialog.organize.keep_both"),
    }
}

fn check_label(i: usize) -> &'static str {
    match i {
        0 => t!("dialog.organize.side_files"),
        1 => t!("dialog.organize.folder_files"),
        _ => t!("dialog.organize.remove_empty"),
    }
}

/// Why a file stays where it is.
pub fn skip_text(s: Skip) -> &'static str {
    match s {
        Skip::InPlace => t!("dialog.organize.in_place_why"),
        Skip::Exists => t!("dialog.organize.exists_why"),
        Skip::TooLong => t!("dialog.organize.too_long_why"),
        Skip::Blocked => t!("dialog.organize.blocked_why"),
        Skip::SheetStays => t!("dialog.organize.sheet_stays_why"),
        Skip::OwnerStays => t!("dialog.organize.owner_stays_why"),
    }
}

/// What to know about a file that goes.
pub fn note_text(n: Note) -> &'static str {
    match n {
        Note::Numbered => t!("dialog.organize.numbered"),
        Note::KeptBoth => t!("dialog.organize.kept_both"),
        Note::Overwrites => t!("dialog.organize.overwrites"),
        Note::CaseOnly => t!("dialog.organize.case_only"),
    }
}

pub fn unplaced_text(u: Unplaced) -> &'static str {
    match u {
        Unplaced::NotAFile => t!("dialog.organize.not_a_file"),
        Unplaced::Missing => t!("dialog.organize.missing"),
        Unplaced::EmptyName => t!("dialog.organize.empty_name"),
    }
}

pub fn left_text(l: Left) -> &'static str {
    match l {
        Left::SheetSplit => t!("dialog.organize.sheet_split"),
        Left::FolderSplit => t!("dialog.organize.folder_split"),
    }
}

/// A failed file system call: what failed, and why when Windows says
/// something common (in use, access denied, disk full).
pub fn io_text(e: &IoFailure) -> String {
    use organize::Action as A;
    let what = match e.action {
        A::CreateFolder => t!("dialog.organize.io_create_folder"),
        A::Rename => t!("dialog.organize.io_rename"),
        A::Read => t!("dialog.organize.io_read"),
        A::Write => t!("dialog.organize.io_write"),
        A::Delete => t!("dialog.organize.io_delete"),
        A::Journal => t!("dialog.organize.io_journal"),
    };
    match e.code {
        Some(32) | Some(33) => t!("dialog.organize.in_use", what = what),
        Some(5) => t!("dialog.organize.access_denied", what = what),
        Some(112) | Some(39) => t!("dialog.organize.disk_full", what = what),
        _ => what.to_string(),
    }
}

pub fn failure_text(f: &Failure) -> String {
    match f {
        Failure::SourceMissing => t!("dialog.organize.source_missing").to_string(),
        Failure::Occupied => t!("dialog.organize.occupied").to_string(),
        Failure::SizeMismatch => t!("dialog.organize.size_mismatch").to_string(),
        Failure::OwnerFailed => t!("dialog.organize.owner_failed").to_string(),
        Failure::Cancelled => t!("dialog.organize.cancelled").to_string(),
        Failure::Io(e) => io_text(e),
    }
}

pub fn undo_problem_text(p: &UndoProblem) -> String {
    match p {
        UndoProblem::Missing => t!("dialog.organize.undo_missing").to_string(),
        UndoProblem::Occupied => t!("dialog.organize.undo_occupied").to_string(),
        UndoProblem::Changed => t!("dialog.organize.undo_changed").to_string(),
        UndoProblem::BackupMissing => t!("dialog.organize.undo_backup_missing").to_string(),
        UndoProblem::Io(e) => io_text(e),
    }
}

fn shown(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// Where a file goes, as the preview shows it: below the folder (Move, Copy)
/// or its new name (Rename).
fn shown_to(plan: &Plan, op: &Op) -> String {
    match plan.mode {
        Mode::Rename => op
            .to
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| shown(&op.to)),
        _ => shown(op.to.strip_prefix(&plan.root).unwrap_or(&op.to)),
    }
}

/// The preview's rows: the files that go (new place; old place, or what to
/// know first), then those that stay and why. Files already in place are only
/// counted ([`summary`]).
pub fn plan_rows(plan: &Plan, tracks: &[TrackInfo]) -> Vec<(String, String)> {
    let mut rows = Vec::with_capacity(plan.ops.len());
    for op in plan.ops.iter().filter(|o| o.ready()) {
        let from = shown(&op.from);
        let second = match op.notes.first() {
            Some(n) => format!("{} \u{00B7} {from}", note_text(*n)),
            None => from,
        };
        rows.push((shown_to(plan, op), second));
    }
    for op in &plan.ops {
        if let Some(s) = op.skip.filter(|s| *s != Skip::InPlace) {
            rows.push((shown(&op.from), skip_text(s).to_string()));
        }
    }
    for (i, u) in &plan.unplaced {
        if let Some(t) = tracks.get(*i) {
            let name = if t.is_stream() || t.path.is_empty() {
                super::convert::track_name(t)
            } else {
                t.path.clone()
            };
            rows.push((name, unplaced_text(*u).to_string()));
        }
    }
    for (p, l) in &plan.left {
        rows.push((shown(p), left_text(*l).to_string()));
    }
    rows
}

/// Files of the plan that stay (not counting those already in place).
fn staying(plan: &Plan) -> usize {
    plan.ops
        .iter()
        .filter(|o| o.skip.is_some_and(|s| s != Skip::InPlace))
        .count()
        + plan.unplaced.len()
        + plan.left.len()
}

fn in_place(plan: &Plan) -> usize {
    plan.ops
        .iter()
        .filter(|o| o.skip == Some(Skip::InPlace))
        .count()
}

/// `12 files will move (412.5 MB) · 2 stay · 30 already in place`.
pub fn summary(plan: &Plan) -> String {
    let n = plan.ready();
    let size = format_size(plan.bytes());
    let mut s = match plan.mode {
        Mode::Move => tn!("dialog.organize.will_move", n, size = size),
        Mode::Copy => tn!("dialog.organize.will_copy", n, size = size),
        Mode::Rename => tn!("dialog.organize.will_rename", n),
    };
    let stay = staying(plan);
    if stay > 0 {
        s.push_str(" \u{00B7} ");
        s.push_str(&tn!("dialog.organize.stay", stay));
    }
    let placed = in_place(plan);
    if placed > 0 {
        s.push_str(" \u{00B7} ");
        s.push_str(&tn!("dialog.organize.in_place", placed));
    }
    s
}

/// What went wrong in a run: failed files, then files waiting under a
/// temporary name.
pub fn report_rows(plan: &Plan, report: &Report) -> Vec<(String, String)> {
    let mut rows: Vec<(String, String)> = report
        .failures()
        .into_iter()
        .filter(|(_, f)| *f != Failure::Cancelled)
        .filter_map(|(i, f)| Some((shown(&plan.ops.get(i)?.from), failure_text(&f))))
        .collect();
    rows.extend(
        report
            .stranded
            .iter()
            .map(|(from, _)| (shown(from), t!("dialog.organize.stranded").to_string())),
    );
    rows
}

/// `5 files moved · 1 failed · 2 not moved · 3 empty folders removed`.
pub fn report_counts(mode: Mode, report: &Report) -> String {
    let done = report.done();
    let mut s = match mode {
        Mode::Move => tn!("dialog.organize.done_move", done),
        Mode::Copy => tn!("dialog.organize.done_copy", done),
        Mode::Rename => tn!("dialog.organize.done_rename", done),
    };
    let failed = report
        .failures()
        .iter()
        .filter(|(_, f)| *f != Failure::Cancelled)
        .count();
    if failed > 0 {
        s.push_str(" \u{00B7} ");
        s.push_str(&tn!("dialog.organize.failed", failed));
    }
    let not_run = report
        .outcomes
        .iter()
        .filter(|o| matches!(o, Outcome::NotRun | Outcome::Failed(Failure::Cancelled)))
        .count();
    if not_run > 0 {
        s.push_str(" \u{00B7} ");
        s.push_str(&tn!("dialog.organize.not_run", not_run));
    }
    let removed = report.removed_folders.len();
    if removed > 0 {
        s.push_str(" \u{00B7} ");
        s.push_str(&tn!("dialog.organize.folders_removed", removed));
    }
    s
}

pub fn undo_rows(undo: &UndoReport) -> Vec<(String, String)> {
    undo.problems
        .iter()
        .map(|(p, why)| (shown(p), undo_problem_text(why)))
        .collect()
}

pub fn undo_counts(undo: &UndoReport) -> String {
    let mut s = tn!("dialog.organize.restored", undo.restored);
    if !undo.problems.is_empty() {
        s.push_str(" \u{00B7} ");
        s.push_str(&tn!("dialog.organize.not_restored", undo.problems.len()));
    }
    s
}

/// Why the choices cannot be planned (before planning).
fn check(settings: &Settings, tracks: usize) -> Option<&'static str> {
    if tracks == 0 {
        return Some(t!("dialog.organize.no_tracks"));
    }
    if settings.mode != Mode::Rename {
        let folder = settings.folder.trim();
        if folder.is_empty() {
            return Some(t!("dialog.organize.need_folder"));
        }
        if !Path::new(folder).is_absolute() {
            return Some(t!("dialog.organize.need_full_folder"));
        }
    }
    if settings.template.trim().is_empty() {
        return Some(t!("dialog.organize.need_pattern"));
    }
    None
}

/// What the window asks the application to do once a run or an undo ended.
#[derive(Debug)]
pub enum Finished {
    /// The files are where they go (or as far as the run got): the library's
    /// renames (in order), the files that moved and the run's undo journal.
    Ran {
        mode: Mode,
        root: PathBuf,
        steps: Vec<(String, String)>,
        moved: Vec<(String, String)>,
        journal: Option<PathBuf>,
    },
    /// Undo finished.
    Undone {
        steps: Vec<(String, String)>,
        moved: Vec<(String, String)>,
    },
    /// Nothing changed (the library may watch its folders again).
    Nothing,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Stage {
    Setup,
    Running,
    Done,
    Undoing,
    Undone,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Row(usize),
    Folder,
    Browse,
    Template,
    Check(usize),
    List,
    Button(usize),
}

#[derive(Clone, Debug, Default)]
struct Layout {
    header: Rect,
    labels: [Rect; ROWS],
    rows: [Vec<Rect>; ROWS],
    folder_label: Rect,
    folder: Rect,
    browse: Rect,
    template_label: Rect,
    template: Rect,
    hint: Rect,
    /// The check boxes' clickable rectangles (box and label).
    checks: [Rect; CHECKS],
    /// Running and after: the progress bar and the counts under it.
    bar: Rect,
    counts: Rect,
    list: Rect,
    status: Rect,
}

fn setup_labels(mode: Mode) -> [&'static str; 2] {
    let go = match mode {
        Mode::Move => t!("dialog.organize.start_move"),
        Mode::Copy => t!("dialog.organize.start_copy"),
        Mode::Rename => t!("dialog.organize.start_rename"),
    };
    [go, t!("common.cancel")]
}

pub struct OrganizeDialog {
    pub d: DialogWin,
    tracks: Arc<Vec<TrackInfo>>,
    settings: Settings,
    journal_dir: PathBuf,
    /// Library folders: never removed when emptied.
    keep: Vec<PathBuf>,
    folder: Option<Edit>,
    template: Option<Edit>,
    buttons: Buttons,
    list: LineList,
    focus: Focus,
    /// Focus rectangles appear once the keyboard is used (as in Windows).
    cues: bool,
    /// (row, entry) under the pointer; Browse is (`BROWSE`, 0), check box `k`
    /// is (`CHECK`, k).
    hover: Option<(usize, usize)>,
    browse_pressed: bool,
    check_pressed: Option<usize>,
    stage: Stage,
    planner: Option<Planner>,
    seq: u64,
    /// The newest plan.
    plan: Option<Plan>,
    /// The plan answers the newest choices.
    planned: bool,
    /// Why the choices cannot be planned.
    problem: Option<&'static str>,
    rows: Vec<(String, String)>,
    run: Option<Run>,
    waiting: bool,
    /// (files done, files, bytes done, bytes) of the run.
    progress: (usize, usize, u64, u64),
    report: Option<Report>,
    undo: Option<UndoReport>,
    /// The undo journal could not be started (nothing was moved).
    journal_error: bool,
    close_after: bool,
    poster: Option<Poster>,
    l: Layout,
}

impl OrganizeDialog {
    /// The window for `tracks`, starting from `settings` (an empty folder takes
    /// the first library folder); plans and runs post to `poster`, which hands
    /// them back with [`Self::poll`].
    pub fn open(
        owner: WindowId,
        env: &Env,
        tracks: Vec<TrackInfo>,
        settings: Settings,
        journal_dir: PathBuf,
        library_folders: &[String],
        poster: Option<Poster>,
    ) -> Option<OrganizeDialog> {
        let n = tracks.len();
        let d = DialogWin::create(owner, &title(n), SIZE, MIN, true, env.t)?;
        let mut settings = settings;
        if settings.folder.trim().is_empty() {
            if let Some(f) = library_folders.first() {
                settings.folder = f.clone();
            }
        }
        let tracks = Arc::new(tracks);
        let planner = Planner::start(tracks.clone(), poster);
        let mut dlg = OrganizeDialog::new(d, tracks, settings, journal_dir, poster);
        dlg.keep = library_folders.iter().map(PathBuf::from).collect();
        dlg.planner = Some(planner);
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
                        e.set_cue(t!("dialog.organize.folder_cue"));
                        dlg.folder = Some(e);
                    } else {
                        e.set_text(&dlg.settings.template);
                        dlg.template = Some(e);
                    }
                }
                Err(e) => crate::log_error!("organize box: {e}"),
            }
        }
        dlg.show_boxes();
        dlg.update();
        dlg.d.win.show(window::Show::Normal);
        dlg.d.win.focus();
        Some(dlg)
    }

    fn new(
        d: DialogWin,
        tracks: Arc<Vec<TrackInfo>>,
        settings: Settings,
        journal_dir: PathBuf,
        poster: Option<Poster>,
    ) -> OrganizeDialog {
        OrganizeDialog {
            d,
            tracks,
            buttons: Buttons::new(&setup_labels(settings.mode), Some(0)),
            settings,
            journal_dir,
            keep: Vec::new(),
            folder: None,
            template: None,
            list: LineList::new(Some(0.5)),
            focus: Focus::Row(MODE_ROW),
            cues: false,
            hover: None,
            browse_pressed: false,
            check_pressed: None,
            stage: Stage::Setup,
            planner: None,
            seq: 0,
            plan: None,
            planned: false,
            problem: None,
            rows: Vec::new(),
            run: None,
            waiting: false,
            progress: (0, 0, 0, 0),
            report: None,
            undo: None,
            journal_error: false,
            close_after: false,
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

    /// Moving files or putting them back.
    pub fn busy(&self) -> bool {
        matches!(self.stage, Stage::Running | Stage::Undoing)
    }

    pub fn activate(&self) {
        self.d.win.bring_to_front();
        self.d.win.focus();
    }

    /// Closing was asked while busy: the run stops and the window closes once
    /// its result is applied.
    pub fn wants_close(&self) -> bool {
        self.close_after && !self.busy()
    }

    /// The run's undo journal while the window could still undo it: closing
    /// keeps the result (`organize::settle`).
    pub fn journal(&self) -> Option<PathBuf> {
        let j = &self.report.as_ref()?.journal;
        (!j.as_os_str().is_empty() && matches!(self.stage, Stage::Done | Stage::Undone))
            .then(|| j.clone())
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

    /// The interface language changed (§18).
    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(&title(self.tracks.len()));
        if let Some(e) = &self.folder {
            e.set_cue(t!("dialog.organize.folder_cue"));
        }
        self.buttons.labels = self.button_labels();
        self.rebuild_rows();
        self.layout(env);
        self.d.win.invalidate();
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
        let stopping = self.run.as_ref().is_some_and(Run::stopping);
        match self.stage {
            Stage::Setup => setup_labels(self.settings.mode).to_vec(),
            Stage::Running | Stage::Undoing if stopping => vec![t!("dialog.organize.stopping")],
            Stage::Running | Stage::Undoing => vec![t!("dialog.organize.stop")],
            Stage::Done => vec![t!("dialog.organize.undo"), t!("dialog.organize.close")],
            Stage::Undone => vec![t!("dialog.organize.close")],
        }
    }

    fn layout(&mut self, env: &Env) {
        self.l = compute_layout(
            env.gfx,
            (self.d.w, self.d.h),
            self.d.scale,
            self.stage,
            &mut self.buttons,
        );
        self.list.set_rect(self.l.list, self.d.scale);
        let s = self.d.scale;
        if let Some(e) = &self.folder {
            e.set_rect(controls::edit_child_rect(self.l.folder, s));
        }
        if let Some(e) = &self.template {
            e.set_rect(controls::edit_child_rect(self.l.template, s));
        }
    }

    /// The boxes show in the setup only; the folder not for Rename.
    fn show_boxes(&self) {
        let setup = self.stage == Stage::Setup;
        if let Some(e) = &self.folder {
            e.show(setup && self.settings.mode != Mode::Rename);
        }
        if let Some(e) = &self.template {
            e.show(setup);
        }
    }

    /// Reads the boxes; plans the choices again.
    fn update(&mut self) {
        if let Some(e) = &self.folder {
            self.settings.folder = e.text().trim().to_string();
        }
        if let Some(e) = &self.template {
            self.settings.template = e.text();
        }
        self.problem = check(&self.settings, self.tracks.len());
        self.seq += 1;
        self.planned = false;
        if self.problem.is_some() {
            self.plan = None;
        } else if let Some(p) = &self.planner {
            p.request(self.seq, self.settings.options());
        }
        self.rebuild_rows();
        self.update_buttons();
        self.d.win.invalidate();
    }

    fn update_buttons(&mut self) {
        if self.stage == Stage::Setup {
            let ready = self.problem.is_none()
                && self.planned
                && self.plan.as_ref().is_some_and(|p| p.ready() > 0);
            self.buttons.disabled = vec![!ready, false];
            if !ready && self.focus == Focus::Button(0) {
                self.focus = Focus::Button(1);
            }
        }
    }

    fn rebuild_rows(&mut self) {
        self.rows = match self.stage {
            Stage::Setup | Stage::Running if self.problem.is_none() => self
                .plan
                .as_ref()
                .map(|p| plan_rows(p, &self.tracks))
                .unwrap_or_default(),
            Stage::Setup | Stage::Running => Vec::new(),
            Stage::Done => match (&self.plan, &self.report) {
                (Some(p), Some(r)) => report_rows(p, r),
                _ => Vec::new(),
            },
            Stage::Undoing => Vec::new(),
            Stage::Undone => self.undo.as_ref().map(undo_rows).unwrap_or_default(),
        };
        self.list.set_len(self.rows.len());
    }

    /// The status line of the setup.
    fn status(&self) -> String {
        if let Some(p) = self.problem {
            return p.to_string();
        }
        match &self.plan {
            Some(p) if self.planned => {
                if p.ready() == 0
                    && p.ops.is_empty()
                    && p.unplaced.iter().all(|(_, u)| *u == Unplaced::EmptyName)
                {
                    t!("dialog.organize.no_names").to_string()
                } else if p.ready() == 0 && staying(p) == 0 {
                    t!("dialog.organize.nothing_to_do").to_string()
                } else {
                    summary(p)
                }
            }
            _ => t!("dialog.organize.planning").to_string(),
        }
    }

    /// Plans and run progress posted to the main window (`APP_ORGANIZE`): what
    /// the application applies once a run or an undo ended.
    pub fn poll(&mut self, env: &Env) -> Option<Finished> {
        if let Some((seq, plan)) = self.planner.as_ref().and_then(Planner::take) {
            if seq == self.seq && self.stage == Stage::Setup {
                match plan {
                    Ok(p) => {
                        self.plan = Some(p);
                        self.planned = true;
                    }
                    Err(_) => {
                        self.plan = None;
                        self.problem = Some(t!("dialog.organize.need_full_folder"));
                    }
                }
                let keep = self.list.selected;
                self.rebuild_rows();
                self.list.selected = keep.filter(|&i| i < self.rows.len());
                self.update_buttons();
                self.d.win.invalidate();
            }
        }
        let events = self.run.as_ref().map(Run::take).unwrap_or_default();
        let mut finished = None;
        for e in events {
            match e {
                RunEvent::Waiting => self.waiting = true,
                RunEvent::Progress {
                    done,
                    total,
                    bytes,
                    total_bytes,
                } => {
                    self.waiting = false;
                    self.progress = (done, total, bytes, total_bytes);
                }
                RunEvent::Finished(report) => {
                    let mode = self.settings.mode;
                    let journal =
                        (!report.journal.as_os_str().is_empty()).then(|| report.journal.clone());
                    finished = Some(Finished::Ran {
                        mode,
                        root: PathBuf::from(self.settings.folder.trim()),
                        steps: report.steps.clone(),
                        moved: report.moved.clone(),
                        journal,
                    });
                    self.report = Some(report);
                    self.run = None;
                    self.enter(env, Stage::Done);
                }
                RunEvent::Undone(r) => {
                    match r {
                        Ok(u) => {
                            finished = Some(Finished::Undone {
                                steps: u.steps.clone(),
                                moved: u.moved.clone(),
                            });
                            self.undo = Some(u);
                        }
                        Err(e) => {
                            crate::log_error!("organize undo: {e:?}");
                            finished = Some(Finished::Nothing);
                            self.undo = Some(UndoReport::default());
                        }
                    }
                    self.run = None;
                    self.enter(env, Stage::Undone);
                }
                RunEvent::Failed(e) => {
                    crate::log_error!("organize journal: {e:?}");
                    self.journal_error = true;
                    self.report = Some(Report::default());
                    finished = Some(Finished::Nothing);
                    self.run = None;
                    self.enter(env, Stage::Done);
                }
            }
        }
        self.d.win.invalidate();
        finished
    }

    /// Organize was pressed and the library watcher is pausing (`wait` says
    /// when it is): the run starts. `false`: nothing to run (resume watching).
    pub fn begin(&mut self, env: &Env, wait: Option<Receiver<()>>) -> bool {
        if self.stage != Stage::Setup {
            return false;
        }
        let Some(plan) = self.plan.clone().filter(|p| p.ready() > 0) else {
            return false;
        };
        self.progress = (0, plan.ready(), 0, plan.bytes());
        let options = ExecOptions {
            remove_empty_folders: self.settings.remove_empty && self.settings.mode == Mode::Move,
            keep: self.keep.clone(),
        };
        self.run = Some(Run::execute(
            plan,
            self.journal_dir.clone(),
            options,
            wait,
            self.poster,
        ));
        self.enter(env, Stage::Running);
        true
    }

    /// Undo was pressed and the library watcher is pausing. `false`: nothing
    /// to undo (resume watching).
    pub fn begin_undo(&mut self, env: &Env, wait: Option<Receiver<()>>) -> bool {
        let Some(journal) = self.journal() else {
            return false;
        };
        if self.stage != Stage::Done {
            return false;
        }
        self.run = Some(Run::undo(journal, wait, self.poster));
        self.enter(env, Stage::Undoing);
        true
    }

    fn enter(&mut self, env: &Env, stage: Stage) {
        self.stage = stage;
        self.waiting = false;
        self.show_boxes();
        let default = match stage {
            Stage::Setup => Some(0),
            Stage::Running | Stage::Undoing => None,
            Stage::Done => Some(1),
            Stage::Undone => Some(0),
        };
        self.buttons = Buttons::new(&self.button_labels(), default);
        if stage == Stage::Done {
            let nothing =
                self.report.as_ref().is_none_or(|r| r.done() == 0) || self.journal().is_none();
            self.buttons.disabled = vec![nothing, false];
        }
        self.focus = match stage {
            Stage::Setup => Focus::Row(MODE_ROW),
            Stage::Done => Focus::Button(1),
            _ => Focus::Button(0),
        };
        self.hover = None;
        self.list.selected = None;
        self.list.scroll_to(0);
        self.rebuild_rows();
        self.layout(env);
        self.d.win.focus();
        self.d.win.invalidate();
    }

    fn start(&mut self, out: &mut Vec<Action>) {
        self.update_buttons();
        if self.stage != Stage::Setup || self.buttons.disabled.first().copied().unwrap_or(true) {
            return;
        }
        out.push(Action::OrganizeStart(self.settings.clone()));
    }

    fn stop(&mut self, env: &Env) {
        if let Some(run) = &self.run {
            run.stop();
        }
        self.buttons.labels = self.button_labels();
        self.buttons.disabled = vec![true];
        self.layout(env);
        self.d.win.invalidate();
    }

    fn press(&mut self, env: &Env, i: usize, out: &mut Vec<Action>) {
        if self.buttons.disabled.get(i).copied().unwrap_or(false) {
            return;
        }
        match (self.stage, i) {
            (Stage::Setup, 0) => self.start(out),
            (Stage::Running | Stage::Undoing, _) => self.stop(env),
            (Stage::Done, 0) => out.push(Action::OrganizeUndo),
            _ => out.push(Action::Close),
        }
    }

    /// Close (the title bar, Escape): a run stops first; its result is kept.
    fn close(&mut self, env: &Env, out: &mut Vec<Action>) {
        if self.busy() {
            self.close_after = true;
            self.stop(env);
        } else {
            out.push(Action::Close);
        }
    }

    fn pick(&mut self, env: &Env, row: usize, i: usize) {
        match row {
            MODE_ROW => {
                let Some(m) = MODES.get(i) else {
                    return;
                };
                if self.settings.mode == *m {
                    return;
                }
                self.settings.mode = *m;
                self.show_boxes();
                self.buttons.labels = self.button_labels();
                self.layout(env);
            }
            _ => {
                let Some(e) = EXISTING.get(i) else {
                    return;
                };
                if self.settings.existing == *e {
                    return;
                }
                self.settings.existing = *e;
            }
        }
        self.update();
    }

    fn selected(&self, row: usize) -> usize {
        match row {
            MODE_ROW => MODES
                .iter()
                .position(|m| *m == self.settings.mode)
                .unwrap_or(0),
            _ => EXISTING
                .iter()
                .position(|e| *e == self.settings.existing)
                .unwrap_or(0),
        }
    }

    fn check_enabled(&self, i: usize) -> bool {
        i != 2 || self.settings.mode == Mode::Move
    }

    fn toggle(&mut self, i: usize) {
        if !self.check_enabled(i) {
            return;
        }
        self.settings.toggle(i);
        if i < 2 {
            self.update();
        } else {
            self.d.win.invalidate();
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
        if f == Focus::List && self.list.selected.is_none() && self.list.len > 0 {
            self.list.select(0);
        }
        self.d.win.invalidate();
    }

    fn order(&self) -> Vec<Focus> {
        let mut order = Vec::new();
        if self.stage == Stage::Setup {
            order.push(Focus::Row(MODE_ROW));
            if self.settings.mode != Mode::Rename {
                order.push(Focus::Folder);
                order.push(Focus::Browse);
            }
            order.push(Focus::Template);
            order.push(Focus::Row(EXISTING_ROW));
            order.extend(
                (0..CHECKS)
                    .filter(|&i| self.check_enabled(i))
                    .map(Focus::Check),
            );
        }
        if self.list.len > 0 {
            order.push(Focus::List);
        }
        order.extend(
            (0..self.buttons.labels.len())
                .filter(|&i| !self.buttons.disabled.get(i).copied().unwrap_or(false))
                .map(Focus::Button),
        );
        order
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

    /// The entry under (`x`, `y`): (row, entry), Browse, a check box.
    fn entry_at(&self, x: i32, y: i32) -> Option<(usize, usize)> {
        if self.stage != Stage::Setup {
            return None;
        }
        for (row, rects) in self.l.rows.iter().enumerate() {
            if let Some(i) = rects.iter().position(|r| r.contains(x, y)) {
                return Some((row, i));
            }
        }
        if self.settings.mode != Mode::Rename && self.l.browse.contains(x, y) {
            return Some((BROWSE, 0));
        }
        self.l
            .checks
            .iter()
            .position(|r| r.contains(x, y))
            .filter(|&i| self.check_enabled(i))
            .map(|i| (CHECK, i))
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
                    if self.stage == Stage::Setup {
                        self.update();
                    }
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
                    self.close(env, out);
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
                    VK_ESCAPE => self.close(env, out),
                    VK_TAB => self.next_focus(mods.shift),
                    VK_LEFT | VK_RIGHT => {
                        self.cues = true;
                        match self.focus {
                            Focus::Row(row) => {
                                let i = self.selected(row);
                                let n = if row == MODE_ROW {
                                    MODES.len()
                                } else {
                                    EXISTING.len()
                                };
                                let next = if vk == VK_RIGHT {
                                    (i + 1).min(n - 1)
                                } else {
                                    i.saturating_sub(1)
                                };
                                self.pick(env, row, next);
                            }
                            Focus::Button(_) => self.next_focus(vk == VK_LEFT),
                            _ => {}
                        }
                    }
                    VK_RETURN | VK_SPACE => match self.focus {
                        Focus::Button(i) => self.press(env, i, out),
                        Focus::Browse => out.push(Action::OrganizeBrowse),
                        Focus::Check(i) => self.toggle(i),
                        _ if vk == VK_RETURN => self.start(out),
                        _ => {}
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
                let e = self.entry_at(x, y);
                let mut changed = self.buttons.hover_at(x, y) || e != self.hover;
                changed |= self.list.mouse_move(x, y);
                self.hover = e;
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
                    match row {
                        BROWSE => {
                            self.browse_pressed = true;
                            self.d.win.set_capture();
                            self.set_focus(Focus::Browse);
                        }
                        CHECK => {
                            self.check_pressed = Some(i);
                            self.d.win.set_capture();
                            self.set_focus(Focus::Check(i));
                        }
                        _ => {
                            self.pick(env, row, i);
                            self.set_focus(Focus::Row(row));
                        }
                    }
                } else if self.list.rect.contains(x, y) {
                    if self.list.mouse_down(x, y) == Press::Thumb {
                        self.d.win.set_capture();
                    }
                    self.set_focus(Focus::List);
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
                self.list.mouse_up();
                if self.browse_pressed {
                    self.browse_pressed = false;
                    if self.l.browse.contains(x, y) {
                        out.push(Action::OrganizeBrowse);
                    }
                } else if let Some(i) = self.check_pressed.take() {
                    if self.l.checks.get(i).is_some_and(|r| r.contains(x, y)) {
                        self.toggle(i);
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
                self.check_pressed = None;
                self.list.mouse_up();
                self.d.win.invalidate();
                Some(0)
            }
            Event::SetFocus | Event::KillFocus => {
                self.d.win.invalidate();
                Some(0)
            }
            Event::Close => {
                self.close(env, out);
                Some(0)
            }
            _ => None,
        }
    }

    fn header(&self) -> String {
        let stopping = self.run.as_ref().is_some_and(Run::stopping);
        match self.stage {
            Stage::Setup => tn!("dialog.organize.header", self.tracks.len()),
            Stage::Running | Stage::Undoing if stopping => {
                t!("dialog.organize.header_stopping").to_string()
            }
            Stage::Running => match self.settings.mode {
                Mode::Move => t!("dialog.organize.header_move").to_string(),
                Mode::Copy => t!("dialog.organize.header_copy").to_string(),
                Mode::Rename => t!("dialog.organize.header_rename").to_string(),
            },
            Stage::Done => done_header(self.report.as_ref(), self.journal_error).to_string(),
            Stage::Undoing => t!("dialog.organize.header_undoing").to_string(),
            Stage::Undone => match &self.undo {
                Some(u) if !u.problems.is_empty() => {
                    t!("dialog.organize.header_undo_problems").to_string()
                }
                _ => t!("dialog.organize.header_undone").to_string(),
            },
        }
    }

    fn counts(&self) -> String {
        match self.stage {
            Stage::Setup => String::new(),
            Stage::Running | Stage::Undoing if self.waiting => {
                t!("dialog.organize.waiting").to_string()
            }
            Stage::Running => progress_text(self.progress),
            Stage::Undoing => String::new(),
            Stage::Done if self.journal_error => {
                t!("dialog.organize.journal_unavailable").to_string()
            }
            Stage::Done => self
                .report
                .as_ref()
                .map(|r| report_counts(self.settings.mode, r))
                .unwrap_or_default(),
            Stage::Undone => self.undo.as_ref().map(undo_counts).unwrap_or_default(),
        }
    }

    fn paint(&mut self, env: &Env) {
        let window_focus = self.cues && self.d.win.has_focus();
        let edit_focus = matches!(self.focus, Focus::Folder | Focus::Template);
        let status = if self.stage == Stage::Setup {
            self.status()
        } else {
            String::new()
        };
        let header = self.header();
        let counts = self.counts();
        let fraction = match self.stage {
            Stage::Running => {
                let (done, total, bytes, total_bytes) = self.progress;
                if total_bytes > 0 {
                    bytes as f32 / total_bytes as f32
                } else if total > 0 {
                    done as f32 / total as f32
                } else {
                    0.0
                }
            }
            Stage::Done | Stage::Undone => 1.0,
            _ => 0.0,
        };
        let p = Paint {
            l: &self.l,
            settings: &self.settings,
            stage: self.stage,
            header: &header,
            counts: &counts,
            status: &status,
            problem: self.problem.is_some(),
            empty: self.empty_text(),
            fraction,
            rows: &self.rows,
            list: &self.list,
            hover: self.hover,
            browse_pressed: self.browse_pressed,
            buttons: &self.buttons,
            focus: if window_focus || edit_focus {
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

    fn empty_text(&self) -> &'static str {
        empty_text(
            self.stage,
            self.problem.is_some(),
            self.planned,
            self.report.as_ref(),
            self.journal_error,
        )
    }
}

fn done_header(report: Option<&Report>, journal_error: bool) -> &'static str {
    match report {
        _ if journal_error => t!("dialog.organize.header_problems"),
        Some(r) if r.cancelled => t!("dialog.organize.header_stopped"),
        Some(r) if !r.failures().is_empty() || r.journal_failure.is_some() => {
            t!("dialog.organize.header_problems")
        }
        _ => t!("dialog.organize.header_done"),
    }
}

/// `5 of 12 files · 120.0 MB of 412.5 MB`.
fn progress_text((done, total, bytes, total_bytes): (usize, usize, u64, u64)) -> String {
    t!(
        "dialog.organize.progress",
        done = done,
        total = total,
        bytes = format_size(bytes),
        total_bytes = format_size(total_bytes)
    )
}

/// What the empty list says.
fn empty_text(
    stage: Stage,
    problem: bool,
    planned: bool,
    report: Option<&Report>,
    journal_error: bool,
) -> &'static str {
    match stage {
        Stage::Setup | Stage::Running if problem || !planned => "",
        Stage::Setup | Stage::Running => t!("dialog.organize.nothing_to_do"),
        Stage::Done if journal_error => "",
        Stage::Done => match report {
            Some(r) if r.journal_failure.is_some() => t!("dialog.organize.journal_failed"),
            Some(r) if r.cancelled => "",
            _ => t!("dialog.organize.all_done"),
        },
        Stage::Undoing => "",
        Stage::Undone => t!("dialog.organize.all_back"),
    }
}

/// `Organize 12 tracks`.
fn title(n: usize) -> String {
    tn!("dialog.organize.title", n)
}

/// Width of the label column: [`LABEL_W`], wider for a longer translation.
fn label_w(gfx: &Gfx, s: f32) -> i32 {
    let base = px(LABEL_W, s);
    let font = crate::ui::draw::font(s, W_REGULAR);
    let text = [
        t!("dialog.organize.action"),
        t!("dialog.organize.folder"),
        t!("dialog.organize.pattern"),
        t!("dialog.organize.existing"),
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
    buttons.layout(gfx, buttons_r, s);
    if stage != Stage::Setup {
        l.bar = Rect::new(pad, l.header.bottom() + px(10, s), inner_w, px(BAR_H, s));
        l.counts = Rect::new(pad, l.bar.bottom() + px(6, s), inner_w, line_h);
        let top = l.counts.bottom() + px(8, s);
        l.list = Rect::new(pad, top, inner_w, (buttons_r.y - px(10, s) - top).max(0));
        return l;
    }
    let x = pad + label_w(gfx, s);
    let right = w - pad;
    let seg_w = MODES
        .iter()
        .map(|m| controls::button_width(gfx, mode_label(*m), s))
        .chain(
            EXISTING
                .iter()
                .map(|e| controls::button_width(gfx, existing_label(*e), s)),
        )
        .max()
        .unwrap_or(0)
        .max(px(SEG_MIN_W, s));
    let seg_row = |y: i32, n: usize| -> Vec<Rect> {
        (0..n)
            .map(|i| Rect::new(x + i as i32 * (seg_w + gap), y, seg_w, bh))
            .collect()
    };
    let mut y = l.header.bottom() + px(10, s);
    l.labels[MODE_ROW] = Rect::new(pad, y, x - pad, bh);
    l.rows[MODE_ROW] = seg_row(y, MODES.len());
    y += bh + row_gap + px(4, s);
    let browse_w = controls::button_width(gfx, t!("dialog.organize.browse"), s);
    l.folder_label = Rect::new(pad, y, x - pad, eh);
    l.browse = Rect::new(right - browse_w, y + (eh - bh) / 2, browse_w, bh);
    l.folder = Rect::new(x, y, (l.browse.x - px(6, s) - x).max(0), eh);
    y += eh + row_gap;
    l.template_label = Rect::new(pad, y, x - pad, eh);
    l.template = Rect::new(x, y, (right - x).max(0), eh);
    y += eh + px(2, s);
    l.hint = Rect::new(x, y, (right - x).max(0), line_h);
    y += line_h + px(6, s);
    l.labels[EXISTING_ROW] = Rect::new(pad, y, x - pad, bh);
    l.rows[EXISTING_ROW] = seg_row(y, EXISTING.len());
    y += bh + px(8, s);
    // The check boxes in a row, wrapping when the window is narrow.
    let font = crate::ui::draw::font(s, W_REGULAR);
    let mut cx = x;
    let check_h = px(CHECK_H, s);
    for (i, r) in l.checks.iter_mut().enumerate() {
        let cw = px(CHECK_BOX, s)
            + px(6, s)
            + gfx.measure(check_label(i), font).ceil() as i32
            + px(2, s);
        if cx > x && cx + cw > right {
            cx = x;
            y += check_h;
        }
        *r = Rect::new(cx, y, cw, check_h);
        cx += cw + px(CHECK_GAP, s);
    }
    y += check_h + px(8, s);
    l.status = Rect::new(pad, buttons_r.y - px(8, s) - line_h, inner_w, line_h);
    l.list = Rect::new(pad, y, inner_w, (l.status.y - px(6, s) - y).max(0));
    l
}

/// Everything the window draws (shared by the window and snapshot mode).
struct Paint<'a> {
    l: &'a Layout,
    settings: &'a Settings,
    stage: Stage,
    header: &'a str,
    counts: &'a str,
    status: &'a str,
    /// The status line says why nothing can be planned.
    problem: bool,
    /// What the empty list says.
    empty: &'a str,
    fraction: f32,
    rows: &'a [(String, String)],
    list: &'a LineList,
    hover: Option<(usize, usize)>,
    browse_pressed: bool,
    buttons: &'a Buttons,
    /// Keyboard focus (with its cue), when the window shows it.
    focus: Option<Focus>,
    /// Snapshot mode: the texts of the folder and pattern boxes (the window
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
    c.text(p.header, l.header, &cx.style_w(t.text, W_SEMIBOLD));
    let button_focus = match p.focus {
        Some(Focus::Button(i)) => Some(i),
        _ => None,
    };
    let list_focus = p.focus == Some(Focus::List);
    if p.stage != Stage::Setup {
        paint_progress(&cx, p);
        paint_list(&cx, p, list_focus);
        p.buttons.draw(&cx, button_focus);
        return;
    }
    let focus_row = match p.focus {
        Some(Focus::Row(r)) => Some(r),
        _ => None,
    };
    cx.text(t!("dialog.organize.action"), l.labels[MODE_ROW], t.text);
    cx.text(
        t!("dialog.organize.existing"),
        l.labels[EXISTING_ROW],
        t.text,
    );
    for row in 0..ROWS {
        let labels: Vec<&str> = if row == MODE_ROW {
            MODES.iter().map(|m| mode_label(*m)).collect()
        } else {
            EXISTING.iter().map(|e| existing_label(*e)).collect()
        };
        let sel = if row == MODE_ROW {
            MODES.iter().position(|m| *m == p.settings.mode)
        } else {
            EXISTING.iter().position(|e| *e == p.settings.existing)
        };
        for (i, (r, text)) in l.rows[row].iter().zip(labels).enumerate() {
            let on = sel == Some(i);
            let look = ButtonLook {
                hover: p.hover == Some((row, i)) && !on,
                pressed: on,
                focused: focus_row == Some(row) && on,
                default: false,
                disabled: false,
            };
            controls::draw_button(&cx, *r, text, look);
        }
    }
    let rename = p.settings.mode == Mode::Rename;
    cx.text(
        t!("dialog.organize.folder"),
        l.folder_label,
        if rename { t.text_disabled } else { t.text },
    );
    if rename {
        let r = Rect::new(
            l.folder.x,
            l.folder.y,
            l.browse.right() - l.folder.x,
            l.folder.h,
        );
        cx.text(t!("dialog.organize.rename_note"), r, t.text_secondary);
    } else {
        controls::draw_edit_frame(&cx, l.folder, p.focus == Some(Focus::Folder));
        let look = ButtonLook {
            hover: p.hover == Some((BROWSE, 0)),
            pressed: p.browse_pressed,
            focused: p.focus == Some(Focus::Browse),
            default: false,
            disabled: false,
        };
        controls::draw_button(&cx, l.browse, t!("dialog.organize.browse"), look);
    }
    cx.text(t!("dialog.organize.pattern"), l.template_label, t.text);
    controls::draw_edit_frame(&cx, l.template, p.focus == Some(Focus::Template));
    if let Some((folder, template)) = p.texts {
        if !rename {
            let folder_r = controls::edit_child_rect(l.folder, s).inset(0, 0, 0, px(3, s));
            if folder.is_empty() {
                cx.text(t!("dialog.organize.folder_cue"), folder_r, t.text_secondary);
            } else {
                cx.text(folder, folder_r, t.text);
            }
        }
        let template_r = controls::edit_child_rect(l.template, s).inset(0, 0, 0, px(3, s));
        cx.text(template, template_r, t.text);
    }
    cx.text(t!("dialog.organize.hint"), l.hint, t.text_secondary);
    for (i, r) in l.checks.iter().enumerate() {
        let disabled = i == 2 && p.settings.mode != Mode::Move;
        let look = CheckLook {
            checked: p.settings.check(i),
            hover: p.hover == Some((CHECK, i)),
            focused: p.focus == Some(Focus::Check(i)),
            disabled,
        };
        controls::draw_checkbox(&cx, *r, check_label(i), look);
    }
    paint_list(&cx, p, list_focus);
    cx.text(
        p.status,
        l.status,
        if p.problem { t.text } else { t.text_secondary },
    );
    p.buttons.draw(&cx, button_focus);
}

fn paint_list(cx: &Ctx, p: &Paint, focused: bool) {
    let t = cx.t;
    p.list
        .draw(cx, focused, |i| p.rows.get(i).cloned().unwrap_or_default());
    if p.rows.is_empty() && !p.empty.is_empty() {
        let r = p.list.rect.inset_all(px(10, cx.s));
        let line = Rect::new(r.x, r.y, r.w, px(LINE_H, cx.s));
        cx.c.text(
            p.empty,
            line,
            &cx.style(t.text_secondary).align(Align::Left),
        );
    }
}

/// The progress bar and the counts under it.
fn paint_progress(cx: &Ctx, p: &Paint) {
    let t = cx.t;
    let c = cx.c;
    let bar = p.l.bar;
    c.fill(bar, t.control_bg);
    c.frame(bar, t.control_border, 1);
    let inner = bar.inset_all(1);
    let fill_w = (inner.w as f32 * p.fraction.clamp(0.0, 1.0)).round() as i32;
    if fill_w > 0 {
        c.fill(Rect::new(inner.x, inner.y, fill_w, inner.h), t.accent);
    }
    cx.text(p.counts, p.l.counts, t.text);
}

/// What snapshot mode shows (`--dialog organize-*`).
pub struct SnapshotState<'a> {
    pub settings: &'a Settings,
    pub stage: Stage,
    pub tracks: usize,
    pub plan: Option<&'a Plan>,
    pub tracks_of_plan: &'a [TrackInfo],
    pub report: Option<&'a Report>,
    pub undo: Option<&'a UndoReport>,
    /// (files done, files, bytes done, bytes) while running.
    pub progress: (usize, usize, u64, u64),
}

/// Snapshot mode (Faz 22): the window in `state.stage`.
pub fn snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    state: &SnapshotState,
) -> SysResult<BitmapTarget> {
    let (w, h) = (px(SIZE.0, scale), px(SIZE.1, scale));
    let settings = state.settings;
    let (labels, default, focus): (Vec<&'static str>, Option<usize>, Focus) = match state.stage {
        Stage::Setup => (
            setup_labels(settings.mode).to_vec(),
            Some(0),
            Focus::Row(MODE_ROW),
        ),
        Stage::Running | Stage::Undoing => {
            (vec![t!("dialog.organize.stop")], None, Focus::Button(0))
        }
        Stage::Done => (
            vec![t!("dialog.organize.undo"), t!("dialog.organize.close")],
            Some(1),
            Focus::Button(1),
        ),
        Stage::Undone => (vec![t!("dialog.organize.close")], Some(0), Focus::Button(0)),
    };
    let mut buttons = Buttons::new(&labels, default);
    let problem = check(settings, state.tracks);
    let planned = state.plan.is_some();
    if state.stage == Stage::Setup {
        let ready = problem.is_none() && state.plan.is_some_and(|p| p.ready() > 0);
        buttons.disabled = vec![!ready, false];
    }
    let l = compute_layout(gfx, (w, h), scale, state.stage, &mut buttons);
    let mut list = LineList::new(Some(0.5));
    list.set_rect(l.list, scale);
    let rows: Vec<(String, String)> = match state.stage {
        Stage::Setup | Stage::Running if problem.is_none() => state
            .plan
            .map(|p| plan_rows(p, state.tracks_of_plan))
            .unwrap_or_default(),
        Stage::Done => match (state.plan, state.report) {
            (Some(p), Some(r)) => report_rows(p, r),
            _ => Vec::new(),
        },
        Stage::Undone => state.undo.map(undo_rows).unwrap_or_default(),
        _ => Vec::new(),
    };
    list.set_len(rows.len());
    let header = match state.stage {
        Stage::Setup => tn!("dialog.organize.header", state.tracks),
        Stage::Running => t!("dialog.organize.header_move").to_string(),
        Stage::Undoing => t!("dialog.organize.header_undoing").to_string(),
        Stage::Done => done_header(state.report, false).to_string(),
        Stage::Undone => match state.undo {
            Some(u) if !u.problems.is_empty() => {
                t!("dialog.organize.header_undo_problems").to_string()
            }
            _ => t!("dialog.organize.header_undone").to_string(),
        },
    };
    let counts = match state.stage {
        Stage::Running => progress_text(state.progress),
        Stage::Done => state
            .report
            .map(|r| report_counts(settings.mode, r))
            .unwrap_or_default(),
        Stage::Undone => state.undo.map(undo_counts).unwrap_or_default(),
        _ => String::new(),
    };
    let status = match (problem, state.plan) {
        (Some(p), _) => p.to_string(),
        (None, Some(plan)) => summary(plan),
        (None, None) => t!("dialog.organize.planning").to_string(),
    };
    let fraction = match state.stage {
        Stage::Running => {
            let (_, _, b, tb) = state.progress;
            if tb > 0 {
                b as f32 / tb as f32
            } else {
                0.0
            }
        }
        Stage::Done | Stage::Undone => 1.0,
        _ => 0.0,
    };
    let empty = empty_text(state.stage, problem.is_some(), planned, state.report, false);
    let p = Paint {
        l: &l,
        settings,
        stage: state.stage,
        header: &header,
        counts: &counts,
        status: &status,
        problem: problem.is_some(),
        empty,
        fraction,
        rows: &rows,
        list: &list,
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

/// A track's fields for the demo plan's names.
struct Fields<'a>(&'a TrackInfo);

impl crate::playlist::titleformat::FieldSource for Fields<'_> {
    fn field(&self, name: &str) -> Option<String> {
        self.0.field(name)
    }
}

/// A plan for the demo `tracks` without touching the disk (snapshot mode):
/// every track into `root` by `settings`' pattern, a cover going along, one
/// numbered name, one file that exists, one missing file and a folder file
/// that stays.
pub fn demo_plan(tracks: &[TrackInfo], settings: &Settings) -> Plan {
    use crate::library::organize::Role;
    let root = PathBuf::from(settings.folder.trim());
    let format = crate::playlist::titleformat::Format::parse(&settings.template);
    let mut plan = Plan {
        mode: settings.mode,
        root: root.clone(),
        ..Plan::default()
    };
    let op = |role: Role, from: PathBuf, to: PathBuf, size: u64| Op {
        role,
        from,
        to,
        size,
        skip: None,
        notes: Vec::new(),
        owners: Vec::new(),
        tracks: Vec::new(),
        rewrite: None,
        refs: Vec::new(),
        park: false,
    };
    let mut first_folder: Option<(PathBuf, PathBuf)> = None;
    for (i, t) in tracks.iter().enumerate().take(18) {
        let from = PathBuf::from(&t.path);
        let ext = from
            .extension()
            .map(|e| e.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Some(rel) = crate::library::naming::relative_path(&format, &Fields(t), &ext) else {
            plan.unplaced.push((i, Unplaced::EmptyName));
            continue;
        };
        let to = match settings.mode {
            Mode::Rename => from
                .parent()
                .map(|p| p.join(rel.file_name().unwrap_or_default()))
                .unwrap_or_else(|| rel.clone()),
            _ => root.join(&rel),
        };
        let mut o = op(
            Role::Audio,
            from.clone(),
            to.clone(),
            t.size.max(24_000_000),
        );
        o.tracks = vec![i];
        match i {
            5 => o.notes.push(Note::Numbered),
            9 => o.skip = Some(Skip::Exists),
            _ => {}
        }
        if first_folder.is_none() {
            if let (Some(a), Some(b)) = (from.parent(), to.parent()) {
                first_folder = Some((a.to_path_buf(), b.to_path_buf()));
            }
        }
        plan.ops.push(o);
    }
    if settings.mode != Mode::Rename {
        if let Some((src, dst)) = &first_folder {
            let mut cover = op(
                Role::Folder,
                src.join("folder.jpg"),
                dst.join("folder.jpg"),
                412_000,
            );
            cover.owners = vec![0];
            plan.ops.push(cover);
            plan.left
                .push((src.join("scans").join("booklet.pdf"), Left::FolderSplit));
        }
    }
    if let Some(i) = tracks.len().checked_sub(1).filter(|&i| i >= 18) {
        plan.unplaced.push((i, Unplaced::Missing));
    }
    plan.order = (0..plan.ops.len())
        .filter(|&i| plan.ops.get(i).is_some_and(Op::ready))
        .collect();
    plan
}

/// Snapshot mode's states (`--dialog organize[:rename|nofolder|running|done|undone]`)
/// for the demo `tracks`.
pub fn demo_snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    tracks: &[TrackInfo],
    page: &str,
) -> SysResult<BitmapTarget> {
    let mut settings = Settings {
        folder: r"D:\Music".into(),
        template: r"%album artist%\%date% - %album%\[{tracknumber:pad(2)} ]%title%".into(),
        ..Settings::default()
    };
    match page {
        "rename" => {
            settings.mode = Mode::Rename;
            settings.template = r"[{tracknumber:pad(2)} - ]%artist% - %title%".into();
        }
        "nofolder" => {
            settings.folder.clear();
            settings.mode = Mode::Copy;
        }
        _ => {}
    }
    let plan = demo_plan(tracks, &settings);
    let stage = match page {
        "running" => Stage::Running,
        "done" => Stage::Done,
        "undone" => Stage::Undone,
        _ => Stage::Setup,
    };
    let mut report = Report {
        outcomes: plan
            .ops
            .iter()
            .map(|o| match o.skip {
                Some(s) => Outcome::Skipped(s),
                None => Outcome::Done,
            })
            .collect(),
        journal: PathBuf::from("organize-demo.txt"),
        removed_folders: vec![PathBuf::from(r"D:\Downloads\Northern Static")],
        ..Report::default()
    };
    if let Some(o) = report.outcomes.get_mut(3) {
        *o = Outcome::Failed(Failure::Io(IoFailure {
            action: organize::Action::Rename,
            kind: std::io::ErrorKind::PermissionDenied,
            code: Some(32),
        }));
    }
    let undo = UndoReport {
        restored: plan.ready().saturating_sub(1),
        problems: plan
            .ops
            .first()
            .map(|o| (o.to.clone(), UndoProblem::Occupied))
            .into_iter()
            .collect(),
        ..UndoReport::default()
    };
    let total_bytes = plan.bytes();
    let state = SnapshotState {
        settings: &settings,
        stage,
        tracks: tracks.len().min(19),
        plan: Some(&plan),
        tracks_of_plan: tracks,
        report: Some(&report),
        undo: Some(&undo),
        progress: (7, plan.ready(), total_bytes * 2 / 5, total_bytes),
    };
    snapshot(gfx, t, scale, &state)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(path: &str, title: &str, no: u32) -> TrackInfo {
        TrackInfo {
            path: path.into(),
            title: title.into(),
            artist: "Northern Static".into(),
            album_artist: "Northern Static".into(),
            album: "Low Tide Radio".into(),
            date: "2019".into(),
            track_no: no,
            size: 30_000_000,
            ..TrackInfo::default()
        }
    }

    #[test]
    fn settings_keys_round_trip() {
        for m in MODES {
            assert_eq!(parse_mode(mode_key(m)), Some(m));
        }
        for e in EXISTING {
            assert_eq!(parse_existing(existing_key(e)), Some(e));
        }
        assert_eq!(parse_mode("shuffle"), None);
        let s = Settings {
            folder: r"  D:\Music ".into(),
            ..Settings::default()
        };
        let o = s.options();
        assert_eq!(o.root, PathBuf::from(r"D:\Music"));
        assert_eq!(o.mode, Mode::Move);
        assert!(o.side_files && o.folder_files);
    }

    #[test]
    fn checks_come_before_planning() {
        let mut s = Settings::default();
        assert_eq!(check(&s, 3), Some(t!("dialog.organize.need_folder")));
        s.folder = "Music".into();
        assert_eq!(check(&s, 3), Some(t!("dialog.organize.need_full_folder")));
        s.mode = Mode::Rename;
        assert_eq!(check(&s, 3), None, "renaming needs no folder");
        s.template = "  ".into();
        assert_eq!(check(&s, 3), Some(t!("dialog.organize.need_pattern")));
        assert_eq!(check(&s, 0), Some(t!("dialog.organize.no_tracks")));
    }

    #[test]
    fn preview_rows_list_what_goes_then_what_stays() {
        let tracks = vec![
            track(r"D:\In\a.flac", "Harbour Lights", 1),
            track(r"D:\In\b.flac", "Static Bloom", 2),
        ];
        let settings = Settings {
            folder: r"E:\Music".into(),
            template: r"%album artist%\%album%\%title%".into(),
            ..Settings::default()
        };
        let mut plan = demo_plan(&tracks, &settings);
        plan.ops[1].skip = Some(Skip::Exists);
        plan.ops.push(Op {
            skip: Some(Skip::InPlace),
            ..plan.ops[0].clone()
        });
        plan.unplaced.push((1, Unplaced::Missing));
        let rows = plan_rows(&plan, &tracks);
        assert_eq!(
            rows[0],
            (
                r"Northern Static\Low Tide Radio\Harbour Lights.flac".to_string(),
                r"D:\In\a.flac".to_string()
            )
        );
        // The cover goes along; the existing file and the missing one stay; the
        // file already in place is only counted.
        assert!(rows.iter().any(|r| r.0.ends_with("folder.jpg")));
        assert!(rows.contains(&(
            r"D:\In\b.flac".to_string(),
            t!("dialog.organize.exists_why").to_string()
        )));
        assert!(rows.contains(&(
            r"D:\In\b.flac".to_string(),
            t!("dialog.organize.missing").to_string()
        )));
        assert_eq!(rows.iter().filter(|r| r.1 == r"D:\In\a.flac").count(), 1);
        let s = summary(&plan);
        assert!(s.starts_with("2 files will move ("), "{s}");
        assert!(s.contains("3 stay"), "{s}");
        assert!(s.ends_with("1 already in place"), "{s}");
    }

    #[test]
    fn rename_rows_show_the_new_name() {
        let tracks = vec![track(r"D:\In\01.flac", "Harbour Lights", 1)];
        let settings = Settings {
            mode: Mode::Rename,
            template: r"%artist% - %title%".into(),
            ..Settings::default()
        };
        let plan = demo_plan(&tracks, &settings);
        assert_eq!(
            plan.ops[0].to,
            PathBuf::from(r"D:\In\Northern Static - Harbour Lights.flac")
        );
        let rows = plan_rows(&plan, &tracks);
        assert_eq!(rows[0].0, "Northern Static - Harbour Lights.flac");
        assert_eq!(rows.len(), 1, "no cover goes along when renaming");
    }

    #[test]
    fn reports_say_what_failed() {
        let tracks = vec![
            track(r"D:\In\a.flac", "Harbour Lights", 1),
            track(r"D:\In\b.flac", "Static Bloom", 2),
        ];
        let settings = Settings {
            folder: r"E:\Music".into(),
            ..Settings::default()
        };
        let plan = demo_plan(&tracks, &settings);
        let io = IoFailure {
            action: organize::Action::Rename,
            kind: std::io::ErrorKind::PermissionDenied,
            code: Some(32),
        };
        let report = Report {
            outcomes: vec![
                Outcome::Done,
                Outcome::Failed(Failure::Io(io)),
                Outcome::NotRun,
            ],
            removed_folders: vec![PathBuf::from(r"D:\In")],
            ..Report::default()
        };
        let rows = report_rows(&plan, &report);
        assert_eq!(
            rows,
            vec![(
                r"D:\In\b.flac".to_string(),
                "Could not move the file: the file is in use".to_string()
            )]
        );
        assert_eq!(
            report_counts(Mode::Move, &report),
            "1 file moved \u{00B7} 1 failed \u{00B7} 1 not moved \u{00B7} 1 empty folder removed"
        );
        let undo = UndoReport {
            restored: 4,
            problems: vec![(PathBuf::from(r"E:\x.flac"), UndoProblem::Changed)],
            ..UndoReport::default()
        };
        assert_eq!(
            undo_counts(&undo),
            "4 files put back \u{00B7} 1 could not be put back"
        );
        assert_eq!(undo_rows(&undo)[0].1, t!("dialog.organize.undo_changed"));
        for key in ["dialog.organize.in_use", "dialog.organize.undo_changed"] {
            assert!(!crate::i18n::text_in(crate::i18n::Lang::Tr, key).is_empty());
        }
    }
}

//! Properties window (§7.7: 560×520, min 480×400) with Metadata and Details
//! tabs. Metadata is the Name/Value table of the selected files' tags (double
//! click or F2 edits a value in place; `«multiple values»` is kept unless it is
//! changed) with Add field / Remove field under it; Tools ▸ (Auto track number ·
//! Format from file name… · Capitalize) sits at the bottom left and OK · Cancel ·
//! Apply at the bottom right. Details lists the files' location and stream
//! properties. Files that cannot be written show grey, read-only fields (§11).

use super::{style_edit, Action, Buttons, DialogMenu, DialogWin, Env};
use crate::app::commands::Cmd;
use crate::app::controller::taggable;
use crate::app::tagedit::{fields_from_info, RowView, TagModel};
use crate::config::settings::WhenUnwritable;
use crate::geom::{px, Rect};
use crate::library::external::ExternalTags;
use crate::library::track::TrackInfo;
use crate::sys::d2d::{BitmapTarget, Canvas, Gfx};
use crate::sys::edit::Edit;
use crate::sys::window::{self, Event, MouseButton, WindowId};
use crate::sys::SysResult;
use crate::t;
use crate::tags::fields::Fields;
use crate::ui::draw::{Ctx, W_SEMIBOLD};
use crate::ui::menu::{Item, Menu, Outcome};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, ButtonLook, BUTTON_GAP, BUTTON_H};
use crate::ui::widgets::listview::{draw_scrollbar, thumb_rect, ScrollState};
use crate::ui::widgets::props::{self, PropRow};
use crate::ui::widgets::tabs::{self, TabStyle};
use std::sync::Arc;

const PAD: i32 = 12;
const TAB_H: i32 = 24;
const HEADER_H: i32 = 20;
const ROW_H: i32 = 19;
const NAME_W: i32 = 150;
const SCROLL_W: i32 = 12;
const CELL_PAD: i32 = 6;
const EDIT_ID: u16 = 230;
const EN_KILLFOCUS: u16 = 0x0200;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_PRIOR: u32 = 0x21;
const VK_NEXT: u32 = 0x22;
const VK_END: u32 = 0x23;
const VK_HOME: u32 = 0x24;
const VK_UP: u32 = 0x26;
const VK_DOWN: u32 = 0x28;
const VK_DELETE: u32 = 0x2E;
const VK_F2: u32 = 0x71;

const TAB_COUNT: usize = 2;

/// Metadata, Details. The window's texts are read when it lays out and paints
/// (§18), so a language change shows after [`PropertiesWindow::relabel`].
fn tab_labels() -> Vec<String> {
    vec![
        t!("props.metadata").to_string(),
        t!("dialog.properties.details").to_string(),
    ]
}

/// OK, Cancel, Apply.
fn bottom_labels() -> [&'static str; 3] {
    [t!("common.ok"), t!("common.cancel"), t!("common.apply")]
}

/// Add field, Remove field.
fn field_labels() -> [&'static str; 2] {
    [
        t!("dialog.properties.add_field"),
        t!("dialog.properties.remove_field"),
    ]
}

fn tools_label() -> &'static str {
    t!("dialog.properties.tools")
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Table,
    Field(usize),
    Tools,
    Bottom(usize),
}

/// The cell under the native EDIT.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Editing {
    Value(usize),
    /// Name of a field being added (an extra row under the others).
    NewName,
}

#[derive(Clone, Debug, Default)]
struct Layout {
    tabs: Rect,
    tab_rects: Vec<Rect>,
    table: Rect,
    header: Rect,
    /// Rows area (without the scrollbar).
    rows: Rect,
    /// Scrollbar, when the rows overflow.
    sb: Option<Rect>,
    name_w: i32,
    error: Rect,
}

pub struct PropertiesWindow {
    pub d: DialogWin,
    tracks: Vec<Arc<TrackInfo>>,
    /// Read request whose answer this window waits for.
    pub seq: u64,
    model: Option<TagModel>,
    details: Vec<PropRow>,
    tab: usize,
    tab_hover: Option<usize>,
    /// Selected (visible) Metadata row.
    sel: Option<usize>,
    /// Scroll offset in pixels, per tab.
    scroll: [i32; 2],
    edit: Option<Edit>,
    editing: Option<Editing>,
    error: Option<String>,
    /// Faz 47: values the library keeps (shown when there is no error).
    note: Option<String>,
    bottom: Buttons,
    fields: Buttons,
    tools: Buttons,
    menu: Option<DialogMenu>,
    focus: Focus,
    /// Focus rectangles appear once the keyboard is used (as in Windows).
    cues: bool,
    /// Scroll thumb drag: (grab y, scroll at the press).
    thumb_drag: Option<(i32, i32)>,
    thumb_hover: bool,
    l: Layout,
}

/// Rows for the Details tab: location and stream properties of the files.
fn detail_rows(tracks: &[Arc<TrackInfo>]) -> Vec<PropRow> {
    let refs: Vec<&TrackInfo> = tracks.iter().map(|t| t.as_ref()).collect();
    let rows = props::rows(&refs);
    // The Metadata group is the other tab.
    let start = rows
        .iter()
        .position(|r| *r == PropRow::Group(t!("props.location")))
        .unwrap_or(rows.len());
    let mut out: Vec<PropRow> = rows.into_iter().skip(start).collect();
    if refs.is_empty() {
        return out;
    }
    let gain = |v: Option<f32>| v.map(|g| format!("{g:+.2} dB")).unwrap_or_default();
    let peak = |v: Option<f32>| v.map(|p| format!("{p:.6}")).unwrap_or_default();
    let same = |f: &dyn Fn(&TrackInfo) -> String| {
        let first = f(refs[0]);
        if refs.iter().all(|t| f(t) == first) {
            first
        } else {
            props::multiple().to_string()
        }
    };
    out.push(PropRow::Group("ReplayGain"));
    out.push(PropRow::Field(
        t!("dialog.properties.track_gain"),
        same(&|t| gain(t.rg_track_gain)),
    ));
    out.push(PropRow::Field(
        t!("dialog.properties.track_peak"),
        same(&|t| peak(t.rg_track_peak)),
    ));
    out.push(PropRow::Field(
        t!("dialog.properties.album_gain"),
        same(&|t| gain(t.rg_album_gain)),
    ));
    out.push(PropRow::Field(
        t!("dialog.properties.album_peak"),
        same(&|t| peak(t.rg_album_peak)),
    ));
    // Faz 46: what the scan measured beyond the tags, only where it did.
    let loudness = [
        (t!("dialog.properties.true_peak"), "true_peak"),
        (t!("dialog.properties.lra"), "lra"),
        (t!("dialog.properties.album_true_peak"), "album_true_peak"),
        (t!("dialog.properties.album_lra"), "album_lra"),
    ];
    for (label, field) in loudness {
        if refs.iter().any(|t| t.field(field).is_some()) {
            out.push(PropRow::Field(
                label,
                same(&|t| t.field(field).unwrap_or_default()),
            ));
        }
    }
    out
}

/// The window's model from the tag reader's answer: files in selection order;
/// tracks that were not read (CUE regions) or failed show their library
/// information, read-only. Faz 47: the values the library keeps (`ext`) lie
/// over the files'; files that cannot be tagged and CUE tracks are edited
/// into the library unless `[tagging] when_unwritable = "never"`.
pub fn model_for(
    tracks: &[Arc<TrackInfo>],
    read: Vec<(String, Result<Fields, String>)>,
    ext: &ExternalTags,
    mode: WhenUnwritable,
) -> TagModel {
    let mut read = read;
    let mut to_library = Vec::new();
    let files = tracks
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let got = read
                .iter()
                .position(|(p, _)| taggable(t) && p.eq_ignore_ascii_case(&t.path))
                .map(|i| read.swap_remove(i).1);
            let mut fields = match got {
                Some(Ok(f)) => {
                    if !f.writable {
                        to_library.push(i);
                    }
                    f
                }
                Some(Err(_)) => fields_from_info(t),
                None => {
                    if !taggable(t) {
                        to_library.push(i);
                    }
                    fields_from_info(t)
                }
            };
            if let Some(o) = ext.get(&t.path, t.subsong) {
                crate::library::external::apply_fields(&mut fields, o);
            }
            (t.path.clone(), fields)
        })
        .collect();
    let mut m = TagModel::new(files);
    if mode != WhenUnwritable::Never {
        for i in to_library {
            m.set_external(i, tracks[i].subsong);
        }
    }
    m
}

/// The line under the fields (Faz 47): the selection's values that the
/// library keeps.
fn external_note(m: &TagModel, tracks: &[Arc<TrackInfo>], ext: &ExternalTags) -> Option<String> {
    let n = m.external_count();
    if n > 0 {
        return Some(crate::tn!(
            "dialog.properties.external",
            n as u64,
            count = n
        ));
    }
    tracks
        .iter()
        .any(|t| ext.get(&t.path, t.subsong).is_some())
        .then(|| crate::t!("dialog.properties.external_values").to_string())
}

/// Paths the tag reader should read for `tracks`.
pub fn paths_to_read(tracks: &[Arc<TrackInfo>]) -> Vec<String> {
    tracks
        .iter()
        .filter(|t| taggable(t))
        .map(|t| t.path.clone())
        .collect()
}

impl PropertiesWindow {
    pub fn open(
        owner: WindowId,
        env: &Env,
        tracks: Vec<Arc<TrackInfo>>,
        seq: u64,
    ) -> Option<PropertiesWindow> {
        let d = DialogWin::create(
            owner,
            t!("dialog.properties.title"),
            (560, 520),
            (480, 400),
            true,
            env.t,
        )?;
        let details = detail_rows(&tracks);
        let mut w = PropertiesWindow {
            d,
            tracks,
            seq,
            model: None,
            details,
            tab: 0,
            tab_hover: None,
            sel: None,
            scroll: [0, 0],
            edit: None,
            editing: None,
            error: None,
            note: None,
            bottom: Buttons::new(&bottom_labels(), Some(0)),
            fields: Buttons::new(&field_labels(), None),
            tools: Buttons::new(&[tools_label()], None),
            menu: None,
            focus: Focus::Table,
            cues: false,
            thumb_drag: None,
            thumb_hover: false,
            l: Layout::default(),
        };
        w.update_enabled();
        w.layout(env);
        w.d.win.show(window::Show::Normal);
        w.d.win.focus();
        Some(w)
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    /// The Tools popup window, while open.
    pub fn popup(&self) -> Option<WindowId> {
        self.menu.as_ref().map(|m| m.win())
    }

    pub fn activate(&self) {
        self.d.win.bring_to_front();
    }

    /// Edits not applied yet.
    pub fn is_dirty(&self) -> bool {
        self.model.as_ref().is_some_and(|m| m.is_dirty())
    }

    pub fn retheme(&mut self, env: &Env) {
        let s = self.d.scale;
        if let Some(e) = self.edit.as_mut() {
            style_edit(e, self.d.win, env.t, s, env.t.control_bg);
        }
        self.d.retheme(env.t);
        self.relabel(env);
    }

    /// The interface language changed (§18): the window title (a native text,
    /// set at creation), the Details rows, and a new layout since the button
    /// widths follow their texts. Everything else is read at paint time. Also
    /// done by [`Self::retheme`].
    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(t!("dialog.properties.title"));
        self.details = detail_rows(&self.tracks);
        self.layout(env);
        self.d.win.invalidate();
    }

    /// The tag reader answered read request `seq`; `ext` and `mode`: the
    /// external tags and what happens to edits of files that cannot be
    /// tagged (Faz 47).
    pub fn set_fields(
        &mut self,
        env: &Env,
        seq: u64,
        read: Vec<(String, Result<Fields, String>)>,
        ext: &ExternalTags,
        mode: WhenUnwritable,
    ) {
        if seq != self.seq || self.model.is_some() {
            return;
        }
        let m = model_for(&self.tracks, read, ext, mode);
        self.note = external_note(&m, &self.tracks, ext);
        self.model = Some(m);
        if self.sel.is_none() {
            self.sel = Some(0);
        }
        self.update_enabled();
        self.layout(env);
        self.d.win.invalidate();
    }

    /// Files of the window that can be written (for Format from file name).
    fn writable_paths(&self) -> Vec<String> {
        self.model
            .as_ref()
            .map(|m| {
                m.files
                    .iter()
                    .filter(|f| f.writable)
                    .map(|f| f.path.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The pattern chosen in Format from file name.
    pub fn apply_pattern(&mut self, env: &Env, pattern: &str) {
        let Ok(p) = crate::tags::filename::parse_pattern(pattern) else {
            return;
        };
        if let Some(m) = self.model.as_mut() {
            m.format_from_file_name(&p);
        }
        self.update_enabled();
        self.layout(env);
        self.d.win.invalidate();
    }

    fn writable(&self) -> bool {
        self.model.as_ref().is_some_and(|m| m.writable())
    }

    fn row_count(&self) -> usize {
        match self.tab {
            0 => {
                self.model.as_ref().map(|m| m.row_count()).unwrap_or(0)
                    + usize::from(self.editing == Some(Editing::NewName))
            }
            _ => self.details.len(),
        }
    }

    fn update_enabled(&mut self) {
        let w = self.writable();
        let can_remove = w
            && self
                .sel
                .zip(self.model.as_ref())
                .is_some_and(|(r, m)| m.can_remove(r));
        self.fields.disabled = vec![!w, !can_remove];
        self.tools.disabled = vec![!w];
        self.bottom.disabled = vec![false, false, !self.is_dirty()];
        if let Focus::Field(i) = self.focus {
            if self.fields.disabled.get(i).copied().unwrap_or(true) {
                self.focus = Focus::Table;
            }
        }
        if self.focus == Focus::Tools && !w {
            self.focus = Focus::Table;
        }
        if self.focus == Focus::Bottom(2) && self.bottom.disabled[2] {
            self.focus = Focus::Bottom(0);
        }
    }

    fn layout(&mut self, env: &Env) {
        self.l = compute_layout(
            env.gfx,
            (self.d.w, self.d.h),
            self.d.scale,
            self.tab,
            self.row_count(),
            &mut self.bottom,
            &mut self.fields,
            &mut self.tools,
        );
        self.clamp_scroll();
        self.place_edit();
    }

    fn row_h(&self) -> i32 {
        px(ROW_H, self.d.scale)
    }

    fn max_scroll(&self) -> i32 {
        (self.row_count() as i32 * self.row_h() - self.l.rows.h).max(0)
    }

    fn clamp_scroll(&mut self) {
        let max = self.max_scroll();
        let s = &mut self.scroll[self.tab.min(1)];
        *s = (*s).clamp(0, max);
    }

    fn set_scroll(&mut self, v: i32) {
        let max = self.max_scroll();
        let s = &mut self.scroll[self.tab.min(1)];
        let v = v.clamp(0, max);
        if *s != v {
            *s = v;
            self.place_edit();
            self.d.win.invalidate();
        }
    }

    fn ensure_visible(&mut self, row: usize) {
        let h = self.row_h();
        let top = row as i32 * h;
        let cur = self.scroll[self.tab.min(1)];
        if top < cur {
            self.set_scroll(top);
        } else if top + h > cur + self.l.rows.h {
            self.set_scroll(top + h - self.l.rows.h);
        }
    }

    fn row_rect(&self, row: usize) -> Rect {
        let h = self.row_h();
        let y = self.l.rows.y + row as i32 * h - self.scroll[self.tab.min(1)];
        Rect::new(self.l.rows.x, y, self.l.rows.w, h)
    }

    fn row_at(&self, x: i32, y: i32) -> Option<usize> {
        if !self.l.rows.contains(x, y) {
            return None;
        }
        let i = (y - self.l.rows.y + self.scroll[self.tab.min(1)]) / self.row_h();
        let i = usize::try_from(i).ok()?;
        (i < self.row_count()).then_some(i)
    }

    fn thumb(&self) -> Option<Rect> {
        let sb = self.l.sb?;
        thumb_rect(
            sb,
            (self.row_count() as i32 * self.row_h()) as u64,
            self.l.rows.h,
            self.scroll[self.tab.min(1)] as i64,
            true,
            self.d.scale,
        )
    }

    // ----- in-place editing ---------------------------------------------

    /// The rectangle of the cell being edited (client pixels).
    fn edit_cell(&self) -> Option<Rect> {
        let r = match self.editing? {
            Editing::Value(row) => {
                let r = self.row_rect(row);
                Rect::new(r.x + self.l.name_w, r.y, r.w - self.l.name_w, r.h)
            }
            Editing::NewName => {
                let row = self.model.as_ref().map(|m| m.row_count()).unwrap_or(0);
                let r = self.row_rect(row);
                Rect::new(r.x, r.y, self.l.name_w, r.h)
            }
        };
        Some(r)
    }

    fn place_edit(&self) {
        let (Some(e), Some(cell)) = (&self.edit, self.edit_cell()) else {
            return;
        };
        let visible = cell.y >= self.l.rows.y && cell.bottom() <= self.l.rows.bottom();
        e.set_rect(cell.inset_all(1));
        e.show(visible);
    }

    fn begin(&mut self, env: &Env, what: Editing, text: &str) {
        if !self.writable() {
            return;
        }
        self.end_edit(true);
        self.editing = Some(what);
        if let Editing::Value(row) = what {
            self.sel = Some(row);
        }
        let row = match what {
            Editing::Value(r) => r,
            Editing::NewName => self.model.as_ref().map(|m| m.row_count()).unwrap_or(0),
        };
        self.layout(env);
        self.ensure_visible(row);
        let s = self.d.scale;
        let Some(cell) = self.edit_cell() else {
            return;
        };
        if self.edit.is_none() {
            let font_px = (crate::ui::draw::BASE_PX * s).round() as i32;
            match Edit::create(self.d.win, EDIT_ID, cell.inset_all(1), false, font_px) {
                Ok(mut e) => {
                    style_edit(&mut e, self.d.win, env.t, s, env.t.control_bg);
                    e.set_limit(4096);
                    self.edit = Some(e);
                }
                Err(e) => {
                    crate::log_error!("properties edit box: {e}");
                    self.editing = None;
                    return;
                }
            }
        }
        if let Some(e) = &self.edit {
            e.set_margins(px(CELL_PAD, s) - 1, px(CELL_PAD, s) - 1);
            e.set_text(text);
            e.select_all();
        }
        self.place_edit();
        if let Some(e) = &self.edit {
            e.show(true);
            e.focus();
        }
        self.error = None;
        self.focus = Focus::Table;
        self.d.win.invalidate();
    }

    fn begin_value(&mut self, env: &Env, row: usize) {
        let text = match self.model.as_ref() {
            Some(m) if row < m.row_count() => {
                let text = m.edit_text(row);
                // The model keeps the English marker; the box shows it translated.
                if text == props::MULTIPLE && m.rows().get(row).is_some_and(|r| r.multiple) {
                    props::multiple().to_string()
                } else {
                    text
                }
            }
            _ => return,
        };
        self.begin(env, Editing::Value(row), &text);
    }

    /// Ends in-place editing, keeping (`commit`) or dropping the text. A new
    /// field's name goes on to its value.
    fn end_edit(&mut self, commit: bool) -> Option<usize> {
        let what = self.editing.take()?;
        let text = self.edit.as_ref().map(|e| e.text()).unwrap_or_default();
        if let Some(e) = &self.edit {
            let had_focus = e.has_focus();
            e.show(false);
            if had_focus {
                self.d.win.focus();
            }
        }
        let mut next = None;
        if commit {
            if let Some(m) = self.model.as_mut() {
                match what {
                    Editing::Value(row) => {
                        // An unchanged translated «multiple values» keeps the
                        // files' values, as the English marker does.
                        let multiple = m.rows().get(row).is_some_and(|r| r.multiple);
                        let text = if multiple && text.trim() == props::multiple() {
                            props::MULTIPLE
                        } else {
                            text.as_str()
                        };
                        if let Err(e) = m.set_text(row, text) {
                            self.error = Some(e);
                        }
                    }
                    // A standard field typed with its translated name is that
                    // field ("Sanatçı" → Artist).
                    Editing::NewName if !text.trim().is_empty() => {
                        match m.add_field(props::field_from_label(&text).unwrap_or(&text)) {
                            Ok(row) => {
                                self.sel = Some(row);
                                next = Some(row);
                            }
                            Err(e) => self.error = Some(e),
                        }
                    }
                    Editing::NewName => {}
                }
            }
        }
        self.update_enabled();
        self.d.win.invalidate();
        next
    }

    /// Ends editing; a named new field goes on to edit its value.
    fn finish_edit(&mut self, env: &Env, commit: bool) {
        if let Some(row) = self.end_edit(commit) {
            self.layout(env);
            self.begin_value(env, row);
        } else {
            self.layout(env);
        }
    }

    // ----- commands -----------------------------------------------------

    fn add_field(&mut self, env: &Env) {
        self.tab = 0;
        self.begin(env, Editing::NewName, "");
    }

    fn remove_field(&mut self, env: &Env) {
        let Some(row) = self.sel else {
            return;
        };
        if !self.writable() {
            return;
        }
        if let Some(m) = self.model.as_mut() {
            if !m.can_remove(row) {
                return;
            }
            m.remove_field(row);
            let n = m.row_count();
            self.sel = (n > 0).then(|| row.min(n - 1));
        }
        self.update_enabled();
        self.layout(env);
        self.d.win.invalidate();
    }

    fn tool(&mut self, env: &Env, cmd: Cmd, out: &mut Vec<Action>) {
        // The result shows on the Metadata tab.
        self.set_tab(env, 0);
        match cmd {
            Cmd::AutoTrackNumber => {
                if let Some(m) = self.model.as_mut() {
                    m.auto_track_number();
                }
            }
            Cmd::FormatFromFileName => {
                let paths = self.writable_paths();
                if !paths.is_empty() {
                    out.push(Action::OpenFormat(paths));
                }
            }
            Cmd::Capitalize => {
                let sel = self.sel;
                if let Some(m) = self.model.as_mut() {
                    m.capitalize(sel);
                }
            }
            _ => {}
        }
        self.update_enabled();
        self.layout(env);
        self.d.win.invalidate();
    }

    fn open_tools(&mut self, env: &Env, keyboard: bool) {
        if self.tools.disabled.first().copied().unwrap_or(true) {
            return;
        }
        let Some(anchor) = self.tools.rects.first().copied() else {
            return;
        };
        let menu = Menu::new(vec![
            Item::cmd(
                t!("dialog.properties.auto_track_number"),
                Cmd::AutoTrackNumber,
            ),
            Item::cmd(
                t!("dialog.properties.format_from_file_name"),
                Cmd::FormatFromFileName,
            ),
            Item::cmd(t!("dialog.properties.capitalize"), Cmd::Capitalize),
        ]);
        self.end_edit(true);
        self.layout(env);
        self.menu = DialogMenu::open(self.d.win, menu, anchor, keyboard, env, self.d.scale);
        self.tools.pressed = None;
        self.d.win.invalidate();
    }

    fn close_menu(&mut self) {
        if let Some(m) = self.menu.take() {
            m.close();
        }
        self.d.win.invalidate();
    }

    /// OK / Apply: the edits go to the tag writer.
    fn apply(&mut self, env: &Env, out: &mut Vec<Action>) {
        self.end_edit(true);
        if let Some(m) = self.model.as_mut() {
            let edits = m.edits();
            let stored = m.external_edits();
            if !edits.is_empty() {
                out.push(Action::WriteTags(edits));
            }
            if !stored.is_empty() {
                out.push(Action::StoreExternal(stored));
            }
            if m.is_dirty() {
                m.mark_applied();
            }
            let n = m.row_count();
            self.sel = self.sel.map(|r| r.min(n.saturating_sub(1)));
        }
        self.update_enabled();
        self.layout(env);
        self.d.win.invalidate();
    }

    fn press_bottom(&mut self, env: &Env, i: usize, out: &mut Vec<Action>) {
        match i {
            0 => {
                self.apply(env, out);
                out.push(Action::Close);
            }
            1 => out.push(Action::Close),
            _ => self.apply(env, out),
        }
    }

    fn press_field(&mut self, env: &Env, i: usize) {
        match i {
            0 => self.add_field(env),
            _ => self.remove_field(env),
        }
    }

    fn set_tab(&mut self, env: &Env, tab: usize) {
        if tab != self.tab && tab < TAB_COUNT {
            self.end_edit(true);
            self.tab = tab;
            self.layout(env);
            self.d.win.invalidate();
        }
    }

    fn focus_order(&self) -> Vec<Focus> {
        let mut order = vec![Focus::Table];
        if self.tab == 0 {
            for i in 0..self.fields.labels.len() {
                if !self.fields.disabled.get(i).copied().unwrap_or(true) {
                    order.push(Focus::Field(i));
                }
            }
        }
        if !self.tools.disabled.first().copied().unwrap_or(true) {
            order.push(Focus::Tools);
        }
        for i in 0..self.bottom.labels.len() {
            if !self.bottom.disabled.get(i).copied().unwrap_or(false) {
                order.push(Focus::Bottom(i));
            }
        }
        order
    }

    fn next_focus(&mut self, back: bool) {
        self.cues = true;
        let order = self.focus_order();
        let n = order.len();
        let cur = order.iter().position(|&f| f == self.focus).unwrap_or(0);
        self.focus = order[if back {
            (cur + n - 1) % n
        } else {
            (cur + 1) % n
        }];
        self.d.win.invalidate();
    }

    fn move_sel(&mut self, to: i64) {
        if self.tab != 0 {
            // Details: the keys scroll.
            let h = self.row_h();
            let cur = self.scroll[1];
            self.set_scroll(match to {
                i64::MIN => 0,
                i64::MAX => i32::MAX,
                d => cur + d as i32 * h,
            });
            return;
        }
        let n = self.model.as_ref().map(|m| m.row_count()).unwrap_or(0);
        if n == 0 {
            return;
        }
        let cur = self.sel.unwrap_or(0) as i64;
        let next = match to {
            i64::MIN => 0,
            i64::MAX => n as i64 - 1,
            d => (cur + d).clamp(0, n as i64 - 1),
        } as usize;
        self.sel = Some(next);
        self.ensure_visible(next);
        self.update_enabled();
        self.d.win.invalidate();
    }

    fn page_rows(&self) -> i64 {
        (self.l.rows.h / self.row_h()).max(1) as i64
    }

    pub fn on_event(&mut self, env: &Env, ev: Event, out: &mut Vec<Action>) -> Option<isize> {
        if let Some(m) = self.menu.as_mut() {
            if let Some(o) = m.on_event(env, &ev) {
                match o {
                    Outcome::Invoke(cmd) => {
                        self.close_menu();
                        self.tool(env, cmd, out);
                    }
                    Outcome::Close => self.close_menu(),
                    _ => {}
                }
                return Some(0);
            }
        }
        match ev {
            Event::Paint => {
                self.paint(env);
                Some(0)
            }
            Event::Size {
                w, h, minimized, ..
            } => {
                if !minimized {
                    self.close_menu();
                    self.d.resized(w, h);
                    self.layout(env);
                }
                Some(0)
            }
            Event::DpiChanged { dpi } => {
                self.d.scale = dpi as f32 / 96.0;
                self.retheme(env);
                if let Some(e) = self.edit.as_mut() {
                    e.set_font_px((crate::ui::draw::BASE_PX * dpi as f32 / 96.0).round() as i32);
                }
                self.layout(env);
                None
            }
            Event::Command {
                id: EDIT_ID, code, ..
            } => {
                // Focus notifications arrive after the handler that moved the
                // focus: a box that has the focus again (the next cell's editor)
                // keeps editing.
                let refocused = self.edit.as_ref().is_some_and(|e| e.has_focus());
                if code == EN_KILLFOCUS && self.editing.is_some() && !refocused {
                    self.finish_edit(env, true);
                }
                Some(0)
            }
            Event::EditKey { vk, mods, .. } => match vk {
                VK_RETURN => {
                    self.finish_edit(env, true);
                    Some(0)
                }
                VK_ESCAPE => {
                    self.finish_edit(env, false);
                    Some(0)
                }
                VK_TAB if !mods.ctrl => {
                    self.finish_edit(env, true);
                    Some(0)
                }
                _ => None,
            },
            Event::KeyDown { vk, mods, .. } => {
                match vk {
                    VK_ESCAPE => out.push(Action::Close),
                    VK_TAB if mods.ctrl => {
                        let next = if mods.shift {
                            (self.tab + TAB_COUNT - 1) % TAB_COUNT
                        } else {
                            (self.tab + 1) % TAB_COUNT
                        };
                        self.set_tab(env, next);
                    }
                    VK_PRIOR | VK_NEXT if mods.ctrl => {
                        let next = if vk == VK_PRIOR {
                            (self.tab + TAB_COUNT - 1) % TAB_COUNT
                        } else {
                            (self.tab + 1) % TAB_COUNT
                        };
                        self.set_tab(env, next);
                    }
                    VK_TAB => self.next_focus(mods.shift),
                    VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT | VK_HOME | VK_END
                        if self.focus == Focus::Table =>
                    {
                        let page = self.page_rows();
                        self.move_sel(match vk {
                            VK_UP => -1,
                            VK_DOWN => 1,
                            VK_PRIOR => -page,
                            VK_NEXT => page,
                            VK_HOME => i64::MIN,
                            _ => i64::MAX,
                        });
                    }
                    VK_F2 if self.tab == 0 => {
                        if let Some(row) = self.sel {
                            self.begin_value(env, row);
                        }
                    }
                    VK_DELETE if self.tab == 0 && self.focus == Focus::Table => {
                        self.remove_field(env)
                    }
                    VK_RETURN | VK_SPACE => match self.focus {
                        Focus::Bottom(i) => self.press_bottom(env, i, out),
                        Focus::Field(i) => self.press_field(env, i),
                        Focus::Tools => self.open_tools(env, true),
                        Focus::Table if vk == VK_RETURN => self.press_bottom(env, 0, out),
                        Focus::Table => {}
                    },
                    _ => {}
                }
                Some(0)
            }
            Event::Wheel { delta, .. } => {
                let lines = window::wheel_scroll_lines().clamp(1, 20) as i32;
                let step = delta * lines * self.row_h() / 120;
                let cur = self.scroll[self.tab.min(1)];
                self.set_scroll(cur - step);
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                if let Some((grab, s0)) = self.thumb_drag {
                    let (Some(sb), Some(th)) = (self.l.sb, self.thumb()) else {
                        return Some(0);
                    };
                    let track = (sb.h - th.h).max(1);
                    let v =
                        s0 + ((y - grab) as i64 * self.max_scroll() as i64 / track as i64) as i32;
                    self.set_scroll(v);
                    return Some(0);
                }
                let mut changed = self.bottom.hover_at(x, y);
                changed |= self.tools.hover_at(x, y);
                if self.tab == 0 {
                    changed |= self.fields.hover_at(x, y);
                }
                let th = self.thumb().is_some_and(|r| r.contains(x, y));
                changed |= std::mem::replace(&mut self.thumb_hover, th) != th;
                let tab = self.l.tab_rects.iter().position(|r| r.contains(x, y));
                changed |= std::mem::replace(&mut self.tab_hover, tab) != tab;
                if changed {
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseLeave => {
                self.bottom.hover = None;
                self.fields.hover = None;
                self.tools.hover = None;
                self.tab_hover = None;
                self.thumb_hover = false;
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
                self.mouse_down(env, x, y, double);
                Some(0)
            }
            Event::MouseUp {
                button: MouseButton::Left,
                x,
                y,
                ..
            } => {
                window::WindowId::release_capture();
                self.thumb_drag = None;
                if let Some(i) = self.bottom.release(x, y) {
                    self.press_bottom(env, i, out);
                }
                if let Some(i) = self.fields.release(x, y) {
                    self.press_field(env, i);
                }
                self.tools.pressed = None;
                self.d.win.invalidate();
                Some(0)
            }
            Event::CaptureLost => {
                self.bottom.pressed = None;
                self.fields.pressed = None;
                self.tools.pressed = None;
                self.thumb_drag = None;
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

    fn mouse_down(&mut self, env: &Env, x: i32, y: i32, double: bool) {
        if let Some(i) = self.l.tab_rects.iter().position(|r| r.contains(x, y)) {
            self.set_tab(env, i);
            self.d.win.focus();
            return;
        }
        if let Some(i) = self.bottom.at(x, y) {
            self.bottom.pressed = Some(i);
            self.bottom.hover = Some(i);
            self.focus = Focus::Bottom(i);
            self.d.win.focus();
            self.d.win.set_capture();
            self.d.win.invalidate();
            return;
        }
        if self.tab == 0 {
            if let Some(i) = self.fields.at(x, y) {
                self.fields.pressed = Some(i);
                self.fields.hover = Some(i);
                self.focus = Focus::Field(i);
                self.d.win.focus();
                self.d.win.set_capture();
                self.d.win.invalidate();
                return;
            }
        }
        if self.tools.at(x, y).is_some() {
            self.focus = Focus::Tools;
            self.d.win.focus();
            self.open_tools(env, false);
            return;
        }
        if let (Some(sb), Some(th)) = (self.l.sb, self.thumb()) {
            if th.contains(x, y) {
                self.thumb_drag = Some((y, self.scroll[self.tab.min(1)]));
                self.d.win.set_capture();
                return;
            }
            if sb.contains(x, y) {
                let page = self.l.rows.h - self.row_h();
                let cur = self.scroll[self.tab.min(1)];
                self.set_scroll(if y < th.y { cur - page } else { cur + page });
                return;
            }
        }
        if self.l.rows.contains(x, y) {
            self.focus = Focus::Table;
            self.d.win.focus();
            if self.tab == 0 {
                let n = self.model.as_ref().map(|m| m.row_count()).unwrap_or(0);
                match self.row_at(x, y).filter(|&r| r < n) {
                    Some(row) => {
                        self.sel = Some(row);
                        self.update_enabled();
                        if double {
                            self.begin_value(env, row);
                        }
                    }
                    None => {
                        self.end_edit(true);
                    }
                }
            }
            self.d.win.invalidate();
        }
    }

    fn paint(&mut self, env: &Env) {
        let table_focus = self.d.win.has_focus() && self.focus == Focus::Table;
        let p = Paint {
            l: &self.l,
            tab: self.tab,
            tab_hover: self.tab_hover,
            rows: self.model.as_ref().map(|m| m.rows()),
            writable: self.writable(),
            details: &self.details,
            sel: self.sel,
            table_focus,
            cues: self.cues,
            scroll: self.scroll[self.tab.min(1)],
            editing: self.editing,
            thumb: self.thumb(),
            thumb_state: if self.thumb_drag.is_some() {
                ScrollState::Drag
            } else if self.thumb_hover {
                ScrollState::Hover
            } else {
                ScrollState::Normal
            },
            error: self.error.as_deref().or(self.note.as_deref()),
            bottom: &self.bottom,
            fields: &self.fields,
            tools: &self.tools,
            tools_open: self.menu.is_some(),
            focus: if self.cues && self.d.win.has_focus() {
                Some(self.focus)
            } else {
                None
            },
            size: (self.d.w, self.d.h),
            scale: self.d.scale,
        };
        let PropertiesWindow { d, .. } = self;
        d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }

    /// Paints the Tools popup.
    pub fn paint_popup(&mut self, env: &Env) {
        if let Some(m) = self.menu.as_mut() {
            m.paint(env);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_layout(
    gfx: &Gfx,
    (w, h): (i32, i32),
    s: f32,
    tab: usize,
    rows: usize,
    bottom: &mut Buttons,
    fields: &mut Buttons,
    tools: &mut Buttons,
) -> Layout {
    let pad = px(PAD, s);
    let bh = px(BUTTON_H, s);
    let gap = px(BUTTON_GAP, s);
    let measure = |t: &str| gfx.measure(t, crate::ui::draw::font(s, crate::ui::draw::W_REGULAR));
    let tabs = Rect::new(pad, pad, (w - 2 * pad).max(0), px(TAB_H, s));
    let labels = tab_labels();
    let tab_rects = tabs::tab_rects(TabStyle::A, tabs, s, &labels, tab, &measure);
    let row = Rect::new(pad, h - pad - bh, (w - 2 * pad).max(0), bh);
    bottom.labels = bottom_labels().to_vec();
    bottom.layout(gfx, row, s);
    tools.labels = vec![tools_label()];
    let tw = controls::button_width(gfx, tools_label(), s);
    tools.rects = vec![Rect::new(pad, row.y, tw, bh)];
    let top = tabs.bottom() - 1;
    let (table_bottom, error) = if tab == 0 {
        let fy = row.y - px(12, s) - bh;
        let mut x = pad;
        fields.labels = field_labels().to_vec();
        fields.rects = fields
            .labels
            .iter()
            .map(|l| {
                let bw = controls::button_width(gfx, l, s);
                let r = Rect::new(x, fy, bw, bh);
                x += bw + gap;
                r
            })
            .collect();
        let ex = x - gap + px(12, s);
        (fy - px(8, s), Rect::new(ex, fy, (w - pad - ex).max(0), bh))
    } else {
        fields.rects = Vec::new();
        (row.y - px(12, s), Rect::default())
    };
    let table = Rect::new(pad, top, (w - 2 * pad).max(0), (table_bottom - top).max(0));
    let inner = table.inset_all(1);
    let header = Rect::new(inner.x, inner.y, inner.w, px(HEADER_H, s).min(inner.h));
    let body = Rect::new(
        inner.x,
        header.bottom(),
        inner.w,
        (inner.bottom() - header.bottom()).max(0),
    );
    let content = rows as i32 * px(ROW_H, s);
    let (rows_r, sb) = if content > body.h {
        let sw = px(SCROLL_W, s);
        (
            Rect::new(body.x, body.y, (body.w - sw).max(0), body.h),
            Some(Rect::new(body.right() - sw, body.y, sw, body.h)),
        )
    } else {
        (body, None)
    };
    let name_w = px(NAME_W, s).min(rows_r.w * 2 / 5);
    Layout {
        tabs,
        tab_rects,
        table,
        header,
        rows: rows_r,
        sb,
        name_w,
        error,
    }
}

/// Everything the window draws (shared by the window and snapshot mode).
struct Paint<'a> {
    l: &'a Layout,
    tab: usize,
    tab_hover: Option<usize>,
    /// Metadata rows; `None` while the tags are being read.
    rows: Option<Vec<RowView>>,
    writable: bool,
    details: &'a [PropRow],
    sel: Option<usize>,
    table_focus: bool,
    cues: bool,
    scroll: i32,
    editing: Option<Editing>,
    thumb: Option<Rect>,
    thumb_state: ScrollState,
    error: Option<&'a str>,
    bottom: &'a Buttons,
    fields: &'a Buttons,
    tools: &'a Buttons,
    tools_open: bool,
    focus: Option<Focus>,
    size: (i32, i32),
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let s = p.scale;
    let cx = Ctx::new(c, t, s);
    let l = p.l;
    c.fill(Rect::new(0, 0, p.size.0, p.size.1), t.chrome_bg);
    let labels = tab_labels();
    tabs::draw(
        &cx,
        TabStyle::A,
        l.tabs,
        &l.tab_rects,
        &labels,
        p.tab,
        p.tab_hover,
    );
    // Table: frame, header, rows.
    c.fill(l.table, t.surface);
    c.frame(l.table, t.line, 1);
    // The active tab opens into the table.
    if let Some(r) = l.tab_rects.get(p.tab) {
        c.hline(r.x + 1, l.table.y, (r.w - 2).max(0), t.surface);
    }
    let pad = px(CELL_PAD, s);
    let header = l.header;
    c.fill(header, t.header_bg);
    c.hline(header.x, header.bottom() - 1, header.w, t.line_header);
    c.vline(
        header.x + l.name_w - 1,
        header.y,
        header.h - 1,
        t.line_header,
    );
    cx.text(
        t!("props.name"),
        Rect::new(
            header.x + pad,
            header.y,
            (l.name_w - 2 * pad).max(0),
            header.h - 1,
        ),
        t.text_header,
    );
    cx.text(
        t!("props.value"),
        Rect::new(
            header.x + l.name_w + pad,
            header.y,
            (header.w - l.name_w - 2 * pad).max(0),
            header.h - 1,
        ),
        t.text_header,
    );
    let body = Rect::new(
        l.table.x + 1,
        header.bottom(),
        (l.table.w - 2).max(0),
        l.rows.h,
    );
    c.push_clip(body);
    let row_h = px(ROW_H, s);
    if p.tab == 0 {
        match &p.rows {
            None => {
                let hint = Rect::new(
                    l.rows.x + pad,
                    l.rows.y + px(8, s),
                    (l.rows.w - 2 * pad).max(0),
                    px(16, s),
                );
                cx.text(t!("dialog.properties.reading"), hint, t.text_secondary);
            }
            Some(rows) => {
                for (i, r) in rows.iter().enumerate() {
                    let y = l.rows.y + i as i32 * row_h - p.scroll;
                    if y + row_h <= l.rows.y || y >= l.rows.bottom() {
                        continue;
                    }
                    let rr = Rect::new(l.rows.x, y, l.rows.w, row_h);
                    let selected = p.sel == Some(i);
                    let editing_this = p.editing == Some(Editing::Value(i));
                    if selected {
                        let bg = if p.table_focus && !editing_this {
                            t.selection
                        } else {
                            t.selection_inactive
                        };
                        c.fill(rr, bg);
                    }
                    let (name_c, value_c) = if selected && p.table_focus && !editing_this {
                        (t.selection_text, t.selection_text)
                    } else if !p.writable {
                        (t.text_disabled, t.text_disabled)
                    } else if r.multiple {
                        (t.text, t.text_secondary)
                    } else {
                        (t.text, t.text)
                    };
                    let nr = Rect::new(rr.x + pad, y, (l.name_w - 2 * pad).max(0), row_h);
                    cx.text(props::field_label(&r.name), nr, name_c);
                    let vr = Rect::new(
                        rr.x + l.name_w + pad,
                        y,
                        (rr.w - l.name_w - 2 * pad).max(0),
                        row_h,
                    );
                    if !editing_this {
                        let text = if r.multiple && r.text == props::MULTIPLE {
                            props::multiple()
                        } else {
                            r.text.as_str()
                        };
                        cx.text(text, vr, value_c);
                    }
                    if selected && p.cues && p.focus == Some(Focus::Table) {
                        c.dotted_frame(
                            rr,
                            if p.table_focus {
                                t.selection_text
                            } else {
                                t.text
                            },
                        );
                    }
                }
                if p.editing == Some(Editing::NewName) {
                    let y = l.rows.y + rows.len() as i32 * row_h - p.scroll;
                    let rr = Rect::new(l.rows.x, y, l.rows.w, row_h);
                    c.fill(rr, t.selection_inactive);
                }
                if let Some(e) = p.editing {
                    let row = match e {
                        Editing::Value(r) => r,
                        Editing::NewName => rows.len(),
                    };
                    let y = l.rows.y + row as i32 * row_h - p.scroll;
                    let cell = match e {
                        Editing::Value(_) => {
                            Rect::new(l.rows.x + l.name_w, y, l.rows.w - l.name_w, row_h)
                        }
                        Editing::NewName => Rect::new(l.rows.x, y, l.name_w, row_h),
                    };
                    c.fill(cell, t.control_bg);
                    c.frame(cell, t.accent, 1);
                }
            }
        }
    } else {
        for (i, r) in p.details.iter().enumerate() {
            let y = l.rows.y + i as i32 * row_h - p.scroll;
            if y + row_h <= l.rows.y || y >= l.rows.bottom() {
                continue;
            }
            match r {
                PropRow::Group(name) => {
                    let gr = Rect::new(l.rows.x, y, l.rows.w, row_h);
                    c.fill(gr, t.group_bg);
                    c.hline(gr.x, gr.bottom() - 1, gr.w, t.line_soft);
                    let tr = Rect::new(gr.x + pad, y, (gr.w - 2 * pad).max(0), row_h - 1);
                    c.text(name, tr, &cx.style_w(t.text, W_SEMIBOLD));
                }
                PropRow::Field(name, value) => {
                    let nr = Rect::new(l.rows.x + pad, y, (l.name_w - 2 * pad).max(0), row_h);
                    cx.text(name, nr, t.text_secondary);
                    let vr = Rect::new(
                        l.rows.x + l.name_w + pad,
                        y,
                        (l.rows.w - l.name_w - 2 * pad).max(0),
                        row_h,
                    );
                    cx.text(value, vr, t.text);
                }
            }
        }
    }
    c.pop_clip();
    if let Some(sb) = l.sb {
        draw_scrollbar(&cx, sb, p.thumb, p.thumb_state);
    }
    // Buttons.
    if p.tab == 0 {
        let focused = match p.focus {
            Some(Focus::Field(i)) => Some(i),
            _ => None,
        };
        p.fields.draw(&cx, focused);
        if let Some(e) = p.error {
            cx.text(e, l.error, t.text_secondary);
        }
    }
    if let Some(r) = p.tools.rects.first() {
        let look = ButtonLook {
            hover: p.tools.hover == Some(0) || p.tools_open,
            pressed: p.tools_open,
            focused: p.focus == Some(Focus::Tools),
            default: false,
            disabled: p.tools.disabled.first().copied().unwrap_or(false),
        };
        controls::draw_button(&cx, *r, tools_label(), look);
    }
    let focused = match p.focus {
        Some(Focus::Bottom(i)) => Some(i),
        _ => None,
    };
    p.bottom.draw(&cx, focused);
}

/// Snapshot mode (`--dialog properties[:Details]`, §20.2): the window for the
/// given tracks with their library information as the fields.
pub fn snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    tab: usize,
    tracks: &[Arc<TrackInfo>],
    writable: bool,
    external: bool,
) -> SysResult<BitmapTarget> {
    let (w, h) = (px(560, scale), px(520, scale));
    let mut model = TagModel::new(
        tracks
            .iter()
            .map(|t| {
                let mut f = fields_from_info(t);
                f.writable = writable;
                (t.path.clone(), f)
            })
            .collect(),
    );
    // Faz 47 (`--dialog properties-external`): files that cannot be tagged,
    // edited into the library.
    let note = if external {
        for (i, t) in tracks.iter().enumerate() {
            model.set_external(i, t.subsong);
        }
        external_note(&model, tracks, &ExternalTags::default())
    } else {
        None
    };
    let writable = writable || external;
    let details = detail_rows(tracks);
    let mut bottom = Buttons::new(&bottom_labels(), Some(0));
    let mut fields = Buttons::new(&field_labels(), None);
    let mut tools = Buttons::new(&[tools_label()], None);
    let tab = tab.min(1);
    let rows = if tab == 0 {
        model.row_count()
    } else {
        details.len()
    };
    let l = compute_layout(
        gfx,
        (w, h),
        scale,
        tab,
        rows,
        &mut bottom,
        &mut fields,
        &mut tools,
    );
    let can_remove = writable && model.can_remove(0);
    fields.disabled = vec![!writable, !can_remove];
    tools.disabled = vec![!writable];
    bottom.disabled = vec![false, false, true];
    let p = Paint {
        l: &l,
        tab,
        tab_hover: None,
        rows: Some(model.rows()),
        writable,
        details: &details,
        sel: Some(0),
        table_focus: true,
        cues: false,
        scroll: 0,
        editing: None,
        thumb: None,
        thumb_state: ScrollState::Normal,
        error: note.as_deref(),
        bottom: &bottom,
        fields: &fields,
        tools: &tools,
        tools_open: false,
        focus: None,
        size: (w, h),
        scale,
    };
    let target = gfx.bitmap_target(w as u32, h as u32)?;
    target.draw(gfx, |c| paint(c, t, &p))?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tags::fields::Field;

    fn track(path: &str, title: &str) -> Arc<TrackInfo> {
        Arc::new(TrackInfo {
            path: path.into(),
            title: title.into(),
            artist: "Mara Lind".into(),
            duration_ms: 60_000,
            size: 1_000_000,
            codec: "FLAC".into(),
            lossless: true,
            bits: 16,
            samplerate: 44_100,
            channels: 2,
            rg_track_gain: Some(-6.53),
            ..Default::default()
        })
    }

    #[test]
    fn details_skip_the_metadata_group_and_add_replaygain() {
        let rows = detail_rows(&[track("C:\\a.flac", "A")]);
        assert_eq!(rows.first(), Some(&PropRow::Group("Location")));
        assert!(rows.contains(&PropRow::Group("ReplayGain")));
        assert!(rows.contains(&PropRow::Field("Track gain", "-6.53 dB".into())));
        assert!(rows.contains(&PropRow::Field("Album gain", String::new())));
        let rows = detail_rows(&[track("C:\\a.flac", "A"), track("C:\\b.flac", "B")]);
        assert!(rows.contains(&PropRow::Field("Duration", "2:00 (2 tracks)".into())));
        assert!(detail_rows(&[]).is_empty());
    }

    #[test]
    fn the_model_keeps_selection_order_and_falls_back_to_library_info() {
        let a = track("C:\\a.flac", "A");
        let b = track("C:\\b.flac", "B");
        let cue = Arc::new(TrackInfo {
            end_ms: Some(5000),
            ..(*track("C:\\image.flac", "Region")).clone()
        });
        let tracks = vec![b.clone(), a.clone(), cue.clone()];
        assert_eq!(paths_to_read(&tracks), vec!["C:\\b.flac", "C:\\a.flac"]);
        let read = vec![
            (
                "C:\\A.FLAC".to_string(),
                Ok(Fields {
                    fields: vec![Field {
                        name: "Title".into(),
                        values: vec!["From file".into()],
                    }],
                    writable: true,
                }),
            ),
            ("C:\\b.flac".to_string(), Err("access denied".to_string())),
        ];
        let m = model_for(
            &tracks,
            read,
            &ExternalTags::default(),
            WhenUnwritable::Never,
        );
        let paths: Vec<&str> = m.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths, vec!["C:\\b.flac", "C:\\a.flac", "C:\\image.flac"]);
        let writable: Vec<bool> = m.files.iter().map(|f| f.writable).collect();
        assert_eq!(writable, vec![false, true, false]);
        assert!(m.writable());
    }

    /// Faz 47: the library's values lie over the files'; a file that cannot
    /// be tagged and a CUE track are edited into the library (with a note),
    /// unless the setting says "Don't save".
    #[test]
    fn files_that_cannot_be_tagged_are_edited_into_the_library() {
        let a = track("C:\\a.wav", "A");
        let b = track("C:\\b.flac", "B");
        let cue = Arc::new(TrackInfo {
            subsong: 2,
            start_ms: 5000,
            ..(*track("C:\\image.flac", "Region")).clone()
        });
        let tracks = vec![a.clone(), b.clone(), cue.clone()];
        let read = || {
            vec![
                (
                    "C:\\a.wav".to_string(),
                    Ok(Fields {
                        fields: vec![Field {
                            name: "Title".into(),
                            values: vec!["From file".into()],
                        }],
                        writable: false,
                    }),
                ),
                (
                    "C:\\b.flac".to_string(),
                    Ok(Fields {
                        fields: Vec::new(),
                        writable: true,
                    }),
                ),
            ]
        };
        let mut ext = ExternalTags::default();
        let mut o = crate::library::external::Overlay::new();
        o.insert("MOOD".into(), vec!["Calm".into()]);
        ext.set("c:\\A.WAV", 0, o);
        let mut m = model_for(&tracks, read(), &ext, WhenUnwritable::Library);
        assert_eq!(m.external_count(), 2);
        assert!(m.rows().iter().any(|r| r.name == "MOOD"));
        assert!(external_note(&m, &tracks, &ext).is_some_and(|n| n.contains("2 of these")));
        let row = m
            .rows()
            .iter()
            .position(|r| r.name == "Genre")
            .expect("genre");
        m.set_text(row, "Jazz").expect("set");
        let files = m.edits();
        let stored = m.external_edits();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].0, "C:\\b.flac");
        let keys: Vec<(&str, u32)> = stored.iter().map(|(p, s, _)| (p.as_str(), *s)).collect();
        assert_eq!(keys, vec![("C:\\a.wav", 0), ("C:\\image.flac", 2)]);
        assert!(m.is_dirty());
        m.mark_applied();
        assert!(!m.is_dirty());
        // Don't save: as before Faz 47, read-only (the note still tells of
        // the values the library has).
        let m = model_for(&tracks, read(), &ext, WhenUnwritable::Never);
        assert_eq!(m.external_count(), 0);
        let writable: Vec<bool> = m.files.iter().map(|f| f.writable).collect();
        assert_eq!(writable, vec![false, true, false]);
        assert_eq!(
            external_note(&m, &tracks, &ext).as_deref(),
            Some("Some values are stored in the library")
        );
        assert_eq!(external_note(&m, &tracks, &ExternalTags::default()), None);
    }
}

//! Bulk tag editor window (Faz 28; Library › Tagging › Bulk tag editor…, the
//! playlist's Tagging menu): an ordered list of operations over the selected
//! files' tags (set a value or a template, find and replace, change case,
//! number tracks, fill down, tags from the file name, tidy up spaces, copy,
//! swap and remove fields) with a live preview of every field that changes,
//! or the tags a MusicBrainz release proposes for the files. Apply writes
//! through the controller (a playing file waits for its track to end); Undo
//! writes the old values back while the window is open. The operations are
//! kept in `state.toml` `[bulk_tags]`; the state lives in [`Model`].

mod model;

pub use model::*;

use super::{style_edit, Action, DialogMenu, DialogWin, Env};
use crate::app::bulk_mb::{self, MbLookup};
use crate::app::commands::Cmd;
use crate::geom::{px, Color, Rect};
use crate::i18n;
use crate::library::track::TrackInfo;
use crate::net::http::Http;
use crate::sys::d2d::{BitmapTarget, Canvas, Gfx};
use crate::sys::edit::Edit;
use crate::sys::window::{self, Event, Mods, MouseButton, Poster, WindowId};
use crate::sys::SysResult;
use crate::t;
use crate::tags::fields::Fields;
use crate::tags::musicbrainz::ReleaseCandidate;
use crate::ui::draw::{Ctx, W_REGULAR, W_SEMIBOLD};
use crate::ui::menu::{Item as MenuItem, Menu, Outcome};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{
    self, ButtonLook, CheckLook, ComboLook, BUTTON_H, CHECK_BOX, EDIT_H,
};
use crate::ui::widgets::linelist::{LineList, Press};
use crate::ui::widgets::listview::draw_scrollbar;
use std::sync::Arc;

const SIZE: (i32, i32) = (900, 640);
const MIN: (i32, i32) = (760, 560);
const PAD: i32 = 12;
/// Heading lines (the window's and the preview's).
const HEAD_H: i32 = 20;
/// The operation list and editor, or the MusicBrainz search and candidates.
const TOP_H: i32 = 204;
const GAP: i32 = 6;
/// Between the operation list and the editor.
const COL_GAP: i32 = 16;
const LIST_MIN_W: i32 = 300;
const EDITOR_MIN_W: i32 = 340;
const LABEL_MIN_W: i32 = 84;
const COMBO_MAX_W: i32 = 260;
const CHECK_H: i32 = 22;
const CHECK_GAP: i32 = 18;
const LINE_H: i32 = 18;
/// A table's header row (with its line).
const TABLE_HEAD_H: i32 = 22;
const CELL_PAD: i32 = 6;
const TEXT_ID: u16 = 290;
const TEXT2_ID: u16 = 291;
const MB_ARTIST_ID: u16 = 292;
const MB_ALBUM_ID: u16 = 293;
const TEXT_MAX: usize = 1024;
const TERM_MAX: usize = 256;
const EN_CHANGE: u16 = 0x0300;
const EN_SETFOCUS: u16 = 0x0100;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_UP: u32 = 0x26;
const VK_DOWN: u32 = 0x28;
const VK_DELETE: u32 = 0x2E;
const VK_F4: u32 = 0x73;
/// The preview's columns (file, field, change) as fractions of its width.
const PREVIEW_COLS: [f32; 3] = [0.30, 0.18, 0.52];
/// The candidates' columns (title, artist, date, country, tracks).
const CAND_COLS: [f32; 5] = [0.34, 0.25, 0.13, 0.10, 0.18];

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Btn {
    Add,
    Remove,
    Up,
    Down,
    Search,
    Use,
    Discard,
    /// MusicBrainz… / Back to operations.
    Toggle,
    Apply,
    Undo,
    Close,
}

/// A control under the mouse.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Hit {
    Btn(Btn),
    Combo(Ctl),
    Flag(Flag),
    /// The MusicBrainz IDs check box.
    Ids,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Ops,
    Btn(Btn),
    Combo(Ctl),
    Text,
    Text2,
    Flag(Flag),
    MbArtist,
    MbAlbum,
    Cands,
    Ids,
    Preview,
}

/// What an open popup list belongs to.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum MenuFor {
    /// Add: the kinds of operation.
    Add,
    Combo(Ctl),
}

#[derive(Clone, Debug, Default)]
struct Layout {
    header: Rect,
    ops: Rect,
    buttons: Vec<(Btn, Rect)>,
    labels: Vec<(Rect, &'static str)>,
    combos: Vec<(Ctl, Rect)>,
    /// Edit frames of the operation's text boxes.
    text: Option<Rect>,
    text2: Option<Rect>,
    flags: Vec<(Flag, Rect)>,
    /// The operation's problems and help, under its controls.
    hint: Rect,
    mb_artist: Rect,
    mb_album: Rect,
    cands: Rect,
    ids: Rect,
    mb_status: Rect,
    preview_head: Rect,
    preview: Rect,
    notice: Rect,
}

pub struct BulkTagsDialog {
    pub d: DialogWin,
    m: Model,
    http: Option<Arc<dyn Http>>,
    poster: Option<Poster>,
    /// The MusicBrainz thread, started with the first search.
    mb: Option<MbLookup>,
    /// The tag read request this window waits for.
    seq: u64,
    text: Option<Edit>,
    text2: Option<Edit>,
    mb_artist: Option<Edit>,
    mb_album: Option<Edit>,
    ops_list: LineList,
    cands: LineList,
    preview: LineList,
    menu: Option<(DialogMenu, MenuFor)>,
    focus: Focus,
    /// Focus rectangles appear once the keyboard is used (as in Windows).
    cues: bool,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    l: Layout,
}

impl BulkTagsDialog {
    /// The window for `tracks` (taggable, in playlist order) starting with
    /// `ops`; it waits for tag read request `seq` ([`Self::set_fields`]).
    /// `http`: MusicBrainz lookups (none: offline); their answers wake
    /// `poster` with `APP_BULK_TAGS` ([`Self::poll`]).
    pub fn open(
        owner: WindowId,
        env: &Env,
        tracks: Vec<TrackInfo>,
        ops: Vec<OpEntry>,
        seq: u64,
        http: Option<Arc<dyn Http>>,
        poster: Option<Poster>,
    ) -> Option<BulkTagsDialog> {
        let d = DialogWin::create(owner, t!("dialog.bulk_tags.title"), SIZE, MIN, true, env.t)?;
        let m = Model::new(i18n::lang(), tracks, ops, http.is_some());
        let mut dlg = BulkTagsDialog {
            d,
            m,
            http,
            poster,
            mb: None,
            seq,
            text: None,
            text2: None,
            mb_artist: None,
            mb_album: None,
            ops_list: LineList::new(None),
            cands: LineList::new(None),
            preview: LineList::new(None),
            menu: None,
            focus: Focus::Ops,
            cues: false,
            hover: None,
            pressed: None,
            l: Layout::default(),
        };
        let s = dlg.d.scale;
        let boxes = [
            (TEXT_ID, TEXT_MAX),
            (TEXT2_ID, TEXT_MAX),
            (MB_ARTIST_ID, TERM_MAX),
            (MB_ALBUM_ID, TERM_MAX),
        ];
        for (id, limit) in boxes {
            let r = Rect::new(0, 0, px(100, s), px(18, s));
            match Edit::create(dlg.d.win, id, r, false, 12) {
                Ok(mut e) => {
                    style_edit(&mut e, dlg.d.win, env.t, s, env.t.control_bg);
                    e.set_limit(limit);
                    e.show(false);
                    match id {
                        TEXT_ID => dlg.text = Some(e),
                        TEXT2_ID => dlg.text2 = Some(e),
                        MB_ARTIST_ID => dlg.mb_artist = Some(e),
                        _ => dlg.mb_album = Some(e),
                    }
                }
                Err(e) => crate::log_error!("bulk tag editor box: {e}"),
            }
        }
        dlg.update(env);
        if let Some(i) = dlg.m.sel {
            dlg.ops_list.ensure_visible(i);
        }
        dlg.d.win.show(window::Show::Normal);
        dlg.d.win.focus();
        Some(dlg)
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    /// The operations (kept in `state.toml` when the window closes).
    pub fn ops(&self) -> &[OpEntry] {
        &self.m.ops
    }

    pub fn activate(&self) {
        self.d.win.bring_to_front();
        self.d.win.focus();
    }

    /// The open popup list's window.
    pub fn popup(&self) -> Option<WindowId> {
        self.menu.as_ref().map(|(m, _)| m.win())
    }

    pub fn paint_popup(&mut self, env: &Env) {
        if let Some((m, _)) = self.menu.as_mut() {
            m.paint(env);
        }
    }

    /// The theme or the interface language changed.
    pub fn retheme(&mut self, env: &Env) {
        self.close_menu();
        let s = self.d.scale;
        for e in [
            self.text.as_mut(),
            self.text2.as_mut(),
            self.mb_artist.as_mut(),
            self.mb_album.as_mut(),
        ]
        .into_iter()
        .flatten()
        {
            style_edit(e, self.d.win, env.t, s, env.t.control_bg);
        }
        self.d.retheme(env.t);
        self.m.lang = i18n::lang();
        self.m.rebuild_rows();
        self.d.win.set_title(t!("dialog.bulk_tags.title"));
        self.update(env);
    }

    /// The fields read for request `seq` (another request's are ignored).
    pub fn set_fields(
        &mut self,
        env: &Env,
        seq: u64,
        files: Vec<(String, Result<Fields, String>)>,
    ) {
        if !self.wants(seq) {
            return;
        }
        self.m.set_fields(files);
        self.update(env);
    }

    /// The window waits for tag read request `seq`.
    pub fn wants(&self, seq: u64) -> bool {
        seq == self.seq && self.m.items.is_none()
    }

    /// A tag write finished (any window's): failures of ours are put back.
    pub fn written(&mut self, env: &Env, results: &[(String, Result<TrackInfo, String>)]) {
        if self.m.written(results) {
            self.update(env);
        }
    }

    /// Files of the last write that the library keeps as external tags
    /// (Faz 47).
    pub fn stored(&mut self, env: &Env, n: usize) {
        if n > 0 {
            self.m.stored(n);
            self.update(env);
        }
    }

    /// `APP_BULK_TAGS`: the MusicBrainz thread has answers.
    pub fn poll(&mut self, env: &Env) {
        let answers = self.mb.as_ref().map(MbLookup::take).unwrap_or_default();
        let mut taken = false;
        for (seq, answer) in answers {
            taken |= self.m.answer(seq, answer);
        }
        if taken {
            self.cands.scroll_to(0);
            self.preview.scroll_to(0);
            self.update(env);
        }
    }

    fn layout(&mut self, env: &Env) {
        let s = self.d.scale;
        self.l = compute_layout(env.gfx, (self.d.w, self.d.h), s, &self.m);
        self.ops_list.set_rect(self.l.ops, s);
        self.cands.set_rect(table_rows(self.l.cands, s), s);
        self.preview.set_rect(table_rows(self.l.preview, s), s);
        let ops = self.m.mode == Mode::Ops;
        let place = |e: &Option<Edit>, r: Option<Rect>| {
            if let Some(e) = e {
                match r {
                    Some(r) => {
                        e.set_rect(controls::edit_child_rect(r, s));
                        e.show(true);
                    }
                    None => e.show(false),
                }
            }
        };
        place(&self.text, self.l.text.filter(|_| ops));
        place(&self.text2, self.l.text2.filter(|_| ops));
        place(&self.mb_artist, (!ops).then_some(self.l.mb_artist));
        place(&self.mb_album, (!ops).then_some(self.l.mb_album));
    }

    /// The text boxes show the model's texts.
    fn sync_edits(&self) {
        let sel = self.m.selected();
        let set = |e: &Option<Edit>, v: &str| {
            if let Some(e) = e {
                if e.text() != v {
                    e.set_text(v);
                }
            }
        };
        set(&self.text, sel.map_or("", |o| o.text.as_str()));
        set(&self.text2, sel.map_or("", |o| o.text2.as_str()));
        set(&self.mb_artist, &self.m.mb_artist);
        set(&self.mb_album, &self.m.mb_album);
    }

    fn sync_lists(&mut self) {
        self.ops_list.set_len(self.m.ops.len());
        self.ops_list.selected = self.m.sel;
        self.cands.set_len(self.m.candidates.len());
        self.cands.selected = self.m.cand_sel;
        self.preview.set_len(self.m.rows.len());
    }

    /// After a change of the model: layout, boxes, lists, focus, repaint.
    fn update(&mut self, env: &Env) {
        self.layout(env);
        self.sync_edits();
        self.sync_lists();
        self.fix_focus();
        self.d.win.invalidate();
    }

    fn enabled(&self, b: Btn) -> bool {
        enabled(&self.m, b)
    }

    fn press(&mut self, env: &Env, b: Btn, keyboard: bool, out: &mut Vec<Action>) {
        if !self.enabled(b) {
            return;
        }
        match b {
            Btn::Add => {
                self.open_menu(env, MenuFor::Add, keyboard);
                return;
            }
            Btn::Remove => {
                self.m.remove_selected();
            }
            Btn::Up | Btn::Down => {
                self.m.move_selected(b == Btn::Up);
            }
            Btn::Search => self.search(),
            Btn::Use => self.use_release(),
            Btn::Discard => self.m.discard(),
            Btn::Toggle => {
                let mode = match self.m.mode {
                    Mode::Ops => Mode::MusicBrainz,
                    Mode::MusicBrainz => Mode::Ops,
                };
                self.close_menu();
                self.m.set_mode(mode);
            }
            Btn::Apply => {
                if let Some(batch) = self.m.apply() {
                    out.push(Action::WriteTags(batch));
                }
            }
            Btn::Undo => {
                if let Some(batch) = self.m.undo() {
                    out.push(Action::WriteTags(batch));
                }
            }
            Btn::Close => {
                out.push(Action::Close);
                return;
            }
        }
        self.update(env);
        if let Some(i) = self.m.sel {
            self.ops_list.ensure_visible(i);
        }
    }

    fn ensure_lookup(&mut self) {
        if self.mb.is_none() {
            if let Some(http) = &self.http {
                self.mb = Some(MbLookup::start(
                    http.clone(),
                    bulk_mb::shared_limiter(),
                    self.poster,
                ));
            }
        }
    }

    fn search(&mut self) {
        if let Some((seq, req)) = self.m.search_request() {
            self.ensure_lookup();
            if let Some(mb) = &self.mb {
                mb.request(seq, req);
            }
        }
    }

    fn use_release(&mut self) {
        if let Some((seq, req)) = self.m.fetch_request() {
            self.ensure_lookup();
            if let Some(mb) = &self.mb {
                mb.request(seq, req);
            }
        }
    }

    fn toggle_flag(&mut self, env: &Env, f: Flag) {
        if self.m.toggle_flag(f) {
            self.update(env);
        }
    }

    fn toggle_ids(&mut self, env: &Env) {
        self.m.set_ids(!self.m.mb_ids);
        self.update(env);
    }

    fn btn_rect(&self, b: Btn) -> Option<Rect> {
        self.l
            .buttons
            .iter()
            .find(|(x, _)| *x == b)
            .map(|(_, r)| *r)
    }

    fn open_menu(&mut self, env: &Env, target: MenuFor, keyboard: bool) {
        if self.menu.is_some() {
            return;
        }
        let lang = self.m.lang;
        let (labels, cur, anchor) = match target {
            MenuFor::Add => (
                KINDS
                    .iter()
                    .map(|k| kind_label_in(lang, *k).to_string())
                    .collect::<Vec<_>>(),
                None,
                self.btn_rect(Btn::Add),
            ),
            MenuFor::Combo(ctl) => (
                self.m.combo_choices(ctl),
                self.m.combo_index(ctl),
                self.l
                    .combos
                    .iter()
                    .find(|(c, _)| *c == ctl)
                    .map(|(_, r)| *r),
            ),
        };
        let Some(anchor) = anchor else {
            return;
        };
        let items = labels
            .iter()
            .enumerate()
            .filter_map(|(i, label)| {
                let id = u16::try_from(i).ok()?;
                // `&` marks mnemonics in menu labels.
                let label = label.replace('&', "&&");
                Some(MenuItem::cmd(&label, Cmd::BulkChoice(id)).checked(cur == Some(i)))
            })
            .collect();
        let mut m = DialogMenu::open(
            self.d.win,
            Menu::new(items),
            anchor,
            keyboard,
            env,
            self.d.scale,
        );
        if keyboard {
            // The list opens on the entry shown.
            if let Some(level) = m.as_mut().and_then(|m| m.stack.levels.first_mut()) {
                level.hot = cur.or(Some(0));
            }
        }
        self.menu = m.map(|m| (m, target));
        self.d.win.invalidate();
    }

    fn close_menu(&mut self) {
        if let Some((m, _)) = self.menu.take() {
            m.close();
            self.d.win.invalidate();
        }
    }

    /// Entry `i` of the open list was picked.
    fn picked(&mut self, env: &Env, target: MenuFor, i: usize) {
        match target {
            MenuFor::Add => {
                if let Some(&k) = KINDS.get(i) {
                    self.m.add_op(k);
                }
            }
            MenuFor::Combo(ctl) => {
                self.m.choose(ctl, i);
            }
        }
        self.update(env);
        if let Some(i) = self.m.sel {
            self.ops_list.ensure_visible(i);
        }
    }

    /// Up / Down on a closed combo: the entry before / after.
    fn step_combo(&mut self, env: &Env, ctl: Ctl, down: bool) {
        let n = self.m.combo_choices(ctl).len();
        if n == 0 {
            return;
        }
        let next = match self.m.combo_index(ctl) {
            Some(i) if down => (i + 1).min(n - 1),
            Some(i) => i.saturating_sub(1),
            None => 0,
        };
        if self.m.choose(ctl, next) {
            self.update(env);
        }
    }

    fn edit(&self, f: Focus) -> Option<&Edit> {
        match f {
            Focus::Text => self.text.as_ref(),
            Focus::Text2 => self.text2.as_ref(),
            Focus::MbArtist => self.mb_artist.as_ref(),
            Focus::MbAlbum => self.mb_album.as_ref(),
            _ => None,
        }
    }

    fn edit_focus(id: u16) -> Focus {
        match id {
            TEXT_ID => Focus::Text,
            TEXT2_ID => Focus::Text2,
            MB_ARTIST_ID => Focus::MbArtist,
            _ => Focus::MbAlbum,
        }
    }

    /// A text box changed: the model follows.
    fn edit_changed(&mut self, env: &Env, id: u16) {
        let f = Self::edit_focus(id);
        let Some(text) = self.edit(f).map(Edit::text) else {
            return;
        };
        let changed = match f {
            Focus::Text | Focus::Text2 => {
                self.m.mode == Mode::Ops && self.m.set_text(f == Focus::Text2, &text)
            }
            Focus::MbArtist => {
                let changed = self.m.mb_artist != text;
                self.m.mb_artist = text;
                changed
            }
            _ => {
                let changed = self.m.mb_album != text;
                self.m.mb_album = text;
                changed
            }
        };
        if changed {
            self.sync_lists();
            self.d.win.invalidate();
        }
        let _ = env;
    }

    fn order(&self) -> Vec<Focus> {
        let mut o = Vec::new();
        let buttons = |o: &mut Vec<Focus>, list: &[Btn]| {
            o.extend(
                list.iter()
                    .filter(|b| self.enabled(**b))
                    .map(|b| Focus::Btn(*b)),
            );
        };
        match self.m.mode {
            Mode::Ops => {
                o.push(Focus::Ops);
                buttons(&mut o, &[Btn::Add, Btn::Remove, Btn::Up, Btn::Down]);
                if let Some(e) = self.m.selected() {
                    o.extend(e.kind.rows().iter().map(|c| match c {
                        Ctl::Text => Focus::Text,
                        Ctl::Text2 => Focus::Text2,
                        c => Focus::Combo(*c),
                    }));
                    o.extend(e.kind.flags().iter().map(|f| Focus::Flag(*f)));
                }
            }
            Mode::MusicBrainz => {
                o.extend([Focus::MbArtist, Focus::MbAlbum]);
                buttons(&mut o, &[Btn::Search]);
                if !self.m.candidates.is_empty() {
                    o.push(Focus::Cands);
                }
                o.push(Focus::Ids);
                buttons(&mut o, &[Btn::Use, Btn::Discard]);
            }
        }
        if !self.m.rows.is_empty() {
            o.push(Focus::Preview);
        }
        buttons(&mut o, &[Btn::Toggle, Btn::Apply, Btn::Undo, Btn::Close]);
        o
    }

    fn set_focus(&mut self, f: Focus) {
        self.focus = f;
        match self.edit(f) {
            Some(e) => e.focus(),
            None => self.d.win.focus(),
        }
        match f {
            Focus::Cands if self.m.cand_sel.is_none() && !self.m.candidates.is_empty() => {
                self.m.cand_sel = Some(0);
                self.cands.select(0);
            }
            Focus::Preview if self.preview.selected.is_none() && self.preview.len > 0 => {
                self.preview.select(0);
            }
            _ => {}
        }
        self.d.win.invalidate();
    }

    /// The focus left a control that is gone or disabled.
    fn fix_focus(&mut self) {
        let order = self.order();
        if order.contains(&self.focus) {
            return;
        }
        let next = match self.focus {
            Focus::Btn(Btn::Remove | Btn::Up | Btn::Down) => Focus::Btn(Btn::Add),
            Focus::Btn(Btn::Add)
            | Focus::Combo(_)
            | Focus::Text
            | Focus::Text2
            | Focus::Flag(_) => Focus::Ops,
            Focus::Btn(Btn::Use | Btn::Discard) | Focus::Cands => Focus::Cands,
            _ => Focus::Btn(Btn::Close),
        };
        let next = [next, Focus::Ops, Focus::MbAlbum]
            .into_iter()
            .find(|f| order.contains(f))
            .unwrap_or(Focus::Btn(Btn::Close));
        let was_box = self.edit(self.focus).is_some();
        self.focus = next;
        if was_box {
            self.set_focus(next);
        }
    }

    fn next_focus(&mut self, back: bool) {
        self.cues = true;
        let order = self.order();
        if order.is_empty() {
            return;
        }
        let n = order.len();
        let next = match order.iter().position(|&f| f == self.focus) {
            Some(cur) if back => (cur + n - 1) % n,
            Some(cur) => (cur + 1) % n,
            None => 0,
        };
        if let Some(&f) = order.get(next) {
            self.set_focus(f);
        }
    }

    /// The enabled control under (`x`, `y`).
    fn hit(&self, x: i32, y: i32) -> Option<Hit> {
        if let Some((b, _)) = self
            .l
            .buttons
            .iter()
            .find(|(b, r)| r.contains(x, y) && self.enabled(*b))
        {
            return Some(Hit::Btn(*b));
        }
        match self.m.mode {
            Mode::Ops => {
                if let Some((c, _)) = self.l.combos.iter().find(|(_, r)| r.contains(x, y)) {
                    return Some(Hit::Combo(*c));
                }
                self.l
                    .flags
                    .iter()
                    .find(|(_, r)| r.contains(x, y))
                    .map(|(f, _)| Hit::Flag(*f))
            }
            Mode::MusicBrainz => self.l.ids.contains(x, y).then_some(Hit::Ids),
        }
    }

    /// A key on the window (not in a text box): whether it was used.
    fn key_down(&mut self, env: &Env, vk: u32, mods: Mods, out: &mut Vec<Action>) -> bool {
        match vk {
            VK_ESCAPE => {
                out.push(Action::Close);
                return true;
            }
            VK_TAB if !mods.alt => {
                self.next_focus(mods.shift);
                return true;
            }
            _ => {}
        }
        if mods.alt && !(vk == VK_DOWN && matches!(self.focus, Focus::Combo(_))) {
            return false;
        }
        let press = matches!(vk, VK_RETURN | VK_SPACE);
        match self.focus {
            Focus::Ops if vk == VK_DELETE => self.press(env, Btn::Remove, true, out),
            Focus::Ops => {
                if !self.ops_list.key(vk) {
                    return false;
                }
                if let Some(i) = self.ops_list.selected {
                    self.m.select(i);
                }
                self.update(env);
            }
            Focus::Btn(b) if press => self.press(env, b, true, out),
            Focus::Combo(c) => match vk {
                VK_RETURN | VK_SPACE | VK_F4 => self.open_menu(env, MenuFor::Combo(c), true),
                VK_DOWN if mods.alt => self.open_menu(env, MenuFor::Combo(c), true),
                VK_UP | VK_DOWN => self.step_combo(env, c, vk == VK_DOWN),
                _ => return false,
            },
            Focus::Flag(f) if press => self.toggle_flag(env, f),
            Focus::Ids if press => self.toggle_ids(env),
            Focus::Cands if vk == VK_RETURN => self.press(env, Btn::Use, true, out),
            Focus::Cands => {
                if !self.cands.key(vk) {
                    return false;
                }
                self.m.cand_sel = self.cands.selected;
                self.d.win.invalidate();
            }
            Focus::Preview => {
                if !self.preview.key(vk) {
                    return false;
                }
                self.d.win.invalidate();
            }
            _ => return false,
        }
        self.cues = true;
        self.d.win.invalidate();
        true
    }

    fn mouse_down(&mut self, env: &Env, x: i32, y: i32, double: bool, out: &mut Vec<Action>) {
        if let Some(h) = self.hit(x, y) {
            match h {
                Hit::Combo(c) => {
                    self.set_focus(Focus::Combo(c));
                    self.open_menu(env, MenuFor::Combo(c), false);
                }
                _ => {
                    self.pressed = Some(h);
                    self.hover = Some(h);
                    self.d.win.set_capture();
                    self.set_focus(match h {
                        Hit::Btn(b) => Focus::Btn(b),
                        Hit::Flag(f) => Focus::Flag(f),
                        _ => Focus::Ids,
                    });
                }
            }
            return;
        }
        let ops = self.m.mode == Mode::Ops;
        let frames = [
            (self.l.text.filter(|_| ops), Focus::Text),
            (self.l.text2.filter(|_| ops), Focus::Text2),
            ((!ops).then_some(self.l.mb_artist), Focus::MbArtist),
            ((!ops).then_some(self.l.mb_album), Focus::MbAlbum),
        ];
        if let Some((_, f)) = frames
            .iter()
            .find(|(r, _)| r.is_some_and(|r| r.contains(x, y)))
        {
            self.set_focus(*f);
        } else if ops && self.ops_list.rect.contains(x, y) {
            match self.ops_list.mouse_down(x, y) {
                Press::Row(i) => {
                    self.m.select(i);
                    self.update(env);
                }
                Press::Thumb => self.d.win.set_capture(),
                _ => {}
            }
            self.set_focus(Focus::Ops);
        } else if !ops && self.cands.rect.contains(x, y) {
            match self.cands.mouse_down(x, y) {
                Press::Row(i) => {
                    self.m.cand_sel = Some(i);
                    self.set_focus(Focus::Cands);
                    if double {
                        self.press(env, Btn::Use, false, out);
                    }
                }
                Press::Thumb => {
                    self.d.win.set_capture();
                    self.set_focus(Focus::Cands);
                }
                _ => self.set_focus(Focus::Cands),
            }
        } else if self.preview.rect.contains(x, y) {
            if self.preview.mouse_down(x, y) == Press::Thumb {
                self.d.win.set_capture();
            }
            self.set_focus(Focus::Preview);
        }
    }

    pub fn on_event(&mut self, env: &Env, ev: Event, out: &mut Vec<Action>) -> Option<isize> {
        if let Some((m, target)) = self.menu.as_mut() {
            let target = *target;
            if let Some(o) = m.on_event(env, &ev) {
                match o {
                    Outcome::Invoke(Cmd::BulkChoice(i)) => {
                        self.close_menu();
                        self.picked(env, target, usize::from(i));
                    }
                    Outcome::Invoke(_) | Outcome::Close => self.close_menu(),
                    _ => {}
                }
                return Some(0);
            }
            if let Event::Wheel { .. } = ev {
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
                None
            }
            Event::Command { id, code, .. } if (TEXT_ID..=MB_ALBUM_ID).contains(&id) => {
                if code == EN_CHANGE {
                    self.edit_changed(env, id);
                } else if code == EN_SETFOCUS {
                    self.focus = Self::edit_focus(id);
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::EditKey { ctl, vk, mods } => match vk {
                VK_ESCAPE => {
                    out.push(Action::Close);
                    Some(0)
                }
                VK_TAB => {
                    self.next_focus(mods.shift);
                    Some(0)
                }
                VK_RETURN => {
                    let mb_box = [self.mb_artist.as_ref(), self.mb_album.as_ref()]
                        .into_iter()
                        .flatten()
                        .any(|e| e.id() == ctl);
                    if mb_box && self.enabled(Btn::Search) {
                        self.search();
                        self.update(env);
                    }
                    Some(0)
                }
                _ => None,
            },
            Event::KeyDown { vk, mods, sys, .. } => {
                // Unused system keys (Alt+F4, Alt+Space) go on to DefWindowProc.
                (self.key_down(env, vk, mods, out) || !sys).then_some(0)
            }
            Event::Wheel { delta, x, y, .. } => {
                let lines = window::wheel_scroll_lines();
                if self.m.mode == Mode::Ops && self.l.ops.contains(x, y) {
                    self.ops_list.wheel(delta, lines);
                } else if self.m.mode == Mode::MusicBrainz && self.l.cands.contains(x, y) {
                    self.cands.wheel(delta, lines);
                } else {
                    self.preview.wheel(delta, lines);
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                let h = self.hit(x, y);
                let mut changed = h != self.hover;
                self.hover = h;
                changed |= self.ops_list.mouse_move(x, y);
                changed |= self.cands.mouse_move(x, y);
                changed |= self.preview.mouse_move(x, y);
                if changed {
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseLeave => {
                self.hover = None;
                self.ops_list.mouse_leave();
                self.cands.mouse_leave();
                self.preview.mouse_leave();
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
                self.mouse_down(env, x, y, double, out);
                Some(0)
            }
            Event::MouseUp {
                button: MouseButton::Left,
                x,
                y,
                ..
            } => {
                WindowId::release_capture();
                self.ops_list.mouse_up();
                self.cands.mouse_up();
                self.preview.mouse_up();
                if let Some(h) = self.pressed.take() {
                    if self.hit(x, y) == Some(h) {
                        match h {
                            Hit::Btn(b) => self.press(env, b, false, out),
                            Hit::Flag(f) => self.toggle_flag(env, f),
                            Hit::Ids => self.toggle_ids(env),
                            Hit::Combo(_) => {}
                        }
                    }
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::CaptureLost => {
                self.pressed = None;
                self.ops_list.mouse_up();
                self.cands.mouse_up();
                self.preview.mouse_up();
                self.d.win.invalidate();
                Some(0)
            }
            Event::SetFocus => {
                // Back from another window: the text box that had the keyboard.
                if let Some(e) = self.edit(self.focus) {
                    e.focus();
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::KillFocus => {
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
        let box_focus = self.edit(self.focus).is_some_and(Edit::has_focus);
        let active = (window_focus || box_focus).then_some(self.focus);
        let focus = ((self.cues && window_focus) || box_focus).then_some(self.focus);
        let open = match self.menu {
            Some((_, MenuFor::Combo(c))) => Some(c),
            _ => None,
        };
        let p = Paint {
            m: &self.m,
            l: &self.l,
            ops_list: &self.ops_list,
            cands: &self.cands,
            preview: &self.preview,
            hover: self.hover,
            pressed: self.pressed,
            focus,
            active,
            open,
            texts: None,
            size: (self.d.w, self.d.h),
            scale: self.d.scale,
        };
        self.d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

/// Whether button `b` can be pressed.
fn enabled(m: &Model, b: Btn) -> bool {
    match b {
        Btn::Add => m.ops.len() < MAX_OPS,
        Btn::Remove => m.sel.is_some(),
        Btn::Up => m.sel.is_some_and(|i| i > 0),
        Btn::Down => m.sel.is_some_and(|i| i + 1 < m.ops.len()),
        Btn::Search => m.online,
        Btn::Use => {
            m.online
                && m.items.is_some()
                && !m.busy()
                && m.cand_sel.is_some_and(|i| i < m.candidates.len())
        }
        Btn::Discard => m.proposal.is_some(),
        Btn::Toggle | Btn::Close => true,
        Btn::Apply => m.can_apply(),
        Btn::Undo => m.can_undo(),
    }
}

fn btn_label(m: &Model, b: Btn) -> &'static str {
    let lang = m.lang;
    model::tx(
        lang,
        match b {
            Btn::Add => "dialog.bulk_tags.add",
            Btn::Remove => "dialog.bulk_tags.remove",
            Btn::Up => "dialog.bulk_tags.up",
            Btn::Down => "dialog.bulk_tags.down",
            Btn::Search => "dialog.bulk_tags.mb_search",
            Btn::Use => "dialog.bulk_tags.mb_use",
            Btn::Discard => "dialog.bulk_tags.mb_discard",
            Btn::Toggle if m.mode == Mode::Ops => "dialog.bulk_tags.musicbrainz",
            Btn::Toggle => "dialog.bulk_tags.back",
            Btn::Apply => "common.apply",
            Btn::Undo => "dialog.bulk_tags.undo",
            Btn::Close => "dialog.bulk_tags.close",
        },
    )
}

/// The rows' part of a table at `table` (below its header line).
fn table_rows(table: Rect, s: f32) -> Rect {
    let hh = px(TABLE_HEAD_H, s);
    Rect::new(
        table.x,
        table.y + hh - 1,
        table.w,
        (table.h - hh + 1).max(0),
    )
}

/// Width of the editor's label column: the longest label, at least
/// [`LABEL_MIN_W`].
fn label_width(m: &Model, s: f32, measure: &dyn Fn(&str) -> i32) -> i32 {
    let widest = KINDS
        .iter()
        .flat_map(|k| k.rows().iter().map(move |c| row_label_in(m.lang, *k, *c)))
        .map(measure)
        .max()
        .unwrap_or(0);
    (widest + px(12, s)).max(px(LABEL_MIN_W, s))
}

/// Places the controls of `m`'s face in a `w`×`h` client area.
fn compute_layout(gfx: &Gfx, (w, h): (i32, i32), s: f32, m: &Model) -> Layout {
    let pad = px(PAD, s);
    let bh = px(BUTTON_H, s);
    let gap = px(GAP, s);
    let inner_w = (w - 2 * pad).max(0);
    let font = crate::ui::draw::font(s, W_REGULAR);
    let measure = |t: &str| gfx.measure(t, font).ceil() as i32;
    let mut l = Layout {
        header: Rect::new(pad, pad, inner_w, px(HEAD_H, s)),
        ..Layout::default()
    };
    let top = l.header.bottom() + gap;
    let top_h = px(TOP_H, s);
    // The bottom row: MusicBrainz… left, the notice, Apply / Undo / Close.
    let by = h - pad - bh;
    let toggle_w = controls::button_width(gfx, btn_label(m, Btn::Toggle), s);
    let toggle = Rect::new(pad, by, toggle_w, bh);
    l.buttons.push((Btn::Toggle, toggle));
    let right = [Btn::Apply, Btn::Undo, Btn::Close];
    let labels: Vec<&str> = right.iter().map(|b| btn_label(m, *b)).collect();
    let rects = controls::button_row(gfx, &labels, Rect::new(pad, by, inner_w, bh), s);
    let first_x = rects.first().map_or(pad + inner_w, |r| r.x);
    l.buttons.extend(right.iter().copied().zip(rects));
    let nx = toggle.right() + px(12, s);
    l.notice = Rect::new(nx, by, (first_x - px(12, s) - nx).max(0), bh);
    // The preview.
    l.preview_head = Rect::new(pad, top + top_h + px(12, s), inner_w, px(HEAD_H, s));
    let py = l.preview_head.bottom() + px(4, s);
    l.preview = Rect::new(pad, py, inner_w, (by - px(10, s) - py).max(0));
    match m.mode {
        Mode::Ops => ops_layout(gfx, &mut l, m, (top, top_h), s, &measure),
        Mode::MusicBrainz => mb_layout(gfx, &mut l, m, (top, top_h), s, &measure),
    }
    l
}

/// The operation list with its buttons, and the selected operation's editor.
fn ops_layout(
    gfx: &Gfx,
    l: &mut Layout,
    m: &Model,
    (top, top_h): (i32, i32),
    s: f32,
    measure: &dyn Fn(&str) -> i32,
) {
    let pad = px(PAD, s);
    let bh = px(BUTTON_H, s);
    let gap = px(GAP, s);
    let inner_w = l.header.w;
    let small = [Btn::Add, Btn::Remove, Btn::Up, Btn::Down];
    let widths: Vec<i32> = small
        .iter()
        .map(|b| controls::button_width(gfx, btn_label(m, *b), s))
        .collect();
    let row_w = widths.iter().sum::<i32>() + gap * 3;
    let list_w = row_w
        .max(px(LIST_MIN_W, s))
        .min((inner_w - px(COL_GAP, s) - px(EDITOR_MIN_W, s)).max(row_w));
    let by = top + top_h - bh;
    l.ops = Rect::new(pad, top, list_w, (by - px(8, s) - top).max(0));
    let mut x = pad;
    for (b, bw) in small.iter().zip(widths) {
        l.buttons.push((*b, Rect::new(x, by, bw, bh)));
        x += bw + gap;
    }
    let ex = l.ops.right() + px(COL_GAP, s);
    let ew = (pad + inner_w - ex).max(0);
    let Some(e) = m.selected() else {
        l.hint = Rect::new(ex, top, ew, top_h);
        return;
    };
    let label_w = label_width(m, s, measure);
    let cx0 = ex + label_w;
    let cw = (ew - label_w).max(0);
    let mut y = top;
    for &ctl in e.kind.rows() {
        let label = row_label_in(m.lang, e.kind, ctl);
        l.labels
            .push((Rect::new(ex, y, (label_w - px(8, s)).max(0), bh), label));
        let edit = Rect::new(cx0, y, cw, px(EDIT_H, s));
        match ctl {
            Ctl::Text => l.text = Some(edit),
            Ctl::Text2 => l.text2 = Some(edit),
            _ => l
                .combos
                .push((ctl, Rect::new(cx0, y, cw.min(px(COMBO_MAX_W, s)), bh))),
        }
        y += bh + gap;
    }
    let flags = e.kind.flags();
    if !flags.is_empty() {
        y += px(2, s);
        let check_h = px(CHECK_H, s);
        let mut x = cx0;
        for &f in flags {
            let fw = px(CHECK_BOX, s) + px(6, s) + measure(flag_label_in(m.lang, f)) + px(2, s);
            if x > cx0 && x + fw > cx0 + cw {
                x = cx0;
                y += check_h;
            }
            l.flags.push((f, Rect::new(x, y, fw, check_h)));
            x += fw + px(CHECK_GAP, s);
        }
        y += check_h + px(4, s);
    }
    l.hint = Rect::new(cx0, y, cw, (top + top_h - y).max(0));
}

/// The search row, the candidates and the proposal's controls.
fn mb_layout(
    gfx: &Gfx,
    l: &mut Layout,
    m: &Model,
    (top, top_h): (i32, i32),
    s: f32,
    measure: &dyn Fn(&str) -> i32,
) {
    let pad = px(PAD, s);
    let bh = px(BUTTON_H, s);
    let inner_w = l.header.w;
    let lang = m.lang;
    let artist_label = model::tx(lang, "dialog.bulk_tags.mb_artist");
    let album_label = model::tx(lang, "dialog.bulk_tags.mb_album");
    let la = measure(artist_label) + px(8, s);
    let lb = measure(album_label) + px(8, s);
    let sw = controls::button_width(gfx, btn_label(m, Btn::Search), s);
    let space = px(12, s);
    let edit_w = ((inner_w - la - lb - sw - 2 * space) / 2).max(px(60, s));
    let eh = px(EDIT_H, s);
    l.labels.push((Rect::new(pad, top, la, bh), artist_label));
    l.mb_artist = Rect::new(pad + la, top, edit_w, eh);
    let x2 = l.mb_artist.right() + space;
    l.labels.push((Rect::new(x2, top, lb, bh), album_label));
    l.mb_album = Rect::new(x2 + lb, top, edit_w, eh);
    l.buttons
        .push((Btn::Search, Rect::new(pad + inner_w - sw, top, sw, bh)));
    let by = top + top_h - bh;
    let cy = top + bh + px(8, s);
    l.cands = Rect::new(pad, cy, inner_w, (by - px(8, s) - cy).max(0));
    let labels = [btn_label(m, Btn::Use), btn_label(m, Btn::Discard)];
    let rects = controls::button_row(gfx, &labels, Rect::new(pad, by, inner_w, bh), s);
    let first_x = rects.first().map_or(pad + inner_w, |r| r.x);
    l.buttons
        .extend([Btn::Use, Btn::Discard].into_iter().zip(rects));
    let ids_label = model::tx(lang, "dialog.bulk_tags.mb_ids");
    let ids_w = px(CHECK_BOX, s) + px(6, s) + measure(ids_label) + px(2, s);
    l.ids = Rect::new(pad, by, ids_w.min(inner_w / 2), bh);
    let sx = l.ids.right() + px(16, s);
    l.mb_status = Rect::new(sx, by, (first_x - space - sx).max(0), bh);
}

/// Everything the window draws (shared by the window and snapshot mode).
struct Paint<'a> {
    m: &'a Model,
    l: &'a Layout,
    ops_list: &'a LineList,
    cands: &'a LineList,
    preview: &'a LineList,
    hover: Option<Hit>,
    pressed: Option<Hit>,
    /// Keyboard focus with its cue (focus rings), when the window shows it.
    focus: Option<Focus>,
    /// The control that has the keyboard (selection colours, box frames).
    active: Option<Focus>,
    /// The combo whose list is open.
    open: Option<Ctl>,
    /// Snapshot mode: the texts of the four text boxes (the window has
    /// native EDIT controls there).
    texts: Option<[&'a str; 4]>,
    size: (i32, i32),
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let s = p.scale;
    let cx = Ctx::new(c, t, s);
    let (l, m) = (p.l, p.m);
    let lang = m.lang;
    c.fill(Rect::new(0, 0, p.size.0, p.size.1), t.chrome_bg);
    let head = match m.mode {
        Mode::Ops => model::tx(lang, "dialog.bulk_tags.operations"),
        Mode::MusicBrainz => model::tx(lang, "dialog.bulk_tags.mb_heading"),
    };
    c.text(head, l.header, &cx.style_w(t.text, W_SEMIBOLD));
    let files = model::txn(lang, "dialog.bulk_tags.files", m.tracks.len());
    let hw = cx.measure(head, W_SEMIBOLD) + px(16, s);
    let files_r = Rect::new(
        l.header.x + hw,
        l.header.y,
        (l.header.w - hw).max(0),
        l.header.h,
    );
    cx.text_right(&files, files_r, t.text_secondary);
    match m.mode {
        Mode::Ops => paint_ops(&cx, p),
        Mode::MusicBrainz => paint_mb(&cx, p),
    }
    // The preview: heading and summary, then the table.
    let ph = l.preview_head;
    let label = model::tx(lang, "dialog.bulk_tags.preview");
    c.text(label, ph, &cx.style_w(t.text, W_SEMIBOLD));
    let lw = cx.measure(label, W_SEMIBOLD) + px(16, s);
    let summary_r = Rect::new(ph.x + lw, ph.y, (ph.w - lw).max(0), ph.h);
    cx.text_right(&m.summary(), summary_r, t.text_secondary);
    let empty = m.empty_text();
    let heads = [
        model::tx(lang, "dialog.bulk_tags.col_file"),
        model::tx(lang, "dialog.bulk_tags.col_field"),
        model::tx(lang, "dialog.bulk_tags.col_change"),
    ];
    let table = Table {
        rect: l.preview,
        list: p.preview,
        heads: &heads,
        cols: &PREVIEW_COLS,
        focused: p.active == Some(Focus::Preview),
        cues: p.focus.is_some(),
        empty: &empty,
    };
    paint_table(&cx, &table, |i, first| {
        let Some(r) = m.rows.get(i) else {
            return Cells::default();
        };
        let secondary = r.kind != RowKind::Change;
        if r.span {
            return Cells {
                texts: vec![r.change.clone()],
                secondary,
                span: true,
            };
        }
        // The file's name on its first row (and the first row in view).
        let same = i > 0
            && m.rows
                .get(i - 1)
                .is_some_and(|prev| !prev.span && prev.file == r.file);
        let file = if same && !first {
            String::new()
        } else {
            r.file.clone()
        };
        Cells {
            texts: vec![file, r.field.clone(), r.change.clone()],
            secondary,
            span: false,
        }
    });
    cx.text(&notice_text(lang, &m.notice), l.notice, t.text_secondary);
    for (b, r) in &l.buttons {
        let look = ButtonLook {
            hover: p.hover == Some(Hit::Btn(*b)),
            pressed: p.pressed == Some(Hit::Btn(*b)) && p.hover == Some(Hit::Btn(*b)),
            focused: p.focus == Some(Focus::Btn(*b)),
            default: false,
            disabled: !enabled(m, *b),
        };
        controls::draw_button(&cx, *r, btn_label(m, *b), look);
    }
}

/// The operation list and the selected operation's editor.
fn paint_ops(cx: &Ctx, p: &Paint) {
    let (t, s) = (cx.t, cx.s);
    let (l, m) = (p.l, p.m);
    let lang = m.lang;
    let rows = m.op_rows();
    p.ops_list.draw(cx, p.active == Some(Focus::Ops), |i| {
        rows.get(i).cloned().unwrap_or_default()
    });
    if m.ops.is_empty() {
        let r = p.ops_list.rows_rect().inset_all(px(8, s));
        paint_lines(
            cx,
            r,
            &[(
                model::tx(lang, "dialog.bulk_tags.no_ops").to_string(),
                t.text_secondary,
            )],
        );
    }
    let Some(e) = m.selected() else {
        return;
    };
    for (r, label) in &l.labels {
        cx.text(label, *r, t.text);
    }
    for (ctl, r) in &l.combos {
        let look = ComboLook {
            hover: p.hover == Some(Hit::Combo(*ctl)),
            open: p.open == Some(*ctl),
            focused: p.focus == Some(Focus::Combo(*ctl)),
            disabled: false,
        };
        controls::draw_combo(cx, *r, &m.combo_text(*ctl), look);
    }
    let boxes = [(l.text, Focus::Text, 0), (l.text2, Focus::Text2, 1)];
    for (r, f, k) in boxes {
        let Some(r) = r else {
            continue;
        };
        controls::draw_edit_frame(cx, r, p.active == Some(f));
        if let Some(texts) = p.texts {
            let tr = controls::edit_child_rect(r, s).inset(0, 0, 0, px(3, s));
            cx.text(texts[k], tr, t.text);
        }
    }
    for (f, r) in &l.flags {
        let look = CheckLook {
            checked: e.flag(*f),
            hover: p.hover == Some(Hit::Flag(*f)),
            focused: p.focus == Some(Focus::Flag(*f)),
            disabled: false,
        };
        controls::draw_checkbox(cx, *r, flag_label_in(lang, *f), look);
    }
    // Problems first (they say why the operation does nothing), then help.
    let mut parts: Vec<(String, Color)> = m
        .selected_messages()
        .into_iter()
        .map(|msg| (msg, t.text))
        .collect();
    parts.push((m.hint(), t.text_secondary));
    paint_lines(cx, l.hint, &parts);
}

/// The MusicBrainz search, the candidates and the proposal's controls.
fn paint_mb(cx: &Ctx, p: &Paint) {
    let (t, s) = (cx.t, cx.s);
    let (l, m) = (p.l, p.m);
    let lang = m.lang;
    for (r, label) in &l.labels {
        cx.text(label, *r, t.text);
    }
    let boxes = [
        (l.mb_artist, Focus::MbArtist, 2),
        (l.mb_album, Focus::MbAlbum, 3),
    ];
    for (r, f, k) in boxes {
        controls::draw_edit_frame(cx, r, p.active == Some(f));
        if let Some(texts) = p.texts {
            let tr = controls::edit_child_rect(r, s).inset(0, 0, 0, px(3, s));
            cx.text(texts[k], tr, t.text);
        }
    }
    let empty = m.candidates_empty_text();
    let heads = [
        model::tx(lang, "dialog.bulk_tags.mb_col_title"),
        model::tx(lang, "dialog.bulk_tags.mb_col_artist"),
        model::tx(lang, "dialog.bulk_tags.mb_col_date"),
        model::tx(lang, "dialog.bulk_tags.mb_col_country"),
        model::tx(lang, "dialog.bulk_tags.mb_col_tracks"),
    ];
    let table = Table {
        rect: l.cands,
        list: p.cands,
        heads: &heads,
        cols: &CAND_COLS,
        focused: p.active == Some(Focus::Cands),
        cues: p.focus.is_some(),
        empty: &empty,
    };
    paint_table(cx, &table, |i, _| match m.candidates.get(i) {
        Some(c) => Cells {
            texts: candidate_cells(c),
            secondary: false,
            span: false,
        },
        None => Cells::default(),
    });
    let look = CheckLook {
        checked: m.mb_ids,
        hover: p.hover == Some(Hit::Ids),
        focused: p.focus == Some(Focus::Ids),
        disabled: false,
    };
    controls::draw_checkbox(cx, l.ids, model::tx(lang, "dialog.bulk_tags.mb_ids"), look);
    let failed = matches!(m.mb_status, MbStatus::Failed(_) | MbStatus::NeedAlbum);
    cx.text(
        &m.mb_status_line(),
        l.mb_status,
        if failed { t.text } else { t.text_secondary },
    );
}

/// A candidate's cells: title (with its disambiguation), artist, date,
/// country, tracks and media.
fn candidate_cells(c: &ReleaseCandidate) -> Vec<String> {
    let title = match c.disambiguation.as_deref().filter(|d| !d.is_empty()) {
        Some(d) => format!("{} ({d})", c.title),
        None => c.title.clone(),
    };
    let media = c.media_summary();
    let tracks = if media.is_empty() {
        c.track_count.to_string()
    } else {
        format!("{} · {media}", c.track_count)
    };
    vec![
        title,
        c.artist.clone(),
        c.date.clone().unwrap_or_default(),
        c.country.clone().unwrap_or_default(),
        tracks,
    ]
}

/// `text` broken into lines no wider than `width` at spaces (a longer word
/// stays whole on its own line).
fn wrap(text: &str, width: i32, measure: impl Fn(&str) -> i32) -> Vec<String> {
    let mut out = Vec::new();
    for para in text.lines() {
        let mut line = String::new();
        for word in para.split(' ') {
            let candidate = if line.is_empty() {
                word.to_string()
            } else {
                format!("{line} {word}")
            };
            if line.is_empty() || measure(&candidate) <= width {
                line = candidate;
            } else {
                out.push(std::mem::replace(&mut line, word.to_string()));
            }
        }
        out.push(line);
    }
    out
}

/// Texts wrapped into `r`, one after the other, as many lines as fit.
fn paint_lines(cx: &Ctx, r: Rect, parts: &[(String, Color)]) {
    let lh = px(LINE_H, cx.s);
    let mut y = r.y;
    for (text, color) in parts {
        if text.is_empty() {
            continue;
        }
        for line in wrap(text, r.w, |x| cx.measure(x, W_REGULAR)) {
            if y + lh > r.bottom() {
                return;
            }
            cx.text(&line, Rect::new(r.x, y, r.w, lh), *color);
            y += lh;
        }
    }
}

/// A table: a header row over a [`LineList`]'s rows.
struct Table<'a> {
    /// Frame, header and rows.
    rect: Rect,
    list: &'a LineList,
    heads: &'a [&'a str],
    /// Column widths as fractions of the rows' width.
    cols: &'a [f32],
    /// The table has the keyboard.
    focused: bool,
    /// Focus cues are shown (the selected row's dotted frame).
    cues: bool,
    /// What an empty table says.
    empty: &'a str,
}

/// A table row's texts.
#[derive(Default)]
struct Cells {
    texts: Vec<String>,
    /// In `text.secondary` (errors and notes).
    secondary: bool,
    /// The first text over the whole row.
    span: bool,
}

/// The columns' (x, width) over `w` pixels from `x`.
fn columns(x: i32, w: i32, fracs: &[f32]) -> Vec<(i32, i32)> {
    let mut out = Vec::with_capacity(fracs.len());
    let mut acc = 0.0f32;
    let mut left = x;
    for (i, f) in fracs.iter().enumerate() {
        acc += f;
        let right = if i + 1 == fracs.len() {
            x + w
        } else {
            x + (w as f32 * acc).round() as i32
        };
        out.push((left, (right - left).max(0)));
        left = right;
    }
    out
}

/// Draws `tb`; `cell(i, first)` gives row `i`'s texts (`first`: it is the
/// first row in view).
fn paint_table(cx: &Ctx, tb: &Table, cell: impl Fn(usize, bool) -> Cells) {
    let (c, t, s) = (cx.c, cx.t, cx.s);
    let cp = px(CELL_PAD, s);
    c.fill(tb.rect, t.surface);
    let hh = px(TABLE_HEAD_H, s);
    let head = Rect::new(
        tb.rect.x + 1,
        tb.rect.y + 1,
        (tb.rect.w - 2).max(0),
        (hh - 1).max(0),
    );
    c.fill(head, t.header_bg);
    c.hline(head.x, head.bottom() - 1, head.w, t.line_header);
    let rows = tb.list.rows_rect();
    let cols = columns(rows.x, rows.w, tb.cols);
    for (i, ((x, w), label)) in cols.iter().zip(tb.heads).enumerate() {
        if i + 1 < cols.len() {
            c.vline(x + w - 1, head.y, head.h - 1, t.line_header);
        }
        let r = Rect::new(x + cp, head.y, (w - 2 * cp).max(0), head.h - 1);
        cx.text(label, r, t.text_header);
    }
    c.push_clip(rows);
    let visible = tb.list.visible();
    let first = visible.first().map(|(i, _)| *i);
    for (i, r) in visible {
        let selected = tb.list.selected == Some(i);
        let bg = if selected && tb.focused {
            Some(t.selection)
        } else if selected {
            Some(t.selection_inactive)
        } else if tb.list.hover == Some(i) {
            Some(t.hover_row)
        } else {
            None
        };
        if let Some(bg) = bg {
            c.fill(r, bg);
        }
        let cells = cell(i, first == Some(i));
        let color = if selected && tb.focused {
            t.selection_text
        } else if selected || !cells.secondary {
            t.text
        } else {
            t.text_secondary
        };
        if cells.span {
            let text = cells.texts.first().map(String::as_str).unwrap_or_default();
            cx.text(
                text,
                Rect::new(r.x + cp, r.y, (r.w - 2 * cp).max(0), r.h),
                color,
            );
        } else {
            for ((x, w), text) in cols.iter().zip(&cells.texts) {
                cx.text(
                    text,
                    Rect::new(x + cp, r.y, (w - 2 * cp).max(0), r.h),
                    color,
                );
            }
        }
        if selected && tb.focused && tb.cues {
            c.dotted_frame(r, t.selection_text);
        }
    }
    c.pop_clip();
    if tb.list.len == 0 && !tb.empty.is_empty() {
        let r = rows.inset(px(8, s), px(10, s), px(8, s), px(10, s));
        paint_lines(cx, r, &[(tb.empty.to_string(), t.text_secondary)]);
    }
    if let Some(sb) = tb.list.scrollbar_rect() {
        draw_scrollbar(cx, sb, tb.list.thumb(), tb.list.sb_state);
    }
    c.frame(tb.rect, if tb.focused { t.accent } else { t.line }, 1);
}

/// Snapshot mode (`--dialog bulk-tags[:errors|musicbrainz]`): the window at
/// its default size with [`demo`]'s state for the demo playlist's `tracks`.
pub fn demo_snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    tracks: &[TrackInfo],
    page: &str,
) -> SysResult<BitmapTarget> {
    let m = demo(i18n::lang(), tracks, page);
    let (w, h) = (px(SIZE.0, scale), px(SIZE.1, scale));
    let l = compute_layout(gfx, (w, h), scale, &m);
    let mut ops_list = LineList::new(None);
    ops_list.set_rect(l.ops, scale);
    ops_list.set_len(m.ops.len());
    ops_list.selected = m.sel;
    let mut cands = LineList::new(None);
    cands.set_rect(table_rows(l.cands, scale), scale);
    cands.set_len(m.candidates.len());
    cands.selected = m.cand_sel;
    let mut preview = LineList::new(None);
    preview.set_rect(table_rows(l.preview, scale), scale);
    preview.set_len(m.rows.len());
    let focus = match page {
        "errors" => Focus::Text,
        "musicbrainz" => Focus::Cands,
        _ => Focus::Ops,
    };
    let sel = m.selected();
    let texts = [
        sel.map_or("", |e| e.text.as_str()),
        sel.map_or("", |e| e.text2.as_str()),
        m.mb_artist.as_str(),
        m.mb_album.as_str(),
    ];
    let p = Paint {
        m: &m,
        l: &l,
        ops_list: &ops_list,
        cands: &cands,
        preview: &preview,
        hover: None,
        pressed: None,
        focus: Some(focus),
        active: Some(focus),
        open: None,
        texts: Some(texts),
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

    #[test]
    fn columns_fill_the_width() {
        let cols = columns(10, 200, &PREVIEW_COLS);
        assert_eq!(cols.len(), 3);
        assert_eq!(cols[0], (10, 60));
        assert_eq!(cols[1].0, 70);
        let (x, w) = cols[2];
        assert_eq!(x + w, 210, "the last column ends at the edge");
        assert_eq!(
            table_rows(Rect::new(0, 100, 50, 200), 1.0),
            Rect::new(0, 121, 50, 179)
        );
    }

    #[test]
    fn wrapping_and_buttons() {
        let measure = |s: &str| s.chars().count() as i32;
        assert_eq!(wrap("aa bb cc", 5, measure), ["aa bb", "cc"]);
        assert_eq!(wrap("toolongword x", 5, measure), ["toolongword", "x"]);
        let mut m = Model::new(i18n::Lang::En, Vec::new(), Vec::new(), false);
        assert!(!enabled(&m, Btn::Remove));
        assert!(!enabled(&m, Btn::Search), "offline");
        assert!(!enabled(&m, Btn::Apply));
        assert!(enabled(&m, Btn::Add));
        m.add_op(Kind::Set);
        m.add_op(Kind::Case);
        assert!(enabled(&m, Btn::Up));
        assert!(!enabled(&m, Btn::Down), "the last one");
        assert_eq!(btn_label(&m, Btn::Toggle), "MusicBrainz…");
        m.set_mode(Mode::MusicBrainz);
        assert_eq!(btn_label(&m, Btn::Toggle), "Back to operations");
        let c = &demo_candidates()[1];
        assert_eq!(
            candidate_cells(c),
            [
                "Low Tide Radio (deluxe edition)",
                "Northern Static",
                "2020-11-06",
                "XE",
                "14 · 2×CD"
            ]
        );
    }

    /// Every operation's editor and the MusicBrainz face fit above the
    /// preview at the smallest and the default size, in both languages and at
    /// 150 %, without controls on top of each other or cut labels.
    #[test]
    fn layouts_fit_in_both_languages() {
        let gfx = Gfx::new().expect("gfx");
        for lang in [i18n::Lang::En, i18n::Lang::Tr] {
            for (size, s) in [(MIN, 1.0), (SIZE, 1.0), (MIN, 1.5)] {
                let (w, h) = (px(size.0, s), px(size.1, s));
                let font = crate::ui::draw::font(s, W_REGULAR);
                let measure = |t: &str| gfx.measure(t, font).ceil() as i32;
                let inside = |r: &Rect, what: &str| {
                    assert!(
                        r.x >= 0 && r.y >= 0 && r.right() <= w && r.bottom() <= h,
                        "{lang:?} {s} {what}: {r:?} outside {w}×{h}"
                    );
                };
                let apart = |rects: &[Rect], what: &str| {
                    for (i, a) in rects.iter().enumerate() {
                        for b in &rects[i + 1..] {
                            assert!(!a.intersects(b), "{lang:?} {s} {what}: {a:?} / {b:?}");
                        }
                    }
                };
                for kind in KINDS {
                    let m = Model::new(lang, Vec::new(), vec![OpEntry::new(kind)], true);
                    let l = compute_layout(&gfx, (w, h), s, &m);
                    let what = format!("{kind:?}");
                    let mut controls: Vec<Rect> = l.combos.iter().map(|(_, r)| *r).collect();
                    controls.extend(l.text.iter().chain(&l.text2));
                    controls.extend(l.flags.iter().map(|(_, r)| *r));
                    controls.extend(l.labels.iter().map(|(r, _)| *r));
                    for r in &controls {
                        inside(r, &what);
                        assert!(r.x >= l.ops.right(), "{what}: {r:?} on the list");
                        assert!(r.bottom() <= l.preview_head.y, "{what}: {r:?} too low");
                    }
                    apart(&controls, &what);
                    for (r, label) in &l.labels {
                        assert!(measure(label) <= r.w, "{lang:?} {s} label {label} cut");
                    }
                    for (f, r) in &l.flags {
                        let need = px(CHECK_BOX, s) + px(6, s) + measure(flag_label_in(lang, *f));
                        assert!(need <= r.w, "{lang:?} {s} {f:?} cut");
                    }
                    let buttons: Vec<Rect> = l.buttons.iter().map(|(_, r)| *r).collect();
                    for r in &buttons {
                        inside(r, &what);
                    }
                    apart(&buttons, &what);
                    assert!(l.preview.h > px(100, s), "{what}: preview {:?}", l.preview);
                }
                let mut m = Model::new(lang, Vec::new(), Vec::new(), true);
                m.set_mode(Mode::MusicBrainz);
                let l = compute_layout(&gfx, (w, h), s, &m);
                let mut controls: Vec<Rect> = l.buttons.iter().map(|(_, r)| *r).collect();
                controls.extend(l.labels.iter().map(|(r, _)| *r));
                controls.extend([l.mb_artist, l.mb_album, l.cands, l.ids]);
                for r in &controls {
                    inside(r, "MusicBrainz");
                }
                apart(&controls, "MusicBrainz");
                for (r, label) in &l.labels {
                    assert!(measure(label) <= r.w, "{lang:?} {s} label {label} cut");
                }
                let ids = model::tx(lang, "dialog.bulk_tags.mb_ids");
                assert!(px(CHECK_BOX, s) + px(6, s) + measure(ids) <= l.ids.w);
                assert!(
                    l.mb_status.w > px(150, s),
                    "{lang:?} {s}: {:?}",
                    l.mb_status
                );
                assert!(l.cands.bottom() <= l.preview_head.y);
            }
        }
    }
}

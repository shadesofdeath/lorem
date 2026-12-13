//! Library search window (§7.7: 760×500, min 560×360): the query box searches
//! as you type (§10.3), results are shown in the playlist view, and the buttons
//! send them — the selection, or everything when nothing is selected — to a
//! playlist.
//!
//! A large result comes as every match's id and group header with only its first
//! rows ([`SearchResults`]); the window keeps at most [`SEARCH_ROWS`] rows, reads
//! the ones it is about to show on the library's reader thread and drops those
//! shown longest ago (README §19). Sending reads the chosen rows first.

use super::{style_edit, Action, Buttons, DialogWin, Env};
use crate::app::controller::SendMode;
use crate::app::library::{FetchedRows, RowSource, SearchResults, SEARCH_ROWS};
use crate::app::model::Model;
use crate::geom::{px, Rect};
use crate::library::query;
use crate::library::store::TrackStore;
use crate::library::track::TrackInfo;
use crate::playlist::columns::CustomColumns;
use crate::playlist::groups::RowAt;
use crate::playlist::model::Playlist;
use crate::sys::d2d::{BitmapTarget, Canvas, Gfx};
use crate::sys::edit::Edit;
use crate::sys::window::{self, Event, MouseButton, WindowId};
use crate::sys::SysResult;
use crate::t;
use crate::ui::draw::Ctx;
use crate::ui::state::{build_cache, cache_from_groups, ListCache};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, BUTTON_H, EDIT_H};
use crate::ui::widgets::listview::{
    self, ColumnSpec, GroupStyle, ListStyle, ListView, ScrollState,
};
use std::collections::HashMap;
use std::sync::mpsc::{self, Receiver, Sender};

const PAD: i32 = 12;
const EDIT_ID: u16 = 200;
const EN_CHANGE: u16 = 0x0300;
const EN_SETFOCUS: u16 = 0x0100;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_PRIOR: u32 = 0x21;
const VK_NEXT: u32 = 0x22;
const VK_END: u32 = 0x23;
const VK_HOME: u32 = 0x24;
const VK_UP: u32 = 0x26;
const VK_DOWN: u32 = 0x28;
const VK_A: u32 = 0x41;
const ROW_H: i32 = crate::ui::layout_a::ROW_H;
const GROUP_H: i32 = crate::ui::layout_a::GROUP_H;
const HEADER_H: i32 = crate::ui::layout::m::HEADER_H;
const SCROLLBAR: i32 = crate::ui::layout_a::SCROLLBAR;

const MODES: [SendMode; 3] = [SendMode::Send, SendMode::Add, SendMode::New];

/// `WM_APP` message id (this window's own): rows read for it are waiting.
const APP_ROWS: u32 = 1;
/// Tag bit of rows read for sending (the other bits: the search's number).
const SEND_TAG: u64 = 1 << 63;

/// The rows of a large result that are read when shown.
struct Lazy {
    /// Database id of every result: playlist item `i` is result `i`, which is track
    /// `i + 1` in the window's store when its row is there.
    ids: Vec<i64>,
    /// Group of every result (the texts are in the list cache).
    groups: Vec<u32>,
    source: RowSource,
    tx: Sender<FetchedRows>,
    rx: Receiver<FetchedRows>,
    /// Asked for and not here yet: database id → result.
    asked: HashMap<i64, u32>,
    /// Paint count at which each stored track was last on screen (or near it).
    shown: HashMap<u32, u64>,
    paints: u64,
    /// A send waiting for its rows.
    sending: Option<SendMode>,
}

impl Lazy {
    fn new(ids: Vec<i64>, groups: Vec<u32>, source: RowSource) -> Lazy {
        let (tx, rx) = mpsc::channel();
        Lazy {
            ids,
            groups,
            source,
            tx,
            rx,
            asked: HashMap::new(),
            shown: HashMap::new(),
            paints: 0,
            sending: None,
        }
    }

    /// The database ids of the results among `items` (one paint's worth) whose rows
    /// are neither in `store` nor asked for (they count as asked from now on); the
    /// stored ones are noted as just shown.
    fn want(&mut self, store: &TrackStore, items: impl Iterator<Item = usize>) -> Vec<i64> {
        self.paints += 1;
        let mut want = Vec::new();
        for i in items {
            let id = i as u32 + 1;
            if store.get(id).is_some() {
                self.shown.insert(id, self.paints);
            } else if let Some(&db) = self.ids.get(i) {
                if self.asked.insert(db, i as u32).is_none() {
                    want.push(db);
                }
            }
        }
        want
    }

    /// Puts rows that were asked for into `store`; over [`SEARCH_ROWS`] rows, the
    /// ones off screen longest go. Whether any row was added.
    fn arrive(&mut self, store: &mut TrackStore, rows: Vec<(i64, TrackInfo)>) -> bool {
        let mut added = false;
        for (db, mut t) in rows {
            if let Some(i) = self.asked.remove(&db) {
                t.id = i + 1;
                store.upsert(t);
                // Asked for because it is about to be shown.
                self.shown.insert(i + 1, self.paints);
                added = true;
            }
        }
        let excess = store.len().saturating_sub(SEARCH_ROWS);
        if added && excess > 0 {
            let mut by_age: Vec<(u64, u32)> = store
                .iter()
                .map(|t| (self.shown.get(&t.id).copied().unwrap_or(0), t.id))
                .collect();
            by_age.sort_unstable();
            for (_, id) in by_age.into_iter().take(excess) {
                store.remove(id);
                self.shown.remove(&id);
            }
        }
        added
    }
}

/// Send to playlist, Add to playlist, New playlist (one per [`MODES`]). Read
/// at layout time (§18), so a language change shows after
/// [`SearchWindow::relabel`].
fn labels() -> [&'static str; 3] {
    [
        t!("dialog.search.send"),
        t!("dialog.search.add"),
        t!("dialog.search.new"),
    ]
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Query,
    List,
    Button(usize),
}

#[derive(Default)]
struct Layout {
    query: Rect,
    error: Rect,
    frame: Rect,
    header: Rect,
    rows: Rect,
    scrollbar: Rect,
}

pub struct SearchWindow {
    pub d: DialogWin,
    edit: Option<Edit>,
    model: Model,
    cache: ListCache,
    /// Rows read on demand (large results only).
    lazy: Option<Lazy>,
    cols: Vec<ColumnSpec>,
    /// The user-defined columns `cols` may show.
    custom: CustomColumns,
    group_format: String,
    seq: u64,
    error: Option<String>,
    buttons: Buttons,
    focus: Focus,
    /// Focus rectangles appear once the keyboard is used (as in Windows).
    cues: bool,
    hover_row: Option<usize>,
    sb_hover: bool,
    /// Scrollbar drag: (pointer y at press, scroll at press).
    sb_drag: Option<(i32, i64)>,
    l: Layout,
}

impl SearchWindow {
    pub fn open(
        owner: WindowId,
        env: &Env,
        cols: &[ColumnSpec],
        custom: &CustomColumns,
        group_format: &str,
    ) -> Option<SearchWindow> {
        let d = DialogWin::create(
            owner,
            t!("dialog.search.title"),
            (760, 500),
            (560, 360),
            true,
            env.t,
        )?;
        let mut model = Model::new();
        model.playlists = vec![Playlist::new("Library Search")];
        // Large results come grouped with this window's format.
        crate::app::library::set_search_format(group_format);
        let mut w = SearchWindow {
            d,
            edit: None,
            model,
            cache: ListCache::default(),
            lazy: None,
            cols: cols.to_vec(),
            custom: custom.clone(),
            group_format: group_format.to_string(),
            seq: 0,
            error: None,
            buttons: Buttons::new(&labels(), Some(0)),
            focus: Focus::Query,
            cues: false,
            hover_row: None,
            sb_hover: false,
            sb_drag: None,
            l: Layout::default(),
        };
        w.layout(env);
        match Edit::create(
            w.d.win,
            EDIT_ID,
            controls::edit_child_rect(w.l.query, w.d.scale),
            false,
            12,
        ) {
            Ok(mut e) => {
                style_edit(&mut e, w.d.win, env.t, w.d.scale, env.t.search_bg);
                e.set_limit(1024);
                e.set_cue(t!("dialog.search.cue"));
                w.edit = Some(e);
            }
            Err(e) => crate::log_error!("search box: {e}"),
        }
        w.update_buttons();
        w.d.win.show(window::Show::Normal);
        if let Some(e) = &w.edit {
            e.focus();
        }
        Some(w)
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    /// Brings the window forward and focuses the query box.
    pub fn activate(&self) {
        self.d.win.bring_to_front();
        if let Some(e) = &self.edit {
            e.focus();
            e.select_all();
        }
    }

    pub fn retheme(&mut self, env: &Env) {
        if let Some(e) = self.edit.as_mut() {
            style_edit(e, self.d.win, env.t, self.d.scale, env.t.search_bg);
        }
        self.d.retheme(env.t);
        self.relabel(env);
    }

    /// The interface language changed (§18): the native texts set at creation
    /// (window title, the box's cue banner), a query error under the box and the
    /// buttons, whose widths follow their labels. Also done by [`Self::retheme`].
    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(t!("dialog.search.title"));
        if let Some(e) = &self.edit {
            e.set_cue(t!("dialog.search.cue"));
            // A query error under the box is made again in the new language.
            let text = e.text();
            if let (Some(_), Err(err)) = (&self.error, query::compile(&text, 0)) {
                if !text.trim().is_empty() {
                    self.error = Some(err.to_string());
                }
            }
        }
        self.layout(env);
        self.d.win.invalidate();
    }

    fn layout(&mut self, env: &Env) {
        let s = self.d.scale;
        self.l = compute_layout(env.gfx, self.d.w, self.d.h, s, &mut self.buttons);
        if let Some(e) = &self.edit {
            e.set_rect(controls::edit_child_rect(self.l.query, s));
        }
        self.rebuild_cache();
        self.clamp_scroll();
    }

    fn rebuild_cache(&mut self) {
        let s = self.d.scale;
        let (row_h, group_h) = (px(ROW_H, s) as u32, px(GROUP_H, s) as u32);
        self.cache = match &self.lazy {
            Some(l) => cache_from_groups(
                &l.groups,
                std::mem::take(&mut self.cache.titles),
                &self.group_format,
                self.model.playlists[0].rev(),
                row_h,
                group_h,
            ),
            None => build_cache(&self.model, 0, &self.group_format, row_h, group_h),
        };
    }

    fn playlist(&self) -> &Playlist {
        &self.model.playlists[0]
    }

    fn playlist_mut(&mut self) -> &mut Playlist {
        &mut self.model.playlists[0]
    }

    fn max_scroll(&self) -> i64 {
        (self.cache.groups.total_height() as i64 - self.l.rows.h as i64).max(0)
    }

    fn clamp_scroll(&mut self) {
        let max = self.max_scroll();
        let p = self.playlist_mut();
        p.scroll_y = p.scroll_y.clamp(0, max);
    }

    fn scroll_to(&mut self, y: i64) {
        let max = self.max_scroll();
        self.playlist_mut().scroll_y = y.clamp(0, max);
        self.d.win.invalidate();
    }

    fn ensure_visible(&mut self, i: usize) {
        let Some(y) = self.cache.groups.item_y(i) else {
            return;
        };
        let rh = self.cache.groups.row_h as i64;
        let (y, view) = (y as i64, self.l.rows.h as i64);
        let scroll = self.playlist().scroll_y;
        if y < scroll {
            self.scroll_to(y);
        } else if y + rh > scroll + view {
            self.scroll_to(y + rh - view);
        }
    }

    fn update_buttons(&mut self) {
        let empty = self.playlist().is_empty();
        self.buttons.disabled = vec![empty; MODES.len()];
    }

    /// Selected results, or all of them when nothing is selected.
    fn chosen_items(&self) -> Vec<usize> {
        let p = self.playlist();
        let sel = p.selected();
        if sel.is_empty() {
            (0..p.len()).collect()
        } else {
            sel
        }
    }

    /// The tracks of the chosen results.
    fn chosen(&self) -> Vec<TrackInfo> {
        let p = self.playlist();
        self.chosen_items()
            .iter()
            .filter_map(|&i| p.items.get(i))
            .filter_map(|id| self.model.store.get(*id))
            .map(|t| TrackInfo::clone(t))
            .collect()
    }

    /// Asks for the rows of the results around the visible ones that are not in the
    /// store and notes when the stored ones were last on screen.
    fn fetch_visible(&mut self) {
        let Some(l) = self.lazy.as_mut() else {
            return;
        };
        let scroll = self.model.playlists[0].scroll_y.max(0) as u64;
        let h = self.l.rows.h.max(0) as u64;
        // What is on screen and a screen above and below it.
        let rows = self
            .cache
            .groups
            .visible(scroll.saturating_sub(h), scroll + 2 * h);
        let items = rows.iter().filter_map(|r| match r.kind {
            RowAt::Item(i) => Some(i),
            RowAt::Header(_) => None,
        });
        let want = l.want(&self.model.store, items);
        if !want.is_empty() {
            l.source
                .fetch(self.seq, want, l.tx.clone(), self.d.win.poster(), APP_ROWS);
        }
    }

    /// Rows read for this window arrived: shown ones go into the store (which keeps
    /// at most [`SEARCH_ROWS`]), a waiting send goes out.
    fn rows_arrived(&mut self, out: &mut Vec<Action>) {
        let Some(l) = self.lazy.as_mut() else {
            return;
        };
        let mut added = false;
        while let Ok((tag, rows)) = l.rx.try_recv() {
            if tag == self.seq | SEND_TAG {
                if let Some(mode) = l.sending.take() {
                    let tracks: Vec<TrackInfo> = rows.into_iter().map(|(_, t)| t).collect();
                    if !tracks.is_empty() {
                        out.push(Action::Send(tracks, mode));
                    }
                }
            } else if tag == self.seq {
                added |= l.arrive(&mut self.model.store, rows);
            }
        }
        if added {
            self.d.win.invalidate();
        }
    }

    /// Sends the chosen results; rows that are not in the store are read first.
    fn send(&mut self, mode: SendMode, out: &mut Vec<Action>) {
        let items = self.chosen_items();
        let p = self.playlist();
        let all_here = items.iter().all(|&i| {
            p.items
                .get(i)
                .is_some_and(|id| self.model.store.get(*id).is_some())
        });
        let lazy = match self.lazy.as_mut() {
            Some(l) if !all_here => l,
            _ => {
                let tracks = self.chosen();
                if !tracks.is_empty() {
                    out.push(Action::Send(tracks, mode));
                }
                return;
            }
        };
        if lazy.sending.is_some() {
            return;
        }
        let ids: Vec<i64> = items
            .iter()
            .filter_map(|&i| lazy.ids.get(i).copied())
            .collect();
        if lazy.source.fetch(
            self.seq | SEND_TAG,
            ids,
            lazy.tx.clone(),
            self.d.win.poster(),
            APP_ROWS,
        ) {
            lazy.sending = Some(mode);
        }
    }

    /// New text in the query box: compile it for the error line, search when valid.
    fn query_changed(&mut self, out: &mut Vec<Action>) {
        let text = self.edit.as_ref().map(|e| e.text()).unwrap_or_default();
        if text.trim().is_empty() {
            self.error = None;
            self.seq += 1;
            self.set_results(self.seq, SearchResults::default());
            return;
        }
        match query::compile(&text, 0) {
            Ok(_) => {
                self.error = None;
                self.seq += 1;
                out.push(Action::Search {
                    seq: self.seq,
                    query: text,
                });
            }
            // §10.3: the message goes under the box, the results stay.
            Err(e) => self.error = Some(e.to_string()),
        }
        self.d.win.invalidate();
    }

    /// Results of search `seq` (older ones are ignored).
    pub fn set_results(&mut self, seq: u64, results: SearchResults) {
        if seq != self.seq {
            return;
        }
        let mut store = TrackStore::new();
        let SearchResults {
            ids,
            rows,
            groups,
            titles,
            source,
        } = results;
        let complete = rows.len() == ids.len();
        let items: Vec<u32> = match source {
            Some(source) if !complete => {
                // Track `i + 1` is result `i`; the first rows came along.
                for (i, mut t) in rows.into_iter().enumerate() {
                    t.id = i as u32 + 1;
                    store.upsert(t);
                }
                let n = ids.len() as u32;
                self.lazy = Some(Lazy::new(ids, groups, source));
                self.cache.titles = titles;
                (1..=n).collect()
            }
            _ => {
                self.lazy = None;
                rows.into_iter().map(|t| store.upsert(t)).collect()
            }
        };
        self.model.store = store;
        let mut p = Playlist::with_items("Library Search", items);
        p.focus = None;
        self.model.playlists = vec![p];
        self.hover_row = None;
        self.rebuild_cache();
        self.clamp_scroll();
        self.update_buttons();
        self.d.win.invalidate();
    }

    /// A failed search (the database reports it like a query error).
    pub fn set_error(&mut self, seq: u64, msg: String) {
        if seq == self.seq {
            self.error = Some(msg);
            self.d.win.invalidate();
        }
    }

    fn row_at(&self, x: i32, y: i32) -> Option<RowAt> {
        if !self.l.rows.contains(x, y) {
            return None;
        }
        let sy = (y - self.l.rows.y) as i64 + self.playlist().scroll_y;
        self.cache.groups.at(sy.max(0) as u64)
    }

    fn set_focus(&mut self, f: Focus) {
        self.focus = f;
        match f {
            Focus::Query => {
                if let Some(e) = &self.edit {
                    e.focus();
                }
            }
            _ => self.d.win.focus(),
        }
        self.d.win.invalidate();
    }

    fn next_focus(&mut self, back: bool) {
        self.cues = true;
        let mut order = vec![Focus::Query, Focus::List];
        for i in 0..MODES.len() {
            if !self.buttons.disabled.get(i).copied().unwrap_or(false) {
                order.push(Focus::Button(i));
            }
        }
        let cur = order.iter().position(|&f| f == self.focus).unwrap_or(0);
        let n = order.len();
        let next = if back {
            (cur + n - 1) % n
        } else {
            (cur + 1) % n
        };
        self.set_focus(order[next]);
    }

    fn press(&mut self, i: usize, out: &mut Vec<Action>) {
        if let (false, Some(&mode)) = (self.playlist().is_empty(), MODES.get(i)) {
            self.send(mode, out);
        }
    }

    fn move_focus_row(&mut self, to: usize, shift: bool) {
        let p = self.playlist_mut();
        if p.is_empty() {
            return;
        }
        let to = to.min(p.len() - 1);
        if shift {
            p.shift_click(to, false);
        } else {
            p.click(to);
        }
        self.ensure_visible(to);
        self.d.win.invalidate();
    }

    fn list_key(&mut self, vk: u32, shift: bool, ctrl: bool) -> bool {
        let n = self.playlist().len();
        if n == 0 {
            return false;
        }
        let page = (self.l.rows.h / self.cache.groups.row_h.max(1) as i32).max(1) as usize;
        let cur = self.playlist().focus.unwrap_or(0);
        match vk {
            VK_UP => self.move_focus_row(cur.saturating_sub(1), shift),
            VK_DOWN => self.move_focus_row((cur + 1).min(n - 1), shift),
            VK_PRIOR => self.move_focus_row(cur.saturating_sub(page), shift),
            VK_NEXT => self.move_focus_row((cur + page).min(n - 1), shift),
            VK_HOME => self.move_focus_row(0, shift),
            VK_END => self.move_focus_row(n - 1, shift),
            VK_A if ctrl => {
                self.playlist_mut().select_all();
                self.d.win.invalidate();
            }
            _ => return false,
        }
        true
    }

    /// Handles an event of this window; `None` lets the default procedure run.
    pub fn on_event(&mut self, env: &Env, ev: Event, out: &mut Vec<Action>) -> Option<isize> {
        match ev {
            Event::Paint => {
                self.fetch_visible();
                self.paint(env);
                Some(0)
            }
            Event::App { msg: APP_ROWS, .. } => {
                self.rows_arrived(out);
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
                if let Some(e) = self.edit.as_mut() {
                    style_edit(e, self.d.win, env.t, self.d.scale, env.t.search_bg);
                }
                self.layout(env);
                None
            }
            Event::Command { id, code, .. } if id == EDIT_ID => {
                if code == EN_CHANGE {
                    self.query_changed(out);
                } else if code == EN_SETFOCUS {
                    self.focus = Focus::Query;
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
                    self.press(0, out);
                    Some(0)
                }
                VK_TAB => {
                    self.next_focus(mods.shift);
                    Some(0)
                }
                VK_DOWN => {
                    self.set_focus(Focus::List);
                    if self.playlist().focus.is_none() {
                        self.move_focus_row(0, false);
                    }
                    Some(0)
                }
                _ => None,
            },
            Event::KeyDown { vk, mods, .. } => {
                match vk {
                    VK_ESCAPE => out.push(Action::Close),
                    VK_TAB => self.next_focus(mods.shift),
                    VK_RETURN => match self.focus {
                        Focus::Button(i) => self.press(i, out),
                        _ => self.press(0, out),
                    },
                    0x20 if matches!(self.focus, Focus::Button(_)) => {
                        if let Focus::Button(i) = self.focus {
                            self.press(i, out);
                        }
                    }
                    _ => {
                        if self.focus == Focus::List {
                            self.list_key(vk, mods.shift, mods.ctrl);
                        }
                    }
                }
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                if let Some((y0, s0)) = self.sb_drag {
                    let content = self.cache.groups.total_height() as f64;
                    let track = self.l.scrollbar.h.max(1) as f64;
                    let dy = (y - y0) as f64 * content / track;
                    self.scroll_to(s0 + dy.round() as i64);
                    return Some(0);
                }
                let mut dirty = self.buttons.hover_at(x, y);
                let hr = match self.row_at(x, y) {
                    Some(RowAt::Item(i)) => Some(i),
                    _ => None,
                };
                if hr != self.hover_row {
                    self.hover_row = hr;
                    dirty = true;
                }
                let sbh = self.l.scrollbar.contains(x, y);
                if sbh != self.sb_hover {
                    self.sb_hover = sbh;
                    dirty = true;
                }
                if dirty {
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseLeave => {
                self.buttons.hover = None;
                self.hover_row = None;
                self.sb_hover = false;
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseDown {
                button: MouseButton::Left,
                x,
                y,
                mods,
                ..
            } => {
                if let Some(i) = self.buttons.at(x, y) {
                    self.buttons.pressed = Some(i);
                    self.buttons.hover = Some(i);
                    self.d.win.set_capture();
                    self.set_focus(Focus::Button(i));
                } else if self.l.scrollbar.contains(x, y) {
                    let thumb = self.thumb();
                    match thumb {
                        Some(t) if t.contains(x, y) => {
                            self.sb_drag = Some((y, self.playlist().scroll_y));
                            self.d.win.set_capture();
                        }
                        Some(t) => {
                            let page = self.l.rows.h as i64;
                            let s = self.playlist().scroll_y;
                            self.scroll_to(if y < t.y { s - page } else { s + page });
                        }
                        None => {}
                    }
                } else if let Some(r) = self.row_at(x, y) {
                    self.set_focus(Focus::List);
                    match r {
                        RowAt::Item(i) => {
                            let p = self.playlist_mut();
                            if mods.shift {
                                p.shift_click(i, mods.ctrl);
                            } else if mods.ctrl {
                                p.ctrl_click(i);
                            } else {
                                p.click(i);
                            }
                        }
                        RowAt::Header(g) => {
                            if let Some(span) = self.cache.groups.spans.get(g) {
                                let (a, b) = (
                                    span.first as usize,
                                    (span.first + span.len).saturating_sub(1) as usize,
                                );
                                let p = self.playlist_mut();
                                if !mods.ctrl {
                                    p.clear_selection();
                                }
                                p.select_range(a, b, true);
                                p.focus = Some(a);
                                p.anchor = Some(a);
                            }
                        }
                    }
                    self.d.win.invalidate();
                } else if self.l.rows.contains(x, y) {
                    self.set_focus(Focus::List);
                    self.playlist_mut().clear_selection();
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseUp {
                button: MouseButton::Left,
                x,
                y,
                ..
            } => {
                if self.sb_drag.take().is_some() {
                    window::WindowId::release_capture();
                    self.d.win.invalidate();
                    return Some(0);
                }
                if let Some(i) = self.buttons.release(x, y) {
                    self.press(i, out);
                }
                window::WindowId::release_capture();
                self.d.win.invalidate();
                Some(0)
            }
            Event::CaptureLost => {
                self.sb_drag = None;
                self.buttons.pressed = None;
                self.d.win.invalidate();
                Some(0)
            }
            Event::Wheel { delta, .. } => {
                let lines = window::wheel_scroll_lines().max(1) as i64;
                let step = lines * self.cache.groups.row_h as i64 * delta as i64 / 120;
                let s = self.playlist().scroll_y;
                self.scroll_to(s - step);
                Some(0)
            }
            Event::SetFocus => {
                if self.focus == Focus::Query {
                    if let Some(e) = &self.edit {
                        e.focus();
                    }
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

    fn thumb(&self) -> Option<Rect> {
        listview::thumb_rect(
            self.l.scrollbar,
            self.cache.groups.total_height(),
            self.l.rows.h,
            self.playlist().scroll_y,
            false,
            self.d.scale,
        )
    }

    fn paint(&mut self, env: &Env) {
        let query_focus = self.edit.as_ref().is_some_and(|e| e.has_focus());
        let list_focus = self.focus == Focus::List && self.d.win.has_focus();
        let button_focus = match self.focus {
            Focus::Button(i) if self.cues && self.d.win.has_focus() => Some(i),
            _ => None,
        };
        let thumb = self.thumb();
        let sb_state = if self.sb_drag.is_some() {
            ScrollState::Drag
        } else if self.sb_hover {
            ScrollState::Hover
        } else {
            ScrollState::Normal
        };
        let SearchWindow {
            d,
            model,
            cache,
            cols,
            custom,
            error,
            buttons,
            hover_row,
            l,
            ..
        } = self;
        let p = Paint {
            model,
            cache,
            cols,
            custom,
            error: error.as_deref(),
            buttons,
            hover_row: *hover_row,
            l,
            query_focus,
            list_focus,
            button_focus,
            thumb,
            sb_state,
            size: (d.w, d.h),
            scale: d.scale,
            query_text: None,
        };
        d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

/// Places the query box, error line, result list and buttons in a `w`×`h` client area.
fn compute_layout(gfx: &Gfx, w: i32, h: i32, s: f32, buttons: &mut Buttons) -> Layout {
    let pad = px(PAD, s);
    let query = Rect::new(pad, pad, (w - 2 * pad).max(0), px(EDIT_H, s));
    let error = Rect::new(pad, query.bottom() + px(4, s), query.w, px(16, s));
    let bh = px(BUTTON_H, s);
    let row = Rect::new(pad, h - pad - bh, (w - 2 * pad).max(0), bh);
    buttons.labels = labels().to_vec();
    buttons.layout(gfx, row, s);
    let top = error.bottom() + px(4, s);
    let frame = Rect::new(pad, top, query.w, (row.y - pad - top).max(0));
    let inner = frame.inset(1, 1, 1, 1);
    let sb = px(SCROLLBAR, s);
    let header = Rect::new(inner.x, inner.y, (inner.w - sb).max(0), px(HEADER_H, s));
    let rows = Rect::new(
        inner.x,
        header.bottom(),
        header.w,
        (inner.bottom() - header.bottom()).max(0),
    );
    let scrollbar = Rect::new(inner.right() - sb, inner.y, sb, inner.h.max(0));
    Layout {
        query,
        error,
        frame,
        header,
        rows,
        scrollbar,
    }
}

/// Everything the window draws (shared by the window and snapshot mode).
struct Paint<'a> {
    model: &'a Model,
    cache: &'a ListCache,
    cols: &'a [ColumnSpec],
    custom: &'a CustomColumns,
    error: Option<&'a str>,
    buttons: &'a Buttons,
    hover_row: Option<usize>,
    l: &'a Layout,
    query_focus: bool,
    list_focus: bool,
    button_focus: Option<usize>,
    thumb: Option<Rect>,
    sb_state: ScrollState,
    size: (i32, i32),
    scale: f32,
    /// Snapshot mode has no native EDIT: its text is drawn in its place.
    query_text: Option<&'a str>,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let s = p.scale;
    let cx = Ctx::new(c, t, s);
    let l = p.l;
    c.fill(Rect::new(0, 0, p.size.0, p.size.1), t.chrome_bg);
    controls::draw_search_frame(&cx, l.query, p.query_focus);
    if let Some(q) = p.query_text {
        let r = controls::edit_child_rect(l.query, s);
        cx.text(q, r.inset(0, 0, 0, px(3, s)), t.text);
    }
    if let Some(e) = p.error {
        cx.text(e, l.error, t.text_secondary);
    }
    c.frame(l.frame, t.line, 1);
    let no_art = |_k: u64| -> Option<&crate::sys::d2d::PixelImage> { None };
    let view = ListView {
        model: p.model,
        playlist: 0,
        cache: p.cache,
        cols: p.cols,
        style: ListStyle {
            group: GroupStyle::A,
            scrollbar_w: px(SCROLLBAR, s),
            thin_scrollbar: false,
            secondary_numbers: t.dark,
        },
        active: p.list_focus,
        hover_row: p.hover_row,
        header_hover: None,
        header_pressed: None,
        sort: None,
        custom: p.custom,
        scroll: p.sb_state,
        insert_mark: None,
        header_insert: None,
        art: &no_art,
    };
    listview::draw_header(&cx, l.header, &view);
    if p.model.playlists.first().is_some_and(|pl| pl.is_empty()) {
        // No "This playlist is empty" hint here: an empty result is just empty.
        c.fill(l.rows, t.surface);
    } else {
        listview::draw_rows(&cx, l.rows, &view);
    }
    listview::draw_scrollbar(&cx, l.scrollbar, p.thumb, p.sb_state);
    p.buttons.draw(&cx, p.button_focus);
}

/// Snapshot mode (`--dialog library-search`, §20.2): the window at its default
/// size showing `query` and its results.
pub fn snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    query_text: &str,
    tracks: Vec<TrackInfo>,
    cols: &[ColumnSpec],
    group_format: &str,
) -> SysResult<BitmapTarget> {
    let (w, h) = (px(760, scale), px(500, scale));
    let mut buttons = Buttons::new(&labels(), Some(0));
    let l = compute_layout(gfx, w, h, scale, &mut buttons);
    let error = match query::compile(query_text, 0) {
        Err(e) if !query_text.trim().is_empty() => Some(e.to_string()),
        _ => None,
    };
    let mut model = Model::new();
    let mut store = TrackStore::new();
    let ids: Vec<u32> = tracks.into_iter().map(|t| store.upsert(t)).collect();
    model.store = store;
    let mut pl = Playlist::with_items("Library Search", ids);
    pl.focus = None;
    model.playlists = vec![pl];
    let cache = build_cache(
        &model,
        0,
        group_format,
        px(ROW_H, scale) as u32,
        px(GROUP_H, scale) as u32,
    );
    let empty = model.playlists[0].is_empty();
    buttons.disabled = vec![empty; MODES.len()];
    let thumb = listview::thumb_rect(
        l.scrollbar,
        cache.groups.total_height(),
        l.rows.h,
        0,
        false,
        scale,
    );
    let custom = CustomColumns::default();
    let p = Paint {
        model: &model,
        cache: &cache,
        cols,
        custom: &custom,
        error: error.as_deref(),
        buttons: &buttons,
        hover_row: None,
        l: &l,
        query_focus: true,
        list_focus: false,
        button_focus: None,
        thumb,
        sb_state: ScrollState::Normal,
        size: (w, h),
        scale,
        query_text: Some(query_text),
    };
    let target = gfx.bitmap_target(w as u32, h as u32)?;
    target.draw(gfx, |c| paint(c, t, &p))?;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(i: usize) -> TrackInfo {
        TrackInfo {
            path: format!("C:\\M\\{i:05}.flac"),
            title: format!("T{i}"),
            ..TrackInfo::default()
        }
    }

    #[test]
    fn lazy_rows_stay_within_the_limit() {
        const N: usize = 5000;
        let db = |i: usize| 10_000 + i as i64;
        let mut lazy = Lazy::new((0..N).map(db).collect(), vec![0; N], RowSource::closed());
        let mut store = TrackStore::new();
        for i in 0..SEARCH_ROWS {
            let mut t = row(i);
            t.id = i as u32 + 1;
            store.upsert(t);
        }
        // The first rows came with the results.
        assert!(lazy.want(&store, 0..90).is_empty());
        let mut seen_again = false;
        let positions = [
            1000, 4000, 2500, 0, 4910, 3000, 3500, 2000, 1500, 1000, 300, 4999,
        ];
        for (k, pos) in positions.into_iter().enumerate() {
            let window = pos..(pos + 90).min(N);
            let want = lazy.want(&store, window.clone());
            let missing: Vec<i64> = window
                .clone()
                .filter(|&i| store.get(i as u32 + 1).is_none())
                .map(db)
                .collect();
            assert_eq!(want, missing, "position {pos}");
            // Asked once: the next paint does not ask again before they come.
            assert!(lazy.want(&store, window.clone()).is_empty());
            seen_again |= k > 0 && !want.is_empty() && pos == 1000;
            let rows: Vec<(i64, TrackInfo)> = want
                .iter()
                .map(|&d| (d, row((d - 10_000) as usize)))
                .chain([(99, row(99))]) // not asked: ignored
                .collect();
            assert_eq!(lazy.arrive(&mut store, rows), !want.is_empty());
            assert!(store.len() <= SEARCH_ROWS, "{}", store.len());
            for i in window {
                let t = store.get(i as u32 + 1).expect("shown rows stay");
                assert_eq!(t.title, format!("T{i}"));
            }
        }
        assert!(seen_again, "rows dropped earlier are read again");
        assert!(lazy.asked.is_empty());
    }
}

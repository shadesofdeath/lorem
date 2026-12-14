//! Search lyrics (§7.7, 760×480 since Faz 50; §13.2): Artist, Title, Album and Duration
//! fields with a Search button, the LRCLIB results (Source, Artist, Title,
//! Album, Duration, Synced ✓) on the left, a preview of the selected record on
//! the right, Use · Cancel.
//!
//! The dialog does no network I/O: Search returns [`Action::LyricsSearch`]
//! and the application answers with [`LyricsSearchDialog::set_results`]. Use
//! returns [`Action::LyricsUse`] followed by [`Action::Close`].

use super::{style_edit, Action, Buttons, DialogWin, Env};
use crate::geom::{px, Rect};
use crate::lyrics::lrc;
use crate::lyrics::lrclib::LrclibRecord;
use crate::sys::d2d::{Align, BitmapTarget, Canvas, Gfx};
use crate::sys::edit::Edit;
use crate::sys::window::{self, Event, MouseButton, WindowId};
use crate::sys::SysResult;
use crate::t;
use crate::ui::draw::Ctx;
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, BUTTON_GAP, BUTTON_H, EDIT_H};
use crate::ui::widgets::listview::{draw_scrollbar, thumb_rect, ScrollState};
use crate::util::text::format_duration;

/// Client size (§7.7 gives 640×440; Faz 50 widened it: at 640 the result
/// columns cut artist, title and album to a few letters, and the preview its lines).
const SIZE: (i32, i32) = (760, 480);
const PAD: i32 = 12;
const LABEL_W: i32 = 56;
/// Space between the two field rows.
const ROW_GAP: i32 = 6;
const HEADER_H: i32 = 20;
const ROW_H: i32 = 19;
const SCROLL_W: i32 = 12;
const CELL_PAD: i32 = 6;
/// Fixed column widths (their labels fit): Source, Duration, Synced. Artist,
/// Title and Album share the rest 3 : 4 : 3.
const SOURCE_W: i32 = 50;
const DURATION_W: i32 = 46;
const SYNCED_W: i32 = 52;
/// Share of the middle row taken by the results list (percent).
const LIST_SHARE: i32 = 65;
/// Preview text: one 12 px line per row, body padding 8 10 (§7.5 lyrics body).
const LINE_H: i32 = 16;
const PREVIEW_PAD_Y: i32 = 8;
const PREVIEW_PAD_X: i32 = 10;
const FIELD_IDS: [u16; 4] = [250, 251, 252, 253];
const EN_SETFOCUS: u16 = 0x0100;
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

/// Artist:, Title:, Album:, Duration:. The dialog's texts are read when it lays
/// out and paints (§18), so a language change shows after
/// [`LyricsSearchDialog::relabel`].
fn labels() -> [&'static str; 4] {
    [
        t!("dialog.lyrics_search.artist"),
        t!("dialog.lyrics_search.title_label"),
        t!("dialog.lyrics_search.album"),
        t!("dialog.lyrics_search.duration"),
    ]
}

/// Source, Artist, Title, Album, Duration, Synced.
fn columns_text() -> [&'static str; 6] {
    [
        t!("dialog.lyrics_search.source"),
        t!("field.artist"),
        t!("field.title"),
        t!("field.album"),
        t!("props.duration"),
        t!("dialog.lyrics_search.synced"),
    ]
}
const COLUMN_ALIGN: [Align; 6] = [
    Align::Left,
    Align::Left,
    Align::Left,
    Align::Left,
    Align::Right,
    Align::Center,
];
fn search_label() -> &'static str {
    t!("common.search")
}

/// Use, Cancel.
fn button_labels() -> [&'static str; 2] {
    [t!("dialog.lyrics_search.use"), t!("common.cancel")]
}

/// The only source the dialog searches.
pub const SOURCE: &str = "LRCLIB";
const CHECK: &str = "\u{2713}";

/// What the fields start with (usually the selected track).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SearchInit {
    pub artist: String,
    pub title: String,
    pub album: String,
    /// 0 = unknown (the Duration field stays empty).
    pub duration_ms: u64,
}

impl SearchInit {
    /// Artist, Title, Album, Duration (`m:ss`) as the fields show them.
    fn texts(&self) -> [String; 4] {
        [
            self.artist.clone(),
            self.title.clone(),
            self.album.clone(),
            if self.duration_ms == 0 {
                String::new()
            } else {
                format_duration(self.duration_ms)
            },
        ]
    }
}

/// The search text: the non-empty Artist, Title and Album fields, trimmed and
/// joined by spaces.
pub fn compose_query(artist: &str, title: &str, album: &str) -> String {
    [artist, title, album]
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Seconds in a Duration field: `m:ss`, `h:mm:ss` (two-digit `mm` / `ss`
/// below 60) or whole seconds. `None` when empty, malformed or zero.
pub fn parse_duration(s: &str) -> Option<f64> {
    fn number(p: &str, max_len: usize) -> Option<u64> {
        if p.is_empty() || p.len() > max_len || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        p.parse().ok()
    }
    fn sixty(p: &str) -> Option<u64> {
        number(p, 2).filter(|&v| p.len() == 2 && v < 60)
    }
    let parts: Vec<&str> = s.trim().split(':').collect();
    let secs = match parts.as_slice() {
        [sec] => number(sec, 6)?,
        [m, sec] => number(m, 4)? * 60 + sixty(sec)?,
        [h, m, sec] => number(h, 3)? * 3600 + sixty(m)? * 60 + sixty(sec)?,
        _ => return None,
    };
    (secs > 0).then_some(secs as f64)
}

/// Stable sort by distance from `target` seconds; records without a duration
/// go last.
pub fn sort_by_duration(records: &mut [LrclibRecord], target: f64) {
    let distance = |r: &LrclibRecord| {
        if r.duration.is_finite() && r.duration > 0.0 {
            (r.duration - target).abs()
        } else {
            f64::INFINITY
        }
    };
    records.sort_by(|a, b| distance(a).total_cmp(&distance(b)));
}

/// A record's duration (seconds) as `m:ss`, rounded; empty when unknown.
pub fn format_seconds(secs: f64) -> String {
    if !secs.is_finite() || secs < 0.5 {
        return String::new();
    }
    format_duration(secs.round() as u64 * 1000)
}

/// What the preview pane shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Preview {
    /// Nothing selected.
    #[default]
    Empty,
    /// Lyric lines without time tags.
    Lines(Vec<String>),
    Instrumental,
    NoLyrics,
}

/// Preview of a record, in the order the lyrics resolver uses: synced (LRC)
/// lyrics with the time tags removed, else the plain text, else
/// `Instrumental` / `No lyrics`.
pub fn preview_of(r: &LrclibRecord) -> Preview {
    if let Some(text) = r.synced_lyrics.as_deref().filter(|t| lrc::is_lrc(t)) {
        return Preview::Lines(lrc::parse(text).lines.into_iter().map(|l| l.text).collect());
    }
    if let Some(text) = r.plain_lyrics.as_deref().or(r.synced_lyrics.as_deref()) {
        let lines = plain_lines(text);
        if !lines.is_empty() {
            return Preview::Lines(lines);
        }
    }
    if r.instrumental {
        Preview::Instrumental
    } else {
        Preview::NoLyrics
    }
}

/// Lines of plain lyrics without the blank lines around them.
fn plain_lines(text: &str) -> Vec<String> {
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    match (
        lines.iter().position(|l| !l.is_empty()),
        lines.iter().rposition(|l| !l.is_empty()),
    ) {
        (Some(a), Some(b)) => lines[a..=b].iter().map(|l| l.to_string()).collect(),
        _ => Vec::new(),
    }
}

fn preview_len(p: &Preview) -> usize {
    match p {
        Preview::Lines(l) => l.len(),
        _ => 0,
    }
}

/// Height of the preview text including its padding.
fn preview_content_h(lines: usize, s: f32) -> i32 {
    if lines == 0 {
        0
    } else {
        lines as i32 * px(LINE_H, s) + 2 * px(PREVIEW_PAD_Y, s)
    }
}

/// What the list area shows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum ListState {
    /// Before the first search.
    #[default]
    Idle,
    Searching,
    /// Results arrived (possibly none).
    Done,
    /// The application's error text.
    Error(String),
}

/// The search state without the window.
#[derive(Debug, Default)]
struct Model {
    seq: u64,
    state: ListState,
    records: Vec<LrclibRecord>,
    sel: Option<usize>,
}

impl Model {
    /// Starts a search for the fields: `(seq, query)`, or `None` (nothing
    /// happens) when the query is empty.
    fn begin(&mut self, artist: &str, title: &str, album: &str) -> Option<(u64, String)> {
        let query = compose_query(artist, title, album);
        if query.is_empty() {
            return None;
        }
        self.seq += 1;
        self.state = ListState::Searching;
        self.records.clear();
        self.sel = None;
        Some((self.seq, query))
    }

    /// The answer to search `seq`; `duration` is the Duration field. Returns
    /// false (and changes nothing) for a stale or repeated answer.
    fn finish(
        &mut self,
        seq: u64,
        result: Result<Vec<LrclibRecord>, String>,
        duration: &str,
    ) -> bool {
        if seq != self.seq || self.state != ListState::Searching {
            return false;
        }
        match result {
            Ok(mut records) => {
                if let Some(target) = parse_duration(duration) {
                    sort_by_duration(&mut records, target);
                }
                self.sel = (!records.is_empty()).then_some(0);
                self.records = records;
                self.state = ListState::Done;
            }
            Err(e) => {
                self.records.clear();
                self.sel = None;
                self.state = ListState::Error(e);
            }
        }
        true
    }

    fn selected(&self) -> Option<&LrclibRecord> {
        self.sel.and_then(|i| self.records.get(i))
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Field(usize),
    Search,
    List,
    Button(usize),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Pane {
    List,
    Preview,
}

/// Widths from measured text the layout needs.
#[derive(Copy, Clone, Debug)]
struct Widths {
    search: i32,
    buttons: [i32; 2],
    /// The field labels' column: [`LABEL_W`], wider for a label that does not
    /// fit (a longer translation, §18).
    label: i32,
    /// Source, Duration and Synced: [`SOURCE_W`], [`DURATION_W`] and
    /// [`SYNCED_W`], wider for a header text that does not fit.
    fixed: [i32; 3],
}

impl Widths {
    fn measure(gfx: &Gfx, s: f32) -> Widths {
        let text = |l: &str| gfx.measure(l, crate::ui::draw::font(s, crate::ui::draw::W_REGULAR));
        // A width grows only when its text does not fit: the §7.7 layout stays.
        let fit = |base: i32, label: &str, pad: i32| {
            let w = text(label);
            if w <= (base - pad) as f32 {
                base
            } else {
                w.ceil() as i32 + pad
            }
        };
        let label = labels()
            .iter()
            .map(|l| fit(px(LABEL_W, s), l, px(2, s)))
            .max()
            .unwrap_or(0)
            .max(px(LABEL_W, s));
        let cols = columns_text();
        let cp = px(CELL_PAD, s);
        Widths {
            search: controls::button_width(gfx, search_label(), s),
            buttons: button_labels().map(|b| controls::button_width(gfx, b, s)),
            label: if label > px(LABEL_W, s) {
                label + px(6, s)
            } else {
                label
            },
            fixed: [
                fit(px(SOURCE_W, s), cols[0], 2 * cp),
                // Right-aligned: the left padding is 2 (see `paint_list`).
                fit(px(DURATION_W, s), cols[4], cp + px(2, s)),
                fit(px(SYNCED_W, s), cols[5], 2 * cp),
            ],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Layout {
    /// Artist, Title, Album, Duration.
    labels: [Rect; 4],
    fields: [Rect; 4],
    search: Rect,
    list: Rect,
    header: Rect,
    /// Result rows (without the scrollbar).
    rows: Rect,
    sb: Option<Rect>,
    /// (x offset from `rows.x`, width) of each column.
    cols: [(i32, i32); 6],
    preview: Rect,
    pheader: Rect,
    /// Preview text area (without the scrollbar).
    pbody: Rect,
    psb: Option<Rect>,
    /// Use, Cancel.
    buttons: [Rect; 2],
}

/// Column offsets and widths for a list `width` pixels wide; `fixed` are the
/// Source, Duration and Synced widths.
fn columns(width: i32, fixed: [i32; 3]) -> [(i32, i32); 6] {
    let [source, duration, synced] = fixed;
    let flex = (width - source - duration - synced).max(0);
    let (artist, title) = (flex * 3 / 10, flex * 4 / 10);
    let widths = [
        source,
        artist,
        title,
        flex - artist - title,
        duration,
        synced,
    ];
    let mut x = 0;
    widths.map(|w| {
        let c = (x, w);
        x += w;
        c
    })
}

/// The whole dialog for a client area of `w`×`h`; `rows` results and
/// `lines` preview lines decide where scrollbars appear.
fn compute_layout((w, h): (i32, i32), s: f32, rows: usize, lines: usize, bw: Widths) -> Layout {
    let pad = px(PAD, s);
    let lw = bw.label;
    let eh = px(EDIT_H, s);
    let bh = px(BUTTON_H, s);
    let gap = px(BUTTON_GAP, s);
    let avail = (w - 2 * pad).max(0);
    // Two field columns: Artist / Album on the left, Title / Duration on the right.
    let col_w = ((avail - pad) / 2).max(0);
    let (x0, x1) = (pad, pad + col_w + pad);
    let (y0, y1) = (pad, pad + eh + px(ROW_GAP, s));
    let artist = Rect::new(x0 + lw, y0, (col_w - lw).max(0), eh);
    let title = Rect::new(x1 + lw, y0, (w - pad - x1 - lw).max(0), eh);
    let album = Rect::new(x0 + lw, y1, (col_w - lw).max(0), eh);
    let search = Rect::new(w - pad - bw.search, y1 + eh - bh, bw.search, bh);
    let duration = Rect::new(x1 + lw, y1, (search.x - gap - x1 - lw).max(0), eh);
    let fields = [artist, title, album, duration];
    let labels = fields.map(|f| Rect::new(f.x - lw, f.y, lw, f.h));

    let by = h - pad - bh;
    let cancel = Rect::new(w - pad - bw.buttons[1], by, bw.buttons[1], bh);
    let use_ = Rect::new(cancel.x - gap - bw.buttons[0], by, bw.buttons[0], bh);

    let top = y1 + eh + pad;
    let mid_h = (by - pad - top).max(0);
    let list_w = ((avail - pad) * LIST_SHARE / 100).max(0);
    let list = Rect::new(pad, top, list_w, mid_h);
    let px0 = list.right() + pad;
    let preview = Rect::new(px0, top, (w - pad - px0).max(0), mid_h);

    let sw = px(SCROLL_W, s);
    let header_h = px(HEADER_H, s);
    // Header strip + body of a framed pane; the body loses `sw` on the right
    // when `content_h` overflows it.
    let split = |pane: Rect, content_h: i32| {
        let inner = pane.inset_all(1);
        let header = Rect::new(inner.x, inner.y, inner.w, header_h.min(inner.h));
        let body = Rect::new(
            inner.x,
            header.bottom(),
            inner.w,
            (inner.bottom() - header.bottom()).max(0),
        );
        if content_h > body.h {
            (
                header,
                Rect::new(body.x, body.y, (body.w - sw).max(0), body.h),
                Some(Rect::new(body.right() - sw, body.y, sw, body.h)),
            )
        } else {
            (header, body, None)
        }
    };
    let (header, body, sb) = split(list, rows as i32 * px(ROW_H, s));
    let (pheader, pbody, psb) = split(preview, preview_content_h(lines, s));
    Layout {
        labels,
        fields,
        search,
        list,
        header,
        rows: body,
        sb,
        cols: columns(body.w, bw.fixed),
        preview,
        pheader,
        pbody,
        psb,
        buttons: [use_, cancel],
    }
}

pub struct LyricsSearchDialog {
    pub d: DialogWin,
    /// Artist, Title, Album, Duration.
    fields: [Option<Edit>; 4],
    m: Model,
    preview: Preview,
    search_btn: Buttons,
    buttons: Buttons,
    focus: Focus,
    /// Focus rectangles appear once the keyboard is used (as in Windows).
    cues: bool,
    scroll: i32,
    pscroll: i32,
    /// Scroll thumb being dragged: pane, grab y, scroll at the grab.
    drag: Option<(Pane, i32, i32)>,
    l: Layout,
}

impl LyricsSearchDialog {
    pub fn open(owner: WindowId, env: &Env, init: SearchInit) -> Option<LyricsSearchDialog> {
        let d = DialogWin::create(
            owner,
            t!("dialog.lyrics_search.title"),
            SIZE,
            SIZE,
            false,
            env.t,
        )?;
        let mut dlg = LyricsSearchDialog {
            d,
            fields: Default::default(),
            m: Model::default(),
            preview: Preview::Empty,
            search_btn: Buttons::new(&[search_label()], None),
            buttons: Buttons::new(&button_labels(), Some(0)),
            focus: Focus::Field(0),
            cues: false,
            scroll: 0,
            pscroll: 0,
            drag: None,
            l: Layout::default(),
        };
        dlg.layout(env);
        dlg.update_enabled();
        let s = dlg.d.scale;
        for (i, text) in init.texts().iter().enumerate() {
            let r = controls::edit_child_rect(dlg.l.fields[i], s);
            match Edit::create(dlg.d.win, FIELD_IDS[i], r, false, 12) {
                Ok(mut e) => {
                    style_edit(&mut e, dlg.d.win, env.t, s, env.t.control_bg);
                    e.set_limit(256);
                    e.set_text(text);
                    dlg.fields[i] = Some(e);
                }
                Err(e) => crate::log_error!("lyrics search box: {e}"),
            }
        }
        dlg.d.win.show(window::Show::Normal);
        if let Some(e) = dlg.field(0) {
            e.focus();
            e.select_all();
        }
        Some(dlg)
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    pub fn activate(&self) {
        self.d.win.bring_to_front();
        match self.focus {
            Focus::Field(i) => {
                if let Some(e) = self.field(i) {
                    e.focus();
                }
            }
            _ => self.d.win.focus(),
        }
    }

    pub fn retheme(&mut self, env: &Env) {
        let s = self.d.scale;
        for e in self.fields.iter_mut().flatten() {
            style_edit(e, self.d.win, env.t, s, env.t.control_bg);
        }
        self.d.retheme(env.t);
        self.relabel(env);
    }

    /// The interface language changed (§18): the window title (a native text,
    /// set at creation) and a new layout, since label, column and button widths
    /// follow their texts. Also done by [`Self::retheme`].
    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(t!("dialog.lyrics_search.title"));
        self.layout(env);
    }

    /// The answer to the [`Action::LyricsSearch`] numbered `seq`: the records
    /// or an error text to show (e.g. `LRCLIB: rate limited`). Stale answers
    /// are ignored. With a valid Duration field the records are sorted by how
    /// close their duration is; the first one is selected.
    pub fn set_results(&mut self, env: &Env, seq: u64, result: Result<Vec<LrclibRecord>, String>) {
        let duration = self.text(3);
        if !self.m.finish(seq, result, &duration) {
            return;
        }
        self.scroll = 0;
        self.refresh(env);
    }

    fn field(&self, i: usize) -> Option<&Edit> {
        self.fields.get(i).and_then(Option::as_ref)
    }

    fn text(&self, i: usize) -> String {
        self.field(i).map(|e| e.text()).unwrap_or_default()
    }

    fn layout(&mut self, env: &Env) {
        let s = self.d.scale;
        self.l = compute_layout(
            (self.d.w, self.d.h),
            s,
            self.m.records.len(),
            preview_len(&self.preview),
            Widths::measure(env.gfx, s),
        );
        self.search_btn.labels = vec![search_label()];
        self.search_btn.rects = vec![self.l.search];
        self.buttons.labels = button_labels().to_vec();
        self.buttons.rects = self.l.buttons.to_vec();
        for (e, r) in self.fields.iter().zip(self.l.fields) {
            if let Some(e) = e {
                e.set_rect(controls::edit_child_rect(r, s));
            }
        }
        self.set_scroll(self.scroll);
        self.set_pscroll(self.pscroll);
        self.d.win.invalidate();
    }

    /// The results or the selection changed: preview, Use, scrollbars.
    fn refresh(&mut self, env: &Env) {
        self.preview = self.m.selected().map(preview_of).unwrap_or_default();
        self.pscroll = 0;
        self.update_enabled();
        self.layout(env);
        if let Some(i) = self.m.sel {
            self.ensure_visible(i);
        }
    }

    /// Use needs a selection; focus never stays on something unavailable.
    fn update_enabled(&mut self) {
        let none = self.m.sel.is_none();
        self.buttons.disabled = vec![none, false];
        if (none && self.focus == Focus::Button(0))
            || (self.m.records.is_empty() && self.focus == Focus::List)
        {
            self.focus = Focus::Search;
        }
    }

    fn row_h(&self) -> i32 {
        px(ROW_H, self.d.scale)
    }

    fn content_h(&self) -> i32 {
        self.m.records.len() as i32 * self.row_h()
    }

    fn max_scroll(&self) -> i32 {
        (self.content_h() - self.l.rows.h).max(0)
    }

    fn set_scroll(&mut self, v: i32) {
        let v = v.clamp(0, self.max_scroll());
        if v != self.scroll {
            self.scroll = v;
            self.d.win.invalidate();
        }
    }

    fn thumb(&self) -> Option<Rect> {
        thumb_rect(
            self.l.sb?,
            self.content_h() as u64,
            self.l.rows.h,
            self.scroll as i64,
            true,
            self.d.scale,
        )
    }

    fn pcontent_h(&self) -> i32 {
        preview_content_h(preview_len(&self.preview), self.d.scale)
    }

    fn max_pscroll(&self) -> i32 {
        (self.pcontent_h() - self.l.pbody.h).max(0)
    }

    fn set_pscroll(&mut self, v: i32) {
        let v = v.clamp(0, self.max_pscroll());
        if v != self.pscroll {
            self.pscroll = v;
            self.d.win.invalidate();
        }
    }

    fn pthumb(&self) -> Option<Rect> {
        thumb_rect(
            self.l.psb?,
            self.pcontent_h() as u64,
            self.l.pbody.h,
            self.pscroll as i64,
            true,
            self.d.scale,
        )
    }

    fn ensure_visible(&mut self, row: usize) {
        let h = self.row_h();
        let top = row as i32 * h;
        if top < self.scroll {
            self.set_scroll(top);
        } else if top + h > self.scroll + self.l.rows.h {
            self.set_scroll(top + h - self.l.rows.h);
        }
    }

    fn row_at(&self, x: i32, y: i32) -> Option<usize> {
        if !self.l.rows.contains(x, y) {
            return None;
        }
        let i = usize::try_from((y - self.l.rows.y + self.scroll) / self.row_h()).ok()?;
        (i < self.m.records.len()).then_some(i)
    }

    fn select(&mut self, env: &Env, i: usize) {
        if i >= self.m.records.len() {
            return;
        }
        if self.m.sel != Some(i) {
            self.m.sel = Some(i);
            self.refresh(env);
        } else {
            self.ensure_visible(i);
        }
        self.d.win.invalidate();
    }

    fn move_sel(&mut self, env: &Env, to: i64) {
        let n = self.m.records.len() as i64;
        if n == 0 {
            return;
        }
        let next = match (to, self.m.sel) {
            (i64::MIN, _) => 0,
            (i64::MAX, _) => n - 1,
            (d, Some(cur)) => (cur as i64 + d).clamp(0, n - 1),
            (_, None) => 0,
        };
        self.select(env, next as usize);
    }

    fn page_rows(&self) -> i64 {
        (self.l.rows.h / self.row_h()).max(1) as i64
    }

    fn search(&mut self, env: &Env, out: &mut Vec<Action>) {
        let (artist, title, album) = (self.text(0), self.text(1), self.text(2));
        let Some((seq, query)) = self.m.begin(&artist, &title, &album) else {
            return;
        };
        self.scroll = 0;
        self.refresh(env);
        out.push(Action::LyricsSearch { seq, query });
    }

    fn use_selected(&mut self, out: &mut Vec<Action>) {
        if let Some(r) = self.m.selected() {
            out.push(Action::LyricsUse(r.clone()));
            out.push(Action::Close);
        }
    }

    fn press(&mut self, i: usize, out: &mut Vec<Action>) {
        match i {
            0 => self.use_selected(out),
            _ => out.push(Action::Close),
        }
    }

    fn set_focus(&mut self, f: Focus) {
        self.focus = f;
        match f {
            Focus::Field(i) => {
                if let Some(e) = self.field(i) {
                    e.focus();
                }
            }
            _ => self.d.win.focus(),
        }
        self.d.win.invalidate();
    }

    /// Tab order: the four fields, Search, the list (when it has rows), Use
    /// (when enabled), Cancel.
    fn next_focus(&mut self, back: bool) {
        self.cues = true;
        let mut order: Vec<Focus> = (0..4).map(Focus::Field).collect();
        order.push(Focus::Search);
        if !self.m.records.is_empty() {
            order.push(Focus::List);
        }
        for i in 0..self.buttons.labels.len() {
            if !self.buttons.disabled.get(i).copied().unwrap_or(false) {
                order.push(Focus::Button(i));
            }
        }
        let n = order.len();
        let cur = order.iter().position(|&f| f == self.focus).unwrap_or(0);
        self.set_focus(
            order[if back {
                (cur + n - 1) % n
            } else {
                (cur + 1) % n
            }],
        );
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
                self.layout(env);
                None
            }
            Event::Command { id, code, .. } if FIELD_IDS.contains(&id) => {
                if code == EN_SETFOCUS {
                    if let Some(i) = FIELD_IDS.iter().position(|&f| f == id) {
                        self.focus = Focus::Field(i);
                    }
                    self.d.win.invalidate();
                } else if code == EN_KILLFOCUS {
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
                    self.search(env, out);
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
                    VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT | VK_HOME | VK_END
                        if self.focus == Focus::List =>
                    {
                        let page = self.page_rows();
                        self.move_sel(
                            env,
                            match vk {
                                VK_UP => -1,
                                VK_DOWN => 1,
                                VK_PRIOR => -page,
                                VK_NEXT => page,
                                VK_HOME => i64::MIN,
                                _ => i64::MAX,
                            },
                        );
                    }
                    VK_RETURN | VK_SPACE => match self.focus {
                        Focus::Button(i) => self.press(i, out),
                        Focus::Search => self.search(env, out),
                        Focus::List if vk == VK_RETURN => self.use_selected(out),
                        Focus::Field(_) if vk == VK_RETURN => self.search(env, out),
                        _ => {}
                    },
                    _ => {}
                }
                Some(0)
            }
            Event::Wheel { delta, x, y, .. } => {
                let lines = window::wheel_scroll_lines().clamp(1, 20) as i32;
                if self.l.preview.contains(x, y) {
                    let step = delta * lines * px(LINE_H, self.d.scale) / 120;
                    self.set_pscroll(self.pscroll - step);
                } else {
                    let step = delta * lines * self.row_h() / 120;
                    self.set_scroll(self.scroll - step);
                }
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                if let Some((pane, grab, s0)) = self.drag {
                    let (sb, th, max) = match pane {
                        Pane::List => (self.l.sb, self.thumb(), self.max_scroll()),
                        Pane::Preview => (self.l.psb, self.pthumb(), self.max_pscroll()),
                    };
                    if let (Some(sb), Some(th)) = (sb, th) {
                        let track = (sb.h - th.h).max(1);
                        let v = s0 + ((y - grab) as i64 * max as i64 / track as i64) as i32;
                        match pane {
                            Pane::List => self.set_scroll(v),
                            Pane::Preview => self.set_pscroll(v),
                        }
                    }
                    return Some(0);
                }
                let mut changed = self.buttons.hover_at(x, y);
                changed |= self.search_btn.hover_at(x, y);
                if changed {
                    self.d.win.invalidate();
                }
                Some(0)
            }
            Event::MouseLeave => {
                self.buttons.hover = None;
                self.search_btn.hover = None;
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
                window::WindowId::release_capture();
                self.drag = None;
                if let Some(i) = self.buttons.release(x, y) {
                    self.press(i, out);
                }
                if self.search_btn.release(x, y).is_some() {
                    self.search(env, out);
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::CaptureLost => {
                self.buttons.pressed = None;
                self.search_btn.pressed = None;
                self.drag = None;
                self.d.win.invalidate();
                Some(0)
            }
            Event::SetFocus => {
                if let Focus::Field(i) = self.focus {
                    if let Some(e) = self.field(i) {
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

    fn mouse_down(&mut self, env: &Env, x: i32, y: i32, double: bool, out: &mut Vec<Action>) {
        if let Some(i) = self.buttons.at(x, y) {
            self.buttons.pressed = Some(i);
            self.buttons.hover = Some(i);
            self.d.win.set_capture();
            self.set_focus(Focus::Button(i));
            return;
        }
        if self.search_btn.at(x, y).is_some() {
            self.search_btn.pressed = Some(0);
            self.search_btn.hover = Some(0);
            self.d.win.set_capture();
            self.set_focus(Focus::Search);
            return;
        }
        // The frame around a field's EDIT.
        if let Some(i) = self.l.fields.iter().position(|r| r.contains(x, y)) {
            self.set_focus(Focus::Field(i));
            return;
        }
        let bars = [
            (Pane::List, self.l.sb, self.thumb(), self.scroll),
            (Pane::Preview, self.l.psb, self.pthumb(), self.pscroll),
        ];
        for (pane, sb, th, cur) in bars {
            let (Some(sb), Some(th)) = (sb, th) else {
                continue;
            };
            if th.contains(x, y) {
                self.drag = Some((pane, y, cur));
                self.d.win.set_capture();
                return;
            }
            if sb.contains(x, y) {
                let next = |page: i32| if y < th.y { cur - page } else { cur + page };
                match pane {
                    Pane::List => self.set_scroll(next(self.l.rows.h - self.row_h())),
                    Pane::Preview => {
                        self.set_pscroll(next(self.l.pbody.h - px(LINE_H, self.d.scale)))
                    }
                }
                return;
            }
        }
        if self.l.rows.contains(x, y) && !self.m.records.is_empty() {
            self.focus = Focus::List;
            self.d.win.focus();
            if let Some(row) = self.row_at(x, y) {
                self.select(env, row);
                if double {
                    self.use_selected(out);
                }
            }
            self.d.win.invalidate();
        }
    }

    fn paint(&mut self, env: &Env) {
        let win_focus = self.d.win.has_focus();
        let field_focus = self
            .fields
            .iter()
            .position(|e| e.as_ref().is_some_and(|e| e.has_focus()));
        let button_focus = match self.focus {
            Focus::Button(i) if self.cues && win_focus => Some(i),
            _ => None,
        };
        let p = Paint {
            l: self.l,
            records: &self.m.records,
            sel: self.m.sel,
            state: &self.m.state,
            preview: &self.preview,
            search_btn: &self.search_btn,
            buttons: &self.buttons,
            field_focus,
            search_focus: self.focus == Focus::Search && self.cues && win_focus,
            list_focus: self.focus == Focus::List && win_focus,
            cues: self.cues,
            button_focus,
            scroll: self.scroll,
            pscroll: self.pscroll,
            thumb: self.thumb(),
            pthumb: self.pthumb(),
            drag: self.drag.map(|d| d.0),
            texts: None,
            size: (self.d.w, self.d.h),
            scale: self.d.scale,
        };
        let LyricsSearchDialog { d, .. } = self;
        d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

/// Everything the dialog draws (shared by the window and snapshot mode).
struct Paint<'a> {
    l: Layout,
    records: &'a [LrclibRecord],
    sel: Option<usize>,
    state: &'a ListState,
    preview: &'a Preview,
    search_btn: &'a Buttons,
    buttons: &'a Buttons,
    field_focus: Option<usize>,
    search_focus: bool,
    list_focus: bool,
    cues: bool,
    button_focus: Option<usize>,
    scroll: i32,
    pscroll: i32,
    thumb: Option<Rect>,
    pthumb: Option<Rect>,
    drag: Option<Pane>,
    /// Snapshot mode has no native EDITs: the field texts drawn in their place.
    texts: Option<[&'a str; 4]>,
    size: (i32, i32),
    scale: f32,
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let s = p.scale;
    let cx = Ctx::new(c, t, s);
    let l = &p.l;
    c.fill(Rect::new(0, 0, p.size.0, p.size.1), t.chrome_bg);
    let texts = labels();
    for (i, (&label, &field)) in l.labels.iter().zip(l.fields.iter()).enumerate() {
        cx.text(texts[i], label, t.text);
        controls::draw_edit_frame(&cx, field, p.field_focus == Some(i));
        if let Some(text) = p.texts.map(|texts| texts[i]) {
            let er = controls::edit_child_rect(field, s);
            cx.text(text, er.inset(0, 0, 0, px(3, s)), t.text);
        }
    }
    p.search_btn.draw(&cx, p.search_focus.then_some(0));
    paint_list(&cx, p);
    paint_preview(&cx, p);
    p.buttons.draw(&cx, p.button_focus);
}

/// A centred `text.secondary` message (list states, preview notes).
fn message(cx: &Ctx, r: Rect, text: &str) {
    let pad = cx.px(CELL_PAD);
    let style = cx.style(cx.t.text_secondary).align(Align::Center);
    cx.c.text(text, r.inset(0, pad, 0, pad), &style);
}

fn scroll_state(p: &Paint, pane: Pane) -> ScrollState {
    if p.drag == Some(pane) {
        ScrollState::Drag
    } else {
        ScrollState::Normal
    }
}

fn paint_list(cx: &Ctx, p: &Paint) {
    let (c, t, s) = (cx.c, cx.t, p.scale);
    let l = &p.l;
    let cp = px(CELL_PAD, s);
    c.fill(l.list, t.surface);
    c.frame(l.list, t.line, 1);
    let h = l.header;
    c.fill(h, t.header_bg);
    c.hline(h.x, h.bottom() - 1, h.w, t.line_header);
    let columns = columns_text();
    for (i, &(x, w)) in l.cols.iter().enumerate() {
        let cr = Rect::new(h.x + x, h.y, w, h.h - 1);
        if i + 1 < l.cols.len() {
            c.vline(cr.right() - 1, h.y, h.h - 1, t.line_header);
        }
        // Right-aligned labels may use the left padding (as in the playlist header).
        let lead = if COLUMN_ALIGN[i] == Align::Right {
            px(2, s)
        } else {
            cp
        };
        let style = cx.style(t.text_header).align(COLUMN_ALIGN[i]);
        c.text(columns[i], cr.inset(0, cp, 0, lead), &style);
    }
    let rows = l.rows;
    match p.state {
        ListState::Idle => message(cx, rows, t!("dialog.lyrics_search.hint")),
        ListState::Searching => message(cx, rows, t!("common.searching")),
        ListState::Error(e) => message(cx, rows, e),
        ListState::Done if p.records.is_empty() => {
            message(cx, rows, t!("dialog.lyrics_search.no_results"))
        }
        ListState::Done => {
            let row_h = px(ROW_H, s);
            c.push_clip(rows);
            for (i, r) in p.records.iter().enumerate() {
                let y = rows.y + i as i32 * row_h - p.scroll;
                if y + row_h <= rows.y || y >= rows.bottom() {
                    continue;
                }
                let rr = Rect::new(rows.x, y, rows.w, row_h);
                let selected = p.sel == Some(i);
                if selected {
                    c.fill(
                        rr,
                        if p.list_focus {
                            t.selection
                        } else {
                            t.selection_inactive
                        },
                    );
                }
                let color = if selected && p.list_focus {
                    t.selection_text
                } else {
                    t.text
                };
                let duration = format_seconds(r.duration);
                let synced = if r.synced_lyrics.is_some() { CHECK } else { "" };
                let cells = [
                    SOURCE,
                    r.artist_name.as_str(),
                    r.track_name.as_str(),
                    r.album_name.as_str(),
                    duration.as_str(),
                    synced,
                ];
                for (k, (&(x, w), cell)) in l.cols.iter().zip(cells).enumerate() {
                    let cr = Rect::new(rows.x + x + cp, y, (w - 2 * cp).max(0), row_h);
                    let style = cx.style(color).align(COLUMN_ALIGN[k]).tnum(k == 4);
                    c.text(cell, cr, &style);
                }
                if selected && p.cues && p.list_focus {
                    c.dotted_frame(rr, t.selection_text);
                }
            }
            c.pop_clip();
        }
    }
    if let Some(sb) = l.sb {
        draw_scrollbar(cx, sb, p.thumb, scroll_state(p, Pane::List));
    }
}

fn paint_preview(cx: &Ctx, p: &Paint) {
    let (c, t, s) = (cx.c, cx.t, p.scale);
    let l = &p.l;
    let cp = px(CELL_PAD, s);
    c.fill(l.preview, t.surface);
    c.frame(l.preview, t.line, 1);
    let h = l.pheader;
    c.fill(h, t.header_bg);
    c.hline(h.x, h.bottom() - 1, h.w, t.line_header);
    cx.text(
        t!("dialog.lyrics_search.preview"),
        h.inset(0, cp, 1, cp),
        t.text_header,
    );
    let body = l.pbody;
    match p.preview {
        Preview::Empty => {}
        Preview::Instrumental => message(cx, body, t!("lyrics.instrumental")),
        Preview::NoLyrics => message(cx, body, t!("dialog.lyrics_search.no_lyrics")),
        Preview::Lines(lines) => {
            let lh = px(LINE_H, s);
            let (pad_x, pad_y) = (px(PREVIEW_PAD_X, s), px(PREVIEW_PAD_Y, s));
            c.push_clip(body);
            for (i, line) in lines.iter().enumerate() {
                let y = body.y + pad_y + i as i32 * lh - p.pscroll;
                if y + lh <= body.y || y >= body.bottom() {
                    continue;
                }
                let r = Rect::new(body.x + pad_x, y, (body.w - 2 * pad_x).max(0), lh);
                cx.text(line, r, t.text);
            }
            c.pop_clip();
        }
    }
    if let Some(sb) = l.psb {
        draw_scrollbar(cx, sb, p.pthumb, scroll_state(p, Pane::Preview));
    }
}

/// Snapshot mode (`--dialog lyrics-search`, §20.2): the fields of `init`,
/// `records` as an answer (sorted like [`LyricsSearchDialog::set_results`])
/// with row `selected` selected, the Artist field focused.
pub fn snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    init: &SearchInit,
    records: Vec<LrclibRecord>,
    selected: Option<usize>,
) -> SysResult<BitmapTarget> {
    let (w, h) = (px(SIZE.0, scale), px(SIZE.1, scale));
    let texts = init.texts();
    let mut m = Model::default();
    let started = m.begin(&texts[0], &texts[1], &texts[2]);
    m.finish(
        started.map(|(seq, _)| seq).unwrap_or(0),
        Ok(records),
        &texts[3],
    );
    m.sel = selected.filter(|&i| i < m.records.len());
    let preview = m.selected().map(preview_of).unwrap_or_default();
    let l = compute_layout(
        (w, h),
        scale,
        m.records.len(),
        preview_len(&preview),
        Widths::measure(gfx, scale),
    );
    let mut search_btn = Buttons::new(&[search_label()], None);
    search_btn.rects = vec![l.search];
    let mut buttons = Buttons::new(&button_labels(), Some(0));
    buttons.rects = l.buttons.to_vec();
    buttons.disabled = vec![m.sel.is_none(), false];
    let thumb = l.sb.and_then(|sb| {
        thumb_rect(
            sb,
            (m.records.len() as i32 * px(ROW_H, scale)) as u64,
            l.rows.h,
            0,
            true,
            scale,
        )
    });
    let pthumb = l.psb.and_then(|sb| {
        thumb_rect(
            sb,
            preview_content_h(preview_len(&preview), scale) as u64,
            l.pbody.h,
            0,
            true,
            scale,
        )
    });
    let p = Paint {
        l,
        records: &m.records,
        sel: m.sel,
        state: &m.state,
        preview: &preview,
        search_btn: &search_btn,
        buttons: &buttons,
        field_focus: Some(0),
        search_focus: false,
        list_focus: false,
        cues: false,
        button_focus: None,
        scroll: 0,
        pscroll: 0,
        thumb,
        pthumb,
        drag: None,
        texts: Some([&texts[0], &texts[1], &texts[2], &texts[3]]),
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

    fn rec(id: u64, duration: f64) -> LrclibRecord {
        LrclibRecord {
            id,
            track_name: "Harbour Lights".into(),
            artist_name: "Northern Static".into(),
            album_name: "Low Tide Radio".into(),
            duration,
            ..Default::default()
        }
    }

    fn ids(records: &[LrclibRecord]) -> Vec<u64> {
        records.iter().map(|r| r.id).collect()
    }

    #[test]
    fn query_joins_the_non_empty_fields() {
        assert_eq!(
            compose_query("  Northern Static ", "Harbour Lights", ""),
            "Northern Static Harbour Lights"
        );
        assert_eq!(
            compose_query("Northern Static", "Harbour Lights", "Low Tide Radio"),
            "Northern Static Harbour Lights Low Tide Radio"
        );
        assert_eq!(compose_query("", " ", "Low Tide Radio"), "Low Tide Radio");
        assert_eq!(compose_query(" ", "\t", ""), "");
    }

    #[test]
    fn durations_parse() {
        assert_eq!(parse_duration("4:56"), Some(296.0));
        assert_eq!(parse_duration(" 4:56 "), Some(296.0));
        assert_eq!(parse_duration("12:05"), Some(725.0));
        assert_eq!(parse_duration("1:02:03"), Some(3723.0));
        assert_eq!(parse_duration("296"), Some(296.0));
        for bad in [
            "",
            " ",
            "4:6",
            "4:60",
            "4:056",
            "1:60:00",
            "1:2:03",
            "abc",
            "4:5x",
            "-5",
            "4:56.5",
            "+296",
            ":56",
            "4:",
            "1:02:03:04",
            "0",
            "0:00",
        ] {
            assert_eq!(parse_duration(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn sorting_by_duration_is_stable() {
        let mut r = vec![
            rec(1, 300.0),
            rec(2, 296.0),
            rec(3, 0.0),
            rec(4, 297.0),
            rec(5, 296.0),
            rec(6, 292.0),
            rec(7, f64::NAN),
        ];
        sort_by_duration(&mut r, 296.0);
        assert_eq!(ids(&r), vec![2, 5, 4, 1, 6, 3, 7]);
    }

    #[test]
    fn record_durations_format() {
        assert_eq!(format_seconds(296.0), "4:56");
        assert_eq!(format_seconds(295.6), "4:56");
        assert_eq!(format_seconds(296.4), "4:56");
        assert_eq!(format_seconds(3723.0), "1:02:03");
        assert_eq!(format_seconds(0.0), "");
        assert_eq!(format_seconds(f64::NAN), "");
        assert_eq!(format_seconds(-3.0), "");
    }

    #[test]
    fn init_texts_show_the_duration_as_m_ss() {
        let init = SearchInit {
            artist: "Northern Static".into(),
            title: "Harbour Lights".into(),
            album: "Low Tide Radio".into(),
            duration_ms: 296_000,
        };
        assert_eq!(init.texts()[3], "4:56");
        let unknown = SearchInit::default();
        assert_eq!(unknown.texts()[3], "");
    }

    #[test]
    fn preview_text() {
        let mut r = rec(1, 296.0);
        r.synced_lyrics = Some(
            "[ar:Northern Static]\n[00:12.00]Salt on the window\n[00:19.00]counting the ferries\n"
                .into(),
        );
        r.plain_lyrics = Some("ignored plain text".into());
        assert_eq!(
            preview_of(&r),
            Preview::Lines(vec![
                "Salt on the window".into(),
                "counting the ferries".into()
            ])
        );
        // Plain lyrics: CRLF, outer blank lines dropped, stanza breaks kept.
        r.synced_lyrics = None;
        r.plain_lyrics = Some("\r\nOne\r\n\r\nTwo  \r\n\r\n".into());
        assert_eq!(
            preview_of(&r),
            Preview::Lines(vec!["One".into(), "".into(), "Two".into()])
        );
        // Synced text without time tags counts as plain.
        r.plain_lyrics = None;
        r.synced_lyrics = Some("no tags here".into());
        assert_eq!(preview_of(&r), Preview::Lines(vec!["no tags here".into()]));
        r.synced_lyrics = None;
        assert_eq!(preview_of(&r), Preview::NoLyrics);
        r.instrumental = true;
        assert_eq!(preview_of(&r), Preview::Instrumental);
    }

    #[test]
    fn model_ignores_empty_queries_and_stale_answers() {
        let mut m = Model::default();
        assert_eq!(m.begin(" ", "", "\t"), None);
        assert_eq!(m.state, ListState::Idle);
        assert_eq!(
            m.begin("Northern Static", "Harbour Lights", ""),
            Some((1, "Northern Static Harbour Lights".into()))
        );
        assert_eq!(m.state, ListState::Searching);
        assert_eq!(m.begin("", "Harbour Lights", "").map(|b| b.0), Some(2));
        // The answer to search 1 is stale.
        assert!(!m.finish(1, Ok(vec![rec(9, 1.0)]), ""));
        assert_eq!(m.state, ListState::Searching);
        assert!(m.records.is_empty());
        // Sorted by the Duration field; the first record is selected.
        assert!(m.finish(2, Ok(vec![rec(1, 310.0), rec(2, 297.0)]), "4:56"));
        assert_eq!(m.state, ListState::Done);
        assert_eq!(ids(&m.records), vec![2, 1]);
        assert_eq!(m.sel, Some(0));
        assert_eq!(m.selected().map(|r| r.id), Some(2));
        // A repeated answer changes nothing.
        assert!(!m.finish(2, Ok(Vec::new()), ""));
        assert_eq!(m.records.len(), 2);
    }

    #[test]
    fn model_keeps_lrclib_order_without_a_duration_and_shows_errors() {
        let mut m = Model::default();
        let (seq, _) = m.begin("a", "b", "c").unwrap();
        assert!(m.finish(seq, Ok(vec![rec(1, 310.0), rec(2, 297.0)]), "soon"));
        assert_eq!(ids(&m.records), vec![1, 2]);
        let (seq, _) = m.begin("a", "b", "c").unwrap();
        assert!(m.records.is_empty() && m.sel.is_none());
        assert!(m.finish(seq, Err("LRCLIB: rate limited".into()), ""));
        assert_eq!(m.state, ListState::Error("LRCLIB: rate limited".into()));
        assert!(m.selected().is_none());
        let (seq, _) = m.begin("a", "b", "c").unwrap();
        assert!(m.finish(seq, Ok(Vec::new()), "4:56"));
        assert_eq!((m.state.clone(), m.sel), (ListState::Done, None));
    }

    fn inside(r: Rect, w: i32, h: i32) -> bool {
        r.x >= 0 && r.y >= 0 && r.w > 0 && r.h > 0 && r.right() <= w && r.bottom() <= h
    }

    #[test]
    fn layout_at_96_dpi() {
        let bw = Widths {
            search: 75,
            buttons: [75, 75],
            label: LABEL_W,
            fixed: [SOURCE_W, DURATION_W, SYNCED_W],
        };
        let l = compute_layout((640, 440), 1.0, 3, 33, bw);
        assert_eq!(l.fields[0], Rect::new(68, 12, 246, 22));
        assert_eq!(l.fields[1], Rect::new(382, 12, 246, 22));
        assert_eq!(l.fields[2], Rect::new(68, 40, 246, 22));
        assert_eq!(l.fields[3], Rect::new(382, 40, 165, 22));
        assert_eq!(l.labels[3], Rect::new(326, 40, 56, 22));
        assert_eq!(l.search, Rect::new(553, 39, 75, 23));
        assert_eq!(l.list, Rect::new(12, 74, 392, 319));
        assert_eq!(l.header, Rect::new(13, 75, 390, 20));
        assert_eq!(l.rows, Rect::new(13, 95, 390, 297));
        assert_eq!(l.sb, None);
        let widths: Vec<i32> = l.cols.iter().map(|c| c.1).collect();
        assert_eq!(widths, vec![50, 72, 96, 74, 46, 52]);
        assert_eq!(l.preview, Rect::new(416, 74, 212, 319));
        assert_eq!(l.pheader, Rect::new(417, 75, 210, 20));
        assert_eq!(l.pbody, Rect::new(417, 95, 198, 297));
        assert_eq!(l.psb, Some(Rect::new(615, 95, 12, 297)));
        assert_eq!(
            l.buttons,
            [Rect::new(472, 405, 75, 23), Rect::new(553, 405, 75, 23)]
        );
    }

    #[test]
    fn layout_fits_the_client_area() {
        for s in [1.0f32, 1.25, 1.5, 2.0] {
            let (w, h) = (px(SIZE.0, s), px(SIZE.1, s));
            let bw = Widths {
                search: px(75, s),
                buttons: [px(75, s), px(75, s)],
                label: px(LABEL_W, s),
                fixed: [px(SOURCE_W, s), px(DURATION_W, s), px(SYNCED_W, s)],
            };
            for (rows, lines) in [(0, 0), (3, 33), (60, 200)] {
                let l = compute_layout((w, h), s, rows, lines, bw);
                let panes = [l.search, l.list, l.header, l.rows, l.preview, l.pbody];
                let all = l
                    .labels
                    .iter()
                    .chain(l.fields.iter())
                    .chain(l.buttons.iter())
                    .chain(panes.iter());
                for r in all {
                    assert!(inside(*r, w, h), "{s} {r:?}");
                }
                for (a, b) in [
                    (l.fields[0], l.labels[1]),
                    (l.fields[2], l.labels[3]),
                    (l.fields[3], l.search),
                    (l.list, l.preview),
                    (l.buttons[0], l.buttons[1]),
                ] {
                    assert!(a.right() <= b.x, "{s} {a:?} {b:?}");
                }
                assert!(l.fields[0].bottom() < l.fields[2].y);
                assert!(l.fields[2].bottom().max(l.search.bottom()) < l.list.y);
                assert!(l.list.bottom() < l.buttons[0].y);
                assert_eq!(l.search.right(), w - px(PAD, s));
                assert_eq!(l.buttons[1].right(), w - px(PAD, s));
                assert_eq!(l.preview.right(), w - px(PAD, s));
                // Columns cover the rows exactly; scrollbars only on overflow.
                assert_eq!(l.cols.iter().map(|c| c.1).sum::<i32>(), l.rows.w);
                assert!(l.cols.iter().all(|c| c.1 > 0));
                let body_h = l.list.h - 2 - l.header.h;
                assert_eq!(l.sb.is_some(), rows as i32 * px(ROW_H, s) > body_h);
                assert_eq!(l.psb.is_some(), preview_content_h(lines, s) > body_h);
                for sb in [l.sb, l.psb].into_iter().flatten() {
                    assert!(inside(sb, w, h));
                }
                if let Some(sb) = l.sb {
                    assert_eq!(sb.right(), l.list.right() - 1);
                    assert_eq!(l.rows.right(), sb.x);
                }
            }
        }
    }
}

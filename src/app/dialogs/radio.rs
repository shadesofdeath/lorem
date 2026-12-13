//! Radio browser window (§14.2, §7.7: 900×560, min 700×400).
//!
//! The search row (padding 8, gap 8): station name box (240), Country combo
//! (180: "All countries", then the countries), Tag box (160, with suggestions
//! from the tag list while typing), Order combo (120: Clicks · Votes · Name ·
//! Bitrate) and Search. On the left (180 px): Favorites · Top clicks · Top
//! votes · Recently played. On the right the stations, drawn like the
//! playlist: ★ (24, a click toggles the favourite) · Name · Country (64) ·
//! Tags (200) · Codec (64) · Bitrate (64) · Votes (64); HLS stations are
//! drawn in `text.disabled` and cannot be played. A status line at the bottom
//! ("100 stations", "Searching…" or the error). No favicons.
//!
//! The window does no networking. It asks the application with [`Action`]s
//! and gets the answers through its `set_*` methods:
//!
//! * [`RadioBrowser::start`] (call it once after [`RadioBrowser::open`])
//!   pushes [`Action::RadioLists`]: answer with
//!   [`RadioBrowser::set_countries`], [`RadioBrowser::set_tags`] and
//!   [`RadioBrowser::set_favorites`]. It also loads Top clicks.
//! * [`Action::RadioSearch`] (Search, Enter in a box) and
//!   [`Action::RadioList`] (a left list entry) are numbered; answer with
//!   [`RadioBrowser::set_results`]. Only the newest request counts.
//! * Double click / Enter / the station menu: [`Action::RadioPlay`],
//!   [`Action::RadioAdd`], [`Action::RadioFavorite`] (the star changes at
//!   once; confirm with `set_favorites`), [`Action::RadioHomepage`] and
//!   [`Action::RadioCopyUrl`].
//!
//! The combo lists, the tag suggestions and the station menu are borderless
//! popup windows; the dialog captures the mouse while one is open. Route the
//! events of the window [`RadioBrowser::popup`] names to
//! [`RadioBrowser::popup_event`].

use super::{style_edit, Action, Buttons, DialogMenu, DialogWin, Env, RadioList};
use crate::app::commands::Cmd;
use crate::geom::{px, Rect};
use crate::radio::browser::{Country, Order, SearchParams, Station, Tag, DEFAULT_LIMIT};
use crate::sys::d2d::{Align, BitmapTarget, Canvas, DrawOutcome, Gfx, HwndTarget};
use crate::sys::edit::Edit;
use crate::sys::window::{self, Event, Mods, MouseButton, WindowId, WindowKind, WindowSpec};
use crate::sys::SysResult;
use crate::ui::draw::{font, Ctx, W_REGULAR};
use crate::ui::icons;
use crate::ui::menu::{self, Item, Menu, Outcome};
use crate::ui::tokens::Tokens;
use crate::ui::widgets::controls::{self, ComboLook, BUTTON_H, EDIT_H};
use crate::ui::widgets::listview::{draw_scrollbar, thumb_rect, ScrollState};
use crate::util::text::{format_thousands, natural_cmp};
use crate::{t, tn};
use std::collections::HashSet;

/// Client size at 96 DPI (§7.7).
pub const CLIENT: (i32, i32) = (900, 560);
/// Minimum client size at 96 DPI (§7.7).
pub const MIN_CLIENT: (i32, i32) = (700, 400);
/// Search row padding and gap (§14.2).
const PAD: i32 = 8;
const GAP: i32 = 8;
const SEARCH_W: i32 = 240;
/// In a narrow window the station name box gives way down to this; the other
/// controls keep their §14.2 widths.
const SEARCH_MIN_W: i32 = 100;
const COUNTRY_W: i32 = 180;
const TAG_W: i32 = 160;
const ORDER_W: i32 = 120;
/// Left list: 180 px wide, 20 px rows (as the Preferences page list).
const NAV_W: i32 = 180;
const NAV_ROW: i32 = 20;
/// Status line under the lists.
const STATUS_H: i32 = 28;
/// The station list uses the metrics of layout A's playlist.
const HEADER_H: i32 = crate::ui::layout::m::HEADER_H;
const ROW_H: i32 = crate::ui::layout_a::ROW_H;
const SCROLLBAR: i32 = crate::ui::layout_a::SCROLLBAR;
const CELL_PAD: i32 = 6;
const STAR_W: i32 = 24;
const TAGS_W: i32 = 200;
/// Country, Codec, Bitrate and Votes.
const SMALL_W: i32 = 64;
/// In a narrow list Tags gives way (down to its minimum) so Name keeps this.
const NAME_MIN_W: i32 = 120;
const TAGS_MIN_W: i32 = 60;
/// Keyboard menu: this far into the focused row (as in the playlist).
const MENU_X: i32 = 40;
/// Drop-down lists show at most this many rows, then scroll.
const DROP_ROWS: usize = 12;
const DROP_MAX_W: i32 = 320;
/// Between a drop-down label and its station count (as menu shortcuts).
const DROP_DETAIL_GAP: i32 = 24;
/// Right padding of a drop-down row (as menu items) / of a suggestion row.
const DROP_RIGHT_PAD: i32 = 12;
const MAX_SUGGESTIONS: usize = 30;
const SEARCH_ID: u16 = 270;
const TAG_ID: u16 = 271;
/// Characters the boxes take.
const TEXT_LIMIT: usize = 200;
const EN_SETFOCUS: u16 = 0x0100;
const EN_KILLFOCUS: u16 = 0x0200;
const EN_CHANGE: u16 = 0x0300;
const VK_TAB: u32 = 0x09;
const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_PRIOR: u32 = 0x21;
const VK_NEXT: u32 = 0x22;
const VK_END: u32 = 0x23;
const VK_HOME: u32 = 0x24;
const VK_LEFT: u32 = 0x25;
const VK_UP: u32 = 0x26;
const VK_RIGHT: u32 = 0x27;
const VK_DOWN: u32 = 0x28;
const VK_F: u32 = 0x46;
const VK_APPS: u32 = 0x5D;
const VK_F4: u32 = 0x73;
const VK_F10: u32 = 0x79;

// The window's texts are read when it lays out and paints (§18), so a language
// change shows after `RadioBrowser::relabel`.

fn search_label() -> &'static str {
    t!("common.search")
}

fn search_cue() -> &'static str {
    t!("dialog.radio.search_cue")
}

fn tag_cue() -> &'static str {
    t!("dialog.radio.tag_cue")
}

fn all_countries() -> &'static str {
    t!("dialog.radio.all_countries")
}

/// Favourite / not (the glyphs of the playlist's rating stars).
const STAR_ON: &str = "\u{2605}";
const STAR_OFF: &str = "\u{2606}";

/// The left list.
const NAV: [RadioList; 4] = [
    RadioList::Favorites,
    RadioList::TopClicks,
    RadioList::TopVotes,
    RadioList::Recent,
];

/// Label of a left list entry.
fn nav_label(list: RadioList) -> &'static str {
    match list {
        RadioList::Favorites => t!("dialog.radio.favorites"),
        RadioList::TopClicks => t!("dialog.radio.top_clicks"),
        RadioList::TopVotes => t!("dialog.radio.top_votes"),
        RadioList::Recent => t!("dialog.radio.recent"),
    }
}

/// The Order combo.
const ORDERS: [Order; 4] = [Order::ClickCount, Order::Votes, Order::Name, Order::Bitrate];

/// Name of an order in the Order combo.
fn order_name(order: Order) -> &'static str {
    match order {
        Order::ClickCount => t!("dialog.radio.clicks"),
        Order::Votes => t!("dialog.radio.votes"),
        Order::Name => t!("props.name"),
        Order::Bitrate => t!("props.bitrate"),
    }
}

const COLS: usize = 7;

/// ★, Name, Country, Tags, Codec, Bitrate, Votes.
fn columns_text() -> [&'static str; COLS] {
    [
        "",
        t!("props.name"),
        t!("dialog.radio.country"),
        t!("dialog.radio.tags"),
        t!("props.codec"),
        t!("props.bitrate"),
        t!("dialog.radio.votes"),
    ]
}
const COLUMN_ALIGN: [Align; COLS] = [
    Align::Center,
    Align::Left,
    Align::Left,
    Align::Left,
    Align::Left,
    Align::Right,
    Align::Right,
];
/// Station menu entries (`Cmd::RadioMenu`).
const MENU_PLAY: u8 = 0;
const MENU_ADD: u8 = 1;
const MENU_FAVORITE: u8 = 2;
const MENU_HOMEPAGE: u8 = 3;
const MENU_COPY_URL: u8 = 4;

/// Keyboard focus, in Tab order.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Focus {
    Search,
    Country,
    Tag,
    Order,
    Button,
    Nav,
    List,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Combo {
    Country,
    Order,
}

/// Tab order: the search row, the left list, the stations (when there are any).
fn focus_order(has_rows: bool) -> Vec<Focus> {
    let mut v = vec![
        Focus::Search,
        Focus::Country,
        Focus::Tag,
        Focus::Order,
        Focus::Button,
        Focus::Nav,
    ];
    if has_rows {
        v.push(Focus::List);
    }
    v
}

/// The focus after `cur` in `order` (wrapping; `back` = Shift+Tab).
fn next_focus_in(order: &[Focus], cur: Focus, back: bool) -> Focus {
    let n = order.len().max(1);
    let next = match order.iter().position(|&f| f == cur) {
        Some(i) if back => (i + n - 1) % n,
        Some(i) => (i + 1) % n,
        None if back => n - 1,
        None => 0,
    };
    order.get(next).copied().unwrap_or(Focus::Search)
}

/// The row a list key moves to: `to` rows down (negative = up), `i64::MIN` /
/// `i64::MAX` = the first / last row. Without a selection it starts at the top.
fn step_index(cur: Option<usize>, n: usize, to: i64) -> Option<usize> {
    if n == 0 {
        return None;
    }
    let last = n as i64 - 1;
    let i = match (to, cur) {
        (i64::MIN, _) => 0,
        (i64::MAX, _) => last,
        (d, Some(c)) => (c as i64).saturating_add(d).clamp(0, last),
        (_, None) => 0,
    };
    usize::try_from(i).ok()
}

/// A key on a closed combo: the item it selects (`None`: not a selection key).
fn combo_step(cur: usize, n: usize, vk: u32) -> Option<usize> {
    let last = n.checked_sub(1)?;
    let page = DROP_ROWS - 1;
    match vk {
        VK_UP | VK_LEFT => Some(cur.saturating_sub(1)),
        VK_DOWN | VK_RIGHT => Some((cur + 1).min(last)),
        VK_PRIOR => Some(cur.saturating_sub(page)),
        VK_NEXT => Some((cur + page).min(last)),
        VK_HOME => Some(0),
        VK_END => Some(last),
        _ => None,
    }
}

/// A key on the left list: the entry it moves to (Enter / Space: the current one).
fn nav_step(cur: usize, vk: u32) -> Option<usize> {
    let last = NAV.len() - 1;
    match vk {
        VK_UP => Some(cur.saturating_sub(1)),
        VK_DOWN => Some((cur + 1).min(last)),
        VK_HOME | VK_PRIOR => Some(0),
        VK_END | VK_NEXT => Some(last),
        VK_RETURN | VK_SPACE => Some(cur.min(last)),
        _ => None,
    }
}

/// The next label after `from` (wrapping) that starts with `c`, case-insensitive.
fn type_ahead(labels: &[&str], from: Option<usize>, c: char) -> Option<usize> {
    let c = c.to_lowercase().next()?;
    if c.is_control() || c.is_whitespace() {
        return None;
    }
    let n = labels.len();
    let start = from.map_or(0, |f| f + 1);
    (0..n).map(|k| (start + k) % n).find(|&i| {
        labels
            .get(i)
            .and_then(|l| l.trim_start().chars().next())
            .and_then(|f| f.to_lowercase().next())
            == Some(c)
    })
}

/// Tags for the suggestion list: names starting with `typed` first, then names
/// containing it (case-insensitive), each group by station count; for a blank
/// `typed` the most used tags. At most [`MAX_SUGGESTIONS`] (indices into `tags`).
fn suggestions(tags: &[Tag], typed: &str) -> Vec<usize> {
    let q = typed.trim().to_lowercase();
    let mut hits: Vec<(u8, &Tag, usize)> = tags
        .iter()
        .enumerate()
        .filter_map(|(i, t)| {
            let name = t.name.trim().to_lowercase();
            if name.is_empty() {
                None
            } else if name.starts_with(&q) {
                Some((0, t, i))
            } else if name.contains(&q) {
                Some((1, t, i))
            } else {
                None
            }
        })
        .collect();
    hits.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| b.1.stationcount.cmp(&a.1.stationcount))
            .then_with(|| natural_cmp(&a.1.name, &b.1.name))
    });
    hits.truncate(MAX_SUGGESTIONS);
    hits.into_iter().map(|(_, _, i)| i).collect()
}

/// `jazz,lounge` → `jazz, lounge`.
fn tags_text(tags: &str) -> String {
    tags.split(',')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The Name, Country, Tags, Codec, Bitrate and Votes cells of a station. Zero
/// bitrate and votes stay empty: stations from the database (Favorites, Recently
/// played) do not store them.
fn row_cells(st: &Station) -> [String; COLS - 1] {
    [
        st.name.trim().to_string(),
        st.countrycode.trim().to_uppercase(),
        tags_text(&st.tags),
        st.codec.trim().to_string(),
        if st.bitrate == 0 {
            String::new()
        } else {
            st.bitrate.to_string()
        },
        if st.votes == 0 {
            String::new()
        } else {
            st.votes.to_string()
        },
    ]
}

/// `100 stations`, `1 station`.
fn count_text(n: usize) -> String {
    tn!(
        "dialog.radio.stations",
        n,
        count = format_thousands(n as u64)
    )
}

/// What the closed Order combo shows.
fn order_label(order: Order) -> String {
    t!("dialog.radio.order", name = order_name(order))
}

fn country_name(c: &Country) -> &str {
    let name = c.name.trim();
    if name.is_empty() {
        c.code.trim()
    } else {
        name
    }
}

/// Plays, and can be added to a playlist: not HLS, has a stream URL.
fn playable(st: &Station) -> bool {
    !st.hls && !st.stream_url().is_empty()
}

/// The station menu (Play · Add to current playlist · favourite · Open
/// homepage · Copy stream URL); entries that do not apply are disabled.
fn station_menu(st: &Station, favorite: bool) -> Menu {
    let play = playable(st);
    let fav_label = if favorite {
        t!("dialog.radio.menu_unfavorite")
    } else {
        t!("dialog.radio.menu_favorite")
    };
    Menu::new(vec![
        Item::cmd(t!("dialog.radio.menu_play"), Cmd::RadioMenu(MENU_PLAY))
            .bold()
            .enabled(play),
        Item::cmd(t!("dialog.radio.menu_add"), Cmd::RadioMenu(MENU_ADD)).enabled(play),
        Item::sep(),
        Item::cmd(fav_label, Cmd::RadioMenu(MENU_FAVORITE)),
        Item::sep(),
        Item::cmd(
            t!("dialog.radio.menu_homepage"),
            Cmd::RadioMenu(MENU_HOMEPAGE),
        )
        .enabled(!st.homepage.trim().is_empty()),
        Item::cmd(
            t!("dialog.radio.menu_copy_url"),
            Cmd::RadioMenu(MENU_COPY_URL),
        )
        .enabled(!st.stream_url().is_empty()),
    ])
}

/// Where the station list stands.
#[derive(Clone, Debug, Default, PartialEq)]
enum Status {
    #[default]
    Idle,
    Searching,
    Done,
    Error(String),
}

/// The window's state without the window.
#[derive(Clone, Debug, Default)]
struct Model {
    /// Number of the newest request; answers to older ones are ignored.
    seq: u64,
    status: Status,
    stations: Vec<Station>,
    sel: Option<usize>,
    /// Uuids of the stations drawn with a filled star.
    favorites: HashSet<String>,
    /// The left list entry shown (`None` after a search).
    nav: Option<RadioList>,
    /// The left list row the keyboard is on.
    nav_cursor: usize,
    /// Countries with a code, by name; the combo's choice (`None` = All countries).
    countries: Vec<Country>,
    country: Option<usize>,
    tags: Vec<Tag>,
    order: Order,
}

impl Model {
    /// A new request: the list empties until its answer comes.
    fn begin(&mut self) -> u64 {
        self.seq += 1;
        self.status = Status::Searching;
        self.stations.clear();
        self.sel = None;
        self.seq
    }

    /// Search with the row's fields (`name`, `tag` from the boxes).
    fn search(&mut self, name: &str, tag: &str) -> (u64, SearchParams) {
        self.nav = None;
        let seq = self.begin();
        let countrycode = self
            .country
            .and_then(|i| self.countries.get(i))
            .map(|c| c.code.trim().to_string())
            .unwrap_or_default();
        let params = SearchParams {
            name: name.trim().to_string(),
            countrycode,
            tag: tag.trim().to_string(),
            order: self.order,
            offset: 0,
            limit: DEFAULT_LIMIT,
            ..SearchParams::default()
        };
        (seq, params)
    }

    /// Load a left list entry.
    fn pick_list(&mut self, list: RadioList) -> u64 {
        self.nav = Some(list);
        if let Some(i) = NAV.iter().position(|l| *l == list) {
            self.nav_cursor = i;
        }
        self.begin()
    }

    /// The answer to request `seq`; false (and nothing changes) when it is stale.
    fn finish(&mut self, seq: u64, result: Result<Vec<Station>, String>) -> bool {
        if seq != self.seq || self.status != Status::Searching {
            return false;
        }
        match result {
            Ok(stations) => {
                self.stations = stations;
                self.status = Status::Done;
            }
            Err(e) => {
                self.stations.clear();
                self.status = Status::Error(e);
            }
        }
        self.sel = (!self.stations.is_empty()).then_some(0);
        true
    }

    fn status_text(&self) -> String {
        match &self.status {
            Status::Idle => String::new(),
            Status::Searching => t!("common.searching").to_string(),
            Status::Done => count_text(self.stations.len()),
            Status::Error(e) => e.clone(),
        }
    }

    fn is_favorite(&self, st: &Station) -> bool {
        self.favorites.contains(&st.uuid)
    }

    fn playable(&self, i: usize) -> bool {
        self.stations.get(i).is_some_and(playable)
    }

    /// Sets or clears the star of `st` and says so to the application.
    fn set_favorite(&mut self, st: Station, on: bool) -> Action {
        if on {
            self.favorites.insert(st.uuid.clone());
        } else {
            self.favorites.remove(&st.uuid);
        }
        Action::RadioFavorite(st, on)
    }

    /// Flips the star of row `i`.
    fn toggle_favorite(&mut self, i: usize) -> Option<Action> {
        let st = self.stations.get(i)?.clone();
        let on = !self.is_favorite(&st);
        Some(self.set_favorite(st, on))
    }

    /// New country list: those with a code, by name; the chosen country stays.
    fn set_countries(&mut self, mut countries: Vec<Country>) {
        let code = self
            .country
            .and_then(|i| self.countries.get(i))
            .map(|c| c.code.trim().to_string());
        countries.retain(|c| !c.code.trim().is_empty());
        countries.sort_by(|a, b| natural_cmp(country_name(a), country_name(b)));
        self.country = code.and_then(|code| {
            countries
                .iter()
                .position(|c| c.code.trim().eq_ignore_ascii_case(&code))
        });
        self.countries = countries;
    }

    fn country_label(&self) -> &str {
        self.country
            .and_then(|i| self.countries.get(i))
            .map_or(all_countries(), country_name)
    }
}

/// Places of everything in a `w`×`h` client area.
#[derive(Copy, Clone, Debug, Default, PartialEq)]
struct Layout {
    search: Rect,
    country: Rect,
    tag: Rect,
    order: Rect,
    button: Rect,
    nav: Rect,
    /// The station list frame; inside it the header, the rows and the
    /// scrollbar (always there, as in the playlist).
    list: Rect,
    header: Rect,
    rows: Rect,
    sb: Rect,
    /// (x from the left of `rows`, width) per column.
    cols: [(i32, i32); COLS],
    status: Rect,
}

/// Column positions in a row `w` wide: ★ 24 · Name (the rest) · Country 64 ·
/// Tags 200 · Codec 64 · Bitrate 64 · Votes 64. When Name would get less than
/// 120, Tags gives way down to 60.
fn columns(w: i32, s: f32) -> [(i32, i32); COLS] {
    let small = px(SMALL_W, s);
    let star = px(STAR_W, s);
    let mut tags = px(TAGS_W, s);
    let mut name = w - star - 4 * small - tags;
    let short = px(NAME_MIN_W, s) - name;
    if short > 0 {
        let give = short.min(tags - px(TAGS_MIN_W, s)).max(0);
        tags -= give;
        name += give;
    }
    let widths = [star, name.max(0), small, tags, small, small, small];
    let mut x = 0;
    widths.map(|cw| {
        let c = (x, cw);
        x += cw;
        c
    })
}

/// `button_w`: the width of the Search button (measured by the caller).
fn compute_layout((w, h): (i32, i32), s: f32, button_w: i32) -> Layout {
    let pad = px(PAD, s);
    let gap = px(GAP, s);
    let eh = px(EDIT_H, s);
    let bh = px(BUTTON_H, s);
    let fixed = px(COUNTRY_W, s) + px(TAG_W, s) + px(ORDER_W, s) + button_w + 4 * gap;
    let search_w = (w - 2 * pad - fixed).clamp(px(SEARCH_MIN_W, s), px(SEARCH_W, s));
    let search = Rect::new(pad, pad, search_w, eh);
    let country = Rect::new(search.right() + gap, pad, px(COUNTRY_W, s), eh);
    let tag = Rect::new(country.right() + gap, pad, px(TAG_W, s), eh);
    let order = Rect::new(tag.right() + gap, pad, px(ORDER_W, s), eh);
    let button = Rect::new(order.right() + gap, pad, button_w, bh);
    let top = pad + bh + gap;
    let bottom = (h - px(STATUS_H, s)).max(top);
    let nav = Rect::new(pad, top, px(NAV_W, s), bottom - top);
    let lx = nav.right() + gap;
    let list = Rect::new(lx, top, (w - pad - lx).max(0), bottom - top);
    let inner = list.inset_all(1);
    let sw = px(SCROLLBAR, s).min(inner.w);
    let sb = Rect::new(inner.right() - sw, inner.y, sw, inner.h);
    let header = Rect::new(
        inner.x,
        inner.y,
        (inner.w - sw).max(0),
        px(HEADER_H, s).min(inner.h),
    );
    let rows = Rect::new(
        inner.x,
        header.bottom(),
        header.w,
        (inner.bottom() - header.bottom()).max(0),
    );
    Layout {
        search,
        country,
        tag,
        order,
        button,
        nav,
        list,
        header,
        rows,
        sb,
        cols: columns(header.w, s),
        status: Rect::new(pad, bottom, (w - 2 * pad).max(0), px(STATUS_H, s)),
    }
}

/// What a drop-down list belongs to.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum DropKind {
    Country,
    Order,
    /// Suggestions under the Tag box (the box keeps the keyboard focus).
    Tags,
}

fn combo_of(kind: DropKind) -> Option<Combo> {
    match kind {
        DropKind::Country => Some(Combo::Country),
        DropKind::Order => Some(Combo::Order),
        DropKind::Tags => None,
    }
}

/// A drop-down row: its text and a right-aligned station count.
#[derive(Clone, Debug, PartialEq)]
struct DropItem {
    label: String,
    detail: String,
}

/// What feeding input to a [`DropList`] did.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum DropOutcome {
    None,
    Redraw,
    Pick(usize),
    Close,
}

/// A drop-down list (combo lists, tag suggestions) in the dialog's client
/// coordinates. It looks like a menu (§7.3: `menu.bg`, 22 px items, the
/// combo's item checked); past [`DROP_ROWS`] rows it scrolls.
#[derive(Clone, Debug, PartialEq)]
struct DropList {
    kind: DropKind,
    items: Vec<DropItem>,
    /// The combo's current item.
    checked: Option<usize>,
    hot: Option<usize>,
    /// First row shown.
    top: usize,
    /// Outer rectangle (1 px border).
    rect: Rect,
    scale: f32,
    /// Scroll thumb drag: grab y, `top` at the grab.
    drag: Option<(i32, usize)>,
    thumb_hover: bool,
}

impl DropList {
    /// Below `anchor` (above it when `bounds` ends first), at least as wide as
    /// the anchor; `measure` gives text widths in pixels.
    fn new(
        kind: DropKind,
        items: Vec<DropItem>,
        checked: Option<usize>,
        anchor: Rect,
        bounds: Rect,
        scale: f32,
        measure: &dyn Fn(&str) -> i32,
    ) -> DropList {
        let m = menu::metrics(scale);
        let rows = items.len().clamp(1, DROP_ROWS) as i32;
        let label_w = items.iter().map(|it| measure(&it.label)).max().unwrap_or(0);
        let detail_w = items
            .iter()
            .map(|it| measure(&it.detail))
            .max()
            .unwrap_or(0);
        let mut l = DropList {
            kind,
            items,
            checked,
            hot: None,
            top: 0,
            rect: Rect::default(),
            scale,
            drag: None,
            thumb_hover: false,
        };
        let gap = if detail_w > 0 {
            px(DROP_DETAIL_GAP, scale)
        } else {
            0
        };
        let sb = if l.scrolls() { px(SCROLLBAR, scale) } else { 0 };
        let content = l.text_x() + label_w + gap + detail_w + l.right_pad() + 2 * m.pad + 2 + sb;
        let w = content.clamp(anchor.w, anchor.w.max(px(DROP_MAX_W, scale)));
        let h = rows * m.item_h + 2 * m.pad + 2;
        let (x, y) = menu::place_below(anchor, (w, h), bounds);
        l.rect = Rect::new(x, y, w, h);
        l
    }

    fn item_h(&self) -> i32 {
        menu::metrics(self.scale).item_h
    }

    /// Text inset: the check mark column of a combo list, the cell padding of
    /// the suggestions.
    fn text_x(&self) -> i32 {
        match self.kind {
            DropKind::Tags => px(CELL_PAD, self.scale),
            _ => menu::metrics(self.scale).text_x,
        }
    }

    fn right_pad(&self) -> i32 {
        match self.kind {
            DropKind::Tags => px(CELL_PAD, self.scale),
            _ => px(DROP_RIGHT_PAD, self.scale),
        }
    }

    fn rows(&self) -> usize {
        self.items.len().min(DROP_ROWS)
    }

    fn scrolls(&self) -> bool {
        self.items.len() > DROP_ROWS
    }

    fn max_top(&self) -> usize {
        self.items.len().saturating_sub(DROP_ROWS)
    }

    /// The scrollbar, inside the border, when the list scrolls.
    fn scrollbar(&self) -> Option<Rect> {
        self.scrolls().then(|| {
            let sw = px(SCROLLBAR, self.scale);
            Rect::new(
                self.rect.right() - 1 - sw,
                self.rect.y + 1,
                sw,
                (self.rect.h - 2).max(0),
            )
        })
    }

    /// The rows (inside the border and padding, left of the scrollbar).
    fn body(&self) -> Rect {
        let pad = menu::metrics(self.scale).pad;
        let right = self.scrollbar().map_or(self.rect.right() - 1, |sb| sb.x) - pad;
        let x = self.rect.x + 1 + pad;
        Rect::new(
            x,
            self.rect.y + 1 + pad,
            (right - x).max(0),
            self.rows() as i32 * self.item_h(),
        )
    }

    fn item_rect(&self, i: usize) -> Option<Rect> {
        if i < self.top || i >= self.top + self.rows() {
            return None;
        }
        let b = self.body();
        let h = self.item_h();
        Some(Rect::new(b.x, b.y + (i - self.top) as i32 * h, b.w, h))
    }

    fn item_at(&self, x: i32, y: i32) -> Option<usize> {
        let b = self.body();
        if !b.contains(x, y) {
            return None;
        }
        let i = self.top + usize::try_from((y - b.y) / self.item_h().max(1)).ok()?;
        (i < self.items.len()).then_some(i)
    }

    fn thumb(&self) -> Option<Rect> {
        let h = self.item_h() as i64;
        thumb_rect(
            self.scrollbar()?,
            (self.items.len() as i64 * h) as u64,
            self.rows() as i32 * self.item_h(),
            self.top as i64 * h,
            false,
            self.scale,
        )
    }

    /// True when the first row shown changed.
    fn set_top(&mut self, top: usize) -> bool {
        let top = top.min(self.max_top());
        std::mem::replace(&mut self.top, top) != top
    }

    fn set_hot(&mut self, hot: Option<usize>) -> DropOutcome {
        let hot = hot.filter(|&i| i < self.items.len());
        let mut top = self.top;
        if let Some(i) = hot {
            if i < top {
                top = i;
            } else if i >= top + DROP_ROWS {
                top = i + 1 - DROP_ROWS;
            }
        }
        let scrolled = self.set_top(top);
        if std::mem::replace(&mut self.hot, hot) != hot || scrolled {
            DropOutcome::Redraw
        } else {
            DropOutcome::None
        }
    }

    /// Up / Down / PgUp / PgDn / Home / End move the highlight, Enter picks it,
    /// Esc closes.
    fn key(&mut self, vk: u32) -> DropOutcome {
        let Some(last) = self.items.len().checked_sub(1) else {
            return DropOutcome::Close;
        };
        let page = DROP_ROWS - 1;
        let next = match (vk, self.hot) {
            (VK_DOWN, None) => 0,
            (VK_DOWN, Some(h)) => (h + 1).min(last),
            (VK_UP, None) => last,
            (VK_UP, Some(h)) => h.saturating_sub(1),
            (VK_NEXT, h) => h.map_or(0, |h| h + page).min(last),
            (VK_PRIOR, h) => h.unwrap_or(0).saturating_sub(page),
            (VK_HOME, _) => 0,
            (VK_END, _) => last,
            (VK_RETURN, Some(h)) => return DropOutcome::Pick(h),
            (VK_RETURN, None) | (VK_ESCAPE, _) => return DropOutcome::Close,
            _ => return DropOutcome::None,
        };
        self.set_hot(Some(next))
    }

    /// A typed character highlights the next item starting with it.
    fn type_ahead(&mut self, c: char) -> DropOutcome {
        let labels: Vec<&str> = self.items.iter().map(|it| it.label.as_str()).collect();
        match type_ahead(&labels, self.hot, c) {
            Some(i) => self.set_hot(Some(i)),
            None => DropOutcome::None,
        }
    }

    fn mouse_move(&mut self, x: i32, y: i32) -> DropOutcome {
        if let Some((grab, top0)) = self.drag {
            let (Some(sb), Some(th)) = (self.scrollbar(), self.thumb()) else {
                return DropOutcome::None;
            };
            let track = i64::from((sb.h - th.h).max(1));
            let rows = self.max_top() as i64;
            let top = (top0 as i64 + i64::from(y - grab) * rows / track).clamp(0, rows);
            return if self.set_top(top as usize) {
                DropOutcome::Redraw
            } else {
                DropOutcome::None
            };
        }
        let th = self.thumb().is_some_and(|t| t.contains(x, y));
        let mut changed = std::mem::replace(&mut self.thumb_hover, th) != th;
        if let Some(i) = self.item_at(x, y) {
            changed |= self.hot.replace(i) != Some(i);
        }
        if changed {
            DropOutcome::Redraw
        } else {
            DropOutcome::None
        }
    }

    /// A press outside closes the list; on the scrollbar it scrolls.
    fn mouse_down(&mut self, x: i32, y: i32) -> DropOutcome {
        if !self.rect.contains(x, y) {
            return DropOutcome::Close;
        }
        if let (Some(sb), Some(th)) = (self.scrollbar(), self.thumb()) {
            if th.contains(x, y) {
                self.drag = Some((y, self.top));
                return DropOutcome::Redraw;
            }
            if sb.contains(x, y) {
                let page = DROP_ROWS - 1;
                let top = if y < th.y {
                    self.top.saturating_sub(page)
                } else {
                    self.top + page
                };
                self.set_top(top);
                return DropOutcome::Redraw;
            }
        }
        DropOutcome::None
    }

    /// A release on an item picks it.
    fn mouse_up(&mut self, x: i32, y: i32) -> DropOutcome {
        if self.drag.take().is_some() {
            return DropOutcome::Redraw;
        }
        match self.item_at(x, y) {
            Some(i) => DropOutcome::Pick(i),
            None => DropOutcome::None,
        }
    }

    /// `delta` in wheel units (120 a notch), `lines` rows a notch.
    fn wheel(&mut self, delta: i32, lines: i32) -> DropOutcome {
        let mut rows = delta * lines / 120;
        if rows == 0 {
            rows = delta.signum();
        }
        let top = (self.top as i64 - i64::from(rows)).clamp(0, self.max_top() as i64);
        if self.set_top(top as usize) {
            DropOutcome::Redraw
        } else {
            DropOutcome::None
        }
    }

    /// Draws the list moved by `-o` (client → popup coordinates).
    fn draw(&self, cx: &Ctx, o: (i32, i32)) {
        let (t, s) = (cx.t, self.scale);
        let mv = |r: Rect| r.offset(-o.0, -o.1);
        let rect = mv(self.rect);
        cx.c.fill(rect, t.menu_bg);
        cx.c.frame(rect, t.menu_border, 1);
        let text_x = self.text_x();
        let right_pad = self.right_pad();
        let end = (self.top + self.rows()).min(self.items.len());
        for i in self.top..end {
            let (Some(r), Some(it)) = (self.item_rect(i), self.items.get(i)) else {
                continue;
            };
            let r = mv(r);
            let hot = self.hot == Some(i);
            if hot {
                cx.c.fill(r, t.menu_hover);
            }
            let color = if hot { t.menu_hover_text } else { t.text };
            if self.checked == Some(i) && self.kind != DropKind::Tags {
                cx.icon(icons::CHECK, Rect::new(r.x, r.y, text_x, r.h), color);
            }
            let mut right = r.right() - right_pad;
            if !it.detail.is_empty() {
                let dc = if hot {
                    t.menu_accel_hover
                } else {
                    t.menu_accel
                };
                let dr = Rect::new(r.x + text_x, r.y, (right - r.x - text_x).max(0), r.h);
                let style = cx.style(dc).align(Align::Right).tnum(true);
                cx.c.text(&it.detail, dr, &style);
                right -= cx.measure(&it.detail, W_REGULAR) + px(DROP_DETAIL_GAP, s);
            }
            let lr = Rect::new(r.x + text_x, r.y, (right - r.x - text_x).max(0), r.h);
            cx.text(&it.label, lr, color);
        }
        if let Some(sb) = self.scrollbar() {
            let st = if self.drag.is_some() {
                ScrollState::Drag
            } else if self.thumb_hover {
                ScrollState::Hover
            } else {
                ScrollState::Normal
            };
            draw_scrollbar(cx, mv(sb), self.thumb().map(mv), st);
        }
    }
}

/// A [`DropList`] in its borderless popup window. The dialog captures the mouse
/// and feeds the list its input in client coordinates (as [`DialogMenu`]); the
/// popup window only paints and takes wheel turns.
struct Dropdown {
    list: DropList,
    win: WindowId,
    owner: WindowId,
    target: Option<HwndTarget>,
}

impl Dropdown {
    fn open(owner: WindowId, list: DropList) -> Option<Dropdown> {
        let (ox, oy) = owner.client_to_screen(0, 0);
        let r = list.rect.offset(ox, oy);
        let win = window::create(&WindowSpec {
            kind: WindowKind::Popup { transparent: false },
            title: "",
            owner: Some(owner),
            client_size: (1, 1),
            min_client: (0, 0),
            popup_rect: Some(r),
        })
        .map_err(|e| crate::log_error!("radio drop-down popup: {e}"))
        .ok()?;
        win.set_popup_rect(r, true);
        owner.set_capture();
        Some(Dropdown {
            list,
            win,
            owner,
            target: None,
        })
    }

    /// New rows (the suggestions changed): the popup moves and resizes.
    fn replace(&mut self, list: DropList) {
        let (ox, oy) = self.owner.client_to_screen(0, 0);
        if (list.rect.w, list.rect.h) != (self.list.rect.w, self.list.rect.h) {
            if let Some(t) = &self.target {
                t.resize(list.rect.w, list.rect.h);
            }
        }
        self.win.set_popup_rect(list.rect.offset(ox, oy), true);
        self.list = list;
        self.win.invalidate();
    }

    fn paint(&mut self, env: &Env) {
        if self.target.is_none() {
            self.target = env.gfx.hwnd_target(self.win, env.software).ok();
        }
        let Some(t) = &self.target else {
            return;
        };
        let (tokens, list) = (env.t, &self.list);
        let o = (list.rect.x, list.rect.y);
        if t.draw(env.gfx, |c| list.draw(&Ctx::new(c, tokens, list.scale), o))
            == DrawOutcome::Recreate
        {
            self.target = None;
            self.win.invalidate();
        }
    }

    /// Destroys the popup and gives the mouse back.
    fn close(self) {
        self.win.destroy();
        if self.owner.has_capture() {
            WindowId::release_capture();
        }
    }
}

fn wheel_lines() -> i32 {
    window::wheel_scroll_lines().clamp(1, 20) as i32
}

pub struct RadioBrowser {
    pub d: DialogWin,
    search_edit: Option<Edit>,
    tag_edit: Option<Edit>,
    m: Model,
    button: Buttons,
    /// Width of the Search button (measured once per DPI).
    button_w: i32,
    focus: Focus,
    /// Focus rectangles appear once the keyboard is used (as in Windows).
    cues: bool,
    scroll: i32,
    hover_row: Option<usize>,
    combo_hover: Option<Combo>,
    sb_hover: bool,
    /// Scroll thumb drag: grab y, scroll at the grab.
    sb_drag: Option<(i32, i32)>,
    /// The right button went down on this row (the menu opens on release).
    right_row: Option<usize>,
    menu: Option<DialogMenu>,
    /// The station the open menu acts on (the rows may change under it).
    menu_station: Option<Station>,
    drop: Option<Dropdown>,
    /// Tag box text set from a suggestion: its change notification opens nothing.
    tag_set: Option<String>,
    l: Layout,
}

impl RadioBrowser {
    pub fn open(owner: WindowId, env: &Env) -> Option<RadioBrowser> {
        let d = DialogWin::create(
            owner,
            t!("dialog.radio.title"),
            CLIENT,
            MIN_CLIENT,
            true,
            env.t,
        )?;
        let s = d.scale;
        let mut w = RadioBrowser {
            d,
            search_edit: None,
            tag_edit: None,
            m: Model::default(),
            button: Buttons::new(&[search_label()], None),
            button_w: controls::button_width(env.gfx, search_label(), s),
            focus: Focus::Search,
            cues: false,
            scroll: 0,
            hover_row: None,
            combo_hover: None,
            sb_hover: false,
            sb_drag: None,
            right_row: None,
            menu: None,
            menu_station: None,
            drop: None,
            tag_set: None,
            l: Layout::default(),
        };
        w.layout();
        for (id, frame, cue) in [
            (SEARCH_ID, w.l.search, search_cue()),
            (TAG_ID, w.l.tag, tag_cue()),
        ] {
            match Edit::create(w.d.win, id, controls::edit_child_rect(frame, s), false, 12) {
                Ok(mut e) => {
                    style_edit(&mut e, w.d.win, env.t, s, env.t.control_bg);
                    e.set_limit(TEXT_LIMIT);
                    e.set_cue(cue);
                    if id == SEARCH_ID {
                        w.search_edit = Some(e);
                    } else {
                        w.tag_edit = Some(e);
                    }
                }
                Err(e) => crate::log_error!("radio browser box: {e}"),
            }
        }
        w.d.win.show(window::Show::Normal);
        if let Some(e) = &w.search_edit {
            e.focus();
        }
        Some(w)
    }

    /// Call once after [`RadioBrowser::open`]: asks for the country and tag
    /// lists and the favourites ([`Action::RadioLists`]) and loads Top clicks.
    pub fn start(&mut self, out: &mut Vec<Action>) {
        out.push(Action::RadioLists);
        if let Some(i) = NAV.iter().position(|l| *l == RadioList::TopClicks) {
            self.pick_nav(i, out);
        }
    }

    pub fn win(&self) -> WindowId {
        self.d.win
    }

    pub fn activate(&self) {
        self.d.win.bring_to_front();
        self.focus_window_or_box();
    }

    pub fn retheme(&mut self, env: &Env) {
        let s = self.d.scale;
        let win = self.d.win;
        for e in [&mut self.search_edit, &mut self.tag_edit]
            .into_iter()
            .flatten()
        {
            style_edit(e, win, env.t, s, env.t.control_bg);
        }
        self.d.retheme(env.t);
        if let Some(p) = self.popup() {
            p.invalidate();
        }
        self.relabel(env);
    }

    /// The interface language changed (§18): the native texts set at creation
    /// (window title, the boxes' cue banners) and the Search button, whose width
    /// follows its label. An open menu or drop-down keeps its labels until it
    /// closes. Also done by [`Self::retheme`].
    pub fn relabel(&mut self, env: &Env) {
        self.d.win.set_title(t!("dialog.radio.title"));
        if let Some(e) = &self.search_edit {
            e.set_cue(search_cue());
        }
        if let Some(e) = &self.tag_edit {
            e.set_cue(tag_cue());
        }
        self.button.labels = vec![search_label()];
        self.button_w = controls::button_width(env.gfx, search_label(), self.d.scale);
        self.layout();
        self.d.win.invalidate();
    }

    /// The open popup window (combo list, tag suggestions or station menu).
    pub fn popup(&self) -> Option<WindowId> {
        self.menu
            .as_ref()
            .map(DialogMenu::win)
            .or_else(|| self.drop.as_ref().map(|d| d.win))
    }

    /// Paints the open popup window.
    pub fn paint_popup(&mut self, env: &Env) {
        if let Some(m) = self.menu.as_mut() {
            m.paint(env);
        }
        if let Some(d) = self.drop.as_mut() {
            d.paint(env);
        }
    }

    /// Events of the window [`RadioBrowser::popup`] names: it is painted, and a
    /// drop-down list scrolls with the wheel. Everything else comes through the
    /// dialog (it has the mouse captured).
    pub fn popup_event(&mut self, env: &Env, ev: Event) -> Option<isize> {
        match ev {
            Event::Paint => {
                self.paint_popup(env);
                Some(0)
            }
            Event::Wheel { delta, .. } => {
                if let Some(d) = self.drop.as_mut() {
                    if d.list.wheel(delta, wheel_lines()) == DropOutcome::Redraw {
                        d.win.invalidate();
                    }
                }
                Some(0)
            }
            _ => None,
        }
    }

    /// Countries for the combo (those without a code are left out; shown by
    /// name). The chosen country stays chosen when it is still there.
    pub fn set_countries(&mut self, countries: Vec<Country>) {
        if self.drop_kind() == Some(DropKind::Country) {
            self.close_drop();
        }
        self.m.set_countries(countries);
        self.d.win.invalidate();
    }

    /// Tag suggestions (README §14.2: the 200 most used tags).
    pub fn set_tags(&mut self, tags: Vec<Tag>) {
        if self.drop_kind() == Some(DropKind::Tags) {
            self.close_drop();
        }
        self.m.tags = tags;
    }

    /// Uuids of the favourite stations (drawn with a filled star).
    pub fn set_favorites(&mut self, uuids: Vec<String>) {
        self.m.favorites = uuids.into_iter().collect();
        self.d.win.invalidate();
    }

    /// The answer to the [`Action::RadioSearch`] / [`Action::RadioList`]
    /// numbered `seq`: the stations (the first one gets selected) or an error
    /// text for the status line. Answers to older requests are ignored.
    pub fn set_results(&mut self, seq: u64, result: Result<Vec<Station>, String>) {
        if !self.m.finish(seq, result) {
            return;
        }
        self.scroll = 0;
        self.hover_row = None;
        self.layout();
    }

    fn layout(&mut self) {
        let s = self.d.scale;
        self.l = compute_layout((self.d.w, self.d.h), s, self.button_w);
        self.button.rects = vec![self.l.button];
        if let Some(e) = &self.search_edit {
            e.set_rect(controls::edit_child_rect(self.l.search, s));
        }
        if let Some(e) = &self.tag_edit {
            e.set_rect(controls::edit_child_rect(self.l.tag, s));
        }
        self.set_scroll(self.scroll);
        self.d.win.invalidate();
    }

    fn row_h(&self) -> i32 {
        px(ROW_H, self.d.scale)
    }

    fn content_h(&self) -> i32 {
        self.m.stations.len() as i32 * self.row_h()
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
            self.l.sb,
            self.content_h() as u64,
            self.l.rows.h,
            i64::from(self.scroll),
            false,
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
        let i = usize::try_from((y - self.l.rows.y + self.scroll) / self.row_h().max(1)).ok()?;
        (i < self.m.stations.len()).then_some(i)
    }

    fn row_rect(&self, i: usize) -> Rect {
        let r = self.l.rows;
        let h = self.row_h();
        Rect::new(r.x, r.y + i as i32 * h - self.scroll, r.w, h)
    }

    fn page_rows(&self) -> i64 {
        i64::from((self.l.rows.h / self.row_h().max(1)).max(1))
    }

    fn nav_at(&self, x: i32, y: i32) -> Option<usize> {
        let inner = self.l.nav.inset_all(1);
        if !inner.contains(x, y) {
            return None;
        }
        let i = usize::try_from((y - inner.y) / px(NAV_ROW, self.d.scale).max(1)).ok()?;
        (i < NAV.len()).then_some(i)
    }

    /// Is `x` in the ★ column?
    fn in_star(&self, x: i32) -> bool {
        let (sx, sw) = self.l.cols[0];
        x >= self.l.rows.x + sx && x < self.l.rows.x + sx + sw
    }

    fn select(&mut self, i: usize) {
        if i < self.m.stations.len() {
            self.m.sel = Some(i);
            self.ensure_visible(i);
            self.d.win.invalidate();
        }
    }

    fn text_of(edit: &Option<Edit>) -> String {
        edit.as_ref().map(Edit::text).unwrap_or_default()
    }

    /// A request went out: the list starts over.
    fn restart_list(&mut self) {
        self.scroll = 0;
        self.hover_row = None;
        self.layout();
    }

    fn run_search(&mut self, out: &mut Vec<Action>) {
        let name = Self::text_of(&self.search_edit);
        let tag = Self::text_of(&self.tag_edit);
        let (seq, params) = self.m.search(&name, &tag);
        self.restart_list();
        out.push(Action::RadioSearch { seq, params });
    }

    fn pick_nav(&mut self, i: usize, out: &mut Vec<Action>) {
        let Some(&list) = NAV.get(i) else {
            return;
        };
        let seq = self.m.pick_list(list);
        self.restart_list();
        out.push(Action::RadioList { seq, list });
    }

    /// Double click / Enter: HLS stations do not play.
    fn play(&mut self, i: usize, out: &mut Vec<Action>) {
        if self.m.playable(i) {
            if let Some(st) = self.m.stations.get(i) {
                out.push(Action::RadioPlay(st.clone()));
            }
        }
    }

    fn focus_window_or_box(&self) {
        let edit = match self.focus {
            Focus::Search => self.search_edit.as_ref(),
            Focus::Tag => self.tag_edit.as_ref(),
            _ => None,
        };
        match edit {
            Some(e) => e.focus(),
            None => self.d.win.focus(),
        }
    }

    /// Moves the keyboard focus; `select_all` selects a box's text (Tab, Ctrl+F).
    fn set_focus(&mut self, f: Focus, select_all: bool) {
        self.focus = f;
        self.focus_window_or_box();
        if select_all {
            let edit = match f {
                Focus::Search => self.search_edit.as_ref(),
                Focus::Tag => self.tag_edit.as_ref(),
                _ => None,
            };
            if let Some(e) = edit {
                e.select_all();
            }
        }
        if f == Focus::List && self.m.sel.is_none() && !self.m.stations.is_empty() {
            self.m.sel = Some(0);
        }
        self.d.win.invalidate();
    }

    fn next_focus(&mut self, back: bool) {
        self.cues = true;
        let order = focus_order(!self.m.stations.is_empty());
        self.set_focus(next_focus_in(&order, self.focus, back), true);
    }

    fn combo_index(&self, which: Combo) -> usize {
        match which {
            Combo::Country => self.m.country.map_or(0, |i| i + 1),
            Combo::Order => ORDERS.iter().position(|o| *o == self.m.order).unwrap_or(0),
        }
    }

    fn combo_len(&self, which: Combo) -> usize {
        match which {
            Combo::Country => self.m.countries.len() + 1,
            Combo::Order => ORDERS.len(),
        }
    }

    fn set_combo(&mut self, which: Combo, i: usize) {
        match which {
            Combo::Country => {
                self.m.country = i.checked_sub(1).filter(|&k| k < self.m.countries.len());
            }
            Combo::Order => {
                if let Some(&o) = ORDERS.get(i) {
                    self.m.order = o;
                }
            }
        }
        self.d.win.invalidate();
    }

    fn combo_labels(&self, which: Combo) -> Vec<&str> {
        match which {
            Combo::Country => std::iter::once(all_countries())
                .chain(self.m.countries.iter().map(country_name))
                .collect(),
            Combo::Order => ORDERS.iter().map(|&o| order_name(o)).collect(),
        }
    }

    fn drop_kind(&self) -> Option<DropKind> {
        self.drop.as_ref().map(|d| d.list.kind)
    }

    /// The work area around the window, in client coordinates.
    fn work_area(&self) -> Rect {
        let win = self.d.win;
        let (ox, oy) = win.client_to_screen(0, 0);
        let wr = win.window_rect();
        window::work_area_at(wr.x + wr.w / 2, wr.y + wr.h / 2).offset(-ox, -oy)
    }

    fn drop_list(
        &self,
        env: &Env,
        kind: DropKind,
        items: Vec<DropItem>,
        checked: Option<usize>,
        anchor: Rect,
    ) -> DropList {
        let s = self.d.scale;
        let measure = |t: &str| env.gfx.measure(t, font(s, W_REGULAR)).ceil() as i32;
        DropList::new(kind, items, checked, anchor, self.work_area(), s, &measure)
    }

    fn open_combo(&mut self, env: &Env, which: Combo) {
        self.close_popups();
        let items: Vec<DropItem> = match which {
            Combo::Country => std::iter::once(DropItem {
                label: all_countries().to_string(),
                detail: String::new(),
            })
            .chain(self.m.countries.iter().map(|c| DropItem {
                label: country_name(c).to_string(),
                detail: if c.stationcount == 0 {
                    String::new()
                } else {
                    format_thousands(u64::from(c.stationcount))
                },
            }))
            .collect(),
            Combo::Order => ORDERS
                .iter()
                .map(|&o| DropItem {
                    label: order_name(o).to_string(),
                    detail: String::new(),
                })
                .collect(),
        };
        let (kind, anchor) = match which {
            Combo::Country => (DropKind::Country, self.l.country),
            Combo::Order => (DropKind::Order, self.l.order),
        };
        let cur = self.combo_index(which);
        let mut list = self.drop_list(env, kind, items, Some(cur), anchor);
        list.set_hot(Some(cur));
        self.drop = Dropdown::open(self.d.win, list);
        self.d.win.invalidate();
    }

    /// Shows, updates or closes the tag suggestions for the Tag box text;
    /// `all`: the most used tags for an empty box (Down key).
    fn suggest(&mut self, env: &Env, all: bool) {
        let text = Self::text_of(&self.tag_edit);
        if self.tag_set.take().is_some_and(|t| t == text) {
            return;
        }
        let focused = self.tag_edit.as_ref().is_some_and(Edit::has_focus);
        let picks = if focused && (all || !text.trim().is_empty()) {
            suggestions(&self.m.tags, &text)
        } else {
            Vec::new()
        };
        if picks.is_empty() {
            if self.drop_kind() == Some(DropKind::Tags) {
                self.close_drop();
            }
            return;
        }
        let items = picks
            .into_iter()
            .filter_map(|i| self.m.tags.get(i))
            .map(|t| DropItem {
                label: t.name.trim().to_string(),
                detail: format_thousands(u64::from(t.stationcount)),
            })
            .collect();
        let list = self.drop_list(env, DropKind::Tags, items, None, self.l.tag);
        match self.drop.as_mut() {
            Some(d) if d.list.kind == DropKind::Tags => d.replace(list),
            _ => {
                self.close_popups();
                self.drop = Dropdown::open(self.d.win, list);
            }
        }
    }

    fn close_drop(&mut self) {
        if let Some(d) = self.drop.take() {
            d.close();
            self.d.win.invalidate();
        }
    }

    fn close_menu(&mut self) {
        if let Some(m) = self.menu.take() {
            m.close();
        }
        self.menu_station = None;
    }

    fn close_popups(&mut self) {
        self.close_menu();
        self.close_drop();
    }

    /// Item `i` of the open drop-down list was picked.
    fn drop_pick(&mut self, i: usize) {
        let Some(d) = self.drop.as_ref() else {
            return;
        };
        let kind = d.list.kind;
        let label = d.list.items.get(i).map(|it| it.label.clone());
        self.close_drop();
        match combo_of(kind) {
            Some(which) => self.set_combo(which, i),
            None => {
                if let (Some(name), Some(e)) = (label, &self.tag_edit) {
                    self.tag_set = Some(name.clone());
                    e.set_text(&name);
                    let end = name.encode_utf16().count() as i32;
                    e.set_selection(end, end);
                }
            }
        }
    }

    /// Input while a drop-down list is open: `None` when it is not for the list.
    fn drop_event(&mut self, ev: &Event) -> Option<isize> {
        // `None` inside: close the list and let the dialog handle the event too.
        let res: Option<DropOutcome> = {
            let d = self.drop.as_mut()?;
            let tags = d.list.kind == DropKind::Tags;
            match *ev {
                Event::MouseMove { x, y, .. } => Some(d.list.mouse_move(x, y)),
                Event::MouseDown {
                    button: MouseButton::Left | MouseButton::Right,
                    x,
                    y,
                    ..
                } => Some(d.list.mouse_down(x, y)),
                Event::MouseUp {
                    button: MouseButton::Left | MouseButton::Right,
                    x,
                    y,
                    ..
                } => Some(d.list.mouse_up(x, y)),
                Event::Wheel { delta, .. } => Some(d.list.wheel(delta, wheel_lines())),
                Event::CaptureLost | Event::KillFocus | Event::Activate(false) => {
                    Some(DropOutcome::Close)
                }
                Event::KeyDown { vk, mods, .. } if !tags => {
                    if vk == VK_TAB {
                        None
                    } else if vk == VK_F4 || (mods.alt && (vk == VK_UP || vk == VK_DOWN)) {
                        Some(DropOutcome::Close)
                    } else {
                        Some(d.list.key(vk))
                    }
                }
                Event::Char(c) if !tags => Some(d.list.type_ahead(c)),
                Event::EditKey { vk, mods, .. } if tags => match vk {
                    VK_UP | VK_DOWN | VK_PRIOR | VK_NEXT if !mods.alt => Some(d.list.key(vk)),
                    VK_RETURN if d.list.hot.is_some() && !mods.any() => Some(d.list.key(vk)),
                    VK_ESCAPE => Some(DropOutcome::Close),
                    // Enter searches, Tab moves on: the list just closes.
                    VK_RETURN | VK_TAB => None,
                    _ => return None,
                },
                _ => return None,
            }
        };
        let Some(res) = res else {
            self.close_drop();
            return None;
        };
        match res {
            DropOutcome::None => {}
            DropOutcome::Redraw => {
                if let Some(d) = &self.drop {
                    d.win.invalidate();
                }
            }
            DropOutcome::Close => self.close_drop(),
            DropOutcome::Pick(i) => self.drop_pick(i),
        }
        Some(0)
    }

    fn open_menu(&mut self, env: &Env, row: usize, at: (i32, i32), keyboard: bool) {
        self.close_popups();
        let Some(st) = self.m.stations.get(row).cloned() else {
            return;
        };
        let menu = station_menu(&st, self.m.is_favorite(&st));
        self.menu = DialogMenu::open_at(self.d.win, menu, at, keyboard, env, self.d.scale);
        if self.menu.is_some() {
            self.menu_station = Some(st);
        }
    }

    /// Shift+F10 / the menu key: the menu of the selected row.
    fn keyboard_menu(&mut self, env: &Env) {
        let Some(i) = self.m.sel else {
            return;
        };
        self.ensure_visible(i);
        let r = self.row_rect(i);
        let at = (r.x + px(MENU_X, self.d.scale), r.bottom());
        self.open_menu(env, i, at, true);
    }

    fn menu_command(&mut self, item: u8, st: Station, out: &mut Vec<Action>) {
        match item {
            MENU_PLAY => out.push(Action::RadioPlay(st)),
            MENU_ADD => out.push(Action::RadioAdd(st)),
            MENU_FAVORITE => {
                let on = !self.m.is_favorite(&st);
                out.push(self.m.set_favorite(st, on));
                self.d.win.invalidate();
            }
            MENU_HOMEPAGE => out.push(Action::RadioHomepage(st.homepage.trim().to_string())),
            _ => out.push(Action::RadioCopyUrl(st.stream_url().to_string())),
        }
    }

    /// Input while the station menu is open.
    fn menu_event(&mut self, env: &Env, ev: &Event, out: &mut Vec<Action>) -> Option<isize> {
        let outcome = self.menu.as_mut()?.on_event(env, ev)?;
        match outcome {
            Outcome::Invoke(Cmd::RadioMenu(item)) => {
                let st = self.menu_station.take();
                self.close_menu();
                if let Some(st) = st {
                    self.menu_command(item, st, out);
                }
            }
            Outcome::Invoke(_) | Outcome::Close => self.close_menu(),
            _ => {}
        }
        Some(0)
    }

    pub fn on_event(&mut self, env: &Env, ev: Event, out: &mut Vec<Action>) -> Option<isize> {
        if let Some(r) = self.menu_event(env, &ev, out) {
            return Some(r);
        }
        if let Some(r) = self.drop_event(&ev) {
            return Some(r);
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
                    self.close_popups();
                    self.d.resized(w, h);
                    self.layout();
                }
                Some(0)
            }
            Event::DpiChanged { dpi } => {
                self.close_popups();
                self.d.scale = dpi as f32 / 96.0;
                self.button_w = controls::button_width(env.gfx, search_label(), self.d.scale);
                self.retheme(env);
                self.layout();
                None
            }
            Event::Command { id, code, .. } if id == SEARCH_ID || id == TAG_ID => {
                self.edit_command(env, id, code);
                Some(0)
            }
            Event::EditKey { ctl, vk, mods } => self.edit_key(env, ctl, vk, mods, out).then_some(0),
            Event::KeyDown { vk, mods, sys, .. } => {
                // Unused system keys (Alt+F4, Alt+Space) go on to DefWindowProc.
                (self.key_down(env, vk, mods, out) || !sys).then_some(0)
            }
            Event::Char(c) => {
                if let Some(which) = match self.focus {
                    Focus::Country => Some(Combo::Country),
                    Focus::Order => Some(Combo::Order),
                    _ => None,
                } {
                    let cur = self.combo_index(which);
                    if let Some(i) = type_ahead(&self.combo_labels(which), Some(cur), c) {
                        self.set_combo(which, i);
                    }
                }
                Some(0)
            }
            Event::Wheel { delta, .. } => {
                let step = delta * wheel_lines() * self.row_h() / 120;
                self.set_scroll(self.scroll - step);
                Some(0)
            }
            Event::MouseMove { x, y, .. } => {
                self.mouse_move(x, y);
                Some(0)
            }
            Event::MouseLeave => {
                self.button.hover = None;
                self.combo_hover = None;
                self.hover_row = None;
                self.sb_hover = false;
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
            Event::MouseDown {
                button: MouseButton::Right,
                x,
                y,
                ..
            } => {
                self.right_row = None;
                if let Some(i) = self.row_at(x, y) {
                    self.set_focus(Focus::List, false);
                    self.select(i);
                    self.right_row = Some(i);
                }
                Some(0)
            }
            Event::MouseUp {
                button: MouseButton::Left,
                x,
                y,
                ..
            } => {
                WindowId::release_capture();
                self.sb_drag = None;
                if self.button.release(x, y).is_some() {
                    self.run_search(out);
                }
                self.d.win.invalidate();
                Some(0)
            }
            Event::MouseUp {
                button: MouseButton::Right,
                x,
                y,
                ..
            } => {
                if let Some(i) = self.right_row.take() {
                    if self.row_at(x, y) == Some(i) {
                        self.open_menu(env, i, (x, y), false);
                    }
                }
                Some(0)
            }
            Event::CaptureLost => {
                self.button.pressed = None;
                self.sb_drag = None;
                self.d.win.invalidate();
                Some(0)
            }
            Event::SetFocus => {
                if matches!(self.focus, Focus::Search | Focus::Tag) {
                    self.focus_window_or_box();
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

    /// Notifications of the two boxes.
    fn edit_command(&mut self, env: &Env, id: u16, code: u16) {
        match code {
            EN_SETFOCUS => {
                self.focus = if id == SEARCH_ID {
                    Focus::Search
                } else {
                    Focus::Tag
                };
                self.d.win.invalidate();
            }
            EN_KILLFOCUS => {
                if id == TAG_ID && self.drop_kind() == Some(DropKind::Tags) {
                    self.close_drop();
                }
                self.d.win.invalidate();
            }
            EN_CHANGE if id == TAG_ID => self.suggest(env, false),
            _ => {}
        }
    }

    /// Keys box `ctl` passes on (Enter, Esc, Tab, arrows, Ctrl+…): true when used.
    fn edit_key(
        &mut self,
        env: &Env,
        ctl: WindowId,
        vk: u32,
        mods: Mods,
        out: &mut Vec<Action>,
    ) -> bool {
        let is = |e: &Option<Edit>| e.as_ref().is_some_and(|e| e.id() == ctl);
        let (tag, search) = (is(&self.tag_edit), is(&self.search_edit));
        if tag || search {
            self.focus = if tag { Focus::Tag } else { Focus::Search };
        }
        let plain = !mods.any();
        match vk {
            VK_ESCAPE if plain => out.push(Action::Close),
            VK_RETURN if plain => self.run_search(out),
            VK_TAB if !mods.ctrl && !mods.alt => self.next_focus(mods.shift),
            VK_F if mods.ctrl && !mods.alt && !mods.shift => self.set_focus(Focus::Search, true),
            VK_DOWN if plain && tag => self.suggest(env, true),
            VK_DOWN if plain && search && !self.m.stations.is_empty() => {
                self.cues = true;
                self.set_focus(Focus::List, false);
            }
            _ => return false,
        }
        true
    }

    /// Keys of the dialog window itself (combos, Search, the lists).
    fn key_down(&mut self, env: &Env, vk: u32, mods: Mods, out: &mut Vec<Action>) -> bool {
        if matches!(
            vk,
            VK_TAB | VK_UP | VK_DOWN | VK_LEFT | VK_RIGHT | VK_PRIOR | VK_NEXT | VK_HOME | VK_END
        ) {
            self.cues = true;
            self.d.win.invalidate();
        }
        let plain = !mods.any();
        if vk == VK_F && mods.ctrl && !mods.alt && !mods.shift {
            self.set_focus(Focus::Search, true);
            return true;
        }
        if vk == VK_ESCAPE && plain {
            out.push(Action::Close);
            return true;
        }
        if vk == VK_TAB && !mods.ctrl && !mods.alt {
            self.next_focus(mods.shift);
            return true;
        }
        if (vk == VK_F10 && mods.shift && !mods.ctrl && !mods.alt) || (vk == VK_APPS && plain) {
            if self.focus == Focus::List {
                self.keyboard_menu(env);
            }
            return true;
        }
        let used = match self.focus {
            Focus::Country => self.combo_key(env, Combo::Country, vk, mods),
            Focus::Order => self.combo_key(env, Combo::Order, vk, mods),
            Focus::Nav => self.nav_key(vk, mods, out),
            Focus::List => self.list_key(vk, mods, out),
            Focus::Button if plain && (vk == VK_RETURN || vk == VK_SPACE) => {
                self.run_search(out);
                true
            }
            _ => false,
        };
        if used {
            return true;
        }
        if vk == VK_RETURN && plain && matches!(self.focus, Focus::Country | Focus::Order) {
            self.run_search(out);
            return true;
        }
        false
    }

    /// A closed combo: Alt+Down / F4 / Space open it, the arrows and Home / End
    /// (PgUp / PgDn a page) change its item.
    fn combo_key(&mut self, env: &Env, which: Combo, vk: u32, mods: Mods) -> bool {
        let opens = (vk == VK_F4 && !mods.any())
            || (vk == VK_SPACE && !mods.any())
            || (mods.alt && !mods.ctrl && (vk == VK_DOWN || vk == VK_UP));
        if opens {
            self.open_combo(env, which);
            return true;
        }
        if mods.any() {
            return false;
        }
        match combo_step(self.combo_index(which), self.combo_len(which), vk) {
            Some(i) => {
                self.set_combo(which, i);
                true
            }
            None => false,
        }
    }

    /// The left list: moving loads the entry; Enter / Space load it again.
    fn nav_key(&mut self, vk: u32, mods: Mods, out: &mut Vec<Action>) -> bool {
        if mods.any() {
            return false;
        }
        let cur = self.m.nav_cursor;
        let Some(next) = nav_step(cur, vk) else {
            return false;
        };
        let shown = self.m.nav.is_some() && self.m.nav == NAV.get(next).copied();
        if next != cur || !shown || matches!(vk, VK_RETURN | VK_SPACE) {
            self.pick_nav(next, out);
        }
        true
    }

    /// The stations: Up / Down / PgUp / PgDn / Home / End move, Enter plays.
    fn list_key(&mut self, vk: u32, mods: Mods, out: &mut Vec<Action>) -> bool {
        if mods.alt || mods.ctrl {
            return false;
        }
        let page = self.page_rows();
        let to = match vk {
            VK_UP => -1,
            VK_DOWN => 1,
            VK_PRIOR => -page,
            VK_NEXT => page,
            VK_HOME => i64::MIN,
            VK_END => i64::MAX,
            VK_RETURN if !mods.shift => {
                if let Some(i) = self.m.sel {
                    self.play(i, out);
                }
                return true;
            }
            _ => return false,
        };
        if let Some(i) = step_index(self.m.sel, self.m.stations.len(), to) {
            self.select(i);
        }
        true
    }

    fn mouse_move(&mut self, x: i32, y: i32) {
        if let Some((grab, s0)) = self.sb_drag {
            if let Some(th) = self.thumb() {
                let track = i64::from((self.l.sb.h - th.h).max(1));
                let delta = i64::from(y - grab) * i64::from(self.max_scroll()) / track;
                self.set_scroll(s0 + delta as i32);
            }
            return;
        }
        let mut dirty = self.button.hover_at(x, y);
        let ch = if self.l.country.contains(x, y) {
            Some(Combo::Country)
        } else if self.l.order.contains(x, y) {
            Some(Combo::Order)
        } else {
            None
        };
        if ch != self.combo_hover {
            self.combo_hover = ch;
            dirty = true;
        }
        let hr = self.row_at(x, y);
        if hr != self.hover_row {
            self.hover_row = hr;
            dirty = true;
        }
        let sbh = self.thumb().is_some_and(|t| t.contains(x, y));
        if sbh != self.sb_hover {
            self.sb_hover = sbh;
            dirty = true;
        }
        if dirty {
            self.d.win.invalidate();
        }
    }

    fn mouse_down(&mut self, env: &Env, x: i32, y: i32, double: bool, out: &mut Vec<Action>) {
        let l = self.l;
        if self.button.at(x, y).is_some() {
            self.button.pressed = Some(0);
            self.button.hover = Some(0);
            self.set_focus(Focus::Button, false);
            self.d.win.set_capture();
            return;
        }
        if l.search.contains(x, y) {
            self.set_focus(Focus::Search, false);
            return;
        }
        if l.tag.contains(x, y) {
            self.set_focus(Focus::Tag, false);
            return;
        }
        for (r, which, f) in [
            (l.country, Combo::Country, Focus::Country),
            (l.order, Combo::Order, Focus::Order),
        ] {
            if r.contains(x, y) {
                self.set_focus(f, false);
                self.open_combo(env, which);
                return;
            }
        }
        if l.nav.contains(x, y) {
            self.set_focus(Focus::Nav, false);
            if let Some(i) = self.nav_at(x, y) {
                self.pick_nav(i, out);
            }
            return;
        }
        if l.sb.contains(x, y) {
            if let Some(th) = self.thumb() {
                if th.contains(x, y) {
                    self.sb_drag = Some((y, self.scroll));
                    self.d.win.set_capture();
                } else {
                    let page = (l.rows.h - self.row_h()).max(self.row_h());
                    let v = if y < th.y {
                        self.scroll - page
                    } else {
                        self.scroll + page
                    };
                    self.set_scroll(v);
                }
                self.d.win.invalidate();
            }
            return;
        }
        if l.rows.contains(x, y) && !self.m.stations.is_empty() {
            self.set_focus(Focus::List, false);
            if let Some(i) = self.row_at(x, y) {
                self.select(i);
                if self.in_star(x) {
                    if let Some(a) = self.m.toggle_favorite(i) {
                        out.push(a);
                    }
                } else if double {
                    self.play(i, out);
                }
            }
        }
    }

    fn paint(&mut self, env: &Env) {
        let win_focus = self.d.win.has_focus();
        let edit_focus = [
            self.search_edit.as_ref().is_some_and(Edit::has_focus),
            self.tag_edit.as_ref().is_some_and(Edit::has_focus),
        ];
        let sb_state = if self.sb_drag.is_some() {
            ScrollState::Drag
        } else if self.sb_hover {
            ScrollState::Hover
        } else {
            ScrollState::Normal
        };
        let p = Paint {
            l: &self.l,
            m: &self.m,
            button: &self.button,
            focus: self.focus,
            win_focus,
            cues: self.cues,
            edit_focus,
            combo_hover: self.combo_hover,
            combo_open: self.drop.as_ref().and_then(|d| combo_of(d.list.kind)),
            hover_row: self.hover_row,
            scroll: self.scroll,
            thumb: self.thumb(),
            sb_state,
            texts: None,
            size: (self.d.w, self.d.h),
            scale: self.d.scale,
        };
        let RadioBrowser { d, .. } = self;
        d.draw(env.gfx, env.software, |c| paint(c, env.t, &p));
    }
}

/// Everything the window draws (shared by the window and snapshot mode).
struct Paint<'a> {
    l: &'a Layout,
    m: &'a Model,
    button: &'a Buttons,
    focus: Focus,
    win_focus: bool,
    cues: bool,
    /// The station name / Tag box has the keyboard focus.
    edit_focus: [bool; 2],
    combo_hover: Option<Combo>,
    combo_open: Option<Combo>,
    hover_row: Option<usize>,
    scroll: i32,
    thumb: Option<Rect>,
    sb_state: ScrollState,
    /// Snapshot mode has no native EDITs: the box texts drawn in their place.
    texts: Option<[&'a str; 2]>,
    size: (i32, i32),
    scale: f32,
}

impl Paint<'_> {
    fn focused(&self, f: Focus) -> bool {
        self.win_focus && self.focus == f
    }
}

fn paint(c: &Canvas, t: &Tokens, p: &Paint) {
    let s = p.scale;
    let cx = Ctx::new(c, t, s);
    let l = p.l;
    c.fill(Rect::new(0, 0, p.size.0, p.size.1), t.chrome_bg);
    // The search row.
    let combo = |which: Combo, f: Focus| ComboLook {
        hover: p.combo_hover == Some(which),
        open: p.combo_open == Some(which),
        focused: p.focused(f),
        disabled: false,
    };
    controls::draw_edit_frame(&cx, l.search, p.edit_focus[0]);
    controls::draw_combo(
        &cx,
        l.country,
        p.m.country_label(),
        combo(Combo::Country, Focus::Country),
    );
    controls::draw_edit_frame(&cx, l.tag, p.edit_focus[1]);
    controls::draw_combo(
        &cx,
        l.order,
        &order_label(p.m.order),
        combo(Combo::Order, Focus::Order),
    );
    if let Some(texts) = p.texts {
        for ((text, cue), frame) in texts
            .into_iter()
            .zip([search_cue(), tag_cue()])
            .zip([l.search, l.tag])
        {
            let r = controls::edit_child_rect(frame, s).inset(0, 0, 0, px(3, s));
            if text.is_empty() {
                cx.text(cue, r, t.text_secondary);
            } else {
                cx.text(text, r, t.text);
            }
        }
    }
    p.button
        .draw(&cx, (p.cues && p.focused(Focus::Button)).then_some(0));
    paint_nav(&cx, p);
    paint_list(&cx, p);
    cx.text(&p.m.status_text(), l.status, t.text_secondary);
}

/// Focus rectangle of a list row, as in the playlist: dotted in the light theme
/// (`focus.on_selection` on a selected row), a solid `accent` frame in the dark.
fn draw_row_focus(cx: &Ctx, r: Rect, selected: bool) {
    let t = cx.t;
    let f = r.inset_all(1);
    if t.focus_dotted {
        let color = if selected {
            t.focus_on_selection
        } else {
            t.focus
        };
        cx.c.dotted_frame(f, color);
    } else {
        cx.c.frame(f, t.accent, 1);
    }
}

fn paint_nav(cx: &Ctx, p: &Paint) {
    let (c, t, s) = (cx.c, cx.t, p.scale);
    let l = p.l;
    c.fill(l.nav, t.surface);
    c.frame(l.nav, t.line, 1);
    let inner = l.nav.inset_all(1);
    let row = px(NAV_ROW, s);
    let pad = px(CELL_PAD, s);
    let active = p.focused(Focus::Nav);
    c.push_clip(inner);
    for (i, list) in NAV.iter().enumerate() {
        let r = Rect::new(inner.x, inner.y + i as i32 * row, inner.w, row);
        let selected = p.m.nav == Some(*list);
        if selected {
            let bg = if active {
                t.selection
            } else {
                t.selection_inactive
            };
            c.fill(r, bg);
        }
        let color = if selected && active {
            t.selection_text
        } else {
            t.text
        };
        cx.text(nav_label(*list), r.inset(0, pad, 0, pad), color);
        if active && p.m.nav_cursor == i {
            draw_row_focus(cx, r, selected);
        }
    }
    c.pop_clip();
}

fn paint_list(cx: &Ctx, p: &Paint) {
    let (c, t, s) = (cx.c, cx.t, p.scale);
    let l = p.l;
    let pad = px(CELL_PAD, s);
    c.fill(l.list, t.surface);
    c.frame(l.list, t.line, 1);
    // Header, as the playlist's (no sorting here).
    let h = l.header;
    c.fill(h, t.header_bg);
    c.hline(h.x, h.bottom() - 1, h.w, t.line_header);
    c.push_clip(h);
    let columns = columns_text();
    for (i, &(x, w)) in l.cols.iter().enumerate() {
        let r = Rect::new(h.x + x, h.y, w, h.h);
        if r.x >= h.right() {
            break;
        }
        // Right-aligned labels may use the left padding (as in the playlist).
        let lead = if COLUMN_ALIGN[i] == Align::Right {
            px(2, s)
        } else {
            pad
        };
        let right = (r.right() - pad).min(h.right() - pad);
        let tr = Rect::new(r.x + lead, r.y, (right - r.x - lead).max(0), r.h - 1);
        c.text(
            columns[i],
            tr,
            &cx.style(t.text_header).align(COLUMN_ALIGN[i]),
        );
        c.vline(r.right() - 1, r.y, r.h - 1, t.line_header);
    }
    c.pop_clip();
    // Rows.
    let rows = l.rows;
    let row_h = px(ROW_H, s);
    let active = p.focused(Focus::List);
    c.push_clip(rows);
    for (i, st) in p.m.stations.iter().enumerate() {
        let y = rows.y + i as i32 * row_h - p.scroll;
        if y + row_h <= rows.y || y >= rows.bottom() {
            continue;
        }
        let r = Rect::new(rows.x, y, rows.w, row_h);
        let selected = p.m.sel == Some(i);
        let on_accent = selected && active;
        let bg = if on_accent {
            Some(t.selection)
        } else if selected {
            Some(t.selection_inactive)
        } else if p.hover_row == Some(i) {
            Some(t.hover_row)
        } else {
            None
        };
        if let Some(bg) = bg {
            c.fill(r, bg);
        }
        if on_accent {
            draw_row_focus(cx, r, true);
        }
        // HLS stations cannot be played: `text.disabled` (kept legible on an
        // active selection).
        let text = if on_accent {
            t.selection_text
        } else if st.hls {
            t.text_disabled
        } else {
            t.text
        };
        let star = if p.m.is_favorite(st) {
            let mark = if on_accent && !t.dark {
                t.selection_text
            } else if st.hls && !on_accent {
                t.text_disabled
            } else {
                t.accent
            };
            (STAR_ON, mark)
        } else {
            let off = if on_accent || st.hls {
                text
            } else {
                t.text_secondary
            };
            (STAR_OFF, off)
        };
        let cells = row_cells(st);
        for (k, &(x, w)) in l.cols.iter().enumerate() {
            let cell = Rect::new(rows.x + x, y, w, row_h);
            if cell.x >= r.right() {
                break;
            }
            if k == 0 {
                c.text(star.0, cell, &cx.style(star.1).align(Align::Center));
                continue;
            }
            let Some(value) = cells.get(k - 1).filter(|v| !v.is_empty()) else {
                continue;
            };
            let right = (cell.right() - pad).min(r.right() - pad);
            let tr = Rect::new(cell.x + pad, cell.y, (right - cell.x - pad).max(0), cell.h);
            if tr.w < pad {
                continue;
            }
            let style = cx.style(text).align(COLUMN_ALIGN[k]).tnum(k >= 5);
            c.text(value, tr, &style);
        }
    }
    c.pop_clip();
    draw_scrollbar(cx, l.sb, p.thumb, p.sb_state);
}

/// Snapshot mode (`--dialog radio`, §20.2): the window at its default size
/// showing `stations` as the answer for Top clicks, `favorites` (uuids) starred,
/// row `selected` selected in the focused station list.
pub fn snapshot(
    gfx: &Gfx,
    t: &Tokens,
    scale: f32,
    stations: Vec<Station>,
    favorites: &[&str],
    selected: Option<usize>,
) -> SysResult<BitmapTarget> {
    let (w, h) = (px(CLIENT.0, scale), px(CLIENT.1, scale));
    let mut m = Model::default();
    let seq = m.pick_list(RadioList::TopClicks);
    m.finish(seq, Ok(stations));
    m.sel = selected.filter(|&i| i < m.stations.len());
    m.favorites = favorites.iter().map(|f| f.to_string()).collect();
    let l = compute_layout(
        (w, h),
        scale,
        controls::button_width(gfx, search_label(), scale),
    );
    let mut button = Buttons::new(&[search_label()], None);
    button.rects = vec![l.button];
    let thumb = thumb_rect(
        l.sb,
        m.stations.len() as u64 * px(ROW_H, scale) as u64,
        l.rows.h,
        0,
        false,
        scale,
    );
    let p = Paint {
        l: &l,
        m: &m,
        button: &button,
        focus: Focus::List,
        win_focus: true,
        cues: false,
        edit_focus: [false, false],
        combo_hover: None,
        combo_open: None,
        hover_row: None,
        scroll: 0,
        thumb,
        sb_state: ScrollState::Normal,
        texts: Some(["", ""]),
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

    /// Search button width at 96 DPI ("Search" fits the 75 px minimum).
    const BUTTON_W: i32 = 75;

    fn station(name: &str) -> Station {
        Station {
            uuid: format!("uuid-{name}"),
            name: name.into(),
            url: format!("https://stream.example.com/{name}"),
            homepage: format!("https://example.com/{name}"),
            tags: "jazz,lounge".into(),
            countrycode: "nl".into(),
            codec: "MP3".into(),
            bitrate: 128,
            votes: 42,
            ..Station::default()
        }
    }

    fn stations(n: usize) -> Vec<Station> {
        (0..n).map(|i| station(&format!("s{i}"))).collect()
    }

    fn tag(name: &str, stationcount: u32) -> Tag {
        Tag {
            name: name.into(),
            stationcount,
        }
    }

    fn inside(r: Rect, w: i32, h: i32) -> bool {
        r.x >= 0 && r.y >= 0 && r.right() <= w && r.bottom() <= h
    }

    #[test]
    fn layout_at_96_dpi() {
        let l = compute_layout(CLIENT, 1.0, BUTTON_W);
        assert_eq!(l.search, Rect::new(8, 8, 240, 22));
        assert_eq!(l.country, Rect::new(256, 8, 180, 22));
        assert_eq!(l.tag, Rect::new(444, 8, 160, 22));
        assert_eq!(l.order, Rect::new(612, 8, 120, 22));
        assert_eq!(l.button, Rect::new(740, 8, 75, 23));
        assert_eq!(l.nav, Rect::new(8, 39, 180, 493));
        assert_eq!(l.list, Rect::new(196, 39, 696, 493));
        assert_eq!(l.header, Rect::new(197, 40, 677, 20));
        assert_eq!(l.rows, Rect::new(197, 60, 677, 471));
        assert_eq!(l.sb, Rect::new(874, 40, 17, 491));
        assert_eq!(l.status, Rect::new(8, 532, 884, 28));
        let widths: Vec<i32> = l.cols.iter().map(|c| c.1).collect();
        assert_eq!(widths, vec![24, 197, 64, 200, 64, 64, 64]);
        assert_eq!(l.cols.last().map(|c| c.0 + c.1), Some(l.header.w));
    }

    #[test]
    fn layout_at_the_minimum_size() {
        let l = compute_layout(MIN_CLIENT, 1.0, BUTTON_W);
        // The name box gives way; the combos, the Tag box and Search keep their widths.
        assert_eq!(l.search.w, 117);
        assert_eq!(l.button.right(), 692);
        assert_eq!(l.list, Rect::new(196, 39, 496, 333));
        // Tags gives way so Name keeps 120.
        let widths: Vec<i32> = l.cols.iter().map(|c| c.1).collect();
        assert_eq!(widths, vec![24, 120, 64, 77, 64, 64, 64]);
    }

    #[test]
    fn layout_fits_at_every_scale() {
        for s in [1.0, 1.25, 1.5, 1.75, 2.0] {
            for size in [CLIENT, MIN_CLIENT] {
                let (w, h) = (px(size.0, s), px(size.1, s));
                let l = compute_layout((w, h), s, px(BUTTON_W, s));
                let row = [l.search, l.country, l.tag, l.order, l.button];
                for r in row
                    .iter()
                    .chain(&[l.nav, l.list, l.header, l.rows, l.sb, l.status])
                {
                    assert!(inside(*r, w, h), "{r:?} outside {w}×{h} at {s}");
                }
                for pair in row.windows(2) {
                    assert_eq!(pair[1].x - pair[0].right(), px(GAP, s), "gap at {s}");
                }
                assert!(l.search.w >= px(SEARCH_MIN_W, s));
                assert_eq!(l.country.w, px(COUNTRY_W, s));
                assert_eq!(l.tag.w, px(TAG_W, s));
                assert_eq!(l.order.w, px(ORDER_W, s));
                assert_eq!(l.nav.w, px(NAV_W, s));
                assert_eq!(l.sb.w, px(SCROLLBAR, s));
                assert_eq!(l.header.right(), l.sb.x);
                assert_eq!(l.cols.last().map(|c| c.0 + c.1), Some(l.header.w));
                assert!(
                    l.cols[1].1 >= px(NAME_MIN_W, s),
                    "Name at {s}: {:?}",
                    l.cols
                );
                assert!(l.cols[3].1 >= px(TAGS_MIN_W, s));
                assert!(l.rows.h >= 10 * px(ROW_H, s), "rows at {s}");
            }
        }
    }

    #[test]
    fn requests_are_numbered_and_stale_answers_ignored() {
        let mut m = Model::default();
        let first = m.pick_list(RadioList::TopVotes);
        assert_eq!(m.nav, Some(RadioList::TopVotes));
        assert_eq!(m.nav_cursor, 2);
        assert_eq!(m.status_text(), "Searching\u{2026}");
        let (second, _) = m.search("lantern", "");
        assert!(second > first);
        assert_eq!(m.nav, None, "a search deselects the left list");
        assert!(!m.finish(first, Ok(stations(3))), "stale answer");
        assert!(m.stations.is_empty());
        assert!(m.finish(second, Ok(stations(2))));
        assert_eq!(m.status_text(), "2 stations");
        assert_eq!(m.sel, Some(0));
        assert!(!m.finish(second, Ok(stations(5))), "answered already");
        assert_eq!(m.stations.len(), 2);
        let third = m.pick_list(RadioList::Favorites);
        assert!(m.stations.is_empty(), "the list empties while loading");
        assert!(m.finish(third, Err("radio-browser: timed out".into())));
        assert_eq!(m.status_text(), "radio-browser: timed out");
        assert_eq!(m.sel, None);
    }

    #[test]
    fn status_line_counts() {
        assert_eq!(count_text(0), "0 stations");
        assert_eq!(count_text(1), "1 station");
        assert_eq!(count_text(100), "100 stations");
        assert_eq!(count_text(1234), "1,234 stations");
        assert_eq!(Model::default().status_text(), "");
    }

    #[test]
    fn search_parameters() {
        let mut m = Model::default();
        m.set_countries(vec![
            Country {
                name: "Norway".into(),
                code: "NO".into(),
                stationcount: 300,
            },
            Country {
                name: "Germany".into(),
                code: "DE".into(),
                stationcount: 4000,
            },
            Country {
                name: "Nowhere".into(),
                code: String::new(),
                stationcount: 1,
            },
        ]);
        let names: Vec<&str> = m.countries.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["Germany", "Norway"],
            "by name, without a code left out"
        );
        m.country = Some(1);
        m.order = Order::Votes;
        let (_, p) = m.search("  coast ", " jazz ");
        assert_eq!(p.name, "coast");
        assert_eq!(p.tag, "jazz");
        assert_eq!(p.countrycode, "NO");
        assert_eq!(p.order, Order::Votes);
        assert_eq!((p.offset, p.limit), (0, 100));
        assert_eq!(p.language, "");
        // A new list keeps the chosen country.
        m.set_countries(vec![Country {
            name: "Norway".into(),
            code: "no".into(),
            stationcount: 310,
        }]);
        assert_eq!(m.country, Some(0));
        assert_eq!(m.country_label(), "Norway");
        m.set_countries(Vec::new());
        assert_eq!(m.country, None);
        assert_eq!(m.country_label(), "All countries");
    }

    #[test]
    fn favourite_toggling() {
        let mut m = Model::default();
        let seq = m.pick_list(RadioList::TopClicks);
        m.finish(seq, Ok(stations(3)));
        match m.toggle_favorite(1) {
            Some(Action::RadioFavorite(st, true)) => assert_eq!(st.name, "s1"),
            other => panic!("unexpected {other:?}"),
        }
        assert!(m.favorites.contains("uuid-s1"));
        match m.toggle_favorite(1) {
            Some(Action::RadioFavorite(st, false)) => assert_eq!(st.uuid, "uuid-s1"),
            other => panic!("unexpected {other:?}"),
        }
        assert!(m.favorites.is_empty());
        assert!(m.toggle_favorite(9).is_none());
    }

    #[test]
    fn hls_rows_do_not_play() {
        let mut m = Model::default();
        let seq = m.pick_list(RadioList::TopClicks);
        let mut v = stations(3);
        v[1].hls = true;
        v[2].url.clear();
        m.finish(seq, Ok(v));
        assert!(m.playable(0));
        assert!(!m.playable(1), "HLS");
        assert!(!m.playable(2), "no stream URL");
        assert!(!m.playable(7));
    }

    fn enabled(menu: &Menu) -> Vec<(String, bool)> {
        menu.items
            .iter()
            .filter(|it| !it.is_separator())
            .map(|it| (it.label.clone(), it.enabled))
            .collect()
    }

    #[test]
    fn station_menu_entries() {
        let st = station("a");
        assert_eq!(
            enabled(&station_menu(&st, false)),
            vec![
                ("&Play".to_string(), true),
                ("&Add to current playlist".to_string(), true),
                ("Add to &favorites".to_string(), true),
                ("Open &homepage".to_string(), true),
                ("&Copy stream URL".to_string(), true),
            ]
        );
        let mut hls = station("b");
        hls.hls = true;
        hls.homepage.clear();
        assert_eq!(
            enabled(&station_menu(&hls, true)),
            vec![
                ("&Play".to_string(), false),
                ("&Add to current playlist".to_string(), false),
                ("&Remove from favorites".to_string(), true),
                ("Open &homepage".to_string(), false),
                ("&Copy stream URL".to_string(), true),
            ]
        );
        let menu = station_menu(&st, false);
        assert!(menu
            .items
            .iter()
            .any(|it| it.action == crate::ui::menu::Action::Cmd(Cmd::RadioMenu(MENU_COPY_URL))));
    }

    #[test]
    fn row_text() {
        let mut st = station("Lantern Coast");
        st.tags = "ambient, chillout,,downtempo ".into();
        st.bitrate = 0;
        assert_eq!(
            row_cells(&st),
            [
                "Lantern Coast".to_string(),
                "NL".to_string(),
                "ambient, chillout, downtempo".to_string(),
                "MP3".to_string(),
                String::new(),
                "42".to_string(),
            ]
        );
        st.votes = 0;
        assert_eq!(
            row_cells(&st)[5],
            String::new(),
            "unknown votes (database lists) stay empty"
        );
        assert_eq!(order_label(Order::Bitrate), "Order: Bitrate");
        assert_eq!(order_label(Order::default()), "Order: Clicks");
    }

    #[test]
    fn tag_suggestions() {
        let tags = vec![
            tag("rock", 500),
            tag("jazz", 300),
            tag("acid jazz", 50),
            tag("jazz fusion", 80),
            tag("pop", 400),
            tag("", 900),
        ];
        let names = |v: Vec<usize>| -> Vec<String> {
            v.into_iter().map(|i| tags[i].name.clone()).collect()
        };
        assert_eq!(
            names(suggestions(&tags, "JAZZ")),
            vec!["jazz", "jazz fusion", "acid jazz"],
            "prefix matches first, by station count"
        );
        assert_eq!(
            names(suggestions(&tags, "o")),
            vec!["rock", "pop", "jazz fusion"],
            "substring matches, by station count"
        );
        assert_eq!(
            names(suggestions(&tags, "  ")),
            vec!["rock", "pop", "jazz", "jazz fusion", "acid jazz"],
            "blank: the most used tags"
        );
        assert!(suggestions(&tags, "polka").is_empty());
        let many: Vec<Tag> = (0..50).map(|i| tag(&format!("t{i}"), i)).collect();
        assert_eq!(suggestions(&many, "t").len(), MAX_SUGGESTIONS);
    }

    #[test]
    fn keyboard_navigation() {
        // Station list (as the playlist).
        assert_eq!(step_index(None, 5, 1), Some(0));
        assert_eq!(step_index(Some(0), 5, 1), Some(1));
        assert_eq!(step_index(Some(0), 5, -1), Some(0));
        assert_eq!(step_index(Some(2), 50, 20), Some(22));
        assert_eq!(step_index(Some(40), 50, 20), Some(49));
        assert_eq!(step_index(Some(3), 50, i64::MIN), Some(0));
        assert_eq!(step_index(Some(3), 50, i64::MAX), Some(49));
        assert_eq!(step_index(Some(3), 0, 1), None);
        // Left list.
        assert_eq!(nav_step(0, VK_DOWN), Some(1));
        assert_eq!(nav_step(3, VK_DOWN), Some(3));
        assert_eq!(nav_step(0, VK_UP), Some(0));
        assert_eq!(nav_step(1, VK_END), Some(3));
        assert_eq!(nav_step(2, VK_HOME), Some(0));
        assert_eq!(nav_step(2, VK_RETURN), Some(2));
        assert_eq!(nav_step(2, VK_TAB), None);
        // Closed combos.
        assert_eq!(combo_step(0, 4, VK_DOWN), Some(1));
        assert_eq!(combo_step(3, 4, VK_RIGHT), Some(3));
        assert_eq!(combo_step(2, 4, VK_UP), Some(1));
        assert_eq!(combo_step(30, 200, VK_NEXT), Some(41));
        assert_eq!(combo_step(5, 200, VK_PRIOR), Some(0));
        assert_eq!(combo_step(5, 200, VK_END), Some(199));
        assert_eq!(combo_step(0, 0, VK_DOWN), None);
        assert_eq!(combo_step(0, 4, VK_RETURN), None);
        // Type-ahead.
        let labels = ["All countries", "Austria", "Belgium", "albania"];
        assert_eq!(type_ahead(&labels, Some(0), 'a'), Some(1));
        assert_eq!(type_ahead(&labels, Some(1), 'A'), Some(3));
        assert_eq!(type_ahead(&labels, Some(3), 'a'), Some(0));
        assert_eq!(type_ahead(&labels, None, 'b'), Some(2));
        assert_eq!(type_ahead(&labels, None, 'z'), None);
        assert_eq!(type_ahead(&labels, None, ' '), None);
    }

    #[test]
    fn tab_order() {
        let order = focus_order(true);
        assert_eq!(
            order,
            vec![
                Focus::Search,
                Focus::Country,
                Focus::Tag,
                Focus::Order,
                Focus::Button,
                Focus::Nav,
                Focus::List,
            ]
        );
        assert_eq!(next_focus_in(&order, Focus::Search, false), Focus::Country);
        assert_eq!(next_focus_in(&order, Focus::List, false), Focus::Search);
        assert_eq!(next_focus_in(&order, Focus::Search, true), Focus::List);
        let empty = focus_order(false);
        assert_eq!(next_focus_in(&empty, Focus::Nav, false), Focus::Search);
        assert_eq!(next_focus_in(&empty, Focus::Search, true), Focus::Nav);
        assert_eq!(next_focus_in(&empty, Focus::List, false), Focus::Search);
    }

    fn drop_list(n: usize, kind: DropKind, anchor: Rect) -> DropList {
        let items = (0..n)
            .map(|i| DropItem {
                label: format!("Item {i}"),
                detail: String::new(),
            })
            .collect();
        let measure = |t: &str| t.chars().count() as i32 * 7;
        DropList::new(
            kind,
            items,
            Some(0),
            anchor,
            Rect::new(0, 0, 1920, 1040),
            1.0,
            &measure,
        )
    }

    #[test]
    fn drop_list_geometry() {
        let anchor = Rect::new(100, 50, 120, 22);
        let l = drop_list(4, DropKind::Order, anchor);
        assert_eq!(l.rect, Rect::new(100, 72, 120, 4 * 22 + 6));
        assert_eq!(l.scrollbar(), None);
        assert_eq!(l.item_rect(0), Some(Rect::new(103, 75, 114, 22)));
        assert_eq!(l.item_at(110, 75 + 22 * 3 + 5), Some(3));
        assert_eq!(l.item_at(110, 74), None);
        let long = drop_list(40, DropKind::Country, anchor);
        assert_eq!(long.rect.h, 12 * 22 + 6);
        let sb = long.scrollbar().unwrap();
        assert_eq!((sb.right(), sb.w), (long.rect.right() - 1, 17));
        assert!(long.body().right() <= sb.x);
        assert!(long.thumb().is_some());
        // No room below: it opens above the anchor.
        let up = drop_list(40, DropKind::Country, Rect::new(100, 980, 180, 22));
        assert_eq!(up.rect.bottom(), 980);
        // Wide labels widen the list (up to 320 px).
        let measure = |t: &str| t.chars().count() as i32 * 7;
        let wide = DropList::new(
            DropKind::Country,
            vec![DropItem {
                label: "x".repeat(100),
                detail: "1,234".into(),
            }],
            None,
            anchor,
            Rect::new(0, 0, 1920, 1040),
            1.0,
            &measure,
        );
        assert_eq!(wide.rect.w, 320);
    }

    #[test]
    fn drop_list_keys() {
        let mut l = drop_list(40, DropKind::Country, Rect::new(100, 50, 180, 22));
        assert_eq!(l.key(VK_DOWN), DropOutcome::Redraw);
        assert_eq!(l.hot, Some(0));
        l.key(VK_DOWN);
        assert_eq!(l.hot, Some(1));
        l.key(VK_NEXT);
        assert_eq!(l.hot, Some(12));
        assert_eq!(l.top, 1, "the highlight stays in view");
        l.key(VK_END);
        assert_eq!((l.hot, l.top), (Some(39), 28));
        l.key(VK_HOME);
        assert_eq!((l.hot, l.top), (Some(0), 0));
        l.key(VK_UP);
        assert_eq!(l.hot, Some(0));
        assert_eq!(l.key(VK_RETURN), DropOutcome::Pick(0));
        assert_eq!(l.key(VK_ESCAPE), DropOutcome::Close);
        assert_eq!(l.key(0x41), DropOutcome::None);
        assert_eq!(l.type_ahead('i'), DropOutcome::Redraw);
        assert_eq!(l.hot, Some(1));
        let mut none = drop_list(3, DropKind::Tags, Rect::new(100, 50, 160, 22));
        assert_eq!(
            none.key(VK_RETURN),
            DropOutcome::Close,
            "Enter without a highlight"
        );
        none.key(VK_UP);
        assert_eq!(none.hot, Some(2), "Up from the box: the last suggestion");
    }

    #[test]
    fn drop_list_mouse_and_wheel() {
        let mut l = drop_list(40, DropKind::Country, Rect::new(100, 50, 180, 22));
        let first = l.item_rect(0).unwrap();
        assert_eq!(l.mouse_move(first.x + 5, first.y + 30), DropOutcome::Redraw);
        assert_eq!(l.hot, Some(1));
        assert_eq!(l.mouse_down(first.x + 5, first.y + 30), DropOutcome::None);
        assert_eq!(l.mouse_up(first.x + 5, first.y + 30), DropOutcome::Pick(1));
        assert_eq!(l.mouse_down(10, 10), DropOutcome::Close, "outside");
        assert_eq!(l.wheel(-120, 3), DropOutcome::Redraw);
        assert_eq!(l.top, 3);
        l.wheel(-1200, 3);
        assert_eq!(l.top, 28, "clamped to the last page");
        l.wheel(10, 3);
        assert_eq!(l.top, 27, "a small turn still scrolls a row");
        // Thumb drag.
        let th = l.thumb().unwrap();
        assert_eq!(l.mouse_down(th.x + 2, th.y + 2), DropOutcome::Redraw);
        l.mouse_move(th.x + 2, th.y - 500);
        assert_eq!(l.top, 0);
        assert_eq!(l.mouse_up(th.x + 2, th.y - 500), DropOutcome::Redraw);
        assert_eq!(l.drag, None);
    }
}

//! Custom layout (Faz 20): the playlist between a left and a right column, each
//! column holding up to two panels picked in View › Layout › Customize…. Pure
//! function of the client size and the splitter state, like layouts A and B.
//!
//! The panes use layout B's flat look (search box and tree, album art, lyrics,
//! thin playlist scrollbar); the Properties panel is layout A's list. A column
//! with no panel is left out, so the playlist alone is also a layout. The four
//! visualization panels (Faz 32, `ui::vis`) fill their whole area.

use super::layout::{chrome, m, Chrome};
use super::layout_b::{
    ART_PAD, LYRICS_HEADER_H, LYRICS_PAD, SEARCH_H, SEARCH_ICON, SEARCH_ICON_GAP, SEARCH_PAD,
};
use crate::geom::{px, Rect};

pub const LEFT_DEFAULT: i32 = 240;
pub const RIGHT_DEFAULT: i32 = 300;
pub const COL_MIN: i32 = 180;
pub const COL_MAX: i32 = 480;
/// Height of the upper panel of a column with two panels.
pub const TOP_DEFAULT: i32 = 300;
/// The smallest height of a panel that shares its column.
pub const PANEL_MIN: i32 = 96;
pub const PLAYLIST_MIN: i32 = 400;
pub const SCROLLBAR: i32 = super::layout_b::SCROLLBAR;

/// A panel the custom layout can show beside the playlist.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Panel {
    /// Search box over the library tree.
    Library,
    Art,
    Properties,
    Lyrics,
    /// Faz 32b: cascading value lists over the library (Genre → Album artist →
    /// Album); opt-in, in no preset.
    Filter,
    /// Visualization panels (Faz 32): log-frequency bars, level meter, scrolling
    /// spectrum over time, waveform.
    Spectrum,
    PeakMeter,
    Spectrogram,
    Oscilloscope,
    /// Faz 35: the library's album covers in rows; opt-in, in no preset.
    AlbumGrid,
    /// Faz 40: every playlist with its track count and length; opt-in, in no
    /// preset.
    PlaylistManager,
}

impl Panel {
    pub const ALL: [Panel; 11] = [
        Panel::Library,
        Panel::Art,
        Panel::Properties,
        Panel::Lyrics,
        Panel::Filter,
        Panel::Spectrum,
        Panel::PeakMeter,
        Panel::Spectrogram,
        Panel::Oscilloscope,
        Panel::AlbumGrid,
        Panel::PlaylistManager,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Panel::Library => "library",
            Panel::Art => "art",
            Panel::Properties => "properties",
            Panel::Lyrics => "lyrics",
            Panel::Filter => "filter",
            Panel::Spectrum => "spectrum",
            Panel::PeakMeter => "peak_meter",
            Panel::Spectrogram => "spectrogram",
            Panel::Oscilloscope => "oscilloscope",
            Panel::AlbumGrid => "album_grid",
            Panel::PlaylistManager => "playlist_manager",
        }
    }

    pub fn parse(s: &str) -> Option<Panel> {
        let s = s.trim();
        Panel::ALL
            .into_iter()
            .find(|p| p.key().eq_ignore_ascii_case(s))
    }
}

/// Playlist rows: compact (layout A's 19 px rows and one-line group headers) or
/// detailed (layout B's 20 px rows and 40 px group headers with covers).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum Density {
    Compact,
    #[default]
    Detailed,
}

impl Density {
    pub const ALL: [Density; 2] = [Density::Compact, Density::Detailed];

    pub fn key(self) -> &'static str {
        match self {
            Density::Compact => "compact",
            Density::Detailed => "detailed",
        }
    }

    pub fn parse(s: &str) -> Option<Density> {
        let s = s.trim();
        Density::ALL
            .into_iter()
            .find(|d| d.key().eq_ignore_ascii_case(s))
    }
}

/// One of the four places a panel can go.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Slot {
    LeftTop,
    LeftBottom,
    RightTop,
    RightBottom,
}

impl Slot {
    pub const ALL: [Slot; 4] = [
        Slot::LeftTop,
        Slot::LeftBottom,
        Slot::RightTop,
        Slot::RightBottom,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Slot::LeftTop => "left_top",
            Slot::LeftBottom => "left_bottom",
            Slot::RightTop => "right_top",
            Slot::RightBottom => "right_bottom",
        }
    }

    fn index(self) -> (bool, usize) {
        match self {
            Slot::LeftTop => (false, 0),
            Slot::LeftBottom => (false, 1),
            Slot::RightTop => (true, 0),
            Slot::RightBottom => (true, 1),
        }
    }
}

/// Which panel goes where (View › Layout › Customize…): top and bottom of each
/// column, every panel at most once. A column with one panel gives it the whole
/// height, whichever of its two places it is in.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Spec {
    pub left: [Option<Panel>; 2],
    pub right: [Option<Panel>; 2],
    pub density: Density,
}

impl Default for Spec {
    /// Every panel: library over properties on the left, art over lyrics on the
    /// right.
    fn default() -> Spec {
        Spec {
            left: [Some(Panel::Library), Some(Panel::Properties)],
            right: [Some(Panel::Art), Some(Panel::Lyrics)],
            density: Density::Detailed,
        }
    }
}

impl Spec {
    /// Layout A's panels (art over properties on the left, compact rows).
    pub fn classic() -> Spec {
        Spec {
            left: [Some(Panel::Art), Some(Panel::Properties)],
            right: [None, None],
            density: Density::Compact,
        }
    }

    /// Layout B's panels (library left, art over lyrics right, detailed rows).
    pub fn advanced() -> Spec {
        Spec {
            left: [Some(Panel::Library), None],
            right: [Some(Panel::Art), Some(Panel::Lyrics)],
            density: Density::Detailed,
        }
    }

    /// Only the playlist (the rows keep `density`).
    pub fn playlist_only(density: Density) -> Spec {
        Spec {
            left: [None, None],
            right: [None, None],
            density,
        }
    }

    pub fn panel_at(&self, slot: Slot) -> Option<Panel> {
        let (right, i) = slot.index();
        if right {
            self.right[i]
        } else {
            self.left[i]
        }
    }

    pub fn set_slot(&mut self, slot: Slot, p: Option<Panel>) {
        let (right, i) = slot.index();
        if right {
            self.right[i] = p;
        } else {
            self.left[i] = p;
        }
    }

    pub fn slot_of(&self, p: Panel) -> Option<Slot> {
        Slot::ALL.into_iter().find(|s| self.panel_at(*s) == Some(p))
    }

    pub fn contains(&self, p: Panel) -> bool {
        self.slot_of(p).is_some()
    }

    /// Puts `p` in `slot` (`None`: hides it). A panel already there takes `p`'s
    /// old place (or is hidden when `p` was hidden).
    pub fn place(&mut self, p: Panel, slot: Option<Slot>) {
        let old = self.slot_of(p);
        if old == slot {
            return;
        }
        if let Some(o) = old {
            self.set_slot(o, None);
        }
        if let Some(s) = slot {
            let other = self.panel_at(s);
            self.set_slot(s, Some(p));
            if let (Some(o), Some(q)) = (old, other) {
                self.set_slot(o, Some(q));
            }
        }
    }

    /// Every panel at most once (the first place wins).
    pub fn normalized(mut self) -> Spec {
        let mut seen: Vec<Panel> = Vec::new();
        for s in Slot::ALL {
            if let Some(p) = self.panel_at(s) {
                if seen.contains(&p) {
                    self.set_slot(s, None);
                } else {
                    seen.push(p);
                }
            }
        }
        self
    }

    /// The panels of a column top to bottom, without the empty places.
    fn column(col: &[Option<Panel>; 2], lyrics_visible: bool) -> Vec<Panel> {
        col.iter()
            .flatten()
            .copied()
            .filter(|p| lyrics_visible || *p != Panel::Lyrics)
            .collect()
    }
}

/// Splitter positions in 96-DPI units (persisted in `state.toml`) and the panels.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct State {
    pub spec: Spec,
    pub left_w: i32,
    pub right_w: i32,
    /// Height of the upper panel of the left / right column when it has two.
    pub left_top_h: i32,
    pub right_top_h: i32,
    /// View › Lyrics: a lyrics panel of the spec is shown (hidden: the other
    /// panel of its column takes the space, as in layout B).
    pub lyrics_visible: bool,
    pub status_visible: bool,
    /// Toolbar content height at 96 DPI; 0 while it is hidden (Faz 41).
    pub toolbar: i32,
    pub scale: f32,
}

impl Default for State {
    fn default() -> State {
        State {
            spec: Spec::default(),
            left_w: LEFT_DEFAULT,
            right_w: RIGHT_DEFAULT,
            left_top_h: TOP_DEFAULT,
            right_top_h: TOP_DEFAULT,
            lyrics_visible: true,
            status_visible: true,
            toolbar: crate::ui::layout::m::TOOLBAR_CONTENT_H,
            scale: 1.0,
        }
    }
}

impl State {
    /// The panel is on screen (in the spec, and lyrics not hidden).
    pub fn shows(&self, p: Panel) -> bool {
        self.spec.contains(p) && (p != Panel::Lyrics || self.lyrics_visible)
    }

    fn left_panels(&self) -> Vec<Panel> {
        Spec::column(&self.spec.left, self.lyrics_visible)
    }

    fn right_panels(&self) -> Vec<Panel> {
        Spec::column(&self.spec.right, self.lyrics_visible)
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Rects {
    pub chrome: Chrome,
    /// The left / right column (zero width when it has no panel).
    pub left: Rect,
    pub right: Rect,
    /// Splitters beside the playlist (zero width without their column).
    pub vsplit_left: Rect,
    pub vsplit_right: Rect,
    /// Splitters between the two panels of a column (zero height with one).
    pub hsplit_left: Rect,
    pub hsplit_right: Rect,
    pub playlist_area: Rect,
    pub tabs: Rect,
    /// Column area of the header (short of the scrollbar).
    pub header: Rect,
    /// Header background above the scrollbar.
    pub header_pad: Rect,
    pub rows: Rect,
    pub scrollbar: Rect,
    /// Library panel, its framed search box, magnifier, EDIT area and tree.
    pub library: Rect,
    pub search: Rect,
    pub search_icon: Rect,
    pub search_edit: Rect,
    pub tree: Rect,
    /// Album art panel and its square image.
    pub art: Rect,
    pub art_image: Rect,
    pub props: Rect,
    pub lyrics_header: Rect,
    pub lyrics: Rect,
    /// Lyrics body minus its padding.
    pub lyrics_text: Rect,
    /// The filter panel (its lists are placed by `widgets::facets::layout`).
    pub filter: Rect,
    /// Visualization panels (Faz 32), each its whole area.
    pub spectrum: Rect,
    pub peak_meter: Rect,
    pub spectrogram: Rect,
    pub oscilloscope: Rect,
    /// The album grid panel (Faz 35; its tiles are placed by
    /// `widgets::albumgrid::layout`).
    pub album_grid: Rect,
    /// The playlist manager panel (Faz 40; its rows are placed by
    /// `widgets::plman::layout`).
    pub playlist_manager: Rect,
}

impl Rects {
    /// The whole area of panel `p` (empty when it is not shown).
    pub fn panel(&self, p: Panel) -> Rect {
        match p {
            Panel::Library => self.library,
            Panel::Art => self.art,
            Panel::Properties => self.props,
            Panel::Lyrics => self.lyrics_header.union(&self.lyrics),
            Panel::Filter => self.filter,
            Panel::Spectrum => self.spectrum,
            Panel::PeakMeter => self.peak_meter,
            Panel::Spectrogram => self.spectrogram,
            Panel::Oscilloscope => self.oscilloscope,
            Panel::AlbumGrid => self.album_grid,
            Panel::PlaylistManager => self.playlist_manager,
        }
    }
}

fn design_width(w: i32, s: f32) -> i32 {
    (w as f32 / s).floor() as i32
}

/// Effective (left, right) column widths in design units (0 for a column with
/// no panel). Each keeps its range; when the window cannot fit both beside a
/// 400 px playlist the right column gives way first, then the left one.
pub fn column_widths(w: i32, st: &State) -> (i32, i32) {
    let has_l = !st.left_panels().is_empty();
    let has_r = !st.right_panels().is_empty();
    let splits = (has_l as i32 + has_r as i32) * m::SPLITTER;
    let avail = design_width(w, st.scale) - splits - PLAYLIST_MIN;
    let mut left = if has_l {
        st.left_w.clamp(COL_MIN, COL_MAX)
    } else {
        0
    };
    let mut right = if has_r {
        st.right_w.clamp(COL_MIN, COL_MAX)
    } else {
        0
    };
    if left + right > avail {
        if has_r {
            right = (avail - left).max(COL_MIN);
        }
        if has_l && left + right > avail {
            left = (avail - right).max(COL_MIN);
        }
    }
    (left, right)
}

/// Height in design units of the upper of two panels in a body of `body_h`
/// physical pixels: both keep [`PANEL_MIN`].
fn top_height(body_h: i32, want: i32, s: f32) -> i32 {
    let body = (body_h as f32 / s).round() as i32;
    let max = body - m::SPLITTER - PANEL_MIN;
    want.clamp(PANEL_MIN, max.max(PANEL_MIN))
}

/// Panel rectangles of one column (`col`, physical pixels) into `r`.
fn place_column(r: &mut Rects, col: Rect, panels: &[Panel], top_want: i32, s: f32) -> Rect {
    let split = px(m::SPLITTER, s);
    let mut areas: Vec<(Panel, Rect)> = Vec::new();
    let mut hsplit = Rect::new(col.x, col.y, col.w, 0);
    match panels {
        [] => {}
        [p] => areas.push((*p, col)),
        [top, bottom, ..] => {
            let top_h = px(top_height(col.h, top_want, s), s).min(col.h);
            let t = Rect::new(col.x, col.y, col.w, top_h);
            hsplit = Rect::new(col.x, t.bottom(), col.w, split);
            let b = Rect::new(
                col.x,
                hsplit.bottom(),
                col.w,
                (col.bottom() - hsplit.bottom()).max(0),
            );
            areas.push((*top, t));
            areas.push((*bottom, b));
        }
    }
    let alone = areas.len() == 1;
    for (p, a) in areas {
        match p {
            Panel::Library => place_library(r, a, s),
            Panel::Art => {
                r.art = a;
                let img = (a.w.min(a.h) - 2 * px(ART_PAD, s)).max(0);
                r.art_image = if alone {
                    // Alone in its column: the cover stays at the top.
                    let pad = (a.w - img) / 2;
                    Rect::new(a.x + pad, a.y + pad, img, img)
                } else {
                    a.center_box(img, img)
                };
            }
            Panel::Properties => r.props = a,
            Panel::Lyrics => {
                let header_h = px(LYRICS_HEADER_H, s).min(a.h);
                r.lyrics_header = Rect::new(a.x, a.y, a.w, header_h);
                r.lyrics = Rect::new(
                    a.x,
                    r.lyrics_header.bottom(),
                    a.w,
                    (a.bottom() - r.lyrics_header.bottom()).max(0),
                );
                let (lv, lh) = (px(LYRICS_PAD.0, s), px(LYRICS_PAD.1, s));
                r.lyrics_text = r.lyrics.inset(lv, lh, lv, lh);
            }
            Panel::Filter => r.filter = a,
            Panel::Spectrum => r.spectrum = a,
            Panel::PeakMeter => r.peak_meter = a,
            Panel::Spectrogram => r.spectrogram = a,
            Panel::Oscilloscope => r.oscilloscope = a,
            Panel::AlbumGrid => r.album_grid = a,
            Panel::PlaylistManager => r.playlist_manager = a,
        }
    }
    hsplit
}

/// Search box and tree in `a`, as in layout B's library pane.
fn place_library(r: &mut Rects, a: Rect, s: f32) {
    let (pt, pr, pb, pl) = SEARCH_PAD;
    r.library = a;
    r.search = Rect::new(
        a.x + px(pl, s),
        a.y + px(pt, s),
        (a.w - px(pl, s) - px(pr, s)).max(0),
        px(SEARCH_H, s),
    );
    let icon = px(SEARCH_ICON, s);
    let inset = (r.search.h - icon) / 2;
    r.search_icon = Rect::new(r.search.x + inset, r.search.y + inset, icon, icon);
    let edit_x = r.search_icon.right() + px(SEARCH_ICON_GAP, s);
    r.search_edit = Rect::new(
        edit_x,
        r.search.y + 1,
        (r.search.right() - 1 - inset - edit_x).max(0),
        (r.search.h - 2).max(0),
    );
    let tree_y = r.search.bottom() + px(pb, s);
    r.tree = Rect::new(a.x, tree_y, a.w, (a.bottom() - tree_y).max(0));
}

pub fn compute(w: i32, h: i32, st: &State) -> Rects {
    let s = st.scale;
    let c = chrome(w, h, s, st.status_visible, st.toolbar);
    let body = c.body;
    let (left_d, right_d) = column_widths(w, st);
    let split = px(m::SPLITTER, s);
    let mut r = Rects {
        chrome: c,
        ..Default::default()
    };

    let left_w = px(left_d, s).min(w);
    r.left = Rect::new(0, body.y, left_w, body.h);
    let lsplit = if left_d > 0 { split } else { 0 };
    r.vsplit_left = Rect::new(r.left.right(), body.y, lsplit, body.h);
    let right_w = px(right_d, s);
    let rsplit = if right_d > 0 { split } else { 0 };
    let right_x = (w - right_w).max(r.vsplit_left.right() + rsplit);
    r.vsplit_right = Rect::new(right_x - rsplit, body.y, rsplit, body.h);
    r.right = Rect::new(right_x, body.y, (w - right_x).max(0), body.h);
    if right_d == 0 {
        r.right.w = 0;
    }

    // Playlist between the columns (layout B's flat pane).
    let pa_x = r.vsplit_left.right();
    r.playlist_area = Rect::new(pa_x, body.y, (r.vsplit_right.x - pa_x).max(0), body.h);
    let pa = r.playlist_area;
    r.tabs = Rect::new(pa.x, body.y, pa.w, px(m::TABS_H, s));
    let sb = px(SCROLLBAR, s);
    r.header = Rect::new(
        pa.x,
        r.tabs.bottom(),
        (pa.w - sb).max(0),
        px(m::HEADER_H, s),
    );
    r.header_pad = Rect::new(
        r.header.right(),
        r.header.y,
        (pa.right() - r.header.right()).max(0),
        r.header.h,
    );
    r.scrollbar = Rect::new(
        r.header.right(),
        r.header.bottom(),
        (pa.right() - r.header.right()).max(0),
        (body.bottom() - r.header.bottom()).max(0),
    );
    r.rows = Rect::new(
        pa.x,
        r.header.bottom(),
        r.header.w,
        (body.bottom() - r.header.bottom()).max(0),
    );

    let (left, right) = (r.left, r.right);
    r.hsplit_left = place_column(&mut r, left, &st.left_panels(), st.left_top_h, s);
    r.hsplit_right = place_column(&mut r, right, &st.right_panels(), st.right_top_h, s);
    r
}

/// Left splitter drag: new left column width (design units) for a mouse x.
pub fn left_from_drag(w: i32, x: i32, st: &State) -> i32 {
    let s = st.scale;
    let (_, right) = column_widths(w, st);
    let rsplit = if right > 0 { m::SPLITTER } else { 0 };
    let max = (design_width(w, s) - m::SPLITTER - rsplit - right - PLAYLIST_MIN).min(COL_MAX);
    let design_x = (x as f32 / s).round() as i32;
    design_x.clamp(COL_MIN, max.max(COL_MIN))
}

/// Right splitter drag: new right column width (design units) for a mouse x at
/// the splitter's left edge.
pub fn right_from_drag(w: i32, x: i32, st: &State) -> i32 {
    let s = st.scale;
    let (left, _) = column_widths(w, st);
    let lsplit = if left > 0 { m::SPLITTER } else { 0 };
    let wd = design_width(w, s);
    let max = (wd - m::SPLITTER - lsplit - left - PLAYLIST_MIN).min(COL_MAX);
    let design = wd - (x as f32 / s).round() as i32 - m::SPLITTER;
    design.clamp(COL_MIN, max.max(COL_MIN))
}

/// Column splitter drag: new upper panel height (design units) for a mouse y.
pub fn top_from_drag(h: i32, y: i32, st: &State) -> i32 {
    let s = st.scale;
    let c = chrome(1, h, s, st.status_visible, st.toolbar);
    let design = ((y - c.body.y) as f32 / s).round() as i32;
    top_height(c.body.h, design, s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn st(spec: Spec) -> State {
        State {
            spec,
            ..State::default()
        }
    }

    #[test]
    fn default_window_shows_every_panel() {
        // 1280×800 window − 31 px caption = 1280×769 client, body 50..747.
        let r = compute(1280, 769, &State::default());
        assert_eq!(r.chrome.body, Rect::new(0, 50, 1280, 697));
        assert_eq!(r.left, Rect::new(0, 50, 240, 697));
        assert_eq!(r.vsplit_left, Rect::new(240, 50, 4, 697));
        assert_eq!(r.playlist_area, Rect::new(244, 50, 732, 697));
        assert_eq!(r.vsplit_right, Rect::new(976, 50, 4, 697));
        assert_eq!(r.right, Rect::new(980, 50, 300, 697));
        // Left: library (search box and tree) over properties.
        assert_eq!(r.library, Rect::new(0, 50, 240, 300));
        assert_eq!(r.search, Rect::new(6, 56, 228, 22));
        assert_eq!(r.search_icon, Rect::new(9, 59, 16, 16));
        assert_eq!(r.search_edit, Rect::new(29, 57, 201, 20));
        assert_eq!(r.tree, Rect::new(0, 82, 240, 268));
        assert_eq!(r.hsplit_left, Rect::new(0, 350, 240, 4));
        assert_eq!(r.props, Rect::new(0, 354, 240, 393));
        // Right: art over lyrics, as in layout B.
        assert_eq!(r.art, Rect::new(980, 50, 300, 300));
        assert_eq!(r.art_image, Rect::new(986, 56, 288, 288));
        assert_eq!(r.hsplit_right, Rect::new(980, 350, 300, 4));
        assert_eq!(r.lyrics_header, Rect::new(980, 354, 300, 22));
        assert_eq!(r.lyrics, Rect::new(980, 376, 300, 371));
        assert_eq!(r.lyrics_text, Rect::new(990, 384, 280, 355));
        // Playlist pane as in layout B.
        assert_eq!(r.tabs, Rect::new(244, 50, 732, 24));
        assert_eq!(r.header, Rect::new(244, 74, 720, 20));
        assert_eq!(r.header_pad, Rect::new(964, 74, 12, 20));
        assert_eq!(r.rows, Rect::new(244, 94, 720, 653));
        assert_eq!(r.scrollbar, Rect::new(964, 94, 12, 653));
        assert_eq!(r.panel(Panel::Lyrics), Rect::new(980, 354, 300, 393));
    }

    #[test]
    fn the_advanced_preset_matches_layout_b() {
        let b = super::super::layout_b::compute(1280, 769, &Default::default());
        let r = compute(1280, 769, &st(Spec::advanced()));
        assert_eq!(r.library, b.library);
        assert_eq!(r.search, b.search);
        assert_eq!(r.search_edit, b.search_edit);
        assert_eq!(r.tree, b.tree);
        assert_eq!(r.vsplit_left, b.vsplit_left);
        assert_eq!(r.playlist_area, b.playlist_area);
        assert_eq!(r.header, b.header);
        assert_eq!(r.rows, b.rows);
        assert_eq!(r.scrollbar, b.scrollbar);
        assert_eq!(r.vsplit_right, b.vsplit_right);
        assert_eq!(r.right, b.right);
        assert_eq!(r.art, b.art);
        assert_eq!(r.art_image, b.art_image);
        assert_eq!(r.hsplit_right, b.hsplit);
        assert_eq!(r.lyrics_header, b.lyrics_header);
        assert_eq!(r.lyrics, b.lyrics);
        assert_eq!(r.lyrics_text, b.lyrics_text);
        assert!(r.props.is_empty());
        assert_eq!(r.hsplit_left.h, 0);
    }

    #[test]
    fn empty_columns_are_left_out() {
        let r = compute(1280, 769, &st(Spec::playlist_only(Density::Compact)));
        assert_eq!(r.left.w, 0);
        assert_eq!(r.right.w, 0);
        assert_eq!(r.vsplit_left.w, 0);
        assert_eq!(r.vsplit_right.w, 0);
        assert_eq!(r.playlist_area, Rect::new(0, 50, 1280, 697));
        assert!(r.tree.is_empty() && r.art.is_empty() && r.props.is_empty());
        // Only a right column.
        let spec = Spec {
            left: [None, None],
            right: [None, Some(Panel::Properties)],
            density: Density::Detailed,
        };
        let r = compute(1280, 769, &st(spec));
        assert_eq!(r.playlist_area, Rect::new(0, 50, 976, 697));
        assert_eq!(r.vsplit_right, Rect::new(976, 50, 4, 697));
        // Alone in its column, a bottom panel takes the whole height.
        assert_eq!(r.props, Rect::new(980, 50, 300, 697));
        assert_eq!(r.hsplit_right.h, 0);
    }

    #[test]
    fn hidden_lyrics_give_their_space_away() {
        let mut s = State {
            lyrics_visible: false,
            ..State::default()
        };
        let r = compute(1280, 769, &s);
        assert!(r.lyrics.is_empty() && r.lyrics_header.is_empty());
        assert_eq!(r.art, Rect::new(980, 50, 300, 697));
        // The cover stays at the top of a column it has alone.
        assert_eq!(r.art_image, Rect::new(986, 56, 288, 288));
        assert!(s.shows(Panel::Art) && !s.shows(Panel::Lyrics));
        // Lyrics alone in a column: hiding them removes the column.
        s.spec = Spec {
            left: [Some(Panel::Library), None],
            right: [Some(Panel::Lyrics), None],
            density: Density::Detailed,
        };
        let r = compute(1280, 769, &s);
        assert_eq!(r.right.w, 0);
        assert_eq!(r.playlist_area, Rect::new(244, 50, 1036, 697));
    }

    #[test]
    fn narrow_windows_keep_the_playlist_and_the_minimums() {
        // 800×500 window: client 800×469; 800 − 8 − 400 = 392 for both columns.
        let r = compute(800, 469, &State::default());
        assert_eq!(column_widths(800, &State::default()), (212, 180));
        assert_eq!(r.left.w, 212);
        assert_eq!(r.right.w, 180);
        assert_eq!(r.playlist_area.w, 400);
        // Two panels in a short column both keep 96 px.
        let s = State {
            left_top_h: 10_000,
            ..State::default()
        };
        let r = compute(800, 469, &s);
        let body = r.chrome.body;
        assert_eq!(r.props.h, PANEL_MIN);
        assert_eq!(r.library.y, body.y);
        assert_eq!(r.library.h + 4 + r.props.h, body.h);
        let s = State {
            left_top_h: 1,
            ..State::default()
        };
        assert_eq!(compute(800, 469, &s).library.h, PANEL_MIN);
    }

    #[test]
    fn scaled_geometry() {
        let s = State {
            scale: 1.5,
            ..State::default()
        };
        let r = compute(1920, 1154, &s);
        assert_eq!(r.left.w, 360);
        assert_eq!(r.vsplit_left.w, 6);
        assert_eq!(r.right.w, 450);
        assert_eq!(r.library.h, 450);
        assert_eq!(r.search.h, 33);
    }

    #[test]
    fn drags_respect_the_ranges() {
        let s = State::default();
        assert_eq!(left_from_drag(1280, 300, &s), 300);
        assert_eq!(left_from_drag(1280, 10, &s), COL_MIN);
        // 1280 − 8 − 300 − 400 = 572 → capped at 480.
        assert_eq!(left_from_drag(1280, 900, &s), COL_MAX);
        // Right splitter at x 880: 1280 − 880 − 4 = 396.
        assert_eq!(right_from_drag(1280, 880, &s), 396);
        assert_eq!(right_from_drag(1280, 1270, &s), COL_MIN);
        let body_y = compute(1280, 769, &s).chrome.body.y;
        assert_eq!(top_from_drag(769, body_y + 200, &s), 200);
        assert_eq!(top_from_drag(769, body_y + 5, &s), PANEL_MIN);
        assert_eq!(top_from_drag(769, body_y + 5000, &s), 697 - 4 - PANEL_MIN);
    }

    #[test]
    fn placing_panels_moves_and_swaps() {
        let mut spec = Spec::default();
        // Into an occupied place: the panels swap.
        spec.place(Panel::Lyrics, Some(Slot::LeftTop));
        assert_eq!(spec.left, [Some(Panel::Lyrics), Some(Panel::Properties)]);
        assert_eq!(spec.right, [Some(Panel::Art), Some(Panel::Library)]);
        // Hidden.
        spec.place(Panel::Art, None);
        assert_eq!(spec.right, [None, Some(Panel::Library)]);
        assert!(!spec.contains(Panel::Art));
        // From hidden into an occupied place: the other one is hidden.
        spec.place(Panel::Art, Some(Slot::LeftBottom));
        assert_eq!(spec.left, [Some(Panel::Lyrics), Some(Panel::Art)]);
        assert!(!spec.contains(Panel::Properties));
        assert_eq!(spec.slot_of(Panel::Art), Some(Slot::LeftBottom));
        assert_eq!(spec.panel_at(Slot::RightBottom), Some(Panel::Library));
        // Same place: nothing changes.
        let before = spec;
        spec.place(Panel::Art, Some(Slot::LeftBottom));
        assert_eq!(spec, before);
    }

    #[test]
    fn normalizing_keeps_the_first_place_of_each_panel() {
        let spec = Spec {
            left: [Some(Panel::Art), Some(Panel::Art)],
            right: [Some(Panel::Lyrics), Some(Panel::Art)],
            density: Density::Compact,
        }
        .normalized();
        assert_eq!(spec.left, [Some(Panel::Art), None]);
        assert_eq!(spec.right, [Some(Panel::Lyrics), None]);
    }

    #[test]
    fn the_filter_panel_takes_its_place() {
        // Over the properties on the left (Faz 32b); in no preset.
        let spec = Spec {
            left: [Some(Panel::Filter), Some(Panel::Properties)],
            right: [None, None],
            density: Density::Detailed,
        };
        let r = compute(1280, 769, &st(spec));
        assert_eq!(r.filter, Rect::new(0, 50, 240, 300));
        assert_eq!(r.panel(Panel::Filter), r.filter);
        assert_eq!(r.props, Rect::new(0, 354, 240, 393));
        // At the smallest height it keeps 96 px.
        let s = State {
            spec,
            left_top_h: 1,
            ..State::default()
        };
        assert_eq!(compute(800, 469, &s).filter.h, PANEL_MIN);
        for p in [Spec::default(), Spec::classic(), Spec::advanced()] {
            assert!(!p.contains(Panel::Filter));
            assert!(compute(1280, 769, &st(p)).filter.is_empty());
        }
    }

    #[test]
    fn the_album_grid_takes_its_place() {
        // Alone in the narrowest right column (Faz 35); in no preset.
        let spec = Spec {
            left: [None, None],
            right: [Some(Panel::AlbumGrid), None],
            density: Density::Detailed,
        };
        let s = State {
            spec,
            right_w: COL_MIN,
            ..State::default()
        };
        let r = compute(1280, 769, &s);
        assert_eq!(r.album_grid, Rect::new(1100, 50, 180, 697));
        assert_eq!(r.panel(Panel::AlbumGrid), r.album_grid);
        // Under the library on the left.
        let spec = Spec {
            left: [Some(Panel::Library), Some(Panel::AlbumGrid)],
            right: [None, None],
            density: Density::Compact,
        };
        let r = compute(1280, 769, &st(spec));
        assert_eq!(r.album_grid, Rect::new(0, 354, 240, 393));
        for p in [Spec::default(), Spec::classic(), Spec::advanced()] {
            assert!(!p.contains(Panel::AlbumGrid));
            assert!(compute(1280, 769, &st(p)).album_grid.is_empty());
        }
    }

    #[test]
    fn the_playlist_manager_takes_its_place_once() {
        // Faz 40: over the art in the left column; in no preset.
        let spec = Spec {
            left: [Some(Panel::PlaylistManager), Some(Panel::Art)],
            right: [None, None],
            density: Density::Detailed,
        };
        let r = compute(1280, 769, &st(spec));
        assert_eq!(r.playlist_manager, Rect::new(0, 50, 240, 300));
        assert_eq!(r.panel(Panel::PlaylistManager), r.playlist_manager);
        // At most once: a second place is dropped, and moving it swaps.
        let twice = Spec {
            right: [Some(Panel::PlaylistManager), None],
            ..spec
        }
        .normalized();
        assert_eq!(twice.slot_of(Panel::PlaylistManager), Some(Slot::LeftTop));
        assert_eq!(twice.panel_at(Slot::RightTop), None);
        let mut moved = spec;
        moved.place(Panel::PlaylistManager, Some(Slot::LeftBottom));
        assert_eq!(moved.panel_at(Slot::LeftTop), Some(Panel::Art));
        assert_eq!(
            moved.panel_at(Slot::LeftBottom),
            Some(Panel::PlaylistManager)
        );
        for p in [Spec::default(), Spec::classic(), Spec::advanced()] {
            assert!(!p.contains(Panel::PlaylistManager));
            assert!(compute(1280, 769, &st(p)).playlist_manager.is_empty());
        }
    }

    #[test]
    fn visualization_panels_fill_their_place() {
        let spec = Spec {
            left: [Some(Panel::Spectrum), Some(Panel::PeakMeter)],
            right: [Some(Panel::Spectrogram), Some(Panel::Oscilloscope)],
            density: Density::Detailed,
        };
        let r = compute(1280, 769, &st(spec));
        assert_eq!(r.spectrum, Rect::new(0, 50, 240, 300));
        assert_eq!(r.peak_meter, Rect::new(0, 354, 240, 393));
        assert_eq!(r.spectrogram, Rect::new(980, 50, 300, 300));
        assert_eq!(r.oscilloscope, Rect::new(980, 354, 300, 393));
        for p in [
            Panel::Spectrum,
            Panel::PeakMeter,
            Panel::Spectrogram,
            Panel::Oscilloscope,
        ] {
            assert!(!r.panel(p).is_empty());
            assert!(st(spec).shows(p));
        }
        assert!(r.library.is_empty() && r.art.is_empty() && r.lyrics.is_empty());
        // Smallest place: a 180 px column of two 96 px panels.
        let s = State {
            left_w: 1,
            left_top_h: 1,
            ..st(spec)
        };
        let r = compute(800, 469, &s);
        assert_eq!((r.spectrum.w, r.spectrum.h), (COL_MIN, PANEL_MIN));
        // Every panel at most once.
        let twice = Spec {
            left: [Some(Panel::Spectrum), Some(Panel::Spectrum)],
            ..spec
        }
        .normalized();
        assert_eq!(twice.left, [Some(Panel::Spectrum), None]);
    }

    #[test]
    fn keys_round_trip() {
        for p in Panel::ALL {
            assert_eq!(Panel::parse(p.key()), Some(p));
        }
        assert_eq!(Panel::parse(" Lyrics "), Some(Panel::Lyrics));
        assert_eq!(Panel::parse("FILTER"), Some(Panel::Filter));
        assert_eq!(Panel::parse("PEAK_METER"), Some(Panel::PeakMeter));
        assert_eq!(Panel::parse("tree"), None);
        // The visualization panels come after the Faz 20 ones.
        assert_eq!(
            Panel::ALL[5..9],
            [
                Panel::Spectrum,
                Panel::PeakMeter,
                Panel::Spectrogram,
                Panel::Oscilloscope
            ]
        );
        // Then the album grid (Faz 35).
        assert_eq!(Panel::ALL[9], Panel::AlbumGrid);
        assert_eq!(Panel::parse("Album_Grid"), Some(Panel::AlbumGrid));
        // Then the playlist manager (Faz 40), the last one.
        assert_eq!(Panel::ALL[10], Panel::PlaylistManager);
        assert_eq!(Panel::ALL.last(), Some(&Panel::PlaylistManager));
        assert_eq!(
            Panel::parse(" Playlist_Manager "),
            Some(Panel::PlaylistManager)
        );
        assert_eq!(Panel::PlaylistManager.key(), "playlist_manager");
        for d in Density::ALL {
            assert_eq!(Density::parse(d.key()), Some(d));
        }
        assert_eq!(Density::parse("roomy"), None);
    }
}

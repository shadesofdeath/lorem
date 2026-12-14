//! Layout B — Advanced (§7.5). Pure function of the client size and splitter state.
//!
//! Library pane (search box + tree) · playlist pane (tabs, header, rows, thin
//! scrollbar) · right pane (album art over lyrics), separated by 4 px splitters.
//! View › Playlist manager (Faz 40) docks the manager between the library pane
//! and the playlist, with a splitter of its own; without it every rectangle is
//! as before.

use super::layout::{chrome, m, Chrome};
use crate::geom::{px, Rect};

pub const LIB_DEFAULT: i32 = 240;
pub const LIB_MIN: i32 = 180;
pub const LIB_MAX: i32 = 400;
pub const RIGHT_DEFAULT: i32 = 300;
pub const RIGHT_MIN: i32 = 220;
pub const RIGHT_MAX: i32 = 480;
pub const ART_DEFAULT: i32 = 300;
pub const ART_MIN: i32 = 120;
pub const ART_MAX: i32 = 480;
pub const PLAYLIST_MIN: i32 = 400;
/// Padding around the album art; the image is `min(w, h) − 2 × ART_PAD`.
pub const ART_PAD: i32 = 6;
/// Search box area padding: top, right, bottom, left.
pub const SEARCH_PAD: (i32, i32, i32, i32) = (6, 6, 4, 6);
pub const SEARCH_H: i32 = 22;
pub const SEARCH_ICON: i32 = 16;
pub const SEARCH_ICON_GAP: i32 = 4;
pub const LYRICS_HEADER_H: i32 = 22;
/// Lyrics body padding: vertical, horizontal.
pub const LYRICS_PAD: (i32, i32) = (8, 10);
pub const SCROLLBAR: i32 = 12;
pub const ROW_H: i32 = 20;
pub const GROUP_H: i32 = 40;
pub const TREE_ROW_H: i32 = 20;

/// Splitter positions in 96-DPI units (persisted in the config).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct State {
    pub lib_w: i32,
    pub right_w: i32,
    pub art_h: i32,
    pub status_visible: bool,
    /// Toolbar content height at 96 DPI; 0 while it is hidden (Faz 41).
    pub toolbar: i32,
    /// View › Lyrics: the lyrics panel under the art (hidden: the art fills the pane).
    pub lyrics_visible: bool,
    pub scale: f32,
    /// The docked playlist manager's width (Faz 40); 0: not shown.
    pub dock: i32,
}

impl Default for State {
    fn default() -> State {
        State {
            lib_w: LIB_DEFAULT,
            right_w: RIGHT_DEFAULT,
            art_h: ART_DEFAULT,
            status_visible: true,
            toolbar: crate::ui::layout::m::TOOLBAR_CONTENT_H,
            lyrics_visible: true,
            scale: 1.0,
            dock: 0,
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Rects {
    pub chrome: Chrome,
    pub library: Rect,
    /// The framed search box (22 px high).
    pub search: Rect,
    /// Magnifier icon inside the search box.
    pub search_icon: Rect,
    /// Space for the native EDIT, right of the icon (inside the frame).
    pub search_edit: Rect,
    pub tree: Rect,
    pub vsplit_left: Rect,
    pub playlist_area: Rect,
    pub tabs: Rect,
    /// Column area of the header (12 px short of the right edge).
    pub header: Rect,
    /// Header background above the scrollbar.
    pub header_pad: Rect,
    pub rows: Rect,
    /// Thin scrollbar beside the rows.
    pub scrollbar: Rect,
    pub vsplit_right: Rect,
    pub right: Rect,
    /// Album art area (padding inside).
    pub art: Rect,
    /// Square image, centred in the art area.
    pub art_image: Rect,
    pub hsplit: Rect,
    pub lyrics_header: Rect,
    pub lyrics: Rect,
    /// Lyrics body minus its padding.
    pub lyrics_text: Rect,
    /// The docked playlist manager (Faz 40) and the splitter after it; empty
    /// without the dock.
    pub dock: Rect,
    pub dock_split: Rect,
}

fn design_width(w: i32, s: f32) -> i32 {
    (w as f32 / s).floor() as i32
}

/// Effective (library, right) pane widths in design units. Each keeps its own
/// range; when the window cannot fit both next to a 400 px playlist the right
/// pane gives way first (down to its minimum), then the library pane; below
/// that the playlist shrinks.
pub fn pane_widths(w: i32, st: &State) -> (i32, i32) {
    let (lib, _, right) = widths(w, st);
    (lib, right)
}

/// Effective (library, dock, right) widths in design units: as
/// [`pane_widths`], a shown dock (Faz 40) giving way first, down to its
/// minimum; the dock is 0 when it is not shown.
pub fn widths(w: i32, st: &State) -> (i32, i32, i32) {
    let docked = st.dock > 0;
    let splits = if docked { 3 } else { 2 };
    let avail = design_width(w, st.scale) - splits * m::SPLITTER - PLAYLIST_MIN;
    let mut lib = st.lib_w.clamp(LIB_MIN, LIB_MAX);
    let mut right = st.right_w.clamp(RIGHT_MIN, RIGHT_MAX);
    let mut dock = if docked {
        st.dock.clamp(m::DOCK_MIN, m::DOCK_MAX)
    } else {
        0
    };
    if docked && lib + right + dock > avail {
        dock = (avail - lib - right).max(m::DOCK_MIN);
    }
    if lib + right + dock > avail {
        right = (avail - lib - dock).max(RIGHT_MIN);
        if lib + right + dock > avail {
            lib = (avail - right - dock).max(LIB_MIN);
        }
    }
    (lib, dock, right)
}

/// Art area height in design units for a body of `body_h` physical pixels: the
/// lyrics header (and its padding) always stays visible.
fn art_height(body_h: i32, st: &State) -> i32 {
    let body = (body_h as f32 / st.scale).round() as i32;
    let max = ART_MAX.min(body - m::SPLITTER - LYRICS_HEADER_H - 2 * LYRICS_PAD.0);
    st.art_h.clamp(ART_MIN, max.max(ART_MIN))
}

pub fn compute(w: i32, h: i32, st: &State) -> Rects {
    let s = st.scale;
    let c = chrome(w, h, s, st.status_visible, st.toolbar);
    let body = c.body;
    let (lib_d, dock_d, right_d) = widths(w, st);
    let split = px(m::SPLITTER, s);

    // Library pane: search box, then the tree.
    let lib_w = px(lib_d, s).min(w);
    let library = Rect::new(0, body.y, lib_w, body.h);
    let (pt, pr, pb, pl) = SEARCH_PAD;
    let search = Rect::new(
        px(pl, s),
        body.y + px(pt, s),
        (lib_w - px(pl, s) - px(pr, s)).max(0),
        px(SEARCH_H, s),
    );
    let icon = px(SEARCH_ICON, s);
    let icon_inset = (search.h - icon) / 2;
    let search_icon = Rect::new(search.x + icon_inset, search.y + icon_inset, icon, icon);
    let edit_x = search_icon.right() + px(SEARCH_ICON_GAP, s);
    let search_edit = Rect::new(
        edit_x,
        search.y + 1,
        (search.right() - 1 - icon_inset - edit_x).max(0),
        (search.h - 2).max(0),
    );
    let tree_y = search.bottom() + px(pb, s);
    let tree = Rect::new(0, tree_y, lib_w, (body.bottom() - tree_y).max(0));
    let vsplit_left = Rect::new(library.right(), body.y, split, body.h);
    let (dock, dock_split) = if dock_d > 0 {
        let dock = Rect::new(vsplit_left.right(), body.y, px(dock_d, s), body.h);
        (dock, Rect::new(dock.right(), body.y, split, body.h))
    } else {
        (Rect::default(), Rect::default())
    };
    let pa_x = if dock_d > 0 {
        dock_split.right()
    } else {
        vsplit_left.right()
    };

    // Right pane from the right edge; the playlist takes what is left between.
    let right_w = px(right_d, s);
    let right_x = (w - right_w).max(pa_x + split);
    let vsplit_right = Rect::new(right_x - split, body.y, split, body.h);
    let playlist_area = Rect::new(pa_x, body.y, (vsplit_right.x - pa_x).max(0), body.h);
    let tabs = Rect::new(pa_x, body.y, playlist_area.w, px(m::TABS_H, s));
    let sb = px(SCROLLBAR, s);
    let header = Rect::new(
        pa_x,
        tabs.bottom(),
        (playlist_area.w - sb).max(0),
        px(m::HEADER_H, s),
    );
    let header_pad = Rect::new(
        header.right(),
        header.y,
        (playlist_area.right() - header.right()).max(0),
        header.h,
    );
    let scrollbar = Rect::new(
        header.right(),
        header.bottom(),
        (playlist_area.right() - header.right()).max(0),
        (body.bottom() - header.bottom()).max(0),
    );
    let rows = Rect::new(
        pa_x,
        header.bottom(),
        header.w,
        (body.bottom() - header.bottom()).max(0),
    );

    let right = Rect::new(right_x, body.y, (w - right_x).max(0), body.h);
    let art_h = if st.lyrics_visible {
        px(art_height(body.h, st), s)
    } else {
        right.h
    };
    let art = Rect::new(right.x, right.y, right.w, art_h);
    let img = (art.w.min(art.h) - 2 * px(ART_PAD, s)).max(0);
    let art_image = if st.lyrics_visible {
        art.center_box(img, img)
    } else {
        // Lyrics hidden: the cover stays at the top of the pane.
        let pad = (art.w - img) / 2;
        Rect::new(art.x + pad, art.y + pad, img, img)
    };
    let hsplit = Rect::new(
        right.x,
        art.bottom(),
        right.w,
        if st.lyrics_visible { split } else { 0 },
    );
    let header_h = if st.lyrics_visible {
        px(LYRICS_HEADER_H, s)
    } else {
        0
    };
    let lyrics_header = Rect::new(right.x, hsplit.bottom(), right.w, header_h);
    let lyrics = Rect::new(
        right.x,
        lyrics_header.bottom(),
        right.w,
        (body.bottom() - lyrics_header.bottom()).max(0),
    );
    let (lv, lh) = (px(LYRICS_PAD.0, s), px(LYRICS_PAD.1, s));
    let lyrics_text = if st.lyrics_visible {
        lyrics.inset(lv, lh, lv, lh)
    } else {
        lyrics
    };
    Rects {
        chrome: c,
        library,
        search,
        search_icon,
        search_edit,
        tree,
        vsplit_left,
        playlist_area,
        tabs,
        header,
        header_pad,
        rows,
        scrollbar,
        vsplit_right,
        right,
        art,
        art_image,
        hsplit,
        lyrics_header,
        lyrics,
        lyrics_text,
        dock,
        dock_split,
    }
}

/// The room a shown dock keeps beside the library and right panes: its
/// minimum and its splitter (0 without it).
fn dock_room(st: &State) -> i32 {
    if st.dock > 0 {
        m::DOCK_MIN + m::SPLITTER
    } else {
        0
    }
}

/// Dock splitter drag (Faz 40): new dock width (design units) for a mouse x
/// at the splitter's left edge; the playlist keeps PLAYLIST_MIN.
pub fn dock_from_drag(w: i32, x: i32, st: &State) -> i32 {
    let s = st.scale;
    let (lib, _, right) = widths(w, st);
    let left = px(lib, s) + px(m::SPLITTER, s);
    let design = ((x - left) as f32 / s).round() as i32;
    let max = (design_width(w, s) - 3 * m::SPLITTER - PLAYLIST_MIN - lib - right).min(m::DOCK_MAX);
    design.clamp(m::DOCK_MIN, max.max(m::DOCK_MIN))
}

/// Left splitter drag: new library width (design units) for a mouse x —
/// `libW ≤ min(400, W − 8 − rightW − 400)`.
pub fn lib_from_drag(w: i32, x: i32, st: &State) -> i32 {
    let s = st.scale;
    let (_, right) = pane_widths(w, st);
    let max =
        (design_width(w, s) - 2 * m::SPLITTER - right - PLAYLIST_MIN - dock_room(st)).min(LIB_MAX);
    let design_x = (x as f32 / s).round() as i32;
    design_x.clamp(LIB_MIN, max.max(LIB_MIN))
}

/// Right splitter drag: new right pane width (design units) for a mouse x at the
/// splitter's left edge — `rightW ≤ min(480, W − 8 − libW − 400)`.
pub fn right_from_drag(w: i32, x: i32, st: &State) -> i32 {
    let s = st.scale;
    let (lib, _) = pane_widths(w, st);
    let wd = design_width(w, s);
    let max = (wd - 2 * m::SPLITTER - lib - PLAYLIST_MIN - dock_room(st)).min(RIGHT_MAX);
    let design = wd - (x as f32 / s).round() as i32 - m::SPLITTER;
    design.clamp(RIGHT_MIN, max.max(RIGHT_MIN))
}

/// Art splitter drag: new art height (design units) for a mouse y.
pub fn art_from_drag(h: i32, y: i32, st: &State) -> i32 {
    let s = st.scale;
    let c = chrome(1, h, s, st.status_visible, st.toolbar);
    let design = ((y - c.body.y) as f32 / s).round() as i32;
    let probe = State {
        art_h: design,
        ..*st
    };
    art_height(c.body.h, &probe)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_window() {
        // 1280×800 window − 31 px caption = 1280×769 client.
        let r = compute(1280, 769, &State::default());
        assert_eq!(r.chrome.body, Rect::new(0, 50, 1280, 697));
        assert_eq!(r.library, Rect::new(0, 50, 240, 697));
        assert_eq!(r.search, Rect::new(6, 56, 228, 22));
        assert_eq!(r.search_icon, Rect::new(9, 59, 16, 16));
        assert_eq!(r.search_edit, Rect::new(29, 57, 201, 20));
        assert_eq!(r.tree, Rect::new(0, 82, 240, 665));
        assert_eq!(r.vsplit_left, Rect::new(240, 50, 4, 697));
        assert_eq!(r.playlist_area, Rect::new(244, 50, 732, 697));
        assert_eq!(r.tabs, Rect::new(244, 50, 732, 24));
        assert_eq!(r.header, Rect::new(244, 74, 720, 20));
        assert_eq!(r.header_pad, Rect::new(964, 74, 12, 20));
        assert_eq!(r.scrollbar, Rect::new(964, 94, 12, 653));
        assert_eq!(r.rows, Rect::new(244, 94, 720, 653));
        assert_eq!(r.vsplit_right, Rect::new(976, 50, 4, 697));
        assert_eq!(r.right, Rect::new(980, 50, 300, 697));
        assert_eq!(r.art, Rect::new(980, 50, 300, 300));
        // Image = min(w, h) − 12 = 288×288.
        assert_eq!(r.art_image, Rect::new(986, 56, 288, 288));
        assert_eq!(r.hsplit, Rect::new(980, 350, 300, 4));
        assert_eq!(r.lyrics_header, Rect::new(980, 354, 300, 22));
        assert_eq!(r.lyrics, Rect::new(980, 376, 300, 371));
        assert_eq!(r.lyrics_text, Rect::new(990, 384, 280, 355));
    }

    #[test]
    fn splitters_protect_each_other() {
        let st = State {
            lib_w: 400,
            right_w: 480,
            ..State::default()
        };
        // 1280: libW ≤ min(400, 1280 − 8 − 480 − 400 = 392) → the right pane gives way.
        let (lib, right) = pane_widths(1280, &st);
        assert!(lib + right + 8 + PLAYLIST_MIN <= 1280, "{lib} {right}");
        assert_eq!(lib, 400);
        assert_eq!(right, 472);
        let r = compute(1280, 769, &st);
        assert_eq!(r.playlist_area.w, PLAYLIST_MIN);
        // Drags respect the other pane.
        assert_eq!(lib_from_drag(1280, 600, &State::default()), 400);
        assert_eq!(lib_from_drag(1280, 100, &State::default()), LIB_MIN);
        let max_right = 1280 - 8 - 240 - 400;
        assert_eq!(
            right_from_drag(1280, 200, &State::default()),
            RIGHT_MAX.min(max_right)
        );
        assert_eq!(right_from_drag(1280, 1200, &State::default()), RIGHT_MIN);
        // Splitter's left edge at x → right pane = W − x − 4.
        assert_eq!(right_from_drag(1280, 976, &State::default()), 300);
    }

    #[test]
    fn minimum_window() {
        // 800×500 → 800×469 client: both side panes at their minimum.
        let r = compute(800, 469, &State::default());
        assert_eq!(r.chrome.body, Rect::new(0, 50, 800, 397));
        assert_eq!(r.library.w, LIB_MIN);
        assert_eq!(r.right.w, RIGHT_MIN);
        assert_eq!(r.playlist_area, Rect::new(184, 50, 392, 397));
        assert_eq!(r.right, Rect::new(580, 50, 220, 397));
        // Art stays 300 high; the image follows the narrower width.
        assert_eq!(r.art.h, 300);
        assert_eq!(r.art_image.w, 208);
        assert!(r.lyrics.h >= 2 * LYRICS_PAD.0);
    }

    #[test]
    fn art_limits() {
        let st = State {
            art_h: 1000,
            ..State::default()
        };
        assert_eq!(compute(1280, 769, &st).art.h, ART_MAX);
        let st = State {
            art_h: 10,
            ..State::default()
        };
        assert_eq!(compute(1280, 769, &st).art.h, ART_MIN);
        // Short window: the lyrics header stays visible.
        let r = compute(1280, 469, &State::default());
        assert!(r.lyrics_header.bottom() <= r.chrome.body.bottom());
        assert_eq!(art_from_drag(769, 50 + 250, &State::default()), 250);
        assert_eq!(art_from_drag(769, 60, &State::default()), ART_MIN);
    }

    #[test]
    fn scaled_layout_keeps_proportions() {
        let st = State {
            scale: 1.5,
            ..State::default()
        };
        let r = compute(1920, 1154, &st);
        assert_eq!(r.library.w, 360);
        assert_eq!(r.right.w, 450);
        assert_eq!(r.search.h, 33);
        assert_eq!(r.scrollbar.w, 18);
        assert_eq!(r.art_image.w, 450 - 18);
        assert_eq!(r.tabs.h, 36);
    }

    #[test]
    fn the_dock_sits_between_the_library_and_the_playlist() {
        // Without it (the golden images' layout) nothing moves.
        let plain = compute(1280, 769, &State::default());
        assert!(plain.dock.is_empty() && plain.dock_split.is_empty());
        assert_eq!(plain.playlist_area, Rect::new(244, 50, 732, 697));
        let st = State {
            dock: m::DOCK_DEFAULT,
            ..State::default()
        };
        let r = compute(1280, 769, &st);
        assert_eq!(r.library, plain.library);
        assert_eq!(r.dock, Rect::new(244, 50, 220, 697));
        assert_eq!(r.dock_split, Rect::new(464, 50, 4, 697));
        assert_eq!(r.playlist_area, Rect::new(468, 50, 508, 697));
        assert_eq!(r.right, plain.right);
        assert_eq!(r.tabs.x, 468);
        // Narrow: the dock gives way first, then the right pane, then the library.
        assert_eq!(widths(800, &st), (180, m::DOCK_MIN, RIGHT_MIN));
        assert_eq!(widths(1150, &st), (240, 1150 - 12 - 400 - 240 - 300, 300));
        // The splitters.
        assert_eq!(dock_from_drag(1280, 244 + 300, &st), 300);
        assert_eq!(dock_from_drag(1280, 5000, &st), 1280 - 12 - 400 - 240 - 300);
        assert_eq!(dock_from_drag(1280, 0, &st), m::DOCK_MIN);
        assert_eq!(lib_from_drag(1280, 5000, &st), LIB_MAX);
        // 1000 px: the right pane is down to its minimum.
        assert_eq!(
            lib_from_drag(1000, 5000, &st),
            1000 - 8 - RIGHT_MIN - 400 - 164
        );
    }
}

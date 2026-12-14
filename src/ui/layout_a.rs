//! Layout A — Classic (§7.4). Pure function of the client size and splitter state.
//!
//! View › Playlist manager (Faz 40) docks the manager between the side panel
//! and the playlist, framed like the playlist, a splitter after it; without it
//! every rectangle is as before.

use super::layout::{chrome, m, Chrome};
use crate::geom::{px, Rect};

pub const SIDE_DEFAULT: i32 = 260;
pub const SIDE_MIN: i32 = 200;
pub const SIDE_MAX: i32 = 400;
pub const ART_DEFAULT: i32 = 256;
pub const ART_MIN: i32 = 96;
pub const ART_MAX: i32 = 480;
pub const PROPS_MIN: i32 = 120;
pub const PLAYLIST_MIN: i32 = 400;
pub const PAD: i32 = 4;
pub const SCROLLBAR: i32 = 17;
pub const ROW_H: i32 = 19;
pub const GROUP_H: i32 = 22;

/// Splitter positions in 96-DPI units (persisted in the config).
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct State {
    pub side_w: i32,
    pub art_h: i32,
    pub status_visible: bool,
    /// Toolbar content height at 96 DPI; 0 while it is hidden (Faz 41).
    pub toolbar: i32,
    pub scale: f32,
    /// The docked playlist manager's width (Faz 40); 0: not shown.
    pub dock: i32,
}

impl Default for State {
    fn default() -> State {
        State {
            side_w: SIDE_DEFAULT,
            art_h: ART_DEFAULT,
            status_visible: true,
            toolbar: crate::ui::layout::m::TOOLBAR_CONTENT_H,
            scale: 1.0,
            dock: 0,
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Rects {
    pub chrome: Chrome,
    pub side: Rect,
    /// Album art frame (1 px border inside).
    pub art: Rect,
    /// Square image area inside the frame.
    pub art_image: Rect,
    pub hsplit: Rect,
    pub props: Rect,
    pub vsplit: Rect,
    pub playlist_area: Rect,
    pub tabs: Rect,
    /// Playlist frame (left/right/bottom border, no top border).
    pub list_frame: Rect,
    pub header: Rect,
    pub rows: Rect,
    pub scrollbar: Rect,
    /// The docked playlist manager's frame (1 px border inside; Faz 40), and
    /// the splitter after it; empty without the dock.
    pub dock: Rect,
    pub dock_split: Rect,
}

/// Effective side panel width (design units) for a client width.
pub fn side_width(w: i32, st: &State) -> i32 {
    widths(w, st).0
}

/// Effective (side panel, dock) widths in design units: the playlist keeps at
/// least PLAYLIST_MIN; the dock gives way first (down to its minimum), then the
/// side panel (down to SIDE_MIN). The dock is 0 when it is not shown.
pub fn widths(w: i32, st: &State) -> (i32, i32) {
    let s = st.scale;
    let want = st.side_w.clamp(SIDE_MIN, SIDE_MAX);
    let design = (w as f32 / s).floor() as i32;
    if st.dock <= 0 {
        let avail = design - m::SPLITTER - PLAYLIST_MIN;
        return (want.min(avail).max(SIDE_MIN), 0);
    }
    let avail = design - 2 * m::SPLITTER - PLAYLIST_MIN;
    let dock = st
        .dock
        .clamp(m::DOCK_MIN, m::DOCK_MAX)
        .min(avail - want)
        .max(m::DOCK_MIN);
    (want.min(avail - dock).max(SIDE_MIN), dock)
}

pub fn compute(w: i32, h: i32, st: &State) -> Rects {
    let s = st.scale;
    let c = chrome(w, h, s, st.status_visible, st.toolbar);
    let body = c.body;
    let pad = px(PAD, s);
    let (side_d, dock_d) = widths(w, st);
    let side_w = px(side_d, s);
    let side = Rect::new(0, body.y, side_w, body.h);

    let art_frame_w = side_w - pad;
    let body_design = (body.h as f32 / s).round() as i32;
    let art_design = st
        .art_h
        .clamp(ART_MIN, ART_MAX)
        .min(body_design - 128)
        .max(1);
    let art_h = px(art_design, s);
    let art = Rect::new(pad, body.y + pad, art_frame_w, art_h);
    let inner = art.inset_all(1);
    let img = inner.w.min(inner.h).max(0);
    let art_image = inner.center_box(img, img);
    let split = px(m::SPLITTER, s);
    let hsplit = Rect::new(pad, art.bottom(), art_frame_w, split);
    let props_y = hsplit.bottom();
    let props = Rect::new(
        pad,
        props_y,
        art_frame_w,
        (body.bottom() - pad - props_y).max(0),
    );
    let vsplit = Rect::new(side.right(), body.y, split, body.h);
    let (dock, dock_split) = if dock_d > 0 {
        let dock = Rect::new(
            vsplit.right(),
            body.y + pad,
            px(dock_d, s),
            (body.h - 2 * pad).max(0),
        );
        (dock, Rect::new(dock.right(), body.y, split, body.h))
    } else {
        (Rect::default(), Rect::default())
    };
    let pa_x = if dock_d > 0 {
        dock_split.right()
    } else {
        vsplit.right()
    };
    let playlist_area = Rect::new(pa_x, body.y, (w - pa_x).max(0), body.h);
    let content = playlist_area.inset(pad, pad, pad, 0);
    let tabs = Rect::new(content.x, content.y, content.w, px(m::TABS_H, s));
    let list_frame = Rect::new(
        content.x,
        tabs.bottom(),
        content.w,
        (content.bottom() - tabs.bottom()).max(0),
    );
    let inner = Rect::new(
        list_frame.x + 1,
        list_frame.y,
        (list_frame.w - 2).max(0),
        (list_frame.h - 1).max(0),
    );
    let sb = px(SCROLLBAR, s);
    let header = Rect::new(inner.x, inner.y, (inner.w - sb).max(0), px(m::HEADER_H, s));
    let scrollbar = Rect::new(inner.right() - sb, inner.y, sb, inner.h);
    let rows = Rect::new(
        inner.x,
        header.bottom(),
        header.w,
        (inner.bottom() - header.bottom()).max(0),
    );
    Rects {
        chrome: c,
        side,
        art,
        art_image,
        hsplit,
        props,
        vsplit,
        playlist_area,
        tabs,
        list_frame,
        header,
        rows,
        scrollbar,
        dock,
        dock_split,
    }
}

/// Splitter drag: new side width (design units) for a mouse x.
pub fn side_from_drag(w: i32, x: i32, st: &State) -> i32 {
    let s = st.scale;
    let design_x = (x as f32 / s).round() as i32;
    // A shown dock keeps at least its minimum and its splitter.
    let dock = if st.dock > 0 {
        m::DOCK_MIN + m::SPLITTER
    } else {
        0
    };
    let max = (((w as f32 / s).floor() as i32) - m::SPLITTER - PLAYLIST_MIN - dock).min(SIDE_MAX);
    design_x.clamp(SIDE_MIN, max.max(SIDE_MIN))
}

/// Dock splitter drag (Faz 40): new dock width (design units) for a mouse x
/// at the splitter's left edge; the playlist keeps PLAYLIST_MIN.
pub fn dock_from_drag(w: i32, x: i32, st: &State) -> i32 {
    let s = st.scale;
    let (side, _) = widths(w, st);
    let left = px(side, s) + px(m::SPLITTER, s);
    let design = ((x - left) as f32 / s).round() as i32;
    let max =
        (((w as f32 / s).floor() as i32) - 2 * m::SPLITTER - PLAYLIST_MIN - side).min(m::DOCK_MAX);
    design.clamp(m::DOCK_MIN, max.max(m::DOCK_MIN))
}

/// Splitter drag: new art height (design units) for a mouse y.
pub fn art_from_drag(h: i32, y: i32, st: &State) -> i32 {
    let r = compute(1, h, st);
    let s = st.scale;
    let top = r.art.y;
    let body_design = (r.chrome.body.h as f32 / s).round() as i32;
    let design = ((y - top) as f32 / s).round() as i32;
    let max = ART_MAX
        .min(body_design - 128)
        .min(body_design - PAD - m::SPLITTER - PROPS_MIN - PAD);
    design.clamp(ART_MIN, max.max(ART_MIN))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_dock_keeps_the_classic_rects() {
        // The rectangles the golden images were drawn with (1280×769, 800×469).
        for (w, h) in [(1280, 769), (800, 469)] {
            let r = compute(w, h, &State::default());
            assert!(r.dock.is_empty() && r.dock_split.is_empty());
            assert_eq!(r.playlist_area.x, r.vsplit.right());
        }
        let r = compute(1280, 769, &State::default());
        assert_eq!(r.side, Rect::new(0, 50, 260, 697));
        assert_eq!(r.playlist_area, Rect::new(264, 50, 1016, 697));
    }

    #[test]
    fn the_dock_sits_between_the_side_panel_and_the_playlist() {
        let st = State {
            dock: m::DOCK_DEFAULT,
            ..State::default()
        };
        let r = compute(1280, 769, &st);
        assert_eq!(r.side, Rect::new(0, 50, 260, 697));
        assert_eq!(r.dock, Rect::new(264, 54, 220, 689));
        assert_eq!(r.dock_split, Rect::new(484, 50, 4, 697));
        assert_eq!(r.playlist_area, Rect::new(488, 50, 792, 697));
        // Narrow: the dock gives way first, then the side panel.
        assert_eq!(widths(1000, &st), (260, 220));
        assert_eq!(widths(850, &st), (260, 850 - 8 - 400 - 260));
        let r = compute(800, 469, &st);
        assert_eq!(widths(800, &st), (800 - 8 - 400 - m::DOCK_MIN, m::DOCK_MIN));
        assert_eq!(r.dock.w, m::DOCK_MIN);
        assert_eq!(widths(700, &st), (SIDE_MIN, m::DOCK_MIN));
        // At 1.5× the design widths scale.
        let st15 = State { scale: 1.5, ..st };
        let r = compute(1920, 1150, &st15);
        assert_eq!(r.dock.w, px(m::DOCK_DEFAULT, 1.5));
        assert_eq!(r.playlist_area.x, r.dock_split.right());
    }

    #[test]
    fn dragging_the_dock_splitter() {
        let st = State {
            dock: m::DOCK_DEFAULT,
            ..State::default()
        };
        // The splitter's left edge is the dock's right edge: 264 + width.
        assert_eq!(dock_from_drag(1280, 264 + 300, &st), 300);
        assert_eq!(dock_from_drag(1280, 0, &st), m::DOCK_MIN);
        assert_eq!(dock_from_drag(1280, 5000, &st), m::DOCK_MAX);
        // The playlist keeps 400: 1000 − 8 − 400 − 260 = 332 at most.
        assert_eq!(dock_from_drag(1000, 5000, &st), 332);
        // The side splitter leaves the dock its minimum.
        assert_eq!(
            side_from_drag(800, 5000, &st),
            SIDE_MIN.max(800 - 4 - 400 - 164)
        );
    }
}

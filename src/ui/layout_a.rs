//! Layout A — Classic (§7.4). Pure function of the client size and splitter state.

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
}

impl Default for State {
    fn default() -> State {
        State {
            side_w: SIDE_DEFAULT,
            art_h: ART_DEFAULT,
            status_visible: true,
            toolbar: crate::ui::layout::m::TOOLBAR_CONTENT_H,
            scale: 1.0,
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
}

/// Effective side panel width (design units) for a client width.
pub fn side_width(w: i32, st: &State) -> i32 {
    let s = st.scale;
    let want = st.side_w.clamp(SIDE_MIN, SIDE_MAX);
    // The playlist keeps at least PLAYLIST_MIN; the side panel gives way down to SIDE_MIN.
    let avail = ((w as f32 / s).floor() as i32) - m::SPLITTER - PLAYLIST_MIN;
    want.min(avail).max(SIDE_MIN)
}

pub fn compute(w: i32, h: i32, st: &State) -> Rects {
    let s = st.scale;
    let c = chrome(w, h, s, st.status_visible, st.toolbar);
    let body = c.body;
    let pad = px(PAD, s);
    let side_w = px(side_width(w, st), s);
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
    let pa_x = vsplit.right();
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
    }
}

/// Splitter drag: new side width (design units) for a mouse x.
pub fn side_from_drag(w: i32, x: i32, st: &State) -> i32 {
    let s = st.scale;
    let design_x = (x as f32 / s).round() as i32;
    let max = (((w as f32 / s).floor() as i32) - m::SPLITTER - PLAYLIST_MIN).min(SIDE_MAX);
    design_x.clamp(SIDE_MIN, max.max(SIDE_MIN))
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

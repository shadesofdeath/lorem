//! Complete geometry of the main window for the current state: the pure layout
//! (`layout_a` / `layout_b`) plus text-measured parts (menu bar, tabs, status).

use super::layout::{self, Chrome, StatusLayout, ToolbarLayout};
use super::layout_a;
use super::layout_b;
use super::state::{LayoutKind, UiState};
use super::widgets::{menubar, tabs};
use crate::app::model::Model;
use crate::geom::Rect;

/// Text measuring callback: (text, weight) → width in pixels.
pub type Measure<'a> = &'a dyn Fn(&str, u16) -> f32;

#[derive(Clone, Debug, Default)]
pub struct Frame {
    pub w: i32,
    pub h: i32,
    pub chrome: Chrome,
    pub menu_items: Vec<Rect>,
    pub toolbar: ToolbarLayout,
    pub status: Option<StatusLayout>,
    pub tab_strip: Rect,
    pub tabs: Vec<Rect>,
    pub list_frame: Rect,
    pub header: Rect,
    pub rows: Rect,
    pub scrollbar: Rect,
    pub a: Option<layout_a::Rects>,
    pub b: Option<layout_b::Rects>,
}

pub fn tab_labels(m: &Model) -> Vec<String> {
    m.playlists.iter().map(|p| p.label()).collect()
}

pub fn compute(m: &Model, u: &UiState, w: i32, h: i32, measure: Measure) -> Frame {
    let s = u.scale;
    let labels: Vec<&str> = menubar::MENUS.iter().map(|(l, _)| *l).collect();
    let mut f = Frame {
        w,
        h,
        ..Default::default()
    };
    match u.layout {
        LayoutKind::Classic => {
            let r = layout_a::compute(w, h, &u.a_state());
            f.chrome = r.chrome;
            f.tab_strip = r.tabs;
            f.list_frame = r.list_frame;
            f.header = r.header;
            f.rows = r.rows;
            f.scrollbar = r.scrollbar;
            f.tabs = tabs::tab_rects(
                tabs::TabStyle::A,
                r.tabs,
                s,
                &tab_labels(m),
                m.active,
                &|t| measure(t, 400),
            );
            f.a = Some(r);
        }
        LayoutKind::Advanced => {
            let r = layout_b::compute(w, h, &u.b_state());
            f.chrome = r.chrome;
            f.tab_strip = r.tabs;
            f.list_frame = r.playlist_area;
            f.header = r.header;
            f.rows = r.rows;
            f.scrollbar = r.scrollbar;
            f.tabs = tabs::tab_rects(
                tabs::TabStyle::B,
                r.tabs,
                s,
                &tab_labels(m),
                m.active,
                &|t| measure(t, 400),
            );
            f.b = Some(r);
        }
    }
    f.menu_items = menubar::item_rects(f.chrome.menubar, s, &labels, &|t| measure(t, 400));
    let tb = f.chrome.toolbar;
    f.toolbar = layout::toolbar(Rect::new(tb.x, tb.y, tb.w, tb.h - 1), s);
    if let Some(sr) = f.chrome.status {
        let right = right_status_text(m, u);
        let rw = measure(&right, 400).ceil() as i32;
        f.status = Some(layout::status(sr, s, rw));
    }
    f
}

pub fn right_status_text(m: &Model, u: &UiState) -> String {
    match &u.update_notice {
        Some(n) => n.clone(),
        None => super::fmt::status_right(m),
    }
}

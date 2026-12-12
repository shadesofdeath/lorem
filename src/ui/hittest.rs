//! Hit testing of the main window (same geometry as painting).

use super::frame::Frame;
use super::hit::Hit;
use super::state::UiState;
use super::widgets::listview;
use crate::app::model::Model;
use crate::geom::{px, Rect};
use crate::playlist::groups::RowAt;

pub fn hit_test(m: &Model, u: &UiState, f: &Frame, x: i32, y: i32) -> Hit {
    let s = u.scale;
    if f.chrome.menubar.contains(x, y) {
        return f
            .menu_items
            .iter()
            .position(|r| r.contains(x, y))
            .map(Hit::MenuBar)
            .unwrap_or(Hit::None);
    }
    if f.chrome.toolbar.contains(x, y) {
        let tb = &f.toolbar;
        if let Some(i) = tb.buttons.iter().position(|r| r.contains(x, y)) {
            return Hit::Button(i);
        }
        if tb.combo.contains(x, y) {
            return Hit::Combo;
        }
        if tb.seek.contains(x, y) {
            return Hit::Seek;
        }
        if tb.volume_icon.contains(x, y) {
            return Hit::VolumeIcon;
        }
        if tb.volume.contains(x, y) {
            return Hit::Volume;
        }
        return Hit::None;
    }
    if let (Some(sr), Some(sl)) = (f.chrome.status, &f.status) {
        if sr.contains(x, y) {
            if !u.maximized && sl.grip.contains(x, y) {
                return Hit::Grip;
            }
            if sl.right.contains(x, y) {
                return Hit::StatusRight;
            }
            return Hit::StatusLeft;
        }
    }
    if let Some(a) = &f.a {
        let tol = px(2, s);
        let vs = Rect::new(
            a.vsplit.x - tol,
            a.vsplit.y,
            a.vsplit.w + 2 * tol,
            a.vsplit.h,
        );
        if vs.contains(x, y) {
            return Hit::VSplit;
        }
        let hs = Rect::new(
            a.hsplit.x,
            a.hsplit.y - tol,
            a.hsplit.w,
            a.hsplit.h + 2 * tol,
        );
        if hs.contains(x, y) {
            return Hit::HSplit;
        }
        if a.art.contains(x, y) {
            return Hit::Art;
        }
        if a.props.contains(x, y) {
            return Hit::Props;
        }
    }
    if f.tab_strip.contains(x, y) {
        // The active tab is drawn on top, so test it first.
        if let Some(r) = f.tabs.get(m.active) {
            if r.contains(x, y) {
                return Hit::Tab(m.active);
            }
        }
        return f
            .tabs
            .iter()
            .position(|r| r.contains(x, y))
            .map(Hit::Tab)
            .unwrap_or(Hit::TabStrip);
    }
    if f.scrollbar.contains(x, y) {
        let thumb = scroll_thumb(m, u, f);
        return match thumb {
            Some(t) if t.contains(x, y) => Hit::ScrollThumb,
            _ => Hit::ScrollTrack,
        };
    }
    if f.header.contains(x, y) {
        let cols = listview::layout_columns(f.header, &listview::columns_a(), s);
        let tol = px(3, s);
        for (i, (_, r)) in cols.iter().enumerate() {
            if (x - r.right()).abs() <= tol && i > 0 {
                return Hit::HeaderDivider(i);
            }
        }
        return cols
            .iter()
            .position(|(_, r)| r.contains(x, y))
            .map(Hit::HeaderCell)
            .unwrap_or(Hit::None);
    }
    if f.rows.contains(x, y) {
        let Some(p) = m.active_playlist() else {
            return Hit::ListEmpty;
        };
        let Some(cache) = u.lists.get(m.active) else {
            return Hit::ListEmpty;
        };
        let cy = (y - f.rows.y) as i64 + p.scroll_y.max(0);
        if cy < 0 {
            return Hit::ListEmpty;
        }
        return match cache.groups.at(cy as u64) {
            Some(RowAt::Item(i)) => Hit::Row(i),
            Some(RowAt::Header(g)) => Hit::GroupHeader(g),
            None => Hit::ListEmpty,
        };
    }
    Hit::None
}

pub fn scroll_thumb(m: &Model, u: &UiState, f: &Frame) -> Option<Rect> {
    let p = m.active_playlist()?;
    let cache = u.lists.get(m.active)?;
    listview::thumb_rect(
        f.scrollbar,
        cache.groups.total_height(),
        f.rows.h,
        p.scroll_y,
        false,
        u.scale,
    )
}

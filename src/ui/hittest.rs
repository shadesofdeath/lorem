//! Hit testing of the main window (same geometry as painting).

use super::frame::{Frame, LibraryRects, LyricsRects};
use super::hit::Hit;
use super::state::UiState;
use super::widgets::albumgrid::{self, Place};
use super::widgets::{facets, listview, plman, tree};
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
            if u.update_notice.is_some() && sl.notice.contains(x, y) {
                return Hit::UpdateNotice;
            }
            if sl.right.contains(x, y) {
                return Hit::StatusRight;
            }
            return Hit::StatusLeft;
        }
    }
    if let Some(ds) = f.dock_split() {
        // The splitter after the docked playlist manager (Faz 40).
        let tol = px(2, s);
        if Rect::new(ds.x - tol, ds.y, ds.w + 2 * tol, ds.h).contains(x, y) {
            return Hit::DockSplit;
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
    if let Some(b) = &f.b {
        let tol = px(2, s);
        let near_v = |r: Rect| Rect::new(r.x - tol, r.y, r.w + 2 * tol, r.h).contains(x, y);
        if near_v(b.vsplit_left) {
            return Hit::VSplit;
        }
        if near_v(b.vsplit_right) {
            return Hit::RightSplit;
        }
        let hs = b.hsplit;
        if hs.h > 0 && Rect::new(hs.x, hs.y - tol, hs.w, hs.h + 2 * tol).contains(x, y) {
            return Hit::HSplit;
        }
        if let Some(h) = library_hit(u, &LibraryRects::of_b(b), x, y) {
            return h;
        }
        if b.art.contains(x, y) {
            return Hit::Art;
        }
        if let Some(h) = lyrics_hit(u, &LyricsRects::of_b(b), x, y) {
            return h;
        }
    }
    if f.c.is_none() {
        if let Some(h) = f.manager().and_then(|r| manager_hit(u, r, x, y)) {
            return h;
        }
    }
    if let Some(c) = &f.c {
        let tol = px(2, s);
        let near_v =
            |r: Rect| r.w > 0 && Rect::new(r.x - tol, r.y, r.w + 2 * tol, r.h).contains(x, y);
        let near_h =
            |r: Rect| r.h > 0 && Rect::new(r.x, r.y - tol, r.w, r.h + 2 * tol).contains(x, y);
        if near_v(c.vsplit_left) {
            return Hit::VSplit;
        }
        if near_v(c.vsplit_right) {
            return Hit::RightSplit;
        }
        if near_h(c.hsplit_left) {
            return Hit::HSplit;
        }
        if near_h(c.hsplit_right) {
            return Hit::HSplitRight;
        }
        if c.library.w > 0 {
            if let Some(h) = library_hit(u, &LibraryRects::of_c(c), x, y) {
                return h;
            }
        }
        if c.art.contains(x, y) {
            return Hit::Art;
        }
        if c.props.contains(x, y) {
            return Hit::Props;
        }
        if let Some(h) = lyrics_hit(u, &LyricsRects::of_c(c), x, y) {
            return h;
        }
        if let Some(h) = filter_hit(u, c.filter, x, y) {
            return h;
        }
        if let Some(h) = grid_hit(u, c.album_grid, Place::Panel, x, y) {
            return h;
        }
        if let Some(h) = manager_hit(u, c.playlist_manager, x, y) {
            return h;
        }
        if let Some(k) = crate::ui::vis::VisKind::ALL
            .into_iter()
            .find(|k| k.rect(c).contains(x, y))
        {
            return Hit::Vis(k);
        }
    }
    if let Some(g) = f.grid {
        // View › Album grid covers the playlist (and layout A's frame round it).
        if let Some(h) = grid_hit(u, g, Place::Center, x, y) {
            return h;
        }
        if f.a.is_some() && g.inset_all(-1).contains(x, y) {
            return Hit::None;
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
        let cols = listview::layout_columns(f.header, u.columns(), s);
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

/// The search box, a tree row (or its arrow) or the empty library pane.
fn library_hit(u: &UiState, l: &LibraryRects, x: i32, y: i32) -> Option<Hit> {
    let s = u.scale;
    if l.search.contains(x, y) {
        return Some(Hit::Search);
    }
    if l.tree.contains(x, y) {
        return Some(match tree::row_at(l.tree, &u.tree, u.tree_scroll, y, s) {
            Some(i) => {
                let level = u.tree.row(i).map(|r| r.level).unwrap_or(0);
                let has_arrow = u
                    .tree
                    .row(i)
                    .is_some_and(|r| r.arrow != crate::library::tree::Arrow::None);
                if has_arrow && tree::on_arrow(l.tree, level, x, s) {
                    Hit::TreeArrow(i)
                } else {
                    Hit::Tree(i)
                }
            }
            None => Hit::TreeEmpty,
        });
    }
    l.area.contains(x, y).then_some(Hit::TreeEmpty)
}

/// A filter panel header, row, scrollbar part or the space below a list.
fn filter_hit(u: &UiState, area: Rect, x: i32, y: i32) -> Option<Hit> {
    if !area.contains(x, y) {
        return None;
    }
    let s = u.scale;
    if facets::search_box(area, s).frame.contains(x, y) {
        return Some(Hit::FilterSearch);
    }
    let rects = facets::layout(area, &u.filter, s);
    for (i, (r, list)) in rects.iter().zip(&u.filter.lists).enumerate() {
        if r.header.contains(x, y) {
            return Some(Hit::FilterHeader(i));
        }
        if r.scrollbar.contains(x, y) {
            return Some(match facets::thumb(r, list, s) {
                Some(t) if y >= t.y && y < t.bottom() => Hit::FilterThumb(i),
                _ => Hit::FilterTrack(i),
            });
        }
        if r.rows.contains(x, y) {
            return Some(match facets::row_at(r, list, y, s) {
                Some(row) => Hit::FilterRow(i, row),
                None => Hit::FilterEmpty(i),
            });
        }
    }
    Some(Hit::FilterEmpty(u.filter.focus))
}

/// The part of the playlist manager in `area` under the pointer (Faz 40).
fn manager_hit(u: &UiState, area: Rect, x: i32, y: i32) -> Option<Hit> {
    if area.is_empty() || !area.contains(x, y) {
        return None;
    }
    let r = plman::layout(area, u.plman.order.len(), u.scale);
    plman::part_at(&r, &u.plman, x, y, u.scale).map(Hit::Manager)
}

/// The part of the album grid at `place` (in `area`) under the pointer.
fn grid_hit(u: &UiState, area: Rect, place: Place, x: i32, y: i32) -> Option<Hit> {
    if area.is_empty() || !area.contains(x, y) {
        return None;
    }
    let r = albumgrid::layout(area, u.grid.size, u.scale);
    albumgrid::part_at(&r, &u.grid, place, x, y, u.scale).map(|p| Hit::Grid(place, p))
}

/// A lyrics line, or the lyrics panel.
fn lyrics_hit(u: &UiState, l: &LyricsRects, x: i32, y: i32) -> Option<Hit> {
    if l.text.contains(x, y) {
        if let Some(i) = u.lyrics.line_at(y - l.text.y, u.scale) {
            return Some(Hit::LyricsLine(i));
        }
    }
    (l.header.contains(x, y) || l.body.contains(x, y)).then_some(Hit::Lyrics)
}

pub fn scroll_thumb(m: &Model, u: &UiState, f: &Frame) -> Option<Rect> {
    let p = m.active_playlist()?;
    let cache = u.lists.get(m.active)?;
    listview::thumb_rect(
        f.scrollbar,
        cache.groups.total_height(),
        f.rows.h,
        p.scroll_y,
        u.layout.flat(),
        u.scale,
    )
}

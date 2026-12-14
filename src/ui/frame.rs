//! Complete geometry of the main window for the current state: the pure layout
//! (`layout_a` / `layout_b`) plus text-measured parts (menu bar, tabs, status).

use super::layout::{self, Chrome, StatusLayout, ToolbarLayout};
use super::layout_a;
use super::layout_b;
use super::layout_c;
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
    pub c: Option<layout_c::Rects>,
    /// View › Album grid (Faz 35): the grid's area in place of the playlist
    /// (tabs and list); layout A draws a 1 px frame just outside it.
    pub grid: Option<Rect>,
    /// The right part of the status bar as measured for [`Frame::status`].
    pub right_status: RightStatus,
}

/// The library panel: search box frame, magnifier, EDIT area and tree.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct LibraryRects {
    pub area: Rect,
    pub search: Rect,
    pub search_icon: Rect,
    pub search_edit: Rect,
    pub tree: Rect,
}

impl LibraryRects {
    pub fn of_b(b: &layout_b::Rects) -> LibraryRects {
        LibraryRects {
            area: b.library,
            search: b.search,
            search_icon: b.search_icon,
            search_edit: b.search_edit,
            tree: b.tree,
        }
    }

    pub fn of_c(c: &layout_c::Rects) -> LibraryRects {
        LibraryRects {
            area: c.library,
            search: c.search,
            search_icon: c.search_icon,
            search_edit: c.search_edit,
            tree: c.tree,
        }
    }
}

/// The lyrics panel: header (title and source), body and the padded text area.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct LyricsRects {
    pub header: Rect,
    pub body: Rect,
    pub text: Rect,
}

impl LyricsRects {
    pub fn of_b(b: &layout_b::Rects) -> LyricsRects {
        LyricsRects {
            header: b.lyrics_header,
            body: b.lyrics,
            text: b.lyrics_text,
        }
    }

    pub fn of_c(c: &layout_c::Rects) -> LyricsRects {
        LyricsRects {
            header: c.lyrics_header,
            body: c.lyrics,
            text: c.lyrics_text,
        }
    }
}

impl Frame {
    /// The library panel (layout B, or a custom layout showing it).
    pub fn library(&self) -> Option<LibraryRects> {
        if let Some(b) = &self.b {
            return Some(LibraryRects::of_b(b));
        }
        let c = self.c.as_ref().filter(|c| c.library.w > 0)?;
        Some(LibraryRects::of_c(c))
    }

    /// The library tree area.
    pub fn tree(&self) -> Option<Rect> {
        self.library().map(|l| l.tree)
    }

    /// The framed search box over the tree.
    pub fn search(&self) -> Option<Rect> {
        self.library().map(|l| l.search)
    }

    /// The album art panel and its square image area.
    pub fn art(&self) -> Option<(Rect, Rect)> {
        if let Some(a) = &self.a {
            return Some((a.art, a.art_image));
        }
        if let Some(b) = &self.b {
            return Some((b.art, b.art_image));
        }
        let c = self.c.as_ref().filter(|c| c.art.w > 0)?;
        Some((c.art, c.art_image))
    }

    /// The Properties panel (layout A, or a custom layout showing it).
    pub fn props(&self) -> Option<Rect> {
        if let Some(a) = &self.a {
            return Some(a.props);
        }
        self.c.as_ref().map(|c| c.props).filter(|r| r.w > 0)
    }

    /// The lyrics panel while it is shown (layout B, or a custom layout).
    pub fn lyrics(&self) -> Option<LyricsRects> {
        if let Some(b) = &self.b {
            return (b.lyrics_header.h > 0).then(|| LyricsRects::of_b(b));
        }
        let c = self.c.as_ref().filter(|c| c.lyrics_header.h > 0)?;
        Some(LyricsRects::of_c(c))
    }

    /// The custom layout's filter panel while it is shown (Faz 32b).
    pub fn filter(&self) -> Option<Rect> {
        self.c.as_ref().map(|c| c.filter).filter(|r| !r.is_empty())
    }

    /// The custom layout's album grid panel while it is shown (Faz 35).
    pub fn album_grid(&self) -> Option<Rect> {
        self.c
            .as_ref()
            .map(|c| c.album_grid)
            .filter(|r| !r.is_empty())
    }

    /// The area of the album grid at `place` while it shows (Faz 35).
    pub fn grid_area(&self, place: super::widgets::albumgrid::Place) -> Option<Rect> {
        use super::widgets::albumgrid::Place;
        match place {
            Place::Panel => self.album_grid(),
            Place::Center => self.grid.filter(|r| !r.is_empty()),
        }
    }

    /// The playlist manager's area while it shows (Faz 40): docked in layout
    /// A (inside its 1 px frame) or B, or the custom layout's panel.
    pub fn manager(&self) -> Option<Rect> {
        let r = if let Some(a) = &self.a {
            a.dock.inset_all(1)
        } else if let Some(b) = &self.b {
            b.dock
        } else {
            self.c.as_ref()?.playlist_manager
        };
        Some(r).filter(|r| !r.is_empty())
    }

    /// The splitter after the docked playlist manager (layouts A and B).
    pub fn dock_split(&self) -> Option<Rect> {
        let r = if let Some(a) = &self.a {
            a.dock_split
        } else {
            self.b.as_ref()?.dock_split
        };
        Some(r).filter(|r| !r.is_empty())
    }

    /// The flat playlist pane of layout B and the custom layout.
    pub fn playlist_pane(&self) -> Option<Rect> {
        self.b
            .as_ref()
            .map(|b| b.playlist_area)
            .or_else(|| self.c.as_ref().map(|c| c.playlist_area))
    }

    /// The panes beside the playlist that show the selection and the cover:
    /// layout A's side panel, layout B's right pane, the custom columns.
    pub fn side_areas(&self) -> Vec<Rect> {
        let mut out = Vec::new();
        if let Some(a) = &self.a {
            out.push(a.side);
        }
        if let Some(b) = &self.b {
            out.push(b.right);
        }
        if let Some(c) = &self.c {
            out.extend([c.left, c.right].into_iter().filter(|r| !r.is_empty()));
        }
        out
    }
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
        LayoutKind::Custom => {
            let r = layout_c::compute(w, h, &u.c_state());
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
            f.c = Some(r);
        }
    }
    if u.grid.center {
        // The grid takes the playlist's place: tabs, header, rows, scrollbar.
        f.grid = Some(match (&f.a, &f.b, &f.c) {
            (Some(a), _, _) => {
                let lf = a.list_frame;
                Rect::new(lf.x, a.tabs.y, lf.w, (lf.bottom() - a.tabs.y).max(0)).inset_all(1)
            }
            (_, Some(b), _) => b.playlist_area,
            (_, _, Some(c)) => c.playlist_area,
            _ => Rect::default(),
        });
    }
    f.menu_items = menubar::item_rects(f.chrome.menubar, s, &labels, &|t| measure(t, 400));
    let tb = f.chrome.toolbar;
    if tb.h > 0 {
        f.toolbar =
            layout::toolbar_with(Rect::new(tb.x, tb.y, tb.w, tb.h - 1), s, &u.toolbar, &|t| {
                measure(t, 400).ceil() as i32
            });
    }
    if let Some(sr) = f.chrome.status {
        f.right_status = RightStatus::new(m, u);
        let rw = measure(&f.right_status.text, 400).ceil() as i32;
        let nw = u
            .update_notice
            .as_deref()
            .map_or(0, |n| measure(n, 400).ceil() as i32);
        f.status = Some(layout::status(sr, s, rw, nw));
    }
    f
}

/// Between the update notice and the playlist summary.
pub const NOTICE_SEPARATOR: &str = " | ";

/// The right part of the status bar: the update notice (§16, when there is
/// one) before the playlist summary.
pub fn right_status_text(m: &Model, u: &UiState) -> String {
    let summary = super::fmt::status_right(m);
    match &u.update_notice {
        Some(n) if summary.is_empty() => n.clone(),
        Some(n) => format!("{n}{NOTICE_SEPARATOR}{summary}"),
        None => summary,
    }
}

/// [`right_status_text`] with what it was made from: the layout makes it once (it
/// measures it) and the paint reuses it while those inputs are unchanged.
#[derive(Clone, Debug, Default)]
pub struct RightStatus {
    pub text: String,
    /// Active playlist length and total duration (`None`: no playlist).
    tracks: Option<(usize, u64)>,
    notice: Option<String>,
    lang: crate::i18n::Lang,
}

impl RightStatus {
    pub fn new(m: &Model, u: &UiState) -> RightStatus {
        RightStatus {
            text: right_status_text(m, u),
            tracks: summary_inputs(m),
            notice: u.update_notice.clone(),
            lang: crate::i18n::lang(),
        }
    }

    /// The text for the current state: this one while its inputs are unchanged
    /// (the playlist total is cached in the model), a fresh one otherwise.
    pub fn current(&self, m: &Model, u: &UiState) -> std::borrow::Cow<'_, str> {
        // A format reading more than the summary (Faz 36) is made anew.
        let summary_only = m
            .formats
            .is_summary_only(super::formats::FormatKind::StatusBarRight);
        let same = summary_only
            && self.tracks == summary_inputs(m)
            && self.notice == u.update_notice
            && self.lang == crate::i18n::lang();
        if same {
            std::borrow::Cow::Borrowed(&self.text)
        } else {
            std::borrow::Cow::Owned(right_status_text(m, u))
        }
    }
}

/// What the playlist summary ([`super::fmt::status_right`]) shows.
fn summary_inputs(m: &Model) -> Option<(usize, u64)> {
    m.active_playlist()
        .map(|p| (p.len(), m.playlist_duration(p)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::model::PlayStatus;
    use crate::ui::theme::{SystemTheme, ThemeMode};
    use std::borrow::Cow;

    #[test]
    fn right_status_is_reused_until_its_inputs_change() {
        let mut m = Model::demo(PlayStatus::Stopped);
        let mut u = UiState::new(ThemeMode::Light, SystemTheme::default());
        let rs = RightStatus::new(&m, &u);
        assert_eq!(rs.text, right_status_text(&m, &u));
        assert!(matches!(rs.current(&m, &u), Cow::Borrowed(_)));
        // An update notice, then a shorter playlist: a fresh text each time.
        u.update_notice = Some("Update available: v9.0.0".into());
        let with_notice = rs.current(&m, &u);
        assert!(matches!(with_notice, Cow::Owned(_)));
        assert_eq!(with_notice, right_status_text(&m, &u));
        u.update_notice = None;
        if let Some(p) = m.active_playlist_mut() {
            p.items.pop();
            p.touch();
        }
        let shorter = rs.current(&m, &u);
        assert!(matches!(shorter, Cow::Owned(_)));
        assert_eq!(shorter, right_status_text(&m, &u));
        assert_ne!(shorter, rs.text);
    }
}

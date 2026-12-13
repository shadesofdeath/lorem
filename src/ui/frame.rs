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
    /// The right part of the status bar as measured for [`Frame::status`].
    pub right_status: RightStatus,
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
        let same = self.tracks == summary_inputs(m)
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

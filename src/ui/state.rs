//! UI state: layout, theme, scale, splitters, hover/press/focus and view caches.

use super::hit::Hit;
use super::layout_a;
use super::layout_b;
use super::theme::{self, SystemTheme, ThemeMode};
use super::tokens::Tokens;
use super::widgets::listview::{self, ColumnSpec};
use crate::app::model::Model;
use crate::library::tree::{Tree, View};
use crate::playlist::groups::Groups;
use crate::sys::d2d::PixelImage;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum LayoutKind {
    #[default]
    Classic,
    Advanced,
}

impl LayoutKind {
    pub fn key(self) -> &'static str {
        match self {
            LayoutKind::Classic => "classic",
            LayoutKind::Advanced => "advanced",
        }
    }

    pub fn parse(s: &str) -> Option<LayoutKind> {
        match s.trim().to_ascii_lowercase().as_str() {
            "classic" | "a" => Some(LayoutKind::Classic),
            "advanced" | "b" => Some(LayoutKind::Advanced),
            _ => None,
        }
    }
}

/// The pane that was clicked last (§7.6: the list is "focused" when it was).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum Pane {
    #[default]
    List,
    Tree,
    Side,
}

/// Cached group layout of one playlist.
#[derive(Clone, Debug, Default)]
pub struct ListCache {
    pub rev: u64,
    pub valid: bool,
    pub groups: Groups,
    /// Per-group header text.
    pub titles: Vec<String>,
}

pub struct UiState {
    pub layout: LayoutKind,
    pub theme_mode: ThemeMode,
    pub system: SystemTheme,
    pub t: Tokens,
    pub scale: f32,
    pub a: layout_a::State,
    pub b: layout_b::State,
    pub pane: Pane,
    /// Main window has keyboard focus (snapshots: true).
    pub window_focused: bool,
    pub status_visible: bool,
    pub maximized: bool,
    pub group_format: String,
    pub lists: Vec<ListCache>,
    /// Image shown in the album art panel.
    pub art: Option<PixelImage>,
    pub art_key: u64,
    /// Transient status bar message (text, expiry tick ms).
    pub message: Option<(String, u64)>,
    pub hover: Hit,
    pub pressed: Hit,
    /// Open top-level menu (menu bar index).
    pub menu_open: Option<usize>,
    /// Mnemonic underlines visible (Alt held, keyboard menu mode).
    pub mnemonics: bool,
    /// Menu bar item highlighted in keyboard mode (Alt / F10) while no menu is open.
    pub menu_kbd: Option<usize>,
    pub combo_open: bool,
    /// Order combo has keyboard focus.
    pub combo_focused: bool,
    /// Toolbar button with keyboard focus.
    pub focused_button: Option<usize>,
    pub seek_drag: Option<f32>,
    pub volume_drag: bool,
    pub scroll_drag: bool,
    pub props_scroll: i32,
    /// Drag-and-drop insertion mark in the playlist.
    pub insert_mark: Option<usize>,
    /// Playlist columns of layout A / B (order and 96-DPI widths, §15 "Sütunlar").
    pub cols_a: Vec<ColumnSpec>,
    pub cols_b: Vec<ColumnSpec>,
    /// Column header drag: insertion gap before this column index.
    pub header_insert: Option<usize>,
    /// Area of the tab strip under the inline rename box (painted plain so
    /// neighbouring labels do not show around the box).
    pub rename_rect: Option<crate::geom::Rect>,
    /// Progress text in the status bar (library scan, ReplayGain).
    pub progress: Option<String>,
    /// Right status text override (update notice).
    pub update_notice: Option<String>,
    /// Library tree of layout B.
    pub tree: Tree,
    /// Tree scroll offset in physical pixels.
    pub tree_scroll: i32,
    /// Search box text (drawn by snapshots; the window's EDIT shows it live).
    pub tree_search: String,
    /// The search box has keyboard focus.
    pub search_focused: bool,
    /// A native EDIT covers the search box (the window), so painting leaves
    /// its text alone.
    pub native_search: bool,
    /// 32×32 group covers of layout B, most recently used first (§7.5: at most 64).
    pub thumbs: Vec<(u64, PixelImage)>,
    /// The lyrics panel (§13.4; layout B's right pane, layout A's window).
    pub lyrics: crate::ui::lyrics::LyricsPanel,
}

/// Cover thumbnails kept for layout B group headers.
pub const THUMBS_MAX: usize = 64;

impl UiState {
    pub fn new(mode: ThemeMode, system: SystemTheme) -> UiState {
        UiState {
            layout: LayoutKind::Classic,
            theme_mode: mode,
            system,
            t: theme::resolve(mode, system),
            scale: 1.0,
            a: layout_a::State::default(),
            b: layout_b::State::default(),
            pane: Pane::List,
            window_focused: true,
            status_visible: true,
            maximized: false,
            group_format: "%album artist% \u{2013} %album%[ (%date%)]".to_string(),
            lists: Vec::new(),
            art: None,
            art_key: 0,
            message: None,
            hover: Hit::None,
            pressed: Hit::None,
            menu_open: None,
            mnemonics: false,
            menu_kbd: None,
            combo_open: false,
            combo_focused: false,
            focused_button: None,
            seek_drag: None,
            volume_drag: false,
            scroll_drag: false,
            props_scroll: 0,
            insert_mark: None,
            cols_a: listview::columns_a(),
            cols_b: listview::columns_b(),
            header_insert: None,
            rename_rect: None,
            progress: None,
            update_notice: None,
            tree: Tree::new(View::default(), &[], &[]),
            tree_scroll: 0,
            tree_search: String::new(),
            search_focused: false,
            native_search: false,
            thumbs: Vec::new(),
            lyrics: crate::ui::lyrics::LyricsPanel::default(),
        }
    }

    /// Layout B splitter state with the current scale and status bar.
    pub fn b_state(&self) -> layout_b::State {
        layout_b::State {
            scale: self.scale,
            status_visible: self.status_visible,
            ..self.b
        }
    }

    /// Layout A splitter state with the current scale and status bar.
    pub fn a_state(&self) -> layout_a::State {
        layout_a::State {
            scale: self.scale,
            status_visible: self.status_visible,
            ..self.a
        }
    }

    /// A cached group cover.
    pub fn thumb(&self, key: u64) -> Option<&PixelImage> {
        self.thumbs.iter().find(|(k, _)| *k == key).map(|(_, i)| i)
    }

    /// Marks a cover as used (front of the list); `false` when it is missing.
    pub fn touch_thumb(&mut self, key: u64) -> bool {
        match self.thumbs.iter().position(|(k, _)| *k == key) {
            Some(0) => true,
            Some(i) => {
                let t = self.thumbs.remove(i);
                self.thumbs.insert(0, t);
                true
            }
            None => false,
        }
    }

    /// Adds a cover, dropping the least recently used beyond [`THUMBS_MAX`].
    pub fn put_thumb(&mut self, key: u64, img: PixelImage) {
        self.thumbs.retain(|(k, _)| *k != key);
        self.thumbs.insert(0, (key, img));
        self.thumbs.truncate(THUMBS_MAX);
    }

    pub fn set_theme(&mut self, mode: ThemeMode) {
        self.theme_mode = mode;
        self.t = theme::resolve(mode, self.system);
    }

    pub fn set_scale(&mut self, s: f32) {
        self.scale = s;
        self.a.scale = s;
        self.a.status_visible = self.status_visible;
        self.b.scale = s;
        self.b.status_visible = self.status_visible;
        // Covers are rendered for a pixel size.
        self.thumbs.clear();
    }

    /// Columns of the current layout.
    pub fn columns(&self) -> &[ColumnSpec] {
        match self.layout {
            LayoutKind::Classic => &self.cols_a,
            LayoutKind::Advanced => &self.cols_b,
        }
    }

    pub fn columns_mut(&mut self) -> &mut Vec<ColumnSpec> {
        match self.layout {
            LayoutKind::Classic => &mut self.cols_a,
            LayoutKind::Advanced => &mut self.cols_b,
        }
    }

    /// The playlist rows use the active colours only while the list pane has focus.
    pub fn list_active(&self) -> bool {
        self.window_focused && self.pane == Pane::List
    }

    pub fn row_h(&self) -> u32 {
        match self.layout {
            LayoutKind::Classic => layout_a::ROW_H as u32,
            LayoutKind::Advanced => 20,
        }
    }

    pub fn group_h(&self) -> u32 {
        match self.layout {
            LayoutKind::Classic => layout_a::GROUP_H as u32,
            LayoutKind::Advanced => 40,
        }
    }

    /// Rebuilds stale group caches (call before painting / hit testing).
    pub fn prepare(&mut self, m: &Model) {
        let s = self.scale;
        let row_h = crate::geom::px(self.row_h() as i32, s) as u32;
        let group_h = crate::geom::px(self.group_h() as i32, s) as u32;
        if self.lists.len() != m.playlists.len() {
            self.lists.resize(m.playlists.len(), ListCache::default());
        }
        let fmt = self.group_format.clone();
        for (p, cache) in m.playlists.iter().zip(self.lists.iter_mut()) {
            let fresh = cache.valid
                && cache.rev == p.rev()
                && cache.groups.row_h == row_h
                && (cache.groups.header_h == group_h || cache.groups.header_h == 0);
            if fresh {
                continue;
            }
            let (keys, titles) = group_keys(m, &p.items, &fmt);
            cache.groups = if fmt.trim().is_empty() {
                Groups::build(None, p.items.len(), group_h, row_h)
            } else {
                Groups::build(Some(&keys), p.items.len(), group_h, row_h)
            };
            cache.titles = titles;
            cache.rev = p.rev();
            cache.valid = true;
        }
    }

    pub fn invalidate_lists(&mut self) {
        for l in &mut self.lists {
            l.valid = false;
        }
    }
}

/// A fresh group cache for playlist `pl` of `m` (dialogs with their own model,
/// such as Library search, use this instead of [`UiState::prepare`]).
pub fn build_cache(m: &Model, pl: usize, fmt: &str, row_h: u32, group_h: u32) -> ListCache {
    let Some(p) = m.playlists.get(pl) else {
        return ListCache::default();
    };
    let (keys, titles) = group_keys(m, &p.items, fmt);
    let groups = if fmt.trim().is_empty() {
        Groups::build(None, p.items.len(), group_h, row_h)
    } else {
        Groups::build(Some(&keys), p.items.len(), group_h, row_h)
    };
    ListCache {
        rev: p.rev(),
        valid: true,
        groups,
        titles,
    }
}

/// Per-item group ids (consecutive equal header texts share an id) and the texts.
fn group_keys(m: &Model, items: &[u32], fmt: &str) -> (Vec<u32>, Vec<String>) {
    let mut keys = Vec::with_capacity(items.len());
    let mut titles: Vec<String> = Vec::new();
    let mut last: Option<String> = None;
    for id in items {
        let text = match m.track(*id) {
            Some(t) => super::fmt::group_title(fmt, t),
            None => String::new(),
        };
        if last.as_deref() != Some(text.as_str()) {
            titles.push(text.clone());
            last = Some(text);
        }
        keys.push(titles.len().saturating_sub(1) as u32);
    }
    (keys, titles)
}

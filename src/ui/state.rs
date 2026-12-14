//! UI state: layout, theme, scale, splitters, hover/press/focus and view caches.

use super::hit::Hit;
use super::layout_a;
use super::layout_b;
use super::layout_c::{self, Panel};
use super::theme::{self, SystemTheme, ThemeMode};
use super::tokens::Tokens;
use super::widgets::listview::{self, ColumnSpec};
use crate::app::model::Model;
use crate::library::track::TrackInfo;
use crate::library::tree::{Tree, View};
use crate::playlist::groups::Groups;
use crate::sys::d2d::PixelImage;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum LayoutKind {
    #[default]
    Classic,
    Advanced,
    /// Faz 20: the panels picked in View › Layout › Customize… ([`layout_c`]).
    Custom,
}

impl LayoutKind {
    pub fn key(self) -> &'static str {
        match self {
            LayoutKind::Classic => "classic",
            LayoutKind::Advanced => "advanced",
            LayoutKind::Custom => "custom",
        }
    }

    pub fn parse(s: &str) -> Option<LayoutKind> {
        match s.trim().to_ascii_lowercase().as_str() {
            "classic" | "a" => Some(LayoutKind::Classic),
            "advanced" | "b" => Some(LayoutKind::Advanced),
            "custom" | "c" => Some(LayoutKind::Custom),
            _ => None,
        }
    }

    /// Layout B's flat look (tab strip, header, thin scrollbar): layout B and
    /// the custom layout.
    pub fn flat(self) -> bool {
        self != LayoutKind::Classic
    }
}

/// The pane that was clicked last (§7.6: the list is "focused" when it was).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum Pane {
    #[default]
    List,
    Tree,
    Side,
    /// The filter panel's lists (Faz 32b).
    Filter,
    /// The album grid (Faz 35; `UiState::grid.place` tells which one).
    Grid,
    /// The playlist manager (Faz 40): the panel or the docked pane.
    Manager,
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
    pub c: layout_c::State,
    pub pane: Pane,
    /// Main window has keyboard focus (snapshots: true).
    pub window_focused: bool,
    pub status_visible: bool,
    /// View › Toolbar (Faz 41; `[view] toolbar` in `state.toml`).
    pub toolbar_visible: bool,
    /// The toolbar's items, icon size and labels (Faz 41, `[toolbar]`).
    pub toolbar: crate::ui::tools::ToolbarConfig,
    pub maximized: bool,
    pub group_format: String,
    pub lists: Vec<ListCache>,
    /// Image shown in the album art panel.
    pub art: Option<PixelImage>,
    pub art_key: u64,
    /// The playing track's waveform for the seekbar (Faz 25), once measured.
    pub waveform: Option<std::sync::Arc<crate::audio::waveform::Waveform>>,
    /// View › Waveform seekbar.
    pub waveform_seekbar: bool,
    /// View › Mini player (Faz 24): the mini player window is open (the window
    /// layer opens and closes it to match).
    pub mini_player: bool,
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
    /// Playlist columns of layout A / B / custom (order and 96-DPI widths, §15
    /// "Sütunlar").
    pub cols_a: Vec<ColumnSpec>,
    pub cols_b: Vec<ColumnSpec>,
    pub cols_c: Vec<ColumnSpec>,
    /// User-defined columns the layouts can show (Faz 19).
    pub custom: crate::playlist::columns::CustomColumns,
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
    /// The custom layout's filter panel (Faz 32b).
    pub filter: super::widgets::facets::FilterPanel,
    /// The visualization panels of the custom layout (Faz 32).
    pub vis: crate::ui::vis::VisState,
    /// The album grid panel and centre view (Faz 35).
    pub grid: super::widgets::albumgrid::AlbumGrid,
    /// The CD drives' letters (Faz 39): Playback › Play audio CD and Library ›
    /// Rip audio CD….
    pub cd_drives: Vec<char>,
    /// The playlist manager (Faz 40).
    pub plman: super::widgets::plman::Manager,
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
            c: layout_c::State::default(),
            pane: Pane::List,
            window_focused: true,
            status_visible: true,
            toolbar_visible: true,
            toolbar: crate::ui::tools::ToolbarConfig::default(),
            maximized: false,
            group_format: "%album artist% \u{2013} %album%[ (%date%)]".to_string(),
            lists: Vec::new(),
            art: None,
            art_key: 0,
            waveform: None,
            waveform_seekbar: true,
            mini_player: false,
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
            cols_c: listview::columns_b(),
            custom: Default::default(),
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
            filter: Default::default(),
            vis: crate::ui::vis::VisState::default(),
            grid: super::widgets::albumgrid::AlbumGrid::new(),
            cd_drives: Vec::new(),
            plman: Default::default(),
        }
    }

    /// Layout B splitter state with the current scale and status bar.
    pub fn b_state(&self) -> layout_b::State {
        layout_b::State {
            scale: self.scale,
            status_visible: self.status_visible,
            dock: self.dock_width(LayoutKind::Advanced),
            toolbar: self.toolbar_content_h(),
            ..self.b
        }
    }

    /// Custom layout state with the current scale and status bar.
    pub fn c_state(&self) -> layout_c::State {
        layout_c::State {
            scale: self.scale,
            status_visible: self.status_visible,
            toolbar: self.toolbar_content_h(),
            ..self.c
        }
    }

    /// Toolbar content height at 96 DPI: 0 while View › Toolbar is off.
    pub fn toolbar_content_h(&self) -> i32 {
        if self.toolbar_visible {
            self.toolbar.content_h()
        } else {
            0
        }
    }

    /// Layout A splitter state with the current scale and status bar.
    pub fn a_state(&self) -> layout_a::State {
        layout_a::State {
            scale: self.scale,
            status_visible: self.status_visible,
            dock: self.dock_width(LayoutKind::Classic),
            toolbar: self.toolbar_content_h(),
            ..self.a
        }
    }

    /// The docked playlist manager's width in `layout` (Faz 40): View ›
    /// Playlist manager in layouts A and B; 0 elsewhere or when it is off.
    fn dock_width(&self, layout: LayoutKind) -> i32 {
        if self.plman.docked && layout != LayoutKind::Custom {
            self.plman.width
        } else {
            0
        }
    }

    /// The playlist manager shows (Faz 40): docked in layouts A and B, or as
    /// the custom layout's panel.
    pub fn plman_shown(&self) -> bool {
        match self.layout {
            LayoutKind::Custom => self.c.shows(Panel::PlaylistManager),
            _ => self.plman.docked,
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
        self.c.scale = s;
        self.c.status_visible = self.status_visible;
        // Covers are rendered for a pixel size.
        self.thumbs.clear();
        self.grid.covers.clear();
    }

    /// Columns of the current layout.
    pub fn columns(&self) -> &[ColumnSpec] {
        match self.layout {
            LayoutKind::Classic => &self.cols_a,
            LayoutKind::Advanced => &self.cols_b,
            LayoutKind::Custom => &self.cols_c,
        }
    }

    pub fn columns_mut(&mut self) -> &mut Vec<ColumnSpec> {
        match self.layout {
            LayoutKind::Classic => &mut self.cols_a,
            LayoutKind::Advanced => &mut self.cols_b,
            LayoutKind::Custom => &mut self.cols_c,
        }
    }

    /// The playlist rows use the active colours only while the list pane has focus.
    pub fn list_active(&self) -> bool {
        self.window_focused && self.pane == Pane::List
    }

    /// Playlist row height (96 DPI); a playlist font larger or smaller than
    /// the interface's 9 pt scales it (Faz 42; unchanged by default).
    pub fn row_h(&self) -> u32 {
        crate::sys::fonts::playlist_row(if self.detailed_rows() {
            layout_b::ROW_H as u32
        } else {
            layout_a::ROW_H as u32
        })
    }

    pub fn group_h(&self) -> u32 {
        crate::sys::fonts::playlist_row(if self.detailed_rows() {
            layout_b::GROUP_H as u32
        } else {
            layout_a::GROUP_H as u32
        })
    }

    /// The playlist has layout B's rows: 20 px, 40 px group headers with covers
    /// (layout B, and the custom layout's detailed density).
    pub fn detailed_rows(&self) -> bool {
        match self.layout {
            LayoutKind::Classic => false,
            LayoutKind::Advanced => true,
            LayoutKind::Custom => self.c.spec.density == layout_c::Density::Detailed,
        }
    }

    /// Panel `p` is on screen in the current layout (layout B's lyrics only
    /// while View › Lyrics shows them).
    pub fn shows(&self, p: Panel) -> bool {
        match self.layout {
            LayoutKind::Classic => match p {
                Panel::Art | Panel::Properties => true,
                Panel::PlaylistManager => self.plman.docked,
                _ => false,
            },
            LayoutKind::Advanced => match p {
                Panel::Library | Panel::Art => true,
                Panel::Lyrics => self.b.lyrics_visible,
                Panel::PlaylistManager => self.plman.docked,
                _ => false,
            },
            LayoutKind::Custom => self.c.shows(p),
        }
    }

    /// The lyrics are shown in their own window (layout A, and a custom layout
    /// without a lyrics panel); otherwise in the main window's panel.
    pub fn lyrics_in_window(&self) -> bool {
        match self.layout {
            LayoutKind::Classic => true,
            LayoutKind::Advanced => false,
            LayoutKind::Custom => !self.c.spec.contains(Panel::Lyrics),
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
        if self.plman_shown() {
            self.plman.update(m);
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
    cache_from_groups(&keys, titles, fmt, p.rev(), row_h, group_h)
}

/// A group cache from per-item group ids and their texts (see [`Grouper`]): the
/// Library search window gets these with a large result instead of its rows.
pub fn cache_from_groups(
    keys: &[u32],
    titles: Vec<String>,
    fmt: &str,
    rev: u64,
    row_h: u32,
    group_h: u32,
) -> ListCache {
    let groups = if fmt.trim().is_empty() {
        Groups::build(None, keys.len(), group_h, row_h)
    } else {
        Groups::build(Some(keys), keys.len(), group_h, row_h)
    };
    ListCache {
        rev,
        valid: true,
        groups,
        titles,
    }
}

/// Group header texts of a run of tracks as the playlist view groups them: one id
/// per item (consecutive equal texts share one) and the texts.
///
/// The format is parsed once, and an item whose fields used by the format equal the
/// previous item's gets that text without formatting it: a 150,000-track playlist
/// formats one text per group instead of one per track.
pub struct Grouper {
    format: crate::playlist::titleformat::Format,
    fields: Vec<crate::library::track::FieldId>,
    keys: Vec<u32>,
    titles: Vec<String>,
}

impl Grouper {
    pub fn new(fmt: &str) -> Grouper {
        let format = crate::playlist::titleformat::Format::parse(fmt);
        let fields = format
            .fields()
            .iter()
            .map(|f| crate::library::track::FieldId::of(f))
            .collect();
        Grouper {
            format,
            fields,
            keys: Vec::new(),
            titles: Vec::new(),
        }
    }

    /// Adds the next item, `t` (`None`: a track that is not in the store), given the
    /// item before it (`None` for the first item).
    pub fn push(&mut self, prev: Option<Option<&TrackInfo>>, t: Option<&TrackInfo>) {
        let same = match (prev, t) {
            (Some(Some(p)), Some(t)) => self.fields.iter().all(|f| f.same(p, t)),
            (Some(None), None) => true,
            _ => false,
        };
        if !same {
            let text = match t {
                Some(t) => self.format.eval(&super::fmt::TrackFields(t)),
                None => String::new(),
            };
            if self.titles.last() != Some(&text) {
                self.titles.push(text);
            }
        }
        self.keys.push(self.titles.len().saturating_sub(1) as u32);
    }

    /// The group id of every item pushed, and the texts.
    pub fn finish(mut self) -> (Vec<u32>, Vec<String>) {
        self.titles.shrink_to_fit();
        (self.keys, self.titles)
    }
}

/// Per-item group ids (consecutive equal header texts share an id) and the texts.
///
/// The format is parsed once, and a track whose referenced fields equal the previous
/// track's has its header text without formatting it: a 150,000-track playlist
/// formats one text per group instead of one per track.
fn group_keys(m: &Model, items: &[u32], fmt: &str) -> (Vec<u32>, Vec<String>) {
    let mut g = Grouper::new(fmt);
    g.keys.reserve_exact(items.len());
    // The previous item's track (`Some(None)`: not in the store).
    let mut prev: Option<Option<&TrackInfo>> = None;
    for id in items {
        let t = m.track(*id).map(|t| t.as_ref());
        g.push(prev, t);
        prev = Some(t);
    }
    g.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playlist::model::Playlist;

    /// Group keys as they were made before Faz 17: every item formatted.
    fn formatted_one_by_one(m: &Model, items: &[u32], fmt: &str) -> (Vec<u32>, Vec<String>) {
        let mut keys = Vec::new();
        let mut titles: Vec<String> = Vec::new();
        let mut last: Option<String> = None;
        for id in items {
            let text = match m.track(*id) {
                Some(t) => super::super::fmt::group_title(fmt, t),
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

    #[test]
    fn group_keys_match_formatting_every_item() {
        let mut m = Model::new();
        let artists = ["A", "a", "", " ", "B"];
        let albums = ["X", "X ", "", "Y"];
        let dates = ["2001", "", "2001-05-01"];
        let mut items = Vec::new();
        let mut n = 0u32;
        for round in 0..3 {
            for (i, artist) in artists.iter().enumerate() {
                for (j, album) in albums.iter().enumerate() {
                    for k in 0..(1 + (i + j + round) % 3) {
                        n += 1;
                        let t = TrackInfo {
                            path: format!("C:\\M\\{n}.flac"),
                            title: if k == 1 {
                                String::new()
                            } else {
                                format!("T{k}")
                            },
                            artist: artist.to_string(),
                            album_artist: if (i + k) % 4 == 0 {
                                "AA".into()
                            } else {
                                String::new()
                            },
                            album: album.to_string(),
                            date: dates[(i + j + k) % 3].to_string(),
                            duration_ms: 1000 * (k as u64 % 2),
                            ..Default::default()
                        };
                        items.push(m.store.upsert(t));
                    }
                }
            }
        }
        // Ids that are not in the store show an empty header.
        items.insert(7, 999_999);
        items.insert(8, 999_998);
        items.push(999_997);
        m.playlists = vec![Playlist::with_items("P", items.clone())];
        for fmt in [
            "%album artist% \u{2013} %album%[ (%date%)]",
            "%artist%",
            "[%album%]",
            "%title%",
            "%length% %composer%",
            "literal",
            "",
            "%album artist%[ \u{2013} %date%]",
        ] {
            assert_eq!(
                group_keys(&m, &items, fmt),
                formatted_one_by_one(&m, &items, fmt),
                "{fmt:?}"
            );
            let cache = build_cache(&m, 0, fmt, 19, 22);
            assert_eq!(cache.titles, formatted_one_by_one(&m, &items, fmt).1);
        }
        assert_eq!(group_keys(&m, &[], "%album%"), (Vec::new(), Vec::new()));
    }
}

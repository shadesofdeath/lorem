//! Paints the main window from the model, the UI state and the frame geometry.

use super::art;
use super::draw::{Ctx, W_SEMIBOLD};
use super::frame::{tab_labels, Frame, LibraryRects, LyricsRects};
use super::hit::Hit;
use super::icons;
use super::layout_b;
use super::layout_c;
use super::state::{LayoutKind, Pane, UiState};
use super::vis::VisKind;
use super::widgets::albumgrid::{self, Part, Place};
use super::widgets::listview::{self, ListStyle, ListView, ScrollState};
use super::widgets::toolbar::{self, BtnState, ThumbState, ToolbarView};
use super::widgets::{controls, facets, menubar, plman, props, statusbar, tabs, tree};
use crate::app::model::{Model, PlayStatus};
use crate::geom::Rect;
use crate::sys::d2d::{Align, Canvas, PixelImage};

/// Volume slider position for a dB value (dB curve: 40·log10(pos), floor −60 dB).
pub fn volume_frac(db: f32) -> f32 {
    crate::audio::dsp::gain::db_to_slider(db)
}

/// Enabled state of the six transport buttons (§6.3).
pub fn button_enabled(m: &Model) -> [bool; 6] {
    let stopped = m.status == PlayStatus::Stopped;
    let empty = m.active_playlist().map(|p| p.is_empty()).unwrap_or(true);
    let idle_empty = stopped && empty;
    [
        !stopped,
        !idle_empty,
        !stopped,
        !idle_empty,
        !idle_empty,
        !idle_empty,
    ]
}

pub fn paint_main(c: &Canvas, m: &Model, u: &UiState, f: &Frame) {
    let cx = Ctx::new(c, &u.t, u.scale);
    let t = &u.t;
    // A visualization tick repaints only its panels (Faz 32): nothing else is
    // recorded, so 30 ticks a second stay cheap.
    if let Some(r) = &f.c {
        let areas = VisKind::ALL.map(|k| k.rect(r));
        if c.only_within(&areas) {
            paint_vis(&cx, u, r);
            return;
        }
    }
    // The rows show track metadata, so they are repainted whenever lengths may have
    // changed without a playlist revision (fresh tags, a library update, a length
    // found while playing): the cached playlist total is recomputed after that. A
    // position tick repaints only the seek bar and the status bar and keeps it.
    if c.painting(f.rows) {
        m.forget_durations();
    }
    c.clear(t.chrome_bg);

    // Menu bar.
    let labels: Vec<(String, u32)> = menubar::MENUS
        .iter()
        .map(|(l, mn)| (l.to_string(), *mn))
        .collect();
    let menu_state = |i: usize| {
        if u.menu_open == Some(i) {
            menubar::ItemState::Open
        } else if u.menu_open.is_none()
            && (u.menu_kbd == Some(i) || (u.menu_kbd.is_none() && u.hover == Hit::MenuBar(i)))
        {
            menubar::ItemState::Hover
        } else {
            menubar::ItemState::Normal
        }
    };
    menubar::draw(
        &cx,
        f.chrome.menubar,
        &f.menu_items,
        &labels,
        &menu_state,
        u.mnemonics,
    );

    // Toolbar (Faz 41: the configured items; none while it is hidden).
    let buttons: Vec<BtnState> = f
        .toolbar
        .tools
        .iter()
        .enumerate()
        .map(|(i, tool)| {
            if !tool.enabled(m) {
                BtnState::Disabled
            } else if u.pressed == Hit::Button(i) && u.hover == Hit::Button(i) {
                BtnState::Pressed
            } else if u.hover == Hit::Button(i) && u.pressed == Hit::None {
                BtnState::Hover
            } else {
                BtnState::Normal
            }
        })
        .collect();
    let checked: Vec<bool> = f.toolbar.tools.iter().map(|t| t.checked(m, u)).collect();
    let stopped = m.status == PlayStatus::Stopped;
    let seek_frac = match (&m.now, u.seek_drag) {
        (_, Some(fr)) => fr,
        (Some(n), None) if n.duration_ms > 0 => n.position_ms as f32 / n.duration_ms as f32,
        _ => 0.0,
    };
    let seek_enabled = !stopped
        && m.now
            .as_ref()
            .map(|n| n.duration_ms > 0 && !n.info.is_stream())
            .unwrap_or(false);
    let thumb = |hit: Hit, drag: bool, enabled: bool| {
        if !enabled {
            ThumbState::Disabled
        } else if drag {
            ThumbState::Drag
        } else if u.hover == hit {
            ThumbState::Hover
        } else {
            ThumbState::Normal
        }
    };
    let order_label = m.order.label();
    let tv = ToolbarView {
        buttons,
        checked,
        focused_button: u.focused_button.filter(|_| u.window_focused),
        combo_text: order_label,
        combo_hover: u.hover == Hit::Combo,
        combo_open: u.combo_open,
        combo_focus: u.combo_focused && u.window_focused,
        seek_frac,
        seek: thumb(Hit::Seek, u.seek_drag.is_some(), seek_enabled),
        volume_frac: volume_frac(m.volume_db),
        volume: thumb(Hit::Volume, u.volume_drag, true),
        waveform: u.waveform.as_deref().filter(|_| u.waveform_seekbar),
        chapters: &chapter_fracs(m),
        ab: crate::app::playmodes::ab_fracs(m),
    };
    if f.chrome.toolbar.h > 0 {
        toolbar::draw(&cx, f.chrome.toolbar, &f.toolbar, &tv);
    }

    // Body.
    c.fill(f.chrome.body, t.chrome_bg);
    if let Some(a) = &f.a {
        c.fill(a.side, t.chrome_bg);
        art::draw_panel(&cx, a.art, a.art_image, u.art.as_ref());
        let rows = props::rows(&selected_tracks(m));
        props::draw(&cx, a.props, &rows, u.props_scroll);
        if !a.dock.is_empty() {
            // The docked playlist manager (Faz 40), framed like the playlist.
            c.frame(a.dock, t.line, 1);
            paint_manager(&cx, m, u, a.dock.inset_all(1));
        }
    }
    if let Some(b) = &f.b {
        paint_library_pane(&cx, u, &LibraryRects::of_b(b));
        paint_right_pane(&cx, m, u, b);
        c.fill(b.playlist_area, t.surface);
        if !b.dock.is_empty() {
            paint_manager(&cx, m, u, b.dock);
        }
    }
    if let Some(r) = &f.c {
        paint_custom(&cx, m, u, r);
    }

    // View › Album grid (Faz 35): the grid in place of the tabs and the list.
    if let Some(g) = f.grid {
        if f.a.is_some() {
            c.fill(g.inset_all(-1), t.line);
        }
        paint_grid(&cx, m, u, g, Place::Center);
    } else {
        paint_playlist(c, &cx, m, u, f);
    }

    // Status bar (skipped when this paint does not reach it).
    let status = f.chrome.status.filter(|r| c.painting(*r));
    if let (Some(sr), Some(sl)) = (status, &f.status) {
        let left = match &u.message {
            Some((msg, _)) => msg.clone(),
            None => super::fmt::status_left(m),
        };
        let right = f.right_status.current(m, u);
        statusbar::draw(
            &cx,
            sr,
            sl,
            &statusbar::StatusView {
                left: &left,
                right: &right,
                progress: u.progress.as_deref(),
                grip: !u.maximized,
                notice: u.update_notice.as_deref(),
                notice_hot: u.hover == Hit::UpdateNotice,
            },
        );
    }
}

/// The tabs, the playlist frame (layout A), the header and the rows.
fn paint_playlist(c: &Canvas, cx: &Ctx, m: &Model, u: &UiState, f: &Frame) {
    let t = &u.t;
    // Tabs.
    let tab_style = match u.layout {
        LayoutKind::Classic => tabs::TabStyle::A,
        LayoutKind::Advanced | LayoutKind::Custom => tabs::TabStyle::B,
    };
    let thin = u.layout.flat();
    let tl = tab_labels(m);
    let tab_hover = match u.hover {
        Hit::Tab(i) => Some(i),
        _ => None,
    };
    tabs::draw(
        cx,
        tab_style,
        f.tab_strip,
        &f.tabs,
        &tl,
        m.active,
        tab_hover,
    );
    if let Some(r) = u.rename_rect {
        c.fill(r, t.control_bg);
    }

    // A: playlist frame, left, right and bottom borders (the tab strip line is the top).
    if f.a.is_some() {
        let lf = f.list_frame;
        c.vline(lf.x, lf.y, lf.h, t.line);
        c.vline(lf.right() - 1, lf.y, lf.h, t.line);
        c.hline(lf.x, lf.bottom() - 1, lf.w, t.line);
    }
    // B and custom: the header background continues above the scrollbar.
    let header_pad =
        f.b.as_ref()
            .map(|b| b.header_pad)
            .or_else(|| f.c.as_ref().map(|c| c.header_pad));
    if let Some(hp) = header_pad {
        c.fill(hp, t.header_bg);
        c.hline(hp.x, hp.bottom() - 1, hp.w, t.line_header);
    }

    if let Some(cache) = u.lists.get(m.active) {
        let cols = u.columns();
        // Group covers (only the B group header draws them).
        let art = |k: u64| -> Option<&PixelImage> { u.thumb(k) };
        let style = if thin {
            ListStyle {
                group: if u.detailed_rows() {
                    listview::GroupStyle::B
                } else {
                    listview::GroupStyle::A
                },
                scrollbar_w: layout_b::SCROLLBAR,
                thin_scrollbar: true,
                secondary_numbers: true,
            }
        } else {
            ListStyle {
                group: listview::GroupStyle::A,
                scrollbar_w: 17,
                thin_scrollbar: false,
                secondary_numbers: t.dark,
            }
        };
        let p = m.active_playlist();
        let sort = p
            .and_then(|p| p.sort.as_ref())
            .and_then(|(k, d)| listview::Col::from_key(k).map(|c| (c, *d)));
        let hover_row = match u.hover {
            Hit::Row(i) => Some(i),
            _ => None,
        };
        let header_hover = match u.hover {
            Hit::HeaderCell(i) => Some(i),
            _ => None,
        };
        let header_pressed = match u.pressed {
            Hit::HeaderCell(i) => Some(i),
            _ => None,
        };
        let v = ListView {
            model: m,
            playlist: m.active,
            cache,
            cols,
            style,
            active: u.list_active(),
            hover_row,
            header_hover,
            header_pressed,
            sort,
            custom: &u.custom,
            scroll: if u.scroll_drag {
                ScrollState::Drag
            } else if u.hover == Hit::ScrollThumb {
                ScrollState::Hover
            } else {
                ScrollState::Normal
            },
            insert_mark: u.insert_mark,
            header_insert: u.header_insert,
            art: &art,
        };
        listview::draw_header(cx, f.header, &v);
        listview::draw_rows(cx, f.rows, &v);
        let scroll = p.map(|p| p.scroll_y).unwrap_or(0);
        let thumb = listview::thumb_rect(
            f.scrollbar,
            cache.groups.total_height(),
            f.rows.h,
            scroll,
            thin,
            u.scale,
        );
        listview::draw_scrollbar(cx, f.scrollbar, thumb, v.scroll);
    }
}

/// The album grid at `place` in `area` (Faz 35).
fn paint_grid(cx: &Ctx, m: &Model, u: &UiState, area: Rect, place: Place) {
    let (hover, thumb_hover) = match u.hover {
        Hit::Grid(p, Part::Tile(i)) if p == place => (Some(i), false),
        Hit::Grid(p, Part::Thumb) if p == place => (None, true),
        _ => (None, false),
    };
    albumgrid::draw(
        cx,
        area,
        &albumgrid::GridView {
            grid: &u.grid,
            place,
            focused: u.window_focused && u.pane == Pane::Grid && u.grid.place == place,
            hover,
            thumb_hover,
            playing: playing_album(m),
        },
    );
}

/// The album of the playing (or paused) track and whether it is paused: its
/// grid key (Faz 35).
pub fn playing_album(m: &Model) -> Option<(u64, bool)> {
    if m.status == PlayStatus::Stopped {
        return None;
    }
    let n = m.now.as_ref()?;
    let i = &n.info;
    if i.is_stream() {
        return None;
    }
    let key = if i.album.trim().is_empty() {
        crate::library::albums::NO_ALBUM
    } else if i.art_key != 0 {
        i.art_key
    } else {
        let artist = if i.album_artist.trim().is_empty() {
            &i.artist
        } else {
            &i.album_artist
        };
        crate::art::cache::key(artist, &i.album)
    };
    Some((key, m.status == PlayStatus::Paused))
}

/// The tracks selected in the active playlist (the Properties panel).
fn selected_tracks(m: &Model) -> Vec<&crate::library::track::TrackInfo> {
    m.active_playlist()
        .map(|p| {
            p.selected()
                .into_iter()
                .filter_map(|i| p.items.get(i))
                .filter_map(|id| m.track(*id))
                .map(|a| a.as_ref())
                .collect()
        })
        .unwrap_or_default()
}

/// Library pane (layout B, custom layout): search box and tree on `surface`.
fn paint_library_pane(cx: &Ctx, u: &UiState, b: &LibraryRects) {
    let t = cx.t;
    cx.c.fill(b.area, t.surface);
    controls::draw_search_frame(cx, b.search, u.search_focused && u.window_focused);
    cx.icon(icons::SEARCH, b.search_icon, t.text_secondary);
    if !u.native_search && !u.tree_search.is_empty() {
        let r = controls::edit_line_rect(b.search_edit, cx.s);
        cx.c.text(&u.tree_search, r, &cx.style(t.text));
    }
    let hover = match u.hover {
        Hit::Tree(i) | Hit::TreeArrow(i) => Some(i),
        _ => None,
    };
    tree::draw(
        cx,
        b.tree,
        &tree::TreeView {
            tree: &u.tree,
            scroll_y: u.tree_scroll,
            hover,
            focused: u.window_focused && u.pane == Pane::Tree && !u.search_focused,
        },
    );
}

/// Layout B right pane: album art over the lyrics header and body.
fn paint_right_pane(cx: &Ctx, m: &Model, u: &UiState, b: &layout_b::Rects) {
    let t = cx.t;
    cx.c.fill(b.right, t.surface);
    cx.c.fill(b.hsplit, t.chrome_bg);
    paint_flat_art(cx, u, b.art, b.art_image);
    let _ = m;
    paint_lyrics_panel(cx, u, &LyricsRects::of_b(b));
}

/// Custom layout (Faz 20): the columns on `surface`, the splitters between
/// their panels, then every panel shown.
fn paint_custom(cx: &Ctx, m: &Model, u: &UiState, r: &layout_c::Rects) {
    let t = cx.t;
    cx.c.fill(r.left, t.surface);
    cx.c.fill(r.right, t.surface);
    cx.c.fill(r.hsplit_left, t.chrome_bg);
    cx.c.fill(r.hsplit_right, t.chrome_bg);
    if !r.library.is_empty() {
        paint_library_pane(cx, u, &LibraryRects::of_c(r));
    }
    if !r.art.is_empty() {
        paint_flat_art(cx, u, r.art, r.art_image);
    }
    if !r.props.is_empty() {
        let rows = props::rows(&selected_tracks(m));
        props::draw(cx, r.props, &rows, u.props_scroll);
    }
    if !r.lyrics_header.is_empty() {
        paint_lyrics_panel(cx, u, &LyricsRects::of_c(r));
    }
    if !r.filter.is_empty() {
        paint_filter_panel(cx, u, r.filter);
    }
    if !r.album_grid.is_empty() {
        paint_grid(cx, m, u, r.album_grid, Place::Panel);
    }
    if !r.playlist_manager.is_empty() {
        paint_manager(cx, m, u, r.playlist_manager);
    }
    paint_vis(cx, u, r);
    cx.c.fill(r.playlist_area, t.surface);
}

/// The playlist manager in `area` (Faz 40).
fn paint_manager(cx: &Ctx, m: &Model, u: &UiState, area: Rect) {
    let hover = match u.hover {
        Hit::Manager(p) => Some(p),
        _ => None,
    };
    plman::draw(
        cx,
        area,
        &plman::View {
            mgr: &u.plman,
            m,
            focused: u.window_focused && u.pane == Pane::Manager,
            hover,
        },
    );
}

/// The filter panel's lists (Faz 32b).
fn paint_filter_panel(cx: &Ctx, u: &UiState, area: Rect) {
    let (hover, thumb_hover) = match u.hover {
        Hit::FilterRow(l, row) => (Some((l, row)), None),
        Hit::FilterThumb(l) => (None, Some(l)),
        _ => (None, None),
    };
    facets::draw(
        cx,
        area,
        &facets::FilterView {
            panel: &u.filter,
            focused: u.window_focused && u.pane == Pane::Filter,
            hover,
            thumb_hover,
            thumb_drag: u.filter.thumb_drag,
        },
    );
}

/// The visualization panels of the custom layout that this paint reaches.
fn paint_vis(cx: &Ctx, u: &UiState, r: &layout_c::Rects) {
    for k in VisKind::ALL {
        let area = k.rect(r);
        if !area.is_empty() && cx.c.painting(area) {
            super::vis::paint::panel(cx, &u.vis, k, area);
        }
    }
}

/// Album art on a flat pane (layout B, custom layout).
fn paint_flat_art(cx: &Ctx, u: &UiState, art: Rect, image: Rect) {
    let t = cx.t;
    match u.art.as_ref() {
        Some(img) => cx.c.image(img, art::fit_square(img, image)),
        None => cx.c.text(
            crate::t!("panel.no_album_art"),
            art,
            &cx.style(t.text_secondary).align(Align::Center),
        ),
    }
}

/// The lyrics header (title, source label) over the lyrics body.
fn paint_lyrics_panel(cx: &Ctx, u: &UiState, l: &LyricsRects) {
    let t = cx.t;
    let lh = l.header;
    let pad = cx.px(10);
    let text_r = Rect::new(lh.x + pad, lh.y, (lh.w - 2 * pad).max(0), lh.h - 1);
    if lh.h <= 0 {
        return;
    }
    cx.c.text(
        crate::t!("lyrics.title"),
        text_r,
        &cx.style_w(t.text_secondary, W_SEMIBOLD),
    );
    if !u.lyrics.label.is_empty() {
        cx.c.text(
            &crate::ui::lyrics::label_text(&u.lyrics.label),
            text_r,
            &cx.style(t.text_secondary).align(Align::Right),
        );
    }
    cx.c.hline(lh.x, lh.bottom() - 1, lh.w, t.line);
    crate::ui::lyrics::paint(cx, l.text, &u.lyrics);
}

/// Chapter starts of the playing track as fractions of its length, for the
/// seekbar's gaps (Faz 24; the start of the track has none).
fn chapter_fracs(m: &Model) -> Vec<f32> {
    let Some(n) = m.now.as_ref().filter(|n| n.duration_ms > 0) else {
        return Vec::new();
    };
    m.chapters()
        .iter()
        .filter(|c| c.start_ms > 0 && c.start_ms < n.duration_ms)
        .map(|c| c.start_ms as f32 / n.duration_ms as f32)
        .collect()
}

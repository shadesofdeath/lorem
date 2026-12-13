//! Paints the main window from the model, the UI state and the frame geometry.

use super::art;
use super::draw::Ctx;
use super::frame::{right_status_text, tab_labels, Frame};
use super::hit::Hit;
use super::state::UiState;
use super::widgets::listview::{self, ListStyle, ListView, ScrollState};
use super::widgets::toolbar::{self, BtnState, ThumbState, ToolbarView};
use super::widgets::{menubar, props, statusbar, tabs};
use crate::app::model::{Model, PlayStatus};
use crate::sys::d2d::{Canvas, PixelImage};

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

    // Toolbar.
    let enabled = button_enabled(m);
    let mut buttons = [BtnState::Normal; 6];
    for (i, b) in buttons.iter_mut().enumerate() {
        *b = if !enabled.get(i).copied().unwrap_or(false) {
            BtnState::Disabled
        } else if u.pressed == Hit::Button(i) && u.hover == Hit::Button(i) {
            BtnState::Pressed
        } else if u.hover == Hit::Button(i) && u.pressed == Hit::None {
            BtnState::Hover
        } else {
            BtnState::Normal
        };
    }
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
        focused_button: u.focused_button.filter(|_| u.window_focused),
        combo_text: order_label,
        combo_hover: u.hover == Hit::Combo,
        combo_open: u.combo_open,
        combo_focus: u.combo_focused && u.window_focused,
        seek_frac,
        seek: thumb(Hit::Seek, u.seek_drag.is_some(), seek_enabled),
        volume_frac: volume_frac(m.volume_db),
        volume: thumb(Hit::Volume, u.volume_drag, true),
    };
    toolbar::draw(&cx, f.chrome.toolbar, &f.toolbar, &tv);

    // Body.
    c.fill(f.chrome.body, t.chrome_bg);
    if let Some(a) = &f.a {
        c.fill(a.side, t.chrome_bg);
        art::draw_panel(&cx, a.art, a.art_image, u.art.as_ref());
        let sel_tracks: Vec<&crate::library::track::TrackInfo> = m
            .active_playlist()
            .map(|p| {
                p.selected()
                    .into_iter()
                    .filter_map(|i| p.items.get(i))
                    .filter_map(|id| m.track(*id))
                    .map(|a| a.as_ref())
                    .collect()
            })
            .unwrap_or_default();
        let rows = props::rows(&sel_tracks);
        props::draw(&cx, a.props, &rows, u.props_scroll);
    }

    // Tabs.
    let tl = tab_labels(m);
    let tab_hover = match u.hover {
        Hit::Tab(i) => Some(i),
        _ => None,
    };
    tabs::draw(
        &cx,
        tabs::TabStyle::A,
        f.tab_strip,
        &f.tabs,
        &tl,
        m.active,
        tab_hover,
    );
    if let Some(r) = u.rename_rect {
        c.fill(r, t.control_bg);
    }

    // Playlist frame: left, right and bottom borders (the tab strip line is the top).
    let lf = f.list_frame;
    c.vline(lf.x, lf.y, lf.h, t.line);
    c.vline(lf.right() - 1, lf.y, lf.h, t.line);
    c.hline(lf.x, lf.bottom() - 1, lf.w, t.line);

    if let Some(cache) = u.lists.get(m.active) {
        let cols = u.columns();
        let no_art = |_k: u64| -> Option<&PixelImage> { None };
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
            style: ListStyle {
                group: listview::GroupStyle::A,
                scrollbar_w: 17,
                thin_scrollbar: false,
                secondary_numbers: t.dark,
            },
            active: u.list_active(),
            hover_row,
            header_hover,
            header_pressed,
            sort,
            scroll: if u.scroll_drag {
                ScrollState::Drag
            } else if u.hover == Hit::ScrollThumb {
                ScrollState::Hover
            } else {
                ScrollState::Normal
            },
            insert_mark: u.insert_mark,
            header_insert: u.header_insert,
            art: &no_art,
        };
        listview::draw_header(&cx, f.header, &v);
        listview::draw_rows(&cx, f.rows, &v);
        let scroll = p.map(|p| p.scroll_y).unwrap_or(0);
        let thumb = listview::thumb_rect(
            f.scrollbar,
            cache.groups.total_height(),
            f.rows.h,
            scroll,
            false,
            u.scale,
        );
        listview::draw_scrollbar(&cx, f.scrollbar, thumb, v.scroll);
    }

    // Status bar.
    if let (Some(sr), Some(sl)) = (f.chrome.status, &f.status) {
        let left = match &u.message {
            Some((msg, _)) => msg.clone(),
            None => super::fmt::status_left(m),
        };
        let right = right_status_text(m, u);
        statusbar::draw(
            &cx,
            sr,
            sl,
            &statusbar::StatusView {
                left: &left,
                right: &right,
                progress: u.progress.as_deref(),
                grip: !u.maximized,
            },
        );
    }
}

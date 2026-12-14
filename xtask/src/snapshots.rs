//! `cargo xtask snapshots <dir> [filter|--golden]` — renders the §20.4 review matrix
//! (`--golden`: only the images kept in `tests/golden/`), plus scripted snapshots
//! that drive the input controller with real mouse / keyboard sequences.

use lorem::app::args;
use lorem::app::commands::Cmd;
use lorem::app::controller::Controller;
use lorem::config::settings::AppearanceSettings;
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::sys::window::{Mods, MouseButton};
use lorem::ui::snapshot::{matrix_opts, GOLDEN, MATRIX};
use std::path::Path;

type Script = fn(&mut Controller, &Gfx);
/// The appearance a `SCHEMES` entry is drawn with (Faz 42).
type Scheme = fn() -> AppearanceSettings;

const CTRL: Mods = Mods {
    ctrl: true,
    shift: false,
    alt: false,
};
const SHIFT: Mods = Mods {
    ctrl: false,
    shift: true,
    alt: false,
};

fn click(c: &mut Controller, g: &Gfx, x: i32, y: i32, mods: Mods) {
    c.mouse_move(g, x, y, mods);
    c.mouse_down(g, MouseButton::Left, x, y, mods, false);
    c.mouse_up(g, MouseButton::Left, x, y, mods);
}

fn right_click(c: &mut Controller, g: &Gfx, x: i32, y: i32) {
    c.mouse_down(g, MouseButton::Right, x, y, Mods::NONE, false);
    c.mouse_up(g, MouseButton::Right, x, y, Mods::NONE);
}

/// Y of item `i` in the first group at 1280×769.
fn row(i: i32) -> i32 {
    129 + 19 * i
}

fn ctrl_shift_selection(c: &mut Controller, g: &Gfx) {
    click(c, g, 700, row(1), Mods::NONE);
    click(c, g, 700, row(3), CTRL);
    click(c, g, 700, row(5), SHIFT);
    click(c, g, 700, row(8), CTRL);
    c.mouse_move(g, 700, 600, Mods::NONE);
}

fn wheel_scrolled(c: &mut Controller, g: &Gfx) {
    for _ in 0..3 {
        c.wheel(g, -120, 700, 400, Mods::NONE);
    }
    c.mouse_move(g, 700, 400, Mods::NONE);
}

fn end_key(c: &mut Controller, g: &Gfx) {
    c.key_down(g, 0x23, Mods::NONE, false);
}

fn splitters_dragged(c: &mut Controller, g: &Gfx) {
    c.mouse_down(g, MouseButton::Left, 262, 400, Mods::NONE, false);
    c.mouse_move(g, 332, 400, Mods::NONE);
    c.mouse_up(g, MouseButton::Left, 332, 400, Mods::NONE);
    let hs = c.f.a.as_ref().map(|a| a.hsplit).unwrap_or_default();
    c.mouse_down(g, MouseButton::Left, 100, hs.y + 2, Mods::NONE, false);
    c.mouse_move(g, 100, hs.y + 62, Mods::NONE);
    c.mouse_up(g, MouseButton::Left, 100, hs.y + 62, Mods::NONE);
    c.mouse_move(g, 700, 700, Mods::NONE);
}

fn second_tab(c: &mut Controller, g: &Gfx) {
    let r = c.f.tabs.get(1).copied().unwrap_or_default();
    click(c, g, r.x + r.w / 2, r.y + r.h / 2, Mods::NONE);
    c.mouse_move(g, 700, 700, Mods::NONE);
}

fn button_focus(c: &mut Controller, g: &Gfx) {
    c.key_down(g, 0x09, Mods::NONE, false);
    c.key_down(g, 0x27, Mods::NONE, false);
}

fn combo_focus(c: &mut Controller, g: &Gfx) {
    c.key_down(g, 0x09, SHIFT, false);
}

fn queued(c: &mut Controller, g: &Gfx) {
    for r in [6, 8, 4] {
        right_click(c, g, 700, row(r));
        let item = c
            .menu
            .as_ref()
            .and_then(|m| m.stack.levels.first())
            .and_then(|l| l.layout.items.get(1))
            .copied()
            .unwrap_or_default();
        click(c, g, item.x + 30, item.y + 5, Mods::NONE);
    }
    c.mouse_move(g, 700, 700, Mods::NONE);
}

fn stop_button(c: &mut Controller, g: &Gfx) {
    let b = c.f.toolbar.buttons[0];
    click(c, g, b.x + 12, b.y + 11, Mods::NONE);
    c.mouse_move(g, 700, 700, Mods::NONE);
}

/// Phase 5: rows 1–2 selected and dragged (button still down) to the gap after row 6.
fn row_drag(c: &mut Controller, g: &Gfx) {
    click(c, g, 700, row(1), Mods::NONE);
    click(c, g, 700, row(2), SHIFT);
    c.mouse_move(g, 700, row(1), Mods::NONE);
    c.mouse_down(g, MouseButton::Left, 700, row(1), Mods::NONE, false);
    c.mouse_move(g, 700, row(1) + 10, Mods::NONE);
    c.mouse_move(g, 700, row(6) + 5, Mods::NONE);
}

/// Phase 5: the same drag released — the rows moved.
fn rows_moved(c: &mut Controller, g: &Gfx) {
    row_drag(c, g);
    c.mouse_up(g, MouseButton::Left, 700, row(6) + 5, Mods::NONE);
    c.mouse_move(g, 700, 700, Mods::NONE);
}

/// Phase 5: the Album header dragged before Artist (button still down).
fn header_drag(c: &mut Controller, g: &Gfx) {
    let cols = lorem::ui::widgets::listview::layout_columns(c.f.header, c.u.columns(), c.u.scale);
    let album = cols.get(4).map(|(_, r)| *r).unwrap_or_default();
    let artist = cols.get(3).map(|(_, r)| *r).unwrap_or_default();
    let y = album.y + album.h / 2;
    c.mouse_move(g, album.x + album.w / 2, y, Mods::NONE);
    c.mouse_down(
        g,
        MouseButton::Left,
        album.x + album.w / 2,
        y,
        Mods::NONE,
        false,
    );
    c.mouse_move(g, album.x + album.w / 2 - 20, y, Mods::NONE);
    c.mouse_move(g, artist.x + 12, y, Mods::NONE);
}

/// Phase 5: Date, Codec and Bitrate shown; Artist narrowed by its divider.
fn more_columns(c: &mut Controller, g: &Gfx) {
    use lorem::ui::widgets::listview::Col;
    for col in [Col::Date, Col::Codec, Col::Bitrate] {
        if let Some(k) = Col::OPTIONAL.iter().position(|&o| o == col) {
            c.exec(g, Cmd::ToggleColumn(k as u8));
        }
    }
    let cols = lorem::ui::widgets::listview::layout_columns(c.f.header, c.u.columns(), c.u.scale);
    let artist = cols.get(3).map(|(_, r)| *r).unwrap_or_default();
    let (x, y) = (artist.right() - 1, artist.y + artist.h / 2);
    c.mouse_move(g, x, y, Mods::NONE);
    c.mouse_down(g, MouseButton::Left, x, y, Mods::NONE, false);
    c.mouse_move(g, x - 50, y, Mods::NONE);
    c.mouse_up(g, MouseButton::Left, x - 50, y, Mods::NONE);
    c.mouse_move(g, 700, 700, Mods::NONE);
}

/// Faz 44: the demo tracks with tempo and key, BPM and Key columns shown.
fn bpm_key_columns(c: &mut Controller, g: &Gfx) {
    use lorem::ui::widgets::listview::Col;
    const BPMS: [f32; 6] = [128.0, 92.4, 174.0, 120.0, 86.1, 140.0];
    const KEYS: [&str; 6] = ["Am", "C", "F#m", "Eb", "", "G"];
    let ids: Vec<u32> =
        c.m.active_playlist()
            .map(|p| p.items.clone())
            .unwrap_or_default();
    for (i, id) in ids.into_iter().enumerate() {
        let Some(t) = c.m.store.get(id) else {
            continue;
        };
        let mut t = lorem::library::track::TrackInfo::clone(t);
        if i % 7 != 6 {
            t.bpm = Some(BPMS[i % 6]);
            t.key = KEYS[(i + i / 6) % 6].into();
        }
        c.m.store.upsert(t);
    }
    c.u.invalidate_lists();
    for col in [Col::Bpm, Col::Key] {
        if let Some(k) = Col::OPTIONAL.iter().position(|&o| o == col) {
            c.exec(g, Cmd::ToggleColumn(k as u8));
        }
    }
    c.mouse_move(g, 700, 700, Mods::NONE);
}

/// Faz 44: the header menu with BPM and Key checked.
fn bpm_key_header_menu(c: &mut Controller, g: &Gfx) {
    bpm_key_columns(c, g);
    right_click(c, g, 500, 88);
}

/// Faz 46: a ReplayGain scan's true peak and loudness range on the demo tracks
/// (one never scanned), with the True peak and LRA columns shown.
fn loudness_columns(c: &mut Controller, g: &Gfx) {
    use lorem::ui::widgets::listview::Col;
    let ids: Vec<u32> =
        c.m.active_playlist()
            .map(|p| p.items.clone())
            .unwrap_or_default();
    for (i, id) in ids.into_iter().enumerate() {
        let Some(t) = c.m.store.get(id) else {
            continue;
        };
        let mut t = lorem::library::track::TrackInfo::clone(t);
        if i % 7 != 5 {
            let f = (i % 6) as f32;
            t.true_peak = Some(0.48 - f * 0.37);
            t.lra = Some(4.2 + f * 1.3);
            t.album_true_peak = Some(0.61);
            t.album_lra = Some(7.9);
        }
        c.m.store.upsert(t);
    }
    c.u.invalidate_lists();
    for col in [Col::TruePeak, Col::Lra] {
        if let Some(k) = Col::OPTIONAL.iter().position(|&o| o == col) {
            c.exec(g, Cmd::ToggleColumn(k as u8));
        }
    }
    c.mouse_move(g, 700, 700, Mods::NONE);
}

/// Faz 46: the header menu with True peak and LRA checked.
fn loudness_header_menu(c: &mut Controller, g: &Gfx) {
    loudness_columns(c, g);
    right_click(c, g, 500, 88);
}

/// Phase 5: the header menu after showing Date (checked).
fn header_menu(c: &mut Controller, g: &Gfx) {
    use lorem::ui::widgets::listview::Col;
    if let Some(k) = Col::OPTIONAL.iter().position(|&o| o == Col::Date) {
        c.exec(g, Cmd::ToggleColumn(k as u8));
    }
    right_click(c, g, 500, 88);
}

/// Faz 20: a custom layout with compact rows: art over lyrics on the left,
/// properties on the right, no library.
fn custom_compact(c: &mut Controller, g: &Gfx) {
    use lorem::ui::layout_c::{Density, Panel, Spec};
    c.apply_custom_layout(
        g,
        Spec {
            left: [Some(Panel::Art), Some(Panel::Lyrics)],
            right: [Some(Panel::Properties), None],
            density: Density::Compact,
        },
    );
    c.take_effects();
}

/// Faz 20: the custom layout with only the library on the right.
fn custom_library_right(c: &mut Controller, g: &Gfx) {
    use lorem::ui::layout_c::{Density, Panel, Spec};
    c.apply_custom_layout(
        g,
        Spec {
            left: [None, None],
            right: [None, Some(Panel::Library)],
            density: Density::Detailed,
        },
    );
    c.take_effects();
}

/// Faz 20: the playlist alone (compact rows).
fn custom_playlist_only(c: &mut Controller, g: &Gfx) {
    use lorem::ui::layout_c::{Density, Spec};
    c.apply_custom_layout(g, Spec::playlist_only(Density::Compact));
    c.take_effects();
}

/// Faz 32b: the filter panel down the left, art over properties on the right.
fn filter_layout(c: &mut Controller, g: &Gfx) {
    use lorem::ui::layout_c::{Density, Panel, Spec};
    c.apply_custom_layout(
        g,
        Spec {
            left: [Some(Panel::Filter), None],
            right: [Some(Panel::Art), Some(Panel::Properties)],
            density: Density::Detailed,
        },
    );
    c.take_effects();
}

/// Centre of the row of filter list `list` that shows `label` (row 0: All).
fn filter_row(c: &Controller, list: usize, label: &str) -> Option<(i32, i32)> {
    use lorem::ui::widgets::facets;
    let area = c.f.filter()?;
    let rects = facets::layout(area, &c.u.filter, c.u.scale);
    let r = rects.get(list)?;
    let l = c.u.filter.lists.get(list)?;
    let row = (0..l.rows()).find(|&i| l.label(i) == label)?;
    let rh = lorem::geom::px(facets::ROW_H, c.u.scale);
    let y = r.rows.y + row as i32 * rh + rh / 2 - l.scroll;
    (y < r.rows.bottom()).then_some((r.rows.x + r.rows.w / 3, y))
}

fn filter_header(c: &Controller, list: usize) -> Option<(i32, i32)> {
    use lorem::ui::widgets::facets;
    let area = c.f.filter()?;
    let r = *facets::layout(area, &c.u.filter, c.u.scale).get(list)?;
    Some((r.header.x + r.header.w / 3, r.header.y + r.header.h / 2))
}

fn filter_click(c: &mut Controller, g: &Gfx, list: usize, label: &str, mods: Mods) {
    if let Some((x, y)) = filter_row(c, list, label) {
        click(c, g, x, y, mods);
    }
}

/// Two genres and an album artist picked: "Library Selection" shows their
/// tracks; the mouse rests on another album artist.
fn filter_selected(c: &mut Controller, g: &Gfx) {
    filter_layout(c, g);
    filter_click(c, g, 0, "Jazz", Mods::NONE);
    filter_click(c, g, 0, "Electronic", CTRL);
    filter_click(c, g, 1, "Halvard Trio", Mods::NONE);
    if let Some((x, y)) = filter_row(c, 1, "Ilse Corva") {
        c.mouse_move(g, x, y, Mods::NONE);
    }
    c.take_effects();
}

/// The Turkish texts: a genre picked, the tracks without an album listed.
fn filter_turkish(c: &mut Controller, g: &Gfx) {
    filter_layout(c, g);
    filter_click(c, g, 0, "Jazz", Mods::NONE);
    c.take_effects();
}

/// A library without tracks.
fn filter_empty(c: &mut Controller, g: &Gfx) {
    c.m.store = lorem::library::store::TrackStore::new();
    filter_layout(c, g);
}

/// The header menu of the album artist list (fields, Add / Remove list).
fn filter_header_menu(c: &mut Controller, g: &Gfx) {
    filter_layout(c, g);
    filter_click(c, g, 0, "Dream Pop", Mods::NONE);
    if let Some((x, y)) = filter_header(c, 1) {
        right_click(c, g, x, y);
        c.mouse_move(g, x + 60, y + 50, Mods::NONE);
    }
}

/// The row menu (Play, Send / Add to the current playlist, Send to a new one).
fn filter_row_menu(c: &mut Controller, g: &Gfx) {
    filter_layout(c, g);
    if let Some((x, y)) = filter_row(c, 0, "Post-Rock") {
        right_click(c, g, x, y);
    }
}

/// The panel at its smallest (96 px over the properties, 800×469): under the
/// search box only the focused list shows (the album artists, reached with Tab
/// from the genres), two whole rows of it.
fn filter_smallest(c: &mut Controller, g: &Gfx) {
    use lorem::ui::layout_c::{Density, Panel, Spec};
    c.u.c.left_top_h = 1;
    c.apply_custom_layout(
        g,
        Spec {
            left: [Some(Panel::Filter), Some(Panel::Properties)],
            right: [None, None],
            density: Density::Detailed,
        },
    );
    if let Some((x, y)) = filter_header(c, 0) {
        click(c, g, x, y, Mods::NONE);
    }
    c.key_down(g, 0x09, Mods::NONE, false);
    // Down twice: the second album artist, scrolled into view by whole rows.
    c.key_down(g, 0x28, Mods::NONE, false);
    c.key_down(g, 0x28, Mods::NONE, false);
    c.take_effects();
}

/// Faz 32c: a click on the search box, then `text` typed and rested on.
fn filter_type(c: &mut Controller, g: &Gfx, text: &str) {
    use lorem::ui::widgets::facets;
    let Some(area) = c.f.filter() else {
        return;
    };
    let b = facets::search_box(area, c.u.scale);
    let (x, y) = (b.icon.x + 2, b.icon.y + b.icon.h / 2);
    click(c, g, x, y, Mods::NONE);
    c.filter_search_changed(text);
    // Enter fills at once and gives the keyboard to the lists; a click gives it
    // back to the box.
    c.filter_search_commit(g);
    click(c, g, x, y, Mods::NONE);
}

/// The search box narrows the lists ("window": two titles), focused.
fn filter_search(c: &mut Controller, g: &Gfx) {
    filter_layout(c, g);
    filter_type(c, g, "window");
    c.take_effects();
}

/// A search nothing matches: the lists are empty and say so.
fn filter_no_match(c: &mut Controller, g: &Gfx) {
    filter_layout(c, g);
    filter_type(c, g, "zzz");
    if let Some((x, y)) = filter_header(c, 0) {
        click(c, g, x, y, Mods::NONE);
    }
    c.take_effects();
}

/// The smallest panel with a search under way.
fn filter_smallest_search(c: &mut Controller, g: &Gfx) {
    filter_smallest(c, g);
    filter_type(c, g, "quiet");
    c.take_effects();
}

/// Composers (Faz 32c; the demo tracks have none, so some are given here): the
/// album list shows composers, one picked.
fn filter_composer(c: &mut Controller, g: &Gfx) {
    use lorem::library::facets::Field;
    let given = [
        ("Northern Static", "Iver Holm; Ada Brook"),
        ("Mara Velden", "Mara Velden"),
        ("The Quiet Engines", "Tomas Rehn"),
        ("Halvard Trio", "Halvard Lund; Ada Brook"),
    ];
    let tracks: Vec<lorem::library::track::TrackInfo> =
        c.m.store
            .iter()
            .filter_map(|t| {
                let (_, composer) = given.iter().find(|(a, _)| *a == t.album_artist)?;
                let mut t = (**t).clone();
                t.composer = (*composer).to_string();
                Some(t)
            })
            .collect();
    for t in tracks {
        c.m.store.upsert(t);
    }
    filter_layout(c, g);
    if let Some((x, y)) = filter_header(c, 2) {
        click(c, g, x, y, Mods::NONE);
    }
    if let Some(i) = Field::ALL.iter().position(|f| *f == Field::Composer) {
        c.exec(g, Cmd::FilterField(i as u8));
    }
    filter_click(c, g, 2, "Ada Brook", Mods::NONE);
    c.take_effects();
}

/// Faz 32: the visualization panels with other options (their context menus):
/// 64 bars without held peaks, a 90 dB meter, a 120 dB spectrogram, the
/// oscilloscope's left and right over 40 ms.
fn vis_options(c: &mut Controller, g: &Gfx) {
    use lorem::ui::vis::{VisCmd, VisKind};
    for cmd in [
        VisCmd::Bars(64),
        VisCmd::SpectrumPeaks,
        VisCmd::Range(VisKind::PeakMeter, 90),
        VisCmd::Range(VisKind::Spectrogram, 120),
        VisCmd::ScopeStereo(true),
        VisCmd::ScopeSpan(40),
    ] {
        c.exec(g, Cmd::Vis(cmd));
    }
    c.prime_vis();
    c.take_effects();
}

/// Faz 32: a DSD stream sent as DoP: the panels' note.
fn vis_dop(c: &mut Controller, _g: &Gfx) {
    c.u.vis.reset();
    c.u.vis.mode = lorem::ui::vis::Mode::Dop;
}

/// Faz 19: a user-defined column (year and disc, right-aligned) at the end.
fn custom_column(c: &mut Controller, g: &Gfx) {
    c.save_custom_column(
        None,
        "Year \u{00B7} Disc",
        "{date:year}{if totaldiscs > 1} \u{00B7} CD{discnumber}{end}",
        lorem::playlist::columns::ColumnAlign::Right,
    );
    c.mouse_move(g, 700, 700, Mods::NONE);
}

/// Faz 19: the header menu of a user-defined column (Edit / Delete).
fn custom_header_menu(c: &mut Controller, g: &Gfx) {
    c.save_custom_column(
        None,
        "Year",
        "{date:year}",
        lorem::playlist::columns::ColumnAlign::Right,
    );
    let cols = lorem::ui::widgets::listview::layout_columns(c.f.header, c.u.columns(), c.u.scale);
    if let Some((_, r)) = cols.last() {
        right_click(c, g, r.x + r.w / 2, r.y + r.h / 2);
    }
}

/// Phase 5: the first tab dragged past the second (released).
fn tab_dragged(c: &mut Controller, g: &Gfx) {
    let a = c.f.tabs.first().copied().unwrap_or_default();
    let b = c.f.tabs.get(1).copied().unwrap_or_default();
    let y = a.y + a.h / 2;
    c.mouse_move(g, a.x + a.w / 2, y, Mods::NONE);
    c.mouse_down(g, MouseButton::Left, a.x + a.w / 2, y, Mods::NONE, false);
    c.mouse_move(g, a.x + a.w / 2 + 10, y, Mods::NONE);
    c.mouse_move(g, b.x + b.w * 3 / 4, y, Mods::NONE);
    c.mouse_up(g, MouseButton::Left, b.x + b.w * 3 / 4, y, Mods::NONE);
    c.mouse_move(g, 700, 700, Mods::NONE);
}

/// Clicks the header cell of `col` `times` times.
fn click_header(c: &mut Controller, g: &Gfx, col: lorem::ui::widgets::listview::Col, times: usize) {
    use lorem::ui::widgets::listview::layout_columns;
    let cells = layout_columns(c.f.header, c.u.columns(), c.u.scale);
    let Some((_, r)) = cells.into_iter().find(|(k, _)| *k == col) else {
        return;
    };
    let (x, y) = (r.x + r.w / 2, r.y + r.h / 2);
    for _ in 0..times {
        c.mouse_move(g, x, y, Mods::NONE);
        c.mouse_down(g, MouseButton::Left, x, y, Mods::NONE, false);
        c.mouse_up(g, MouseButton::Left, x, y, Mods::NONE);
    }
    c.mouse_move(g, 700, 700, Mods::NONE);
}

/// Phase 5: header click sorted the playlist by artist (ascending indicator).
fn sorted_by_artist(c: &mut Controller, g: &Gfx) {
    click_header(c, g, lorem::ui::widgets::listview::Col::Artist, 1);
}

/// Phase 5: second click on Title: descending.
fn sorted_by_title_desc(c: &mut Controller, g: &Gfx) {
    click_header(c, g, lorem::ui::widgets::listview::Col::Title, 2);
}

/// Phase 14: a newer release found by the update check (§16).
fn update_notice(c: &mut Controller, g: &Gfx) {
    c.set_update_notice(g, Some("Update available: v0.2.0".into()));
}

/// Phase 14: the pointer over the update notice (`accent.hover`, hand cursor).
fn update_notice_hover(c: &mut Controller, g: &Gfx) {
    update_notice(c, g);
    if let Some(n) = c.f.status.as_ref().map(|s| s.notice) {
        c.mouse_move(g, n.x + n.w / 2, n.y + n.h / 2, Mods::NONE);
    }
}

/// Faz 18: the pointer over the volume slider (the thumb's dot grows).
fn volume_hover(c: &mut Controller, g: &Gfx) {
    let r = c.f.toolbar.volume;
    c.mouse_move(g, r.x + r.w / 2, r.y + r.h / 2, Mods::NONE);
}

/// Faz 18: a slider pressed and dragged, the button still down (the thumb's
/// dot shrinks, `accent.pressed`).
fn slider_drag(c: &mut Controller, g: &Gfx, r: lorem::geom::Rect, from: i32, to: i32) {
    let y = r.y + r.h / 2;
    c.mouse_move(g, r.x + from, y, Mods::NONE);
    c.mouse_down(g, MouseButton::Left, r.x + from, y, Mods::NONE, false);
    c.mouse_move(g, r.x + to, y, Mods::NONE);
}

fn seek_drag(c: &mut Controller, g: &Gfx) {
    let r = c.f.toolbar.seek;
    slider_drag(c, g, r, r.w / 3, r.w / 2);
}

fn volume_drag(c: &mut Controller, g: &Gfx) {
    let r = c.f.toolbar.volume;
    slider_drag(c, g, r, r.w / 2, r.w / 3);
}

// ----- Faz 35: the album grid ---------------------------------------------

/// Centre of tile `i`'s cover in the grid at `place`.
fn grid_tile(
    c: &Controller,
    place: lorem::ui::widgets::albumgrid::Place,
    i: usize,
) -> Option<(i32, i32)> {
    use lorem::ui::widgets::albumgrid as gw;
    let area = c.f.grid_area(place)?;
    let r = gw::layout(area, c.u.grid.size, c.u.scale);
    let cr = r.cover_rect(i, c.u.grid.scroll[place.index()]);
    Some((cr.x + cr.w / 2, cr.y + cr.h / 2))
}

fn grid_click(
    c: &mut Controller,
    g: &Gfx,
    place: lorem::ui::widgets::albumgrid::Place,
    i: usize,
    mods: Mods,
) {
    if let Some((x, y)) = grid_tile(c, place, i) {
        click(c, g, x, y, mods);
    }
}

/// The album grid panel down the left (one cover per row), art over the
/// properties on the right; `left_w` wide.
fn grid_panel_at(c: &mut Controller, g: &Gfx, left_w: i32) {
    use lorem::ui::layout_c::{Density, Panel, Spec};
    c.u.c.left_w = left_w;
    c.apply_custom_layout(
        g,
        Spec {
            left: [Some(Panel::AlbumGrid), None],
            right: [Some(Panel::Art), Some(Panel::Properties)],
            density: Density::Detailed,
        },
    );
    c.take_effects();
}

fn grid_panel(c: &mut Controller, g: &Gfx) {
    use lorem::ui::widgets::albumgrid::Place;
    grid_panel_at(c, g, lorem::ui::layout_c::LEFT_DEFAULT);
    grid_click(c, g, Place::Panel, 1, Mods::NONE);
    c.mouse_move(g, 700, 600, Mods::NONE);
    c.take_effects();
}

/// The narrowest column (180 px), small tiles.
fn grid_panel_narrow(c: &mut Controller, g: &Gfx) {
    grid_panel_at(c, g, lorem::ui::layout_c::COL_MIN);
    c.exec(g, Cmd::GridSize(0));
    c.take_effects();
}

/// The panel in a wide right column: several covers per row.
fn grid_panel_wide(c: &mut Controller, g: &Gfx) {
    use lorem::ui::layout_c::{Density, Panel, Spec, COL_MAX};
    c.u.c.right_w = COL_MAX;
    c.apply_custom_layout(
        g,
        Spec {
            left: [Some(Panel::Library), None],
            right: [Some(Panel::AlbumGrid), None],
            density: Density::Compact,
        },
    );
    c.exec(g, Cmd::GridSize(0));
    c.take_effects();
}

/// View › Album grid with two albums selected and the mouse over a third.
fn grid_center(c: &mut Controller, g: &Gfx) {
    use lorem::ui::widgets::albumgrid::Place;
    c.exec(g, Cmd::AlbumGrid);
    c.take_effects();
    grid_click(c, g, Place::Center, 1, Mods::NONE);
    grid_click(c, g, Place::Center, 3, CTRL);
    if let Some((x, y)) = grid_tile(c, Place::Center, 6) {
        c.mouse_move(g, x, y, Mods::NONE);
    }
    c.take_effects();
}

/// The centre view as it opens (nothing selected).
fn grid_center_plain(c: &mut Controller, g: &Gfx) {
    c.exec(g, Cmd::AlbumGrid);
    c.mouse_move(g, 640, 758, Mods::NONE);
    c.take_effects();
}

/// Small tiles, sorted by year.
fn grid_small_year(c: &mut Controller, g: &Gfx) {
    c.exec(g, Cmd::AlbumGrid);
    c.exec(g, Cmd::GridSize(0));
    c.exec(g, Cmd::GridSort(2));
    c.mouse_move(g, 640, 758, Mods::NONE);
    c.take_effects();
}

/// The menu of a tile with Sort by open.
fn grid_menu(c: &mut Controller, g: &Gfx) {
    use lorem::ui::widgets::albumgrid::Place;
    c.exec(g, Cmd::AlbumGrid);
    c.take_effects();
    let Some((x, y)) = grid_tile(c, Place::Center, 2) else {
        return;
    };
    right_click(c, g, x, y);
    // "Sort by": the fifth item (Play, separator, Add, Send, Explorer, separator).
    let item = c.menu.as_ref().and_then(|om| {
        let level = om.stack.levels.first()?;
        let k = level
            .menu
            .items
            .iter()
            .position(|i| matches!(i.action, lorem::ui::menu::Action::Submenu(_)))?;
        level.layout.items.get(k).copied()
    });
    if let Some(r) = item {
        c.mouse_move(g, r.x + r.w / 2, r.y + r.h / 2, Mods::NONE);
        c.timer(g, lorem::app::controller::TIMER_MENU);
    }
    c.take_effects();
}

/// A library without tracks.
fn grid_empty(c: &mut Controller, g: &Gfx) {
    c.m.store = lorem::library::store::TrackStore::new();
    // The library tree beside it empty too.
    let view = c.u.tree.view();
    c.set_tree_entries(view, &[]);
    c.exec(g, Cmd::AlbumGrid);
    c.take_effects();
}

/// The filter panel narrows the grid: a genre picked.
fn grid_filtered(c: &mut Controller, g: &Gfx) {
    use lorem::ui::layout_c::{Density, Panel, Spec};
    c.apply_custom_layout(
        g,
        Spec {
            left: [Some(Panel::Filter), None],
            right: [Some(Panel::Art), None],
            density: Density::Detailed,
        },
    );
    c.exec(g, Cmd::AlbumGrid);
    c.take_effects();
    filter_click(c, g, 0, "Jazz", Mods::NONE);
    c.mouse_move(g, 640, 758, Mods::NONE);
    c.take_effects();
}

/// The View menu with Album grid checked (Ctrl+G).
fn grid_view_menu(c: &mut Controller, g: &Gfx) {
    c.exec(g, Cmd::AlbumGrid);
    c.take_effects();
    let view = lorem::ui::widgets::menubar::index("View").unwrap_or(2);
    c.open_menubar(g, view, false);
    c.take_effects();
}

/// Turkish: the panel and the centre view side by side.
fn grid_turkish(c: &mut Controller, g: &Gfx) {
    use lorem::ui::widgets::albumgrid::Place;
    grid_panel_at(c, g, lorem::ui::layout_c::LEFT_DEFAULT);
    c.exec(g, Cmd::AlbumGrid);
    c.take_effects();
    grid_click(c, g, Place::Center, 0, Mods::NONE);
    c.mouse_move(g, 640, 758, Mods::NONE);
    c.take_effects();
}

/// The middle of playlist `pl`'s row in the playlist manager (Faz 40).
fn plman_row(c: &Controller, pl: usize) -> Option<(i32, i32)> {
    use lorem::ui::widgets::plman as pm;
    let area = c.f.manager()?;
    let r = pm::layout(area, c.u.plman.order.len(), c.u.scale);
    let rr = r.row_rect(c.u.plman.row_of(pl)?, c.u.plman.scroll);
    Some((rr.x + rr.w / 2, rr.y + rr.h / 2))
}

/// An autoplaylist "Jazz picks" (`genre IS jazz`, filled from the demo's
/// jazz tracks) next to Default; then Late Night is clicked active, the mouse
/// rests on Jazz's row.
fn plman_rows(c: &mut Controller, g: &Gfx) {
    c.create_autoplaylist(g, "Jazz picks", "genre IS jazz", "");
    let auto = c.m.active;
    let id = c.m.playlists[auto].file_id;
    let jazz: Vec<lorem::library::track::TrackInfo> =
        c.m.store
            .iter()
            .filter(|t| t.genre.eq_ignore_ascii_case("jazz"))
            .map(|t| (**t).clone())
            .collect();
    c.set_auto_contents(id, jazz);
    c.take_effects();
    let late = c.m.playlists.iter().position(|p| p.name == "Late Night");
    if let Some((x, y)) = late.and_then(|pl| plman_row(c, pl)) {
        click(c, g, x, y, Mods::NONE);
    }
    let jazz = c.m.playlists.iter().position(|p| p.name == "Jazz");
    if let Some((x, y)) = jazz.and_then(|pl| plman_row(c, pl)) {
        c.mouse_move(g, x, y, Mods::NONE);
    }
    c.take_effects();
}

/// The custom layout with the playlist manager over the library, `left_w`
/// wide.
fn plman_panel_at(c: &mut Controller, g: &Gfx, left_w: i32) {
    use lorem::ui::layout_c::{Density, Panel, Spec};
    c.u.c.left_w = left_w;
    c.apply_custom_layout(
        g,
        Spec {
            left: [Some(Panel::PlaylistManager), Some(Panel::Library)],
            right: [Some(Panel::Art), Some(Panel::Properties)],
            density: Density::Detailed,
        },
    );
    c.take_effects();
    plman_rows(c, g);
}

fn plman_panel(c: &mut Controller, g: &Gfx) {
    plman_panel_at(c, g, lorem::ui::layout_c::LEFT_DEFAULT);
}

/// The narrowest column (180 px).
fn plman_panel_narrow(c: &mut Controller, g: &Gfx) {
    plman_panel_at(c, g, lorem::ui::layout_c::COL_MIN);
}

/// View › Playlist manager (Ctrl+M) in layouts A and B: the docked pane.
fn plman_dock(c: &mut Controller, g: &Gfx) {
    c.exec(g, Cmd::PlaylistManager);
    c.take_effects();
    plman_rows(c, g);
}

/// The docked manager's menu with Sort by open.
fn plman_menu(c: &mut Controller, g: &Gfx) {
    plman_dock(c, g);
    plman_open_menu(c, g);
}

/// The menu of Jazz's row with Sort by open.
fn plman_open_menu(c: &mut Controller, g: &Gfx) {
    let jazz = c.m.playlists.iter().position(|p| p.name == "Jazz");
    let Some((x, y)) = jazz.and_then(|pl| plman_row(c, pl)) else {
        return;
    };
    c.mouse_move(g, x, y, Mods::NONE);
    right_click(c, g, x, y);
    let item = c.menu.as_ref().and_then(|om| {
        let level = om.stack.levels.first()?;
        let k = level
            .menu
            .items
            .iter()
            .position(|i| matches!(i.action, lorem::ui::menu::Action::Submenu(_)))?;
        level.layout.items.get(k).copied()
    });
    if let Some(r) = item {
        c.mouse_move(g, r.x + r.w / 2, r.y + r.h / 2, Mods::NONE);
        c.timer(g, lorem::app::controller::TIMER_MENU);
    }
    c.take_effects();
}

/// The custom layout's panel with its menu (Turkish base).
fn plman_panel_menu(c: &mut Controller, g: &Gfx) {
    plman_panel(c, g);
    plman_open_menu(c, g);
}

/// F2 on the active row: the rename box over its name.
fn plman_rename(c: &mut Controller, g: &Gfx) {
    plman_dock(c, g);
    c.exec(g, Cmd::RenamePlaylist);
    c.mouse_move(g, 900, 600, Mods::NONE);
    c.take_effects();
}

/// Three rows of Default dragged over Jazz's row: the drop target (the mouse
/// still held).
fn plman_drop(c: &mut Controller, g: &Gfx) {
    use lorem::ui::hit::Hit;
    c.exec(g, Cmd::PlaylistManager);
    c.take_effects();
    let rows = c.f.rows;
    let x = rows.x + rows.w / 2;
    let find = |c: &Controller, i: usize| {
        (rows.y..rows.bottom())
            .find(|&y| lorem::ui::hittest::hit_test(&c.m, &c.u, &c.f, x, y) == Hit::Row(i))
    };
    let (Some(y0), Some(y2)) = (find(c, 0), find(c, 2)) else {
        return;
    };
    click(c, g, x, y0 + 4, Mods::NONE);
    click(c, g, x, y2 + 4, SHIFT);
    let jazz = c.m.playlists.iter().position(|p| p.name == "Jazz");
    let Some((tx, ty)) = jazz.and_then(|pl| plman_row(c, pl)) else {
        return;
    };
    c.mouse_move(g, x, y0 + 4, Mods::NONE);
    c.mouse_down(g, MouseButton::Left, x, y0 + 4, Mods::NONE, false);
    c.mouse_move(g, x - 40, y0 + 20, Mods::NONE);
    c.mouse_move(g, tx, ty, Mods::NONE);
    c.take_effects();
}

/// The search box narrows the rows ("night").
fn plman_search(c: &mut Controller, g: &Gfx) {
    plman_dock(c, g);
    c.manager_search_changed("night");
    c.mouse_move(g, 900, 600, Mods::NONE);
    c.take_effects();
}

/// The View menu with Playlist manager checked (Ctrl+M).
fn plman_view_menu(c: &mut Controller, g: &Gfx) {
    c.exec(g, Cmd::PlaylistManager);
    c.take_effects();
    let view = lorem::ui::widgets::menubar::index("View").unwrap_or(2);
    c.open_menubar(g, view, false);
    c.take_effects();
}

/// (file name, matrix entry it starts from, script).
/// Faz 43: the playing demo track at `ms`.
fn at_ms(c: &mut Controller, ms: u64) {
    if let Some(n) = c.m.now.as_mut() {
        n.position_ms = ms;
    }
}

/// Faz 43: an A-B loop of the playing track (A alone without `b`), the
/// position inside it.
fn ab_loop(c: &mut Controller, a_ms: u64, b_ms: Option<u64>) {
    c.m.extras.ab = Some(lorem::app::playmodes::AbLoop {
        play: c.m.starts,
        a_ms,
        b_ms,
    });
    at_ms(c, a_ms + 23_000);
}

/// Faz 43: Playback ▸ the submenu labelled `key` open (hovered, after the
/// hover delay) with its item `item` hot.
fn playback_sub(c: &mut Controller, g: &Gfx, key: &'static str, item: usize, keyboard: bool) {
    c.open_menubar(g, 3, keyboard);
    let label = lorem::i18n::text(key);
    let r = c
        .menu
        .as_ref()
        .and_then(|m| {
            let lv = m.stack.levels.first()?;
            let i = lv.menu.items.iter().position(|it| it.label == label)?;
            lv.layout.items.get(i).copied()
        })
        .unwrap_or_default();
    c.mouse_move(g, r.x + 40, r.y + r.h / 2, Mods::NONE);
    c.timer(g, lorem::app::controller::TIMER_MENU);
    let r = c
        .menu
        .as_ref()
        .and_then(|m| m.stack.levels.get(1))
        .and_then(|l| l.layout.items.get(item))
        .copied()
        .unwrap_or_default();
    c.mouse_move(g, r.x + 40, r.y + r.h / 2, Mods::NONE);
}

fn ab_slider(c: &mut Controller, g: &Gfx) {
    ab_loop(c, 60_000, Some(150_000));
    c.mouse_move(g, 700, 700, Mods::NONE);
}

fn ab_only_a(c: &mut Controller, g: &Gfx) {
    ab_loop(c, 60_000, None);
    c.mouse_move(g, 700, 700, Mods::NONE);
}

/// The loop set through the commands: the status bar's message.
fn ab_message(c: &mut Controller, g: &Gfx) {
    at_ms(c, 60_000);
    c.exec(g, Cmd::AbSetA);
    at_ms(c, 150_000);
    c.exec(g, Cmd::AbSetB);
    at_ms(c, 83_000);
    c.mouse_move(g, 700, 700, Mods::NONE);
}

/// The loop near the track's ends (edge case: A at 0, B at the end).
fn ab_whole(c: &mut Controller, g: &Gfx) {
    let d = c.m.now.as_ref().map(|n| n.duration_ms).unwrap_or(0);
    ab_loop(c, 0, Some(d));
    c.mouse_move(g, 700, 700, Mods::NONE);
}

fn intro_on(c: &mut Controller, g: &Gfx) {
    c.m.extras.intro_scan = true;
    at_ms(c, 6_000);
    c.mouse_move(g, 700, 700, Mods::NONE);
}

fn menu_stop_after(c: &mut Controller, g: &Gfx) {
    lorem::app::playmodes::toggle_stop(&mut c.m, lorem::app::playmodes::StopMode::Album);
    c.m.extras.stop_on_error = true;
    playback_sub(c, g, "menu.playback.stop_after", 1, false);
}

fn menu_stop_after_keys(c: &mut Controller, g: &Gfx) {
    c.m.queue = vec![(0, 9)];
    lorem::app::playmodes::toggle_stop(&mut c.m, lorem::app::playmodes::StopMode::Queue);
    playback_sub(c, g, "menu.playback.stop_after", 2, true);
}

fn menu_ab(c: &mut Controller, g: &Gfx) {
    ab_loop(c, 60_000, Some(150_000));
    playback_sub(c, g, "menu.playback.ab_loop", 2, false);
}

fn menu_ab_keys(c: &mut Controller, g: &Gfx) {
    ab_loop(c, 60_000, None);
    playback_sub(c, g, "menu.playback.ab_loop", 1, true);
}

/// Edge case: a DoP track — the A-B items are unavailable.
fn menu_ab_dop(c: &mut Controller, g: &Gfx) {
    c.m.dsd = Some(lorem::audio::dop::DsdPath {
        token: 1,
        dsd_rate: 2_822_400,
        channels: 2,
        dop: true,
        rate: 176_400,
        fallback: None,
    });
    playback_sub(c, g, "menu.playback.ab_loop", 0, false);
}

/// Edge case: stopped — the A-B items are unavailable.
fn menu_ab_stopped(c: &mut Controller, g: &Gfx) {
    playback_sub(c, g, "menu.playback.ab_loop", 0, false);
}

fn menu_seek(c: &mut Controller, g: &Gfx) {
    c.m.extras.intro_scan = true;
    at_ms(c, 6_000);
    playback_sub(c, g, "menu.playback.seek", 3, false);
}

fn menu_seek_keys(c: &mut Controller, g: &Gfx) {
    playback_sub(c, g, "menu.playback.seek", 3, true);
}

/// Faz 41: the toolbar of `items` (large icons, labels) as Preferences sets it.
fn toolbar(
    c: &mut Controller,
    g: &Gfx,
    items: &[lorem::ui::tools::Tool],
    large: bool,
    labels: bool,
) {
    let toolbar = lorem::ui::tools::ToolbarConfig {
        items: items.to_vec(),
        large,
        labels,
    }
    .to_settings();
    let s = lorem::config::settings::Settings {
        toolbar,
        ..Default::default()
    };
    c.reapply_settings(g, &s, &[lorem::app::reapply::Reapply::Toolbar]);
    c.take_effects();
}

/// The toolbar button of `tool` (its centre).
fn tool_at(c: &Controller, tool: lorem::ui::tools::Tool) -> (i32, i32) {
    let t = &c.f.toolbar;
    let i = t.tools.iter().position(|x| *x == tool).unwrap_or(0);
    let r = t.buttons.get(i).copied().unwrap_or_default();
    (r.x + r.w / 2, r.y + r.h / 2)
}

/// Extra buttons: Play / Pause, Mute (on), Stop after current (on), A-B
/// loop, order cycle, Equalizer, Lyrics, Preferences; the mouse over Mute.
fn toolbar_extra(c: &mut Controller, g: &Gfx) {
    use lorem::ui::tools::Tool::*;
    toolbar(
        c,
        g,
        &[
            Stop,
            PlayPause,
            Previous,
            Next,
            Separator,
            Mute,
            StopAfterCurrent,
            AbLoop,
            OrderCycle,
            Separator,
            Seekbar,
            Separator,
            Equalizer,
            DspManager,
            Lyrics,
            Preferences,
            Separator,
            Volume,
        ],
        false,
        false,
    );
    c.exec(g, Cmd::Mute);
    c.exec(g, Cmd::StopAfterCurrent);
    c.take_effects();
    let (x, y) = tool_at(c, Mute);
    c.mouse_move(g, x, y, Mods::NONE);
    c.take_effects();
}

/// Large icons: the default items, Mute and the playlist buttons.
fn toolbar_large(c: &mut Controller, g: &Gfx) {
    use lorem::ui::tools::Tool::*;
    toolbar(
        c,
        g,
        &[
            Stop,
            Play,
            Pause,
            Previous,
            Next,
            Random,
            Separator,
            PreviousPlaylist,
            NextPlaylist,
            Separator,
            Order,
            Separator,
            Seekbar,
            Separator,
            Mute,
            Volume,
        ],
        true,
        false,
    );
}

/// Labels right of the icons; no seekbar, a flexible space before the volume.
fn toolbar_labels(c: &mut Controller, g: &Gfx) {
    use lorem::ui::tools::Tool::*;
    toolbar(
        c,
        g,
        &[
            PlayPause, Stop, Separator, Previous, Next, Separator, Search, AlbumGrid, MiniPlayer,
            Spacer, Volume,
        ],
        false,
        true,
    );
}

/// Large icons with labels and a seekbar.
fn toolbar_large_labels(c: &mut Controller, g: &Gfx) {
    use lorem::ui::tools::Tool::*;
    toolbar(
        c,
        g,
        &[
            Stop,
            PlayPause,
            Next,
            Separator,
            Seekbar,
            Separator,
            Equalizer,
            Preferences,
            Separator,
            Volume,
        ],
        true,
        true,
    );
}

/// View › Toolbar off.
fn toolbar_hidden(c: &mut Controller, g: &Gfx) {
    c.exec(g, Cmd::ToolbarVisible);
    c.take_effects();
}

/// Faz 41: File with Add location…, Load / Save playlist and Exit hidden
/// (the separators collapse).
fn menu_file_hidden(c: &mut Controller, g: &Gfx) {
    c.menu_hidden = [
        "file.add_location",
        "file.load_playlist",
        "file.save_playlist",
        "file.exit",
    ]
    .map(String::from)
    .to_vec();
    c.open_menubar(g, 0, false);
    c.take_effects();
}

/// The row menu without Add to queue, Send to, Convert and Organize.
fn menu_row_hidden(c: &mut Controller, g: &Gfx) {
    c.menu_hidden = [
        "row.add_to_queue",
        "row.send_to",
        "row.convert",
        "row.organize",
    ]
    .map(String::from)
    .to_vec();
    right_click(c, g, 700, row(5));
    c.take_effects();
}

pub const SCRIPTS: &[(&str, &str, Script)] = &[
    (
        "a-light-script-ctrl-shift",
        "a-light-playing",
        ctrl_shift_selection,
    ),
    (
        "a-dark-script-ctrl-shift",
        "a-dark-playing",
        ctrl_shift_selection,
    ),
    ("a-light-script-wheel", "a-light-playing", wheel_scrolled),
    ("a-light-script-end", "a-light-playing", end_key),
    ("a-dark-script-end", "a-dark-playing", end_key),
    (
        "a-light-script-splitters",
        "a-light-playing",
        splitters_dragged,
    ),
    ("a-light-script-tab", "a-light-playing", second_tab),
    ("a-light-script-btn-focus", "a-light-playing", button_focus),
    ("a-dark-script-btn-focus", "a-dark-playing", button_focus),
    ("a-light-script-combo-focus", "a-light-playing", combo_focus),
    ("a-dark-script-combo-focus", "a-dark-playing", combo_focus),
    ("a-light-script-queue", "a-light-playing", queued),
    ("a-dark-script-queue", "a-dark-playing", queued),
    ("a-light-script-stop", "a-light-playing", stop_button),
    ("a-light-script-row-drag", "a-light-playing", row_drag),
    ("a-dark-script-row-drag", "a-dark-playing", row_drag),
    ("a-light-script-rows-moved", "a-light-playing", rows_moved),
    ("a-light-script-header-drag", "a-light-playing", header_drag),
    ("a-dark-script-header-drag", "a-dark-playing", header_drag),
    ("a-light-script-columns", "a-light-playing", more_columns),
    ("a-dark-script-columns", "a-dark-playing", more_columns),
    ("a-light-script-header-menu", "a-light-playing", header_menu),
    // Faz 44: the BPM and Key columns.
    ("faz44-columns-light", "a-light-playing", bpm_key_columns),
    ("faz44-columns-dark", "a-dark-playing", bpm_key_columns),
    (
        "faz44-columns-tr-dark",
        "faz44-base-tr-dark",
        bpm_key_columns,
    ),
    (
        "faz44-columns-scale-1.5-light",
        "faz44-base-scale-1.5-light",
        bpm_key_columns,
    ),
    (
        "faz44-columns-header-menu-light",
        "a-light-playing",
        bpm_key_header_menu,
    ),
    // Faz 46: the True peak and LRA columns.
    ("faz46-columns-light", "a-light-playing", loudness_columns),
    ("faz46-columns-dark", "a-dark-playing", loudness_columns),
    (
        "faz46-columns-tr-dark",
        "faz44-base-tr-dark",
        loudness_columns,
    ),
    (
        "faz46-columns-scale-1.5-light",
        "faz44-base-scale-1.5-light",
        loudness_columns,
    ),
    (
        "faz46-columns-header-menu-light",
        "a-light-playing",
        loudness_header_menu,
    ),
    (
        "a-light-script-custom-column",
        "a-light-playing",
        custom_column,
    ),
    (
        "a-dark-script-custom-column",
        "a-dark-playing",
        custom_column,
    ),
    (
        "b-dark-script-custom-column",
        "b-dark-playing",
        custom_column,
    ),
    ("c-light-script-compact", "c-light-playing", custom_compact),
    ("c-light-script-vis-options", "c-light-vis-all", vis_options),
    ("c-dark-script-vis-options", "c-dark-vis-all", vis_options),
    ("c-dark-script-vis-dop", "c-dark-vis-all", vis_dop),
    ("c-dark-script-compact", "c-dark-playing", custom_compact),
    (
        "c-light-script-library-right",
        "c-light-playing",
        custom_library_right,
    ),
    (
        "c-dark-script-playlist-only",
        "c-dark-playing",
        custom_playlist_only,
    ),
    (
        "a-light-script-custom-header-menu",
        "a-light-playing",
        custom_header_menu,
    ),
    ("a-light-script-tab-dragged", "a-light-playing", tab_dragged),
    ("a-light-script-sorted", "a-light-playing", sorted_by_artist),
    (
        "a-dark-script-sorted-desc",
        "a-dark-playing",
        sorted_by_title_desc,
    ),
    ("a-light-script-update", "a-light-playing", update_notice),
    ("a-dark-script-update", "a-dark-playing", update_notice),
    (
        "a-light-script-update-hover",
        "a-light-playing",
        update_notice_hover,
    ),
    (
        "a-dark-script-update-hover",
        "a-dark-playing",
        update_notice_hover,
    ),
    ("b-light-script-update", "b-light-playing", update_notice),
    (
        "a-light-script-volume-hover",
        "a-light-playing",
        volume_hover,
    ),
    ("a-dark-script-volume-hover", "a-dark-playing", volume_hover),
    ("a-light-script-seek-drag", "a-light-playing", seek_drag),
    ("a-dark-script-seek-drag", "a-dark-playing", seek_drag),
    ("a-light-script-volume-drag", "a-light-playing", volume_drag),
    ("a-dark-script-volume-drag", "a-dark-playing", volume_drag),
    ("c-light-script-filter", "c-light-playing", filter_layout),
    ("c-dark-script-filter", "c-dark-playing", filter_layout),
    (
        "c-light-script-filter-selected",
        "c-light-playing",
        filter_selected,
    ),
    (
        "c-dark-script-filter-selected",
        "c-dark-playing",
        filter_selected,
    ),
    ("c-light-script-filter-tr", "c-light-tr", filter_turkish),
    (
        "c-dark-script-filter-scale-1.5",
        "c-dark-scale-1.5",
        filter_selected,
    ),
    ("c-light-script-filter-empty", "c-light-empty", filter_empty),
    (
        "c-light-script-filter-header-menu",
        "c-light-playing",
        filter_header_menu,
    ),
    (
        "c-dark-script-filter-row-menu",
        "c-dark-playing",
        filter_row_menu,
    ),
    (
        "c-light-script-filter-smallest",
        "c-light-800x469",
        filter_smallest,
    ),
    (
        "c-light-script-filter-smallest-search",
        "c-light-800x469",
        filter_smallest_search,
    ),
    (
        "c-light-script-filter-search",
        "c-light-playing",
        filter_search,
    ),
    (
        "c-dark-script-filter-search",
        "c-dark-playing",
        filter_search,
    ),
    (
        "c-light-script-filter-no-match",
        "c-light-playing",
        filter_no_match,
    ),
    (
        "c-dark-script-filter-composer",
        "c-dark-playing",
        filter_composer,
    ),
    // Faz 43: the A-B loop on the seekbar and in the status bar, intro scan,
    // and Playback › Stop after / A-B loop / Seek.
    ("a-light-extras-ab-slider", "a-light-playing", ab_slider),
    ("a-dark-extras-ab-slider", "a-dark-playing", ab_slider),
    ("a-light-extras-ab-only-a", "a-light-playing", ab_only_a),
    ("a-dark-extras-ab-message", "a-dark-playing", ab_message),
    ("a-light-extras-ab-whole", "a-light-playing", ab_whole),
    (
        "a-light-extras-ab-slider-scale-1.5",
        "a-light-extras-scale-1.5",
        ab_slider,
    ),
    ("a-light-extras-ab-waveform", "a-light-waveform", ab_slider),
    ("a-dark-extras-ab-waveform", "a-dark-waveform", ab_slider),
    (
        "a-light-extras-ab-waveform-scale-1.5",
        "a-light-waveform-scale-1.5",
        ab_slider,
    ),
    ("b-dark-extras-ab-slider", "b-dark-playing", ab_slider),
    ("a-dark-extras-ab-tr", "a-dark-extras-tr", ab_slider),
    ("a-light-extras-intro", "a-light-playing", intro_on),
    ("a-light-extras-intro-tr", "a-light-extras-tr", intro_on),
    (
        "a-light-extras-menu-stop-after",
        "a-light-playing",
        menu_stop_after,
    ),
    (
        "a-dark-extras-menu-stop-after",
        "a-dark-playing",
        menu_stop_after_keys,
    ),
    (
        "a-light-extras-menu-stop-after-tr",
        "a-light-extras-tr",
        menu_stop_after_keys,
    ),
    (
        "a-dark-extras-menu-stop-after-tr",
        "a-dark-extras-tr",
        menu_stop_after,
    ),
    ("a-dark-extras-menu-ab", "a-dark-playing", menu_ab),
    ("a-light-extras-menu-ab", "a-light-playing", menu_ab_keys),
    (
        "a-light-extras-menu-ab-tr",
        "a-light-extras-tr",
        menu_ab_keys,
    ),
    ("a-dark-extras-menu-ab-tr", "a-dark-extras-tr", menu_ab),
    ("a-light-extras-menu-ab-dop", "a-light-playing", menu_ab_dop),
    (
        "a-light-extras-menu-ab-stopped",
        "a-light-stopped",
        menu_ab_stopped,
    ),
    ("a-light-extras-menu-seek", "a-light-playing", menu_seek),
    (
        "a-dark-extras-menu-seek-tr",
        "a-dark-extras-tr",
        menu_seek_keys,
    ),
    ("c-light-script-grid-panel", "c-light-playing", grid_panel),
    ("c-dark-script-grid-panel", "c-dark-playing", grid_panel),
    (
        "c-light-script-grid-panel-180",
        "c-light-playing",
        grid_panel_narrow,
    ),
    (
        "c-dark-script-grid-panel-wide",
        "c-dark-playing",
        grid_panel_wide,
    ),
    ("a-light-script-grid-center", "a-light-playing", grid_center),
    ("a-dark-script-grid-center", "a-dark-playing", grid_center),
    (
        "b-light-script-grid-center",
        "b-light-playing",
        grid_center_plain,
    ),
    ("c-dark-script-grid-center", "c-dark-playing", grid_center),
    (
        "c-dark-script-grid-scale-1.5",
        "c-dark-scale-1.5",
        grid_center,
    ),
    ("c-light-script-grid-tr", "c-light-tr", grid_turkish),
    ("a-light-script-grid-menu", "a-light-playing", grid_menu),
    ("c-dark-script-grid-menu", "c-dark-playing", grid_menu),
    ("c-light-script-grid-empty", "c-light-empty", grid_empty),
    (
        "a-light-script-grid-small-year",
        "a-light-playing",
        grid_small_year,
    ),
    (
        "c-light-script-grid-filtered",
        "c-light-playing",
        grid_filtered,
    ),
    (
        "a-light-script-grid-view-menu",
        "a-light-playing",
        grid_view_menu,
    ),
    // Faz 40: the playlist manager.
    ("c-light-script-plman-panel", "c-light-playing", plman_panel),
    ("c-dark-script-plman-panel", "c-dark-playing", plman_panel),
    (
        "c-light-script-plman-panel-180",
        "c-light-playing",
        plman_panel_narrow,
    ),
    ("c-light-script-plman-tr", "c-light-tr", plman_panel),
    (
        "c-light-script-plman-menu-tr",
        "c-light-tr",
        plman_panel_menu,
    ),
    (
        "c-dark-script-plman-scale-1.5",
        "c-dark-scale-1.5",
        plman_panel,
    ),
    ("a-light-script-plman-dock", "a-light-playing", plman_dock),
    ("a-dark-script-plman-dock", "a-dark-playing", plman_dock),
    ("b-light-script-plman-dock", "b-light-playing", plman_dock),
    ("b-dark-script-plman-dock", "b-dark-playing", plman_dock),
    (
        "a-light-script-plman-dock-150",
        "a-light-playing-150",
        plman_dock,
    ),
    (
        "b-dark-script-plman-dock-150",
        "b-dark-playing-150",
        plman_dock,
    ),
    (
        "a-dark-script-plman-dock-tr",
        "a-dark-combo-order-tr",
        plman_dock,
    ),
    ("b-light-script-plman-menu", "b-light-playing", plman_menu),
    ("a-dark-script-plman-menu", "a-dark-playing", plman_menu),
    (
        "b-light-script-plman-rename",
        "b-light-playing",
        plman_rename,
    ),
    ("b-dark-script-plman-drop", "b-dark-playing", plman_drop),
    ("a-light-script-plman-drop", "a-light-playing", plman_drop),
    (
        "b-light-script-plman-search",
        "b-light-playing",
        plman_search,
    ),
    (
        "a-light-script-plman-view-menu",
        "a-light-playing",
        plman_view_menu,
    ),
    // Faz 41: customized toolbars and menus.
    (
        "faz41-toolbar-extra-light",
        "a-light-playing",
        toolbar_extra,
    ),
    ("faz41-toolbar-extra-dark", "a-dark-playing", toolbar_extra),
    (
        "faz41-toolbar-large-light",
        "a-light-playing",
        toolbar_large,
    ),
    ("faz41-toolbar-large-dark", "a-dark-playing", toolbar_large),
    (
        "faz41-toolbar-labels-light",
        "a-light-playing",
        toolbar_labels,
    ),
    (
        "faz41-toolbar-labels-dark",
        "a-dark-playing",
        toolbar_labels,
    ),
    (
        "faz41-toolbar-labels-tr-dark",
        "faz44-base-tr-dark",
        toolbar_labels,
    ),
    (
        "faz41-toolbar-large-labels-light",
        "a-light-playing",
        toolbar_large_labels,
    ),
    (
        "faz41-toolbar-large-labels-150",
        "faz44-base-scale-1.5-light",
        toolbar_large_labels,
    ),
    (
        "faz41-toolbar-hidden-light",
        "a-light-playing",
        toolbar_hidden,
    ),
    (
        "faz41-menu-file-hidden-light",
        "a-light-playing",
        menu_file_hidden,
    ),
    (
        "faz41-menu-file-hidden-tr-dark",
        "faz44-base-tr-dark",
        menu_file_hidden,
    ),
    (
        "faz41-menu-row-hidden-light",
        "a-light-playing",
        menu_row_hidden,
    ),
    (
        "faz41-menu-row-hidden-dark",
        "a-dark-playing",
        menu_row_hidden,
    ),
];

/// Faz 42: the main window with a colour scheme or other fonts (installed
/// before the window is built, as at start-up, and taken away after).
pub const SCHEMES: &[(&str, &str, Scheme)] = &[
    ("faz42-a-light-paper", "a-light-playing", paper),
    ("faz42-a-dark-graphite", "a-dark-playing", graphite),
    ("faz42-b-light-paper", "b-light-playing", paper),
    ("faz42-b-dark-graphite", "b-dark-playing", graphite),
    ("faz42-a-light-custom", "a-light-playing", custom),
    ("faz42-a-dark-custom", "a-dark-playing", custom),
    ("faz42-b-light-custom", "b-light-playing", custom),
    ("faz42-b-dark-custom", "b-dark-playing", custom),
    (
        "faz42-a-light-high-contrast",
        "a-light-playing",
        high_contrast,
    ),
    (
        "faz42-a-dark-high-contrast",
        "a-dark-playing",
        high_contrast,
    ),
    (
        "faz42-b-light-high-contrast",
        "b-light-playing",
        high_contrast,
    ),
    (
        "faz42-b-dark-high-contrast",
        "b-dark-playing",
        high_contrast,
    ),
    ("faz42-a-light-fonts-120", "a-light-playing", fonts_120),
    ("faz42-a-dark-fonts-120", "a-dark-playing", fonts_120),
    ("faz42-b-light-fonts-120", "b-light-playing", fonts_120),
    ("faz42-b-dark-fonts-120", "b-dark-playing", fonts_120),
    ("faz42-a-light-fonts-90", "a-light-playing", fonts_90),
    (
        "faz42-b-light-playlist-font",
        "b-light-playing",
        playlist_font,
    ),
    ("faz42-a-dark-fonts-120-tr", "faz44-base-tr-dark", fonts_120),
    (
        "faz42-a-light-fonts-120-scale-1.5",
        "faz44-base-scale-1.5-light",
        fonts_120,
    ),
    // Preferences drawn in the fonts it chose (the live preview).
    (
        "faz42-prefs-fonts-120-shown",
        "faz42-prefs-colors-light-fontset",
        fonts_120,
    ),
    (
        "faz42-prefs-tr-130-shown",
        "faz42-prefs-colors-tr-light",
        fonts_130,
    ),
    (
        "faz42-prefs-picker-130-shown",
        "faz42-prefs-colors-dark-picker",
        fonts_130,
    ),
    (
        "faz42-prefs-formatting-130",
        "faz42-prefs-display-tree",
        fonts_130,
    ),
];

/// A built-in scheme (`key` ends its locale key) on both themes it has.
fn preset(key: &str) -> AppearanceSettings {
    use lorem::ui::appearance::presets;
    let mut a = AppearanceSettings::default();
    for dark in [false, true] {
        if let Some(p) = presets(dark).find(|p| p.key.ends_with(key)) {
            *a.colors_mut(dark) = p.colors().to_table();
        }
    }
    a
}

fn paper() -> AppearanceSettings {
    preset("paper")
}

fn graphite() -> AppearanceSettings {
    preset("graphite")
}

fn high_contrast() -> AppearanceSettings {
    preset("high_contrast")
}

/// A scheme of its own on each theme: accent, stripes, playing track, group
/// headers.
fn custom() -> AppearanceSettings {
    let mut a = AppearanceSettings::default();
    let set = |m: &mut std::collections::BTreeMap<String, String>, pairs: &[(&str, &str)]| {
        for (k, v) in pairs {
            m.insert((*k).to_owned(), (*v).to_owned());
        }
    };
    set(
        &mut a.light,
        &[
            ("accent", "#6A1B9A"),
            ("alt_row", "#F6F3FA"),
            ("playing", "#AD1457"),
            ("group_text", "#4A148C"),
        ],
    );
    set(
        &mut a.dark,
        &[
            ("accent", "#F48FB1"),
            ("alt_row", "#1F2023"),
            ("playing", "#FFB74D"),
            ("group_text", "#F8BBD0"),
        ],
    );
    a
}

/// Georgia at 120 %, Consolas for format strings.
fn fonts_120() -> AppearanceSettings {
    AppearanceSettings {
        font_family: "Georgia".into(),
        font_scale: 120,
        mono_font_family: "Consolas".into(),
        ..AppearanceSettings::default()
    }
}

/// The largest size, 130 %, in the interface's own font.
fn fonts_130() -> AppearanceSettings {
    AppearanceSettings {
        font_scale: 130,
        mono_font_family: "Consolas".into(),
        ..AppearanceSettings::default()
    }
}

/// The smallest size: 90 %.
fn fonts_90() -> AppearanceSettings {
    AppearanceSettings {
        font_scale: 90,
        ..AppearanceSettings::default()
    }
}

/// Only the playlist: Calibri, 11 pt (taller rows).
fn playlist_font() -> AppearanceSettings {
    AppearanceSettings {
        playlist_font_family: "Calibri".into(),
        playlist_font_size: 11,
        ..AppearanceSettings::default()
    }
}

/// `--size WxH` / `--lang L` of the snapshots command: the whole matrix at
/// another window size (DIPs; times `--scale` for entries that set one) or in
/// another language, for entries that do not set their own.
#[derive(Default)]
struct Overrides {
    size: Option<(i32, i32)>,
    lang: Option<String>,
    /// `--trimmed`: list the texts each snapshot had to trim in `trimmed.txt`.
    trimmed: bool,
}

impl Overrides {
    fn apply(&self, opts: &mut lorem::app::args::SnapshotOpts, argline: &str) {
        if let Some((w, h)) = self.size {
            if !argline.contains("--size") {
                let k = opts.scale;
                opts.size = ((w as f32 * k).round() as i32, (h as f32 * k).round() as i32);
            }
        }
        if let Some(l) = &self.lang {
            if !argline.contains("--lang") {
                opts.lang = Some(l.clone());
            }
        }
    }

    /// The matrix arguments of a script's base entry.
    fn base_args(base: &str) -> &'static str {
        MATRIX
            .iter()
            .find(|(n, _)| *n == base)
            .map(|(_, a)| *a)
            .unwrap_or_default()
    }
}

pub fn run(root: &Path, rest: &[String]) -> Result<(), String> {
    let mut ov = Overrides::default();
    let mut pos = Vec::new();
    let mut it = rest.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--size" => {
                let v = it.next().ok_or("--size needs WxH")?;
                let (w, h) = v
                    .split_once(['x', 'X'])
                    .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                    .ok_or_else(|| format!("bad --size {v}"))?;
                ov.size = Some((w, h));
            }
            "--lang" => ov.lang = Some(it.next().ok_or("--lang needs a language")?.clone()),
            "--trimmed" => ov.trimmed = true,
            _ => pos.push(a.clone()),
        }
    }
    let rest = &pos[..];
    let dir = rest
        .first()
        .map(|d| root.join(d))
        .unwrap_or_else(|| root.join("scratch").join("snapshots"));
    let filter = rest.get(1).cloned().unwrap_or_default();
    let golden = filter == "--golden";
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    lorem::sys::d2d::trim_log::set_enabled(ov.trimmed);
    let mut trimmed = String::new();
    let _com = ComGuard::mta();
    let gfx = Gfx::new().map_err(|e| e.to_string())?;
    let mut n = 0;
    for (name, argline) in MATRIX {
        if golden {
            if !GOLDEN.contains(name) {
                continue;
            }
        } else if !filter.is_empty() && !name.contains(filter.as_str()) {
            continue;
        }
        let out = dir.join(format!("{name}.png"));
        let mut argv: Vec<String> = vec!["--snapshot".into(), out.display().to_string()];
        argv.extend(argline.split_whitespace().map(String::from));
        argv.extend(["--fixture".into(), "demo".into()]);
        let parsed = args::parse(argv);
        if !parsed.errors.is_empty() {
            return Err(format!("{name}: {:?}", parsed.errors));
        }
        let Some(mut opts) = parsed.snapshot else {
            return Err(format!("{name}: no snapshot options"));
        };
        ov.apply(&mut opts, argline);
        // `--lang tr` entries: the language is process-wide (one entry at a time here).
        let tr = opts
            .lang
            .as_deref()
            .is_some_and(|l| l.eq_ignore_ascii_case("tr"));
        lorem::i18n::set_lang(if tr {
            lorem::i18n::Lang::Tr
        } else {
            lorem::i18n::Lang::En
        });
        let target = lorem::ui::snapshot::render(&gfx, &opts).map_err(|e| e.to_string())?;
        lorem::i18n::set_lang(lorem::i18n::Lang::En);
        target.save_png(&gfx, &out).map_err(|e| e.to_string())?;
        note_trimmed(&mut trimmed, &out);
        n += 1;
    }
    if !golden {
        for (name, base, script) in SCRIPTS {
            if !filter.is_empty() && !name.contains(filter.as_str()) {
                continue;
            }
            let out = dir.join(format!("{name}.png"));
            let mut opts =
                matrix_opts(base, &out).ok_or_else(|| format!("{name}: no base {base}"))?;
            ov.apply(&mut opts, Overrides::base_args(base));
            // A `--lang tr` base: Turkish while the script runs and paints.
            let tr = opts
                .lang
                .as_deref()
                .is_some_and(|l| l.eq_ignore_ascii_case("tr"));
            lorem::i18n::set_lang(if tr {
                lorem::i18n::Lang::Tr
            } else {
                lorem::i18n::Lang::En
            });
            let mut ctl = lorem::ui::snapshot::controller(&gfx, &opts);
            script(&mut ctl, &gfx);
            let target = lorem::ui::snapshot::render_controller(&gfx, &mut ctl);
            lorem::i18n::set_lang(lorem::i18n::Lang::En);
            let target = target.map_err(|e| e.to_string())?;
            target.save_png(&gfx, &out).map_err(|e| e.to_string())?;
            note_trimmed(&mut trimmed, &out);
            n += 1;
        }
        for (name, base, scheme) in SCHEMES {
            if !filter.is_empty() && !name.contains(filter.as_str()) {
                continue;
            }
            let out = dir.join(format!("{name}.png"));
            let mut opts =
                matrix_opts(base, &out).ok_or_else(|| format!("{name}: no base {base}"))?;
            ov.apply(&mut opts, Overrides::base_args(base));
            let tr = opts
                .lang
                .as_deref()
                .is_some_and(|l| l.eq_ignore_ascii_case("tr"));
            lorem::i18n::set_lang(if tr {
                lorem::i18n::Lang::Tr
            } else {
                lorem::i18n::Lang::En
            });
            lorem::ui::appearance::install(&scheme());
            let target = lorem::ui::snapshot::render(&gfx, &opts);
            lorem::ui::appearance::install(&AppearanceSettings::default());
            lorem::i18n::set_lang(lorem::i18n::Lang::En);
            let target = target.map_err(|e| e.to_string())?;
            target.save_png(&gfx, &out).map_err(|e| e.to_string())?;
            note_trimmed(&mut trimmed, &out);
            n += 1;
        }
    }
    println!("{n} snapshots → {}", dir.display());
    if ov.trimmed {
        let path = dir.join("trimmed.txt");
        std::fs::write(&path, &trimmed).map_err(|e| e.to_string())?;
        println!("trimmed texts → {}", path.display());
    }
    Ok(())
}

/// Appends the texts the last snapshot trimmed (`--trimmed`) under its name.
fn note_trimmed(log: &mut String, out: &Path) {
    let texts = lorem::sys::d2d::trim_log::take();
    if texts.is_empty() {
        return;
    }
    let name = out.file_stem().and_then(|n| n.to_str()).unwrap_or("?");
    log.push_str(&format!("{name}\n"));
    for (t, w, room) in texts {
        log.push_str(&format!("    {w:.0} > {room}: {t}\n"));
    }
}

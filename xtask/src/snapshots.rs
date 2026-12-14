//! `cargo xtask snapshots <dir> [filter|--golden]` — renders the §20.4 review matrix
//! (`--golden`: only the images kept in `tests/golden/`), plus scripted snapshots
//! that drive the input controller with real mouse / keyboard sequences.

use lorem::app::args;
use lorem::app::commands::Cmd;
use lorem::app::controller::Controller;
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::sys::window::{Mods, MouseButton};
use lorem::ui::snapshot::{matrix_opts, GOLDEN, MATRIX};
use std::path::Path;

type Script = fn(&mut Controller, &Gfx);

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

/// (file name, matrix entry it starts from, script).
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
];

pub fn run(root: &Path, rest: &[String]) -> Result<(), String> {
    let dir = rest
        .first()
        .map(|d| root.join(d))
        .unwrap_or_else(|| root.join("scratch").join("snapshots"));
    let filter = rest.get(1).cloned().unwrap_or_default();
    let golden = filter == "--golden";
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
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
        let Some(opts) = parsed.snapshot else {
            return Err(format!("{name}: no snapshot options"));
        };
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
        n += 1;
    }
    if !golden {
        for (name, base, script) in SCRIPTS {
            if !filter.is_empty() && !name.contains(filter.as_str()) {
                continue;
            }
            let out = dir.join(format!("{name}.png"));
            let opts = matrix_opts(base, &out).ok_or_else(|| format!("{name}: no base {base}"))?;
            let mut ctl = lorem::ui::snapshot::controller(&gfx, &opts);
            script(&mut ctl, &gfx);
            let target = lorem::ui::snapshot::render_controller(&gfx, &mut ctl)
                .map_err(|e| e.to_string())?;
            target.save_png(&gfx, &out).map_err(|e| e.to_string())?;
            n += 1;
        }
    }
    println!("{n} snapshots → {}", dir.display());
    Ok(())
}

//! Phase 7: layout B driven through the controller on the demo fixture at
//! 1280×769 (scale 1.0) — geometry and hit testing, splitters, the library
//! tree (clicks, keys, wheel, filter, views, context menu, Library Selection)
//! and switching layout and theme.

use lorem::app::commands::Cmd;
use lorem::app::controller::{Controller, MenuSource, LIBRARY_SELECTION};
use lorem::app::model::{Model, PlayStatus};
use lorem::geom::Rect;
use lorem::library::tree::View;
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::sys::window::{Mods, MouseButton};
use lorem::ui::hit::Hit;
use lorem::ui::hittest::hit_test;
use lorem::ui::state::{LayoutKind, Pane, UiState};
use lorem::ui::theme::{SystemTheme, ThemeMode};

const NONE: Mods = Mods::NONE;
const VK_RETURN: u32 = 0x0D;
const VK_LEFT: u32 = 0x25;
const VK_UP: u32 = 0x26;
const VK_RIGHT: u32 = 0x27;
const VK_DOWN: u32 = 0x28;

fn gfx() -> (ComGuard, Gfx) {
    let com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    (com, gfx)
}

fn controller(gfx: &Gfx) -> Controller {
    let m = Model::demo(PlayStatus::Playing);
    let mut u = UiState::new(ThemeMode::Light, SystemTheme::default());
    u.layout = LayoutKind::Advanced;
    u.tree = lorem::app::fixture::demo_tree(&m.store, View::default());
    let mut c = Controller::new(m, u);
    c.layout(gfx, 1280, 769);
    c.take_effects();
    c
}

/// Vertical centre of tree row `i` (tree area starts at y = 82, rows of 20 px).
fn tree_y(i: i32) -> i32 {
    82 + 20 * i + 10
}

fn click(c: &mut Controller, gfx: &Gfx, x: i32, y: i32) {
    c.mouse_move(gfx, x, y, NONE);
    c.mouse_down(gfx, MouseButton::Left, x, y, NONE, false);
    c.mouse_up(gfx, MouseButton::Left, x, y, NONE);
}

fn double_click(c: &mut Controller, gfx: &Gfx, x: i32, y: i32) {
    click(c, gfx, x, y);
    c.mouse_down(gfx, MouseButton::Left, x, y, NONE, true);
    c.mouse_up(gfx, MouseButton::Left, x, y, NONE);
}

fn hit(c: &Controller, x: i32, y: i32) -> Hit {
    hit_test(&c.m, &c.u, &c.f, x, y)
}

fn row_label(c: &Controller, i: usize) -> String {
    c.u.tree
        .row(i)
        .map(|r| r.label.to_string())
        .unwrap_or_default()
}

fn labels(c: &Controller) -> Vec<String> {
    (0..c.u.tree.row_count()).map(|i| row_label(c, i)).collect()
}

fn active_name(c: &Controller) -> String {
    c.m.active_playlist()
        .map(|p| p.name.clone())
        .unwrap_or_default()
}

/// Clicks menu item `n` of the open menu.
fn click_menu_item(c: &mut Controller, gfx: &Gfx, n: usize) {
    let r = c.menu.as_ref().expect("menu").stack.levels[0].layout.items[n];
    click(c, gfx, r.x + 20, r.y + r.h / 2);
}

#[test]
fn frame_and_hit_test_follow_layout_b() {
    let (_com, gfx) = gfx();
    let c = controller(&gfx);
    assert!(c.f.a.is_none());
    let b = c.f.b.expect("layout B rects");
    assert_eq!(c.f.tab_strip, Rect::new(244, 50, 732, 24));
    assert_eq!(c.f.header, Rect::new(244, 74, 720, 20));
    assert_eq!(c.f.rows, Rect::new(244, 94, 720, 653));
    assert_eq!(c.f.scrollbar, Rect::new(964, 94, 12, 653));
    // B tabs: padding 0 12, full strip height, from the strip's left edge.
    assert_eq!(
        c.f.tabs.first().map(|r| (r.x, r.y, r.h)),
        Some((244, 50, 24))
    );
    assert_eq!(hit(&c, 241, 400), Hit::VSplit);
    assert_eq!(hit(&c, 978, 400), Hit::RightSplit);
    assert_eq!(hit(&c, 1100, 352), Hit::HSplit);
    assert_eq!(hit(&c, 100, b.search.y + 10), Hit::Search);
    assert_eq!(hit(&c, 100, tree_y(0)), Hit::Tree(0));
    // The arrow area of the root row: 4 + 0 × 14, 16 wide.
    assert_eq!(hit(&c, 10, tree_y(0)), Hit::TreeArrow(0));
    // A leaf (Glass Orchard, level 2) has no arrow.
    assert_eq!(row_label(&c, 6), "Glass Orchard");
    assert_eq!(hit(&c, 40, tree_y(6)), Hit::Tree(6));
    assert_eq!(hit(&c, 100, 700), Hit::TreeEmpty);
    assert_eq!(hit(&c, 1100, 200), Hit::Art);
    assert_eq!(hit(&c, 1100, 365), Hit::Lyrics);
    assert_eq!(hit(&c, 1100, 600), Hit::Lyrics);
    // The demo tree (Ek A): Northern Static and Mara Velden open, Low Tide Radio selected.
    assert_eq!(
        labels(&c),
        [
            "All Music",
            "Aster Lane",
            "Halvard Trio",
            "Ilse Corva",
            "Kestrel & Vane",
            "Mara Velden",
            "Glass Orchard",
            "Undergrowth",
            "Northern Static",
            "Coastline Demos",
            "Low Tide Radio",
            "Odd Meridian",
            "Sela Moor",
            "The Quiet Engines",
            "Radio",
        ]
    );
    assert_eq!(c.u.tree.selected_row(), Some(10));
    assert_eq!(c.u.tree.row(0).map(|r| r.detail), Some("16 albums"));
}

#[test]
fn splitters_keep_their_limits() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx);
    // Library pane: 180–400 and the playlist keeps 400 px.
    c.mouse_down(&gfx, MouseButton::Left, 242, 400, NONE, false);
    c.mouse_move(&gfx, 342, 400, NONE);
    assert_eq!(c.u.b.lib_w, 340);
    c.mouse_move(&gfx, 900, 400, NONE);
    assert_eq!(c.u.b.lib_w, 400);
    c.mouse_move(&gfx, 10, 400, NONE);
    assert_eq!(c.u.b.lib_w, 180);
    c.mouse_up(&gfx, MouseButton::Left, 10, 400, NONE);
    assert_eq!(c.f.b.map(|b| b.library.w), Some(180));
    // Right pane: 220–480; splitter left edge x → width W − x − 4.
    let vs = c.f.b.map(|b| b.vsplit_right).unwrap_or_default();
    c.mouse_down(&gfx, MouseButton::Left, vs.x + 2, 400, NONE, false);
    c.mouse_move(&gfx, vs.x + 2 - 100, 400, NONE);
    assert_eq!(c.u.b.right_w, 400);
    c.mouse_move(&gfx, 300, 400, NONE);
    assert_eq!(c.u.b.right_w, 480);
    c.mouse_move(&gfx, 1279, 400, NONE);
    assert_eq!(c.u.b.right_w, 220);
    c.mouse_up(&gfx, MouseButton::Left, 1279, 400, NONE);
    // Album art height: 120–480.
    let hs = c.f.b.map(|b| b.hsplit).unwrap_or_default();
    c.mouse_down(&gfx, MouseButton::Left, 1200, hs.y + 2, NONE, false);
    c.mouse_move(&gfx, 1200, hs.y + 2 - 100, NONE);
    assert_eq!(c.u.b.art_h, 200);
    c.mouse_move(&gfx, 1200, 0, NONE);
    assert_eq!(c.u.b.art_h, 120);
    c.mouse_up(&gfx, MouseButton::Left, 1200, 0, NONE);
    assert_eq!(c.f.b.map(|b| b.art.h), Some(120));
}

#[test]
fn tree_clicks_keys_and_library_selection() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx);
    let tabs = c.m.playlists.len();
    // A click selects and gives the tree the focus.
    click(&mut c, &gfx, 100, tree_y(1));
    assert_eq!(c.u.pane, Pane::Tree);
    assert_eq!(c.u.tree.selected_row(), Some(1));
    // The arrow opens Aster Lane: Porch Light, Small Hours.
    click(&mut c, &gfx, 25, tree_y(1));
    assert_eq!(row_label(&c, 2), "Porch Light");
    assert_eq!(row_label(&c, 3), "Small Hours");
    // Double click on a leaf: "Library Selection" with its 6 tracks, made active.
    double_click(&mut c, &gfx, 100, tree_y(3));
    assert_eq!(c.m.playlists.len(), tabs + 1);
    assert_eq!(active_name(&c), LIBRARY_SELECTION);
    let titles: Vec<String> =
        c.m.active_playlist()
            .map(|p| {
                p.items
                    .iter()
                    .filter_map(|id| c.m.track(*id))
                    .map(|t| t.album.clone())
                    .collect()
            })
            .unwrap_or_default();
    assert_eq!(titles.len(), 6);
    assert!(titles.iter().all(|a| a == "Small Hours"));
    // Keyboard: Up, then Enter on Porch Light refills the same playlist.
    c.mouse_down(&gfx, MouseButton::Left, 100, tree_y(3), NONE, false);
    c.mouse_up(&gfx, MouseButton::Left, 100, tree_y(3), NONE);
    c.key_down(&gfx, VK_UP, NONE, false);
    assert_eq!(c.u.tree.selected_row(), Some(2));
    c.key_down(&gfx, VK_RETURN, NONE, false);
    assert_eq!(c.m.playlists.len(), tabs + 1, "the playlist is reused");
    let first =
        c.m.active_playlist()
            .and_then(|p| p.items.first().copied())
            .and_then(|id| c.m.track(id))
            .map(|t| t.album.clone());
    assert_eq!(first.as_deref(), Some("Porch Light"));
    // Left goes to the parent, Left again closes it; Right opens it again.
    c.key_down(&gfx, VK_LEFT, NONE, false);
    assert_eq!(c.u.tree.selected_row(), Some(1));
    c.key_down(&gfx, VK_LEFT, NONE, false);
    assert_eq!(row_label(&c, 2), "Halvard Trio");
    c.key_down(&gfx, VK_RIGHT, NONE, false);
    assert_eq!(row_label(&c, 2), "Porch Light");
    c.key_down(&gfx, VK_DOWN, NONE, false);
    assert_eq!(c.u.tree.selected_row(), Some(2));
    // Double click on an artist toggles it instead.
    double_click(&mut c, &gfx, 100, tree_y(1));
    assert_eq!(row_label(&c, 2), "Halvard Trio");
}

#[test]
fn tree_context_menu_sends_adds_and_plays() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx);
    let tabs = c.m.playlists.len();
    // Mara Velden: Glass Orchard (9) + Undergrowth (6).
    c.mouse_down(&gfx, MouseButton::Right, 100, tree_y(5), NONE, false);
    c.mouse_up(&gfx, MouseButton::Right, 100, tree_y(5), NONE);
    let om = c.menu.clone().expect("tree menu");
    assert_eq!(om.source, MenuSource::Tree);
    let items = &om.stack.levels[0].menu.items;
    let names: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(
        names,
        [
            "&Send to current playlist",
            "&Add to current playlist",
            "Send to &new playlist",
            "&Play"
        ]
    );
    assert!(items.iter().all(|i| i.enabled));
    click_menu_item(&mut c, &gfx, 2);
    assert_eq!(c.m.playlists.len(), tabs + 1);
    assert_eq!(active_name(&c), "Mara Velden");
    assert_eq!(c.m.active_playlist().map(|p| p.len()), Some(15));
    // Add to current playlist appends Kestrel & Vane's album (6 tracks).
    c.mouse_down(&gfx, MouseButton::Right, 100, tree_y(4), NONE, false);
    c.mouse_up(&gfx, MouseButton::Right, 100, tree_y(4), NONE);
    click_menu_item(&mut c, &gfx, 1);
    assert_eq!(c.m.active_playlist().map(|p| p.len()), Some(21));
    // Send to current playlist replaces it.
    c.mouse_down(&gfx, MouseButton::Right, 100, tree_y(4), NONE, false);
    c.mouse_up(&gfx, MouseButton::Right, 100, tree_y(4), NONE);
    click_menu_item(&mut c, &gfx, 0);
    assert_eq!(c.m.active_playlist().map(|p| p.len()), Some(6));
    // Play: Library Selection, first track playing.
    c.mouse_down(&gfx, MouseButton::Right, 100, tree_y(2), NONE, false);
    c.mouse_up(&gfx, MouseButton::Right, 100, tree_y(2), NONE);
    click_menu_item(&mut c, &gfx, 3);
    assert_eq!(active_name(&c), LIBRARY_SELECTION);
    let now = c.m.now.as_ref().map(|n| (n.playlist, n.item));
    assert_eq!(now, Some((Some(c.m.active), Some(0))));
    assert_eq!(c.m.status, PlayStatus::Playing);
    // The Radio branch has no library tracks: the actions are disabled.
    let radio = c.u.tree.row_count() as i32 - 1;
    c.mouse_down(&gfx, MouseButton::Right, 100, tree_y(radio), NONE, false);
    c.mouse_up(&gfx, MouseButton::Right, 100, tree_y(radio), NONE);
    let om = c.menu.clone().expect("radio menu");
    assert!(om.stack.levels[0].menu.items.iter().all(|i| !i.enabled));
    c.close_menu();
}

#[test]
fn search_filters_and_the_view_menu() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx);
    // The root does not match by itself but stays as the way to the matches.
    c.tree_filter("glass");
    assert_eq!(labels(&c), ["All Music", "Mara Velden", "Glass Orchard"]);
    c.tree_filter("velden");
    assert_eq!(
        labels(&c),
        ["All Music", "Mara Velden", "Glass Orchard", "Undergrowth"]
    );
    c.tree_filter("zzz");
    assert!(c.u.tree.no_matches());
    c.tree_filter("");
    assert_eq!(row_label(&c, 0), "All Music");
    // Search box context menu: the four views, the current one checked.
    let b = c.f.b.expect("layout B");
    c.mouse_down(&gfx, MouseButton::Right, 100, b.search.y + 10, NONE, false);
    c.mouse_up(&gfx, MouseButton::Right, 100, b.search.y + 10, NONE);
    let om = c.menu.clone().expect("view menu");
    let items = &om.stack.levels[0].menu.items;
    assert_eq!(items.len(), 4);
    assert_eq!(items[0].check, lorem::ui::menu::Check::Checked);
    assert_eq!(items[2].check, lorem::ui::menu::Check::None);
    click_menu_item(&mut c, &gfx, 2);
    assert_eq!(c.u.tree.view(), View::YearAlbum);
    // Year › Album: years under All Music, newest last in natural order.
    let top: Vec<String> = (1..c.u.tree.row_count())
        .filter(|&i| c.u.tree.row(i).is_some_and(|r| r.level == 1))
        .map(|i| row_label(&c, i))
        .collect();
    assert_eq!(top.first().map(String::as_str), Some("2012"));
    assert_eq!(top.last().map(String::as_str), Some("2023"));
    c.exec(&gfx, Cmd::TreeView(0));
    assert_eq!(c.u.tree.view(), View::ArtistAlbum);
}

#[test]
fn wheel_scrolls_the_tree() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx);
    // Open every artist so the rows overflow a short window.
    c.layout(&gfx, 1280, 469);
    for i in (1..c.u.tree.row_count()).rev() {
        if c.u
            .tree
            .row(i)
            .is_some_and(|r| r.level == 1 && r.arrow == lorem::library::tree::Arrow::Collapsed)
        {
            c.u.tree.toggle_row(i);
        }
    }
    c.layout(&gfx, 1280, 469);
    c.wheel(&gfx, -120, 100, 200, NONE);
    assert_eq!(c.u.tree_scroll, 60);
    c.wheel(&gfx, 120 * 10, 100, 200, NONE);
    assert_eq!(c.u.tree_scroll, 0);
}

#[test]
fn layout_and_theme_switch_in_all_four_combinations() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx);
    click(&mut c, &gfx, 100, tree_y(1));
    assert_eq!(c.u.pane, Pane::Tree);
    for (layout, theme) in [
        (Cmd::LayoutClassic, Cmd::ThemeLight),
        (Cmd::LayoutClassic, Cmd::ThemeDark),
        (Cmd::LayoutAdvanced, Cmd::ThemeDark),
        (Cmd::LayoutAdvanced, Cmd::ThemeLight),
    ] {
        c.exec(&gfx, layout);
        c.exec(&gfx, theme);
        let b = layout == Cmd::LayoutAdvanced;
        assert_eq!(c.f.b.is_some(), b);
        assert_eq!(c.f.a.is_some(), !b);
        assert_eq!(c.u.t.dark, theme == Cmd::ThemeDark);
        assert_eq!(c.u.row_h(), if b { 20 } else { 19 });
        if !b {
            assert_eq!(c.u.pane, Pane::List, "layout A has no tree");
        }
        let fx = c.take_effects();
        assert!(fx.redraw_all);
    }
    // The tree keeps its state across the switches.
    assert_eq!(c.u.tree.selected_row(), Some(1));
}

#[test]
fn keyboard_reaches_the_search_box_and_the_tree() {
    const VK_TAB: u32 = 0x09;
    const VK_ESCAPE: u32 = 0x1B;
    let shift = Mods {
        shift: true,
        ..NONE
    };
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx);
    // Tab order in B: list → enabled toolbar buttons → combo → search → tree → list.
    let mut stops = Vec::new();
    for _ in 0..12 {
        c.key_down(&gfx, VK_TAB, NONE, false);
        let fx = c.take_effects();
        let stop = if c.u.combo_focused {
            "combo".to_string()
        } else if let Some(b) = c.u.focused_button {
            format!("button{b}")
        } else if fx.search_focus == Some(true) {
            // The window moves the focus into the EDIT and reports it back.
            c.search_focus_changed(true);
            "search".to_string()
        } else if c.u.pane == Pane::Tree {
            "tree".to_string()
        } else {
            "list".to_string()
        };
        let done = stop == "list";
        stops.push(stop);
        if done {
            break;
        }
        if c.u.search_focused {
            // Tab inside the EDIT (the window forwards it): on to the tree.
            c.focus_tree();
            let fx = c.take_effects();
            assert_eq!(fx.search_focus, Some(false));
            c.search_focus_changed(false);
            stops.push("tree".to_string());
        }
    }
    let n = stops.len();
    assert_eq!(stops[n - 4..], ["combo", "search", "tree", "list"]);
    assert!(stops[..n - 4].iter().all(|s| s.starts_with("button")));
    // Shift+Tab from the list goes back to the tree.
    c.key_down(&gfx, VK_TAB, shift, false);
    assert_eq!(c.u.pane, Pane::Tree);
    assert!(c.u.tree.selected_row().is_some());
    // Shift+Tab in the search box: the combo.
    c.search_focus_changed(true);
    c.focus_combo();
    assert!(c.u.combo_focused);
    assert_eq!(c.take_effects().search_focus, Some(false));
    c.search_focus_changed(false);
    // Layout A keeps the old order (no search box, no tree).
    c.exec(&gfx, Cmd::LayoutClassic);
    c.u.combo_focused = false;
    c.key_down(&gfx, VK_TAB, shift, false);
    assert!(c.u.combo_focused);
    c.exec(&gfx, Cmd::LayoutAdvanced);
    c.u.combo_focused = false;
    c.take_effects();

    // The search box menu takes the keyboard; Esc gives it back to the box.
    c.search_focus_changed(true);
    let b = c.f.b.expect("layout B");
    c.search_context_menu(&gfx, 100, b.search.bottom(), true);
    assert_eq!(c.menu.as_ref().map(|m| m.source), Some(MenuSource::Search));
    c.search_focus_changed(false);
    c.take_effects();
    c.key_down(&gfx, VK_ESCAPE, NONE, false);
    assert!(c.menu.is_none());
    assert_eq!(c.take_effects().search_focus, Some(true));
    c.search_focus_changed(true);
    // A choice also returns it; a click elsewhere does not.
    c.search_context_menu(&gfx, 100, b.search.bottom(), false);
    c.search_focus_changed(false);
    click_menu_item(&mut c, &gfx, 3);
    assert_eq!(c.u.tree.view(), View::Folder);
    assert_eq!(c.take_effects().search_focus, Some(true));
    c.search_focus_changed(true);
    c.search_context_menu(&gfx, 100, b.search.bottom(), false);
    c.search_focus_changed(false);
    click(&mut c, &gfx, 600, 400);
    assert!(c.menu.is_none());
    assert_ne!(c.take_effects().search_focus, Some(true));

    // Shortcuts typed in the box run their command; plain keys stay in the box.
    let ctrl = Mods { ctrl: true, ..NONE };
    let tabs = c.m.playlists.len();
    assert!(c.edit_shortcut(&gfx, u32::from(b'N'), ctrl));
    assert_eq!(c.m.playlists.len(), tabs + 1);
    assert!(!c.edit_shortcut(&gfx, u32::from(b'N'), NONE));
    assert!(!c.edit_shortcut(&gfx, u32::from(b'J'), ctrl), "unbound");
}

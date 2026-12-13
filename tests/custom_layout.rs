//! Faz 20 acceptance: the custom layout (View › Layout › Custom, panels picked
//! in Customize…) lays out, hit tests and drags its panels, follows View ›
//! Lyrics, keeps the library keyboard behaviour where the library is shown, and
//! comes back after a restart. Layouts A and B are unchanged (their own tests
//! and the golden images).

use lorem::app::commands::Cmd;
use lorem::app::controller::{Controller, Persist};
use lorem::app::model::{Model, PlayStatus};
use lorem::config::settings::Layout;
use lorem::config::{Paths, Settings, State};
use lorem::geom::Rect;
use lorem::library::tree::View;
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::sys::window::{Mods, MouseButton};
use lorem::ui::hit::Hit;
use lorem::ui::hittest::hit_test;
use lorem::ui::layout_c::{Density, Panel, Slot, Spec};
use lorem::ui::state::{LayoutKind, Pane, UiState};
use lorem::ui::theme::{SystemTheme, ThemeMode};
use std::path::PathBuf;

const NONE: Mods = Mods::NONE;

fn gfx() -> (ComGuard, Gfx) {
    let com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    (com, gfx)
}

fn controller(gfx: &Gfx) -> Controller {
    let m = Model::demo(PlayStatus::Playing);
    let mut u = UiState::new(ThemeMode::Light, SystemTheme::default());
    u.tree = lorem::app::fixture::demo_tree(&m.store, View::default());
    let mut c = Controller::new(m, u);
    c.layout(gfx, 1280, 769);
    c.take_effects();
    c
}

fn hit(c: &Controller, x: i32, y: i32) -> Hit {
    hit_test(&c.m, &c.u, &c.f, x, y)
}

fn drag(c: &mut Controller, gfx: &Gfx, from: (i32, i32), to: (i32, i32)) {
    c.mouse_move(gfx, from.0, from.1, NONE);
    c.mouse_down(gfx, MouseButton::Left, from.0, from.1, NONE, false);
    c.mouse_move(gfx, to.0, to.1, NONE);
    c.mouse_up(gfx, MouseButton::Left, to.0, to.1, NONE);
}

fn temp_home(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lorem-custom-layout-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("dir");
    d
}

#[test]
fn the_default_custom_layout_shows_every_panel() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx);
    c.exec(&gfx, Cmd::LayoutCustom);
    assert_eq!(c.u.layout, LayoutKind::Custom);
    assert!(c.f.a.is_none() && c.f.b.is_none());
    let r = c.f.c.expect("custom rects");
    assert_eq!(r.playlist_area, Rect::new(244, 50, 732, 697));
    assert_eq!(c.f.rows, r.rows);
    assert_eq!(c.f.tree(), Some(r.tree));
    assert_eq!(c.f.props(), Some(r.props));
    assert_eq!(c.f.art(), Some((r.art, r.art_image)));
    assert!(c.f.lyrics().is_some());
    // Detailed rows by default (layout B's heights).
    assert!(c.u.detailed_rows());
    assert_eq!((c.u.row_h(), c.u.group_h()), (20, 40));
    // Hit testing: splitters, the panels and the tree rows.
    assert_eq!(hit(&c, 241, 600), Hit::VSplit);
    assert_eq!(hit(&c, 978, 600), Hit::RightSplit);
    assert_eq!(hit(&c, 100, 352), Hit::HSplit);
    assert_eq!(hit(&c, 1100, 352), Hit::HSplitRight);
    assert_eq!(hit(&c, 100, r.search.y + 10), Hit::Search);
    assert_eq!(hit(&c, 100, r.tree.y + 10), Hit::Tree(0));
    assert_eq!(hit(&c, 100, 500), Hit::Props);
    assert_eq!(hit(&c, 1100, 200), Hit::Art);
    assert_eq!(hit(&c, 1100, 365), Hit::Lyrics);
    // The column splitters move the column widths, the panel splitters the
    // upper panel heights.
    drag(&mut c, &gfx, (241, 600), (301, 600));
    assert_eq!(c.u.c.left_w, 300);
    let r = c.f.c.expect("custom rects");
    assert_eq!(r.left.w, 300);
    let rx = r.vsplit_right.x + 1;
    drag(&mut c, &gfx, (rx, 600), (rx - 40, 600));
    assert_eq!(c.u.c.right_w, 340);
    drag(&mut c, &gfx, (100, 352), (100, 252));
    assert_eq!(c.u.c.left_top_h, 200);
    drag(&mut c, &gfx, (1100, 352), (1100, 452));
    assert_eq!(c.u.c.right_top_h, 400);
    let r = c.f.c.expect("custom rects");
    assert_eq!(r.library.h, 200);
    assert_eq!(r.art.h, 400);
    // Layout B's own splitter state did not move.
    assert_eq!(c.u.b.lib_w, lorem::ui::layout_b::LIB_DEFAULT);
}

#[test]
fn customize_applies_panels_and_rows() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx);
    // From layout A, OK in Customize… switches to the custom layout.
    let spec = Spec {
        left: [None, None],
        right: [Some(Panel::Properties), Some(Panel::Library)],
        density: Density::Compact,
    };
    c.apply_custom_layout(&gfx, spec);
    assert_eq!(c.u.layout, LayoutKind::Custom);
    assert!(c.take_effects().save_state);
    let r = c.f.c.expect("custom rects");
    assert_eq!(r.left.w, 0);
    assert_eq!(r.playlist_area, Rect::new(0, 50, 976, 697));
    assert!(r.art.is_empty() && r.lyrics.is_empty());
    assert_eq!(r.props, Rect::new(980, 50, 300, 300));
    assert_eq!(r.library.y, 354);
    // Compact rows: layout A's heights and group headers.
    assert!(!c.u.detailed_rows());
    assert_eq!((c.u.row_h(), c.u.group_h()), (19, 22));
    let cache = &c.u.lists[c.m.active];
    assert_eq!(cache.groups.row_h, 19);
    // The tree is where the library panel is.
    assert_eq!(hit(&c, 1100, r.tree.y + 10), Hit::Tree(0));
    assert_eq!(hit(&c, 1100, 100), Hit::Props);
    // Without the library the tree loses the keyboard.
    c.u.pane = Pane::Tree;
    c.apply_custom_layout(&gfx, Spec::playlist_only(Density::Detailed));
    assert_eq!(c.u.pane, Pane::List);
    assert!(c.f.tree().is_none() && c.f.props().is_none() && c.f.art().is_none());
    assert_eq!(c.f.rows.w, 1280 - 12);
    // A panel is never in two places.
    let twice = Spec {
        left: [Some(Panel::Art), None],
        right: [Some(Panel::Art), None],
        density: Density::Detailed,
    };
    c.apply_custom_layout(&gfx, twice);
    assert_eq!(c.u.c.spec.slot_of(Panel::Art), Some(Slot::LeftTop));
    assert_eq!(c.u.c.spec.panel_at(Slot::RightTop), None);
}

#[test]
fn view_lyrics_follows_the_lyrics_panel() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx);
    c.exec(&gfx, Cmd::LayoutCustom);
    // With a lyrics panel, View › Lyrics hides and shows it (as in layout B).
    assert!(!c.u.lyrics_in_window());
    c.exec(&gfx, Cmd::Lyrics);
    assert!(!c.u.c.lyrics_visible);
    assert!(c.f.lyrics().is_none());
    let r = c.f.c.expect("custom rects");
    assert_eq!(r.art.h, 697, "the art takes the whole column");
    assert!(!c.env.lyrics_visible, "the Lyrics window stays closed");
    c.exec(&gfx, Cmd::Lyrics);
    assert!(c.u.c.lyrics_visible && c.f.lyrics().is_some());
    // Without one, View › Lyrics opens the Lyrics window (as in layout A).
    c.apply_custom_layout(&gfx, Spec::classic());
    assert!(c.u.lyrics_in_window());
    let before = c.env.lyrics_visible;
    c.exec(&gfx, Cmd::Lyrics);
    assert_eq!(c.env.lyrics_visible, !before);
    assert!(c.take_effects().save_state);
    // Placing the lyrics again shows the panel.
    c.u.c.lyrics_visible = false;
    let mut spec = Spec::classic();
    spec.place(Panel::Lyrics, Some(Slot::RightTop));
    c.apply_custom_layout(&gfx, spec);
    assert!(c.u.c.lyrics_visible && c.f.lyrics().is_some());
}

#[test]
fn layouts_a_and_b_keep_their_geometry() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx);
    let a = c.f.a.expect("layout A");
    c.exec(&gfx, Cmd::LayoutCustom);
    c.exec(&gfx, Cmd::LayoutAdvanced);
    let b = c.f.b.expect("layout B");
    assert_eq!(b, lorem::ui::layout_b::compute(1280, 769, &c.u.b_state()));
    c.exec(&gfx, Cmd::LayoutClassic);
    assert_eq!(c.f.a, Some(a));
    assert!(c.f.c.is_none());
    assert_eq!((c.u.row_h(), c.u.group_h()), (19, 22));
}

#[test]
fn the_custom_layout_survives_a_restart() {
    let (_com, gfx) = gfx();
    let home = temp_home("restart");
    let paths = Paths::for_dir(&home);
    paths.ensure();

    let mut c = controller(&gfx);
    c.set_persist(Persist::new(paths.clone()));
    let spec = Spec {
        left: [Some(Panel::Lyrics), None],
        right: [Some(Panel::Library), Some(Panel::Art)],
        density: Density::Compact,
    };
    c.apply_custom_layout(&gfx, spec);
    c.u.c.left_w = 320;
    c.u.c.right_top_h = 250;
    c.exec(&gfx, Cmd::Lyrics);
    // A column of its own in the custom layout.
    c.exec(&gfx, Cmd::ToggleColumn(0));
    let cols = c.u.cols_c.clone();
    assert_ne!(cols, c.u.cols_b);
    c.save_playlists(true);
    let state = c.state_out(&State::default());
    state.save(&paths.state_file()).expect("state");
    let settings = c.settings_out(&Settings::default());
    assert_eq!(settings.general.layout, Layout::Custom);
    settings.save(&paths.config_file()).expect("config");
    let text = std::fs::read_to_string(paths.state_file()).expect("state.toml");
    assert!(text.contains("[custom_layout]"), "{text}");
    assert!(text.contains("left_top = \"lyrics\""), "{text}");
    assert!(text.contains("left_bottom = \"\""), "{text}");
    assert!(text.contains("density = \"compact\""), "{text}");

    // ----- a fresh controller restores it -----
    let loaded = Settings::load(&paths.config_file());
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    let state = State::load(&paths.state_file());
    let m = Model::new();
    let u = UiState::new(ThemeMode::Light, SystemTheme::default());
    let mut c = Controller::new(m, u);
    c.apply_settings(&loaded.settings);
    c.apply_state(&state);
    c.set_persist(Persist::new(paths.clone()));
    assert_eq!(c.restore_playlists(), None);
    c.layout(&gfx, 1280, 769);
    assert_eq!(c.u.layout, LayoutKind::Custom);
    assert_eq!(c.u.c.spec, spec);
    assert_eq!(c.u.c.left_w, 320);
    assert_eq!(c.u.c.right_top_h, 250);
    assert!(!c.u.c.lyrics_visible);
    assert_eq!(c.u.cols_c, cols);
    // Lyrics hidden: the left column is gone, the library and art are right.
    let r = c.f.c.expect("custom rects");
    assert_eq!(r.left.w, 0);
    assert_eq!(r.library.h, 250);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn unknown_state_values_keep_the_defaults() {
    let (_com, gfx) = gfx();
    let mut c = controller(&gfx);
    let st = State {
        custom_layout: lorem::config::state::CustomLayoutState {
            left_top: Some("visualizer".into()),
            right_bottom: Some("art".into()),
            density: Some("roomy".into()),
            left_w: Some(5),
            right_w: Some(9_999),
            ..Default::default()
        },
        ..State::default()
    };
    c.apply_state(&st);
    // An unknown panel empties its place; art moved to the right bottom wins
    // over its default place only when that comes first (left top is empty).
    assert_eq!(c.u.c.spec.panel_at(Slot::LeftTop), None);
    assert_eq!(c.u.c.spec.panel_at(Slot::RightTop), Some(Panel::Art));
    assert_eq!(c.u.c.spec.panel_at(Slot::RightBottom), None);
    assert_eq!(c.u.c.spec.density, Density::Detailed);
    assert_eq!(c.u.c.left_w, lorem::ui::layout_c::COL_MIN);
    assert_eq!(c.u.c.right_w, lorem::ui::layout_c::COL_MAX);
    c.exec(&gfx, Cmd::LayoutCustom);
    assert!(c.f.c.is_some());
}

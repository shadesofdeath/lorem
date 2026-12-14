//! Faz 41: a customized toolbar and customized menus in the main window —
//! the default toolbar as before, the new buttons running their commands,
//! tooltips with shortcuts, View › Toolbar, hidden menu items (their
//! shortcuts still work) and settings applied live.

use lorem::app::commands::Cmd;
use lorem::app::controller::{Controller, MenuSource, TIMER_TOOLTIP};
use lorem::app::model::{Model, PlayStatus};
use lorem::app::reapply::Reapply;
use lorem::config::settings::{IconSize, Settings};
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::sys::window::{Mods, MouseButton};
use lorem::ui::hit::Hit;
use lorem::ui::menu::Action;
use lorem::ui::state::UiState;
use lorem::ui::theme::{SystemTheme, ThemeMode};
use lorem::ui::tools::{Tool, ToolbarConfig, DEFAULT_ITEMS};

const NONE: Mods = Mods::NONE;
const CTRL: Mods = Mods {
    ctrl: true,
    shift: false,
    alt: false,
};
const VK_TAB: u32 = 0x09;
const VK_SPACE: u32 = 0x20;

fn controller(gfx: &Gfx) -> Controller {
    let m = Model::demo(PlayStatus::Playing);
    let u = UiState::new(ThemeMode::Light, SystemTheme::default());
    let mut c = Controller::new(m, u);
    c.layout(gfx, 1280, 769);
    c.take_effects();
    c
}

fn center(r: lorem::geom::Rect) -> (i32, i32) {
    (r.x + r.w / 2, r.y + r.h / 2)
}

fn click(c: &mut Controller, gfx: &Gfx, x: i32, y: i32) {
    c.mouse_move(gfx, x, y, NONE);
    c.mouse_down(gfx, MouseButton::Left, x, y, NONE, false);
    c.mouse_up(gfx, MouseButton::Left, x, y, NONE);
}

/// The toolbar button of `tool`.
fn button(c: &Controller, tool: Tool) -> (i32, i32) {
    let t = &c.f.toolbar;
    let i = t
        .tools
        .iter()
        .position(|x| *x == tool)
        .expect("on the toolbar");
    center(t.buttons[i])
}

fn customize(c: &mut Controller, gfx: &Gfx, items: &[Tool], large: bool, labels: bool) {
    let toolbar = ToolbarConfig {
        items: items.to_vec(),
        large,
        labels,
    }
    .to_settings();
    let s = Settings {
        toolbar,
        ..Settings::default()
    };
    c.reapply_settings(gfx, &s, &[Reapply::Toolbar]);
    c.take_effects();
}

#[test]
fn the_default_toolbar_is_unchanged() {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let c = controller(&gfx);
    let t = &c.f.toolbar;
    assert_eq!(
        t.tools,
        [
            Tool::Stop,
            Tool::Play,
            Tool::Pause,
            Tool::Previous,
            Tool::Next,
            Tool::Random
        ]
    );
    assert_eq!(c.u.toolbar, ToolbarConfig::default());
    assert_eq!(ToolbarConfig::default().items, DEFAULT_ITEMS);
    assert_eq!(c.f.chrome.toolbar.h, 30);
    assert_eq!(
        (
            t.buttons[0].x,
            t.buttons[0].y,
            t.buttons[0].w,
            t.buttons[0].h
        ),
        (4, 23, 24, 22)
    );
    assert_eq!(t.seps.len(), 3);
    assert!(t.combo.w > 0 && t.seek.w > 0 && t.volume.w > 0);
    assert!(t.labels.iter().all(|r| r.w == 0));
    // Nothing new in the saved state or settings.
    let st = c.state_out(&lorem::config::state::State::default());
    assert!(st.view.toolbar);
    let text = toml::to_string(&st).expect("state");
    assert!(!text.contains("toolbar"), "{text}");
    let text = toml::to_string(&Settings::default()).expect("settings");
    assert!(text.contains("\n[toolbar]\n\n[menus]\n"), "{text}");
    assert!(
        !text.contains("items") && !text.contains("hidden"),
        "{text}"
    );
}

#[test]
fn new_buttons_run_their_commands() {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let mut c = controller(&gfx);
    let items = [
        Tool::PlayPause,
        Tool::Mute,
        Tool::NextPlaylist,
        Tool::PreviousPlaylist,
        Tool::OrderCycle,
        Tool::StopAfterCurrent,
        Tool::AbLoop,
        Tool::Separator,
        Tool::Equalizer,
        Tool::Preferences,
        Tool::Spacer,
        Tool::Volume,
    ];
    customize(&mut c, &gfx, &items, false, false);
    assert_eq!(c.f.toolbar.tools.len(), 9);
    assert_eq!(c.f.toolbar.seek.w, 0, "no seekbar");
    assert_eq!(c.f.toolbar.combo.w, 0, "no order list");
    // Without a seekbar the spacer pushes the volume to the right edge.
    assert_eq!(c.f.toolbar.volume.right(), 1280 - 6);
    // Play / Pause.
    let (x, y) = button(&c, Tool::PlayPause);
    click(&mut c, &gfx, x, y);
    assert_eq!(c.m.status, PlayStatus::Paused);
    click(&mut c, &gfx, x, y);
    assert_eq!(c.m.status, PlayStatus::Playing);
    // Mute and back to the volume before.
    let before = c.m.volume_db;
    let (x, y) = button(&c, Tool::Mute);
    click(&mut c, &gfx, x, y);
    assert_eq!(c.m.volume_db, f32::NEG_INFINITY);
    assert!(Tool::Mute.checked(&c.m, &c.u));
    click(&mut c, &gfx, x, y);
    assert_eq!(c.m.volume_db, before);
    // The playlists.
    assert!(c.m.playlists.len() > 1);
    let (x, y) = button(&c, Tool::NextPlaylist);
    click(&mut c, &gfx, x, y);
    assert_eq!(c.m.active, 1);
    let (x, y) = button(&c, Tool::PreviousPlaylist);
    click(&mut c, &gfx, x, y);
    assert_eq!(c.m.active, 0);
    // The playback order steps on.
    let order = c.m.order;
    let (x, y) = button(&c, Tool::OrderCycle);
    click(&mut c, &gfx, x, y);
    assert_ne!(c.m.order, order);
    // Stop after current, A-B loop.
    let (x, y) = button(&c, Tool::StopAfterCurrent);
    click(&mut c, &gfx, x, y);
    assert!(c.m.stop_after_current);
    let (x, y) = button(&c, Tool::AbLoop);
    click(&mut c, &gfx, x, y);
    assert!(c.m.ab().is_some());
    // The windows: the platform layer opens them.
    c.take_effects();
    let (x, y) = button(&c, Tool::Equalizer);
    click(&mut c, &gfx, x, y);
    assert!(c.take_effects().platform.contains(&Cmd::Equalizer));
    let (x, y) = button(&c, Tool::Preferences);
    click(&mut c, &gfx, x, y);
    assert!(c.take_effects().platform.contains(&Cmd::Preferences));
    // Hit-testing reports the button.
    let (x, y) = button(&c, Tool::Mute);
    c.mouse_move(&gfx, x, y, NONE);
    assert_eq!(c.u.hover, Hit::Button(1));
}

#[test]
fn tooltips_name_the_shortcut() {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let mut c = controller(&gfx);
    let items = [
        Tool::Pause,
        Tool::PlayPause,
        Tool::Equalizer,
        Tool::OrderCycle,
        Tool::Mute,
    ];
    customize(&mut c, &gfx, &items, false, false);
    let tip = |c: &mut Controller, tool: Tool| {
        let (x, y) = button(c, tool);
        c.mouse_move(&gfx, x, y, NONE);
        c.timer(&gfx, TIMER_TOOLTIP);
        let text = c.take_effects().tooltip.flatten().map(|t| t.text);
        c.mouse_move(&gfx, 600, 400, NONE);
        c.take_effects();
        text.unwrap_or_default()
    };
    // Space pauses and resumes (`Cmd::Pause`).
    assert_eq!(tip(&mut c, Tool::Pause), "Pause (Space)");
    assert_eq!(tip(&mut c, Tool::Equalizer), "Equalizer (Ctrl+E)");
    assert!(tip(&mut c, Tool::OrderCycle).starts_with("Playback order: "));
    // Not bound: the name alone.
    assert_eq!(tip(&mut c, Tool::PlayPause), "Play / Pause");
    assert_eq!(tip(&mut c, Tool::Mute), "Mute");
}

#[test]
fn keyboard_focus_walks_the_configured_buttons() {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let mut c = controller(&gfx);
    customize(
        &mut c,
        &gfx,
        &[Tool::Mute, Tool::Seekbar, Tool::Preferences],
        true,
        true,
    );
    c.key_down(&gfx, VK_TAB, NONE, false);
    assert_eq!(c.u.focused_button, Some(0));
    c.key_down(&gfx, VK_TAB, NONE, false);
    assert_eq!(c.u.focused_button, Some(1));
    // No order list: from the last button back to the list.
    c.key_down(&gfx, VK_TAB, NONE, false);
    assert!(!c.u.combo_focused);
    assert_eq!(c.u.focused_button, None);
    c.key_down(&gfx, VK_TAB, NONE, false);
    c.key_down(&gfx, VK_SPACE, NONE, false);
    assert_eq!(c.m.volume_db, f32::NEG_INFINITY);
    // Large icons with labels: a taller toolbar, wider buttons.
    assert_eq!(c.f.chrome.toolbar.h, 38);
    let t = &c.f.toolbar;
    assert!(t.labels[0].w > 0 && t.buttons[0].w > 32);
    assert!(t.seek.x > t.buttons[0].right() && t.seek.right() < t.buttons[1].x);
}

#[test]
fn view_toolbar_hides_and_shows_it() {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let mut c = controller(&gfx);
    let body = c.f.chrome.body;
    c.u.focused_button = Some(1);
    c.exec(&gfx, Cmd::ToolbarVisible);
    assert!(!c.u.toolbar_visible);
    assert_eq!(c.u.focused_button, None);
    assert_eq!(c.f.chrome.toolbar.h, 0);
    assert!(c.f.toolbar.tools.is_empty());
    assert_eq!(c.f.chrome.body.y, body.y - 30);
    let fx = c.take_effects();
    assert!(fx.save_state);
    let st = c.state_out(&lorem::config::state::State::default());
    assert!(!st.view.toolbar);
    let text = toml::to_string(&st).expect("state");
    assert!(text.contains("toolbar = false"), "{text}");
    // Shortcuts still run the transport commands.
    c.exec(&gfx, Cmd::Pause);
    assert_eq!(c.m.status, PlayStatus::Paused);
    c.exec(&gfx, Cmd::ToolbarVisible);
    assert_eq!(c.f.chrome.body, body);
    c.apply_state(&st);
    assert!(!c.u.toolbar_visible);
    // The View menu has the item, checked as the toolbar is shown.
    c.exec(&gfx, Cmd::ToolbarVisible);
    assert!(c.u.toolbar_visible);
    // Customize toolbar… opens Preferences at the Toolbar page.
    c.exec(&gfx, Cmd::CustomizeToolbar);
    assert!(c.take_effects().platform.contains(&Cmd::CustomizeToolbar));
}

fn open_bar_menu(c: &mut Controller, gfx: &Gfx, i: usize) -> Vec<Action> {
    let (x, y) = center(c.f.menu_items[i]);
    c.mouse_down(gfx, MouseButton::Left, x, y, NONE, false);
    c.mouse_up(gfx, MouseButton::Left, x, y, NONE);
    let om = c.menu.clone().expect("menu");
    assert_eq!(om.source, MenuSource::MenuBar(i));
    c.close_menu();
    om.stack.levels[0]
        .menu
        .items
        .iter()
        .map(|i| i.action.clone())
        .collect()
}

#[test]
fn hidden_menu_items_are_left_out_but_their_shortcuts_work() {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let mut c = controller(&gfx);
    let file = open_bar_menu(&mut c, &gfx, 0);
    assert!(file.contains(&Action::Cmd(Cmd::Exit)));
    let edit = open_bar_menu(&mut c, &gfx, 1);
    assert!(edit.contains(&Action::Cmd(Cmd::SelectAll)));
    let mut s = Settings::default();
    s.menus.hidden = vec![
        "file.exit".into(),
        "file.save_playlist".into(),
        "edit.select_all".into(),
        "row.convert".into(),
    ];
    c.reapply_settings(&gfx, &s, &[Reapply::Menus]);
    let file = open_bar_menu(&mut c, &gfx, 0);
    assert!(!file.contains(&Action::Cmd(Cmd::Exit)));
    assert!(file.contains(&Action::Cmd(Cmd::Preferences)));
    assert!(!matches!(file.last(), Some(Action::Separator)));
    let edit = open_bar_menu(&mut c, &gfx, 1);
    assert!(!edit.contains(&Action::Cmd(Cmd::SelectAll)));
    // Ctrl+A still selects everything.
    c.key_down(&gfx, 0x41, CTRL, false);
    let n = c.m.active_playlist().map(|p| p.selected().len());
    assert_eq!(n, Some(46));
    // The row menu.
    c.mouse_down(&gfx, MouseButton::Right, 700, 120 + 19 * 3 + 9, NONE, false);
    c.mouse_up(&gfx, MouseButton::Right, 700, 120 + 19 * 3 + 9, NONE);
    let om = c.menu.clone().expect("row menu");
    assert_eq!(om.source, MenuSource::Row);
    let row: Vec<Action> = om.stack.levels[0]
        .menu
        .items
        .iter()
        .map(|i| i.action.clone())
        .collect();
    assert!(!row.contains(&Action::Cmd(Cmd::Convert)));
    assert!(row.contains(&Action::Cmd(Cmd::Properties)));
    c.close_menu();
    // Back again.
    c.reapply_settings(&gfx, &Settings::default(), &[Reapply::Menus]);
    let file = open_bar_menu(&mut c, &gfx, 0);
    assert!(file.contains(&Action::Cmd(Cmd::Exit)));
}

#[test]
fn settings_apply_the_toolbar_live() {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let mut c = controller(&gfx);
    let mut s = Settings::default();
    s.toolbar.icon_size = IconSize::Large;
    c.apply_settings(&s);
    c.layout(&gfx, 1280, 769);
    assert_eq!(c.f.chrome.toolbar.h, 38);
    assert_eq!(c.f.toolbar.buttons[0].w, 32);
    s.toolbar.icon_size = IconSize::Small;
    s.toolbar.items = Some(vec!["play".into(), "seekbar".into()]);
    c.reapply_settings(&gfx, &s, &[Reapply::Toolbar]);
    assert_eq!(c.f.chrome.toolbar.h, 30);
    assert_eq!(c.f.toolbar.tools, [Tool::Play]);
    assert!(c.take_effects().redraw_all);
    // At 1.5 the toolbar scales.
    c.u.scale = 1.5;
    c.layout(&gfx, 1920, 1150);
    assert_eq!(c.f.chrome.toolbar.h, 45);
    assert_eq!(c.f.toolbar.buttons[0].w, 36);
}

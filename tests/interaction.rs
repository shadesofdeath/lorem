//! Phase 3 interaction: the controller driven by synthetic mouse / keyboard
//! input on the demo fixture at 1280×769 (layout A, scale 1.0).

use lorem::app::commands::Cmd;
use lorem::app::controller::{Controller, MenuSource, TIMER_MENU};
use lorem::app::model::{Model, Order, PlayStatus};
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::sys::window::{Mods, MouseButton};
use lorem::ui::hit::Hit;
use lorem::ui::state::{Pane, UiState};
use lorem::ui::theme::{SystemTheme, ThemeMode};
use std::sync::atomic::{AtomicU64, Ordering};

static NOW: AtomicU64 = AtomicU64::new(10_000);

fn fake_clock() -> u64 {
    NOW.load(Ordering::SeqCst)
}

const NONE: Mods = Mods::NONE;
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
const CTRL_SHIFT: Mods = Mods {
    ctrl: true,
    shift: true,
    alt: false,
};

const VK_RETURN: u32 = 0x0D;
const VK_ESCAPE: u32 = 0x1B;
const VK_SPACE: u32 = 0x20;
const VK_NEXT: u32 = 0x22;
const VK_END: u32 = 0x23;
const VK_HOME: u32 = 0x24;
const VK_RIGHT: u32 = 0x27;
const VK_DOWN: u32 = 0x28;
const VK_TAB: u32 = 0x09;
const VK_MENU: u32 = 0x12;

fn setup(status: PlayStatus) -> (ComGuard, Gfx) {
    let _ = status;
    let com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    (com, gfx)
}

fn controller(gfx: &Gfx, status: PlayStatus) -> Controller {
    let m = Model::demo(status);
    let u = UiState::new(ThemeMode::Light, SystemTheme::default());
    let mut c = Controller::new(m, u);
    c.clock = fake_clock;
    c.layout(gfx, 1280, 769);
    c.take_effects();
    c
}

/// Top of item `i` in the first group (header 98–120, rows of 19 px).
fn row_y(i: i32) -> i32 {
    120 + 19 * i + 9
}

fn click(c: &mut Controller, gfx: &Gfx, x: i32, y: i32, mods: Mods) {
    c.mouse_move(gfx, x, y, mods);
    c.mouse_down(gfx, MouseButton::Left, x, y, mods, false);
    c.mouse_up(gfx, MouseButton::Left, x, y, mods);
}

fn selected(c: &Controller) -> Vec<usize> {
    c.m.active_playlist()
        .map(|p| p.selected())
        .unwrap_or_default()
}

fn focus(c: &Controller) -> Option<usize> {
    c.m.active_playlist().and_then(|p| p.focus)
}

fn scroll(c: &Controller) -> i64 {
    c.m.active_playlist().map(|p| p.scroll_y).unwrap_or(0)
}

fn center(r: lorem::geom::Rect) -> (i32, i32) {
    (r.x + r.w / 2, r.y + r.h / 2)
}

#[test]
fn row_selection_with_modifiers() {
    let (_com, gfx) = setup(PlayStatus::Playing);
    let mut c = controller(&gfx, PlayStatus::Playing);
    click(&mut c, &gfx, 700, row_y(4), NONE);
    assert_eq!(selected(&c), vec![4]);
    assert_eq!(focus(&c), Some(4));
    click(&mut c, &gfx, 700, row_y(6), CTRL);
    assert_eq!(selected(&c), vec![4, 6]);
    click(&mut c, &gfx, 700, row_y(4), CTRL);
    assert_eq!(selected(&c), vec![6]);
    // Shift extends from the anchor (last Ctrl-clicked row).
    click(&mut c, &gfx, 700, row_y(8), SHIFT);
    assert_eq!(selected(&c), vec![4, 5, 6, 7, 8]);
    click(&mut c, &gfx, 700, row_y(1), CTRL_SHIFT);
    assert_eq!(selected(&c), vec![1, 2, 3, 4, 5, 6, 7, 8]);
    // A plain press on a selected row keeps the selection until release.
    c.mouse_down(&gfx, MouseButton::Left, 700, row_y(6), NONE, false);
    assert_eq!(selected(&c).len(), 8);
    c.mouse_up(&gfx, MouseButton::Left, 700, row_y(6), NONE);
    assert_eq!(selected(&c), vec![6]);
    // The list is the focused pane; clicking the side panel deactivates it.
    assert_eq!(c.u.pane, Pane::List);
    click(&mut c, &gfx, 100, 500, NONE);
    assert_eq!(c.u.pane, Pane::Side);
    assert!(!c.u.list_active());
}

#[test]
fn group_header_selects_the_group() {
    let (_com, gfx) = setup(PlayStatus::Playing);
    let mut c = controller(&gfx, PlayStatus::Playing);
    // Second group header: 98 + 22 + 10 × 19 = 310.
    click(&mut c, &gfx, 700, 320, NONE);
    assert_eq!(selected(&c), (10..19).collect::<Vec<_>>());
    assert_eq!(focus(&c), Some(10));
}

#[test]
fn double_click_plays_the_row() {
    let (_com, gfx) = setup(PlayStatus::Stopped);
    let mut c = controller(&gfx, PlayStatus::Stopped);
    c.mouse_down(&gfx, MouseButton::Left, 700, row_y(7), NONE, false);
    c.mouse_up(&gfx, MouseButton::Left, 700, row_y(7), NONE);
    c.mouse_down(&gfx, MouseButton::Left, 700, row_y(7), NONE, true);
    c.mouse_up(&gfx, MouseButton::Left, 700, row_y(7), NONE);
    assert_eq!(c.m.status, PlayStatus::Playing);
    assert_eq!(c.m.now.as_ref().and_then(|n| n.item), Some(7));
    let fx = c.take_effects();
    assert!(fx.title && fx.art);
}

#[test]
fn hover_invalidates_only_the_rows() {
    let (_com, gfx) = setup(PlayStatus::Playing);
    let mut c = controller(&gfx, PlayStatus::Playing);
    c.mouse_move(&gfx, 700, row_y(4), NONE);
    c.take_effects();
    c.mouse_move(&gfx, 700, row_y(5), NONE);
    assert_eq!(c.u.hover, Hit::Row(5));
    let fx = c.take_effects();
    assert!(!fx.redraw_all);
    assert_eq!(fx.dirty.len(), 2);
    for r in &fx.dirty {
        assert_eq!(r.h, 19);
        assert_eq!(r.x, c.f.rows.x);
    }
}

#[test]
fn keyboard_navigation_and_scrolling() {
    let (_com, gfx) = setup(PlayStatus::Playing);
    let mut c = controller(&gfx, PlayStatus::Playing);
    assert_eq!(focus(&c), Some(2));
    c.key_down(&gfx, VK_DOWN, NONE, false);
    assert_eq!(selected(&c), vec![3]);
    c.key_down(&gfx, VK_DOWN, SHIFT, false);
    c.key_down(&gfx, VK_DOWN, SHIFT, false);
    assert_eq!(selected(&c), vec![3, 4, 5]);
    assert_eq!(focus(&c), Some(5));
    // Ctrl moves only the focus.
    c.key_down(&gfx, VK_NEXT, CTRL, false);
    assert_eq!(selected(&c), vec![3, 4, 5]);
    assert!(focus(&c).unwrap_or(0) > 5);
    c.key_down(&gfx, VK_END, NONE, false);
    assert_eq!(selected(&c), vec![45]);
    // 5 headers × 22 + 46 rows × 19 = 984; view 644.
    assert_eq!(c.max_scroll(), 340);
    assert_eq!(scroll(&c), 340);
    c.key_down(&gfx, VK_HOME, NONE, false);
    assert_eq!(selected(&c), vec![0]);
    assert_eq!(scroll(&c), 0);
    c.key_down(&gfx, VK_NEXT, NONE, false);
    let f = focus(&c).unwrap_or(0);
    assert!((25..=33).contains(&f), "page down landed on {f}");
    // The focused row is fully visible.
    let r = c.f.rows;
    let cache = &c.u.lists[0];
    let y = cache.groups.item_y(f).unwrap_or(0) as i64 - scroll(&c);
    assert!(y >= 0 && y + 19 <= r.h as i64);
}

#[test]
fn wheel_thumb_and_track() {
    let (_com, gfx) = setup(PlayStatus::Playing);
    let mut c = controller(&gfx, PlayStatus::Playing);
    c.wheel(&gfx, -120, 700, 400, NONE);
    assert_eq!(scroll(&c), 3 * 19);
    for _ in 0..20 {
        c.wheel(&gfx, -120, 700, 400, NONE);
    }
    assert_eq!(scroll(&c), 340);
    c.wheel(&gfx, 240, 700, 400, NONE);
    assert_eq!(scroll(&c), 340 - 6 * 19);
    // Back to the top, then drag the thumb by half of its travel.
    for _ in 0..20 {
        c.wheel(&gfx, 120, 700, 400, NONE);
    }
    assert_eq!(scroll(&c), 0);
    let sb = c.f.scrollbar;
    let thumb_h = (sb.h as f64 * 644.0 / 984.0).round() as i32;
    let x = sb.x + sb.w / 2;
    c.mouse_down(&gfx, MouseButton::Left, x, sb.y + 10, NONE, false);
    assert!(c.u.scroll_drag);
    let travel = sb.h - thumb_h;
    c.mouse_move(&gfx, x, sb.y + 10 + travel / 2, NONE);
    c.mouse_up(&gfx, MouseButton::Left, x, sb.y + 10 + travel / 2, NONE);
    assert!(!c.u.scroll_drag);
    assert!(
        (scroll(&c) - 170).abs() <= 2,
        "thumb drag gave {}",
        scroll(&c)
    );
    // Clicking the track below the thumb pages down (clamped to the end).
    click(&mut c, &gfx, x, sb.bottom() - 3, NONE);
    assert_eq!(scroll(&c), 340);
}

#[test]
fn splitters_respect_their_limits() {
    let (_com, gfx) = setup(PlayStatus::Playing);
    let mut c = controller(&gfx, PlayStatus::Playing);
    c.mouse_down(&gfx, MouseButton::Left, 262, 400, NONE, false);
    c.mouse_move(&gfx, 362, 400, NONE);
    assert_eq!(c.u.a.side_w, 360);
    c.mouse_move(&gfx, 700, 400, NONE);
    assert_eq!(c.u.a.side_w, 400);
    c.mouse_move(&gfx, 10, 400, NONE);
    assert_eq!(c.u.a.side_w, 200);
    c.mouse_up(&gfx, MouseButton::Left, 10, 400, NONE);
    assert_eq!(c.f.a.as_ref().map(|a| a.side.w), Some(200));
    // Album art height: H-splitter at y = 310…314 (side panel now 200 wide).
    let hs = c.f.a.as_ref().map(|a| a.hsplit).unwrap_or_default();
    c.mouse_down(&gfx, MouseButton::Left, 100, hs.y + 2, NONE, false);
    c.mouse_move(&gfx, 100, hs.y + 2 - 100, NONE);
    assert_eq!(c.u.a.art_h, 156);
    c.mouse_move(&gfx, 100, 0, NONE);
    assert_eq!(c.u.a.art_h, 96);
    c.mouse_up(&gfx, MouseButton::Left, 100, 0, NONE);
}

#[test]
fn tabs_switch_by_click_and_keyboard() {
    let (_com, gfx) = setup(PlayStatus::Playing);
    let mut c = controller(&gfx, PlayStatus::Playing);
    let (x, y) = center(c.f.tabs[1]);
    click(&mut c, &gfx, x, y, NONE);
    assert_eq!(c.m.active, 1);
    c.key_down(&gfx, VK_TAB, CTRL, false);
    assert_eq!(c.m.active, 2);
    c.key_down(&gfx, VK_TAB, CTRL_SHIFT, false);
    assert_eq!(c.m.active, 1);
    // Double click on the empty strip creates a playlist.
    let strip = c.f.tab_strip;
    let n = c.m.playlists.len();
    c.mouse_down(
        &gfx,
        MouseButton::Left,
        strip.right() - 20,
        strip.y + 8,
        NONE,
        true,
    );
    c.mouse_up(
        &gfx,
        MouseButton::Left,
        strip.right() - 20,
        strip.y + 8,
        NONE,
    );
    assert_eq!(c.m.playlists.len(), n + 1);
    assert_eq!(c.m.active, n);
    assert_eq!(c.m.playlists[n].name, "New Playlist (2)");
}

#[test]
fn menubar_mouse_tracking_and_keyboard() {
    let (_com, gfx) = setup(PlayStatus::Playing);
    let mut c = controller(&gfx, PlayStatus::Playing);
    let (fx_, fy) = center(c.f.menu_items[0]);
    c.mouse_down(&gfx, MouseButton::Left, fx_, fy, NONE, false);
    assert_eq!(
        c.menu.as_ref().map(|m| m.source),
        Some(MenuSource::MenuBar(0))
    );
    assert_eq!(c.u.menu_open, Some(0));
    let fx = c.take_effects();
    assert_eq!(fx.capture, Some(true));
    assert!(fx.menus);
    c.mouse_up(&gfx, MouseButton::Left, fx_, fy, NONE);
    assert!(
        c.menu.is_some(),
        "release on the menu bar keeps the menu open"
    );
    // Moving over Edit switches menus.
    let (ex, ey) = center(c.f.menu_items[1]);
    c.mouse_move(&gfx, ex, ey, NONE);
    assert_eq!(c.u.menu_open, Some(1));
    // Esc closes the menu but keeps keyboard mode on the item.
    c.key_down(&gfx, VK_ESCAPE, NONE, false);
    assert!(c.menu.is_none());
    assert_eq!(c.u.menu_kbd, Some(1));
    c.key_down(&gfx, VK_RIGHT, NONE, false);
    assert_eq!(c.u.menu_kbd, Some(2));
    c.key_down(&gfx, VK_RETURN, NONE, false);
    assert_eq!(c.u.menu_open, Some(2));
    let first_hot = c.menu.as_ref().map(|m| m.stack.levels[0].hot);
    assert_eq!(first_hot, Some(Some(0)));
    // Right moves to the next menu (View → Playback).
    c.key_down(&gfx, VK_DOWN, NONE, false); // Theme ▸
    c.key_down(&gfx, VK_DOWN, NONE, false); // Lyrics (skips the separator)
    c.key_down(&gfx, VK_RIGHT, NONE, false);
    assert_eq!(c.u.menu_open, Some(3));
    c.key_down(&gfx, VK_ESCAPE, NONE, false);
    c.key_down(&gfx, VK_ESCAPE, NONE, false);
    assert!(c.menu.is_none());
    assert_eq!(c.u.menu_kbd, None);
    assert!(!c.u.mnemonics);
    // Alt alone toggles keyboard mode.
    c.key_down(&gfx, VK_MENU, NONE, false);
    assert!(c.u.mnemonics);
    c.key_up(&gfx, VK_MENU);
    assert_eq!(c.u.menu_kbd, Some(0));
    c.key_down(&gfx, VK_MENU, NONE, false);
    c.key_up(&gfx, VK_MENU);
    assert_eq!(c.u.menu_kbd, None);
    // A click outside an open menu closes it.
    c.mouse_down(&gfx, MouseButton::Left, fx_, fy, NONE, false);
    c.mouse_up(&gfx, MouseButton::Left, fx_, fy, NONE);
    c.mouse_down(&gfx, MouseButton::Left, 700, 500, NONE, false);
    assert!(c.menu.is_none());
    assert_eq!(c.u.menu_open, None);
}

#[test]
fn menu_mnemonics_and_submenus_run_commands() {
    let (_com, gfx) = setup(PlayStatus::Playing);
    let mut c = controller(&gfx, PlayStatus::Playing);
    // Alt+P opens Playback; S = Stop.
    c.sys_char(&gfx, 'p');
    assert_eq!(c.u.menu_open, Some(3));
    c.char(&gfx, 's');
    assert!(c.menu.is_none());
    assert_eq!(c.m.status, PlayStatus::Stopped);
    // Alt+P, O opens Order ▸, S picks Shuffle.
    c.sys_char(&gfx, 'p');
    c.char(&gfx, 'o');
    assert_eq!(c.menu.as_ref().map(|m| m.stack.depth()), Some(2));
    c.char(&gfx, 's');
    assert_eq!(c.m.order, Order::Shuffle);
    // Mouse: hover a submenu parent, wait for the delay, click an item.
    let (px_, py) = center(c.f.menu_items[3]);
    click(&mut c, &gfx, px_, py, NONE);
    let order = c.menu.as_ref().map(|m| m.stack.levels[0].layout.items[7]);
    let order = order.unwrap_or_default();
    c.mouse_move(&gfx, order.x + 20, order.y + 5, NONE);
    let fx = c.take_effects();
    assert!(fx.timers.contains(&(TIMER_MENU, Some(400))));
    c.timer(&gfx, TIMER_MENU);
    let sub = c.menu.as_ref().map(|m| m.stack.levels[1].layout.items[1]);
    let sub = sub.unwrap_or_default();
    click(&mut c, &gfx, sub.x + 20, sub.y + 5, NONE);
    assert_eq!(c.m.order, Order::RepeatPlaylist);
    assert!(c.menu.is_none());
}

#[test]
fn context_menu_selects_and_queues() {
    let (_com, gfx) = setup(PlayStatus::Playing);
    let mut c = controller(&gfx, PlayStatus::Playing);
    c.mouse_down(&gfx, MouseButton::Right, 700, row_y(6), NONE, false);
    assert_eq!(selected(&c), vec![6]);
    assert!(c.menu.is_none(), "context menus open on release");
    c.mouse_up(&gfx, MouseButton::Right, 700, row_y(6), NONE);
    let om = c.menu.clone().expect("menu");
    assert_eq!(om.source, MenuSource::Row);
    let first = &om.stack.levels[0].menu.items[0];
    assert!(first.default && first.label == "&Play");
    // Top-left corner at the cursor.
    assert_eq!(om.stack.levels[0].layout.rect.x, 700);
    assert_eq!(om.stack.levels[0].layout.rect.y, row_y(6));
    let add = om.stack.levels[0].layout.items[1];
    click(&mut c, &gfx, add.x + 30, add.y + 5, NONE);
    assert_eq!(c.m.queue, vec![(0, 6)]);
    assert_eq!(c.m.queue_position(0, 6), Some(1));
    // Shift+F10 opens the menu of the focused row from the keyboard.
    c.key_down(&gfx, 0x79, SHIFT, false);
    let om = c.menu.clone().expect("menu");
    assert!(om.stack.keyboard);
    assert_eq!(om.stack.levels[0].hot, Some(0));
    c.key_down(&gfx, VK_RETURN, NONE, false);
    assert_eq!(c.m.now.as_ref().and_then(|n| n.item), Some(6));
}

#[test]
fn combo_picks_the_order() {
    let (_com, gfx) = setup(PlayStatus::Playing);
    let mut c = controller(&gfx, PlayStatus::Playing);
    let (x, y) = center(c.f.toolbar.combo);
    click(&mut c, &gfx, x, y, NONE);
    assert!(c.u.combo_open);
    let om = c.menu.clone().expect("menu");
    assert_eq!(om.source, MenuSource::Combo);
    // Below the combo, current order checked.
    assert_eq!(om.stack.levels[0].layout.rect.y, c.f.toolbar.combo.bottom());
    assert!(om.stack.levels[0].menu.items[0].check == lorem::ui::menu::Check::Checked);
    let shuffle = om.stack.levels[0].layout.items[3];
    click(&mut c, &gfx, shuffle.x + 30, shuffle.y + 5, NONE);
    assert_eq!(c.m.order, Order::Shuffle);
    assert!(!c.u.combo_open);
}

#[test]
fn toolbar_buttons_and_sliders() {
    let (_com, gfx) = setup(PlayStatus::Playing);
    let mut c = controller(&gfx, PlayStatus::Playing);
    let stop = center(c.f.toolbar.buttons[0]);
    click(&mut c, &gfx, stop.0, stop.1, NONE);
    assert_eq!(c.m.status, PlayStatus::Stopped);
    assert!(c.m.now.is_none());
    // Pause is disabled while stopped.
    let pause = center(c.f.toolbar.buttons[2]);
    c.mouse_down(&gfx, MouseButton::Left, pause.0, pause.1, NONE, false);
    assert_eq!(c.u.pressed, Hit::None);
    c.mouse_up(&gfx, MouseButton::Left, pause.0, pause.1, NONE);
    // Press Play, release elsewhere: nothing happens.
    let play = center(c.f.toolbar.buttons[1]);
    c.mouse_down(&gfx, MouseButton::Left, play.0, play.1, NONE, false);
    assert_eq!(c.u.pressed, Hit::Button(1));
    c.mouse_move(&gfx, play.0, 300, NONE);
    c.mouse_up(&gfx, MouseButton::Left, play.0, 300, NONE);
    assert_eq!(c.m.status, PlayStatus::Stopped);
    click(&mut c, &gfx, play.0, play.1, NONE);
    assert_eq!(c.m.status, PlayStatus::Playing);
    // Seek: click the middle of the seekbar.
    let sk = c.f.toolbar.seek;
    c.mouse_down(
        &gfx,
        MouseButton::Left,
        sk.x + sk.w / 2,
        sk.y + 10,
        NONE,
        false,
    );
    assert!(c.u.seek_drag.is_some());
    c.mouse_up(&gfx, MouseButton::Left, sk.x + sk.w / 2, sk.y + 10, NONE);
    let pos = c.m.now.as_ref().map(|n| n.position_ms).unwrap_or(0);
    let dur = c.m.now.as_ref().map(|n| n.duration_ms).unwrap_or(1);
    assert!((pos as f64 / dur as f64 - 0.5).abs() < 0.01);
    // Volume: far left mutes, far right is 0 dB; Ctrl+Down steps 1 dB.
    let v = c.f.toolbar.volume;
    c.mouse_down(&gfx, MouseButton::Left, v.x, v.y + 10, NONE, false);
    assert_eq!(c.m.volume_db, f32::NEG_INFINITY);
    let fx = c.take_effects();
    assert_eq!(
        fx.tooltip.flatten().map(|t| t.text),
        Some("Volume: muted".to_string())
    );
    c.mouse_move(&gfx, v.right(), v.y + 10, NONE);
    assert_eq!(c.m.volume_db, 0.0);
    c.mouse_up(&gfx, MouseButton::Left, v.right(), v.y + 10, NONE);
    c.key_down(&gfx, VK_DOWN, CTRL, false);
    assert!((c.m.volume_db - -1.0).abs() < 1e-4);
}

#[test]
fn space_pauses_and_type_to_find() {
    let (_com, gfx) = setup(PlayStatus::Playing);
    let mut c = controller(&gfx, PlayStatus::Playing);
    NOW.store(100_000, Ordering::SeqCst);
    c.key_down(&gfx, VK_SPACE, NONE, false);
    assert_eq!(c.m.status, PlayStatus::Paused);
    c.char(&gfx, ' ');
    // Type-to-find on Title: "l" → Long Wave (after the focused Paper Boats).
    c.char(&gfx, 'l');
    assert_eq!(focus(&c), Some(4));
    NOW.store(100_500, Ordering::SeqCst);
    c.char(&gfx, 'i');
    assert_eq!(focus(&c), Some(6), "li → Lighthouse Keeper");
    // Space within the buffer time extends the search instead of pausing.
    NOW.store(100_900, Ordering::SeqCst);
    c.key_down(&gfx, VK_SPACE, NONE, false);
    assert_eq!(c.m.status, PlayStatus::Paused);
    // After the 1 s timeout a new search starts after the focused row.
    NOW.store(103_000, Ordering::SeqCst);
    c.char(&gfx, 'l');
    assert_eq!(focus(&c), Some(9), "Low Tide Radio");
    c.key_down(&gfx, VK_SPACE, NONE, false);
    assert_eq!(c.m.status, PlayStatus::Paused, "buffer still active");
    NOW.store(105_000, Ordering::SeqCst);
    c.key_down(&gfx, VK_SPACE, NONE, false);
    assert_eq!(c.m.status, PlayStatus::Playing);
}

#[test]
fn tab_key_focuses_toolbar_buttons() {
    let (_com, gfx) = setup(PlayStatus::Playing);
    let mut c = controller(&gfx, PlayStatus::Playing);
    c.key_down(&gfx, VK_TAB, NONE, false);
    assert_eq!(c.u.focused_button, Some(0));
    c.key_down(&gfx, VK_RIGHT, NONE, false);
    assert_eq!(c.u.focused_button, Some(1));
    // Shift+Tab back to Stop, Space presses it.
    c.key_down(&gfx, VK_TAB, SHIFT, false);
    assert_eq!(c.u.focused_button, Some(0));
    c.key_down(&gfx, VK_SPACE, NONE, false);
    assert_eq!(c.m.status, PlayStatus::Stopped);
    // Through the enabled buttons to the combo, Down changes the order.
    for _ in 0..6 {
        if c.u.combo_focused {
            break;
        }
        c.key_down(&gfx, VK_TAB, NONE, false);
    }
    assert!(c.u.combo_focused);
    c.key_down(&gfx, VK_DOWN, NONE, false);
    assert_eq!(c.m.order, Order::RepeatPlaylist);
    c.key_down(&gfx, VK_TAB, NONE, false);
    assert!(!c.u.combo_focused && c.u.focused_button.is_none());
    // Escape and clicks drop the keyboard focus too.
    c.key_down(&gfx, VK_TAB, NONE, false);
    c.key_down(&gfx, VK_ESCAPE, NONE, false);
    assert_eq!(c.u.focused_button, None);
}

#[test]
fn commands_toggle_view_state() {
    let (_com, gfx) = setup(PlayStatus::Playing);
    let mut c = controller(&gfx, PlayStatus::Playing);
    let status_h = c.f.chrome.status.map(|r| r.h);
    assert_eq!(status_h, Some(22));
    c.exec(&gfx, Cmd::StatusBar);
    assert!(c.f.chrome.status.is_none());
    assert_eq!(c.f.chrome.body.bottom(), 769);
    c.exec(&gfx, Cmd::StatusBar);
    assert_eq!(c.f.chrome.status.map(|r| r.h), Some(22));
    // View › Waveform seekbar (Faz 25): on by default; turning it off asks the
    // window (through the art effect) to drop the waveform, and it is saved.
    assert!(c.u.waveform_seekbar);
    let _ = c.take_effects();
    c.exec(&gfx, Cmd::WaveformSeekbar);
    assert!(!c.u.waveform_seekbar);
    assert!(c.take_effects().art);
    let st = c.state_out(&lorem::config::state::State::default());
    assert!(!st.view.waveform_seekbar);
    c.exec(&gfx, Cmd::WaveformSeekbar);
    assert!(c.u.waveform_seekbar);
    c.apply_state(&st);
    assert!(!c.u.waveform_seekbar);
    c.exec(&gfx, Cmd::WaveformSeekbar);
    c.exec(&gfx, Cmd::ThemeDark);
    assert!(c.u.t.dark);
    c.exec(&gfx, Cmd::SelectAll);
    assert_eq!(selected(&c).len(), 46);
    c.exec(&gfx, Cmd::InvertSelection);
    assert!(selected(&c).is_empty());
    c.exec(&gfx, Cmd::Exit);
    assert_eq!(c.take_effects().platform.last(), Some(&Cmd::Exit));
}

/// View › Mini player (Faz 24): a checked item whose flag the window layer
/// follows; the change is saved at once (`[view] mini_player`) and read back.
#[test]
fn view_mini_player_toggles_and_is_saved() {
    use lorem::app::commands::KeyMap;
    use lorem::app::menus::{self, MenuEnv};
    use lorem::ui::menu::{Action, Check};
    let (_com, gfx) = setup(PlayStatus::Playing);
    let mut c = controller(&gfx, PlayStatus::Playing);
    assert!(!c.u.mini_player);
    assert_eq!(Cmd::from_id("view.mini_player"), Some(Cmd::MiniPlayer));
    assert_eq!(Cmd::MiniPlayer.id(), Some("view.mini_player"));
    let item_check = |c: &Controller| {
        let keys = KeyMap::defaults();
        let env = MenuEnv {
            m: &c.m,
            u: &c.u,
            keys: &keys,
            always_on_top: false,
            exclusive: false,
            crossfeed: false,
            devices: &[],
            device: None,
            asio: &[],
            asio_device: None,
            can_undo: false,
            can_redo: false,
            lyrics_visible: false,
            sleep_left_ms: None,
            quick_tags: &[],
        };
        let view = menus::menubar(2, &env);
        let item = view
            .items
            .iter()
            .find(|i| i.action == Action::Cmd(Cmd::MiniPlayer))
            .map(|i| (i.label.clone(), i.check));
        // Right after View › Lyrics.
        let pos = view
            .items
            .iter()
            .position(|i| i.action == Action::Cmd(Cmd::MiniPlayer));
        let lyrics = view
            .items
            .iter()
            .position(|i| i.action == Action::Cmd(Cmd::Lyrics));
        assert_eq!(pos, lyrics.map(|l| l + 1));
        item
    };
    assert_eq!(
        item_check(&c),
        Some(("&Mini player".to_string(), Check::None))
    );
    let _ = c.take_effects();
    c.exec(&gfx, Cmd::MiniPlayer);
    assert!(c.u.mini_player);
    assert!(c.take_effects().save_state);
    assert_eq!(item_check(&c).map(|(_, k)| k), Some(Check::Checked));
    let st = c.state_out(&lorem::config::state::State::default());
    assert!(st.view.mini_player);
    c.exec(&gfx, Cmd::MiniPlayer);
    assert!(!c.u.mini_player);
    assert!(!c.state_out(&st).view.mini_player);
    // Reopened at start-up when it was open.
    c.apply_state(&st);
    assert!(c.u.mini_player);
}

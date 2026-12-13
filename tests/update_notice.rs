//! Phase 14: the update notice in the status bar (README §16) on the demo
//! fixture at 1280×769: its text before the playlist summary, its hit area,
//! the hand cursor, and the click that asks the window to open the release page.

use lorem::app::commands::Cmd;
use lorem::app::controller::Controller;
use lorem::app::model::{Model, PlayStatus};
use lorem::geom::Rect;
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::sys::window::{CursorKind, Mods, MouseButton};
use lorem::ui::frame::right_status_text;
use lorem::ui::hit::Hit;
use lorem::ui::hittest::hit_test;
use lorem::ui::state::UiState;
use lorem::ui::theme::{SystemTheme, ThemeMode};

const NOTICE: &str = "Update available: v0.2.0";

fn fake_clock() -> u64 {
    10_000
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

fn hit(c: &Controller, x: i32, y: i32) -> Hit {
    hit_test(&c.m, &c.u, &c.f, x, y)
}

#[test]
fn notice_comes_before_the_summary_and_opens_the_page() {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let mut c = controller(&gfx, PlayStatus::Playing);
    let summary = right_status_text(&c.m, &c.u);
    assert!(!summary.is_empty());
    let plain = c.f.status.expect("status bar");
    assert_eq!(plain.notice, Rect::default());

    c.set_update_notice(&gfx, Some(NOTICE.to_owned()));
    let fx = c.take_effects();
    assert!(fx.relayout);
    assert_eq!(
        right_status_text(&c.m, &c.u),
        format!("{NOTICE} | {summary}")
    );
    let st = c.f.status.expect("status bar");
    // The right part grew to the left; the notice is its first part.
    assert_eq!(st.right.right(), plain.right.right());
    assert!(st.right.w > plain.right.w);
    assert_eq!(st.notice.x, st.right.x);
    assert!(st.notice.w > 100 && st.notice.right() < st.right.right() - plain.right.w);
    assert_eq!((st.notice.y, st.notice.h), (st.right.y, st.right.h));
    assert!(st.left.right() < st.notice.x);

    // Hit areas: the notice, then the rest of the right part.
    let (x, y) = (st.notice.x + st.notice.w / 2, st.notice.y + st.notice.h / 2);
    assert_eq!(hit(&c, x, y), Hit::UpdateNotice);
    assert_eq!(hit(&c, st.notice.x, y), Hit::UpdateNotice);
    assert_eq!(hit(&c, st.notice.right(), y), Hit::StatusRight);
    assert_eq!(hit(&c, st.right.right() - 2, y), Hit::StatusRight);
    assert_eq!(hit(&c, st.notice.x - 1, y), Hit::StatusLeft);

    // Hover: hand cursor and a repaint of the notice.
    c.mouse_move(&gfx, x, y, Mods::NONE);
    let fx = c.take_effects();
    assert_eq!(c.u.hover, Hit::UpdateNotice);
    assert_eq!(fx.cursor, Some(CursorKind::Hand));
    assert!(fx.dirty.iter().any(|r| r.contains(x, y)));

    // Click: the window opens the release page.
    c.mouse_down(&gfx, MouseButton::Left, x, y, Mods::NONE, false);
    c.mouse_up(&gfx, MouseButton::Left, x, y, Mods::NONE);
    let fx = c.take_effects();
    assert_eq!(fx.platform, vec![Cmd::UpdatePage]);

    // Elsewhere in the right part nothing is asked for.
    let rx = st.right.right() - 2;
    c.mouse_move(&gfx, rx, y, Mods::NONE);
    let fx = c.take_effects();
    assert_eq!(fx.cursor, Some(CursorKind::Arrow));
    c.mouse_down(&gfx, MouseButton::Left, rx, y, Mods::NONE, false);
    c.mouse_up(&gfx, MouseButton::Left, rx, y, Mods::NONE);
    assert!(c.take_effects().platform.is_empty());

    // Taken away (the build caught up): back to the plain status bar.
    c.mouse_move(&gfx, x, y, Mods::NONE);
    c.take_effects();
    c.set_update_notice(&gfx, None);
    let fx = c.take_effects();
    assert_eq!(c.u.hover, Hit::None);
    assert_eq!(fx.cursor, Some(CursorKind::Arrow));
    assert_eq!(c.f.status.expect("status bar"), plain);
    assert_ne!(hit(&c, x, y), Hit::UpdateNotice);
}

#[test]
fn notice_alone_without_a_playlist_summary() {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let mut c = controller(&gfx, PlayStatus::Stopped);
    c.m.playlists.clear();
    c.set_update_notice(&gfx, Some(NOTICE.to_owned()));
    assert_eq!(right_status_text(&c.m, &c.u), NOTICE);
    let st = c.f.status.expect("status bar");
    assert_eq!(st.notice, st.right);
    let (x, y) = (st.notice.right() - 1, st.notice.y + 1);
    assert_eq!(hit(&c, x, y), Hit::UpdateNotice);
}

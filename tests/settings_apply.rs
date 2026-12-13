//! Phase 15: settings changed while Lorem runs (Preferences OK / Apply, an
//! edited `config.toml`, Reset all settings) take effect at once through the
//! controller, and the Preferences values kept in `state.toml` survive a
//! restart. No window, no audio: a bare controller with the demo fixture.

use lorem::app::commands::Cmd;
use lorem::app::controller::Controller;
use lorem::app::model::{AudioPrefs, Model, Order, PlayStatus};
use lorem::app::reapply::{merge, reapply, reset, Reapply};
use lorem::config::settings::{
    Layout, LyricsAlign, LyricsFont, PlaybackOrder, ReplayGainMode, Theme, TreeView,
};
use lorem::config::{Settings, State};
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::ui::state::{LayoutKind, UiState};
use lorem::ui::theme::{SystemTheme, ThemeMode};
use std::path::PathBuf;

fn controller(gfx: &Gfx, m: Model) -> Controller {
    let u = UiState::new(ThemeMode::Light, SystemTheme::default());
    let mut c = Controller::new(m, u);
    c.layout(gfx, 1280, 769);
    c.take_effects();
    c
}

fn temp_home(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lorem-prefs-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("dir");
    d
}

#[test]
fn changed_settings_take_effect_at_once() {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let mut c = controller(&gfx, Model::demo(PlayStatus::Playing));
    let old = c.settings_out(&Settings::default());
    let mut new = old.clone();
    new.general.theme = Theme::Dark;
    new.general.layout = Layout::Advanced;
    new.display.group_format = "%album%".into();
    new.display.cursor_follows_playback = !old.display.cursor_follows_playback;
    new.display.lyrics_font = LyricsFont::Large;
    new.display.lyrics_align = LyricsAlign::Center;
    new.display.tree_view = TreeView::Folder;
    new.playback.order = PlaybackOrder::Shuffle;
    new.playback.volume_db = -15.5;
    new.playback.speed = 1.25;
    new.playback.replaygain = ReplayGainMode::Album;
    new.playback.crossfade_s = 2.0;
    new.lyrics.prefetch_next = !old.lyrics.prefetch_next;
    let what = reapply(&old, &new);
    assert!(what.contains(&Reapply::Theme) && what.contains(&Reapply::Audio));
    c.reapply_settings(&gfx, &new, &what);

    // Every key the controller keeps reads back as it was set.
    assert_eq!(c.settings_out(&new), new);
    assert_eq!(c.u.theme_mode, ThemeMode::Dark);
    assert_eq!(c.u.layout, LayoutKind::Advanced);
    assert_eq!(c.u.group_format, "%album%");
    assert_eq!(c.m.order, Order::Shuffle);
    assert!((c.m.volume_db + 15.5).abs() < 1e-4);
    assert_eq!(c.m.speed, 1.25);
    assert_eq!(c.m.audio, AudioPrefs::from_settings(&new.playback));
    assert_eq!(c.lyrics_prefetch_on, new.lyrics.prefetch_next);
    // The window layer gets the theme command (title bar, dialogs) and repaints.
    let fx = c.take_effects();
    assert!(fx.platform.contains(&Cmd::ThemeDark), "{:?}", fx.platform);
    assert!(fx.redraw_all);
    // Applied again: nothing left to do.
    assert!(reapply(&new, &c.settings_out(&new)).is_empty());

    // Reset all settings: back to the defaults the same way.
    let defaults = reset(&new);
    c.reapply_settings(&gfx, &defaults, &reapply(&new, &defaults));
    assert_eq!(c.settings_out(&defaults), defaults);
    assert_eq!(c.u.layout, LayoutKind::Classic);
}

#[test]
fn ok_keeps_what_changed_elsewhere_while_preferences_was_open() {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let mut c = controller(&gfx, Model::demo(PlayStatus::Playing));
    // Preferences opens with the settings in effect…
    let base = c.settings_out(&Settings::default());
    // …the user changes the volume on the toolbar and the order in the menu…
    c.exec(&gfx, Cmd::VolumeDown);
    c.exec(&gfx, Cmd::SetOrder(Order::RepeatTrack));
    let current = c.settings_out(&Settings::default());
    assert_ne!(current.playback.volume_db, base.playback.volume_db);
    // …then switches the theme in Preferences and presses OK.
    let mut edited = base.clone();
    edited.general.theme = Theme::Dark;
    let new = merge(&base, &edited, &current);
    assert_eq!(new.general.theme, Theme::Dark);
    assert_eq!(new.playback.volume_db, current.playback.volume_db);
    assert_eq!(new.playback.order, PlaybackOrder::RepeatTrack);
    // Only the theme is applied again: the toolbar keeps its volume.
    assert_eq!(reapply(&current, &new), [Reapply::Theme]);
    c.reapply_settings(&gfx, &new, &reapply(&current, &new));
    assert_eq!(c.settings_out(&Settings::default()), new);
}

#[test]
fn kept_stop_after_current_survives_a_restart() {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let home = temp_home("stop-after");
    let file = home.join("state.toml");

    let mut c = controller(&gfx, Model::demo(PlayStatus::Playing));
    c.m.keep_stop_after_current = true;
    c.exec(&gfx, Cmd::StopAfterCurrent);
    assert!(c.m.stop_after_current);
    let st = c.state_out(&State::default());
    assert!(st.prefs.keep_stop_after_current && st.prefs.stop_after_current);
    st.save(&file).expect("save");

    let mut next = controller(&gfx, Model::new());
    next.apply_state(&State::load(&file));
    assert!(next.m.keep_stop_after_current);
    assert!(next.m.stop_after_current, "the toggle comes back");

    // Not kept: the toggle is a one-off and does not come back.
    c.m.keep_stop_after_current = false;
    let st = c.state_out(&State::default());
    assert!(!st.prefs.keep_stop_after_current && !st.prefs.stop_after_current);
    let mut next = controller(&gfx, Model::new());
    next.apply_state(&st);
    assert!(!next.m.keep_stop_after_current && !next.m.stop_after_current);
    let _ = std::fs::remove_dir_all(&home);
}

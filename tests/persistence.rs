//! Phase 5 acceptance: playlists, columns, settings and the resume point come
//! back after a restart ("yeniden açılışta durum geri geliyor"). Everything is
//! written to a temporary folder (the `LOREM_HOME` layout), never to the real
//! user profile.

use lorem::app::commands::Cmd;
use lorem::app::controller::{Controller, Persist};
use lorem::app::model::{Model, Order, PlayStatus};
use lorem::config::state::ResumeStatus;
use lorem::config::{Paths, Settings, State};
use lorem::sys::com::ComGuard;
use lorem::sys::d2d::Gfx;
use lorem::ui::state::UiState;
use lorem::ui::theme::{SystemTheme, ThemeMode};
use lorem::ui::widgets::listview::Col;
use std::path::PathBuf;

fn temp_home(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("lorem-persist-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("dir");
    d
}

fn new_controller(gfx: &Gfx, m: Model) -> Controller {
    let u = UiState::new(ThemeMode::Light, SystemTheme::default());
    let mut c = Controller::new(m, u);
    c.layout(gfx, 1280, 769);
    c.take_effects();
    c
}

fn paths_of(c: &Controller, pl: usize) -> Vec<String> {
    c.m.playlists[pl]
        .items
        .iter()
        .map(|id| {
            c.m.store
                .get(*id)
                .map(|t| t.path.clone())
                .unwrap_or_default()
        })
        .collect()
}

#[test]
fn playlists_columns_settings_and_resume_survive_a_restart() {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let home = temp_home("restart");
    let paths = Paths::for_dir(&home);
    paths.ensure();

    // ----- session 1: edits, then exit -----
    let mut c = new_controller(&gfx, Model::demo(PlayStatus::Playing));
    c.set_persist(Persist::new(paths.clone()));
    assert!(c
        .take_effects()
        .timers
        .iter()
        .any(|(id, ms)| *id == lorem::app::controller::TIMER_STATE && ms.is_some()));
    c.exec(&gfx, Cmd::RenamePlaylist);
    c.end_rename(&gfx, Some("Mine".into()));
    // An edit arms the 2 s autosave.
    c.exec(&gfx, Cmd::SortReverse);
    let fx = c.take_effects();
    assert!(fx
        .timers
        .iter()
        .any(|(id, ms)| *id == lorem::app::controller::TIMER_AUTOSAVE && *ms == Some(2000)));
    let date = Col::OPTIONAL
        .iter()
        .position(|&k| k == Col::Date)
        .expect("date") as u8;
    c.exec(&gfx, Cmd::ToggleColumn(date));
    c.exec(&gfx, Cmd::NextTab);
    c.m.order = Order::Shuffle;
    c.m.volume_db = -12.0;
    let names: Vec<String> = c.m.playlists.iter().map(|p| p.name.clone()).collect();
    let lists: Vec<Vec<String>> = (0..c.m.playlists.len()).map(|i| paths_of(&c, i)).collect();
    let cols = c.u.cols_a.clone();
    let now_path =
        c.m.now
            .as_ref()
            .map(|n| n.info.path.clone())
            .expect("playing");
    let now_pos = c.m.now.as_ref().map(|n| n.position_ms).expect("playing");
    c.save_playlists(true);
    let state = c.state_out(&State::default());
    state.save(&paths.state_file()).expect("state");
    let settings = c.settings_out(&Settings::default());
    settings.save(&paths.config_file()).expect("config");
    assert!(paths.playlists_dir().join("playlists.toml").is_file());

    // ----- session 2: a fresh controller restores everything -----
    let loaded = Settings::load(&paths.config_file());
    assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
    let state = State::load(&paths.state_file());
    let mut c = new_controller(&gfx, Model::new());
    c.apply_settings(&loaded.settings);
    c.apply_state(&state);
    c.set_persist(Persist::new(paths.clone()));
    assert_eq!(c.restore_playlists(), None);
    // The window lays out after restoring (as `gui::run` does).
    c.layout(&gfx, 1280, 769);
    let restored: Vec<String> = c.m.playlists.iter().map(|p| p.name.clone()).collect();
    assert_eq!(restored, names);
    assert_eq!(restored[0], "Mine");
    for (i, l) in lists.iter().enumerate() {
        assert_eq!(&paths_of(&c, i), l, "playlist {i}");
    }
    assert_eq!(c.m.active, 1, "the active tab comes back");
    assert_eq!(c.u.cols_a, cols);
    assert_eq!(c.m.order, Order::Shuffle);
    assert!((c.m.volume_db + 12.0).abs() < 1e-4);
    // Tags of the restored tracks are re-read in the background.
    let refresh = c.take_effects().refresh;
    assert!(!refresh.is_empty());

    // Resume: the same track at the same position, paused.
    assert!(state.has_resume());
    assert_eq!(state.resume.status, ResumeStatus::Playing);
    assert!(c.resume(&state.resume));
    assert_eq!(c.m.status, PlayStatus::Paused);
    let n = c.m.now.as_ref().expect("resumed");
    assert_eq!(n.info.path, now_path);
    assert_eq!(n.position_ms, now_pos);
    assert_eq!(n.playlist, Some(0));

    // Closing a tab deletes its m3u8 on the next save.
    let closed = c.m.playlists[3].file_id;
    let file = paths.playlists_dir().join(format!("{closed}.m3u8"));
    assert!(file.is_file());
    let (x, y) = (c.f.tabs[3].x + 5, c.f.tabs[3].y + 5);
    c.mouse_down(
        &gfx,
        lorem::sys::window::MouseButton::Middle,
        x,
        y,
        lorem::sys::window::Mods::NONE,
        false,
    );
    c.save_playlists(true);
    assert!(!file.exists());
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn corrupt_playlists_file_is_kept_as_backup() {
    let _com = ComGuard::mta();
    let gfx = Gfx::new().expect("gfx");
    let home = temp_home("corrupt");
    let paths = Paths::for_dir(&home);
    paths.ensure();
    std::fs::write(
        paths.playlists_dir().join("playlists.toml"),
        "[[playlist\nname=",
    )
    .expect("write");
    let mut c = new_controller(&gfx, Model::new());
    c.set_persist(Persist::new(paths.clone()));
    let msg = c.restore_playlists().expect("a status message");
    assert!(msg.contains("playlists.toml.bak"), "{msg}");
    assert!(paths.playlists_dir().join("playlists.toml.bak").is_file());
    assert_eq!(c.m.playlists.len(), 1);
    // First run (no playlists.toml): the default playlist is saved.
    let home2 = temp_home("first");
    let paths2 = Paths::for_dir(&home2);
    let mut c = new_controller(&gfx, Model::new());
    c.set_persist(Persist::new(paths2.clone()));
    assert_eq!(c.restore_playlists(), None);
    c.save_playlists(true);
    assert!(paths2.playlists_dir().join("playlists.toml").is_file());
    let _ = std::fs::remove_dir_all(&home);
    let _ = std::fs::remove_dir_all(&home2);
}

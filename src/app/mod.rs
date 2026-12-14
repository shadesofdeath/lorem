//! Application entry point and top-level state.

pub mod args;
pub mod artist_radio;
pub mod artwork;
pub mod autoeq;
pub mod bulk_mb;
pub mod commands;
pub mod config_watch;
pub mod controller;
pub mod converter;
pub mod dialogs;
pub mod filetypes;
pub mod fixture;
pub mod gui;
pub mod health;
pub mod hotkeys;
pub mod instance;
pub mod jumplist;
pub mod library;
pub mod loader;
pub mod lyricist;
pub mod lyrics_window;
pub mod menus;
pub mod mini_player;
pub mod model;
pub mod organizer;
pub mod playback;
pub mod player;
pub mod plugins;
pub mod positions;
pub mod presence;
pub mod quick_tags;
pub mod radio;
pub mod reapply;
pub mod rgscan;
pub mod saver;
pub mod scrobbler;
pub mod shell_media;
pub mod statistics;
pub mod tagedit;
pub mod tagger;
pub mod tray;
pub mod updater;

use crate::config::Paths;
use crate::util::log::{self, Level};
use crate::{log_error, log_info};

/// Runs the application; returns the process exit code.
pub fn run() -> i32 {
    // `args_os`: a path that is not valid Unicode must not abort start-up.
    let argv = std::env::args_os().skip(1);
    let mut parsed = args::parse(argv.map(|a| a.to_string_lossy().into_owned()));
    if let Some(opts) = &parsed.snapshot {
        for e in &parsed.errors {
            eprintln!("{e}");
        }
        return crate::ui::snapshot::run(opts);
    }
    // Installer switches (§16): no window, never forwarded to a running instance,
    // and no data folders created: an uninstaller must not leave an empty
    // %APPDATA%\Lorem behind, so the log is written only when its folder exists.
    if let Some(action) = parsed.file_types {
        let paths = Paths::resolve();
        if paths.logs_dir().is_dir() {
            log::init(&paths.logs_dir(), Level::Info);
        }
        for e in &parsed.errors {
            log_error!("command line: {e}");
        }
        return filetypes::run_switch(action);
    }
    let paths = Paths::resolve();
    paths.ensure();
    // Preferences › Advanced › Log level (§17.2, kept in state.toml) applies from
    // the first line; the demo fixture reads no settings.
    let level = if parsed.fixture_demo {
        Level::Info
    } else {
        crate::config::State::log_level(&paths.state_file())
    };
    log::init(&paths.logs_dir(), level);
    log_info!("Lorem {} starting", crate::build_info::VERSION);
    for e in &parsed.errors {
        log_error!("command line: {e}");
    }
    // Relative file arguments mean this process's working directory, which a
    // first instance does not share.
    if let Ok(cwd) = std::env::current_dir() {
        instance::absolutize(&mut parsed.commands, &cwd);
    }
    // Single instance (§16); the demo fixture (scripts, visual checks) runs beside
    // anything else and touches no settings or library.
    let _instance = if parsed.fixture_demo {
        None
    } else {
        match instance::claim(&parsed.commands) {
            instance::Claim::First(guard) => Some(guard),
            instance::Claim::Forwarded => {
                log_info!("Lorem: commands passed to the running instance");
                return 0;
            }
            instance::Claim::Failed(why) => {
                log_error!("single instance: {why}");
                return 1;
            }
        }
    };
    // Only the instance that shows the window updates the jump list (`gui::run`,
    // once the interface language is known).
    let code = gui::run(&parsed, &paths);
    log_info!("Lorem exiting ({code})");
    code
}

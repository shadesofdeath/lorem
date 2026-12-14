//! Application entry point and top-level state.

pub mod args;
pub mod artist_radio;
pub mod artwork;
pub mod autoeq;
pub mod bpmscan;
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
pub mod menu_custom;
pub mod menus;
pub mod mini_player;
pub mod model;
pub mod organizer;
pub mod playback;
pub mod player;
pub mod playmodes;
pub mod plugins;
pub mod positions;
pub mod presence;
pub mod quick_tags;
pub mod radio;
pub mod reapply;
pub mod rgscan;
pub mod ripper;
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
use std::sync::atomic::{AtomicBool, Ordering};

/// Set when the window closes for a full restore (Faz 37): start again.
static RELAUNCH: AtomicBool = AtomicBool::new(false);

/// After the window closes, start Lorem again (File › Restore… › Full
/// restore): this instance lets go of the single-instance mutex first, so the
/// new one owns it and finishes the restore before reading anything.
pub fn request_relaunch() {
    RELAUNCH.store(true, Ordering::Release);
}

/// Starts this executable again, without arguments, with this environment
/// (`LOREM_HOME`, `LOREM_NULL_OUTPUT` and the rest stay).
fn relaunch() {
    let started = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).spawn());
    match started {
        Ok(_) => log_info!("Lorem: started again to finish the restore"),
        Err(e) => log_error!("restart after restore: {e}"),
    }
}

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
    let instance = if parsed.fixture_demo {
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
    // A full restore staged before the last exit (Faz 37) replaces the files
    // now, before they are read; the window reports how it went.
    if instance.is_some() {
        let applied = crate::config::backup::apply_pending(&paths);
        if applied.is_some() {
            paths.ensure();
        }
        crate::config::backup::set_outcome(applied);
    }
    // Only the instance that shows the window updates the jump list (`gui::run`,
    // once the interface language is known).
    let code = gui::run(&parsed, &paths);
    log_info!("Lorem exiting ({code})");
    if RELAUNCH.load(Ordering::Acquire) {
        drop(instance);
        relaunch();
    }
    code
}

//! Application entry point and top-level state.

pub mod args;
pub mod artwork;
pub mod commands;
pub mod controller;
pub mod dialogs;
pub mod fixture;
pub mod gui;
pub mod library;
pub mod loader;
pub mod lyricist;
pub mod lyrics_window;
pub mod menus;
pub mod model;
pub mod playback;
pub mod player;
pub mod radio;
pub mod rgscan;
pub mod saver;
pub mod tagedit;
pub mod tagger;

use crate::config::Paths;
use crate::util::log::{self, Level};
use crate::{log_error, log_info};

/// Runs the application; returns the process exit code.
pub fn run() -> i32 {
    let parsed = args::parse(std::env::args().skip(1));
    if let Some(opts) = &parsed.snapshot {
        for e in &parsed.errors {
            eprintln!("{e}");
        }
        return crate::ui::snapshot::run(opts);
    }
    let paths = Paths::resolve();
    paths.ensure();
    log::init(&paths.logs_dir(), Level::Info);
    log_info!("Lorem {} starting", crate::build_info::VERSION);
    for e in &parsed.errors {
        log_error!("command line: {e}");
    }
    let code = gui::run(&parsed, &paths);
    log_info!("Lorem exiting ({code})");
    code
}

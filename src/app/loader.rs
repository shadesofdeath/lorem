//! Background loading of files and folders (command line, later dialogs and drops):
//! expands folders and reads tags off the UI thread (§5.1), then wakes the window.

use crate::library::track::TrackInfo;
use crate::sys::window::Poster;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

/// What happens to loaded files (§16 command line).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddMode {
    /// Append to the active playlist.
    Add,
    /// Append and put them in the queue.
    Enqueue,
    /// Append and play the first one.
    Open,
}

#[derive(Debug)]
pub struct Loaded {
    pub mode: AddMode,
    pub tracks: Vec<TrackInfo>,
    /// `(path, reason)` of files that could not be read.
    pub errors: Vec<(String, String)>,
}

pub struct Loader {
    tx: Sender<Loaded>,
    rx: Receiver<Loaded>,
    wake: Option<(Poster, u32)>,
}

/// Reads the files (folders expanded) synchronously.
pub fn load_now(paths: &[PathBuf], mode: AddMode) -> Loaded {
    let files = crate::tags::read::expand(paths);
    let added = crate::sys::time::unix_now();
    let mut tracks = Vec::with_capacity(files.len());
    let mut errors = Vec::new();
    for f in files {
        match crate::tags::read::read(&f) {
            Ok(mut t) => {
                t.added = added;
                tracks.push(t);
            }
            Err(reason) => errors.push((f.to_string_lossy().into_owned(), reason)),
        }
    }
    Loaded {
        mode,
        tracks,
        errors,
    }
}

impl Loader {
    /// `wake`: the window message posted when a load finished.
    pub fn new(wake: Option<(Poster, u32)>) -> Loader {
        let (tx, rx) = mpsc::channel();
        Loader { tx, rx, wake }
    }

    pub fn load(&self, paths: Vec<PathBuf>, mode: AddMode) {
        let tx = self.tx.clone();
        let wake = self.wake;
        let spawned = std::thread::Builder::new()
            .name("lorem-load".into())
            .spawn(move || {
                let loaded = load_now(&paths, mode);
                if tx.send(loaded).is_ok() {
                    if let Some((p, msg)) = wake {
                        p.post(msg, 0, 0);
                    }
                }
            });
        if let Err(e) = spawned {
            crate::log_error!("loader thread: {e}");
        }
    }

    /// Finished loads, oldest first.
    pub fn take(&self) -> Vec<Loaded> {
        self.rx.try_iter().collect()
    }
}

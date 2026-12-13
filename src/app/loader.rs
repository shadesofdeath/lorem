//! Background loading off the UI thread (§5.1): files, folders (recursive) and
//! playlist files (M3U / M3U8 / PLS) become tracks with tags read; the existence
//! check of "Remove dead items" runs here too. Results wake the window.

use crate::library::track::TrackInfo;
use crate::playlist::format::{self, Entry};
use crate::sys::window::Poster;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};

/// What happens to loaded files.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddMode {
    /// Append to the active playlist.
    Add,
    /// Append and put them in the queue.
    Enqueue,
    /// Append and play the first one.
    Open,
    /// Insert into the playlist with this id (`Playlist::file_id`) at an index
    /// (Explorer drops, paste).
    Insert { playlist: u32, at: usize },
    /// A playlist file opened into a new tab (File › Load playlist…).
    NewTab,
    /// Fresh tags for tracks already shown (playlists restored at startup).
    Refresh,
}

#[derive(Debug)]
pub struct Loaded {
    pub mode: AddMode,
    pub tracks: Vec<TrackInfo>,
    /// `(path, reason)` of files that could not be read.
    pub errors: Vec<(String, String)>,
    /// The playlist file of a [`AddMode::NewTab`] load.
    pub source: Option<PathBuf>,
}

/// Result of a dead-item check: tracks of playlist `playlist` whose file is gone.
#[derive(Debug, PartialEq, Eq)]
pub struct Dead {
    pub playlist: u32,
    pub ids: Vec<u32>,
}

enum Done {
    Loaded(Loaded),
    Dead(Dead),
}

pub struct Loader {
    tx: Sender<Done>,
    rx: Receiver<Done>,
    wake: Option<(Poster, u32)>,
    loaded: Vec<Loaded>,
    dead: Vec<Dead>,
}

/// Playlist file extensions read as playlists when opened or dropped.
pub fn is_playlist_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .is_some_and(|e| matches!(e.as_str(), "m3u" | "m3u8" | "pls"))
}

/// Text of a playlist file: UTF-8 (BOM allowed), else the ANSI code page.
pub fn read_text(path: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    Ok(match String::from_utf8(bytes) {
        Ok(s) => s,
        Err(e) => crate::sys::text::ansi_to_string(e.as_bytes()),
    })
}

/// Entries of a playlist file, locations resolved against its folder.
pub fn read_playlist(path: &Path) -> Result<Vec<Entry>, String> {
    let text = read_text(path).map_err(|e| e.to_string())?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(format::detect_and_parse(&name, &text, path.parent()))
}

/// A track shown from playlist data alone (no tags read yet, a stream, or a
/// missing file).
pub use crate::playlist::persist::stub_track;

/// Reads one location: a local file's tags, else a stub (streams, missing files
/// inside playlists).
fn read_entry(e: &Entry, added: i64, errors: &mut Vec<(String, String)>) -> TrackInfo {
    if format::is_url(&e.location) {
        let mut t = stub_track(e);
        t.added = added;
        return t;
    }
    match crate::tags::read::read(Path::new(&e.location)) {
        Ok(mut t) => {
            t.added = added;
            t
        }
        Err(reason) => {
            if e.title.is_none() && e.duration_s.is_none() {
                errors.push((e.location.clone(), reason));
            }
            let mut t = stub_track(e);
            t.added = added;
            t
        }
    }
}

/// Reads the files (folders expanded, playlist files read) synchronously.
pub fn load_now(paths: &[PathBuf], mode: AddMode) -> Loaded {
    let added = crate::sys::time::unix_now();
    let mut tracks = Vec::new();
    let mut errors = Vec::new();
    let mut source = None;
    for p in paths {
        if is_playlist_file(p) && p.is_file() {
            source.get_or_insert_with(|| p.clone());
            match read_playlist(p) {
                Ok(entries) => {
                    tracks.extend(entries.iter().map(|e| read_entry(e, added, &mut errors)))
                }
                Err(reason) => errors.push((p.to_string_lossy().into_owned(), reason)),
            }
            continue;
        }
        let text = p.to_string_lossy();
        if format::is_url(&text) {
            let e = Entry {
                location: text.into_owned(),
                title: None,
                duration_s: None,
            };
            tracks.push(read_entry(&e, added, &mut errors));
            continue;
        }
        for f in crate::tags::read::expand(std::slice::from_ref(p)) {
            match crate::tags::read::read(&f) {
                Ok(mut t) => {
                    t.added = added;
                    tracks.push(t);
                }
                Err(reason) => errors.push((f.to_string_lossy().into_owned(), reason)),
            }
        }
    }
    Loaded {
        mode,
        tracks,
        errors,
        source,
    }
}

/// Fresh tags for `paths` (refresh after startup); unreadable files are skipped.
pub fn refresh_now(paths: &[String]) -> Loaded {
    let tracks = paths
        .iter()
        .filter(|p| !format::is_url(p))
        .filter_map(|p| crate::tags::read::read(Path::new(p)).ok())
        .collect();
    Loaded {
        mode: AddMode::Refresh,
        tracks,
        errors: Vec::new(),
        source: None,
    }
}

/// Ids of `tracks` whose local file no longer exists (streams are never dead).
pub fn dead_now(tracks: &[(u32, String)]) -> Vec<u32> {
    tracks
        .iter()
        .filter(|(_, p)| !format::is_url(p) && !Path::new(p).exists())
        .map(|(id, _)| *id)
        .collect()
}

/// Paths per refresh batch (each batch wakes the window once).
const REFRESH_BATCH: usize = 256;

impl Loader {
    /// `wake`: the window message posted when a job finished.
    pub fn new(wake: Option<(Poster, u32)>) -> Loader {
        let (tx, rx) = mpsc::channel();
        Loader {
            tx,
            rx,
            wake,
            loaded: Vec::new(),
            dead: Vec::new(),
        }
    }

    fn spawn(&self, job: impl FnOnce(&dyn Fn(Done) -> bool) + Send + 'static) {
        let tx = self.tx.clone();
        let wake = self.wake;
        let spawned = std::thread::Builder::new()
            .name("lorem-load".into())
            .spawn(move || {
                let send = |d: Done| -> bool {
                    if tx.send(d).is_err() {
                        return false;
                    }
                    if let Some((p, msg)) = wake {
                        p.post(msg, 0, 0);
                    }
                    true
                };
                job(&send);
            });
        if let Err(e) = spawned {
            crate::log_error!("loader thread: {e}");
        }
    }

    pub fn load(&self, paths: Vec<PathBuf>, mode: AddMode) {
        self.spawn(move |send| {
            send(Done::Loaded(load_now(&paths, mode)));
        });
    }

    /// Re-reads tags of `paths` in batches, at low priority.
    pub fn refresh(&self, paths: Vec<String>) {
        if paths.is_empty() {
            return;
        }
        self.spawn(move |send| {
            crate::sys::process::enter_background_mode();
            for chunk in paths.chunks(REFRESH_BATCH) {
                if !send(Done::Loaded(refresh_now(chunk))) {
                    break;
                }
            }
        });
    }

    /// Checks which of `tracks` (id, path) of playlist `playlist` are missing.
    pub fn check_dead(&self, playlist: u32, tracks: Vec<(u32, String)>) {
        self.spawn(move |send| {
            let ids = dead_now(&tracks);
            send(Done::Dead(Dead { playlist, ids }));
        });
    }

    fn drain(&mut self) {
        for d in self.rx.try_iter() {
            match d {
                Done::Loaded(l) => self.loaded.push(l),
                Done::Dead(d) => self.dead.push(d),
            }
        }
    }

    /// Finished loads, oldest first.
    pub fn take(&mut self) -> Vec<Loaded> {
        self.drain();
        std::mem::take(&mut self.loaded)
    }

    /// Finished dead-item checks, oldest first.
    pub fn take_dead(&mut self) -> Vec<Dead> {
        self.drain();
        std::mem::take(&mut self.dead)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::fixtures::{sweep, write_wav, Pcm};

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lorem-loader-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("dir");
        d
    }

    #[test]
    fn playlist_files_urls_and_missing_entries() {
        let dir = temp_dir("pl");
        let a = dir.join("a.wav");
        write_wav(&a, 44100, 2, Pcm::I16, &sweep(44100, 2, 4410, 0.5)).expect("wav");
        let list = dir.join("mix.m3u8");
        std::fs::write(
            &list,
            "#EXTM3U\r\n#EXTINF:3,Ghost - Gone\r\nmissing.flac\r\na.wav\r\n#EXTINF:-1,Radio\r\nhttp://example.invalid/stream\r\n",
        )
        .expect("m3u");
        let l = load_now(std::slice::from_ref(&list), AddMode::NewTab);
        assert_eq!(l.source.as_deref(), Some(list.as_path()));
        assert_eq!(l.tracks.len(), 3);
        assert_eq!(l.tracks[0].artist, "Ghost");
        assert_eq!(l.tracks[0].title, "Gone");
        assert_eq!(l.tracks[0].duration_ms, 3000);
        assert!(l.tracks[0].path.ends_with("missing.flac"));
        assert_eq!(l.tracks[1].path, a.to_string_lossy());
        assert_eq!(l.tracks[1].samplerate, 44100);
        assert!(l.tracks[2].is_stream());
        assert_eq!(l.tracks[2].title, "Radio");
        assert!(l.errors.is_empty(), "{:?}", l.errors);

        // Dead check: the missing file and nothing else.
        let dead = dead_now(&[
            (1, l.tracks[0].path.clone()),
            (2, l.tracks[1].path.clone()),
            (3, l.tracks[2].path.clone()),
        ]);
        assert_eq!(dead, vec![1]);

        // Refresh skips unreadable files and streams.
        let r = refresh_now(&[l.tracks[0].path.clone(), l.tracks[1].path.clone()]);
        assert_eq!(r.tracks.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ansi_playlists_decode() {
        let dir = temp_dir("ansi");
        let list = dir.join("old.m3u");
        // "Café.mp3" in Windows-1252 (not valid UTF-8).
        std::fs::write(&list, b"Caf\xe9.mp3\r\n").expect("m3u");
        let e = read_playlist(&list).expect("read");
        assert_eq!(e.len(), 1);
        assert!(e[0].location.ends_with(".mp3"));
        assert!(!e[0].location.contains('\u{FFFD}'));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

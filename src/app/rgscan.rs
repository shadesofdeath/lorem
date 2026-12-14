//! ReplayGain scan job (README §8.1): measures the files on (cores − 1) threads, reports
//! progress for the status bar (`ReplayGain: 12 / 46`) and the results window, and
//! returns every file's values — track values always, album values when scanning as
//! albums (Faz 46: with sample and true peak and the loudness range). The tag edits
//! come from [`RgResult::edit`] once the results window says so.

use crate::audio::replaygain::{self, Measurement, Values};
use crate::sys::window::Poster;
use crate::tags::write::Edit;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;

/// Window message that wakes the UI for [`RgEvent`]s.
pub const APP_RGSCAN: u32 = 8;

/// One file to measure.
#[derive(Clone, Debug, PartialEq)]
pub struct ScanFile {
    pub path: String,
    pub start_ms: u64,
    pub end_ms: Option<u64>,
    /// Album group (scan as albums); `None` = a track of its own.
    pub group: Option<usize>,
}

#[derive(Debug)]
pub enum RgEvent {
    /// `done` of `total` files measured; `last` is the one that just finished.
    Progress {
        done: usize,
        total: usize,
        last: Option<(usize, Result<Values, String>)>,
    },
    /// Every file's values, or why it was skipped, in the order given.
    Done { results: Vec<RgResult> },
}

/// One file's outcome.
#[derive(Clone, Debug, PartialEq)]
pub struct RgResult {
    pub path: String,
    pub track: Result<Values, String>,
    /// The album's values (scan as albums, the file in a measured album).
    pub album: Option<Values>,
}

impl RgResult {
    /// The `REPLAYGAIN_*` tag edit; `true_peak`: the peak tags take the true peak.
    pub fn edit(&self, true_peak: bool) -> Option<Edit> {
        let track = self.track.as_ref().ok()?;
        Some(Edit::ReplayGain {
            track: Some(track.texts(true_peak)),
            album: self.album.map(|a| a.texts(true_peak)),
        })
    }
}

/// Handle owned by the UI thread; dropping it cancels the scan.
pub struct RgScan {
    events: Receiver<RgEvent>,
    posted: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl RgScan {
    /// Starts measuring `files`; `poster` wakes the UI (none in tests).
    pub fn start(files: Vec<ScanFile>, poster: Option<Poster>) -> RgScan {
        let (etx, erx) = mpsc::channel::<RgEvent>();
        let posted = Arc::new(AtomicBool::new(false));
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&posted);
        let send = move |e: RgEvent| {
            if etx.send(e).is_ok() && !flag.swap(true, Ordering::AcqRel) {
                if let Some(p) = &poster {
                    p.post(APP_RGSCAN, 0, 0);
                }
            }
        };
        let stop = Arc::clone(&cancel);
        let thread = std::thread::Builder::new()
            .name("lorem-rgscan".into())
            .spawn(move || run(files, &stop, send))
            .ok();
        RgScan {
            events: erx,
            posted,
            cancel,
            thread,
        }
    }

    /// Everything reported since the last call (re-arms the UI wake-up).
    pub fn take(&self) -> Vec<RgEvent> {
        self.posted.store(false, Ordering::Release);
        self.events.try_iter().collect()
    }

    /// The scan finished (or its thread is gone).
    pub fn finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }
}

impl Drop for RgScan {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Threads for measuring: cores − 1, at least one.
fn workers(files: usize) -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    cores.saturating_sub(1).max(1).min(files.max(1))
}

fn run(files: Vec<ScanFile>, cancel: &AtomicBool, send: impl Fn(RgEvent)) {
    let total = files.len();
    send(RgEvent::Progress {
        done: 0,
        total,
        last: None,
    });
    let next = AtomicUsize::new(0);
    let (tx, rx) = mpsc::channel::<(usize, Result<Measurement, String>)>();
    let mut measured: Vec<Option<Result<Measurement, String>>> = (0..total).map(|_| None).collect();
    std::thread::scope(|s| {
        for _ in 0..workers(total) {
            let tx: Sender<_> = tx.clone();
            let (files, next) = (&files, &next);
            s.spawn(move || loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(f) = files.get(i) else {
                    break;
                };
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let r = replaygain::measure(Path::new(&f.path), f.start_ms, f.end_ms, cancel);
                if tx.send((i, r)).is_err() {
                    break;
                }
            });
        }
        drop(tx);
        for (n, (i, r)) in rx.into_iter().enumerate() {
            let values = r.as_ref().map(Measurement::values).map_err(Clone::clone);
            if let Some(slot) = measured.get_mut(i) {
                *slot = Some(r);
            }
            send(RgEvent::Progress {
                done: n + 1,
                total,
                last: Some((i, values)),
            });
        }
    });
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    send(RgEvent::Done {
        results: results(&files, &measured),
    });
}

/// The results of the measurements: track values, plus album values of the group.
fn results(files: &[ScanFile], measured: &[Option<Result<Measurement, String>>]) -> Vec<RgResult> {
    let ok = |i: usize| match measured.get(i) {
        Some(Some(Ok(m))) => Some(m),
        _ => None,
    };
    let mut albums = std::collections::HashMap::new();
    for (i, f) in files.iter().enumerate() {
        if let (Some(g), Some(m)) = (f.group, ok(i)) {
            albums.entry(g).or_insert_with(Vec::new).push(m);
        }
    }
    let album_values: std::collections::HashMap<usize, _> = albums
        .into_iter()
        .filter_map(|(g, ms)| replaygain::album(&ms).map(|v| (g, v)))
        .collect();
    files
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let track = match measured.get(i) {
                Some(Some(Ok(m))) => Ok(m.values()),
                Some(Some(Err(e))) => Err(e.clone()),
                _ => Err(crate::t!("error.not_measured").into()),
            };
            let album = match &track {
                Ok(_) => f.group.and_then(|g| album_values.get(&g)).copied(),
                Err(_) => None,
            };
            RgResult {
                path: f.path.clone(),
                track,
                album,
            }
        })
        .collect()
}

/// Album groups for "Scan as albums": album + album artist (artist when empty),
/// case-insensitive; untagged albums are tracks of their own.
pub fn album_groups(tracks: &[&crate::library::track::TrackInfo]) -> Vec<Option<usize>> {
    let mut keys: Vec<(String, String)> = Vec::new();
    tracks
        .iter()
        .map(|t| {
            let album = t.album.trim().to_lowercase();
            if album.is_empty() {
                return None;
            }
            let artist = if t.album_artist.trim().is_empty() {
                t.artist.trim()
            } else {
                t.album_artist.trim()
            }
            .to_lowercase();
            let key = (album, artist);
            Some(match keys.iter().position(|k| *k == key) {
                Some(i) => i,
                None => {
                    keys.push(key);
                    keys.len() - 1
                }
            })
        })
        .collect()
}

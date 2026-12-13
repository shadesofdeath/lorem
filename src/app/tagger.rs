//! Tag writer thread (§11): reads the fields shown by the Properties window and
//! writes tag edits away from the UI thread. Results come back through
//! `APP_TAGS`; written files are read again so the library and the open
//! playlists can show the new tags.

use crate::library::track::TrackInfo;
use crate::sys::window::Poster;
use crate::tags::fields::{self, Fields};
use crate::tags::write::{self, Edit};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;

/// Window message that wakes the UI for [`TagEvent`]s.
pub const APP_TAGS: u32 = 5;

/// Tag edits for some files: (path, edits).
pub type Batch = Vec<(String, Vec<Edit>)>;

#[derive(Debug)]
pub enum TagEvent {
    /// The fields of the files asked for by read request `seq`.
    Fields {
        seq: u64,
        files: Vec<(String, Result<Fields, String>)>,
    },
    /// A write batch finished: every file's fresh information, or the error.
    Written {
        results: Vec<(String, Result<TrackInfo, String>)>,
    },
}

enum Job {
    Read { seq: u64, paths: Vec<String> },
    Write(Batch),
    Quit,
}

/// Handle owned by the UI thread; dropping it stops the thread after the jobs
/// already sent.
pub struct Tagger {
    tx: Sender<Job>,
    events: Receiver<TagEvent>,
    posted: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Tagger {
    /// Starts the thread; `poster` wakes the UI (none in tests).
    pub fn start(poster: Option<Poster>) -> Tagger {
        let (tx, rx) = mpsc::channel::<Job>();
        let (etx, erx) = mpsc::channel::<TagEvent>();
        let posted = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&posted);
        let send = move |e: TagEvent| {
            if etx.send(e).is_ok() && !flag.swap(true, Ordering::AcqRel) {
                if let Some(p) = &poster {
                    p.post(APP_TAGS, 0, 0);
                }
            }
        };
        let thread = std::thread::Builder::new()
            .name("lorem-tags".into())
            .spawn(move || worker(rx, send))
            .ok();
        Tagger {
            tx,
            events: erx,
            posted,
            thread,
        }
    }

    /// Reads the fields of `paths` (answered with [`TagEvent::Fields`]).
    pub fn read(&self, seq: u64, paths: Vec<String>) {
        let _ = self.tx.send(Job::Read { seq, paths });
    }

    /// Writes a batch (answered with [`TagEvent::Written`]).
    pub fn write(&self, batch: Batch) {
        if !batch.is_empty() {
            let _ = self.tx.send(Job::Write(batch));
        }
    }

    /// Everything reported since the last call (re-arms the UI wake-up).
    pub fn take(&self) -> Vec<TagEvent> {
        self.posted.store(false, Ordering::Release);
        self.events.try_iter().collect()
    }
}

impl Drop for Tagger {
    fn drop(&mut self) {
        let _ = self.tx.send(Job::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn worker(rx: Receiver<Job>, send: impl Fn(TagEvent)) {
    while let Ok(job) = rx.recv() {
        match job {
            Job::Quit => break,
            Job::Read { seq, paths } => {
                let files = paths
                    .into_iter()
                    .map(|p| {
                        let f = fields::read_fields(Path::new(&p));
                        (p, f)
                    })
                    .collect();
                send(TagEvent::Fields { seq, files });
            }
            Job::Write(batch) => {
                let results = batch
                    .into_iter()
                    .map(|(p, edits)| {
                        let path = Path::new(&p);
                        let r =
                            write::write(path, &edits).and_then(|()| crate::tags::read::read(path));
                        (p, r)
                    })
                    .collect();
                send(TagEvent::Written { results });
            }
        }
    }
}

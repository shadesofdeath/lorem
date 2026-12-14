//! BPM and key analysis job (Faz 44): analyses the files on (cores − 1) threads, at
//! most [`MAX_WORKERS`], reports progress for the results window and the status bar
//! (`BPM and key: 12 / 46`) and returns every file's [`Analysis`]. Nothing is
//! written here: the results window asks first.

use crate::audio::bpmkey::{self, Analysis};
use crate::sys::window::Poster;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;

/// Window message that wakes the UI for [`BpmEvent`]s.
pub const APP_BPMSCAN: u32 = 41;
/// Upper bound on analysis threads (each holds a few megabytes).
pub const MAX_WORKERS: usize = 8;

/// One file (or CUE region) to analyse.
#[derive(Clone, Debug, PartialEq)]
pub struct BpmFile {
    pub path: String,
    pub start_ms: u64,
    pub end_ms: Option<u64>,
}

#[derive(Debug)]
pub enum BpmEvent {
    /// `done` of `total` files analysed; `last` is the one that just finished.
    Progress {
        done: usize,
        total: usize,
        last: Option<(usize, Result<Analysis, String>)>,
    },
    /// Every file's analysis, or why it has none, in the order given.
    Done {
        results: Vec<Result<Analysis, String>>,
    },
}

/// Handle owned by the UI thread; dropping it cancels the job.
pub struct BpmScan {
    events: Receiver<BpmEvent>,
    posted: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl BpmScan {
    /// Starts analysing `files`; `poster` wakes the UI (none in tests).
    pub fn start(files: Vec<BpmFile>, poster: Option<Poster>) -> BpmScan {
        let (etx, erx) = mpsc::channel::<BpmEvent>();
        let posted = Arc::new(AtomicBool::new(false));
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&posted);
        let send = move |e: BpmEvent| {
            if etx.send(e).is_ok() && !flag.swap(true, Ordering::AcqRel) {
                if let Some(p) = &poster {
                    p.post(APP_BPMSCAN, 0, 0);
                }
            }
        };
        let stop = Arc::clone(&cancel);
        let thread = std::thread::Builder::new()
            .name("lorem-bpmscan".into())
            .spawn(move || run(files, &stop, send))
            .ok();
        BpmScan {
            events: erx,
            posted,
            cancel,
            thread,
        }
    }

    /// Everything reported since the last call (re-arms the UI wake-up).
    pub fn take(&self) -> Vec<BpmEvent> {
        self.posted.store(false, Ordering::Release);
        self.events.try_iter().collect()
    }

    /// The job finished (or its thread is gone).
    pub fn finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    /// Stops the job (the files being analysed stop at their next block).
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for BpmScan {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Threads: cores − 1, at least one, at most [`MAX_WORKERS`] and the file count.
pub fn workers(files: usize) -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    cores
        .saturating_sub(1)
        .clamp(1, MAX_WORKERS)
        .min(files.max(1))
}

fn run(files: Vec<BpmFile>, cancel: &AtomicBool, send: impl Fn(BpmEvent)) {
    let total = files.len();
    send(BpmEvent::Progress {
        done: 0,
        total,
        last: None,
    });
    let next = AtomicUsize::new(0);
    let (tx, rx) = mpsc::channel::<(usize, Result<Analysis, String>)>();
    let mut results: Vec<Option<Result<Analysis, String>>> = (0..total).map(|_| None).collect();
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
                let r = bpmkey::analyze_file(Path::new(&f.path), f.start_ms, f.end_ms, cancel);
                if tx.send((i, r)).is_err() {
                    break;
                }
            });
        }
        drop(tx);
        for (n, (i, r)) in rx.into_iter().enumerate() {
            if let Some(slot) = results.get_mut(i) {
                *slot = Some(r.clone());
            }
            send(BpmEvent::Progress {
                done: n + 1,
                total,
                last: Some((i, r)),
            });
        }
    });
    if cancel.load(Ordering::Relaxed) {
        return;
    }
    send(BpmEvent::Done {
        results: results
            .into_iter()
            .map(|r| r.unwrap_or_else(|| Err(crate::t!("error.not_measured").into())))
            .collect(),
    });
}

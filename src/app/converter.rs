//! The converter's worker threads (Faz 21): runs [`transcode::convert`] jobs in
//! parallel and reports per-file progress and results to the UI thread (one
//! coalesced `APP_CONVERT` message wakes it, as the ReplayGain scanner does).
//!
//! [`transcode::convert`]: crate::transcode::convert::convert

use crate::sys::window::Poster;
use crate::transcode::convert::{self, Codec, Existing, Failure, Job, Outcome};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub const APP_CONVERT: u32 = 17;

/// Progress reports of one file come at most this often.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);

#[derive(Clone, Debug, PartialEq)]
pub enum ConvertEvent {
    /// Job `index` started.
    Started { index: usize },
    /// Job `index` is this far (0–1).
    Progress { index: usize, fraction: f32 },
    /// Job `index` ended.
    Finished {
        index: usize,
        result: Result<Outcome, Failure>,
    },
    /// Every job ended (or the run was stopped); always the last event.
    Done,
}

/// What every job of a run uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunOptions {
    pub codec: Codec,
    pub quality: u32,
    pub existing: Existing,
}

pub struct Conversion {
    events: Receiver<ConvertEvent>,
    posted: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Threads for converting: cores − 1, at least one, at most 8 and the job count.
pub fn workers(jobs: usize) -> usize {
    let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
    cores.saturating_sub(1).clamp(1, 8).min(jobs.max(1))
}

impl Conversion {
    /// Starts converting `jobs` on `threads` workers (0 = [`workers`]); `poster`
    /// wakes the UI (none in tests).
    pub fn start(
        jobs: Vec<Job>,
        opts: RunOptions,
        threads: usize,
        poster: Option<Poster>,
    ) -> Conversion {
        let (tx, rx) = mpsc::channel::<ConvertEvent>();
        let posted = Arc::new(AtomicBool::new(false));
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&posted);
        let send = move |e: ConvertEvent| {
            if tx.send(e).is_ok() && !flag.swap(true, Ordering::AcqRel) {
                if let Some(p) = &poster {
                    p.post(APP_CONVERT, 0, 0);
                }
            }
        };
        let threads = if threads == 0 {
            workers(jobs.len())
        } else {
            threads.min(jobs.len().max(1))
        };
        let stop = Arc::clone(&cancel);
        let thread = std::thread::Builder::new()
            .name("lorem-convert".into())
            .spawn(move || run(&jobs, opts, threads, &stop, send))
            .ok();
        Conversion {
            events: rx,
            posted,
            cancel,
            thread,
        }
    }

    /// Everything reported since the last call (re-arms the UI wake-up).
    pub fn take(&self) -> Vec<ConvertEvent> {
        self.posted.store(false, Ordering::Release);
        self.events.try_iter().collect()
    }

    /// Asks the workers to stop: the files being written are discarded, the ones
    /// not started are reported as cancelled.
    pub fn stop(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn stopping(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    /// The run ended (or its thread is gone).
    pub fn finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }
}

impl Drop for Conversion {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(
    jobs: &[Job],
    opts: RunOptions,
    threads: usize,
    cancel: &AtomicBool,
    send: impl Fn(ConvertEvent) + Sync,
) {
    let next = AtomicUsize::new(0);
    std::thread::scope(|s| {
        for n in 0..threads {
            let (next, send) = (&next, &send);
            let spawned = std::thread::Builder::new()
                .name(format!("lorem-convert-{n}"))
                .spawn_scoped(s, move || loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(job) = jobs.get(index) else {
                        break;
                    };
                    if cancel.load(Ordering::Relaxed) {
                        send(ConvertEvent::Finished {
                            index,
                            result: Err(Failure::Cancelled),
                        });
                        continue;
                    }
                    send(ConvertEvent::Started { index });
                    let mut last = Instant::now();
                    let mut progress = |fraction: f32| {
                        if fraction < 1.0 && last.elapsed() < PROGRESS_EVERY {
                            return;
                        }
                        last = Instant::now();
                        send(ConvertEvent::Progress { index, fraction });
                    };
                    let result = convert::convert(
                        job,
                        opts.codec,
                        opts.quality,
                        opts.existing,
                        cancel,
                        &mut progress,
                    );
                    send(ConvertEvent::Finished { index, result });
                });
            if spawned.is_err() && n == 0 {
                // Not even one worker: report every job instead of hanging.
                for index in 0..jobs.len() {
                    send(ConvertEvent::Finished {
                        index,
                        result: Err(Failure::Write("cannot start a thread".into())),
                    });
                }
                break;
            }
        }
    });
    send(ConvertEvent::Done);
}

/// Running totals of a conversion, for the window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Tally {
    pub total: usize,
    pub converted: usize,
    pub skipped: usize,
    pub failed: usize,
    pub cancelled: usize,
    /// (job index, failure) of every failed job, in the order they ended.
    pub failures: Vec<(usize, Failure)>,
    /// (job index, warning) of converted files whose tags could not be written.
    pub warnings: Vec<(usize, String)>,
    /// Done fraction of the jobs in progress, by job index.
    pub running: Vec<(usize, f32)>,
    pub done: bool,
}

impl Tally {
    pub fn new(total: usize) -> Tally {
        Tally {
            total,
            ..Tally::default()
        }
    }

    pub fn ended(&self) -> usize {
        self.converted + self.skipped + self.failed + self.cancelled
    }

    /// Overall done fraction: ended jobs plus the parts of running ones.
    pub fn fraction(&self) -> f32 {
        if self.total == 0 {
            return 1.0;
        }
        let partial: f32 = self.running.iter().map(|(_, f)| f.clamp(0.0, 1.0)).sum();
        ((self.ended() as f32 + partial) / self.total as f32).clamp(0.0, 1.0)
    }

    pub fn apply(&mut self, e: &ConvertEvent) {
        match e {
            ConvertEvent::Started { index } => {
                if !self.running.iter().any(|(i, _)| i == index) {
                    self.running.push((*index, 0.0));
                }
            }
            ConvertEvent::Progress { index, fraction } => {
                if let Some(r) = self.running.iter_mut().find(|(i, _)| i == index) {
                    r.1 = *fraction;
                }
            }
            ConvertEvent::Finished { index, result } => {
                self.running.retain(|(i, _)| i != index);
                match result {
                    Ok(Outcome::Converted { warning, .. }) => {
                        self.converted += 1;
                        if let Some(w) = warning {
                            self.warnings.push((*index, w.clone()));
                        }
                    }
                    Ok(Outcome::Skipped(_)) => self.skipped += 1,
                    Err(Failure::Cancelled) => self.cancelled += 1,
                    Err(f) => {
                        self.failed += 1;
                        self.failures.push((*index, f.clone()));
                    }
                }
            }
            ConvertEvent::Done => {
                self.running.clear();
                self.done = true;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn the_tally_follows_the_events() {
        let mut t = Tally::new(4);
        assert_eq!(t.fraction(), 0.0);
        t.apply(&ConvertEvent::Started { index: 0 });
        t.apply(&ConvertEvent::Started { index: 1 });
        t.apply(&ConvertEvent::Progress {
            index: 0,
            fraction: 0.5,
        });
        assert!((t.fraction() - 0.125).abs() < 1e-6);
        t.apply(&ConvertEvent::Finished {
            index: 0,
            result: Ok(Outcome::Converted {
                path: PathBuf::from("a.flac"),
                warning: Some("tags".into()),
            }),
        });
        t.apply(&ConvertEvent::Finished {
            index: 1,
            result: Err(Failure::Source("broken".into())),
        });
        t.apply(&ConvertEvent::Finished {
            index: 2,
            result: Ok(Outcome::Skipped(PathBuf::from("c.flac"))),
        });
        t.apply(&ConvertEvent::Finished {
            index: 3,
            result: Err(Failure::Cancelled),
        });
        t.apply(&ConvertEvent::Done);
        assert_eq!(
            (t.converted, t.failed, t.skipped, t.cancelled, t.ended()),
            (1, 1, 1, 1, 4)
        );
        assert_eq!(t.failures, vec![(1, Failure::Source("broken".into()))]);
        assert_eq!(t.warnings, vec![(0, "tags".to_string())]);
        assert!(t.done && t.running.is_empty());
        assert_eq!(t.fraction(), 1.0);
        assert_eq!(Tally::new(0).fraction(), 1.0);
    }

    #[test]
    fn an_empty_run_ends_at_once() {
        let opts = RunOptions {
            codec: Codec::Flac,
            quality: 5,
            existing: Existing::Skip,
        };
        let c = Conversion::start(Vec::new(), opts, 0, None);
        let mut events = Vec::new();
        for _ in 0..200 {
            events.extend(c.take());
            if events.contains(&ConvertEvent::Done) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(events, vec![ConvertEvent::Done]);
        assert!(workers(1) == 1 && workers(100) >= 1);
    }
}

//! File organizer (Faz 22): runs the `library::organize` engine for the window.
//!
//! * [`Planner`]: the preview, planned again on a thread whenever the choices
//!   change (planning checks the disk); only the newest request is answered.
//! * [`Run`]: moving, copying or renaming the files, or undoing a run, on a
//!   thread, with progress. The caller pauses the library watcher first and
//!   hands over a receiver that says it is paused (`wait`).
//! * [`settle_all`]: what startup does with journals of earlier runs (the
//!   window closed by a crash): their results are kept (an interrupted run's
//!   unfinished files are rolled back) and the database steps still owed come
//!   back.

use crate::library::organize::{
    self, ExecOptions, JournalError, Options, Plan, PlanError, Report, UndoReport,
};
use crate::library::track::TrackInfo;
use crate::sys::window::Poster;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// `WM_APP` offset of the organizer's wake-ups.
pub const APP_ORGANIZE: u32 = 18;
/// Library tree requests of Library › Organize library files… start here (below
/// the health center's `HEALTH_SEQ`, above the tree's own numbers).
pub const ORGANIZE_SEQ: u64 = 1 << 61;
/// Progress is reported at most this often.
const PROGRESS_EVERY: Duration = Duration::from_millis(100);
/// How often a run waiting for the library watcher checks for Stop.
const WAIT_STEP: Duration = Duration::from_millis(100);

fn wake(poster: Option<Poster>, posted: &AtomicBool) {
    if !posted.swap(true, Ordering::AcqRel) {
        if let Some(p) = poster {
            p.post(APP_ORGANIZE, 0, 0);
        }
    }
}

/// A plan and the request number it answers.
pub type Planned = (u64, Result<Plan, PlanError>);

/// Plans on a thread: the newest request wins.
pub struct Planner {
    tx: Option<Sender<(u64, Options)>>,
    results: Arc<Mutex<Option<Planned>>>,
    posted: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Planner {
    pub fn start(tracks: Arc<Vec<TrackInfo>>, poster: Option<Poster>) -> Planner {
        let (tx, rx) = mpsc::channel::<(u64, Options)>();
        let results = Arc::new(Mutex::new(None));
        let posted = Arc::new(AtomicBool::new(false));
        let (out, p) = (results.clone(), posted.clone());
        let thread = std::thread::Builder::new()
            .name("organize-plan".into())
            .spawn(move || {
                while let Ok(mut req) = rx.recv() {
                    // Only the newest request matters.
                    while let Ok(newer) = rx.try_recv() {
                        req = newer;
                    }
                    let (seq, options) = req;
                    let plan = organize::plan(&tracks, &options);
                    if let Ok(mut r) = out.lock() {
                        *r = Some((seq, plan));
                    }
                    wake(poster, &p);
                }
            })
            .ok();
        Planner {
            tx: Some(tx),
            results,
            posted,
            thread,
        }
    }

    pub fn request(&self, seq: u64, options: Options) {
        if let Some(tx) = &self.tx {
            let _ = tx.send((seq, options));
        }
    }

    /// The newest plan, once it is there.
    pub fn take(&self) -> Option<Planned> {
        self.posted.store(false, Ordering::Release);
        self.results.lock().ok()?.take()
    }
}

impl Drop for Planner {
    fn drop(&mut self) {
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// What a run reports.
#[derive(Debug)]
pub enum RunEvent {
    /// The library is still busy (a scan): the run waits for its watcher to
    /// pause.
    Waiting,
    /// `done` of `total` ops finished; bytes of the whole run.
    Progress {
        done: usize,
        total: usize,
        bytes: u64,
        total_bytes: u64,
    },
    /// The files are where they go (or as far as the run got).
    Finished(Report),
    /// An undo finished.
    Undone(Result<UndoReport, JournalError>),
    /// The journal could not be started (nothing was moved).
    Failed(JournalError),
}

/// A run or an undo on a thread.
pub struct Run {
    events: Arc<Mutex<Vec<RunEvent>>>,
    posted: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Run {
    /// Runs `plan`, keeping its journal in `journal_dir`; waits for `wait` (the
    /// library watcher paused) first.
    pub fn execute(
        plan: Plan,
        journal_dir: PathBuf,
        options: ExecOptions,
        wait: Option<Receiver<()>>,
        poster: Option<Poster>,
    ) -> Run {
        let total = plan.ready();
        Run::spawn("organize-run", poster, wait, move |cancel, push| {
            let mut done = 0;
            let mut last = Instant::now();
            let mut bytes = (0, plan.bytes());
            let result =
                organize::execute(&plan, &journal_dir, &options, cancel, &mut |e| match e {
                    organize::Event::Started { .. } => {}
                    organize::Event::Bytes { done, total } => bytes = (done, total),
                    organize::Event::Finished { .. } => {
                        done += 1;
                        if last.elapsed() >= PROGRESS_EVERY {
                            last = Instant::now();
                            push(RunEvent::Progress {
                                done,
                                total,
                                bytes: bytes.0,
                                total_bytes: bytes.1,
                            });
                        }
                    }
                });
            match result {
                Ok(report) => push(RunEvent::Finished(report)),
                Err(e) => push(RunEvent::Failed(e)),
            }
        })
    }

    /// Undoes the run of `journal`.
    pub fn undo(journal: PathBuf, wait: Option<Receiver<()>>, poster: Option<Poster>) -> Run {
        Run::spawn("organize-undo", poster, wait, move |cancel, push| {
            let r = organize::undo(&journal, cancel, &mut |_| {});
            push(RunEvent::Undone(r));
        })
    }

    fn spawn(
        name: &str,
        poster: Option<Poster>,
        wait: Option<Receiver<()>>,
        f: impl FnOnce(&AtomicBool, &mut dyn FnMut(RunEvent)) + Send + 'static,
    ) -> Run {
        let events = Arc::new(Mutex::new(Vec::new()));
        let posted = Arc::new(AtomicBool::new(false));
        let cancel = Arc::new(AtomicBool::new(false));
        let (e, p, c) = (events.clone(), posted.clone(), cancel.clone());
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || {
                let mut push = |ev: RunEvent| {
                    if let Ok(mut q) = e.lock() {
                        q.push(ev);
                    }
                    wake(poster, &p);
                };
                if let Some(w) = wait {
                    // The library pauses its watcher between its jobs (a scan
                    // finishes first), else moves would look like removals and
                    // additions. Stop works meanwhile; a run stopped here moves
                    // nothing.
                    let mut told = false;
                    loop {
                        match w.recv_timeout(WAIT_STEP) {
                            Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                if c.load(Ordering::Relaxed) {
                                    break;
                                }
                                if !told {
                                    told = true;
                                    push(RunEvent::Waiting);
                                }
                            }
                        }
                    }
                }
                f(&c, &mut push);
            })
            .ok();
        Run {
            events,
            posted,
            cancel,
            thread,
        }
    }

    pub fn take(&self) -> Vec<RunEvent> {
        self.posted.store(false, Ordering::Release);
        self.events
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default()
    }

    pub fn stop(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    pub fn stopping(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        // A window closed mid-run: the run stops between files (a partial copy is
        // removed) and its journal keeps what was done for the next start.
        self.stop();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Database steps and moved files a settled journal still owes.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Settled {
    pub steps: Vec<(String, String)>,
    pub moved: Vec<(String, String)>,
}

/// Keeps every earlier run of `dir` (startup): interrupted runs are rolled back
/// where they stopped, backups and temporary files go, journals are deleted
/// (unless problems remain) and the database steps never applied come back:
/// apply them once, in order.
pub fn settle_all(dir: &Path) -> Settled {
    let mut out = Settled::default();
    for j in organize::journals(dir) {
        match organize::settle(&j.path) {
            Ok(r) => {
                crate::log_info!(
                    "organizer: kept the run of {} ({} database steps owed)",
                    j.path.display(),
                    r.steps.len()
                );
                out.steps.extend(r.steps);
                out.moved.extend(r.moved);
            }
            Err(e) => crate::log_error!("organize journal {}: {e:?}", j.path.display()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::organize::Mode;

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("lorem-organizer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    fn track(path: &Path, title: &str, no: u32) -> TrackInfo {
        TrackInfo {
            path: path.to_string_lossy().into_owned(),
            title: title.into(),
            artist: "Northern Static".into(),
            album_artist: "Northern Static".into(),
            album: "Low Tide Radio".into(),
            track_no: no,
            ..TrackInfo::default()
        }
    }

    fn wait<T>(mut f: impl FnMut() -> Option<T>) -> T {
        let start = Instant::now();
        loop {
            if let Some(v) = f() {
                return v;
            }
            assert!(start.elapsed() < Duration::from_secs(30), "timed out");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn plan_run_and_undo_on_threads() {
        let dir = scratch("run");
        let src = dir.join("in");
        std::fs::create_dir_all(&src).expect("src");
        let a = src.join("a.flac");
        let b = src.join("b.flac");
        std::fs::write(&a, b"one").expect("a");
        std::fs::write(&b, b"two").expect("b");
        let tracks = Arc::new(vec![
            track(&a, "Harbour Lights", 1),
            track(&b, "Static Bloom", 2),
        ]);
        let root = dir.join("out");
        let planner = Planner::start(tracks, None);
        let mut options = Options {
            mode: Mode::Move,
            root: root.clone(),
            ..Options::default()
        };
        // Two requests at once: the newest is answered.
        planner.request(1, options.clone());
        options.template = "%title%".into();
        planner.request(2, options.clone());
        let (seq, plan) = wait(|| planner.take().filter(|(s, _)| *s == 2));
        assert_eq!(seq, 2);
        let plan = plan.expect("plan");
        assert_eq!(plan.ready(), 2);
        assert!(plan
            .ops
            .iter()
            .any(|o| o.to == root.join("Harbour Lights.flac")));

        let journals = dir.join("journals");
        let (tx, rx) = mpsc::channel();
        tx.send(()).expect("ack");
        let run = Run::execute(
            plan,
            journals.clone(),
            ExecOptions {
                remove_empty_folders: true,
                keep: Vec::new(),
            },
            Some(rx),
            None,
        );
        let report = wait(|| {
            run.take().into_iter().find_map(|e| match e {
                RunEvent::Finished(r) => Some(r),
                _ => None,
            })
        });
        drop(run);
        assert_eq!(report.done(), 2, "{report:?}");
        assert!(root.join("Static Bloom.flac").exists());
        assert!(!src.exists(), "the emptied folder is removed");
        assert_eq!(report.moved.len(), 2);

        let run = Run::undo(report.journal.clone(), None, None);
        let undone = wait(|| {
            run.take().into_iter().find_map(|e| match e {
                RunEvent::Undone(r) => Some(r),
                _ => None,
            })
        });
        drop(run);
        let undone = undone.expect("undo");
        assert_eq!(undone.restored, 2, "{undone:?}");
        assert!(a.exists() && b.exists());
        // Nothing left to settle.
        assert_eq!(settle_all(&journals), Settled::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

//! Starting command and hook processes off the UI thread.
//!
//! [`Runner`] starts custom commands: [`Runner::run_command`] plans on the
//! calling thread (pure) and queues the launches; a worker thread starts the
//! processes and watches them end, and every outcome comes back as a
//! [`RunEvent`] through [`Runner::take`], with the wake callback called once
//! per burst. The worker thread starts with the first launch, so a Lorem
//! without custom commands has no extra thread. Started processes are not
//! tied to Lorem: they keep running when it exits.
//!
//! The same worker serves [`super::hooks::HookDispatcher`], which adds a
//! [`Schedule`] that turns events into launches.

use std::cell::{Cell, OnceCell};
use std::fmt;
use std::io;
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::config::CommandConfig;
use super::event::Event;
use super::fields::TrackFields;
use super::launch::{spawn_detached, Launch, Origin, PlanError};
use super::notify::{Notify, Wake};

/// First check for started processes having ended; doubles up to
/// [`POLL_MAX`] while they keep running.
const POLL_MIN: Duration = Duration::from_millis(25);
const POLL_MAX: Duration = Duration::from_secs(2);
/// Processes watched for their exit at once; later ones are let go untracked.
const MAX_TRACKED: usize = 64;

/// The outcome of a launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunEvent {
    /// The process started.
    Started {
        origin: Origin,
        program: String,
        pid: u32,
    },
    /// It could not be started; `error` is the system's message (`The system
    /// cannot find the file specified. (os error 2)`).
    Failed {
        origin: Origin,
        program: String,
        error: String,
    },
    /// A started process ended; `code` is `None` when it could not be read.
    Exited {
        origin: Origin,
        program: String,
        pid: u32,
        code: Option<i32>,
    },
}

impl RunEvent {
    pub fn origin(&self) -> &Origin {
        match self {
            RunEvent::Started { origin, .. }
            | RunEvent::Failed { origin, .. }
            | RunEvent::Exited { origin, .. } => origin,
        }
    }
}

impl fmt::Display for RunEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RunEvent::Started { program, pid, .. } => write!(f, "{program} started (pid {pid})"),
            RunEvent::Failed { program, error, .. } => {
                write!(f, "{program} could not be started: {error}")
            }
            RunEvent::Exited { program, code, .. } => write!(f, "{program} {}", exit_text(*code)),
        }
    }
}

/// `exited with code 1`, `exited with code 0xC0000005` (crash codes in hex),
/// or `ended` when the code is unknown.
pub(crate) fn exit_text(code: Option<i32>) -> String {
    match code {
        Some(c) if (0..=0xFFFF).contains(&c) => format!("exited with code {c}"),
        Some(c) => format!("exited with code 0x{:08X}", c as u32),
        None => "ended".to_string(),
    }
}

/// Starts custom commands on a background thread. Owned by one thread (the
/// UI thread).
pub struct Runner {
    wake: Cell<Option<Wake>>,
    worker: OnceCell<Worker>,
}

impl Runner {
    /// A runner; `wake` is called (on a background thread) when events are
    /// waiting in [`Runner::take`].
    pub fn new(wake: Option<Wake>) -> Runner {
        Runner {
            wake: Cell::new(wake),
            worker: OnceCell::new(),
        }
    }

    /// Plans `command` for `selection` ([`CommandConfig::plan`]) and queues
    /// its launches; returns how many processes will be started. Never waits.
    pub fn run_command(
        &self,
        command: &CommandConfig,
        selection: &[TrackFields],
    ) -> Result<usize, PlanError> {
        let plan = command.plan(selection)?;
        let n = plan.len();
        for launch in plan {
            self.launch(launch);
        }
        Ok(n)
    }

    /// Queues one launch. Never waits.
    pub fn launch(&self, launch: Launch) {
        self.worker().send(Job::Launch(launch));
    }

    /// Every event since the last call (re-arms the wake callback).
    pub fn take(&self) -> Vec<RunEvent> {
        self.worker.get().map(Worker::take).unwrap_or_default()
    }

    fn worker(&self) -> &Worker {
        self.worker.get_or_init(|| {
            Worker::start("lorem-commands", NoSchedule, OsSpawner, self.wake.take())
        })
    }

    /// Waits until the worker has handled everything queued so far.
    #[cfg(test)]
    pub(crate) fn sync(&self) {
        if let Some(w) = self.worker.get() {
            w.sync();
        }
    }
}

/// Work for the worker thread.
pub(crate) enum Job {
    Launch(Launch),
    /// An event and when it was emitted (by the schedule's clock).
    Event(Event, Instant),
    /// Re-check the schedule's deadlines now (tests with a fake clock).
    #[cfg_attr(not(test), allow(dead_code))]
    Tick,
    /// Answer once everything before has been handled (tests).
    #[cfg_attr(not(test), allow(dead_code))]
    Sync(Sender<()>),
    Quit,
}

/// Turns events into launches, possibly later (hooks' rate limit).
pub(crate) trait Schedule: Send + 'static {
    /// An event emitted at `at`: launches to start now go to `out`.
    fn event(&mut self, event: Event, at: Instant, out: &mut Vec<Launch>);
    /// Launches whose time has come go to `out`.
    fn due(&mut self, out: &mut Vec<Launch>);
    /// Time until the next launch falls due, if one is waiting.
    fn timeout(&self) -> Option<Duration>;
}

/// The runner's schedule: no events.
pub(crate) struct NoSchedule;

impl Schedule for NoSchedule {
    fn event(&mut self, _: Event, _: Instant, _: &mut Vec<Launch>) {}
    fn due(&mut self, _: &mut Vec<Launch>) {}
    fn timeout(&self) -> Option<Duration> {
        None
    }
}

/// A started process: its id and, when it is to be watched, its handle.
pub(crate) struct Spawned {
    pub pid: u32,
    pub child: Option<Child>,
}

/// Starts processes (a fake one in tests).
pub(crate) trait Spawner: Send + 'static {
    fn spawn(&mut self, launch: &Launch) -> io::Result<Spawned>;
}

/// The real thing: [`spawn_detached`].
pub(crate) struct OsSpawner;

impl Spawner for OsSpawner {
    fn spawn(&mut self, launch: &Launch) -> io::Result<Spawned> {
        let child = spawn_detached(launch)?;
        Ok(Spawned {
            pid: child.id(),
            child: Some(child),
        })
    }
}

/// The worker thread and its result queue.
pub(crate) struct Worker {
    tx: Sender<Job>,
    events: Receiver<RunEvent>,
    notify: Arc<Notify>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    pub(crate) fn start(
        name: &str,
        schedule: impl Schedule,
        spawner: impl Spawner,
        wake: Option<Wake>,
    ) -> Worker {
        let (tx, rx) = mpsc::channel::<Job>();
        let (etx, erx) = mpsc::channel::<RunEvent>();
        let notify = Notify::new(wake);
        let stop = Arc::new(AtomicBool::new(false));
        let state = WorkerState {
            spawner,
            events: etx,
            notify: Arc::clone(&notify),
            stop: Arc::clone(&stop),
            children: Vec::new(),
            poll: POLL_MIN,
            next_poll: None,
        };
        let thread = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || run(rx, schedule, state))
            .map_err(|e| crate::log_error!("{name} thread: {e}"))
            .ok();
        Worker {
            tx,
            events: erx,
            notify,
            stop,
            thread,
        }
    }

    pub(crate) fn send(&self, job: Job) {
        if self.tx.send(job).is_err() {
            crate::log_warn!("plugins: the process worker is not running");
        }
    }

    pub(crate) fn take(&self) -> Vec<RunEvent> {
        self.notify.rearm();
        self.events.try_iter().collect()
    }

    #[cfg(test)]
    pub(crate) fn sync(&self) {
        let (tx, rx) = mpsc::channel();
        self.send(Job::Sync(tx));
        let _ = rx.recv_timeout(Duration::from_secs(30));
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = self.tx.send(Job::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A started process watched for its exit.
struct Tracked {
    origin: Origin,
    program: String,
    child: Child,
}

struct WorkerState<S: Spawner> {
    spawner: S,
    events: Sender<RunEvent>,
    notify: Arc<Notify>,
    stop: Arc<AtomicBool>,
    children: Vec<Tracked>,
    poll: Duration,
    next_poll: Option<Instant>,
}

impl<S: Spawner> WorkerState<S> {
    fn emit(&self, event: RunEvent) {
        if self.events.send(event).is_ok() {
            self.notify.notify();
        }
    }

    fn start(&mut self, launch: Launch) {
        match self.spawner.spawn(&launch) {
            Ok(spawned) => {
                self.emit(RunEvent::Started {
                    origin: launch.origin.clone(),
                    program: launch.program.clone(),
                    pid: spawned.pid,
                });
                if let Some(child) = spawned.child {
                    if self.children.len() < MAX_TRACKED {
                        self.children.push(Tracked {
                            origin: launch.origin,
                            program: launch.program,
                            child,
                        });
                        self.poll = POLL_MIN;
                        self.next_poll = Some(Instant::now() + POLL_MIN);
                    }
                }
            }
            Err(e) => self.emit(RunEvent::Failed {
                origin: launch.origin,
                program: launch.program,
                error: e.to_string(),
            }),
        }
    }

    /// Reports the watched processes that ended.
    fn reap(&mut self) {
        let mut i = 0;
        while i < self.children.len() {
            let ended = match self.children[i].child.try_wait() {
                Ok(Some(status)) => Some(status.code()),
                Ok(None) => None,
                Err(_) => Some(None),
            };
            match ended {
                Some(code) => {
                    let t = self.children.swap_remove(i);
                    self.emit(RunEvent::Exited {
                        origin: t.origin,
                        program: t.program,
                        pid: t.child.id(),
                        code,
                    });
                }
                None => i += 1,
            }
        }
        if self.children.is_empty() {
            self.next_poll = None;
        } else if self.next_poll.is_some_and(|at| Instant::now() >= at) {
            self.poll = (self.poll * 2).min(POLL_MAX);
            self.next_poll = Some(Instant::now() + self.poll);
        }
    }

    fn poll_timeout(&self) -> Option<Duration> {
        self.next_poll
            .map(|at| at.saturating_duration_since(Instant::now()))
    }
}

fn run(rx: Receiver<Job>, mut schedule: impl Schedule, mut st: WorkerState<impl Spawner>) {
    let mut launches = Vec::new();
    loop {
        let timeout = match (schedule.timeout(), st.poll_timeout()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let job = match timeout {
            Some(t) => match rx.recv_timeout(t) {
                Ok(job) => Some(job),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => break,
            },
            None => match rx.recv() {
                Ok(job) => Some(job),
                Err(_) => break,
            },
        };
        let mut sync = None;
        match job {
            Some(Job::Quit) => break,
            Some(Job::Launch(launch)) => launches.push(launch),
            Some(Job::Event(event, at)) => schedule.event(event, at, &mut launches),
            Some(Job::Sync(tx)) => sync = Some(tx),
            Some(Job::Tick) | None => {}
        }
        schedule.due(&mut launches);
        for launch in launches.drain(..) {
            if st.stop.load(Ordering::Acquire) {
                return;
            }
            st.start(launch);
        }
        st.reap();
        if let Some(tx) = sync {
            let _ = tx.send(());
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::AtomicU32;

    /// Waits for `n` events from `take`, up to `limit`.
    pub(crate) fn wait_events(
        take: impl Fn() -> Vec<RunEvent>,
        n: usize,
        limit: Duration,
    ) -> Vec<RunEvent> {
        let end = Instant::now() + limit;
        let mut all = Vec::new();
        while all.len() < n && Instant::now() < end {
            all.extend(take());
            std::thread::sleep(Duration::from_millis(5));
        }
        all
    }

    fn cmd_exe(args: &[&str]) -> Launch {
        Launch {
            origin: Origin::Direct,
            program: "cmd.exe".into(),
            args: args.iter().map(|s| s.to_string()).collect(),
            working_dir: None,
            visible: false,
        }
    }

    /// A unique folder under %TEMP%, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            static COUNT: AtomicU32 = AtomicU32::new(0);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let dir = std::env::temp_dir().join(format!(
                "lorem-plugins-{}-{tag}-{nanos}-{}",
                std::process::id(),
                COUNT.fetch_add(1, Ordering::SeqCst)
            ));
            std::fs::create_dir_all(&dir).expect("temp dir");
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn exit_texts() {
        assert_eq!(exit_text(Some(0)), "exited with code 0");
        assert_eq!(exit_text(Some(3)), "exited with code 3");
        assert_eq!(
            exit_text(Some(0xC000_0005_u32 as i32)),
            "exited with code 0xC0000005"
        );
        assert_eq!(exit_text(None), "ended");
    }

    #[test]
    fn hidden_process_starts_and_its_exit_is_reported() {
        let woken = Arc::new(AtomicBool::new(false));
        let w = Arc::clone(&woken);
        let runner = Runner::new(Some(Box::new(move || w.store(true, Ordering::SeqCst))));
        assert!(
            runner.take().is_empty(),
            "no thread before the first launch"
        );
        runner.launch(cmd_exe(&["/d", "/c", "exit 0"]));
        runner.launch(cmd_exe(&["/d", "/c", "exit 3"]));
        let events = wait_events(|| runner.take(), 4, Duration::from_secs(30));
        assert!(woken.load(Ordering::SeqCst));
        let started = events
            .iter()
            .filter(|e| matches!(e, RunEvent::Started { .. }))
            .count();
        assert_eq!(started, 2, "{events:?}");
        let mut codes: Vec<Option<i32>> = events
            .iter()
            .filter_map(|e| match e {
                RunEvent::Exited { code, program, .. } => {
                    assert_eq!(program, "cmd.exe");
                    Some(*code)
                }
                _ => None,
            })
            .collect();
        codes.sort();
        assert_eq!(codes, [Some(0), Some(3)], "{events:?}");
    }

    #[test]
    fn missing_program_fails_with_the_system_message() {
        let runner = Runner::new(None);
        runner.launch(Launch {
            program: r"Z:\lorem-test\no such program.exe".into(),
            ..cmd_exe(&[])
        });
        let events = wait_events(|| runner.take(), 1, Duration::from_secs(30));
        match events.as_slice() {
            [RunEvent::Failed { error, origin, .. }] => {
                assert_eq!(origin, &Origin::Direct);
                assert!(error.contains("os error"), "{error}");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn working_folder_is_used() {
        let dir = TempDir::new("cwd");
        std::fs::write(dir.0.join("marker.txt"), b"x").expect("marker");
        let runner = Runner::new(None);
        runner.launch(Launch {
            working_dir: Some(dir.0.to_string_lossy().into_owned()),
            ..cmd_exe(&["/d", "/c", "if", "exist", "marker.txt", "exit", "5"])
        });
        let events = wait_events(|| runner.take(), 2, Duration::from_secs(30));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, RunEvent::Exited { code: Some(5), .. })),
            "{events:?}"
        );
    }

    #[test]
    fn run_command_plans_and_queues() {
        let runner = Runner::new(None);
        let command = CommandConfig {
            name: "Exit with the track number".into(),
            program: "cmd.exe".into(),
            args: vec!["/d".into(), "/c".into(), "exit".into()],
            track_args: vec!["%tracknumber%".into()],
            ..CommandConfig::default()
        };
        let sel = [
            TrackFields::new().with("tracknumber", "7"),
            TrackFields::new().with("tracknumber", "9"),
        ];
        assert_eq!(runner.run_command(&command, &sel), Ok(2));
        assert_eq!(runner.run_command(&command, &[]), Err(PlanError::NoTracks));
        let events = wait_events(|| runner.take(), 4, Duration::from_secs(30));
        let mut codes: Vec<Option<i32>> = events
            .iter()
            .filter_map(|e| match e {
                RunEvent::Exited { code, origin, .. } => {
                    assert_eq!(
                        origin,
                        &Origin::Command("Exit with the track number".into())
                    );
                    Some(*code)
                }
                _ => None,
            })
            .collect();
        codes.sort();
        assert_eq!(codes, [Some(7), Some(9)], "{events:?}");
        runner.sync();
    }
}

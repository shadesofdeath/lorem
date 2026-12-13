//! Plugin processes: long-running programs that talk to Lorem over their
//! standard input/output with JSON lines ([`super::protocol`]).
//!
//! [`PluginHost::start`] returns at once. A supervisor thread starts every
//! enabled process with piped standard streams and no window, puts it into a
//! job object that ends it — and whatever it started — when Lorem exits or
//! crashes ([`crate::sys::job`]), and gives it three threads:
//! - a writer with a bounded queue: `hello` first, then events and results; a
//!   plugin that stops reading loses messages instead of blocking Lorem;
//! - a reader: commands go to [`PluginHost::take_commands`] (the wake callback
//!   is called once per burst); unknown commands, bad arguments, invalid
//!   JSON and over-long lines are answered with an error result right there
//!   when an id can be found, and logged otherwise;
//! - a standard error reader that logs each line (rate-limited) and keeps the
//!   last one for the status.
//!
//! A plugin that exits with code 0 is left alone. One that crashes (any
//! other exit) is started again when `restart = true`, at most
//! [`MAX_RESTARTS`] times, after [`RESTART_BACKOFF`]; then it is marked
//! failed. [`PluginHost::shutdown`] sends `{"type":"bye"}`, closes standard
//! input, waits up to [`SHUTDOWN_GRACE`] and kills what is left.
//!
//! The UI thread never waits on a plugin: `broadcast`, `reply`, `status` and
//! `take_commands` only take a short lock and queue without blocking.

use std::collections::HashSet;
use std::io::{BufReader, Read};
use std::process::Child;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::config::{first_error, process_issues, ProcessConfig};
use super::event::Event;
use super::launch::{command, Launch, Origin, Streams};
use super::notify::{Notify, Wake};
use super::protocol::{
    encode_bye, encode_event, encode_hello, encode_result, one_line, read_line, read_messages,
    write_messages, Inbound, Line, Outbound, Request,
};
use super::runner::exit_text;
use crate::sys::job::Job;

/// Waits before the first, second and third restart of a crashed plugin.
pub const RESTART_BACKOFF: [Duration; 3] = [
    Duration::from_secs(5),
    Duration::from_secs(30),
    Duration::from_secs(120),
];
/// Restarts before a crashing plugin is marked failed.
pub const MAX_RESTARTS: u32 = 3;
/// How long a plugin has to exit after `bye` before it is killed.
pub const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
/// Lines waiting to be written to one plugin; more are dropped.
const WRITE_QUEUE: usize = 256;
/// Commands waiting for the integrator; a plugin sending more waits.
const COMMAND_QUEUE: usize = 256;
/// Commands of one plugin waiting for their reply; more are refused.
const MAX_PENDING: usize = 1024;
/// Exit checks: every second while plugins run, every 10 ms for a while
/// after one closed its output (it is probably exiting).
const SLOW_POLL: Duration = Duration::from_secs(1);
const FAST_POLL: Duration = Duration::from_millis(10);
const FAST_POLL_FOR: Duration = Duration::from_secs(2);
/// How long the threads of an ended plugin are waited for before they are
/// left to finish by themselves.
const THREAD_WAIT: Duration = Duration::from_millis(500);
/// Longest standard error line kept, in bytes; and in the status, in
/// characters.
const STDERR_LINE: usize = 4096;
const STDERR_IN_STATUS: usize = 300;
/// Log lines a plugin may cause in a burst before the rate limit (one a
/// second) applies.
const LOG_BURST: f64 = 20.0;

/// A command from a plugin; answer it with [`PluginHost::reply`].
#[derive(Clone, Debug, PartialEq)]
pub struct PluginCommand {
    /// The plugin's configured name.
    pub plugin: String,
    /// The plugin's id for it, repeated in the result.
    pub id: u64,
    pub command: Request,
}

/// What a plugin is doing.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum PluginState {
    /// `enabled = false`.
    Disabled,
    /// About to be started.
    Starting,
    Running,
    /// Crashed; started again when the backoff has passed.
    Restarting,
    /// Ended by itself with exit code 0; not restarted.
    Exited,
    /// Could not start, has an invalid entry, or crashed and is not (or no
    /// longer) restarted; see `last_error`.
    Failed,
    /// Shut down with the host.
    Stopped,
}

/// A plugin's state for the Preferences page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PluginStatus {
    pub name: String,
    pub state: PluginState,
    /// Process id while running.
    pub pid: Option<u32>,
    /// How often it was started again after crashing.
    pub restarts: u32,
    /// The latest problem (`exited with code 1: <last standard error line>`,
    /// the system's message when it could not start, an invalid entry, …);
    /// kept until the next problem.
    pub last_error: Option<String>,
}

/// Test knobs: environment for the children, shorter waits.
#[derive(Clone, Debug)]
pub(crate) struct HostOptions {
    pub env: Vec<(String, String)>,
    pub backoff: [Duration; 3],
    pub grace: Duration,
}

impl Default for HostOptions {
    fn default() -> HostOptions {
        HostOptions {
            env: Vec::new(),
            backoff: RESTART_BACKOFF,
            grace: SHUTDOWN_GRACE,
        }
    }
}

/// The running plugin processes. Owned by the UI thread.
///
/// [`PluginHost::shutdown`] stops the plugins and waits for that (at most
/// about [`SHUTDOWN_GRACE`] plus the time a kill takes): call it at exit.
/// Dropping the host instead (e.g. to start a new one after the settings
/// changed) does the same in the background and returns at once.
pub struct PluginHost {
    shared: Arc<Shared>,
    /// `None` when no plugin runs (no supervisor thread).
    ctl: Option<Sender<Ctl>>,
    commands: Option<Receiver<PluginCommand>>,
    supervisor: Option<JoinHandle<()>>,
}

/// State shared by the UI thread, the supervisor and the plugin threads.
struct Shared {
    slots: Mutex<Vec<Slot>>,
    notify: Arc<Notify>,
}

/// One configured plugin, in configuration order.
struct Slot {
    status: PluginStatus,
    /// Set while a process runs.
    io: Option<Io>,
}

/// The way to a running process.
struct Io {
    instance: u64,
    writer: SyncSender<Outbound>,
    /// Command ids waiting for their reply.
    pending: HashSet<u64>,
    /// Messages dropped because the plugin was not reading.
    dropped: u64,
}

enum Ctl {
    /// A plugin closed its standard output: check for exits often for a while.
    OutputClosed,
    Shutdown,
    #[cfg(test)]
    Sync(Sender<()>),
}

impl PluginHost {
    /// Starts every enabled, valid plugin (on a background thread; this
    /// returns at once). `wake` is called, on a background thread, when
    /// commands are waiting in [`PluginHost::take_commands`].
    pub fn start(configs: &[ProcessConfig], wake: Option<Wake>) -> PluginHost {
        PluginHost::start_with(configs, wake, HostOptions::default())
    }

    pub(crate) fn start_with(
        configs: &[ProcessConfig],
        wake: Option<Wake>,
        options: HostOptions,
    ) -> PluginHost {
        let mut names = HashSet::new();
        let mut slots = Vec::with_capacity(configs.len());
        let mut runnable = Vec::with_capacity(configs.len());
        for c in configs {
            let name = c.name.trim().to_string();
            let mut status = PluginStatus {
                name: name.clone(),
                state: PluginState::Starting,
                pid: None,
                restarts: 0,
                last_error: None,
            };
            let ok = if !c.enabled {
                status.state = PluginState::Disabled;
                false
            } else if let Some(issue) = first_error(&process_issues(c)) {
                status.state = PluginState::Failed;
                status.last_error = Some(issue.to_string());
                false
            } else if !names.insert(name.to_lowercase()) {
                status.state = PluginState::Failed;
                status.last_error = Some("another plugin has the same name".into());
                false
            } else {
                true
            };
            slots.push(Slot { status, io: None });
            runnable.push(ok);
        }
        let shared = Arc::new(Shared {
            slots: Mutex::new(slots),
            notify: Notify::new(wake),
        });
        if !runnable.contains(&true) {
            return PluginHost {
                shared,
                ctl: None,
                commands: None,
                supervisor: None,
            };
        }
        let (ctl_tx, ctl_rx) = mpsc::channel();
        let (cmd_tx, cmd_rx) = mpsc::sync_channel(COMMAND_QUEUE);
        let supervisor = Supervisor {
            shared: Arc::clone(&shared),
            configs: configs.to_vec(),
            entries: runnable
                .into_iter()
                .map(|runnable| Entry {
                    runnable,
                    restarts: 0,
                    instance: None,
                    restart_at: None,
                })
                .collect(),
            options,
            commands: cmd_tx,
            ctl: ctl_tx.clone(),
            next_instance: 0,
        };
        let thread = std::thread::Builder::new()
            .name("lorem-plugins".into())
            .spawn(move || supervisor.run(ctl_rx));
        match thread {
            Ok(t) => PluginHost {
                shared,
                ctl: Some(ctl_tx),
                commands: Some(cmd_rx),
                supervisor: Some(t),
            },
            Err(e) => {
                crate::log_error!("plugin thread: {e}");
                if let Ok(mut slots) = shared.slots.lock() {
                    for s in slots.iter_mut() {
                        if s.status.state == PluginState::Starting {
                            s.status.state = PluginState::Failed;
                            s.status.last_error = Some(e.to_string());
                        }
                    }
                }
                PluginHost {
                    shared,
                    ctl: None,
                    commands: None,
                    supervisor: None,
                }
            }
        }
    }

    /// Every command since the last call (re-arms the wake callback).
    pub fn take_commands(&self) -> Vec<PluginCommand> {
        self.shared.notify.rearm();
        match &self.commands {
            Some(rx) => rx.try_iter().collect(),
            None => Vec::new(),
        }
    }

    /// Answers command `id` of `plugin`: `Ok(data)` or `Err(message)`. A
    /// reply for a command that is not waiting (answered already, or from a
    /// process that has since ended) is dropped.
    pub fn reply(&self, plugin: &str, id: u64, result: Result<Value, String>) {
        let line: Arc<str> = encode_result(id, &result).into();
        let Ok(mut slots) = self.shared.slots.lock() else {
            return;
        };
        // The running one: a disabled or invalid entry may have the same name.
        let running = slots
            .iter_mut()
            .filter(|s| s.status.name == plugin)
            .find_map(|s| s.io.as_mut().map(|io| (io, s.status.name.as_str())));
        match running {
            Some((io, name)) if io.pending.contains(&id) => {
                io.pending.remove(&id);
                queue(io, name, line);
            }
            _ => crate::log_debug!("plugin {plugin}: reply to {id} dropped, nothing waits for it"),
        }
    }

    /// Sends `event` to every running plugin.
    pub fn broadcast(&self, event: &Event) {
        if self.ctl.is_none() {
            return;
        }
        let line: Arc<str> = encode_event(event).into();
        let Ok(mut slots) = self.shared.slots.lock() else {
            return;
        };
        for slot in slots.iter_mut() {
            if let Some(io) = slot.io.as_mut() {
                queue(io, &slot.status.name, Arc::clone(&line));
            }
        }
    }

    /// Every plugin's status, in configuration order.
    pub fn status(&self) -> Vec<PluginStatus> {
        match self.shared.slots.lock() {
            Ok(slots) => slots.iter().map(|s| s.status.clone()).collect(),
            Err(_) => Vec::new(),
        }
    }

    /// Stops every plugin: `bye`, standard input closed, up to
    /// [`SHUTDOWN_GRACE`] to exit, then killed. Returns when they are gone.
    pub fn shutdown(mut self) {
        self.stop(true);
    }

    fn stop(&mut self, wait: bool) {
        // Readers stop forwarding: a plugin blocked on a full queue goes on.
        self.commands = None;
        if let Some(ctl) = self.ctl.take() {
            let _ = ctl.send(Ctl::Shutdown);
        }
        if let Some(t) = self.supervisor.take() {
            if wait {
                let _ = t.join();
            }
        }
    }

    /// Waits until the supervisor has handled everything sent before.
    #[cfg(test)]
    fn sync(&self) {
        if let Some(ctl) = &self.ctl {
            let (tx, rx) = mpsc::channel();
            if ctl.send(Ctl::Sync(tx)).is_ok() {
                let _ = rx.recv_timeout(Duration::from_secs(30));
            }
        }
    }
}

impl Drop for PluginHost {
    fn drop(&mut self) {
        self.stop(false);
    }
}

/// Queues a line for a plugin without waiting; counts and logs drops.
fn queue(io: &mut Io, name: &str, line: Arc<str>) {
    if let Err(e) = io.writer.try_send(Outbound::Line(line)) {
        io.dropped += 1;
        if matches!(e, TrySendError::Full(_)) && io.dropped.is_power_of_two() {
            crate::log_warn!(
                "plugin {name}: not reading its input, {} messages dropped",
                io.dropped
            );
        }
    }
}

/// The supervisor's view of one configured plugin.
struct Entry {
    runnable: bool,
    restarts: u32,
    instance: Option<Instance>,
    restart_at: Option<Instant>,
}

/// A running process and its threads.
struct Instance {
    id: u64,
    child: Child,
    job: Option<Job>,
    writer: Option<JoinHandle<()>>,
    reader: Option<JoinHandle<()>>,
    stderr: Option<JoinHandle<()>>,
    last_stderr: Arc<Mutex<Option<String>>>,
}

struct Supervisor {
    shared: Arc<Shared>,
    configs: Vec<ProcessConfig>,
    entries: Vec<Entry>,
    options: HostOptions,
    commands: SyncSender<PluginCommand>,
    ctl: Sender<Ctl>,
    next_instance: u64,
}

impl Supervisor {
    fn run(mut self, rx: Receiver<Ctl>) {
        for i in 0..self.entries.len() {
            if self.entries[i].runnable {
                if let Err(e) = self.spawn(i) {
                    crate::log_warn!("plugin {}: {e}", self.configs[i].name.trim());
                    self.update(i, |s| {
                        s.state = PluginState::Failed;
                        s.last_error = Some(e);
                    });
                }
            }
        }
        let mut fast_until: Option<Instant> = None;
        loop {
            let msg = match self.timeout(fast_until) {
                Some(t) => match rx.recv_timeout(t) {
                    Ok(msg) => Some(msg),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                },
                None => match rx.recv() {
                    Ok(msg) => Some(msg),
                    Err(_) => break,
                },
            };
            #[cfg(test)]
            let mut sync = None;
            match msg {
                Some(Ctl::Shutdown) => break,
                Some(Ctl::OutputClosed) => fast_until = Some(Instant::now() + FAST_POLL_FOR),
                #[cfg(test)]
                Some(Ctl::Sync(tx)) => sync = Some(tx),
                None => {}
            }
            self.check_exits();
            self.restart_due();
            if fast_until.is_some_and(|t| Instant::now() >= t) {
                fast_until = None;
            }
            #[cfg(test)]
            if let Some(tx) = sync {
                let _ = tx.send(());
            }
        }
        self.shutdown_all();
    }

    /// Until the next exit check or restart, if any.
    fn timeout(&self, fast_until: Option<Instant>) -> Option<Duration> {
        let now = Instant::now();
        let poll = self.entries.iter().any(|e| e.instance.is_some()).then(|| {
            if fast_until.is_some() {
                FAST_POLL
            } else {
                SLOW_POLL
            }
        });
        let restart = self
            .entries
            .iter()
            .filter_map(|e| e.restart_at)
            .min()
            .map(|at| at.saturating_duration_since(now));
        match (poll, restart) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn update(&self, i: usize, f: impl FnOnce(&mut PluginStatus)) {
        if let Ok(mut slots) = self.shared.slots.lock() {
            if let Some(slot) = slots.get_mut(i) {
                f(&mut slot.status);
            }
        }
    }

    /// Starts plugin `i`: process, job, threads, `hello`.
    fn spawn(&mut self, i: usize) -> Result<(), String> {
        let cfg = &self.configs[i];
        let name = cfg.name.trim().to_string();
        let launch = Launch {
            origin: Origin::Direct,
            program: cfg.program.trim().to_string(),
            args: cfg.args.clone(),
            working_dir: cfg.working_dir.clone(),
            visible: false,
        };
        let mut cmd = command(&launch, Streams::Piped);
        for (k, v) in &self.options.env {
            cmd.env(k, v);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("could not start {}: {e}", launch.program))?;
        let job = match Job::kill_on_close().and_then(|job| job.assign(&child).map(|()| job)) {
            Ok(job) => Some(job),
            Err(e) => {
                crate::log_warn!("plugin {name}: not tied to Lorem's lifetime: {e}");
                None
            }
        };
        let pid = child.id();
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.kill();
            let _ = child.wait();
            return Err("no standard streams".into());
        };

        self.next_instance += 1;
        let instance = self.next_instance;
        let (wtx, wrx) = mpsc::sync_channel::<Outbound>(WRITE_QUEUE);
        let _ = wtx.try_send(Outbound::Line(encode_hello().into()));
        let last_stderr = Arc::new(Mutex::new(None));
        let mut inst = Instance {
            id: instance,
            child,
            job,
            writer: None,
            reader: None,
            stderr: None,
            last_stderr: Arc::clone(&last_stderr),
        };

        // Registered before the reader starts: it may forward a command at
        // once, and drops everything for an instance that is not registered.
        let restarts = self.entries[i].restarts;
        if let Ok(mut slots) = self.shared.slots.lock() {
            if let Some(slot) = slots.get_mut(i) {
                slot.io = Some(Io {
                    instance,
                    writer: wtx.clone(),
                    pending: HashSet::new(),
                    dropped: 0,
                });
                slot.status.state = PluginState::Running;
                slot.status.pid = Some(pid);
                slot.status.restarts = restarts;
            }
        }

        let started = (|| -> std::io::Result<()> {
            inst.writer = Some(
                std::thread::Builder::new()
                    .name("lorem-plugin-in".into())
                    .spawn(move || write_messages(stdin, wrx))?,
            );
            let mut sink = HostSink {
                shared: Arc::clone(&self.shared),
                slot: i,
                instance,
                plugin: name.clone(),
                writer: wtx.clone(),
                commands: self.commands.clone(),
                budget: LogBudget::new(),
            };
            let ctl = self.ctl.clone();
            inst.reader = Some(
                std::thread::Builder::new()
                    .name("lorem-plugin-out".into())
                    .spawn(move || {
                        read_messages(stdout, &mut sink);
                        let _ = ctl.send(Ctl::OutputClosed);
                    })?,
            );
            let err_name = name.clone();
            inst.stderr = Some(
                std::thread::Builder::new()
                    .name("lorem-plugin-err".into())
                    .spawn(move || log_stderr(stderr, &err_name, &last_stderr))?,
            );
            Ok(())
        })();
        // The writer ends once every sender is gone.
        drop(wtx);
        if let Err(e) = started {
            kill(&mut inst);
            if let Ok(mut slots) = self.shared.slots.lock() {
                if let Some(slot) = slots.get_mut(i) {
                    slot.io = None;
                    slot.status.pid = None;
                }
            }
            finish(inst);
            return Err(format!("could not start a thread: {e}"));
        }
        crate::log_info!("plugin {name}: started (pid {pid})");
        self.entries[i].instance = Some(inst);
        Ok(())
    }

    /// Handles every plugin process that has ended.
    fn check_exits(&mut self) {
        for i in 0..self.entries.len() {
            let ended = match self.entries[i].instance.as_mut() {
                Some(inst) => match inst.child.try_wait() {
                    Ok(Some(status)) => Some(status.code()),
                    Ok(None) => None,
                    Err(_) => Some(None),
                },
                None => None,
            };
            if let Some(code) = ended {
                self.on_exit(i, code);
            }
        }
    }

    fn on_exit(&mut self, i: usize, code: Option<i32>) {
        let Some(inst) = self.entries[i].instance.take() else {
            return;
        };
        let last_stderr = Arc::clone(&inst.last_stderr);
        // Joins the standard error thread, so its last line is in.
        self.close(i, inst);
        let name = self.configs[i].name.trim().to_string();
        let detail = match last_line(&last_stderr) {
            Some(line) => format!("{}: {line}", exit_text(code)),
            None => exit_text(code),
        };
        let restarts = self.entries[i].restarts;
        if code == Some(0) {
            crate::log_info!("plugin {name}: {detail}");
            self.update(i, |s| {
                s.state = PluginState::Exited;
                s.pid = None;
            });
        } else if self.configs[i].restart && restarts < MAX_RESTARTS {
            let wait = self.backoff(restarts);
            self.entries[i].restart_at = Some(Instant::now() + wait);
            crate::log_warn!(
                "plugin {name}: {detail}; restarting in {} ms",
                wait.as_millis()
            );
            self.update(i, |s| {
                s.state = PluginState::Restarting;
                s.pid = None;
                s.last_error = Some(detail);
            });
        } else {
            crate::log_warn!("plugin {name}: {detail}");
            self.update(i, |s| {
                s.state = PluginState::Failed;
                s.pid = None;
                s.last_error = Some(detail);
            });
        }
    }

    /// The wait before restart number `done + 1`.
    fn backoff(&self, done: u32) -> Duration {
        let steps = &self.options.backoff;
        steps
            .get(done as usize)
            .or(steps.last())
            .copied()
            .unwrap_or_default()
    }

    /// Starts again the crashed plugins whose backoff has passed.
    fn restart_due(&mut self) {
        let now = Instant::now();
        for i in 0..self.entries.len() {
            if !self.entries[i].restart_at.is_some_and(|at| now >= at) {
                continue;
            }
            self.entries[i].restart_at = None;
            self.entries[i].restarts += 1;
            let restarts = self.entries[i].restarts;
            self.update(i, |s| s.restarts = restarts);
            let Err(e) = self.spawn(i) else {
                continue;
            };
            crate::log_warn!("plugin {}: {e}", self.configs[i].name.trim());
            let state = if restarts < MAX_RESTARTS {
                self.entries[i].restart_at = Some(Instant::now() + self.backoff(restarts));
                PluginState::Restarting
            } else {
                PluginState::Failed
            };
            self.update(i, |s| {
                s.state = state;
                s.last_error = Some(e);
            });
        }
    }

    /// Detaches an ended process: its leftovers end with its job, the UI can
    /// no longer write to it, its threads are waited for (briefly).
    fn close(&self, i: usize, mut inst: Instance) {
        // Whatever the plugin started dies with the job, which also closes
        // the output pipes those processes may still hold.
        drop(inst.job.take());
        let until = Instant::now() + THREAD_WAIT;
        join_until(inst.reader.take(), until);
        join_until(inst.stderr.take(), until);
        if let Ok(mut slots) = self.shared.slots.lock() {
            if let Some(slot) = slots.get_mut(i) {
                if slot.io.as_ref().is_some_and(|io| io.instance == inst.id) {
                    slot.io = None;
                }
            }
        }
        finish(inst);
    }

    /// `bye`, standard input closed, a grace period, then kill.
    fn shutdown_all(&mut self) {
        let bye: Arc<str> = encode_bye().into();
        if let Ok(mut slots) = self.shared.slots.lock() {
            for slot in slots.iter_mut() {
                if let Some(io) = slot.io.take() {
                    let _ = io.writer.try_send(Outbound::Line(Arc::clone(&bye)));
                    let _ = io.writer.try_send(Outbound::Close);
                }
            }
        }
        let deadline = Instant::now() + self.options.grace;
        loop {
            let running = self.entries.iter_mut().any(|e| {
                e.instance
                    .as_mut()
                    .is_some_and(|inst| matches!(inst.child.try_wait(), Ok(None)))
            });
            if !running || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        for i in 0..self.entries.len() {
            self.entries[i].restart_at = None;
            let Some(mut inst) = self.entries[i].instance.take() else {
                self.update(i, |s| {
                    if s.state == PluginState::Restarting {
                        s.state = PluginState::Stopped;
                    }
                });
                continue;
            };
            let killed = matches!(inst.child.try_wait(), Ok(None));
            if killed {
                kill(&mut inst);
            }
            let code = inst.child.wait().ok().and_then(|s| s.code());
            let last_stderr = Arc::clone(&inst.last_stderr);
            self.close(i, inst);
            let name = self.configs[i].name.trim().to_string();
            let problem = if killed {
                Some(format!(
                    "did not exit within {} ms after \"bye\"; ended",
                    self.options.grace.as_millis()
                ))
            } else if code != Some(0) {
                Some(match last_line(&last_stderr) {
                    Some(line) => format!("{}: {line}", exit_text(code)),
                    None => exit_text(code),
                })
            } else {
                None
            };
            match &problem {
                Some(p) => crate::log_warn!("plugin {name}: {p}"),
                None => crate::log_info!("plugin {name}: stopped"),
            }
            self.update(i, |s| {
                s.state = PluginState::Stopped;
                s.pid = None;
                if problem.is_some() {
                    s.last_error = problem;
                }
            });
        }
    }
}

/// Ends the process and everything in its job.
fn kill(inst: &mut Instance) {
    if let Some(job) = &inst.job {
        let _ = job.terminate(1);
    }
    let _ = inst.child.kill();
}

/// Reaps the process and waits (briefly) for the remaining threads.
fn finish(mut inst: Instance) {
    let _ = inst.child.try_wait();
    drop(inst.job.take());
    let until = Instant::now() + THREAD_WAIT;
    join_until(inst.writer.take(), until);
    join_until(inst.reader.take(), until);
    join_until(inst.stderr.take(), until);
}

/// Joins `t` if it ends before `until`; otherwise lets it finish by itself.
fn join_until(t: Option<JoinHandle<()>>, until: Instant) {
    let Some(t) = t else {
        return;
    };
    while !t.is_finished() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(2));
    }
    if t.is_finished() {
        let _ = t.join();
    }
}

fn last_line(last: &Mutex<Option<String>>) -> Option<String> {
    last.lock().ok().and_then(|l| l.clone())
}

/// Where a plugin's reader thread puts what it reads.
struct HostSink {
    shared: Arc<Shared>,
    slot: usize,
    instance: u64,
    plugin: String,
    writer: SyncSender<Outbound>,
    commands: SyncSender<PluginCommand>,
    budget: LogBudget,
}

impl Inbound for HostSink {
    fn command(&mut self, id: u64, request: Request) -> bool {
        let refused = {
            let Ok(mut slots) = self.shared.slots.lock() else {
                return false;
            };
            match slots.get_mut(self.slot).and_then(|s| s.io.as_mut()) {
                Some(io) if io.instance == self.instance => {
                    if io.pending.len() >= MAX_PENDING {
                        Some(format!(
                            "more than {MAX_PENDING} commands are waiting for an answer"
                        ))
                    } else if !io.pending.insert(id) {
                        Some(format!("command {id} is already waiting for an answer"))
                    } else {
                        None
                    }
                }
                // This process has been detached: drop the rest.
                _ => return false,
            }
        };
        if let Some(message) = refused {
            self.reject(id, message);
            return true;
        }
        let cmd = PluginCommand {
            plugin: self.plugin.clone(),
            id,
            command: request,
        };
        if self.commands.send(cmd).is_err() {
            return false;
        }
        self.shared.notify.notify();
        true
    }

    fn reject(&mut self, id: u64, message: String) {
        crate::log_debug!("plugin {}: command {id} refused: {message}", self.plugin);
        let line = encode_result(id, &Err(message));
        let _ = self.writer.try_send(Outbound::Line(line.into()));
    }

    fn ignore(&mut self, message: String) {
        if let Some(dropped) = self.budget.allow() {
            if dropped > 0 {
                crate::log_warn!("plugin {}: {dropped} lines not logged", self.plugin);
            }
            crate::log_warn!("plugin {}: ignored a line: {message}", self.plugin);
        }
    }
}

/// Logs a plugin's standard error line by line and keeps the last line.
fn log_stderr<R: Read>(r: R, name: &str, last: &Mutex<Option<String>>) {
    let mut reader = BufReader::new(r);
    let mut buf = Vec::new();
    let mut budget = LogBudget::new();
    loop {
        let line = match read_line(&mut reader, STDERR_LINE, STDERR_LINE, &mut buf) {
            Ok(Line::Eof) | Err(_) => break,
            Ok(line) => line,
        };
        let mut text = one_line(&String::from_utf8_lossy(&buf), STDERR_LINE);
        if text.is_empty() {
            continue;
        }
        if line == Line::TooLong {
            text.push('…');
        }
        if let Ok(mut l) = last.lock() {
            *l = Some(text.chars().take(STDERR_IN_STATUS).collect());
        }
        if let Some(dropped) = budget.allow() {
            if dropped > 0 {
                crate::log_info!("plugin {name}: {dropped} lines not logged");
            }
            crate::log_info!("plugin {name}: {text}");
        }
    }
}

/// Lets a plugin cause [`LOG_BURST`] log lines at once, then one a second.
struct LogBudget {
    tokens: f64,
    last: Instant,
    dropped: u64,
}

impl LogBudget {
    fn new() -> LogBudget {
        LogBudget {
            tokens: LOG_BURST,
            last: Instant::now(),
            dropped: 0,
        }
    }

    /// `Some(lines dropped since the last allowed one)` when a line may be
    /// logged now.
    fn allow(&mut self) -> Option<u64> {
        let now = Instant::now();
        self.tokens = (self.tokens + now.duration_since(self.last).as_secs_f64()).min(LOG_BURST);
        self.last = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            Some(std::mem::take(&mut self.dropped))
        } else {
            self.dropped += 1;
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::event::EventKind;
    use crate::plugins::fields::TrackFields;
    use std::collections::BTreeMap;
    use std::io::{BufRead, Write};
    use std::sync::atomic::{AtomicU32, Ordering};

    /// Makes [`plugin_child`] act as a plugin when set (only in the child).
    const CHILD_ENV: &str = "LOREM_PLUGIN_TEST_CHILD";
    const CHILD_TEST: &str = "plugins::host::tests::plugin_child";
    const LONG: Duration = Duration::from_secs(60);

    /// Shuts the host down (killing its processes) however the test ends.
    struct Guard(Option<PluginHost>);

    impl Guard {
        fn host(&self) -> &PluginHost {
            self.0.as_ref().unwrap()
        }

        fn shutdown(mut self) {
            if let Some(h) = self.0.take() {
                h.shutdown();
            }
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(h) = self.0.take() {
                h.shutdown();
            }
        }
    }

    /// This test executable as a plugin: only [`plugin_child`] runs, in the
    /// mode [`options`] puts into its environment.
    fn child_config(name: &str, restart: bool) -> ProcessConfig {
        ProcessConfig {
            name: name.into(),
            program: std::env::current_exe()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            args: vec![
                "--exact".into(),
                CHILD_TEST.into(),
                "--nocapture".into(),
                "--test-threads=1".into(),
            ],
            working_dir: None,
            enabled: true,
            restart,
        }
    }

    fn options(mode: &str) -> HostOptions {
        HostOptions {
            env: vec![(CHILD_ENV.into(), mode.into())],
            ..HostOptions::default()
        }
    }

    fn wait_status(
        host: &PluginHost,
        index: usize,
        done: impl Fn(&PluginStatus) -> bool,
    ) -> PluginStatus {
        let end = Instant::now() + LONG;
        loop {
            let s = host.status()[index].clone();
            if done(&s) || Instant::now() >= end {
                return s;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The plugin side of the end-to-end tests: a no-op unless [`CHILD_ENV`]
    /// is set, as it is only for the copy of this executable that a test
    /// starts as a plugin.
    #[test]
    fn plugin_child() {
        let Ok(mode) = std::env::var(CHILD_ENV) else {
            return;
        };
        let stdin = std::io::stdin();
        let mut input = stdin.lock();
        let mut read = move || -> Option<Value> {
            loop {
                let mut line = String::new();
                if input.read_line(&mut line).ok()? == 0 {
                    return None;
                }
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    return Some(v);
                }
            }
        };
        let mut out = std::io::stdout();
        // The test harness may have begun a line on standard output.
        out.write_all(b"\n").unwrap();
        let mut send = |line: &str| {
            out.write_all(line.as_bytes()).unwrap();
            out.write_all(b"\n").unwrap();
            out.flush().unwrap();
        };
        match mode.as_str() {
            "echo" => {
                let hello = read().expect("hello");
                assert_eq!(hello["type"], "hello");
                assert_eq!(hello["protocol"], 1);
                assert_eq!(hello["app"], "Lorem");
                assert_eq!(hello["version"], crate::build_info::VERSION);
                send(
                    r#"{"type":"command","id":1,"command":"status","args":{"text":"hello from the child"}}"#,
                );
                send(r#"{"type":"command","id":2,"command":"bogus"}"#);
                send("this is not json");
                send(r#"{"type":"command","id":3,"command":"seek","args":{"position_ms":-5}}"#);
                let mut results = BTreeMap::new();
                let mut event = None;
                while results.len() < 3 || event.is_none() {
                    let msg = read().expect("a message");
                    match msg["type"].as_str() {
                        Some("result") => {
                            results.insert(msg["id"].as_u64().expect("id"), msg);
                        }
                        Some("event") => event = Some(msg),
                        other => panic!("unexpected message {other:?}"),
                    }
                }
                assert_eq!(results[&1]["ok"], true);
                assert_eq!(results[&1]["data"]["shown"], true);
                assert_eq!(results[&2]["ok"], false);
                assert_eq!(results[&2]["error"], "unknown command \"bogus\"");
                assert_eq!(results[&3]["ok"], false);
                assert_eq!(
                    results[&3]["error"],
                    "seek: \"position_ms\" must not be negative"
                );
                let event = event.expect("event");
                assert_eq!(event["event"], "track_started");
                assert_eq!(event["track"]["title"], "Çığ 🎵");
            }
            "quit" => {
                read().expect("hello");
            }
            "crash" => {
                eprintln!("crashing on purpose");
                std::process::exit(3);
            }
            "linger" => {
                let mut saw_bye = false;
                while let Some(msg) = read() {
                    saw_bye |= msg["type"] == "bye";
                }
                if !saw_bye {
                    std::process::exit(2);
                }
            }
            "stubborn" => std::thread::sleep(Duration::from_secs(60)),
            other => panic!("unknown child mode {other}"),
        }
    }

    #[test]
    fn echo_plugin_round_trip() {
        let wakes = Arc::new(AtomicU32::new(0));
        let w = Arc::clone(&wakes);
        let wake: Wake = Box::new(move || {
            w.fetch_add(1, Ordering::SeqCst);
        });
        // A disabled entry with the same name must not catch the replies.
        let disabled = ProcessConfig {
            enabled: false,
            ..child_config("child", false)
        };
        let host = Guard(Some(PluginHost::start_with(
            &[disabled, child_config("child", false)],
            Some(wake),
            options("echo"),
        )));
        let h = host.host();
        let end = Instant::now() + LONG;
        let mut commands = Vec::new();
        while commands.is_empty() && Instant::now() < end {
            commands = h.take_commands();
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(
            commands,
            [PluginCommand {
                plugin: "child".into(),
                id: 1,
                command: Request::Status {
                    text: "hello from the child".into()
                },
            }],
            "{:?}",
            h.status()
        );
        assert!(wakes.load(Ordering::SeqCst) >= 1);
        assert_eq!(h.status()[0].state, PluginState::Disabled);
        let running = h.status()[1].clone();
        assert_eq!(running.state, PluginState::Running);
        assert!(running.pid.is_some());
        h.broadcast(&Event::track(
            EventKind::TrackStarted,
            TrackFields::new().with("title", "Çığ 🎵"),
        ));
        let mut data = serde_json::Map::new();
        data.insert("shown".into(), Value::from(true));
        h.reply("child", 1, Ok(Value::Object(data)));
        // Unknown plugins and ids are ignored.
        h.reply("child", 99, Ok(Value::Null));
        h.reply("nobody", 1, Ok(Value::Null));
        let done = wait_status(h, 1, |s| s.state != PluginState::Running);
        assert_eq!(done.state, PluginState::Exited, "{done:?}");
        assert_eq!(done.pid, None);
        assert_eq!(done.restarts, 0);
        assert!(h.take_commands().is_empty());
        host.shutdown();
    }

    #[test]
    fn crashing_plugin_is_restarted_then_marked_failed() {
        let opts = HostOptions {
            backoff: [Duration::from_millis(20); 3],
            ..options("crash")
        };
        let host = Guard(Some(PluginHost::start_with(
            &[child_config("crasher", true)],
            None,
            opts,
        )));
        let s = wait_status(host.host(), 0, |s| s.state == PluginState::Failed);
        assert_eq!(s.state, PluginState::Failed, "{s:?}");
        assert_eq!(s.restarts, MAX_RESTARTS);
        assert_eq!(
            s.last_error.as_deref(),
            Some("exited with code 3: crashing on purpose")
        );
        host.shutdown();
    }

    #[test]
    fn crash_without_restart_fails_at_once() {
        let host = Guard(Some(PluginHost::start_with(
            &[child_config("once", false)],
            None,
            options("crash"),
        )));
        let s = wait_status(host.host(), 0, |s| s.state == PluginState::Failed);
        assert_eq!((s.state, s.restarts), (PluginState::Failed, 0), "{s:?}");
        host.shutdown();
    }

    #[test]
    fn clean_exit_is_not_restarted() {
        let host = Guard(Some(PluginHost::start_with(
            &[child_config("quitter", true)],
            None,
            options("quit"),
        )));
        let s = wait_status(host.host(), 0, |s| s.state == PluginState::Exited);
        assert_eq!((s.state, s.restarts), (PluginState::Exited, 0), "{s:?}");
        assert_eq!(s.last_error, None);
        host.shutdown();
    }

    #[test]
    fn shutdown_says_bye_and_closes_input() {
        let opts = HostOptions {
            grace: LONG,
            ..options("linger")
        };
        let host = PluginHost::start_with(&[child_config("polite", false)], None, opts);
        let s = wait_status(&host, 0, |s| s.state == PluginState::Running);
        assert_eq!(s.state, PluginState::Running);
        let shared = Arc::clone(&host.shared);
        let begin = Instant::now();
        host.shutdown();
        // It exited by itself (code 0 = it saw "bye" before the end of its
        // input), long before the grace period.
        assert!(begin.elapsed() < LONG / 2);
        let slots = shared.slots.lock().unwrap();
        let s = &slots[0].status;
        assert_eq!(s.state, PluginState::Stopped);
        assert_eq!(s.last_error, None, "{s:?}");
        assert!(slots[0].io.is_none());
    }

    #[test]
    fn stubborn_plugin_is_killed_after_the_grace_period() {
        let opts = HostOptions {
            grace: Duration::from_millis(300),
            ..options("stubborn")
        };
        let host = PluginHost::start_with(&[child_config("stubborn", true)], None, opts);
        let s = wait_status(&host, 0, |s| s.state == PluginState::Running);
        assert_eq!(s.state, PluginState::Running);
        let shared = Arc::clone(&host.shared);
        let begin = Instant::now();
        host.shutdown();
        let took = begin.elapsed();
        assert!(took >= Duration::from_millis(300), "{took:?}");
        assert!(took < Duration::from_secs(20), "{took:?}");
        let s = shared.slots.lock().unwrap()[0].status.clone();
        assert_eq!(s.state, PluginState::Stopped);
        assert_eq!(
            s.last_error.as_deref(),
            Some("did not exit within 300 ms after \"bye\"; ended")
        );
    }

    #[test]
    fn dropping_the_host_stops_plugins_in_the_background() {
        let opts = HostOptions {
            grace: Duration::from_millis(100),
            ..options("stubborn")
        };
        let host = PluginHost::start_with(&[child_config("dropped", false)], None, opts);
        let s = wait_status(&host, 0, |s| s.state == PluginState::Running);
        assert_eq!(s.state, PluginState::Running);
        let shared = Arc::clone(&host.shared);
        let begin = Instant::now();
        drop(host);
        assert!(begin.elapsed() < Duration::from_millis(100));
        let end = Instant::now() + LONG;
        while shared.slots.lock().unwrap()[0].status.state != PluginState::Stopped
            && Instant::now() < end
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(
            shared.slots.lock().unwrap()[0].status.state,
            PluginState::Stopped
        );
    }

    #[test]
    fn entries_that_cannot_run() {
        let ok = |name: &str| ProcessConfig {
            name: name.into(),
            program: r"Z:\lorem-test\missing plugin.exe".into(),
            ..ProcessConfig::default()
        };
        let configs = [
            ProcessConfig {
                enabled: false,
                ..ok("off")
            },
            ProcessConfig {
                program: " ".into(),
                ..ok("no program")
            },
            ok("missing"),
            ok("MISSING"),
            ProcessConfig {
                name: String::new(),
                ..ok("")
            },
        ];
        let host = Guard(Some(PluginHost::start(&configs, None)));
        let h = host.host();
        h.sync();
        let s = h.status();
        assert_eq!(s.len(), 5);
        assert_eq!(s[0].state, PluginState::Disabled);
        assert_eq!(
            (s[1].state, s[1].last_error.as_deref()),
            (PluginState::Failed, Some("program is empty"))
        );
        assert_eq!(s[2].state, PluginState::Failed);
        let error = s[2].last_error.clone().unwrap_or_default();
        assert!(
            error.starts_with(r"could not start Z:\lorem-test\missing plugin.exe: ")
                && error.contains("os error"),
            "{error}"
        );
        assert_eq!(
            s[2].restarts, 0,
            "a plugin that never started is not restarted"
        );
        assert_eq!(
            (s[3].state, s[3].last_error.as_deref()),
            (
                PluginState::Failed,
                Some("another plugin has the same name")
            )
        );
        assert_eq!(
            (s[4].state, s[4].last_error.as_deref()),
            (PluginState::Failed, Some("name is empty"))
        );
        // Nothing runs: these are no-ops.
        h.broadcast(&Event::new(EventKind::Stopped));
        h.reply("missing", 1, Ok(Value::Null));
        assert!(h.take_commands().is_empty());
        host.shutdown();
    }

    #[test]
    fn nothing_to_run_starts_no_thread() {
        let host = PluginHost::start(
            &[ProcessConfig {
                name: "off".into(),
                program: "x.exe".into(),
                enabled: false,
                ..ProcessConfig::default()
            }],
            None,
        );
        assert!(host.supervisor.is_none());
        assert_eq!(host.status()[0].state, PluginState::Disabled);
        host.shutdown();
        assert!(PluginHost::start(&[], None).status().is_empty());
    }

    #[test]
    fn log_budget_allows_bursts_then_counts() {
        let mut b = LogBudget::new();
        let allowed = (0..100).filter(|_| b.allow().is_some()).count();
        assert_eq!(allowed, LOG_BURST as usize);
        b.tokens = 1.0;
        assert_eq!(b.allow(), Some(100 - LOG_BURST as u64));
    }
}

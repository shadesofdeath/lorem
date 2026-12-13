//! Event hooks: `[[plugins.hook]]` programs started when an event happens.
//!
//! [`HookDispatcher::emit`] never waits: it stamps the event and hands it to
//! the worker thread of [`super::runner`], which starts the matching hooks.
//! Each hook starts at most once per [`HOOK_INTERVAL`]: an event within the
//! interval is held and started when the interval ends, and further events
//! meanwhile replace the held one, so a burst (skipping through ten tracks)
//! starts the hook for the first event and then for the latest one only.

use std::sync::Arc;
use std::time::{Duration, Instant};

use super::config::{first_error, hook_issues, ConsoleMode, HookConfig};
use super::event::{Event, EventKind};
use super::fields::EventFields;
use super::launch::{Launch, Origin};
use super::notify::Wake;
use super::runner::{Job, OsSpawner, RunEvent, Schedule, Spawner, Worker};
use crate::playlist::titleformat::Format;

/// The shortest time between two starts of one hook.
pub const HOOK_INTERVAL: Duration = Duration::from_millis(250);

/// Time source of the rate limit (a fake one in tests).
pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
}

/// [`Instant::now`].
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Starts hooks for events, at most once per [`HOOK_INTERVAL`] per hook.
/// Without a runnable hook (none configured, all disabled or invalid) there
/// is no thread and [`HookDispatcher::emit`] does nothing.
pub struct HookDispatcher {
    worker: Option<Worker>,
    clock: Arc<dyn Clock>,
    /// The kinds some runnable hook listens to.
    kinds: Vec<EventKind>,
}

impl HookDispatcher {
    /// Compiles the enabled, valid hooks; `wake` is called (on a background
    /// thread) when [`RunEvent`]s are waiting in [`HookDispatcher::take`].
    pub fn new(hooks: &[HookConfig], wake: Option<Wake>) -> HookDispatcher {
        HookDispatcher::with_clock(hooks, wake, Arc::new(SystemClock))
    }

    /// [`HookDispatcher::new`] with another clock for the rate limit.
    pub fn with_clock(
        hooks: &[HookConfig],
        wake: Option<Wake>,
        clock: Arc<dyn Clock>,
    ) -> HookDispatcher {
        HookDispatcher::with_parts(hooks, wake, clock, OsSpawner)
    }

    pub(crate) fn with_parts(
        hooks: &[HookConfig],
        wake: Option<Wake>,
        clock: Arc<dyn Clock>,
        spawner: impl Spawner,
    ) -> HookDispatcher {
        let compiled: Vec<CompiledHook> = hooks
            .iter()
            .enumerate()
            .filter_map(|(index, h)| CompiledHook::new(index, h))
            .collect();
        let mut kinds: Vec<EventKind> = Vec::new();
        for h in &compiled {
            if !kinds.contains(&h.kind) {
                kinds.push(h.kind);
            }
        }
        let worker = (!compiled.is_empty()).then(|| {
            let schedule = HookSchedule {
                throttles: compiled.iter().map(|_| Throttle::default()).collect(),
                hooks: compiled,
                clock: Arc::clone(&clock),
            };
            Worker::start("lorem-hooks", schedule, spawner, wake)
        });
        HookDispatcher {
            worker,
            clock,
            kinds,
        }
    }

    /// Whether no hook will ever run.
    pub fn is_empty(&self) -> bool {
        self.worker.is_none()
    }

    /// Starts (now or after the rate limit) every hook listening to
    /// `event.kind`. Never waits.
    pub fn emit(&self, event: Event) {
        if let Some(w) = &self.worker {
            if self.kinds.contains(&event.kind) {
                w.send(Job::Event(event, self.clock.now()));
            }
        }
    }

    /// Every launch outcome since the last call (re-arms the wake callback).
    pub fn take(&self) -> Vec<RunEvent> {
        self.worker.as_ref().map(Worker::take).unwrap_or_default()
    }

    /// Makes the worker look at its deadlines now (after moving a fake clock).
    #[cfg(test)]
    fn tick(&self) {
        if let Some(w) = &self.worker {
            w.send(Job::Tick);
        }
    }

    #[cfg(test)]
    fn sync(&self) {
        if let Some(w) = &self.worker {
            w.sync();
        }
    }
}

/// A runnable hook with its formats parsed once.
struct CompiledHook {
    index: usize,
    kind: EventKind,
    program: String,
    args: Vec<Format>,
    working_dir: Option<Format>,
    visible: bool,
}

impl CompiledHook {
    fn new(index: usize, h: &HookConfig) -> Option<CompiledHook> {
        if !h.enabled {
            return None;
        }
        if let Some(issue) = first_error(&hook_issues(h)) {
            crate::log_warn!("plugins.hook[{index}] is not run: {issue}");
            return None;
        }
        Some(CompiledHook {
            index,
            kind: h.event_kind()?,
            program: h.program.trim().to_string(),
            args: h.args.iter().map(|a| Format::parse(a)).collect(),
            working_dir: h.working_dir.as_deref().map(Format::parse),
            visible: h.console == ConsoleMode::Visible,
        })
    }

    fn launch(&self, event: &Event) -> Launch {
        let src = EventFields(event);
        Launch {
            origin: Origin::Hook {
                index: self.index,
                event: self.kind,
            },
            program: self.program.clone(),
            args: self.args.iter().map(|f| f.eval(&src)).collect(),
            working_dir: self
                .working_dir
                .as_ref()
                .map(|f| f.eval(&src))
                .filter(|w| !w.trim().is_empty()),
            visible: self.visible,
        }
    }
}

/// The rate limit of one hook: at most one item per [`HOOK_INTERVAL`]; an item
/// offered too early is held until the interval ends, and a later offer
/// replaces it.
#[derive(Debug)]
struct Throttle<T> {
    /// When the last item went out.
    last: Option<Instant>,
    /// The held item and when it may go.
    held: Option<(Instant, T)>,
}

impl<T> Default for Throttle<T> {
    fn default() -> Throttle<T> {
        Throttle {
            last: None,
            held: None,
        }
    }
}

impl<T> Throttle<T> {
    /// An item at `now`: returned when it may go now, held otherwise.
    fn offer(&mut self, now: Instant, item: T) -> Option<T> {
        if let Some((_, held)) = &mut self.held {
            *held = item;
            return None;
        }
        if let Some(last) = self.last {
            let next = last + HOOK_INTERVAL;
            if now < next {
                self.held = Some((next, item));
                return None;
            }
        }
        self.last = Some(now);
        Some(item)
    }

    /// The held item, once its time has come.
    fn due(&mut self, now: Instant) -> Option<T> {
        if !matches!(&self.held, Some((at, _)) if now >= *at) {
            return None;
        }
        let (_, item) = self.held.take()?;
        self.last = Some(now);
        Some(item)
    }

    fn deadline(&self) -> Option<Instant> {
        self.held.as_ref().map(|(at, _)| *at)
    }
}

/// The hooks' [`Schedule`]: one throttle per hook.
struct HookSchedule {
    hooks: Vec<CompiledHook>,
    throttles: Vec<Throttle<Event>>,
    clock: Arc<dyn Clock>,
}

impl Schedule for HookSchedule {
    fn event(&mut self, event: Event, at: Instant, out: &mut Vec<Launch>) {
        for (hook, throttle) in self.hooks.iter().zip(self.throttles.iter_mut()) {
            if hook.kind == event.kind {
                if let Some(e) = throttle.offer(at, event.clone()) {
                    out.push(hook.launch(&e));
                }
            }
        }
    }

    fn due(&mut self, out: &mut Vec<Launch>) {
        let now = self.clock.now();
        for (hook, throttle) in self.hooks.iter().zip(self.throttles.iter_mut()) {
            if let Some(e) = throttle.due(now) {
                out.push(hook.launch(&e));
            }
        }
    }

    fn timeout(&self) -> Option<Duration> {
        let now = self.clock.now();
        self.throttles
            .iter()
            .filter_map(Throttle::deadline)
            .min()
            .map(|at| at.saturating_duration_since(now))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::fields::TrackFields;
    use crate::plugins::runner::Spawned;
    use std::io;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Mutex;

    /// A clock that only moves when told to.
    struct FakeClock {
        base: Instant,
        ms: AtomicU64,
    }

    impl FakeClock {
        fn new() -> Arc<FakeClock> {
            Arc::new(FakeClock {
                base: Instant::now(),
                ms: AtomicU64::new(0),
            })
        }

        fn set(&self, ms: u64) {
            self.ms.store(ms, Ordering::SeqCst);
        }
    }

    impl Clock for FakeClock {
        fn now(&self) -> Instant {
            self.base + Duration::from_millis(self.ms.load(Ordering::SeqCst))
        }
    }

    /// Records launches instead of starting processes.
    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<Launch>>>);

    impl Capture {
        fn take(&self) -> Vec<Launch> {
            std::mem::take(&mut *self.0.lock().unwrap())
        }
    }

    impl Spawner for Capture {
        fn spawn(&mut self, launch: &Launch) -> io::Result<Spawned> {
            let mut v = self.0.lock().unwrap();
            v.push(launch.clone());
            Ok(Spawned {
                pid: 1000 + v.len() as u32,
                child: None,
            })
        }
    }

    fn hook(event: &str, program: &str, args: &[&str]) -> HookConfig {
        HookConfig {
            event: event.into(),
            program: program.into(),
            args: args.iter().map(|s| s.to_string()).collect(),
            ..HookConfig::default()
        }
    }

    fn started(title: &str) -> Event {
        Event::track(
            EventKind::TrackStarted,
            TrackFields::new()
                .with("artist", "Northern Static")
                .with("title", title),
        )
    }

    /// (program, args) of each launch.
    fn summary(launches: &[Launch]) -> Vec<(String, Vec<String>)> {
        launches
            .iter()
            .map(|l| (l.program.clone(), l.args.clone()))
            .collect()
    }

    fn pair(program: &str, args: &[&str]) -> (String, Vec<String>) {
        (
            program.to_string(),
            args.iter().map(|s| s.to_string()).collect(),
        )
    }

    #[test]
    fn throttle_passes_the_first_and_coalesces_bursts() {
        let base = Instant::now();
        let at = |ms: u64| base + Duration::from_millis(ms);
        let mut t = Throttle::default();
        assert_eq!(t.offer(at(0), 1), Some(1));
        assert_eq!(t.deadline(), None);
        assert_eq!(t.offer(at(10), 2), None);
        assert_eq!(t.offer(at(20), 3), None);
        assert_eq!(t.deadline(), Some(at(250)));
        assert_eq!(t.due(at(249)), None);
        assert_eq!(t.due(at(250)), Some(3), "the latest of the burst");
        assert_eq!(t.due(at(260)), None);
        // The held item went out at 250: the next may go at 500.
        assert_eq!(t.offer(at(300), 4), None);
        assert_eq!(t.deadline(), Some(at(500)));
        // Late delivery counts from when it actually went out.
        assert_eq!(t.due(at(520)), Some(4));
        assert_eq!(t.offer(at(700), 5), None);
        assert_eq!(t.due(at(770)), Some(5));
        assert_eq!(t.offer(at(1100), 6), Some(6), "a quiet interval resets");
    }

    #[test]
    fn throttle_spacing_is_never_below_the_interval() {
        let base = Instant::now();
        let mut t = Throttle::default();
        let mut sent = Vec::new();
        // An event every 30 ms for 3 s, with the worker looking every 10 ms.
        for ms in (0..3000u64).step_by(10) {
            let now = base + Duration::from_millis(ms);
            if ms % 30 == 0 && t.offer(now, ms).is_some() {
                sent.push(ms);
            }
            if t.due(now).is_some() {
                sent.push(ms);
            }
        }
        assert!(sent.windows(2).all(|w| w[1] - w[0] >= 250), "{sent:?}");
        assert!(sent.len() >= 10, "{sent:?}");
    }

    #[test]
    fn dispatcher_rate_limits_with_a_fake_clock() {
        let clock = FakeClock::new();
        let capture = Capture::default();
        let hooks = [
            hook("track_started", "a.exe", &["%event%", "%artist% - %title%"]),
            hook("paused", "b.exe", &["%position_ms%"]),
            HookConfig {
                enabled: false,
                ..hook("track_started", "disabled.exe", &[])
            },
            hook("track_begun", "unknown-event.exe", &[]),
            hook("track_started", " ", &[]),
            hook("TRACK_STARTED", "c.exe", &["[%album%]", "x"]),
        ];
        let d = HookDispatcher::with_parts(&hooks, None, clock.clone(), capture.clone());
        assert!(!d.is_empty());

        d.emit(started("One"));
        d.emit(Event::new(EventKind::Paused).with("position_ms", 1500));
        d.emit(Event::new(EventKind::Stopped)); // no hook listens
        d.sync();
        assert_eq!(
            summary(&capture.take()),
            [
                pair("a.exe", &["track_started", "Northern Static - One"]),
                pair("c.exe", &["", "x"]),
                pair("b.exe", &["1500"]),
            ]
        );

        // A burst within the interval is held and coalesces to the latest.
        clock.set(100);
        d.emit(started("Two"));
        d.emit(started("Three"));
        d.tick();
        d.sync();
        assert!(capture.take().is_empty());
        clock.set(249);
        d.tick();
        d.sync();
        assert!(capture.take().is_empty());
        clock.set(250);
        d.tick();
        d.sync();
        assert_eq!(
            summary(&capture.take()),
            [
                pair("a.exe", &["track_started", "Northern Static - Three"]),
                pair("c.exe", &["", "x"]),
            ]
        );

        // The next one is held until 500 again; other hooks are independent.
        clock.set(300);
        d.emit(started("Four"));
        d.emit(Event::new(EventKind::Paused).with("position_ms", 9));
        d.sync();
        assert_eq!(summary(&capture.take()), [pair("b.exe", &["9"])]);
        clock.set(500);
        d.tick();
        d.sync();
        assert_eq!(capture.take().len(), 2);

        let events = d.take();
        assert_eq!(events.len(), 8, "{events:?}");
        assert!(events.iter().all(|e| matches!(e, RunEvent::Started { .. })));
        assert_eq!(
            events[0].origin(),
            &Origin::Hook {
                index: 0,
                event: EventKind::TrackStarted
            }
        );
        assert_eq!(
            events[1].origin(),
            &Origin::Hook {
                index: 5,
                event: EventKind::TrackStarted
            }
        );
    }

    #[test]
    fn held_event_starts_by_itself_with_the_real_clock() {
        let capture = Capture::default();
        let hooks = [hook("track_skipped", "s.exe", &["%title%"])];
        let d = HookDispatcher::with_parts(&hooks, None, Arc::new(SystemClock), capture.clone());
        let skipped =
            |t: &str| Event::track(EventKind::TrackSkipped, TrackFields::new().with("title", t));
        let begin = Instant::now();
        d.emit(skipped("a"));
        d.emit(skipped("b"));
        d.emit(skipped("c"));
        let end = begin + Duration::from_secs(30);
        let mut got = Vec::new();
        while got.len() < 2 && Instant::now() < end {
            got.extend(capture.take());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(begin.elapsed() >= HOOK_INTERVAL);
        assert_eq!(
            summary(&got),
            [pair("s.exe", &["a"]), pair("s.exe", &["c"])]
        );
    }

    #[test]
    fn no_runnable_hook_means_no_thread() {
        let hooks = [
            HookConfig {
                enabled: false,
                ..hook("paused", "x.exe", &[])
            },
            hook("nonsense", "y.exe", &[]),
        ];
        let d = HookDispatcher::new(&hooks, None);
        assert!(d.is_empty());
        d.emit(Event::new(EventKind::Paused));
        assert!(d.take().is_empty());
        assert!(HookDispatcher::new(&[], None).is_empty());
    }

    #[test]
    fn real_hook_process_runs_hidden() {
        let hooks = [hook(
            "library_updated",
            "cmd.exe",
            &["/d", "/c", "exit", "%tracks%"],
        )];
        let d = HookDispatcher::new(&hooks, None);
        d.emit(Event::new(EventKind::LibraryUpdated).with("tracks", 4));
        let events =
            crate::plugins::runner::tests::wait_events(|| d.take(), 2, Duration::from_secs(30));
        assert!(
            events
                .iter()
                .any(|e| matches!(e, RunEvent::Exited { code: Some(4), .. })),
            "{events:?}"
        );
    }
}

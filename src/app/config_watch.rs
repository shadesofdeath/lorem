//! `config.toml` edited outside Lorem (README §17.1: "dosya değişirse
//! (`ReadDirectoryChangesW`) yeniden yüklenir").
//!
//! A background thread watches the settings folder (not its subfolders) with
//! [`DirWatcher::start_flat`]. Every change that names the file restarts a
//! [`DEBOUNCE`] wait — editors and Lorem's own atomic save touch it several
//! times — after which the thread reads the file. Text Lorem wrote itself
//! ([`ConfigWatch::wrote`]) or has already reported is ignored; anything else
//! is parsed with [`Settings::parse_edited`] (never touching the file) and
//! handed to the UI thread, which is woken with [`APP_CONFIG`]. The UI thread
//! never reads the disk for this.
//!
//! A result read before Lorem's latest save of the file is stale (the save
//! replaced what was read): [`Reload::writes`] tells the UI thread so.

use crate::config::settings::LoadResult;
use crate::config::Settings;
use crate::sys::watch::{Change, DirWatcher};
use crate::sys::window::Poster;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Window message: [`ConfigWatch::take`] has results.
pub const APP_CONFIG: u32 = 16;

/// Quiet time after the last change before the file is read.
pub const DEBOUNCE: Duration = Duration::from_millis(300);

/// Reads that fail (the file still locked by the editor) are retried this
/// many times, [`DEBOUNCE`] apart.
const READ_RETRIES: u32 = 5;

/// A new `config.toml`, read and parsed on the watcher thread.
#[derive(Debug)]
pub struct Reload {
    /// How many times Lorem had written the file when it was read; stale when
    /// [`ConfigWatch::writes`] has moved on since.
    pub writes: u64,
    /// The settings in it, or why it is not valid TOML (the file is left
    /// alone either way).
    pub result: Result<LoadResult, String>,
}

/// When to read the file: [`DEBOUNCE`] after the latest change.
#[derive(Debug, Default)]
pub struct Debounce {
    due: Option<Instant>,
}

impl Debounce {
    /// A change was seen at `now`: the wait starts over.
    pub fn touch(&mut self, now: Instant) {
        self.due = Some(now + DEBOUNCE);
    }

    /// How long to wait for the next change before reading; `None` while no
    /// change is waiting.
    pub fn timeout(&self, now: Instant) -> Option<Duration> {
        self.due.map(|d| d.saturating_duration_since(now))
    }

    /// True once the quiet time has passed (then it waits for a new change).
    pub fn fire(&mut self, now: Instant) -> bool {
        if self.due.is_some_and(|d| now >= d) {
            self.due = None;
            true
        } else {
            false
        }
    }
}

/// What the file held when Lorem last wrote or read it, and how many times
/// Lorem wrote it: Lorem's own saves are not reported as edits.
#[derive(Debug, Default)]
pub struct Known {
    text: Option<Vec<u8>>,
    writes: u64,
}

impl Known {
    /// Lorem wrote `text` to the file.
    pub fn wrote(&mut self, text: Vec<u8>) {
        self.text = Some(text);
        self.writes += 1;
    }

    /// The file holds `text` now: `Some(writes)` when that is news — neither
    /// Lorem's own save nor something reported already — which it is from
    /// then on.
    pub fn seen(&mut self, text: &[u8]) -> Option<u64> {
        if self.text.as_deref() == Some(text) {
            return None;
        }
        self.text = Some(text.to_vec());
        Some(self.writes)
    }

    /// The file as it is when watching starts (not news); kept when Lorem
    /// wrote it meanwhile.
    pub fn start(&mut self, text: Option<Vec<u8>>) {
        if self.text.is_none() {
            self.text = text;
        }
    }

    pub fn writes(&self) -> u64 {
        self.writes
    }
}

/// Whether a batch of changes in the folder may have changed the file `name`
/// (an atomic save renames a temporary file onto it; lost events count too).
pub fn touches(changes: &[Change], name: &OsStr) -> bool {
    let is = |p: &Path| {
        p.file_name().is_some_and(|n| {
            n.to_string_lossy()
                .eq_ignore_ascii_case(&name.to_string_lossy())
        })
    };
    changes.iter().any(|c| match c {
        Change::Added(p) | Change::Removed(p) | Change::Modified(p) => is(p),
        Change::Renamed { from, to } => is(from) || is(to),
        Change::Overflow => true,
    })
}

enum Msg {
    Touch,
    Quit,
}

/// Watches `config.toml`; dropping it stops the thread.
pub struct ConfigWatch {
    tx: Sender<Msg>,
    known: Arc<Mutex<Known>>,
    results: Receiver<Reload>,
    posted: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ConfigWatch {
    /// Starts watching `file` on a background thread (which also opens the
    /// folder: starting never waits for the disk). `poster` wakes the UI with
    /// [`APP_CONFIG`] (none in tests). Failures are logged; the watch then
    /// simply reports nothing.
    pub fn start(file: PathBuf, poster: Option<Poster>) -> ConfigWatch {
        let (tx, rx) = mpsc::channel();
        let (rtx, results) = mpsc::channel();
        let known = Arc::new(Mutex::new(Known::default()));
        let posted = Arc::new(AtomicBool::new(false));
        let thread = {
            let (tx, known, posted) = (tx.clone(), Arc::clone(&known), Arc::clone(&posted));
            std::thread::Builder::new()
                .name("lorem-config-watch".into())
                .spawn(move || {
                    let wake = move || {
                        if !posted.swap(true, Ordering::AcqRel) {
                            if let Some(p) = &poster {
                                p.post(APP_CONFIG, 0, 0);
                            }
                        }
                    };
                    run(&file, tx, rx, &known, rtx, wake);
                })
                .map_err(|e| crate::log_error!("config watch thread: {e}"))
                .ok()
        };
        ConfigWatch {
            tx,
            known,
            results,
            posted,
            thread,
        }
    }

    /// Lorem wrote `text` to the file (call right after each save).
    pub fn wrote(&self, text: Vec<u8>) {
        lock(&self.known).wrote(text);
    }

    /// How many times Lorem has written the file so far.
    pub fn writes(&self) -> u64 {
        lock(&self.known).writes()
    }

    /// The new versions read since the last call (re-arms the UI wake-up).
    pub fn take(&self) -> Vec<Reload> {
        self.posted.store(false, Ordering::Release);
        self.results.try_iter().collect()
    }
}

impl Drop for ConfigWatch {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn lock(known: &Mutex<Known>) -> MutexGuard<'_, Known> {
    known.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The watcher thread: opens the watch, then reads the file whenever it has
/// been quiet for [`DEBOUNCE`] after a change.
fn run(
    file: &Path,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    known: &Mutex<Known>,
    results: Sender<Reload>,
    wake: impl Fn(),
) {
    let (Some(dir), Some(name)) = (file.parent(), file.file_name().map(OsString::from)) else {
        return;
    };
    let watcher = DirWatcher::start_flat(
        dir,
        Box::new(move |changes| {
            if touches(&changes, &name) {
                let _ = tx.send(Msg::Touch);
            }
        }),
    );
    let _watcher = match watcher {
        Ok(w) => w,
        Err(e) => {
            crate::log_error!("config watch: {e}");
            return;
        }
    };
    lock(known).start(std::fs::read(file).ok());
    let mut debounce = Debounce::default();
    let mut retries = 0;
    loop {
        let msg = match debounce.timeout(Instant::now()) {
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(t) => rx.recv_timeout(t),
        };
        match msg {
            Ok(Msg::Touch) => {
                debounce.touch(Instant::now());
                retries = 0;
                continue;
            }
            Ok(Msg::Quit) | Err(RecvTimeoutError::Disconnected) => return,
            Err(RecvTimeoutError::Timeout) => {}
        }
        if !debounce.fire(Instant::now()) {
            continue;
        }
        let text = match std::fs::read(file) {
            Ok(text) => text,
            // Removed (or not renamed into place yet): the next change counts.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                if retries < READ_RETRIES {
                    retries += 1;
                    debounce.touch(Instant::now());
                } else {
                    crate::log_error!("config watch: {}: {e}", file.display());
                }
                continue;
            }
        };
        let Some(writes) = lock(known).seen(&text) else {
            continue;
        };
        let result = Settings::parse_edited(&text);
        if results.send(Reload { writes, result }).is_err() {
            return;
        }
        wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debounce_waits_for_quiet() {
        let t0 = Instant::now();
        let mut d = Debounce::default();
        assert_eq!(d.timeout(t0), None);
        assert!(!d.fire(t0 + Duration::from_secs(10)));
        d.touch(t0);
        assert_eq!(d.timeout(t0), Some(DEBOUNCE));
        assert!(!d.fire(t0 + Duration::from_millis(299)));
        // Another change starts the wait over.
        d.touch(t0 + Duration::from_millis(200));
        assert!(!d.fire(t0 + Duration::from_millis(400)));
        assert_eq!(
            d.timeout(t0 + Duration::from_millis(400)),
            Some(Duration::from_millis(100))
        );
        assert!(d.fire(t0 + Duration::from_millis(500)));
        // Once.
        assert!(!d.fire(t0 + Duration::from_millis(900)));
        assert_eq!(d.timeout(t0 + Duration::from_millis(900)), None);
        // Overdue: no wait at all.
        d.touch(t0);
        assert_eq!(d.timeout(t0 + Duration::from_secs(1)), Some(Duration::ZERO));
    }

    #[test]
    fn own_saves_and_repeats_are_not_news() {
        let mut k = Known::default();
        k.start(Some(b"theme = 1".to_vec()));
        assert_eq!(k.seen(b"theme = 1"), None, "what was there at the start");
        // Lorem saves: the same text read back is its own.
        k.wrote(b"theme = 2".to_vec());
        assert_eq!(k.writes(), 1);
        assert_eq!(k.seen(b"theme = 2"), None);
        // The user edits: news once, with the save count at the time.
        assert_eq!(k.seen(b"theme = 3"), Some(1));
        assert_eq!(k.seen(b"theme = 3"), None);
        // Another save, then the user puts the old text back: news again.
        k.wrote(b"theme = 4".to_vec());
        assert_eq!(k.seen(b"theme = 3"), Some(2));
        // A save made before watching started is kept as the known text.
        let mut k = Known::default();
        k.wrote(b"saved".to_vec());
        k.start(Some(b"older".to_vec()));
        assert_eq!(k.seen(b"saved"), None);
    }

    #[test]
    fn only_changes_naming_the_file_count() {
        let name = OsStr::new("config.toml");
        let dir = Path::new(r"C:\Users\u\AppData\Roaming\Lorem");
        let p = |n: &str| dir.join(n);
        assert!(touches(&[Change::Modified(p("config.toml"))], name));
        assert!(touches(&[Change::Modified(p("CONFIG.TOML"))], name));
        // Lorem's atomic save: the temporary file is renamed onto it.
        assert!(touches(
            &[
                Change::Added(p("config.toml.tmp")),
                Change::Renamed {
                    from: p("config.toml.tmp"),
                    to: p("config.toml"),
                },
            ],
            name
        ));
        // An editor that renames the file away first.
        assert!(touches(
            &[Change::Renamed {
                from: p("config.toml"),
                to: p("config.toml~"),
            }],
            name
        ));
        assert!(touches(&[Change::Overflow], name));
        assert!(!touches(
            &[
                Change::Modified(p("state.toml")),
                Change::Modified(p("library.db")),
                Change::Added(p("config.toml.tmp")),
                Change::Modified(p("config.toml.bak")),
            ],
            name
        ));
        assert!(!touches(&[], name));
    }

    /// A folder under %TEMP%, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            let dir = std::env::temp_dir()
                .join(format!("lorem-config-watch-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("temp dir");
            TempDir(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Results until `n` came or `secs` passed.
    fn collect(w: &ConfigWatch, n: usize, secs: u64) -> Vec<Reload> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        let mut out = Vec::new();
        while out.len() < n && Instant::now() < deadline {
            out.extend(w.take());
            std::thread::sleep(Duration::from_millis(20));
        }
        out
    }

    #[test]
    fn edits_are_reported_and_own_saves_are_not() {
        let dir = TempDir::new("live");
        let file = dir.0.join("config.toml");
        Settings::default().save(&file).expect("save");
        let w = ConfigWatch::start(file.clone(), None);
        // Let the thread open the watch and read the starting text.
        std::thread::sleep(Duration::from_millis(300));
        // Lorem saves (atomically): nothing to report.
        let mut s = Settings::default();
        s.general.theme = crate::config::settings::Theme::Dark;
        s.save(&file).expect("save");
        w.wrote(s.to_text().expect("text").into_bytes());
        assert!(collect(&w, 1, 1).is_empty(), "own save reported");
        // An editor writes the file in place, in two steps.
        let edited = s
            .to_text()
            .expect("text")
            .replace("theme = \"dark\"", "theme = \"light\"");
        std::fs::write(&file, &edited[..20]).expect("write");
        std::fs::write(&file, &edited).expect("write");
        let got = collect(&w, 1, 5);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].writes, 1);
        let r = got[0].result.as_ref().expect("valid");
        assert_eq!(
            r.settings.general.theme,
            crate::config::settings::Theme::Light
        );
        // Broken TOML is reported as such, the file stays as it is.
        std::fs::write(&file, "[general\ntheme = ").expect("write");
        let got = collect(&w, 1, 5);
        assert!(
            matches!(&got[..], [Reload { result: Err(e), .. }] if e.starts_with("line ")),
            "{got:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&file).expect("read"),
            "[general\ntheme = "
        );
        assert!(!dir.0.join("config.toml.bak").exists());
        drop(w);
    }
}

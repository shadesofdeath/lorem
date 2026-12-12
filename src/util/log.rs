//! Tiny file logger: `<data>\logs\lorem.log`, rotated at 1 MiB.

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Mutex;

#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error = 1,
    Warn = 2,
    Info = 3,
    Debug = 4,
}

impl Level {
    pub fn parse(s: &str) -> Level {
        match s.to_ascii_lowercase().as_str() {
            "error" => Level::Error,
            "warn" | "warning" => Level::Warn,
            "debug" | "trace" => Level::Debug,
            _ => Level::Info,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Level::Error => "ERROR",
            Level::Warn => "WARN",
            Level::Info => "INFO",
            Level::Debug => "DEBUG",
        }
    }
}

struct Sink {
    file: File,
    path: PathBuf,
    written: u64,
}

static SINK: Mutex<Option<Sink>> = Mutex::new(None);
static LEVEL: AtomicU8 = AtomicU8::new(Level::Info as u8);

const MAX_BYTES: u64 = 1024 * 1024;

/// Opens (and rotates) the log file. Safe to call more than once.
pub fn init(dir: &Path, level: Level) {
    set_level(level);
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let path = dir.join("lorem.log");
    if let Ok(meta) = std::fs::metadata(&path) {
        if meta.len() > MAX_BYTES {
            let _ = std::fs::rename(&path, dir.join("lorem.old.log"));
        }
    }
    let written = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    if let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) {
        if let Ok(mut g) = SINK.lock() {
            *g = Some(Sink {
                file,
                path,
                written,
            });
        }
    }
}

pub fn set_level(level: Level) {
    LEVEL.store(level as u8, Ordering::Relaxed);
}

pub fn enabled(level: Level) -> bool {
    (level as u8) <= LEVEL.load(Ordering::Relaxed)
}

pub fn write(level: Level, args: fmt::Arguments) {
    if !enabled(level) {
        return;
    }
    let t = crate::sys::time::local_now();
    let line = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03} {:5} {}\r\n",
        t.year,
        t.month,
        t.day,
        t.hour,
        t.minute,
        t.second,
        t.millis,
        level.name(),
        args
    );
    if let Ok(mut g) = SINK.lock() {
        if let Some(s) = g.as_mut() {
            if s.written > MAX_BYTES * 2 {
                // Truncate runaway logs in long sessions.
                if let Ok(f) = File::create(&s.path) {
                    s.file = f;
                    s.written = 0;
                }
            }
            if s.file.write_all(line.as_bytes()).is_ok() {
                s.written += line.len() as u64;
            }
        }
    }
}

#[macro_export]
macro_rules! log_error {
    ($($t:tt)*) => { $crate::util::log::write($crate::util::log::Level::Error, format_args!($($t)*)) };
}

#[macro_export]
macro_rules! log_warn {
    ($($t:tt)*) => { $crate::util::log::write($crate::util::log::Level::Warn, format_args!($($t)*)) };
}

#[macro_export]
macro_rules! log_info {
    ($($t:tt)*) => { $crate::util::log::write($crate::util::log::Level::Info, format_args!($($t)*)) };
}

#[macro_export]
macro_rules! log_debug {
    ($($t:tt)*) => { $crate::util::log::write($crate::util::log::Level::Debug, format_args!($($t)*)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_parse_and_filter() {
        assert_eq!(Level::parse("WARN"), Level::Warn);
        assert_eq!(Level::parse("nonsense"), Level::Info);
        set_level(Level::Warn);
        assert!(enabled(Level::Error));
        assert!(!enabled(Level::Info));
        set_level(Level::Info);
    }
}

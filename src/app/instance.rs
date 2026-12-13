//! Single instance and command forwarding (README §16).
//!
//! The first instance owns the named mutex `Local\Lorem.SingleInstance` and marks
//! its main window. A second instance makes its file arguments absolute, encodes
//! its commands, sends them to that window with `WM_COPYDATA` and exits without
//! creating a window or reading the library and settings. The first instance runs
//! them like its own command line.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use super::args::Command;
use crate::config::Paths;
use crate::log_info;
use crate::sys::process::{self, SingleInstance};
use crate::sys::window;
use crate::util::text::fnv1a64;

/// Mutex name of README §16.
pub const MUTEX_NAME: &str = r"Local\Lorem.SingleInstance";
/// `COPYDATASTRUCT::dwData` of a command message ("LRMC").
pub const COPYDATA_KIND: usize = 0x4C52_4D43;
/// The first two fields of a command message: format name and version.
const MAGIC: &str = "lorem-commands";
const FORMAT: &str = "1";
/// A command line is at most 32 767 characters: anything this big is not ours.
const MAX_PAYLOAD: usize = 1 << 20;
/// How long a second instance waits for the first one's window (it may still be
/// starting, or shutting down).
const WAIT_FOR_FIRST: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(100);

/// The mutex name. With `LOREM_HOME` set (tests, development) or in a portable
/// copy (§17.1) a hash of the data folder is appended, so such an instance never
/// talks to a normal one, nor to one with other data.
pub fn mutex_name(home: Option<&OsStr>) -> String {
    match home {
        None => MUTEX_NAME.to_string(),
        Some(h) => format!("{MUTEX_NAME}.{:016x}", fnv1a64(home_identity(h).as_bytes())),
    }
}

/// [`mutex_name`] for the data folder of `paths`: the plain name for the normal
/// profile folders, the folder's own name with `LOREM_HOME` set (`lorem_home`)
/// or in a portable copy — whose files and commands must never go to an
/// installed Lorem, nor the other way round.
pub fn mutex_name_for(paths: &Paths, lorem_home: bool) -> String {
    mutex_name((lorem_home || paths.portable).then_some(paths.data.as_os_str()))
}

/// [`mutex_name_for`] this process (`LOREM_HOME`, `portable.txt`).
pub fn current_mutex_name() -> String {
    mutex_name_for(&Paths::resolve(), std::env::var_os("LOREM_HOME").is_some())
}

/// One spelling per folder: absolute, backslashes, no trailing separator, lower
/// case (Windows paths are case-insensitive).
fn home_identity(home: &OsStr) -> String {
    let p = std::path::absolute(home).unwrap_or_else(|_| PathBuf::from(home));
    let s = p.to_string_lossy().replace('/', "\\");
    s.trim_end_matches('\\').to_lowercase()
}

/// The value the first instance marks its window with; derived from the mutex
/// name, never 0.
pub fn window_key(mutex: &str) -> usize {
    (fnv1a64(mutex.as_bytes()) as usize) | 1
}

fn field(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(s.as_bytes());
    out.push(0);
}

/// Encodes commands for `WM_COPYDATA`: UTF-8 fields, each NUL-terminated (no path
/// or argument can contain a NUL): `lorem-commands`, `1`, then per command its
/// verb, and for file commands the number of files and the files. `/openfiles`
/// (the jump list's "Open files…") travels as `opendialog`.
pub fn encode(commands: &[Command]) -> Vec<u8> {
    let mut out = Vec::new();
    field(&mut out, MAGIC);
    field(&mut out, FORMAT);
    for c in commands {
        let (verb, files) = match c {
            Command::Play => ("play", None),
            Command::Pause => ("pause", None),
            Command::PlayPause => ("playpause", None),
            Command::Stop => ("stop", None),
            Command::Next => ("next", None),
            Command::Prev => ("prev", None),
            Command::Add(f) => ("add", Some(f)),
            Command::Enqueue(f) => ("enqueue", Some(f)),
            Command::Open(f) => ("open", Some(f)),
            Command::OpenDialog => ("opendialog", None),
        };
        let Some(files) = files else {
            field(&mut out, verb);
            continue;
        };
        let files: Vec<&String> = files
            .iter()
            .filter(|f| !f.is_empty() && !f.contains('\0'))
            .collect();
        if files.is_empty() {
            continue;
        }
        field(&mut out, verb);
        field(&mut out, &files.len().to_string());
        for f in files {
            field(&mut out, f);
        }
    }
    out
}

/// Decodes a command message; `None` for anything else (wrong kind, size,
/// encoding, header, verb or file count, empty file names, trailing bytes).
/// An empty list (a second instance started without arguments) is valid.
pub fn decode(kind: usize, data: &[u8]) -> Option<Vec<Command>> {
    if kind != COPYDATA_KIND || data.len() > MAX_PAYLOAD {
        return None;
    }
    let text = std::str::from_utf8(data).ok()?;
    let body = text.strip_suffix('\0')?;
    let mut fields = body.split('\0');
    if fields.next()? != MAGIC || fields.next()? != FORMAT {
        return None;
    }
    let mut out = Vec::new();
    while let Some(verb) = fields.next() {
        let c = match verb {
            "play" => Command::Play,
            "pause" => Command::Pause,
            "playpause" => Command::PlayPause,
            "stop" => Command::Stop,
            "next" => Command::Next,
            "prev" => Command::Prev,
            "opendialog" => Command::OpenDialog,
            "add" | "enqueue" | "open" => {
                let n: usize = fields.next()?.parse().ok()?;
                if n == 0 {
                    return None;
                }
                let mut files = Vec::with_capacity(n.min(1024));
                for _ in 0..n {
                    let f = fields.next()?;
                    if f.is_empty() {
                        return None;
                    }
                    files.push(f.to_string());
                }
                match verb {
                    "add" => Command::Add(files),
                    "enqueue" => Command::Enqueue(files),
                    _ => Command::Open(files),
                }
            }
            _ => return None,
        };
        out.push(c);
    }
    Some(out)
}

/// `scheme://…` (streams and other URLs) is not a file path; a one-letter scheme
/// is a drive (`C://x`).
fn is_url(s: &str) -> bool {
    s.trim_start().split_once("://").is_some_and(|(scheme, _)| {
        scheme.len() >= 2
            && scheme.starts_with(|c: char| c.is_ascii_alphabetic())
            && scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
    })
}

fn absolute_arg(arg: &str, base: &Path) -> String {
    if is_url(arg) {
        return arg.to_string();
    }
    let joined = base.join(arg);
    std::path::absolute(&joined)
        .unwrap_or(joined)
        .to_string_lossy()
        .into_owned()
}

/// Makes the file arguments absolute against `base` (the working directory of the
/// process that got them), with `.` and `..` resolved; URLs stay as they are,
/// empty arguments are dropped, and so are file commands left without files.
pub fn absolutize(commands: &mut Vec<Command>, base: &Path) {
    for c in commands.iter_mut() {
        if let Command::Add(f) | Command::Enqueue(f) | Command::Open(f) = c {
            f.retain(|s| !s.trim().is_empty());
            for s in f.iter_mut() {
                *s = absolute_arg(s, base);
            }
        }
    }
    commands.retain(
        |c| !matches!(c, Command::Add(f) | Command::Enqueue(f) | Command::Open(f) if f.is_empty()),
    );
}

/// Whether the first instance comes to the front for forwarded commands: when
/// files are opened (§16 "play the first one added"), when the jump list's "Open
/// files…" shows the Open dialog (owned by the window, so it must be visible),
/// and when Lorem is simply started again (no arguments: the user wants to see
/// the window). Transport commands (`/next`, the other jump list tasks) and
/// `/add` / `/enqueue` leave it as it is.
pub fn wants_front(commands: &[Command]) -> bool {
    commands.is_empty()
        || commands
            .iter()
            .any(|c| matches!(c, Command::Open(_) | Command::OpenDialog))
}

/// Outcome of [`claim`].
pub enum Claim {
    /// This is the first instance: keep the guard for the lifetime of the process.
    First(SingleInstance),
    /// The commands went to the running instance; exit with code 0.
    Forwarded,
    /// Another instance holds the mutex but did not take the commands.
    Failed(String),
}

/// Becomes the first instance, or forwards `commands` to it. While the other
/// instance's window is missing (still starting) it is looked for again; if that
/// instance exits meanwhile, this one takes over.
pub fn claim(commands: &[Command]) -> Claim {
    let name = current_mutex_name();
    if name != MUTEX_NAME {
        log_info!("single instance: {name} (own data folder: apart from a normal instance)");
    }
    let mut guard = SingleInstance::acquire(&name);
    if !guard.already_running {
        return Claim::First(guard);
    }
    let key = window_key(&name);
    let payload = encode(commands);
    let deadline = Instant::now() + WAIT_FOR_FIRST;
    loop {
        if let Some(win) = process::find_instance_window(key) {
            window::allow_set_foreground_any();
            if window::send_copy_data(win, COPYDATA_KIND, &payload) {
                return Claim::Forwarded;
            }
        } else if guard.try_take_over() {
            log_info!("single instance: the previous instance has exited");
            return Claim::First(guard);
        }
        if Instant::now() >= deadline {
            return Claim::Failed(format!(
                "another instance is running but did not answer within {} s",
                WAIT_FOR_FIRST.as_secs()
            ));
        }
        std::thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn files(f: &[&str]) -> Vec<String> {
        f.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn round_trip() {
        let commands = vec![
            Command::Play,
            Command::Pause,
            Command::PlayPause,
            Command::Stop,
            Command::Next,
            Command::Prev,
            Command::OpenDialog,
            Command::Open(files(&[r"C:\Music\Two Words\01 Track.flac", r"D:\x.mp3"])),
            Command::Add(files(&[r"C:\Müzik\Şarkı ığüşöç İ.flac"])),
            Command::Enqueue(files(&[
                r"\\server\share\日本語 🎵.opus",
                "http://radio:8000/a b",
            ])),
        ];
        let data = encode(&commands);
        assert_eq!(decode(COPYDATA_KIND, &data), Some(commands));
    }

    #[test]
    fn empty_list_is_valid() {
        let data = encode(&[]);
        assert_eq!(data, b"lorem-commands\x001\x00");
        assert_eq!(decode(COPYDATA_KIND, &data), Some(Vec::new()));
    }

    #[test]
    fn unrepresentable_files_are_left_out() {
        let data = encode(&[
            Command::Add(files(&["", "a\0b"])),
            Command::Open(files(&["", r"C:\ok.flac"])),
        ]);
        assert_eq!(
            decode(COPYDATA_KIND, &data),
            Some(vec![Command::Open(files(&[r"C:\ok.flac"]))])
        );
    }

    #[test]
    fn malformed_payloads_are_ignored() {
        let good = encode(&[Command::Open(files(&[r"C:\a.flac"]))]);
        assert!(decode(COPYDATA_KIND, &good).is_some());
        // Wrong kind.
        assert_eq!(decode(COPYDATA_KIND + 1, &good), None);
        let bad: &[&[u8]] = &[
            b"",
            b"\0",
            b"garbage",
            b"lorem-commands\x00",
            b"lorem-commands\x002\x00",
            b"lorem-commands\x001",
            b"other\x001\x00play\x00",
            b"lorem-commands\x001\x00jump\x00",
            b"lorem-commands\x001\x00play\x00\x00",
            b"lorem-commands\x001\x00open\x00",
            b"lorem-commands\x001\x00open\x000\x00",
            b"lorem-commands\x001\x00open\x00x\x00C:\\a\x00",
            b"lorem-commands\x001\x00open\x00-1\x00C:\\a\x00",
            b"lorem-commands\x001\x00open\x002\x00C:\\a\x00",
            b"lorem-commands\x001\x00open\x001\x00\x00",
            b"lorem-commands\x001\x00open\x0099999999999999999999\x00C:\\a\x00",
            b"lorem-commands\x001\x00add\x001\x00\xff\xfe\x00",
        ];
        for b in bad {
            assert_eq!(
                decode(COPYDATA_KIND, b),
                None,
                "{:?}",
                String::from_utf8_lossy(b)
            );
        }
        let huge = vec![b'a'; MAX_PAYLOAD + 1];
        assert_eq!(decode(COPYDATA_KIND, &huge), None);
    }

    #[test]
    fn portable_copies_and_test_homes_are_instances_of_their_own() {
        let appdata = Some(OsStr::new(r"C:\Users\u\AppData\Roaming"));
        let local = Some(OsStr::new(r"C:\Users\u\AppData\Local"));
        let normal = Paths::resolve_with(None, Some(Path::new(r"D:\Lorem")), false, appdata, local);
        assert_eq!(mutex_name_for(&normal, false), MUTEX_NAME);
        let portable =
            Paths::resolve_with(None, Some(Path::new(r"D:\Lorem")), true, appdata, local);
        let a = mutex_name_for(&portable, false);
        assert_ne!(a, MUTEX_NAME);
        assert_eq!(a, mutex_name(Some(OsStr::new(r"d:\lorem\data"))));
        let elsewhere =
            Paths::resolve_with(None, Some(Path::new(r"E:\Lorem")), true, appdata, local);
        assert_ne!(mutex_name_for(&elsewhere, false), a);
        // LOREM_HOME keeps the name it always had.
        let home = OsStr::new(r"C:\Temp\lorem-a");
        let test = Paths::resolve_with(
            Some(home),
            Some(Path::new(r"D:\Lorem")),
            true,
            appdata,
            local,
        );
        assert_eq!(mutex_name_for(&test, true), mutex_name(Some(home)));
    }

    #[test]
    fn mutex_name_with_and_without_home() {
        assert_eq!(mutex_name(None), r"Local\Lorem.SingleInstance");
        let a = mutex_name(Some(OsStr::new(r"C:\Temp\lorem-a")));
        assert!(a.starts_with(r"Local\Lorem.SingleInstance."), "{a}");
        assert_eq!(a.len(), MUTEX_NAME.len() + 1 + 16);
        // One folder, one name, however it is spelled.
        assert_eq!(a, mutex_name(Some(OsStr::new(r"c:/temp/LOREM-A/"))));
        assert_eq!(a, mutex_name(Some(OsStr::new(r"C:\Temp\x\..\lorem-a"))));
        // Another folder, another name; and never the plain one.
        let b = mutex_name(Some(OsStr::new(r"C:\Temp\lorem-b")));
        assert_ne!(a, b);
        assert_ne!(a, mutex_name(None));
        // The window key follows the name and is never 0.
        assert_ne!(window_key(&a), window_key(&b));
        assert_ne!(window_key(&a), window_key(MUTEX_NAME));
        assert_eq!(window_key(&a), window_key(&a.clone()));
        assert_ne!(window_key(""), 0);
    }

    #[test]
    fn file_arguments_become_absolute() {
        let base = Path::new(r"C:\Users\Me\Music");
        let mut c = vec![
            Command::Next,
            Command::Open(files(&[
                "a.flac",
                r"Sub Dir\b c.mp3",
                r"..\Other\ç.ogg",
                r".\d.wav",
                r"D:\Abs\e.flac",
                r"\Root\f.flac",
                r"\\server\share\g.flac",
                "http://example.com/stream",
                "ICY://radio:8000/",
                "C://Odd/h.flac",
                "",
                "   ",
            ])),
            Command::Enqueue(files(&[""])),
        ];
        absolutize(&mut c, base);
        assert_eq!(
            c,
            vec![
                Command::Next,
                Command::Open(files(&[
                    r"C:\Users\Me\Music\a.flac",
                    r"C:\Users\Me\Music\Sub Dir\b c.mp3",
                    r"C:\Users\Me\Other\ç.ogg",
                    r"C:\Users\Me\Music\d.wav",
                    r"D:\Abs\e.flac",
                    r"C:\Root\f.flac",
                    r"\\server\share\g.flac",
                    "http://example.com/stream",
                    "ICY://radio:8000/",
                    r"C:\Odd\h.flac",
                ])),
            ]
        );
    }

    #[test]
    fn coming_to_the_front() {
        assert!(wants_front(&[]));
        assert!(wants_front(&[Command::Open(files(&["a"]))]));
        assert!(wants_front(&[Command::Stop, Command::Open(files(&["a"]))]));
        assert!(wants_front(&[Command::OpenDialog]));
        assert!(!wants_front(&[Command::Next]));
        assert!(!wants_front(&[Command::Pause]));
        assert!(!wants_front(&[Command::Add(files(&["a"]))]));
        assert!(!wants_front(&[Command::Enqueue(files(&["a"]))]));
    }
}

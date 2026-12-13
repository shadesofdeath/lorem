//! Directory change notifications for the library watcher (§10.2) and the
//! settings file (§17.1).
//!
//! [`DirWatcher::start`] watches a folder and its subfolders with one overlapped
//! `ReadDirectoryChangesW` request at a time on a background thread and hands each
//! batch of raw [`Change`]s (absolute paths) to a callback on that thread. Lost
//! events are reported as [`Change::Overflow`]. So is a watch that ends because the
//! folder itself was deleted or renamed or its handle failed (e.g. a network share
//! went away); the thread then ends.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread::JoinHandle;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_IO_INCOMPLETE, ERROR_NOTIFY_ENUM_DIR, ERROR_OPERATION_ABORTED, HANDLE,
    WAIT_OBJECT_0, WAIT_TIMEOUT, WIN32_ERROR,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED,
    FILE_ACTION_REMOVED, FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
    FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentThread, ResetEvent, SetThreadPriority, WaitForMultipleObjects,
    WaitForSingleObject, INFINITE, THREAD_PRIORITY_BELOW_NORMAL,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use super::sync::Event;
use super::{wide_os, SysError, SysResult};

/// One raw change below a watched folder (absolute paths).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Added(PathBuf),
    Removed(PathBuf),
    Modified(PathBuf),
    Renamed {
        from: PathBuf,
        to: PathBuf,
    },
    /// Events were lost (buffer overflow); the whole root must be rescanned.
    Overflow,
}

/// Notification buffer: 64 KiB, the most a network share accepts.
const BUFFER_BYTES: usize = 64 * 1024;
/// How long a rename's old name waits for its new name to come with the next buffer.
const RENAME_GRACE_MS: u32 = 100;
/// How long stopping waits for the cancelled request to end.
const CANCEL_WAIT_MS: u32 = 2_000;
/// The watcher thread only waits, decodes and runs the callback.
const STACK_BYTES: usize = 256 * 1024;

/// Watches a folder tree on a background thread; dropping it stops the watch.
pub struct DirWatcher {
    stop: Arc<Event>,
    alive: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl DirWatcher {
    /// Watches `root` and its subfolders (files and folders: names, size, last write).
    /// `on_change` runs on the watcher's own thread with each batch of raw changes
    /// (absolute paths; a change repeated back to back is listed once). Changes are
    /// collected from the moment this returns. Fails if `root` cannot be watched.
    pub fn start(
        root: &Path,
        on_change: Box<dyn FnMut(Vec<Change>) + Send>,
    ) -> SysResult<DirWatcher> {
        DirWatcher::start_with(root, true, on_change)
    }

    /// Like [`DirWatcher::start`], but only the files and folders directly in
    /// `root` are watched, not what is below its subfolders.
    pub fn start_flat(
        root: &Path,
        on_change: Box<dyn FnMut(Vec<Change>) + Send>,
    ) -> SysResult<DirWatcher> {
        DirWatcher::start_with(root, false, on_change)
    }

    fn start_with(
        root: &Path,
        subtree: bool,
        on_change: Box<dyn FnMut(Vec<Change>) + Send>,
    ) -> SysResult<DirWatcher> {
        let root = std::path::absolute(root)
            .map_err(|e| SysError::msg(format!("{}: {e}", root.display())))?;
        let watch = Watch::open(&root, subtree)?;
        let stop = Arc::new(Event::new()?);
        let alive = Arc::new(AtomicBool::new(true));
        let (ready_tx, ready_rx) = mpsc::channel();
        let thread = {
            let (stop, alive) = (Arc::clone(&stop), Arc::clone(&alive));
            let mut on_change = on_change;
            std::thread::Builder::new()
                .name("lorem-watch".into())
                .stack_size(STACK_BYTES)
                .spawn(move || {
                    let mut watch = watch;
                    // SAFETY: pseudo-handle of the current thread.
                    let _ = unsafe {
                        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL)
                    };
                    // Requests are issued and cancelled on this thread only, so the
                    // starting thread's exit never cancels one.
                    let armed = watch
                        .arm()
                        .and_then(|()| still_there(&root))
                        .map_err(|e| with_path(&root, e));
                    let ok = armed.is_ok();
                    let _ = ready_tx.send(armed);
                    if ok {
                        run(&mut watch, &root, &stop, &alive, &mut *on_change);
                    }
                    // Dropping `watch` cancels a request in flight before its buffer goes.
                })
                .map_err(|e| SysError::msg(format!("folder watch thread: {e}")))?
        };
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(DirWatcher {
                stop,
                alive,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err(SysError::msg("folder watch thread ended"))
            }
        }
    }

    /// False once the watch has ended; its last batch ended with [`Change::Overflow`].
    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire) && self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }
}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        self.stop.set();
        if let Some(thread) = self.thread.take() {
            // A callback that drops its own watcher must not wait for itself.
            if thread.thread().id() != std::thread::current().id() {
                let _ = thread.join();
            }
        }
    }
}

/// The watcher thread's loop; returns when `stop` is signalled or the watch fails.
fn run(
    watch: &mut Watch,
    root: &Path,
    stop: &Event,
    alive: &AtomicBool,
    on_change: &mut dyn FnMut(Vec<Change>),
) {
    // A rename's old name waiting for its new name, which may come with the next buffer.
    let mut old_name: Option<PathBuf> = None;
    loop {
        let timeout = if old_name.is_some() {
            RENAME_GRACE_MS
        } else {
            INFINITE
        };
        let mut batch = Vec::new();
        let mut failed = false;
        match wait(stop, watch, timeout) {
            Wake::Stop => return,
            Wake::Timeout => {
                // The new name never came: the old one is simply gone.
                batch.extend(old_name.take().map(Change::Removed));
                if !batch.is_empty() {
                    on_change(batch);
                }
                continue;
            }
            Wake::Failed => failed = true,
            Wake::Io => match watch.complete(true) {
                Done::Bytes(0) | Done::Overflow => {
                    batch.extend(old_name.take().map(Change::Removed));
                    batch.push(Change::Overflow);
                }
                Done::Bytes(n) => decode(root, watch.bytes(n), &mut old_name, &mut batch),
                Done::Aborted | Done::Pending => {}
                Done::Failed => failed = true,
            },
        }
        // Re-arm before the callback runs so the kernel keeps collecting changes. A root
        // that is gone (deleted, or renamed: the paths would be wrong) ends the watch;
        // checked after re-arming, so a later deletion fails the new request.
        if !failed && watch.arm().and_then(|()| still_there(root)).is_err() {
            failed = true;
        }
        if failed {
            batch.extend(old_name.take().map(Change::Removed));
            if batch.last() != Some(&Change::Overflow) {
                batch.push(Change::Overflow);
            }
            // Before the callback, so whoever receives the overflow sees the watch ended.
            alive.store(false, Ordering::Release);
        }
        if !batch.is_empty() {
            on_change(batch);
        }
        if failed {
            return;
        }
    }
}

/// What woke the watcher thread.
enum Wake {
    Stop,
    Io,
    Timeout,
    Failed,
}

fn wait(stop: &Event, watch: &Watch, timeout_ms: u32) -> Wake {
    let handles = [stop.handle(), watch.event.0];
    // SAFETY: both handles stay open for the duration of the call.
    let r = unsafe { WaitForMultipleObjects(&handles, false, timeout_ms) };
    if r == WAIT_OBJECT_0 {
        Wake::Stop
    } else if r.0 == WAIT_OBJECT_0.0 + 1 {
        Wake::Io
    } else if r == WAIT_TIMEOUT {
        Wake::Timeout
    } else {
        Wake::Failed
    }
}

/// Appends the changes of one notification buffer to `out`. `old_name` carries a
/// rename's old name whose new name has not been seen yet.
fn decode(root: &Path, buf: &[u8], old_name: &mut Option<PathBuf>, out: &mut Vec<Change>) {
    for (action, name) in records(buf) {
        let path = root.join(OsString::from_wide(&name));
        if action == FILE_ACTION_RENAMED_NEW_NAME.0 {
            let change = match old_name.take() {
                Some(from) => Change::Renamed { from, to: path },
                None => Change::Added(path),
            };
            push(out, change);
            continue;
        }
        // Anything but the new name ends a pending rename: its old name is gone.
        if let Some(gone) = old_name.take() {
            push(out, Change::Removed(gone));
        }
        match action {
            a if a == FILE_ACTION_RENAMED_OLD_NAME.0 => *old_name = Some(path),
            a if a == FILE_ACTION_ADDED.0 => push(out, Change::Added(path)),
            a if a == FILE_ACTION_REMOVED.0 => push(out, Change::Removed(path)),
            a if a == FILE_ACTION_MODIFIED.0 => push(out, Change::Modified(path)),
            _ => {}
        }
    }
}

/// `out.push(c)` unless `c` repeats the previous change.
fn push(out: &mut Vec<Change>, c: Change) {
    if out.last() != Some(&c) {
        out.push(c);
    }
}

/// `(Action, FileName)` of the FILE_NOTIFY_INFORMATION records in `buf`. Records are
/// DWORD-aligned and chained by `NextEntryOffset` (0 ends the chain); the name
/// length is in bytes. Decoding stops at anything malformed.
fn records(buf: &[u8]) -> Vec<(u32, Vec<u16>)> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    while let Some(header) = buf.get(offset..offset.saturating_add(12)) {
        let next = u32_at(header, 0) as usize;
        let action = u32_at(header, 4);
        let len = u32_at(header, 8) as usize;
        let start = offset + 12;
        let Some(bytes) = buf.get(start..start.saturating_add(len)) else {
            break;
        };
        let name = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        out.push((action, name));
        if next == 0 || !next.is_multiple_of(4) {
            break;
        }
        offset = offset.saturating_add(next);
    }
    out
}

/// Little-endian `u32` at `at` (`b` holds at least `at + 4` bytes).
fn u32_at(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// Fails once `root` is no longer a folder at its path.
fn still_there(root: &Path) -> SysResult<()> {
    if root.is_dir() {
        Ok(())
    } else {
        Err(SysError::msg("the folder is gone"))
    }
}

/// The error with the folder in front of its message.
fn with_path(root: &Path, e: SysError) -> SysError {
    SysError::new(e.code, format!("{}: {}", root.display(), e.message))
}

/// A kernel handle, closed on drop.
struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: the handle is owned by this value and closed exactly once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// The watched folder's handle with at most one overlapped request in flight.
///
/// The OVERLAPPED block and the buffer the kernel writes into are separate heap
/// blocks held by raw pointers: moving a `Watch` never moves them, and they are only
/// freed while no request is in flight (a request that cannot be cancelled leaks
/// them instead).
struct Watch {
    dir: Owned,
    /// Manual-reset event the kernel signals when the request completes.
    event: Owned,
    overlapped: *mut OVERLAPPED,
    buffer: *mut [u32],
    /// A request is in flight: the kernel may write `overlapped` and `buffer`.
    pending: bool,
    /// Subfolders are watched too.
    subtree: bool,
}

// SAFETY: the handles and heap blocks belong to this value alone and are used by one
// thread at a time; it moves to the watcher thread before the first request is issued.
unsafe impl Send for Watch {}

/// How a request ended.
enum Done {
    /// Bytes the kernel wrote into the buffer; 0 means its own buffer overflowed.
    Bytes(usize),
    /// The kernel lost events (`ERROR_NOTIFY_ENUM_DIR`).
    Overflow,
    /// Cancelled, but not by [`Watch::finish`].
    Aborted,
    /// The handle failed (the folder was deleted, the share disconnected, …).
    Failed,
    /// Still in flight.
    Pending,
}

impl Watch {
    /// Opens `root` for change notifications (with its subfolders when
    /// `subtree`). Sharing everything keeps the folder renamable and deletable
    /// while it is watched.
    fn open(root: &Path, subtree: bool) -> SysResult<Watch> {
        let name = wide_os(root.as_os_str());
        // SAFETY: `name` is NUL-terminated and outlives the call; the handle is owned
        // (and closed) by `Owned`.
        let dir = unsafe {
            CreateFileW(
                PCWSTR(name.as_ptr()),
                FILE_LIST_DIRECTORY.0,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
                None,
            )
        }
        .map_err(|e| with_path(root, e.into()))?;
        let dir = Owned(dir);
        // SAFETY: plain event creation (manual reset, not signalled); owned by `Owned`.
        let event = Owned(unsafe { CreateEventW(None, true, false, None)? });
        Ok(Watch {
            dir,
            event,
            overlapped: Box::into_raw(Box::new(OVERLAPPED::default())),
            buffer: Box::into_raw(vec![0u32; BUFFER_BYTES / 4].into_boxed_slice()),
            pending: false,
            subtree,
        })
    }

    /// Issues the next request: the folder (and its subtree when watched), file and
    /// folder names, size, last write.
    fn arm(&mut self) -> SysResult<()> {
        if self.pending {
            return Ok(());
        }
        // SAFETY: no request is in flight, so both heap blocks are ours to reset and lend
        // to the kernel; they stay allocated until the request has ended (`finish`,
        // `Drop`). The handles are open.
        unsafe {
            self.overlapped.write(OVERLAPPED {
                hEvent: self.event.0,
                ..Default::default()
            });
            ResetEvent(self.event.0)?;
            ReadDirectoryChangesW(
                self.dir.0,
                self.buffer.cast(),
                BUFFER_BYTES as u32,
                self.subtree,
                FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_DIR_NAME
                    | FILE_NOTIFY_CHANGE_SIZE
                    | FILE_NOTIFY_CHANGE_LAST_WRITE,
                None,
                Some(self.overlapped),
                None,
            )?;
        }
        self.pending = true;
        Ok(())
    }

    /// The outcome of the request in flight; `wait` blocks until it has ended.
    fn complete(&mut self, wait: bool) -> Done {
        if !self.pending {
            return Done::Aborted;
        }
        let mut bytes = 0u32;
        // SAFETY: the OVERLAPPED block belongs to the request on `dir` and is still
        // allocated; `bytes` is a valid out pointer.
        let result = unsafe { GetOverlappedResult(self.dir.0, self.overlapped, &mut bytes, wait) };
        let done = match result {
            Ok(()) => Done::Bytes(bytes as usize),
            Err(e) => match WIN32_ERROR::from_error(&e) {
                Some(ERROR_IO_INCOMPLETE) => return Done::Pending,
                Some(ERROR_NOTIFY_ENUM_DIR) => Done::Overflow,
                Some(ERROR_OPERATION_ABORTED) => Done::Aborted,
                _ => Done::Failed,
            },
        };
        self.pending = false;
        done
    }

    /// The first `n` bytes the kernel wrote; empty while a request is in flight.
    fn bytes(&self, n: usize) -> &[u8] {
        if self.pending {
            return &[];
        }
        // SAFETY: no request is in flight, so the kernel no longer writes the buffer,
        // which is BUFFER_BYTES long and lives as long as `self`.
        unsafe { std::slice::from_raw_parts(self.buffer.cast::<u8>(), n.min(BUFFER_BYTES)) }
    }

    /// Cancels the request in flight, if any, and waits for it to end.
    fn finish(&mut self) {
        if !self.pending {
            return;
        }
        // SAFETY: cancels this handle's own request (fails harmlessly if it has already
        // ended) and waits on our own open event.
        let ended = unsafe {
            let _ = CancelIoEx(self.dir.0, Some(self.overlapped.cast_const()));
            WaitForSingleObject(self.event.0, CANCEL_WAIT_MS) == WAIT_OBJECT_0
        };
        if ended {
            self.complete(false);
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.finish();
        if self.pending {
            // The file system ignored the cancellation: leak both blocks rather than
            // free memory it may still write. Closing the handle ends the request.
            crate::log_error!("folder watch: a change request could not be cancelled");
            return;
        }
        // SAFETY: no request is in flight; both blocks came from `Box::into_raw` in
        // `open` and are freed exactly once.
        unsafe {
            drop(Box::from_raw(self.overlapped));
            drop(Box::from_raw(self.buffer));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    const ROOT: &str = r"C:\Music";
    const ADDED: u32 = FILE_ACTION_ADDED.0;
    const REMOVED: u32 = FILE_ACTION_REMOVED.0;
    const MODIFIED: u32 = FILE_ACTION_MODIFIED.0;
    const OLD: u32 = FILE_ACTION_RENAMED_OLD_NAME.0;
    const NEW: u32 = FILE_ACTION_RENAMED_NEW_NAME.0;

    /// FILE_NOTIFY_INFORMATION records laid out as the kernel writes them.
    fn buffer(records: &[(u32, &str)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (i, (action, name)) in records.iter().enumerate() {
            let units: Vec<u16> = name.encode_utf16().collect();
            let len = units.len() * 2;
            let size = (12 + len + 3) & !3;
            let next = if i + 1 == records.len() { 0 } else { size };
            out.extend_from_slice(&(next as u32).to_le_bytes());
            out.extend_from_slice(&action.to_le_bytes());
            out.extend_from_slice(&(len as u32).to_le_bytes());
            for u in units {
                out.extend_from_slice(&u.to_le_bytes());
            }
            out.resize(out.len() + size - 12 - len, 0);
        }
        out
    }

    fn p(rel: &str) -> PathBuf {
        Path::new(ROOT).join(rel)
    }

    /// Decodes buffers one after another, as the thread does.
    fn decode_all(bufs: &[Vec<u8>]) -> (Vec<Change>, Option<PathBuf>) {
        let (mut out, mut old) = (Vec::new(), None);
        for b in bufs {
            decode(Path::new(ROOT), b, &mut old, &mut out);
        }
        (out, old)
    }

    #[test]
    fn records_are_decoded_in_order() {
        let buf = buffer(&[
            (ADDED, "a.flac"),
            (MODIFIED, r"Sub\b c.mp3"),
            (REMOVED, "Ünïcode ğüşıöç.ogg"),
        ]);
        let (out, old) = decode_all(&[buf]);
        assert_eq!(
            out,
            [
                Change::Added(p("a.flac")),
                Change::Modified(p(r"Sub\b c.mp3")),
                Change::Removed(p("Ünïcode ğüşıöç.ogg")),
            ]
        );
        assert_eq!(old, None);
    }

    #[test]
    fn rename_halves_pair_up() {
        let buf = buffer(&[
            (OLD, "a.flac"),
            (NEW, r"Sub\b.flac"),
            (OLD, "c.flac"),
            (ADDED, "d.flac"),
            (NEW, "e.flac"),
        ]);
        let (out, old) = decode_all(&[buf]);
        assert_eq!(
            out,
            [
                Change::Renamed {
                    from: p("a.flac"),
                    to: p(r"Sub\b.flac"),
                },
                // An old name without its new name is gone; a new name alone is added.
                Change::Removed(p("c.flac")),
                Change::Added(p("d.flac")),
                Change::Added(p("e.flac")),
            ]
        );
        assert_eq!(old, None);
    }

    #[test]
    fn old_name_waits_for_the_next_buffer() {
        let first = buffer(&[(ADDED, "x.flac"), (OLD, "a.flac")]);
        let (out, old) = decode_all(std::slice::from_ref(&first));
        assert_eq!(out, [Change::Added(p("x.flac"))]);
        assert_eq!(old, Some(p("a.flac")));
        let (out, old) = decode_all(&[first, buffer(&[(NEW, "b.flac")])]);
        assert_eq!(
            out,
            [
                Change::Added(p("x.flac")),
                Change::Renamed {
                    from: p("a.flac"),
                    to: p("b.flac"),
                },
            ]
        );
        assert_eq!(old, None);
    }

    #[test]
    fn repeated_changes_are_listed_once() {
        let buf = buffer(&[
            (MODIFIED, "a.flac"),
            (MODIFIED, "a.flac"),
            (MODIFIED, "b.flac"),
            (MODIFIED, "a.flac"),
        ]);
        let (out, _) = decode_all(&[buf]);
        assert_eq!(
            out,
            [
                Change::Modified(p("a.flac")),
                Change::Modified(p("b.flac")),
                Change::Modified(p("a.flac")),
            ]
        );
    }

    #[test]
    fn malformed_buffers_stop_decoding() {
        assert!(records(&[]).is_empty());
        assert!(records(&[1, 0, 0, 0, 1]).is_empty());
        let good = buffer(&[(ADDED, "a.flac"), (ADDED, "b.flac")]);
        // A name running past the end.
        assert!(records(&good[..20]).is_empty());
        let mut huge = good.clone();
        huge[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(records(&huge).is_empty());
        // A misaligned or out-of-range next offset ends the chain after the record.
        let mut odd = good.clone();
        odd[0..4].copy_from_slice(&13u32.to_le_bytes());
        assert_eq!(records(&odd).len(), 1);
        let mut far = good.clone();
        far[0..4].copy_from_slice(&0xFFFF_FFFCu32.to_le_bytes());
        assert_eq!(records(&far).len(), 1);
        assert_eq!(records(&good).len(), 2);
    }

    /// A folder under %TEMP%, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            let dir =
                std::env::temp_dir().join(format!("lorem-syswatch-{tag}-{}", std::process::id()));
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

    type Log = Arc<Mutex<Vec<Change>>>;

    fn watch(root: &Path) -> (DirWatcher, Log) {
        let log = Log::default();
        let sink = Arc::clone(&log);
        let w = DirWatcher::start(
            root,
            Box::new(move |batch| sink.lock().expect("log").extend(batch)),
        )
        .expect("watch");
        (w, log)
    }

    /// Waits (at most 5 s) until `log` holds every change in `want`.
    fn wait_for(log: &Log, want: &[Change]) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if want.iter().all(|c| log.lock().expect("log").contains(c)) {
                return true;
            }
            if Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn reports_file_and_folder_changes() {
        let dir = TempDir::new("changes");
        let root = &dir.0;
        let (w, log) = watch(root);
        let a = root.join("a.flac");
        std::fs::write(&a, b"one").expect("write");
        assert!(wait_for(&log, &[Change::Added(a.clone())]), "{log:?}");
        log.lock().expect("log").clear();
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&a)
            .expect("open");
        f.write_all(b"two").expect("append");
        drop(f);
        assert!(wait_for(&log, &[Change::Modified(a.clone())]), "{log:?}");
        let b = root.join("Müzik ğ.flac");
        std::fs::rename(&a, &b).expect("rename");
        let renamed = Change::Renamed {
            from: a.clone(),
            to: b.clone(),
        };
        assert!(wait_for(&log, &[renamed]), "{log:?}");
        let sub = root.join("Sub");
        std::fs::create_dir(&sub).expect("mkdir");
        let c = sub.join("c.mp3");
        std::fs::write(&c, b"x").expect("write");
        let want = [Change::Added(sub.clone()), Change::Added(c.clone())];
        assert!(wait_for(&log, &want), "{log:?}");
        std::fs::remove_file(&b).expect("remove");
        std::fs::remove_dir_all(&sub).expect("remove dir");
        let want = [Change::Removed(b), Change::Removed(c), Change::Removed(sub)];
        assert!(wait_for(&log, &want), "{log:?}");
        assert!(w.is_alive());
        assert!(!log.lock().expect("log").contains(&Change::Overflow));
    }

    #[test]
    fn flat_watch_skips_subfolder_contents() {
        let dir = TempDir::new("flat");
        let root = &dir.0;
        let sub = root.join("logs");
        std::fs::create_dir(&sub).expect("mkdir");
        let log = Log::default();
        let sink = Arc::clone(&log);
        let w = DirWatcher::start_flat(
            root,
            Box::new(move |batch| sink.lock().expect("log").extend(batch)),
        )
        .expect("watch");
        // A change below a subfolder first, then one in the folder itself:
        // once the second is reported the first would have been too.
        let deep = sub.join("lorem.log");
        std::fs::write(&deep, b"line").expect("write");
        let top = root.join("config.toml");
        std::fs::write(&top, b"[general]").expect("write");
        assert!(wait_for(&log, &[Change::Added(top)]), "{log:?}");
        assert!(
            !log.lock()
                .expect("log")
                .iter()
                .any(|c| matches!(c, Change::Added(p) | Change::Modified(p) if *p == deep)),
            "{log:?}"
        );
        assert!(w.is_alive());
    }

    #[test]
    fn drop_is_prompt_without_events() {
        let dir = TempDir::new("drop");
        let (w, log) = watch(&dir.0);
        std::thread::sleep(Duration::from_millis(50));
        let t = Instant::now();
        drop(w);
        assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
        assert!(log.lock().expect("log").is_empty());
    }

    #[test]
    fn removed_root_reports_one_overflow_and_ends() {
        let dir = TempDir::new("gone");
        let root = dir.0.join("root");
        std::fs::create_dir(&root).expect("mkdir");
        let (w, log) = watch(&root);
        std::fs::remove_dir(&root).expect("remove root");
        let deadline = Instant::now() + Duration::from_secs(5);
        while w.is_alive() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!w.is_alive());
        let log = log.lock().expect("log");
        let overflows = log.iter().filter(|c| **c == Change::Overflow).count();
        assert_eq!(overflows, 1, "{log:?}");
        assert_eq!(log.last(), Some(&Change::Overflow));
    }

    #[test]
    fn only_folders_can_be_watched() {
        let dir = TempDir::new("missing");
        assert!(DirWatcher::start(&dir.0.join("nope"), Box::new(|_| {})).is_err());
        let file = dir.0.join("file.txt");
        std::fs::write(&file, b"x").expect("write");
        assert!(DirWatcher::start(&file, Box::new(|_| {})).is_err());
    }
}

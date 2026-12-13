//! Library folder watching (§10.2): one [`DirWatcher`] per root folder. Raw changes
//! are narrowed to folders and audio files, merged by a [`Coalescer`] and handed over
//! as one [`Changes`] batch once no change arrived for 2 s, for an incremental scan.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub use crate::sys::watch::Change;
use crate::sys::watch::DirWatcher;
use crate::sys::{SysError, SysResult};
use crate::tags::read::is_audio;

/// Quiet time after the last change before a batch is released (README: 2 s).
pub const DELAY_MS: u64 = 2_000;
/// How often a root that cannot be watched (missing folder, offline drive) is retried.
const RETRY_MS: u64 = 30_000;
/// How long a root watched again after failing must keep running to count as resumed.
const CONFIRM_MS: u64 = 5_000;

/// One merged batch. Apply its parts in field order: `rescan`, `removed`,
/// `renamed`, `changed`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Changes {
    /// Added or modified files and added folders, by their current names. Scan each:
    /// a file is (re)read; a folder is scanned recursively, and records under it whose
    /// file is gone are marked missing. A path may be gone again by now.
    pub changed: Vec<PathBuf>,
    /// Removed files or folders, by their names before the batch: records at or under
    /// them are gone. Non-audio files may be listed (a folder name can contain a dot).
    pub removed: Vec<PathBuf>,
    /// File or folder renames and moves inside watched roots, in the order to apply
    /// them: the record at `from` (for a folder, every record under it) moves to `to`.
    /// A record already at `to` is replaced; if no record is at `from`, scan `to`.
    pub renamed: Vec<(PathBuf, PathBuf)>,
    /// Roots that lost events or whose watcher failed (or resumed after failing):
    /// rescan each completely. Nothing under them is listed elsewhere.
    pub rescan: Vec<PathBuf>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty()
            && self.removed.is_empty()
            && self.renamed.is_empty()
            && self.rescan.is_empty()
    }
}

/// Merges raw changes until none arrived for `delay_ms` (pure: time is passed in).
///
/// Every touched path is tracked by its current name together with where its content
/// was before the batch, plus the old paths whose content is gone, so a batch states
/// the net effect: duplicates collapse, a rename keeps its original source (`a → b
/// → c` is `a → c`), what is created and deleted again disappears, and nothing inside
/// a removed, newly created or rescanned folder is listed on its own. Paths compare
/// case-insensitively on whole components.
#[derive(Debug)]
pub struct Coalescer {
    delay_ms: u64,
    /// Time of the last change since the last batch.
    last_ms: Option<u64>,
    /// Touched paths by their current key.
    nodes: BTreeMap<Key, Node>,
    /// Paths (named as before the batch) whose content is gone.
    removed: BTreeMap<Key, PathBuf>,
    /// Roots to rescan.
    rescan: Vec<(Key, PathBuf)>,
}

impl Coalescer {
    pub fn new(delay_ms: u64) -> Coalescer {
        Coalescer {
            delay_ms,
            last_ms: None,
            nodes: BTreeMap::new(),
            removed: BTreeMap::new(),
            rescan: Vec::new(),
        }
    }

    /// Adds one raw change reported by the watcher of `root` at `now_ms`.
    pub fn push(&mut self, root: &Path, c: Change, now_ms: u64) {
        self.last_ms = Some(now_ms);
        match c {
            Change::Added(p) => self.touch(&p, true),
            Change::Modified(p) => self.touch(&p, false),
            Change::Removed(p) => self.remove(&p),
            Change::Renamed { from, to } => self.rename(&from, &to),
            Change::Overflow => self.overflow(root),
        }
    }

    /// When the pending batch is due (`delay_ms` after the last change), if any.
    pub fn deadline(&self) -> Option<u64> {
        self.last_ms.map(|t| t.saturating_add(self.delay_ms))
    }

    /// The merged batch once `delay_ms` passed since the last pushed change.
    pub fn take_ready(&mut self, now_ms: u64) -> Option<Changes> {
        if now_ms < self.deadline()? {
            return None;
        }
        self.last_ms = None;
        let changes = self.build();
        (!changes.is_empty()).then_some(changes)
    }

    fn rescanning(&self, k: &[u16]) -> bool {
        self.rescan.iter().any(|(r, _)| within(k, r))
    }

    fn origin_of(&self, k: &[u16], p: &Path) -> Option<PathBuf> {
        origin_in(&self.nodes, k, p)
    }

    /// `p` was added (`added`) or modified.
    fn touch(&mut self, p: &Path, added: bool) {
        let k = key(p);
        if self.rescanning(&k) {
            return;
        }
        if let Some(n) = self.nodes.get_mut(&k) {
            n.changed = true;
            return;
        }
        // Inside a folder created during the batch: scanning that folder covers it.
        let Some(origin) = self.origin_of(&k, p) else {
            return;
        };
        // Removed and back again: the old path with new content.
        let back = self.removed.remove(&key(&origin)).is_some();
        let origin = if added && !back {
            Origin::New
        } else {
            Origin::Same
        };
        let path = p.to_path_buf();
        self.nodes.insert(
            k,
            Node {
                path,
                origin,
                changed: true,
            },
        );
    }

    fn remove(&mut self, p: &Path) {
        let k = key(p);
        if self.rescanning(&k) {
            return;
        }
        let mut gone = Vec::new();
        match self.nodes.remove(&k) {
            Some(n) => gone.extend(match n.origin {
                Origin::Same => self.origin_of(&k, &n.path),
                Origin::From(o) => Some(o),
                Origin::New => None,
            }),
            None => gone.extend(self.origin_of(&k, p)),
        }
        for ik in keys_inside(&self.nodes, &k) {
            // Content moved in from elsewhere is gone too; everything else inside maps
            // into `p`'s old path or is new.
            if let Some(Node {
                origin: Origin::From(o),
                ..
            }) = self.nodes.remove(&ik)
            {
                gone.push(o);
            }
        }
        for o in gone {
            self.removed.insert(key(&o), o);
        }
    }

    fn rename(&mut self, from: &Path, to: &Path) {
        let (fk, tk) = (key(from), key(to));
        match (self.rescanning(&fk), self.rescanning(&tk)) {
            (true, true) => return,
            // One side is rescanned anyway: an addition or a removal is left.
            (true, false) => return self.touch(to, true),
            (false, true) => return self.remove(from),
            (false, false) => {}
        }
        // Moving onto a tracked path replaces it.
        if fk != tk && (self.nodes.contains_key(&tk) || !keys_inside(&self.nodes, &tk).is_empty()) {
            self.remove(to);
        }
        let (origin, changed) = match self.nodes.remove(&fk) {
            Some(n) => {
                let origin = match n.origin {
                    Origin::Same => self.origin_of(&fk, &n.path),
                    Origin::From(o) => Some(o),
                    Origin::New => None,
                };
                (origin, n.changed)
            }
            None => (self.origin_of(&fk, from), false),
        };
        // Whatever is tracked inside moves along.
        for ik in keys_inside(&self.nodes, &fk) {
            if let Some(mut n) = self.nodes.remove(&ik) {
                n.path = rebase(&n.path, from, to);
                self.nodes.insert(key(&n.path), n);
            }
        }
        let implied = self.origin_of(&tk, to);
        let (origin, changed) = match origin {
            // Moved back to where it came from.
            Some(o) if implied.as_ref() == Some(&o) => (Origin::Same, changed),
            Some(o) => (Origin::From(o), changed),
            None => match implied {
                // Inside a folder created during the batch: scanning that folder covers it.
                None => return,
                // New content onto a removed path: that path, modified.
                Some(i) if self.removed.remove(&key(&i)).is_some() => (Origin::Same, true),
                Some(_) => (Origin::New, true),
            },
        };
        let path = to.to_path_buf();
        self.nodes.insert(
            tk,
            Node {
                path,
                origin,
                changed,
            },
        );
    }

    fn overflow(&mut self, root: &Path) {
        let rk = key(root);
        if self.rescanning(&rk) {
            return;
        }
        self.rescan.retain(|(k, _)| !within(k, &rk));
        self.nodes.retain(|k, _| !within(k, &rk));
        self.removed.retain(|k, _| !within(k, &rk));
        self.rescan.push((rk, root.to_path_buf()));
    }

    /// The net effect of everything pushed since the last batch; resets the state.
    fn build(&mut self) -> Changes {
        let nodes = std::mem::take(&mut self.nodes);
        let mut removed = std::mem::take(&mut self.removed);
        let rescan = std::mem::take(&mut self.rescan);
        let mut changed = BTreeMap::new();
        let mut renames = Vec::new();
        for (k, n) in &nodes {
            if let Origin::From(o) = &n.origin {
                if origin_in(&nodes, k, &n.path).as_ref() != Some(o) {
                    renames.push(Rename {
                        from_key: key(o),
                        from: o.clone(),
                        to_key: k.clone(),
                        to: n.path.clone(),
                    });
                }
            }
            if n.changed {
                changed.insert(k.clone(), n.path.clone());
            }
        }
        let mut renamed = Vec::new();
        for r in order_renames(renames, &mut removed, &mut changed) {
            if covered(&removed, &r.from_key) {
                // The removals run first and delete its source: scan the target instead.
                changed.insert(r.to_key, r.to);
            } else {
                renamed.push((r.from, r.to));
            }
        }
        Changes {
            changed: outermost(&changed),
            removed: outermost(&removed),
            renamed,
            rescan: rescan.into_iter().map(|(_, p)| p).collect(),
        }
    }
}

/// Where a tracked path's content was before the batch.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Origin {
    /// At the path its folders imply (it was not moved itself).
    Same,
    /// Moved here from this path.
    From(PathBuf),
    /// It did not exist.
    New,
}

/// A path touched during the batch, by its current name.
#[derive(Clone, Debug)]
struct Node {
    path: PathBuf,
    origin: Origin,
    changed: bool,
}

/// A rename for the batch: from the path before the batch to the current one.
struct Rename {
    from_key: Key,
    from: PathBuf,
    to_key: Key,
    to: PathBuf,
}

/// Where `p` (key `k`) was before the batch, judged by the nearest moved or new
/// folder above it; `None` inside a folder created during the batch.
fn origin_in(nodes: &BTreeMap<Key, Node>, k: &[u16], p: &Path) -> Option<PathBuf> {
    for parent in parents(k) {
        match nodes.get(parent) {
            Some(Node {
                origin: Origin::New,
                ..
            }) => return None,
            Some(Node {
                origin: Origin::From(o),
                path,
                ..
            }) => return Some(rebase(p, path, o)),
            _ => {}
        }
    }
    Some(p.to_path_buf())
}

/// Orders renames so that applying them one by one equals applying them all at once:
/// a rename inside a renamed folder goes first, and one onto (or into) a path that
/// moves away waits for that move. A cycle (e.g. a swap through a temporary name) is
/// broken by turning one rename into removed + changed.
fn order_renames(
    renames: Vec<Rename>,
    removed: &mut BTreeMap<Key, PathBuf>,
    changed: &mut BTreeMap<Key, PathBuf>,
) -> Vec<Rename> {
    let n = renames.len();
    if n < 2 {
        return renames;
    }
    let sources: BTreeMap<Key, usize> = renames
        .iter()
        .enumerate()
        .map(|(i, r)| (r.from_key.clone(), i))
        .collect();
    // `then[i]`: renames that wait for rename i; `waits[i]`: how many i waits for.
    let mut then = vec![Vec::new(); n];
    let mut waits = vec![0usize; n];
    let mut before = |a: usize, b: usize| {
        if a != b {
            then[a].push(b);
            waits[b] += 1;
        }
    };
    for (i, r) in renames.iter().enumerate() {
        for p in parents(&r.from_key) {
            if let Some(&j) = sources.get(p) {
                before(i, j);
            }
        }
        let onto = std::iter::once(r.to_key.as_slice()).chain(parents(&r.to_key));
        for p in onto {
            if let Some(&j) = sources.get(p) {
                before(j, i);
            }
        }
        for (_, &j) in inside(&sources, &r.to_key) {
            before(j, i);
        }
    }
    let mut slots: Vec<Option<Rename>> = renames.into_iter().map(Some).collect();
    let mut ready: BTreeSet<usize> = (0..n).filter(|&i| waits[i] == 0).collect();
    let mut order = Vec::with_capacity(n);
    for _ in 0..n {
        let i = if let Some(i) = ready.pop_first() {
            order.extend(slots[i].take());
            i
        } else {
            // Only cycles are left: replace the first remaining rename.
            let Some(i) = slots.iter().position(Option::is_some) else {
                break;
            };
            if let Some(r) = slots[i].take() {
                removed.insert(r.from_key, r.from);
                changed.insert(r.to_key, r.to);
            }
            i
        };
        for &j in &then[i] {
            waits[j] -= 1;
            if waits[j] == 0 && slots[j].is_some() {
                ready.insert(j);
            }
        }
    }
    order
}

/// Case-insensitive comparison key of a path (see [`key`]).
type Key = Vec<u16>;

const SEP: u16 = b'\\' as u16;
const VERBATIM: [u16; 4] = [SEP, SEP, b'?' as u16, SEP];
const VERBATIM_UNC: [u16; 8] = [
    SEP,
    SEP,
    b'?' as u16,
    SEP,
    b'U' as u16,
    b'N' as u16,
    b'C' as u16,
    SEP,
];

/// A path's comparison key: UTF-16 with `/` as `\`, in simple upper case (as NTFS
/// compares names), without a `\\?\` prefix or a trailing separator.
fn key(p: &Path) -> Key {
    let mut k: Key = p
        .as_os_str()
        .encode_wide()
        .map(|u| if u == u16::from(b'/') { SEP } else { upper(u) })
        .collect();
    if k.starts_with(&VERBATIM_UNC) {
        // `\\?\UNC\server\share` → `\\server\share`
        k.drain(2..VERBATIM_UNC.len());
    } else if k.starts_with(&VERBATIM) {
        k.drain(..VERBATIM.len());
    }
    while k.len() > 1 && k.last() == Some(&SEP) && !is_drive_root(&k) {
        k.pop();
    }
    k
}

/// `C:\`
fn is_drive_root(k: &[u16]) -> bool {
    k.len() == 3 && k[1] == u16::from(b':')
}

/// Simple upper case of one UTF-16 unit; surrogates and characters whose upper case
/// is not a single unit stay as they are.
fn upper(u: u16) -> u16 {
    if u < 0x80 {
        return u16::from((u as u8).to_ascii_uppercase());
    }
    let Some(c) = char::from_u32(u32::from(u)) else {
        return u;
    };
    let mut up = c.to_uppercase();
    match (up.next(), up.next()) {
        (Some(x), None) => u16::try_from(u32::from(x)).unwrap_or(u),
        _ => u,
    }
}

/// `p` is `q` or lies inside it (on component boundaries).
fn within(p: &[u16], q: &[u16]) -> bool {
    p.starts_with(q)
        && (p.len() == q.len() || q.last() == Some(&SEP) || p.get(q.len()) == Some(&SEP))
}

/// Keys of the folders above `k`, nearest first.
fn parents(k: &[u16]) -> impl Iterator<Item = &[u16]> {
    (1..k.len()).rev().filter(|&i| k[i] == SEP).map(|i| &k[..i])
}

/// Entries of `map` strictly inside `k`.
fn inside<'a, V>(
    map: &'a BTreeMap<Key, V>,
    k: &[u16],
) -> std::collections::btree_map::Range<'a, Key, V> {
    let mut lo = k.to_vec();
    if lo.last() != Some(&SEP) {
        lo.push(SEP);
    }
    // Every key starting with `lo` sorts before `lo` with its separator raised by one.
    let mut hi = lo.clone();
    if let Some(last) = hi.last_mut() {
        *last += 1;
    }
    map.range::<[u16], _>((
        Bound::Included(lo.as_slice()),
        Bound::Excluded(hi.as_slice()),
    ))
}

fn keys_inside<V>(map: &BTreeMap<Key, V>, k: &[u16]) -> Vec<Key> {
    inside(map, k).map(|(k, _)| k.clone()).collect()
}

/// `k` or a folder above it is in `set`.
fn covered<V>(set: &BTreeMap<Key, V>, k: &[u16]) -> bool {
    set.contains_key(k) || parents(k).any(|p| set.contains_key(p))
}

/// The paths of `set` that do not lie inside another of its paths.
fn outermost(set: &BTreeMap<Key, PathBuf>) -> Vec<PathBuf> {
    set.iter()
        .filter(|(k, _)| !parents(k).any(|p| set.contains_key(p)))
        .map(|(_, p)| p.clone())
        .collect()
}

/// `p`, which lies inside `base`, moved into `new_base`.
fn rebase(p: &Path, base: &Path, new_base: &Path) -> PathBuf {
    let mut out = new_base.to_path_buf();
    out.extend(p.components().skip(base.components().count()));
    out
}

/// The change as far as the library cares: folders and audio files. A path whose
/// name does not tell is looked up while it exists. Removed paths are kept, since a
/// folder name may contain a dot.
fn relevant(c: Change) -> Option<Change> {
    match c {
        Change::Added(p) => (!is_other_file(&p)).then_some(Change::Added(p)),
        // A folder's write time changes with its entries, which are reported themselves.
        Change::Modified(p) => is_audio(&p).then_some(Change::Modified(p)),
        Change::Removed(p) => Some(Change::Removed(p)),
        Change::Renamed { from, to } => {
            if is_audio(&to) {
                Some(if is_audio(&from) {
                    Change::Renamed { from, to }
                } else {
                    // E.g. a tag editor's temporary file replacing the original.
                    Change::Added(to)
                })
            } else if is_other_file(&to) {
                is_audio(&from).then_some(Change::Removed(from))
            } else {
                // A folder, or a path that is gone again.
                Some(Change::Renamed { from, to })
            }
        }
        Change::Overflow => Some(Change::Overflow),
    }
}

/// An existing file that is not audio.
fn is_other_file(p: &Path) -> bool {
    !is_audio(p) && std::fs::metadata(p).is_ok_and(|m| m.is_file())
}

/// The roots to watch: absolute, without duplicates and without roots inside another
/// root (whose watcher reports their changes too).
fn watched_roots(roots: &[PathBuf]) -> Vec<PathBuf> {
    let all: Vec<(Key, PathBuf)> = roots
        .iter()
        .filter(|r| !r.as_os_str().is_empty())
        .map(|r| {
            let abs = std::path::absolute(r).unwrap_or_else(|_| r.clone());
            (key(&abs), abs)
        })
        .collect();
    let mut out: Vec<&(Key, PathBuf)> = Vec::new();
    for root in &all {
        let nested = all.iter().any(|(o, _)| *o != root.0 && within(&root.0, o));
        if !nested && !out.iter().any(|(o, _)| *o == root.0) {
            out.push(root);
        }
    }
    out.into_iter().map(|(_, p)| p.clone()).collect()
}

/// Watches the library's root folders and hands merged batches to a callback.
///
/// Every root gets a [`DirWatcher`], opened on a background thread (starting never
/// blocks on a slow or offline drive). A root that cannot be watched, or whose watch
/// ends (deleted, renamed, disconnected), is listed in [`Changes::rescan`] once and
/// retried every 30 s; once watching has resumed for 5 s it is listed once more, as
/// changes were missed. A root inside another root is not watched separately.
pub struct LibraryWatcher {
    roots: Vec<PathBuf>,
    tx: Option<Sender<Msg>>,
    thread: Option<JoinHandle<()>>,
    active: Arc<AtomicUsize>,
}

impl LibraryWatcher {
    /// Watches every root; calls `on_batch` (on a background thread, at background
    /// priority) with each merged batch, 2 s after the last change (README:
    /// "değişiklikler 2 sn birleştirilip artımlı taranır"). `on_batch` should hand the
    /// batch off quickly: dropping the watcher waits for a call in progress.
    pub fn start(roots: &[PathBuf], on_batch: Box<dyn FnMut(Changes) + Send>) -> LibraryWatcher {
        LibraryWatcher::start_with_delay(roots, DELAY_MS, on_batch)
    }

    /// [`start`](Self::start) with another quiet time.
    pub fn start_with_delay(
        roots: &[PathBuf],
        delay_ms: u64,
        on_batch: Box<dyn FnMut(Changes) + Send>,
    ) -> LibraryWatcher {
        LibraryWatcher::spawn(roots, delay_ms, RETRY_MS, on_batch)
    }

    fn spawn(
        roots: &[PathBuf],
        delay_ms: u64,
        retry_ms: u64,
        on_batch: Box<dyn FnMut(Changes) + Send>,
    ) -> LibraryWatcher {
        let active = Arc::new(AtomicUsize::new(0));
        let mut watcher = LibraryWatcher {
            roots: roots.to_vec(),
            tx: None,
            thread: None,
            active: Arc::clone(&active),
        };
        let watched = watched_roots(roots);
        if watched.is_empty() {
            return watcher;
        }
        let (tx, rx) = mpsc::channel();
        let manager = Manager {
            roots: watched
                .into_iter()
                .map(|path| Root {
                    path,
                    watcher: None,
                    opening: false,
                    failed: false,
                    retry_at: 0,
                    confirm_at: None,
                })
                .collect(),
            coalescer: Coalescer::new(delay_ms),
            tx: tx.clone(),
            rx,
            on_batch,
            retry_ms,
            active,
            clock: Instant::now(),
        };
        let spawned = std::thread::Builder::new()
            .name("lorem-library-watch".into())
            .spawn(move || manager.run());
        match spawned {
            Ok(thread) => {
                watcher.tx = Some(tx);
                watcher.thread = Some(thread);
            }
            Err(e) => crate::log_error!("library watch thread: {e}"),
        }
        watcher
    }

    /// The roots as given to [`start`](Self::start).
    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    /// How many roots are being watched right now (they open in the background; a root
    /// inside another root is not counted).
    pub fn active_roots(&self) -> usize {
        self.active.load(Ordering::Relaxed)
    }

    /// Releases the pending changes now instead of after the quiet time.
    pub fn flush(&self) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(Msg::Flush);
        }
    }
}

impl Drop for LibraryWatcher {
    /// Stops every watcher; changes still waiting for their quiet time are dropped
    /// (call [`flush`](Self::flush) first to deliver them).
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Msg::Stop);
        }
        if let Some(thread) = self.thread.take() {
            // `on_batch` dropping its own watcher must not wait for itself.
            if thread.thread().id() != std::thread::current().id() {
                let _ = thread.join();
            }
        }
    }
}

/// Messages to the coalescing thread.
enum Msg {
    /// Changes of root `.0`, already narrowed by [`relevant`].
    Changes(usize, Vec<Change>),
    /// An attempt to watch root `.0` finished.
    Opened(usize, SysResult<DirWatcher>),
    Flush,
    Stop,
}

/// One watched root.
struct Root {
    path: PathBuf,
    watcher: Option<DirWatcher>,
    /// An attempt to open it runs in the background.
    opening: bool,
    /// Lost (already sent for rescan) and not reliably watched since; what it reports
    /// meanwhile is ignored, as resuming rescans it.
    failed: bool,
    /// When to try again while `failed` and not watched.
    retry_at: u64,
    /// Watched again after failing: resumed if the watch still runs at this time (a
    /// share without change notifications accepts the request and fails it shortly).
    confirm_at: Option<u64>,
}

impl Root {
    /// The root is not watched any more; true the first time (send it for rescan).
    fn lose(&mut self, now: u64, retry_ms: u64) -> bool {
        self.watcher = None;
        self.confirm_at = None;
        self.retry_at = now.saturating_add(retry_ms);
        !std::mem::replace(&mut self.failed, true)
    }
}

/// The coalescing thread: owns the watchers, merges their changes, retries roots.
struct Manager {
    roots: Vec<Root>,
    coalescer: Coalescer,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    on_batch: Box<dyn FnMut(Changes) + Send>,
    retry_ms: u64,
    active: Arc<AtomicUsize>,
    clock: Instant,
}

impl Manager {
    fn now(&self) -> u64 {
        u64::try_from(self.clock.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn run(mut self) {
        crate::sys::process::enter_background_mode();
        for i in 0..self.roots.len() {
            self.open(i);
        }
        loop {
            let msg = match self.next_wake() {
                Some(at) => {
                    let wait = Duration::from_millis(at.saturating_sub(self.now()));
                    self.rx.recv_timeout(wait)
                }
                None => self.rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            };
            match msg {
                Ok(Msg::Changes(i, changes)) => self.changes(i, changes),
                Ok(Msg::Opened(i, result)) => self.opened(i, result),
                Ok(Msg::Flush) => {
                    if let Some(batch) = self.coalescer.take_ready(u64::MAX) {
                        (self.on_batch)(batch);
                    }
                }
                Ok(Msg::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
            }
            self.maintain();
            if let Some(batch) = self.coalescer.take_ready(self.now()) {
                (self.on_batch)(batch);
            }
        }
        // Stop every watcher (each joins its thread) before this thread ends.
        for root in &mut self.roots {
            root.watcher = None;
        }
        self.active.store(0, Ordering::Relaxed);
    }

    /// The next time something is due: the pending batch, a retry or a confirmation.
    fn next_wake(&self) -> Option<u64> {
        let roots = self.roots.iter().filter_map(|r| {
            let retry = r.failed && !r.opening && r.watcher.is_none();
            r.confirm_at.or(retry.then_some(r.retry_at))
        });
        roots.chain(self.coalescer.deadline()).min()
    }

    fn changes(&mut self, i: usize, changes: Vec<Change>) {
        let (now, retry_ms) = (self.now(), self.retry_ms);
        let Some(root) = self.roots.get_mut(i) else {
            return;
        };
        // An overflow from a watch that has ended: the folder is gone or the drive offline.
        let ended = changes.contains(&Change::Overflow)
            && root.watcher.as_ref().is_some_and(|w| !w.is_alive());
        if !root.failed {
            for c in changes {
                self.coalescer.push(&root.path, c, now);
            }
        }
        if ended {
            // The overflow just pushed (if it was not lost already) asks for the rescan.
            root.lose(now, retry_ms);
            self.update_active();
        }
    }

    fn opened(&mut self, i: usize, result: SysResult<DirWatcher>) {
        let (now, retry_ms) = (self.now(), self.retry_ms);
        // Never longer than the retry interval (tests use short ones).
        let confirm_ms = retry_ms.min(CONFIRM_MS);
        let Some(root) = self.roots.get_mut(i) else {
            return;
        };
        root.opening = false;
        match result {
            Ok(w) if w.is_alive() => {
                root.watcher = Some(w);
                if root.failed {
                    root.confirm_at = Some(now.saturating_add(confirm_ms));
                }
            }
            result => {
                // Reported once; attempts that fail later stay quiet.
                if root.lose(now, retry_ms) {
                    let why = result
                        .err()
                        .map_or_else(|| "the watch ended at once".into(), |e| e.to_string());
                    crate::log_warn!("cannot watch {}: {why}", root.path.display());
                    self.coalescer.push(&root.path, Change::Overflow, now);
                }
            }
        }
        self.update_active();
    }

    /// Resumes roots whose watch kept running and tries failed roots again.
    fn maintain(&mut self) {
        let (now, retry_ms) = (self.now(), self.retry_ms);
        for i in 0..self.roots.len() {
            let root = &mut self.roots[i];
            if root.confirm_at.is_some_and(|t| now >= t) {
                root.confirm_at = None;
                if root.watcher.as_ref().is_some_and(DirWatcher::is_alive) {
                    // Changes made while it was not watched were missed.
                    root.failed = false;
                    self.coalescer.push(&root.path, Change::Overflow, now);
                } else {
                    root.lose(now, retry_ms);
                }
            }
            if root.failed && !root.opening && root.watcher.is_none() && now >= root.retry_at {
                self.open(i);
            }
        }
        self.update_active();
    }

    /// Opens root `i` on a short-lived thread: opening an offline network share can
    /// block for many seconds, which must delay neither batches nor stopping.
    fn open(&mut self, i: usize) {
        let Some(path) = self.roots.get(i).map(|r| r.path.clone()) else {
            return;
        };
        let tx = self.tx.clone();
        let spawned = std::thread::Builder::new()
            .name("lorem-watch-open".into())
            .spawn(move || {
                let events = tx.clone();
                let result = DirWatcher::start(
                    &path,
                    Box::new(move |changes: Vec<Change>| {
                        let changes: Vec<Change> =
                            changes.into_iter().filter_map(relevant).collect();
                        if !changes.is_empty() {
                            let _ = events.send(Msg::Changes(i, changes));
                        }
                    }),
                );
                // Without a coalescing thread the watcher is dropped (stopped) right here.
                let _ = tx.send(Msg::Opened(i, result));
            });
        match spawned {
            Ok(_) => self.roots[i].opening = true,
            Err(e) => self.opened(i, Err(SysError::msg(format!("folder watch thread: {e}")))),
        }
    }

    fn update_active(&self) {
        let n = self.roots.iter().filter(|r| r.watcher.is_some()).count();
        self.active.store(n, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = r"C:\Music";

    fn p(rel: &str) -> PathBuf {
        Path::new(ROOT).join(rel)
    }

    fn added(rel: &str) -> Change {
        Change::Added(p(rel))
    }

    fn removed(rel: &str) -> Change {
        Change::Removed(p(rel))
    }

    fn modified(rel: &str) -> Change {
        Change::Modified(p(rel))
    }

    fn renamed(from: &str, to: &str) -> Change {
        Change::Renamed {
            from: p(from),
            to: p(to),
        }
    }

    /// Pushes `changes` a millisecond apart and takes the batch.
    fn merge(changes: Vec<Change>) -> Changes {
        let mut c = Coalescer::new(10);
        for (t, change) in changes.into_iter().enumerate() {
            c.push(Path::new(ROOT), change, t as u64);
        }
        c.take_ready(u64::MAX).unwrap_or_default()
    }

    fn paths(rels: &[&str]) -> Vec<PathBuf> {
        rels.iter().map(|r| p(r)).collect()
    }

    fn pairs(rels: &[(&str, &str)]) -> Vec<(PathBuf, PathBuf)> {
        rels.iter().map(|(a, b)| (p(a), p(b))).collect()
    }

    #[test]
    fn batch_waits_for_quiet_time_after_the_last_change() {
        let mut c = Coalescer::new(2000);
        assert_eq!(c.deadline(), None);
        assert_eq!(c.take_ready(10_000), None);
        c.push(Path::new(ROOT), added("a.flac"), 1000);
        c.push(Path::new(ROOT), added("b.flac"), 2500);
        assert_eq!(c.deadline(), Some(4500));
        assert_eq!(c.take_ready(4000), None, "2 s after the first change only");
        let batch = c.take_ready(4500).expect("batch");
        assert_eq!(batch.changed, paths(&["a.flac", "b.flac"]));
        assert_eq!(c.deadline(), None);
        assert_eq!(c.take_ready(u64::MAX), None, "taken once");
    }

    #[test]
    fn duplicates_collapse() {
        let b = merge(vec![
            added("a.flac"),
            modified("a.flac"),
            added("a.flac"),
            modified("a.flac"),
            modified("b.flac"),
            modified("b.flac"),
            removed("c.flac"),
            removed("c.flac"),
        ]);
        assert_eq!(b.changed, paths(&["a.flac", "b.flac"]));
        assert_eq!(b.removed, paths(&["c.flac"]));
        assert!(b.renamed.is_empty() && b.rescan.is_empty());
    }

    #[test]
    fn added_then_removed_is_nothing() {
        let mut c = Coalescer::new(10);
        c.push(Path::new(ROOT), added("a.flac"), 0);
        c.push(Path::new(ROOT), modified("a.flac"), 1);
        c.push(Path::new(ROOT), removed("a.flac"), 2);
        assert_eq!(c.take_ready(u64::MAX), None);
        assert_eq!(c.deadline(), None, "state is reset");
    }

    #[test]
    fn removed_then_added_is_changed() {
        let b = merge(vec![removed("a.flac"), added("a.flac")]);
        assert_eq!(b.changed, paths(&["a.flac"]));
        assert!(b.removed.is_empty());
        // Removed again afterwards: removed.
        let b = merge(vec![removed("a.flac"), added("a.flac"), removed("a.flac")]);
        assert_eq!(b, merge(vec![removed("a.flac")]));
    }

    #[test]
    fn modified_after_added_is_changed() {
        let b = merge(vec![added("a.flac"), modified("a.flac")]);
        assert_eq!(
            b,
            Changes {
                changed: paths(&["a.flac"]),
                ..Changes::default()
            }
        );
        // A modified file that is then removed existed before: removed.
        let b = merge(vec![modified("a.flac"), removed("a.flac")]);
        assert_eq!(b.removed, paths(&["a.flac"]));
        assert!(b.changed.is_empty());
    }

    #[test]
    fn rename_chains_collapse() {
        let b = merge(vec![
            renamed("a.flac", "b.flac"),
            renamed("b.flac", "c.flac"),
        ]);
        assert_eq!(b.renamed, pairs(&[("a.flac", "c.flac")]));
        assert!(b.changed.is_empty() && b.removed.is_empty());
        // Renamed back: nothing.
        let mut c = Coalescer::new(10);
        c.push(Path::new(ROOT), renamed("a.flac", "b.flac"), 0);
        c.push(Path::new(ROOT), renamed("b.flac", "a.flac"), 1);
        assert_eq!(c.take_ready(u64::MAX), None);
        // A case-only rename is a rename.
        let b = merge(vec![renamed("song.flac", "Song.flac")]);
        assert_eq!(b.renamed, pairs(&[("song.flac", "Song.flac")]));
    }

    #[test]
    fn rename_then_modify_is_rename_and_changed() {
        let b = merge(vec![renamed("a.flac", "b.flac"), modified("b.flac")]);
        assert_eq!(b.renamed, pairs(&[("a.flac", "b.flac")]));
        assert_eq!(b.changed, paths(&["b.flac"]));
        // Modified first, then renamed: the same.
        let b = merge(vec![modified("a.flac"), renamed("a.flac", "b.flac")]);
        assert_eq!(b.renamed, pairs(&[("a.flac", "b.flac")]));
        assert_eq!(b.changed, paths(&["b.flac"]));
    }

    #[test]
    fn added_then_renamed_is_changed_under_the_new_name() {
        let b = merge(vec![added("a.flac"), renamed("a.flac", "b.flac")]);
        assert_eq!(
            b,
            Changes {
                changed: paths(&["b.flac"]),
                ..Changes::default()
            }
        );
    }

    #[test]
    fn changes_under_a_removed_folder_are_dropped() {
        let b = merge(vec![
            modified(r"Album\1.flac"),
            added(r"Album\2.flac"),
            renamed(r"Album\3.flac", r"Album\4.flac"),
            removed(r"Album\5.flac"),
            removed("Album"),
            added("other.flac"),
        ]);
        assert_eq!(b.removed, paths(&["Album"]));
        assert_eq!(b.changed, paths(&["other.flac"]));
        assert!(b.renamed.is_empty());
        // A file moved into the folder before it was removed is gone from its old place.
        let b = merge(vec![renamed("x.flac", r"Album\x.flac"), removed("Album")]);
        assert_eq!(b.removed, paths(&["Album", "x.flac"]));
        assert!(b.renamed.is_empty());
    }

    #[test]
    fn overflow_rescans_the_root_only() {
        let other = Path::new(r"D:\Other");
        let mut c = Coalescer::new(10);
        c.push(Path::new(ROOT), added("a.flac"), 0);
        c.push(other, Change::Added(other.join("x.flac")), 1);
        c.push(Path::new(ROOT), Change::Overflow, 2);
        c.push(Path::new(ROOT), removed("b.flac"), 3);
        c.push(Path::new(ROOT), Change::Overflow, 4);
        let b = c.take_ready(u64::MAX).expect("batch");
        assert_eq!(b.rescan, vec![PathBuf::from(ROOT)]);
        assert_eq!(b.changed, vec![other.join("x.flac")]);
        assert!(b.removed.is_empty() && b.renamed.is_empty());
    }

    #[test]
    fn paths_compare_case_insensitively_on_whole_components() {
        let b = merge(vec![
            Change::Added(PathBuf::from(r"C:\Music\Ärger\Ölçek.FLAC")),
            Change::Removed(PathBuf::from(r"c:\music\ärger\ölçek.flac")),
        ]);
        assert!(b.is_empty(), "{b:?}");
        // `Al` is not a folder above `Album`.
        let b = merge(vec![added(r"Album\a.flac"), removed("Al")]);
        assert_eq!(b.changed, paths(&[r"Album\a.flac"]));
        assert_eq!(b.removed, paths(&["Al"]));
        // Verbatim prefix, forward slashes and a trailing separator name the same root.
        let mut c = Coalescer::new(10);
        c.push(Path::new(ROOT), added("a.flac"), 0);
        c.push(Path::new(r"\\?\C:\MUSIC\"), Change::Overflow, 1);
        c.push(
            Path::new(ROOT),
            Change::Added(PathBuf::from("C:/music/b.flac")),
            2,
        );
        let b = c.take_ready(u64::MAX).expect("batch");
        assert!(b.changed.is_empty(), "{b:?}");
        assert_eq!(b.rescan.len(), 1);
    }

    #[test]
    fn folder_renames_carry_their_contents() {
        // Inside a renamed folder: modifications use the new name, removals the old one.
        let b = merge(vec![
            renamed("A", "B"),
            modified(r"B\x.flac"),
            removed(r"B\y.flac"),
        ]);
        assert_eq!(b.renamed, pairs(&[("A", "B")]));
        assert_eq!(b.changed, paths(&[r"B\x.flac"]));
        assert_eq!(b.removed, paths(&[r"A\y.flac"]));
        // A file renamed inside a folder that is renamed later goes first.
        let b = merge(vec![renamed(r"A\x.flac", r"A\z.flac"), renamed("A", "B")]);
        assert_eq!(b.renamed, pairs(&[(r"A\x.flac", r"B\z.flac"), ("A", "B")]));
        // The other way round gives the same.
        let b = merge(vec![renamed("A", "B"), renamed(r"B\x.flac", r"B\z.flac")]);
        assert_eq!(b.renamed, pairs(&[(r"A\x.flac", r"B\z.flac"), ("A", "B")]));
    }

    #[test]
    fn new_folders_are_scanned_as_a_whole() {
        let b = merge(vec![
            added("New"),
            added(r"New\a.flac"),
            modified(r"New\a.flac"),
            renamed(r"New\a.flac", r"New\b.flac"),
            renamed("x.flac", r"New\x.flac"),
            renamed("New", "Album"),
        ]);
        assert_eq!(b.changed, paths(&["Album"]));
        // A file moved in keeps its record.
        assert_eq!(b.renamed, pairs(&[("x.flac", r"Album\x.flac")]));
        assert!(b.removed.is_empty());
    }

    #[test]
    fn replacing_a_file_keeps_it_consistent() {
        // Temporary file renamed over a removed original: the original, modified.
        let b = merge(vec![
            added("a.tmp.flac"),
            modified("a.tmp.flac"),
            removed("a.flac"),
            renamed("a.tmp.flac", "a.flac"),
        ]);
        assert_eq!(
            b,
            Changes {
                changed: paths(&["a.flac"]),
                ..Changes::default()
            }
        );
        // An existing file renamed over a removed one: remove first, then rename.
        let b = merge(vec![removed("b.flac"), renamed("a.flac", "b.flac")]);
        assert_eq!(b.removed, paths(&["b.flac"]));
        assert_eq!(b.renamed, pairs(&[("a.flac", "b.flac")]));
        // Over a tracked file without a removal: that file is replaced.
        let b = merge(vec![modified("b.flac"), renamed("a.flac", "b.flac")]);
        assert_eq!(b.removed, paths(&["b.flac"]));
        assert_eq!(b.renamed, pairs(&[("a.flac", "b.flac")]));
    }

    #[test]
    fn renames_are_ordered_to_vacate_targets_and_cycles_are_broken() {
        // `b` moves away before `a` takes its name.
        let b = merge(vec![
            renamed("b.flac", "c.flac"),
            renamed("a.flac", "b.flac"),
        ]);
        assert_eq!(
            b.renamed,
            pairs(&[("b.flac", "c.flac"), ("a.flac", "b.flac")])
        );
        // A swap through a temporary name cannot be applied one by one.
        let b = merge(vec![
            renamed("a.flac", "t.flac"),
            renamed("b.flac", "a.flac"),
            renamed("t.flac", "b.flac"),
        ]);
        assert_eq!(b.removed, paths(&["b.flac"]));
        assert_eq!(b.renamed, pairs(&[("a.flac", "b.flac")]));
        assert_eq!(b.changed, paths(&["a.flac"]));
    }

    #[test]
    fn a_rename_whose_source_is_removed_becomes_a_scan() {
        // `B\y` moved into `A`, `B` deleted, `A` renamed to `B`: the removal of `B` runs
        // first and takes `B\y`'s record with it, so its new place is scanned.
        let b = merge(vec![
            renamed(r"B\y.flac", r"A\y.flac"),
            removed("B"),
            renamed("A", "B"),
        ]);
        assert_eq!(b.removed, paths(&["B"]));
        assert_eq!(b.renamed, pairs(&[("A", "B")]));
        assert_eq!(b.changed, paths(&[r"B\y.flac"]));
    }

    #[test]
    fn nested_and_duplicate_roots_are_watched_once() {
        let roots = [
            PathBuf::from(r"C:\Music"),
            PathBuf::from(r"C:\Music\Jazz"),
            PathBuf::from(r"c:\music\"),
            PathBuf::from(r"C:\Musical"),
            PathBuf::new(),
        ];
        assert_eq!(
            watched_roots(&roots),
            [PathBuf::from(r"C:\Music"), PathBuf::from(r"C:\Musical")]
        );
    }

    #[test]
    fn keys_fold_case_prefixes_and_separators() {
        assert_eq!(key(Path::new(r"\\?\C:\Müzik\")), key(Path::new("c:/MÜZIK")));
        assert_eq!(
            key(Path::new(r"\\?\UNC\server\share\a")),
            key(Path::new(r"\\SERVER\share\A"))
        );
        assert_eq!(
            key(Path::new(r"C:\")).len(),
            3,
            "a drive root keeps its separator"
        );
        assert!(within(&key(Path::new(r"C:\a\b")), &key(Path::new(r"C:\"))));
        assert!(!within(&key(Path::new(r"C:\ab")), &key(Path::new(r"C:\a"))));
    }

    /// A folder under %TEMP%, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> TempDir {
            let dir =
                std::env::temp_dir().join(format!("lorem-libwatch-{tag}-{}", std::process::id()));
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

    fn wait_until(cond: impl Fn() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !cond() {
            if Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        true
    }

    /// The next batch for which `want` holds, skipping others (at most 5 s).
    fn recv_where(rx: &Receiver<Changes>, want: impl Fn(&Changes) -> bool) -> Changes {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let batch = rx.recv_timeout(left).expect("batch");
            if want(&batch) {
                return batch;
            }
        }
    }

    /// No batch asks for a rescan within `ms`.
    fn no_rescan_within(rx: &Receiver<Changes>, ms: u64) -> bool {
        let deadline = Instant::now() + Duration::from_millis(ms);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match rx.recv_timeout(left) {
                Ok(batch) if !batch.rescan.is_empty() => return false,
                Ok(_) => {}
                Err(_) => return true,
            }
        }
    }

    fn has_rescan(b: &Changes) -> bool {
        !b.rescan.is_empty()
    }

    #[test]
    fn relevant_keeps_folders_and_audio_files() {
        let dir = TempDir::new("relevant");
        let d = &dir.0;
        let (folder, text, song) = (d.join("Album"), d.join("notes.txt"), d.join("a.flac"));
        std::fs::create_dir(&folder).expect("mkdir");
        std::fs::write(&text, b"x").expect("write");
        assert_eq!(
            relevant(Change::Added(folder.clone())),
            Some(Change::Added(folder.clone()))
        );
        assert_eq!(relevant(Change::Added(text.clone())), None);
        assert_eq!(
            relevant(Change::Added(song.clone())),
            Some(Change::Added(song.clone()))
        );
        // Gone already: kept, its kind is unknown.
        let gone = d.join("gone");
        assert_eq!(
            relevant(Change::Added(gone.clone())),
            Some(Change::Added(gone.clone()))
        );
        assert_eq!(relevant(Change::Modified(folder.clone())), None);
        assert_eq!(relevant(Change::Modified(text.clone())), None);
        assert_eq!(
            relevant(Change::Removed(text.clone())),
            Some(Change::Removed(text.clone()))
        );
        let tmp_to_song = Change::Renamed {
            from: d.join("a.tmp"),
            to: song.clone(),
        };
        assert_eq!(relevant(tmp_to_song), Some(Change::Added(song.clone())));
        let song_to_text = Change::Renamed {
            from: song.clone(),
            to: text.clone(),
        };
        assert_eq!(relevant(song_to_text), Some(Change::Removed(song.clone())));
        let folder_rename = Change::Renamed {
            from: d.join("Old"),
            to: folder.clone(),
        };
        assert_eq!(relevant(folder_rename.clone()), Some(folder_rename));
        let text_rename = Change::Renamed {
            from: d.join("old.txt"),
            to: text,
        };
        assert_eq!(relevant(text_rename), None);
    }

    #[test]
    fn quick_changes_arrive_as_one_merged_batch() {
        let dir = TempDir::new("batch");
        let root = dir.0.clone();
        let (tx, rx) = mpsc::channel();
        let w = LibraryWatcher::start_with_delay(
            std::slice::from_ref(&root),
            500,
            Box::new(move |batch| {
                let _ = tx.send(batch);
            }),
        );
        assert_eq!(w.roots(), std::slice::from_ref(&root));
        assert!(wait_until(|| w.active_roots() == 1));
        std::fs::write(root.join("a.flac"), b"a").expect("write");
        std::fs::write(root.join("b.mp3"), b"b").expect("write");
        std::fs::write(root.join("notes.txt"), b"n").expect("write");
        std::fs::create_dir(root.join("Album")).expect("mkdir");
        std::fs::write(root.join("Album").join("c.ogg"), b"c").expect("write");
        std::fs::rename(root.join("a.flac"), root.join("d.flac")).expect("rename");
        let batch = rx.recv_timeout(Duration::from_secs(5)).expect("batch");
        let want: Vec<PathBuf> = ["Album", "b.mp3", "d.flac"]
            .iter()
            .map(|n| root.join(n))
            .collect();
        assert_eq!(batch.changed, want, "{batch:?}");
        assert!(batch.removed.is_empty() && batch.renamed.is_empty() && batch.rescan.is_empty());
        assert!(
            rx.recv_timeout(Duration::from_millis(800)).is_err(),
            "one batch"
        );
        let t = Instant::now();
        drop(w);
        assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
    }

    #[test]
    fn failing_root_is_rescanned_once_when_lost_and_once_when_back() {
        let dir = TempDir::new("retry");
        let root = dir.0.join("Music");
        let (tx, rx) = mpsc::channel();
        let w = LibraryWatcher::spawn(
            std::slice::from_ref(&root),
            50,
            100,
            Box::new(move |batch| {
                let _ = tx.send(batch);
            }),
        );
        let rescan = Changes {
            rescan: vec![root.clone()],
            ..Changes::default()
        };
        let first = rx.recv_timeout(Duration::from_secs(5)).expect("failure");
        assert_eq!(first, rescan);
        // Several failed retries later: still no new rescan.
        assert!(no_rescan_within(&rx, 700), "failed retries stay quiet");
        assert_eq!(w.active_roots(), 0);
        std::fs::create_dir(&root).expect("mkdir");
        let back = recv_where(&rx, has_rescan);
        assert_eq!(back, rescan);
        assert!(wait_until(|| w.active_roots() == 1));
        std::fs::write(root.join("x.flac"), b"x").expect("write");
        let next = recv_where(&rx, |b| !b.changed.is_empty());
        assert_eq!(next.changed, [root.join("x.flac")]);
        // The root goes away while watched: lost once, back once.
        std::fs::remove_dir_all(&root).expect("remove root");
        let lost = recv_where(&rx, has_rescan);
        assert_eq!(lost, rescan, "nothing under a rescanned root is listed");
        assert_eq!(w.active_roots(), 0);
        assert!(no_rescan_within(&rx, 700), "failed retries stay quiet");
        std::fs::create_dir(&root).expect("mkdir");
        let back = recv_where(&rx, has_rescan);
        assert_eq!(back, rescan);
        drop(w);
    }

    #[test]
    fn flush_delivers_pending_changes_at_once() {
        let dir = TempDir::new("flush");
        let root = dir.0.clone();
        let (tx, rx) = mpsc::channel();
        let w = LibraryWatcher::start(
            std::slice::from_ref(&root),
            Box::new(move |batch| {
                let _ = tx.send(batch);
            }),
        );
        assert!(wait_until(|| w.active_roots() == 1));
        std::fs::write(root.join("a.flac"), b"a").expect("write");
        let written = Instant::now();
        // Flush until the change has reached the coalescer; well before the 2 s quiet
        // time, so the batch can only come from a flush.
        let batch = loop {
            w.flush();
            if let Ok(batch) = rx.recv_timeout(Duration::from_millis(50)) {
                break batch;
            }
            assert!(
                written.elapsed() < Duration::from_millis(1500),
                "not flushed"
            );
        };
        assert!(written.elapsed() < Duration::from_millis(DELAY_MS));
        assert_eq!(batch.changed, [root.join("a.flac")]);
    }

    #[test]
    fn no_roots_means_no_threads() {
        let w = LibraryWatcher::start(&[], Box::new(|_| {}));
        assert!(w.roots().is_empty());
        assert_eq!(w.active_roots(), 0);
        w.flush();
    }
}

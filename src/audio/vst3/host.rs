//! The VST3 host thread (`lorem-vst3`, Faz 38).
//!
//! It is the plugins' "UI thread" in the SDK's sense: it loads modules, makes
//! components and controllers, connects them, negotiates buses, calls
//! `setupProcessing` / `setActive`, reads and writes states and parameters and
//! owns the editor windows (it pumps window messages while it waits). The decode
//! thread only calls `setProcessing` and `process` on the instances it leases.
//!
//! The application talks to it through [`Host`] (commands are queued) and hears
//! back through the [`HostEvent`] callback. A plugin is loaded lazily: when the
//! decode thread wants an instance of it, or its editor or parameters are asked
//! for; never at startup.
//!
//! Instance lifecycle (per plugin, at most [`MAX_INSTANCES`]): created and
//! initialised (the first one also makes and connects the controller and gets
//! the saved state), then prepared for a format (buses, `setupProcessing`,
//! `setActive(true)`) and offered to the slot; an idle instance is prepared again
//! for another format (a new sample rate) before a new one is made; extra idle
//! instances are closed after a while. A plugin taken out of the chain is closed
//! once the decode thread has given its instances back.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::scan::{self, CacheModule, Found, Loader, ScanReport};
use super::slot::{Bypass, Engine, Fmt, Map, ParamTable, Slot, Status};
use super::store::{self, class_key, module_key, BlackEntry, SavedState, Stage, Store};
use super::{PluginInfo, MAX_BLOCK, MAX_INSTANCES};
use crate::geom::Color;
use crate::sys::sync::Event;
use crate::sys::vst3::{
    self, result_name, speaker, Component, ConnectionPoint, Controller, EditorWindow, Handler,
    HandlerSink, Module, Param, ProcessBlock, ProcessSetup, Processor, Tuid, DIR_INPUT, DIR_OUTPUT,
    IID_ICOMPONENT, IID_IEDIT_CONTROLLER, MEDIA_AUDIO, MODE_REALTIME, PARAM_HIDDEN,
    PARAM_PROGRAM_CHANGE, PARAM_READ_ONLY, RESTART_IO_CHANGED, RESTART_LATENCY_CHANGED,
    RESTART_PARAM_TITLES_CHANGED, RESTART_PARAM_VALUES_CHANGED, RESTART_RELOAD_COMPONENT,
    SAMPLE_32,
};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How often the thread looks at its plugins when nothing wakes it.
const TICK: Duration = Duration::from_millis(100);
/// A plugin's state is saved this long after its last edit.
const SAVE_AFTER: Duration = Duration::from_secs(2);
/// Wants the decode thread stopped renewing are forgotten after this.
const WANT_STALE: Duration = Duration::from_secs(5);
/// Idle instances beyond the first are closed after this.
const IDLE_CLOSE: Duration = Duration::from_secs(30);
/// Shutdown waits this long for leased instances to come back.
const RETURN_WAIT: Duration = Duration::from_secs(2);

/// One row of the generic parameter window.
#[derive(Clone, Debug, PartialEq)]
pub struct ParamRow {
    pub id: u32,
    pub title: String,
    pub units: String,
    /// Normalized 0…1.
    pub value: f64,
    /// The plugin's text for the value.
    pub text: String,
    /// 0: continuous; n: n + 1 steps.
    pub steps: i32,
    pub read_only: bool,
}

/// What the host tells the application (from its thread).
#[derive(Clone, Debug, PartialEq)]
pub enum HostEvent {
    /// The plugin list or the blacklist changed ([`Host::catalog`]).
    Catalog,
    /// A plugin's status changed (DSP Manager rows, latency).
    Status(Tuid),
    /// A plugin failed to set up or process: out of the chain for this session.
    Failed {
        id: Tuid,
        name: String,
        reason: String,
    },
    /// The plugin has no editor: show the generic parameter window.
    NoEditor {
        id: Tuid,
        name: String,
        params: Vec<ParamRow>,
    },
    /// The parameters for the generic window.
    Params { id: Tuid, params: Vec<ParamRow> },
    /// A parameter changed (in the plugin's editor, or set by the host).
    ParamChanged {
        id: Tuid,
        param: u32,
        value: f64,
        text: String,
    },
    /// The editor window was closed.
    EditorClosed(Tuid),
    /// A scan finished.
    Scanned(ScanReport),
}

/// What the scans found, and the blacklist.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Catalog {
    /// The effects that can be added (not blacklisted), by name.
    pub plugins: Vec<PluginInfo>,
    /// Every effect the cache knows (blacklisted ones too, for names).
    pub known: Vec<PluginInfo>,
    pub blacklist: Vec<BlackEntry>,
    pub scanning: bool,
    /// The last scan's counts (this session).
    pub last_scan: Option<ScanReport>,
    /// Modules the cache could not read: (path, why).
    pub problems: Vec<(String, String)>,
    /// The plugins blacklisted at this start (a crash of the last run): their
    /// names, for one status message.
    pub fresh: Vec<String>,
}

impl Catalog {
    fn build(cache: &[CacheModule], blacklist: Vec<BlackEntry>) -> Catalog {
        let blocked = |id: &Tuid, path: &Path| {
            blacklist
                .iter()
                .any(|b| b.key == class_key(id) || b.key == module_key(path))
        };
        Catalog {
            plugins: scan::effects(cache, blocked),
            known: scan::effects(cache, |_, _| false),
            problems: cache
                .iter()
                .filter_map(|m| m.error.clone().map(|e| (m.path.clone(), e)))
                .collect(),
            blacklist,
            scanning: false,
            last_scan: None,
            fresh: Vec::new(),
        }
    }

    /// The status a plugin not loaded yet has.
    pub fn status_of(&self, id: &Tuid) -> Status {
        let known = self.known.iter().find(|p| p.id == *id);
        let blocked = self
            .blacklist
            .iter()
            .any(|b| b.key == class_key(id) || known.is_some_and(|p| b.key == module_key(&p.path)));
        if blocked {
            Status::Blocked
        } else if known.is_some() {
            Status::Idle
        } else {
            Status::Missing
        }
    }

    /// The plugin's name and vendor, if known.
    pub fn name_of(&self, id: &Tuid) -> Option<(String, String)> {
        if let Some(p) = self.known.iter().find(|p| p.id == *id) {
            return Some((p.name.clone(), p.vendor.clone()));
        }
        let key = class_key(id);
        self.blacklist
            .iter()
            .find(|b| b.key == key)
            .map(|b| (b.name.clone(), String::new()))
    }
}

/// How to show an editor.
#[derive(Clone, Debug, PartialEq)]
pub struct EditorRequest {
    /// The owner window (the main window's handle).
    pub owner: isize,
    pub title: String,
    pub dark: bool,
    pub caption: Option<Color>,
    /// The owner's DPI / 96.
    pub scale: f32,
}

enum Cmd {
    Scan(Vec<PathBuf>),
    Keep(Vec<Tuid>),
    SetParam { id: Tuid, param: u32, value: f64 },
    OpenEditor(Tuid, EditorRequest),
    CloseEditor(Tuid),
    CloseEditors,
    Params(Tuid),
    CloseParams(Tuid),
    Unblock(String),
    Theme(bool, Option<Color>),
    SaveStates,
}

struct Shared {
    cmds: Mutex<VecDeque<Cmd>>,
    wake: Arc<Event>,
    slots: Mutex<HashMap<Tuid, Arc<Slot>>>,
    catalog: Mutex<Catalog>,
    quit: AtomicBool,
}

/// The application's handle on the host thread.
pub struct Host {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

type Events = Box<dyn Fn(HostEvent) + Send>;

impl Host {
    /// Starts the host keeping its files in `dir` (`<data>\vst3`). The blacklist
    /// takes the markers a crashed run left, and the plugin list comes from the
    /// cache: nothing is loaded here.
    pub fn start(dir: PathBuf, loader: Arc<dyn Loader>, events: Events) -> Option<Host> {
        let store = Store::new(dir);
        let mut blacklist = store.blacklist();
        let left = store.take_leftover_markers();
        if store::add_markers(
            &mut blacklist,
            &left,
            crate::sys::time::unix_now().max(0) as u64,
        ) {
            for m in &left {
                crate::log_error!(
                    "vst3: {} ({}) crashed while it was {}ing: blacklisted",
                    m.name,
                    m.path,
                    m.stage
                );
            }
            store.save_blacklist(&blacklist);
        }
        let cache = scan::load_cache(&store.cache_file());
        let mut catalog = Catalog::build(&cache, blacklist);
        catalog.fresh = left.iter().map(|m| m.name.clone()).collect();
        let wake = match Event::new() {
            Ok(e) => Arc::new(e),
            Err(e) => {
                crate::log_error!("vst3: event: {e}");
                return None;
            }
        };
        let shared = Arc::new(Shared {
            cmds: Mutex::new(VecDeque::new()),
            wake,
            slots: Mutex::new(HashMap::new()),
            catalog: Mutex::new(catalog),
            quit: AtomicBool::new(false),
        });
        let sh = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("lorem-vst3".into())
            .spawn(move || {
                let _com = crate::sys::com::ComGuard::sta();
                HostThread::new(sh, store, cache, loader, events).run();
            });
        match thread {
            Ok(t) => Some(Host {
                shared,
                thread: Some(t),
            }),
            Err(e) => {
                crate::log_error!("vst3: thread: {e}");
                None
            }
        }
    }

    fn send(&self, c: Cmd) {
        lock(&self.shared.cmds).push_back(c);
        self.shared.wake.set();
    }

    /// What the scans found (a copy).
    pub fn catalog(&self) -> Catalog {
        lock(&self.shared.catalog).clone()
    }

    /// The slot of plugin `id` (made on first use; nothing is loaded).
    pub fn slot(&self, id: Tuid) -> Arc<Slot> {
        let mut slots = lock(&self.shared.slots);
        if let Some(s) = slots.get(&id) {
            return Arc::clone(s);
        }
        let status = lock(&self.shared.catalog).status_of(&id);
        let s = Arc::new(Slot::new(id, status, Some(Arc::clone(&self.shared.wake))));
        slots.insert(id, Arc::clone(&s));
        s
    }

    /// A plugin's status (without making a slot).
    pub fn status(&self, id: &Tuid) -> Status {
        if let Some(s) = lock(&self.shared.slots).get(id) {
            return s.status();
        }
        lock(&self.shared.catalog).status_of(id)
    }

    /// Scans `folders` (modules not in the cache are loaded on the host thread).
    pub fn scan(&self, folders: Vec<PathBuf>) {
        lock(&self.shared.catalog).scanning = true;
        self.send(Cmd::Scan(folders));
    }

    /// The plugins in the chain: the others are closed once idle.
    pub fn keep(&self, ids: Vec<Tuid>) {
        self.send(Cmd::Keep(ids));
    }

    /// The generic window set a parameter (normalized).
    pub fn set_param(&self, id: Tuid, param: u32, value: f64) {
        self.send(Cmd::SetParam { id, param, value });
    }

    pub fn open_editor(&self, id: Tuid, req: EditorRequest) {
        self.send(Cmd::OpenEditor(id, req));
    }

    pub fn close_editor(&self, id: Tuid) {
        self.send(Cmd::CloseEditor(id));
    }

    /// Closes every editor window (the main window is closing).
    pub fn close_editors(&self) {
        self.send(Cmd::CloseEditors);
    }

    /// Asks for the parameters ([`HostEvent::Params`]).
    pub fn request_params(&self, id: Tuid) {
        self.send(Cmd::Params(id));
    }

    /// The generic window closed (the state is saved).
    pub fn params_closed(&self, id: Tuid) {
        self.send(Cmd::CloseParams(id));
    }

    /// Takes a blacklist entry off the list.
    pub fn unblock(&self, key: String) {
        self.send(Cmd::Unblock(key));
    }

    /// The editor windows' title bars follow the theme.
    pub fn set_theme(&self, dark: bool, caption: Option<Color>) {
        self.send(Cmd::Theme(dark, caption));
    }

    pub fn save_states(&self) {
        self.send(Cmd::SaveStates);
    }

    /// Saves the states, closes the editors and the plugins (after the engine has
    /// given its instances back) and ends the thread.
    pub fn shutdown(&mut self) {
        self.shared.quit.store(true, Ordering::Release);
        self.shared.wake.set();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// What a plugin's controller reported through `IComponentHandler`.
#[derive(Default)]
struct Edits {
    changed: Vec<(u32, f64)>,
    restart: i32,
    dirty: bool,
}

struct Sink {
    slot: Arc<Slot>,
    edits: Arc<Mutex<Edits>>,
    wake: Arc<Event>,
}

impl HandlerSink for Sink {
    fn begin_edit(&self, _id: u32) {}

    fn perform_edit(&self, id: u32, value: f64) {
        self.slot.broadcast(id, value);
        let mut e = lock(&self.edits);
        e.changed.push((id, value));
        e.dirty = true;
        drop(e);
        self.wake.set();
    }

    fn end_edit(&self, _id: u32) {
        lock(&self.edits).dirty = true;
    }

    fn restart(&self, flags: i32) {
        lock(&self.edits).restart |= flags;
        self.wake.set();
    }
}

struct Ctl {
    ctrl: Controller,
    /// A controller object of its own (else the component is its controller).
    separate: bool,
    /// The component's and the controller's connection points, connected.
    points: Option<(ConnectionPoint, ConnectionPoint)>,
    handler: Handler,
}

struct Live {
    serial: u64,
    comp: Component,
    fmt: Option<Fmt>,
    active: bool,
    table: Option<Arc<ParamTable>>,
    first_ok: Arc<AtomicBool>,
    marker: Option<PathBuf>,
    main: bool,
    /// Last time it was leased or prepared.
    used: Instant,
}

struct Plug {
    id: Tuid,
    info: PluginInfo,
    slot: Arc<Slot>,
    module: Rc<Module>,
    ctl: Option<Ctl>,
    lives: Vec<Live>,
    params: Vec<Param>,
    edits: Arc<Mutex<Edits>>,
    editor: Option<EditorWindow>,
    generic: bool,
    dirty: Option<Instant>,
    failed: bool,
}

struct HostThread {
    shared: Arc<Shared>,
    store: Store,
    cache: Vec<CacheModule>,
    loader: Arc<dyn Loader>,
    events: Events,
    modules: HashMap<PathBuf, Rc<Module>>,
    plugs: HashMap<Tuid, Plug>,
    serial: u64,
    keep: Option<Vec<Tuid>>,
    theme: (bool, Option<Color>),
}

/// The chain layout's bus arrangements to try, best first.
fn candidates(ch: usize) -> Vec<u64> {
    match ch {
        1 => vec![speaker::MONO, speaker::STEREO],
        2 => vec![speaker::STEREO],
        n => speaker::for_channels(n)
            .into_iter()
            .chain([speaker::STEREO])
            .collect(),
    }
}

/// Buses as negotiated: channels per input and output bus, side-chain inputs fed
/// silence, the channel map.
struct Buses {
    inputs: Vec<usize>,
    outputs: Vec<usize>,
    silent: Vec<bool>,
    map: Map,
}

fn negotiate(comp: &Component, proc_: &Processor, ch: usize) -> Option<Buses> {
    let n_in = comp.bus_count(MEDIA_AUDIO, DIR_INPUT);
    let n_out = comp.bus_count(MEDIA_AUDIO, DIR_OUTPUT);
    if n_in < 1 || n_out < 1 {
        return None;
    }
    let aux = |dir: i32, n: i32| -> Vec<u64> {
        (1..n)
            .map(|i| match proc_.bus_arrangement(dir, i) {
                Ok(a) if a != 0 => a,
                _ => speaker::STEREO,
            })
            .collect()
    };
    let (aux_in, aux_out) = (aux(DIR_INPUT, n_in), aux(DIR_OUTPUT, n_out));
    for arr in candidates(ch) {
        let ins: Vec<u64> = std::iter::once(arr).chain(aux_in.iter().copied()).collect();
        let outs: Vec<u64> = std::iter::once(arr)
            .chain(aux_out.iter().copied())
            .collect();
        // Some plugins answer kResultFalse yet take the arrangement: what they
        // report afterwards counts.
        let _ = proc_.set_bus_arrangements(&ins, &outs);
        let got_in = proc_.bus_arrangement(DIR_INPUT, 0);
        let got_out = proc_.bus_arrangement(DIR_OUTPUT, 0);
        if got_in != Ok(arr) || got_out != Ok(arr) {
            continue;
        }
        let pc = speaker::channels(arr);
        let map = match (ch, pc) {
            (a, b) if a == b => Map::Direct,
            (1, 2) => Map::MonoToStereo,
            (a, 2) if a > 2 => Map::FirstTwo,
            _ => continue,
        };
        let _ = comp.activate_bus(MEDIA_AUDIO, DIR_INPUT, 0, true);
        let _ = comp.activate_bus(MEDIA_AUDIO, DIR_OUTPUT, 0, true);
        let chans = |v: &[u64]| -> Vec<usize> { v.iter().map(|a| speaker::channels(*a)).collect() };
        let inputs = chans(&ins);
        let silent = (0..inputs.len()).map(|i| i > 0).collect();
        return Some(Buses {
            inputs,
            outputs: chans(&outs),
            silent,
            map,
        });
    }
    None
}

fn read_params(ctrl: &Controller) -> Vec<Param> {
    (0..ctrl.param_count())
        .filter_map(|i| ctrl.param_info(i).ok())
        .collect()
}

/// The parameters the host sends to processors (not read-only).
fn writable(params: &[Param]) -> Vec<u32> {
    params
        .iter()
        .filter(|p| p.flags & PARAM_READ_ONLY == 0)
        .map(|p| p.id)
        .collect()
}

impl HostThread {
    fn new(
        shared: Arc<Shared>,
        store: Store,
        cache: Vec<CacheModule>,
        loader: Arc<dyn Loader>,
        events: Events,
    ) -> HostThread {
        HostThread {
            shared,
            store,
            cache,
            loader,
            events,
            modules: HashMap::new(),
            plugs: HashMap::new(),
            serial: 0,
            keep: None,
            theme: (false, None),
        }
    }

    fn emit(&self, e: HostEvent) {
        (self.events)(e);
    }

    fn run(mut self) {
        loop {
            if self.shared.quit.load(Ordering::Acquire) {
                break;
            }
            let cmds: Vec<Cmd> = lock(&self.shared.cmds).drain(..).collect();
            for c in cmds {
                self.handle(c);
            }
            self.service();
            vst3::pump_wait(&self.shared.wake, TICK);
        }
        self.close_all();
    }

    fn handle(&mut self, c: Cmd) {
        match c {
            Cmd::Scan(folders) => self.scan(&folders),
            Cmd::Keep(ids) => self.keep = Some(ids),
            Cmd::SetParam { id, param, value } => self.set_param(id, param, value),
            Cmd::OpenEditor(id, req) => self.open_editor(id, &req),
            Cmd::CloseEditor(id) => {
                if let Some(p) = self.plugs.get_mut(&id) {
                    if let Some(w) = p.editor.take() {
                        w.close();
                    }
                }
                self.save_state(id);
            }
            Cmd::CloseEditors => {
                let ids: Vec<Tuid> = self
                    .plugs
                    .iter_mut()
                    .filter_map(|(id, p)| p.editor.take().map(|w| (*id, w)))
                    .map(|(id, w)| {
                        w.close();
                        id
                    })
                    .collect();
                for id in ids {
                    self.save_state(id);
                }
            }
            Cmd::Params(id) => self.send_params(id, false),
            Cmd::CloseParams(id) => {
                if let Some(p) = self.plugs.get_mut(&id) {
                    p.generic = false;
                }
                self.save_state(id);
            }
            Cmd::Unblock(key) => self.unblock(&key),
            Cmd::Theme(dark, caption) => {
                self.theme = (dark, caption);
                for p in self.plugs.values() {
                    if let Some(w) = &p.editor {
                        w.set_theme(dark, caption);
                    }
                }
            }
            Cmd::SaveStates => {
                let ids: Vec<Tuid> = self.plugs.keys().copied().collect();
                for id in ids {
                    self.save_state(id);
                }
            }
        }
    }

    fn slot(&self, id: Tuid) -> Arc<Slot> {
        let mut slots = lock(&self.shared.slots);
        if let Some(s) = slots.get(&id) {
            return Arc::clone(s);
        }
        let status = lock(&self.shared.catalog).status_of(&id);
        let s = Arc::new(Slot::new(id, status, Some(Arc::clone(&self.shared.wake))));
        slots.insert(id, Arc::clone(&s));
        s
    }

    fn set_status(&self, slot: &Slot, s: Status) {
        if slot.status() != s {
            slot.set_status(s);
            self.emit(HostEvent::Status(slot.id));
        }
    }

    // ---- scanning and the blacklist --------------------------------------------

    fn scan(&mut self, folders: &[PathBuf]) {
        let found = scan::find(folders);
        let blacklist = lock(&self.shared.catalog).blacklist.clone();
        let loader = Arc::clone(&self.loader);
        let modules = &self.modules;
        let mut read = |f: &Found| -> Result<CacheModule, String> {
            match modules.get(&f.path) {
                Some(m) => Ok(scan::read_module(m, f)),
                None => scan::load_and_read(loader.as_ref(), f),
            }
        };
        let (cache, report) = scan::scan(&found, &self.cache, &blacklist, &self.store, &mut read);
        scan::save_cache(&self.store.cache_file(), &cache);
        self.cache = cache;
        crate::log_info!(
            "vst3: scan of {} folder(s): {} module(s) loaded, {} cached, {} failed, {} blacklisted",
            folders.len(),
            report.loaded,
            report.cached,
            report.failed,
            report.skipped
        );
        self.rebuild_catalog(Some(report.clone()));
        self.emit(HostEvent::Scanned(report));
    }

    fn rebuild_catalog(&mut self, report: Option<ScanReport>) {
        let blacklist = lock(&self.shared.catalog).blacklist.clone();
        let mut c = Catalog::build(&self.cache, blacklist);
        {
            let mut cur = lock(&self.shared.catalog);
            c.last_scan = report.or_else(|| cur.last_scan.clone());
            *cur = c.clone();
        }
        // Slots of plugins not loaded follow the new list.
        let slots: Vec<Arc<Slot>> = lock(&self.shared.slots).values().cloned().collect();
        for s in slots {
            if self.plugs.contains_key(&s.id) {
                continue;
            }
            let st = c.status_of(&s.id);
            let keep_failed = matches!(s.status(), Status::Failed(_)) && st == Status::Idle;
            if !keep_failed {
                self.set_status(&s, st);
            }
        }
        self.emit(HostEvent::Catalog);
    }

    fn unblock(&mut self, key: &str) {
        let list = {
            let mut c = lock(&self.shared.catalog);
            c.blacklist.retain(|b| b.key != key);
            c.blacklist.clone()
        };
        self.store.save_blacklist(&list);
        for s in lock(&self.shared.slots).values() {
            if class_key(&s.id) == key {
                s.clear_failure();
            }
        }
        self.rebuild_catalog(None);
    }

    // ---- loading ------------------------------------------------------------------

    fn module(&mut self, path: &Path, name: &str) -> Result<Rc<Module>, String> {
        if let Some(m) = self.modules.get(path) {
            return Ok(Rc::clone(m));
        }
        let marker = self
            .store
            .mark(&module_key(path), name, path, Stage::Load, 0);
        let r = self.loader.load(path);
        if let Some(m) = marker {
            self.store.unmark(&m);
        }
        let m = Rc::new(r?);
        self.modules.insert(path.to_path_buf(), Rc::clone(&m));
        Ok(m)
    }

    /// Loads plugin `id` and makes its first instance (component, controller,
    /// state), if not done yet.
    fn ensure_plug(&mut self, id: Tuid) -> Result<(), String> {
        if self.plugs.contains_key(&id) {
            return Ok(());
        }
        let slot = self.slot(id);
        match slot.status() {
            Status::Blocked => return Err("blocked".into()),
            Status::Missing => return Err("not found".into()),
            Status::Failed(r) => return Err(r),
            _ => {}
        }
        let info = lock(&self.shared.catalog)
            .known
            .iter()
            .find(|p| p.id == id)
            .cloned()
            .ok_or_else(|| "not found".to_string())?;
        self.set_status(&slot, Status::Loading);
        let file = info
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let module = self.module(&info.path, &file)?;
        let mut plug = Plug {
            id,
            info,
            slot,
            module,
            ctl: None,
            lives: Vec::new(),
            params: Vec::new(),
            edits: Arc::new(Mutex::new(Edits::default())),
            editor: None,
            generic: false,
            dirty: None,
            failed: false,
        };
        let saved = self.store.load_state(&id);
        self.serial += 1;
        let serial = self.serial;
        let live = self.new_live(&mut plug, serial, saved.as_ref())?;
        plug.lives.push(live);
        crate::log_info!(
            "vst3: loaded {} ({})",
            plug.info.name,
            plug.info.path.display()
        );
        self.plugs.insert(id, plug);
        Ok(())
    }

    /// A new instance: component made and initialised; the first one also gets
    /// the controller (connected, with the component handler) and the saved
    /// state, later ones the first one's state.
    fn new_live(
        &self,
        plug: &mut Plug,
        serial: u64,
        saved: Option<&SavedState>,
    ) -> Result<Live, String> {
        let id = plug.id;
        let marker = self.store.mark(
            &class_key(&id),
            &plug.info.name,
            &plug.info.path,
            Stage::Process,
            serial,
        );
        let unmark = |m: &Option<PathBuf>| {
            if let Some(m) = m {
                self.store.unmark(m);
            }
        };
        let factory = plug.module.factory();
        let comp = match factory.create(&id, &IID_ICOMPONENT) {
            Ok(o) => Component::new(o),
            Err(r) => {
                unmark(&marker);
                return Err(format!("createInstance: {}", result_name(r)));
            }
        };
        if let Err(r) = comp.initialize() {
            unmark(&marker);
            return Err(format!("initialize: {}", result_name(r)));
        }
        let main = plug.lives.is_empty();
        if main {
            plug.ctl = self.make_controller(plug, &comp);
            if let Some(ctl) = &plug.ctl {
                match saved {
                    Some(s) => {
                        if !s.component.is_empty() {
                            let _ = comp.set_state(&s.component);
                            let _ = ctl.ctrl.set_component_state(&s.component);
                        }
                        if !s.controller.is_empty() {
                            let _ = ctl.ctrl.set_state(&s.controller);
                        }
                    }
                    None => {
                        if let Ok(st) = comp.get_state() {
                            let _ = ctl.ctrl.set_component_state(&st);
                        }
                    }
                }
                plug.params = read_params(&ctl.ctrl);
            } else if let Some(s) = saved.filter(|s| !s.component.is_empty()) {
                let _ = comp.set_state(&s.component);
            }
        } else if let Some(st) = plug
            .lives
            .iter()
            .find(|l| l.main)
            .and_then(|l| l.comp.get_state().ok())
        {
            let _ = comp.set_state(&st);
        }
        Ok(Live {
            serial,
            comp,
            fmt: None,
            active: false,
            table: None,
            first_ok: Arc::new(AtomicBool::new(false)),
            marker,
            main,
            used: Instant::now(),
        })
    }

    fn make_controller(&self, plug: &Plug, comp: &Component) -> Option<Ctl> {
        let (ctrl, separate) = match comp.controller_class() {
            Some(cid) => match plug.module.factory().create(&cid, &IID_IEDIT_CONTROLLER) {
                Ok(o) => {
                    let c = Controller::new(o);
                    if let Err(r) = c.initialize() {
                        crate::log_error!(
                            "vst3: {}: controller initialize: {}",
                            plug.info.name,
                            result_name(r)
                        );
                        return None;
                    }
                    (c, true)
                }
                Err(r) => {
                    crate::log_error!("vst3: {}: controller: {}", plug.info.name, result_name(r));
                    return None;
                }
            },
            None => (comp.as_controller()?, false),
        };
        let points = if separate {
            match (comp.connection_point(), ctrl.connection_point()) {
                (Some(a), Some(b)) => {
                    let _ = a.connect(&b);
                    let _ = b.connect(&a);
                    Some((a, b))
                }
                _ => None,
            }
        } else {
            None
        };
        let handler = Handler::new(Arc::new(Sink {
            slot: Arc::clone(&plug.slot),
            edits: Arc::clone(&plug.edits),
            wake: Arc::clone(&self.shared.wake),
        }));
        let _ = ctrl.set_handler(Some(&handler));
        Some(Ctl {
            ctrl,
            separate,
            points,
            handler,
        })
    }

    /// Prepares instance `idx` of `plug` for `fmt` (it must not be leased) and
    /// offers its engine; a plugin that cannot take the format is bypassed.
    fn configure(&mut self, id: Tuid, idx: usize, fmt: Fmt) -> Result<(), String> {
        let Some(plug) = self.plugs.get_mut(&id) else {
            return Err("not loaded".into());
        };
        let slot = Arc::clone(&plug.slot);
        match Self::prepare(plug, idx, fmt)? {
            Ok(engine) => {
                let latency = engine.latency();
                slot.offer(Box::new(engine));
                self.set_status(&slot, Status::Ready { latency });
            }
            Err(b) => {
                crate::log_info!("vst3: {} bypassed: {b:?}", id.to_hex());
                self.set_status(&slot, Status::Bypassed(b));
            }
        }
        Ok(())
    }

    /// The old engine of instance `idx` is dropped, buses negotiated (stereo
    /// first), `setupProcessing`, `setActive(true)`, buffers and parameter table
    /// made: everything processing needs, so that it never allocates.
    fn prepare(plug: &mut Plug, idx: usize, fmt: Fmt) -> Result<Result<Engine, Bypass>, String> {
        let gen = plug.slot.generation();
        let live = &mut plug.lives[idx];
        // The old engine (idle) goes first.
        drop(plug.slot.take_idle(live.serial));
        if let Some(t) = live.table.take() {
            plug.slot.remove_table(&t);
        }
        if live.active {
            let _ = live.comp.set_active(false);
            live.active = false;
        }
        live.fmt = None;
        let Some(proc_) = live.comp.processor() else {
            return Err("IAudioProcessor: kNoInterface".into());
        };
        if !proc_.can_process_32() {
            return Ok(Err(Bypass::Sample64));
        }
        let Some(buses) = negotiate(&live.comp, &proc_, fmt.channels) else {
            return Ok(Err(Bypass::Layout(fmt.channels)));
        };
        let setup = ProcessSetup {
            process_mode: MODE_REALTIME,
            symbolic_sample_size: SAMPLE_32,
            max_samples_per_block: MAX_BLOCK as i32,
            sample_rate: f64::from(fmt.rate),
        };
        proc_
            .setup(setup)
            .map_err(|r| format!("setupProcessing: {}", result_name(r)))?;
        live.comp
            .set_active(true)
            .map_err(|r| format!("setActive: {}", result_name(r)))?;
        live.active = true;
        let latency = proc_.latency();
        let ids = writable(&plug.params);
        let table = Arc::new(ParamTable::new(&ids));
        if !live.main {
            // A later instance starts where the controller is.
            if let Some(ctl) = &plug.ctl {
                for p in plug
                    .params
                    .iter()
                    .filter(|p| p.flags & (PARAM_READ_ONLY | PARAM_PROGRAM_CHANGE) == 0)
                {
                    table.set(p.id, ctl.ctrl.param_normalized(p.id));
                }
            }
        }
        plug.slot.add_table(Arc::clone(&table));
        live.table = Some(Arc::clone(&table));
        let block = ProcessBlock::new(
            &buses.inputs,
            &buses.outputs,
            &buses.silent,
            MAX_BLOCK,
            f64::from(fmt.rate),
            ids.len(),
        );
        live.fmt = Some(fmt);
        live.used = Instant::now();
        Ok(Ok(Engine::new(
            live.serial,
            fmt,
            gen,
            proc_,
            block,
            buses.map,
            table,
            Arc::clone(&live.first_ok),
            latency,
        )))
    }

    /// Closes instance `idx` (idle) of `plug`.
    fn close_live(plug: &mut Plug, idx: usize, store: &Store) {
        let live = plug.lives.remove(idx);
        drop(plug.slot.take_idle(live.serial));
        if let Some(t) = &live.table {
            plug.slot.remove_table(t);
        }
        if live.active {
            let _ = live.comp.set_active(false);
        }
        if live.main {
            if let Some(ctl) = plug.ctl.take() {
                if let Some((a, b)) = &ctl.points {
                    let _ = a.disconnect(b);
                    let _ = b.disconnect(a);
                }
                let _ = ctl.ctrl.set_handler(None);
                if ctl.separate {
                    let _ = ctl.ctrl.terminate();
                }
                drop(ctl.handler);
            }
        }
        let _ = live.comp.terminate();
        if let Some(m) = &live.marker {
            store.unmark(m);
        }
    }

    /// Closes plugin `id` (every instance must be back), its editor first.
    fn close_plug(&mut self, id: Tuid) {
        self.save_state(id);
        let Some(mut plug) = self.plugs.remove(&id) else {
            return;
        };
        if let Some(w) = plug.editor.take() {
            w.close();
        }
        // The main instance (with the controller) last.
        plug.lives.sort_by_key(|l| l.main);
        while !plug.lives.is_empty() {
            Self::close_live(&mut plug, 0, &self.store);
        }
        let path = plug.info.path.clone();
        let failed = plug.failed;
        let slot = Arc::clone(&plug.slot);
        drop(plug);
        if !failed {
            let st = lock(&self.shared.catalog).status_of(&id);
            self.set_status(&slot, st);
        }
        // The module goes with its last plugin.
        if self
            .modules
            .get(&path)
            .is_some_and(|m| Rc::strong_count(m) == 1)
        {
            self.modules.remove(&path);
        }
        crate::log_info!("vst3: closed {}", id.to_hex());
    }

    fn fail(&mut self, id: Tuid, reason: String) {
        let slot = self.slot(id);
        let name = lock(&self.shared.catalog)
            .name_of(&id)
            .map(|n| n.0)
            .unwrap_or_else(|| id.to_hex());
        crate::log_error!("vst3: {name}: {reason}");
        if let Some(p) = self.plugs.get_mut(&id) {
            p.failed = true;
            // A failure is not a crash: its markers go.
            for l in &mut p.lives {
                if let Some(m) = l.marker.take() {
                    self.store.unmark(&m);
                }
            }
        }
        self.set_status(&slot, Status::Failed(reason.clone()));
        self.emit(HostEvent::Failed { id, name, reason });
    }

    // ---- the loop's work -------------------------------------------------------------

    fn service(&mut self) {
        // Plugins the decode thread wants but that are not loaded yet.
        let slots: Vec<Arc<Slot>> = lock(&self.shared.slots).values().cloned().collect();
        for s in &slots {
            if !self.plugs.contains_key(&s.id) && s.usable() && !s.wants(WANT_STALE).is_empty() {
                if let Err(e) = self.ensure_plug(s.id) {
                    if !matches!(s.status(), Status::Blocked | Status::Missing) {
                        self.fail(s.id, e);
                    }
                }
            }
        }
        let ids: Vec<Tuid> = self.plugs.keys().copied().collect();
        for id in ids {
            self.service_plug(id);
        }
        self.release_unkept();
    }

    fn service_plug(&mut self, id: Tuid) {
        let Some(plug) = self.plugs.get_mut(&id) else {
            return;
        };
        let slot = Arc::clone(&plug.slot);
        // Markers of instances that processed: the crash window is over.
        for l in &mut plug.lives {
            if l.first_ok.load(Ordering::Acquire) {
                if let Some(m) = l.marker.take() {
                    self.store.unmark(&m);
                }
            }
        }
        // The editor's close box.
        if plug.editor.as_ref().is_some_and(EditorWindow::is_closed) {
            plug.editor = None;
            self.emit(HostEvent::EditorClosed(id));
            self.save_state(id);
        }
        if let Some(r) = slot.take_failure() {
            self.fail(id, format!("process: {}", result_name(r)));
            return;
        }
        self.take_edits(id);
        let Some(plug) = self.plugs.get(&id) else {
            return;
        };
        if plug.failed || !slot.usable() {
            return;
        }
        let gen = slot.generation();
        for fmt in slot.wants(WANT_STALE) {
            let ready = slot.idle().iter().any(|(_, f, g)| *f == fmt && *g == gen);
            if !ready {
                if let Err(e) = self.satisfy(id, fmt) {
                    self.fail(id, e);
                    return;
                }
            }
        }
        self.trim(id);
        // A state edited a while ago is saved.
        if self
            .plugs
            .get(&id)
            .and_then(|p| p.dirty)
            .is_some_and(|t| t.elapsed() >= SAVE_AFTER)
        {
            self.save_state(id);
        }
    }

    /// An instance prepared for `fmt`: a fresh one, an idle one prepared for a
    /// format nobody wants (or for an older setup), or a new one.
    fn satisfy(&mut self, id: Tuid, fmt: Fmt) -> Result<(), String> {
        let Some(plug) = self.plugs.get(&id) else {
            return Ok(());
        };
        let slot = Arc::clone(&plug.slot);
        let gen = slot.generation();
        let wanted = slot.wants(WANT_STALE);
        let idle = slot.idle();
        let pick = plug
            .lives
            .iter()
            .position(|l| l.fmt.is_none() && !l.active)
            .or_else(|| {
                plug.lives.iter().position(|l| {
                    idle.iter().any(|(s, f, g)| {
                        *s == l.serial && (*g != gen || (!wanted.contains(f) && *f != fmt))
                    })
                })
            });
        let idx = match pick {
            Some(i) => i,
            None if plug.lives.len() < MAX_INSTANCES => {
                self.serial += 1;
                let serial = self.serial;
                let mut plug = match self.plugs.remove(&id) {
                    Some(p) => p,
                    None => return Ok(()),
                };
                let r = self.new_live(&mut plug, serial, None);
                let n = plug.lives.len();
                match r {
                    Ok(live) => plug.lives.push(live),
                    Err(e) => {
                        self.plugs.insert(id, plug);
                        return Err(e);
                    }
                }
                self.plugs.insert(id, plug);
                n
            }
            // Every instance is busy: the want waits.
            None => return Ok(()),
        };
        self.configure(id, idx, fmt)
    }

    /// Closes idle instances beyond the first that nobody used for a while.
    fn trim(&mut self, id: Tuid) {
        let Some(plug) = self.plugs.get_mut(&id) else {
            return;
        };
        let idle = plug.slot.idle();
        for l in &mut plug.lives {
            if !idle.iter().any(|(s, ..)| *s == l.serial) && l.fmt.is_some() {
                l.used = Instant::now();
            }
        }
        if let Some(i) = plug.lives.iter().position(|l| {
            !l.main
                && l.used.elapsed() >= IDLE_CLOSE
                && (l.fmt.is_none() || idle.iter().any(|(s, ..)| *s == l.serial))
        }) {
            Self::close_live(plug, i, &self.store);
        }
    }

    fn take_edits(&mut self, id: Tuid) {
        let Some(plug) = self.plugs.get_mut(&id) else {
            return;
        };
        let e = std::mem::take(&mut *lock(&plug.edits));
        if e.dirty || !e.changed.is_empty() {
            plug.dirty = Some(Instant::now());
        }
        let mut events = Vec::new();
        if plug.generic {
            for (param, value) in &e.changed {
                let text = Self::value_text(plug, *param, *value);
                events.push(HostEvent::ParamChanged {
                    id,
                    param: *param,
                    value: *value,
                    text,
                });
            }
        }
        for ev in events {
            self.emit(ev);
        }
        let Some(plug) = self.plugs.get_mut(&id) else {
            return;
        };
        if e.restart & (RESTART_PARAM_VALUES_CHANGED | RESTART_PARAM_TITLES_CHANGED) != 0 {
            if let Some(ctl) = &plug.ctl {
                plug.params = read_params(&ctl.ctrl);
                for p in plug
                    .params
                    .iter()
                    .filter(|p| p.flags & PARAM_READ_ONLY == 0)
                {
                    plug.slot.broadcast(p.id, ctl.ctrl.param_normalized(p.id));
                }
            }
            if plug.generic {
                self.send_params(id, false);
            }
        }
        if e.restart & (RESTART_LATENCY_CHANGED | RESTART_IO_CHANGED | RESTART_RELOAD_COMPONENT)
            != 0
        {
            // Engines of the old setup are retired; new ones are prepared.
            if let Some(plug) = self.plugs.get(&id) {
                plug.slot.bump_generation();
            }
        }
    }

    fn value_text(plug: &Plug, param: u32, value: f64) -> String {
        let units = plug
            .params
            .iter()
            .find(|p| p.id == param)
            .map(|p| p.units.clone())
            .unwrap_or_default();
        let text = plug
            .ctl
            .as_ref()
            .and_then(|c| c.ctrl.param_text(param, value))
            .unwrap_or_else(|| format!("{value:.3}"));
        if units.is_empty() || text.ends_with(&units) {
            text
        } else {
            format!("{text} {units}")
        }
    }

    fn rows(plug: &Plug) -> Vec<ParamRow> {
        let Some(ctl) = &plug.ctl else {
            return Vec::new();
        };
        plug.params
            .iter()
            .filter(|p| p.flags & PARAM_HIDDEN == 0)
            .map(|p| {
                let value = ctl.ctrl.param_normalized(p.id);
                ParamRow {
                    id: p.id,
                    title: if p.title.is_empty() {
                        p.short_title.clone()
                    } else {
                        p.title.clone()
                    },
                    units: p.units.clone(),
                    value,
                    text: Self::value_text(plug, p.id, value),
                    steps: p.step_count,
                    read_only: p.flags & PARAM_READ_ONLY != 0,
                }
            })
            .collect()
    }

    fn send_params(&mut self, id: Tuid, no_editor: bool) {
        if let Err(e) = self.ensure_plug(id) {
            self.fail(id, e);
            return;
        }
        let Some(plug) = self.plugs.get_mut(&id) else {
            return;
        };
        plug.generic = true;
        let params = Self::rows(plug);
        let name = plug.info.name.clone();
        self.emit(if no_editor {
            HostEvent::NoEditor { id, name, params }
        } else {
            HostEvent::Params { id, params }
        });
    }

    fn set_param(&mut self, id: Tuid, param: u32, value: f64) {
        if self.ensure_plug(id).is_err() {
            return;
        }
        let Some(plug) = self.plugs.get_mut(&id) else {
            return;
        };
        let value = if value.is_finite() {
            value.clamp(0.0, 1.0)
        } else {
            return;
        };
        if let Some(ctl) = &plug.ctl {
            let _ = ctl.ctrl.set_param_normalized(param, value);
        }
        plug.slot.broadcast(param, value);
        plug.dirty = Some(Instant::now());
        let text = Self::value_text(plug, param, value);
        self.emit(HostEvent::ParamChanged {
            id,
            param,
            value,
            text,
        });
    }

    fn open_editor(&mut self, id: Tuid, req: &EditorRequest) {
        if let Err(e) = self.ensure_plug(id) {
            if matches!(self.slot(id).status(), Status::Blocked | Status::Missing) {
                return;
            }
            self.fail(id, e);
            return;
        }
        let Some(plug) = self.plugs.get_mut(&id) else {
            return;
        };
        if let Some(w) = plug.editor.as_ref().filter(|w| !w.is_closed()) {
            w.bring_to_front();
            return;
        }
        let view = plug.ctl.as_ref().and_then(|c| c.ctrl.create_editor());
        let (dark, caption) = self.theme;
        let opened = view.map(|v| {
            EditorWindow::open(
                v,
                req.owner,
                &req.title,
                req.dark || dark,
                req.caption.or(caption),
                req.scale,
            )
        });
        match opened {
            Some(Ok(w)) => plug.editor = Some(w),
            Some(Err(e)) => {
                crate::log_info!("vst3: {}: editor: {}", plug.info.name, e.message);
                self.send_params(id, true);
            }
            None => self.send_params(id, true),
        }
    }

    /// Saves plugin `id`'s state (parameters waiting for an idle main instance
    /// are flushed into it first).
    fn save_state(&mut self, id: Tuid) {
        let Some(plug) = self.plugs.get_mut(&id) else {
            return;
        };
        plug.dirty = None;
        let Some(main) = plug.lives.iter().find(|l| l.main) else {
            return;
        };
        // An idle main instance has not processed the latest edits: a block of 0
        // frames delivers them (the SDK's parameter flush).
        if let Some(mut e) = plug.slot.take_idle(main.serial) {
            e.start();
            let _ = e.flush();
            e.stop();
            plug.slot.offer(e);
        }
        let component = match main.comp.get_state() {
            Ok(s) => s,
            Err(r) => {
                crate::log_error!("vst3: {}: getState: {}", plug.info.name, result_name(r));
                return;
            }
        };
        let controller = plug
            .ctl
            .as_ref()
            .filter(|c| c.separate)
            .and_then(|c| c.ctrl.get_state().ok())
            .unwrap_or_default();
        self.store.save_state(
            &id,
            &SavedState {
                component,
                controller,
            },
        );
    }

    /// Closes the plugins the chain no longer holds, once their instances are
    /// back (a failed one too).
    fn release_unkept(&mut self) {
        let Some(keep) = self.keep.clone() else {
            return;
        };
        let ids: Vec<Tuid> = self
            .plugs
            .iter()
            .filter(|(id, p)| {
                !keep.contains(id) && p.slot.leased() == 0 && p.editor.is_none() && !p.generic
            })
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.close_plug(id);
        }
    }

    fn close_all(&mut self) {
        let deadline = Instant::now() + RETURN_WAIT;
        while self.plugs.values().any(|p| p.slot.leased() > 0) && Instant::now() < deadline {
            vst3::pump_wait(&self.shared.wake, Duration::from_millis(20));
        }
        let ids: Vec<Tuid> = self.plugs.keys().copied().collect();
        for id in ids {
            let leased = self.plugs.get(&id).is_some_and(|p| p.slot.leased() > 0);
            if leased {
                // Still processing somewhere: left alone (and its module loaded).
                crate::log_error!("vst3: {} still in use at shutdown", id.to_hex());
                if let Some(p) = self.plugs.remove(&id) {
                    for l in &p.lives {
                        if let Some(m) = &l.marker {
                            self.store.unmark(m);
                        }
                    }
                    std::mem::forget(p);
                }
                continue;
            }
            self.close_plug(id);
        }
        self.modules.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates_prefer_the_chain_layout() {
        assert_eq!(candidates(1), [speaker::MONO, speaker::STEREO]);
        assert_eq!(candidates(2), [speaker::STEREO]);
        assert_eq!(candidates(6), [speaker::K51, speaker::STEREO]);
        assert_eq!(candidates(7), [speaker::STEREO]);
    }
}

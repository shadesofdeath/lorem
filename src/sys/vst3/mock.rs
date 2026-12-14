//! A fake VST3 plugin for tests (Faz 38): a factory with a gain/inverter effect
//! (component + processor, a separate edit controller, connection points, an
//! optional editor view) and an instrument class the host must skip, built from
//! the same vtables and calling convention as a real module. Nothing here is
//! loaded from disk; [`module`] hands the factory to the host like
//! `GetPluginFactory` would.
//!
//! The effect: output = input × 2·gain (× −1 with "Invert"), so the default gain
//! 0.5 is unity and passes samples through bit for bit. It is compiled into the
//! library (hidden) so that integration tests can use it too.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::*;

/// The gain effect's class, its controller's class and the instrument's.
pub const CID_GAIN: Tuid = Tuid::new(0x4C6F_7265, 0x6D47_6169, 0x6E00_0000, 0x0000_0001);
pub const CID_GAIN_CONTROLLER: Tuid = Tuid::new(0x4C6F_7265, 0x6D47_6169, 0x6E00_0000, 0x0000_0002);
pub const CID_SYNTH: Tuid = Tuid::new(0x4C6F_7265, 0x6D53_796E, 0x7468_0000, 0x0000_0003);

/// Parameter ids.
pub const PARAM_GAIN: u32 = 0;
pub const PARAM_INVERT: u32 = 1;
/// A hidden, read-only output parameter (the block's peak).
pub const PARAM_METER: u32 = 2;

const STATE_MAGIC: &[u8; 4] = b"MGST";
const CTRL_MAGIC: &[u8; 4] = b"MGCT";

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the fake plugin does.
#[derive(Clone, Debug)]
pub struct MockConfig {
    pub cid: Tuid,
    pub controller_cid: Tuid,
    pub name: String,
    pub vendor: String,
    pub version: String,
    /// `initialize` of the component fails.
    pub fail_initialize: bool,
    /// `setupProcessing` fails.
    pub fail_setup: bool,
    /// `setActive(true)` fails.
    pub fail_activate: bool,
    /// `process` fails from this many calls on.
    pub fail_process_after: Option<u64>,
    /// Main-bus arrangements `setBusArrangements` accepts (the same in and out).
    pub arrangements: Vec<u64>,
    pub latency: u32,
    /// `createView("editor")` gives a view.
    pub editor: bool,
    pub editor_size: (i32, i32),
    pub resizable: bool,
    /// Only 64-bit samples (`canProcessSampleSize(kSample32)` is false).
    pub sample64_only: bool,
    /// A mono side-chain input bus (inactive by default).
    pub sidechain: bool,
    /// The output holds NaN and infinity (a broken plugin).
    pub nonfinite: bool,
}

impl Default for MockConfig {
    fn default() -> MockConfig {
        MockConfig {
            cid: CID_GAIN,
            controller_cid: CID_GAIN_CONTROLLER,
            name: "Mock Gain".into(),
            vendor: "Lorem Tests".into(),
            version: "1.2.0".into(),
            fail_initialize: false,
            fail_setup: false,
            fail_activate: false,
            fail_process_after: None,
            arrangements: vec![speaker::STEREO, speaker::MONO],
            latency: 0,
            editor: false,
            editor_size: (420, 240),
            resizable: false,
            sample64_only: false,
            sidechain: false,
            nonfinite: false,
        }
    }
}

struct Shared {
    cfg: MockConfig,
    log: Mutex<Vec<String>>,
    live: AtomicI32,
    process_calls: AtomicU64,
    /// Calls that carried parameter changes.
    param_blocks: AtomicU64,
    /// The component handler the host gave the latest controller (one
    /// reference of its own; the address), for [`Probe::user_edit`]. Locked
    /// while it is called, so it is not released meanwhile.
    handler: Mutex<usize>,
}

impl Shared {
    fn new(cfg: MockConfig) -> Shared {
        Shared {
            cfg,
            log: Mutex::new(Vec::new()),
            live: AtomicI32::new(0),
            process_calls: AtomicU64::new(0),
            param_blocks: AtomicU64::new(0),
            handler: Mutex::new(0),
        }
    }

    fn note(&self, s: impl Into<String>) {
        guard(&self.log).push(s.into());
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        let h = std::mem::take(&mut *guard(&self.handler));
        // SAFETY: the stored handler holds the reference taken for it.
        unsafe { release_raw(h as *mut c_void) };
    }
}

/// What tests read back from the fake plugin.
#[derive(Clone)]
pub struct Probe(Arc<Shared>);

impl Probe {
    /// The calls the plugin saw outside `process`, in order.
    pub fn log(&self) -> Vec<String> {
        guard(&self.0.log).clone()
    }

    pub fn clear_log(&self) {
        guard(&self.0.log).clear();
    }

    /// Objects of the plugin still alive (factory, components, controllers, views).
    pub fn live(&self) -> i32 {
        self.0.live.load(Ordering::Acquire)
    }

    pub fn process_calls(&self) -> u64 {
        self.0.process_calls.load(Ordering::Acquire)
    }

    pub fn param_blocks(&self) -> u64 {
        self.0.param_blocks.load(Ordering::Acquire)
    }

    pub fn config(&self) -> &MockConfig {
        &self.0.cfg
    }

    /// The plugin's editor changes parameter `id` (begin, perform, end through
    /// the component handler the host set last), as a knob would; from the
    /// calling thread. False when the host set no handler (or took it back).
    pub fn user_edit(&self, id: u32, value: f64) -> bool {
        let held = guard(&self.0.handler);
        let h = *held as *mut c_void;
        if h.is_null() {
            return false;
        }
        // SAFETY: the stored handler is live (`Shared` holds a reference); the
        // host's handler is thread-safe (`HandlerSink: Send + Sync`).
        unsafe {
            let vt = &**(h as *const *const IComponentHandlerVtbl);
            (vt.begin_edit)(h, id);
            (vt.perform_edit)(h, id, value);
            (vt.end_edit)(h, id);
        }
        true
    }

    /// The plugin asks the host to restart (`restartComponent(flags)`).
    pub fn restart(&self, flags: i32) -> bool {
        let held = guard(&self.0.handler);
        let h = *held as *mut c_void;
        if h.is_null() {
            return false;
        }
        // SAFETY: as in `user_edit`.
        unsafe {
            let vt = &**(h as *const *const IComponentHandlerVtbl);
            (vt.restart_component)(h, flags) == K_RESULT_OK
        }
    }
}

/// A module whose factory is the fake plugin's, and its probe.
pub fn module(cfg: MockConfig) -> (Module, Probe) {
    let shared = Arc::new(Shared::new(cfg));
    let f = new_factory(Arc::clone(&shared));
    // SAFETY: a new factory object with one reference for the caller.
    let obj = unsafe { Obj::from_raw(f) };
    (Module::from_factory(Factory::new(obj)), Probe(shared))
}

/// `GetPluginFactory` of the fake plugin with the default configuration (the
/// entry-point path of [`Module::from_entry`]).
pub unsafe extern "system" fn get_plugin_factory() -> *mut c_void {
    let shared = Arc::new(Shared::new(MockConfig::default()));
    new_factory(shared).as_ptr()
}

// ---- shared helpers ---------------------------------------------------------------------

/// Calls `write` of a host stream.
///
/// # Safety
/// `s` must be a live `IBStream`.
unsafe fn stream_put(s: *mut c_void, bytes: &[u8]) -> bool {
    if s.is_null() {
        return false;
    }
    // SAFETY: per the contract.
    unsafe {
        let vt = &**(s as *const *const IBStreamVtbl);
        let mut n = 0i32;
        let r = (vt.write)(s, bytes.as_ptr() as *mut c_void, bytes.len() as i32, &mut n);
        r == K_RESULT_OK && n as usize == bytes.len()
    }
}

/// Calls `read` of a host stream for exactly `buf.len()` bytes.
///
/// # Safety
/// `s` must be a live `IBStream`.
unsafe fn stream_get(s: *mut c_void, buf: &mut [u8]) -> bool {
    if s.is_null() {
        return false;
    }
    // SAFETY: per the contract.
    unsafe {
        let vt = &**(s as *const *const IBStreamVtbl);
        let mut n = 0i32;
        let r = (vt.read)(s, buf.as_mut_ptr().cast(), buf.len() as i32, &mut n);
        r == K_RESULT_OK && n as usize == buf.len()
    }
}

fn encode_state(gain: f64, invert: f64) -> [u8; 20] {
    let mut b = [0u8; 20];
    b[..4].copy_from_slice(STATE_MAGIC);
    b[4..12].copy_from_slice(&gain.to_le_bytes());
    b[12..].copy_from_slice(&invert.to_le_bytes());
    b
}

fn decode_state(b: &[u8; 20]) -> Option<(f64, f64)> {
    if &b[..4] != STATE_MAGIC {
        return None;
    }
    let g = f64::from_le_bytes(b[4..12].try_into().ok()?);
    let i = f64::from_le_bytes(b[12..].try_into().ok()?);
    (g.is_finite() && i.is_finite()).then_some((g.clamp(0.0, 1.0), i.clamp(0.0, 1.0)))
}

fn f64_load(a: &AtomicU64) -> f64 {
    f64::from_bits(a.load(Ordering::Acquire))
}

fn f64_store(a: &AtomicU64, v: f64) {
    a.store(v.to_bits(), Ordering::Release);
}

/// # Safety
/// `iid` readable for 16 bytes or null.
unsafe fn iid_of(iid: *const u8) -> Option<Tuid> {
    // SAFETY: per the contract.
    unsafe { tuid_at(iid) }
}

// ---- the factory ----------------------------------------------------------------------------

#[repr(C)]
struct FactoryObj {
    vtbl: &'static IPluginFactory3Vtbl,
    refs: AtomicI32,
    shared: Arc<Shared>,
}

static FACTORY_VTBL: IPluginFactory3Vtbl = IPluginFactory3Vtbl {
    base: IPluginFactory2Vtbl {
        base: IPluginFactoryVtbl {
            base: FUnknownVtbl {
                query_interface: factory_query,
                add_ref: factory_add_ref,
                release: factory_release,
            },
            get_factory_info: factory_info,
            count_classes: factory_count,
            get_class_info: factory_class_info,
            create_instance: factory_create,
        },
        get_class_info2: factory_class_info2,
    },
    get_class_info_unicode: factory_class_info_w,
    set_host_context: factory_set_host,
};

fn new_factory(shared: Arc<Shared>) -> NonNull<c_void> {
    shared.live.fetch_add(1, Ordering::AcqRel);
    let obj = Box::new(FactoryObj {
        vtbl: &FACTORY_VTBL,
        refs: AtomicI32::new(1),
        shared,
    });
    NonNull::from(Box::leak(obj)).cast()
}

/// # Safety
/// `this` must be a live [`FactoryObj`].
unsafe fn fac<'a>(this: *mut c_void) -> &'a FactoryObj {
    // SAFETY: per the contract.
    unsafe { &*(this as *const FactoryObj) }
}

unsafe extern "system" fn factory_query(
    this: *mut c_void,
    iid: *const u8,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: a live factory, a 16-byte id and a writable out pointer.
    unsafe {
        let ok = iid_is(
            iid,
            &[
                IID_FUNKNOWN,
                IID_IPLUGIN_FACTORY,
                IID_IPLUGIN_FACTORY2,
                IID_IPLUGIN_FACTORY3,
            ],
        );
        if ok {
            factory_add_ref(this);
            put_out(out, this);
            return K_RESULT_OK;
        }
        put_out(out, std::ptr::null_mut());
    }
    K_NO_INTERFACE
}

unsafe extern "system" fn factory_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: a live factory.
    (unsafe { fac(this) }.refs.fetch_add(1, Ordering::AcqRel) + 1) as u32
}

unsafe extern "system" fn factory_release(this: *mut c_void) -> u32 {
    // SAFETY: a live factory.
    let f = unsafe { fac(this) };
    let left = f.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        f.shared.live.fetch_sub(1, Ordering::AcqRel);
        // SAFETY: the last reference frees the box made by `new_factory`, once.
        drop(unsafe { Box::from_raw(this as *mut FactoryObj) });
    }
    left.max(0) as u32
}

unsafe extern "system" fn factory_info(this: *mut c_void, info: *mut PFactoryInfo) -> i32 {
    if info.is_null() {
        return K_INVALID_ARGUMENT;
    }
    // SAFETY: a live factory and a writable struct.
    unsafe {
        let f = fac(this);
        let i = &mut *info;
        put_c_text(&mut i.vendor, &f.shared.cfg.vendor);
        put_c_text(&mut i.url, "https://example.invalid/");
        put_c_text(&mut i.email, "");
        i.flags = 1 << 4; // kUnicode
    }
    K_RESULT_OK
}

unsafe extern "system" fn factory_count(_this: *mut c_void) -> i32 {
    3
}

/// Class `i`: (cid, category, name, sub-categories).
fn class(cfg: &MockConfig, i: i32) -> Option<(Tuid, &'static str, String, &'static str)> {
    Some(match i {
        0 => (cfg.cid, CATEGORY_AUDIO_EFFECT, cfg.name.clone(), "Fx|Tools"),
        1 => (
            cfg.controller_cid,
            CATEGORY_CONTROLLER,
            format!("{} Controller", cfg.name),
            "",
        ),
        2 => (
            CID_SYNTH,
            CATEGORY_AUDIO_EFFECT,
            "Mock Instrument".into(),
            "Instrument|Synth",
        ),
        _ => return None,
    })
}

unsafe extern "system" fn factory_class_info(
    this: *mut c_void,
    i: i32,
    info: *mut PClassInfo,
) -> i32 {
    // SAFETY: a live factory.
    let f = unsafe { fac(this) };
    let Some((cid, cat, name, _)) = class(&f.shared.cfg, i) else {
        return K_INVALID_ARGUMENT;
    };
    if info.is_null() {
        return K_INVALID_ARGUMENT;
    }
    // SAFETY: a writable struct.
    let c = unsafe { &mut *info };
    c.cid = cid;
    c.cardinality = MANY_INSTANCES;
    put_c_text(&mut c.category, cat);
    put_c_text(&mut c.name, &name);
    K_RESULT_OK
}

unsafe extern "system" fn factory_class_info2(
    this: *mut c_void,
    i: i32,
    info: *mut PClassInfo2,
) -> i32 {
    // SAFETY: a live factory.
    let f = unsafe { fac(this) };
    let Some((cid, cat, name, subs)) = class(&f.shared.cfg, i) else {
        return K_INVALID_ARGUMENT;
    };
    if info.is_null() {
        return K_INVALID_ARGUMENT;
    }
    // SAFETY: a writable struct.
    let c = unsafe { &mut *info };
    c.cid = cid;
    c.cardinality = MANY_INSTANCES;
    put_c_text(&mut c.category, cat);
    put_c_text(&mut c.name, &name);
    c.class_flags = 0;
    put_c_text(&mut c.sub_categories, subs);
    put_c_text(&mut c.vendor, &f.shared.cfg.vendor);
    put_c_text(&mut c.version, &f.shared.cfg.version);
    put_c_text(&mut c.sdk_version, "VST 3.7.9");
    K_RESULT_OK
}

unsafe extern "system" fn factory_class_info_w(
    this: *mut c_void,
    i: i32,
    info: *mut PClassInfoW,
) -> i32 {
    // SAFETY: a live factory.
    let f = unsafe { fac(this) };
    let Some((cid, cat, name, subs)) = class(&f.shared.cfg, i) else {
        return K_INVALID_ARGUMENT;
    };
    if info.is_null() {
        return K_INVALID_ARGUMENT;
    }
    // SAFETY: a writable struct.
    let c = unsafe { &mut *info };
    c.cid = cid;
    c.cardinality = MANY_INSTANCES;
    put_c_text(&mut c.category, cat);
    put_w_text(&mut c.name, &name);
    c.class_flags = 0;
    put_c_text(&mut c.sub_categories, subs);
    put_w_text(&mut c.vendor, &f.shared.cfg.vendor);
    put_w_text(&mut c.version, &f.shared.cfg.version);
    put_w_text(&mut c.sdk_version, "VST 3.7.9");
    K_RESULT_OK
}

unsafe extern "system" fn factory_set_host(this: *mut c_void, ctx: *mut c_void) -> i32 {
    // SAFETY: a live factory.
    let f = unsafe { fac(this) };
    f.shared
        .note(format!("factory.setHostContext({})", !ctx.is_null()));
    K_RESULT_OK
}

unsafe extern "system" fn factory_create(
    this: *mut c_void,
    cid: *const u8,
    iid: *const u8,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: a live factory; ids are 16 readable bytes; `out` is writable.
    unsafe {
        put_out(out, std::ptr::null_mut());
        let f = fac(this);
        let Some(cid) = iid_of(cid) else {
            return K_INVALID_ARGUMENT;
        };
        let shared = Arc::clone(&f.shared);
        let raw = if cid == shared.cfg.cid {
            shared.note("factory.createInstance(component)");
            new_component(shared)
        } else if cid == shared.cfg.controller_cid {
            shared.note("factory.createInstance(controller)");
            new_controller(shared)
        } else {
            return K_NO_INTERFACE;
        };
        // Hand out the interface asked for, then drop the creation reference.
        let unknown = &**(raw as *const *const FUnknownVtbl);
        let r = (unknown.query_interface)(raw, iid, out);
        (unknown.release)(raw);
        r
    }
}

// ---- the component (IComponent + IAudioProcessor + IConnectionPoint) ----------------------------

#[repr(C)]
struct CompObj {
    comp: &'static IComponentVtbl,
    proc_: &'static IAudioProcessorVtbl,
    cp: &'static IConnectionPointVtbl,
    refs: AtomicI32,
    shared: Arc<Shared>,
    gain: AtomicU64,
    invert: AtomicU64,
    active: AtomicBool,
    processing: AtomicBool,
    initialized: AtomicBool,
    /// The main buses' arrangement (inputs = outputs).
    arrangement: AtomicU64,
    max_block: AtomicI32,
    peer: AtomicPtr<c_void>,
}

static COMP_VTBL: IComponentVtbl = IComponentVtbl {
    base: IPluginBaseVtbl {
        base: FUnknownVtbl {
            query_interface: comp_query,
            add_ref: comp_add_ref,
            release: comp_release,
        },
        initialize: comp_initialize,
        terminate: comp_terminate,
    },
    get_controller_class_id: comp_controller_cid,
    set_io_mode: comp_set_io_mode,
    get_bus_count: comp_bus_count,
    get_bus_info: comp_bus_info,
    get_routing_info: comp_routing_info,
    activate_bus: comp_activate_bus,
    set_active: comp_set_active,
    set_state: comp_set_state,
    get_state: comp_get_state,
};

static PROC_VTBL: IAudioProcessorVtbl = IAudioProcessorVtbl {
    base: FUnknownVtbl {
        query_interface: proc_query,
        add_ref: proc_add_ref,
        release: proc_release,
    },
    set_bus_arrangements: proc_set_arrangements,
    get_bus_arrangement: proc_get_arrangement,
    can_process_sample_size: proc_can_size,
    get_latency_samples: proc_latency,
    setup_processing: proc_setup,
    set_processing: proc_set_processing,
    process: proc_process,
    get_tail_samples: proc_tail,
};

static COMP_CP_VTBL: IConnectionPointVtbl = IConnectionPointVtbl {
    base: FUnknownVtbl {
        query_interface: ccp_query,
        add_ref: ccp_add_ref,
        release: ccp_release,
    },
    connect: ccp_connect,
    disconnect: ccp_disconnect,
    notify: ccp_notify,
};

const PROC_OFFSET: usize = std::mem::offset_of!(CompObj, proc_);
const COMP_CP_OFFSET: usize = std::mem::offset_of!(CompObj, cp);

fn new_component(shared: Arc<Shared>) -> *mut c_void {
    shared.live.fetch_add(1, Ordering::AcqRel);
    // The bus starts in the plugin's first (preferred) layout.
    let first = shared
        .cfg
        .arrangements
        .first()
        .copied()
        .unwrap_or(speaker::STEREO);
    let obj = Box::new(CompObj {
        comp: &COMP_VTBL,
        proc_: &PROC_VTBL,
        cp: &COMP_CP_VTBL,
        refs: AtomicI32::new(1),
        shared,
        gain: AtomicU64::new(0.5f64.to_bits()),
        invert: AtomicU64::new(0f64.to_bits()),
        active: AtomicBool::new(false),
        processing: AtomicBool::new(false),
        initialized: AtomicBool::new(false),
        arrangement: AtomicU64::new(first),
        max_block: AtomicI32::new(0),
        peer: AtomicPtr::new(std::ptr::null_mut()),
    });
    Box::leak(obj) as *mut CompObj as *mut c_void
}

/// # Safety
/// `this` must point at the `comp` field of a live [`CompObj`].
unsafe fn comp<'a>(this: *mut c_void) -> &'a CompObj {
    // SAFETY: per the contract (the field is at offset 0).
    unsafe { &*(this as *const CompObj) }
}

/// # Safety
/// `this` must point at the `proc_` field of a live [`CompObj`].
unsafe fn comp_of_proc<'a>(this: *mut c_void) -> &'a CompObj {
    // SAFETY: per the contract.
    unsafe { &*((this as *const u8).sub(PROC_OFFSET) as *const CompObj) }
}

/// # Safety
/// `this` must point at the `cp` field of a live [`CompObj`].
unsafe fn comp_of_cp<'a>(this: *mut c_void) -> &'a CompObj {
    // SAFETY: per the contract.
    unsafe { &*((this as *const u8).sub(COMP_CP_OFFSET) as *const CompObj) }
}

fn comp_base(c: &CompObj) -> *mut c_void {
    c as *const CompObj as *mut c_void
}

/// QueryInterface of the component through any of its interfaces.
///
/// # Safety
/// `c` live; `iid` 16 readable bytes or null; `out` writable or null.
unsafe fn comp_qi(c: &CompObj, iid: *const u8, out: *mut *mut c_void) -> i32 {
    let base = comp_base(c) as *mut u8;
    // SAFETY: per the contract; the facet pointers are fields of the live object.
    unsafe {
        let p = match iid_of(iid) {
            Some(t) if t == IID_FUNKNOWN || t == IID_ICOMPONENT || t == IID_IPLUGIN_BASE => base,
            Some(t) if t == IID_IAUDIO_PROCESSOR => base.add(PROC_OFFSET),
            Some(t) if t == IID_ICONNECTION_POINT => base.add(COMP_CP_OFFSET),
            _ => {
                put_out(out, std::ptr::null_mut());
                return K_NO_INTERFACE;
            }
        };
        c.refs.fetch_add(1, Ordering::AcqRel);
        put_out(out, p.cast());
    }
    K_RESULT_OK
}

fn comp_ref(c: &CompObj) -> u32 {
    (c.refs.fetch_add(1, Ordering::AcqRel) + 1) as u32
}

/// # Safety
/// `c` must be live; the last release frees it.
unsafe fn comp_unref(c: &CompObj) -> u32 {
    let left = c.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        c.shared.live.fetch_sub(1, Ordering::AcqRel);
        let peer = c.peer.swap(std::ptr::null_mut(), Ordering::AcqRel);
        // SAFETY: the peer reference taken by `connect`; then the box made by
        // `new_component`, freed once.
        unsafe {
            release_raw(peer);
            drop(Box::from_raw(comp_base(c) as *mut CompObj));
        }
    }
    left.max(0) as u32
}

/// Releases a raw interface pointer (null: nothing).
///
/// # Safety
/// `p` must be null or a live object whose reference the caller owns.
unsafe fn release_raw(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: per the contract.
        unsafe {
            let vt = &**(p as *const *const FUnknownVtbl);
            (vt.release)(p);
        }
    }
}

unsafe extern "system" fn comp_query(
    this: *mut c_void,
    iid: *const u8,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: called through the component's own interface.
    unsafe { comp_qi(comp(this), iid, out) }
}

unsafe extern "system" fn comp_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: called through the component's own interface.
    comp_ref(unsafe { comp(this) })
}

unsafe extern "system" fn comp_release(this: *mut c_void) -> u32 {
    // SAFETY: called through the component's own interface.
    unsafe { comp_unref(comp(this)) }
}

unsafe extern "system" fn proc_query(
    this: *mut c_void,
    iid: *const u8,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: called through the processor interface.
    unsafe { comp_qi(comp_of_proc(this), iid, out) }
}

unsafe extern "system" fn proc_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: called through the processor interface.
    comp_ref(unsafe { comp_of_proc(this) })
}

unsafe extern "system" fn proc_release(this: *mut c_void) -> u32 {
    // SAFETY: called through the processor interface.
    unsafe { comp_unref(comp_of_proc(this)) }
}

unsafe extern "system" fn ccp_query(
    this: *mut c_void,
    iid: *const u8,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: called through the connection point.
    unsafe { comp_qi(comp_of_cp(this), iid, out) }
}

unsafe extern "system" fn ccp_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: called through the connection point.
    comp_ref(unsafe { comp_of_cp(this) })
}

unsafe extern "system" fn ccp_release(this: *mut c_void) -> u32 {
    // SAFETY: called through the connection point.
    unsafe { comp_unref(comp_of_cp(this)) }
}

/// `connect` of either object: keeps a reference to the peer.
///
/// # Safety
/// `slot` belongs to a live object; `other` is a live connection point or null.
unsafe fn cp_connect(
    slot: &AtomicPtr<c_void>,
    shared: &Shared,
    who: &str,
    other: *mut c_void,
) -> i32 {
    if other.is_null() {
        return K_INVALID_ARGUMENT;
    }
    // SAFETY: per the contract; the new reference backs the stored pointer.
    unsafe {
        let vt = &**(other as *const *const FUnknownVtbl);
        (vt.add_ref)(other);
        release_raw(slot.swap(other, Ordering::AcqRel));
    }
    shared.note(format!("{who}.connect"));
    K_RESULT_OK
}

/// # Safety
/// As [`cp_connect`].
unsafe fn cp_disconnect(
    slot: &AtomicPtr<c_void>,
    shared: &Shared,
    who: &str,
    other: *mut c_void,
) -> i32 {
    let cur = slot.load(Ordering::Acquire);
    if cur.is_null() || cur != other {
        return K_INVALID_ARGUMENT;
    }
    // SAFETY: releases the reference `connect` took.
    unsafe { release_raw(slot.swap(std::ptr::null_mut(), Ordering::AcqRel)) };
    shared.note(format!("{who}.disconnect"));
    K_RESULT_OK
}

unsafe extern "system" fn ccp_connect(this: *mut c_void, other: *mut c_void) -> i32 {
    // SAFETY: called through the connection point with a peer or null.
    unsafe {
        let c = comp_of_cp(this);
        cp_connect(&c.peer, &c.shared, "component", other)
    }
}

unsafe extern "system" fn ccp_disconnect(this: *mut c_void, other: *mut c_void) -> i32 {
    // SAFETY: as above.
    unsafe {
        let c = comp_of_cp(this);
        cp_disconnect(&c.peer, &c.shared, "component", other)
    }
}

unsafe extern "system" fn ccp_notify(_this: *mut c_void, _msg: *mut c_void) -> i32 {
    K_RESULT_OK
}

unsafe extern "system" fn comp_initialize(this: *mut c_void, ctx: *mut c_void) -> i32 {
    // SAFETY: called through the component.
    let c = unsafe { comp(this) };
    c.shared
        .note(format!("component.initialize({})", host_name_of(ctx)));
    if c.shared.cfg.fail_initialize {
        return K_INTERNAL_ERROR;
    }
    c.initialized.store(true, Ordering::Release);
    K_RESULT_OK
}

/// The name an `IHostApplication` context gives ("" if none).
fn host_name_of(ctx: *mut c_void) -> String {
    if ctx.is_null() {
        return String::new();
    }
    let mut out: *mut c_void = std::ptr::null_mut();
    // SAFETY: `ctx` is the host's live context object; the asked-for interface
    // reference is released after use.
    unsafe {
        let vt = &**(ctx as *const *const FUnknownVtbl);
        if (vt.query_interface)(ctx, IID_IHOST_APPLICATION.as_ptr(), &mut out) != K_RESULT_OK
            || out.is_null()
        {
            return String::new();
        }
        let app = &**(out as *const *const IHostApplicationVtbl);
        let mut name: String128 = [0; 128];
        let r = (app.get_name)(out, name.as_mut_ptr());
        release_raw(out);
        if r == K_RESULT_OK {
            w_text(&name)
        } else {
            String::new()
        }
    }
}

unsafe extern "system" fn comp_terminate(this: *mut c_void) -> i32 {
    // SAFETY: called through the component.
    let c = unsafe { comp(this) };
    c.shared.note("component.terminate");
    c.initialized.store(false, Ordering::Release);
    K_RESULT_OK
}

unsafe extern "system" fn comp_controller_cid(this: *mut c_void, cid: *mut u8) -> i32 {
    if cid.is_null() {
        return K_INVALID_ARGUMENT;
    }
    // SAFETY: called through the component; `cid` holds 16 writable bytes.
    unsafe {
        let c = comp(this);
        std::ptr::copy_nonoverlapping(c.shared.cfg.controller_cid.0.as_ptr(), cid, 16);
    }
    K_RESULT_OK
}

unsafe extern "system" fn comp_set_io_mode(_this: *mut c_void, _mode: i32) -> i32 {
    K_NOT_IMPLEMENTED
}

unsafe extern "system" fn comp_bus_count(this: *mut c_void, media: i32, dir: i32) -> i32 {
    // SAFETY: called through the component.
    let c = unsafe { comp(this) };
    match (media, dir) {
        (MEDIA_AUDIO, DIR_INPUT) => 1 + i32::from(c.shared.cfg.sidechain),
        (MEDIA_AUDIO, DIR_OUTPUT) => 1,
        _ => 0,
    }
}

unsafe extern "system" fn comp_bus_info(
    this: *mut c_void,
    media: i32,
    dir: i32,
    index: i32,
    info: *mut BusInfo,
) -> i32 {
    // SAFETY: called through the component.
    let c = unsafe { comp(this) };
    if info.is_null() || media != MEDIA_AUDIO {
        return K_INVALID_ARGUMENT;
    }
    // SAFETY: a writable struct.
    let b = unsafe { &mut *info };
    let main = speaker::channels(c.arrangement.load(Ordering::Acquire)) as i32;
    match (dir, index) {
        (DIR_INPUT | DIR_OUTPUT, 0) => {
            b.media_type = MEDIA_AUDIO;
            b.direction = dir;
            b.channel_count = main;
            put_w_text(
                &mut b.name,
                if dir == DIR_INPUT { "Input" } else { "Output" },
            );
            b.bus_type = BUS_MAIN;
            b.flags = BUS_DEFAULT_ACTIVE;
            K_RESULT_OK
        }
        (DIR_INPUT, 1) if c.shared.cfg.sidechain => {
            b.media_type = MEDIA_AUDIO;
            b.direction = dir;
            b.channel_count = 1;
            put_w_text(&mut b.name, "Side-chain");
            b.bus_type = BUS_AUX;
            b.flags = 0;
            K_RESULT_OK
        }
        _ => K_INVALID_ARGUMENT,
    }
}

unsafe extern "system" fn comp_routing_info(
    _this: *mut c_void,
    _i: *mut RoutingInfo,
    _o: *mut RoutingInfo,
) -> i32 {
    K_NOT_IMPLEMENTED
}

unsafe extern "system" fn comp_activate_bus(
    this: *mut c_void,
    media: i32,
    dir: i32,
    index: i32,
    on: u8,
) -> i32 {
    // SAFETY: called through the component.
    let c = unsafe { comp(this) };
    c.shared.note(format!(
        "component.activateBus({media},{dir},{index},{})",
        on != 0
    ));
    K_RESULT_OK
}

unsafe extern "system" fn comp_set_active(this: *mut c_void, on: u8) -> i32 {
    // SAFETY: called through the component.
    let c = unsafe { comp(this) };
    c.shared.note(format!("component.setActive({})", on != 0));
    if on != 0 && c.shared.cfg.fail_activate {
        return K_INTERNAL_ERROR;
    }
    c.active.store(on != 0, Ordering::Release);
    K_RESULT_OK
}

unsafe extern "system" fn comp_set_state(this: *mut c_void, s: *mut c_void) -> i32 {
    // SAFETY: called through the component with a host stream.
    let c = unsafe { comp(this) };
    let mut b = [0u8; 20];
    // SAFETY: as above.
    if !unsafe { stream_get(s, &mut b) } {
        return K_RESULT_FALSE;
    }
    let Some((g, i)) = decode_state(&b) else {
        return K_RESULT_FALSE;
    };
    f64_store(&c.gain, g);
    f64_store(&c.invert, i);
    c.shared.note(format!("component.setState({g},{i})"));
    K_RESULT_OK
}

unsafe extern "system" fn comp_get_state(this: *mut c_void, s: *mut c_void) -> i32 {
    // SAFETY: called through the component with a host stream.
    let c = unsafe { comp(this) };
    let b = encode_state(f64_load(&c.gain), f64_load(&c.invert));
    c.shared.note("component.getState");
    // SAFETY: as above.
    if unsafe { stream_put(s, &b) } {
        K_RESULT_OK
    } else {
        K_RESULT_FALSE
    }
}

unsafe extern "system" fn proc_set_arrangements(
    this: *mut c_void,
    ins: *mut u64,
    n_in: i32,
    outs: *mut u64,
    n_out: i32,
) -> i32 {
    // SAFETY: called through the processor; the arrays hold the counts given.
    let c = unsafe { comp_of_proc(this) };
    let want_in = 1 + usize::from(c.shared.cfg.sidechain);
    let read = |p: *mut u64, n: i32| -> Vec<u64> {
        if p.is_null() || n <= 0 {
            return Vec::new();
        }
        // SAFETY: as above.
        unsafe { std::slice::from_raw_parts(p, n as usize) }.to_vec()
    };
    let (ins, outs) = (read(ins, n_in), read(outs, n_out));
    let ok = ins.len() == want_in
        && outs.len() == 1
        && ins[0] == outs[0]
        && c.shared.cfg.arrangements.contains(&ins[0]);
    c.shared.note(format!(
        "processor.setBusArrangements({ins:X?},{outs:X?})={}",
        if ok { "true" } else { "false" }
    ));
    if !ok {
        return K_RESULT_FALSE;
    }
    c.arrangement.store(ins[0], Ordering::Release);
    K_RESULT_TRUE
}

unsafe extern "system" fn proc_get_arrangement(
    this: *mut c_void,
    dir: i32,
    index: i32,
    arr: *mut u64,
) -> i32 {
    // SAFETY: called through the processor.
    let c = unsafe { comp_of_proc(this) };
    if arr.is_null() {
        return K_INVALID_ARGUMENT;
    }
    let v = match (dir, index) {
        (DIR_INPUT | DIR_OUTPUT, 0) => c.arrangement.load(Ordering::Acquire),
        (DIR_INPUT, 1) if c.shared.cfg.sidechain => speaker::MONO,
        _ => return K_INVALID_ARGUMENT,
    };
    // SAFETY: a writable out value.
    unsafe { *arr = v };
    K_RESULT_OK
}

unsafe extern "system" fn proc_can_size(this: *mut c_void, size: i32) -> i32 {
    // SAFETY: called through the processor.
    let c = unsafe { comp_of_proc(this) };
    match size {
        SAMPLE_32 if !c.shared.cfg.sample64_only => K_RESULT_TRUE,
        SAMPLE_64 => K_RESULT_TRUE,
        _ => K_RESULT_FALSE,
    }
}

unsafe extern "system" fn proc_latency(this: *mut c_void) -> u32 {
    // SAFETY: called through the processor.
    unsafe { comp_of_proc(this) }.shared.cfg.latency
}

unsafe extern "system" fn proc_tail(_this: *mut c_void) -> u32 {
    0
}

unsafe extern "system" fn proc_setup(this: *mut c_void, setup: *mut ProcessSetup) -> i32 {
    // SAFETY: called through the processor with a readable struct.
    let c = unsafe { comp_of_proc(this) };
    if setup.is_null() {
        return K_INVALID_ARGUMENT;
    }
    // SAFETY: as above.
    let s = unsafe { *setup };
    c.shared.note(format!(
        "processor.setupProcessing({},{},{},{})",
        s.process_mode, s.symbolic_sample_size, s.max_samples_per_block, s.sample_rate
    ));
    if c.shared.cfg.fail_setup || c.active.load(Ordering::Acquire) {
        // setupProcessing on an active component is a host error.
        return K_INTERNAL_ERROR;
    }
    c.max_block
        .store(s.max_samples_per_block, Ordering::Release);
    K_RESULT_OK
}

unsafe extern "system" fn proc_set_processing(this: *mut c_void, on: u8) -> i32 {
    // SAFETY: called through the processor.
    let c = unsafe { comp_of_proc(this) };
    c.processing.store(on != 0, Ordering::Release);
    K_RESULT_OK
}

/// Applies the last point of each input parameter queue.
///
/// # Safety
/// `changes` must be null or a live `IParameterChanges`.
unsafe fn apply_changes(c: &CompObj, changes: *mut c_void) -> bool {
    if changes.is_null() {
        return false;
    }
    let mut any = false;
    // SAFETY: per the contract; the queues it returns are live for the call.
    unsafe {
        let vt = &**(changes as *const *const IParameterChangesVtbl);
        let n = (vt.get_parameter_count)(changes);
        for i in 0..n {
            let q = (vt.get_parameter_data)(changes, i);
            if q.is_null() {
                continue;
            }
            let qv = &**(q as *const *const IParamValueQueueVtbl);
            let id = (qv.get_parameter_id)(q);
            let points = (qv.get_point_count)(q);
            if points <= 0 {
                continue;
            }
            let (mut off, mut v) = (0i32, 0f64);
            if (qv.get_point)(q, points - 1, &mut off, &mut v) != K_RESULT_OK {
                continue;
            }
            any = true;
            match id {
                PARAM_GAIN => f64_store(&c.gain, v.clamp(0.0, 1.0)),
                PARAM_INVERT => f64_store(&c.invert, v.clamp(0.0, 1.0)),
                _ => {}
            }
        }
    }
    any
}

unsafe extern "system" fn proc_process(this: *mut c_void, data: *mut ProcessData) -> i32 {
    // SAFETY: called through the processor.
    let c = unsafe { comp_of_proc(this) };
    if data.is_null() {
        return K_INVALID_ARGUMENT;
    }
    // SAFETY: the host's process data for this call.
    let d = unsafe { &mut *data };
    let calls = c.shared.process_calls.fetch_add(1, Ordering::AcqRel) + 1;
    if c.shared.cfg.fail_process_after.is_some_and(|k| calls > k) {
        return K_INTERNAL_ERROR;
    }
    // SAFETY: the host's parameter changes or null.
    if unsafe { apply_changes(c, d.input_parameter_changes) } {
        c.shared.param_blocks.fetch_add(1, Ordering::AcqRel);
    }
    if d.num_samples == 0 {
        return K_RESULT_OK;
    }
    if !c.active.load(Ordering::Acquire) || !c.processing.load(Ordering::Acquire) {
        return K_NOT_INITIALIZED;
    }
    let want_in = 1 + i32::from(c.shared.cfg.sidechain);
    if d.num_inputs != want_in || d.num_outputs != 1 || d.inputs.is_null() || d.outputs.is_null() {
        return K_INVALID_ARGUMENT;
    }
    if d.num_samples > c.max_block.load(Ordering::Acquire) || d.symbolic_sample_size != SAMPLE_32 {
        return K_INVALID_ARGUMENT;
    }
    let ch = speaker::channels(c.arrangement.load(Ordering::Acquire));
    // SAFETY: the host gives `num_inputs` / `num_outputs` buses.
    let (inb, outb) = unsafe { (&*d.inputs, &mut *d.outputs) };
    if inb.num_channels as usize != ch || outb.num_channels as usize != ch {
        return K_INVALID_ARGUMENT;
    }
    if c.shared.cfg.sidechain {
        // SAFETY: the second input bus exists (checked above).
        let aux = unsafe { &*d.inputs.add(1) };
        if aux.num_channels != 1 || aux.channel_buffers32.is_null() {
            return K_INVALID_ARGUMENT;
        }
    }
    let g = (2.0 * f64_load(&c.gain)) as f32;
    let g = if f64_load(&c.invert) >= 0.5 { -g } else { g };
    let n = d.num_samples as usize;
    let mut peak = 0f32;
    for k in 0..ch {
        // SAFETY: `ch` channel pointers per bus, each with `n` samples (input and
        // output may be the same buffer: read before write per sample).
        unsafe {
            let src = *inb.channel_buffers32.add(k);
            let dst = *outb.channel_buffers32.add(k);
            if src.is_null() || dst.is_null() {
                return K_INVALID_ARGUMENT;
            }
            for i in 0..n {
                let x = *src.add(i);
                let y = if c.shared.cfg.nonfinite && i % 2 == 0 {
                    if i % 4 == 0 {
                        f32::NAN
                    } else {
                        f32::INFINITY
                    }
                } else {
                    x * g
                };
                *dst.add(i) = y;
                if y.is_finite() {
                    peak = peak.max(y.abs());
                }
            }
        }
    }
    outb.silence_flags = 0;
    if !d.output_parameter_changes.is_null() {
        // SAFETY: the host's output changes, live for the call.
        unsafe {
            let oc = d.output_parameter_changes;
            let vt = &**(oc as *const *const IParameterChangesVtbl);
            let mut idx = 0;
            let q = (vt.add_parameter_data)(oc, &PARAM_METER, &mut idx);
            if !q.is_null() {
                let qv = &**(q as *const *const IParamValueQueueVtbl);
                (qv.add_point)(q, 0, f64::from(peak.min(1.0)), &mut idx);
            }
        }
    }
    K_RESULT_OK
}

// ---- the controller (IEditController + IConnectionPoint) ----------------------------------------

#[repr(C)]
struct CtrlObj {
    ctrl: &'static IEditControllerVtbl,
    cp: &'static IConnectionPointVtbl,
    refs: AtomicI32,
    shared: Arc<Shared>,
    gain: AtomicU64,
    invert: AtomicU64,
    meter: AtomicU64,
    /// Part of the controller's own state (an editor setting, say).
    ui_value: AtomicU64,
    handler: AtomicPtr<c_void>,
    peer: AtomicPtr<c_void>,
}

static CTRL_VTBL: IEditControllerVtbl = IEditControllerVtbl {
    base: IPluginBaseVtbl {
        base: FUnknownVtbl {
            query_interface: ctrl_query,
            add_ref: ctrl_add_ref,
            release: ctrl_release,
        },
        initialize: ctrl_initialize,
        terminate: ctrl_terminate,
    },
    set_component_state: ctrl_set_component_state,
    set_state: ctrl_set_state,
    get_state: ctrl_get_state,
    get_parameter_count: ctrl_param_count,
    get_parameter_info: ctrl_param_info,
    get_param_string_by_value: ctrl_param_string,
    get_param_value_by_string: ctrl_param_value,
    normalized_param_to_plain: ctrl_to_plain,
    plain_param_to_normalized: ctrl_to_normalized,
    get_param_normalized: ctrl_get_param,
    set_param_normalized: ctrl_set_param,
    set_component_handler: ctrl_set_handler,
    create_view: ctrl_create_view,
};

static CTRL_CP_VTBL: IConnectionPointVtbl = IConnectionPointVtbl {
    base: FUnknownVtbl {
        query_interface: kcp_query,
        add_ref: kcp_add_ref,
        release: kcp_release,
    },
    connect: kcp_connect,
    disconnect: kcp_disconnect,
    notify: ccp_notify,
};

const CTRL_CP_OFFSET: usize = std::mem::offset_of!(CtrlObj, cp);

fn new_controller(shared: Arc<Shared>) -> *mut c_void {
    shared.live.fetch_add(1, Ordering::AcqRel);
    let obj = Box::new(CtrlObj {
        ctrl: &CTRL_VTBL,
        cp: &CTRL_CP_VTBL,
        refs: AtomicI32::new(1),
        shared,
        gain: AtomicU64::new(0.5f64.to_bits()),
        invert: AtomicU64::new(0f64.to_bits()),
        meter: AtomicU64::new(0f64.to_bits()),
        ui_value: AtomicU64::new(0f64.to_bits()),
        handler: AtomicPtr::new(std::ptr::null_mut()),
        peer: AtomicPtr::new(std::ptr::null_mut()),
    });
    Box::leak(obj) as *mut CtrlObj as *mut c_void
}

/// # Safety
/// `this` must point at the `ctrl` field of a live [`CtrlObj`].
unsafe fn ctl<'a>(this: *mut c_void) -> &'a CtrlObj {
    // SAFETY: per the contract (offset 0).
    unsafe { &*(this as *const CtrlObj) }
}

/// # Safety
/// `this` must point at the `cp` field of a live [`CtrlObj`].
unsafe fn ctl_of_cp<'a>(this: *mut c_void) -> &'a CtrlObj {
    // SAFETY: per the contract.
    unsafe { &*((this as *const u8).sub(CTRL_CP_OFFSET) as *const CtrlObj) }
}

/// # Safety
/// As [`comp_qi`].
unsafe fn ctrl_qi(k: &CtrlObj, iid: *const u8, out: *mut *mut c_void) -> i32 {
    let base = k as *const CtrlObj as *mut u8;
    // SAFETY: per the contract.
    unsafe {
        let p = match iid_of(iid) {
            Some(t) if t == IID_FUNKNOWN || t == IID_IEDIT_CONTROLLER || t == IID_IPLUGIN_BASE => {
                base
            }
            Some(t) if t == IID_ICONNECTION_POINT => base.add(CTRL_CP_OFFSET),
            _ => {
                put_out(out, std::ptr::null_mut());
                return K_NO_INTERFACE;
            }
        };
        k.refs.fetch_add(1, Ordering::AcqRel);
        put_out(out, p.cast());
    }
    K_RESULT_OK
}

/// # Safety
/// `k` must be live; the last release frees it.
unsafe fn ctrl_unref(k: &CtrlObj) -> u32 {
    let left = k.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        k.shared.live.fetch_sub(1, Ordering::AcqRel);
        // SAFETY: references the object holds, then its box, freed once.
        unsafe {
            release_raw(k.handler.swap(std::ptr::null_mut(), Ordering::AcqRel));
            release_raw(k.peer.swap(std::ptr::null_mut(), Ordering::AcqRel));
            drop(Box::from_raw(k as *const CtrlObj as *mut CtrlObj));
        }
    }
    left.max(0) as u32
}

unsafe extern "system" fn ctrl_query(
    this: *mut c_void,
    iid: *const u8,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: called through the controller.
    unsafe { ctrl_qi(ctl(this), iid, out) }
}

unsafe extern "system" fn ctrl_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: called through the controller.
    (unsafe { ctl(this) }.refs.fetch_add(1, Ordering::AcqRel) + 1) as u32
}

unsafe extern "system" fn ctrl_release(this: *mut c_void) -> u32 {
    // SAFETY: called through the controller.
    unsafe { ctrl_unref(ctl(this)) }
}

unsafe extern "system" fn kcp_query(
    this: *mut c_void,
    iid: *const u8,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: called through the controller's connection point.
    unsafe { ctrl_qi(ctl_of_cp(this), iid, out) }
}

unsafe extern "system" fn kcp_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: as above.
    (unsafe { ctl_of_cp(this) }
        .refs
        .fetch_add(1, Ordering::AcqRel)
        + 1) as u32
}

unsafe extern "system" fn kcp_release(this: *mut c_void) -> u32 {
    // SAFETY: as above.
    unsafe { ctrl_unref(ctl_of_cp(this)) }
}

unsafe extern "system" fn kcp_connect(this: *mut c_void, other: *mut c_void) -> i32 {
    // SAFETY: as above, with a peer or null.
    unsafe {
        let k = ctl_of_cp(this);
        cp_connect(&k.peer, &k.shared, "controller", other)
    }
}

unsafe extern "system" fn kcp_disconnect(this: *mut c_void, other: *mut c_void) -> i32 {
    // SAFETY: as above.
    unsafe {
        let k = ctl_of_cp(this);
        cp_disconnect(&k.peer, &k.shared, "controller", other)
    }
}

unsafe extern "system" fn ctrl_initialize(this: *mut c_void, ctx: *mut c_void) -> i32 {
    // SAFETY: called through the controller.
    let k = unsafe { ctl(this) };
    k.shared
        .note(format!("controller.initialize({})", host_name_of(ctx)));
    K_RESULT_OK
}

unsafe extern "system" fn ctrl_terminate(this: *mut c_void) -> i32 {
    // SAFETY: called through the controller.
    let k = unsafe { ctl(this) };
    k.shared.note("controller.terminate");
    K_RESULT_OK
}

unsafe extern "system" fn ctrl_set_component_state(this: *mut c_void, s: *mut c_void) -> i32 {
    // SAFETY: called through the controller with a host stream.
    let k = unsafe { ctl(this) };
    let mut b = [0u8; 20];
    // SAFETY: as above.
    if !unsafe { stream_get(s, &mut b) } {
        return K_RESULT_FALSE;
    }
    let Some((g, i)) = decode_state(&b) else {
        return K_RESULT_FALSE;
    };
    f64_store(&k.gain, g);
    f64_store(&k.invert, i);
    k.shared
        .note(format!("controller.setComponentState({g},{i})"));
    K_RESULT_OK
}

unsafe extern "system" fn ctrl_set_state(this: *mut c_void, s: *mut c_void) -> i32 {
    // SAFETY: called through the controller with a host stream.
    let k = unsafe { ctl(this) };
    let mut b = [0u8; 12];
    // SAFETY: as above.
    if !unsafe { stream_get(s, &mut b) } || &b[..4] != CTRL_MAGIC {
        return K_RESULT_FALSE;
    }
    let v = f64::from_le_bytes([b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11]]);
    f64_store(&k.ui_value, v);
    k.shared.note(format!("controller.setState({v})"));
    K_RESULT_OK
}

unsafe extern "system" fn ctrl_get_state(this: *mut c_void, s: *mut c_void) -> i32 {
    // SAFETY: called through the controller with a host stream.
    let k = unsafe { ctl(this) };
    let mut b = [0u8; 12];
    b[..4].copy_from_slice(CTRL_MAGIC);
    b[4..].copy_from_slice(&f64_load(&k.ui_value).to_le_bytes());
    // SAFETY: as above.
    if unsafe { stream_put(s, &b) } {
        K_RESULT_OK
    } else {
        K_RESULT_FALSE
    }
}

unsafe extern "system" fn ctrl_param_count(_this: *mut c_void) -> i32 {
    3
}

unsafe extern "system" fn ctrl_param_info(
    _this: *mut c_void,
    index: i32,
    info: *mut ParameterInfo,
) -> i32 {
    if info.is_null() {
        return K_INVALID_ARGUMENT;
    }
    // SAFETY: a writable struct.
    let p = unsafe { &mut *info };
    let (id, title, short, units, steps, def, flags) = match index {
        0 => (PARAM_GAIN, "Gain", "Gain", "dB", 0, 0.5, PARAM_CAN_AUTOMATE),
        1 => (
            PARAM_INVERT,
            "Invert",
            "Inv",
            "",
            1,
            0.0,
            PARAM_CAN_AUTOMATE | PARAM_IS_LIST,
        ),
        2 => (
            PARAM_METER,
            "Peak",
            "Peak",
            "",
            0,
            0.0,
            PARAM_READ_ONLY | PARAM_HIDDEN,
        ),
        _ => return K_INVALID_ARGUMENT,
    };
    p.id = id;
    put_w_text(&mut p.title, title);
    put_w_text(&mut p.short_title, short);
    put_w_text(&mut p.units, units);
    p.step_count = steps;
    p.default_normalized_value = def;
    p.unit_id = 0;
    p.flags = flags;
    K_RESULT_OK
}

/// The text the mock shows for a parameter value.
pub fn value_text(id: u32, v: f64) -> String {
    match id {
        PARAM_GAIN => {
            let lin = 2.0 * v;
            if lin <= 0.0 {
                "-inf dB".into()
            } else {
                format!("{:+.1} dB", 20.0 * lin.log10())
            }
        }
        PARAM_INVERT => if v >= 0.5 { "On" } else { "Off" }.into(),
        _ => format!("{v:.2}"),
    }
}

unsafe extern "system" fn ctrl_param_string(
    _this: *mut c_void,
    id: u32,
    v: f64,
    out: *mut u16,
) -> i32 {
    if out.is_null() || id > PARAM_METER {
        return K_INVALID_ARGUMENT;
    }
    // SAFETY: `String128` is 128 writable units.
    let buf = unsafe { std::slice::from_raw_parts_mut(out, 128) };
    put_w_text(buf, &value_text(id, v));
    K_RESULT_OK
}

unsafe extern "system" fn ctrl_param_value(
    _this: *mut c_void,
    _id: u32,
    _s: *mut u16,
    _v: *mut f64,
) -> i32 {
    K_NOT_IMPLEMENTED
}

unsafe extern "system" fn ctrl_to_plain(_this: *mut c_void, id: u32, v: f64) -> f64 {
    match id {
        PARAM_GAIN => 2.0 * v,
        PARAM_INVERT => v.round(),
        _ => v,
    }
}

unsafe extern "system" fn ctrl_to_normalized(_this: *mut c_void, id: u32, v: f64) -> f64 {
    match id {
        PARAM_GAIN => (v / 2.0).clamp(0.0, 1.0),
        _ => v.clamp(0.0, 1.0),
    }
}

unsafe extern "system" fn ctrl_get_param(this: *mut c_void, id: u32) -> f64 {
    // SAFETY: called through the controller.
    let k = unsafe { ctl(this) };
    match id {
        PARAM_GAIN => f64_load(&k.gain),
        PARAM_INVERT => f64_load(&k.invert),
        PARAM_METER => f64_load(&k.meter),
        _ => 0.0,
    }
}

unsafe extern "system" fn ctrl_set_param(this: *mut c_void, id: u32, v: f64) -> i32 {
    // SAFETY: called through the controller.
    let k = unsafe { ctl(this) };
    let v = v.clamp(0.0, 1.0);
    match id {
        PARAM_GAIN => f64_store(&k.gain, v),
        PARAM_INVERT => f64_store(&k.invert, v),
        PARAM_METER => f64_store(&k.meter, v),
        _ => return K_INVALID_ARGUMENT,
    }
    K_RESULT_OK
}

unsafe extern "system" fn ctrl_set_handler(this: *mut c_void, h: *mut c_void) -> i32 {
    // SAFETY: called through the controller with a live handler or null; the new
    // reference backs the stored pointer.
    unsafe {
        let k = ctl(this);
        if !h.is_null() {
            let vt = &**(h as *const *const FUnknownVtbl);
            (vt.add_ref)(h);
        }
        release_raw(k.handler.swap(h, Ordering::AcqRel));
        // The probe's copy, with a reference of its own.
        if !h.is_null() {
            let vt = &**(h as *const *const FUnknownVtbl);
            (vt.add_ref)(h);
        }
        let old = std::mem::replace(&mut *guard(&k.shared.handler), h as usize);
        release_raw(old as *mut c_void);
        k.shared
            .note(format!("controller.setComponentHandler({})", !h.is_null()));
    }
    K_RESULT_OK
}

unsafe extern "system" fn ctrl_create_view(this: *mut c_void, name: *const u8) -> *mut c_void {
    // SAFETY: called through the controller with a NUL-terminated view type.
    let k = unsafe { ctl(this) };
    if name.is_null() || !k.shared.cfg.editor {
        return std::ptr::null_mut();
    }
    // SAFETY: as above.
    let s = unsafe { std::ffi::CStr::from_ptr(name.cast()) };
    if s.to_bytes() != b"editor" {
        return std::ptr::null_mut();
    }
    k.shared.note("controller.createView(editor)");
    new_view(Arc::clone(&k.shared))
}

/// The mock controller behind `c`, if it is one (its vtable is the mock's).
fn mock_ctrl(c: &Controller) -> Option<&CtrlObj> {
    let p = c.obj().raw();
    // SAFETY: a live object's first field is a vtable pointer; it is compared, and
    // the object is only used as the mock's type when the pointer is the mock's.
    unsafe {
        let vt = *(p as *const *const IEditControllerVtbl);
        std::ptr::eq(vt, &CTRL_VTBL).then(|| ctl(p))
    }
}

/// The plugin's own editor changes parameter `id`: the controller takes the value
/// and tells the host through its component handler (begin, perform, end), as a
/// knob of a real editor would. False if `c` is not the mock or has no handler.
pub fn user_edit(c: &Controller, id: u32, value: f64) -> bool {
    let Some(k) = mock_ctrl(c) else {
        return false;
    };
    // SAFETY: the controller's own method.
    unsafe { ctrl_set_param(k as *const CtrlObj as *mut c_void, id, value) };
    let h = k.handler.load(Ordering::Acquire);
    if h.is_null() {
        return false;
    }
    // SAFETY: the stored handler is live (the controller holds a reference).
    unsafe {
        let vt = &**(h as *const *const IComponentHandlerVtbl);
        (vt.begin_edit)(h, id);
        (vt.perform_edit)(h, id, value);
        (vt.end_edit)(h, id);
    }
    true
}

/// The plugin asks the host to restart (`restartComponent(flags)`).
pub fn restart(c: &Controller, flags: i32) -> bool {
    let Some(k) = mock_ctrl(c) else {
        return false;
    };
    let h = k.handler.load(Ordering::Acquire);
    if h.is_null() {
        return false;
    }
    // SAFETY: as in `user_edit`.
    unsafe {
        let vt = &**(h as *const *const IComponentHandlerVtbl);
        (vt.restart_component)(h, flags) == K_RESULT_OK
    }
}

/// The controller's own state value (set by `setState`, see [`set_ui_value`]).
pub fn ui_value(c: &Controller) -> Option<f64> {
    mock_ctrl(c).map(|k| f64_load(&k.ui_value))
}

pub fn set_ui_value(c: &Controller, v: f64) -> bool {
    mock_ctrl(c).map(|k| f64_store(&k.ui_value, v)).is_some()
}

// ---- the view -----------------------------------------------------------------------------------

#[repr(C)]
struct ViewObj {
    vtbl: &'static IPlugViewVtbl,
    refs: AtomicI32,
    shared: Arc<Shared>,
    size: Mutex<ViewRect>,
    parent: AtomicPtr<c_void>,
    frame: AtomicPtr<c_void>,
}

static VIEW_VTBL: IPlugViewVtbl = IPlugViewVtbl {
    base: FUnknownVtbl {
        query_interface: view_query,
        add_ref: view_add_ref,
        release: view_release,
    },
    is_platform_type_supported: view_supported,
    attached: view_attached,
    removed: view_removed,
    on_wheel: view_wheel,
    on_key_down: view_key,
    on_key_up: view_key,
    get_size: view_get_size,
    on_size: view_on_size,
    on_focus: view_focus,
    set_frame: view_set_frame,
    can_resize: view_can_resize,
    check_size_constraint: view_constrain,
};

fn new_view(shared: Arc<Shared>) -> *mut c_void {
    shared.live.fetch_add(1, Ordering::AcqRel);
    let (w, h) = shared.cfg.editor_size;
    let obj = Box::new(ViewObj {
        vtbl: &VIEW_VTBL,
        refs: AtomicI32::new(1),
        shared,
        size: Mutex::new(ViewRect::sized(w, h)),
        parent: AtomicPtr::new(std::ptr::null_mut()),
        frame: AtomicPtr::new(std::ptr::null_mut()),
    });
    Box::leak(obj) as *mut ViewObj as *mut c_void
}

/// # Safety
/// `this` must be a live [`ViewObj`].
unsafe fn vw<'a>(this: *mut c_void) -> &'a ViewObj {
    // SAFETY: per the contract.
    unsafe { &*(this as *const ViewObj) }
}

unsafe extern "system" fn view_query(
    this: *mut c_void,
    iid: *const u8,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: a live view, a 16-byte id and a writable out pointer.
    unsafe {
        if iid_is(iid, &[IID_FUNKNOWN, IID_IPLUG_VIEW]) {
            view_add_ref(this);
            put_out(out, this);
            return K_RESULT_OK;
        }
        put_out(out, std::ptr::null_mut());
    }
    K_NO_INTERFACE
}

unsafe extern "system" fn view_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: a live view.
    (unsafe { vw(this) }.refs.fetch_add(1, Ordering::AcqRel) + 1) as u32
}

unsafe extern "system" fn view_release(this: *mut c_void) -> u32 {
    // SAFETY: a live view.
    let v = unsafe { vw(this) };
    let left = v.refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        v.shared.live.fetch_sub(1, Ordering::AcqRel);
        // SAFETY: the frame reference it holds, then its box, freed once.
        unsafe {
            release_raw(v.frame.swap(std::ptr::null_mut(), Ordering::AcqRel));
            drop(Box::from_raw(this as *mut ViewObj));
        }
    }
    left.max(0) as u32
}

unsafe extern "system" fn view_supported(_this: *mut c_void, t: *const u8) -> i32 {
    if t.is_null() {
        return K_INVALID_ARGUMENT;
    }
    // SAFETY: a NUL-terminated platform name.
    let s = unsafe { std::ffi::CStr::from_ptr(t.cast()) };
    if s.to_bytes() == b"HWND" {
        K_RESULT_TRUE
    } else {
        K_RESULT_FALSE
    }
}

unsafe extern "system" fn view_attached(
    this: *mut c_void,
    parent: *mut c_void,
    _t: *const u8,
) -> i32 {
    // SAFETY: a live view.
    let v = unsafe { vw(this) };
    if parent.is_null() {
        return K_INVALID_ARGUMENT;
    }
    v.parent.store(parent, Ordering::Release);
    v.shared.note("view.attached");
    K_RESULT_OK
}

unsafe extern "system" fn view_removed(this: *mut c_void) -> i32 {
    // SAFETY: a live view.
    let v = unsafe { vw(this) };
    v.parent.store(std::ptr::null_mut(), Ordering::Release);
    v.shared.note("view.removed");
    K_RESULT_OK
}

unsafe extern "system" fn view_wheel(_this: *mut c_void, _d: f32) -> i32 {
    K_RESULT_FALSE
}

unsafe extern "system" fn view_key(_this: *mut c_void, _k: u16, _c: i16, _m: i16) -> i32 {
    K_RESULT_FALSE
}

unsafe extern "system" fn view_get_size(this: *mut c_void, r: *mut ViewRect) -> i32 {
    if r.is_null() {
        return K_INVALID_ARGUMENT;
    }
    // SAFETY: a live view and a writable rect.
    unsafe { *r = *guard(&vw(this).size) };
    K_RESULT_OK
}

unsafe extern "system" fn view_on_size(this: *mut c_void, r: *mut ViewRect) -> i32 {
    if r.is_null() {
        return K_INVALID_ARGUMENT;
    }
    // SAFETY: a live view and a readable rect.
    unsafe {
        let v = vw(this);
        *guard(&v.size) = *r;
        v.shared
            .note(format!("view.onSize({}x{})", (*r).width(), (*r).height()));
    }
    K_RESULT_OK
}

unsafe extern "system" fn view_focus(_this: *mut c_void, _on: u8) -> i32 {
    K_RESULT_OK
}

unsafe extern "system" fn view_set_frame(this: *mut c_void, frame: *mut c_void) -> i32 {
    // SAFETY: a live view; the frame is live or null and the new reference backs
    // the stored pointer.
    unsafe {
        let v = vw(this);
        if !frame.is_null() {
            let vt = &**(frame as *const *const FUnknownVtbl);
            (vt.add_ref)(frame);
        }
        release_raw(v.frame.swap(frame, Ordering::AcqRel));
    }
    K_RESULT_OK
}

unsafe extern "system" fn view_can_resize(this: *mut c_void) -> i32 {
    // SAFETY: a live view.
    if unsafe { vw(this) }.shared.cfg.resizable {
        K_RESULT_TRUE
    } else {
        K_RESULT_FALSE
    }
}

unsafe extern "system" fn view_constrain(_this: *mut c_void, r: *mut ViewRect) -> i32 {
    if r.is_null() {
        return K_INVALID_ARGUMENT;
    }
    // SAFETY: a writable rect: at least 200 × 100.
    unsafe {
        let mut c = *r;
        c.right = c.left + c.width().max(200);
        c.bottom = c.top + c.height().max(100);
        *r = c;
    }
    K_RESULT_TRUE
}

/// The view asks its frame for a new size (`IPlugFrame::resizeView`), as an
/// editor that changes its own size would.
pub fn request_resize(view: &View, w: i32, h: i32) -> TResult {
    let p = view.0.raw();
    // SAFETY: the view's first field is its vtable pointer, compared before use;
    // the stored frame is live (the view holds a reference).
    unsafe {
        let vt = *(p as *const *const IPlugViewVtbl);
        if !std::ptr::eq(vt, &VIEW_VTBL) {
            return K_INVALID_ARGUMENT;
        }
        let v = vw(p);
        let f = v.frame.load(Ordering::Acquire);
        if f.is_null() {
            return K_NOT_INITIALIZED;
        }
        let fv = &**(f as *const *const IPlugFrameVtbl);
        let mut r = ViewRect::sized(w, h);
        (fv.resize_view)(f, p, &mut r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_factory_lists_its_classes_through_every_version() {
        let (m, probe) = module(MockConfig::default());
        let f = m.factory();
        assert_eq!(f.vendor(), "Lorem Tests");
        let classes = f.classes();
        assert_eq!(classes.len(), 3);
        assert_eq!(classes[0].cid, CID_GAIN);
        assert_eq!(classes[0].name, "Mock Gain");
        assert_eq!(classes[0].sub_categories, "Fx|Tools");
        assert_eq!(classes[0].vendor, "Lorem Tests");
        assert_eq!(classes[0].version, "1.2.0");
        assert!(classes[0].is_effect());
        assert!(!classes[1].is_effect(), "the controller");
        assert!(!classes[2].is_effect(), "the instrument");
        assert!(probe
            .log()
            .iter()
            .any(|l| l == "factory.setHostContext(true)"));
        drop(m);
        assert_eq!(probe.live(), 0);
    }

    #[test]
    fn components_answer_their_interfaces_with_one_identity() {
        let (m, probe) = module(MockConfig::default());
        let obj = m.factory().create(&CID_GAIN, &IID_ICOMPONENT).unwrap();
        let comp = Component::new(obj);
        let proc_ = comp.processor().unwrap();
        assert!(comp.obj().same_object(&proc_.0));
        assert!(comp.connection_point().is_some());
        assert!(comp.as_controller().is_none());
        assert!(m.factory().create(&CID_SYNTH, &IID_ICOMPONENT).is_err());
        assert_eq!(probe.live(), 2, "factory and component");
        drop(proc_);
        drop(comp);
        drop(m);
        assert_eq!(probe.live(), 0);
    }

    #[test]
    fn user_edits_reach_the_component_handler() {
        struct Sink(Mutex<Vec<String>>);
        impl HandlerSink for Sink {
            fn begin_edit(&self, id: u32) {
                guard(&self.0).push(format!("begin {id}"));
            }
            fn perform_edit(&self, id: u32, value: f64) {
                guard(&self.0).push(format!("perform {id} {value}"));
            }
            fn end_edit(&self, id: u32) {
                guard(&self.0).push(format!("end {id}"));
            }
            fn restart(&self, flags: i32) {
                guard(&self.0).push(format!("restart {flags}"));
            }
        }
        let (m, probe) = module(MockConfig::default());
        let ctrl = Controller::new(
            m.factory()
                .create(&CID_GAIN_CONTROLLER, &IID_IEDIT_CONTROLLER)
                .unwrap(),
        );
        ctrl.initialize().unwrap();
        let sink = Arc::new(Sink(Mutex::new(Vec::new())));
        let h = Handler::new(sink.clone());
        ctrl.set_handler(Some(&h)).unwrap();
        assert!(user_edit(&ctrl, PARAM_GAIN, 0.25));
        assert!(restart(&ctrl, RESTART_LATENCY_CHANGED));
        assert_eq!(ctrl.param_normalized(PARAM_GAIN), 0.25);
        assert_eq!(
            *guard(&sink.0),
            ["begin 0", "perform 0 0.25", "end 0", "restart 8"]
        );
        assert_eq!(ctrl.param_text(PARAM_GAIN, 0.5).as_deref(), Some("+0.0 dB"));
        assert_eq!(ctrl.param_text(PARAM_INVERT, 1.0).as_deref(), Some("On"));
        let p = ctrl.param_info(2).unwrap();
        assert_ne!(p.flags & PARAM_HIDDEN, 0);
        ctrl.set_handler(None).unwrap();
        ctrl.terminate().unwrap();
        drop(h);
        drop(ctrl);
        drop(m);
        assert_eq!(probe.live(), 0);
    }

    #[test]
    fn views_resize_through_their_frame_only_when_attached() {
        let cfg = MockConfig {
            editor: true,
            ..MockConfig::default()
        };
        let (m, probe) = module(cfg);
        let ctrl = Controller::new(
            m.factory()
                .create(&CID_GAIN_CONTROLLER, &IID_IEDIT_CONTROLLER)
                .unwrap(),
        );
        let view = ctrl.create_editor().unwrap();
        assert!(view.supports_hwnd());
        assert_eq!(view.size().unwrap(), ViewRect::sized(420, 240));
        assert!(!view.can_resize());
        assert_eq!(
            view.constrain(ViewRect::sized(10, 10)),
            ViewRect::sized(200, 100)
        );
        assert_eq!(request_resize(&view, 500, 300), K_NOT_INITIALIZED);
        drop(view);
        drop(ctrl);
        drop(m);
        assert_eq!(probe.live(), 0);
    }

    #[test]
    fn the_entry_point_path_makes_a_module() {
        let m = Module::from_entry(get_plugin_factory).unwrap();
        assert_eq!(m.factory().count(), 3);
    }
}

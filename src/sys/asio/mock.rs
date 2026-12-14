//! A fake ASIO driver for tests (Faz 34): a Rust object with the `IASIO` vtable and
//! calling convention of a real driver, reached through the same [`Driver`] wrapper
//! and callbacks. It plays nothing: the host fills buffers it owns, which tests read
//! back. Buffer switches come from [`Mock::switch`] or, with [`Config::period`],
//! from a thread of its own after `start`, like a real driver's.
//!
//! The callback slot is process-wide, so tests that create buffers hold [`lock`].

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use super::*;

static TEST_LOCK: Mutex<()> = Mutex::new(());

/// Serialises the tests that use the callback slot.
pub fn lock() -> MutexGuard<'static, ()> {
    TEST_LOCK.lock().unwrap_or_else(PoisonError::into_inner)
}

fn guard<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the fake driver offers.
#[derive(Clone, Debug)]
pub struct Config {
    pub name: &'static str,
    pub inputs: i32,
    pub outputs: i32,
    /// PCM rates `canSampleRate` accepts.
    pub rates: Vec<f64>,
    /// The rate before anything is set.
    pub rate: f64,
    pub sample_type: SampleType,
    /// DSD mode (`kAsioSetIoFormat`): its rates and sample type; `None`: PCM only.
    pub dsd: Option<(Vec<f64>, SampleType)>,
    pub buffer: BufferSize,
    pub latency: (i32, i32),
    /// `outputReady` returns ASE_OK.
    pub post_output: bool,
    /// `init` fails with this message.
    pub init_error: Option<&'static str>,
    /// `createBuffers` / `start` fail with this code.
    pub create_error: Option<i32>,
    pub start_error: Option<i32>,
    /// Buffer switches from a thread this often while started.
    pub period: Option<Duration>,
}

impl Default for Config {
    fn default() -> Config {
        Config {
            name: "Mock ASIO",
            inputs: 2,
            outputs: 8,
            rates: vec![44100.0, 48000.0, 88200.0, 96000.0, 176400.0, 192000.0],
            rate: 48000.0,
            sample_type: SampleType::Int32Lsb,
            dsd: None,
            buffer: BufferSize {
                min: 64,
                max: 2048,
                preferred: 256,
                granularity: -1,
            },
            latency: (300, 320),
            post_output: true,
            init_error: None,
            create_error: None,
            start_error: None,
            period: None,
        }
    }
}

struct State {
    cfg: Mutex<Config>,
    log: Mutex<Vec<String>>,
    rate: Mutex<f64>,
    dsd: AtomicBool,
    /// Per channel: both halves.
    buffers: Mutex<Vec<[Box<[u8]>; 2]>>,
    /// The host's `ASIOCallbacks` (address).
    callbacks: AtomicUsize,
    time_info: AtomicBool,
    running: AtomicBool,
    thread: Mutex<Option<JoinHandle<()>>>,
    switches: AtomicU64,
    ready: AtomicU64,
    objects: AtomicU32,
}

impl State {
    fn note(&self, s: impl Into<String>) {
        guard(&self.log).push(s.into());
    }

    fn sample_type(&self) -> SampleType {
        let cfg = guard(&self.cfg);
        match (&cfg.dsd, self.dsd.load(Ordering::SeqCst)) {
            (Some((_, t)), true) => *t,
            _ => cfg.sample_type,
        }
    }

    fn accepts(&self, rate: f64) -> bool {
        let cfg = guard(&self.cfg);
        match (&cfg.dsd, self.dsd.load(Ordering::SeqCst)) {
            (Some((rates, _)), true) => rates.contains(&rate),
            _ => cfg.rates.contains(&rate),
        }
    }

    fn callbacks(&self) -> Option<AsioCallbacks> {
        let p = self.callbacks.load(Ordering::SeqCst) as *const AsioCallbacks;
        if p.is_null() {
            return None;
        }
        // SAFETY: the host's callbacks are a static (`CALLBACKS`); copied by value.
        Some(unsafe { std::ptr::read_unaligned(p) })
    }

    fn switch(&self, index: i32) {
        let Some(cb) = self.callbacks() else {
            return;
        };
        self.switches.fetch_add(1, Ordering::SeqCst);
        if self.time_info.load(Ordering::SeqCst) {
            // SAFETY: an all-zero `ASIOTime` is valid (plain numbers).
            let mut t: AsioTime = unsafe { std::mem::zeroed() };
            let back = (cb.buffer_switch_time_info)(&mut t, index, 1);
            debug_assert_eq!(back, &mut t as *mut AsioTime);
        } else {
            (cb.buffer_switch)(index, 1);
        }
    }
}

/// The test's handle on a fake driver.
#[derive(Clone)]
pub struct Mock(Arc<State>);

#[repr(C)]
struct Object {
    vtbl: &'static IAsioVtbl,
    refs: AtomicU32,
    state: Arc<State>,
}

/// The object behind `this`.
///
/// # Safety
/// `this` must be a live [`Object`] made by [`Mock::driver`].
unsafe fn obj<'a>(this: *mut c_void) -> &'a Object {
    // SAFETY: per the contract.
    unsafe { &*(this as *const Object) }
}

/// Copies `s` with a NUL into the driver-provided buffer `dst` of `cap` bytes.
///
/// # Safety
/// `dst` must be writable for `cap` bytes.
unsafe fn put_text(dst: *mut u8, cap: usize, s: &str) {
    let n = s.len().min(cap - 1);
    // SAFETY: per the contract; `n + 1 <= cap`.
    unsafe {
        std::ptr::copy_nonoverlapping(s.as_ptr(), dst, n);
        *dst.add(n) = 0;
    }
}

unsafe extern "system" fn query_interface(
    _this: *mut c_void,
    _iid: *const GUID,
    out: *mut *mut c_void,
) -> i32 {
    if !out.is_null() {
        // SAFETY: the caller passes a writable out pointer.
        unsafe { *out = std::ptr::null_mut() };
    }
    0x8000_4002_u32 as i32 // E_NOINTERFACE
}

unsafe extern "system" fn add_ref(this: *mut c_void) -> u32 {
    // SAFETY: called on a live mock object.
    unsafe { obj(this) }.refs.fetch_add(1, Ordering::SeqCst) + 1
}

unsafe extern "system" fn release(this: *mut c_void) -> u32 {
    // SAFETY: called on a live mock object.
    let o = unsafe { obj(this) };
    let left = o.refs.fetch_sub(1, Ordering::SeqCst) - 1;
    if left == 0 {
        o.state.note("release");
        o.state.objects.fetch_sub(1, Ordering::SeqCst);
        // SAFETY: the last reference: the box made by `Mock::driver` is freed once.
        drop(unsafe { Box::from_raw(this as *mut Object) });
    }
    left
}

asio_method! {
    fn init(this, _sys: *mut c_void) -> i32 {
        // SAFETY: called on a live mock object.
        let s = &unsafe { obj(this) }.state;
        s.note("init");
        i32::from(guard(&s.cfg).init_error.is_none())
    }
}

asio_method! {
    fn get_driver_name(this, name: *mut u8) -> () {
        // SAFETY: called on a live mock object.
        let s = &unsafe { obj(this) }.state;
        let n = guard(&s.cfg).name;
        // SAFETY: the SDK's name buffer holds 32 bytes.
        unsafe { put_text(name, 32, n) };
    }
}

asio_method! {
    fn get_driver_version(_this) -> i32 {
        1
    }
}

asio_method! {
    fn get_error_message(this, text: *mut u8) -> () {
        // SAFETY: called on a live mock object.
        let s = &unsafe { obj(this) }.state;
        let e = guard(&s.cfg).init_error.unwrap_or("");
        // SAFETY: the SDK's message buffer holds 124 bytes.
        unsafe { put_text(text, 124, e) };
    }
}

asio_method! {
    fn start(this) -> i32 {
        // SAFETY: called on a live mock object.
        let s = &unsafe { obj(this) }.state;
        s.note("start");
        let (err, period) = {
            let c = guard(&s.cfg);
            (c.start_error, c.period)
        };
        if let Some(e) = err {
            return e;
        }
        s.running.store(true, Ordering::SeqCst);
        if let Some(p) = period {
            let st = Arc::clone(s);
            *guard(&s.thread) = Some(std::thread::spawn(move || {
                let mut i = 0;
                while st.running.load(Ordering::SeqCst) {
                    st.switch(i);
                    i ^= 1;
                    std::thread::sleep(p);
                }
            }));
        }
        ASE_OK
    }
}

asio_method! {
    fn stop(this) -> i32 {
        // SAFETY: called on a live mock object.
        let s = &unsafe { obj(this) }.state;
        s.note("stop");
        s.running.store(false, Ordering::SeqCst);
        let t = guard(&s.thread).take();
        if let Some(t) = t {
            let _ = t.join();
        }
        ASE_OK
    }
}

asio_method! {
    fn get_channels(this, inputs: *mut i32, outputs: *mut i32) -> i32 {
        // SAFETY: called on a live mock object.
        let s = &unsafe { obj(this) }.state;
        let c = guard(&s.cfg);
        // SAFETY: the caller passes writable out pointers.
        unsafe {
            *inputs = c.inputs;
            *outputs = c.outputs;
        }
        ASE_OK
    }
}

asio_method! {
    fn get_latencies(this, input: *mut i32, output: *mut i32) -> i32 {
        // SAFETY: called on a live mock object.
        let s = &unsafe { obj(this) }.state;
        let c = guard(&s.cfg);
        // SAFETY: the caller passes writable out pointers.
        unsafe {
            *input = c.latency.0;
            *output = c.latency.1;
        }
        ASE_OK
    }
}

asio_method! {
    fn get_buffer_size(this, min: *mut i32, max: *mut i32, pref: *mut i32, gran: *mut i32) -> i32 {
        // SAFETY: called on a live mock object.
        let s = &unsafe { obj(this) }.state;
        let b = guard(&s.cfg).buffer;
        // SAFETY: the caller passes writable out pointers.
        unsafe {
            *min = b.min;
            *max = b.max;
            *pref = b.preferred;
            *gran = b.granularity;
        }
        ASE_OK
    }
}

asio_method! {
    fn can_sample_rate(this, rate: f64) -> i32 {
        // SAFETY: called on a live mock object.
        let s = &unsafe { obj(this) }.state;
        if s.accepts(rate) {
            ASE_OK
        } else {
            ASE_NO_CLOCK
        }
    }
}

asio_method! {
    fn get_sample_rate(this, rate: *mut f64) -> i32 {
        // SAFETY: called on a live mock object.
        let s = &unsafe { obj(this) }.state;
        // SAFETY: the caller passes a writable out pointer.
        unsafe { *rate = *guard(&s.rate) };
        ASE_OK
    }
}

asio_method! {
    fn set_sample_rate(this, rate: f64) -> i32 {
        // SAFETY: called on a live mock object.
        let s = &unsafe { obj(this) }.state;
        if !s.accepts(rate) {
            return ASE_NO_CLOCK;
        }
        s.note(format!("rate {rate}"));
        *guard(&s.rate) = rate;
        ASE_OK
    }
}

asio_method! {
    fn get_clock_sources(_this, _clocks: *mut c_void, count: *mut i32) -> i32 {
        // SAFETY: the caller passes a writable out pointer.
        unsafe { *count = 0 };
        ASE_OK
    }
}

asio_method! {
    fn set_clock_source(_this, _reference: i32) -> i32 {
        ASE_NOT_PRESENT
    }
}

asio_method! {
    fn get_sample_position(_this, pos: *mut AsioWide, stamp: *mut AsioWide) -> i32 {
        // SAFETY: the caller passes writable out pointers.
        unsafe {
            *pos = AsioWide::default();
            *stamp = AsioWide::default();
        }
        ASE_OK
    }
}

asio_method! {
    fn get_channel_info(this, info: *mut AsioChannelInfo) -> i32 {
        // SAFETY: called on a live mock object.
        let s = &unsafe { obj(this) }.state;
        // SAFETY: the caller passes an initialised struct.
        let (channel, input) = unsafe { ((*info).channel, (*info).is_input != 0) };
        let (ins, outs) = {
            let c = guard(&s.cfg);
            (c.inputs, c.outputs)
        };
        let count = if input { ins } else { outs };
        if !(0..count).contains(&channel) {
            return ASE_INVALID_PARAMETER;
        }
        let ty = s.sample_type();
        let mut name = [0u8; 32];
        let label = format!("{} {}", if input { "In" } else { "Out" }, channel + 1);
        name[..label.len()].copy_from_slice(label.as_bytes());
        // SAFETY: the caller passes a writable struct.
        unsafe {
            (*info).is_active = 0;
            (*info).channel_group = 0;
            (*info).sample_type = ty.raw();
            (*info).name = name;
        }
        ASE_OK
    }
}

/// Bytes of one channel half of `frames` frames of `ty`.
pub fn half_bytes(ty: SampleType, frames: i32) -> usize {
    let n = frames.max(0) as usize;
    match ty {
        SampleType::Int16Lsb => n * 2,
        SampleType::Int24Lsb => n * 3,
        SampleType::Float64Lsb => n * 8,
        SampleType::DsdInt8Lsb1 | SampleType::DsdInt8Msb1 => n / 8,
        SampleType::DsdInt8Ner8 => n,
        _ => n * 4,
    }
}

asio_method! {
    fn create_buffers(this, infos: *mut AsioBufferInfo, count: i32, frames: i32, cb: *const AsioCallbacks) -> i32 {
        // SAFETY: called on a live mock object.
        let s = &unsafe { obj(this) }.state;
        let (err, outs) = {
            let c = guard(&s.cfg);
            (c.create_error, c.outputs)
        };
        if let Some(e) = err {
            return e;
        }
        let n = count.max(0) as usize;
        // SAFETY: the caller passes `count` entries.
        let infos = unsafe { std::slice::from_raw_parts_mut(infos, n) };
        if infos.iter().any(|i| {
            let ch = i.channel_num;
            i.is_input != 0 || !(0..outs).contains(&ch)
        }) {
            return ASE_INVALID_PARAMETER;
        }
        let bytes = half_bytes(s.sample_type(), frames);
        let mut bufs = guard(&s.buffers);
        bufs.clear();
        for info in infos.iter_mut() {
            let mut halves = [
                vec![0xAAu8; bytes].into_boxed_slice(),
                vec![0xAAu8; bytes].into_boxed_slice(),
            ];
            info.buffers = [
                halves[0].as_mut_ptr().cast(),
                halves[1].as_mut_ptr().cast(),
            ];
            bufs.push(halves);
        }
        drop(bufs);
        s.callbacks.store(cb as usize, Ordering::SeqCst);
        // Like real drivers: ask whether the host takes `bufferSwitchTimeInfo`.
        // SAFETY: `cb` points to the host's callbacks.
        let cbs = unsafe { std::ptr::read_unaligned(cb) };
        let supported = (cbs.asio_message)(K_SELECTOR_SUPPORTED, K_SUPPORTS_TIME_INFO, std::ptr::null_mut(), std::ptr::null_mut());
        let time_info = supported == 1
            && (cbs.asio_message)(K_SUPPORTS_TIME_INFO, 0, std::ptr::null_mut(), std::ptr::null_mut()) == 1;
        s.time_info.store(time_info, Ordering::SeqCst);
        let chans: Vec<i32> = infos.iter().map(|i| i.channel_num).collect();
        s.note(format!("createBuffers {n} {frames}"));
        s.note(format!("channels {chans:?}"));
        ASE_OK
    }
}

asio_method! {
    fn dispose_buffers(this) -> i32 {
        // SAFETY: called on a live mock object.
        let s = &unsafe { obj(this) }.state;
        s.note("disposeBuffers");
        s.callbacks.store(0, Ordering::SeqCst);
        guard(&s.buffers).clear();
        ASE_OK
    }
}

asio_method! {
    fn control_panel(this) -> i32 {
        // SAFETY: called on a live mock object.
        unsafe { obj(this) }.state.note("controlPanel");
        ASE_OK
    }
}

asio_method! {
    fn future(this, selector: i32, opt: *mut c_void) -> i32 {
        // SAFETY: called on a live mock object.
        let s = &unsafe { obj(this) }.state;
        let has_dsd = guard(&s.cfg).dsd.is_some();
        let format = opt.cast::<AsioIoFormat>();
        match selector {
            K_CAN_DO_IO_FORMAT | K_SET_IO_FORMAT if !format.is_null() => {
                // SAFETY: these selectors pass an `ASIOIoFormat*`.
                let ty = unsafe { std::ptr::read_unaligned(format) }.format_type;
                let ok = ty == FORMAT_PCM || (ty == FORMAT_DSD && has_dsd);
                if !ok {
                    return ASE_NOT_PRESENT;
                }
                if selector == K_SET_IO_FORMAT {
                    s.dsd.store(ty == FORMAT_DSD, Ordering::SeqCst);
                    s.note(if ty == FORMAT_DSD { "io dsd" } else { "io pcm" });
                    if ty == FORMAT_DSD {
                        let r = guard(&s.cfg).dsd.as_ref().and_then(|d| d.0.first().copied());
                        if let Some(r) = r {
                            *guard(&s.rate) = r;
                        }
                    } else {
                        let r = guard(&s.cfg).rate;
                        *guard(&s.rate) = r;
                    }
                }
                ASE_SUCCESS
            }
            K_GET_IO_FORMAT if !format.is_null() => {
                let ty = if s.dsd.load(Ordering::SeqCst) { FORMAT_DSD } else { FORMAT_PCM };
                // SAFETY: as above; writable.
                unsafe { std::ptr::write_unaligned(format, AsioIoFormat::new(ty)) };
                ASE_SUCCESS
            }
            K_CAN_TIME_INFO => ASE_SUCCESS,
            _ => ASE_INVALID_PARAMETER,
        }
    }
}

asio_method! {
    fn output_ready(this) -> i32 {
        // SAFETY: called on a live mock object.
        let s = &unsafe { obj(this) }.state;
        if guard(&s.cfg).post_output {
            s.ready.fetch_add(1, Ordering::SeqCst);
            ASE_OK
        } else {
            ASE_NOT_PRESENT
        }
    }
}

static VTBL: IAsioVtbl = IAsioVtbl {
    query_interface,
    add_ref,
    release,
    init,
    get_driver_name,
    get_driver_version,
    get_error_message,
    start,
    stop,
    get_channels,
    get_latencies,
    get_buffer_size,
    can_sample_rate,
    get_sample_rate,
    set_sample_rate,
    get_clock_sources,
    set_clock_source,
    get_sample_position,
    get_channel_info,
    create_buffers,
    dispose_buffers,
    control_panel,
    future,
    output_ready,
};

impl Mock {
    pub fn new(cfg: Config) -> Mock {
        let rate = cfg.rate;
        Mock(Arc::new(State {
            cfg: Mutex::new(cfg),
            log: Mutex::new(Vec::new()),
            rate: Mutex::new(rate),
            dsd: AtomicBool::new(false),
            buffers: Mutex::new(Vec::new()),
            callbacks: AtomicUsize::new(0),
            time_info: AtomicBool::new(false),
            running: AtomicBool::new(false),
            thread: Mutex::new(None),
            switches: AtomicU64::new(0),
            ready: AtomicU64::new(0),
            objects: AtomicU32::new(0),
        }))
    }

    /// A new driver object on this state (as `CoCreateInstance` would make).
    pub fn driver(&self) -> Driver {
        self.0.objects.fetch_add(1, Ordering::SeqCst);
        let o = Box::new(Object {
            vtbl: &VTBL,
            refs: AtomicU32::new(1),
            state: Arc::clone(&self.0),
        });
        let p = NonNull::from(Box::leak(o)).cast::<c_void>();
        // SAFETY: a live object with one reference, which the driver takes over.
        unsafe { Driver::from_raw(p) }
    }

    /// Changes the configuration (latency, rates…).
    pub fn configure(&self, f: impl FnOnce(&mut Config)) {
        f(&mut guard(&self.0.cfg));
    }

    /// One buffer switch for `half` from the calling thread.
    pub fn switch(&self, half: i32) {
        self.0.switch(half);
    }

    /// `asioMessage(selector, value)` from the driver.
    pub fn message(&self, selector: i32, value: i32) -> i32 {
        match self.0.callbacks() {
            Some(cb) => {
                (cb.asio_message)(selector, value, std::ptr::null_mut(), std::ptr::null_mut())
            }
            None => 0,
        }
    }

    /// `sampleRateDidChange` from the driver.
    pub fn rate_changed(&self, rate: f64) {
        if let Some(cb) = self.0.callbacks() {
            (cb.sample_rate_did_change)(rate);
        }
    }

    /// A copy of half `half` of output buffer `index` (in `createBuffers` order).
    pub fn buffer(&self, index: usize, half: usize) -> Vec<u8> {
        guard(&self.0.buffers)
            .get(index)
            .map(|h| h[half & 1].to_vec())
            .unwrap_or_default()
    }

    /// The calls made, in order (`init`, `rate 48000`, `createBuffers 2 256`, …).
    pub fn log(&self) -> Vec<String> {
        guard(&self.0.log).clone()
    }

    pub fn clear_log(&self) {
        guard(&self.0.log).clear();
    }

    pub fn rate(&self) -> f64 {
        *guard(&self.0.rate)
    }

    pub fn dsd_mode(&self) -> bool {
        self.0.dsd.load(Ordering::SeqCst)
    }

    pub fn running(&self) -> bool {
        self.0.running.load(Ordering::SeqCst)
    }

    pub fn switches(&self) -> u64 {
        self.0.switches.load(Ordering::SeqCst)
    }

    /// `outputReady` calls the host made.
    pub fn ready_calls(&self) -> u64 {
        self.0.ready.load(Ordering::SeqCst)
    }

    /// Driver objects alive.
    pub fn objects(&self) -> u32 {
        self.0.objects.load(Ordering::SeqCst)
    }

    /// The host asked for `bufferSwitchTimeInfo`.
    pub fn time_info(&self) -> bool {
        self.0.time_info.load(Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicI32;

    /// Fills every channel with its index and the half; counts notices.
    #[derive(Default)]
    struct Probe {
        fills: AtomicU64,
        resets: AtomicI32,
        last: Mutex<Vec<Notice>>,
    }

    impl Host for Probe {
        fn fill(&self, out: &mut Half<'_>) {
            self.fills.fetch_add(1, Ordering::SeqCst);
            let half = out.index() as u8;
            for ch in 0..out.channels() {
                out.channel(ch).fill(ch as u8 * 16 + half);
            }
            assert!(out.channel(99).is_empty());
        }

        fn notify(&self, n: Notice) {
            if n == Notice::Reset {
                self.resets.fetch_add(1, Ordering::SeqCst);
            }
            if let Ok(mut l) = self.last.lock() {
                l.push(n);
            }
        }
    }

    #[test]
    fn the_driver_wrapper_reaches_every_method() {
        let _l = lock();
        let m = Mock::new(Config::default());
        let mut d = m.driver();
        assert_eq!(d.init(0), Ok(()));
        assert_eq!(d.name(), "Mock ASIO");
        assert_eq!(d.version(), 1);
        assert_eq!(d.channels(), Ok((2, 8)));
        assert_eq!(d.latencies(), Ok((300, 320)));
        assert_eq!(d.buffer_size().map(|b| b.preferred), Ok(256));
        assert!(d.can_sample_rate(44100.0));
        assert!(!d.can_sample_rate(22050.0));
        assert_eq!(d.set_sample_rate(22050.0), Err(ASE_NO_CLOCK));
        assert_eq!(d.set_sample_rate(96000.0), Ok(()));
        assert_eq!(d.sample_rate(), Ok(96000.0));
        let info = d.channel_info(3, false).expect("channel");
        assert_eq!(info.sample_type, SampleType::Int32Lsb);
        assert_eq!(info.name, "Out 4");
        assert_eq!(d.channel_info(8, false), Err(ASE_INVALID_PARAMETER));
        assert!(!d.can_io_format(FORMAT_DSD));
        assert!(d.can_io_format(FORMAT_PCM));
        assert_eq!(d.io_format(), Some(FORMAT_PCM));
        assert_eq!(d.future(K_CAN_TIME_INFO), ASE_SUCCESS);
        let probe = Arc::new(Probe::default());
        d.create_buffers(&[2, 3], 256, 1024, Arc::clone(&probe) as Arc<dyn Host>)
            .expect("buffers");
        assert!(m.time_info(), "the host takes bufferSwitchTimeInfo");
        assert!(d.posts_output());
        // A second stream cannot take the callbacks.
        let mut other = m.driver();
        assert_eq!(
            other.create_buffers(&[0], 256, 1024, Arc::clone(&probe) as Arc<dyn Host>),
            Err(ASE_INVALID_MODE)
        );
        drop(other);
        d.start().expect("start");
        m.switch(1);
        assert_eq!(probe.fills.load(Ordering::SeqCst), 1);
        assert_eq!(m.buffer(0, 1), vec![1u8; 1024]);
        assert_eq!(m.buffer(1, 1), vec![17u8; 1024]);
        assert_eq!(
            m.buffer(0, 0),
            vec![0xAAu8; 1024],
            "the other half untouched"
        );
        // The probe at createBuffers, then one per switch.
        assert_eq!(m.ready_calls(), 2);
        assert_eq!(m.message(K_RESET_REQUEST, 0), 1);
        m.rate_changed(44100.0);
        assert_eq!(probe.resets.load(Ordering::SeqCst), 1);
        assert_eq!(
            probe.last.lock().map(|l| l.clone()).unwrap_or_default(),
            [Notice::Reset, Notice::RateChanged(44100.0)]
        );
        d.control_panel().expect("panel");
        drop(d);
        // Stop, dispose, release — and the slot is free again.
        let log = m.log();
        let tail: Vec<&str> = log.iter().rev().take(4).rev().map(String::as_str).collect();
        assert_eq!(tail, ["controlPanel", "stop", "disposeBuffers", "release"]);
        assert_eq!(m.objects(), 0);
        m.switch(0);
        assert_eq!(
            probe.fills.load(Ordering::SeqCst),
            1,
            "nothing reaches the host"
        );
        let mut again = Mock::new(Config::default()).driver();
        assert_eq!(
            again.create_buffers(&[0], 64, 256, probe as Arc<dyn Host>),
            Ok(())
        );
    }

    #[test]
    fn a_driver_thread_switches_until_stopped() {
        let _l = lock();
        let m = Mock::new(Config {
            period: Some(Duration::from_millis(1)),
            post_output: false,
            ..Config::default()
        });
        let mut d = m.driver();
        d.init(0).expect("init");
        let probe = Arc::new(Probe::default());
        d.create_buffers(&[0, 1], 64, 256, Arc::clone(&probe) as Arc<dyn Host>)
            .expect("buffers");
        assert!(!d.posts_output());
        d.start().expect("start");
        let t = std::time::Instant::now();
        while probe.fills.load(Ordering::SeqCst) < 5 && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(probe.fills.load(Ordering::SeqCst) >= 5);
        d.stop().expect("stop");
        let n = probe.fills.load(Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(5));
        assert_eq!(probe.fills.load(Ordering::SeqCst), n);
        assert_eq!(m.ready_calls(), 0);
    }

    #[test]
    fn a_failing_init_reports_the_driver_message() {
        let m = Mock::new(Config {
            init_error: Some("No device found"),
            ..Config::default()
        });
        let d = m.driver();
        assert_eq!(d.init(0), Err("No device found".to_string()));
    }
}

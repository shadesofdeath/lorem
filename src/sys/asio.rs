//! ASIO drivers without the SDK (Faz 34): the `IASIO` interface as a hand-written
//! vtable, the installed drivers from `HKLM\SOFTWARE\ASIO`, a [`Driver`] wrapper
//! for the thread that owns the driver and the four host callbacks.
//!
//! * ABI: every struct a driver reads or writes is laid out the way the SDK's
//!   `#pragma pack(push,4)` lays it out on every MSVC target (x64 too); the sizes
//!   are checked at compile time. On x86 the `IASIO` methods are `thiscall` (the
//!   SDK declares them without a calling convention), the `IUnknown` ones
//!   `stdcall`; x64 and ARM64 have one calling convention.
//! * The callbacks carry no context pointer, so the one stream that may run at a
//!   time sits in a static slot: [`Driver::create_buffers`] fills it, disposing
//!   the buffers empties it. A callback only `try_read`s the slot: it never
//!   blocks, allocates or waits for the thread that owns the driver.
//! * A driver belongs to the thread that created it (a single-threaded apartment
//!   that pumps messages while it waits, [`pump_wait`]); only `outputReady` is
//!   called from the driver's own callback thread, as the SDK intends.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant};

use windows::core::{Interface, GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HWND, WAIT_OBJECT_0};
use windows::Win32::System::Com::{CoGetClassObject, IClassFactory, CLSCTX_INPROC_SERVER};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ,
    RRF_RT_REG_SZ,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, MsgWaitForMultipleObjectsEx, PeekMessageW, TranslateMessage, MSG,
    MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT,
};

use super::sync::Event;
use super::{from_wide, wide, SysError, SysResult};

// ---- error codes, selectors, sample types (asio.h) -------------------------

/// The call succeeded.
pub const ASE_OK: i32 = 0;
/// A `future` selector succeeded.
pub const ASE_SUCCESS: i32 = 0x3f48_47a0;
/// The hardware input or output is not present or available (often: in use).
pub const ASE_NOT_PRESENT: i32 = -1000;
pub const ASE_HW_MALFUNCTION: i32 = -999;
pub const ASE_INVALID_PARAMETER: i32 = -998;
pub const ASE_INVALID_MODE: i32 = -997;
pub const ASE_SP_NOT_ADVANCING: i32 = -996;
pub const ASE_NO_CLOCK: i32 = -995;
pub const ASE_NO_MEMORY: i32 = -994;

/// `asioMessage` selectors.
pub const K_SELECTOR_SUPPORTED: i32 = 1;
pub const K_ENGINE_VERSION: i32 = 2;
pub const K_RESET_REQUEST: i32 = 3;
pub const K_BUFFER_SIZE_CHANGE: i32 = 4;
pub const K_RESYNC_REQUEST: i32 = 5;
pub const K_LATENCIES_CHANGED: i32 = 6;
pub const K_SUPPORTS_TIME_INFO: i32 = 7;
pub const K_SUPPORTS_TIME_CODE: i32 = 8;
pub const K_OVERLOAD: i32 = 15;

/// `future` selectors.
pub const K_CAN_TIME_INFO: i32 = 10;
pub const K_SET_IO_FORMAT: i32 = 0x2311_1961;
pub const K_GET_IO_FORMAT: i32 = 0x2311_1983;
pub const K_CAN_DO_IO_FORMAT: i32 = 0x2311_2004;
pub const K_CAN_REPORT_OVERLOAD: i32 = 0x2404_2012;

/// `ASIOIoFormat::FormatType`.
pub const FORMAT_PCM: i32 = 0;
pub const FORMAT_DSD: i32 = 1;

/// The host's ASIO version (`kAsioEngineVersion`).
const ENGINE_VERSION: i32 = 2;

/// A channel's sample type (`ASIOSampleType`), all little-endian except [`SampleType::Msb`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SampleType {
    Int16Lsb,
    /// Packed 24-bit.
    Int24Lsb,
    Int32Lsb,
    Float32Lsb,
    Float64Lsb,
    /// 32-bit containers holding 16, 18, 20 or 24 right-justified bits.
    Int32Lsb16,
    Int32Lsb18,
    Int32Lsb20,
    Int32Lsb24,
    /// DSD, 8 samples per byte, first sample in the least significant bit.
    DsdInt8Lsb1,
    /// DSD, 8 samples per byte, first sample in the most significant bit.
    DsdInt8Msb1,
    /// DSD, one sample per byte.
    DsdInt8Ner8,
    /// A big-endian (MSB) type: not supported.
    Msb(i32),
    Other(i32),
}

impl SampleType {
    pub fn from_raw(v: i32) -> SampleType {
        match v {
            16 => SampleType::Int16Lsb,
            17 => SampleType::Int24Lsb,
            18 => SampleType::Int32Lsb,
            19 => SampleType::Float32Lsb,
            20 => SampleType::Float64Lsb,
            24 => SampleType::Int32Lsb16,
            25 => SampleType::Int32Lsb18,
            26 => SampleType::Int32Lsb20,
            27 => SampleType::Int32Lsb24,
            32 => SampleType::DsdInt8Lsb1,
            33 => SampleType::DsdInt8Msb1,
            40 => SampleType::DsdInt8Ner8,
            0..=4 | 8..=11 => SampleType::Msb(v),
            _ => SampleType::Other(v),
        }
    }

    pub fn raw(self) -> i32 {
        match self {
            SampleType::Int16Lsb => 16,
            SampleType::Int24Lsb => 17,
            SampleType::Int32Lsb => 18,
            SampleType::Float32Lsb => 19,
            SampleType::Float64Lsb => 20,
            SampleType::Int32Lsb16 => 24,
            SampleType::Int32Lsb18 => 25,
            SampleType::Int32Lsb20 => 26,
            SampleType::Int32Lsb24 => 27,
            SampleType::DsdInt8Lsb1 => 32,
            SampleType::DsdInt8Msb1 => 33,
            SampleType::DsdInt8Ner8 => 40,
            SampleType::Msb(v) | SampleType::Other(v) => v,
        }
    }

    /// The SDK's name without the `ASIOST` prefix (`Int24LSB`).
    pub fn name(self) -> &'static str {
        match self {
            SampleType::Int16Lsb => "Int16LSB",
            SampleType::Int24Lsb => "Int24LSB",
            SampleType::Int32Lsb => "Int32LSB",
            SampleType::Float32Lsb => "Float32LSB",
            SampleType::Float64Lsb => "Float64LSB",
            SampleType::Int32Lsb16 => "Int32LSB16",
            SampleType::Int32Lsb18 => "Int32LSB18",
            SampleType::Int32Lsb20 => "Int32LSB20",
            SampleType::Int32Lsb24 => "Int32LSB24",
            SampleType::DsdInt8Lsb1 => "DSDInt8LSB1",
            SampleType::DsdInt8Msb1 => "DSDInt8MSB1",
            SampleType::DsdInt8Ner8 => "DSDInt8NER8",
            SampleType::Msb(_) => "MSB",
            SampleType::Other(_) => "unknown",
        }
    }
}

// ---- ABI ---------------------------------------------------------------------

/// `ASIOSamples` / `ASIOTimeStamp`: a 64-bit value as two 32-bit halves.
#[repr(C, packed(4))]
#[derive(Copy, Clone, Debug, Default)]
pub struct AsioWide {
    pub hi: u32,
    pub lo: u32,
}

/// `AsioTimeInfo`.
#[repr(C, packed(4))]
#[derive(Copy, Clone)]
pub struct AsioTimeInfo {
    pub speed: f64,
    pub system_time: AsioWide,
    pub sample_position: AsioWide,
    pub sample_rate: f64,
    pub flags: u32,
    pub reserved: [u8; 12],
}

/// `ASIOTimeCode`.
#[repr(C, packed(4))]
#[derive(Copy, Clone)]
pub struct AsioTimeCode {
    pub speed: f64,
    pub time_code_samples: AsioWide,
    pub flags: u32,
    pub future: [u8; 64],
}

/// `ASIOTime` (`bufferSwitchTimeInfo`).
#[repr(C, packed(4))]
#[derive(Copy, Clone)]
pub struct AsioTime {
    pub reserved: [i32; 4],
    pub time_info: AsioTimeInfo,
    pub time_code: AsioTimeCode,
}

/// `ASIOChannelInfo`.
#[repr(C, packed(4))]
#[derive(Copy, Clone)]
pub struct AsioChannelInfo {
    pub channel: i32,
    pub is_input: i32,
    pub is_active: i32,
    pub channel_group: i32,
    pub sample_type: i32,
    pub name: [u8; 32],
}

/// `ASIOBufferInfo`: the driver fills `buffers` (both halves of the double buffer).
#[repr(C, packed(4))]
#[derive(Copy, Clone)]
pub struct AsioBufferInfo {
    pub is_input: i32,
    pub channel_num: i32,
    pub buffers: [*mut c_void; 2],
}

/// `ASIOCallbacks` (plain C functions: `cdecl` on x86).
#[repr(C, packed(4))]
#[derive(Copy, Clone)]
pub struct AsioCallbacks {
    pub buffer_switch: extern "C" fn(i32, i32),
    pub sample_rate_did_change: extern "C" fn(f64),
    pub asio_message: extern "C" fn(i32, i32, *mut c_void, *mut f64) -> i32,
    pub buffer_switch_time_info: extern "C" fn(*mut AsioTime, i32, i32) -> *mut AsioTime,
}

/// `ASIOIoFormat` (DSD extension of `future`).
#[repr(C, packed(4))]
#[derive(Copy, Clone)]
pub struct AsioIoFormat {
    pub format_type: i32,
    pub future: [u8; 508],
}

impl AsioIoFormat {
    pub fn new(format_type: i32) -> AsioIoFormat {
        AsioIoFormat {
            format_type,
            future: [0; 508],
        }
    }
}

const PTR: usize = std::mem::size_of::<*mut c_void>();
const _: () = assert!(std::mem::size_of::<AsioWide>() == 8);
const _: () = assert!(std::mem::size_of::<AsioTimeInfo>() == 48);
const _: () = assert!(std::mem::size_of::<AsioTimeCode>() == 84);
const _: () = assert!(std::mem::size_of::<AsioTime>() == 148);
const _: () = assert!(std::mem::size_of::<AsioChannelInfo>() == 52);
const _: () = assert!(std::mem::size_of::<AsioBufferInfo>() == 8 + 2 * PTR);
const _: () = assert!(std::mem::size_of::<AsioCallbacks>() == 4 * PTR);
const _: () = assert!(std::mem::size_of::<AsioIoFormat>() == 512);
const _: () = assert!(std::mem::align_of::<AsioTime>() <= 4);

/// Type of an `IASIO` method taking `this` and the given arguments.
#[cfg(target_arch = "x86")]
macro_rules! asio_fn {
    ($($arg:ty),* => $ret:ty) => {
        unsafe extern "thiscall" fn(*mut c_void $(, $arg)*) -> $ret
    };
}
#[cfg(not(target_arch = "x86"))]
macro_rules! asio_fn {
    ($($arg:ty),* => $ret:ty) => {
        unsafe extern "C" fn(*mut c_void $(, $arg)*) -> $ret
    };
}

/// Defines a function with the calling convention of the `IASIO` methods (the mock
/// driver's methods).
#[cfg(all(test, target_arch = "x86"))]
macro_rules! asio_method {
    (fn $name:ident($this:ident $(, $arg:ident: $ty:ty)*) -> $ret:ty $body:block) => {
        unsafe extern "thiscall" fn $name($this: *mut c_void $(, $arg: $ty)*) -> $ret $body
    };
}
#[cfg(all(test, not(target_arch = "x86")))]
macro_rules! asio_method {
    (fn $name:ident($this:ident $(, $arg:ident: $ty:ty)*) -> $ret:ty $body:block) => {
        unsafe extern "C" fn $name($this: *mut c_void $(, $arg: $ty)*) -> $ret $body
    };
}

#[cfg(test)]
pub mod mock;

/// The `IASIO` vtable: `IUnknown`, then the driver methods in SDK order.
#[repr(C)]
pub struct IAsioVtbl {
    pub query_interface:
        unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> i32,
    pub add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    pub release: unsafe extern "system" fn(*mut c_void) -> u32,
    pub init: asio_fn!(*mut c_void => i32),
    pub get_driver_name: asio_fn!(*mut u8 => ()),
    pub get_driver_version: asio_fn!(=> i32),
    pub get_error_message: asio_fn!(*mut u8 => ()),
    pub start: asio_fn!(=> i32),
    pub stop: asio_fn!(=> i32),
    pub get_channels: asio_fn!(*mut i32, *mut i32 => i32),
    pub get_latencies: asio_fn!(*mut i32, *mut i32 => i32),
    pub get_buffer_size: asio_fn!(*mut i32, *mut i32, *mut i32, *mut i32 => i32),
    pub can_sample_rate: asio_fn!(f64 => i32),
    pub get_sample_rate: asio_fn!(*mut f64 => i32),
    pub set_sample_rate: asio_fn!(f64 => i32),
    pub get_clock_sources: asio_fn!(*mut c_void, *mut i32 => i32),
    pub set_clock_source: asio_fn!(i32 => i32),
    pub get_sample_position: asio_fn!(*mut AsioWide, *mut AsioWide => i32),
    pub get_channel_info: asio_fn!(*mut AsioChannelInfo => i32),
    pub create_buffers: asio_fn!(*mut AsioBufferInfo, i32, i32, *const AsioCallbacks => i32),
    pub dispose_buffers: asio_fn!(=> i32),
    pub control_panel: asio_fn!(=> i32),
    pub future: asio_fn!(i32, *mut c_void => i32),
    pub output_ready: asio_fn!(=> i32),
}

// ---- the driver list -----------------------------------------------------------

/// An installed driver: `HKLM\SOFTWARE\ASIO\<name>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriverEntry {
    /// The key name, which hosts show.
    pub name: String,
    pub clsid: GUID,
    pub description: String,
}

/// Where the driver list comes from: [`SystemRegistry`] or, in tests, a fake key list.
pub trait DriverRegistry {
    /// The subkey names of `SOFTWARE\ASIO`.
    fn keys(&self) -> Vec<String>;
    /// String value `value` of subkey `key` (`None`: missing or not a string).
    fn value(&self, key: &str, value: &str) -> Option<String>;
}

/// The real `HKEY_LOCAL_MACHINE\SOFTWARE\ASIO` (read only; a 32-bit build sees the
/// 32-bit view, whose drivers are the ones it can load).
#[derive(Copy, Clone, Debug, Default)]
pub struct SystemRegistry;

const ASIO_KEY: &str = "SOFTWARE\\ASIO";

impl DriverRegistry for SystemRegistry {
    fn keys(&self) -> Vec<String> {
        let k = wide(ASIO_KEY);
        let mut key = HKEY::default();
        // SAFETY: opens a key for reading; `key` receives a handle closed below.
        let r = unsafe {
            RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(k.as_ptr()),
                0,
                KEY_READ,
                &mut key,
            )
        };
        if r != ERROR_SUCCESS {
            return Vec::new();
        }
        let mut out = Vec::new();
        for index in 0..1024u32 {
            let mut name = [0u16; 256];
            let mut len = name.len() as u32;
            // SAFETY: `name` holds `len` characters; the class and time are not asked for.
            let r = unsafe {
                RegEnumKeyExW(
                    key,
                    index,
                    PWSTR(name.as_mut_ptr()),
                    &mut len,
                    None,
                    PWSTR::null(),
                    None,
                    None,
                )
            };
            if r == ERROR_NO_MORE_ITEMS {
                break;
            }
            if r == ERROR_SUCCESS {
                let n = (len as usize).min(name.len());
                out.push(String::from_utf16_lossy(&name[..n]));
            }
        }
        // SAFETY: closing the handle opened above.
        let _ = unsafe { RegCloseKey(key) };
        out
    }

    fn value(&self, key: &str, value: &str) -> Option<String> {
        let k = wide(&format!("{ASIO_KEY}\\{key}"));
        let v = wide(value);
        let mut size = 0u32;
        // SAFETY: the first call only asks for the size.
        let r = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(k.as_ptr()),
                PCWSTR(v.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                None,
                Some(&mut size),
            )
        };
        if r != ERROR_SUCCESS || size == 0 || size > 64 * 1024 {
            return None;
        }
        let mut buf = vec![0u16; size as usize / 2 + 1];
        let mut size2 = (buf.len() * 2) as u32;
        // SAFETY: `buf` holds `size2` bytes.
        let r = unsafe {
            RegGetValueW(
                HKEY_LOCAL_MACHINE,
                PCWSTR(k.as_ptr()),
                PCWSTR(v.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size2),
            )
        };
        (r == ERROR_SUCCESS).then(|| from_wide(&buf))
    }
}

/// The drivers listed in `reg`: keys with a valid `CLSID`, named by the key (trimmed,
/// not empty), each name once (case ignored), sorted by name.
pub fn drivers(reg: &dyn DriverRegistry) -> Vec<DriverEntry> {
    let mut out: Vec<DriverEntry> = Vec::new();
    for key in reg.keys() {
        let name = key.trim();
        if name.is_empty() || out.iter().any(|d| d.name.eq_ignore_ascii_case(name)) {
            continue;
        }
        let Some(clsid) = reg.value(&key, "CLSID").and_then(|s| parse_clsid(&s)) else {
            continue;
        };
        let description = reg
            .value(&key, "Description")
            .map(|d| d.trim().to_string())
            .unwrap_or_default();
        out.push(DriverEntry {
            name: name.to_string(),
            clsid,
            description,
        });
    }
    out.sort_by_key(|d| d.name.to_lowercase());
    out
}

/// `{xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx}` (braces optional, any case) → GUID.
pub fn parse_clsid(s: &str) -> Option<GUID> {
    let s = s.trim();
    let s = s
        .strip_prefix('{')
        .and_then(|r| r.strip_suffix('}'))
        .unwrap_or(s);
    if s.len() != 36 {
        return None;
    }
    let mut v: u128 = 0;
    for (i, c) in s.chars().enumerate() {
        if matches!(i, 8 | 13 | 18 | 23) {
            if c != '-' {
                return None;
            }
            continue;
        }
        v = (v << 4) | u128::from(c.to_digit(16)?);
    }
    Some(GUID::from_u128(v))
}

// ---- callbacks -------------------------------------------------------------------

/// Something the driver told the host (`asioMessage`, `sampleRateDidChange`).
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum Notice {
    /// `kAsioResetRequest`: the stream must be closed and the driver loaded again.
    Reset,
    /// `kAsioBufferSizeChange` with the new size: handled like a reset.
    BufferSizeChange(i32),
    /// `kAsioResyncRequest`: the driver lost sync (samples may have been dropped).
    Resync,
    /// `kAsioLatenciesChanged`.
    LatenciesChanged,
    /// `kAsioOverload`: the driver detected a dropout.
    Overload,
    /// `sampleRateDidChange` (for example an external clock).
    RateChanged(f64),
}

/// The host side of a running stream. Its methods run on the driver's callback
/// thread: they must not block or allocate.
pub trait Host: Send + Sync {
    /// The driver wants half `out` of the double buffer filled.
    fn fill(&self, out: &mut Half<'_>);
    /// A notice from the driver.
    fn notify(&self, n: Notice);
}

/// A raw address the static slot keeps (driver memory or the driver object).
#[derive(Copy, Clone)]
struct Addr(*mut c_void);

// SAFETY: the addresses are only dereferenced on the callback thread while the slot
// holds them, and the driver keeps them valid until the slot is emptied (buffers are
// disposed and the driver released only after that).
unsafe impl Send for Addr {}
// SAFETY: as above; shared reads of the address values only.
unsafe impl Sync for Addr {}

/// The stream the callbacks reach.
struct Session {
    host: Arc<dyn Host>,
    /// Per channel: the addresses of both halves.
    buffers: Vec<[Addr; 2]>,
    /// Bytes of one channel's half.
    bytes: usize,
    /// The driver (`outputReady`).
    driver: Addr,
    post_output: bool,
}

static ACTIVE: RwLock<Option<Session>> = RwLock::new(None);

/// One half of the double buffer, for [`Host::fill`].
pub struct Half<'a> {
    session: &'a Session,
    half: usize,
}

impl Half<'_> {
    pub fn channels(&self) -> usize {
        self.session.buffers.len()
    }

    /// Bytes of each channel's buffer.
    pub fn bytes(&self) -> usize {
        self.session.bytes
    }

    /// Which half (0 or 1).
    pub fn index(&self) -> usize {
        self.half
    }

    /// The buffer of channel `ch` (empty for a channel that does not exist).
    pub fn channel(&mut self, ch: usize) -> &mut [u8] {
        let Some(addrs) = self.session.buffers.get(ch) else {
            return &mut [];
        };
        let p = addrs[self.half].0.cast::<u8>();
        // SAFETY: `createBuffers` gave this address for `bytes` bytes (null was refused
        // there); it stays valid until `disposeBuffers`, which runs only after the
        // session left the slot — and leaving takes the write lock, which waits for
        // this callback's read lock. During `bufferSwitch(half)` this half belongs to
        // the host, and `&mut self` makes the slice the only one.
        unsafe { std::slice::from_raw_parts_mut(p, self.session.bytes) }
    }
}

fn deliver(f: impl FnOnce(&Session)) {
    if let Ok(guard) = ACTIVE.try_read() {
        if let Some(s) = guard.as_ref() {
            f(s);
        }
    }
}

fn switch(index: i32) {
    deliver(|s| {
        let mut half = Half {
            session: s,
            half: (index & 1) as usize,
        };
        s.host.fill(&mut half);
        if s.post_output {
            // SAFETY: the driver object outlives the session (released after it left
            // the slot); `outputReady` is meant to be called from the callback.
            unsafe { call_output_ready(s.driver.0) };
        }
    });
}

extern "C" fn cb_buffer_switch(index: i32, _direct: i32) {
    switch(index);
}

extern "C" fn cb_sample_rate_did_change(rate: f64) {
    deliver(|s| s.host.notify(Notice::RateChanged(rate)));
}

extern "C" fn cb_asio_message(
    selector: i32,
    value: i32,
    _message: *mut c_void,
    _opt: *mut f64,
) -> i32 {
    message(selector, value)
}

extern "C" fn cb_buffer_switch_time_info(
    params: *mut AsioTime,
    index: i32,
    _direct: i32,
) -> *mut AsioTime {
    switch(index);
    params
}

/// The answer to `asioMessage(selector, value)`; notices go to the running stream.
fn message(selector: i32, value: i32) -> i32 {
    let notify = |n: Notice| deliver(|s| s.host.notify(n));
    match selector {
        K_SELECTOR_SUPPORTED => i32::from(matches!(
            value,
            K_ENGINE_VERSION
                | K_RESET_REQUEST
                | K_BUFFER_SIZE_CHANGE
                | K_RESYNC_REQUEST
                | K_LATENCIES_CHANGED
                | K_SUPPORTS_TIME_INFO
                | K_OVERLOAD
        )),
        K_ENGINE_VERSION => ENGINE_VERSION,
        K_RESET_REQUEST => {
            notify(Notice::Reset);
            1
        }
        K_BUFFER_SIZE_CHANGE => {
            notify(Notice::BufferSizeChange(value));
            1
        }
        K_RESYNC_REQUEST => {
            notify(Notice::Resync);
            1
        }
        K_LATENCIES_CHANGED => {
            notify(Notice::LatenciesChanged);
            1
        }
        K_SUPPORTS_TIME_INFO => 1,
        K_OVERLOAD => {
            notify(Notice::Overload);
            1
        }
        _ => 0,
    }
}

static CALLBACKS: AsioCallbacks = AsioCallbacks {
    buffer_switch: cb_buffer_switch,
    sample_rate_did_change: cb_sample_rate_did_change,
    asio_message: cb_asio_message,
    buffer_switch_time_info: cb_buffer_switch_time_info,
};

/// `outputReady` on driver object `this`.
///
/// # Safety
/// `this` must be a live `IASIO` object.
unsafe fn call_output_ready(this: *mut c_void) {
    // SAFETY: per the contract, `this` is a live object whose first field is its vtable.
    unsafe {
        let vt = &**(this as *const *const IAsioVtbl);
        (vt.output_ready)(this);
    }
}

// ---- the driver ----------------------------------------------------------------

/// `getBufferSize`, in frames (DSD: in DSD samples).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct BufferSize {
    pub min: i32,
    pub max: i32,
    pub preferred: i32,
    /// -1: powers of two; 0: only `preferred`.
    pub granularity: i32,
}

/// `getChannelInfo`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelInfo {
    pub channel: i32,
    pub input: bool,
    pub active: bool,
    pub group: i32,
    pub sample_type: SampleType,
    pub name: String,
}

/// A loaded driver (`IASIO`), owned by the thread that created it. Dropping it stops
/// the stream, disposes the buffers (emptying the callback slot first) and releases
/// the driver, in that order.
pub struct Driver {
    this: NonNull<c_void>,
    started: bool,
    buffers: bool,
}

/// An ASIO error code (`ASE_*`) of a failed call.
pub type AsioResult<T> = Result<T, i32>;

fn check(r: i32) -> AsioResult<()> {
    if r == ASE_OK {
        Ok(())
    } else {
        Err(r)
    }
}

/// Text up to the first NUL of a driver's `char` buffer (ANSI; non-ASCII is kept
/// as Latin-1 would show it).
fn c_text(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    match std::str::from_utf8(&bytes[..end]) {
        Ok(s) => s.trim().to_string(),
        Err(_) => bytes[..end]
            .iter()
            .map(|&b| char::from(b))
            .collect::<String>()
            .trim()
            .to_string(),
    }
}

impl Driver {
    /// Creates the driver of class `clsid` in this process (not initialised yet).
    /// Never in tests: they use the mock driver.
    pub fn create(clsid: &GUID) -> SysResult<Driver> {
        if cfg!(test) {
            return Err(SysError::msg("ASIO drivers are not loaded in tests"));
        }
        // SAFETY: asks COM for the class factory of an in-process server; the
        // result is an owned interface.
        let factory: IClassFactory =
            unsafe { CoGetClassObject(clsid, CLSCTX_INPROC_SERVER, None)? };
        let mut p: *mut c_void = std::ptr::null_mut();
        // SAFETY: `CreateInstance` of a live factory, no aggregation; an ASIO driver
        // hands out its `IASIO` for its own CLSID used as the interface id.
        let hr = unsafe {
            (Interface::vtable(&factory).CreateInstance)(
                Interface::as_raw(&factory),
                std::ptr::null_mut(),
                clsid,
                &mut p,
            )
        };
        hr.ok()?;
        let this = NonNull::new(p).ok_or_else(|| SysError::msg("driver returned no object"))?;
        // SAFETY: `this` is the owned reference CreateInstance just returned.
        Ok(unsafe { Driver::from_raw(this) })
    }

    /// Takes over one reference to `IASIO` object `this`.
    ///
    /// # Safety
    /// `this` must be a live `IASIO` object whose reference the driver now owns.
    unsafe fn from_raw(this: NonNull<c_void>) -> Driver {
        Driver {
            this,
            started: false,
            buffers: false,
        }
    }

    fn vt(&self) -> &IAsioVtbl {
        // SAFETY: `this` is a live COM object (owned reference), whose first field is
        // the vtable pointer; the vtable outlives the object.
        unsafe { &**(self.this.as_ptr() as *const *const IAsioVtbl) }
    }

    fn raw(&self) -> *mut c_void {
        self.this.as_ptr()
    }

    /// `init`; Err is the driver's error message.
    pub fn init(&self, owner: isize) -> Result<(), String> {
        // SAFETY: method call on the live object; `owner` is a window handle or 0.
        let ok = unsafe { (self.vt().init)(self.raw(), owner as *mut c_void) };
        if ok != 0 {
            Ok(())
        } else {
            Err(self.error_message())
        }
    }

    pub fn name(&self) -> String {
        let mut buf = [0u8; 128];
        // SAFETY: the SDK limits the name to 32 characters; the buffer is larger.
        unsafe { (self.vt().get_driver_name)(self.raw(), buf.as_mut_ptr()) };
        c_text(&buf)
    }

    pub fn version(&self) -> i32 {
        // SAFETY: method call on the live object.
        unsafe { (self.vt().get_driver_version)(self.raw()) }
    }

    pub fn error_message(&self) -> String {
        let mut buf = [0u8; 256];
        // SAFETY: the SDK limits the message to 124 characters; the buffer is larger.
        unsafe { (self.vt().get_error_message)(self.raw(), buf.as_mut_ptr()) };
        c_text(&buf)
    }

    /// (inputs, outputs).
    pub fn channels(&self) -> AsioResult<(i32, i32)> {
        let (mut i, mut o) = (0, 0);
        // SAFETY: method call with two valid out pointers.
        check(unsafe { (self.vt().get_channels)(self.raw(), &mut i, &mut o) })?;
        Ok((i, o))
    }

    /// (input, output) latency in frames.
    pub fn latencies(&self) -> AsioResult<(i32, i32)> {
        let (mut i, mut o) = (0, 0);
        // SAFETY: method call with two valid out pointers.
        check(unsafe { (self.vt().get_latencies)(self.raw(), &mut i, &mut o) })?;
        Ok((i, o))
    }

    pub fn buffer_size(&self) -> AsioResult<BufferSize> {
        let (mut min, mut max, mut preferred, mut granularity) = (0, 0, 0, 0);
        // SAFETY: method call with four valid out pointers.
        check(unsafe {
            (self.vt().get_buffer_size)(
                self.raw(),
                &mut min,
                &mut max,
                &mut preferred,
                &mut granularity,
            )
        })?;
        Ok(BufferSize {
            min,
            max,
            preferred,
            granularity,
        })
    }

    pub fn can_sample_rate(&self, rate: f64) -> bool {
        // SAFETY: method call on the live object.
        unsafe { (self.vt().can_sample_rate)(self.raw(), rate) == ASE_OK }
    }

    pub fn sample_rate(&self) -> AsioResult<f64> {
        let mut r = 0.0;
        // SAFETY: method call with a valid out pointer.
        check(unsafe { (self.vt().get_sample_rate)(self.raw(), &mut r) })?;
        Ok(r)
    }

    pub fn set_sample_rate(&self, rate: f64) -> AsioResult<()> {
        // SAFETY: method call on the live object.
        check(unsafe { (self.vt().set_sample_rate)(self.raw(), rate) })
    }

    pub fn channel_info(&self, channel: i32, input: bool) -> AsioResult<ChannelInfo> {
        let mut info = AsioChannelInfo {
            channel,
            is_input: i32::from(input),
            is_active: 0,
            channel_group: 0,
            sample_type: -1,
            name: [0; 32],
        };
        // SAFETY: method call with a valid, initialised struct of the SDK layout.
        check(unsafe { (self.vt().get_channel_info)(self.raw(), &mut info) })?;
        let name = info.name;
        Ok(ChannelInfo {
            channel: info.channel,
            input: info.is_input != 0,
            active: info.is_active != 0,
            group: info.channel_group,
            sample_type: SampleType::from_raw(info.sample_type),
            name: c_text(&name),
        })
    }

    /// `future(selector, opt)` with an `ASIOIoFormat` argument.
    fn io_format_call(&self, selector: i32, format: &mut AsioIoFormat) -> i32 {
        // SAFETY: method call; the DSD selectors take an `ASIOIoFormat*`.
        unsafe { (self.vt().future)(self.raw(), selector, (format as *mut AsioIoFormat).cast()) }
    }

    /// `kAsioCanDoIoFormat`: the driver can switch to `format_type` (PCM / DSD).
    pub fn can_io_format(&self, format_type: i32) -> bool {
        self.io_format_call(K_CAN_DO_IO_FORMAT, &mut AsioIoFormat::new(format_type)) == ASE_SUCCESS
    }

    /// `kAsioSetIoFormat`.
    pub fn set_io_format(&self, format_type: i32) -> bool {
        self.io_format_call(K_SET_IO_FORMAT, &mut AsioIoFormat::new(format_type)) == ASE_SUCCESS
    }

    /// `kAsioGetIoFormat` (`None`: not supported).
    pub fn io_format(&self) -> Option<i32> {
        let mut f = AsioIoFormat::new(-1);
        (self.io_format_call(K_GET_IO_FORMAT, &mut f) == ASE_SUCCESS).then_some(f.format_type)
    }

    /// `future(selector, NULL)` (the `kAsioCan…` queries).
    pub fn future(&self, selector: i32) -> i32 {
        // SAFETY: method call; the query selectors take no argument.
        unsafe { (self.vt().future)(self.raw(), selector, std::ptr::null_mut()) }
    }

    /// Creates the double buffers of output channels `channels` (`frames` long, `bytes`
    /// bytes per channel half) and hands the callbacks to `host`. Err is an `ASE_*`
    /// code: [`ASE_INVALID_MODE`] when another stream holds the callbacks.
    pub fn create_buffers(
        &mut self,
        channels: &[i32],
        frames: i32,
        bytes: usize,
        host: Arc<dyn Host>,
    ) -> AsioResult<()> {
        if self.buffers || channels.is_empty() || bytes == 0 {
            return Err(ASE_INVALID_MODE);
        }
        if ACTIVE
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some()
        {
            return Err(ASE_INVALID_MODE);
        }
        let mut infos: Vec<AsioBufferInfo> = channels
            .iter()
            .map(|&c| AsioBufferInfo {
                is_input: 0,
                channel_num: c,
                buffers: [std::ptr::null_mut(); 2],
            })
            .collect();
        let n = i32::try_from(infos.len()).map_err(|_| ASE_INVALID_PARAMETER)?;
        // SAFETY: `infos` holds `n` initialised entries the driver fills; the callbacks
        // are a static the driver may keep.
        check(unsafe {
            (self.vt().create_buffers)(self.raw(), infos.as_mut_ptr(), n, frames, &CALLBACKS)
        })?;
        self.buffers = true;
        let buffers: Vec<[Addr; 2]> = infos
            .iter()
            .map(|i| {
                let b = i.buffers;
                [Addr(b[0]), Addr(b[1])]
            })
            .collect();
        if buffers.iter().flatten().any(|a| a.0.is_null()) {
            let _ = self.dispose_buffers();
            return Err(ASE_NO_MEMORY);
        }
        // SAFETY: method call on the live object; ASE_OK means the driver wants it.
        let post_output = unsafe { (self.vt().output_ready)(self.raw()) } == ASE_OK;
        let mut slot = ACTIVE.write().unwrap_or_else(PoisonError::into_inner);
        if slot.is_some() {
            drop(slot);
            let _ = self.dispose_buffers();
            return Err(ASE_INVALID_MODE);
        }
        *slot = Some(Session {
            host,
            buffers,
            bytes,
            driver: Addr(self.raw()),
            post_output,
        });
        Ok(())
    }

    /// The driver calls `outputReady` after each fill (asked at `create_buffers`).
    pub fn posts_output(&self) -> bool {
        let slot = ACTIVE.read().unwrap_or_else(PoisonError::into_inner);
        slot.as_ref()
            .is_some_and(|s| s.driver.0 == self.raw() && s.post_output)
    }

    pub fn start(&mut self) -> AsioResult<()> {
        // SAFETY: method call on the live object.
        check(unsafe { (self.vt().start)(self.raw()) })?;
        self.started = true;
        Ok(())
    }

    pub fn stop(&mut self) -> AsioResult<()> {
        if !self.started {
            return Ok(());
        }
        self.started = false;
        // SAFETY: method call on the live object.
        check(unsafe { (self.vt().stop)(self.raw()) })
    }

    /// Empties the callback slot (waiting for a running callback), then disposes the
    /// buffers.
    pub fn dispose_buffers(&mut self) -> AsioResult<()> {
        if !self.buffers {
            return Ok(());
        }
        let _ = self.stop();
        {
            let mut slot = ACTIVE.write().unwrap_or_else(PoisonError::into_inner);
            if slot.as_ref().is_some_and(|s| s.driver.0 == self.raw()) {
                *slot = None;
            }
        }
        self.buffers = false;
        // SAFETY: method call on the live object; nothing reaches the buffers any more.
        check(unsafe { (self.vt().dispose_buffers)(self.raw()) })
    }

    /// Opens the driver's own settings window (modeless for most drivers).
    pub fn control_panel(&self) -> AsioResult<()> {
        // SAFETY: method call on the live object.
        check(unsafe { (self.vt().control_panel)(self.raw()) })
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        let _ = self.stop();
        let _ = self.dispose_buffers();
        // SAFETY: releases the reference this value owns; nothing uses it afterwards.
        unsafe { (self.vt().release)(self.raw()) };
    }
}

// ---- the owner thread's wait ------------------------------------------------------

/// Waits until `ev` is set or `timeout` passes, dispatching this thread's window
/// messages meanwhile (drivers in a single-threaded apartment rely on them). True
/// when `ev` was set.
pub fn pump_wait(ev: &Event, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    let handles = [ev.handle()];
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let ms = u32::try_from(left.as_millis()).unwrap_or(u32::MAX);
        // SAFETY: waits on a handle the borrowed event keeps open.
        let r = unsafe {
            MsgWaitForMultipleObjectsEx(Some(&handles[..]), ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE)
        };
        if r == WAIT_OBJECT_0 {
            return true;
        }
        if r.0 == WAIT_OBJECT_0.0 + 1 {
            let mut msg = MSG::default();
            // SAFETY: standard message loop on this thread's queue.
            unsafe {
                while PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            if Instant::now() < deadline {
                continue;
            }
        }
        return false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Fake(Vec<(&'static str, HashMap<&'static str, &'static str>)>);

    impl DriverRegistry for Fake {
        fn keys(&self) -> Vec<String> {
            self.0.iter().map(|(k, _)| k.to_string()).collect()
        }

        fn value(&self, key: &str, value: &str) -> Option<String> {
            self.0
                .iter()
                .find(|(k, _)| *k == key)
                .and_then(|(_, v)| v.get(value))
                .map(|s| s.to_string())
        }
    }

    fn entry(clsid: &'static str, desc: &'static str) -> HashMap<&'static str, &'static str> {
        HashMap::from([("CLSID", clsid), ("Description", desc)])
    }

    #[test]
    fn drivers_come_from_the_key_list() {
        let reg = Fake(vec![
            (
                "Zeta USB",
                entry("{232685C6-6548-49D8-846D-4141A3EF7560}", "Zeta USB ASIO"),
            ),
            (
                "Alpha Low Latency",
                entry("{232685c6-6548-49d8-846d-4141a3ef7560}", "Alpha driver"),
            ),
            ("Broken", entry("not a guid", "x")),
            ("No clsid", HashMap::from([("Description", "y")])),
            ("  ", entry("{00000000-0000-0000-0000-000000000001}", "")),
            (
                "alpha low latency",
                entry("{00000000-0000-0000-0000-000000000002}", "dup"),
            ),
            (
                "Bare",
                entry("00000000-0000-0000-0000-0000000000AB", "  Bare  "),
            ),
        ]);
        let list = drivers(&reg);
        let names: Vec<&str> = list.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["Alpha Low Latency", "Bare", "Zeta USB"]);
        assert_eq!(
            list[0].clsid,
            GUID::from_u128(0x232685C6_6548_49D8_846D_4141A3EF7560)
        );
        assert_eq!(list[1].clsid, GUID::from_u128(0xAB));
        assert_eq!(list[1].description, "Bare");
        assert_eq!(list[2].description, "Zeta USB ASIO");
        assert!(drivers(&Fake(Vec::new())).is_empty());
    }

    #[test]
    fn clsids_parse_strictly() {
        assert!(parse_clsid("{232685C6-6548-49D8-846D-4141A3EF7560}").is_some());
        assert!(parse_clsid(" 232685C6-6548-49D8-846D-4141A3EF7560 ").is_some());
        assert!(parse_clsid("{232685C6-6548-49D8-846D-4141A3EF756}").is_none());
        assert!(parse_clsid("{232685C6+6548-49D8-846D-4141A3EF7560}").is_none());
        assert!(parse_clsid("{232685G6-6548-49D8-846D-4141A3EF7560}").is_none());
        assert!(parse_clsid("").is_none());
    }

    #[test]
    fn sample_types_round_trip() {
        for v in [
            16, 17, 18, 19, 20, 24, 25, 26, 27, 32, 33, 40, 0, 4, 8, 11, 99,
        ] {
            assert_eq!(SampleType::from_raw(v).raw(), v);
        }
        assert_eq!(SampleType::from_raw(2), SampleType::Msb(2));
        assert_eq!(SampleType::from_raw(17).name(), "Int24LSB");
        assert_eq!(SampleType::from_raw(99), SampleType::Other(99));
    }

    #[test]
    fn messages_answer_without_a_stream() {
        let _lock = mock::lock();
        assert_eq!(message(K_ENGINE_VERSION, 0), 2);
        for s in [
            K_ENGINE_VERSION,
            K_RESET_REQUEST,
            K_BUFFER_SIZE_CHANGE,
            K_RESYNC_REQUEST,
            K_LATENCIES_CHANGED,
            K_SUPPORTS_TIME_INFO,
            K_OVERLOAD,
        ] {
            assert_eq!(message(K_SELECTOR_SUPPORTED, s), 1, "{s}");
        }
        assert_eq!(message(K_SELECTOR_SUPPORTED, K_SUPPORTS_TIME_CODE), 0);
        assert_eq!(message(K_SUPPORTS_TIME_INFO, 0), 1);
        assert_eq!(message(K_SUPPORTS_TIME_CODE, 0), 0);
        assert_eq!(message(K_RESET_REQUEST, 0), 1);
        assert_eq!(message(99, 0), 0);
    }

    #[test]
    fn real_drivers_are_never_created_in_tests() {
        let r = Driver::create(&GUID::from_u128(1));
        assert!(r.is_err());
    }
}

//! VST3 plugins without the SDK (Faz 38): the interfaces a host needs, written by
//! hand, safe wrappers around a plugin's objects, the host objects a plugin calls
//! back into, module loading and the editor window.
//!
//! * ABI: every interface is a C++ class with virtual methods; on Windows the
//!   methods are `__stdcall` (`PLUGIN_API`), which is `extern "system"` here (the
//!   platform C convention on x64 and ARM64, stdcall on x86). The structs use the
//!   compiler's natural alignment (`falignpush.h` packs to 8 on x86 and 16 on
//!   64-bit targets, the natural maxima); their sizes are checked at compile time
//!   for both pointer widths.
//! * Interface ids are `INLINE_UID(l1, l2, l3, l4)` in their COM-compatible byte
//!   order (the same bytes as the GUID `{l1-l2hi-l2lo-l3l4}`), [`Tuid::new`].
//! * Threads (the SDK's rules, which the host follows): everything but
//!   `setProcessing`/`process` runs on one thread of the host that pumps window
//!   messages (the plugin's "UI thread", which also owns the editor windows);
//!   `setProcessing` and `process` run on the thread that processes audio. The
//!   wrappers of the processor are `Send` for that reason only.
//! * A plugin is third-party code: every call's result is checked; nothing here
//!   assumes that a plugin keeps to its contract beyond the memory it is given.

use std::ffi::c_void;
use std::path::Path;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use windows::core::{PCSTR, PCWSTR};
use windows::Win32::Foundation::{
    FreeLibrary, HANDLE, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, RECT, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LoadLibraryExW, LOAD_WITH_ALTERED_SEARCH_PATH,
};
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
    GetWindowLongPtrW, GetWindowRect, IsWindow, LoadCursorW, MsgWaitForMultipleObjectsEx,
    PeekMessageW, RegisterClassExW, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos,
    ShowWindow, TranslateMessage, CREATESTRUCTW, CS_DBLCLKS, CW_USEDEFAULT, GWLP_USERDATA,
    IDC_ARROW, MSG, MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOZORDER, SW_SHOWNORMAL, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_DPICHANGED,
    WM_NCCREATE, WM_NCDESTROY, WM_SIZE, WNDCLASSEXW, WS_CAPTION, WS_MAXIMIZEBOX, WS_MINIMIZEBOX,
    WS_OVERLAPPED, WS_SYSMENU, WS_THICKFRAME,
};

use super::sync::Event;
use super::{wide, wide_os, SysError};

#[doc(hidden)]
pub mod mock;

// ---- results ----------------------------------------------------------------------

/// `tresult` (the COM `HRESULT` values on Windows).
pub type TResult = i32;
pub const K_RESULT_OK: TResult = 0;
pub const K_RESULT_TRUE: TResult = K_RESULT_OK;
pub const K_RESULT_FALSE: TResult = 1;
pub const K_NO_INTERFACE: TResult = 0x8000_4002_u32 as i32;
pub const K_INVALID_ARGUMENT: TResult = 0x8007_0057_u32 as i32;
pub const K_NOT_IMPLEMENTED: TResult = 0x8000_4001_u32 as i32;
pub const K_INTERNAL_ERROR: TResult = 0x8000_4005_u32 as i32;
pub const K_NOT_INITIALIZED: TResult = 0x8000_FFFF_u32 as i32;
pub const K_OUT_OF_MEMORY: TResult = 0x8007_000E_u32 as i32;

/// The outcome of a call that returns a `tresult`: `Err` holds a result other
/// than `kResultOk`.
pub type VstResult<T> = Result<T, TResult>;

fn check(r: TResult) -> VstResult<()> {
    if r == K_RESULT_OK {
        Ok(())
    } else {
        Err(r)
    }
}

/// A short name of a `tresult` for logs and messages.
pub fn result_name(r: TResult) -> String {
    match r {
        K_RESULT_OK => "kResultOk".into(),
        K_RESULT_FALSE => "kResultFalse".into(),
        K_NO_INTERFACE => "kNoInterface".into(),
        K_INVALID_ARGUMENT => "kInvalidArgument".into(),
        K_NOT_IMPLEMENTED => "kNotImplemented".into(),
        K_INTERNAL_ERROR => "kInternalError".into(),
        K_NOT_INITIALIZED => "kNotInitialized".into(),
        K_OUT_OF_MEMORY => "kOutOfMemory".into(),
        other => format!("0x{:08X}", other as u32),
    }
}

// ---- ids -----------------------------------------------------------------------------

/// A class or interface id (`TUID`, 16 bytes) in memory order.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Tuid(pub [u8; 16]);

impl Tuid {
    /// `INLINE_UID(l1, l2, l3, l4)` with `COM_COMPATIBLE` (Windows): `l1` and the two
    /// halves of `l2` little-endian, `l3` and `l4` big-endian.
    pub const fn new(l1: u32, l2: u32, l3: u32, l4: u32) -> Tuid {
        let a = l1.to_le_bytes();
        let hi = ((l2 >> 16) as u16).to_le_bytes();
        let lo = ((l2 & 0xFFFF) as u16).to_le_bytes();
        let c = l3.to_be_bytes();
        let d = l4.to_be_bytes();
        Tuid([
            a[0], a[1], a[2], a[3], hi[0], hi[1], lo[0], lo[1], c[0], c[1], c[2], c[3], d[0], d[1],
            d[2], d[3],
        ])
    }

    /// The four values of [`Tuid::new`].
    pub fn parts(&self) -> [u32; 4] {
        let b = &self.0;
        let l1 = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        let hi = u16::from_le_bytes([b[4], b[5]]);
        let lo = u16::from_le_bytes([b[6], b[7]]);
        let l3 = u32::from_be_bytes([b[8], b[9], b[10], b[11]]);
        let l4 = u32::from_be_bytes([b[12], b[13], b[14], b[15]]);
        [l1, (u32::from(hi) << 16) | u32::from(lo), l3, l4]
    }

    /// 32 upper-case hex digits of the four values, as the SDK's `FUID::toString`
    /// prints a class id (and plugin vendors publish it).
    pub fn to_hex(&self) -> String {
        let [a, b, c, d] = self.parts();
        format!("{a:08X}{b:08X}{c:08X}{d:08X}")
    }

    /// The inverse of [`Tuid::to_hex`] (any case; nothing else accepted).
    pub fn from_hex(s: &str) -> Option<Tuid> {
        let s = s.trim();
        if s.len() != 32 || !s.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let part = |i: usize| u32::from_str_radix(&s[i * 8..i * 8 + 8], 16).ok();
        Some(Tuid::new(part(0)?, part(1)?, part(2)?, part(3)?))
    }

    pub fn is_zero(&self) -> bool {
        self.0 == [0; 16]
    }

    fn as_ptr(&self) -> *const u8 {
        self.0.as_ptr()
    }
}

/// Reads the 16 bytes at `p`.
///
/// # Safety
/// `p` must be readable for 16 bytes (or null, which gives `None`).
unsafe fn tuid_at(p: *const u8) -> Option<Tuid> {
    if p.is_null() {
        return None;
    }
    let mut t = [0u8; 16];
    // SAFETY: per the contract.
    unsafe { std::ptr::copy_nonoverlapping(p, t.as_mut_ptr(), 16) };
    Some(Tuid(t))
}

pub const IID_FUNKNOWN: Tuid = Tuid::new(0x0000_0000, 0x0000_0000, 0xC000_0000, 0x0000_0046);
pub const IID_IPLUGIN_BASE: Tuid = Tuid::new(0x2288_8DDB, 0x156E_45AE, 0x8358_B348, 0x0819_0625);
pub const IID_IPLUGIN_FACTORY: Tuid = Tuid::new(0x7A4D_811C, 0x5211_4A1F, 0xAED9_D2EE, 0x0B43_BF9F);
pub const IID_IPLUGIN_FACTORY2: Tuid =
    Tuid::new(0x0007_B650, 0xF24B_4C0B, 0xA464_EDB9, 0xF00B_2ABB);
pub const IID_IPLUGIN_FACTORY3: Tuid =
    Tuid::new(0x4555_A2AB, 0xC123_4E57, 0x9B12_2910, 0x3687_8931);
pub const IID_ICOMPONENT: Tuid = Tuid::new(0xE831_FF31, 0xF2D5_4301, 0x928E_BBEE, 0x2569_7802);
pub const IID_IAUDIO_PROCESSOR: Tuid =
    Tuid::new(0x4204_3F99, 0xB7DA_453C, 0xA569_E79D, 0x9AAE_C33D);
pub const IID_IEDIT_CONTROLLER: Tuid =
    Tuid::new(0xDCD7_BBE3, 0x7742_448D, 0xA874_AACC, 0x979C_759E);
pub const IID_ICONNECTION_POINT: Tuid =
    Tuid::new(0x70A4_156F, 0x6E6E_4026, 0x9891_48BF, 0xAA60_D8D1);
pub const IID_ICOMPONENT_HANDLER: Tuid =
    Tuid::new(0x93A0_BEA3, 0x0BD0_45DB, 0x8E89_0B0C, 0xC1E4_6AC6);
pub const IID_IHOST_APPLICATION: Tuid =
    Tuid::new(0x58E5_95CC, 0xDB2D_4969, 0x8B6A_AF8C, 0x36A6_64E5);
pub const IID_IBSTREAM: Tuid = Tuid::new(0xC3BF_6EA2, 0x3099_4752, 0x9B6B_F990, 0x1EE3_3E9B);
pub const IID_IPLUG_VIEW: Tuid = Tuid::new(0x5BC3_2507, 0xD060_49EA, 0xA615_1B52, 0x2B75_5B29);
pub const IID_IPLUG_FRAME: Tuid = Tuid::new(0x367F_AF01, 0xAFA9_4693, 0x8D4D_A2A0, 0xED08_82A3);
pub const IID_IPARAMETER_CHANGES: Tuid =
    Tuid::new(0xA477_9663, 0x0BB6_4A56, 0xB443_84A8, 0x466F_EB9D);
pub const IID_IPARAM_VALUE_QUEUE: Tuid =
    Tuid::new(0x0126_3A18, 0xED07_4F6F, 0x98C9_D356, 0x4686_F9BA);
pub const IID_IMESSAGE: Tuid = Tuid::new(0x936F_033B, 0xC6C0_47DB, 0xBB08_82F8, 0x13C1_E613);
/// `IPlugViewContentScaleSupport` (the editor at the window's DPI).
pub const IID_IPLUG_VIEW_CONTENT_SCALE: Tuid =
    Tuid::new(0x65ED_9690, 0x8AC4_4525, 0x8AAD_EF7A, 0x72EA_703F);

// ---- constants -------------------------------------------------------------------------

/// `PClassInfo::category` of a processor (`kVstAudioEffectClass`).
pub const CATEGORY_AUDIO_EFFECT: &str = "Audio Module Class";
/// `PClassInfo::category` of an edit controller (`kVstComponentControllerClass`).
pub const CATEGORY_CONTROLLER: &str = "Component Controller Class";
/// `PClassInfo::kManyInstances`.
pub const MANY_INSTANCES: i32 = 0x7FFF_FFFF;

/// `MediaTypes`, `BusDirections`, `BusTypes`.
pub const MEDIA_AUDIO: i32 = 0;
pub const MEDIA_EVENT: i32 = 1;
pub const DIR_INPUT: i32 = 0;
pub const DIR_OUTPUT: i32 = 1;
pub const BUS_MAIN: i32 = 0;
pub const BUS_AUX: i32 = 1;
/// `BusInfo::kDefaultActive`.
pub const BUS_DEFAULT_ACTIVE: u32 = 1;

/// `ProcessModes`, `SymbolicSampleSizes`.
pub const MODE_REALTIME: i32 = 0;
pub const SAMPLE_32: i32 = 0;
pub const SAMPLE_64: i32 = 1;

/// `ProcessContext::StatesAndFlags`.
pub const CTX_PLAYING: u32 = 1 << 1;
pub const CTX_PROJECT_TIME_MUSIC_VALID: u32 = 1 << 9;
pub const CTX_TEMPO_VALID: u32 = 1 << 10;
pub const CTX_TIME_SIG_VALID: u32 = 1 << 13;

/// `ParameterInfo::ParameterFlags`.
pub const PARAM_CAN_AUTOMATE: i32 = 1;
pub const PARAM_READ_ONLY: i32 = 1 << 1;
pub const PARAM_WRAP_AROUND: i32 = 1 << 2;
pub const PARAM_IS_LIST: i32 = 1 << 3;
pub const PARAM_HIDDEN: i32 = 1 << 4;
pub const PARAM_PROGRAM_CHANGE: i32 = 1 << 15;
pub const PARAM_BYPASS: i32 = 1 << 16;

/// `RestartFlags`.
pub const RESTART_RELOAD_COMPONENT: i32 = 1;
pub const RESTART_IO_CHANGED: i32 = 1 << 1;
pub const RESTART_PARAM_VALUES_CHANGED: i32 = 1 << 2;
pub const RESTART_LATENCY_CHANGED: i32 = 1 << 3;
pub const RESTART_PARAM_TITLES_CHANGED: i32 = 1 << 4;

/// `IStreamSeekMode`.
pub const SEEK_SET: i32 = 0;
pub const SEEK_CUR: i32 = 1;
pub const SEEK_END: i32 = 2;

/// Speakers and arrangements (`vstspeaker.h`).
pub mod speaker {
    pub const L: u64 = 1;
    pub const R: u64 = 1 << 1;
    pub const C: u64 = 1 << 2;
    pub const LFE: u64 = 1 << 3;
    pub const LS: u64 = 1 << 4;
    pub const RS: u64 = 1 << 5;
    pub const SL: u64 = 1 << 9;
    pub const SR: u64 = 1 << 10;
    pub const M: u64 = 1 << 19;
    pub const EMPTY: u64 = 0;
    pub const MONO: u64 = M;
    pub const STEREO: u64 = L | R;
    pub const K30_CINE: u64 = L | R | C;
    pub const K40_MUSIC: u64 = L | R | LS | RS;
    pub const K50: u64 = L | R | C | LS | RS;
    pub const K51: u64 = L | R | C | LFE | LS | RS;
    pub const K71_MUSIC: u64 = K51 | SL | SR;

    /// Channels of an arrangement.
    pub fn channels(arr: u64) -> usize {
        arr.count_ones() as usize
    }

    /// The arrangement of a stream of `n` channels in the WAVE order Lorem's
    /// channel map produces (none for counts without a usual layout).
    pub fn for_channels(n: usize) -> Option<u64> {
        Some(match n {
            1 => MONO,
            2 => STEREO,
            3 => K30_CINE,
            4 => K40_MUSIC,
            5 => K50,
            6 => K51,
            8 => K71_MUSIC,
            _ => return None,
        })
    }
}

/// The editor view type (`ViewType::kEditor`) and the platform (`kPlatformTypeHWND`).
const VIEW_EDITOR: &[u8] = b"editor\0";
const PLATFORM_HWND: &[u8] = b"HWND\0";

// ---- structs -----------------------------------------------------------------------------

/// `String128`: UTF-16, NUL-terminated within 128 units.
pub type String128 = [u16; 128];

/// `PFactoryInfo`.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct PFactoryInfo {
    pub vendor: [u8; 64],
    pub url: [u8; 256],
    pub email: [u8; 128],
    pub flags: i32,
}

/// `PClassInfo`.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct PClassInfo {
    pub cid: Tuid,
    pub cardinality: i32,
    pub category: [u8; 32],
    pub name: [u8; 64],
}

/// `PClassInfo2`.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct PClassInfo2 {
    pub cid: Tuid,
    pub cardinality: i32,
    pub category: [u8; 32],
    pub name: [u8; 64],
    pub class_flags: u32,
    pub sub_categories: [u8; 128],
    pub vendor: [u8; 64],
    pub version: [u8; 64],
    pub sdk_version: [u8; 64],
}

/// `PClassInfoW`.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct PClassInfoW {
    pub cid: Tuid,
    pub cardinality: i32,
    pub category: [u8; 32],
    pub name: [u16; 64],
    pub class_flags: u32,
    pub sub_categories: [u8; 128],
    pub vendor: [u16; 64],
    pub version: [u16; 64],
    pub sdk_version: [u16; 64],
}

/// `BusInfo`.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct BusInfo {
    pub media_type: i32,
    pub direction: i32,
    pub channel_count: i32,
    pub name: String128,
    pub bus_type: i32,
    pub flags: u32,
}

/// `RoutingInfo`.
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct RoutingInfo {
    pub media_type: i32,
    pub bus_index: i32,
    pub channel: i32,
}

/// `ProcessSetup`.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct ProcessSetup {
    pub process_mode: i32,
    pub symbolic_sample_size: i32,
    pub max_samples_per_block: i32,
    pub sample_rate: f64,
}

/// `AudioBusBuffers` (the 32-bit member of the buffer union only).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct AudioBusBuffers {
    pub num_channels: i32,
    pub silence_flags: u64,
    pub channel_buffers32: *mut *mut f32,
}

/// `Chord` and `FrameRate` of [`ProcessContext`].
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct Chord {
    pub key_note: u8,
    pub root_note: u8,
    pub chord_mask: i16,
}

#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct FrameRate {
    pub frames_per_second: u32,
    pub flags: u32,
}

/// `ProcessContext`.
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub struct ProcessContext {
    pub state: u32,
    pub sample_rate: f64,
    pub project_time_samples: i64,
    pub system_time: i64,
    pub continous_time_samples: i64,
    pub project_time_music: f64,
    pub bar_position_music: f64,
    pub cycle_start_music: f64,
    pub cycle_end_music: f64,
    pub tempo: f64,
    pub time_sig_numerator: i32,
    pub time_sig_denominator: i32,
    pub chord: Chord,
    pub smpte_offset_subframes: i32,
    pub frame_rate: FrameRate,
    pub samples_to_next_clock: i32,
}

/// `ProcessData`.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct ProcessData {
    pub process_mode: i32,
    pub symbolic_sample_size: i32,
    pub num_samples: i32,
    pub num_inputs: i32,
    pub num_outputs: i32,
    pub inputs: *mut AudioBusBuffers,
    pub outputs: *mut AudioBusBuffers,
    pub input_parameter_changes: *mut c_void,
    pub output_parameter_changes: *mut c_void,
    pub input_events: *mut c_void,
    pub output_events: *mut c_void,
    pub process_context: *mut ProcessContext,
}

/// `ParameterInfo`.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct ParameterInfo {
    pub id: u32,
    pub title: String128,
    pub short_title: String128,
    pub units: String128,
    pub step_count: i32,
    pub default_normalized_value: f64,
    pub unit_id: i32,
    pub flags: i32,
}

/// `ViewRect`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ViewRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl ViewRect {
    pub fn sized(w: i32, h: i32) -> ViewRect {
        ViewRect {
            left: 0,
            top: 0,
            right: w,
            bottom: h,
        }
    }

    pub fn width(&self) -> i32 {
        self.right - self.left
    }

    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

const PTR: usize = std::mem::size_of::<*mut c_void>();
const _: () = assert!(std::mem::size_of::<Tuid>() == 16);
const _: () = assert!(std::mem::size_of::<PFactoryInfo>() == 452);
const _: () = assert!(std::mem::size_of::<PClassInfo>() == 116);
const _: () = assert!(std::mem::size_of::<PClassInfo2>() == 440);
const _: () = assert!(std::mem::size_of::<PClassInfoW>() == 696);
const _: () = assert!(std::mem::size_of::<BusInfo>() == 276);
const _: () = assert!(std::mem::size_of::<RoutingInfo>() == 12);
const _: () = assert!(std::mem::size_of::<ProcessSetup>() == 24);
const _: () = assert!(std::mem::size_of::<AudioBusBuffers>() == 16 + 8);
const _: () = assert!(std::mem::size_of::<ProcessContext>() == 112);
const _: () = assert!(std::mem::size_of::<ProcessData>() == if PTR == 8 { 80 } else { 48 });
const _: () = assert!(std::mem::size_of::<ParameterInfo>() == 792);
const _: () = assert!(std::mem::size_of::<ViewRect>() == 16);
const _: () = assert!(std::mem::align_of::<ProcessContext>() == 8);

// ---- vtables -------------------------------------------------------------------------------

/// `FUnknown`.
#[repr(C)]
pub struct FUnknownVtbl {
    pub query_interface: unsafe extern "system" fn(*mut c_void, *const u8, *mut *mut c_void) -> i32,
    pub add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    pub release: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
pub struct IPluginFactoryVtbl {
    pub base: FUnknownVtbl,
    pub get_factory_info: unsafe extern "system" fn(*mut c_void, *mut PFactoryInfo) -> i32,
    pub count_classes: unsafe extern "system" fn(*mut c_void) -> i32,
    pub get_class_info: unsafe extern "system" fn(*mut c_void, i32, *mut PClassInfo) -> i32,
    pub create_instance:
        unsafe extern "system" fn(*mut c_void, *const u8, *const u8, *mut *mut c_void) -> i32,
}

#[repr(C)]
pub struct IPluginFactory2Vtbl {
    pub base: IPluginFactoryVtbl,
    pub get_class_info2: unsafe extern "system" fn(*mut c_void, i32, *mut PClassInfo2) -> i32,
}

#[repr(C)]
pub struct IPluginFactory3Vtbl {
    pub base: IPluginFactory2Vtbl,
    pub get_class_info_unicode:
        unsafe extern "system" fn(*mut c_void, i32, *mut PClassInfoW) -> i32,
    pub set_host_context: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
}

#[repr(C)]
pub struct IPluginBaseVtbl {
    pub base: FUnknownVtbl,
    pub initialize: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    pub terminate: unsafe extern "system" fn(*mut c_void) -> i32,
}

#[repr(C)]
pub struct IComponentVtbl {
    pub base: IPluginBaseVtbl,
    pub get_controller_class_id: unsafe extern "system" fn(*mut c_void, *mut u8) -> i32,
    pub set_io_mode: unsafe extern "system" fn(*mut c_void, i32) -> i32,
    pub get_bus_count: unsafe extern "system" fn(*mut c_void, i32, i32) -> i32,
    pub get_bus_info: unsafe extern "system" fn(*mut c_void, i32, i32, i32, *mut BusInfo) -> i32,
    pub get_routing_info:
        unsafe extern "system" fn(*mut c_void, *mut RoutingInfo, *mut RoutingInfo) -> i32,
    pub activate_bus: unsafe extern "system" fn(*mut c_void, i32, i32, i32, u8) -> i32,
    pub set_active: unsafe extern "system" fn(*mut c_void, u8) -> i32,
    pub set_state: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    pub get_state: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
}

#[repr(C)]
pub struct IAudioProcessorVtbl {
    pub base: FUnknownVtbl,
    pub set_bus_arrangements:
        unsafe extern "system" fn(*mut c_void, *mut u64, i32, *mut u64, i32) -> i32,
    pub get_bus_arrangement: unsafe extern "system" fn(*mut c_void, i32, i32, *mut u64) -> i32,
    pub can_process_sample_size: unsafe extern "system" fn(*mut c_void, i32) -> i32,
    pub get_latency_samples: unsafe extern "system" fn(*mut c_void) -> u32,
    pub setup_processing: unsafe extern "system" fn(*mut c_void, *mut ProcessSetup) -> i32,
    pub set_processing: unsafe extern "system" fn(*mut c_void, u8) -> i32,
    pub process: unsafe extern "system" fn(*mut c_void, *mut ProcessData) -> i32,
    pub get_tail_samples: unsafe extern "system" fn(*mut c_void) -> u32,
}

#[repr(C)]
pub struct IEditControllerVtbl {
    pub base: IPluginBaseVtbl,
    pub set_component_state: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    pub set_state: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    pub get_state: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    pub get_parameter_count: unsafe extern "system" fn(*mut c_void) -> i32,
    pub get_parameter_info: unsafe extern "system" fn(*mut c_void, i32, *mut ParameterInfo) -> i32,
    pub get_param_string_by_value:
        unsafe extern "system" fn(*mut c_void, u32, f64, *mut u16) -> i32,
    pub get_param_value_by_string:
        unsafe extern "system" fn(*mut c_void, u32, *mut u16, *mut f64) -> i32,
    pub normalized_param_to_plain: unsafe extern "system" fn(*mut c_void, u32, f64) -> f64,
    pub plain_param_to_normalized: unsafe extern "system" fn(*mut c_void, u32, f64) -> f64,
    pub get_param_normalized: unsafe extern "system" fn(*mut c_void, u32) -> f64,
    pub set_param_normalized: unsafe extern "system" fn(*mut c_void, u32, f64) -> i32,
    pub set_component_handler: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    pub create_view: unsafe extern "system" fn(*mut c_void, *const u8) -> *mut c_void,
}

#[repr(C)]
pub struct IConnectionPointVtbl {
    pub base: FUnknownVtbl,
    pub connect: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    pub disconnect: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    pub notify: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
}

#[repr(C)]
pub struct IBStreamVtbl {
    pub base: FUnknownVtbl,
    pub read: unsafe extern "system" fn(*mut c_void, *mut c_void, i32, *mut i32) -> i32,
    pub write: unsafe extern "system" fn(*mut c_void, *mut c_void, i32, *mut i32) -> i32,
    pub seek: unsafe extern "system" fn(*mut c_void, i64, i32, *mut i64) -> i32,
    pub tell: unsafe extern "system" fn(*mut c_void, *mut i64) -> i32,
}

#[repr(C)]
pub struct IPlugViewVtbl {
    pub base: FUnknownVtbl,
    pub is_platform_type_supported: unsafe extern "system" fn(*mut c_void, *const u8) -> i32,
    pub attached: unsafe extern "system" fn(*mut c_void, *mut c_void, *const u8) -> i32,
    pub removed: unsafe extern "system" fn(*mut c_void) -> i32,
    pub on_wheel: unsafe extern "system" fn(*mut c_void, f32) -> i32,
    pub on_key_down: unsafe extern "system" fn(*mut c_void, u16, i16, i16) -> i32,
    pub on_key_up: unsafe extern "system" fn(*mut c_void, u16, i16, i16) -> i32,
    pub get_size: unsafe extern "system" fn(*mut c_void, *mut ViewRect) -> i32,
    pub on_size: unsafe extern "system" fn(*mut c_void, *mut ViewRect) -> i32,
    pub on_focus: unsafe extern "system" fn(*mut c_void, u8) -> i32,
    pub set_frame: unsafe extern "system" fn(*mut c_void, *mut c_void) -> i32,
    pub can_resize: unsafe extern "system" fn(*mut c_void) -> i32,
    pub check_size_constraint: unsafe extern "system" fn(*mut c_void, *mut ViewRect) -> i32,
}

#[repr(C)]
pub struct IPlugFrameVtbl {
    pub base: FUnknownVtbl,
    pub resize_view: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut ViewRect) -> i32,
}

#[repr(C)]
pub struct IPlugViewContentScaleVtbl {
    pub base: FUnknownVtbl,
    pub set_content_scale_factor: unsafe extern "system" fn(*mut c_void, f32) -> i32,
}

#[repr(C)]
pub struct IHostApplicationVtbl {
    pub base: FUnknownVtbl,
    pub get_name: unsafe extern "system" fn(*mut c_void, *mut u16) -> i32,
    pub create_instance:
        unsafe extern "system" fn(*mut c_void, *const u8, *const u8, *mut *mut c_void) -> i32,
}

#[repr(C)]
pub struct IComponentHandlerVtbl {
    pub base: FUnknownVtbl,
    pub begin_edit: unsafe extern "system" fn(*mut c_void, u32) -> i32,
    pub perform_edit: unsafe extern "system" fn(*mut c_void, u32, f64) -> i32,
    pub end_edit: unsafe extern "system" fn(*mut c_void, u32) -> i32,
    pub restart_component: unsafe extern "system" fn(*mut c_void, i32) -> i32,
}

#[repr(C)]
pub struct IParameterChangesVtbl {
    pub base: FUnknownVtbl,
    pub get_parameter_count: unsafe extern "system" fn(*mut c_void) -> i32,
    pub get_parameter_data: unsafe extern "system" fn(*mut c_void, i32) -> *mut c_void,
    pub add_parameter_data:
        unsafe extern "system" fn(*mut c_void, *const u32, *mut i32) -> *mut c_void,
}

#[repr(C)]
pub struct IParamValueQueueVtbl {
    pub base: FUnknownVtbl,
    pub get_parameter_id: unsafe extern "system" fn(*mut c_void) -> u32,
    pub get_point_count: unsafe extern "system" fn(*mut c_void) -> i32,
    pub get_point: unsafe extern "system" fn(*mut c_void, i32, *mut i32, *mut f64) -> i32,
    pub add_point: unsafe extern "system" fn(*mut c_void, i32, f64, *mut i32) -> i32,
}

// ---- text helpers ---------------------------------------------------------------------------

/// Text up to the first NUL of a plugin's `char8` buffer (UTF-8; other bytes as
/// Latin-1).
pub fn c_text(bytes: &[u8]) -> String {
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

/// Text up to the first NUL of a `char16` buffer.
pub fn w_text(units: &[u16]) -> String {
    super::from_wide(units).trim().to_string()
}

/// `s` into a NUL-terminated `char8` buffer (cut at a character boundary).
pub fn put_c_text(dst: &mut [u8], s: &str) {
    if dst.is_empty() {
        return;
    }
    let mut n = s.len().min(dst.len() - 1);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    dst[..n].copy_from_slice(&s.as_bytes()[..n]);
    dst[n..].fill(0);
}

/// `s` into a NUL-terminated `char16` buffer.
pub fn put_w_text(dst: &mut [u16], s: &str) {
    if dst.is_empty() {
        return;
    }
    let mut n = 0;
    for u in s.encode_utf16() {
        if n + 1 >= dst.len() {
            break;
        }
        dst[n] = u;
        n += 1;
    }
    dst[n..].fill(0);
}

// ---- owned references -------------------------------------------------------------------------

/// One owned reference to a plugin object (any interface): released on drop.
pub struct Obj(NonNull<c_void>);

impl Obj {
    /// Takes over one reference.
    ///
    /// # Safety
    /// `p` must be a live object implementing `FUnknown` whose reference the caller
    /// hands over.
    pub unsafe fn from_raw(p: NonNull<c_void>) -> Obj {
        Obj(p)
    }

    pub fn raw(&self) -> *mut c_void {
        self.0.as_ptr()
    }

    fn unknown(&self) -> &FUnknownVtbl {
        // SAFETY: a live object's first field is its vtable pointer; every VST3
        // vtable starts with the `FUnknown` methods.
        unsafe { &**(self.raw() as *const *const FUnknownVtbl) }
    }

    /// The vtable as `T`.
    ///
    /// # Safety
    /// The object must implement the interface whose vtable layout `T` is (the
    /// pointer came from `queryInterface` / `createInstance` for that interface).
    unsafe fn vt<T>(&self) -> &T {
        // SAFETY: per the contract.
        unsafe { &**(self.raw() as *const *const T) }
    }

    /// `queryInterface(iid)`: a new reference, if the object has the interface.
    pub fn query(&self, iid: &Tuid) -> Option<Obj> {
        let mut out: *mut c_void = std::ptr::null_mut();
        // SAFETY: method call on a live object with a 16-byte id and an out pointer.
        let r = unsafe { (self.unknown().query_interface)(self.raw(), iid.as_ptr(), &mut out) };
        if r != K_RESULT_OK {
            return None;
        }
        // SAFETY: success hands over one reference to the interface asked for.
        NonNull::new(out).map(|p| unsafe { Obj::from_raw(p) })
    }

    /// Another owned reference to the same interface.
    pub fn clone_ref(&self) -> Obj {
        // SAFETY: method call on a live object; the new count backs the new value.
        unsafe { (self.unknown().add_ref)(self.raw()) };
        Obj(self.0)
    }

    /// The same object (identity through `FUnknown`, as COM defines it).
    pub fn same_object(&self, other: &Obj) -> bool {
        match (self.query(&IID_FUNKNOWN), other.query(&IID_FUNKNOWN)) {
            (Some(a), Some(b)) => a.raw() == b.raw(),
            _ => self.raw() == other.raw(),
        }
    }
}

impl Drop for Obj {
    fn drop(&mut self) {
        // SAFETY: releases the reference this value owns.
        unsafe { (self.unknown().release)(self.raw()) };
    }
}

// ---- the factory -------------------------------------------------------------------------------

/// What a factory says about one of its classes (the richest `getClassInfo*`
/// the factory has).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClassInfo {
    pub cid: Tuid,
    pub category: String,
    pub name: String,
    pub sub_categories: String,
    pub vendor: String,
    pub version: String,
    pub sdk_version: String,
}

impl ClassInfo {
    /// An audio processor ("Audio Module Class") whose sub-categories name it an
    /// effect (`Fx…`, or none given).
    pub fn is_effect(&self) -> bool {
        if self.category != CATEGORY_AUDIO_EFFECT {
            return false;
        }
        let subs: Vec<&str> = self.sub_categories.split('|').map(str::trim).collect();
        let instrument = subs
            .iter()
            .any(|s| s.eq_ignore_ascii_case("Instrument") || s.eq_ignore_ascii_case("Synth"));
        let fx = subs.iter().any(|s| s.eq_ignore_ascii_case("Fx"));
        fx || (!instrument && self.sub_categories.trim().is_empty())
    }
}

/// `IPluginFactory` (and its versions 2 and 3, asked for once).
pub struct Factory {
    obj: Obj,
    v2: Option<Obj>,
    v3: Option<Obj>,
}

impl Factory {
    /// Takes over the factory reference `obj`.
    pub fn new(obj: Obj) -> Factory {
        let v2 = obj.query(&IID_IPLUGIN_FACTORY2);
        let v3 = obj.query(&IID_IPLUGIN_FACTORY3);
        Factory { obj, v2, v3 }
    }

    fn vt(&self) -> &IPluginFactoryVtbl {
        // SAFETY: `obj` is the object `GetPluginFactory` returned, an IPluginFactory.
        unsafe { self.obj.vt() }
    }

    /// The vendor (`getFactoryInfo`).
    pub fn vendor(&self) -> String {
        // SAFETY: a zeroed `PFactoryInfo` is valid (bytes and an integer).
        let mut info: PFactoryInfo = unsafe { std::mem::zeroed() };
        // SAFETY: method call with a writable struct of the SDK layout.
        let r = unsafe { (self.vt().get_factory_info)(self.obj.raw(), &mut info) };
        if r == K_RESULT_OK {
            c_text(&info.vendor)
        } else {
            String::new()
        }
    }

    pub fn count(&self) -> usize {
        // SAFETY: method call on the live factory.
        let n = unsafe { (self.vt().count_classes)(self.obj.raw()) };
        usize::try_from(n).unwrap_or(0).min(4096)
    }

    /// Class `index`, from the richest info the factory gives.
    pub fn class_info(&self, index: usize) -> Option<ClassInfo> {
        let i = i32::try_from(index).ok()?;
        if let Some(f3) = &self.v3 {
            // SAFETY: a zeroed `PClassInfoW` is valid (bytes and integers).
            let mut w: PClassInfoW = unsafe { std::mem::zeroed() };
            // SAFETY: `v3` answered IPluginFactory3; method call with a writable struct.
            let r = unsafe {
                (f3.vt::<IPluginFactory3Vtbl>().get_class_info_unicode)(f3.raw(), i, &mut w)
            };
            if r == K_RESULT_OK {
                return Some(ClassInfo {
                    cid: w.cid,
                    category: c_text(&w.category),
                    name: w_text(&w.name),
                    sub_categories: c_text(&w.sub_categories),
                    vendor: w_text(&w.vendor),
                    version: w_text(&w.version),
                    sdk_version: w_text(&w.sdk_version),
                });
            }
        }
        if let Some(f2) = &self.v2 {
            // SAFETY: as above with `PClassInfo2`.
            let mut c: PClassInfo2 = unsafe { std::mem::zeroed() };
            // SAFETY: `v2` answered IPluginFactory2; method call with a writable struct.
            let r =
                unsafe { (f2.vt::<IPluginFactory2Vtbl>().get_class_info2)(f2.raw(), i, &mut c) };
            if r == K_RESULT_OK {
                return Some(ClassInfo {
                    cid: c.cid,
                    category: c_text(&c.category),
                    name: c_text(&c.name),
                    sub_categories: c_text(&c.sub_categories),
                    vendor: c_text(&c.vendor),
                    version: c_text(&c.version),
                    sdk_version: c_text(&c.sdk_version),
                });
            }
        }
        // SAFETY: as above with `PClassInfo`.
        let mut c: PClassInfo = unsafe { std::mem::zeroed() };
        // SAFETY: method call with a writable struct of the SDK layout.
        let r = unsafe { (self.vt().get_class_info)(self.obj.raw(), i, &mut c) };
        (r == K_RESULT_OK).then(|| ClassInfo {
            cid: c.cid,
            category: c_text(&c.category),
            name: c_text(&c.name),
            ..ClassInfo::default()
        })
    }

    /// Every class the factory lists.
    pub fn classes(&self) -> Vec<ClassInfo> {
        (0..self.count())
            .filter_map(|i| self.class_info(i))
            .collect()
    }

    /// `setHostContext` (factory version 3 only).
    pub fn set_host_context(&self) {
        if let Some(f3) = &self.v3 {
            // SAFETY: `v3` answered IPluginFactory3; the host context is a static
            // object that lives for the whole process.
            unsafe { (f3.vt::<IPluginFactory3Vtbl>().set_host_context)(f3.raw(), host_context()) };
        }
    }

    /// `createInstance(cid, iid)`.
    pub fn create(&self, cid: &Tuid, iid: &Tuid) -> VstResult<Obj> {
        let mut out: *mut c_void = std::ptr::null_mut();
        // SAFETY: method call with two 16-byte ids and an out pointer.
        let r = unsafe {
            (self.vt().create_instance)(self.obj.raw(), cid.as_ptr(), iid.as_ptr(), &mut out)
        };
        check(r)?;
        // SAFETY: success hands over one reference to the interface asked for.
        NonNull::new(out)
            .map(|p| unsafe { Obj::from_raw(p) })
            .ok_or(K_NO_INTERFACE)
    }
}

// ---- the plugin's objects --------------------------------------------------------------------------

/// `IComponent` (with `IPluginBase`).
pub struct Component(Obj);

/// `IAudioProcessor`. `Send`: the SDK has `setProcessing` and `process` called on
/// the audio thread, which is not the thread that made the object; the host calls
/// nothing else through this wrapper.
pub struct Processor(Obj);

// SAFETY: see the type's docs; the object is reference-counted and the host moves
// the one wrapper between threads without sharing it.
unsafe impl Send for Processor {}

/// `IEditController` (with `IPluginBase`).
pub struct Controller(Obj);

/// `IPlugView`.
pub struct View(Obj);

/// A bus as `getBusInfo` gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bus {
    pub channels: i32,
    pub name: String,
    pub main: bool,
    pub default_active: bool,
}

/// A parameter as `getParameterInfo` gives it.
#[derive(Clone, Debug, PartialEq)]
pub struct Param {
    pub id: u32,
    pub title: String,
    pub short_title: String,
    pub units: String,
    pub step_count: i32,
    pub default_normalized: f64,
    pub flags: i32,
}

impl Component {
    pub fn new(obj: Obj) -> Component {
        Component(obj)
    }

    pub fn obj(&self) -> &Obj {
        &self.0
    }

    fn vt(&self) -> &IComponentVtbl {
        // SAFETY: made by `createInstance(cid, IComponent)` (see `new`'s callers).
        unsafe { self.0.vt() }
    }

    pub fn initialize(&self) -> VstResult<()> {
        // SAFETY: method call; the host context is a process-wide static object.
        check(unsafe { (self.vt().base.initialize)(self.0.raw(), host_context()) })
    }

    pub fn terminate(&self) -> VstResult<()> {
        // SAFETY: method call on the live object.
        check(unsafe { (self.vt().base.terminate)(self.0.raw()) })
    }

    /// The edit controller's class (`None`: zero or not given).
    pub fn controller_class(&self) -> Option<Tuid> {
        let mut t = Tuid::default();
        // SAFETY: method call with a writable 16-byte buffer.
        let r = unsafe { (self.vt().get_controller_class_id)(self.0.raw(), t.0.as_mut_ptr()) };
        (r == K_RESULT_OK && !t.is_zero()).then_some(t)
    }

    pub fn bus_count(&self, media: i32, dir: i32) -> i32 {
        // SAFETY: method call on the live object.
        let n = unsafe { (self.vt().get_bus_count)(self.0.raw(), media, dir) };
        n.clamp(0, 64)
    }

    pub fn bus_info(&self, media: i32, dir: i32, index: i32) -> VstResult<Bus> {
        // SAFETY: a zeroed `BusInfo` is valid (integers and UTF-16 units).
        let mut b: BusInfo = unsafe { std::mem::zeroed() };
        // SAFETY: method call with a writable struct of the SDK layout.
        check(unsafe { (self.vt().get_bus_info)(self.0.raw(), media, dir, index, &mut b) })?;
        Ok(Bus {
            channels: b.channel_count,
            name: w_text(&b.name),
            main: b.bus_type == BUS_MAIN,
            default_active: b.flags & BUS_DEFAULT_ACTIVE != 0,
        })
    }

    pub fn activate_bus(&self, media: i32, dir: i32, index: i32, on: bool) -> VstResult<()> {
        // SAFETY: method call on the live object.
        check(unsafe { (self.vt().activate_bus)(self.0.raw(), media, dir, index, u8::from(on)) })
    }

    pub fn set_active(&self, on: bool) -> VstResult<()> {
        // SAFETY: method call on the live object.
        check(unsafe { (self.vt().set_active)(self.0.raw(), u8::from(on)) })
    }

    /// `setState` from `data`.
    pub fn set_state(&self, data: &[u8]) -> VstResult<()> {
        let s = Stream::new(data.to_vec());
        // SAFETY: method call with a live host stream the call may read.
        check(unsafe { (self.vt().set_state)(self.0.raw(), s.raw()) })
    }

    /// `getState` into new bytes.
    pub fn get_state(&self) -> VstResult<Vec<u8>> {
        let s = Stream::new(Vec::new());
        // SAFETY: method call with a live host stream the call may write.
        check(unsafe { (self.vt().get_state)(self.0.raw(), s.raw()) })?;
        Ok(s.data())
    }

    /// `queryInterface(IAudioProcessor)`.
    pub fn processor(&self) -> Option<Processor> {
        self.0.query(&IID_IAUDIO_PROCESSOR).map(Processor)
    }

    /// The component's own controller (a single-object plugin).
    pub fn as_controller(&self) -> Option<Controller> {
        self.0.query(&IID_IEDIT_CONTROLLER).map(Controller)
    }

    pub fn connection_point(&self) -> Option<ConnectionPoint> {
        self.0.query(&IID_ICONNECTION_POINT).map(ConnectionPoint)
    }
}

impl Processor {
    fn vt(&self) -> &IAudioProcessorVtbl {
        // SAFETY: made by `queryInterface(IAudioProcessor)`.
        unsafe { self.0.vt() }
    }

    /// `setBusArrangements`; true when the plugin took them (`kResultTrue`).
    pub fn set_bus_arrangements(&self, inputs: &[u64], outputs: &[u64]) -> VstResult<()> {
        let mut ins = inputs.to_vec();
        let mut outs = outputs.to_vec();
        let ip = if ins.is_empty() {
            std::ptr::null_mut()
        } else {
            ins.as_mut_ptr()
        };
        let op = if outs.is_empty() {
            std::ptr::null_mut()
        } else {
            outs.as_mut_ptr()
        };
        // SAFETY: method call with arrays of the counts given.
        check(unsafe {
            (self.vt().set_bus_arrangements)(
                self.0.raw(),
                ip,
                ins.len() as i32,
                op,
                outs.len() as i32,
            )
        })
    }

    pub fn bus_arrangement(&self, dir: i32, index: i32) -> VstResult<u64> {
        let mut a = 0u64;
        // SAFETY: method call with a writable out value.
        check(unsafe { (self.vt().get_bus_arrangement)(self.0.raw(), dir, index, &mut a) })?;
        Ok(a)
    }

    pub fn can_process_32(&self) -> bool {
        // SAFETY: method call on the live object.
        unsafe { (self.vt().can_process_sample_size)(self.0.raw(), SAMPLE_32) == K_RESULT_TRUE }
    }

    pub fn latency(&self) -> u32 {
        // SAFETY: method call on the live object.
        unsafe { (self.vt().get_latency_samples)(self.0.raw()) }
    }

    pub fn tail(&self) -> u32 {
        // SAFETY: method call on the live object.
        unsafe { (self.vt().get_tail_samples)(self.0.raw()) }
    }

    pub fn setup(&self, setup: ProcessSetup) -> VstResult<()> {
        let mut s = setup;
        // SAFETY: method call with a valid struct of the SDK layout.
        check(unsafe { (self.vt().setup_processing)(self.0.raw(), &mut s) })
    }

    /// `setProcessing`. Allocation-free.
    pub fn set_processing(&self, on: bool) -> TResult {
        // SAFETY: method call on the live object.
        unsafe { (self.vt().set_processing)(self.0.raw(), u8::from(on)) }
    }

    /// `process` with `data`. Allocation-free on the host's side.
    ///
    /// # Safety
    /// Every pointer in `data` must be valid for what it describes (buses with
    /// `num_channels` channel pointers to `num_samples` samples each, the
    /// parameter-change objects and the context) for the duration of the call.
    pub unsafe fn process(&self, data: &mut ProcessData) -> TResult {
        // SAFETY: per the contract.
        unsafe { (self.vt().process)(self.0.raw(), data) }
    }
}

impl Controller {
    pub fn new(obj: Obj) -> Controller {
        Controller(obj)
    }

    pub fn obj(&self) -> &Obj {
        &self.0
    }

    fn vt(&self) -> &IEditControllerVtbl {
        // SAFETY: made by `createInstance(cid, IEditController)` or
        // `queryInterface(IEditController)`.
        unsafe { self.0.vt() }
    }

    pub fn initialize(&self) -> VstResult<()> {
        // SAFETY: method call; the host context is a process-wide static object.
        check(unsafe { (self.vt().base.initialize)(self.0.raw(), host_context()) })
    }

    pub fn terminate(&self) -> VstResult<()> {
        // SAFETY: method call on the live object.
        check(unsafe { (self.vt().base.terminate)(self.0.raw()) })
    }

    pub fn set_component_state(&self, data: &[u8]) -> VstResult<()> {
        let s = Stream::new(data.to_vec());
        // SAFETY: method call with a live host stream the call may read.
        check(unsafe { (self.vt().set_component_state)(self.0.raw(), s.raw()) })
    }

    pub fn set_state(&self, data: &[u8]) -> VstResult<()> {
        let s = Stream::new(data.to_vec());
        // SAFETY: method call with a live host stream the call may read.
        check(unsafe { (self.vt().set_state)(self.0.raw(), s.raw()) })
    }

    pub fn get_state(&self) -> VstResult<Vec<u8>> {
        let s = Stream::new(Vec::new());
        // SAFETY: method call with a live host stream the call may write.
        check(unsafe { (self.vt().get_state)(self.0.raw(), s.raw()) })?;
        Ok(s.data())
    }

    pub fn param_count(&self) -> usize {
        // SAFETY: method call on the live object.
        let n = unsafe { (self.vt().get_parameter_count)(self.0.raw()) };
        usize::try_from(n).unwrap_or(0).min(65_536)
    }

    pub fn param_info(&self, index: usize) -> VstResult<Param> {
        let i = i32::try_from(index).map_err(|_| K_INVALID_ARGUMENT)?;
        // SAFETY: a zeroed `ParameterInfo` is valid (integers, a float, UTF-16).
        let mut p: ParameterInfo = unsafe { std::mem::zeroed() };
        // SAFETY: method call with a writable struct of the SDK layout.
        check(unsafe { (self.vt().get_parameter_info)(self.0.raw(), i, &mut p) })?;
        Ok(Param {
            id: p.id,
            title: w_text(&p.title),
            short_title: w_text(&p.short_title),
            units: w_text(&p.units),
            step_count: p.step_count,
            default_normalized: p.default_normalized_value,
            flags: p.flags,
        })
    }

    /// The plugin's text for `value` of parameter `id`.
    pub fn param_text(&self, id: u32, value: f64) -> Option<String> {
        let mut s: String128 = [0; 128];
        // SAFETY: method call with a writable 128-unit buffer.
        let r = unsafe {
            (self.vt().get_param_string_by_value)(self.0.raw(), id, value, s.as_mut_ptr())
        };
        (r == K_RESULT_OK).then(|| w_text(&s))
    }

    pub fn param_normalized(&self, id: u32) -> f64 {
        // SAFETY: method call on the live object.
        unsafe { (self.vt().get_param_normalized)(self.0.raw(), id) }
    }

    pub fn set_param_normalized(&self, id: u32, value: f64) -> VstResult<()> {
        // SAFETY: method call on the live object.
        check(unsafe { (self.vt().set_param_normalized)(self.0.raw(), id, value) })
    }

    /// `setComponentHandler` (`None`: detach).
    pub fn set_handler(&self, h: Option<&Handler>) -> VstResult<()> {
        let p = h.map_or(std::ptr::null_mut(), Handler::raw);
        // SAFETY: method call; the handler is a live host object or null.
        check(unsafe { (self.vt().set_component_handler)(self.0.raw(), p) })
    }

    /// `createView("editor")`.
    pub fn create_editor(&self) -> Option<View> {
        // SAFETY: method call with a NUL-terminated view type.
        let p = unsafe { (self.vt().create_view)(self.0.raw(), VIEW_EDITOR.as_ptr()) };
        // SAFETY: a returned view comes with one reference for the caller.
        NonNull::new(p).map(|p| View(unsafe { Obj::from_raw(p) }))
    }

    pub fn connection_point(&self) -> Option<ConnectionPoint> {
        self.0.query(&IID_ICONNECTION_POINT).map(ConnectionPoint)
    }
}

/// `IConnectionPoint`.
pub struct ConnectionPoint(Obj);

impl ConnectionPoint {
    fn vt(&self) -> &IConnectionPointVtbl {
        // SAFETY: made by `queryInterface(IConnectionPoint)`.
        unsafe { self.0.vt() }
    }

    pub fn connect(&self, other: &ConnectionPoint) -> VstResult<()> {
        // SAFETY: method call with another live connection point.
        check(unsafe { (self.vt().connect)(self.0.raw(), other.0.raw()) })
    }

    pub fn disconnect(&self, other: &ConnectionPoint) -> VstResult<()> {
        // SAFETY: method call with the peer given to `connect`.
        check(unsafe { (self.vt().disconnect)(self.0.raw(), other.0.raw()) })
    }
}

impl View {
    fn vt(&self) -> &IPlugViewVtbl {
        // SAFETY: made by `createView`.
        unsafe { self.0.vt() }
    }

    pub fn supports_hwnd(&self) -> bool {
        // SAFETY: method call with a NUL-terminated platform name.
        let r =
            unsafe { (self.vt().is_platform_type_supported)(self.0.raw(), PLATFORM_HWND.as_ptr()) };
        r == K_RESULT_TRUE
    }

    pub fn size(&self) -> VstResult<ViewRect> {
        let mut r = ViewRect::default();
        // SAFETY: method call with a writable rect.
        check(unsafe { (self.vt().get_size)(self.0.raw(), &mut r) })?;
        Ok(r)
    }

    pub fn can_resize(&self) -> bool {
        // SAFETY: method call on the live object.
        unsafe { (self.vt().can_resize)(self.0.raw()) == K_RESULT_TRUE }
    }

    pub fn on_size(&self, r: ViewRect) -> VstResult<()> {
        let mut r = r;
        // SAFETY: method call with a valid rect.
        check(unsafe { (self.vt().on_size)(self.0.raw(), &mut r) })
    }

    /// `checkSizeConstraint`: the size the view takes for `r`.
    pub fn constrain(&self, r: ViewRect) -> ViewRect {
        let mut c = r;
        // SAFETY: method call with a writable rect.
        let ok = unsafe { (self.vt().check_size_constraint)(self.0.raw(), &mut c) };
        if ok == K_RESULT_TRUE && c.width() > 0 && c.height() > 0 {
            c
        } else {
            r
        }
    }

    fn attached(&self, hwnd: HWND) -> VstResult<()> {
        // SAFETY: method call with a live window and the NUL-terminated platform name.
        check(unsafe { (self.vt().attached)(self.0.raw(), hwnd.0, PLATFORM_HWND.as_ptr()) })
    }

    fn removed(&self) -> VstResult<()> {
        // SAFETY: method call on the live object.
        check(unsafe { (self.vt().removed)(self.0.raw()) })
    }

    fn set_frame(&self, frame: *mut c_void) -> VstResult<()> {
        // SAFETY: method call; the frame is a live host object or null.
        check(unsafe { (self.vt().set_frame)(self.0.raw(), frame) })
    }

    /// `IPlugViewContentScaleSupport::setContentScaleFactor`, if the view has it.
    pub fn set_scale(&self, scale: f32) {
        if let Some(s) = self.0.query(&IID_IPLUG_VIEW_CONTENT_SCALE) {
            // SAFETY: the object answered the content-scale interface.
            unsafe {
                (s.vt::<IPlugViewContentScaleVtbl>().set_content_scale_factor)(s.raw(), scale)
            };
        }
    }
}

// ---- host objects ------------------------------------------------------------------------------

/// `IHostApplication`: one static object for every plugin.
#[repr(C)]
struct HostApp {
    vtbl: &'static IHostApplicationVtbl,
}

static HOST_APP_VTBL: IHostApplicationVtbl = IHostApplicationVtbl {
    base: FUnknownVtbl {
        query_interface: host_query,
        add_ref: static_ref,
        release: static_ref,
    },
    get_name: host_name,
    create_instance: host_create_instance,
};

static HOST_APP: HostApp = HostApp {
    vtbl: &HOST_APP_VTBL,
};

/// The host context handed to `initialize` and `setHostContext`.
pub fn host_context() -> *mut c_void {
    (&HOST_APP as *const HostApp).cast_mut().cast()
}

/// Writes `value` (or null) to the out pointer `out`.
///
/// # Safety
/// `out` must be writable or null.
unsafe fn put_out(out: *mut *mut c_void, value: *mut c_void) {
    if !out.is_null() {
        // SAFETY: per the contract.
        unsafe { *out = value };
    }
}

/// True if the 16 bytes at `iid` are one of `ids`.
///
/// # Safety
/// `iid` must be readable for 16 bytes or null.
unsafe fn iid_is(iid: *const u8, ids: &[Tuid]) -> bool {
    // SAFETY: per the contract.
    unsafe { tuid_at(iid) }.is_some_and(|t| ids.contains(&t))
}

unsafe extern "system" fn host_query(
    this: *mut c_void,
    iid: *const u8,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: the caller passes a 16-byte id and a writable out pointer.
    unsafe {
        if iid_is(iid, &[IID_FUNKNOWN, IID_IHOST_APPLICATION]) {
            put_out(out, this);
            return K_RESULT_OK;
        }
        put_out(out, std::ptr::null_mut());
    }
    K_NO_INTERFACE
}

/// Reference counting of a static object: nothing to count.
unsafe extern "system" fn static_ref(_this: *mut c_void) -> u32 {
    1
}

unsafe extern "system" fn host_name(_this: *mut c_void, name: *mut u16) -> i32 {
    if name.is_null() {
        return K_INVALID_ARGUMENT;
    }
    // SAFETY: `String128` is 128 writable units.
    let buf = unsafe { std::slice::from_raw_parts_mut(name, 128) };
    put_w_text(buf, "Lorem");
    K_RESULT_OK
}

unsafe extern "system" fn host_create_instance(
    _this: *mut c_void,
    _cid: *const u8,
    _iid: *const u8,
    out: *mut *mut c_void,
) -> i32 {
    // Messages (IMessage, IAttributeList) are not offered: plugins built on the SDK
    // then skip their component–controller messages.
    // SAFETY: the caller passes a writable out pointer.
    unsafe { put_out(out, std::ptr::null_mut()) };
    K_RESULT_FALSE
}

/// `IBStream` over bytes in memory.
#[repr(C)]
struct StreamObj {
    vtbl: &'static IBStreamVtbl,
    refs: AtomicU32,
    inner: Mutex<(Vec<u8>, usize)>,
}

static STREAM_VTBL: IBStreamVtbl = IBStreamVtbl {
    base: FUnknownVtbl {
        query_interface: stream_query,
        add_ref: stream_add_ref,
        release: stream_release,
    },
    read: stream_read,
    write: stream_write,
    seek: stream_seek,
    tell: stream_tell,
};

/// A memory stream the host owns one reference to (a plugin may keep another).
pub struct Stream(NonNull<StreamObj>);

impl Stream {
    pub fn new(data: Vec<u8>) -> Stream {
        let obj = Box::new(StreamObj {
            vtbl: &STREAM_VTBL,
            refs: AtomicU32::new(1),
            inner: Mutex::new((data, 0)),
        });
        Stream(NonNull::from(Box::leak(obj)))
    }

    pub fn raw(&self) -> *mut c_void {
        self.0.as_ptr().cast()
    }

    fn obj(&self) -> &StreamObj {
        // SAFETY: the object lives while this value holds its reference.
        unsafe { self.0.as_ref() }
    }

    /// A copy of the bytes.
    pub fn data(&self) -> Vec<u8> {
        let g = self
            .obj()
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        g.0.clone()
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: releases the host's reference.
        unsafe { stream_release(self.raw()) };
    }
}

/// # Safety
/// `this` must be a live [`StreamObj`].
unsafe fn stream_obj<'a>(this: *mut c_void) -> &'a StreamObj {
    // SAFETY: per the contract.
    unsafe { &*(this as *const StreamObj) }
}

unsafe extern "system" fn stream_query(
    this: *mut c_void,
    iid: *const u8,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: the caller passes a 16-byte id and a writable out pointer; `this` is live.
    unsafe {
        if iid_is(iid, &[IID_FUNKNOWN, IID_IBSTREAM]) {
            stream_add_ref(this);
            put_out(out, this);
            return K_RESULT_OK;
        }
        put_out(out, std::ptr::null_mut());
    }
    K_NO_INTERFACE
}

unsafe extern "system" fn stream_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: called on a live stream.
    unsafe { stream_obj(this) }
        .refs
        .fetch_add(1, Ordering::AcqRel)
        + 1
}

unsafe extern "system" fn stream_release(this: *mut c_void) -> u32 {
    // SAFETY: called on a live stream.
    let left = unsafe { stream_obj(this) }
        .refs
        .fetch_sub(1, Ordering::AcqRel)
        - 1;
    if left == 0 {
        // SAFETY: the last reference: the box made by `Stream::new` is freed once.
        drop(unsafe { Box::from_raw(this as *mut StreamObj) });
    }
    left
}

unsafe extern "system" fn stream_read(
    this: *mut c_void,
    buf: *mut c_void,
    n: i32,
    read: *mut i32,
) -> i32 {
    // SAFETY: called on a live stream.
    let s = unsafe { stream_obj(this) };
    let mut g = s.inner.lock().unwrap_or_else(PoisonError::into_inner);
    let (data, pos) = &mut *g;
    let want = usize::try_from(n).unwrap_or(0);
    let k = want.min(data.len().saturating_sub(*pos));
    if k > 0 && !buf.is_null() {
        // SAFETY: the caller's buffer holds `n` bytes; `k <= n`.
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr().add(*pos), buf.cast::<u8>(), k) };
    }
    *pos += k;
    if !read.is_null() {
        // SAFETY: a writable out value or null.
        unsafe { *read = k as i32 };
    }
    K_RESULT_OK
}

unsafe extern "system" fn stream_write(
    this: *mut c_void,
    buf: *mut c_void,
    n: i32,
    written: *mut i32,
) -> i32 {
    // SAFETY: called on a live stream.
    let s = unsafe { stream_obj(this) };
    let mut g = s.inner.lock().unwrap_or_else(PoisonError::into_inner);
    let (data, pos) = &mut *g;
    let k = usize::try_from(n).unwrap_or(0);
    if buf.is_null() && k > 0 {
        return K_INVALID_ARGUMENT;
    }
    // A state larger than 256 MB is refused.
    if *pos + k > 256 << 20 {
        return K_OUT_OF_MEMORY;
    }
    if data.len() < *pos + k {
        data.resize(*pos + k, 0);
    }
    if k > 0 {
        // SAFETY: the caller's buffer holds `n` bytes; `data` holds `pos + k`.
        unsafe { std::ptr::copy_nonoverlapping(buf.cast::<u8>(), data.as_mut_ptr().add(*pos), k) };
    }
    *pos += k;
    if !written.is_null() {
        // SAFETY: a writable out value or null.
        unsafe { *written = k as i32 };
    }
    K_RESULT_OK
}

unsafe extern "system" fn stream_seek(
    this: *mut c_void,
    at: i64,
    mode: i32,
    result: *mut i64,
) -> i32 {
    // SAFETY: called on a live stream.
    let s = unsafe { stream_obj(this) };
    let mut g = s.inner.lock().unwrap_or_else(PoisonError::into_inner);
    let (data, pos) = &mut *g;
    let base = match mode {
        SEEK_SET => 0i64,
        SEEK_CUR => *pos as i64,
        SEEK_END => data.len() as i64,
        _ => return K_INVALID_ARGUMENT,
    };
    let to = base.saturating_add(at);
    if to < 0 {
        return K_INVALID_ARGUMENT;
    }
    *pos = (to as usize).min(256 << 20);
    if !result.is_null() {
        // SAFETY: a writable out value or null.
        unsafe { *result = *pos as i64 };
    }
    K_RESULT_OK
}

unsafe extern "system" fn stream_tell(this: *mut c_void, at: *mut i64) -> i32 {
    // SAFETY: called on a live stream.
    let s = unsafe { stream_obj(this) };
    let g = s.inner.lock().unwrap_or_else(PoisonError::into_inner);
    if at.is_null() {
        return K_INVALID_ARGUMENT;
    }
    // SAFETY: a writable out value.
    unsafe { *at = g.1 as i64 };
    K_RESULT_OK
}

/// What a plugin's controller tells the host through `IComponentHandler`.
pub trait HandlerSink: Send + Sync {
    fn begin_edit(&self, id: u32);
    fn perform_edit(&self, id: u32, value: f64);
    fn end_edit(&self, id: u32);
    fn restart(&self, flags: i32);
}

#[repr(C)]
struct HandlerObj {
    vtbl: &'static IComponentHandlerVtbl,
    refs: AtomicU32,
    sink: Arc<dyn HandlerSink>,
}

static HANDLER_VTBL: IComponentHandlerVtbl = IComponentHandlerVtbl {
    base: FUnknownVtbl {
        query_interface: handler_query,
        add_ref: handler_add_ref,
        release: handler_release,
    },
    begin_edit: handler_begin,
    perform_edit: handler_perform,
    end_edit: handler_end,
    restart_component: handler_restart,
};

/// `IComponentHandler`: the host's reference.
pub struct Handler(NonNull<HandlerObj>);

// SAFETY: the object is reference-counted atomically and its sink is Send + Sync.
unsafe impl Send for Handler {}

impl Handler {
    pub fn new(sink: Arc<dyn HandlerSink>) -> Handler {
        let obj = Box::new(HandlerObj {
            vtbl: &HANDLER_VTBL,
            refs: AtomicU32::new(1),
            sink,
        });
        Handler(NonNull::from(Box::leak(obj)))
    }

    pub fn raw(&self) -> *mut c_void {
        self.0.as_ptr().cast()
    }
}

impl Drop for Handler {
    fn drop(&mut self) {
        // SAFETY: releases the host's reference.
        unsafe { handler_release(self.raw()) };
    }
}

/// # Safety
/// `this` must be a live [`HandlerObj`].
unsafe fn handler_obj<'a>(this: *mut c_void) -> &'a HandlerObj {
    // SAFETY: per the contract.
    unsafe { &*(this as *const HandlerObj) }
}

unsafe extern "system" fn handler_query(
    this: *mut c_void,
    iid: *const u8,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: the caller passes a 16-byte id and a writable out pointer; `this` is live.
    unsafe {
        if iid_is(iid, &[IID_FUNKNOWN, IID_ICOMPONENT_HANDLER]) {
            handler_add_ref(this);
            put_out(out, this);
            return K_RESULT_OK;
        }
        put_out(out, std::ptr::null_mut());
    }
    K_NO_INTERFACE
}

unsafe extern "system" fn handler_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: called on a live handler.
    unsafe { handler_obj(this) }
        .refs
        .fetch_add(1, Ordering::AcqRel)
        + 1
}

unsafe extern "system" fn handler_release(this: *mut c_void) -> u32 {
    // SAFETY: called on a live handler.
    let left = unsafe { handler_obj(this) }
        .refs
        .fetch_sub(1, Ordering::AcqRel)
        - 1;
    if left == 0 {
        // SAFETY: the last reference: the box made by `Handler::new` is freed once.
        drop(unsafe { Box::from_raw(this as *mut HandlerObj) });
    }
    left
}

unsafe extern "system" fn handler_begin(this: *mut c_void, id: u32) -> i32 {
    // SAFETY: called on a live handler.
    unsafe { handler_obj(this) }.sink.begin_edit(id);
    K_RESULT_OK
}

unsafe extern "system" fn handler_perform(this: *mut c_void, id: u32, value: f64) -> i32 {
    if !value.is_finite() {
        return K_INVALID_ARGUMENT;
    }
    // SAFETY: called on a live handler.
    unsafe { handler_obj(this) }
        .sink
        .perform_edit(id, value.clamp(0.0, 1.0));
    K_RESULT_OK
}

unsafe extern "system" fn handler_end(this: *mut c_void, id: u32) -> i32 {
    // SAFETY: called on a live handler.
    unsafe { handler_obj(this) }.sink.end_edit(id);
    K_RESULT_OK
}

unsafe extern "system" fn handler_restart(this: *mut c_void, flags: i32) -> i32 {
    // SAFETY: called on a live handler.
    unsafe { handler_obj(this) }.sink.restart(flags);
    K_RESULT_OK
}

/// Points one parameter queue holds per block.
pub const QUEUE_POINTS: usize = 16;

#[repr(C)]
struct QueueObj {
    vtbl: &'static IParamValueQueueVtbl,
    id: u32,
    count: i32,
    offsets: [i32; QUEUE_POINTS],
    values: [f64; QUEUE_POINTS],
}

#[repr(C)]
struct ChangesObj {
    vtbl: &'static IParameterChangesVtbl,
    count: i32,
    /// A plugin may add queues and points (`outputParameterChanges`).
    writable: bool,
    queues: *mut QueueObj,
    cap: usize,
}

static CHANGES_VTBL: IParameterChangesVtbl = IParameterChangesVtbl {
    base: FUnknownVtbl {
        query_interface: changes_query,
        add_ref: static_ref,
        release: static_ref,
    },
    get_parameter_count: changes_count,
    get_parameter_data: changes_data,
    add_parameter_data: changes_add,
};

static QUEUE_VTBL: IParamValueQueueVtbl = IParamValueQueueVtbl {
    base: FUnknownVtbl {
        query_interface: queue_query,
        add_ref: static_ref,
        release: static_ref,
    },
    get_parameter_id: queue_id,
    get_point_count: queue_count,
    get_point: queue_point,
    add_point: queue_add,
};

/// `IParameterChanges` with a fixed number of queues of [`QUEUE_POINTS`] points,
/// made once: filling, reading and handing it to `process` never allocate. The
/// host owns it; plugins get it for the duration of one `process` call (its
/// reference counting does nothing).
pub struct ParamChanges {
    obj: NonNull<ChangesObj>,
}

// SAFETY: the object is only touched by the thread that owns this value (and by
// the plugin during a call that thread makes).
unsafe impl Send for ParamChanges {}

impl ParamChanges {
    /// Room for `cap` parameters; `writable`: the plugin may add to it (output
    /// changes).
    pub fn new(cap: usize, writable: bool) -> ParamChanges {
        let queues: Box<[QueueObj]> = (0..cap.max(1))
            .map(|_| QueueObj {
                vtbl: &QUEUE_VTBL,
                id: 0,
                count: 0,
                offsets: [0; QUEUE_POINTS],
                values: [0.0; QUEUE_POINTS],
            })
            .collect();
        let cap = queues.len();
        let queues = Box::leak(queues).as_mut_ptr();
        let obj = Box::new(ChangesObj {
            vtbl: &CHANGES_VTBL,
            count: 0,
            writable,
            queues,
            cap,
        });
        ParamChanges {
            obj: NonNull::from(Box::leak(obj)),
        }
    }

    pub fn raw(&mut self) -> *mut c_void {
        self.obj.as_ptr().cast()
    }

    fn obj(&mut self) -> &mut ChangesObj {
        // SAFETY: the object lives while this value does; `&mut self` makes this
        // the only access (no plugin call is running).
        unsafe { self.obj.as_mut() }
    }

    fn queues(&mut self) -> &mut [QueueObj] {
        let (q, n) = {
            let o = self.obj();
            (o.queues, o.cap)
        };
        // SAFETY: `queues` is the leaked boxed slice of `cap` entries made in `new`.
        unsafe { std::slice::from_raw_parts_mut(q, n) }
    }

    pub fn clear(&mut self) {
        let n = self.obj().count.max(0) as usize;
        for q in self.queues().iter_mut().take(n) {
            q.count = 0;
        }
        self.obj().count = 0;
    }

    /// Parameters with points.
    pub fn len(&mut self) -> usize {
        self.obj().count.max(0) as usize
    }

    pub fn is_empty(&mut self) -> bool {
        self.len() == 0
    }

    /// Adds `value` at `offset` to the queue of `id` (made if missing); false when
    /// full.
    pub fn push(&mut self, id: u32, offset: i32, value: f64) -> bool {
        let n = self.len();
        let qs = self.queues();
        let at = qs[..n].iter().position(|q| q.id == id);
        let k = match at {
            Some(k) => k,
            None if n < qs.len() => {
                qs[n].id = id;
                qs[n].count = 0;
                self.obj().count = n as i32 + 1;
                n
            }
            None => return false,
        };
        let q = &mut self.queues()[k];
        let c = q.count.max(0) as usize;
        if c >= QUEUE_POINTS {
            // The latest value wins.
            q.values[QUEUE_POINTS - 1] = value;
            return true;
        }
        q.offsets[c] = offset;
        q.values[c] = value;
        q.count += 1;
        true
    }

    /// The last value of each queue (parameter, value).
    pub fn last_values(&mut self, mut f: impl FnMut(u32, f64)) {
        let n = self.len();
        for q in self.queues().iter().take(n) {
            if q.count > 0 {
                f(q.id, q.values[(q.count - 1) as usize]);
            }
        }
    }
}

impl Drop for ParamChanges {
    fn drop(&mut self) {
        let (q, n) = {
            let o = self.obj();
            (o.queues, o.cap)
        };
        // SAFETY: frees the boxes leaked in `new`, once; no plugin holds them past a
        // call.
        unsafe {
            drop(Box::from_raw(std::ptr::slice_from_raw_parts_mut(q, n)));
            drop(Box::from_raw(self.obj.as_ptr()));
        }
    }
}

/// # Safety
/// `this` must be a live [`ChangesObj`] used by one thread.
unsafe fn changes_obj<'a>(this: *mut c_void) -> &'a mut ChangesObj {
    // SAFETY: per the contract.
    unsafe { &mut *(this as *mut ChangesObj) }
}

unsafe extern "system" fn changes_query(
    this: *mut c_void,
    iid: *const u8,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: the caller passes a 16-byte id and a writable out pointer.
    unsafe {
        if iid_is(iid, &[IID_FUNKNOWN, IID_IPARAMETER_CHANGES]) {
            put_out(out, this);
            return K_RESULT_OK;
        }
        put_out(out, std::ptr::null_mut());
    }
    K_NO_INTERFACE
}

unsafe extern "system" fn changes_count(this: *mut c_void) -> i32 {
    // SAFETY: called on a live object during the host's `process` call.
    unsafe { changes_obj(this) }.count
}

unsafe extern "system" fn changes_data(this: *mut c_void, index: i32) -> *mut c_void {
    // SAFETY: called on a live object during the host's `process` call.
    let o = unsafe { changes_obj(this) };
    if index < 0 || index >= o.count {
        return std::ptr::null_mut();
    }
    // SAFETY: `index < count <= cap`.
    unsafe { o.queues.add(index as usize) }.cast()
}

unsafe extern "system" fn changes_add(
    this: *mut c_void,
    id: *const u32,
    index: *mut i32,
) -> *mut c_void {
    // SAFETY: called on a live object during the host's `process` call.
    let o = unsafe { changes_obj(this) };
    if !o.writable || id.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: a readable parameter id.
    let id = unsafe { *id };
    let n = o.count.max(0) as usize;
    // SAFETY: the first `count` queues are initialised entries of the slice.
    let qs = unsafe { std::slice::from_raw_parts_mut(o.queues, o.cap) };
    let k = match qs[..n].iter().position(|q| q.id == id) {
        Some(k) => k,
        None if n < o.cap => {
            qs[n].id = id;
            qs[n].count = 0;
            o.count += 1;
            n
        }
        None => return std::ptr::null_mut(),
    };
    if !index.is_null() {
        // SAFETY: a writable out value.
        unsafe { *index = k as i32 };
    }
    (&mut qs[k] as *mut QueueObj).cast()
}

/// # Safety
/// `this` must be a live [`QueueObj`].
unsafe fn queue_obj<'a>(this: *mut c_void) -> &'a mut QueueObj {
    // SAFETY: per the contract.
    unsafe { &mut *(this as *mut QueueObj) }
}

unsafe extern "system" fn queue_query(
    this: *mut c_void,
    iid: *const u8,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: the caller passes a 16-byte id and a writable out pointer.
    unsafe {
        if iid_is(iid, &[IID_FUNKNOWN, IID_IPARAM_VALUE_QUEUE]) {
            put_out(out, this);
            return K_RESULT_OK;
        }
        put_out(out, std::ptr::null_mut());
    }
    K_NO_INTERFACE
}

unsafe extern "system" fn queue_id(this: *mut c_void) -> u32 {
    // SAFETY: called on a live queue.
    unsafe { queue_obj(this) }.id
}

unsafe extern "system" fn queue_count(this: *mut c_void) -> i32 {
    // SAFETY: called on a live queue.
    unsafe { queue_obj(this) }.count
}

unsafe extern "system" fn queue_point(
    this: *mut c_void,
    index: i32,
    offset: *mut i32,
    value: *mut f64,
) -> i32 {
    // SAFETY: called on a live queue.
    let q = unsafe { queue_obj(this) };
    if index < 0 || index >= q.count || offset.is_null() || value.is_null() {
        return K_INVALID_ARGUMENT;
    }
    // SAFETY: writable out values; `index < count <= QUEUE_POINTS`.
    unsafe {
        *offset = q.offsets[index as usize];
        *value = q.values[index as usize];
    }
    K_RESULT_OK
}

unsafe extern "system" fn queue_add(
    this: *mut c_void,
    offset: i32,
    value: f64,
    index: *mut i32,
) -> i32 {
    // SAFETY: called on a live queue.
    let q = unsafe { queue_obj(this) };
    let c = q.count.max(0) as usize;
    if c >= QUEUE_POINTS {
        return K_RESULT_FALSE;
    }
    q.offsets[c] = offset;
    q.values[c] = value;
    q.count += 1;
    if !index.is_null() {
        // SAFETY: a writable out value.
        unsafe { *index = c as i32 };
    }
    K_RESULT_OK
}

// ---- process buffers ------------------------------------------------------------------------------

/// Parameters one block can change at most (input changes; the rest wait).
pub const MAX_BLOCK_PARAMS: usize = 4096;

/// A processor's audio buses, parameter changes and context, made once
/// ([`ProcessBlock::new`], on the host thread): filling the inputs, `process` and
/// reading the outputs never allocate. Inputs and outputs are separate buffers.
pub struct ProcessBlock {
    max: usize,
    in_channels: Box<[usize]>,
    out_channels: Box<[usize]>,
    /// Index of each bus's first channel in `bufs` / `ptrs` (inputs, then outputs).
    in_first: Box<[usize]>,
    out_first: Box<[usize]>,
    /// Input buses that only ever carry silence (side-chains the host does not feed).
    silent: Box<[bool]>,
    bufs: Box<[Box<[f32]>]>,
    ptrs: Box<[*mut f32]>,
    in_bus: Box<[AudioBusBuffers]>,
    out_bus: Box<[AudioBusBuffers]>,
    changes: ParamChanges,
    out_changes: ParamChanges,
    ctx: Box<ProcessContext>,
}

// SAFETY: the raw pointers point into boxes this value owns (stable addresses when
// it moves); the plugin sees them only during a `process` call the owner makes.
unsafe impl Send for ProcessBlock {}

impl ProcessBlock {
    /// `inputs` / `outputs`: channels per bus (`silent`: per input bus, fed
    /// silence); `max`: frames per call; `params`: parameters of the plugin.
    pub fn new(
        inputs: &[usize],
        outputs: &[usize],
        silent: &[bool],
        max: usize,
        rate: f64,
        params: usize,
    ) -> ProcessBlock {
        let max = max.max(1);
        let mut first = 0;
        let mut firsts = |chs: &[usize]| -> Box<[usize]> {
            chs.iter()
                .map(|c| {
                    let f = first;
                    first += c;
                    f
                })
                .collect()
        };
        let in_first = firsts(inputs);
        let out_first = firsts(outputs);
        let total = first;
        let mut bufs: Box<[Box<[f32]>]> = (0..total)
            .map(|_| vec![0.0; max].into_boxed_slice())
            .collect();
        let ptrs: Box<[*mut f32]> = bufs.iter_mut().map(|b| b.as_mut_ptr()).collect();
        let bus = |n: usize| -> Box<[AudioBusBuffers]> {
            (0..n)
                .map(|_| AudioBusBuffers {
                    num_channels: 0,
                    silence_flags: 0,
                    channel_buffers32: std::ptr::null_mut(),
                })
                .collect()
        };
        let cap = params.clamp(1, MAX_BLOCK_PARAMS);
        let ctx = Box::new(ProcessContext {
            state: CTX_PLAYING
                | CTX_TEMPO_VALID
                | CTX_TIME_SIG_VALID
                | CTX_PROJECT_TIME_MUSIC_VALID,
            sample_rate: rate,
            tempo: 120.0,
            time_sig_numerator: 4,
            time_sig_denominator: 4,
            ..ProcessContext::default()
        });
        ProcessBlock {
            max,
            in_channels: inputs.into(),
            out_channels: outputs.into(),
            in_first,
            out_first,
            silent: (0..inputs.len())
                .map(|i| silent.get(i).copied().unwrap_or(false))
                .collect(),
            bufs,
            ptrs,
            in_bus: bus(inputs.len()),
            out_bus: bus(outputs.len()),
            changes: ParamChanges::new(cap, false),
            out_changes: ParamChanges::new(cap.min(256), true),
            ctx,
        }
    }

    pub fn max_frames(&self) -> usize {
        self.max
    }

    pub fn input_channels(&self, bus: usize) -> usize {
        self.in_channels.get(bus).copied().unwrap_or(0)
    }

    pub fn output_channels(&self, bus: usize) -> usize {
        self.out_channels.get(bus).copied().unwrap_or(0)
    }

    /// Channel `ch` of input bus `bus` ([`ProcessBlock::max_frames`] samples).
    pub fn input(&mut self, bus: usize, ch: usize) -> &mut [f32] {
        let i = self.in_first[bus] + ch;
        debug_assert!(ch < self.in_channels[bus]);
        &mut self.bufs[i]
    }

    /// Channel `ch` of output bus `bus`.
    pub fn output(&self, bus: usize, ch: usize) -> &[f32] {
        let i = self.out_first[bus] + ch;
        debug_assert!(ch < self.out_channels[bus]);
        &self.bufs[i]
    }

    /// The parameter changes the next call delivers (cleared after it).
    pub fn changes(&mut self) -> &mut ParamChanges {
        &mut self.changes
    }

    /// What the plugin reported in the last call (meters and the like).
    pub fn out_changes(&mut self) -> &mut ParamChanges {
        &mut self.out_changes
    }

    /// Moves the project time on by `frames`.
    pub fn advance(&mut self, frames: usize) {
        let c = &mut *self.ctx;
        c.project_time_samples += frames as i64;
        c.continous_time_samples = c.project_time_samples;
        if c.sample_rate > 0.0 {
            c.project_time_music = c.project_time_samples as f64 / c.sample_rate * c.tempo / 60.0;
        }
    }

    /// Back to time 0 (a new start).
    pub fn rewind(&mut self) {
        let c = &mut *self.ctx;
        c.project_time_samples = 0;
        c.continous_time_samples = 0;
        c.project_time_music = 0.0;
    }

    /// `process` for `frames` (at most the maximum) frames of the buffers. Never
    /// allocates.
    pub fn run(&mut self, p: &Processor, frames: usize) -> TResult {
        let n = frames.min(self.max);
        let base = self.ptrs.as_mut_ptr();
        for (i, b) in self.in_bus.iter_mut().enumerate() {
            let ch = self.in_channels[i];
            b.num_channels = ch as i32;
            // SAFETY: `in_first[i] + ch <= ptrs.len()` by construction.
            b.channel_buffers32 = unsafe { base.add(self.in_first[i]) };
            if self.silent[i] {
                b.silence_flags = if ch >= 64 { u64::MAX } else { (1u64 << ch) - 1 };
                for k in 0..ch {
                    self.bufs[self.in_first[i] + k][..n].fill(0.0);
                }
            } else {
                b.silence_flags = 0;
            }
        }
        for (i, b) in self.out_bus.iter_mut().enumerate() {
            b.num_channels = self.out_channels[i] as i32;
            b.silence_flags = 0;
            // SAFETY: as above.
            b.channel_buffers32 = unsafe { base.add(self.out_first[i]) };
        }
        // The pointers the plugin gets are the buffers' (re-set: a plugin might have
        // written over them).
        for (k, buf) in self.bufs.iter_mut().enumerate() {
            self.ptrs[k] = buf.as_mut_ptr();
        }
        self.out_changes.clear();
        let mut data = ProcessData {
            process_mode: MODE_REALTIME,
            symbolic_sample_size: SAMPLE_32,
            num_samples: n as i32,
            num_inputs: self.in_bus.len() as i32,
            num_outputs: self.out_bus.len() as i32,
            inputs: if self.in_bus.is_empty() {
                std::ptr::null_mut()
            } else {
                self.in_bus.as_mut_ptr()
            },
            outputs: if self.out_bus.is_empty() {
                std::ptr::null_mut()
            } else {
                self.out_bus.as_mut_ptr()
            },
            input_parameter_changes: self.changes.raw(),
            output_parameter_changes: self.out_changes.raw(),
            input_events: std::ptr::null_mut(),
            output_events: std::ptr::null_mut(),
            process_context: &mut *self.ctx,
        };
        // SAFETY: every pointer of `data` points into this value's boxes, sized as
        // the counts say, for the duration of the call.
        let r = unsafe { p.process(&mut data) };
        self.changes.clear();
        r
    }
}

// ---- modules ------------------------------------------------------------------------------------

/// `GetPluginFactory`.
pub type GetFactoryFn = unsafe extern "system" fn() -> *mut c_void;
/// `InitDll` / `ExitDll` (plain C functions returning a C++ `bool`).
type DllFn = unsafe extern "C" fn() -> bool;

/// A loaded plugin module: its factory, then `ExitDll` and `FreeLibrary` on drop.
pub struct Module {
    factory: Option<Factory>,
    lib: HMODULE,
    exit: Option<DllFn>,
}

impl Module {
    /// Loads the module file `path` (`LoadLibraryExW` with the module's own folder
    /// for its dependencies), calls `InitDll` if it has one and asks
    /// `GetPluginFactory` for the factory. Never in tests: they use the mock
    /// module.
    pub fn load(path: &Path) -> Result<Module, SysError> {
        if cfg!(test) {
            return Err(SysError::msg("VST3 modules are not loaded in tests"));
        }
        let w = wide_os(path.as_os_str());
        // SAFETY: loads a library from an absolute, NUL-terminated path; the handle is
        // owned by the returned value (or freed below on failure).
        let lib = unsafe {
            LoadLibraryExW(
                PCWSTR(w.as_ptr()),
                HANDLE::default(),
                LOAD_WITH_ALTERED_SEARCH_PATH,
            )?
        };
        let proc = |name: &[u8]| {
            // SAFETY: looks up an export by NUL-terminated name in the loaded module.
            unsafe { GetProcAddress(lib, PCSTR(name.as_ptr())) }
        };
        let fail = |msg: &str| {
            // SAFETY: frees the library loaded above; nothing of it is in use.
            let _ = unsafe { FreeLibrary(lib) };
            Err(SysError::msg(msg))
        };
        let init = proc(b"InitDll\0");
        let exit = proc(b"ExitDll\0");
        let Some(get) = proc(b"GetPluginFactory\0") else {
            return fail("no GetPluginFactory export");
        };
        if let Some(init) = init {
            // SAFETY: `InitDll` is `bool InitDll()` by the SDK's definition.
            let init: DllFn = unsafe { std::mem::transmute::<_, DllFn>(init) };
            // SAFETY: called once right after loading, as the SDK asks.
            if !unsafe { init() } {
                return fail("InitDll failed");
            }
        }
        // SAFETY: `GetPluginFactory` is `IPluginFactory* PLUGIN_API GetPluginFactory()`.
        let get: GetFactoryFn = unsafe { std::mem::transmute::<_, GetFactoryFn>(get) };
        // SAFETY: `ExitDll` is `bool ExitDll()` by the SDK's definition.
        let exit: Option<DllFn> = exit.map(|e| unsafe { std::mem::transmute::<_, DllFn>(e) });
        // SAFETY: calls the module's exported entry point.
        let p = unsafe { get() };
        let Some(p) = NonNull::new(p) else {
            if let Some(exit) = exit {
                // SAFETY: the module was initialised above.
                unsafe { exit() };
            }
            return fail("GetPluginFactory returned no factory");
        };
        // SAFETY: the factory comes with one reference for the host.
        let factory = Factory::new(unsafe { Obj::from_raw(p) });
        factory.set_host_context();
        Ok(Module {
            factory: Some(factory),
            lib,
            exit,
        })
    }

    /// A module whose factory comes from `entry` without a library (the mock).
    pub fn from_entry(entry: GetFactoryFn) -> Result<Module, SysError> {
        // SAFETY: `entry` is a `GetPluginFactory` function of this process.
        let p = unsafe { entry() };
        let p = NonNull::new(p).ok_or_else(|| SysError::msg("no factory"))?;
        // SAFETY: the factory comes with one reference for the host.
        let factory = Factory::new(unsafe { Obj::from_raw(p) });
        factory.set_host_context();
        Ok(Module {
            factory: Some(factory),
            lib: HMODULE::default(),
            exit: None,
        })
    }

    /// A module around a factory made in this process (the mock).
    pub fn from_factory(factory: Factory) -> Module {
        factory.set_host_context();
        Module {
            factory: Some(factory),
            lib: HMODULE::default(),
            exit: None,
        }
    }

    pub fn factory(&self) -> &Factory {
        match &self.factory {
            Some(f) => f,
            None => unreachable!("the factory lives until drop"),
        }
    }
}

impl Drop for Module {
    fn drop(&mut self) {
        // The factory is released before the module goes.
        self.factory = None;
        if let Some(exit) = self.exit {
            // SAFETY: the module was initialised; called once before unloading.
            unsafe { exit() };
        }
        if !self.lib.is_invalid() {
            // SAFETY: frees the library this value loaded; every object of it was
            // released by its owners before (they hold the module alive).
            let _ = unsafe { FreeLibrary(self.lib) };
        }
    }
}

// ---- the host thread's wait --------------------------------------------------------------------------

/// Waits until `ev` is set or `timeout` passes, dispatching this thread's window
/// messages meanwhile (editor windows and the plugins' own timers live on it).
/// True when `ev` was set.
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
            pump();
            if Instant::now() < deadline {
                continue;
            }
        }
        return false;
    }
}

/// Dispatches the messages waiting on this thread's queue.
pub fn pump() {
    let mut msg = MSG::default();
    // SAFETY: standard message loop on this thread's queue.
    unsafe {
        while PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

// ---- the editor window -------------------------------------------------------------------------------

/// `IPlugFrame` of one editor window.
#[repr(C)]
struct FrameObj {
    vtbl: &'static IPlugFrameVtbl,
    refs: AtomicU32,
    hwnd: AtomicIsize,
}

static FRAME_VTBL: IPlugFrameVtbl = IPlugFrameVtbl {
    base: FUnknownVtbl {
        query_interface: frame_query,
        add_ref: frame_add_ref,
        release: frame_release,
    },
    resize_view: frame_resize,
};

/// # Safety
/// `this` must be a live [`FrameObj`].
unsafe fn frame_obj<'a>(this: *mut c_void) -> &'a FrameObj {
    // SAFETY: per the contract.
    unsafe { &*(this as *const FrameObj) }
}

unsafe extern "system" fn frame_query(
    this: *mut c_void,
    iid: *const u8,
    out: *mut *mut c_void,
) -> i32 {
    // SAFETY: the caller passes a 16-byte id and a writable out pointer; `this` is live.
    unsafe {
        if iid_is(iid, &[IID_FUNKNOWN, IID_IPLUG_FRAME]) {
            frame_add_ref(this);
            put_out(out, this);
            return K_RESULT_OK;
        }
        put_out(out, std::ptr::null_mut());
    }
    K_NO_INTERFACE
}

unsafe extern "system" fn frame_add_ref(this: *mut c_void) -> u32 {
    // SAFETY: called on a live frame.
    unsafe { frame_obj(this) }
        .refs
        .fetch_add(1, Ordering::AcqRel)
        + 1
}

unsafe extern "system" fn frame_release(this: *mut c_void) -> u32 {
    // SAFETY: called on a live frame.
    let left = unsafe { frame_obj(this) }
        .refs
        .fetch_sub(1, Ordering::AcqRel)
        - 1;
    if left == 0 {
        // SAFETY: the last reference: the box made by `EditorWindow::open` is freed once.
        drop(unsafe { Box::from_raw(this as *mut FrameObj) });
    }
    left
}

unsafe extern "system" fn frame_resize(
    this: *mut c_void,
    view: *mut c_void,
    size: *mut ViewRect,
) -> i32 {
    if view.is_null() || size.is_null() {
        return K_INVALID_ARGUMENT;
    }
    // SAFETY: called on a live frame with a readable rect.
    let (frame, r) = unsafe { (frame_obj(this), *size) };
    let hwnd = HWND(frame.hwnd.load(Ordering::Acquire) as *mut c_void);
    if hwnd.0.is_null() || r.width() <= 0 || r.height() <= 0 {
        return K_RESULT_FALSE;
    }
    // SAFETY: the window belongs to this thread (the plugin calls back on it).
    unsafe {
        let st = editor_state(hwnd);
        if let Some(st) = st {
            st.resizing = true;
        }
        let (w, h) = outer_size(hwnd, r.width(), r.height());
        let _ = SetWindowPos(
            hwnd,
            HWND::default(),
            0,
            0,
            w,
            h,
            SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        if let Some(st) = editor_state(hwnd) {
            st.resizing = false;
        }
        // The SDK asks the host to confirm the new size with `onSize`.
        let mut r2 = r;
        let vt = &**(view as *const *const IPlugViewVtbl);
        (vt.on_size)(view, &mut r2);
    }
    K_RESULT_TRUE
}

/// The editor's per-window state (`GWLP_USERDATA`).
struct EditorState {
    view: View,
    frame: NonNull<FrameObj>,
    resizable: bool,
    resizing: bool,
    closed: Arc<AtomicBool>,
}

/// # Safety
/// `hwnd` must be a window of the editor class on this thread.
unsafe fn editor_state<'a>(hwnd: HWND) -> Option<&'a mut EditorState> {
    // SAFETY: the user data is the boxed state set at `WM_NCCREATE` (or 0).
    let p = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut EditorState;
    // SAFETY: as above; only this thread's wndproc and host code touch it.
    unsafe { p.as_mut() }
}

const EDITOR_CLASS: PCWSTR = windows::core::w!("LoremVst3Editor");

fn editor_style(resizable: bool) -> WINDOW_STYLE {
    let mut s = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
    if resizable {
        s |= WS_THICKFRAME | WS_MAXIMIZEBOX;
    }
    s
}

/// The window size for a client area of `w`×`h` at the window's DPI.
///
/// # Safety
/// `hwnd` must be a live window.
unsafe fn outer_size(hwnd: HWND, w: i32, h: i32) -> (i32, i32) {
    let resizable = unsafe { editor_state(hwnd) }.is_some_and(|s| s.resizable);
    let mut r = RECT {
        left: 0,
        top: 0,
        right: w,
        bottom: h,
    };
    // SAFETY: plain size arithmetic for a live window's DPI.
    unsafe {
        let dpi = GetDpiForWindow(hwnd).max(96);
        let _ = AdjustWindowRectExForDpi(
            &mut r,
            editor_style(resizable),
            false,
            WINDOW_EX_STYLE(0),
            dpi,
        );
    }
    (r.right - r.left, r.bottom - r.top)
}

fn register_editor_class() -> bool {
    thread_local! {
        static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    if DONE.with(|d| d.get()) {
        return true;
    }
    // SAFETY: plain Win32 class registration with a static name; a second
    // registration of the class by another thread fails harmlessly.
    let ok = unsafe {
        let hinst = GetModuleHandleW(PCWSTR::null())
            .map(|m| HINSTANCE(m.0))
            .unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(editor_proc),
            hInstance: hinst,
            hCursor: LoadCursorW(HINSTANCE::default(), IDC_ARROW).unwrap_or_default(),
            lpszClassName: EDITOR_CLASS,
            ..Default::default()
        };
        RegisterClassExW(&wc) != 0
            || windows::core::Error::from_win32().code().0 as u32 == 0x8007_0582
    };
    DONE.with(|d| d.set(ok));
    ok
}

unsafe extern "system" fn editor_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCCREATE => {
            // SAFETY: `lp` is the CREATESTRUCTW whose parameter is the boxed state.
            unsafe {
                let cs = &*(lp.0 as *const CREATESTRUCTW);
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
            }
        }
        WM_SIZE => {
            // SAFETY: this window's state on its own thread.
            if let Some(st) = unsafe { editor_state(hwnd) } {
                let minimized = wp.0 == 1;
                if st.resizable && !st.resizing && !minimized {
                    let mut c = RECT::default();
                    // SAFETY: client rect of a live window.
                    let _ = unsafe { GetClientRect(hwnd, &mut c) };
                    let want = ViewRect::sized(c.right - c.left, c.bottom - c.top);
                    let got = st.view.constrain(want);
                    if got != want {
                        st.resizing = true;
                        // SAFETY: resizes this window.
                        unsafe {
                            let (w, h) = outer_size(hwnd, got.width(), got.height());
                            let _ = SetWindowPos(
                                hwnd,
                                HWND::default(),
                                0,
                                0,
                                w,
                                h,
                                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                            );
                        }
                        st.resizing = false;
                    }
                    let _ = st.view.on_size(ViewRect::sized(got.width(), got.height()));
                }
            }
        }
        WM_DPICHANGED => {
            // SAFETY: `lp` is the suggested window rect.
            unsafe {
                let r = &*(lp.0 as *const RECT);
                if let Some(st) = editor_state(hwnd) {
                    st.view.set_scale((wp.0 & 0xFFFF) as f32 / 96.0);
                }
                let _ = SetWindowPos(
                    hwnd,
                    HWND::default(),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            return LRESULT(0);
        }
        WM_CLOSE => {
            // SAFETY: destroys this window (the view is detached at WM_NCDESTROY).
            let _ = unsafe { DestroyWindow(hwnd) };
            return LRESULT(0);
        }
        WM_NCDESTROY => {
            // SAFETY: takes the state back once; the window is going.
            unsafe {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut EditorState;
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                if !p.is_null() {
                    let st = Box::from_raw(p);
                    let _ = st.view.removed();
                    let _ = st.view.set_frame(std::ptr::null_mut());
                    st.frame.as_ref().hwnd.store(0, Ordering::Release);
                    st.closed.store(true, Ordering::Release);
                    frame_release(st.frame.as_ptr().cast());
                    drop(st);
                }
            }
        }
        _ => {}
    }
    // SAFETY: default processing of this window's message.
    unsafe { DefWindowProcW(hwnd, msg, wp, lp) }
}

/// A plugin's editor in a top-level window of its own, owned by `owner` (the
/// main window), on the thread that made it (the host thread). Closing the
/// window (its close box, or [`EditorWindow::close`]) detaches the view.
pub struct EditorWindow {
    hwnd: HWND,
    closed: Arc<AtomicBool>,
}

impl EditorWindow {
    /// Attaches `view` to a new window titled `title` at the size the view asks
    /// for (`scale`: the owner's DPI / 96, offered to views that scale).
    pub fn open(
        view: View,
        owner: isize,
        title: &str,
        dark: bool,
        caption: Option<crate::geom::Color>,
        scale: f32,
    ) -> Result<EditorWindow, SysError> {
        if !view.supports_hwnd() {
            return Err(SysError::msg("the editor does not support HWND"));
        }
        if !register_editor_class() {
            return Err(SysError::msg("editor window class"));
        }
        view.set_scale(scale);
        let size = view.size().unwrap_or(ViewRect::sized(400, 300));
        let (w, h) = (size.width().clamp(64, 8192), size.height().clamp(48, 8192));
        let resizable = view.can_resize();
        let frame = NonNull::from(Box::leak(Box::new(FrameObj {
            vtbl: &FRAME_VTBL,
            refs: AtomicU32::new(1),
            hwnd: AtomicIsize::new(0),
        })));
        let closed = Arc::new(AtomicBool::new(false));
        let state = Box::new(EditorState {
            view,
            frame,
            resizable,
            resizing: false,
            closed: Arc::clone(&closed),
        });
        let t = wide(title);
        let state = Box::into_raw(state);
        // SAFETY: creates a top-level window owned by `owner` (any thread's window);
        // the state pointer reaches `WM_NCCREATE`, which stores it.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                EDITOR_CLASS,
                PCWSTR(t.as_ptr()),
                editor_style(resizable),
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                w,
                h,
                HWND(owner as *mut c_void),
                None,
                HINSTANCE::default(),
                Some(state as *const c_void),
            )
        };
        let hwnd = match hwnd {
            Ok(h) => h,
            Err(e) => {
                // SAFETY: the window was not made: the state and frame are still ours.
                unsafe {
                    drop(Box::from_raw(state));
                    frame_release(frame.as_ptr().cast());
                }
                return Err(e.into());
            }
        };
        // SAFETY: the frame lives (the state holds its reference); stores the window.
        unsafe { frame.as_ref() }
            .hwnd
            .store(hwnd.0 as isize, Ordering::Release);
        let win = EditorWindow { hwnd, closed };
        crate::sys::window::WindowId::from_hwnd(hwnd).set_titlebar_theme(dark, caption);
        // SAFETY: this window's state on this thread.
        let attached = unsafe { editor_state(hwnd) }.map(|st| {
            let r = st.view.set_frame(frame.as_ptr().cast());
            let a = st.view.attached(hwnd);
            r.and(a)
        });
        if !matches!(attached, Some(Ok(()))) {
            // A view that refuses its window is not shown.
            if let Some(st) = unsafe { editor_state(hwnd) } {
                // SAFETY: as above.
                let _ = st.view.set_frame(std::ptr::null_mut());
            }
            win.close();
            return Err(SysError::msg("the editor did not attach"));
        }
        // SAFETY: client size and placement of the new window.
        unsafe {
            let (ow, oh) = outer_size(hwnd, w, h);
            let _ = SetWindowPos(
                hwnd,
                HWND::default(),
                0,
                0,
                ow,
                oh,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
            let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        }
        Ok(win)
    }

    /// The window is gone (its close box was used).
    pub fn is_closed(&self) -> bool {
        // SAFETY: `IsWindow` takes any handle value.
        self.closed.load(Ordering::Acquire) || !unsafe { IsWindow(self.hwnd) }.as_bool()
    }

    pub fn bring_to_front(&self) {
        if !self.is_closed() {
            // SAFETY: a live window of this thread.
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNORMAL);
                let _ = SetForegroundWindow(self.hwnd);
            }
        }
    }

    pub fn set_theme(&self, dark: bool, caption: Option<crate::geom::Color>) {
        if !self.is_closed() {
            crate::sys::window::WindowId::from_hwnd(self.hwnd).set_titlebar_theme(dark, caption);
        }
    }

    /// The window's rect on screen (x, y, w, h).
    pub fn rect(&self) -> Option<(i32, i32, i32, i32)> {
        if self.is_closed() {
            return None;
        }
        let mut r = RECT::default();
        // SAFETY: window rect of a live window.
        unsafe { GetWindowRect(self.hwnd, &mut r) }.ok()?;
        Some((r.left, r.top, r.right - r.left, r.bottom - r.top))
    }

    /// Destroys the window (the view is detached and released).
    pub fn close(&self) {
        if !self.is_closed() {
            // SAFETY: a live window of this thread.
            let _ = unsafe { DestroyWindow(self.hwnd) };
        }
    }
}

impl Drop for EditorWindow {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_have_the_com_byte_order() {
        // FUnknown is IUnknown: {00000000-0000-0000-C000-000000000046}.
        assert_eq!(
            IID_FUNKNOWN.0,
            [0, 0, 0, 0, 0, 0, 0, 0, 0xC0, 0, 0, 0, 0, 0, 0, 0x46]
        );
        let t = Tuid::new(0x7A4D_811C, 0x5211_4A1F, 0xAED9_D2EE, 0x0B43_BF9F);
        assert_eq!(t.0[..4], [0x1C, 0x81, 0x4D, 0x7A]);
        assert_eq!(t.0[4..8], [0x11, 0x52, 0x1F, 0x4A]);
        assert_eq!(t.0[8..], [0xAE, 0xD9, 0xD2, 0xEE, 0x0B, 0x43, 0xBF, 0x9F]);
        assert_eq!(t.to_hex(), "7A4D811C52114A1FAED9D2EE0B43BF9F");
        assert_eq!(Tuid::from_hex(&t.to_hex()), Some(t));
        assert_eq!(Tuid::from_hex("7a4d811c52114a1faed9d2ee0b43bf9f"), Some(t));
        assert_eq!(Tuid::from_hex("7A4D811C52114A1FAED9D2EE0B43BF9"), None);
        assert_eq!(Tuid::from_hex("7A4D811C52114A1FAED9D2EE0B43BF9G"), None);
        assert_eq!(
            t.parts(),
            [0x7A4D_811C, 0x5211_4A1F, 0xAED9_D2EE, 0x0B43_BF9F]
        );
    }

    #[test]
    fn texts_are_cut_and_terminated() {
        let mut b = [0xFFu8; 6];
        put_c_text(&mut b, "Gainé!");
        assert_eq!(c_text(&b), "Gain");
        let mut w = [0xFFFFu16; 4];
        put_w_text(&mut w, "Lorem");
        assert_eq!(w_text(&w), "Lor");
        assert_eq!(c_text(b"Fx|EQ\0junk"), "Fx|EQ");
        assert_eq!(c_text(&[0x47, 0xE9, 0]), "G\u{E9}");
    }

    #[test]
    fn effects_are_told_from_other_classes() {
        let fx = |cat: &str, subs: &str| ClassInfo {
            category: cat.into(),
            sub_categories: subs.into(),
            ..ClassInfo::default()
        };
        assert!(fx(CATEGORY_AUDIO_EFFECT, "Fx|EQ").is_effect());
        assert!(fx(CATEGORY_AUDIO_EFFECT, "").is_effect());
        assert!(!fx(CATEGORY_AUDIO_EFFECT, "Instrument|Synth").is_effect());
        assert!(fx(CATEGORY_AUDIO_EFFECT, "Instrument|Fx").is_effect());
        assert!(!fx(CATEGORY_CONTROLLER, "Fx").is_effect());
    }

    #[test]
    fn the_memory_stream_reads_writes_and_seeks() {
        let s = Stream::new(vec![1, 2, 3]);
        let p = s.raw();
        // SAFETY: the test calls the stream's own methods with valid buffers.
        unsafe {
            let mut buf = [0u8; 8];
            let mut n = 0;
            assert_eq!(
                stream_read(p, buf.as_mut_ptr().cast(), 8, &mut n),
                K_RESULT_OK
            );
            assert_eq!((n, &buf[..3]), (3, &[1u8, 2, 3][..]));
            let mut at = 0i64;
            assert_eq!(stream_seek(p, 1, SEEK_SET, &mut at), K_RESULT_OK);
            assert_eq!(at, 1);
            let mut data = [9u8, 9, 9];
            assert_eq!(
                stream_write(p, data.as_mut_ptr().cast(), 3, &mut n),
                K_RESULT_OK
            );
            assert_eq!(stream_tell(p, &mut at), K_RESULT_OK);
            assert_eq!(at, 4);
            assert_eq!(stream_seek(p, -10, SEEK_CUR, &mut at), K_INVALID_ARGUMENT);
            assert_eq!(stream_seek(p, 0, SEEK_END, &mut at), K_RESULT_OK);
            assert_eq!(at, 4);
            assert_eq!(
                stream_read(p, buf.as_mut_ptr().cast(), 8, &mut n),
                K_RESULT_OK
            );
            assert_eq!(n, 0);
            // A plugin keeping a reference keeps the object alive.
            assert_eq!(stream_add_ref(p), 2);
            assert_eq!(stream_release(p), 1);
            let mut out: *mut c_void = std::ptr::null_mut();
            assert_eq!(
                stream_query(p, IID_IBSTREAM.as_ptr(), &mut out),
                K_RESULT_OK
            );
            assert_eq!(out, p);
            assert_eq!(stream_release(p), 1);
            assert_eq!(
                stream_query(p, IID_IPLUG_VIEW.as_ptr(), &mut out),
                K_NO_INTERFACE
            );
            assert!(out.is_null());
        }
        assert_eq!(s.data(), [1, 9, 9, 9]);
    }

    #[test]
    fn parameter_changes_hold_points_without_growing() {
        let mut c = ParamChanges::new(2, false);
        assert!(c.is_empty());
        assert!(c.push(7, 0, 0.25));
        assert!(c.push(7, 10, 0.5));
        assert!(c.push(9, 0, 1.0));
        assert!(!c.push(11, 0, 1.0), "full");
        assert_eq!(c.len(), 2);
        let p = c.raw();
        // SAFETY: the test calls the object's own methods.
        unsafe {
            assert_eq!(changes_count(p), 2);
            let q = changes_data(p, 0);
            assert!(!q.is_null());
            assert_eq!(queue_id(q), 7);
            assert_eq!(queue_count(q), 2);
            let (mut off, mut v) = (0, 0.0);
            assert_eq!(queue_point(q, 1, &mut off, &mut v), K_RESULT_OK);
            assert_eq!((off, v), (10, 0.5));
            assert_eq!(queue_point(q, 2, &mut off, &mut v), K_INVALID_ARGUMENT);
            assert!(changes_data(p, 2).is_null());
            let id = 3u32;
            let mut idx = 0;
            assert!(
                changes_add(p, &id, &mut idx).is_null(),
                "input changes are read-only"
            );
        }
        let mut seen = Vec::new();
        c.last_values(|id, v| seen.push((id, v)));
        assert_eq!(seen, [(7, 0.5), (9, 1.0)]);
        c.clear();
        assert!(c.is_empty());
        let mut out = ParamChanges::new(1, true);
        let p = out.raw();
        // SAFETY: as above.
        unsafe {
            let id = 3u32;
            let mut idx = -1;
            let q = changes_add(p, &id, &mut idx);
            assert!(!q.is_null());
            assert_eq!(idx, 0);
            assert_eq!(queue_add(q, 0, 0.75, &mut idx), K_RESULT_OK);
            let id2 = 4u32;
            assert!(changes_add(p, &id2, &mut idx).is_null(), "full");
        }
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn the_host_context_names_lorem() {
        let p = host_context();
        let mut name = [0u16; 128];
        let mut out: *mut c_void = std::ptr::null_mut();
        // SAFETY: the static host object's own methods.
        unsafe {
            assert_eq!(host_name(p, name.as_mut_ptr()), K_RESULT_OK);
            assert_eq!(
                host_query(p, IID_IHOST_APPLICATION.as_ptr(), &mut out),
                K_RESULT_OK
            );
            assert_eq!(out, p);
            assert_eq!(
                host_create_instance(p, IID_IMESSAGE.as_ptr(), IID_IMESSAGE.as_ptr(), &mut out),
                K_RESULT_FALSE
            );
            assert!(out.is_null());
        }
        assert_eq!(w_text(&name), "Lorem");
    }

    #[test]
    fn real_modules_are_never_loaded_in_tests() {
        assert!(Module::load(Path::new(r"C:\nowhere\x.vst3")).is_err());
    }

    #[test]
    fn speaker_arrangements_match_the_sdk() {
        assert_eq!(speaker::STEREO, 3);
        assert_eq!(speaker::MONO, 0x80000);
        assert_eq!(speaker::K51, 0x3F);
        assert_eq!(speaker::K71_MUSIC, 0x63F);
        assert_eq!(speaker::for_channels(6), Some(speaker::K51));
        assert_eq!(speaker::for_channels(7), None);
        assert_eq!(speaker::channels(speaker::K71_MUSIC), 8);
    }
}

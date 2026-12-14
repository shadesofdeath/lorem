//! Window classes, the message loop and a re-entrancy-safe event dispatcher.
//!
//! All windows of the application share one dispatcher closure installed with
//! [`set_dispatcher`]. Win32 messages are translated into safe [`Event`]s. When a
//! message arrives while the dispatcher is already running (Win32 sends many
//! messages synchronously, e.g. `SetWindowPos` → `WM_SIZE`), the event is queued
//! and delivered right after the outer handler returns.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    BOOL, COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWINDOWATTRIBUTE};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, CreateRectRgn, CreateSolidBrush, DeleteObject, EndPaint,
    GetMonitorInfoW, GetRegionData, GetUpdateRgn, InvalidateRect, MonitorFromPoint,
    MonitorFromRect, ScreenToClient, SetBkColor, SetTextColor, COMPLEXREGION, HBRUSH, HDC, HGDIOBJ,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, PAINTSTRUCT, RGNDATA,
    RGNDATAHEADER, SIMPLEREGION,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetCapture, GetFocus, GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent,
    TME_LEAVE, TRACKMOUSEEVENT, VK_CONTROL, VK_MENU, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

use super::{wide, SysResult};
use crate::geom::{Color, Rect};

/// Opaque window handle. Copyable; stays valid until the window is destroyed.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WindowId(isize);

impl WindowId {
    pub const NULL: WindowId = WindowId(0);

    pub(crate) fn hwnd(self) -> HWND {
        HWND(self.0 as *mut core::ffi::c_void)
    }

    pub(crate) fn from_hwnd(h: HWND) -> WindowId {
        WindowId(h.0 as isize)
    }

    pub fn is_null(self) -> bool {
        self.0 == 0
    }

    pub fn raw(self) -> isize {
        self.0
    }
}

/// `Send` handle used by background threads to wake the UI thread.
#[derive(Copy, Clone, Debug)]
pub struct Poster(isize);

impl Poster {
    /// Posts `WM_APP + msg` to the window. Returns false if the window is gone.
    pub fn post(&self, msg: u32, wparam: usize, lparam: isize) -> bool {
        // SAFETY: PostMessageW only reads its arguments; an invalid HWND fails cleanly.
        unsafe {
            PostMessageW(
                HWND(self.0 as *mut core::ffi::c_void),
                WM_APP + msg,
                WPARAM(wparam),
                LPARAM(lparam),
            )
            .is_ok()
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Mods {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Mods {
    pub const NONE: Mods = Mods {
        ctrl: false,
        shift: false,
        alt: false,
    };

    pub fn any(&self) -> bool {
        self.ctrl || self.shift || self.alt
    }
}

/// Current keyboard modifier state.
pub fn current_mods() -> Mods {
    // SAFETY: GetKeyState has no preconditions.
    unsafe {
        Mods {
            ctrl: GetKeyState(VK_CONTROL.0 as i32) < 0,
            shift: GetKeyState(VK_SHIFT.0 as i32) < 0,
            alt: GetKeyState(VK_MENU.0 as i32) < 0,
        }
    }
}

/// True if the given virtual key is currently held.
pub fn key_down(vk: u32) -> bool {
    // SAFETY: GetKeyState has no preconditions.
    unsafe { GetKeyState(vk as i32) < 0 }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum CursorKind {
    #[default]
    Arrow,
    SizeWE,
    SizeNS,
    Hand,
    IBeam,
    Wait,
}

/// Translated window message.
pub enum Event {
    Create,
    Paint,
    Size {
        w: i32,
        h: i32,
        minimized: bool,
        maximized: bool,
    },
    Moved,
    MouseMove {
        x: i32,
        y: i32,
        mods: Mods,
    },
    MouseLeave,
    MouseDown {
        button: MouseButton,
        x: i32,
        y: i32,
        mods: Mods,
        double: bool,
    },
    MouseUp {
        button: MouseButton,
        x: i32,
        y: i32,
        mods: Mods,
    },
    /// Wheel; `x`/`y` are client coordinates.
    Wheel {
        delta: i32,
        x: i32,
        y: i32,
        mods: Mods,
    },
    KeyDown {
        vk: u32,
        mods: Mods,
        repeat: bool,
        sys: bool,
    },
    KeyUp {
        vk: u32,
        sys: bool,
    },
    Char(char),
    /// Alt + character (`WM_SYSCHAR`), used for menu bar mnemonics.
    SysChar(char),
    SetFocus,
    KillFocus,
    CaptureLost,
    Timer(usize),
    /// `WM_APP + msg` posted by a [`Poster`].
    App {
        msg: u32,
        wparam: usize,
        lparam: isize,
    },
    /// `WM_COMMAND` from a child control (EDIT notifications).
    Command {
        id: u16,
        code: u16,
        ctl: WindowId,
    },
    /// Key pressed inside a subclassed EDIT child (Enter, Esc, Tab, arrows, F-keys,
    /// Ctrl/Alt combinations). Return `Some(_)` to swallow it.
    EditKey {
        ctl: WindowId,
        vk: u32,
        mods: Mods,
    },
    /// Context menu request inside a subclassed EDIT child, at a point in the
    /// parent's client coordinates. Return `Some(_)` to replace the EDIT's own menu.
    EditContextMenu {
        ctl: WindowId,
        /// Shift+F10 / Apps key (the point is below the box's left edge).
        keyboard: bool,
        x: i32,
        y: i32,
    },
    DpiChanged {
        dpi: u32,
    },
    SettingChange(String),
    /// A disc was inserted or removed, or a drive came or went
    /// (`WM_DEVICECHANGE` for volumes, Faz 39).
    VolumeChange(crate::sys::cdrom::VolumeChange),
    ThemeChanged,
    Close,
    Destroy,
    ActivateApp(bool),
    Activate(bool),
    CopyData {
        kind: usize,
        data: Vec<u8>,
    },
    Hotkey(i32),
    Tray {
        event: u32,
        x: i32,
        y: i32,
    },
    TaskbarCreated,
    TaskbarButtonCreated,
    ThumbButton(u16),
    CancelMode,
    DisplayChange,
    QueryEndSession,
    EndSession(bool),
    /// Files/folders dragged from Explorer entered a window registered with
    /// [`super::dragdrop::register`]. `x`/`y` are client pixels. Return `Some(1)` to
    /// accept the drop (copy cursor); anything else refuses it for now.
    DragEnter {
        paths: Vec<PathBuf>,
        x: i32,
        y: i32,
    },
    /// The drag moved over the window (client pixels). Only sent after a `DragEnter`
    /// with files. `Some(1)` accepts at this point, any other `Some(_)` refuses;
    /// `None` keeps the previous decision.
    DragOver {
        x: i32,
        y: i32,
    },
    /// The drag left the window or was cancelled (no `Drop` follows).
    DragLeave,
    /// The files of the preceding `DragEnter` were dropped at `x`/`y` (client
    /// pixels). Only sent while the drop is accepted; the return value is ignored.
    Drop {
        paths: Vec<PathBuf>,
        x: i32,
        y: i32,
    },
    /// Result of a deferred task (see [`defer`]).
    Custom(Box<dyn Any>),
}

impl std::fmt::Debug for Event {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Event::Custom(_) => write!(f, "Custom(..)"),
            Event::Paint => write!(f, "Paint"),
            Event::MouseMove { x, y, .. } => write!(f, "MouseMove({x},{y})"),
            Event::Size { w, h, .. } => write!(f, "Size({w}x{h})"),
            Event::App { msg, .. } => write!(f, "App({msg})"),
            Event::DragEnter { paths, x, y } => {
                write!(f, "DragEnter({} paths, {x},{y})", paths.len())
            }
            Event::DragOver { x, y } => write!(f, "DragOver({x},{y})"),
            Event::DragLeave => write!(f, "DragLeave"),
            Event::Drop { paths, x, y } => write!(f, "Drop({} paths, {x},{y})", paths.len()),
            _ => write!(f, "Event"),
        }
    }
}

type Dispatcher = Box<dyn FnMut(WindowId, Event) -> Option<isize>>;
type Deferred = Box<dyn FnOnce() -> Option<(WindowId, Event)>>;

#[derive(Default)]
struct WinData {
    min_client: (i32, i32),
    cursor: CursorKind,
    tracking_leave: bool,
    pending_surrogate: u16,
    ctl_text: u32,
    ctl_bg: u32,
    ctl_brush: isize,
    /// Per-child EDIT colours: (child HWND, text, background, brush).
    ctl_overrides: Vec<(isize, u32, u32, isize)>,
    popup: bool,
    /// An opaque popup that Windows 11 draws with rounded corners and its own
    /// 1 px border ([`set_popup_border`]).
    rounded: bool,
    /// Size grip in client pixels: reported as `HTBOTTOMRIGHT` (empty = none).
    grip: Rect,
    /// The height stays at the minimum client height ([`WindowKind::Floating`]):
    /// the top and bottom edges do not resize.
    fixed_height: bool,
}

thread_local! {
    static DISPATCH: RefCell<Option<Dispatcher>> = const { RefCell::new(None) };
    static QUEUE: RefCell<VecDeque<(WindowId, Event)>> = const { RefCell::new(VecDeque::new()) };
    static DEFERRED: RefCell<VecDeque<Deferred>> = const { RefCell::new(VecDeque::new()) };
    static WINDATA: RefCell<HashMap<isize, WinData>> = RefCell::new(HashMap::new());
    static MSG_TASKBAR_CREATED: Cell<u32> = const { Cell::new(0) };
    static MSG_TASKBAR_BUTTON: Cell<u32> = const { Cell::new(0) };
    static CLASSES_REGISTERED: Cell<bool> = const { Cell::new(false) };
    /// Update rectangle of the `WM_PAINT` being dispatched.
    static PAINT_RECT: Cell<Option<Rect>> = const { Cell::new(None) };
    /// Window and `BeginPaint` device context of the `WM_PAINT` being dispatched.
    static PAINT_DC: Cell<(isize, isize)> = const { Cell::new((0, 0)) };
    /// Rectangles of that paint's update region (client pixels).
    static PAINT_RECTS: RefCell<Vec<Rect>> = const { RefCell::new(Vec::new()) };
    /// DWM border colour (COLORREF) of rounded popups, see [`set_popup_border`].
    static POPUP_BORDER: Cell<Option<u32>> = const { Cell::new(None) };
}

/// The rectangle that needs repainting during [`Event::Paint`] (client pixels).
pub fn paint_rect() -> Option<Rect> {
    PAINT_RECT.with(|c| c.get())
}

/// The `WM_PAINT` being dispatched for one window.
pub(crate) struct PaintDc {
    pub hdc: HDC,
    /// The update region's rectangles (client pixels); nothing outside them
    /// reaches the screen (the device context is clipped to the region).
    pub rects: Vec<Rect>,
}

/// The `BeginPaint` device context while `hwnd`'s `WM_PAINT` is dispatched (`None`
/// outside it, or while another window paints: a queued event may run inside a
/// foreign `WM_PAINT`).
pub(crate) fn paint_dc(hwnd: HWND) -> Option<PaintDc> {
    let (w, dc) = PAINT_DC.with(|c| c.get());
    if dc == 0 || w != hwnd.0 as isize {
        return None;
    }
    let bounds = paint_rect()?;
    let mut rects = PAINT_RECTS.with(|r| r.borrow().clone());
    if rects.is_empty() {
        rects.push(bounds);
    }
    Some(PaintDc {
        hdc: HDC(dc as *mut core::ffi::c_void),
        rects,
    })
}

/// The rectangles of `hwnd`'s update region (call before `BeginPaint` validates it);
/// empty when it cannot be read.
fn update_rects(hwnd: HWND, out: &mut Vec<Rect>) {
    out.clear();
    // SAFETY: the region is created, read into a buffer of the size GetRegionData
    // reports (u32-aligned: RGNDATAHEADER then RECTs) and deleted here.
    unsafe {
        let rgn = CreateRectRgn(0, 0, 0, 0);
        if rgn.is_invalid() {
            return;
        }
        let kind = GetUpdateRgn(hwnd, rgn, false);
        if kind == SIMPLEREGION || kind == COMPLEXREGION {
            let size = GetRegionData(rgn, 0, None) as usize;
            let head = std::mem::size_of::<RGNDATAHEADER>();
            if size >= head {
                let mut buf = vec![0u32; size.div_ceil(4)];
                let got = GetRegionData(rgn, size as u32, Some(buf.as_mut_ptr() as *mut RGNDATA));
                if got as usize == size {
                    let header = &*(buf.as_ptr() as *const RGNDATAHEADER);
                    let count = header.nCount as usize;
                    if head + count * std::mem::size_of::<RECT>() <= size {
                        let first = (buf.as_ptr() as *const u8).add(head) as *const RECT;
                        for i in 0..count {
                            let r = std::ptr::read_unaligned(first.add(i));
                            out.push(Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top));
                        }
                    }
                }
            }
        }
        let _ = DeleteObject(rgn);
    }
}

/// Internal message used for tray icon callbacks.
pub(crate) const WM_TRAY: u32 = WM_APP + 0x3F00;
/// Internal message: EDIT subclass forwards a key.
const SUBCLASS_ID: usize = 0x4C52;

const CLASS_MAIN: PCWSTR = w!("LoremMainWindow");
const CLASS_WINDOW: PCWSTR = w!("LoremWindow");
const CLASS_POPUP: PCWSTR = w!("LoremPopup");

/// Class name of the main window (used for single-instance lookup).
pub const MAIN_CLASS_NAME: &str = "LoremMainWindow";

fn hinstance() -> HINSTANCE {
    // SAFETY: GetModuleHandleW(None) returns the current module and never fails in practice.
    unsafe {
        GetModuleHandleW(PCWSTR::null())
            .map(|m| HINSTANCE(m.0))
            .unwrap_or_default()
    }
}

/// Registers the window classes once per thread/process.
pub fn register_classes() -> SysResult<()> {
    if CLASSES_REGISTERED.with(|c| c.get()) {
        return Ok(());
    }
    let hinst = hinstance();
    // SAFETY: plain Win32 class registration with static class names.
    unsafe {
        let icon =
            LoadIconW(hinst, PCWSTR(std::ptr::without_provenance::<u16>(1))).unwrap_or_default();
        let arrow = LoadCursorW(HINSTANCE::default(), IDC_ARROW).unwrap_or_default();
        for (name, style) in [
            (CLASS_MAIN, CS_DBLCLKS | CS_HREDRAW | CS_VREDRAW),
            (CLASS_WINDOW, CS_DBLCLKS | CS_HREDRAW | CS_VREDRAW),
            (CLASS_POPUP, CS_DBLCLKS),
        ] {
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style,
                lpfnWndProc: Some(wndproc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinst,
                hIcon: icon,
                hCursor: arrow,
                hbrBackground: HBRUSH::default(),
                lpszMenuName: PCWSTR::null(),
                lpszClassName: name,
                hIconSm: icon,
            };
            if RegisterClassExW(&wc) == 0 {
                return Err(windows::core::Error::from_win32().into());
            }
        }
        MSG_TASKBAR_CREATED.with(|c| c.set(RegisterWindowMessageW(w!("TaskbarCreated"))));
        MSG_TASKBAR_BUTTON.with(|c| c.set(RegisterWindowMessageW(w!("TaskbarButtonCreated"))));
    }
    CLASSES_REGISTERED.with(|c| c.set(true));
    Ok(())
}

/// Installs the single dispatcher closure for all windows on this thread.
pub fn set_dispatcher(f: Dispatcher) {
    DISPATCH.with(|d| {
        if let Ok(mut g) = d.try_borrow_mut() {
            *g = Some(f);
        }
    });
}

/// Removes the dispatcher (drops the application state).
pub fn clear_dispatcher() {
    let old = DISPATCH.with(|d| d.try_borrow_mut().ok().and_then(|mut g| g.take()));
    drop(old);
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MessageKind {
    Error,
    Warning,
    Info,
}

/// Modal message box for critical errors (§23.7). Run it from a [`defer`]red task so
/// no handler is active while its modal loop dispatches messages.
pub fn message_box(owner: Option<WindowId>, title: &str, text: &str, kind: MessageKind) {
    let t = super::wide(title);
    let x = super::wide(text);
    let icon = match kind {
        MessageKind::Error => MB_ICONERROR,
        MessageKind::Warning => MB_ICONWARNING,
        MessageKind::Info => MB_ICONINFORMATION,
    };
    let hwnd = owner.map(|w| w.hwnd()).unwrap_or_default();
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe {
        MessageBoxW(hwnd, PCWSTR(x.as_ptr()), PCWSTR(t.as_ptr()), MB_OK | icon);
    }
}

/// Runs `task` from the message loop when no handler is running (for modal UI such as
/// file dialogs). The task's result event, if any, is dispatched afterwards.
pub fn defer(task: Deferred) {
    DEFERRED.with(|d| d.borrow_mut().push_back(task));
    // SAFETY: wake up GetMessageW with a no-op thread message.
    unsafe {
        let _ = PostThreadMessageW(GetCurrentThreadId(), WM_NULL, WPARAM(0), LPARAM(0));
    }
}

fn drain_deferred() {
    loop {
        let task = DEFERRED.with(|d| d.borrow_mut().pop_front());
        match task {
            Some(t) => {
                if let Some((id, ev)) = t() {
                    dispatch(id, ev);
                }
            }
            None => break,
        }
    }
}

/// Standard message loop; returns the `PostQuitMessage` code.
pub fn run_message_loop() -> i32 {
    let mut msg = MSG::default();
    loop {
        // SAFETY: standard message loop with a valid MSG out-pointer.
        let r = unsafe { GetMessageW(&mut msg, HWND::default(), 0, 0) };
        if r.0 == 0 {
            return msg.wParam.0 as i32;
        }
        if r.0 == -1 {
            return -1;
        }
        // SAFETY: msg was filled by GetMessageW.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        drain_deferred();
    }
}

/// Processes pending messages without blocking (used by tests / snapshot helpers).
pub fn pump_pending() {
    let mut msg = MSG::default();
    // SAFETY: PeekMessageW with a valid MSG out-pointer.
    unsafe {
        while PeekMessageW(&mut msg, HWND::default(), 0, 0, PM_REMOVE).as_bool() {
            if msg.message == WM_QUIT {
                break;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    drain_deferred();
}

pub fn quit(code: i32) {
    // SAFETY: no preconditions.
    unsafe { PostQuitMessage(code) }
}

/// Delivers `ev` to the dispatcher. While the dispatcher is already running, the
/// event is queued, delivered right after the outer handler returns, and `None` is
/// returned (`Some(0)` for `Close`).
pub(crate) fn dispatch(id: WindowId, ev: Event) -> Option<isize> {
    DISPATCH.with(|d| {
        let mut guard = match d.try_borrow_mut() {
            Ok(g) => g,
            Err(_) => {
                let is_close = matches!(ev, Event::Close);
                QUEUE.with(|q| q.borrow_mut().push_back((id, ev)));
                return if is_close { Some(0) } else { None };
            }
        };
        let f = guard.as_mut()?;
        let r = f(id, ev);
        loop {
            let next = QUEUE.with(|q| q.borrow_mut().pop_front());
            match next {
                Some((i, e)) => {
                    f(i, e);
                }
                None => break,
            }
        }
        r
    })
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum WindowKind {
    /// The main application window (has the main class name).
    Main,
    /// Owned top-level dialog window.
    Dialog { resizable: bool },
    /// Owned tool window (small caption).
    Tool,
    /// Unowned tool window above all others (the mini player): no taskbar
    /// button, square corners, and it stays on screen while the main window
    /// is minimized or hidden. Its height stays at the minimum client height
    /// (it is resized in width only).
    Floating,
    /// Borderless popup (menus, combo lists, tooltips). Never activates.
    Popup { transparent: bool },
}

pub struct WindowSpec<'a> {
    pub kind: WindowKind,
    pub title: &'a str,
    pub owner: Option<WindowId>,
    /// Client size in 96-DPI units (scaled by the system DPI), ignored for popups
    /// when `popup_rect` is given.
    pub client_size: (i32, i32),
    /// Minimum client size in 96-DPI units.
    pub min_client: (i32, i32),
    /// Popup rectangle in physical screen pixels.
    pub popup_rect: Option<Rect>,
}

fn styles(kind: WindowKind) -> (WINDOW_STYLE, WINDOW_EX_STYLE, PCWSTR) {
    match kind {
        WindowKind::Main => (
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            WINDOW_EX_STYLE(0),
            CLASS_MAIN,
        ),
        WindowKind::Dialog { resizable } => {
            let mut s = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
            // Resizable dialogs keep only the close button: an owned window
            // has no minimize, and a lone maximize box draws a disabled one.
            if resizable {
                s |= WS_THICKFRAME;
            }
            (s, WS_EX_CONTROLPARENT, CLASS_WINDOW)
        }
        WindowKind::Tool => (
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_CLIPCHILDREN,
            WS_EX_TOOLWINDOW | WS_EX_CONTROLPARENT,
            CLASS_WINDOW,
        ),
        WindowKind::Floating => (
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_CLIPCHILDREN,
            WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
            CLASS_WINDOW,
        ),
        WindowKind::Popup { transparent } => {
            let mut ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE;
            if transparent {
                ex |= WS_EX_TRANSPARENT | WS_EX_LAYERED;
            }
            (WS_POPUP | WS_CLIPCHILDREN, ex, CLASS_POPUP)
        }
    }
}

/// Converts a client size in physical pixels to the outer window size.
fn outer_size(cw: i32, ch: i32, style: WINDOW_STYLE, ex: WINDOW_EX_STYLE, dpi: u32) -> (i32, i32) {
    let mut r = RECT {
        left: 0,
        top: 0,
        right: cw,
        bottom: ch,
    };
    // SAFETY: valid RECT pointer.
    unsafe {
        let _ = AdjustWindowRectExForDpi(&mut r, style, false, ex, dpi);
    }
    (r.right - r.left, r.bottom - r.top)
}

pub fn system_dpi() -> u32 {
    // SAFETY: no preconditions.
    let d = unsafe { GetDpiForSystem() };
    if d == 0 {
        96
    } else {
        d
    }
}

/// Creates a window. Popups are created hidden; other windows are created hidden too
/// and shown with [`WindowId::show`].
pub fn create(spec: &WindowSpec) -> SysResult<WindowId> {
    register_classes()?;
    let (style, ex, class) = styles(spec.kind);
    let owner_hwnd = spec.owner.map(|o| o.hwnd()).unwrap_or_default();
    let dpi = match spec.owner {
        Some(o) => o.dpi(),
        None => system_dpi(),
    };
    let scale = dpi as f32 / 96.0;
    let (x, y, w, h) = if let Some(r) = spec.popup_rect {
        (r.x, r.y, r.w, r.h)
    } else {
        let cw = (spec.client_size.0 as f32 * scale).round() as i32;
        let ch = (spec.client_size.1 as f32 * scale).round() as i32;
        let (ow, oh) = outer_size(cw, ch, style, ex, dpi);
        match spec.owner {
            Some(o) => {
                let orc = o.window_rect();
                let x = orc.x + (orc.w - ow) / 2;
                let y = orc.y + (orc.h - oh) / 2;
                (x.max(0), y.max(0), ow, oh)
            }
            None => (CW_USEDEFAULT, CW_USEDEFAULT, ow, oh),
        }
    };
    let title = wide(spec.title);
    // SAFETY: class registered above; strings outlive the call.
    let hwnd = unsafe {
        CreateWindowExW(
            ex,
            class,
            PCWSTR(title.as_ptr()),
            style,
            x,
            y,
            w,
            h,
            owner_hwnd,
            HMENU::default(),
            hinstance(),
            None,
        )?
    };
    let id = WindowId::from_hwnd(hwnd);
    WINDATA.with(|m| {
        m.borrow_mut().insert(
            id.0,
            WinData {
                min_client: spec.min_client,
                popup: matches!(spec.kind, WindowKind::Popup { .. }),
                fixed_height: spec.kind == WindowKind::Floating,
                ..Default::default()
            },
        )
    });
    if spec.kind == WindowKind::Floating {
        square_corners(hwnd);
    }
    if let WindowKind::Popup { transparent: true } = spec.kind {
        // SAFETY: layered window must get attributes before it is shown.
        unsafe {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
        }
    }
    if let WindowKind::Popup { transparent: false } = spec.kind {
        if round_popup(hwnd) {
            WINDATA.with(|m| {
                if let Some(d) = m.borrow_mut().get_mut(&id.0) {
                    d.rounded = true;
                }
            });
            if let Some(cr) = POPUP_BORDER.with(|c| c.get()) {
                popup_border_attr(hwnd, cr);
            }
        }
    }
    Ok(id)
}

/// Asks DWM for small rounded corners (Windows 11, `DWMWA_WINDOW_CORNER_PREFERENCE`
/// 33 = `DWMWCP_ROUNDSMALL`), as the system's own menus and tooltips have; false
/// where the attribute is unknown (Windows 10), and the popup stays square.
fn round_popup(hwnd: HWND) -> bool {
    let pref: u32 = 3;
    // SAFETY: the attribute value is a plain 4-byte integer.
    unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(33),
            &pref as *const u32 as *const core::ffi::c_void,
            4,
        )
        .is_ok()
    }
}

/// Asks DWM for square corners (`DWMWA_WINDOW_CORNER_PREFERENCE` 33 =
/// `DWMWCP_DONOTROUND`) instead of Windows 11's rounded window corners; where
/// the attribute is unknown (Windows 10) the corners are square anyway.
fn square_corners(hwnd: HWND) {
    let pref: u32 = 1;
    // SAFETY: the attribute value is a plain 4-byte integer.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(33),
            &pref as *const u32 as *const core::ffi::c_void,
            4,
        );
    }
}

fn popup_border_attr(hwnd: HWND, colorref: u32) {
    // SAFETY: `DWMWA_BORDER_COLOR` (34) takes a 4-byte COLORREF.
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWINDOWATTRIBUTE(34),
            &colorref as *const u32 as *const core::ffi::c_void,
            4,
        );
    }
}

/// Colour of the 1 px border DWM draws around rounded popups (the theme's menu
/// border): it lies over the popup's own frame, which the rounded corners clip.
/// Applies to open popups and to those created later.
pub fn set_popup_border(color: Color) {
    let cr = (color.r as u32) | ((color.g as u32) << 8) | ((color.b as u32) << 16);
    POPUP_BORDER.with(|c| c.set(Some(cr)));
    let rounded: Vec<isize> = WINDATA.with(|m| {
        m.borrow()
            .iter()
            .filter(|(_, d)| d.rounded)
            .map(|(&h, _)| h)
            .collect()
    });
    for h in rounded {
        popup_border_attr(HWND(h as *mut core::ffi::c_void), cr);
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Show {
    Normal,
    NoActivate,
    Maximized,
    Minimized,
    Restore,
    Hide,
}

/// Saved window placement (normal rectangle in workspace coordinates).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub struct Placement {
    pub rect: Rect,
    pub maximized: bool,
}

impl WindowId {
    pub fn invalidate(self) {
        // SAFETY: invalid handles fail cleanly.
        unsafe {
            let _ = InvalidateRect(self.hwnd(), None, false);
        }
    }

    pub fn invalidate_rect(self, r: Rect) {
        if r.is_empty() {
            return;
        }
        let rc = RECT {
            left: r.x,
            top: r.y,
            right: r.right(),
            bottom: r.bottom(),
        };
        // SAFETY: valid RECT pointer.
        unsafe {
            let _ = InvalidateRect(self.hwnd(), Some(&rc), false);
        }
    }

    pub fn client_size(self) -> (i32, i32) {
        let mut rc = RECT::default();
        // SAFETY: valid RECT pointer.
        unsafe {
            let _ = GetClientRect(self.hwnd(), &mut rc);
        }
        (rc.right - rc.left, rc.bottom - rc.top)
    }

    pub fn window_rect(self) -> Rect {
        let mut rc = RECT::default();
        // SAFETY: valid RECT pointer.
        unsafe {
            let _ = GetWindowRect(self.hwnd(), &mut rc);
        }
        Rect::new(rc.left, rc.top, rc.right - rc.left, rc.bottom - rc.top)
    }

    pub fn dpi(self) -> u32 {
        // SAFETY: invalid handles return 0.
        let d = unsafe { GetDpiForWindow(self.hwnd()) };
        if d == 0 {
            system_dpi()
        } else {
            d
        }
    }

    pub fn scale(self) -> f32 {
        self.dpi() as f32 / 96.0
    }

    pub fn set_title(self, s: &str) {
        let t = wide(s);
        // SAFETY: NUL-terminated buffer.
        unsafe {
            let _ = SetWindowTextW(self.hwnd(), PCWSTR(t.as_ptr()));
        }
    }

    pub fn show(self, how: Show) {
        let cmd = match how {
            Show::Normal => SW_SHOW,
            Show::NoActivate => SW_SHOWNOACTIVATE,
            Show::Maximized => SW_SHOWMAXIMIZED,
            Show::Minimized => SW_MINIMIZE,
            Show::Restore => SW_RESTORE,
            Show::Hide => SW_HIDE,
        };
        // SAFETY: no preconditions.
        unsafe {
            let _ = ShowWindow(self.hwnd(), cmd);
        }
    }

    pub fn destroy(self) {
        // SAFETY: invalid handles fail cleanly.
        unsafe {
            let _ = DestroyWindow(self.hwnd());
        }
    }

    pub fn is_visible(self) -> bool {
        // SAFETY: no preconditions.
        unsafe { IsWindowVisible(self.hwnd()).as_bool() }
    }

    pub fn is_minimized(self) -> bool {
        // SAFETY: no preconditions.
        unsafe { IsIconic(self.hwnd()).as_bool() }
    }

    pub fn is_maximized(self) -> bool {
        // SAFETY: no preconditions.
        unsafe { IsZoomed(self.hwnd()).as_bool() }
    }

    pub fn exists(self) -> bool {
        // SAFETY: no preconditions.
        unsafe { IsWindow(self.hwnd()).as_bool() }
    }

    pub fn set_capture(self) {
        // SAFETY: no preconditions.
        unsafe {
            SetCapture(self.hwnd());
        }
    }

    pub fn has_capture(self) -> bool {
        // SAFETY: no preconditions.
        unsafe { GetCapture() == self.hwnd() }
    }

    pub fn release_capture() {
        // SAFETY: no preconditions.
        unsafe {
            let _ = ReleaseCapture();
        }
    }

    pub fn focus(self) {
        // SAFETY: no preconditions.
        unsafe {
            let _ = SetFocus(self.hwnd());
        }
    }

    pub fn has_focus(self) -> bool {
        // SAFETY: no preconditions.
        unsafe { GetFocus() == self.hwnd() }
    }

    pub fn set_timer(self, id: usize, ms: u32) {
        // SAFETY: window-bound timer, no callback.
        unsafe {
            SetTimer(self.hwnd(), id, ms, None);
        }
    }

    pub fn kill_timer(self, id: usize) {
        // SAFETY: no preconditions.
        unsafe {
            let _ = KillTimer(self.hwnd(), id);
        }
    }

    pub fn poster(self) -> Poster {
        Poster(self.0)
    }

    /// Minimum client size in 96-DPI units, enforced through `WM_GETMINMAXINFO`.
    pub fn set_min_client(self, w: i32, h: i32) {
        WINDATA.with(|m| {
            if let Some(d) = m.borrow_mut().get_mut(&self.0) {
                d.min_client = (w, h);
            }
        });
    }

    pub fn set_cursor(self, c: CursorKind) {
        let changed = WINDATA.with(|m| {
            if let Some(d) = m.borrow_mut().get_mut(&self.0) {
                let ch = d.cursor != c;
                d.cursor = c;
                ch
            } else {
                false
            }
        });
        if changed {
            apply_cursor(c);
        }
    }

    pub fn client_to_screen(self, x: i32, y: i32) -> (i32, i32) {
        let mut p = POINT { x, y };
        // SAFETY: valid POINT pointer.
        unsafe {
            let _ = ClientToScreen(self.hwnd(), &mut p);
        }
        (p.x, p.y)
    }

    pub fn screen_to_client(self, x: i32, y: i32) -> (i32, i32) {
        let mut p = POINT { x, y };
        // SAFETY: valid POINT pointer.
        unsafe {
            let _ = ScreenToClient(self.hwnd(), &mut p);
        }
        (p.x, p.y)
    }

    /// Moves/resizes the window (outer rectangle, screen pixels).
    pub fn set_rect(self, r: Rect) {
        // SAFETY: no preconditions.
        unsafe {
            let _ = SetWindowPos(
                self.hwnd(),
                HWND::default(),
                r.x,
                r.y,
                r.w,
                r.h,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// Sets the size-grip rectangle (client pixels); empty disables it.
    pub fn set_grip_rect(self, r: Rect) {
        WINDATA.with(|m| {
            if let Some(d) = m.borrow_mut().get_mut(&self.0) {
                d.grip = r;
            }
        });
    }

    /// Positions a popup above all windows without activating it.
    pub fn set_popup_rect(self, r: Rect, visible: bool) {
        let mut flags = SWP_NOACTIVATE;
        if visible {
            flags |= SWP_SHOWWINDOW;
        }
        // SAFETY: no preconditions.
        unsafe {
            let _ = SetWindowPos(self.hwnd(), HWND_TOPMOST, r.x, r.y, r.w, r.h, flags);
        }
    }

    pub fn set_topmost(self, on: bool) {
        let after = if on { HWND_TOPMOST } else { HWND_NOTOPMOST };
        // SAFETY: no preconditions.
        unsafe {
            let _ = SetWindowPos(
                self.hwnd(),
                after,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    /// Resizes the window so that its client area is `w`×`h` physical pixels.
    pub fn set_client_size(self, w: i32, h: i32) {
        // SAFETY: reading styles has no preconditions.
        let (style, ex) = unsafe {
            (
                WINDOW_STYLE(GetWindowLongW(self.hwnd(), GWL_STYLE) as u32),
                WINDOW_EX_STYLE(GetWindowLongW(self.hwnd(), GWL_EXSTYLE) as u32),
            )
        };
        let (ow, oh) = outer_size(w, h, style, ex, self.dpi());
        // SAFETY: no preconditions.
        unsafe {
            let _ = SetWindowPos(
                self.hwnd(),
                HWND::default(),
                0,
                0,
                ow,
                oh,
                SWP_NOZORDER | SWP_NOMOVE | SWP_NOACTIVATE,
            );
        }
    }

    pub fn placement(self) -> Placement {
        let mut wp = WINDOWPLACEMENT {
            length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
            ..Default::default()
        };
        // SAFETY: valid, sized WINDOWPLACEMENT.
        unsafe {
            let _ = GetWindowPlacement(self.hwnd(), &mut wp);
        }
        let r = wp.rcNormalPosition;
        Placement {
            rect: Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top),
            maximized: wp.showCmd == SW_SHOWMAXIMIZED.0 as u32 || self.is_maximized(),
        }
    }

    /// Restores a saved placement, moving it to the nearest monitor if it is off-screen.
    /// Does not show the window.
    pub fn set_placement(self, p: Placement) {
        let mut r = p.rect;
        if r.w <= 0 || r.h <= 0 {
            return;
        }
        let rc = RECT {
            left: r.x,
            top: r.y,
            right: r.right(),
            bottom: r.bottom(),
        };
        // SAFETY: plain monitor queries with valid pointers.
        unsafe {
            let mon = MonitorFromRect(&rc, MONITOR_DEFAULTTONULL);
            let visible = !mon.is_invalid();
            let mon = if visible {
                mon
            } else {
                MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST)
            };
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(mon, &mut mi).as_bool() {
                let wa = mi.rcWork;
                let ww = wa.right - wa.left;
                let wh = wa.bottom - wa.top;
                if !visible {
                    r.w = r.w.min(ww);
                    r.h = r.h.min(wh);
                    r.x = wa.left + (ww - r.w) / 2;
                    r.y = wa.top + (wh - r.h) / 2;
                }
            }
            let wp = WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                flags: WINDOWPLACEMENT_FLAGS(0),
                showCmd: SW_HIDE.0 as u32,
                ptMinPosition: POINT { x: -1, y: -1 },
                ptMaxPosition: POINT { x: -1, y: -1 },
                rcNormalPosition: RECT {
                    left: r.x,
                    top: r.y,
                    right: r.right(),
                    bottom: r.bottom(),
                },
            };
            let _ = SetWindowPlacement(self.hwnd(), &wp);
        }
    }

    /// Dark title bar (DWMWA_USE_IMMERSIVE_DARK_MODE 20, falling back to 19 on 1809–1903)
    /// and, on Windows 11, the caption colour (DWMWA_CAPTION_COLOR 35).
    pub fn set_titlebar_theme(self, dark: bool, caption: Option<Color>) {
        let v = BOOL::from(dark);
        // SAFETY: attribute values are plain 4-byte integers.
        unsafe {
            if DwmSetWindowAttribute(
                self.hwnd(),
                DWMWINDOWATTRIBUTE(20),
                &v as *const BOOL as *const core::ffi::c_void,
                4,
            )
            .is_err()
            {
                let _ = DwmSetWindowAttribute(
                    self.hwnd(),
                    DWMWINDOWATTRIBUTE(19),
                    &v as *const BOOL as *const core::ffi::c_void,
                    4,
                );
            }
            if let Some(c) = caption {
                let cr: u32 = (c.r as u32) | ((c.g as u32) << 8) | ((c.b as u32) << 16);
                let _ = DwmSetWindowAttribute(
                    self.hwnd(),
                    DWMWINDOWATTRIBUTE(35),
                    &cr as *const u32 as *const core::ffi::c_void,
                    4,
                );
            }
        }
    }

    /// Colours used for `WM_CTLCOLOREDIT` of child EDIT controls.
    pub fn set_child_edit_colors(self, text: Color, bg: Color) {
        WINDATA.with(|m| {
            if let Some(d) = m.borrow_mut().get_mut(&self.0) {
                let t = (text.r as u32) | ((text.g as u32) << 8) | ((text.b as u32) << 16);
                let b = (bg.r as u32) | ((bg.g as u32) << 8) | ((bg.b as u32) << 16);
                if d.ctl_brush != 0 && d.ctl_bg == b && d.ctl_text == t {
                    return;
                }
                // SAFETY: we own the brush handle stored in WinData.
                unsafe {
                    if d.ctl_brush != 0 {
                        let _ = DeleteObject(HGDIOBJ(d.ctl_brush as *mut core::ffi::c_void));
                    }
                    d.ctl_brush = CreateSolidBrush(COLORREF(b)).0 as isize;
                }
                d.ctl_text = t;
                d.ctl_bg = b;
            }
        });
    }

    /// Colours of one child EDIT, overriding [`WindowId::set_child_edit_colors`].
    pub fn set_child_edit_colors_for(self, child: WindowId, text: Color, bg: Color) {
        WINDATA.with(|m| {
            if let Some(d) = m.borrow_mut().get_mut(&self.0) {
                let t = (text.r as u32) | ((text.g as u32) << 8) | ((text.b as u32) << 16);
                let b = (bg.r as u32) | ((bg.g as u32) << 8) | ((bg.b as u32) << 16);
                let key = child.0;
                if let Some(o) = d.ctl_overrides.iter_mut().find(|o| o.0 == key) {
                    if o.1 == t && o.2 == b {
                        return;
                    }
                    // SAFETY: we own the brush handle stored in WinData.
                    unsafe {
                        let _ = DeleteObject(HGDIOBJ(o.3 as *mut core::ffi::c_void));
                        o.3 = CreateSolidBrush(COLORREF(b)).0 as isize;
                    }
                    o.1 = t;
                    o.2 = b;
                    return;
                }
                // SAFETY: plain GDI brush creation; the handle is owned by WinData.
                let brush = unsafe { CreateSolidBrush(COLORREF(b)).0 as isize };
                d.ctl_overrides.push((key, t, b, brush));
            }
        });
    }

    pub fn bring_to_front(self) {
        // SAFETY: no preconditions.
        unsafe {
            if IsIconic(self.hwnd()).as_bool() {
                let _ = ShowWindow(self.hwnd(), SW_RESTORE);
            }
            let _ = SetForegroundWindow(self.hwnd());
        }
    }
}

fn apply_cursor(c: CursorKind) {
    let id = match c {
        CursorKind::Arrow => IDC_ARROW,
        CursorKind::SizeWE => IDC_SIZEWE,
        CursorKind::SizeNS => IDC_SIZENS,
        CursorKind::Hand => IDC_HAND,
        CursorKind::IBeam => IDC_IBEAM,
        CursorKind::Wait => IDC_WAIT,
    };
    // SAFETY: system cursors are shared resources.
    unsafe {
        if let Ok(h) = LoadCursorW(HINSTANCE::default(), id) {
            SetCursor(h);
        }
    }
}

/// Screen position of the mouse cursor.
pub fn cursor_pos() -> (i32, i32) {
    let mut p = POINT::default();
    // SAFETY: valid POINT pointer.
    unsafe {
        let _ = GetCursorPos(&mut p);
    }
    (p.x, p.y)
}

/// Work area (screen pixels) of the monitor nearest to the point.
pub fn work_area_at(x: i32, y: i32) -> Rect {
    // SAFETY: plain monitor query with a valid pointer.
    unsafe {
        let mon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut mi).as_bool() {
            let r = mi.rcWork;
            return Rect::new(r.left, r.top, r.right - r.left, r.bottom - r.top);
        }
    }
    Rect::new(0, 0, 1920, 1080)
}

/// System double-click time in milliseconds.
pub fn double_click_ms() -> u32 {
    // SAFETY: no preconditions.
    unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime() }
}

/// Submenu hover delay (`SPI_GETMENUSHOWDELAY`), default 400 ms.
pub fn menu_show_delay_ms() -> u32 {
    let mut v: u32 = 400;
    // SAFETY: valid out pointer of the documented type.
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETMENUSHOWDELAY,
            0,
            Some(&mut v as *mut u32 as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    v.min(5000)
}

/// Lines scrolled per wheel notch (`SPI_GETWHEELSCROLLLINES`); `u32::MAX` = one page.
pub fn wheel_scroll_lines() -> u32 {
    let mut v: u32 = 3;
    // SAFETY: valid out pointer of the documented type.
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_GETWHEELSCROLLLINES,
            0,
            Some(&mut v as *mut u32 as *mut core::ffi::c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
    }
    v
}

/// Finds the main window of an already running instance.
pub fn find_main_window() -> Option<WindowId> {
    // SAFETY: class name is a static string.
    let h = unsafe { FindWindowW(CLASS_MAIN, PCWSTR::null()).unwrap_or_default() };
    if h.is_invalid() {
        None
    } else {
        Some(WindowId::from_hwnd(h))
    }
}

/// Sends `WM_COPYDATA` to another window (single-instance argument forwarding).
pub fn send_copy_data(target: WindowId, kind: usize, data: &[u8]) -> bool {
    let cds = COPYDATASTRUCT {
        dwData: kind,
        cbData: data.len() as u32,
        lpData: data.as_ptr() as *mut core::ffi::c_void,
    };
    // SAFETY: the struct and buffer outlive the synchronous SendMessageTimeoutW call.
    unsafe {
        let mut result = 0usize;
        let r = SendMessageTimeoutW(
            target.hwnd(),
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&cds as *const COPYDATASTRUCT as isize),
            SMTO_ABORTIFHUNG,
            5000,
            Some(&mut result),
        );
        r.0 != 0
    }
}

/// Allows the given process to take the foreground (used before forwarding to the
/// first instance).
pub fn allow_set_foreground_any() {
    // SAFETY: no preconditions.
    unsafe {
        let _ = AllowSetForegroundWindow(u32::MAX);
    }
}

fn mods_from_wparam(wp: WPARAM) -> Mods {
    let k = wp.0 as u32;
    Mods {
        ctrl: k & 0x0008 != 0,
        shift: k & 0x0004 != 0,
        alt: key_down(VK_MENU.0 as u32),
    }
}

fn lo_i16(v: isize) -> i32 {
    (v & 0xFFFF) as u16 as i16 as i32
}

fn hi_i16(v: isize) -> i32 {
    ((v >> 16) & 0xFFFF) as u16 as i16 as i32
}

fn translate(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> Option<Event> {
    let id = WindowId::from_hwnd(hwnd);
    let ev = match msg {
        WM_CREATE => Event::Create,
        WM_SIZE => Event::Size {
            w: (lp.0 & 0xFFFF) as i32,
            h: ((lp.0 >> 16) & 0xFFFF) as i32,
            minimized: wp.0 as u32 == SIZE_MINIMIZED,
            maximized: wp.0 as u32 == SIZE_MAXIMIZED,
        },
        WM_MOVE => Event::Moved,
        WM_MOUSEMOVE => {
            let need = WINDATA.with(|m| {
                m.borrow_mut()
                    .get_mut(&id.0)
                    .map(|d| {
                        let n = !d.tracking_leave;
                        d.tracking_leave = true;
                        n
                    })
                    .unwrap_or(false)
            });
            if need {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: valid TRACKMOUSEEVENT.
                unsafe {
                    let _ = TrackMouseEvent(&mut tme);
                }
            }
            Event::MouseMove {
                x: lo_i16(lp.0),
                y: hi_i16(lp.0),
                mods: mods_from_wparam(wp),
            }
        }
        WM_MOUSELEAVE => {
            WINDATA.with(|m| {
                if let Some(d) = m.borrow_mut().get_mut(&id.0) {
                    d.tracking_leave = false;
                }
            });
            Event::MouseLeave
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONDBLCLK | WM_MBUTTONDOWN
        | WM_MBUTTONDBLCLK => {
            let button = match msg {
                WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => MouseButton::Left,
                WM_RBUTTONDOWN | WM_RBUTTONDBLCLK => MouseButton::Right,
                _ => MouseButton::Middle,
            };
            Event::MouseDown {
                button,
                x: lo_i16(lp.0),
                y: hi_i16(lp.0),
                mods: mods_from_wparam(wp),
                double: matches!(msg, WM_LBUTTONDBLCLK | WM_RBUTTONDBLCLK | WM_MBUTTONDBLCLK),
            }
        }
        WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP => {
            let button = match msg {
                WM_LBUTTONUP => MouseButton::Left,
                WM_RBUTTONUP => MouseButton::Right,
                _ => MouseButton::Middle,
            };
            Event::MouseUp {
                button,
                x: lo_i16(lp.0),
                y: hi_i16(lp.0),
                mods: mods_from_wparam(wp),
            }
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            let (x, y) = id.screen_to_client(lo_i16(lp.0), hi_i16(lp.0));
            Event::Wheel {
                delta,
                x,
                y,
                mods: mods_from_wparam(wp),
            }
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => Event::KeyDown {
            vk: wp.0 as u32,
            mods: current_mods(),
            repeat: (lp.0 >> 30) & 1 != 0,
            sys: msg == WM_SYSKEYDOWN,
        },
        WM_KEYUP | WM_SYSKEYUP => Event::KeyUp {
            vk: wp.0 as u32,
            sys: msg == WM_SYSKEYUP,
        },
        WM_CHAR => {
            let unit = wp.0 as u16;
            if (0xD800..0xDC00).contains(&unit) {
                WINDATA.with(|m| {
                    if let Some(d) = m.borrow_mut().get_mut(&id.0) {
                        d.pending_surrogate = unit;
                    }
                });
                return None;
            }
            let ch = if (0xDC00..0xE000).contains(&unit) {
                let hi = WINDATA.with(|m| {
                    m.borrow_mut()
                        .get_mut(&id.0)
                        .map(|d| std::mem::take(&mut d.pending_surrogate))
                        .unwrap_or(0)
                });
                char::decode_utf16([hi, unit]).next()?.ok()?
            } else {
                char::from_u32(unit as u32)?
            };
            Event::Char(ch)
        }
        WM_SETFOCUS => Event::SetFocus,
        WM_KILLFOCUS => Event::KillFocus,
        WM_CAPTURECHANGED => Event::CaptureLost,
        WM_TIMER => Event::Timer(wp.0),
        WM_COMMAND => {
            let code = ((wp.0 >> 16) & 0xFFFF) as u16;
            let cid = (wp.0 & 0xFFFF) as u16;
            if code == 0x1800 {
                // THBN_CLICKED
                Event::ThumbButton(cid)
            } else {
                Event::Command {
                    id: cid,
                    code,
                    ctl: WindowId(lp.0),
                }
            }
        }
        WM_SETTINGCHANGE => {
            let s = if lp.0 != 0 {
                // SAFETY: for WM_SETTINGCHANGE, lParam is either NULL or a NUL-terminated
                // UTF-16 string owned by the sender for the duration of the call.
                unsafe { PCWSTR(lp.0 as *const u16).to_string().unwrap_or_default() }
            } else {
                String::new()
            };
            Event::SettingChange(s)
        }
        crate::sys::cdrom::WM_DEVICECHANGE => {
            Event::VolumeChange(crate::sys::cdrom::volume_change(wp.0, lp.0)?)
        }
        WM_THEMECHANGED => Event::ThemeChanged,
        WM_CLOSE => Event::Close,
        WM_DESTROY => Event::Destroy,
        WM_ACTIVATEAPP => Event::ActivateApp(wp.0 != 0),
        WM_ACTIVATE => Event::Activate((wp.0 & 0xFFFF) as u32 != WA_INACTIVE),
        WM_COPYDATA => {
            if lp.0 == 0 {
                return None;
            }
            // SAFETY: for WM_COPYDATA, lParam points to a COPYDATASTRUCT valid during the call.
            unsafe {
                let cds = &*(lp.0 as *const COPYDATASTRUCT);
                let data = if cds.lpData.is_null() || cds.cbData == 0 {
                    Vec::new()
                } else {
                    std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize)
                        .to_vec()
                };
                Event::CopyData {
                    kind: cds.dwData,
                    data,
                }
            }
        }
        WM_HOTKEY => Event::Hotkey(wp.0 as i32),
        WM_CANCELMODE => Event::CancelMode,
        WM_DISPLAYCHANGE => Event::DisplayChange,
        WM_QUERYENDSESSION => Event::QueryEndSession,
        WM_ENDSESSION => Event::EndSession(wp.0 != 0),
        m if m == WM_TRAY => Event::Tray {
            event: (lp.0 & 0xFFFF) as u32,
            x: lo_i16(wp.0 as isize),
            y: hi_i16(wp.0 as isize),
        },
        m if (WM_APP..WM_APP + 0x3F00).contains(&m) => Event::App {
            msg: m - WM_APP,
            wparam: wp.0,
            lparam: lp.0,
        },
        m if m != 0 && m == MSG_TASKBAR_CREATED.with(|c| c.get()) => Event::TaskbarCreated,
        m if m != 0 && m == MSG_TASKBAR_BUTTON.with(|c| c.get()) => Event::TaskbarButtonCreated,
        _ => return None,
    };
    Some(ev)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let id = WindowId::from_hwnd(hwnd);
    match msg {
        WM_ERASEBKGND => return LRESULT(1),
        WM_MOUSEACTIVATE => {
            let popup = WINDATA.with(|m| m.borrow().get(&id.0).map(|d| d.popup).unwrap_or(false));
            if popup {
                return LRESULT(MA_NOACTIVATE as isize);
            }
        }
        WM_GETMINMAXINFO => {
            let min = WINDATA.with(|m| {
                m.borrow()
                    .get(&id.0)
                    .map(|d| (d.min_client, d.fixed_height))
            });
            if let Some(((mw, mh), fixed_height)) = min {
                if mw > 0 && mh > 0 && lp.0 != 0 {
                    let dpi = id.dpi();
                    let scale = dpi as f32 / 96.0;
                    let style = WINDOW_STYLE(GetWindowLongW(hwnd, GWL_STYLE) as u32);
                    let ex = WINDOW_EX_STYLE(GetWindowLongW(hwnd, GWL_EXSTYLE) as u32);
                    let (ow, oh) = outer_size(
                        (mw as f32 * scale).round() as i32,
                        (mh as f32 * scale).round() as i32,
                        style,
                        ex,
                        dpi,
                    );
                    let mmi = &mut *(lp.0 as *mut MINMAXINFO);
                    mmi.ptMinTrackSize.x = ow;
                    mmi.ptMinTrackSize.y = oh;
                    if fixed_height {
                        mmi.ptMaxTrackSize.y = oh;
                    }
                    return LRESULT(0);
                }
            }
        }
        WM_SETCURSOR => {
            if (lp.0 & 0xFFFF) as u32 == HTCLIENT && wp.0 as isize == id.0 {
                let c = WINDATA.with(|m| m.borrow().get(&id.0).map(|d| d.cursor));
                if let Some(c) = c {
                    apply_cursor(c);
                    return LRESULT(1);
                }
            }
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
            let child = lp.0;
            let data = WINDATA.with(|m| {
                m.borrow()
                    .get(&id.0)
                    .map(|d| match d.ctl_overrides.iter().find(|o| o.0 == child) {
                        Some(o) => (o.1, o.2, o.3),
                        None => (d.ctl_text, d.ctl_bg, d.ctl_brush),
                    })
            });
            if let Some((t, b, br)) = data {
                if br != 0 {
                    let hdc = HDC(wp.0 as *mut core::ffi::c_void);
                    SetTextColor(hdc, COLORREF(t));
                    SetBkColor(hdc, COLORREF(b));
                    return LRESULT(br);
                }
            }
        }
        WM_SYSCHAR => {
            // Alt+Space opens the system menu (DefWindowProc). Every other Alt+key goes
            // to our menu bar; DefWindowProc would beep on it, so it is swallowed.
            let unit = wp.0 as u32;
            if unit != 0x20 {
                if let Some(ch) = char::from_u32(unit) {
                    dispatch(id, Event::SysChar(ch));
                }
                return LRESULT(0);
            }
        }
        WM_NCHITTEST => {
            let (grip, fixed_height) = WINDATA
                .with(|m| m.borrow().get(&id.0).map(|d| (d.grip, d.fixed_height)))
                .unwrap_or_default();
            if fixed_height {
                // Only the side edges resize; the top edge moves the window
                // like the caption, the bottom edge does nothing.
                let r = DefWindowProcW(hwnd, msg, wp, lp);
                let edge = match u32::try_from(r.0) {
                    Ok(HTTOP) => HTCAPTION,
                    Ok(HTBOTTOM) => HTBORDER,
                    Ok(HTTOPLEFT | HTBOTTOMLEFT) => HTLEFT,
                    Ok(HTTOPRIGHT | HTBOTTOMRIGHT) => HTRIGHT,
                    _ => return r,
                };
                return LRESULT(edge as isize);
            }
            if !grip.is_empty() {
                let r = DefWindowProcW(hwnd, msg, wp, lp);
                if r.0 as u32 == HTCLIENT && !IsZoomed(hwnd).as_bool() {
                    let mut pt = POINT {
                        x: lo_i16(lp.0),
                        y: hi_i16(lp.0),
                    };
                    let _ = ScreenToClient(hwnd, &mut pt);
                    if grip.contains(pt.x, pt.y) {
                        return LRESULT(HTBOTTOMRIGHT as isize);
                    }
                }
                return r;
            }
        }
        WM_SYSCOMMAND => {
            // SC_KEYMENU (Alt / F10 without a native menu) would also beep or enter
            // a modal menu loop; our own menu bar handles Alt.
            if (wp.0 & 0xFFF0) as u32 == SC_KEYMENU && lp.0 != 0x20 {
                return LRESULT(0);
            }
        }
        WM_PAINT => {
            // The region's rectangles, read before BeginPaint validates it.
            let mut rects = Vec::new();
            update_rects(hwnd, &mut rects);
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !IsIconic(hwnd).as_bool() {
                let r = ps.rcPaint;
                PAINT_RECT.with(|c| {
                    c.set(Some(Rect::new(
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                    )))
                });
                // Restored afterwards: another window may paint inside this paint.
                let dc = PAINT_DC.with(|c| c.replace((hwnd.0 as isize, hdc.0 as isize)));
                let region = PAINT_RECTS.with(|c| c.replace(rects));
                dispatch(id, Event::Paint);
                PAINT_RECTS.with(|c| c.replace(region));
                PAINT_DC.with(|c| c.set(dc));
                PAINT_RECT.with(|c| c.set(None));
            }
            let _ = EndPaint(hwnd, &ps);
            return LRESULT(0);
        }
        WM_DPICHANGED => {
            let dpi = (wp.0 & 0xFFFF) as u32;
            dispatch(id, Event::DpiChanged { dpi });
            if lp.0 != 0 {
                let r = &*(lp.0 as *const RECT);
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
        WM_NCDESTROY => {
            let r = DefWindowProcW(hwnd, msg, wp, lp);
            let data = WINDATA.with(|m| m.borrow_mut().remove(&id.0));
            if let Some(d) = data {
                if d.ctl_brush != 0 {
                    let _ = DeleteObject(HGDIOBJ(d.ctl_brush as *mut core::ffi::c_void));
                }
                for o in d.ctl_overrides {
                    let _ = DeleteObject(HGDIOBJ(o.3 as *mut core::ffi::c_void));
                }
            }
            return r;
        }
        _ => {}
    }
    if let Some(ev) = translate(hwnd, msg, wp, lp) {
        if let Some(r) = dispatch(id, ev) {
            return LRESULT(r);
        }
    }
    DefWindowProcW(hwnd, msg, wp, lp)
}

// ---------------------------------------------------------------------------------------
// EDIT subclassing (used by sys::edit)

pub(crate) fn subclass_edit(edit: HWND) {
    // SAFETY: the subclass procedure is a static function; ref data unused.
    unsafe {
        let _ =
            windows::Win32::UI::Shell::SetWindowSubclass(edit, Some(edit_subclass), SUBCLASS_ID, 0);
    }
}

unsafe extern "system" fn edit_subclass(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass};
    match msg {
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wp.0 as u32;
            let mods = current_mods();
            let forward = matches!(
                vk,
                0x0D | 0x1B | 0x09 | 0x26 | 0x28 | 0x21 | 0x22 | 0x70..=0x87
            ) || (mods.ctrl
                && !matches!(
                    vk,
                    0x41 | 0x43
                        | 0x56
                        | 0x58
                        | 0x5A
                        | 0x59
                        | 0x25
                        | 0x27
                        | 0x08
                        | 0x2E
                        | 0x24
                        | 0x23
                ))
                || mods.alt;
            if mods.ctrl && vk == 0x41 && !mods.shift && !mods.alt {
                // Ctrl+A selects everything.
                SendMessageW(hwnd, 0x00B1 /* EM_SETSEL */, WPARAM(0), LPARAM(-1));
                return LRESULT(0);
            }
            if forward {
                let parent = GetParent(hwnd).unwrap_or_default();
                if !parent.is_invalid() {
                    let r = dispatch(
                        WindowId::from_hwnd(parent),
                        Event::EditKey {
                            ctl: WindowId::from_hwnd(hwnd),
                            vk,
                            mods,
                        },
                    );
                    if r.is_some() {
                        return LRESULT(0);
                    }
                }
            }
        }
        WM_CHAR => {
            // Enter / Tab / Esc / Ctrl+Backspace in a single-line EDIT beep or insert junk.
            // A multi-line EDIT keeps Enter; plain Tab moves the focus (the parent
            // handles the forwarded key), so its character is dropped too.
            let c = wp.0 as u32;
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            let multiline = style & 0x0004 != 0; // ES_MULTILINE
            let tab_moves_focus = c == 0x09 && !current_mods().ctrl;
            if c == 0x1B
                || c == 0x7F
                || c == 0x01
                || (!multiline && (c == 0x0D || c == 0x09))
                || (multiline && tab_moves_focus)
            {
                return LRESULT(0);
            }
        }
        WM_CONTEXTMENU => {
            let parent = GetParent(hwnd).unwrap_or_default();
            if !parent.is_invalid() {
                let mut pt = POINT {
                    x: (lp.0 & 0xFFFF) as u16 as i16 as i32,
                    y: ((lp.0 >> 16) & 0xFFFF) as u16 as i16 as i32,
                };
                if lp.0 == -1 {
                    // Keyboard (Shift+F10 / Apps key): below the box's left edge.
                    let mut r = RECT::default();
                    let _ = GetWindowRect(hwnd, &mut r);
                    pt = POINT {
                        x: r.left,
                        y: r.bottom,
                    };
                }
                let _ = ScreenToClient(parent, &mut pt);
                let r = dispatch(
                    WindowId::from_hwnd(parent),
                    Event::EditContextMenu {
                        ctl: WindowId::from_hwnd(hwnd),
                        keyboard: lp.0 == -1,
                        x: pt.x,
                        y: pt.y,
                    },
                );
                if r.is_some() {
                    return LRESULT(0);
                }
            }
        }
        WM_NCDESTROY => {
            let _ = RemoveWindowSubclass(hwnd, Some(edit_subclass), SUBCLASS_ID);
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

//! Notification area icon (`Shell_NotifyIconW`, `NOTIFYICON_VERSION_4`), its
//! native popup menu, and the window visibility helpers of "minimize / close to
//! tray" (README §16).
//!
//! Callbacks arrive as [`super::window::Event::Tray`]: `event` is the version-4
//! notification (`LOWORD(lParam)`, one of the `*_EVENT` constants below) and
//! `x`/`y` are the anchor point in screen pixels (`wParam`).

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HINSTANCE, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
    HDC,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NIM_SETVERSION, NINF_KEY, NIN_SELECT, NOTIFYICONDATAW, NOTIFYICON_VERSION_4,
    NOTIFY_ICON_DATA_FLAGS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, ChangeWindowMessageFilterEx, CreatePopupMenu, DestroyIcon, DestroyMenu,
    FindWindowW, GetSystemMetrics, IsIconic, IsWindowVisible, LoadIconW, LoadImageW, PostMessageW,
    RegisterWindowMessageW, SetForegroundWindow, SetMenuDefaultItem, SetMenuItemInfoW,
    ShowOwnedPopups, ShowWindow, TrackPopupMenuEx, HICON, IDI_APPLICATION, IMAGE_ICON,
    LR_DEFAULTCOLOR, MENUITEMINFOW, MF_GRAYED, MF_SEPARATOR, MF_STRING, MIIM_BITMAP, MSGFLT_ALLOW,
    SM_CXSMICON, SM_MENUDROPALIGNMENT, SW_HIDE, SW_RESTORE, SW_SHOW, TPM_LEFTALIGN, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTALIGN, TPM_RIGHTBUTTON, WM_CONTEXTMENU, WM_LBUTTONDBLCLK, WM_NULL,
};

use super::window::{WindowId, WM_TRAY};
use super::{wide, SysError, SysResult};

/// Left click, or Enter on the focused icon.
pub const SELECT_EVENT: u32 = NIN_SELECT;
/// Space / Enter on the icon focused with the keyboard (`NIN_KEYSELECT`).
pub const KEY_SELECT_EVENT: u32 = NIN_SELECT | NINF_KEY;
/// Second click of a double click.
pub const DOUBLE_CLICK_EVENT: u32 = WM_LBUTTONDBLCLK;
/// Right click, or Shift+F10 / the Apps key on the focused icon.
pub const CONTEXT_MENU_EVENT: u32 = WM_CONTEXTMENU;

/// Longest tooltip in UTF-16 units: `szTip` holds 128 including the NUL.
pub const TIP_MAX: usize = 127;

/// `uID` of our only icon.
const ICON_ID: u32 = 1;
/// Resource id of the application icon (`res/lorem.rc`).
const APP_ICON: usize = 1;

/// The application's notification area icon. Nothing is shown until
/// [`TrayIcon::show`]; dropping it removes the icon.
pub struct TrayIcon {
    hwnd: HWND,
    icon: HICON,
    /// Pixel size of `icon` (0 = not loaded).
    icon_px: i32,
    /// Whether the icon was loaded from our resources (and must be destroyed).
    own_icon: bool,
    added: bool,
    tip: String,
}

fn hinstance() -> HINSTANCE {
    // SAFETY: GetModuleHandleW(None) returns the current module and never fails in practice.
    unsafe {
        GetModuleHandleW(PCWSTR::null())
            .map(|m| HINSTANCE(m.0))
            .unwrap_or_default()
    }
}

/// DPI of the taskbar that hosts the notification area (primary monitor), else
/// the system DPI.
fn taskbar_dpi() -> u32 {
    // SAFETY: plain window lookup and DPI query; an invalid handle yields 0.
    let dpi = unsafe {
        match FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()) {
            Ok(h) if !h.is_invalid() => GetDpiForWindow(h),
            _ => 0,
        }
    };
    if dpi != 0 {
        return dpi;
    }
    // SAFETY: no preconditions.
    match unsafe { GetDpiForSystem() } {
        0 => 96,
        d => d,
    }
}

/// Small icon size (`SM_CXSMICON`) at the taskbar's DPI.
fn small_icon_px() -> i32 {
    let dpi = taskbar_dpi();
    // SAFETY: no preconditions.
    let px = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi) };
    if px > 0 {
        px
    } else {
        (16 * dpi as i32 + 48) / 96
    }
}

/// Copies `tip` into `szTip`, cut at [`TIP_MAX`] units without splitting a
/// surrogate pair (callers already shorten it with an ellipsis).
fn fill_tip(dst: &mut [u16; 128], tip: &str) {
    let mut n = 0;
    for c in tip.chars() {
        let mut buf = [0u16; 2];
        let units = c.encode_utf16(&mut buf);
        if n + units.len() > TIP_MAX {
            break;
        }
        dst[n..n + units.len()].copy_from_slice(units);
        n += units.len();
    }
    dst[n] = 0;
}

impl TrayIcon {
    /// An icon owned by `owner`, whose callbacks arrive as `Event::Tray`.
    pub fn new(owner: WindowId) -> TrayIcon {
        let hwnd = owner.hwnd();
        // SAFETY: registering a message name and changing this window's own UIPI
        // filter; both only read their arguments.
        unsafe {
            // An elevated Lorem still hears Explorer's restart (README §16: the icon
            // is added again on "TaskbarCreated").
            let msg = RegisterWindowMessageW(w!("TaskbarCreated"));
            if msg != 0 {
                let _ = ChangeWindowMessageFilterEx(hwnd, msg, MSGFLT_ALLOW, None);
            }
        }
        TrayIcon {
            hwnd,
            icon: HICON::default(),
            icon_px: 0,
            own_icon: false,
            added: false,
            tip: String::new(),
        }
    }

    /// The icon is in the notification area.
    pub fn is_shown(&self) -> bool {
        self.added
    }

    /// Loads the application icon at the taskbar's small icon size; returns
    /// whether it changed.
    fn load_icon(&mut self) -> bool {
        let px = small_icon_px();
        if px == self.icon_px && !self.icon.is_invalid() {
            return false;
        }
        // SAFETY: MAKEINTRESOURCE id of our icon group; the returned icon is owned
        // (no LR_SHARED) and destroyed in `free_icon`.
        let loaded = unsafe {
            LoadImageW(
                hinstance(),
                PCWSTR(std::ptr::without_provenance::<u16>(APP_ICON)),
                IMAGE_ICON,
                px,
                px,
                LR_DEFAULTCOLOR,
            )
        };
        let (icon, own) = match loaded {
            Ok(h) if !h.is_invalid() => (HICON(h.0), true),
            _ => {
                // No resource (test binaries): the stock application icon, shared.
                // SAFETY: stock icon lookup; shared icons are never destroyed.
                let stock = unsafe { LoadIconW(HINSTANCE::default(), IDI_APPLICATION) };
                (stock.unwrap_or_default(), false)
            }
        };
        self.free_icon();
        self.icon = icon;
        self.own_icon = own;
        self.icon_px = px;
        true
    }

    fn free_icon(&mut self) {
        if self.own_icon && !self.icon.is_invalid() {
            // SAFETY: the icon came from LoadImageW without LR_SHARED and is ours.
            unsafe {
                let _ = DestroyIcon(self.icon);
            }
        }
        self.icon = HICON::default();
        self.own_icon = false;
        self.icon_px = 0;
    }

    fn data(&self, flags: NOTIFY_ICON_DATA_FLAGS) -> NOTIFYICONDATAW {
        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: ICON_ID,
            uFlags: flags,
            uCallbackMessage: WM_TRAY,
            hIcon: self.icon,
            ..Default::default()
        };
        // NOTIFYICONDATAW is packed(1) on 32-bit x86: assign the field, never borrow it.
        let mut tip = [0u16; 128];
        fill_tip(&mut tip, &self.tip);
        nid.szTip = tip;
        nid
    }

    /// Adds the icon with `tip` (or just updates the tooltip if it is shown).
    pub fn show(&mut self, tip: &str) -> SysResult<()> {
        if self.added {
            self.set_tip(tip);
            return Ok(());
        }
        self.tip = tip.to_string();
        self.load_icon();
        let mut nid = self.data(NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP);
        // SAFETY: fully initialised, correctly sized NOTIFYICONDATAW.
        let ok = unsafe { Shell_NotifyIconW(NIM_ADD, &nid).as_bool() };
        if !ok {
            return Err(SysError::msg(
                "the notification area is not available (Shell_NotifyIcon failed)",
            ));
        }
        nid.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        // SAFETY: as above; NIM_SETVERSION reads cbSize, hWnd, uID and uVersion.
        let versioned = unsafe { Shell_NotifyIconW(NIM_SETVERSION, &nid).as_bool() };
        self.added = true;
        if !versioned {
            return Err(SysError::msg(
                "the notification area refused NOTIFYICON_VERSION_4",
            ));
        }
        Ok(())
    }

    /// Removes the icon (no-op when it is not shown). Returns `false` when the
    /// shell did not confirm the removal.
    pub fn hide(&mut self) -> bool {
        if !self.added {
            return true;
        }
        let nid = self.data(NOTIFY_ICON_DATA_FLAGS(0));
        // SAFETY: NIM_DELETE reads cbSize, hWnd and uID.
        let removed = unsafe { Shell_NotifyIconW(NIM_DELETE, &nid).as_bool() };
        self.added = false;
        removed
    }

    /// New tooltip text; sent to the shell only while the icon is shown.
    pub fn set_tip(&mut self, tip: &str) {
        if self.tip == tip {
            return;
        }
        self.tip = tip.to_string();
        if self.added {
            let nid = self.data(NIF_TIP | NIF_SHOWTIP);
            // SAFETY: fully initialised, correctly sized NOTIFYICONDATAW.
            unsafe {
                let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
            }
        }
    }

    /// "TaskbarCreated": Explorer restarted (the old icon is gone) or rebuilt the
    /// notification area (DPI change; the icon may still be there). Adds the icon
    /// again, at the current taskbar DPI, if it was shown; returns whether it was.
    pub fn recreate(&mut self) -> SysResult<bool> {
        if !self.added {
            return Ok(false);
        }
        let nid = self.data(NOTIFY_ICON_DATA_FLAGS(0));
        // SAFETY: NIM_DELETE reads cbSize, hWnd and uID; an icon that is already
        // gone fails cleanly.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
        self.added = false;
        self.free_icon();
        let tip = self.tip.clone();
        self.show(&tip).map(|_| true)
    }

    /// Loads the icon again if the taskbar's small icon size changed (DPI).
    pub fn refresh_icon(&mut self) {
        if !self.added || !self.load_icon() {
            return;
        }
        let nid = self.data(NIF_ICON);
        // SAFETY: fully initialised, correctly sized NOTIFYICONDATAW.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        let _ = self.hide();
        self.free_icon();
    }
}

/// One entry of [`popup_menu`]; `id` 0 is a separator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuEntry {
    pub id: u32,
    pub label: String,
    pub enabled: bool,
    /// Drawn bold (the double-click action).
    pub default: bool,
    /// The item's icon (Faz 49), drawn in the check column.
    pub icon: Option<MenuIcon>,
}

/// A square icon for [`MenuEntry`]: `size` × `size` premultiplied BGRA pixels,
/// top row first.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuIcon {
    pub size: u32,
    pub bgra: Vec<u8>,
}

/// A 32-bpp top-down DIB section holding `icon`'s pixels (menus draw its alpha).
fn icon_bitmap(icon: &MenuIcon) -> Option<HBITMAP> {
    let n = (icon.size * icon.size * 4) as usize;
    if icon.size == 0 || icon.bgra.len() < n {
        return None;
    }
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: icon.size as i32,
            // Negative: top-down rows.
            biHeight: -(icon.size as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
    // SAFETY: valid BITMAPINFO for a 32-bpp top-down DIB; `bits` receives the
    // section's memory, owned by the bitmap until it is deleted.
    let bmp = unsafe {
        CreateDIBSection(
            HDC::default(),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits,
            HANDLE::default(),
            0,
        )
        .ok()?
    };
    if bits.is_null() {
        // SAFETY: the bitmap was created above and is not selected anywhere.
        unsafe {
            let _ = DeleteObject(bmp);
        }
        return None;
    }
    // SAFETY: the section holds `n` bytes (size × size × 4, stride = size × 4) and
    // `icon.bgra` at least `n`; both are B, G, R, A per pixel.
    unsafe {
        std::ptr::copy_nonoverlapping(icon.bgra.as_ptr(), bits as *mut u8, n);
    }
    Some(bmp)
}

/// Shows a native popup menu at `x`, `y` (screen pixels) and returns the chosen
/// id. Follows the documented notification icon pattern: the owner becomes the
/// foreground window first (or the menu would not close when the user clicks
/// elsewhere) and a `WM_NULL` is posted afterwards. Runs a modal loop: call it
/// from [`super::window::defer`].
pub fn popup_menu(owner: WindowId, x: i32, y: i32, items: &[MenuEntry]) -> Option<u32> {
    let hwnd = owner.hwnd();
    // SAFETY: the menu is created, filled, tracked and destroyed here; label
    // buffers outlive the AppendMenuW calls that copy them.
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        // The items' icons: the menu refers to them, so they go after it.
        let mut bitmaps = Vec::new();
        for it in items {
            if it.id == 0 {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                continue;
            }
            let label = wide(&it.label);
            let flags = if it.enabled {
                MF_STRING
            } else {
                MF_STRING | MF_GRAYED
            };
            let _ = AppendMenuW(menu, flags, it.id as usize, PCWSTR(label.as_ptr()));
            if it.default {
                let _ = SetMenuDefaultItem(menu, it.id, 0);
            }
            if let Some(bmp) = it.icon.as_ref().and_then(icon_bitmap) {
                let info = MENUITEMINFOW {
                    cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                    fMask: MIIM_BITMAP,
                    hbmpItem: bmp,
                    ..Default::default()
                };
                let _ = SetMenuItemInfoW(menu, it.id, false, &info);
                bitmaps.push(bmp);
            }
        }
        let _ = SetForegroundWindow(hwnd);
        let align = if GetSystemMetrics(SM_MENUDROPALIGNMENT) != 0 {
            TPM_RIGHTALIGN
        } else {
            TPM_LEFTALIGN
        };
        let flags = TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY | align;
        let chosen = TrackPopupMenuEx(menu, flags.0, x, y, hwnd, None).0;
        let _ = PostMessageW(hwnd, WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        for bmp in bitmaps {
            let _ = DeleteObject(bmp);
        }
        u32::try_from(chosen).ok().filter(|&id| id != 0)
    }
}

/// Hides `win` to the tray: its visible owned windows (dialogs) first, then the
/// window itself, which also takes its taskbar button away.
pub fn hide_window(win: WindowId) {
    let hwnd = win.hwnd();
    // SAFETY: plain visibility changes of our own windows.
    unsafe {
        let _ = ShowOwnedPopups(hwnd, false);
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

/// Whether `win` takes input: `false` while a modal dialog (file dialog, message
/// box) runs over it.
pub fn is_enabled(win: WindowId) -> bool {
    // SAFETY: no preconditions.
    unsafe { IsWindowEnabled(win.hwnd()).as_bool() }
}

/// Shows `win` again (restored if it was minimized), the owned windows hidden
/// with it, and brings it to the foreground.
pub fn show_window(win: WindowId) {
    let hwnd = win.hwnd();
    // SAFETY: plain visibility / activation changes of our own windows.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else if !IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        let _ = ShowOwnedPopups(hwnd, true);
        let _ = SetForegroundWindow(hwnd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tip_is_cut_at_the_buffer_limit_without_splitting_pairs() {
        let mut buf = [0xFFFFu16; 128];
        fill_tip(&mut buf, "Lorem");
        assert_eq!(&buf[..6], &[76, 111, 114, 101, 109, 0]);
        // 126 ASCII units + one surrogate pair would need 128: the pair is dropped.
        let long = format!("{}\u{1F3B5}", "a".repeat(126));
        fill_tip(&mut buf, &long);
        assert_eq!(buf.iter().position(|&u| u == 0), Some(126));
        let exact = "b".repeat(TIP_MAX);
        fill_tip(&mut buf, &exact);
        assert_eq!(buf[TIP_MAX], 0);
        assert_eq!(buf[TIP_MAX - 1], u16::from(b'b'));
    }

    #[test]
    fn event_codes() {
        assert_eq!(SELECT_EVENT, 0x400);
        assert_eq!(KEY_SELECT_EVENT, 0x401);
        assert_eq!(CONTEXT_MENU_EVENT, 0x7B);
        assert_eq!(DOUBLE_CLICK_EVENT, 0x203);
    }
}

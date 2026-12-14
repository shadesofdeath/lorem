//! Native `EDIT` control wrapper — the only native control used for text input.
//!
//! The control is created borderless; the owner paints the 1 px frame (control
//! border, accent when focused) around it with Direct2D.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, DeleteObject, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET,
    DEFAULT_PITCH, FW_NORMAL, HFONT, HGDIOBJ, OUT_DEFAULT_PRECIS,
};
use windows::Win32::UI::Controls::SetWindowTheme;
use windows::Win32::UI::WindowsAndMessaging::*;

use super::fonts::{self, FontRole};
use super::window::{subclass_edit, WindowId};
use super::{from_wide, wide, SysResult};
use crate::geom::Rect;

const EM_SETSEL: u32 = 0x00B1;
const EM_SCROLLCARET: u32 = 0x00B7;
const EM_SETMARGINS: u32 = 0x00D3;
const EM_SETREADONLY: u32 = 0x00CF;
const EM_SETCUEBANNER: u32 = 0x1501;
const EM_LIMITTEXT: u32 = 0x00C5;
const EC_LEFTMARGIN: usize = 1;
const EC_RIGHTMARGIN: usize = 2;

pub struct Edit {
    hwnd: HWND,
    font: HFONT,
    /// The size asked for (before the interface font size, Faz 42).
    font_px: i32,
    /// `sys::fonts::generation()` the font was made for.
    font_gen: u64,
    /// Whose family the text has (format strings: `Mono`).
    role: FontRole,
}

impl Edit {
    /// Creates a child EDIT in `parent` at `r` (client pixels). `id` is reported in
    /// `Event::Command { id, .. }` notifications (EN_CHANGE = 0x0300 etc.).
    pub fn create(
        parent: WindowId,
        id: u16,
        r: Rect,
        multiline: bool,
        font_px: i32,
    ) -> SysResult<Edit> {
        let mut style =
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(0x0080 /* ES_AUTOHSCROLL */);
        if multiline {
            style |= WINDOW_STYLE(0x0004 | 0x1000 | 0x0040) // ES_MULTILINE | ES_WANTRETURN | ES_AUTOVSCROLL
                | WS_VSCROLL;
            style &= !WINDOW_STYLE(0x0080);
        }
        // SAFETY: standard child-window creation; the class is the system EDIT class.
        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("EDIT"),
                PCWSTR::null(),
                style,
                r.x,
                r.y,
                r.w,
                r.h,
                parent.hwnd(),
                HMENU(id as usize as *mut core::ffi::c_void),
                None,
                None,
            )?
        };
        subclass_edit(hwnd);
        let mut e = Edit {
            hwnd,
            font: HFONT::default(),
            font_px: 0,
            font_gen: fonts::generation(),
            role: FontRole::Ui,
        };
        e.set_font_px(font_px);
        e.set_margins(4, 4);
        Ok(e)
    }

    pub fn id(&self) -> WindowId {
        WindowId::from_hwnd(self.hwnd)
    }

    /// The text's size: `px` for the interface font at 100 %, in the family
    /// and at the size chosen in Preferences › Colors and Fonts (Faz 42).
    pub fn set_font_px(&mut self, px: i32) {
        let gen = fonts::generation();
        if px == self.font_px && gen == self.font_gen {
            return;
        }
        let family = wide(&fonts::family(self.role));
        let size = fonts::ui_px(px);
        // SAFETY: we own both the old and the new font handle; `family` is a
        // NUL-terminated UTF-16 string that outlives the call.
        unsafe {
            let f = CreateFontW(
                -size,
                0,
                0,
                0,
                FW_NORMAL.0 as i32,
                0,
                0,
                0,
                DEFAULT_CHARSET.0 as u32,
                OUT_DEFAULT_PRECIS.0 as u32,
                CLIP_DEFAULT_PRECIS.0 as u32,
                CLEARTYPE_QUALITY.0 as u32,
                DEFAULT_PITCH.0 as u32,
                PCWSTR(family.as_ptr()),
            );
            SendMessageW(self.hwnd, WM_SETFONT, WPARAM(f.0 as usize), LPARAM(1));
            if !self.font.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.font.0));
            }
            self.font = f;
        }
        self.font_px = px;
        self.font_gen = gen;
    }

    /// Text in the family of `role` (Faz 42: format strings in the
    /// format-string font).
    pub fn set_font_role(&mut self, role: FontRole) {
        if role != self.role {
            self.role = role;
            // Made again at the same size.
            self.font_gen = u64::MAX;
            let px = self.font_px;
            self.set_font_px(px);
        }
    }

    pub fn set_rect(&self, r: Rect) {
        // SAFETY: no preconditions.
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                HWND::default(),
                r.x,
                r.y,
                r.w.max(1),
                r.h.max(1),
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    pub fn rect(&self) -> Rect {
        let mut rc = RECT::default();
        // SAFETY: valid RECT pointers; parent may be null for detached controls.
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut rc);
            let parent = GetParent(self.hwnd).unwrap_or_default();
            let mut pts = [
                windows::Win32::Foundation::POINT {
                    x: rc.left,
                    y: rc.top,
                },
                windows::Win32::Foundation::POINT {
                    x: rc.right,
                    y: rc.bottom,
                },
            ];
            windows::Win32::Graphics::Gdi::MapWindowPoints(HWND::default(), parent, &mut pts);
            Rect::new(pts[0].x, pts[0].y, pts[1].x - pts[0].x, pts[1].y - pts[0].y)
        }
    }

    pub fn text(&self) -> String {
        // SAFETY: buffer sized from GetWindowTextLengthW + 1.
        unsafe {
            let len = GetWindowTextLengthW(self.hwnd).max(0) as usize;
            let mut buf = vec![0u16; len + 1];
            let n = GetWindowTextW(self.hwnd, &mut buf);
            buf.truncate(n.max(0) as usize);
            from_wide(&buf)
        }
    }

    pub fn set_text(&self, s: &str) {
        let t = wide(s);
        // SAFETY: NUL-terminated buffer.
        unsafe {
            let _ = SetWindowTextW(self.hwnd, PCWSTR(t.as_ptr()));
        }
    }

    pub fn focus(&self) {
        // SAFETY: no preconditions.
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(self.hwnd);
        }
    }

    pub fn has_focus(&self) -> bool {
        // SAFETY: no preconditions.
        unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() == self.hwnd }
    }

    pub fn select_all(&self) {
        // SAFETY: EM_SETSEL with plain integers.
        unsafe {
            SendMessageW(self.hwnd, EM_SETSEL, WPARAM(0), LPARAM(-1));
        }
    }

    /// Selects UTF-16 positions `start..end` (`end` −1: to the end of the text);
    /// `start == end` just places the caret.
    pub fn set_selection(&self, start: i32, end: i32) {
        // SAFETY: EM_SETSEL with plain integers (sign-extended like the C API).
        unsafe {
            SendMessageW(
                self.hwnd,
                EM_SETSEL,
                WPARAM(start as isize as usize),
                LPARAM(end as isize),
            );
        }
    }

    /// Scrolls the caret into view.
    pub fn scroll_caret(&self) {
        // SAFETY: EM_SCROLLCARET takes no arguments.
        unsafe {
            SendMessageW(self.hwnd, EM_SCROLLCARET, WPARAM(0), LPARAM(0));
        }
    }

    pub fn set_margins(&self, left: i32, right: i32) {
        let v = ((right as u32 & 0xFFFF) << 16) | (left as u32 & 0xFFFF);
        // SAFETY: EM_SETMARGINS with plain integers.
        unsafe {
            SendMessageW(
                self.hwnd,
                EM_SETMARGINS,
                WPARAM(EC_LEFTMARGIN | EC_RIGHTMARGIN),
                LPARAM(v as isize),
            );
        }
    }

    pub fn set_readonly(&self, ro: bool) {
        // SAFETY: EM_SETREADONLY with a plain flag.
        unsafe {
            SendMessageW(self.hwnd, EM_SETREADONLY, WPARAM(ro as usize), LPARAM(0));
        }
    }

    pub fn set_limit(&self, chars: usize) {
        // SAFETY: EM_LIMITTEXT with a plain integer.
        unsafe {
            SendMessageW(self.hwnd, EM_LIMITTEXT, WPARAM(chars), LPARAM(0));
        }
    }

    /// Grey placeholder text shown while empty.
    pub fn set_cue(&self, s: &str) {
        let t = wide(s);
        // SAFETY: the control copies the string during the call.
        unsafe {
            SendMessageW(
                self.hwnd,
                EM_SETCUEBANNER,
                WPARAM(1),
                LPARAM(t.as_ptr() as isize),
            );
        }
    }

    pub fn show(&self, visible: bool) {
        // SAFETY: no preconditions.
        unsafe {
            let _ = ShowWindow(self.hwnd, if visible { SW_SHOWNA } else { SW_HIDE });
        }
    }

    /// Dark scrollbars / context menu for the control.
    pub fn set_dark(&self, dark: bool) {
        let theme = if dark { w!("DarkMode_CFD") } else { w!("CFD") };
        let ms = if dark {
            w!("DarkMode_Explorer")
        } else {
            w!("Explorer")
        };
        // SAFETY: static theme names.
        unsafe {
            let _ = SetWindowTheme(self.hwnd, theme, PCWSTR::null());
            let style = GetWindowLongW(self.hwnd, GWL_STYLE) as u32;
            if style & 0x0004 != 0 {
                let _ = SetWindowTheme(self.hwnd, ms, PCWSTR::null());
            }
            let _ = InvalidateRect(self.hwnd);
        }
    }
}

#[allow(non_snake_case)]
unsafe fn InvalidateRect(h: HWND) -> bool {
    windows::Win32::Graphics::Gdi::InvalidateRect(h, None, true).as_bool()
}

impl Drop for Edit {
    fn drop(&mut self) {
        // SAFETY: we own the window and the font.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            if !self.font.is_invalid() {
                let _ = DeleteObject(HGDIOBJ(self.font.0));
            }
        }
    }
}

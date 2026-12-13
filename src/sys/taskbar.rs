//! The window's taskbar button (§16): thumbnail toolbar buttons and the progress
//! bar through `ITaskbarList3`, and icons for those buttons made from pixels.
//!
//! What to show is decided by `app::shell_media`; this module only forwards it.
//! Buttons can only be added once the taskbar announced the button
//! (`Event::TaskbarButtonCreated`).

use windows::core::w;
use windows::Win32::Foundation::{BOOL, HANDLE};
use windows::Win32::Graphics::Gdi::{
    CreateBitmap, CreateDIBSection, DeleteObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
    DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
use windows::Win32::UI::Shell::{
    ITaskbarList3, TaskbarList, TBPFLAG, TBPF_NOPROGRESS, TBPF_NORMAL, TBPF_PAUSED, THBF_DISABLED,
    THBF_ENABLED, THB_FLAGS, THB_ICON, THB_TOOLTIP, THUMBBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ChangeWindowMessageFilterEx, CreateIconIndirect, DestroyIcon, RegisterWindowMessageW, HICON,
    ICONINFO, MSGFLT_ALLOW, SM_CXSMICON, WM_COMMAND,
};

use super::window::WindowId;
use super::{SysError, SysResult};

/// Progress bar state of the taskbar button.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ProgressState {
    /// No bar.
    None,
    Normal,
    /// The bar keeps its value in the paused colour.
    Paused,
}

/// One thumbnail toolbar button. Clicks arrive as `Event::ThumbButton(id)`.
#[derive(Copy, Clone)]
pub struct ThumbButton<'a> {
    pub id: u32,
    pub icon: &'a Icon,
    pub tip: &'a str,
    pub enabled: bool,
}

/// `ITaskbarList3` bound to one window.
pub struct Taskbar {
    list: ITaskbarList3,
    win: WindowId,
}

impl Taskbar {
    pub fn new(win: WindowId) -> SysResult<Taskbar> {
        // SAFETY: plain COM object creation on a thread with COM initialised (the UI
        // thread runs OLE); HrInit has no preconditions beyond that.
        let list: ITaskbarList3 = unsafe {
            let list: ITaskbarList3 = CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)?;
            list.HrInit()?;
            list
        };
        // An elevated process only hears from Explorer if it lets these through.
        // SAFETY: static NUL-terminated message name; the filter calls only read
        // their arguments and fail harmlessly for a non-elevated process.
        unsafe {
            let created = RegisterWindowMessageW(w!("TaskbarButtonCreated"));
            if created != 0 {
                let _ = ChangeWindowMessageFilterEx(win.hwnd(), created, MSGFLT_ALLOW, None);
            }
            let _ = ChangeWindowMessageFilterEx(win.hwnd(), WM_COMMAND, MSGFLT_ALLOW, None);
        }
        Ok(Taskbar { list, win })
    }

    /// Adds the thumbnail toolbar (allowed once per taskbar button). The icons
    /// must stay alive while the toolbar shows them.
    pub fn add_buttons(&self, buttons: &[ThumbButton]) -> SysResult<()> {
        let b = thumb_buttons(buttons);
        // SAFETY: the window is alive and the slice outlives the call; the icon
        // handles it names are valid (borrowed `Icon`s).
        unsafe { self.list.ThumbBarAddButtons(self.win.hwnd(), &b)? };
        Ok(())
    }

    /// Changes icons, tooltips and enabled states of buttons added before.
    pub fn update_buttons(&self, buttons: &[ThumbButton]) -> SysResult<()> {
        let b = thumb_buttons(buttons);
        // SAFETY: as in `add_buttons`.
        unsafe { self.list.ThumbBarUpdateButtons(self.win.hwnd(), &b)? };
        Ok(())
    }

    pub fn set_progress_state(&self, state: ProgressState) -> SysResult<()> {
        let flag: TBPFLAG = match state {
            ProgressState::None => TBPF_NOPROGRESS,
            ProgressState::Normal => TBPF_NORMAL,
            ProgressState::Paused => TBPF_PAUSED,
        };
        // SAFETY: the window is alive; the call only reads its arguments.
        unsafe { self.list.SetProgressState(self.win.hwnd(), flag)? };
        Ok(())
    }

    pub fn set_progress_value(&self, done: u64, total: u64) -> SysResult<()> {
        // SAFETY: the window is alive; the call only reads its arguments.
        unsafe {
            self.list
                .SetProgressValue(self.win.hwnd(), done.min(total), total.max(1))?
        };
        Ok(())
    }
}

fn thumb_buttons(buttons: &[ThumbButton]) -> Vec<THUMBBUTTON> {
    buttons
        .iter()
        .map(|b| {
            let mut tip = [0u16; 260];
            for (d, s) in tip.iter_mut().zip(b.tip.encode_utf16().take(259)) {
                *d = s;
            }
            THUMBBUTTON {
                dwMask: THB_ICON | THB_TOOLTIP | THB_FLAGS,
                iId: b.id,
                iBitmap: 0,
                hIcon: b.icon.0,
                szTip: tip,
                dwFlags: if b.enabled {
                    THBF_ENABLED
                } else {
                    THBF_DISABLED
                },
            }
        })
        .collect()
}

/// Small icon size (`SM_CXSMICON`) for `dpi`: 16 px at 96 DPI.
pub fn small_icon_size(dpi: u32) -> u32 {
    // SAFETY: no preconditions.
    let s = unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi) };
    if s > 0 {
        s as u32
    } else {
        (16 * dpi.max(96) + 48) / 96
    }
}

/// An icon handle, destroyed on drop.
pub struct Icon(HICON);

impl Icon {
    /// A `size`×`size` icon from straight (not premultiplied) alpha `0xAARRGGBB`
    /// pixels, row-major from the top — what 32-bpp icons store.
    pub fn from_argb(size: u32, pixels: &[u32]) -> SysResult<Icon> {
        let n = (size as usize) * (size as usize);
        if size == 0 || pixels.len() < n {
            return Err(SysError::msg("icon pixel buffer too small"));
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: size as i32,
                // Negative: top-down rows.
                biHeight: -(size as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        // SAFETY: valid BITMAPINFO for a 32-bpp top-down DIB; `bits` receives the
        // section's memory, owned by the bitmap until it is deleted below.
        let color = unsafe {
            CreateDIBSection(
                HDC::default(),
                &bmi,
                DIB_RGB_COLORS,
                &mut bits,
                HANDLE::default(),
                0,
            )?
        };
        let color = Bitmap(color);
        if bits.is_null() {
            return Err(SysError::msg("icon bitmap has no pixels"));
        }
        // SAFETY: the section holds `n` 32-bit pixels (size × size, stride = size × 4);
        // `pixels` holds at least `n`. 0xAARRGGBB in memory is B, G, R, A — the DIB's
        // byte order.
        unsafe {
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u32, n);
        }
        // The AND mask is unused by 32-bpp icons with alpha but must exist; rows of a
        // monochrome bitmap are WORD aligned.
        let stride = (size as usize).div_ceil(16) * 2;
        let mask_bits = vec![0u8; stride * size as usize];
        // SAFETY: `mask_bits` covers every row of the 1-bpp bitmap and outlives the call.
        let mask = Bitmap(unsafe {
            CreateBitmap(
                size as i32,
                size as i32,
                1,
                1,
                Some(mask_bits.as_ptr() as *const core::ffi::c_void),
            )
        });
        if mask.0.is_invalid() {
            return Err(SysError::msg("icon mask creation failed"));
        }
        let info = ICONINFO {
            fIcon: BOOL::from(true),
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask.0,
            hbmColor: color.0,
        };
        // SAFETY: both bitmaps are valid; the icon copies them (they are deleted when
        // `color` and `mask` go out of scope).
        let icon = unsafe { CreateIconIndirect(&info)? };
        Ok(Icon(icon))
    }
}

impl Drop for Icon {
    fn drop(&mut self) {
        // SAFETY: the handle was created by CreateIconIndirect and is destroyed once.
        unsafe {
            let _ = DestroyIcon(self.0);
        }
    }
}

/// A GDI bitmap deleted on drop.
struct Bitmap(HBITMAP);

impl Drop for Bitmap {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: the bitmap is owned here and no longer selected anywhere.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0 .0));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_icons_follow_the_dpi() {
        assert_eq!(small_icon_size(96), 16);
        assert!(small_icon_size(192) >= 32);
    }

    #[test]
    fn icons_need_enough_pixels() {
        assert!(Icon::from_argb(16, &[0; 10]).is_err());
        assert!(Icon::from_argb(0, &[]).is_err());
        // A real (off-screen) icon handle; nothing is shown.
        let px = vec![0xFFC2_C3C7u32; 16 * 16];
        assert!(Icon::from_argb(16, &px).is_ok());
    }
}

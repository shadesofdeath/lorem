//! HKCU registry helpers (theme detection, file associations).

use windows::core::PCWSTR;
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Graphics::Gdi::{GetSysColor, COLOR_HIGHLIGHT};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
    RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};

use super::{from_wide, wide};
use crate::geom::Color;

/// Reads a DWORD from HKCU.
pub fn read_dword(subkey: &str, value: &str) -> Option<u32> {
    let k = wide(subkey);
    let v = wide(value);
    let mut data = 0u32;
    let mut size = 4u32;
    // SAFETY: buffers are valid and sized; RegGetValueW does not retain them.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            PCWSTR(v.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut data as *mut u32 as *mut core::ffi::c_void),
            Some(&mut size),
        )
    };
    if r == ERROR_SUCCESS {
        Some(data)
    } else {
        None
    }
}

/// Reads a string from HKCU.
pub fn read_string(subkey: &str, value: &str) -> Option<String> {
    let k = wide(subkey);
    let v = wide(value);
    let mut size = 0u32;
    // SAFETY: first call queries the size only.
    unsafe {
        let r = RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            PCWSTR(if value.is_empty() {
                std::ptr::null()
            } else {
                v.as_ptr()
            }),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        );
        if r != ERROR_SUCCESS || size == 0 {
            return None;
        }
        let mut buf = vec![0u16; (size as usize / 2) + 1];
        let mut size2 = (buf.len() * 2) as u32;
        let r = RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            PCWSTR(if value.is_empty() {
                std::ptr::null()
            } else {
                v.as_ptr()
            }),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut core::ffi::c_void),
            Some(&mut size2),
        );
        if r != ERROR_SUCCESS {
            return None;
        }
        Some(from_wide(&buf))
    }
}

fn open_or_create(subkey: &str) -> Option<HKEY> {
    let k = wide(subkey);
    let mut key = HKEY::default();
    // SAFETY: valid out-pointer; the key is closed by the caller.
    let r = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            0,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE | KEY_READ,
            None,
            &mut key,
            None,
        )
    };
    if r == ERROR_SUCCESS {
        Some(key)
    } else {
        None
    }
}

/// Writes a string value (empty `value` = default value) under HKCU, creating keys.
pub fn write_string(subkey: &str, value: &str, data: &str) -> bool {
    let Some(key) = open_or_create(subkey) else {
        return false;
    };
    let v = wide(value);
    let d = wide(data);
    let bytes: Vec<u8> = d.iter().flat_map(|c| c.to_le_bytes()).collect();
    // SAFETY: key is open; data buffer valid for the call.
    unsafe {
        let r = RegSetValueExW(
            key,
            PCWSTR(if value.is_empty() {
                std::ptr::null()
            } else {
                v.as_ptr()
            }),
            0,
            REG_SZ,
            Some(&bytes),
        );
        let _ = RegCloseKey(key);
        r == ERROR_SUCCESS
    }
}

pub fn write_dword(subkey: &str, value: &str, data: u32) -> bool {
    let Some(key) = open_or_create(subkey) else {
        return false;
    };
    let v = wide(value);
    // SAFETY: key is open; data buffer valid for the call.
    unsafe {
        let r = RegSetValueExW(
            key,
            PCWSTR(v.as_ptr()),
            0,
            REG_DWORD,
            Some(&data.to_le_bytes()),
        );
        let _ = RegCloseKey(key);
        r == ERROR_SUCCESS
    }
}

/// Deletes a key tree under HKCU.
pub fn delete_tree(subkey: &str) -> bool {
    let k = wide(subkey);
    // SAFETY: plain registry call with a NUL-terminated path.
    unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr())) == ERROR_SUCCESS }
}

/// True if the HKCU key exists.
pub fn key_exists(subkey: &str) -> bool {
    let k = wide(subkey);
    let mut key = HKEY::default();
    // SAFETY: valid out-pointer; closed immediately.
    unsafe {
        let r = RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), 0, KEY_READ, &mut key);
        if r == ERROR_SUCCESS {
            let _ = RegCloseKey(key);
            true
        } else {
            false
        }
    }
}

/// `AppsUseLightTheme` — true when apps should use the light theme (default true).
pub fn apps_use_light_theme() -> bool {
    read_dword(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
        "AppsUseLightTheme",
    )
    .map(|v| v != 0)
    .unwrap_or(true)
}

/// `SystemUsesLightTheme` (taskbar / tray) — true when light.
pub fn system_uses_light_theme() -> bool {
    read_dword(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize",
        "SystemUsesLightTheme",
    )
    .map(|v| v != 0)
    .unwrap_or(false)
}

/// `GetSysColor(COLOR_HIGHLIGHT)`.
pub fn highlight_color() -> Color {
    // SAFETY: no preconditions.
    let c = unsafe { GetSysColor(COLOR_HIGHLIGHT) };
    Color::rgb(
        (c & 0xFF) as u8,
        ((c >> 8) & 0xFF) as u8,
        ((c >> 16) & 0xFF) as u8,
    )
}

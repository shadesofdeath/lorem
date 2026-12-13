//! HKCU registry helpers (theme detection, file associations).
//!
//! File associations (`app::filetypes`) go through the [`Registry`] trait: [`Hkcu`]
//! is the real per-user registry; tests use an in-memory implementation and never
//! touch it.

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS, WIN32_ERROR,
};
use windows::Win32::Graphics::Gdi::{GetSysColor, COLOR_HIGHLIGHT};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegDeleteKeyW, RegDeleteTreeW, RegGetValueW,
    RegOpenKeyExW, RegQueryInfoKeyW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE,
    REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ, REG_VALUE_TYPE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};

use super::{from_wide, wide, SysError, SysResult};
use crate::geom::Color;

/// Registry access used by the file associations. Key paths are relative to
/// HKCU and `\`-separated; an empty value name is the key's default value. Like
/// the real registry, implementations treat names case-insensitively and create
/// missing keys (with their parents) when a value is written.
pub trait Registry {
    /// Writes a `REG_SZ` value.
    fn set_string(&mut self, key: &str, name: &str, data: &str) -> SysResult<()>;
    /// Writes a `REG_DWORD` value.
    fn set_dword(&mut self, key: &str, name: &str, data: u32) -> SysResult<()>;
    /// A `REG_SZ` value; `None` if the key or value is missing or of another type.
    fn get_string(&self, key: &str, name: &str) -> Option<String>;
    /// A `REG_DWORD` value; `None` if the key or value is missing or of another type.
    fn get_dword(&self, key: &str, name: &str) -> Option<u32>;
    /// Deletes one value; a missing key or value is not an error.
    fn delete_value(&mut self, key: &str, name: &str) -> SysResult<()>;
    /// Deletes a key with all its values and subkeys; a missing key is not an error.
    fn delete_tree(&mut self, key: &str) -> SysResult<()>;
    /// Deletes a key that has neither values nor subkeys; otherwise, or when the
    /// key is missing, nothing happens.
    fn delete_key_if_empty(&mut self, key: &str) -> SysResult<()>;
    /// True if the key exists.
    fn key_exists(&self, key: &str) -> bool;
}

/// The real registry of the current user (`HKEY_CURRENT_USER`).
#[derive(Copy, Clone, Debug, Default)]
pub struct Hkcu;

impl Registry for Hkcu {
    fn set_string(&mut self, key: &str, name: &str, data: &str) -> SysResult<()> {
        let bytes: Vec<u8> = wide(data).iter().flat_map(|c| c.to_le_bytes()).collect();
        set_value(key, name, REG_SZ, &bytes)
    }

    fn set_dword(&mut self, key: &str, name: &str, data: u32) -> SysResult<()> {
        set_value(key, name, REG_DWORD, &data.to_le_bytes())
    }

    fn get_string(&self, key: &str, name: &str) -> Option<String> {
        read_string(key, name)
    }

    fn get_dword(&self, key: &str, name: &str) -> Option<u32> {
        read_dword(key, name)
    }

    fn delete_value(&mut self, key: &str, name: &str) -> SysResult<()> {
        delete_value(key, name)
    }

    fn delete_tree(&mut self, key: &str) -> SysResult<()> {
        remove_tree(key)
    }

    fn delete_key_if_empty(&mut self, key: &str) -> SysResult<()> {
        delete_key_if_empty(key)
    }

    fn key_exists(&self, key: &str) -> bool {
        key_exists(key)
    }
}

/// Tells the shell that file associations changed
/// (`SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST)`): Explorer refreshes icons,
/// "Open with" lists and context menus.
pub fn notify_assoc_changed() {
    // SAFETY: SHCNE_ASSOCCHANGED takes no items; both item pointers must be NULL.
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

/// `Ok` for `ERROR_SUCCESS`, else an error naming the key.
fn check(r: WIN32_ERROR, key: &str) -> SysResult<()> {
    if r == ERROR_SUCCESS {
        return Ok(());
    }
    let hr = r.to_hresult();
    Err(SysError::new(
        hr.0,
        format!("HKCU\\{key}: {}", hr.message().trim()),
    ))
}

/// A missing key or value (as reported by the delete functions).
fn not_found(r: WIN32_ERROR) -> bool {
    r == ERROR_FILE_NOT_FOUND || r == ERROR_PATH_NOT_FOUND
}

/// Refuses an empty key path before a delete: the Win32 delete functions would
/// take it as HKCU itself (`RegDeleteTreeW` would empty the whole hive).
fn not_root(key: &str) -> SysResult<()> {
    if key.trim_matches('\\').is_empty() {
        Err(SysError::msg("refusing to delete from the root of HKCU"))
    } else {
        Ok(())
    }
}

/// Value name argument: NULL for the default value.
fn value_name(name: &str, wide_name: &[u16]) -> PCWSTR {
    if name.is_empty() {
        PCWSTR::null()
    } else {
        PCWSTR(wide_name.as_ptr())
    }
}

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

/// Opens a key under HKCU for reading and writing, creating it and its parents.
fn open_or_create(subkey: &str) -> SysResult<HKEY> {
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
    check(r, subkey).map(|()| key)
}

/// Writes a value (empty `value` = default value) under HKCU, creating keys.
fn set_value(subkey: &str, value: &str, kind: REG_VALUE_TYPE, data: &[u8]) -> SysResult<()> {
    let key = open_or_create(subkey)?;
    let v = wide(value);
    // SAFETY: `key` is open; the name and data buffers are valid for the call, and
    // the key is closed exactly once.
    let r = unsafe {
        let r = RegSetValueExW(key, value_name(value, &v), 0, kind, Some(data));
        let _ = RegCloseKey(key);
        r
    };
    check(r, subkey)
}

/// Writes a string value (empty `value` = default value) under HKCU, creating keys.
pub fn write_string(subkey: &str, value: &str, data: &str) -> bool {
    Hkcu.set_string(subkey, value, data).is_ok()
}

pub fn write_dword(subkey: &str, value: &str, data: u32) -> bool {
    Hkcu.set_dword(subkey, value, data).is_ok()
}

/// Deletes a key tree under HKCU (false if it did not exist or could not go).
pub fn delete_tree(subkey: &str) -> bool {
    key_exists(subkey) && remove_tree(subkey).is_ok()
}

/// Deletes a key with its values and subkeys; a missing key is fine.
fn remove_tree(subkey: &str) -> SysResult<()> {
    not_root(subkey)?;
    let k = wide(subkey);
    // SAFETY: plain registry call with a NUL-terminated path; with a subkey name,
    // RegDeleteTreeW removes the key itself too.
    let r = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr())) };
    if not_found(r) {
        Ok(())
    } else {
        check(r, subkey)
    }
}

/// Deletes one value (empty `value` = default value); a missing key or value is fine.
pub fn delete_value(subkey: &str, value: &str) -> SysResult<()> {
    not_root(subkey)?;
    let k = wide(subkey);
    let v = wide(value);
    // SAFETY: NUL-terminated key path and value name, valid for the call.
    let r =
        unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), value_name(value, &v)) };
    if not_found(r) {
        Ok(())
    } else {
        check(r, subkey)
    }
}

/// Deletes a key under HKCU if it has neither values nor subkeys.
pub fn delete_key_if_empty(subkey: &str) -> SysResult<()> {
    not_root(subkey)?;
    let k = wide(subkey);
    let mut key = HKEY::default();
    // SAFETY: valid path and out-pointer; the key is closed below.
    let r = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), 0, KEY_READ, &mut key) };
    if not_found(r) {
        return Ok(());
    }
    check(r, subkey)?;
    let mut subkeys = 0u32;
    let mut values = 0u32;
    // SAFETY: `key` is open; the two counts are valid out-pointers and every other
    // output is skipped. The key is closed exactly once.
    let r = unsafe {
        let r = RegQueryInfoKeyW(
            key,
            PWSTR::null(),
            None,
            None,
            Some(&mut subkeys),
            None,
            None,
            Some(&mut values),
            None,
            None,
            None,
            None,
        );
        let _ = RegCloseKey(key);
        r
    };
    check(r, subkey)?;
    if subkeys > 0 || values > 0 {
        return Ok(());
    }
    // SAFETY: NUL-terminated path; RegDeleteKeyW refuses keys that have subkeys.
    let r = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr())) };
    if not_found(r) {
        Ok(())
    } else {
        check(r, subkey)
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_name_the_key() {
        assert_eq!(check(ERROR_SUCCESS, "Software\\X"), Ok(()));
        let e = check(WIN32_ERROR(5), "Software\\X").unwrap_err();
        assert_eq!(e.code, 0x80070005_u32 as i32);
        assert!(
            e.message.starts_with("HKCU\\Software\\X: "),
            "{}",
            e.message
        );
        assert!(not_found(ERROR_FILE_NOT_FOUND) && not_found(ERROR_PATH_NOT_FOUND));
        assert!(!not_found(WIN32_ERROR(5)));
    }

    #[test]
    fn deleting_from_the_root_is_refused() {
        for key in ["", "\\", "\\\\"] {
            assert!(not_root(key).is_err(), "{key:?}");
        }
        assert_eq!(not_root("Software\\Lorem-test"), Ok(()));
    }

    #[test]
    fn default_value_name_is_null() {
        let w = wide("x");
        assert!(value_name("", &w).is_null());
        assert_eq!(value_name("x", &w).0, w.as_ptr());
    }
}

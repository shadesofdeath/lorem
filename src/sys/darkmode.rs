//! Dark native popup menus (the notification area icon's menu, the window's
//! system menu) through uxtheme's undocumented exports, which exist only as
//! ordinals:
//!
//! * build 18362 (1903) and later: #135 `SetPreferredAppMode(mode)` with
//!   0 default, 1 allow dark, 2 force dark, 3 force light;
//! * build 17763 (1809): #135 `AllowDarkModeForApp(BOOL)` (menus follow the
//!   system's app mode only, there is no "force");
//! * #136 `FlushMenuThemes()` makes menus opened afterwards use the new mode.
//!
//! uxtheme is loaded from System32 only. A missing export (an older or a future
//! Windows) leaves the menus as they are; nothing fails.

use std::sync::OnceLock;

use windows::core::{s, w, PCSTR};
use windows::Win32::Foundation::{BOOL, HANDLE, HMODULE};
use windows::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;

use crate::log_debug;

/// `SetPreferredAppMode` values.
const MODE_FORCE_DARK: i32 = 2;
const MODE_FORCE_LIGHT: i32 = 3;

/// First builds with `SetPreferredAppMode` / `AllowDarkModeForApp` at #135.
const BUILD_1903: u32 = 18362;
const BUILD_1809: u32 = 17763;

type SetPreferredAppModeFn = unsafe extern "system" fn(i32) -> i32;
type AllowDarkModeForAppFn = unsafe extern "system" fn(BOOL) -> BOOL;
type FlushMenuThemesFn = unsafe extern "system" fn();
type RtlGetVersionFn = unsafe extern "system" fn(*mut OSVERSIONINFOW) -> i32;

/// What ordinal #135 is on this build.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Ordinal135 {
    SetPreferredAppMode,
    AllowDarkModeForApp,
    Unknown,
}

fn ordinal_135(build: u32) -> Ordinal135 {
    if build >= BUILD_1903 {
        Ordinal135::SetPreferredAppMode
    } else if build >= BUILD_1809 {
        Ordinal135::AllowDarkModeForApp
    } else {
        Ordinal135::Unknown
    }
}

/// The `SetPreferredAppMode` value for the effective theme.
fn app_mode(dark: bool) -> i32 {
    if dark {
        MODE_FORCE_DARK
    } else {
        MODE_FORCE_LIGHT
    }
}

#[derive(Copy, Clone)]
enum ModeFn {
    Preferred(SetPreferredAppModeFn),
    Allow(AllowDarkModeForAppFn),
}

#[derive(Copy, Clone)]
struct Api {
    mode: ModeFn,
    flush: Option<FlushMenuThemesFn>,
}

/// The Windows build number (`RtlGetVersion` ignores compatibility shims).
fn build_number() -> Option<u32> {
    // SAFETY: ntdll is mapped into every process; the name is a valid
    // NUL-terminated string.
    let ntdll = unsafe { GetModuleHandleW(w!("ntdll.dll")) }.ok()?;
    // SAFETY: valid module handle and export name.
    let f = unsafe { GetProcAddress(ntdll, s!("RtlGetVersion")) }?;
    // SAFETY: RtlGetVersion has this signature on every Windows NT version.
    let rtl_get_version =
        unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, RtlGetVersionFn>(f) };
    let mut v = OSVERSIONINFOW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: `v` is a properly sized OSVERSIONINFOW owned by this frame.
    let status = unsafe { rtl_get_version(&mut v) };
    (status == 0).then_some(v.dwBuildNumber)
}

/// An export of `module` by ordinal.
fn by_ordinal(module: HMODULE, ordinal: u16) -> Option<unsafe extern "system" fn() -> isize> {
    // SAFETY: an ordinal is passed as a pointer-sized integer below 0x10000
    // (MAKEINTRESOURCE); `module` stays loaded for the process's lifetime.
    unsafe { GetProcAddress(module, PCSTR(ordinal as usize as *const u8)) }
}

fn load() -> Option<Api> {
    let build = build_number()?;
    let kind = ordinal_135(build);
    if kind == Ordinal135::Unknown {
        log_debug!("darkmode: build {build} has no dark menu exports");
        return None;
    }
    // SAFETY: plain library load restricted to System32; the module is never
    // freed (uxtheme is used for the whole run anyway).
    let ux = unsafe {
        LoadLibraryExW(
            w!("uxtheme.dll"),
            HANDLE::default(),
            LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    let ux = match ux {
        Ok(m) => m,
        Err(e) => {
            log_debug!("darkmode: uxtheme.dll: {e}");
            return None;
        }
    };
    let Some(f135) = by_ordinal(ux, 135) else {
        log_debug!("darkmode: uxtheme #135 missing (build {build})");
        return None;
    };
    // SAFETY: on these builds #135 has the signature chosen by `ordinal_135`
    // (the documented-by-use ABI of SetPreferredAppMode / AllowDarkModeForApp).
    let mode = unsafe {
        match kind {
            Ordinal135::SetPreferredAppMode => ModeFn::Preferred(std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                SetPreferredAppModeFn,
            >(f135)),
            _ => ModeFn::Allow(std::mem::transmute::<
                unsafe extern "system" fn() -> isize,
                AllowDarkModeForAppFn,
            >(f135)),
        }
    };
    // SAFETY: #136 is FlushMenuThemes (no arguments, no result) since 1809.
    let flush = by_ordinal(ux, 136).map(|f| unsafe {
        std::mem::transmute::<unsafe extern "system" fn() -> isize, FlushMenuThemesFn>(f)
    });
    if flush.is_none() {
        log_debug!("darkmode: uxtheme #136 missing (build {build})");
    }
    Some(Api { mode, flush })
}

fn api() -> Option<Api> {
    static API: OnceLock<Option<Api>> = OnceLock::new();
    *API.get_or_init(load)
}

/// Native popup menus of this process (the tray icon's menu, the system menu)
/// follow the effective theme: call at start-up and whenever the effective
/// theme changes. Silently does nothing where Windows lacks the exports.
pub fn set_native_menus_dark(dark: bool) {
    let Some(api) = api() else {
        return;
    };
    // SAFETY: the function pointers come from uxtheme (kept loaded) with the
    // signatures checked against the build in `load`; the calls only change
    // this process's menu theme.
    unsafe {
        match api.mode {
            ModeFn::Preferred(f) => {
                let _previous = f(app_mode(dark));
            }
            ModeFn::Allow(f) => {
                let _previous = f(BOOL::from(dark));
            }
        }
        if let Some(flush) = api.flush {
            flush();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordinal_meaning_follows_the_build() {
        assert_eq!(ordinal_135(26100), Ordinal135::SetPreferredAppMode);
        assert_eq!(ordinal_135(18362), Ordinal135::SetPreferredAppMode);
        assert_eq!(ordinal_135(18361), Ordinal135::AllowDarkModeForApp);
        assert_eq!(ordinal_135(17763), Ordinal135::AllowDarkModeForApp);
        assert_eq!(ordinal_135(17134), Ordinal135::Unknown);
        assert_eq!(app_mode(true), MODE_FORCE_DARK);
        assert_eq!(app_mode(false), MODE_FORCE_LIGHT);
    }

    #[test]
    fn build_number_is_read() {
        let b = build_number().expect("RtlGetVersion");
        assert!(b >= 10240, "{b}");
    }

    #[test]
    fn switching_modes_is_harmless() {
        // No window, no menu: only the process-wide preference changes.
        set_native_menus_dark(true);
        set_native_menus_dark(false);
    }
}

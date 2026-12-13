//! COM / OLE initialisation helpers.

use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED,
};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};

/// Initialises OLE (single-threaded apartment) on the UI thread. Needed for drag and
/// drop, the clipboard and shell dialogs. Uninitialised on drop.
pub struct OleGuard(bool);

impl OleGuard {
    pub fn init() -> OleGuard {
        // SAFETY: called once on the UI thread before any COM use.
        let ok = unsafe { OleInitialize(None).is_ok() };
        OleGuard(ok)
    }
}

impl Drop for OleGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balanced with a successful OleInitialize on this thread.
            unsafe { OleUninitialize() }
        }
    }
}

/// Initialises COM in the multithreaded apartment for a background thread.
pub struct ComGuard(bool);

impl ComGuard {
    pub fn mta() -> ComGuard {
        // SAFETY: per-thread COM init; balanced in Drop when it succeeded.
        let ok = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        ComGuard(ok)
    }

    /// Initialises COM in a single-threaded apartment for a short-lived background
    /// thread that uses apartment objects (the jump list).
    pub fn sta() -> ComGuard {
        // SAFETY: per-thread COM init; balanced in Drop when it succeeded.
        let ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
        ComGuard(ok)
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balanced with a successful CoInitializeEx on this thread.
            unsafe { CoUninitialize() }
        }
    }
}

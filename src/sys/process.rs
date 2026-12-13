//! Process-level helpers: single instance mutex, thread priorities, memory counters,
//! environment queries.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, HWND, WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateMutexW,
    GetCurrentProcess, GetCurrentThread, ReleaseMutex, SetThreadPriority, WaitForSingleObject,
    THREAD_MODE_BACKGROUND_BEGIN, THREAD_MODE_BACKGROUND_END, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetPropW, RemovePropW, SetPropW};

use super::window::{WindowId, MAIN_CLASS_NAME};
use super::{wide, SysError, SysResult};

/// Named mutex held for the lifetime of the first instance. The thread that
/// acquired it owns it, so keep it on the main thread.
pub struct SingleInstance {
    handle: HANDLE,
    /// Another live process holds the mutex.
    pub already_running: bool,
    /// This process owns the mutex (released on drop).
    owned: bool,
}

impl SingleInstance {
    pub fn acquire(name: &str) -> SingleInstance {
        let n = wide(name);
        // SAFETY: NUL-terminated name; the handle is closed in Drop.
        unsafe {
            let h = CreateMutexW(None, true, PCWSTR(n.as_ptr())).unwrap_or_default();
            let exists = GetLastError() == ERROR_ALREADY_EXISTS;
            SingleInstance {
                handle: h,
                already_running: exists,
                // An existing mutex is opened without ownership.
                owned: !exists && !h.is_invalid(),
            }
        }
    }

    /// While another instance holds the mutex: takes it over once that instance
    /// has exited (released or abandoned it). Returns whether this process owns
    /// it now.
    pub fn try_take_over(&mut self) -> bool {
        if self.owned {
            return true;
        }
        if self.handle.is_invalid() {
            return false;
        }
        // SAFETY: valid mutex handle; a zero timeout never blocks.
        let r = unsafe { WaitForSingleObject(self.handle, 0) };
        if r == WAIT_OBJECT_0 || r == WAIT_ABANDONED {
            self.owned = true;
            self.already_running = false;
        }
        self.owned
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            // SAFETY: we own the handle (and the mutex when `owned`, on this thread).
            unsafe {
                if self.owned {
                    let _ = ReleaseMutex(self.handle);
                }
                let _ = CloseHandle(self.handle);
            }
        }
    }
}

/// Window property that marks the main window of an instance.
const INSTANCE_PROP: PCWSTR = w!("Lorem.Instance");

/// Marks `win` as the main window of the instance identified by `key` (not 0),
/// so that a second instance with the same key finds it (and no other Lorem).
pub fn tag_instance_window(win: WindowId, key: usize) -> SysResult<()> {
    if key == 0 {
        return Err(SysError::msg("instance key must not be 0"));
    }
    // SAFETY: our own window; the property value is a plain number, not a handle.
    unsafe {
        SetPropW(
            win.hwnd(),
            INSTANCE_PROP,
            HANDLE(key as *mut core::ffi::c_void),
        )
    }
    .map_err(SysError::from)
}

/// Removes the mark of [`tag_instance_window`] (before the window is destroyed).
pub fn untag_instance_window(win: WindowId) {
    // SAFETY: our own window; a missing property fails cleanly.
    unsafe {
        let _ = RemovePropW(win.hwnd(), INSTANCE_PROP);
    }
}

/// The main window (class `LoremMainWindow`, hidden ones included) marked with
/// `key`, in any process of this desktop.
pub fn find_instance_window(key: usize) -> Option<WindowId> {
    if key == 0 {
        return None;
    }
    let class = wide(MAIN_CLASS_NAME);
    let mut after = HWND::default();
    // Bounded: there are never that many Lorem windows.
    for _ in 0..256 {
        // SAFETY: top-level window enumeration by class with a NUL-terminated name.
        let h = unsafe {
            FindWindowExW(
                HWND::default(),
                after,
                PCWSTR(class.as_ptr()),
                PCWSTR::null(),
            )
            .unwrap_or_default()
        };
        if h.is_invalid() {
            return None;
        }
        // SAFETY: GetPropW only reads a value from the window's property list.
        if unsafe { GetPropW(h, INSTANCE_PROP) }.0 as usize == key {
            return Some(WindowId::from_hwnd(h));
        }
        after = h;
    }
    None
}

/// Puts the calling thread into background processing mode (low I/O and CPU priority).
pub fn enter_background_mode() {
    // SAFETY: pseudo-handle for the current thread.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN);
    }
}

pub fn leave_background_mode() {
    // SAFETY: pseudo-handle for the current thread.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END);
    }
}

/// MMCSS registration for the audio thread ("Pro Audio"). Reverted on drop.
pub struct MmcssGuard(HANDLE);

impl MmcssGuard {
    pub fn pro_audio() -> MmcssGuard {
        let name = wide("Pro Audio");
        let mut index = 0u32;
        // SAFETY: NUL-terminated task name and valid out-pointer.
        unsafe {
            match AvSetMmThreadCharacteristicsW(PCWSTR(name.as_ptr()), &mut index) {
                Ok(h) => MmcssGuard(h),
                Err(_) => {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
                    MmcssGuard(HANDLE::default())
                }
            }
        }
    }
}

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: handle came from AvSetMmThreadCharacteristicsW.
            unsafe {
                let _ = AvRevertMmThreadCharacteristics(self.0);
            }
        }
    }
}

/// Private bytes and working set of this process.
#[derive(Copy, Clone, Debug, Default)]
pub struct MemoryInfo {
    pub private_bytes: u64,
    pub working_set: u64,
}

pub fn memory_info() -> MemoryInfo {
    use windows::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    let mut c = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: the EX struct starts with PROCESS_MEMORY_COUNTERS and cb is set accordingly.
    unsafe {
        let _ = GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut c as *mut PROCESS_MEMORY_COUNTERS_EX as *mut PROCESS_MEMORY_COUNTERS,
            c.cb,
        );
    }
    MemoryInfo {
        private_bytes: c.PrivateUsage as u64,
        working_set: c.WorkingSetSize as u64,
    }
}

/// Number of logical processors.
pub fn cpu_count() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
}

/// User interface language is Turkish?
pub fn ui_language_is_turkish() -> bool {
    // SAFETY: no preconditions.
    let lang = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
    (lang & 0x3FF) == 0x1F // LANG_TURKISH
}

/// Full path of the running executable.
pub fn exe_path() -> std::path::PathBuf {
    std::env::current_exe().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    /// A first instance on another thread holds the mutex until told to stop;
    /// `abandon` leaves it without releasing (as a crashed process would).
    fn take_over_after_exit(tag: &str, abandon: bool) {
        let name = format!(r"Local\Lorem.Test.{}.{tag}", std::process::id());
        let (ready_tx, ready_rx) = mpsc::channel();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let n = name.clone();
        let first = std::thread::spawn(move || {
            let g = SingleInstance::acquire(&n);
            ready_tx.send(g.already_running).unwrap();
            stop_rx.recv().unwrap();
            if abandon {
                std::mem::forget(g);
            }
        });
        assert!(
            !ready_rx.recv().unwrap(),
            "the first instance must not see another"
        );
        let mut second = SingleInstance::acquire(&name);
        assert!(second.already_running);
        assert!(!second.try_take_over(), "the first instance is still alive");
        stop_tx.send(()).unwrap();
        first.join().unwrap();
        assert!(second.try_take_over());
        assert!(!second.already_running);
    }

    #[test]
    fn mutex_is_taken_over_after_a_clean_exit() {
        take_over_after_exit("Released", false);
    }

    #[test]
    fn mutex_is_taken_over_after_a_crash() {
        take_over_after_exit("Abandoned", true);
    }

    #[test]
    fn untagged_key_finds_nothing() {
        assert_eq!(find_instance_window(0), None);
    }
}

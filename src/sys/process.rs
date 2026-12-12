//! Process-level helpers: single instance mutex, thread priorities, memory counters,
//! environment queries.

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateMutexW,
    GetCurrentProcess, GetCurrentThread, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
    THREAD_MODE_BACKGROUND_END, THREAD_PRIORITY_HIGHEST,
};

use super::wide;

/// Named mutex held for the lifetime of the first instance.
pub struct SingleInstance {
    handle: HANDLE,
    pub already_running: bool,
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
            }
        }
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        if !self.handle.is_invalid() {
            // SAFETY: we own the handle.
            unsafe {
                let _ = CloseHandle(self.handle);
            }
        }
    }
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

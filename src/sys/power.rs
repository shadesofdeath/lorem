//! Keeping the display on (Faz 43): `SetThreadExecutionState` for the calling
//! thread (the UI thread), so the screen does not dim or turn off while music
//! plays. Declared here: the `windows` features in use do not include
//! `Win32_System_Power`, and the function lives in kernel32, which every
//! program links.

#[link(name = "kernel32")]
extern "system" {
    fn SetThreadExecutionState(flags: u32) -> u32;
}

/// The state stays until the thread changes it again.
const ES_CONTINUOUS: u32 = 0x8000_0000;
/// The display must stay on.
const ES_DISPLAY_REQUIRED: u32 = 0x0000_0002;

/// Asks Windows to keep the display on (`true`) until this thread says
/// otherwise, or lets it turn off as usual again (`false`). False when Windows
/// refused the request.
pub fn keep_display_on(on: bool) -> bool {
    let flags = if on {
        ES_CONTINUOUS | ES_DISPLAY_REQUIRED
    } else {
        ES_CONTINUOUS
    };
    // SAFETY: SetThreadExecutionState takes a flags value, reads and writes no
    // memory of ours and only changes the calling thread's execution state; the
    // flags are documented values.
    unsafe { SetThreadExecutionState(flags) != 0 }
}

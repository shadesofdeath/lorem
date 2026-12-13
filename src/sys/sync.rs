//! Win32 event objects used to wake worker threads (the audio thread waits on its
//! device event and a wake event at the same time).

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CreateEventW, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
};

use super::SysResult;

/// Auto-reset event. `Send + Sync`; closed on drop.
#[derive(Debug)]
pub struct Event(HANDLE);

// SAFETY: a kernel event handle may be used from any thread; the handle value is only
// read after construction.
unsafe impl Send for Event {}
// SAFETY: SetEvent / WaitFor* are thread-safe on the same handle.
unsafe impl Sync for Event {}

impl Event {
    pub fn new() -> SysResult<Event> {
        // SAFETY: plain event creation; the handle is owned by the returned value.
        let h = unsafe { CreateEventW(None, false, false, None)? };
        Ok(Event(h))
    }

    /// Signals the event (wakes one waiter).
    pub fn set(&self) {
        // SAFETY: valid handle owned by self.
        let _ = unsafe { SetEvent(self.0) };
    }

    /// Waits up to `timeout_ms` (`u32::MAX` = forever); true if the event was signalled.
    pub fn wait(&self, timeout_ms: u32) -> bool {
        // SAFETY: valid handle owned by self.
        unsafe { WaitForSingleObject(self.0, timeout_ms) == WAIT_OBJECT_0 }
    }

    pub(crate) fn handle(&self) -> HANDLE {
        self.0
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: closing the handle this value owns.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Waits until one of `events` is signalled; returns its index, `None` on timeout.
pub fn wait_any(events: &[&Event], timeout_ms: u32) -> Option<usize> {
    let mut handles = [HANDLE::default(); 8];
    let n = events.len().min(handles.len());
    for (slot, e) in handles.iter_mut().zip(events.iter()) {
        *slot = e.handle();
    }
    // SAFETY: the handles stay valid for the duration of the call (borrowed events).
    let r = unsafe { WaitForMultipleObjects(&handles[..n], false, timeout_ms) };
    let i = r.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
    (i < n).then_some(i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_signals_once() {
        let e = Event::new().expect("event");
        assert!(!e.wait(0));
        e.set();
        assert!(e.wait(0));
        assert!(!e.wait(0), "auto-reset");
        let f = Event::new().expect("event");
        f.set();
        assert_eq!(wait_any(&[&e, &f], 0), Some(1));
        assert_eq!(wait_any(&[&e, &f], 0), None);
    }
}

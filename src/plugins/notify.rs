//! Waking the integrator when results are waiting, once per burst.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Called on a background thread when results are waiting to be taken;
/// typically posts a window message. It is not called again until the
/// results have been taken (`take`, `take_commands`), so a burst of results
/// wakes the UI once.
pub type Wake = Box<dyn Fn() + Send>;

/// The shared "posted" flag and the callback.
pub(crate) struct Notify {
    posted: AtomicBool,
    wake: Mutex<Option<Wake>>,
}

impl Notify {
    pub(crate) fn new(wake: Option<Wake>) -> Arc<Notify> {
        Arc::new(Notify {
            posted: AtomicBool::new(false),
            wake: Mutex::new(wake),
        })
    }

    /// Something was queued: calls the callback unless it is already pending.
    pub(crate) fn notify(&self) {
        if self.posted.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Ok(wake) = self.wake.lock() {
            if let Some(f) = wake.as_ref() {
                f();
            }
        }
    }

    /// The queue is being taken: the next result calls the callback again.
    pub(crate) fn rearm(&self) {
        self.posted.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    #[test]
    fn wakes_once_per_burst() {
        let calls = Arc::new(AtomicU32::new(0));
        let c = Arc::clone(&calls);
        let n = Notify::new(Some(Box::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
        })));
        n.notify();
        n.notify();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        n.rearm();
        n.notify();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        Notify::new(None).notify();
    }
}

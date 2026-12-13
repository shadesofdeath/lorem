//! A background writer: playlist files are written off the UI thread so a
//! 150,000-row playlist does not stall the window (§15 autosave); dropping the
//! saver waits for the queued writes (exit).

use std::sync::mpsc::{self, Sender};
use std::thread::JoinHandle;

type Job = Box<dyn FnOnce() + Send>;

pub struct Saver {
    tx: Option<Sender<Job>>,
    handle: Option<JoinHandle<()>>,
}

impl Saver {
    pub fn new() -> Saver {
        let (tx, rx) = mpsc::channel::<Job>();
        let handle = std::thread::Builder::new()
            .name("lorem-save".into())
            .spawn(move || {
                for job in rx {
                    job();
                }
            });
        match handle {
            Ok(h) => Saver {
                tx: Some(tx),
                handle: Some(h),
            },
            Err(e) => {
                crate::log_error!("save thread: {e}");
                Saver {
                    tx: None,
                    handle: None,
                }
            }
        }
    }

    /// Queues a write; without a thread it runs right away.
    pub fn submit(&self, job: impl FnOnce() + Send + 'static) {
        match &self.tx {
            Some(tx) => {
                if let Err(e) = tx.send(Box::new(job)) {
                    (e.0)();
                }
            }
            None => job(),
        }
    }

    /// Waits for every queued write.
    pub fn finish(&mut self) {
        self.tx = None;
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Default for Saver {
    fn default() -> Saver {
        Saver::new()
    }
}

impl Drop for Saver {
    fn drop(&mut self) {
        self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    #[test]
    fn jobs_run_in_order_and_finish_waits() {
        let n = Arc::new(AtomicU32::new(0));
        let mut s = Saver::new();
        for k in 1..=5u32 {
            let n = Arc::clone(&n);
            s.submit(move || {
                // Each job sees the previous one done.
                assert_eq!(n.load(Ordering::SeqCst), k - 1);
                std::thread::sleep(std::time::Duration::from_millis(2));
                n.store(k, Ordering::SeqCst);
            });
        }
        s.finish();
        assert_eq!(n.load(Ordering::SeqCst), 5);
        // After finish, jobs run synchronously.
        let m = Arc::clone(&n);
        s.submit(move || m.store(9, Ordering::SeqCst));
        assert_eq!(n.load(Ordering::SeqCst), 9);
    }
}

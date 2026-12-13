//! Job objects, so that child processes die with Lorem (plugin processes).
//!
//! A [`Job`] is created with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`: when its last
//! handle closes — the owner drops it, or Lorem exits or crashes and Windows
//! closes every handle of the process — every process still in the job ends,
//! including the processes those started (children join their parent's job).
//! The handle is not inheritable, so no child keeps the job open.

use std::os::windows::io::AsRawHandle;
use std::process::Child;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

use super::SysResult;

/// An unnamed job object that ends its processes when it is closed.
pub struct Job {
    handle: HANDLE,
}

// SAFETY: a job handle is a kernel handle, not tied to the thread that created
// it; `Job` only passes it to kernel calls and closes it once, in Drop.
unsafe impl Send for Job {}
// SAFETY: the job functions used through `&Job` (assign, terminate) are
// thread-safe kernel calls that do not mutate `Job` itself.
unsafe impl Sync for Job {}

impl Job {
    /// Creates a job whose processes are killed when its last handle closes.
    /// A process in it that crashes ends at once instead of waiting behind the
    /// Windows error report dialog, and processes in it may still start
    /// programs outside it with `CREATE_BREAKAWAY_FROM_JOB`.
    pub fn kill_on_close() -> SysResult<Job> {
        // SAFETY: no security attributes (so the handle is not inheritable) and
        // no name; the handle is owned by the returned `Job`.
        let handle = unsafe { CreateJobObjectW(None, PCWSTR::null())? };
        let job = Job { handle };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION
            | JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        // SAFETY: valid job handle; `info` is a fully initialised
        // JOBOBJECT_EXTENDED_LIMIT_INFORMATION that outlives the call, and the
        // length passed is its size, as JobObjectExtendedLimitInformation needs.
        unsafe {
            SetInformationJobObject(
                job.handle,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )?;
        }
        Ok(job)
    }

    /// Puts a running child process into the job. Processes it started before
    /// this call stay outside the job.
    pub fn assign(&self, child: &Child) -> SysResult<()> {
        let process = HANDLE(child.as_raw_handle());
        // SAFETY: both handles are valid for the duration of the call: the job
        // handle is owned by `self`, the process handle by the borrowed `child`.
        unsafe { AssignProcessToJobObject(self.handle, process)? };
        Ok(())
    }

    /// Ends every process in the job now, with `exit_code`.
    pub fn terminate(&self, exit_code: u32) -> SysResult<()> {
        // SAFETY: valid job handle owned by `self`.
        unsafe { TerminateJobObject(self.handle, exit_code)? };
        Ok(())
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateJobObjectW and is closed exactly once.
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    /// A hidden `cmd.exe` that waits for a line on its (piped) standard input,
    /// killed when the guard drops, whatever the test did.
    struct Waiter(Child);

    impl Waiter {
        fn start() -> Waiter {
            let child = Command::new("cmd.exe")
                .args(["/d", "/q", "/c", "set /p line="])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .expect("start cmd.exe");
            Waiter(child)
        }

        /// Exit status within `limit`, if the process ended.
        fn exited_within(&mut self, limit: Duration) -> Option<std::process::ExitStatus> {
            let end = Instant::now() + limit;
            loop {
                if let Some(status) = self.0.try_wait().expect("try_wait") {
                    return Some(status);
                }
                if Instant::now() >= end {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    impl Drop for Waiter {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn closing_the_job_kills_its_processes() {
        let job = Job::kill_on_close().expect("job");
        let mut waiter = Waiter::start();
        job.assign(&waiter.0).expect("assign");
        assert!(
            waiter.exited_within(Duration::from_millis(300)).is_none(),
            "cmd.exe must wait for its input"
        );
        drop(job);
        assert!(
            waiter.exited_within(Duration::from_secs(10)).is_some(),
            "closing the job must end the process"
        );
    }

    #[test]
    fn terminate_ends_processes_with_the_code() {
        let job = Job::kill_on_close().expect("job");
        let mut waiter = Waiter::start();
        job.assign(&waiter.0).expect("assign");
        job.terminate(7).expect("terminate");
        let status = waiter
            .exited_within(Duration::from_secs(10))
            .expect("terminated");
        assert_eq!(status.code(), Some(7));
    }

    #[test]
    fn a_process_outside_the_job_survives_its_closing() {
        let job = Job::kill_on_close().expect("job");
        let mut waiter = Waiter::start();
        drop(job);
        assert!(waiter.exited_within(Duration::from_millis(300)).is_none());
    }
}

//! Named-pipe client for local IPC (Discord Rich Presence, README §16): opens an
//! existing pipe such as `\\.\pipe\discord-ipc-0` for reading and writing,
//! writes whole buffers and reads with a timeout. Reads poll `PeekNamedPipe`
//! (as Discord's own RPC library does), so the handle stays synchronous and no
//! overlapped I/O is needed. The handle is closed on drop.

use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, ERROR_PIPE_BUSY, GENERIC_READ, GENERIC_WRITE, HANDLE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_NONE, OPEN_EXISTING,
};
use windows::Win32::System::Pipes::{PeekNamedPipe, WaitNamedPipeW};

use super::{wide, SysError, SysResult};

/// How long [`Pipe::open`] waits for a busy pipe instance.
const BUSY_WAIT_MS: u32 = 1000;
/// Poll step of [`Pipe::read`] while nothing has arrived.
const POLL: Duration = Duration::from_millis(10);
/// Largest single write handed to the kernel.
const WRITE_CHUNK: usize = 64 * 1024;

/// The client end of a named pipe (byte mode).
pub struct Pipe {
    handle: HANDLE,
}

// SAFETY: a pipe handle is not bound to the thread that opened it; `Pipe` only
// passes it to kernel calls and needs `&mut self` for I/O, so two threads never
// use it at the same time.
unsafe impl Send for Pipe {}

impl Pipe {
    /// Opens an existing pipe for reading and writing. A busy pipe is waited for
    /// up to one second; a missing pipe fails at once (`ERROR_FILE_NOT_FOUND`).
    pub fn open(name: &str) -> SysResult<Pipe> {
        let wname = wide(name);
        for attempt in 0..2 {
            // SAFETY: `wname` is NUL-terminated and outlives the call; the handle
            // is owned (and closed) by the returned `Pipe`.
            let opened = unsafe {
                CreateFileW(
                    PCWSTR(wname.as_ptr()),
                    GENERIC_READ.0 | GENERIC_WRITE.0,
                    FILE_SHARE_NONE,
                    None,
                    OPEN_EXISTING,
                    FILE_FLAGS_AND_ATTRIBUTES(0),
                    None,
                )
            };
            match opened {
                Ok(handle) => return Ok(Pipe { handle }),
                Err(e) if attempt == 0 && e.code() == ERROR_PIPE_BUSY.to_hresult() => {
                    // SAFETY: `wname` is NUL-terminated and outlives the call.
                    let _ = unsafe { WaitNamedPipeW(PCWSTR(wname.as_ptr()), BUSY_WAIT_MS) };
                }
                Err(e) => return Err(e.into()),
            }
        }
        Err(SysError::msg(format!(
            "{name}: all pipe instances are busy"
        )))
    }

    /// Writes all of `data` (blocks until the pipe has taken it).
    pub fn write_all(&mut self, data: &[u8]) -> SysResult<()> {
        let mut rest = data;
        while !rest.is_empty() {
            let chunk = rest.get(..WRITE_CHUNK).unwrap_or(rest);
            let mut written = 0u32;
            // SAFETY: valid pipe handle; `chunk` is readable for its length and
            // `written` is a valid out pointer for this synchronous call.
            unsafe { WriteFile(self.handle, Some(chunk), Some(&mut written), None)? };
            if written == 0 {
                return Err(SysError::msg("the pipe accepted no data"));
            }
            rest = rest.get(written as usize..).unwrap_or_default();
        }
        Ok(())
    }

    /// Reads what has arrived into `buf`, waiting up to `timeout` for the first
    /// byte: `Ok(0)` when nothing came in time, an error once the other end has
    /// closed the pipe.
    pub fn read(&mut self, buf: &mut [u8], timeout: Duration) -> SysResult<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let deadline = Instant::now() + timeout;
        loop {
            let mut available = 0u32;
            // SAFETY: valid pipe handle; only the available byte count is written.
            unsafe { PeekNamedPipe(self.handle, None, 0, None, Some(&mut available), None)? };
            if available > 0 {
                let want = buf.len().min(available as usize);
                let Some(target) = buf.get_mut(..want) else {
                    return Ok(0);
                };
                let mut read = 0u32;
                // SAFETY: valid pipe handle; `target` is writable for its length and
                // at least that many bytes are buffered, so the call returns at once.
                unsafe { ReadFile(self.handle, Some(target), Some(&mut read), None)? };
                return Ok(read as usize);
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(0);
            }
            std::thread::sleep((deadline - now).min(POLL));
        }
    }
}

impl Drop for Pipe {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateFileW and is closed exactly once.
        let _ = unsafe { CloseHandle(self.handle) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use windows::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows::Win32::System::Pipes::{
        CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT,
    };

    static NEXT: AtomicU32 = AtomicU32::new(0);

    /// A unique pipe name owned by this test process (never Discord's).
    fn test_name() -> String {
        format!(
            r"\\.\pipe\lorem-test-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// Server end created by the test.
    struct Server(HANDLE);

    impl Server {
        fn create(name: &str) -> Server {
            let w = wide(name);
            // SAFETY: `w` is NUL-terminated and outlives the call.
            let h = unsafe {
                CreateNamedPipeW(
                    PCWSTR(w.as_ptr()),
                    PIPE_ACCESS_DUPLEX,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    1,
                    4096,
                    4096,
                    0,
                    None,
                )
            };
            assert!(!h.is_invalid(), "CreateNamedPipeW failed");
            Server(h)
        }

        fn write(&self, data: &[u8]) {
            let mut n = 0u32;
            // SAFETY: valid server handle; `data` outlives the synchronous call.
            unsafe { WriteFile(self.0, Some(data), Some(&mut n), None) }.unwrap();
            assert_eq!(n as usize, data.len());
        }

        fn read(&self, len: usize) -> Vec<u8> {
            let mut buf = vec![0u8; len];
            let mut n = 0u32;
            // SAFETY: valid server handle; `buf` is writable for its length.
            unsafe { ReadFile(self.0, Some(&mut buf), Some(&mut n), None) }.unwrap();
            buf.truncate(n as usize);
            buf
        }
    }

    impl Drop for Server {
        fn drop(&mut self) {
            // SAFETY: created by CreateNamedPipeW, closed once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }

    #[test]
    fn missing_pipe_fails() {
        assert!(Pipe::open(&test_name()).is_err());
    }

    #[test]
    fn round_trip_timeout_and_broken_pipe() {
        let name = test_name();
        let server = Server::create(&name);
        let mut pipe = Pipe::open(&name).expect("open");

        // Nothing sent yet: the read times out.
        let mut buf = [0u8; 16];
        let t = Instant::now();
        assert_eq!(pipe.read(&mut buf, Duration::from_millis(60)).unwrap(), 0);
        assert!(t.elapsed() >= Duration::from_millis(50));

        pipe.write_all(b"hello").unwrap();
        assert_eq!(server.read(16), b"hello");

        server.write(b"0123456789abcdefXYZ");
        assert_eq!(pipe.read(&mut buf, Duration::from_secs(1)).unwrap(), 16);
        assert_eq!(&buf, b"0123456789abcdef");
        let n = pipe.read(&mut buf, Duration::ZERO).unwrap();
        assert_eq!(&buf[..n], b"XYZ");

        drop(server);
        assert!(pipe.read(&mut buf, Duration::from_millis(20)).is_err());
        assert!(pipe.write_all(b"x").is_err());
    }
}

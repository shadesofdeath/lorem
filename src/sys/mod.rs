//! The only module that contains `unsafe` code.
//!
//! Everything here wraps Win32 / COM / Direct2D / DirectWrite / WIC / WASAPI /
//! Media Foundation / WinHTTP / Shell / WinRT and the vendored C libraries behind
//! safe Rust APIs. The rest of the crate is `#![deny(unsafe_code)]`.

pub mod alloc;
pub mod ape;
pub mod asio;
pub mod cdrom;
pub mod clipboard;
pub mod com;
pub mod d2d;
pub mod darkmode;
pub mod dialogs;
pub mod dragdrop;
pub mod edit;
pub mod fonts;
pub mod hash;
pub mod hotkey;
pub mod job;
pub mod jumplist;
pub mod mf;
pub mod mmdevice;
pub mod opus;
pub mod pipe;
pub mod power;
pub mod process;
pub mod registry;
pub mod shell;
pub mod smtc;
pub mod sync;
pub mod taskbar;
pub mod text;
pub mod time;
pub mod tray;
pub mod vst3;
pub mod wasapi;
pub mod watch;
pub mod wavpack;
pub mod wic;
pub mod window;
pub mod winhttp;

use std::fmt;

/// Error type for everything in `sys`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SysError {
    pub code: i32,
    pub message: String,
}

impl SysError {
    pub fn new(code: i32, message: impl Into<String>) -> SysError {
        SysError {
            code,
            message: message.into(),
        }
    }

    pub fn msg(message: impl Into<String>) -> SysError {
        SysError::new(-1, message)
    }
}

impl fmt::Display for SysError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.code == -1 {
            write!(f, "{}", self.message)
        } else {
            write!(f, "{} (0x{:08X})", self.message, self.code as u32)
        }
    }
}

impl std::error::Error for SysError {}

impl From<windows::core::Error> for SysError {
    fn from(e: windows::core::Error) -> SysError {
        let msg = e.message().to_string();
        SysError {
            code: e.code().0,
            message: if msg.is_empty() {
                "system error".to_string()
            } else {
                msg.trim().to_string()
            },
        }
    }
}

pub type SysResult<T> = Result<T, SysError>;

/// UTF-16, NUL-terminated copy of a string.
pub(crate) fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// String from a NUL-terminated (or full-length) UTF-16 buffer.
pub(crate) fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// UTF-16, NUL-terminated copy of an OS string. Unlike [`wide`] this is lossless for
/// paths (file names may contain unpaired surrogates).
pub(crate) fn wide_os(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// Path from a NUL-terminated (or full-length) UTF-16 buffer, without lossy conversion.
pub(crate) fn path_from_wide(buf: &[u16]) -> std::path::PathBuf {
    use std::os::windows::ffi::OsStringExt;
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    std::ffi::OsString::from_wide(&buf[..end]).into()
}

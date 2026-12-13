//! The only module that contains `unsafe` code.
//!
//! Everything here wraps Win32 / COM / Direct2D / DirectWrite / WIC / WASAPI /
//! Media Foundation / WinHTTP / Shell / WinRT and the vendored C libraries behind
//! safe Rust APIs. The rest of the crate is `#![deny(unsafe_code)]`.

pub mod com;
pub mod d2d;
pub mod edit;
pub mod process;
pub mod registry;
pub mod sync;
pub mod time;
pub mod wasapi;
pub mod wic;
pub mod window;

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

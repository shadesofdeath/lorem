//! Text conversions that need the system code page.

use windows::Win32::Globalization::{MultiByteToWideChar, CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};

/// Decodes bytes in the ANSI code page (old `.m3u` files, PLS from other players).
pub fn ansi_to_string(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    // SAFETY: the first call only measures; the second writes at most `n` UTF-16
    // units into a buffer of exactly that size.
    unsafe {
        let n = MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None);
        if n <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut buf = vec![0u16; n as usize];
        let written = MultiByteToWideChar(
            CP_ACP,
            MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
            bytes,
            Some(&mut buf),
        );
        buf.truncate(written.max(0) as usize);
        String::from_utf16_lossy(&buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_round_trips_and_high_bytes_decode() {
        assert_eq!(ansi_to_string(b"plain.mp3"), "plain.mp3");
        assert_eq!(ansi_to_string(b""), "");
        let s = ansi_to_string(b"Caf\xe9");
        assert!(s.starts_with("Caf"));
        assert_eq!(s.chars().count(), 4);
        assert!(!s.contains('\u{FFFD}'));
    }
}

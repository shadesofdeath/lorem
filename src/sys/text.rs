//! Text conversions that need the system code page.
//!
//! The application manifest sets the process's ANSI code page (`CP_ACP`) to
//! UTF-8, so legacy "ANSI" files (old `.m3u` / PLS playlists, `.lrc` / `.txt`
//! lyrics written by other tools) are decoded with the system's default ANSI
//! code page instead (`LOCALE_IDEFAULTANSICODEPAGE` of the system locale:
//! 1254 on Turkish Windows, 1252 on Western European …).

use std::sync::OnceLock;
use windows::Win32::Globalization::{
    GetLocaleInfoEx, MultiByteToWideChar, LOCALE_IDEFAULTANSICODEPAGE, LOCALE_NAME_SYSTEM_DEFAULT,
    LOCALE_RETURN_NUMBER, MULTI_BYTE_TO_WIDE_CHAR_FLAGS,
};

/// Used when the system locale names no ANSI code page (or names UTF-8).
const FALLBACK_CODE_PAGE: u32 = 1252;
const CP_UTF8: u32 = 65001;

/// The system locale's default ANSI code page (asked once).
pub fn system_code_page() -> u32 {
    static CP: OnceLock<u32> = OnceLock::new();
    *CP.get_or_init(|| {
        let mut buf = [0u16; 2];
        // SAFETY: with LOCALE_RETURN_NUMBER the function writes one 32-bit value
        // (two UTF-16 units) into the buffer, whose length it is given.
        let n = unsafe {
            GetLocaleInfoEx(
                LOCALE_NAME_SYSTEM_DEFAULT,
                LOCALE_IDEFAULTANSICODEPAGE | LOCALE_RETURN_NUMBER,
                Some(&mut buf),
            )
        };
        let cp = u32::from(buf[0]) | (u32::from(buf[1]) << 16);
        if n == 2 && cp != 0 && cp != CP_UTF8 {
            cp
        } else {
            FALLBACK_CODE_PAGE
        }
    })
}

/// Decodes bytes in the system's ANSI code page ([`system_code_page`]).
pub fn ansi_to_string(bytes: &[u8]) -> String {
    decode_code_page(bytes, system_code_page())
}

/// Decodes bytes in Windows code page `cp` (invalid input: lossy UTF-8).
pub fn decode_code_page(bytes: &[u8], cp: u32) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    // SAFETY: the first call only measures; the second writes at most `n` UTF-16
    // units into a buffer of exactly that size.
    unsafe {
        let n = MultiByteToWideChar(cp, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None);
        if n <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut buf = vec![0u16; n as usize];
        let written =
            MultiByteToWideChar(cp, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, Some(&mut buf));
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

    #[test]
    fn the_system_code_page_is_a_legacy_one() {
        let cp = system_code_page();
        assert_ne!(cp, CP_UTF8);
        assert!(cp > 0);
    }

    #[test]
    fn explicit_code_pages() {
        assert_eq!(
            decode_code_page(b"I\xFE\xFDk \xF0\xFCzel", 1254),
            "Işık ğüzel"
        );
        assert_eq!(
            decode_code_page(b"caf\xE9 \x80 \x93q\x94", 1252),
            "café € \u{201C}q\u{201D}"
        );
        assert_eq!(decode_code_page(b"\xCF\xF0\xE8", 1251), "При");
    }
}

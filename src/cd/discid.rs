//! Disc identifiers computed from the TOC: the MusicBrainz disc ID (SHA-1 of
//! the hexadecimal first/last track, lead-out and 99 offsets, in a URL-safe
//! base64), the `toc` parameter of a MusicBrainz fuzzy lookup and the FreeDB
//! (CDDB) disc ID that AccurateRip also uses.
//!
//! The MusicBrainz algorithm counts the audio session only: on an Enhanced CD
//! the data track is left out and the lead-out is the audio session's
//! ([`Toc::audio_leadout`]). Addresses are absolute (LBA + 150).

use super::toc::{Toc, LEAD_IN};
use super::SECTORS_PER_SECOND;
use std::fmt::Write as _;

/// The tracks and lead-out the MusicBrainz disc ID covers: (first, last,
/// lead-out, starts of first..=last), addresses absolute.
fn mb_values(toc: &Toc) -> (u8, u8, u32, Vec<u32>) {
    let last = toc.last_audio().max(toc.first);
    let starts = toc
        .tracks
        .iter()
        .filter(|t| t.number >= toc.first && t.number <= last)
        .map(|t| t.start + LEAD_IN)
        .collect();
    (toc.first, last, toc.audio_leadout() + LEAD_IN, starts)
}

/// The MusicBrainz disc ID of `toc` (28 characters, e.g.
/// `xUp1F2NkfP8s8jaeFn_Av3jNEI4-`). Empty if hashing fails.
pub fn musicbrainz_id(toc: &Toc) -> String {
    let (first, last, leadout, starts) = mb_values(toc);
    let mut text = format!("{first:02X}{last:02X}{leadout:08X}");
    for i in 0..99 {
        let offset = starts.get(i).copied().unwrap_or(0);
        let _ = write!(text, "{offset:08X}");
    }
    match crate::sys::hash::sha1(text.as_bytes()) {
        Ok(digest) => mb_base64(&digest),
        Err(e) => {
            crate::log_warn!("disc id: {e}");
            String::new()
        }
    }
}

/// The `toc` parameter of a MusicBrainz disc ID lookup: `first last leadout
/// offset1 offset2 …` (absolute sectors), so that MusicBrainz can find
/// releases by TOC when the disc ID itself is unknown.
pub fn musicbrainz_toc(toc: &Toc) -> String {
    let (first, last, leadout, starts) = mb_values(toc);
    let mut out = format!("{first} {last} {leadout}");
    for s in starts {
        let _ = write!(out, " {s}");
    }
    out
}

/// Base64 with MusicBrainz's substitutions: `+` → `.`, `/` → `_`, `=` → `-`.
pub fn mb_base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789._";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (i, shift) in [18u32, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[((n >> shift) & 63) as usize]));
            } else {
                out.push('-');
            }
        }
    }
    out
}

/// The FreeDB (CDDB) disc ID over every track of the TOC (data tracks too)
/// and the disc's lead-out: digit sums of the start seconds modulo 255, the
/// length in seconds and the track count.
pub fn freedb_id(toc: &Toc) -> u32 {
    let digit_sum = |mut n: u32| {
        let mut sum = 0;
        while n > 0 {
            sum += n % 10;
            n /= 10;
        }
        sum
    };
    let seconds = |lba: u32| (lba + LEAD_IN) / SECTORS_PER_SECOND;
    let n: u32 = toc.tracks.iter().map(|t| digit_sum(seconds(t.start))).sum();
    let first = toc.tracks.first().map_or(0, |t| seconds(t.start));
    let length = seconds(toc.leadout).saturating_sub(first);
    let count = u32::try_from(toc.tracks.len()).unwrap_or(0);
    ((n % 255) << 24) | ((length & 0xFFFF) << 8) | (count & 0xFF)
}

/// The example disc of libdiscid's tests and the MusicBrainz "Disc ID
/// Calculation" page: 22 tracks, lead-out at 303602 (absolute).
#[cfg(test)]
pub fn libdiscid_example() -> Toc {
    let offsets = [
        150, 9700, 25887, 39297, 53795, 63735, 77517, 94877, 107270, 123552, 135522, 148422,
        161197, 174790, 192022, 205545, 218010, 228700, 239590, 255470, 266932, 288750,
    ];
    let starts: Vec<u32> = offsets.iter().map(|o| o - LEAD_IN).collect();
    Toc::audio(&starts, 303_602 - LEAD_IN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn musicbrainz_id_of_the_published_example() {
        let toc = libdiscid_example();
        assert_eq!(musicbrainz_id(&toc), "xUp1F2NkfP8s8jaeFn_Av3jNEI4-");
        assert_eq!(freedb_id(&toc), 0x370f_ce16);
        assert!(musicbrainz_toc(&toc).starts_with("1 22 303602 150 9700 25887 "));
        assert!(musicbrainz_toc(&toc).ends_with(" 266932 288750"));
    }

    #[test]
    fn enhanced_cd_id_leaves_the_data_track_out() {
        let audio = Toc::audio(&[0, 20_000], 40_000 - super::super::toc::SESSION_GAP);
        let mut enhanced = Toc::audio(&[0, 20_000, 40_000], 90_000);
        enhanced.tracks[2].control = 0x04;
        assert_eq!(musicbrainz_id(&enhanced), musicbrainz_id(&audio));
        assert_eq!(musicbrainz_toc(&enhanced), musicbrainz_toc(&audio));
        // FreeDB counts the data track and the disc's lead-out.
        assert_eq!(freedb_id(&enhanced) & 0xFF, 3);
        assert_ne!(freedb_id(&enhanced), freedb_id(&audio));
    }

    #[test]
    fn base64_pads_with_dashes() {
        assert_eq!(mb_base64(b"Man"), "TWFu");
        assert_eq!(mb_base64(b"Ma"), "TWE-");
        assert_eq!(mb_base64(b"M"), "TQ--");
        assert_eq!(mb_base64(&[0xFB, 0xFF]), "._8-");
    }
}

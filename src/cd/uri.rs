//! Playlist locations of audio CD tracks: `cdda://D:/3?disc=<MusicBrainz disc
//! ID>`. The disc ID (optional) makes sure a saved item plays only from the
//! disc it was made from.

use std::fmt;

pub const SCHEME: &str = "cdda://";

/// A parsed `cdda://` location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CdUri {
    /// Upper-case drive letter.
    pub drive: char,
    /// 1–99.
    pub track: u8,
    /// MusicBrainz disc ID of the disc.
    pub disc: Option<String>,
}

impl CdUri {
    pub fn new(drive: char, track: u8, disc: &str) -> CdUri {
        CdUri {
            drive: drive.to_ascii_uppercase(),
            track,
            disc: Some(disc.to_string()).filter(|d| !d.is_empty()),
        }
    }
}

impl fmt::Display for CdUri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{SCHEME}{}:/{}", self.drive, self.track)?;
        if let Some(d) = &self.disc {
            write!(f, "?disc={d}")?;
        }
        Ok(())
    }
}

/// A `cdda://` location (any case).
pub fn is_cdda(s: &str) -> bool {
    s.get(..SCHEME.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(SCHEME))
}

/// Parses `cdda://D:/3`, `cdda://d:/03?disc=…`; `None` for anything else.
pub fn parse(s: &str) -> Option<CdUri> {
    if !is_cdda(s) {
        return None;
    }
    let rest = &s[SCHEME.len()..];
    let (path, query) = rest.split_once('?').unwrap_or((rest, ""));
    let mut chars = path.chars();
    let drive = chars.next().filter(char::is_ascii_alphabetic)?;
    if chars.next() != Some(':') {
        return None;
    }
    let track_text = chars.as_str().trim_start_matches(['/', '\\']);
    let track: u8 = track_text.parse().ok().filter(|n| (1..=99).contains(n))?;
    let disc = query
        .split('&')
        .find_map(|kv| kv.strip_prefix("disc="))
        .filter(|d| !d.is_empty())
        .map(str::to_string);
    Some(CdUri {
        drive: drive.to_ascii_uppercase(),
        track,
        disc,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_variants() {
        let u = CdUri::new('d', 3, "xUp1F2NkfP8s8jaeFn_Av3jNEI4-");
        let text = u.to_string();
        assert_eq!(text, "cdda://D:/3?disc=xUp1F2NkfP8s8jaeFn_Av3jNEI4-");
        assert_eq!(parse(&text), Some(u));
        let plain = parse("CDDA://e:/07").unwrap();
        assert_eq!((plain.drive, plain.track, plain.disc), ('E', 7, None));
        assert_eq!(CdUri::new('E', 7, "").to_string(), "cdda://E:/7");
        assert!(is_cdda("cdda://D:/1"));
        assert!(!is_cdda("C:\\cdda\\a.flac"));
    }

    #[test]
    fn bad_locations() {
        for s in [
            "cdda://",
            "cdda://D/3",
            "cdda://1:/3",
            "cdda://D:/0",
            "cdda://D:/100",
            "cdda://D:/x",
            "http://D:/3",
        ] {
            assert_eq!(parse(s), None, "{s}");
        }
    }
}

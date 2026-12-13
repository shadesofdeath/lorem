//! CUE sheet parser (README §9 "CUE sheet"): an external `.cue` describing
//! one or more image files. Every audio track becomes a virtual item that
//! starts at its `INDEX 01` and ends at the next track's `INDEX 01` in the
//! same file.
//!
//! Tolerant parsing: keywords are case-insensitive, values may be quoted or
//! not, unknown commands are skipped. Commands before the first `TRACK` are
//! sheet-level, later ones belong to the current track. All `REM key value`
//! lines are kept (key uppercased); the sheet's `date` / `genre` also come
//! from sheet-level `REM DATE` / `REM GENRE`. Tracks without `INDEX 01` and
//! non-audio tracks (`TRACK 02 MODE1/2352`) are skipped. A track belongs to
//! the `FILE` that is current at its `INDEX 01`, so the non-compliant layout
//! where a track's pregap (`INDEX 00`) sits at the end of the previous file
//! works too; `index00_ms` is then relative to that previous file.

use std::fmt;

/// One audio track of a [`CueFile`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CueTrack {
    pub number: u32,
    pub title: Option<String>,
    pub performer: Option<String>,
    pub songwriter: Option<String>,
    pub isrc: Option<String>,
    /// Pregap start (`INDEX 00`), if present.
    pub index00_ms: Option<u64>,
    /// Track start (`INDEX 01`).
    pub start_ms: u64,
    /// Track-level `REM` entries (key uppercased, value unquoted).
    pub rem: Vec<(String, String)>,
}

/// A `FILE` entry and the tracks that start in it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CueFile {
    /// Path as written in the sheet (usually relative to the `.cue` folder).
    pub path: String,
    /// File type as written (`WAVE`, `MP3`, …); empty when missing.
    pub file_type: String,
    pub tracks: Vec<CueTrack>,
}

/// A parsed CUE sheet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CueSheet {
    pub performer: Option<String>,
    pub title: Option<String>,
    /// From sheet-level `REM DATE`.
    pub date: Option<String>,
    /// From sheet-level `REM GENRE`.
    pub genre: Option<String>,
    /// Sheet-level `REM` entries (key uppercased, value unquoted).
    pub rem: Vec<(String, String)>,
    pub files: Vec<CueFile>,
}

/// Playable range of a track within its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackRange {
    pub number: u32,
    pub start_ms: u64,
    /// Next track's `INDEX 01` in the same file; `None` for the last track
    /// (play to the end of the file).
    pub end_ms: Option<u64>,
}

/// Why a CUE sheet could not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CueError {
    /// The sheet has no `FILE` command.
    NoFile,
    /// The sheet has no `TRACK` command.
    NoTrack,
}

/// The message in the interface language (§18).
impl fmt::Display for CueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            CueError::NoFile => crate::t!("playlist_io.cue_no_file"),
            CueError::NoTrack => crate::t!("playlist_io.cue_no_track"),
        })
    }
}

impl std::error::Error for CueError {}

/// Decodes the raw bytes of a `.cue` file: UTF-8 (with or without BOM),
/// UTF-16 LE/BE with BOM, otherwise Windows-1252. Invalid sequences become
/// U+FFFD.
pub fn decode_bytes(bytes: &[u8]) -> String {
    decode_bytes_with(bytes, |b| b.iter().map(|&c| cp1252(c)).collect())
}

/// [`decode_bytes`] with another decoder for text that is neither UTF-8 nor
/// UTF-16 with a BOM (the application passes the system's ANSI code page).
pub fn decode_bytes_with(bytes: &[u8], legacy: impl Fn(&[u8]) -> String) -> String {
    if let Some(rest) = bytes.strip_prefix(b"\xEF\xBB\xBF") {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Some(rest) = bytes.strip_prefix(b"\xFF\xFE") {
        return decode_utf16(rest, u16::from_le_bytes);
    }
    if let Some(rest) = bytes.strip_prefix(b"\xFE\xFF") {
        return decode_utf16(rest, u16::from_be_bytes);
    }
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => legacy(bytes),
    }
}

fn decode_utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> String {
    let units = bytes
        .chunks_exact(2)
        .filter_map(|pair| <[u8; 2]>::try_from(pair).ok())
        .map(unit);
    let mut out: String = char::decode_utf16(units)
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect();
    if !bytes.len().is_multiple_of(2) {
        out.push(char::REPLACEMENT_CHARACTER);
    }
    out
}

/// Windows-1252 → Unicode. The five unassigned bytes (0x81, 0x8D, 0x8F, 0x90,
/// 0x9D) map to the C1 controls of the same value, as Windows does.
fn cp1252(b: u8) -> char {
    const HIGH: [char; 32] = [
        '\u{20AC}', '\u{81}', '\u{201A}', '\u{192}', '\u{201E}', '\u{2026}', '\u{2020}',
        '\u{2021}', '\u{2C6}', '\u{2030}', '\u{160}', '\u{2039}', '\u{152}', '\u{8D}', '\u{17D}',
        '\u{8F}', '\u{90}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}',
        '\u{2014}', '\u{2DC}', '\u{2122}', '\u{161}', '\u{203A}', '\u{153}', '\u{9D}', '\u{17E}',
        '\u{178}',
    ];
    match b {
        0x80..=0x9F => HIGH
            .get(usize::from(b - 0x80))
            .copied()
            .unwrap_or(char::REPLACEMENT_CHARACTER),
        _ => char::from(b),
    }
}

/// A track while its commands are being read.
struct Pending {
    track: CueTrack,
    /// Audio track with a valid number.
    keep: bool,
    /// File index current at `INDEX 01`.
    file: Option<usize>,
}

impl Pending {
    fn new(args: &str) -> Pending {
        let mut parts = args.split_whitespace();
        let number = parts.next().and_then(|n| n.parse::<u32>().ok());
        let audio = parts
            .next()
            .is_none_or(|kind| kind.eq_ignore_ascii_case("AUDIO"));
        Pending {
            track: CueTrack {
                number: number.unwrap_or(0),
                ..CueTrack::default()
            },
            keep: number.is_some() && audio,
            file: None,
        }
    }

    fn index(&mut self, args: &str, current_file: Option<usize>) {
        let mut parts = args.split_whitespace();
        let (Some(number), Some(time)) = (parts.next(), parts.next()) else {
            return;
        };
        let (Ok(number), Some(ms)) = (number.parse::<u32>(), parse_msf(time)) else {
            return;
        };
        match number {
            0 if self.track.index00_ms.is_none() => self.track.index00_ms = Some(ms),
            1 if self.file.is_none() && current_file.is_some() => {
                self.file = current_file;
                self.track.start_ms = ms;
            }
            _ => {}
        }
    }
}

/// Parses CUE sheet text (decode bytes with [`decode_bytes`] first). Fails
/// only when there is no `FILE` or no `TRACK` command at all.
pub fn parse(text: &str) -> Result<CueSheet, CueError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut sheet = CueSheet::default();
    let mut saw_file = false;
    let mut saw_track = false;
    let mut current_file: Option<usize> = None;
    let mut pending: Option<Pending> = None;
    let sep = if text.contains('\n') { '\n' } else { '\r' };
    for raw in text.split(sep) {
        let line = raw.trim();
        let (keyword, args) = match line.split_once(char::is_whitespace) {
            Some((k, a)) => (k, a.trim()),
            None => (line, ""),
        };
        match keyword.to_ascii_uppercase().as_str() {
            "FILE" => {
                saw_file = true;
                let (path, file_type) = file_args(args);
                current_file = Some(sheet.files.len());
                sheet.files.push(CueFile {
                    path,
                    file_type,
                    tracks: Vec::new(),
                });
            }
            "TRACK" => {
                saw_track = true;
                finish(&mut sheet, pending.take());
                pending = Some(Pending::new(args));
            }
            "INDEX" => {
                if let Some(p) = pending.as_mut() {
                    p.index(args, current_file);
                }
            }
            "TITLE" => match pending.as_mut() {
                Some(p) => p.track.title = value(args),
                None => sheet.title = value(args),
            },
            "PERFORMER" => match pending.as_mut() {
                Some(p) => p.track.performer = value(args),
                None => sheet.performer = value(args),
            },
            "SONGWRITER" => {
                if let Some(p) = pending.as_mut() {
                    p.track.songwriter = value(args);
                }
            }
            "ISRC" => {
                if let Some(p) = pending.as_mut() {
                    p.track.isrc = value(args);
                }
            }
            "REM" => {
                let Some((key, val)) = rem_args(args) else {
                    continue;
                };
                match pending.as_mut() {
                    Some(p) => p.track.rem.push((key, val)),
                    None => {
                        if !val.is_empty() {
                            match key.as_str() {
                                "DATE" => sheet.date = Some(val.clone()),
                                "GENRE" => sheet.genre = Some(val.clone()),
                                _ => {}
                            }
                        }
                        sheet.rem.push((key, val));
                    }
                }
            }
            _ => {}
        }
    }
    finish(&mut sheet, pending.take());
    if !saw_file {
        return Err(CueError::NoFile);
    }
    if !saw_track {
        return Err(CueError::NoTrack);
    }
    Ok(sheet)
}

/// Start/end of every track of `file`, in sheet order. An end is only set
/// when it lies after the start, so `end - start` cannot underflow.
pub fn track_ranges(file: &CueFile) -> Vec<TrackRange> {
    file.tracks
        .iter()
        .enumerate()
        .map(|(i, t)| TrackRange {
            number: t.number,
            start_ms: t.start_ms,
            end_ms: file
                .tracks
                .get(i + 1)
                .map(|next| next.start_ms)
                .filter(|&end| end > t.start_ms),
        })
        .collect()
}

/// Stores a finished track in the file of its `INDEX 01`, if usable.
fn finish(sheet: &mut CueSheet, pending: Option<Pending>) {
    let Some(p) = pending.filter(|p| p.keep) else {
        return;
    };
    if let Some(file) = p.file.and_then(|i| sheet.files.get_mut(i)) {
        file.tracks.push(p.track);
    }
}

/// `mm:ss:ff` (75 frames per second) → milliseconds, rounded down.
fn parse_msf(s: &str) -> Option<u64> {
    let mut parts = s.split(':');
    let (m, sec, frames) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() {
        return None;
    }
    let num = |p: &str| -> Option<u64> {
        if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        p.parse().ok()
    };
    let total_s = num(m)?.checked_mul(60)?.checked_add(num(sec)?)?;
    total_s
        .checked_mul(1000)?
        .checked_add(num(frames)?.checked_mul(1000)? / 75)
}

/// Unquoted value: text between the first pair of `"`, else the trimmed text.
fn unquote(s: &str) -> &str {
    let s = s.trim();
    match s.strip_prefix('"') {
        Some(inner) => match inner.find('"') {
            Some(end) => inner.get(..end).unwrap_or(inner),
            None => inner,
        },
        None => s,
    }
}

fn value(args: &str) -> Option<String> {
    let v = unquote(args).trim();
    (!v.is_empty()).then(|| v.to_string())
}

/// `"path with spaces.flac" WAVE`, `track01.wav WAVE` or a bare path.
fn file_args(args: &str) -> (String, String) {
    if let Some(inner) = args.strip_prefix('"') {
        return match inner.split_once('"') {
            Some((path, rest)) => (
                path.to_string(),
                rest.split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_string(),
            ),
            None => (inner.trim().to_string(), String::new()),
        };
    }
    match args.rsplit_once(char::is_whitespace) {
        // A last word with a dot is part of the file name, not a type.
        Some((path, kind)) if !kind.contains('.') => (path.trim().to_string(), kind.to_string()),
        _ => (args.to_string(), String::new()),
    }
}

/// `KEY value` of a `REM` line.
fn rem_args(args: &str) -> Option<(String, String)> {
    let (key, rest) = match args.split_once(char::is_whitespace) {
        Some((k, r)) => (k, r),
        None => (args, ""),
    };
    if key.is_empty() {
        return None;
    }
    Some((key.to_ascii_uppercase(), unquote(rest).trim().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHEET: &str = r#"REM GENRE "Indie Rock"
REM DATE 2019
REM DISCID 860B640B
REM COMMENT "ExactAudioCopy v1.6"
REM REPLAYGAIN_ALBUM_GAIN -7.89 dB
REM REPLAYGAIN_ALBUM_PEAK 0.988556
PERFORMER "Northern Static"
TITLE "Low Tide Radio"
CATALOG 1234567890123
FILE "Northern Static - Low Tide Radio.flac" WAVE
  TRACK 01 AUDIO
    TITLE "Harbour Lights"
    PERFORMER "Northern Static"
    SONGWRITER "M. Velden"
    ISRC GBAAA1900001
    REM REPLAYGAIN_TRACK_GAIN -8.01 dB
    REM REPLAYGAIN_TRACK_PEAK 0.977
    INDEX 01 00:00:00
  TRACK 02 AUDIO
    TITLE "Static Bloom"
    FLAGS DCP
    INDEX 00 04:54:50
    INDEX 01 04:56:00
  TRACK 03 AUDIO
    TITLE "Paper Boats"
    PREGAP 00:02:00
    INDEX 01 08:37:37
    INDEX 02 08:40:00
"#;

    fn rem(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn parses_full_sheet() {
        let s = parse(SHEET).unwrap();
        assert_eq!(s.performer.as_deref(), Some("Northern Static"));
        assert_eq!(s.title.as_deref(), Some("Low Tide Radio"));
        assert_eq!(s.date.as_deref(), Some("2019"));
        assert_eq!(s.genre.as_deref(), Some("Indie Rock"));
        assert_eq!(
            s.rem,
            rem(&[
                ("GENRE", "Indie Rock"),
                ("DATE", "2019"),
                ("DISCID", "860B640B"),
                ("COMMENT", "ExactAudioCopy v1.6"),
                ("REPLAYGAIN_ALBUM_GAIN", "-7.89 dB"),
                ("REPLAYGAIN_ALBUM_PEAK", "0.988556"),
            ])
        );
        assert_eq!(s.files.len(), 1);
        let f = &s.files[0];
        assert_eq!(f.path, "Northern Static - Low Tide Radio.flac");
        assert_eq!(f.file_type, "WAVE");
        assert_eq!(f.tracks.len(), 3);

        let t1 = &f.tracks[0];
        assert_eq!(t1.number, 1);
        assert_eq!(t1.title.as_deref(), Some("Harbour Lights"));
        assert_eq!(t1.performer.as_deref(), Some("Northern Static"));
        assert_eq!(t1.songwriter.as_deref(), Some("M. Velden"));
        assert_eq!(t1.isrc.as_deref(), Some("GBAAA1900001"));
        assert_eq!(t1.index00_ms, None);
        assert_eq!(t1.start_ms, 0);
        assert_eq!(
            t1.rem,
            rem(&[
                ("REPLAYGAIN_TRACK_GAIN", "-8.01 dB"),
                ("REPLAYGAIN_TRACK_PEAK", "0.977")
            ])
        );

        let t2 = &f.tracks[1];
        assert_eq!(t2.number, 2);
        assert_eq!(t2.performer, None);
        assert_eq!(t2.index00_ms, Some(294_666));
        assert_eq!(t2.start_ms, 296_000);

        let t3 = &f.tracks[2];
        assert_eq!(t3.title.as_deref(), Some("Paper Boats"));
        assert_eq!(t3.start_ms, 517_493);
    }

    #[test]
    fn track_ranges_use_next_index01() {
        let s = parse(SHEET).unwrap();
        assert_eq!(
            track_ranges(&s.files[0]),
            [
                TrackRange {
                    number: 1,
                    start_ms: 0,
                    end_ms: Some(296_000)
                },
                TrackRange {
                    number: 2,
                    start_ms: 296_000,
                    end_ms: Some(517_493)
                },
                TrackRange {
                    number: 3,
                    start_ms: 517_493,
                    end_ms: None
                },
            ]
        );
        assert!(track_ranges(&CueFile::default()).is_empty());
    }

    #[test]
    fn track_ranges_never_end_before_start() {
        let file = CueFile {
            path: "x.wav".into(),
            file_type: "WAVE".into(),
            tracks: vec![
                CueTrack {
                    number: 1,
                    start_ms: 5_000,
                    ..CueTrack::default()
                },
                CueTrack {
                    number: 2,
                    start_ms: 1_000,
                    ..CueTrack::default()
                },
                CueTrack {
                    number: 3,
                    start_ms: 1_000,
                    ..CueTrack::default()
                },
            ],
        };
        let r = track_ranges(&file);
        assert_eq!(r[0].end_ms, None);
        assert_eq!(r[1].end_ms, None);
        assert_eq!(r[2].end_ms, None);
    }

    #[test]
    fn msf_conversion_rounds_down() {
        assert_eq!(parse_msf("00:00:00"), Some(0));
        assert_eq!(parse_msf("00:00:01"), Some(13));
        assert_eq!(parse_msf("00:00:74"), Some(986));
        assert_eq!(parse_msf("00:01:00"), Some(1_000));
        assert_eq!(parse_msf("01:23:37"), Some(83_493));
        assert_eq!(parse_msf("79:59:74"), Some(4_799_986));
        assert_eq!(parse_msf("120:00:00"), Some(7_200_000));
        assert_eq!(parse_msf("1:2:3"), Some(62_040));
        for bad in [
            "",
            "00:00",
            "00:00:00:00",
            "aa:00:00",
            "00:-1:00",
            "00:00:",
            " 00:00:00",
        ] {
            assert_eq!(parse_msf(bad), None, "{bad:?}");
        }
        assert_eq!(parse_msf("99999999999999999999:00:00"), None);
        assert_eq!(parse_msf("307445734561825860:00:00"), None);
    }

    #[test]
    fn unquoted_values_and_paths() {
        let s = parse(
            "PERFORMER Northern Static\nTITLE Low Tide Radio\nFILE my image file.wav WAVE\n\
             TRACK 1 AUDIO\nTITLE Paper Boats\nINDEX 1 00:00:00\n",
        )
        .unwrap();
        assert_eq!(s.performer.as_deref(), Some("Northern Static"));
        assert_eq!(s.title.as_deref(), Some("Low Tide Radio"));
        assert_eq!(s.files[0].path, "my image file.wav");
        assert_eq!(s.files[0].file_type, "WAVE");
        assert_eq!(s.files[0].tracks[0].title.as_deref(), Some("Paper Boats"));
    }

    #[test]
    fn file_argument_variants() {
        assert_eq!(
            file_args(r#""a b.flac" WAVE"#),
            ("a b.flac".into(), "WAVE".into())
        );
        assert_eq!(
            file_args(r#""a b.flac""#),
            ("a b.flac".into(), String::new())
        );
        assert_eq!(
            file_args(r#""unterminated.flac"#),
            ("unterminated.flac".into(), String::new())
        );
        assert_eq!(file_args("image.ape"), ("image.ape".into(), String::new()));
        assert_eq!(
            file_args("my song.ape"),
            ("my song.ape".into(), String::new())
        );
        assert_eq!(
            file_args("image.wv WAVE"),
            ("image.wv".into(), "WAVE".into())
        );
        assert_eq!(
            file_args(r#""C:\Music\x.flac"  FLAC "#.trim()),
            (r"C:\Music\x.flac".into(), "FLAC".into())
        );
    }

    #[test]
    fn multiple_files() {
        let s = parse(
            "FILE \"01.wav\" WAVE\n  TRACK 01 AUDIO\n    INDEX 01 00:00:00\n  TRACK 02 AUDIO\n    \
             INDEX 01 03:00:00\nFILE \"02.wav\" WAVE\n  TRACK 03 AUDIO\n    INDEX 01 00:00:00\n",
        )
        .unwrap();
        assert_eq!(s.files.len(), 2);
        assert_eq!(
            s.files[0]
                .tracks
                .iter()
                .map(|t| t.number)
                .collect::<Vec<_>>(),
            [1, 2]
        );
        assert_eq!(
            s.files[1]
                .tracks
                .iter()
                .map(|t| t.number)
                .collect::<Vec<_>>(),
            [3]
        );
        assert_eq!(track_ranges(&s.files[0])[1].end_ms, None);
        assert_eq!(track_ranges(&s.files[1])[0].end_ms, None);
    }

    #[test]
    fn pregap_in_previous_file() {
        // EAC "gaps appended to previous track" layout.
        let s = parse(
            "FILE \"01.wav\" WAVE\n  TRACK 01 AUDIO\n    TITLE \"One\"\n    INDEX 01 00:00:00\n  \
             TRACK 02 AUDIO\n    TITLE \"Two\"\n    INDEX 00 04:30:00\nFILE \"02.wav\" WAVE\n    \
             INDEX 01 00:00:00\n",
        )
        .unwrap();
        assert_eq!(s.files[0].tracks.len(), 1);
        let two = &s.files[1].tracks[0];
        assert_eq!(two.title.as_deref(), Some("Two"));
        assert_eq!(two.index00_ms, Some(270_000));
        assert_eq!(two.start_ms, 0);
        assert_eq!(track_ranges(&s.files[0])[0].end_ms, None);
    }

    #[test]
    fn tracks_without_index01_or_audio_are_skipped() {
        let s = parse(
            "FILE \"a.bin\" BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00\n\
             TRACK 02 AUDIO\nTITLE \"no index\"\nINDEX 00 01:00:00\n\
             TRACK 03 audio\nTITLE \"kept\"\nINDEX 01 02:00:00\n\
             TRACK xx AUDIO\nINDEX 01 03:00:00\n\
             TRACK 05 AUDIO\nINDEX 01 bad\n\
             TRACK 06\nINDEX 01 04:00:00\n",
        )
        .unwrap();
        let tracks = &s.files[0].tracks;
        assert_eq!(tracks.iter().map(|t| t.number).collect::<Vec<_>>(), [3, 6]);
        assert_eq!(tracks[0].title.as_deref(), Some("kept"));
    }

    #[test]
    fn first_index01_wins() {
        let s = parse("FILE a.wav WAVE\nTRACK 01 AUDIO\nINDEX 01 00:01:00\nINDEX 01 00:09:00\n")
            .unwrap();
        assert_eq!(s.files[0].tracks[0].start_ms, 1_000);
    }

    #[test]
    fn index_before_any_file_is_unusable() {
        let s = parse("TRACK 01 AUDIO\nINDEX 01 00:00:00\nFILE \"late.wav\" WAVE\n").unwrap();
        assert!(s.files[0].tracks.is_empty());
    }

    #[test]
    fn errors() {
        assert_eq!(parse(""), Err(CueError::NoFile));
        assert_eq!(parse("REM just a comment\n"), Err(CueError::NoFile));
        assert_eq!(
            parse("TRACK 01 AUDIO\nINDEX 01 00:00:00\n"),
            Err(CueError::NoFile)
        );
        assert_eq!(parse("FILE \"x.wav\" WAVE\n"), Err(CueError::NoTrack));
        assert_eq!(
            CueError::NoFile.to_string(),
            "the CUE sheet has no FILE entry"
        );
        let e: Box<dyn std::error::Error> = Box::new(CueError::NoTrack);
        assert_eq!(e.to_string(), "the CUE sheet has no TRACK entry");
    }

    #[test]
    fn tolerant_syntax() {
        let crlf = format!("\u{feff}{}", SHEET.replace('\n', "\r\n"));
        assert_eq!(parse(&crlf), parse(SHEET));
        assert_eq!(parse(&SHEET.replace('\n', "\r")), parse(SHEET));
        let s = parse(
            "\n   rem date 1999\n\tperformer \"lower\"\nfile x.wav wave\n\ttrack 01 audio\n\t\
             index 01 00:00:00\n\n  unknown command here\n",
        )
        .unwrap();
        assert_eq!(s.date.as_deref(), Some("1999"));
        assert_eq!(s.rem, rem(&[("DATE", "1999")]));
        assert_eq!(s.performer.as_deref(), Some("lower"));
        assert_eq!(s.files[0].file_type, "wave");
        assert_eq!(s.files[0].tracks.len(), 1);
    }

    #[test]
    fn rem_edge_cases() {
        let s = parse(
            "REM\nREM FLAG\nREM GENRE \"\"\nREM DATE \"2001\" trailing\nFILE a.wav WAVE\n\
             TRACK 01 AUDIO\nREM DATE 1980\nINDEX 01 00:00:00\n",
        )
        .unwrap();
        assert_eq!(s.rem, rem(&[("FLAG", ""), ("GENRE", ""), ("DATE", "2001")]));
        assert_eq!(s.genre, None);
        assert_eq!(s.date.as_deref(), Some("2001"));
        // Track-level REM DATE stays with the track.
        assert_eq!(s.files[0].tracks[0].rem, rem(&[("DATE", "1980")]));
    }

    #[test]
    fn empty_quoted_values_are_none() {
        let s =
            parse("TITLE \"\"\nFILE a.wav WAVE\nTRACK 01 AUDIO\nTITLE \"  \"\nINDEX 01 00:00:00\n")
                .unwrap();
        assert_eq!(s.title, None);
        assert_eq!(s.files[0].tracks[0].title, None);
    }

    #[test]
    fn decode_utf8_with_and_without_bom() {
        assert_eq!(decode_bytes("TITLE \"Çığ\"".as_bytes()), "TITLE \"Çığ\"");
        let mut bom = vec![0xEF, 0xBB, 0xBF];
        bom.extend_from_slice("Müzik".as_bytes());
        assert_eq!(decode_bytes(&bom), "Müzik");
        assert_eq!(decode_bytes(b""), "");
        assert_eq!(decode_bytes(b"\xEF\xBB\xBFbad \xFF"), "bad \u{FFFD}");
    }

    #[test]
    fn decode_utf16_with_bom() {
        let text = "TITLE \"Ünlü ♪ 𝄞\"";
        let mut le = vec![0xFF, 0xFE];
        let mut be = vec![0xFE, 0xFF];
        for unit in text.encode_utf16() {
            le.extend_from_slice(&unit.to_le_bytes());
            be.extend_from_slice(&unit.to_be_bytes());
        }
        assert_eq!(decode_bytes(&le), text);
        assert_eq!(decode_bytes(&be), text);
        le.push(0x41);
        assert_eq!(decode_bytes(&le), format!("{text}\u{FFFD}"));
        // Unpaired surrogate.
        assert_eq!(
            decode_bytes(&[0xFF, 0xFE, 0x00, 0xD8, 0x41, 0x00]),
            "\u{FFFD}A"
        );
    }

    #[test]
    fn legacy_decoder_is_used_only_without_unicode() {
        let upper = |b: &[u8]| String::from_utf8_lossy(b).to_uppercase();
        // Neither UTF-8 nor UTF-16: the given decoder.
        assert_eq!(decode_bytes_with(b"ab\xFF", upper), "AB\u{FFFD}");
        // Unicode text never reaches it.
        assert_eq!(decode_bytes_with("ça".as_bytes(), upper), "ça");
        assert_eq!(decode_bytes_with(b"\xEF\xBB\xBFab", upper), "ab");
        assert_eq!(decode_bytes_with(&[0xFF, 0xFE, b'a', 0], upper), "a");
    }

    #[test]
    fn decode_windows_1252_fallback() {
        assert_eq!(decode_bytes(b"Caf\xE9"), "Café");
        assert_eq!(
            decode_bytes(b"\x93quoted\x94 \x96 \x80 \x85"),
            "“quoted” – € …"
        );
        assert_eq!(decode_bytes(b"\x8A\x8C\x8E\x9A\x9C\x9E\x9F"), "ŠŒŽšœžŸ");
        assert_eq!(decode_bytes(b"\x99\x92\x91\x97\x98\x9B\x8B"), "™’‘—˜›‹");
        assert_eq!(
            decode_bytes(b"\x81\x8D\x8F\x90\x9D"),
            "\u{81}\u{8D}\u{8F}\u{90}\u{9D}"
        );
        assert_eq!(decode_bytes(b"\xA0\xFF"), "\u{A0}ÿ");
        // A sheet in Windows-1252 parses after decoding.
        let s = parse(&decode_bytes(
            b"TITLE \"Caf\xE9 \x96 Live\"\nFILE \"Caf\xE9.wav\" WAVE\nTRACK 01 AUDIO\nINDEX 01 00:00:00\n",
        ))
        .unwrap();
        assert_eq!(s.title.as_deref(), Some("Café – Live"));
        assert_eq!(s.files[0].path, "Café.wav");
    }
}

//! The table of contents of an audio CD: track starts as LBAs (sector 0 is
//! MSF 00:02:00, the end of the standard 2-second pregap of track 1), the
//! lead-out, which tracks hold audio and where the audio session ends on an
//! Enhanced CD (audio session, then a data track in a second session).
//!
//! The parsers read the buffers `IOCTL_CDROM_READ_TOC_EX` fills: the TOC
//! (format 0) in LBA or MSF form and the session data (format 1). Each entry is
//! a `TRACK_DATA` of 8 bytes: reserved, ADR (high nibble) and CONTROL (low
//! nibble), track number, reserved and a 4-byte address (LBA big-endian, or
//! 0/M/S/F).

use super::{SECTORS_PER_SECOND, SECTOR_FRAMES};
use std::fmt;

/// Track number of the lead-out entry.
pub const LEADOUT_TRACK: u8 = 0xAA;

/// Sectors between the end of the audio session and the start of the next
/// session on an Enhanced CD (lead-out 6750 + lead-in 4500 + pregap 150): the
/// audio session's lead-out is the data track's start minus this.
pub const SESSION_GAP: u32 = 11_400;

/// The 2-second (150-sector) offset between LBA and the absolute addresses of
/// MSF, the MusicBrainz disc ID and FreeDB.
pub const LEAD_IN: u32 = 150;

/// CONTROL bit: the track holds data, not audio.
const CONTROL_DATA: u8 = 0x04;
/// CONTROL bit: digital copy permitted.
const CONTROL_COPY: u8 = 0x02;
/// CONTROL bit: audio recorded with pre-emphasis.
const CONTROL_EMPHASIS: u8 = 0x01;

/// One TOC entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TocTrack {
    /// 1–99.
    pub number: u8,
    /// First sector (LBA).
    pub start: u32,
    /// The CONTROL nibble.
    pub control: u8,
}

impl TocTrack {
    pub fn is_audio(&self) -> bool {
        self.control & CONTROL_DATA == 0
    }

    pub fn pre_emphasis(&self) -> bool {
        self.control & CONTROL_EMPHASIS != 0
    }

    pub fn copy_permitted(&self) -> bool {
        self.control & CONTROL_COPY != 0
    }
}

/// A disc's table of contents.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Toc {
    /// First and last track numbers.
    pub first: u8,
    pub last: u8,
    /// The tracks in order (`first..=last`).
    pub tracks: Vec<TocTrack>,
    /// Lead-out LBA: one past the disc's last sector.
    pub leadout: u32,
    /// First LBA of the last session when the disc has more than one (from
    /// the session data); `None` for a single-session disc or when unknown.
    pub last_session_start: Option<u32>,
}

/// Why a TOC buffer cannot be used.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TocError(pub String);

impl fmt::Display for TocError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TocError {}

fn bad(what: &str) -> TocError {
    TocError(format!("invalid table of contents: {what}"))
}

impl Toc {
    /// An audio-only disc: tracks 1.. starting at `starts`, ending at `leadout`.
    pub fn audio(starts: &[u32], leadout: u32) -> Toc {
        let tracks: Vec<TocTrack> = starts
            .iter()
            .enumerate()
            .map(|(i, &start)| TocTrack {
                number: u8::try_from(i + 1).unwrap_or(99),
                start,
                control: 0,
            })
            .collect();
        Toc {
            first: 1,
            last: tracks.last().map_or(0, |t| t.number),
            tracks,
            leadout,
            last_session_start: None,
        }
    }

    pub fn track(&self, number: u8) -> Option<&TocTrack> {
        self.tracks.iter().find(|t| t.number == number)
    }

    /// The tracks of the audio area: audio tracks before the last session's
    /// data (an Enhanced CD's data track is left out).
    pub fn audio_tracks(&self) -> impl Iterator<Item = &TocTrack> + '_ {
        let end = self.audio_leadout();
        self.tracks
            .iter()
            .filter(move |t| t.is_audio() && t.start < end)
    }

    /// Number of playable audio tracks.
    pub fn audio_count(&self) -> usize {
        self.audio_tracks().count()
    }

    /// The first data track that follows every audio track (an Enhanced CD's
    /// second session), if any.
    fn trailing_data(&self) -> Option<&TocTrack> {
        let last_audio = self.tracks.iter().rposition(|t| t.is_audio())?;
        self.tracks[last_audio + 1..].iter().find(|t| !t.is_audio())
    }

    /// One past the last sector of the audio area: the disc's lead-out, or on
    /// an Enhanced CD the audio session's lead-out (the last session's start,
    /// else the trailing data track's start, minus [`SESSION_GAP`]).
    pub fn audio_leadout(&self) -> u32 {
        let next_session = self
            .last_session_start
            .filter(|&s| s > SESSION_GAP && s < self.leadout)
            .or_else(|| {
                self.trailing_data()
                    .map(|t| t.start)
                    .filter(|&s| s > SESSION_GAP)
            });
        match next_session {
            Some(s) => s - SESSION_GAP,
            None => self.leadout,
        }
    }

    /// Whether the disc has a data track after its audio (Enhanced CD).
    pub fn is_enhanced(&self) -> bool {
        self.audio_leadout() < self.leadout
    }

    /// The sectors of track `number`: from its start up to the next track's
    /// start (so a pregap belongs to the track before it), the last audio
    /// track up to the audio lead-out. `None` for data tracks and unknown
    /// numbers.
    pub fn span(&self, number: u8) -> Option<(u32, u32)> {
        let i = self.tracks.iter().position(|t| t.number == number)?;
        let t = self.tracks[i];
        let audio_end = self.audio_leadout();
        if !t.is_audio() || t.start >= audio_end {
            return None;
        }
        let end = self
            .tracks
            .get(i + 1)
            .map_or(audio_end, |n| n.start.min(audio_end));
        (end > t.start).then_some((t.start, end))
    }

    /// Length of track `number` in sectors (0 when it is not an audio track).
    pub fn sectors(&self, number: u8) -> u32 {
        self.span(number).map_or(0, |(a, b)| b - a)
    }

    /// Length of track `number` in milliseconds.
    pub fn duration_ms(&self, number: u8) -> u64 {
        sectors_to_ms(self.sectors(number))
    }

    /// Length of track `number` in sample frames.
    pub fn frames(&self, number: u8) -> u64 {
        u64::from(self.sectors(number)) * SECTOR_FRAMES as u64
    }

    /// Sectors of audio before the first track ("hidden track one audio"),
    /// which is neither played nor ripped; 0 when track 1 starts at LBA 0.
    pub fn hidden_track_one(&self) -> u32 {
        match self.tracks.first() {
            Some(t) if t.is_audio() && t.number == 1 => t.start,
            _ => 0,
        }
    }

    /// The last audio track's number (0 when there is none).
    pub fn last_audio(&self) -> u8 {
        self.audio_tracks().last().map_or(0, |t| t.number)
    }

    /// Checks the order and range of the entries.
    pub fn validate(&self) -> Result<(), TocError> {
        if self.first == 0 || self.last > 99 || self.first > self.last {
            return Err(bad("track numbers"));
        }
        if self.tracks.len() != usize::from(self.last - self.first) + 1 {
            return Err(bad("track count"));
        }
        let mut prev: Option<u32> = None;
        for (i, t) in self.tracks.iter().enumerate() {
            if usize::from(t.number) != usize::from(self.first) + i {
                return Err(bad("track order"));
            }
            if prev.is_some_and(|p| t.start <= p) {
                return Err(bad("track addresses"));
            }
            prev = Some(t.start);
        }
        if prev.is_some_and(|p| self.leadout <= p) {
            return Err(bad("lead-out"));
        }
        Ok(())
    }
}

/// Milliseconds of `sectors` (75 per second).
pub fn sectors_to_ms(sectors: u32) -> u64 {
    u64::from(sectors) * 1000 / u64::from(SECTORS_PER_SECOND)
}

/// `M:SS.FF` of an LBA-relative length or position in sectors.
pub fn msf_text(sectors: u32) -> String {
    let frames = sectors % SECTORS_PER_SECOND;
    let seconds = sectors / SECTORS_PER_SECOND;
    format!("{}:{:02}.{frames:02}", seconds / 60, seconds % 60)
}

/// The address of a `TRACK_DATA`: a big-endian LBA, or in MSF form 0/M/S/F
/// (absolute, so 150 sectors more than the LBA).
fn address(b: &[u8], msf: bool) -> Result<u32, TocError> {
    let a: [u8; 4] = b.try_into().map_err(|_| bad("short entry"))?;
    if !msf {
        return Ok(u32::from_be_bytes(a));
    }
    let (m, s, f) = (u32::from(a[1]), u32::from(a[2]), u32::from(a[3]));
    if s >= 60 || f >= SECTORS_PER_SECOND {
        return Err(bad("MSF address"));
    }
    ((m * 60 + s) * SECTORS_PER_SECOND + f)
        .checked_sub(LEAD_IN)
        .ok_or_else(|| bad("MSF address before the lead-in end"))
}

/// The `TRACK_DATA` entries of a TOC-style buffer (after its 4-byte header).
fn entries(buf: &[u8]) -> Result<&[u8], TocError> {
    if buf.len() < 4 {
        return Err(bad("short buffer"));
    }
    let length = usize::from(u16::from_be_bytes([buf[0], buf[1]]));
    // The length counts the bytes after the length field itself.
    let end = (length + 2).min(buf.len());
    if end < 4 {
        return Err(bad("length"));
    }
    Ok(&buf[4..end])
}

/// Parses a `CDROM_TOC` (READ_TOC_EX format 0) in LBA (`msf == false`) or MSF
/// form. Needs the lead-out entry; the result is validated.
pub fn parse_toc(buf: &[u8], msf: bool) -> Result<Toc, TocError> {
    let body = entries(buf)?;
    let (first, last) = (buf[2], buf[3]);
    let mut tracks = Vec::new();
    let mut leadout = None;
    for e in body.chunks_exact(8) {
        let control = e[1] & 0x0F;
        let number = e[2];
        let start = address(&e[4..8], msf)?;
        if number == LEADOUT_TRACK {
            leadout = Some(start);
            break;
        }
        if !(1..=99).contains(&number) {
            return Err(bad("track number"));
        }
        tracks.push(TocTrack {
            number,
            start,
            control,
        });
    }
    let toc = Toc {
        first,
        last,
        tracks,
        leadout: leadout.ok_or_else(|| bad("no lead-out"))?,
        last_session_start: None,
    };
    toc.validate()?;
    Ok(toc)
}

/// Parses a `CDROM_TOC_SESSION_DATA` (READ_TOC_EX format 1, LBA form): the
/// first and last complete session and the start of the last session's first
/// track.
pub fn parse_session(buf: &[u8]) -> Result<(u8, u8, u32), TocError> {
    let body = entries(buf)?;
    let e = body.get(..8).ok_or_else(|| bad("short session data"))?;
    let start = address(&e[4..8], false)?;
    Ok((buf[2], buf[3], start))
}

/// The two buffers as a drive returns them for `toc` (LBA form), for tests and
/// the mock drive.
pub fn raw_toc(toc: &Toc) -> Vec<u8> {
    let mut body = Vec::new();
    let entry = |body: &mut Vec<u8>, control: u8, number: u8, lba: u32| {
        body.extend_from_slice(&[0, 0x10 | (control & 0x0F), number, 0]);
        body.extend_from_slice(&lba.to_be_bytes());
    };
    for t in &toc.tracks {
        entry(&mut body, t.control, t.number, t.start);
    }
    entry(&mut body, 0, LEADOUT_TRACK, toc.leadout);
    let length = u16::try_from(body.len() + 2).unwrap_or(u16::MAX);
    let mut out = length.to_be_bytes().to_vec();
    out.extend_from_slice(&[toc.first, toc.last]);
    out.extend_from_slice(&body);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Toc {
        Toc::audio(&[0, 15_000, 33_000], 52_000)
    }

    #[test]
    fn raw_lba_buffer_round_trips() {
        let toc = sample();
        let raw = raw_toc(&toc);
        assert_eq!(raw.len(), 4 + 4 * 8);
        assert_eq!(&raw[..4], &[0, 34, 1, 3]);
        assert_eq!(parse_toc(&raw, false).unwrap(), toc);
    }

    #[test]
    fn msf_addresses_are_absolute() {
        // Track 1 at 00:02:00 (LBA 0), track 2 at 03:22:00, lead-out 11:35:25.
        let mut raw = vec![0, 26, 1, 2];
        raw.extend_from_slice(&[0, 0x10, 1, 0, 0, 0, 2, 0]);
        raw.extend_from_slice(&[0, 0x10, 2, 0, 0, 3, 22, 0]);
        raw.extend_from_slice(&[0, 0x10, 0xAA, 0, 0, 11, 35, 25]);
        let toc = parse_toc(&raw, true).unwrap();
        assert_eq!(toc.tracks[0].start, 0);
        assert_eq!(toc.tracks[1].start, (3 * 60 + 22) * 75 - 150);
        assert_eq!(toc.leadout, (11 * 60 + 35) * 75 + 25 - 150);
    }

    #[test]
    fn broken_buffers_are_rejected() {
        assert!(parse_toc(&[], false).is_err());
        assert!(parse_toc(&[0, 2, 1, 1], false).is_err(), "no lead-out");
        let mut raw = raw_toc(&sample());
        // Track 2 before track 1.
        raw[4 + 8 + 4..4 + 8 + 8].copy_from_slice(&0u32.to_be_bytes());
        assert!(parse_toc(&raw, false).is_err());
        // Bad MSF seconds.
        let mut raw = vec![0, 18, 1, 1];
        raw.extend_from_slice(&[0, 0x10, 1, 0, 0, 0, 61, 0]);
        raw.extend_from_slice(&[0, 0x10, 0xAA, 0, 0, 5, 0, 0]);
        assert!(parse_toc(&raw, true).is_err());
        // A length larger than the buffer is cut to the buffer.
        let mut raw = raw_toc(&sample());
        raw[1] = 200;
        assert_eq!(parse_toc(&raw, false).unwrap(), sample());
    }

    #[test]
    fn spans_give_pregaps_to_the_track_before() {
        let toc = sample();
        assert_eq!(toc.span(1), Some((0, 15_000)));
        assert_eq!(toc.span(3), Some((33_000, 52_000)));
        assert_eq!(toc.span(4), None);
        assert_eq!(toc.duration_ms(1), 200_000);
        assert_eq!(toc.frames(2), 18_000 * 588);
        assert_eq!(toc.hidden_track_one(), 0);
        assert!(!toc.is_enhanced());
        assert_eq!(toc.audio_count(), 3);
    }

    #[test]
    fn enhanced_cd_ends_the_audio_before_the_session_gap() {
        let mut toc = Toc::audio(&[0, 20_000, 40_000], 90_000);
        toc.tracks[2].control = CONTROL_DATA;
        assert!(toc.is_enhanced());
        assert_eq!(toc.audio_leadout(), 40_000 - SESSION_GAP);
        assert_eq!(toc.span(2), Some((20_000, 40_000 - SESSION_GAP)));
        assert_eq!(toc.span(3), None);
        assert_eq!(toc.audio_count(), 2);
        assert_eq!(toc.last_audio(), 2);
        // The session data wins over the guess.
        toc.last_session_start = Some(41_000);
        assert_eq!(toc.audio_leadout(), 41_000 - SESSION_GAP);
    }

    #[test]
    fn mixed_mode_data_track_one_is_skipped() {
        let mut toc = Toc::audio(&[0, 30_000, 45_000], 60_000);
        toc.tracks[0].control = CONTROL_DATA;
        assert!(!toc.is_enhanced());
        assert_eq!(toc.span(1), None);
        assert_eq!(toc.span(2), Some((30_000, 45_000)));
        assert_eq!(toc.audio_count(), 2);
        assert_eq!(toc.hidden_track_one(), 0);
    }

    #[test]
    fn hidden_track_one_and_control_bits() {
        let mut toc = Toc::audio(&[3_000, 20_000], 40_000);
        toc.tracks[0].control = CONTROL_EMPHASIS | CONTROL_COPY;
        assert_eq!(toc.hidden_track_one(), 3_000);
        assert!(toc.tracks[0].pre_emphasis() && toc.tracks[0].copy_permitted());
        assert!(!toc.tracks[1].pre_emphasis());
    }

    #[test]
    fn session_data_is_read() {
        let raw = [0, 10, 1, 2, 0, 0x14, 3, 0, 0, 0, 0x9C, 0x40];
        assert_eq!(parse_session(&raw).unwrap(), (1, 2, 40_000));
        assert!(parse_session(&[0, 2, 1, 1]).is_err());
    }

    #[test]
    fn msf_text_reads_like_a_cue_sheet() {
        assert_eq!(msf_text(0), "0:00.00");
        assert_eq!(msf_text(75 * 61 + 7), "1:01.07");
    }
}

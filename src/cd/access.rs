//! The discs Lorem plays and rips: one [`Session`] per drive letter (the open
//! drive, its TOC, CD-Text and disc ID), shared by the playback decoders and
//! the ripper so that their reads take turns. A session is made on first use
//! and dropped when Windows reports a media change for its drive (or a read
//! finds the disc gone).
//!
//! The read offset correction comes from `[cd]`: `read_offset` for every
//! drive, `drive_offsets` entries (`"<model or letter>=<offset>"`) for single
//! drives.

use super::cdtext::CdText;
use super::decoder::CdDecoder;
use super::drive::{CdDrive, CdError, DriveOpener, SystemOpener};
use super::toc::Toc;
use super::uri::CdUri;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// A disc in a drive.
pub struct Session {
    pub letter: char,
    /// The drive's vendor and product (may be empty).
    pub model: String,
    pub toc: Toc,
    pub cd_text: CdText,
    /// MusicBrainz disc ID.
    pub disc_id: String,
    drive: Mutex<Box<dyn CdDrive>>,
}

impl Session {
    /// Reads the TOC and CD-Text of `drive`'s disc.
    pub fn read(mut drive: Box<dyn CdDrive>) -> Result<Session, CdError> {
        let toc = drive.read_toc()?;
        if toc.audio_count() == 0 {
            return Err(CdError::NoAudio);
        }
        let cd_text = drive.read_cd_text();
        Ok(Session {
            letter: drive.letter().to_ascii_uppercase(),
            model: drive.model().trim().to_string(),
            disc_id: super::discid::musicbrainz_id(&toc),
            toc,
            cd_text,
            drive: Mutex::new(drive),
        })
    }

    /// Runs `f` with the drive, alone.
    pub fn with_drive<R>(&self, f: impl FnOnce(&mut dyn CdDrive) -> R) -> R {
        let mut d = self.drive.lock().unwrap_or_else(PoisonError::into_inner);
        f(d.as_mut())
    }
}

/// The read offset corrections.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Offsets {
    /// For every drive without an entry.
    pub default: i32,
    /// (drive model or `D:`, offset).
    pub drives: Vec<(String, i32)>,
}

/// Largest read offset correction accepted, in samples.
pub const MAX_OFFSET: i32 = 3_000;

impl Offsets {
    /// From the `[cd]` keys; entries that do not parse are left out.
    pub fn from_settings(default: i32, entries: &[String]) -> Offsets {
        Offsets {
            default: default.clamp(-MAX_OFFSET, MAX_OFFSET),
            drives: entries.iter().filter_map(|e| parse_entry(e)).collect(),
        }
    }

    /// The offset of the drive `letter` with `model`: an entry for the model
    /// (case and spacing ignored), else for the letter, else the default.
    pub fn for_drive(&self, letter: char, model: &str) -> i32 {
        let key = normalize(model);
        let by_model = (!key.is_empty())
            .then(|| self.drives.iter().find(|(k, _)| normalize(k) == key))
            .flatten();
        let by_letter = || self.drives.iter().find(|(k, _)| is_letter_key(k, letter));
        by_model
            .or_else(by_letter)
            .map_or(self.default, |(_, o)| *o)
    }
}

fn normalize(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_uppercase()
}

fn is_letter_key(key: &str, letter: char) -> bool {
    let k = key.trim();
    let mut c = k.chars();
    matches!((c.next(), c.next(), c.next()), (Some(l), Some(':'), None) if l.eq_ignore_ascii_case(&letter))
}

/// Parses a `drive_offsets` entry: `HL-DT-ST DVDRAM GH24NSD1=+6`, `E:=-30`.
pub fn parse_entry(entry: &str) -> Option<(String, i32)> {
    let (key, value) = entry.rsplit_once('=')?;
    let key = key.trim();
    let value: i32 = value.trim().trim_start_matches('+').parse().ok()?;
    (!key.is_empty() && value.abs() <= MAX_OFFSET).then(|| (key.to_string(), value))
}

/// The `drive_offsets` entry for `key` with `offset`.
pub fn format_entry(key: &str, offset: i32) -> String {
    format!("{key}={offset:+}")
}

/// Every drive's session.
pub struct CdAccess {
    opener: Box<dyn DriveOpener>,
    sessions: Mutex<HashMap<char, Arc<Session>>>,
    offsets: Mutex<Offsets>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl CdAccess {
    pub fn new(opener: Box<dyn DriveOpener>) -> CdAccess {
        CdAccess {
            opener,
            sessions: Mutex::new(HashMap::new()),
            offsets: Mutex::new(Offsets::default()),
        }
    }

    /// The system's drives.
    pub fn system() -> CdAccess {
        CdAccess::new(Box::new(SystemOpener))
    }

    pub fn set_offsets(&self, offsets: Offsets) {
        *lock(&self.offsets) = offsets;
    }

    /// The read offset correction for `session`'s drive.
    pub fn offset(&self, session: &Session) -> i32 {
        lock(&self.offsets).for_drive(session.letter, &session.model)
    }

    /// The disc in drive `letter`: the known session, else the drive opened
    /// and its TOC read (blocking: call off the UI thread).
    pub fn session(&self, letter: char) -> Result<Arc<Session>, CdError> {
        let letter = letter.to_ascii_uppercase();
        if let Some(s) = lock(&self.sessions).get(&letter) {
            return Ok(s.clone());
        }
        let drive = self.opener.open(letter)?;
        let session = Arc::new(Session::read(drive)?);
        lock(&self.sessions).insert(letter, session.clone());
        Ok(session)
    }

    /// Forgets the session of `letter` (media changed): the next use reads
    /// the disc again.
    pub fn forget(&self, letter: char) {
        lock(&self.sessions).remove(&letter.to_ascii_uppercase());
    }

    /// A fresh session for `letter` (the disc read again).
    pub fn refresh(&self, letter: char) -> Result<Arc<Session>, CdError> {
        self.forget(letter);
        self.session(letter)
    }

    /// A decoder for the track `uri` names. With a disc ID in `uri`, the disc
    /// is read again once when the known session holds another disc;
    /// [`CdError::OtherDisc`] if it still does not match.
    pub fn open_track(&self, uri: &CdUri) -> Result<CdDecoder, CdError> {
        let mut session = self.session(uri.drive)?;
        if let Some(want) = &uri.disc {
            if *want != session.disc_id {
                session = self.refresh(uri.drive)?;
                if *want != session.disc_id {
                    return Err(CdError::OtherDisc);
                }
            }
        }
        let offset = self.offset(&session);
        CdDecoder::new(session, uri.track, offset)
    }
}

#[cfg(test)]
mod tests {
    use super::super::drive::{MockDisc, MockDrive, MockOpener};
    use super::*;

    #[test]
    fn offsets_by_model_then_letter() {
        let o = Offsets::from_settings(
            6,
            &[
                "PLEXTOR  dvdr px-716a = +30".into(),
                "e:=-12".into(),
                "broken".into(),
                "X=9999".into(),
            ],
        );
        assert_eq!(o.drives.len(), 2);
        assert_eq!(o.for_drive('D', "PLEXTOR DVDR PX-716A"), 30);
        assert_eq!(o.for_drive('E', "Other"), -12);
        assert_eq!(o.for_drive('F', ""), 6);
        assert_eq!(parse_entry("E:=+6"), Some(("E:".into(), 6)));
        assert_eq!(format_entry("E:", 6), "E:=+6");
        assert_eq!(format_entry("M", -48), "M=-48");
    }

    #[test]
    fn sessions_are_kept_until_forgotten() {
        let drive = MockDrive::new('D', Some(MockDisc::demo()));
        let access = CdAccess::new(Box::new(MockOpener {
            drives: vec![drive.clone()],
        }));
        let a = access.session('d').unwrap();
        let b = access.session('D').unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(a.cd_text.album.title, "Low Tide Radio");
        assert_eq!(a.model, "LOREM MOCK-DRIVE");
        access.forget('D');
        let c = access.session('D').unwrap();
        assert!(!Arc::ptr_eq(&a, &c));
        assert!(access.session('Q').is_err());
    }

    #[test]
    fn data_only_and_empty_drives() {
        let mut disc = MockDisc::new(&[100], 1);
        disc.toc.tracks[0].control = 0x04;
        let access = CdAccess::new(Box::new(MockOpener {
            drives: vec![MockDrive::new('D', Some(disc)), MockDrive::new('E', None)],
        }));
        assert!(matches!(access.session('D'), Err(CdError::NoAudio)));
        assert!(matches!(access.session('E'), Err(CdError::NoDisc)));
    }

    #[test]
    fn tracks_open_only_from_their_disc() {
        let disc = MockDisc::demo();
        let id = super::super::discid::musicbrainz_id(&disc.toc);
        let access = CdAccess::new(Box::new(MockOpener {
            drives: vec![MockDrive::new('D', Some(disc))],
        }));
        assert!(access.open_track(&CdUri::new('D', 2, &id)).is_ok());
        assert!(access.open_track(&CdUri::new('D', 2, "")).is_ok());
        assert!(matches!(
            access.open_track(&CdUri::new('D', 2, "other-disc")),
            Err(CdError::OtherDisc)
        ));
        assert!(matches!(
            access.open_track(&CdUri::new('D', 9, &id)),
            Err(CdError::NoTrack(9))
        ));
    }
}

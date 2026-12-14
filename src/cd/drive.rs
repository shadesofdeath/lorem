//! The optical drive behind a trait: [`CdDrive`] reads the TOC, the CD-Text
//! and raw CD-DA sectors. [`SystemDrive`] goes through `IOCTL_CDROM_*`
//! ([`crate::sys::cdrom`]); [`MockDrive`] serves a synthetic disc (a TOC and
//! generated PCM) for the tests, the snapshots and every development run, and
//! can be told to fail or corrupt reads.

use super::cdtext::{self, CdText};
use super::toc::Toc;
use super::{SECTOR_BYTES, SECTOR_FRAMES};
use std::collections::HashMap;
use std::fmt;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

/// Bytes of C2 error pointers per sector (one bit per audio byte).
pub const C2_BYTES: usize = 294;

/// Why a drive operation failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CdError {
    /// The drive cannot be opened (no such drive, access denied).
    Open(String),
    /// No disc, or the tray is open.
    NoDisc,
    /// The disc has no audio tracks.
    NoAudio,
    /// The disc in the drive is not the one the playlist item came from.
    OtherDisc,
    /// The track number is not an audio track of the disc.
    NoTrack(u8),
    /// A sector read failed.
    Read {
        lba: u32,
        message: String,
    },
    /// The drive cannot return C2 error pointers.
    NoC2,
    Cancelled,
}

impl fmt::Display for CdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            CdError::Open(e) => crate::t!("cd.error.open", error = e),
            CdError::NoDisc => crate::t!("cd.error.no_disc").to_string(),
            CdError::NoAudio => crate::t!("cd.error.no_audio").to_string(),
            CdError::OtherDisc => crate::t!("cd.error.other_disc").to_string(),
            CdError::NoTrack(n) => crate::t!("cd.error.no_track", track = n),
            CdError::Read { lba, message } => {
                crate::t!("cd.error.read", sector = lba, error = message)
            }
            CdError::NoC2 => crate::t!("cd.error.no_c2").to_string(),
            CdError::Cancelled => crate::t!("cd.error.cancelled").to_string(),
        };
        f.write_str(&text)
    }
}

impl std::error::Error for CdError {}

/// An audio CD drive.
pub trait CdDrive: Send {
    /// The drive letter (`D`).
    fn letter(&self) -> char;

    /// Vendor and product (`HL-DT-ST DVDRAM GH24NSD1`), empty when unknown:
    /// for the rip log and the per-drive read offsets.
    fn model(&self) -> String;

    /// The table of contents (with the last session's start when the disc has
    /// several).
    fn read_toc(&mut self) -> Result<Toc, CdError>;

    /// The CD-Text; empty when the disc or the drive has none.
    fn read_cd_text(&mut self) -> CdText;

    /// Reads `count` CD-DA sectors from `lba` into `out` (`count` × 2352
    /// bytes, little-endian 16-bit stereo). With `c2`, also the C2 error
    /// pointers (`count` × [`C2_BYTES`]); [`CdError::NoC2`] when the drive
    /// cannot give them.
    fn read_sectors(
        &mut self,
        lba: u32,
        count: u32,
        out: &mut [u8],
        c2: Option<&mut [u8]>,
    ) -> Result<(), CdError>;
}

/// Opens drives by letter: the system's, or mocks in tests.
pub trait DriveOpener: Send + Sync {
    fn open(&self, letter: char) -> Result<Box<dyn CdDrive>, CdError>;
}

/// The system's drives ([`SystemDrive`]).
pub struct SystemOpener;

impl DriveOpener for SystemOpener {
    fn open(&self, letter: char) -> Result<Box<dyn CdDrive>, CdError> {
        Ok(Box::new(SystemDrive::open(letter)?))
    }
}

/// A real drive through `IOCTL_CDROM_*`. Only reached when the user plays or
/// rips a disc; test builds refuse to open one ([`crate::sys::cdrom::Device`]).
pub struct SystemDrive {
    letter: char,
    device: crate::sys::cdrom::Device,
}

impl SystemDrive {
    pub fn open(letter: char) -> Result<SystemDrive, CdError> {
        let device =
            crate::sys::cdrom::Device::open(letter).map_err(|e| CdError::Open(e.to_string()))?;
        Ok(SystemDrive { letter, device })
    }
}

impl CdDrive for SystemDrive {
    fn letter(&self) -> char {
        self.letter
    }

    fn model(&self) -> String {
        self.device.model()
    }

    fn read_toc(&mut self) -> Result<Toc, CdError> {
        let raw = self.device.read_toc().map_err(|_| CdError::NoDisc)?;
        let mut toc = super::toc::parse_toc(&raw, false).map_err(|_| CdError::NoDisc)?;
        if let Ok(session) = self.device.read_session() {
            if let Ok((_, last, start)) = super::toc::parse_session(&session) {
                if last > 1 {
                    toc.last_session_start = Some(start);
                }
            }
        }
        Ok(toc)
    }

    fn read_cd_text(&mut self) -> CdText {
        match self.device.read_cd_text() {
            Ok(raw) => cdtext::parse(&raw),
            Err(_) => CdText::default(),
        }
    }

    fn read_sectors(
        &mut self,
        lba: u32,
        count: u32,
        out: &mut [u8],
        c2: Option<&mut [u8]>,
    ) -> Result<(), CdError> {
        let with_c2 = c2.is_some();
        let result = match c2 {
            Some(c2) => self.device.read_cdda_c2(lba, count, out, c2),
            None => self.device.read_cdda(lba, count, out),
        };
        result.map_err(|e| {
            if with_c2 && crate::sys::cdrom::is_unsupported(e.code) {
                CdError::NoC2
            } else {
                CdError::Read {
                    lba,
                    message: e.to_string(),
                }
            }
        })
    }
}

/// A synthetic disc: a TOC, optional CD-Text and generated audio.
#[derive(Clone, Debug)]
pub struct MockDisc {
    pub toc: Toc,
    pub cd_text: CdText,
    /// Varies the generated audio between discs.
    pub seed: u32,
}

impl MockDisc {
    /// An audio disc with tracks of `lengths` sectors (track 1 at LBA 0).
    pub fn new(lengths: &[u32], seed: u32) -> MockDisc {
        let mut starts = Vec::new();
        let mut at = 0;
        for &l in lengths {
            starts.push(at);
            at += l;
        }
        MockDisc {
            toc: Toc::audio(&starts, at),
            cd_text: CdText::default(),
            seed,
        }
    }

    /// The disc the snapshots and the demo use: three short tracks with
    /// CD-Text.
    pub fn demo() -> MockDisc {
        let mut d = MockDisc::new(&[900, 1_200, 750], 7);
        let mut seq = 0;
        let mut packs = cdtext::build_packs(
            cdtext::kinds::TITLE,
            &[
                b"Low Tide Radio",
                b"Harbour Lights",
                b"Undertow",
                b"Pilot Light",
            ],
            &mut seq,
        );
        packs.extend(cdtext::build_packs(
            cdtext::kinds::PERFORMER,
            &[b"Northern Static", b"Northern Static", b"\t", b"\t"],
            &mut seq,
        ));
        packs.extend(cdtext::size_info_pack(0, 1, 3, &mut seq));
        d.cd_text = cdtext::parse(&cdtext::with_header(&packs));
        d
    }

    /// The little-endian stereo sample frame at absolute frame `frame` (from
    /// LBA 0): two tones with a little noise, different per disc.
    pub fn frame(&self, frame: u64) -> [u8; 4] {
        let x = frame
            .wrapping_mul(2_654_435_761)
            .wrapping_add(u64::from(self.seed).wrapping_mul(97));
        let noise = ((x >> 16) & 0xFF) as i32 - 128;
        let phase_l = (frame % 100) as i32;
        let phase_r = (frame % 147) as i32;
        let tri = |p: i32, n: i32| (p * 2 - n).abs() * 200 - n * 100;
        let l = (tri(phase_l, 100) + noise).clamp(-32_768, 32_767) as i16;
        let r = (tri(phase_r, 147) / 2 - noise).clamp(-32_768, 32_767) as i16;
        let [l0, l1] = l.to_le_bytes();
        let [r0, r1] = r.to_le_bytes();
        [l0, l1, r0, r1]
    }

    /// Sector `lba` as the disc holds it.
    pub fn sector(&self, lba: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity(SECTOR_BYTES);
        let first = u64::from(lba) * SECTOR_FRAMES as u64;
        for f in 0..SECTOR_FRAMES as u64 {
            out.extend_from_slice(&self.frame(first + f));
        }
        out
    }

    /// The audio bytes of frames `[from, to)` (absolute), zeros outside the
    /// disc.
    pub fn frames(&self, from: i64, to: i64) -> Vec<u8> {
        let end = i64::from(self.toc.leadout) * SECTOR_FRAMES as i64;
        let mut out = Vec::new();
        for f in from..to {
            if f < 0 || f >= end {
                out.extend_from_slice(&[0; 4]);
            } else {
                out.extend_from_slice(&self.frame(f as u64));
            }
        }
        out
    }
}

/// What a [`MockDrive`] does wrong: per sector, a number of failed reads or of
/// reads with corrupted data before it reads correctly; unstable sectors read
/// differently every time.
#[derive(Debug, Default)]
pub struct Faults {
    pub errors: HashMap<u32, u32>,
    pub flips: HashMap<u32, u32>,
    pub unstable: Vec<u32>,
    /// The drive gives C2 pointers (set for the corrupted reads).
    pub c2: bool,
    /// The read offset correction this drive needs, in samples (as
    /// AccurateRip's drive list gives it): its position `p` holds the disc's
    /// frame `p - offset`.
    pub offset: i32,
}

/// The mock drive: shares its disc, faults and read counter with the test
/// that made it.
#[derive(Clone)]
pub struct MockDrive {
    pub letter: char,
    pub disc: Option<Arc<MockDisc>>,
    pub faults: Arc<Mutex<Faults>>,
    /// Sectors read so far.
    pub reads: Arc<AtomicU32>,
    noise: Arc<AtomicU32>,
}

impl MockDrive {
    pub fn new(letter: char, disc: Option<MockDisc>) -> MockDrive {
        MockDrive {
            letter,
            disc: disc.map(Arc::new),
            faults: Arc::default(),
            reads: Arc::default(),
            noise: Arc::new(AtomicU32::new(1)),
        }
    }

    /// The faults, to change them.
    pub fn faults(&self) -> std::sync::MutexGuard<'_, Faults> {
        match self.faults.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }
}

impl CdDrive for MockDrive {
    fn letter(&self) -> char {
        self.letter
    }

    fn model(&self) -> String {
        "LOREM MOCK-DRIVE".to_string()
    }

    fn read_toc(&mut self) -> Result<Toc, CdError> {
        self.disc
            .as_ref()
            .map(|d| d.toc.clone())
            .ok_or(CdError::NoDisc)
    }

    fn read_cd_text(&mut self) -> CdText {
        self.disc
            .as_ref()
            .map(|d| d.cd_text.clone())
            .unwrap_or_default()
    }

    fn read_sectors(
        &mut self,
        lba: u32,
        count: u32,
        out: &mut [u8],
        mut c2: Option<&mut [u8]>,
    ) -> Result<(), CdError> {
        let disc = self.disc.clone().ok_or(CdError::NoDisc)?;
        if out.len() < count as usize * SECTOR_BYTES {
            return Err(CdError::Read {
                lba,
                message: "buffer too small".into(),
            });
        }
        let mut faults = match self.faults.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        if c2.is_some() && !faults.c2 {
            return Err(CdError::NoC2);
        }
        let shift = -i64::from(faults.offset);
        for i in 0..count {
            let s = lba + i;
            if s >= disc.toc.leadout {
                return Err(CdError::Read {
                    lba: s,
                    message: "beyond the lead-out".into(),
                });
            }
            if let Some(n) = faults.errors.get_mut(&s).filter(|n| **n > 0) {
                *n -= 1;
                return Err(CdError::Read {
                    lba: s,
                    message: "mock read error".into(),
                });
            }
        }
        for i in 0..count {
            let s = lba + i;
            let first = i64::from(s) * SECTOR_FRAMES as i64 + shift;
            let data = disc.frames(first, first + SECTOR_FRAMES as i64);
            let at = i as usize * SECTOR_BYTES;
            let dest = &mut out[at..at + SECTOR_BYTES];
            dest.copy_from_slice(&data);
            let mut bad = false;
            if let Some(n) = faults.flips.get_mut(&s).filter(|n| **n > 0) {
                *n -= 1;
                dest[100] ^= 0x5A;
                bad = true;
            }
            if faults.unstable.contains(&s) {
                let k = self.noise.fetch_add(1, Ordering::Relaxed);
                dest[200] = dest[200].wrapping_add(u8::try_from(k % 250).unwrap_or(0) + 1);
                bad = true;
            }
            if let Some(c2) = c2.as_deref_mut() {
                let at = i as usize * C2_BYTES;
                let bits = &mut c2[at..at + C2_BYTES];
                bits.fill(0);
                if bad {
                    bits[12] = 0x08;
                }
            }
        }
        drop(faults);
        self.reads.fetch_add(count, Ordering::Relaxed);
        Ok(())
    }
}

/// Opens [`MockDrive`]s: one shared drive per letter.
#[derive(Default)]
pub struct MockOpener {
    pub drives: Vec<MockDrive>,
}

impl DriveOpener for MockOpener {
    fn open(&self, letter: char) -> Result<Box<dyn CdDrive>, CdError> {
        self.drives
            .iter()
            .find(|d| d.letter.eq_ignore_ascii_case(&letter))
            .map(|d| Box::new(d.clone()) as Box<dyn CdDrive>)
            .ok_or_else(|| CdError::Open(format!("no drive {letter}:")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mock_reads_sectors_and_counts_them() {
        let mut d = MockDrive::new('D', Some(MockDisc::new(&[10, 10], 1)));
        let toc = d.read_toc().unwrap();
        assert_eq!(toc.leadout, 20);
        let mut buf = vec![0u8; 2 * SECTOR_BYTES];
        d.read_sectors(3, 2, &mut buf, None).unwrap();
        let disc = d.disc.clone().unwrap();
        assert_eq!(&buf[..SECTOR_BYTES], disc.sector(3).as_slice());
        assert_eq!(&buf[SECTOR_BYTES..], disc.sector(4).as_slice());
        assert_eq!(d.reads.load(Ordering::Relaxed), 2);
        assert!(d.read_sectors(19, 2, &mut buf, None).is_err(), "lead-out");
    }

    #[test]
    fn mock_faults_wear_off() {
        let mut d = MockDrive::new('D', Some(MockDisc::new(&[10], 1)));
        d.faults().errors.insert(2, 1);
        d.faults().flips.insert(4, 1);
        let mut buf = vec![0u8; SECTOR_BYTES];
        assert!(d.read_sectors(2, 1, &mut buf, None).is_err());
        d.read_sectors(2, 1, &mut buf, None).unwrap();
        let good = d.disc.clone().unwrap().sector(4);
        d.read_sectors(4, 1, &mut buf, None).unwrap();
        assert_ne!(buf, good);
        d.read_sectors(4, 1, &mut buf, None).unwrap();
        assert_eq!(buf, good);
        let mut c2 = vec![0u8; C2_BYTES];
        assert_eq!(
            d.read_sectors(4, 1, &mut buf, Some(&mut c2)),
            Err(CdError::NoC2)
        );
    }

    #[test]
    fn no_disc_and_unknown_drives() {
        let mut d = MockDrive::new('E', None);
        assert_eq!(d.read_toc(), Err(CdError::NoDisc));
        assert!(d.read_cd_text().is_empty());
        let opener = MockOpener { drives: vec![d] };
        assert!(opener.open('e').is_ok());
        assert!(opener.open('F').is_err());
    }

    #[test]
    fn demo_disc_has_cd_text() {
        let d = MockDisc::demo();
        assert_eq!(d.cd_text.album.title, "Low Tide Radio");
        assert_eq!(d.cd_text.track(3).unwrap().performer, "Northern Static");
        assert_eq!(d.toc.audio_count(), 3);
    }
}

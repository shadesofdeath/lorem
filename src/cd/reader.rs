//! Reading CD-DA sectors: read offset correction, retries and the secure mode.
//!
//! **Offset.** A drive's read offset correction `o` (in samples) means its
//! position `p` holds the disc's sample `p - o`: the audio of frames `[a, b)`
//! is read from drive positions `[a + o, b + o)`. Positions before the disc's
//! start or past its lead-out are not read (most drives cannot overread) and
//! give silence.
//!
//! **Burst mode** reads every sector once; a failed read is tried again
//! `retries` times, then sector by sector, and a sector that still fails is
//! silence and counted as a read error.
//!
//! **Secure mode** reads each chunk `passes` times (another part of the disc
//! is read in between, so that the drive's cache does not answer) and
//! compares the copies sector by sector: a sector is settled when `passes`
//! reads agree (and, with C2, carry no C2 error pointers). Unsettled sectors
//! are read again, one at a time, up to `max_rereads` times each; the version
//! read most often is kept and a sector that never settled is listed as
//! suspicious.
//!
//! The test CRC covers the first read of every sector, the copy CRC the audio
//! kept: they differ when a re-read changed something.

use super::drive::{CdDrive, CdError, C2_BYTES};
use super::{SECTOR_BYTES, SECTOR_FRAMES};
use crate::util::zip::Crc32;
use std::sync::atomic::{AtomicBool, Ordering};

/// Sectors per `IOCTL_CDROM_RAW_READ` (24 × 2352 bytes stay under the usual
/// 64 KB transfer limit).
pub const BLOCK_SECTORS: u32 = 24;

/// One read of a range: the bytes, whether each sector was read and whether
/// the drive flagged it with C2 errors.
type Attempt = (Vec<u8>, Vec<bool>, Vec<bool>);

/// Sectors compared at a time in secure mode.
pub const CHUNK_SECTORS: u32 = BLOCK_SECTORS * 8;

/// How to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReadOptions {
    /// Read offset correction in samples.
    pub offset: i32,
    pub secure: bool,
    /// Reads per chunk in secure mode (at least 2 to compare).
    pub passes: u32,
    /// Further reads of a sector whose copies disagree.
    pub max_rereads: u32,
    /// Further tries of a failed read.
    pub retries: u32,
    /// Ask the drive for C2 error pointers.
    pub c2: bool,
}

impl Default for ReadOptions {
    fn default() -> ReadOptions {
        ReadOptions {
            offset: 0,
            secure: true,
            passes: 2,
            max_rereads: 10,
            retries: 3,
            c2: false,
        }
    }
}

impl ReadOptions {
    /// One read per sector (playback).
    pub fn burst(offset: i32) -> ReadOptions {
        ReadOptions {
            offset,
            secure: false,
            passes: 1,
            max_rereads: 0,
            retries: 2,
            c2: false,
        }
    }
}

/// What happened while reading a range.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReadStats {
    /// CRC-32 of the first read of every sector of the range (offset
    /// corrected like the audio).
    pub test_crc: u32,
    /// CRC-32 of the audio kept.
    pub copy_crc: u32,
    /// Sector reads made to settle disagreements.
    pub rereads: u32,
    /// Drive sectors (LBA) that never settled or could not be read.
    pub suspicious: Vec<u32>,
    /// Sectors that could not be read at all (silence).
    pub read_errors: u32,
    /// Sector reads that came with C2 error pointers.
    pub c2_errors: u32,
    /// C2 was asked for but the drive cannot give it.
    pub c2_unsupported: bool,
}

/// Reads ranges of one disc.
pub struct Reader<'a> {
    drive: &'a mut dyn CdDrive,
    /// One past the last readable sector (the disc's lead-out).
    leadout: u32,
    opts: ReadOptions,
    c2: bool,
    stats: ReadStats,
}

/// One sector's copies in secure mode: (data, clean reads of it).
type Votes = Vec<(Vec<u8>, u32)>;

fn floor_div(a: i64, b: i64) -> i64 {
    a.div_euclid(b)
}

impl<'a> Reader<'a> {
    pub fn new(drive: &'a mut dyn CdDrive, leadout: u32, opts: ReadOptions) -> Reader<'a> {
        Reader {
            drive,
            leadout,
            c2: opts.c2,
            opts,
            stats: ReadStats::default(),
        }
    }

    /// Reads the audio of sectors `[start, end)` (offset corrected): `sink`
    /// gets it in pieces, `progress` the sectors done so far. A failing sink
    /// stops the read with its message as [`CdError::Read`].
    pub fn read_range(
        &mut self,
        start: u32,
        end: u32,
        cancel: &AtomicBool,
        sink: &mut dyn FnMut(&[u8]) -> Result<(), String>,
        progress: &mut dyn FnMut(u32),
    ) -> Result<ReadStats, CdError> {
        self.stats = ReadStats::default();
        let frames = SECTOR_FRAMES as i64;
        let first = i64::from(start) * frames + i64::from(self.opts.offset);
        let last = i64::from(end) * frames + i64::from(self.opts.offset);
        let s0 = floor_div(first, frames);
        let s1 = floor_div(last + frames - 1, frames);
        let mut skip = usize::try_from((first - s0 * frames) * 4).unwrap_or(0);
        let mut left = (u64::from(end.saturating_sub(start)) * SECTOR_BYTES as u64) as usize;
        let mut test = Crc32::new();
        let mut copy = Crc32::new();
        let unit = i64::from(if self.opts.secure && self.opts.passes > 1 {
            CHUNK_SECTORS
        } else {
            BLOCK_SECTORS
        });
        let mut s = s0;
        while s < s1 && left > 0 {
            if cancel.load(Ordering::Relaxed) {
                return Err(CdError::Cancelled);
            }
            let n = (s1 - s).min(unit);
            let (kept, first_read) = self.read_area(s, n)?;
            let from = skip.min(kept.len());
            let to = (from + left).min(kept.len());
            skip -= from;
            if to > from {
                copy.update(&kept[from..to]);
                test.update(&first_read[from..to]);
                sink(&kept[from..to]).map_err(|message| CdError::Read {
                    lba: u32::try_from(s.max(0)).unwrap_or(0),
                    message,
                })?;
                left -= to - from;
            }
            s += n;
            let done = (s - s0).clamp(0, i64::from(end - start));
            progress(u32::try_from(done).unwrap_or(0));
        }
        self.stats.test_crc = test.finish();
        self.stats.copy_crc = copy.finish();
        self.stats.suspicious.sort_unstable();
        self.stats.suspicious.dedup();
        Ok(std::mem::take(&mut self.stats))
    }

    /// Drive sectors `[s, s + n)`, which may reach outside the disc: (the data
    /// kept, the first read).
    fn read_area(&mut self, s: i64, n: i64) -> Result<(Vec<u8>, Vec<u8>), CdError> {
        let len = usize::try_from(n).unwrap_or(0) * SECTOR_BYTES;
        let mut kept = vec![0u8; len];
        let mut first = vec![0u8; len];
        let a = s.max(0);
        let b = (s + n).min(i64::from(self.leadout));
        if b > a {
            let at = usize::try_from(a - s).unwrap_or(0) * SECTOR_BYTES;
            let lba = u32::try_from(a).unwrap_or(0);
            let count = u32::try_from(b - a).unwrap_or(0);
            let (k, f) = if self.opts.secure && self.opts.passes > 1 {
                self.read_secure(lba, count)?
            } else {
                let (data, ok, flagged) = self.read_retrying(lba, count)?;
                for i in 0..count as usize {
                    if !ok[i] {
                        self.stats.read_errors += 1;
                        self.stats.suspicious.push(lba + i as u32);
                    } else if flagged[i] {
                        self.stats.suspicious.push(lba + i as u32);
                    }
                }
                (data.clone(), data)
            };
            kept[at..at + k.len()].copy_from_slice(&k);
            first[at..at + f.len()].copy_from_slice(&f);
        }
        Ok((kept, first))
    }

    /// One read of `[lba, lba + count)`, in blocks, failed blocks tried again
    /// and then sector by sector: (data, read per sector, C2 errors per
    /// sector). Only a missing disc or a cancel is an error.
    fn read_retrying(&mut self, lba: u32, count: u32) -> Result<Attempt, CdError> {
        let mut data = vec![0u8; count as usize * SECTOR_BYTES];
        let mut ok = vec![false; count as usize];
        let mut flagged = vec![false; count as usize];
        let mut at = 0;
        while at < count {
            let n = (count - at).min(BLOCK_SECTORS);
            let range = at as usize * SECTOR_BYTES..(at + n) as usize * SECTOR_BYTES;
            let mut flags = vec![false; n as usize];
            if self.read_once(lba + at, n, &mut data[range.clone()], &mut flags)? {
                ok[at as usize..(at + n) as usize].fill(true);
                flagged[at as usize..(at + n) as usize].copy_from_slice(&flags);
            } else {
                // Sector by sector.
                for i in 0..n {
                    let one = (at + i) as usize;
                    let r = one * SECTOR_BYTES..(one + 1) * SECTOR_BYTES;
                    let mut flag = [false];
                    if self.read_once(lba + at + i, 1, &mut data[r.clone()], &mut flag)? {
                        ok[one] = true;
                        flagged[one] = flag[0];
                    } else {
                        data[r].fill(0);
                    }
                }
            }
            at += n;
        }
        Ok((data, ok, flagged))
    }

    /// Reads `n` sectors with `retries` further tries: false when every try
    /// failed. `flags` get the C2 errors per sector.
    fn read_once(
        &mut self,
        lba: u32,
        n: u32,
        out: &mut [u8],
        flags: &mut [bool],
    ) -> Result<bool, CdError> {
        let mut tries = 0;
        loop {
            let result = if self.c2 {
                let mut c2 = vec![0u8; n as usize * C2_BYTES];
                let r = self.drive.read_sectors(lba, n, out, Some(&mut c2));
                if r.is_ok() {
                    for (i, f) in flags.iter_mut().enumerate() {
                        *f = c2[i * C2_BYTES..(i + 1) * C2_BYTES].iter().any(|&b| b != 0);
                        if *f {
                            self.stats.c2_errors += 1;
                        }
                    }
                }
                r
            } else {
                self.drive.read_sectors(lba, n, out, None)
            };
            match result {
                Ok(()) => return Ok(true),
                Err(CdError::NoC2) => {
                    self.c2 = false;
                    self.stats.c2_unsupported = true;
                }
                Err(CdError::NoDisc) => return Err(CdError::NoDisc),
                Err(_) => {
                    if tries >= self.opts.retries {
                        return Ok(false);
                    }
                    tries += 1;
                }
            }
        }
    }

    /// Reads a sector far from `lba`, so that the drive's cache does not
    /// answer the next pass.
    fn defeat_cache(&mut self, lba: u32) {
        let far = if lba > self.leadout / 2 {
            0
        } else {
            self.leadout.saturating_sub(1)
        };
        let mut buf = vec![0u8; SECTOR_BYTES];
        let _ = self.drive.read_sectors(far, 1, &mut buf, None);
    }

    /// Secure read of `[lba, lba + count)` (inside the disc).
    fn read_secure(&mut self, lba: u32, count: u32) -> Result<(Vec<u8>, Vec<u8>), CdError> {
        let n = count as usize;
        let mut votes: Vec<Votes> = vec![Vec::new(); n];
        let mut first = vec![0u8; n * SECTOR_BYTES];
        for pass in 0..self.opts.passes {
            if pass > 0 {
                self.defeat_cache(lba);
            }
            let (data, ok, flagged) = self.read_retrying(lba, count)?;
            if pass == 0 {
                first.copy_from_slice(&data);
            }
            for i in 0..n {
                if ok[i] {
                    vote(
                        &mut votes[i],
                        &data[i * SECTOR_BYTES..(i + 1) * SECTOR_BYTES],
                        !flagged[i],
                    );
                }
            }
        }
        let need = self.opts.passes.max(2);
        let mut kept = vec![0u8; n * SECTOR_BYTES];
        for i in 0..n {
            let mut tries = 0;
            while !settled(&votes[i], need) && tries < self.opts.max_rereads {
                tries += 1;
                self.stats.rereads += 1;
                let mut buf = vec![0u8; SECTOR_BYTES];
                let mut flag = [false];
                if self.read_once(lba + i as u32, 1, &mut buf, &mut flag)? {
                    vote(&mut votes[i], &buf, !flag[0]);
                }
            }
            let sector = lba + i as u32;
            match best(&votes[i]) {
                Some(data) => {
                    kept[i * SECTOR_BYTES..(i + 1) * SECTOR_BYTES].copy_from_slice(data);
                    if !settled(&votes[i], need) {
                        self.stats.suspicious.push(sector);
                    }
                }
                None => {
                    self.stats.read_errors += 1;
                    self.stats.suspicious.push(sector);
                }
            }
        }
        Ok((kept, first))
    }
}

/// Counts a read of a sector; a read with C2 errors is kept as a version but
/// does not count towards agreement.
fn vote(votes: &mut Votes, data: &[u8], clean: bool) {
    let add = u32::from(clean);
    match votes.iter_mut().find(|(d, _)| d.as_slice() == data) {
        Some((_, n)) => *n += add,
        None => votes.push((data.to_vec(), add)),
    }
}

fn settled(votes: &Votes, need: u32) -> bool {
    votes.iter().any(|(_, n)| *n >= need)
}

/// The version read most often (the first of equals).
fn best(votes: &Votes) -> Option<&[u8]> {
    let mut top: Option<&(Vec<u8>, u32)> = None;
    for v in votes {
        if top.is_none_or(|t| v.1 > t.1) {
            top = Some(v);
        }
    }
    top.map(|(d, _)| d.as_slice())
}

#[cfg(test)]
mod tests {
    use super::super::drive::{MockDisc, MockDrive};
    use super::*;

    fn read_all(
        drive: &mut MockDrive,
        opts: ReadOptions,
        start: u32,
        end: u32,
    ) -> (Vec<u8>, ReadStats) {
        let leadout = drive.disc.as_ref().unwrap().toc.leadout;
        let mut reader = Reader::new(drive, leadout, opts);
        let mut out = Vec::new();
        let stats = reader
            .read_range(
                start,
                end,
                &AtomicBool::new(false),
                &mut |b| {
                    out.extend_from_slice(b);
                    Ok(())
                },
                &mut |_| {},
            )
            .unwrap();
        (out, stats)
    }

    fn disc() -> MockDisc {
        MockDisc::new(&[100, 130], 3)
    }

    #[test]
    fn burst_read_matches_the_disc() {
        let d = disc();
        let mut drive = MockDrive::new('D', Some(d.clone()));
        let (out, stats) = read_all(&mut drive, ReadOptions::burst(0), 0, 230);
        assert_eq!(out, d.frames(0, 230 * 588));
        assert_eq!(stats.test_crc, stats.copy_crc);
        assert_eq!(stats.copy_crc, crate::util::zip::crc32(&out));
        assert!(stats.suspicious.is_empty());
    }

    #[test]
    fn offsets_are_corrected_and_pad_with_silence() {
        let d = disc();
        for offset in [6, -30, 667, -1200, 588, 1] {
            let mut drive = MockDrive::new('D', Some(d.clone()));
            drive.faults().offset = offset;
            let (out, _) = read_all(&mut drive, ReadOptions::burst(offset), 100, 230);
            // Corrected: exactly the disc's audio, except near the edges, where
            // the drive cannot read (its positions outside 0..leadout).
            let want = d.frames(100 * 588, 230 * 588);
            assert_eq!(out.len(), want.len(), "{offset}");
            let end = 230 * 588;
            for (i, chunk) in out.chunks(4).enumerate() {
                let frame = 100 * 588 + i as i64;
                let drive_pos = frame + i64::from(offset);
                let expect: &[u8] = if drive_pos < 0 || drive_pos >= end {
                    &[0; 4]
                } else {
                    &want[i * 4..i * 4 + 4]
                };
                assert_eq!(chunk, expect, "offset {offset} frame {frame}");
            }
        }
    }

    #[test]
    fn an_uncorrected_offset_shifts_the_audio() {
        let d = disc();
        let mut drive = MockDrive::new('D', Some(d.clone()));
        drive.faults().offset = 6;
        let (out, _) = read_all(&mut drive, ReadOptions::burst(0), 10, 20);
        assert_eq!(out, d.frames(10 * 588 - 6, 20 * 588 - 6));
    }

    #[test]
    fn burst_retries_then_gives_silence() {
        let d = disc();
        let mut drive = MockDrive::new('D', Some(d.clone()));
        drive.faults().errors.insert(5, 2);
        drive.faults().errors.insert(40, 50);
        let (out, stats) = read_all(&mut drive, ReadOptions::burst(0), 0, 100);
        assert_eq!(out[..5 * 2352], d.frames(0, 5 * 588)[..]);
        assert_eq!(&out[5 * 2352..6 * 2352], d.sector(5).as_slice(), "retried");
        assert!(out[40 * 2352..41 * 2352].iter().all(|&b| b == 0));
        assert_eq!(stats.read_errors, 1);
        assert_eq!(stats.suspicious, vec![40]);
    }

    #[test]
    fn secure_mode_settles_disagreements() {
        let d = disc();
        let mut drive = MockDrive::new('D', Some(d.clone()));
        // One corrupted read of sector 7: the two passes disagree, re-reads
        // settle it.
        drive.faults().flips.insert(7, 1);
        let (out, stats) = read_all(&mut drive, ReadOptions::default(), 0, 100);
        assert_eq!(out, d.frames(0, 100 * 588));
        assert!(stats.rereads >= 1, "{stats:?}");
        assert!(stats.suspicious.is_empty());
        assert_ne!(stats.test_crc, stats.copy_crc, "the first read was wrong");
        assert_eq!(stats.copy_crc, crate::util::zip::crc32(&out));
    }

    #[test]
    fn secure_mode_reports_unstable_sectors() {
        let d = disc();
        let mut drive = MockDrive::new('D', Some(d.clone()));
        drive.faults().unstable.push(9);
        drive.faults().errors.insert(60, 1_000);
        let opts = ReadOptions {
            max_rereads: 4,
            ..ReadOptions::default()
        };
        let (out, stats) = read_all(&mut drive, opts, 0, 100);
        assert_eq!(stats.suspicious, vec![9, 60]);
        assert_eq!(stats.read_errors, 1);
        assert_eq!(stats.rereads, 8, "4 for each");
        assert!(out[60 * 2352..61 * 2352].iter().all(|&b| b == 0));
        assert_eq!(out[..9 * 2352], d.frames(0, 9 * 588)[..]);
    }

    #[test]
    fn c2_pointers_trigger_rereads_and_fall_back() {
        let d = disc();
        let mut drive = MockDrive::new('D', Some(d.clone()));
        drive.faults().c2 = true;
        drive.faults().flips.insert(3, 2);
        let opts = ReadOptions {
            c2: true,
            ..ReadOptions::default()
        };
        let (out, stats) = read_all(&mut drive, opts, 0, 50);
        assert_eq!(out, d.frames(0, 50 * 588));
        assert_eq!(stats.c2_errors, 2);
        assert!(!stats.c2_unsupported);
        // A drive without C2: read without it.
        let mut drive = MockDrive::new('D', Some(d.clone()));
        let (out, stats) = read_all(&mut drive, opts, 0, 50);
        assert_eq!(out, d.frames(0, 50 * 588));
        assert!(stats.c2_unsupported);
    }

    #[test]
    fn cancel_and_missing_disc_stop_the_read() {
        let mut drive = MockDrive::new('D', Some(disc()));
        let mut reader = Reader::new(&mut drive, 230, ReadOptions::burst(0));
        let r = reader.read_range(0, 100, &AtomicBool::new(true), &mut |_| Ok(()), &mut |_| {});
        assert_eq!(r, Err(CdError::Cancelled));
        let mut empty = MockDrive::new('D', None);
        let mut reader = Reader::new(&mut empty, 230, ReadOptions::burst(0));
        let r = reader.read_range(0, 10, &AtomicBool::new(false), &mut |_| Ok(()), &mut |_| {});
        assert_eq!(r, Err(CdError::NoDisc));
    }
}

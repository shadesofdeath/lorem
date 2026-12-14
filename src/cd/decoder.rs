//! Playing a CD track: [`CdDecoder`] reads the track's sectors on a thread of
//! its own (a few seconds ahead, in blocks, through the session's shared
//! drive), so the engine's decode thread only waits when the drive is slower
//! than playback and the UI thread never does. A track is the sectors from its
//! TOC start to the next track's start (pregaps belong to the track before),
//! so consecutive tracks join without a gap; seeking restarts the reads at the
//! sector of the new position.

use super::access::Session;
use super::drive::CdError;
use super::reader::{ReadOptions, Reader, BLOCK_SECTORS};
use super::{SECTOR_BYTES, SECTOR_FRAMES};
use crate::audio::decoder::stream::Cancel;
use crate::audio::decoder::{DecodeError, Decoder, Spec};
use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

/// Blocks read ahead (16 × 24 sectors ≈ 5 s).
const AHEAD: usize = 16;

/// How often a wait for the drive looks at the engine's cancel test.
const POLL: std::time::Duration = std::time::Duration::from_millis(25);

/// The decoder's spec: Red Book audio.
pub fn cd_spec() -> Spec {
    Spec {
        rate: super::RATE,
        channels: 2,
        mask: 0x3,
        bits: 16,
        codec: "CDDA".to_string(),
        bitrate_kbps: 1_411,
        lossless: true,
    }
}

struct State {
    /// Next sector the reader thread reads.
    next: u32,
    /// Bumped by every seek: blocks of an older generation are dropped.
    generation: u64,
    blocks: VecDeque<Vec<u8>>,
    /// The reader reached the track's end.
    done: bool,
    error: Option<CdError>,
    stop: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wait<'a>(&self, g: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.wake.wait(g).unwrap_or_else(PoisonError::into_inner)
    }
}

/// One track of a disc as a [`Decoder`].
pub struct CdDecoder {
    spec: Spec,
    /// The track's sectors.
    start: u32,
    end: u32,
    shared: Arc<Shared>,
    /// The block being played and the next byte of it.
    current: Vec<u8>,
    pos: usize,
    /// Bytes still to drop from the next block (after a seek inside a sector).
    skip: usize,
    /// True while the engine has a newer command: a wait gives up.
    cancel: Option<Cancel>,
}

impl CdDecoder {
    /// Starts reading track `track` of `session`'s disc with read offset
    /// correction `offset`.
    pub fn new(session: Arc<Session>, track: u8, offset: i32) -> Result<CdDecoder, CdError> {
        let (start, end) = session.toc.span(track).ok_or(CdError::NoTrack(track))?;
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                next: start,
                generation: 0,
                blocks: VecDeque::new(),
                done: false,
                error: None,
                stop: false,
            }),
            wake: Condvar::new(),
        });
        let worker = shared.clone();
        let spawned = std::thread::Builder::new()
            .name("cd-read".into())
            .spawn(move || read_ahead(&worker, &session, end, offset));
        if let Err(e) = spawned {
            return Err(CdError::Open(e.to_string()));
        }
        Ok(CdDecoder {
            spec: cd_spec(),
            start,
            end,
            shared,
            current: Vec::new(),
            pos: 0,
            skip: 0,
            cancel: None,
        })
    }

    /// Waits for the drive give up (with [`DecodeError::interrupted`]) while
    /// `cancel` is true.
    pub fn set_cancel(&mut self, cancel: Cancel) {
        self.cancel = Some(cancel);
    }

    /// Next block, waiting for the reader; `None` at the end.
    fn next_block(&mut self) -> Result<Option<Vec<u8>>, DecodeError> {
        let mut g = self.shared.lock();
        loop {
            if let Some(b) = g.blocks.pop_front() {
                self.shared.wake.notify_all();
                return Ok(Some(b));
            }
            if let Some(e) = &g.error {
                return Err(DecodeError::new(e.to_string()));
            }
            if g.done {
                return Ok(None);
            }
            if self.cancel.as_ref().is_some_and(|c| c()) {
                return Err(DecodeError::interrupted());
            }
            g = self
                .shared
                .wake
                .wait_timeout(g, POLL)
                .map(|(g, _)| g)
                .unwrap_or_else(|p| p.into_inner().0);
        }
    }
}

/// The reader thread: blocks of the track from `state.next` up to `end`.
fn read_ahead(shared: &Shared, session: &Session, end: u32, offset: i32) {
    let never = AtomicBool::new(false);
    loop {
        let (lba, generation) = {
            let mut g = shared.lock();
            while !g.stop && (g.blocks.len() >= AHEAD || g.done || g.error.is_some()) {
                g = shared.wait(g);
            }
            if g.stop {
                return;
            }
            if g.next >= end {
                g.done = true;
                shared.wake.notify_all();
                continue;
            }
            (g.next, g.generation)
        };
        let n = (end - lba).min(BLOCK_SECTORS);
        let mut data = Vec::with_capacity(n as usize * SECTOR_BYTES);
        let result = session.with_drive(|drive| {
            let mut reader = Reader::new(drive, session.toc.leadout, ReadOptions::burst(offset));
            reader.read_range(
                lba,
                lba + n,
                &never,
                &mut |b| {
                    data.extend_from_slice(b);
                    Ok(())
                },
                &mut |_| {},
            )
        });
        let mut g = shared.lock();
        if g.generation != generation {
            continue;
        }
        match result {
            Ok(_) => {
                g.blocks.push_back(data);
                g.next = lba + n;
            }
            Err(e) => g.error = Some(e),
        }
        shared.wake.notify_all();
    }
}

impl Decoder for CdDecoder {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn frames(&self) -> Option<u64> {
        Some(u64::from(self.end - self.start) * SECTOR_FRAMES as u64)
    }

    fn seek(&mut self, ms: u64) -> Result<u64, DecodeError> {
        let total = self.frames().unwrap_or(0);
        let frame = (ms.saturating_mul(u64::from(super::RATE)) / 1000).min(total);
        let sector = u32::try_from(frame / SECTOR_FRAMES as u64).unwrap_or(0);
        let mut g = self.shared.lock();
        g.generation += 1;
        g.blocks.clear();
        g.next = self.start + sector;
        g.done = false;
        g.error = None;
        drop(g);
        self.shared.wake.notify_all();
        self.current.clear();
        self.pos = 0;
        self.skip = (frame % SECTOR_FRAMES as u64) as usize * 4;
        Ok(frame)
    }

    fn read(&mut self, out: &mut [f32]) -> Result<usize, DecodeError> {
        let want = out.len() / 2;
        let mut frames = 0;
        while frames < want {
            if self.pos >= self.current.len() {
                let next = match self.next_block() {
                    // Keep what was read before the wait gave up.
                    Err(e) if e.is_interrupted() && frames > 0 => break,
                    other => other?,
                };
                match next {
                    Some(b) => {
                        self.current = b;
                        self.pos = self.skip.min(self.current.len());
                        self.skip -= self.pos;
                        continue;
                    }
                    None => break,
                }
            }
            let avail = (self.current.len() - self.pos) / 4;
            let n = avail.min(want - frames);
            let bytes = &self.current[self.pos..self.pos + n * 4];
            for (i, s) in bytes.chunks_exact(2).enumerate() {
                out[frames * 2 + i] = f32::from(i16::from_le_bytes([s[0], s[1]])) / 32_768.0;
            }
            self.pos += n * 4;
            frames += n;
        }
        Ok(frames)
    }
}

impl Drop for CdDecoder {
    fn drop(&mut self) {
        // The thread ends after its current read; nothing waits for it.
        self.shared.lock().stop = true;
        self.shared.wake.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::super::access::CdAccess;
    use super::super::drive::{MockDisc, MockDrive, MockOpener};
    use super::super::uri::CdUri;
    use super::*;

    fn access(disc: MockDisc) -> (CdAccess, MockDrive) {
        let drive = MockDrive::new('D', Some(disc));
        let access = CdAccess::new(Box::new(MockOpener {
            drives: vec![drive.clone()],
        }));
        (access, drive)
    }

    fn samples(bytes: &[u8]) -> Vec<f32> {
        bytes
            .chunks_exact(2)
            .map(|s| f32::from(i16::from_le_bytes([s[0], s[1]])) / 32_768.0)
            .collect()
    }

    fn read_to_end(dec: &mut CdDecoder, chunk: usize) -> Vec<f32> {
        let mut out = Vec::new();
        let mut buf = vec![0.0f32; chunk * 2];
        loop {
            let n = dec.read(&mut buf).unwrap();
            if n == 0 {
                return out;
            }
            out.extend_from_slice(&buf[..n * 2]);
        }
    }

    #[test]
    fn tracks_decode_to_the_disc_audio_and_join_without_a_gap() {
        let disc = MockDisc::new(&[61, 100, 47], 5);
        let (access, _) = access(disc.clone());
        let mut all = Vec::new();
        for n in 1..=3 {
            let mut dec = access.open_track(&CdUri::new('D', n, "")).unwrap();
            assert_eq!(dec.spec().rate, 44_100);
            assert_eq!(dec.frames(), Some(disc.toc.frames(n)));
            let got = read_to_end(&mut dec, 1_000 + usize::from(n) * 333);
            assert_eq!(got.len() as u64, disc.toc.frames(n) * 2, "track {n}");
            all.extend(got);
        }
        // Gapless: the tracks together are the whole disc.
        assert_eq!(all, samples(&disc.frames(0, 208 * 588)));
    }

    #[test]
    fn seeking_is_sample_exact() {
        let disc = MockDisc::new(&[40, 300], 9);
        let (access, _) = access(disc.clone());
        let mut dec = access.open_track(&CdUri::new('D', 2, "")).unwrap();
        let mut buf = vec![0.0f32; 512];
        dec.read(&mut buf).unwrap();
        for ms in [1_000u64, 37, 3_000, 0, 2_500] {
            let frame = dec.seek(ms).unwrap();
            assert_eq!(frame, ms * 44_100 / 1000);
            let n = dec.read(&mut buf).unwrap();
            assert_eq!(n, 256);
            let at = 40 * 588 + frame as i64;
            assert_eq!(buf, samples(&disc.frames(at, at + 256)), "{ms} ms");
        }
        // Past the end: the end.
        let end = dec.seek(999_999).unwrap();
        assert_eq!(end, 300 * 588);
        assert_eq!(dec.read(&mut buf).unwrap(), 0);
    }

    #[test]
    fn offset_correction_applies_to_playback() {
        let disc = MockDisc::new(&[30, 30], 2);
        let (access, drive) = access(disc.clone());
        drive.faults().offset = 48;
        access.set_offsets(super::super::access::Offsets {
            default: 48,
            drives: Vec::new(),
        });
        let mut dec = access.open_track(&CdUri::new('D', 1, "")).unwrap();
        let got = read_to_end(&mut dec, 4_096);
        assert_eq!(got, samples(&disc.frames(0, 30 * 588)));
    }

    #[test]
    fn unreadable_sectors_play_as_silence() {
        let disc = MockDisc::new(&[100], 2);
        let (access, drive) = access(disc);
        drive.faults().errors.insert(50, 1_000);
        // Burst reads give a failing sector as silence, so playback goes on.
        let mut dec = access.open_track(&CdUri::new('D', 1, "")).unwrap();
        let got = read_to_end(&mut dec, 4_096);
        assert_eq!(got.len(), 100 * 588 * 2);
        assert!(got[50 * 588 * 2..51 * 588 * 2].iter().all(|&s| s == 0.0));
    }

    #[test]
    fn a_pending_command_interrupts_a_wait() {
        let disc = MockDisc::new(&[100], 2);
        let (access, _) = access(disc);
        let session = access.session('D').unwrap();
        // While something else holds the drive, the reader thread cannot read.
        session.with_drive(|_| {
            let mut dec = access.open_track(&CdUri::new('D', 1, "")).unwrap();
            let mut buf = vec![0.0f32; 64];
            dec.set_cancel(std::sync::Arc::new(|| true));
            assert!(dec.read(&mut buf).unwrap_err().is_interrupted());
        });
    }

    #[test]
    fn dropping_mid_track_stops_the_reader() {
        let disc = MockDisc::new(&[2_000], 2);
        let (access, drive) = access(disc);
        let mut dec = access.open_track(&CdUri::new('D', 1, "")).unwrap();
        let mut buf = vec![0.0f32; 1_024];
        dec.read(&mut buf).unwrap();
        drop(dec);
        std::thread::sleep(std::time::Duration::from_millis(50));
        let reads = drive.reads.load(std::sync::atomic::Ordering::Relaxed);
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(
            drive.reads.load(std::sync::atomic::Ordering::Relaxed),
            reads
        );
        assert!(reads < 2_000, "read ahead only a few blocks: {reads}");
    }
}

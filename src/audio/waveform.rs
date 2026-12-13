//! Seekbar waveform (the engine; drawing it is the UI's job): per track a
//! fixed-resolution summary of its loudness over time, measured by decoding the file
//! (or the CUE region of it) once in the background, kept in a disk cache and cheap to
//! scale to any pixel width.
//!
//! * **Columns.** A [`Waveform`] is a row of columns spanning the measured audio
//!   evenly (column `i` of `n` covers `i / n` to `(i + 1) / n` of it), each holding the
//!   peak (highest |sample| of any channel) and the RMS (over every sample of every
//!   channel) of its stretch. A column covers about `max(10 ms, length / 4032)`, so
//!   every track longer than about 40 s has close to [`MAX_COLUMNS`] (4096) columns:
//!   more than any seekbar is wide in pixels, so drawing only ever merges columns,
//!   while a waveform stays at 8 KiB. Shorter tracks keep at least [`MIN_COLUMN_MS`]
//!   per column, where peak and RMS still describe loudness rather than single cycles
//!   of the signal. The columns are binned at the end from a grid eight times finer,
//!   so a decoder length that is off (or unknown) costs a little resolution, never
//!   more than 4096 columns.
//! * **Levels.** Peak and RMS take one byte each on a dB scale: 0 is −60 dBFS or
//!   quieter (and silence), 255 is full scale (overs clip), linear in dB between: 85
//!   steps per 20 dB, 0.24 dB a step. On a linear scale everything below −30 dBFS
//!   would vanish into the bottom pixels; here a quiet passage at −40 dBFS still fills
//!   a third of the height. A column is drawn `level / 255` of the full height.
//! * **Drawing.** [`Waveform::columns`] resamples to exactly the pixel width: shrinking
//!   takes the highest peak and the power mean of the RMS values of the columns a pixel
//!   covers, stretching interpolates linearly. The columns span
//!   [`Waveform::duration_ms`].
//! * **Computing** ([`compute`]): decoding only, through [`decoder::open`] like the
//!   engine; no resampling, ReplayGain or DSP (DSD is measured as its PCM conversion
//!   plays, at −6 dB). The measured stretch is the one the engine plays: from the
//!   region start to its end, else to the decoder's length, else to the end of the
//!   data; a decode error after the start ends it there, as in playback. Cancellation
//!   is checked before every block of 4096 frames. Streams are never measured.
//! * **Cache** ([`WaveformCache`]): one file per waveform, `<16 hex digits>.wf`, named by
//!   the FNV-1a 64 of its [`CacheKey`] (lower-case path, file size, modification time,
//!   region), which the file repeats, so a hash collision is a miss too. Format (little
//!   endian): magic `LOREMWF\0`, version `u32` (1), column count `u32`, duration in ms
//!   `u64`, file size `u64`, modification time `u64` (ns since 1970), region start ms
//!   `u64`, region end ms `u64` (`u64::MAX`: none), path length `u32`, the path
//!   (UTF-8), the columns (peak and RMS byte pairs) and the FNV-1a 32 of everything
//!   before it. A foreign, truncated, damaged or outdated file is a miss. Entries are
//!   written to a temporary file and renamed into place; the last write time is the
//!   last use (a hit refreshes it), and once the entries take more than the limit
//!   ([`DEFAULT_CACHE_LIMIT`], 64 MiB: about 8000 tracks) the least recently used go
//!   until they take at most 7/8 of it.
//! * **Service** ([`WaveformService`]): one worker thread measuring the current track
//!   (a new request cancels the running one) and, when idle, prefetching the next one
//!   into the cache; results are collected with [`WaveformService::take`] after an
//!   [`APP_WAVEFORM`] message.

use super::decoder::{self, stream};
use crate::sys::com::ComGuard;
use crate::sys::window::Poster;
use crate::util::text::{fnv1a32, fnv1a64};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// `WM_APP` offset of the waveform service's wake-ups.
pub const APP_WAVEFORM: u32 = 14;

/// Most columns a waveform has.
pub const MAX_COLUMNS: usize = 4096;

/// Shortest stretch of audio a column covers (unless the whole track is shorter).
pub const MIN_COLUMN_MS: u64 = 10;

/// Level 0: this far below full scale, or quieter.
pub const FLOOR_DB: f32 = -60.0;

/// Default total size limit of the disk cache (64 MiB).
pub const DEFAULT_CACHE_LIMIT: u64 = 64 * 1024 * 1024;

/// Columns aimed at for a track of known length: 1/64 below the maximum, so audio a
/// little longer than the decoder said still fits the fine grid without merging.
const TARGET_COLUMNS: usize = MAX_COLUMNS - MAX_COLUMNS / 64;

/// Fine columns per column at the expected length.
const FINE: usize = 8;

/// Frames per decoder read (and between cancellation checks).
const BLOCK: usize = 4096;

/// Level steps per decade of amplitude (20 dB).
const STEPS_PER_DECADE: f32 = 255.0 * 20.0 / -FLOOR_DB;

const MAGIC: [u8; 8] = *b"LOREMWF\0";
const VERSION: u32 = 1;

/// Bytes of a cache file before the path.
const HEADER_LEN: usize = 60;

/// Larger files in the cache folder are never read (an entry is about 8 KiB).
const MAX_ENTRY_LEN: u64 = 1 << 20;

/// `FILE_WRITE_ATTRIBUTES`: enough access to change a timestamp.
const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;

/// Abandoned temporary files older than this are deleted when the folder is scanned.
const STALE_TEMP: Duration = Duration::from_secs(600);

/// A CUE region: `(start_ms, end_ms)` of the file (no end: to the end of the file), as
/// in `TrackInfo::start_ms` / `end_ms`.
pub type Region = (u64, Option<u64>);

// ---- levels -----------------------------------------------------------------------

/// One column: peak and RMS as levels (0 = −60 dBFS or quieter, 255 = full scale,
/// linear in dB between).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Column {
    /// Highest |sample| of any channel.
    pub peak: u8,
    /// Root mean square over every sample of every channel.
    pub rms: u8,
}

impl Column {
    /// Height of the peak as a fraction of the full height (0–1).
    pub fn peak_fraction(self) -> f32 {
        f32::from(self.peak) / 255.0
    }

    /// Height of the RMS as a fraction of the full height (0–1).
    pub fn rms_fraction(self) -> f32 {
        f32::from(self.rms) / 255.0
    }
}

/// Level of a linear amplitude (1.0 = full scale): 0 for silence, NaN and anything at
/// or below [`FLOOR_DB`], 255 at full scale and above.
pub fn level(amplitude: f32) -> u8 {
    if amplitude.is_nan() || amplitude <= 0.0 {
        return 0;
    }
    (255.0 + STEPS_PER_DECADE * amplitude.log10())
        .round()
        .clamp(0.0, 255.0) as u8
}

/// Linear amplitude of a level (0 is silence).
pub fn amplitude(level: u8) -> f32 {
    if level == 0 {
        return 0.0;
    }
    10f32.powf((f32::from(level) - 255.0) / STEPS_PER_DECADE)
}

/// Power (amplitude squared) of every level.
fn powers() -> &'static [f32; 256] {
    static TABLE: OnceLock<[f32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| std::array::from_fn(|l| amplitude(l as u8).powi(2)))
}

// ---- waveform ---------------------------------------------------------------------

/// A track's waveform: up to [`MAX_COLUMNS`] columns spanning
/// [`Waveform::duration_ms`] evenly.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Waveform {
    columns: Vec<Column>,
    duration_ms: u64,
}

impl Waveform {
    /// A waveform of `columns` spanning `duration_ms` (tests, previews).
    pub fn new(columns: Vec<Column>, duration_ms: u64) -> Waveform {
        Waveform {
            columns,
            duration_ms,
        }
    }

    /// The columns as measured.
    pub fn raw(&self) -> &[Column] {
        &self.columns
    }

    pub fn len(&self) -> usize {
        self.columns.len()
    }

    /// Nothing was measured (an empty file or region).
    pub fn is_empty(&self) -> bool {
        self.columns.is_empty()
    }

    /// Length of the audio the columns span: what was decoded of the file or region.
    pub fn duration_ms(&self) -> u64 {
        self.duration_ms
    }

    /// Exactly `width` columns, one per pixel. Shrinking merges the columns a pixel
    /// covers (highest peak, power mean of the RMS values); stretching interpolates
    /// linearly between column centres. An empty waveform is silence.
    pub fn columns(&self, width: usize) -> Vec<Column> {
        let n = self.columns.len();
        if n == 0 {
            return vec![Column::default(); width];
        }
        if width <= n {
            let powers = powers();
            return (0..width)
                .map(|x| {
                    // Never empty: n / width >= 1.
                    let merged = &self.columns[x * n / width..(x + 1) * n / width];
                    let peak = merged.iter().map(|c| c.peak).max().unwrap_or(0);
                    let power: f32 = merged.iter().map(|c| powers[usize::from(c.rms)]).sum();
                    Column {
                        peak,
                        rms: level((power / merged.len() as f32).sqrt()),
                    }
                })
                .collect();
        }
        let scale = n as f64 / width as f64;
        (0..width)
            .map(|x| {
                let pos = ((x as f64 + 0.5) * scale - 0.5).clamp(0.0, (n - 1) as f64);
                let i = pos as usize;
                let (a, b) = (self.columns[i], self.columns[(i + 1).min(n - 1)]);
                let t = (pos - i as f64) as f32;
                let mix =
                    |p: u8, q: u8| (f32::from(p) + (f32::from(q) - f32::from(p)) * t).round() as u8;
                Column {
                    peak: mix(a.peak, b.peak),
                    rms: mix(a.rms, b.rms),
                }
            })
            .collect()
    }
}

/// Why there is no waveform.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaveformError {
    /// Stopped by the caller: a newer request, or shutting down.
    Cancelled,
    /// An internet stream: never measured.
    Stream,
    /// The file cannot be opened or decoded: the decoder's short reason
    /// (`file not found`, `unsupported format`, …).
    Decode(String),
}

impl fmt::Display for WaveformError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WaveformError::Cancelled => f.write_str("cancelled"),
            WaveformError::Stream => f.write_str("stream"),
            WaveformError::Decode(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for WaveformError {}

// ---- computing --------------------------------------------------------------------

/// Peak, sum of squares and sample count of a stretch of audio.
#[derive(Clone, Copy, Debug, Default)]
struct Stretch {
    peak: f32,
    squares: f64,
    samples: u64,
}

impl Stretch {
    fn merge(self, other: Stretch) -> Stretch {
        Stretch {
            peak: self.peak.max(other.peak),
            squares: self.squares + other.squares,
            samples: self.samples + other.samples,
        }
    }

    fn column(self) -> Column {
        let rms = if self.samples == 0 {
            0.0
        } else {
            (self.squares / self.samples as f64).sqrt() as f32
        };
        Column {
            peak: level(self.peak),
            rms: level(rms),
        }
    }
}

fn merged(stretches: &[Stretch]) -> Stretch {
    stretches
        .iter()
        .fold(Stretch::default(), |a, &b| a.merge(b))
}

/// Peak |sample| and sum of squares of `samples` (in eight lanes, so it vectorizes).
fn measure(samples: &[f32]) -> (f32, f32) {
    let mut peak = [0.0f32; 8];
    let mut sum = [0.0f32; 8];
    let mut chunks = samples.chunks_exact(8);
    for chunk in &mut chunks {
        for ((p, s), &x) in peak.iter_mut().zip(sum.iter_mut()).zip(chunk) {
            *p = p.max(x.abs());
            *s += x * x;
        }
    }
    let mut p = peak.iter().fold(0.0f32, |a, &b| a.max(b));
    let mut s: f32 = sum.iter().sum();
    for &x in chunks.remainder() {
        p = p.max(x.abs());
        s += x * x;
    }
    (p, s)
}

/// Collects decoded audio into fine columns and bins them into columns at the end.
struct Accumulator {
    /// Frames per fine column.
    fine: u64,
    /// Fewest frames a column may cover.
    min_frames: u64,
    done: Vec<Stretch>,
    current: Stretch,
    current_frames: u64,
}

impl Accumulator {
    /// For audio at `rate` expected to last `frames` (`None`: unknown).
    fn new(rate: u64, frames: Option<u64>) -> Accumulator {
        let min_frames = (rate * MIN_COLUMN_MS / 1000).max(1);
        let fine = match frames {
            Some(f) if f > 0 => f.div_ceil((TARGET_COLUMNS * FINE) as u64),
            _ => min_frames / FINE as u64,
        };
        Accumulator {
            fine: fine.max(1),
            min_frames,
            done: Vec::new(),
            current: Stretch::default(),
            current_frames: 0,
        }
    }

    /// Adds interleaved frames of `channels` samples each.
    fn add(&mut self, mut samples: &[f32], channels: usize) {
        while samples.len() >= channels {
            if self.current_frames == 0 && self.done.len() == MAX_COLUMNS * FINE {
                // Longer than expected: a grid half as fine.
                self.done = self.done.chunks(2).map(merged).collect();
                self.fine *= 2;
            }
            let frames = (samples.len() / channels) as u64;
            let take = (self.fine - self.current_frames).min(frames);
            let (head, rest) = samples.split_at(take as usize * channels);
            let (peak, squares) = measure(head);
            self.current.peak = self.current.peak.max(peak);
            self.current.squares += f64::from(squares);
            self.current.samples += head.len() as u64;
            self.current_frames += take;
            samples = rest;
            if self.current_frames == self.fine {
                self.done.push(std::mem::take(&mut self.current));
                self.current_frames = 0;
            }
        }
    }

    /// The waveform of everything added, spanning `duration_ms`.
    fn finish(mut self, duration_ms: u64) -> Waveform {
        let full = self.done.len();
        if self.current_frames > 0 {
            self.done.push(self.current);
        }
        let fine = &self.done;
        let m = fine.len();
        let group = m
            .div_ceil(MAX_COLUMNS)
            .max(self.min_frames.div_ceil(self.fine) as usize)
            .max(1);
        // At least `group` whole fine columns each (one column when there are fewer).
        let count = (full / group).max(usize::from(m > 0));
        // The fine columns spread evenly, so column k covers k / count of the audio.
        Waveform {
            columns: (0..count)
                .map(|k| merged(&fine[k * m / count..(k + 1) * m / count]).column())
                .collect(),
            duration_ms,
        }
    }
}

fn is_stream(path: &Path) -> bool {
    path.to_str().is_some_and(stream::is_url)
}

fn ms_to_frames(ms: u64, rate: u64) -> u64 {
    u64::try_from(u128::from(ms) * u128::from(rate) / 1000).unwrap_or(u64::MAX)
}

/// Measures the waveform of `path`, or of its CUE region `(start_ms, end_ms)`, by
/// decoding it once (see the module docs). `cancel` is checked before every block of
/// frames; `progress` hears the fraction done (0–1) at most once per percent when the
/// length is known, and 1.0 at the end.
pub fn compute(
    path: &Path,
    region: Option<Region>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(f32),
) -> Result<Waveform, WaveformError> {
    if is_stream(path) {
        return Err(WaveformError::Stream);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err(WaveformError::Cancelled);
    }
    let mut dec = decoder::open(path).map_err(|e| WaveformError::Decode(e.0))?;
    let spec = dec.spec().clone();
    let channels = usize::from(spec.channels.max(1));
    let rate = u64::from(spec.rate.max(1));
    let (start_ms, end_ms) = region.unwrap_or((0, None));
    let start = if start_ms > 0 {
        dec.seek(start_ms).map_err(|e| WaveformError::Decode(e.0))?
    } else {
        0
    };
    // Where the engine stops: the region's end, else the decoder's length.
    let end = match end_ms {
        Some(ms) => Some(ms_to_frames(ms, rate)),
        None => dec.frames(),
    };
    let expected = end.map(|e| e.saturating_sub(start));
    let mut acc = Accumulator::new(rate, expected);
    let mut buf = vec![0.0f32; BLOCK * channels];
    let mut done = 0u64;
    let mut percent = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(WaveformError::Cancelled);
        }
        let mut want = BLOCK;
        if let Some(left) = expected.map(|e| e.saturating_sub(done)) {
            if left == 0 {
                break;
            }
            want = want.min(usize::try_from(left).unwrap_or(BLOCK));
        }
        let n = match dec.read(&mut buf[..want * channels]) {
            Ok(n) => n.min(want),
            Err(e) if done == 0 => return Err(WaveformError::Decode(e.0)),
            // A decode error in the middle ends the track, as in playback.
            Err(_) => 0,
        };
        if n == 0 {
            break;
        }
        acc.add(&buf[..n * channels], channels);
        done += n as u64;
        if let Some(total) = expected.filter(|&t| t > 0) {
            let p = done.min(total) * 100 / total;
            if p > percent {
                percent = p;
                progress(p as f32 / 100.0);
            }
        }
    }
    if percent < 100 {
        progress(1.0);
    }
    Ok(acc.finish(done * 1000 / rate))
}

// ---- disk cache -------------------------------------------------------------------

/// What a cached waveform belongs to: the file as it is now (lower-case path, size,
/// modification time) and the region measured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheKey {
    /// Lower case, backslashes.
    path: String,
    size: u64,
    /// Nanoseconds since 1970 (0 before).
    mtime: u64,
    start_ms: u64,
    end_ms: Option<u64>,
}

impl CacheKey {
    /// The key of `path` (and `region`) as the file is now: `None` for a stream or a
    /// file that cannot be read.
    pub fn of(path: &Path, region: Option<Region>) -> Option<CacheKey> {
        if is_stream(path) {
            return None;
        }
        let meta = fs::metadata(path).ok()?;
        if !meta.is_file() {
            return None;
        }
        let mtime = meta
            .modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX));
        let (start_ms, end_ms) = region.unwrap_or((0, None));
        Some(CacheKey {
            path: path.to_string_lossy().to_lowercase().replace('/', "\\"),
            size: meta.len(),
            mtime,
            start_ms,
            end_ms,
        })
    }

    /// FNV-1a 64 of the key: the cache file's name.
    pub fn digest(&self) -> u64 {
        let mut bytes = Vec::with_capacity(self.path.len() + 33);
        bytes.extend_from_slice(self.path.as_bytes());
        bytes.push(0);
        for v in [
            self.size,
            self.mtime,
            self.start_ms,
            self.end_ms.unwrap_or(u64::MAX),
        ] {
            bytes.extend_from_slice(&v.to_le_bytes());
        }
        fnv1a64(&bytes)
    }
}

/// Cache file name: the key's digest as 16 lower-case hex digits, `.wf`.
fn file_name(digest: u64) -> String {
    format!("{digest:016x}.wf")
}

fn is_entry_name(name: &str) -> bool {
    name.strip_suffix(".wf").is_some_and(|hex| {
        hex.len() == 16
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// `<entry name>.<pid>-<n>.tmp`, as written by [`WaveformCache::store`].
fn is_temp_name(name: &str) -> bool {
    name.ends_with(".tmp")
        && name
            .split_once(".wf.")
            .is_some_and(|(hex, _)| is_entry_name(&format!("{hex}.wf")))
}

fn encode_entry(key: &CacheKey, waveform: &Waveform) -> Vec<u8> {
    let path = key.path.as_bytes();
    let mut b = Vec::with_capacity(HEADER_LEN + path.len() + 2 * waveform.len() + 4);
    b.extend_from_slice(&MAGIC);
    b.extend_from_slice(&VERSION.to_le_bytes());
    b.extend_from_slice(&(waveform.len() as u32).to_le_bytes());
    for v in [
        waveform.duration_ms,
        key.size,
        key.mtime,
        key.start_ms,
        key.end_ms.unwrap_or(u64::MAX),
    ] {
        b.extend_from_slice(&v.to_le_bytes());
    }
    b.extend_from_slice(&(path.len() as u32).to_le_bytes());
    b.extend_from_slice(path);
    for c in &waveform.columns {
        b.extend_from_slice(&[c.peak, c.rms]);
    }
    let sum = fnv1a32(&b);
    b.extend_from_slice(&sum.to_le_bytes());
    b
}

/// Little-endian reader over a byte slice.
struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(n)?;
        self.0 = rest;
        Some(head)
    }

    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
    }

    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.take(8)?.try_into().ok()?))
    }
}

/// The waveform in a cache file, if the file is one (magic, version, length,
/// checksum) and belongs to `key`.
fn decode_entry(data: &[u8], key: &CacheKey) -> Option<Waveform> {
    if data.len() < HEADER_LEN + 4 || data[..8] != MAGIC {
        return None;
    }
    let (body, sum) = data.split_at(data.len() - 4);
    if fnv1a32(body).to_le_bytes() != sum {
        return None;
    }
    let mut r = Bytes(&body[8..]);
    if r.u32()? != VERSION {
        return None;
    }
    let n = r.u32()? as usize;
    let duration_ms = r.u64()?;
    let (size, mtime, start_ms, end) = (r.u64()?, r.u64()?, r.u64()?, r.u64()?);
    let path_len = r.u32()? as usize;
    let path = r.take(path_len)?;
    let columns = r.take(n.checked_mul(2)?)?;
    let end_ms = (end != u64::MAX).then_some(end);
    if !r.0.is_empty()
        || path != key.path.as_bytes()
        || (size, mtime, start_ms, end_ms) != (key.size, key.mtime, key.start_ms, key.end_ms)
    {
        return None;
    }
    Some(Waveform {
        columns: columns
            .chunks_exact(2)
            .map(|c| Column {
                peak: c[0],
                rms: c[1],
            })
            .collect(),
        duration_ms,
    })
}

/// One cache file.
struct Entry {
    path: PathBuf,
    size: u64,
    /// Last write = last use.
    used: SystemTime,
}

#[derive(Debug)]
struct CacheState {
    /// Total size of the entries as last scanned plus later writes (`None`: unknown).
    total: Option<u64>,
    /// Last timestamp handed out.
    last_stamp: SystemTime,
}

/// The disk cache of waveforms (see the module docs). `Send + Sync`; every method
/// blocks on file I/O.
#[derive(Debug)]
pub struct WaveformCache {
    dir: PathBuf,
    limit: u64,
    state: Mutex<CacheState>,
    /// Serialises pruning within the process.
    pruning: Mutex<()>,
}

impl WaveformCache {
    /// A cache in `dir` (created on the first store) holding up to `limit` bytes.
    pub fn new(dir: impl Into<PathBuf>, limit: u64) -> WaveformCache {
        WaveformCache {
            dir: dir.into(),
            limit,
            state: Mutex::new(CacheState {
                total: None,
                last_stamp: UNIX_EPOCH,
            }),
            pruning: Mutex::new(()),
        }
    }

    /// The app's cache: `paths.waveform_dir()` with [`DEFAULT_CACHE_LIMIT`].
    pub fn for_paths(paths: &crate::config::Paths) -> WaveformCache {
        WaveformCache::new(paths.waveform_dir(), DEFAULT_CACHE_LIMIT)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn limit(&self) -> u64 {
        self.limit
    }

    /// Path of the entry for `key`, whether or not it exists.
    pub fn path(&self, key: &CacheKey) -> PathBuf {
        self.dir.join(file_name(key.digest()))
    }

    /// The waveform stored for `key`, marked as just used. A missing, foreign,
    /// damaged or outdated file is a miss.
    pub fn load(&self, key: &CacheKey) -> Option<Waveform> {
        let path = self.path(key);
        if fs::metadata(&path).ok()?.len() > MAX_ENTRY_LEN {
            return None;
        }
        let waveform = decode_entry(&fs::read(&path).ok()?, key)?;
        // A failed stamp only costs recency (e.g. the entry was just pruned).
        let _ = OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .open(&path)
            .and_then(|f| f.set_modified(self.stamp()));
        Some(waveform)
    }

    /// Stores `waveform` for `key`, replacing an older entry, and prunes once the
    /// entries take more than the limit.
    pub fn store(&self, key: &CacheKey, waveform: &Waveform) -> io::Result<()> {
        static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
        let bytes = encode_entry(key, waveform);
        fs::create_dir_all(&self.dir)?;
        let target = self.path(key);
        let temp = self.dir.join(format!(
            "{}.{}-{}.tmp",
            file_name(key.digest()),
            std::process::id(),
            TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let written = File::create(&temp).and_then(|mut f| {
            f.write_all(&bytes)?;
            f.set_modified(self.stamp())
        });
        let old_size = fs::metadata(&target).map_or(0, |m| m.len());
        if let Err(e) = written.and_then(|()| fs::rename(&temp, &target)) {
            let _ = fs::remove_file(&temp);
            return Err(e);
        }
        let over = {
            let mut state = self.lock();
            match state.total.as_mut() {
                Some(total) => {
                    *total = total.saturating_sub(old_size) + bytes.len() as u64;
                    *total > self.limit
                }
                None => true,
            }
        };
        if over {
            self.prune();
        }
        Ok(())
    }

    /// When the entries take more than the limit, deletes the least recently used
    /// ones until they take at most 7/8 of it. Returns the remaining total.
    pub fn prune(&self) -> u64 {
        let _guard = self.pruning.lock().unwrap_or_else(PoisonError::into_inner);
        let mut entries = self.scan();
        entries.sort_by(|a, b| a.used.cmp(&b.used).then_with(|| a.path.cmp(&b.path)));
        let mut total: u64 = entries.iter().map(|e| e.size).sum();
        if total > self.limit {
            let target = self.limit / 8 * 7;
            for entry in &entries {
                if total <= target {
                    break;
                }
                match fs::remove_file(&entry.path) {
                    Ok(()) => total -= entry.size,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => total -= entry.size,
                    Err(_) => {}
                }
            }
        }
        self.lock().total = Some(total);
        total
    }

    /// Total size of the entries (scans the folder).
    pub fn total_size(&self) -> u64 {
        self.scan().iter().map(|e| e.size).sum()
    }

    /// The entries; deletes abandoned temporary files on the way. Other files in the
    /// folder are left alone.
    fn scan(&self) -> Vec<Entry> {
        let Ok(dir) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let now = SystemTime::now();
        let mut entries = Vec::new();
        for item in dir.flatten() {
            let Ok(name) = item.file_name().into_string() else {
                continue;
            };
            let Ok(meta) = item.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let modified = meta.modified().unwrap_or(UNIX_EPOCH);
            if is_entry_name(&name) {
                entries.push(Entry {
                    path: item.path(),
                    size: meta.len(),
                    used: modified,
                });
            } else if is_temp_name(&name)
                && now.duration_since(modified).unwrap_or_default() > STALE_TEMP
            {
                let _ = fs::remove_file(item.path());
            }
        }
        entries
    }

    /// A last-use timestamp: now, but always later than the previous one.
    fn stamp(&self) -> SystemTime {
        let mut state = self.lock();
        let now = SystemTime::now();
        let stamp = if now > state.last_stamp {
            now
        } else {
            state.last_stamp + Duration::from_micros(1)
        };
        state.last_stamp = stamp;
        stamp
    }

    fn lock(&self) -> MutexGuard<'_, CacheState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

// ---- service ----------------------------------------------------------------------

/// A finished request.
#[derive(Clone, Debug, PartialEq)]
pub struct WaveformResult {
    /// The key given to [`WaveformService::request`].
    pub key: u64,
    /// The waveform, or why there is none (never [`WaveformError::Cancelled`]).
    pub waveform: Result<Waveform, WaveformError>,
    /// Read from the disk cache rather than decoded.
    pub cached: bool,
}

/// How the service measures: [`compute`] without progress reports, or a stand-in in
/// tests.
pub type ComputeFn =
    dyn Fn(&Path, Option<Region>, &AtomicBool) -> Result<Waveform, WaveformError> + Send + Sync;

/// A track to measure.
#[derive(Clone, Debug, PartialEq)]
struct Job {
    path: PathBuf,
    region: Region,
}

impl Job {
    fn new(path: &Path, region: Option<Region>) -> Job {
        Job {
            path: path.to_path_buf(),
            region: region.unwrap_or((0, None)),
        }
    }
}

/// The job on the worker.
struct Running {
    job: Job,
    /// `(key, request number)` to answer; `None` for a prefetch.
    answer: Option<(u64, u64)>,
    cancel: Arc<AtomicBool>,
}

#[derive(Default)]
struct State {
    /// The latest request not started yet: job, key, request number.
    pending: Option<(Job, u64, u64)>,
    /// The track to measure into the cache once nothing is requested.
    prefetch: Option<Job>,
    running: Option<Running>,
    /// The answer to the latest request, until taken.
    result: Option<WaveformResult>,
    /// Number of the latest request (or cancel): older ones are never answered.
    seq: u64,
    shutdown: bool,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    /// Set while an `APP_WAVEFORM` message is pending (coalesces wake-ups).
    posted: AtomicBool,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Measures waveforms on one worker thread (see the module docs). Dropping it cancels
/// the running job and joins the thread.
pub struct WaveformService {
    shared: Arc<Shared>,
    caching: bool,
    thread: Option<JoinHandle<()>>,
}

impl WaveformService {
    /// Starts the worker with [`compute`]; `cache` keeps the results (none: always
    /// decode), `poster` wakes the UI (none in tests).
    pub fn start(cache: Option<WaveformCache>, poster: Option<Poster>) -> WaveformService {
        let quiet = |path: &Path, region: Option<Region>, cancel: &AtomicBool| {
            compute(path, region, cancel, &mut |_| {})
        };
        WaveformService::with_compute(cache, poster, Arc::new(quiet))
    }

    /// [`WaveformService::start`] measuring with `compute`.
    pub fn with_compute(
        cache: Option<WaveformCache>,
        poster: Option<Poster>,
        compute: Arc<ComputeFn>,
    ) -> WaveformService {
        let shared = Arc::new(Shared {
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
            posted: AtomicBool::new(false),
        });
        let caching = cache.is_some();
        let worker = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("lorem-waveform".into())
            .spawn(move || work(&worker, cache.as_ref(), &*compute, poster))
            .ok();
        WaveformService {
            shared,
            caching,
            thread,
        }
    }

    /// Measures `path` (or its CUE region) for the UI, from the cache when it has it.
    /// Cancels the running job unless that measures the same track (then it answers
    /// this request instead). The answer is announced by [`APP_WAVEFORM`] and
    /// collected with [`take`](Self::take); only the latest request is ever answered.
    pub fn request(&self, key: u64, path: &Path, region: Option<Region>) {
        let job = Job::new(path, region);
        let mut guard = self.shared.lock();
        let state = &mut *guard;
        state.seq += 1;
        state.result = None;
        if state.prefetch.as_ref() == Some(&job) {
            state.prefetch = None;
        }
        if let Some(run) = state.running.as_mut() {
            if run.job == job && !run.cancel.load(Ordering::Relaxed) {
                run.answer = Some((key, state.seq));
                state.pending = None;
                return;
            }
            run.cancel.store(true, Ordering::Relaxed);
            if run.answer.is_none() && state.prefetch.is_none() {
                // A prefetch stopped for this request runs again afterwards.
                state.prefetch = Some(run.job.clone());
            }
        }
        state.pending = Some((job, key, state.seq));
        drop(guard);
        self.shared.wake.notify_one();
    }

    /// Measures `path` (or its CUE region) into the cache while nothing is requested,
    /// so that requesting it later is a cache hit (the next track). Never answered;
    /// the newest prefetch replaces an older one, and a prefetch stopped by a request
    /// runs again after it. Does nothing without a cache or for a stream.
    pub fn prefetch(&self, path: &Path, region: Option<Region>) {
        if !self.caching || is_stream(path) {
            return;
        }
        let job = Job::new(path, region);
        let mut guard = self.shared.lock();
        let state = &mut *guard;
        if state.pending.as_ref().is_some_and(|(j, ..)| *j == job) {
            return;
        }
        if let Some(run) = state.running.as_ref() {
            if run.job == job && !run.cancel.load(Ordering::Relaxed) {
                return;
            }
            if run.answer.is_none() {
                run.cancel.store(true, Ordering::Relaxed);
            }
        }
        state.prefetch = Some(job);
        drop(guard);
        self.shared.wake.notify_one();
    }

    /// Drops every request and prefetch and stops the running job (e.g. playback
    /// stopped or a stream started): nothing is answered until the next request.
    pub fn cancel(&self) {
        let mut state = self.shared.lock();
        state.seq += 1;
        state.pending = None;
        state.prefetch = None;
        state.result = None;
        if let Some(run) = state.running.as_ref() {
            run.cancel.store(true, Ordering::Relaxed);
        }
    }

    /// The answer to the latest request, once it is there (re-arms the wake-up).
    pub fn take(&self) -> Option<WaveformResult> {
        self.shared.posted.store(false, Ordering::Release);
        self.shared.lock().result.take()
    }

    /// Nothing is pending, prefetching or running.
    pub fn is_idle(&self) -> bool {
        let state = self.shared.lock();
        state.pending.is_none() && state.prefetch.is_none() && state.running.is_none()
    }
}

impl Drop for WaveformService {
    fn drop(&mut self) {
        {
            let mut state = self.shared.lock();
            state.shutdown = true;
            state.pending = None;
            state.prefetch = None;
            if let Some(run) = state.running.as_ref() {
                run.cancel.store(true, Ordering::Relaxed);
            }
        }
        self.shared.wake.notify_all();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// The worker: requests first, then prefetches, until shut down.
fn work(
    shared: &Shared,
    cache: Option<&WaveformCache>,
    compute: &ComputeFn,
    poster: Option<Poster>,
) {
    // Media Foundation decoders are cheaper on a thread that stays in the MTA.
    let _com = ComGuard::mta();
    loop {
        let (job, cancel) = {
            let mut state = shared.lock();
            loop {
                if state.shutdown {
                    return;
                }
                let next = match state.pending.take() {
                    Some((job, key, seq)) => Some((job, Some((key, seq)))),
                    None => state.prefetch.take().map(|job| (job, None)),
                };
                if let Some((job, answer)) = next {
                    let cancel = Arc::new(AtomicBool::new(false));
                    state.running = Some(Running {
                        job: job.clone(),
                        answer,
                        cancel: Arc::clone(&cancel),
                    });
                    break (job, cancel);
                }
                state = shared
                    .wake
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
        };
        let (waveform, cached) = measure_job(&job, &cancel, cache, compute);
        let mut state = shared.lock();
        let answer = state.running.take().and_then(|r| r.answer);
        let Some((key, seq)) = answer else {
            continue;
        };
        if seq != state.seq || waveform == Err(WaveformError::Cancelled) {
            continue;
        }
        state.result = Some(WaveformResult {
            key,
            waveform,
            cached,
        });
        drop(state);
        if !shared.posted.swap(true, Ordering::AcqRel) {
            if let Some(p) = poster {
                p.post(APP_WAVEFORM, 0, 0);
            }
        }
    }
}

/// A job's waveform from the cache, else computed (and stored); true when cached.
fn measure_job(
    job: &Job,
    cancel: &AtomicBool,
    cache: Option<&WaveformCache>,
    compute: &ComputeFn,
) -> (Result<Waveform, WaveformError>, bool) {
    // The file as it is before decoding: if it changes meanwhile, the entry keeps the
    // old identity and is a miss later, never a stale hit.
    let cache = cache.zip(CacheKey::of(&job.path, Some(job.region)));
    if let Some((cache, key)) = &cache {
        if let Some(waveform) = cache.load(key) {
            return (Ok(waveform), true);
        }
    }
    let result = compute(&job.path, Some(job.region), cancel);
    if let (Ok(waveform), Some((cache, key))) = (&result, &cache) {
        if let Err(e) = cache.store(key, waveform) {
            crate::log_warn!("waveform cache: {e}");
        }
    }
    (result, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn col(peak: u8, rms: u8) -> Column {
        Column { peak, rms }
    }

    #[test]
    fn levels_follow_the_db_scale() {
        assert_eq!(level(0.0), 0);
        assert_eq!(level(-1.0), 0);
        assert_eq!(level(f32::NAN), 0);
        assert_eq!(level(0.001), 0); // −60 dB
        assert_eq!(level(0.0005), 0);
        assert_eq!(level(0.01), 85); // −40 dB: a third of the height
        assert_eq!(level(0.1), 170); // −20 dB
        assert_eq!(level(0.5), 229); // −6 dB
        assert_eq!(level(std::f32::consts::FRAC_1_SQRT_2), 242); // −3 dB
        assert_eq!(level(1.0), 255);
        assert_eq!(level(4.0), 255);
        assert_eq!(level(f32::INFINITY), 255);
        assert_eq!(amplitude(0), 0.0);
        assert_eq!(amplitude(255), 1.0);
        for l in 1..=255u8 {
            assert_eq!(level(amplitude(l)), l);
        }
        assert_eq!(col(255, 0).peak_fraction(), 1.0);
        assert_eq!(col(0, 51).rms_fraction(), 0.2);
    }

    #[test]
    fn measure_covers_every_lane_and_the_remainder() {
        let mut s = vec![0.0f32; 21];
        s[3] = -0.75;
        s[20] = 0.5;
        let (peak, squares) = measure(&s);
        assert_eq!(peak, 0.75);
        assert!((squares - (0.5625 + 0.25)).abs() < 1e-6);
        s[20] = -0.9;
        assert_eq!(measure(&s).0, 0.9);
        assert_eq!(measure(&[]), (0.0, 0.0));
    }

    /// `frames` frames of a constant stereo `value` through an accumulator.
    fn run(rate: u64, expected: Option<u64>, frames: usize, value: f32) -> Waveform {
        let mut acc = Accumulator::new(rate, expected);
        let block = vec![value; 2 * 1000];
        let mut left = frames;
        while left > 0 {
            let n = left.min(1000);
            acc.add(&block[..2 * n], 2);
            left -= n;
        }
        acc.finish(frames as u64 * 1000 / rate)
    }

    #[test]
    fn column_count_follows_the_length() {
        // Long tracks: about 4032 columns when the length is right.
        let w = run(44_100, Some(13_230_000), 13_230_000, 0.5);
        assert!((4000..=MAX_COLUMNS).contains(&w.len()), "{}", w.len());
        assert!(w.raw().iter().all(|c| *c == col(229, 229)));
        assert_eq!(w.duration_ms(), 300_000);
        // A little longer than said still fits; much longer or shorter costs columns
        // but never goes over the maximum.
        for (said, real) in [
            (Some(1_000_000), 1_010_000),
            (Some(1_000_000), 3_000_000),
            (Some(3_000_000), 1_000_000),
            (None, 1_000_000),
            (None, 10_000_000),
        ] {
            let w = run(44_100, said, real, 0.25);
            assert!(
                (1024..=MAX_COLUMNS).contains(&w.len()),
                "{said:?} {real}: {}",
                w.len()
            );
        }
        assert!(run(44_100, Some(3_000_000), 3_030_000, 0.1).len() >= 4000);
        // Short tracks: at least 10 ms a column (22.7 s: at most 2267 columns).
        let n = run(44_100, Some(1_000_000), 1_000_000, 0.5).len();
        assert!((2100..=2267).contains(&n), "{n}");
        assert_eq!(run(44_100, Some(44_100), 44_100, 0.5).len(), 99);
        assert_eq!(run(8_000, None, 8_000, 0.5).len(), 100);
        assert_eq!(run(8_000, None, 8_079, 0.5).len(), 100);
        assert_eq!(run(44_100, Some(44_100), 300, 0.5).len(), 1);
        assert_eq!(run(44_100, Some(44_100), 1, 0.5).len(), 1);
        let empty = run(44_100, Some(0), 0, 0.5);
        assert!(empty.is_empty());
        assert_eq!(empty.duration_ms(), 0);
    }

    #[test]
    fn columns_hold_peak_and_rms_of_their_stretch() {
        // 10 ms columns at 1 kHz: a column of 5 frames at 1.0 and 5 at 0.0.
        let mut acc = Accumulator::new(1000, Some(20));
        let mut s = Vec::new();
        for i in 0..20 {
            let v = if i % 10 < 5 { 1.0 } else { 0.0 };
            s.extend_from_slice(&[v, -v]);
        }
        acc.add(&s, 2);
        let w = acc.finish(20);
        assert_eq!(w.raw(), [col(255, level(0.5f32.sqrt())); 2]);
    }

    #[test]
    fn resampling_merges_and_interpolates() {
        let w = Waveform::new(vec![col(10, 0), col(200, 170), col(0, 0), col(90, 85)], 40);
        assert_eq!(w.columns(4), w.raw());
        // Shrinking: highest peak, power mean of the RMS values.
        let two = w.columns(2);
        assert_eq!(two[0].peak, 200);
        assert_eq!(two[0].rms, level((0.01f32 / 2.0).sqrt()));
        assert_eq!(two[1], col(90, level((0.0001f32 / 2.0).sqrt())));
        assert_eq!(w.columns(1)[0].peak, 200);
        // Stretching: the ends keep their values, the steps in between are blended.
        let wide = w.columns(16);
        assert_eq!(wide.len(), 16);
        assert_eq!((wide[0], wide[15]), (col(10, 0), col(90, 85)));
        assert!(wide.windows(2).all(|p| p[0].peak.abs_diff(p[1].peak) <= 51));
        assert!(wide.iter().any(|c| c.peak > 10 && c.peak < 200));
        // Edge cases.
        assert!(w.columns(0).is_empty());
        assert_eq!(Waveform::default().columns(3), [Column::default(); 3]);
        let one = Waveform::new(vec![col(7, 3)], 5);
        assert_eq!(one.columns(5), [col(7, 3); 5]);
    }

    fn key() -> CacheKey {
        CacheKey {
            path: "c:\\music\\a.flac".into(),
            size: 1234,
            mtime: 1_700_000_000_000_000_000,
            start_ms: 2000,
            end_ms: Some(4000),
        }
    }

    #[test]
    fn entries_round_trip_and_reject_anything_else() {
        let k = key();
        let w = Waveform::new((0..=255u8).map(|v| col(v, v / 2)).collect(), 2000);
        let bytes = encode_entry(&k, &w);
        assert_eq!(bytes.len(), HEADER_LEN + k.path.len() + 2 * 256 + 4);
        assert_eq!(decode_entry(&bytes, &k), Some(w.clone()));
        let empty = Waveform::default();
        assert_eq!(decode_entry(&encode_entry(&k, &empty), &k), Some(empty));
        // Another file, size, time or region.
        let mut other = k.clone();
        other.path.push('x');
        assert_eq!(decode_entry(&bytes, &other), None);
        for change in 0..4 {
            let mut o = k.clone();
            match change {
                0 => o.size += 1,
                1 => o.mtime += 100,
                2 => o.start_ms = 0,
                _ => o.end_ms = None,
            }
            assert_eq!(decode_entry(&bytes, &o), None, "change {change}");
        }
        // Truncated, extended, flipped, foreign or of another version.
        for len in 0..bytes.len() {
            assert_eq!(decode_entry(&bytes[..len], &k), None, "length {len}");
        }
        let mut longer = bytes.clone();
        longer.push(0);
        assert_eq!(decode_entry(&longer, &k), None);
        for i in (0..bytes.len()).step_by(7) {
            let mut b = bytes.clone();
            b[i] ^= 0x10;
            assert_eq!(decode_entry(&b, &k), None, "byte {i}");
        }
        let mut v2 = bytes.clone();
        v2[8] = 2;
        let n = v2.len() - 4;
        let sum = fnv1a32(&v2[..n]).to_le_bytes();
        v2[n..].copy_from_slice(&sum);
        assert_eq!(decode_entry(&v2, &k), None);
        assert_eq!(decode_entry(b"RIFF\0\0\0\0WAVEfmt ", &k), None);
    }

    #[test]
    fn digest_covers_every_field() {
        let k = key();
        assert_eq!(k.digest(), key().digest());
        let mut seen = vec![k.digest()];
        for change in 0..5 {
            let mut o = key();
            match change {
                0 => o.path = "c:\\music\\b.flac".into(),
                1 => o.size = 0,
                2 => o.mtime = 0,
                3 => o.start_ms = 1,
                _ => o.end_ms = None,
            }
            assert!(!seen.contains(&o.digest()), "change {change}");
            seen.push(o.digest());
        }
    }

    #[test]
    fn file_names() {
        assert_eq!(file_name(0x0123_4567_89ab_cdef), "0123456789abcdef.wf");
        assert!(is_entry_name("0123456789abcdef.wf"));
        for bad in [
            "0123456789ABCDEF.wf",
            "0123456789abcde.wf",
            "0123456789abcdef.wfx",
            "0123456789abcdef.wf.12-0.tmp",
            "notes.txt",
        ] {
            assert!(!is_entry_name(bad), "{bad}");
        }
        assert!(is_temp_name("0123456789abcdef.wf.12-0.tmp"));
        assert!(!is_temp_name("0123456789abcdef.wf"));
        assert!(!is_temp_name("other.wf.1-2.tmp"));
    }

    #[test]
    fn streams_are_never_measured_or_keyed() {
        let cancel = AtomicBool::new(false);
        for url in ["http://radio.example/live", "HTTPS://radio.example/a.mp3"] {
            let r = compute(Path::new(url), None, &cancel, &mut |_| {});
            assert_eq!(r, Err(WaveformError::Stream));
            assert_eq!(CacheKey::of(Path::new(url), None), None);
        }
        let missing = std::env::temp_dir().join("lorem-waveform-missing.flac");
        let r = compute(&missing, None, &cancel, &mut |_| {});
        assert_eq!(r, Err(WaveformError::Decode("file not found".into())));
        assert_eq!(CacheKey::of(&missing, None), None);
    }
}

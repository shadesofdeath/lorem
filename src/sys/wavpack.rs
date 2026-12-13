//! WavPack (`third_party/wavpack`, BSD-3-Clause): decoding through stream-reader callbacks
//! over `std::fs::File` (Unicode and long paths behave like every other file), and
//! encoding: streaming to files through the block output ([`WavPackWriter`], the
//! converter) or into memory ([`encode`], test fixtures).

use super::hash::Md5;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::ptr::{self, NonNull};

const OPEN_WVC: c_int = 0x1;
const OPEN_NORMALIZE: c_int = 0x10;
const OPEN_DSD_AS_PCM: c_int = 0x200;

pub const MODE_WVC: i32 = 0x1;
pub const MODE_LOSSLESS: i32 = 0x2;
pub const MODE_HYBRID: i32 = 0x4;
pub const MODE_FLOAT: i32 = 0x8;
const QMODE_DSD_AUDIO: c_int = 0x30;

const CONFIG_HYBRID_FLAG: c_int = 0x8;
const CONFIG_HIGH_FLAG: c_int = 0x800;
const CONFIG_CREATE_WVC: c_int = 0x80000;

const SEEK_SET: c_int = 0;
const SEEK_CUR: c_int = 1;
const SEEK_END: c_int = 2;

#[repr(C)]
struct WavpackContext {
    _private: [u8; 0],
}

#[repr(C)]
struct WavpackStreamReader64 {
    read_bytes: Option<extern "C" fn(*mut c_void, *mut c_void, i32) -> i32>,
    write_bytes: Option<extern "C" fn(*mut c_void, *mut c_void, i32) -> i32>,
    get_pos: Option<extern "C" fn(*mut c_void) -> i64>,
    set_pos_abs: Option<extern "C" fn(*mut c_void, i64) -> c_int>,
    set_pos_rel: Option<extern "C" fn(*mut c_void, i64, c_int) -> c_int>,
    push_back_byte: Option<extern "C" fn(*mut c_void, c_int) -> c_int>,
    get_length: Option<extern "C" fn(*mut c_void) -> i64>,
    can_seek: Option<extern "C" fn(*mut c_void) -> c_int>,
    truncate_here: Option<extern "C" fn(*mut c_void) -> c_int>,
    close: Option<extern "C" fn(*mut c_void) -> c_int>,
}

#[repr(C)]
struct WavpackConfig {
    bitrate: f32,
    shaping_weight: f32,
    bits_per_sample: c_int,
    bytes_per_sample: c_int,
    qmode: c_int,
    flags: c_int,
    xmode: c_int,
    num_channels: c_int,
    float_norm_exp: c_int,
    block_samples: i32,
    worker_threads: i32,
    sample_rate: i32,
    channel_mask: i32,
    md5_checksum: [u8; 16],
    md5_read: u8,
    num_tag_strings: c_int,
    tag_strings: *mut *mut c_char,
}

type BlockOutput = extern "C" fn(*mut c_void, *mut c_void, i32) -> c_int;

extern "C" {
    fn WavpackOpenFileInputEx64(
        reader: *mut WavpackStreamReader64,
        wv_id: *mut c_void,
        wvc_id: *mut c_void,
        error: *mut c_char,
        flags: c_int,
        norm_offset: c_int,
    ) -> *mut WavpackContext;
    fn WavpackGetMode(wpc: *mut WavpackContext) -> c_int;
    fn WavpackGetQualifyMode(wpc: *mut WavpackContext) -> c_int;
    fn WavpackGetNumSamples64(wpc: *mut WavpackContext) -> i64;
    fn WavpackGetSampleRate(wpc: *mut WavpackContext) -> u32;
    fn WavpackGetBitsPerSample(wpc: *mut WavpackContext) -> c_int;
    fn WavpackGetBytesPerSample(wpc: *mut WavpackContext) -> c_int;
    fn WavpackGetNumChannels(wpc: *mut WavpackContext) -> c_int;
    fn WavpackGetChannelMask(wpc: *mut WavpackContext) -> c_int;
    fn WavpackGetAverageBitrate(wpc: *mut WavpackContext, count_wvc: c_int) -> f64;
    fn WavpackUnpackSamples(wpc: *mut WavpackContext, buffer: *mut i32, samples: u32) -> u32;
    fn WavpackSeekSample64(wpc: *mut WavpackContext, sample: i64) -> c_int;
    fn WavpackGetNumErrors(wpc: *mut WavpackContext) -> c_int;
    fn WavpackCloseFile(wpc: *mut WavpackContext) -> *mut WavpackContext;
    fn WavpackGetErrorMessage(wpc: *mut WavpackContext) -> *mut c_char;
    fn WavpackGetLibraryVersionString() -> *const c_char;

    fn WavpackOpenFileOutput(
        blockout: BlockOutput,
        wv_id: *mut c_void,
        wvc_id: *mut c_void,
    ) -> *mut WavpackContext;
    fn WavpackSetConfiguration64(
        wpc: *mut WavpackContext,
        config: *mut WavpackConfig,
        total_samples: i64,
        chan_ids: *const u8,
    ) -> c_int;
    fn WavpackPackInit(wpc: *mut WavpackContext) -> c_int;
    fn WavpackPackSamples(wpc: *mut WavpackContext, buffer: *mut i32, count: u32) -> c_int;
    fn WavpackFlushSamples(wpc: *mut WavpackContext) -> c_int;
    fn WavpackStoreMD5Sum(wpc: *mut WavpackContext, data: *mut u8) -> c_int;
    fn WavpackUpdateNumSamples(wpc: *mut WavpackContext, first_block: *mut c_void);
}

/// WavPack library version, e.g. `5.9.0`.
pub fn version() -> String {
    // SAFETY: WavPack returns a pointer to a static NUL-terminated string.
    let p = unsafe { WavpackGetLibraryVersionString() };
    if p.is_null() {
        return String::new();
    }
    // SAFETY: non-null static C string (see above).
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// One input file seen through the stream-reader callbacks.
struct Stream {
    file: BufReader<File>,
    /// Position of the next byte `file` returns.
    pos: u64,
    len: u64,
    /// A byte handed back with `push_back_byte` (returned before `file` is read again).
    pushback: Option<u8>,
}

impl Stream {
    fn new(file: File) -> Stream {
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        Stream {
            file: BufReader::with_capacity(64 * 1024, file),
            pos: 0,
            len,
            pushback: None,
        }
    }

    fn logical_pos(&self) -> u64 {
        self.pos - u64::from(self.pushback.is_some())
    }

    fn seek_to(&mut self, target: i64) -> c_int {
        let Ok(target) = u64::try_from(target) else {
            return -1;
        };
        self.pushback = None;
        let delta = target as i128 - self.pos as i128;
        let moved = if delta.unsigned_abs() <= 64 * 1024 {
            self.file.seek_relative(delta as i64).map(|_| target)
        } else {
            self.file.seek(SeekFrom::Start(target))
        };
        match moved {
            Ok(_) => {
                self.pos = target;
                0
            }
            Err(_) => -1,
        }
    }
}

/// The `Stream` behind a callback id.
fn stream<'a>(id: *mut c_void) -> Option<&'a mut Stream> {
    // SAFETY: every id handed to WavPack is a `Box<Stream>` leaked by `Reader::open` and
    // freed only after WavpackCloseFile, so it is valid here; WavPack calls back only
    // from inside calls made through `&mut Reader`, so no other reference exists.
    unsafe { id.cast::<Stream>().as_mut() }
}

extern "C" fn cb_read(id: *mut c_void, data: *mut c_void, bcount: i32) -> i32 {
    let (Some(s), Ok(count)) = (stream(id), usize::try_from(bcount)) else {
        return 0;
    };
    if data.is_null() || count == 0 {
        return 0;
    }
    // SAFETY: WavPack passes a buffer of at least `bcount` writable bytes.
    let buf = unsafe { std::slice::from_raw_parts_mut(data.cast::<u8>(), count) };
    let mut n = 0;
    if let Some(b) = s.pushback.take() {
        if let Some(first) = buf.first_mut() {
            *first = b;
            n = 1;
        }
    }
    while n < buf.len() {
        match s.file.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => {
                n += k;
                s.pos += k as u64;
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    n as i32
}

extern "C" fn cb_write(_id: *mut c_void, _data: *mut c_void, _bcount: i32) -> i32 {
    0
}

extern "C" fn cb_get_pos(id: *mut c_void) -> i64 {
    stream(id).map_or(-1, |s| s.logical_pos() as i64)
}

extern "C" fn cb_set_pos_abs(id: *mut c_void, pos: i64) -> c_int {
    stream(id).map_or(-1, |s| s.seek_to(pos))
}

extern "C" fn cb_set_pos_rel(id: *mut c_void, delta: i64, mode: c_int) -> c_int {
    let Some(s) = stream(id) else {
        return -1;
    };
    let base = match mode {
        SEEK_SET => 0,
        SEEK_CUR => s.logical_pos() as i64,
        SEEK_END => s.len as i64,
        _ => return -1,
    };
    s.seek_to(base.saturating_add(delta))
}

extern "C" fn cb_push_back(id: *mut c_void, c: c_int) -> c_int {
    match (stream(id), u8::try_from(c)) {
        (Some(s), Ok(b)) if s.pushback.is_none() && s.pos > 0 => {
            s.pushback = Some(b);
            c
        }
        _ => -1,
    }
}

extern "C" fn cb_get_length(id: *mut c_void) -> i64 {
    stream(id).map_or(0, |s| s.len as i64)
}

extern "C" fn cb_can_seek(_id: *mut c_void) -> c_int {
    1
}

extern "C" fn cb_truncate(_id: *mut c_void) -> c_int {
    -1
}

/// Stream properties of an open file.
#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    pub rate: u32,
    pub channels: u16,
    /// Bits per sample of the source (32 for float).
    pub bits: u16,
    /// Container width of the unpacked integer samples (1–4 bytes).
    pub bytes_per_sample: u16,
    /// `MODE_*` flags.
    pub mode: i32,
    /// Total samples per channel, when known.
    pub samples: Option<u64>,
    /// Speaker mask (`SPEAKER_*`), 0 when not stored.
    pub channel_mask: u32,
    /// Average bitrate in bits per second (including the correction file).
    pub bitrate: f64,
    /// DSD source, delivered as 24-bit PCM decimated by 8.
    pub dsd: bool,
}

impl Info {
    pub fn float(&self) -> bool {
        self.mode & MODE_FLOAT != 0
    }

    /// Lossless, or hybrid with its correction file in use.
    pub fn lossless(&self) -> bool {
        self.mode & MODE_LOSSLESS != 0
    }

    pub fn hybrid(&self) -> bool {
        self.mode & MODE_HYBRID != 0
    }

    pub fn correction(&self) -> bool {
        self.mode & MODE_WVC != 0
    }
}

/// An open WavPack file (and its `.wvc` correction file, if given).
pub struct Reader {
    ctx: NonNull<WavpackContext>,
    callbacks: *mut WavpackStreamReader64,
    wv: *mut Stream,
    wvc: *mut Stream,
    channels: usize,
}

// SAFETY: the context, the callback table and both streams are owned by this value and
// used only through `&mut self`; WavPack runs no threads here (built without
// ENABLE_THREADS) and keeps no global state for a context.
unsafe impl Send for Reader {}

impl Reader {
    /// Opens `wv`, using `wvc` as the correction file of a hybrid stream. Integers come
    /// back right-justified in the container width, floats normalised to ±1.0 and DSD
    /// as 24-bit PCM. The error is WavPack's own message.
    pub fn open(wv: File, wvc: Option<File>) -> Result<Reader, String> {
        let callbacks = Box::into_raw(Box::new(WavpackStreamReader64 {
            read_bytes: Some(cb_read),
            write_bytes: Some(cb_write),
            get_pos: Some(cb_get_pos),
            set_pos_abs: Some(cb_set_pos_abs),
            set_pos_rel: Some(cb_set_pos_rel),
            push_back_byte: Some(cb_push_back),
            get_length: Some(cb_get_length),
            can_seek: Some(cb_can_seek),
            truncate_here: Some(cb_truncate),
            close: None,
        }));
        let wv = Box::into_raw(Box::new(Stream::new(wv)));
        let wvc = wvc.map_or(ptr::null_mut(), |f| Box::into_raw(Box::new(Stream::new(f))));
        let mut flags = OPEN_NORMALIZE | OPEN_DSD_AS_PCM;
        if !wvc.is_null() {
            flags |= OPEN_WVC;
        }
        let mut error = [0 as c_char; 128];
        // SAFETY: the callback table and streams are live heap objects that outlive the
        // context (freed in `Drop` after WavpackCloseFile, or below on failure); `error`
        // has room for WavPack's 80-character messages.
        let ctx = unsafe {
            WavpackOpenFileInputEx64(
                callbacks,
                wv.cast(),
                wvc.cast(),
                error.as_mut_ptr(),
                flags,
                0,
            )
        };
        let Some(ctx) = NonNull::new(ctx) else {
            free_parts(callbacks, wv, wvc);
            // SAFETY: WavPack wrote a NUL-terminated message into `error` (or left zeros).
            let msg = unsafe { CStr::from_ptr(error.as_ptr()) };
            return Err(msg.to_string_lossy().into_owned());
        };
        let mut r = Reader {
            ctx,
            callbacks,
            wv,
            wvc,
            channels: 0,
        };
        r.channels = usize::from(r.info().channels).max(1);
        Ok(r)
    }

    pub fn info(&self) -> Info {
        let c = self.ctx.as_ptr();
        // SAFETY: `c` is a valid open context; these getters only read its state.
        unsafe {
            let samples = WavpackGetNumSamples64(c);
            Info {
                rate: WavpackGetSampleRate(c),
                channels: u16::try_from(WavpackGetNumChannels(c)).unwrap_or(0),
                bits: u16::try_from(WavpackGetBitsPerSample(c)).unwrap_or(0),
                bytes_per_sample: u16::try_from(WavpackGetBytesPerSample(c)).unwrap_or(0),
                mode: WavpackGetMode(c),
                samples: u64::try_from(samples).ok(),
                channel_mask: WavpackGetChannelMask(c) as u32,
                bitrate: WavpackGetAverageBitrate(c, 1),
                dsd: WavpackGetQualifyMode(c) & QMODE_DSD_AUDIO != 0,
            }
        }
    }

    /// Unpacks up to `out.len() / channels` samples per channel (interleaved); returns
    /// the samples per channel written, 0 at the end of the stream.
    pub fn unpack(&mut self, out: &mut [i32]) -> usize {
        let frames = u32::try_from(out.len() / self.channels).unwrap_or(u32::MAX);
        if frames == 0 {
            return 0;
        }
        // SAFETY: `out` holds at least `frames * channels` samples, all WavPack writes.
        let n = unsafe { WavpackUnpackSamples(self.ctx.as_ptr(), out.as_mut_ptr(), frames) };
        n as usize
    }

    /// Seeks to sample `sample` (sample exact). After `false` the reader must not be
    /// used again (WavPack treats a failed seek as fatal).
    pub fn seek(&mut self, sample: u64) -> bool {
        let Ok(sample) = i64::try_from(sample) else {
            return false;
        };
        // SAFETY: valid open context.
        unsafe { WavpackSeekSample64(self.ctx.as_ptr(), sample) != 0 }
    }

    /// Blocks that failed their checksum so far (decoded as silence).
    pub fn errors(&self) -> u32 {
        // SAFETY: valid open context.
        let n = unsafe { WavpackGetNumErrors(self.ctx.as_ptr()) };
        u32::try_from(n).unwrap_or(0)
    }
}

fn free_parts(callbacks: *mut WavpackStreamReader64, wv: *mut Stream, wvc: *mut Stream) {
    // SAFETY: each pointer came from `Box::into_raw` in `Reader::open` and is freed once,
    // after WavPack stopped using it.
    unsafe {
        drop(Box::from_raw(callbacks));
        drop(Box::from_raw(wv));
        if !wvc.is_null() {
            drop(Box::from_raw(wvc));
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        // SAFETY: the context is valid and closed exactly once; afterwards nothing
        // references the callback table or the streams.
        unsafe {
            WavpackCloseFile(self.ctx.as_ptr());
        }
        free_parts(self.callbacks, self.wv, self.wvc);
    }
}

/// Encoder settings of the whole-buffer [`encode`] (test fixtures): high mode, no
/// extra processing, no MD5.
#[derive(Clone, Debug, PartialEq)]
pub struct EncodeParams {
    pub rate: u32,
    pub channels: u16,
    /// Speaker mask (`SPEAKER_*`), 0 for none.
    pub channel_mask: u32,
    /// 8–32 for integers; 32 for float.
    pub bits: u16,
    pub float: bool,
    /// Hybrid (lossy) mode at this many bits per sample, e.g. 3.0.
    pub hybrid_bits: Option<f32>,
    /// Hybrid only: also write the correction stream (`.wvc`).
    pub correction: bool,
}

/// Compression mode of a [`WavPackWriter`]: the `-f`, default, `-h` and `-hh` modes of
/// the WavPack command line (slower modes compress better and decode a bit slower).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Compression {
    Fast,
    #[default]
    Normal,
    High,
    VeryHigh,
}

/// Size of the lossy part of a hybrid stream.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HybridRate {
    /// Bits per sample and channel, 2.0–23.9 (`-b3` ≈ 265 kbps for CD audio).
    BitsPerSample(f32),
    /// Total bitrate in kbps, 24–9600.
    Kbps(f32),
}

/// Hybrid (lossy) mode of a [`WavPackWriter`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hybrid {
    pub rate: HybridRate,
    /// Also write the correction file (`.wvc` next to the `.wv`); with it the stream
    /// decodes losslessly again.
    pub correction: bool,
}

/// Settings of a [`WavPackWriter`].
#[derive(Clone, Debug, PartialEq)]
pub struct WriterParams {
    pub rate: u32,
    pub channels: u16,
    /// Speaker mask (`SPEAKER_*`), 0 for none. Channels outside the mask are stored as
    /// unassigned mono streams, so stereo and surround want a mask.
    pub channel_mask: u32,
    /// 8–32 for integers; 32 for float.
    pub bits: u16,
    pub float: bool,
    pub compression: Compression,
    /// Extra encode processing, 0 (off) to 6 (`-x1` … `-x6`, 4–6 very slow): a little
    /// smaller files, same decoding speed.
    pub extra: u8,
    /// Lossy hybrid mode; `None` = lossless.
    pub hybrid: Option<Hybrid>,
    /// Store the MD5 of the audio (verified by `wvunpack -v` and other tools).
    pub md5: bool,
}

impl From<&EncodeParams> for WriterParams {
    fn from(p: &EncodeParams) -> WriterParams {
        WriterParams {
            rate: p.rate,
            channels: p.channels,
            channel_mask: p.channel_mask,
            bits: p.bits,
            float: p.float,
            compression: Compression::High,
            extra: 0,
            hybrid: p.hybrid_bits.map(|bits| Hybrid {
                rate: HybridRate::BitsPerSample(bits),
                correction: p.correction,
            }),
            md5: false,
        }
    }
}

const CONFIG_FAST_FLAG: c_int = 0x200;
const CONFIG_VERY_HIGH_FLAG: c_int = 0x1000;
const CONFIG_BITRATE_KBPS: c_int = 0x2000;
const CONFIG_EXTRA_MODE: c_int = 0x0200_0000;
const CONFIG_MD5_CHECKSUM: c_int = 0x0800_0000;
/// Channels libwavpack handles (`WAVPACK_MAX_CHANS`).
const MAX_CHANNELS: u16 = 4096;

/// Where the blocks of one stream go.
enum Target {
    File(BufWriter<File>),
    Memory(Vec<u8>),
}

/// One output stream (`.wv` or `.wvc`) behind a block-output callback id.
struct Output {
    target: Target,
    /// File to remove when the writer does not finish.
    path: Option<PathBuf>,
    /// The first block, rewritten with the final length when the writer finishes.
    first: Option<Vec<u8>>,
    /// Why the last block could not be stored.
    error: Option<std::io::Error>,
}

impl Output {
    fn file(file: File, path: &Path) -> Output {
        Output {
            target: Target::File(BufWriter::with_capacity(256 * 1024, file)),
            path: Some(path.to_path_buf()),
            first: None,
            error: None,
        }
    }

    fn memory() -> Output {
        Output {
            target: Target::Memory(Vec::new()),
            path: None,
            first: None,
            error: None,
        }
    }

    fn push(&mut self, block: &[u8]) -> std::io::Result<()> {
        match &mut self.target {
            Target::File(f) => f.write_all(block)?,
            Target::Memory(v) => v.extend_from_slice(block),
        }
        if self.first.is_none() {
            self.first = Some(block.to_vec());
        }
        Ok(())
    }

    /// Writes the (updated) first block over the original at the start of the stream
    /// and flushes.
    fn complete(&mut self) -> std::io::Result<()> {
        match (&mut self.target, &self.first) {
            (Target::File(f), first) => {
                f.flush()?;
                if let Some(first) = first {
                    let file = f.get_mut();
                    file.seek(SeekFrom::Start(0))?;
                    file.write_all(first)?;
                    file.seek(SeekFrom::End(0))?;
                }
                Ok(())
            }
            (Target::Memory(v), Some(first)) => {
                match v.get_mut(..first.len()) {
                    Some(start) => start.copy_from_slice(first),
                    None => return Err(std::io::ErrorKind::UnexpectedEof.into()),
                }
                Ok(())
            }
            (Target::Memory(_), None) => Ok(()),
        }
    }

    /// Closes and removes the file of an unfinished stream.
    fn discard(self) {
        let Output { target, path, .. } = self;
        drop(target);
        if let Some(path) = path {
            let _ = std::fs::remove_file(path);
        }
    }

    fn into_bytes(self) -> Vec<u8> {
        match self.target {
            Target::Memory(v) => v,
            Target::File(_) => Vec::new(),
        }
    }
}

/// Stores one encoded block (block-output callback of `WavpackOpenFileOutput`).
extern "C" fn cb_write_block(id: *mut c_void, data: *mut c_void, bcount: i32) -> c_int {
    // SAFETY: every id handed to WavPack is a `Box<Output>` leaked by a `WavPackWriter`
    // and freed only after WavpackCloseFile; WavPack calls back only from inside calls
    // made through `&mut WavPackWriter`, so no other reference exists.
    let Some(out) = (unsafe { id.cast::<Output>().as_mut() }) else {
        return 0;
    };
    let Ok(count) = usize::try_from(bcount) else {
        return 0;
    };
    if count == 0 || data.is_null() {
        return 1;
    }
    // SAFETY: WavPack hands over `bcount` readable bytes.
    let block = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), count) };
    match out.push(block) {
        Ok(()) => 1,
        Err(e) => {
            out.error = Some(e);
            0
        }
    }
}

fn error_message(ctx: *mut WavpackContext, fallback: &str) -> String {
    // SAFETY: `ctx` is a valid context; the message (if any) is a C string inside it.
    let p = unsafe { WavpackGetErrorMessage(ctx) };
    if p.is_null() {
        return fallback.to_string();
    }
    // SAFETY: non-null NUL-terminated buffer owned by the context.
    let msg = unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned();
    if msg.is_empty() {
        fallback.to_string()
    } else {
        msg
    }
}

fn check(p: &WriterParams) -> Result<(), String> {
    if p.channels == 0
        || p.channels > MAX_CHANNELS
        || p.rate == 0
        || i32::try_from(p.rate).is_err()
        || !(8..=32).contains(&p.bits)
        || (p.float && p.bits != 32)
        || p.extra > 6
    {
        return Err("invalid parameters".into());
    }
    match p.hybrid.map(|h| h.rate) {
        Some(HybridRate::BitsPerSample(b)) if !(2.0..=23.9).contains(&b) => {
            Err("hybrid bits per sample out of range (2.0–23.9)".into())
        }
        Some(HybridRate::Kbps(k)) if !(24.0..=9600.0).contains(&k) => {
            Err("hybrid bitrate out of range (24–9600 kbps)".into())
        }
        _ => Ok(()),
    }
}

/// A streaming WavPack encoder writing a `.wv` file (and, in hybrid mode with a
/// correction file, the `.wvc` next to it) block by block through libwavpack's block
/// output: memory stays constant whatever the length. [`WavPackWriter::finish`] stores
/// the final sample count in the first block, as libwavpack requires when the length
/// is not known up front, by rewriting that block at the start of each file.
///
/// The output is complete only after `finish`: a writer that fails, or is dropped
/// unfinished, removes its files. Not tied to a thread (`Send`).
pub struct WavPackWriter {
    ctx: NonNull<WavpackContext>,
    wv: *mut Output,
    /// Null without a correction stream.
    wvc: *mut Output,
    channels: usize,
    /// Left shift that puts a sample into its container (depths that do not fill
    /// whole bytes are stored left-justified, as in WAV).
    shift: u32,
    /// Bytes per sample in the container (for the MD5).
    container: usize,
    md5: Option<Md5>,
    /// Copy of the samples handed to WavPack (its API takes a mutable buffer).
    scratch: Vec<i32>,
    /// Container bytes of the samples for the MD5.
    md5_bytes: Vec<u8>,
    frames: u64,
    finished: bool,
}

// SAFETY: the context and both outputs are owned by this value and used only through
// `&mut self`; libwavpack runs no threads here (built without ENABLE_THREADS) and keeps
// no global state for a context.
unsafe impl Send for WavPackWriter {}

/// Samples per channel handed to libwavpack per call.
const PACK_FRAMES: usize = 4096;

impl WavPackWriter {
    /// Starts writing `path` (created or replaced) and, in hybrid mode with a
    /// correction file, `path` with the extension `.wvc`. The error is WavPack's own
    /// message or the I/O error.
    pub fn create(path: &Path, params: &WriterParams) -> Result<WavPackWriter, String> {
        check(params)?;
        let file_error = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
        let wv = File::create(path).map_err(|e| file_error(path, e))?;
        let wv = Output::file(wv, path);
        let wvc = if params.hybrid.is_some_and(|h| h.correction) {
            let wvc_path = path.with_extension("wvc");
            match File::create(&wvc_path) {
                Ok(f) => Some(Output::file(f, &wvc_path)),
                Err(e) => {
                    wv.discard();
                    return Err(file_error(&wvc_path, e));
                }
            }
        } else {
            None
        };
        WavPackWriter::start(wv, wvc, params)
    }

    /// Configures libwavpack for `params` over the given outputs; on failure the
    /// outputs are discarded.
    fn start(
        wv: Output,
        wvc: Option<Output>,
        params: &WriterParams,
    ) -> Result<WavPackWriter, String> {
        let wv = Box::into_raw(Box::new(wv));
        let wvc = wvc.map_or(ptr::null_mut(), |o| Box::into_raw(Box::new(o)));
        // SAFETY: the outputs are live until reclaimed in Drop, after WavpackCloseFile.
        let ctx = unsafe { WavpackOpenFileOutput(cb_write_block, wv.cast(), wvc.cast()) };
        let Some(ctx) = NonNull::new(ctx) else {
            // SAFETY: no context refers to the outputs; both came from Box::into_raw.
            unsafe {
                Box::from_raw(wv).discard();
                if !wvc.is_null() {
                    Box::from_raw(wvc).discard();
                }
            }
            return Err("out of memory".into());
        };
        let container = usize::from(params.bits.div_ceil(8));
        let mut w = WavPackWriter {
            ctx,
            wv,
            wvc,
            channels: usize::from(params.channels),
            shift: if params.float {
                0
            } else {
                u32::from(params.bits.div_ceil(8) * 8 - params.bits)
            },
            container,
            md5: None,
            scratch: Vec::with_capacity(PACK_FRAMES * usize::from(params.channels)),
            md5_bytes: Vec::new(),
            frames: 0,
            finished: false,
        };
        w.configure(params)?;
        Ok(w)
    }

    fn configure(&mut self, p: &WriterParams) -> Result<(), String> {
        let ctx = self.ctx.as_ptr();
        let mut flags = match p.compression {
            Compression::Fast => CONFIG_FAST_FLAG,
            Compression::Normal => 0,
            Compression::High => CONFIG_HIGH_FLAG,
            Compression::VeryHigh => CONFIG_VERY_HIGH_FLAG,
        };
        if p.extra > 0 {
            flags |= CONFIG_EXTRA_MODE;
        }
        if p.md5 {
            flags |= CONFIG_MD5_CHECKSUM;
            self.md5 = Some(Md5::new().map_err(|e| e.to_string())?);
        }
        let mut bitrate = 0.0;
        if let Some(h) = p.hybrid {
            flags |= CONFIG_HYBRID_FLAG;
            bitrate = match h.rate {
                HybridRate::BitsPerSample(b) => b,
                HybridRate::Kbps(k) => {
                    flags |= CONFIG_BITRATE_KBPS;
                    k
                }
            };
            if h.correction {
                flags |= CONFIG_CREATE_WVC;
            }
        }
        let mut config = WavpackConfig {
            bitrate,
            shaping_weight: 0.0,
            bits_per_sample: c_int::from(p.bits),
            bytes_per_sample: c_int::from(p.bits.div_ceil(8)),
            qmode: 0,
            flags,
            xmode: c_int::from(p.extra),
            num_channels: c_int::from(p.channels),
            float_norm_exp: if p.float { 127 } else { 0 },
            block_samples: 0,
            worker_threads: 0,
            sample_rate: i32::try_from(p.rate).map_err(|_| "invalid sample rate".to_string())?,
            channel_mask: p.channel_mask as i32,
            md5_checksum: [0; 16],
            md5_read: 0,
            num_tag_strings: 0,
            tag_strings: ptr::null_mut(),
        };
        // SAFETY: valid context and configuration; the length is unknown (-1) and no
        // channel identities are passed.
        if unsafe { WavpackSetConfiguration64(ctx, &mut config, -1, ptr::null()) } == 0 {
            return Err(error_message(ctx, "invalid configuration"));
        }
        // SAFETY: valid, configured context.
        if unsafe { WavpackPackInit(ctx) } == 0 {
            return Err(error_message(ctx, "cannot start encoding"));
        }
        Ok(())
    }

    /// Frames (samples per channel) written so far.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Why the last call failed: the I/O error of an output, else WavPack's message.
    fn error(&self, fallback: &str) -> String {
        for out in [self.wv, self.wvc] {
            // SAFETY: the outputs are live (freed only in Drop) and not borrowed here.
            if let Some(e) = unsafe { out.as_ref() }.and_then(|o| o.error.as_ref()) {
                return e.to_string();
            }
        }
        error_message(self.ctx.as_ptr(), fallback)
    }

    /// Encodes interleaved samples, whole frames only: integers right-justified to
    /// `bits` (as [`crate::transcode::quantize::Quantizer`] produces them), floats as
    /// `f32` bit patterns.
    pub fn write(&mut self, samples: &[i32]) -> Result<(), String> {
        if !samples.len().is_multiple_of(self.channels) {
            return Err("partial frame".into());
        }
        for chunk in samples.chunks(PACK_FRAMES * self.channels) {
            self.scratch.clear();
            let shift = self.shift;
            self.scratch.extend(chunk.iter().map(|&s| s << shift));
            if let Some(md5) = self.md5.as_mut() {
                // The MD5 covers the audio as a WAV file stores it: unsigned 8-bit,
                // wider samples signed little-endian in `container` bytes.
                self.md5_bytes.clear();
                for &s in &self.scratch {
                    if self.container == 1 {
                        self.md5_bytes.push((s as u8) ^ 0x80);
                    } else {
                        self.md5_bytes
                            .extend_from_slice(&s.to_le_bytes()[..self.container]);
                    }
                }
                md5.update(&self.md5_bytes).map_err(|e| e.to_string())?;
            }
            let n = (chunk.len() / self.channels) as u32;
            // SAFETY: valid context; `scratch` holds `n * channels` samples, which
            // WavPack only reads (it takes a mutable pointer, hence the copy).
            if unsafe { WavpackPackSamples(self.ctx.as_ptr(), self.scratch.as_mut_ptr(), n) } == 0 {
                return Err(self.error("encoding failed"));
            }
            self.frames += u64::from(n);
        }
        Ok(())
    }

    /// Flushes libwavpack, stores the MD5 and the final length and completes the
    /// outputs. Fails when nothing was written (an empty stream is no WavPack file).
    fn complete(&mut self) -> Result<(), String> {
        if self.finished {
            return Ok(());
        }
        if self.frames == 0 {
            return Err("no audio to encode".into());
        }
        let ctx = self.ctx.as_ptr();
        // SAFETY: valid context.
        if unsafe { WavpackFlushSamples(ctx) } == 0 {
            return Err(self.error("encoding failed"));
        }
        if let Some(md5) = self.md5.take() {
            let mut digest = md5.finish().map_err(|e| e.to_string())?;
            // SAFETY: valid context; `digest` is the 16 bytes WavPack copies.
            let stored = unsafe { WavpackStoreMD5Sum(ctx, digest.as_mut_ptr()) } != 0
                // SAFETY: valid context (writes the metadata block holding the MD5).
                && unsafe { WavpackFlushSamples(ctx) } != 0;
            if !stored {
                return Err(self.error("encoding failed"));
            }
        }
        for out in [self.wv, self.wvc] {
            // SAFETY: the outputs are live (freed only in Drop); WavPack is not running,
            // so this is the only reference.
            let Some(out) = (unsafe { out.as_mut() }) else {
                continue;
            };
            if let Some(first) = out.first.as_mut() {
                // SAFETY: `first` is a complete block as WavPack wrote it; the update
                // rewrites header fields and the checksum inside it.
                unsafe { WavpackUpdateNumSamples(ctx, first.as_mut_ptr().cast()) };
            }
            out.complete().map_err(|e| e.to_string())?;
        }
        self.finished = true;
        Ok(())
    }

    /// Completes the file(s). On failure they are removed.
    pub fn finish(mut self) -> Result<(), String> {
        self.complete()
    }
}

impl Drop for WavPackWriter {
    fn drop(&mut self) {
        // SAFETY: the context is valid and closed exactly once; afterwards nothing
        // references the outputs, which came from Box::into_raw in `start`.
        unsafe {
            WavpackCloseFile(self.ctx.as_ptr());
            for out in [self.wv, self.wvc] {
                if out.is_null() {
                    continue;
                }
                let out = Box::from_raw(out);
                if !self.finished {
                    out.discard();
                }
            }
        }
    }
}

/// Encodes interleaved samples (integers right-justified to `bits`, or `f32` bit
/// patterns when `float`) and returns the `.wv` bytes and, when requested, the `.wvc`
/// (a [`WavPackWriter`] job in memory).
pub fn encode(p: &EncodeParams, samples: &[i32]) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    let params = WriterParams::from(p);
    check(&params)?;
    let correction = params.hybrid.is_some_and(|h| h.correction);
    let mut w = WavPackWriter::start(Output::memory(), correction.then(Output::memory), &params)?;
    let whole = samples.len() / w.channels * w.channels;
    w.write(&samples[..whole])?;
    w.complete()?;
    // SAFETY: the context is idle and the writer finished; the outputs are taken out of
    // the writer (pointers nulled) so that Drop only closes the context.
    let (wv, wvc) = unsafe {
        let wv = Box::from_raw(std::mem::replace(&mut w.wv, ptr::null_mut()));
        let wvc = std::mem::replace(&mut w.wvc, ptr::null_mut());
        let wvc = (!wvc.is_null()).then(|| Box::from_raw(wvc).into_bytes());
        (wv.into_bytes(), wvc)
    };
    Ok((wv, wvc))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes `bytes` to a file in a folder of its own (removed by the caller).
    fn temp(name: &str, bytes: &[u8]) -> (std::path::PathBuf, File) {
        let dir = std::env::temp_dir().join(format!("lorem-wvsys-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join(name);
        std::fs::write(&path, bytes).expect("write");
        let f = File::open(&path).expect("open");
        (dir, f)
    }

    fn ramp(frames: usize, ch: usize, bits: u32) -> Vec<i32> {
        let max = (1i64 << (bits - 1)) - 1;
        (0..frames * ch)
            .map(|i| {
                let v = ((i as i64 * 7919) % (2 * max)) - max;
                v as i32
            })
            .collect()
    }

    #[test]
    fn version_is_reported() {
        assert_eq!(version(), "5.9.0");
    }

    #[test]
    fn lossless_round_trip() {
        let samples = ramp(10_000, 2, 16);
        let p = EncodeParams {
            rate: 44_100,
            channels: 2,
            channel_mask: 3,
            bits: 16,
            float: false,
            hybrid_bits: None,
            correction: false,
        };
        let (wv, wvc) = encode(&p, &samples).expect("encode");
        assert!(wvc.is_none());
        assert_eq!(&wv[..4], b"wvpk");
        let (dir, f) = temp("ramp.wv", &wv);
        let mut r = Reader::open(f, None).expect("open");
        let info = r.info();
        assert_eq!((info.rate, info.channels, info.bits), (44_100, 2, 16));
        assert_eq!(info.samples, Some(10_000));
        assert!(info.lossless() && !info.hybrid() && !info.float());
        let mut out = vec![0i32; 3000 * 2];
        let mut got = Vec::new();
        loop {
            let n = r.unpack(&mut out);
            if n == 0 {
                break;
            }
            got.extend_from_slice(&out[..n * 2]);
        }
        assert_eq!(got, samples);
        assert!(r.seek(7_777));
        let n = r.unpack(&mut out[..20]);
        assert_eq!(n, 10);
        assert_eq!(&out[..20], &samples[7_777 * 2..7_787 * 2]);
        assert_eq!(r.errors(), 0);
        drop(r);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn garbage_is_rejected() {
        let (dir, f) = temp("junk.wv", &[0x5A; 2000]);
        let e = Reader::open(f, None).err().expect("error");
        assert!(!e.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    fn unpack_all(r: &mut Reader, channels: usize) -> Vec<i32> {
        let mut out = vec![0i32; 4096 * channels];
        let mut got = Vec::new();
        loop {
            let n = r.unpack(&mut out);
            if n == 0 {
                break;
            }
            got.extend_from_slice(&out[..n * channels]);
        }
        got
    }

    fn writer_params(bits: u16, hybrid: Option<Hybrid>) -> WriterParams {
        WriterParams {
            rate: 48_000,
            channels: 2,
            channel_mask: 3,
            bits,
            float: false,
            compression: Compression::Normal,
            extra: 1,
            hybrid,
            md5: true,
        }
    }

    #[test]
    fn writer_streams_and_stores_the_length() {
        // 20 bits: right-justified in, left-justified in the 24-bit container out.
        let samples = ramp(60_000, 2, 20);
        let (dir, _) = temp("stream.wv", &[]);
        let path = dir.join("stream.wv");
        let mut w = WavPackWriter::create(&path, &writer_params(20, None)).expect("create");
        for piece in samples.chunks(2 * 5_003) {
            w.write(piece).expect("write");
        }
        assert!(w.write(&[0; 3]).is_err());
        assert_eq!(w.frames(), 60_000);
        w.finish().expect("finish");
        let mut r = Reader::open(File::open(&path).expect("open"), None).expect("reader");
        let info = r.info();
        assert_eq!(
            (info.rate, info.bits, info.samples),
            (48_000, 20, Some(60_000))
        );
        let got = unpack_all(&mut r, 2);
        let want: Vec<i32> = samples.iter().map(|&s| s << 4).collect();
        assert_eq!(got, want);
        drop(r);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hybrid_writer_with_correction_file() {
        let samples = ramp(30_000, 2, 16);
        let (dir, _) = temp("hybrid.wv", &[]);
        let path = dir.join("hybrid.wv");
        let hybrid = Hybrid {
            rate: HybridRate::Kbps(320.0),
            correction: true,
        };
        let mut w = WavPackWriter::create(&path, &writer_params(16, Some(hybrid))).expect("create");
        w.write(&samples).expect("write");
        w.finish().expect("finish");
        let wvc = dir.join("hybrid.wvc");
        let correction = File::open(&wvc).expect("wvc");
        let mut r =
            Reader::open(File::open(&path).expect("open"), Some(correction)).expect("reader");
        assert!(r.info().hybrid());
        assert_eq!(r.info().samples, Some(30_000));
        assert_eq!(unpack_all(&mut r, 2), samples);
        drop(r);
        // Unfinished writers and empty streams leave nothing behind.
        let mut w = WavPackWriter::create(&path, &writer_params(16, Some(hybrid))).expect("create");
        w.write(&samples[..2000]).expect("write");
        drop(w);
        assert!(!path.exists() && !wvc.exists());
        let w = WavPackWriter::create(&path, &writer_params(16, Some(hybrid))).expect("create");
        assert!(w.finish().is_err());
        assert!(!path.exists() && !wvc.exists());
        let bad = Hybrid {
            rate: HybridRate::BitsPerSample(1.0),
            correction: false,
        };
        assert!(WavPackWriter::create(&path, &writer_params(16, Some(bad))).is_err());
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}

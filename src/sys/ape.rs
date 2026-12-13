//! Monkey's Audio (`third_party/mac`, Monkey's Audio License Agreement, 3-clause BSD)
//! through the C shim in `ape_shim.cpp`: decoding with file access over `std::fs::File`
//! callbacks, and compression: streaming to files ([`ApeWriter`], the converter) or into
//! memory ([`compress`], test fixtures).

use std::ffi::{c_int, c_void};
use std::fmt;
use std::fs::File;
use std::io::{BufWriter, Cursor, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

/// Compression levels.
pub const LEVEL_FAST: i32 = 1000;
pub const LEVEL_NORMAL: i32 = 2000;
pub const LEVEL_HIGH: i32 = 3000;
pub const LEVEL_EXTRA_HIGH: i32 = 4000;
pub const LEVEL_INSANE: i32 = 5000;

const FORMAT_FLAG_FLOATING_POINT: i32 = 1 << 12;

#[repr(C)]
struct ApeIo {
    ctx: *mut c_void,
    read: extern "C" fn(*mut c_void, *mut c_void, i64, *mut i64) -> c_int,
    write: extern "C" fn(*mut c_void, *const c_void, i64, *mut i64) -> c_int,
    seek: extern "C" fn(*mut c_void, i64, c_int) -> c_int,
    tell: extern "C" fn(*mut c_void) -> i64,
    size: extern "C" fn(*mut c_void) -> i64,
    truncate: extern "C" fn(*mut c_void) -> c_int,
}

#[repr(C)]
#[derive(Default)]
struct RawInfo {
    total_blocks: i64,
    sample_rate: i32,
    channels: i32,
    bits: i32,
    block_align: i32,
    format_flags: i32,
    file_version: i32,
    compression_level: i32,
    average_bitrate: i32,
}

extern "C" {
    fn lorem_ape_decoder_open(io: *const ApeIo, error: *mut c_int) -> *mut c_void;
    fn lorem_ape_decoder_close(handle: *mut c_void);
    fn lorem_ape_decoder_info(handle: *mut c_void, out: *mut RawInfo) -> c_int;
    fn lorem_ape_decoder_read(
        handle: *mut c_void,
        buf: *mut u8,
        blocks: i64,
        got: *mut i64,
    ) -> c_int;
    fn lorem_ape_decoder_seek(handle: *mut c_void, block: i64) -> c_int;
    #[allow(clippy::too_many_arguments)]
    fn lorem_ape_compressor_start(
        io: *const ApeIo,
        rate: c_int,
        channels: c_int,
        bits: c_int,
        is_float: c_int,
        level: c_int,
        max_audio_bytes: i64,
        error: *mut c_int,
    ) -> *mut c_void;
    fn lorem_ape_compressor_add(handle: *mut c_void, pcm: *const u8, bytes: i64) -> c_int;
    fn lorem_ape_compressor_finish(handle: *mut c_void) -> c_int;
    fn lorem_ape_compressor_close(handle: *mut c_void);
}

/// A Monkey's Audio error code (`APE_ERROR_*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ApeError(pub i32);

impl ApeError {
    /// Short English description, in the wording of the other decoders.
    pub fn reason(self) -> &'static str {
        match self.0 {
            1000 => "read error",
            1001 => "write error",
            1002 | 1009 | 1010 | 1011 => "corrupt data",
            1004 => "stream too large",
            1005 => "unsupported bit depth",
            1006 => "unknown sample rate",
            1007 => "unsupported channel count",
            1008 => "unexpected end of file",
            1013 | 1014 => "unsupported format",
            2000 => "out of memory",
            1012 | 5000 => "invalid argument",
            _ => "decoder error",
        }
    }
}

impl fmt::Display for ApeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.reason())
    }
}

impl std::error::Error for ApeError {}

/// What the callbacks read from or write to.
enum Backing {
    /// A file being decoded (read-only).
    File(File),
    Memory(Cursor<Vec<u8>>),
    /// A file being compressed to: written front to back, then read back and partly
    /// rewritten at the start when the compressor finishes. Keeps the first I/O error
    /// for the report (the shim only passes on a code).
    Output(BufWriter<File>, Option<std::io::Error>),
}

/// Runs `op` on an output file, keeping the first error.
fn output_op<T>(
    w: &mut BufWriter<File>,
    error: &mut Option<std::io::Error>,
    op: impl FnOnce(&mut BufWriter<File>) -> std::io::Result<T>,
) -> std::io::Result<T> {
    op(w).map_err(|e| {
        let kind = e.kind();
        error.get_or_insert(e);
        kind.into()
    })
}

impl Backing {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Backing::File(f) => f.read(buf),
            Backing::Memory(c) => c.read(buf),
            Backing::Output(w, error) => output_op(w, error, |w| {
                w.flush()?;
                w.get_mut().read(buf)
            }),
        }
    }

    fn write(&mut self, buf: &[u8]) -> std::io::Result<()> {
        match self {
            Backing::File(_) => Err(std::io::ErrorKind::PermissionDenied.into()),
            Backing::Memory(c) => c.write_all(buf),
            Backing::Output(w, error) => output_op(w, error, |w| w.write_all(buf)),
        }
    }

    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        match self {
            Backing::File(f) => f.seek(to),
            Backing::Memory(c) => c.seek(to),
            // Writes out the buffer first.
            Backing::Output(w, error) => output_op(w, error, |w| w.seek(to)),
        }
    }

    fn len(&mut self) -> std::io::Result<u64> {
        match self {
            Backing::File(f) => f.metadata().map(|m| m.len()),
            Backing::Memory(c) => Ok(c.get_ref().len() as u64),
            Backing::Output(w, error) => output_op(w, error, |w| {
                w.flush()?;
                w.get_ref().metadata().map(|m| m.len())
            }),
        }
    }

    fn truncate(&mut self) -> std::io::Result<()> {
        match self {
            Backing::File(_) => Err(std::io::ErrorKind::PermissionDenied.into()),
            Backing::Memory(c) => {
                let pos = usize::try_from(c.position()).unwrap_or(usize::MAX);
                c.get_mut().truncate(pos);
                Ok(())
            }
            Backing::Output(w, error) => output_op(w, error, |w| {
                w.flush()?;
                let file = w.get_mut();
                let pos = file.stream_position()?;
                file.set_len(pos)
            }),
        }
    }
}

fn backing<'a>(ctx: *mut c_void) -> Option<&'a mut Backing> {
    // SAFETY: every ctx handed to the shim is a `Box<Backing>` owned by a `Decoder` or an
    // `ApeWriter` that outlives the native object using it; the shim calls back only from
    // inside calls made through `&mut self` (the compressor's worker thread does no I/O),
    // so no other reference exists.
    unsafe { ctx.cast::<Backing>().as_mut() }
}

extern "C" fn io_read(ctx: *mut c_void, buf: *mut c_void, len: i64, done: *mut i64) -> c_int {
    let mut n = 0usize;
    let mut failed = false;
    if let (Some(b), Ok(len)) = (backing(ctx), usize::try_from(len)) {
        if !buf.is_null() && len > 0 {
            // SAFETY: the shim passes a buffer of at least `len` writable bytes.
            let buf = unsafe { std::slice::from_raw_parts_mut(buf.cast::<u8>(), len) };
            while n < buf.len() {
                match b.read(&mut buf[n..]) {
                    Ok(0) => break,
                    Ok(k) => n += k,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(_) => {
                        failed = true;
                        break;
                    }
                }
            }
        }
    }
    if !done.is_null() {
        // SAFETY: `done` is a valid out pointer supplied by the shim.
        unsafe { *done = n as i64 };
    }
    if failed && n == 0 {
        -1
    } else {
        0
    }
}

extern "C" fn io_write(ctx: *mut c_void, buf: *const c_void, len: i64, done: *mut i64) -> c_int {
    let mut ok = false;
    if let (Some(b), Ok(len)) = (backing(ctx), usize::try_from(len)) {
        let data: &[u8] = if buf.is_null() || len == 0 {
            &[]
        } else {
            // SAFETY: the shim passes `len` readable bytes.
            unsafe { std::slice::from_raw_parts(buf.cast::<u8>(), len) }
        };
        ok = b.write(data).is_ok();
    }
    if !done.is_null() {
        // SAFETY: valid out pointer supplied by the shim.
        unsafe { *done = if ok { len } else { 0 } };
    }
    if ok {
        0
    } else {
        -1
    }
}

extern "C" fn io_seek(ctx: *mut c_void, pos: i64, whence: c_int) -> c_int {
    let Some(b) = backing(ctx) else {
        return -1;
    };
    let to = match whence {
        0 => match u64::try_from(pos) {
            Ok(p) => SeekFrom::Start(p),
            Err(_) => return -1,
        },
        1 => SeekFrom::Current(pos),
        2 => SeekFrom::End(pos),
        _ => return -1,
    };
    if b.seek(to).is_ok() {
        0
    } else {
        -1
    }
}

extern "C" fn io_tell(ctx: *mut c_void) -> i64 {
    backing(ctx)
        .and_then(|b| b.seek(SeekFrom::Current(0)).ok())
        .map_or(-1, |p| p as i64)
}

extern "C" fn io_size(ctx: *mut c_void) -> i64 {
    backing(ctx)
        .and_then(|b| b.len().ok())
        .map_or(0, |n| n as i64)
}

extern "C" fn io_truncate(ctx: *mut c_void) -> c_int {
    match backing(ctx).map(|b| b.truncate()) {
        Some(Ok(())) => 0,
        _ => -1,
    }
}

fn callbacks(ctx: *mut Backing) -> ApeIo {
    ApeIo {
        ctx: ctx.cast(),
        read: io_read,
        write: io_write,
        seek: io_seek,
        tell: io_tell,
        size: io_size,
        truncate: io_truncate,
    }
}

/// Stream properties of an open file.
#[derive(Clone, Debug, PartialEq)]
pub struct Info {
    /// Total blocks (samples per channel).
    pub total_blocks: u64,
    pub rate: u32,
    pub channels: u16,
    /// 8, 16, 24 or 32.
    pub bits: u16,
    /// Bytes per block in the decoded PCM.
    pub block_align: usize,
    /// 32-bit IEEE float samples.
    pub float: bool,
    /// File version × 1000, e.g. 3990.
    pub version: i32,
    /// `LEVEL_*`.
    pub level: i32,
    /// Average bitrate in kbps.
    pub bitrate_kbps: u32,
}

/// An open APE file. Decoded data is little-endian interleaved PCM: unsigned 8-bit,
/// signed 16/24/32-bit, or 32-bit float.
pub struct Decoder {
    handle: NonNull<c_void>,
    io: *mut Backing,
    info: Info,
}

// SAFETY: the native decoder and the file are owned by this value and used only through
// `&mut self`; the SDK's worker thread is private to the decoder and joined on close.
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn open(file: File) -> Result<Decoder, ApeError> {
        let io = Box::into_raw(Box::new(Backing::File(file)));
        let table = callbacks(io);
        let mut err: c_int = -1;
        // SAFETY: `table` is copied by the shim; its ctx stays valid until `Drop` (or the
        // failure path below) frees it after the decoder is gone.
        let handle = unsafe { lorem_ape_decoder_open(&table, &mut err) };
        let Some(handle) = NonNull::new(handle) else {
            // SAFETY: no native object refers to `io` any more; it came from Box::into_raw.
            drop(unsafe { Box::from_raw(io) });
            return Err(ApeError(if err == 0 { -1 } else { err }));
        };
        let mut raw = RawInfo::default();
        // SAFETY: valid handle; `raw` is a valid out pointer.
        let code = unsafe { lorem_ape_decoder_info(handle.as_ptr(), &mut raw) };
        let mut d = Decoder {
            handle,
            io,
            info: Info {
                total_blocks: u64::try_from(raw.total_blocks).unwrap_or(0),
                rate: u32::try_from(raw.sample_rate).unwrap_or(0),
                channels: u16::try_from(raw.channels).unwrap_or(0),
                bits: u16::try_from(raw.bits).unwrap_or(0),
                block_align: usize::try_from(raw.block_align).unwrap_or(0),
                float: raw.format_flags & FORMAT_FLAG_FLOATING_POINT != 0,
                version: raw.file_version,
                level: raw.compression_level,
                bitrate_kbps: u32::try_from(raw.average_bitrate).unwrap_or(0),
            },
        };
        if code != 0 {
            return Err(ApeError(code));
        }
        let i = &d.info;
        let bytes = usize::from(i.bits / 8);
        if i.rate == 0
            || i.channels == 0
            || !matches!(i.bits, 8 | 16 | 24 | 32)
            || i.block_align != bytes * usize::from(i.channels)
        {
            return Err(ApeError(1002));
        }
        d.info.float &= d.info.bits == 32;
        Ok(d)
    }

    pub fn info(&self) -> &Info {
        &self.info
    }

    /// Decodes up to `out.len() / block_align` blocks into `out`. Returns the blocks
    /// written and the error of a damaged frame (whose blocks come back as silence); at
    /// the end of the stream `(0, None)`.
    pub fn read(&mut self, out: &mut [u8]) -> (usize, Option<ApeError>) {
        let blocks = out.len() / self.info.block_align.max(1);
        if blocks == 0 {
            return (0, None);
        }
        let mut got: i64 = 0;
        // SAFETY: valid handle; `out` holds `blocks * block_align` writable bytes, all the
        // decoder writes; `got` is a valid out pointer.
        let code = unsafe {
            lorem_ape_decoder_read(
                self.handle.as_ptr(),
                out.as_mut_ptr(),
                blocks as i64,
                &mut got,
            )
        };
        let got = usize::try_from(got).unwrap_or(0).min(blocks);
        (got, (code != 0).then_some(ApeError(code)))
    }

    /// Seeks to block `block` (sample exact).
    pub fn seek(&mut self, block: u64) -> Result<(), ApeError> {
        let block = i64::try_from(block).map_err(|_| ApeError(5000))?;
        // SAFETY: valid handle.
        let code = unsafe { lorem_ape_decoder_seek(self.handle.as_ptr(), block) };
        if code == 0 {
            Ok(())
        } else {
            Err(ApeError(code))
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: the handle is closed exactly once; afterwards nothing uses `io`, which
        // came from Box::into_raw in `open`.
        unsafe {
            lorem_ape_decoder_close(self.handle.as_ptr());
            drop(Box::from_raw(self.io));
        }
    }
}

/// Channels the format stores (`APE_MAXIMUM_CHANNELS`).
pub const MAX_CHANNELS: u16 = 32;

/// The compression levels, fastest first.
pub const LEVELS: [i32; 5] = [
    LEVEL_FAST,
    LEVEL_NORMAL,
    LEVEL_HIGH,
    LEVEL_EXTRA_HIGH,
    LEVEL_INSANE,
];

/// Why an [`ApeWriter`] failed.
#[derive(Debug)]
pub enum WriteError {
    /// The output file could not be created, written or completed.
    Io(std::io::Error),
    /// The compressor refused the input or failed.
    Ape(ApeError),
    /// `finish` without any audio: an empty stream is no APE file.
    Empty,
}

impl fmt::Display for WriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WriteError::Io(e) => e.fmt(f),
            WriteError::Ape(e) => e.fmt(f),
            WriteError::Empty => f.write_str("no audio to encode"),
        }
    }
}

impl std::error::Error for WriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            WriteError::Io(e) => Some(e),
            WriteError::Ape(e) => Some(e),
            WriteError::Empty => None,
        }
    }
}

impl From<ApeError> for WriteError {
    fn from(e: ApeError) -> WriteError {
        WriteError::Ape(e)
    }
}

/// Input of a compressor.
#[derive(Clone, Copy)]
struct Format {
    rate: u32,
    channels: u16,
    bits: u16,
    float: bool,
    level: i32,
}

impl Format {
    /// The input checks of the compressor (`CAPECompressCreate::Start`), made before a
    /// file is touched: the SDK does not report their result.
    fn check(&self) -> Result<(), ApeError> {
        if self.rate == 0 || c_int::try_from(self.rate).is_err() {
            return Err(ApeError(5000));
        }
        if !(1..=MAX_CHANNELS).contains(&self.channels) {
            return Err(ApeError(1007));
        }
        if !matches!(self.bits, 8 | 16 | 24 | 32) || (self.float && self.bits != 32) {
            return Err(ApeError(1005));
        }
        if !LEVELS.contains(&self.level) {
            return Err(ApeError(5000));
        }
        Ok(())
    }

    /// Bytes per interleaved frame.
    fn block_align(&self) -> usize {
        usize::from(self.channels) * usize::from(self.bits / 8)
    }
}

/// A streaming Monkey's Audio compressor writing an `.ape` file through the SDK's own
/// encoder (with one worker thread of its own). Memory stays constant: a few frames of
/// 73728 samples per channel (4× as long at extra high, 16× at insane); measured for
/// 16-bit stereo: 1–2 MB up to high, 6 MB at extra high, 23 MB at insane.
/// [`ApeWriter::finish`] reads the start of the file back to complete the header and
/// seek table.
///
/// The output is complete only after `finish`: a writer that fails, or is dropped
/// unfinished, removes its file. Not tied to a thread (`Send`).
pub struct ApeWriter {
    handle: NonNull<c_void>,
    /// Owned; freed in Drop after the compressor is closed.
    io: *mut Backing,
    block_align: usize,
    /// File to remove when the writer does not finish (none for memory output).
    path: Option<PathBuf>,
    frames: u64,
    finished: bool,
}

// SAFETY: the compressor and its backing are owned by this value and used only through
// `&mut self`; the compressor's worker thread only encodes into its own buffers (frames
// are written from the calling thread) and is joined when the handle is closed.
unsafe impl Send for ApeWriter {}

impl ApeWriter {
    /// Starts compressing interleaved little-endian PCM (unsigned 8-bit, signed
    /// 16/24/32-bit, or 32-bit float when `float`) at `level` ([`LEVELS`]) into `path`
    /// (created or replaced). The length need not be known; the header then reserves a
    /// seek table for the longest possible stream (233 KB; 58 KB at extra high, 15 KB at
    /// insane), see [`ApeWriter::create_sized`].
    pub fn create(
        path: &Path,
        rate: u32,
        channels: u16,
        bits: u16,
        float: bool,
        level: i32,
    ) -> Result<ApeWriter, WriteError> {
        let format = Format {
            rate,
            channels,
            bits,
            float,
            level,
        };
        ApeWriter::create_file(path, format, -1)
    }

    /// Like [`ApeWriter::create`], for at most `max_frames` frames (samples per
    /// channel): the seek table gets one entry per 73728 of them. Writing more fails
    /// with "too much data" (`ApeError(6000)`), so pass an upper bound.
    pub fn create_sized(
        path: &Path,
        rate: u32,
        channels: u16,
        bits: u16,
        float: bool,
        level: i32,
        max_frames: u64,
    ) -> Result<ApeWriter, WriteError> {
        let format = Format {
            rate,
            channels,
            bits,
            float,
            level,
        };
        format.check()?;
        let max_bytes = max_frames
            .checked_mul(format.block_align() as u64)
            .and_then(|b| i64::try_from(b).ok())
            .filter(|&b| b > 0)
            .ok_or(ApeError(5000))?;
        ApeWriter::create_file(path, format, max_bytes)
    }

    fn create_file(path: &Path, format: Format, max_bytes: i64) -> Result<ApeWriter, WriteError> {
        format.check()?;
        // Read access too: finishing reads the header back.
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .map_err(WriteError::Io)?;
        let output = Backing::Output(BufWriter::with_capacity(256 * 1024, file), None);
        ApeWriter::start(output, Some(path.to_path_buf()), format, max_bytes)
    }

    /// Starts the compressor over `output`; on failure the output is dropped and its
    /// file removed.
    fn start(
        output: Backing,
        path: Option<PathBuf>,
        format: Format,
        max_bytes: i64,
    ) -> Result<ApeWriter, WriteError> {
        let io = Box::into_raw(Box::new(output));
        let table = callbacks(io);
        let mut code: c_int = 0;
        // SAFETY: the shim copies the callback table; the backing stays alive until the
        // compressor is closed (Drop), and the shim reaches it only through the callbacks.
        let handle = unsafe {
            lorem_ape_compressor_start(
                &table,
                c_int::try_from(format.rate).unwrap_or(0),
                c_int::from(format.channels),
                c_int::from(format.bits),
                c_int::from(format.float),
                format.level,
                max_bytes,
                &mut code,
            )
        };
        let Some(handle) = NonNull::new(handle) else {
            // SAFETY: no compressor refers to the backing, which came from Box::into_raw.
            let mut output = unsafe { Box::from_raw(io) };
            let error = match output.as_mut() {
                Backing::Output(_, error) => error.take(),
                _ => None,
            };
            drop(output);
            if let Some(path) = &path {
                let _ = std::fs::remove_file(path);
            }
            return Err(error.map_or(WriteError::Ape(ApeError(code)), WriteError::Io));
        };
        Ok(ApeWriter {
            handle,
            io,
            block_align: format.block_align(),
            path,
            frames: 0,
            finished: false,
        })
    }

    /// The backing, while the compressor is idle.
    fn output(&mut self) -> &mut Backing {
        // SAFETY: `io` is live until Drop; the shim reaches it only during calls made
        // through `&mut self`, so this is the only reference.
        unsafe { &mut *self.io }
    }

    /// The error of a failed shim call: the I/O error behind it, if any.
    fn failure(&mut self, code: c_int) -> WriteError {
        match self.output() {
            Backing::Output(_, error) => error.take(),
            _ => None,
        }
        .map_or(WriteError::Ape(ApeError(code)), WriteError::Io)
    }

    /// Frames (samples per channel) written so far.
    pub fn frames(&self) -> u64 {
        self.frames
    }

    /// Compresses interleaved PCM in the format given to `create`, whole frames only.
    /// After a failure only dropping the writer is left.
    pub fn write(&mut self, pcm: &[u8]) -> Result<(), WriteError> {
        if !pcm.len().is_multiple_of(self.block_align) {
            return Err(ApeError(5000).into());
        }
        if pcm.is_empty() {
            return Ok(());
        }
        let bytes = i64::try_from(pcm.len()).map_err(|_| ApeError(5000))?;
        // SAFETY: live handle; `pcm` is valid for `bytes` bytes, which the shim only reads.
        let code = unsafe { lorem_ape_compressor_add(self.handle.as_ptr(), pcm.as_ptr(), bytes) };
        if code != 0 {
            return Err(self.failure(code));
        }
        self.frames += (pcm.len() / self.block_align) as u64;
        Ok(())
    }

    /// Compresses what is buffered and completes the output.
    fn complete(&mut self) -> Result<(), WriteError> {
        if self.frames == 0 {
            return Err(WriteError::Empty);
        }
        // SAFETY: live handle.
        let code = unsafe { lorem_ape_compressor_finish(self.handle.as_ptr()) };
        if code != 0 {
            return Err(self.failure(code));
        }
        if let Backing::Output(w, _) = self.output() {
            w.flush().map_err(WriteError::Io)?;
        }
        self.finished = true;
        Ok(())
    }

    /// Completes the file (header, seek table, MD5). On failure it is removed.
    pub fn finish(mut self) -> Result<(), WriteError> {
        self.complete()
    }
}

impl Drop for ApeWriter {
    fn drop(&mut self) {
        // SAFETY: the handle is closed exactly once (which joins the worker thread);
        // afterwards nothing uses `io`, which came from Box::into_raw in `start`.
        unsafe {
            lorem_ape_compressor_close(self.handle.as_ptr());
            drop(Box::from_raw(self.io));
        }
        if !self.finished {
            if let Some(path) = &self.path {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

/// Compresses interleaved little-endian PCM (unsigned 8-bit, signed 16/24/32-bit, or
/// 32-bit float when `float`) into the bytes of an APE file (an [`ApeWriter`] job in
/// memory, with a seek table sized for exactly this input).
pub fn compress(
    pcm: &[u8],
    rate: u32,
    channels: u16,
    bits: u16,
    float: bool,
    level: i32,
) -> Result<Vec<u8>, ApeError> {
    let format = Format {
        rate,
        channels,
        bits,
        float,
        level,
    };
    format.check()?;
    if pcm.is_empty() || !pcm.len().is_multiple_of(format.block_align()) {
        return Err(ApeError(5000));
    }
    let max_bytes = i64::try_from(pcm.len()).map_err(|_| ApeError(5000))?;
    let memory = Backing::Memory(Cursor::new(Vec::with_capacity(pcm.len() / 2)));
    let code = |e: WriteError| match e {
        WriteError::Ape(e) => e,
        WriteError::Io(_) => ApeError(1001),
        WriteError::Empty => ApeError(5000),
    };
    let mut w = ApeWriter::start(memory, None, format, max_bytes).map_err(code)?;
    w.write(pcm).map_err(code)?;
    w.complete().map_err(code)?;
    match std::mem::replace(w.output(), Backing::Memory(Cursor::new(Vec::new()))) {
        Backing::Memory(c) => Ok(c.into_inner()),
        _ => Err(ApeError(-1)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Writes `bytes` to a file in a folder of its own; returns (folder, file).
    fn temp(name: &str, bytes: &[u8]) -> (std::path::PathBuf, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("lorem-apesys-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join(name);
        std::fs::write(&path, bytes).expect("write");
        (dir, path)
    }

    fn pcm16(frames: usize, ch: usize) -> Vec<u8> {
        (0..frames * ch)
            .flat_map(|i| {
                let v = (((i * 7919) % 60_000) as i32 - 30_000) as i16;
                v.to_le_bytes()
            })
            .collect()
    }

    #[test]
    fn compress_and_decode_round_trip() {
        let pcm = pcm16(50_000, 2);
        let ape = compress(&pcm, 44_100, 2, 16, false, LEVEL_NORMAL).expect("compress");
        assert_eq!(&ape[..4], b"MAC ");
        let (dir, path) = temp("round.ape", &ape);
        let mut d = Decoder::open(File::open(&path).expect("open")).expect("decoder");
        let info = d.info().clone();
        assert_eq!((info.rate, info.channels, info.bits), (44_100, 2, 16));
        assert_eq!(
            (info.total_blocks, info.block_align, info.float),
            (50_000, 4, false)
        );
        assert_eq!(info.level, LEVEL_NORMAL);
        let mut out = vec![0u8; 4096 * 4];
        let mut got = Vec::new();
        loop {
            let (n, err) = d.read(&mut out);
            assert_eq!(err, None);
            if n == 0 {
                break;
            }
            got.extend_from_slice(&out[..n * 4]);
        }
        assert_eq!(got, pcm);
        d.seek(33_333).expect("seek");
        let (n, err) = d.read(&mut out[..40]);
        assert_eq!((n, err), (10, None));
        assert_eq!(&out[..40], &pcm[33_333 * 4..33_343 * 4]);
        drop(d);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn bad_input_is_an_error() {
        assert_eq!(
            compress(&[0; 6], 44_100, 2, 12, false, LEVEL_FAST),
            Err(ApeError(1005))
        );
        assert_eq!(
            compress(&[0; 6], 44_100, 0, 16, false, LEVEL_FAST),
            Err(ApeError(1007))
        );
        assert_eq!(
            compress(&[0; 6], 44_100, 2, 16, false, LEVEL_FAST),
            Err(ApeError(5000))
        );
        let (dir, path) = temp("junk.ape", &[0x33; 5000]);
        let e = Decoder::open(File::open(&path).expect("open"))
            .err()
            .expect("error");
        assert!(!e.reason().is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn writer_streams_to_a_file() {
        let pcm = pcm16(100_000, 2);
        let (dir, path) = temp("stream.ape", &[]);
        let mut w = ApeWriter::create(&path, 48_000, 2, 16, false, LEVEL_HIGH).expect("create");
        // Uneven pieces, whole frames each.
        for piece in pcm.chunks(4 * 7_001) {
            w.write(piece).expect("write");
        }
        assert_eq!(w.frames(), 100_000);
        assert!(matches!(
            w.write(&[0; 6]),
            Err(WriteError::Ape(ApeError(5000)))
        ));
        w.finish().expect("finish");
        let mut d = Decoder::open(File::open(&path).expect("open")).expect("decoder");
        assert_eq!((d.info().rate, d.info().total_blocks), (48_000, 100_000));
        let mut out = vec![0u8; 4096 * 4];
        let mut got = Vec::new();
        loop {
            let (n, err) = d.read(&mut out);
            assert_eq!(err, None);
            if n == 0 {
                break;
            }
            got.extend_from_slice(&out[..n * 4]);
        }
        assert_eq!(got, pcm);
        drop(d);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn writer_refuses_bad_input_without_touching_the_file() {
        let (dir, path) = temp("keep.ape", b"old");
        let refused = [
            ApeWriter::create(&path, 44_100, 2, 16, false, 1234).err(),
            ApeWriter::create(&path, 44_100, 33, 16, false, LEVEL_FAST).err(),
            ApeWriter::create(&path, 44_100, 2, 20, false, LEVEL_FAST).err(),
            ApeWriter::create(&path, 0, 2, 16, false, LEVEL_FAST).err(),
            ApeWriter::create_sized(&path, 44_100, 2, 16, false, LEVEL_FAST, 0).err(),
        ];
        let codes: Vec<Option<i32>> = refused
            .iter()
            .map(|e| match e {
                Some(WriteError::Ape(ApeError(code))) => Some(*code),
                _ => None,
            })
            .collect();
        assert_eq!(
            codes,
            [Some(5000), Some(1007), Some(1005), Some(5000), Some(5000)]
        );
        assert_eq!(std::fs::read(&path).expect("read"), b"old");
        // Dropped unfinished, or finished empty: no file.
        let w = ApeWriter::create(&path, 44_100, 2, 16, false, LEVEL_FAST).expect("create");
        assert!(matches!(w.finish(), Err(WriteError::Empty)));
        assert!(!path.exists());
        let mut w = ApeWriter::create(&path, 44_100, 2, 16, false, LEVEL_FAST).expect("create");
        w.write(&pcm16(1000, 2)).expect("write");
        drop(w);
        assert!(!path.exists());
        let missing = dir.join("no such folder").join("x.ape");
        let e = ApeWriter::create(&missing, 44_100, 2, 16, false, LEVEL_FAST).err();
        assert!(matches!(e, Some(WriteError::Io(_))));
        let _ = std::fs::remove_dir_all(dir);
    }
}

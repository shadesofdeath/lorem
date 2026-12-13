//! Monkey's Audio (`third_party/mac`, Monkey's Audio License Agreement, 3-clause BSD)
//! through the C shim in `ape_shim.cpp`: decoding with file access over `std::fs::File`
//! callbacks, and compression (used to write test fixtures).

use std::ffi::{c_int, c_void};
use std::fmt;
use std::fs::File;
use std::io::{Cursor, Read, Seek, SeekFrom, Write};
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
    fn lorem_ape_compress(
        io: *const ApeIo,
        pcm: *const u8,
        bytes: i64,
        rate: c_int,
        channels: c_int,
        bits: c_int,
        is_float: c_int,
        level: c_int,
    ) -> c_int;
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
    File(File),
    Memory(Cursor<Vec<u8>>),
}

impl Backing {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Backing::File(f) => f.read(buf),
            Backing::Memory(c) => c.read(buf),
        }
    }

    fn write(&mut self, buf: &[u8]) -> std::io::Result<()> {
        match self {
            Backing::File(_) => Err(std::io::ErrorKind::PermissionDenied.into()),
            Backing::Memory(c) => c.write_all(buf),
        }
    }

    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        match self {
            Backing::File(f) => f.seek(to),
            Backing::Memory(c) => c.seek(to),
        }
    }

    fn len(&mut self) -> std::io::Result<u64> {
        match self {
            Backing::File(f) => f.metadata().map(|m| m.len()),
            Backing::Memory(c) => Ok(c.get_ref().len() as u64),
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
        }
    }
}

fn backing<'a>(ctx: *mut c_void) -> Option<&'a mut Backing> {
    // SAFETY: every ctx handed to the shim is a `Box<Backing>` owned by a `Decoder` (or a
    // local in `compress`) that outlives the native object using it; the shim calls back
    // only from inside calls made through `&mut self`, so no other reference exists.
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

/// Compresses interleaved little-endian PCM (unsigned 8-bit, signed 16/24/32-bit, or
/// 32-bit float when `float`) into the bytes of an APE file.
pub fn compress(
    pcm: &[u8],
    rate: u32,
    channels: u16,
    bits: u16,
    float: bool,
    level: i32,
) -> Result<Vec<u8>, ApeError> {
    let mut io = Box::new(Backing::Memory(Cursor::new(Vec::new())));
    let table = callbacks(&mut *io);
    let bytes = i64::try_from(pcm.len()).map_err(|_| ApeError(5000))?;
    let rate = c_int::try_from(rate).map_err(|_| ApeError(5000))?;
    // SAFETY: `pcm` is valid for `bytes` bytes; `io` outlives the call and is reached only
    // through the callbacks while the shim runs.
    let code = unsafe {
        lorem_ape_compress(
            &table,
            pcm.as_ptr(),
            bytes,
            rate,
            c_int::from(channels),
            c_int::from(bits),
            c_int::from(float),
            level,
        )
    };
    if code != 0 {
        return Err(ApeError(code));
    }
    match *io {
        Backing::Memory(c) => Ok(c.into_inner()),
        Backing::File(_) => Err(ApeError(-1)),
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
}

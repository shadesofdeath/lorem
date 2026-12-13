//! WavPack (`third_party/wavpack`, BSD-3-Clause): decoding through stream-reader callbacks
//! over `std::fs::File` (Unicode and long paths behave like every other file), plus the
//! encoder used to write test fixtures.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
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

/// Encoder settings (test fixtures).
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

/// Collects encoded blocks.
extern "C" fn cb_block_out(id: *mut c_void, data: *mut c_void, bcount: i32) -> c_int {
    // SAFETY: the ids are `Box<Vec<u8>>`s leaked by `encode` for the encoder's lifetime.
    let Some(sink) = (unsafe { id.cast::<Vec<u8>>().as_mut() }) else {
        return 0;
    };
    let Ok(count) = usize::try_from(bcount) else {
        return 0;
    };
    if count > 0 && !data.is_null() {
        // SAFETY: WavPack hands over `bcount` readable bytes.
        sink.extend_from_slice(unsafe { std::slice::from_raw_parts(data.cast::<u8>(), count) });
    }
    1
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

/// Encodes interleaved samples (integers right-justified to `bits`, or `f32` bit
/// patterns when `float`) and returns the `.wv` bytes and, when requested, the `.wvc`.
pub fn encode(p: &EncodeParams, samples: &[i32]) -> Result<(Vec<u8>, Option<Vec<u8>>), String> {
    let ch = usize::from(p.channels);
    if ch == 0 || p.rate == 0 || !(8..=32).contains(&p.bits) || (p.float && p.bits != 32) {
        return Err("invalid parameters".into());
    }
    let frames = samples.len() / ch;
    let wv = Box::into_raw(Box::new(Vec::<u8>::new()));
    let wvc = if p.correction && p.hybrid_bits.is_some() {
        Box::into_raw(Box::new(Vec::<u8>::new()))
    } else {
        ptr::null_mut()
    };
    // SAFETY: the sinks are live until reclaimed below, after WavpackCloseFile.
    let ctx = unsafe { WavpackOpenFileOutput(cb_block_out, wv.cast(), wvc.cast()) };
    let result = match NonNull::new(ctx) {
        None => Err("out of memory".to_string()),
        Some(ctx) => {
            let r = encode_into(ctx.as_ptr(), p, samples, frames);
            // SAFETY: valid context, closed exactly once.
            unsafe { WavpackCloseFile(ctx.as_ptr()) };
            r
        }
    };
    // SAFETY: both sinks came from `Box::into_raw` above and the encoder is closed.
    let (wv, wvc) = unsafe {
        let wv = *Box::from_raw(wv);
        let wvc = if wvc.is_null() {
            None
        } else {
            Some(*Box::from_raw(wvc))
        };
        (wv, wvc)
    };
    result.map(|()| (wv, wvc))
}

fn encode_into(
    ctx: *mut WavpackContext,
    p: &EncodeParams,
    samples: &[i32],
    frames: usize,
) -> Result<(), String> {
    let ch = usize::from(p.channels);
    let mut flags = CONFIG_HIGH_FLAG;
    let mut bitrate = 0.0;
    if let Some(bits) = p.hybrid_bits {
        flags |= CONFIG_HYBRID_FLAG;
        bitrate = bits;
        if p.correction {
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
        xmode: 0,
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
    // SAFETY: valid context and configuration; no channel identities are passed.
    if unsafe { WavpackSetConfiguration64(ctx, &mut config, frames as i64, ptr::null()) } == 0 {
        return Err(error_message(ctx, "invalid configuration"));
    }
    // SAFETY: valid, configured context.
    if unsafe { WavpackPackInit(ctx) } == 0 {
        return Err(error_message(ctx, "cannot start encoding"));
    }
    let mut chunk = Vec::with_capacity(4096 * ch);
    for block in samples[..frames * ch].chunks(4096 * ch) {
        chunk.clear();
        chunk.extend_from_slice(block);
        let n = (block.len() / ch) as u32;
        // SAFETY: `chunk` holds `n * channels` samples; WavPack may modify the buffer,
        // which is why it is a scratch copy.
        if unsafe { WavpackPackSamples(ctx, chunk.as_mut_ptr(), n) } == 0 {
            return Err(error_message(ctx, "encoding failed"));
        }
    }
    // SAFETY: valid context.
    if unsafe { WavpackFlushSamples(ctx) } == 0 {
        return Err(error_message(ctx, "encoding failed"));
    }
    Ok(())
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
}

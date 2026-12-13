//! Media Foundation (README §9): the Source Reader decodes whatever Windows can play to
//! interleaved `f32` (HE-AAC, and everything Symphonia cannot probe or decode), and the
//! Sink Writer encodes PCM with the system encoders (AAC, HE-AAC, MP3, WMA, FLAC, ALAC):
//! streaming for the converter ([`MfEncoder`]), whole buffers for the test fixtures
//! (`cargo xtask gen-fixtures`, [`encode`]). [`encoder_caps`] tells what the encoders of
//! this machine take.
//!
//! Threading: Media Foundation objects are free-threaded, so a reader opened on one
//! thread (prefetch) may be used on another (decode), and an encoder may move between
//! worker threads. Every entry point joins the multithreaded apartment for its duration
//! ([`ComGuard`] is reference counted, so a thread that is already in the MTA pays
//! nothing extra; callers never need to initialise COM themselves) and the platform
//! itself is held by an `MFStartup` / `MFShutdown` guard per reader or encode job.

use super::com::ComGuard;
use super::{wide_os, SysError, SysResult};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::core::{Interface, GUID, PCWSTR, PROPVARIANT};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;

/// 100-nanosecond units per second (Media Foundation time).
pub const HNS_PER_SEC: u64 = 10_000_000;

/// `MF_SOURCE_READER_FIRST_AUDIO_STREAM` as the `u32` the methods take.
const AUDIO_STREAM: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

/// `MFStartup` / `MFShutdown` (Media Foundation counts the calls process-wide).
struct Platform(());

impl Platform {
    fn start() -> SysResult<Platform> {
        // SAFETY: MFStartup has no preconditions; balanced by MFShutdown in Drop.
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE)? };
        Ok(Platform(()))
    }
}

impl Drop for Platform {
    fn drop(&mut self) {
        // SAFETY: balances the successful MFStartup of this guard.
        let _ = unsafe { MFShutdown() };
    }
}

/// Codec of the stream as the media source describes it (native media type subtype).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MfCodec {
    /// AAC (MPEG-4 raw or ADTS); see [`NativeFormat::aac_profile_level`] and
    /// [`NativeFormat::user_data`] for SBR / PS.
    Aac,
    Mp3,
    /// MPEG-1/2 Layer I/II.
    Mpeg,
    /// Windows Media Audio 9 Standard (`0x161`).
    Wma,
    /// Windows Media Audio 9 Professional (`0x162`).
    WmaPro,
    /// Windows Media Audio 9 Lossless (`0x163`).
    WmaLossless,
    /// Windows Media Audio Voice.
    WmaVoice,
    Alac,
    Flac,
    /// Integer or float PCM.
    Pcm,
    Ac3,
    Eac3,
    Dts,
    Opus,
    Vorbis,
    AmrNb,
    AmrWb,
    #[default]
    Other,
}

/// Subtype the MPEG-4 source reports for Apple Lossless (`'alac'` FOURCC GUID).
const MP4_ALAC: GUID = GUID::from_u128(0x616c6163_767a_494d_b478_f29d25dc9037);

fn codec_of(subtype: &GUID) -> MfCodec {
    let table: [(GUID, MfCodec); 21] = [
        (MFAudioFormat_AAC, MfCodec::Aac),
        (MFAudioFormat_ADTS, MfCodec::Aac),
        (MFAudioFormat_MP3, MfCodec::Mp3),
        (MFAudioFormat_MPEG, MfCodec::Mpeg),
        (MFAudioFormat_WMAudioV8, MfCodec::Wma),
        (MFAudioFormat_WMAudioV9, MfCodec::WmaPro),
        (MFAudioFormat_WMAudio_Lossless, MfCodec::WmaLossless),
        (MFAudioFormat_MSP1, MfCodec::WmaVoice),
        (MFAudioFormat_ALAC, MfCodec::Alac),
        (MP4_ALAC, MfCodec::Alac),
        (MFAudioFormat_FLAC, MfCodec::Flac),
        (MFAudioFormat_PCM, MfCodec::Pcm),
        (MFAudioFormat_Float, MfCodec::Pcm),
        (MFAudioFormat_LPCM, MfCodec::Pcm),
        (MFAudioFormat_Dolby_AC3, MfCodec::Ac3),
        (MFAudioFormat_Dolby_DDPlus, MfCodec::Eac3),
        (MFAudioFormat_DTS, MfCodec::Dts),
        (MFAudioFormat_Opus, MfCodec::Opus),
        (MFAudioFormat_Vorbis, MfCodec::Vorbis),
        (MFAudioFormat_AMR_NB, MfCodec::AmrNb),
        (MFAudioFormat_AMR_WB, MfCodec::AmrWb),
    ];
    table
        .iter()
        .find(|(g, _)| g == subtype)
        .map_or(MfCodec::Other, |(_, c)| *c)
}

/// The stream as stored in the file (before decoding).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeFormat {
    pub codec: MfCodec,
    pub rate: u32,
    pub channels: u16,
    /// Bits per sample when the source states it (lossless codecs, PCM), else 0.
    pub bits: u16,
    /// Nominal bytes per second (0 when unknown).
    pub avg_bytes_per_sec: u32,
    /// `MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION` (0 when absent).
    pub aac_profile_level: u32,
    /// `MF_MT_USER_DATA`. For AAC: the `HEAACWAVEINFO` tail (12 bytes) followed by the
    /// AudioSpecificConfig.
    pub user_data: Vec<u8>,
}

/// Sample layout of the decoded output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SampleKind {
    F32,
    U8,
    I16,
    I24,
    I32,
}

impl SampleKind {
    fn bytes(self) -> usize {
        match self {
            SampleKind::U8 => 1,
            SampleKind::I16 => 2,
            SampleKind::I24 => 3,
            SampleKind::F32 | SampleKind::I32 => 4,
        }
    }
}

/// Decoded (output) format of a [`SourceReader`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PcmFormat {
    pub rate: u32,
    pub channels: u16,
    /// `SPEAKER_*` mask (0 when the decoder does not say).
    pub mask: u32,
    kind: SampleKind,
}

/// One decoded block appended by [`SourceReader::read`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block {
    /// Presentation time of the first frame (100 ns), when the sample carries one.
    pub time_hns: Option<i64>,
    /// Frames appended.
    pub frames: usize,
    /// The output format changed before this block (see [`SourceReader::format`]).
    pub format_changed: bool,
}

/// Appends interleaved `f32` samples converted from `bytes` (whole samples only).
fn convert(bytes: &[u8], kind: SampleKind, out: &mut Vec<f32>) -> usize {
    let n = bytes.len() / kind.bytes();
    out.reserve(n);
    match kind {
        SampleKind::F32 => out.extend(
            bytes
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
        ),
        SampleKind::U8 => out.extend(bytes.iter().map(|&b| (f32::from(b) - 128.0) / 128.0)),
        SampleKind::I16 => out.extend(
            bytes
                .chunks_exact(2)
                .map(|b| f32::from(i16::from_le_bytes([b[0], b[1]])) / 32_768.0),
        ),
        SampleKind::I24 => out.extend(
            bytes
                .chunks_exact(3)
                .map(|b| (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0),
        ),
        SampleKind::I32 => out.extend(bytes.chunks_exact(4).map(|b| {
            (f64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]])) / 2_147_483_648.0) as f32
        })),
    }
    n
}

/// Reads a `UINT32` attribute, `None` when missing.
fn get_u32(attrs: &IMFAttributes, key: &GUID) -> Option<u32> {
    // SAFETY: plain attribute lookup on a live object.
    unsafe { attrs.GetUINT32(key) }.ok()
}

/// Reads a blob attribute (empty when missing).
fn get_blob(attrs: &IMFAttributes, key: &GUID) -> Vec<u8> {
    // SAFETY: the buffer is sized from GetBlobSize and GetBlob writes at most that much.
    unsafe {
        let Ok(len) = attrs.GetBlobSize(key) else {
            return Vec::new();
        };
        let mut buf = vec![0u8; len as usize];
        let mut got = 0u32;
        if attrs.GetBlob(key, &mut buf, Some(&mut got)).is_err() {
            return Vec::new();
        }
        buf.truncate(got as usize);
        buf
    }
}

fn native_format(t: &IMFMediaType) -> SysResult<NativeFormat> {
    // SAFETY: attribute reads on a live media type.
    let (major, subtype) = unsafe { (t.GetGUID(&MF_MT_MAJOR_TYPE)?, t.GetGUID(&MF_MT_SUBTYPE)?) };
    if major != MFMediaType_Audio {
        return Err(SysError::msg("no audio stream"));
    }
    let codec = codec_of(&subtype);
    let attrs: &IMFAttributes = t;
    let bits = match codec {
        MfCodec::Alac | MfCodec::Flac | MfCodec::Pcm | MfCodec::WmaLossless => {
            get_u32(attrs, &MF_MT_AUDIO_BITS_PER_SAMPLE).unwrap_or(0)
        }
        _ => 0,
    };
    Ok(NativeFormat {
        codec,
        rate: get_u32(attrs, &MF_MT_AUDIO_SAMPLES_PER_SECOND).unwrap_or(0),
        channels: u16::try_from(get_u32(attrs, &MF_MT_AUDIO_NUM_CHANNELS).unwrap_or(0))
            .unwrap_or(0),
        bits: u16::try_from(bits).unwrap_or(0),
        avg_bytes_per_sec: get_u32(attrs, &MF_MT_AUDIO_AVG_BYTES_PER_SECOND).unwrap_or(0),
        aac_profile_level: get_u32(attrs, &MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION).unwrap_or(0),
        user_data: get_blob(attrs, &MF_MT_USER_DATA),
    })
}

fn pcm_format(t: &IMFMediaType) -> SysResult<PcmFormat> {
    // SAFETY: attribute reads on a live media type.
    let subtype = unsafe { t.GetGUID(&MF_MT_SUBTYPE)? };
    let attrs: &IMFAttributes = t;
    let rate = get_u32(attrs, &MF_MT_AUDIO_SAMPLES_PER_SECOND).unwrap_or(0);
    let channels = get_u32(attrs, &MF_MT_AUDIO_NUM_CHANNELS).unwrap_or(0);
    if rate == 0 || channels == 0 || channels > 32 {
        return Err(SysError::msg("unknown output format"));
    }
    let bits = get_u32(attrs, &MF_MT_AUDIO_BITS_PER_SAMPLE).unwrap_or(0);
    // The container size of a sample; 24-bit data may travel in 32-bit containers.
    let container = get_u32(attrs, &MF_MT_AUDIO_BLOCK_ALIGNMENT)
        .filter(|&b| b > 0 && b % channels == 0)
        .map_or(bits, |b| b / channels * 8);
    let kind = if subtype == MFAudioFormat_Float && container == 32 {
        SampleKind::F32
    } else if subtype == MFAudioFormat_PCM {
        match container {
            8 => SampleKind::U8,
            16 => SampleKind::I16,
            24 => SampleKind::I24,
            32 => SampleKind::I32,
            _ => return Err(SysError::msg("unsupported sample format")),
        }
    } else {
        return Err(SysError::msg("unsupported sample format"));
    };
    Ok(PcmFormat {
        rate,
        channels: channels as u16,
        mask: get_u32(attrs, &MF_MT_AUDIO_CHANNEL_MASK).unwrap_or(0),
        kind,
    })
}

/// Asks the reader to decode to `subtype` (rate and channels left to the decoder).
fn request_output(reader: &IMFSourceReader, subtype: &GUID) -> SysResult<()> {
    // SAFETY: a partial media type created and configured here, passed to a live reader.
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        reader.SetCurrentMediaType(AUDIO_STREAM, None, &t)?;
    }
    Ok(())
}

/// Media Foundation Source Reader on the first audio stream of a file, decoding to PCM
/// (`f32` when the decoder offers it, integer PCM otherwise, always returned as `f32`).
pub struct SourceReader {
    /// `Option` so that Drop can release it inside an apartment scope.
    reader: Option<IMFSourceReader>,
    native: NativeFormat,
    format: PcmFormat,
    duration_hns: Option<u64>,
    /// Released after the reader (fields drop in declaration order).
    _platform: Platform,
}

// SAFETY: Media Foundation objects are free-threaded (they have no apartment affinity),
// and the reader is only ever moved to another thread, never shared (no `Sync`).
unsafe impl Send for SourceReader {}

impl SourceReader {
    /// Opens `path` (any length, any characters) and selects its first audio stream.
    pub fn open(path: &Path) -> SysResult<SourceReader> {
        let _com = ComGuard::mta();
        let platform = Platform::start()?;
        let url = wide_os(path.as_os_str());
        // SAFETY: `url` is NUL-terminated and outlives the call; default attributes.
        let reader = unsafe { MFCreateSourceReaderFromURL(PCWSTR(url.as_ptr()), None)? };
        // SAFETY: method calls on the reader created above.
        let native = unsafe {
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(AUDIO_STREAM, true)?;
            native_format(&reader.GetNativeMediaType(AUDIO_STREAM, 0)?)?
        };
        if request_output(&reader, &MFAudioFormat_Float).is_err() {
            request_output(&reader, &MFAudioFormat_PCM)?;
        }
        // SAFETY: method call on the reader created above.
        let format = pcm_format(&unsafe { reader.GetCurrentMediaType(AUDIO_STREAM)? })?;
        // SAFETY: method call on the reader; the PROPVARIANT is owned by us.
        let duration_hns = unsafe {
            reader.GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
        }
        .ok()
        .and_then(|v| u64::try_from(&v).ok())
        .filter(|&d| d > 0);
        Ok(SourceReader {
            reader: Some(reader),
            native,
            format,
            duration_hns,
            _platform: platform,
        })
    }

    /// The stream as stored in the file.
    pub fn native(&self) -> &NativeFormat {
        &self.native
    }

    /// The current decoded format.
    pub fn format(&self) -> PcmFormat {
        self.format
    }

    /// Duration reported by the media source (100 ns units).
    pub fn duration_hns(&self) -> Option<u64> {
        self.duration_hns
    }

    fn reader(&self) -> SysResult<&IMFSourceReader> {
        self.reader
            .as_ref()
            .ok_or_else(|| SysError::msg("reader closed"))
    }

    /// Seeks to `hns` (100 ns units). Media Foundation lands at or before the target; the
    /// caller trims to the exact frame with the block timestamps.
    pub fn seek(&mut self, hns: u64) -> SysResult<()> {
        let _com = ComGuard::mta();
        let reader = self.reader()?;
        let position = PROPVARIANT::from(i64::try_from(hns).unwrap_or(i64::MAX));
        // SAFETY: GUID_NULL selects 100-ns units; `position` outlives the call.
        unsafe { reader.SetCurrentPosition(&GUID::zeroed(), &position)? };
        Ok(())
    }

    /// Decodes the next block and appends it to `out` as interleaved `f32`.
    /// `Ok(None)` at the end of the stream.
    pub fn read(&mut self, out: &mut Vec<f32>) -> SysResult<Option<Block>> {
        let _com = ComGuard::mta();
        let mut format_changed = false;
        loop {
            let reader = self.reader()?;
            let (mut flags, mut time) = (0u32, 0i64);
            let mut sample: Option<IMFSample> = None;
            // SAFETY: the out-pointers reference live locals for the duration of the call.
            unsafe {
                reader.ReadSample(
                    AUDIO_STREAM,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut time),
                    Some(&mut sample),
                )?;
            }
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                return Err(SysError::msg("decoder error"));
            }
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                // SAFETY: method call on the live reader.
                let t = unsafe { reader.GetCurrentMediaType(AUDIO_STREAM)? };
                self.format = pcm_format(&t)?;
                format_changed = true;
            }
            let Some(sample) = sample else {
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    return Ok(None);
                }
                // Stream tick (gap) or a format change without data.
                continue;
            };
            // SAFETY: plain method call on a sample we own.
            let has_time = unsafe { sample.GetSampleTime() }.is_ok();
            let samples = append_sample(&sample, self.format.kind, out)?;
            return Ok(Some(Block {
                time_hns: has_time.then_some(time),
                frames: samples / usize::from(self.format.channels.max(1)),
                format_changed,
            }));
        }
    }
}

impl Drop for SourceReader {
    fn drop(&mut self) {
        let _com = ComGuard::mta();
        self.reader = None;
    }
}

/// Copies the samples of `sample` into `out`; returns the number of samples appended.
fn append_sample(sample: &IMFSample, kind: SampleKind, out: &mut Vec<f32>) -> SysResult<usize> {
    // SAFETY: the buffer memory is only read while it is locked, and the slice does not
    // outlive the lock (`convert` cannot panic in between).
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer()?;
        let mut data: *mut u8 = std::ptr::null_mut();
        let mut len = 0u32;
        buffer.Lock(&mut data, None, Some(&mut len))?;
        let n = if data.is_null() {
            0
        } else {
            convert(std::slice::from_raw_parts(data, len as usize), kind, out)
        };
        let _ = buffer.Unlock();
        Ok(n)
    }
}

// ---- encoding ---------------------------------------------------------------------

/// What [`MfEncoder`] (and [`encode`]) produces.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EncodeFormat {
    /// AAC-LC in MPEG-4 (`.m4a`).
    Aac,
    /// HE-AAC (AAC + SBR) in MPEG-4, when the system encoder offers it.
    HeAac,
    /// MPEG-1 Layer III (`.mp3`).
    Mp3,
    /// Windows Media Audio 9 Standard in ASF (`.wma`).
    Wma,
    /// FLAC (`.flac`).
    Flac,
    /// Apple Lossless in MPEG-4 (`.m4a`).
    Alac,
}

impl EncodeFormat {
    /// Every format, in declaration order.
    pub const ALL: [EncodeFormat; 6] = [
        EncodeFormat::Aac,
        EncodeFormat::HeAac,
        EncodeFormat::Mp3,
        EncodeFormat::Wma,
        EncodeFormat::Flac,
        EncodeFormat::Alac,
    ];

    /// Short display name: `AAC`, `HE-AAC`, `MP3`, `WMA`, `FLAC` or `ALAC`.
    pub fn name(self) -> &'static str {
        match self {
            EncodeFormat::Aac => "AAC",
            EncodeFormat::HeAac => "HE-AAC",
            EncodeFormat::Mp3 => "MP3",
            EncodeFormat::Wma => "WMA",
            EncodeFormat::Flac => "FLAC",
            EncodeFormat::Alac => "ALAC",
        }
    }

    /// File extension of the container (`m4a`, `mp3`, `wma` or `flac`).
    pub fn extension(self) -> &'static str {
        match self {
            EncodeFormat::Aac | EncodeFormat::HeAac | EncodeFormat::Alac => "m4a",
            EncodeFormat::Mp3 => "mp3",
            EncodeFormat::Wma => "wma",
            EncodeFormat::Flac => "flac",
        }
    }

    /// FLAC and ALAC.
    pub fn is_lossless(self) -> bool {
        matches!(self, EncodeFormat::Flac | EncodeFormat::Alac)
    }

    fn container_and_subtype(self) -> (GUID, GUID) {
        match self {
            EncodeFormat::Aac | EncodeFormat::HeAac => {
                (MFTranscodeContainerType_MPEG4, MFAudioFormat_AAC)
            }
            EncodeFormat::Alac => (MFTranscodeContainerType_MPEG4, MFAudioFormat_ALAC),
            EncodeFormat::Mp3 => (MFTranscodeContainerType_MP3, MFAudioFormat_MP3),
            EncodeFormat::Wma => (MFTranscodeContainerType_ASF, MFAudioFormat_WMAudioV8),
            EncodeFormat::Flac => (MFTranscodeContainerType_FLAC, MFAudioFormat_FLAC),
        }
    }
}

/// Parameters of an [`MfEncoder`] (or [`encode`]) job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodeParams {
    pub format: EncodeFormat,
    pub rate: u32,
    pub channels: u16,
    /// Bits of the input PCM (8, 16, 24 or 32; the lossy encoders take 16); also the
    /// depth of lossless output.
    pub bits: u16,
    /// Target bitrate of lossy formats (the nearest one the encoder offers is used).
    pub kbps: u32,
}

/// Profile family of an `MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION` value (ISO/IEC
/// 14496-3 audioProfileLevelIndication). No value, or "unspecified", means AAC-LC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AacFamily {
    Lc,
    /// HE-AAC v1 (AAC + SBR).
    He,
    /// HE-AAC v2 (AAC + SBR + parametric stereo).
    HeV2,
    Other,
}

fn aac_family(level: Option<u32>) -> AacFamily {
    match level {
        None | Some(0x00 | 0x28..=0x2B | 0x50 | 0x51 | 0xFE | 0xFF) => AacFamily::Lc,
        Some(0x2C..=0x2F | 0x52 | 0x53) => AacFamily::He,
        Some(0x30..=0x33 | 0x54 | 0x55) => AacFamily::HeV2,
        Some(_) => AacFamily::Other,
    }
}

/// Whether an output type of the format's encoder belongs to `format`: the AAC encoder
/// offers AAC-LC, HE-AAC and HE-AAC v2 types side by side.
fn belongs_to(t: &IMFMediaType, format: EncodeFormat) -> bool {
    let family = aac_family(get_u32(t, &MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION));
    match format {
        EncodeFormat::Aac => family == AacFamily::Lc,
        EncodeFormat::HeAac => family == AacFamily::He,
        _ => true,
    }
}

/// `MF_MT_AUDIO_AVG_BYTES_PER_SECOND` (0 when missing).
fn avg_bytes(t: &IMFMediaType) -> u64 {
    u64::from(get_u32(t, &MF_MT_AUDIO_AVG_BYTES_PER_SECOND).unwrap_or(0))
}

/// A type the encoder of `format` offers that [`MfEncoder`] can use: one of the format
/// and, for lossy formats, with a bitrate.
fn usable(t: &IMFMediaType, format: EncodeFormat) -> bool {
    belongs_to(t, format) && (format.is_lossless() || avg_bytes(t) > 0)
}

/// Output types the system encoders for `subtype` offer (empty when there is none or
/// it needs an input type first).
fn offered_types(subtype: &GUID) -> Vec<IMFMediaType> {
    let flags = (MFT_ENUM_FLAG_ALL.0 & !MFT_ENUM_FLAG_FIELDOFUSE.0) as u32;
    // SAFETY: enumeration call; the collection elements are COM objects we cast.
    unsafe {
        let Ok(list) = MFTranscodeGetAudioOutputAvailableTypes(subtype, flags, None) else {
            return Vec::new();
        };
        let n = list.GetElementCount().unwrap_or(0);
        (0..n)
            .filter_map(|i| list.GetElement(i).ok()?.cast::<IMFMediaType>().ok())
            .collect()
    }
}

/// The offered type of the format that matches rate, channels (and depth) with the
/// bitrate closest to the request (the higher one of two equally close).
fn pick_offered(types: &[IMFMediaType], p: &EncodeParams) -> Option<IMFMediaType> {
    let want = u64::from(p.kbps) * 125;
    types
        .iter()
        .filter(|t| {
            get_u32(t, &MF_MT_AUDIO_SAMPLES_PER_SECOND) == Some(p.rate)
                && get_u32(t, &MF_MT_AUDIO_NUM_CHANNELS) == Some(u32::from(p.channels))
                && usable(t, p.format)
                && (!p.format.is_lossless()
                    || get_u32(t, &MF_MT_AUDIO_BITS_PER_SAMPLE)
                        .is_none_or(|b| b == u32::from(p.bits)))
        })
        .min_by_key(|t| {
            let have = avg_bytes(t);
            (have.abs_diff(want), std::cmp::Reverse(have))
        })
        .cloned()
}

/// An output type built from the documented attributes of the system encoders.
fn built_type(p: &EncodeParams, subtype: &GUID) -> SysResult<IMFMediaType> {
    // SAFETY: a media type created and configured here.
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, p.rate)?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, u32::from(p.channels))?;
        match p.format {
            EncodeFormat::Aac | EncodeFormat::HeAac => {
                t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, p.kbps * 125)?;
                t.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
                let level = if p.format == EncodeFormat::HeAac {
                    0x2C
                } else {
                    0x29
                };
                t.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, level)?;
            }
            EncodeFormat::Mp3 => {
                t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, p.kbps * 125)?;
            }
            EncodeFormat::Flac | EncodeFormat::Alac => {
                t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, u32::from(p.bits))?;
            }
            EncodeFormat::Wma => return Err(SysError::msg("no WMA encoder")),
        }
        Ok(t)
    }
}

/// Uncompressed input type: little-endian integer PCM (8-bit unsigned, as in WAV).
fn pcm_input_type(p: &EncodeParams) -> SysResult<IMFMediaType> {
    let block = u32::from(p.channels) * u32::from(p.bits / 8);
    // SAFETY: a media type created and configured here.
    unsafe {
        let t = MFCreateMediaType()?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
        t.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
        t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, p.rate)?;
        t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, u32::from(p.channels))?;
        t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, u32::from(p.bits))?;
        t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, block)?;
        t.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, block * p.rate)?;
        t.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
        Ok(t)
    }
}

fn frames_to_hns(frames: u64, rate: u32) -> i64 {
    let v = u128::from(frames) * u128::from(HNS_PER_SEC) / u128::from(rate.max(1));
    i64::try_from(v).unwrap_or(i64::MAX)
}

/// Input an [`MfEncoder`] lets the Sink Writer queue before `write` waits for the
/// encoder (about 24 s of CD audio: enough to keep a lossy encoder busy, which takes
/// input more slowly than it is produced; the lossless ones keep up).
pub const MAX_QUEUED_BYTES: usize = 4 << 20;

/// How long the encoder may take no input before a write gives up.
const STALL_TIMEOUT: Duration = Duration::from_secs(30);

/// Creates the Sink Writer for `path` with the encoder stream configured and writing
/// started.
fn open_writer(path: &Path, p: &EncodeParams) -> SysResult<(IMFSinkWriter, u32)> {
    let (container, subtype) = p.format.container_and_subtype();
    let url = wide_os(path.as_os_str());
    // SAFETY: standard Sink Writer sequence on objects created here; `url` is
    // NUL-terminated and outlives the call that uses it.
    unsafe {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 1)?;
        let attrs = attrs.ok_or_else(|| SysError::msg("no attributes"))?;
        attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &container)?;
        // The Sink Writer's own throttling paces input so tightly that AAC encodes at a
        // third of its speed; `MfEncoder` bounds the queue itself instead.
        attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        let writer = MFCreateSinkWriterFromURL(PCWSTR(url.as_ptr()), None, &attrs)?;
        let offered = pick_offered(&offered_types(&subtype), p);
        let stream = match offered.map(|t| writer.AddStream(&t)) {
            Some(Ok(s)) => s,
            _ => writer.AddStream(&built_type(p, &subtype)?)?,
        };
        writer.SetInputMediaType(stream, &pcm_input_type(p)?, None)?;
        writer.BeginWriting()?;
        Ok((writer, stream))
    }
}

/// A streaming encode job: PCM in, one file out, through the Media Foundation Sink
/// Writer and the system encoder of [`EncodeParams::format`]. Memory stays constant
/// (100 ms of PCM is collected per Media Foundation sample, and `write` waits while
/// the encoder has more than [`MAX_QUEUED_BYTES`] of input to catch up on), so files of
/// any length can be written.
///
/// Threading: Media Foundation objects are free-threaded, so the encoder may be
/// created on one thread and written, finished or dropped on any other (`Send`, not
/// `Sync`). Callers need no COM or Media Foundation setup of their own: every method
/// joins the multithreaded apartment for its duration (a thread that is already in a
/// single-threaded apartment keeps it; the calls work there too, but block its message
/// loop) and the encoder holds a Media Foundation platform reference (`MFStartup`)
/// until it is dropped.
///
/// The output is complete only after [`MfEncoder::finish`]: an encoder that fails, or
/// is dropped unfinished, removes its file.
pub struct MfEncoder {
    /// `Option` so that `finish` and Drop can release it inside an apartment scope.
    writer: Option<IMFSinkWriter>,
    stream: u32,
    params: EncodeParams,
    /// Bytes per interleaved frame.
    frame_bytes: usize,
    /// Bytes per Media Foundation sample (100 ms of whole frames).
    chunk_bytes: usize,
    /// Whole frames collected for the next sample (less than `chunk_bytes`).
    pending: Vec<u8>,
    /// Frames handed to the Sink Writer (the timestamp of the next sample).
    sent: u64,
    path: PathBuf,
    /// `finish` succeeded: Drop keeps the file.
    finished: bool,
    /// Released after the writer (fields drop in declaration order, after Drop).
    _platform: Platform,
}

// SAFETY: Media Foundation objects are free-threaded (they have no apartment affinity),
// every method joins an apartment on the calling thread, and the encoder is only ever
// moved to another thread, never shared (no `Sync`).
unsafe impl Send for MfEncoder {}

impl MfEncoder {
    /// Starts encoding to `path` (created or replaced). Fails, leaving no file behind,
    /// when the PCM description is invalid or this Windows has no encoder that takes
    /// it; the error carries the system message.
    pub fn create(path: &Path, params: &EncodeParams) -> SysResult<MfEncoder> {
        if !matches!(params.bits, 8 | 16 | 24 | 32) || params.channels == 0 || params.rate == 0 {
            return Err(SysError::msg("unsupported PCM input"));
        }
        let _com = ComGuard::mta();
        let platform = Platform::start()?;
        let (writer, stream) = match open_writer(path, params) {
            Ok(w) => w,
            Err(e) => {
                let _ = std::fs::remove_file(path);
                return Err(e);
            }
        };
        let frame_bytes = usize::from(params.channels) * usize::from(params.bits / 8);
        let chunk_bytes = (params.rate as usize / 10).max(1) * frame_bytes;
        Ok(MfEncoder {
            writer: Some(writer),
            stream,
            params: *params,
            frame_bytes,
            chunk_bytes,
            pending: Vec::with_capacity(chunk_bytes),
            sent: 0,
            path: path.to_path_buf(),
            finished: false,
            _platform: platform,
        })
    }

    pub fn params(&self) -> &EncodeParams {
        &self.params
    }

    /// Frames written so far.
    pub fn frames(&self) -> u64 {
        self.sent + (self.pending.len() / self.frame_bytes) as u64
    }

    /// Encodes interleaved little-endian integer PCM of `params.bits` (8-bit unsigned
    /// as in WAV, wider samples signed), whole frames only. The audio is passed on in
    /// 100 ms samples, so the output does not depend on how it is split into calls.
    pub fn write(&mut self, pcm: &[u8]) -> SysResult<()> {
        if !pcm.len().is_multiple_of(self.frame_bytes) {
            return Err(SysError::msg("partial PCM frame"));
        }
        let _com = ComGuard::mta();
        let mut rest = pcm;
        if !self.pending.is_empty() {
            let take = (self.chunk_bytes - self.pending.len()).min(rest.len());
            self.pending.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if self.pending.len() == self.chunk_bytes {
                let mut chunk = std::mem::take(&mut self.pending);
                let sent = self.send(&chunk);
                chunk.clear();
                self.pending = chunk;
                sent?;
            }
        }
        while rest.len() >= self.chunk_bytes {
            let (chunk, tail) = rest.split_at(self.chunk_bytes);
            self.send(chunk)?;
            rest = tail;
        }
        self.pending.extend_from_slice(rest);
        Ok(())
    }

    /// Waits while the Sink Writer holds more than [`MAX_QUEUED_BYTES`] (or two
    /// samples) of input the encoder has not taken yet. Fails when the encoder makes no
    /// progress for [`STALL_TIMEOUT`].
    fn wait_for_room(&self, writer: &IMFSinkWriter) -> SysResult<()> {
        let limit = MAX_QUEUED_BYTES.max(2 * self.chunk_bytes);
        let mut progress = (u64::MAX, Instant::now());
        loop {
            let mut stats = MF_SINK_WRITER_STATISTICS {
                cb: std::mem::size_of::<MF_SINK_WRITER_STATISTICS>() as u32,
                ..Default::default()
            };
            // SAFETY: `stats` is a properly sized out structure for a live writer.
            let known = unsafe { writer.GetStatistics(self.stream, &mut stats) }.is_ok();
            if !known || stats.dwByteCountQueued as usize <= limit {
                return Ok(());
            }
            let now = Instant::now();
            if stats.qwNumSamplesEncoded != progress.0 {
                progress = (stats.qwNumSamplesEncoded, now);
            } else if now.duration_since(progress.1) > STALL_TIMEOUT {
                return Err(SysError::msg("the encoder stopped taking input"));
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Hands whole frames to the Sink Writer as one sample.
    fn send(&mut self, chunk: &[u8]) -> SysResult<()> {
        let writer = self
            .writer
            .as_ref()
            .ok_or_else(|| SysError::msg("encoder closed"))?;
        self.wait_for_room(writer)?;
        let frames = (chunk.len() / self.frame_bytes) as u64;
        let len = u32::try_from(chunk.len()).map_err(|_| SysError::msg("chunk too large"))?;
        let rate = self.params.rate;
        // SAFETY: the buffer holds `len` bytes and is written only while locked; the
        // sample and buffer are created here and handed to the live writer.
        unsafe {
            let buffer = MFCreateMemoryBuffer(len)?;
            let mut data: *mut u8 = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None)?;
            if data.is_null() {
                let _ = buffer.Unlock();
                return Err(SysError::msg("buffer lock failed"));
            }
            std::ptr::copy_nonoverlapping(chunk.as_ptr(), data, chunk.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(len)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            let start = frames_to_hns(self.sent, rate);
            let end = frames_to_hns(self.sent + frames, rate);
            sample.SetSampleTime(start)?;
            sample.SetSampleDuration(end - start)?;
            writer.WriteSample(self.stream, &sample)?;
        }
        self.sent += frames;
        Ok(())
    }

    /// Encodes the rest of the audio and completes the file. On failure (Media
    /// Foundation refuses an empty stream, for one) the file is removed.
    pub fn finish(mut self) -> SysResult<()> {
        let _com = ComGuard::mta();
        if !self.pending.is_empty() {
            let chunk = std::mem::take(&mut self.pending);
            self.send(&chunk)?;
        }
        let writer = self
            .writer
            .take()
            .ok_or_else(|| SysError::msg("encoder closed"))?;
        // SAFETY: completes the file; the writer is released right after.
        unsafe { writer.Finalize()? };
        drop(writer);
        self.finished = true;
        Ok(())
    }
}

impl Drop for MfEncoder {
    fn drop(&mut self) {
        let _com = ComGuard::mta();
        if let Some(writer) = self.writer.take() {
            if self.sent > 0 {
                // Releasing a Sink Writer with samples in flight can deadlock inside
                // Media Foundation (seen with the FLAC sink, every few attempts), so
                // the file is completed first and removed below; throttling keeps what
                // is in flight small.
                // SAFETY: completes the file of a live writer, released right after.
                let _ = unsafe { writer.Finalize() };
            }
            drop(writer);
        }
        if !self.finished {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Encodes interleaved little-endian integer PCM (`params.bits` 16 or 24) with the
/// system encoder for `params.format` into `path` (an [`MfEncoder`] job; a trailing
/// partial frame is ignored). A failed job leaves no file behind. Errors carry the
/// system message, e.g. when this Windows has no such encoder.
pub fn encode(path: &Path, params: &EncodeParams, pcm: &[u8]) -> SysResult<()> {
    if !matches!(params.bits, 16 | 24) {
        return Err(SysError::msg("unsupported PCM input"));
    }
    let mut encoder = MfEncoder::create(path, params)?;
    let whole = pcm.len() / encoder.frame_bytes * encoder.frame_bytes;
    encoder.write(&pcm[..whole])?;
    encoder.finish()
}

// ---- encoder capabilities -----------------------------------------------------------

/// One output configuration of a system encoder.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct OutputType {
    pub rate: u32,
    pub channels: u16,
    /// Stored bit depth of a lossless type (0 for lossy types).
    pub bits: u16,
    /// Nominal bitrate of a lossy type in kbps (0 for lossless types).
    pub kbps: u32,
}

/// What the system encoder of a format takes on this machine ([`encoder_caps`]), as
/// data a converter can show and validate against before it starts a job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncoderCaps {
    pub format: EncodeFormat,
    /// PCM depths [`MfEncoder`] takes as input. Lossless formats store the input depth;
    /// the lossy encoders typically take 16-bit PCM only.
    pub input_bits: Vec<u16>,
    /// Every configuration the encoder offers, sorted (rate, channels, depth, bitrate).
    pub types: Vec<OutputType>,
}

fn sorted_unique<T: Ord>(items: impl Iterator<Item = T>) -> Vec<T> {
    let mut v: Vec<T> = items.collect();
    v.sort_unstable();
    v.dedup();
    v
}

impl EncoderCaps {
    /// Sample rates of all configurations, ascending.
    pub fn rates(&self) -> Vec<u32> {
        sorted_unique(self.types.iter().map(|t| t.rate))
    }

    /// Channel counts of all configurations, ascending.
    pub fn channel_counts(&self) -> Vec<u16> {
        sorted_unique(self.types.iter().map(|t| t.channels))
    }

    /// Stored depths of a lossless format, ascending (empty for lossy formats).
    pub fn depths(&self) -> Vec<u16> {
        sorted_unique(self.types.iter().map(|t| t.bits).filter(|&b| b > 0))
    }

    /// Bitrates (kbps) offered at `rate` with `channels`, ascending (empty for
    /// lossless formats and for configurations the encoder does not take).
    pub fn bitrates(&self, rate: u32, channels: u16) -> Vec<u32> {
        sorted_unique(
            self.types
                .iter()
                .filter(|t| t.rate == rate && t.channels == channels && t.kbps > 0)
                .map(|t| t.kbps),
        )
    }

    /// Whether [`MfEncoder`] takes `bits`-bit PCM at `rate` with `channels` (for a
    /// lossless format `bits` is also the stored depth).
    pub fn accepts(&self, rate: u32, channels: u16, bits: u16) -> bool {
        self.input_bits.contains(&bits)
            && self.types.iter().any(|t| {
                t.rate == rate && t.channels == channels && (t.bits == 0 || t.bits == bits)
            })
    }
}

/// What the system encoder of `format` takes on this machine: `None` when this
/// Windows has none (for HE-AAC: when the AAC encoder offers no HE-AAC configuration).
/// Queried once per process (the first call per format takes a few milliseconds);
/// callable from any thread.
pub fn encoder_caps(format: EncodeFormat) -> Option<&'static EncoderCaps> {
    static CAPS: [OnceLock<Option<EncoderCaps>>; 6] = [const { OnceLock::new() }; 6];
    let index = EncodeFormat::ALL.iter().position(|&f| f == format)?;
    CAPS[index].get_or_init(|| query_caps(format)).as_ref()
}

/// Whether this Windows can encode `format` ([`encoder_caps`] is `Some`).
pub fn encoder_available(format: EncodeFormat) -> bool {
    encoder_caps(format).is_some()
}

/// The first registered encoder MFT that outputs `subtype`.
fn encoder_mft(subtype: &GUID) -> Option<IMFTransform> {
    let info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Audio,
        guidSubtype: *subtype,
    };
    let flags = MFT_ENUM_FLAG(
        MFT_ENUM_FLAG_SYNCMFT.0 | MFT_ENUM_FLAG_LOCALMFT.0 | MFT_ENUM_FLAG_SORTANDFILTER.0,
    );
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: MFTEnumEx allocates `count` activation objects in a CoTaskMem array; every
    // element is taken (released when dropped) and the array freed exactly once.
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_AUDIO_ENCODER,
            flags,
            None,
            Some(&info),
            &mut list,
            &mut count,
        )
        .ok()?;
        if list.is_null() {
            return None;
        }
        let activates: Vec<IMFActivate> = (0..count as usize)
            .filter_map(|i| (*list.add(i)).take())
            .collect();
        CoTaskMemFree(Some(list as *const _));
        activates
            .iter()
            .find_map(|a| a.ActivateObject::<IMFTransform>().ok())
    }
}

/// Whether `mft` takes `input` PCM once its output type is `output`.
fn mft_takes(mft: &IMFTransform, output: &IMFMediaType, input: &EncodeParams) -> bool {
    let Ok(pcm) = pcm_input_type(input) else {
        return false;
    };
    let test_only = MFT_SET_TYPE_TEST_ONLY.0 as u32;
    // SAFETY: type negotiation on a live transform with media types we own.
    unsafe {
        mft.SetOutputType(0, output, 0).is_ok() && mft.SetInputType(0, &pcm, test_only).is_ok()
    }
}

/// Output types built from the documented attributes that `mft` accepts, for an
/// encoder that offers none (older Windows).
fn probe_built_types(mft: &IMFTransform, format: EncodeFormat) -> Vec<IMFMediaType> {
    let (_, subtype) = format.container_and_subtype();
    let mut grid = Vec::new();
    if format.is_lossless() {
        for rate in [44_100, 48_000, 88_200, 96_000, 176_400, 192_000] {
            for channels in 1..=8 {
                for bits in [8, 16, 24, 32] {
                    grid.push((rate, channels, bits, 0));
                }
            }
        }
    } else {
        let kbps: &[u32] = match format {
            EncodeFormat::HeAac => &[24, 32, 48, 64, 96],
            EncodeFormat::Mp3 => &[64, 96, 128, 160, 192, 224, 256, 320],
            _ => &[64, 96, 128, 160, 192, 256, 320],
        };
        for rate in [32_000, 44_100, 48_000] {
            for channels in [1, 2, 6] {
                for &k in kbps {
                    grid.push((rate, channels, 16, k));
                }
            }
        }
    }
    grid.into_iter()
        .filter_map(|(rate, channels, bits, kbps)| {
            let p = EncodeParams {
                format,
                rate,
                channels,
                bits,
                kbps,
            };
            let t = built_type(&p, &subtype).ok()?;
            mft_takes(mft, &t, &p).then_some(t)
        })
        .collect()
}

fn output_type(t: &IMFMediaType, lossless: bool) -> Option<OutputType> {
    let rate = get_u32(t, &MF_MT_AUDIO_SAMPLES_PER_SECOND)?;
    let channels = u16::try_from(get_u32(t, &MF_MT_AUDIO_NUM_CHANNELS)?).ok()?;
    let (bits, kbps) = if lossless {
        (
            u16::try_from(get_u32(t, &MF_MT_AUDIO_BITS_PER_SAMPLE)?).ok()?,
            0,
        )
    } else {
        (0, u32::try_from((avg_bytes(t) * 8 + 500) / 1000).ok()?)
    };
    (rate > 0 && channels > 0).then_some(OutputType {
        rate,
        channels,
        bits,
        kbps,
    })
}

fn query_caps(format: EncodeFormat) -> Option<EncoderCaps> {
    let _com = ComGuard::mta();
    let _platform = Platform::start().ok()?;
    let (_, subtype) = format.container_and_subtype();
    let mft = encoder_mft(&subtype)?;
    let lossless = format.is_lossless();
    let mut offered: Vec<IMFMediaType> = offered_types(&subtype)
        .into_iter()
        .filter(|t| usable(t, format))
        .collect();
    if offered.is_empty() {
        offered = probe_built_types(&mft, format);
    }
    let types = sorted_unique(offered.iter().filter_map(|t| output_type(t, lossless)));
    let first = offered.first()?;
    let input_bits = if lossless {
        sorted_unique(types.iter().map(|t| t.bits))
    } else {
        let probe = |bits: u16| {
            let p = EncodeParams {
                format,
                rate: get_u32(first, &MF_MT_AUDIO_SAMPLES_PER_SECOND).unwrap_or(0),
                channels: get_u32(first, &MF_MT_AUDIO_NUM_CHANNELS)
                    .and_then(|c| u16::try_from(c).ok())
                    .unwrap_or(0),
                bits,
                kbps: 0,
            };
            mft_takes(&mft, first, &p)
        };
        let bits: Vec<u16> = [16, 24].into_iter().filter(|&b| probe(b)).collect();
        if bits.is_empty() {
            vec![16]
        } else {
            bits
        }
    };
    (!types.is_empty()).then_some(EncoderCaps {
        format,
        input_bits,
        types,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_conversion() {
        let mut out = Vec::new();
        assert_eq!(
            convert(&[0, 0x80, 0xFF, 0x7F], SampleKind::I16, &mut out),
            2
        );
        assert_eq!(out, vec![-1.0, 32_767.0 / 32_768.0]);
        out.clear();
        convert(
            &[0, 0, 0x80, 0xFF, 0xFF, 0xFF, 1],
            SampleKind::I24,
            &mut out,
        );
        assert_eq!(out, vec![-1.0, -1.0 / 8_388_608.0]);
        out.clear();
        convert(&0.25f32.to_le_bytes(), SampleKind::F32, &mut out);
        convert(&[128, 0], SampleKind::U8, &mut out);
        assert_eq!(out, vec![0.25, 0.0, -1.0]);
        out.clear();
        convert(&i32::MIN.to_le_bytes(), SampleKind::I32, &mut out);
        assert_eq!(out, vec![-1.0]);
    }

    #[test]
    fn subtypes_map_to_codecs() {
        assert_eq!(codec_of(&MFAudioFormat_AAC), MfCodec::Aac);
        assert_eq!(codec_of(&MFAudioFormat_WMAudioV8), MfCodec::Wma);
        assert_eq!(
            codec_of(&MFAudioFormat_WMAudio_Lossless),
            MfCodec::WmaLossless
        );
        assert_eq!(codec_of(&MP4_ALAC), MfCodec::Alac);
        assert_eq!(codec_of(&GUID::zeroed()), MfCodec::Other);
        assert_eq!(frames_to_hns(44_100, 44_100), 10_000_000);
        assert_eq!(frames_to_hns(1, 0), 10_000_000);
    }

    #[test]
    fn missing_files_and_bad_input_fail() {
        let missing = std::env::temp_dir().join("lorem-mf-missing-file.m4a");
        assert!(SourceReader::open(&missing).is_err());
        let p = EncodeParams {
            format: EncodeFormat::Flac,
            rate: 44_100,
            channels: 2,
            bits: 12,
            kbps: 0,
        };
        assert!(encode(&missing, &p, &[]).is_err());
        assert!(!missing.exists());
        let p = EncodeParams { bits: 20, ..p };
        assert!(MfEncoder::create(&missing, &p).is_err());
        assert!(!missing.exists());
    }

    #[test]
    fn aac_profile_levels_fall_into_families() {
        for lc in [
            None,
            Some(0x00),
            Some(0x29),
            Some(0x2B),
            Some(0x50),
            Some(0xFE),
        ] {
            assert_eq!(aac_family(lc), AacFamily::Lc, "{lc:?}");
        }
        for he in [0x2C, 0x2F, 0x52, 0x53] {
            assert_eq!(aac_family(Some(he)), AacFamily::He, "{he:#x}");
        }
        for v2 in [0x30, 0x33, 0x54, 0x55] {
            assert_eq!(aac_family(Some(v2)), AacFamily::HeV2, "{v2:#x}");
        }
        assert_eq!(aac_family(Some(0x60)), AacFamily::Other);
    }

    #[test]
    fn formats_describe_themselves() {
        let names: Vec<&str> = EncodeFormat::ALL.iter().map(|f| f.name()).collect();
        assert_eq!(names, ["AAC", "HE-AAC", "MP3", "WMA", "FLAC", "ALAC"]);
        let lossless: Vec<bool> = EncodeFormat::ALL.iter().map(|f| f.is_lossless()).collect();
        assert_eq!(lossless, [false, false, false, false, true, true]);
        assert_eq!(EncodeFormat::Alac.extension(), "m4a");
        assert_eq!(EncodeFormat::Wma.extension(), "wma");
    }
}

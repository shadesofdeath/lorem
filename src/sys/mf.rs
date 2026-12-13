//! Media Foundation (README §9): the Source Reader decodes whatever Windows can play to
//! interleaved `f32` (HE-AAC, and everything Symphonia cannot probe or decode), and the
//! Sink Writer encodes PCM with the system encoders (AAC, MP3, FLAC, ALAC, WMA) for the
//! test fixtures (`cargo xtask gen-fixtures`).
//!
//! Threading: Media Foundation objects are free-threaded, so a reader opened on one
//! thread (prefetch) may be used on another (decode). Every entry point joins the
//! multithreaded apartment for its duration ([`ComGuard`] is reference counted, so a
//! thread that is already in the MTA pays nothing extra) and the platform itself is
//! held by an `MFStartup` / `MFShutdown` guard per reader or encode job.

use super::com::ComGuard;
use super::{wide_os, SysError, SysResult};
use std::path::Path;
use windows::core::{Interface, GUID, PCWSTR, PROPVARIANT};
use windows::Win32::Media::MediaFoundation::*;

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

/// What [`encode`] produces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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

    fn lossless(self) -> bool {
        matches!(self, EncodeFormat::Flac | EncodeFormat::Alac)
    }
}

/// Parameters of an [`encode`] job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodeParams {
    pub format: EncodeFormat,
    pub rate: u32,
    pub channels: u16,
    /// Bits of the input PCM (16 or 24); also the depth of lossless output.
    pub bits: u16,
    /// Target bitrate of lossy formats.
    pub kbps: u32,
}

/// HE-AAC v1 profile levels of `MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION`.
const HE_AAC_LEVELS: std::ops::RangeInclusive<u32> = 0x2C..=0x2F;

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

/// The offered type that matches rate, channels (and depth / profile) with the bitrate
/// closest to the request.
fn pick_offered(types: &[IMFMediaType], p: &EncodeParams) -> Option<IMFMediaType> {
    let want = u64::from(p.kbps) * 125;
    types
        .iter()
        .filter(|t| {
            let a: &IMFAttributes = t;
            let profile = get_u32(a, &MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION);
            get_u32(a, &MF_MT_AUDIO_SAMPLES_PER_SECOND) == Some(p.rate)
                && get_u32(a, &MF_MT_AUDIO_NUM_CHANNELS) == Some(u32::from(p.channels))
                && (!p.format.lossless()
                    || get_u32(a, &MF_MT_AUDIO_BITS_PER_SAMPLE)
                        .is_none_or(|b| b == u32::from(p.bits)))
                && match p.format {
                    EncodeFormat::HeAac => profile.is_some_and(|l| HE_AAC_LEVELS.contains(&l)),
                    EncodeFormat::Aac => profile.is_none_or(|l| !HE_AAC_LEVELS.contains(&l)),
                    _ => true,
                }
        })
        .min_by_key(|t| {
            let a: &IMFAttributes = t;
            u64::from(get_u32(a, &MF_MT_AUDIO_AVG_BYTES_PER_SECOND).unwrap_or(0)).abs_diff(want)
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

/// Uncompressed input type: little-endian integer PCM.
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

fn write_all(path: &Path, p: &EncodeParams, pcm: &[u8]) -> SysResult<()> {
    let (container, subtype) = p.format.container_and_subtype();
    let url = wide_os(path.as_os_str());
    // SAFETY: standard Sink Writer sequence on objects created here; `url` is
    // NUL-terminated and outlives the call that uses it.
    let (writer, stream) = unsafe {
        let mut attrs: Option<IMFAttributes> = None;
        MFCreateAttributes(&mut attrs, 2)?;
        let attrs = attrs.ok_or_else(|| SysError::msg("no attributes"))?;
        attrs.SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &container)?;
        attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
        let writer = MFCreateSinkWriterFromURL(PCWSTR(url.as_ptr()), None, &attrs)?;
        let offered = pick_offered(&offered_types(&subtype), p);
        let stream = match offered.map(|t| writer.AddStream(&t)) {
            Some(Ok(s)) => s,
            _ => writer.AddStream(&built_type(p, &subtype)?)?,
        };
        writer.SetInputMediaType(stream, &pcm_input_type(p)?, None)?;
        writer.BeginWriting()?;
        (writer, stream)
    };
    let frame_bytes = usize::from(p.channels) * usize::from(p.bits / 8);
    let chunk_frames = (p.rate as usize / 10).max(1);
    let mut done = 0u64;
    for chunk in pcm.chunks(chunk_frames * frame_bytes) {
        let frames = (chunk.len() / frame_bytes) as u64;
        let len = u32::try_from(chunk.len()).map_err(|_| SysError::msg("chunk too large"))?;
        // SAFETY: the buffer holds `len` bytes; it is written only while locked.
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
            let start = frames_to_hns(done, p.rate);
            let end = frames_to_hns(done + frames, p.rate);
            sample.SetSampleTime(start)?;
            sample.SetSampleDuration(end - start)?;
            writer.WriteSample(stream, &sample)?;
        }
        done += frames;
    }
    // SAFETY: completes the file; the writer is released afterwards.
    unsafe { writer.Finalize()? };
    Ok(())
}

/// Encodes interleaved little-endian integer PCM (`params.bits` 16 or 24) with the
/// system encoder for `params.format` into `path`. A failed job leaves no file behind.
/// Errors carry the system message, e.g. when this Windows has no such encoder.
pub fn encode(path: &Path, params: &EncodeParams, pcm: &[u8]) -> SysResult<()> {
    if !matches!(params.bits, 16 | 24) || params.channels == 0 || params.rate == 0 {
        return Err(SysError::msg("unsupported PCM input"));
    }
    let _com = ComGuard::mta();
    let _platform = Platform::start()?;
    let result = write_all(path, params, pcm);
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result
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
    }
}

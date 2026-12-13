//! WASAPI render streams (README §8.1) and MMCSS registration for the audio thread.
//!
//! * [`SharedStream`] — shared mode, event driven, always the device's mix format.
//!   Rendering goes through [`SharedStream::write`], which hands the caller an
//!   interleaved `f32` slice: the device buffer itself when the mix format is 32-bit
//!   float (the normal case), or a scratch buffer allocated at open time that is
//!   converted to integer PCM afterwards.
//! * [`ExclusiveStream`] — exclusive mode, event driven, in a format negotiated from the
//!   source ([`negotiate`]: the file's own format first, README §8.1). The caller writes
//!   raw little-endian device bytes, one whole device period per device event (WASAPI's
//!   two-buffer "ping-pong" scheme).
//!
//! Devices are chosen by endpoint id ([`super::mmdevice`]); `None` is the default
//! console render device. Nothing here allocates after a stream is opened.

use windows::core::{w, GUID, HRESULT};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Media::Audio::{
    IAudioClient, IAudioClock, IAudioRenderClient, IMMDevice, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_E_BUFFER_ERROR, AUDCLNT_E_BUFFER_SIZE_ERROR, AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED,
    AUDCLNT_E_BUFFER_TOO_LARGE, AUDCLNT_E_CPUUSAGE_EXCEEDED, AUDCLNT_E_DEVICE_INVALIDATED,
    AUDCLNT_E_DEVICE_IN_USE, AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED, AUDCLNT_E_INVALID_DEVICE_PERIOD,
    AUDCLNT_E_SERVICE_NOT_RUNNING, AUDCLNT_E_UNSUPPORTED_FORMAT, AUDCLNT_SHAREMODE_EXCLUSIVE,
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_NOPERSIST,
    WAVEFORMATEX, WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0,
};
use windows::Win32::System::Com::{CoTaskMemFree, CLSCTX_ALL};
use windows::Win32::System::Threading::{
    AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW,
};

use super::mmdevice::{self, E_NOTFOUND};
use super::sync::{wait_any, Event};
use super::{SysError, SysResult};
use crate::audio::dsp::channels::default_mask;
use crate::audio::dsp::convert::SampleFormat;

const WAVE_FORMAT_PCM: u16 = 1;
const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
const SUBTYPE_PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
/// `cbSize` of a `WAVEFORMATEXTENSIBLE` (22 bytes after the `WAVEFORMATEX` part).
const EXTENSIBLE_EXTRA: u16 =
    (std::mem::size_of::<WAVEFORMATEXTENSIBLE>() - std::mem::size_of::<WAVEFORMATEX>()) as u16;
/// 100-ns units (`REFERENCE_TIME`) per second.
const HNS_PER_SEC: f64 = 10_000_000.0;

/// The device's shared-mode format.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct MixFormat {
    pub rate: u32,
    pub channels: u16,
    /// Speaker positions (`SPEAKER_*` bits); 0 when the device does not say.
    pub mask: u32,
    pub float: bool,
    /// Container bits per sample (16, 24 or 32).
    pub bits: u16,
    pub valid_bits: u16,
}

impl MixFormat {
    /// The sample layout of this format.
    pub fn sample_format(&self) -> SampleFormat {
        match (self.float, self.bits, self.valid_bits) {
            (true, _, _) => SampleFormat::F32,
            (false, 16, _) => SampleFormat::I16,
            (false, 24, _) => SampleFormat::I24Packed,
            (false, _, v) if v <= 24 => SampleFormat::I24In32,
            _ => SampleFormat::I32,
        }
    }
}

/// True for errors that mean the device went away (unplugged, disabled, format change)
/// or does not exist (no default device, unknown endpoint id).
pub fn is_device_lost(e: &SysError) -> bool {
    e.code == AUDCLNT_E_DEVICE_INVALIDATED.0 || e.code == E_NOTFOUND.0
}

/// An initialised (not started) shared-mode stream.
pub struct SharedStream {
    client: IAudioClient,
    render: IAudioRenderClient,
    event: Event,
    frames: u32,
    fmt: MixFormat,
    scratch: Vec<f32>,
}

// SAFETY: WASAPI client interfaces are free-threaded (MTA); the stream is created and
// used on the audio thread but may be moved there after creation.
unsafe impl Send for SharedStream {}

fn parse_format(p: *const WAVEFORMATEX) -> SysResult<MixFormat> {
    if p.is_null() {
        return Err(SysError::msg("no mix format"));
    }
    // SAFETY: GetMixFormat returned a valid WAVEFORMATEX (possibly EXTENSIBLE); the
    // structs are packed, so they are read unaligned.
    let wf: WAVEFORMATEX = unsafe { std::ptr::read_unaligned(p) };
    let tag = wf.wFormatTag;
    let mut fmt = MixFormat {
        rate: wf.nSamplesPerSec,
        channels: wf.nChannels,
        mask: 0,
        float: tag == WAVE_FORMAT_IEEE_FLOAT,
        bits: wf.wBitsPerSample,
        valid_bits: wf.wBitsPerSample,
    };
    if tag == WAVE_FORMAT_EXTENSIBLE && wf.cbSize >= 22 {
        // SAFETY: cbSize says the extensible part is present.
        let ext: WAVEFORMATEXTENSIBLE =
            unsafe { std::ptr::read_unaligned(p as *const WAVEFORMATEXTENSIBLE) };
        let sub = ext.SubFormat;
        fmt.mask = ext.dwChannelMask;
        // SAFETY: reading a u16 union member of a Copy struct.
        let valid = unsafe { ext.Samples.wValidBitsPerSample };
        if valid != 0 {
            fmt.valid_bits = valid;
        }
        fmt.float = sub == SUBTYPE_IEEE_FLOAT;
        if !fmt.float && sub != SUBTYPE_PCM {
            return Err(SysError::msg("unsupported mix format"));
        }
    } else if tag != WAVE_FORMAT_PCM && tag != WAVE_FORMAT_IEEE_FLOAT {
        return Err(SysError::msg("unsupported mix format"));
    }
    if fmt.channels == 0 || fmt.rate == 0 || !matches!(fmt.bits, 16 | 24 | 32) {
        return Err(SysError::msg("unsupported mix format"));
    }
    if fmt.float && fmt.bits != 32 {
        return Err(SysError::msg("unsupported mix format"));
    }
    Ok(fmt)
}

fn activate(device: &IMMDevice) -> SysResult<IAudioClient> {
    // SAFETY: activation of a fresh, uninitialised client owned by the smart pointer.
    Ok(unsafe { device.Activate(CLSCTX_ALL, None)? })
}

/// The device's shared-mode mix format.
fn mix_format(client: &IAudioClient) -> SysResult<MixFormat> {
    // SAFETY: the block returned by GetMixFormat is parsed, then freed exactly once.
    unsafe {
        let p = client.GetMixFormat()?;
        let fmt = parse_format(p);
        CoTaskMemFree(Some(p as *const core::ffi::c_void));
        fmt
    }
}

impl SharedStream {
    /// Opens the default console render endpoint (see [`SharedStream::open`]).
    pub fn open_default(buffer_ms: u32) -> SysResult<SharedStream> {
        SharedStream::open(None, buffer_ms)
    }

    /// Opens render endpoint `device_id` (`None` = the default console device) in
    /// shared, event-driven mode with a buffer of about `buffer_ms` (50–500).
    pub fn open(device_id: Option<&str>, buffer_ms: u32) -> SysResult<SharedStream> {
        let device = mmdevice::open_device(device_id)?;
        let client = activate(&device)?;
        // SAFETY: standard WASAPI initialisation sequence; every returned interface is
        // owned by a smart pointer, the mix format block is freed with CoTaskMemFree.
        unsafe {
            let pwfx = client.GetMixFormat()?;
            let fmt = parse_format(pwfx);
            let hns = i64::from(buffer_ms.clamp(50, 500)) * 10_000;
            let init = match &fmt {
                Ok(_) => client.Initialize(
                    AUDCLNT_SHAREMODE_SHARED,
                    AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_NOPERSIST,
                    hns,
                    0,
                    pwfx,
                    None,
                ),
                Err(_) => Ok(()),
            };
            CoTaskMemFree(Some(pwfx as *const core::ffi::c_void));
            let fmt = fmt?;
            init?;
            let event = Event::new()?;
            client.SetEventHandle(event.handle())?;
            let frames = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            // Used for integer formats (and a misaligned float buffer, which WASAPI
            // never hands out in practice).
            let scratch = vec![0.0; frames as usize * fmt.channels as usize];
            Ok(SharedStream {
                client,
                render,
                event,
                frames,
                fmt,
                scratch,
            })
        }
    }

    pub fn format(&self) -> MixFormat {
        self.fmt
    }

    /// Device buffer size in frames.
    pub fn buffer_frames(&self) -> u32 {
        self.frames
    }

    /// Signalled by the device each period while the stream runs.
    pub fn event(&self) -> &Event {
        &self.event
    }

    /// Frames queued in the device buffer that have not been played yet.
    pub fn padding(&self) -> SysResult<u32> {
        // SAFETY: initialised client.
        Ok(unsafe { self.client.GetCurrentPadding()? })
    }

    /// Lets `fill` write `frames` interleaved frames into the device buffer.
    pub fn write(&mut self, frames: u32, fill: &mut dyn FnMut(&mut [f32])) -> SysResult<()> {
        if frames == 0 {
            return Ok(());
        }
        let frames = frames.min(self.frames);
        let ch = self.fmt.channels as usize;
        let n = frames as usize * ch;
        // SAFETY: GetBuffer returns a writable block of `frames * block_align` bytes that
        // stays valid until ReleaseBuffer; nothing else aliases it meanwhile.
        unsafe {
            let p = self.render.GetBuffer(frames)?;
            if p.is_null() {
                return Err(SysError::msg("no device buffer"));
            }
            if self.fmt.float && (p as usize).is_multiple_of(std::mem::align_of::<f32>()) {
                let out = std::slice::from_raw_parts_mut(p as *mut f32, n);
                fill(out);
            } else {
                let m = n.min(self.scratch.len());
                let tmp = &mut self.scratch[..m];
                fill(tmp);
                let bytes = (self.fmt.bits / 8) as usize;
                let out = std::slice::from_raw_parts_mut(p, n * bytes);
                encode(tmp, out, self.fmt);
            }
            self.render.ReleaseBuffer(frames, 0)?;
        }
        Ok(())
    }

    /// Queues `frames` frames of silence (the device treats the block as silent).
    pub fn write_silence(&mut self, frames: u32) -> SysResult<()> {
        let frames = frames.min(self.frames);
        if frames == 0 {
            return Ok(());
        }
        // SAFETY: as in `write`; the SILENT flag means the contents are ignored.
        unsafe {
            self.render.GetBuffer(frames)?;
            self.render
                .ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)?;
        }
        Ok(())
    }

    pub fn start(&self) -> SysResult<()> {
        // SAFETY: initialised client.
        unsafe { self.client.Start()? };
        Ok(())
    }

    pub fn stop(&self) -> SysResult<()> {
        // SAFETY: initialised client.
        unsafe { self.client.Stop()? };
        Ok(())
    }

    /// Drops everything queued in the device buffer (stream must be stopped).
    pub fn reset(&self) -> SysResult<()> {
        // SAFETY: initialised client.
        unsafe { self.client.Reset()? };
        Ok(())
    }
}

/// Float → little-endian device samples (integer mix formats are rare in shared mode).
fn encode(src: &[f32], out: &mut [u8], fmt: MixFormat) {
    if fmt.float {
        for (s, o) in src.iter().zip(out.chunks_exact_mut(4)) {
            o.copy_from_slice(&s.to_le_bytes());
        }
        return;
    }
    match fmt.bits {
        16 => {
            for (s, o) in src.iter().zip(out.chunks_exact_mut(2)) {
                let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                o.copy_from_slice(&v.to_le_bytes());
            }
        }
        24 => {
            for (s, o) in src.iter().zip(out.chunks_exact_mut(3)) {
                let v = (f64::from(s.clamp(-1.0, 1.0)) * 8_388_607.0).round() as i32;
                o.copy_from_slice(&v.to_le_bytes()[..3]);
            }
        }
        _ => {
            for (s, o) in src.iter().zip(out.chunks_exact_mut(4)) {
                let v = (f64::from(s.clamp(-1.0, 1.0)) * 2_147_483_647.0).round() as i32;
                o.copy_from_slice(&v.to_le_bytes());
            }
        }
    }
}

// ---- exclusive mode: format negotiation ------------------------------------------

/// The source format an exclusive stream should match (from the decoder's spec).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct StreamHint {
    pub rate: u32,
    pub channels: u16,
    /// Speaker positions (`SPEAKER_*` bits); 0 = the standard layout for the count.
    pub mask: u32,
    /// Bits per sample of the source; 0 = floating point / lossy / unknown.
    pub bits: u32,
}

/// One exclusive-mode format to try with `IsFormatSupported`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub rate: u32,
    pub channels: u16,
    pub mask: u32,
    pub format: SampleFormat,
}

/// Standard rates tried after the source's own rate.
pub const STANDARD_RATES: [u32; 13] = [
    8000, 11025, 16000, 22050, 32000, 44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000,
];

/// Sample formats in preference order for a source of `bits` (0 = floating point,
/// counted as 32): first the integer formats that hold every source bit — the source's
/// own width first, then the wider ones from 32 bits down —, then 32-bit float, then
/// the narrower integer formats from the widest down (these need dither).
///
/// | source bits | order |
/// |---|---|
/// | 1–16 | I16, I32, I24In32, I24Packed, F32 |
/// | 17–24 | I24In32, I24Packed, I32, F32, I16 |
/// | 25–32, 0 | I32, F32, I24In32, I24Packed, I16 |
pub fn format_order(bits: u32) -> [SampleFormat; 5] {
    use SampleFormat::{I24In32, I24Packed, F32, I16, I32};
    match bits {
        1..=16 => [I16, I32, I24In32, I24Packed, F32],
        17..=24 => [I24In32, I24Packed, I32, F32, I16],
        _ => [I32, F32, I24In32, I24Packed, I16],
    }
}

/// Rates in preference order for a `rate` source: the source rate, then the
/// [`STANDARD_RATES`] above it from the nearest up (no bandwidth is lost), then the ones
/// below it from the nearest down.
pub fn rate_order(rate: u32) -> Vec<u32> {
    let mut out = Vec::with_capacity(STANDARD_RATES.len() + 1);
    if rate > 0 {
        out.push(rate);
    }
    out.extend(STANDARD_RATES.iter().copied().filter(|&r| r > rate));
    out.extend(STANDARD_RATES.iter().rev().copied().filter(|&r| r < rate));
    out
}

/// Every candidate for `hint` in preference order: the rates of [`rate_order`] and,
/// for each rate, the formats of [`format_order`] (so the source rate is exhausted
/// before another rate is tried). A mask that does not match the channel count is
/// replaced by the standard layout.
pub fn candidates(hint: &StreamHint) -> Vec<Candidate> {
    let channels = hint.channels.max(1);
    let mask = if hint.mask.count_ones() == u32::from(channels) {
        hint.mask
    } else {
        default_mask(usize::from(channels))
    };
    let formats = format_order(hint.bits);
    rate_order(hint.rate)
        .into_iter()
        .flat_map(|rate| {
            formats.iter().map(move |&format| Candidate {
                rate,
                channels,
                mask,
                format,
            })
        })
        .collect()
}

/// The first of [`candidates`]`(hint)` that `supports` accepts (README §8.1: the file's
/// own format through `IsFormatSupported` — integer that holds the source, then float
/// —, otherwise the nearest rate / bit depth). `None` when nothing is accepted.
pub fn negotiate(hint: StreamHint, supports: impl Fn(&Candidate) -> bool) -> Option<Candidate> {
    candidates(&hint).into_iter().find(|c| supports(c))
}

/// The `WAVEFORMATEXTENSIBLE` for `c`: `wBitsPerSample` is the container (16, 24 for
/// packed 24-bit, 32 for 24-in-32, 32-bit integer and float), `wValidBitsPerSample` the
/// significant bits (24 for both 24-bit layouts), plus the channel mask and the PCM or
/// IEEE-float subformat.
pub fn wave_format(c: &Candidate) -> WAVEFORMATEXTENSIBLE {
    let bytes = c.format.bytes_per_sample() as u16;
    let block = c.channels.saturating_mul(bytes);
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_EXTENSIBLE,
            nChannels: c.channels,
            nSamplesPerSec: c.rate,
            nAvgBytesPerSec: c.rate.saturating_mul(u32::from(block)),
            nBlockAlign: block,
            wBitsPerSample: bytes * 8,
            cbSize: EXTENSIBLE_EXTRA,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 {
            wValidBitsPerSample: c.format.valid_bits() as u16,
        },
        dwChannelMask: c.mask,
        SubFormat: if c.format.is_float() {
            SUBTYPE_IEEE_FLOAT
        } else {
            SUBTYPE_PCM
        },
    }
}

/// The hint to negotiate from: the source's, or the device mix format's layout and
/// rate (floating point) when there is none.
fn resolve_hint(hint: Option<StreamHint>, mix: Option<MixFormat>) -> StreamHint {
    hint.unwrap_or(match mix {
        Some(m) => StreamHint {
            rate: m.rate,
            channels: m.channels,
            mask: m.mask,
            bits: if m.float { 0 } else { u32::from(m.valid_bits) },
        },
        None => StreamHint {
            rate: 48000,
            channels: 2,
            mask: 0x3,
            bits: 0,
        },
    })
}

/// Channel layouts to negotiate: the source's, then the device's own layout (many
/// exclusive-mode devices only take their native channel count; the engine remaps).
fn layouts(hint: &StreamHint, mix: Option<MixFormat>) -> Vec<StreamHint> {
    let mut out = vec![*hint];
    if let Some(m) = mix.filter(|m| m.channels != hint.channels && m.channels > 0) {
        out.push(StreamHint {
            channels: m.channels,
            mask: m.mask,
            ..*hint
        });
    }
    out
}

/// Short reason for a failed exclusive-mode open, shown as
/// `Exclusive mode unavailable: <reason>`.
pub fn exclusive_reason(e: &SysError) -> &'static str {
    const REASONS: [(HRESULT, &str); 10] = [
        (AUDCLNT_E_DEVICE_IN_USE, "device in use"),
        (
            AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED,
            "not allowed for this device",
        ),
        (AUDCLNT_E_UNSUPPORTED_FORMAT, "no supported format"),
        (AUDCLNT_E_BUFFER_SIZE_ERROR, "buffer size not supported"),
        (AUDCLNT_E_INVALID_DEVICE_PERIOD, "buffer size not supported"),
        (
            AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED,
            "buffer size not supported",
        ),
        (AUDCLNT_E_CPUUSAGE_EXCEEDED, "CPU usage too high"),
        (AUDCLNT_E_SERVICE_NOT_RUNNING, "audio service not running"),
        (AUDCLNT_E_DEVICE_INVALIDATED, "device not available"),
        (E_NOTFOUND, "device not found"),
    ];
    REASONS
        .iter()
        .find(|(hr, _)| hr.0 == e.code)
        .map_or("device error", |(_, reason)| reason)
}

/// `IsFormatSupported` errors that end the negotiation: exclusive mode cannot be used
/// on this device at all right now.
const HARD_ERRORS: [HRESULT; 5] = [
    AUDCLNT_E_DEVICE_IN_USE,
    AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED,
    AUDCLNT_E_DEVICE_INVALIDATED,
    AUDCLNT_E_SERVICE_NOT_RUNNING,
    E_NOTFOUND,
];

fn is_supported(client: &IAudioClient, c: &Candidate) -> SysResult<bool> {
    let wfx = wave_format(c);
    // SAFETY: `wfx` is a complete WAVEFORMATEXTENSIBLE (cbSize 22) that outlives the
    // call; exclusive mode takes no closest-match pointer. Nothing is opened.
    let hr = unsafe {
        client.IsFormatSupported(
            AUDCLNT_SHAREMODE_EXCLUSIVE,
            std::ptr::addr_of!(wfx).cast::<WAVEFORMATEX>(),
            None,
        )
    };
    if hr.0 == 0 {
        return Ok(true);
    }
    if HARD_ERRORS.contains(&hr) {
        return Err(windows::core::Error::from(hr).into());
    }
    Ok(false)
}

/// Runs the exclusive-mode negotiation for `hint` on `device_id` with
/// `IsFormatSupported` only (no stream is opened or initialised, nothing is heard):
/// the format [`ExclusiveStream::open`] would use, or `None` when the device accepts
/// none of the candidates.
pub fn probe_exclusive(
    device_id: Option<&str>,
    hint: Option<StreamHint>,
) -> SysResult<Option<Candidate>> {
    let device = mmdevice::open_device(device_id)?;
    let client = activate(&device)?;
    let mix = mix_format(&client).ok();
    let hint = resolve_hint(hint, mix);
    for cand in layouts(&hint, mix).iter().flat_map(candidates) {
        if is_supported(&client, &cand)? {
            return Ok(Some(cand));
        }
    }
    Ok(None)
}

/// `REFERENCE_TIME` (100 ns units) of `frames` at `rate`, rounded: the period to
/// request again after `AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED`.
fn aligned_period(frames: u32, rate: u32) -> i64 {
    (HNS_PER_SEC * f64::from(frames) / f64::from(rate.max(1)) + 0.5) as i64
}

/// Device clock position (in `freq` units per second) → frames at `rate`.
fn clock_frames(pos: u64, freq: u64, rate: u32) -> u64 {
    if freq == 0 {
        return 0;
    }
    (u128::from(pos) * u128::from(rate) / u128::from(freq)) as u64
}

// ---- exclusive mode: stream ------------------------------------------------------

/// An initialised (not started) exclusive-mode, event-driven stream.
///
/// WASAPI allocates two buffers of one period each and plays them alternately; every
/// device event asks for the next whole period. Protocol: fill one period before
/// [`start`](Self::start) (a new stream starts with a period due); afterwards
/// [`wait`](Self::wait) marks a period as due when the device event fires, and
/// [`write`](Self::write) fills exactly one period while one is due and does nothing
/// otherwise. [`queued`](Self::queued) is measured with the device clock.
pub struct ExclusiveStream {
    client: IAudioClient,
    render: IAudioRenderClient,
    clock: IAudioClock,
    /// Device clock units per second.
    freq: u64,
    event: Event,
    /// Frames per period (one of the two buffers).
    period: u32,
    fmt: Candidate,
    /// Frames handed to the device since the last reset (frames the device played
    /// during an underrun included).
    written: u64,
    /// A period may be written now.
    due: bool,
}

// SAFETY: WASAPI client interfaces are free-threaded (MTA); the stream is created and
// used on the audio thread but may be moved there after creation.
unsafe impl Send for ExclusiveStream {}

impl ExclusiveStream {
    /// Opens render endpoint `device_id` (`None` = default console device) in
    /// exclusive, event-driven mode in the first format of [`candidates`] the device
    /// accepts: the source layout first, then the device's own channel layout. `hint`
    /// `None` negotiates from the device mix format. The two buffers hold about
    /// `buffer_ms` (50–500) together, so each period is half of it. Fails without
    /// side effects if exclusive mode is unavailable ([`exclusive_reason`]).
    pub fn open(
        device_id: Option<&str>,
        hint: Option<StreamHint>,
        buffer_ms: u32,
    ) -> SysResult<ExclusiveStream> {
        let device = mmdevice::open_device(device_id)?;
        let probe = activate(&device)?;
        let mix = mix_format(&probe).ok();
        let hint = resolve_hint(hint, mix);
        let cands = layouts(&hint, mix)
            .iter()
            .flat_map(candidates)
            .collect::<Vec<_>>();
        open_first(&device, &probe, &cands, buffer_ms)
    }

    /// Opens render endpoint `device_id` (`None` = default console device) in
    /// exclusive, event-driven mode in the first of `cands` the device accepts and in no
    /// other format: nothing is negotiated (DoP needs its exact rate and an integer
    /// format). Buffers and errors as [`ExclusiveStream::open`].
    pub fn open_exact(
        device_id: Option<&str>,
        cands: &[Candidate],
        buffer_ms: u32,
    ) -> SysResult<ExclusiveStream> {
        let device = mmdevice::open_device(device_id)?;
        let probe = activate(&device)?;
        open_first(&device, &probe, cands, buffer_ms)
    }

    /// The negotiated device format.
    pub fn format(&self) -> Candidate {
        self.fmt
    }

    /// Frames per period (one of the two device buffers); every write is this long.
    pub fn period_frames(&self) -> u32 {
        self.period
    }

    /// Bytes per frame.
    pub fn block_align(&self) -> usize {
        usize::from(self.fmt.channels) * self.fmt.format.bytes_per_sample()
    }

    /// Signalled by the device whenever it wants the next period.
    pub fn event(&self) -> &Event {
        &self.event
    }

    /// True when a period may be written now.
    pub fn is_due(&self) -> bool {
        self.due
    }

    /// Sleeps until the device wants a period (which marks it due), `wake` is set or
    /// `timeout_ms` passes.
    pub fn wait(&mut self, wake: &Event, timeout_ms: u32) {
        if wait_any(&[&self.event, wake], timeout_ms) == Some(0) {
            self.due = true;
        }
    }

    /// Frames written but not played yet (device clock), at most two periods.
    pub fn queued(&self) -> SysResult<u32> {
        let played = self.played()?;
        let cap = 2 * u64::from(self.period);
        Ok(self.written.saturating_sub(played).min(cap) as u32)
    }

    fn played(&self) -> SysResult<u64> {
        let mut pos = 0u64;
        // SAFETY: valid clock; `pos` is a valid out pointer (no QPC time requested).
        unsafe { self.clock.GetPosition(&mut pos, None)? };
        Ok(clock_frames(pos, self.freq, self.fmt.rate))
    }

    /// Writes one whole period if one is due: `fill` gets the raw little-endian device
    /// buffer (`period_frames() * block_align()` bytes) and must fill all of it.
    /// Returns false (without calling `fill`) when no period is due.
    pub fn write(&mut self, fill: &mut dyn FnMut(&mut [u8])) -> SysResult<bool> {
        if !self.due {
            return Ok(false);
        }
        let frames = self.period;
        let len = frames as usize * self.block_align();
        // SAFETY: GetBuffer returns a writable block of `frames * block_align` bytes that
        // stays valid until ReleaseBuffer; nothing else aliases it meanwhile.
        unsafe {
            let p = match self.render.GetBuffer(frames) {
                Ok(p) => p,
                // The device has no free buffer yet: wait for its next event.
                Err(e)
                    if e.code() == AUDCLNT_E_BUFFER_TOO_LARGE
                        || e.code() == AUDCLNT_E_BUFFER_ERROR =>
                {
                    self.due = false;
                    return Ok(false);
                }
                Err(e) => return Err(e.into()),
            };
            if p.is_null() {
                let _ = self
                    .render
                    .ReleaseBuffer(frames, AUDCLNT_BUFFERFLAGS_SILENT.0 as u32);
                return Err(SysError::msg("no device buffer"));
            }
            fill(std::slice::from_raw_parts_mut(p, len));
            self.render.ReleaseBuffer(frames, 0)?;
        }
        self.due = false;
        // Frames the device played without new data (an underrun) count as written,
        // so `queued` stays exact afterwards.
        let played = self.played().unwrap_or(0);
        self.written = self.written.max(played) + u64::from(frames);
        Ok(true)
    }

    pub fn start(&self) -> SysResult<()> {
        // SAFETY: initialised client.
        unsafe { self.client.Start()? };
        Ok(())
    }

    pub fn stop(&self) -> SysResult<()> {
        // SAFETY: initialised client.
        unsafe { self.client.Stop()? };
        Ok(())
    }

    /// Drops both buffers and the clock position (stream must be stopped); the next
    /// period is due at once (fill it before starting again).
    pub fn reset(&mut self) -> SysResult<()> {
        // SAFETY: initialised client.
        unsafe { self.client.Reset()? };
        self.written = 0;
        self.due = true;
        Ok(())
    }
}

/// Initialises an exclusive stream on `device` in the first of `cands` that `probe`
/// (a client of the same device) reports as supported.
fn open_first(
    device: &IMMDevice,
    probe: &IAudioClient,
    cands: &[Candidate],
    buffer_ms: u32,
) -> SysResult<ExclusiveStream> {
    let mut default_period = 0i64;
    let mut min_period = 0i64;
    // SAFETY: valid client; both out pointers are valid for the call.
    unsafe { probe.GetDevicePeriod(Some(&mut default_period), Some(&mut min_period))? };
    let mut unsupported = None;
    for cand in cands {
        if !is_supported(probe, cand)? {
            continue;
        }
        match init_exclusive(device, cand, buffer_ms, default_period, min_period) {
            Ok(s) => return Ok(s),
            // Some drivers accept a format in IsFormatSupported but not here.
            Err(e) if e.code == AUDCLNT_E_UNSUPPORTED_FORMAT.0 => unsupported = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(unsupported
        .unwrap_or_else(|| SysError::new(AUDCLNT_E_UNSUPPORTED_FORMAT.0, "no supported format")))
}

/// Initialises a fresh client per attempt in exclusive, event-driven mode (a client
/// whose `Initialize` failed is not reused): the requested period first, the aligned
/// period after `AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED`, the device's default period after
/// a rejected buffer size.
fn init_exclusive(
    device: &IMMDevice,
    c: &Candidate,
    buffer_ms: u32,
    default_period: i64,
    min_period: i64,
) -> SysResult<ExclusiveStream> {
    let wfx = wave_format(c);
    let pwfx = std::ptr::addr_of!(wfx).cast::<WAVEFORMATEX>();
    // Two buffers of one period each: the period is half the configured buffer.
    let mut hns = (i64::from(buffer_ms.clamp(50, 500)) * 10_000 / 2).max(min_period);
    let mut tried_default = false;
    for _ in 0..4 {
        let client = activate(device)?;
        // SAFETY: `wfx` outlives the call; event-driven exclusive mode requires equal
        // buffer duration and periodicity.
        let r = unsafe {
            client.Initialize(
                AUDCLNT_SHAREMODE_EXCLUSIVE,
                AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                hns,
                hns,
                pwfx,
                None,
            )
        };
        match r {
            Ok(()) => return finish_exclusive(client, *c),
            Err(e) if e.code() == AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED => {
                // SAFETY: after this error GetBufferSize reports the next aligned size.
                let frames = unsafe { client.GetBufferSize()? };
                hns = aligned_period(frames, c.rate);
            }
            Err(e)
                if !tried_default
                    && default_period > 0
                    && (e.code() == AUDCLNT_E_BUFFER_SIZE_ERROR
                        || e.code() == AUDCLNT_E_INVALID_DEVICE_PERIOD) =>
            {
                tried_default = true;
                hns = default_period.max(min_period);
            }
            Err(e) => return Err(e.into()),
        }
    }
    Err(SysError::new(
        AUDCLNT_E_BUFFER_SIZE_ERROR.0,
        "buffer size not supported",
    ))
}

fn finish_exclusive(client: IAudioClient, fmt: Candidate) -> SysResult<ExclusiveStream> {
    let event = Event::new()?;
    // SAFETY: initialised client; every interface is owned by a smart pointer.
    unsafe {
        client.SetEventHandle(event.handle())?;
        let period = client.GetBufferSize()?;
        if period == 0 {
            return Err(SysError::msg("no device buffer"));
        }
        let render: IAudioRenderClient = client.GetService()?;
        let clock: IAudioClock = client.GetService()?;
        let freq = clock.GetFrequency()?;
        Ok(ExclusiveStream {
            client,
            render,
            clock,
            freq,
            event,
            period,
            fmt,
            written: 0,
            due: true,
        })
    }
}

/// Registers the calling thread with MMCSS as "Pro Audio" until dropped.
pub struct MmcssGuard(HANDLE);

pub fn pro_audio_thread() -> Option<MmcssGuard> {
    let mut index = 0u32;
    // SAFETY: registers the current thread; the handle is reverted in Drop.
    unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut index) }
        .ok()
        .map(MmcssGuard)
}

impl Drop for MmcssGuard {
    fn drop(&mut self) {
        // SAFETY: handle from AvSetMmThreadCharacteristicsW on this thread.
        let _ = unsafe { AvRevertMmThreadCharacteristics(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::com::ComGuard;
    use SampleFormat::{I24In32, I24Packed, F32, I16, I32};

    #[test]
    fn sample_encoding_clamps_and_rounds() {
        let fmt = |bits| MixFormat {
            rate: 48000,
            channels: 1,
            mask: 0,
            float: false,
            bits,
            valid_bits: bits,
        };
        let mut o16 = [0u8; 6];
        encode(&[1.5, -1.0, 0.5], &mut o16, fmt(16));
        assert_eq!(i16::from_le_bytes([o16[0], o16[1]]), 32767);
        assert_eq!(i16::from_le_bytes([o16[2], o16[3]]), -32767);
        assert_eq!(i16::from_le_bytes([o16[4], o16[5]]), 16384);
        let mut o24 = [0u8; 3];
        encode(&[-0.5], &mut o24, fmt(24));
        let v = i32::from_le_bytes([o24[0], o24[1], o24[2], 0xFF]);
        assert_eq!(v, -4_194_304);
    }

    fn hint(rate: u32, bits: u32) -> StreamHint {
        StreamHint {
            rate,
            channels: 2,
            mask: 0x3,
            bits,
        }
    }

    /// `supports` for a device that takes exactly these (rate, format) pairs.
    fn only(list: Vec<(u32, SampleFormat)>) -> impl Fn(&Candidate) -> bool {
        move |c| list.contains(&(c.rate, c.format))
    }

    fn pick(h: StreamHint, list: Vec<(u32, SampleFormat)>) -> Option<(u32, SampleFormat)> {
        negotiate(h, only(list)).map(|c| (c.rate, c.format))
    }

    #[test]
    fn format_order_follows_the_source_bits() {
        assert_eq!(format_order(16), [I16, I32, I24In32, I24Packed, F32]);
        assert_eq!(format_order(8), format_order(16));
        assert_eq!(format_order(24), [I24In32, I24Packed, I32, F32, I16]);
        assert_eq!(format_order(20), format_order(24));
        assert_eq!(format_order(32), [I32, F32, I24In32, I24Packed, I16]);
        assert_eq!(format_order(0), format_order(32), "float counts as 32 bits");
        for bits in [0u32, 8, 16, 20, 24, 32] {
            let order = format_order(bits);
            for f in [F32, I16, I24Packed, I24In32, I32] {
                assert_eq!(
                    order.iter().filter(|&&x| x == f).count(),
                    1,
                    "{bits}: {f:?}"
                );
            }
            // Integer formats that hold the source come before float, the rest after.
            let need = if bits == 0 { 32 } else { bits };
            let float_at = order.iter().position(|f| f.is_float()).expect("float");
            for (i, f) in order.iter().enumerate().filter(|(_, f)| !f.is_float()) {
                assert_eq!(f.valid_bits() >= need, i < float_at, "{bits}: {f:?}");
            }
        }
    }

    #[test]
    fn rate_order_tries_higher_rates_first_then_lower() {
        assert_eq!(
            rate_order(44100),
            vec![
                44100, 48000, 88200, 96000, 176400, 192000, 352800, 384000, 32000, 22050, 16000,
                11025, 8000
            ]
        );
        assert_eq!(
            rate_order(96000),
            vec![
                96000, 176400, 192000, 352800, 384000, 88200, 48000, 44100, 32000, 22050, 16000,
                11025, 8000
            ]
        );
        assert_eq!(rate_order(384000)[..4], [384000, 352800, 192000, 176400]);
        assert_eq!(rate_order(8000)[..3], [8000, 11025, 16000]);
        // A non-standard source rate is tried first; every standard rate follows once.
        let odd = rate_order(37800);
        assert_eq!(odd[..3], [37800, 44100, 48000]);
        assert_eq!(odd.len(), STANDARD_RATES.len() + 1);
        assert_eq!(rate_order(0).len(), STANDARD_RATES.len());
    }

    #[test]
    fn negotiation_order() {
        let h16 = hint(44100, 16);
        // A device that takes everything gets the file's own format.
        assert_eq!(
            negotiate(h16, |_| true),
            Some(Candidate {
                rate: 44100,
                channels: 2,
                mask: 0x3,
                format: I16
            })
        );
        // The documented order: the source rate is exhausted first.
        let order: Vec<_> = candidates(&h16)
            .iter()
            .take(7)
            .map(|c| (c.rate, c.format))
            .collect();
        assert_eq!(
            order,
            vec![
                (44100, I16),
                (44100, I32),
                (44100, I24In32),
                (44100, I24Packed),
                (44100, F32),
                (48000, I16),
                (48000, I32)
            ]
        );
        assert_eq!(candidates(&h16).len(), 13 * 5);
        // Same rate beats another rate; integer that holds the source beats float.
        assert_eq!(
            pick(h16, vec![(48000, I16), (44100, I24In32), (44100, F32)]),
            Some((44100, I24In32))
        );
        assert_eq!(
            pick(h16, vec![(48000, I16), (44100, F32)]),
            Some((44100, F32))
        );
        // 24-bit source: 24-in-32 before packed 24 before 32-bit; a narrower integer at
        // the source rate before any other rate.
        let h24 = hint(44100, 24);
        assert_eq!(
            pick(
                h24,
                vec![(44100, I24Packed), (44100, I24In32), (44100, I32)]
            ),
            Some((44100, I24In32))
        );
        assert_eq!(
            pick(h24, vec![(44100, I32), (44100, I24Packed)]),
            Some((44100, I24Packed))
        );
        assert_eq!(
            pick(h24, vec![(96000, I24In32), (44100, I16)]),
            Some((44100, I16))
        );
        // Float sources: 32-bit integer, then float, then narrower integers.
        let hf = hint(48000, 0);
        assert_eq!(
            pick(hf, vec![(48000, I24In32), (48000, F32)]),
            Some((48000, F32))
        );
        assert_eq!(pick(hf, vec![(48000, I16)]), Some((48000, I16)));
        // Nearest rate above first, then the nearest below.
        assert_eq!(
            pick(h16, vec![(32000, I16), (88200, I16), (48000, I32)]),
            Some((48000, I32))
        );
        assert_eq!(
            pick(h16, vec![(32000, I16), (22050, I16)]),
            Some((32000, I16))
        );
        assert_eq!(negotiate(h16, |_| false), None);
    }

    #[test]
    fn candidates_normalise_the_channel_mask() {
        let six = candidates(&StreamHint {
            rate: 48000,
            channels: 6,
            mask: 0,
            bits: 24,
        });
        assert!(six.iter().all(|c| c.channels == 6 && c.mask == 0x3F));
        let mono = candidates(&StreamHint {
            rate: 48000,
            channels: 1,
            mask: 0x3,
            bits: 16,
        });
        assert_eq!(mono[0].mask, 0x4, "mask with the wrong channel count");
        let side = candidates(&StreamHint {
            rate: 48000,
            channels: 2,
            mask: 0x600,
            bits: 16,
        });
        assert_eq!(side[0].mask, 0x600, "a valid mask is kept");
        let none = candidates(&StreamHint {
            rate: 48000,
            channels: 0,
            mask: 0,
            bits: 16,
        });
        assert_eq!((none[0].channels, none[0].mask), (1, 0x4));
    }

    #[test]
    fn wave_format_extensible_fields() {
        let cases = [
            (I16, 16u16, 16u16, false),
            (I24Packed, 24, 24, false),
            (I24In32, 32, 24, false),
            (I32, 32, 32, false),
            (F32, 32, 32, true),
        ];
        for (format, container, valid, float) in cases {
            for (channels, mask) in [(2u16, 0x3u32), (6, 0x3F), (1, 0x4)] {
                let c = Candidate {
                    rate: 96000,
                    channels,
                    mask,
                    format,
                };
                let w = wave_format(&c);
                let f = w.Format;
                let block = channels * container / 8;
                assert_eq!({ f.wFormatTag }, WAVE_FORMAT_EXTENSIBLE);
                assert_eq!({ f.nChannels }, channels);
                assert_eq!({ f.nSamplesPerSec }, 96000);
                assert_eq!({ f.wBitsPerSample }, container, "{format:?}");
                assert_eq!({ f.nBlockAlign }, block);
                assert_eq!({ f.nAvgBytesPerSec }, 96000 * u32::from(block));
                assert_eq!({ f.cbSize }, 22);
                // SAFETY: `wave_format` always writes the wValidBitsPerSample member.
                assert_eq!(
                    unsafe { w.Samples.wValidBitsPerSample },
                    valid,
                    "{format:?}"
                );
                assert_eq!({ w.dwChannelMask }, mask);
                let sub = w.SubFormat;
                assert_eq!(
                    sub,
                    if float {
                        SUBTYPE_IEEE_FLOAT
                    } else {
                        SUBTYPE_PCM
                    }
                );
                // It parses back as the same format.
                let m = parse_format(std::ptr::addr_of!(w).cast()).expect("parses");
                assert_eq!(
                    m,
                    MixFormat {
                        rate: 96000,
                        channels,
                        mask,
                        float,
                        bits: container,
                        valid_bits: valid,
                    }
                );
                assert_eq!(m.sample_format(), format);
            }
        }
        assert_eq!(EXTENSIBLE_EXTRA, 22);
    }

    #[test]
    fn hint_resolution_and_channel_fallback() {
        let mix = MixFormat {
            rate: 48000,
            channels: 2,
            mask: 0x3,
            float: true,
            bits: 32,
            valid_bits: 32,
        };
        assert_eq!(resolve_hint(None, Some(mix)), hint(48000, 0));
        let int_mix = MixFormat {
            float: false,
            bits: 32,
            valid_bits: 24,
            ..mix
        };
        assert_eq!(resolve_hint(None, Some(int_mix)).bits, 24);
        assert_eq!(resolve_hint(None, None), hint(48000, 0));
        let mono = StreamHint {
            rate: 44100,
            channels: 1,
            mask: 0x4,
            bits: 16,
        };
        assert_eq!(resolve_hint(Some(mono), Some(mix)), mono);
        assert_eq!(
            layouts(&mono, Some(mix)),
            vec![
                mono,
                StreamHint {
                    channels: 2,
                    mask: 0x3,
                    ..mono
                }
            ]
        );
        assert_eq!(layouts(&hint(44100, 16), Some(mix)), vec![hint(44100, 16)]);
        assert_eq!(layouts(&mono, None), vec![mono]);
    }

    #[test]
    fn period_alignment_and_clock_conversion() {
        assert_eq!(aligned_period(4410, 44100), 1_000_000);
        assert_eq!(aligned_period(1056, 48000), 220_000);
        assert_eq!(aligned_period(1, 44100), 227, "rounded to nearest");
        assert_eq!(aligned_period(480, 0), 4_800_000_000, "no division by zero");
        // Byte-rate clocks (48 kHz stereo f32 = 384000 B/s) and frame-rate clocks.
        assert_eq!(clock_frames(384_000, 384_000, 48000), 48000);
        assert_eq!(clock_frames(1000, 48000, 48000), 1000);
        assert!(
            clock_frames(u64::MAX / 2, 1_000_000, 384_000) > 0,
            "no overflow"
        );
        assert_eq!(clock_frames(123, 0, 48000), 0);
    }

    #[test]
    fn exclusive_failures_have_short_reasons() {
        let reason = |hr: HRESULT| exclusive_reason(&SysError::new(hr.0, "x"));
        assert_eq!(reason(AUDCLNT_E_DEVICE_IN_USE), "device in use");
        assert_eq!(
            reason(AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED),
            "not allowed for this device"
        );
        assert_eq!(reason(AUDCLNT_E_UNSUPPORTED_FORMAT), "no supported format");
        assert_eq!(
            reason(AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED),
            "buffer size not supported"
        );
        assert_eq!(reason(E_NOTFOUND), "device not found");
        assert_eq!(reason(HRESULT(0x8000_4005_u32 as i32)), "device error");
        assert!(is_device_lost(&SysError::new(E_NOTFOUND.0, "x")));
        assert!(is_device_lost(&SysError::new(
            AUDCLNT_E_DEVICE_INVALIDATED.0,
            "x"
        )));
        assert!(!is_device_lost(&SysError::new(
            AUDCLNT_E_DEVICE_IN_USE.0,
            "x"
        )));
    }

    /// `IsFormatSupported` queries only: nothing is opened, initialised or heard. A
    /// machine without a device (or with exclusive mode disabled) passes as well.
    #[test]
    fn exclusive_probe_queries_without_opening() {
        let _com = ComGuard::mta();
        for h in [hint(44100, 16), hint(96000, 24), hint(48000, 0)] {
            match probe_exclusive(None, Some(h)) {
                Ok(Some(c)) => {
                    eprintln!("exclusive probe {h:?}: {c:?}");
                    assert!(candidates(&h).contains(&c) || c.channels != h.channels);
                }
                Ok(None) => eprintln!("exclusive probe {h:?}: no format accepted"),
                Err(e) => eprintln!("exclusive probe {h:?}: {e} ({})", exclusive_reason(&e)),
            }
        }
    }
}

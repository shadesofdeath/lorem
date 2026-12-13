//! libopus (`third_party/opus`, BSD-3-Clause): the multistream decoder used for Ogg Opus
//! playback and the multistream encoder used to write test fixtures.
//!
//! Mono and stereo streams use channel mapping family 0 (one stream), 3–8 channels
//! family 1 (Vorbis channel order); both go through the multistream API.

use std::ffi::{c_char, c_int, c_uchar, CStr};
use std::fmt;
use std::ptr::NonNull;

/// Largest Opus frame: 120 ms at 48 kHz, per channel.
pub const MAX_FRAME: usize = 5760;

const OPUS_OK: c_int = 0;
const OPUS_BAD_ARG: c_int = -1;
const OPUS_INVALID_PACKET: c_int = -4;
const OPUS_ALLOC_FAIL: c_int = -7;
const OPUS_APPLICATION_AUDIO: c_int = 2049;
const OPUS_SET_BITRATE_REQUEST: c_int = 4002;
const OPUS_SET_COMPLEXITY_REQUEST: c_int = 4010;
const OPUS_GET_LOOKAHEAD_REQUEST: c_int = 4027;
const OPUS_RESET_STATE: c_int = 4028;
const OPUS_SET_GAIN_REQUEST: c_int = 4034;

#[repr(C)]
struct OpusMSDecoder {
    _private: [u8; 0],
}

#[repr(C)]
struct OpusMSEncoder {
    _private: [u8; 0],
}

extern "C" {
    fn opus_multistream_decoder_create(
        fs: i32,
        channels: c_int,
        streams: c_int,
        coupled_streams: c_int,
        mapping: *const c_uchar,
        error: *mut c_int,
    ) -> *mut OpusMSDecoder;
    fn opus_multistream_decode_float(
        st: *mut OpusMSDecoder,
        data: *const c_uchar,
        len: i32,
        pcm: *mut f32,
        frame_size: c_int,
        decode_fec: c_int,
    ) -> c_int;
    fn opus_multistream_decoder_ctl(st: *mut OpusMSDecoder, request: c_int, ...) -> c_int;
    fn opus_multistream_decoder_destroy(st: *mut OpusMSDecoder);

    fn opus_multistream_surround_encoder_create(
        fs: i32,
        channels: c_int,
        mapping_family: c_int,
        streams: *mut c_int,
        coupled_streams: *mut c_int,
        mapping: *mut c_uchar,
        application: c_int,
        error: *mut c_int,
    ) -> *mut OpusMSEncoder;
    fn opus_multistream_encode_float(
        st: *mut OpusMSEncoder,
        pcm: *const f32,
        frame_size: c_int,
        data: *mut c_uchar,
        max_data_bytes: i32,
    ) -> c_int;
    fn opus_multistream_encoder_ctl(st: *mut OpusMSEncoder, request: c_int, ...) -> c_int;
    fn opus_multistream_encoder_destroy(st: *mut OpusMSEncoder);

    fn opus_packet_get_nb_samples(packet: *const c_uchar, len: i32, fs: i32) -> c_int;
    fn opus_get_version_string() -> *const c_char;
}

/// A libopus error code (`OPUS_BAD_ARG`, `OPUS_INVALID_PACKET`, …).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpusError(pub i32);

impl OpusError {
    /// Short English description of the code.
    pub fn reason(self) -> &'static str {
        match self.0 {
            -1 => "invalid argument",
            -2 => "buffer too small",
            -3 => "internal error",
            -4 => "corrupt packet",
            -5 => "not implemented",
            -6 => "invalid state",
            -7 => "out of memory",
            _ => "unknown error",
        }
    }
}

impl fmt::Display for OpusError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.reason())
    }
}

impl std::error::Error for OpusError {}

fn check(code: c_int) -> Result<(), OpusError> {
    if code == OPUS_OK {
        Ok(())
    } else {
        Err(OpusError(code))
    }
}

fn packet_len(packet: &[u8]) -> Result<i32, OpusError> {
    i32::try_from(packet.len()).map_err(|_| OpusError(OPUS_BAD_ARG))
}

/// libopus version, e.g. `libopus 1.5.2`.
pub fn version() -> String {
    // SAFETY: libopus returns a pointer to a static NUL-terminated string.
    let p = unsafe { opus_get_version_string() };
    if p.is_null() {
        return String::new();
    }
    // SAFETY: `p` is non-null and points to a static C string (see above).
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// Samples per channel in `packet` at `rate` Hz (from its TOC byte and frame count).
pub fn packet_samples(packet: &[u8], rate: u32) -> Result<usize, OpusError> {
    let len = packet_len(packet)?;
    let rate = i32::try_from(rate).map_err(|_| OpusError(OPUS_BAD_ARG))?;
    // SAFETY: `packet` is valid for `len` bytes; libopus only reads it.
    let n = unsafe { opus_packet_get_nb_samples(packet.as_ptr(), len, rate) };
    usize::try_from(n).map_err(|_| OpusError(n))
}

/// A multistream decoder producing interleaved `f32`.
pub struct MsDecoder {
    st: NonNull<OpusMSDecoder>,
    channels: usize,
}

// SAFETY: the decoder state is a single heap block owned by this value; libopus keeps no
// thread-affine or global state for it, and `&mut self` serialises every call.
unsafe impl Send for MsDecoder {}

impl MsDecoder {
    /// `mapping` holds one stream index per output channel (RFC 7845 §5.1.1).
    pub fn new(
        rate: u32,
        channels: u8,
        streams: u8,
        coupled: u8,
        mapping: &[u8],
    ) -> Result<MsDecoder, OpusError> {
        let ch = usize::from(channels);
        if ch == 0 || mapping.len() < ch || streams == 0 || coupled > streams {
            return Err(OpusError(OPUS_BAD_ARG));
        }
        let rate = i32::try_from(rate).map_err(|_| OpusError(OPUS_BAD_ARG))?;
        let mut err: c_int = OPUS_ALLOC_FAIL;
        // SAFETY: `mapping` has at least `channels` entries (checked above) and `err` is a
        // valid out pointer for the duration of the call.
        let st = unsafe {
            opus_multistream_decoder_create(
                rate,
                c_int::from(channels),
                c_int::from(streams),
                c_int::from(coupled),
                mapping.as_ptr(),
                &mut err,
            )
        };
        let st = NonNull::new(st).ok_or(OpusError(if err == OPUS_OK {
            OPUS_ALLOC_FAIL
        } else {
            err
        }))?;
        let dec = MsDecoder { st, channels: ch };
        check(err)?;
        Ok(dec)
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Output gain in Q7.8 dB (the OpusHead field), applied by libopus to every sample.
    pub fn set_gain(&mut self, q8: i16) -> Result<(), OpusError> {
        // SAFETY: valid decoder; OPUS_SET_GAIN takes one `opus_int32` vararg.
        check(unsafe {
            opus_multistream_decoder_ctl(self.st.as_ptr(), OPUS_SET_GAIN_REQUEST, i32::from(q8))
        })
    }

    /// Forgets all decoding history (before decoding from a new position).
    pub fn reset(&mut self) {
        // SAFETY: valid decoder; OPUS_RESET_STATE takes no argument.
        let _ = unsafe { opus_multistream_decoder_ctl(self.st.as_ptr(), OPUS_RESET_STATE) };
    }

    fn frame_capacity(&self, out: &[f32]) -> c_int {
        (out.len() / self.channels).min(MAX_FRAME) as c_int
    }

    /// Decodes one packet into `out` (interleaved); returns samples per channel. An empty
    /// packet is an error (libopus would treat it as a lost packet of unknown length).
    pub fn decode(&mut self, packet: &[u8], out: &mut [f32]) -> Result<usize, OpusError> {
        if packet.is_empty() {
            return Err(OpusError(OPUS_INVALID_PACKET));
        }
        let len = packet_len(packet)?;
        let frames = self.frame_capacity(out);
        // SAFETY: `packet` is valid for `len` bytes and `out` holds at least
        // `frames * channels` floats, which is all libopus writes.
        let n = unsafe {
            opus_multistream_decode_float(
                self.st.as_ptr(),
                packet.as_ptr(),
                len,
                out.as_mut_ptr(),
                frames,
                0,
            )
        };
        usize::try_from(n).map_err(|_| OpusError(n))
    }

    /// Packet loss concealment for a missing or damaged packet of `frames` samples.
    pub fn conceal(&mut self, frames: usize, out: &mut [f32]) -> Result<usize, OpusError> {
        let frames = c_int::try_from(frames)
            .unwrap_or(c_int::MAX)
            .min(self.frame_capacity(out));
        // SAFETY: a null packet with length 0 asks for concealment; `out` holds at least
        // `frames * channels` floats.
        let n = unsafe {
            opus_multistream_decode_float(
                self.st.as_ptr(),
                std::ptr::null(),
                0,
                out.as_mut_ptr(),
                frames,
                0,
            )
        };
        usize::try_from(n).map_err(|_| OpusError(n))
    }
}

impl Drop for MsDecoder {
    fn drop(&mut self) {
        // SAFETY: `st` came from opus_multistream_decoder_create and is destroyed once.
        unsafe { opus_multistream_decoder_destroy(self.st.as_ptr()) };
    }
}

/// A multistream encoder (application "audio"), interleaved `f32` input.
pub struct MsEncoder {
    st: NonNull<OpusMSEncoder>,
    channels: usize,
    streams: u8,
    coupled: u8,
    mapping: Vec<u8>,
}

// SAFETY: as for `MsDecoder`: one owned heap block, no thread affinity, `&mut self` calls.
unsafe impl Send for MsEncoder {}

impl MsEncoder {
    /// Encoder for 1–8 channels at `rate` (48 000 for Ogg Opus): mapping family 0 for
    /// mono and stereo, family 1 (Vorbis order) for 3–8 channels.
    pub fn new(rate: u32, channels: u8) -> Result<MsEncoder, OpusError> {
        if !(1..=8).contains(&channels) {
            return Err(OpusError(OPUS_BAD_ARG));
        }
        let family: c_int = if channels > 2 { 1 } else { 0 };
        let rate = i32::try_from(rate).map_err(|_| OpusError(OPUS_BAD_ARG))?;
        let (mut streams, mut coupled, mut err): (c_int, c_int, c_int) = (0, 0, OPUS_ALLOC_FAIL);
        let mut mapping = vec![0u8; 255];
        // SAFETY: the out pointers are valid; `mapping` has room for 255 entries, more
        // than the at most 8 channels libopus writes.
        let st = unsafe {
            opus_multistream_surround_encoder_create(
                rate,
                c_int::from(channels),
                family,
                &mut streams,
                &mut coupled,
                mapping.as_mut_ptr(),
                OPUS_APPLICATION_AUDIO,
                &mut err,
            )
        };
        let st = NonNull::new(st).ok_or(OpusError(if err == OPUS_OK {
            OPUS_ALLOC_FAIL
        } else {
            err
        }))?;
        mapping.truncate(usize::from(channels));
        let enc = MsEncoder {
            st,
            channels: usize::from(channels),
            streams: u8::try_from(streams).unwrap_or(0),
            coupled: u8::try_from(coupled).unwrap_or(0),
            mapping,
        };
        check(err)?;
        Ok(enc)
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn streams(&self) -> u8 {
        self.streams
    }

    pub fn coupled(&self) -> u8 {
        self.coupled
    }

    /// Stream index of every output channel (for the OpusHead mapping table).
    pub fn mapping(&self) -> &[u8] {
        &self.mapping
    }

    pub fn set_bitrate(&mut self, bits_per_second: i32) -> Result<(), OpusError> {
        // SAFETY: valid encoder; OPUS_SET_BITRATE takes one `opus_int32` vararg.
        check(unsafe {
            opus_multistream_encoder_ctl(
                self.st.as_ptr(),
                OPUS_SET_BITRATE_REQUEST,
                bits_per_second,
            )
        })
    }

    pub fn set_complexity(&mut self, complexity: i32) -> Result<(), OpusError> {
        // SAFETY: valid encoder; OPUS_SET_COMPLEXITY takes one `opus_int32` vararg.
        check(unsafe {
            opus_multistream_encoder_ctl(self.st.as_ptr(), OPUS_SET_COMPLEXITY_REQUEST, complexity)
        })
    }

    /// Encoder delay in samples per channel: the pre-skip to write into OpusHead.
    pub fn lookahead(&mut self) -> Result<u32, OpusError> {
        let mut value: i32 = 0;
        // SAFETY: valid encoder; OPUS_GET_LOOKAHEAD takes one `opus_int32 *` vararg that
        // stays valid for the call.
        check(unsafe {
            opus_multistream_encoder_ctl(
                self.st.as_ptr(),
                OPUS_GET_LOOKAHEAD_REQUEST,
                &mut value as *mut i32,
            )
        })?;
        u32::try_from(value).map_err(|_| OpusError(OPUS_BAD_ARG))
    }

    /// Encodes one frame (`pcm.len() / channels` samples per channel: 120, 240, 480, 960,
    /// 1920 or 2880 at 48 kHz) into `out`; returns the packet length.
    pub fn encode(&mut self, pcm: &[f32], out: &mut [u8]) -> Result<usize, OpusError> {
        let frames =
            c_int::try_from(pcm.len() / self.channels).map_err(|_| OpusError(OPUS_BAD_ARG))?;
        let max = i32::try_from(out.len()).unwrap_or(i32::MAX);
        // SAFETY: `pcm` holds `frames * channels` floats and `out` is writable for `max`
        // bytes; libopus stays within both.
        let n = unsafe {
            opus_multistream_encode_float(
                self.st.as_ptr(),
                pcm.as_ptr(),
                frames,
                out.as_mut_ptr(),
                max,
            )
        };
        usize::try_from(n).map_err(|_| OpusError(n))
    }
}

impl Drop for MsEncoder {
    fn drop(&mut self) {
        // SAFETY: `st` came from opus_multistream_surround_encoder_create, destroyed once.
        unsafe { opus_multistream_encoder_destroy(self.st.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_is_reported() {
        assert!(version().starts_with("libopus 1.5"), "{}", version());
    }

    #[test]
    fn encode_decode_round_trip() {
        let mut enc = MsEncoder::new(48_000, 2).expect("encoder");
        assert_eq!(
            (enc.streams(), enc.coupled(), enc.mapping()),
            (1, 1, &[0u8, 1][..])
        );
        enc.set_bitrate(128_000).expect("bitrate");
        let delay = enc.lookahead().expect("lookahead") as usize;
        assert!(delay > 0 && delay < 1000, "{delay}");
        let mut dec = MsDecoder::new(48_000, 2, 1, 1, &[0, 1]).expect("decoder");
        let mut packet = vec![0u8; 4000];
        let mut out = vec![0.0f32; MAX_FRAME * 2];
        let mut decoded = Vec::new();
        for k in 0..25 {
            let pcm: Vec<f32> = (0..960)
                .flat_map(|i| {
                    let t = (k * 960 + i) as f32 / 48_000.0;
                    let v = 0.5 * (2.0 * std::f32::consts::PI * 1000.0 * t).sin();
                    [v, v]
                })
                .collect();
            let n = enc.encode(&pcm, &mut packet).expect("encode");
            assert!(n > 0);
            assert_eq!(packet_samples(&packet[..n], 48_000), Ok(960));
            let got = dec.decode(&packet[..n], &mut out).expect("decode");
            assert_eq!(got, 960);
            decoded.extend_from_slice(&out[..got * 2]);
        }
        // Skip the encoder delay plus a little settling time, then measure the level.
        let left: Vec<f32> = decoded
            .iter()
            .step_by(2)
            .skip(delay + 960)
            .copied()
            .collect();
        let amp = crate::audio::dsp::analysis::tone_amplitude(&left, 48_000.0, 1000.0);
        assert!((amp - 0.5).abs() < 0.03, "amplitude {amp}");
        // Damaged packet: an error, not a crash; concealment still produces audio.
        assert!(dec.decode(&[0xFF], &mut out).is_err());
        assert_eq!(dec.decode(&[], &mut out), Err(OpusError(-4)));
        assert_eq!(dec.conceal(960, &mut out), Ok(960));
        dec.reset();
    }

    #[test]
    fn gain_scales_output() {
        let mut enc = MsEncoder::new(48_000, 1).expect("encoder");
        let mut packet = vec![0u8; 4000];
        let mut plain = MsDecoder::new(48_000, 1, 1, 0, &[0]).expect("decoder");
        let mut quiet = MsDecoder::new(48_000, 1, 1, 0, &[0]).expect("decoder");
        quiet.set_gain(-1541).expect("gain"); // −6.02 dB
        let (mut a, mut b) = (vec![0.0f32; MAX_FRAME], vec![0.0f32; MAX_FRAME]);
        let (mut sa, mut sb) = (0.0f64, 0.0f64);
        for k in 0..20 {
            let pcm: Vec<f32> = (0..960)
                .map(|i| {
                    let t = (k * 960 + i) as f32 / 48_000.0;
                    0.5 * (2.0 * std::f32::consts::PI * 440.0 * t).sin()
                })
                .collect();
            let n = enc.encode(&pcm, &mut packet).expect("encode");
            let na = plain.decode(&packet[..n], &mut a).expect("decode");
            let nb = quiet.decode(&packet[..n], &mut b).expect("decode");
            if k >= 5 {
                sa += a[..na].iter().map(|v| f64::from(*v).powi(2)).sum::<f64>();
                sb += b[..nb].iter().map(|v| f64::from(*v).powi(2)).sum::<f64>();
            }
        }
        let ratio = (sb / sa).sqrt();
        assert!((ratio - 0.5).abs() < 0.01, "ratio {ratio}");
    }

    #[test]
    fn bad_arguments_are_errors() {
        assert!(MsDecoder::new(48_000, 2, 1, 1, &[0]).is_err());
        assert!(MsDecoder::new(44_123, 2, 1, 1, &[0, 1]).is_err());
        assert!(MsEncoder::new(48_000, 0).is_err());
        assert!(packet_samples(&[], 48_000).is_err());
    }
}

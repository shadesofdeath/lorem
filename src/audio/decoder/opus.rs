//! Ogg Opus (README §9): Symphonia's Ogg demuxer feeding libopus (`sys::opus`).
//!
//! * Output is always 48 kHz. The OpusHead pre-skip is dropped from the start, the
//!   final granule position trims the end, and the header's output gain is applied.
//! * Channel mapping family 0 (mono, stereo) and 1 (up to 7.1; reordered from Vorbis to
//!   WAVE channel order).
//! * Seeking is sample exact: decoding restarts 80 ms before the target (pre-roll, RFC
//!   7845 §4.6) and the samples before the target are dropped.
//! * Damaged packets are concealed by libopus; I/O errors end the stream. A chained
//!   file ends at the first link.
//! * Internet radio ([`OpusStream`], README §14.1) reads a non-seekable source: no
//!   seeking and no end trimming; the pre-skip of every link is dropped and chained
//!   links (a new link per song, with its OpusTags) are followed.

use super::stream::comment_title;
use super::{is_interrupt, DecodeError, Decoder, Spec, StreamMeta};
use crate::audio::dsp::channels::default_mask;
use crate::sys::opus::{MsDecoder, MAX_FRAME};
use std::fs::File;
use std::io::Read;
use std::path::Path;
use symphonia::core::codecs::{CodecParameters, CODEC_TYPE_OPUS};
use symphonia::core::errors::{Error as SymError, SeekErrorKind};
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::default::formats::OggReader;

/// Opus always decodes at 48 kHz.
pub const RATE: u32 = 48_000;
/// Samples decoded before a seek target so the decoder state converges (80 ms).
const PRE_ROLL: u64 = 3_840;

/// The identification header (RFC 7845 §5.1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpusHead {
    pub channels: u8,
    pub pre_skip: u16,
    /// Sample rate of the encoder input (informational).
    pub input_rate: u32,
    /// Output gain in Q7.8 dB.
    pub gain_q8: i16,
    pub family: u8,
    pub streams: u8,
    pub coupled: u8,
    /// Stream index of every channel.
    pub mapping: Vec<u8>,
}

impl OpusHead {
    /// Parses a supported header: family 0 with 1–2 channels or family 1 with 1–8.
    pub fn parse(b: &[u8]) -> Option<OpusHead> {
        if b.len() < 19 || &b[..8] != b"OpusHead" || b[8] >> 4 != 0 {
            return None;
        }
        let channels = b[9];
        let (streams, coupled, mapping) = match b[18] {
            0 if (1..=2).contains(&channels) => (1, channels - 1, (0..channels).collect()),
            1 if (1..=8).contains(&channels) => {
                let table = b.get(19..21 + usize::from(channels))?;
                (table[0], table[1], table[2..].to_vec())
            }
            _ => return None,
        };
        if streams == 0 || coupled > streams || u16::from(streams) + u16::from(coupled) > 255 {
            return None;
        }
        Some(OpusHead {
            channels,
            pre_skip: u16::from_le_bytes([b[10], b[11]]),
            input_rate: u32::from_le_bytes([b[12], b[13], b[14], b[15]]),
            gain_q8: i16::from_le_bytes([b[16], b[17]]),
            family: b[18],
            streams,
            coupled,
            mapping,
        })
    }
}

/// Vorbis-order source channel of each WAVE-order output channel (mapping family 1).
/// `None` when both orders agree (1, 2 and 4 channels).
pub fn wave_order(channels: usize) -> Option<&'static [usize]> {
    match channels {
        3 => Some(&[0, 2, 1]),
        5 => Some(&[0, 2, 1, 3, 4]),
        6 => Some(&[0, 2, 1, 5, 3, 4]),
        7 => Some(&[0, 2, 1, 6, 5, 3, 4]),
        8 => Some(&[0, 2, 1, 7, 5, 6, 3, 4]),
        _ => None,
    }
}

/// The OpusHead packet of an Ogg file: the first packet of one of its beginning-of-stream
/// pages that starts with `OpusHead`.
fn sniff_head(path: &Path) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; 8192];
    let mut f = File::open(path).ok()?;
    let mut n = 0;
    while n < buf.len() {
        match f.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    let buf = &buf[..n];
    let mut i = 0;
    while buf.get(i..i + 4) == Some(b"OggS") && i + 27 <= buf.len() {
        if buf[i + 5] & 0x02 == 0 {
            break;
        }
        let segments = usize::from(buf[i + 26]);
        let lacing = buf.get(i + 27..i + 27 + segments)?;
        let data = i + 27 + segments;
        // Length of the first packet: lacing values up to the first one below 255.
        let mut first = 0;
        for &l in lacing {
            first += usize::from(l);
            if l < 255 {
                break;
            }
        }
        if buf.get(data..data + 8) == Some(b"OpusHead") {
            return buf.get(data..data + first).map(<[u8]>::to_vec);
        }
        i = data + lacing.iter().map(|&l| usize::from(l)).sum::<usize>();
    }
    None
}

/// Whether an Ogg file carries an Opus stream.
pub fn is_opus(path: &Path) -> bool {
    sniff_head(path).is_some()
}

fn map_error(e: SymError) -> DecodeError {
    match e {
        SymError::IoError(io) if is_interrupt(&io) => DecodeError::interrupted(),
        SymError::IoError(io) => DecodeError::from_io(&io),
        SymError::Unsupported(_) => DecodeError::new("unsupported format"),
        SymError::LimitError(_) => DecodeError::new("stream too large"),
        SymError::DecodeError(_) => DecodeError::new("corrupt data"),
        SymError::SeekError(_) => DecodeError::new("cannot seek"),
        SymError::ResetRequired => DecodeError::new("stream changed"),
    }
}

/// One link of an Ogg Opus stream: its track, header and libopus decoder.
struct OpusLink {
    track_id: u32,
    head: OpusHead,
    dec: MsDecoder,
    /// Vorbis → WAVE channel order (mapping family 1).
    order: Option<&'static [usize]>,
}

impl OpusLink {
    /// The Opus track of the reader's current link, with its codec parameters.
    fn find(reader: &OggReader) -> Result<(OpusLink, CodecParameters), DecodeError> {
        let track = reader
            .tracks()
            .iter()
            .find(|t| t.codec_params.codec == CODEC_TYPE_OPUS)
            .ok_or_else(|| DecodeError::new("unsupported format"))?;
        let params = track.codec_params.clone();
        let head = params
            .extra_data
            .as_deref()
            .and_then(OpusHead::parse)
            .ok_or_else(|| DecodeError::new("unsupported format"))?;
        let mut dec = MsDecoder::new(
            RATE,
            head.channels,
            head.streams,
            head.coupled,
            &head.mapping,
        )
        .map_err(|_| DecodeError::new("corrupt data"))?;
        if head.gain_q8 != 0 {
            dec.set_gain(head.gain_q8)
                .map_err(|_| DecodeError::new("corrupt data"))?;
        }
        let order = if head.family == 1 {
            wave_order(usize::from(head.channels))
        } else {
            None
        };
        let link = OpusLink {
            track_id: track.id,
            head,
            dec,
            order,
        };
        Ok((link, params))
    }

    /// Decodes a packet into `pcm`; a damaged one is concealed (`span` samples long).
    /// `None` = skipped.
    fn decode(&mut self, packet: &[u8], span: u64, pcm: &mut [f32]) -> Option<usize> {
        match self.dec.decode(packet, pcm) {
            Ok(n) => Some(n),
            Err(_) => {
                let len = usize::try_from(span).unwrap_or(0);
                match (len > 0 && len <= MAX_FRAME).then(|| self.dec.conceal(len, pcm)) {
                    Some(Ok(n)) => Some(n),
                    _ => None,
                }
            }
        }
    }

    /// Puts interleaved frames into WAVE channel order.
    fn reorder(&self, pcm: &mut [f32]) {
        let Some(order) = self.order else {
            return;
        };
        let ch = usize::from(self.head.channels);
        let mut frame = [0.0f32; 8];
        for f in pcm.chunks_exact_mut(ch) {
            frame[..ch].copy_from_slice(f);
            for (dst, &src) in f.iter_mut().zip(order) {
                *dst = frame[src];
            }
        }
    }
}

pub struct OpusDecoder {
    reader: OggReader,
    link: OpusLink,
    spec: Spec,
    /// Symphonia took the first page's surplus samples for a start delay (it does so for
    /// single-page streams, whose end trimming that really is): its timestamps are then
    /// off, so positions are counted from the first sample and seeks decode from there.
    delayed: bool,
    start_ts: u64,
    /// Granule position of output frame 0 (first sample after the pre-skip).
    base: u64,
    /// Granule position one past the last output frame, when known.
    end: Option<u64>,
    /// Granule position of the next packet's first sample; `None` = take it from the
    /// demuxer (after seeking or a skipped packet).
    gran: Option<u64>,
    /// First granule position still to deliver; earlier samples are dropped.
    next: u64,
    /// Decoded samples of the current packet and the window still to deliver.
    pcm: Vec<f32>,
    pos: usize,
    len: usize,
    eof: bool,
}

/// Opens an Ogg Opus file.
pub fn open(path: &Path) -> Result<Box<dyn Decoder>, DecodeError> {
    Ok(Box::new(OpusDecoder::open(path)?))
}

impl OpusDecoder {
    pub fn open(path: &Path) -> Result<OpusDecoder, DecodeError> {
        let file = File::open(path).map_err(|e| DecodeError::from_io(&e))?;
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        if let Some(raw) = sniff_head(path) {
            if OpusHead::parse(&raw).is_none() {
                // Reserved mapping families, more than 8 channels, unknown versions.
                return Err(DecodeError::new("unsupported format"));
            }
        }
        let mss = MediaSourceStream::new(Box::new(file), Default::default());
        let opts = FormatOptions {
            enable_gapless: true,
            ..Default::default()
        };
        let reader = OggReader::try_new(mss, &opts).map_err(map_error)?;
        let (link, params) = OpusLink::find(&reader)?;
        let channels = link.head.channels;
        let pre_skip = u64::from(link.head.pre_skip);
        let start_ts = params.start_ts;
        // The mapper sets the delay to the pre-skip; anything else is a start delay.
        let delayed = params.delay.is_some_and(|d| u64::from(d) != pre_skip);
        let base = start_ts + pre_skip;
        let end = params.n_frames.map(|n| start_ts + n);
        let ch = usize::from(channels);
        let frames = end.map(|e| e.saturating_sub(base));
        let bitrate_kbps = match frames {
            Some(f) if f > 0 && size > 0 => {
                let secs = f as f64 / f64::from(RATE);
                (size as f64 * 8.0 / secs / 1000.0).round() as u32
            }
            _ => 0,
        };
        Ok(OpusDecoder {
            reader,
            link,
            spec: Spec {
                rate: RATE,
                channels: u16::from(channels),
                mask: default_mask(ch),
                bits: 0,
                codec: "Opus".into(),
                bitrate_kbps,
                lossless: false,
            },
            delayed,
            start_ts,
            base,
            end,
            gran: Some(start_ts),
            next: base,
            pcm: vec![0.0; MAX_FRAME * ch],
            pos: 0,
            len: 0,
            eof: false,
        })
    }

    /// Decodes packets until one has samples to deliver; sets `eof` at the end.
    fn decode_next(&mut self) -> Result<(), DecodeError> {
        let ch = usize::from(self.spec.channels);
        let end = self.end.unwrap_or(u64::MAX);
        loop {
            if self.gran.is_some_and(|g| g >= end) {
                self.eof = true;
                return Ok(());
            }
            let packet = match self.reader.next_packet() {
                Ok(p) => p,
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    self.eof = true;
                    return Ok(());
                }
                Err(SymError::ResetRequired) => {
                    self.eof = true;
                    return Ok(());
                }
                Err(e) => return Err(map_error(e)),
            };
            if packet.track_id() != self.link.track_id {
                continue;
            }
            // The packet's full length (the demuxer trims `dur` at the stream's ends).
            let span = packet.dur + u64::from(packet.trim_start) + u64::from(packet.trim_end);
            let Some(n) = self.link.decode(packet.buf(), span, &mut self.pcm) else {
                // Skipped: take the next position from the demuxer, or step over the
                // packet when its timestamps are off.
                self.gran = match self.gran {
                    Some(g) if self.delayed => Some(g + span),
                    _ => None,
                };
                continue;
            };
            if n == 0 {
                continue;
            }
            // Count decoded samples (immune to the demuxer's packet-duration guesses) but
            // follow the demuxer across real discontinuities.
            let ts = match self.gran {
                Some(g) if self.delayed || g.abs_diff(packet.ts) <= 2 * MAX_FRAME as u64 => g,
                _ => packet.ts,
            };
            let after = ts + n as u64;
            self.gran = Some(after);
            let first = ts.max(self.next);
            let last = after.min(end);
            if first >= last {
                continue;
            }
            let (from, to) = ((first - ts) as usize, (last - ts) as usize);
            self.link.reorder(&mut self.pcm[from * ch..to * ch]);
            self.pos = from * ch;
            self.len = to * ch;
            self.next = last;
            return Ok(());
        }
    }
}

impl Decoder for OpusDecoder {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn frames(&self) -> Option<u64> {
        self.end.map(|e| e.saturating_sub(self.base))
    }

    fn seek(&mut self, ms: u64) -> Result<u64, DecodeError> {
        let target = ms.saturating_mul(u64::from(RATE)) / 1000;
        self.pos = 0;
        self.len = 0;
        if let Some(total) = self.frames() {
            if target >= total {
                self.eof = true;
                return Ok(total);
            }
        }
        let goal = self.base + target;
        let from = if self.delayed {
            self.start_ts
        } else {
            goal.saturating_sub(PRE_ROLL).max(self.start_ts)
        };
        match self.reader.seek(
            SeekMode::Accurate,
            SeekTo::TimeStamp {
                ts: from,
                track_id: self.link.track_id,
            },
        ) {
            Ok(_) => {}
            Err(SymError::SeekError(SeekErrorKind::OutOfRange)) => {
                self.eof = true;
                return Ok(self.frames().unwrap_or(target));
            }
            Err(e) => return Err(map_error(e)),
        }
        self.link.dec.reset();
        self.gran = self.delayed.then_some(self.start_ts);
        self.next = goal;
        self.eof = false;
        Ok(target)
    }

    fn read(&mut self, out: &mut [f32]) -> Result<usize, DecodeError> {
        let ch = usize::from(self.spec.channels);
        let want = out.len() / ch * ch;
        let mut written = 0;
        while written < want {
            if self.pos < self.len {
                let n = (self.len - self.pos).min(want - written);
                out[written..written + n].copy_from_slice(&self.pcm[self.pos..self.pos + n]);
                self.pos += n;
                written += n;
                continue;
            }
            if self.eof {
                break;
            }
            self.decode_next()?;
        }
        Ok(written / ch)
    }
}

/// Ogg Opus read from a non-seekable source (internet radio, README §14.1).
pub struct OpusStream {
    reader: OggReader,
    link: OpusLink,
    spec: Spec,
    pcm: Vec<f32>,
    pos: usize,
    len: usize,
    /// Samples of the current link still to drop (its pre-skip).
    skip: usize,
    eof: bool,
    /// `Artist - Title` from the current link's OpusTags; `title_new` = not reported yet.
    title: Option<String>,
    title_new: bool,
}

impl OpusStream {
    /// Reads the headers of the first link and decodes its first packet (the bitrate
    /// estimate comes from it).
    pub fn new(source: Box<dyn MediaSource>) -> Result<OpusStream, DecodeError> {
        let mss = MediaSourceStream::new(source, Default::default());
        let opts = FormatOptions {
            enable_gapless: false,
            ..Default::default()
        };
        let reader = OggReader::try_new(mss, &opts).map_err(map_error)?;
        let (link, _) = OpusLink::find(&reader)?;
        let ch = usize::from(link.head.channels);
        let mut s = OpusStream {
            spec: Spec {
                rate: RATE,
                channels: u16::from(link.head.channels),
                mask: default_mask(ch),
                bits: 0,
                codec: "Opus".into(),
                bitrate_kbps: 0,
                lossless: false,
            },
            skip: usize::from(link.head.pre_skip),
            reader,
            link,
            pcm: vec![0.0; MAX_FRAME * ch],
            pos: 0,
            len: 0,
            eof: false,
            title: None,
            title_new: false,
        };
        s.read_title();
        let Some((bytes, frames)) = s.decode_next()? else {
            return Err(DecodeError::new("no audio data"));
        };
        let kbps = bytes as u64 * 8 * u64::from(RATE) / frames.max(1) as u64 / 1000;
        s.spec.bitrate_kbps = u32::try_from(kbps).unwrap_or(0);
        Ok(s)
    }

    fn read_title(&mut self) {
        let title = comment_title(&mut self.reader);
        if title.is_some() && title != self.title {
            self.title = title;
            self.title_new = true;
        }
    }

    /// The next link of a chained stream: same channel count, new decoder and pre-skip.
    fn relink(&mut self) -> Result<(), DecodeError> {
        let changed = || DecodeError::new("stream format changed");
        let (link, _) = OpusLink::find(&self.reader).map_err(|_| changed())?;
        if u16::from(link.head.channels) != self.spec.channels {
            return Err(changed());
        }
        self.skip = usize::from(link.head.pre_skip);
        self.link = link;
        self.read_title();
        Ok(())
    }

    /// Decodes packets until one has samples to deliver; returns its size in bytes and
    /// decoded frames, `None` at the end (sets `eof`).
    fn decode_next(&mut self) -> Result<Option<(usize, usize)>, DecodeError> {
        let ch = usize::from(self.spec.channels);
        loop {
            let packet = match self.reader.next_packet() {
                Ok(p) => p,
                Err(SymError::ResetRequired) => {
                    self.relink()?;
                    continue;
                }
                Err(SymError::IoError(e)) if is_interrupt(&e) => {
                    return Err(DecodeError::interrupted())
                }
                Err(SymError::IoError(_)) => {
                    self.eof = true;
                    return Ok(None);
                }
                Err(SymError::DecodeError(_)) => continue,
                Err(e) => return Err(map_error(e)),
            };
            if packet.track_id() != self.link.track_id {
                continue;
            }
            let span = packet.dur + u64::from(packet.trim_start) + u64::from(packet.trim_end);
            let Some(n) = self.link.decode(packet.buf(), span, &mut self.pcm) else {
                continue;
            };
            let from = self.skip.min(n);
            self.skip -= from;
            if from >= n {
                continue;
            }
            self.link.reorder(&mut self.pcm[from * ch..n * ch]);
            self.pos = from * ch;
            self.len = n * ch;
            return Ok(Some((packet.buf().len(), n)));
        }
    }
}

impl Decoder for OpusStream {
    fn spec(&self) -> &Spec {
        &self.spec
    }

    fn frames(&self) -> Option<u64> {
        None
    }

    fn seek(&mut self, _ms: u64) -> Result<u64, DecodeError> {
        Err(DecodeError::new("cannot seek"))
    }

    fn read(&mut self, out: &mut [f32]) -> Result<usize, DecodeError> {
        let ch = usize::from(self.spec.channels);
        let want = out.len() / ch * ch;
        let mut written = 0;
        while written < want {
            if self.pos < self.len {
                let n = (self.len - self.pos).min(want - written);
                out[written..written + n].copy_from_slice(&self.pcm[self.pos..self.pos + n]);
                self.pos += n;
                written += n;
                continue;
            }
            if self.eof {
                break;
            }
            match self.decode_next() {
                Ok(_) => {}
                // Deliver what was decoded; the error comes again on the next call.
                Err(e) if e.is_interrupted() && written > 0 => break,
                Err(e) => return Err(e),
            }
        }
        Ok(written / ch)
    }

    fn take_stream_meta(&mut self) -> Option<StreamMeta> {
        if !self.title_new {
            return None;
        }
        self.title_new = false;
        Some(StreamMeta {
            name: None,
            title: self.title.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(channels: u8, family: u8, table: &[u8]) -> Vec<u8> {
        let mut h = b"OpusHead".to_vec();
        h.extend_from_slice(&[1, channels]);
        h.extend_from_slice(&312u16.to_le_bytes());
        h.extend_from_slice(&44_100u32.to_le_bytes());
        h.extend_from_slice(&(-256i16).to_le_bytes());
        h.push(family);
        h.extend_from_slice(table);
        h
    }

    #[test]
    fn heads_parse() {
        let h = OpusHead::parse(&head(2, 0, &[])).expect("stereo");
        assert_eq!(
            (h.channels, h.pre_skip, h.input_rate, h.gain_q8),
            (2, 312, 44_100, -256)
        );
        assert_eq!((h.streams, h.coupled, h.mapping), (1, 1, vec![0, 1]));
        let h = OpusHead::parse(&head(6, 1, &[4, 2, 0, 4, 1, 2, 3, 5])).expect("5.1");
        assert_eq!((h.streams, h.coupled), (4, 2));
        assert_eq!(h.mapping, vec![0, 4, 1, 2, 3, 5]);
        // Family 0 is mono/stereo only; reserved families, short tables, bad versions.
        assert!(OpusHead::parse(&head(3, 0, &[])).is_none());
        assert!(OpusHead::parse(&head(2, 255, &[2, 0, 0, 1])).is_none());
        assert!(OpusHead::parse(&head(6, 1, &[4, 2, 0])).is_none());
        assert!(OpusHead::parse(&head(2, 1, &[1, 2, 0, 1])).is_none());
        let mut v2 = head(2, 0, &[]);
        v2[8] = 0x10;
        assert!(OpusHead::parse(&v2).is_none());
        assert!(OpusHead::parse(b"OpusHead").is_none());
    }

    #[test]
    fn wave_order_moves_centre_and_lfe() {
        // Vorbis 5.1: FL FC FR RL RR LFE → WAVE: FL FR FC LFE BL BR.
        let vorbis = ["FL", "FC", "FR", "RL", "RR", "LFE"];
        let wave: Vec<&str> = wave_order(6)
            .expect("5.1")
            .iter()
            .map(|&i| vorbis[i])
            .collect();
        assert_eq!(wave, ["FL", "FR", "FC", "LFE", "RL", "RR"]);
        // 7.1: FL FC FR SL SR RL RR LFE → FL FR FC LFE BL BR SL SR.
        let vorbis = ["FL", "FC", "FR", "SL", "SR", "RL", "RR", "LFE"];
        let wave: Vec<&str> = wave_order(8)
            .expect("7.1")
            .iter()
            .map(|&i| vorbis[i])
            .collect();
        assert_eq!(wave, ["FL", "FR", "FC", "LFE", "RL", "RR", "SL", "SR"]);
        assert!(wave_order(2).is_none() && wave_order(4).is_none());
        for n in 1..=8 {
            if let Some(o) = wave_order(n) {
                let mut sorted = o.to_vec();
                sorted.sort_unstable();
                assert_eq!(sorted, (0..n).collect::<Vec<_>>());
            }
        }
    }
}

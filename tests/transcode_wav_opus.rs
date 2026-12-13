//! WAV and Ogg Opus writers (`transcode::{wav, opus}`), read back through
//! `decoder::open` the way the player opens files: WAV integer formats are bit exact and
//! float exact; Opus keeps the exact 48 kHz length (pre-skip and end trimming), the
//! timing (no offset after the pre-skip), the tone quality and the channel order.

use lorem::audio::decoder::{self, opus::OpusHead, Decoder};
use lorem::audio::dsp::analysis::{channel, sine, tone_amplitude, white_noise};
use lorem::audio::fixtures::sweep;
use lorem::transcode::ogg::crc32;
use lorem::transcode::opus::OpusFileEncoder;
use lorem::transcode::quantize::Quantizer;
use lorem::transcode::wav::{WavFormat, WavWriter};
use lorem::transcode::{Encoder, PcmSpec, TranscodeError};
use std::path::{Path, PathBuf};

/// A temporary folder removed again when the test ends.
struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Temp {
        let d =
            std::env::temp_dir().join(format!("lorem-transcode-wo-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).expect("temp dir");
        Temp(d)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn spec(rate: u32, channels: u16) -> PcmSpec {
    PcmSpec {
        rate,
        channels,
        mask: 0,
    }
}

fn read_all(d: &mut dyn Decoder) -> Vec<f32> {
    let ch = usize::from(d.spec().channels);
    let mut out = Vec::new();
    let mut buf = vec![0.0f32; 2048 * ch];
    loop {
        let n = d.read(&mut buf).expect("read");
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n * ch]);
    }
    out
}

fn write_all(mut enc: Box<dyn Encoder>, samples: &[f32], chunk: usize) {
    for c in samples.chunks(chunk) {
        enc.write(c).expect("write");
    }
    enc.finish().expect("finish");
}

#[test]
fn wav_formats_round_trip() {
    let t = Temp::new("wav");
    let frames = 3001;
    for ch in [1u16, 2, 6] {
        let input = sweep(44_100, ch, frames, 0.95);
        for (format, bits) in [
            (WavFormat::Pcm16, 16u16),
            (WavFormat::Pcm24, 24),
            (WavFormat::Pcm32, 32),
            (WavFormat::Float32, 32),
        ] {
            let path = t.path(&format!("{ch}-{format:?}.wav"));
            let enc = WavWriter::create(&path, spec(44_100, ch), format, false).unwrap();
            write_all(Box::new(enc), &input, 1000 * usize::from(ch));
            let mut d = decoder::open(&path).unwrap();
            assert_eq!(d.spec().channels, ch);
            assert_eq!(d.spec().rate, 44_100);
            assert_eq!(d.spec().bits, bits, "{format:?}");
            if ch == 6 {
                assert_eq!(d.spec().mask, 0x3F, "5.1 speaker mask");
            }
            assert_eq!(d.frames(), Some(frames as u64));
            let out = read_all(d.as_mut());
            assert_eq!(out.len(), input.len());
            match format {
                WavFormat::Float32 => assert!(out == input, "float is exact"),
                _ => {
                    let mut q = Quantizer::new(bits, false);
                    let full = 2f64.powi(i32::from(bits) - 1);
                    for (i, (x, y)) in input.iter().zip(&out).enumerate() {
                        let want = (f64::from(q.quantize(*x)) / full) as f32;
                        assert_eq!(*y, want, "{ch} ch {format:?} sample {i}");
                    }
                }
            }
        }
    }
}

/// Pages of an Ogg stream: (flags, granule, sequence, packets completed on the page).
fn ogg_pages(data: &[u8]) -> Vec<(u8, u64, u32, Vec<Vec<u8>>)> {
    let mut pages = Vec::new();
    let mut pos = 0;
    let mut partial: Vec<u8> = Vec::new();
    let mut serial = None;
    while pos < data.len() {
        assert_eq!(&data[pos..pos + 4], b"OggS");
        let segments = usize::from(data[pos + 26]);
        let lacing = &data[pos + 27..pos + 27 + segments];
        let body_len: usize = lacing.iter().map(|&l| usize::from(l)).sum();
        let end = pos + 27 + segments + body_len;
        let mut page = data[pos..end].to_vec();
        let stored = u32::from_le_bytes(page[22..26].try_into().unwrap());
        page[22..26].fill(0);
        assert_eq!(crc32(&page), stored, "page CRC");
        let s = u32::from_le_bytes(data[pos + 14..pos + 18].try_into().unwrap());
        assert_eq!(*serial.get_or_insert(s), s, "one serial number");
        let mut packets = Vec::new();
        let mut body = &data[pos + 27 + segments..end];
        for &l in lacing {
            partial.extend_from_slice(&body[..usize::from(l)]);
            body = &body[usize::from(l)..];
            if l < 255 {
                packets.push(std::mem::take(&mut partial));
            }
        }
        pages.push((
            data[pos + 5],
            u64::from_le_bytes(data[pos + 6..pos + 14].try_into().unwrap()),
            u32::from_le_bytes(data[pos + 18..pos + 22].try_into().unwrap()),
            packets,
        ));
        pos = end;
    }
    pages
}

/// The lag (within ±`range`) that best aligns `decoded` to `reference`, and the SNR in
/// dB at that lag, measured away from the edges. For a periodic reference keep `range`
/// below half a period: lags a whole period apart are indistinguishable.
fn aligned_snr(reference: &[f32], decoded: &[f32], range: isize) -> (isize, f64) {
    let n = reference.len().min(decoded.len());
    let (from, to) = (n / 10, n - n / 10);
    let mut best = (0isize, f64::MIN);
    for lag in -range..=range {
        let corr: f64 = (from..to)
            .map(|i| f64::from(reference[i]) * f64::from(decoded[(i as isize + lag) as usize]))
            .sum();
        if corr > best.1 {
            best = (lag, corr);
        }
    }
    let lag = best.0;
    let (mut signal, mut noise) = (0.0f64, 0.0f64);
    for i in from..to {
        let r = f64::from(reference[i]);
        let d = f64::from(decoded[(i as isize + lag) as usize]);
        signal += r * r;
        noise += (r - d) * (r - d);
    }
    (lag, 10.0 * (signal / noise.max(1e-30)).log10())
}

fn encode_opus(path: &Path, spec: PcmSpec, kbps: u32, samples: &[f32]) {
    let enc = OpusFileEncoder::create(path, spec, kbps, 10).unwrap();
    write_all(Box::new(enc), samples, 777 * usize::from(spec.channels));
}

#[test]
fn opus_48k_sine_keeps_length_timing_and_quality() {
    let t = Temp::new("opus48");
    let path = t.path("sine.opus");
    let input = sine(1000.0, 48_000, 1.0, 0.5, 2);
    encode_opus(&path, spec(48_000, 2), 128, &input);
    let mut d = decoder::open(&path).unwrap();
    assert_eq!((d.spec().rate, d.spec().channels), (48_000, 2));
    assert_eq!(d.spec().codec, "Opus");
    assert_eq!(d.frames(), Some(48_000));
    let out = read_all(d.as_mut());
    assert_eq!(out.len(), input.len(), "decoded length");
    // 1 kHz repeats every 48 samples: search ±20.
    let (lag, snr) = aligned_snr(&channel(&input, 2, 0), &channel(&out, 2, 0), 20);
    assert_eq!(lag, 0);
    assert!(snr > 25.0, "SNR {snr:.1} dB");
    let (_, snr_right) = aligned_snr(&channel(&input, 2, 1), &channel(&out, 2, 1), 0);
    assert!(snr_right > 25.0, "right SNR {snr_right:.1} dB");
    // A sweep is not periodic: the pre-skip removes the encoder delay exactly.
    let path = t.path("sweep.opus");
    let input = sweep(48_000, 2, 30_000, 0.5);
    encode_opus(&path, spec(48_000, 2), 128, &input);
    let out = read_all(decoder::open(&path).unwrap().as_mut());
    assert_eq!(out.len(), input.len());
    let (lag, snr) = aligned_snr(&channel(&input, 2, 0), &channel(&out, 2, 0), 480);
    assert_eq!(lag, 0, "timing");
    assert!(snr > 15.0, "sweep SNR {snr:.1} dB");
}

#[test]
fn opus_resamples_44k1_input_to_the_exact_length() {
    let t = Temp::new("opus441");
    let path = t.path("sine.opus");
    let frames = 44_100 + 77;
    let input = sine(1000.0, 44_100, frames as f32 / 44_100.0, 0.5, 2);
    assert_eq!(input.len(), frames * 2);
    encode_opus(&path, spec(44_100, 2), 128, &input);
    // round(44 177 · 48 000 / 44 100) = round(48 083.8)
    let expected = 48_084;
    let mut d = decoder::open(&path).unwrap();
    assert_eq!(d.frames(), Some(expected));
    let out = read_all(d.as_mut());
    assert_eq!(out.len(), expected as usize * 2);
    let ideal = sine(1000.0, 48_000, expected as f32 / 48_000.0, 0.5, 1);
    let (lag, snr) = aligned_snr(&ideal, &channel(&out, 2, 0), 20);
    assert_eq!(lag, 0);
    assert!(snr > 25.0, "SNR {snr:.1} dB");
    // Timing through the resampler, with a sweep computed directly at 48 kHz.
    let path = t.path("sweep.opus");
    encode_opus(&path, spec(44_100, 1), 128, &sweep(44_100, 1, 44_100, 0.5));
    let out = read_all(decoder::open(&path).unwrap().as_mut());
    assert_eq!(out.len(), 48_000);
    let (lag, snr) = aligned_snr(&sweep(48_000, 1, 48_000, 0.5), &out, 480);
    assert_eq!(lag, 0, "resampling keeps the timing");
    assert!(snr > 15.0, "sweep SNR {snr:.1} dB");
    // OpusHead states the original rate.
    let data = std::fs::read(&path).unwrap();
    let pages = ogg_pages(&data);
    let head = OpusHead::parse(&pages[0].3[0]).unwrap();
    assert_eq!(head.input_rate, 44_100);
}

#[test]
fn opus_six_channels_keep_their_order() {
    let t = Temp::new("opus51");
    let path = t.path("51.opus");
    // WAVE order FL FR FC LFE BL BR, a different tone in each (a low one for the LFE).
    let freqs = [400.0f32, 600.0, 800.0, 60.0, 1000.0, 1200.0];
    let frames = 48_000;
    let input: Vec<f32> = (0..frames)
        .flat_map(|i| freqs.map(|f| 0.3 * (std::f32::consts::TAU * f * i as f32 / 48_000.0).sin()))
        .collect();
    encode_opus(&path, spec(48_000, 6), 320, &input);
    let mut d = decoder::open(&path).unwrap();
    assert_eq!(d.spec().channels, 6);
    let out = read_all(d.as_mut());
    assert_eq!(out.len(), input.len());
    for (c, &f) in freqs.iter().enumerate() {
        let x = channel(&out, 6, c);
        let mid = &x[4800..43_200];
        let own = tone_amplitude(mid, 48_000.0, f);
        assert!((own - 0.3).abs() < 0.06, "channel {c}: {own} at {f} Hz");
        for (o, &g) in freqs.iter().enumerate() {
            if o != c {
                let other = tone_amplitude(mid, 48_000.0, g);
                assert!(
                    other < 0.05,
                    "channel {c} carries channel {o}'s tone: {other}"
                );
            }
        }
    }
    let data = std::fs::read(&path).unwrap();
    let head = OpusHead::parse(&ogg_pages(&data)[0].3[0]).unwrap();
    assert_eq!((head.family, head.channels), (1, 6));
    assert_eq!(head.streams + head.coupled, 6);
}

#[test]
fn opus_stream_structure() {
    let t = Temp::new("opushead");
    for (ch, frames) in [(1u16, 30_000usize), (2, 100_000), (3, 5_000)] {
        let path = t.path(&format!("{ch}.opus"));
        let input = sweep(48_000, ch, frames, 0.5);
        encode_opus(&path, spec(48_000, ch), 96, &input);
        let data = std::fs::read(&path).unwrap();
        let pages = ogg_pages(&data);
        // Page 0: OpusHead alone, beginning of stream, granule 0.
        assert_eq!(pages[0].0, 0x02);
        assert_eq!((pages[0].1, pages[0].2), (0, 0));
        assert_eq!(pages[0].3.len(), 1);
        let raw = &pages[0].3[0];
        assert_eq!(&raw[..8], b"OpusHead");
        assert_eq!(raw[8], 1, "version");
        let head = OpusHead::parse(raw).unwrap();
        assert_eq!(head.channels, ch as u8);
        assert_eq!(head.gain_q8, 0);
        assert_eq!(head.input_rate, 48_000);
        assert_eq!(head.family, u8::from(ch > 2));
        assert_eq!(raw.len(), if ch > 2 { 21 + usize::from(ch) } else { 19 });
        let mut probe = lorem::sys::opus::MsEncoder::new(48_000, ch as u8).unwrap();
        assert_eq!(u32::from(head.pre_skip), probe.lookahead().unwrap());
        // Page 1: OpusTags alone.
        assert_eq!((pages[1].0, pages[1].1, pages[1].2), (0, 0, 1));
        let tags = &pages[1].3[0];
        assert_eq!(pages[1].3.len(), 1);
        assert_eq!(&tags[..8], b"OpusTags");
        assert_eq!(&tags[8..], b"\x05\0\0\0Lorem\0\0\0\0");
        // Audio: 20 ms packets, rising granule positions, the last page trims the end.
        let audio = &pages[2..];
        let packets: Vec<&Vec<u8>> = audio.iter().flat_map(|p| &p.3).collect();
        let pre_skip = usize::from(head.pre_skip);
        assert_eq!(packets.len(), (frames + pre_skip).div_ceil(960));
        for p in &packets {
            assert_eq!(lorem::sys::opus::packet_samples(p, 48_000), Ok(960));
        }
        let mut done = 0u64;
        for (k, page) in audio.iter().enumerate() {
            assert_eq!(page.2 as usize, k + 2, "sequence");
            done += page.3.len() as u64 * 960;
            let last = k + 1 == audio.len();
            assert_eq!(page.0, if last { 0x04 } else { 0 });
            if last {
                assert_eq!(page.1, (pre_skip + frames) as u64);
            } else {
                assert_eq!(page.1, done);
            }
            assert!(page.1 <= done && done - page.1 < 960);
        }
        let mut d = decoder::open(&path).unwrap();
        assert_eq!(read_all(d.as_mut()).len(), input.len());
    }
}

#[test]
fn opus_short_and_odd_lengths() {
    let t = Temp::new("opusshort");
    let input = sweep(48_000, 1, 3000, 0.5);
    for frames in [0usize, 1, 100, 647, 648, 649, 959, 960, 961, 1272, 2000] {
        let path = t.path(&format!("{frames}.opus"));
        encode_opus(&path, spec(48_000, 1), 64, &input[..frames]);
        let mut d = decoder::open(&path).unwrap();
        assert_eq!(read_all(d.as_mut()).len(), frames, "{frames} frames");
    }
    // Odd input rates and lengths: always round(frames · 48 000 / rate).
    for (rate, frames) in [
        (8_000u32, 1234usize),
        (22_050, 999),
        (96_000, 4321),
        (192_000, 10_001),
    ] {
        let path = t.path(&format!("{rate}.opus"));
        let input = sweep(rate, 2, frames, 0.5);
        encode_opus(&path, spec(rate, 2), 64, &input);
        let want = (frames as u64 * 48_000 + u64::from(rate) / 2) / u64::from(rate);
        let mut d = decoder::open(&path).unwrap();
        assert_eq!(read_all(d.as_mut()).len() as u64, want * 2, "{rate} Hz");
    }
}

#[test]
fn opus_low_bitrate_pages_stay_short() {
    let t = Temp::new("opuslow");
    let path = t.path("low.opus");
    let input = white_noise(48_000 * 5, 0.3, 8);
    encode_opus(&path, spec(48_000, 1), 6, &input);
    let data = std::fs::read(&path).unwrap();
    let pages = ogg_pages(&data);
    for w in pages[2..].windows(2) {
        assert!(w[1].1 - w[0].1 <= 48_000, "pages span at most a second");
    }
    // About 6 kbps: 5 s in roughly 3.75 kB (plus headers and page overhead).
    assert!(data.len() < 6_000, "{} bytes", data.len());
}

#[test]
fn opus_rejects_unsupported_input() {
    let t = Temp::new("opusbad");
    let p = t.path("x.opus");
    for (s, kbps) in [
        (spec(48_000, 0), 96u32),
        (spec(48_000, 9), 96),
        (spec(4_000, 2), 96),
        (spec(1_000_000, 2), 96),
        (spec(48_000, 2), 0),
    ] {
        assert!(
            matches!(
                OpusFileEncoder::create(&p, s, kbps, 5),
                Err(TranscodeError::Unsupported(_))
            ),
            "{s:?} {kbps}"
        );
    }
    let mut enc = OpusFileEncoder::create(&p, spec(48_000, 2), 96, 99).unwrap();
    assert!(matches!(
        enc.write(&[0.0; 3]),
        Err(TranscodeError::Encoder(_))
    ));
    enc.write(&[f32::NAN; 200]).unwrap();
    let wild: Vec<f32> = (0..2000)
        .map(|i| [f32::INFINITY, f32::NEG_INFINITY, 1e30, -3.0][i % 4])
        .collect();
    enc.write(&wild).unwrap();
    Box::new(enc).finish().unwrap();
    let mut d = decoder::open(&p).unwrap();
    let out = read_all(d.as_mut());
    assert_eq!(out.len(), 2200);
    assert!(out.iter().all(|v| v.is_finite() && v.abs() < 4.0));
}

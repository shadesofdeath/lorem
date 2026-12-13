//! Format tests (README §9, §20.1 "her decoder: fixture'dan çözme + süre + seek",
//! "DSD→PCM (1 kHz sinüs → Goertzel ile frekans ve seviye)"): every format through
//! `decoder::open` — codec name, rate, channels, duration, sample-exact seeking for
//! lossless formats and close seeking for lossy ones, MP3 gapless trimming, the Media
//! Foundation fallback and HE-AAC routing, DSD → PCM, DSD tags and short errors for
//! damaged files. Encoded files come from the Media Foundation encoders
//! (`fixtures_mf`); a missing encoder skips its test with the reason (README §23
//! rule 6).

use lofty::config::WriteOptions;
use lofty::id3::v2::{Frame, FrameId, Id3v2Tag, TextInformationFrame};
use lofty::tag::TagExt;
use lofty::TextEncoding;
use lorem::audio::decoder::dsd::{write_dff, DffInfoText};
use lorem::audio::decoder::sym::SymphoniaDecoder;
use lorem::audio::decoder::{self, Decoder};
use lorem::audio::dsp::analysis::{channel, goertzel_power, rms};
use lorem::audio::fixtures::{quantize, Pcm};
use lorem::audio::fixtures_mf::{self as fx, Encoded};
use std::path::{Path, PathBuf};

struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("lorem-formats-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        Temp(dir)
    }

    fn path(&self, file: &str) -> PathBuf {
        self.0.join(file)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const RATE: u32 = 44_100;
/// 2.04 s: whole ALAC packets (4096), WMA packets (2048) and AAC frames (1024), so the
/// encoders have nothing to pad.
const FRAMES: usize = 22 * 4096;

/// Encodes the test signal (stereo, 44.1 kHz); `None` after printing why when this
/// machine has no such encoder.
fn encoded(tmp: &Temp, format: Encoded, pcm: Pcm) -> Option<(PathBuf, Vec<f32>)> {
    let ext = Path::new(format.file_name()).extension()?.to_str()?;
    let path = tmp.path(&format!("{format:?}-{pcm:?}.{ext}"));
    let signal = fx::test_signal(RATE, 2, FRAMES);
    match fx::write_encoded(&path, format, RATE, 2, pcm, &signal) {
        Ok(()) => Some((path, signal)),
        Err(e) => {
            println!("skipped: {e}");
            None
        }
    }
}

fn read_all(d: &mut dyn Decoder, chunk_frames: usize) -> Vec<f32> {
    let ch = usize::from(d.spec().channels);
    let mut out = Vec::new();
    let mut buf = vec![0.0f32; chunk_frames * ch];
    loop {
        let n = d.read(&mut buf).expect("read");
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n * ch]);
    }
    out
}

fn read_frames(d: &mut dyn Decoder, frames: usize) -> Vec<f32> {
    let ch = usize::from(d.spec().channels);
    let mut out = vec![0.0f32; frames * ch];
    let mut at = 0;
    while at < out.len() {
        let n = d.read(&mut out[at..]).expect("read");
        if n == 0 {
            break;
        }
        at += n * ch;
    }
    out.truncate(at);
    out
}

/// Decoded samples equal the input as stored at `pcm` depth.
fn assert_exact(got: &[f32], want: &[f32], pcm: Pcm, what: &str) {
    assert_eq!(got.len(), want.len(), "{what}: sample count");
    let bad = got
        .iter()
        .zip(want)
        .position(|(g, w)| (g - quantize(*w, pcm)).abs() > 1e-7);
    assert_eq!(bad, None, "{what}: first differing sample");
}

/// Marker offset of the audio read after seeking to `ms` (before the marker), placed
/// at the frame position the decoder reported.
fn offset_after_seek(d: &mut dyn Decoder, ms: u64) -> (u64, Option<i64>) {
    let ch = usize::from(d.spec().channels);
    let rate = d.spec().rate;
    let at = d.seek(ms).expect("seek");
    let tail = read_frames(d, rate as usize / 2);
    let mut placed = vec![0.0f32; at as usize * ch];
    placed.extend_from_slice(&tail);
    (at, fx::marker_offset(&placed, ch, rate, 3000))
}

/// FLAC and ALAC: bit exact, exact length, sample-exact seeking.
fn check_lossless(format: Encoded, codec: &str) {
    let tmp = Temp::new(codec);
    for pcm in [Pcm::I16, Pcm::I24] {
        let Some((path, signal)) = encoded(&tmp, format, pcm) else {
            return;
        };
        let what = format!("{codec} {pcm:?}");
        let mut d = decoder::open(&path).expect(&what);
        let spec = d.spec().clone();
        assert_eq!(spec.codec, codec, "{what}");
        assert_eq!((spec.rate, spec.channels), (RATE, 2), "{what}");
        let bits = if pcm == Pcm::I24 { 24 } else { 16 };
        assert_eq!(spec.bits, bits, "{what}");
        assert!(spec.lossless, "{what}");
        // Media Foundation's MP4 writer stores the media duration one frame short of
        // the sample table; the decoded length is exact either way.
        let frames = d.frames().expect("length");
        assert!(
            frames.abs_diff(FRAMES as u64) <= 1,
            "{what}: {frames} frames"
        );
        assert_eq!(
            d.duration_ms(),
            Some(FRAMES as u64 * 1000 / u64::from(RATE))
        );
        let all = read_all(&mut *d, 1000);
        assert_exact(&all, &signal, pcm, &what);
        for ms in [1500u64, 250, 0, 731] {
            let at = d.seek(ms).expect("seek");
            assert_eq!(at, ms * u64::from(RATE) / 1000, "{what} seek {ms}");
            let got = read_frames(&mut *d, 3000);
            let from = at as usize * 2;
            let want = &signal[from..(from + 6000).min(signal.len())];
            assert_exact(&got, want, pcm, &format!("{what} after seek to {ms} ms"));
        }
        assert_eq!(d.seek(60_000).expect("seek past the end"), frames, "{what}");
        assert!(
            read_frames(&mut *d, 100).is_empty(),
            "{what}: data past the end"
        );
    }
}

#[test]
fn flac_decodes_exactly_and_seeks_to_the_sample() {
    check_lossless(Encoded::Flac, "FLAC");
}

#[test]
fn alac_decodes_exactly_and_seeks_to_the_sample() {
    check_lossless(Encoded::Alac, "ALAC");
}

/// Lossy formats: right stream properties, the tone at its level, the marker where it
/// belongs (`offset` ± `slack` frames), the length within `len_slack` frames and
/// seeking that lands where it says it does.
fn check_lossy(format: Encoded, codec: &str, offset: i64, slack: i64, len_slack: u64) {
    let tmp = Temp::new(codec);
    let Some((path, _)) = encoded(&tmp, format, Pcm::I16) else {
        return;
    };
    let mut d = decoder::open(&path).expect(codec);
    let spec = d.spec().clone();
    assert_eq!(spec.codec, codec);
    assert_eq!(
        (spec.rate, spec.channels, spec.bits),
        (RATE, 2, 0),
        "{codec}"
    );
    assert!(!spec.lossless, "{codec}");
    assert!(spec.bitrate_kbps > 0, "{codec}: bit rate");
    let frames = d.frames().expect("length");
    assert!(
        frames.abs_diff(FRAMES as u64) <= len_slack,
        "{codec}: {frames} frames for {FRAMES}"
    );
    let all = read_all(&mut *d, 1000);
    let decoded = (all.len() / 2) as u64;
    assert!(
        decoded.abs_diff(frames) <= len_slack,
        "{codec}: decoded {decoded} frames, length says {frames}"
    );
    // The tone at 0.5 (±1 dB), measured away from the marker.
    let left = channel(&all, 2, 0);
    let x = &left[RATE as usize / 2..RATE as usize * 3 / 2];
    let level = (2.0 * goertzel_power(x, RATE as f32, 1000.0)).sqrt();
    let db = 20.0 * (level / 0.5).log10();
    assert!(db.abs() < 1.0, "{codec}: tone level off by {db:.2} dB");
    let lag = fx::marker_offset(&all, 2, RATE, 3000).expect("marker");
    assert!(
        (lag - offset).abs() <= slack,
        "{codec}: marker offset {lag}, expected {offset}"
    );
    // Seeking: the marker stays where the reported position says.
    for ms in [100u64, 200, 0] {
        let (at, after) = offset_after_seek(&mut *d, ms);
        let target = ms * u64::from(RATE) / 1000;
        assert!(
            at.abs_diff(target) <= 2048,
            "{codec}: seek to {ms} ms reached frame {at}"
        );
        let after = after.expect("marker after seek");
        assert!(
            (after - lag).abs() <= 2,
            "{codec}: after seeking to {ms} ms the marker moved from {lag} to {after}"
        );
    }
    // Past the end: the position is the end and nothing is left.
    assert_eq!(
        d.seek(60_000).expect("seek past the end"),
        frames,
        "{codec}"
    );
    assert!(
        read_frames(&mut *d, 100).is_empty(),
        "{codec}: data past the end"
    );
}

#[test]
fn aac_lc_decodes_with_symphonia() {
    let tmp = Temp::new("aac-route");
    if let Some((path, _)) = encoded(&tmp, Encoded::Aac, Pcm::I16) {
        let d = SymphoniaDecoder::open(&path).expect("Symphonia opens AAC-LC in MP4");
        assert!(!d.is_he_aac());
    }
    check_lossy(Encoded::Aac, "AAC", 0, 2, 1024);
}

#[test]
fn mp3_decodes_gapless() {
    // The Media Foundation encoder stores delay and length only in iTunSMPB: priming
    // and padding are removed, so length and timing match the input exactly.
    check_lossy(Encoded::Mp3, "MP3", 0, 0, 0);
}

#[test]
fn wma_falls_back_to_media_foundation() {
    let tmp = Temp::new("wma-route");
    if let Some((path, _)) = encoded(&tmp, Encoded::Wma, Pcm::I16) {
        let e = SymphoniaDecoder::open(&path)
            .err()
            .expect("Symphonia has no WMA");
        assert!(e.0.len() < 40, "{e}");
    }
    check_lossy(Encoded::Wma, "WMA", 0, 2, 2048);
}

#[test]
fn he_aac_goes_to_media_foundation() {
    let tmp = Temp::new("he-aac");
    let Some((path, _)) = encoded(&tmp, Encoded::HeAac, Pcm::I16) else {
        return;
    };
    let sym = SymphoniaDecoder::open(&path).expect("Symphonia probes HE-AAC");
    assert!(sym.is_he_aac(), "AudioSpecificConfig signals SBR");
    drop(sym);
    let mut d = decoder::open(&path).expect("open");
    let spec = d.spec().clone();
    assert_eq!(spec.codec, "HE-AAC");
    // SBR decoded: full output rate, not the 22.05 kHz core.
    assert_eq!((spec.rate, spec.channels, spec.lossless), (RATE, 2, false));
    let frames = d.frames().expect("length");
    // The encoder pads to whole 2048-frame HE-AAC frames and stores no priming info.
    assert!(
        frames >= FRAMES as u64 && frames <= FRAMES as u64 + 2 * 2048,
        "{frames} frames for {FRAMES}"
    );
    let all = read_all(&mut *d, 1000);
    let left = channel(&all, 2, 0);
    let x = &left[RATE as usize / 2..RATE as usize * 3 / 2];
    let level = (2.0 * goertzel_power(x, RATE as f32, 1000.0)).sqrt();
    assert!(
        (20.0 * (level / 0.5).log10()).abs() < 1.5,
        "tone level {level}"
    );
    let lag = fx::marker_offset(&all, 2, RATE, 3000).expect("marker");
    assert!((0..=2048).contains(&lag), "marker offset {lag}");
    let (at, after) = offset_after_seek(&mut *d, 150);
    assert!(
        at.abs_diff(150 * u64::from(RATE) / 1000) <= 2048,
        "seek reached {at}"
    );
    let after = after.expect("marker after seek");
    assert!(
        (after - lag).abs() <= 2,
        "marker moved from {lag} to {after}"
    );
}

fn db(power_ratio: f32) -> f32 {
    10.0 * power_ratio.max(1e-20).log10()
}

/// README §20.1: the 1 kHz test tone comes out at 1 kHz, −6 dB (0.25), clean.
fn check_dsd_tone(pcm: &[f32], rate: u32, what: &str) {
    let x = &pcm[rate as usize / 50..]; // 20 ms filter start-up
    let p1 = goertzel_power(x, rate as f32, 1000.0);
    let level = db(p1 / (0.25 * 0.25 / 2.0));
    assert!(
        level.abs() < 1.0,
        "{what}: 1 kHz level off by {level:.2} dB"
    );
    for f in [500.0, 2000.0, 3000.0, 5000.0] {
        let p = goertzel_power(x, rate as f32, f);
        assert!(db(p / p1) < -70.0, "{what}: {f} Hz at {:.1} dB", db(p / p1));
    }
    let residual = rms(x).powi(2) - p1;
    assert!(
        db(residual / p1) < -50.0,
        "{what}: residual {:.1} dB",
        db(residual / p1)
    );
}

#[test]
fn dsd_to_pcm_through_the_decoder() {
    let tmp = Temp::new("dsd");
    let dsf = tmp.path("tone.dsf");
    fx::write_dsf_tone(&dsf, 2_822_400, 2, 0.5, None).expect("dsf");
    let mut d = decoder::open(&dsf).expect("dsf");
    let spec = d.spec().clone();
    assert_eq!(spec.codec, "DSD64");
    assert_eq!((spec.rate, spec.channels, spec.bits), (88_200, 2, 24));
    assert!(spec.lossless);
    assert_eq!(spec.bitrate_kbps, 5644);
    assert_eq!(d.frames(), Some(44_100));
    assert_eq!(d.duration_ms(), Some(500));
    let all = read_all(&mut *d, 999);
    assert_eq!(all.len(), 2 * 44_100);
    check_dsd_tone(&channel(&all, 2, 0), 88_200, "DSF left");
    check_dsd_tone(&channel(&all, 2, 1), 88_200, "DSF right");
    // Seeking is sample exact: identical to the continuous decode.
    for ms in [250u64, 3, 0, 499] {
        let at = d.seek(ms).expect("seek");
        assert_eq!(at, ms * 88_200 / 1000);
        let rest = read_all(&mut *d, 777);
        assert!(
            rest == all[at as usize * 2..],
            "seek to {ms} ms differs from continuous decoding"
        );
    }

    // DSDIFF, DSD128 mono and DSD256 (176.4 kHz out).
    let dff = tmp.path("tone128.dff");
    fx::write_dff_tone(&dff, 5_644_800, 1, 0.25, DffInfoText::default()).expect("dff");
    let mut d = decoder::open(&dff).expect("dff");
    assert_eq!(
        (d.spec().codec.as_str(), d.spec().rate, d.spec().channels),
        ("DSD128", 88_200, 1)
    );
    assert_eq!(d.frames(), Some(22_050));
    check_dsd_tone(&read_all(&mut *d, 4096), 88_200, "DFF DSD128");
    let dsf256 = tmp.path("tone256.dsf");
    fx::write_dsf_tone(&dsf256, 11_289_600, 1, 0.1, None).expect("dsf256");
    let mut d = decoder::open(&dsf256).expect("dsd256");
    assert_eq!(
        (d.spec().codec.as_str(), d.spec().rate),
        ("DSD256", 176_400)
    );
    assert_eq!(d.frames(), Some(17_640));
    check_dsd_tone(&read_all(&mut *d, 4096), 176_400, "DSF DSD256");
}

/// Raw ID3v2.4 tag with title, artist and album.
fn id3(title: &str, artist: &str, album: &str) -> Vec<u8> {
    let mut tag = Id3v2Tag::new();
    for (id, v) in [("TIT2", title), ("TPE1", artist), ("TALB", album)] {
        tag.insert(Frame::Text(TextInformationFrame::new(
            FrameId::new(id.to_string()).expect("id"),
            TextEncoding::UTF8,
            v.into(),
        )));
    }
    let mut out = Vec::new();
    tag.dump_to(&mut out, WriteOptions::new()).expect("dump");
    out
}

#[test]
fn dsd_tags_round_trip() {
    use lorem::tags::read::read;
    let tmp = Temp::new("dsd-tags");
    let dsf = tmp.path("tagged.dsf");
    let tag = id3("Kuzey Işığı", "Ada Sarı", "Gece Albümü");
    fx::write_dsf_tone(&dsf, 2_822_400, 2, 0.1, Some(&tag)).expect("dsf");
    let t = read(&dsf).expect("read dsf");
    assert_eq!(
        (t.title.as_str(), t.artist.as_str(), t.album.as_str()),
        ("Kuzey Işığı", "Ada Sarı", "Gece Albümü")
    );
    assert_eq!(
        (t.codec.as_str(), t.samplerate, t.channels),
        ("DSD", 2_822_400, 2)
    );
    assert_eq!(t.duration_ms, 100);
    // The tag does not disturb decoding.
    let mut d = decoder::open(&dsf).expect("decode tagged dsf");
    assert_eq!(read_all(&mut *d, 4096).len(), 2 * 8_820);

    // DSDIFF: DIIN artist / title.
    let dff = tmp.path("diin.dff");
    let text = DffInfoText {
        artist: Some("Çağrı Öztürk"),
        title: Some("Şelale"),
    };
    fx::write_dff_tone(&dff, 2_822_400, 2, 0.05, text).expect("dff");
    let t = read(&dff).expect("read dff");
    assert_eq!(
        (t.title.as_str(), t.artist.as_str()),
        ("Şelale", "Çağrı Öztürk")
    );
    assert_eq!(
        (t.codec.as_str(), t.samplerate, t.channels),
        ("DSD", 2_822_400, 2)
    );
    assert_eq!(t.duration_ms, 50);
    let fields = lorem::tags::fields::read_fields(&dff).expect("fields");
    assert!(!fields.writable);

    // An ID3 chunk wins over DIIN; DIIN fills what the tag lacks.
    let both = tmp.path("both.dff");
    let tone = fx::dsd_tone(2_822_400, 1, 0.02);
    let mut only_album = Id3v2Tag::new();
    only_album.insert(Frame::Text(TextInformationFrame::new(
        FrameId::new("TALB".to_string()).expect("id"),
        TextEncoding::UTF8,
        "Albüm".into(),
    )));
    let mut raw = Vec::new();
    only_album
        .dump_to(&mut raw, WriteOptions::new())
        .expect("dump");
    let text = DffInfoText {
        artist: Some("DIIN Artist"),
        title: None,
    };
    std::fs::write(&both, write_dff(&tone, 2_822_400, text, Some(&raw))).expect("dff");
    let t = read(&both).expect("read both");
    assert_eq!(
        (t.album.as_str(), t.artist.as_str()),
        ("Albüm", "DIIN Artist")
    );
    let full = tmp.path("full.dff");
    let tag = id3("ID3 Title", "ID3 Artist", "ID3 Album");
    let text = DffInfoText {
        artist: Some("DIIN Artist"),
        title: Some("DIIN Title"),
    };
    std::fs::write(&full, write_dff(&tone, 2_822_400, text, Some(&tag))).expect("dff");
    let t = read(&full).expect("read full");
    assert_eq!(
        (t.title.as_str(), t.artist.as_str()),
        ("ID3 Title", "ID3 Artist")
    );
}

/// Opens and plays `path` to the end and seeks around: any failure must be a short
/// reason, never a panic.
fn survives(path: &Path) -> Result<(), String> {
    let short = |e: decoder::DecodeError| {
        assert!(
            !e.0.is_empty() && e.0.len() <= 40 && !e.0.contains('\n'),
            "{}: long error {e:?}",
            path.display()
        );
        e.0
    };
    let mut d = decoder::open(path).map_err(short)?;
    let ch = usize::from(d.spec().channels.max(1));
    let mut buf = vec![0.0f32; 1024 * ch];
    for _ in 0..10_000 {
        if d.read(&mut buf).map_err(short)? == 0 {
            break;
        }
    }
    for ms in [1000u64, 0, 60_000] {
        d.seek(ms).map_err(short)?;
        d.read(&mut buf).map_err(short)?;
    }
    Ok(())
}

#[test]
fn damaged_files_give_short_errors() {
    let tmp = Temp::new("damaged");
    let mut sources = Vec::new();
    for format in Encoded::ALL {
        if let Some((path, _)) = encoded(&tmp, format, Pcm::I16) {
            sources.push(path);
        }
    }
    let dsf = tmp.path("tone.dsf");
    fx::write_dsf_tone(&dsf, 2_822_400, 2, 0.1, None).expect("dsf");
    sources.push(dsf);
    let dff = tmp.path("tone.dff");
    fx::write_dff_tone(&dff, 2_822_400, 2, 0.1, DffInfoText::default()).expect("dff");
    sources.push(dff);
    for src in &sources {
        let bytes = std::fs::read(src).expect("read");
        let ext = src.extension().and_then(|e| e.to_str()).unwrap_or("bin");
        let name = src.file_stem().and_then(|s| s.to_str()).unwrap_or("x");
        let mut variants: Vec<(String, Vec<u8>)> = vec![
            ("half".into(), bytes[..bytes.len() / 2].to_vec()),
            ("head".into(), bytes[..bytes.len().min(64)].to_vec()),
            ("empty".into(), Vec::new()),
        ];
        let mut scrambled = bytes.clone();
        let mut x = 0x2545_F491u32;
        for b in scrambled.iter_mut().skip(bytes.len() / 3).step_by(7) {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *b = x as u8;
        }
        variants.push(("scrambled".into(), scrambled));
        let mut header_only = bytes[..bytes.len().min(16)].to_vec();
        header_only.extend(std::iter::repeat_n(0xFF, 4096));
        variants.push(("junk-body".into(), header_only));
        for (kind, data) in variants {
            let path = tmp.path(&format!("{name}-{kind}.{ext}"));
            std::fs::write(&path, data).expect("write");
            let _ = survives(&path);
        }
    }
    // Not audio at all, whatever the extension.
    for ext in ["m4a", "wma", "dsf", "dff", "aac", "flac"] {
        let path = tmp.path(&format!("junk.{ext}"));
        std::fs::write(&path, vec![0x5Au8; 4096]).expect("write");
        let e = survives(&path).expect_err("junk is refused");
        assert_eq!(e, "unsupported format", "junk.{ext}");
    }
    assert_eq!(
        survives(&tmp.path("missing.wma")).expect_err("missing"),
        "file not found"
    );
}

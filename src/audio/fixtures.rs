//! Test signal files written in pure Rust (README §9 `xtask gen-fixtures`: WAV/AIFF,
//! plus FLAC, MP3, Ogg Opus, MP4 and DSF containers for the tag tests). Used by the
//! decoder / engine / tag tests and by `cargo xtask gen-fixtures`.

use std::io::{self, Write};
use std::path::Path;

/// Sample encoding of a written file.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Pcm {
    I16,
    I24,
    F32,
}

impl Pcm {
    fn bytes(self) -> usize {
        match self {
            Pcm::I16 => 2,
            Pcm::I24 => 3,
            Pcm::F32 => 4,
        }
    }

    fn bits(self) -> u16 {
        (self.bytes() * 8) as u16
    }
}

/// The value a sample takes after a round trip through `pcm` (what a decoder returns).
pub fn quantize(s: f32, pcm: Pcm) -> f32 {
    match pcm {
        Pcm::I16 => int_value(s, 16) as f32 / 32768.0,
        Pcm::I24 => int_value(s, 24) as f32 / 8_388_608.0,
        Pcm::F32 => s,
    }
}

fn int_value(s: f32, bits: u32) -> i32 {
    let max = (1i64 << (bits - 1)) as f64;
    (f64::from(s) * max).round().clamp(-max, max - 1.0) as i32
}

fn encode(samples: &[f32], pcm: Pcm, big_endian: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * pcm.bytes());
    for &s in samples {
        match pcm {
            Pcm::I16 => {
                let v = int_value(s, 16) as i16;
                if big_endian {
                    out.extend_from_slice(&v.to_be_bytes());
                } else {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
            Pcm::I24 => {
                let b = int_value(s, 24).to_le_bytes();
                if big_endian {
                    out.extend_from_slice(&[b[2], b[1], b[0]]);
                } else {
                    out.extend_from_slice(&b[..3]);
                }
            }
            Pcm::F32 => out.extend_from_slice(&s.to_le_bytes()),
        }
    }
    out
}

/// Writes a RIFF/WAVE file (PCM or IEEE float).
pub fn write_wav(
    path: &Path,
    rate: u32,
    channels: u16,
    pcm: Pcm,
    samples: &[f32],
) -> io::Result<()> {
    let data = encode(samples, pcm, false);
    let block = channels * pcm.bytes() as u16;
    let tag: u16 = if pcm == Pcm::F32 { 3 } else { 1 };
    let mut f = Vec::with_capacity(data.len() + 44);
    f.extend_from_slice(b"RIFF");
    f.extend_from_slice(&(36 + data.len() as u32).to_le_bytes());
    f.extend_from_slice(b"WAVEfmt ");
    f.extend_from_slice(&16u32.to_le_bytes());
    f.extend_from_slice(&tag.to_le_bytes());
    f.extend_from_slice(&channels.to_le_bytes());
    f.extend_from_slice(&rate.to_le_bytes());
    f.extend_from_slice(&(rate * u32::from(block)).to_le_bytes());
    f.extend_from_slice(&block.to_le_bytes());
    f.extend_from_slice(&pcm.bits().to_le_bytes());
    f.extend_from_slice(b"data");
    f.extend_from_slice(&(data.len() as u32).to_le_bytes());
    f.extend_from_slice(&data);
    std::fs::File::create(path)?.write_all(&f)
}

/// Text tags for a WAV `LIST`/`INFO` chunk (what `xtask gen-fixtures --many`
/// writes: small real files with realistic metadata for library scans).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InfoTags {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub genre: String,
    /// `ICRD`, e.g. `2019`.
    pub date: String,
    /// `ITRK`; 0 leaves it out.
    pub track: u32,
}

/// The `LIST`/`INFO` chunk for `tags` (empty fields are left out).
fn info_chunk(tags: &InfoTags) -> Vec<u8> {
    let track = if tags.track > 0 {
        tags.track.to_string()
    } else {
        String::new()
    };
    let fields = [
        (b"INAM", tags.title.as_str()),
        (b"IART", tags.artist.as_str()),
        (b"IPRD", tags.album.as_str()),
        (b"IGNR", tags.genre.as_str()),
        (b"ICRD", tags.date.as_str()),
        (b"ITRK", track.as_str()),
    ];
    let mut body = b"INFO".to_vec();
    for (id, value) in fields {
        if value.is_empty() {
            continue;
        }
        // NUL-terminated, padded to an even length.
        let mut v = value.as_bytes().to_vec();
        v.push(0);
        body.extend_from_slice(id);
        body.extend_from_slice(&(v.len() as u32).to_le_bytes());
        if v.len() % 2 == 1 {
            v.push(0);
        }
        body.extend_from_slice(&v);
    }
    let mut out = b"LIST".to_vec();
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

/// Writes a RIFF/WAVE file with a `LIST`/`INFO` tag chunk after the data.
pub fn write_wav_tagged(
    path: &Path,
    rate: u32,
    channels: u16,
    pcm: Pcm,
    samples: &[f32],
    tags: &InfoTags,
) -> io::Result<()> {
    write_wav(path, rate, channels, pcm, samples)?;
    let mut f = std::fs::read(path)?;
    if f.len() % 2 == 1 {
        f.push(0);
    }
    f.extend_from_slice(&info_chunk(tags));
    let riff = (f.len() - 8) as u32;
    if let Some(size) = f.get_mut(4..8) {
        size.copy_from_slice(&riff.to_le_bytes());
    }
    std::fs::write(path, &f)
}

/// 80-bit IEEE extended encoding of a sample rate (AIFF `COMM`).
fn extended(rate: u32) -> [u8; 10] {
    let mut out = [0u8; 10];
    if rate == 0 {
        return out;
    }
    let exp = 31 - rate.leading_zeros();
    let mantissa = u64::from(rate) << (63 - exp);
    out[..2].copy_from_slice(&((16383 + exp) as u16).to_be_bytes());
    out[2..].copy_from_slice(&mantissa.to_be_bytes());
    out
}

/// Writes an AIFF file (big-endian integer PCM; `F32` is not supported by AIFF).
pub fn write_aiff(
    path: &Path,
    rate: u32,
    channels: u16,
    pcm: Pcm,
    samples: &[f32],
) -> io::Result<()> {
    if pcm == Pcm::F32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "AIFF is integer PCM",
        ));
    }
    let data = encode(samples, pcm, true);
    let frames = samples.len() / channels.max(1) as usize;
    let mut f = Vec::with_capacity(data.len() + 54);
    f.extend_from_slice(b"FORM");
    f.extend_from_slice(&(4 + 26 + 16 + data.len() as u32).to_be_bytes());
    f.extend_from_slice(b"AIFFCOMM");
    f.extend_from_slice(&18u32.to_be_bytes());
    f.extend_from_slice(&channels.to_be_bytes());
    f.extend_from_slice(&(frames as u32).to_be_bytes());
    f.extend_from_slice(&pcm.bits().to_be_bytes());
    f.extend_from_slice(&extended(rate));
    f.extend_from_slice(b"SSND");
    f.extend_from_slice(&(8 + data.len() as u32).to_be_bytes());
    f.extend_from_slice(&0u32.to_be_bytes());
    f.extend_from_slice(&0u32.to_be_bytes());
    f.extend_from_slice(&data);
    std::fs::File::create(path)?.write_all(&f)
}

/// A non-periodic test signal: a slow logarithmic sweep plus a quieter second tone, so
/// any dropped, repeated or shifted samples show up when compared sample by sample.
pub fn sweep(rate: u32, channels: u16, frames: usize, amp: f32) -> Vec<f32> {
    let ch = channels.max(1) as usize;
    let mut out = Vec::with_capacity(frames * ch);
    let r = f64::from(rate);
    let (f0, f1) = (110.0f64, 2_000.0f64);
    let dur = frames.max(1) as f64 / r;
    let k = (f1 / f0).ln() / dur;
    for i in 0..frames {
        let t = i as f64 / r;
        let phase = 2.0 * std::f64::consts::PI * f0 * ((k * t).exp() - 1.0) / k;
        for c in 0..ch {
            let second = (2.0 * std::f64::consts::PI * (330.0 + 110.0 * c as f64) * t).sin();
            let v = 0.75 * phase.sin() + 0.25 * second;
            out.push((v * f64::from(amp)) as f32);
        }
    }
    out
}

fn invalid_input(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, what.to_string())
}

/// CRC-8 (polynomial 0x07) of a FLAC frame header.
fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 {
                (crc << 1) ^ 0x07
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// CRC-16 (polynomial 0x8005) of a FLAC frame.
fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        crc ^= u16::from(b) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
        }
    }
    crc
}

/// FLAC frame number in the UTF-8-like variable-length coding.
fn flac_number(n: u32, out: &mut Vec<u8>) {
    if n < 0x80 {
        out.push(n as u8);
        return;
    }
    let len = match n {
        0..=0x7FF => 2,
        0x800..=0xFFFF => 3,
        0x1_0000..=0x1F_FFFF => 4,
        0x20_0000..=0x3FF_FFFF => 5,
        _ => 6,
    };
    let mut v = n;
    let mut tail = Vec::with_capacity(len - 1);
    for _ in 1..len {
        tail.push(0x80 | (v & 0x3F) as u8);
        v >>= 6;
    }
    let lead: u8 = match len {
        2 => 0xC0,
        3 => 0xE0,
        4 => 0xF0,
        5 => 0xF8,
        _ => 0xFC,
    };
    out.push(lead | v as u8);
    out.extend(tail.iter().rev());
}

/// FLAC frames hold this many sample frames (the last one fewer).
const FLAC_BLOCK: usize = 4096;

/// Writes a FLAC file: 16- or 24-bit, fixed 4096-frame blocks of VERBATIM subframes
/// (independent channels), an empty VORBIS_COMMENT block (vendor `Lorem fixtures`) and
/// 1 KiB of padding. The STREAMINFO MD5 is zero ("not computed").
pub fn write_flac(
    path: &Path,
    rate: u32,
    channels: u16,
    pcm: Pcm,
    samples: &[f32],
) -> io::Result<()> {
    if pcm == Pcm::F32 {
        return Err(invalid_input("FLAC is integer PCM"));
    }
    if !(1..=8).contains(&channels) || rate == 0 || rate >= 1 << 20 {
        return Err(invalid_input("unsupported FLAC format"));
    }
    let ch = usize::from(channels);
    let bits = pcm.bits();
    let frames = samples.len() / ch;
    let mut f = b"fLaC".to_vec();
    f.extend_from_slice(&[0, 0, 0, 34]);
    f.extend_from_slice(&(FLAC_BLOCK as u16).to_be_bytes());
    f.extend_from_slice(&(FLAC_BLOCK as u16).to_be_bytes());
    f.extend_from_slice(&[0; 6]); // frame sizes unknown
    let packed = (u64::from(rate) << 44)
        | (u64::from(channels - 1) << 41)
        | (u64::from(bits - 1) << 36)
        | (frames as u64 & 0xF_FFFF_FFFF);
    f.extend_from_slice(&packed.to_be_bytes());
    f.extend_from_slice(&[0; 16]);
    let vendor = b"Lorem fixtures";
    let mut vc = (vendor.len() as u32).to_le_bytes().to_vec();
    vc.extend_from_slice(vendor);
    vc.extend_from_slice(&0u32.to_le_bytes());
    f.push(4);
    f.extend_from_slice(&(vc.len() as u32).to_be_bytes()[1..]);
    f.extend_from_slice(&vc);
    f.extend_from_slice(&[0x81, 0, 4, 0]);
    f.resize(f.len() + 1024, 0);
    let rate_code: u8 = match rate {
        88_200 => 1,
        176_400 => 2,
        192_000 => 3,
        8_000 => 4,
        16_000 => 5,
        22_050 => 6,
        24_000 => 7,
        32_000 => 8,
        44_100 => 9,
        48_000 => 10,
        96_000 => 11,
        _ => 0, // from STREAMINFO
    };
    let size_code: u8 = if bits == 16 { 0b100 } else { 0b110 };
    let ints: Vec<i32> = samples
        .iter()
        .map(|&s| int_value(s, u32::from(bits)))
        .collect();
    for (index, start) in (0..frames).step_by(FLAC_BLOCK).enumerate() {
        let n = FLAC_BLOCK.min(frames - start);
        let full = n == FLAC_BLOCK;
        let mut fr = vec![0xFF, 0xF8];
        fr.push((if full { 0b1100 } else { 0b0111 }) << 4 | rate_code);
        fr.push(((channels - 1) as u8) << 4 | size_code << 1);
        flac_number(index as u32, &mut fr);
        if !full {
            fr.extend_from_slice(&((n - 1) as u16).to_be_bytes());
        }
        fr.push(crc8(&fr));
        for c in 0..ch {
            fr.push(0x02); // VERBATIM, no wasted bits
            for i in start..start + n {
                let v = ints.get(i * ch + c).copied().unwrap_or(0);
                if bits == 16 {
                    fr.extend_from_slice(&(v as i16).to_be_bytes());
                } else {
                    fr.extend_from_slice(&v.to_be_bytes()[1..]);
                }
            }
        }
        let crc = crc16(&fr);
        fr.extend_from_slice(&crc.to_be_bytes());
        f.extend_from_slice(&fr);
    }
    std::fs::File::create(path)?.write_all(&f)
}

/// Samples per MPEG-1 Layer III frame.
pub const MP3_FRAME_SAMPLES: usize = 1152;

/// Writes an MPEG-1 Layer III stream of `frames` silent frames (44.1 kHz, 128 kbps CBR,
/// mono or stereo, 417 bytes each, no tags).
pub fn write_mp3_silent(path: &Path, channels: u16, frames: usize) -> io::Result<()> {
    let mode = if channels == 1 { 0xC0 } else { 0x00 };
    let mut frame = vec![0u8; 417];
    frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, mode]);
    let mut f = Vec::with_capacity(frame.len() * frames);
    for _ in 0..frames {
        f.extend_from_slice(&frame);
    }
    std::fs::File::create(path)?.write_all(&f)
}

/// CRC-32 of an Ogg page (polynomial 0x04C11DB7, not reflected).
fn ogg_crc(data: &[u8]) -> u32 {
    let mut crc = 0u32;
    for &b in data {
        crc ^= u32::from(b) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04C1_1DB7
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn ogg_page(out: &mut Vec<u8>, flags: u8, granule: u64, sequence: u32, packets: &[&[u8]]) {
    const SERIAL: u32 = 0x4C4F_5245;
    let mut lacing = Vec::new();
    for p in packets {
        lacing.extend(std::iter::repeat_n(255u8, p.len() / 255));
        lacing.push((p.len() % 255) as u8);
    }
    let start = out.len();
    out.extend_from_slice(b"OggS");
    out.push(0);
    out.push(flags);
    out.extend_from_slice(&granule.to_le_bytes());
    out.extend_from_slice(&SERIAL.to_le_bytes());
    out.extend_from_slice(&sequence.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.push(lacing.len() as u8);
    out.extend_from_slice(&lacing);
    for p in packets {
        out.extend_from_slice(p);
    }
    let crc = ogg_crc(&out[start..]);
    out[start + 22..start + 26].copy_from_slice(&crc.to_le_bytes());
}

/// Opus pre-skip written by [`write_opus_silent`] (48 kHz samples).
pub const OPUS_PRE_SKIP: u64 = 312;

/// Writes an Ogg Opus file: OpusHead (48 kHz, pre-skip 312), an empty OpusTags header
/// (vendor `Lorem fixtures`) and `packets` (at least one) silent 20 ms CELT packets,
/// 50 per page, granule positions counting 960 samples per packet.
pub fn write_opus_silent(path: &Path, channels: u8, packets: usize) -> io::Result<()> {
    let channels = channels.clamp(1, 2);
    let packets = packets.max(1);
    let mut head = b"OpusHead".to_vec();
    head.push(1);
    head.push(channels);
    head.extend_from_slice(&(OPUS_PRE_SKIP as u16).to_le_bytes());
    head.extend_from_slice(&48_000u32.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes());
    head.push(0);
    let vendor = b"Lorem fixtures";
    let mut tags = b"OpusTags".to_vec();
    tags.extend_from_slice(&(vendor.len() as u32).to_le_bytes());
    tags.extend_from_slice(vendor);
    tags.extend_from_slice(&0u32.to_le_bytes());
    let mut f = Vec::new();
    ogg_page(&mut f, 0x02, 0, 0, &[&head]);
    ogg_page(&mut f, 0x00, 0, 1, &[&tags]);
    let packet = [if channels > 1 { 0xFC } else { 0xF8 }, 0xFF, 0xFE];
    let (mut done, mut sequence) = (0usize, 2u32);
    while done < packets {
        let n = (packets - done).min(50);
        done += n;
        let flags = if done == packets { 0x04 } else { 0x00 };
        let list = vec![&packet[..]; n];
        ogg_page(&mut f, flags, (done * 960) as u64, sequence, &list);
        sequence += 1;
    }
    std::fs::File::create(path)?.write_all(&f)
}

fn mp4_atom(name: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut a = ((8 + body.len()) as u32).to_be_bytes().to_vec();
    a.extend_from_slice(name);
    a.extend_from_slice(body);
    a
}

/// A full atom: version 0 and `flags`, then `body`.
fn mp4_full(name: &[u8; 4], flags: u32, body: &[u8]) -> Vec<u8> {
    let mut b = flags.to_be_bytes().to_vec();
    b.extend_from_slice(body);
    mp4_atom(name, &b)
}

/// Bytes of each placeholder frame written by [`write_m4a_stub`].
pub const M4A_STUB_FRAME: [u8; 8] = [0xDE, 0xC0, 0xDE, 0x5A, 0x11, 0xE7, 0x0C, 0xE5];

/// Writes an MP4 audio file (`ftyp`, `moov` before `mdat`) describing an AAC-LC track
/// of `frames` 1024-sample frames, with no tags. The frames are placeholders
/// ([`M4A_STUB_FRAME`]), not decodable audio: the file is for tag tests.
pub fn write_m4a_stub(path: &Path, rate: u32, channels: u16, frames: u32) -> io::Result<()> {
    const RATES: [u32; 13] = [
        96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025,
        8_000, 7_350,
    ];
    let freq_index = RATES
        .iter()
        .position(|&r| r == rate)
        .map(|i| i as u8)
        .ok_or_else(|| invalid_input("unsupported AAC sample rate"))?;
    let samples = frames * 1024;
    let ms = u64::from(samples) * 1000 / u64::from(rate.max(1));
    let moov = |chunk_offset: u32| {
        let identity: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];
        let matrix: Vec<u8> = identity.iter().flat_map(|v| v.to_be_bytes()).collect();
        // version/flags, creation and modification times
        let mut mvhd = vec![0u8; 12];
        mvhd.extend_from_slice(&1000u32.to_be_bytes());
        mvhd.extend_from_slice(&(ms as u32).to_be_bytes());
        mvhd.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        mvhd.extend_from_slice(&0x0100u16.to_be_bytes());
        mvhd.extend_from_slice(&[0; 10]);
        mvhd.extend_from_slice(&matrix);
        mvhd.extend_from_slice(&[0; 24]);
        mvhd.extend_from_slice(&2u32.to_be_bytes());
        let mut tkhd = vec![0u8; 12];
        tkhd.extend_from_slice(&1u32.to_be_bytes());
        tkhd.extend_from_slice(&[0; 4]);
        tkhd.extend_from_slice(&(ms as u32).to_be_bytes());
        tkhd.extend_from_slice(&[0; 8]);
        tkhd.extend_from_slice(&[0, 0, 0, 0, 0x01, 0x00, 0, 0]);
        tkhd.extend_from_slice(&matrix);
        tkhd.extend_from_slice(&[0; 8]);
        let mut mdhd = vec![0u8; 12];
        mdhd.extend_from_slice(&rate.to_be_bytes());
        mdhd.extend_from_slice(&samples.to_be_bytes());
        mdhd.extend_from_slice(&[0x55, 0xC4, 0, 0]);
        // version/flags, pre-defined
        let mut hdlr = vec![0u8; 8];
        hdlr.extend_from_slice(b"soun");
        hdlr.extend_from_slice(&[0; 12]);
        hdlr.extend_from_slice(b"SoundHandler\0");
        let dref = mp4_full(
            b"dref",
            0,
            &[&1u32.to_be_bytes()[..], &mp4_full(b"url ", 1, &[])].concat(),
        );
        let asc = [
            (2u8 << 3) | (freq_index >> 1),
            ((freq_index & 1) << 7) | ((channels as u8 & 0x0F) << 3),
        ];
        let mut dcd = vec![0x40, 0x15, 0, 0, 0];
        dcd.extend_from_slice(&128_000u32.to_be_bytes());
        dcd.extend_from_slice(&128_000u32.to_be_bytes());
        dcd.extend_from_slice(&[0x05, 2, asc[0], asc[1]]);
        let mut esd = vec![0, 0, 0, 0x04, dcd.len() as u8];
        esd.extend_from_slice(&dcd);
        esd.extend_from_slice(&[0x06, 1, 0x02]);
        let mut es = vec![0x03, esd.len() as u8];
        es.extend_from_slice(&esd);
        let mut mp4a = vec![0, 0, 0, 0, 0, 0, 0, 1];
        mp4a.extend_from_slice(&[0; 8]);
        mp4a.extend_from_slice(&channels.to_be_bytes());
        mp4a.extend_from_slice(&16u16.to_be_bytes());
        mp4a.extend_from_slice(&[0; 4]);
        mp4a.extend_from_slice(&(rate << 16).to_be_bytes());
        mp4a.extend_from_slice(&mp4_full(b"esds", 0, &es));
        let stsd = mp4_full(
            b"stsd",
            0,
            &[&1u32.to_be_bytes()[..], &mp4_atom(b"mp4a", &mp4a)].concat(),
        );
        let words = |v: &[u32]| -> Vec<u8> { v.iter().flat_map(|x| x.to_be_bytes()).collect() };
        let stts = mp4_full(b"stts", 0, &words(&[1, frames, 1024]));
        let stsc = mp4_full(b"stsc", 0, &words(&[1, 1, frames, 1]));
        let mut sizes = vec![0, frames];
        sizes.extend(std::iter::repeat_n(
            M4A_STUB_FRAME.len() as u32,
            frames as usize,
        ));
        let stsz = mp4_full(b"stsz", 0, &words(&sizes));
        let stco = mp4_full(b"stco", 0, &words(&[1, chunk_offset]));
        let stbl = mp4_atom(b"stbl", &[stsd, stts, stsc, stsz, stco].concat());
        let minf = mp4_atom(
            b"minf",
            &[
                mp4_full(b"smhd", 0, &[0; 4]),
                mp4_atom(b"dinf", &dref),
                stbl,
            ]
            .concat(),
        );
        let mdia = mp4_atom(
            b"mdia",
            &[mp4_atom(b"mdhd", &mdhd), mp4_atom(b"hdlr", &hdlr), minf].concat(),
        );
        let trak = mp4_atom(b"trak", &[mp4_full(b"tkhd", 7, &tkhd[4..]), mdia].concat());
        mp4_atom(b"moov", &[mp4_atom(b"mvhd", &mvhd), trak].concat())
    };
    let ftyp = mp4_atom(b"ftyp", b"M4A \0\0\0\0M4A mp42isom");
    let offset = (ftyp.len() + moov(0).len() + 8) as u32;
    let mut data = Vec::with_capacity(frames as usize * M4A_STUB_FRAME.len());
    for _ in 0..frames {
        data.extend_from_slice(&M4A_STUB_FRAME);
    }
    let f = [ftyp, moov(offset), mp4_atom(b"mdat", &data)].concat();
    std::fs::File::create(path)?.write_all(&f)
}

/// Writes a DSF file of DSD silence (`frames` samples per channel at `dsd_rate`, e.g.
/// 2 822 400) with an optional raw ID3v2 tag at the metadata pointer.
pub fn write_dsf(
    path: &Path,
    dsd_rate: u32,
    channels: u16,
    frames: usize,
    id3: Option<&[u8]>,
) -> io::Result<()> {
    let pcm = vec![vec![0.0f32; frames]; usize::from(channels)];
    let bytes = super::decoder::dsd::write_dsf_with_id3(&pcm, dsd_rate, id3);
    std::fs::File::create(path)?.write_all(&bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_encodes_common_rates() {
        // 44100 Hz = 0x400E AC44 0000 0000 0000
        assert_eq!(extended(44100), [0x40, 0x0E, 0xAC, 0x44, 0, 0, 0, 0, 0, 0]);
        assert_eq!(extended(48000)[..4], [0x40, 0x0E, 0xBB, 0x80]);
    }

    #[test]
    fn tagged_wavs_are_read_back() {
        let dir = std::env::temp_dir().join(format!("lorem-info-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("t.wav");
        let tags = InfoTags {
            title: "Paper Boats".into(),
            artist: "Northern Static".into(),
            album: "Low Tide Radio".into(),
            genre: "Indie Rock".into(),
            date: "2019".into(),
            track: 3,
        };
        write_wav_tagged(&path, 8000, 1, Pcm::I16, &vec![0.0; 800], &tags).expect("write");
        let t = crate::tags::read::read(&path).expect("read");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(t.title, "Paper Boats");
        assert_eq!(t.artist, "Northern Static");
        assert_eq!(t.album, "Low Tide Radio");
        assert_eq!(t.genre, "Indie Rock");
        assert_eq!(t.track_no, 3);
        assert_eq!(t.duration_ms, 100);
    }

    #[test]
    fn quantize_matches_encoding() {
        assert_eq!(quantize(0.5, Pcm::I16), 16384.0 / 32768.0);
        assert_eq!(quantize(1.0, Pcm::I16), 32767.0 / 32768.0);
        assert_eq!(quantize(-1.0, Pcm::I24), -1.0);
    }
}

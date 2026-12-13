//! Chapter marks (`tags::chapters`): MP4 Nero `chpl` and QuickTime chapter tracks,
//! ID3v2.3 / v2.4 `CHAP` + `CTOC` (unsynchronisation, synchsafe sizes, embedded
//! frames), Vorbis comment chapters in FLAC, Ogg Opus, Ogg Vorbis and Ogg FLAC;
//! damaged and truncated files, files with 1000 chapters, and how little of a file is
//! read. Files are built in memory or in temporary folders; nothing is played.

use lorem::audio::fixtures::{flac_add_metadata, sweep, write_flac, write_wav, Pcm};
use lorem::tags::chapters::{
    normalize, parse_chpl, parse_flac, parse_id3v2, parse_mp4, parse_ogg, parse_time,
    parse_vorbis_chapters, read, read_from, Chapter, MAX_CHAPTERS, MAX_TITLE_BYTES,
};
use std::io::{self, Cursor, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// A temporary folder, removed on drop.
struct Temp(PathBuf);

impl Temp {
    fn new(tag: &str) -> Temp {
        let d = std::env::temp_dir().join(format!("lorem-chapters-{tag}-{}", std::process::id()));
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

fn ch(start_ms: u64, title: &str) -> Chapter {
    Chapter {
        start_ms,
        title: title.to_string(),
    }
}

fn from_bytes(b: &[u8]) -> Vec<Chapter> {
    read_from(&mut Cursor::new(b))
}

/// A reader that counts the bytes it hands out.
struct Counting<R> {
    inner: R,
    bytes: u64,
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.bytes += n as u64;
        Ok(n)
    }
}

impl<R: Seek> Seek for Counting<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

/// Chapters and the number of bytes read to find them.
fn counted(b: &[u8]) -> (Vec<Chapter>, u64) {
    let mut r = Counting {
        inner: Cursor::new(b),
        bytes: 0,
    };
    let chapters = read_from(&mut r);
    (chapters, r.bytes)
}

/// Deterministic pseudo-random numbers (64-bit LCG).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, bound: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % bound.max(1)
    }
}

/// Parses every prefix of `b` (in steps for long files) and `variants` copies with a
/// few bytes changed: none may panic or hang.
fn survives_damage(name: &str, b: &[u8], variants: usize) {
    let t = Instant::now();
    let step = (b.len() / 1500).max(1);
    for n in (0..b.len()).step_by(step) {
        let _ = from_bytes(&b[..n]);
    }
    let mut rng = Lcg(b.len() as u64);
    for _ in 0..variants {
        let mut d = b.to_vec();
        for _ in 0..1 + rng.next(4) {
            let at = rng.next(d.len());
            d[at] = match rng.next(4) {
                0 => 0,
                1 => 0xFF,
                _ => rng.next(256) as u8,
            };
        }
        let _ = from_bytes(&d);
    }
    assert!(
        t.elapsed() < Duration::from_secs(60),
        "{name}: {:?}",
        t.elapsed()
    );
}

// ---------------------------------------------------------------------------------
// MP4 builders

fn atom(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = u32::try_from(body.len() + 8)
        .expect("size")
        .to_be_bytes()
        .to_vec();
    v.extend_from_slice(kind);
    v.extend_from_slice(body);
    v
}

/// A box with a 64-bit size (size field 1).
fn atom64(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut v = 1u32.to_be_bytes().to_vec();
    v.extend_from_slice(kind);
    v.extend_from_slice(&(body.len() as u64 + 16).to_be_bytes());
    v.extend_from_slice(body);
    v
}

fn full(kind: &[u8; 4], version: u8, body: &[u8]) -> Vec<u8> {
    let mut b = vec![version, 0, 0, 0];
    b.extend_from_slice(body);
    atom(kind, &b)
}

fn words(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_be_bytes()).collect()
}

fn tkhd(id: u32, version: u8) -> Vec<u8> {
    let mut b = vec![0u8; if version == 1 { 16 } else { 8 }];
    b.extend_from_slice(&id.to_be_bytes());
    b.extend_from_slice(&[0; 60]);
    full(b"tkhd", version, &b)
}

fn mdhd(timescale: u32, version: u8) -> Vec<u8> {
    let mut b = vec![0u8; if version == 1 { 16 } else { 8 }];
    b.extend_from_slice(&timescale.to_be_bytes());
    b.extend_from_slice(&[0; 8][..if version == 1 { 8 } else { 4 }]);
    b.extend_from_slice(&[0x55, 0xC4, 0, 0]);
    full(b"mdhd", version, &b)
}

fn hdlr(kind: &[u8; 4]) -> Vec<u8> {
    let mut b = vec![0u8; 4];
    b.extend_from_slice(kind);
    b.extend_from_slice(&[0; 12]);
    b.extend_from_slice(b"Handler\0");
    full(b"hdlr", 0, &b)
}

/// A Nero `chpl` box: version 1 with four zero bytes and a one-byte count (as ffmpeg
/// writes it) up to 255 chapters, else a reserved byte and a four-byte count (mp4v2).
fn chpl<S: AsRef<str>>(chapters: &[(u64, S)]) -> Vec<u8> {
    let mut b = vec![1, 0, 0, 0];
    if chapters.len() <= 255 {
        b.extend_from_slice(&[0, 0, 0, 0, chapters.len() as u8]);
    } else {
        b.push(0);
        b.extend_from_slice(&(chapters.len() as u32).to_be_bytes());
    }
    for (start, title) in chapters {
        let title = title.as_ref().as_bytes();
        b.extend_from_slice(&start.to_be_bytes());
        b.push(u8::try_from(title.len()).expect("title"));
        b.extend_from_slice(title);
    }
    atom(b"chpl", &b)
}

/// How the text samples of a chapter track sit in chunks.
#[derive(Clone, Copy, PartialEq)]
enum Layout {
    /// Every sample in one chunk (`stco`).
    OneChunk,
    /// One chunk per sample (`co64`).
    ChunkPerSample64,
    /// Two samples in the first chunk, then one per chunk (two `stsc` entries).
    Mixed,
}

/// An M4B with an audio track (ID 1, `tref/chap` → 2) and a text chapter track (ID 2).
struct Qt {
    /// Start (text track units) and title of each chapter.
    chapters: Vec<(u32, String)>,
    timescale: u32,
    layout: Layout,
    utf16: bool,
    /// A `chpl` box for `moov/udta`.
    chpl: Option<Vec<u8>>,
    text_handler: [u8; 4],
    /// Version 1 `tkhd` / `mdhd` boxes.
    version1: bool,
    /// `moov` with a 64-bit size.
    large_moov: bool,
    /// `mdat` before `moov`.
    mdat_first: bool,
    /// `mdat` with size 0 (to the end of the file).
    mdat_to_end: bool,
    /// Audio bytes in `mdat` before the text samples.
    audio_bytes: usize,
    /// Whether the audio track points to the text track.
    tref: bool,
}

impl Qt {
    fn new<S: AsRef<str>>(timescale: u32, chapters: &[(u32, S)]) -> Qt {
        Qt {
            chapters: chapters
                .iter()
                .map(|(s, t)| (*s, t.as_ref().to_string()))
                .collect(),
            timescale,
            layout: Layout::OneChunk,
            utf16: false,
            chpl: None,
            text_handler: *b"text",
            version1: false,
            large_moov: false,
            mdat_first: false,
            mdat_to_end: false,
            audio_bytes: 64,
            tref: true,
        }
    }

    fn samples(&self) -> Vec<Vec<u8>> {
        self.chapters
            .iter()
            .map(|(_, title)| {
                let text: Vec<u8> = if self.utf16 {
                    let mut t = vec![0xFE, 0xFF];
                    t.extend(title.encode_utf16().flat_map(u16::to_be_bytes));
                    t
                } else {
                    title.as_bytes().to_vec()
                };
                let mut s = u16::try_from(text.len())
                    .expect("text")
                    .to_be_bytes()
                    .to_vec();
                s.extend(text);
                // A text encoding box follows the text in QuickTime samples.
                s.extend(atom(b"encd", &[0, 0, 1, 0]));
                s
            })
            .collect()
    }

    fn moov(&self, payload: u64) -> Vec<u8> {
        let version = u8::from(self.version1);
        let samples = self.samples();
        let mut offsets = Vec::new();
        let mut at = payload + self.audio_bytes as u64;
        for s in &samples {
            offsets.push(at);
            at += s.len() as u64;
        }
        let n = samples.len() as u32;
        let mut stts = vec![n];
        for (i, (start, _)) in self.chapters.iter().enumerate() {
            let next = self.chapters.get(i + 1).map_or(start + 1000, |c| c.0);
            stts.extend([1, next - start]);
        }
        let mut stsz = vec![0, n];
        stsz.extend(samples.iter().map(|s| s.len() as u32));
        let stco = |chunks: &[u64]| {
            let mut w = vec![chunks.len() as u32];
            w.extend(chunks.iter().map(|&c| c as u32));
            full(b"stco", 0, &words(&w))
        };
        let (stsc, chunks) = match self.layout {
            Layout::OneChunk => (words(&[1, 1, n, 1]), stco(&offsets[..1])),
            Layout::ChunkPerSample64 => {
                let mut b = (offsets.len() as u32).to_be_bytes().to_vec();
                b.extend(offsets.iter().flat_map(|o| o.to_be_bytes()));
                (words(&[1, 1, 1, 1]), full(b"co64", 0, &b))
            }
            Layout::Mixed => {
                let mut chunks = vec![offsets[0]];
                chunks.extend_from_slice(&offsets[2..]);
                (words(&[2, 1, 2, 1, 2, 1, 1]), stco(&chunks))
            }
        };
        let stsd = full(
            b"stsd",
            0,
            &[words(&[1]), atom(b"text", &[0, 0, 0, 0, 0, 0, 0, 1])].concat(),
        );
        let text_stbl = [
            stsd,
            full(b"stts", 0, &words(&stts)),
            full(b"stsc", 0, &stsc),
            full(b"stsz", 0, &words(&stsz)),
            chunks,
        ]
        .concat();
        let audio_stbl = [
            full(b"stsd", 0, &words(&[0])),
            full(b"stts", 0, &words(&[0])),
            full(b"stsc", 0, &words(&[0])),
            full(b"stsz", 0, &words(&[0, 0])),
            full(b"stco", 0, &words(&[0])),
        ]
        .concat();
        let mut audio = tkhd(1, version);
        if self.tref {
            audio.extend(atom(b"tref", &atom(b"chap", &words(&[2]))));
        }
        audio.extend(atom(
            b"mdia",
            &[
                mdhd(44_100, version),
                hdlr(b"soun"),
                atom(b"minf", &atom(b"stbl", &audio_stbl)),
            ]
            .concat(),
        ));
        let text = [
            tkhd(2, version),
            atom(
                b"mdia",
                &[
                    mdhd(self.timescale, version),
                    hdlr(&self.text_handler),
                    atom(b"minf", &atom(b"stbl", &text_stbl)),
                ]
                .concat(),
            ),
        ]
        .concat();
        let mut body = full(b"mvhd", 0, &[0; 96]);
        body.extend(atom(b"trak", &audio));
        body.extend(atom(b"trak", &text));
        if let Some(chpl) = &self.chpl {
            body.extend(atom(b"udta", chpl));
        }
        if self.large_moov {
            atom64(b"moov", &body)
        } else {
            atom(b"moov", &body)
        }
    }

    fn build(&self) -> Vec<u8> {
        let ftyp = atom(b"ftyp", b"M4B \0\0\0\0M4B mp42isom");
        let mut payload = vec![0xAA; self.audio_bytes];
        for s in self.samples() {
            payload.extend(s);
        }
        let mdat = if self.mdat_to_end {
            [&0u32.to_be_bytes()[..], b"mdat", &payload].concat()
        } else {
            atom(b"mdat", &payload)
        };
        if self.mdat_first {
            assert!(!self.mdat_to_end);
            let moov = self.moov((ftyp.len() + 8) as u64);
            [ftyp, mdat, moov].concat()
        } else {
            let at = ftyp.len() + self.moov(0).len() + 8;
            let moov = self.moov(at as u64);
            [ftyp, moov, mdat].concat()
        }
    }
}

/// Three chapters at 0, 90 and 250.5 s in QuickTime's 600 units.
fn qt_chapters() -> Vec<(u32, &'static str)> {
    vec![
        (0, "Intro"),
        (54_000, "Bölüm 1: Çağrı"),
        (150_300, "Final 🎧"),
    ]
}

fn qt_expected() -> Vec<Chapter> {
    vec![
        ch(0, "Intro"),
        ch(90_000, "Bölüm 1: Çağrı"),
        ch(250_500, "Final 🎧"),
    ]
}

#[test]
fn quicktime_chapter_track_gives_titles_and_starts() {
    let file = Qt::new(600, &qt_chapters()).build();
    assert_eq!(parse_mp4(&mut Cursor::new(&file)), qt_expected());
    assert_eq!(from_bytes(&file), qt_expected());
}

#[test]
fn quicktime_chapters_in_every_chunk_layout_and_header_version() {
    for layout in [Layout::OneChunk, Layout::ChunkPerSample64, Layout::Mixed] {
        for utf16 in [false, true] {
            for version1 in [false, true] {
                let mut qt = Qt::new(600, &qt_chapters());
                qt.layout = layout;
                qt.utf16 = utf16;
                qt.version1 = version1;
                assert_eq!(from_bytes(&qt.build()), qt_expected(), "utf16 {utf16}");
            }
        }
    }
}

#[test]
fn mp4_large_box_sizes_and_size_zero_are_followed() {
    let mut qt = Qt::new(1000, &[(0, "A"), (1500, "B")]);
    qt.large_moov = true;
    qt.mdat_to_end = true;
    assert_eq!(from_bytes(&qt.build()), vec![ch(0, "A"), ch(1500, "B")]);
    // moov behind a large mdat.
    let mut qt = Qt::new(1000, &[(0, "A"), (1500, "B")]);
    qt.mdat_first = true;
    qt.audio_bytes = 200_000;
    assert_eq!(from_bytes(&qt.build()), vec![ch(0, "A"), ch(1500, "B")]);
    // A size-0 box is also allowed last inside a container.
    let udta = [&0u32.to_be_bytes()[..], b"chpl", &chpl(&[(0, "Z")])[8..]].concat();
    let moov = atom(
        b"moov",
        &[full(b"mvhd", 0, &[0; 96]), atom(b"udta", &udta)].concat(),
    );
    let file = [atom(b"ftyp", b"M4A \0\0\0\0"), moov].concat();
    assert_eq!(from_bytes(&file), vec![ch(0, "Z")]);
}

#[test]
fn nero_chapters_are_read_and_quicktime_ones_preferred() {
    let nero = [
        (0u64, "Eins"),
        (300_000_000, "Zwei"),
        (6_000_000_000, "Drei"),
    ];
    let expected = vec![ch(0, "Eins"), ch(30_000, "Zwei"), ch(600_000, "Drei")];
    // chpl only (no tref).
    let mut qt = Qt::new(600, &qt_chapters());
    qt.tref = false;
    qt.chpl = Some(chpl(&nero));
    assert_eq!(from_bytes(&qt.build()), expected);
    // Both: the chapter track wins.
    let mut qt = Qt::new(600, &qt_chapters());
    qt.chpl = Some(chpl(&nero));
    assert_eq!(from_bytes(&qt.build()), qt_expected());
    // A chapter "track" that is not text (chapter images) is ignored.
    let mut qt = Qt::new(600, &qt_chapters());
    qt.text_handler = *b"vide";
    qt.chpl = Some(chpl(&nero));
    assert_eq!(from_bytes(&qt.build()), expected);
    // A text track without a usable timescale gives nothing either.
    let mut qt = Qt::new(0, &qt_chapters());
    qt.chpl = Some(chpl(&nero));
    assert_eq!(from_bytes(&qt.build()), expected);
}

#[test]
fn chpl_body_layouts() {
    // Version 0: one-byte count right after the flags.
    let mut v0 = vec![0, 0, 0, 0, 2];
    for (start, title) in [(0u64, "a"), (12_345_678, "b")] {
        v0.extend_from_slice(&start.to_be_bytes());
        v0.push(1);
        v0.extend_from_slice(title.as_bytes());
    }
    assert_eq!(parse_chpl(&v0), vec![ch(0, "a"), ch(1234, "b")]);
    // ffmpeg's version 1 and mp4v2's four-byte count.
    let ffmpeg = chpl(&[(10_000u64, "x")]);
    assert_eq!(parse_chpl(&ffmpeg[8..]), vec![ch(1, "x")]);
    let many: Vec<(u64, String)> = (0..300u64)
        .map(|i| (i * 10_000_000, format!("{i}")))
        .collect();
    let mp4v2 = chpl(&many);
    let parsed = parse_chpl(&mp4v2[8..]);
    assert_eq!(parsed.len(), 300);
    assert_eq!(parsed[299], ch(299_000, "299"));
    // A count above the entries present stops at the data's end.
    let mut short = chpl(&[(0u64, "only")])[8..].to_vec();
    short[8] = 200;
    assert_eq!(parse_chpl(&short), vec![ch(0, "only")]);
    assert!(parse_chpl(&[]).is_empty());
    assert!(parse_chpl(&[1, 0, 0]).is_empty());
}

// ---------------------------------------------------------------------------------
// ID3v2 builders

fn synchsafe(n: usize) -> [u8; 4] {
    let n = u32::try_from(n).expect("size");
    assert!(n < 1 << 28);
    [
        ((n >> 21) & 0x7F) as u8,
        ((n >> 14) & 0x7F) as u8,
        ((n >> 7) & 0x7F) as u8,
        (n & 0x7F) as u8,
    ]
}

fn frame(version: u8, id: &[u8; 4], flags: u8, body: &[u8]) -> Vec<u8> {
    let mut f = id.to_vec();
    if version == 4 {
        f.extend_from_slice(&synchsafe(body.len()));
    } else {
        f.extend_from_slice(&u32::try_from(body.len()).expect("size").to_be_bytes());
    }
    f.extend_from_slice(&[0, flags]);
    f.extend_from_slice(body);
    f
}

/// Text frame bodies in the four ID3v2 encodings.
fn latin1(t: &str) -> Vec<u8> {
    let mut b = vec![0];
    b.extend(
        t.chars()
            .map(|c| u8::try_from(u32::from(c)).expect("latin-1")),
    );
    b
}

fn utf16(t: &str) -> Vec<u8> {
    let mut b = vec![1, 0xFF, 0xFE];
    b.extend(t.encode_utf16().flat_map(u16::to_le_bytes));
    b.extend_from_slice(&[0, 0]);
    b
}

fn utf16be(t: &str) -> Vec<u8> {
    let mut b = vec![2];
    b.extend(t.encode_utf16().flat_map(u16::to_be_bytes));
    b
}

fn utf8(t: &str) -> Vec<u8> {
    let mut b = vec![3];
    b.extend_from_slice(t.as_bytes());
    b.push(0);
    b
}

fn chap_body(id: &str, start: u32, embedded: &[u8]) -> Vec<u8> {
    let mut b = id.as_bytes().to_vec();
    b.push(0);
    b.extend_from_slice(&start.to_be_bytes());
    b.extend_from_slice(&start.saturating_add(1000).to_be_bytes());
    b.extend_from_slice(&[0xFF; 8]);
    b.extend_from_slice(embedded);
    b
}

fn ctoc_body(id: &str, flags: u8, children: &[&str], embedded: &[u8]) -> Vec<u8> {
    let mut b = id.as_bytes().to_vec();
    b.push(0);
    b.push(flags);
    b.push(u8::try_from(children.len()).expect("children"));
    for c in children {
        b.extend_from_slice(c.as_bytes());
        b.push(0);
    }
    b.extend_from_slice(embedded);
    b
}

fn tag(version: u8, flags: u8, frames: &[u8], padding: usize) -> Vec<u8> {
    let mut t = b"ID3".to_vec();
    t.extend_from_slice(&[version, 0, flags]);
    t.extend_from_slice(&synchsafe(frames.len() + padding));
    t.extend_from_slice(frames);
    t.resize(t.len() + padding, 0);
    t
}

fn unsynchronise(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len() + b.len() / 8);
    for (i, &c) in b.iter().enumerate() {
        out.push(c);
        if c == 0xFF && b.get(i + 1).is_none_or(|&n| n == 0 || n >= 0xE0) {
            out.push(0);
        }
    }
    out
}

/// Silent MPEG-1 Layer III frames (as `fixtures::write_mp3_silent` writes them).
fn mpeg_frames(n: usize) -> Vec<u8> {
    let mut frame = vec![0u8; 417];
    frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
    frame.repeat(n)
}

/// ID3v2.3 frames: a top-level ordered table, and CHAP frames in another order with
/// Latin-1 and UTF-16 titles, one behind a picture full of 0xFF bytes. Start 131 048
/// ms is `00 01 FF E8`, which unsynchronisation changes.
fn v23_frames() -> Vec<u8> {
    let picture = frame(3, b"APIC", 0, &[0xFF; 300]);
    [
        frame(3, b"TIT2", 0, &latin1("Audiobook")),
        frame(3, b"TPE1", 0, &latin1("Narrator")),
        frame(
            3,
            b"CTOC",
            0,
            &ctoc_body(
                "toc",
                0x03,
                &["chp0", "chp1", "chp2"],
                &frame(3, b"TIT2", 0, &latin1("Contents")),
            ),
        ),
        frame(
            3,
            b"CHAP",
            0,
            &chap_body(
                "chp2",
                300_000,
                &[picture, frame(3, b"TIT2", 0, &utf16("Üçüncü ÿ"))].concat(),
            ),
        ),
        frame(
            3,
            b"CHAP",
            0,
            &chap_body("chp0", 0, &frame(3, b"TIT2", 0, &latin1("Intro ÿ"))),
        ),
        frame(
            3,
            b"CHAP",
            0,
            &chap_body("chp1", 131_048, &frame(3, b"TIT2", 0, &utf16("Bölüm İki"))),
        ),
    ]
    .concat()
}

fn v23_expected() -> Vec<Chapter> {
    vec![
        ch(0, "Intro ÿ"),
        ch(131_048, "Bölüm İki"),
        ch(300_000, "Üçüncü ÿ"),
    ]
}

#[test]
fn id3v23_chapters_follow_the_table_of_contents() {
    let file = [tag(3, 0, &v23_frames(), 64), mpeg_frames(3)].concat();
    assert_eq!(parse_id3v2(&mut Cursor::new(&file)), v23_expected());
    assert_eq!(from_bytes(&file), v23_expected());
}

#[test]
fn id3v23_whole_tag_unsynchronisation_and_extended_header() {
    let frames = v23_frames();
    let unsynced = unsynchronise(&frames);
    assert!(
        unsynced.len() > frames.len(),
        "the fixture has bytes to unsynchronise"
    );
    let file = [tag(3, 0x80, &unsynced, 16), mpeg_frames(3)].concat();
    assert_eq!(from_bytes(&file), v23_expected());
    // Extended header (v2.3: size without itself, flags, padding size).
    let ext = [&[0, 0, 0, 6, 0, 0, 0, 0, 0, 0][..], &frames].concat();
    let file = [tag(3, 0x40, &ext, 0), mpeg_frames(3)].concat();
    assert_eq!(from_bytes(&file), v23_expected());
    let ext = unsynchronise(&[&[0, 0, 0, 6, 0, 0, 0, 0, 0, 0][..], &frames].concat());
    let file = [tag(3, 0xC0, &ext, 0), mpeg_frames(3)].concat();
    assert_eq!(from_bytes(&file), v23_expected());
}

/// ID3v2.4 frames without a table of contents (start-time order): a long UTF-8 title
/// (synchsafe sizes above 127), a frame unsynchronised on its own with a data length
/// indicator (its title behind a picture full of 0xFF bytes), one with a grouping
/// byte, one with a UTF-16BE title.
fn v24_frames(long: &str) -> Vec<u8> {
    let embedded = [
        frame(4, b"APIC", 0, &[0xFF; 200]),
        frame(4, b"TIT2", 0, &utf16("Açılış ÿ")),
    ]
    .concat();
    let unsync_body = chap_body("c0", 0, &embedded);
    let mut unsynced = synchsafe(unsync_body.len()).to_vec();
    unsynced.extend(unsynchronise(&unsync_body));
    let mut grouped = vec![7u8];
    grouped.extend(chap_body(
        "c1",
        65_000,
        &frame(4, b"TIT2", 0, &utf16be("İkinci")),
    ));
    [
        frame(4, b"TIT2", 0, &utf8("Podcast")),
        frame(
            4,
            b"CHAP",
            0,
            &chap_body("c2", 600_000, &frame(4, b"TIT2", 0, &utf8(long))),
        ),
        frame(4, b"CHAP", 0x03, &unsynced),
        frame(4, b"CHAP", 0x40, &grouped),
    ]
    .concat()
}

#[test]
fn id3v24_synchsafe_sizes_and_per_frame_flags() {
    let long = "Uzun Başlık ".repeat(20);
    let expected = vec![
        ch(0, "Açılış ÿ"),
        ch(65_000, "İkinci"),
        ch(600_000, long.trim_end()),
    ];
    let frames = v24_frames(&long);
    let file = [tag(4, 0, &frames, 32), mpeg_frames(3)].concat();
    assert_eq!(parse_id3v2(&mut Cursor::new(&file)), expected);
    assert_eq!(from_bytes(&file), expected);
    // The tag-wide flag marks every frame as unsynchronised (here: nothing to undo
    // but the frame that is); an extended header is skipped.
    let ext = [&[0, 0, 0, 6, 1, 0][..], &frames].concat();
    let file = [tag(4, 0x40, &ext, 0), mpeg_frames(3)].concat();
    assert_eq!(from_bytes(&file), expected);
}

#[test]
fn id3v24_plain_frame_sizes_from_old_writers_are_recognised() {
    // 200 bytes written as a plain 0x000000C8 instead of synchsafe 0x00000148.
    let title = "x".repeat(170);
    let body = chap_body("p", 5000, &frame(4, b"TIT2", 0, &utf8(&title)));
    assert!(body.len() > 127 && body.len() < 256);
    let mut f = b"CHAP".to_vec();
    f.extend_from_slice(&(body.len() as u32).to_be_bytes());
    f.extend_from_slice(&[0, 0]);
    f.extend_from_slice(&body);
    let file = [tag(4, 0, &f, 8), mpeg_frames(1)].concat();
    assert_eq!(from_bytes(&file), vec![ch(5000, &title)]);
}

#[test]
fn id3_table_of_contents_order_nesting_and_leftovers() {
    let chap = |id: &str, start: u32, t: &str| {
        frame(
            3,
            b"CHAP",
            0,
            &chap_body(id, start, &frame(3, b"TIT2", 0, &latin1(t))),
        )
    };
    let chaps = [
        chap("a", 0, "A"),
        chap("b", 10_000, "B"),
        chap("c", 20_000, "C"),
        chap("d", 30_000, "D"),
    ]
    .concat();
    let toc =
        |flags: u8, children: &[&str]| frame(3, b"CTOC", 0, &ctoc_body("t", flags, children, &[]));
    // Ordered top-level table: its order, unlisted chapters after it by start.
    let file = tag(3, 0, &[toc(0x03, &["c", "a"]), chaps.clone()].concat(), 0);
    assert_eq!(
        parse_id3v2(&mut Cursor::new(&file)),
        vec![
            ch(20_000, "C"),
            ch(0, "A"),
            ch(10_000, "B"),
            ch(30_000, "D")
        ]
    );
    // read() always sorts by start.
    assert_eq!(
        from_bytes(&file),
        vec![
            ch(0, "A"),
            ch(10_000, "B"),
            ch(20_000, "C"),
            ch(30_000, "D")
        ]
    );
    // Unordered table: by start.
    let file = tag(3, 0, &[toc(0x02, &["c", "a"]), chaps.clone()].concat(), 0);
    assert_eq!(
        parse_id3v2(&mut Cursor::new(&file))[..2],
        [ch(0, "A"), ch(20_000, "C")]
    );
    // No table: by start, whatever the frame order.
    let reversed = [
        chap("d", 30_000, "D"),
        chap("b", 10_000, "B"),
        chap("a", 0, "A"),
    ]
    .concat();
    assert_eq!(
        parse_id3v2(&mut Cursor::new(&tag(3, 0, &reversed, 0))),
        vec![ch(0, "A"), ch(10_000, "B"), ch(30_000, "D")]
    );
    // Nested tables are flattened depth first; a table without the top-level flag
    // that no other table lists is the root.
    let nested = [
        frame(
            3,
            b"CTOC",
            0,
            &ctoc_body("root", 0x01, &["part2", "part1"], &[]),
        ),
        frame(3, b"CTOC", 0, &ctoc_body("part1", 0x01, &["a", "b"], &[])),
        frame(3, b"CTOC", 0, &ctoc_body("part2", 0x01, &["d", "c"], &[])),
        chaps.clone(),
    ]
    .concat();
    let titles: Vec<String> = parse_id3v2(&mut Cursor::new(&tag(3, 0, &nested, 0)))
        .into_iter()
        .map(|c| c.title)
        .collect();
    assert_eq!(titles, ["D", "C", "A", "B"]);
    // An empty tag has none.
    assert!(parse_id3v2(&mut Cursor::new(&tag(4, 0, &[], 0))).is_empty());
    // Tables listing each other end.
    let cycle = [
        frame(3, b"CTOC", 0, &ctoc_body("x", 0x03, &["y", "a"], &[])),
        frame(3, b"CTOC", 0, &ctoc_body("y", 0x01, &["x", "b"], &[])),
        chaps,
    ]
    .concat();
    let found = parse_id3v2(&mut Cursor::new(&tag(3, 0, &cycle, 0)));
    assert_eq!(
        found.iter().map(|c| c.title.as_str()).collect::<Vec<_>>(),
        ["B", "A", "C", "D"]
    );
}

#[test]
fn id3_frames_that_cannot_be_read_are_skipped() {
    let ok = frame(
        3,
        b"CHAP",
        0,
        &chap_body("ok", 1000, &frame(3, b"TIT2", 0, &latin1("Kept"))),
    );
    // Compressed (v2.3 flag 0x80) and encrypted frames are left out.
    let compressed = frame(3, b"CHAP", 0x80, &chap_body("z", 0, &[]));
    let encrypted = frame(3, b"CHAP", 0x40, &chap_body("e", 0, &[]));
    let file = tag(3, 0, &[compressed, encrypted, ok.clone()].concat(), 0);
    assert_eq!(from_bytes(&file), vec![ch(1000, "Kept")]);
    // A CHAP without an element terminator or times, a CTOC listing more children
    // than it has, a title frame with an unknown encoding.
    let broken = [
        frame(3, b"CHAP", 0, b"no terminator"),
        frame(3, b"CHAP", 0, b"id\0\0\0"),
        frame(3, b"CTOC", 0, &[b"t\0\x03\x09a\0".as_slice()].concat()),
        frame(
            3,
            b"CHAP",
            0,
            &chap_body("u", 2000, &frame(3, b"TIT2", 0, &[9, b'?'])),
        ),
        ok,
    ]
    .concat();
    let found = from_bytes(&tag(3, 0, &broken, 0));
    assert_eq!(found, vec![ch(1000, "Kept"), ch(2000, "")]);
    // ID3v2.2 has no chapters.
    let v22 = tag(2, 0, b"TT2\0\0\x04\0abc", 0);
    assert!(from_bytes(&v22).is_empty());
}

// ---------------------------------------------------------------------------------
// Vorbis comments: FLAC and Ogg

fn comments(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn chapter_comments() -> Vec<(String, String)> {
    comments(&[
        ("TITLE", "Book"),
        ("CHAPTER001", "00:00:00.000"),
        ("CHAPTER001NAME", "Intro"),
        ("chapter002", "00:01:02.5"),
        ("Chapter002Name", "Bölüm İki"),
        ("CHAPTER010", "1:00:00"),
        ("CHAPTER010NAME", "Late"),
        ("CHAPTER003", "not a time"),
        ("CHAPTER003NAME", "Dropped"),
        ("CHAPTER004NAME", "No time either"),
        ("CHAPTER005URL", "http://example.invalid"),
    ])
}

fn chapter_expected() -> Vec<Chapter> {
    vec![
        ch(0, "Intro"),
        ch(62_500, "Bölüm İki"),
        ch(3_600_000, "Late"),
    ]
}

/// A Vorbis comment block body (vendor, count, items).
fn comment_block(items: &[(String, String)]) -> Vec<u8> {
    let vendor = b"Lorem tests";
    let mut b = (vendor.len() as u32).to_le_bytes().to_vec();
    b.extend_from_slice(vendor);
    b.extend_from_slice(&(items.len() as u32).to_le_bytes());
    for (k, v) in items {
        let item = format!("{k}={v}");
        b.extend_from_slice(&(item.len() as u32).to_le_bytes());
        b.extend_from_slice(item.as_bytes());
    }
    b
}

/// A FLAC file (fixture writer) whose comments are `items`, with `blocks` inserted
/// after STREAMINFO; its bytes.
fn flac_bytes(dir: &Temp, items: &[(String, String)], blocks: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let path = dir.path("x.flac");
    write_flac(&path, 44_100, 2, Pcm::I16, &sweep(44_100, 2, 4410, 0.5)).expect("flac");
    let refs: Vec<(&str, &str)> = items
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    flac_add_metadata(&path, &refs, blocks).expect("metadata");
    std::fs::read(&path).expect("read")
}

#[test]
fn flac_vorbis_chapters_end_to_end() {
    let dir = Temp::new("flac");
    let path = dir.path("book.flac");
    write_flac(&path, 44_100, 2, Pcm::I16, &sweep(44_100, 2, 4410, 0.5)).expect("flac");
    let items = chapter_comments();
    let refs: Vec<(&str, &str)> = items
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    flac_add_metadata(&path, &refs, &[]).expect("metadata");
    assert_eq!(read(&path), chapter_expected());
    let bytes = std::fs::read(&path).expect("read");
    assert_eq!(parse_flac(&mut Cursor::new(&bytes)), chapter_expected());
    // Behind an ID3v2 tag the FLAC comments still win over ID3 chapters.
    let id3 = tag(3, 0, &frame(3, b"CHAP", 0, &chap_body("x", 7, &[])), 0);
    let both = [id3.clone(), bytes].concat();
    assert_eq!(from_bytes(&both), chapter_expected());
    // Without chapter comments the ID3 ones are used.
    let plain = flac_bytes(&dir, &comments(&[("TITLE", "x")]), &[]);
    assert_eq!(from_bytes(&[id3, plain].concat()), vec![ch(7, "")]);
}

#[test]
fn chapter_numbers_pair_by_value_and_titles_are_capped() {
    let found = parse_vorbis_chapters([
        ("CHAPTER1", "00:00:05"),
        ("CHAPTER0001NAME", "Same number"),
        ("CHAPTER1NAME", "Second name ignored"),
        ("CHAPTER", "00:00:01"),
        ("CHAPTERXNAME", "x"),
        ("CHAPTER2", "00:00:06"),
    ]);
    assert_eq!(found, vec![ch(5000, "Same number"), ch(6000, "")]);
    let long = "ü".repeat(2000);
    let found = parse_vorbis_chapters([("CHAPTER001", "0"), ("CHAPTER001NAME", long.as_str())]);
    assert_eq!(found[0].title, "ü".repeat(MAX_TITLE_BYTES / 2));
    let padded = parse_vorbis_chapters([("CHAPTER001", "0"), ("CHAPTER001NAME", "  Trim me \0")]);
    assert_eq!(padded[0].title, "Trim me");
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

fn ogg_page(serial: u32, sequence: u32, flags: u8, lacing: &[u8], data: &[u8]) -> Vec<u8> {
    let mut p = b"OggS".to_vec();
    p.push(0);
    p.push(flags);
    p.extend_from_slice(&u64::from(sequence).to_le_bytes());
    p.extend_from_slice(&serial.to_le_bytes());
    p.extend_from_slice(&sequence.to_le_bytes());
    p.extend_from_slice(&[0; 4]);
    p.push(u8::try_from(lacing.len()).expect("segments"));
    p.extend_from_slice(lacing);
    p.extend_from_slice(data);
    let crc = ogg_crc(&p);
    p[22..26].copy_from_slice(&crc.to_le_bytes());
    p
}

/// The pages of one logical stream: each packet starts a page and continues on more
/// when it needs over 255 segments; the first page opens the stream, the last ends it.
fn ogg_pages(serial: u32, packets: &[Vec<u8>]) -> Vec<Vec<u8>> {
    let mut pages = Vec::new();
    let mut sequence = 0;
    for (i, packet) in packets.iter().enumerate() {
        let mut lacing = vec![255u8; packet.len() / 255];
        lacing.push((packet.len() % 255) as u8);
        let parts: Vec<&[u8]> = lacing.chunks(255).collect();
        let mut at = 0;
        for (k, part) in parts.iter().enumerate() {
            let len: usize = part.iter().map(|&l| usize::from(l)).sum();
            let mut flags = 0;
            if k > 0 {
                flags |= 1;
            }
            if sequence == 0 {
                flags |= 2;
            }
            if i + 1 == packets.len() && k + 1 == parts.len() {
                flags |= 4;
            }
            pages.push(ogg_page(
                serial,
                sequence,
                flags,
                part,
                &packet[at..at + len],
            ));
            sequence += 1;
            at += len;
        }
    }
    pages
}

fn opus_packets(items: &[(String, String)], audio: usize) -> Vec<Vec<u8>> {
    let mut head = b"OpusHead".to_vec();
    head.extend_from_slice(&[1, 2]);
    head.extend_from_slice(&312u16.to_le_bytes());
    head.extend_from_slice(&48_000u32.to_le_bytes());
    head.extend_from_slice(&[0, 0, 0]);
    let tags = [b"OpusTags".to_vec(), comment_block(items)].concat();
    let mut packets = vec![head, tags];
    packets.extend(std::iter::repeat_n(vec![0xFC, 0xFF, 0xFE], audio));
    packets
}

fn opus_file(items: &[(String, String)]) -> Vec<u8> {
    ogg_pages(0x4C4F_5245, &opus_packets(items, 4)).concat()
}

#[test]
fn opus_vorbis_and_ogg_flac_chapters() {
    let items = chapter_comments();
    let opus = opus_file(&items);
    assert_eq!(parse_ogg(&mut Cursor::new(&opus)), chapter_expected());
    assert_eq!(from_bytes(&opus), chapter_expected());

    let mut id = b"\x01vorbis".to_vec();
    id.extend_from_slice(&[0, 0, 0, 0, 2, 0x44, 0xAC, 0, 0]);
    id.extend_from_slice(&[0; 12]);
    id.extend_from_slice(&[0xB8, 1]);
    let comment = [b"\x03vorbis".to_vec(), comment_block(&items), vec![1]].concat();
    let setup = [b"\x05vorbis".to_vec(), vec![0x42; 100]].concat();
    let vorbis = ogg_pages(7, &[id, comment, setup, vec![0; 10]]).concat();
    assert_eq!(from_bytes(&vorbis), chapter_expected());

    let mut first = vec![0x7F];
    first.extend_from_slice(b"FLAC\x01\x00\x00\x01fLaC");
    first.extend_from_slice(&[0, 0, 0, 34]);
    first.extend_from_slice(&[0; 34]);
    let block = comment_block(&items);
    let mut second = vec![0x84];
    second.extend_from_slice(&(block.len() as u32).to_be_bytes()[1..]);
    second.extend(block);
    let ogg_flac = ogg_pages(9, &[first, second, vec![0xFF, 0xF8, 0, 0]]).concat();
    assert_eq!(from_bytes(&ogg_flac), chapter_expected());
}

#[test]
fn ogg_comment_packet_across_pages_between_other_streams() {
    // A 70 000-byte picture comment before the chapters makes the comment packet
    // span two pages; a second logical stream (unknown codec) is interleaved.
    let mut items = comments(&[("METADATA_BLOCK_PICTURE", "")]);
    items[0].1 = "A".repeat(70_000);
    items.extend(chapter_comments());
    let opus = ogg_pages(0x1111, &opus_packets(&items, 3));
    assert_eq!(opus.len(), 1 + 2 + 3, "the comment packet spans two pages");
    let other = ogg_pages(
        0x2222,
        &[
            [b"fishead\0".to_vec(), vec![0; 56]].concat(),
            vec![1; 300],
            vec![2; 300],
            vec![3; 300],
            Vec::new(),
        ],
    );
    let mut file = Vec::new();
    file.extend_from_slice(&other[0]);
    file.extend_from_slice(&opus[0]);
    let (mut a, mut b) = (other[1..].iter(), opus[1..].iter());
    loop {
        let (x, y) = (a.next(), b.next());
        if x.is_none() && y.is_none() {
            break;
        }
        file.extend(x.into_iter().flatten());
        file.extend(y.into_iter().flatten());
    }
    assert_eq!(from_bytes(&file), chapter_expected());
    // Only the beginning-of-stream pages decide the stream: an Ogg file whose first
    // stream is unknown and has no known sibling gives nothing.
    assert!(from_bytes(&other.concat()).is_empty());
}

// ---------------------------------------------------------------------------------
// Bounded reading

#[test]
fn only_container_structure_is_read() {
    let dir = Temp::new("bounded");
    // MP3: a tag, then 5 MB of frames.
    let mp3 = [tag(3, 0, &v23_frames(), 0), mpeg_frames(12_000)].concat();
    let (found, bytes) = counted(&mp3);
    assert_eq!(found, v23_expected());
    assert!(bytes < 16 * 1024, "MP3: {bytes} bytes read");
    // A podcast: 40 chapters, each with a 256 KiB picture before (or after) its title,
    // in a 10 MB tag of ID3v2.4.
    let mut frames = Vec::new();
    let mut expected = Vec::new();
    for i in 0..40u32 {
        let picture = frame(4, b"APIC", 0, &vec![0xFF; 256 << 10]);
        let title = frame(4, b"TIT2", 0, &utf8(&format!("Segment {i}")));
        let embedded = if i % 2 == 0 {
            [picture, title].concat()
        } else {
            [title, picture].concat()
        };
        frames.extend(frame(
            4,
            b"CHAP",
            0,
            &chap_body(&format!("s{i}"), i * 90_000, &embedded),
        ));
        expected.push(ch(u64::from(i) * 90_000, &format!("Segment {i}")));
    }
    let podcast = [tag(4, 0, &frames, 0), mpeg_frames(10)].concat();
    let (found, bytes) = counted(&podcast);
    assert_eq!(found, expected);
    assert!(
        bytes < 16 * 1024,
        "podcast: {bytes} bytes read of {}",
        podcast.len()
    );
    // MP4: 5 MB of mdat before moov.
    let mut qt = Qt::new(600, &qt_chapters());
    qt.mdat_first = true;
    qt.audio_bytes = 5 << 20;
    let (found, bytes) = counted(&qt.build());
    assert_eq!(found, qt_expected());
    assert!(bytes < 16 * 1024, "MP4: {bytes} bytes read");
    // FLAC: a 1 MiB block before the comments, which hold a 1 MB picture item.
    let mut items = comments(&[("METADATA_BLOCK_PICTURE", "")]);
    items[0].1 = "B".repeat(1 << 20);
    items.extend(chapter_comments());
    let flac = flac_bytes(&dir, &items, &[(2, vec![0x5A; 1 << 20])]);
    let (found, bytes) = counted(&flac);
    assert_eq!(found, chapter_expected());
    assert!(bytes < 16 * 1024, "FLAC: {bytes} bytes read");
    // Opus: the same picture item, then 20 000 audio pages.
    let ogg = ogg_pages(5, &opus_packets(&items, 20_000)).concat();
    let (found, bytes) = counted(&ogg);
    assert_eq!(found, chapter_expected());
    assert!(bytes < 64 * 1024, "Ogg: {bytes} bytes read");
}

// ---------------------------------------------------------------------------------
// 1000 chapters

fn thousand() -> Vec<Chapter> {
    (0..1000u64)
        .map(|i| ch(i * 61_000 + i, &format!("Chapter {i:04}")))
        .collect()
}

#[test]
fn files_with_1000_chapters() {
    let expected = thousand();
    let t = Instant::now();

    // QuickTime chapter track in milliseconds.
    let qt: Vec<(u32, String)> = expected
        .iter()
        .map(|c| (c.start_ms as u32, c.title.clone()))
        .collect();
    assert_eq!(from_bytes(&Qt::new(1000, &qt).build()), expected);

    // Nero chpl with mp4v2's four-byte count.
    let nero: Vec<(u64, String)> = expected
        .iter()
        .map(|c| (c.start_ms * 10_000, c.title.clone()))
        .collect();
    let moov = atom(b"moov", &atom(b"udta", &chpl(&nero)));
    assert_eq!(
        from_bytes(&[atom(b"ftyp", b"M4B \0\0\0\0"), moov].concat()),
        expected
    );

    // ID3v2.4: a top-level table of four nested tables of 250 chapters each (a table
    // lists at most 255 entries).
    let ids: Vec<String> = (0..1000).map(|i| format!("ch{i}")).collect();
    let mut frames = frame(
        4,
        b"CTOC",
        0,
        &ctoc_body("root", 0x03, &["p0", "p1", "p2", "p3"], &[]),
    );
    for p in 0..4 {
        let children: Vec<&str> = ids[p * 250..(p + 1) * 250]
            .iter()
            .map(String::as_str)
            .collect();
        frames.extend(frame(
            4,
            b"CTOC",
            0,
            &ctoc_body(&format!("p{p}"), 0x01, &children, &[]),
        ));
    }
    for (i, c) in expected.iter().enumerate().rev() {
        let title = frame(4, b"TIT2", 0, &utf8(&c.title));
        frames.extend(frame(
            4,
            b"CHAP",
            0,
            &chap_body(&ids[i], c.start_ms as u32, &title),
        ));
    }
    let mp3 = [tag(4, 0, &frames, 0), mpeg_frames(2)].concat();
    assert_eq!(parse_id3v2(&mut Cursor::new(&mp3)), expected);
    assert_eq!(from_bytes(&mp3), expected);

    // Vorbis comments, in FLAC and Opus.
    let mut items = Vec::new();
    for (i, c) in expected.iter().enumerate() {
        let ms = c.start_ms;
        let time = format!(
            "{:02}:{:02}:{:02}.{:03}",
            ms / 3_600_000,
            ms / 60_000 % 60,
            ms / 1000 % 60,
            ms % 1000
        );
        items.push((format!("CHAPTER{i:03}"), time));
        items.push((format!("CHAPTER{i:03}NAME"), c.title.clone()));
    }
    let dir = Temp::new("thousand");
    let flac = flac_bytes(&dir, &items, &[]);
    assert_eq!(from_bytes(&flac), expected);
    assert_eq!(from_bytes(&opus_file(&items)), expected);

    assert!(t.elapsed() < Duration::from_secs(20), "{:?}", t.elapsed());
}

#[test]
fn chapter_counts_are_capped() {
    // An stts claiming 4 billion samples, an stsz giving every one size 1, and a
    // chunk taking them all: at most MAX_CHAPTERS chapters.
    let stbl = [
        full(b"stsd", 0, &words(&[0])),
        full(b"stts", 0, &words(&[1, u32::MAX, 1])),
        full(b"stsc", 0, &words(&[1, 1, u32::MAX, 1])),
        full(b"stsz", 0, &words(&[1, u32::MAX])),
        full(b"stco", 0, &words(&[1, 0])),
    ]
    .concat();
    let text = [
        tkhd(2, 0),
        atom(
            b"mdia",
            &[
                mdhd(1000, 0),
                hdlr(b"text"),
                atom(b"minf", &atom(b"stbl", &stbl)),
            ]
            .concat(),
        ),
    ]
    .concat();
    let audio = [
        tkhd(1, 0),
        atom(b"tref", &atom(b"chap", &words(&[2]))),
        atom(b"mdia", &hdlr(b"soun")),
    ]
    .concat();
    let moov = atom(
        b"moov",
        &[atom(b"trak", &audio), atom(b"trak", &text)].concat(),
    );
    let file = [atom(b"ftyp", b"M4A \0\0\0\0"), moov].concat();
    let t = Instant::now();
    let found = parse_mp4(&mut Cursor::new(&file));
    assert_eq!(found.len(), MAX_CHAPTERS);
    assert_eq!(normalize(found).len(), MAX_CHAPTERS);
    assert!(t.elapsed() < Duration::from_secs(20), "{:?}", t.elapsed());
    // Vorbis numbers past the cap are dropped.
    let many: Vec<(String, String)> = (0..MAX_CHAPTERS + 50)
        .map(|i| (format!("CHAPTER{i}"), format!("{i}")))
        .collect();
    let found = parse_vorbis_chapters(many.iter().map(|(k, v)| (k.as_str(), v.as_str())));
    assert_eq!(found.len(), MAX_CHAPTERS);
}

// ---------------------------------------------------------------------------------
// Damage

#[test]
fn damaged_and_truncated_files_never_panic() {
    let dir = Temp::new("damage");
    let mut qt = Qt::new(600, &qt_chapters());
    qt.chpl = Some(chpl(&[(0u64, "n")]));
    survives_damage("qt", &qt.build(), 3000);
    let mut qt = Qt::new(600, &qt_chapters());
    qt.layout = Layout::Mixed;
    qt.large_moov = true;
    qt.mdat_to_end = true;
    qt.utf16 = true;
    survives_damage("qt64", &qt.build(), 3000);
    survives_damage(
        "id3v23",
        &[tag(3, 0, &v23_frames(), 8), mpeg_frames(1)].concat(),
        3000,
    );
    survives_damage(
        "id3v23-unsync",
        &[
            tag(3, 0x80, &unsynchronise(&v23_frames()), 8),
            mpeg_frames(1),
        ]
        .concat(),
        3000,
    );
    survives_damage(
        "id3v24",
        &[tag(4, 0, &v24_frames("long title"), 8)].concat(),
        3000,
    );
    survives_damage("flac", &flac_bytes(&dir, &chapter_comments(), &[]), 2000);
    let mut items = comments(&[("PAD", "")]);
    items[0].1 = "p".repeat(66_000);
    items.extend(chapter_comments());
    survives_damage(
        "opus",
        &ogg_pages(3, &opus_packets(&items, 2)).concat(),
        2000,
    );
}

#[test]
fn malformed_structures_end_quickly() {
    let t = Instant::now();
    // MP4: a box smaller than its header, a moov claiming far more than the file.
    assert!(from_bytes(&[&4u32.to_be_bytes()[..], b"ftyp", &[0; 16]].concat()).is_empty());
    let udta = atom(b"udta", &chpl(&[(0u64, "Big")]));
    let mut moov = atom(b"moov", &udta);
    moov[..4].copy_from_slice(&0x7FFF_FFFFu32.to_be_bytes());
    assert_eq!(
        from_bytes(&[atom(b"ftyp", b"M4A \0\0\0\0"), moov].concat()),
        vec![ch(0, "Big")]
    );
    // 200 000 empty boxes in moov: the box budget ends the walk.
    let mut body = Vec::new();
    for _ in 0..200_000 {
        body.extend_from_slice(&[0, 0, 0, 8, b'f', b'r', b'e', b'e']);
    }
    body.extend(udta);
    let file = [atom(b"ftyp", b"M4A \0\0\0\0"), atom(b"moov", &body)].concat();
    assert!(from_bytes(&file).is_empty());
    // ID3: 150 000 empty frames, then a chapter the frame budget never reaches.
    let mut frames = Vec::new();
    for _ in 0..150_000 {
        frames.extend(frame(3, b"TXXX", 0, &[]));
    }
    frames.extend(frame(3, b"CHAP", 0, &chap_body("late", 1, &[])));
    assert!(from_bytes(&tag(3, 0, &frames, 0)).is_empty());
    // ID3: a frame larger than the tag, a tag larger than the file.
    let mut f = frame(3, b"CHAP", 0, &chap_body("a", 1, &[]));
    f[4..8].copy_from_slice(&0x0FFF_FFFFu32.to_be_bytes());
    assert!(from_bytes(&tag(3, 0, &f, 0)).is_empty());
    let mut big = tag(4, 0, &frame(4, b"CHAP", 0, &chap_body("a", 1, &[])), 0);
    big[6..10].copy_from_slice(&[0x7F; 4]);
    assert_eq!(from_bytes(&big), vec![ch(1, "")]);
    // Vorbis comments claiming 4 billion items, or one item of 4 GB.
    let mut block = comment_block(&chapter_comments());
    block[15..19].copy_from_slice(&u32::MAX.to_le_bytes());
    let ogg = ogg_pages(
        1,
        &[
            opus_packets(&[], 0)[0].clone(),
            [b"OpusTags".to_vec(), block].concat(),
        ],
    );
    assert_eq!(from_bytes(&ogg.concat()), chapter_expected());
    let mut block = comment_block(&chapter_comments());
    block[19..23].copy_from_slice(&u32::MAX.to_le_bytes());
    let ogg = ogg_pages(
        1,
        &[
            opus_packets(&[], 0)[0].clone(),
            [b"OpusTags".to_vec(), block].concat(),
        ],
    );
    assert!(from_bytes(&ogg.concat()).is_empty());
    // FLAC: blocks that never say "last", running into garbage.
    let mut flac = b"fLaC".to_vec();
    for _ in 0..3000 {
        flac.extend_from_slice(&[0x02, 0, 0, 1, 0]);
    }
    assert!(from_bytes(&flac).is_empty());
    // Ogg: a lacing table cut short, a stream whose pages never come.
    let opus = opus_file(&chapter_comments());
    assert!(from_bytes(&opus[..30]).is_empty());
    let first_page = ogg_pages(1, &opus_packets(&[], 0))[0].clone();
    assert!(from_bytes(&first_page).is_empty());
    assert!(t.elapsed() < Duration::from_secs(30), "{:?}", t.elapsed());
}

// ---------------------------------------------------------------------------------
// Helpers and entry points

#[test]
fn chapter_times_parse() {
    let cases = [
        ("00:00:00.000", Some(0)),
        ("00:01:02.500", Some(62_500)),
        ("01:02:03.5", Some(3_723_500)),
        ("1:02:03", Some(3_723_000)),
        ("02:03", Some(123_000)),
        ("75", Some(75_000)),
        ("00:00:01.05", Some(1_050)),
        ("00:00:01.123456", Some(1_123)),
        ("00:00:01,250", Some(1_250)),
        (" 00:00:02.0 ", Some(2_000)),
        ("100:00:00.000", Some(360_000_000)),
        ("00:00:00.", Some(0)),
        ("", None),
        ("abc", None),
        ("1:2:3:4", None),
        ("00:-1:00", None),
        ("00::00", None),
        (":00", None),
        ("00:00:00.5x", None),
        ("1.5.5", None),
        ("99999999999999999999:00", None),
        ("+1", None),
    ];
    for (text, expected) in cases {
        assert_eq!(parse_time(text), expected, "{text:?}");
    }
}

#[test]
fn normalize_sorts_and_merges_equal_starts() {
    let found = normalize(vec![
        ch(5000, "B"),
        ch(0, ""),
        ch(0, "A"),
        ch(5000, "dup"),
        ch(1000, "X"),
    ]);
    assert_eq!(found, vec![ch(0, "A"), ch(1000, "X"), ch(5000, "B")]);
    assert!(normalize(Vec::new()).is_empty());
}

#[test]
fn read_handles_files_without_chapters() {
    let dir = Temp::new("none");
    assert!(read(&dir.path("missing.m4b")).is_empty());
    assert!(read(&dir.0).is_empty());
    let wav = dir.path("a.wav");
    write_wav(&wav, 44_100, 2, Pcm::I16, &sweep(44_100, 2, 441, 0.5)).expect("wav");
    assert!(read(&wav).is_empty());
    let empty = dir.path("empty.mp3");
    std::fs::write(&empty, b"").expect("write");
    assert!(read(&empty).is_empty());
    std::fs::write(&empty, b"ID3").expect("write");
    assert!(read(&empty).is_empty());
    let mp3 = dir.path("plain.mp3");
    std::fs::write(&mp3, mpeg_frames(4)).expect("write");
    assert!(read(&mp3).is_empty());
    let m4b = dir.path("book.m4b");
    std::fs::write(&m4b, Qt::new(600, &qt_chapters()).build()).expect("write");
    assert_eq!(read(&m4b), qt_expected());
    let tagged = dir.path("book.mp3");
    std::fs::write(
        &tagged,
        [tag(3, 0, &v23_frames(), 0), mpeg_frames(4)].concat(),
    )
    .expect("write");
    assert_eq!(read(&tagged), v23_expected());
    let opus = dir.path("book.opus");
    std::fs::write(&opus, opus_file(&chapter_comments())).expect("write");
    assert_eq!(read(&opus), chapter_expected());
}

#[test]
fn quicktime_titles_are_capped_and_trimmed() {
    let long = "é".repeat(1500);
    let found = from_bytes(&Qt::new(1000, &[(0, long.as_str()), (10, "  spaced  ")]).build());
    assert_eq!(found[0].title, "é".repeat(MAX_TITLE_BYTES / 2));
    assert_eq!(found[1].title, "spaced");
    let mut qt = Qt::new(1000, &[(0, long.as_str())]);
    qt.utf16 = true;
    assert_eq!(
        from_bytes(&qt.build())[0].title,
        "é".repeat(MAX_TITLE_BYTES / 2)
    );
}

//! Ratings and play counts in tags (`tags::stats`): every convention the reader knows,
//! on real files of each format, with its scales, boundaries and priority rules; round
//! trips through the writer for every writable format (other fields, covers and audio
//! kept, unchanged rewrites, clearing); read-only, unknown and missing files; and an
//! `Edit::Stats` through the tag writer thread.

use lofty::ape::{ApeFile, ApeItem, ApeTag};
use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::AudioFile;
use lofty::flac::FlacFile;
use lofty::id3::v2::{Frame, Id3v2Tag, Id3v2Version, PopularimeterFrame};
use lofty::iff::aiff::AiffFile;
use lofty::iff::wav::WavFile;
use lofty::mp4::{Atom, AtomData, AtomIdent, Mp4File};
use lofty::mpeg::MpegFile;
use lofty::ogg::OpusFile;
use lofty::tag::{ItemValue, TagExt};
use lofty::wavpack::WavPackFile;
use lorem::audio::fixtures::{self, sweep, Pcm};
use lorem::tags::fields::{self, Field};
use lorem::tags::read::read;
use lorem::tags::stats::{merge, read_stats, write_stats, MergePolicy, Source, TagKind, TagStats};
use lorem::tags::write::{self, Edit};
use std::borrow::Cow;
use std::fs::File;
use std::path::{Path, PathBuf};

struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Temp {
        let dir =
            std::env::temp_dir().join(format!("lorem-tagstats-{}-{name}", std::process::id()));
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

const WMP: &str = "Windows Media Player 9 Series";
const ITUNES: &str = "com.apple.iTunes";

fn stats(rating: Option<u8>, play_count: Option<u32>) -> TagStats {
    TagStats {
        rating,
        play_count,
        ..TagStats::default()
    }
}

/// Rating and play count read from the file.
fn values(path: &Path) -> (Option<u8>, Option<u32>) {
    let s = read_stats(path).expect("read_stats");
    (s.rating, s.play_count)
}

fn source(tag: TagKind, item: &str) -> Option<Source> {
    Some(Source {
        tag,
        item: item.into(),
    })
}

/// Both sources read from the file.
fn sources(path: &Path) -> (Option<Source>, Option<Source>) {
    let s = read_stats(path).expect("read_stats");
    (s.rating_source, s.play_count_source)
}

fn set(name: &str, values: &[&str]) -> Edit {
    Edit::Set {
        name: name.into(),
        values: values.iter().map(|s| s.to_string()).collect(),
    }
}

fn png() -> Vec<u8> {
    let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
    v.extend((0u8..200).map(|i| i.wrapping_mul(37)));
    v
}

// ---- fixtures ----

/// Writes a fixture file.
type Maker = fn(&Path);

fn mp3(path: &Path) {
    fixtures::write_mp3_silent(path, 2, 10).expect("mp3");
}

fn flac(path: &Path) {
    let samples = sweep(44_100, 2, 4_410, 0.5);
    fixtures::write_flac(path, 44_100, 2, Pcm::I16, &samples).expect("flac");
}

fn opus(path: &Path) {
    fixtures::write_opus_silent(path, 2, 10).expect("opus");
}

fn wavpack(path: &Path) {
    let fixture = fixtures::WavPackFixture {
        rate: 44_100,
        channels: 2,
        pcm: Pcm::I16,
        hybrid_bits: None,
        correction: false,
    };
    fixtures::write_wavpack(path, &sweep(44_100, 2, 4_410, 0.5), &fixture).expect("wv");
}

fn monkey(path: &Path) {
    let samples = sweep(44_100, 2, 4_410, 0.5);
    let level = lorem::sys::ape::LEVEL_FAST;
    fixtures::write_ape(path, 44_100, 2, Pcm::I16, &samples, level).expect("ape");
}

fn m4a(path: &Path) {
    fixtures::write_m4a_stub(path, 44_100, 2, 43).expect("m4a");
}

fn wav(path: &Path) {
    fixtures::write_wav(path, 8000, 2, Pcm::I16, &[0.0; 1600]).expect("wav");
}

fn aiff(path: &Path) {
    fixtures::write_aiff(path, 8000, 2, Pcm::I16, &[0.0; 1600]).expect("aiff");
}

fn prepend(path: &Path, head: &[u8]) {
    let mut data = head.to_vec();
    data.extend(std::fs::read(path).expect("bytes"));
    std::fs::write(path, data).expect("write");
}

// ---- raw ID3v2 ----

fn synchsafe(n: usize) -> [u8; 4] {
    let n = u32::try_from(n).expect("size");
    [
        (n >> 21) as u8 & 0x7F,
        (n >> 14) as u8 & 0x7F,
        (n >> 7) as u8 & 0x7F,
        n as u8 & 0x7F,
    ]
}

/// An ID3v2.`version` tag (3 or 4) of `(id, body)` frames, built byte by byte so that any
/// body (long counters, missing parts, garbage) can be tried.
fn raw_id3(version: u8, frames: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut body = Vec::new();
    for (id, data) in frames {
        body.extend_from_slice(id.as_bytes());
        if version == 4 {
            body.extend_from_slice(&synchsafe(data.len()));
        } else {
            body.extend_from_slice(&u32::try_from(data.len()).expect("size").to_be_bytes());
        }
        body.extend_from_slice(&[0, 0]);
        body.extend_from_slice(data);
    }
    let mut tag = b"ID3".to_vec();
    tag.extend_from_slice(&[version, 0, 0]);
    tag.extend_from_slice(&synchsafe(body.len()));
    tag.extend(body);
    tag
}

/// A POPM frame: e-mail, rating byte, counter bytes as given.
fn popm(email: &str, rating: u8, counter: &[u8]) -> (&'static str, Vec<u8>) {
    let mut b = email.as_bytes().to_vec();
    b.push(0);
    b.push(rating);
    b.extend_from_slice(counter);
    ("POPM", b)
}

fn pcnt(counter: &[u8]) -> (&'static str, Vec<u8>) {
    ("PCNT", counter.to_vec())
}

/// A TXXX frame in ISO-8859-1 (ASCII here).
fn txxx(description: &str, value: &str) -> (&'static str, Vec<u8>) {
    let mut b = vec![0];
    b.extend_from_slice(description.as_bytes());
    b.push(0);
    b.extend_from_slice(value.as_bytes());
    ("TXXX", b)
}

/// A silent MP3 behind an ID3v2.4 tag of `frames`.
fn mp3_with(path: &Path, frames: &[(&str, Vec<u8>)]) {
    mp3(path);
    prepend(path, &raw_id3(4, frames));
}

// ---- foreign tags written with lofty ----

/// Saves `frames` as the file's ID3v2 tag (MP3, WAV, AIFF).
fn put_id3v2(path: &Path, frames: Vec<Frame<'static>>) {
    let mut tag = Id3v2Tag::new();
    for f in frames {
        tag.insert(f);
    }
    tag.save_to_path(path, WriteOptions::default())
        .expect("id3v2 save");
}

fn popm_frame(email: &str, rating: u8, counter: u64) -> Frame<'static> {
    Frame::Popularimeter(PopularimeterFrame::new(email.into(), rating, counter))
}

/// Replaces the Vorbis comments of an Opus file.
fn put_opus_comments(path: &Path, items: &[(&str, &str)]) {
    let mut f = File::open(path).expect("open");
    let mut vc = OpusFile::read_from(&mut f, ParseOptions::new())
        .expect("opus")
        .remove_vorbis_comments();
    drop(f);
    for (k, v) in items {
        vc.push(k.to_string(), v.to_string());
    }
    vc.save_to_path(path, WriteOptions::default())
        .expect("opus save");
}

/// Saves `items` as the file's APEv2 tag (WavPack, Monkey's Audio, MP3).
fn put_ape(path: &Path, items: &[(&str, &str)]) {
    let mut ape = ApeTag::new();
    for (k, v) in items {
        let item = ApeItem::new(k.to_string(), ItemValue::Text(v.to_string())).expect("item");
        ape.insert(item);
    }
    ape.save_to_path(path, WriteOptions::default())
        .expect("ape save");
}

fn freeform(mean: &'static str, name: &'static str) -> AtomIdent<'static> {
    AtomIdent::Freeform {
        mean: Cow::Borrowed(mean),
        name: Cow::Borrowed(name),
    }
}

/// Adds atoms to the `ilst` of an MP4 file.
fn put_mp4(path: &Path, atoms: Vec<Atom<'static>>) {
    let mut file = File::open(path).expect("open");
    let mut mp4 = Mp4File::read_from(&mut file, ParseOptions::new()).expect("mp4");
    drop(file);
    let mut ilst = mp4.remove_ilst().unwrap_or_default();
    for a in atoms {
        ilst.insert(a);
    }
    ilst.save_to_path(path, WriteOptions::default())
        .expect("mp4 save");
}

// ---- tags as written ----

/// The ID3v2 tag of an MP3, WAV or AIFF file.
fn id3v2(path: &Path) -> Option<Id3v2Tag> {
    let mut f = File::open(path).expect("open");
    let o = ParseOptions::new();
    match path.extension().and_then(|e| e.to_str()) {
        Some("mp3") => MpegFile::read_from(&mut f, o)
            .expect("mp3")
            .id3v2()
            .cloned(),
        Some("wav") => WavFile::read_from(&mut f, o).expect("wav").id3v2().cloned(),
        Some("aiff") => AiffFile::read_from(&mut f, o)
            .expect("aiff")
            .id3v2()
            .cloned(),
        _ => None,
    }
}

/// The stats frames of a file's ID3v2 tag, sorted: `POPM <e-mail> <rating> <counter>`,
/// `PCNT <bytes>`, `TXXX <description>=<value>`.
fn stat_frames(path: &Path) -> Vec<String> {
    let tag = id3v2(path).expect("ID3v2 tag");
    let mut out: Vec<String> = tag
        .into_iter()
        .filter_map(|f| match f {
            Frame::Popularimeter(p) => Some(format!("POPM {} {} {}", p.email, p.rating, p.counter)),
            Frame::Binary(b) if b.id().as_str() == "PCNT" => Some(format!("PCNT {:?}", b.data)),
            Frame::UserText(u) => Some(format!("TXXX {}={}", u.description, u.content)),
            _ => None,
        })
        .collect();
    out.sort();
    out
}

fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
    v.iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// The Vorbis comments of a FLAC or Opus file, in order.
fn comments(path: &Path) -> Vec<(String, String)> {
    let mut f = File::open(path).expect("open");
    let o = ParseOptions::new();
    let vc = if path.extension().is_some_and(|e| e == "flac") {
        let flac = FlacFile::read_from(&mut f, o).expect("flac");
        flac.vorbis_comments().cloned().unwrap_or_default()
    } else {
        OpusFile::read_from(&mut f, o)
            .expect("opus")
            .vorbis_comments()
            .clone()
    };
    vc.items()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// The text items of a file's APEv2 tag (WavPack, Monkey's Audio, MP3), in order.
fn ape_items(path: &Path) -> Vec<(String, String)> {
    let mut f = File::open(path).expect("open");
    let o = ParseOptions::new();
    let ape = match path.extension().and_then(|e| e.to_str()) {
        Some("wv") => WavPackFile::read_from(&mut f, o)
            .expect("wv")
            .ape()
            .cloned(),
        Some("ape") => ApeFile::read_from(&mut f, o).expect("ape").ape().cloned(),
        _ => MpegFile::read_from(&mut f, o).expect("mp3").ape().cloned(),
    };
    ape.map(|t| {
        t.into_iter()
            .filter_map(|i| match i.value() {
                ItemValue::Text(v) => Some((i.key().to_string(), v.clone())),
                _ => None,
            })
            .collect()
    })
    .unwrap_or_default()
}

/// The first value of an MP4 atom.
fn mp4_atom(path: &Path, ident: &AtomIdent<'_>) -> Option<AtomData> {
    let mut f = File::open(path).expect("open");
    let mp4 = Mp4File::read_from(&mut f, ParseOptions::new()).expect("mp4");
    let data = mp4.ilst()?.get(ident)?.data().next().cloned();
    data
}

/// Decodes the whole file with Lorem's own decoders.
fn decode_all(path: &Path) -> Vec<f32> {
    let mut d = lorem::audio::decoder::open(path).expect("decoder");
    let ch = usize::from(d.spec().channels.max(1));
    let mut out = Vec::new();
    let mut buf = vec![0.0f32; 1024 * ch];
    loop {
        let n = d.read(&mut buf).expect("decode");
        if n == 0 {
            return out;
        }
        out.extend_from_slice(&buf[..n * ch]);
    }
}

// ---- reading ----

#[test]
fn files_without_stats_read_as_default() {
    let tmp = Temp::new("none");
    let makers: [(&str, Maker); 8] = [
        ("a.mp3", mp3),
        ("a.flac", flac),
        ("a.opus", opus),
        ("a.wv", wavpack),
        ("a.ape", monkey),
        ("a.m4a", m4a),
        ("a.wav", wav),
        ("a.aiff", aiff),
    ];
    for (name, make) in makers {
        let path = tmp.path(name);
        make(&path);
        assert_eq!(
            read_stats(&path),
            Ok(TagStats::default()),
            "{name} untagged"
        );
        // Ordinary tags hold no stats either.
        let edits = [
            set("Title", &["Başlık"]),
            set("Artist", &["Sanatçı"]),
            set("MOOD", &["Neşeli"]),
            set("Comment", &["5 stars"]),
            Edit::Cover { data: png() },
        ];
        write::write(&path, &edits).expect("fields");
        assert_eq!(read_stats(&path), Ok(TagStats::default()), "{name} tagged");
    }
    // RIFF INFO only.
    let path = tmp.path("info.wav");
    let tags = fixtures::InfoTags {
        title: "Paper Boats".into(),
        artist: "Northern Static".into(),
        album: "Low Tide Radio".into(),
        genre: "Indie Rock".into(),
        date: "2019".into(),
        track: 3,
    };
    fixtures::write_wav_tagged(&path, 8000, 2, Pcm::I16, &[0.0; 1600], &tags).expect("wav");
    assert_eq!(read_stats(&path), Ok(TagStats::default()));
    // DSD with and without ID3v2.
    let path = tmp.path("a.dsf");
    fixtures::write_dsf(&path, 2_822_400, 1, 28_224, None).expect("dsf");
    assert_eq!(read_stats(&path), Ok(TagStats::default()));
    let id3 = raw_id3(4, &[("TIT2", b"\x03DSD".to_vec())]);
    fixtures::write_dsf(&path, 2_822_400, 1, 28_224, Some(&id3)).expect("dsf");
    assert_eq!(read_stats(&path), Ok(TagStats::default()));
}

#[test]
fn popm_bytes_map_to_stars() {
    let tmp = Temp::new("popm");
    let path = tmp.path("a.mp3");
    // Windows Media Player's bytes and range boundaries (also for unknown players).
    for (byte, stars) in [
        (1, 1),
        (31, 1),
        (32, 2),
        (64, 2),
        (95, 2),
        (96, 3),
        (128, 3),
        (159, 3),
        (160, 4),
        (196, 4),
        (223, 4),
        (224, 5),
        (255, 5),
    ] {
        mp3_with(&path, &[popm(WMP, byte, &[0, 0, 0, 0])]);
        let s = read_stats(&path).expect("read_stats");
        assert_eq!((s.rating, s.play_count), (Some(stars), None), "byte {byte}");
        assert_eq!(
            s.rating_source,
            source(TagKind::Id3v2, "POPM:Windows Media Player 9 Series")
        );
        mp3_with(&path, &[popm("someone@example.com", byte, &[])]);
        assert_eq!(
            values(&path),
            (Some(stars), None),
            "unknown player, byte {byte}"
        );
    }
    // Players that store 51 × stars.
    for (byte, stars) in [
        (51, 1),
        (76, 1),
        (102, 2),
        (153, 3),
        (204, 4),
        (229, 4),
        (230, 5),
        (255, 5),
    ] {
        mp3_with(&path, &[popm("traktor@native-instruments.de", byte, &[])]);
        assert_eq!(values(&path), (Some(stars), None), "linear byte {byte}");
        mp3_with(&path, &[popm("users@musicbrainz.org", byte, &[])]);
        assert_eq!(values(&path), (Some(stars), None), "linear byte {byte}");
    }
    // 0 is unrated.
    mp3_with(&path, &[popm(WMP, 0, &[0, 0, 0, 0])]);
    assert_eq!(read_stats(&path), Ok(TagStats::default()));
}

#[test]
fn several_popm_frames_prefer_known_players() {
    let tmp = Temp::new("popms");
    let path = tmp.path("a.mp3");
    let unknown = popm("someone@example.com", 255, &[0, 0, 0, 40]);
    let musicbee = popm("MusicBee", 64, &[0, 0, 0, 20]);
    let wmp = popm(WMP, 196, &[0, 0, 0, 30]);
    mp3_with(&path, &[unknown.clone(), musicbee.clone(), wmp.clone()]);
    assert_eq!(values(&path), (Some(4), Some(30)));
    assert_eq!(
        sources(&path),
        (
            source(TagKind::Id3v2, "POPM:Windows Media Player 9 Series"),
            source(TagKind::Id3v2, "POPM:Windows Media Player 9 Series")
        )
    );
    mp3_with(&path, &[unknown.clone(), musicbee.clone()]);
    assert_eq!(values(&path), (Some(2), Some(20)));
    assert_eq!(sources(&path).0, source(TagKind::Id3v2, "POPM:MusicBee"));
    // E-mails compare ignoring case; a frame without rating gives only its counter.
    mp3_with(
        &path,
        &[
            unknown.clone(),
            popm("musicbee", 0, &[0, 0, 0, 7]),
            popm("NO@EMAIL", 160, &[]),
        ],
    );
    assert_eq!(values(&path), (Some(4), Some(7)));
    assert_eq!(sources(&path).0, source(TagKind::Id3v2, "POPM:NO@EMAIL"));
    // Unknown players: the first frame of the tag.
    mp3_with(
        &path,
        &[
            popm("b@example.com", 64, &[]),
            popm("a@example.com", 255, &[0, 0, 0, 3]),
        ],
    );
    assert_eq!(values(&path), (Some(2), Some(3)));
    assert_eq!(
        sources(&path).0,
        source(TagKind::Id3v2, "POPM:b@example.com")
    );
    // Known players in their order: MediaMonkey before Winamp before Quod Libet.
    mp3_with(
        &path,
        &[
            popm("quodlibet@lists.sacredchao.net", 51, &[]),
            popm("rating@winamp.com", 128, &[]),
            popm("no@email", 255, &[]),
        ],
    );
    assert_eq!(values(&path), (Some(5), None));
}

#[test]
fn play_counters_of_any_length() {
    let tmp = Temp::new("counters");
    let path = tmp.path("a.mp3");
    for (counter, want) in [
        (vec![0, 0, 0, 42], Some(42)),
        (vec![0, 0, 1, 0], Some(256)),
        (vec![7], Some(7)),
        (vec![0, 0, 0, 1, 0], Some(256)),
        (vec![0, 0xFF, 0xFF, 0xFF, 0xFF], Some(u32::MAX)),
        (vec![1, 0, 0, 0, 0], None),
        (vec![0, 0, 0, 0, 0, 0, 0, 0, 9], Some(9)),
        (vec![1, 0, 0, 0, 0, 0, 0, 0, 0], None),
        (vec![0, 0, 0, 0], None),
        (vec![], None),
    ] {
        mp3_with(&path, &[pcnt(&counter)]);
        assert_eq!(values(&path), (None, want), "PCNT {counter:?}");
    }
    // POPM counters: lofty reads up to 8 bytes.
    for (counter, want) in [
        (vec![0, 0, 0, 12], Some(12)),
        (vec![0, 0, 0, 1, 1], Some(257)),
        (vec![0, 0, 0, 0, 0, 0, 0, 5], Some(5)),
        (vec![1, 0, 0, 0, 0], None),
        (vec![0, 0, 0, 0, 0, 0, 0, 0, 5], None),
        (vec![], None),
    ] {
        mp3_with(&path, &[popm(WMP, 0, &counter)]);
        assert_eq!(values(&path), (None, want), "POPM counter {counter:?}");
    }
    // An unreadable PCNT leaves the next convention.
    mp3_with(
        &path,
        &[pcnt(&[1, 0, 0, 0, 0]), popm("MusicBee", 0, &[0, 0, 0, 5])],
    );
    assert_eq!(values(&path), (None, Some(5)));
    assert_eq!(sources(&path).1, source(TagKind::Id3v2, "POPM:MusicBee"));
    mp3_with(
        &path,
        &[popm("MusicBee", 0, &[0, 0, 0, 5]), pcnt(&[0, 0, 0, 6])],
    );
    assert_eq!(values(&path), (None, Some(6)));
    assert_eq!(sources(&path).1, source(TagKind::Id3v2, "PCNT"));
}

#[test]
fn id3v2_text_frames() {
    let tmp = Temp::new("txxx");
    let path = tmp.path("a.mp3");
    for version in [3, 4] {
        let tagged = |frames: &[(&str, Vec<u8>)]| {
            mp3(&path);
            prepend(&path, &raw_id3(version, frames));
        };
        tagged(&[txxx("FMPS_Rating", "0.8"), txxx("FMPS_Playcount", "17")]);
        assert_eq!(values(&path), (Some(4), Some(17)), "v2.{version}");
        assert_eq!(
            sources(&path),
            (
                source(TagKind::Id3v2, "TXXX:FMPS_Rating"),
                source(TagKind::Id3v2, "TXXX:FMPS_Playcount")
            )
        );
        for (value, stars) in [("4", 4), ("8", 4), ("60", 3), ("0.4", 2), ("100", 5)] {
            tagged(&[txxx("RATING", value), txxx("PLAYCOUNT", "5")]);
            assert_eq!(
                values(&path),
                (Some(stars), Some(5)),
                "v2.{version} RATING={value}"
            );
        }
        // POPM before FMPS_Rating before RATING; PCNT before POPM before FMPS before
        // PLAYCOUNT.
        tagged(&[
            txxx("RATING", "1"),
            txxx("FMPS_Rating", "0.4"),
            popm("MusicBee", 128, &[0, 0, 0, 8]),
            txxx("PLAYCOUNT", "1"),
            txxx("FMPS_Playcount", "2"),
        ]);
        assert_eq!(values(&path), (Some(3), Some(8)));
        tagged(&[
            txxx("RATING", "1"),
            txxx("FMPS_Rating", "0.4"),
            txxx("PLAYCOUNT", "1"),
            txxx("FMPS_Playcount", "2"),
        ]);
        assert_eq!(values(&path), (Some(2), Some(2)));
        tagged(&[
            txxx("rating", "1"),
            txxx("PLAY_COUNT", "3"),
            txxx("PLAY_COUNTER", "4"),
        ]);
        assert_eq!(values(&path), (Some(1), Some(3)));
        // Garbage and out-of-range values are ignored.
        tagged(&[
            txxx("RATING", "great"),
            txxx("FMPS_Rating", "1.5"),
            txxx("PLAYCOUNT", "-3"),
            txxx("FMPS_Playcount", "many"),
            popm(WMP, 0, &[0, 0, 0, 0]),
            pcnt(&[0, 0, 0, 0]),
        ]);
        assert_eq!(read_stats(&path), Ok(TagStats::default()), "v2.{version}");
    }
}

#[test]
fn truncated_popm_fails_like_the_field_reader() {
    // lofty refuses the whole file when a POPM frame has no rating byte; the library
    // scan lists such a file without tags.
    let tmp = Temp::new("badpopm");
    let path = tmp.path("a.mp3");
    mp3_with(
        &path,
        &[("POPM", b"MusicBee".to_vec()), txxx("FMPS_Rating", "0.8")],
    );
    let s = read_stats(&path);
    assert!(
        s.as_ref()
            .is_err_and(|e| e.starts_with("Cannot read tags:")),
        "{s:?}"
    );
    assert_eq!(s.err(), fields::read_fields(&path).err());
    assert!(read(&path).is_ok());
}

#[test]
fn id3v2_in_wav_aiff_and_dsf() {
    let tmp = Temp::new("chunks");
    for (name, make) in [("a.wav", wav as Maker), ("a.aiff", aiff)] {
        let path = tmp.path(name);
        make(&path);
        put_id3v2(&path, vec![popm_frame(WMP, 196, 5)]);
        assert_eq!(values(&path), (Some(4), Some(5)), "{name}");
    }
    let path = tmp.path("a.dsf");
    let id3 = raw_id3(
        4,
        &[popm(WMP, 255, &[0, 0, 0, 3]), txxx("FMPS_Playcount", "9")],
    );
    fixtures::write_dsf(&path, 2_822_400, 2, 28_224, Some(&id3)).expect("dsf");
    assert_eq!(values(&path), (Some(5), Some(3)));
    // DSD files are read-only.
    let bytes = std::fs::read(&path).expect("bytes");
    assert_eq!(
        write_stats(&path, &stats(Some(1), Some(1))),
        Err("Read-only format".to_string())
    );
    assert_eq!(std::fs::read(&path).expect("bytes"), bytes);
}

#[test]
fn vorbis_comment_scales() {
    let tmp = Temp::new("vorbis");
    let path = tmp.path("a.flac");
    flac(&path);
    let with = |items: &[(&str, &str)]| {
        fixtures::flac_add_metadata(&path, items, &[]).expect("comments");
        values(&path)
    };
    for (value, want) in [
        // 1–5
        ("1", Some(1)),
        ("2", Some(2)),
        ("5", Some(5)),
        ("2.5", Some(3)),
        // 0–10
        ("6", Some(3)),
        ("7", Some(4)),
        ("10", Some(5)),
        // 0–100
        ("11", Some(1)),
        ("20", Some(1)),
        ("29", Some(1)),
        ("30", Some(2)),
        ("40", Some(2)),
        ("60", Some(3)),
        ("80", Some(4)),
        ("90", Some(5)),
        ("100", Some(5)),
        // 0.0–1.0
        ("0.1", Some(1)),
        ("0.2", Some(1)),
        ("0.5", Some(3)),
        ("0.8", Some(4)),
        ("1.0", Some(5)),
        // Unrated or unreadable.
        ("0", None),
        ("0.0", None),
        ("101", None),
        ("-20", None),
        ("", None),
        ("***", None),
        ("4,5", None),
    ] {
        assert_eq!(with(&[("RATING", value)]), (want, None), "RATING={value:?}");
    }
    for (value, want) in [
        ("0.2", Some(1)),
        ("0.4", Some(2)),
        ("0.6", Some(3)),
        ("1.0", Some(5)),
        ("0", None),
        ("2", None),
    ] {
        assert_eq!(
            with(&[("FMPS_RATING", value)]),
            (want, None),
            "FMPS_RATING={value}"
        );
    }
    for (value, want) in [
        ("1", Some(1)),
        ("33", Some(33)),
        ("7.9", Some(7)),
        ("4294967295", Some(u32::MAX)),
        ("4294967296", None),
        ("0", None),
        ("-1", None),
        ("x", None),
    ] {
        assert_eq!(
            with(&[("PLAYCOUNT", value)]),
            (None, want),
            "PLAYCOUNT={value}"
        );
    }
    // Priorities and spellings.
    assert_eq!(
        with(&[("RATING", "20"), ("FMPS_RATING", "1.0")]),
        (Some(5), None)
    );
    assert_eq!(with(&[("rating", "x"), ("Rating", "40")]), (Some(2), None));
    assert_eq!(
        with(&[("RATING:user@example.com", "0.6"), ("RATING", "x")]),
        (Some(3), None)
    );
    assert_eq!(
        with(&[("PLAYCOUNT", "3"), ("FMPS_PLAYCOUNT", "4.5")]),
        (None, Some(4))
    );
    assert_eq!(
        with(&[("PLAY_COUNTER", "3"), ("PLAYCOUNT:user@example.com", "6")]),
        (None, Some(3))
    );
    assert_eq!(
        with(&[("PLAYCOUNT:user@example.com", "6"), ("TITLE", "x")]),
        (None, Some(6))
    );
    fixtures::flac_add_metadata(&path, &[("Rating", "80"), ("playcount", "12")], &[])
        .expect("comments");
    assert_eq!(
        read_stats(&path),
        Ok(TagStats {
            rating: Some(4),
            play_count: Some(12),
            rating_source: source(TagKind::Vorbis, "Rating"),
            play_count_source: source(TagKind::Vorbis, "playcount"),
        })
    );

    let path = tmp.path("a.opus");
    opus(&path);
    put_opus_comments(&path, &[("FMPS_RATING", "0.4"), ("FMPS_PLAYCOUNT", "8")]);
    assert_eq!(values(&path), (Some(2), Some(8)));
}

#[test]
fn ape_tag_items() {
    let tmp = Temp::new("apeitems");
    for (name, make) in [("a.wv", wavpack as Maker), ("a.ape", monkey)] {
        let path = tmp.path(name);
        make(&path);
        put_ape(
            &path,
            &[("Title", "Başlık"), ("Rating", "60"), ("PLAY_COUNTER", "9")],
        );
        assert_eq!(values(&path), (Some(3), Some(9)), "{name}");
        assert_eq!(
            sources(&path),
            (
                source(TagKind::Ape, "Rating"),
                source(TagKind::Ape, "PLAY_COUNTER")
            )
        );
        put_ape(
            &path,
            &[("PLAY_COUNTER", "9"), ("PlayCount", "10"), ("RATING", "3")],
        );
        assert_eq!(values(&path), (Some(3), Some(10)), "{name}");
        put_ape(&path, &[("FMPS_Rating", "1.0"), ("Rating", "x")]);
        assert_eq!(values(&path), (Some(5), None), "{name}");
    }
    // The primary tag first, then the others: an MP3 with ID3v2 and APEv2.
    let path = tmp.path("a.mp3");
    mp3_with(&path, &[popm(WMP, 64, &[])]);
    put_ape(&path, &[("Rating", "100"), ("PlayCount", "4")]);
    assert_eq!(values(&path), (Some(2), Some(4)));
    assert_eq!(
        sources(&path),
        (
            source(TagKind::Id3v2, "POPM:Windows Media Player 9 Series"),
            source(TagKind::Ape, "PlayCount")
        )
    );
}

#[test]
fn mp4_atoms() {
    let tmp = Temp::new("mp4atoms");
    let path = tmp.path("a.m4a");
    m4a(&path);
    put_mp4(
        &path,
        vec![
            Atom::new(freeform(ITUNES, "RATING"), AtomData::UTF8("80".into())),
            Atom::new(freeform(ITUNES, "PLAYCOUNT"), AtomData::UTF8("3".into())),
        ],
    );
    assert_eq!(values(&path), (Some(4), Some(3)));
    assert_eq!(
        sources(&path),
        (
            source(TagKind::Mp4, "----:com.apple.iTunes:RATING"),
            source(TagKind::Mp4, "----:com.apple.iTunes:PLAYCOUNT")
        )
    );
    // FMPS_Rating (any mean) before RATING before `rate`.
    let path = tmp.path("b.m4a");
    m4a(&path);
    put_mp4(
        &path,
        vec![
            Atom::new(AtomIdent::Fourcc(*b"rate"), AtomData::UTF8("100".into())),
            Atom::new(freeform(ITUNES, "RATING"), AtomData::UTF8("40".into())),
            Atom::new(
                freeform("org.example", "FMPS_Rating"),
                AtomData::UTF8("0.2".into()),
            ),
        ],
    );
    assert_eq!(values(&path), (Some(1), None));
    assert_eq!(
        sources(&path).0,
        source(TagKind::Mp4, "----:org.example:FMPS_Rating")
    );
    let path = tmp.path("c.m4a");
    m4a(&path);
    put_mp4(
        &path,
        vec![Atom::new(
            AtomIdent::Fourcc(*b"rate"),
            AtomData::SignedInteger(60),
        )],
    );
    assert_eq!(values(&path), (Some(3), None));
    assert_eq!(sources(&path).0, source(TagKind::Mp4, "rate"));
}

// ---- writing ----

/// Fields other than the stats items.
fn other_fields(path: &Path) -> Vec<Field> {
    let f = fields::read_fields(path).expect("read_fields");
    f.fields
        .into_iter()
        .filter(|f| {
            !["RATING", "PLAYCOUNT"]
                .iter()
                .any(|n| f.name.eq_ignore_ascii_case(n))
        })
        .collect()
}

/// write → read on one writable file: the format's convention (`items` in `kind`),
/// every star count, updates, partial writes, unchanged rewrites and clearing, with
/// the other fields and the cover kept.
fn round_trip(path: &Path, kind: TagKind, items: (&str, &str)) {
    let context = path.display().to_string();
    let edits = [
        set("Title", &["Başlık"]),
        set("Artist", &["Sanatçı"]),
        set("MOOD", &["Neşeli"]),
        Edit::Cover { data: png() },
    ];
    write::write(path, &edits).expect("fields");
    let fields_before = other_fields(path);
    let info = read(path).expect("read");
    assert_eq!(read_stats(path), Ok(TagStats::default()), "{context}");

    write_stats(path, &stats(Some(4), Some(12))).expect("write_stats");
    assert_eq!(
        read_stats(path),
        Ok(TagStats {
            rating: Some(4),
            play_count: Some(12),
            rating_source: source(kind, items.0),
            play_count_source: source(kind, items.1),
        }),
        "{context}"
    );
    assert_eq!(other_fields(path), fields_before, "{context}");
    assert_eq!(
        lorem::art::local::embedded_picture(path),
        Some(png()),
        "{context}"
    );
    let after = read(path).expect("read");
    assert_eq!(
        (
            &after.title,
            &after.artist,
            after.has_art,
            after.duration_ms
        ),
        (&info.title, &info.artist, true, info.duration_ms),
        "{context}"
    );

    // The same values again, or none, leave the file untouched.
    let bytes = std::fs::read(path).expect("bytes");
    write_stats(path, &stats(Some(4), Some(12))).expect("same");
    write_stats(path, &TagStats::default()).expect("nothing");
    write::write(
        path,
        &[Edit::Stats {
            rating: None,
            play_count: None,
        }],
    )
    .expect("nothing");
    assert_eq!(std::fs::read(path).expect("bytes"), bytes, "{context}");

    // Every star count; `None` keeps the other value.
    for n in [1, 2, 3, 5] {
        write_stats(path, &stats(Some(n), None)).expect("rating");
        assert_eq!(values(path), (Some(n), Some(12)), "{context}");
    }
    write_stats(path, &stats(None, Some(u32::MAX))).expect("plays");
    assert_eq!(values(path), (Some(5), Some(u32::MAX)), "{context}");
    write_stats(path, &stats(Some(0), None)).expect("clear rating");
    assert_eq!(values(path), (None, Some(u32::MAX)), "{context}");
    write_stats(path, &stats(Some(2), Some(0))).expect("clear plays");
    assert_eq!(values(path), (Some(2), None), "{context}");

    // Clearing both removes every trace; the rest stays.
    write_stats(path, &stats(Some(0), Some(0))).expect("clear");
    assert_eq!(read_stats(path), Ok(TagStats::default()), "{context}");
    assert_eq!(other_fields(path), fields_before, "{context}");
    assert_eq!(
        lorem::art::local::embedded_picture(path),
        Some(png()),
        "{context}"
    );
}

const ID3V2_ITEMS: (&str, &str) = ("POPM:Windows Media Player 9 Series", "PCNT");

#[test]
fn mp3_round_trip() {
    let tmp = Temp::new("rtmp3");
    let path = tmp.path("a.mp3");
    mp3(&path);
    round_trip(&path, TagKind::Id3v2, ID3V2_ITEMS);
    write_stats(&path, &stats(Some(3), Some(7))).expect("write");
    assert_eq!(
        stat_frames(&path),
        [
            "PCNT [0, 0, 0, 7]",
            "POPM Windows Media Player 9 Series 128 7"
        ]
    );
    write_stats(&path, &stats(Some(0), Some(0))).expect("clear");
    assert!(stat_frames(&path).is_empty());
    // A play count alone writes no POPM.
    write_stats(&path, &stats(None, Some(2))).expect("write");
    assert_eq!(stat_frames(&path), ["PCNT [0, 0, 0, 2]"]);
}

#[test]
fn mp3_id3v23_stays_v23() {
    let tmp = Temp::new("rtv23");
    let path = tmp.path("a.mp3");
    mp3(&path);
    prepend(&path, &raw_id3(3, &[("TIT2", b"\x00Old".to_vec())]));
    assert_eq!(
        id3v2(&path).expect("tag").original_version(),
        Id3v2Version::V3
    );
    write_stats(&path, &stats(Some(5), Some(1))).expect("write");
    assert_eq!(
        id3v2(&path).expect("tag").original_version(),
        Id3v2Version::V3
    );
    assert_eq!(values(&path), (Some(5), Some(1)));
    assert_eq!(read(&path).expect("read").title, "Old");
    write_stats(&path, &stats(Some(0), Some(0))).expect("clear");
    round_trip(&path, TagKind::Id3v2, ID3V2_ITEMS);
    assert_eq!(
        id3v2(&path).expect("tag").original_version(),
        Id3v2Version::V3
    );
}

#[test]
fn wav_and_aiff_round_trip() {
    let tmp = Temp::new("rtchunks");
    let path = tmp.path("a.wav");
    wav(&path);
    round_trip(&path, TagKind::Id3v2, ID3V2_ITEMS);
    let path = tmp.path("a.aiff");
    aiff(&path);
    round_trip(&path, TagKind::Id3v2, ID3V2_ITEMS);
}

#[test]
fn flac_round_trip() {
    let tmp = Temp::new("rtflac");
    let path = tmp.path("a.flac");
    flac(&path);
    let audio = decode_all(&path);
    round_trip(&path, TagKind::Vorbis, ("RATING", "PLAYCOUNT"));
    write_stats(&path, &stats(Some(3), Some(7))).expect("write");
    let written = comments(&path);
    assert!(
        written.contains(&("RATING".into(), "60".into())),
        "{written:?}"
    );
    assert!(
        written.contains(&("PLAYCOUNT".into(), "7".into())),
        "{written:?}"
    );
    assert_eq!(decode_all(&path), audio, "audio changed");
}

#[test]
fn opus_round_trip() {
    let tmp = Temp::new("rtopus");
    let path = tmp.path("a.opus");
    opus(&path);
    round_trip(&path, TagKind::Vorbis, ("RATING", "PLAYCOUNT"));
}

#[test]
fn wavpack_and_ape_round_trip() {
    let tmp = Temp::new("rtape");
    for (name, make) in [("a.wv", wavpack as Maker), ("a.ape", monkey)] {
        let path = tmp.path(name);
        make(&path);
        let audio = decode_all(&path);
        round_trip(&path, TagKind::Ape, ("Rating", "PlayCount"));
        write_stats(&path, &stats(Some(1), Some(70))).expect("write");
        let items = ape_items(&path);
        assert!(
            items.contains(&("Rating".into(), "20".into())),
            "{name}: {items:?}"
        );
        assert!(
            items.contains(&("PlayCount".into(), "70".into())),
            "{name}: {items:?}"
        );
        assert_eq!(decode_all(&path), audio, "{name}: audio changed");
    }
}

/// Offset in the `stco` atom of an MP4 file.
fn chunk_offset(data: &[u8]) -> usize {
    let i = data.windows(4).position(|w| w == b"stco").expect("stco");
    let b = &data[i + 12..i + 16];
    u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize
}

#[test]
fn m4a_round_trip() {
    let tmp = Temp::new("rtm4a");
    let path = tmp.path("a.m4a");
    m4a(&path);
    round_trip(
        &path,
        TagKind::Mp4,
        (
            "----:com.apple.iTunes:RATING",
            "----:com.apple.iTunes:PLAYCOUNT",
        ),
    );
    write_stats(&path, &stats(Some(5), Some(2))).expect("write");
    assert_eq!(
        mp4_atom(&path, &freeform(ITUNES, "RATING")),
        Some(AtomData::UTF8("100".into()))
    );
    assert_eq!(
        mp4_atom(&path, &freeform(ITUNES, "PLAYCOUNT")),
        Some(AtomData::UTF8("2".into()))
    );
    // `moov` grew in front of `mdat`: the chunk offset must follow.
    let data = std::fs::read(&path).expect("bytes");
    let at = chunk_offset(&data);
    assert_eq!(&data[at..at + 8], &fixtures::M4A_STUB_FRAME);
}

#[test]
fn every_known_item_is_rewritten() {
    let tmp = Temp::new("rewrite");
    // ID3v2: every POPM frame with a value in its player's mapping, the text frames in
    // their scales, and the Windows Media Player frame and PCNT added.
    let path = tmp.path("a.mp3");
    mp3_with(
        &path,
        &[
            popm("MusicBee", 64, &[]),
            popm("traktor@native-instruments.de", 102, &[0, 0, 0, 3]),
            popm("someone@example.com", 0, &[]),
            txxx("FMPS_Rating", "0.4"),
            txxx("RATING", "2"),
            txxx("FMPS_Playcount", "3"),
            txxx("MOOD", "calm"),
        ],
    );
    write_stats(&path, &stats(Some(5), Some(10))).expect("write");
    assert_eq!(
        stat_frames(&path),
        [
            "PCNT [0, 0, 0, 10]",
            "POPM MusicBee 255 0",
            "POPM Windows Media Player 9 Series 255 10",
            "POPM someone@example.com 0 0",
            "POPM traktor@native-instruments.de 255 10",
            "TXXX FMPS_Playcount=10",
            "TXXX FMPS_Rating=1.0",
            "TXXX MOOD=calm",
            "TXXX RATING=5",
        ]
    );
    write_stats(&path, &stats(Some(0), Some(0))).expect("clear");
    assert_eq!(stat_frames(&path), ["TXXX MOOD=calm"]);

    // Vorbis comments: spelling, order and scale kept; 0–10 becomes 0–100.
    let path = tmp.path("a.flac");
    flac(&path);
    let items = [
        ("TITLE", "Şarkı"),
        ("rating", "4"),
        ("FMPS_RATING", "0.8"),
        ("RATING:user@example.com", "8"),
        ("PLAY_COUNT", "2"),
    ];
    fixtures::flac_add_metadata(&path, &items, &[]).expect("comments");
    write_stats(&path, &stats(Some(2), Some(6))).expect("write");
    assert_eq!(
        comments(&path),
        pairs(&[
            ("TITLE", "Şarkı"),
            ("rating", "2"),
            ("FMPS_RATING", "0.4"),
            ("RATING:user@example.com", "40"),
            ("PLAY_COUNT", "6"),
            ("PLAYCOUNT", "6"),
        ])
    );
    write_stats(&path, &stats(Some(0), Some(0))).expect("clear");
    assert_eq!(comments(&path), pairs(&[("TITLE", "Şarkı")]));

    // APEv2 and MP4.
    let path = tmp.path("a.wv");
    wavpack(&path);
    put_ape(
        &path,
        &[
            ("Title", "Başlık"),
            ("RATING", "0.2"),
            ("PLAY_COUNTER", "1"),
        ],
    );
    write_stats(&path, &stats(Some(4), Some(3))).expect("write");
    assert_eq!(
        ape_items(&path),
        pairs(&[
            ("Title", "Başlık"),
            ("RATING", "0.8"),
            ("PLAY_COUNTER", "3"),
            ("PlayCount", "3")
        ])
    );
    let path = tmp.path("a.m4a");
    m4a(&path);
    write::write(&path, &[set("Title", &["Başlık"])]).expect("udta");
    put_mp4(
        &path,
        vec![Atom::new(
            AtomIdent::Fourcc(*b"rate"),
            AtomData::SignedInteger(20),
        )],
    );
    write_stats(&path, &stats(Some(4), None)).expect("write");
    let rate = AtomIdent::Fourcc(*b"rate");
    assert_eq!(mp4_atom(&path, &rate), Some(AtomData::SignedInteger(80)));
    assert_eq!(
        mp4_atom(&path, &freeform(ITUNES, "RATING")),
        Some(AtomData::UTF8("80".into()))
    );
    write_stats(&path, &stats(Some(0), None)).expect("clear");
    assert_eq!(mp4_atom(&path, &rate), None);
    assert_eq!(read(&path).expect("read").title, "Başlık");
}

#[test]
fn only_the_primary_tag_is_written() {
    // FLAC with a leading ID3v2 tag: its POPM still reads after clearing the comments.
    let tmp = Temp::new("primary");
    let path = tmp.path("a.flac");
    flac(&path);
    fixtures::flac_add_metadata(&path, &[("PLAYCOUNT", "4")], &[]).expect("comments");
    let head = raw_id3(4, &[popm(WMP, 255, &[])]);
    prepend(&path, &head);
    assert_eq!(values(&path), (Some(5), Some(4)));
    assert_eq!(
        sources(&path),
        (
            source(TagKind::Id3v2, "POPM:Windows Media Player 9 Series"),
            source(TagKind::Vorbis, "PLAYCOUNT")
        )
    );
    write_stats(&path, &stats(Some(0), Some(0))).expect("clear");
    assert_eq!(values(&path), (Some(5), None));
    write_stats(&path, &stats(Some(2), None)).expect("write");
    assert_eq!(values(&path), (Some(2), None));
    assert_eq!(sources(&path).0, source(TagKind::Vorbis, "RATING"));
    let data = std::fs::read(&path).expect("bytes");
    assert!(data.starts_with(&head), "the ID3v2 tag stays as it is");
    assert_eq!(decode_all(&path).len(), 4_410 * 2);
}

#[test]
fn stats_edits_combine_with_other_edits() {
    let tmp = Temp::new("combined");
    let path = tmp.path("a.flac");
    flac(&path);
    // Stats win over a field edit of the same item; a later value replaces an earlier
    // one, a later `None` keeps it.
    write::write(
        &path,
        &[
            Edit::Stats {
                rating: Some(1),
                play_count: Some(5),
            },
            set("Title", &["Yeni"]),
            set("RATING", &["1"]),
            Edit::Stats {
                rating: Some(4),
                play_count: None,
            },
        ],
    )
    .expect("write");
    assert_eq!(values(&path), (Some(4), Some(5)));
    assert_eq!(read(&path).expect("read").title, "Yeni");
    // With a cover (FLAC keeps pictures in blocks of their own).
    write::write(
        &path,
        &[
            Edit::Cover { data: png() },
            Edit::Stats {
                rating: None,
                play_count: Some(6),
            },
        ],
    )
    .expect("write");
    assert_eq!(values(&path), (Some(4), Some(6)));
    assert_eq!(lorem::art::local::embedded_picture(&path), Some(png()));
    // Ratings above 5 are taken as 5.
    write_stats(&path, &stats(Some(9), None)).expect("write");
    assert_eq!(values(&path), (Some(5), Some(6)));
}

#[test]
fn errors_are_short() {
    let tmp = Temp::new("errors");
    for name in ["missing.flac", "missing.dsf"] {
        let missing = tmp.path(name);
        assert_eq!(read_stats(&missing), Err("File not found".to_string()));
        assert_eq!(
            write_stats(&missing, &stats(Some(3), None)),
            Err("File not found".to_string())
        );
    }
    // Formats lofty does not read hold no stats and cannot get any.
    let text = tmp.path("notes.txt");
    std::fs::write(&text, "RATING=5").expect("txt");
    assert_eq!(read_stats(&text), Ok(TagStats::default()));
    assert_eq!(
        write_stats(&text, &stats(Some(3), None)),
        Err("Read-only format".to_string())
    );
}

#[test]
fn import_merges_with_the_library() {
    let tmp = Temp::new("merge");
    let path = tmp.path("a.mp3");
    mp3_with(&path, &[popm(WMP, 196, &[0, 0, 0, 25])]);
    let tag = read_stats(&path).expect("read_stats");
    assert_eq!(merge(0, 0, &tag, MergePolicy::FillMissing), (4, 25));
    assert_eq!(merge(2, 3, &tag, MergePolicy::FillMissing), (2, 3));
    assert_eq!(merge(2, 3, &tag, MergePolicy::TagsWin), (4, 25));
    assert_eq!(merge(2, 30, &tag, MergePolicy::KeepHigher), (2, 30));
    // Unrated files never reset the library.
    let path = tmp.path("b.mp3");
    mp3(&path);
    let none = read_stats(&path).expect("read_stats");
    assert_eq!(merge(3, 9, &none, MergePolicy::TagsWin), (3, 9));
}

fn wait_for<T>(
    t: &lorem::app::tagger::Tagger,
    mut pick: impl FnMut(lorem::app::tagger::TagEvent) -> Option<T>,
) -> T {
    let start = std::time::Instant::now();
    loop {
        for e in t.take() {
            if let Some(v) = pick(e) {
                return v;
            }
        }
        assert!(
            start.elapsed().as_secs() < 5,
            "no answer from the tag writer"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn tag_writer_thread_writes_stats() {
    use lorem::app::tagger::{TagEvent, Tagger};
    let tmp = Temp::new("tagger");
    let path = tmp.path("a.flac");
    flac(&path);
    let p = path.to_string_lossy().into_owned();
    let t = Tagger::start(None);
    t.write(vec![(
        p.clone(),
        vec![Edit::Stats {
            rating: Some(3),
            play_count: Some(2),
        }],
    )]);
    let results = wait_for(&t, |e| match e {
        TagEvent::Written { results, .. } => Some(results),
        _ => None,
    });
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].0, p);
    assert!(results[0].1.is_ok(), "{:?}", results[0].1);
    assert_eq!(values(&path), (Some(3), Some(2)));
}

//! Tag reading/writing (README §11, Faz 8 "Yazma/okuma gidiş-dönüş testleri"): round
//! trips through `write` → `read_fields` / `read::read` for every writable fixture
//! format, multi-value fields, custom fields, removal, preserved pictures and other
//! items, number validation and read-only DSD files.

use lofty::config::{ParseOptions, WriteOptions};
use lofty::file::{AudioFile, FileType, TaggedFileExt};
use lofty::flac::FlacFile;
use lofty::id3::v2::{
    CommentFrame, ExtendedTextFrame, Frame, FrameId, Id3v2Tag, Id3v2Version, TextInformationFrame,
    UnsynchronizedTextFrame,
};
use lofty::mp4::{Atom, AtomData, AtomIdent, Mp4File};
use lofty::mpeg::MpegFile;
use lofty::ogg::{OggPictureStorage, OpusFile};
use lofty::picture::{MimeType, Picture, PictureType};
use lofty::tag::{ItemKey, ItemValue, Tag, TagExt};
use lofty::TextEncoding;
use lorem::audio::fixtures::{self, sweep, Pcm};
use lorem::tags::fields::{self, Fields, STANDARD};
use lorem::tags::read::read;
use lorem::tags::write::{self, Edit};
use std::borrow::Cow;
use std::fs::File;
use std::path::{Path, PathBuf};

struct Temp(PathBuf);

impl Temp {
    fn new(name: &str) -> Temp {
        let dir = std::env::temp_dir().join(format!("lorem-tags-{}-{name}", std::process::id()));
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

fn set(name: &str, values: &[&str]) -> Edit {
    Edit::Set {
        name: name.into(),
        values: values.iter().map(|s| s.to_string()).collect(),
    }
}

fn remove(name: &str) -> Edit {
    Edit::Remove { name: name.into() }
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

/// Checks a field list: standard names in order (empty unless given), then exactly the
/// given extra names (sorted), and that every name is canonical.
fn check_fields(f: &Fields, expected: &[(&str, &[&str])], context: &str) {
    let mut want: Vec<(String, Vec<String>)> = STANDARD
        .iter()
        .map(|n| {
            let v = expected
                .iter()
                .find(|(e, _)| e == n)
                .map(|(_, v)| strings(v))
                .unwrap_or_default();
            (n.to_string(), v)
        })
        .collect();
    let mut extra: Vec<(String, Vec<String>)> = expected
        .iter()
        .filter(|(n, _)| !STANDARD.contains(n))
        .map(|(n, v)| (n.to_string(), strings(v)))
        .collect();
    extra.sort();
    want.extend(extra);
    let got: Vec<(String, Vec<String>)> = f
        .fields
        .iter()
        .map(|x| (x.name.clone(), x.values.clone()))
        .collect();
    assert_eq!(got, want, "{context}");
    for x in &f.fields {
        assert_eq!(
            fields::canonical_name(&x.name).as_deref(),
            Some(x.name.as_str())
        );
    }
}

const ARTISTS: &[&str] = &["Barış Manço", "Cem Karaca"];
const TITLE: &str = "Dağlar Dağlar İçin Şarkı";
const ALBUM: &str = "Ölümsüz Eserler ğüşıöç İĞÜŞÖÇ";
const COMMENT: &str = "Çok güzel bir şarkı";
const MOODS: &[&str] = &["Hüzünlü", "Coşkulu"];

fn full_edits() -> Vec<Edit> {
    vec![
        set("Artist", ARTISTS),
        set("Title", &[TITLE]),
        set("Album", &[ALBUM]),
        set("Date", &["2019-05-01"]),
        set("Genre", &["Anadolu Rock"]),
        set("Track number", &["3"]),
        set("Total tracks", &["12"]),
        set("Album artist", &["Barış Manço"]),
        set("Disc number", &["1"]),
        set("Total discs", &["2"]),
        set("Composer", &["Barış Manço"]),
        set("Comment", &[COMMENT]),
        set("mood", MOODS),
        set("ORGANIZATION", &["Yavuz Plak"]),
    ]
}

fn full_fields() -> Vec<(&'static str, &'static [&'static str])> {
    vec![
        ("Artist", ARTISTS),
        ("Title", &[TITLE]),
        ("Album", &[ALBUM]),
        ("Date", &["2019-05-01"]),
        ("Genre", &["Anadolu Rock"]),
        ("Track number", &["3"]),
        ("Total tracks", &["12"]),
        ("Album artist", &["Barış Manço"]),
        ("Disc number", &["1"]),
        ("Total discs", &["2"]),
        ("Composer", &["Barış Manço"]),
        ("Comment", &[COMMENT]),
        ("LABEL", &["Yavuz Plak"]),
        ("MOOD", MOODS),
    ]
}

fn png() -> Vec<u8> {
    let mut v = b"\x89PNG\r\n\x1a\n".to_vec();
    v.extend((0u8..200).map(|i| i.wrapping_mul(37)));
    v
}

fn cover() -> Picture {
    Picture::new_unchecked(
        PictureType::CoverFront,
        Some(MimeType::Png),
        Some("cover".into()),
        png(),
    )
}

/// Adds a cover to the primary tag with lofty (before our writes, which must keep it).
/// Only that tag is saved.
fn add_picture(path: &Path) {
    let mut file = lofty::read_from_path(path).expect("lofty read");
    let ft = file.file_type();
    if matches!(ft, FileType::Flac | FileType::Opus) {
        // lofty's generic tag would turn the vendor string into an ENCODER field.
        let mut f = File::open(path).expect("open");
        let mut vc = if ft == FileType::Flac {
            FlacFile::read_from(&mut f, ParseOptions::new())
                .expect("flac")
                .remove_vorbis_comments()
                .unwrap_or_default()
        } else {
            OpusFile::read_from(&mut f, ParseOptions::new())
                .expect("opus")
                .remove_vorbis_comments()
        };
        drop(f);
        vc.insert_picture(cover(), None).expect("picture");
        vc.save_to_path(path, WriteOptions::default())
            .expect("save");
        return;
    }
    if matches!(ft, FileType::Ape | FileType::WavPack) {
        // lofty's generic tag drops pictures when it writes APEv2: the binary item, as
        // other taggers store it.
        let mut f = File::open(path).expect("open");
        let o = ParseOptions::new();
        let mut ape = if ft == FileType::WavPack {
            let wv = lofty::wavpack::WavPackFile::read_from(&mut f, o).expect("wv");
            wv.ape().cloned()
        } else {
            lofty::ape::ApeFile::read_from(&mut f, o)
                .expect("ape")
                .ape()
                .cloned()
        }
        .unwrap_or_default();
        drop(f);
        let item = ItemValue::Binary(cover().as_ape_bytes());
        ape.insert(lofty::ape::ApeItem::new("Cover Art (Front)".into(), item).expect("item"));
        ape.save_to_path(path, WriteOptions::default())
            .expect("ape save");
        return;
    }
    if file.primary_tag().is_none() {
        file.insert_tag(Tag::new(file.primary_tag_type()));
    }
    let tag = file.primary_tag_mut().expect("tag");
    tag.push_picture(cover());
    tag.save_to_path(path, WriteOptions::default())
        .expect("lofty save");
}

/// Every picture lofty sees in the file; from an APEv2 tag the binary `Cover Art (…)`
/// items, which lofty's generic tag keeps as unknown items instead of pictures.
fn lofty_pictures(path: &Path) -> Vec<Picture> {
    let file = lofty::read_from_path(path).expect("lofty read");
    let mut out = Vec::new();
    for t in file.tags() {
        out.extend(t.pictures().iter().cloned());
        for item in t.items() {
            if let (ItemKey::Unknown(key), ItemValue::Binary(bytes)) = (item.key(), item.value()) {
                if key.starts_with("Cover Art") {
                    out.push(Picture::from_ape_bytes(key, bytes).expect("APE picture"));
                }
            }
        }
    }
    out
}

/// The cover pictures lofty sees in the file.
fn pictures(path: &Path) -> Vec<Vec<u8>> {
    lofty_pictures(path)
        .iter()
        .map(|p| p.data().to_vec())
        .collect()
}

/// The full round trip on a fixture: picture first, all fields with Turkish letters,
/// multi-value and custom fields, read back two ways, unchanged-write, removal and a
/// rejected number.
fn round_trip(path: &Path, picture: bool) {
    let context = path.display().to_string();
    if picture {
        add_picture(path);
    }
    let pics = pictures(path);
    let before = fields::read_fields(path).expect("read_fields");
    assert!(before.writable, "{context}");
    assert!(write::is_writable(path), "{context}");

    write::write(path, &full_edits()).expect("write");
    let f = fields::read_fields(path).expect("read_fields");
    check_fields(&f, &full_fields(), &context);
    assert!(f.writable);

    let t = read(path).expect("read");
    assert_eq!(t.artist, "Barış Manço; Cem Karaca", "{context}");
    assert_eq!(t.title, TITLE);
    assert_eq!(t.album, ALBUM);
    assert_eq!(t.album_artist, "Barış Manço");
    assert_eq!(t.date, "2019-05-01");
    assert_eq!(t.genre, "Anadolu Rock");
    assert_eq!(t.composer, "Barış Manço", "{context}");
    assert_eq!(t.comment, COMMENT);
    assert_eq!(
        (t.track_no, t.track_total, t.disc_no, t.disc_total),
        (3, 12, 1, 2)
    );
    assert_eq!(t.has_art, !pics.is_empty(), "{context}");
    // Several composers come joined as the library keeps them (Faz 32c).
    write::write(path, &[set("Composer", &["Lennon", "McCartney"])]).expect("write");
    let t = read(path).expect("read");
    assert_eq!(t.composer, "Lennon; McCartney", "{context}");
    write::write(path, &[set("Composer", &["Barış Manço"])]).expect("write");

    // Writing what is already there leaves the file untouched.
    let bytes = std::fs::read(path).expect("bytes");
    write::write(path, &[set("TITLE", &[TITLE]), set("artist", ARTISTS)]).expect("write");
    assert_eq!(std::fs::read(path).expect("bytes"), bytes, "{context}");
    // Value order is kept.
    write::write(path, &[set("Artist", &["Cem Karaca", "Barış Manço"])]).expect("write");
    let artists = fields::read_fields(path).expect("read_fields");
    assert_eq!(
        artists.fields[0].values,
        strings(&["Cem Karaca", "Barış Manço"]),
        "{context}"
    );
    write::write(path, &[set("Artist", ARTISTS)]).expect("write");

    // Removal (Remove, and Set with no values) of standard, custom and pair fields.
    write::write(
        path,
        &[
            remove("MOOD"),
            remove("Comment"),
            set("Total tracks", &[]),
            remove("NOT THERE"),
        ],
    )
    .expect("remove");
    let f = fields::read_fields(path).expect("read_fields");
    let mut expected = full_fields();
    expected.retain(|(n, _)| !matches!(*n, "MOOD" | "Comment" | "Total tracks"));
    check_fields(&f, &expected, &context);
    let t = read(path).expect("read");
    assert_eq!((t.track_no, t.track_total), (3, 0), "{context}");
    assert!(t.comment.is_empty());

    // Numbers must be digits; nothing is written then.
    let bytes = std::fs::read(path).expect("bytes");
    assert_eq!(
        write::write(path, &[set("Title", &["x"]), set("Track number", &["3a"])]),
        Err("Track number must be a number".to_string())
    );
    assert_eq!(
        write::write(path, &[set("Disc number", &["1", "2"])]),
        Err("Disc number must be a number".to_string())
    );
    assert_eq!(std::fs::read(path).expect("bytes"), bytes, "{context}");

    assert_eq!(pictures(path), pics, "{context}");
    if picture {
        assert_eq!(pics, vec![png()], "{context}");
    }
}

fn flac_fixture(path: &Path) {
    fixtures::write_flac(path, 44_100, 2, Pcm::I16, &sweep(44_100, 2, 9_000, 0.5)).expect("flac");
}

#[test]
fn flac_round_trip() {
    let tmp = Temp::new("flac");
    let path = tmp.path("a.flac");
    flac_fixture(&path);
    round_trip(&path, true);
    let t = read(&path).expect("read");
    assert_eq!(
        (t.codec.as_str(), t.samplerate, t.channels, t.bits),
        ("FLAC", 44_100, 2, 16)
    );
    assert_eq!(t.duration_ms, 204);
}

#[test]
fn opus_round_trip() {
    let tmp = Temp::new("opus");
    let path = tmp.path("a.opus");
    fixtures::write_opus_silent(&path, 2, 100).expect("opus");
    round_trip(&path, true);
    let t = read(&path).expect("read");
    assert_eq!(
        (t.codec.as_str(), t.samplerate, t.channels),
        ("Opus", 48_000, 2)
    );
    // 100 packets of 960 samples minus the 312-sample pre-skip (lofty rounds).
    let ms = (100 * 960 - fixtures::OPUS_PRE_SKIP) * 1000 / 48_000;
    assert!(t.duration_ms.abs_diff(ms) <= 1, "{}", t.duration_ms);
}

#[test]
fn mp3_round_trip_creates_id3v24() {
    let tmp = Temp::new("mp3");
    let path = tmp.path("a.mp3");
    fixtures::write_mp3_silent(&path, 2, 40).expect("mp3");
    round_trip(&path, true);
    let mut f = File::open(&path).expect("open");
    let mp3 = MpegFile::read_from(&mut f, ParseOptions::new()).expect("mpeg");
    assert_eq!(
        mp3.id3v2().expect("id3v2").original_version(),
        Id3v2Version::V4
    );
    assert!(mp3.id3v1().is_none(), "ID3v1 must not be created");
    let t = read(&path).expect("read");
    assert_eq!(
        (t.codec.as_str(), t.samplerate, t.channels),
        ("MP3", 44_100, 2)
    );
    assert!(
        t.duration_ms.abs_diff(40 * 1152 * 1000 / 44_100) <= 5,
        "{}",
        t.duration_ms
    );
}

#[test]
fn mp3_id3v23_stays_v23() {
    let tmp = Temp::new("mp3v23");
    let path = tmp.path("a.mp3");
    fixtures::write_mp3_silent(&path, 1, 20).expect("mp3");
    let mut tag = Id3v2Tag::new();
    tag.insert(Frame::Text(TextInformationFrame::new(
        FrameId::new("TIT2").expect("id"),
        TextEncoding::UTF16,
        "Eski".into(),
    )));
    tag.insert_picture(cover());
    tag.save_to_path(&path, WriteOptions::new().use_id3v23(true))
        .expect("save v2.3");
    let version = |p: &Path| {
        let mut f = File::open(p).expect("open");
        let mp3 = MpegFile::read_from(&mut f, ParseOptions::new()).expect("mpeg");
        mp3.id3v2().expect("id3v2").original_version()
    };
    assert_eq!(version(&path), Id3v2Version::V3);
    let f = fields::read_fields(&path).expect("read_fields");
    check_fields(&f, &[("Title", &["Eski"])], "v2.3 before");
    round_trip(&path, false);
    assert_eq!(version(&path), Id3v2Version::V3);
    assert_eq!(pictures(&path), vec![png()]);
    // Dates ID3v2.3 cannot hold exactly still round-trip (as TXXX:DATE).
    write::write(&path, &[set("Date", &["2019-05"])]).expect("write");
    let t = read(&path).expect("read");
    assert_eq!(t.date, "2019-05");
    assert_eq!(version(&path), Id3v2Version::V3);
}

/// An ID3v1 tag (Latin-1, 128 bytes) appended by hand.
fn append_id3v1(path: &Path, title: &str, artist: &str, album: &str, year: &str, track: u8) {
    let mut tag = vec![0u8; 128];
    tag[..3].copy_from_slice(b"TAG");
    for (range, text) in [
        (3..33, title),
        (33..63, artist),
        (63..93, album),
        (93..97, year),
    ] {
        let bytes = text.as_bytes();
        tag[range.start..range.start + bytes.len()].copy_from_slice(bytes);
    }
    tag[126] = track;
    tag[127] = 17; // Rock
    let mut data = std::fs::read(path).expect("read");
    data.extend_from_slice(&tag);
    std::fs::write(path, data).expect("write");
}

#[test]
fn mp3_id3v1_is_kept_in_sync() {
    let tmp = Temp::new("mp3v1");
    let path = tmp.path("a.mp3");
    fixtures::write_mp3_silent(&path, 2, 20).expect("mp3");
    append_id3v1(&path, "Old title", "Old artist", "Old album", "1999", 5);
    let f = fields::read_fields(&path).expect("read_fields");
    check_fields(
        &f,
        &[
            ("Artist", &["Old artist"]),
            ("Title", &["Old title"]),
            ("Album", &["Old album"]),
            ("Date", &["1999"]),
            ("Genre", &["Rock"]),
            ("Track number", &["5"]),
        ],
        "id3v1 before",
    );
    assert!(f.writable);
    // Changing one field copies the others from ID3v1 into the new ID3v2 tag.
    write::write(&path, &[set("Title", &[TITLE]), set("Artist", ARTISTS)]).expect("write");
    let f = fields::read_fields(&path).expect("read_fields");
    check_fields(
        &f,
        &[
            ("Artist", ARTISTS),
            ("Title", &[TITLE]),
            ("Album", &["Old album"]),
            ("Date", &["1999"]),
            ("Genre", &["Rock"]),
            ("Track number", &["5"]),
        ],
        "id3v1 after",
    );
    let v1 = |p: &Path| {
        let mut f = File::open(p).expect("open");
        let mp3 = MpegFile::read_from(&mut f, ParseOptions::new()).expect("mpeg");
        mp3.id3v1().cloned().expect("id3v1 kept")
    };
    let tag = v1(&path);
    assert_eq!(tag.title.as_deref(), Some("Daglar Daglar Için Sarki"));
    assert_eq!(tag.artist.as_deref(), Some("Baris Manço; Cem Karaca"));
    assert_eq!(tag.album.as_deref(), Some("Old album"));
    assert_eq!(tag.year.as_deref(), Some("1999"));
    assert_eq!((tag.track_number, tag.genre), (Some(5), Some(17)));
    round_trip(&path, true);
    let tag = v1(&path);
    assert_eq!(tag.title.as_deref(), Some("Daglar Daglar Için Sarki"));
    assert_eq!(tag.album.as_deref(), Some("Ölümsüz Eserler güsiöç IGÜSÖÇ"));
    assert_eq!(tag.year.as_deref(), Some("2019"));
    assert_eq!((tag.track_number, tag.genre), (Some(3), None));
    assert_eq!(tag.comment, None);
}

#[test]
fn art_and_replaygain_come_from_any_tag() {
    let tmp = Temp::new("extras");
    let path = tmp.path("a.mp3");
    fixtures::write_mp3_silent(&path, 2, 10).expect("mp3");
    // ID3v2 with only a cover and ReplayGain; the text fields live in ID3v1.
    let mut tag = Id3v2Tag::new();
    tag.insert_picture(cover());
    tag.insert(Frame::UserText(ExtendedTextFrame::new(
        TextEncoding::UTF8,
        "REPLAYGAIN_ALBUM_GAIN".into(),
        "-2.00 dB".into(),
    )));
    tag.save_to_path(&path, WriteOptions::new()).expect("save");
    append_id3v1(&path, "V1 title", "V1 artist", "", "2001", 2);
    let t = read(&path).expect("read");
    assert_eq!(
        (t.title.as_str(), t.artist.as_str(), t.track_no),
        ("V1 title", "V1 artist", 2)
    );
    assert!(t.has_art);
    assert_eq!(t.rg_album_gain, Some(-2.0));
    // A write moves the shown ID3v1 fields into the ID3v2 tag next to the cover.
    write::write(&path, &[set("Album", &["Yeni albüm"])]).expect("write");
    let f = fields::read_fields(&path).expect("read_fields");
    check_fields(
        &f,
        &[
            ("Artist", &["V1 artist"]),
            ("Title", &["V1 title"]),
            ("Album", &["Yeni albüm"]),
            ("Date", &["2001"]),
            ("Genre", &["Rock"]),
            ("Track number", &["2"]),
        ],
        "seeded from ID3v1",
    );
    let t = read(&path).expect("read");
    assert!(t.has_art);
    assert_eq!(t.rg_album_gain, Some(-2.0));
    assert_eq!(pictures(&path), vec![png()]);
}

#[test]
fn wav_round_trip_keeps_riff_info() {
    let tmp = Temp::new("wav");
    let path = tmp.path("a.wav");
    let info = fixtures::InfoTags {
        title: "Eski".into(),
        artist: "Eski Sanatçı".into(),
        album: String::new(),
        genre: "Pop".into(),
        date: "2001".into(),
        track: 4,
    };
    fixtures::write_wav_tagged(&path, 8000, 1, Pcm::I16, &vec![0.0; 800], &info).expect("wav");
    let f = fields::read_fields(&path).expect("read_fields");
    check_fields(
        &f,
        &[
            ("Artist", &["Eski Sanatçı"]),
            ("Title", &["Eski"]),
            ("Date", &["2001"]),
            ("Genre", &["Pop"]),
            ("Track number", &["4"]),
        ],
        "riff before",
    );
    write::write(&path, &[set("Title", &["Yeni"])]).expect("write");
    let f = fields::read_fields(&path).expect("read_fields");
    check_fields(
        &f,
        &[
            ("Artist", &["Eski Sanatçı"]),
            ("Title", &["Yeni"]),
            ("Date", &["2001"]),
            ("Genre", &["Pop"]),
            ("Track number", &["4"]),
        ],
        "riff after",
    );
    round_trip(&path, true);
    let mut file = File::open(&path).expect("open");
    let wav = lofty::iff::wav::WavFile::read_from(&mut file, ParseOptions::new()).expect("wav");
    let riff = wav.riff_info().expect("RIFF INFO kept");
    assert_eq!(riff.get("INAM"), Some("Eski"));
    let t = read(&path).expect("read");
    assert_eq!((t.codec.as_str(), t.duration_ms), ("PCM", 100));
}

#[test]
fn aiff_round_trip() {
    let tmp = Temp::new("aiff");
    let path = tmp.path("a.aiff");
    fixtures::write_aiff(&path, 8000, 2, Pcm::I24, &vec![0.0; 1600]).expect("aiff");
    round_trip(&path, true);
    let t = read(&path).expect("read");
    assert_eq!((t.codec.as_str(), t.bits, t.duration_ms), ("PCM", 24, 100));
}

/// Decodes the whole file with Lorem's own decoder (libwavpack / Monkey's Audio SDK).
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

/// APEv2 at the end of the file: the full round trip (the cover becomes a binary
/// `Cover Art (Front)` item), the cover panel finds that cover, and the audio still
/// decodes to the same samples (the tag never touches the stream before it).
fn ape_tag_round_trip(path: &Path, codec: &str) {
    let samples = decode_all(path);
    assert!(!samples.is_empty());
    round_trip(path, true);
    let t = read(path).expect("read");
    assert_eq!(
        (t.codec.as_str(), t.samplerate, t.channels, t.bits),
        (codec, 44_100, 2, 16)
    );
    assert!(t.lossless && t.has_art, "{codec}");
    assert_eq!(t.duration_ms, 100);
    assert_eq!(
        lorem::art::local::embedded_picture(path),
        Some(png()),
        "{codec}"
    );
    assert_eq!(decode_all(path), samples, "{codec}: audio changed");
    let tags = lofty::read_from_path(path).expect("lofty read");
    assert!(
        tags.tag(lofty::tag::TagType::Ape).is_some(),
        "{codec}: no APEv2"
    );
}

#[test]
fn wavpack_round_trip() {
    let tmp = Temp::new("wavpack");
    let path = tmp.path("a.wv");
    let fixture = fixtures::WavPackFixture {
        rate: 44_100,
        channels: 2,
        pcm: Pcm::I16,
        hybrid_bits: None,
        correction: false,
    };
    fixtures::write_wavpack(&path, &sweep(44_100, 2, 4_410, 0.5), &fixture).expect("wv");
    ape_tag_round_trip(&path, "WavPack");
}

#[test]
fn ape_round_trip() {
    let tmp = Temp::new("ape");
    let path = tmp.path("a.ape");
    let samples = sweep(44_100, 2, 4_410, 0.5);
    let level = lorem::sys::ape::LEVEL_NORMAL;
    fixtures::write_ape(&path, 44_100, 2, Pcm::I16, &samples, level).expect("ape");
    ape_tag_round_trip(&path, "APE");
}

/// Offset in the `stco` atom of an MP4 file.
fn chunk_offset(data: &[u8]) -> usize {
    let i = data.windows(4).position(|w| w == b"stco").expect("stco");
    let b = &data[i + 12..i + 16];
    u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize
}

#[test]
fn m4a_round_trip() {
    let tmp = Temp::new("m4a");
    let path = tmp.path("a.m4a");
    fixtures::write_m4a_stub(&path, 44_100, 2, 43).expect("m4a");
    let t = read(&path).expect("read");
    assert_eq!(
        (t.codec.as_str(), t.samplerate, t.channels),
        ("AAC", 44_100, 2)
    );
    assert_eq!(t.duration_ms, 43 * 1024 * 1000 / 44_100);
    // The stub has no `udta`: our first write creates it (lofty alone would leave the
    // chunk offsets pointing into the grown `moov`).
    write::write(&path, &[set("Title", &["İlk"])]).expect("write");
    let data = std::fs::read(&path).expect("bytes");
    let at = chunk_offset(&data);
    assert_eq!(&data[at..at + 8], &fixtures::M4A_STUB_FRAME);
    round_trip(&path, true);
    // moov grew in front of mdat: the chunk offset must follow.
    let data = std::fs::read(&path).expect("bytes");
    let at = chunk_offset(&data);
    assert_eq!(&data[at..at + 8], &fixtures::M4A_STUB_FRAME);
    // Numbers beyond MP4's 16-bit fields are refused.
    assert!(write::write(&path, &[set("Track number", &["70000"])])
        .is_err_and(|e| e.starts_with("Cannot write tags:")));
}

#[test]
fn flac_without_padding_and_with_id3v2_stays_valid() {
    let tmp = Temp::new("flacpad");
    // Last metadata block = VORBIS_COMMENT (padding removed): the lofty 0.21 writer
    // corrupts this layout; ours must keep the stream decodable.
    let path = tmp.path("a.flac");
    flac_fixture(&path);
    let mut data = std::fs::read(&path).expect("bytes");
    let vc_header = 4 + 4 + 34;
    let vc_len = u32::from_be_bytes([
        0,
        data[vc_header + 1],
        data[vc_header + 2],
        data[vc_header + 3],
    ]) as usize;
    data[vc_header] |= 0x80;
    let pad_start = vc_header + 4 + vc_len;
    data.drain(pad_start..pad_start + 4 + 1024);
    std::fs::write(&path, &data).expect("write");
    let audio = data[pad_start..].to_vec();
    write::write(&path, &full_edits()).expect("write");
    check_fields(
        &fields::read_fields(&path).expect("fields"),
        &full_fields(),
        "no padding",
    );
    let after = std::fs::read(&path).expect("bytes");
    assert!(after.ends_with(&audio), "audio frames must be untouched");
    let mut d = lorem::audio::decoder::open(&path).expect("decodable");
    assert_eq!(d.frames(), Some(9_000));
    let mut buf = vec![0f32; 2 * 9_000];
    let mut got = 0;
    while got < 9_000 {
        let n = d.read(&mut buf[got * 2..]).expect("decode");
        if n == 0 {
            break;
        }
        got += n;
    }
    assert_eq!(got, 9_000);
    let want = sweep(44_100, 2, 9_000, 0.5);
    for (a, b) in buf.iter().zip(&want) {
        assert_eq!(*a, fixtures::quantize(*b, Pcm::I16));
    }

    // A leading ID3v2 tag (non-standard in FLAC) is kept as it is.
    let path = tmp.path("b.flac");
    flac_fixture(&path);
    let mut id3 = Id3v2Tag::new();
    id3.insert(Frame::Text(TextInformationFrame::new(
        FrameId::new("TIT2").expect("id"),
        TextEncoding::UTF8,
        "ID3 title".into(),
    )));
    let mut head = Vec::new();
    id3.dump_to(&mut head, WriteOptions::new()).expect("dump");
    let mut data = head.clone();
    data.extend(std::fs::read(&path).expect("bytes"));
    std::fs::write(&path, &data).expect("write");
    write::write(&path, &[set("Title", &[TITLE])]).expect("write");
    let f = fields::read_fields(&path).expect("fields");
    check_fields(&f, &[("Title", &[TITLE])], "flac with id3v2");
    assert!(std::fs::read(&path).expect("bytes").starts_with(&head));
}

#[test]
fn foreign_items_are_read_and_kept() {
    let tmp = Temp::new("foreign");
    let path = tmp.path("a.mp3");
    fixtures::write_mp3_silent(&path, 2, 20).expect("mp3");
    let mut tag = Id3v2Tag::new();
    let text = |id: &str, v: &str| {
        Frame::Text(TextInformationFrame::new(
            FrameId::new(id.to_string()).expect("id"),
            TextEncoding::UTF8,
            v.into(),
        ))
    };
    let txxx = |d: &str, v: &str| {
        Frame::UserText(ExtendedTextFrame::new(
            TextEncoding::UTF8,
            d.into(),
            v.into(),
        ))
    };
    tag.insert(text("TPE1", "Tek\0İki"));
    tag.insert(text("TCON", "17\0Türkü"));
    tag.insert(text("TPUB", "Plak Şirketi"));
    tag.insert(text("TCOM", "Bach\0Händel"));
    tag.insert(text("TBPM", "120"));
    tag.insert(text("TRCK", "7/9"));
    tag.insert(txxx("MOOD", "Sakin"));
    tag.insert(txxx("MusicBrainz Album Id", "1234"));
    tag.insert(txxx("REPLAYGAIN_TRACK_GAIN", "-6.50 dB"));
    tag.insert(txxx("REPLAYGAIN_TRACK_PEAK", "0.98"));
    tag.insert(Frame::Comment(CommentFrame::new(
        TextEncoding::UTF8,
        *b"eng",
        "iTunNORM".into(),
        "00000001".into(),
    )));
    tag.insert(Frame::UnsynchronizedText(UnsynchronizedTextFrame::new(
        TextEncoding::UTF8,
        *b"eng",
        String::new(),
        "Söz satırı".into(),
    )));
    tag.save_to_path(&path, WriteOptions::new()).expect("save");

    let f = fields::read_fields(&path).expect("read_fields");
    let expected: &[(&str, &[&str])] = &[
        ("Artist", &["Tek", "İki"]),
        ("Genre", &["Rock", "Türkü"]),
        ("Track number", &["7"]),
        ("Total tracks", &["9"]),
        ("Composer", &["Bach", "Händel"]),
        ("BPM", &["120"]),
        ("LABEL", &["Plak Şirketi"]),
        ("MOOD", &["Sakin"]),
        ("MUSICBRAINZ_ALBUMID", &["1234"]),
    ];
    check_fields(&f, expected, "foreign");
    let t = read(&path).expect("read");
    assert_eq!(t.artist, "Tek; İki");
    assert_eq!(t.genre, "Rock; Türkü");
    assert_eq!(t.composer, "Bach; Händel");
    assert_eq!((t.rg_track_gain, t.rg_track_peak), (Some(-6.5), Some(0.98)));
    assert!(t.has_lyrics);

    write::write(&path, &[set("Title", &["Başlık"]), set("bpm", &["128"])]).expect("write");
    let mut file = File::open(&path).expect("open");
    let mp3 = MpegFile::read_from(&mut file, ParseOptions::new()).expect("mpeg");
    let id3 = mp3.id3v2().expect("id3v2");
    let has = |pred: &dyn Fn(&Frame<'_>) -> bool| id3.into_iter().any(pred);
    assert!(has(
        &|f| matches!(f, Frame::UnsynchronizedText(u) if u.content == "Söz satırı")
    ));
    assert!(has(
        &|f| matches!(f, Frame::Comment(c) if c.description == "iTunNORM")
    ));
    assert!(has(
        &|f| matches!(f, Frame::UserText(u) if u.description == "REPLAYGAIN_TRACK_GAIN")
    ));
    assert!(has(
        &|f| matches!(f, Frame::UserText(u) if u.description == "MusicBrainz Album Id")
    ));
    let f = fields::read_fields(&path).expect("read_fields");
    let mut expected = expected.to_vec();
    expected.push(("Title", &["Başlık"]));
    for e in expected.iter_mut() {
        if e.0 == "BPM" {
            e.1 = &["128"];
        }
    }
    check_fields(&f, &expected, "foreign after");
    let t = read(&path).expect("read");
    assert_eq!(t.rg_track_gain, Some(-6.5));
}

#[test]
fn mp4_freeform_and_multi_value_atoms_are_read() {
    let tmp = Temp::new("mp4ff");
    let path = tmp.path("a.m4a");
    fixtures::write_m4a_stub(&path, 48_000, 1, 10).expect("m4a");
    let mut file = File::open(&path).expect("open");
    let mut mp4 = Mp4File::read_from(&mut file, ParseOptions::new()).expect("mp4");
    drop(file);
    let mut ilst = mp4.remove_ilst().unwrap_or_default();
    let freeform = |name: &'static str| AtomIdent::Freeform {
        mean: Cow::Borrowed("com.apple.iTunes"),
        name: Cow::Borrowed(name),
    };
    ilst.insert(
        Atom::from_collection(
            AtomIdent::Fourcc(*b"\xa9ART"),
            vec![AtomData::UTF8("Bir".into()), AtomData::UTF8("İki".into())],
        )
        .expect("atom"),
    );
    ilst.insert(Atom::new(freeform("MOOD"), AtomData::UTF8("Neşeli".into())));
    ilst.insert(Atom::new(
        freeform("My Field"),
        AtomData::UTF8("değer".into()),
    ));
    ilst.insert(Atom::new(
        freeform("iTunSMPB"),
        AtomData::UTF8(" 00000000".into()),
    ));
    ilst.insert(Atom::new(
        freeform("replaygain_album_gain"),
        AtomData::UTF8("-3.00 dB".into()),
    ));
    ilst.save_to_path(&path, WriteOptions::new()).expect("save");
    let f = fields::read_fields(&path).expect("read_fields");
    check_fields(
        &f,
        &[
            ("Artist", &["Bir", "İki"]),
            ("MOOD", &["Neşeli"]),
            ("MY FIELD", &["değer"]),
        ],
        "mp4 freeform",
    );
    let t = read(&path).expect("read");
    assert_eq!(t.artist, "Bir; İki");
    assert_eq!(t.rg_album_gain, Some(-3.0));
    // Editing a custom field keeps the original freeform spelling.
    write::write(&path, &[set("MY FIELD", &["yeni"])]).expect("write");
    let mut file = File::open(&path).expect("open");
    let mp4 = Mp4File::read_from(&mut file, ParseOptions::new()).expect("mp4");
    let ilst = mp4.ilst().expect("ilst");
    let get = |name: &'static str| {
        ilst.get(&freeform(name))
            .and_then(|a| a.data().next().cloned())
    };
    assert_eq!(get("My Field"), Some(AtomData::UTF8("yeni".into())));
    assert!(get("iTunSMPB").is_some());
    assert!(get("replaygain_album_gain").is_some());
}

/// Raw ID3v2.4 tag bytes built with lofty.
fn id3_bytes() -> Vec<u8> {
    let mut tag = Id3v2Tag::new();
    for (id, v) in [
        ("TIT2", "DSD Başlık"),
        ("TPE1", "Bir\0İki"),
        ("TALB", "Albüm"),
        ("TRCK", "3/12"),
        ("TCON", "Caz"),
    ] {
        tag.insert(Frame::Text(TextInformationFrame::new(
            FrameId::new(id.to_string()).expect("id"),
            TextEncoding::UTF8,
            v.into(),
        )));
    }
    tag.insert(Frame::Timestamp(lofty::id3::v2::TimestampFrame::new(
        FrameId::new("TDRC").expect("id"),
        TextEncoding::UTF8,
        "2019-05-01".parse().expect("timestamp"),
    )));
    let mut out = Vec::new();
    tag.dump_to(&mut out, WriteOptions::new()).expect("dump");
    out
}

#[test]
fn dsf_is_read_only_with_id3v2() {
    let tmp = Temp::new("dsf");
    let path = tmp.path("a.dsf");
    fixtures::write_dsf(&path, 2_822_400, 2, 282_240, Some(&id3_bytes())).expect("dsf");
    let f = fields::read_fields(&path).expect("read_fields");
    assert!(!f.writable);
    check_fields(
        &f,
        &[
            ("Artist", &["Bir", "İki"]),
            ("Title", &["DSD Başlık"]),
            ("Album", &["Albüm"]),
            ("Date", &["2019-05-01"]),
            ("Genre", &["Caz"]),
            ("Track number", &["3"]),
            ("Total tracks", &["12"]),
        ],
        "dsf",
    );
    let t = read(&path).expect("read");
    assert_eq!((t.codec.as_str(), t.lossless), ("DSD", true));
    assert_eq!((t.samplerate, t.channels, t.bits), (2_822_400, 2, 1));
    assert_eq!(t.duration_ms, 100);
    assert_eq!(t.bitrate, 5644);
    assert_eq!(t.artist, "Bir; İki");
    assert_eq!(
        (t.title.as_str(), t.date.as_str(), t.track_no),
        ("DSD Başlık", "2019-05-01", 3)
    );
    assert!(!write::is_writable(&path));
    let bytes = std::fs::read(&path).expect("bytes");
    assert_eq!(
        write::write(&path, &[set("Title", &["x"])]),
        Err("Read-only format".to_string())
    );
    assert_eq!(std::fs::read(&path).expect("bytes"), bytes);

    let bare = tmp.path("b.dsf");
    fixtures::write_dsf(&bare, 2_822_400, 1, 28_224, None).expect("dsf");
    check_fields(
        &fields::read_fields(&bare).expect("read_fields"),
        &[],
        "bare dsf",
    );
    assert_eq!(read(&bare).expect("read").duration_ms, 10);
}

/// A minimal DSDIFF file: FRM8/DSD with PROP (FS, CHNL) and a DSD sound chunk.
fn dff_bytes() -> Vec<u8> {
    fn chunk(id: &[u8; 4], body: &[u8]) -> Vec<u8> {
        let mut c = id.to_vec();
        c.extend_from_slice(&(body.len() as u64).to_be_bytes());
        c.extend_from_slice(body);
        if body.len() % 2 == 1 {
            c.push(0);
        }
        c
    }
    let mut prop = b"SND ".to_vec();
    prop.extend(chunk(b"FS  ", &2_822_400u32.to_be_bytes()));
    prop.extend(chunk(
        b"CHNL",
        &[0, 2, b'S', b'L', b'F', b'T', b'S', b'R', b'G', b'T'],
    ));
    prop.extend(chunk(b"CMPR", b"DSD \x0enot compressed\0"));
    let mut body = b"DSD ".to_vec();
    body.extend(chunk(b"FVER", &[1, 5, 0, 0]));
    body.extend(chunk(b"PROP", &prop));
    body.extend(chunk(b"DSD ", &vec![0x69; 2 * 3528]));
    chunk(b"FRM8", &body)
}

#[test]
fn dff_is_read_only() {
    let tmp = Temp::new("dff");
    let path = tmp.path("a.dff");
    std::fs::write(&path, dff_bytes()).expect("dff");
    let f = fields::read_fields(&path).expect("read_fields");
    assert!(!f.writable);
    check_fields(&f, &[], "dff");
    let t = read(&path).expect("read");
    assert_eq!(
        (t.codec.as_str(), t.samplerate, t.channels),
        ("DSD", 2_822_400, 2)
    );
    assert_eq!(t.duration_ms, 10);
    assert!(!write::is_writable(&path));
    assert_eq!(
        write::write(&path, &[set("Title", &["x"])]),
        Err("Read-only format".to_string())
    );
}

#[test]
fn errors_are_short() {
    let tmp = Temp::new("errors");
    let missing = tmp.path("missing.flac");
    assert_eq!(
        fields::read_fields(&missing),
        Err("File not found".to_string())
    );
    assert_eq!(
        write::write(&missing, &[set("Title", &["x"])]),
        Err("File not found".to_string())
    );
    assert!(!write::is_writable(&missing));
    let dsf = tmp.path("missing.dsf");
    assert_eq!(
        write::write(&dsf, &[set("Title", &["x"])]),
        Err("File not found".to_string())
    );

    let text = tmp.path("notes.txt");
    std::fs::write(&text, "not audio").expect("txt");
    let f = fields::read_fields(&text).expect("unknown formats list empty fields");
    assert!(!f.writable);
    check_fields(&f, &[], "unknown");
    assert_eq!(
        write::write(&text, &[set("Title", &["x"])]),
        Err("Read-only format".to_string())
    );
    assert!(!write::is_writable(&text));

    let path = tmp.path("a.mp3");
    fixtures::write_mp3_silent(&path, 2, 10).expect("mp3");
    // Untagged: all standard fields listed empty; removing a missing field creates no tag.
    let f = fields::read_fields(&path).expect("read_fields");
    assert!(f.writable);
    check_fields(&f, &[], "untagged");
    let bytes = std::fs::read(&path).expect("bytes");
    write::write(&path, &[remove("Title"), set("MOOD", &[" ", ""])]).expect("no-op");
    assert_eq!(std::fs::read(&path).expect("bytes"), bytes);
    assert_eq!(
        write::write(&path, &[set("Bad=Name", &["x"])]),
        Err("Cannot write tags: invalid field name \"Bad=Name\"".to_string())
    );
    let mut perms = std::fs::metadata(&path).expect("meta").permissions();
    perms.set_readonly(true);
    std::fs::set_permissions(&path, perms.clone()).expect("read-only");
    assert_eq!(
        write::write(&path, &[set("Title", &["x"])]),
        Err("Access denied".to_string())
    );
    #[allow(clippy::permissions_set_readonly_false)]
    perms.set_readonly(false);
    std::fs::set_permissions(&path, perms).expect("writable");

    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .expect("exclusive open");
        assert_eq!(
            write::write(&path, &[set("Title", &["x"])]),
            Err("File in use".to_string())
        );
        drop(lock);
    }
    write::write(&path, &[set("Title", &["x"])]).expect("write after unlock");
}

/// A decodable PNG of `w`×`h` grey pixels.
fn real_png(w: u32, h: u32) -> Vec<u8> {
    let _com = lorem::sys::com::ComGuard::mta();
    let gfx = lorem::sys::d2d::Gfx::new().expect("gfx");
    lorem::sys::wic::encode_png_bgra(&gfx, w, h, &vec![0x80; (w * h * 4) as usize]).expect("png")
}

/// Front cover pictures lofty sees (FLAC PICTURE blocks and APEv2 items included).
fn front_covers(path: &Path) -> Vec<Vec<u8>> {
    lofty_pictures(path)
        .iter()
        .filter(|p| matches!(p.pic_type(), PictureType::CoverFront | PictureType::Other))
        .map(|p| p.data().to_vec())
        .collect()
}

#[test]
fn covers_are_embedded_and_replaced() {
    // §12 "Embed into selected files": the front cover is added, a second embed
    // replaces it, the other fields stay and FLAC audio frames are untouched.
    let tmp = Temp::new("cover");
    let first = real_png(4, 4);
    let second = real_png(6, 6);
    let flac = tmp.path("a.flac");
    flac_fixture(&flac);
    let mp3 = tmp.path("b.mp3");
    fixtures::write_mp3_silent(&mp3, 2, 40).expect("mp3");
    let opus = tmp.path("c.opus");
    fixtures::write_opus_silent(&opus, 2, 20).expect("opus");
    let wav = tmp.path("d.wav");
    fixtures::write_wav(&wav, 44_100, 2, Pcm::I16, &sweep(44_100, 2, 4_410, 0.5)).expect("wav");
    let m4a = tmp.path("e.m4a");
    fixtures::write_m4a_stub(&m4a, 44_100, 2, 4_096).expect("m4a");
    let wv = tmp.path("f.wv");
    let lossless = fixtures::WavPackFixture {
        rate: 44_100,
        channels: 2,
        pcm: Pcm::I16,
        hybrid_bits: None,
        correction: false,
    };
    fixtures::write_wavpack(&wv, &sweep(44_100, 2, 4_410, 0.5), &lossless).expect("wv");
    let ape = tmp.path("g.ape");
    let level = lorem::sys::ape::LEVEL_FAST;
    fixtures::write_ape(
        &ape,
        44_100,
        2,
        Pcm::I16,
        &sweep(44_100, 2, 4_410, 0.5),
        level,
    )
    .expect("ape");
    for path in [&flac, &mp3, &opus, &wav, &m4a, &wv, &ape] {
        let context = path.display().to_string();
        write::write(path, &[set("Title", &["Kapak Testi"])]).expect("title");
        let audio_before = std::fs::read(path).expect("bytes");
        write::write(
            path,
            &[Edit::Cover {
                data: first.clone(),
            }],
        )
        .expect("embed");
        assert_eq!(front_covers(path), vec![first.clone()], "{context}");
        assert_eq!(
            lorem::art::local::embedded_picture(path),
            Some(first.clone()),
            "{context}"
        );
        write::write(
            path,
            &[Edit::Cover {
                data: second.clone(),
            }],
        )
        .expect("replace");
        assert_eq!(
            front_covers(path),
            vec![second.clone()],
            "{context}: replaced"
        );
        let t = read(path).expect("read");
        assert_eq!(t.title, "Kapak Testi", "{context}: fields kept");
        if path == &flac {
            let after = std::fs::read(path).expect("bytes");
            let tail = audio_before.len().min(after.len()).min(4_000);
            assert_eq!(
                &after[after.len() - tail..],
                &audio_before[audio_before.len() - tail..],
                "FLAC audio frames untouched"
            );
            let d = lorem::audio::decoder::open(path).expect("decodable");
            assert_eq!(d.frames(), Some(9_000));
        }
    }
    // Field edits and a cover in one batch; not a picture → error, file unchanged.
    write::write(
        &mp3,
        &[
            set("Album", &["Göm"]),
            Edit::Cover {
                data: first.clone(),
            },
        ],
    )
    .expect("both");
    assert_eq!(front_covers(&mp3), vec![first.clone()]);
    assert_eq!(read(&mp3).expect("read").album, "Göm");
    let before = std::fs::read(&mp3).expect("bytes");
    let err = write::write(
        &mp3,
        &[Edit::Cover {
            data: b"not an image".to_vec(),
        }],
    )
    .expect_err("not a picture");
    assert_eq!(err, "Cannot write tags: not a picture");
    assert_eq!(std::fs::read(&mp3).expect("bytes"), before);
}

/// An ID3v2.3 tag with a title and a UTF-16 front cover whose description is empty
/// (BOM + terminator), as many taggers write it.
fn id3v23_with_utf16_cover(picture: &[u8]) -> Vec<u8> {
    let frame = |id: &[u8], body: &[u8]| {
        let mut f = id.to_vec();
        f.extend_from_slice(&(body.len() as u32).to_be_bytes());
        f.extend_from_slice(&[0, 0]);
        f.extend_from_slice(body);
        f
    };
    let mut apic = vec![1u8];
    apic.extend_from_slice(b"image/png\0");
    apic.push(3);
    apic.extend_from_slice(&[0xFF, 0xFE, 0, 0]);
    apic.extend_from_slice(picture);
    let mut frames = frame(b"TIT2", b"\0Old title");
    frames.extend(frame(b"APIC", &apic));
    let size = frames.len() as u32;
    let mut tag = b"ID3\x03\x00\x00".to_vec();
    tag.extend_from_slice(&[
        ((size >> 21) & 0x7F) as u8,
        ((size >> 14) & 0x7F) as u8,
        ((size >> 7) & 0x7F) as u8,
        (size & 0x7F) as u8,
    ]);
    tag.extend(frames);
    tag
}

#[test]
fn utf16_covers_survive_id3v23_writes() {
    // lofty 0.21 corrupts APIC frames with an empty description when it saves them
    // as UTF-16 (every ID3v2.3 save); our writes must keep the cover readable.
    let tmp = Temp::new("apic23");
    let path = tmp.path("a.mp3");
    fixtures::write_mp3_silent(&path, 2, 40).expect("mp3");
    let picture = real_png(5, 5);
    let mut data = id3v23_with_utf16_cover(&picture);
    data.extend(std::fs::read(&path).expect("bytes"));
    std::fs::write(&path, &data).expect("write");
    assert_eq!(
        pictures(&path),
        vec![picture.clone()],
        "fixture cover readable"
    );
    write::write(&path, &[set("Title", &["New title"])]).expect("write");
    assert_eq!(read(&path).expect("read").title, "New title");
    assert_eq!(
        pictures(&path),
        vec![picture.clone()],
        "cover kept after a v2.3 write"
    );
    let head = std::fs::read(&path).expect("bytes");
    assert_eq!(&head[..4], b"ID3\x03", "stays ID3v2.3");
    // A cover embedded into the v2.3 tag is readable too.
    let other = real_png(7, 7);
    write::write(
        &path,
        &[Edit::Cover {
            data: other.clone(),
        }],
    )
    .expect("embed");
    assert_eq!(front_covers(&path), vec![other]);
}

/// "Embed in tags" (§13.4) goes through the tag writer as `Edit::Lyrics`:
/// synced LRC (with its offset) becomes USLT + SYLT in MP3 and `LYRICS` in FLAC,
/// next to ordinary field edits of the same batch; an empty text removes it.
#[test]
fn lyrics_are_embedded_through_the_tag_writer() {
    use lorem::lyrics::embedded;
    let tmp = Temp::new("lyrics");
    let lrc = "[ti:Harbour Lights]\n[offset:500]\n[00:12.00]Salt on the window\n[00:19.00]counting the ferries\n";
    let mp3 = tmp.path("a.mp3");
    fixtures::write_mp3_silent(&mp3, 2, 40).expect("mp3");
    let flac = tmp.path("a.flac");
    flac_fixture(&flac);
    for path in [&mp3, &flac] {
        let edits = vec![
            set("title", &["Harbour Lights"]),
            Edit::Lyrics {
                text: lrc.to_string(),
            },
        ];
        write::write(path, &edits).expect("write");
        let e = embedded::read(path).expect("embedded lyrics");
        assert!(e.synced, "{}", path.display());
        let times: Vec<Option<u32>> = e.lyrics.lines.iter().map(|l| l.time_ms).collect();
        // SYLT times carry the offset; the LRC text keeps `[offset:]`.
        let shifted = times == [Some(11_500), Some(18_500)];
        let tagged = times == [Some(12_000), Some(19_000)] && e.lyrics.meta.offset_ms == 500;
        assert!(shifted || tagged, "{}: {times:?}", path.display());
        assert_eq!(read(path).expect("read").title, "Harbour Lights");
        // Lyrics alone, then removed.
        write::write(
            path,
            &[Edit::Lyrics {
                text: "plain words".into(),
            }],
        )
        .expect("plain");
        let e = embedded::read(path).expect("plain lyrics");
        assert!(!e.synced);
        assert_eq!(e.text, "plain words");
        write::write(
            path,
            &[Edit::Lyrics {
                text: String::new(),
            }],
        )
        .expect("remove");
        assert!(embedded::read(path).is_none(), "{}", path.display());
        assert_eq!(read(path).expect("read").title, "Harbour Lights");
    }
}

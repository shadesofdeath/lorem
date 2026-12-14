//! Format-native tag access behind `fields`, `write` and `read`: loads a file with its
//! concrete lofty type and maps each native item (ID3v2 frame, Vorbis comment, APE
//! item, MP4 atom) to a display field and back. lofty's generic `Tag` is not used for
//! writing: its conversions drop multi-value MP4 atoms and 4-letter TXXX descriptions.

use super::fields::{
    self, FieldMap, ALBUM, ALBUM_ARTIST, ARTIST, COMMENT, COMPOSER, DATE, DISC, DISCS, GENRE,
    STANDARD, TITLE, TRACK, TRACKS,
};
use crate::t;
use lofty::aac::AacFile;
use lofty::ape::{ApeFile, ApeItem, ApeTag};
use lofty::config::{ParseOptions, WriteOptions};
use lofty::error::{ErrorKind, LoftyError};
use lofty::file::FileType;
use lofty::flac::FlacFile;
use lofty::id3::v1::GENRES;
use lofty::id3::v2::{
    CommentFrame, ExtendedTextFrame, Frame, FrameId, Id3v2Tag, TextInformationFrame, TimestampFrame,
};
use lofty::iff::aiff::AiffFile;
use lofty::iff::wav::WavFile;
use lofty::mp4::{Atom, AtomData, AtomIdent, Ilst, Mp4File};
use lofty::mpeg::MpegFile;
use lofty::musepack::MpcFile;
use lofty::ogg::{OggPictureStorage, OpusFile, SpeexFile, VorbisComments, VorbisFile};
use lofty::picture::{Picture, PictureInformation, PictureType};
use lofty::prelude::*;
use lofty::probe::Probe;
use lofty::properties::FileProperties;
use lofty::tag::items::Timestamp;
use lofty::tag::{ItemValue, Tag, TagType};
use lofty::wavpack::WavPackFile;
use lofty::TextEncoding;
use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::io::{Read, Seek};
use std::path::Path;

/// iTunes freeform namespace for custom MP4 fields.
pub(crate) const ITUNES: &str = "com.apple.iTunes";
const TRKN: [u8; 4] = *b"trkn";
const DISK: [u8; 4] = *b"disk";
const LYR: [u8; 4] = *b"\xa9lyr";
const COVR: [u8; 4] = *b"covr";
/// ID3v2.4 frames lofty drops when saving ID3v2.3 (plus TDOR, which it cuts to a year);
/// fields using them go to TXXX in v2.3 tags.
const V23_DROPPED: &[&str] = &[
    "TDEN", "TDOR", "TDRL", "TDTG", "TMOO", "TPRO", "TSOA", "TSOP", "TSOT", "TSST",
];

/// A tag read item by item.
#[derive(Clone)]
pub(crate) enum Native {
    Id3v2(Id3v2Tag),
    Vorbis(VorbisComments),
    Ape(ApeTag),
    Mp4(Ilst),
    /// Read-only sources (RIFF INFO, AIFF text chunks, ID3v1) via lofty's generic tag.
    Generic(Tag),
}

/// A file's properties and tags.
pub(crate) struct Loaded {
    pub file_type: FileType,
    pub props: FileProperties,
    /// The format's primary tag, when present.
    pub primary: Option<Native>,
    /// Other tags, in display preference order.
    pub others: Vec<Native>,
    /// FLAC picture blocks (outside the tags).
    pub block_pictures: bool,
}

/// Why a file could not be loaded.
pub(crate) enum LoadError {
    /// lofty does not know the format.
    Unknown,
    Io(std::io::Error),
    Lofty(LoftyError),
}

impl LoadError {
    pub(crate) fn message(&self, context: &str) -> String {
        match self {
            LoadError::Unknown => t!("tagedit.read_only_format").into(),
            LoadError::Io(e) => io_message(e, context),
            LoadError::Lofty(e) => lofty_message(e, context),
        }
    }
}

/// Short error text in the interface language (§18): `File not found`, `Access
/// denied`, `File in use` or `<context>: <reason>` (`context`: [`cannot_write`]
/// or [`cannot_read`]).
pub(crate) fn io_message(e: &std::io::Error, context: &str) -> String {
    match e.kind() {
        std::io::ErrorKind::NotFound => t!("tagedit.file_not_found").into(),
        std::io::ErrorKind::PermissionDenied => t!("tagedit.access_denied").into(),
        // ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION
        _ if matches!(e.raw_os_error(), Some(32 | 33)) => t!("tagedit.file_in_use").into(),
        _ => format!("{context}: {e}"),
    }
}

/// `Cannot write tags` in the interface language (the context of write errors).
pub(crate) fn cannot_write() -> &'static str {
    t!("tagedit.cannot_write")
}

/// `Cannot read tags` in the interface language.
pub(crate) fn cannot_read() -> &'static str {
    t!("tagedit.cannot_read")
}

pub(crate) fn lofty_message(e: &LoftyError, context: &str) -> String {
    match e.kind() {
        ErrorKind::Io(io) => io_message(io, context),
        _ => format!("{context}: {e}"),
    }
}

/// Formats whose primary tag lofty can write.
pub(crate) fn writable(ft: FileType) -> bool {
    matches!(
        ft,
        FileType::Mpeg
            | FileType::Flac
            | FileType::Opus
            | FileType::Vorbis
            | FileType::Speex
            | FileType::Wav
            | FileType::Aiff
            | FileType::Mp4
            | FileType::Ape
            | FileType::WavPack
            | FileType::Mpc
            | FileType::Aac
    )
}

/// An empty primary tag for a format.
pub(crate) fn new_primary(ft: FileType) -> Native {
    match ft {
        FileType::Flac | FileType::Opus | FileType::Vorbis | FileType::Speex => {
            Native::Vorbis(VorbisComments::new())
        }
        FileType::Ape | FileType::WavPack | FileType::Mpc => Native::Ape(ApeTag::new()),
        FileType::Mp4 => Native::Mp4(Ilst::new()),
        _ => Native::Id3v2(Id3v2Tag::new()),
    }
}

/// The file type lofty detects (content first, then extension).
pub(crate) fn file_type(path: &Path) -> Result<FileType, LoadError> {
    let probe = Probe::open(path)
        .map_err(LoadError::Lofty)?
        .guess_file_type()
        .map_err(LoadError::Io)?;
    probe.file_type().ok_or(LoadError::Unknown)
}

/// Loads properties and every tag; `cover_art` also reads pictures (needed for writes,
/// which must keep them).
pub(crate) fn load(path: &Path, cover_art: bool) -> Result<Loaded, LoadError> {
    let probe = Probe::open(path)
        .map_err(LoadError::Lofty)?
        .guess_file_type()
        .map_err(LoadError::Io)?;
    let Some(ft) = probe.file_type() else {
        return Err(LoadError::Unknown);
    };
    let mut reader = probe.into_inner();
    reader.rewind().map_err(LoadError::Io)?;
    let options = ParseOptions::new().read_cover_art(cover_art);
    load_from(&mut reader, ft, options)
        .map_err(LoadError::Lofty)?
        .ok_or(LoadError::Unknown)
}

fn generic(tag: impl Into<Tag>) -> Native {
    Native::Generic(tag.into())
}

fn loaded(
    file_type: FileType,
    props: impl Into<FileProperties>,
    primary: Option<Native>,
    others: Vec<Option<Native>>,
) -> Loaded {
    Loaded {
        file_type,
        props: props.into(),
        primary,
        others: others.into_iter().flatten().collect(),
        block_pictures: false,
    }
}

fn load_from<R: Read + Seek>(
    r: &mut R,
    ft: FileType,
    o: ParseOptions,
) -> Result<Option<Loaded>, LoftyError> {
    Ok(Some(match ft {
        FileType::Mpeg => {
            let mut f = MpegFile::read_from(r, o)?;
            let others = vec![
                f.remove_ape().map(Native::Ape),
                f.remove_id3v1().map(generic),
            ];
            loaded(
                ft,
                *f.properties(),
                f.remove_id3v2().map(Native::Id3v2),
                others,
            )
        }
        FileType::Aac => {
            let mut f = AacFile::read_from(r, o)?;
            let others = vec![f.remove_id3v1().map(generic)];
            loaded(
                ft,
                *f.properties(),
                f.remove_id3v2().map(Native::Id3v2),
                others,
            )
        }
        FileType::Flac => {
            let mut f = FlacFile::read_from(r, o)?;
            let block_pictures = !f.pictures().is_empty();
            let others = vec![f.remove_id3v2().map(Native::Id3v2)];
            let vc = f.remove_vorbis_comments().map(Native::Vorbis);
            Loaded {
                block_pictures,
                ..loaded(ft, *f.properties(), vc, others)
            }
        }
        FileType::Opus => {
            let mut f = OpusFile::read_from(r, o)?;
            let vc = Native::Vorbis(f.remove_vorbis_comments());
            loaded(ft, *f.properties(), Some(vc), Vec::new())
        }
        FileType::Vorbis => {
            let mut f = VorbisFile::read_from(r, o)?;
            let vc = Native::Vorbis(f.remove_vorbis_comments());
            loaded(ft, *f.properties(), Some(vc), Vec::new())
        }
        FileType::Speex => {
            let mut f = SpeexFile::read_from(r, o)?;
            let vc = Native::Vorbis(f.remove_vorbis_comments());
            loaded(ft, *f.properties(), Some(vc), Vec::new())
        }
        FileType::Wav => {
            let mut f = WavFile::read_from(r, o)?;
            let others = vec![f.remove_riff_info().map(generic)];
            loaded(
                ft,
                *f.properties(),
                f.remove_id3v2().map(Native::Id3v2),
                others,
            )
        }
        FileType::Aiff => {
            let mut f = AiffFile::read_from(r, o)?;
            let others = vec![f.remove_text_chunks().map(generic)];
            let props = f.properties().clone();
            loaded(ft, props, f.remove_id3v2().map(Native::Id3v2), others)
        }
        FileType::Mp4 => {
            let mut f = Mp4File::read_from(r, o)?;
            let props = f.properties().clone();
            loaded(ft, props, f.remove_ilst().map(Native::Mp4), Vec::new())
        }
        FileType::Ape => {
            let mut f = ApeFile::read_from(r, o)?;
            let others = vec![
                f.remove_id3v2().map(Native::Id3v2),
                f.remove_id3v1().map(generic),
            ];
            let props = f.properties().clone();
            loaded(ft, props, f.remove_ape().map(Native::Ape), others)
        }
        FileType::WavPack => {
            let mut f = WavPackFile::read_from(r, o)?;
            let others = vec![f.remove_id3v1().map(generic)];
            loaded(ft, *f.properties(), f.remove_ape().map(Native::Ape), others)
        }
        FileType::Mpc => {
            let mut f = MpcFile::read_from(r, o)?;
            let others = vec![
                f.remove_id3v2().map(Native::Id3v2),
                f.remove_id3v1().map(generic),
            ];
            let props = f.properties().clone();
            loaded(ft, props, f.remove_ape().map(Native::Ape), others)
        }
        _ => return Ok(None),
    }))
}

impl Loaded {
    /// Extras of the tag whose fields are shown, completed from the other tags.
    pub(crate) fn extras(&self) -> Extras {
        let (_, source, _) = self.shown();
        let mut x = source.map(Native::extras).unwrap_or_default();
        for tag in self.primary.iter().chain(&self.others) {
            x.fill(tag.extras());
        }
        x
    }

    /// The fields shown for the file and the tag they come from: the primary tag when it
    /// has any, else the first other tag that has some. The flag tells whether that is
    /// the primary tag (or nothing has fields).
    pub(crate) fn shown(&self) -> (FieldMap, Option<&Native>, bool) {
        if let Some(p) = &self.primary {
            let f = p.fields();
            if !f.is_empty() {
                return (f, Some(p), true);
            }
        }
        for o in &self.others {
            let f = o.fields();
            if !f.is_empty() {
                return (f, Some(o), false);
            }
        }
        (FieldMap::new(), self.primary.as_ref(), true)
    }
}

/// One display field found in a native item; `values` may be empty (the item still
/// counts for removal).
struct Hit {
    name: String,
    values: Vec<String>,
    /// Year-style fallback: used only when no other item gives the field.
    weak: bool,
}

/// Stored text → values: NUL separators split, trimmed, empty parts dropped.
fn split_text(s: &str) -> Vec<String> {
    s.split('\0')
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
        .collect()
}

/// Adds the hits of one item, splitting `n/t` number pairs (`0/t` = no number).
fn push_hits(out: &mut Vec<Hit>, name: String, values: Vec<String>, weak: bool) {
    let total = match name.as_str() {
        TRACK => TRACKS,
        DISC => DISCS,
        _ => {
            out.push(Hit { name, values, weak });
            return;
        }
    };
    let mut numbers = Vec::new();
    let mut totals = Vec::new();
    for v in values {
        match v.split_once('/') {
            Some((n, t)) => {
                let (n, t) = (n.trim(), t.trim());
                if !n.is_empty() && n != "0" {
                    numbers.push(n.to_string());
                }
                if !t.is_empty() {
                    totals.push(t.to_string());
                }
            }
            None => numbers.push(v),
        }
    }
    out.push(Hit {
        name,
        values: numbers,
        weak,
    });
    out.push(Hit {
        name: total.to_string(),
        values: totals,
        weak: true,
    });
}

/// Four upper-case letters or digits: an ID3v2 frame ID.
fn is_frame_id(s: &str) -> bool {
    s.len() == 4
        && s.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

/// ID3v2 genre text: NUL-separated values, numeric IDs and v2.3 `(n)` references.
fn genre_values(value: &str) -> Vec<String> {
    fn token(t: &str) -> String {
        let t = t.trim();
        match t {
            "RX" => "Remix".into(),
            "CR" => "Cover".into(),
            _ => t
                .parse::<usize>()
                .ok()
                .filter(|_| t.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|n| GENRES.get(n))
                .map_or_else(|| t.to_string(), |g| (*g).to_string()),
        }
    }
    let mut out: Vec<String> = Vec::new();
    let mut add = |s: String| {
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    };
    for part in value.split('\0') {
        let mut rest = part.trim();
        while !rest.is_empty() {
            if let Some(r) = rest.strip_prefix("((") {
                add(format!("({}", r.trim()));
                break;
            }
            if let Some((t, after)) = rest.strip_prefix('(').and_then(|r| r.split_once(')')) {
                add(token(t));
                rest = after.trim_start();
                continue;
            }
            add(token(rest));
            break;
        }
    }
    out
}

/// Display name of an ID3v2 text (or timestamp) frame.
fn id3_text_name(id: &str) -> Option<String> {
    match id {
        "TRCK" => Some(TRACK.into()),
        "TPOS" => Some(DISC.into()),
        "TYER" => Some(DATE.into()),
        _ => match ItemKey::from_key(TagType::Id3v2, id) {
            ItemKey::Unknown(_) => None,
            key => fields::display_of(&key),
        },
    }
}

/// Display name of a TXXX frame: lofty-known descriptions ("MusicBrainz Album Id") give
/// their key's name, others are field names themselves.
fn id3_txxx_name(desc: &str) -> Option<String> {
    let desc = desc.trim();
    if !is_frame_id(desc) {
        if let Some(n) = fields::display_of(&ItemKey::from_key(TagType::Id3v2, desc)) {
            return Some(n);
        }
    }
    fields::canonical_name(desc)
}

fn id3_hits(frame: &Frame<'_>, out: &mut Vec<Hit>) {
    match frame {
        Frame::Text(f) => {
            let id = frame.id_str();
            if let Some(name) = id3_text_name(id) {
                let values = if id == "TCON" {
                    genre_values(&f.value)
                } else {
                    split_text(&f.value)
                };
                push_hits(out, name, values, id == "TYER");
            }
        }
        Frame::Timestamp(f) => {
            if let Some(name) = id3_text_name(frame.id_str()) {
                push_hits(out, name, vec![f.timestamp.to_string()], false);
            }
        }
        Frame::UserText(f) => {
            if let Some(name) = id3_txxx_name(&f.description) {
                let weak = fields::is_year_alias(&f.description);
                push_hits(out, name, split_text(&f.content), weak);
            }
        }
        Frame::Comment(f) if f.description.is_empty() => {
            push_hits(out, COMMENT.into(), split_text(&f.content), false);
        }
        _ => {}
    }
}

fn vorbis_hits(key: &str, value: &str, out: &mut Vec<Hit>) {
    if let Some(name) = fields::canonical_name(key) {
        push_hits(out, name, split_text(value), fields::is_year_alias(key));
    }
}

/// Display name of an APE item key (standard aliases, then lofty's APE keys).
fn ape_key_name(key: &str) -> Option<String> {
    let name = fields::canonical_name(key)?;
    if !STANDARD.contains(&name.as_str()) {
        if let Some(n) = fields::display_of(&ItemKey::from_key(TagType::Ape, key)) {
            return Some(n);
        }
    }
    Some(name)
}

fn ape_hits(item: &ApeItem, out: &mut Vec<Hit>) {
    if let ItemValue::Text(text) = item.value() {
        if let Some(name) = ape_key_name(item.key()) {
            let weak = fields::is_year_alias(item.key());
            push_hits(out, name, split_text(text), weak);
        }
    }
}

/// Display name of an MP4 atom (`covr` and unknown atoms have none).
fn mp4_name(ident: &AtomIdent<'_>) -> Option<String> {
    match ident {
        AtomIdent::Fourcc(f) => {
            if f == b"covr" {
                return None;
            }
            let key: String = f.iter().map(|&b| char::from(b)).collect();
            match ItemKey::from_key(TagType::Mp4Ilst, &key) {
                ItemKey::Unknown(_) => None,
                k => fields::display_of(&k),
            }
        }
        AtomIdent::Freeform { mean, name } => {
            let custom = || {
                if mean.as_ref() == ITUNES {
                    fields::canonical_name(name)
                } else {
                    None
                }
            };
            match ItemKey::from_key(TagType::Mp4Ilst, &format!("----:{mean}:{name}")) {
                ItemKey::Unknown(_) => custom(),
                k => fields::display_of(&k).or_else(custom),
            }
        }
    }
}

pub(crate) fn data_text(d: &AtomData) -> Option<String> {
    match d {
        AtomData::UTF8(s) | AtomData::UTF16(s) => Some(s.clone()),
        AtomData::SignedInteger(i) => Some(i.to_string()),
        AtomData::UnsignedInteger(u) => Some(u.to_string()),
        AtomData::Bool(b) => Some(if *b { "1" } else { "0" }.into()),
        _ => None,
    }
}

/// Number and total of a `trkn`/`disk` atom (0 = none).
fn mp4_pair(atom: &Atom<'_>) -> (u16, u16) {
    for d in atom.data() {
        if let AtomData::Unknown { data, .. } = d {
            if let [_, _, n0, n1, t0, t1, ..] = data[..] {
                return (u16::from_be_bytes([n0, n1]), u16::from_be_bytes([t0, t1]));
            }
        }
    }
    (0, 0)
}

fn mp4_hits(atom: &Atom<'_>, out: &mut Vec<Hit>) {
    let pair = match atom.ident() {
        AtomIdent::Fourcc(TRKN) => Some((TRACK, TRACKS)),
        AtomIdent::Fourcc(DISK) => Some((DISC, DISCS)),
        _ => None,
    };
    if let Some((number, total)) = pair {
        let (n, t) = mp4_pair(atom);
        let some = |v: u16| {
            (v > 0)
                .then(|| v.to_string())
                .into_iter()
                .collect::<Vec<String>>()
        };
        for (name, v) in [(number, n), (total, t)] {
            out.push(Hit {
                name: name.into(),
                values: some(v),
                weak: false,
            });
        }
        return;
    }
    if let Some(name) = mp4_name(atom.ident()) {
        let values = atom
            .data()
            .filter_map(data_text)
            .flat_map(|s| split_text(&s))
            .collect();
        push_hits(out, name, values, false);
    }
}

fn generic_hits(tag: &Tag, out: &mut Vec<Hit>) {
    for item in tag.items() {
        if let ItemValue::Text(text) = item.value() {
            if let Some(name) = fields::display_of(item.key()) {
                let weak = matches!(item.key(), ItemKey::Year);
                push_hits(out, name, split_text(text), weak);
            }
        }
    }
}

/// Fields of hits: values of one name merged (duplicates dropped); weak hits only fill
/// names nothing else gives; names without values left out.
fn aggregate(hits: Vec<Hit>) -> FieldMap {
    let mut strong = FieldMap::new();
    let mut weak = FieldMap::new();
    for h in hits {
        let map = if h.weak { &mut weak } else { &mut strong };
        let values = map.entry(h.name).or_default();
        for v in h.values {
            if !values.contains(&v) {
                values.push(v);
            }
        }
    }
    strong.retain(|_, v| !v.is_empty());
    for (name, values) in weak {
        if !values.is_empty() {
            strong.entry(name).or_insert(values);
        }
    }
    strong
}

/// ReplayGain, lyrics and art of a tag (for `TrackInfo`).
#[derive(Default)]
pub(crate) struct Extras {
    pub track_gain: Option<String>,
    pub track_peak: Option<String>,
    pub album_gain: Option<String>,
    pub album_peak: Option<String>,
    pub lyrics: bool,
    pub art: bool,
}

impl Extras {
    fn text(&mut self, key: &str, value: &str) {
        let value = value.trim();
        if value.is_empty() {
            return;
        }
        let slot = match key.trim().to_ascii_uppercase().as_str() {
            "REPLAYGAIN_TRACK_GAIN" => &mut self.track_gain,
            "REPLAYGAIN_TRACK_PEAK" => &mut self.track_peak,
            "REPLAYGAIN_ALBUM_GAIN" => &mut self.album_gain,
            "REPLAYGAIN_ALBUM_PEAK" => &mut self.album_peak,
            "LYRICS" | "UNSYNCEDLYRICS" | "UNSYNCED LYRICS" => {
                self.lyrics = true;
                return;
            }
            _ => return,
        };
        if slot.is_none() {
            *slot = Some(value.to_string());
        }
    }

    /// Fills what is still missing from another tag's extras.
    pub(crate) fn fill(&mut self, other: Extras) {
        for (slot, v) in [
            (&mut self.track_gain, other.track_gain),
            (&mut self.track_peak, other.track_peak),
            (&mut self.album_gain, other.album_gain),
            (&mut self.album_peak, other.album_peak),
        ] {
            if slot.is_none() {
                *slot = v;
            }
        }
        self.lyrics |= other.lyrics;
        self.art |= other.art;
    }
}

/// A unit of rewriting: one field, or a number with its total (stored together by
/// ID3v2, APE and MP4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Unit {
    Single(String),
    Pair {
        number: &'static str,
        total: &'static str,
    },
}

impl Unit {
    fn names(&self) -> Vec<&str> {
        match self {
            Unit::Single(n) => vec![n.as_str()],
            Unit::Pair { number, total } => vec![*number, *total],
        }
    }
}

/// Units for changed names: standard ones in STANDARD order, then the others.
pub(crate) fn units(changed: &BTreeSet<String>) -> Vec<Unit> {
    let mut out = Vec::new();
    let mut add = |u: Unit| {
        if !out.contains(&u) {
            out.push(u);
        }
    };
    let ordered = STANDARD
        .iter()
        .copied()
        .filter(|n| changed.contains(*n))
        .chain(
            changed
                .iter()
                .map(String::as_str)
                .filter(|n| !STANDARD.contains(n)),
        );
    for name in ordered {
        add(match name {
            TRACK | TRACKS => Unit::Pair {
                number: TRACK,
                total: TRACKS,
            },
            DISC | DISCS => Unit::Pair {
                number: DISC,
                total: DISCS,
            },
            n => Unit::Single(n.to_string()),
        });
    }
    out
}

fn values<'a>(map: &'a FieldMap, name: &str) -> &'a [String] {
    map.get(name).map_or(&[], Vec::as_slice)
}

/// `n/t` text of a number pair (`0/t` without a number), None when both are empty.
fn pair_text(map: &FieldMap, number: &str, total: &str) -> Option<String> {
    let n = values(map, number).first();
    let t = values(map, total).first();
    match (n, t) {
        (Some(n), Some(t)) => Some(format!("{n}/{t}")),
        (Some(n), None) => Some(n.clone()),
        (None, Some(t)) => Some(format!("0/{t}")),
        (None, None) => None,
    }
}

/// `Cannot write tags: <reason>` (in the interface language).
pub(crate) fn write_err(e: impl std::fmt::Display) -> String {
    format!("{}: {e}", cannot_write())
}

/// The ReplayGain items the scanner writes (README §8.1), in this order.
pub(crate) const RG_KEYS: [&str; 4] = [
    "REPLAYGAIN_TRACK_GAIN",
    "REPLAYGAIN_TRACK_PEAK",
    "REPLAYGAIN_ALBUM_GAIN",
    "REPLAYGAIN_ALBUM_PEAK",
];

impl Native {
    /// Changes ReplayGain items (`(key, Some(text))` sets, `(key, None)` removes; other
    /// keys stay), whatever case the file used: ID3v2 `TXXX`, Vorbis comments, APE
    /// items, MP4 `----:com.apple.iTunes:` atoms.
    pub(crate) fn set_replaygain(
        &mut self,
        changes: &[(&str, Option<String>)],
    ) -> Result<(), String> {
        let hit = |name: &str| changes.iter().any(|(k, _)| name.eq_ignore_ascii_case(k));
        match self {
            Native::Id3v2(t) => {
                t.retain(|f| !matches!(f, Frame::UserText(u) if hit(&u.description)));
                for (k, v) in changes {
                    if let Some(v) = v {
                        id3_txxx(t, k, v.clone());
                    }
                }
            }
            Native::Vorbis(vc) => {
                for (k, v) in changes {
                    vc.remove(k).for_each(drop);
                    if let Some(v) = v {
                        vc.insert((*k).to_string(), v.clone());
                    }
                }
            }
            Native::Ape(ape) => {
                for (k, v) in changes {
                    ape.remove(k);
                    if let Some(v) = v {
                        let item = ApeItem::new((*k).to_string(), ItemValue::Text(v.clone()))
                            .map_err(write_err)?;
                        ape.insert(item);
                    }
                }
            }
            Native::Mp4(ilst) => {
                ilst.retain(
                    |a| !matches!(a.ident(), AtomIdent::Freeform { name, .. } if hit(name)),
                );
                for (k, v) in changes {
                    if let Some(v) = v {
                        let ident = AtomIdent::Freeform {
                            mean: Cow::Borrowed("com.apple.iTunes"),
                            name: Cow::Owned((*k).to_string()),
                        };
                        ilst.insert(Atom::new(ident, AtomData::UTF8(v.clone())));
                    }
                }
            }
            Native::Generic(_) => return Err(t!("tagedit.read_only_format").into()),
        }
        Ok(())
    }

    /// Replaces the front cover pictures with `picture` (FLAC files keep theirs in
    /// PICTURE blocks: see `flac::set_front_cover`). MP4 pictures have no type, so
    /// all of them are replaced.
    pub(crate) fn set_front_cover(&mut self, picture: Picture) -> Result<(), String> {
        match self {
            Native::Id3v2(t) => {
                t.remove_picture_type(PictureType::CoverFront);
                t.insert_picture(picture);
            }
            Native::Vorbis(vc) => {
                vc.remove_picture_type(PictureType::CoverFront);
                let info = PictureInformation::from_picture(&picture).unwrap_or_default();
                vc.insert_picture(picture, Some(info)).map_err(write_err)?;
            }
            Native::Mp4(ilst) => {
                ilst.remove_pictures();
                ilst.insert_picture(picture);
            }
            Native::Ape(ape) => {
                let key = PictureType::CoverFront
                    .as_ape_key()
                    .unwrap_or("Cover Art (Front)");
                let item = ApeItem::new(key.to_string(), ItemValue::Binary(picture.as_ape_bytes()))
                    .map_err(write_err)?;
                ape.insert(item);
            }
            Native::Generic(_) => return Err(t!("tagedit.read_only_format").into()),
        }
        Ok(())
    }

    fn hits(&self) -> Vec<Hit> {
        let mut out = Vec::new();
        match self {
            Native::Id3v2(t) => t.into_iter().for_each(|f| id3_hits(f, &mut out)),
            Native::Vorbis(t) => t.items().for_each(|(k, v)| vorbis_hits(k, v, &mut out)),
            Native::Ape(t) => t.into_iter().for_each(|i| ape_hits(i, &mut out)),
            Native::Mp4(t) => t.into_iter().for_each(|a| mp4_hits(a, &mut out)),
            Native::Generic(t) => generic_hits(t, &mut out),
        }
        out
    }

    /// Display fields of this tag.
    pub(crate) fn fields(&self) -> FieldMap {
        aggregate(self.hits())
    }

    pub(crate) fn extras(&self) -> Extras {
        let mut x = Extras::default();
        match self {
            Native::Id3v2(t) => {
                for f in t {
                    match f {
                        Frame::UserText(u) => x.text(&u.description, &u.content),
                        Frame::UnsynchronizedText(u) => x.lyrics |= !u.content.trim().is_empty(),
                        Frame::Picture(_) => x.art = true,
                        _ => {}
                    }
                }
            }
            Native::Vorbis(t) => {
                t.items().for_each(|(k, v)| x.text(k, v));
                x.art = !t.pictures().is_empty();
            }
            Native::Ape(t) => {
                for item in t {
                    match item.value() {
                        ItemValue::Text(v) => x.text(item.key(), v),
                        ItemValue::Binary(_) => {
                            x.art |= item.key().to_ascii_lowercase().starts_with("cover art")
                        }
                        _ => {}
                    }
                }
            }
            Native::Mp4(t) => {
                for atom in t {
                    let text = atom.data().find_map(data_text).unwrap_or_default();
                    match atom.ident() {
                        AtomIdent::Freeform { name, .. } => x.text(name, &text),
                        AtomIdent::Fourcc(LYR) => x.text("LYRICS", &text),
                        AtomIdent::Fourcc(COVR) => x.art = true,
                        _ => {}
                    }
                }
            }
            Native::Generic(t) => {
                for (key, name) in [
                    (ItemKey::ReplayGainTrackGain, "REPLAYGAIN_TRACK_GAIN"),
                    (ItemKey::ReplayGainTrackPeak, "REPLAYGAIN_TRACK_PEAK"),
                    (ItemKey::ReplayGainAlbumGain, "REPLAYGAIN_ALBUM_GAIN"),
                    (ItemKey::ReplayGainAlbumPeak, "REPLAYGAIN_ALBUM_PEAK"),
                    (ItemKey::Lyrics, "LYRICS"),
                ] {
                    if let Some(v) = t.get_string(&key) {
                        x.text(name, v);
                    }
                }
                x.art = !t.pictures().is_empty();
            }
        }
        x
    }

    /// Rewrites the fields of `units` from `map`: removes every item showing one of
    /// their names, then adds items for the values in `map` (absent = removed).
    pub(crate) fn apply(
        &mut self,
        units: &[Unit],
        map: &FieldMap,
        v23: bool,
    ) -> Result<(), String> {
        let names: BTreeSet<&str> = units.iter().flat_map(Unit::names).collect();
        let shows = |hits: Vec<Hit>| hits.iter().any(|h| names.contains(h.name.as_str()));
        match self {
            Native::Id3v2(t) => {
                let mut lang = None;
                let mut descs: HashMap<String, String> = HashMap::new();
                for f in &*t {
                    match f {
                        Frame::Comment(c) if c.description.is_empty() && lang.is_none() => {
                            lang = Some(c.language);
                        }
                        Frame::UserText(u) => {
                            if let Some(n) = id3_txxx_name(&u.description) {
                                descs.entry(n).or_insert_with(|| u.description.clone());
                            }
                        }
                        _ => {}
                    }
                }
                t.retain(|f| {
                    let mut h = Vec::new();
                    id3_hits(f, &mut h);
                    !shows(h)
                });
                let lang = lang.unwrap_or(*b"eng");
                for u in units {
                    id3_add(t, u, map, v23, lang, &descs)?;
                }
            }
            Native::Vorbis(t) => {
                let items: Vec<(String, String)> = t.take_items().collect();
                for (k, v) in items {
                    let mut h = Vec::new();
                    vorbis_hits(&k, &v, &mut h);
                    if !shows(h) {
                        t.push(k, v);
                    }
                }
                for u in units {
                    for name in u.names() {
                        for v in values(map, name) {
                            t.push(vorbis_key(name), v.clone());
                        }
                    }
                }
            }
            Native::Ape(t) => {
                let mut keys: HashMap<String, String> = HashMap::new();
                let mut gone = Vec::new();
                for item in &*t {
                    let mut h = Vec::new();
                    ape_hits(item, &mut h);
                    if let Some(first) = h.first() {
                        keys.entry(first.name.clone())
                            .or_insert_with(|| item.key().to_string());
                    }
                    if shows(h) {
                        gone.push(item.key().to_string());
                    }
                }
                for k in gone {
                    t.remove(&k);
                }
                for u in units {
                    ape_add(t, u, map, &keys)?;
                }
            }
            Native::Mp4(t) => {
                let mut idents: HashMap<String, AtomIdent<'static>> = HashMap::new();
                for atom in &*t {
                    if let AtomIdent::Freeform { .. } = atom.ident() {
                        if let Some(n) = mp4_name(atom.ident()) {
                            idents
                                .entry(n)
                                .or_insert_with(|| atom.ident().clone().into_owned());
                        }
                    }
                }
                t.retain(|a| {
                    let mut h = Vec::new();
                    mp4_hits(a, &mut h);
                    !shows(h)
                });
                for u in units {
                    mp4_add(t, u, map, &idents)?;
                }
            }
            Native::Generic(_) => return Err(t!("tagedit.read_only_format").into()),
        }
        Ok(())
    }
}

fn vorbis_key(name: &str) -> String {
    match name {
        TITLE => "TITLE",
        ARTIST => "ARTIST",
        ALBUM => "ALBUM",
        DATE => "DATE",
        GENRE => "GENRE",
        TRACK => "TRACKNUMBER",
        TRACKS => "TRACKTOTAL",
        ALBUM_ARTIST => "ALBUMARTIST",
        DISC => "DISCNUMBER",
        DISCS => "DISCTOTAL",
        COMPOSER => "COMPOSER",
        COMMENT => "COMMENT",
        other => other,
    }
    .to_string()
}

/// Where an ID3v2 tag stores a non-standard field.
enum Id3Target {
    Text(String),
    Txxx(String),
}

fn id3_target(name: &str, v23: bool) -> Id3Target {
    if name == "BPM" {
        return Id3Target::Text("TBPM".into());
    }
    if let Some(native) =
        fields::known_key(name).and_then(|k| k.map_key(TagType::Id3v2, false).map(str::to_string))
    {
        if is_frame_id(&native) {
            let usable =
                native.starts_with('T') && !(v23 && V23_DROPPED.contains(&native.as_str()));
            if usable && id3_text_name(&native).as_deref() == Some(name) {
                return Id3Target::Text(native);
            }
        } else if id3_txxx_name(&native).as_deref() == Some(name) {
            return Id3Target::Txxx(native);
        }
    }
    Id3Target::Txxx(name.to_string())
}

/// The value as an ID3v2 timestamp when it survives the frame unchanged (ID3v2.3 keeps
/// only year, day+month and hour+minute).
fn exact_timestamp(v: &str, v23: bool) -> Option<Timestamp> {
    let ts: Timestamp = v.parse().ok()?;
    if ts.to_string() != v {
        return None;
    }
    let fits_v23 = matches!(
        (ts.month, ts.day, ts.hour, ts.minute, ts.second),
        (None, None, None, None, None)
            | (Some(_), Some(_), None, None, None)
            | (Some(_), Some(_), Some(_), Some(_), None)
    );
    (!v23 || fits_v23).then_some(ts)
}

fn frame_id(id: &str) -> Result<FrameId<'static>, String> {
    FrameId::new(id.to_string()).map_err(write_err)
}

fn id3_text(t: &mut Id3v2Tag, id: &str, value: String) -> Result<(), String> {
    let frame = TextInformationFrame::new(frame_id(id)?, TextEncoding::UTF8, value);
    t.insert(Frame::Text(frame));
    Ok(())
}

fn id3_txxx(t: &mut Id3v2Tag, desc: &str, value: String) {
    let frame = ExtendedTextFrame::new(TextEncoding::UTF8, desc.to_string(), value);
    t.insert(Frame::UserText(frame));
}

fn id3_add(
    t: &mut Id3v2Tag,
    unit: &Unit,
    map: &FieldMap,
    v23: bool,
    lang: [u8; 3],
    descs: &HashMap<String, String>,
) -> Result<(), String> {
    let name = match unit {
        Unit::Pair { number, total } => {
            let id = if *number == TRACK { "TRCK" } else { "TPOS" };
            if let Some(text) = pair_text(map, number, total) {
                id3_text(t, id, text)?;
            }
            return Ok(());
        }
        Unit::Single(n) => n.as_str(),
    };
    let vals = values(map, name);
    if vals.is_empty() {
        return Ok(());
    }
    let joined = vals.join("\0");
    match name {
        TITLE => id3_text(t, "TIT2", joined)?,
        ARTIST => id3_text(t, "TPE1", joined)?,
        ALBUM => id3_text(t, "TALB", joined)?,
        ALBUM_ARTIST => id3_text(t, "TPE2", joined)?,
        GENRE => id3_text(t, "TCON", joined)?,
        COMPOSER => id3_text(t, "TCOM", joined)?,
        COMMENT => {
            let frame =
                CommentFrame::new(TextEncoding::UTF8, lang, String::new(), fields::join(vals));
            t.insert(Frame::Comment(frame));
        }
        DATE => {
            let exact = match vals {
                [v] => exact_timestamp(v, v23),
                _ => None,
            };
            match exact {
                Some(ts) => {
                    let id = FrameId::Valid(Cow::Borrowed("TDRC"));
                    t.insert(Frame::Timestamp(TimestampFrame::new(
                        id,
                        TextEncoding::UTF8,
                        ts,
                    )));
                }
                None => id3_txxx(t, "DATE", joined),
            }
        }
        _ => match id3_target(name, v23) {
            Id3Target::Text(id) => id3_text(t, &id, joined)?,
            Id3Target::Txxx(desc) => {
                let desc = descs.get(name).map_or(desc.as_str(), String::as_str);
                id3_txxx(t, desc, joined);
            }
        },
    }
    Ok(())
}

fn ape_add(
    t: &mut ApeTag,
    unit: &Unit,
    map: &FieldMap,
    keys: &HashMap<String, String>,
) -> Result<(), String> {
    let (key, value) = match unit {
        Unit::Pair { number, total } => {
            let key = if *number == TRACK { "Track" } else { "Disc" };
            match pair_text(map, number, total) {
                Some(text) => (key.to_string(), text),
                None => return Ok(()),
            }
        }
        Unit::Single(name) => {
            let vals = values(map, name);
            if vals.is_empty() {
                return Ok(());
            }
            (ape_target(name, keys), vals.join("\0"))
        }
    };
    let item = ApeItem::new(key, ItemValue::Text(value)).map_err(write_err)?;
    t.insert(item);
    Ok(())
}

fn ape_target(name: &str, keys: &HashMap<String, String>) -> String {
    let standard = match name {
        TITLE => "Title",
        ARTIST => "Artist",
        ALBUM => "Album",
        DATE => "Year",
        GENRE => "Genre",
        ALBUM_ARTIST => "Album Artist",
        COMPOSER => "Composer",
        COMMENT => "Comment",
        _ => "",
    };
    if !standard.is_empty() {
        return standard.to_string();
    }
    if let Some(native) =
        fields::known_key(name).and_then(|k| k.map_key(TagType::Ape, false).map(str::to_string))
    {
        if ape_key_name(&native).as_deref() == Some(name) {
            return native;
        }
    }
    keys.get(name).cloned().unwrap_or_else(|| name.to_string())
}

/// An atom identifier from lofty's MP4 key text (`©nam`, `----:mean:name`).
fn mp4_ident(native: &str) -> Option<AtomIdent<'static>> {
    if let Some(rest) = native.strip_prefix("----:") {
        let (mean, name) = rest.split_once(':')?;
        return Some(AtomIdent::Freeform {
            mean: Cow::Owned(mean.to_string()),
            name: Cow::Owned(name.to_string()),
        });
    }
    let bytes: Vec<u8> = native
        .chars()
        .map(|c| u8::try_from(u32::from(c)).ok())
        .collect::<Option<_>>()?;
    Some(AtomIdent::Fourcc(bytes.try_into().ok()?))
}

fn mp4_target(name: &str, idents: &HashMap<String, AtomIdent<'static>>) -> AtomIdent<'static> {
    let fourcc = |f: &[u8; 4]| AtomIdent::Fourcc(*f);
    match name {
        TITLE => return fourcc(b"\xa9nam"),
        ARTIST => return fourcc(b"\xa9ART"),
        ALBUM => return fourcc(b"\xa9alb"),
        DATE => return fourcc(b"\xa9day"),
        GENRE => return fourcc(b"\xa9gen"),
        ALBUM_ARTIST => return fourcc(b"aART"),
        COMPOSER => return fourcc(b"\xa9wrt"),
        COMMENT => return fourcc(b"\xa9cmt"),
        _ => {}
    }
    if let Some(ident) =
        fields::known_key(name).and_then(|k| k.map_key(TagType::Mp4Ilst, false).and_then(mp4_ident))
    {
        if mp4_name(&ident).as_deref() == Some(name) {
            return ident;
        }
    }
    idents
        .get(name)
        .cloned()
        .unwrap_or_else(|| AtomIdent::Freeform {
            mean: Cow::Borrowed(ITUNES),
            name: Cow::Owned(name.to_string()),
        })
}

fn mp4_number(map: &FieldMap, name: &str) -> Result<u16, String> {
    match values(map, name).first() {
        Some(v) => v
            .parse::<u16>()
            .map_err(|_| write_err(t!("tagedit.too_large", name = name))),
        None => Ok(0),
    }
}

fn mp4_add(
    t: &mut Ilst,
    unit: &Unit,
    map: &FieldMap,
    idents: &HashMap<String, AtomIdent<'static>>,
) -> Result<(), String> {
    let name = match unit {
        Unit::Pair { number, total } => {
            let (n, tt) = (mp4_number(map, number)?, mp4_number(map, total)?);
            if n == 0 && tt == 0 {
                return Ok(());
            }
            let (ident, len) = if *number == TRACK {
                (*b"trkn", 8)
            } else {
                (*b"disk", 6)
            };
            let [n0, n1] = n.to_be_bytes();
            let [t0, t1] = tt.to_be_bytes();
            let mut data = vec![0, 0, n0, n1, t0, t1];
            data.resize(len, 0);
            t.insert(Atom::new(
                AtomIdent::Fourcc(ident),
                AtomData::Unknown { code: 0, data },
            ));
            return Ok(());
        }
        Unit::Single(n) => n.as_str(),
    };
    let vals = values(map, name);
    if vals.is_empty() {
        return Ok(());
    }
    if let ("BPM", [v]) = (name, vals) {
        if let Ok(bpm) = v.parse::<u16>() {
            let atom = Atom::new(
                AtomIdent::Fourcc(*b"tmpo"),
                AtomData::SignedInteger(bpm.into()),
            );
            t.insert(atom);
            return Ok(());
        }
    }
    let ident = mp4_target(name, idents);
    let flag = matches!(&ident, AtomIdent::Fourcc(f) if f == b"cpil" || f == b"pcst");
    let data = vals
        .iter()
        .map(|v| {
            if !flag {
                return Ok(AtomData::UTF8(v.clone()));
            }
            match v.to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" => Ok(AtomData::Bool(true)),
                "0" | "false" | "no" => Ok(AtomData::Bool(false)),
                _ => Err(write_err(t!("tagedit.must_be_flag", name = name))),
            }
        })
        .collect::<Result<Vec<_>, String>>()?;
    if let Some(atom) = Atom::from_collection(ident, data) {
        t.insert(atom);
    }
    Ok(())
}

/// Saves the primary tag of a file (FLAC through our own block writer).
pub(crate) fn save(path: &Path, ft: FileType, tag: &Native, v23: bool) -> Result<(), String> {
    let context = cannot_write();
    let result = match tag {
        Native::Vorbis(vc) if ft == FileType::Flac => {
            return super::flac::write_comments(path, vc).map_err(|e| io_message(&e, context));
        }
        Native::Id3v2(t) => {
            let mut t = t.clone();
            protect_pictures(&mut t);
            t.save_to_path(path, WriteOptions::new().use_id3v23(v23))
        }
        Native::Vorbis(t) => t.save_to_path(path, WriteOptions::new()),
        Native::Ape(t) => t.save_to_path(path, WriteOptions::new()),
        Native::Mp4(t) => {
            let before = super::mp4::layout(path).map_err(|e| io_message(&e, context))?;
            let saved = t.save_to_path(path, WriteOptions::new());
            if let (Ok(()), Some(before)) = (&saved, before) {
                super::mp4::fix_offsets(path, &before).map_err(|e| io_message(&e, context))?;
            }
            saved
        }
        Native::Generic(_) => return Err(t!("tagedit.read_only_format").into()),
    };
    result.map_err(|e| lofty_message(&e, context))
}

/// lofty 0.21 writes the empty description of an `APIC` frame as one 0 byte whatever
/// the text encoding, which corrupts UTF-16 frames (and, in ID3v2.3, UTF-8 ones, which
/// it turns into UTF-16): the picture can no longer be read. An empty description
/// needs no encoding, so such frames are switched to Latin-1 before saving.
pub(crate) fn protect_pictures(id3: &mut Id3v2Tag) {
    let Ok(apic) = frame_id("APIC") else {
        return;
    };
    let pictures: Vec<Frame<'static>> = id3.remove(&apic).collect();
    for mut frame in pictures {
        if let Frame::Picture(p) = &mut frame {
            if p.picture.description().is_none_or(str::is_empty) {
                p.encoding = TextEncoding::Latin1;
            }
        }
        id3.insert(frame);
    }
}

/// Field list of a file for the Properties window.
pub(crate) fn read_fields(path: &Path) -> Result<fields::Fields, String> {
    if super::dsd::is_dsd(path) {
        let d = super::dsd::read(path).map_err(|e| io_message(&e, cannot_read()))?;
        let map = d.tag.map(|t| Native::Id3v2(t).fields()).unwrap_or_default();
        return Ok(fields::to_fields(&map, false));
    }
    // A read-only file takes no tags either (Faz 47: the Properties window
    // edits it into the library).
    let read_only = std::fs::metadata(path).is_ok_and(|m| m.permissions().readonly());
    match load(path, false) {
        Ok(l) => Ok(fields::to_fields(
            &l.shown().0,
            writable(l.file_type) && !read_only,
        )),
        Err(LoadError::Unknown) => Ok(fields::to_fields(&FieldMap::new(), false)),
        Err(e) => Err(e.message(cannot_read())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn id3_genres_translate() {
        assert_eq!(genre_values("17"), vec!["Rock"]);
        assert_eq!(genre_values("(17)(9)Metal"), vec!["Rock", "Metal"]);
        assert_eq!(genre_values("Rock\0Pop"), vec!["Rock", "Pop"]);
        assert_eq!(genre_values("(RX)((Live)"), vec!["Remix", "(Live)"]);
        assert_eq!(genre_values("Türkçe Pop"), vec!["Türkçe Pop"]);
    }

    #[test]
    fn number_pairs_split() {
        let mut out = Vec::new();
        push_hits(&mut out, TRACK.into(), vec!["3/12".into()], false);
        let map = aggregate(out);
        assert_eq!(map.get(TRACK), Some(&vec!["3".to_string()]));
        assert_eq!(map.get(TRACKS), Some(&vec!["12".to_string()]));
        let mut out = Vec::new();
        push_hits(&mut out, DISC.into(), vec!["0/2".into()], false);
        push_hits(&mut out, DISCS.into(), vec!["3".into()], false);
        let map = aggregate(out);
        assert_eq!(map.get(DISC), None);
        assert_eq!(map.get(DISCS), Some(&vec!["3".to_string()]));
    }

    #[test]
    fn known_fields_round_trip_their_targets() {
        for name in [
            "LABEL",
            "ISRC",
            "MOOD",
            "BPM",
            "COMPILATION",
            "ORIGINALALBUM",
        ] {
            match id3_target(name, false) {
                Id3Target::Text(id) => assert_eq!(id3_text_name(&id).as_deref(), Some(name)),
                Id3Target::Txxx(d) => assert_eq!(id3_txxx_name(&d).as_deref(), Some(name)),
            }
            match id3_target(name, true) {
                Id3Target::Text(id) => {
                    assert!(!V23_DROPPED.contains(&id.as_str()), "{name}: {id}");
                    assert_eq!(id3_text_name(&id).as_deref(), Some(name));
                }
                Id3Target::Txxx(d) => assert_eq!(id3_txxx_name(&d).as_deref(), Some(name)),
            }
            let ident = mp4_target(name, &HashMap::new());
            assert_eq!(mp4_name(&ident).as_deref(), Some(name), "{ident:?}");
            let key = ape_target(name, &HashMap::new());
            assert_eq!(ape_key_name(&key).as_deref(), Some(name), "{key}");
        }
        assert!(matches!(id3_target("MOOD", false), Id3Target::Text(id) if id == "TMOO"));
        assert!(matches!(id3_target("MOOD", true), Id3Target::Txxx(d) if d == "MOOD"));
        assert!(matches!(id3_target("PUBLISHER", false), Id3Target::Txxx(d) if d == "PUBLISHER"));
    }

    #[test]
    fn timestamps_are_used_only_when_exact() {
        assert!(exact_timestamp("2019-05-01", false).is_some());
        assert!(exact_timestamp("2019-05-01", true).is_some());
        assert!(exact_timestamp("2019-05", false).is_some());
        assert!(exact_timestamp("2019-05", true).is_none());
        assert!(exact_timestamp("2019", true).is_some());
        assert!(exact_timestamp("May 2019", false).is_none());
        assert!(exact_timestamp("2019-5-1", false).is_none());
    }
}

//! Tag writing (README §11, Properties §7.7): field edits applied to the file's primary
//! tag; everything else (other fields, pictures, lyrics, ReplayGain, other tag types)
//! stays. An existing ID3v1 tag is updated to match. Ratings and play counts
//! ([`Edit::Stats`]) follow the conventions of [`super::stats`].

use super::fields::{self, FieldMap, ALBUM, ARTIST, COMMENT, DATE, GENRE, TITLE, TRACK};
use super::native::{self, LoadError, Native};
use crate::t;
use lofty::file::FileType;
use lofty::id3::v1::GENRES;
use lofty::id3::v2::Id3v2Version;
use lofty::picture::{MimeType, Picture, PictureInformation, PictureType};
use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edit {
    Set {
        name: String,
        values: Vec<String>,
    },
    Remove {
        name: String,
    },
    /// Embeds a picture (JPEG, PNG, GIF, BMP or WebP bytes) as the front cover,
    /// replacing the file's front covers (§12 "Embed into selected files").
    Cover {
        data: Vec<u8>,
    },
    /// Replaces the embedded lyrics (§13.4 "Embed in tags") with `text`: LRC text
    /// is stored as synced lyrics (plus an ID3v2 `SYLT` frame), anything else as
    /// plain text; an empty text removes them.
    Lyrics {
        text: String,
    },
    /// ReplayGain values from the scanner (§8.1): (gain, peak) as stored text
    /// (`-6.53 dB`, `0.988123`); `None` leaves that pair as it is.
    ReplayGain {
        track: Option<(String, String)>,
        album: Option<(String, String)>,
    },
    /// Removes the four ReplayGain items.
    RemoveReplayGain,
    /// Rating (1–5 stars, more is taken as 5) and play count, written in the
    /// conventions of [`super::stats`]: `None` leaves a value as it is, `Some(0)`
    /// removes it. Of several such edits, a later value replaces an earlier one.
    Stats {
        rating: Option<u8>,
        play_count: Option<u32>,
    },
}

/// The ReplayGain item changes of `edits` (the last ReplayGain edit wins).
fn replaygain_changes(edits: &[Edit]) -> Option<Vec<(&'static str, Option<String>)>> {
    let keys = native::RG_KEYS;
    edits.iter().rev().find_map(|e| match e {
        Edit::ReplayGain { track, album } => {
            let mut out = Vec::new();
            for ((gain_key, peak_key), pair) in
                [((keys[0], keys[1]), track), ((keys[2], keys[3]), album)]
            {
                if let Some((gain, peak)) = pair {
                    out.push((gain_key, Some(gain.clone())));
                    out.push((peak_key, Some(peak.clone())));
                }
            }
            Some(out)
        }
        Edit::RemoveReplayGain => Some(keys.iter().map(|k| (*k, None)).collect()),
        _ => None,
    })
}

/// The rating and play count of the `Stats` edits: a later value replaces an earlier
/// one, a later `None` keeps it.
fn stats_changes(edits: &[Edit]) -> Option<(Option<u8>, Option<u32>)> {
    edits.iter().fold(None, |acc, e| match e {
        Edit::Stats { rating, play_count } => {
            let (r, p) = acc.unwrap_or((None, None));
            Some((rating.or(r), play_count.or(p)))
        }
        _ => acc,
    })
}

/// The front cover picture for `data` (error when it is not an image).
fn front_cover(data: &[u8]) -> Result<Picture, String> {
    let mime = match crate::art::musicbrainz::sniff_image(data) {
        Some("image/jpeg") => MimeType::Jpeg,
        Some("image/png") => MimeType::Png,
        Some("image/gif") => MimeType::Gif,
        Some("image/bmp") => MimeType::Bmp,
        Some(other) => MimeType::Unknown(other.to_string()),
        None => return Err(native::write_err(t!("tagedit.not_a_picture"))),
    };
    Ok(Picture::new_unchecked(
        PictureType::CoverFront,
        Some(mime),
        None,
        data.to_vec(),
    ))
}

/// Whether tags of this file can be written (lofty can write its format).
pub fn is_writable(path: &Path) -> bool {
    !super::dsd::is_dsd(path) && native::file_type(path).is_ok_and(native::writable)
}

/// Whether no tag can be written to `path` at all (Faz 47: the library keeps
/// such edits as external tags): a file in a format without a tag writer, a
/// read-only file, or one in a place that refuses writing (access denied,
/// write-protected or read-only media). A missing file, or one another
/// program holds open, is not such a file: a later write may work.
pub fn cannot_be_tagged(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    if meta.permissions().readonly() || !is_writable(path) {
        return true;
    }
    match OpenOptions::new().write(true).open(path) {
        Ok(_) => false,
        Err(e) => refuses_writing(&e),
    }
}

/// An error of opening a file for writing that a retry will not mend.
fn refuses_writing(e: &io::Error) -> bool {
    /// `ERROR_WRITE_PROTECT`: the medium is write-protected.
    const WRITE_PROTECT: i32 = 19;
    matches!(
        e.kind(),
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
    ) || e.raw_os_error() == Some(WRITE_PROTECT)
}

/// Values as stored: NUL removed, trimmed, empty and repeated values dropped.
fn clean(values: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in values {
        let v = v.replace('\0', "").trim().to_string();
        if !v.is_empty() && !out.contains(&v) {
            out.push(v);
        }
    }
    out
}

fn apply_edit(map: &mut FieldMap, edit: &Edit) -> Result<(), String> {
    let (raw, values) = match edit {
        Edit::Set { name, values } => (name, clean(values)),
        Edit::Remove { name } => (name, Vec::new()),
        Edit::Cover { .. }
        | Edit::Lyrics { .. }
        | Edit::ReplayGain { .. }
        | Edit::RemoveReplayGain
        | Edit::Stats { .. } => return Ok(()),
    };
    let Some(name) = fields::canonical_name(raw) else {
        return Err(native::write_err(t!("tagedit.invalid_name", name = raw)));
    };
    if values.is_empty() {
        map.remove(&name);
        return Ok(());
    }
    let digits = |v: &String| (1..=9).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_digit());
    if fields::is_number(&name) && !matches!(values.as_slice(), [v] if digits(v)) {
        return Err(t!("tagedit.must_be_number", name = name));
    }
    map.insert(name, values);
    Ok(())
}

/// Applies the edits (in order) to the file's tags. Empty `values` in Set = remove.
pub fn write(path: &Path, edits: &[Edit]) -> Result<(), String> {
    if super::dsd::is_dsd(path) {
        return match std::fs::metadata(path) {
            Ok(_) => Err(t!("tagedit.read_only_format").into()),
            Err(e) => Err(native::io_message(&e, native::cannot_write())),
        };
    }
    let loaded = match native::load(path, true) {
        Ok(l) => l,
        Err(LoadError::Unknown) => return Err(t!("tagedit.read_only_format").into()),
        Err(e) => return Err(e.message(native::cannot_write())),
    };
    if !native::writable(loaded.file_type) {
        return Err(t!("tagedit.read_only_format").into());
    }
    let (shown, _, from_primary) = loaded.shown();
    let mut target = shown.clone();
    for e in edits {
        apply_edit(&mut target, e)?;
    }
    let cover = edits
        .iter()
        .rev()
        .find_map(|e| match e {
            Edit::Cover { data } => Some(front_cover(data)),
            _ => None,
        })
        .transpose()?;
    let lyrics = edits.iter().rev().find_map(|e| match e {
        Edit::Lyrics { text } => Some(text.as_str()),
        _ => None,
    });
    let rg = replaygain_changes(edits).filter(|c| !c.is_empty());
    let stats = stats_changes(edits);
    // Fields shown from another tag (or none) are copied into the primary tag whole.
    let seed = loaded.primary.is_none() || !from_primary;
    let changed: BTreeSet<String> = shown
        .keys()
        .chain(target.keys())
        .filter(|n| seed || shown.get(*n) != target.get(*n))
        .cloned()
        .collect();
    let ft = loaded.file_type;
    let v23 = matches!(&loaded.primary, Some(Native::Id3v2(t)) if t.original_version() == Id3v2Version::V3);
    let mut tag = loaded.primary.unwrap_or_else(|| native::new_primary(ft));
    if !changed.is_empty() {
        tag.apply(&native::units(&changed), &target, v23)?;
    }
    if let Some(changes) = &rg {
        tag.set_replaygain(changes)?;
    }
    // Last, so that they win over a field edit of the same item (`RATING` is a field).
    let stats_changed = match stats {
        Some((rating, play_count)) => super::stats::apply(&mut tag, rating, play_count)?,
        None => false,
    };
    let tag_changed = !changed.is_empty() || rg.is_some() || stats_changed;
    if !tag_changed && cover.is_none() {
        return match lyrics {
            Some(text) => write_lyrics(path, text),
            None => Ok(()),
        };
    }
    match cover {
        // FLAC pictures are metadata blocks of their own, outside the comments.
        Some(picture) if ft == FileType::Flac => {
            if tag_changed {
                native::save(path, ft, &tag, v23)?;
            }
            let info = PictureInformation::from_picture(&picture).unwrap_or_default();
            super::flac::set_front_cover(path, picture.as_flac_bytes(info, false))
                .map_err(|e| native::io_message(&e, native::cannot_write()))?;
        }
        Some(picture) => {
            tag.set_front_cover(picture)?;
            native::save(path, ft, &tag, v23)?;
        }
        None => native::save(path, ft, &tag, v23)?,
    }
    if !changed.is_empty()
        && matches!(
            ft,
            FileType::Mpeg | FileType::Aac | FileType::Ape | FileType::WavPack | FileType::Mpc
        )
    {
        sync_id3v1(path, &target).map_err(|e| native::io_message(&e, native::cannot_write()))?;
    }
    match lyrics {
        Some(text) => write_lyrics(path, text),
        None => Ok(()),
    }
}

/// Embedded lyrics through [`crate::lyrics::embedded::write`]; its short
/// reasons become the sentence-case ones the rest of the writer reports (the
/// capital with the interface language's rules, §18).
fn write_lyrics(path: &Path, text: &str) -> Result<(), String> {
    let lyrics = crate::lyrics::lrc::parse(text);
    crate::lyrics::embedded::write(path, &lyrics, lyrics.synced, text).map_err(|e| {
        let mut c = e.chars();
        match c.next() {
            Some(first) => crate::i18n::to_upper(first.encode_utf8(&mut [0; 4])) + c.as_str(),
            None => e,
        }
    })
}

/// Latin-1 byte for ID3v1 (Turkish letters without a Latin-1 form lose their marks).
fn latin1(c: char) -> u8 {
    match c {
        'İ' => b'I',
        'ı' => b'i',
        'Ş' => b'S',
        'ş' => b's',
        'Ğ' => b'G',
        'ğ' => b'g',
        '‘' | '’' => b'\'',
        '“' | '”' => b'"',
        '–' | '—' => b'-',
        c if c.is_control() => b' ',
        c => u8::try_from(u32::from(c)).unwrap_or(b'?'),
    }
}

/// Text into a fixed ID3v1 field (Latin-1, truncated, NUL padded).
fn put(field: &mut [u8], text: &str) {
    for (dst, c) in field.iter_mut().zip(text.chars()) {
        *dst = latin1(c);
    }
}

fn id3v1_bytes(f: &FieldMap) -> [u8; 128] {
    let text = |name: &str| f.get(name).map(|v| fields::join(v)).unwrap_or_default();
    let first = |name: &str| {
        f.get(name)
            .and_then(|v| v.first())
            .cloned()
            .unwrap_or_default()
    };
    let mut b = [0u8; 128];
    b[..3].copy_from_slice(b"TAG");
    put(&mut b[3..33], &text(TITLE));
    put(&mut b[33..63], &text(ARTIST));
    put(&mut b[63..93], &text(ALBUM));
    let date = first(DATE);
    if date.len() >= 4 && date.bytes().take(4).all(|c| c.is_ascii_digit()) {
        put(&mut b[93..97], &date[..4]);
    }
    let comment = text(COMMENT);
    match first(TRACK).parse::<u8>() {
        Ok(n) if n > 0 => {
            put(&mut b[97..125], &comment);
            b[126] = n;
        }
        _ => put(&mut b[97..127], &comment),
    }
    let genre = first(GENRE);
    b[127] = GENRES
        .iter()
        .position(|g| g.eq_ignore_ascii_case(&genre))
        .and_then(|i| u8::try_from(i).ok())
        .unwrap_or(255);
    b
}

/// Rewrites a trailing ID3v1 tag (never adds one) to match `f`.
fn sync_id3v1(path: &Path, f: &FieldMap) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let len = file.seek(SeekFrom::End(0))?;
    if len < 128 {
        return Ok(());
    }
    let mut old = [0u8; 128];
    file.seek(SeekFrom::Start(len - 128))?;
    file.read_exact(&mut old)?;
    if &old[..3] != b"TAG" {
        return Ok(());
    }
    let new = id3v1_bytes(f);
    if new != old {
        file.seek(SeekFrom::Start(len - 128))?;
        file.write_all(&new)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, &[&str])]) -> FieldMap {
        pairs
            .iter()
            .map(|(n, v)| (n.to_string(), v.iter().map(|s| s.to_string()).collect()))
            .collect()
    }

    #[test]
    fn edits_validate_and_apply() {
        let mut m = map(&[("Title", &["Old"]), ("MOOD", &["x"])]);
        let set = |name: &str, values: &[&str]| Edit::Set {
            name: name.into(),
            values: values.iter().map(|s| s.to_string()).collect(),
        };
        apply_edit(&mut m, &set("title", &[" New ", ""])).expect("set");
        apply_edit(&mut m, &set("artist", &["A", "B", "A"])).expect("set");
        apply_edit(
            &mut m,
            &Edit::Remove {
                name: "mood".into(),
            },
        )
        .expect("remove");
        apply_edit(
            &mut m,
            &Edit::Remove {
                name: "LABEL".into(),
            },
        )
        .expect("remove missing");
        apply_edit(&mut m, &set("TRACKNUMBER", &["7"])).expect("number");
        assert_eq!(
            m,
            map(&[
                ("Title", &["New"]),
                ("Artist", &["A", "B"]),
                ("Track number", &["7"])
            ])
        );
        assert_eq!(
            apply_edit(&mut m, &set("Track number", &["7a"])),
            Err("Track number must be a number".into())
        );
        assert_eq!(
            apply_edit(&mut m, &set("Total discs", &["1", "2"])),
            Err("Total discs must be a number".into())
        );
        assert!(apply_edit(&mut m, &set("A=B", &["x"])).is_err());
        apply_edit(&mut m, &set("Title", &[])).expect("empty set removes");
        assert!(!m.contains_key("Title"));
    }

    #[test]
    fn id3v1_layout() {
        let f = map(&[
            ("Title", &["Şarkı İçin"]),
            ("Artist", &["A", "B"]),
            ("Date", &["2019-05-01"]),
            ("Track number", &["7"]),
            ("Genre", &["rock"]),
        ]);
        let b = id3v1_bytes(&f);
        assert_eq!(&b[..3], b"TAG");
        assert_eq!(&b[3..13], b"Sark\x69 \x49\xe7in");
        assert_eq!(&b[33..37], b"A; B");
        assert_eq!(&b[93..97], b"2019");
        assert_eq!((b[125], b[126], b[127]), (0, 7, 17));
        let b = id3v1_bytes(&FieldMap::new());
        assert_eq!((b[126], b[127]), (0, 255));
    }
}

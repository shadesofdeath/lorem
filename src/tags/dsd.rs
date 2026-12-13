//! DSD files (README §9: "DSF içindeki ID3v2 okunur"): stream properties from the DSF /
//! DSDIFF header and the ID3v2 tag the DSF metadata pointer (or a DFF `ID3 ` chunk)
//! points to; DSDIFF's own `DIIN` chunk (`DIAR` artist, `DITI` title) fills what the
//! ID3v2 tag does not have. Read-only: lofty does not know these containers.

use crate::audio::decoder::dsd::{
    parse_dff, parse_dsf, read_dsf_id3, DsdContainer, DsdError, DsdInfo,
};
use lofty::config::ParseOptions;
use lofty::id3::v2::Id3v2Tag;
use lofty::iff::aiff::AiffFile;
use lofty::prelude::*;
use std::fs::File;
use std::io::{self, BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::Path;

/// `.dsf` / `.dff` by extension.
pub(crate) fn is_dsd(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("dsf") || e.eq_ignore_ascii_case("dff"))
}

pub(crate) struct Dsd {
    pub info: DsdInfo,
    pub tag: Option<Id3v2Tag>,
}

fn io_error(e: DsdError) -> io::Error {
    match e {
        DsdError::Io(e) => e,
        other => io::Error::new(io::ErrorKind::InvalidData, other.to_string()),
    }
}

/// Parses an ID3v2 tag from its raw bytes. lofty reads ID3v2 only inside a container,
/// so the tag is wrapped in a minimal in-memory AIFF (`FORM`/`AIFF` with an `ID3 `
/// chunk) and read with properties off.
pub(crate) fn parse_id3v2(bytes: &[u8]) -> Option<Id3v2Tag> {
    let len = u32::try_from(bytes.len()).ok()?;
    let pad = bytes.len() % 2;
    let form_len = u32::try_from(4 + 8 + bytes.len() + pad).ok()?;
    let mut aiff = Vec::with_capacity(bytes.len() + 21);
    aiff.extend_from_slice(b"FORM");
    aiff.extend_from_slice(&form_len.to_be_bytes());
    aiff.extend_from_slice(b"AIFFID3 ");
    aiff.extend_from_slice(&len.to_be_bytes());
    aiff.extend_from_slice(bytes);
    aiff.resize(aiff.len() + pad, 0);
    let options = ParseOptions::new().read_properties(false);
    let mut file = AiffFile::read_from(&mut Cursor::new(aiff), options).ok()?;
    file.remove_id3v2()
}

/// Longest `DIAR` / `DITI` text read.
const MAX_DIIN_TEXT: u64 = 64 * 1024;

/// Text of a DSDIFF information chunk: UTF-8 when valid, else Latin-1; trailing NULs
/// and spaces removed.
fn diin_text(bytes: &[u8]) -> Option<String> {
    let text = match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => bytes.iter().map(|&b| char::from(b)).collect(),
    };
    let text = text.trim_end_matches(['\0', ' ']).trim_start();
    (!text.is_empty()).then(|| text.to_string())
}

/// (artist, title) from the `DIAR` / `DITI` chunks of a DSDIFF `DIIN` chunk.
fn read_diin<R: Read + Seek>(r: &mut R) -> io::Result<(Option<String>, Option<String>)> {
    let file_len = r.seek(SeekFrom::End(0))?;
    r.rewind()?;
    let mut head = [0u8; 16];
    r.read_exact(&mut head)?;
    if &head[..4] != b"FRM8" || &head[12..] != b"DSD " {
        return Ok((None, None));
    }
    let mut size = [0u8; 8];
    size.copy_from_slice(&head[4..12]);
    let end = 12u64.saturating_add(u64::from_be_bytes(size)).min(file_len);
    // (start, end) of the DIIN body.
    let mut diin = None;
    let mut pos = 16u64;
    while pos.saturating_add(12) <= end {
        let (id, len) = chunk_header(r, pos)?;
        if &id == b"DIIN" {
            diin = Some((pos + 12, (pos + 12).saturating_add(len).min(end)));
            break;
        }
        pos = (pos + 12).saturating_add(len).saturating_add(len & 1);
    }
    let Some((mut pos, end)) = diin else {
        return Ok((None, None));
    };
    let (mut artist, mut title) = (None, None);
    while pos.saturating_add(12) <= end {
        let (id, len) = chunk_header(r, pos)?;
        if (&id == b"DIAR" || &id == b"DITI") && len >= 4 {
            let mut count = [0u8; 4];
            r.read_exact(&mut count)?;
            let n = u64::from(u32::from_be_bytes(count))
                .min(len - 4)
                .min(end.saturating_sub(pos + 16))
                .min(MAX_DIIN_TEXT);
            let mut text = vec![0u8; usize::try_from(n).unwrap_or(0)];
            r.read_exact(&mut text)?;
            let slot = if &id == b"DIAR" {
                &mut artist
            } else {
                &mut title
            };
            *slot = diin_text(&text);
        }
        pos = (pos + 12).saturating_add(len).saturating_add(len & 1);
    }
    Ok((artist, title))
}

/// Id and size of the IFF chunk at `pos` (DSDIFF: 4-byte id, 64-bit big-endian size).
fn chunk_header<R: Read + Seek>(r: &mut R, pos: u64) -> io::Result<([u8; 4], u64)> {
    r.seek(SeekFrom::Start(pos))?;
    let mut head = [0u8; 12];
    r.read_exact(&mut head)?;
    let mut id = [0u8; 4];
    id.copy_from_slice(&head[..4]);
    let mut size = [0u8; 8];
    size.copy_from_slice(&head[4..]);
    Ok((id, u64::from_be_bytes(size)))
}

/// Reads a DSF or DSDIFF file's header and tag.
pub(crate) fn read(path: &Path) -> io::Result<Dsd> {
    let mut r = BufReader::new(File::open(path)?);
    let mut magic = [0u8; 4];
    r.read_exact(&mut magic)?;
    r.rewind()?;
    let info = match &magic {
        b"FRM8" => parse_dff(&mut r),
        _ => parse_dsf(&mut r),
    }
    .map_err(io_error)?;
    let mut tag = match read_dsf_id3(&mut r, &info) {
        Ok(Some(bytes)) => parse_id3v2(&bytes),
        _ => None,
    };
    if info.container == DsdContainer::Dff {
        if let Ok((artist, title)) = read_diin(&mut r) {
            if artist.is_some() || title.is_some() {
                let t = tag.get_or_insert_with(Id3v2Tag::new);
                if let Some(artist) = artist.filter(|_| t.artist().is_none()) {
                    t.set_artist(artist);
                }
                if let Some(title) = title.filter(|_| t.title().is_none()) {
                    t.set_title(title);
                }
            }
        }
    }
    Ok(Dsd { info, tag })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diin_text_decodes_and_trims() {
        assert_eq!(diin_text(b"Ses \0\0").as_deref(), Some("Ses"));
        assert_eq!(diin_text("Çağrı".as_bytes()).as_deref(), Some("Çağrı"));
        // Not UTF-8: Latin-1.
        assert_eq!(diin_text(&[0x47, 0xFC, 0x6C]).as_deref(), Some("Gül"));
        assert_eq!(diin_text(b"  \0"), None);
    }

    #[test]
    fn diin_chunks_are_found() {
        use crate::audio::decoder::dsd::{write_dff, DffInfoText};
        let text = DffInfoText {
            artist: Some("Odd"),
            title: Some("Even"),
        };
        let file = write_dff(&[vec![0.0; 800]], 2_822_400, text, None);
        let (artist, title) = read_diin(&mut Cursor::new(&file)).unwrap();
        assert_eq!(
            (artist.as_deref(), title.as_deref()),
            (Some("Odd"), Some("Even"))
        );
        let none = write_dff(&[vec![0.0; 800]], 2_822_400, DffInfoText::default(), None);
        assert_eq!(read_diin(&mut Cursor::new(&none)).unwrap(), (None, None));
        assert_eq!(read_diin(&mut Cursor::new(b"RIFF....")).ok(), None);
        // A DIAR count larger than the chunk is clamped.
        let mut bad = file.clone();
        let at = bad.windows(4).position(|w| w == b"DIAR").unwrap() + 12;
        bad[at..at + 4].copy_from_slice(&u32::MAX.to_be_bytes());
        let (artist, _) = read_diin(&mut Cursor::new(&bad)).unwrap();
        assert_eq!(artist.as_deref(), Some("Odd"));
    }
}

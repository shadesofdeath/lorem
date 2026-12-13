//! DSD files (README §9: "DSF içindeki ID3v2 okunur"): stream properties from the DSF /
//! DSDIFF header and the ID3v2 tag the DSF metadata pointer (or a DFF `ID3 ` chunk)
//! points to. Read-only: lofty does not know these containers.

use crate::audio::decoder::dsd::{parse_dff, parse_dsf, read_dsf_id3, DsdError, DsdInfo};
use lofty::config::ParseOptions;
use lofty::id3::v2::Id3v2Tag;
use lofty::iff::aiff::AiffFile;
use lofty::prelude::*;
use std::fs::File;
use std::io::{self, BufReader, Cursor, Read, Seek};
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
    let tag = match read_dsf_id3(&mut r, &info) {
        Ok(Some(bytes)) => parse_id3v2(&bytes),
        _ => None,
    };
    Ok(Dsd { info, tag })
}

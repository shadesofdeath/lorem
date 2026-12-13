//! FLAC tag saving: a new VORBIS_COMMENT block, every other metadata block (pictures,
//! seek table, cue sheet, application data) kept byte for byte, padding reused when the
//! new blocks fit. lofty 0.21's FLAC writer corrupts files whose last metadata block it
//! replaces (no trailing PADDING) and cannot write files with a leading ID3v2 tag, so
//! FLAC comments are written here.

use crate::t;
use lofty::ogg::{OggPictureStorage, VorbisComments};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

const STREAMINFO: u8 = 0;
const PADDING: u8 = 1;
const VORBIS_COMMENT: u8 = 4;
const PICTURE: u8 = 6;
const MAX_BLOCK: usize = 0xFF_FFFF;
/// Padding left after the metadata when it has to grow.
const NEW_PADDING: usize = 4096;

/// An `InvalidData` error with a message in the interface language (it ends up
/// in `Cannot write tags: …`, §18).
fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_string())
}

fn len_u32(n: usize) -> io::Result<[u8; 4]> {
    u32::try_from(n)
        .map(u32::to_le_bytes)
        .map_err(|_| invalid(t!("tagedit.flac_comment_too_large")))
}

/// Offset of the `fLaC` marker (after a leading ID3v2 tag, if any).
fn stream_start(file: &mut File) -> io::Result<u64> {
    let mut head = [0u8; 10];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut head[..4])?;
    if &head[..4] == b"fLaC" {
        return Ok(0);
    }
    if &head[..3] == b"ID3" {
        file.read_exact(&mut head[4..])?;
        let size = head[6..10]
            .iter()
            .fold(0u64, |acc, b| (acc << 7) | u64::from(b & 0x7F));
        let footer = if head[5] & 0x10 != 0 { 10 } else { 0 };
        let start = 10 + size + footer;
        let mut marker = [0u8; 4];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut marker)?;
        if &marker == b"fLaC" {
            return Ok(start);
        }
    }
    Err(invalid(t!("tagedit.flac_not_flac")))
}

/// VORBIS_COMMENT block body: vendor and `KEY=value` items.
fn comment_body(vc: &VorbisComments) -> io::Result<Vec<u8>> {
    let mut b = Vec::new();
    b.extend_from_slice(&len_u32(vc.vendor().len())?);
    b.extend_from_slice(vc.vendor().as_bytes());
    b.extend_from_slice(&len_u32(vc.items().len())?);
    for (k, v) in vc.items() {
        b.extend_from_slice(&len_u32(k.len() + 1 + v.len())?);
        b.extend_from_slice(k.as_bytes());
        b.push(b'=');
        b.extend_from_slice(v.as_bytes());
    }
    Ok(b)
}

fn push_block(out: &mut Vec<u8>, ty: u8, last: bool, body_len: usize) {
    out.push(if last { ty | 0x80 } else { ty });
    let [_, a, b, c] = (body_len as u32).to_be_bytes();
    out.extend_from_slice(&[a, b, c]);
}

/// Replaces the Vorbis comments of a FLAC file. Pictures stored inside the comments
/// (`METADATA_BLOCK_PICTURE`, moved out by lofty) become PICTURE blocks.
pub(crate) fn write_comments(path: &Path, vc: &VorbisComments) -> io::Result<()> {
    let mut comment = Some(comment_body(vc)?);
    let mut pictures = Vec::new();
    for (pic, info) in vc.pictures() {
        pictures.push((PICTURE, pic.as_flac_bytes(*info, false)));
    }
    rewrite(path, |blocks| {
        let mut out: Vec<(u8, Vec<u8>)> = Vec::new();
        for (ty, body) in blocks {
            match ty {
                VORBIS_COMMENT => {
                    if let Some(c) = comment.take() {
                        out.push((VORBIS_COMMENT, c));
                    }
                }
                _ => out.push((ty, body)),
            }
        }
        if let Some(c) = comment.take() {
            out.insert(1, (VORBIS_COMMENT, c));
        }
        out.extend(pictures);
        out
    })
}

/// Front cover type of a PICTURE block body (big-endian picture type 3).
fn is_front_cover(body: &[u8]) -> bool {
    body.get(..4) == Some([0, 0, 0, 3].as_slice())
}

/// Replaces the front cover PICTURE blocks with `picture` (a PICTURE block body);
/// the comments and every other block stay as they are.
pub(crate) fn set_front_cover(path: &Path, picture: Vec<u8>) -> io::Result<()> {
    rewrite(path, |blocks| {
        let mut out: Vec<(u8, Vec<u8>)> = blocks
            .into_iter()
            .filter(|(ty, body)| !(*ty == PICTURE && is_front_cover(body)))
            .collect();
        out.push((PICTURE, picture));
        out
    })
}

/// Reads the metadata blocks (STREAMINFO first, PADDING dropped), lets `edit` change
/// the list and writes it back, in place when it fits the old space (the rest becomes
/// padding), else with new padding before the audio.
fn rewrite(
    path: &Path,
    edit: impl FnOnce(Vec<(u8, Vec<u8>)>) -> Vec<(u8, Vec<u8>)>,
) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let meta_start = stream_start(&mut file)? + 4;
    file.seek(SeekFrom::Start(meta_start))?;
    let mut blocks: Vec<(u8, Vec<u8>)> = Vec::new();
    loop {
        let mut h = [0u8; 4];
        file.read_exact(&mut h)?;
        let len = (usize::from(h[1]) << 16) | (usize::from(h[2]) << 8) | usize::from(h[3]);
        let mut body = vec![0u8; len];
        file.read_exact(&mut body)?;
        blocks.push((h[0] & 0x7F, body));
        if h[0] & 0x80 != 0 {
            break;
        }
    }
    let audio_start = file.stream_position()?;
    if blocks.first().map(|b| b.0) != Some(STREAMINFO) {
        return Err(invalid(t!("tagedit.flac_no_streaminfo")));
    }
    blocks.retain(|(ty, _)| *ty != PADDING);
    let out = edit(blocks);
    if out.first().map(|b| b.0) != Some(STREAMINFO) {
        return Err(invalid(t!("tagedit.flac_no_streaminfo")));
    }
    if out.iter().any(|(_, b)| b.len() > MAX_BLOCK) {
        return Err(invalid(t!("tagedit.flac_block_too_large")));
    }
    let old_space = usize::try_from(audio_start - meta_start).unwrap_or(usize::MAX);
    let used: usize = out.iter().map(|(_, b)| 4 + b.len()).sum();
    let (padding, in_place) = if used == old_space {
        (None, true)
    } else if used + 4 <= old_space && old_space - used - 4 <= MAX_BLOCK {
        (Some(old_space - used - 4), true)
    } else {
        (Some(NEW_PADDING), false)
    };
    let mut meta = Vec::with_capacity(used + 4 + padding.unwrap_or(0));
    let count = out.len();
    for (i, (ty, body)) in out.iter().enumerate() {
        push_block(
            &mut meta,
            *ty,
            padding.is_none() && i + 1 == count,
            body.len(),
        );
        meta.extend_from_slice(body);
    }
    if let Some(p) = padding {
        push_block(&mut meta, PADDING, true, p);
        meta.resize(meta.len() + p, 0);
    }
    if in_place {
        file.seek(SeekFrom::Start(meta_start))?;
        file.write_all(&meta)?;
    } else {
        let mut audio = Vec::new();
        file.seek(SeekFrom::Start(audio_start))?;
        file.read_to_end(&mut audio)?;
        file.seek(SeekFrom::Start(meta_start))?;
        file.write_all(&meta)?;
        file.write_all(&audio)?;
        let end = file.stream_position()?;
        file.set_len(end)?;
    }
    file.flush()
}

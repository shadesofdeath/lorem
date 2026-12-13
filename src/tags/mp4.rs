//! MP4 chunk offsets after an `ilst` write. lofty 0.21 grows `moov` without updating
//! the `stco`/`co64` tables when it has to create the `udta` or `meta` atom, which
//! breaks playback of files whose `moov` precedes `mdat`; `fix_offsets` repairs that.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// The top-level `moov` atom of a file.
pub(crate) struct Layout {
    start: u64,
    len: u64,
    /// `moov.udta.meta` exists: lofty then updates the offsets itself.
    has_meta: bool,
}

/// Size and header length of the atom starting at `pos` in `b`.
fn atom_at(b: &[u8], pos: usize) -> Option<(usize, usize, [u8; 4])> {
    let h = b.get(pos..pos + 8)?;
    let mut size = u32::from_be_bytes([h[0], h[1], h[2], h[3]]) as usize;
    let kind = [h[4], h[5], h[6], h[7]];
    let mut header = 8;
    if size == 1 {
        let x = b.get(pos + 8..pos + 16)?;
        size = usize::try_from(u64::from_be_bytes([
            x[0], x[1], x[2], x[3], x[4], x[5], x[6], x[7],
        ]))
        .ok()?;
        header = 16;
    } else if size == 0 {
        size = b.len() - pos;
    }
    (size >= header && pos + size <= b.len()).then_some((size, header, kind))
}

/// Children `(start, size, header, kind)` of a container body.
fn children(b: &[u8]) -> Vec<(usize, usize, usize, [u8; 4])> {
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some((size, header, kind)) = atom_at(b, pos) {
        out.push((pos, size, header, kind));
        pos += size;
    }
    out
}

fn has_meta(moov_body: &[u8]) -> bool {
    children(moov_body)
        .into_iter()
        .filter(|c| &c.3 == b"udta")
        .any(|(start, size, header, _)| {
            moov_body
                .get(start + header..start + size)
                .is_some_and(|udta| children(udta).iter().any(|c| &c.3 == b"meta"))
        })
}

/// Finds the top-level `moov` atom.
pub(crate) fn layout(path: &Path) -> io::Result<Option<Layout>> {
    let mut f = File::open(path)?;
    let file_len = f.seek(SeekFrom::End(0))?;
    let mut pos = 0u64;
    while pos + 8 <= file_len {
        let mut h = [0u8; 16];
        f.seek(SeekFrom::Start(pos))?;
        f.read_exact(&mut h[..8])?;
        let mut size = u64::from(u32::from_be_bytes([h[0], h[1], h[2], h[3]]));
        let mut header = 8;
        if size == 1 {
            f.read_exact(&mut h[8..])?;
            size = u64::from_be_bytes([h[8], h[9], h[10], h[11], h[12], h[13], h[14], h[15]]);
            header = 16;
        } else if size == 0 {
            size = file_len - pos;
        }
        if size < header || pos + size > file_len {
            break;
        }
        if &h[4..8] == b"moov" {
            let mut body = vec![0u8; usize::try_from(size - header).unwrap_or(0)];
            f.read_exact(&mut body)?;
            return Ok(Some(Layout {
                start: pos,
                len: size,
                has_meta: has_meta(&body),
            }));
        }
        pos += size;
    }
    Ok(None)
}

/// Shifts chunk offsets at or after `from` by `delta` in `stco`/`co64` atoms below `b`
/// (`trak`/`mdia`/`minf`/`stbl` containers). Returns whether anything changed.
fn patch(b: &mut [u8], from: u64, delta: i64) -> bool {
    let mut changed = false;
    for (start, size, header, kind) in children(b) {
        let Some(body) = b.get_mut(start + header..start + size) else {
            continue;
        };
        match &kind {
            b"trak" | b"mdia" | b"minf" | b"stbl" => changed |= patch(body, from, delta),
            b"stco" | b"co64" => {
                let width = if &kind == b"stco" { 4 } else { 8 };
                let count = body
                    .get(4..8)
                    .map_or(0, |c| u32::from_be_bytes([c[0], c[1], c[2], c[3]]) as usize);
                for i in 0..count {
                    let Some(e) = body.get_mut(8 + i * width..8 + (i + 1) * width) else {
                        break;
                    };
                    let old = e.iter().fold(0u64, |acc, x| (acc << 8) | u64::from(*x));
                    if old < from {
                        continue;
                    }
                    let new = old.saturating_add_signed(delta);
                    let bytes = new.to_be_bytes();
                    e.copy_from_slice(&bytes[8 - width..]);
                    changed = true;
                }
            }
            _ => {}
        }
    }
    changed
}

/// After lofty saved an `ilst` into a file that had no `udta.meta` (`before`): shifts
/// the chunk offsets behind the old `moov` by its growth.
pub(crate) fn fix_offsets(path: &Path, before: &Layout) -> io::Result<()> {
    if before.has_meta {
        return Ok(());
    }
    let Some(after) = layout(path)? else {
        return Ok(());
    };
    if after.start != before.start || after.len == before.len {
        return Ok(());
    }
    let delta = i64::try_from(after.len).unwrap_or(i64::MAX)
        - i64::try_from(before.len).unwrap_or(i64::MAX);
    let mut f = OpenOptions::new().read(true).write(true).open(path)?;
    let mut moov = vec![0u8; usize::try_from(after.len).unwrap_or(0)];
    f.seek(SeekFrom::Start(after.start))?;
    f.read_exact(&mut moov)?;
    let header = atom_at(&moov, 0).map_or(8, |(_, h, _)| h);
    let Some(body) = moov.get_mut(header..) else {
        return Ok(());
    };
    if patch(body, before.start + before.len, delta) {
        f.seek(SeekFrom::Start(after.start))?;
        f.write_all(&moov)?;
    }
    Ok(())
}

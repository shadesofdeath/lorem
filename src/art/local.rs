//! Local album art (README §12 steps 1–2): the picture embedded in the audio
//! file's tags, then image files in the same folder. In an APEv2 tag (APE,
//! WavPack, Musepack) the picture is a binary `Cover Art (…)` item, which lofty's
//! generic tag keeps as an unknown item instead of a picture: [`embedded_picture`]
//! reads those items itself.
//!
//! Folder files are tried as `cover`, `folder`, `front`, `album`, then the
//! album name, each with `.jpg`, `.jpeg`, `.png` and — only when WIC has a
//! WebP codec — `.webp`. Names are matched case-insensitively (Turkish
//! `I/ı/İ` fold to `i`). For the album name a user cannot type every character
//! into a file name, so file stem and album name are compared by
//! [`name_key`]: characters Windows forbids in file names
//! (`< > : " / \ | ? *`, control characters) and `_` — the usual stand-in for
//! them — are ignored, runs of white space count as one space, and leading or
//! trailing dots and spaces are ignored. `AC/DC: Live?` thus finds
//! `AC_DC_ Live_.jpg` ([`safe_name`], the convention of common taggers),
//! `ACDC Live.png` and `acdc  live.JPG`.

use std::path::{Path, PathBuf};

use lofty::config::ParseOptions;
use lofty::picture::{Picture, PictureType};
use lofty::prelude::*;
use lofty::probe::Probe;
use lofty::tag::{ItemValue, Tag, TagType};

use super::Source;
use crate::util::text::fold;

/// Fixed folder image names in lookup order; the album name comes after them.
pub const NAMES: [&str; 4] = ["cover", "folder", "front", "album"];

/// Folder image extensions in lookup order (`webp` only with the WIC codec).
pub const EXTENSIONS: [&str; 4] = ["jpg", "jpeg", "png", "webp"];

/// Image files larger than this are ignored (a cover is a few MB at most).
pub const MAX_IMAGE_BYTES: u64 = 32 * 1024 * 1024;

/// The front cover embedded in `path`'s tags, else the first embedded picture
/// (the primary tag type first, then the others). `None` when the file cannot
/// be read, lofty does not know the format or there is no picture.
pub fn embedded_picture(path: &Path) -> Option<Vec<u8>> {
    let file = Probe::open(path)
        .ok()?
        .options(ParseOptions::new().read_properties(false))
        .guess_file_type()
        .ok()?
        .read()
        .ok()?;
    let primary = file.primary_tag_type();
    let mut tags: Vec<&Tag> = file.tags().iter().collect();
    tags.sort_by_key(|t| t.tag_type() != primary);
    let pictures = || tags.iter().flat_map(|t| t.pictures());
    let picture = pictures()
        .find(|p| p.pic_type() == PictureType::CoverFront)
        .or_else(|| pictures().next());
    match picture {
        Some(p) => (!p.data().is_empty()).then(|| p.data().to_vec()),
        None => ape_cover(&tags),
    }
}

/// The front cover, else the first cover, among the binary `Cover Art (…)` items of
/// the APEv2 tags in `tags` (see the module docs).
fn ape_cover(tags: &[&Tag]) -> Option<Vec<u8>> {
    let covers: Vec<Picture> = tags
        .iter()
        .filter(|t| t.tag_type() == TagType::Ape)
        .flat_map(|t| t.items())
        .filter_map(|item| {
            let ItemKey::Unknown(key) = item.key() else {
                return None;
            };
            let ItemValue::Binary(bytes) = item.value() else {
                return None;
            };
            if !key.to_ascii_lowercase().starts_with("cover art") {
                return None;
            }
            Picture::from_ape_bytes(key, bytes).ok()
        })
        .collect();
    let picture = covers
        .iter()
        .find(|p| p.pic_type() == PictureType::CoverFront)
        .or_else(|| covers.first())?;
    (!picture.data().is_empty()).then(|| picture.data().to_vec())
}

/// Every image file in `dir` that may be `album`'s cover, in lookup order
/// (see the module docs). Only existing files are returned.
pub fn folder_images(dir: &Path, album: &str, webp: bool) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let extensions = if webp {
        &EXTENSIONS[..]
    } else {
        &EXTENSIONS[..3]
    };
    // (file name, stem, lower-case extension) of every file with an image extension.
    let mut files: Vec<(String, String, String)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let (stem, ext) = name.rsplit_once('.')?;
            let ext = ext.to_ascii_lowercase();
            extensions
                .contains(&ext.as_str())
                .then(|| (name.clone(), stem.to_string(), ext))
        })
        .collect();
    files.sort();
    let album_key = name_key(album);
    let mut found: Vec<PathBuf> = Vec::new();
    let candidates = NAMES.len() + usize::from(!album_key.is_empty());
    for candidate in 0..candidates {
        let matches = |stem: &str| match NAMES.get(candidate) {
            Some(name) => stem.eq_ignore_ascii_case(name),
            None => name_key(stem) == album_key,
        };
        for ext in extensions {
            for (name, stem, file_ext) in &files {
                if file_ext != ext || !matches(stem) {
                    continue;
                }
                let path = dir.join(name);
                if !found.contains(&path) && path.is_file() {
                    found.push(path);
                }
            }
        }
    }
    found
}

/// The first of [`folder_images`].
pub fn folder_image(dir: &Path, album: &str, webp: bool) -> Option<PathBuf> {
    folder_images(dir, album, webp).into_iter().next()
}

/// `album` as a user would save it as a file name: characters Windows forbids
/// (`< > : " / \ | ? *`, control characters) become `_`, white space runs
/// become one space, leading/trailing spaces and trailing dots are dropped.
/// `AC/DC: Live?` → `AC_DC_ Live_`. Usable as a default "Save cover as…" name.
pub fn safe_name(album: &str) -> String {
    let replaced: String = album
        .chars()
        .map(|c| {
            if is_forbidden(c) && !c.is_whitespace() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let collapsed = replaced.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.trim_end_matches(['.', ' ']).to_string()
}

/// Comparison key of a file stem or album name (see the module docs).
pub fn name_key(s: &str) -> String {
    let kept: String = fold(s)
        .chars()
        .filter(|&c| c.is_whitespace() || !(is_forbidden(c) || c == '_'))
        .collect();
    let collapsed = kept.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.trim_matches(['.', ' ']).to_string()
}

fn is_forbidden(c: char) -> bool {
    c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
}

/// Contents of an image file, unless it is missing, empty or larger than
/// [`MAX_IMAGE_BYTES`].
pub fn read_image(path: &Path) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_IMAGE_BYTES {
        return None;
    }
    std::fs::read(path).ok()
}

/// The local cover of the audio file `path` in §12 order — embedded picture,
/// then folder files — as encoded bytes (not decoded or checked) and where
/// they came from.
pub fn find_local(path: &Path, album: &str, webp: bool) -> Option<(Vec<u8>, Source)> {
    if let Some(bytes) = embedded_picture(path) {
        return Some((bytes, Source::Embedded));
    }
    folder_images(&parent_dir(path), album, webp)
        .into_iter()
        .find_map(|p| read_image(&p).map(|bytes| (bytes, Source::Folder(p))))
}

/// Folder of `path` (`.` for a bare file name).
pub(crate) fn parent_dir(path: &Path) -> PathBuf {
    match path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_names() {
        assert_eq!(safe_name("AC/DC: Live?"), "AC_DC_ Live_");
        assert_eq!(safe_name("  Vol. 2...  "), "Vol. 2");
        assert_eq!(safe_name("a\tb\u{1}c"), "a b_c");
        assert_eq!(safe_name("Işık"), "Işık");
    }

    #[test]
    fn name_keys_ignore_case_forbidden_characters_and_spacing() {
        let key = name_key("AC/DC: Live?");
        assert_eq!(key, "acdc live");
        for stem in ["AC_DC_ Live_", "ACDC Live", "acdc  live", " ACDC LIVE. "] {
            assert_eq!(name_key(stem), key, "{stem}");
        }
        assert_eq!(name_key("IŞIKLAR"), name_key("ışıklar"));
        assert_ne!(name_key("AC-DC Live"), key);
        assert_eq!(name_key("???"), "");
        assert_eq!(name_key("a\tb\u{1}c"), "a bc");
    }

    #[test]
    fn parent_of_bare_file_name_is_current_dir() {
        assert_eq!(parent_dir(Path::new("a.flac")), PathBuf::from("."));
        assert_eq!(
            parent_dir(Path::new("C:\\Music\\a.flac")),
            PathBuf::from("C:\\Music")
        );
    }
}

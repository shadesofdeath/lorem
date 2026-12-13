//! File paths from title format templates (Faz 21 converter, Faz 22 file
//! organizer): `%album artist%\%album%\[{tracknumber:pad(2)} ]%title%` gives
//! `Northern Static\Low Tide Radio\01 Harbour Lights` for a track.
//!
//! Folders come only from the template's own `\` or `/`: inside field values
//! both are replaced first (`AC/DC` stays one folder name, `AC_DC`). Every
//! component is then made a valid Windows name ([`safe_file_name`]: `<>:"/\|?*`
//! and control characters become `_`, surrounding spaces and trailing dots go,
//! reserved device names get a `_`), cut to [`MAX_COMPONENT`] characters, and
//! empty components are dropped.

use crate::playlist::titleformat::{safe_file_name, FieldSource, Format};
use std::path::{Path, PathBuf};

/// The default template of the converter and the file organizer.
pub const DEFAULT_TEMPLATE: &str = r"%album artist%\%album%\[{tracknumber:pad(2)} ]%title%";

/// Longest folder or file name kept, in characters (NTFS allows 255 UTF-16
/// units: this leaves room for ` (99)` and an extension).
pub const MAX_COMPONENT: usize = 180;

/// A field source whose values cannot add folders.
struct NoSeparators<'a>(&'a dyn FieldSource);

impl FieldSource for NoSeparators<'_> {
    fn field(&self, name: &str) -> Option<String> {
        self.0.field(name).map(|v| v.replace(['\\', '/'], "_"))
    }
}

/// `name` as one valid component: made safe, at most [`MAX_COMPONENT`]
/// characters (cut on a character boundary, then made safe again so the cut
/// does not end in a space or a dot).
fn component(name: &str) -> String {
    let safe = safe_file_name(name);
    if safe.chars().count() <= MAX_COMPONENT {
        return safe;
    }
    let cut: String = safe.chars().take(MAX_COMPONENT).collect();
    safe_file_name(&cut)
}

/// The relative path (folders and file name) `template` gives for `src`, with
/// `.ext` appended when `ext` is not empty. `None` when nothing usable is left
/// (an empty template, or one whose fields are all empty).
pub fn relative_path(template: &Format, src: &dyn FieldSource, ext: &str) -> Option<PathBuf> {
    let text = template.eval(&NoSeparators(src));
    let parts: Vec<String> = text
        .split(['\\', '/'])
        .map(component)
        .filter(|c| !c.is_empty())
        .collect();
    let (file, folders) = parts.split_last()?;
    let mut path: PathBuf = folders.iter().collect();
    let ext = ext.trim_start_matches('.');
    if ext.is_empty() {
        path.push(file);
    } else {
        // The extension can make a reserved name valid (`con` + `.flac` is not: `con_.flac`).
        path.push(safe_file_name(&format!("{file}.{ext}")));
    }
    Some(path)
}

/// `path` itself when `taken` says it is free, else the first free one of
/// `name (2).ext`, `name (3).ext`, … (up to `name (9999).ext`; then `path`).
pub fn unique(path: &Path, taken: impl Fn(&Path) -> bool) -> PathBuf {
    if !taken(path) {
        return path.to_path_buf();
    }
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for n in 2..=9999 {
        let candidate = path.with_file_name(format!("{stem} ({n}){ext}"));
        if !taken(&candidate) {
            return candidate;
        }
    }
    path.to_path_buf()
}

/// Case-insensitive key of a path for collision checks (Windows file names
/// ignore case): `\` separators, lower case.
pub fn path_key(path: &Path) -> String {
    path.to_string_lossy().replace('/', "\\").to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Fields(HashMap<&'static str, &'static str>);

    impl FieldSource for Fields {
        fn field(&self, name: &str) -> Option<String> {
            self.0.get(name).map(|v| v.to_string())
        }
    }

    fn track() -> Fields {
        Fields(HashMap::from([
            ("artist", "Northern Static"),
            ("album", "Low Tide Radio"),
            ("title", "Harbour Lights"),
            ("tracknumber", "1"),
            ("date", "2019"),
        ]))
    }

    fn rel(template: &str, src: &dyn FieldSource, ext: &str) -> Option<String> {
        relative_path(&Format::parse(template), src, ext).map(|p| p.to_string_lossy().into_owned())
    }

    #[test]
    fn the_default_template_gives_folders_and_a_numbered_name() {
        assert_eq!(
            rel(DEFAULT_TEMPLATE, &track(), "flac").as_deref(),
            Some(r"Northern Static\Low Tide Radio\01 Harbour Lights.flac")
        );
        // No track number: the optional block goes.
        let mut t = track();
        t.0.remove("tracknumber");
        assert_eq!(
            rel(DEFAULT_TEMPLATE, &t, ".m4a").as_deref(),
            Some(r"Northern Static\Low Tide Radio\Harbour Lights.m4a")
        );
    }

    #[test]
    fn values_never_add_folders_and_names_are_made_valid() {
        let src = Fields(HashMap::from([
            ("artist", "AC/DC"),
            ("album", r"Back\In: Black?"),
            ("title", "  Hells Bells...  "),
        ]));
        assert_eq!(
            rel(r"%artist%\%album%\%title%", &src, "mp3").as_deref(),
            Some(r"AC_DC\Back_In_ Black_\Hells Bells.mp3")
        );
        // Reserved device names, in folders and as the file name.
        let src = Fields(HashMap::from([("artist", "con"), ("title", "nul")]));
        assert_eq!(
            rel(r"%artist%\%title%", &src, "wav").as_deref(),
            Some(r"con_\nul_.wav")
        );
        // Empty components (an empty field between separators) are dropped;
        // `/` in the template is a separator too.
        let src = Fields(HashMap::from([("title", "Song")]));
        assert_eq!(
            rel("%album artist%/%album%/%title%", &src, "opus").as_deref(),
            Some("Song.opus")
        );
        // `..` cannot climb out of the output folder.
        let src = Fields(HashMap::from([("album", ".."), ("title", "x")]));
        assert_eq!(rel(r"%album%\%title%", &src, "").as_deref(), Some("x"));
    }

    #[test]
    fn nothing_left_gives_none() {
        let empty = Fields(HashMap::new());
        assert_eq!(rel("%title%", &empty, "flac"), None);
        assert_eq!(rel("", &track(), "flac"), None);
        assert_eq!(rel(r"\\\", &track(), "flac"), None);
    }

    #[test]
    fn long_names_are_cut_on_character_boundaries() {
        let long: &'static str = Box::leak("ğ".repeat(400).into_boxed_str());
        let src = Fields(HashMap::from([("title", long)]));
        let p = rel("%title%", &src, "flac").expect("path");
        assert_eq!(p.chars().count(), MAX_COMPONENT + ".flac".len());
        // A cut that would end in a space or a dot is tidied.
        let spaced: &'static str =
            Box::leak(format!("{} tail", "a".repeat(MAX_COMPONENT - 1)).into_boxed_str());
        let src = Fields(HashMap::from([("title", spaced)]));
        let p = rel("%title%", &src, "").expect("path");
        assert_eq!(p.chars().count(), MAX_COMPONENT - 1);
    }

    #[test]
    fn unique_numbers_taken_names() {
        let taken = ["out\\a.flac", "out\\a (2).flac"];
        let is_taken = |p: &Path| taken.contains(&p.to_string_lossy().as_ref());
        assert_eq!(
            unique(Path::new(r"out\a.flac"), is_taken),
            PathBuf::from(r"out\a (3).flac")
        );
        assert_eq!(
            unique(Path::new(r"out\b.flac"), is_taken),
            PathBuf::from(r"out\b.flac")
        );
        assert_eq!(
            unique(Path::new(r"out\a"), |p| p == Path::new(r"out\a")),
            PathBuf::from(r"out\a (2)")
        );
        assert_eq!(
            path_key(Path::new("Out/A.FLAC")),
            path_key(Path::new(r"out\a.flac"))
        );
    }
}

//! Playlist storage (README §15 "Saklama"): `<dir>\<n>.m3u8` per playlist
//! (UTF-8, `#EXTM3U`, `#EXTINF:<secs>,<Artist> - <Title>`) plus
//! `<dir>\playlists.toml` with the order, names, kinds, active tab, sort
//! state, the column layouts and the user-defined columns (Faz 19):
//!
//! ```toml
//! version = 1
//! active = 0
//! columns_a = [
//!     { key = "mark", width = 20 },
//!     { key = "title", width = 120 },
//!     { key = "custom:1", width = 150 },
//! ]
//!
//! [[custom_column]]
//! id = 1
//! name = "Year"
//! template = "{date:year}"
//! align = "right"
//!
//! [[playlist]]
//! name = "Default"
//! file = 1
//! kind = "normal"
//! sort = { key = "artist", descending = false }
//! created = 1765700000
//!
//! [[playlist]]
//! name = "Recently added"
//! file = 2
//! kind = "auto"
//! query = "added DURING LAST 2 WEEKS"
//! auto_sort = "added"
//! ```
//!
//! `columns_a` / `columns_b` / `columns_c` (layout A, B, custom) are optional
//! (absent = default layout). A
//! `[[custom_column]]` entry without a usable id, name or template is skipped
//! (`playlist::columns::sanitize`); an unknown `align` reads as left. Every
//! file is written atomically (`.tmp` + rename). Temporary playlists (library
//! selection, radio) are not saved. The m3u8 files hold absolute paths and
//! whole-second durations. `created` (Faz 40, Unix seconds) is left out while
//! unknown.

use super::columns::{self, ColumnAlign, CustomColumnDef};
use super::format::{is_url, parse_m3u, write_m3u8, Entry};
use super::model::{Kind, Playlist};
use crate::library::track::TrackInfo;
use crate::t;
use serde::Deserialize;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

/// Name of the metadata file inside the playlists folder.
pub const META_FILE: &str = "playlists.toml";

const VERSION: i64 = 1;

/// What `playlists.toml` stores about one playlist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlaylistMeta {
    pub name: String,
    /// Stem of `<file_id>.m3u8`.
    pub file_id: u32,
    pub kind: Kind,
    /// Sorted column key and direction (descending).
    pub sort: Option<(String, bool)>,
    /// When it was made (Unix seconds; 0 = unknown, Faz 40).
    pub created: u64,
}

impl From<&Playlist> for PlaylistMeta {
    fn from(p: &Playlist) -> PlaylistMeta {
        PlaylistMeta {
            name: p.name.clone(),
            file_id: p.file_id,
            kind: p.kind.clone(),
            sort: p.sort.clone(),
            created: p.created,
        }
    }
}

/// Global column layouts `(key, width at 96 DPI)` of layouts A and B (`None`
/// means the default layout) and the user-defined columns they can show.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Columns {
    pub a: Option<Vec<(String, i32)>>,
    pub b: Option<Vec<(String, i32)>>,
    pub c: Option<Vec<(String, i32)>>,
    pub custom: Vec<CustomColumnDef>,
}

/// Everything [`load`] read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Saved {
    /// Index into `playlists` (0 when there are none).
    pub active: usize,
    pub columns: Columns,
    /// In tab order, each with the entries of its m3u8 (empty when missing).
    pub playlists: Vec<(PlaylistMeta, Vec<Entry>)>,
}

/// Whether playlists of this kind are saved (normal and auto playlists; the
/// library selection and radio playlists are temporary).
pub fn is_persistent(kind: &Kind) -> bool {
    matches!(kind, Kind::Normal | Kind::Auto { .. })
}

/// Saves the playlist metadata to `<dir>\playlists.toml` (always) and the
/// m3u8 files of the `dirty` playlists, given by file id. Temporary playlists
/// are skipped (their dirty entries too) and `active` (an index into `metas`)
/// is adjusted to the saved list. Then removes the `<number>.m3u8` files of
/// `dir` that no saved playlist references; other files are left alone.
/// Creates `dir` if needed. Write this off the UI thread.
pub fn save(
    dir: &Path,
    metas: &[PlaylistMeta],
    active: usize,
    columns: &Columns,
    dirty: &[(u32, Vec<Entry>)],
) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let kept: Vec<&PlaylistMeta> = metas.iter().filter(|m| is_persistent(&m.kind)).collect();
    let referenced: HashSet<u32> = kept.iter().map(|m| m.file_id).collect();
    for (file_id, entries) in dirty {
        if referenced.contains(file_id) {
            let text = write_m3u8(entries, None, false);
            write_atomic(&m3u8_path(dir, *file_id), text.as_bytes())?;
        }
    }
    // The first saved playlist at or after the active one, else the last.
    let active = metas
        .iter()
        .take(active)
        .filter(|m| is_persistent(&m.kind))
        .count()
        .min(kept.len().saturating_sub(1));
    write_atomic(
        &dir.join(META_FILE),
        render_meta(&kept, active, columns).as_bytes(),
    )?;
    remove_stale(dir, &referenced);
    Ok(())
}

/// Loads what [`save`] wrote. `Ok(None)` without `playlists.toml`; `Err` with
/// a short reason when it cannot be read or parsed (keep a copy of the file
/// before saving over it). A missing or unreadable m3u8 gives an empty
/// playlist. Unknown keys are ignored, an unknown kind reads as normal, and
/// `active` is clamped to the playlists.
pub fn load(dir: &Path) -> Result<Option<Saved>, String> {
    let bytes = match std::fs::read(dir.join(META_FILE)) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(t!("playlist_io.cannot_read", file = META_FILE, error = e)),
    };
    let text =
        String::from_utf8(bytes).map_err(|_| t!("playlist_io.not_utf8", file = META_FILE))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let file: MetaFile = toml::from_str(text).map_err(|e| describe(&e, text))?;
    if file.version != VERSION {
        return Err(t!(
            "playlist_io.unsupported_version",
            file = META_FILE,
            version = file.version
        ));
    }
    let playlists: Vec<(PlaylistMeta, Vec<Entry>)> = file
        .playlist
        .into_iter()
        .map(|p| {
            let meta = p.into_meta();
            let entries = read_entries(dir, meta.file_id);
            (meta, entries)
        })
        .collect();
    let last = playlists.len().saturating_sub(1);
    let active = usize::try_from(file.active).unwrap_or(0).min(last);
    Ok(Some(Saved {
        active,
        columns: Columns {
            a: file.columns_a.map(column_pairs),
            b: file.columns_b.map(column_pairs),
            c: file.columns_c.map(column_pairs),
            custom: custom_columns(file.custom_column.as_ref()),
        },
        playlists,
    }))
}

fn column_pairs(columns: Vec<ColumnDe>) -> Vec<(String, i32)> {
    columns.into_iter().map(|c| (c.key, c.width)).collect()
}

/// The `[[custom_column]]` entries, read leniently: an entry that is not a table
/// or has no integer `id` is skipped, missing texts are empty and an unknown
/// `align` is left; then [`columns::sanitize`].
fn custom_columns(value: Option<&toml::Value>) -> Vec<CustomColumnDef> {
    let Some(entries) = value.and_then(toml::Value::as_array) else {
        return Vec::new();
    };
    let defs = entries
        .iter()
        .filter_map(|v| {
            let t = v.as_table()?;
            let id = t
                .get("id")
                .and_then(toml::Value::as_integer)
                .and_then(|i| u32::try_from(i).ok())?;
            let text = |k: &str| {
                t.get(k)
                    .and_then(toml::Value::as_str)
                    .unwrap_or_default()
                    .to_string()
            };
            Some(CustomColumnDef {
                id,
                name: text("name"),
                template: text("template"),
                align: ColumnAlign::parse(&text("align")).unwrap_or_default(),
            })
        })
        .collect();
    columns::sanitize(defs)
}

/// The m3u8 entry of a track: its path, the duration in whole seconds
/// (dropping the fraction like the duration column; `-1` for streams and
/// unknown durations) and the title "Artist - Title", just the title without
/// an artist, or the file name of an untagged track. A CUE sheet track keeps
/// its number and region (written as `path#N` plus a region line).
pub fn entry_for(t: &TrackInfo) -> Entry {
    let title = if t.title.is_empty() {
        t.file_name().to_string()
    } else if t.artist.is_empty() {
        t.title.clone()
    } else {
        format!("{} - {}", t.artist, t.title)
    };
    let duration_s = if t.duration_ms == 0 || t.is_stream() {
        -1
    } else {
        i64::try_from(t.duration_ms / 1000).unwrap_or(i64::MAX)
    };
    let virtual_track = t.subsong > 0 && !t.is_stream();
    Entry {
        location: t.path.clone(),
        title: Some(title),
        duration_s: Some(duration_s),
        subsong: if virtual_track { t.subsong } else { 0 },
        start_ms: if virtual_track { t.start_ms } else { 0 },
        end_ms: if virtual_track { t.end_ms } else { None },
    }
}

/// A placeholder track for an entry, shown until the tags are read: path,
/// duration from `#EXTINF` and artist / title split at the first " - ".
/// Everything else is default. A title equal to the file name means an
/// untagged track (artist and title stay empty, so the display falls back to
/// the file name as before), and stream titles are not split (station names
/// often contain " - "). A CUE sheet track keeps its number and region (so it
/// plays its part of the image before the sheet is read again); its duration
/// comes from the region when that has an end.
pub fn stub_track(e: &Entry) -> TrackInfo {
    let extinf_ms = e
        .duration_s
        .and_then(|d| u64::try_from(d).ok())
        .map_or(0, |d| d.saturating_mul(1000));
    let mut t = TrackInfo {
        path: e.location.clone(),
        subsong: e.subsong,
        start_ms: e.start_ms,
        end_ms: e.end_ms,
        duration_ms: match e.end_ms {
            Some(end) if e.subsong > 0 => end.saturating_sub(e.start_ms),
            _ => extinf_ms,
        },
        ..TrackInfo::default()
    };
    let Some(title) = e.title.as_deref().filter(|s| !s.is_empty()) else {
        return t;
    };
    if title == t.file_name() {
        return t;
    }
    match title.split_once(" - ") {
        Some((artist, rest)) if !is_url(&e.location) => {
            t.artist = artist.to_string();
            t.title = rest.to_string();
        }
        _ => t.title = title.to_string(),
    }
    t
}

/// The smallest file id ≥ 1 that is not in `used`.
pub fn next_file_id(used: &[u32]) -> u32 {
    let mut ids: Vec<u32> = used.iter().copied().filter(|&id| id > 0).collect();
    ids.sort_unstable();
    ids.dedup();
    let mut next = 1u32;
    for id in ids {
        if id != next {
            break;
        }
        next = next.saturating_add(1);
    }
    next
}

fn m3u8_path(dir: &Path, file_id: u32) -> PathBuf {
    dir.join(format!("{file_id}.m3u8"))
}

fn read_entries(dir: &Path, file_id: u32) -> Vec<Entry> {
    match std::fs::read(m3u8_path(dir, file_id)) {
        Ok(bytes) => parse_m3u(&String::from_utf8_lossy(&bytes), Some(dir)),
        Err(_) => Vec::new(),
    }
}

/// Writes `<path>.tmp`, flushes it to disk, then renames it over `path`.
fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let result = std::fs::File::create(&tmp)
        .and_then(|mut f| {
            f.write_all(bytes)?;
            f.sync_all()
        })
        .and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Deletes the `<number>.m3u8` files whose number is not referenced. Only
/// canonical numbers count (`7.m3u8`, not `007.m3u8`); errors are ignored, the
/// next save tries again.
fn remove_stale(dir: &Path, referenced: &HashSet<u32>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(n) = name.to_str().and_then(playlist_file_number) else {
            continue;
        };
        if !referenced.contains(&n) && entry.file_type().is_ok_and(|t| t.is_file()) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// `7.m3u8` (extension in any case) → 7.
fn playlist_file_number(name: &str) -> Option<u32> {
    let (stem, ext) = name.rsplit_once('.')?;
    if !ext.eq_ignore_ascii_case("m3u8") || !stem.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: u32 = stem.parse().ok()?;
    (n.to_string() == stem).then_some(n)
}

fn render_meta(metas: &[&PlaylistMeta], active: usize, columns: &Columns) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "version = {VERSION}");
    let _ = writeln!(out, "active = {active}");
    let layouts = [
        ("columns_a", &columns.a),
        ("columns_b", &columns.b),
        ("columns_c", &columns.c),
    ];
    for (name, cols) in layouts {
        let Some(cols) = cols else {
            continue;
        };
        if cols.is_empty() {
            let _ = writeln!(out, "{name} = []");
            continue;
        }
        let _ = writeln!(out, "{name} = [");
        for (key, width) in cols {
            let _ = writeln!(out, "    {{ key = {}, width = {width} }},", toml_str(key));
        }
        out.push_str("]\n");
    }
    for c in &columns.custom {
        out.push_str("\n[[custom_column]]\n");
        let _ = writeln!(out, "id = {}", c.id);
        let _ = writeln!(out, "name = {}", toml_str(&c.name));
        let _ = writeln!(out, "template = {}", toml_str(&c.template));
        let _ = writeln!(out, "align = \"{}\"", c.align.as_str());
    }
    for m in metas {
        out.push_str("\n[[playlist]]\n");
        let _ = writeln!(out, "name = {}", toml_str(&m.name));
        let _ = writeln!(out, "file = {}", m.file_id);
        match &m.kind {
            Kind::Normal => out.push_str("kind = \"normal\"\n"),
            Kind::Auto { query, sort } => {
                out.push_str("kind = \"auto\"\n");
                let _ = writeln!(out, "query = {}", toml_str(query));
                let _ = writeln!(out, "auto_sort = {}", toml_str(sort));
            }
            Kind::LibrarySelection => out.push_str("kind = \"library_selection\"\n"),
            Kind::Radio => out.push_str("kind = \"radio\"\n"),
        }
        if let Some((key, descending)) = &m.sort {
            let _ = writeln!(
                out,
                "sort = {{ key = {}, descending = {descending} }}",
                toml_str(key)
            );
        }
        if m.created > 0 {
            let _ = writeln!(out, "created = {}", m.created);
        }
    }
    out
}

/// A TOML basic string: `"` and `\` escaped, control characters as escapes.
fn toml_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// One-line reason for a parse error, with the line number when known (in the
/// interface language, §18; toml's own message stays English).
fn describe(e: &toml::de::Error, text: &str) -> String {
    let message = e.message().lines().next().unwrap_or_default().trim();
    let message = if message.is_empty() {
        t!("playlist_io.syntax_error")
    } else {
        message
    };
    match e.span() {
        Some(span) => {
            let line = text
                .as_bytes()
                .get(..span.start)
                .map_or(1, |b| b.iter().filter(|&&c| c == b'\n').count() + 1);
            t!(
                "playlist_io.corrupt_at",
                file = META_FILE,
                line = line,
                message = message
            )
        }
        None => t!("playlist_io.corrupt", file = META_FILE, message = message),
    }
}

#[derive(Deserialize)]
struct MetaFile {
    #[serde(default = "default_version")]
    version: i64,
    #[serde(default)]
    active: i64,
    #[serde(default)]
    columns_a: Option<Vec<ColumnDe>>,
    #[serde(default)]
    columns_b: Option<Vec<ColumnDe>>,
    #[serde(default)]
    columns_c: Option<Vec<ColumnDe>>,
    /// Read leniently by [`custom_columns`].
    #[serde(default)]
    custom_column: Option<toml::Value>,
    #[serde(default)]
    playlist: Vec<PlaylistDe>,
}

fn default_version() -> i64 {
    VERSION
}

#[derive(Deserialize)]
struct ColumnDe {
    key: String,
    width: i32,
}

#[derive(Deserialize)]
struct PlaylistDe {
    #[serde(default)]
    name: String,
    file: u32,
    #[serde(default)]
    kind: Option<String>,
    #[serde(default)]
    query: Option<String>,
    #[serde(default)]
    auto_sort: Option<String>,
    #[serde(default)]
    sort: Option<SortDe>,
    #[serde(default)]
    created: Option<i64>,
}

#[derive(Deserialize)]
struct SortDe {
    key: String,
    #[serde(default)]
    descending: bool,
}

impl PlaylistDe {
    fn into_meta(self) -> PlaylistMeta {
        let kind = match self.kind.as_deref().map(str::trim) {
            Some("auto") => Kind::Auto {
                query: self.query.unwrap_or_default(),
                sort: self.auto_sort.unwrap_or_default(),
            },
            Some("library_selection") => Kind::LibrarySelection,
            Some("radio") => Kind::Radio,
            _ => Kind::Normal,
        };
        PlaylistMeta {
            name: self.name,
            file_id: self.file,
            kind,
            sort: self.sort.map(|s| (s.key, s.descending)),
            created: self.created.map_or(0, |c| c.max(0) as u64),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder under `%TEMP%` (removed first if a previous run left it).
    fn temp_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lorem-persist-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn meta(name: &str, file_id: u32, kind: Kind) -> PlaylistMeta {
        PlaylistMeta {
            name: name.to_string(),
            file_id,
            kind,
            sort: None,
            created: 0,
        }
    }

    fn entry(location: &str, title: &str, duration_s: i64) -> Entry {
        Entry {
            location: location.to_string(),
            title: Some(title.to_string()),
            duration_s: Some(duration_s),
            ..Entry::default()
        }
    }

    fn file_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("read_dir")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn save_load_round_trip() {
        let root = temp_dir("round-trip");
        let dir = root.join("playlists");
        let auto = Kind::Auto {
            query: "genre HAS \"rock\" AND rating >= 4".into(),
            sort: "artist".into(),
        };
        let metas = vec![
            meta("Default", 1, Kind::Normal),
            PlaylistMeta {
                sort: Some(("artist".into(), true)),
                ..meta("Çığ \"quoted\" \\ back\tslash", 3, Kind::Normal)
            },
            meta("Radio", 4, Kind::Radio),
            meta("Rock", 2, auto.clone()),
            meta("Library selection", 5, Kind::LibrarySelection),
        ];
        let columns = Columns {
            a: Some(vec![
                ("mark".into(), 20),
                ("title".into(), 120),
                ("path".into(), 300),
                ("custom:2".into(), 150),
            ]),
            b: None,
            c: None,
            custom: vec![CustomColumnDef {
                id: 2,
                name: "Year \"quoted\"".into(),
                template: "{date:year}[ · {genre}]".into(),
                align: ColumnAlign::Right,
            }],
        };
        let first = vec![
            entry(
                r"C:\Music\Northern Static\Low Tide Radio\01 Harbour Lights.flac",
                "Northern Static - Harbour Lights",
                296,
            ),
            entry(r"\\nas\music\Çığ.mp3", "Çığ.mp3", -1),
            entry("http://radio.example/stream", "Example Radio", -1),
        ];
        let rock = vec![entry(r"D:\Rock\a.mp3", "A - B", 61)];
        save(
            &dir,
            &metas,
            3,
            &columns,
            &[
                (1, first.clone()),
                (3, Vec::new()),
                (4, vec![entry("http://x", "x", -1)]),
                (2, rock.clone()),
            ],
        )
        .expect("save");
        assert_eq!(
            file_names(&dir),
            ["1.m3u8", "2.m3u8", "3.m3u8", "playlists.toml"]
        );

        let saved = load(&dir).expect("load").expect("saved");
        assert_eq!(saved.active, 2);
        assert_eq!(saved.columns, columns);
        let expected = vec![
            (metas[0].clone(), first),
            (metas[1].clone(), Vec::new()),
            (metas[3].clone(), rock),
        ];
        assert_eq!(saved.playlists, expected);

        // Saving again without dirty playlists keeps the m3u8 files as they are.
        let before = std::fs::read(dir.join("1.m3u8")).expect("read");
        save(&dir, &metas, 0, &Columns::default(), &[]).expect("save");
        assert_eq!(std::fs::read(dir.join("1.m3u8")).expect("read"), before);
        let saved = load(&dir).expect("load").expect("saved");
        assert_eq!(saved.active, 0);
        assert_eq!(saved.columns, Columns::default());
        assert_eq!(saved.playlists, expected);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn active_on_a_temporary_playlist_moves_to_a_saved_one() {
        let dir = temp_dir("active");
        let metas = [
            meta("A", 1, Kind::Normal),
            meta("Radio", 2, Kind::Radio),
            meta("B", 3, Kind::Normal),
            meta("Selection", 4, Kind::LibrarySelection),
        ];
        let active_after = |active: usize| {
            save(&dir, &metas, active, &Columns::default(), &[]).expect("save");
            load(&dir).expect("load").expect("saved").active
        };
        assert_eq!(active_after(0), 0);
        assert_eq!(active_after(1), 1);
        assert_eq!(active_after(2), 1);
        assert_eq!(active_after(3), 1);
        assert_eq!(active_after(99), 1);
        // Nothing to save: an empty list and active 0.
        save(&dir, &metas[1..2], 0, &Columns::default(), &[]).expect("save");
        let saved = load(&dir).expect("load").expect("saved");
        assert!(saved.playlists.is_empty());
        assert_eq!(saved.active, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_removes_only_stale_playlist_files() {
        let dir = temp_dir("stale");
        std::fs::create_dir_all(dir.join("10.m3u8")).expect("dir");
        for name in [
            "1.m3u8",
            "5.m3u8",
            "6.M3U8",
            "007.m3u8",
            "x.m3u8",
            "8.m3u",
            "9.m3u8.tmp",
            "notes.txt",
            ".m3u8",
            "2.m3u8",
        ] {
            std::fs::write(dir.join(name), "keep").expect("write");
        }
        let metas = [meta("A", 1, Kind::Normal), meta("B", 2, Kind::Normal)];
        save(
            &dir,
            &metas,
            0,
            &Columns::default(),
            &[(2, vec![entry(r"C:\a.mp3", "a.mp3", 3)])],
        )
        .expect("save");
        assert_eq!(
            file_names(&dir),
            [
                ".m3u8",
                "007.m3u8",
                "1.m3u8",
                "10.m3u8",
                "2.m3u8",
                "8.m3u",
                "9.m3u8.tmp",
                "notes.txt",
                "playlists.toml",
                "x.m3u8",
            ]
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("1.m3u8")).expect("read"),
            "keep"
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("2.m3u8")).expect("read"),
            "#EXTM3U\r\n#EXTINF:3,a.mp3\r\nC:\\a.mp3\r\n"
        );
        // Dropping playlist 1 removes its file on the next save.
        save(&dir, &metas[1..], 0, &Columns::default(), &[]).expect("save");
        assert!(!dir.join("1.m3u8").exists());
        assert!(dir.join("2.m3u8").exists());
        assert!(dir.join("10.m3u8").is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_files() {
        let dir = temp_dir("missing");
        assert_eq!(load(&dir), Ok(None));
        std::fs::create_dir_all(&dir).expect("dir");
        assert_eq!(load(&dir), Ok(None));
        std::fs::write(
            dir.join(META_FILE),
            "version = 1\n[[playlist]]\nname = \"Gone\"\nfile = 9\n",
        )
        .expect("write");
        let saved = load(&dir).expect("load").expect("saved");
        assert_eq!(saved.playlists, [(meta("Gone", 9, Kind::Normal), vec![])]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_toml_is_an_error() {
        let dir = temp_dir("corrupt");
        std::fs::create_dir_all(&dir).expect("dir");
        let cases = [
            ("version = 1\n[[playlist]\nname = \"x\"\n", "line 2"),
            (
                "version = 1\n\n[[playlist]]\nname = \"x\"\nfile = \"one\"\n",
                "line 5",
            ),
            ("version = 1\n[[playlist]]\nname = \"x\"\n", "file"),
            ("active = 0\ncolumns_a = [{ key = \"title\" }]\n", "width"),
            ("version = 2\n", "unsupported version 2"),
            ("version = 1\nactive = 0\nactive = 1\n", "line 3"),
        ];
        for (text, needle) in cases {
            std::fs::write(dir.join(META_FILE), text).expect("write");
            let err = load(&dir).expect_err(text);
            assert!(err.contains(META_FILE), "{err}");
            assert!(err.contains(needle), "{err:?} lacks {needle:?}");
            assert!(!err.contains('\n'), "{err:?}");
        }
        std::fs::write(dir.join(META_FILE), b"version = 1\nname = \"\xff\"\n").expect("write");
        assert_eq!(load(&dir), Err("playlists.toml is not UTF-8".to_string()));
        // Turkish (§18); the file name stays.
        use crate::i18n::{format, text_in, Lang};
        assert_eq!(
            format(
                text_in(Lang::Tr, "playlist_io.corrupt_at"),
                &[("file", &META_FILE), ("line", &3), ("message", &"x")]
            ),
            "playlists.toml bozuk (satır 3): x"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hand_written_variants() {
        let dir = temp_dir("hand");
        std::fs::create_dir_all(&dir).expect("dir");
        let text = "\u{feff}# edited by hand\r\nactive = 7\r\nunknown = true\r\n\
                    [[columns_b]]\r\nkey = \"title\"\r\nwidth = 100\r\n\
                    [[playlist]]\r\nfile = 1\r\nkind = \"auto\"\r\n\
                    [playlist.sort]\r\nkey = \"album\"\r\n\
                    [[playlist]]\r\nname = \"Odd\"\r\nfile = 2\r\nkind = \"mystery\"\r\n\
                    [[playlist]]\r\nname = \"R\"\r\nfile = 3\r\nkind = \"radio\"\r\n\
                    [[playlist]]\r\nname = \"L\"\r\nfile = 4\r\nkind = \"library_selection\"\r\n";
        std::fs::write(dir.join(META_FILE), text).expect("write");
        std::fs::write(
            dir.join("2.m3u8"),
            "\u{feff}#EXTM3U\r\n#EXTINF:5,Song\r\nsub\\a.mp3\r\n",
        )
        .expect("write");
        let saved = load(&dir).expect("load").expect("saved");
        assert_eq!(saved.active, 3);
        assert_eq!(
            saved.columns,
            Columns {
                a: None,
                b: Some(vec![("title".into(), 100)]),
                c: None,
                custom: Vec::new(),
            }
        );
        let metas: Vec<&PlaylistMeta> = saved.playlists.iter().map(|(m, _)| m).collect();
        assert_eq!(
            metas,
            [
                &PlaylistMeta {
                    sort: Some(("album".into(), false)),
                    ..meta(
                        "",
                        1,
                        Kind::Auto {
                            query: String::new(),
                            sort: String::new()
                        }
                    )
                },
                &meta("Odd", 2, Kind::Normal),
                &meta("R", 3, Kind::Radio),
                &meta("L", 4, Kind::LibrarySelection),
            ]
        );
        // Relative locations resolve against the playlists folder.
        let location = dir.join("sub").join("a.mp3");
        assert_eq!(
            saved.playlists[1].1,
            [entry(&location.to_string_lossy(), "Song", 5)]
        );
        // A negative active index is clamped too.
        std::fs::write(dir.join(META_FILE), "active = -3\n").expect("write");
        assert_eq!(load(&dir), Ok(Some(Saved::default())));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn meta_file_format() {
        let dir = temp_dir("format");
        let metas = [
            PlaylistMeta {
                sort: Some(("tracknumber".into(), false)),
                ..meta("Default", 1, Kind::Normal)
            },
            meta(
                "New",
                2,
                Kind::Auto {
                    query: "rating >= 4".into(),
                    sort: String::new(),
                },
            ),
        ];
        let columns = Columns {
            a: Some(vec![("mark".into(), 20), ("title".into(), 120)]),
            b: Some(Vec::new()),
            c: None,
            custom: Vec::new(),
        };
        save(&dir, &metas, 1, &columns, &[]).expect("save");
        assert_eq!(
            std::fs::read_to_string(dir.join(META_FILE)).expect("read"),
            "version = 1\nactive = 1\ncolumns_a = [\n    { key = \"mark\", width = 20 },\n    \
             { key = \"title\", width = 120 },\n]\ncolumns_b = []\n\n[[playlist]]\n\
             name = \"Default\"\nfile = 1\nkind = \"normal\"\n\
             sort = { key = \"tracknumber\", descending = false }\n\n[[playlist]]\n\
             name = \"New\"\nfile = 2\nkind = \"auto\"\nquery = \"rating >= 4\"\nauto_sort = \"\"\n"
        );
        let saved = load(&dir).expect("load").expect("saved");
        assert_eq!(saved.columns, columns);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn toml_strings_survive_any_text() {
        let names = [
            "plain",
            "",
            "quote \" and 'single'",
            "back\\slash \\\\ \\u0041",
            "tab\tnewline\ncr\r",
            "\u{0}\u{1}\u{1f}\u{7f}\u{80}\u{9f}",
            "Türkçe İı Çç Şş Ğğ Öö Üü",
            "emoji 🎵 and 中文",
            "trailing \\",
            "\"\"\"triple\"\"\"",
            "'''",
            "# not a comment",
            "a = b",
        ];
        let metas: Vec<PlaylistMeta> = names
            .iter()
            .enumerate()
            .map(|(i, n)| PlaylistMeta {
                sort: Some((n.to_string(), i % 2 == 0)),
                ..meta(
                    n,
                    i as u32 + 1,
                    Kind::Auto {
                        query: n.to_string(),
                        sort: n.to_string(),
                    },
                )
            })
            .collect();
        let refs: Vec<&PlaylistMeta> = metas.iter().collect();
        let columns = Columns {
            a: Some(names.iter().map(|n| (n.to_string(), -1)).collect()),
            b: None,
            c: None,
            custom: Vec::new(),
        };
        let text = render_meta(&refs, 0, &columns);
        let parsed: MetaFile = toml::from_str(&text).expect("parse");
        let back: Vec<PlaylistMeta> = parsed
            .playlist
            .into_iter()
            .map(PlaylistDe::into_meta)
            .collect();
        assert_eq!(back, metas);
        let keys: Vec<String> = parsed
            .columns_a
            .expect("columns")
            .into_iter()
            .map(|c| c.key)
            .collect();
        assert_eq!(keys, names);
    }

    #[test]
    fn entries_for_tracks() {
        let tagged = TrackInfo {
            path: r"C:\Music\Northern Static\Low Tide Radio\01 Harbour Lights.flac".into(),
            artist: "Northern Static".into(),
            title: "Harbour Lights".into(),
            album: "Low Tide Radio".into(),
            duration_ms: 296_999,
            ..TrackInfo::default()
        };
        assert_eq!(
            entry_for(&tagged),
            entry(&tagged.path, "Northern Static - Harbour Lights", 296)
        );
        let no_artist = TrackInfo {
            artist: String::new(),
            ..tagged.clone()
        };
        assert_eq!(
            entry_for(&no_artist).title.as_deref(),
            Some("Harbour Lights")
        );
        let untagged = TrackInfo {
            path: r"C:\Music\x\Artist - Song.mp3".into(),
            artist: "Ignored".into(),
            duration_ms: 999,
            ..TrackInfo::default()
        };
        assert_eq!(
            entry_for(&untagged),
            entry(&untagged.path, "Artist - Song.mp3", 0)
        );
        let unknown_length = TrackInfo {
            duration_ms: 0,
            ..untagged.clone()
        };
        assert_eq!(entry_for(&unknown_length).duration_s, Some(-1));
        let stream = TrackInfo {
            path: "https://radio.example/live".into(),
            title: "Radio Paradise - Main Mix".into(),
            duration_ms: 5000,
            ..TrackInfo::default()
        };
        assert_eq!(
            entry_for(&stream),
            entry(&stream.path, "Radio Paradise - Main Mix", -1)
        );
    }

    #[test]
    fn stubs_for_entries() {
        let s = stub_track(&entry(
            r"C:\a\01 x.flac",
            "Northern Static - Harbour - Lights",
            296,
        ));
        assert_eq!(s.path, r"C:\a\01 x.flac");
        assert_eq!(
            (s.artist.as_str(), s.title.as_str()),
            ("Northern Static", "Harbour - Lights")
        );
        assert_eq!(s.duration_ms, 296_000);
        assert_eq!(s.subsong, 0);
        assert_eq!(s.album, "");
        let s = stub_track(&entry(r"C:\a\Artist - Song.mp3", "Artist - Song.mp3", 10));
        assert_eq!((s.artist.as_str(), s.title.as_str()), ("", ""));
        assert_eq!(s.display_title(), "Artist - Song");
        let s = stub_track(&entry(r"C:\a\b.mp3", "Just a title", -1));
        assert_eq!((s.artist.as_str(), s.title.as_str()), ("", "Just a title"));
        assert_eq!(s.duration_ms, 0);
        let s = stub_track(&entry("http://radio.example/s", "Radio X - Rock", -1));
        assert_eq!(
            (s.artist.as_str(), s.title.as_str()),
            ("", "Radio X - Rock")
        );
        let bare = Entry {
            location: r"C:\a\c.mp3".into(),
            ..Entry::default()
        };
        assert_eq!(
            stub_track(&bare),
            TrackInfo {
                path: r"C:\a\c.mp3".into(),
                ..TrackInfo::default()
            }
        );
        let s = stub_track(&entry(r"C:\a\d.mp3", "", 7));
        assert_eq!((s.title.as_str(), s.duration_ms), ("", 7000));
    }

    #[test]
    fn stubs_display_like_the_tracks() {
        let tracks = [
            TrackInfo {
                path: r"C:\Music\a.flac".into(),
                artist: "A".into(),
                title: "B - C".into(),
                duration_ms: 61_500,
                ..TrackInfo::default()
            },
            TrackInfo {
                path: r"C:\Music\Untagged Song.flac".into(),
                duration_ms: 1_000,
                ..TrackInfo::default()
            },
            TrackInfo {
                path: r"C:\Music\Only Title.flac".into(),
                title: "Only".into(),
                ..TrackInfo::default()
            },
        ];
        let entries: Vec<Entry> = tracks.iter().map(entry_for).collect();
        let text = write_m3u8(&entries, None, false);
        let read = parse_m3u(&text, Some(Path::new(r"C:\Data\playlists")));
        assert_eq!(read, entries);
        for (t, e) in tracks.iter().zip(&read) {
            let s = stub_track(e);
            assert_eq!(s.path, t.path);
            assert_eq!(s.artist, t.artist);
            assert_eq!(s.display_title(), t.display_title());
            assert_eq!(s.duration_ms / 1000, t.duration_ms / 1000);
            // Writing the stub again gives the same entry.
            assert_eq!(&entry_for(&s), e);
        }
    }

    #[test]
    fn cue_tracks_keep_number_and_region() {
        let tracks = [
            TrackInfo {
                path: r"C:\Music\Album\image.flac".into(),
                subsong: 2,
                artist: "A".into(),
                title: "Second".into(),
                start_ms: 296_000,
                end_ms: Some(517_493),
                duration_ms: 221_493,
                ..TrackInfo::default()
            },
            TrackInfo {
                path: r"C:\Music\Album\image.flac".into(),
                subsong: 3,
                title: "Last".into(),
                start_ms: 517_493,
                duration_ms: 60_000,
                ..TrackInfo::default()
            },
        ];
        let entries: Vec<Entry> = tracks.iter().map(entry_for).collect();
        assert_eq!(
            (entries[0].subsong, entries[0].start_ms, entries[0].end_ms),
            (2, 296_000, Some(517_493))
        );
        let text = write_m3u8(&entries, None, false);
        assert!(
            text.contains("#EXTLOREM-REGION:296000,517493\r\nC:\\Music\\Album\\image.flac#2\r\n")
        );
        let read = parse_m3u(&text, Some(Path::new(r"C:\Data\playlists")));
        assert_eq!(read, entries);
        let stub = stub_track(&read[0]);
        assert_eq!(
            (stub.key(), stub.start_ms, stub.end_ms, stub.duration_ms),
            (
                r"C:\Music\Album\image.flac#2".to_string(),
                296_000,
                Some(517_493),
                221_493
            )
        );
        assert_eq!((stub.artist.as_str(), stub.title.as_str()), ("A", "Second"));
        let last = stub_track(&read[1]);
        assert_eq!(
            (last.subsong, last.start_ms, last.end_ms, last.duration_ms),
            (3, 517_493, None, 60_000)
        );
        assert_eq!(entry_for(&last), read[1]);
    }

    #[test]
    fn file_ids() {
        assert_eq!(next_file_id(&[]), 1);
        assert_eq!(next_file_id(&[1, 2, 3]), 4);
        assert_eq!(next_file_id(&[3, 2]), 1);
        assert_eq!(next_file_id(&[1, 3]), 2);
        assert_eq!(next_file_id(&[0, 1, 1, 2]), 3);
        assert_eq!(next_file_id(&[5, 1, 4, 2]), 3);
        assert_eq!(playlist_file_number("12.m3u8"), Some(12));
        assert_eq!(playlist_file_number("12.M3u8"), Some(12));
        assert_eq!(playlist_file_number("012.m3u8"), None);
        assert_eq!(playlist_file_number("99999999999.m3u8"), None);
        assert_eq!(playlist_file_number("a1.m3u8"), None);
        assert_eq!(playlist_file_number("1.m3u"), None);
        assert_eq!(playlist_file_number("1.m3u8.tmp"), None);
    }

    #[test]
    fn meta_from_playlist() {
        let mut p = Playlist::new("Mine");
        p.file_id = 4;
        p.sort = Some(("album".into(), true));
        p.kind = Kind::Radio;
        assert_eq!(
            PlaylistMeta::from(&p),
            PlaylistMeta {
                name: "Mine".into(),
                file_id: 4,
                kind: Kind::Radio,
                sort: Some(("album".into(), true)),
                created: 0,
            }
        );
        assert!(!is_persistent(&p.kind));
        assert!(is_persistent(&Kind::Normal));
        assert!(!is_persistent(&Kind::LibrarySelection));
    }

    #[test]
    fn creation_time_is_kept_when_known() {
        // Faz 40: `created` only for a known time; a negative one reads as unknown.
        let metas = [
            PlaylistMeta {
                created: 1_765_700_000,
                ..meta("Made", 1, Kind::Normal)
            },
            meta("Old", 2, Kind::Normal),
        ];
        let refs: Vec<&PlaylistMeta> = metas.iter().collect();
        let text = render_meta(&refs, 0, &Columns::default());
        assert_eq!(text.matches("created = ").count(), 1, "{text}");
        assert!(text.contains("created = 1765700000"), "{text}");
        let parsed: MetaFile = toml::from_str(&text).expect("parse");
        let back: Vec<PlaylistMeta> = parsed
            .playlist
            .into_iter()
            .map(PlaylistDe::into_meta)
            .collect();
        assert_eq!(back, metas);
        let odd: MetaFile =
            toml::from_str("[[playlist]]\nfile = 1\ncreated = -5\n").expect("parse");
        let back: Vec<PlaylistMeta> = odd
            .playlist
            .into_iter()
            .map(PlaylistDe::into_meta)
            .collect();
        assert_eq!(back.first().map(|m| m.created), Some(0));
        let mut p = Playlist::new("P");
        p.created = 42;
        assert_eq!(PlaylistMeta::from(&p).created, 42);
    }

    #[test]
    fn custom_columns_are_written_and_read_leniently() {
        let dir = temp_dir("custom-columns");
        let columns = Columns {
            a: Some(vec![("title".into(), 120), ("custom:1".into(), 90)]),
            b: None,
            c: None,
            custom: vec![CustomColumnDef {
                id: 1,
                name: "Year".into(),
                template: "{date:year}".into(),
                align: ColumnAlign::Right,
            }],
        };
        save(&dir, &[meta("Default", 1, Kind::Normal)], 0, &columns, &[]).expect("save");
        let text = std::fs::read_to_string(dir.join(META_FILE)).expect("read");
        assert!(
            text.contains(
                "\n[[custom_column]]\nid = 1\nname = \"Year\"\n\
                 template = \"{date:year}\"\nalign = \"right\"\n\n[[playlist]]\n"
            ),
            "{text}"
        );
        assert_eq!(load(&dir).expect("load").expect("saved").columns, columns);

        // Broken entries are skipped instead of failing the whole file.
        std::fs::write(
            dir.join(META_FILE),
            "version = 1\n\
             [[custom_column]]\nid = \"seven\"\nname = \"Bad id\"\ntemplate = \"x\"\n\
             [[custom_column]]\nid = 3\nname = \" Disc \"\ntemplate = \"{discnumber}\"\nalign = \"middle\"\n\
             [[custom_column]]\nid = 3\nname = \"Duplicate\"\ntemplate = \"x\"\n\
             [[custom_column]]\nid = 4\nname = \"No template\"\n\
             [[custom_column]]\nid = -1\nname = \"Negative\"\ntemplate = \"x\"\n\
             [[playlist]]\nname = \"Default\"\nfile = 1\n",
        )
        .expect("write");
        let saved = load(&dir).expect("load").expect("saved");
        assert_eq!(
            saved.columns.custom,
            vec![CustomColumnDef {
                id: 3,
                name: "Disc".into(),
                template: "{discnumber}".into(),
                align: ColumnAlign::Left,
            }]
        );
        std::fs::write(dir.join(META_FILE), "version = 1\ncustom_column = 5\n").expect("write");
        let saved = load(&dir).expect("load").expect("saved");
        assert!(saved.columns.custom.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

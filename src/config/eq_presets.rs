//! User equalizer presets (README §8.1 "Ekolayzer", §17.1 `eq\`): one TOML
//! file per preset in the data folder's `eq\`:
//!
//! ```toml
//! name = "Late night"
//! preamp_db = -3.0
//! bands_db = [2.5, 2.0, 1.0, 0.0, -1.0, -1.5, 0.0, 1.0, 2.0, 3.0]
//! ```
//!
//! * `bands_db` (ten numbers in the order of `audio::dsp::eq::BANDS_HZ`) is
//!   required, `preamp_db` defaults to 0 dB and `name` to the file name.
//!   Values outside ±12 dB are clamped (and reported).
//! * A file that cannot be read or parsed is skipped and reported; nothing here
//!   panics.
//! * Names compare like the rest of the application ([`fold`]: case-insensitive,
//!   Turkish `I/ı/İ/i` equal). The built-in presets and the Equalizer window's
//!   [`CUSTOM`] label are reserved: saving refuses those names and loading skips
//!   files that use them, so a user preset never shadows a built-in one.
//! * The file name comes from the preset name (characters Windows forbids become
//!   `_`, device names such as `CON` get a `_` prefix, `(2)`… on a clash); the
//!   name inside the file is the real one.

use super::file;
use crate::audio::dsp::eq::{builtin_presets, Preset, BAND_COUNT, MAX_GAIN_DB};
use crate::t;
use crate::util::text::{fold, natural_cmp};
use std::io;
use std::path::{Path, PathBuf};
use toml::{Table, Value};

/// What the Equalizer window shows while the sliders match no preset; reserved
/// like the built-in names.
pub const CUSTOM: &str = "Custom";
/// Longest preset name (characters); longer names are cut.
pub const MAX_NAME_CHARS: usize = 64;
/// Preset files larger than this are not read (a preset is a few hundred bytes).
const MAX_FILE_BYTES: u64 = 64 * 1024;
const EXT: &str = "toml";
/// Two gains closer than this (dB) are equal when presets are matched.
const MATCH_EPSILON: f32 = 0.01;

/// The user presets of a folder.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Loaded {
    /// Valid presets in natural name order.
    pub presets: Vec<Preset>,
    /// One line per skipped file or changed value (`file.toml: reason`).
    pub problems: Vec<String>,
}

/// Reads every `*.toml` preset in `dir` (a missing folder has none).
pub fn load(dir: &Path) -> Loaded {
    let mut out = Loaded::default();
    let files = match preset_files(dir) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return out,
        Err(e) => {
            out.problems.push(format!(
                "{}: {}",
                file::display_name(dir, "eq"),
                read_reason(&e)
            ));
            return out;
        }
    };
    for path in files {
        let name = file::display_name(&path, "preset");
        let parsed = read_preset(&path).and_then(|(p, notes)| {
            if is_reserved(&p.name) {
                Err(t!("config_load.preset_reserved", name = p.name))
            } else if out.presets.iter().any(|q| same_name(&q.name, &p.name)) {
                Err(t!("config_load.preset_duplicate", name = p.name))
            } else {
                Ok((p, notes))
            }
        });
        match parsed {
            Ok((p, notes)) => {
                out.problems
                    .extend(notes.into_iter().map(|n| format!("{name}: {n}")));
                out.presets.push(p);
            }
            Err(e) => out.problems.push(format!("{name}: {e}")),
        }
    }
    out.presets.sort_by(|a, b| natural_cmp(&a.name, &b.name));
    out
}

/// Writes `preset` to `dir` (created when missing) and returns the file. A file
/// that already holds a preset of the same name is replaced; otherwise the file
/// is named after the preset. The name is cleaned ([`clean_name`]) and gains are
/// clamped to ±12 dB. Errors (in the interface language, §18): `empty name`, a
/// reserved name, or a short I/O reason (`access denied`, `disk full`, …).
pub fn save(dir: &Path, preset: &Preset) -> Result<PathBuf, String> {
    let name = clean_name(&preset.name);
    if name.is_empty() {
        return Err(t!("config_load.preset_empty_name").to_string());
    }
    if is_reserved(&name) {
        return Err(t!("config_load.preset_reserved", name = name));
    }
    let p = Preset {
        name,
        preamp_db: clamp_gain(preset.preamp_db),
        bands_db: preset.bands_db.map(clamp_gain),
    };
    std::fs::create_dir_all(dir).map_err(|e| io_reason(&e).to_string())?;
    let path = match files_named(dir, &p.name).into_iter().next() {
        Some(existing) => existing,
        None => free_path(dir, &p.name),
    };
    file::write_atomic(&path, &to_toml(&p)).map_err(|e| io_reason(&e).to_string())?;
    Ok(path)
}

/// Removes the user preset `name` (every file holding it). `Ok(false)` when
/// there is none; built-in presets cannot be removed.
pub fn delete(dir: &Path, name: &str) -> Result<bool, String> {
    if is_reserved(name) {
        return Err(t!("config_load.preset_reserved", name = clean_name(name)));
    }
    let mut removed = false;
    for path in files_named(dir, name) {
        std::fs::remove_file(&path).map_err(|e| io_reason(&e).to_string())?;
        removed = true;
    }
    Ok(removed)
}

/// The built-in presets followed by the user presets (reserved and repeated
/// names dropped), as the preset list shows them.
pub fn merged(user: &[Preset]) -> Vec<Preset> {
    let mut all = builtin_presets();
    let builtin = all.len();
    for p in user {
        if is_reserved(&p.name) || all[builtin..].iter().any(|q| same_name(&q.name, &p.name)) {
            continue;
        }
        all.push(p.clone());
    }
    all
}

/// Index of the preset whose gains equal `preamp_db` / `bands_db`: `preferred`
/// (by name) when it matches, else the first match.
pub fn find_matching(
    presets: &[Preset],
    preamp_db: f32,
    bands_db: &[f32; BAND_COUNT],
    preferred: &str,
) -> Option<usize> {
    let matches = |p: &Preset| gains_match(p, preamp_db, bands_db);
    if !preferred.is_empty() {
        if let Some(i) = presets
            .iter()
            .position(|p| same_name(&p.name, preferred) && matches(p))
        {
            return Some(i);
        }
    }
    presets.iter().position(matches)
}

/// The gains of `p` equal the given ones (within 0.01 dB).
pub fn gains_match(p: &Preset, preamp_db: f32, bands_db: &[f32; BAND_COUNT]) -> bool {
    let near = |a: f32, b: f32| (a - b).abs() <= MATCH_EPSILON;
    near(p.preamp_db, preamp_db)
        && p.bands_db
            .iter()
            .zip(bands_db.iter())
            .all(|(&a, &b)| near(a, b))
}

/// A preset name as stored: control characters become spaces, runs of white
/// space one space, no spaces at the ends, at most [`MAX_NAME_CHARS`] characters.
pub fn clean_name(name: &str) -> String {
    let spaced: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let joined = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = joined.chars().take(MAX_NAME_CHARS).collect();
    cut.trim_end().to_string()
}

/// True for a built-in preset name and [`CUSTOM`] (any case).
pub fn is_reserved(name: &str) -> bool {
    let key = fold(&clean_name(name));
    key == fold(CUSTOM) || builtin_presets().iter().any(|p| fold(&p.name) == key)
}

/// Two preset names are the same preset (cleaned, case-insensitive).
pub fn same_name(a: &str, b: &str) -> bool {
    fold(&clean_name(a)) == fold(&clean_name(b))
}

/// File name (without folder) for a preset called `name`: characters Windows
/// forbids (`< > : " / \ | ? *`, control characters) become `_`, trailing dots
/// and spaces are dropped, device names get a `_` prefix; `preset.toml` when
/// nothing is left.
pub fn file_name_for(name: &str) -> String {
    let replaced: String = clean_name(name)
        .chars()
        .map(|c| if is_forbidden(c) { '_' } else { c })
        .collect();
    let mut stem = replaced.trim_end_matches(['.', ' ']).to_string();
    if stem.is_empty() {
        stem = "preset".to_string();
    }
    if is_device_name(&stem) {
        stem.insert(0, '_');
    }
    format!("{stem}.{EXT}")
}

/// The TOML text of a preset file.
pub fn to_toml(p: &Preset) -> String {
    let bands: Vec<String> = p.bands_db.iter().map(|&g| number(g)).collect();
    format!(
        "# Lorem equalizer preset\nname = {}\npreamp_db = {}\nbands_db = [{}]\n",
        Value::String(clean_name(&p.name)),
        number(p.preamp_db),
        bands.join(", ")
    )
}

/// Parses a preset file. `stem` names the preset when the file has no `name`.
/// Returns the preset and notes about clamped values; an error for anything
/// that makes the file unusable (in the interface language; keys stay).
pub fn parse(bytes: &[u8], stem: &str) -> Result<(Preset, Vec<String>), String> {
    let doc = file::parse(bytes).ok_or_else(|| t!("config_load.preset_not_toml").to_string())?;
    let name = match doc.get("name") {
        None => clean_name(stem),
        Some(Value::String(s)) => match clean_name(s) {
            n if n.is_empty() => clean_name(stem),
            n => n,
        },
        Some(_) => return Err(t!("config_load.preset_name_not_text").to_string()),
    };
    if name.is_empty() {
        return Err(t!("config_load.preset_no_name").to_string());
    }
    let mut clamped = false;
    let preamp_db = match doc.get("preamp_db") {
        None => 0.0,
        Some(v) => gain_value(v, &mut clamped)
            .ok_or_else(|| t!("config_load.preset_preamp_not_number").to_string())?,
    };
    let bands_db = bands_value(&doc, &mut clamped)?;
    let notes = if clamped {
        vec![t!("config_load.preset_clamped", max = MAX_GAIN_DB)]
    } else {
        Vec::new()
    };
    Ok((
        Preset {
            name,
            preamp_db,
            bands_db,
        },
        notes,
    ))
}

fn bands_value(doc: &Table, clamped: &mut bool) -> Result<[f32; BAND_COUNT], String> {
    let values = match doc.get("bands_db") {
        None => return Err(t!("config_load.preset_bands_missing").to_string()),
        Some(Value::Array(a)) => a,
        Some(_) => return Err(not_a_band_list()),
    };
    if values.len() != BAND_COUNT {
        return Err(t!(
            "config_load.preset_bands_count",
            got = values.len(),
            expected = BAND_COUNT
        ));
    }
    let mut bands = [0.0f32; BAND_COUNT];
    for (b, v) in bands.iter_mut().zip(values) {
        *b = gain_value(v, clamped).ok_or_else(not_a_band_list)?;
    }
    Ok(bands)
}

fn not_a_band_list() -> String {
    t!("config_load.preset_bands_not_list", count = BAND_COUNT)
}

/// A finite number clamped to ±12 dB; `None` for anything else.
fn gain_value(v: &Value, clamped: &mut bool) -> Option<f32> {
    let x = match *v {
        Value::Integer(i) => i as f64,
        Value::Float(f) if f.is_finite() => f,
        _ => return None,
    };
    let max = f64::from(MAX_GAIN_DB);
    let c = x.clamp(-max, max);
    *clamped |= c != x;
    Some(normalize(c as f32))
}

fn clamp_gain(db: f32) -> f32 {
    if db.is_finite() {
        normalize(db.clamp(-MAX_GAIN_DB, MAX_GAIN_DB))
    } else {
        0.0
    }
}

/// `-0.0` → `0.0`.
fn normalize(v: f32) -> f32 {
    if v == 0.0 {
        0.0
    } else {
        v
    }
}

/// Shortest decimal form of `v` with a fraction (`-2.9`, `3.0`).
fn number(v: f32) -> String {
    format!("{:?}", clamp_gain(v))
}

fn read_preset(path: &Path) -> Result<(Preset, Vec<String>), String> {
    let meta = std::fs::metadata(path).map_err(|e| read_reason(&e).to_string())?;
    if meta.len() > MAX_FILE_BYTES {
        return Err(t!("config_load.preset_file_too_large").to_string());
    }
    let bytes = std::fs::read(path).map_err(|e| read_reason(&e).to_string())?;
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    parse(&bytes, &stem)
}

/// The `*.toml` files of `dir` in natural file name order.
fn preset_files(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.is_file()
                && p.extension()
                    .is_some_and(|x| x.to_string_lossy().eq_ignore_ascii_case(EXT))
        })
        .collect();
    files.sort_by(|a, b| {
        natural_cmp(
            &a.file_name().unwrap_or_default().to_string_lossy(),
            &b.file_name().unwrap_or_default().to_string_lossy(),
        )
    });
    Ok(files)
}

/// Files of `dir` whose (readable) preset is called `name`.
fn files_named(dir: &Path, name: &str) -> Vec<PathBuf> {
    preset_files(dir)
        .unwrap_or_default()
        .into_iter()
        .filter(|p| read_preset(p).is_ok_and(|(q, _)| same_name(&q.name, name)))
        .collect()
}

/// `<name>.toml`, or `<name> (2).toml`… when that file exists (whatever it holds).
fn free_path(dir: &Path, name: &str) -> PathBuf {
    let first = file_name_for(name);
    let stem = first.trim_end_matches(&format!(".{EXT}")).to_string();
    let mut path = dir.join(&first);
    let mut k = 2u32;
    while path.exists() && k < 10_000 {
        path = dir.join(format!("{stem} ({k}).{EXT}"));
        k += 1;
    }
    path
}

fn is_forbidden(c: char) -> bool {
    c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
}

fn is_device_name(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    let base = upper.split('.').next().unwrap_or_default().trim_end();
    matches!(base, "CON" | "PRN" | "AUX" | "NUL")
        || (base.len() == 4
            && (base.starts_with("COM") || base.starts_with("LPT"))
            && base.as_bytes()[3].is_ascii_digit()
            && base.as_bytes()[3] != b'0')
}

/// Why a preset file cannot be read, in the interface language (§18).
fn read_reason(e: &io::Error) -> &'static str {
    match e.kind() {
        io::ErrorKind::NotFound => t!("error.file_not_found"),
        io::ErrorKind::PermissionDenied => t!("config_load.access_denied"),
        _ => match e.raw_os_error() {
            Some(32 | 33) => t!("config_load.file_in_use"),
            _ => t!("config_load.read_error"),
        },
    }
}

/// Why a preset cannot be written or removed, in the interface language.
fn io_reason(e: &io::Error) -> &'static str {
    match e.raw_os_error() {
        Some(32 | 33) => return t!("config_load.file_in_use"),
        Some(39 | 112) => return t!("config_load.disk_full"),
        Some(19) => return t!("config_load.read_only_drive"),
        Some(3) => return t!("config_load.folder_not_found"),
        _ => {}
    }
    match e.kind() {
        io::ErrorKind::PermissionDenied => t!("config_load.access_denied"),
        io::ErrorKind::ReadOnlyFilesystem => t!("config_load.read_only_drive"),
        io::ErrorKind::NotFound => t!("config_load.folder_not_found"),
        io::ErrorKind::StorageFull => t!("config_load.disk_full"),
        _ => t!("config_load.write_error"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::file::TempDir;

    fn preset(name: &str, preamp_db: f32, first: f32) -> Preset {
        let mut bands_db = [0.0; BAND_COUNT];
        bands_db[0] = first;
        bands_db[9] = -first;
        Preset {
            name: name.to_string(),
            preamp_db,
            bands_db,
        }
    }

    fn dir_of(t: &TempDir) -> PathBuf {
        t.path("eq")
    }

    #[test]
    fn round_trip_through_a_file() {
        let t = TempDir::new("eq-round-trip");
        let dir = dir_of(&t);
        let p = Preset {
            name: "Late \"night\" \\ mix".to_string(),
            preamp_db: -2.9,
            bands_db: [2.5, 2.0, 1.0, 0.0, -1.0, -1.5, 0.0, 1.0, 2.0, 11.5],
        };
        let path = save(&dir, &p).expect("save");
        assert_eq!(path, dir.join("Late _night_ _ mix.toml"));
        let text = std::fs::read_to_string(&path).expect("read");
        assert!(text.contains("preamp_db = -2.9\n"), "{text}");
        assert!(
            text.contains("bands_db = [2.5, 2.0, 1.0, 0.0, -1.0, -1.5, 0.0, 1.0, 2.0, 11.5]"),
            "{text}"
        );
        let loaded = load(&dir);
        assert_eq!(loaded.problems, Vec::<String>::new());
        assert_eq!(loaded.presets, vec![p]);
    }

    #[test]
    fn saving_the_same_name_replaces_the_file() {
        let t = TempDir::new("eq-replace");
        let dir = dir_of(&t);
        let first = save(&dir, &preset("Rock/Pop", 0.0, 3.0)).expect("save");
        assert_eq!(first, dir.join("Rock_Pop.toml"));
        // Another case, cleaned spacing: still the same preset and file.
        let again = save(&dir, &preset("  rock/pop ", -1.0, 6.0)).expect("save");
        assert_eq!(again, first);
        let loaded = load(&dir);
        assert_eq!(loaded.presets.len(), 1);
        assert_eq!(loaded.presets[0].name, "rock/pop");
        assert_eq!(loaded.presets[0].preamp_db, -1.0);
        // A different preset whose file name would clash gets its own file.
        let other = save(&dir, &preset("Rock_Pop", 0.0, 1.0)).expect("save");
        assert_eq!(other, dir.join("Rock_Pop (2).toml"));
        let names: Vec<String> = load(&dir).presets.into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["rock/pop", "Rock_Pop"]);
    }

    #[test]
    fn reserved_and_empty_names_are_refused() {
        let t = TempDir::new("eq-reserved");
        let dir = dir_of(&t);
        for name in [
            "Flat",
            "bass BOOST",
            " Treble  boost ",
            "VOCAL",
            "custom",
            "\t",
        ] {
            assert!(save(&dir, &preset(name, 0.0, 1.0)).is_err(), "{name:?}");
        }
        assert!(is_reserved("FLAT") && is_reserved("Custom") && !is_reserved("Flat 2"));
        assert!(delete(&dir, "Flat").is_err());
        assert!(!dir.exists() || load(&dir).presets.is_empty());
    }

    #[test]
    fn delete_removes_the_preset() {
        let t = TempDir::new("eq-delete");
        let dir = dir_of(&t);
        save(&dir, &preset("Mine", 0.0, 2.0)).expect("save");
        save(&dir, &preset("Other", 0.0, 4.0)).expect("save");
        assert_eq!(delete(&dir, "MINE"), Ok(true));
        assert_eq!(delete(&dir, "Mine"), Ok(false));
        let names: Vec<String> = load(&dir).presets.into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["Other"]);
        assert_eq!(delete(&t.path("missing"), "Other"), Ok(false));
    }

    #[test]
    fn corrupt_files_are_skipped_and_reported() {
        let t = TempDir::new("eq-corrupt");
        let dir = dir_of(&t);
        std::fs::create_dir_all(&dir).expect("dir");
        let write = |name: &str, text: &[u8]| std::fs::write(dir.join(name), text).expect("write");
        write("a broken.toml", b"name = \"Broken\nbands_db = [");
        write("b binary.toml", b"\xFF\xFE\x00garbage");
        write("c short.toml", b"bands_db = [1, 2, 3]\n");
        write("d missing.toml", b"name = \"No bands\"\n");
        write(
            "e text.toml",
            b"bands_db = [1, 2, 3, 4, 5, 6, 7, 8, 9, 'x']\n",
        );
        write(
            "f nan.toml",
            b"bands_db = [nan, 0, 0, 0, 0, 0, 0, 0, 0, 0]\n",
        );
        write(
            "g flat.toml",
            b"name = 'flat'\nbands_db = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0]\n",
        );
        write(
            "h name.toml",
            b"name = 5\nbands_db = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0]\n",
        );
        // Valid: no name (the file name is used), integers, out of range values.
        write(
            "Loud.toml",
            b"preamp_db = -20\nbands_db = [13, 1, 2, 3, 4, 5, 6, 7, 8, -12.5]\n",
        );
        write(
            "z copy.toml",
            b"name = \"LOUD\"\nbands_db = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0]\n",
        );
        write("notes.txt", b"not a preset");
        std::fs::create_dir_all(dir.join("sub.toml")).expect("subfolder");
        let loaded = load(&dir);
        assert_eq!(loaded.presets.len(), 1, "{:?}", loaded.presets);
        let loud = &loaded.presets[0];
        assert_eq!(loud.name, "Loud");
        assert_eq!(loud.preamp_db, -12.0);
        assert_eq!(
            loud.bands_db,
            [12.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0, -12.0]
        );
        let p = &loaded.problems;
        let has = |file: &str, what: &str| {
            p.iter()
                .any(|l| l.starts_with(&format!("{file}:")) && l.contains(what))
        };
        assert!(has("a broken.toml", "not a valid TOML file"), "{p:?}");
        assert!(has("b binary.toml", "not a valid TOML file"), "{p:?}");
        assert!(has("c short.toml", "3 values, expected 10"), "{p:?}");
        assert!(has("d missing.toml", "bands_db is missing"), "{p:?}");
        assert!(has("e text.toml", "list of 10 numbers"), "{p:?}");
        assert!(has("f nan.toml", "list of 10 numbers"), "{p:?}");
        assert!(has("g flat.toml", "built-in preset name"), "{p:?}");
        assert!(has("h name.toml", "name must be text"), "{p:?}");
        assert!(has("Loud.toml", "clamped"), "{p:?}");
        // "Loud" comes first in file name order; "LOUD" repeats it.
        assert!(has("z copy.toml", "already has the preset"), "{p:?}");
        assert_eq!(p.len(), 10, "{p:?}");
        // A corrupt file keeps its name: saving next to it picks another file.
        let saved = save(&dir, &preset("a broken", 0.0, 1.0)).expect("save");
        assert_eq!(saved, dir.join("a broken (2).toml"));
        assert!(std::fs::read(dir.join("a broken.toml"))
            .expect("kept")
            .starts_with(b"name = \"Broken"));
    }

    #[test]
    fn missing_folder_has_no_presets() {
        let t = TempDir::new("eq-missing");
        assert_eq!(load(&t.path("nothing-here")), Loaded::default());
        // A file where the folder should be: no presets, at most one note.
        let plain = t.path("plain.toml");
        std::fs::write(&plain, b"bands_db = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0]").expect("write");
        let loaded = load(&plain);
        assert!(loaded.presets.is_empty());
        assert!(
            loaded.problems.len() <= 1
                && loaded
                    .problems
                    .iter()
                    .all(|p| p.starts_with("plain.toml: ")),
            "{:?}",
            loaded.problems
        );
    }

    #[test]
    fn huge_files_are_not_read() {
        let t = TempDir::new("eq-huge");
        let dir = dir_of(&t);
        std::fs::create_dir_all(&dir).expect("dir");
        let mut text = b"bands_db = [0, 0, 0, 0, 0, 0, 0, 0, 0, 1]\n".to_vec();
        text.extend(vec![b'#'; 70 * 1024]);
        std::fs::write(dir.join("Big.toml"), text).expect("write");
        let loaded = load(&dir);
        assert!(loaded.presets.is_empty());
        assert_eq!(loaded.problems, ["Big.toml: file too large"]);
    }

    #[test]
    fn names_and_file_names() {
        assert_eq!(clean_name("  a \t b\u{1}c  "), "a b c");
        assert_eq!(clean_name(&"x".repeat(80)).chars().count(), MAX_NAME_CHARS);
        assert!(same_name("IŞIK", "ışık") && same_name(" A  b", "a B"));
        assert!(!same_name("A", "B"));
        assert_eq!(file_name_for("AC/DC: Live?"), "AC_DC_ Live_.toml");
        assert_eq!(file_name_for("Vol. 2..."), "Vol. 2.toml");
        assert_eq!(file_name_for("con"), "_con.toml");
        assert_eq!(file_name_for("COM1"), "_COM1.toml");
        assert_eq!(file_name_for("COM0"), "COM0.toml");
        assert_eq!(file_name_for("..."), "preset.toml");
        assert_eq!(file_name_for("Işık"), "Işık.toml");
    }

    #[test]
    fn parse_defaults_and_errors() {
        let (p, notes) =
            parse(b"bands_db = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0]", "Stem name").expect("parse");
        assert_eq!((p.name.as_str(), p.preamp_db), ("Stem name", 0.0));
        assert!(notes.is_empty());
        let (p, _) = parse(
            b"name = ''\npreamp_db = 1.5\nbands_db = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0]",
            "Fallback",
        )
        .expect("parse");
        assert_eq!((p.name.as_str(), p.preamp_db), ("Fallback", 1.5));
        assert!(parse(
            b"preamp_db = 'loud'\nbands_db = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0]",
            "x"
        )
        .is_err());
        assert!(parse(b"bands_db = 3", "x").is_err());
        assert!(parse(b"bands_db = [0, 0, 0, 0, 0, 0, 0, 0, 0, 0]", "").is_err());
        // The written text parses back to the same preset.
        let src = preset("Ünïcode \u{2014} 1", -0.5, 0.25);
        let (back, _) = parse(to_toml(&src).as_bytes(), "ignored").expect("parse");
        assert_eq!(back, src);
    }

    #[test]
    fn merged_list_and_matching() {
        let user = vec![
            preset("Mine", 0.0, 3.0),
            preset("flat", 0.0, 0.0),
            preset("MINE", 1.0, 1.0),
            preset("Zero copy", 0.0, 0.0),
        ];
        let all = merged(&user);
        let names: Vec<&str> = all.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Flat",
                "Bass boost",
                "Treble boost",
                "Vocal",
                "Mine",
                "Zero copy"
            ]
        );
        let flat = [0.0; BAND_COUNT];
        // Two presets have flat gains: the preferred one wins, else the first.
        assert_eq!(find_matching(&all, 0.0, &flat, ""), Some(0));
        assert_eq!(find_matching(&all, 0.0, &flat, "zero COPY"), Some(5));
        assert_eq!(find_matching(&all, 0.0, &flat, "Mine"), Some(0));
        let mine = all[4].bands_db;
        assert_eq!(find_matching(&all, 0.0, &mine, ""), Some(4));
        assert_eq!(find_matching(&all, 0.004, &mine, ""), Some(4));
        assert_eq!(find_matching(&all, 0.5, &mine, "Mine"), None);
        let bass = builtin_presets()[1].clone();
        assert_eq!(
            find_matching(&all, bass.preamp_db, &bass.bands_db, ""),
            Some(1)
        );
    }
}

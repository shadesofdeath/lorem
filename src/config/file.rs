//! File helpers shared by `config.toml` and `state.toml`: reading, atomic
//! writing and per-key validation of parsed TOML documents.

use serde::de::DeserializeOwned;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use toml::{Table, Value};

/// Reads a whole file; `Ok(None)` when it does not exist.
pub(super) fn read(path: &Path) -> io::Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Parses a TOML document; `None` when it is not UTF-8 or not valid TOML.
/// A leading BOM is accepted.
pub(super) fn parse(bytes: &[u8]) -> Option<Table> {
    let text = std::str::from_utf8(bytes).ok()?;
    toml::from_str(text).ok()
}

/// `path` with `suffix` appended to its file name (`config.toml` → `config.toml.bak`).
pub(super) fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

/// The file name of `path` for messages (`fallback` when it has none).
pub(super) fn display_name(path: &Path, fallback: &str) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| fallback.to_owned())
}

/// Writes `text` to `path` atomically: the bytes go to `<name>.tmp` in the
/// same folder, are flushed to disk, then the temporary file is renamed over
/// `path` — a crash leaves the old or the new file, never a partial one.
/// Creates the folder when it is missing.
pub(super) fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = with_suffix(path, ".tmp");
    let result = write_synced(&tmp, text.as_bytes()).and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn write_synced(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = std::fs::File::create(path)?;
    file.write_all(bytes)?;
    file.sync_all()
}

/// Removes every value of `doc` that `T` cannot deserialize, so that the rest
/// always deserializes. Each `section.key` is tried on its own with every
/// other key at its default (`T` must use `#[serde(default)]`), which pins a
/// failure on the exact key. `rejected(section, key, value)` is called for
/// each removed value; `key` is `None` for a top-level value that is not a
/// table.
pub(super) fn drop_invalid<T: DeserializeOwned>(
    doc: &mut Table,
    mut rejected: impl FnMut(&str, Option<&str>, &Value),
) {
    if T::deserialize(Value::Table(doc.clone())).is_ok() {
        return;
    }
    let names: Vec<String> = doc.keys().cloned().collect();
    for name in names {
        let Some(item) = doc.get_mut(&name) else {
            continue;
        };
        if let Value::Table(section) = item {
            let keys: Vec<String> = section.keys().cloned().collect();
            for key in keys {
                let Some(value) = section.get(&key) else {
                    continue;
                };
                let mut probe = Table::new();
                probe.insert(key.clone(), value.clone());
                if !accepts::<T>(&name, Value::Table(probe)) {
                    rejected(&name, Some(&key), value);
                    section.remove(&key);
                }
            }
        } else if !accepts::<T>(&name, item.clone()) {
            rejected(&name, None, item);
            doc.remove(&name);
        }
    }
}

/// Whether `T` deserializes from a document holding only `name = value`.
fn accepts<T: DeserializeOwned>(name: &str, value: Value) -> bool {
    let mut doc = Table::new();
    doc.insert(name.to_owned(), value);
    T::deserialize(Value::Table(doc)).is_ok()
}

/// A fresh folder under `%TEMP%` for one test, removed on drop.
#[cfg(test)]
pub(super) struct TempDir(PathBuf);

#[cfg(test)]
impl TempDir {
    pub(super) fn new(name: &str) -> TempDir {
        let dir = std::env::temp_dir().join(format!("lorem-config-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        TempDir(dir)
    }

    pub(super) fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

#[cfg(test)]
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;

    #[test]
    fn write_atomic_replaces_and_cleans_up() {
        let dir = TempDir::new("file-atomic");
        let path = dir.path("sub").join("x.toml");
        write_atomic(&path, "a = 1\n").expect("first write creates the folder");
        write_atomic(&path, "a = 2\n").expect("second write replaces");
        assert_eq!(std::fs::read_to_string(&path).expect("read"), "a = 2\n");
        assert!(!dir.path("sub").join("x.toml.tmp").exists());
        assert_eq!(read(&path).expect("read"), Some(b"a = 2\n".to_vec()));
        assert_eq!(read(&dir.path("missing.toml")).expect("read"), None);
    }

    #[test]
    fn suffix_and_name() {
        let p = Path::new(r"C:\data\config.toml");
        assert_eq!(
            with_suffix(p, ".bak"),
            PathBuf::from(r"C:\data\config.toml.bak")
        );
        assert_eq!(display_name(p, "x"), "config.toml");
        assert_eq!(display_name(Path::new(""), "x"), "x");
    }

    #[test]
    fn parse_accepts_bom_and_rejects_garbage() {
        assert!(parse(b"\xEF\xBB\xBF[a]\nb = 1\n").is_some());
        assert!(parse(b"[a\n").is_none());
        assert!(parse(b"\xFF\xFE").is_none());
    }

    #[derive(Debug, Default, Deserialize)]
    #[serde(default)]
    struct Doc {
        s: Section,
    }

    #[derive(Debug, Default, Deserialize)]
    #[serde(default)]
    struct Section {
        n: u32,
        b: bool,
    }

    #[test]
    fn drop_invalid_removes_only_bad_keys() {
        let mut doc: Table =
            toml::from_str("x = 1\n[s]\nn = -1\nb = true\nz = 'kept'\n").expect("toml");
        let mut seen = Vec::new();
        drop_invalid::<Doc>(&mut doc, |s, k, _| {
            seen.push(format!("{s}.{}", k.unwrap_or("-")))
        });
        assert_eq!(seen, ["s.n"]);
        let d: Doc = doc.try_into().expect("deserializes after cleaning");
        assert_eq!((d.s.n, d.s.b), (0, true));

        let mut doc: Table = toml::from_str("s = 5\n").expect("toml");
        let mut seen = Vec::new();
        drop_invalid::<Doc>(&mut doc, |s, k, _| seen.push((s.to_owned(), k.is_none())));
        assert_eq!(seen, [("s".to_owned(), true)]);
        assert!(doc.is_empty());
    }
}

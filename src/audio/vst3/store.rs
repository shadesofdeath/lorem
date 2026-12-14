//! What the VST3 host keeps in the data folder (`<data>\vst3\`):
//!
//! * `plugins.json` — the scan cache ([`super::scan::CacheModule`]): startup reads
//!   it and never loads a plugin.
//! * `blacklist.json` — plugins that crashed the application ([`BlackEntry`]).
//! * `markers\<hash>.pending` — written before a module is loaded and before a
//!   plugin is set up and processes for the first time, removed once that went
//!   well. A marker left at startup means the application died in the plugin: it
//!   goes on the blacklist.
//! * `<CLASSID>.state` — a plugin's state (component and controller,
//!   [`SavedState`]).
//!
//! Files are written whole to a `.tmp` file first, then renamed.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::sys::vst3::Tuid;

/// A plugin that crashed the application: not loaded until re-enabled.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlackEntry {
    /// `module:<path>` (it crashed while loading) or `vst3:<CLASSID>` (while
    /// setting up or processing).
    pub key: String,
    /// The plugin's (or the module file's) name.
    pub name: String,
    /// The module file.
    pub path: String,
    /// [`Stage::Load`] or [`Stage::Process`] as text (`load`, `process`).
    pub stage: String,
    /// When it was put on the list (Unix seconds).
    pub when: u64,
}

/// What the application was doing when a marker was written.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Stage {
    /// Loading a module and listing its classes.
    Load,
    /// Setting a plugin up or running its first block.
    Process,
}

impl Stage {
    pub fn key(self) -> &'static str {
        match self {
            Stage::Load => "load",
            Stage::Process => "process",
        }
    }
}

/// A marker file's content.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Marker {
    pub key: String,
    pub name: String,
    pub path: String,
    pub stage: String,
}

/// The blacklist key of a module file.
pub fn module_key(path: &Path) -> String {
    format!("module:{}", path.display())
}

/// The blacklist and chain key of a plugin class (`vst3:<CLASSID>`).
pub fn class_key(id: &Tuid) -> String {
    format!("vst3:{}", id.to_hex())
}

/// A plugin's saved state: what `IComponent::getState` and
/// `IEditController::getState` wrote.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SavedState {
    pub component: Vec<u8>,
    pub controller: Vec<u8>,
}

const STATE_MAGIC: &[u8; 4] = b"LVS3";
const STATE_VERSION: u32 = 1;
/// A state file larger than this is not read.
const STATE_LIMIT: u64 = 64 << 20;

impl SavedState {
    /// `LVS3`, version (u32 LE), component length and bytes, controller length
    /// and bytes.
    pub fn encode(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(16 + self.component.len() + self.controller.len());
        b.extend_from_slice(STATE_MAGIC);
        b.extend_from_slice(&STATE_VERSION.to_le_bytes());
        for part in [&self.component, &self.controller] {
            b.extend_from_slice(&(part.len() as u32).to_le_bytes());
            b.extend_from_slice(part);
        }
        b
    }

    pub fn decode(b: &[u8]) -> Option<SavedState> {
        if b.len() < 16 || &b[..4] != STATE_MAGIC {
            return None;
        }
        let word = |at: usize| -> Option<u32> {
            Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
        };
        if word(4)? != STATE_VERSION {
            return None;
        }
        let mut at = 8;
        let mut part = || -> Option<Vec<u8>> {
            let n = word(at)? as usize;
            let p = b.get(at + 4..at + 4 + n)?.to_vec();
            at += 4 + n;
            Some(p)
        };
        let component = part()?;
        let controller = part()?;
        Some(SavedState {
            component,
            controller,
        })
    }
}

/// The host's files in one folder.
#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
}

/// Writes `bytes` to `path` through a temporary file.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

impl Store {
    pub fn new(dir: impl Into<PathBuf>) -> Store {
        Store { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn cache_file(&self) -> PathBuf {
        self.dir.join("plugins.json")
    }

    fn blacklist_file(&self) -> PathBuf {
        self.dir.join("blacklist.json")
    }

    fn markers_dir(&self) -> PathBuf {
        self.dir.join("markers")
    }

    fn state_file(&self, id: &Tuid) -> PathBuf {
        self.dir.join(format!("{}.state", id.to_hex()))
    }

    pub fn blacklist(&self) -> Vec<BlackEntry> {
        std::fs::read(self.blacklist_file())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save_blacklist(&self, list: &[BlackEntry]) {
        match serde_json::to_vec_pretty(list) {
            Ok(b) => {
                if let Err(e) = write_atomic(&self.blacklist_file(), &b) {
                    crate::log_error!("vst3: blacklist: {e}");
                }
            }
            Err(e) => crate::log_error!("vst3: blacklist: {e}"),
        }
    }

    /// Writes marker `n` for `key` (one per instance); its file (to
    /// [`Store::unmark`]).
    pub fn mark(
        &self,
        key: &str,
        name: &str,
        path: &Path,
        stage: Stage,
        n: u64,
    ) -> Option<PathBuf> {
        let m = Marker {
            key: key.to_string(),
            name: name.to_string(),
            path: path.display().to_string(),
            stage: stage.key().to_string(),
        };
        let file = self.markers_dir().join(format!(
            "{:016x}-{}-{n}.pending",
            crate::util::text::fnv1a64(key.as_bytes()),
            stage.key()
        ));
        let bytes = serde_json::to_vec(&m).ok()?;
        match write_atomic(&file, &bytes) {
            Ok(()) => Some(file),
            Err(e) => {
                crate::log_error!("vst3: marker {}: {e}", file.display());
                None
            }
        }
    }

    pub fn unmark(&self, file: &Path) {
        if let Err(e) = std::fs::remove_file(file) {
            if e.kind() != std::io::ErrorKind::NotFound {
                crate::log_error!("vst3: marker {}: {e}", file.display());
            }
        }
    }

    /// The markers a previous run left (it died in a plugin), removed from disk.
    pub fn take_leftover_markers(&self) -> Vec<Marker> {
        let Ok(dir) = std::fs::read_dir(self.markers_dir()) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for e in dir.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x == "pending") {
                if let Some(m) = std::fs::read(&p)
                    .ok()
                    .and_then(|b| serde_json::from_slice::<Marker>(&b).ok())
                {
                    out.push(m);
                }
                self.unmark(&p);
            }
        }
        out.sort_by(|a, b| a.key.cmp(&b.key));
        out.dedup_by(|a, b| a.key == b.key);
        out
    }

    pub fn load_state(&self, id: &Tuid) -> Option<SavedState> {
        let f = self.state_file(id);
        let len = std::fs::metadata(&f).ok()?.len();
        if len > STATE_LIMIT {
            return None;
        }
        SavedState::decode(&std::fs::read(f).ok()?)
    }

    pub fn save_state(&self, id: &Tuid, s: &SavedState) {
        if let Err(e) = write_atomic(&self.state_file(id), &s.encode()) {
            crate::log_error!("vst3: state of {}: {e}", id.to_hex());
        }
    }
}

/// The blacklist after the markers a crashed run left (`now`: Unix seconds);
/// true when it changed.
pub fn add_markers(list: &mut Vec<BlackEntry>, markers: &[Marker], now: u64) -> bool {
    let mut changed = false;
    for m in markers {
        if list.iter().any(|b| b.key == m.key) {
            continue;
        }
        list.push(BlackEntry {
            key: m.key.clone(),
            name: m.name.clone(),
            path: m.path.clone(),
            stage: m.stage.clone(),
            when: now,
        });
        changed = true;
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("lorem-vst3-store-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn states_round_trip_and_bad_files_are_refused() {
        let s = SavedState {
            component: vec![1, 2, 3],
            controller: Vec::new(),
        };
        assert_eq!(SavedState::decode(&s.encode()), Some(s.clone()));
        let mut bad = s.encode();
        bad.truncate(bad.len() - 2);
        assert_eq!(SavedState::decode(&bad), None);
        assert_eq!(SavedState::decode(b"LVS3\x02\0\0\0\0\0\0\0\0\0\0\0"), None);
        assert_eq!(SavedState::decode(b"nope"), None);
        let dir = temp("state");
        let store = Store::new(&dir);
        let id = Tuid::new(1, 2, 3, 4);
        assert_eq!(store.load_state(&id), None);
        store.save_state(&id, &s);
        assert_eq!(store.load_state(&id), Some(s));
        assert!(dir.join("00000001000000020000000300000004.state").is_file());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn leftover_markers_become_blacklist_entries() {
        let dir = temp("markers");
        let store = Store::new(&dir);
        let path = Path::new(r"C:\Plugins\Crashy.vst3");
        let done = store
            .mark("vst3:AB", "Fine", path, Stage::Process, 1)
            .unwrap();
        store.unmark(&done);
        store.mark(&module_key(path), "Crashy.vst3", path, Stage::Load, 0);
        store.mark(&module_key(path), "Crashy.vst3", path, Stage::Load, 1);
        // A clean run removed its markers; a crashed one left this.
        let left = store.take_leftover_markers();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].stage, "load");
        assert!(store.take_leftover_markers().is_empty(), "taken once");
        let mut list = store.blacklist();
        assert!(add_markers(&mut list, &left, 7));
        assert!(!add_markers(&mut list, &left, 8), "already listed");
        store.save_blacklist(&list);
        let back = store.blacklist();
        assert_eq!(back, list);
        assert_eq!(back[0].key, r"module:C:\Plugins\Crashy.vst3");
        assert_eq!(back[0].when, 7);
        let _ = std::fs::remove_dir_all(dir);
    }
}

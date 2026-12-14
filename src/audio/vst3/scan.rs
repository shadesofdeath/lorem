//! Finding VST3 modules and what they hold (Faz 38).
//!
//! * [`find`] walks folders for modules without loading anything: a bundle (a
//!   folder `Name.vst3` with `Contents\<arch>-win\Name.vst3`, the architecture of
//!   this build: `x86_64-win`, `arm64-win` or `x86-win`) or a single-file module
//!   (a DLL named `*.vst3`, the VST 3.0 layout).
//! * [`scan`] loads the modules the cache does not know (or that changed: other
//!   modification time or size), lists their classes and keeps them in the cache
//!   ([`CacheModule`], `plugins.json`); a known module is not loaded again.
//!   Blacklisted modules are skipped. A marker is written around every load.
//! * [`effects`] turns the cache into the plugins the DSP Manager offers: the
//!   audio effects (category "Audio Module Class" with "Fx" in their
//!   sub-categories; instruments and controllers left out).

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use super::store::{module_key, BlackEntry, Stage, Store};
use super::PluginInfo;
use crate::sys::vst3::{mock, ClassInfo, Module, Tuid};

/// Folder depth [`find`] goes down (the system folder holds vendor folders).
const MAX_DEPTH: usize = 6;
/// Modules one scan looks at, at most.
const MAX_MODULES: usize = 2000;

/// The bundle folder of this build's architecture.
pub fn arch_dir() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "arm64-win"
    } else if cfg!(target_arch = "x86") {
        "x86-win"
    } else {
        "x86_64-win"
    }
}

/// `%COMMONPROGRAMFILES%\VST3`, where installers put VST3 plugins.
pub fn system_folder() -> Option<PathBuf> {
    let base = std::env::var_os("COMMONPROGRAMFILES")?;
    Some(PathBuf::from(base).join("VST3"))
}

/// A module on disk.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// The DLL to load.
    pub path: PathBuf,
    /// Modification time (Unix seconds) and size of the DLL.
    pub mtime: u64,
    pub size: u64,
}

fn has_vst3_ext(p: &Path) -> bool {
    p.extension()
        .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case("vst3"))
}

fn stat(path: &Path) -> Option<(u64, u64)> {
    let m = std::fs::metadata(path).ok()?;
    let mtime = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());
    Some((mtime, m.len()))
}

/// The binary of bundle `dir` for this architecture, if it has one: the file named
/// like the bundle, else the first `*.vst3` file of the architecture's folder.
pub fn bundle_binary(dir: &Path) -> Option<PathBuf> {
    let arch = dir.join("Contents").join(arch_dir());
    let stem = dir.file_stem()?;
    let mut named = PathBuf::from(stem);
    named.set_extension("vst3");
    let preferred = arch.join(&named);
    if preferred.is_file() {
        return Some(preferred);
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&arch)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_file() && has_vst3_ext(p))
        .collect();
    files.sort();
    files.into_iter().next()
}

/// The modules in `folders` (and below), each once, in path order. Nothing is
/// loaded. Missing folders are skipped.
pub fn find(folders: &[PathBuf]) -> Vec<Found> {
    let mut out: Vec<Found> = Vec::new();
    for f in folders {
        walk(f, 0, &mut out);
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out.dedup_by(|a, b| a.path == b.path);
    out
}

fn walk(dir: &Path, depth: usize, out: &mut Vec<Found>) {
    if depth > MAX_DEPTH || out.len() >= MAX_MODULES {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if out.len() >= MAX_MODULES {
            return;
        }
        if p.is_dir() {
            if has_vst3_ext(&p) {
                if let Some(bin) = bundle_binary(&p) {
                    if let Some((mtime, size)) = stat(&bin) {
                        out.push(Found {
                            path: bin,
                            mtime,
                            size,
                        });
                    }
                }
            } else {
                walk(&p, depth + 1, out);
            }
        } else if has_vst3_ext(&p) {
            if let Some((mtime, size)) = stat(&p) {
                out.push(Found {
                    path: p,
                    mtime,
                    size,
                });
            }
        }
    }
}

/// One class of a cached module.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheClass {
    /// [`Tuid::to_hex`].
    pub cid: String,
    pub category: String,
    pub name: String,
    #[serde(default)]
    pub sub_categories: String,
    #[serde(default)]
    pub vendor: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub sdk_version: String,
}

impl CacheClass {
    fn of(c: &ClassInfo) -> CacheClass {
        CacheClass {
            cid: c.cid.to_hex(),
            category: c.category.clone(),
            name: c.name.clone(),
            sub_categories: c.sub_categories.clone(),
            vendor: c.vendor.clone(),
            version: c.version.clone(),
            sdk_version: c.sdk_version.clone(),
        }
    }

    fn info(&self) -> ClassInfo {
        ClassInfo {
            cid: Tuid::from_hex(&self.cid).unwrap_or_default(),
            category: self.category.clone(),
            name: self.name.clone(),
            sub_categories: self.sub_categories.clone(),
            vendor: self.vendor.clone(),
            version: self.version.clone(),
            sdk_version: self.sdk_version.clone(),
        }
    }
}

/// What a scan learned about one module.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CacheModule {
    pub path: String,
    pub mtime: u64,
    pub size: u64,
    /// The factory's vendor (a class without one takes it).
    #[serde(default)]
    pub vendor: String,
    #[serde(default)]
    pub classes: Vec<CacheClass>,
    /// Why it could not be read (not loaded, no factory…).
    #[serde(default)]
    pub error: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct CacheFile {
    version: u32,
    modules: Vec<CacheModule>,
}

const CACHE_VERSION: u32 = 1;

pub fn load_cache(path: &Path) -> Vec<CacheModule> {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<CacheFile>(&b).ok())
        .filter(|c| c.version == CACHE_VERSION)
        .map(|c| c.modules)
        .unwrap_or_default()
}

pub fn save_cache(path: &Path, modules: &[CacheModule]) {
    let file = CacheFile {
        version: CACHE_VERSION,
        modules: modules.to_vec(),
    };
    let Ok(bytes) = serde_json::to_vec_pretty(&file) else {
        return;
    };
    let write = || -> std::io::Result<()> {
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, &bytes)?;
        std::fs::rename(&tmp, path)
    };
    if let Err(e) = write() {
        crate::log_error!("vst3: cache {}: {e}", path.display());
    }
}

/// How modules are loaded: the real loader, or the mock in tests.
pub trait Loader: Send + Sync {
    fn load(&self, path: &Path) -> Result<Module, String>;
}

/// `LoadLibraryExW` + `GetPluginFactory` ([`Module::load`]).
pub struct SystemLoader;

impl Loader for SystemLoader {
    fn load(&self, path: &Path) -> Result<Module, String> {
        Module::load(path).map_err(|e| e.message)
    }
}

/// Test loader: every path it knows gives a mock module with its configuration
/// (others fail to load); it counts loads and keeps the probes.
#[doc(hidden)]
#[derive(Default)]
pub struct MockLoader {
    configs: Mutex<HashMap<PathBuf, mock::MockConfig>>,
    probes: Mutex<Vec<(PathBuf, mock::Probe)>>,
}

impl MockLoader {
    pub fn new() -> MockLoader {
        MockLoader::default()
    }

    pub fn add(&self, path: impl Into<PathBuf>, cfg: mock::MockConfig) {
        self.configs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(path.into(), cfg);
    }

    /// How many times `path` was loaded.
    pub fn loads(&self, path: &Path) -> usize {
        self.probes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|(p, _)| p == path)
            .count()
    }

    /// The probe of the latest load of `path`.
    pub fn probe(&self, path: &Path) -> Option<mock::Probe> {
        self.probes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .rev()
            .find(|(p, _)| p == path)
            .map(|(_, pr)| pr.clone())
    }
}

impl Loader for MockLoader {
    fn load(&self, path: &Path) -> Result<Module, String> {
        let cfg = self
            .configs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(path)
            .cloned()
            .ok_or_else(|| "not a VST3 module".to_string())?;
        let (m, probe) = mock::module(cfg);
        self.probes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((path.to_path_buf(), probe));
        Ok(m)
    }
}

/// Loads `found` with `loader` and lists its classes.
pub fn load_and_read(loader: &dyn Loader, found: &Found) -> Result<CacheModule, String> {
    loader.load(&found.path).map(|m| read_module(&m, found))
}

/// Lists the classes of a loaded module.
pub fn read_module(m: &Module, found: &Found) -> CacheModule {
    let f = m.factory();
    CacheModule {
        path: found.path.display().to_string(),
        mtime: found.mtime,
        size: found.size,
        vendor: f.vendor(),
        classes: f.classes().iter().map(CacheClass::of).collect(),
        error: None,
    }
}

/// What a scan did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanReport {
    /// Modules loaded (new or changed).
    pub loaded: usize,
    /// Modules taken from the cache unchanged.
    pub cached: usize,
    /// Modules that could not be read.
    pub failed: usize,
    /// Blacklisted modules skipped.
    pub skipped: usize,
}

/// The cache after a scan of `found` (`old`: the cache before it): unchanged
/// modules are reused, the others read with `read` (a marker around each: it
/// loads the module), blacklisted ones skipped.
pub fn scan(
    found: &[Found],
    old: &[CacheModule],
    blacklist: &[BlackEntry],
    store: &Store,
    read: &mut dyn FnMut(&Found) -> Result<CacheModule, String>,
) -> (Vec<CacheModule>, ScanReport) {
    let mut report = ScanReport::default();
    let mut out = Vec::with_capacity(found.len());
    for f in found {
        let p = f.path.display().to_string();
        if blacklist.iter().any(|b| b.key == module_key(&f.path)) {
            report.skipped += 1;
            continue;
        }
        if let Some(c) = old
            .iter()
            .find(|c| c.path == p && c.mtime == f.mtime && c.size == f.size)
        {
            report.cached += 1;
            out.push(c.clone());
            continue;
        }
        let name = f
            .path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let marker = store.mark(&module_key(&f.path), &name, &f.path, Stage::Load, 0);
        let entry = match read(f) {
            Ok(m) => {
                report.loaded += 1;
                m
            }
            Err(e) => {
                report.failed += 1;
                crate::log_error!("vst3: {}: {e}", f.path.display());
                CacheModule {
                    path: p,
                    mtime: f.mtime,
                    size: f.size,
                    vendor: String::new(),
                    classes: Vec::new(),
                    error: Some(e),
                }
            }
        };
        if let Some(m) = marker {
            store.unmark(&m);
        }
        out.push(entry);
    }
    (out, report)
}

/// The effects of the cache: each class once (the first module listing it wins),
/// sorted by name; `blocked` ones are left out.
pub fn effects(modules: &[CacheModule], blocked: impl Fn(&Tuid, &Path) -> bool) -> Vec<PluginInfo> {
    let mut out: Vec<PluginInfo> = Vec::new();
    for m in modules {
        for c in &m.classes {
            let info = c.info();
            if !info.is_effect() || info.cid.is_zero() || out.iter().any(|p| p.id == info.cid) {
                continue;
            }
            let path = PathBuf::from(&m.path);
            if blocked(&info.cid, &path) {
                continue;
            }
            out.push(PluginInfo {
                id: info.cid,
                name: if info.name.is_empty() {
                    path.file_stem()
                        .map(|s| s.to_string_lossy().into_owned())
                        .unwrap_or_default()
                } else {
                    info.name
                },
                vendor: if info.vendor.is_empty() {
                    m.vendor.clone()
                } else {
                    info.vendor
                },
                version: info.version,
                sub_categories: info.sub_categories,
                path,
            });
        }
    }
    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then(a.vendor.cmp(&b.vendor))
    });
    out
}

/// The module and name of class `id` in the cache (blocked or not).
pub fn class_of(modules: &[CacheModule], id: &Tuid) -> Option<(PathBuf, String)> {
    let hex = id.to_hex();
    modules.iter().find_map(|m| {
        m.classes
            .iter()
            .find(|c| c.cid.eq_ignore_ascii_case(&hex))
            .map(|c| (PathBuf::from(&m.path), c.name.clone()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sys::vst3::mock::{MockConfig, CID_GAIN};

    fn temp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("lorem-vst3-scan-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn touch(p: &Path, bytes: usize) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, vec![0u8; bytes]).unwrap();
    }

    #[test]
    fn bundles_and_single_files_are_found_without_loading() {
        let root = temp("find");
        let arch = arch_dir();
        // A bundle with its binary named like it, one with another name, one
        // for another architecture only, a single-file module, a vendor folder
        // and files that are not modules.
        touch(
            &root.join(format!("Gain.vst3/Contents/{arch}/Gain.vst3")),
            10,
        );
        touch(
            &root.join(format!("Odd.vst3/Contents/{arch}/Other.vst3")),
            11,
        );
        touch(&root.join("Mac.vst3/Contents/MacOS/Mac"), 12);
        let other = if arch == "x86_64-win" {
            "x86-win"
        } else {
            "x86_64-win"
        };
        touch(
            &root.join(format!("Elsewhere.vst3/Contents/{other}/Elsewhere.vst3")),
            13,
        );
        touch(&root.join("Old.vst3"), 14);
        touch(&root.join("Vendor/Deep/Reverb.VST3"), 15);
        touch(&root.join("Vendor/readme.txt"), 16);
        touch(
            &root.join(format!("Gain.vst3/Contents/{arch}/Gain.vst3.sig")),
            17,
        );
        let found = find(&[root.clone(), root.join("missing")]);
        let names: Vec<String> = found
            .iter()
            .map(|f| {
                f.path
                    .strip_prefix(&root)
                    .unwrap()
                    .display()
                    .to_string()
                    .replace('\\', "/")
            })
            .collect();
        assert_eq!(
            names,
            [
                format!("Gain.vst3/Contents/{arch}/Gain.vst3"),
                format!("Odd.vst3/Contents/{arch}/Other.vst3"),
                "Old.vst3".to_string(),
                "Vendor/Deep/Reverb.VST3".to_string(),
            ]
        );
        assert_eq!(found[0].size, 10);
        assert!(found[0].mtime > 0);
        // The same folder twice: each module once.
        assert_eq!(find(&[root.clone(), root.clone()]).len(), 4);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn a_scan_loads_new_modules_once_and_keeps_effects_only() {
        let root = temp("cache");
        let store = Store::new(root.join("data"));
        let a = root.join("A.vst3");
        let b = root.join("B.vst3");
        touch(&a, 5);
        touch(&b, 6);
        let loader = MockLoader::new();
        loader.add(&a, MockConfig::default());
        // B is not a module the loader knows: it fails to load.
        let found = find(std::slice::from_ref(&root));
        let (cache, r) = scan(&found, &[], &[], &store, &mut |f| load_and_read(&loader, f));
        assert_eq!((r.loaded, r.failed, r.cached), (1, 1, 0));
        assert_eq!(loader.loads(&a), 1);
        assert!(cache[1].error.is_some());
        save_cache(&store.cache_file(), &cache);
        assert_eq!(load_cache(&store.cache_file()), cache);
        // No marker left behind.
        assert!(store.take_leftover_markers().is_empty());
        // Unchanged: from the cache, not loaded again.
        let (again, r) = scan(&found, &cache, &[], &store, &mut |f| {
            load_and_read(&loader, f)
        });
        assert_eq!((r.loaded, r.cached), (0, 2));
        assert_eq!(loader.loads(&a), 1);
        assert_eq!(again, cache);
        // Changed size: loaded again.
        touch(&a, 50);
        let (_, r) = scan(
            &find(std::slice::from_ref(&root)),
            &cache,
            &[],
            &store,
            &mut |f| load_and_read(&loader, f),
        );
        assert_eq!(r.loaded, 1);
        assert_eq!(loader.loads(&a), 2);
        // Only the effect, not the controller or the instrument.
        let fx = effects(&cache, |_, _| false);
        assert_eq!(fx.len(), 1);
        assert_eq!(fx[0].id, CID_GAIN);
        assert_eq!(fx[0].name, "Mock Gain");
        assert_eq!(fx[0].vendor, "Lorem Tests");
        assert_eq!(fx[0].path, a);
        assert!(effects(&cache, |id, _| *id == CID_GAIN).is_empty());
        assert_eq!(
            class_of(&cache, &CID_GAIN).map(|c| c.1),
            Some("Mock Gain".into())
        );
        // A blacklisted module is skipped.
        let black = vec![BlackEntry {
            key: module_key(&a),
            name: "A".into(),
            path: a.display().to_string(),
            stage: "load".into(),
            when: 0,
        }];
        let (c, r) = scan(&found, &[], &black, &store, &mut |f| {
            load_and_read(&loader, f)
        });
        assert_eq!(r.skipped, 1);
        assert_eq!(c.len(), 1);
        let _ = std::fs::remove_dir_all(root);
    }
}

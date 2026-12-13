//! Per-user file associations (§16 "Dosya ilişkilendirme"): Preferences › General ›
//! Register file types and the installer switches `/register-filetypes` and
//! `/unregister-filetypes`.
//!
//! Everything lives in HKCU under `Software\Classes`, so no administrator rights
//! are needed:
//! - ProgID `Lorem.AudioFile`: type name, the program's icon, the verbs `open`
//!   ("Play in Lorem", the default) and [`ENQUEUE_VERB`] ("Enqueue in Lorem");
//! - `.<ext>\OpenWithProgids\Lorem.AudioFile` for every supported audio extension
//!   (§9, [`AUDIO_EXTENSIONS`]): Lorem is offered under "Open with";
//! - `SystemFileAssociations\.<ext>\shell\Lorem.Enqueue`: "Enqueue in Lorem" in the
//!   context menu whichever program is the default;
//! - `Applications\lorem.exe`: friendly name, open command and `SupportedTypes`.
//!
//! The texts (type name and verbs) are written in the interface language at the
//! time of registering (§18); the installer switches, which run before any
//! window, take `[general] language` from config.toml. Registering again after a
//! language change rewrites them.
//!
//! The default program is never set: Windows leaves that choice to the user (no
//! `UserChoice` writes). Unregistering removes exactly what registering adds:
//! Lorem's own keys whole, its value under each shared `OpenWithProgids` key, and
//! then the shared keys that were left empty.
//!
//! Public API: [`register_file_types`], [`unregister_file_types`],
//! [`file_types_registered`]. They use the real HKCU, except when `LOREM_HOME` is
//! set (tests, development): then a process-local in-memory registry changes and
//! the real associations are never touched.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::args::FileTypesAction;
use crate::config::settings::Language;
use crate::i18n::{self, Lang};
use crate::sys::registry::{self, Hkcu, Registry};
use crate::sys::{SysError, SysResult};
use crate::tags::read::AUDIO_EXTENSIONS;
use crate::{log_error, log_info};

/// The ProgID of every associated extension.
pub const PROG_ID: &str = "Lorem.AudioFile";
/// Verb name of "Enqueue in Lorem", in the ProgID and under
/// `SystemFileAssociations`: the shell merges verbs of the same name, so the menu
/// shows one entry also when Lorem is the default program.
pub const ENQUEUE_VERB: &str = "Lorem.Enqueue";
/// `Applications\<name>`: the program's "Open with" registration.
pub const APP_KEY: &str = "lorem.exe";
/// Per-user classes root, relative to HKCU.
pub const CLASSES: &str = r"Software\Classes";

const APP_NAME: &str = "Lorem";

/// Type name, "Play in Lorem" and "Enqueue in Lorem" in `lang`.
fn texts(lang: Lang) -> (&'static str, &'static str, &'static str) {
    (
        i18n::text_in(lang, "shell.file_type"),
        i18n::text_in(lang, "shell.play_in"),
        i18n::text_in(lang, "shell.enqueue_in"),
    )
}

/// One string value: key path (relative to HKCU), value name (empty = the key's
/// default value) and data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub key: String,
    pub name: String,
    pub data: String,
}

impl Entry {
    fn new(key: impl Into<String>, name: impl Into<String>, data: impl Into<String>) -> Entry {
        Entry {
            key: key.into(),
            name: name.into(),
            data: data.into(),
        }
    }
}

/// The associations of one executable under one classes root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Associations {
    /// Classes root relative to HKCU: [`CLASSES`], or a throwaway key in tests.
    pub classes: String,
    /// Full path of the executable, as written into commands and icons.
    pub exe: String,
    /// Extensions without the dot.
    pub extensions: Vec<String>,
}

impl Associations {
    /// The real set for `exe`: [`CLASSES`] and every supported audio extension.
    pub fn new(exe: &str) -> Associations {
        Associations {
            classes: CLASSES.to_string(),
            exe: exe.to_string(),
            extensions: AUDIO_EXTENSIONS.iter().map(|e| e.to_string()).collect(),
        }
    }

    fn key(&self, rest: &str) -> String {
        format!("{}\\{rest}", self.classes)
    }

    fn prog_id_key(&self) -> String {
        self.key(PROG_ID)
    }

    fn app_key(&self) -> String {
        self.key(&format!("Applications\\{APP_KEY}"))
    }

    fn progids_key(&self, ext: &str) -> String {
        self.key(&format!(".{ext}\\OpenWithProgids"))
    }

    fn enqueue_verb_key(&self, ext: &str) -> String {
        self.key(&format!(
            "SystemFileAssociations\\.{ext}\\shell\\{ENQUEUE_VERB}"
        ))
    }

    /// `"<exe>" "%1"`.
    pub fn play_command(&self) -> String {
        format!("\"{}\" \"%1\"", self.exe)
    }

    /// `"<exe>" /enqueue "%1"`.
    pub fn enqueue_command(&self) -> String {
        format!("\"{}\" /enqueue \"%1\"", self.exe)
    }

    /// `"<exe>",0`: the program's icon.
    pub fn icon(&self) -> String {
        format!("\"{}\",0", self.exe)
    }

    /// Every value that registering writes, in order, with the texts in the
    /// interface language.
    pub fn entries(&self) -> Vec<Entry> {
        self.entries_in(i18n::lang())
    }

    /// [`Self::entries`] with the texts in `lang`.
    pub fn entries_in(&self, lang: Lang) -> Vec<Entry> {
        let (type_name, play_text, enqueue_text) = texts(lang);
        let prog = self.prog_id_key();
        let app = self.app_key();
        let enqueue = format!("{prog}\\shell\\{ENQUEUE_VERB}");
        let mut v = vec![
            Entry::new(&prog, "", type_name),
            Entry::new(format!("{prog}\\DefaultIcon"), "", self.icon()),
            Entry::new(format!("{prog}\\shell\\open"), "", play_text),
            Entry::new(
                format!("{prog}\\shell\\open\\command"),
                "",
                self.play_command(),
            ),
            Entry::new(&enqueue, "", enqueue_text),
            Entry::new(format!("{enqueue}\\command"), "", self.enqueue_command()),
            Entry::new(&app, "FriendlyAppName", APP_NAME),
            Entry::new(
                format!("{app}\\shell\\open\\command"),
                "",
                self.play_command(),
            ),
        ];
        let types = format!("{app}\\SupportedTypes");
        v.extend(
            self.extensions
                .iter()
                .map(|e| Entry::new(&types, format!(".{e}"), "")),
        );
        for ext in &self.extensions {
            let verb = self.enqueue_verb_key(ext);
            v.push(Entry::new(self.progids_key(ext), PROG_ID, ""));
            v.push(Entry::new(&verb, "", enqueue_text));
            v.push(Entry::new(
                format!("{verb}\\command"),
                "",
                self.enqueue_command(),
            ));
        }
        v
    }

    /// Keys that belong to Lorem alone and are deleted whole.
    fn owned_keys(&self) -> Vec<String> {
        let mut keys = vec![self.prog_id_key(), self.app_key()];
        keys.extend(self.extensions.iter().map(|e| self.enqueue_verb_key(e)));
        keys
    }

    /// Shared keys that may have been created for Lorem, deepest first: deleted
    /// when nothing else is left in them.
    fn shared_keys(&self) -> Vec<String> {
        let mut keys = Vec::with_capacity(self.extensions.len() * 4 + 2);
        for ext in &self.extensions {
            keys.push(self.progids_key(ext));
            keys.push(self.key(&format!(".{ext}")));
            keys.push(self.key(&format!("SystemFileAssociations\\.{ext}\\shell")));
            keys.push(self.key(&format!("SystemFileAssociations\\.{ext}")));
        }
        keys.push(self.key("SystemFileAssociations"));
        keys.push(self.key("Applications"));
        keys
    }

    /// Writes the associations. Lorem's own keys are cleared first, so registering
    /// again (also after the executable moved) leaves exactly the current set.
    /// Stops at the first error.
    pub fn register(&self, reg: &mut dyn Registry) -> SysResult<()> {
        for key in self.owned_keys() {
            reg.delete_tree(&key)?;
        }
        for e in self.entries() {
            reg.set_string(&e.key, &e.name, &e.data)?;
        }
        Ok(())
    }

    /// Removes what [`Self::register`] adds and nothing that belongs to other
    /// programs. Goes on after errors and returns the first one.
    pub fn unregister(&self, reg: &mut dyn Registry) -> SysResult<()> {
        let mut first: Option<SysError> = None;
        let mut note = |r: SysResult<()>| {
            if let Err(e) = r {
                first.get_or_insert(e);
            }
        };
        for key in self.owned_keys() {
            note(reg.delete_tree(&key));
        }
        for ext in &self.extensions {
            note(reg.delete_value(&self.progids_key(ext), PROG_ID));
        }
        for key in self.shared_keys() {
            note(reg.delete_key_if_empty(&key));
        }
        first.map_or(Ok(()), Err)
    }

    /// True when every value of [`Self::entries`] is present with its data; the
    /// texts may be in any interface language (written before a language
    /// change).
    pub fn is_registered(&self, reg: &dyn Registry) -> bool {
        let en = self.entries_in(Lang::En);
        let tr = self.entries_in(Lang::Tr);
        en.iter().zip(&tr).all(|(a, b)| {
            let data = reg.get_string(&a.key, &a.name);
            let data = data.as_deref();
            data == Some(a.data.as_str()) || data == Some(b.data.as_str())
        })
    }
}

/// Registers Lorem's file associations for the running executable (see the
/// module documentation; HKCU only, no administrator rights). Idempotent:
/// registering again, also after the executable moved, leaves exactly one current
/// set. Never makes Lorem the default program. Synchronous (a few milliseconds).
/// The error names the failing key.
pub fn register_file_types() -> Result<(), String> {
    let assoc = Associations::new(&program_path()?);
    with_registry(|reg| assoc.register(reg)).map_err(|e| e.to_string())
}

/// Removes exactly what [`register_file_types`] adds (works even if the executable
/// moved since). The error names the first key that could not be removed.
pub fn unregister_file_types() -> Result<(), String> {
    let assoc = Associations::new("");
    with_registry(|reg| assoc.unregister(reg)).map_err(|e| e.to_string())
}

/// True when the associations of [`register_file_types`] are complete and point at
/// the running executable (false after it moved: registering again fixes that).
pub fn file_types_registered() -> bool {
    let Ok(exe) = program_path() else {
        return false;
    };
    let assoc = Associations::new(&exe);
    if sandboxed() {
        assoc.is_registered(&*sandbox())
    } else {
        assoc.is_registered(&Hkcu)
    }
}

/// Runs an installer switch without any window; returns the exit code (0 success,
/// 1 failure).
pub fn run_switch(action: FileTypesAction) -> i32 {
    i18n::set_lang(switch_language());
    let (what, r) = match action {
        FileTypesAction::Register => ("register", register_file_types()),
        FileTypesAction::Unregister => ("unregister", unregister_file_types()),
    };
    match r {
        Ok(()) => {
            log_info!("file types: {what} done");
            0
        }
        Err(e) => {
            log_error!("file types: {what} failed: {e}");
            1
        }
    }
}

/// The language of the texts an installer switch writes: `[general] language`
/// of config.toml (`auto` when there is none or it cannot be read). Only reads
/// the file: the settings themselves are loaded (and repaired) by the window.
fn switch_language() -> Lang {
    let path = crate::config::paths::Paths::resolve().config_file();
    let setting = std::fs::read_to_string(path)
        .ok()
        .and_then(|src| language_in(&src))
        .unwrap_or_default();
    Lang::resolve(setting)
}

/// `[general] language` of a config.toml text.
fn language_in(src: &str) -> Option<Language> {
    let table = src.parse::<toml::Table>().ok()?;
    Language::parse(table.get("general")?.get("language")?.as_str()?)
}

/// The running executable as the shell should see it (absolute, no `\\?\` prefix).
fn program_path() -> Result<String, String> {
    let exe = std::env::current_exe().map_err(|e| format!("program path: {e}"))?;
    let exe = crate::sys::shell::shell_path(&exe);
    exe.to_str()
        .map(str::to_string)
        .ok_or_else(|| format!("program path is not valid Unicode: {}", exe.display()))
}

/// Development and test runs (`LOREM_HOME`) never change the real associations.
fn sandboxed() -> bool {
    std::env::var_os("LOREM_HOME").is_some()
}

static SANDBOX: Mutex<MemRegistry> = Mutex::new(MemRegistry::new());

fn sandbox() -> MutexGuard<'static, MemRegistry> {
    SANDBOX.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Runs a change on HKCU and tells the shell (even a failed attempt may have
/// changed something); with `LOREM_HOME` set, on the in-memory sandbox instead.
fn with_registry(f: impl FnOnce(&mut dyn Registry) -> SysResult<()>) -> SysResult<()> {
    if sandboxed() {
        log_info!("file types: LOREM_HOME is set, only an in-memory registry changes");
        return f(&mut *sandbox());
    }
    let r = f(&mut Hkcu);
    registry::notify_assoc_changed();
    r
}

/// In-memory [`Registry`]: every test, and runs with `LOREM_HOME` set. Like the
/// real registry, key paths and value names are case-insensitive, writing a value
/// creates the key and its parents, and keys exist on their own (also empty).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemRegistry {
    /// Lower-case key path → key.
    keys: BTreeMap<String, MemKey>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct MemKey {
    /// The path as first created.
    path: String,
    /// Lower-case value name → (name as written, data).
    values: BTreeMap<String, (String, MemValue)>,
}

/// Data of a [`MemRegistry`] value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemValue {
    Str(String),
    Dword(u32),
}

fn norm(path: &str) -> String {
    path.trim_matches('\\').to_lowercase()
}

impl MemRegistry {
    pub const fn new() -> MemRegistry {
        MemRegistry {
            keys: BTreeMap::new(),
        }
    }

    /// Creates a key and its parents (seeding test data).
    pub fn create_key(&mut self, path: &str) {
        self.ensure(path);
    }

    /// Every value as (key path, value name, data), sorted by key and name.
    pub fn values(&self) -> Vec<(String, String, MemValue)> {
        self.keys
            .values()
            .flat_map(|k| {
                k.values
                    .values()
                    .map(|(name, data)| (k.path.clone(), name.clone(), data.clone()))
            })
            .collect()
    }

    /// The key, created with its parents if missing.
    fn ensure(&mut self, path: &str) -> &mut MemKey {
        let path = path.trim_matches('\\');
        for (i, c) in path.char_indices() {
            if c == '\\' {
                let parent = &path[..i];
                self.keys.entry(norm(parent)).or_insert_with(|| MemKey {
                    path: parent.to_string(),
                    values: BTreeMap::new(),
                });
            }
        }
        self.keys.entry(norm(path)).or_insert_with(|| MemKey {
            path: path.to_string(),
            values: BTreeMap::new(),
        })
    }

    fn value(&self, key: &str, name: &str) -> Option<&MemValue> {
        self.keys
            .get(&norm(key))?
            .values
            .get(&name.to_lowercase())
            .map(|(_, v)| v)
    }

    fn set(&mut self, key: &str, name: &str, data: MemValue) {
        self.ensure(key)
            .values
            .insert(name.to_lowercase(), (name.to_string(), data));
    }

    fn has_subkeys(&self, norm_key: &str) -> bool {
        let prefix = format!("{norm_key}\\");
        self.keys
            .range(prefix.clone()..)
            .next()
            .is_some_and(|(k, _)| k.starts_with(&prefix))
    }
}

impl Registry for MemRegistry {
    fn set_string(&mut self, key: &str, name: &str, data: &str) -> SysResult<()> {
        self.set(key, name, MemValue::Str(data.to_string()));
        Ok(())
    }

    fn set_dword(&mut self, key: &str, name: &str, data: u32) -> SysResult<()> {
        self.set(key, name, MemValue::Dword(data));
        Ok(())
    }

    fn get_string(&self, key: &str, name: &str) -> Option<String> {
        match self.value(key, name)? {
            MemValue::Str(s) => Some(s.clone()),
            MemValue::Dword(_) => None,
        }
    }

    fn get_dword(&self, key: &str, name: &str) -> Option<u32> {
        match self.value(key, name)? {
            MemValue::Dword(d) => Some(*d),
            MemValue::Str(_) => None,
        }
    }

    fn delete_value(&mut self, key: &str, name: &str) -> SysResult<()> {
        if let Some(k) = self.keys.get_mut(&norm(key)) {
            k.values.remove(&name.to_lowercase());
        }
        Ok(())
    }

    fn delete_tree(&mut self, key: &str) -> SysResult<()> {
        let key = norm(key);
        let prefix = format!("{key}\\");
        self.keys
            .retain(|k, _| *k != key && !k.starts_with(&prefix));
        Ok(())
    }

    fn delete_key_if_empty(&mut self, key: &str) -> SysResult<()> {
        let key = norm(key);
        let empty = self.keys.get(&key).is_some_and(|k| k.values.is_empty());
        if empty && !self.has_subkeys(&key) {
            self.keys.remove(&key);
        }
        Ok(())
    }

    fn key_exists(&self, key: &str) -> bool {
        self.keys.contains_key(&norm(key))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = r"C:\Program Files\Lorem\lorem.exe";
    const PLAY: &str = r#""C:\Program Files\Lorem\lorem.exe" "%1""#;
    const ENQUEUE: &str = r#""C:\Program Files\Lorem\lorem.exe" /enqueue "%1""#;
    const ICON: &str = r#""C:\Program Files\Lorem\lorem.exe",0"#;

    fn assoc(exe: &str, exts: &[&str]) -> Associations {
        Associations {
            classes: CLASSES.to_string(),
            exe: exe.to_string(),
            extensions: exts.iter().map(|e| e.to_string()).collect(),
        }
    }

    /// A registry holding only `Software\Classes` (always there in real life).
    fn classes_only() -> MemRegistry {
        let mut r = MemRegistry::new();
        r.create_key(CLASSES);
        r
    }

    /// Values of other programs in the keys Lorem shares, and elsewhere.
    fn other_programs() -> MemRegistry {
        let c = CLASSES;
        let mut r = MemRegistry::new();
        let s = |r: &mut MemRegistry, k: &str, n: &str, d: &str| {
            r.set_string(&format!("{c}\\{k}"), n, d).unwrap();
        };
        s(&mut r, ".mp3", "", "WMP11.AssocFile.MP3");
        s(&mut r, ".mp3", "Content Type", "audio/mpeg");
        s(&mut r, r".mp3\OpenWithProgids", "WMP11.AssocFile.MP3", "");
        // Other casing than Lorem writes: the same key.
        s(&mut r, r".FLAC\OpenWithProgids", "OtherPlayer.FLAC", "");
        s(
            &mut r,
            r"SystemFileAssociations\.flac\shell\Other.Play",
            "",
            "Play in Other",
        );
        s(
            &mut r,
            r"SystemFileAssociations\.flac\shell\Other.Play\command",
            "",
            r#""C:\Other\other.exe" "%1""#,
        );
        s(
            &mut r,
            r"SystemFileAssociations\audio\shell\Enqueue",
            "",
            "Add to player list",
        );
        s(&mut r, r"Applications\vlc.exe", "FriendlyAppName", "VLC");
        s(&mut r, r"Applications\vlc.exe\SupportedTypes", ".flac", "");
        s(&mut r, "txtfile", "", "Text Document");
        r.set_dword(&format!(r"{c}\.wav"), "EditFlags", 0x0001_0000)
            .unwrap();
        // An empty key of another program inside an extension key.
        r.create_key(&format!(r"{c}\.ogg\ShellNew"));
        r
    }

    fn sorted(mut v: Vec<(String, String, MemValue)>) -> Vec<(String, String, MemValue)> {
        v.sort_by_key(|(k, n, _)| (k.to_lowercase(), n.to_lowercase()));
        v
    }

    #[test]
    fn register_writes_exactly_these_values() {
        let mut reg = classes_only();
        assoc(EXE, &["flac", "mp3"]).register(&mut reg).unwrap();
        let c = CLASSES;
        let s = |k: &str, n: &str, d: &str| {
            (
                format!("{c}\\{k}"),
                n.to_string(),
                MemValue::Str(d.to_string()),
            )
        };
        let expected = vec![
            s(r"Lorem.AudioFile", "", "Lorem Audio File"),
            s(r"Lorem.AudioFile\DefaultIcon", "", ICON),
            s(r"Lorem.AudioFile\shell\open", "", "Play in Lorem"),
            s(r"Lorem.AudioFile\shell\open\command", "", PLAY),
            s(
                r"Lorem.AudioFile\shell\Lorem.Enqueue",
                "",
                "Enqueue in Lorem",
            ),
            s(r"Lorem.AudioFile\shell\Lorem.Enqueue\command", "", ENQUEUE),
            s(r"Applications\lorem.exe", "FriendlyAppName", "Lorem"),
            s(r"Applications\lorem.exe\shell\open\command", "", PLAY),
            s(r"Applications\lorem.exe\SupportedTypes", ".flac", ""),
            s(r"Applications\lorem.exe\SupportedTypes", ".mp3", ""),
            s(r".flac\OpenWithProgids", "Lorem.AudioFile", ""),
            s(
                r"SystemFileAssociations\.flac\shell\Lorem.Enqueue",
                "",
                "Enqueue in Lorem",
            ),
            s(
                r"SystemFileAssociations\.flac\shell\Lorem.Enqueue\command",
                "",
                ENQUEUE,
            ),
            s(r".mp3\OpenWithProgids", "Lorem.AudioFile", ""),
            s(
                r"SystemFileAssociations\.mp3\shell\Lorem.Enqueue",
                "",
                "Enqueue in Lorem",
            ),
            s(
                r"SystemFileAssociations\.mp3\shell\Lorem.Enqueue\command",
                "",
                ENQUEUE,
            ),
        ];
        assert_eq!(sorted(reg.values()), sorted(expected.clone()));
        // `entries` lists the same values in writing order.
        let entries: Vec<_> = assoc(EXE, &["flac", "mp3"])
            .entries()
            .into_iter()
            .map(|e| (e.key, e.name, MemValue::Str(e.data)))
            .collect();
        assert_eq!(entries, expected);
    }

    #[test]
    fn commands_quote_the_path() {
        let a = assoc(EXE, &[]);
        assert_eq!(a.play_command(), PLAY);
        assert_eq!(a.enqueue_command(), ENQUEUE);
        assert_eq!(a.icon(), ICON);
        let a = assoc(r"D:\Apps\lorem.exe", &[]);
        assert_eq!(a.play_command(), r#""D:\Apps\lorem.exe" "%1""#);
    }

    #[test]
    fn every_supported_extension_is_associated() {
        let a = Associations::new(EXE);
        assert_eq!(a.classes, CLASSES);
        assert_eq!(a.extensions.len(), AUDIO_EXTENSIONS.len());
        let entries = a.entries();
        assert_eq!(entries.len(), 8 + 4 * AUDIO_EXTENSIONS.len());
        let has = |key: String, name: &str, data: &str| {
            entries
                .iter()
                .any(|e| e.key == key && e.name == name && e.data == data)
        };
        for ext in AUDIO_EXTENSIONS {
            let c = CLASSES;
            assert!(
                has(format!(r"{c}\.{ext}\OpenWithProgids"), PROG_ID, ""),
                "{ext}"
            );
            assert!(
                has(
                    format!(r"{c}\Applications\lorem.exe\SupportedTypes"),
                    &format!(".{ext}"),
                    ""
                ),
                "{ext}"
            );
            let verb = format!(r"{c}\SystemFileAssociations\.{ext}\shell\Lorem.Enqueue");
            assert!(has(verb.clone(), "", "Enqueue in Lorem"), "{ext}");
            assert!(has(format!(r"{verb}\command"), "", ENQUEUE), "{ext}");
        }
    }

    #[test]
    fn unregister_restores_the_registry_exactly() {
        let before = other_programs();
        let mut reg = before.clone();
        let a = Associations::new(EXE);
        a.register(&mut reg).unwrap();
        assert_ne!(reg, before);
        assert!(a.is_registered(&reg));
        // Registering keeps what other programs wrote into the shared keys.
        let c = CLASSES;
        assert_eq!(
            reg.get_string(&format!(r"{c}\.mp3"), "").as_deref(),
            Some("WMP11.AssocFile.MP3")
        );
        assert_eq!(
            reg.get_string(&format!(r"{c}\.flac\OpenWithProgids"), "OtherPlayer.FLAC")
                .as_deref(),
            Some("")
        );
        assert!(reg.key_exists(&format!(
            r"{c}\SystemFileAssociations\.flac\shell\Other.Play\command"
        )));
        a.unregister(&mut reg).unwrap();
        assert_eq!(reg, before);
    }

    #[test]
    fn unregister_on_a_clean_registry_leaves_nothing() {
        let mut reg = classes_only();
        let a = Associations::new(EXE);
        a.register(&mut reg).unwrap();
        a.unregister(&mut reg).unwrap();
        assert_eq!(reg, classes_only());
        // Unregistering again (nothing left) is fine too.
        a.unregister(&mut reg).unwrap();
        assert_eq!(reg, classes_only());
    }

    #[test]
    fn registering_again_is_idempotent() {
        let a = Associations::new(EXE);
        let mut once = other_programs();
        a.register(&mut once).unwrap();
        let mut twice = once.clone();
        a.register(&mut twice).unwrap();
        assert_eq!(twice, once);
        // After the program moved, registering again leaves only the new paths.
        let mut moved = other_programs();
        Associations::new(r"C:\Old place\lorem.exe")
            .register(&mut moved)
            .unwrap();
        a.register(&mut moved).unwrap();
        assert_eq!(moved, once);
    }

    #[test]
    fn registering_removes_an_older_layout() {
        let c = CLASSES;
        let mut reg = classes_only();
        reg.set_string(
            &format!(r"{c}\Lorem.AudioFile\shell\enqueue\command"),
            "",
            "old",
        )
        .unwrap();
        reg.set_string(
            &format!(r"{c}\Applications\lorem.exe\SupportedTypes"),
            ".xyz",
            "",
        )
        .unwrap();
        let a = assoc(EXE, &["flac"]);
        a.register(&mut reg).unwrap();
        assert!(!reg.key_exists(&format!(r"{c}\Lorem.AudioFile\shell\enqueue")));
        assert_eq!(
            reg.get_string(
                &format!(r"{c}\Applications\lorem.exe\SupportedTypes"),
                ".xyz"
            ),
            None
        );
        let mut fresh = classes_only();
        a.register(&mut fresh).unwrap();
        assert_eq!(reg, fresh);
    }

    #[test]
    fn registered_only_when_complete_and_for_this_program() {
        let c = CLASSES;
        let a = Associations::new(EXE);
        let mut reg = other_programs();
        assert!(!a.is_registered(&reg));
        a.register(&mut reg).unwrap();
        assert!(a.is_registered(&reg));
        assert!(!Associations::new(r"D:\Elsewhere\lorem.exe").is_registered(&reg));
        let mut partial = reg.clone();
        partial
            .delete_value(&format!(r"{c}\.opus\OpenWithProgids"), PROG_ID)
            .unwrap();
        assert!(!a.is_registered(&partial));
        a.unregister(&mut reg).unwrap();
        assert!(!a.is_registered(&reg));
    }

    #[test]
    fn texts_follow_the_language_and_either_counts_as_registered() {
        let c = CLASSES;
        let a = Associations::new(EXE);
        let en = a.entries_in(Lang::En);
        let tr = a.entries_in(Lang::Tr);
        let data = |entries: &[Entry], key: String| {
            entries
                .iter()
                .find(|e| e.key == key && e.name.is_empty())
                .map(|e| e.data.clone())
        };
        let open = format!(r"{c}\{PROG_ID}\shell\open");
        assert_eq!(data(&en, open.clone()).as_deref(), Some("Play in Lorem"));
        let turkish = data(&tr, open).unwrap_or_default();
        assert!(!turkish.is_empty() && turkish != "Play in Lorem");
        // Same keys in the same order; only the texts differ.
        assert_eq!(en.len(), tr.len());
        assert!(en
            .iter()
            .zip(&tr)
            .all(|(x, y)| (&x.key, &x.name) == (&y.key, &y.name)));
        // Registered in Turkish (before a language change): still registered.
        let mut reg = other_programs();
        for e in &tr {
            reg.set_string(&e.key, &e.name, &e.data).unwrap();
        }
        assert!(a.is_registered(&reg));
    }

    #[test]
    fn installer_switches_read_the_language_setting() {
        assert_eq!(
            language_in("[general]\nlanguage = \"tr\"\n"),
            Some(Language::Tr)
        );
        assert_eq!(
            language_in("[general]\nlanguage = \"EN\"\n"),
            Some(Language::En)
        );
        assert_eq!(language_in("[general]\nlayout = \"classic\"\n"), None);
        assert_eq!(language_in("[general]\nlanguage = \"xx\"\n"), None);
        assert_eq!(language_in("not toml ["), None);
    }

    /// Fails writes after `writes_left` of them, and deleting the ProgID when
    /// `deny_prog_id` is set; everything else goes to the inner registry.
    struct Failing {
        inner: MemRegistry,
        writes_left: usize,
        deny_prog_id: bool,
    }

    fn denied(key: &str) -> SysError {
        SysError::new(
            0x80070005_u32 as i32,
            format!("HKCU\\{key}: Access is denied."),
        )
    }

    impl Registry for Failing {
        fn set_string(&mut self, key: &str, name: &str, data: &str) -> SysResult<()> {
            if self.writes_left == 0 {
                return Err(denied(key));
            }
            self.writes_left -= 1;
            self.inner.set_string(key, name, data)
        }
        fn set_dword(&mut self, key: &str, name: &str, data: u32) -> SysResult<()> {
            self.inner.set_dword(key, name, data)
        }
        fn get_string(&self, key: &str, name: &str) -> Option<String> {
            self.inner.get_string(key, name)
        }
        fn get_dword(&self, key: &str, name: &str) -> Option<u32> {
            self.inner.get_dword(key, name)
        }
        fn delete_value(&mut self, key: &str, name: &str) -> SysResult<()> {
            self.inner.delete_value(key, name)
        }
        fn delete_tree(&mut self, key: &str) -> SysResult<()> {
            if self.deny_prog_id && key.ends_with(PROG_ID) {
                return Err(denied(key));
            }
            self.inner.delete_tree(key)
        }
        fn delete_key_if_empty(&mut self, key: &str) -> SysResult<()> {
            self.inner.delete_key_if_empty(key)
        }
        fn key_exists(&self, key: &str) -> bool {
            self.inner.key_exists(key)
        }
    }

    #[test]
    fn errors_are_reported() {
        let a = Associations::new(EXE);
        let mut reg = Failing {
            inner: classes_only(),
            writes_left: 3,
            deny_prog_id: false,
        };
        let e = a.register(&mut reg).unwrap_err();
        assert!(
            e.message.contains(r"Lorem.AudioFile\shell\open\command"),
            "{e}"
        );
        assert!(!a.is_registered(&reg));
        // Unregistering goes on past a failure and reports it.
        let mut reg = Failing {
            inner: other_programs(),
            writes_left: usize::MAX,
            deny_prog_id: false,
        };
        a.register(&mut reg).unwrap();
        reg.deny_prog_id = true;
        let e = a.unregister(&mut reg).unwrap_err();
        assert!(e.message.ends_with("Access is denied."), "{e}");
        let c = CLASSES;
        assert!(reg.key_exists(&format!(r"{c}\Lorem.AudioFile")));
        assert!(!reg.key_exists(&format!(r"{c}\Applications\lorem.exe")));
        assert_eq!(
            reg.get_string(&format!(r"{c}\.mp3\OpenWithProgids"), PROG_ID),
            None
        );
    }

    #[test]
    fn mem_registry_behaves_like_the_registry() {
        let mut r = MemRegistry::new();
        r.set_string(r"A\B\C", "Name", "x").unwrap();
        // Parents exist; names are case-insensitive.
        assert!(r.key_exists("A") && r.key_exists(r"a\b") && r.key_exists(r"A\B\C"));
        assert_eq!(r.get_string(r"a\b\c", "NAME").as_deref(), Some("x"));
        assert_eq!(r.get_dword(r"A\B\C", "Name"), None);
        r.set_dword(r"A\B\C", "NAME", 7).unwrap();
        assert_eq!(r.get_dword(r"A\B\C", "Name"), Some(7));
        assert_eq!(r.get_string(r"A\B\C", "Name"), None);
        // A key with a value or a subkey is not empty.
        r.delete_key_if_empty(r"A\B\C").unwrap();
        r.delete_key_if_empty(r"A\B").unwrap();
        assert!(r.key_exists(r"A\B\C"));
        r.delete_value(r"A\B\C", "name").unwrap();
        r.delete_key_if_empty(r"A\B\C").unwrap();
        assert!(!r.key_exists(r"A\B\C") && r.key_exists(r"A\B"));
        // Trees go with their subkeys only, not with keys sharing a prefix.
        r.set_string(r"S\.mp3\X", "", "1").unwrap();
        r.set_string(r"S\.mp3x", "", "2").unwrap();
        r.delete_tree(r"S\.MP3").unwrap();
        assert!(!r.key_exists(r"S\.mp3") && !r.key_exists(r"S\.mp3\X"));
        assert_eq!(r.get_string(r"S\.mp3x", "").as_deref(), Some("2"));
        // Missing keys and values are not errors.
        r.delete_value("Nope", "x").unwrap();
        r.delete_tree("Nope").unwrap();
        r.delete_key_if_empty("Nope").unwrap();
    }

    /// The real registry, under a throwaway key that the test deletes again; run
    /// with `cargo test --lib real_registry_round_trip -- --ignored`.
    #[test]
    #[ignore = "writes HKCU\\Software\\Lorem-test-<pid> and deletes it again"]
    fn real_registry_round_trip() {
        struct Cleanup(String);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = Hkcu.delete_tree(&self.0);
            }
        }
        let root = format!(r"Software\Lorem-test-{}", std::process::id());
        let _cleanup = Cleanup(root.clone());
        let classes = format!(r"{root}\Classes");
        let mut reg = Hkcu;
        assert!(!reg.key_exists(&root));
        let a = Associations {
            classes: classes.clone(),
            exe: EXE.to_string(),
            extensions: vec!["flac".to_string(), "mp3".to_string()],
        };
        // Another program's values in a shared key.
        let progids = format!(r"{classes}\.mp3\OpenWithProgids");
        reg.set_string(&progids, "Other.mp3", "").unwrap();
        reg.set_dword(&format!(r"{classes}\.mp3"), "Flags", 7)
            .unwrap();
        assert!(!a.is_registered(&reg));
        a.register(&mut reg).unwrap();
        a.register(&mut reg).unwrap();
        assert!(a.is_registered(&reg));
        for e in a.entries() {
            assert_eq!(
                reg.get_string(&e.key, &e.name).as_deref(),
                Some(e.data.as_str()),
                "{e:?}"
            );
        }
        a.unregister(&mut reg).unwrap();
        assert!(!a.is_registered(&reg));
        for gone in [
            "Lorem.AudioFile",
            "Applications",
            "SystemFileAssociations",
            ".flac",
        ] {
            assert!(!reg.key_exists(&format!(r"{classes}\{gone}")), "{gone}");
        }
        assert_eq!(reg.get_string(&progids, PROG_ID), None);
        assert_eq!(reg.get_string(&progids, "Other.mp3").as_deref(), Some(""));
        assert_eq!(reg.get_dword(&format!(r"{classes}\.mp3"), "Flags"), Some(7));
        // Missing keys and values are not errors.
        reg.delete_value(&format!(r"{root}\Nope"), "x").unwrap();
        reg.delete_tree(&format!(r"{root}\Nope")).unwrap();
        reg.delete_key_if_empty(&format!(r"{root}\Nope")).unwrap();
        reg.delete_tree(&root).unwrap();
        assert!(!reg.key_exists(&root));
    }
}

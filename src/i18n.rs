//! Interface texts (README §18): `locales/en.toml` and `locales/tr.toml` map keys
//! to texts and are embedded with `include_str!`. `t!("menu.file")` gives the text
//! of the current language; a key missing there falls back to English, and a key
//! missing in English shows the key itself (a test keeps both files complete).
//!
//! * `t!("key")` → `&'static str`.
//! * `t!("key", name = value, …)` → `String`, every `{name}` in the text replaced
//!   by `value` (`Display`); `{{` and `}}` are literal braces.
//! * `tn!("key", n)` / `tn!("key", n, name = value, …)`: plural forms — the text of
//!   `key.one` when `n == 1` in English, else `key.other`; `{n}` is `n`. Turkish
//!   has one form: `key.other` (`key.one` may exist for symmetry).
//!
//! The language is process-wide ([`set_lang`]); changing it needs no restart —
//! the windows lay themselves out and paint again, reading the texts anew.
//! Numbers and dates are formatted the same in every language (§18, §6.3).

use std::collections::HashMap;
use std::fmt::{Display, Write as _};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

use crate::config::settings::Language;

/// An interface language.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum Lang {
    #[default]
    En,
    Tr,
}

impl Lang {
    /// `language` from the settings: `auto` follows the Windows display
    /// language (`GetUserDefaultUILanguage`: Turkish → tr, anything else → en).
    pub fn resolve(setting: Language) -> Lang {
        match setting {
            Language::En => Lang::En,
            Language::Tr => Lang::Tr,
            Language::Auto => {
                if crate::sys::process::ui_language_is_turkish() {
                    Lang::Tr
                } else {
                    Lang::En
                }
            }
        }
    }

    /// Two-letter code (`en`, `tr`).
    pub fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Tr => "tr",
        }
    }
}

static LANG: AtomicU8 = AtomicU8::new(0);

/// Makes `lang` the interface language of the process.
pub fn set_lang(lang: Lang) {
    LANG.store(lang as u8, Ordering::Relaxed);
}

/// The interface language of the process.
pub fn lang() -> Lang {
    match LANG.load(Ordering::Relaxed) {
        1 => Lang::Tr,
        _ => Lang::En,
    }
}

const EN_SRC: &str = include_str!("../locales/en.toml");
const TR_SRC: &str = include_str!("../locales/tr.toml");

type Table = HashMap<String, String>;

fn en_table() -> &'static Table {
    static EN: OnceLock<Table> = OnceLock::new();
    EN.get_or_init(|| parse(EN_SRC))
}

fn tr_table() -> &'static Table {
    static TR: OnceLock<Table> = OnceLock::new();
    TR.get_or_init(|| parse(TR_SRC))
}

fn table(lang: Lang) -> &'static Table {
    match lang {
        Lang::En => en_table(),
        Lang::Tr => tr_table(),
    }
}

/// Flattens a locale file into `section.key` → text. A file that is not valid
/// TOML gives an empty table (the English fallback, or the keys, show instead);
/// the tests parse both files strictly.
pub fn parse(src: &str) -> Table {
    let mut out = Table::new();
    if let Ok(value) = src.parse::<toml::Table>() {
        flatten("", &value, &mut out);
    }
    out
}

fn flatten(prefix: &str, table: &toml::Table, out: &mut Table) {
    for (k, v) in table {
        let key = if prefix.is_empty() {
            k.clone()
        } else {
            format!("{prefix}.{k}")
        };
        match v {
            toml::Value::String(s) => {
                out.insert(key, s.clone());
            }
            toml::Value::Table(t) => flatten(&key, t, out),
            _ => {}
        }
    }
}

/// The text of `key` in the current language (English, then the key itself, when
/// missing).
pub fn text(key: &'static str) -> &'static str {
    text_in(lang(), key)
}

/// The text of `key` in `lang`.
pub fn text_in(lang: Lang, key: &'static str) -> &'static str {
    if let Some(s) = table(lang).get(key) {
        return s.as_str();
    }
    match en_table().get(key) {
        Some(s) => s.as_str(),
        None => key,
    }
}

/// The plural form of `base` for `n` in the current language.
pub fn plural(base: &'static str, n: u64) -> &'static str {
    plural_in(lang(), base, n)
}

/// The plural form of `base` for `n` in `lang`: `base.one` / `base.other`.
pub fn plural_in(lang: Lang, base: &'static str, n: u64) -> &'static str {
    let one = n == 1 && lang == Lang::En;
    let key = format!("{base}.{}", if one { "one" } else { "other" });
    if let Some(s) = table(lang).get(&key) {
        return s.as_str();
    }
    match en_table().get(&key) {
        Some(s) => s.as_str(),
        None => base,
    }
}

/// `text` with every `{name}` replaced by its argument; unknown names stay as
/// they are, `{{` / `}}` are single braces.
pub fn format(text: &str, args: &[(&str, &dyn Display)]) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let mut rest = text;
    while let Some(i) = rest.find(['{', '}']) {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        if let Some(after) = tail.strip_prefix("{{") {
            out.push('{');
            rest = after;
        } else if let Some(after) = tail.strip_prefix("}}") {
            out.push('}');
            rest = after;
        } else if let (true, Some(end)) = (tail.starts_with('{'), tail.find('}')) {
            let name = &tail[1..end];
            match args.iter().find(|(n, _)| *n == name) {
                Some((_, v)) => {
                    let _ = write!(out, "{v}");
                }
                None => out.push_str(&tail[..=end]),
            }
            rest = &tail[end + 1..];
        } else {
            out.push_str(&tail[..1]);
            rest = &tail[1..];
        }
    }
    out.push_str(rest);
    out
}

/// Upper case with the Turkish dotted/dotless i rules when the interface is
/// Turkish (`i` → `İ`, `ı` → `I`), plain Unicode rules otherwise (§18).
pub fn to_upper(s: &str) -> String {
    to_upper_in(lang(), s)
}

pub fn to_upper_in(lang: Lang, s: &str) -> String {
    if lang != Lang::Tr {
        return s.to_uppercase();
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            'i' => out.push('İ'),
            'ı' => out.push('I'),
            _ => out.extend(c.to_uppercase()),
        }
    }
    out
}

/// Lower case with the Turkish rules when the interface is Turkish (`I` → `ı`,
/// `İ` → `i`), plain Unicode rules otherwise.
pub fn to_lower(s: &str) -> String {
    to_lower_in(lang(), s)
}

pub fn to_lower_in(lang: Lang, s: &str) -> String {
    if lang != Lang::Tr {
        return s.to_lowercase();
    }
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            'I' => out.push('ı'),
            'İ' => out.push('i'),
            _ => out.extend(c.to_lowercase()),
        }
    }
    out
}

/// `t!("key")` → `&'static str`; `t!("key", name = value, …)` → `String`.
#[macro_export]
macro_rules! t {
    ($key:literal) => {
        $crate::i18n::text($key)
    };
    ($key:literal, $($name:ident = $value:expr),+ $(,)?) => {
        $crate::i18n::format(
            $crate::i18n::text($key),
            &[$((stringify!($name), &$value as &dyn ::std::fmt::Display)),+],
        )
    };
}

/// `tn!("key", n)` / `tn!("key", n, name = value, …)` → `String`: the plural form
/// of `key` for `n`, with `{n}` and the other arguments filled in.
#[macro_export]
macro_rules! tn {
    ($key:literal, $n:expr) => {{
        let n = $n;
        $crate::i18n::format(
            $crate::i18n::plural($key, n as u64),
            &[("n", &n as &dyn ::std::fmt::Display)],
        )
    }};
    ($key:literal, $n:expr, $($name:ident = $value:expr),+ $(,)?) => {{
        let n = $n;
        $crate::i18n::format(
            $crate::i18n::plural($key, n as u64),
            &[
                ("n", &n as &dyn ::std::fmt::Display),
                $((stringify!($name), &$value as &dyn ::std::fmt::Display)),+
            ],
        )
    }};
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::Path;

    fn strict(src: &str, name: &str) -> Table {
        let value: toml::Table = src
            .parse()
            .unwrap_or_else(|e| panic!("{name} is not valid TOML: {e}"));
        let mut out = Table::new();
        flatten("", &value, &mut out);
        out
    }

    #[test]
    fn locale_files_parse_and_have_the_same_keys() {
        let en = strict(EN_SRC, "locales/en.toml");
        let tr = strict(TR_SRC, "locales/tr.toml");
        let en_keys: BTreeSet<&String> = en.keys().collect();
        let tr_keys: BTreeSet<&String> = tr.keys().collect();
        let missing: Vec<_> = en_keys.difference(&tr_keys).collect();
        let extra: Vec<_> = tr_keys.difference(&en_keys).collect();
        assert!(missing.is_empty(), "keys missing in tr.toml: {missing:?}");
        assert!(extra.is_empty(), "keys only in tr.toml: {extra:?}");
        for (k, v) in &tr {
            assert!(!v.trim().is_empty(), "empty Turkish text for {k}");
        }
    }

    /// Every `t!("…")` / `tn!("…", …)` in the sources names a key of en.toml
    /// (`tn!` needs `.one` and `.other`), so no text is ever missing (§22 Phase 16).
    #[test]
    fn every_key_used_in_the_code_exists() {
        let en = strict(EN_SRC, "locales/en.toml");
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut missing = BTreeSet::new();
        let mut files = Vec::new();
        collect_rs(&root, &mut files);
        assert!(!files.is_empty());
        for f in files {
            let src = std::fs::read_to_string(&f).unwrap_or_default();
            for (plural, key) in keys_in(&src) {
                let ok = if plural {
                    en.contains_key(&format!("{key}.one"))
                        && en.contains_key(&format!("{key}.other"))
                } else {
                    en.contains_key(&key)
                };
                if !ok && key != "key" {
                    missing.insert(format!("{}: {key}", f.display()));
                }
            }
        }
        assert!(
            missing.is_empty(),
            "keys not in locales/en.toml: {missing:#?}"
        );
    }

    fn collect_rs(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                collect_rs(&p, out);
            } else if p.extension().is_some_and(|x| x == "rs") {
                out.push(p);
            }
        }
    }

    /// `(is_plural, key)` of every `t!("key"` / `tn!("key"` in `src`, outside
    /// comment lines (examples in docs).
    fn keys_in(src: &str) -> Vec<(bool, String)> {
        let code: String = src
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut out = Vec::new();
        for (macro_name, plural) in [("tn!(\"", true), ("t!(\"", false)] {
            let mut rest = code.as_str();
            while let Some(i) = rest.find(macro_name) {
                let before = rest[..i].chars().next_back();
                let after = &rest[i + macro_name.len()..];
                rest = after;
                // `t!(` must not be the tail of another macro (`tn!(` is handled
                // separately, `format!(` cannot match).
                if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                    continue;
                }
                if let Some(end) = after.find('"') {
                    out.push((plural, after[..end].to_string()));
                }
            }
        }
        out
    }

    #[test]
    fn texts_fall_back_to_english_then_to_the_key() {
        let en = strict(EN_SRC, "locales/en.toml");
        let (k, v) = en.iter().next().expect("en.toml has keys");
        let key: &'static str = Box::leak(k.clone().into_boxed_str());
        assert_eq!(text_in(Lang::En, key), v);
        assert_eq!(text_in(Lang::En, "no.such.key"), "no.such.key");
        assert_eq!(text_in(Lang::Tr, "no.such.key"), "no.such.key");
    }

    #[test]
    fn format_fills_named_arguments() {
        assert_eq!(format("{n} tracks", &[("n", &46)]), "46 tracks");
        assert_eq!(
            format("{a} – {b}", &[("a", &"Aster Lane"), ("b", &"Porch Light")]),
            "Aster Lane – Porch Light"
        );
        assert_eq!(format("{{x}} {y}", &[]), "{x} {y}");
        assert_eq!(format("unclosed {", &[]), "unclosed {");
        assert_eq!(format("ünïcödé {n}", &[("n", &1)]), "ünïcödé 1");
    }

    #[test]
    fn plural_forms() {
        let en = strict(EN_SRC, "locales/en.toml");
        let tr = strict(TR_SRC, "locales/tr.toml");
        // Every `.one` has an `.other` in both files.
        for t in [&en, &tr] {
            for k in t.keys().filter(|k| k.ends_with(".one")) {
                let other = format!("{}.other", k.trim_end_matches(".one"));
                assert!(t.contains_key(&other), "{k} without {other}");
            }
        }
    }

    #[test]
    fn turkish_case_rules() {
        assert_eq!(to_upper_in(Lang::Tr, "istanbul ılık"), "İSTANBUL ILIK");
        assert_eq!(to_lower_in(Lang::Tr, "İSTANBUL ILIK"), "istanbul ılık");
        assert_eq!(to_upper_in(Lang::En, "istanbul"), "ISTANBUL");
        assert_eq!(to_lower_in(Lang::En, "ISTANBUL"), "istanbul");
    }

    #[test]
    fn resolve_follows_the_setting() {
        assert_eq!(Lang::resolve(Language::En), Lang::En);
        assert_eq!(Lang::resolve(Language::Tr), Lang::Tr);
        let auto = Lang::resolve(Language::Auto);
        assert_eq!(
            auto == Lang::Tr,
            crate::sys::process::ui_language_is_turkish()
        );
    }
}

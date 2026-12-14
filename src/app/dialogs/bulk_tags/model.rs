//! The bulk tag editor without its window (Faz 28): the operation list as the
//! window edits it ([`OpEntry`], kept in `state.toml` `[bulk_tags]`), the
//! engine operations it stands for (`tags::bulk`), the preview rows and every
//! text in both languages, the MusicBrainz proposal and the Apply / Undo
//! bookkeeping. Nothing here touches a window, a file or the network: the
//! window (`super`) draws a [`Model`] and the tests drive it directly.

use crate::app::bulk_mb::{Answer, Request};
use crate::app::tagedit::fields_from_info;
use crate::config::state::{BulkOpState, BulkTagsState};
use crate::i18n::{self, Lang};
use crate::library::track::TrackInfo;
use crate::net::http::NetError;
use crate::playlist::titleformat::{Problem, ProblemKind};
use crate::tags::bulk::{
    self, Batch, CaseMode, ChangeError, FieldChange, Item, Note, NoteKind, Op, OpErrorKind,
    Preview, Restart, Target, TextLang, Value,
};
use crate::tags::fields::{self, Fields, STANDARD};
use crate::tags::filename::PatternError;
use crate::tags::musicbrainz::{
    self as mb, LocalTrack, MbError, Medium, MediumInfo, Release, ReleaseCandidate, Track,
    TrackMatch,
};
use crate::util::regex::RegexErrorKind;
use std::collections::{HashMap, VecDeque};
use std::fmt::Display;

/// Most operations the window keeps.
pub const MAX_OPS: usize = 32;

/// The pattern a new "Tags from file name" operation starts with.
const DEFAULT_PATTERN: &str = "%tracknumber% - %title%";

/// What an operation of the window does: the engine's operations it offers,
/// plus Fill down.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Set,
    Replace,
    Case,
    Number,
    /// The first file's value to the others: an [`Op::Set`] of that value.
    FillDown,
    FromFileName,
    Tidy,
    Copy,
    Swap,
    Remove,
}

/// The kinds in the order the window lists them.
pub const KINDS: [Kind; 10] = [
    Kind::Set,
    Kind::Replace,
    Kind::Case,
    Kind::Number,
    Kind::FillDown,
    Kind::FromFileName,
    Kind::Tidy,
    Kind::Copy,
    Kind::Swap,
    Kind::Remove,
];

/// The case modes in the order the window lists them.
pub const CASES: [CaseMode; 4] = [
    CaseMode::Title,
    CaseMode::Upper,
    CaseMode::Lower,
    CaseMode::Sentence,
];

/// The case rules in the order the window lists them.
pub const TEXT_LANGS: [TextLang; 3] = [TextLang::Auto, TextLang::English, TextLang::Turkish];

/// The numbering runs in the order the window lists them.
pub const RESTARTS: [Restart; 3] = [Restart::Never, Restart::PerDisc, Restart::PerAlbum];

/// A row of the operation editor.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Ctl {
    /// The operation's kind (combo).
    Kind,
    /// The field (combo; "All fields" for some kinds).
    Field,
    /// Copy's target, Swap's other field (combo).
    Field2,
    /// Value, text to find or pattern (text box).
    Text,
    /// Replacement (text box).
    Text2,
    Case,
    Lang,
    Restart,
}

/// A check box of the operation editor.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum Flag {
    Template,
    OnlyIfEmpty,
    Regex,
    MatchCase,
    All,
    Total,
    Quotes,
    Dashes,
}

impl Kind {
    /// The `kind` key in `state.toml`.
    pub fn key(self) -> &'static str {
        match self {
            Kind::Set => "set",
            Kind::Replace => "replace",
            Kind::Case => "case",
            Kind::Number => "number",
            Kind::FillDown => "fill_down",
            Kind::FromFileName => "from_file_name",
            Kind::Tidy => "tidy",
            Kind::Copy => "copy",
            Kind::Swap => "swap",
            Kind::Remove => "remove",
        }
    }

    pub fn parse(s: &str) -> Option<Kind> {
        let s = s.trim();
        KINDS.iter().copied().find(|k| k.key() == s)
    }

    /// "All fields" is one of its field choices.
    pub fn takes_all(self) -> bool {
        matches!(self, Kind::Replace | Kind::Case | Kind::Tidy)
    }

    /// Its editor rows, top to bottom.
    pub fn rows(self) -> &'static [Ctl] {
        match self {
            Kind::Set => &[Ctl::Kind, Ctl::Field, Ctl::Text],
            Kind::Replace => &[Ctl::Kind, Ctl::Field, Ctl::Text, Ctl::Text2],
            Kind::Case => &[Ctl::Kind, Ctl::Field, Ctl::Case, Ctl::Lang],
            Kind::Number => &[Ctl::Kind, Ctl::Restart],
            Kind::FromFileName => &[Ctl::Kind, Ctl::Text],
            Kind::FillDown | Kind::Tidy | Kind::Remove => &[Ctl::Kind, Ctl::Field],
            Kind::Copy | Kind::Swap => &[Ctl::Kind, Ctl::Field, Ctl::Field2],
        }
    }

    /// Its check boxes.
    pub fn flags(self) -> &'static [Flag] {
        match self {
            Kind::Set => &[Flag::Template, Flag::OnlyIfEmpty],
            Kind::Replace => &[Flag::Regex, Flag::MatchCase, Flag::All],
            Kind::Number => &[Flag::Total],
            Kind::FillDown | Kind::Copy => &[Flag::OnlyIfEmpty],
            Kind::Tidy => &[Flag::Quotes, Flag::Dashes],
            Kind::Case | Kind::FromFileName | Kind::Swap | Kind::Remove => &[],
        }
    }

    fn has_field(self) -> bool {
        self.rows().contains(&Ctl::Field)
    }
}

/// One operation as the window edits it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpEntry {
    pub kind: Kind,
    /// Canonical field name; empty: all fields (kinds that [`Kind::takes_all`]).
    pub field: String,
    /// Copy: the field written; Swap: the other field.
    pub field2: String,
    /// Set: the value or template; Replace: the text to find; Tags from file
    /// name: the pattern.
    pub text: String,
    /// Replace: the replacement.
    pub text2: String,
    pub template: bool,
    pub only_if_empty: bool,
    pub regex: bool,
    pub match_case: bool,
    /// Replace every occurrence (else the first one of each value).
    pub all: bool,
    pub case: CaseMode,
    pub lang: TextLang,
    /// Number tracks: Total tracks too.
    pub total: bool,
    pub restart: Restart,
    pub quotes: bool,
    pub dashes: bool,
}

impl OpEntry {
    /// A new operation of `kind` with the window's defaults.
    pub fn new(kind: Kind) -> OpEntry {
        let mut e = OpEntry {
            kind,
            field: String::new(),
            field2: String::new(),
            text: String::new(),
            text2: String::new(),
            template: false,
            only_if_empty: false,
            regex: false,
            match_case: false,
            all: true,
            case: CaseMode::Title,
            lang: TextLang::Auto,
            total: true,
            restart: Restart::PerDisc,
            quotes: true,
            dashes: false,
        };
        match kind {
            Kind::Set => e.field = fields::ALBUM_ARTIST.into(),
            Kind::Case => e.field = fields::TITLE.into(),
            Kind::FillDown => e.field = fields::ALBUM.into(),
            Kind::FromFileName => e.text = DEFAULT_PATTERN.into(),
            Kind::Copy => {
                e.field = fields::ARTIST.into();
                e.field2 = fields::ALBUM_ARTIST.into();
                e.only_if_empty = true;
            }
            Kind::Swap => {
                e.field = fields::ARTIST.into();
                e.field2 = fields::TITLE.into();
            }
            Kind::Remove => e.field = fields::COMMENT.into(),
            Kind::Replace | Kind::Number | Kind::Tidy => {}
        }
        e
    }

    /// The operation turned into `kind`: that kind's defaults, keeping the
    /// field when the new kind has one that fits.
    pub fn with_kind(&self, kind: Kind) -> OpEntry {
        let mut e = OpEntry::new(kind);
        if kind.has_field() && self.kind.has_field() && (!self.field.is_empty() || kind.takes_all())
        {
            e.field = self.field.clone();
        }
        e
    }

    pub fn flag(&self, f: Flag) -> bool {
        match f {
            Flag::Template => self.template,
            Flag::OnlyIfEmpty => self.only_if_empty,
            Flag::Regex => self.regex,
            Flag::MatchCase => self.match_case,
            Flag::All => self.all,
            Flag::Total => self.total,
            Flag::Quotes => self.quotes,
            Flag::Dashes => self.dashes,
        }
    }

    pub fn toggle(&mut self, f: Flag) {
        let v = match f {
            Flag::Template => &mut self.template,
            Flag::OnlyIfEmpty => &mut self.only_if_empty,
            Flag::Regex => &mut self.regex,
            Flag::MatchCase => &mut self.match_case,
            Flag::All => &mut self.all,
            Flag::Total => &mut self.total,
            Flag::Quotes => &mut self.quotes,
            Flag::Dashes => &mut self.dashes,
        };
        *v = !*v;
    }

    /// The engine operation; Fill down sets `fill` (the first file's value).
    pub fn to_op(&self, fill: &str) -> Op {
        let target = || {
            if self.field.trim().is_empty() {
                Target::All
            } else {
                Target::Fields(vec![self.field.clone()])
            }
        };
        match self.kind {
            // No value: skipped with the engine's "no value" error rather than
            // clearing the field in every file (Remove field does that).
            Kind::Set if self.text.trim().is_empty() => Op::RemoveValue {
                field: self.field.clone(),
                value: String::new(),
            },
            Kind::Set => Op::Set {
                field: self.field.clone(),
                value: if self.template {
                    Value::Template(self.text.clone())
                } else {
                    Value::Text(self.text.clone())
                },
                only_if_empty: self.only_if_empty,
            },
            Kind::FillDown => Op::Set {
                field: self.field.clone(),
                value: Value::Text(fill.to_string()),
                only_if_empty: self.only_if_empty,
            },
            Kind::Replace => Op::Replace {
                target: target(),
                find: self.text.clone(),
                with: self.text2.clone(),
                regex: self.regex,
                ignore_case: !self.match_case,
                all: self.all,
            },
            Kind::Case => Op::Case {
                target: target(),
                mode: self.case,
                lang: self.lang,
            },
            Kind::Number => Op::Number {
                total: self.total,
                restart: self.restart,
            },
            Kind::FromFileName => Op::FromFileName {
                pattern: self.text.clone(),
            },
            Kind::Tidy => Op::Whitespace {
                target: target(),
                quotes: self.quotes,
                dashes: self.dashes,
            },
            Kind::Copy => Op::Copy {
                from: self.field.clone(),
                to: self.field2.clone(),
                only_if_empty: self.only_if_empty,
            },
            Kind::Swap => Op::Swap {
                a: self.field.clone(),
                b: self.field2.clone(),
            },
            Kind::Remove => Op::Remove {
                fields: if self.field.trim().is_empty() {
                    Vec::new()
                } else {
                    vec![self.field.clone()]
                },
            },
        }
    }
}

/// Inserts `e` after `sel` (at the end without a selection): its index, or
/// `None` when the list is full.
pub fn insert_op(ops: &mut Vec<OpEntry>, sel: Option<usize>, e: OpEntry) -> Option<usize> {
    if ops.len() >= MAX_OPS {
        return None;
    }
    let at = sel.map_or(ops.len(), |i| (i + 1).min(ops.len()));
    ops.insert(at, e);
    Some(at)
}

/// Removes operation `i`: the operation to select next (the one that took
/// its place, else the new last one), `None` when the list is empty.
pub fn remove_op(ops: &mut Vec<OpEntry>, i: usize) -> Option<usize> {
    if i < ops.len() {
        ops.remove(i);
    }
    ops.len().checked_sub(1).map(|last| i.min(last))
}

/// Moves operation `i` one place up or down: its new index.
pub fn move_op(ops: &mut [OpEntry], i: usize, up: bool) -> usize {
    if up && i > 0 && i < ops.len() {
        ops.swap(i, i - 1);
        i - 1
    } else if !up && i + 1 < ops.len() {
        ops.swap(i, i + 1);
        i + 1
    } else {
        i
    }
}

/// The engine operations of `entries` for `items` (Fill down takes the
/// first item's value as the operations before it leave it).
pub fn engine_ops(entries: &[OpEntry], items: &[Item]) -> Vec<Op> {
    let mut ops = Vec::with_capacity(entries.len());
    for e in entries {
        let fill = if e.kind == Kind::FillDown {
            first_value(items.first(), &ops, &e.field)
        } else {
            String::new()
        };
        ops.push(e.to_op(&fill));
    }
    ops
}

/// The value of `field` in `first` after `ops` (several values joined with
/// `; `); empty without an item or a value.
pub fn first_value(first: Option<&Item>, ops: &[Op], field: &str) -> String {
    let Some(item) = first else {
        return String::new();
    };
    let Some(name) = fields::canonical_name(field) else {
        return String::new();
    };
    let p = bulk::preview(std::slice::from_ref(item), ops);
    if let Some(c) = p
        .items
        .first()
        .and_then(|i| i.changes.iter().find(|c| c.name == name))
    {
        return fields::join(&c.new);
    }
    item.fields
        .get(&name)
        .map(|v| fields::join(v))
        .unwrap_or_default()
}

// ---- state.toml ----

fn case_key(c: CaseMode) -> &'static str {
    match c {
        CaseMode::Title => "title",
        CaseMode::Upper => "upper",
        CaseMode::Lower => "lower",
        CaseMode::Sentence => "sentence",
    }
}

fn parse_case(s: &str) -> Option<CaseMode> {
    CASES.iter().copied().find(|c| case_key(*c) == s.trim())
}

fn lang_key(l: TextLang) -> &'static str {
    match l {
        TextLang::English => "english",
        TextLang::Turkish => "turkish",
        TextLang::Auto => "auto",
    }
}

fn parse_lang(s: &str) -> Option<TextLang> {
    TEXT_LANGS
        .iter()
        .copied()
        .find(|l| lang_key(*l) == s.trim())
}

fn restart_key(r: Restart) -> &'static str {
    match r {
        Restart::Never => "never",
        Restart::PerDisc => "disc",
        Restart::PerAlbum => "album",
    }
}

fn parse_restart(s: &str) -> Option<Restart> {
    RESTARTS
        .iter()
        .copied()
        .find(|r| restart_key(*r) == s.trim())
}

/// The `[bulk_tags]` section for `ops` (each with the keys its kind uses).
pub fn to_state(ops: &[OpEntry]) -> BulkTagsState {
    BulkTagsState {
        ops: ops.iter().take(MAX_OPS).map(op_state).collect(),
    }
}

fn op_state(e: &OpEntry) -> BulkOpState {
    let mut s = BulkOpState {
        kind: e.kind.key().to_string(),
        ..BulkOpState::default()
    };
    let text = |v: &str| Some(v.to_string());
    match e.kind {
        Kind::Set => {
            s.field = text(&e.field);
            s.text = text(&e.text);
            s.template = Some(e.template);
            s.only_if_empty = Some(e.only_if_empty);
        }
        Kind::Replace => {
            s.field = text(&e.field);
            s.text = text(&e.text);
            s.text2 = text(&e.text2);
            s.regex = Some(e.regex);
            s.match_case = Some(e.match_case);
            s.all = Some(e.all);
        }
        Kind::Case => {
            s.field = text(&e.field);
            s.case = text(case_key(e.case));
            s.lang = text(lang_key(e.lang));
        }
        Kind::Number => {
            s.total = Some(e.total);
            s.restart = text(restart_key(e.restart));
        }
        Kind::FillDown => {
            s.field = text(&e.field);
            s.only_if_empty = Some(e.only_if_empty);
        }
        Kind::FromFileName => s.text = text(&e.text),
        Kind::Tidy => {
            s.field = text(&e.field);
            s.quotes = Some(e.quotes);
            s.dashes = Some(e.dashes);
        }
        Kind::Copy => {
            s.field = text(&e.field);
            s.field2 = text(&e.field2);
            s.only_if_empty = Some(e.only_if_empty);
        }
        Kind::Swap => {
            s.field = text(&e.field);
            s.field2 = text(&e.field2);
        }
        Kind::Remove => s.field = text(&e.field),
    }
    s
}

/// The operations kept in `[bulk_tags]`: unknown kinds are left out, missing
/// keys take the defaults, field names become canonical.
pub fn from_state(st: &BulkTagsState) -> Vec<OpEntry> {
    st.ops
        .iter()
        .filter_map(op_from_state)
        .take(MAX_OPS)
        .collect()
}

fn canonical_or_raw(name: &str) -> String {
    fields::canonical_name(name).unwrap_or_else(|| name.trim().to_string())
}

fn op_from_state(s: &BulkOpState) -> Option<OpEntry> {
    let mut e = OpEntry::new(Kind::parse(&s.kind)?);
    if let Some(v) = &s.field {
        e.field = canonical_or_raw(v);
    }
    if let Some(v) = &s.field2 {
        e.field2 = canonical_or_raw(v);
    }
    if let Some(v) = &s.text {
        e.text.clone_from(v);
    }
    if let Some(v) = &s.text2 {
        e.text2.clone_from(v);
    }
    let flags = [
        (s.template, Flag::Template),
        (s.only_if_empty, Flag::OnlyIfEmpty),
        (s.regex, Flag::Regex),
        (s.match_case, Flag::MatchCase),
        (s.all, Flag::All),
        (s.total, Flag::Total),
        (s.quotes, Flag::Quotes),
        (s.dashes, Flag::Dashes),
    ];
    for (value, flag) in flags {
        if value.is_some_and(|v| v != e.flag(flag)) {
            e.toggle(flag);
        }
    }
    if let Some(c) = s.case.as_deref().and_then(parse_case) {
        e.case = c;
    }
    if let Some(l) = s.lang.as_deref().and_then(parse_lang) {
        e.lang = l;
    }
    if let Some(r) = s.restart.as_deref().and_then(parse_restart) {
        e.restart = r;
    }
    Some(e)
}

// ---- texts (the language is a parameter, for the tests) ----

pub(super) fn tx(lang: Lang, key: &'static str) -> &'static str {
    i18n::text_in(lang, key)
}

pub(super) fn txf(lang: Lang, key: &'static str, args: &[(&str, &dyn Display)]) -> String {
    i18n::format(tx(lang, key), args)
}

pub(super) fn txn(lang: Lang, base: &'static str, n: usize) -> String {
    i18n::format(i18n::plural_in(lang, base, n as u64), &[("n", &n)])
}

/// The interface name of a field: standard fields translated, other names as
/// they are, the empty name "All fields".
pub fn field_label_in(lang: Lang, name: &str) -> String {
    let key = match name {
        "" => "dialog.bulk_tags.all_fields",
        "Artist" => "field.artist",
        "Title" => "field.title",
        "Album" => "field.album",
        "Date" => "field.date",
        "Genre" => "field.genre",
        "Track number" => "field.track_number",
        "Total tracks" => "field.total_tracks",
        "Album artist" => "field.album_artist",
        "Disc number" => "field.disc_number",
        "Total discs" => "field.total_discs",
        "Composer" => "field.composer",
        "Comment" => "field.comment",
        _ => return name.to_string(),
    };
    tx(lang, key).to_string()
}

pub fn kind_label_in(lang: Lang, k: Kind) -> &'static str {
    tx(
        lang,
        match k {
            Kind::Set => "dialog.bulk_tags.kind_set",
            Kind::Replace => "dialog.bulk_tags.kind_replace",
            Kind::Case => "dialog.bulk_tags.kind_case",
            Kind::Number => "dialog.bulk_tags.kind_number",
            Kind::FillDown => "dialog.bulk_tags.kind_fill",
            Kind::FromFileName => "dialog.bulk_tags.kind_filename",
            Kind::Tidy => "dialog.bulk_tags.kind_tidy",
            Kind::Copy => "dialog.bulk_tags.kind_copy",
            Kind::Swap => "dialog.bulk_tags.kind_swap",
            Kind::Remove => "dialog.bulk_tags.kind_remove",
        },
    )
}

pub fn case_label_in(lang: Lang, c: CaseMode) -> &'static str {
    tx(
        lang,
        match c {
            CaseMode::Title => "dialog.bulk_tags.case_title",
            CaseMode::Upper => "dialog.bulk_tags.case_upper",
            CaseMode::Lower => "dialog.bulk_tags.case_lower",
            CaseMode::Sentence => "dialog.bulk_tags.case_sentence",
        },
    )
}

pub fn text_lang_label_in(lang: Lang, l: TextLang) -> &'static str {
    tx(
        lang,
        match l {
            TextLang::English => "dialog.bulk_tags.lang_english",
            TextLang::Turkish => "dialog.bulk_tags.lang_turkish",
            TextLang::Auto => "dialog.bulk_tags.lang_auto",
        },
    )
}

pub fn restart_label_in(lang: Lang, r: Restart) -> &'static str {
    tx(
        lang,
        match r {
            Restart::Never => "dialog.bulk_tags.restart_never",
            Restart::PerDisc => "dialog.bulk_tags.restart_disc",
            Restart::PerAlbum => "dialog.bulk_tags.restart_album",
        },
    )
}

pub fn flag_label_in(lang: Lang, f: Flag) -> &'static str {
    tx(
        lang,
        match f {
            Flag::Template => "dialog.bulk_tags.template",
            Flag::OnlyIfEmpty => "dialog.bulk_tags.only_if_empty",
            Flag::Regex => "dialog.bulk_tags.regex",
            Flag::MatchCase => "dialog.bulk_tags.match_case",
            Flag::All => "dialog.bulk_tags.replace_all",
            Flag::Total => "dialog.bulk_tags.set_total",
            Flag::Quotes => "dialog.bulk_tags.quotes",
            Flag::Dashes => "dialog.bulk_tags.dashes",
        },
    )
}

/// The label of editor row `ctl` for an operation of `kind`.
pub fn row_label_in(lang: Lang, kind: Kind, ctl: Ctl) -> &'static str {
    let key = match (ctl, kind) {
        (Ctl::Kind, _) => "dialog.bulk_tags.operation",
        (Ctl::Field, Kind::Copy) => "dialog.bulk_tags.from",
        (Ctl::Field, _) => "dialog.bulk_tags.field",
        (Ctl::Field2, Kind::Copy) => "dialog.bulk_tags.to",
        (Ctl::Field2, _) => "dialog.bulk_tags.other_field",
        (Ctl::Text, Kind::Replace) => "dialog.bulk_tags.find",
        (Ctl::Text, Kind::FromFileName) => "dialog.bulk_tags.pattern",
        (Ctl::Text, _) => "dialog.bulk_tags.value",
        (Ctl::Text2, _) => "dialog.bulk_tags.replace_with",
        (Ctl::Case, _) => "dialog.bulk_tags.case",
        (Ctl::Lang, _) => "dialog.bulk_tags.language",
        (Ctl::Restart, _) => "dialog.bulk_tags.numbering",
    };
    tx(lang, key)
}

/// What an operation does, in a few words (the operation list's rows).
pub fn op_detail(lang: Lang, e: &OpEntry) -> String {
    let f = |n: &str| field_label_in(lang, n);
    match e.kind {
        Kind::Set if e.text.trim().is_empty() => txf(
            lang,
            "dialog.bulk_tags.set_empty",
            &[("field", &f(&e.field))],
        ),
        Kind::Set => txf(
            lang,
            "dialog.bulk_tags.set_to",
            &[("field", &f(&e.field)), ("value", &e.text)],
        ),
        Kind::Replace => txf(
            lang,
            "dialog.bulk_tags.replace_summary",
            &[
                ("field", &f(&e.field)),
                ("find", &e.text),
                ("with", &e.text2),
            ],
        ),
        Kind::Case => format!("{} · {}", f(&e.field), case_label_in(lang, e.case)),
        Kind::Number => restart_label_in(lang, e.restart).to_string(),
        Kind::FillDown | Kind::Tidy | Kind::Remove => f(&e.field),
        Kind::FromFileName => e.text.clone(),
        Kind::Copy => format!("{} → {}", f(&e.field), f(&e.field2)),
        Kind::Swap => format!("{} ↔ {}", f(&e.field), f(&e.field2)),
    }
}

/// `2. Change case · Title · Title Case`.
pub fn op_row_text(lang: Lang, k: usize, e: &OpEntry) -> String {
    format!(
        "{}. {} · {}",
        k + 1,
        kind_label_in(lang, e.kind),
        op_detail(lang, e)
    )
}

/// The help line under an operation's controls (`fill`: the value Fill down
/// copies).
pub fn hint_in(lang: Lang, e: &OpEntry, fill: &str) -> String {
    match e.kind {
        Kind::Set if e.template => tx(lang, "dialog.bulk_tags.hint_template").to_string(),
        Kind::FillDown if fill.is_empty() => {
            tx(lang, "dialog.bulk_tags.hint_fill_empty").to_string()
        }
        Kind::FillDown => txf(lang, "dialog.bulk_tags.hint_fill", &[("value", &fill)]),
        Kind::FromFileName => tx(lang, "dialog.bulk_tags.hint_pattern").to_string(),
        Kind::Number => tx(lang, "dialog.bulk_tags.hint_number").to_string(),
        Kind::Tidy => tx(lang, "dialog.bulk_tags.hint_tidy").to_string(),
        _ => String::new(),
    }
}

pub fn change_error_text(lang: Lang, e: ChangeError) -> &'static str {
    tx(
        lang,
        match e {
            ChangeError::InvalidName => "dialog.bulk_tags.error_name",
            ChangeError::MustBeNumber => "dialog.bulk_tags.error_number",
            ChangeError::ReadOnly => "dialog.bulk_tags.error_read_only",
        },
    )
}

pub fn regex_kind_text(lang: Lang, k: RegexErrorKind) -> &'static str {
    tx(
        lang,
        match k {
            RegexErrorKind::UnclosedGroup => "dialog.bulk_tags.regex_unclosed_group",
            RegexErrorKind::UnmatchedParen => "dialog.bulk_tags.regex_unmatched_paren",
            RegexErrorKind::UnclosedClass => "dialog.bulk_tags.regex_unclosed_class",
            RegexErrorKind::NothingToRepeat => "dialog.bulk_tags.regex_nothing_to_repeat",
            RegexErrorKind::InvalidRepeat => "dialog.bulk_tags.regex_invalid_repeat",
            RegexErrorKind::RepeatTooLarge => "dialog.bulk_tags.regex_repeat_too_large",
            RegexErrorKind::InvalidRange => "dialog.bulk_tags.regex_invalid_range",
            RegexErrorKind::InvalidEscape => "dialog.bulk_tags.regex_invalid_escape",
            RegexErrorKind::Backreference => "dialog.bulk_tags.regex_backreference",
            RegexErrorKind::Lookaround => "dialog.bulk_tags.regex_lookaround",
            RegexErrorKind::NamedGroup => "dialog.bulk_tags.regex_named_group",
            RegexErrorKind::UnsupportedGroup => "dialog.bulk_tags.regex_unsupported_group",
            RegexErrorKind::Possessive => "dialog.bulk_tags.regex_possessive",
            RegexErrorKind::TooDeep => "dialog.bulk_tags.regex_too_deep",
            RegexErrorKind::TooLarge => "dialog.bulk_tags.regex_too_large",
        },
    )
}

pub fn pattern_error_text(lang: Lang, e: &PatternError) -> String {
    match e {
        PatternError::Empty => tx(lang, "pattern.empty").to_string(),
        PatternError::NoFields => tx(lang, "pattern.no_fields").to_string(),
        PatternError::Unterminated => tx(lang, "pattern.unterminated").to_string(),
        PatternError::UnknownField(name) => txf(lang, "pattern.unknown_field", &[("name", name)]),
        PatternError::AdjacentFields => tx(lang, "pattern.adjacent_fields").to_string(),
    }
}

pub fn problem_text_in(lang: Lang, p: &Problem) -> String {
    match &p.kind {
        ProblemKind::UnclosedBrace => tx(lang, "dialog.column.unclosed_brace").to_string(),
        ProblemKind::BadExpression => tx(lang, "dialog.column.bad_expression").to_string(),
        ProblemKind::UnknownFilter(name) => {
            txf(lang, "dialog.column.unknown_filter", &[("name", name)])
        }
        ProblemKind::StrayKeyword => tx(lang, "dialog.column.stray_keyword").to_string(),
        ProblemKind::UnclosedIf => tx(lang, "dialog.column.unclosed_if").to_string(),
        ProblemKind::UnbalancedBracket => tx(lang, "dialog.column.unbalanced_bracket").to_string(),
    }
}

/// 1-based character number of byte offset `byte` in `text`.
fn char_number(text: &str, byte: usize) -> usize {
    text.char_indices().take_while(|(i, _)| *i < byte).count() + 1
}

/// Why an operation cannot run (`pattern`: its text to find, for the
/// position of a regular-expression error).
pub fn op_error_text(lang: Lang, kind: &OpErrorKind, pattern: &str) -> String {
    match kind {
        OpErrorKind::InvalidField(name) if name.is_empty() => {
            tx(lang, "dialog.bulk_tags.op_no_fields").to_string()
        }
        OpErrorKind::InvalidField(name) => {
            txf(lang, "dialog.bulk_tags.op_invalid_field", &[("name", name)])
        }
        OpErrorKind::NoFields => tx(lang, "dialog.bulk_tags.op_no_fields").to_string(),
        OpErrorKind::EmptyFind => tx(lang, "dialog.bulk_tags.op_empty_find").to_string(),
        OpErrorKind::Regex(e) => txf(
            lang,
            "dialog.bulk_tags.op_regex",
            &[
                ("reason", &regex_kind_text(lang, e.kind)),
                ("pos", &char_number(pattern, e.position)),
            ],
        ),
        OpErrorKind::Pattern(e) => txf(
            lang,
            "dialog.bulk_tags.op_pattern",
            &[("reason", &pattern_error_text(lang, e))],
        ),
        OpErrorKind::Template(p) => txf(
            lang,
            "dialog.bulk_tags.op_template",
            &[("reason", &problem_text_in(lang, p))],
        ),
        OpErrorKind::EmptySeparator => tx(lang, "dialog.bulk_tags.op_empty_separator").to_string(),
        OpErrorKind::SameField(name) => txf(
            lang,
            "dialog.bulk_tags.op_same_field",
            &[("name", &field_label_in(lang, name))],
        ),
        OpErrorKind::NotMultiValue(name) => txf(
            lang,
            "dialog.bulk_tags.op_not_multi",
            &[("name", &field_label_in(lang, name))],
        ),
        OpErrorKind::EmptyValue => tx(lang, "dialog.bulk_tags.op_empty_value").to_string(),
    }
}

/// `Skipped: …` for an operation that does not run, `Note: …` for a template
/// problem (the operation still runs).
pub fn op_message(lang: Lang, kind: &OpErrorKind, pattern: &str) -> String {
    let reason = op_error_text(lang, kind, pattern);
    if kind.skips_op() {
        txf(lang, "dialog.bulk_tags.skipped", &[("reason", &reason)])
    } else {
        txf(lang, "dialog.bulk_tags.warning", &[("reason", &reason)])
    }
}

/// `operation 2: the file name does not fit the pattern`.
pub fn note_text(lang: Lang, n: &Note) -> String {
    let text = match &n.kind {
        NoteKind::NoMatch => tx(lang, "dialog.bulk_tags.note_no_match").to_string(),
        NoteKind::NoSeparator => tx(lang, "dialog.bulk_tags.note_no_separator").to_string(),
        NoteKind::RegexBudget(field) => txf(
            lang,
            "dialog.bulk_tags.note_budget",
            &[("field", &field_label_in(lang, field))],
        ),
    };
    txf(
        lang,
        "dialog.bulk_tags.note",
        &[("n", &(n.op + 1)), ("text", &text)],
    )
}

pub fn net_error_text(lang: Lang, e: &NetError) -> String {
    match e {
        NetError::Timeout => tx(lang, "net.timeout").to_string(),
        NetError::Connect(m) => txf(lang, "net.connect_failed", &[("message", m)]),
        NetError::Status(s) => txf(lang, "net.http_status", &[("status", s)]),
        NetError::Parse(m) => txf(lang, "net.invalid_response", &[("message", m)]),
        NetError::Other(m) => m.clone(),
    }
}

pub fn mb_error_text(lang: Lang, e: &MbError) -> String {
    match e {
        MbError::Net(n) => txf(
            lang,
            "dialog.bulk_tags.mb_net",
            &[("reason", &net_error_text(lang, n))],
        ),
        MbError::Backoff { retry_after_s } => txf(
            lang,
            "dialog.bulk_tags.mb_busy",
            &[("s", &(*retry_after_s).max(1))],
        ),
        MbError::NotFound => tx(lang, "dialog.bulk_tags.mb_not_found").to_string(),
        MbError::Status(s) => txf(lang, "dialog.bulk_tags.mb_status", &[("status", s)]),
        MbError::Parse(m) => txf(lang, "dialog.bulk_tags.mb_parse", &[("message", m)]),
        MbError::InvalidId(id) => txf(lang, "dialog.bulk_tags.mb_invalid_id", &[("id", id)]),
    }
}

// ---- preview rows ----

/// How a preview row is drawn.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RowKind {
    /// A field that will change.
    Change,
    /// A change that cannot be written, or an operation that is skipped.
    Error,
    /// Something an operation left alone, a template problem, a file that
    /// could not be read or that matches no release track.
    Note,
}

/// One row of the preview table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The file's name (without its folder).
    pub file: String,
    pub field: String,
    /// `old → new` (with the reason of an error), or the note.
    pub change: String,
    pub kind: RowKind,
    /// One text over the whole row (`change`): an operation's problem.
    pub span: bool,
}

/// The file name of `path` (after its last `\` or `/`).
pub fn file_name(path: &str) -> String {
    path.rsplit(['\\', '/']).next().unwrap_or(path).to_string()
}

/// `old → new`, `(empty) → new`, `old → (removed)`; an invalid change gets
/// ` — reason`.
pub fn change_text(lang: Lang, c: &FieldChange) -> String {
    let old = if c.old.is_empty() {
        tx(lang, "dialog.bulk_tags.empty_value").to_string()
    } else {
        fields::join(&c.old)
    };
    let new = if c.new.is_empty() {
        tx(lang, "dialog.bulk_tags.removed").to_string()
    } else {
        fields::join(&c.new)
    };
    match c.error {
        Some(e) => format!("{old} → {new} — {}", change_error_text(lang, e)),
        None => format!("{old} → {new}"),
    }
}

/// The rows of `p`: the operations' problems first, then per file its
/// changed fields, the engine's notes and `extra` notes (path, text).
pub fn preview_rows(
    lang: Lang,
    p: &Preview,
    ops: &[OpEntry],
    extra: &[(String, String)],
) -> Vec<Row> {
    let mut rows = Vec::new();
    for e in &p.op_errors {
        let op = ops.get(e.op);
        let label = op.map(|o| kind_label_in(lang, o.kind)).unwrap_or_default();
        let pattern = op.map(|o| o.text.as_str()).unwrap_or_default();
        rows.push(Row {
            file: String::new(),
            field: String::new(),
            change: format!(
                "{}. {label} — {}",
                e.op + 1,
                op_message(lang, &e.kind, pattern)
            ),
            kind: if e.kind.skips_op() {
                RowKind::Error
            } else {
                RowKind::Note
            },
            span: true,
        });
    }
    for item in &p.items {
        let file = file_name(&item.path);
        for c in &item.changes {
            rows.push(Row {
                file: file.clone(),
                field: field_label_in(lang, &c.name),
                change: change_text(lang, c),
                kind: if c.error.is_some() {
                    RowKind::Error
                } else {
                    RowKind::Change
                },
                span: false,
            });
        }
        let notes = item.notes.iter().map(|n| note_text(lang, n));
        let more = extra
            .iter()
            .filter(|(path, _)| *path == item.path)
            .map(|(_, text)| text.clone());
        for text in notes.chain(more) {
            rows.push(Row {
                file: file.clone(),
                field: String::new(),
                change: text,
                kind: RowKind::Note,
                span: false,
            });
        }
    }
    rows
}

/// What the summary line counts.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// Valid field changes.
    pub fields: usize,
    /// Files with a valid change.
    pub files: usize,
    /// Invalid changes and skipped operations.
    pub errors: usize,
    pub notes: usize,
}

pub fn counts(p: &Preview, extra_notes: usize) -> Counts {
    let mut c = Counts::default();
    for item in &p.items {
        let valid = item.changes.iter().filter(|x| x.error.is_none()).count();
        c.fields += valid;
        c.files += usize::from(valid > 0);
        c.errors += item.changes.len() - valid;
        c.notes += item.notes.len();
    }
    for e in &p.op_errors {
        if e.kind.skips_op() {
            c.errors += 1;
        } else {
            c.notes += 1;
        }
    }
    c.notes += extra_notes;
    c
}

/// `12 fields in 5 files will change · 1 error · 2 notes`.
pub fn summary_text(lang: Lang, c: &Counts) -> String {
    let mut parts = Vec::new();
    if c.fields == 0 {
        parts.push(tx(lang, "dialog.bulk_tags.nothing").to_string());
    } else {
        parts.push(txf(
            lang,
            "dialog.bulk_tags.will_change",
            &[
                ("fields", &txn(lang, "dialog.bulk_tags.n_fields", c.fields)),
                ("files", &txn(lang, "dialog.bulk_tags.in_files", c.files)),
            ],
        ));
    }
    if c.errors > 0 {
        parts.push(txn(lang, "dialog.bulk_tags.n_errors", c.errors));
    }
    if c.notes > 0 {
        parts.push(txn(lang, "dialog.bulk_tags.n_notes", c.notes));
    }
    parts.join(" · ")
}

/// The last thing Apply or Undo did (the line next to the buttons).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Notice {
    #[default]
    None,
    Applied {
        fields: usize,
        files: usize,
        /// Changed fields undo cannot restore.
        lossy: usize,
    },
    Undone,
    /// Files whose write failed.
    Failed(usize),
    /// Files that cannot be tagged whose changes the library keeps as
    /// external tags (Faz 47).
    Stored(usize),
}

pub fn notice_text(lang: Lang, n: &Notice) -> String {
    match n {
        Notice::None => String::new(),
        Notice::Applied {
            fields,
            files,
            lossy,
        } => {
            let mut s = txf(
                lang,
                "dialog.bulk_tags.applied",
                &[
                    ("fields", &txn(lang, "dialog.bulk_tags.n_fields", *fields)),
                    ("files", &txn(lang, "dialog.bulk_tags.in_files", *files)),
                ],
            );
            if *lossy > 0 {
                s.push_str(" · ");
                s.push_str(&txn(lang, "dialog.bulk_tags.lossy", *lossy));
            }
            s
        }
        Notice::Undone => tx(lang, "dialog.bulk_tags.undone").to_string(),
        Notice::Failed(n) => txn(lang, "dialog.bulk_tags.failed", *n),
        Notice::Stored(n) => txn(lang, "dialog.bulk_tags.stored", *n),
    }
}

// ---- MusicBrainz ----

/// The leading digits of `v` as a number above 0 (`3/12` → 3).
fn leading_number(v: &str) -> Option<u32> {
    let digits: String = v.trim().chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok().filter(|&n| n > 0)
}

/// The matching input of `items` (their current tags; the length from the
/// library's `tracks`, in the same order).
pub fn local_tracks(items: &[Item], tracks: &[TrackInfo]) -> Vec<LocalTrack> {
    items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let info = tracks.get(i);
            let first = |name: &str| item.fields.get(name).and_then(|v| v.first());
            let number = |name: &str, fallback: Option<u32>| {
                first(name)
                    .and_then(|v| leading_number(v))
                    .or(fallback.filter(|&n| n > 0))
            };
            LocalTrack {
                duration_ms: info.map_or(0, |t| t.duration_ms),
                disc: number(fields::DISC, info.map(|t| t.disc_no)),
                track: number(fields::TRACK, info.map(|t| t.track_no)),
                title: item
                    .fields
                    .get(fields::TITLE)
                    .map(|v| fields::join(v))
                    .or_else(|| info.map(|t| t.title.clone()))
                    .unwrap_or_default(),
            }
        })
        .collect()
}

/// The tags `release` proposes for `items` as a preview (one entry per item,
/// in order; an unmatched item has no changes). `ids`: the MusicBrainz IDs
/// and release details too, else the standard fields only.
pub fn proposal_preview(
    items: &[Item],
    release: &Release,
    matching: &TrackMatch,
    ids: bool,
) -> Preview {
    let mut out = Preview::default();
    for (i, item) in items.iter().enumerate() {
        let ops: Vec<Op> = match matching.assignments.get(i).copied().flatten() {
            Some((mi, ti)) => mb::proposed_tags(release, mi, ti, 0)
                .into_iter()
                .filter(|(name, _)| ids || STANDARD.contains(&name.as_str()))
                .map(|(field, value)| Op::Set {
                    field,
                    value: Value::Text(value),
                    only_if_empty: false,
                })
                .collect(),
            None => Vec::new(),
        };
        out.items
            .extend(bulk::preview(std::slice::from_ref(item), &ops).items);
    }
    out
}

/// The most common album artist (else artist) and album of `tracks`: what a
/// MusicBrainz search starts from.
pub fn search_terms(tracks: &[TrackInfo]) -> (String, String) {
    fn most_common<'a>(values: impl Iterator<Item = &'a str>) -> String {
        let mut counts: Vec<(&str, usize)> = Vec::new();
        for v in values.map(str::trim).filter(|v| !v.is_empty()) {
            match counts.iter_mut().find(|(x, _)| *x == v) {
                Some((_, n)) => *n += 1,
                None => counts.push((v, 1)),
            }
        }
        let mut best: Option<(&str, usize)> = None;
        for (v, n) in counts {
            if best.is_none_or(|(_, b)| n > b) {
                best = Some((v, n));
            }
        }
        best.map(|(v, _)| v.to_string()).unwrap_or_default()
    }
    let artist = most_common(tracks.iter().map(|t| {
        if t.album_artist.trim().is_empty() {
            t.artist.as_str()
        } else {
            t.album_artist.as_str()
        }
    }));
    let album = most_common(tracks.iter().map(|t| t.album.as_str()));
    (artist, album)
}

/// Where the MusicBrainz lookup stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MbStatus {
    #[default]
    Idle,
    /// Search without an album.
    NeedAlbum,
    Searching,
    Found(usize),
    NoneFound,
    Fetching,
    Matched {
        matched: usize,
        total: usize,
        title: String,
    },
    NoMatch,
    Failed(MbError),
}

pub fn mb_status_text(lang: Lang, st: &MbStatus) -> String {
    match st {
        MbStatus::Idle => String::new(),
        MbStatus::NeedAlbum => tx(lang, "dialog.bulk_tags.mb_need_album").to_string(),
        MbStatus::Searching => tx(lang, "dialog.bulk_tags.mb_searching").to_string(),
        MbStatus::Found(n) => txn(lang, "dialog.bulk_tags.mb_found", *n),
        MbStatus::NoneFound => tx(lang, "dialog.bulk_tags.mb_none").to_string(),
        MbStatus::Fetching => tx(lang, "dialog.bulk_tags.mb_fetching").to_string(),
        MbStatus::Matched {
            matched,
            total,
            title,
        } => txf(
            lang,
            "dialog.bulk_tags.mb_matched",
            &[("matched", matched), ("total", total), ("title", title)],
        ),
        MbStatus::NoMatch => tx(lang, "dialog.bulk_tags.mb_no_match").to_string(),
        MbStatus::Failed(e) => mb_error_text(lang, e),
    }
}

/// A fetched release and how the files match its tracks.
#[derive(Clone, Debug, PartialEq)]
pub struct Proposal {
    pub release: Release,
    pub matching: TrackMatch,
}

/// The window's two faces.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    /// The operation list and its preview.
    #[default]
    Ops,
    /// MusicBrainz search, candidates and the proposal's preview.
    MusicBrainz,
}

/// What Apply wrote, for Undo.
struct Applied {
    undo: Batch,
    /// (item index, before, after) of the files written.
    files: Vec<(usize, Item, Item)>,
    /// (path, field) undo cannot restore.
    lossy: Vec<(String, String)>,
}

/// A write on its way to the tag writer.
struct Pending {
    index: usize,
    /// The item before the write (put back when it fails).
    before: Item,
    /// An Apply (else an Undo).
    apply: bool,
}

/// Everything the window shows, without the window.
pub struct Model {
    pub lang: Lang,
    /// The selected files (taggable, each path once), in playlist order.
    pub tracks: Vec<TrackInfo>,
    /// Their current tags (in the same order); `None` while reading.
    pub items: Option<Vec<Item>>,
    /// Files whose tags could not be read: (path, reason).
    pub read_failures: Vec<(String, String)>,
    /// Field names of the files outside the standard ones, sorted.
    custom_fields: Vec<String>,
    pub ops: Vec<OpEntry>,
    /// The operation the editor shows.
    pub sel: Option<usize>,
    pub preview: Preview,
    pub rows: Vec<Row>,
    pub counts: Counts,
    pub mode: Mode,
    /// A network client is there.
    pub online: bool,
    pub mb_artist: String,
    pub mb_album: String,
    pub candidates: Vec<ReleaseCandidate>,
    pub cand_sel: Option<usize>,
    pub proposal: Option<Proposal>,
    pub mb_status: MbStatus,
    /// The proposal includes the MusicBrainz IDs and release details.
    pub mb_ids: bool,
    /// Number of the newest MusicBrainz request.
    pub mb_seq: u64,
    undo: Vec<Applied>,
    pending: HashMap<String, VecDeque<Pending>>,
    pub notice: Notice,
}

impl Model {
    /// The model for `tracks` (each path once) starting with `ops`; `online`:
    /// MusicBrainz can be asked.
    pub fn new(lang: Lang, tracks: Vec<TrackInfo>, ops: Vec<OpEntry>, online: bool) -> Model {
        let mut seen = std::collections::HashSet::new();
        let tracks: Vec<TrackInfo> = tracks
            .into_iter()
            .filter(|t| seen.insert(t.path.clone()))
            .collect();
        let (mb_artist, mb_album) = search_terms(&tracks);
        let mut ops = ops;
        ops.truncate(MAX_OPS);
        let mut m = Model {
            lang,
            tracks,
            items: None,
            read_failures: Vec::new(),
            custom_fields: Vec::new(),
            sel: (!ops.is_empty()).then_some(0),
            ops,
            preview: Preview::default(),
            rows: Vec::new(),
            counts: Counts::default(),
            mode: Mode::Ops,
            online,
            mb_artist,
            mb_album,
            candidates: Vec::new(),
            cand_sel: None,
            proposal: None,
            mb_status: MbStatus::Idle,
            mb_ids: false,
            mb_seq: 0,
            undo: Vec::new(),
            pending: HashMap::new(),
            notice: Notice::None,
        };
        m.recompute();
        m
    }

    /// The fields the tag writer read (path → fields or the reason); a file
    /// not read, or not readable, shows its library information and cannot be
    /// written.
    pub fn set_fields(&mut self, files: Vec<(String, Result<Fields, String>)>) {
        let read: HashMap<String, Result<Fields, String>> = files.into_iter().collect();
        let mut failures = Vec::new();
        let items = self
            .tracks
            .iter()
            .map(|t| {
                let item = match read.get(&t.path) {
                    Some(Ok(f)) => Item::from_fields(t.path.clone(), f),
                    Some(Err(reason)) => {
                        failures.push((t.path.clone(), reason.clone()));
                        Item::from_fields(t.path.clone(), &fields_from_info(t))
                    }
                    None => Item::from_fields(t.path.clone(), &fields_from_info(t)),
                };
                with_extras(item, t)
            })
            .collect();
        self.set_items(items, failures);
    }

    /// The files' tags (one item per track, in order).
    pub fn set_items(&mut self, items: Vec<Item>, failures: Vec<(String, String)>) {
        let mut custom: Vec<String> = items
            .iter()
            .flat_map(|i| i.fields.keys())
            .filter(|n| !STANDARD.contains(&n.as_str()))
            .cloned()
            .collect();
        custom.sort();
        custom.dedup();
        self.custom_fields = custom;
        self.items = Some(items);
        self.read_failures = failures;
        self.recompute();
    }

    /// The preview of the current face, its rows and counts.
    pub fn recompute(&mut self) {
        let items = self.items.as_deref().unwrap_or_default();
        self.preview = match (self.mode, &self.proposal) {
            (Mode::Ops, _) => bulk::preview(items, &engine_ops(&self.ops, items)),
            (Mode::MusicBrainz, Some(p)) => {
                proposal_preview(items, &p.release, &p.matching, self.mb_ids)
            }
            (Mode::MusicBrainz, None) => Preview::default(),
        };
        self.rebuild_rows();
    }

    /// The rows and counts again (also after a language change).
    pub fn rebuild_rows(&mut self) {
        let lang = self.lang;
        let mut extra: Vec<(String, String)> = self
            .read_failures
            .iter()
            .map(|(path, reason)| {
                (
                    path.clone(),
                    txf(lang, "dialog.bulk_tags.read_failed", &[("reason", reason)]),
                )
            })
            .collect();
        if let (Mode::MusicBrainz, Some(p), Some(items)) = (self.mode, &self.proposal, &self.items)
        {
            for (i, item) in items.iter().enumerate() {
                if p.matching.assignments.get(i).copied().flatten().is_none() {
                    extra.push((
                        item.path.clone(),
                        tx(lang, "dialog.bulk_tags.mb_unmatched").to_string(),
                    ));
                }
            }
        }
        let ops: &[OpEntry] = if self.mode == Mode::Ops {
            &self.ops
        } else {
            &[]
        };
        self.rows = preview_rows(lang, &self.preview, ops, &extra);
        // Only the notes of files the preview lists (none without a proposal).
        let shown = extra
            .iter()
            .filter(|(path, _)| self.preview.items.iter().any(|i| i.path == *path))
            .count();
        self.counts = counts(&self.preview, shown);
    }

    pub fn selected(&self) -> Option<&OpEntry> {
        self.ops.get(self.sel?)
    }

    pub fn select(&mut self, i: usize) {
        if i < self.ops.len() {
            self.sel = Some(i);
        }
    }

    /// A new operation of `kind` after the selected one, selected.
    pub fn add_op(&mut self, kind: Kind) -> bool {
        match insert_op(&mut self.ops, self.sel, OpEntry::new(kind)) {
            Some(i) => {
                self.sel = Some(i);
                self.recompute();
                true
            }
            None => false,
        }
    }

    pub fn remove_selected(&mut self) -> bool {
        let Some(i) = self.sel.filter(|&i| i < self.ops.len()) else {
            return false;
        };
        self.sel = remove_op(&mut self.ops, i);
        self.recompute();
        true
    }

    pub fn move_selected(&mut self, up: bool) -> bool {
        let Some(i) = self.sel else {
            return false;
        };
        let j = move_op(&mut self.ops, i, up);
        if j == i {
            return false;
        }
        self.sel = Some(j);
        self.recompute();
        true
    }

    /// The selected operation's text (`second`: its replacement).
    pub fn set_text(&mut self, second: bool, text: &str) -> bool {
        let Some(e) = self.sel.and_then(|i| self.ops.get_mut(i)) else {
            return false;
        };
        let dst = if second { &mut e.text2 } else { &mut e.text };
        if dst == text {
            return false;
        }
        *dst = text.to_string();
        self.recompute();
        true
    }

    pub fn toggle_flag(&mut self, f: Flag) -> bool {
        let Some(e) = self.sel.and_then(|i| self.ops.get_mut(i)) else {
            return false;
        };
        if !e.kind.flags().contains(&f) {
            return false;
        }
        e.toggle(f);
        self.recompute();
        true
    }

    /// The field choices of combo `ctl` (canonical names; empty: all fields).
    fn field_list(&self, ctl: Ctl) -> Vec<String> {
        let Some(e) = self.selected() else {
            return Vec::new();
        };
        let mut out: Vec<String> = Vec::new();
        let all = ctl == Ctl::Field && e.kind.takes_all();
        if all {
            out.push(String::new());
        }
        out.extend(STANDARD.iter().map(|s| s.to_string()));
        out.extend(self.custom_fields.iter().cloned());
        let cur = if ctl == Ctl::Field {
            &e.field
        } else {
            &e.field2
        };
        if !out.contains(cur) && (all || !cur.is_empty()) {
            out.push(cur.clone());
        }
        out
    }

    /// The entries of combo `ctl`.
    pub fn combo_choices(&self, ctl: Ctl) -> Vec<String> {
        let lang = self.lang;
        match ctl {
            Ctl::Kind => KINDS
                .iter()
                .map(|k| kind_label_in(lang, *k).to_string())
                .collect(),
            Ctl::Field | Ctl::Field2 => self
                .field_list(ctl)
                .iter()
                .map(|f| field_label_in(lang, f))
                .collect(),
            Ctl::Case => CASES
                .iter()
                .map(|c| case_label_in(lang, *c).to_string())
                .collect(),
            Ctl::Lang => TEXT_LANGS
                .iter()
                .map(|l| text_lang_label_in(lang, *l).to_string())
                .collect(),
            Ctl::Restart => RESTARTS
                .iter()
                .map(|r| restart_label_in(lang, *r).to_string())
                .collect(),
            Ctl::Text | Ctl::Text2 => Vec::new(),
        }
    }

    /// The entry combo `ctl` shows.
    pub fn combo_index(&self, ctl: Ctl) -> Option<usize> {
        let e = self.selected()?;
        match ctl {
            Ctl::Kind => KINDS.iter().position(|k| *k == e.kind),
            Ctl::Field => self.field_list(ctl).iter().position(|f| *f == e.field),
            Ctl::Field2 => self.field_list(ctl).iter().position(|f| *f == e.field2),
            Ctl::Case => CASES.iter().position(|c| *c == e.case),
            Ctl::Lang => TEXT_LANGS.iter().position(|l| *l == e.lang),
            Ctl::Restart => RESTARTS.iter().position(|r| *r == e.restart),
            Ctl::Text | Ctl::Text2 => None,
        }
    }

    /// The text combo `ctl` shows.
    pub fn combo_text(&self, ctl: Ctl) -> String {
        let lang = self.lang;
        let Some(e) = self.selected() else {
            return String::new();
        };
        match ctl {
            Ctl::Kind => kind_label_in(lang, e.kind).to_string(),
            Ctl::Field => field_label_in(lang, &e.field),
            Ctl::Field2 => field_label_in(lang, &e.field2),
            Ctl::Case => case_label_in(lang, e.case).to_string(),
            Ctl::Lang => text_lang_label_in(lang, e.lang).to_string(),
            Ctl::Restart => restart_label_in(lang, e.restart).to_string(),
            Ctl::Text | Ctl::Text2 => String::new(),
        }
    }

    /// Entry `i` of combo `ctl` was picked: whether the operation changed.
    pub fn choose(&mut self, ctl: Ctl, i: usize) -> bool {
        let list = match ctl {
            Ctl::Field | Ctl::Field2 => self.field_list(ctl),
            _ => Vec::new(),
        };
        let Some(e) = self.sel.and_then(|s| self.ops.get_mut(s)) else {
            return false;
        };
        let before = e.clone();
        match ctl {
            Ctl::Kind => {
                if let Some(&k) = KINDS.get(i) {
                    if k != e.kind {
                        *e = e.with_kind(k);
                    }
                }
            }
            Ctl::Field => {
                if let Some(f) = list.get(i) {
                    e.field.clone_from(f);
                }
            }
            Ctl::Field2 => {
                if let Some(f) = list.get(i) {
                    e.field2.clone_from(f);
                }
            }
            Ctl::Case => {
                if let Some(&c) = CASES.get(i) {
                    e.case = c;
                }
            }
            Ctl::Lang => {
                if let Some(&l) = TEXT_LANGS.get(i) {
                    e.lang = l;
                }
            }
            Ctl::Restart => {
                if let Some(&r) = RESTARTS.get(i) {
                    e.restart = r;
                }
            }
            Ctl::Text | Ctl::Text2 => {}
        }
        let changed = *e != before;
        if changed {
            self.recompute();
        }
        changed
    }

    /// Operation `k` is skipped (it has an error that stops it).
    pub fn skipped(&self, k: usize) -> bool {
        self.mode == Mode::Ops
            && self
                .preview
                .op_errors
                .iter()
                .any(|e| e.op == k && e.kind.skips_op())
    }

    /// The operation list's rows: text and `skipped` mark.
    pub fn op_rows(&self) -> Vec<(String, String)> {
        let lang = self.lang;
        self.ops
            .iter()
            .enumerate()
            .map(|(k, e)| {
                let mark = if self.skipped(k) {
                    tx(lang, "dialog.bulk_tags.op_skipped").to_string()
                } else {
                    String::new()
                };
                (op_row_text(lang, k, e), mark)
            })
            .collect()
    }

    /// The help line of the selected operation.
    pub fn hint(&self) -> String {
        let Some(k) = self.sel else {
            return String::new();
        };
        let Some(e) = self.ops.get(k) else {
            return String::new();
        };
        let fill = if e.kind == Kind::FillDown {
            let items = self.items.as_deref().unwrap_or_default();
            first_value(items.first(), &engine_ops(&self.ops[..k], items), &e.field)
        } else {
            String::new()
        };
        hint_in(self.lang, e, &fill)
    }

    /// The problems of the selected operation.
    pub fn selected_messages(&self) -> Vec<String> {
        let Some(k) = self.sel.filter(|_| self.mode == Mode::Ops) else {
            return Vec::new();
        };
        let pattern = self.ops.get(k).map(|e| e.text.as_str()).unwrap_or_default();
        self.preview
            .op_errors
            .iter()
            .filter(|e| e.op == k)
            .map(|e| op_message(self.lang, &e.kind, pattern))
            .collect()
    }

    /// What the empty preview says.
    pub fn empty_text(&self) -> String {
        let lang = self.lang;
        if self.items.is_none() {
            return tx(lang, "dialog.bulk_tags.reading").to_string();
        }
        match self.mode {
            Mode::Ops if self.ops.is_empty() => String::new(),
            Mode::MusicBrainz if self.proposal.is_none() => {
                if self.online && !self.candidates.is_empty() {
                    tx(lang, "dialog.bulk_tags.mb_choose").to_string()
                } else {
                    String::new()
                }
            }
            _ => tx(lang, "dialog.bulk_tags.nothing").to_string(),
        }
    }

    /// What the empty candidate list says.
    pub fn candidates_empty_text(&self) -> String {
        let lang = self.lang;
        let key = if !self.online {
            "dialog.bulk_tags.mb_offline"
        } else {
            match self.mb_status {
                MbStatus::Searching => "dialog.bulk_tags.mb_searching",
                MbStatus::NoneFound => "dialog.bulk_tags.mb_none",
                _ => "dialog.bulk_tags.mb_hint",
            }
        };
        tx(lang, key).to_string()
    }

    /// The summary line (empty while reading).
    pub fn summary(&self) -> String {
        if self.items.is_none() {
            String::new()
        } else {
            summary_text(self.lang, &self.counts)
        }
    }

    pub fn can_apply(&self) -> bool {
        self.items.is_some() && self.counts.fields > 0
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// Apply: the valid changes as the tag writer's batch; the files' tags in
    /// the model take the new values at once (a failed write puts them back,
    /// [`Model::written`]).
    pub fn apply(&mut self) -> Option<Batch> {
        if !self.can_apply() {
            return None;
        }
        let plan = self.preview.plan();
        if plan.edits.is_empty() {
            return None;
        }
        let items = self.items.as_mut()?;
        let mut files = Vec::new();
        let mut changed = 0;
        for (i, ip) in self.preview.items.iter().enumerate() {
            let valid: Vec<&FieldChange> =
                ip.changes.iter().filter(|c| c.error.is_none()).collect();
            if valid.is_empty() {
                continue;
            }
            let Some(item) = items.get_mut(i).filter(|it| it.path == ip.path) else {
                continue;
            };
            let before = item.clone();
            for c in &valid {
                if c.new.is_empty() {
                    item.fields.remove(&c.name);
                } else {
                    item.fields.insert(c.name.clone(), c.new.clone());
                }
            }
            changed += valid.len();
            self.pending
                .entry(ip.path.clone())
                .or_default()
                .push_back(Pending {
                    index: i,
                    before: before.clone(),
                    apply: true,
                });
            files.push((i, before, item.clone()));
        }
        self.notice = Notice::Applied {
            fields: changed,
            files: files.len(),
            lossy: plan.lossy_undo.len(),
        };
        self.undo.push(Applied {
            undo: plan.undo,
            files,
            lossy: plan.lossy_undo,
        });
        self.recompute();
        Some(plan.edits)
    }

    /// Undo of the newest Apply: the batch that writes the old values back
    /// (`None` when there is nothing to write).
    pub fn undo(&mut self) -> Option<Batch> {
        let a = self.undo.pop()?;
        if let Some(items) = self.items.as_mut() {
            for (i, before, after) in &a.files {
                let Some(slot) = items.get_mut(*i) else {
                    continue;
                };
                let mut restored = before.clone();
                for (_, field) in a.lossy.iter().filter(|(p, _)| *p == before.path) {
                    match after.fields.get(field) {
                        Some(v) => {
                            restored.fields.insert(field.clone(), v.clone());
                        }
                        None => {
                            restored.fields.remove(field);
                        }
                    }
                }
                if a.undo.iter().any(|(p, _)| *p == before.path) {
                    self.pending
                        .entry(before.path.clone())
                        .or_default()
                        .push_back(Pending {
                            index: *i,
                            before: slot.clone(),
                            apply: false,
                        });
                }
                *slot = restored;
            }
        }
        self.notice = Notice::Undone;
        self.recompute();
        (!a.undo.is_empty()).then_some(a.undo)
    }

    /// The tag writer finished a batch: a file of ours whose write failed
    /// gets its tags back (and an Apply of it leaves the undo list). Whether
    /// any file was ours.
    /// `n` files of the last write cannot be tagged; the library keeps their
    /// changes (Faz 47): the line next to the buttons says so when they are
    /// all the files that failed.
    pub fn stored(&mut self, n: usize) {
        if n > 0 && self.notice == Notice::Failed(n) {
            self.notice = Notice::Stored(n);
        }
    }

    pub fn written(&mut self, results: &[(String, Result<TrackInfo, String>)]) -> bool {
        let mut failed = 0;
        let mut ours = false;
        for (path, res) in results {
            let Some(queue) = self.pending.get_mut(path) else {
                continue;
            };
            let next = queue.pop_front();
            if queue.is_empty() {
                self.pending.remove(path);
            }
            let Some(p) = next else {
                continue;
            };
            ours = true;
            if res.is_ok() {
                continue;
            }
            failed += 1;
            if let Some(slot) = self.items.as_mut().and_then(|v| v.get_mut(p.index)) {
                *slot = p.before;
            }
            if p.apply {
                if let Some(a) = self
                    .undo
                    .iter_mut()
                    .rev()
                    .find(|a| a.files.iter().any(|(_, b, _)| b.path == *path))
                {
                    a.undo.retain(|(q, _)| q != path);
                    a.files.retain(|(_, b, _)| b.path != *path);
                }
                self.undo.retain(|a| !a.files.is_empty());
            }
        }
        if failed > 0 {
            self.notice = Notice::Failed(failed);
        }
        if ours {
            self.recompute();
        }
        ours
    }

    pub fn set_mode(&mut self, mode: Mode) {
        if self.mode != mode {
            self.mode = mode;
            self.recompute();
        }
    }

    /// A MusicBrainz request is on its way.
    pub fn busy(&self) -> bool {
        matches!(self.mb_status, MbStatus::Searching | MbStatus::Fetching)
    }

    /// Search: the request to send (`None` offline or without an album).
    pub fn search_request(&mut self) -> Option<(u64, Request)> {
        if !self.online {
            return None;
        }
        let album = self.mb_album.trim().to_string();
        if album.is_empty() {
            self.mb_status = MbStatus::NeedAlbum;
            return None;
        }
        self.mb_seq += 1;
        self.mb_status = MbStatus::Searching;
        self.candidates.clear();
        self.cand_sel = None;
        self.proposal = None;
        self.recompute();
        let tracks = u32::try_from(self.tracks.len()).ok().filter(|&n| n > 0);
        Some((
            self.mb_seq,
            Request::Search {
                artist: self.mb_artist.trim().to_string(),
                album,
                tracks,
            },
        ))
    }

    /// Use release: the request for the selected candidate.
    pub fn fetch_request(&mut self) -> Option<(u64, Request)> {
        if !self.online || self.busy() || self.items.is_none() {
            return None;
        }
        let id = self.candidates.get(self.cand_sel?)?.id.clone();
        self.mb_seq += 1;
        self.mb_status = MbStatus::Fetching;
        Some((self.mb_seq, Request::Fetch { id }))
    }

    /// The answer to request `seq` (older requests are ignored): whether it
    /// was taken.
    pub fn answer(&mut self, seq: u64, answer: Answer) -> bool {
        if seq != self.mb_seq {
            return false;
        }
        match answer {
            Answer::Found(Ok(list)) => {
                self.mb_status = if list.is_empty() {
                    MbStatus::NoneFound
                } else {
                    MbStatus::Found(list.len())
                };
                self.cand_sel = (!list.is_empty()).then_some(0);
                self.candidates = list;
            }
            Answer::Found(Err(e)) | Answer::Fetched(Err(e)) => self.mb_status = MbStatus::Failed(e),
            Answer::Fetched(Ok(release)) => {
                let items = self.items.as_deref().unwrap_or_default();
                let matching = mb::match_tracks(&local_tracks(items, &self.tracks), &release);
                let matched = matching.assignments.iter().flatten().count();
                if matched == 0 {
                    self.mb_status = MbStatus::NoMatch;
                    self.proposal = None;
                } else {
                    self.mb_status = MbStatus::Matched {
                        matched,
                        total: items.len(),
                        title: release.title.clone(),
                    };
                    self.proposal = Some(Proposal {
                        release: *release,
                        matching,
                    });
                }
                self.recompute();
            }
        }
        true
    }

    /// Discard: the proposal goes.
    pub fn discard(&mut self) {
        self.proposal = None;
        self.mb_status = if self.candidates.is_empty() {
            MbStatus::Idle
        } else {
            MbStatus::Found(self.candidates.len())
        };
        self.recompute();
    }

    pub fn set_ids(&mut self, on: bool) {
        if self.mb_ids != on {
            self.mb_ids = on;
            self.recompute();
        }
    }

    pub fn mb_status_line(&self) -> String {
        mb_status_text(self.lang, &self.mb_status)
    }
}

/// `item` with the library's read-only template values of `t` (`{codec}`, …).
fn with_extras(item: Item, t: &TrackInfo) -> Item {
    let mut item = item;
    if !t.codec.is_empty() {
        item = item.with_extra("codec", t.codec.clone());
    }
    if t.bitrate > 0 {
        item = item.with_extra("bitrate", t.bitrate.to_string());
    }
    if t.samplerate > 0 {
        item = item.with_extra("samplerate", t.samplerate.to_string());
    }
    if t.channels > 0 {
        item = item.with_extra("channels", t.channels.to_string());
    }
    item
}

// ---- snapshot mode ----

/// MBID of the demo release.
const DEMO_RELEASE_ID: &str = "5f6c2a3e-8b1d-4c9a-9e2f-1a7b3c5d7e90";

/// The demo playlist's first album as a MusicBrainz release (snapshot mode,
/// tests): its titles and lengths, one title spelled differently, a full
/// date and a genre.
pub fn demo_release() -> Release {
    let album = &crate::app::fixture::ALBUMS[0];
    let tracks = album
        .tracks
        .iter()
        .enumerate()
        .map(|(i, (title, secs))| {
            let n = i as u32 + 1;
            let title = if *title == "Lighthouse Keeper" {
                "The Lighthouse Keeper".to_string()
            } else {
                (*title).to_string()
            };
            Track {
                id: format!("0d3a6e2c-4b8f-4e1a-9c7d-{:012x}", 0x5a00 + n),
                position: n,
                number: n.to_string(),
                title,
                artist: album.album_artist.to_string(),
                length_ms: Some(u64::from(*secs) * 1000 + 400),
                recording_id: format!("7e1b9c4d-2a6f-4d8e-b3c5-{:012x}", 0x7b00 + n),
                ..Track::default()
            }
        })
        .collect();
    Release {
        id: DEMO_RELEASE_ID.into(),
        title: album.album.into(),
        artist: album.album_artist.into(),
        date: Some("2019-03-15".into()),
        country: Some("GB".into()),
        status: Some("Official".into()),
        primary_type: Some("Album".into()),
        genres: vec!["dream pop".into()],
        media: vec![Medium {
            position: 1,
            format: Some("CD".into()),
            title: None,
            tracks,
        }],
        ..Release::default()
    }
}

/// The demo candidates of a search for the demo album.
pub fn demo_candidates() -> Vec<ReleaseCandidate> {
    let album = &crate::app::fixture::ALBUMS[0];
    let candidate = |id: &str,
                     title: &str,
                     extra: Option<&str>,
                     date: &str,
                     country: &str,
                     media: &[(&str, u32)]| ReleaseCandidate {
        id: id.into(),
        title: title.into(),
        artist: album.album_artist.into(),
        date: Some(date.into()),
        country: Some(country.into()),
        status: Some("Official".into()),
        disambiguation: extra.map(str::to_string),
        track_count: media.iter().map(|(_, n)| n).sum(),
        media: media
            .iter()
            .map(|(format, n)| MediumInfo {
                format: Some((*format).to_string()),
                track_count: *n,
            })
            .collect(),
        ..ReleaseCandidate::default()
    };
    vec![
        candidate(
            DEMO_RELEASE_ID,
            album.album,
            None,
            "2019-03-15",
            "GB",
            &[("CD", 10)],
        ),
        candidate(
            "a81f0c3b-6d2e-4f7a-8b9c-0d1e2f3a4b5c",
            album.album,
            Some("deluxe edition"),
            "2020-11-06",
            "XE",
            &[("CD", 10), ("CD", 4)],
        ),
        candidate(
            "c2d4e6f8-1a3b-4c5d-8e7f-9a0b1c2d3e4f",
            album.album,
            None,
            "2019-03-15",
            "XW",
            &[("Digital Media", 10)],
        ),
        candidate(
            "e9f8a7b6-c5d4-4e3f-a2b1-c0d9e8f7a6b5",
            "Low Tide Radio Sessions",
            None,
            "2021",
            "US",
            &[("12\" Vinyl", 6)],
        ),
    ]
}

/// The state snapshot mode shows (`--dialog bulk-tags[:errors|musicbrainz]`)
/// for the demo playlist's `tracks`: its first album with a few tags to fix
/// and five operations; `errors`: an invalid regular expression, a pattern
/// two file names do not fit and a file that cannot be written;
/// `musicbrainz`: the album and one more file matched to the demo release.
pub fn demo(lang: Lang, tracks: &[TrackInfo], page: &str) -> Model {
    let n = if page == "musicbrainz" { 11 } else { 10 };
    let tracks: Vec<TrackInfo> = tracks.iter().take(n).cloned().collect();
    let mut items: Vec<Item> = tracks
        .iter()
        .map(|t| {
            let mut item = Item::from_fields(t.path.clone(), &fields_from_info(t));
            item.read_only = false;
            item
        })
        .collect();
    let mut set = |i: usize, field: &str, value: &str| {
        if let Some(item) = items.get_mut(i) {
            if value.is_empty() {
                item.fields.remove(field);
            } else {
                item.fields
                    .insert(field.to_string(), vec![value.to_string()]);
            }
        }
    };
    let ops = match page {
        "errors" => {
            vec![
                OpEntry {
                    field: String::new(),
                    text: "(feat|ft)\\. (.*".into(),
                    text2: "feat. $2".into(),
                    regex: true,
                    ..OpEntry::new(Kind::Replace)
                },
                OpEntry {
                    text: "%tracknumber% %title%".into(),
                    ..OpEntry::new(Kind::FromFileName)
                },
                OpEntry {
                    field: fields::GENRE.into(),
                    text: "Shoegaze".into(),
                    ..OpEntry::new(Kind::Set)
                },
            ]
        }
        "musicbrainz" => Vec::new(),
        _ => {
            set(0, fields::TITLE, "harbour lights");
            set(1, fields::TITLE, "Static  Bloom ");
            set(2, fields::TITLE, "paper boats");
            set(5, fields::TITLE, "fog signal");
            set(6, fields::TITLE, "the lighthouse keeper");
            for i in 5..8 {
                set(i, fields::ALBUM_ARTIST, "");
            }
            set(3, fields::GENRE, "indie rock");
            set(4, fields::GENRE, "Indie");
            set(8, fields::GENRE, "Alternative");
            set(0, fields::COMMENT, "ripped from CD");
            set(9, fields::COMMENT, "test rip");
            vec![
                OpEntry::new(Kind::Tidy),
                OpEntry::new(Kind::Case),
                OpEntry {
                    field: fields::ALBUM_ARTIST.into(),
                    only_if_empty: true,
                    ..OpEntry::new(Kind::FillDown)
                },
                OpEntry {
                    field: fields::GENRE.into(),
                    text: "Indie Rock".into(),
                    ..OpEntry::new(Kind::Set)
                },
                OpEntry::new(Kind::Remove),
            ]
        }
    };
    if page == "errors" {
        if let Some(item) = items.get_mut(2) {
            item.read_only = true;
        }
        // Two files named without their track number.
        for i in [6, 8] {
            if let Some(item) = items.get_mut(i) {
                let title = item
                    .fields
                    .get(fields::TITLE)
                    .map(|v| fields::join(v))
                    .unwrap_or_default();
                if let Some(cut) = item.path.rfind('\\') {
                    item.path = format!("{}\\{title}.flac", &item.path[..cut]);
                }
            }
        }
    }
    let mut m = Model::new(lang, tracks, ops, true);
    m.set_items(items, Vec::new());
    match page {
        "musicbrainz" => {
            m.set_mode(Mode::MusicBrainz);
            m.candidates = demo_candidates();
            m.cand_sel = Some(0);
            m.mb_seq = 1;
            m.answer(1, Answer::Fetched(Ok(Box::new(demo_release()))));
        }
        "errors" => m.sel = Some(0),
        _ => m.sel = Some(1),
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::bulk_mb;
    use crate::net::http::MockHttp;
    use crate::net::limit::{ManualClock, RateLimiter};
    use crate::tags::write::Edit;
    use std::sync::Arc;
    use std::time::Duration;

    fn item(path: &str, values: &[(&str, &str)]) -> Item {
        let mut fields = bulk::FieldValues::new();
        for (k, v) in values {
            fields.insert((*k).to_string(), vec![(*v).to_string()]);
        }
        Item::new(path, fields)
    }

    fn track(path: &str, title: &str, no: u32, secs: u64) -> TrackInfo {
        TrackInfo {
            path: path.into(),
            title: title.into(),
            artist: "Northern Static".into(),
            album_artist: "Northern Static".into(),
            album: "Low Tide Radio".into(),
            track_no: no,
            disc_no: 1,
            duration_ms: secs * 1000,
            ..TrackInfo::default()
        }
    }

    fn fixture_tracks() -> Vec<TrackInfo> {
        let d = crate::app::fixture::build();
        d.album_tracks
            .iter()
            .flatten()
            .filter_map(|&id| d.store.get(id))
            .map(|t| TrackInfo::clone(t))
            .collect()
    }

    #[test]
    fn op_list_editing() {
        let mut ops = Vec::new();
        assert_eq!(insert_op(&mut ops, None, OpEntry::new(Kind::Set)), Some(0));
        assert_eq!(insert_op(&mut ops, None, OpEntry::new(Kind::Case)), Some(1));
        // After the selection, not at the end.
        assert_eq!(
            insert_op(&mut ops, Some(0), OpEntry::new(Kind::Tidy)),
            Some(1)
        );
        let kinds: Vec<Kind> = ops.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, [Kind::Set, Kind::Tidy, Kind::Case]);
        assert_eq!(move_op(&mut ops, 2, true), 1);
        assert_eq!(move_op(&mut ops, 0, true), 0, "the first stays");
        assert_eq!(move_op(&mut ops, 2, false), 2, "the last stays");
        assert_eq!(move_op(&mut ops, 0, false), 1);
        let kinds: Vec<Kind> = ops.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, [Kind::Case, Kind::Set, Kind::Tidy]);
        assert_eq!(remove_op(&mut ops, 2), Some(1), "the new last one");
        assert_eq!(remove_op(&mut ops, 0), Some(0), "the one that moved up");
        assert_eq!(ops[0].kind, Kind::Set);
        assert_eq!(remove_op(&mut ops, 0), None);
        assert!(ops.is_empty());
        let mut full = vec![OpEntry::new(Kind::Set); MAX_OPS];
        assert_eq!(insert_op(&mut full, None, OpEntry::new(Kind::Case)), None);
        assert_eq!(full.len(), MAX_OPS);
        // A kind change keeps a field that fits.
        let case = OpEntry::new(Kind::Case);
        assert_eq!(case.with_kind(Kind::Tidy).field, fields::TITLE);
        let all = OpEntry::new(Kind::Replace);
        assert_eq!(all.with_kind(Kind::Set).field, fields::ALBUM_ARTIST);
        assert_eq!(all.with_kind(Kind::Case).field, "", "all fields fit Case");
        assert_eq!(case.with_kind(Kind::Number).field, "");
    }

    #[test]
    fn entries_become_engine_operations() {
        let items = [
            item("a.flac", &[("Album", " Low  Tide "), ("Title", "one")]),
            item("b.flac", &[("Title", "two")]),
        ];
        let entries = [
            OpEntry::new(Kind::Tidy),
            OpEntry::new(Kind::FillDown),
            OpEntry {
                text: "o".into(),
                text2: "0".into(),
                match_case: true,
                ..OpEntry::new(Kind::Replace)
            },
        ];
        let ops = engine_ops(&entries, &items);
        // Fill down copies the first file's album as Tidy left it.
        assert_eq!(
            ops[1],
            Op::Set {
                field: "Album".into(),
                value: Value::Text("Low Tide".into()),
                only_if_empty: false,
            }
        );
        assert_eq!(
            ops[2],
            Op::Replace {
                target: Target::All,
                find: "o".into(),
                with: "0".into(),
                regex: false,
                ignore_case: false,
                all: true,
            }
        );
        let p = bulk::preview(&items, &ops);
        let b = &p.items[1];
        assert!(b
            .changes
            .iter()
            .any(|c| c.name == "Album" && c.new == ["L0w Tide"]));
        let set = OpEntry {
            template: true,
            text: "{artist}".into(),
            ..OpEntry::new(Kind::Set)
        };
        assert!(matches!(
            set.to_op(""),
            Op::Set {
                value: Value::Template(_),
                ..
            }
        ));
        // A value still to be typed clears nothing.
        let p = bulk::preview(&items, &[OpEntry::new(Kind::Set).to_op("")]);
        assert!(p
            .op_errors
            .iter()
            .any(|e| matches!(e.kind, OpErrorKind::EmptyValue)));
        assert!(p.items.iter().all(|i| i.changes.is_empty()));
        assert_eq!(
            op_message(Lang::En, &OpErrorKind::EmptyValue, ""),
            "Skipped: there is no value"
        );
        assert_eq!(
            OpEntry::new(Kind::Remove).to_op(""),
            Op::Remove {
                fields: vec!["Comment".into()]
            }
        );
        assert_eq!(
            OpEntry::new(Kind::Number).to_op(""),
            Op::Number {
                total: true,
                restart: Restart::PerDisc
            }
        );
    }

    #[test]
    fn state_round_trip() {
        let ops: Vec<OpEntry> = vec![
            OpEntry {
                text: "{artist} – {album}".into(),
                template: true,
                only_if_empty: true,
                ..OpEntry::new(Kind::Set)
            },
            OpEntry {
                field: fields::TITLE.into(),
                text: "\\s+\\(.*\\)$".into(),
                text2: "".into(),
                regex: true,
                match_case: true,
                all: false,
                ..OpEntry::new(Kind::Replace)
            },
            OpEntry {
                field: String::new(),
                case: CaseMode::Sentence,
                lang: TextLang::Turkish,
                ..OpEntry::new(Kind::Case)
            },
            OpEntry {
                total: false,
                restart: Restart::PerAlbum,
                ..OpEntry::new(Kind::Number)
            },
            OpEntry::new(Kind::FillDown),
            OpEntry {
                text: "%artist% - %title%".into(),
                ..OpEntry::new(Kind::FromFileName)
            },
            OpEntry {
                field: fields::ALBUM.into(),
                quotes: false,
                dashes: true,
                ..OpEntry::new(Kind::Tidy)
            },
            OpEntry::new(Kind::Copy),
            OpEntry::new(Kind::Swap),
            OpEntry {
                field: "MOOD".into(),
                ..OpEntry::new(Kind::Remove)
            },
        ];
        let st = to_state(&ops);
        assert_eq!(st.ops.len(), ops.len());
        assert_eq!(st.ops[3].field, None, "Number has no field");
        assert_eq!(st.ops[3].restart.as_deref(), Some("album"));
        assert_eq!(st.ops[2].field.as_deref(), Some(""), "all fields");
        assert_eq!(from_state(&st), ops);
        // Through the TOML text of state.toml.
        let text = toml::to_string(&st).unwrap();
        let back: BulkTagsState = toml::from_str(&text).unwrap();
        assert_eq!(from_state(&back), ops);
        // Unknown kinds are left out; spelled field names become canonical.
        let st = BulkTagsState {
            ops: vec![
                BulkOpState {
                    kind: "explode".into(),
                    ..BulkOpState::default()
                },
                BulkOpState {
                    kind: "case".into(),
                    field: Some("albumartist".into()),
                    case: Some("shout".into()),
                    ..BulkOpState::default()
                },
            ],
        };
        let ops = from_state(&st);
        assert_eq!(ops.len(), 1);
        assert_eq!(ops[0].field, fields::ALBUM_ARTIST);
        assert_eq!(ops[0].case, CaseMode::Title, "unknown mode: the default");
    }

    fn sample_model(lang: Lang) -> Model {
        let tracks = vec![
            track("C:\\M\\01 one.flac", "one", 1, 200),
            track("C:\\M\\02 two.flac", "two", 2, 210),
            track("C:\\M\\03 three.flac", "three", 3, 220),
        ];
        let ops = vec![
            OpEntry::new(Kind::Case),
            OpEntry {
                field: fields::GENRE.into(),
                text: "Rock".into(),
                ..OpEntry::new(Kind::Set)
            },
            OpEntry {
                field: fields::TRACK.into(),
                text: "A1".into(),
                only_if_empty: true,
                ..OpEntry::new(Kind::Set)
            },
        ];
        let mut m = Model::new(lang, tracks, ops, false);
        let mut items = vec![
            item(
                "C:\\M\\01 one.flac",
                &[("Title", "one"), ("Track number", "1")],
            ),
            item(
                "C:\\M\\02 two.flac",
                &[("Title", "Two"), ("Genre", "Rock"), ("Track number", "2")],
            ),
            item("C:\\M\\03 three.flac", &[("Title", "three")]),
        ];
        items[2].read_only = true;
        m.set_items(items, Vec::new());
        m
    }

    #[test]
    fn preview_rows_and_summary_in_both_languages() {
        let m = sample_model(Lang::En);
        let rows: Vec<(&str, &str, &str, RowKind)> = m
            .rows
            .iter()
            .map(|r| (r.file.as_str(), r.field.as_str(), r.change.as_str(), r.kind))
            .collect();
        assert_eq!(
            rows,
            [
                ("01 one.flac", "Title", "one → One", RowKind::Change),
                ("01 one.flac", "Genre", "(empty) → Rock", RowKind::Change),
                (
                    "03 three.flac",
                    "Title",
                    "three → Three — this file cannot be written",
                    RowKind::Error
                ),
                (
                    "03 three.flac",
                    "Genre",
                    "(empty) → Rock — this file cannot be written",
                    RowKind::Error
                ),
                (
                    "03 three.flac",
                    "Track number",
                    "(empty) → A1 — this file cannot be written",
                    RowKind::Error
                ),
            ]
        );
        assert_eq!(
            m.counts,
            Counts {
                fields: 2,
                files: 1,
                errors: 3,
                notes: 0
            }
        );
        assert_eq!(m.summary(), "2 fields in 1 file will change · 3 errors");
        let tr = sample_model(Lang::Tr);
        assert_eq!(tr.summary(), "1 dosyada 2 alan değişecek · 3 hata");
        assert_eq!(tr.rows[0].field, "Başlık");
        assert_eq!(tr.rows[1].change, "(boş) → Rock");
        assert!(tr.rows[2].change.ends_with(" — bu dosyaya yazılamıyor"));
        assert_eq!(
            summary_text(Lang::En, &Counts::default()),
            "Nothing will change"
        );
        assert_eq!(
            summary_text(
                Lang::En,
                &Counts {
                    fields: 12,
                    files: 5,
                    errors: 1,
                    notes: 2
                }
            ),
            "12 fields in 5 files will change · 1 error · 2 notes"
        );
        assert_eq!(
            summary_text(
                Lang::Tr,
                &Counts {
                    fields: 1,
                    files: 1,
                    errors: 0,
                    notes: 1
                }
            ),
            "1 dosyada 1 alan değişecek · 1 not"
        );
        // The operation list.
        let rows = m.op_rows();
        assert_eq!(rows[0].0, "1. Change case · Title · Title Case");
        assert_eq!(rows[1].0, "2. Set value · Genre = “Rock”");
        assert_eq!(
            tr.op_rows()[0].0,
            "1. Harf durumunu değiştir · Başlık · Baş Harfler Büyük"
        );
        // A removed value and a number error.
        let c = FieldChange {
            name: "Comment".into(),
            old: vec!["x".into(), "y".into()],
            new: Vec::new(),
            error: None,
        };
        assert_eq!(change_text(Lang::En, &c), "x; y → (removed)");
        assert_eq!(change_text(Lang::Tr, &c), "x; y → (silinir)");
        let c = FieldChange {
            name: "Track number".into(),
            old: Vec::new(),
            new: vec!["A1".into()],
            error: Some(ChangeError::MustBeNumber),
        };
        assert_eq!(
            change_text(Lang::En, &c),
            "(empty) → A1 — must be a number of 1–9 digits"
        );
    }

    #[test]
    fn error_and_note_texts_in_both_languages() {
        use crate::util::regex::Regex;
        // The regular expression's position counts characters, from 1.
        let find = "ğ(a";
        let e = Regex::new(find).err().unwrap();
        assert_eq!(e.kind, RegexErrorKind::UnclosedGroup);
        let kind = OpErrorKind::Regex(e);
        assert_eq!(
            op_message(Lang::En, &kind, find),
            "Skipped: regular expression: a “(” has no “)” (character 2)"
        );
        assert_eq!(
            op_message(Lang::Tr, &kind, find),
            "Atlanıyor: düzenli ifade: bir “(” için “)” yok (2. karakter)"
        );
        let cases: Vec<(OpErrorKind, &str, &str)> = vec![
            (
                OpErrorKind::InvalidField("A=B".into()),
                "“A=B” is not a field name",
                "“A=B” bir alan adı değil",
            ),
            (
                OpErrorKind::InvalidField(String::new()),
                "no field is chosen",
                "bir alan seçilmedi",
            ),
            (
                OpErrorKind::EmptyFind,
                "there is nothing to find",
                "aranacak bir şey yok",
            ),
            (
                OpErrorKind::Pattern(PatternError::UnknownField("x".into())),
                "pattern: unknown field %x%",
                "desen: bilinmeyen alan %x%",
            ),
            (
                OpErrorKind::SameField("Artist".into()),
                "“Artist” is chosen twice",
                "“Sanatçı” iki kez seçildi",
            ),
        ];
        for (kind, en, tr) in cases {
            assert_eq!(op_error_text(Lang::En, &kind, ""), en);
            assert_eq!(op_error_text(Lang::Tr, &kind, ""), tr);
        }
        let template = OpErrorKind::Template(Problem {
            pos: 0,
            kind: ProblemKind::UnclosedBrace,
        });
        assert!(op_message(Lang::En, &template, "").starts_with("Note: template: "));
        assert!(op_message(Lang::Tr, &template, "").starts_with("Not: şablon: "));
        let note = Note {
            op: 1,
            kind: NoteKind::NoMatch,
        };
        assert_eq!(
            note_text(Lang::En, &note),
            "operation 2: the file name does not fit the pattern"
        );
        assert_eq!(
            note_text(Lang::Tr, &note),
            "2. işlem: dosya adı desene uymuyor"
        );
        let budget = Note {
            op: 0,
            kind: NoteKind::RegexBudget("Title".into()),
        };
        assert_eq!(
            note_text(Lang::Tr, &budget),
            "1. işlem: Başlık: düzenli ifade çok uzun sürdü, değer olduğu gibi kalıyor"
        );
        assert_eq!(
            change_error_text(Lang::Tr, ChangeError::MustBeNumber),
            "1–9 basamaklı bir sayı olmalı"
        );
        assert_eq!(
            mb_error_text(Lang::En, &MbError::Backoff { retry_after_s: 4 }),
            "MusicBrainz is busy; try again in 4 s."
        );
        assert_eq!(
            mb_error_text(Lang::Tr, &MbError::Net(NetError::Timeout)),
            "MusicBrainz'e ulaşılamadı: istek zaman aşımına uğradı"
        );
        assert_eq!(
            mb_error_text(Lang::En, &MbError::Status(400)),
            "MusicBrainz answered with HTTP status 400."
        );
        assert_eq!(
            notice_text(
                Lang::En,
                &Notice::Applied {
                    fields: 3,
                    files: 2,
                    lossy: 1
                }
            ),
            "Written: 3 fields in 2 files. · Undo cannot restore 1 field"
        );
        assert_eq!(
            notice_text(
                Lang::Tr,
                &Notice::Applied {
                    fields: 3,
                    files: 2,
                    lossy: 0
                }
            ),
            "Yazıldı: 2 dosyada 3 alan."
        );
        assert_eq!(
            notice_text(Lang::En, &Notice::Failed(1)),
            "1 file could not be written"
        );
    }

    /// Every `dialog.bulk_tags.*` (and borrowed) key the window's code names
    /// exists in the locale files (the i18n test only sees `t!` / `tn!`).
    #[test]
    fn every_key_named_exists() {
        let sources = [include_str!("model.rs"), include_str!("../bulk_tags.rs")];
        let prefixes = [
            "dialog.bulk_tags.",
            "field.",
            "pattern.",
            "net.",
            "dialog.column.",
            "common.",
        ];
        let mut missing = Vec::new();
        let mut seen = 0;
        for src in sources {
            for prefix in prefixes {
                let quoted = format!("\"{prefix}");
                let mut rest = src;
                while let Some(at) = rest.find(&quoted) {
                    let tail = &rest[at + 1..];
                    let end = tail.find('"').unwrap_or(tail.len());
                    let key = &tail[..end];
                    rest = &tail[end..];
                    if key.ends_with('.') || key.contains(char::is_whitespace) {
                        continue;
                    }
                    seen += 1;
                    let base = leak(key);
                    let plain = i18n::text_in(Lang::En, base) != key;
                    let plural = i18n::plural_in(Lang::En, base, 1) != key
                        && i18n::plural_in(Lang::En, base, 2) != key;
                    if !plain && !plural {
                        missing.push(key.to_string());
                    }
                }
            }
        }
        assert!(seen > 100, "keys found: {seen}");
        assert!(missing.is_empty(), "missing keys: {missing:?}");
    }

    fn leak(s: &str) -> &'static str {
        Box::leak(s.to_string().into_boxed_str())
    }

    #[test]
    fn apply_undo_and_a_failed_write() {
        let mut m = sample_model(Lang::En);
        assert!(m.can_apply());
        assert!(!m.can_undo());
        let batch = m.apply().unwrap();
        assert_eq!(batch.len(), 1, "only the file that can be written");
        assert_eq!(batch[0].0, "C:\\M\\01 one.flac");
        assert!(batch[0].1.contains(&Edit::Set {
            name: "Title".into(),
            values: vec!["One".into()]
        }));
        assert_eq!(
            m.notice,
            Notice::Applied {
                fields: 2,
                files: 1,
                lossy: 0
            }
        );
        // The model's tags took the new values: only the errors stay.
        assert_eq!(m.counts.fields, 0);
        assert!(!m.can_apply());
        assert!(m.can_undo());
        let undo = m.undo().unwrap();
        assert_eq!(
            undo,
            vec![(
                "C:\\M\\01 one.flac".to_string(),
                vec![
                    Edit::Set {
                        name: "Title".into(),
                        values: vec!["one".into()]
                    },
                    Edit::Remove {
                        name: "Genre".into()
                    },
                ]
            )]
        );
        assert_eq!(m.notice, Notice::Undone);
        assert_eq!(m.counts.fields, 2);
        // Apply again; the write fails: the tags come back, undo forgets it.
        m.apply().unwrap();
        let ok = || -> Result<TrackInfo, String> { Ok(TrackInfo::default()) };
        assert!(
            m.written(&[("C:\\M\\01 one.flac".into(), ok())]),
            "the first Apply"
        );
        assert!(
            m.written(&[("C:\\M\\01 one.flac".into(), ok())]),
            "the Undo"
        );
        assert!(m.written(&[("C:\\M\\01 one.flac".into(), Err("locked".into()))]));
        assert_eq!(m.notice, Notice::Failed(1));
        // Faz 47: the file cannot be tagged and the library kept the changes.
        m.stored(2);
        assert_eq!(m.notice, Notice::Failed(1), "not every failure");
        m.stored(1);
        assert_eq!(m.notice, Notice::Stored(1));
        assert_eq!(
            notice_text(Lang::En, &m.notice),
            "1 file can't be tagged: stored in the library"
        );
        m.notice = Notice::Failed(1);
        assert_eq!(m.counts.fields, 2, "the changes are there again");
        assert!(!m.can_undo());
        assert!(
            !m.written(&[("C:\\M\\01 one.flac".into(), Err("x".into()))]),
            "not ours"
        );
    }

    #[test]
    fn reading_the_tags() {
        let tracks = vec![
            track("C:\\M\\01 one.flac", "one", 1, 200),
            track("C:\\M\\01 one.flac", "one", 1, 200),
            track("C:\\M\\02 two.flac", "two", 2, 210),
        ];
        let mut m = Model::new(Lang::En, tracks, vec![OpEntry::new(Kind::Case)], false);
        assert_eq!(m.tracks.len(), 2, "each path once");
        assert_eq!(m.empty_text(), "Reading the tags…");
        assert_eq!(m.summary(), "");
        let fields = Fields {
            fields: vec![fields::Field {
                name: "Title".into(),
                values: vec!["one".into()],
            }],
            writable: true,
        };
        m.set_fields(vec![
            ("C:\\M\\01 one.flac".into(), Ok(fields)),
            ("C:\\M\\02 two.flac".into(), Err("damaged".into())),
        ]);
        let items = m.items.as_ref().unwrap();
        assert!(!items[0].read_only);
        assert!(items[1].read_only, "library information only");
        let notes: Vec<&str> = m
            .rows
            .iter()
            .filter(|r| r.kind == RowKind::Note)
            .map(|r| r.change.as_str())
            .collect();
        assert_eq!(notes, ["the tags could not be read: damaged"]);
        assert_eq!(m.counts.notes, 1);
        // MusicBrainz without a proposal lists nothing, so it counts nothing.
        m.set_mode(Mode::MusicBrainz);
        assert!(m.rows.is_empty());
        assert_eq!(m.summary(), "Nothing will change");
    }

    #[test]
    fn combos_and_flags_edit_the_selected_operation() {
        let mut m = sample_model(Lang::En);
        m.select(0);
        assert_eq!(m.combo_text(Ctl::Kind), "Change case");
        assert_eq!(
            m.combo_index(Ctl::Field),
            Some(2),
            "after All fields and Artist"
        );
        assert_eq!(m.combo_choices(Ctl::Field)[0], "All fields");
        assert!(m.choose(Ctl::Case, 1));
        assert_eq!(m.ops[0].case, CaseMode::Upper);
        assert!(!m.choose(Ctl::Case, 1), "the same entry");
        assert!(m.choose(Ctl::Kind, 6));
        assert_eq!(m.ops[0].kind, Kind::Tidy);
        assert_eq!(m.ops[0].field, fields::TITLE, "the field stays");
        assert!(m.toggle_flag(Flag::Dashes));
        assert!(m.ops[0].dashes);
        assert!(!m.toggle_flag(Flag::Regex), "not a Tidy check box");
        m.select(1);
        assert!(m.set_text(false, "Pop"));
        assert!(!m.set_text(false, "Pop"));
        assert_eq!(m.ops[1].text, "Pop");
        assert!(m.add_op(Kind::FillDown));
        assert_eq!(m.sel, Some(2));
        assert_eq!(m.ops[2].kind, Kind::FillDown);
        assert_eq!(
            m.hint(),
            "The first file has no value here: the others lose theirs."
        );
        assert!(m.choose(Ctl::Field, 1), "Title");
        assert_eq!(m.hint(), "Copies “one” from the first file to the others.");
        // An invalid regular expression: the editor's message and the mark.
        assert!(m.choose(Ctl::Kind, 1));
        assert!(m.set_text(false, "(x"));
        assert!(m.toggle_flag(Flag::Regex));
        assert!(m.skipped(2));
        assert_eq!(m.op_rows()[2].1, "skipped");
        assert_eq!(
            m.selected_messages(),
            ["Skipped: regular expression: a “(” has no “)” (character 1)"]
        );
        assert!(m.rows[0].span);
        assert_eq!(m.rows[0].kind, RowKind::Error);
        assert!(m.rows[0]
            .change
            .starts_with("3. Find and replace — Skipped: "));
        assert!(m.move_selected(true));
        assert_eq!(m.sel, Some(1));
        assert!(m.remove_selected());
        assert_eq!(m.ops.len(), 3);
    }

    const SEARCH_PREFIX: &str = "https://musicbrainz.org/ws/2/release/?query=";
    const RELEASE_PREFIX: &str =
        "https://musicbrainz.org/ws/2/release/5f6c2a3e-8b1d-4c9a-9e2f-1a7b3c5d7e90";

    fn release_json() -> String {
        let tracks: Vec<String> = [("Harbour Lights", 296_400), ("Static Bloom", 221_300)]
            .iter()
            .enumerate()
            .map(|(i, (title, ms))| {
                format!(
                    r#"{{"id": "0d3a6e2c-4b8f-4e1a-9c7d-00000000000{n}", "position": {n},
                    "number": "{n}", "title": "{title}", "length": {ms},
                    "recording": {{"id": "7e1b9c4d-2a6f-4d8e-b3c5-00000000000{n}", "title": "{title}", "length": {ms}}}}}"#,
                    n = i + 1
                )
            })
            .collect();
        format!(
            r#"{{"id": "5f6c2a3e-8b1d-4c9a-9e2f-1a7b3c5d7e90", "title": "Low Tide Radio",
            "status": "Official", "date": "2019-03-15", "country": "GB",
            "artist-credit": [{{"name": "Northern Static", "artist": {{"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static"}}}}],
            "release-group": {{"id": "b1c2d3e4-f5a6-4b7c-8d9e-0f1a2b3c4d5e", "primary-type": "Album", "first-release-date": "2019-03-15"}},
            "media": [{{"position": 1, "format": "CD", "tracks": [{}]}}]}}"#,
            tracks.join(",")
        )
    }

    const SEARCH_JSON: &str = r#"{"count": 2, "offset": 0, "releases": [
        {"id": "5f6c2a3e-8b1d-4c9a-9e2f-1a7b3c5d7e90", "score": 100, "title": "Low Tide Radio",
         "status": "Official", "date": "2019-03-15", "country": "GB", "track-count": 2,
         "artist-credit": [{"name": "Northern Static", "artist": {"id": "e4b6c8d0-1f3a-4c5e-9b7d-2a4c6e8f0a1b", "name": "Northern Static"}}],
         "media": [{"format": "CD", "track-count": 2}]},
        {"id": "a81f0c3b-6d2e-4f7a-8b9c-0d1e2f3a4b5c", "score": 90, "title": "Low Tide Radio",
         "disambiguation": "deluxe edition", "date": "2020", "country": "XE", "track-count": 3,
         "artist-credit": [{"name": "Northern Static"}],
         "media": [{"format": "CD", "track-count": 3}]}]}"#;

    #[test]
    fn musicbrainz_search_fetch_match_and_propose() {
        let http = MockHttp::new();
        http.on(SEARCH_PREFIX, 200, SEARCH_JSON);
        http.on(RELEASE_PREFIX, 200, &release_json());
        let limiter = RateLimiter::with_clock(Duration::ZERO, Arc::new(ManualClock::new()));
        let tracks = vec![
            track("C:\\M\\01 Harbour Lights.flac", "Harbour Lights", 1, 296),
            track("C:\\M\\02 Static Bloom.flac", "Static Bloom", 2, 221),
            track("C:\\M\\Bonus.flac", "Bonus", 0, 100),
        ];
        let mut m = Model::new(Lang::En, tracks, Vec::new(), true);
        assert_eq!(
            (m.mb_artist.as_str(), m.mb_album.as_str()),
            ("Northern Static", "Low Tide Radio")
        );
        m.set_items(
            vec![
                item(
                    "C:\\M\\01 Harbour Lights.flac",
                    &[("Title", "Harbour Lights"), ("Date", "2019")],
                ),
                item(
                    "C:\\M\\02 Static Bloom.flac",
                    &[("Title", "Static bloom"), ("Date", "2019")],
                ),
                item("C:\\M\\Bonus.flac", &[("Title", "Bonus")]),
            ],
            Vec::new(),
        );
        m.set_mode(Mode::MusicBrainz);
        assert_eq!(m.candidates_empty_text(), "Search MusicBrainz for the album, choose a release and check the proposed tags before applying them.");
        // Search.
        let (seq, req) = m.search_request().unwrap();
        assert!(m.busy());
        assert_eq!(m.mb_status_line(), "Searching MusicBrainz…");
        assert!(matches!(
            &req,
            Request::Search {
                tracks: Some(3),
                ..
            }
        ));
        let answer = bulk_mb::lookup(&http, &limiter, &req);
        assert!(!m.answer(seq + 1, answer.clone()), "not the newest request");
        assert!(m.answer(seq, answer));
        assert_eq!(m.candidates.len(), 2);
        assert_eq!(m.cand_sel, Some(0));
        assert_eq!(m.mb_status_line(), "2 releases found");
        assert_eq!(
            m.empty_text(),
            "Choose a release to see the tags it proposes."
        );
        // Use release.
        let (seq, req) = m.fetch_request().unwrap();
        assert!(
            matches!(&req, Request::Fetch { id } if id == "5f6c2a3e-8b1d-4c9a-9e2f-1a7b3c5d7e90")
        );
        assert!(m.answer(seq, bulk_mb::lookup(&http, &limiter, &req)));
        assert_eq!(
            m.mb_status_line(),
            "2 of 3 files matched to “Low Tide Radio”"
        );
        let rows: Vec<(&str, &str, &str)> = m
            .rows
            .iter()
            .map(|r| (r.file.as_str(), r.field.as_str(), r.change.as_str()))
            .collect();
        assert!(rows.contains(&("01 Harbour Lights.flac", "Date", "2019 → 2019-03-15")));
        assert!(rows.contains(&(
            "02 Static Bloom.flac",
            "Title",
            "Static bloom → Static Bloom"
        )));
        assert!(rows.contains(&(
            "02 Static Bloom.flac",
            "Album artist",
            "(empty) → Northern Static"
        )));
        assert!(rows.contains(&(
            "Bonus.flac",
            "",
            "no track of the release matches this file"
        )));
        assert!(
            !rows.iter().any(|r| r.1.starts_with("MUSICBRAINZ_")),
            "IDs off"
        );
        // With the IDs.
        m.set_ids(true);
        assert!(m.rows.iter().any(|r| r.field == "MUSICBRAINZ_ALBUMID"));
        // Apply writes the proposal; Discard drops it.
        let batch = m.apply().unwrap();
        assert_eq!(batch.len(), 2);
        assert!(batch[0].1.contains(&Edit::Set {
            name: "Date".into(),
            values: vec!["2019-03-15".into()]
        }));
        m.discard();
        assert!(m.proposal.is_none());
        assert_eq!(m.mb_status_line(), "2 releases found");
        assert_eq!(http.request_count(), 2, "one search, one lookup");
        // Errors are texts.
        let (seq, _) = m.search_request().unwrap();
        m.answer(
            seq,
            Answer::Found(Err(MbError::Backoff { retry_after_s: 3 })),
        );
        assert_eq!(m.mb_status_line(), "MusicBrainz is busy; try again in 3 s.");
        m.mb_album = "  ".into();
        assert!(m.search_request().is_none());
        assert_eq!(m.mb_status, MbStatus::NeedAlbum);
        let mut offline = Model::new(Lang::En, Vec::new(), Vec::new(), false);
        assert!(offline.search_request().is_none());
        assert_eq!(
            offline.candidates_empty_text(),
            "MusicBrainz cannot be used: this session has no network client."
        );
    }

    #[test]
    fn demo_pages() {
        let tracks = fixture_tracks();
        let m = demo(Lang::En, &tracks, "");
        assert_eq!(m.tracks.len(), 10);
        assert_eq!(m.ops.len(), 5);
        assert_eq!(m.counts.errors, 0);
        assert_eq!(m.summary(), "13 fields in 10 files will change");
        let e = demo(Lang::En, &tracks, "errors");
        assert_eq!(
            e.counts,
            Counts {
                fields: 9,
                files: 9,
                errors: 2,
                notes: 2
            }
        );
        assert!(e.rows[0].span);
        assert!(e.skipped(0));
        let mb = demo(Lang::En, &tracks, "musicbrainz");
        assert_eq!(mb.mode, Mode::MusicBrainz);
        assert_eq!(
            mb.mb_status,
            MbStatus::Matched {
                matched: 10,
                total: 11,
                title: "Low Tide Radio".into()
            }
        );
        assert_eq!(mb.counts.fields, 21);
        assert_eq!(mb.counts.notes, 1);
        assert!(mb
            .rows
            .iter()
            .any(|r| r.change == "Lighthouse Keeper → The Lighthouse Keeper"));
    }
}

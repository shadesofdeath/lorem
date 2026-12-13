//! Bulk tag editing (Faz 28): an ordered list of [`Op`]s applied to the fields of
//! many tracks at once, a per-field [`Preview`] with validation, and the edit lists
//! the tag writer applies ([`Preview::plan`]), together with their inverse for undo.
//!
//! Pure logic: nothing here reads or writes files. [`preview`] never panics; an
//! operation that cannot run (an invalid field name, a regular expression that does
//! not compile, …) is reported as an [`OpError`] and skipped, the others still run.
//! Every problem is data (enums with positions), for the interface to localize.
//!
//! # Items
//!
//! An [`Item`] is a file's path, its current field values keyed by canonical name (as
//! [`fields::read_fields`] gives them; [`Item::new`] canonicalizes other spellings),
//! optional read-only values for templates ([`Item::extra`], e.g. `codec`) and whether
//! the file is read-only. Templates ([`Value::Template`], the title-format language of
//! [`crate::playlist::titleformat`]) see:
//! - every tag field by its lowercase name or alias: `{artist}`, `%album artist%`,
//!   `{tracknumber}`, `{totaltracks}`, `{discnumber}`, `{date}`, `{mood}`, …; the values
//!   of a multi-value field are joined with `; `;
//! - `filename` (with its extension), `filestem` (without), `folder` / `directory`
//!   (the folder's path), `foldername` (the folder's own name) and `path`;
//! - [`Item::extra`] for any other name (a tag field with that name wins).
//!
//! Operations run in order, each on the values the previous ones left, so a template
//! or a numbering group sees the result of the operations before it.
//!
//! # Values
//!
//! Operations work on lists of values (one per value of a multi-value field). Every
//! list an operation produces is cleaned the way the tag writer stores it: NUL removed,
//! values trimmed, empty and repeated values dropped, and plain digits in the four
//! number fields lose their leading zeros (`03` → `3`; numbers are stored without
//! padding). An empty list removes the field. Text that becomes values (a template
//! result, a single value copied into a multi-value field, a part of a file name or of
//! a split) is split on `;` for multi-value fields ([`fields::is_multi`]), as in the
//! Properties window.
//!
//! # Preview and apply
//!
//! [`preview`] lists, per item and in input order, the fields whose final values differ
//! from the item's own (old and new values, unchanged fields omitted), each with the
//! reason the tag writer would refuse it ([`ChangeError`]), plus [`Note`]s about items an
//! operation left alone (a file name that does not fit the pattern, …).
//! [`Preview::plan`] turns the valid changes into per-file [`Edit`] lists and the edits
//! that restore the old values.

use crate::i18n::{self, Lang};
use crate::playlist::titleformat::{FieldSource, Format, Problem};
use crate::tags::fields::{self, Fields, STANDARD};
use crate::tags::filename::{parse_pattern, Pattern, PatternError};
use crate::tags::write::Edit;
use crate::util::regex::{MatchError, Regex, RegexError};
use crate::util::text::fold;
use std::collections::{BTreeMap, HashMap};

/// Field values by canonical name.
pub type FieldValues = BTreeMap<String, Vec<String>>;

/// Tag edits per file: the shape of the tag writer's batch (`app::tagger::Batch`).
pub type Batch = Vec<(String, Vec<Edit>)>;

/// Words Title Case keeps in lower case inside English text (README §11).
pub const SMALL_WORDS_EN: &[&str] = &["a", "an", "the", "of", "in", "on", "and", "or", "to"];

/// Words Title Case keeps in lower case inside Turkish text: the conjunctions and the
/// question particle that Turkish spelling rules write in lower case in titles.
pub const SMALL_WORDS_TR: &[&str] = &[
    "ve", "ile", "ya", "veya", "de", "da", "ki", "mı", "mi", "mu", "mü",
];

/// Most steps one regular-expression search may take on one value (tag values are
/// short; this keeps a pathological pattern over many items from hanging).
const REGEX_STEPS: u64 = 100_000;

/// One file to edit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Item {
    pub path: String,
    /// Current values by canonical field name (names without values are left out).
    pub fields: FieldValues,
    /// Read-only template values by lowercase name (`codec`, `bitrate`, `length`, …).
    pub extra: BTreeMap<String, String>,
    /// The file's format cannot be written: every change gets [`ChangeError::ReadOnly`].
    pub read_only: bool,
}

impl Item {
    /// An item whose field names are made canonical ([`fields::canonical_name`]:
    /// `ARTIST` → `Artist`, `tracknumber` → `Track number`, `mood` → `MOOD`); invalid
    /// names and blank values are dropped, names that become equal are merged.
    pub fn new(path: impl Into<String>, values: FieldValues) -> Item {
        let mut map = FieldValues::new();
        for (name, list) in values {
            let Some(name) = fields::canonical_name(&name) else {
                continue;
            };
            let list: Vec<String> = list.into_iter().filter(|v| !v.trim().is_empty()).collect();
            if !list.is_empty() {
                map.entry(name).or_default().extend(list);
            }
        }
        Item {
            path: path.into(),
            fields: map,
            ..Item::default()
        }
    }

    /// An item from what [`fields::read_fields`] gave for `path`.
    pub fn from_fields(path: impl Into<String>, f: &Fields) -> Item {
        Item {
            path: path.into(),
            fields: f
                .fields
                .iter()
                .filter(|x| !x.values.is_empty())
                .map(|x| (x.name.clone(), x.values.clone()))
                .collect(),
            extra: BTreeMap::new(),
            read_only: !f.writable,
        }
    }

    /// The item with a read-only template value (`name` is lowercased).
    pub fn with_extra(mut self, name: &str, value: impl Into<String>) -> Item {
        self.extra.insert(name.trim().to_lowercase(), value.into());
        self
    }
}

/// The item's own values for templates (see the module documentation).
impl FieldSource for Item {
    fn field(&self, name: &str) -> Option<String> {
        Source {
            item: self,
            overlay: &[],
            names: &[],
        }
        .field(name)
    }
}

/// The fields an operation works on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// These fields, in any spelling [`fields::canonical_name`] accepts.
    Fields(Vec<String>),
    /// Every field the item has when the operation runs, except the four number fields.
    All,
}

/// What [`Op::Set`] writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    /// The same text for every item.
    Text(String),
    /// A title-format template evaluated per item, e.g. `{artist} – {album}`.
    Template(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaseMode {
    /// Every word capitalized except small words inside the text; acronyms, roman
    /// numerals and deliberately mixed-case words (McCartney) are kept.
    Title,
    Upper,
    Lower,
    /// Lower case except the first word of each sentence, acronyms, roman numerals
    /// and (English) the pronoun I.
    Sentence,
}

/// The language whose case rules a case change follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TextLang {
    /// Unicode case mapping; Title Case keeps [`SMALL_WORDS_EN`] small.
    #[default]
    English,
    /// Turkish dotted and dotless i (`i` ↔ `İ`, `ı` ↔ `I`); Title Case keeps
    /// [`SMALL_WORDS_TR`] small.
    Turkish,
    /// Turkish rules for a value that contains `ğ`, `ı`, `İ` or `ş` (either case),
    /// English otherwise; Title Case keeps the words of both lists small.
    Auto,
}

/// Where [`Op::Number`] starts again from 1.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Restart {
    /// One run over all items.
    #[default]
    Never,
    /// For each disc of each album (same album artist, album and disc number).
    PerDisc,
    /// For each album (same album artist and album).
    PerAlbum,
}

/// Which way [`Op::Feat`] moves a featured-artist credit (`feat.`, `ft.`, `featuring`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feat {
    /// `Song (feat. X)` in Title → Title `Song`; X joins the Artist as ` feat. X` after
    /// the last artist value, or as a value of its own with `as_value`. Items without
    /// an artist are left alone; a credit the artist already names is only removed.
    TitleToArtist { as_value: bool },
    /// `A feat. X` in an Artist value → that value becomes `A` and Title gets
    /// ` (feat. X)`. A title that already credits X keeps its text; a title crediting
    /// someone else leaves the item alone.
    ArtistToTitle,
}

/// One bulk operation. Field names may be written in any spelling
/// [`fields::canonical_name`] accepts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    /// Sets a field to a text or a template (an empty result removes the field); with
    /// `only_if_empty`, only items that have no value in that field.
    Set {
        field: String,
        value: Value,
        only_if_empty: bool,
    },
    /// Find & replace in every value of the target fields. Literal text, or a regular
    /// expression ([`crate::util::regex`]) whose replacement takes `$1`, `${1}` and
    /// `$$`. `ignore_case` matches without regard to case (literal text pairs the
    /// Turkish i's too; a regular expression does not, see its documentation); `all`
    /// replaces every occurrence in a value instead of the first one.
    Replace {
        target: Target,
        find: String,
        with: String,
        regex: bool,
        ignore_case: bool,
        all: bool,
    },
    /// Changes the case of every value of the target fields.
    Case {
        target: Target,
        mode: CaseMode,
        lang: TextLang,
    },
    /// White space cleanup of every value of the target fields ([`tidy`]): trimmed,
    /// runs of white space collapsed, invisible characters removed; optionally curly
    /// quotes and Unicode dashes made plain ASCII.
    Whitespace {
        target: Target,
        quotes: bool,
        dashes: bool,
    },
    /// Track numbers 1..n in item order (plain digits); with `total`, Total tracks is
    /// set to the size of the run.
    Number { total: bool, restart: Restart },
    /// The fields a file-name pattern ([`crate::tags::filename`]) finds in the path;
    /// items whose path does not fit are left alone ([`NoteKind::NoMatch`]).
    FromFileName { pattern: String },
    /// Field `from` → field `to`; with `only_if_empty`, only where `to` is empty. Items
    /// where `from` is empty are left alone (use [`Op::Remove`] to clear a field).
    Copy {
        from: String,
        to: String,
        only_if_empty: bool,
    },
    /// Exchanges the values of two fields.
    Swap { a: String, b: String },
    /// Removes these fields.
    Remove { fields: Vec<String> },
    /// Adds a value to a multi-value field unless it is there already (compared
    /// without regard to case).
    AddValue { field: String, value: String },
    /// Removes a value from a field (compared without regard to case).
    RemoveValue { field: String, value: String },
    /// Splits a field's text at the first `separator`: the part before goes to `left`,
    /// the part after to `right` (`Artist - Title` in Title → Artist + Title). Items
    /// without the separator, or with an empty part, are left alone
    /// ([`NoteKind::NoSeparator`]).
    Split {
        field: String,
        separator: String,
        left: String,
        right: String,
    },
    /// Moves a featured-artist credit between Title and Artist.
    Feat(Feat),
}

/// An operation that cannot run, or a template problem.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpError {
    /// Index of the operation in the list.
    pub op: usize,
    pub kind: OpErrorKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpErrorKind {
    /// A field name [`fields::canonical_name`] rejects (as written, trimmed).
    InvalidField(String),
    /// The operation names no field.
    NoFields,
    /// Find & replace without text to find.
    EmptyFind,
    /// The regular expression does not compile (kind and byte position inside).
    Regex(RegexError),
    /// The file-name pattern is not valid.
    Pattern(PatternError),
    /// Something the template parser did not understand (kept as literal text). Only
    /// a warning: the operation still runs.
    Template(Problem),
    /// Split without a separator.
    EmptySeparator,
    /// The same field is named twice (copy, swap, the two sides of a split).
    SameField(String),
    /// A value can only be added to a multi-value field.
    NotMultiValue(String),
    /// Adding or removing an empty value.
    EmptyValue,
}

impl OpErrorKind {
    /// Whether the operation is skipped (everything but template problems).
    pub fn skips_op(&self) -> bool {
        !matches!(self, OpErrorKind::Template(_))
    }
}

/// Why the tag writer would refuse a change (`tags::write`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeError {
    /// Not a valid field name ([`fields::canonical_name`] gives none).
    InvalidName,
    /// Track number, Total tracks, Disc number and Total discs take one value of 1–9
    /// digits.
    MustBeNumber,
    /// The file's format cannot be written.
    ReadOnly,
}

/// Something an operation could not do for one item (the item is left as it was).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    /// Index of the operation in the list.
    pub op: usize,
    pub kind: NoteKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteKind {
    /// The path does not fit the file-name pattern.
    NoMatch,
    /// The field has a value but no separator (or a side of it would be empty).
    NoSeparator,
    /// A regular-expression search in this field ran out of steps; that value was
    /// left as it was.
    RegexBudget(String),
}

/// One field whose values change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldChange {
    pub name: String,
    pub old: Vec<String>,
    /// Empty: the field is removed.
    pub new: Vec<String>,
    pub error: Option<ChangeError>,
}

/// The changes of one item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemPreview {
    pub path: String,
    /// Standard fields first (in Properties order), then the others by name.
    pub changes: Vec<FieldChange>,
    pub notes: Vec<Note>,
}

/// The result of [`preview`]: one entry per item, in input order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Preview {
    pub items: Vec<ItemPreview>,
    pub op_errors: Vec<OpError>,
}

/// What [`Preview::plan`] gives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// The edits of every file with valid changes, in item order.
    pub edits: Batch,
    /// The edits that put the old values back (for the same files).
    pub undo: Batch,
    /// Changes left out because they are not valid: (path, field, reason).
    pub skipped: Vec<(String, String, ChangeError)>,
    /// Changed fields whose old values the tag writer cannot store again (a number
    /// field that was not plain digits): undo leaves them as changed. (path, field).
    pub lossy_undo: Vec<(String, String)>,
}

impl Preview {
    /// Whether an operation was skipped or a change is not valid.
    pub fn has_errors(&self) -> bool {
        self.op_errors.iter().any(|e| e.kind.skips_op())
            || self
                .items
                .iter()
                .any(|i| i.changes.iter().any(|c| c.error.is_some()))
    }

    /// Number of items with at least one change.
    pub fn changed_items(&self) -> usize {
        self.items.iter().filter(|i| !i.changes.is_empty()).count()
    }

    /// Number of field changes over all items.
    pub fn change_count(&self) -> usize {
        self.items.iter().map(|i| i.changes.len()).sum()
    }

    /// The tag edits of the valid changes (only changed fields; an empty new value is
    /// [`Edit::Remove`]) and their inverse for undo.
    pub fn plan(&self) -> Plan {
        let mut plan = Plan::default();
        for item in &self.items {
            let mut edits = Vec::new();
            let mut undo = Vec::new();
            for c in &item.changes {
                if let Some(e) = c.error {
                    plan.skipped.push((item.path.clone(), c.name.clone(), e));
                    continue;
                }
                edits.push(edit(&c.name, &c.new));
                if storable(&c.name, &c.old) {
                    undo.push(edit(&c.name, &c.old));
                } else {
                    plan.lossy_undo.push((item.path.clone(), c.name.clone()));
                }
            }
            if !edits.is_empty() {
                plan.edits.push((item.path.clone(), edits));
                if !undo.is_empty() {
                    plan.undo.push((item.path.clone(), undo));
                }
            }
        }
        plan
    }
}

fn edit(name: &str, values: &[String]) -> Edit {
    if values.is_empty() {
        Edit::Remove {
            name: name.to_string(),
        }
    } else {
        Edit::Set {
            name: name.to_string(),
            values: values.to_vec(),
        }
    }
}

/// Whether the tag writer accepts `values` for `name` (after its own cleaning).
fn storable(name: &str, values: &[String]) -> bool {
    let Some(canon) = fields::canonical_name(name) else {
        return false;
    };
    let cleaned = clean("", values.to_vec());
    !fields::is_number(&canon) || cleaned.is_empty() || plain_number(&cleaned)
}

/// One value of 1–9 ASCII digits (what the tag writer takes for number fields).
fn plain_number(values: &[String]) -> bool {
    matches!(values, [v] if (1..=9).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_digit()))
}

/// The problems of `ops` without any item (for checking while the user types).
pub fn check(ops: &[Op]) -> Vec<OpError> {
    compile(ops).1
}

/// Applies `ops` in order to every item and lists the resulting changes.
pub fn preview(items: &[Item], ops: &[Op]) -> Preview {
    let (steps, op_errors) = compile(ops);
    let mut work: Vec<Work> = items.iter().map(Work::new).collect();
    for (k, step) in steps.iter().enumerate() {
        let Some(step) = step else {
            continue;
        };
        if let Step::Number { total, restart } = step {
            number(&mut work, *total, *restart);
            continue;
        }
        for w in &mut work {
            w.apply(k, step);
        }
    }
    let mut names: HashMap<String, Option<String>> = HashMap::new();
    Preview {
        items: work.into_iter().map(|w| w.finish(&mut names)).collect(),
        op_errors,
    }
}

// ---- compiled operations ----

/// An operation with its names made canonical and its patterns compiled.
enum Step {
    Set {
        field: String,
        value: Compiled,
        only_if_empty: bool,
    },
    Replace {
        target: Target,
        finder: Finder,
        with: String,
        all: bool,
    },
    Case {
        target: Target,
        mode: CaseMode,
        lang: TextLang,
    },
    Whitespace {
        target: Target,
        quotes: bool,
        dashes: bool,
    },
    Number {
        total: bool,
        restart: Restart,
    },
    FromFileName(Pattern),
    Copy {
        from: String,
        to: String,
        only_if_empty: bool,
    },
    Swap {
        a: String,
        b: String,
    },
    Remove(Vec<String>),
    AddValue {
        field: String,
        value: String,
        folded: String,
    },
    RemoveValue {
        field: String,
        folded: String,
    },
    Split {
        field: String,
        separator: String,
        left: String,
        right: String,
    },
    Feat(Feat),
}

enum Compiled {
    /// Values already split for the field.
    Values(Vec<String>),
    Template {
        format: Format,
        /// The template's field names, resolved once.
        names: Vec<(String, Lookup)>,
    },
}

enum Finder {
    Plain(String),
    /// Needle folded with [`fold_char`].
    Folded(Vec<char>),
    Regex(Regex),
}

impl Finder {
    /// The value with the match(es) replaced; `None` when nothing matched (or the text
    /// stays the same).
    fn replace(&self, value: &str, with: &str, all: bool) -> Result<Option<String>, MatchError> {
        match self {
            Finder::Plain(needle) => {
                if !value.contains(needle.as_str()) {
                    return Ok(None);
                }
                Ok(Some(if all {
                    value.replace(needle.as_str(), with)
                } else {
                    value.replacen(needle.as_str(), with, 1)
                }))
            }
            Finder::Folded(needle) => Ok(replace_folded(value, needle, with, all)),
            Finder::Regex(re) => {
                let out = if all {
                    re.try_replace_all(value, with)?
                } else {
                    re.try_replace_first(value, with)?
                };
                Ok((out != value).then_some(out))
            }
        }
    }
}

fn compile(ops: &[Op]) -> (Vec<Option<Step>>, Vec<OpError>) {
    let mut steps = Vec::with_capacity(ops.len());
    let mut errors = Vec::new();
    for (k, op) in ops.iter().enumerate() {
        let mut kinds = Vec::new();
        let step = compile_op(op, &mut kinds);
        let skip = kinds.iter().any(OpErrorKind::skips_op);
        errors.extend(kinds.into_iter().map(|kind| OpError { op: k, kind }));
        steps.push(if skip { None } else { step });
    }
    (steps, errors)
}

/// The canonical name of `name`, or an error.
fn canonical(name: &str, errors: &mut Vec<OpErrorKind>) -> Option<String> {
    let c = fields::canonical_name(name);
    if c.is_none() {
        errors.push(OpErrorKind::InvalidField(name.trim().to_string()));
    }
    c
}

fn canonical_list(names: &[String], errors: &mut Vec<OpErrorKind>) -> Option<Vec<String>> {
    if names.is_empty() {
        errors.push(OpErrorKind::NoFields);
        return None;
    }
    let mut out: Vec<String> = Vec::with_capacity(names.len());
    let mut ok = true;
    for n in names {
        match canonical(n, errors) {
            Some(c) if !out.contains(&c) => out.push(c),
            Some(_) => {}
            None => ok = false,
        }
    }
    ok.then_some(out)
}

fn compile_target(target: &Target, errors: &mut Vec<OpErrorKind>) -> Option<Target> {
    match target {
        Target::All => Some(Target::All),
        Target::Fields(names) => canonical_list(names, errors).map(Target::Fields),
    }
}

/// `a` and `b` canonical and different.
fn two_fields(a: &str, b: &str, errors: &mut Vec<OpErrorKind>) -> Option<(String, String)> {
    let a = canonical(a, errors);
    let b = canonical(b, errors);
    let (a, b) = (a?, b?);
    if a == b {
        errors.push(OpErrorKind::SameField(a));
        return None;
    }
    Some((a, b))
}

fn compile_op(op: &Op, errors: &mut Vec<OpErrorKind>) -> Option<Step> {
    match op {
        Op::Set {
            field,
            value,
            only_if_empty,
        } => {
            let field = canonical(field, errors)?;
            let value = match value {
                Value::Text(text) => Compiled::Values(split_text(is_multi(&field), text)),
                Value::Template(src) => {
                    let (format, problems) = Format::parse_checked(src);
                    errors.extend(problems.into_iter().map(OpErrorKind::Template));
                    let names = format
                        .fields()
                        .into_iter()
                        .map(|n| {
                            let l = Lookup::of(&n);
                            (n, l)
                        })
                        .collect();
                    Compiled::Template { format, names }
                }
            };
            Some(Step::Set {
                field,
                value,
                only_if_empty: *only_if_empty,
            })
        }
        Op::Replace {
            target,
            find,
            with,
            regex,
            ignore_case,
            all,
        } => {
            let target = compile_target(target, errors);
            let finder = if find.is_empty() {
                errors.push(OpErrorKind::EmptyFind);
                None
            } else if *regex {
                match Regex::with_options(find, *ignore_case) {
                    Ok(re) => Some(Finder::Regex(re.with_step_limit(REGEX_STEPS))),
                    Err(e) => {
                        errors.push(OpErrorKind::Regex(e));
                        None
                    }
                }
            } else if *ignore_case {
                Some(Finder::Folded(find.chars().map(fold_char).collect()))
            } else {
                Some(Finder::Plain(find.clone()))
            };
            Some(Step::Replace {
                target: target?,
                finder: finder?,
                with: with.clone(),
                all: *all,
            })
        }
        Op::Case { target, mode, lang } => Some(Step::Case {
            target: compile_target(target, errors)?,
            mode: *mode,
            lang: *lang,
        }),
        Op::Whitespace {
            target,
            quotes,
            dashes,
        } => Some(Step::Whitespace {
            target: compile_target(target, errors)?,
            quotes: *quotes,
            dashes: *dashes,
        }),
        Op::Number { total, restart } => Some(Step::Number {
            total: *total,
            restart: *restart,
        }),
        Op::FromFileName { pattern } => match parse_pattern(pattern) {
            Ok(p) => Some(Step::FromFileName(p)),
            Err(e) => {
                errors.push(OpErrorKind::Pattern(e));
                None
            }
        },
        Op::Copy {
            from,
            to,
            only_if_empty,
        } => {
            let (from, to) = two_fields(from, to, errors)?;
            Some(Step::Copy {
                from,
                to,
                only_if_empty: *only_if_empty,
            })
        }
        Op::Swap { a, b } => {
            let (a, b) = two_fields(a, b, errors)?;
            Some(Step::Swap { a, b })
        }
        Op::Remove { fields: names } => Some(Step::Remove(canonical_list(names, errors)?)),
        Op::AddValue { field, value } => {
            let field = canonical(field, errors);
            let value = value.trim();
            if value.is_empty() {
                errors.push(OpErrorKind::EmptyValue);
            }
            let field = field?;
            if !is_multi(&field) {
                errors.push(OpErrorKind::NotMultiValue(field));
                return None;
            }
            (!value.is_empty()).then(|| Step::AddValue {
                field,
                value: value.to_string(),
                folded: fold(value),
            })
        }
        Op::RemoveValue { field, value } => {
            let field = canonical(field, errors);
            let value = value.trim();
            if value.is_empty() {
                errors.push(OpErrorKind::EmptyValue);
                return None;
            }
            Some(Step::RemoveValue {
                field: field?,
                folded: fold(value),
            })
        }
        Op::Split {
            field,
            separator,
            left,
            right,
        } => {
            let field = canonical(field, errors);
            if separator.is_empty() {
                errors.push(OpErrorKind::EmptySeparator);
            }
            let sides = two_fields(left, right, errors);
            let (field, (left, right)) = (field?, sides?);
            (!separator.is_empty()).then(|| Step::Split {
                field,
                separator: separator.clone(),
                left,
                right,
            })
        }
        Op::Feat(f) => Some(Step::Feat(*f)),
    }
}

// ---- per-item state ----

/// One item while the operations run: the fields an operation changed, over the
/// item's own values.
struct Work<'a> {
    item: &'a Item,
    /// Changed fields with their current values (empty: removed), in order of change.
    overlay: Vec<(String, Vec<String>)>,
    notes: Vec<Note>,
}

/// The current values of `name`: the overlay's, else the item's own.
fn current<'a>(item: &'a Item, overlay: &'a [(String, Vec<String>)], name: &str) -> &'a [String] {
    match overlay.iter().find(|(n, _)| n == name) {
        Some((_, v)) => v,
        None => item.fields.get(name).map(Vec::as_slice).unwrap_or(&[]),
    }
}

impl<'a> Work<'a> {
    fn new(item: &'a Item) -> Work<'a> {
        Work {
            item,
            overlay: Vec::new(),
            notes: Vec::new(),
        }
    }

    fn get(&self, name: &str) -> &[String] {
        current(self.item, &self.overlay, name)
    }

    /// Stores `values` (cleaned) for `name` unless that changes nothing.
    fn set(&mut self, name: &str, values: Vec<String>) {
        if self.get(name) == values.as_slice() {
            return;
        }
        let values = clean(name, values);
        if self.get(name) == values.as_slice() {
            return;
        }
        match self.overlay.iter_mut().find(|(n, _)| n == name) {
            Some(entry) => entry.1 = values,
            None => self.overlay.push((name.to_string(), values)),
        }
    }

    fn note(&mut self, op: usize, kind: NoteKind) {
        self.notes.push(Note { op, kind });
    }

    /// The fields [`Target::All`] means now: every field with values, except the
    /// number fields.
    fn all_names(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .item
            .fields
            .keys()
            .filter(|n| !self.get(n).is_empty())
            .cloned()
            .collect();
        for (n, v) in &self.overlay {
            if !v.is_empty() && !self.item.fields.contains_key(n) {
                out.push(n.clone());
            }
        }
        out.retain(|n| !fields::is_number(n));
        out
    }

    fn source<'s>(&'s self, names: &'s [(String, Lookup)]) -> Source<'s> {
        Source {
            item: self.item,
            overlay: &self.overlay,
            names,
        }
    }

    /// Runs one operation (`k` is its index) on this item.
    fn apply(&mut self, k: usize, step: &Step) {
        let all;
        let targets: &[String] = match step {
            Step::Replace { target, .. }
            | Step::Case { target, .. }
            | Step::Whitespace { target, .. } => match target {
                Target::Fields(names) => names,
                Target::All => {
                    all = self.all_names();
                    &all
                }
            },
            _ => &[],
        };
        match step {
            Step::Set {
                field,
                value,
                only_if_empty,
            } => {
                if *only_if_empty && !self.get(field).is_empty() {
                    return;
                }
                let values = match value {
                    Compiled::Values(v) => v.clone(),
                    Compiled::Template { format, names } => {
                        let text = format.eval(&self.source(names));
                        split_text(is_multi(field), &text)
                    }
                };
                self.set(field, values);
            }
            Step::Replace {
                finder, with, all, ..
            } => {
                for name in targets {
                    let mut out = Vec::new();
                    let mut changed = false;
                    let mut budget = false;
                    for v in self.get(name) {
                        match finder.replace(v, with, *all) {
                            Ok(Some(new)) => {
                                out.push(new);
                                changed = true;
                            }
                            Ok(None) => out.push(v.clone()),
                            Err(MatchError::BudgetExceeded) => {
                                out.push(v.clone());
                                budget = true;
                            }
                        }
                    }
                    if budget {
                        self.note(k, NoteKind::RegexBudget(name.clone()));
                    }
                    if changed {
                        self.set(name, out);
                    }
                }
            }
            Step::Case { mode, lang, .. } => {
                for name in targets {
                    let out = self
                        .get(name)
                        .iter()
                        .map(|v| change_case(v, *mode, *lang))
                        .collect();
                    self.set(name, out);
                }
            }
            Step::Whitespace { quotes, dashes, .. } => {
                for name in targets {
                    let out = self
                        .get(name)
                        .iter()
                        .map(|v| tidy(v, *quotes, *dashes))
                        .collect();
                    self.set(name, out);
                }
            }
            // Runs over all items at once (`number`).
            Step::Number { .. } => {}
            Step::FromFileName(pattern) => match pattern.apply(&self.item.path) {
                None => self.note(k, NoteKind::NoMatch),
                Some(pairs) => {
                    for (field, value) in pairs {
                        if let Some(name) = pattern_field(&field) {
                            self.set(name, split_text(is_multi(name), &value));
                        }
                    }
                }
            },
            Step::Copy {
                from,
                to,
                only_if_empty,
            } => {
                let source = self.get(from);
                if source.is_empty() || (*only_if_empty && !self.get(to).is_empty()) {
                    return;
                }
                let values = convert(source, is_multi(from), is_multi(to));
                self.set(to, values);
            }
            Step::Swap { a, b } => {
                let to_b = convert(self.get(a), is_multi(a), is_multi(b));
                let to_a = convert(self.get(b), is_multi(b), is_multi(a));
                self.set(a, to_a);
                self.set(b, to_b);
            }
            Step::Remove(names) => {
                for name in names {
                    self.set(name, Vec::new());
                }
            }
            Step::AddValue {
                field,
                value,
                folded,
            } => {
                let cur = self.get(field);
                if cur.iter().any(|v| fold(v.trim()) == *folded) {
                    return;
                }
                let mut out = cur.to_vec();
                out.push(value.clone());
                self.set(field, out);
            }
            Step::RemoveValue { field, folded } => {
                let cur = self.get(field);
                let out: Vec<String> = cur
                    .iter()
                    .filter(|v| fold(v.trim()) != *folded)
                    .cloned()
                    .collect();
                if out.len() != cur.len() {
                    self.set(field, out);
                }
            }
            Step::Split {
                field,
                separator,
                left,
                right,
            } => {
                let text = fields::join(self.get(field));
                if text.trim().is_empty() {
                    return;
                }
                let parts = text.find(separator.as_str()).and_then(|i| {
                    let l = text.get(..i)?.trim();
                    let r = text.get(i + separator.len()..)?.trim();
                    (!l.is_empty() && !r.is_empty()).then_some((l, r))
                });
                match parts {
                    Some((l, r)) => {
                        let lv = split_text(is_multi(left), l);
                        let rv = split_text(is_multi(right), r);
                        self.set(left, lv);
                        self.set(right, rv);
                    }
                    None => self.note(k, NoteKind::NoSeparator),
                }
            }
            Step::Feat(Feat::TitleToArtist { as_value }) => self.feat_to_artist(*as_value),
            Step::Feat(Feat::ArtistToTitle) => self.feat_to_title(),
        }
    }

    fn feat_to_artist(&mut self, as_value: bool) {
        let titles = self.get(fields::TITLE);
        let Some(title) = titles.first() else {
            return;
        };
        let Some(credit) = find_credit(title) else {
            return;
        };
        let rest = without(title, &credit);
        let artists = self.get(fields::ARTIST);
        if rest.is_empty() || artists.is_empty() {
            return;
        }
        let mut new_titles = titles.to_vec();
        if let Some(first) = new_titles.first_mut() {
            *first = rest;
        }
        let who = fold(&credit.who);
        let mut new_artists = artists.to_vec();
        if !artists.iter().any(|a| has_words(&fold(a), &who)) {
            if as_value {
                new_artists.push(credit.who.clone());
            } else if let Some(last) = new_artists.last_mut() {
                *last = format!("{last} feat. {}", credit.who);
            }
        }
        self.set(fields::TITLE, new_titles);
        self.set(fields::ARTIST, new_artists);
    }

    fn feat_to_title(&mut self) {
        let artists = self.get(fields::ARTIST);
        let found = artists.iter().enumerate().find_map(|(i, a)| {
            let credit = find_credit(a)?;
            let main = without(a, &credit);
            (!main.is_empty()).then_some((i, main, credit.who))
        });
        let Some((i, main, who)) = found else {
            return;
        };
        let titles = self.get(fields::TITLE);
        let Some(title) = titles.first() else {
            return;
        };
        let new_title = match find_credit(title) {
            Some(c) => {
                let (have, moving) = (fold(&c.who), fold(&who));
                if !has_words(&have, &moving) && !has_words(&moving, &have) {
                    return;
                }
                None
            }
            None => Some(format!("{title} (feat. {who})")),
        };
        let mut new_titles = titles.to_vec();
        if let (Some(t), Some(first)) = (new_title, new_titles.first_mut()) {
            *first = t;
        }
        let mut new_artists = artists.to_vec();
        if let Some(a) = new_artists.get_mut(i) {
            *a = main;
        }
        self.set(fields::ARTIST, new_artists);
        self.set(fields::TITLE, new_titles);
    }

    /// The item's changes: the overlay fields whose values differ from the item's own.
    fn finish(self, names: &mut HashMap<String, Option<String>>) -> ItemPreview {
        let Work {
            item,
            overlay,
            notes,
        } = self;
        let mut changes = Vec::new();
        for (name, new) in overlay {
            let old = item.fields.get(&name).cloned().unwrap_or_default();
            if old == new {
                continue;
            }
            let error = validate(&name, &new, item.read_only, names);
            changes.push(FieldChange {
                name,
                old,
                new,
                error,
            });
        }
        changes.sort_by(|a, b| {
            field_order(&a.name)
                .cmp(&field_order(&b.name))
                .then_with(|| a.name.cmp(&b.name))
        });
        ItemPreview {
            path: item.path.clone(),
            changes,
            notes,
        }
    }
}

/// Properties order: the standard fields first, then the rest.
fn field_order(name: &str) -> usize {
    STANDARD
        .iter()
        .position(|s| *s == name)
        .unwrap_or(STANDARD.len())
}

/// What the tag writer would say about storing `values` (already cleaned) in `name`;
/// `names` caches [`fields::canonical_name`].
fn validate(
    name: &str,
    values: &[String],
    read_only: bool,
    names: &mut HashMap<String, Option<String>>,
) -> Option<ChangeError> {
    if read_only {
        return Some(ChangeError::ReadOnly);
    }
    let canon = match names.get(name) {
        Some(c) => c.clone(),
        None => {
            let c = fields::canonical_name(name);
            names.insert(name.to_string(), c.clone());
            c
        }
    };
    match canon {
        None => Some(ChangeError::InvalidName),
        Some(c) if fields::is_number(&c) && !values.is_empty() && !plain_number(values) => {
            Some(ChangeError::MustBeNumber)
        }
        Some(_) => None,
    }
}

/// Track numbers for every item: 1..n per group of [`Restart`], in item order.
fn number(work: &mut [Work<'_>], total: bool, restart: Restart) {
    let keys: Vec<String> = work.iter().map(|w| group_key(w, restart)).collect();
    let mut sizes: HashMap<&str, usize> = HashMap::new();
    for k in &keys {
        *sizes.entry(k.as_str()).or_default() += 1;
    }
    let mut seen: HashMap<&str, usize> = HashMap::new();
    for (w, key) in work.iter_mut().zip(&keys) {
        let n = seen.entry(key.as_str()).or_default();
        *n += 1;
        w.set(fields::TRACK, vec![n.to_string()]);
        if total {
            let size = sizes.get(key.as_str()).copied().unwrap_or_default();
            w.set(fields::TRACKS, vec![size.to_string()]);
        }
    }
}

fn group_key(w: &Work<'_>, restart: Restart) -> String {
    let album = || {
        format!(
            "{}\u{1f}{}",
            fields::join(w.get(fields::ALBUM_ARTIST)),
            fields::join(w.get(fields::ALBUM))
        )
    };
    match restart {
        Restart::Never => String::new(),
        Restart::PerAlbum => album(),
        Restart::PerDisc => {
            let disc = fields::join(w.get(fields::DISC));
            format!("{}\u{1f}{}", album(), disc.trim_start_matches('0'))
        }
    }
}

/// The canonical name of a file-name pattern field (`tags::filename`).
fn pattern_field(field: &str) -> Option<&'static str> {
    Some(match field {
        "artist" => fields::ARTIST,
        "title" => fields::TITLE,
        "album" => fields::ALBUM,
        "tracknumber" => fields::TRACK,
        "date" => fields::DATE,
        "genre" => fields::GENRE,
        "album artist" => fields::ALBUM_ARTIST,
        "discnumber" => fields::DISC,
        _ => return None,
    })
}

/// [`fields::is_multi`] for a canonical name, without parsing it again.
fn is_multi(name: &str) -> bool {
    matches!(
        name,
        fields::ARTIST | fields::ALBUM_ARTIST | fields::GENRE | fields::COMPOSER
    ) || !STANDARD.contains(&name)
}

/// Text → values: split on `;` for multi-value fields ([`fields::split`]).
fn split_text(multi: bool, text: &str) -> Vec<String> {
    if multi {
        text.split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    } else {
        let t = text.trim();
        if t.is_empty() {
            Vec::new()
        } else {
            vec![t.to_string()]
        }
    }
}

/// Values of one field as values of another: several values into a single-value
/// field are joined with `; `, a single-value field's text into a multi-value field
/// is split on `;`.
fn convert(values: &[String], from_multi: bool, to_multi: bool) -> Vec<String> {
    match (from_multi, to_multi) {
        (true, false) if values.len() > 1 => vec![fields::join(values)],
        (false, true) => values.iter().flat_map(|v| split_text(true, v)).collect(),
        _ => values.to_vec(),
    }
}

/// Values as stored: NUL removed, trimmed, empty and repeated values dropped; in a
/// number field plain digits lose their leading zeros.
fn clean(name: &str, values: Vec<String>) -> Vec<String> {
    let number = fields::is_number(name);
    let mut out: Vec<String> = Vec::with_capacity(values.len());
    for mut v in values {
        if v.contains('\0') {
            v = v.replace('\0', "");
        }
        if v.trim().len() != v.len() {
            v = v.trim().to_string();
        }
        if number && v.len() > 1 && v.starts_with('0') && v.bytes().all(|b| b.is_ascii_digit()) {
            let digits = v.trim_start_matches('0');
            v = if digits.is_empty() {
                "0".to_string()
            } else {
                digits.to_string()
            };
        }
        if !v.is_empty() && !out.contains(&v) {
            out.push(v);
        }
    }
    out
}

// ---- templates ----

/// Where a template name takes its value from.
#[derive(Clone, Debug)]
enum Lookup {
    /// A tag field (canonical name), else [`Item::extra`].
    Tag(String),
    FileName,
    FileStem,
    Folder,
    FolderName,
    Path,
    /// Only [`Item::extra`].
    Extra,
}

impl Lookup {
    fn of(name: &str) -> Lookup {
        match name {
            "filename" => Lookup::FileName,
            "filestem" => Lookup::FileStem,
            "folder" | "directory" => Lookup::Folder,
            "foldername" => Lookup::FolderName,
            "path" => Lookup::Path,
            _ => fields::canonical_name(name).map_or(Lookup::Extra, Lookup::Tag),
        }
    }
}

/// Template values of an item at some point of the operations.
struct Source<'a> {
    item: &'a Item,
    overlay: &'a [(String, Vec<String>)],
    /// Names resolved in advance (others are resolved when asked for).
    names: &'a [(String, Lookup)],
}

impl FieldSource for Source<'_> {
    fn field(&self, name: &str) -> Option<String> {
        match self.names.iter().find(|(n, _)| n == name) {
            Some((_, lookup)) => self.value(name, lookup),
            None => self.value(name, &Lookup::of(name)),
        }
    }
}

impl Source<'_> {
    fn value(&self, name: &str, lookup: &Lookup) -> Option<String> {
        let path = self.item.path.as_str();
        let text = match lookup {
            Lookup::Tag(canon) => {
                let values = current(self.item, self.overlay, canon);
                if values.is_empty() {
                    self.item.extra.get(name).cloned()
                } else {
                    Some(fields::join(values))
                }
            }
            Lookup::FileName => Some(file_name(path).to_string()),
            Lookup::FileStem => Some(file_stem(path).to_string()),
            Lookup::Folder => Some(folder(path).to_string()),
            Lookup::FolderName => Some(folder_name(path).to_string()),
            Lookup::Path => Some(path.to_string()),
            Lookup::Extra => self.item.extra.get(name).cloned(),
        };
        text.filter(|t| !t.is_empty())
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit(['\\', '/']).next().unwrap_or(path)
}

fn file_stem(path: &str) -> &str {
    let name = file_name(path);
    match name.rfind('.') {
        Some(i) if i > 0 => name.get(..i).unwrap_or(name),
        _ => name,
    }
}

fn folder(path: &str) -> &str {
    path.rfind(['\\', '/'])
        .and_then(|i| path.get(..i))
        .unwrap_or_default()
}

fn folder_name(path: &str) -> &str {
    let f = folder(path);
    f.rsplit(['\\', '/']).next().unwrap_or(f)
}

// ---- find & replace ----

/// A character for case-insensitive comparison: its single-character lowercase,
/// with `I`, `İ`, `ı` and `i` all `i` (Turkish and English spellings match).
fn fold_char(c: char) -> char {
    match c {
        'I' | 'İ' | 'ı' => 'i',
        c if c.is_ascii() => c.to_ascii_lowercase(),
        c => {
            let mut l = c.to_lowercase();
            match (l.next(), l.next()) {
                (Some(x), None) => x,
                _ => c,
            }
        }
    }
}

/// `hay` with the first (or every) case-insensitive occurrence of the folded
/// `needle` replaced by `with`; `None` when there is none.
fn replace_folded(hay: &str, needle: &[char], with: &str, all: bool) -> Option<String> {
    let n = needle.len();
    if n == 0 {
        return None;
    }
    let chars: Vec<(usize, char)> = hay.char_indices().collect();
    let mut out = String::with_capacity(hay.len());
    let mut copied = 0;
    let mut found = false;
    let mut i = 0;
    while i + n <= chars.len() {
        let hit = chars
            .get(i..i + n)
            .is_some_and(|w| w.iter().zip(needle).all(|(&(_, c), &f)| fold_char(c) == f));
        if !hit {
            i += 1;
            continue;
        }
        let start = chars.get(i).map_or(hay.len(), |&(b, _)| b);
        let end = chars.get(i + n).map_or(hay.len(), |&(b, _)| b);
        out.push_str(hay.get(copied..start).unwrap_or_default());
        out.push_str(with);
        copied = end;
        found = true;
        i += n;
        if !all {
            break;
        }
    }
    if !found {
        return None;
    }
    out.push_str(hay.get(copied..).unwrap_or_default());
    Some(out)
}

// ---- featured artists ----

/// Markers of a featured-artist credit, lowercase (longer forms first).
const FEAT_MARKERS: [&str; 5] = ["featuring", "feat.", "feat", "ft.", "ft"];

/// A featured-artist credit in a text: the bytes it takes (brackets included) and the
/// names credited.
struct Credit {
    start: usize,
    end: usize,
    who: String,
}

/// Length of the feat marker `s` starts with (ASCII case-insensitive), when white
/// space follows it.
fn marker_len(s: &str) -> Option<usize> {
    FEAT_MARKERS.iter().find_map(|m| {
        let head = s.get(..m.len())?;
        let rest = s.get(m.len()..)?;
        (head.eq_ignore_ascii_case(m) && rest.starts_with(char::is_whitespace)).then_some(m.len())
    })
}

/// The first credit of `s`: `(feat. X)` / `[ft. X]`, or a bare `feat. X` running to a
/// bracket, a spaced ` - ` or the end.
fn find_credit(s: &str) -> Option<Credit> {
    let mut prev: Option<char> = None;
    for (i, c) in s.char_indices() {
        if let Some(close) = match c {
            '(' => Some(')'),
            '[' => Some(']'),
            _ => None,
        } {
            if let Some(credit) = bracketed_credit(s, i, close) {
                return Some(credit);
            }
        }
        if prev.is_none_or(char::is_whitespace) {
            if let Some(credit) = bare_credit(s, i) {
                return Some(credit);
            }
        }
        prev = Some(c);
    }
    None
}

/// `(feat. X)` whose bracket is at byte `open`.
fn bracketed_credit(s: &str, open: usize, close: char) -> Option<Credit> {
    let inner = s.get(open + 1..)?;
    let lead = inner.len() - inner.trim_start().len();
    let m = marker_len(inner.get(lead..)?)?;
    let rel = inner.find(close)?;
    let who = inner.get(lead + m..rel)?.trim();
    (!who.is_empty()).then(|| Credit {
        start: open,
        end: open + 1 + rel + close.len_utf8(),
        who: who.to_string(),
    })
}

/// A bare `feat. X` starting at byte `at`.
fn bare_credit(s: &str, at: usize) -> Option<Credit> {
    let tail = s.get(at..)?;
    let m = marker_len(tail)?;
    let names = tail.get(m..)?;
    let stop = [names.find(['(', '[', ')', ']']), names.find(" - ")]
        .into_iter()
        .flatten()
        .min()
        .unwrap_or(names.len());
    let who = names.get(..stop)?.trim();
    (!who.is_empty()).then(|| Credit {
        start: at,
        end: at + m + stop,
        who: who.to_string(),
    })
}

/// Whether `needle` occurs in `hay` as whole words: not inside a longer word (both
/// folded; `ed` is in `sam & ed`, not in `edwyn collins`).
fn has_words(hay: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let mut from = 0;
    while let Some(i) = hay.get(from..).and_then(|h| h.find(needle)) {
        let start = from + i;
        let end = start + needle.len();
        let before = hay.get(..start).and_then(|h| h.chars().next_back());
        let after = hay.get(end..).and_then(|h| h.chars().next());
        if !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric) {
            return true;
        }
        from = start + needle.chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// `s` without the credit, the two sides joined by one space.
fn without(s: &str, c: &Credit) -> String {
    let left = s.get(..c.start).unwrap_or_default().trim_end();
    let right = s.get(c.end..).unwrap_or_default().trim_start();
    if right.is_empty() {
        left.to_string()
    } else if left.is_empty() {
        right.to_string()
    } else if right.starts_with([')', ']', ',', '.', ';', ':']) {
        format!("{left}{right}")
    } else {
        format!("{left} {right}")
    }
}

// ---- white space ----

/// White space cleanup of one value: every line trimmed, runs of white space
/// (tabs, no-break and other Unicode spaces) collapsed into one space, zero-width
/// spaces, byte order marks and other control characters removed, empty lines at the
/// ends dropped and runs of empty lines collapsed into one (line breaks stay as they
/// were: `\r\n` when the text has any). With `quotes`, curly quotes (and the backtick
/// and acute accent used as apostrophes) become `'` and `"`; with `dashes`, Unicode
/// hyphens, dashes and the minus sign become `-`.
pub fn tidy(text: &str, quotes: bool, dashes: bool) -> String {
    if !text.contains('\n') {
        return tidy_line(text, quotes, dashes);
    }
    let crlf = text.contains("\r\n");
    let mut lines: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let line = tidy_line(raw, quotes, dashes);
        if line.is_empty() && lines.last().is_none_or(String::is_empty) {
            continue;
        }
        lines.push(line);
    }
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    lines.join(if crlf { "\r\n" } else { "\n" })
}

fn tidy_line(line: &str, quotes: bool, dashes: bool) -> String {
    let mut out = String::with_capacity(line.len());
    let mut gap = false;
    for c in line.chars() {
        if c.is_whitespace() {
            gap = true;
            continue;
        }
        if c.is_control() || matches!(c, '\u{200B}' | '\u{FEFF}') {
            continue;
        }
        if gap && !out.is_empty() {
            out.push(' ');
        }
        gap = false;
        let c = if quotes { straight_quote(c) } else { c };
        out.push(if dashes { ascii_dash(c) } else { c });
    }
    out
}

fn straight_quote(c: char) -> char {
    match c {
        '\u{2018}' | '\u{2019}' | '\u{201A}' | '\u{201B}' | '\u{02BC}' | '`' | '\u{00B4}' => '\'',
        '\u{201C}' | '\u{201D}' | '\u{201E}' | '\u{201F}' => '"',
        c => c,
    }
}

fn ascii_dash(c: char) -> char {
    match c {
        '\u{2010}'..='\u{2015}' | '\u{2212}' | '\u{FE58}' | '\u{FE63}' | '\u{FF0D}' => '-',
        c => c,
    }
}

// ---- case ----

/// `text` in another case ([`CaseMode`]) with the rules of `lang`.
///
/// Title Case capitalizes the first letter of every word and lowers the rest, except:
/// small words ([`SMALL_WORDS_EN`] / [`SMALL_WORDS_TR`]) stay lower case unless they are
/// the first or last word or open a sub-phrase (after `(`, `[`, `"`, `:`, `!`, `?`, `–`,
/// `—` or a spaced ` - `); dotted acronyms (`R.E.M.`) are upper case; words in capitals
/// (`BBC`, `AC/DC`, `CDs`, `TRT'de`) are kept unless most words of the text are in
/// capitals (then they are shouting and get rewritten too); roman numerals made of I, V
/// and X (`ii` → `II`, and longer ones written in capitals) are upper case;
/// deliberately mixed-case words (`McCartney`, `iPhone`) are kept. Letters after an
/// apostrophe stay lower case (`Don't`, `İstanbul'da`), except an Irish `O'` (`O'Brien`)
/// in English; ` 'n' ` stays lower case inside the text.
pub fn change_case(text: &str, mode: CaseMode, lang: TextLang) -> String {
    let tr = match lang {
        TextLang::English => false,
        TextLang::Turkish => true,
        TextLang::Auto => looks_turkish(text),
    };
    match mode {
        CaseMode::Upper => upper(text, tr),
        CaseMode::Lower => lower(text, tr),
        CaseMode::Title => {
            let small: &[&[&str]] = match lang {
                TextLang::English => &[SMALL_WORDS_EN],
                TextLang::Turkish => &[SMALL_WORDS_TR],
                TextLang::Auto => &[SMALL_WORDS_EN, SMALL_WORDS_TR],
            };
            title_case(text, tr, small)
        }
        CaseMode::Sentence => sentence_case(text, tr),
    }
}

/// Letters only Turkish uses among the languages tags are usually in.
fn looks_turkish(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c, 'ğ' | 'Ğ' | 'ı' | 'İ' | 'ş' | 'Ş'))
}

fn upper(s: &str, tr: bool) -> String {
    if tr {
        i18n::to_upper_in(Lang::Tr, s)
    } else {
        s.to_uppercase()
    }
}

fn lower(s: &str, tr: bool) -> String {
    if tr {
        return i18n::to_lower_in(Lang::Tr, s);
    }
    let l = s.to_lowercase();
    if s.contains('İ') {
        // Unicode lowers İ to i + a combining dot.
        l.replace("i\u{307}", "i")
    } else {
        l
    }
}

fn upper_char(c: char, tr: bool) -> String {
    match c {
        'i' if tr => "İ".to_string(),
        c => c.to_uppercase().collect(),
    }
}

const APOSTROPHES: [char; 3] = ['\'', '\u{2019}', '\u{02BC}'];

fn is_separator(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '-' | '/'
                | '_'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '"'
                | '\u{201C}'
                | '\u{201D}'
                | '\u{201E}'
                | '\u{AB}'
                | '\u{BB}'
                | '\u{2010}'..='\u{2015}'
        )
}

/// A word: a run of non-separators with at least one letter or digit; `core` runs
/// from its first to its last letter or digit (byte offsets into the text).
struct Word {
    core: (usize, usize),
    end: usize,
}

fn words(s: &str) -> Vec<Word> {
    let mut out = Vec::new();
    let mut start: Option<usize> = None;
    for (i, c) in s.char_indices().chain(std::iter::once((s.len(), ' '))) {
        if is_separator(c) {
            if let Some(st) = start.take() {
                if let Some(w) = word_at(s, st, i) {
                    out.push(w);
                }
            }
        } else if start.is_none() {
            start = Some(i);
        }
    }
    out
}

fn word_at(s: &str, start: usize, end: usize) -> Option<Word> {
    let w = s.get(start..end)?;
    let a = w.find(char::is_alphanumeric)?;
    let (b, c) = w.char_indices().rev().find(|(_, c)| c.is_alphanumeric())?;
    Some(Word {
        core: (start + a, start + b + c.len_utf8()),
        end,
    })
}

/// Whether most words are in capitals (words of two or more letters, all upper
/// case, against words with a lower-case letter): capitals are then shouting, not
/// acronyms.
fn shouting(s: &str, words: &[Word]) -> bool {
    let (mut caps, mut lower) = (0, 0);
    for w in words {
        let core = s.get(w.core.0..w.core.1).unwrap_or_default();
        let mut letters = 0;
        let mut all_upper = true;
        let mut has_lower = false;
        for c in core.chars().filter(|c| c.is_alphabetic()) {
            letters += 1;
            if c.is_lowercase() {
                has_lower = true;
            }
            if !c.is_uppercase() {
                all_upper = false;
            }
        }
        if has_lower {
            lower += 1;
        } else if letters >= 2 && all_upper {
            caps += 1;
        }
    }
    caps > lower
}

/// `R.E.M`, `l.a`: single letters joined by dots.
fn is_dotted(core: &str) -> bool {
    let mut n = 0;
    for part in core.split('.') {
        let mut cs = part.chars();
        match (cs.next(), cs.next()) {
            (Some(c), None) if c.is_alphabetic() => n += 1,
            _ => return false,
        }
    }
    n >= 2
}

/// Value of a roman numeral in canonical form (upper-case ASCII, 1–3999: `IV`, not
/// `IIII`; `XC`, not `LXL`).
fn roman_value(s: &str) -> Option<u32> {
    const DIGITS: [(u32, &str); 13] = [
        (1000, "M"),
        (900, "CM"),
        (500, "D"),
        (400, "CD"),
        (100, "C"),
        (90, "XC"),
        (50, "L"),
        (40, "XL"),
        (10, "X"),
        (9, "IX"),
        (5, "V"),
        (4, "IV"),
        (1, "I"),
    ];
    // MMMDCCCLXXXVIII (3888) is the longest.
    if s.is_empty() || s.len() > 15 {
        return None;
    }
    let mut total: u32 = 0;
    let mut prev = 0;
    for c in s.chars().rev() {
        let v = match c {
            'I' => 1,
            'V' => 5,
            'X' => 10,
            'L' => 50,
            'C' => 100,
            'D' => 500,
            'M' => 1000,
            _ => return None,
        };
        if v < prev {
            total = total.checked_sub(v)?;
        } else {
            total += v;
            prev = v;
        }
    }
    if !(1..=3999).contains(&total) {
        return None;
    }
    let mut canonical = String::with_capacity(s.len());
    let mut n = total;
    for (value, digits) in DIGITS {
        while n >= value {
            canonical.push_str(digits);
            n -= value;
        }
    }
    (canonical == s).then_some(total)
}

/// Whether Title / Sentence case writes `core` as a roman numeral: upper case and
/// I/V/X-only or 4+ letters in shouting text; I/V/X-only, 2+ letters otherwise when
/// not already in capitals (capitals in mixed text are kept as acronyms anyway).
fn roman(core: &str, shouting: bool) -> bool {
    if core.is_empty() || !core.is_ascii() {
        return false;
    }
    let up = core.to_ascii_uppercase();
    if roman_value(&up).is_none() {
        return false;
    }
    let ivx = up.bytes().all(|b| matches!(b, b'I' | b'V' | b'X'));
    if core.bytes().all(|b| b.is_ascii_uppercase()) {
        shouting && (ivx || core.len() >= 4)
    } else {
        ivx && core.len() >= 2
    }
}

/// `core` kept as an acronym: its part before an apostrophe has two or more letters
/// or digits, all letters upper case (a plural `s` may end it: `CDs`); the part from
/// the apostrophe on is lowered (`TRT'DE` → `TRT'de`).
fn acronym(core: &str, tr: bool) -> Option<String> {
    let cut = core.find(APOSTROPHES).unwrap_or(core.len());
    let head = core.get(..cut)?;
    let tail = core.get(cut..)?;
    let (mut alnum, mut upper_count) = (0, 0);
    let mut chars = head.chars().peekable();
    while let Some(c) = chars.next() {
        if c.is_alphanumeric() {
            alnum += 1;
        }
        if c.is_uppercase() {
            upper_count += 1;
        } else if c.is_alphabetic() {
            let plural = c == 's' && chars.peek().is_none() && upper_count >= 2;
            if !plural {
                return None;
            }
        }
    }
    (alnum >= 2 && upper_count >= 1).then(|| format!("{head}{}", lower(tail, tr)))
}

/// Deliberate mixed case: an upper-case letter right after a lower-case one, and more
/// lower-case than upper-case letters (`McCartney`, `iPhone`, `DeBarge`).
fn is_camel(core: &str) -> bool {
    let (mut lo, mut up, mut hump, mut prev_lower) = (0, 0, false, false);
    for c in core.chars() {
        if c.is_lowercase() {
            lo += 1;
            prev_lower = true;
        } else if c.is_uppercase() {
            up += 1;
            hump |= prev_lower;
            prev_lower = false;
        } else {
            prev_lower = false;
        }
    }
    hump && lo > up
}

/// `core` with its first letter or digit upper case (a digit stays) and the rest lower
/// case; in English an Irish `O'` capitalizes the letter after it (not in `o'clock`).
fn capitalize(core: &str, tr: bool) -> String {
    let mut chars = core.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    let rest = chars.as_str();
    let mut out = String::with_capacity(core.len() + 2);
    out.push_str(&upper_char(first, tr));
    if !tr && matches!(first, 'o' | 'O') {
        let mut r = rest.chars();
        if let (Some(a), Some(l)) = (r.next(), r.next()) {
            let clock = rest
                .get(a.len_utf8()..)
                .is_some_and(|t| t.eq_ignore_ascii_case("clock"));
            if APOSTROPHES.contains(&a) && l.is_alphabetic() && !clock {
                out.push(a);
                out.push_str(&upper_char(l, tr));
                out.push_str(&lower(r.as_str(), tr));
                return out;
            }
        }
    }
    out.push_str(&lower(rest, tr));
    out
}

/// Whether the word before which `before` ends opens a sub-phrase.
fn starts_phrase(before: &str) -> bool {
    if before.ends_with(['(', '[', '{', '"', '\u{201C}', '\u{201E}', '\u{AB}']) {
        return true;
    }
    let t = before.trim_end();
    if t.ends_with([':', '!', '?', '\u{2013}', '\u{2014}']) {
        return true;
    }
    t.strip_suffix('-')
        .is_some_and(|head| head.ends_with(char::is_whitespace))
}

fn title_case(s: &str, tr: bool, small: &[&[&str]]) -> String {
    let words = words(s);
    let shout = shouting(s, &words);
    let last = words.len().saturating_sub(1);
    let mut out = String::with_capacity(s.len() + 4);
    let mut cursor = 0;
    for (i, w) in words.iter().enumerate() {
        let (cs, ce) = w.core;
        out.push_str(s.get(cursor..cs).unwrap_or_default());
        let core = s.get(cs..ce).unwrap_or_default();
        let before = s.get(..cs).unwrap_or_default();
        let after = s.get(ce..w.end).unwrap_or_default();
        let edge = i == 0 || i == last || starts_phrase(before);
        let wrapped = before.ends_with(APOSTROPHES) && after.starts_with(APOSTROPHES);
        out.push_str(&title_word(core, edge, wrapped, shout, tr, small));
        cursor = ce;
    }
    out.push_str(s.get(cursor..).unwrap_or_default());
    out
}

fn title_word(
    core: &str,
    edge: bool,
    wrapped: bool,
    shout: bool,
    tr: bool,
    small: &[&[&str]],
) -> String {
    if is_dotted(core) {
        return upper(core, tr);
    }
    if roman(core, shout) {
        return core.to_ascii_uppercase();
    }
    // The small words have at most four letters ("veya").
    if !edge && core.chars().nth(4).is_none() {
        let lowered = lower(core, tr);
        if small.iter().any(|list| list.contains(&lowered.as_str())) || (wrapped && lowered == "n")
        {
            return lowered;
        }
    }
    if !shout {
        if let Some(kept) = acronym(core, tr) {
            return kept;
        }
    }
    if is_camel(core) {
        return core.to_string();
    }
    capitalize(core, tr)
}

/// Whether a sentence ends before the word `before` precedes.
fn ends_sentence(before: &str) -> bool {
    before.trim_end().ends_with(['.', '!', '?'])
}

/// The English pronoun I, alone or contracted (`i'm`, `i'll`, `i'd`, `i've`).
fn is_pronoun_i(core: &str) -> bool {
    let l = core.to_lowercase();
    let mut cs = l.chars();
    match (cs.next(), cs.next()) {
        (Some('i'), None) => true,
        (Some('i'), Some(a)) if APOSTROPHES.contains(&a) => {
            matches!(cs.as_str(), "m" | "ll" | "d" | "ve")
        }
        _ => false,
    }
}

fn sentence_case(s: &str, tr: bool) -> String {
    let words = words(s);
    let shout = shouting(s, &words);
    let mut out = String::with_capacity(s.len() + 4);
    let mut cursor = 0;
    for (i, w) in words.iter().enumerate() {
        let (cs, ce) = w.core;
        out.push_str(s.get(cursor..cs).unwrap_or_default());
        let core = s.get(cs..ce).unwrap_or_default();
        let before = s.get(..cs).unwrap_or_default();
        let start = i == 0 || ends_sentence(before);
        let kept = if shout { None } else { acronym(core, tr) };
        let word = if is_dotted(core) {
            upper(core, tr)
        } else if roman(core, shout) {
            core.to_ascii_uppercase()
        } else if let Some(kept) = kept {
            kept
        } else if is_camel(core) {
            core.to_string()
        } else if start || (!tr && is_pronoun_i(core)) {
            capitalize(core, tr)
        } else {
            lower(core, tr)
        };
        out.push_str(&word);
        cursor = ce;
    }
    out.push_str(s.get(cursor..).unwrap_or_default());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roman_numerals_are_canonical() {
        for (s, v) in [
            ("I", 1),
            ("IV", 4),
            ("IX", 9),
            ("XIV", 14),
            ("XL", 40),
            ("XLVIII", 48),
            ("MCMXC", 1990),
            ("MMXXIV", 2024),
            ("MMMCMXCIX", 3999),
        ] {
            assert_eq!(roman_value(s), Some(v), "{s}");
        }
        for s in [
            "", "IIII", "VV", "IC", "IL", "XM", "MIM", "VX", "DIM", "MMMM", "ABC",
        ] {
            assert_eq!(roman_value(s), None, "{s}");
        }
    }

    #[test]
    fn folded_literal_replacement() {
        let needle: Vec<char> = "istanbul".chars().map(fold_char).collect();
        assert_eq!(
            replace_folded("İSTANBUL ve Istanbul", &needle, "X", true).as_deref(),
            Some("X ve X")
        );
        assert_eq!(
            replace_folded("İSTANBUL ve Istanbul", &needle, "X", false).as_deref(),
            Some("X ve Istanbul")
        );
        assert_eq!(replace_folded("Ankara", &needle, "X", true), None);
        assert_eq!(replace_folded("", &needle, "X", true), None);
    }

    #[test]
    fn credits_are_found() {
        let c = find_credit("Song (feat. X & Y) (Remix)").expect("bracketed");
        assert_eq!(c.who, "X & Y");
        assert_eq!(without("Song (feat. X & Y) (Remix)", &c), "Song (Remix)");
        let c = find_credit("Song ft. X - Live").expect("bare");
        assert_eq!(c.who, "X");
        assert_eq!(without("Song ft. X - Live", &c), "Song - Live");
        let c = find_credit("Song (Remix feat. X)").expect("inside brackets");
        assert_eq!(without("Song (Remix feat. X)", &c), "Song (Remix)");
        assert!(find_credit("Defeat the Beast").is_none());
        assert!(find_credit("Feather").is_none());
        assert!(find_credit("Song (feat.)").is_none());
    }

    #[test]
    fn whole_words() {
        assert!(has_words("sam & ed", "ed"));
        assert!(has_words("ed", "ed"));
        assert!(has_words("mara velden, ed", "ed"));
        assert!(!has_words("edwyn collins", "ed"));
        assert!(!has_words("fred", "ed"));
        assert!(has_words("fred & ed", "ed"));
        assert!(has_words("barış manço", "barış"));
        assert!(!has_words("anything", ""));
    }

    #[test]
    fn cleaning_matches_the_writer() {
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(
            clean("Title", v(&[" a ", "", "a", "b\0c"])),
            v(&["a", "bc"])
        );
        assert_eq!(clean("Track number", v(&["03"])), v(&["3"]));
        assert_eq!(clean("Track number", v(&["00"])), v(&["0"]));
        assert_eq!(clean("Track number", v(&["0"])), v(&["0"]));
        assert_eq!(clean("Track number", v(&["03a"])), v(&["03a"]));
        assert_eq!(clean("Title", v(&["03"])), v(&["03"]));
    }
}
